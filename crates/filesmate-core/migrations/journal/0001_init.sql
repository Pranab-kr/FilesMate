-- FilesMate journal.db initial schema (SAFETY_AND_UNDO.md §3.2)

-- 1. Organization Batches (groups moves from one watcher burst, manual run, rule run, or PDF split)
CREATE TABLE IF NOT EXISTS batches (
    batch_id        TEXT PRIMARY KEY,          -- UUIDv7 (time-sortable)
    trigger_source  TEXT NOT NULL CHECK (trigger_source IN (
                        'watcher', 'manual_organize', 'rule_run', 'duplicate_cleanup', 'review_approve', 'pdf_split'
                    )),
    watched_root    TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN (
                        'planning', 'executing', 'completed', 'partially_failed',
                        'needs_manual_review', 'undone', 'partially_undone'
                    )),
    total_ops       INTEGER NOT NULL DEFAULT 0,
    committed_ops   INTEGER NOT NULL DEFAULT 0,
    failed_ops      INTEGER NOT NULL DEFAULT 0,
    review_ops      INTEGER NOT NULL DEFAULT 0,
    summary_json    TEXT NOT NULL DEFAULT '{}',
    created_at      TEXT NOT NULL,             -- RFC 3339 UTC
    completed_at    TEXT,
    undone_at       TEXT
);

CREATE INDEX IF NOT EXISTS idx_batches_created_at ON batches(created_at DESC);

-- 2. Logical Entries (records every evaluated file: auto-applied, held for review, untouched, or blocked)
CREATE TABLE IF NOT EXISTS entries (
    entry_id           TEXT PRIMARY KEY,       -- UUIDv7
    batch_id           TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    original_path      TEXT NOT NULL,
    proposed_dest_path TEXT,
    category           TEXT NOT NULL,          -- FileCategory snake_case
    confidence         REAL NOT NULL,          -- [0.0, 1.0]
    routing_decision   TEXT NOT NULL CHECK (routing_decision IN (
                           'auto_apply', 'hold_for_review', 'leave_untouched', 'blocked_safety'
                       )),
    safety_block_json  TEXT,                   -- serialized SafetyBlockReason if blocked_safety
    proposal_json      TEXT NOT NULL,          -- serialized Proposal (camelCase JSON)
    reason_json        TEXT NOT NULL,          -- serialized DecisionTrace ("Why This Name?")
    created_at         TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_entries_batch ON entries(batch_id);
CREATE INDEX IF NOT EXISTS idx_entries_routing ON entries(routing_decision, created_at DESC);

-- 3. Physical Filesystem Operations (Strict Write-Ahead Journal for Crash Recovery & Undo)
CREATE TABLE IF NOT EXISTS journal_ops (
    op_id                   TEXT PRIMARY KEY,      -- UUIDv7 (OperationId)
    batch_id                TEXT NOT NULL REFERENCES batches(batch_id) ON DELETE CASCADE,
    entry_id                TEXT REFERENCES entries(entry_id) ON DELETE SET NULL,
    seq_no                  INTEGER NOT NULL,      -- strict execution order within batch (1, 2, 3...)
    op_kind                 TEXT NOT NULL CHECK (op_kind IN (
                                'move_rename', 'create_output', 'mkdir_created'
                            )),
    status                  TEXT NOT NULL CHECK (status IN (
                                'planned', 'in_progress', 'committed', 'undo_in_progress',
                                'undone', 'failed', 'needs_manual_review', 'undo_failed'
                            )),
    source_path             TEXT NOT NULL,         -- "" for mkdir_created; original path for move_rename / create_output
    dest_path               TEXT NOT NULL,         -- persisted write-ahead BEFORE every move & collision retry
    restored_path           TEXT,                  -- persisted write-ahead BEFORE every undo move
    staging_path            TEXT,                  -- strictly <dest_dir>/.filesmate-stage-<op_id> during cross-volume move/output
    retire_path             TEXT,                  -- Linux cross-volume fail-closed retire path: <src_dir>/.filesmate-retire-<op_id>.d/payload (or <dest_dir> on undo)
    staging_identity        TEXT,                  -- OS handle identity of staging file recorded immediately on create
    staging_committed       INTEGER NOT NULL DEFAULT 0 CHECK (staging_committed IN (0, 1)),
    undo_staging_committed  INTEGER NOT NULL DEFAULT 0 CHECK (undo_staging_committed IN (0, 1)),
    mkdir_owned_verified    INTEGER NOT NULL DEFAULT 0 CHECK (mkdir_owned_verified IN (0, 1)),
    source_blake3           TEXT,                  -- 64 lowercase hex BLAKE3; NULL allowed ONLY while status='planned' or op_kind='mkdir_created'
    undo_expected_blake3    TEXT,                  -- 64 lowercase hex BLAKE3 persisted BEFORE undo (source_blake3 OR user-approved modified digest)
    source_identity         TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows)
    dest_identity           TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows)
    restored_identity       TEXT,                  -- "<dev>:<ino>" (Linux) or "<vol>:<hi>:<lo>" (Windows) captured on Undo publish
    file_size               INTEGER,               -- bytes prior to move / output size
    file_mtime              INTEGER,               -- nanoseconds since UNIX_EPOCH
    is_cross_device         INTEGER NOT NULL DEFAULT 0 CHECK (is_cross_device IN (0, 1)),
    proposal_json           TEXT NOT NULL,         -- immutable snapshot of Proposal
    reason_json             TEXT NOT NULL,         -- immutable snapshot of DecisionTrace
    conflict_reason         TEXT,                  -- populated for needs_manual_review / undo_failed diagnostics
    error_code              TEXT,
    error_message           TEXT,
    created_at              TEXT NOT NULL,
    started_at              TEXT,
    committed_at            TEXT,
    undone_at               TEXT,
    UNIQUE(batch_id, seq_no),
    -- Strict lowercase 64-hex UTF-8 text validation whenever a digest is present
    -- (octet_length rejects NUL bytes + trailing text hidden from C-string GLOB/length).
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
    -- Strict OS file-identity validation (I1): rejects BLOBs, embedded NUL bytes, and structurally
    -- malformed strings (`:::`, `1::`, `:1`, `1:`, overflowing u64). Accepts ONLY canonical Windows
    -- `<8hex>:<8hex>:<8hex>` or canonical POSIX `<u64>:<u64>` formats.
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
    -- Active/committed/undone move_rename MUST carry valid source_blake3 and valid source_identity
    CHECK (
        op_kind != 'move_rename'
        OR status IN ('planned', 'failed')
        OR (source_blake3 IS NOT NULL AND source_identity IS NOT NULL)
    ),
    -- Committed/undoing/undone move_rename MUST carry valid dest_identity
    CHECK (
        op_kind != 'move_rename'
        OR status NOT IN ('committed', 'undo_in_progress', 'undone', 'undo_failed')
        OR dest_identity IS NOT NULL
    ),
    -- create_output MUST NEVER target its own source_path
    CHECK (op_kind != 'create_output' OR source_path != dest_path),
    -- Committed/undoing/undone create_output MUST carry strict staging provenance (staging_committed=1,
    -- non-NULL staging_identity == dest_identity, and source_blake3).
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
    -- Staging commit flags MUST always carry a recorded valid staging_identity
    CHECK (
        (staging_committed = 0 AND undo_staging_committed = 0)
        OR staging_identity IS NOT NULL
    ),
    -- Active undo_in_progress MUST persist write-ahead restored_path (and undo_expected_blake3 for move_rename)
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

