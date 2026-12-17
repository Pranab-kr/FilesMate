use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{
    AppError, BatchId, BatchRecord, BatchSummary, DecisionTrace, EntryId, EvidenceItem,
    EvidenceSource, OperationId, OperationRecord, Proposal, RecoveryReport, RoutingDecision,
    SafetyBlockReason, SafetyWarning, TrashAuditRecord, UndoOptions, UndoReport, WatchMode,
};
use crate::journal::{recovery, undo};
use crate::safety::move_exec::execute_move_no_clobber_under_roots_bound;
use crate::safety::reparse::{
    DownloadOriginMetadata, delete_verified_staging_file, relative_subpath_under,
};
use crate::safety::{
    ChildProbe, CollisionStrategy, DirCreateOutcome, FileIdentity, FileSafety, MoveExecConfig,
    MoveOutcome, MoveWriteAheadHooks, PathCapMode, PinnedDir, RenameOutcome, ValidatedDestAnchor,
    extract_locked_extension, sanitize_filename, validate_dest_path,
    validate_dest_path_with_suffix,
};

/// Minimum required bundled SQLite version (`3.51.3`) to avoid the WAL-reset corruption bug.
pub const MIN_SQLITE_VERSION_NUMBER: i32 = 3_051_003;

const MIGRATION_0001_INIT: &str = include_str!("../../migrations/journal/0001_init.sql");
const MIGRATION_0002_UPGRADE_V1_TO_V2: &str =
    include_str!("../../migrations/journal/0002_upgrade_v1_to_v2.sql");
const CURRENT_SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Clone)]
pub struct MoveRequest {
    pub source_path: PathBuf,
    pub dest_path: PathBuf,
    pub proposal: Proposal,
    pub decision_trace: DecisionTrace,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OperationFailure {
    pub op_id: OperationId,
    pub source_path: String,
    pub dest_path: String,
    pub error_code: String,
    pub error_message: String,
}

#[derive(Debug, Clone)]
pub struct BatchExecutionResult {
    pub batch: BatchRecord,
    pub succeeded: Vec<OperationRecord>,
    pub failed: Vec<OperationFailure>,
    pub manual_review: Vec<OperationRecord>,
}

/// Internal raw row from `journal_ops` used by `store`, `recovery`, and `undo`.
#[derive(Debug, Clone)]
pub(crate) struct RawJournalOp {
    pub op_id: OperationId,
    pub batch_id: BatchId,
    pub seq_no: u32,
    pub op_kind: String,
    pub status: String,
    pub source_path: String,
    pub dest_path: String,
    pub restored_path: Option<String>,
    pub staging_path: Option<String>,
    pub retire_path: Option<String>,
    pub staging_identity: Option<String>,
    pub staging_committed: bool,
    pub undo_staging_committed: bool,
    pub mkdir_owned_verified: bool,
    pub source_blake3: Option<String>,
    pub undo_expected_blake3: Option<String>,
    pub source_identity: Option<String>,
    pub dest_identity: Option<String>,
    pub restored_identity: Option<String>,
    pub is_cross_device: bool,
    pub proposal_json: String,
    pub reason_json: String,
    pub conflict_reason: Option<String>,
    pub committed_at: Option<String>,
    pub undone_at: Option<String>,
}

impl RawJournalOp {
    pub(crate) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let op_id_str: String = row.get("op_id")?;
        let batch_id_str: String = row.get("batch_id")?;
        let op_id = op_id_str.parse::<OperationId>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let batch_id = batch_id_str.parse::<BatchId>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(e))
        })?;

        Ok(Self {
            op_id,
            batch_id,
            seq_no: row.get::<_, i64>("seq_no")? as u32,
            op_kind: row.get("op_kind")?,
            status: row.get("status")?,
            source_path: row.get("source_path")?,
            dest_path: row.get("dest_path")?,
            restored_path: row.get("restored_path")?,
            staging_path: row.get("staging_path")?,
            retire_path: row.get("retire_path")?,
            staging_identity: row.get("staging_identity")?,
            staging_committed: row.get::<_, i64>("staging_committed")? != 0,
            undo_staging_committed: row.get::<_, i64>("undo_staging_committed")? != 0,
            mkdir_owned_verified: row.get::<_, i64>("mkdir_owned_verified")? != 0,
            source_blake3: row.get("source_blake3")?,
            undo_expected_blake3: row.get("undo_expected_blake3")?,
            source_identity: row.get("source_identity")?,
            dest_identity: row.get("dest_identity")?,
            restored_identity: row.get("restored_identity")?,
            is_cross_device: row.get::<_, i64>("is_cross_device")? != 0,
            proposal_json: row.get("proposal_json")?,
            reason_json: row.get("reason_json")?,
            conflict_reason: row.get("conflict_reason")?,
            committed_at: row.get("committed_at")?,
            undone_at: row.get("undone_at")?,
        })
    }

    pub(crate) fn into_operation_record(self) -> Result<OperationRecord, AppError> {
        let proposal: Proposal = serde_json::from_str(&self.proposal_json)?;
        let decision_trace: DecisionTrace = serde_json::from_str(&self.reason_json)?;
        Ok(OperationRecord {
            op_id: self.op_id,
            batch_id: self.batch_id,
            seq_no: self.seq_no,
            op_kind: self.op_kind,
            status: self.status,
            source_path: self.source_path,
            dest_path: self.dest_path,
            restored_path: self.restored_path,
            source_blake3: self.source_blake3,
            is_cross_device: self.is_cross_device,
            proposal,
            decision_trace,
            conflict_reason: self.conflict_reason,
            committed_at: self.committed_at,
            undone_at: self.undone_at,
        })
    }
}

pub(crate) const SELECT_RAW_JOURNAL_OP: &str = "
    SELECT
        op_id, batch_id, seq_no, op_kind, status,
        source_path, dest_path, restored_path, staging_path, retire_path,
        staging_identity, staging_committed, undo_staging_committed, mkdir_owned_verified,
        source_blake3, undo_expected_blake3, source_identity, dest_identity, restored_identity,
        is_cross_device, proposal_json, reason_json, conflict_reason, committed_at, undone_at
    FROM journal_ops
";

/// SQLite WAL-backed Move & Undo Journal (`journal.db`, `synchronous = FULL`, `foreign_keys = ON`)
/// protected by an exclusive OS inter-instance file lock (`<db_path>.lock`) covering migrations,
/// startup crash reconciliation, and all active filesystem mutations (B15).
pub struct MoveJournal {
    _instance_lock: File,
    lock_path: PathBuf,
    conn: Mutex<Connection>,
    db_path: PathBuf,
    safety: FileSafety,
    move_config: MoveExecConfig,
}

impl std::fmt::Debug for MoveJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveJournal")
            .field("db_path", &self.db_path)
            .field("lock_path", &self.lock_path)
            .field("move_config", &self.move_config)
            .finish()
    }
}

impl MoveJournal {
    pub fn open(db_path: impl AsRef<Path>, safety: FileSafety) -> Result<Self, AppError> {
        Self::open_with_config(db_path, safety, MoveExecConfig::default())
    }

