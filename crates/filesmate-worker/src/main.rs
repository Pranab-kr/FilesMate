mod archive;
mod fs_safe;
mod image;
mod media;
mod office;
mod pdf;
mod protocol;
mod rapid_ocr;
mod text;
#[cfg(windows)]
mod windows_ocr;

use std::env;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use serde::Serialize;

use crate::protocol::{
    ExtractFailure, ExtractOptions, ExtractionResult, FrameError, PROTOCOL_VERSION,
    WorkerErrorCode, WorkerRequest, WorkerResponse, read_frame, write_frame,
};

const MAGIC_SNIFF_BYTES: usize = 8 * 1024;

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct WorkerHealthStub {
    status: &'static str,
    version: &'static str,
    protocol_version: u32,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("filesmate-worker {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|arg| arg == "--health") {
        let payload = WorkerHealthStub {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            protocol_version: PROTOCOL_VERSION,
        };
        match serde_json::to_string(&payload) {
            Ok(json) => {
                println!("{json}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                log_stderr("error", &format!("failed to serialize health stub: {err}"));
                return ExitCode::FAILURE;
            }
        }
    }

    run_stdio_loop()
}

fn run_stdio_loop() -> ExitCode {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut processed_count: u64 = 0;

    loop {
        let request: WorkerRequest = match read_frame(&mut reader) {
            Ok(req) => req,
            Err(FrameError::UnexpectedEof) => {
                // Parent closed stdin cleanly; terminate gracefully.
                return ExitCode::SUCCESS;
            }
            Err(FrameError::FrameTooLarge { size, max }) => {
                log_stderr(
                    "error",
                    &format!("incoming request frame too large: {size} > {max}"),
                );
                let _ = write_frame(
                    &mut writer,
                    &WorkerResponse::Error {
                        request_id: 0,
                        code: WorkerErrorCode::FrameTooLarge,
                        message: format!("request frame size {size} exceeds {max} byte limit"),
                    },
                );
                return ExitCode::FAILURE;
            }
            Err(err) => {
                log_stderr("error", &format!("framing error on stdin: {err}"));
                return ExitCode::FAILURE;
            }
        };

        let response = match request {
            WorkerRequest::Shutdown => return ExitCode::SUCCESS,
            WorkerRequest::HealthPing { request_id } => WorkerResponse::HealthPong {
                request_id,
                rss_bytes: fs_safe::current_process_rss_bytes(),
                processed_count,
            },
            WorkerRequest::Extract {
                request_id,
                path,
                mut options,
            } => {
                // Callers may reduce the fast-pass budgets, never raise them.
                options.max_pdf_pages = options
                    .max_pdf_pages
                    .clamp(1, protocol::DEFAULT_MAX_PDF_PAGES);
                options.max_text_chars =
                    options.max_text_chars.min(protocol::DEFAULT_MAX_TEXT_CHARS);
                options.max_archive_entries = options
                    .max_archive_entries
                    .clamp(1, protocol::DEFAULT_MAX_ARCHIVE_ENTRIES);
                processed_count = processed_count.saturating_add(1);
                match extract_file(Path::new(&path), &options) {
                    Ok(result) => WorkerResponse::Extracted {
                        request_id,
                        result: Box::new(result),
                    },
                    Err(failure) => WorkerResponse::Error {
                        request_id,
                        code: failure.code,
                        message: failure.message,
                    },
                }
            }
            WorkerRequest::RunRapidOcr {
                request_id,
                path,
                page_indices,
                model_dir,
                expected_blake3,
                ..
            } => {
                processed_count = processed_count.saturating_add(1);
                match rapid_ocr::recognize(
                    Path::new(&path),
                    page_indices.first().copied().unwrap_or(0),
                    Path::new(&model_dir),
                    &expected_blake3,
                ) {
                    Ok(result) => WorkerResponse::OcrCompleted { request_id, result },
                    Err(err) => WorkerResponse::Error {
                        request_id,
                        code: WorkerErrorCode::InternalError,
                        message: err.to_string(),
                    },
                }
            }
            WorkerRequest::SplitPdf {
                request_id,
                pdf_path,
                expected_blake3,
                segments,
                staging_dir,
            } => match pdf::split(
                Path::new(&pdf_path),
                &expected_blake3,
                &segments,
                Path::new(&staging_dir),
            ) {
                Ok(outputs) => WorkerResponse::PdfSplitCompleted {
                    request_id,
                    outputs,
                },
                Err(err) => WorkerResponse::Error {
                    request_id,
                    code: WorkerErrorCode::InternalError,
                    message: err.to_string(),
                },
            },
            WorkerRequest::VisionPage {
                request_id,
                path,
                expected_blake3,
                page,
            } => match rapid_ocr::vision_page(Path::new(&path), page, &expected_blake3) {
                Ok(jpeg) => WorkerResponse::VisionReady { request_id, jpeg },
                Err(err) => WorkerResponse::Error {
                    request_id,
                    code: WorkerErrorCode::InternalError,
                    message: err.to_string(),
                },
            },
            WorkerRequest::DecodeAudio {
                request_id,
                path,
                expected_blake3,
                staging_dir,
            } => match media::decode(Path::new(&path), &expected_blake3, Path::new(&staging_dir)) {
                Ok(()) => WorkerResponse::AudioDecoded { request_id },
                Err(err) => WorkerResponse::Error {
                    request_id,
                    code: WorkerErrorCode::InternalError,
                    message: err.to_string(),
                },
            },
        };

        if let Err(err) = write_frame(&mut writer, &response) {
            log_stderr("error", &format!("failed writing response frame: {err}"));
            return ExitCode::FAILURE;
        }
    }
}

fn log_stderr(level: &str, message: &str) {
    let line = serde_json::json!({
        "level": level,
        "component": "filesmate-worker",
        "message": message,
    });
    eprintln!("{line}");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DispatchKind {
    Pdf,
    Office(&'static str),
    Image,
    Archive(&'static str),
    Text,
    Media,
    MetadataOnlyFallback,
}

fn extract_file(path: &Path, options: &ExtractOptions) -> Result<ExtractionResult, ExtractFailure> {
    let started = Instant::now();

    // 1. Open pinned regular file strictly without following symlinks/reparse points.
    let (mut file, file_size, mtime_ns) = fs_safe::open_regular_readonly_no_follow(path)?;

    // 2. Read download-origin metadata strictly handle-relative when requested.
    let origin = if options.extract_origin_metadata {
        fs_safe::read_download_origin(&file)
    } else {
        None
    };

    // 3. Compute canonical content hash over pinned handle.
    let content_hash =
        fs_safe::compute_content_hash(&mut file, file_size, options.compute_full_blake3)?;

    // 4. Sniff first 8 KiB magic bytes (`infer`) + normalize extension.
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("magic sniff seek failed: {err}"),
        )
    })?;
    let mut magic_buf = vec![0u8; (file_size as usize).min(MAGIC_SNIFF_BYTES)];
    let mut magic_read = 0usize;
    while magic_read < magic_buf.len() {
        let n = file.read(&mut magic_buf[magic_read..]).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("magic sniff read failed: {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        magic_read += n;
    }
    magic_buf.truncate(magic_read);

    let extension = extract_lowercase_extension(path);
    let compound_ext = extract_compound_extension(path);
    let mut detected_mime = infer::get(&magic_buf).map(|t| t.mime_type().to_string());

    // Disambiguate ZIP-based Office formats (DOCX/XLSX/PPTX/ODT/ODS/ODP) from plain ZIP.
    let detected_office_format = if file_size <= office::MAX_OFFICE_ARCHIVE_BYTES
        && detected_mime.as_deref() == Some("application/zip")
    {
        office::detect_office_format(&mut file, extension.as_deref())
    } else {
        None
    };

    if let Some(office_fmt) = detected_office_format {
        detected_mime = Some(office_mime_for_format(office_fmt).to_string());
    }

    // Refine plain-text MIME when magic sniffer returns None for text extensions without NUL bytes.
    if detected_mime.is_none()
        && let Some(ext) = extension.as_deref()
        && is_text_extension(ext)
        && !looks_like_binary(&magic_buf)
    {
        detected_mime = Some(text_mime_for_extension(ext).to_string());
    }

    let mime_ext_mismatch = detect_mime_ext_mismatch(
        detected_mime.as_deref(),
        extension.as_deref(),
        detected_office_format,
    );

    let dispatch = choose_dispatch_kind(
        detected_mime.as_deref(),
        extension.as_deref(),
        compound_ext.as_deref(),
        detected_office_format,
        &magic_buf,
    );

    let mut result = ExtractionResult {
        file_size,
        mtime_ns,
        detected_mime: detected_mime.clone(),
        extension: extension.clone(),
        mime_ext_mismatch,
        content_hash,
        origin: origin.clone(),
        ..Default::default()
    };

    // Always seed `origin_host` (and optional `referrer_host`) in flat `metadata`.
    if let Some(ref orig) = origin {
        result
            .metadata
            .insert("origin_host".to_string(), orig.host.clone());
        if let Some(ref referrer) = orig.referrer_host {
            result
                .metadata
                .insert("referrer_host".to_string(), referrer.clone());
        }
    }

    match dispatch {
        DispatchKind::Pdf => {
            let extracted = pdf::extract_pdf(&mut file, file_size, options)?;
            result.text = extracted.text;
            result.text_truncated = extracted.text_truncated;
            result.partial_extraction = extracted.partial_extraction;
            result.detected_language = extracted.detected_language;
            result.pdf = Some(extracted.pdf);
            result.metadata.extend(extracted.metadata);
        }
        DispatchKind::Office(fmt) => {
            let extracted = office::extract_office(&mut file, file_size, fmt, options)?;
            result.text = extracted.text;
            result.text_truncated = extracted.text_truncated;
            result.partial_extraction = extracted.partial_extraction;
            result.detected_language = extracted.detected_language;
            result.office = Some(extracted.office);
            result.metadata.extend(extracted.metadata);
        }
        DispatchKind::Image => {
            let extracted =
                image::extract_image(&mut file, file_size, detected_mime.as_deref(), options)?;
            result.image = Some(extracted.image);
            result.partial_extraction = extracted.partial_extraction;
            result.metadata.extend(extracted.metadata);
        }
        DispatchKind::Archive(fmt) => {
            let extracted = archive::extract_archive(&mut file, file_size, fmt, options)?;
            result.text = extracted.text;
            result.text_truncated = extracted.text_truncated;
            result.partial_extraction = extracted.partial_extraction;
            result.archive = Some(extracted.archive);
        }
        DispatchKind::Text => {
            let extracted =
                text::extract_text(&mut file, file_size, extension.as_deref(), options)?;
            if !extracted.is_binary {
                result.text = extracted.text;
                result.text_truncated = extracted.text_truncated;
                result.partial_extraction = extracted.partial_extraction;
                result.detected_language = extracted.detected_language;
                result.metadata.extend(extracted.metadata);
            }
        }
        DispatchKind::Media => {
            let extracted = media::extract_media_headers(
                &mut file,
                file_size,
                detected_mime.as_deref(),
                extension.as_deref(),
            )?;
            result.media = Some(extracted.media);
            result.metadata.extend(extracted.metadata);
        }
        DispatchKind::MetadataOnlyFallback => {
            // Unsupported extensions cleanly succeed with metadata-only fallback:
            // file_size, mtime_ns, detected_mime, extension, mime_ext_mismatch, content_hash, origin.
        }
    }

    result.extraction_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    Ok(result)
}

fn extract_lowercase_extension(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.trim();
    if ext.is_empty() {
        None
    } else {
        Some(ext.to_ascii_lowercase())
    }
}

fn extract_compound_extension(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    if name.ends_with(".tar.gz") {
        Some("tar.gz".to_string())
    } else if name.ends_with(".tar.zst") {
        Some("tar.zst".to_string())
    } else {
        None
    }
}

fn office_mime_for_format(fmt: &str) -> &'static str {
    match fmt {
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        _ => "application/zip",
    }
}

fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "txt"
            | "md"
            | "markdown"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "log"
            | "ini"
            | "cfg"
            | "conf"
            | "env"
            | "rs"
            | "py"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "java"
            | "kt"
            | "go"
            | "rb"
            | "php"
            | "swift"
            | "sh"
            | "bash"
            | "zsh"
            | "ps1"
            | "bat"
            | "cmd"
            | "sql"
            | "eml"
            | "svg"
            | "tex"
            | "rst"
    )
}

