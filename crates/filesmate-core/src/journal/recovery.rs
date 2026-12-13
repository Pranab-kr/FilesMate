use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{AppError, BatchId, RecoveredOpSummary, RecoveryReport, SafetyBlockReason};
use crate::journal::store::{RawJournalOp, SELECT_RAW_JOURNAL_OP, recompute_batch_status};
use crate::safety::reparse::{
    ChildProbe, FileIdentity, PinnedDir, PinnedFile, RetireOutcome, SurvivingCopyChecks,
    cleanup_interrupted_staging_retire_dir, complete_retire_in_recovery,
    delete_verified_staging_file, relative_subpath_under,
};

#[derive(Debug)]
pub(crate) enum PinnedPathProbe {
    Absent,
    RegularFile(PinnedFile),
    Directory { identity: FileIdentity },
    SymlinkOrReparse { detail: String },
    CloudPlaceholderDehydrated,
    OtherNonRegular,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingCleanupResult {
    AbsentOrCleaned,
    UnverifiedPreserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetireDirState {
    Absent,
    DirectoryPresent,
    InvalidOrError,
}

/// Trusted pinned root directory handles for a single batch (`watched_root` plus an optional
/// explicitly recorded `authorizedTargetRoot` from `batches.summary_json`).
#[derive(Debug)]
pub(crate) struct BatchRootPins {
    pub watched_root: PinnedDir,
    pub target_root: Option<PinnedDir>,
}

impl BatchRootPins {
    /// Return the trusted root descriptor that contains `path`'s parent directory, or `None`
    /// if `path` escapes both `watched_root` and any recorded `authorizedTargetRoot`.
    pub(crate) fn root_for_dest(&self, path: &Path) -> Option<&PinnedDir> {
        let parent = path.parent()?;
        if relative_subpath_under(self.watched_root.path(), parent).is_some() {
            return Some(&self.watched_root);
        }
        if let Some(ref target) = self.target_root
            && relative_subpath_under(target.path(), parent).is_some()
        {
            return Some(target);
        }
        None
    }

    /// Return the trusted root descriptor that contains `dir_path` itself (for `mkdir_created`
    /// directories whose parent lies inside the trusted root).
    pub(crate) fn root_for_dir_entry(&self, dir_path: &Path) -> Option<&PinnedDir> {
        self.root_for_dest(dir_path)
    }
}

enum BatchRootsResolution {
    Ready(BatchRootPins),
    Untrusted { reason: String },
}

/// Extract optional `authorizedTargetRoot` persisted inside `batches.summary_json`.
pub(crate) fn parse_authorized_target_root(summary_json: &str) -> Option<PathBuf> {
    let val: serde_json::Value = serde_json::from_str(summary_json).ok()?;
    val.get("authorizedTargetRoot")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Pin a batch's trusted `watched_root` (and optional `authorizedTargetRoot`) directly from SQLite.
pub(crate) fn open_batch_roots_from_db(
    conn: &Connection,
    batch_id: BatchId,
    allow_hydrated_cloud: bool,
) -> Result<BatchRootPins, AppError> {
    let (watched_root_str, summary_json): (String, String) = conn
        .query_row(
            "SELECT watched_root, summary_json FROM batches WHERE batch_id = ?1",
            params![batch_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| AppError::FileNotFound(format!("batch {batch_id} not found")))?;

    let watched_root =
        PinnedDir::open_trusted_root(Path::new(&watched_root_str), allow_hydrated_cloud)?;
    let target_root = match parse_authorized_target_root(&summary_json) {
        Some(target_path) => Some(PinnedDir::open_trusted_root(
            &target_path,
            allow_hydrated_cloud,
        )?),
        None => None,
    };

    Ok(BatchRootPins {
        watched_root,
        target_root,
    })
}

/// Probe `path` strictly beneath a pinned trusted root descriptor (`open_parent_under_root` +
/// `probe_child`), without following symlinks/reparse points and without ever resolving an
/// arbitrary unpinned pathname.
pub(crate) fn probe_path_under_root(
    trusted_root: &PinnedDir,
    path: &Path,
    allow_hydrated_cloud: bool,
) -> Result<PinnedPathProbe, AppError> {
    let (parent_dir, name) =
        match PinnedDir::open_parent_under_root(trusted_root, path, allow_hydrated_cloud) {
            Ok(pair) => pair,
            Err(AppError::FileNotFound(_)) => return Ok(PinnedPathProbe::Absent),
            Err(AppError::PathProtected {
                reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                ..
            }) => return Ok(PinnedPathProbe::SymlinkOrReparse { detail }),
            Err(AppError::PathProtected {
                reason: SafetyBlockReason::CloudPlaceholderDehydrated,
                ..
            }) => return Ok(PinnedPathProbe::CloudPlaceholderDehydrated),
            Err(AppError::PathProtected {
                reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                path,
            }) => {
                return Err(AppError::PathProtected {
                    path,
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            }
            Err(AppError::PathProtected { .. }) => return Ok(PinnedPathProbe::OtherNonRegular),
            Err(e) => return Err(e),
        };

    match parent_dir.probe_child(&name, allow_hydrated_cloud)? {
        ChildProbe::Absent => Ok(PinnedPathProbe::Absent),
        ChildProbe::RegularFile(f) => Ok(PinnedPathProbe::RegularFile(f)),
        ChildProbe::Directory { identity } => Ok(PinnedPathProbe::Directory { identity }),
        ChildProbe::SymlinkOrReparse { detail } => Ok(PinnedPathProbe::SymlinkOrReparse { detail }),
        ChildProbe::CloudPlaceholderDehydrated => Ok(PinnedPathProbe::CloudPlaceholderDehydrated),
        ChildProbe::OtherNonRegular => Ok(PinnedPathProbe::OtherNonRegular),
    }
}

pub(crate) fn probe_path_under_dest_roots(
    roots: &BatchRootPins,
    path: &Path,
    allow_hydrated_cloud: bool,
) -> Result<PinnedPathProbe, AppError> {
    let Some(root) = roots.root_for_dest(path) else {
        return Err(AppError::PathProtected {
            path: path.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
        });
    };
    probe_path_under_root(root, path, allow_hydrated_cloud)
}

/// Reconcile all interrupted `in_progress`, `undo_in_progress`, and abandoned `planned`
/// operations conservatively on startup before starting watchers or accepting commands
/// (SAFETY_AND_UNDO.md §4).
pub fn reconcile_unfinished_ops(
    conn: &Connection,
    allow_hydrated_cloud: bool,
) -> Result<RecoveryReport, AppError> {
    let sql = format!(
        "{SELECT_RAW_JOURNAL_OP}
         WHERE status IN ('in_progress', 'undo_in_progress')
         ORDER BY created_at ASC, seq_no ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let ops = stmt
        .query_map([], RawJournalOp::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut report = RecoveryReport::default();
    let mut affected_batches: BTreeSet<BatchId> = BTreeSet::new();
    let mut cached_roots: BTreeMap<BatchId, BatchRootsResolution> = BTreeMap::new();

    for op in ops {
        report.inspected_ops += 1;
        affected_batches.insert(op.batch_id);
        let prev_status = op.status.clone();

        let resolution = cached_roots.entry(op.batch_id).or_insert_with(|| {
            match open_batch_roots_from_db(conn, op.batch_id, allow_hydrated_cloud) {
                Ok(pins) => BatchRootsResolution::Ready(pins),
                Err(err) => BatchRootsResolution::Untrusted {
                    reason: format!("recovery_watched_root_untrusted: {err}"),
                },
            }
        });

        let (final_status, conflict_reason) = match resolution {
            BatchRootsResolution::Ready(roots) => {
                let op_res = if op.status == "in_progress" {
                    reconcile_forward_op(conn, roots, &op, allow_hydrated_cloud)
                } else {
                    reconcile_undo_op(conn, roots, &op, allow_hydrated_cloud)
                };
                match op_res {
                    Ok(pair) => pair,
                    Err(AppError::ManualReviewRequired(reason)) => {
                        mark_needs_manual_review(conn, &op, &reason)?;
                        ("needs_manual_review".into(), Some(reason))
                    }
                    Err(err) => return Err(err),
                }
            }
            BatchRootsResolution::Untrusted { reason } => {
                mark_needs_manual_review(conn, &op, reason)?;
                ("needs_manual_review".into(), Some(reason.clone()))
            }
        };

        match final_status.as_str() {
            "committed" => report.committed_ops += 1,
            "undone" => report.undone_ops += 1,
            "failed" => report.failed_ops += 1,
            "undo_failed" => report.undo_failed_ops += 1,
            "needs_manual_review" => report.manual_review_ops += 1,
            _ => {}
        }

        report.details.push(RecoveredOpSummary {
            op_id: op.op_id,
            batch_id: op.batch_id,
            op_kind: op.op_kind,
            previous_status: prev_status,
            final_status,
            conflict_reason,
        });
    }

    // B11: Reconcile any batches left stuck in 'planning' or 'executing' and any abandoned
    // 'planned' operations whose execution never started before a crash.
    let mut stuck_stmt = conn.prepare(
        "SELECT DISTINCT batch_id FROM batches WHERE status IN ('planning', 'executing')
         UNION
         SELECT DISTINCT batch_id FROM journal_ops WHERE status = 'planned'",
    )?;
    let stuck_batch_ids: Vec<BatchId> = stuck_stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|s| s.parse::<BatchId>().ok())
        .collect();

    let planned_sql = format!(
        "{SELECT_RAW_JOURNAL_OP}
         WHERE batch_id = ?1 AND status = 'planned'
         ORDER BY seq_no ASC"
    );
    let mut planned_stmt = conn.prepare(&planned_sql)?;

    for batch_id in stuck_batch_ids {
        affected_batches.insert(batch_id);
        let planned_ops = planned_stmt
            .query_map(params![batch_id.to_string()], RawJournalOp::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        for op in planned_ops {
            report.inspected_ops += 1;
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'failed',
                     error_code = 'CRASH_BEFORE_EXECUTION',
                     error_message = 'interrupted before planned operation started'
                 WHERE op_id = ?1 AND status = 'planned'",
                params![op.op_id.to_string()],
            )?;
            report.failed_ops += 1;
            report.details.push(RecoveredOpSummary {
                op_id: op.op_id,
                batch_id: op.batch_id,
                op_kind: op.op_kind,
                previous_status: "planned".into(),
                final_status: "failed".into(),
                conflict_reason: None,
            });
        }
    }

    for batch_id in &affected_batches {
        recompute_batch_status(conn, *batch_id)?;
    }
    report.affected_batches = affected_batches.into_iter().collect();

    Ok(report)
}

/// Strict Ownership-Verified Staging Cleanup Guard (SAFETY_AND_UNDO.md §4):
/// May unlink `staging_path` ONLY when:
/// 1. Basename strictly matches `.filesmate-stage-<op_id>` and resides inside `expected_parent_dir`
///    beneath `trusted_root`;
/// 2. Opened via no-follow/no-reparse handle as a regular file; AND
/// 3. `staging_identity` is NOT NULL in `journal_ops` AND strictly equals open handle's OS identity.
///
/// NEVER calls `Path::exists()` or unpinned `PinnedDir::open_root`.
fn try_cleanup_verified_staging(
    op: &RawJournalOp,
    trusted_root: &PinnedDir,
    expected_parent_dir: &Path,
    allow_hydrated_cloud: bool,
) -> Result<StagingCleanupResult, AppError> {
    let Some(ref staging_str) = op.staging_path else {
        return Ok(StagingCleanupResult::AbsentOrCleaned);
    };
    let staging_path = Path::new(staging_str);
    let expected_name = format!(".filesmate-stage-{}", op.op_id);

    // Guard 1: exact basename & expected parent directory (normalized comparison).
    let actual_name = staging_path.file_name().and_then(|n| n.to_str());
    let parent_matches = staging_path.parent().is_some_and(|actual_parent| {
        relative_subpath_under(expected_parent_dir, actual_parent)
            .is_some_and(|rel| rel.as_os_str().is_empty())
    });
    if actual_name != Some(expected_name.as_str()) || !parent_matches {
        return Ok(StagingCleanupResult::UnverifiedPreserved);
    }

    let (parent_dir, leaf_name) =
        match PinnedDir::open_parent_under_root(trusted_root, staging_path, allow_hydrated_cloud) {
            Ok(pair) => pair,
            Err(AppError::FileNotFound(_)) => return Ok(StagingCleanupResult::AbsentOrCleaned),
            Err(_) => return Ok(StagingCleanupResult::UnverifiedPreserved),
        };

    // Guard 2: probe via pinned directory handle (no-follow / no-reparse).
    let op_id_str = op.op_id.to_string();
    match parent_dir.probe_child(&leaf_name, allow_hydrated_cloud) {
        Ok(ChildProbe::Absent) => {
            // Also clean any interrupted deterministic staging quarantine dir on Linux (B10).
            if let Some(ref expected_id_str) = op.staging_identity
                && let Ok(expected_id) = FileIdentity::parse(expected_id_str)
            {
                match cleanup_interrupted_staging_retire_dir(
                    &parent_dir,
                    &expected_id,
                    &op_id_str,
                    allow_hydrated_cloud,
                ) {
                    Ok(RetireOutcome::Retired) => Ok(StagingCleanupResult::AbsentOrCleaned),
                    Ok(RetireOutcome::PreservedNeedsReview { .. }) | Err(_) => {
                        Ok(StagingCleanupResult::UnverifiedPreserved)
                    }
                }
            } else {
                Ok(StagingCleanupResult::AbsentOrCleaned)
            }
        }
        Ok(ChildProbe::RegularFile(pinned_stage)) => {
            // Guard 3: `staging_identity` MUST be recorded AND match live handle identity.
            let Some(ref expected_id_str) = op.staging_identity else {
                return Ok(StagingCleanupResult::UnverifiedPreserved);
            };
            let expected_id = match FileIdentity::parse(expected_id_str) {
                Ok(id) => id,
                Err(_) => return Ok(StagingCleanupResult::UnverifiedPreserved),
            };
            let actual_id = match pinned_stage.live_identity() {
                Ok(id) => id,
                Err(_) => return Ok(StagingCleanupResult::UnverifiedPreserved),
            };
            if actual_id != expected_id {
                return Ok(StagingCleanupResult::UnverifiedPreserved);
            }
            drop(pinned_stage);

            // Re-open with DELETE permission on Windows (or pinned fd on Linux) and re-check identity!
            let stage_for_del =
                match parent_dir.open_file_for_move(&leaf_name, allow_hydrated_cloud) {
                    Ok(f) => f,
                    Err(_) => return Ok(StagingCleanupResult::UnverifiedPreserved),
                };
            if stage_for_del.live_identity().ok().as_ref() != Some(&expected_id) {
                return Ok(StagingCleanupResult::UnverifiedPreserved);
            }
            if delete_verified_staging_file(
                &parent_dir,
                stage_for_del,
                &leaf_name,
                &expected_id,
                &op_id_str,
            )
            .is_err()
            {
                return Ok(StagingCleanupResult::UnverifiedPreserved);
            }
            Ok(StagingCleanupResult::AbsentOrCleaned)
        }
        Ok(_) | Err(_) => Ok(StagingCleanupResult::UnverifiedPreserved),
    }
}

/// Probe an expected retire directory (`<owner_dir>/.filesmate-retire-<op_id>.d`) strictly via
/// the pinned `owner_dir` descriptor — NEVER calling `Path::exists()`.
/// Fails closed (`RetireDirState::InvalidOrError`) on unexpected path, reparse point,
/// non-directory entry, or any OS permission/probe error (B10.2).
fn probe_retire_dir_pinned(
    owner_dir: &PinnedDir,
    op_id: &str,
    recorded_retire_path: &Path,
    allow_hydrated_cloud: bool,
) -> RetireDirState {
    let expected_retire_dir_name = format!(".filesmate-retire-{op_id}.d");
    let expected_payload = owner_dir
        .path()
        .join(&expected_retire_dir_name)
        .join("payload");

    let matches_expected = relative_subpath_under(&expected_payload, recorded_retire_path)
        .is_some_and(|rel| rel.as_os_str().is_empty());
    if !matches_expected {
        return RetireDirState::InvalidOrError;
    }

    match owner_dir.probe_child(&expected_retire_dir_name, allow_hydrated_cloud) {
        Ok(ChildProbe::Absent) => RetireDirState::Absent,
        Ok(ChildProbe::Directory { .. }) => {
            // Confirm the retire dir can be opened handle-relative without following symlinks/reparse points.
            match owner_dir
                .open_descendant_dir(Path::new(&expected_retire_dir_name), allow_hydrated_cloud)
            {
                Ok(retire_dir) => match retire_dir.probe_child("payload", allow_hydrated_cloud) {
                    Ok(ChildProbe::Absent | ChildProbe::RegularFile(_)) => {
                        RetireDirState::DirectoryPresent
                    }
                    Ok(_) | Err(_) => RetireDirState::InvalidOrError,
                },
                Err(_) => RetireDirState::InvalidOrError,
            }
        }
        Ok(_) | Err(_) => RetireDirState::InvalidOrError,
    }
}

/// Real write-ahead SQLite callback committing `retire_path` (`synchronous = FULL`) strictly
/// BEFORE Linux `mkdirat`/`renameat2` during recovery and `create_output` undo (B10.3).
pub(crate) fn persist_retire_path_wal(
    conn: &Connection,
    op_id: crate::domain::OperationId,
    retire_path: &Path,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE journal_ops SET retire_path = ?1 WHERE op_id = ?2",
        params![
            retire_path.to_string_lossy().into_owned(),
            op_id.to_string()
        ],
    )?;
    Ok(())
}

// ============================================================================
// §4.1 FORWARD `in_progress` RECOVERY
// ============================================================================
fn reconcile_forward_op(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    match op.op_kind.as_str() {
        "mkdir_created" => reconcile_forward_mkdir(conn, roots, op, allow_hydrated_cloud),
        "create_output" => reconcile_forward_create_output(conn, roots, op, allow_hydrated_cloud),
        "move_rename" => reconcile_forward_move(conn, roots, op, allow_hydrated_cloud),
        other => {
            let reason = format!("unknown_op_kind_{other}");
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

/// Case A: `op_kind == 'mkdir_created'` (Zero Unproven Adoption).
fn reconcile_forward_mkdir(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let dest_path = Path::new(&op.dest_path);
    let probe = match probe_path_under_dest_roots(roots, dest_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_mkdir_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match probe {
        PinnedPathProbe::Absent => {
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'failed', error_code = 'CRASH_BEFORE_DIR_CREATE',
                     error_message = 'interrupted before directory creation completed'
                 WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            Ok(("failed".into(), None))
        }
        PinnedPathProbe::Directory { identity } => {
            if op.mkdir_owned_verified {
                let recorded_dir_id: Option<String> = conn
                    .query_row(
                        "SELECT dir_identity FROM created_dirs WHERE op_id = ?1 AND created_by_filesmate = 1",
                        params![op.op_id.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id_str) = recorded_dir_id
                    && FileIdentity::parse(&id_str).ok().as_ref() == Some(&identity)
                {
                    let now = Utc::now().to_rfc3339();
                    conn.execute(
                        "UPDATE journal_ops SET status = 'committed', committed_at = COALESCE(committed_at, ?1) WHERE op_id = ?2",
                        params![now, op.op_id.to_string()],
                    )?;
                    return Ok(("committed".into(), None));
                }
            }
            // NEVER adopt into `created_dirs`!
            let reason = "recovery_unproven_dir_ownership".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
        _ => {
            let reason = "recovery_unproven_dir_ownership".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

/// Case B: `op_kind == 'create_output'` (Zero Unproven Adoption + Strict Staging Provenance).
fn reconcile_forward_create_output(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let dest_path = Path::new(&op.dest_path);
    let Some(dest_root) = roots.root_for_dest(dest_path) else {
        let reason = "recovery_create_output_dest_escapes_root".to_string();
        mark_needs_manual_review(conn, op, &reason)?;
        return Ok(("needs_manual_review".into(), Some(reason)));
    };
    let dest_parent = dest_path.parent().unwrap_or_else(|| Path::new(""));

    let probe = match probe_path_under_root(dest_root, dest_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_create_output_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match probe {
        PinnedPathProbe::Absent => {
            if try_cleanup_verified_staging(op, dest_root, dest_parent, allow_hydrated_cloud)?
                == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'failed', error_code = 'CRASH_BEFORE_OUTPUT_COMMIT',
                     error_message = 'interrupted before create_output committed'
                 WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            Ok(("failed".into(), None))
        }
        PinnedPathProbe::RegularFile(mut dest_file) => {
            let expected_stage_id = op
                .staging_identity
                .as_deref()
                .and_then(|s| FileIdentity::parse(s).ok());
            let expected_dest_id = op
                .dest_identity
                .as_deref()
                .and_then(|s| FileIdentity::parse(s).ok());
            let actual_dest_id = dest_file.live_identity().ok();
            let actual_hash = dest_file.compute_blake3().ok().map(|(h, _)| h);
            drop(dest_file);

            // Strict provenance binding: staging_committed == 1, staging_identity == dest_identity
            // == live handle identity, and BLAKE3 == recorded digest.
            let proven = op.staging_committed
                && expected_stage_id.is_some()
                && expected_dest_id == expected_stage_id
                && actual_dest_id == expected_dest_id
                && op.source_blake3.as_deref().is_some()
                && actual_hash.as_deref() == op.source_blake3.as_deref();

            if !proven {
                let reason = "recovery_unproven_output_ownership".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            if try_cleanup_verified_staging(op, dest_root, dest_parent, allow_hydrated_cloud)?
                == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops SET status = 'committed', committed_at = COALESCE(committed_at, ?1) WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            Ok(("committed".into(), None))
        }
        _ => {
            let reason = "recovery_unproven_output_ownership".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

/// Case C: `op_kind == 'move_rename'` (Conservative 4-Case Truth Table + Strict Staging Provenance).
fn reconcile_forward_move(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let src_path = Path::new(&op.source_path);
    let dst_path = Path::new(&op.dest_path);
    let Some(dest_root) = roots.root_for_dest(dst_path) else {
        let reason = "recovery_dest_escapes_authorized_root".to_string();
        mark_needs_manual_review(conn, op, &reason)?;
        return Ok(("needs_manual_review".into(), Some(reason)));
    };
    let dst_parent = dst_path.parent().unwrap_or_else(|| Path::new(""));

    let src_probe = match probe_path_under_root(&roots.watched_root, src_path, allow_hydrated_cloud)
    {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_source_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let dst_probe = match probe_path_under_root(dest_root, dst_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_dest_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    // Reject symlinks/reparse/directories conservatively on either side.
    let src_file = match src_probe {
        PinnedPathProbe::Absent => None,
        PinnedPathProbe::RegularFile(f) => Some(f),
        PinnedPathProbe::SymlinkOrReparse { detail } => {
            tracing::warn!(op_id = %op.op_id, detail = %detail, "recovery encountered symlink/reparse at source_path");
            let reason = "recovery_non_regular_source".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
        _ => {
            let reason = "recovery_non_regular_source".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let dst_file = match dst_probe {
        PinnedPathProbe::Absent => None,
        PinnedPathProbe::RegularFile(f) => Some(f),
        PinnedPathProbe::SymlinkOrReparse { detail } => {
            tracing::warn!(op_id = %op.op_id, detail = %detail, "recovery encountered symlink/reparse at dest_path");
            let reason = "recovery_non_regular_dest".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
        _ => {
            let reason = "recovery_non_regular_dest".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    let expected_src_hash = match &op.source_blake3 {
        Some(h) => h.as_str(),
        None => {
            let reason = "recovery_missing_source_blake3".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let expected_src_id = match op.source_identity.as_deref().map(FileIdentity::parse) {
        Some(Ok(id)) => id,
        _ => {
            let reason = "recovery_missing_source_identity".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match (src_file, dst_file) {
        // Case 1: src_exists == false, dest_exists == true
        (None, Some(mut dest_f)) => {
            let actual_dest_id = match dest_f.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    let reason = "recovery_dest_identity_read_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_dest_hash = match dest_f.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    let reason = "recovery_dest_hash_read_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            drop(dest_f);

            let hash_matches = actual_dest_hash == expected_src_hash;
            let identity_proven = if !op.is_cross_device {
                // Same-volume: atomic rename preserves inode / file index.
                actual_dest_id == expected_src_id
            } else {
                // B10.1 Cross-volume provenance chain: MUST have staging_committed == 1,
                // staging_identity present, AND dest_identity == staging_identity == actual_dest_id!
                let expected_stage_id = op
                    .staging_identity
                    .as_deref()
                    .and_then(|s| FileIdentity::parse(s).ok());
                let expected_dest_id = op
                    .dest_identity
                    .as_deref()
                    .and_then(|s| FileIdentity::parse(s).ok());
                op.staging_committed
                    && expected_stage_id.is_some()
                    && expected_dest_id == expected_stage_id
                    && expected_dest_id.as_ref() == Some(&actual_dest_id)
            };

            if !(hash_matches && identity_proven) {
                let reason = "recovery_unproven_dest_identity_or_hash".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B10.2 & B8: Probe recorded retire_path strictly via pinned `src_dir` (NEVER `Path::exists()`),
            // and keep published `dest` read-locked & re-verified while finalizing retirement!
            if op.is_cross_device
                && let Some(ref retire_str) = op.retire_path
            {
                let retire_p = Path::new(retire_str);
                let (src_dir, src_name) = match PinnedDir::open_parent_under_root(
                    &roots.watched_root,
                    src_path,
                    allow_hydrated_cloud,
                ) {
                    Ok(pair) => pair,
                    Err(_) => {
                        let reason = "recovery_retire_parent_open_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };

                match probe_retire_dir_pinned(
                    &src_dir,
                    &op.op_id.to_string(),
                    retire_p,
                    allow_hydrated_cloud,
                ) {
                    RetireDirState::Absent => {}
                    RetireDirState::InvalidOrError => {
                        let reason = "recovery_retire_probe_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                    RetireDirState::DirectoryPresent => {
                        let (dst_dir, dst_name) = match PinnedDir::open_parent_under_root(
                            dest_root,
                            dst_path,
                            allow_hydrated_cloud,
                        ) {
                            Ok(pair) => pair,
                            Err(_) => {
                                let reason = "recovery_dest_parent_open_failed".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let mut dest_locked = match dst_dir
                            .open_file_read_locked(&dst_name, allow_hydrated_cloud)
                        {
                            Ok(f) => f,
                            Err(_) => {
                                let reason = "recovery_dest_lock_failed_before_retire".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let dest_still_intact = dest_locked
                            .live_identity()
                            .is_ok_and(|id| id == actual_dest_id)
                            && dest_locked
                                .compute_blake3()
                                .is_ok_and(|(h, _)| h == expected_src_hash)
                            && dst_dir
                                .verify_child_file_identity(&dst_name, &actual_dest_id)
                                .unwrap_or(false);
                        if !dest_still_intact {
                            drop(dest_locked);
                            let reason =
                                "recovery_dest_verification_failed_before_retire".to_string();
                            mark_needs_manual_review(conn, op, &reason)?;
                            return Ok(("needs_manual_review".into(), Some(reason)));
                        }

                        let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
                        let dest_stat = match dest_locked.live_stat() {
                            Ok(st) => st,
                            Err(_) => {
                                drop(dest_locked);
                                let reason = "recovery_dest_stat_failed_before_retire".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let dest_cell = std::cell::RefCell::new(dest_locked);
                        let mut verify_full = || -> bool {
                            let mut df = dest_cell.borrow_mut();
                            df.live_identity().is_ok_and(|id| id == actual_dest_id)
                                && df
                                    .compute_blake3()
                                    .is_ok_and(|(h, _)| h == expected_src_hash)
                                && dst_dir
                                    .verify_child_file_identity(&dst_name, &actual_dest_id)
                                    .unwrap_or(false)
                        };
                        let mut verify_fast = || -> bool {
                            let df = dest_cell.borrow();
                            df.live_stat().is_ok_and(|st| {
                                st.identity == actual_dest_id
                                    && st.size == dest_stat.size
                                    && st.mtime_ns == dest_stat.mtime_ns
                            }) && dst_dir
                                .verify_child_file_identity(&dst_name, &actual_dest_id)
                                .unwrap_or(false)
                        };
                        let mut surviving = SurvivingCopyChecks {
                            verify_full: &mut verify_full,
                            verify_fast: &mut verify_fast,
                        };
                        let retire_call = complete_retire_in_recovery(
                            &src_dir,
                            &src_name,
                            &expected_src_id,
                            expected_src_hash,
                            &op.op_id.to_string(),
                            Some(retire_p),
                            allow_hydrated_cloud,
                            &mut on_retire,
                            &mut surviving,
                        );
                        drop(dest_cell);

                        match retire_call {
                            Ok(RetireOutcome::Retired) => {}
                            Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                            Err(err) => {
                                let reason = format!("recovery_retire_error: {err}");
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        }
                    }
                }
            }

            if try_cleanup_verified_staging(op, dest_root, dst_parent, allow_hydrated_cloud)?
                == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'committed',
                     dest_identity = ?1,
                     committed_at = COALESCE(committed_at, ?2)
                 WHERE op_id = ?3",
                params![actual_dest_id.to_db_string(), now, op.op_id.to_string()],
            )?;
            Ok(("committed".into(), None))
        }

        // Case 2: src_exists == true, dest_exists == false
        (Some(src_f), None) => {
            drop(src_f);
            if try_cleanup_verified_staging(op, dest_root, dst_parent, allow_hydrated_cloud)?
                == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'failed', error_code = 'CRASH_BEFORE_COMMIT',
                     error_message = 'interrupted prior to final rename/publish; source preserved untouched'
                 WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            Ok(("failed".into(), None))
        }

        // Case 3a & 3b: src_exists == true, dest_exists == true
        (Some(mut src_f), Some(dest_probe_f)) => {
            drop(dest_probe_f);

            if !op.staging_committed {
                // Case 3b: NEVER unlink source when staging_committed == 0, even if hashes match!
                drop(src_f);
                let reason = "recovery_both_exist_uncommitted".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B10.1: Require full staging provenance chain: staging_identity present AND
            // dest_identity == staging_identity!
            let expected_stage_id = match op.staging_identity.as_deref().map(FileIdentity::parse) {
                Some(Ok(id)) => id,
                _ => {
                    drop(src_f);
                    let reason = "recovery_case3a_missing_staging_identity".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let expected_dest_id = match op.dest_identity.as_deref().map(FileIdentity::parse) {
                Some(Ok(id)) => id,
                _ => {
                    drop(src_f);
                    let reason = "recovery_case3a_missing_dest_identity".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            if expected_dest_id != expected_stage_id {
                drop(src_f);
                let reason = "recovery_case3a_staging_dest_identity_mismatch".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B8: Pin `dst_dir` & open `dest_locked` via `open_file_read_locked` and KEEP IT OPEN
            // across verification AND source retirement!
            let (dst_dir, dst_name) = match PinnedDir::open_parent_under_root(
                dest_root,
                dst_path,
                allow_hydrated_cloud,
            ) {
                Ok(pair) => pair,
                Err(_) => {
                    drop(src_f);
                    let reason = "recovery_case3a_dest_parent_open_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let mut dest_locked =
                match dst_dir.open_file_read_locked(&dst_name, allow_hydrated_cloud) {
                    Ok(f) => f,
                    Err(_) => {
                        drop(src_f);
                        let reason = "recovery_case3a_dest_lock_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };

            let actual_dest_id = match dest_locked.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    drop(dest_locked);
                    drop(src_f);
                    let reason = "recovery_case3a_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_dest_hash = match dest_locked.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    drop(dest_locked);
                    drop(src_f);
                    let reason = "recovery_case3a_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_src_id = match src_f.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    drop(dest_locked);
                    drop(src_f);
                    let reason = "recovery_case3a_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_src_hash = match src_f.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    drop(dest_locked);
                    drop(src_f);
                    let reason = "recovery_case3a_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            drop(src_f);

            let all_checks_pass = actual_dest_id == expected_stage_id
                && actual_dest_hash == expected_src_hash
                && actual_src_id == expected_src_id
                && actual_src_hash == expected_src_hash;

            if !all_checks_pass {
                drop(dest_locked);
                let reason = "recovery_case3a_verification_failed".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let (src_dir, src_name) = match PinnedDir::open_parent_under_root(
                &roots.watched_root,
                src_path,
                allow_hydrated_cloud,
            ) {
                Ok(pair) => pair,
                Err(_) => {
                    drop(dest_locked);
                    let reason = "recovery_case3a_src_parent_open_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };

            // If a retire_path was already recorded, validate it strictly via pinned descriptor first.
            if let Some(ref retire_str) = op.retire_path
                && probe_retire_dir_pinned(
                    &src_dir,
                    &op.op_id.to_string(),
                    Path::new(retire_str),
                    allow_hydrated_cloud,
                ) == RetireDirState::InvalidOrError
            {
                drop(dest_locked);
                let reason = "recovery_case3a_retire_probe_failed".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B8: Re-verify still-open `dest_locked` identity + BLAKE3 + directory entry binding
            // immediately before retiring source!
            let dest_still_intact = dest_locked
                .live_identity()
                .is_ok_and(|id| id == expected_stage_id)
                && dest_locked
                    .compute_blake3()
                    .is_ok_and(|(h, _)| h == expected_src_hash)
                && dst_dir
                    .verify_child_file_identity(&dst_name, &expected_stage_id)
                    .unwrap_or(false);
            if !dest_still_intact {
                drop(dest_locked);
                let reason = "recovery_case3a_dest_recheck_failed_before_retire".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B10.3 + B8 + B11: Retire source via the complete fail-closed OS protocol with a REAL
            // write-ahead SQLite callback, two-phase SurvivingCopyChecks, and manual-review persistence!
            let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
            let dest_stat = match dest_locked.live_stat() {
                Ok(st) => st,
                Err(_) => {
                    drop(dest_locked);
                    let reason = "recovery_case3a_dest_stat_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let dest_cell = std::cell::RefCell::new(dest_locked);
            let mut verify_full = || -> bool {
                let mut df = dest_cell.borrow_mut();
                df.live_identity().is_ok_and(|id| id == expected_stage_id)
                    && df
                        .compute_blake3()
                        .is_ok_and(|(h, _)| h == expected_src_hash)
                    && dst_dir
                        .verify_child_file_identity(&dst_name, &expected_stage_id)
                        .unwrap_or(false)
            };
            let mut verify_fast = || -> bool {
                let df = dest_cell.borrow();
                df.live_stat().is_ok_and(|st| {
                    st.identity == expected_stage_id
                        && st.size == dest_stat.size
                        && st.mtime_ns == dest_stat.mtime_ns
                }) && dst_dir
                    .verify_child_file_identity(&dst_name, &expected_stage_id)
                    .unwrap_or(false)
            };
            let mut surviving = SurvivingCopyChecks {
                verify_full: &mut verify_full,
                verify_fast: &mut verify_fast,
            };
            let retire_call = complete_retire_in_recovery(
                &src_dir,
                &src_name,
                &expected_src_id,
                expected_src_hash,
                &op.op_id.to_string(),
                op.retire_path.as_deref().map(Path::new),
                allow_hydrated_cloud,
                &mut on_retire,
                &mut surviving,
            );
            // Release read-locked destination handle ONLY AFTER retirement finishes!
            drop(dest_cell);

            match retire_call {
                Ok(RetireOutcome::Retired) => {}
                Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
                Err(err) => {
                    let reason = format!("recovery_case3a_retire_error: {err}");
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            }

            if try_cleanup_verified_staging(op, dest_root, dst_parent, allow_hydrated_cloud)?
                == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'committed', committed_at = COALESCE(committed_at, ?1)
                 WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            Ok(("committed".into(), None))
        }

        // Case 4: src_exists == false, dest_exists == false
        (None, None) => {
            // NEVER attempt cross-volume rename during startup recovery; preserve retire_path & staging.
            let reason = "recovery_missing_src_and_dest".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

// ============================================================================
// §4.2 REVERSE `undo_in_progress` RECOVERY
// ============================================================================
fn reconcile_undo_op(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    match op.op_kind.as_str() {
        "mkdir_created" => reconcile_undo_mkdir(conn, roots, op, allow_hydrated_cloud),
        "create_output" => reconcile_undo_create_output(conn, roots, op, allow_hydrated_cloud),
        "move_rename" => reconcile_undo_move(conn, roots, op, allow_hydrated_cloud),
        other => {
            let reason = format!("unknown_undo_op_kind_{other}");
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

fn reconcile_undo_mkdir(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let dir_path = Path::new(&op.dest_path);
    let probe = match probe_path_under_dest_roots(roots, dir_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_undo_mkdir_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match probe {
        PinnedPathProbe::Absent => {
            let now = Utc::now().to_rfc3339();
            let tx = conn.unchecked_transaction()?;
            tx.execute(
                "UPDATE created_dirs SET status = 'removed', removed_at = COALESCE(removed_at, ?1) WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            tx.execute(
                "UPDATE journal_ops SET status = 'undone', undone_at = COALESCE(undone_at, ?1) WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            tx.commit()?;
            Ok(("undone".into(), None))
        }
        PinnedPathProbe::Directory { identity } => {
            let recorded_dir_id: Option<String> = conn
                .query_row(
                    "SELECT dir_identity FROM created_dirs WHERE op_id = ?1 AND created_by_filesmate = 1",
                    params![op.op_id.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id_str) = recorded_dir_id
                && FileIdentity::parse(&id_str).ok().as_ref() == Some(&identity)
            {
                // Do not delete directories automatically during startup recovery; revert to committed.
                conn.execute(
                    "UPDATE journal_ops SET status = 'committed' WHERE op_id = ?1",
                    params![op.op_id.to_string()],
                )?;
                Ok(("committed".into(), None))
            } else {
                let reason = "recovery_undo_mkdir_identity_mismatch".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                Ok(("needs_manual_review".into(), Some(reason)))
            }
        }
        _ => {
            let reason = "recovery_undo_mkdir_non_directory".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

fn reconcile_undo_create_output(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let dest_path = Path::new(&op.dest_path);
    let probe = match probe_path_under_dest_roots(roots, dest_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_undo_output_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match probe {
        PinnedPathProbe::Absent => {
            // B10/B11: If a crash happened AFTER quarantine rename (`retire_path` set) and BEFORE
            // final unlink/rmdir, finalize the quarantined output strictly against immutable
            // `dest_identity` and `source_blake3` BEFORE marking `undone`!
            if let Some(ref retire_str) = op.retire_path {
                let Some(dest_root) = roots.root_for_dest(dest_path) else {
                    let reason = "recovery_undo_output_dest_escapes_root".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                };
                let (dest_dir, dest_name) = match PinnedDir::open_parent_under_root(
                    dest_root,
                    dest_path,
                    allow_hydrated_cloud,
                ) {
                    Ok(pair) => pair,
                    Err(_) => {
                        let reason = "recovery_undo_output_parent_open_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };
                let retire_p = Path::new(retire_str);
                match probe_retire_dir_pinned(
                    &dest_dir,
                    &op.op_id.to_string(),
                    retire_p,
                    allow_hydrated_cloud,
                ) {
                    RetireDirState::Absent => {}
                    RetireDirState::InvalidOrError => {
                        let reason = "recovery_undo_output_retire_probe_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                    RetireDirState::DirectoryPresent => {
                        let expected_dest_id =
                            match op.dest_identity.as_deref().map(FileIdentity::parse) {
                                Some(Ok(id)) => id,
                                _ => {
                                    let reason =
                                        "recovery_undo_output_missing_dest_identity".to_string();
                                    mark_needs_manual_review(conn, op, &reason)?;
                                    return Ok(("needs_manual_review".into(), Some(reason)));
                                }
                            };
                        let Some(expected_hash) = op.source_blake3.as_deref() else {
                            let reason = "recovery_undo_output_missing_blake3".to_string();
                            mark_needs_manual_review(conn, op, &reason)?;
                            return Ok(("needs_manual_review".into(), Some(reason)));
                        };
                        let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
                        let mut ok_full = || true;
                        let mut ok_fast = || true;
                        let mut surviving =
                            SurvivingCopyChecks::always_ok(&mut ok_full, &mut ok_fast);
                        match complete_retire_in_recovery(
                            &dest_dir,
                            &dest_name,
                            &expected_dest_id,
                            expected_hash,
                            &op.op_id.to_string(),
                            Some(retire_p),
                            allow_hydrated_cloud,
                            &mut on_retire,
                            &mut surviving,
                        ) {
                            Ok(RetireOutcome::Retired) => {}
                            Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                            Err(err) => {
                                let reason = format!("recovery_undo_output_retire_error: {err}");
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        }
                    }
                }
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops SET status = 'undone', undone_at = COALESCE(undone_at, ?1) WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            Ok(("undone".into(), None))
        }
        PinnedPathProbe::RegularFile(mut f) => {
            let expected_stage_id = op
                .staging_identity
                .as_deref()
                .and_then(|s| FileIdentity::parse(s).ok());
            let expected_dest_id = op
                .dest_identity
                .as_deref()
                .and_then(|s| FileIdentity::parse(s).ok());
            let id_matches = op.staging_committed
                && expected_stage_id.is_some()
                && expected_dest_id == expected_stage_id
                && expected_dest_id
                    .zip(f.live_identity().ok())
                    .is_some_and(|(a, b)| a == b);
            let hash_matches = op
                .source_blake3
                .as_deref()
                .zip(f.compute_blake3().ok())
                .is_some_and(|(expected, (actual, _))| expected == actual);
            drop(f);

            if id_matches && hash_matches {
                conn.execute(
                    "UPDATE journal_ops SET status = 'undo_failed', error_code = 'CRASH_BEFORE_UNDO_COMMIT',
                     error_message = 'interrupted create_output undo; safe to retry'
                     WHERE op_id = ?1",
                    params![op.op_id.to_string()],
                )?;
                Ok(("undo_failed".into(), None))
            } else {
                let reason = "recovery_undo_output_mismatch".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                Ok(("needs_manual_review".into(), Some(reason)))
            }
        }
        _ => {
            let reason = "recovery_undo_output_mismatch".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

fn reconcile_undo_move(
    conn: &Connection,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    allow_hydrated_cloud: bool,
) -> Result<(String, Option<String>), AppError> {
    let dest_path = Path::new(&op.dest_path);
    let Some(dest_root) = roots.root_for_dest(dest_path) else {
        let reason = "recovery_undo_dest_escapes_root".to_string();
        mark_needs_manual_review(conn, op, &reason)?;
        return Ok(("needs_manual_review".into(), Some(reason)));
    };
    let Some(ref restored_str) = op.restored_path else {
        let reason = "recovery_undo_missing_restored_path".to_string();
        mark_needs_manual_review(conn, op, &reason)?;
        return Ok(("needs_manual_review".into(), Some(reason)));
    };
    let restored_path = Path::new(restored_str);
    let restored_parent = restored_path.parent().unwrap_or_else(|| Path::new(""));

    let expected_hash = match op.undo_expected_blake3.as_deref() {
        Some(h) => h,
        None => {
            let reason = "recovery_undo_missing_expected_blake3".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let expected_dest_id = match op.dest_identity.as_deref().map(FileIdentity::parse) {
        Some(Ok(id)) => id,
        _ => {
            let reason = "recovery_undo_missing_dest_identity".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    let dest_probe = match probe_path_under_root(dest_root, dest_path, allow_hydrated_cloud) {
        Ok(p) => p,
        Err(err) => {
            let reason = format!("recovery_undo_dest_probe_failed: {err}");
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let restored_probe =
        match probe_path_under_root(&roots.watched_root, restored_path, allow_hydrated_cloud) {
            Ok(p) => p,
            Err(err) => {
                let reason = format!("recovery_undo_restored_probe_failed: {err}");
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }
        };

    let dest_file = match dest_probe {
        PinnedPathProbe::Absent => None,
        PinnedPathProbe::RegularFile(f) => Some(f),
        _ => {
            let reason = "recovery_undo_non_regular_dest".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };
    let restored_file = match restored_probe {
        PinnedPathProbe::Absent => None,
        PinnedPathProbe::RegularFile(f) => Some(f),
        _ => {
            let reason = "recovery_undo_non_regular_restored".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            return Ok(("needs_manual_review".into(), Some(reason)));
        }
    };

    match (dest_file, restored_file) {
        // Case 1: dest_path absent, restored_path present
        (None, Some(mut rest_f)) => {
            let actual_rest_id = match rest_f.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    let reason = "recovery_undo_restored_identity_read_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_rest_hash = match rest_f.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    let reason = "recovery_undo_restored_hash_read_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            drop(rest_f);

            let hash_matches = actual_rest_hash == expected_hash;
            let identity_proven = if !op.is_cross_device {
                // Same-volume undo: atomic rename preserves dest_identity.
                actual_rest_id == expected_dest_id
            } else {
                // B10.1 Cross-volume undo provenance: require undo_staging_committed == 1,
                // staging_identity present, AND restored_identity == staging_identity == actual_rest_id!
                let expected_stage_id = op
                    .staging_identity
                    .as_deref()
                    .and_then(|s| FileIdentity::parse(s).ok());
                let expected_rest_id = op
                    .restored_identity
                    .as_deref()
                    .and_then(|s| FileIdentity::parse(s).ok());
                op.undo_staging_committed
                    && expected_stage_id.is_some()
                    && expected_rest_id == expected_stage_id
                    && expected_rest_id.as_ref() == Some(&actual_rest_id)
            };

            if !(hash_matches && identity_proven) {
                let reason = "recovery_undo_unproven_restored_identity_or_hash".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            if op.is_cross_device
                && let Some(ref retire_str) = op.retire_path
            {
                let retire_p = Path::new(retire_str);
                let (dest_dir, dest_name) = match PinnedDir::open_parent_under_root(
                    dest_root,
                    dest_path,
                    allow_hydrated_cloud,
                ) {
                    Ok(pair) => pair,
                    Err(_) => {
                        let reason = "recovery_undo_retire_parent_open_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };

                match probe_retire_dir_pinned(
                    &dest_dir,
                    &op.op_id.to_string(),
                    retire_p,
                    allow_hydrated_cloud,
                ) {
                    RetireDirState::Absent => {}
                    RetireDirState::InvalidOrError => {
                        let reason = "recovery_undo_retire_probe_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                    RetireDirState::DirectoryPresent => {
                        let (rest_dir, rest_name) = match PinnedDir::open_parent_under_root(
                            &roots.watched_root,
                            restored_path,
                            allow_hydrated_cloud,
                        ) {
                            Ok(pair) => pair,
                            Err(_) => {
                                let reason =
                                    "recovery_undo_restored_parent_open_failed".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let mut rest_locked = match rest_dir
                            .open_file_read_locked(&rest_name, allow_hydrated_cloud)
                        {
                            Ok(f) => f,
                            Err(_) => {
                                let reason =
                                    "recovery_undo_restored_lock_failed_before_retire".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let rest_still_intact = rest_locked
                            .live_identity()
                            .is_ok_and(|id| id == actual_rest_id)
                            && rest_locked
                                .compute_blake3()
                                .is_ok_and(|(h, _)| h == expected_hash)
                            && rest_dir
                                .verify_child_file_identity(&rest_name, &actual_rest_id)
                                .unwrap_or(false);
                        if !rest_still_intact {
                            drop(rest_locked);
                            let reason =
                                "recovery_undo_restored_recheck_failed_before_retire".to_string();
                            mark_needs_manual_review(conn, op, &reason)?;
                            return Ok(("needs_manual_review".into(), Some(reason)));
                        }

                        let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
                        let rest_stat = match rest_locked.live_stat() {
                            Ok(st) => st,
                            Err(_) => {
                                drop(rest_locked);
                                let reason =
                                    "recovery_undo_restored_stat_failed_before_retire".to_string();
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        };
                        let rest_cell = std::cell::RefCell::new(rest_locked);
                        let mut verify_full = || -> bool {
                            let mut rf = rest_cell.borrow_mut();
                            rf.live_identity().is_ok_and(|id| id == actual_rest_id)
                                && rf.compute_blake3().is_ok_and(|(h, _)| h == expected_hash)
                                && rest_dir
                                    .verify_child_file_identity(&rest_name, &actual_rest_id)
                                    .unwrap_or(false)
                        };
                        let mut verify_fast = || -> bool {
                            let rf = rest_cell.borrow();
                            rf.live_stat().is_ok_and(|st| {
                                st.identity == actual_rest_id
                                    && st.size == rest_stat.size
                                    && st.mtime_ns == rest_stat.mtime_ns
                            }) && rest_dir
                                .verify_child_file_identity(&rest_name, &actual_rest_id)
                                .unwrap_or(false)
                        };
                        let mut surviving = SurvivingCopyChecks {
                            verify_full: &mut verify_full,
                            verify_fast: &mut verify_fast,
                        };
                        let retire_call = complete_retire_in_recovery(
                            &dest_dir,
                            &dest_name,
                            &expected_dest_id,
                            expected_hash,
                            &op.op_id.to_string(),
                            Some(retire_p),
                            allow_hydrated_cloud,
                            &mut on_retire,
                            &mut surviving,
                        );
                        drop(rest_cell);

                        match retire_call {
                            Ok(RetireOutcome::Retired) => {}
                            Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                            Err(err) => {
                                let reason = format!("recovery_undo_case1_retire_error: {err}");
                                mark_needs_manual_review(conn, op, &reason)?;
                                return Ok(("needs_manual_review".into(), Some(reason)));
                            }
                        }
                    }
                }
            }

            if try_cleanup_verified_staging(
                op,
                &roots.watched_root,
                restored_parent,
                allow_hydrated_cloud,
            )? == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_undo_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'undone',
                     restored_identity = ?1,
                     undone_at = COALESCE(undone_at, ?2)
                 WHERE op_id = ?3",
                params![actual_rest_id.to_db_string(), now, op.op_id.to_string()],
            )?;
            Ok(("undone".into(), None))
        }

        // Case 2: dest_path present, restored_path absent
        (Some(mut dest_f), None) => {
            let actual_dest_id = match dest_f.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    let reason = "recovery_undo_dest_mismatch".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_dest_hash = match dest_f.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    let reason = "recovery_undo_dest_mismatch".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            drop(dest_f);

            if actual_dest_id != expected_dest_id || actual_dest_hash != expected_hash {
                let reason = "recovery_undo_dest_mismatch".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            if try_cleanup_verified_staging(
                op,
                &roots.watched_root,
                restored_parent,
                allow_hydrated_cloud,
            )? == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_undo_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            conn.execute(
                "UPDATE journal_ops
                 SET status = 'undo_failed',
                     error_code = 'CRASH_BEFORE_UNDO_COMMIT',
                     error_message = 'interrupted prior to undo commit; safe to retry'
                 WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            Ok(("undo_failed".into(), None))
        }

        // Case 3: Both dest_path and restored_path present
        (Some(mut dest_f), Some(rest_probe_f)) => {
            drop(rest_probe_f);

            if !op.undo_staging_committed {
                drop(dest_f);
                let reason = "recovery_undo_both_exist_uncommitted".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B10.1: Require full undo provenance chain: staging_identity present AND
            // restored_identity == staging_identity!
            let expected_stage_id = match op.staging_identity.as_deref().map(FileIdentity::parse) {
                Some(Ok(id)) => id,
                _ => {
                    drop(dest_f);
                    let reason = "recovery_undo_missing_staging_identity".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let expected_rest_id = match op.restored_identity.as_deref().map(FileIdentity::parse) {
                Some(Ok(id)) => id,
                _ => {
                    drop(dest_f);
                    let reason = "recovery_undo_missing_restored_identity".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            if expected_rest_id != expected_stage_id {
                drop(dest_f);
                let reason = "recovery_undo_staging_restored_identity_mismatch".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B8: Pin `rest_dir` & keep `rest_locked` open (`open_file_read_locked`) through retirement!
            let (rest_dir, rest_name) = match PinnedDir::open_parent_under_root(
                &roots.watched_root,
                restored_path,
                allow_hydrated_cloud,
            ) {
                Ok(pair) => pair,
                Err(_) => {
                    drop(dest_f);
                    let reason = "recovery_undo_restored_parent_open_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let mut rest_locked =
                match rest_dir.open_file_read_locked(&rest_name, allow_hydrated_cloud) {
                    Ok(f) => f,
                    Err(_) => {
                        drop(dest_f);
                        let reason = "recovery_undo_restored_lock_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };

            let actual_rest_id = match rest_locked.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    drop(rest_locked);
                    drop(dest_f);
                    let reason = "recovery_undo_case3_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_rest_hash = match rest_locked.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    drop(rest_locked);
                    drop(dest_f);
                    let reason = "recovery_undo_case3_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_dest_id = match dest_f.live_identity() {
                Ok(id) => id,
                Err(_) => {
                    drop(rest_locked);
                    drop(dest_f);
                    let reason = "recovery_undo_case3_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let actual_dest_hash = match dest_f.compute_blake3() {
                Ok((h, _)) => h,
                Err(_) => {
                    drop(rest_locked);
                    drop(dest_f);
                    let reason = "recovery_undo_case3_verification_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            drop(dest_f);

            let all_checks_pass = actual_rest_id == expected_stage_id
                && actual_rest_hash == expected_hash
                && actual_dest_id == expected_dest_id
                && actual_dest_hash == expected_hash;

            if !all_checks_pass {
                drop(rest_locked);
                let reason = "recovery_undo_case3_verification_failed".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let (dest_dir, dest_name) =
                match PinnedDir::open_parent_under_root(dest_root, dest_path, allow_hydrated_cloud)
                {
                    Ok(pair) => pair,
                    Err(_) => {
                        drop(rest_locked);
                        let reason = "recovery_undo_dest_parent_open_failed".to_string();
                        mark_needs_manual_review(conn, op, &reason)?;
                        return Ok(("needs_manual_review".into(), Some(reason)));
                    }
                };

            if let Some(ref retire_str) = op.retire_path
                && probe_retire_dir_pinned(
                    &dest_dir,
                    &op.op_id.to_string(),
                    Path::new(retire_str),
                    allow_hydrated_cloud,
                ) == RetireDirState::InvalidOrError
            {
                drop(rest_locked);
                let reason = "recovery_undo_retire_probe_failed".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B8: Re-verify STILL-OPEN `rest_locked` identity + BLAKE3 + dir entry binding immediately
            // before retiring the old destination copy!
            let rest_still_intact = rest_locked
                .live_identity()
                .is_ok_and(|id| id == expected_stage_id)
                && rest_locked
                    .compute_blake3()
                    .is_ok_and(|(h, _)| h == expected_hash)
                && rest_dir
                    .verify_child_file_identity(&rest_name, &expected_stage_id)
                    .unwrap_or(false);
            if !rest_still_intact {
                drop(rest_locked);
                let reason = "recovery_undo_case3_restored_recheck_failed".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            // B10.3 + B8 + B11: Retire `dest_path` with a REAL write-ahead SQLite callback,
            // two-phase SurvivingCopyChecks, and non-aborting manual-review persistence!
            let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
            let rest_stat = match rest_locked.live_stat() {
                Ok(st) => st,
                Err(_) => {
                    drop(rest_locked);
                    let reason = "recovery_undo_case3_restored_stat_failed".to_string();
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            };
            let rest_cell = std::cell::RefCell::new(rest_locked);
            let mut verify_full = || -> bool {
                let mut rf = rest_cell.borrow_mut();
                rf.live_identity().is_ok_and(|id| id == expected_stage_id)
                    && rf.compute_blake3().is_ok_and(|(h, _)| h == expected_hash)
                    && rest_dir
                        .verify_child_file_identity(&rest_name, &expected_stage_id)
                        .unwrap_or(false)
            };
            let mut verify_fast = || -> bool {
                let rf = rest_cell.borrow();
                rf.live_stat().is_ok_and(|st| {
                    st.identity == expected_stage_id
                        && st.size == rest_stat.size
                        && st.mtime_ns == rest_stat.mtime_ns
                }) && rest_dir
                    .verify_child_file_identity(&rest_name, &expected_stage_id)
                    .unwrap_or(false)
            };
            let mut surviving = SurvivingCopyChecks {
                verify_full: &mut verify_full,
                verify_fast: &mut verify_fast,
            };
            let retire_call = complete_retire_in_recovery(
                &dest_dir,
                &dest_name,
                &expected_dest_id,
                expected_hash,
                &op.op_id.to_string(),
                op.retire_path.as_deref().map(Path::new),
                allow_hydrated_cloud,
                &mut on_retire,
                &mut surviving,
            );
            drop(rest_cell);

            match retire_call {
                Ok(RetireOutcome::Retired) => {}
                Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
                Err(err) => {
                    let reason = format!("recovery_undo_case3_retire_error: {err}");
                    mark_needs_manual_review(conn, op, &reason)?;
                    return Ok(("needs_manual_review".into(), Some(reason)));
                }
            }

            if try_cleanup_verified_staging(
                op,
                &roots.watched_root,
                restored_parent,
                allow_hydrated_cloud,
            )? == StagingCleanupResult::UnverifiedPreserved
            {
                let reason = "recovery_undo_unverified_staging".to_string();
                mark_needs_manual_review(conn, op, &reason)?;
                return Ok(("needs_manual_review".into(), Some(reason)));
            }

            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops SET status = 'undone', undone_at = COALESCE(undone_at, ?1) WHERE op_id = ?2",
                params![now, op.op_id.to_string()],
            )?;
            Ok(("undone".into(), None))
        }

        // Case 4: Neither present
        (None, None) => {
            let reason = "recovery_undo_missing_dest_and_restored".to_string();
            mark_needs_manual_review(conn, op, &reason)?;
            Ok(("needs_manual_review".into(), Some(reason)))
        }
    }
}

fn mark_needs_manual_review(
    conn: &Connection,
    op: &RawJournalOp,
    reason: &str,
) -> Result<(), AppError> {
    conn.execute(
        "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
        params![reason, op.op_id.to_string()],
    )?;
    Ok(())
}
