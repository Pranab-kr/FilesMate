use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};

use crate::domain::AppError;
use crate::extract::containment::{
    STDERR_RING_BUFFER_BYTES, StderrRingBuffer, WORKER_LINUX_RLIMIT_AS_BYTES,
    WORKER_MEMORY_LIMIT_BYTES, WORKER_RECYCLE_JOB_COUNT, WORKER_RECYCLE_RSS_BYTES,
    WorkerContainment, configure_command_containment, spawn_stderr_drain,
};
use crate::extract::protocol::{
    ExtractOptions, ExtractionResult, FrameError, WorkerErrorCode, WorkerRequest, WorkerResponse,
    read_frame_async, write_frame_async,
};
use crate::extract::quarantine::{
    QuarantineEntry, QuarantineStore, fingerprint_file, stat_file_no_follow,
};

/// Unified wall-clock timeout for text & image extraction (`AI_PIPELINE.md` §2.2).
pub const TIMEOUT_TEXT_IMAGE_MS: u64 = 3_000;

/// Unified wall-clock timeout for PDF, Office XML, archives & PDF split (`AI_PIPELINE.md` §2.2).
pub const TIMEOUT_DOCUMENT_MS: u64 = 8_000;

/// Unified wall-clock timeout for multi-page OCR batches (`AI_PIPELINE.md` §2.2).
pub const TIMEOUT_OCR_BATCH_MS: u64 = 60_000;

const HEALTH_PING_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(800);
const REAP_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Health status reported by `get_worker_health` (`ARCHITECTURE.md` §3.2).
/// Serializes as `"Healthy" | "Degraded" | "Restarting"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerHealthStatus {
    Healthy,
    Degraded,
    Restarting,
}

impl WorkerHealthStatus {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Healthy => 0,
            Self::Degraded => 1,
            Self::Restarting => 2,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Degraded,
            2 => Self::Restarting,
            _ => Self::Healthy,
        }
    }
}

/// Snapshot returned by `WorkerPool::health()` matching `ARCHITECTURE.md` §3.2:
/// `{ status: "Healthy" | "Degraded" | "Restarting", pid?: number, restarts: number, quarantinedCount: number }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerHealth {
    pub status: WorkerHealthStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub restarts: u64,
    pub quarantined_count: usize,
}

/// Configuration for `WorkerPool`.
#[derive(Debug, Clone)]
pub struct WorkerPoolConfig {
    pub worker_path: PathBuf,
    pub quarantine_path: PathBuf,
    pub worker_args: Vec<String>,
    pub pool_size: usize,
    pub text_image_timeout: Duration,
    pub document_timeout: Duration,
    pub ocr_batch_timeout: Duration,
    pub memory_limit_bytes: u64,
    pub linux_rlimit_as_bytes: u64,
    pub recycle_rss_bytes: u64,
    pub recycle_after_jobs: u64,
    pub stderr_cap_bytes: usize,
}

impl WorkerPoolConfig {
    pub fn new(worker_path: PathBuf, quarantine_path: PathBuf) -> Self {
        Self {
            worker_path,
            quarantine_path,
            worker_args: Vec::new(),
            pool_size: default_pool_size(),
            text_image_timeout: Duration::from_millis(TIMEOUT_TEXT_IMAGE_MS),
            document_timeout: Duration::from_millis(TIMEOUT_DOCUMENT_MS),
            ocr_batch_timeout: Duration::from_millis(TIMEOUT_OCR_BATCH_MS),
            memory_limit_bytes: WORKER_MEMORY_LIMIT_BYTES,
            linux_rlimit_as_bytes: WORKER_LINUX_RLIMIT_AS_BYTES,
            recycle_rss_bytes: WORKER_RECYCLE_RSS_BYTES,
            recycle_after_jobs: WORKER_RECYCLE_JOB_COUNT,
            stderr_cap_bytes: STDERR_RING_BUFFER_BYTES,
        }
    }
}

/// Canonical worker pool sizing: `clamp(physical_cores / 2, 1, 4)` (`AI_PIPELINE.md` §2.2).
pub fn default_pool_size() -> usize {
    (num_cpus::get_physical() / 2).clamp(1, 4)
}

/// Classify the unified per-job timeout for an input path (`AI_PIPELINE.md` §2.2).
pub fn timeout_for_path(path: &Path, config: &WorkerPoolConfig) -> Duration {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some(
            "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "toml" | "yaml" | "yml" | "xml"
            | "html" | "htm" | "log" | "ini" | "cfg" | "conf" | "rs" | "py" | "ts" | "tsx" | "js"
            | "jsx" | "c" | "cc" | "cpp" | "h" | "hpp" | "java" | "go" | "sh" | "ps1" | "eml"
            | "png" | "jpg" | "jpeg" | "webp" | "heic" | "heif" | "bmp" | "tif" | "tiff" | "gif"
            | "ico" | "svg",
        ) => config.text_image_timeout,
        _ => config.document_timeout,
    }
}

