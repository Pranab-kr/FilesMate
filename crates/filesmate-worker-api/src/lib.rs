//! Shared contract for the host and the network-free parser process.

pub mod artifacts;
pub mod input;

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Wire protocol version for `filesmate-worker` length-prefixed JSON frames.
pub const PROTOCOL_VERSION: u32 = 1;

/// Hard maximum frame payload size: 4 MiB (`AI_PIPELINE.md` §2.1, `ARCHITECTURE.md` §2.2).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default maximum preview text length emitted by extraction (`AI_PIPELINE.md` §2.1).
pub const DEFAULT_MAX_TEXT_CHARS: usize = 16_000;

/// Default maximum PDF pages inspected in fast pass (first 12 + last 2 = 14).
pub const DEFAULT_MAX_PDF_PAGES: u32 = 14;

/// Default maximum archive manifest entries inspected without extraction to disk.
pub const DEFAULT_MAX_ARCHIVE_ENTRIES: usize = 1_000;

/// Full BLAKE3 streaming ceiling during extraction (128 MiB).
/// Larger files use `FastFingerprint` during classification and upgrade to full BLAKE3 before moves.
pub const FULL_BLAKE3_THRESHOLD_BYTES: u64 = 128 * 1024 * 1024;

/// Framing and codec errors on the worker stdio wire protocol.
#[derive(Debug, Error)]
pub enum FrameError {
    #[error("frame size {size} bytes exceeds maximum allowed {max} bytes")]
    FrameTooLarge { size: usize, max: usize },

    #[error("empty (zero-length) protocol frame received")]
    EmptyFrame,

    #[error("unexpected EOF on worker pipe")]
    UnexpectedEof,

    #[error("I/O error on worker pipe: {0}")]
    Io(#[from] io::Error),

    #[error("invalid JSON frame: {0}")]
    Json(#[from] serde_json::Error),
}

/// Requests sent from `filesmate-core` to `filesmate-worker` over stdin.
/// Wire protocol uses `snake_case` exclusively (`AI_PIPELINE.md` §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerRequest {
    HealthPing {
        request_id: u64,
    },
    Extract {
        request_id: u64,
        path: String,
        #[serde(default)]
        options: ExtractOptions,
    },
    RunRapidOcr {
        request_id: u64,
        path: String,
        #[serde(default)]
        page_indices: Vec<u32>,
        model_dir: String,
        expected_blake3: String,
        per_page_timeout_ms: u64,
        batch_timeout_ms: u64,
    },
    SplitPdf {
        request_id: u64,
        pdf_path: String,
        expected_blake3: String,
        segments: Vec<PdfSplitRange>,
        staging_dir: String,
    },
    VisionPage {
        request_id: u64,
        path: String,
        expected_blake3: String,
        page: u32,
    },
    DecodeAudio {
        request_id: u64,
        path: String,
        expected_blake3: String,
        staging_dir: String,
    },
    Shutdown,
}

impl WorkerRequest {
    pub fn request_id(&self) -> Option<u64> {
        match self {
            Self::HealthPing { request_id }
            | Self::Extract { request_id, .. }
            | Self::RunRapidOcr { request_id, .. }
            | Self::DecodeAudio { request_id, .. }
            | Self::VisionPage { request_id, .. }
            | Self::SplitPdf { request_id, .. } => Some(*request_id),
            Self::Shutdown => None,
        }
    }
}

/// Bounded extraction options sent inside `WorkerRequest::Extract`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExtractOptions {
    #[serde(default = "default_true")]
    pub compute_full_blake3: bool,
    #[serde(default = "default_max_text_chars")]
    pub max_text_chars: usize,
    #[serde(default = "default_max_pdf_pages")]
    pub max_pdf_pages: u32,
    #[serde(default = "default_max_archive_entries")]
    pub max_archive_entries: usize,
    #[serde(default = "default_true")]
    pub extract_origin_metadata: bool,
    #[serde(default = "default_true")]
    pub compute_perceptual_hashes: bool,
    #[serde(default)]
    pub generate_thumbnail: bool,
}

fn default_true() -> bool {
    true
}

fn default_max_text_chars() -> usize {
    DEFAULT_MAX_TEXT_CHARS
}

