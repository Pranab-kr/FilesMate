use filesmate_worker_api::{PdfSplitRange, StagedPdfOutput};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use lopdf::{Document, Object, content::Content};

use crate::protocol::{ExtractFailure, ExtractOptions, PdfMeta, WorkerErrorCode, truncate_chars};
use crate::text::detect_language_hint;

/// Hard maximum PDF file size accepted for extraction (`50 MiB`, `AI_PIPELINE.md` §2.3).
pub const MAX_PDF_BYTES: u64 = 50 * 1024 * 1024;

pub fn split(
    path: &Path,
    hash: &str,
    ranges: &[PdfSplitRange],
    staging: &Path,
) -> Result<Vec<StagedPdfOutput>, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    filesmate_worker_api::input::open(path)?
        .take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PDF_BYTES || blake3::hash(&bytes).to_hex().as_str() != hash {
        return Err("PDF changed since preview".into());
    }
    let original = Document::load_mem(&bytes)?;
    let pages = original.get_pages().len() as u32;
    if original.is_encrypted() || !(2..=256).contains(&pages) || !(2..=64).contains(&ranges.len()) {
        return Err("Unsupported split size or encrypted PDF".into());
    }
    let mut next = 1;
    for r in ranges {
        if r.start_page != next || r.end_page < next || r.end_page > pages {
            return Err("Page ranges must cover the document in order".into());
        }
        next = r.end_page + 1;
    }
    if next != pages + 1 {
        return Err("Missing final pages".into());
    }
    let mut outputs = Vec::new();
    let mut total = 0;
    for (i, r) in ranges.iter().enumerate() {
        let mut part = original.clone();
        // Drop document-wide references (including outlines and embedded files)
        // before pruning; they could otherwise retain pages from other segments.
        let root = part.trailer.get(b"Root")?.as_reference()?;
        let tree = part.get_dictionary(root)?.get(b"Pages")?.clone();
        let mut catalog = lopdf::Dictionary::new();
        catalog.set("Type", "Catalog");
        catalog.set("Pages", tree);
        part.objects.insert(root, Object::Dictionary(catalog));
        part.trailer.remove(b"Info");
        part.trailer.remove(b"Prev");
        for id in part.get_pages().values() {
            let page = part.get_object_mut(*id)?.as_dict_mut()?;
            page.remove(b"Annots");
            page.remove(b"AA");
        }
        let removed: Vec<_> = (1..=pages)
            .filter(|n| !(r.start_page..=r.end_page).contains(n))
            .collect();
        part.delete_pages(&removed);
        part.prune_objects();
        part.renumber_objects();
        let mut data = Vec::new();
        part.save_to(&mut data)?;
        total += data.len();
        let count = r.end_page - r.start_page + 1;
        if total > 200 * 1024 * 1024
            || Document::load_mem(&data)?.get_pages().len() != count as usize
        {
            return Err("Invalid or oversized split output".into());
        }
        // The caller's desired filename is never used for filesystem access here.
        let output = staging.join(format!("{i}.pdf"));
        let mut file = File::create_new(&output)?;
        std::io::Write::write_all(&mut file, &data)?;
        outputs.push(StagedPdfOutput {
            output_path: output.to_string_lossy().into_owned(),
            start_page: r.start_page,
            end_page: r.end_page,
            page_count: count,
            blake3_hex: blake3::hash(&data).to_hex().to_string(),
            file_size: data.len() as u64,
        });
    }
    Ok(outputs)
}

#[derive(Debug)]
pub struct PdfExtraction {
    pub text: String,
    pub text_truncated: bool,
    pub partial_extraction: bool,
    pub detected_language: Option<String>,
    pub pdf: PdfMeta,
    pub metadata: BTreeMap<String, String>,
}

/// Extract bounded text and Info dictionary metadata from a PDF file via pure-Rust `lopdf`.
pub fn extract_pdf(
    file: &mut File,
    file_size: u64,
    options: &ExtractOptions,
) -> Result<PdfExtraction, ExtractFailure> {
    if file_size > MAX_PDF_BYTES {
        return Err(ExtractFailure::new(
            WorkerErrorCode::FileTooLarge,
            format!(
                "PDF size {} bytes exceeds 50 MiB extraction limit",
                file_size
            ),
        ));
    }

    if file_size < 8 {
        return Err(ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            "PDF file is too short to contain a valid header",
        ));
    }

    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("PDF seek failed: {err}"),
        )
    })?;

    let mut bytes = Vec::with_capacity(file_size as usize);
    file.take(MAX_PDF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("PDF read failed: {err}"),
            )
        })?;

    if bytes.len() as u64 > MAX_PDF_BYTES {
        return Err(ExtractFailure::new(
            WorkerErrorCode::FileTooLarge,
            "PDF grew beyond 50 MiB cap during read",
        ));
    }

    // PDF spec allows up to 1024 bytes before `%PDF-`.
    let header_window = &bytes[..bytes.len().min(1024)];
    if !header_window.windows(5).any(|w| w == b"%PDF-") {
        return Err(ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            "missing %PDF- signature in file header",
        ));
    }

    let options_clone = options.clone();
    match catch_unwind(AssertUnwindSafe(move || {
        parse_pdf_bytes(&bytes, &options_clone)
    })) {
        Ok(res) => res,
        Err(_) => Err(ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            "PDF parser panicked on malformed structure",
        )),
    }
}