#[derive(Debug)]
struct RunningWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    containment: WorkerContainment,
    stderr_buf: StderrRingBuffer,
    stderr_task: tokio::task::JoinHandle<()>,
    slot_pid: Arc<AtomicU32>,
    jobs_processed: u64,
}

impl Drop for RunningWorker {
    fn drop(&mut self) {
        self.containment.terminate_tree();
        let _ = self.child.start_kill();
        self.stderr_task.abort();
        let _ = self
            .slot_pid
            .compare_exchange(self.pid(), 0, Ordering::Relaxed, Ordering::Relaxed);
    }
}

impl RunningWorker {
    async fn exchange(
        &mut self,
        request: &WorkerRequest,
        memory_limit: u64,
    ) -> Result<WorkerResponse, FrameError> {
        #[cfg(target_os = "linux")]
        let pid = self.pid();
        let exchange = async {
            write_frame_async(&mut self.stdin, request).await?;
            read_frame_async::<_, WorkerResponse>(&mut self.stdout).await
        };
        #[cfg(target_os = "linux")]
        {
            // RLIMIT_AS bounds address space. Check resident memory throughout parsing too.
            let watchdog = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    match super::containment::query_process_rss_bytes(pid) {
                        Some(rss) if rss <= memory_limit => continue,
                        Some(_) => break "worker exceeded resident memory limit",
                        None => {
                            if Path::new("/proc/self/statm").exists()
                                && unsafe { libc::kill(pid as libc::pid_t, 0) != 0 }
                            {
                                break "worker exited unexpectedly";
                            }
                            continue;
                        }
                    }
                }
            };
            tokio::select! {
                result = exchange => result,
                reason = watchdog => Err(FrameError::Io(std::io::Error::other(reason))),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = memory_limit;
            exchange.await
        }
    }

    fn pid(&self) -> u32 {
        self.containment.pid()
    }

    fn stderr_tail_summary(&self) -> String {
        let raw = self.stderr_buf.snapshot_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        // Keep diagnostic message concise (last 512 bytes on char boundary).
        if trimmed.len() <= 512 {
            trimmed.to_string()
        } else {
            let mut start = trimmed.len() - 512;
            while start < trimmed.len() && !trimmed.is_char_boundary(start) {
                start += 1;
            }
            format!("...{}", &trimmed[start..])
        }
    }

    async fn kill_and_reap(&mut self) {
        self.containment.terminate_tree();
        let _ = self.child.kill().await;
        let _ = tokio::time::timeout(REAP_WAIT_TIMEOUT, self.child.wait()).await;
        self.containment.mark_exited();
        // Give the stderr drain task a brief chance to capture trailing crash output.
        tokio::task::yield_now().await;
        self.stderr_task.abort();
    }

    async fn graceful_shutdown(&mut self) {
        let _ = tokio::time::timeout(
            SHUTDOWN_WAIT_TIMEOUT,
            write_frame_async(&mut self.stdin, &WorkerRequest::Shutdown),
        )
        .await;
        match tokio::time::timeout(SHUTDOWN_WAIT_TIMEOUT, self.child.wait()).await {
            Ok(Ok(_)) => {
                self.containment.mark_exited();
                self.stderr_task.abort();
            }
            _ => {
                self.kill_and_reap().await;
            }
        }
    }
}

#[derive(Debug, Default)]
struct WorkerSlot {
    worker: Option<RunningWorker>,
}

#[derive(Debug)]
struct WorkerPoolInner {
    config: WorkerPoolConfig,
    slots: Vec<Arc<AsyncMutex<WorkerSlot>>>,
    slot_pids: Vec<Arc<AtomicU32>>,
    permits: Arc<Semaphore>,
    next_slot_hint: AtomicUsize,
    next_request_id: AtomicU64,
    status: AtomicU8,
    restarts: AtomicU64,
    quarantine: StdMutex<QuarantineStore>,
}

impl Drop for WorkerPoolInner {
    fn drop(&mut self) {
        for slot in &self.slots {
            if let Ok(mut guard) = slot.try_lock() {
                drop(guard.worker.take());
            }
        }
    }
}

/// Crash-isolated subprocess pool supervising `filesmate-worker` instances.
///
/// - **Lazy spawn:** `WorkerPool::new` does not spawn any child process until the first
///   extraction or explicit `restart()`.
/// - **Bounded protocol:** Enforces `[u32 BE][UTF-8 JSON]` frames (`snake_case`, `4 MiB` max).
/// - **Containment:** Windows Job Objects (`512 MiB` + `KILL_ON_JOB_CLOSE`) / Linux process
///   groups (`setpgid` + `PR_SET_PDEATHSIG` + `RLIMIT_AS` + RSS watchdog), capped `64 KiB`
///   `stderr` ring buffer, unified per-job wall-clock timeouts, and automatic recycling.
/// - **Failure & quarantine recovery:** Automatically kills and respawns hung/crashed workers
///   and persists poisoned `(blake3, mtime_ns)` identities to `quarantine.json`.
#[derive(Debug, Clone)]
pub struct WorkerPool {
    inner: Arc<WorkerPoolInner>,
}

