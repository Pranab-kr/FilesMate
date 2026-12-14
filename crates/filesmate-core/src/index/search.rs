use super::{AppError, Embedder, FileCategory, IndexStore, blob, normalize};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
pub enum SearchMode {
    Keyword,
    Semantic,
    Hybrid,
}
#[derive(Default, Serialize, Deserialize, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct SearchFilters {
    pub category: Option<FileCategory>,
    pub extension: Option<String>,
    pub modified_after_ns: Option<i64>,
    pub modified_before_ns: Option<i64>,
    pub scope_paths: Vec<String>,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub hits: Vec<SearchHit>,
    pub took_ms: u64,
    pub semantic_available: bool,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub item_id: String,
    pub path: String,
    pub filename: String,
    pub category: FileCategory,
    pub snippet: String,
    pub score: f32,
    pub chunk_id: i64,
    pub char_offset: i64,
    pub page_number: Option<u32>,
    pub start_ms: Option<u32>,
    pub end_ms: Option<u32>,
}
const FILTER: &str = "(?2 IS NULL OR i.category=?2) AND (?3 IS NULL OR i.extension=?3)
 AND (?4 IS NULL OR i.mtime_ns>=?4) AND (?5 IS NULL OR i.mtime_ns<=?5)
 AND (?6='[]' OR EXISTS(SELECT 1 FROM json_each(?6) WHERE i.current_path=value
 OR substr(i.current_path,1,length(value)+1)=value||?7))";

impl IndexStore {
    pub fn search(
        &self,
        query: &str,
        mode: SearchMode,
        filters: &SearchFilters,
        limit: usize,
        embedder: Option<&mut dyn Embedder>,
    ) -> Result<SearchResponse, AppError> {
        self.rank(query, mode, filters, limit, embedder, false)
    }

