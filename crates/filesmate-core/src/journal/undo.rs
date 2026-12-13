use std::path::{Component, Path};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::domain::{
    AppError, BatchId, OperationId, SafetyBlockReason, SourceConflictPolicy, UndoConflict,
    UndoConflictItem, UndoFailedItem, UndoOptions, UndoReport, UndoRestoredItem,
};
use crate::journal::recovery::{
    BatchRootPins, PinnedPathProbe, open_batch_roots_from_db, persist_retire_path_wal,
    probe_path_under_dest_roots, probe_path_under_root,
};
use crate::journal::store::{
    RawJournalOp, SELECT_RAW_JOURNAL_OP, fetch_raw_op, recompute_batch_status,
};
use crate::safety::move_exec::{
    CollisionStrategy, MoveExecConfig, MoveOutcome, MoveWriteAheadHooks,
    collision_suffix_for_attempt, execute_restore_move_under_roots,
};
use crate::safety::policy::FileSafety;
use crate::safety::reparse::{
    ChildProbe, FileIdentity, PinnedDir, RemoveEmptyDirOutcome, RetireOutcome,
    delete_verified_output_file, relative_subpath_under,
};
use crate::safety::sanitize::{
    PathCapMode, extract_locked_extension, sanitize_filename, validate_dest_path_with_suffix,
};

/// Undo an entire batch in strict reverse topological order (`seq_no DESC`).
pub fn undo_batch(
    conn: &Connection,
    safety: &FileSafety,
    move_config: &MoveExecConfig,
    batch_id: BatchId,
    options: UndoOptions,
) -> Result<UndoReport, AppError> {
    let allow_cloud = safety.allow_hydrated_cloud_files();
    let roots = open_batch_roots_from_db(conn, batch_id, allow_cloud)?;

    let sql = format!(
        "{SELECT_RAW_JOURNAL_OP}
         WHERE batch_id = ?1
         ORDER BY seq_no DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let all_ops = stmt
        .query_map(params![batch_id.to_string()], RawJournalOp::from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut restored = Vec::new();
    let mut removed_empty_dirs = Vec::new();
    let mut conflicts = Vec::new();
    let mut failed = Vec::new();

    for op in all_ops {
        match op.status.as_str() {
            "committed" | "undo_failed" => match op.op_kind.as_str() {
                "move_rename" => {
                    undo_single_move_op(
                        conn,
                        safety,
                        move_config,
                        &roots,
                        &op,
                        &options,
                        &mut restored,
                        &mut conflicts,
                        &mut failed,
                    )?;
                }
                "create_output" => {
                    undo_single_create_output_op(
                        conn,
                        safety,
                        &roots,
                        &op,
                        &mut restored,
                        &mut conflicts,
                        &mut failed,
                    )?;
                }
                "mkdir_created" => {
                    try_cleanup_mkdir_op(
                        conn,
                        safety,
                        &roots,
                        &op,
                        true,
                        &mut removed_empty_dirs,
                        &mut conflicts,
                    )?;
                }
                _ => {}
            },
            "needs_manual_review" => {
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path,
                    dest_path: op.dest_path,
                    conflict: UndoConflict::RequiresManualReview {
                        reason: op
                            .conflict_reason
                            .unwrap_or_else(|| "operation requires manual review".into()),
                    },
                });
            }
            "undone" | "failed" | "planned" => {}
            _ => {
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path,
                    dest_path: op.dest_path,
                    conflict: UndoConflict::RequiresManualReview {
                        reason: format!("operation in non-undoable state '{}'", op.status),
                    },
                });
            }
        }
    }

    let batch_final_status = recompute_batch_status(conn, batch_id)?;
    Ok(UndoReport {
        batch_id,
        restored,
        removed_empty_dirs,
        conflicts,
        failed,
        batch_final_status,
    })
}

