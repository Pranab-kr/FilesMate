//! Rebuildable search database. No connection, migrations or locks shared with the move journal.
mod evidence;
pub mod jobs;
mod search;
pub use search::{SearchFilters, SearchHit, SearchMode, SearchResponse};

use crate::{
    domain::{AppError, FileCategory},
    extract::protocol::ExtractionResult,
};
use rusqlite::{Connection, params};
use std::path::Path;
use uuid::Uuid;

pub const DIM: usize = 384;
pub trait Embedder {
    fn model(&self) -> &str;
    fn encode(&mut self, text: &str, query: bool) -> Result<Vec<f32>, AppError>;
}
fn normalize(mut v: Vec<f32>) -> Result<Vec<f32>, AppError> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if v.len() != DIM || !norm.is_finite() || norm <= f32::EPSILON {
        return Err(AppError::ValidationError("invalid embedding".into()));
    }
    for x in &mut v {
        *x /= norm;
    }
    Ok(v)
}
fn blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub struct IndexStore {
    db: Connection,
    vec_enabled: bool,
}

#[cfg(feature = "vec")]
fn enable_vec(db: &Connection) -> bool {
    // sqlite-vec's static SQLITE_CORE build exposes the SQLite extension entry
    // point as an untyped function. Register only on this live index connection.
    unsafe {
        let init: unsafe extern "C" fn(
            *mut rusqlite::ffi::sqlite3,
            *mut *mut std::ffi::c_char,
            *const std::ffi::c_void,
        ) -> i32 = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        init(db.handle(), std::ptr::null_mut(), std::ptr::null()) == rusqlite::ffi::SQLITE_OK
    }
}
#[cfg(not(feature = "vec"))]
fn enable_vec(_: &Connection) -> bool {
    false
}

impl IndexStore {
    pub(crate) fn receipts(
        &self,
        mut visit: impl FnMut(String, String, String, String),
    ) -> Result<(), AppError> {
        let mut statement=self.db.prepare("SELECT current_path,category,body_text,blake3_hex FROM items WHERE category IN ('invoice','receipt') ORDER BY current_path")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            visit(row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        }
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self, AppError> {
        let mut db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        let vec_enabled = enable_vec(&db);
        if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? == 0 {
            let tx = db.transaction()?;
            tx.execute_batch(include_str!("../../migrations/index/0001_init.sql"))?;
            tx.execute_batch("PRAGMA user_version=1;")?;
            tx.commit()?;
        }
        if vec_enabled {
            // Only the canonical BLOBs are required. Builds without vec0 record
            // changed ids so the next enabled build can reconcile its mirror.
            db.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS chunks_vec USING vec0(
              chunk_id INTEGER PRIMARY KEY, embedding float[384] distance_metric=cosine);",
            )?;
            if db.prepare("SELECT 1 FROM pending_vectors")?.exists([])? {
                let tx = db.transaction()?;
                sync_vectors(&tx)?;
                tx.commit()?;
            }
        }
        Ok(Self { db, vec_enabled })
    }
    pub fn refresh_metadata(&self, path: &str, ex: &ExtractionResult) -> Result<(), AppError> {
        self.db.execute(
            "UPDATE items SET mtime_ns=?,file_size=? WHERE current_path=? AND mtime_ns<>?",
            params![ex.mtime_ns, ex.file_size as i64, path, ex.mtime_ns],
        )?;
        Ok(())
    }
    pub fn is_current(&self, path: &str, hash: &str, pipeline: &str) -> Result<bool, AppError> {
        Ok(self
            .db
            .prepare(
                "SELECT 1 FROM items WHERE current_path=? AND blake3_hex=? AND pipeline_version=?",
            )?
            .exists(params![path, hash, pipeline])?)
    }

    pub fn put(
        &mut self,
        path: &str,
        ex: &ExtractionResult,
        category: FileCategory,
        pipeline: &str,
        embedder: Option<&mut dyn Embedder>,
    ) -> Result<(), AppError> {
        self.put_transcript(path, ex, category, pipeline, embedder, &[])
    }

