use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::ids::FileId;
use crate::domain::records::SafetyWarning;

/// Canonical 22-class file category taxonomy (AI_PIPELINE.md §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileCategory {
    // Finance, Legal & Personal Documents
    Invoice,
    Receipt,
    BankStatement,
    TaxDocument,
    Contract,
    IdDocument,
    Ticket,
    Resume,
    StudyMaterial,
    Document,
    // Visual Assets
    Screenshot,
    Photo,
    Graphic,
    // Productivity & Reading
    Spreadsheet,
    Presentation,
    Ebook,
    // Software, Archives & Media
    Installer,
    Archive,
    Audio,
    Video,
    Code,
    // Fallback
    Other,
}

impl FileCategory {
    pub const COUNT: usize = 22;

    /// High-sensitivity categories require stricter auto-apply confidence (>= 0.92).
    pub fn is_sensitive(self) -> bool {
        matches!(
            self,
            Self::IdDocument | Self::TaxDocument | Self::BankStatement | Self::Contract
        )
    }

    /// Lowercase snake_case persistence representation for SQLite columns.
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Invoice => "invoice",
            Self::Receipt => "receipt",
            Self::BankStatement => "bank_statement",
            Self::TaxDocument => "tax_document",
            Self::Contract => "contract",
            Self::IdDocument => "id_document",
            Self::Ticket => "ticket",
            Self::Resume => "resume",
            Self::StudyMaterial => "study_material",
            Self::Document => "document",
            Self::Screenshot => "screenshot",
            Self::Photo => "photo",
            Self::Graphic => "graphic",
            Self::Spreadsheet => "spreadsheet",
            Self::Presentation => "presentation",
            Self::Ebook => "ebook",
            Self::Installer => "installer",
            Self::Archive => "archive",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Code => "code",
            Self::Other => "other",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "invoice" => Some(Self::Invoice),
            "receipt" => Some(Self::Receipt),
            "bank_statement" => Some(Self::BankStatement),
            "tax_document" => Some(Self::TaxDocument),
            "contract" => Some(Self::Contract),
            "id_document" => Some(Self::IdDocument),
            "ticket" => Some(Self::Ticket),
            "resume" => Some(Self::Resume),
            "study_material" => Some(Self::StudyMaterial),
            "document" => Some(Self::Document),
            "screenshot" => Some(Self::Screenshot),
            "photo" => Some(Self::Photo),
            "graphic" => Some(Self::Graphic),
            "spreadsheet" => Some(Self::Spreadsheet),
            "presentation" => Some(Self::Presentation),
            "ebook" => Some(Self::Ebook),
            "installer" => Some(Self::Installer),
            "archive" => Some(Self::Archive),
            "audio" => Some(Self::Audio),
            "video" => Some(Self::Video),
            "code" => Some(Self::Code),
            "other" => Some(Self::Other),
            _ => None,
        }
    }

    /// Clean human-readable token label used by `NameBuilder` `{doc_type}` / `{category}`.
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Invoice => "Invoice",
            Self::Receipt => "Receipt",
            Self::BankStatement => "BankStatement",
            Self::TaxDocument => "TaxDocument",
            Self::Contract => "Contract",
            Self::IdDocument => "IdDocument",
            Self::Ticket => "Ticket",
            Self::Resume => "Resume",
            Self::StudyMaterial => "StudyMaterial",
            Self::Document => "Document",
            Self::Screenshot => "Screenshot",
            Self::Photo => "Photo",
            Self::Graphic => "Graphic",
            Self::Spreadsheet => "Spreadsheet",
            Self::Presentation => "Presentation",
            Self::Ebook => "Ebook",
            Self::Installer => "Installer",
            Self::Archive => "Archive",
            Self::Audio => "Audio",
            Self::Video => "Video",
            Self::Code => "Code",
            Self::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfidenceBand {
    High,
    Medium,
    Low,
}

