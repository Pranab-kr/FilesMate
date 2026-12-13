mod common;

use std::fs::{self, FileTimes, OpenOptions};
use std::path::Path;
use std::sync::{Arc, Mutex};

use filesmate_core::FilesMateCore;
use filesmate_core::domain::{
    AppError, ConfidenceBand, DecisionTrace, FileCategory, FileId, Proposal, RoutingDecision,
    SourceConflictPolicy, UndoConflict, UndoOptions, WatchMode,
};
use filesmate_core::safety::MoveExecConfig;
use rusqlite::{Connection, OpenFlags, params};

use common::{TestSandbox, blake3_hex, write_bytes};

#[test]
fn full_batch_undo_restores_files_and_cleans_only_empty_filesmate_created_dirs() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    // Pre-existing directory MUST NEVER be removed on undo!
    let preexisting_dir = sb.workspace.join("PreExisting");
    fs::create_dir_all(&preexisting_dir).unwrap();

    let src1 = sb.workspace.join("inv_001.pdf");
    let src2 = sb.workspace.join("inv_002.pdf");
    write_bytes(&src1, b"invoice-one-payload");
    write_bytes(&src2, b"invoice-two-payload");

    let dst1 = sb
        .workspace
        .join("Finance")
        .join("2026")
        .join("2026-03-15_Acme_Invoice.pdf");
    let dst2 = preexisting_dir.join("2026-03-16_Beta_Invoice.pdf");

    let reqs = vec![
        sb.make_move_request(&src1, &dst1),
        sb.make_move_request(&src2, &dst2),
    ];

    let exec = core
        .journal()
        .execute_moves("manual_organize", &sb.workspace, reqs)
        .expect("execute batch");
    assert_eq!(exec.batch.status, "completed");
    assert_eq!(exec.succeeded.len(), 2);
    assert!(dst1.exists() && dst2.exists());
    assert!(!src1.exists() && !src2.exists());

    // Undo the full batch.
    let report = core
        .journal()
        .undo_batch(exec.batch.batch_id, UndoOptions::default())
        .expect("undo batch");
    assert_eq!(report.batch_final_status, "undone");
    assert_eq!(report.restored.len(), 2);
    assert!(report.conflicts.is_empty());
    assert!(report.failed.is_empty());

    // Exact original paths and hashes restored.
    assert_eq!(fs::read(&src1).unwrap(), b"invoice-one-payload");
    assert_eq!(fs::read(&src2).unwrap(), b"invoice-two-payload");
    // FilesMate-created nested dirs `Finance/2026` and `Finance` removed!
    assert!(!sb.workspace.join("Finance").exists());
    assert_eq!(report.removed_empty_dirs.len(), 2);
    // Pre-existing dir preserved untouched!
    assert!(preexisting_dir.exists());
}

#[test]
fn organize_undo_reorganize_same_category_folder_succeeds_cleanly() {
    // B12 / B17: Partial unique index on `created_dirs(dir_path) WHERE status = 'active'`
    // allows recreating & re-undoing the exact same category directory across batches!
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src = sb.workspace.join("invoice_cycle.pdf");
    let dst = sb
        .workspace
        .join("Finance")
        .join("2026")
        .join("Acme_Invoice.pdf");
    write_bytes(&src, b"cycle-payload");

    // Batch 1: organize -> creates Finance & Finance/2026.
    let exec1 = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .expect("batch 1 organize");
    assert_eq!(exec1.batch.status, "completed");
    assert!(dst.exists());

    // Undo 1: restores file & removes Finance/2026 and Finance (marking created_dirs 'removed').
    let undo1 = core
        .journal()
        .undo_batch(exec1.batch.batch_id, UndoOptions::default())
        .expect("batch 1 undo");
    assert_eq!(undo1.batch_final_status, "undone");
    assert_eq!(undo1.removed_empty_dirs.len(), 2);
    assert!(!sb.workspace.join("Finance").exists());
    assert!(src.exists());

    // Batch 2: reorganize into the EXACT SAME `Finance/2026` folder!
    let exec2 = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .expect("batch 2 reorganize into same category folder must succeed");
    assert_eq!(exec2.batch.status, "completed");
    assert_eq!(exec2.succeeded.len(), 1);
    assert!(dst.exists());

    // Undo 2: removes Finance/2026 and Finance again cleanly!
    let undo2 = core
        .journal()
        .undo_batch(exec2.batch.batch_id, UndoOptions::default())
        .expect("batch 2 undo");
    assert_eq!(undo2.batch_final_status, "undone");
    assert_eq!(undo2.removed_empty_dirs.len(), 2);
    assert!(!sb.workspace.join("Finance").exists());
    assert_eq!(fs::read(&src).unwrap(), b"cycle-payload");
}