fn parse_pdf_bytes(
    bytes: &[u8],
    options: &ExtractOptions,
) -> Result<PdfExtraction, ExtractFailure> {
    let mut doc = Document::load_mem(bytes).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            format!("malformed PDF document: {err}"),
        )
    })?;

    let encrypted = doc.is_encrypted();
    let mut decryption_failed = false;
    if encrypted && doc.decrypt("").is_err() {
        decryption_failed = true;
    }

    let pages = doc.get_pages();
    let page_count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    if page_count == 0 && !encrypted {
        return Err(ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            "PDF contains zero valid pages in page tree",
        ));
    }

    let max_pages = options.max_pdf_pages.max(1);
    let selected_pages = select_fast_pass_pages(page_count, max_pages);
    let mut partial_extraction = selected_pages.len() < page_count as usize;

    let mut metadata = BTreeMap::new();
    let mut raw_text = String::new();
    let mut pages_inspected = 0u32;
    let mut non_ws_chars = 0usize;

    if !decryption_failed {
        for &page_num in &selected_pages {
            pages_inspected = pages_inspected.saturating_add(1);
            let mut page_text = doc.extract_text(&[page_num]).ok().unwrap_or_default();

            if page_text.trim().is_empty()
                && let Some(&page_id) = pages.get(&page_num)
            {
                page_text = fallback_extract_page_stream_text(&doc, page_id);
            }

            let trimmed = page_text.trim();
            if !trimmed.is_empty() {
                non_ws_chars = non_ws_chars
                    .saturating_add(trimmed.chars().filter(|c| !c.is_whitespace()).count());
                if !raw_text.is_empty() {
                    raw_text.push_str("\n\n");
                }
                metadata.insert(
                    format!("page_offset_{}", raw_text.chars().count()),
                    page_num.to_string(),
                );
                raw_text.push_str(trimmed);
            }

            // Early stop once we have well beyond `max_text_chars` buffered, keeping memory bounded.
            if raw_text.chars().count() > options.max_text_chars.saturating_mul(2) {
                partial_extraction = true;
                break;
            }
        }
    } else {
        partial_extraction = true;
    }

    let is_scanned_pdf = !decryption_failed
        && page_count > 0
        && pages_inspected > 0
        && (non_ws_chars / (pages_inspected as usize)) < 30;

    let info = extract_info_dict(&doc);
    if let Some(ref title) = info.title {
        metadata.insert("title".to_string(), title.clone());
    }
    if let Some(ref author) = info.author {
        metadata.insert("author".to_string(), author.clone());
    }
    if let Some(ref subject) = info.subject {
        metadata.insert("subject".to_string(), subject.clone());
    }
    if let Some(software) = info.creator.as_ref().or(info.producer.as_ref()) {
        metadata.insert("software".to_string(), software.clone());
    }
    if let Some(ref created) = info.creation_date {
        metadata.insert("datetime_original".to_string(), created.clone());
    }

    let (text, was_truncated) = truncate_chars(&raw_text, options.max_text_chars);
    let detected_language = detect_language_hint(&text);

    let pdf = PdfMeta {
        page_count,
        pages_inspected,
        is_scanned_pdf,
        title: info.title,
        author: info.author,
        subject: info.subject,
        creator: info.creator,
        producer: info.producer,
        creation_date: info.creation_date,
        encrypted,
    };

    Ok(PdfExtraction {
        text,
        text_truncated: was_truncated,
        partial_extraction: partial_extraction || was_truncated,
        detected_language,
        pdf,
        metadata,
    })
}

/// Select bounded fast-pass 1-based page numbers: first `max_pages - 2` (default 12) + last 2.
pub fn select_fast_pass_pages(page_count: u32, max_pages: u32) -> Vec<u32> {
    if page_count == 0 || max_pages == 0 {
        return Vec::new();
    }
    if page_count <= max_pages {
        return (1..=page_count).collect();
    }

    let mut chosen = BTreeSet::new();
    if max_pages <= 2 {
        for p in 1..=max_pages {
            chosen.insert(p);
        }
    } else {
        let head = max_pages - 2;
        for p in 1..=head {
            chosen.insert(p);
        }
        chosen.insert(page_count - 1);
        chosen.insert(page_count);
    }
    chosen.into_iter().collect()
}