/// Undo a single operation without corrupting sibling items in the same batch,
/// cleaning up any newly emptied FilesMate-created ancestor directories up to the trusted root.
pub fn undo_operation(
    conn: &Connection,
    safety: &FileSafety,
    move_config: &MoveExecConfig,
    op_id: OperationId,
    options: UndoOptions,
) -> Result<UndoReport, AppError> {
    let op = fetch_raw_op(conn, op_id)?;
    let allow_cloud = safety.allow_hydrated_cloud_files();
    let roots = open_batch_roots_from_db(conn, op.batch_id, allow_cloud)?;

    let mut restored = Vec::new();
    let mut removed_empty_dirs = Vec::new();
    let mut conflicts = Vec::new();
    let mut failed = Vec::new();

    match op.status.as_str() {
        "undone" => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path,
                dest_path: op.dest_path,
                conflict: UndoConflict::AlreadyUndone,
            });
        }
        "needs_manual_review" => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path,
                dest_path: op.dest_path,
                conflict: UndoConflict::RequiresManualReview {
                    reason: op
                        .conflict_reason
                        .unwrap_or_else(|| "operation requires manual review".into()),
                },
            });
        }
        "committed" | "undo_failed" => match op.op_kind.as_str() {
            "move_rename" => {
                let was_restored = undo_single_move_op(
                    conn,
                    safety,
                    move_config,
                    &roots,
                    &op,
                    &options,
                    &mut restored,
                    &mut conflicts,
                    &mut failed,
                )?;
                if was_restored {
                    cleanup_empty_ancestors_up_to_root(
                        conn,
                        safety,
                        &roots,
                        Path::new(&op.dest_path),
                        &mut removed_empty_dirs,
                    )?;
                }
            }
            "create_output" => {
                let was_undone = undo_single_create_output_op(
                    conn,
                    safety,
                    &roots,
                    &op,
                    &mut restored,
                    &mut conflicts,
                    &mut failed,
                )?;
                if was_undone {
                    cleanup_empty_ancestors_up_to_root(
                        conn,
                        safety,
                        &roots,
                        Path::new(&op.dest_path),
                        &mut removed_empty_dirs,
                    )?;
                }
            }
            "mkdir_created" => {
                try_cleanup_mkdir_op(
                    conn,
                    safety,
                    &roots,
                    &op,
                    true,
                    &mut removed_empty_dirs,
                    &mut conflicts,
                )?;
            }
            _ => {}
        },
        other => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path,
                dest_path: op.dest_path,
                conflict: UndoConflict::RequiresManualReview {
                    reason: format!("operation in non-undoable state '{other}'"),
                },
            });
        }
    }

    let batch_final_status = recompute_batch_status(conn, op.batch_id)?;
    Ok(UndoReport {
        batch_id: op.batch_id,
        restored,
        removed_empty_dirs,
        conflicts,
        failed,
        batch_final_status,
    })
}