// Compile-time guarantee that `WorkerPool` is `Send + Sync` for Tauri/Tokio integration.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<WorkerPool>();
};

impl WorkerPool {
    /// Create a lazy-spawning `WorkerPool` bound to `worker_path` and `quarantine_path`.
    pub fn new(worker_path: PathBuf, quarantine_path: PathBuf) -> Result<Self, AppError> {
        Self::with_config(WorkerPoolConfig::new(worker_path, quarantine_path))
    }

    /// Create a lazy-spawning `WorkerPool` with explicit configuration (timeouts, pool size,
    /// memory/recycle limits, or custom worker arguments for testing).
    pub fn with_config(mut config: WorkerPoolConfig) -> Result<Self, AppError> {
        if config.worker_path.as_os_str().is_empty() {
            return Err(AppError::ValidationError(
                "worker_path must not be empty".into(),
            ));
        }
        if config.quarantine_path.as_os_str().is_empty() {
            return Err(AppError::ValidationError(
                "quarantine_path must not be empty".into(),
            ));
        }
        if config.pool_size == 0 {
            config.pool_size = 1;
        }

        let quarantine = QuarantineStore::load_or_empty(config.quarantine_path.clone())?;
        let pool_size = config.pool_size;
        let mut slots = Vec::with_capacity(pool_size);
        let mut slot_pids = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            slots.push(Arc::new(AsyncMutex::new(WorkerSlot::default())));
            slot_pids.push(Arc::new(AtomicU32::new(0)));
        }

