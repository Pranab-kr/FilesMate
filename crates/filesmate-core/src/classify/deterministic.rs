use crate::classify::habits::{HabitRecord, lookup_habit_in_slice};
use crate::classify::known_docs::{
    ClassificationInput, KnownDocAnalysis, KnownDocFields, analyze_known_document,
};
use crate::classify::rules::{RuleMatch, evaluate_rules, evaluate_single_rule};
use crate::domain::{
    CategoryScore, ConfidenceBand, EvidenceItem, EvidenceSource, FileCategory, RoutingDecision,
    Rule,
};

/// Result of Phase 2 Layer 1A deterministic classification (User Rules -> Learned Habits -> KnownDocuments).
#[derive(Debug, Clone)]
pub struct DeterministicClassification {
    pub category: FileCategory,
    pub confidence: f32,
    pub confidence_band: ConfidenceBand,
    pub routing_decision: RoutingDecision,
    pub category_candidates: Vec<CategoryScore>,
    pub evidence: Vec<EvidenceItem>,
    pub fields: KnownDocFields,
    pub target_folder_template: String,
    pub rename_template: String,
    pub rule_id: Option<String>,
    pub habit_id: Option<String>,
    pub primary_source: EvidenceSource,
    pub validation_warnings: Vec<String>,
}

/// Execute the strict Phase 2 Layer 1A precedence pipeline:
/// 1. `KnownDocuments` & metadata/extension analysis (extracts fields + candidate category)
/// 2. User Rules (`rules.json`, ordered by priority)
/// 3. Learned Habits (`confirm_count >= 3 && consistency_ratio >= 0.85`)
/// 4. `KnownDocuments` + deterministic confidence fallback
pub fn classify_deterministic(
    input: &ClassificationInput<'_>,
    rules: &[Rule],
    habits: &[HabitRecord],
) -> DeterministicClassification {
    let known = analyze_known_document(input);

    // Layer 1A-1: User Custom Rules (highest precedence).
    if let Some(rule_match) = evaluate_rules(rules, input, known.category) {
        return build_rule_classification(known, rule_match);
    }

    // Layer 1A-2: Learned Habits (activates only at confirm_count >= 3 & consistency >= 0.85).
    if let Some(habit_match) = lookup_habit_in_slice(
        habits,
        known.fields.origin_host.as_ref().map(|f| f.value.as_str()),
        known
            .fields
            .vendor_or_sender
            .as_ref()
            .map(|f| f.value.as_str()),
        input.filename,
        input.extension.as_deref(),
    ) {
        let category = habit_match.outcome.category;
        let mut confidence = (0.88 * habit_match.consistency_ratio).clamp(0.75, 0.90);
        if input.extraction.mime_ext_mismatch {
            confidence = (confidence - 0.18).max(0.40);
        }
        if category.is_sensitive() {
            confidence = confidence.min(0.88);
        }
        let confidence_band = ConfidenceBand::from_confidence(confidence, category.is_sensitive());
        let routing_decision = if confidence_band == ConfidenceBand::High
            && !category.is_sensitive()
            && !input.extraction.mime_ext_mismatch
        {
            RoutingDecision::AutoApply
        } else {
            RoutingDecision::HoldForReview
        };

        let mut evidence = known.evidence;
        evidence.insert(
            0,
            EvidenceItem {
                source: EvidenceSource::LearnedHabit,
                label: format!("Learned habit {}", habit_match.habit_id),
                detail: format!(
                    "Confirmed {}/{} times ({:.0}% consistency)",
                    habit_match.confirm_count,
                    habit_match.total_count,
                    habit_match.consistency_ratio * 100.0
                ),
                weight: habit_match.consistency_ratio,
            },
        );

        let mut category_candidates = known.category_candidates;
        promote_category_candidate(&mut category_candidates, category, confidence);

        let target_folder_template = habit_match
            .outcome
            .target_folder_template
            .unwrap_or_else(|| default_target_folder_template(category).to_string());
        let rename_template = habit_match
            .outcome
            .rename_template
            .unwrap_or_else(|| default_rename_template(category).to_string());

        return DeterministicClassification {
            category,
            confidence,
            confidence_band,
            routing_decision,
            category_candidates,
            evidence,
            fields: known.fields,
            target_folder_template,
            rename_template,
            rule_id: None,
            habit_id: Some(habit_match.habit_id),
            primary_source: EvidenceSource::LearnedHabit,
            validation_warnings: known.validation_warnings,
        };
    }

    // Layer 1A-3: KnownDocuments + deterministic fallback.
    let category = known.category;
    let confidence = known.confidence;
    let confidence_band = ConfidenceBand::from_confidence(confidence, category.is_sensitive());
    let routing_decision = if category == FileCategory::Other && confidence < 0.35 {
        RoutingDecision::LeaveUntouched
    } else if confidence_band == ConfidenceBand::High
        && known.is_strong_signature
        && !category.is_sensitive()
        && !input.extraction.mime_ext_mismatch
    {
        RoutingDecision::AutoApply
    } else {
        RoutingDecision::HoldForReview
    };

    let primary_source = known
        .evidence
        .first()
        .map(|e| e.source)
        .unwrap_or(EvidenceSource::FileMetadata);

    DeterministicClassification {
        category,
        confidence,
        confidence_band,
        routing_decision,
        category_candidates: known.category_candidates,
        evidence: known.evidence,
        fields: known.fields,
        target_folder_template: default_target_folder_template(category).to_string(),
        rename_template: default_rename_template(category).to_string(),
        rule_id: None,
        habit_id: None,
        primary_source,
        validation_warnings: known.validation_warnings,
    }
}