fn default_max_pdf_pages() -> u32 {
    DEFAULT_MAX_PDF_PAGES
}

fn default_max_archive_entries() -> usize {
    DEFAULT_MAX_ARCHIVE_ENTRIES
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            compute_full_blake3: true,
            max_text_chars: DEFAULT_MAX_TEXT_CHARS,
            max_pdf_pages: DEFAULT_MAX_PDF_PAGES,
            max_archive_entries: DEFAULT_MAX_ARCHIVE_ENTRIES,
            extract_origin_metadata: true,
            compute_perceptual_hashes: true,
            generate_thumbnail: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PdfSplitRange {
    pub start_page: u32,
    pub end_page: u32,
    pub output_filename: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct StagedPdfOutput {
    pub output_path: String,
    pub start_page: u32,
    pub end_page: u32,
    pub page_count: u32,
    pub blake3_hex: String,
    pub file_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrConfidenceSource {
    NativePerLine,
    HeuristicEstimated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct OcrLine {
    pub text: String,
    pub confidence: f32,
    pub page_index: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct OcrResult {
    pub full_text: String,
    pub mean_confidence: f32,
    pub confidence_source: OcrConfidenceSource,
    #[serde(default)]
    pub lines: Vec<OcrLine>,
    pub engine_used: String,
    pub pages_processed: u32,
    pub elapsed_ms: u32,
}

/// Responses sent from `filesmate-worker` back to `filesmate-core` over stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WorkerResponse {
    HealthPong {
        request_id: u64,
        rss_bytes: u64,
        processed_count: u64,
    },
    Extracted {
        request_id: u64,
        result: Box<ExtractionResult>,
    },
    OcrCompleted {
        request_id: u64,
        result: OcrResult,
    },
    PdfSplitCompleted {
        request_id: u64,
        outputs: Vec<StagedPdfOutput>,
    },
    AudioDecoded {
        request_id: u64,
    },
    VisionReady {
        request_id: u64,
        jpeg: String,
    },
    Error {
        request_id: u64,
        code: WorkerErrorCode,
        message: String,
    },
}

impl WorkerResponse {
    pub fn request_id(&self) -> u64 {
        match self {
            Self::HealthPong { request_id, .. }
            | Self::Extracted { request_id, .. }
            | Self::OcrCompleted { request_id, .. }
            | Self::PdfSplitCompleted { request_id, .. }
            | Self::AudioDecoded { request_id }
            | Self::VisionReady { request_id, .. }
            | Self::Error { request_id, .. } => *request_id,
        }
    }
}

/// Canonical error codes returned by `filesmate-worker` (`AI_PIPELINE.md` §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerErrorCode {
    NotFound,
    PermissionDenied,
    FileTooLarge,
    ZipBombDetected,
    CorruptFormat,
    Timeout,
    WorkerCrashed,
    FrameTooLarge,
    UnsupportedFormat,
    InternalError,
}

/// Hash digest computed over the pinned open file handle (`AI_PIPELINE.md` §2.3–2.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentHash {
    FullBlake3 { hex: String },
    FastFingerprint { hex: String, sampled_bytes: u64 },
}

impl Default for ContentHash {
    fn default() -> Self {
        Self::FullBlake3 { hex: String::new() }
    }
}

impl ContentHash {
    pub fn hex(&self) -> &str {
        match self {
            Self::FullBlake3 { hex } | Self::FastFingerprint { hex, .. } => hex.as_str(),
        }
    }

    pub fn is_full_blake3(&self) -> bool {
        matches!(self, Self::FullBlake3 { .. })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PdfMeta {
    pub page_count: u32,
    pub pages_inspected: u32,
    pub is_scanned_pdf: bool,
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub encrypted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct OfficeMeta {
    pub format: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
    #[serde(default)]
    pub sheet_names: Vec<String>,
    pub slide_count: Option<u32>,
    pub xml_bytes_read: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ImageMeta {
    pub width: u32,
    pub height: u32,
    pub format: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub software: Option<String>,
    pub datetime_original: Option<String>,
    /// Presence-only boolean flag; exact GPS coordinates are NEVER persisted.
    pub has_gps: bool,
    /// 64-bit 9x8 grayscale difference hash.
    pub dhash: Option<u64>,
    /// 64-bit 32x32 DCT top-left 8x8 perceptual hash.
    pub phash: Option<u64>,
    /// Mean squared Laplacian on a bounded grayscale image.
    #[serde(default)]
    pub sharpness: Option<u32>,
    /// Optional bounded base64-encoded PNG/WebP thumbnail when requested.
    pub thumbnail_base64: Option<String>,
    pub thumbnail_mime: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ArchiveMeta {
    pub format: String,
    pub total_entries: usize,
    pub inspected_entries: usize,
    pub truncated: bool,
    pub top_level_dirs: usize,
    #[serde(default)]
    pub extension_histogram: BTreeMap<String, usize>,
    #[serde(default)]
    pub sample_entries: Vec<String>,
    pub has_code_project_markers: bool,
    pub has_installer_markers: bool,
    pub total_uncompressed_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct MediaMeta {
    pub container: Option<String>,
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub codecs: Vec<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginSource {
    WindowsZoneIdentifier,
    LinuxXattr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct DownloadOrigin {
    pub host: String,
    pub sanitized_url: String,
    pub referrer_host: Option<String>,
    pub zone_id: Option<u8>,
    pub source: OriginSource,
}

/// Canonical Stage-0 extraction payload returned by `filesmate-worker`.
///
/// Always carries:
/// - `text`: extracted bounded preview text (empty for binary/unsupported metadata-only fallback)
/// - `metadata`: flat normalized map populating `datetime_original`, `make`, `model`,
///   `software`, `title`, and `origin_host` whenever available
/// - `mime_ext_mismatch`: `true` when magic-byte MIME conflicts with the file extension
/// - plus rich format-specific metadata (`pdf`, `office`, `image`, `archive`, `media`, `origin`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExtractionResult {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub mime_ext_mismatch: bool,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub mtime_ns: i64,
    #[serde(default)]
    pub detected_mime: Option<String>,
    #[serde(default)]
    pub extension: Option<String>,
    #[serde(default)]
    pub content_hash: ContentHash,
    #[serde(default)]
    pub text_truncated: bool,
    #[serde(default)]
    pub detected_language: Option<String>,
    #[serde(default)]
    pub pdf: Option<PdfMeta>,
    #[serde(default)]
    pub office: Option<OfficeMeta>,
    #[serde(default)]
    pub image: Option<ImageMeta>,
    #[serde(default)]
    pub archive: Option<ArchiveMeta>,
    #[serde(default)]
    pub media: Option<MediaMeta>,
    #[serde(default)]
    pub origin: Option<DownloadOrigin>,
    #[serde(default)]
    pub partial_extraction: bool,
    #[serde(default)]
    pub extraction_ms: u32,
}

/// Encode a value into a length-prefixed frame (`[u32 BE][UTF-8 JSON]`), enforcing `MAX_FRAME_BYTES`.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    let payload = serde_json::to_vec(value)?;
    if payload.is_empty() {
        return Err(FrameError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            size: payload.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    let len_u32 = u32::try_from(payload.len()).map_err(|_| FrameError::FrameTooLarge {
        size: payload.len(),
        max: MAX_FRAME_BYTES,
    })?;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len_u32.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decode a JSON payload slice into `T`, validating bounds first.
pub fn decode_payload<T: DeserializeOwned>(payload: &[u8]) -> Result<T, FrameError> {
    if payload.is_empty() {
        return Err(FrameError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            size: payload.len(),
            max: MAX_FRAME_BYTES,
        });
    }
    Ok(serde_json::from_slice(payload)?)
}

/// Synchronous length-prefixed frame writer.
pub fn write_frame_sync<W, T>(writer: &mut W, value: &T) -> Result<(), FrameError>
where
    W: Write,
    T: Serialize,
{
    let frame = encode_frame(value)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

/// Synchronous length-prefixed frame reader, checking `MAX_FRAME_BYTES` BEFORE allocating.
pub fn read_frame_sync<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: Read,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::UnexpectedEof);
        }
        Err(err) => return Err(FrameError::Io(err)),
    }

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(FrameError::EmptyFrame);
    }
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            size: len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    match reader.read_exact(&mut payload) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::UnexpectedEof);
        }
        Err(err) => return Err(FrameError::Io(err)),
    }
    decode_payload(&payload)
}
