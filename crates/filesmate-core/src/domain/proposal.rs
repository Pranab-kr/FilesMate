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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleConditions {
    #[serde(default)]
    pub ext_in: Vec<String>,
    pub filename_glob: Option<String>,
    pub filename_regex: Option<String>,
    #[serde(default)]
    pub origin_host_suffix: Vec<String>,
    #[serde(default)]
    pub text_contains_any: Vec<String>,
    pub category_is: Option<FileCategory>,
    pub min_size_bytes: Option<u64>,
    pub max_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleAction {
    pub target_folder_template: String,
    pub rename_template: Option<String>,
    pub auto_apply: bool,
}