    pub(super) fn rank(
        &self,
        query: &str,
        mode: SearchMode,
        filters: &SearchFilters,
        limit: usize,
        embedder: Option<&mut dyn Embedder>,
        qa: bool,
    ) -> Result<SearchResponse, AppError> {
        let start = Instant::now();
        let q = query.trim();
        if q.is_empty() || q.len() > 2048 {
            return Err(AppError::ValidationError(
                "search requires 1–2048 bytes".into(),
            ));
        }
        // Keep lexical ranks, vector ranks and final snippets on one WAL snapshot.
        let _snapshot = self.db.unchecked_transaction()?;
        let category = filters.category.map(FileCategory::as_db_str);
        let ext = filters
            .extension
            .as_ref()
            .map(|v| v.trim_start_matches('.').to_lowercase());
        let scopes = serde_json::to_string(&filters.scope_paths)?;
        let sep = std::path::MAIN_SEPARATOR_STR;
        let args = |first: String| {
            rusqlite::params_from_iter([
                Some(first),
                category.map(String::from),
                ext.clone(),
                filters.modified_after_ns.map(|v| v.to_string()),
                filters.modified_before_ns.map(|v| v.to_string()),
                Some(scopes.clone()),
                Some(sep.to_owned()),
            ])
        };
        let mut candidates: HashMap<i64, (f32, String)> = HashMap::new();
        let exact = q.contains('"')
            || q.contains('.')
            || q.split(|c: char| !c.is_ascii_digit()).any(|s| s.len() >= 4);
        let mut semantic_available = false;
        if let Some(e) = embedder
            && self
                .db
                .prepare("SELECT 1 FROM chunk_embeddings WHERE embedding_model=?")?
                .exists([e.model()])?
        {
            semantic_available = true;
            if mode != SearchMode::Keyword {
                match e.encode(q, true).and_then(normalize) {
                    Ok(v) => {
                        let mut ranked = Vec::new();
                        if self.vec_enabled
                            && scopes == "[]"
                            && category.is_none()
                            && ext.is_none()
                            && filters.modified_before_ns.is_none()
                            && filters.modified_after_ns.is_none()
                            && !self
                                .db
                                .prepare("SELECT 1 FROM chunk_embeddings WHERE embedding_model<>?")?
                                .exists([e.model()])?
                        {
                            let mut stmt=self.db.prepare("SELECT chunk_id,distance FROM chunks_vec WHERE embedding MATCH ? AND k=60 ORDER BY distance")?;
                            for row in stmt.query_map([blob(&v)], |r| {
                                Ok((r.get::<_, i64>(0)?, r.get::<_, f32>(1)?))
                            })? {
                                ranked.push(row?);
                            }
                        } else {
                            // Scope before ranking so out-of-scope candidates cannot displace authorized hits.
                            let mut stmt=self.db.prepare(&format!("SELECT c.chunk_id,b.embedding_blob FROM chunk_embeddings b JOIN chunks c USING(chunk_id)
                                JOIN items i USING(item_id) WHERE b.embedding_model=?1 AND {FILTER}"))?;
                            let mut rows = stmt.query(args(e.model().to_owned()))?;
                            while let Some(row) = rows.next()? {
                                let bytes = row.get_ref(1)?.as_blob().map_err(|_| {
                                    AppError::Internal("invalid vector storage".into())
                                })?;
                                let score = v
                                    .iter()
                                    .zip(bytes.as_chunks::<4>().0)
                                    .map(|(x, b)| x * f32::from_le_bytes(*b))
                                    .sum::<f32>();
                                ranked.push((row.get(0)?, 1. - score));
                                if ranked.len() >= 120 {
                                    ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
                                    ranked.truncate(60);
                                }
                            }
                            ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
                        }
                        for (rank, (id, _)) in ranked.into_iter().take(60).enumerate() {
                            candidates.insert(
                                id,
                                (
                                    (if exact { 0.85 } else { 1. }) / (61 + rank) as f32,
                                    String::new(),
                                ),
                            );
                        }
                    }
                    Err(_) => semantic_available = false,
                }
            }
        }
        if mode != SearchMode::Semantic || !semantic_available {
            // Only feed quoted literals to FTS. Quotes in user input delimit phrases.
            let mut terms = Vec::new();
            for (i, part) in q.split('"').enumerate() {
                if i % 2 == 1 {
                    terms.push(part)
                } else {
                    terms.extend(part.split_whitespace())
                }
            }
            let expr = terms
                .into_iter()
                .filter(|s| s.chars().any(char::is_alphanumeric))
                .take(32)
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(if qa { " OR " } else { " AND " });
            if !expr.is_empty() {
                let mut ranked = Vec::new();
                for (table, join, weight) in [
                    (
                        "chunks_fts",
                        "JOIN chunks c ON c.chunk_id=chunks_fts.rowid JOIN items i USING(item_id)",
                        1.,
                    ),
                    (
                        "items_fts",
                        "JOIN items i ON i.rowid=items_fts.rowid JOIN chunks c ON c.item_id=i.item_id AND c.chunk_index=0",
                        0.65,
                    ),
                ] {
                    let sql=format!("SELECT c.chunk_id,snippet({table},-1,'[',']','…',24),bm25({table},5.0,2.0,1.0,1.0,0.2)
                        FROM {table} {join} WHERE {table} MATCH ?1 AND {FILTER} ORDER BY 3,c.chunk_id LIMIT 60");
                    let mut stmt = self.db.prepare(&sql)?;
                    // Body matches belong to their actual chunk and page, not
                    // the first chunk used to represent filename/metadata hits.
                    let query = if table == "items_fts" {
                        format!(
                            "{{filename origin_host extracted_fields_json summary_text}} : ({expr})"
                        )
                    } else {
                        expr.clone()
                    };
                    for r in stmt.query_map(args(query), |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, f64>(2)? * weight,
                        ))
                    })? {
                        ranked.push(r?);
                    }
                }
                ranked.sort_by(|a, b| a.2.total_cmp(&b.2));
                let mut seen = HashSet::new();
                for (rank, (id, s, _)) in ranked
                    .into_iter()
                    .filter(|r| seen.insert(r.0))
                    .take(60)
                    .enumerate()
                {
                    let pair = candidates.entry(id).or_default();
                    pair.0 += (if exact { 1.35 } else { 1. }) / (61 + rank) as f32;
                    pair.1 = s;
                }
            }
        }
        let mut sorted: Vec<_> = candidates.into_iter().collect();
        sorted.sort_by(|a, b| b.1.0.total_cmp(&a.1.0).then(a.0.cmp(&b.0)));
        let mut hits = Vec::new();
        let mut seen = HashSet::new();
        let mut stmt=self.db.prepare("SELECT item_id,current_path,filename,category,char_offset,page_number,chunk_text,start_ms,end_ms FROM chunks JOIN items USING(item_id) WHERE chunk_id=?")?;
        for (id, (score, s)) in sorted {
            let hit = stmt.query_row([id], |r| {
                Ok(SearchHit {
                    item_id: r.get(0)?,
                    path: r.get(1)?,
                    filename: r.get(2)?,
                    category: FileCategory::from_db_str(&r.get::<_, String>(3)?)
                        .unwrap_or(FileCategory::Other),
                    char_offset: r.get(4)?,
                    page_number: r.get(5)?,
                    snippet: if qa {
                        r.get(6)?
                    } else if s.is_empty() {
                        r.get::<_, String>(6)?.chars().take(240).collect()
                    } else {
                        s
                    },
                    start_ms: r.get(7)?,
                    end_ms: r.get(8)?,
                    score,
                    chunk_id: id,
                })
            })?;
            if qa || seen.insert(hit.item_id.clone()) {
                hits.push(hit);
            }
            if hits.len() >= limit.clamp(1, 60) {
                break;
            }
        }
        Ok(SearchResponse {
            hits,
            took_ms: start.elapsed().as_millis() as u64,
            semantic_available,
        })
    }
}
