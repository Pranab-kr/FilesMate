use super::{AppError, Embedder, IndexStore, SearchFilters, SearchMode};
use crate::insights::qa::Evidence;

impl IndexStore {
    pub fn evidence(
        &self,
        question: &str,
        scope: &[String],
        encoder: Option<&mut dyn Embedder>,
    ) -> Result<Vec<Evidence>, AppError> {
        if question.len() > 2048 {
            return Err(AppError::ValidationError("Question too long".into()));
        }
        let terms = question
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| {
                !s.is_empty()
                    && !matches!(
                        s.to_lowercase().as_str(),
                        "the"
                            | "a"
                            | "is"
                            | "how"
                            | "much"
                            | "when"
                            | "what"
                            | "who"
                            | "for"
                            | "of"
                            | "in"
                            | "to"
                            | "did"
                            | "does"
                            | "was"
                            | "my"
                            | "i"
                            | "are"
                            | "and"
                            | "on"
                            | "this"
                            | "it"
                    )
            })
            .collect::<Vec<_>>()
            .join(" ");
        if terms.is_empty() {
            return Ok(vec![]);
        }
        let filters = SearchFilters {
            scope_paths: scope.to_vec(),
            ..Default::default()
        };
        Ok(self
            .rank(&terms, SearchMode::Hybrid, &filters, 8, encoder, true)?
            .hits
            .into_iter()
            .filter(|h| !h.snippet.trim().is_empty())
            .map(|h| Evidence {
                file_id: h.item_id,
                path: h.path.into(),
                text: h.snippet,
                page_number: h.page_number,
                start_ms: h.start_ms,
                end_ms: h.end_ms,
            })
            .collect())
    }

    pub fn summary_evidence(&self, scope: &[String]) -> Result<Vec<Evidence>, AppError> {
        if scope.is_empty() {
            return Err(AppError::ValidationError(
                "Select indexed files or a folder.".into(),
            ));
        }
        // Sample the first chunk of each document before taking later pages.
        let mut stmt=self.db.prepare("SELECT item_id,current_path,chunk_text,page_number,start_ms,end_ms
            FROM chunks JOIN items USING(item_id) WHERE length(trim(chunk_text))>0
            AND EXISTS (SELECT 1 FROM json_each(?1) WHERE current_path=value OR substr(current_path,1,length(value)+1)=value||?2)
            ORDER BY chunk_index,current_path LIMIT 13")?;
        Ok(stmt
            .query_map(
                [
                    serde_json::to_string(scope)?,
                    std::path::MAIN_SEPARATOR_STR.to_owned(),
                ],
                |r| {
                    Ok(Evidence {
                        file_id: r.get(0)?,
                        path: r.get::<_, String>(1)?.into(),
                        text: r.get(2)?,
                        page_number: r.get(3)?,
                        start_ms: r.get(4)?,
                        end_ms: r.get(5)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?)
    }
}