/// Evaluate a single candidate rule (e.g., from `test_rule_against_folder`), returning
/// `Some(DeterministicClassification)` only if the rule matches this file.
pub fn classify_with_single_rule(
    input: &ClassificationInput<'_>,
    rule: &Rule,
) -> Option<DeterministicClassification> {
    let known = analyze_known_document(input);
    let rule_match = evaluate_single_rule(rule, input, known.category)?;
    Some(build_rule_classification(known, rule_match))
}

fn build_rule_classification(
    known: KnownDocAnalysis,
    rule_match: RuleMatch,
) -> DeterministicClassification {
    let category = rule_match
        .rule
        .action
        .set_category
        .unwrap_or(known.category);
    let confidence = 1.0_f32;
    let confidence_band = ConfidenceBand::High;
    let routing_decision = if rule_match.rule.action.auto_apply {
        RoutingDecision::AutoApply
    } else {
        RoutingDecision::HoldForReview
    };

    let predicate_summary = rule_match
        .matched_predicates
        .iter()
        .map(|p| format!("{}({})", p.predicate, p.snippet))
        .collect::<Vec<_>>()
        .join(", ");

    let mut evidence = known.evidence;
    evidence.insert(
        0,
        EvidenceItem {
            source: EvidenceSource::UserRule,
            label: format!("User rule: {}", rule_match.rule.name),
            detail: format!(
                "Matched rule '{}' [{}]: {}",
                rule_match.rule.name, rule_match.rule.rule_id, predicate_summary
            ),
            weight: 1.0,
        },
    );

    let mut category_candidates = known.category_candidates;
    promote_category_candidate(&mut category_candidates, category, confidence);

    let target_folder_template = rule_match.rule.action.target_folder_template.clone();
    let rename_template = rule_match
        .rule
        .action
        .rename_template
        .clone()
        .unwrap_or_else(|| default_rename_template(category).to_string());

    DeterministicClassification {
        category,
        confidence,
        confidence_band,
        routing_decision,
        category_candidates,
        evidence,
        fields: known.fields,
        target_folder_template,
        rename_template,
        rule_id: Some(rule_match.rule.rule_id),
        habit_id: None,
        primary_source: EvidenceSource::UserRule,
        validation_warnings: known.validation_warnings,
    }
}

