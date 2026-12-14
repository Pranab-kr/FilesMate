use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::protocol::{ExtractFailure, ExtractOptions, WorkerErrorCode, truncate_chars};

/// Maximum head bytes scanned for plain-text files (`AI_PIPELINE.md` §2.3).
pub const TEXT_HEAD_BYTES: usize = 256 * 1024;

/// Maximum tail bytes scanned for plain-text files (`AI_PIPELINE.md` §2.3).
pub const TEXT_TAIL_BYTES: usize = 64 * 1024;

const BINARY_SNIFF_BYTES: usize = 8 * 1024;

#[derive(Debug)]
pub struct TextExtraction {
    pub text: String,
    pub text_truncated: bool,
    pub partial_extraction: bool,
    pub detected_language: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub is_binary: bool,
}

/// Extract bounded text preview from a plain-text, Markdown, CSV, JSON, code, HTML, or EML file.
pub fn extract_text(
    file: &mut File,
    file_size: u64,
    extension: Option<&str>,
    options: &ExtractOptions,
) -> Result<TextExtraction, ExtractFailure> {
    if file_size == 0 {
        return Ok(TextExtraction {
            text: String::new(),
            text_truncated: false,
            partial_extraction: false,
            detected_language: None,
            metadata: BTreeMap::new(),
            is_binary: false,
        });
    }

    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("text seek failed: {err}"),
        )
    })?;

    let head_len = (file_size as usize).min(TEXT_HEAD_BYTES);
    let mut head_bytes = vec![0u8; head_len];
    let head_read = read_exact_or_eof(file, &mut head_bytes)?;
    head_bytes.truncate(head_read);

    // Check UTF-16 BOM before running binary NUL-byte sniffer, since UTF-16 legitimately contains NULs.
    let utf16_bom = if head_bytes.starts_with(&[0xFF, 0xFE]) {
        Some(encoding_rs::UTF_16LE)
    } else if head_bytes.starts_with(&[0xFE, 0xFF]) {
        Some(encoding_rs::UTF_16BE)
    } else {
        None
    };

    if utf16_bom.is_none() {
        let sniff_len = head_bytes.len().min(BINARY_SNIFF_BYTES);
        if head_bytes[..sniff_len].contains(&0) {
            return Ok(TextExtraction {
                text: String::new(),
                text_truncated: false,
                partial_extraction: false,
                detected_language: None,
                metadata: BTreeMap::new(),
                is_binary: true,
            });
        }
    }

    let (head_decoded, _) = decode_bytes(&head_bytes, utf16_bom);

    let mut partial_extraction = false;
    let combined = if file_size > TEXT_HEAD_BYTES as u64 {
        partial_extraction = true;
        let tail_offset = file_size.saturating_sub(TEXT_TAIL_BYTES as u64);
        if tail_offset >= TEXT_HEAD_BYTES as u64 {
            file.seek(SeekFrom::Start(tail_offset)).map_err(|err| {
                ExtractFailure::new(
                    WorkerErrorCode::InternalError,
                    format!("text tail seek failed: {err}"),
                )
            })?;
            let mut tail_bytes = vec![0u8; TEXT_TAIL_BYTES];
            let tail_read = read_exact_or_eof(file, &mut tail_bytes)?;
            tail_bytes.truncate(tail_read);

            // For UTF-16, ensure even-byte alignment when reading a tail slice.
            let tail_slice = if utf16_bom.is_some() && !tail_bytes.is_empty() {
                let start = (tail_offset as usize) % 2;
                let end = tail_bytes.len() - ((tail_bytes.len() - start) % 2);
                &tail_bytes[start..end]
            } else {
                &tail_bytes[..]
            };
            let (tail_decoded, _) = decode_bytes(tail_slice, utf16_bom);

            let max_chars = options.max_text_chars;
            if max_chars >= 256 && !tail_decoded.trim().is_empty() {
                let head_budget = (max_chars * 3) / 4;
                let tail_budget = max_chars.saturating_sub(head_budget + 8);
                let (head_part, _) = truncate_chars(&head_decoded, head_budget);
                let tail_part = take_last_chars(&tail_decoded, tail_budget);
                format!("{head_part}\n...\n{tail_part}")
            } else {
                head_decoded
            }
        } else {
            head_decoded
        }
    } else {
        head_decoded
    };

    let (text, was_truncated) = truncate_chars(&combined, options.max_text_chars);
    let text_truncated = was_truncated || partial_extraction;

    let mut metadata = BTreeMap::new();
    if let Some(title) = extract_text_title(&text, extension) {
        metadata.insert("title".to_string(), title);
    }

    let detected_language = detect_language_hint(&text);

    Ok(TextExtraction {
        text,
        text_truncated,
        partial_extraction,
        detected_language,
        metadata,
        is_binary: false,
    })
}

