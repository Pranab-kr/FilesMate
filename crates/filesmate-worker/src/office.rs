use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use quick_xml::Reader;
use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::Event;
use zip::ZipArchive;

use crate::protocol::{
    ExtractFailure, ExtractOptions, OfficeMeta, WorkerErrorCode, truncate_chars,
};
use crate::text::detect_language_hint;

/// Hard maximum Office XML archive size (`25 MiB`, `AI_PIPELINE.md` §2.3).
pub const MAX_OFFICE_ARCHIVE_BYTES: u64 = 25 * 1024 * 1024;

/// Hard maximum cumulative decompressed XML bytes (`10 MiB`, `AI_PIPELINE.md` §2.3).
pub const MAX_OFFICE_XML_BYTES: u64 = 10 * 1024 * 1024;

/// Hard maximum decompression ratio (`100:1`, `AI_PIPELINE.md` §2.3).
pub const MAX_COMPRESSION_RATIO: u64 = 100;

#[derive(Debug)]
pub struct OfficeExtraction {
    pub text: String,
    pub text_truncated: bool,
    pub partial_extraction: bool,
    pub detected_language: Option<String>,
    pub office: OfficeMeta,
    pub metadata: BTreeMap<String, String>,
}

/// Detect whether a ZIP archive is an OOXML/ODF Office container (`.docx`, `.xlsx`, `.pptx`,
/// `.odt`, `.ods`, `.odp`) by inspecting its central directory entries.
pub fn detect_office_format(file: &mut File, extension: Option<&str>) -> Option<&'static str> {
    if file.seek(SeekFrom::Start(0)).is_err() {
        return None;
    }
    let Ok(archive) = ZipArchive::new(file) else {
        return None;
    };

    let mut has_word = false;
    let mut has_xl = false;
    let mut has_ppt = false;
    let mut has_odf_content = false;

    let inspect_limit = archive.len().min(200);
    for idx in 0..inspect_limit {
        if let Some(name) = archive.name_for_index(idx) {
            if name == "word/document.xml" {
                has_word = true;
            } else if name == "xl/workbook.xml" || name.starts_with("xl/worksheets/") {
                has_xl = true;
            } else if name == "ppt/presentation.xml" || name.starts_with("ppt/slides/") {
                has_ppt = true;
            } else if name == "content.xml" {
                has_odf_content = true;
            }
        }
    }

    if has_word {
        return Some("docx");
    }
    if has_xl {
        return Some("xlsx");
    }
    if has_ppt {
        return Some("pptx");
    }
    if has_odf_content {
        return match extension {
            Some("ods") => Some("ods"),
            Some("odp") => Some("odp"),
            _ => Some("odt"),
        };
    }
    None
}

