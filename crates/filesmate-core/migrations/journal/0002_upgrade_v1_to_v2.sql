-- Migration 0002: Upgrade existing user_version=1 journal.db instances to enforce:
-- 1. Strict octet_length + typeof + format CHECK constraints on digests and OS file identities (I1)
-- 2. Strict create_output staging_identity == dest_identity provenance CHECK (I1)
-- 3. op_id PRIMARY KEY + partial unique index on created_dirs(dir_path) WHERE status = 'active' (B12)
-- Executed with PRAGMA foreign_keys = OFF around the table-rebuild transaction, followed by
-- PRAGMA foreign_keys = ON and PRAGMA foreign_key_check.

CREATE TABLE journal_ops_v2 (
    op_id                   TEXT PRIMARY KEY,
    batch_id                TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    entry_id                TEXT REFERENCES entries(entry_id) ON DELETE SET NULL,
    seq_no                  INTEGER NOT NULL,
    op_kind                 TEXT NOT NULL CHECK (op_kind IN (
                                'move_rename', 'create_output', 'mkdir_created'
                            )),
    status                  TEXT NOT NULL CHECK (status IN (
                                'planned', 'in_progress', 'committed', 'undo_in_progress',
                                'undone', 'failed', 'needs_manual_review', 'undo_failed'
                            )),
    source_path             TEXT NOT NULL,
    dest_path               TEXT NOT NULL,
    restored_path           TEXT,
    staging_path            TEXT,
    retire_path             TEXT,
    staging_identity        TEXT,
    staging_committed       INTEGER NOT NULL DEFAULT 0 CHECK (staging_committed IN (0, 1)),
    undo_staging_committed  INTEGER NOT NULL DEFAULT 0 CHECK (undo_staging_committed IN (0, 1)),
    mkdir_owned_verified    INTEGER NOT NULL DEFAULT 0 CHECK (mkdir_owned_verified IN (0, 1)),
    source_blake3           TEXT,
    undo_expected_blake3    TEXT,
    source_identity         TEXT,
    dest_identity           TEXT,
    restored_identity       TEXT,
    file_size               INTEGER,
    file_mtime              INTEGER,
    is_cross_device         INTEGER NOT NULL DEFAULT 0 CHECK (is_cross_device IN (0, 1)),
    proposal_json           TEXT NOT NULL,
    reason_json             TEXT NOT NULL,
    conflict_reason         TEXT,
    error_code              TEXT,
    error_message           TEXT,
    created_at              TEXT NOT NULL,
    started_at              TEXT,
    committed_at            TEXT,
    undone_at               TEXT,
    UNIQUE(batch_id, seq_no),
    CHECK (
        source_blake3 IS NULL
        OR (
            typeof(source_blake3) = 'text'
            AND octet_length(source_blake3) = 64
            AND length(source_blake3) = 64
            AND source_blake3 NOT GLOB '*[^0-9a-f]*'
        )
    ),
    CHECK (
        undo_expected_blake3 IS NULL
        OR (
            typeof(undo_expected_blake3) = 'text'
            AND octet_length(undo_expected_blake3) = 64
            AND length(undo_expected_blake3) = 64
            AND undo_expected_blake3 NOT GLOB '*[^0-9a-f]*'
        )
    ),
    CHECK (
        source_identity IS NULL
        OR (
            typeof(source_identity) = 'text'
            AND octet_length(source_identity) = length(source_identity)
            AND (
                (
                    length(source_identity) = 26
                    AND source_identity GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
                )
                OR (
                    instr(source_identity, ':') > 1
                    AND instr(substr(source_identity, instr(source_identity, ':') + 1), ':') = 0
                    AND length(substr(source_identity, 1, instr(source_identity, ':') - 1)) BETWEEN 1 AND 20
                    AND length(substr(source_identity, instr(source_identity, ':') + 1)) BETWEEN 1 AND 20
                    AND substr(source_identity, 1, instr(source_identity, ':') - 1) NOT GLOB '*[^0-9]*'
                    AND substr(source_identity, instr(source_identity, ':') + 1) NOT GLOB '*[^0-9]*'
                    AND (length(substr(source_identity, 1, instr(source_identity, ':') - 1)) = 1 OR substr(source_identity, 1, 1) != '0')
                    AND (length(substr(source_identity, instr(source_identity, ':') + 1)) = 1 OR substr(source_identity, instr(source_identity, ':') + 1, 1) != '0')
                    AND (length(substr(source_identity, 1, instr(source_identity, ':') - 1)) < 20 OR substr(source_identity, 1, instr(source_identity, ':') - 1) <= '18446744073709551615')
                    AND (length(substr(source_identity, instr(source_identity, ':') + 1)) < 20 OR substr(source_identity, instr(source_identity, ':') + 1) <= '18446744073709551615')
                )
            )
        )
    ),
    CHECK (
        dest_identity IS NULL
        OR (
            typeof(dest_identity) = 'text'
            AND octet_length(dest_identity) = length(dest_identity)
            AND (
                (
                    length(dest_identity) = 26
                    AND dest_identity GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
                )
                OR (
                    instr(dest_identity, ':') > 1
                    AND instr(substr(dest_identity, instr(dest_identity, ':') + 1), ':') = 0
                    AND length(substr(dest_identity, 1, instr(dest_identity, ':') - 1)) BETWEEN 1 AND 20
                    AND length(substr(dest_identity, instr(dest_identity, ':') + 1)) BETWEEN 1 AND 20
                    AND substr(dest_identity, 1, instr(dest_identity, ':') - 1) NOT GLOB '*[^0-9]*'
                    AND substr(dest_identity, instr(dest_identity, ':') + 1) NOT GLOB '*[^0-9]*'
                    AND (length(substr(dest_identity, 1, instr(dest_identity, ':') - 1)) = 1 OR substr(dest_identity, 1, 1) != '0')
                    AND (length(substr(dest_identity, instr(dest_identity, ':') + 1)) = 1 OR substr(dest_identity, instr(dest_identity, ':') + 1, 1) != '0')
                    AND (length(substr(dest_identity, 1, instr(dest_identity, ':') - 1)) < 20 OR substr(dest_identity, 1, instr(dest_identity, ':') - 1) <= '18446744073709551615')
                    AND (length(substr(dest_identity, instr(dest_identity, ':') + 1)) < 20 OR substr(dest_identity, instr(dest_identity, ':') + 1) <= '18446744073709551615')
                )
            )
        )
    ),
    CHECK (
        restored_identity IS NULL
        OR (
            typeof(restored_identity) = 'text'
            AND octet_length(restored_identity) = length(restored_identity)
            AND (
                (
                    length(restored_identity) = 26
                    AND restored_identity GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
                )
                OR (
                    instr(restored_identity, ':') > 1
                    AND instr(substr(restored_identity, instr(restored_identity, ':') + 1), ':') = 0
                    AND length(substr(restored_identity, 1, instr(restored_identity, ':') - 1)) BETWEEN 1 AND 20
                    AND length(substr(restored_identity, instr(restored_identity, ':') + 1)) BETWEEN 1 AND 20
                    AND substr(restored_identity, 1, instr(restored_identity, ':') - 1) NOT GLOB '*[^0-9]*'
                    AND substr(restored_identity, instr(restored_identity, ':') + 1) NOT GLOB '*[^0-9]*'
                    AND (length(substr(restored_identity, 1, instr(restored_identity, ':') - 1)) = 1 OR substr(restored_identity, 1, 1) != '0')
                    AND (length(substr(restored_identity, instr(restored_identity, ':') + 1)) = 1 OR substr(restored_identity, instr(restored_identity, ':') + 1, 1) != '0')
                    AND (length(substr(restored_identity, 1, instr(restored_identity, ':') - 1)) < 20 OR substr(restored_identity, 1, instr(restored_identity, ':') - 1) <= '18446744073709551615')
                    AND (length(substr(restored_identity, instr(restored_identity, ':') + 1)) < 20 OR substr(restored_identity, instr(restored_identity, ':') + 1) <= '18446744073709551615')
                )
            )
        )
    ),
    CHECK (
        staging_identity IS NULL
        OR (
            typeof(staging_identity) = 'text'
            AND octet_length(staging_identity) = length(staging_identity)
            AND (
                (
                    length(staging_identity) = 26
                    AND staging_identity GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
                )
                OR (
                    instr(staging_identity, ':') > 1
                    AND instr(substr(staging_identity, instr(staging_identity, ':') + 1), ':') = 0
                    AND length(substr(staging_identity, 1, instr(staging_identity, ':') - 1)) BETWEEN 1 AND 20
                    AND length(substr(staging_identity, instr(staging_identity, ':') + 1)) BETWEEN 1 AND 20
                    AND substr(staging_identity, 1, instr(staging_identity, ':') - 1) NOT GLOB '*[^0-9]*'
                    AND substr(staging_identity, instr(staging_identity, ':') + 1) NOT GLOB '*[^0-9]*'
                    AND (length(substr(staging_identity, 1, instr(staging_identity, ':') - 1)) = 1 OR substr(staging_identity, 1, 1) != '0')
                    AND (length(substr(staging_identity, instr(staging_identity, ':') + 1)) = 1 OR substr(staging_identity, instr(staging_identity, ':') + 1, 1) != '0')
                    AND (length(substr(staging_identity, 1, instr(staging_identity, ':') - 1)) < 20 OR substr(staging_identity, 1, instr(staging_identity, ':') - 1) <= '18446744073709551615')
                    AND (length(substr(staging_identity, instr(staging_identity, ':') + 1)) < 20 OR substr(staging_identity, instr(staging_identity, ':') + 1) <= '18446744073709551615')
                )
            )
        )
    ),
    CHECK (
        op_kind != 'move_rename'
        OR status IN ('planned', 'failed')
        OR (source_blake3 IS NOT NULL AND source_identity IS NOT NULL)
    ),
    CHECK (
        op_kind != 'move_rename'
        OR status NOT IN ('committed', 'undo_in_progress', 'undone', 'undo_failed')
        OR dest_identity IS NOT NULL
    ),
    CHECK (op_kind != 'create_output' OR source_path != dest_path),
    CHECK (
        op_kind != 'create_output'
        OR status NOT IN ('committed', 'undo_in_progress', 'undone', 'undo_failed')
        OR (
            staging_committed = 1
            AND staging_identity IS NOT NULL
            AND dest_identity IS NOT NULL
            AND dest_identity = staging_identity
            AND source_blake3 IS NOT NULL
        )
    ),
    CHECK (
        (staging_committed = 0 AND undo_staging_committed = 0)
        OR staging_identity IS NOT NULL
    ),
    CHECK (
        status != 'undo_in_progress'
        OR op_kind != 'move_rename'
        OR (
            restored_path IS NOT NULL
            AND typeof(restored_path) = 'text'
            AND length(restored_path) > 0
            AND undo_expected_blake3 IS NOT NULL
        )
    )
);