    pub fn open_with_config(
        db_path: impl AsRef<Path>,
        safety: FileSafety,
        move_config: MoveExecConfig,
    ) -> Result<Self, AppError> {
        verify_sqlite_min_version()?;

        let db_path = db_path.as_ref().to_path_buf();
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        // B15: Acquire exclusive OS inter-instance lock BEFORE opening SQLite, running
        // migrations, or executing startup crash reconciliation.
        let (instance_lock, lock_path) = acquire_journal_instance_lock(&db_path)?;

        let conn = Connection::open(&db_path)?;
        configure_journal_connection(&conn, true)?;
        run_migrations(&conn)?;

        Ok(Self {
            _instance_lock: instance_lock,
            lock_path,
            conn: Mutex::new(conn),
            db_path,
            safety,
            move_config,
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn safety(&self) -> &FileSafety {
        &self.safety
    }

    pub fn move_config(&self) -> &MoveExecConfig {
        &self.move_config
    }

    /// Production-safe readiness probe confirming SQLite WAL, `synchronous = FULL`, and
    /// `foreign_keys = ON` without exposing a raw SQLite handle (I4).
    pub fn is_wal_ready(&self) -> Result<bool, AppError> {
        let conn = self.lock_conn()?;
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
        let sync_level: i64 = conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
        let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
        Ok(mode.eq_ignore_ascii_case("wal") && sync_level == 2 && fk == 1)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_move_config(&mut self, config: MoveExecConfig) {
        self.move_config = config;
    }

    /// Run startup crash-reconciliation protocol under the exclusive connection and OS lock.
    pub fn reconcile_unfinished_ops(&self) -> Result<RecoveryReport, AppError> {
        let conn = self.lock_conn()?;
        recovery::reconcile_unfinished_ops(&conn, self.safety.allow_hydrated_cloud_files())
    }

    /// Test-only direct SQLite access for deterministic crash/schema fixtures (strictly gated
    /// out of production builds via `test-hooks`, I4).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_connection<F, T>(&self, f: F) -> Result<T, AppError>
    where
        F: FnOnce(&Connection) -> Result<T, AppError>,
    {
        let conn = self.lock_conn()?;
        f(&conn)
    }

    /// Execute a batch of file moves with strict write-ahead SQLite WAL durability,
    /// pre-flight source + destination + routing validation BEFORE any directory creation (B5, I6),
    /// topological `mkdir_created` tracking, and handle-based no-clobber / cross-volume moves.
    ///
    /// Automatic trigger sources (`"watcher"`, `"rule_run"`) fail closed to `WatchMode::QueueOnly`
    /// unless the caller explicitly supplies the folder's configured `WatchMode` via
    /// [`Self::execute_moves_with_policy`] (I6).
    pub fn execute_moves(
        &self,
        trigger_source: &str,
        watched_root: &Path,
        requests: Vec<MoveRequest>,
    ) -> Result<BatchExecutionResult, AppError> {
        let default_mode = match trigger_source {
            "watcher" | "rule_run" => WatchMode::QueueOnly,
            _ => WatchMode::AutoApplyHighConfidence,
        };
        self.execute_moves_with_policy(trigger_source, watched_root, default_mode, None, requests)
    }

    /// Execute a batch of file moves enforcing an explicit `WatchMode` (`QueueOnly` precedence, I6)
    /// and optional explicitly authorized cross-volume target root (`authorized_target_root`, B5).
    pub fn execute_moves_with_policy(
        &self,
        trigger_source: &str,
        watched_root: &Path,
        watch_mode: WatchMode,
        authorized_target_root: Option<&Path>,
        requests: Vec<MoveRequest>,
    ) -> Result<BatchExecutionResult, AppError> {
        self.execute_with_progress(
            trigger_source,
            watched_root,
            watch_mode,
            authorized_target_root,
            requests,
            |_, _, _, _| {},
        )
    }

    pub fn execute_with_progress(
        &self,
        trigger_source: &str,
        watched_root: &Path,
        watch_mode: WatchMode,
        authorized_target_root: Option<&Path>,
        requests: Vec<MoveRequest>,
        progress: impl FnMut(BatchId, usize, usize, &Path),
    ) -> Result<BatchExecutionResult, AppError> {
        self.execute_scoped(
            &self.safety,
            trigger_source,
            watched_root,
            watch_mode,
            authorized_target_root,
            requests,
            progress,
        )
    }

    /// Only the cleanup snapshot can opt into its scan depth. Ordinary moves
    /// and watcher batches retain their original top-level source policy.
    pub(crate) fn organize_scanned_duplicates(
        &self,
        root: &Path,
        requests: Vec<MoveRequest>,
    ) -> Result<BatchExecutionResult, AppError> {
        let safety = self
            .safety
            .clone()
            .with_max_depth(crate::pipeline::MAX_RECURSIVE_DEPTH);
        self.execute_scoped(
            &safety,
            "duplicate_cleanup",
            root,
            WatchMode::AutoApplyHighConfidence,
            None,
            requests,
            |_, _, _, _| {},
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_scoped(
        &self,
        source_safety: &FileSafety,
        trigger_source: &str,
        watched_root: &Path,
        watch_mode: WatchMode,
        authorized_target_root: Option<&Path>,
        requests: Vec<MoveRequest>,
        mut progress: impl FnMut(BatchId, usize, usize, &Path),
    ) -> Result<BatchExecutionResult, AppError> {
        let allow_cloud = self.safety.allow_hydrated_cloud_files();

        // Pre-validate watched_root (and optional authorized_target_root) via FileSafety BEFORE
        // writing anything or pinning handles.
        let root_check = self.safety.check_watch_root(watched_root);
        if !root_check.allowed {
            return Err(AppError::PathProtected {
                path: watched_root.to_string_lossy().into_owned(),
                reason: root_check
                    .reason
                    .unwrap_or(SafetyBlockReason::NotRegularFile),
            });
        }
        let watched_root_pin = PinnedDir::open_trusted_root(watched_root, allow_cloud)?;

        let target_root_pin = if let Some(target_root) = authorized_target_root {
            let target_check = self.safety.check_watch_root(target_root);
            if !target_check.allowed {
                return Err(AppError::PathProtected {
                    path: target_root.to_string_lossy().into_owned(),
                    reason: target_check
                        .reason
                        .unwrap_or(SafetyBlockReason::NotRegularFile),
                });
            }
            Some(PinnedDir::open_trusted_root(target_root, allow_cloud)?)
        } else {
            None
        };

        let is_explicit_user_approval = trigger_source == "review_approve";

        // B5 + I6: Pre-validate EVERY source path, routing decision (`QueueOnly` & standalone weak
        // project markers), extension-locked destination path, and `check_destination` STRICTLY
        // BEFORE collecting `missing_dirs` or creating ANY directory on disk!
        enum PrevalidatedRequest {
            Approved {
                req: MoveRequest,
                sanitized_dest_path: PathBuf,
                use_target_root: bool,
                preflight_warnings: Vec<SafetyWarning>,
            },
            Rejected {
                req: MoveRequest,
                routing_decision: RoutingDecision,
                safety_block: Option<SafetyBlockReason>,
                error_code: &'static str,
                error_message: String,
            },
        }

        let mut prevalidated = Vec::with_capacity(requests.len());
        let mut approved_dests: Vec<(PathBuf, bool)> = Vec::new();
        // B2/B6: Keep all policy-validated destination directory handles OPEN for the duration of
        // the batch (preventing kernel inode/FileIndex reuse!) and bind their verified identities.
        let mut held_dest_anchors: Vec<ValidatedDestAnchor> = Vec::new();
        let mut expected_dir_identities: HashMap<String, FileIdentity> = HashMap::new();
        expected_dir_identities.insert(
            normalized_dir_key(watched_root_pin.path()),
            watched_root_pin.identity().clone(),
        );
        if let Some(tr) = &target_root_pin {
            expected_dir_identities.insert(normalized_dir_key(tr.path()), tr.identity().clone());
        }

        for mut req in requests {
            // 1. Source safety check (NEVER overridden, even on review_approve).
            let src_safety = source_safety.check_path(&req.source_path, watched_root);
            if !src_safety.allowed {
                let reason = src_safety
                    .reason
                    .unwrap_or(SafetyBlockReason::NotRegularFile);
                let msg = format!("source blocked by FileSafety: {reason:?}");
                merge_warnings_into_trace(
                    &mut req.proposal,
                    &mut req.decision_trace,
                    &src_safety.warnings,
                );
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(reason),
                    error_code: "PATH_PROTECTED",
                    error_message: msg,
                });
                continue;
            }

            // 1b. B5: Confirm source actually exists as a regular file beneath `watched_root_pin`
            // BEFORE planning or creating ANY destination directory! Also capture sanitized
            // handle-relative download-origin metadata (`Zone.Identifier` / `user.xdg.origin.url`, I2),
            // surfacing any metadata inspection failure as a warning instead of discarding it!
            let src_probe_res =
                (|| -> Result<(Option<DownloadOriginMetadata>, Vec<SafetyWarning>), AppError> {
                    let (src_dir, src_leaf) = PinnedDir::open_parent_under_root(
                        &watched_root_pin,
                        &req.source_path,
                        allow_cloud,
                    )?;
                    match src_dir.probe_child(&src_leaf, allow_cloud)? {
                        ChildProbe::RegularFile(pinned_src) => {
                            match pinned_src.read_download_origin() {
                                Ok(origin) => Ok((origin, Vec::new())),
                                Err(err) => {
                                    tracing::warn!(
                                        path = %req.source_path.display(),
                                        error = %err,
                                        "download-origin metadata capture failed; recording warning"
                                    );
                                    Ok((
                                        None,
                                        vec![SafetyWarning::MetadataLossRiskCrossVolume {
                                            detail: format!(
                                                "failed to inspect download-origin metadata: {err}"
                                            ),
                                        }],
                                    ))
                                }
                            }
                        }
                        ChildProbe::Absent => Err(AppError::FileNotFound(
                            req.source_path.to_string_lossy().into_owned(),
                        )),
                        ChildProbe::SymlinkOrReparse { detail } => Err(AppError::PathProtected {
                            path: req.source_path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                        }),
                        ChildProbe::CloudPlaceholderDehydrated => Err(AppError::PathProtected {
                            path: req.source_path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::CloudPlaceholderDehydrated,
                        }),
                        ChildProbe::Directory { .. } | ChildProbe::OtherNonRegular => {
                            Err(AppError::PathProtected {
                                path: req.source_path.to_string_lossy().into_owned(),
                                reason: SafetyBlockReason::NotRegularFile,
                            })
                        }
                    }
                })();

            let (captured_origin, origin_warnings) = match src_probe_res {
                Ok(pair) => pair,
                Err(AppError::FileNotFound(missing_p)) => {
                    prevalidated.push(PrevalidatedRequest::Rejected {
                        req,
                        routing_decision: RoutingDecision::LeaveUntouched,
                        safety_block: None,
                        error_code: "FILE_NOT_FOUND",
                        error_message: format!("source file not found: {missing_p}"),
                    });
                    continue;
                }
                Err(AppError::PathProtected { reason, .. }) => {
                    let msg = format!("source blocked during live handle probe: {reason:?}");
                    prevalidated.push(PrevalidatedRequest::Rejected {
                        req,
                        routing_decision: RoutingDecision::BlockedSafety,
                        safety_block: Some(reason),
                        error_code: "PATH_PROTECTED",
                        error_message: msg,
                    });
                    continue;
                }
                Err(err) => {
                    prevalidated.push(PrevalidatedRequest::Rejected {
                        req,
                        routing_decision: RoutingDecision::LeaveUntouched,
                        safety_block: None,
                        error_code: error_code_str(&err),
                        error_message: err.to_string(),
                    });
                    continue;
                }
            };

            if let Some(origin) = captured_origin {
                record_download_origin_in_trace(
                    &mut req.proposal,
                    &mut req.decision_trace,
                    &origin,
                );
            }
            if !origin_warnings.is_empty() {
                merge_warnings_into_trace(
                    &mut req.proposal,
                    &mut req.decision_trace,
                    &origin_warnings,
                );
            }

            // 2. I6: Enforce QueueOnly & standalone weak project marker hold-for-review unless
            // this batch is an explicit user review approval (`review_approve`).
            if !is_explicit_user_approval {
                let effective_routing = FileSafety::enforce_routing(
                    watch_mode,
                    req.proposal.routing_decision,
                    &req.source_path,
                    &src_safety,
                );
                if effective_routing != RoutingDecision::AutoApply {
                    merge_warnings_into_trace(
                        &mut req.proposal,
                        &mut req.decision_trace,
                        &src_safety.warnings,
                    );
                    let (code, msg) = if watch_mode == WatchMode::QueueOnly {
                        (
                            "QUEUE_ONLY_MODE",
                            "folder is in QueueOnly mode; automatic moves are held for user review"
                                .to_string(),
                        )
                    } else if FileSafety::is_uncertain_project_marker_path(
                        &req.source_path,
                        &src_safety,
                    ) {
                        (
                            "HELD_UNCERTAIN_PROJECT_MARKER",
                            "standalone project manifest marker is held for user review"
                                .to_string(),
                        )
                    } else {
                        (
                            "HELD_FOR_REVIEW",
                            format!(
                                "proposal routing decision {:?} does not authorize automatic execution",
                                effective_routing
                            ),
                        )
                    };
                    prevalidated.push(PrevalidatedRequest::Rejected {
                        req,
                        routing_decision: effective_routing,
                        safety_block: None,
                        error_code: code,
                        error_message: msg,
                    });
                    continue;
                }
            }

            // 3. Validate source filename & destination parent/filename + B14 extension lock.
            let Some(src_name) = req.source_path.file_name().and_then(|n| n.to_str()) else {
                let reason = SafetyBlockReason::InvalidUtf8Filename;
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(reason),
                    error_code: "INVALID_UTF8",
                    error_message: "source filename is invalid UTF-8".into(),
                });
                continue;
            };
            let Some(dst_parent) = req.dest_path.parent() else {
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(SafetyBlockReason::PathEscapesAuthorizedRoot),
                    error_code: "VALIDATION_ERROR",
                    error_message: "destination path has no parent directory".into(),
                });
                continue;
            };
            let Some(dst_name) = req.dest_path.file_name().and_then(|n| n.to_str()) else {
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(SafetyBlockReason::InvalidUtf8Filename),
                    error_code: "INVALID_UTF8",
                    error_message: "destination filename is invalid UTF-8".into(),
                });
                continue;
            };

            let locked_ext = extract_locked_extension(src_name);
            let base_sanitized =
                sanitize_filename(dst_name, Some(locked_ext.as_deref().unwrap_or("")));
            let sanitized_dest_path = match validate_dest_path_with_suffix(
                dst_parent,
                &base_sanitized,
                "",
                PathCapMode::CurrentOs,
            ) {
                Ok(p) => p,
                Err(reason) => {
                    let msg = format!("destination path failed validation: {reason:?}");
                    prevalidated.push(PrevalidatedRequest::Rejected {
                        req,
                        routing_decision: RoutingDecision::BlockedSafety,
                        safety_block: Some(reason),
                        error_code: "PATH_VALIDATION",
                        error_message: msg,
                    });
                    continue;
                }
            };