/// Extract bounded text & metadata from DOCX, XLSX, PPTX, ODT, ODS, or ODP with strict
/// decompression-bomb protection (`25 MiB` archive, `10 MiB` decompressed XML, `100:1` ratio).
pub fn extract_office(
    file: &mut File,
    file_size: u64,
    format_hint: &str,
    options: &ExtractOptions,
) -> Result<OfficeExtraction, ExtractFailure> {
    if file_size > MAX_OFFICE_ARCHIVE_BYTES {
        return Err(ExtractFailure::new(
            WorkerErrorCode::FileTooLarge,
            format!(
                "Office archive size {} bytes exceeds 25 MiB extraction limit",
                file_size
            ),
        ));
    }

    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("Office seek failed: {err}"),
        )
    })?;

    let mut archive = ZipArchive::new(file).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            format!("malformed Office ZIP archive: {err}"),
        )
    })?;

    // 1. Pre-flight central directory zip-bomb check BEFORE decompressing any XML entry.
    preflight_zip_bomb_check(&mut archive)?;

    let mut xml_bytes_read: u64 = 0;
    let mut office = OfficeMeta {
        format: format_hint.to_string(),
        ..Default::default()
    };
    let mut metadata = BTreeMap::new();

    // 2. Parse metadata (`docProps/core.xml`, `docProps/app.xml`, or ODF `meta.xml`).
    if let Some(core_bytes) =
        read_bounded_entry_if_present(&mut archive, "docProps/core.xml", &mut xml_bytes_read)?
    {
        parse_core_props(&core_bytes, &mut office, &mut metadata);
    }
    if let Some(app_bytes) =
        read_bounded_entry_if_present(&mut archive, "docProps/app.xml", &mut xml_bytes_read)?
    {
        parse_app_props(&app_bytes, &mut metadata);
    }
    if matches!(format_hint, "odt" | "ods" | "odp")
        && let Some(meta_bytes) =
            read_bounded_entry_if_present(&mut archive, "meta.xml", &mut xml_bytes_read)?
    {
        parse_odf_meta(&meta_bytes, &mut office, &mut metadata);
    }

    // 3. Parse format-specific XML text payload with strict streaming byte accounting.
    let mut raw_text = String::new();
    match format_hint {
        "docx" => {
            if let Some(doc_xml) = read_bounded_entry_if_present(
                &mut archive,
                "word/document.xml",
                &mut xml_bytes_read,
            )? {
                extract_docx_xml(&doc_xml, &mut raw_text, options.max_text_chars)?;
            } else {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    "DOCX archive is missing word/document.xml",
                ));
            }
        }
        "xlsx" => {
            if let Some(wb_xml) =
                read_bounded_entry_if_present(&mut archive, "xl/workbook.xml", &mut xml_bytes_read)?
            {
                office.sheet_names = parse_xlsx_sheet_names(&wb_xml)?;
            }
            let shared_strings = if let Some(ss_xml) = read_bounded_entry_if_present(
                &mut archive,
                "xl/sharedStrings.xml",
                &mut xml_bytes_read,
            )? {
                parse_xlsx_shared_strings(&ss_xml)?
            } else {
                Vec::new()
            };

            let mut sheet_entries: Vec<(u32, String)> = (0..archive.len())
                .filter_map(|i| {
                    let name = archive.name_for_index(i)?.to_string();
                    let num = parse_numbered_xml(&name, "xl/worksheets/sheet", ".xml")?;
                    Some((num, name))
                })
                .collect();
            sheet_entries.sort_by_key(|(num, _)| *num);

            for (sheet_idx, (_, entry_name)) in sheet_entries.iter().take(16).enumerate() {
                if let Some(label) = office.sheet_names.get(sheet_idx) {
                    if !raw_text.is_empty() {
                        raw_text.push('\n');
                    }
                    raw_text.push_str(&format!("[Sheet: {label}]\n"));
                }
                if let Some(sheet_xml) =
                    read_bounded_entry_if_present(&mut archive, entry_name, &mut xml_bytes_read)?
                {
                    extract_xlsx_sheet_xml(
                        &sheet_xml,
                        &shared_strings,
                        &mut raw_text,
                        options.max_text_chars,
                    )?;
                }
                if raw_text.chars().count() > options.max_text_chars {
                    break;
                }
            }

            // Fallback if sheets had no cell values but shared strings exist.
            if raw_text.trim().is_empty() && !shared_strings.is_empty() {
                for s in &shared_strings {
                    if !raw_text.is_empty() {
                        raw_text.push('\n');
                    }
                    raw_text.push_str(s);
                    if raw_text.chars().count() > options.max_text_chars {
                        break;
                    }
                }
            }
        }
        "pptx" => {
            let mut slide_entries: Vec<(u32, String)> = (0..archive.len())
                .filter_map(|i| {
                    let name = archive.name_for_index(i)?.to_string();
                    let num = parse_numbered_xml(&name, "ppt/slides/slide", ".xml")?;
                    Some((num, name))
                })
                .collect();
            slide_entries.sort_by_key(|(num, _)| *num);
            office.slide_count = Some(slide_entries.len() as u32);

            for (_, slide_name) in slide_entries.iter().take(60) {
                if let Some(slide_xml) =
                    read_bounded_entry_if_present(&mut archive, slide_name, &mut xml_bytes_read)?
                {
                    if !raw_text.is_empty() && !raw_text.ends_with('\n') {
                        raw_text.push('\n');
                    }
                    extract_pptx_slide_xml(&slide_xml, &mut raw_text, options.max_text_chars)?;
                }
                if raw_text.chars().count() > options.max_text_chars {
                    break;
                }
            }
        }
        "odt" | "ods" | "odp" => {
            if let Some(content_xml) =
                read_bounded_entry_if_present(&mut archive, "content.xml", &mut xml_bytes_read)?
            {
                extract_odf_content_xml(&content_xml, &mut raw_text, options.max_text_chars)?;
            } else {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    "ODF archive is missing content.xml",
                ));
            }
        }
        other => {
            return Err(ExtractFailure::new(
                WorkerErrorCode::UnsupportedFormat,
                format!("unsupported Office format: {other}"),
            ));
        }
    }

    office.xml_bytes_read = xml_bytes_read;

    // Populate canonical flat metadata keys (`title`, `datetime_original`, `software`, ...).
    if let Some(ref title) = office.title {
        metadata.insert("title".to_string(), title.clone());
    }
    if let Some(ref author) = office.author {
        metadata.insert("author".to_string(), author.clone());
    }
    if let Some(ref subject) = office.subject {
        metadata.insert("subject".to_string(), subject.clone());
    }
    if let Some(ref created) = office.created {
        metadata.insert("datetime_original".to_string(), created.clone());
    }

    let (text, text_truncated) = truncate_chars(raw_text.trim(), options.max_text_chars);
    let detected_language = detect_language_hint(&text);

    Ok(OfficeExtraction {
        text,
        text_truncated,
        partial_extraction: text_truncated,
        detected_language,
        office,
        metadata,
    })
}