        Ok(Self {
            inner: Arc::new(WorkerPoolInner {
                config,
                slots,
                slot_pids,
                permits: Arc::new(Semaphore::new(pool_size)),
                next_slot_hint: AtomicUsize::new(0),
                next_request_id: AtomicU64::new(1),
                status: AtomicU8::new(WorkerHealthStatus::Healthy.to_u8()),
                restarts: AtomicU64::new(0),
                quarantine: StdMutex::new(quarantine),
            }),
        })
    }

    pub fn worker_path(&self) -> &Path {
        &self.inner.config.worker_path
    }

    pub fn quarantine_path(&self) -> &Path {
        &self.inner.config.quarantine_path
    }

    pub fn pool_size(&self) -> usize {
        self.inner.slots.len()
    }

    /// Extract content and metadata from `path` using default bounded `ExtractOptions`.
    pub async fn extract(&self, path: &Path) -> Result<ExtractionResult, AppError> {
        self.extract_with_options(path, ExtractOptions::default())
            .await
    }

    /// Extract content and metadata from `path` with explicit `ExtractOptions`.
    pub async fn extract_with_options(
        &self,
        path: &Path,
        options: ExtractOptions,
    ) -> Result<ExtractionResult, AppError> {
        let request_id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request = WorkerRequest::Extract {
            request_id,
            path: path.to_string_lossy().into_owned(),
            options,
        };
        match self
            .run_job(path, request, timeout_for_path(path, &self.inner.config))
            .await?
        {
            WorkerResponse::Extracted { result, .. } => Ok(*result),
            _ => Err(AppError::Internal("invalid extraction response".into())),
        }
    }

    pub async fn ocr_page(
        &self,
        path: &Path,
        page: u32,
        models: &Path,
        hash: &str,
    ) -> Result<super::OcrResult, AppError> {
        let request_id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let request = WorkerRequest::RunRapidOcr {
            request_id,
            path: path.to_string_lossy().into_owned(),
            page_indices: vec![page],
            model_dir: models.to_string_lossy().into_owned(),
            expected_blake3: hash.into(),
            per_page_timeout_ms: 15000,
            batch_timeout_ms: TIMEOUT_OCR_BATCH_MS,
        };
        match self.run_job(path, request, Duration::from_secs(15)).await? {
            WorkerResponse::OcrCompleted { result, .. } => Ok(result),
            _ => Err(AppError::Internal("invalid OCR response".into())),
        }
    }

    pub(crate) async fn split_pdf(
        &self,
        path: &Path,
        hash: &str,
        segments: Vec<super::PdfSplitRange>,
        dir: &Path,
    ) -> Result<Vec<super::StagedPdfOutput>, AppError> {
        let request = WorkerRequest::SplitPdf {
            request_id: self.inner.next_request_id.fetch_add(1, Ordering::Relaxed),
            pdf_path: path.to_string_lossy().into_owned(),
            expected_blake3: hash.into(),
            segments,
            staging_dir: dir.to_string_lossy().into_owned(),
        };
        match self.run_job(path, request, Duration::from_secs(60)).await? {
            WorkerResponse::PdfSplitCompleted { outputs, .. } => Ok(outputs),
            _ => Err(AppError::Internal("invalid split response".into())),
        }
    }

    pub(crate) async fn decode_audio(
        &self,
        path: &Path,
        hash: &str,
        dir: &Path,
    ) -> Result<(), AppError> {
        let request = WorkerRequest::DecodeAudio {
            request_id: self.inner.next_request_id.fetch_add(1, Ordering::Relaxed),
            path: path.to_string_lossy().into_owned(),
            expected_blake3: hash.into(),
            staging_dir: dir.to_string_lossy().into_owned(),
        };
        self.run_job(path, request, Duration::from_secs(60)).await?;
        Ok(())
    }

    pub(crate) async fn vision_page(
        &self,
        path: &Path,
        hash: &str,
        page: u32,
    ) -> Result<String, AppError> {
        let request = WorkerRequest::VisionPage {
            request_id: self.inner.next_request_id.fetch_add(1, Ordering::Relaxed),
            path: path.to_string_lossy().into_owned(),
            expected_blake3: hash.into(),
            page,
        };
        match self.run_job(path, request, Duration::from_secs(20)).await? {
            WorkerResponse::VisionReady { jpeg, .. } => Ok(jpeg),
            _ => Err(AppError::Internal("Invalid page raster".into())),
        }
    }
    async fn run_job(
        &self,
        path: &Path,
        request: WorkerRequest,
        job_timeout: Duration,
    ) -> Result<WorkerResponse, AppError> {
        // 1. Pre-flight quarantine check (fast O(1) skip when empty or mtime unseen).
        if let Some(entry) = self.check_quarantined(path).await? {
            return Err(AppError::ManualReviewRequired(format!(
                "file is quarantined ({}: {}): {}",
                entry.error_code,
                entry.reason,
                path.display()
            )));
        }

        let request_id = request.request_id().expect("worker job");

        // 2. Acquire a pool permit and select an idle worker slot.
        let _permit = self
            .inner
            .permits
            .acquire()
            .await
            .map_err(|_| AppError::Internal("worker pool semaphore closed".into()))?;
        let (slot_idx, mut slot_guard) = self.acquire_slot().await;

        // 3. Lazy-spawn worker if slot is currently empty.
        // Note: A spawn failure is an environment/binary failure — never quarantine the target file.
        if slot_guard.worker.is_none() {
            match self.spawn_worker(slot_idx) {
                Ok(worker) => {
                    self.inner.slot_pids[slot_idx].store(worker.pid(), Ordering::Relaxed);
                    slot_guard.worker = Some(worker);
                    self.set_status(WorkerHealthStatus::Healthy);
                }
                Err(err) => {
                    self.set_status(WorkerHealthStatus::Degraded);
                    return Err(err);
                }
            }
        }

        // 4. Execute framed request/response roundtrip under strict wall-clock timeout.
        // Own the process across the await. Cancelling a partial read/write must drop
        // the process so its next caller cannot receive the previous file's response.
        let mut worker = slot_guard.worker.take().expect("worker spawned");
        let outcome = tokio::time::timeout(
            job_timeout,
            worker.exchange(&request, self.inner.config.memory_limit_bytes),
        )
        .await;
        slot_guard.worker = Some(worker);

        match outcome {
            Ok(Ok(response))
                if response.request_id() == request_id
                    && matches!(
                        (&response, &request),
                        (
                            WorkerResponse::Extracted { .. },
                            WorkerRequest::Extract { .. }
                        ) | (
                            WorkerResponse::OcrCompleted { .. },
                            WorkerRequest::RunRapidOcr { .. }
                        ) | (
                            WorkerResponse::PdfSplitCompleted { .. },
                            WorkerRequest::SplitPdf { .. }
                        ) | (
                            WorkerResponse::AudioDecoded { .. },
                            WorkerRequest::DecodeAudio { .. }
                        ) | (
                            WorkerResponse::VisionReady { .. },
                            WorkerRequest::VisionPage { .. }
                        )
                    ) =>
            {
                let mut should_recycle_hard = false;
                let mut should_recycle_soft = false;

                if let Some(worker) = slot_guard.worker.as_mut() {
                    worker.jobs_processed = worker.jobs_processed.saturating_add(1);
                    let rss = worker.containment.query_rss_bytes().unwrap_or(0);
                    if rss > self.inner.config.memory_limit_bytes {
                        should_recycle_hard = true;
                        tracing::warn!(
                            pid = worker.pid(),
                            rss_bytes = rss,
                            limit_bytes = self.inner.config.memory_limit_bytes,
                            "worker exceeded hard RSS ceiling; terminating and recycling"
                        );
                    } else if worker.jobs_processed >= self.inner.config.recycle_after_jobs
                        || rss > self.inner.config.recycle_rss_bytes
                    {
                        should_recycle_soft = true;
                        tracing::info!(
                            pid = worker.pid(),
                            jobs = worker.jobs_processed,
                            rss_bytes = rss,
                            "recycling worker after reaching job/RSS threshold"
                        );
                    }
                }

                if should_recycle_hard {
                    if let Some(mut worker) = slot_guard.worker.take() {
                        worker.kill_and_reap().await;
                    }
                    self.inner.slot_pids[slot_idx].store(0, Ordering::Relaxed);
                } else if should_recycle_soft {
                    if let Some(mut worker) = slot_guard.worker.take() {
                        worker.graceful_shutdown().await;
                    }
                    self.inner.slot_pids[slot_idx].store(0, Ordering::Relaxed);
                }

                self.set_status(WorkerHealthStatus::Healthy);
                if let WorkerResponse::Extracted { result, .. } = &response {
                    self.prune_stale_quarantine_for_path(
                        path,
                        result.content_hash.hex(),
                        result.mtime_ns,
                    );
                }
                Ok(response)
            }

            Ok(Ok(WorkerResponse::Error {
                request_id: resp_id,
                code,
                message,
            })) if resp_id == request_id => {
                if let Some(worker) = slot_guard.worker.as_mut() {
                    worker.jobs_processed = worker.jobs_processed.saturating_add(1);
                }
                match code {
                    WorkerErrorCode::NotFound => Err(AppError::FileNotFound(message)),
                    WorkerErrorCode::PermissionDenied => Err(AppError::FileLocked(message)),
                    WorkerErrorCode::ZipBombDetected | WorkerErrorCode::CorruptFormat => {
                        // A rejected container must never become a metadata-only proposal.
                        let (reason, label) = if matches!(code, WorkerErrorCode::ZipBombDetected) {
                            ("zip_bomb_detected", "zip bomb detected")
                        } else {
                            ("corrupt_format", "corrupt format")
                        };
                        let diag = self
                            .kill_and_respawn_slot(slot_idx, &mut slot_guard, reason)
                            .await;
                        self.quarantine_file_best_effort(path, reason, &message)
                            .await;
                        Err(AppError::WorkerCrashed(format!("{label}: {message}{diag}")))
                    }
                    WorkerErrorCode::FrameTooLarge => {
                        let diag = self
                            .kill_and_respawn_slot(slot_idx, &mut slot_guard, "frame_too_large")
                            .await;
                        self.quarantine_file_best_effort(path, "frame_too_large", &message)
                            .await;
                        Err(AppError::WorkerCrashed(format!(
                            "worker frame exceeded 4 MiB cap: {message}{diag}"
                        )))
                    }
                    WorkerErrorCode::Timeout => {
                        let diag = self
                            .kill_and_respawn_slot(slot_idx, &mut slot_guard, "worker_timeout")
                            .await;
                        self.quarantine_file_best_effort(path, "timeout", &message)
                            .await;
                        Err(AppError::WorkerTimeout(format!("{message}{diag}")))
                    }
                    WorkerErrorCode::WorkerCrashed => {
                        let diag = self
                            .kill_and_respawn_slot(slot_idx, &mut slot_guard, "worker_crashed")
                            .await;
                        self.quarantine_file_best_effort(path, "worker_crashed", &message)
                            .await;
                        Err(AppError::WorkerCrashed(format!("{message}{diag}")))
                    }
                    WorkerErrorCode::FileTooLarge => Err(AppError::ValidationError(format!(
                        "file exceeds extraction size limit: {message}"
                    ))),
                    WorkerErrorCode::UnsupportedFormat => Err(AppError::ValidationError(format!(
                        "unsupported format: {message}"
                    ))),
                    WorkerErrorCode::InternalError => Err(AppError::Internal(message)),
                }
            }

            Ok(Ok(other)) => {
                // Unexpected response variant or mismatched request_id -> protocol desync!
                let reason = format!(
                    "protocol desync: expected Extracted for request_id {request_id}, got response for request_id {}",
                    other.request_id()
                );
                let diag = self
                    .kill_and_respawn_slot(slot_idx, &mut slot_guard, "protocol_desync")
                    .await;
                self.quarantine_file_best_effort(path, "worker_crashed", &reason)
                    .await;
                Err(AppError::WorkerCrashed(format!("{reason}{diag}")))
            }

            Ok(Err(FrameError::FrameTooLarge { size, max })) => {
                let reason =
                    format!("worker emitted oversized frame ({size} bytes > {max} bytes max)");
                let diag = self
                    .kill_and_respawn_slot(slot_idx, &mut slot_guard, "frame_too_large")
                    .await;
                self.quarantine_file_best_effort(path, "frame_too_large", &reason)
                    .await;
                Err(AppError::WorkerCrashed(format!("{reason}{diag}")))
            }

            Ok(Err(frame_err)) => {
                let reason = format!("worker pipe/protocol failure: {frame_err}");
                let diag = self
                    .kill_and_respawn_slot(slot_idx, &mut slot_guard, "worker_crashed")
                    .await;
                self.quarantine_file_best_effort(path, "worker_crashed", &reason)
                    .await;
                Err(AppError::WorkerCrashed(format!("{reason}{diag}")))
            }

            Err(_elapsed) => {
                let reason = format!(
                    "worker exceeded {} ms extraction timeout on {}",
                    job_timeout.as_millis(),
                    path.display()
                );
                let diag = self
                    .kill_and_respawn_slot(slot_idx, &mut slot_guard, "worker_timeout")
                    .await;
                self.quarantine_file_best_effort(path, "timeout", &reason)
                    .await;
                Err(AppError::WorkerTimeout(format!("{reason}{diag}")))
            }
        }
    }

    /// Return current worker health snapshot without forcing a lazy spawn or blocking on busy slots.
    pub async fn health(&self) -> WorkerHealth {
        let status = WorkerHealthStatus::from_u8(self.inner.status.load(Ordering::Relaxed));
        let pid = self
            .inner
            .slot_pids
            .iter()
            .map(|p| p.load(Ordering::Relaxed))
            .find(|&pid| pid != 0);
        let restarts = self.inner.restarts.load(Ordering::Relaxed);
        let quarantined_count = self.inner.quarantine.lock().map(|q| q.len()).unwrap_or(0);

        WorkerHealth {
            status,
            pid,
            restarts,
            quarantined_count,
        }
    }

    /// Drain and terminate all running workers, spawn a verified fresh worker, and bump restart count.
    pub async fn restart(&self) -> Result<(), AppError> {
        self.set_status(WorkerHealthStatus::Restarting);

        let pool_size = self.inner.slots.len() as u32;
        let _all_permits = self
            .inner
            .permits
            .acquire_many(pool_size)
            .await
            .map_err(|_| AppError::Internal("worker pool semaphore closed".into()))?;

        for (idx, slot) in self.inner.slots.iter().enumerate() {
            let mut guard = slot.lock().await;
            if let Some(mut worker) = guard.worker.take() {
                worker.graceful_shutdown().await;
            }
            self.inner.slot_pids[idx].store(0, Ordering::Relaxed);
        }

        // Spawn and health-ping slot 0 so `restart()` guarantees a verified live worker.
        let mut slot0 = self.inner.slots[0].lock().await;
        match self.spawn_and_verify_worker(0).await {
            Ok(worker) => {
                self.inner.slot_pids[0].store(worker.pid(), Ordering::Relaxed);
                slot0.worker = Some(worker);
                self.inner.restarts.fetch_add(1, Ordering::Relaxed);
                self.set_status(WorkerHealthStatus::Healthy);
                Ok(())
            }
            Err(err) => {
                self.inner.slot_pids[0].store(0, Ordering::Relaxed);
                self.set_status(WorkerHealthStatus::Degraded);
                Err(err)
            }
        }
    }

    /// Gracefully shut down all active workers in the pool.
    pub async fn shutdown(&self) -> Result<(), AppError> {
        let pool_size = self.inner.slots.len() as u32;
        let _all_permits = self
            .inner
            .permits
            .acquire_many(pool_size)
            .await
            .map_err(|_| AppError::Internal("worker pool semaphore closed".into()))?;

        for (idx, slot) in self.inner.slots.iter().enumerate() {
            let mut guard = slot.lock().await;
            if let Some(mut worker) = guard.worker.take() {
                worker.graceful_shutdown().await;
            }
            self.inner.slot_pids[idx].store(0, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Return a snapshot of all currently quarantined file entries.
    pub fn quarantined_entries(&self) -> Vec<QuarantineEntry> {
        self.inner
            .quarantine
            .lock()
            .map(|q| q.entries())
            .unwrap_or_default()
    }

    /// Remove a specific `(blake3_hex, mtime_ns)` entry from `quarantine.json`.
    pub fn remove_quarantine_entry(
        &self,
        blake3_hex: &str,
        mtime_ns: i64,
    ) -> Result<bool, AppError> {
        let mut guard = self
            .inner
            .quarantine
            .lock()
            .map_err(|_| AppError::Internal("quarantine mutex poisoned".into()))?;
        guard.remove(blake3_hex, mtime_ns)
    }

    fn set_status(&self, status: WorkerHealthStatus) {
        self.inner.status.store(status.to_u8(), Ordering::Relaxed);
    }

    async fn acquire_slot(&self) -> (usize, tokio::sync::OwnedMutexGuard<WorkerSlot>) {
        let count = self.inner.slots.len();
        let start = self.inner.next_slot_hint.fetch_add(1, Ordering::Relaxed) % count;

        for offset in 0..count {
            let idx = (start + offset) % count;
            if let Ok(guard) = Arc::clone(&self.inner.slots[idx]).try_lock_owned() {
                return (idx, guard);
            }
        }

        let guard = Arc::clone(&self.inner.slots[start]).lock_owned().await;
        (start, guard)
    }

    fn spawn_worker(&self, slot_idx: usize) -> Result<RunningWorker, AppError> {
        let mut cmd = Command::new(&self.inner.config.worker_path);
        cmd.args(&self.inner.config.worker_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        configure_command_containment(
            &mut cmd,
            self.inner.config.memory_limit_bytes,
            self.inner.config.linux_rlimit_as_bytes,
        );

        let mut child = cmd.spawn().map_err(|err| {
            AppError::WorkerCrashed(format!(
                "failed to spawn worker binary {}: {err}",
                self.inner.config.worker_path.display()
            ))
        })?;

        let containment =
            match WorkerContainment::attach(&child, self.inner.config.memory_limit_bytes) {
                Ok(c) => c,
                Err(err) => {
                    let _ = child.start_kill();
                    return Err(err);
                }
            };

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AppError::WorkerCrashed("worker stdin pipe unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AppError::WorkerCrashed("worker stdout pipe unavailable".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| AppError::WorkerCrashed("worker stderr pipe unavailable".into()))?;

        let stderr_buf = StderrRingBuffer::new(self.inner.config.stderr_cap_bytes);
        let stderr_task = spawn_stderr_drain(stderr, stderr_buf.clone());

        Ok(RunningWorker {
            child,
            stdin,
            stdout,
            containment,
            stderr_buf,
            stderr_task,
            slot_pid: Arc::clone(&self.inner.slot_pids[slot_idx]),
            jobs_processed: 0,
        })
    }

    async fn spawn_and_verify_worker(&self, slot_idx: usize) -> Result<RunningWorker, AppError> {
        let mut worker = self.spawn_worker(slot_idx)?;
        let ping_id = self.inner.next_request_id.fetch_add(1, Ordering::Relaxed);
        let ping_req = WorkerRequest::HealthPing {
            request_id: ping_id,
        };

        let ping_res = tokio::time::timeout(HEALTH_PING_TIMEOUT, async {
            write_frame_async(&mut worker.stdin, &ping_req).await?;
            read_frame_async::<_, WorkerResponse>(&mut worker.stdout).await
        })
        .await;

        match ping_res {
            Ok(Ok(WorkerResponse::HealthPong { request_id, .. })) if request_id == ping_id => {
                Ok(worker)
            }
            Ok(Ok(other)) => {
                worker.kill_and_reap().await;
                Err(AppError::WorkerCrashed(format!(
                    "worker health ping returned unexpected response (request_id {})",
                    other.request_id()
                )))
            }
            Ok(Err(err)) => {
                let tail = worker.stderr_tail_summary();
                worker.kill_and_reap().await;
                let suffix = if tail.is_empty() {
                    String::new()
                } else {
                    format!(" [stderr: {tail}]")
                };
                Err(AppError::WorkerCrashed(format!(
                    "worker health ping failed: {err}{suffix}"
                )))
            }
            Err(_) => {
                worker.kill_and_reap().await;
                Err(AppError::WorkerTimeout(
                    "freshly spawned worker timed out on health_ping".into(),
                ))
            }
        }
    }

    async fn kill_and_respawn_slot(
        &self,
        slot_idx: usize,
        slot_guard: &mut WorkerSlot,
        cause: &str,
    ) -> String {
        self.set_status(WorkerHealthStatus::Restarting);
        let mut diag = String::new();
        if let Some(mut worker) = slot_guard.worker.take() {
            worker.kill_and_reap().await;
            let tail = worker.stderr_tail_summary();
            if !tail.is_empty() {
                diag = format!(" [stderr: {tail}]");
            }
        }
        self.inner.slot_pids[slot_idx].store(0, Ordering::Relaxed);

        match self.spawn_and_verify_worker(slot_idx).await {
            Ok(fresh) => {
                let new_pid = fresh.pid();
                self.inner.slot_pids[slot_idx].store(new_pid, Ordering::Relaxed);
                slot_guard.worker = Some(fresh);
                self.inner.restarts.fetch_add(1, Ordering::Relaxed);
                self.set_status(WorkerHealthStatus::Healthy);
                tracing::warn!(
                    slot = slot_idx,
                    cause,
                    new_pid,
                    "respawned isolated worker cleanly after fault"
                );
            }
            Err(err) => {
                self.set_status(WorkerHealthStatus::Degraded);
                tracing::error!(
                    slot = slot_idx,
                    cause,
                    error = %err,
                    "failed to respawn worker after fault"
                );
            }
        }

        diag
    }

    async fn check_quarantined(&self, path: &Path) -> Result<Option<QuarantineEntry>, AppError> {
        let has_any = {
            let guard = self
                .inner
                .quarantine
                .lock()
                .map_err(|_| AppError::Internal("quarantine mutex poisoned".into()))?;
            !guard.is_empty()
        };
        if !has_any {
            return Ok(None);
        }

        let path_owned = path.to_path_buf();
        let (_, mtime_ns) =
            match tokio::task::spawn_blocking(move || stat_file_no_follow(&path_owned))
                .await
                .map_err(|err| AppError::Internal(format!("stat task failed: {err}")))?
            {
                Ok(stat) => stat,
                // Let the normal extraction pipeline produce canonical NotFound/Permission/Symlink errors.
                Err(_) => return Ok(None),
            };

        let mtime_hit = {
            let guard = self
                .inner
                .quarantine
                .lock()
                .map_err(|_| AppError::Internal("quarantine mutex poisoned".into()))?;
            guard.might_contain_mtime(mtime_ns)
        };
        if !mtime_hit {
            return Ok(None);
        }

        let path_owned = path.to_path_buf();
        let fp = match tokio::task::spawn_blocking(move || fingerprint_file(&path_owned))
            .await
            .map_err(|err| AppError::Internal(format!("fingerprint task failed: {err}")))?
        {
            Ok(fp) => fp,
            Err(_) => return Ok(None),
        };

        let guard = self
            .inner
            .quarantine
            .lock()
            .map_err(|_| AppError::Internal("quarantine mutex poisoned".into()))?;
        Ok(guard.lookup(&fp.blake3_hex, fp.mtime_ns))
    }

    async fn quarantine_file_best_effort(&self, path: &Path, error_code: &str, reason: &str) {
        let path_owned = path.to_path_buf();
        let fp_res = tokio::task::spawn_blocking(move || fingerprint_file(&path_owned)).await;
        let Ok(Ok(fp)) = fp_res else {
            tracing::warn!(
                path = %path.display(),
                error_code,
                "could not fingerprint failing file for quarantine recording"
            );
            return;
        };

        if let Ok(mut guard) = self.inner.quarantine.lock()
            && let Err(err) = guard.record(&fp, path, error_code, reason)
        {
            tracing::error!(
                path = %path.display(),
                error = %err,
                "failed to persist quarantine.json entry"
            );
        }
    }

    fn prune_stale_quarantine_for_path(&self, path: &Path, blake3_hex: &str, mtime_ns: i64) {
        if blake3_hex.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.inner.quarantine.lock()
            && let Err(err) = guard.prune_stale_for_path(path, blake3_hex, mtime_ns)
        {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to prune stale quarantine entry"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_health_serializes_matching_architecture_contract() {
        let healthy = WorkerHealth {
            status: WorkerHealthStatus::Healthy,
            pid: Some(4242),
            restarts: 2,
            quarantined_count: 1,
        };
        let val = serde_json::to_value(&healthy).expect("serialize WorkerHealth");
        assert_eq!(val["status"], "Healthy");
        assert_eq!(val["pid"], 4242);
        assert_eq!(val["restarts"], 2);
        assert_eq!(val["quarantinedCount"], 1);

        let idle = WorkerHealth {
            status: WorkerHealthStatus::Degraded,
            pid: None,
            restarts: 0,
            quarantined_count: 0,
        };
        let idle_val = serde_json::to_value(&idle).expect("serialize idle WorkerHealth");
        assert_eq!(idle_val["status"], "Degraded");
        assert!(idle_val.get("pid").is_none());
        assert_eq!(idle_val["quarantinedCount"], 0);
    }

    #[test]
    fn timeout_for_path_matches_unified_policy() {
        let cfg = WorkerPoolConfig::new(PathBuf::from("worker"), PathBuf::from("quarantine.json"));
        assert_eq!(
            timeout_for_path(Path::new("notes.txt"), &cfg),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            timeout_for_path(Path::new("photo.JPEG"), &cfg),
            Duration::from_millis(3_000)
        );
        assert_eq!(
            timeout_for_path(Path::new("invoice.pdf"), &cfg),
            Duration::from_millis(8_000)
        );
        assert_eq!(
            timeout_for_path(Path::new("report.docx"), &cfg),
            Duration::from_millis(8_000)
        );
        assert_eq!(
            timeout_for_path(Path::new("bundle.zip"), &cfg),
            Duration::from_millis(8_000)
        );
    }
}
