mod common;

use chrono::Utc;
use filesmate_core::FilesMateCore;
use filesmate_core::domain::{AppError, BatchId, OperationId};
use filesmate_core::journal::MIN_SQLITE_VERSION_NUMBER;
use rusqlite::params;

use common::TestSandbox;

#[test]
fn deleting_history_preserves_files_and_unresolved_work() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let journal = core.journal();
    let file = sb.workspace.join("kept.txt");
    std::fs::write(&file, b"kept").unwrap();
    let one = BatchId::new();
    let active = BatchId::new();
    let pending = BatchId::new();
    journal.with_connection(|conn| {
        let now=Utc::now().to_rfc3339();
        for (id,status) in [(one,"completed"),(BatchId::new(),"undone"),(active,"executing"),(BatchId::new(),"needs_manual_review"),(pending,"completed")] {
            conn.execute("INSERT INTO batches(batch_id,trigger_source,watched_root,status,created_at) VALUES (?1,'manual_organize',?2,?3,?4)",params![id.to_string(),sb.workspace.to_string_lossy(),status,now])?;
        }
        conn.execute("INSERT INTO journal_ops(op_id,batch_id,seq_no,op_kind,status,source_path,dest_path,proposal_json,reason_json,created_at) VALUES (?1,?2,1,'move_rename','planned','a','b','{}','{}',?3)",params![OperationId::new().to_string(),pending.to_string(),now])?;
        Ok(())
    }).unwrap();
    assert_eq!(journal.delete_history(Some(one)).unwrap(), 1);
    assert_eq!(journal.list_history_batches(12, 0, None).unwrap().1, 4);
    assert!(journal.delete_history(Some(active)).is_err());
    assert_eq!(journal.delete_history(None).unwrap(), 1);
    assert_eq!(journal.list_history_batches(12, 0, None).unwrap().1, 3);
    assert_eq!(std::fs::read(file).unwrap(), b"kept");
}

#[test]
fn sqlite_version_and_mandatory_pragmas_enforced() {
    assert!(
        FilesMateCore::sqlite_version_number() >= MIN_SQLITE_VERSION_NUMBER,
        "bundled SQLite {} ({}) must be >= 3.51.3 ({})",
        FilesMateCore::sqlite_version_string(),
        FilesMateCore::sqlite_version_number(),
        MIN_SQLITE_VERSION_NUMBER
    );

    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("open core");

    assert!(
        core.journal().is_wal_ready().expect("is_wal_ready"),
        "production is_wal_ready() probe must confirm WAL + FULL + FK"
    );

    core.journal()
        .with_connection(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode;", [], |r| r.get(0))?;
            let sync: i64 = conn.query_row("PRAGMA synchronous;", [], |r| r.get(0))?;
            let fk: i64 = conn.query_row("PRAGMA foreign_keys;", [], |r| r.get(0))?;
            assert_eq!(mode.to_lowercase(), "wal");
            assert_eq!(sync, 2, "synchronous must be FULL (2)");
            assert_eq!(fk, 1, "foreign_keys must be ON (1)");
            Ok(())
        })
        .expect("verify pragmas");
}