fn preflight_zip_bomb_check(archive: &mut ZipArchive<&mut File>) -> Result<(), ExtractFailure> {
    let mut declared_xml_total: u64 = 0;
    for idx in 0..archive.len() {
        let entry = archive.by_index_raw(idx).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("corrupt Office ZIP entry at index {idx}: {err}"),
            )
        })?;
        let name = entry.name().to_ascii_lowercase();
        let compressed = entry.compressed_size();
        let uncompressed = entry.size();

        if uncompressed > compressed.max(1).saturating_mul(MAX_COMPRESSION_RATIO) {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "Office ZIP member '{}' exceeds 100:1 compression ratio ({uncompressed} / {compressed} bytes)",
                    entry.name()
                ),
            ));
        }

        if name.ends_with(".xml") || name.ends_with(".rels") {
            declared_xml_total = declared_xml_total.saturating_add(uncompressed);
            if declared_xml_total > MAX_OFFICE_XML_BYTES {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::ZipBombDetected,
                    format!(
                        "Office declared XML size {declared_xml_total} bytes exceeds 10 MiB cap"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Stream-read a ZIP entry while enforcing BOTH the 10 MiB cumulative XML byte cap and
/// the 100:1 live compression ratio cap (catching forged central-directory sizes too!).
fn read_bounded_entry_if_present(
    archive: &mut ZipArchive<&mut File>,
    entry_name: &str,
    cumulative_xml_bytes: &mut u64,
) -> Result<Option<Vec<u8>>, ExtractFailure> {
    let mut entry = match archive.by_name(entry_name) {
        Ok(e) => e,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(err) => {
            return Err(ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("failed opening Office entry '{entry_name}': {err}"),
            ));
        }
    };

    let compressed = entry.compressed_size().max(1);
    let mut out = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut entry_read: u64 = 0;

    loop {
        let n = entry.read(&mut chunk).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("corrupt deflate stream in '{entry_name}': {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        entry_read = entry_read.saturating_add(n as u64);
        *cumulative_xml_bytes = cumulative_xml_bytes.saturating_add(n as u64);

        if *cumulative_xml_bytes > MAX_OFFICE_XML_BYTES {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "Office XML decompression exceeded 10 MiB cap while reading '{entry_name}'"
                ),
            ));
        }
        if entry_read > compressed.saturating_mul(MAX_COMPRESSION_RATIO) {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "Office XML member '{entry_name}' exceeded 100:1 live decompression ratio ({entry_read} / {compressed} bytes)"
                ),
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }

    Ok(Some(out))
}

