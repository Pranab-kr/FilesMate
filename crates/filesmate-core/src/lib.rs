pub mod config;
pub mod domain;
pub mod journal;
pub mod safety;

use crate::config::AppPaths;
use crate::domain::{AppError, RecoveryReport};
use crate::journal::MoveJournal;
use crate::safety::{FileSafety, MoveExecConfig};

/// Primary headless entrypoint for the FilesMate core engine.
/// Opens `journal.db` (enforcing SQLite `>= 3.51.3`, WAL, `synchronous = FULL`,
/// `foreign_keys = ON`), runs embedded migrations, and executes startup crash
/// reconciliation before returning.
#[derive(Debug)]
pub struct FilesMateCore {
    paths: AppPaths,
    safety: FileSafety,
    journal: MoveJournal,
    startup_recovery: RecoveryReport,
}

impl FilesMateCore {
    pub fn open_default() -> Result<Self, AppError> {
        let paths = AppPaths::resolve()?;
        Self::open(paths)
    }

    /// Open `FilesMateCore` on a Tokio blocking worker thread so async runtimes
    /// (e.g., Tauri v2 command handlers) never stall reactor threads during WAL
    /// migrations or startup crash recovery.
    pub async fn open_async(paths: AppPaths) -> Result<Self, AppError> {
        tokio::task::spawn_blocking(move || Self::open(paths))
            .await
            .map_err(|err| AppError::Internal(format!("blocking open task failed: {err}")))?
    }

    pub fn open(paths: AppPaths) -> Result<Self, AppError> {
        let safety = FileSafety::new(paths.clone());
        Self::open_with_safety_and_config(paths, safety, MoveExecConfig::default())
    }

    pub fn open_with_safety(paths: AppPaths, safety: FileSafety) -> Result<Self, AppError> {
        Self::open_with_safety_and_config(paths, safety, MoveExecConfig::default())
    }

    pub fn open_with_safety_and_config(
        paths: AppPaths,
        safety: FileSafety,
        move_config: MoveExecConfig,
    ) -> Result<Self, AppError> {
        paths.ensure_dirs()?;
        let journal =
            MoveJournal::open_with_config(paths.journal_db_path(), safety.clone(), move_config)?;
        let startup_recovery = journal.reconcile_unfinished_ops()?;
        if startup_recovery.inspected_ops > 0 {
            tracing::info!(
                inspected = startup_recovery.inspected_ops,
                committed = startup_recovery.committed_ops,
                undone = startup_recovery.undone_ops,
                failed = startup_recovery.failed_ops,
                manual_review = startup_recovery.manual_review_ops,
                "FilesMateCore startup crash recovery completed"
            );
        }

        Ok(Self {
            paths,
            safety,
            journal,
            startup_recovery,
        })
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn safety(&self) -> &FileSafety {
        &self.safety
    }

    pub fn journal(&self) -> &MoveJournal {
        &self.journal
    }

    pub fn startup_recovery(&self) -> &RecoveryReport {
        &self.startup_recovery
    }

    pub fn core_version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }

    pub fn sqlite_version_number() -> i32 {
        rusqlite::version_number()
    }

    pub fn sqlite_version_string() -> &'static str {
        rusqlite::version()
    }
}