INSERT INTO journal_ops_v2 (
    op_id, batch_id, entry_id, seq_no, op_kind, status,
    source_path, dest_path, restored_path, staging_path, retire_path,
    staging_identity, staging_committed, undo_staging_committed, mkdir_owned_verified,
    source_blake3, undo_expected_blake3, source_identity, dest_identity, restored_identity,
    file_size, file_mtime, is_cross_device, proposal_json, reason_json,
    conflict_reason, error_code, error_message, created_at, started_at, committed_at, undone_at
)
SELECT
    op_id, batch_id, entry_id, seq_no, op_kind, status,
    source_path, dest_path, restored_path, staging_path, retire_path,
    staging_identity, staging_committed, undo_staging_committed, mkdir_owned_verified,
    source_blake3, undo_expected_blake3, source_identity, dest_identity, restored_identity,
    file_size, file_mtime, is_cross_device, proposal_json, reason_json,
    conflict_reason, error_code, error_message, created_at, started_at, committed_at, undone_at
FROM journal_ops;

DROP TABLE journal_ops;
ALTER TABLE journal_ops_v2 RENAME TO journal_ops;

CREATE INDEX IF NOT EXISTS idx_journal_ops_status ON journal_ops(status);
CREATE INDEX IF NOT EXISTS idx_journal_ops_batch_seq ON journal_ops(batch_id, seq_no DESC);
CREATE INDEX IF NOT EXISTS idx_journal_ops_dest_path ON journal_ops(dest_path);
CREATE INDEX IF NOT EXISTS idx_journal_ops_blake3 ON journal_ops(source_blake3);