            if req.decision_trace.preserve_filename
                && sanitized_dest_path.file_name() != req.source_path.file_name()
            {
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::HoldForReview,
                    safety_block: None,
                    error_code: "VALIDATION_ERROR",
                    error_message: "This file cannot be moved without changing its name.".into(),
                });
                continue;
            }

            // 4. B5 + B2/B6: Validate destination strictly via `check_destination_with_anchor`
            // BEFORE any mkdir, holding the verified directory anchor open and binding its identity!
            let (dst_safety, dest_anchor) = self.safety.check_destination_with_anchor(
                &sanitized_dest_path,
                watched_root,
                authorized_target_root,
            );
            if !dst_safety.allowed {
                let reason = dst_safety
                    .reason
                    .unwrap_or(SafetyBlockReason::PathEscapesAuthorizedRoot);
                let msg = format!("destination blocked by FileSafety: {reason:?}");
                merge_warnings_into_trace(
                    &mut req.proposal,
                    &mut req.decision_trace,
                    &dst_safety.warnings,
                );
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(reason),
                    error_code: "PATH_PROTECTED",
                    error_message: msg,
                });
                continue;
            }

            if let Some(anchor) = dest_anchor {
                expected_dir_identities.insert(
                    normalized_dir_key(anchor.pinned_dir.path()),
                    anchor.pinned_dir.identity().clone(),
                );
                held_dest_anchors.push(anchor);
            }

            // Determine which pinned trusted root owns `sanitized_dest_path`.
            let use_target_root = if relative_subpath_under(
                watched_root_pin.path(),
                sanitized_dest_path.parent().unwrap_or(watched_root),
            )
            .is_some()
            {
                false
            } else if target_root_pin.as_ref().is_some_and(|tr| {
                relative_subpath_under(tr.path(), sanitized_dest_path.parent().unwrap_or(tr.path()))
                    .is_some()
            }) {
                true
            } else {
                let reason = SafetyBlockReason::PathEscapesAuthorizedRoot;
                prevalidated.push(PrevalidatedRequest::Rejected {
                    req,
                    routing_decision: RoutingDecision::BlockedSafety,
                    safety_block: Some(reason),
                    error_code: "PATH_PROTECTED",
                    error_message: "destination escapes authorized roots".into(),
                });
                continue;
            };

            let mut preflight_warnings = src_safety.warnings;
            for w in origin_warnings {
                if !preflight_warnings.contains(&w) {
                    preflight_warnings.push(w);
                }
            }
            for w in dst_safety.warnings {
                if !preflight_warnings.contains(&w) {
                    preflight_warnings.push(w);
                }
            }
            merge_warnings_into_trace(
                &mut req.proposal,
                &mut req.decision_trace,
                &preflight_warnings,
            );
            approved_dests.push((sanitized_dest_path.clone(), use_target_root));
            prevalidated.push(PrevalidatedRequest::Approved {
                req,
                sanitized_dest_path,
                use_target_root,
                preflight_warnings,
            });
        }

        let conn = self.lock_conn()?;
        let batch_id = BatchId::new();
        let now = Utc::now().to_rfc3339();
        let watched_root_str = watched_root.to_string_lossy().into_owned();
        let summary_json = match authorized_target_root {
            Some(tr) => serde_json::json!({
                "authorizedTargetRoot": tr.to_string_lossy().into_owned()
            })
            .to_string(),
            None => "{}".to_string(),
        };

        // Collect ONLY missing target directories for APPROVED moves, probing strictly beneath
        // the pinned trusted root(s) (NEVER unpinned Path::exists(), B2 + B5).
        let missing_dirs = collect_missing_dirs_under_roots(
            &watched_root_pin,
            target_root_pin.as_ref(),
            &approved_dests,
            allow_cloud,
        )?;

        let total_ops = (missing_dirs.len() + prevalidated.len()) as u32;

        // Phase 1: Insert batch (`planning`) + all `planned` ops (and pre-flight rejected rows) in
        // strict topological order.
        struct PlannedMoveItem {
            op_id: OperationId,
            entry_id: EntryId,
            req: MoveRequest,
            sanitized_dest_path: PathBuf,
            use_target_root: bool,
            preflight_warnings: Vec<SafetyWarning>,
        }

        let mut planned_mkdirs: Vec<(OperationId, PathBuf, bool)> =
            Vec::with_capacity(missing_dirs.len());
        let mut planned_moves: Vec<PlannedMoveItem> = Vec::new();
        let mut failed = Vec::new();

        {
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO batches (batch_id, trigger_source, watched_root, status, total_ops, summary_json, created_at)
                 VALUES (?1, ?2, ?3, 'planning', ?4, ?5, ?6)",
                params![
                    batch_id.to_string(),
                    trigger_source,
                    watched_root_str,
                    total_ops as i64,
                    summary_json,
                    now
                ],
            )?;

            let mut seq_no: u32 = 1;
            let mkdir_proposal_placeholder =
                serde_json::to_string(&synthetic_mkdir_proposal(watched_root))?;
            let mkdir_trace_placeholder = serde_json::to_string(&DecisionTrace::minimal(
                crate::domain::FileCategory::Other,
                1.0,
                RoutingDecision::AutoApply,
                "mkdir",
            ))?;

            for (dir_path, use_target_root) in missing_dirs {
                let op_id = OperationId::new();
                tx.execute(
                    "INSERT INTO journal_ops (
                        op_id, batch_id, entry_id, seq_no, op_kind, status,
                        source_path, dest_path, proposal_json, reason_json, created_at
                    ) VALUES (?1, ?2, NULL, ?3, 'mkdir_created', 'planned', '', ?4, ?5, ?6, ?7)",
                    params![
                        op_id.to_string(),
                        batch_id.to_string(),
                        seq_no as i64,
                        dir_path.to_string_lossy().into_owned(),
                        mkdir_proposal_placeholder,
                        mkdir_trace_placeholder,
                        now
                    ],
                )?;
                planned_mkdirs.push((op_id, dir_path, use_target_root));
                seq_no += 1;
            }

            for item in prevalidated {
                match item {
                    PrevalidatedRequest::Approved {
                        req,
                        sanitized_dest_path,
                        use_target_root,
                        preflight_warnings,
                    } => {
                        let entry_id = EntryId::new();
                        let op_id = OperationId::new();
                        let proposal_json = serde_json::to_string(&req.proposal)?;
                        let reason_json = serde_json::to_string(&req.decision_trace)?;

                        tx.execute(
                            "INSERT INTO entries (
                                entry_id, batch_id, original_path, proposed_dest_path,
                                category, confidence, routing_decision, safety_block_json,
                                proposal_json, reason_json, created_at
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10)",
                            params![
                                entry_id.to_string(),
                                batch_id.to_string(),
                                req.source_path.to_string_lossy().into_owned(),
                                sanitized_dest_path.to_string_lossy().into_owned(),
                                req.proposal.category.as_db_str(),
                                req.proposal.confidence as f64,
                                req.proposal.routing_decision.as_db_str(),
                                proposal_json,
                                reason_json,
                                now
                            ],
                        )?;

                        tx.execute(
                            "INSERT INTO journal_ops (
                                op_id, batch_id, entry_id, seq_no, op_kind, status,
                                source_path, dest_path, proposal_json, reason_json, created_at
                            ) VALUES (?1, ?2, ?3, ?4, 'move_rename', 'planned', ?5, ?6, ?7, ?8, ?9)",
                            params![
                                op_id.to_string(),
                                batch_id.to_string(),
                                entry_id.to_string(),
                                seq_no as i64,
                                req.source_path.to_string_lossy().into_owned(),
                                sanitized_dest_path.to_string_lossy().into_owned(),
                                proposal_json,
                                reason_json,
                                now
                            ],
                        )?;
                        planned_moves.push(PlannedMoveItem {
                            op_id,
                            entry_id,
                            req,
                            sanitized_dest_path,
                            use_target_root,
                            preflight_warnings,
                        });
                        seq_no += 1;
                    }
                    PrevalidatedRequest::Rejected {
                        req,
                        routing_decision,
                        safety_block,
                        error_code,
                        error_message,
                    } => {
                        let entry_id = EntryId::new();
                        let op_id = OperationId::new();
                        let src_str = req.source_path.to_string_lossy().into_owned();
                        let dst_str = req.dest_path.to_string_lossy().into_owned();
                        let proposal_json = serde_json::to_string(&req.proposal)?;
                        let reason_json = serde_json::to_string(&req.decision_trace)?;
                        let safety_block_json = safety_block
                            .as_ref()
                            .map(serde_json::to_string)
                            .transpose()?;

                        tx.execute(
                            "INSERT INTO entries (
                                entry_id, batch_id, original_path, proposed_dest_path,
                                category, confidence, routing_decision, safety_block_json,
                                proposal_json, reason_json, created_at
                            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                            params![
                                entry_id.to_string(),
                                batch_id.to_string(),
                                src_str,
                                dst_str,
                                req.proposal.category.as_db_str(),
                                req.proposal.confidence as f64,
                                routing_decision.as_db_str(),
                                safety_block_json,
                                proposal_json,
                                reason_json,
                                now
                            ],
                        )?;

                        tx.execute(
                            "INSERT INTO journal_ops (
                                op_id, batch_id, entry_id, seq_no, op_kind, status,
                                source_path, dest_path, proposal_json, reason_json,
                                error_code, error_message, created_at
                            ) VALUES (?1, ?2, ?3, ?4, 'move_rename', 'failed', ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                            params![
                                op_id.to_string(),
                                batch_id.to_string(),
                                entry_id.to_string(),
                                seq_no as i64,
                                src_str,
                                dst_str,
                                proposal_json,
                                reason_json,
                                error_code,
                                error_message,
                                now
                            ],
                        )?;
                        failed.push(OperationFailure {
                            op_id,
                            source_path: src_str,
                            dest_path: dst_str,
                            error_code: error_code.to_string(),
                            error_message,
                        });
                        seq_no += 1;
                    }
                }
            }

            tx.execute(
                "UPDATE batches SET status = 'executing' WHERE batch_id = ?1",
                params![batch_id.to_string()],
            )?;
            tx.commit()?;
        }

        let mut succeeded = Vec::new();
        let mut manual_review = Vec::new();

        // Test seam right after policy validation and before mkdir / move execution (B2/B6).
        if let Some((first_dest, _)) = approved_dests.first() {
            self.move_config
                .run_after_policy_before_exec(first_dest.parent().unwrap_or(watched_root));
        }

        // Phase 2: Execute planned `mkdir_created` ops in strict parent -> child order through
        // the pinned trusted root handle (`open_parent_under_root` + identity binding + `create_dir_exclusive`).
        for (op_id, dir_path, use_target_root) in planned_mkdirs {
            let started_at = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops SET status = 'in_progress', started_at = ?1 WHERE op_id = ?2",
                params![started_at, op_id.to_string()],
            )?;

            let root_pin = if use_target_root {
                target_root_pin.as_ref().unwrap_or(&watched_root_pin)
            } else {
                &watched_root_pin
            };
            let expected_parent_id = dir_path
                .parent()
                .and_then(|p| expected_dir_identities.get(&normalized_dir_key(p)));

            match create_dir_owned_under_root(root_pin, &dir_path, expected_parent_id, allow_cloud)
            {
                Ok(DirCreateOutcome::Created(dir_identity)) => {
                    expected_dir_identities
                        .insert(normalized_dir_key(&dir_path), dir_identity.clone());
                    let committed_at = Utc::now().to_rfc3339();
                    let tx = conn.unchecked_transaction()?;
                    tx.execute(
                        "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                         VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                        params![
                            op_id.to_string(),
                            dir_path.to_string_lossy().into_owned(),
                            batch_id.to_string(),
                            dir_identity.to_db_string(),
                            committed_at
                        ],
                    )?;
                    tx.execute(
                        "UPDATE journal_ops
                         SET mkdir_owned_verified = 1, dest_identity = ?1, status = 'committed', committed_at = ?2
                         WHERE op_id = ?3",
                        params![dir_identity.to_db_string(), committed_at, op_id.to_string()],
                    )?;
                    tx.commit()?;
                }
                Ok(DirCreateOutcome::AlreadyExists) => {
                    // NEVER adopt an already-existing directory into `created_dirs` or
                    // `expected_dir_identities` (it was created externally after policy validation!).
                    conn.execute(
                        "UPDATE journal_ops
                         SET status = 'failed', error_code = 'DIR_ALREADY_EXISTED',
                             error_message = 'directory already existed before FilesMate mkdir'
                         WHERE op_id = ?1",
                        params![op_id.to_string()],
                    )?;
                }
                Err(AppError::ManualReviewRequired(reason)) => {
                    // B11: mkdir succeeded on disk, but post-create verification/fsync failed!
                    conn.execute(
                        "UPDATE journal_ops
                         SET status = 'needs_manual_review', conflict_reason = ?1
                         WHERE op_id = ?2",
                        params![reason, op_id.to_string()],
                    )?;
                }
                Err(err) => {
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'MKDIR_FAILED', error_message = ?1 WHERE op_id = ?2",
                        params![err.to_string(), op_id.to_string()],
                    )?;
                }
            }
        }

        // Phase 3: Execute each pre-validated `move_rename` op with strict write-ahead persistence.
        let total = planned_moves.len();
        for (completed, mut item) in planned_moves.into_iter().enumerate() {
            progress(batch_id, completed, total, &item.req.source_path);
            let op_id = item.op_id;
            let src_str = item.req.source_path.to_string_lossy().into_owned();
            let dst_str = item.sanitized_dest_path.to_string_lossy().into_owned();

            // Pin source strictly via `watched_root_pin` & compute full 64-hex BLAKE3 + OS
            // identity BEFORE transitioning `planned` -> `in_progress`.
            let preflight = (|| -> Result<(FileIdentity, String, u64, i64), AppError> {
                let (src_dir, src_name) = PinnedDir::open_parent_under_root(
                    &watched_root_pin,
                    &item.req.source_path,
                    allow_cloud,
                )?;
                let mut pinned = src_dir.open_file_read_locked(&src_name, allow_cloud)?;
                let stat = pinned.live_stat()?;
                let (blake3_hex, _) = pinned.compute_blake3()?;
                let trace = &item.req.decision_trace;
                if trace
                    .preview_blake3
                    .as_ref()
                    .is_some_and(|expected| expected != &blake3_hex)
                    || trace
                        .preview_stamp
                        .as_ref()
                        .is_some_and(|stamp| *stamp != stat.preview_stamp())
                    || pinned.live_stat()? != stat
                {
                    return Err(AppError::FileLocked(format!(
                        "{} changed since preview. Scan again.",
                        src_str
                    )));
                }
                Ok((stat.identity, blake3_hex, stat.size, stat.mtime_ns))
            })();

            let (source_identity, source_blake3, file_size, file_mtime) = match preflight {
                Ok(v) => v,
                Err(err) => {
                    let err_code = error_code_str(&err);
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = ?1, error_message = ?2 WHERE op_id = ?3",
                        params![err_code, err.to_string(), op_id.to_string()],
                    )?;
                    failed.push(OperationFailure {
                        op_id,
                        source_path: src_str,
                        dest_path: dst_str,
                        error_code: err_code.to_string(),
                        error_message: err.to_string(),
                    });
                    continue;
                }
            };

            // Mandatory Write-Ahead Commit: persist 64-hex `source_blake3`, `source_identity`,
            // `dest_path`, and transition `planned` -> `in_progress` BEFORE any OS move syscall!
            let started_at = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'in_progress',
                     dest_path = ?1,
                     source_blake3 = ?2,
                     source_identity = ?3,
                     file_size = ?4,
                     file_mtime = ?5,
                     started_at = ?6
                 WHERE op_id = ?7",
                params![
                    dst_str,
                    source_blake3,
                    source_identity.to_db_string(),
                    file_size as i64,
                    file_mtime,
                    started_at,
                    op_id.to_string()
                ],
            )?;

            let dst_root_pin = if item.use_target_root {
                target_root_pin.as_ref().unwrap_or(&watched_root_pin)
            } else {
                &watched_root_pin
            };

            // B2/B6: Require a verified destination parent FileIdentity from either
            // `check_destination_with_anchor` or FilesMate's own tracked `mkdir_created`!
            let expected_dst_parent_id = item
                .sanitized_dest_path
                .parent()
                .and_then(|p| expected_dir_identities.get(&normalized_dir_key(p)));
            let Some(expected_dst_parent_id) = expected_dst_parent_id else {
                let msg = format!(
                    "destination parent '{}' was not validated by policy or created by FilesMate",
                    item.sanitized_dest_path
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                );
                conn.execute(
                    "UPDATE journal_ops SET status = 'failed', error_code = 'PATH_PROTECTED', error_message = ?1 WHERE op_id = ?2",
                    params![msg, op_id.to_string()],
                )?;
                failed.push(OperationFailure {
                    op_id,
                    source_path: src_str,
                    dest_path: dst_str,
                    error_code: "PATH_PROTECTED".into(),
                    error_message: msg,
                });
                continue;
            };

            let mut hooks = ForwardJournalHooks {
                conn: &conn,
                op_id,
                mutation_published: false,
            };

            match execute_move_no_clobber_under_roots_bound(
                &op_id.to_string(),
                Some(&watched_root_pin),
                &item.req.source_path,
                Some(dst_root_pin),
                &item.sanitized_dest_path,
                Some(expected_dst_parent_id),
                &source_identity,
                &source_blake3,
                if item.req.decision_trace.preserve_filename {
                    CollisionStrategy::NoSuffixFailClosed
                } else {
                    CollisionStrategy::DeterministicNumericSuffix
                },
                &self.move_config,
                &mut hooks,
            ) {
                Ok(MoveOutcome::Committed {
                    final_dest_path,
                    dest_identity,
                    is_cross_device,
                    warnings,
                    ..
                }) => {
                    // I2: Persist any move/origin metadata warnings into proposal & DecisionTrace!
                    if !warnings.is_empty() || !item.preflight_warnings.is_empty() {
                        merge_warnings_into_trace(
                            &mut item.req.proposal,
                            &mut item.req.decision_trace,
                            &warnings,
                        );
                        persist_updated_trace(
                            &conn,
                            op_id,
                            Some(item.entry_id),
                            &item.req.proposal,
                            &item.req.decision_trace,
                        )?;
                    }

                    let committed_at = Utc::now().to_rfc3339();
                    conn.execute(
                        "UPDATE journal_ops
                         SET status = 'committed',
                             dest_path = ?1,
                             dest_identity = ?2,
                             is_cross_device = ?3,
                             committed_at = ?4
                         WHERE op_id = ?5",
                        params![
                            final_dest_path.to_string_lossy().into_owned(),
                            dest_identity.to_db_string(),
                            i64::from(is_cross_device),
                            committed_at,
                            op_id.to_string()
                        ],
                    )?;
                    let rec = fetch_raw_op(&conn, op_id)?.into_operation_record()?;
                    succeeded.push(rec);
                }
                Ok(MoveOutcome::NeedsManualReview {
                    final_dest_path,
                    dest_identity,
                    is_cross_device,
                    conflict_reason,
                    warnings,
                }) => {
                    if !warnings.is_empty() || !item.preflight_warnings.is_empty() {
                        merge_warnings_into_trace(
                            &mut item.req.proposal,
                            &mut item.req.decision_trace,
                            &warnings,
                        );
                        persist_updated_trace(
                            &conn,
                            op_id,
                            Some(item.entry_id),
                            &item.req.proposal,
                            &item.req.decision_trace,
                        )?;
                    }

                    conn.execute(
                        "UPDATE journal_ops
                         SET status = 'needs_manual_review',
                             dest_path = ?1,
                             dest_identity = COALESCE(?2, dest_identity),
                             is_cross_device = ?3,
                             conflict_reason = ?4
                         WHERE op_id = ?5",
                        params![
                            final_dest_path.to_string_lossy().into_owned(),
                            dest_identity.map(|id| id.to_db_string()),
                            i64::from(is_cross_device),
                            conflict_reason,
                            op_id.to_string()
                        ],
                    )?;
                    let rec = fetch_raw_op(&conn, op_id)?.into_operation_record()?;
                    manual_review.push(rec);
                }
                Ok(MoveOutcome::CollisionSkipped { occupied_path }) => {
                    let msg = format!(
                        "A file already exists at {}. The original stayed in place.",
                        occupied_path.display()
                    );
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'COLLISION_UNRESOLVED', error_message = ?1 WHERE op_id = ?2",
                        params![msg, op_id.to_string()],
                    )?;
                    failed.push(OperationFailure {
                        op_id,
                        source_path: src_str,
                        dest_path: occupied_path.to_string_lossy().into_owned(),
                        error_code: "COLLISION_UNRESOLVED".into(),
                        error_message: msg,
                    });
                }
                Err(err) => {
                    // B11: NEVER downgrade post-mutation or ManualReviewRequired errors to `failed`!
                    if hooks.mutation_published || matches!(err, AppError::ManualReviewRequired(_))
                    {
                        let conflict = format!("post_mutation_error: {err}");
                        conn.execute(
                            "UPDATE journal_ops
                             SET status = 'needs_manual_review', conflict_reason = ?1
                             WHERE op_id = ?2",
                            params![conflict, op_id.to_string()],
                        )?;
                        let rec = fetch_raw_op(&conn, op_id)?.into_operation_record()?;
                        manual_review.push(rec);
                    } else {
                        let err_code = error_code_str(&err);
                        conn.execute(
                            "UPDATE journal_ops SET status = 'failed', error_code = ?1, error_message = ?2 WHERE op_id = ?3",
                            params![err_code, err.to_string(), op_id.to_string()],
                        )?;
                        failed.push(OperationFailure {
                            op_id,
                            source_path: src_str,
                            dest_path: dst_str,
                            error_code: err_code.to_string(),
                            error_message: err.to_string(),
                        });
                    }
                }
            }
        }

        // Release policy-validated directory anchors only after all moves complete.
        drop(held_dest_anchors);

        recompute_batch_status(&conn, batch_id)?;
        let batch = fetch_batch_record(&conn, batch_id)?;

        Ok(BatchExecutionResult {
            batch,
            succeeded,
            failed,
            manual_review,
        })
    }

    /// Exclusively create, write, BLAKE3-verify, and atomically publish a derivative output file
    /// (e.g., split PDF segment) with full write-ahead WAL provenance (B7).
    ///
    /// NEVER adopts or overwrites pre-existing files on disk!
    #[allow(clippy::too_many_arguments)]
    pub fn publish_created_output(
        &self,
        trigger_source: &str,
        watched_root: &Path,
        source_path: &Path,
        output_path: &Path,
        bytes: &[u8],
        proposal: Proposal,
        decision_trace: DecisionTrace,
    ) -> Result<(BatchRecord, OperationRecord), AppError> {
        let conn = self.lock_conn()?;
        self.publish_output_locked(
            &conn,
            None,
            trigger_source,
            watched_root,
            source_path,
            output_path,
            bytes,
            proposal,
            decision_trace,
        )
    }

    /// Serialize publication and undo across the whole group. Each output
    /// retains its own durable intent and verified staging identity.
    pub(crate) fn publish_split(
        &self,
        root: &Path,
        source: &Path,
        outputs: Vec<(PathBuf, Vec<u8>, Proposal)>,
    ) -> Result<BatchId, AppError> {
        let conn = self.lock_conn()?;
        let mut batch = None;
        for (path, data, proposal) in outputs {
            let trace = proposal.decision_trace.clone();
            match self.publish_output_locked(
                &conn,
                batch,
                "pdf_split",
                root,
                source,
                &path,
                &data,
                proposal,
                trace,
            ) {
                Ok((record, _)) => batch = Some(record.batch_id),
                Err(e) => {
                    if let Some(id) = batch {
                        undo::undo_batch(
                            &conn,
                            &self.safety,
                            &self.move_config,
                            id,
                            UndoOptions::default(),
                        )?;
                    }
                    return Err(e);
                }
            }
        }
        batch.ok_or_else(|| AppError::ValidationError("Empty PDF split".into()))
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_output_locked(
        &self,
        conn: &Connection,
        existing: Option<BatchId>,
        trigger_source: &str,
        watched_root: &Path,
        source_path: &Path,
        output_path: &Path,
        bytes: &[u8],
        proposal: Proposal,
        decision_trace: DecisionTrace,
    ) -> Result<(BatchRecord, OperationRecord), AppError> {
        let allow_cloud = self.safety.allow_hydrated_cloud_files();

        // 1. Validate watched_root, source_path, and destination path BEFORE creating anything.
        let root_check = self.safety.check_watch_root(watched_root);
        if !root_check.allowed {
            return Err(AppError::PathProtected {
                path: watched_root.to_string_lossy().into_owned(),
                reason: root_check
                    .reason
                    .unwrap_or(SafetyBlockReason::NotRegularFile),
            });
        }
        let src_check = self.safety.check_path(source_path, watched_root);
        if !src_check.allowed {
            return Err(AppError::PathProtected {
                path: source_path.to_string_lossy().into_owned(),
                reason: src_check
                    .reason
                    .unwrap_or(SafetyBlockReason::NotRegularFile),
            });
        }

        let dst_parent = output_path
            .parent()
            .ok_or_else(|| AppError::ValidationError("output_path missing parent".into()))?;
        let dst_name_raw = output_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| AppError::PathProtected {
                path: output_path.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::InvalidUtf8Filename,
            })?;
        let sanitized_output_path =
            validate_dest_path(dst_parent, dst_name_raw, PathCapMode::CurrentOs).map_err(
                |reason| AppError::PathProtected {
                    path: output_path.to_string_lossy().into_owned(),
                    reason,
                },
            )?;

        if relative_subpath_under(source_path, &sanitized_output_path)
            .is_some_and(|rel| rel.as_os_str().is_empty())
        {
            return Err(AppError::ValidationError(
                "create_output destination must not equal source_path".into(),
            ));
        }

        let (dst_check, dest_anchor) =
            self.safety
                .check_destination_with_anchor(&sanitized_output_path, watched_root, None);
        if !dst_check.allowed {
            return Err(AppError::PathProtected {
                path: sanitized_output_path.to_string_lossy().into_owned(),
                reason: dst_check
                    .reason
                    .unwrap_or(SafetyBlockReason::PathEscapesAuthorizedRoot),
            });
        }

        let watched_root_pin = PinnedDir::open_trusted_root(watched_root, allow_cloud)?;
        let mut expected_dir_identities: HashMap<String, FileIdentity> = HashMap::new();
        expected_dir_identities.insert(
            normalized_dir_key(watched_root_pin.path()),
            watched_root_pin.identity().clone(),
        );
        if let Some(ref anchor) = dest_anchor {
            expected_dir_identities.insert(
                normalized_dir_key(anchor.pinned_dir.path()),
                anchor.pinned_dir.identity().clone(),
            );
        }
        let missing_dirs = collect_missing_dirs_under_roots(
            &watched_root_pin,
            None,
            &[(sanitized_output_path.clone(), false)],
            allow_cloud,
        )?;

        let batch_id = existing.unwrap_or_default();
        let op_id = OperationId::new();
        let entry_id = EntryId::new();
        let now = Utc::now().to_rfc3339();
        let proposal_json = serde_json::to_string(&proposal)?;
        let reason_json = serde_json::to_string(&decision_trace)?;
        let total_ops = (missing_dirs.len() + 1) as u32;

        // 2. Plan batch, any missing mkdir_created ops, and the planned create_output op.
        let mut planned_mkdirs = Vec::with_capacity(missing_dirs.len());
        {
            let tx = conn.unchecked_transaction()?;
            let mut seq_no: u32 = if existing.is_some() {
                tx.query_row("UPDATE batches SET total_ops=total_ops+?1 WHERE batch_id=?2 RETURNING total_ops-?1+1",
                    params![total_ops,batch_id.to_string()],|r|r.get(0))?
            } else {
                tx.execute(
                "INSERT INTO batches (batch_id, trigger_source, watched_root, status, total_ops, created_at)
                 VALUES (?1, ?2, ?3, 'planning', ?4, ?5)",
                params![
                    batch_id.to_string(),
                    trigger_source,
                    watched_root.to_string_lossy().into_owned(),
                    total_ops as i64,
                    now
                ],
            )?;

                1
            };
            let mkdir_proposal = serde_json::to_string(&synthetic_mkdir_proposal(watched_root))?;
            let mkdir_trace = serde_json::to_string(&DecisionTrace::minimal(
                crate::domain::FileCategory::Other,
                1.0,
                RoutingDecision::AutoApply,
                "mkdir",
            ))?;

            for (dir_path, _) in missing_dirs {
                let dir_op_id = OperationId::new();
                tx.execute(
                    "INSERT INTO journal_ops (
                        op_id, batch_id, entry_id, seq_no, op_kind, status,
                        source_path, dest_path, proposal_json, reason_json, created_at
                    ) VALUES (?1, ?2, NULL, ?3, 'mkdir_created', 'planned', '', ?4, ?5, ?6, ?7)",
                    params![
                        dir_op_id.to_string(),
                        batch_id.to_string(),
                        seq_no as i64,
                        dir_path.to_string_lossy().into_owned(),
                        mkdir_proposal,
                        mkdir_trace,
                        now
                    ],
                )?;
                planned_mkdirs.push((dir_op_id, dir_path));
                seq_no += 1;
            }

            tx.execute(
                "INSERT INTO entries (
                    entry_id, batch_id, original_path, proposed_dest_path,
                    category, confidence, routing_decision, safety_block_json,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10)",
                params![
                    entry_id.to_string(),
                    batch_id.to_string(),
                    source_path.to_string_lossy().into_owned(),
                    sanitized_output_path.to_string_lossy().into_owned(),
                    proposal.category.as_db_str(),
                    proposal.confidence as f64,
                    proposal.routing_decision.as_db_str(),
                    proposal_json,
                    reason_json,
                    now
                ],
            )?;

            tx.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, entry_id, seq_no, op_kind, status,
                    source_path, dest_path, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, ?3, ?4, 'create_output', 'planned', ?5, ?6, ?7, ?8, ?9)",
                params![
                    op_id.to_string(),
                    batch_id.to_string(),
                    entry_id.to_string(),
                    seq_no as i64,
                    source_path.to_string_lossy().into_owned(),
                    sanitized_output_path.to_string_lossy().into_owned(),
                    proposal_json,
                    reason_json,
                    now
                ],
            )?;

            tx.execute(
                "UPDATE batches SET status = 'executing' WHERE batch_id = ?1",
                params![batch_id.to_string()],
            )?;
            tx.commit()?;
        }

        // 3. Execute tracked mkdir_created ops strictly beneath `watched_root_pin`.
        for (dir_op_id, dir_path) in planned_mkdirs {
            let started_at = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops SET status = 'in_progress', started_at = ?1 WHERE op_id = ?2",
                params![started_at, dir_op_id.to_string()],
            )?;
            let expected_parent_id = dir_path
                .parent()
                .and_then(|p| expected_dir_identities.get(&normalized_dir_key(p)));
            match create_dir_owned_under_root(
                &watched_root_pin,
                &dir_path,
                expected_parent_id,
                allow_cloud,
            ) {
                Ok(DirCreateOutcome::Created(dir_identity)) => {
                    expected_dir_identities
                        .insert(normalized_dir_key(&dir_path), dir_identity.clone());
                    let committed_at = Utc::now().to_rfc3339();
                    let tx = conn.unchecked_transaction()?;
                    tx.execute(
                        "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                         VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                        params![
                            dir_op_id.to_string(),
                            dir_path.to_string_lossy().into_owned(),
                            batch_id.to_string(),
                            dir_identity.to_db_string(),
                            committed_at
                        ],
                    )?;
                    tx.execute(
                        "UPDATE journal_ops
                         SET mkdir_owned_verified = 1, dest_identity = ?1, status = 'committed', committed_at = ?2
                         WHERE op_id = ?3",
                        params![
                            dir_identity.to_db_string(),
                            committed_at,
                            dir_op_id.to_string()
                        ],
                    )?;
                    tx.commit()?;
                }
                Ok(DirCreateOutcome::AlreadyExists) => {
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'DIR_ALREADY_EXISTED',
                         error_message = 'directory already existed before FilesMate mkdir' WHERE op_id = ?1",
                        params![dir_op_id.to_string()],
                    )?;
                }
                Err(AppError::ManualReviewRequired(reason)) => {
                    conn.execute(
                        "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                        params![reason, dir_op_id.to_string()],
                    )?;
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'MKDIR_FAILED', error_message = ?1 WHERE op_id = ?2",
                        params![reason, op_id.to_string()],
                    )?;
                    recompute_batch_status(conn, batch_id)?;
                    return Err(AppError::ManualReviewRequired(reason));
                }
                Err(err) => {
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'MKDIR_FAILED', error_message = ?1 WHERE op_id = ?2",
                        params![err.to_string(), dir_op_id.to_string()],
                    )?;
                    conn.execute(
                        "UPDATE journal_ops SET status = 'failed', error_code = 'MKDIR_FAILED', error_message = ?1 WHERE op_id = ?2",
                        params![err.to_string(), op_id.to_string()],
                    )?;
                    recompute_batch_status(conn, batch_id)?;
                    return Err(err);
                }
            }
        }

        // 4. Pin destination parent under `watched_root_pin`, bind its FileIdentity to the
        // policy-validated / FilesMate-created directory (B2/B6), and refuse clobbering existing files.
        let (dst_dir, dst_name) = PinnedDir::open_parent_under_root(
            &watched_root_pin,
            &sanitized_output_path,
            allow_cloud,
        )?;
        let expected_dst_parent_id = sanitized_output_path
            .parent()
            .and_then(|p| expected_dir_identities.get(&normalized_dir_key(p)));
        let dst_dir_matches = expected_dst_parent_id
            .is_some_and(|exp| dst_dir.live_identity().ok().as_ref() == Some(exp));
        if !dst_dir_matches {
            let msg = format!(
                "create_output destination parent identity diverged from policy validation: {}",
                dst_dir.path().display()
            );
            conn.execute(
                "UPDATE journal_ops SET status = 'failed', error_code = 'PATH_PROTECTED', error_message = ?1 WHERE op_id = ?2",
                params![msg, op_id.to_string()],
            )?;
            recompute_batch_status(conn, batch_id)?;
            drop(dest_anchor);
            return Err(AppError::PathProtected {
                path: dst_dir.path().to_string_lossy().into_owned(),
                reason: SafetyBlockReason::SymlinkOrReparsePoint { detail: msg },
            });
        }
        drop(dest_anchor);
        match dst_dir.probe_child(&dst_name, allow_cloud)? {
            ChildProbe::Absent => {}
            _ => {
                let msg = format!(
                    "create_output destination already exists (refusing to overwrite or adopt): {}",
                    sanitized_output_path.display()
                );
                conn.execute(
                    "UPDATE journal_ops SET status = 'failed', error_code = 'COLLISION_UNRESOLVED', error_message = ?1 WHERE op_id = ?2",
                    params![msg, op_id.to_string()],
                )?;
                recompute_batch_status(conn, batch_id)?;
                return Err(AppError::CollisionUnresolved(msg));
            }
        }

        // 5. Write-ahead transition `planned` -> `in_progress` with uniquely named `staging_path`.
        let staging_name = format!(".filesmate-stage-{op_id}");
        let staging_path = dst_dir.path().join(&staging_name);
        let started_at = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE journal_ops
             SET status = 'in_progress',
                 staging_path = ?1,
                 started_at = ?2
             WHERE op_id = ?3",
            params![
                staging_path.to_string_lossy().into_owned(),
                started_at,
                op_id.to_string()
            ],
        )?;

        // 6. Exclusively create staging file and persist `staging_identity` immediately to WAL.
        let mut stage_file = match dst_dir.create_staging_file(&staging_name) {
            Ok(f) => f,
            Err(err) => {
                conn.execute(
                    "UPDATE journal_ops SET status = 'failed', error_code = ?1, error_message = ?2 WHERE op_id = ?3",
                    params![error_code_str(&err), err.to_string(), op_id.to_string()],
                )?;
                recompute_batch_status(conn, batch_id)?;
                return Err(err);
            }
        };
        let staging_identity = stage_file.cached_identity().clone();
        conn.execute(
            "UPDATE journal_ops SET staging_identity = ?1 WHERE op_id = ?2",
            params![staging_identity.to_db_string(), op_id.to_string()],
        )?;

        // 7. Write payload, sync_all, and re-verify handle identity + full BLAKE3.
        // B10/B11: NEVER discard `delete_verified_staging_file` errors and mark `failed`! If
        // staging cleanup fails, persist `needs_manual_review` so staging is never stranded.
        let op_id_str = op_id.to_string();
        if let Err(err) = stage_file.write_all_and_sync(bytes) {
            return Err(finalize_create_output_staging_failure(
                conn,
                batch_id,
                &op_id_str,
                &dst_dir,
                stage_file,
                &staging_name,
                &staging_identity,
                err,
            )?);
        }

        let live_stage_id = stage_file.live_identity()?;
        if live_stage_id != staging_identity {
            let msg = "create_output staging identity changed before publish".to_string();
            conn.execute(
                "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                params![msg, op_id_str],
            )?;
            recompute_batch_status(conn, batch_id)?;
            return Err(AppError::ManualReviewRequired(msg));
        }

        let (blake3_hex, written_bytes) = stage_file.compute_blake3()?;
        let stat = stage_file.live_stat()?;
        if written_bytes != bytes.len() as u64 {
            let msg = format!(
                "create_output staged byte count mismatch: expected {}, got {written_bytes}",
                bytes.len()
            );
            return Err(finalize_create_output_staging_failure(
                conn,
                batch_id,
                &op_id_str,
                &dst_dir,
                stage_file,
                &staging_name,
                &staging_identity,
                AppError::Internal(msg),
            )?);
        }

        // Persist digest & stat write-ahead BEFORE atomic no-clobber publish.
        conn.execute(
            "UPDATE journal_ops
             SET source_blake3 = ?1, file_size = ?2, file_mtime = ?3
             WHERE op_id = ?4",
            params![blake3_hex, stat.size as i64, stat.mtime_ns, op_id_str],
        )?;

        // 8. Atomic handle-based no-clobber publish staging -> output_path.
        match stage_file.rename_no_clobber_into(&dst_dir, &staging_name, &dst_dir, &dst_name) {
            Ok(RenameOutcome::Renamed) => {}
            Ok(RenameOutcome::AlreadyExists) => {
                let msg = format!(
                    "create_output collision during publish at {}",
                    sanitized_output_path.display()
                );
                return Err(finalize_create_output_staging_failure(
                    conn,
                    batch_id,
                    &op_id_str,
                    &dst_dir,
                    stage_file,
                    &staging_name,
                    &staging_identity,
                    AppError::CollisionUnresolved(msg),
                )?);
            }
            Ok(RenameOutcome::CrossDevice) => {
                let msg = "create_output staging publish unexpectedly reported CrossDevice".into();
                return Err(finalize_create_output_staging_failure(
                    conn,
                    batch_id,
                    &op_id_str,
                    &dst_dir,
                    stage_file,
                    &staging_name,
                    &staging_identity,
                    AppError::Internal(msg),
                )?);
            }
            Err(err) => {
                return Err(finalize_create_output_staging_failure(
                    conn,
                    batch_id,
                    &op_id_str,
                    &dst_dir,
                    stage_file,
                    &staging_name,
                    &staging_identity,
                    err,
                )?);
            }
        }
        drop(stage_file);

        // 9. Post-publish verification: fsync dir, re-open published output read-locked, assert
        // identity == staging_identity and BLAKE3 == blake3_hex! (Any failure after publish MUST
        // go to `needs_manual_review`, NEVER `failed`.)
        let verify_result = (|| -> Result<FileIdentity, AppError> {
            dst_dir.fsync()?;
            let mut published = dst_dir.open_file_read_locked(&dst_name, allow_cloud)?;
            let pub_id = published.live_identity()?;
            if pub_id != staging_identity {
                return Err(AppError::ManualReviewRequired(
                    "create_output published identity diverged from staging_identity".into(),
                ));
            }
            let (pub_hash, _) = published.compute_blake3()?;
            if pub_hash != blake3_hex {
                return Err(AppError::ManualReviewRequired(
                    "create_output published BLAKE3 diverged from staged digest".into(),
                ));
            }
            Ok(pub_id)
        })();

        let dest_identity = match verify_result {
            Ok(id) => id,
            Err(err) => {
                let msg = format!("create_output_post_publish_verification_failed: {err}");
                conn.execute(
                    "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                    params![msg, op_id.to_string()],
                )?;
                recompute_batch_status(conn, batch_id)?;
                return Err(AppError::ManualReviewRequired(msg));
            }
        };

        // 10. Commit verified `create_output` provenance (`staging_committed = 1`, `dest_identity = staging_identity`).
        let committed_at = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE journal_ops
             SET staging_committed = 1,
                 dest_identity = ?1,
                 status = 'committed',
                 committed_at = ?2
             WHERE op_id = ?3",
            params![
                dest_identity.to_db_string(),
                committed_at,
                op_id.to_string()
            ],
        )?;

        recompute_batch_status(conn, batch_id)?;
        let batch = fetch_batch_record(conn, batch_id)?;
        let op = fetch_raw_op(conn, op_id)?.into_operation_record()?;
        Ok((batch, op))
    }

    /// Undo an entire batch in reverse topological order (`seq_no DESC`), returning `UndoReport`.
    pub fn undo_batch(
        &self,
        batch_id: BatchId,
        options: UndoOptions,
    ) -> Result<UndoReport, AppError> {
        let conn = self.lock_conn()?;
        undo::undo_batch(&conn, &self.safety, &self.move_config, batch_id, options)
    }

    /// Undo a single operation without corrupting sibling operations in the same batch,
    /// returning the same canonical `UndoReport` contract.
    pub fn undo_operation(
        &self,
        op_id: OperationId,
        options: UndoOptions,
    ) -> Result<UndoReport, AppError> {
        let conn = self.lock_conn()?;
        undo::undo_operation(&conn, &self.safety, &self.move_config, op_id, options)
    }

    pub fn delete_history(&self, batch_id: Option<BatchId>) -> Result<usize, AppError> {
        // Serialize with execute/undo. The FK cascades remove only journal rows.
        let conn = self.lock_conn()?;
        let count = conn.execute(
            "DELETE FROM batches
             WHERE (?1 IS NULL OR batch_id = ?1)
               AND status IN ('completed','undone') AND review_ops = 0
               AND NOT EXISTS (
                   SELECT 1 FROM journal_ops o WHERE o.batch_id = batches.batch_id
                   AND o.status NOT IN ('committed','undone')
               )",
            params![batch_id.map(|id| id.to_string())],
        )?;
        if batch_id.is_some() && count == 0 {
            return Err(AppError::ValidationError(
                "Batch unavailable or still needs attention. Refresh the ledger.".into(),
            ));
        }
        Ok(count)
    }

    pub fn list_history_batches(
        &self,
        limit: u32,
        offset: u32,
        query: Option<&str>,
    ) -> Result<(Vec<BatchSummary>, u64), AppError> {
        let conn = self.lock_conn()?;
        let filter = query
            .map(|q| format!("%{}%", q.trim()))
            .filter(|s| s != "%%");

        let total: i64 = if let Some(ref pattern) = filter {
            conn.query_row(
                "SELECT COUNT(*) FROM batches WHERE watched_root LIKE ?1 OR trigger_source LIKE ?1 OR status LIKE ?1",
                params![pattern],
                |r| r.get(0),
            )?
        } else {
            conn.query_row("SELECT COUNT(*) FROM batches", [], |r| r.get(0))?
        };

        let mut batches = Vec::new();
        if let Some(ref pattern) = filter {
            let mut stmt = conn.prepare(
                "SELECT batch_id, trigger_source, watched_root, status, total_ops, committed_ops, failed_ops, review_ops, created_at, completed_at, undone_at
                 FROM batches
                 WHERE watched_root LIKE ?1 OR trigger_source LIKE ?1 OR status LIKE ?1
                 ORDER BY created_at DESC
                 LIMIT ?2 OFFSET ?3",
            )?;
            let rows =
                stmt.query_map(params![pattern, limit as i64, offset as i64], row_to_batch)?;
            for row in rows {
                batches.push(BatchSummary::from(row?));
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT batch_id, trigger_source, watched_root, status, total_ops, committed_ops, failed_ops, review_ops, created_at, completed_at, undone_at
                 FROM batches
                 ORDER BY created_at DESC
                 LIMIT ?1 OFFSET ?2",
            )?;
            let rows = stmt.query_map(params![limit as i64, offset as i64], row_to_batch)?;
            for row in rows {
                batches.push(BatchSummary::from(row?));
            }
        }

        Ok((batches, total.max(0) as u64))
    }

    pub fn get_batch_details(
        &self,
        batch_id: BatchId,
    ) -> Result<(BatchRecord, Vec<OperationRecord>), AppError> {
        let conn = self.lock_conn()?;
        let batch = fetch_batch_record(&conn, batch_id)?;
        let sql = format!("{SELECT_RAW_JOURNAL_OP} WHERE batch_id = ?1 ORDER BY seq_no ASC");
        let mut stmt = conn.prepare(&sql)?;
        let raw_ops = stmt
            .query_map(params![batch_id.to_string()], RawJournalOp::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut ops = Vec::with_capacity(raw_ops.len());
        for raw in raw_ops {
            ops.push(raw.into_operation_record()?);
        }
        Ok((batch, ops))
    }

    pub fn history_for_path(&self, path: &Path) -> Result<Vec<OperationRecord>, AppError> {
        let conn = self.lock_conn()?;
        let mut stmt=conn.prepare(&format!("{SELECT_RAW_JOURNAL_OP} WHERE source_path=?1 OR dest_path=?1 OR restored_path=?1 ORDER BY op_id DESC LIMIT 50"))?;
        stmt.query_map(params![path.to_string_lossy()], RawJournalOp::from_row)?
            .map(|op| op?.into_operation_record())
            .collect()
    }

    pub fn get_operation(&self, op_id: OperationId) -> Result<OperationRecord, AppError> {
        let conn = self.lock_conn()?;
        fetch_raw_op(&conn, op_id)?.into_operation_record()
    }

    pub fn record_trash_audit(&self, record: &TrashAuditRecord) -> Result<(), AppError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO trash_audit_log (trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                record.trash_id,
                record.original_path,
                record.blake3_hex,
                record.file_size as i64,
                record.cleanup_reason,
                record.trashed_at
            ],
        )?;
        Ok(())
    }

    /// Roll back a write-ahead `trash_audit_log` entry ONLY when OS Trash failed and the original
    /// verified file was confirmed still untouched at its original path (I3).
    pub(crate) fn delete_trash_audit(&self, trash_id: &str) -> Result<(), AppError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "DELETE FROM trash_audit_log WHERE trash_id = ?1",
            params![trash_id],
        )?;
        Ok(())
    }

    pub fn list_trash_audit(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<TrashAuditRecord>, AppError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at
             FROM trash_audit_log
             ORDER BY trashed_at DESC
             LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt
            .query_map(params![limit as i64, offset as i64], |row| {
                Ok(TrashAuditRecord {
                    trash_id: row.get(0)?,
                    original_path: row.get(1)?,
                    blake3_hex: row.get(2)?,
                    file_size: row.get::<_, i64>(3)? as u64,
                    cleanup_reason: row.get(4)?,
                    trashed_at: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, AppError> {
        self.conn
            .lock()
            .map_err(|_| AppError::Internal("journal SQLite connection mutex poisoned".into()))
    }
}

fn acquire_journal_instance_lock(db_path: &Path) -> Result<(File, PathBuf), AppError> {
    let lock_path = PathBuf::from(format!("{}.lock", db_path.to_string_lossy()));
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;

    match lock_file.try_lock() {
        Ok(()) => Ok((lock_file, lock_path)),
        Err(TryLockError::WouldBlock) => Err(AppError::FileLocked(format!(
            "journal '{}' is exclusively locked by another active FilesMate instance ({})",
            db_path.display(),
            lock_path.display()
        ))),
        Err(TryLockError::Error(err)) => Err(AppError::Io(err)),
    }
}

struct ForwardJournalHooks<'a> {
    conn: &'a Connection,
    op_id: OperationId,
    mutation_published: bool,
}

impl MoveWriteAheadHooks for ForwardJournalHooks<'_> {
    fn on_candidate_dest(&mut self, dest_path: &Path) -> Result<(), AppError> {
        self.conn.execute(
            "UPDATE journal_ops SET dest_path = ?1 WHERE op_id = ?2",
            params![
                dest_path.to_string_lossy().into_owned(),
                self.op_id.to_string()
            ],
        )?;
        Ok(())
    }

    fn on_enter_cross_device(&mut self, staging_path: &Path) -> Result<(), AppError> {
        self.conn.execute(
            "UPDATE journal_ops SET is_cross_device = 1, staging_path = ?1 WHERE op_id = ?2",
            params![
                staging_path.to_string_lossy().into_owned(),
                self.op_id.to_string()
            ],
        )?;
        Ok(())
    }

    fn on_staging_created(&mut self, staging_identity: &FileIdentity) -> Result<(), AppError> {
        self.conn.execute(
            "UPDATE journal_ops SET staging_identity = ?1 WHERE op_id = ?2",
            params![staging_identity.to_db_string(), self.op_id.to_string()],
        )?;
        Ok(())
    }

    fn on_staging_committed(
        &mut self,
        dest_path: &Path,
        dest_identity: &FileIdentity,
    ) -> Result<(), AppError> {
        self.mutation_published = true;
        self.conn.execute(
            "UPDATE journal_ops
             SET staging_committed = 1, dest_path = ?1, dest_identity = ?2
             WHERE op_id = ?3",
            params![
                dest_path.to_string_lossy().into_owned(),
                dest_identity.to_db_string(),
                self.op_id.to_string()
            ],
        )?;
        Ok(())
    }

    fn on_retire_path_prepared(&mut self, retire_path: &Path) -> Result<(), AppError> {
        self.conn.execute(
            "UPDATE journal_ops SET retire_path = ?1 WHERE op_id = ?2",
            params![
                retire_path.to_string_lossy().into_owned(),
                self.op_id.to_string()
            ],
        )?;
        Ok(())
    }

    fn on_mutation_published(&mut self) {
        self.mutation_published = true;
    }
}

fn record_download_origin_in_trace(
    proposal: &mut Proposal,
    trace: &mut DecisionTrace,
    origin: &DownloadOriginMetadata,
) {
    if origin.is_empty() {
        return;
    }
    let detail = serde_json::to_string(origin).unwrap_or_default();
    let item = EvidenceItem {
        source: EvidenceSource::DownloadOrigin,
        label: "download_origin".into(),
        detail,
        weight: 0.0,
    };
    if !trace
        .evidence
        .iter()
        .any(|e| e.source == EvidenceSource::DownloadOrigin && e.detail == item.detail)
    {
        trace.evidence.push(item.clone());
    }
    if !proposal
        .decision_trace
        .evidence
        .iter()
        .any(|e| e.source == EvidenceSource::DownloadOrigin && e.detail == item.detail)
    {
        proposal.decision_trace.evidence.push(item);
    }
}

fn format_safety_warning(warning: &SafetyWarning) -> String {
    match warning {
        SafetyWarning::UncertainProjectMarker { path, marker } => {
            format!("uncertain_project_marker ({marker}) at {path}")
        }
        SafetyWarning::MetadataLossRiskCrossVolume { detail } => {
            format!("metadata_loss_risk_cross_volume: {detail}")
        }
    }
}

fn merge_warnings_into_trace(
    proposal: &mut Proposal,
    trace: &mut DecisionTrace,
    warnings: &[SafetyWarning],
) {
    for w in warnings {
        if !proposal.warnings.contains(w) {
            proposal.warnings.push(w.clone());
        }
        let msg = format_safety_warning(w);
        if !trace.validation_warnings.contains(&msg) {
            trace.validation_warnings.push(msg.clone());
        }
        if !proposal.decision_trace.validation_warnings.contains(&msg) {
            proposal.decision_trace.validation_warnings.push(msg);
        }
    }
}

fn persist_updated_trace(
    conn: &Connection,
    op_id: OperationId,
    entry_id: Option<EntryId>,
    proposal: &Proposal,
    trace: &DecisionTrace,
) -> Result<(), AppError> {
    let proposal_json = serde_json::to_string(proposal)?;
    let reason_json = serde_json::to_string(trace)?;
    conn.execute(
        "UPDATE journal_ops SET proposal_json = ?1, reason_json = ?2 WHERE op_id = ?3",
        params![proposal_json, reason_json, op_id.to_string()],
    )?;
    if let Some(eid) = entry_id {
        conn.execute(
            "UPDATE entries SET proposal_json = ?1, reason_json = ?2 WHERE entry_id = ?3",
            params![proposal_json, reason_json, eid.to_string()],
        )?;
    }
    Ok(())
}

pub fn verify_sqlite_min_version() -> Result<i32, AppError> {
    let ver = rusqlite::version_number();
    if ver < MIN_SQLITE_VERSION_NUMBER {
        return Err(AppError::Internal(format!(
            "bundled SQLite version {ver} ({}) is below required minimum {MIN_SQLITE_VERSION_NUMBER} (3.51.3)",
            rusqlite::version()
        )));
    }
    Ok(ver)
}

pub(crate) fn configure_journal_connection(
    conn: &Connection,
    require_wal: bool,
) -> Result<(), AppError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA temp_store = MEMORY;",
    )?;

    if require_wal {
        let mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(AppError::Internal(format!(
                "journal.db failed to enter WAL mode (got '{mode}')"
            )));
        }
    }

    let sync_level: i64 = conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
    if sync_level != 2 {
        return Err(AppError::Internal(format!(
            "journal.db synchronous pragma expected FULL (2), got {sync_level}"
        )));
    }

    let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
    if fk != 1 {
        return Err(AppError::Internal(format!(
            "journal.db foreign_keys pragma expected ON (1), got {fk}"
        )));
    }

    Ok(())
}