#[allow(clippy::too_many_arguments)]
fn undo_single_move_op(
    conn: &Connection,
    safety: &FileSafety,
    move_config: &MoveExecConfig,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    options: &UndoOptions,
    restored: &mut Vec<UndoRestoredItem>,
    conflicts: &mut Vec<UndoConflictItem>,
    failed: &mut Vec<UndoFailedItem>,
) -> Result<bool, AppError> {
    let dest_path = Path::new(&op.dest_path);
    let source_path = Path::new(&op.source_path);
    let allow_cloud = safety.allow_hydrated_cloud_files();

    let Some(dest_root) = roots.root_for_dest(dest_path) else {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "destination escapes authorized batch roots".into(),
            },
        });
        return Ok(false);
    };

    // Step 1: Destination presence & type check strictly beneath pinned `dest_root`.
    let dest_probe = match probe_path_under_dest_roots(roots, dest_path, allow_cloud) {
        Ok(p) => p,
        Err(err) => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: format!("destination probe failed: {err}"),
                },
            });
            return Ok(false);
        }
    };

    let mut dest_file = match dest_probe {
        PinnedPathProbe::Absent => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationMissing,
            });
            return Ok(false);
        }
        PinnedPathProbe::SymlinkOrReparse { .. } | PinnedPathProbe::CloudPlaceholderDehydrated => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationIsSymlinkOrReparse,
            });
            return Ok(false);
        }
        PinnedPathProbe::Directory { .. } => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationReplacedByDirectory,
            });
            return Ok(false);
        }
        PinnedPathProbe::OtherNonRegular => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: "destination is no longer a regular file".into(),
                },
            });
            return Ok(false);
        }
        PinnedPathProbe::RegularFile(f) => f,
    };

    // Step 2: Mandatory UNCONDITIONAL full BLAKE3 + strict identity check (B13).
    let expected_blake3 = match op.source_blake3.as_deref() {
        Some(h) => h.to_string(),
        None => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: "missing recorded source_blake3 digest".into(),
                },
            });
            return Ok(false);
        }
    };
    let recorded_dest_id = match op.dest_identity.as_deref().map(FileIdentity::parse) {
        Some(Ok(id)) => id,
        _ => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: "missing recorded dest_identity".into(),
                },
            });
            return Ok(false);
        }
    };

    let actual_dest_id = dest_file.live_identity()?;
    let (actual_blake3, _) = dest_file.compute_blake3()?;
    drop(dest_file);

    // B13: ALWAYS reject changed `dest_identity`, EVEN when `allow_modified == true`!
    // A changed inode/FileIndex means the file was replaced by a different OS object, NOT
    // an in-place edit; Undo MUST NOT move a replacement file or overwrite `dest_identity`.
    if actual_dest_id != recorded_dest_id {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "destination file identity changed since move (file was replaced)".into(),
            },
        });
        return Ok(false);
    }

    let content_modified = actual_blake3 != expected_blake3;
    if content_modified && !options.allow_modified {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::DestinationModified {
                expected_blake3,
                actual_blake3,
            },
        });
        return Ok(false);
    }

    let undo_expected_blake3 = if content_modified {
        actual_blake3.clone()
    } else {
        expected_blake3
    };
    let was_modified_since_move = content_modified;

    // Step 3: Anti-clobber source path check strictly beneath pinned `roots.watched_root`
    // (WITHOUT mutating the filesystem or recreating missing parent dirs yet!).
    let src_parent = source_path
        .parent()
        .ok_or_else(|| AppError::ValidationError("source_path has no parent".into()))?;
    let src_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AppError::PathProtected {
            path: op.source_path.clone(),
            reason: SafetyBlockReason::InvalidUtf8Filename,
        })?;

    let Some(rel_parent) = relative_subpath_under(roots.watched_root.path(), src_parent) else {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "original source_path escapes watched_root".into(),
            },
        });
        return Ok(false);
    };

    let mut target_restore_path = source_path.to_path_buf();
    let mut initial_attempt: u32 = 0;
    let mut src_parent_missing = false;

    match roots
        .watched_root
        .open_descendant_dir(&rel_parent, allow_cloud)
    {
        Ok(src_parent_pin) => {
            let probe = src_parent_pin.probe_child(src_name, allow_cloud)?;
            if !matches!(probe, ChildProbe::Absent) {
                match options.on_source_conflict {
                    SourceConflictPolicy::Skip => {
                        conflicts.push(UndoConflictItem {
                            op_id: op.op_id,
                            source_path: op.source_path.clone(),
                            dest_path: op.dest_path.clone(),
                            conflict: UndoConflict::SourceOccupied {
                                existing_path: op.source_path.clone(),
                            },
                        });
                        return Ok(false);
                    }
                    SourceConflictPolicy::RestoreWithSuffix => {
                        let locked_ext = extract_locked_extension(src_name);
                        let base_sanitized =
                            sanitize_filename(src_name, Some(locked_ext.as_deref().unwrap_or("")));
                        let mut chosen = None;
                        for attempt in 1..=999 {
                            let Some(suffix) = collision_suffix_for_attempt(
                                attempt,
                                CollisionStrategy::RestoreSuffix,
                            ) else {
                                break;
                            };
                            let validated = validate_dest_path_with_suffix(
                                src_parent,
                                &base_sanitized,
                                &suffix,
                                PathCapMode::CurrentOs,
                            )
                            .map_err(|reason| {
                                AppError::PathProtected {
                                    path: src_parent
                                        .join(format!(
                                            "{}{}{}",
                                            base_sanitized.stem,
                                            suffix,
                                            base_sanitized.ext_with_dot
                                        ))
                                        .to_string_lossy()
                                        .into_owned(),
                                    reason,
                                }
                            })?;
                            let cand_name = validated
                                .file_name()
                                .and_then(|n| n.to_str())
                                .ok_or_else(|| {
                                    AppError::Internal("restore candidate missing filename".into())
                                })?;
                            if matches!(
                                src_parent_pin.probe_child(cand_name, allow_cloud)?,
                                ChildProbe::Absent
                            ) {
                                chosen = Some((attempt, validated));
                                break;
                            }
                        }
                        match chosen {
                            Some((attempt, path)) => {
                                initial_attempt = attempt;
                                target_restore_path = path;
                            }
                            None => {
                                failed.push(UndoFailedItem {
                                    op_id: op.op_id,
                                    source_path: op.source_path.clone(),
                                    dest_path: op.dest_path.clone(),
                                    error_message: "unable to find non-colliding restore suffix"
                                        .into(),
                                });
                                return Ok(false);
                            }
                        }
                    }
                }
            }
        }
        Err(AppError::FileNotFound(_)) => {
            src_parent_missing = true;
        }
        Err(err) => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: format!("original source parent verification failed: {err}"),
                },
            });
            return Ok(false);
        }
    }

    // Step 4: MANDATORY write-ahead transition BEFORE recreating missing parent dirs or moving!
    // B13: NEVER overwrite `dest_identity` here. Clear forward staging columns cleanly so no
    // stale forward staging identity/flag leaks into reverse undo recovery.
    conn.execute(
        "UPDATE journal_ops
         SET status = 'undo_in_progress',
             restored_path = ?1,
             undo_expected_blake3 = ?2,
             restored_identity = NULL,
             staging_committed = 0,
             undo_staging_committed = 0,
             staging_path = NULL,
             staging_identity = NULL,
             retire_path = NULL
         WHERE op_id = ?3",
        params![
            target_restore_path.to_string_lossy().into_owned(),
            undo_expected_blake3,
            op.op_id.to_string()
        ],
    )?;

    // Test seam verifying `undo_in_progress` is already durable in SQLite WAL BEFORE Step 5 mkdir!
    move_config.run_before_undo_recreate_parent(src_parent);

    // Step 5: Only AFTER Step 4 commits: recreate missing parent directories strictly beneath
    // `roots.watched_root`.
    if src_parent_missing
        && let Err(err) =
            recreate_missing_dirs_under_root(&roots.watched_root, &rel_parent, allow_cloud)
    {
        if matches!(err, AppError::ManualReviewRequired(_)) {
            let reason = err.to_string();
            conn.execute(
                "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                params![reason, op.op_id.to_string()],
            )?;
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview { reason },
            });
        } else {
            conn.execute(
                "UPDATE journal_ops SET status = 'undo_failed', error_code = 'UNDO_MKDIR_FAILED', error_message = ?1 WHERE op_id = ?2",
                params![err.to_string(), op.op_id.to_string()],
            )?;
            failed.push(UndoFailedItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                error_message: err.to_string(),
            });
        }
        return Ok(false);
    }

    let collision_strategy = match options.on_source_conflict {
        SourceConflictPolicy::Skip => CollisionStrategy::NoSuffixFailClosed,
        SourceConflictPolicy::RestoreWithSuffix => CollisionStrategy::RestoreSuffix,
    };

    let mut hooks = UndoJournalHooks {
        conn,
        op_id: op.op_id,
        mutation_published: false,
    };

    // B13: Use `execute_restore_move_under_roots` so attempt 0 restores the exact verbatim
    // original filename without running it through forward filename normalization!
    match execute_restore_move_under_roots(
        &op.op_id.to_string(),
        Some(dest_root),
        dest_path,
        Some(&roots.watched_root),
        source_path,
        &recorded_dest_id,
        &undo_expected_blake3,
        collision_strategy,
        initial_attempt,
        move_config,
        &mut hooks,
    ) {
        Ok(MoveOutcome::Committed {
            final_dest_path,
            dest_identity: restored_id,
            used_collision_suffix,
            ..
        }) => {
            let now = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE journal_ops
                 SET status = 'undone',
                     restored_path = ?1,
                     restored_identity = ?2,
                     undone_at = ?3
                 WHERE op_id = ?4",
                params![
                    final_dest_path.to_string_lossy().into_owned(),
                    restored_id.to_db_string(),
                    now,
                    op.op_id.to_string()
                ],
            )?;
            restored.push(UndoRestoredItem {
                op_id: op.op_id,
                from_dest_path: op.dest_path.clone(),
                restored_to_path: final_dest_path.to_string_lossy().into_owned(),
                used_suffix_fallback: initial_attempt > 0 || used_collision_suffix,
                was_modified_since_move,
            });
            Ok(true)
        }
        Ok(MoveOutcome::CollisionSkipped { occupied_path }) => {
            // Race occurred strictly before any mutation under Skip policy: revert cleanly to committed.
            conn.execute(
                "UPDATE journal_ops SET status = 'committed' WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::SourceOccupied {
                    existing_path: occupied_path.to_string_lossy().into_owned(),
                },
            });
            Ok(false)
        }
        Ok(MoveOutcome::NeedsManualReview {
            conflict_reason, ..
        }) => {
            conn.execute(
                "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                params![conflict_reason, op.op_id.to_string()],
            )?;
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: conflict_reason,
                },
            });
            Ok(false)
        }
        Err(err) => {
            // B11: NEVER downgrade post-mutation or ManualReviewRequired errors to `undo_failed`!
            if hooks.mutation_published || matches!(err, AppError::ManualReviewRequired(_)) {
                let conflict = format!("undo_post_mutation_error: {err}");
                conn.execute(
                    "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                    params![conflict, op.op_id.to_string()],
                )?;
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    conflict: UndoConflict::RequiresManualReview { reason: conflict },
                });
                Ok(false)
            } else {
                conn.execute(
                    "UPDATE journal_ops SET status = 'undo_failed', error_code = 'UNDO_MOVE_FAILED', error_message = ?1 WHERE op_id = ?2",
                    params![err.to_string(), op.op_id.to_string()],
                )?;
                failed.push(UndoFailedItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    error_message: err.to_string(),
                });
                Ok(false)
            }
        }
    }
}