fn parse_numbered_xml(name: &str, prefix: &str, suffix: &str) -> Option<u32> {
    let middle = name.strip_prefix(prefix)?.strip_suffix(suffix)?;
    middle.parse::<u32>().ok()
}

fn append_general_ref(out: &mut String, ref_event: &quick_xml::events::BytesRef<'_>) {
    if let Ok(Some(ch)) = ref_event.resolve_char_ref() {
        out.push(ch);
        return;
    }
    if let Some(resolved) = resolve_xml_entity(ref_event.as_ref()) {
        out.push_str(resolved);
    }
}

fn parse_core_props(xml: &[u8], office: &mut OfficeMeta, _metadata: &mut BTreeMap<String, String>) {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut current_tag = String::new();
    let mut value = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                current_tag = e.local_name().as_ref().to_string();
                value.clear();
            }
            Ok(Event::Text(e)) => {
                value.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) => {
                append_general_ref(&mut value, &r);
            }
            Ok(Event::End(_)) => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    let clean = truncate_chars(trimmed, 512).0;
                    match current_tag.as_str() {
                        "title" => office.title = Some(clean),
                        "creator" => office.author = Some(clean),
                        "subject" => office.subject = Some(clean),
                        "created" => office.created = Some(clean),
                        "modified" => office.modified = Some(clean),
                        _ => {}
                    }
                }
                current_tag.clear();
                value.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_app_props(xml: &[u8], metadata: &mut BTreeMap<String, String>) {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut in_app = false;
    let mut value = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == "Application" {
                    in_app = true;
                    value.clear();
                }
            }
            Ok(Event::Text(e)) if in_app => {
                value.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_app => {
                append_general_ref(&mut value, &r);
            }
            Ok(Event::End(e)) if in_app && e.local_name().as_ref() == "Application" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    metadata.insert("software".to_string(), truncate_chars(trimmed, 256).0);
                }
                in_app = false;
                value.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_odf_meta(xml: &[u8], office: &mut OfficeMeta, metadata: &mut BTreeMap<String, String>) {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut current_tag = String::new();
    let mut value = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                current_tag = e.local_name().as_ref().to_string();
                value.clear();
            }
            Ok(Event::Text(e)) => {
                value.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) => {
                append_general_ref(&mut value, &r);
            }
            Ok(Event::End(_)) => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    let clean = truncate_chars(trimmed, 512).0;
                    match current_tag.as_str() {
                        "title" => office.title = Some(clean),
                        "creator" | "initial-creator" if office.author.is_none() => {
                            office.author = Some(clean)
                        }
                        "subject" => office.subject = Some(clean),
                        "creation-date" => office.created = Some(clean),
                        "date" => office.modified = Some(clean),
                        "generator" => {
                            metadata.insert("software".to_string(), clean);
                        }
                        _ => {}
                    }
                }
                current_tag.clear();
                value.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn extract_docx_xml(xml: &[u8], out: &mut String, max_chars: usize) -> Result<(), ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut in_text = false;
    let char_cap = max_chars.saturating_add(256);

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == "t" {
                    in_text = true;
                }
            }
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "tab" => out.push('\t'),
                "br" | "cr" => out.push('\n'),
                _ => {}
            },
            Ok(Event::Text(e)) if in_text => {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_text => {
                append_general_ref(out, &r);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" | "tr" if !out.ends_with('\n') && !out.is_empty() => {
                    out.push('\n');
                }
                "tc" if !out.ends_with('\t') && !out.ends_with('\n') => {
                    out.push('\t');
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed DOCX XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
        if out.len() > char_cap.saturating_mul(4) {
            break;
        }
    }
    Ok(())
}