pub(crate) fn run_migrations(conn: &Connection) -> Result<(), AppError> {
    let user_version: i64 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
    if user_version == 0 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(MIGRATION_0001_INIT)?;
        tx.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
        tx.commit()?;
    } else if user_version == 1 {
        // Upgrade pre-review v1 databases in-place with strict identity/output CHECKs (I1)
        // and partial active-only created_dirs uniqueness (B12).
        // Validate `pragma_foreign_key_check` STRICTLY INSIDE the transaction BEFORE committing
        // so orphaned legacy rows roll back completely and keep `user_version = 1`!
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        let upgrade_res = (|| -> Result<(), AppError> {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(MIGRATION_0002_UPGRADE_V1_TO_V2)?;
            let fk_violations: i64 =
                tx.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check;", [], |r| {
                    r.get(0)
                })?;
            if fk_violations != 0 {
                return Err(AppError::Internal(format!(
                    "journal.db migration v1->v2 detected {fk_violations} foreign key violations; rolled back"
                )));
            }
            tx.execute_batch(&format!("PRAGMA user_version = {CURRENT_SCHEMA_VERSION};"))?;
            tx.commit()?;
            Ok(())
        })();
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        upgrade_res?;
    }
    Ok(())
}

pub(crate) fn fetch_raw_op(
    conn: &Connection,
    op_id: OperationId,
) -> Result<RawJournalOp, AppError> {
    let sql = format!("{SELECT_RAW_JOURNAL_OP} WHERE op_id = ?1");
    conn.query_row(&sql, params![op_id.to_string()], RawJournalOp::from_row)
        .optional()?
        .ok_or_else(|| AppError::FileNotFound(format!("operation {op_id} not found")))
}

