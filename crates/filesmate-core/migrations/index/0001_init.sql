-- 1. Indexed File Items (file-level metadata & summary)
CREATE TABLE IF NOT EXISTS items (
    item_id               TEXT PRIMARY KEY,      -- UUIDv7
    current_path          TEXT NOT NULL UNIQUE,
    filename              TEXT NOT NULL,
    extension             TEXT NOT NULL,
    pipeline_version      TEXT NOT NULL,
    blake3_hex            TEXT NOT NULL,
    file_size             INTEGER NOT NULL,
    mtime_ns              INTEGER NOT NULL,
    category              TEXT NOT NULL,
    origin_host           TEXT,
    extracted_fields_json TEXT,
    summary_text          TEXT,
    body_text             TEXT,                  -- bounded preview text (<= 16K chars)
    embedding_model       TEXT,
    indexed_at            TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_items_blake3 ON items(blake3_hex);
CREATE INDEX IF NOT EXISTS idx_items_category ON items(category);

-- 2. Grounded Document & Media Chunks (powers Hybrid Search AND Grounded RAG citations)
CREATE TABLE IF NOT EXISTS chunks (
    chunk_id     INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id      TEXT NOT NULL REFERENCES items(item_id) ON DELETE CASCADE,
    chunk_index  INTEGER NOT NULL,
    page_number  INTEGER,                        -- 1-based page number for PDFs/docs (NULL if N/A)
    start_ms     INTEGER,                        -- audio/video segment start ms (NULL if N/A)
    end_ms       INTEGER,                        -- audio/video segment end ms (NULL if N/A)
    chunk_text   TEXT NOT NULL,
    char_offset  INTEGER NOT NULL DEFAULT 0,
    UNIQUE(item_id, chunk_index)
);

CREATE INDEX IF NOT EXISTS idx_chunks_item ON chunks(item_id, chunk_index);

-- 3. External-Content FTS5 Index on items + Mandatory Transactional Triggers
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    filename,
    origin_host,
    extracted_fields_json,
    summary_text,
    body_text,
    content='items',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS items_ai AFTER INSERT ON items BEGIN
    INSERT INTO items_fts(rowid, filename, origin_host, extracted_fields_json, summary_text, body_text)
    VALUES (new.rowid, new.filename, new.origin_host, new.extracted_fields_json, new.summary_text, new.body_text);
END;

CREATE TRIGGER IF NOT EXISTS items_ad AFTER DELETE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, filename, origin_host, extracted_fields_json, summary_text, body_text)
    VALUES ('delete', old.rowid, old.filename, old.origin_host, old.extracted_fields_json, old.summary_text, old.body_text);
END;

CREATE TRIGGER IF NOT EXISTS items_au AFTER UPDATE ON items BEGIN
    INSERT INTO items_fts(items_fts, rowid, filename, origin_host, extracted_fields_json, summary_text, body_text)
    VALUES ('delete', old.rowid, old.filename, old.origin_host, old.extracted_fields_json, old.summary_text, old.body_text);
    INSERT INTO items_fts(rowid, filename, origin_host, extracted_fields_json, summary_text, body_text)
    VALUES (new.rowid, new.filename, new.origin_host, new.extracted_fields_json, new.summary_text, new.body_text);
END;

-- 4. External-Content FTS5 Index on chunks + Mandatory Transactional Triggers
-- Note: With PRAGMA foreign_keys = ON, DELETE FROM items cascades to chunks and fires chunks_ad automatically.
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
    chunk_text,
    content='chunks',
    content_rowid='chunk_id',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, chunk_text) VALUES (new.chunk_id, new.chunk_text);
END;

CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, chunk_text) VALUES ('delete', old.chunk_id, old.chunk_text);
END;

CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, chunk_text) VALUES ('delete', old.chunk_id, old.chunk_text);
    INSERT INTO chunks_fts(rowid, chunk_text) VALUES (new.chunk_id, new.chunk_text);
END;

-- 5. Chunk Dense Embeddings (Canonical BLOB Store + SIMD Fallback Source)
CREATE TABLE IF NOT EXISTS chunk_embeddings (
    chunk_id        INTEGER PRIMARY KEY REFERENCES chunks(chunk_id) ON DELETE CASCADE,
    embedding_model TEXT NOT NULL,
    dimensions      INTEGER NOT NULL DEFAULT 384,
    embedding_blob  BLOB NOT NULL                -- dimensions * 4 bytes little-endian f32 (L2-normalized)
);

CREATE INDEX IF NOT EXISTS idx_chunk_embeddings_model ON chunk_embeddings(embedding_model);

CREATE TABLE IF NOT EXISTS pending_vectors(chunk_id INTEGER PRIMARY KEY);
CREATE TRIGGER IF NOT EXISTS embeddings_ai AFTER INSERT ON chunk_embeddings BEGIN
    INSERT OR IGNORE INTO pending_vectors VALUES(new.chunk_id);
END;
CREATE TRIGGER IF NOT EXISTS embeddings_ad AFTER DELETE ON chunk_embeddings BEGIN
    INSERT OR IGNORE INTO pending_vectors VALUES(old.chunk_id);
END;
