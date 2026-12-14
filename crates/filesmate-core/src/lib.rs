pub mod ai;
pub mod classify;
pub mod config;
pub mod domain;
pub mod extract;
pub mod index;
pub mod insights;
pub mod journal;
pub mod naming;
pub mod pipeline;
pub mod safety;
pub mod watcher;

use std::path::{Path, PathBuf};

use crate::classify::{HabitStore, RuleStore};
use crate::config::AppPaths;
use crate::config::practice;
use crate::domain::{
    AppError, PracticeFolderResult, Proposal, RecoveryReport, RuleDraft, ScanFolderResponse,
};
use crate::extract::WorkerPool;
use crate::journal::MoveJournal;
use crate::pipeline::ScanFolderOptions;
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
    rules: RuleStore,
    habits: HabitStore,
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

        let rules = RuleStore::new(paths.rules_path());
        let habits = HabitStore::new(paths.habits_path());

        Ok(Self {
            paths,
            safety,
            journal,
            rules,
            habits,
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

    pub fn rules(&self) -> &RuleStore {
        &self.rules
    }

    pub fn habits(&self) -> &HabitStore {
        &self.habits
    }

    pub fn startup_recovery(&self) -> &RecoveryReport {
        &self.startup_recovery
    }

    /// Create or populate the onboarding Practice Folder outside FilesMate's protected app-data
    /// directory without overwriting existing files.
    pub fn create_practice_folder(
        &self,
        parent_dir: Option<&Path>,
    ) -> Result<PracticeFolderResult, AppError> {
        practice::create_practice_folder(&self.paths, &self.safety, parent_dir)
    }

    /// Run a dry-run folder scan producing `Proposal`s with full `DecisionTrace` and zero writes.
    pub async fn scan_folder(
        &self,
        worker: &WorkerPool,
        options: ScanFolderOptions,
    ) -> Result<ScanFolderResponse, AppError> {
        let rules = self.rules.list_rules()?;
        let habits = self.habits.list_habits()?;
        pipeline::scan_folder(&self.safety, &rules, &habits, worker, options).await
    }

    /// Preview in-place smart renames for a list of files with batch collision awareness.
    pub async fn preview_rename(
        &self,
        worker: &WorkerPool,
        paths: &[PathBuf],
        template: &str,
    ) -> Result<Vec<Proposal>, AppError> {
        let rules = self.rules.list_rules()?;
        let habits = self.habits.list_habits()?;
        pipeline::preview_rename(&self.safety, &rules, &habits, worker, paths, template).await
    }

    /// Dry-run test an unsaved rule draft against a folder without mutating the filesystem.
    pub async fn test_rule_against_folder(
        &self,
        worker: &WorkerPool,
        draft: &RuleDraft,
        folder_path: &Path,
    ) -> Result<Vec<Proposal>, AppError> {
        pipeline::test_rule_against_folder(&self.safety, worker, draft, folder_path).await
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