pub(crate) fn fetch_batch_record(
    conn: &Connection,
    batch_id: BatchId,
) -> Result<BatchRecord, AppError> {
    conn.query_row(
        "SELECT batch_id, trigger_source, watched_root, status, total_ops, committed_ops, failed_ops, review_ops, created_at, completed_at, undone_at
         FROM batches WHERE batch_id = ?1",
        params![batch_id.to_string()],
        row_to_batch,
    )
    .optional()?
    .ok_or_else(|| AppError::FileNotFound(format!("batch {batch_id} not found")))
}

fn row_to_batch(row: &rusqlite::Row<'_>) -> rusqlite::Result<BatchRecord> {
    let id_str: String = row.get(0)?;
    let batch_id = id_str.parse::<BatchId>().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(BatchRecord {
        batch_id,
        trigger_source: row.get(1)?,
        watched_root: row.get(2)?,
        status: row.get(3)?,
        total_ops: row.get::<_, i64>(4)? as u32,
        committed_ops: row.get::<_, i64>(5)? as u32,
        failed_ops: row.get::<_, i64>(6)? as u32,
        review_ops: row.get::<_, i64>(7)? as u32,
        created_at: row.get(8)?,
        completed_at: row.get(9)?,
        undone_at: row.get(10)?,
    })
}

