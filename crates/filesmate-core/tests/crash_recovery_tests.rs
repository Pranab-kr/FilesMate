mod common;

use std::fs;
use std::path::Path;

use chrono::Utc;
use filesmate_core::FilesMateCore;
use filesmate_core::domain::{BatchId, OperationId};
use filesmate_core::safety::PinnedDir;
use rusqlite::params;

use common::{TestSandbox, blake3_hex, write_bytes};

fn file_identity_str(path: &Path) -> String {
    let parent = path.parent().unwrap();
    let name = path.file_name().unwrap().to_str().unwrap();
    let dir = PinnedDir::open_trusted_root(parent, false).unwrap();
    let f = dir.open_file_read(name, false).unwrap();
    f.live_identity().unwrap().to_db_string()
}

fn dir_identity_str(path: &Path) -> String {
    PinnedDir::open_trusted_root(path, false)
        .unwrap()
        .identity()
        .to_db_string()
}

/// Platform-valid synthetic OS identity for Case 4 tests where neither file exists on disk (B17).
fn synthetic_identity_str(index: u32) -> String {
    #[cfg(windows)]
    {
        format!("00000001:00000000:{index:08x}")
    }
    #[cfg(not(windows))]
    {
        format!("1:{index}")
    }
}

fn seed_batch(conn: &rusqlite::Connection, batch_id: BatchId, watched_root: &Path) {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO batches (batch_id, trigger_source, watched_root, status, total_ops, created_at)
         VALUES (?1, 'manual_organize', ?2, 'executing', 1, ?3)",
        params![
            batch_id.to_string(),
            watched_root.to_string_lossy().into_owned(),
            now
        ],
    )
    .expect("insert batch");
}