#[test]
fn single_op_undo_preserves_siblings_and_cleans_emptied_dirs() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src_a = sb.workspace.join("a.pdf");
    let src_b = sb.workspace.join("b.pdf");
    write_bytes(&src_a, b"file-a");
    write_bytes(&src_b, b"file-b");

    let dst_a = sb.workspace.join("Receipts").join("a_renamed.pdf");
    let dst_b = sb.workspace.join("Receipts").join("b_renamed.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![
                sb.make_move_request(&src_a, &dst_a),
                sb.make_move_request(&src_b, &dst_b),
            ],
        )
        .unwrap();

    let op_a = exec.succeeded[0].op_id;
    let op_b = exec.succeeded[1].op_id;

    // Undo ONLY op_a -> sibling op_b and `Receipts/` remain intact!
    let rep_a = core
        .journal()
        .undo_operation(op_a, UndoOptions::default())
        .unwrap();
    assert_eq!(rep_a.restored.len(), 1);
    assert!(rep_a.removed_empty_dirs.is_empty());
    assert_eq!(rep_a.batch_final_status, "partially_undone");
    assert!(src_a.exists());
    assert!(dst_b.exists());
    assert!(sb.workspace.join("Receipts").exists());

    // Calling undo_operation again on op_a reports AlreadyUndone.
    let rep_dup = core
        .journal()
        .undo_operation(op_a, UndoOptions::default())
        .unwrap();
    assert!(matches!(
        rep_dup.conflicts.first().map(|c| &c.conflict),
        Some(UndoConflict::AlreadyUndone)
    ));

    // Now undo op_b -> `Receipts/` is newly empty and cleaned up automatically!
    let rep_b = core
        .journal()
        .undo_operation(op_b, UndoOptions::default())
        .unwrap();
    assert_eq!(rep_b.restored.len(), 1);
    assert_eq!(rep_b.removed_empty_dirs.len(), 1);
    assert_eq!(rep_b.batch_final_status, "undone");
    assert!(src_b.exists());
    assert!(!sb.workspace.join("Receipts").exists());
}

#[test]
fn non_empty_filesmate_created_dir_is_preserved_on_undo() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src = sb.workspace.join("doc.pdf");
    write_bytes(&src, b"doc-payload");
    let dst = sb.workspace.join("NewCategory").join("doc.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();

    // User places an extra file into `NewCategory` after FilesMate created it.
    let user_extra = sb.workspace.join("NewCategory").join("my_notes.txt");
    write_bytes(&user_extra, b"do not delete my notes!");

    let report = core
        .journal()
        .undo_batch(exec.batch.batch_id, UndoOptions::default())
        .unwrap();
    assert_eq!(report.restored.len(), 1);
    assert!(report.removed_empty_dirs.is_empty());
    assert!(
        report
            .conflicts
            .iter()
            .any(|c| c.conflict == UndoConflict::DirNotEmpty)
    );
    assert!(user_extra.exists());
    assert_eq!(fs::read(&user_extra).unwrap(), b"do not delete my notes!");
}

#[test]
fn forged_equal_size_and_mtime_drift_caught_by_unconditional_blake3_and_allow_modified_works() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let orig_bytes = b"AAAA_ORIGINAL_16";
    let forged_bytes = b"ZZZZ_MODIFIED_16"; // exact same 16-byte length!
    assert_eq!(orig_bytes.len(), forged_bytes.len());

    let src = sb.workspace.join("contract.txt");
    write_bytes(&src, orig_bytes);
    let dst = sb.workspace.join("Legal").join("contract.txt");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let op_id = exec.succeeded[0].op_id;

    // Capture exact mtime, overwrite same-length bytes IN PLACE (preserving inode/FileIndex),
    // and forge back the exact original mtime!
    let orig_mtime = fs::metadata(&dst).unwrap().modified().unwrap();
    fs::write(&dst, forged_bytes).unwrap();
    let f = OpenOptions::new().write(true).open(&dst).unwrap();
    f.set_times(FileTimes::new().set_modified(orig_mtime))
        .expect("forge mtime back to original");
    drop(f);
    assert_eq!(fs::metadata(&dst).unwrap().len(), orig_bytes.len() as u64);

    // Conservative default (`allow_modified = false`) MUST catch the forged edit via unconditional BLAKE3!
    let conservative = core
        .journal()
        .undo_operation(op_id, UndoOptions::default())
        .unwrap();
    assert!(conservative.restored.is_empty());
    assert_eq!(conservative.conflicts.len(), 1);
    assert_eq!(
        conservative.conflicts[0].conflict,
        UndoConflict::DestinationModified {
            expected_blake3: blake3_hex(orig_bytes),
            actual_blake3: blake3_hex(forged_bytes),
        }
    );
    assert!(dst.exists());
    assert!(!src.exists());

    // Explicit opt-in (`allow_modified = true`) succeeds for genuine in-place edit and flags `was_modified_since_move = true`!
    let allowed = core
        .journal()
        .undo_operation(
            op_id,
            UndoOptions {
                allow_modified: true,
                on_source_conflict: SourceConflictPolicy::Skip,
            },
        )
        .unwrap();
    assert_eq!(allowed.restored.len(), 1);
    assert!(allowed.restored[0].was_modified_since_move);
    assert_eq!(fs::read(&src).unwrap(), forged_bytes);
}