fn parse_xlsx_sheet_names(xml: &[u8]) -> Result<Vec<String>, ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut sheets = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == "sheet" => {
                for attr in e.attributes().flatten() {
                    if attr.key.local_name().as_ref() == "name"
                        && let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::default())
                    {
                        sheets.push(val.into_owned());
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed XLSX workbook XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(sheets)
}

fn parse_xlsx_shared_strings(xml: &[u8]) -> Result<Vec<String>, ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut strings = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "si" => {
                    in_si = true;
                    current.clear();
                }
                "t" if in_si => in_t = true,
                _ => {}
            },
            Ok(Event::Text(e)) if in_si && in_t => {
                current.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_si && in_t => {
                append_general_ref(&mut current, &r);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "si" => {
                    strings.push(std::mem::take(&mut current));
                    in_si = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed XLSX sharedStrings XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
        if strings.len() >= 100_000 {
            break;
        }
    }
    Ok(strings)
}

fn extract_xlsx_sheet_xml(
    xml: &[u8],
    shared_strings: &[String],
    out: &mut String,
    max_chars: usize,
) -> Result<(), ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut cell_is_shared = false;
    let mut in_val = false;
    let mut in_inline_t = false;
    let mut cell_buf = String::new();
    let mut row_cells: Vec<String> = Vec::new();
    let char_cap = max_chars.saturating_add(256);

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "row" => row_cells.clear(),
                "c" => {
                    cell_is_shared = false;
                    cell_buf.clear();
                    for attr in e.attributes().flatten() {
                        if attr.key.local_name().as_ref() == "t" && attr.value.as_ref() == "s" {
                            cell_is_shared = true;
                        }
                    }
                }
                "v" => in_val = true,
                "t" => in_inline_t = true,
                _ => {}
            },
            Ok(Event::Text(e)) if in_val || in_inline_t => {
                cell_buf.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_val || in_inline_t => {
                append_general_ref(&mut cell_buf, &r);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "v" => in_val = false,
                "t" => in_inline_t = false,
                "c" => {
                    let raw = cell_buf.trim();
                    if !raw.is_empty() {
                        if cell_is_shared {
                            if let Ok(idx) = raw.parse::<usize>()
                                && let Some(s) = shared_strings.get(idx)
                            {
                                row_cells.push(s.clone());
                            }
                        } else {
                            row_cells.push(raw.to_string());
                        }
                    }
                    cell_buf.clear();
                }
                "row" if !row_cells.is_empty() => {
                    out.push_str(&row_cells.join("\t"));
                    out.push('\n');
                    row_cells.clear();
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed XLSX worksheet XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
        if out.len() > char_cap.saturating_mul(4) {
            break;
        }
    }
    Ok(())
}

fn extract_pptx_slide_xml(
    xml: &[u8],
    out: &mut String,
    max_chars: usize,
) -> Result<(), ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut in_text = false;
    let char_cap = max_chars.saturating_add(256);

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref() == "t" {
                    in_text = true;
                }
            }
            Ok(Event::Text(e)) if in_text => {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if in_text => {
                append_general_ref(out, &r);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_text = false,
                "p" if !out.ends_with('\n') && !out.is_empty() => {
                    out.push('\n');
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed PPTX slide XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
        if out.len() > char_cap.saturating_mul(4) {
            break;
        }
    }
    Ok(())
}

fn extract_odf_content_xml(
    xml: &[u8],
    out: &mut String,
    max_chars: usize,
) -> Result<(), ExtractFailure> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut depth_text: usize = 0;
    let char_cap = max_chars.saturating_add(256);

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "p" | "h" | "span" => depth_text = depth_text.saturating_add(1),
                _ => {}
            },
            Ok(Event::Text(e)) if depth_text > 0 => {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::GeneralRef(r)) if depth_text > 0 => {
                append_general_ref(out, &r);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "p" | "h" => {
                    depth_text = depth_text.saturating_sub(1);
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                }
                "span" => {
                    depth_text = depth_text.saturating_sub(1);
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("malformed ODF XML: {err}"),
                ));
            }
            _ => {}
        }
        buf.clear();
        if out.len() > char_cap.saturating_mul(4) {
            break;
        }
    }
    Ok(())
}
