use crate::{
    ai::tier3::{Assistant, gbnf},
    classify::validate_rule_draft,
    config::AppPaths,
    domain::{AppError, RuleAction, RuleConditions, RuleDraft},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Candidate {
    amount_over: Option<String>,
    category: Option<crate::domain::FileCategory>,
    name: String,
    extensions: Vec<String>,
    phrase: String,
    destination: String,
    rename_template: Option<String>,
    explanation: String,
    confidence: f32,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSuggestion {
    pub draft_rule: RuleDraft,
    pub explanation: String,
    pub confidence: f32,
}
pub fn validate(raw: serde_json::Value) -> Result<RuleSuggestion, AppError> {
    let c: Candidate = serde_json::from_value(raw)?;
    if !(0.0..=1.0).contains(&c.confidence)
        || c.confidence == 0.
        || c.extensions.iter().any(|e| e.contains(','))
    {
        return Err(AppError::ValidationError(
            "Use a supported extension, category, phrase or currency threshold.".into(),
        ));
    }
    let draft_rule = RuleDraft {
        name: c.name,
        description: None,
        rule_id: None,
        priority: None,
        enabled: false,
        conditions: RuleConditions {
            ext_in: c.extensions,
            amount_over: c.amount_over,
            category_is: c.category,
            text_contains_any: if c.phrase.is_empty() {
                vec![]
            } else {
                vec![c.phrase]
            },
            ..Default::default()
        },
        action: RuleAction {
            target_folder_template: c.destination,
            rename_template: c.rename_template,
            auto_apply: false,
            set_category: None,
        },
    };
    validate_rule_draft(&draft_rule)?;
    Ok(RuleSuggestion {
        draft_rule,
        explanation: c.explanation,
        confidence: c.confidence,
    })
}
pub async fn parse(
    paths: &AppPaths,
    ai: &Assistant,
    prompt: &str,
) -> Result<RuleSuggestion, AppError> {
    if prompt.trim().is_empty() || prompt.len() > 2048 {
        return Err(AppError::ValidationError(
            "Describe a rule in 1–2048 bytes".into(),
        ));
    }
    let instruction = format!(
        r#"Translate the user's request into a rule for future files. Do not look for files or perform the move.
Example request: Put PNG files into the folder Art.
Example JSON: {{"amountOver":null,"category":null,"confidence":1,"destination":"Art","explanation":"Match PNG files by extension.","extensions":["png"],"name":"Organize PNGs","phrase":"","renameTemplate":null}}
Use only conditions explicitly requested. File formats are lowercase extensions without dots, not categories. Use null for an absent category, amountOver or renameTemplate. Use [] for no extensions and "" for no literal content phrase. amountOver requires a currency code and number. destination is a relative folder. Confidence is 1 for a clear supported request, 0 for unsupported conditions. Never omit restrictions.
User request: {prompt}
JSON:"#
    );
    validate(
        ai.complete(paths, gbnf::Task::Rule, instruction, None)
            .await?,
    )
}