fn read_exact_or_eof(file: &mut File, buf: &mut [u8]) -> Result<usize, ExtractFailure> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..]).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("text read failed: {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

fn decode_bytes(bytes: &[u8], utf16_bom: Option<&'static encoding_rs::Encoding>) -> (String, bool) {
    if let Some(enc) = utf16_bom {
        let slice = if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
            &bytes[2..]
        } else {
            bytes
        };
        let (cow, had_errors) = enc.decode_without_bom_handling(slice);
        return (normalize_line_endings(&cow), had_errors);
    }

    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(utf8) = std::str::from_utf8(stripped) {
        return (normalize_line_endings(utf8), false);
    }

    // Try UTF-8 ignoring a partial trailing multi-byte sequence caused by our head/tail slice cap.
    let trimmed_tail = trim_incomplete_utf8_tail(stripped);
    if let Ok(utf8) = std::str::from_utf8(trimmed_tail) {
        return (normalize_line_endings(utf8), false);
    }

    // Fall back to Windows-1252 / Latin-1 via encoding_rs.
    let (cow, had_errors) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(stripped);
    (normalize_line_endings(&cow), had_errors)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    for back in 1..=3.min(len) {
        let candidate = &bytes[..len - back];
        if std::str::from_utf8(candidate).is_ok() {
            return candidate;
        }
    }
    bytes
}

fn normalize_line_endings(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn take_last_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let skip = total - max_chars;
    s.chars().skip(skip).collect()
}

fn extract_text_title(text: &str, extension: Option<&str>) -> Option<String> {
    match extension {
        Some("md" | "markdown") => {
            for line in text.lines().take(20) {
                let trimmed = line.trim();
                if let Some(heading) = trimmed.strip_prefix("# ") {
                    let clean = heading.trim().trim_end_matches('#').trim();
                    if !clean.is_empty() {
                        return Some(truncate_chars(clean, 200).0);
                    }
                }
            }
            None
        }
        Some("html" | "htm") => {
            let lower = text.to_ascii_lowercase();
            let start = lower.find("<title")?;
            let after_open = lower[start..].find('>')? + start + 1;
            let end = lower[after_open..].find("</title>")? + after_open;
            let title = text.get(after_open..end)?.trim();
            if title.is_empty() {
                None
            } else {
                Some(truncate_chars(title, 200).0)
            }
        }
        Some("eml") => {
            for line in text.lines().take(40) {
                if line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("subject")
                {
                    let subject = v.trim();
                    if !subject.is_empty() {
                        return Some(truncate_chars(subject, 200).0);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Lightweight script-based ISO 639-1 hint (no external language-model dependency).
pub fn detect_language_hint(text: &str) -> Option<String> {
    let mut latin = 0usize;
    let mut cyrillic = 0usize;
    let mut cjk = 0usize;
    let mut devanagari = 0usize;
    let mut arabic = 0usize;

    for ch in text.chars().take(4096) {
        if ch.is_ascii_alphabetic() || ('\u{00C0}'..='\u{024F}').contains(&ch) {
            latin += 1;
        } else if ('\u{0400}'..='\u{04FF}').contains(&ch) {
            cyrillic += 1;
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            cjk += 1;
        } else if ('\u{0900}'..='\u{097F}').contains(&ch) {
            devanagari += 1;
        } else if ('\u{0600}'..='\u{06FF}').contains(&ch) {
            arabic += 1;
        }
    }

    let total = latin + cyrillic + cjk + devanagari + arabic;
    if total < 12 {
        return None;
    }

    if cyrillic * 2 > total {
        return Some("ru".to_string());
    }
    if cjk * 2 > total {
        return Some("zh".to_string());
    }
    if devanagari * 2 > total {
        return Some("hi".to_string());
    }
    if arabic * 2 > total {
        return Some("ar".to_string());
    }
    if latin * 2 > total {
        return Some("en".to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn extracts_markdown_title_and_utf16_text() {
        let mut tmp = tempfile::NamedTempFile::new().expect("temp");
        writeln!(tmp, "# Quarterly Expense Report\n\nTotal: $420.50").expect("write");
        let mut file = File::open(tmp.path()).expect("open");
        let size = file.metadata().expect("meta").len();

        let res =
            extract_text(&mut file, size, Some("md"), &ExtractOptions::default()).expect("extract");
        assert!(!res.is_binary);
        assert!(res.text.contains("Total: $420.50"));
        assert_eq!(
            res.metadata.get("title").map(String::as_str),
            Some("Quarterly Expense Report")
        );

        // UTF-16LE with BOM containing NUL bytes must decode cleanly rather than flagging binary.
        let mut tmp16 = tempfile::NamedTempFile::new().expect("temp16");
        let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
        for unit in "Invoice #8842 Acme Corp".encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        tmp16.write_all(&utf16_bytes).expect("write utf16");
        let mut file16 = File::open(tmp16.path()).expect("open16");
        let size16 = file16.metadata().expect("meta16").len();
        let res16 = extract_text(&mut file16, size16, Some("txt"), &ExtractOptions::default())
            .expect("extract16");
        assert!(!res16.is_binary);
        assert_eq!(res16.text, "Invoice #8842 Acme Corp");
    }

    #[test]
    fn binary_null_bytes_detected_as_binary() {
        let mut tmp = tempfile::NamedTempFile::new().expect("temp");
        tmp.write_all(&[0x7F, b'E', b'L', b'F', 0x00, 0x01, 0x02, 0x00])
            .expect("write");
        let mut file = File::open(tmp.path()).expect("open");
        let size = file.metadata().expect("meta").len();

        let res = extract_text(&mut file, size, Some("txt"), &ExtractOptions::default())
            .expect("extract");
        assert!(res.is_binary);
        assert!(res.text.is_empty());
    }
}