fn text_mime_for_extension(ext: &str) -> &'static str {
    match ext {
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "json" | "jsonl" => "application/json",
        "html" | "htm" => "text/html",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "eml" => "message/rfc822",
        _ => "text/plain",
    }
}

fn looks_like_binary(buf: &[u8]) -> bool {
    if buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    buf.contains(&0)
}

fn is_office_extension(ext: &str) -> Option<&'static str> {
    match ext {
        "docx" => Some("docx"),
        "xlsx" => Some("xlsx"),
        "pptx" => Some("pptx"),
        "odt" => Some("odt"),
        "ods" => Some("ods"),
        "odp" => Some("odp"),
        _ => None,
    }
}

fn is_image_extension(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "heic" | "heif" | "bmp" | "tif" | "tiff" | "gif" | "ico"
    )
}

fn is_media_extension(ext: &str) -> bool {
    matches!(
        ext,
        "mp3" | "flac" | "wav" | "m4a" | "ogg" | "mp4" | "mkv" | "webm" | "mov" | "avi"
    )
}

fn choose_dispatch_kind(
    detected_mime: Option<&str>,
    extension: Option<&str>,
    compound_ext: Option<&str>,
    detected_office_format: Option<&'static str>,
    magic_buf: &[u8],
) -> DispatchKind {
    // 1. Trust verified magic-byte content type first (`AI_PIPELINE.md` §2.3).
    if let Some(office_fmt) = detected_office_format {
        return DispatchKind::Office(office_fmt);
    }

    if let Some(mime) = detected_mime {
        if mime == "application/pdf" {
            return DispatchKind::Pdf;
        }
        if mime.starts_with("image/") && mime != "image/svg+xml" {
            return DispatchKind::Image;
        }
        if mime == "application/zip" {
            if let Some(ext) = extension
                && let Some(office_fmt) = is_office_extension(ext)
            {
                return DispatchKind::Office(office_fmt);
            }
            return DispatchKind::Archive("zip");
        }
        if mime == "application/x-tar" {
            return DispatchKind::Archive("tar");
        }
        if mime == "application/gzip" {
            if compound_ext == Some("tar.gz") || extension == Some("tgz") {
                return DispatchKind::Archive("tar.gz");
            }
            return DispatchKind::MetadataOnlyFallback;
        }
        if mime == "application/x-7z-compressed" {
            return DispatchKind::Archive("7z");
        }
        if mime == "application/zstd" {
            if compound_ext == Some("tar.zst") {
                return DispatchKind::Archive("tar.zst");
            }
            return DispatchKind::MetadataOnlyFallback;
        }
        if mime.starts_with("audio/") || mime.starts_with("video/") {
            return DispatchKind::Media;
        }
        // Known binary executable/package/unknown magic -> metadata-only fallback (unless extension says corrupt doc).
        if matches!(
            mime,
            "application/vnd.microsoft.portable-executable"
                | "application/x-executable"
                | "application/x-elf"
                | "application/vnd.debian.binary-package"
                | "application/x-rpm"
                | "application/x-msi"
                | "application/x-sqlite3"
                | "application/wasm"
        ) {
            return DispatchKind::MetadataOnlyFallback;
        }
    }

    // 2. If magic didn't identify a specific binary container, route known extensions so
    // malformed `.pdf`, `.docx`, `.zip`, `.jpg` still get validated and surface `CorruptFormat`.
    if compound_ext == Some("tar.gz") {
        return DispatchKind::Archive("tar.gz");
    }
    if compound_ext == Some("tar.zst") {
        return DispatchKind::Archive("tar.zst");
    }

    match extension {
        Some("pdf") => DispatchKind::Pdf,
        Some(ext) if is_office_extension(ext).is_some() => {
            DispatchKind::Office(is_office_extension(ext).expect("checked"))
        }
        Some(ext) if is_image_extension(ext) => DispatchKind::Image,
        Some("zip") => DispatchKind::Archive("zip"),
        Some("tar") => DispatchKind::Archive("tar"),
        Some("tgz") => DispatchKind::Archive("tar.gz"),
        Some("7z") => DispatchKind::Archive("7z"),
        Some(ext) if is_text_extension(ext) => DispatchKind::Text,
        Some(ext) if is_media_extension(ext) => DispatchKind::Media,
        _ => {
            // Check raw `%PDF-` fallback in case of small preamble before `%PDF-`.
            if magic_buf
                .get(..magic_buf.len().min(1024))
                .is_some_and(|w| w.windows(5).any(|s| s == b"%PDF-"))
            {
                DispatchKind::Pdf
            } else {
                // Unsupported extension & unknown binary -> clean metadata-only fallback!
                DispatchKind::MetadataOnlyFallback
            }
        }
    }
}