/// Undo `create_output` (e.g. split PDF): requires verified staging provenance (`staging_committed == 1`,
/// `staging_identity == dest_identity == live_identity`), NEVER deletes user-modified output, and
/// NEVER alters original source (B7).
fn undo_single_create_output_op(
    conn: &Connection,
    safety: &FileSafety,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    restored: &mut Vec<UndoRestoredItem>,
    conflicts: &mut Vec<UndoConflictItem>,
    failed: &mut Vec<UndoFailedItem>,
) -> Result<bool, AppError> {
    let dest_path = Path::new(&op.dest_path);
    let allow_cloud = safety.allow_hydrated_cloud_files();

    let Some(dest_root) = roots.root_for_dest(dest_path) else {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "create_output destination escapes authorized batch roots".into(),
            },
        });
        return Ok(false);
    };

    // B7: Strict provenance guard BEFORE probing or deleting anything.
    let recorded_stage_id = op
        .staging_identity
        .as_deref()
        .and_then(|s| FileIdentity::parse(s).ok());
    let recorded_dest_id = op
        .dest_identity
        .as_deref()
        .and_then(|s| FileIdentity::parse(s).ok());
    let (Some(recorded_stage_id), Some(recorded_dest_id)) = (recorded_stage_id, recorded_dest_id)
    else {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "create_output lacks recorded staging_identity/dest_identity provenance"
                    .into(),
            },
        });
        return Ok(false);
    };
    if !op.staging_committed || recorded_stage_id != recorded_dest_id {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "create_output lacks verified staging_committed provenance".into(),
            },
        });
        return Ok(false);
    }

    let dest_probe = match probe_path_under_root(dest_root, dest_path, allow_cloud) {
        Ok(p) => p,
        Err(err) => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: format!("create_output probe failed: {err}"),
                },
            });
            return Ok(false);
        }
    };

    let mut dest_file = match dest_probe {
        PinnedPathProbe::Absent => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationMissing,
            });
            return Ok(false);
        }
        PinnedPathProbe::SymlinkOrReparse { .. } | PinnedPathProbe::CloudPlaceholderDehydrated => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationIsSymlinkOrReparse,
            });
            return Ok(false);
        }
        PinnedPathProbe::Directory { .. } => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DestinationReplacedByDirectory,
            });
            return Ok(false);
        }
        PinnedPathProbe::OtherNonRegular => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: "output is not a regular file".into(),
                },
            });
            return Ok(false);
        }
        PinnedPathProbe::RegularFile(f) => f,
    };

    let expected_blake3 = match op.source_blake3.as_deref() {
        Some(h) => h.to_string(),
        None => {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview {
                    reason: "create_output missing recorded digest".into(),
                },
            });
            return Ok(false);
        }
    };

    let actual_id = dest_file.live_identity()?;
    let (actual_blake3, _) = dest_file.compute_blake3()?;
    drop(dest_file);

    if actual_id != recorded_dest_id {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::RequiresManualReview {
                reason: "create_output file identity changed".into(),
            },
        });
        return Ok(false);
    }

    // Strictly refuse deleting user-modified output even if allow_modified is set (SAFETY_AND_UNDO.md §5.2).
    if actual_blake3 != expected_blake3 {
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::DestinationModified {
                expected_blake3,
                actual_blake3,
            },
        });
        return Ok(false);
    }

    // Write-ahead undo_in_progress BEFORE unlinking unmodified derivative output.
    conn.execute(
        "UPDATE journal_ops SET status = 'undo_in_progress', undo_expected_blake3 = ?1 WHERE op_id = ?2",
        params![expected_blake3, op.op_id.to_string()],
    )?;

    let (parent_pin, name) = PinnedDir::open_parent_under_root(dest_root, dest_path, allow_cloud)?;
    let mut del_handle = parent_pin.open_file_for_move(&name, allow_cloud)?;
    let (recheck_hash, _) = del_handle.compute_blake3()?;
    if del_handle.live_identity()? != recorded_dest_id || recheck_hash != expected_blake3 {
        drop(del_handle);
        conn.execute(
            "UPDATE journal_ops SET status = 'undo_failed', error_code = 'CONCURRENT_EDIT' WHERE op_id = ?1",
            params![op.op_id.to_string()],
        )?;
        conflicts.push(UndoConflictItem {
            op_id: op.op_id,
            source_path: op.source_path.clone(),
            dest_path: op.dest_path.clone(),
            conflict: UndoConflict::DestinationModified {
                expected_blake3,
                actual_blake3: recheck_hash,
            },
        });
        return Ok(false);
    }

    let mut on_retire = |rp: &Path| persist_retire_path_wal(conn, op.op_id, rp);
    match delete_verified_output_file(
        &parent_pin,
        del_handle,
        &name,
        &recorded_dest_id,
        &expected_blake3,
        &op.op_id.to_string(),
        &mut on_retire,
    ) {
        Ok(RetireOutcome::Retired) => {}
        Ok(RetireOutcome::PreservedNeedsReview { reason }) => {
            conn.execute(
                "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                params![reason, op.op_id.to_string()],
            )?;
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::RequiresManualReview { reason },
            });
            return Ok(false);
        }
        Err(err) => {
            if matches!(err, AppError::ManualReviewRequired(_)) {
                let reason = err.to_string();
                conn.execute(
                    "UPDATE journal_ops SET status = 'needs_manual_review', conflict_reason = ?1 WHERE op_id = ?2",
                    params![reason, op.op_id.to_string()],
                )?;
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    conflict: UndoConflict::RequiresManualReview { reason },
                });
            } else {
                conn.execute(
                    "UPDATE journal_ops SET status = 'undo_failed', error_code = 'UNLINK_FAILED', error_message = ?1 WHERE op_id = ?2",
                    params![err.to_string(), op.op_id.to_string()],
                )?;
                failed.push(UndoFailedItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    error_message: err.to_string(),
                });
            }
            return Ok(false);
        }
    }

    let now = Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE journal_ops SET status = 'undone', undone_at = ?1 WHERE op_id = ?2",
        params![now, op.op_id.to_string()],
    )?;
    restored.push(UndoRestoredItem {
        op_id: op.op_id,
        from_dest_path: op.dest_path.clone(),
        restored_to_path: op.source_path.clone(),
        used_suffix_fallback: false,
        was_modified_since_move: false,
    });
    Ok(true)
}