#[test]
fn journal_ops_and_trash_audit_check_constraints_enforced() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("open core");

    let batch_id = BatchId::new().to_string();
    let now = Utc::now().to_rfc3339();
    let valid_hex = "a".repeat(64);
    let valid_hex_2 = "0123456789abcdef".repeat(4);

    core.journal()
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO batches (batch_id, trigger_source, watched_root, status, created_at)
                 VALUES (?1, 'manual_organize', ?2, 'executing', ?3)",
                params![batch_id, sb.workspace.to_string_lossy().into_owned(), now],
            )?;

            // 1. Reject non-hex 64-char digest ('!' * 64) on journal_ops.source_blake3.
            let bang_64 = "!".repeat(64);
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 1, 'move_rename', 'in_progress', 'a', 'b', ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, bang_64, now],
            );
            assert!(res.is_err(), "CHECK must reject '!' * 64 digest");

            // 2. Reject uppercase 64-char hex digest.
            let upper_64 = "A".repeat(64);
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'move_rename', 'in_progress', 'a', 'b', ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, upper_64, now],
            );
            assert!(res.is_err(), "CHECK must reject uppercase hex digest");

            // 2b (I1 / B17): Reject embedded NUL byte + trailing payload hidden from C-string GLOB/length!
            let nul_smuggled = format!("{}\0evil-trailing", "a".repeat(64));
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 20, 'move_rename', 'in_progress', 'a', 'b', ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, nul_smuggled, now],
            );
            assert!(
                res.is_err(),
                "octet_length CHECK must reject NUL-smuggled source_blake3"
            );

            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    restored_path, source_blake3, undo_expected_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 21, 'move_rename', 'undo_in_progress', 'a', 'b', 'a', ?3, ?4, '00000001:00000000:00000003', '00000001:00000000:00000004', '{}', '{}', ?5)",
                params![
                    OperationId::new().to_string(),
                    batch_id,
                    valid_hex,
                    nul_smuggled,
                    now
                ],
            );
            assert!(
                res.is_err(),
                "octet_length CHECK must reject NUL-smuggled undo_expected_blake3"
            );

            let res = conn.execute(
                "INSERT INTO trash_audit_log (trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at)
                 VALUES (?1, 'a', ?2, 10, 'test', ?3)",
                params![OperationId::new().to_string(), nul_smuggled, now],
            );
            assert!(
                res.is_err(),
                "octet_length CHECK must reject NUL-smuggled trash_audit_log.blake3_hex"
            );

            // 2c (I1): Reject BLOB type for digest even if 64 ASCII hex bytes.
            let blob_hex = valid_hex.as_bytes().to_vec();
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 22, 'move_rename', 'in_progress', 'a', 'b', ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, blob_hex, now],
            );
            assert!(res.is_err(), "typeof CHECK must reject BLOB digest");

            // 3. Reject NULL source_identity on in_progress move_rename.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'move_rename', 'in_progress', 'a', 'b', ?3, NULL, '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject NULL source_identity on in_progress"
            );

            // 4. Reject NULL dest_identity on committed move_rename.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, dest_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'move_rename', 'committed', 'a', 'b', ?3, '00000001:00000000:00000003', NULL, '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject NULL dest_identity on committed"
            );

            // 4b (I1): Reject create_output targeting its own source_path.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 23, 'create_output', 'planned', 'same.pdf', 'same.pdf', '{}', '{}', ?3)",
                params![OperationId::new().to_string(), batch_id, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject create_output where source_path == dest_path"
            );

            // 4c (I1): Reject committed create_output without staging_committed=1, dest_identity,
            // OR with mismatched staging_identity != dest_identity.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 24, 'create_output', 'committed', 'a.pdf', 'b.pdf', 0, NULL, ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject committed create_output with staging_committed = 0"
            );

            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 25, 'create_output', 'committed', 'a.pdf', 'b.pdf', 1, '00000001:00000000:00000003', ?3, NULL, '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject committed create_output with NULL dest_identity"
            );

            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 27, 'create_output', 'committed', 'a.pdf', 'b.pdf', 1, '00000001:00000000:00000003', ?3, '00000001:00000000:00000009', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "I1 CHECK must reject committed create_output with staging_identity != dest_identity"
            );

            // 4e (I1): Reject BLOB identities, NUL-smuggled identities, and ALL structurally
            // malformed identities (`:::`, `1::`, `:1`, `1:`, `1:2:3`, leading zero, u64 overflow)!
            let blob_id = b"00000001:00000000:00000003".to_vec();
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 28, 'move_rename', 'in_progress', 'a', 'b', ?3, ?4, '{}', '{}', ?5)",
                params![OperationId::new().to_string(), batch_id, valid_hex, blob_id, now],
            );
            assert!(res.is_err(), "I1 CHECK must reject BLOB source_identity");

            let nul_id = "00000001:00000000:00000003\0trailing";
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 29, 'move_rename', 'in_progress', 'a', 'b', ?3, ?4, '{}', '{}', ?5)",
                params![OperationId::new().to_string(), batch_id, valid_hex, nul_id, now],
            );
            assert!(
                res.is_err(),
                "I1 CHECK must reject NUL-smuggled source_identity"
            );

            for (offset, bad_id) in [
                "vol:0:1",
                ":::",
                "1::",
                ":1",
                "1:",
                "1:2:3",
                "01:2",
                "18446744073709551616:1",
                "1:18446744073709551616",
                "999999999999999999999:1",
                "deadbeef:1",
            ]
            .iter()
            .enumerate()
            {
                let res = conn.execute(
                    "INSERT INTO journal_ops (
                        op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                        source_blake3, source_identity, proposal_json, reason_json, created_at
                    ) VALUES (?1, ?2, ?3, 'move_rename', 'in_progress', 'a', 'b', ?4, ?5, '{}', '{}', ?6)",
                    params![
                        OperationId::new().to_string(),
                        batch_id,
                        30 + offset as i64,
                        valid_hex,
                        bad_id,
                        now
                    ],
                );
                assert!(
                    res.is_err(),
                    "I1 CHECK must reject malformed identity '{bad_id}'"
                );
            }

            let bad_out = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 45, 'create_output', 'committed', 'a.pdf', 'b.pdf', 1, ':::', ?3, ':::', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                bad_out.is_err(),
                "I1 CHECK must reject committed create_output with malformed ':::' identity"
            );

            // 4d (I1): Reject staging_committed = 1 or undo_staging_committed = 1 with NULL staging_identity.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, source_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 26, 'move_rename', 'in_progress', 'a', 'b', 1, NULL, ?3, '00000001:00000000:00000003', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject staging_committed = 1 with NULL staging_identity"
            );

            // 5. Reject undo_in_progress missing restored_path.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    restored_path, source_blake3, undo_expected_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 5, 'move_rename', 'undo_in_progress', 'a', 'b', NULL, ?3, ?3, '00000001:00000000:00000003', '00000001:00000000:00000004', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject undo_in_progress with NULL restored_path"
            );

            // 6. Reject undo_in_progress missing undo_expected_blake3.
            let res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    restored_path, source_blake3, undo_expected_blake3, source_identity, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 6, 'move_rename', 'undo_in_progress', 'a', 'b', 'a', ?3, NULL, '00000001:00000000:00000003', '00000001:00000000:00000004', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            );
            assert!(
                res.is_err(),
                "CHECK must reject undo_in_progress with NULL undo_expected_blake3"
            );

            // 6b: Accept valid canonical POSIX u64::MAX identity (`dev:ino`) as well as Windows 26-char hex!
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, dest_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 46, 'move_rename', 'committed', 'p1', 'p2', ?3, '0:0', '18446744073709551615:18446744073709551615', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, valid_hex, now],
            )?;

            // 7. Reject malformed digest in trash_audit_log.
            let res = conn.execute(
                "INSERT INTO trash_audit_log (trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at)
                 VALUES (?1, 'a', ?2, 10, 'test', ?3)",
                params![OperationId::new().to_string(), bang_64, now],
            );
            assert!(
                res.is_err(),
                "trash_audit_log CHECK must reject non-hex digest"
            );

            // 8. Accept full valid lifecycle: planned -> in_progress -> committed -> undo_in_progress -> undone.
            let op_id = OperationId::new().to_string();
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 10, 'move_rename', 'planned', 'src.pdf', 'dst.pdf', '{}', '{}', ?3)",
                params![op_id, batch_id, now],
            )?;

            conn.execute(
                "UPDATE journal_ops
                 SET status = 'in_progress', source_blake3 = ?1, source_identity = '00000001:00000000:00000001'
                 WHERE op_id = ?2",
                params![valid_hex, op_id],
            )?;

            conn.execute(
                "UPDATE journal_ops
                 SET status = 'committed', dest_identity = '00000001:00000000:00000001', committed_at = ?1
                 WHERE op_id = ?2",
                params![now, op_id],
            )?;

            conn.execute(
                "UPDATE journal_ops
                 SET status = 'undo_in_progress', restored_path = 'src.pdf', undo_expected_blake3 = ?1
                 WHERE op_id = ?2",
                params![valid_hex_2, op_id],
            )?;

            conn.execute(
                "UPDATE journal_ops
                 SET status = 'undone', restored_identity = '00000001:00000000:00000001', undone_at = ?1
                 WHERE op_id = ?2",
                params![now, op_id],
            )?;

            Ok(())
        })
        .expect("check constraint assertions passed");
}