/// Fallback operator-level text extractor for PDFs whose font encodings cause `lopdf::extract_text`
/// to return empty strings (e.g. minimal PDFs using standard Type1 fonts without ToUnicode CMaps).
fn fallback_extract_page_stream_text(doc: &Document, page_id: lopdf::ObjectId) -> String {
    let Ok(content_bytes) = doc.get_page_content(page_id) else {
        return String::new();
    };
    let Ok(content) = Content::decode(&content_bytes) else {
        return String::new();
    };

    let mut out = String::new();
    for op in &content.operations {
        match op.operator.as_str() {
            "Tj" | "'" | "\"" => {
                for operand in &op.operands {
                    if let Object::String(bytes, _) = operand {
                        append_pdf_string_bytes(&mut out, bytes);
                    }
                }
                if op.operator == "'" || op.operator == "\"" {
                    out.push('\n');
                }
            }
            "TJ" => {
                for operand in &op.operands {
                    if let Object::Array(items) = operand {
                        for item in items {
                            match item {
                                Object::String(bytes, _) => {
                                    append_pdf_string_bytes(&mut out, bytes)
                                }
                                Object::Integer(kern) if *kern < -180 => out.push(' '),
                                Object::Real(kern) if *kern < -180.0 => out.push(' '),
                                _ => {}
                            }
                        }
                    }
                }
            }
            "T*" | "Td" | "TD" | "ET" if !out.ends_with('\n') && !out.is_empty() => {
                out.push('\n');
            }
            _ => {}
        }
    }
    out
}

fn append_pdf_string_bytes(out: &mut String, bytes: &[u8]) {
    let decoded = decode_pdf_string(bytes);
    if !decoded.is_empty() {
        out.push_str(&decoded);
    }
}

#[derive(Default)]
struct InfoFields {
    title: Option<String>,
    author: Option<String>,
    subject: Option<String>,
    creator: Option<String>,
    producer: Option<String>,
    creation_date: Option<String>,
}

fn extract_info_dict(doc: &Document) -> InfoFields {
    let mut fields = InfoFields::default();
    let Ok(info_obj) = doc.trailer.get(b"Info") else {
        return fields;
    };
    let dict = match info_obj {
        Object::Reference(id) => match doc.get_object(*id) {
            Ok(Object::Dictionary(d)) => d,
            _ => return fields,
        },
        Object::Dictionary(d) => d,
        _ => return fields,
    };

    fields.title = read_dict_string(doc, dict, b"Title");
    fields.author = read_dict_string(doc, dict, b"Author");
    fields.subject = read_dict_string(doc, dict, b"Subject");
    fields.creator = read_dict_string(doc, dict, b"Creator");
    fields.producer = read_dict_string(doc, dict, b"Producer");
    fields.creation_date =
        read_dict_string(doc, dict, b"CreationDate").map(|raw| normalize_pdf_date(&raw));
    fields
}

fn read_dict_string(doc: &Document, dict: &lopdf::Dictionary, key: &[u8]) -> Option<String> {
    let obj = dict.get(key).ok()?;
    let resolved = match obj {
        Object::Reference(id) => doc.get_object(*id).ok()?,
        other => other,
    };
    let bytes = match resolved {
        Object::String(b, _) => b.as_slice(),
        _ => return None,
    };
    let decoded = decode_pdf_string(bytes);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(truncate_chars(trimmed, 512).0)
    }
}

fn decode_pdf_string(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _) = encoding_rs::UTF_16BE.decode_without_bom_handling(&bytes[2..]);
        return cow.into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _) = encoding_rs::UTF_16LE.decode_without_bom_handling(&bytes[2..]);
        return cow.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }
    let (cow, _) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
    cow.into_owned()
}

/// Normalize PDF `D:YYYYMMDDHHmmSS...` date strings into ISO-8601 (`YYYY-MM-DDTHH:MM:SS` or `YYYY-MM-DD`).
pub fn normalize_pdf_date(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("D:")
        .or_else(|| trimmed.strip_prefix("d:"))
        .unwrap_or(trimmed);
    let digits: String = stripped
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.len() >= 14 {
        format!(
            "{}-{}-{}T{}:{}:{}",
            &digits[0..4],
            &digits[4..6],
            &digits[6..8],
            &digits[8..10],
            &digits[10..12],
            &digits[12..14]
        )
    } else if digits.len() >= 8 {
        format!("{}-{}-{}", &digits[0..4], &digits[4..6], &digits[6..8])
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_pass_page_selection_bounds_first_12_and_last_2() {
        assert_eq!(select_fast_pass_pages(5, 14), vec![1, 2, 3, 4, 5]);
        assert_eq!(
            select_fast_pass_pages(30, 14),
            vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 29, 30]
        );
    }

    #[test]
    fn normalize_pdf_date_converts_standard_pdf_timestamps() {
        assert_eq!(
            normalize_pdf_date("D:20260315143022+05'30'"),
            "2026-03-15T14:30:22"
        );
        assert_eq!(normalize_pdf_date("D:20260315"), "2026-03-15");
    }
}