CREATE TABLE created_dirs_v2 (
    op_id                TEXT PRIMARY KEY REFERENCES journal_ops(op_id) ON DELETE CASCADE,
    dir_path             TEXT NOT NULL CHECK (typeof(dir_path) = 'text' AND length(dir_path) > 0),
    batch_id             TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    dir_identity         TEXT NOT NULL CHECK (
                             typeof(dir_identity) = 'text'
                             AND octet_length(dir_identity) = length(dir_identity)
                             AND (
                                 (
                                     length(dir_identity) = 26
                                     AND dir_identity GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]:[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
                                 )
                                 OR (
                                     instr(dir_identity, ':') > 1
                                     AND instr(substr(dir_identity, instr(dir_identity, ':') + 1), ':') = 0
                                     AND length(substr(dir_identity, 1, instr(dir_identity, ':') - 1)) BETWEEN 1 AND 20
                                     AND length(substr(dir_identity, instr(dir_identity, ':') + 1)) BETWEEN 1 AND 20
                                     AND substr(dir_identity, 1, instr(dir_identity, ':') - 1) NOT GLOB '*[^0-9]*'
                                     AND substr(dir_identity, instr(dir_identity, ':') + 1) NOT GLOB '*[^0-9]*'
                                     AND (length(substr(dir_identity, 1, instr(dir_identity, ':') - 1)) = 1 OR substr(dir_identity, 1, 1) != '0')
                                     AND (length(substr(dir_identity, instr(dir_identity, ':') + 1)) = 1 OR substr(dir_identity, instr(dir_identity, ':') + 1, 1) != '0')
                                     AND (length(substr(dir_identity, 1, instr(dir_identity, ':') - 1)) < 20 OR substr(dir_identity, 1, instr(dir_identity, ':') - 1) <= '18446744073709551615')
                                     AND (length(substr(dir_identity, instr(dir_identity, ':') + 1)) < 20 OR substr(dir_identity, instr(dir_identity, ':') + 1) <= '18446744073709551615')
                                 )
                             )
                         ),
    created_by_filesmate INTEGER NOT NULL DEFAULT 1 CHECK (created_by_filesmate = 1),
    status               TEXT NOT NULL CHECK (status IN ('active', 'removed')),
    created_at           TEXT NOT NULL,
    removed_at           TEXT
);