#[test]
fn inter_instance_exclusive_journal_lock_blocks_concurrent_open_until_released() {
    let sb = TestSandbox::new();
    let core1 = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("first instance acquires exclusive journal.lock");

    // Second instance targeting the same journal.db MUST fail closed with AppError::FileLocked!
    let err = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect_err("second concurrent instance MUST be blocked by exclusive journal.lock");
    assert!(
        matches!(err, AppError::FileLocked(_)),
        "expected AppError::FileLocked on concurrent open, got: {err:?}"
    );

    // Dropping the first instance releases the OS lock cleanly so reopening succeeds.
    drop(core1);
    let core2 = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("reopening after first instance drops must succeed");
    assert!(core2.journal().is_wal_ready().unwrap());
}

#[test]
fn existing_user_version_1_journal_migrates_in_place_to_v2_constraints_and_active_dir_index() {
    let sb = TestSandbox::new();
    let db_path = sb.app_paths.journal_db_path();
    let batch_id = BatchId::new().to_string();
    let op_id = OperationId::new().to_string();
    let now = Utc::now().to_rfc3339();
    let dir_path = sb
        .workspace
        .join("LegacyFinance")
        .to_string_lossy()
        .into_owned();

    // Seed a legacy v1 database (old `dir_path PRIMARY KEY` created_dirs & weaker checks).
    {
        let conn = rusqlite::Connection::open(&db_path).expect("create legacy v1 db");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE batches (
                 batch_id TEXT PRIMARY KEY, trigger_source TEXT NOT NULL, watched_root TEXT NOT NULL,
                 status TEXT NOT NULL, total_ops INTEGER NOT NULL DEFAULT 0,
                 committed_ops INTEGER NOT NULL DEFAULT 0, failed_ops INTEGER NOT NULL DEFAULT 0,
                 review_ops INTEGER NOT NULL DEFAULT 0, summary_json TEXT NOT NULL DEFAULT '{}',
                 created_at TEXT NOT NULL, completed_at TEXT, undone_at TEXT
             );
             CREATE TABLE entries (
                 entry_id TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 original_path TEXT NOT NULL, proposed_dest_path TEXT, category TEXT NOT NULL,
                 confidence REAL NOT NULL, routing_decision TEXT NOT NULL, safety_block_json TEXT,
                 proposal_json TEXT NOT NULL, reason_json TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE journal_ops (
                 op_id TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 entry_id TEXT REFERENCES entries(entry_id) ON DELETE SET NULL, seq_no INTEGER NOT NULL,
                 op_kind TEXT NOT NULL, status TEXT NOT NULL, source_path TEXT NOT NULL, dest_path TEXT NOT NULL,
                 restored_path TEXT, staging_path TEXT, retire_path TEXT, staging_identity TEXT,
                 staging_committed INTEGER NOT NULL DEFAULT 0, undo_staging_committed INTEGER NOT NULL DEFAULT 0,
                 mkdir_owned_verified INTEGER NOT NULL DEFAULT 0, source_blake3 TEXT, undo_expected_blake3 TEXT,
                 source_identity TEXT, dest_identity TEXT, restored_identity TEXT, file_size INTEGER,
                 file_mtime INTEGER, is_cross_device INTEGER NOT NULL DEFAULT 0,
                 proposal_json TEXT NOT NULL, reason_json TEXT NOT NULL, conflict_reason TEXT,
                 error_code TEXT, error_message TEXT, created_at TEXT NOT NULL,
                 started_at TEXT, committed_at TEXT, undone_at TEXT, UNIQUE(batch_id, seq_no)
             );
             CREATE TABLE created_dirs (
                 dir_path TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 op_id TEXT NOT NULL REFERENCES journal_ops(op_id) ON DELETE CASCADE,
                 dir_identity TEXT NOT NULL, created_by_filesmate INTEGER NOT NULL DEFAULT 1,
                 status TEXT NOT NULL, created_at TEXT NOT NULL, removed_at TEXT
             );
             CREATE TABLE trash_audit_log (
                 trash_id TEXT PRIMARY KEY, original_path TEXT NOT NULL, blake3_hex TEXT NOT NULL,
                 file_size INTEGER NOT NULL, cleanup_reason TEXT NOT NULL, trashed_at TEXT NOT NULL
             );
             PRAGMA user_version = 1;",
        )
        .expect("init v1 schema");

        conn.execute(
            "INSERT INTO batches (batch_id, trigger_source, watched_root, status, total_ops, created_at)
             VALUES (?1, 'manual_organize', ?2, 'undone', 1, ?3)",
            params![batch_id, sb.workspace.to_string_lossy().into_owned(), now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO journal_ops (
                op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                mkdir_owned_verified, dest_identity, proposal_json, reason_json, created_at, undone_at
            ) VALUES (?1, ?2, 1, 'mkdir_created', 'undone', '', ?3, 1, '00000001:00000000:00000010', '{}', '{}', ?4, ?4)",
            params![op_id, batch_id, dir_path, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO created_dirs (dir_path, batch_id, op_id, dir_identity, created_by_filesmate, status, created_at, removed_at)
             VALUES (?1, ?2, ?3, '00000001:00000000:00000010', 1, 'removed', ?4, ?4)",
            params![dir_path, batch_id, op_id, now],
        )
        .unwrap();
    }

    // Opening FilesMateCore MUST migrate user_version 1 -> 2 transparently!
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("v1 -> v2 migration must succeed");

    core.journal()
        .with_connection(|conn| {
            let ver: i64 = conn.query_row("PRAGMA user_version;", [], |r| r.get(0))?;
            assert_eq!(ver, 2, "migrated DB must report user_version = 2");

            // B12: A new active row for the exact same `LegacyFinance` dir_path MUST succeed now!
            let op2 = OperationId::new().to_string();
            conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    mkdir_owned_verified, dest_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 2, 'mkdir_created', 'committed', '', ?3, 1, '00000001:00000000:00000020', '{}', '{}', ?4)",
                params![op2, batch_id, dir_path, now],
            )?;
            conn.execute(
                "INSERT INTO created_dirs (op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at)
                 VALUES (?1, ?2, ?3, '00000001:00000000:00000020', 1, 'active', ?4)",
                params![op2, dir_path, batch_id, now],
            )?;

            // I1: Upgraded CHECK constraints MUST reject BLOB & structurally malformed identities!
            let blob_res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    source_blake3, source_identity, proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 3, 'move_rename', 'in_progress', 'a', 'b', ?3, ?4, '{}', '{}', ?5)",
                params![
                    OperationId::new().to_string(),
                    batch_id,
                    "a".repeat(64),
                    b"00000001:00000000:00000003".to_vec(),
                    now
                ],
            );
            assert!(blob_res.is_err(), "migrated v2 DB MUST reject BLOB identity");

            let bad_struct_res = conn.execute(
                "INSERT INTO journal_ops (
                    op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                    staging_committed, staging_identity, source_blake3, dest_identity,
                    proposal_json, reason_json, created_at
                ) VALUES (?1, ?2, 4, 'create_output', 'committed', 'a.pdf', 'b.pdf', 1, ':::', ?3, ':::', '{}', '{}', ?4)",
                params![OperationId::new().to_string(), batch_id, "a".repeat(64), now],
            );
            assert!(
                bad_struct_res.is_err(),
                "migrated v2 DB MUST reject malformed ':::' identity"
            );
            Ok(())
        })
        .expect("v2 migration verification passed");
}