impl ConfidenceBand {
    pub fn from_confidence(confidence: f32, is_sensitive: bool) -> Self {
        let high_threshold = if is_sensitive { 0.92 } else { 0.85 };
        if confidence >= high_threshold {
            Self::High
        } else if confidence >= 0.55 {
            Self::Medium
        } else {
            Self::Low
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoutingDecision {
    AutoApply,
    HoldForReview,
    LeaveUntouched,
    BlockedSafety,
}

impl RoutingDecision {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::AutoApply => "auto_apply",
            Self::HoldForReview => "hold_for_review",
            Self::LeaveUntouched => "leave_untouched",
            Self::BlockedSafety => "blocked_safety",
        }
    }

    pub fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "auto_apply" => Some(Self::AutoApply),
            "hold_for_review" => Some(Self::HoldForReview),
            "leave_untouched" => Some(Self::LeaveUntouched),
            "blocked_safety" => Some(Self::BlockedSafety),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EvidenceSource {
    UserRule,
    LearnedHabit,
    KnownDocumentPattern,
    DownloadOrigin,
    OnnxClassifier,
    OcrText,
    SemanticNeighbor,
    LocalLlm,
    FileMetadata,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceItem {
    pub source: EvidenceSource,
    pub label: String,
    pub detail: String,
    pub weight: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationFactor {
    pub feature: String,
    pub impact: f32,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceToken {
    pub token_name: String,
    pub raw_value: String,
    pub rendered_value: String,
    pub source: EvidenceSource,
    pub matched_snippet: Option<String>,
    pub rule_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedFieldSummary {
    pub vendor_or_sender: Option<String>,
    pub document_date: Option<String>,
    pub reference_id: Option<String>,
    pub amount_currency: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelVersionRef {
    pub pack_id: String,
    pub version: String,
    pub backend: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryScore {
    pub category: FileCategory,
    pub score: f32,
}

/// Immutable explainability snapshot persisted in `journal_ops.reason_json`
/// and `entries.reason_json` (AI_PIPELINE.md §7.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionTrace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_blake3: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_stamp: Option<String>,
    /// Organize-only previews must keep the name even if a collision appears at commit.
    #[serde(default)]
    pub preserve_filename: bool,
    pub trace_version: u32,
    pub pipeline_tiers_used: Vec<u8>,
    pub model_versions: Vec<ModelVersionRef>,
    pub selected_category: FileCategory,
    pub category_candidates: Vec<CategoryScore>,
    pub calibrated_confidence: f32,
    pub routing_decision: RoutingDecision,
    pub evidence: Vec<EvidenceItem>,
    pub calibration_factors: Vec<CalibrationFactor>,
    pub extracted_fields: ExtractedFieldSummary,
    pub naming_template: String,
    pub tokens: Vec<TraceToken>,
    pub sanitization_notes: Vec<String>,
    pub validation_warnings: Vec<String>,
    pub total_elapsed_ms: u32,
}

impl DecisionTrace {
    pub fn minimal(
        selected_category: FileCategory,
        calibrated_confidence: f32,
        routing_decision: RoutingDecision,
        naming_template: impl Into<String>,
    ) -> Self {
        Self {
            preview_blake3: None,
            preview_stamp: None,
            preserve_filename: false,
            trace_version: 1,
            pipeline_tiers_used: vec![0],
            model_versions: Vec::new(),
            selected_category,
            category_candidates: vec![CategoryScore {
                category: selected_category,
                score: calibrated_confidence,
            }],
            calibrated_confidence,
            routing_decision,
            evidence: Vec::new(),
            calibration_factors: Vec::new(),
            extracted_fields: ExtractedFieldSummary::default(),
            naming_template: naming_template.into(),
            tokens: Vec::new(),
            sanitization_notes: Vec::new(),
            validation_warnings: Vec::new(),
            total_elapsed_ms: 0,
        }
    }
}

/// Canonical organization proposal DTO (never `ProposedMove`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Proposal {
    pub file_id: FileId,
    pub source_path: String,
    pub proposed_dest_path: String,
    pub category: FileCategory,
    pub confidence: f32,
    pub confidence_band: ConfidenceBand,
    pub routing_decision: RoutingDecision,
    pub decision_trace: DecisionTrace,
    #[serde(default)]
    pub warnings: Vec<SafetyWarning>,
    pub rule_id: Option<String>,
}

/// Boolean combinator mode across populated predicates in a `RuleConditions` block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleMatchMode {
    /// All populated predicates must match (logical AND, default).
    #[default]
    All,
    /// At least one populated predicate must match (logical OR).
    Any,
}

fn default_true() -> bool {
    true
}

/// Deterministic user rule persisted canonically in `rules.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub rule_id: String,
    pub name: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub priority: i32,
    pub conditions: RuleConditions,
    pub action: RuleAction,
    pub created_at: String,
    pub updated_at: String,
}

/// Unsaved or edited rule payload accepted by `upsert_rule` and `test_rule_against_folder`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleDraft {
    #[serde(default)]
    pub rule_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: Option<i32>,
    pub conditions: RuleConditions,
    pub action: RuleAction,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleConditions {
    #[serde(default)]
    pub match_mode: RuleMatchMode,
    #[serde(default)]
    pub ext_in: Vec<String>,
    pub filename_glob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_glob: Option<String>,
    pub filename_regex: Option<String>,
    #[serde(default)]
    pub origin_host_suffix: Vec<String>,
    #[serde(default)]
    pub text_contains_any: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_contains_all: Vec<String>,
    pub category_is: Option<FileCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_over: Option<String>,
    pub min_size_bytes: Option<u64>,
    pub max_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata_equals: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata_contains: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub all_of: Vec<RuleConditions>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_of: Vec<RuleConditions>,
}

impl RuleConditions {
    /// Returns `true` when no match predicates or nested condition groups are populated.
    pub fn is_empty(&self) -> bool {
        self.ext_in.is_empty()
            && self
                .filename_glob
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .path_glob
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self
                .filename_regex
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && self.origin_host_suffix.is_empty()
            && self.text_contains_any.is_empty()
            && self.text_contains_all.is_empty()
            && self.category_is.is_none()
            && self.amount_over.is_none()
            && self.min_size_bytes.is_none()
            && self.max_size_bytes.is_none()
            && self.metadata_equals.is_empty()
            && self.metadata_contains.is_empty()
            && self.all_of.is_empty()
            && self.any_of.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAction {
    pub target_folder_template: String,
    pub rename_template: Option<String>,
    pub auto_apply: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_category: Option<FileCategory>,
}

/// File skipped during a dry-run folder scan with a human-readable safety or extraction reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

/// Summary statistics for a dry-run folder scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStats {
    pub total_scanned: u32,
    pub proposed: u32,
    pub skipped: u32,
    pub elapsed_ms: u64,
}

/// Canonical `scan_folder` response payload (`ARCHITECTURE.md` §3.2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanFolderResponse {
    pub scan_id: String,
    pub proposals: Vec<Proposal>,
    pub skipped: Vec<SkippedFile>,
    pub stats: ScanStats,
}

/// Canonical `create_practice_folder` response payload (`ARCHITECTURE.md` §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PracticeFolderResult {
    pub folder_path: String,
    pub created_files: Vec<String>,
}
