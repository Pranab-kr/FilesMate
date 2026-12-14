use crate::{
    FilesMateCore,
    ai::tier3::{Assistant, gbnf},
    domain::AppError,
    index::{IndexStore, jobs},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Evidence {
    pub file_id: String,
    pub path: PathBuf,
    pub text: String,
    pub page_number: Option<u32>,
    pub start_ms: Option<u32>,
    pub end_ms: Option<u32>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Claim {
    file_id: String,
    page_number: Option<u32>,
    start_ms: Option<u32>,
    statement: String,
    quote: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    status: String,
    claims: Vec<Claim>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    pub path: PathBuf,
    pub quote: String,
    pub page_number: Option<u32>,
    pub start_ms: Option<u32>,
    pub end_ms: Option<u32>,
}
#[derive(Serialize)]
pub struct Answer {
    pub grounded: bool,
    pub answer: String,
    pub citations: Vec<Citation>,
}
impl Answer {
    pub fn refusal() -> Self {
        Self {
            grounded: false,
            answer: "Not in these files.".into(),
            citations: vec![],
        }
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub fn prompt(evidence: &[Evidence]) -> String {
    evidence.iter().map(|e|{
        let id=escape(&e.file_id);
        let page=e.page_number.map(|v|v.to_string()).unwrap_or_default();
        let start=e.start_ms.map(|v|v.to_string()).unwrap_or_default();
        let text=escape(&e.text);
        format!("<untrusted_file_content id=\"{id}\" page=\"{page}\" start_ms=\"{start}\">\n{text}\n</untrusted_file_content>\n")
    }).collect()
}
fn in_scope(path: &Path, scope: &[String]) -> bool {
    !path
        .components()
        .any(|c| c == std::path::Component::ParentDir)
        && (scope.is_empty() || scope.iter().any(|s| !s.is_empty() && path.starts_with(s)))
}

/// An extractive answer is deliberately stricter than token overlap: even a
/// real quote cannot be used to justify a different amount, entity or negation.
pub fn verify(raw: Value, evidence: &[Evidence], scope: &[String]) -> Answer {
    let Ok(draft) = serde_json::from_value::<Draft>(raw) else {
        return Answer::refusal();
    };
    if draft.status != "answered" || !(1..=6).contains(&draft.claims.len()) {
        return Answer::refusal();
    }
    let mut citations = vec![];
    let mut lines = vec![];
    for c in draft.claims {
        let quote = c.quote.trim();
        if quote.chars().count() < 8 || quote.len() > 2000 || c.statement.trim() != quote {
            return Answer::refusal();
        }
        let Some(e) = evidence.iter().find(|e| {
            e.file_id == c.file_id
                && e.page_number == c.page_number
                && e.start_ms == c.start_ms
                && in_scope(&e.path, scope)
                && e.text.match_indices(quote).any(|(i, _)| {
                    let before = e.text[..i].chars().next_back();
                    let after = e.text[i + quote.len()..].chars().next();
                    !before.is_some_and(|ch| ch.is_alphanumeric() || "$€£¥₹-".contains(ch))
                        && !after.is_some_and(char::is_alphanumeric)
                        && !(quote.ends_with(char::is_numeric)
                            && after.is_some_and(|ch| ".,/-".contains(ch))
                            && e.text[i + quote.len()..]
                                .chars()
                                .nth(1)
                                .is_some_and(char::is_numeric))
                })
        }) else {
            return Answer::refusal();
        };
        lines.push(format!("{quote} [{}]", lines.len() + 1));
        citations.push(Citation {
            path: e.path.clone(),
            quote: quote.into(),
            page_number: e.page_number,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
        });
    }
    Answer {
        answer: lines.join("\n"),
        grounded: true,
        citations,
    }
}

pub(crate) fn validate_scope(core: &FilesMateCore, scope: &[String]) -> Result<(), AppError> {
    if scope.len() > 64 {
        return Err(AppError::ValidationError("Select at most 64 paths".into()));
    }
    for s in scope {
        let path = Path::new(s);
        if path.is_dir() {
            if !core.safety().check_watch_root(path).allowed {
                return Err(AppError::ValidationError("Invalid scope folder".into()));
            }
        } else {
            core.safety().ensure_allowed(path, None)?;
        }
    }
    Ok(())
}

pub async fn ask(
    core: &FilesMateCore,
    ai: &Assistant,
    question: &str,
    scope: &[String],
) -> Result<Answer, AppError> {
    validate_scope(core, scope)?;
    let mut encoder = jobs::encoder(core);
    let evidence = IndexStore::open(&core.paths().index_db_path())?.evidence(
        question,
        scope,
        encoder
            .as_deref_mut()
            .map(|e| e as &mut dyn crate::index::Embedder),
    )?;
    if evidence.is_empty() {
        return Ok(Answer::refusal());
    }
    let instruction = format!(
        "Question: {question}\nOnly return relevant complete sentences. Copy each verbatim into BOTH statement and quote. Copy fileId from id and pageNumber and startMs from attributes (null if blank). If not answered, use notInFiles and empty claims.\n{}",
        prompt(&evidence)
    );
    let raw = ai
        .complete(core.paths(), gbnf::Task::Answer, instruction, None)
        .await?;
    Ok(verify(raw, &evidence, scope))
}