#[test]
fn undo_rejects_replaced_dest_identity_even_with_allow_modified_and_never_overwrites_dest_identity()
{
    // B13 / B17: Replacing `dst` with a brand-new OS object (new inode/FileIndex) MUST be rejected
    // even when `allow_modified = true`, and `dest_identity` in SQLite MUST remain unchanged!
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src = sb.workspace.join("report.txt");
    write_bytes(&src, b"original-report");
    let dst = sb.workspace.join("Reports").join("report_2026.txt");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let op_id = exec.succeeded[0].op_id;

    let recorded_dest_id: String = core
        .journal()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT dest_identity FROM journal_ops WHERE op_id = ?1",
                params![op_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();

    // Replace `dst` with a completely new file created elsewhere & renamed into place so its
    // OS FileIdentity strictly differs from `recorded_dest_id` (even on NTFS file-index reuse).
    let replacement = sb.workspace.join("Reports").join("replacement_other.txt");
    write_bytes(&replacement, b"replaced-by-unrelated-file");
    let old_keep = sb.workspace.join("Reports").join("old_pinned_slot.txt");
    fs::rename(&dst, &old_keep).unwrap();
    fs::rename(&replacement, &dst).unwrap();

    let rep = core
        .journal()
        .undo_operation(
            op_id,
            UndoOptions {
                allow_modified: true,
                on_source_conflict: SourceConflictPolicy::Skip,
            },
        )
        .unwrap();

    assert!(rep.restored.is_empty());
    assert!(matches!(
        rep.conflicts.first().map(|c| &c.conflict),
        Some(UndoConflict::RequiresManualReview { .. })
    ));
    assert_eq!(fs::read(&dst).unwrap(), b"replaced-by-unrelated-file");
    assert!(!src.exists());

    // Confirm recorded `dest_identity` in SQLite was NEVER overwritten!
    let after_dest_id: String = core
        .journal()
        .with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT dest_identity FROM journal_ops WHERE op_id = ?1",
                params![op_id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(after_dest_id, recorded_dest_id);
}

#[test]
fn undo_restores_exact_original_filename_verbatim_without_forward_sanitization() {
    // B13 / B17: Legal original filename with double underscores & spaces MUST restore verbatim!
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let original_name = "report__final  (draft)__v2.PDF";
    let src = sb.workspace.join(original_name);
    write_bytes(&src, b"exact-verbatim-restore-bytes");
    let dst = sb.workspace.join("Docs").join("2026-03-15_Report.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let op_id = exec.succeeded[0].op_id;
    assert!(!src.exists());

    let rep = core
        .journal()
        .undo_operation(op_id, UndoOptions::default())
        .unwrap();
    assert_eq!(rep.restored.len(), 1);
    assert_eq!(rep.restored[0].restored_to_path, src.to_string_lossy());
    assert!(!rep.restored[0].used_suffix_fallback);
    assert_eq!(fs::read(&src).unwrap(), b"exact-verbatim-restore-bytes");
}

#[test]
fn undo_persists_undo_in_progress_wal_before_recreating_missing_parent_dir() {
    // B17: Prove Step 4 (`status = 'undo_in_progress'`, `restored_path`, `undo_expected_blake3`)
    // is durably committed to SQLite WAL strictly BEFORE Step 5 recreates a missing source parent dir!
    let sb = TestSandbox::new();
    let safety = sb.safety.clone().with_max_depth(2);

    let sub_dir = sb.workspace.join("DeletedSubfolder");
    fs::create_dir_all(&sub_dir).unwrap();
    let src = sub_dir.join("archived_note.txt");
    write_bytes(&src, b"deep-subfolder-payload");
    let dst = sb.workspace.join("Organized").join("archived_note.txt");

    let db_path = sb.app_paths.journal_db_path();
    let observed = Arc::new(Mutex::new(
        None::<(bool, String, Option<String>, Option<String>)>,
    ));
    let observed_hook = Arc::clone(&observed);
    let db_path_hook = db_path.clone();

    let cfg = MoveExecConfig {
        on_before_undo_recreate_parent: Some(Arc::new(move |missing_parent: &Path| {
            let parent_existed_yet = missing_parent.exists();
            let ro = Connection::open_with_flags(
                &db_path_hook,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .expect("open read-only WAL observer");
            let row: (String, Option<String>, Option<String>) = ro
                .query_row(
                    "SELECT status, restored_path, undo_expected_blake3
                     FROM journal_ops WHERE op_kind = 'move_rename' LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .expect("read WAL row");
            *observed_hook.lock().unwrap() = Some((parent_existed_yet, row.0, row.1, row.2));
        })),
        ..MoveExecConfig::default()
    };

    let core = FilesMateCore::open_with_safety_and_config(sb.app_paths.clone(), safety, cfg)
        .expect("open core");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let op_id = exec.succeeded[0].op_id;

    // Delete the original parent directory before Undo!
    fs::remove_dir(&sub_dir).unwrap();
    assert!(!sub_dir.exists());

    let rep = core
        .journal()
        .undo_operation(op_id, UndoOptions::default())
        .unwrap();
    assert_eq!(rep.restored.len(), 1);
    assert_eq!(fs::read(&src).unwrap(), b"deep-subfolder-payload");

    let (parent_existed, status, restored_path, undo_hash) = observed
        .lock()
        .unwrap()
        .clone()
        .expect("hook must have executed between Step 4 and Step 5");
    assert!(
        !parent_existed,
        "missing parent directory MUST NOT be recreated before WAL undo_in_progress commits"
    );
    assert_eq!(status, "undo_in_progress");
    assert_eq!(
        restored_path.as_deref(),
        Some(src.to_string_lossy().as_ref())
    );
    assert_eq!(
        undo_hash.as_deref(),
        Some(blake3_hex(b"deep-subfolder-payload").as_str())
    );
}

#[test]
fn source_occupied_skip_and_restore_with_suffix_never_clobber() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src = sb.workspace.join("statement.pdf");
    write_bytes(&src, b"moved-statement");
    let dst = sb.workspace.join("Bank").join("statement_2026.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let op_id = exec.succeeded[0].op_id;

    // A new unrelated file now occupies original `source_path`.
    write_bytes(&src, b"BRAND-NEW-UNRELATED-FILE");

    // 1. Default Skip policy refuses to clobber.
    let rep_skip = core
        .journal()
        .undo_operation(op_id, UndoOptions::default())
        .unwrap();
    assert!(rep_skip.restored.is_empty());
    assert!(matches!(
        rep_skip.conflicts.first().map(|c| &c.conflict),
        Some(UndoConflict::SourceOccupied { .. })
    ));
    assert_eq!(fs::read(&src).unwrap(), b"BRAND-NEW-UNRELATED-FILE");
    assert!(dst.exists());

    // 2. RestoreWithSuffix restores to `statement (restored).pdf` without touching `statement.pdf`!
    let rep_suffix = core
        .journal()
        .undo_operation(
            op_id,
            UndoOptions {
                allow_modified: false,
                on_source_conflict: SourceConflictPolicy::RestoreWithSuffix,
            },
        )
        .unwrap();
    assert_eq!(rep_suffix.restored.len(), 1);
    assert!(rep_suffix.restored[0].used_suffix_fallback);
    let restored_path = sb.workspace.join("statement (restored).pdf");
    assert_eq!(
        rep_suffix.restored[0].restored_to_path,
        restored_path.to_string_lossy()
    );
    assert_eq!(fs::read(&restored_path).unwrap(), b"moved-statement");
    assert_eq!(fs::read(&src).unwrap(), b"BRAND-NEW-UNRELATED-FILE");
}

#[test]
fn destination_missing_and_destination_replaced_by_directory_handled_safely() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src1 = sb.workspace.join("missing_test.pdf");
    let src2 = sb.workspace.join("replaced_dir_test.pdf");
    write_bytes(&src1, b"one");
    write_bytes(&src2, b"two");

    let dst1 = sb.workspace.join("Archive").join("missing_test.pdf");
    let dst2 = sb.workspace.join("Archive").join("replaced_dir_test.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![
                sb.make_move_request(&src1, &dst1),
                sb.make_move_request(&src2, &dst2),
            ],
        )
        .unwrap();

    // Remove dst1 externally; replace dst2 with a directory!
    fs::remove_file(&dst1).unwrap();
    fs::remove_file(&dst2).unwrap();
    fs::create_dir_all(&dst2).unwrap();

    let rep = core
        .journal()
        .undo_batch(exec.batch.batch_id, UndoOptions::default())
        .unwrap();
    assert!(rep.restored.is_empty());
    assert!(
        rep.conflicts
            .iter()
            .any(|c| c.conflict == UndoConflict::DestinationMissing)
    );
    assert!(
        rep.conflicts
            .iter()
            .any(|c| c.conflict == UndoConflict::DestinationReplacedByDirectory)
    );
    assert!(dst2.is_dir(), "replacing directory must remain untouched");
}

#[test]
fn create_output_staged_publish_refuses_adoption_and_undo_refuses_user_edited_output() {
    // B7: `publish_created_output` exclusively stages & publishes new outputs (never adopts
    // existing files), and Undo removes only unmodified outputs with verified staging provenance.
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let orig_pdf = sb.workspace.join("scan_bundle.pdf");
    write_bytes(&orig_pdf, b"original-multi-doc-pdf");

    let split_ok = sb.workspace.join("Splits").join("split_page1.pdf");
    let split_edited = sb.workspace.join("Splits").join("split_page2.pdf");
    let preexisting = sb.workspace.join("already_there.pdf");
    write_bytes(&preexisting, b"preexisting-user-file");

    let make_prop = |dest: &Path| {
        let trace = DecisionTrace::minimal(
            FileCategory::Document,
            1.0,
            RoutingDecision::AutoApply,
            "pdf_split",
        );
        let proposal = Proposal {
            file_id: FileId::new(),
            source_path: orig_pdf.to_string_lossy().into_owned(),
            proposed_dest_path: dest.to_string_lossy().into_owned(),
            category: FileCategory::Document,
            confidence: 1.0,
            confidence_band: ConfidenceBand::High,
            routing_decision: RoutingDecision::AutoApply,
            decision_trace: trace.clone(),
            warnings: Vec::new(),
            rule_id: None,
        };
        (proposal, trace)
    };

    // 0. Refuses overwriting/adopting an existing file AND refuses targeting source_path itself.
    let (p_ex, t_ex) = make_prop(&preexisting);
    let err_exist = core
        .journal()
        .publish_created_output(
            "pdf_split",
            &sb.workspace,
            &orig_pdf,
            &preexisting,
            b"do-not-overwrite",
            p_ex,
            t_ex,
        )
        .expect_err("publish_created_output MUST refuse existing file");
    assert!(matches!(err_exist, AppError::CollisionUnresolved(_)));
    assert_eq!(fs::read(&preexisting).unwrap(), b"preexisting-user-file");

    let (p_self, t_self) = make_prop(&orig_pdf);
    let err_self = core
        .journal()
        .publish_created_output(
            "pdf_split",
            &sb.workspace,
            &orig_pdf,
            &orig_pdf,
            b"self-overwrite",
            p_self,
            t_self,
        )
        .expect_err("publish_created_output MUST refuse dest == source");
    assert!(matches!(err_self, AppError::ValidationError(_)));

    // 1. Staged publish creates output cleanly & unmodified split output is removed on Undo.
    let (p1, t1) = make_prop(&split_ok);
    let (_, op1) = core
        .journal()
        .publish_created_output(
            "pdf_split",
            &sb.workspace,
            &orig_pdf,
            &split_ok,
            b"split-page-1-bytes",
            p1,
            t1,
        )
        .unwrap();
    assert_eq!(fs::read(&split_ok).unwrap(), b"split-page-1-bytes");

    let (p2, t2) = make_prop(&split_edited);
    let (_, op2) = core
        .journal()
        .publish_created_output(
            "pdf_split",
            &sb.workspace,
            &orig_pdf,
            &split_edited,
            b"split-page-2-original",
            p2,
            t2,
        )
        .unwrap();

    let rep1 = core
        .journal()
        .undo_operation(op1.op_id, UndoOptions::default())
        .unwrap();
    assert_eq!(rep1.restored.len(), 1);
    assert!(!split_ok.exists());
    assert_eq!(fs::read(&orig_pdf).unwrap(), b"original-multi-doc-pdf");

    // 2. User edits split_page2.pdf -> Undo MUST refuse deleting it even with allow_modified = true!
    fs::write(&split_edited, b"USER-ANNOTATED-PDF-CONTENT").unwrap();
    let rep2 = core
        .journal()
        .undo_operation(
            op2.op_id,
            UndoOptions {
                allow_modified: true,
                on_source_conflict: SourceConflictPolicy::Skip,
            },
        )
        .unwrap();
    assert!(rep2.restored.is_empty());
    assert!(matches!(
        rep2.conflicts.first().map(|c| &c.conflict),
        Some(UndoConflict::DestinationModified { .. })
    ));
    assert_eq!(
        fs::read(&split_edited).unwrap(),
        b"USER-ANNOTATED-PDF-CONTENT"
    );
}

#[test]
fn execute_moves_validates_destinations_before_mkdir_and_enforces_queue_only_and_weak_markers() {
    // B5 + I6: Blocked destinations & QueueOnly/uncertain-project-marker holds MUST NOT create
    // any directories or move any files!
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src_good = sb.downloads.join("invoice_dl.pdf");
    write_bytes(&src_good, b"invoice-dl-payload");

    // 1. B5: Destination escaping watched_root (outside Downloads) -> ZERO directories created!
    let escaped_dir = sb.fake_home.join("EscapedUnauthorizedFolder");
    let escaped_dst = escaped_dir.join("invoice_dl.pdf");
    let res_esc = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.downloads,
            vec![sb.make_move_request(&src_good, &escaped_dst)],
        )
        .unwrap();
    assert!(res_esc.succeeded.is_empty());
    assert_eq!(res_esc.failed.len(), 1);
    assert_eq!(res_esc.failed[0].error_code, "PATH_PROTECTED");
    assert!(
        !escaped_dir.exists(),
        "B5: blocked destination MUST NOT create any directory"
    );
    assert!(src_good.exists());

    // 2. I6: WatchMode::QueueOnly MUST refuse automatic execution & create zero directories!
    let queue_dir = sb.downloads.join("QueueOnlyCategory");
    let queue_dst = queue_dir.join("invoice_dl.pdf");
    let res_queue = core
        .journal()
        .execute_moves_with_policy(
            "watcher",
            &sb.downloads,
            WatchMode::QueueOnly,
            None,
            vec![sb.make_move_request(&src_good, &queue_dst)],
        )
        .unwrap();
    assert!(res_queue.succeeded.is_empty());
    assert_eq!(res_queue.failed.len(), 1);
    assert_eq!(res_queue.failed[0].error_code, "QUEUE_ONLY_MODE");
    assert!(
        !queue_dir.exists(),
        "I6: QueueOnly hold MUST NOT create target directories"
    );
    assert!(src_good.exists());

    // 3. B5: Missing source file MUST be rejected in preflight BEFORE creating any directory!
    let missing_src = sb.downloads.join("does_not_exist_yet.pdf");
    let missing_dir = sb.downloads.join("ShouldNeverBeCreatedForMissingSource");
    let missing_dst = missing_dir.join("does_not_exist_yet.pdf");
    let res_missing = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.downloads,
            vec![sb.make_move_request(&missing_src, &missing_dst)],
        )
        .unwrap();
    assert!(res_missing.succeeded.is_empty());
    assert_eq!(res_missing.failed.len(), 1);
    assert_eq!(res_missing.failed[0].error_code, "FILE_NOT_FOUND");
    assert!(
        !missing_dir.exists(),
        "B5: missing source MUST NOT create destination directories"
    );

    // 4. I6: Convenience `execute_moves` with automatic trigger (`"watcher"`) MUST fail closed
    // to `QueueOnly` even without calling `execute_moves_with_policy`!
    let auto_watcher_dir = sb.downloads.join("AutoWatcherFailClosed");
    let auto_watcher_dst = auto_watcher_dir.join("invoice_dl.pdf");
    let res_watcher_default = core
        .journal()
        .execute_moves(
            "watcher",
            &sb.downloads,
            vec![sb.make_move_request(&src_good, &auto_watcher_dst)],
        )
        .unwrap();
    assert!(res_watcher_default.succeeded.is_empty());
    assert_eq!(res_watcher_default.failed.len(), 1);
    assert_eq!(res_watcher_default.failed[0].error_code, "QUEUE_ONLY_MODE");
    assert!(!auto_watcher_dir.exists());

    // 5. I6: Standalone weak project marker (`Downloads/package.json`) is held for review on
    // AutoApplyHighConfidence automatic runs (creating zero directories), while explicit
    // `review_approve` is allowed!
    let lone_pkg = sb.downloads.join("package.json");
    write_bytes(&lone_pkg, br#"{"name":"downloaded-sample"}"#);
    let pkg_dir = sb.downloads.join("CodeManifests");
    let pkg_dst = pkg_dir.join("package.json");

    let res_auto = core
        .journal()
        .execute_moves_with_policy(
            "watcher",
            &sb.downloads,
            WatchMode::AutoApplyHighConfidence,
            None,
            vec![sb.make_move_request(&lone_pkg, &pkg_dst)],
        )
        .unwrap();
    assert!(res_auto.succeeded.is_empty());
    assert_eq!(res_auto.failed.len(), 1);
    assert_eq!(
        res_auto.failed[0].error_code,
        "HELD_UNCERTAIN_PROJECT_MARKER"
    );
    assert!(!pkg_dir.exists());
    assert!(lone_pkg.exists());

    // Explicit user approval (`review_approve`) succeeds AND persists the uncertain-marker warning
    // into `DecisionTrace.validation_warnings` (I2)!
    let res_approve = core
        .journal()
        .execute_moves_with_policy(
            "review_approve",
            &sb.downloads,
            WatchMode::QueueOnly,
            None,
            vec![sb.make_move_request(&lone_pkg, &pkg_dst)],
        )
        .unwrap();
    assert_eq!(res_approve.succeeded.len(), 1);
    assert!(pkg_dst.exists());
    assert!(
        res_approve.succeeded[0]
            .decision_trace
            .validation_warnings
            .iter()
            .any(|w| w.contains("uncertain_project_marker")),
        "I2: safety warnings must persist into DecisionTrace.validation_warnings"
    );

    // 6. I2 (Windows): `Zone.Identifier` download-origin metadata is captured handle-relative,
    // capped to 3 URL path segments with userinfo/query stripped, and persisted in `DecisionTrace`!
    #[cfg(windows)]
    {
        let dl_src = sb.downloads.join("stripe_dl.pdf");
        write_bytes(&dl_src, b"%PDF-1.7-stripe");
        let zone_stream = format!("{}:Zone.Identifier", dl_src.display());
        fs::write(
            &zone_stream,
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://user:secret@billing.stripe.com/v1/acct/inv/extra-secret/file.pdf?tok=99#top\r\n",
        )
        .expect("attach Zone.Identifier ADS");

        let dl_dst = sb.downloads.join("Billing").join("2026_Stripe.pdf");
        let res_dl = core
            .journal()
            .execute_moves(
                "manual_organize",
                &sb.downloads,
                vec![sb.make_move_request(&dl_src, &dl_dst)],
            )
            .unwrap();
        assert_eq!(res_dl.succeeded.len(), 1);
        let origin_ev = res_dl.succeeded[0]
            .decision_trace
            .evidence
            .iter()
            .find(|e| e.source == filesmate_core::domain::EvidenceSource::DownloadOrigin)
            .expect("I2: DownloadOrigin evidence must be persisted in DecisionTrace");
        assert!(
            origin_ev
                .detail
                .contains("https://billing.stripe.com/v1/acct/inv"),
            "3-segment capped hostUrl expected, got: {}",
            origin_ev.detail
        );
        assert!(
            !origin_ev.detail.contains("extra-secret")
                && !origin_ev.detail.contains("secret")
                && !origin_ev.detail.contains("tok=99"),
            "userinfo, query, and 4th+ URL segments must be stripped: {}",
            origin_ev.detail
        );
    }
}

#[test]
fn forced_cross_volume_batch_execute_and_full_undo_roundtrip() {
    let sb = TestSandbox::new();
    let cfg = MoveExecConfig {
        force_cross_device: true,
        ..MoveExecConfig::default()
    };
    let core =
        FilesMateCore::open_with_safety_and_config(sb.app_paths.clone(), sb.safety.clone(), cfg)
            .unwrap();

    let src = sb.workspace.join("cross_vol_receipt.pdf");
    write_bytes(&src, b"cross-volume-roundtrip-bytes-42");
    let dst = sb.workspace.join("Expenses").join("receipt_2026.pdf");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    assert_eq!(exec.succeeded.len(), 1);
    assert!(exec.succeeded[0].is_cross_device);
    assert!(!src.exists());
    assert!(dst.exists());

    let rep = core
        .journal()
        .undo_batch(exec.batch.batch_id, UndoOptions::default())
        .unwrap();
    assert_eq!(rep.batch_final_status, "undone");
    assert_eq!(rep.restored.len(), 1);
    assert_eq!(fs::read(&src).unwrap(), b"cross-volume-roundtrip-bytes-42");
    assert!(!sb.workspace.join("Expenses").exists());
}

#[test]
fn source_occupied_by_directory_and_history_queries_work_cleanly() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let src = sb.workspace.join("notes.txt");
    write_bytes(&src, b"my-notes-content");
    let dst = sb.workspace.join("Docs").join("notes_clean.txt");

    let exec = core
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src, &dst)],
        )
        .unwrap();
    let batch_id = exec.batch.batch_id;
    let op_id = exec.succeeded[0].op_id;

    // Verify list_history_batches and get_batch_details return accurate immutable snapshots.
    let (batches, total) = core.journal().list_history_batches(10, 0, None).unwrap();
    assert_eq!(total, 1);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].batch_id, batch_id);
    let (batch_rec, ops) = core.journal().get_batch_details(batch_id).unwrap();
    assert_eq!(batch_rec.status, "completed");
    assert_eq!(ops.len(), 2); // 1 mkdir_created + 1 move_rename

    // Create a DIRECTORY at original `source_path` -> Skip refuses to clobber directory!
    fs::create_dir_all(&src).unwrap();
    let rep_skip = core
        .journal()
        .undo_operation(op_id, UndoOptions::default())
        .unwrap();
    assert!(matches!(
        rep_skip.conflicts.first().map(|c| &c.conflict),
        Some(UndoConflict::SourceOccupied { .. })
    ));
    assert!(src.is_dir());

    // RestoreWithSuffix restores safely beside the occupying directory.
    let rep_suffix = core
        .journal()
        .undo_operation(
            op_id,
            UndoOptions {
                allow_modified: false,
                on_source_conflict: SourceConflictPolicy::RestoreWithSuffix,
            },
        )
        .unwrap();
    assert_eq!(rep_suffix.restored.len(), 1);
    assert!(src.is_dir());
    assert_eq!(
        fs::read(sb.workspace.join("notes (restored).txt")).unwrap(),
        b"my-notes-content"
    );
}

