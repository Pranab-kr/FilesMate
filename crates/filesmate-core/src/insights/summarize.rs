use super::qa;
use crate::{
    FilesMateCore,
    ai::tier3::{Assistant, gbnf},
    domain::AppError,
    index::IndexStore,
};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Summary {
    pub key_points: Vec<String>,
    pub dates: Vec<String>,
    pub action_items: Vec<String>,
    pub entities: Vec<String>,
    #[serde(skip_deserializing)]
    pub sampled: bool,
}
pub async fn summarize(
    core: &FilesMateCore,
    ai: &Assistant,
    paths: &[String],
) -> Result<Summary, AppError> {
    qa::validate_scope(core, paths)?;
    let mut evidence = IndexStore::open(&core.paths().index_db_path())?.summary_evidence(paths)?;
    if evidence.is_empty() {
        return Err(AppError::ValidationError(
            "Index this selection in File Search first.".into(),
        ));
    }
    let sampled = evidence.len() > 12;
    evidence.truncate(12);
    let instruction = format!(
        "Summarize these excerpts. Include only explicit dates, entities and action items. \
        Use empty lists when absent.\n{}",
        qa::prompt(&evidence)
    );
    let raw = ai
        .complete(core.paths(), gbnf::Task::Summary, instruction, None)
        .await?;
    let mut summary: Summary = serde_json::from_value(raw)?;
    summary.sampled = sampled;
    Ok(summary)
}