/// Detect genuine conflicts between sniffed magic-byte MIME and declared file extension.
fn detect_mime_ext_mismatch(
    detected_mime: Option<&str>,
    extension: Option<&str>,
    detected_office_format: Option<&'static str>,
) -> bool {
    let (Some(mime), Some(ext)) = (detected_mime, extension) else {
        return false;
    };

    // If an OOXML/ODF format was positively identified inside a ZIP container, compare against extension.
    if let Some(office_fmt) = detected_office_format {
        return ext != office_fmt;
    }

    match ext {
        "pdf" => mime != "application/pdf",
        "png" => mime != "image/png",
        "jpg" | "jpeg" => mime != "image/jpeg",
        "webp" => mime != "image/webp",
        "gif" => mime != "image/gif",
        "bmp" => mime != "image/bmp",
        "tif" | "tiff" => mime != "image/tiff",
        "ico" => mime != "image/x-icon" && mime != "image/vnd.microsoft.icon",
        "heic" | "heif" => mime != "image/heif" && mime != "image/heic",
        "zip" => mime != "application/zip",
        "tar" => mime != "application/x-tar",
        "gz" | "tgz" => mime != "application/gzip",
        "7z" => mime != "application/x-7z-compressed",
        "zst" => mime != "application/zstd",
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" => {
            mime != "application/zip" && mime != office_mime_for_format(ext)
        }
        "mp3" => mime != "audio/mpeg",
        "wav" => mime != "audio/x-wav" && mime != "audio/wav",
        "flac" => mime != "audio/x-flac" && mime != "audio/flac",
        "ogg" => mime != "audio/ogg" && mime != "application/ogg" && mime != "video/ogg",
        "m4a" => mime != "audio/m4a" && mime != "audio/mp4" && mime != "video/mp4",
        "mp4" => mime != "video/mp4",
        "mov" => mime != "video/quicktime" && mime != "video/mp4",
        "mkv" => mime != "video/x-matroska",
        "webm" => mime != "video/webm" && mime != "video/x-matroska",
        e if is_text_extension(e) => {
            // A file named `.txt`/`.csv`/`.md` whose magic is PDF, image, archive, executable, etc.
            !(mime.starts_with("text/")
                || mime == "application/json"
                || mime == "application/xml"
                || mime == "image/svg+xml"
                || mime == "message/rfc822")
        }
        _ => {
            // Unknown/generic extension (e.g. `.dat` or `.bin`) containing a concrete known document/image format.
            mime == "application/pdf"
                || mime.starts_with("image/")
                || mime == "application/zip"
                || mime.starts_with("audio/")
                || mime.starts_with("video/")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_stub_serializes_snake_case() {
        let stub = WorkerHealthStub {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            protocol_version: PROTOCOL_VERSION,
        };
        let value = serde_json::to_value(&stub).expect("serialize health stub");
        assert_eq!(value["status"], "ok");
        assert_eq!(value["protocol_version"], 1);
    }

    #[test]
    fn mime_ext_mismatch_catches_disguised_files_and_accepts_ooxml() {
        assert!(detect_mime_ext_mismatch(
            Some("image/png"),
            Some("pdf"),
            None
        ));
        assert!(detect_mime_ext_mismatch(
            Some("application/pdf"),
            Some("txt"),
            None
        ));
        assert!(detect_mime_ext_mismatch(
            Some("application/pdf"),
            Some("dat"),
            None
        ));
        assert!(!detect_mime_ext_mismatch(
            Some("application/pdf"),
            Some("pdf"),
            None
        ));
        assert!(!detect_mime_ext_mismatch(
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            Some("docx"),
            Some("docx")
        ));
        assert!(detect_mime_ext_mismatch(
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            Some("xlsx"),
            Some("docx")
        ));
    }
}