#[test]
fn directory_swapped_between_policy_validation_and_execution_fails_closed() {
    // B2/B6: Two directory-race scenarios between policy validation and execution:
    // (1) Existing validated dir: held `ValidatedDestAnchor` handle physically blocks displacement
    //     on Windows (OS sharing lock) and detects FileIdentity divergence on Linux!
    // (2) Missing dir created externally after policy validation (e.g., planted with `.git`):
    //     `mkdir_created` returns `AlreadyExists`, never binds into `expected_dir_identities`, and
    //     move execution MUST fail closed with `PATH_PROTECTED` on BOTH Windows and Linux!
    let sb = TestSandbox::new();

    // Case 1: Existing validated directory displacement attempt.
    let existing_dir = sb.workspace.join("ValidatedExisting");
    fs::create_dir_all(&existing_dir).unwrap();
    let src1 = sb.workspace.join("existing_dir_test.pdf");
    write_bytes(&src1, b"case-1-payload");
    let dst1 = existing_dir.join("existing_dir_test.pdf");

    let ws1 = sb.workspace.clone();
    let displaced_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let displaced_for_hook = Arc::clone(&displaced_flag);
    let cfg1 = MoveExecConfig {
        on_after_policy_before_exec: Some(Arc::new(move |validated_dest_dir: &Path| {
            let displaced = ws1.join("DisplacedOriginalDir");
            if fs::rename(validated_dest_dir, &displaced).is_ok() {
                displaced_for_hook.store(true, std::sync::atomic::Ordering::SeqCst);
                fs::create_dir(validated_dest_dir).expect("create swapped dir");
                fs::create_dir(validated_dest_dir.join(".git")).expect("plant .git marker");
            }
        })),
        ..MoveExecConfig::default()
    };
    let core1 =
        FilesMateCore::open_with_safety_and_config(sb.app_paths.clone(), sb.safety.clone(), cfg1)
            .unwrap();
    let exec1 = core1
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src1, &dst1)],
        )
        .unwrap();
    if displaced_flag.load(std::sync::atomic::Ordering::SeqCst) {
        // OS allowed displacing the open directory (Linux): FileIdentity binding MUST block move!
        assert!(exec1.succeeded.is_empty());
        assert_eq!(exec1.failed.len(), 1);
        assert_eq!(exec1.failed[0].error_code, "PATH_PROTECTED");
        assert_eq!(fs::read(&src1).unwrap(), b"case-1-payload");
        assert!(!dst1.exists());
    } else {
        // Held anchor handle physically prevented displacement on Windows!
        assert_eq!(exec1.succeeded.len(), 1);
        assert!(dst1.exists());
    }
    drop(core1);

    // Case 2: Externally created directory planted between policy validation and mkdir/execution.
    let planted_dir = sb.workspace.join("RacedExternalDir");
    let src2 = sb.workspace.join("important_report.pdf");
    write_bytes(&src2, b"must-not-enter-raced-dir");
    let dst2 = planted_dir.join("important_report.pdf");

    let cfg2 = MoveExecConfig {
        on_after_policy_before_exec: Some(Arc::new(move |target_dir: &Path| {
            fs::create_dir_all(target_dir.join(".git")).expect("plant external dir with .git");
        })),
        ..MoveExecConfig::default()
    };
    let core2 =
        FilesMateCore::open_with_safety_and_config(sb.app_paths.clone(), sb.safety.clone(), cfg2)
            .unwrap();
    let exec2 = core2
        .journal()
        .execute_moves(
            "manual_organize",
            &sb.workspace,
            vec![sb.make_move_request(&src2, &dst2)],
        )
        .expect("batch execution completes cleanly with rejected op");

    assert!(
        exec2.succeeded.is_empty(),
        "move into externally raced directory MUST be blocked fail-closed"
    );
    assert_eq!(exec2.failed.len(), 1);
    assert_eq!(exec2.failed[0].error_code, "PATH_PROTECTED");
    assert_eq!(
        fs::read(&src2).unwrap(),
        b"must-not-enter-raced-dir",
        "source file MUST remain untouched at original path"
    );
    assert!(
        !dst2.exists(),
        "externally raced directory MUST NOT receive the file"
    );
}