#[test]
fn legacy_v1_migration_with_foreign_key_violations_rolls_back_and_stays_v1() {
    let sb = TestSandbox::new();
    let db_path = sb.app_paths.journal_db_path();
    let now = Utc::now().to_rfc3339();

    // Seed a corrupted legacy v1 DB with orphaned journal_ops & created_dirs rows referencing
    // a non-existent batch_id (FK violations!).
    {
        let conn = rusqlite::Connection::open(&db_path).expect("create corrupted legacy v1 db");
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = OFF;
             CREATE TABLE batches (
                 batch_id TEXT PRIMARY KEY, trigger_source TEXT NOT NULL, watched_root TEXT NOT NULL,
                 status TEXT NOT NULL, total_ops INTEGER NOT NULL DEFAULT 0,
                 committed_ops INTEGER NOT NULL DEFAULT 0, failed_ops INTEGER NOT NULL DEFAULT 0,
                 review_ops INTEGER NOT NULL DEFAULT 0, summary_json TEXT NOT NULL DEFAULT '{}',
                 created_at TEXT NOT NULL, completed_at TEXT, undone_at TEXT
             );
             CREATE TABLE entries (
                 entry_id TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 original_path TEXT NOT NULL, proposed_dest_path TEXT, category TEXT NOT NULL,
                 confidence REAL NOT NULL, routing_decision TEXT NOT NULL, safety_block_json TEXT,
                 proposal_json TEXT NOT NULL, reason_json TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE journal_ops (
                 op_id TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 entry_id TEXT REFERENCES entries(entry_id) ON DELETE SET NULL, seq_no INTEGER NOT NULL,
                 op_kind TEXT NOT NULL, status TEXT NOT NULL, source_path TEXT NOT NULL, dest_path TEXT NOT NULL,
                 restored_path TEXT, staging_path TEXT, retire_path TEXT, staging_identity TEXT,
                 staging_committed INTEGER NOT NULL DEFAULT 0, undo_staging_committed INTEGER NOT NULL DEFAULT 0,
                 mkdir_owned_verified INTEGER NOT NULL DEFAULT 0, source_blake3 TEXT, undo_expected_blake3 TEXT,
                 source_identity TEXT, dest_identity TEXT, restored_identity TEXT, file_size INTEGER,
                 file_mtime INTEGER, is_cross_device INTEGER NOT NULL DEFAULT 0,
                 proposal_json TEXT NOT NULL, reason_json TEXT NOT NULL, conflict_reason TEXT,
                 error_code TEXT, error_message TEXT, created_at TEXT NOT NULL,
                 started_at TEXT, committed_at TEXT, undone_at TEXT, UNIQUE(batch_id, seq_no)
             );
             CREATE TABLE created_dirs (
                 dir_path TEXT PRIMARY KEY, batch_id TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
                 op_id TEXT NOT NULL REFERENCES journal_ops(op_id) ON DELETE CASCADE,
                 dir_identity TEXT NOT NULL, created_by_filesmate INTEGER NOT NULL DEFAULT 1,
                 status TEXT NOT NULL, created_at TEXT NOT NULL, removed_at TEXT
             );
             CREATE TABLE trash_audit_log (
                 trash_id TEXT PRIMARY KEY, original_path TEXT NOT NULL, blake3_hex TEXT NOT NULL,
                 file_size INTEGER NOT NULL, cleanup_reason TEXT NOT NULL, trashed_at TEXT NOT NULL
             );
             PRAGMA user_version = 1;",
        )
        .unwrap();

        let orphan_batch = BatchId::new().to_string();
        let orphan_op = OperationId::new().to_string();
        conn.execute(
            "INSERT INTO journal_ops (
                op_id, batch_id, seq_no, op_kind, status, source_path, dest_path,
                mkdir_owned_verified, dest_identity, proposal_json, reason_json, created_at
            ) VALUES (?1, ?2, 1, 'mkdir_created', 'committed', '', '/tmp/orphan', 1, '00000001:00000000:00000010', '{}', '{}', ?3)",
            params![orphan_op, orphan_batch, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO created_dirs (dir_path, batch_id, op_id, dir_identity, created_by_filesmate, status, created_at)
             VALUES ('/tmp/orphan', ?1, ?2, '00000001:00000000:00000010', 1, 'active', ?3)",
            params![orphan_batch, orphan_op, now],
        )
        .unwrap();
    }

    // 1. First open MUST fail and roll back BEFORE committing user_version = 2!
    let err1 = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect_err("v1 migration with FK violations MUST fail and roll back");
    assert!(matches!(err1, AppError::Internal(_)));

    // 2. Verify PRAGMA user_version is STILL 1 on disk!
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let ver: i64 = conn
            .query_row("PRAGMA user_version;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            ver, 1,
            "rolled-back migration MUST NOT advance user_version to 2"
        );
    }

    // 3. Subsequent open MUST STILL fail (cannot bypass FK check by advancing user_version!).
    let err2 = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect_err("subsequent open of rolled-back v1 DB MUST STILL fail");
    assert!(matches!(err2, AppError::Internal(_)));
}