INSERT INTO created_dirs_v2 (
    op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at, removed_at
)
SELECT
    op_id, dir_path, batch_id, dir_identity, created_by_filesmate, status, created_at, removed_at
FROM created_dirs;

DROP TABLE created_dirs;
ALTER TABLE created_dirs_v2 RENAME TO created_dirs;

CREATE UNIQUE INDEX IF NOT EXISTS idx_created_dirs_active_path ON created_dirs(dir_path) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS idx_created_dirs_batch ON created_dirs(batch_id);

CREATE TABLE trash_audit_log_v2 (
    trash_id        TEXT PRIMARY KEY,
    original_path   TEXT NOT NULL,
    blake3_hex      TEXT NOT NULL CHECK (
                        typeof(blake3_hex) = 'text'
                        AND octet_length(blake3_hex) = 64
                        AND length(blake3_hex) = 64
                        AND blake3_hex NOT GLOB '*[^0-9a-f]*'
                    ),
    file_size       INTEGER NOT NULL,
    cleanup_reason  TEXT NOT NULL,
    trashed_at      TEXT NOT NULL
);

INSERT INTO trash_audit_log_v2 (
    trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at
)
SELECT
    trash_id, original_path, blake3_hex, file_size, cleanup_reason, trashed_at
FROM trash_audit_log;

DROP TABLE trash_audit_log;
ALTER TABLE trash_audit_log_v2 RENAME TO trash_audit_log;

CREATE INDEX IF NOT EXISTS idx_trash_audit_trashed_at ON trash_audit_log(trashed_at DESC);
