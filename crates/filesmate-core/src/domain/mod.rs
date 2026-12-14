pub mod error;
pub mod ids;
pub mod proposal;
pub mod records;

pub use error::{ApiError, ApiErrorCode, AppError};
pub use ids::{BatchId, EntryId, FileId, InvalidUuidV7Error, OperationId};
pub use proposal::{
    CalibrationFactor, CategoryScore, ConfidenceBand, DecisionTrace, EvidenceItem, EvidenceSource,
    ExtractedFieldSummary, FileCategory, ModelVersionRef, PracticeFolderResult, Proposal,
    RoutingDecision, Rule, RuleAction, RuleConditions, RuleDraft, RuleMatchMode,
    ScanFolderResponse, ScanStats, SkippedFile, TraceToken,
};
pub use records::{
    BatchRecord, BatchSummary, OperationRecord, RecoveredOpSummary, RecoveryReport,
    SafetyBlockReason, SafetyCheckResult, SafetyWarning, SourceConflictPolicy, TrashAuditRecord,
    UndoConflict, UndoConflictItem, UndoFailedItem, UndoOptions, UndoReport, UndoRestoredItem,
    WatchMode,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dto_camel_case_serialization_contract() {
        let trace = DecisionTrace::minimal(
            FileCategory::BankStatement,
            0.94,
            RoutingDecision::AutoApply,
            "{date}_{vendor}_{category}",
        );
        let proposal = Proposal {
            file_id: FileId::new(),
            source_path: "/tmp/a.pdf".into(),
            proposed_dest_path: "/tmp/2026-03-15_Bank.pdf".into(),
            category: FileCategory::BankStatement,
            confidence: 0.94,
            confidence_band: ConfidenceBand::from_confidence(0.94, true),
            routing_decision: RoutingDecision::AutoApply,
            decision_trace: trace,
            warnings: vec![SafetyWarning::UncertainProjectMarker {
                path: "/tmp/package.json".into(),
                marker: "package.json".into(),
            }],
            rule_id: None,
        };

        let val = serde_json::to_value(&proposal).expect("serialize proposal");
        assert!(val.get("fileId").is_some());
        assert!(val.get("sourcePath").is_some());
        assert!(val.get("proposedDestPath").is_some());
        assert_eq!(val["category"], "bankStatement");
        assert_eq!(val["confidenceBand"], "high");
        assert_eq!(val["routingDecision"], "autoApply");
        assert_eq!(val["warnings"][0]["kind"], "uncertainProjectMarker");

        let api_err: ApiError =
            AppError::UnsupportedFilesystem("no RENAME_NOREPLACE".into()).into();
        let err_val = serde_json::to_value(&api_err).expect("serialize ApiError");
        assert_eq!(err_val["code"], "UnsupportedFilesystem");

        let manual_err: ApiError = AppError::ManualReviewRequired("ambiguous".into()).into();
        let manual_val = serde_json::to_value(&manual_err).expect("serialize ManualReviewRequired");
        assert_eq!(manual_val["code"], "ManualReviewRequired");

        let conflict = UndoConflict::DestinationModified {
            expected_blake3: "a".repeat(64),
            actual_blake3: "b".repeat(64),
        };
        let conflict_val = serde_json::to_value(&conflict).expect("serialize UndoConflict");
        assert_eq!(conflict_val["kind"], "destinationModified");
        assert!(conflict_val.get("expectedBlake3").is_some());
        assert!(conflict_val.get("actualBlake3").is_some());
    }

    #[test]
    fn uuidv7_ids_roundtrip_as_hyphenated_strings() {
        let id = BatchId::new();
        let json = serde_json::to_string(&id).expect("serialize");
        let parsed: BatchId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(id, parsed);
        assert_eq!(id.as_uuid().get_version_num(), 7);
    }

    #[test]
    fn uuidv7_ids_reject_non_v7_and_nil_uuids() {
        let nil = uuid::Uuid::nil();
        assert!(matches!(
            BatchId::from_uuid(nil),
            Err(InvalidUuidV7Error::NotVersion7 { version: 0, .. })
        ));
        assert!(BatchId::try_from(nil).is_err());
        assert!(nil.hyphenated().to_string().parse::<OperationId>().is_err());

        // RFC 4122 UUIDv4 sample (version nibble = 4)
        let v4_str = "550e8400-e29b-41d4-a716-446655440000";
        assert!(matches!(
            v4_str.parse::<FileId>(),
            Err(InvalidUuidV7Error::NotVersion7 { version: 4, .. })
        ));
        let v4_json = format!("\"{v4_str}\"");
        assert!(serde_json::from_str::<EntryId>(&v4_json).is_err());

        // Version 7 nibble with non-RFC4122/9562 variant nibble (0x00 NCS / 0xC0 Microsoft / 0xE0 Future)
        let bad_variant = "0195c8c0-0000-7000-0000-000000000001";
        assert!(matches!(
            bad_variant.parse::<OperationId>(),
            Err(InvalidUuidV7Error::InvalidVariant { .. })
        ));
        let bad_ms_variant = "0195c8c0-0000-7000-c000-000000000001";
        assert!(matches!(
            bad_ms_variant.parse::<BatchId>(),
            Err(InvalidUuidV7Error::InvalidVariant { .. })
        ));

        // Malformed syntax
        assert!(matches!(
            "not-a-uuid".parse::<BatchId>(),
            Err(InvalidUuidV7Error::InvalidSyntax { .. })
        ));
    }
}