    pub fn put_transcript(
        &mut self,
        path: &str,
        ex: &ExtractionResult,
        category: FileCategory,
        pipeline: &str,
        mut embedder: Option<&mut dyn Embedder>,
        segments: &[crate::ai::tier3::whisper::Segment],
    ) -> Result<(), AppError> {
        let file = Path::new(path);
        let filename = file
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| AppError::ValidationError("invalid filename".into()))?;
        let ext = file
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_lowercase();
        let model = embedder.as_ref().map(|e| e.model().to_owned());
        let body: String = if segments.is_empty() {
            ex.text.chars().take(16000).collect()
        } else {
            segments
                .iter()
                .map(|s| s.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut parts = Vec::new();
        let mut offsets: Vec<(usize, Option<u32>)> = ex
            .metadata
            .iter()
            .filter_map(|(key, value)| {
                Some((
                    key.strip_prefix("page_offset_")?.parse().ok()?,
                    Some(value.parse().ok()?),
                ))
            })
            .collect();
        let all: Vec<char> = body.chars().collect();
        let mut times = std::collections::HashMap::new();
        if !segments.is_empty() {
            offsets.clear();
            let mut pos = 0;
            for s in segments {
                offsets.push((pos, None));
                times.insert(pos, (s.start_ms, s.end_ms));
                pos += s.text.chars().count() + 1;
            }
        }
        offsets.retain(|(i, _)| *i < all.len());
        offsets.sort_unstable();
        if offsets.first().is_none_or(|(i, _)| *i != 0) {
            offsets.insert(0, (0, None));
        }
        offsets.push((all.len(), None));
        for bounds in offsets.windows(2) {
            let (offset, page) = bounds[0];
            let chars = &all[offset..bounds[1].0];
            let mut start = 0;
            loop {
                let end = (start + 1200).min(chars.len());
                let text: String = chars[start..end].iter().collect();
                let vector = if let Some(e) = embedder.as_mut() {
                    Some(blob(&normalize(
                        e.encode(&format!("{filename}\n{text}"), false)?,
                    )?))
                } else {
                    None
                };
                parts.push((
                    offset + start,
                    text,
                    vector,
                    page,
                    times.get(&offset).copied(),
                ));
                if end == chars.len() {
                    break;
                }
                start = end - 180;
            }
        }
        // Finish all inference before acquiring the SQLite writer lock.
        let tx = self.db.transaction()?;
        let id:String=tx.query_row("INSERT INTO items(item_id,current_path,filename,extension,blake3_hex,file_size,mtime_ns,category,origin_host,body_text,embedding_model,pipeline_version,indexed_at)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,datetime('now')) ON CONFLICT(current_path) DO UPDATE SET
            filename=excluded.filename,extension=excluded.extension,blake3_hex=excluded.blake3_hex,
            file_size=excluded.file_size,mtime_ns=excluded.mtime_ns,category=excluded.category,
            origin_host=excluded.origin_host,body_text=excluded.body_text,embedding_model=excluded.embedding_model,
            pipeline_version=excluded.pipeline_version,indexed_at=excluded.indexed_at RETURNING item_id",
            params![Uuid::now_v7().to_string(),path,filename,ext,ex.content_hash.hex(),ex.file_size as i64,ex.mtime_ns,
            category.as_db_str(),ex.metadata.get("origin_host"),body,model,pipeline],|r|r.get(0))?;
        tx.execute("DELETE FROM chunks WHERE item_id=?", [&id])?;
        for (i, (offset, text, vector, page, time)) in parts.into_iter().enumerate() {
            tx.execute("INSERT INTO chunks(item_id,chunk_index,chunk_text,char_offset,page_number,start_ms,end_ms) VALUES(?,?,?,?,?,?,?)",params![id,i as i64,text,offset as i64,page,time.map(|t|t.0),time.map(|t|t.1)])?;
            if let Some(bytes) = vector {
                tx.execute("INSERT INTO chunk_embeddings(chunk_id,embedding_model,embedding_blob) VALUES(?,?,?)",
                    params![tx.last_insert_rowid(),model,bytes])?;
            }
        }
        if self.vec_enabled && tx.prepare("SELECT 1 FROM pending_vectors")?.exists([])? {
            sync_vectors(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
    pub fn prune(
        &mut self,
        root: &Path,
        live: &std::collections::HashSet<String>,
    ) -> Result<(), AppError> {
        let tx = self.db.transaction()?;
        let paths = tx
            .prepare("SELECT current_path FROM items")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        for path in paths {
            if Path::new(&path).starts_with(root) && !live.contains(&path) {
                tx.execute("DELETE FROM items WHERE current_path=?", [path])?;
            }
        }
        if self.vec_enabled {
            sync_vectors(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }
}
fn sync_vectors(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("DELETE FROM chunks_vec WHERE chunk_id IN (SELECT chunk_id FROM pending_vectors);
      INSERT INTO chunks_vec(chunk_id,embedding) SELECT chunk_id,embedding_blob FROM chunk_embeddings
      WHERE chunk_id IN (SELECT chunk_id FROM pending_vectors);
      DELETE FROM pending_vectors;")
}
