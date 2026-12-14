pub mod deterministic;
pub mod habits;
pub mod known_docs;
pub mod rules;

pub use deterministic::{
    DeterministicClassification, classify_deterministic, classify_with_single_rule,
    default_rename_template, default_target_folder_template,
};
pub use habits::{
    HABIT_MIN_CONFIRMS, HABIT_MIN_CONSISTENCY, HabitKey, HabitMatch, HabitOutcome, HabitRecord,
    HabitStore, extract_filename_skeleton, lookup_habit_in_slice, normalize_ext_group,
    normalize_vendor_token,
};
pub use known_docs::{
    ClassificationInput, FieldMatch, KnownDocAnalysis, KnownDocFields, analyze_known_document,
    format_mtime_date, is_screenshot_software, is_valid_document_date,
};
pub use rules::{
    MatchedPredicate, RuleMatch, RuleStore, draft_to_preview_rule, evaluate_rules,
    evaluate_single_rule, sort_rules_canonically, validate_rename_template, validate_rule_draft,
    validate_target_folder_template,
};

#[cfg(feature = "onnx")]
pub mod calibration;
#[cfg(feature = "onnx")]
pub mod onnx_classifier;

pub fn classify_local(
    input: &ClassificationInput<'_>,
    rules: &[crate::domain::Rule],
    habits: &[HabitRecord],
) -> DeterministicClassification {
    let known = classify_deterministic(input, rules, habits);
    #[cfg(feature = "onnx")]
    let known = {
        let mut result = known;
        onnx_classifier::refine(input, &mut result);
        result
    };
    if input.extraction.metadata.contains_key("ocr_unavailable") {
        let mut known = known;
        known
            .validation_warnings
            .push("OCR unavailable. Check the original file before approving.".into());
        known.routing_decision = crate::domain::RoutingDecision::HoldForReview;
        return known;
    }
    if let Some(quality) = input.extraction.metadata.get("ocr_confidence") {
        let mut known = known;
        known.evidence.push(crate::domain::EvidenceItem {
            source: crate::domain::EvidenceSource::OcrText,
            label: "Local OCR".into(),
            detail: "Text recognized from a scanned page".into(),
            weight: quality.parse().unwrap_or_default(),
        });
        known.routing_decision = crate::domain::RoutingDecision::HoldForReview;
        return known;
    }
    known
}