/// Safe empty directory cleanup (SAFETY_AND_UNDO.md §5.3):
/// Removes ONLY directories recorded in `created_dirs` (`created_by_filesmate = 1`, `status = 'active'`),
/// with matching identity, zero remaining committed ops inside, strictly empty, via `remove_dir` ONLY!
fn try_cleanup_mkdir_op(
    conn: &Connection,
    safety: &FileSafety,
    roots: &BatchRootPins,
    op: &RawJournalOp,
    report_non_empty_conflict: bool,
    removed_empty_dirs: &mut Vec<String>,
    conflicts: &mut Vec<UndoConflictItem>,
) -> Result<bool, AppError> {
    let dir_row: Option<(String, String)> = conn
        .query_row(
            "SELECT dir_path, dir_identity FROM created_dirs
             WHERE op_id = ?1 AND created_by_filesmate = 1 AND status = 'active'",
            params![op.op_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((dir_path_str, dir_id_str)) = dir_row else {
        if report_non_empty_conflict {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DirNotCreatedByFilesMate,
            });
        }
        return Ok(false);
    };

    if has_remaining_committed_ops_under(conn, &dir_path_str)? {
        if report_non_empty_conflict {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DirNotEmpty,
            });
        }
        return Ok(false);
    }

    let expected_identity = FileIdentity::parse(&dir_id_str)?;
    let dir_path = Path::new(&dir_path_str);
    let Some(dir_root) = roots.root_for_dir_entry(dir_path) else {
        if report_non_empty_conflict {
            conflicts.push(UndoConflictItem {
                op_id: op.op_id,
                source_path: op.source_path.clone(),
                dest_path: op.dest_path.clone(),
                conflict: UndoConflict::DirNotCreatedByFilesMate,
            });
        }
        return Ok(false);
    };

    let (parent_pin, name) = match PinnedDir::open_parent_under_root(
        dir_root,
        dir_path,
        safety.allow_hydrated_cloud_files(),
    ) {
        Ok(pair) => pair,
        Err(AppError::FileNotFound(_)) => {
            let now = Utc::now().to_rfc3339();
            mark_dir_removed(conn, op.op_id, &now)?;
            return Ok(true);
        }
        Err(_) => return Ok(false),
    };

    // Write-ahead undo_in_progress before calling RemoveDirectoryW / unlinkat(AT_REMOVEDIR).
    conn.execute(
        "UPDATE journal_ops SET status = 'undo_in_progress' WHERE op_id = ?1",
        params![op.op_id.to_string()],
    )?;

    match parent_pin.remove_empty_dir_verified(&name, &expected_identity)? {
        RemoveEmptyDirOutcome::Removed => {
            let now = Utc::now().to_rfc3339();
            mark_dir_removed(conn, op.op_id, &now)?;
            removed_empty_dirs.push(dir_path_str);
            Ok(true)
        }
        RemoveEmptyDirOutcome::NotFound => {
            let now = Utc::now().to_rfc3339();
            mark_dir_removed(conn, op.op_id, &now)?;
            Ok(true)
        }
        RemoveEmptyDirOutcome::NotEmpty => {
            conn.execute(
                "UPDATE journal_ops SET status = 'committed' WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            if report_non_empty_conflict {
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    conflict: UndoConflict::DirNotEmpty,
                });
            }
            Ok(false)
        }
        RemoveEmptyDirOutcome::IdentityMismatch | RemoveEmptyDirOutcome::NotDirectoryOrReparse => {
            conn.execute(
                "UPDATE journal_ops SET status = 'committed' WHERE op_id = ?1",
                params![op.op_id.to_string()],
            )?;
            if report_non_empty_conflict {
                conflicts.push(UndoConflictItem {
                    op_id: op.op_id,
                    source_path: op.source_path.clone(),
                    dest_path: op.dest_path.clone(),
                    conflict: UndoConflict::DirNotCreatedByFilesMate,
                });
            }
            Ok(false)
        }
    }
}