/// Recompute aggregate counters and canonical `batches.status` from `journal_ops`.
pub(crate) fn recompute_batch_status(
    conn: &Connection,
    batch_id: BatchId,
) -> Result<String, AppError> {
    let mut stmt = conn.prepare("SELECT status FROM journal_ops WHERE batch_id = ?1")?;
    let statuses = stmt
        .query_map(params![batch_id.to_string()], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let total_ops = statuses.len() as u32;
    let mut committed_ops = 0u32;
    let mut undone_ops = 0u32;
    let mut failed_ops = 0u32;
    let mut review_ops = 0u32;
    let mut active_ops = 0u32;

    for status in &statuses {
        match status.as_str() {
            "committed" => committed_ops += 1,
            "undone" => undone_ops += 1,
            "failed" | "undo_failed" => failed_ops += 1,
            "needs_manual_review" => review_ops += 1,
            "planned" | "in_progress" | "undo_in_progress" => active_ops += 1,
            _ => {}
        }
    }

    let status = if review_ops > 0 {
        "needs_manual_review"
    } else if active_ops > 0 {
        "executing"
    } else if undone_ops > 0 && committed_ops == 0 && failed_ops == 0 {
        "undone"
    } else if undone_ops > 0 {
        "partially_undone"
    } else if failed_ops > 0 {
        "partially_failed"
    } else {
        "completed"
    };

    let now = Utc::now().to_rfc3339();
    let completed_at = if matches!(
        status,
        "completed" | "partially_failed" | "needs_manual_review"
    ) {
        Some(now.clone())
    } else {
        None
    };
    let undone_at = if status == "undone" { Some(now) } else { None };

    conn.execute(
        "UPDATE batches
         SET status = ?1,
             total_ops = ?2,
             committed_ops = ?3,
             failed_ops = ?4,
             review_ops = ?5,
             completed_at = COALESCE(completed_at, ?6),
             undone_at = COALESCE(?7, undone_at)
         WHERE batch_id = ?8",
        params![
            status,
            total_ops as i64,
            committed_ops as i64,
            failed_ops as i64,
            review_ops as i64,
            completed_at,
            undone_at,
            batch_id.to_string()
        ],
    )?;

    Ok(status.to_string())
}

/// Probe missing destination parent directories strictly via the pinned trusted root(s) in
/// strict parent -> child topological order (NEVER calling `Path::exists()` or walking outside
/// `watched_root` / `authorized_target_root`).
fn collect_missing_dirs_under_roots(
    watched_root_pin: &PinnedDir,
    target_root_pin: Option<&PinnedDir>,
    approved_dests: &[(PathBuf, bool)],
    allow_hydrated_cloud: bool,
) -> Result<Vec<(PathBuf, bool)>, AppError> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut ordered: Vec<(PathBuf, bool)> = Vec::new();

    for (dest_path, use_target_root) in approved_dests {
        let Some(dst_parent) = dest_path.parent() else {
            continue;
        };
        let root_pin = if *use_target_root {
            target_root_pin.unwrap_or(watched_root_pin)
        } else {
            watched_root_pin
        };

        let Some(rel) = relative_subpath_under(root_pin.path(), dst_parent) else {
            return Err(AppError::PathProtected {
                path: dest_path.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            });
        };

        let mut cur_path = root_pin.path().to_path_buf();
        let mut cur_pin: Option<PinnedDir> = None;
        let mut diverged = false;

        for comp in rel.components() {
            let Component::Normal(seg) = comp else {
                return Err(AppError::PathProtected {
                    path: dest_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            };
            let seg_str = seg.to_str().ok_or_else(|| AppError::PathProtected {
                path: dest_path.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::InvalidUtf8Filename,
            })?;
            cur_path = cur_path.join(seg_str);

            if diverged {
                if seen.insert(cur_path.clone()) {
                    ordered.push((cur_path.clone(), *use_target_root));
                }
                continue;
            }

            let base_dir = cur_pin.as_ref().unwrap_or(root_pin);
            match base_dir.open_descendant_dir(Path::new(seg_str), allow_hydrated_cloud) {
                Ok(next_dir) => {
                    cur_pin = Some(next_dir);
                }
                Err(AppError::FileNotFound(_)) => {
                    diverged = true;
                    if seen.insert(cur_path.clone()) {
                        ordered.push((cur_path.clone(), *use_target_root));
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    Ok(ordered)
}

fn normalized_dir_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    #[cfg(windows)]
    {
        stripped
            .replace('/', r"\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        let trimmed = stripped.trim_end_matches('/');
        if trimmed.is_empty() {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_create_output_staging_failure(
    conn: &Connection,
    batch_id: BatchId,
    op_id_str: &str,
    dst_dir: &PinnedDir,
    stage_file: crate::safety::PinnedFile,
    staging_name: &str,
    staging_identity: &FileIdentity,
    original_err: AppError,
) -> Result<AppError, AppError> {
    let cleanup_res = delete_verified_staging_file(
        dst_dir,
        stage_file,
        staging_name,
        staging_identity,
        op_id_str,
    );
    if matches!(original_err, AppError::ManualReviewRequired(_)) || cleanup_res.is_err() {
        let reason = match cleanup_res {
            Ok(()) => original_err.to_string(),
            Err(clean_err) => format!(
                "create_output failed ({original_err}), and staging cleanup failed ({clean_err}); preserving staging state for manual review"
            ),
        };
        conn.execute(
            "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
            params![reason, op_id_str],
        )?;
        recompute_batch_status(conn, batch_id)?;
        return Ok(AppError::ManualReviewRequired(reason));
    }
    conn.execute(
        "UPDATE journal_ops SET status = 'failed', error_code = ?1, error_message = ?2 WHERE op_id = ?3",
        params![error_code_str(&original_err), original_err.to_string(), op_id_str],
    )?;
    recompute_batch_status(conn, batch_id)?;
    Ok(original_err)
}

fn create_dir_owned_under_root(
    trusted_root: &PinnedDir,
    dir_path: &Path,
    expected_parent_identity: Option<&FileIdentity>,
    allow_hydrated_cloud: bool,
) -> Result<DirCreateOutcome, AppError> {
    let (parent_pin, name) =
        PinnedDir::open_parent_under_root(trusted_root, dir_path, allow_hydrated_cloud)?;
    if let Some(expected_id) = expected_parent_identity
        && &parent_pin.live_identity()? != expected_id
    {
        return Err(AppError::PathProtected {
            path: parent_pin.path().to_string_lossy().into_owned(),
            reason: SafetyBlockReason::SymlinkOrReparsePoint {
                detail: "parent directory identity diverged between policy validation and mkdir"
                    .into(),
            },
        });
    }
    parent_pin.create_dir_exclusive(&name)
}

fn synthetic_mkdir_proposal(watched_root: &Path) -> Proposal {
    let trace = DecisionTrace::minimal(
        crate::domain::FileCategory::Other,
        1.0,
        RoutingDecision::AutoApply,
        "mkdir",
    );
    Proposal {
        file_id: crate::domain::FileId::new(),
        source_path: String::new(),
        proposed_dest_path: watched_root.to_string_lossy().into_owned(),
        category: crate::domain::FileCategory::Other,
        confidence: 1.0,
        confidence_band: crate::domain::ConfidenceBand::High,
        routing_decision: RoutingDecision::AutoApply,
        decision_trace: trace,
        warnings: Vec::new(),
        rule_id: None,
    }
}

fn error_code_str(err: &AppError) -> &'static str {
    match err {
        AppError::PathProtected { .. } => "PATH_PROTECTED",
        AppError::FileNotFound(_) => "FILE_NOT_FOUND",
        AppError::FileLocked(_) => "FILE_LOCKED",
        AppError::CollisionUnresolved(_) => "COLLISION_UNRESOLVED",
        AppError::UndoConflict(_) => "UNDO_CONFLICT",
        AppError::UnsupportedFilesystem(_) => "UNSUPPORTED_FILESYSTEM",
        AppError::ManualReviewRequired(_) => "MANUAL_REVIEW_REQUIRED",
        AppError::ValidationError(_) => "VALIDATION_ERROR",
        _ => "IO_ERROR",
    }
}