fn promote_category_candidate(
    candidates: &mut Vec<CategoryScore>,
    category: FileCategory,
    score: f32,
) {
    if let Some(existing) = candidates.iter_mut().find(|c| c.category == category) {
        existing.score = existing.score.max(score);
    } else {
        candidates.push(CategoryScore { category, score });
    }
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.category.as_db_str().cmp(b.category.as_db_str()))
    });
}

/// Default relative destination subfolder template per `FileCategory`.
pub fn default_target_folder_template(category: FileCategory) -> &'static str {
    yearly_target_folder_template(category).trim_end_matches("/{year}")
}

/// Only date-based categories have a year subfolder in the optional layout.
pub(crate) fn yearly_target_folder_template(category: FileCategory) -> &'static str {
    match category {
        FileCategory::Invoice => "Finance/Invoices/{year}",
        FileCategory::Receipt => "Finance/Receipts/{year}",
        FileCategory::BankStatement => "Finance/Bank Statements/{year}",
        FileCategory::TaxDocument => "Finance/Taxes/{year}",
        FileCategory::Contract => "Legal/Contracts",
        FileCategory::IdDocument => "Personal/ID Documents",
        FileCategory::Ticket => "Travel/Tickets/{year}",
        FileCategory::Resume => "Career/Resumes",
        FileCategory::StudyMaterial => "Study",
        FileCategory::Document => "Documents",
        FileCategory::Screenshot => "Images/Screenshots/{year}",
        FileCategory::Photo => "Images/Photos/{year}",
        FileCategory::Graphic => "Images/Graphics",
        FileCategory::Spreadsheet => "Documents/Spreadsheets",
        FileCategory::Presentation => "Documents/Presentations",
        FileCategory::Ebook => "Reading/Ebooks",
        FileCategory::Installer => "Software/Installers",
        FileCategory::Archive => "Archives",
        FileCategory::Audio => "Media/Audio",
        FileCategory::Video => "Media/Video",
        FileCategory::Code => "Code",
        FileCategory::Other => "",
    }
}

/// Default filename template per `FileCategory` (`PHASES.md` Goal 4).
pub fn default_rename_template(category: FileCategory) -> &'static str {
    match category {
        FileCategory::Invoice => "{date}_{vendor}_{doc_type}_{ref}.{ext}",
        FileCategory::Receipt => "{date}_{vendor}_{doc_type}_{ref}.{ext}",
        FileCategory::BankStatement => "{date}_{vendor}_{doc_type}.{ext}",
        FileCategory::TaxDocument => "{date}_{vendor}_{doc_type}_{subject}.{ext}",
        FileCategory::Contract => "{date}_{vendor}_{doc_type}_{subject}.{ext}",
        FileCategory::IdDocument => "{date}_{doc_type}_{subject}.{ext}",
        FileCategory::Ticket => "{date}_{vendor}_{doc_type}_{ref}.{ext}",
        FileCategory::Resume => "{date}_{subject}_{doc_type}.{ext}",
        FileCategory::StudyMaterial => "{date}_{subject}_{doc_type}.{ext}",
        FileCategory::Screenshot | FileCategory::Photo | FileCategory::Graphic => {
            "{date}_{doc_type}_{subject}.{ext}"
        }
        FileCategory::Spreadsheet => "{date}_{subject}.{ext}",
        FileCategory::Presentation => "{date}_{subject}.{ext}",
        FileCategory::Ebook => "{subject}.{ext}",
        FileCategory::Installer => "{original}.{ext}",
        FileCategory::Archive => "{date}_{original}.{ext}",
        FileCategory::Audio => "{original}.{ext}",
        FileCategory::Video => "{date}_{original}.{ext}",
        FileCategory::Code => "{original}.{ext}",
        FileCategory::Document => "{date}_{vendor}_{doc_type}_{subject}.{ext}",
        FileCategory::Other => "{original}.{ext}",
    }
}