CREATE INDEX IF NOT EXISTS idx_journal_ops_status ON journal_ops(status);
CREATE INDEX IF NOT EXISTS idx_journal_ops_batch_seq ON journal_ops(batch_id, seq_no DESC);
CREATE INDEX IF NOT EXISTS idx_journal_ops_dest_path ON journal_ops(dest_path);
CREATE INDEX IF NOT EXISTS idx_journal_ops_blake3 ON journal_ops(source_blake3);

-- 4. FilesMate-Created Directories Ledger (O(1) authoritative ownership check for Undo dir cleanup)
-- Uses op_id as PRIMARY KEY and a partial unique index for active dir_path ownership ONLY, so
-- historical 'removed' rows never block re-creating the same category folder after an undo.
CREATE TABLE IF NOT EXISTS created_dirs (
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
                         ), -- captured immediately after FilesMate's own mkdirat/CreateDirectoryW
    created_by_filesmate INTEGER NOT NULL DEFAULT 1 CHECK (created_by_filesmate = 1),
    status               TEXT NOT NULL CHECK (status IN ('active', 'removed')),
    created_at           TEXT NOT NULL,
    removed_at           TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_created_dirs_active_path ON created_dirs(dir_path) WHERE status = 'active';
CREATE INDEX IF NOT EXISTS idx_created_dirs_batch ON created_dirs(batch_id);

-- 5. Explicit User-Confirmed Clean Up Trash Audit Log (non-journal_ops OS Trash history)
CREATE TABLE IF NOT EXISTS trash_audit_log (
    trash_id        TEXT PRIMARY KEY,          -- UUIDv7
    original_path   TEXT NOT NULL,
    blake3_hex      TEXT NOT NULL CHECK (
                        typeof(blake3_hex) = 'text'
                        AND octet_length(blake3_hex) = 64
                        AND length(blake3_hex) = 64
                        AND blake3_hex NOT GLOB '*[^0-9a-f]*'
                    ),
    file_size       INTEGER NOT NULL,
    cleanup_reason  TEXT NOT NULL,             -- e.g. 'used_installer', 'user_selected_duplicate', 'stale_large_file'
    trashed_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_trash_audit_trashed_at ON trash_audit_log(trashed_at DESC);
