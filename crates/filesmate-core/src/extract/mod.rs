pub mod containment;
pub mod protocol;
pub mod quarantine;
pub mod supervisor;

pub use containment::{
    STDERR_RING_BUFFER_BYTES, StderrRingBuffer, WORKER_LINUX_RLIMIT_AS_BYTES,
    WORKER_MEMORY_LIMIT_BYTES, WORKER_RECYCLE_JOB_COUNT, WORKER_RECYCLE_RSS_BYTES,
};
pub use protocol::{
    ArchiveMeta, ContentHash, DEFAULT_MAX_ARCHIVE_ENTRIES, DEFAULT_MAX_PDF_PAGES,
    DEFAULT_MAX_TEXT_CHARS, DownloadOrigin, ExtractOptions, ExtractionResult,
    FULL_BLAKE3_THRESHOLD_BYTES, FrameError, ImageMeta, MAX_FRAME_BYTES, MediaMeta,
    OcrConfidenceSource, OcrLine, OcrResult, OfficeMeta, OriginSource, PROTOCOL_VERSION, PdfMeta,
    PdfSplitRange, StagedPdfOutput, WorkerErrorCode, WorkerRequest, WorkerResponse,
};
pub use quarantine::{QuarantineEntry, QuarantineFingerprint, QuarantineStore};
pub use supervisor::{
    TIMEOUT_DOCUMENT_MS, TIMEOUT_OCR_BATCH_MS, TIMEOUT_TEXT_IMAGE_MS, WorkerHealth,
    WorkerHealthStatus, WorkerPool, WorkerPoolConfig, default_pool_size, timeout_for_path,
};