/// Walk upward from `dest_path.parent()` up to (excluding) its trusted root after a single-file
/// `undo_operation`, removing any newly emptied FilesMate-created directories.
fn cleanup_empty_ancestors_up_to_root(
    conn: &Connection,
    safety: &FileSafety,
    roots: &BatchRootPins,
    dest_path: &Path,
    removed_empty_dirs: &mut Vec<String>,
) -> Result<(), AppError> {
    let Some(stop_root) = roots.root_for_dest(dest_path) else {
        return Ok(());
    };
    let mut cursor = dest_path.parent();
    let mut dummy_conflicts = Vec::new();

    while let Some(dir) = cursor {
        if relative_subpath_under(stop_root.path(), dir).is_none_or(|r| r.as_os_str().is_empty()) {
            break;
        }
        let dir_str = dir.to_string_lossy().into_owned();
        let mkdir_op_id: Option<String> = conn
            .query_row(
                "SELECT cd.op_id
                 FROM created_dirs cd
                 JOIN journal_ops jo ON jo.op_id = cd.op_id
                 WHERE cd.dir_path = ?1
                   AND cd.created_by_filesmate = 1
                   AND cd.status = 'active'
                   AND jo.op_kind = 'mkdir_created'
                   AND jo.status = 'committed'",
                params![dir_str],
                |r| r.get(0),
            )
            .optional()?;

        let Some(op_id_str) = mkdir_op_id else {
            break;
        };
        let op_id = op_id_str
            .parse::<OperationId>()
            .map_err(|e| AppError::Internal(format!("invalid op_id in created_dirs: {e}")))?;
        let raw_op = fetch_raw_op(conn, op_id)?;
        let removed = try_cleanup_mkdir_op(
            conn,
            safety,
            roots,
            &raw_op,
            false,
            removed_empty_dirs,
            &mut dummy_conflicts,
        )?;
        if !removed {
            break;
        }
        cursor = dir.parent();
    }
    Ok(())
}

