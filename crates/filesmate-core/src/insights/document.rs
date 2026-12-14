use crate::{
    FilesMateCore,
    ai::tier3::{Assistant, gbnf},
    domain::{AppError, FileCategory},
    extract::WorkerPool,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Document {
    category: FileCategory,
    title: Option<String>,
    vendor_or_sender: Option<String>,
    document_date: Option<String>,
    currency: Option<String>,
    total_amount: Option<String>,
    reference_id: Option<String>,
    evidence_quotes: Vec<String>,
}

/// Vision results are suggestions for inspection only; they never authorize a
/// move or become trusted text for citation verification.
pub async fn analyze(
    core: &FilesMateCore,
    worker: &WorkerPool,
    ai: &Assistant,
    path: &Path,
    page: u32,
) -> Result<Document, AppError> {
    core.safety().ensure_allowed(path, None)?;
    let ex = worker.extract(path).await?;
    let pages = ex
        .pdf
        .as_ref()
        .map_or(u32::from(ex.image.is_some()), |p| p.page_count);
    if page == 0 || page > pages {
        return Err(AppError::ValidationError(
            "Choose an image or a valid scanned page".into(),
        ));
    }
    let jpeg = worker
        .vision_page(path, ex.content_hash.hex(), page - 1)
        .await?;
    let raw=ai.complete(core.paths(),gbnf::Task::Document,
        "Classify the page. Read receipt or invoice fields verbatim. Return null for missing values, ISO dates and currency codes, and short visible evidence quotes.".into(),
        Some(format!("data:image/jpeg;base64,{jpeg}"))).await?;
    let mut doc: Document = serde_json::from_value(raw)?;
    doc.document_date = doc
        .document_date
        .filter(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok());
    doc.currency = doc
        .currency
        .filter(|v| v.len() == 3 && v.bytes().all(|c| c.is_ascii_uppercase()));
    Ok(doc)
}