#[test]
fn crash_forward_case_a_mkdir_created_zero_unproven_adoption() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    // A1: Directory absent -> failed (CRASH_BEFORE_DIR_CREATE).
    let b1 = BatchId::new();
    let op1 = OperationId::new();
    let missing_dir = sb.workspace.join("NeverCreated");
    // A2: Directory exists, mkdir_owned_verified = 1 AND matching created_dirs -> committed.
    let op2 = OperationId::new();
    let owned_dir = sb.workspace.join("OwnedByFilesMate");
    fs::create_dir_all(&owned_dir).unwrap();
    let owned_id = dir_identity_str(&owned_dir);
    // A3: Directory exists, mkdir_owned_verified = 0 -> NEVER adopted, needs_manual_review!
    let op3 = OperationId::new();
    let unproven_dir = sb.workspace.join("PreExistingUnknown");
    fs::create_dir_all(&unproven_dir).unwrap();

    let now = Utc::now().to_rfc3339();
    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, b1, &sb.workspace);
            for (seq, op_id, dir, verified) in [
                (1, op1, &missing_dir, 0),
                (2, op2, &owned_dir, 1),
                (3, op3, &unproven_dir, 0),
            ] {
                conn.execute(
                    "INSERT INTO journal_ops (
                        op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                        mkdir_owned_verified, proposal_json, reason_json, created_at
                    ) VALUES (?1, ?2, ?3, 'mkdir_created', 'in_progress', '', ?4, ?5, '{}', '{}', ?6)",
                    params![
                        op_id.to_string(),
                        b1.to_string(),
                        seq,
                        dir.to_string_lossy().into_owned(),
                        verified,
                        now
                    ],
                )?;
            }
            conn.execute(
                "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                params![
                    op2.to_string(),
                    owned_dir.to_string_lossy().into_owned(),
                    b1.to_string(),
                    owned_id,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let report = core.journal().reconcile_unfinished_ops().unwrap();
    assert_eq!(report.inspected_ops, 3);
    assert_eq!(report.failed_ops, 1);
    assert_eq!(report.committed_ops, 1);
    assert_eq!(report.manual_review_ops, 1);

    core.journal()
        .with_connection(|conn| {
            let s1: String = conn.query_row(
                "SELECT status FROM journal_ops WHERE op_id = ?1",
                params![op1.to_string()],
                |r| r.get(0),
            )?;
            let s2: String = conn.query_row(
                "SELECT status FROM journal_ops WHERE op_id = ?1",
                params![op2.to_string()],
                |r| r.get(0),
            )?;
            let s3: String = conn.query_row(
                "SELECT status FROM journal_ops WHERE op_id = ?1",
                params![op3.to_string()],
                |r| r.get(0),
            )?;
            let adopted: i64 = conn.query_row(
                "SELECT COUNT(*) FROM created_dirs WHERE op_id = ?1",
                params![op3.to_string()],
                |r| r.get(0),
            )?;
            assert_eq!(s1, "failed");
            assert_eq!(s2, "committed");
            assert_eq!(s3, "needs_manual_review");
            assert_eq!(
                adopted, 0,
                "unproven dir MUST NEVER be adopted into created_dirs"
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn crash_forward_case_b_create_output_zero_unproven_adoption() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let batch = BatchId::new();
    let now = Utc::now().to_rfc3339();

    let orig_pdf = sb.workspace.join("combined.pdf");
    write_bytes(&orig_pdf, b"original-pdf-untouched");

    // B1: Output absent + verified staging -> cleans staging, failed.
    let op1 = OperationId::new();
    let out1 = sb.workspace.join("split_1.pdf");
    let stage1 = sb.workspace.join(format!(".filesmate-stage-{op1}"));
    write_bytes(&stage1, b"partial-stage");
    let stage1_id = file_identity_str(&stage1);

    // B2: Output exists, staging_committed = 1 + staging_identity == dest_identity == live + hash -> committed.
    let op2 = OperationId::new();
    let out2 = sb.workspace.join("split_2.pdf");
    write_bytes(&out2, b"verified-split-2");
    let out2_id = file_identity_str(&out2);
    let out2_hash = blake3_hex(b"verified-split-2");

    // B3: Output exists with IDENTICAL hash, BUT staging_committed = 0 -> NEVER adopt -> needs_manual_review!
    let op3 = OperationId::new();
    let out3 = sb.workspace.join("split_3.pdf");
    write_bytes(&out3, b"identical-user-file");
    let out3_hash = blake3_hex(b"identical-user-file");

    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, batch, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_path, staging_identity, staging_committed, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'create_output', 'in_progress', ?3, ?4, ?5, ?6, 0, '{}', '{}', ?7)",
                params![
                    op1.to_string(),
                    batch.to_string(),
                    orig_pdf.to_string_lossy().into_owned(),
                    out1.to_string_lossy().into_owned(),
                    stage1.to_string_lossy().into_owned(),
                    stage1_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'create_output', 'in_progress', ?3, ?4, ?5, 1, ?6, ?5, '{}', '{}', ?7)",
                params![
                    op2.to_string(),
                    batch.to_string(),
                    orig_pdf.to_string_lossy().into_owned(),
                    out2.to_string_lossy().into_owned(),
                    out2_id,
                    out2_hash,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, source_blake3, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'create_output', 'in_progress', ?3, ?4, 0, ?5, '{}', '{}', ?6)",
                params![
                    op3.to_string(),
                    batch.to_string(),
                    orig_pdf.to_string_lossy().into_owned(),
                    out3.to_string_lossy().into_owned(),
                    out3_hash,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let report = core.journal().reconcile_unfinished_ops().unwrap();
    assert_eq!(report.failed_ops, 1);
    assert_eq!(report.committed_ops, 1);
    assert_eq!(report.manual_review_ops, 1);
    assert!(!stage1.exists(), "verified staging file must be cleaned");
    assert!(out3.exists(), "unproven output must be preserved intact");
    assert_eq!(fs::read(&orig_pdf).unwrap(), b"original-pdf-untouched");
}

#[test]
fn crash_forward_case_c1_match_mismatch_and_unproven_identity() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let batch = BatchId::new();
    let now = Utc::now().to_rfc3339();

    // C1-match (same volume): src absent, dest exists with same identity AND matching BLAKE3 -> committed.
    let op_match = OperationId::new();
    let src_match = sb.workspace.join("c1_src_gone.pdf");
    let dst_match = sb.workspace.join("c1_dst_ok.pdf");
    write_bytes(&dst_match, b"exact-c1-content");
    let id_match = file_identity_str(&dst_match);
    let hash_match = blake3_hex(b"exact-c1-content");

    // C1-hash-mismatch: src absent, dest has matching identity but different content -> needs_manual_review!
    let op_mismatch = OperationId::new();
    let src_mismatch = sb.workspace.join("c1_src_mis.pdf");
    let dst_mismatch = sb.workspace.join("c1_dst_mis.pdf");
    write_bytes(&dst_mismatch, b"tampered-bytes");
    let id_mismatch = file_identity_str(&dst_mismatch);
    let expected_hash_mismatch = blake3_hex(b"original-bytes");

    // C1-unproven-identity: src absent, dest has IDENTICAL content, but DIFFERENT identity -> needs_manual_review!
    let op_unproven = OperationId::new();
    let src_unproven = sb.workspace.join("c1_src_unp.pdf");
    let dst_unproven = sb.workspace.join("c1_dst_unp.pdf");
    let decoy = sb.workspace.join("decoy_for_different_id.pdf");
    write_bytes(&dst_unproven, b"identical-content");
    write_bytes(&decoy, b"identical-content");
    let wrong_id = file_identity_str(&decoy);
    let hash_unproven = blake3_hex(b"identical-content");

    // C1-cross-volume-uncommitted: is_cross_device=1, staging_committed=0 -> needs_manual_review!
    let op_xdev_uncomm = OperationId::new();
    let src_xdev = sb.workspace.join("c1_xdev_src.pdf");
    let dst_xdev = sb.workspace.join("c1_xdev_dst.pdf");
    write_bytes(&dst_xdev, b"xdev-bytes");
    let id_xdev = file_identity_str(&dst_xdev);
    let hash_xdev = blake3_hex(b"xdev-bytes");

    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, batch, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, is_cross_device, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, 0, '{}', '{}', ?7)",
                params![
                    op_match.to_string(),
                    batch.to_string(),
                    src_match.to_string_lossy().into_owned(),
                    dst_match.to_string_lossy().into_owned(),
                    hash_match,
                    id_match,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, is_cross_device, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, 0, '{}', '{}', ?7)",
                params![
                    op_mismatch.to_string(),
                    batch.to_string(),
                    src_mismatch.to_string_lossy().into_owned(),
                    dst_mismatch.to_string_lossy().into_owned(),
                    expected_hash_mismatch,
                    id_mismatch,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, is_cross_device, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, 0, '{}', '{}', ?7)",
                params![
                    op_unproven.to_string(),
                    batch.to_string(),
                    src_unproven.to_string_lossy().into_owned(),
                    dst_unproven.to_string_lossy().into_owned(),
                    hash_unproven,
                    wrong_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, dest_identity, is_cross_device, staging_committed,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, ?6, 1, 0, '{}', '{}', ?7)",
                params![
                    op_xdev_uncomm.to_string(),
                    batch.to_string(),
                    src_xdev.to_string_lossy().into_owned(),
                    dst_xdev.to_string_lossy().into_owned(),
                    hash_xdev,
                    id_xdev,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let report = core.journal().reconcile_unfinished_ops().unwrap();
    assert_eq!(report.committed_ops, 1);
    assert_eq!(report.manual_review_ops, 3);

    core.journal()
        .with_connection(|conn| {
            let status_of = |op: OperationId| -> String {
                conn.query_row(
                    "SELECT status FROM journal_ops WHERE op_id = ?1",
                    params![op.to_string()],
                    |r| r.get(0),
                )
                .unwrap()
            };
            assert_eq!(status_of(op_match), "committed");
            assert_eq!(status_of(op_mismatch), "needs_manual_review");
            assert_eq!(status_of(op_unproven), "needs_manual_review");
            assert_eq!(status_of(op_xdev_uncomm), "needs_manual_review");
            Ok(())
        })
        .unwrap();
}

#[test]
fn crash_forward_case_c2_verified_vs_unverified_staging_cleanup() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let batch = BatchId::new();
    let now = Utc::now().to_rfc3339();

    // C2-verified: src exists, dest absent, staging matches staging_identity -> staging deleted, op failed.
    let op_ok = OperationId::new();
    let src_ok = sb.workspace.join("c2_src_ok.pdf");
    write_bytes(&src_ok, b"source-intact");
    let src_ok_id = file_identity_str(&src_ok);
    let src_ok_hash = blake3_hex(b"source-intact");
    let stage_ok = sb.workspace.join(format!(".filesmate-stage-{op_ok}"));
    write_bytes(&stage_ok, b"half-written-stage");
    let stage_ok_id = file_identity_str(&stage_ok);

    // C2-unverified: staging_identity is NULL -> NEVER unlink staging, op needs_manual_review!
    let op_unv = OperationId::new();
    let src_unv = sb.workspace.join("c2_src_unv.pdf");
    write_bytes(&src_unv, b"source-intact-2");
    let src_unv_id = file_identity_str(&src_unv);
    let src_unv_hash = blake3_hex(b"source-intact-2");
    let stage_unv = sb.workspace.join(format!(".filesmate-stage-{op_unv}"));
    write_bytes(&stage_unv, b"unverified-staging-must-stay");

    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, batch, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_path, staging_identity, source_blake3, source_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, ?7, ?8, '{}', '{}', ?9)",
                params![
                    op_ok.to_string(),
                    batch.to_string(),
                    src_ok.to_string_lossy().into_owned(),
                    sb.workspace
                        .join("c2_missing_dst.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    stage_ok.to_string_lossy().into_owned(),
                    stage_ok_id,
                    src_ok_hash,
                    src_ok_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_path, staging_identity, source_blake3, source_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'in_progress', ?3, ?4, ?5, NULL, ?6, ?7, '{}', '{}', ?8)",
                params![
                    op_unv.to_string(),
                    batch.to_string(),
                    src_unv.to_string_lossy().into_owned(),
                    sb.workspace
                        .join("c2_missing_dst2.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    stage_unv.to_string_lossy().into_owned(),
                    src_unv_hash,
                    src_unv_id,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let report = core.journal().reconcile_unfinished_ops().unwrap();
    assert_eq!(report.failed_ops, 1);
    assert_eq!(report.manual_review_ops, 1);
    assert!(
        !stage_ok.exists(),
        "ownership-verified staging must be cleaned"
    );
    assert!(src_ok.exists());
    assert!(
        stage_unv.exists(),
        "staging with NULL staging_identity MUST NEVER be unlinked"
    );
    assert!(src_unv.exists());
}

#[test]
fn crash_forward_case_c3a_staging_provenance_c3b_and_valid_c4() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let batch = BatchId::new();
    let now = Utc::now().to_rfc3339();

    // C3a-pass: both exist, staging_committed=1, staging_identity == dest_identity == live, all checks pass -> retires src, commits!
    let op_3a_ok = OperationId::new();
    let src_3a = sb.workspace.join("c3a_src.pdf");
    let dst_3a = sb.workspace.join("c3a_dst.pdf");
    write_bytes(&src_3a, b"verified-both-exist");
    write_bytes(&dst_3a, b"verified-both-exist");
    let src_3a_id = file_identity_str(&src_3a);
    let dst_3a_id = file_identity_str(&dst_3a);
    let hash_3a = blake3_hex(b"verified-both-exist");

    // C3a-source-modified: both exist, staging_committed=1, but source modified -> preserves BOTH -> needs_manual_review!
    let op_3a_mod = OperationId::new();
    let src_3a_m = sb.workspace.join("c3a_mod_src.pdf");
    let dst_3a_m = sb.workspace.join("c3a_mod_dst.pdf");
    write_bytes(&src_3a_m, b"source-edited-after-crash");
    write_bytes(&dst_3a_m, b"original-payload");
    let src_3a_m_id = file_identity_str(&src_3a_m);
    let dst_3a_m_id = file_identity_str(&dst_3a_m);
    let hash_3a_m = blake3_hex(b"original-payload");

    // C3a-staging-mismatch (B10.1 / B17): staging_committed=1, hashes match, BUT staging_identity != dest_identity -> NEVER retire source!
    let op_3a_bad_stage = OperationId::new();
    let src_3a_bs = sb.workspace.join("c3a_badstage_src.pdf");
    let dst_3a_bs = sb.workspace.join("c3a_badstage_dst.pdf");
    write_bytes(&src_3a_bs, b"staging-provenance-check");
    write_bytes(&dst_3a_bs, b"staging-provenance-check");
    let src_3a_bs_id = file_identity_str(&src_3a_bs);
    let dst_3a_bs_id = file_identity_str(&dst_3a_bs);
    let wrong_stage_id = synthetic_identity_str(999);
    let hash_3a_bs = blake3_hex(b"staging-provenance-check");

    // C3b: both exist with IDENTICAL hashes, staging_committed=0 -> NEVER unlink source -> needs_manual_review!
    let op_3b = OperationId::new();
    let src_3b = sb.workspace.join("c3b_src.pdf");
    let dst_3b = sb.workspace.join("c3b_dst.pdf");
    write_bytes(&src_3b, b"identical-content-3b");
    write_bytes(&dst_3b, b"identical-content-3b");
    let src_3b_id = file_identity_str(&src_3b);
    let hash_3b = blake3_hex(b"identical-content-3b");

    // C4 (B17): valid platform-native identity, neither src nor dst exists -> recovery_missing_src_and_dest (staging preserved!).
    let op_4 = OperationId::new();
    let stage_4 = sb.workspace.join(format!(".filesmate-stage-{op_4}"));
    write_bytes(&stage_4, b"keep-c4-staging");
    let stage_4_id = file_identity_str(&stage_4);
    let valid_c4_src_id = synthetic_identity_str(42);

    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, batch, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, is_cross_device, source_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'move_rename', 'in_progress', ?3, ?4, ?7, 1, 1, ?5, ?6, ?7, '{}', '{}', ?8)",
                params![
                    op_3a_ok.to_string(),
                    batch.to_string(),
                    src_3a.to_string_lossy().into_owned(),
                    dst_3a.to_string_lossy().into_owned(),
                    hash_3a,
                    src_3a_id,
                    dst_3a_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, is_cross_device, source_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'in_progress', ?3, ?4, ?7, 1, 1, ?5, ?6, ?7, '{}', '{}', ?8)",
                params![
                    op_3a_mod.to_string(),
                    batch.to_string(),
                    src_3a_m.to_string_lossy().into_owned(),
                    dst_3a_m.to_string_lossy().into_owned(),
                    hash_3a_m,
                    src_3a_m_id,
                    dst_3a_m_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, is_cross_device, source_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'move_rename', 'in_progress', ?3, ?4, ?5, 1, 1, ?6, ?7, ?8, '{}', '{}', ?9)",
                params![
                    op_3a_bad_stage.to_string(),
                    batch.to_string(),
                    src_3a_bs.to_string_lossy().into_owned(),
                    dst_3a_bs.to_string_lossy().into_owned(),
                    wrong_stage_id,
                    hash_3a_bs,
                    src_3a_bs_id,
                    dst_3a_bs_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, is_cross_device, source_blake3, source_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'move_rename', 'in_progress', ?3, ?4, 0, 1, ?5, ?6, '{}', '{}', ?7)",
                params![
                    op_3b.to_string(),
                    batch.to_string(),
                    src_3b.to_string_lossy().into_owned(),
                    dst_3b.to_string_lossy().into_owned(),
                    hash_3b,
                    src_3b_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_path, staging_identity, source_blake3, source_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 5, 'move_rename', 'in_progress', ?3, ?4, ?5, ?6, ?7, ?8, '{}', '{}', ?9)",
                params![
                    op_4.to_string(),
                    batch.to_string(),
                    sb.workspace
                        .join("c4_gone_src.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    sb.workspace
                        .join("c4_gone_dst.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    stage_4.to_string_lossy().into_owned(),
                    stage_4_id,
                    hash_3b,
                    valid_c4_src_id,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    let report = core.journal().reconcile_unfinished_ops().unwrap();
    assert_eq!(report.committed_ops, 1);
    assert_eq!(report.manual_review_ops, 4);

    let c3_bad = report
        .details
        .iter()
        .find(|d| d.op_id == op_3a_bad_stage)
        .expect("bad stage detail");
    assert_eq!(
        c3_bad.conflict_reason.as_deref(),
        Some("recovery_case3a_staging_dest_identity_mismatch")
    );

    let c4_detail = report
        .details
        .iter()
        .find(|d| d.op_id == op_4)
        .expect("c4 detail");
    assert_eq!(
        c4_detail.conflict_reason.as_deref(),
        Some("recovery_missing_src_and_dest"),
        "valid Case 4 identity fixture MUST reach Case 4 (None, None) branch"
    );

    // Case 3a verified retired src and kept dest.
    assert!(!src_3a.exists());
    assert!(dst_3a.exists());
    // Case 3a modified preserved BOTH.
    assert!(src_3a_m.exists());
    assert!(dst_3a_m.exists());
    // Case 3a mismatched staging_identity preserved BOTH!
    assert!(src_3a_bs.exists());
    assert!(dst_3a_bs.exists());
    // Case 3b preserved BOTH even though hashes matched!
    assert!(src_3b.exists(), "Case 3b MUST NEVER unlink source");
    assert!(dst_3b.exists());
    // Case 4 preserved staging.
    assert!(stage_4.exists());
}

#[test]
fn crash_reverse_undo_in_progress_cases_1_to_4_including_allow_modified_digest() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let batch = BatchId::new();
    let now = Utc::now().to_rfc3339();

    let original_hash = blake3_hex(b"before-user-edit");
    let modified_bytes = b"user-modified-content-approved-for-undo";
    let modified_hash = blake3_hex(modified_bytes);

    // Reverse Case 1 (same-volume, allow_modified=true): dest absent, restored present with
    // `dest_identity` AND `undo_expected_blake3 = modified_hash` (differs from source_blake3!) -> undone!
    let op_u1 = OperationId::new();
    let u1_dest = sb.workspace.join("u1_dest_gone.pdf");
    let u1_rest = sb.workspace.join("u1_restored.pdf");
    write_bytes(&u1_rest, modified_bytes);
    let u1_id = file_identity_str(&u1_rest);

    // Reverse Case 2: dest present (matching dest_identity & undo_expected_blake3), restored absent -> undo_failed (safe retry).
    let op_u2 = OperationId::new();
    let u2_dest = sb.workspace.join("u2_dest_still_here.pdf");
    let u2_rest = sb.workspace.join("u2_rest_missing.pdf");
    write_bytes(&u2_dest, b"u2-content");
    let u2_id = file_identity_str(&u2_dest);
    let u2_hash = blake3_hex(b"u2-content");

    // Reverse Case 3 (committed cross-volume undo): both dest & restored present, undo_staging_committed=1,
    // staging_identity == restored_identity == live, all 4 checks pass -> retires dest, marks undone!
    let op_u3 = OperationId::new();
    let u3_dest = sb.workspace.join("u3_dest_retire.pdf");
    let u3_rest = sb.workspace.join("u3_rest_published.pdf");
    write_bytes(&u3_dest, b"u3-cross-vol-undo");
    write_bytes(&u3_rest, b"u3-cross-vol-undo");
    let u3_dest_id = file_identity_str(&u3_dest);
    let u3_rest_id = file_identity_str(&u3_rest);
    let u3_hash = blake3_hex(b"u3-cross-vol-undo");

    // Reverse Case 3b: both present, undo_staging_committed=0 -> preserves both, needs_manual_review!
    let op_u3b = OperationId::new();
    let u3b_dest = sb.workspace.join("u3b_dest.pdf");
    let u3b_rest = sb.workspace.join("u3b_rest.pdf");
    write_bytes(&u3b_dest, b"u3b-content");
    write_bytes(&u3b_rest, b"u3b-content");
    let u3b_dest_id = file_identity_str(&u3b_dest);
    let u3b_hash = blake3_hex(b"u3b-content");

    // Reverse Case 4 (B17): valid platform-native identities, neither present -> recovery_undo_missing_dest_and_restored!
    let op_u4 = OperationId::new();
    let u4_src_id = synthetic_identity_str(101);
    let u4_dst_id = synthetic_identity_str(102);

    core.journal()
        .with_connection(|conn| {
            seed_batch(conn, batch, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path, restored_path,
                    source_blake3, undo_expected_blake3, source_identity, dest_identity, is_cross_device,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'move_rename', 'undo_in_progress', ?3, ?4, ?3, ?5, ?6, ?7, ?7, 0, '{}', '{}', ?8)",
                params![
                    op_u1.to_string(),
                    batch.to_string(),
                    u1_rest.to_string_lossy().into_owned(),
                    u1_dest.to_string_lossy().into_owned(),
                    original_hash,
                    modified_hash,
                    u1_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path, restored_path,
                    source_blake3, undo_expected_blake3, source_identity, dest_identity, is_cross_device,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'undo_in_progress', ?3, ?4, ?3, ?5, ?5, ?6, ?6, 0, '{}', '{}', ?7)",
                params![
                    op_u2.to_string(),
                    batch.to_string(),
                    u2_rest.to_string_lossy().into_owned(),
                    u2_dest.to_string_lossy().into_owned(),
                    u2_hash,
                    u2_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path, restored_path,
                    staging_identity, undo_staging_committed, is_cross_device, source_blake3, undo_expected_blake3,
                    source_identity, dest_identity, restored_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'move_rename', 'undo_in_progress', ?3, ?4, ?3, ?7, 1, 1, ?5, ?5, ?6, ?6, ?7, '{}', '{}', ?8)",
                params![
                    op_u3.to_string(),
                    batch.to_string(),
                    u3_rest.to_string_lossy().into_owned(),
                    u3_dest.to_string_lossy().into_owned(),
                    u3_hash,
                    u3_dest_id,
                    u3_rest_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path, restored_path,
                    undo_staging_committed, is_cross_device, source_blake3, undo_expected_blake3,
                    source_identity, dest_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'move_rename', 'undo_in_progress', ?3, ?4, ?3, 0, 1, ?5, ?5, ?6, ?6, '{}', '{}', ?7)",
                params![
                    op_u3b.to_string(),
                    batch.to_string(),
                    u3b_rest.to_string_lossy().into_owned(),
                    u3b_dest.to_string_lossy().into_owned(),
                    u3b_hash,
                    u3b_dest_id,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path, restored_path,
                    source_blake3, undo_expected_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 5, 'move_rename', 'undo_in_progress', ?3, ?4, ?3, ?5, ?5, ?6, ?7, '{}', '{}', ?8)",
                params![
                    op_u4.to_string(),
                    batch.to_string(),
                    sb.workspace
                        .join("u4_gone_src.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    sb.workspace
                        .join("u4_gone_dst.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    u2_hash,
                    u4_src_id,
                    u4_dst_id,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    // Re-open FilesMateCore to prove startup auto-reconciliation runs on open()!
    drop(core);
    let reopened =
        FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let report = reopened.startup_recovery();
    assert_eq!(report.inspected_ops, 5);
    assert_eq!(report.undone_ops, 2);
    assert_eq!(report.undo_failed_ops, 1);
    assert_eq!(report.manual_review_ops, 2);

    let u4_detail = report
        .details
        .iter()
        .find(|d| d.op_id == op_u4)
        .expect("u4 detail");
    assert_eq!(
        u4_detail.conflict_reason.as_deref(),
        Some("recovery_undo_missing_dest_and_restored"),
        "valid Reverse Case 4 identity fixture MUST reach Case 4 (None, None) branch"
    );

    assert!(u1_rest.exists());
    assert!(u2_dest.exists());
    assert!(
        !u3_dest.exists(),
        "Case 3 verified undo must retire dest_path"
    );
    assert!(u3_rest.exists());
    assert!(u3b_dest.exists(), "Case 3b uncommitted MUST preserve dest");
    assert!(
        u3b_rest.exists(),
        "Case 3b uncommitted MUST preserve restored"
    );
}

#[test]
fn crash_recovery_reconciles_abandoned_planned_batches_and_reverse_mkdir_create_output() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let now = Utc::now().to_rfc3339();

    // 1. B11/B17: Batch stuck in 'planning' with abandoned 'planned' ops.
    let b_plan = BatchId::new();
    let op_plan_dir = OperationId::new();
    let op_plan_move = OperationId::new();

    // 2. B17: Reverse recovery for `mkdir_created` (`undo_in_progress`):
    //    - absent dir -> undone + created_dirs='removed'
    //    - present dir with matching identity -> reverted to committed (preserved)
    //    - replaced by regular file -> needs_manual_review
    let b_rev = BatchId::new();
    let op_rm_absent = OperationId::new();
    let op_rm_still = OperationId::new();
    let op_rm_bad = OperationId::new();
    let dir_absent = sb.workspace.join("RevDirGone");
    let dir_still = sb.workspace.join("RevDirStill");
    let dir_replaced = sb.workspace.join("RevDirReplacedByFile");
    fs::create_dir_all(&dir_still).unwrap();
    let dir_still_id = dir_identity_str(&dir_still);
    write_bytes(&dir_replaced, b"file-replacing-dir");

    // 3. B17: Reverse recovery for `create_output` (`undo_in_progress`):
    //    - output absent -> undone
    //    - output present matching provenance + BLAKE3 -> undo_failed (safe retry)
    //    - output present with modified content -> needs_manual_review
    let src_pdf = sb.workspace.join("master_bundle.pdf");
    write_bytes(&src_pdf, b"master-bundle");
    let op_co_gone = OperationId::new();
    let op_co_ok = OperationId::new();
    let op_co_mod = OperationId::new();
    let co_gone = sb.workspace.join("co_gone.pdf");
    let co_ok = sb.workspace.join("co_ok.pdf");
    let co_mod = sb.workspace.join("co_mod.pdf");
    write_bytes(&co_ok, b"co-ok-bytes");
    write_bytes(&co_mod, b"co-mod-tampered-bytes");
    let co_ok_id = file_identity_str(&co_ok);
    let co_ok_hash = blake3_hex(b"co-ok-bytes");
    let co_mod_id = file_identity_str(&co_mod);
    let co_mod_orig_hash = blake3_hex(b"co-mod-original-bytes");
    let co_gone_id = synthetic_identity_str(301);

    core.journal()
        .with_connection(|conn| {
            // Stuck 'planning' batch with 2 planned ops.
            conn.execute(
                "INSERT INTO batches (batch_id, trigger_source, watched_root, status, total_ops, created_at)
                 VALUES (?1, 'manual_organize', ?2, 'planning', 2, ?3)",
                params![
                    b_plan.to_string(),
                    sb.workspace.to_string_lossy().into_owned(),
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'mkdir_created', 'planned', '', ?3, '{}', '{}', ?4)",
                params![
                    op_plan_dir.to_string(),
                    b_plan.to_string(),
                    sb.workspace.join("AbandonedDir").to_string_lossy().into_owned(),
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'planned', ?3, ?4, '{}', '{}', ?5)",
                params![
                    op_plan_move.to_string(),
                    b_plan.to_string(),
                    sb.workspace.join("never_started.pdf").to_string_lossy().into_owned(),
                    sb.workspace
                        .join("AbandonedDir")
                        .join("never_started.pdf")
                        .to_string_lossy()
                        .into_owned(),
                    now
                ],
            )?;

            // Reverse recovery batch for mkdir_created + create_output.
            seed_batch(conn, b_rev, &sb.workspace);
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    mkdir_owned_verified, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'mkdir_created', 'undo_in_progress', '', ?3, 1, '{}', '{}', ?4)",
                params![
                    op_rm_absent.to_string(),
                    b_rev.to_string(),
                    dir_absent.to_string_lossy().into_owned(),
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                params![
                    op_rm_absent.to_string(),
                    dir_absent.to_string_lossy().into_owned(),
                    b_rev.to_string(),
                    synthetic_identity_str(201),
                    now
                ],
            )?;

            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    mkdir_owned_verified, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'mkdir_created', 'undo_in_progress', '', ?3, 1, '{}', '{}', ?4)",
                params![
                    op_rm_still.to_string(),
                    b_rev.to_string(),
                    dir_still.to_string_lossy().into_owned(),
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                params![
                    op_rm_still.to_string(),
                    dir_still.to_string_lossy().into_owned(),
                    b_rev.to_string(),
                    dir_still_id,
                    now
                ],
            )?;

            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    mkdir_owned_verified, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'mkdir_created', 'undo_in_progress', '', ?3, 1, '{}', '{}', ?4)",
                params![
                    op_rm_bad.to_string(),
                    b_rev.to_string(),
                    dir_replaced.to_string_lossy().into_owned(),
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 'active', ?5)",
                params![
                    op_rm_bad.to_string(),
                    dir_replaced.to_string_lossy().into_owned(),
                    b_rev.to_string(),
                    synthetic_identity_str(203),
                    now
                ],
            )?;

            // create_output reverse ops
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, source_blake3, undo_expected_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'create_output', 'undo_in_progress', ?3, ?4, ?5, 1, ?6, ?6, ?5, '{}', '{}', ?7)",
                params![
                    op_co_gone.to_string(),
                    b_rev.to_string(),
                    src_pdf.to_string_lossy().into_owned(),
                    co_gone.to_string_lossy().into_owned(),
                    co_gone_id,
                    co_ok_hash,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, source_blake3, undo_expected_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 5, 'create_output', 'undo_in_progress', ?3, ?4, ?5, 1, ?6, ?6, ?5, '{}', '{}', ?7)",
                params![
                    op_co_ok.to_string(),
                    b_rev.to_string(),
                    src_pdf.to_string_lossy().into_owned(),
                    co_ok.to_string_lossy().into_owned(),
                    co_ok_id,
                    co_ok_hash,
                    now
                ],
            )?;
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_identity, staging_committed, source_blake3, undo_expected_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 6, 'create_output', 'undo_in_progress', ?3, ?4, ?5, 1, ?6, ?6, ?5, '{}', '{}', ?7)",
                params![
                    op_co_mod.to_string(),
                    b_rev.to_string(),
                    src_pdf.to_string_lossy().into_owned(),
                    co_mod.to_string_lossy().into_owned(),
                    co_mod_id,
                    co_mod_orig_hash,
                    now
                ],
            )?;
            Ok(())
        })
        .unwrap();

    drop(core);
    let reopened =
        FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let report = reopened.startup_recovery();
    assert_eq!(report.inspected_ops, 8);
    assert_eq!(report.failed_ops, 2); // 2 abandoned planned ops
    assert_eq!(report.undone_ops, 2); // dir_absent + co_gone
    assert_eq!(report.committed_ops, 1); // dir_still
    assert_eq!(report.undo_failed_ops, 1); // co_ok
    assert_eq!(report.manual_review_ops, 2); // dir_replaced + co_mod

    reopened
        .journal()
        .with_connection(|conn| {
            let plan_batch_status: String = conn.query_row(
                "SELECT status FROM batches WHERE batch_id = ?1",
                params![b_plan.to_string()],
                |r| r.get(0),
            )?;
            assert_eq!(
                plan_batch_status, "partially_failed",
                "abandoned 'planning' batch must no longer remain stuck in 'planning'"
            );
            let rm_dir_status: String = conn.query_row(
                "SELECT status FROM created_dirs WHERE op_id = ?1",
                params![op_rm_absent.to_string()],
                |r| r.get(0),
            )?;
            assert_eq!(rm_dir_status, "removed");
            Ok(())
        })
        .unwrap();

    assert!(
        dir_still.is_dir(),
        "existing dir must NOT be removed in recovery"
    );
    assert!(
        dir_replaced.is_file(),
        "replacing file must remain untouched"
    );
    assert!(co_ok.is_file());
    assert!(co_mod.is_file());
}