fn mark_dir_removed(conn: &Connection, op_id: OperationId, now: &str) -> Result<(), AppError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "UPDATE created_dirs SET status = 'removed', removed_at = ?1 WHERE op_id = ?2",
        params![now, op_id.to_string()],
    )?;
    tx.execute(
        "UPDATE journal_ops SET status = 'undone', undone_at = ?1 WHERE op_id = ?2",
        params![now, op_id.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

fn has_remaining_committed_ops_under(conn: &Connection, dir_path: &str) -> Result<bool, AppError> {
    let mut stmt = conn.prepare(
        "SELECT dest_path FROM journal_ops
         WHERE op_kind IN ('move_rename', 'create_output')
           AND status IN ('committed', 'in_progress', 'undo_in_progress')",
    )?;
    let dests = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let dir = Path::new(dir_path);
    for d in dests {
        if relative_subpath_under(dir, Path::new(&d)).is_some_and(|rel| !rel.as_os_str().is_empty())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn recreate_missing_dirs_under_root(
    watched_root: &PinnedDir,
    rel_parent: &Path,
    allow_hydrated_cloud: bool,
) -> Result<(), AppError> {
    let mut cur_dir: Option<PinnedDir> = None;
    for comp in rel_parent.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                let seg_str = seg.to_str().ok_or_else(|| AppError::PathProtected {
                    path: rel_parent.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::InvalidUtf8Filename,
                })?;
                let parent_ref = cur_dir.as_ref().unwrap_or(watched_root);
                let _ = parent_ref.create_dir_exclusive(seg_str)?;
                cur_dir =
                    Some(parent_ref.open_descendant_dir(Path::new(seg_str), allow_hydrated_cloud)?);
            }
            _ => {
                return Err(AppError::PathProtected {
                    path: rel_parent.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            }
        }
    }
    Ok(())
}

struct UndoJournalHooks<'a> {
    conn: &'a Connection,
    op_id: OperationId,
    mutation_published: bool,
}

impl MoveWriteAheadHooks for UndoJournalHooks<'_> {
    fn on_candidate_dest(&mut self, dest_path: &Path) -> Result<(), AppError> {
        self.conn.execute(
            "UPDATE journal_ops SET restored_path = ?1 WHERE op_id = ?2",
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
             SET undo_staging_committed = 1, restored_path = ?1, restored_identity = ?2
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
