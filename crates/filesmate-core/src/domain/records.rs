use serde::{Deserialize, Serialize};

use crate::domain::ids::{BatchId, OperationId};
use crate::domain::proposal::{DecisionTrace, Proposal};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SafetyBlockReason {
    RootDirectoryNotWatchable {
        matched_root: String,
    },
    ProtectedOsSubtree {
        matched_subtree: String,
    },
    AppDataSubtree {
        matched_subtree: String,
    },
    InsideCodeProject {
        project_root: String,
        marker: String,
    },
    HiddenOrSystemFile,
    NotTopLevelLooseFile,
    SymlinkOrReparsePoint {
        detail: String,
    },
    CloudPlaceholderDehydrated,
    ActiveDownloadOrTempFile {
        pattern: String,
    },
    FileLockedOrUnsettled,
    ZeroByteNewFile,
    PathEscapesAuthorizedRoot,
    PathTooLong {
        length: usize,
        limit: usize,
    },
    InvalidUtf8Filename,
    NotRegularFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SafetyWarning {
    UncertainProjectMarker { path: String, marker: String },
    MetadataLossRiskCrossVolume { detail: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SafetyCheckResult {
    pub allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<SafetyBlockReason>,
    #[serde(default)]
    pub warnings: Vec<SafetyWarning>,
}

impl SafetyCheckResult {
    pub fn allow(warnings: Vec<SafetyWarning>) -> Self {
        Self {
            allowed: true,
            reason: None,
            warnings,
        }
    }

    pub fn block(reason: SafetyBlockReason, warnings: Vec<SafetyWarning>) -> Self {
        Self {
            allowed: false,
            reason: Some(reason),
            warnings,
        }
    }

    /// Returns `true` if any warning flags a standalone weak code-project marker
    /// (such as a lone `package.json` directly in Downloads/Desktop) that callers
    /// should hold for user review instead of auto-moving.
    pub fn has_uncertain_project_marker(&self) -> bool {
        self.warnings
            .iter()
            .any(|w| matches!(w, SafetyWarning::UncertainProjectMarker { .. }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WatchMode {
    #[serde(alias = "QueueOnly")]
    QueueOnly,
    #[serde(alias = "AutoApplyHighConfidence")]
    AutoApplyHighConfidence,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatchRecord {
    pub batch_id: BatchId,
    pub trigger_source: String,
    pub watched_root: String,
    pub status: String,
    pub total_ops: u32,
    pub committed_ops: u32,
    pub failed_ops: u32,
    pub review_ops: u32,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub undone_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatchSummary {
    pub batch_id: BatchId,
    pub trigger_source: String,
    pub watched_root: String,
    pub status: String,
    pub total_ops: u32,
    pub committed_ops: u32,
    pub failed_ops: u32,
    pub review_ops: u32,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub undone_at: Option<String>,
}

impl From<BatchRecord> for BatchSummary {
    fn from(value: BatchRecord) -> Self {
        Self {
            batch_id: value.batch_id,
            trigger_source: value.trigger_source,
            watched_root: value.watched_root,
            status: value.status,
            total_ops: value.total_ops,
            committed_ops: value.committed_ops,
            failed_ops: value.failed_ops,
            review_ops: value.review_ops,
            created_at: value.created_at,
            completed_at: value.completed_at,
            undone_at: value.undone_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub op_id: OperationId,
    pub batch_id: BatchId,
    pub seq_no: u32,
    pub op_kind: String,
    pub status: String,
    pub source_path: String,
    pub dest_path: String,
    pub restored_path: Option<String>,
    pub source_blake3: Option<String>,
    pub is_cross_device: bool,
    pub proposal: Proposal,
    pub decision_trace: DecisionTrace,
    pub conflict_reason: Option<String>,
    pub committed_at: Option<String>,
    pub undone_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UndoOptions {
    pub allow_modified: bool,
    pub on_source_conflict: SourceConflictPolicy,
}

impl Default for UndoOptions {
    fn default() -> Self {
        Self {
            allow_modified: false,
            on_source_conflict: SourceConflictPolicy::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum SourceConflictPolicy {
    #[default]
    Skip,
    RestoreWithSuffix,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UndoReport {
    pub batch_id: BatchId,
    pub restored: Vec<UndoRestoredItem>,
    pub removed_empty_dirs: Vec<String>,
    pub conflicts: Vec<UndoConflictItem>,
    pub failed: Vec<UndoFailedItem>,
    pub batch_final_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UndoRestoredItem {
    pub op_id: OperationId,
    pub from_dest_path: String,
    pub restored_to_path: String,
    pub used_suffix_fallback: bool,
    pub was_modified_since_move: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UndoConflictItem {
    pub op_id: OperationId,
    pub source_path: String,
    pub dest_path: String,
    pub conflict: UndoConflict,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UndoConflict {
    AlreadyUndone,
    DestinationMissing,
    DestinationIsSymlinkOrReparse,
    DestinationReplacedByDirectory,
    DestinationModified {
        expected_blake3: String,
        actual_blake3: String,
    },
    SourceOccupied {
        existing_path: String,
    },
    DirNotEmpty,
    DirNotCreatedByFilesMate,
    RequiresManualReview {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UndoFailedItem {
    pub op_id: OperationId,
    pub source_path: String,
    pub dest_path: String,
    pub error_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecoveredOpSummary {
    pub op_id: OperationId,
    pub batch_id: BatchId,
    pub op_kind: String,
    pub previous_status: String,
    pub final_status: String,
    pub conflict_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryReport {
    pub inspected_ops: u32,
    pub committed_ops: u32,
    pub undone_ops: u32,
    pub failed_ops: u32,
    pub undo_failed_ops: u32,
    pub manual_review_ops: u32,
    pub affected_batches: Vec<BatchId>,
    pub details: Vec<RecoveredOpSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrashAuditRecord {
    pub trash_id: String,
    pub original_path: String,
    pub blake3_hex: String,
    pub file_size: u64,
    pub cleanup_reason: String,
    pub trashed_at: String,
}
