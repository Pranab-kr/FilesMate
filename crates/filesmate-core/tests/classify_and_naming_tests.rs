mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use filesmate_core::classify::{
    ClassificationInput, HABIT_MIN_CONFIRMS, HabitKey, HabitOutcome, HabitStore, RuleStore,
    analyze_known_document, classify_deterministic, extract_filename_skeleton,
};
use filesmate_core::domain::{
    AppError, EvidenceSource, FileCategory, RoutingDecision, RuleAction, RuleConditions, RuleDraft,
    RuleMatchMode,
};
use filesmate_core::extract::protocol::ExtractionResult;
use filesmate_core::naming::{
    CaseStyle, CollisionTracker, DelimiterStyle, NameBuildContext, NameBuilder, NamingStyle,
};
use filesmate_core::safety::PathCapMode;

use common::TestSandbox;

fn make_extraction(text: &str, meta: &[(&str, &str)], mime_ext_mismatch: bool) -> ExtractionResult {
    let mut metadata = BTreeMap::new();
    for (k, v) in meta {
        metadata.insert((*k).to_string(), (*v).to_string());
    }
    ExtractionResult {
        text: text.to_string(),
        metadata,
        mime_ext_mismatch,
        ..ExtractionResult::default()
    }
}

#[test]
fn image_names_use_capture_date_and_skip_opaque_stems() {
    let sb = TestSandbox::new();
    let mut collisions = CollisionTracker::new();
    let mut suggest = |name: &str, ex: &ExtractionResult| {
        let path = sb.downloads.join(name);
        let c = classify_deterministic(
            &ClassificationInput::from_extraction(&path, None, 45000, None, ex),
            &[],
            &[],
        );
        NameBuilder::default()
            .build_destination(
                &NameBuildContext {
                    source_path: &path,
                    destination_root: &sb.downloads,
                    category: c.category,
                    fields: &c.fields,
                    mtime_ns: None,
                    target_folder_template: "",
                    rename_template: &c.rename_template,
                    rule_id: None,
                    habit_id: None,
                    primary_source: c.primary_source,
                    batch_index: 0,
                },
                &mut collisions,
            )
            .unwrap()
    };
    let shot = make_extraction(
        "Project Dashboard\n2024-02-05",
        &[("ocr_confidence", "0.96")],
        false,
    );
    let first = suggest("Screenshot 2025-11-27 183944.png", &shot);
    assert_eq!(
        first.filename,
        "2025-11-27_Screenshot_Project_Dashboard.png"
    );
    assert!(
        first
            .tokens
            .iter()
            .any(|t| t.source == EvidenceSource::OcrText)
    );
    let other = make_extraction(
        "Password reset code 123456",
        &[("ocr_confidence", "0.99")],
        false,
    );
    assert_eq!(
        suggest("Screenshot 2025-11-27 184854.png", &other).filename,
        "2025-11-27_Screenshot.png"
    );
    let mut photo = make_extraction("", &[], false);
    photo.image = Some(filesmate_worker_api::ImageMeta {
        width: 1920,
        height: 1080,
        ..Default::default()
    });
    assert_eq!(
        suggest("HZZ7NedaQAAvcfB.jpg", &photo).filename,
        "Photo_1920x1080.jpg"
    );
    assert_eq!(
        suggest("Garden Walk.jpg", &photo).filename,
        "Photo_Garden_Walk.jpg"
    );
    let exif = make_extraction(
        "",
        &[
            ("datetime_original", "2025-09-23T06:17:58"),
            ("model", "EOS R6"),
        ],
        false,
    );
    assert_eq!(
        suggest("IMG_4567.jpg", &exif).filename,
        "2025-09-23_Photo.jpg"
    );
    assert_eq!(
        suggest("2025-09-23_06-17-58_Photo_EOS_R6_Garden.jpg", &exif).filename,
        "2025-09-23_Photo_Garden.jpg"
    );
    assert_eq!(
        suggest("IMG_4568.jpg", &exif).filename,
        "2025-09-23_Photo (2).jpg"
    );
    let weak = make_extraction("Shopping List", &[("ocr_confidence", "0.42")], false);
    assert_eq!(
        suggest("Screenshot_20251127_250712.png", &weak).filename,
        "2025-11-27_Screenshot (2).png"
    );
    let garden = analyze_known_document(&ClassificationInput::from_extraction(
        Path::new("Garden Walk.jpg"),
        None,
        45000,
        None,
        &photo,
    ));
    assert!(
        garden.fields.vendor_or_sender.is_none(),
        "Don't repeat Garden as a vendor in direct rename previews"
    );
}

#[test]
fn rule_store_atomic_persistence_crud_ordering_and_validation() {
    let sb = TestSandbox::new();
    let store = RuleStore::new(sb.app_paths.rules_path());

    assert!(store.list_rules().unwrap().is_empty());

    // 1. Upsert two rules and confirm atomic canonical persistence + reload.
    let r1 = store
        .upsert_rule(RuleDraft {
            rule_id: None,
            name: "Stripe Invoices".to_string(),
            description: Some("Organize Stripe billing PDFs".to_string()),
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec![".PDF".to_string()],
                origin_host_suffix: vec!["stripe.com".to_string()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Finance/Stripe/{year}".to_string(),
                rename_template: Some("{date}_{vendor}_{ref}.{ext}".to_string()),
                auto_apply: true,
                set_category: Some(FileCategory::Invoice),
            },
        })
        .expect("upsert rule 1");
    assert_eq!(r1.priority, 0);
    assert_eq!(r1.conditions.ext_in, vec!["pdf".to_string()]);

    let r2 = store
        .upsert_rule(RuleDraft {
            rule_id: None,
            name: "General PDFs".to_string(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".to_string()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Documents/PDF".to_string(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        })
        .expect("upsert rule 2");
    assert_eq!(r2.priority, 1);

    // Reload via fresh store instance and verify canonical schemaVersion envelope & zero temp files.
    let raw = fs::read_to_string(sb.app_paths.rules_path()).expect("read rules.json");
    let json: serde_json::Value = serde_json::from_str(&raw).expect("parse rules.json");
    assert_eq!(json["schemaVersion"], 1);
    assert_eq!(json["rules"].as_array().unwrap().len(), 2);

    let leftover_tmps: Vec<_> = fs::read_dir(&sb.app_paths.config_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "atomic rules persistence must not leave .tmp files behind"
    );

    let reloaded = RuleStore::new(sb.app_paths.rules_path())
        .list_rules()
        .unwrap();
    assert_eq!(reloaded.len(), 2);
    assert_eq!(reloaded[0].rule_id, r1.rule_id);
    assert_eq!(reloaded[1].rule_id, r2.rule_id);

    // 2. Priority evaluation: r1 wins over r2 before reorder, r2 wins after reorder!
    let ext = make_extraction(
        "Invoice INV-9001 Amount Due: USD 50.00",
        &[("origin_host", "billing.stripe.com")],
        false,
    );
    let sample_path = sb.workspace.join("stripe_bill.pdf");
    let input = ClassificationInput::from_extraction(
        &sample_path,
        Some("stripe_bill.pdf"),
        4096,
        None,
        &ext,
    );
    let c_before = classify_deterministic(&input, &reloaded, &[]);
    assert_eq!(c_before.rule_id.as_deref(), Some(r1.rule_id.as_str()));

    let reordered = store
        .reorder_rules(&[r2.rule_id.clone(), r1.rule_id.clone()])
        .expect("reorder rules");
    assert_eq!(reordered[0].rule_id, r2.rule_id);
    assert_eq!(reordered[0].priority, 0);
    assert_eq!(reordered[1].rule_id, r1.rule_id);
    assert_eq!(reordered[1].priority, 1);

    let c_after = classify_deterministic(&input, &reordered, &[]);
    assert_eq!(c_after.rule_id.as_deref(), Some(r2.rule_id.as_str()));

    // 3. Reorder rejects duplicate, unknown, or missing IDs fail-closed.
    assert!(matches!(
        store.reorder_rules(std::slice::from_ref(&r1.rule_id)),
        Err(AppError::ValidationError(_))
    ));
    assert!(matches!(
        store.reorder_rules(&[r1.rule_id.clone(), r1.rule_id.clone()]),
        Err(AppError::ValidationError(_))
    ));
    assert!(matches!(
        store.reorder_rules(&[r1.rule_id.clone(), "nonexistent".to_string()]),
        Err(AppError::ValidationError(_))
    ));

    // 4. Delete rule & verify remaining priority compacts cleanly.
    assert!(store.delete_rule(&r2.rule_id).unwrap());
    assert!(!store.delete_rule(&r2.rule_id).unwrap());
    let after_del = store.list_rules().unwrap();
    assert_eq!(after_del.len(), 1);
    assert_eq!(after_del[0].rule_id, r1.rule_id);
    assert_eq!(after_del[0].priority, 0);

    // 5. Security & input validation checks on RuleDraft.
    let invalid_drafts = [
        // Empty conditions
        RuleDraft {
            rule_id: None,
            name: "No conditions".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions::default(),
            action: RuleAction {
                target_folder_template: "Docs".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // Traversal in targetFolderTemplate
        RuleDraft {
            rule_id: None,
            name: "Traversal".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "../Escape".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // Absolute path in targetFolderTemplate
        RuleDraft {
            rule_id: None,
            name: "Absolute Target".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "/etc/evil".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // Hidden dot-directory in targetFolderTemplate
        RuleDraft {
            rule_id: None,
            name: "Hidden Target".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Docs/.hidden".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // Windows reserved device name in targetFolderTemplate
        RuleDraft {
            rule_id: None,
            name: "Reserved Target".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Finance/CON".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // Path separator in renameTemplate
        RuleDraft {
            rule_id: None,
            name: "Slash Rename".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Docs".into(),
                rename_template: Some("sub/{original}.{ext}".into()),
                auto_apply: false,
                set_category: None,
            },
        },
        // Invalid regex
        RuleDraft {
            rule_id: None,
            name: "Bad Regex".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                filename_regex: Some("[unclosed(".into()),
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Docs".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
        // min > max size
        RuleDraft {
            rule_id: None,
            name: "Bad Size".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                min_size_bytes: Some(500),
                max_size_bytes: Some(100),
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Docs".into(),
                rename_template: None,
                auto_apply: false,
                set_category: None,
            },
        },
    ];

    for bad in invalid_drafts {
        let name = bad.name.clone();
        assert!(
            matches!(store.upsert_rule(bad), Err(AppError::ValidationError(_))),
            "invalid rule '{name}' must be rejected with ValidationError"
        );
    }
}

#[test]
fn rules_engine_supports_and_or_metadata_path_size_and_origin_boundary() {
    let sb = TestSandbox::new();
    let store = RuleStore::new(sb.app_paths.rules_path());

    // Complex nested rule: (ext == jpg AND metadata make == Canon) OR (origin suffix stripe.com AND size >= 100)
    let rule = store
        .upsert_rule(RuleDraft {
            rule_id: None,
            name: "Canon OR Stripe".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                match_mode: RuleMatchMode::Any,
                all_of: vec![],
                any_of: vec![
                    RuleConditions {
                        ext_in: vec!["jpg".into()],
                        metadata_equals: BTreeMap::from([("make".into(), "canon".into())]),
                        ..Default::default()
                    },
                    RuleConditions {
                        origin_host_suffix: vec!["stripe.com".into()],
                        min_size_bytes: Some(100),
                        max_size_bytes: Some(10_000),
                        path_glob: Some("inbox/*.pdf".into()),
                        text_contains_all: vec!["invoice".into(), "usd".into()],
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Matched".into(),
                rename_template: Some("{date}_{original}.{ext}".into()),
                auto_apply: false,
                set_category: None,
            },
        })
        .unwrap();

    // Branch 1 matches Canon JPEG
    let canon_ext = make_extraction("", &[("make", "Canon"), ("model", "EOS R6")], false);
    let p1 = sb.workspace.join("IMG_1.jpg");
    let c1 = classify_deterministic(
        &ClassificationInput::from_extraction(&p1, Some("IMG_1.jpg"), 500, None, &canon_ext),
        std::slice::from_ref(&rule),
        &[],
    );
    assert_eq!(c1.rule_id.as_deref(), Some(rule.rule_id.as_str()));

    // Branch 2 matches billing.stripe.com under inbox/*.pdf
    let stripe_ext = make_extraction(
        "Tax Invoice Total: USD 99.00",
        &[("origin_host", "billing.stripe.com")],
        false,
    );
    let p2 = sb.workspace.join("inbox").join("bill.pdf");
    let c2 = classify_deterministic(
        &ClassificationInput::from_extraction(&p2, Some("inbox/bill.pdf"), 500, None, &stripe_ext),
        std::slice::from_ref(&rule),
        &[],
    );
    assert_eq!(c2.rule_id.as_deref(), Some(rule.rule_id.as_str()));

    // Spoofed origin host `notstripe.com` MUST NOT match suffix `stripe.com`!
    let spoof_ext = make_extraction(
        "Tax Invoice Total: USD 99.00",
        &[("origin_host", "notstripe.com")],
        false,
    );
    let c3 = classify_deterministic(
        &ClassificationInput::from_extraction(&p2, Some("inbox/bill.pdf"), 500, None, &spoof_ext),
        &[rule],
        &[],
    );
    assert!(
        c3.rule_id.is_none(),
        "notstripe.com must NOT match originHostSuffix stripe.com"
    );
}

#[test]
fn learned_habits_enforce_threshold_consistency_and_precedence() {
    let sb = TestSandbox::new();
    let store = HabitStore::new(sb.app_paths.habits_path());

    assert_eq!(
        extract_filename_skeleton("Statement_2026_03_0042.pdf").as_deref(),
        Some("statement_#")
    );

    let key = HabitKey::FilenameSkeletonExt {
        skeleton: "lab_report_#".into(),
        ext_group: "pdf".into(),
    };
    let study_outcome = HabitOutcome {
        category: FileCategory::StudyMaterial,
        target_folder_template: Some("University/Labs".into()),
        rename_template: Some("{date}_Lab_{original}.{ext}".into()),
    };

    // 1 and 2 confirmations -> NOT active yet (prevents single-example overfitting).
    for i in 1..HABIT_MIN_CONFIRMS {
        let rec = store
            .record_feedback(key.clone(), study_outcome.clone())
            .unwrap();
        assert_eq!(rec.confirm_count, i);
        assert!(!rec.is_active());
    }
    assert!(
        store
            .lookup(None, None, "lab_report_2026_05.pdf", Some("pdf"))
            .unwrap()
            .is_none()
    );

    // 3rd consistent confirmation -> ACTIVE (3/3 = 100% >= 85%).
    let rec3 = store
        .record_feedback(key.clone(), study_outcome.clone())
        .unwrap();
    assert!(rec3.is_active());
    let matched = store
        .lookup(None, None, "lab_report_2026_05.pdf", Some("pdf"))
        .unwrap()
        .expect("habit must activate at 3 consistent confirmations");
    assert_eq!(matched.outcome.category, FileCategory::StudyMaterial);

    // Verify deterministic classifier uses the active Learned Habit!
    let habits = store.list_habits().unwrap();
    let ext = make_extraction("Neutral text without keywords", &[], false);
    let path = sb.workspace.join("lab_report_2026_05.pdf");
    let input = ClassificationInput::from_extraction(
        &path,
        Some("lab_report_2026_05.pdf"),
        1024,
        None,
        &ext,
    );
    let classified = classify_deterministic(&input, &[], &habits);
    assert_eq!(classified.category, FileCategory::StudyMaterial);
    assert_eq!(classified.primary_source, EvidenceSource::LearnedHabit);
    assert_eq!(classified.target_folder_template, "University/Labs");
    assert!(classified.habit_id.is_some());

    // Conflicting override drops consistency to 3/4 = 75% (< 85%) -> deactivates!
    let other_outcome = HabitOutcome {
        category: FileCategory::Document,
        target_folder_template: None,
        rename_template: None,
    };
    let rec4 = store.record_feedback(key, other_outcome).unwrap();
    assert_eq!(rec4.total_count, 4);
    assert!(!rec4.is_active());
    assert!(
        store
            .lookup(None, None, "lab_report_2026_05.pdf", Some("pdf"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn known_documents_extracts_dates_vendors_refs_currencies_and_enforces_sensitivity() {
    let p_inv = Path::new("/tmp/raw_scan.pdf");
    let ext_inv = make_extraction(
        "Acme Cloud Services\nTAX INVOICE\nInvoice Number: INV-2026-0412\nInvoice Date: March 15, 2026\nAmount Due: USD 249.00",
        &[],
        false,
    );
    let inv = analyze_known_document(&ClassificationInput::from_extraction(
        p_inv,
        Some("raw_scan.pdf"),
        2048,
        None,
        &ext_inv,
    ));
    assert_eq!(inv.category, FileCategory::Invoice);
    assert_eq!(
        inv.fields.document_date.as_ref().map(|f| f.value.as_str()),
        Some("2026-03-15")
    );
    assert_eq!(
        inv.fields
            .vendor_or_sender
            .as_ref()
            .map(|f| f.value.as_str()),
        Some("Acme Cloud Services")
    );
    assert_eq!(
        inv.fields.reference_id.as_ref().map(|f| f.value.as_str()),
        Some("INV-2026-0412")
    );
    assert_eq!(
        inv.fields
            .amount_currency
            .as_ref()
            .map(|f| f.value.as_str()),
        Some("USD 249.00")
    );
    assert_eq!(inv.fields.currency_code.as_deref(), Some("USD"));

    // Sensitive ID document with ICAO MRZ MUST route to HoldForReview in deterministic pipeline.
    let ext_id = make_extraction(
        "PASSPORT\nDate of Birth: 1992-05-10\nP<USADOE<<JANE<<<<<<<<<<<<<<<<<<<<<<<<<<",
        &[],
        false,
    );
    let p_id = Path::new("/tmp/scan_id.pdf");
    let id_cls = classify_deterministic(
        &ClassificationInput::from_extraction(p_id, Some("scan_id.pdf"), 1024, None, &ext_id),
        &[],
        &[],
    );
    assert_eq!(id_cls.category, FileCategory::IdDocument);
    assert!(id_cls.category.is_sensitive());
    assert_eq!(id_cls.routing_decision, RoutingDecision::HoldForReview);

    // Camera EXIF photo vs Screenshot EXIF software vs Installer
    let ext_photo = make_extraction(
        "",
        &[
            ("make", "Canon"),
            ("model", "EOS R6"),
            ("datetime_original", "2026:03:12 16:45:00"),
        ],
        false,
    );
    let photo = analyze_known_document(&ClassificationInput::from_extraction(
        Path::new("/tmp/IMG_4821.jpg"),
        Some("IMG_4821.jpg"),
        500_000,
        None,
        &ext_photo,
    ));
    assert_eq!(photo.category, FileCategory::Photo);
    assert_eq!(
        photo
            .fields
            .document_date
            .as_ref()
            .map(|f| f.value.as_str()),
        Some("2026-03-12")
    );
    assert_eq!(
        photo.fields.camera.as_ref().map(|f| f.value.as_str()),
        Some("Canon EOS R6")
    );

    let ext_shot = make_extraction("", &[("software", "Snipping Tool")], false);
    let shot = analyze_known_document(&ClassificationInput::from_extraction(
        Path::new("/tmp/capture.png"),
        Some("capture.png"),
        120_000,
        None,
        &ext_shot,
    ));
    assert_eq!(shot.category, FileCategory::Screenshot);

    let ext_inst = make_extraction("", &[], false);
    let inst = analyze_known_document(&ClassificationInput::from_extraction(
        Path::new("/tmp/FilesMate-Setup-1.0.exe"),
        Some("FilesMate-Setup-1.0.exe"),
        12_000_000,
        None,
        &ext_inst,
    ));
    assert_eq!(inst.category, FileCategory::Installer);

    // MIME mismatch penalizes confidence & adds warning -> never AutoApply.
    let ext_mismatch = make_extraction(
        "Acme Cloud Services\nTAX INVOICE\nInvoice Number: INV-2026-0412\nAmount Due: USD 249.00",
        &[],
        true,
    );
    let mismatch_cls = classify_deterministic(
        &ClassificationInput::from_extraction(
            p_inv,
            Some("raw_scan.pdf"),
            2048,
            None,
            &ext_mismatch,
        ),
        &[],
        &[],
    );
    assert!(!mismatch_cls.validation_warnings.is_empty());
    assert_eq!(
        mismatch_cls.routing_decision,
        RoutingDecision::HoldForReview
    );
}

#[test]
fn name_builder_handles_styles_sanitization_batch_collisions_and_100pct_trace_tokens() {
    let sb = TestSandbox::new();
    let src1 = sb.workspace.join("scan_a.pdf");
    let src2 = sb.workspace.join("scan_b.pdf");
    let src3 = sb.workspace.join("README");
    fs::write(&src1, b"one").unwrap();
    fs::write(&src2, b"two").unwrap();
    fs::write(&src3, b"extensionless").unwrap();

    let ext = make_extraction(
        "Acme Cloud\nTAX INVOICE\nInvoice Number: INV-2026-0412\nInvoice Date: 2026-03-15\nAmount Due: USD 249.00",
        &[],
        false,
    );
    let c1 = classify_deterministic(
        &ClassificationInput::from_extraction(&src1, Some("scan_a.pdf"), 3, None, &ext),
        &[],
        &[],
    );

    let builder = NameBuilder::new(NamingStyle {
        case_style: CaseStyle::KebabCase,
        delimiter: DelimiterStyle::Hyphen,
        max_filename_bytes: 180,
        path_cap_mode: PathCapMode::CurrentOs,
    });
    let mut collisions = CollisionTracker::new();

    // Two identical-rendering files in the same batch MUST NOT collide!
    let p1 = builder
        .build_proposal(
            &src1,
            &sb.workspace,
            None,
            &c1,
            Some("Finance/Invoices/{year}"),
            Some("{date}_{vendor}_{doc_type}_{ref}.{ext}"),
            vec![],
            RoutingDecision::HoldForReview,
            0,
            5,
            &mut collisions,
        )
        .expect("build proposal 1");
    let p2 = builder
        .build_proposal(
            &src2,
            &sb.workspace,
            None,
            &c1,
            Some("Finance/Invoices/{year}"),
            Some("{date}_{vendor}_{doc_type}_{ref}.{ext}"),
            vec![],
            RoutingDecision::HoldForReview,
            1,
            5,
            &mut collisions,
        )
        .expect("build proposal 2");

    assert_ne!(
        p1.proposed_dest_path.to_lowercase(),
        p2.proposed_dest_path.to_lowercase()
    );
    assert!(
        p1.proposed_dest_path
            .ends_with("2026-03-15-acme-cloud-invoice-inv-2026-0412.pdf")
    );
    assert!(
        p2.proposed_dest_path
            .ends_with("2026-03-15-acme-cloud-invoice-inv-2026-0412 (2).pdf")
    );

    // Verify 100% DecisionTrace token provenance on both proposals.
    let token_names: Vec<&str> = p1
        .decision_trace
        .tokens
        .iter()
        .map(|t| t.token_name.as_str())
        .collect();
    assert!(token_names.contains(&"date"));
    assert!(token_names.contains(&"vendor"));
    assert!(token_names.contains(&"doc_type"));
    assert!(token_names.contains(&"ref"));
    assert!(token_names.contains(&"ext"));
    assert!(
        p2.decision_trace
            .tokens
            .iter()
            .any(|t| t.token_name == "collision_suffix")
    );

    // Extensionless source cannot acquire spoofed `.exe` extension via template (B14).
    let default_builder = NameBuilder::default();
    let empty_fields = Default::default();
    let built_extless = default_builder
        .build_destination(
            &NameBuildContext {
                source_path: &src3,
                destination_root: &sb.workspace,
                category: FileCategory::Other,
                fields: &empty_fields,
                mtime_ns: None,
                target_folder_template: "",
                rename_template: "payload.exe",
                rule_id: None,
                habit_id: None,
                primary_source: EvidenceSource::FileMetadata,
                batch_index: 0,
            },
            &mut collisions,
        )
        .expect("build sanitized extensionless");
    assert_eq!(built_extless.filename, "payload_exe");
    assert!(!built_extless.tokens.is_empty());

    // Windows reserved device name `CON` is safely escaped to `_CON`.
    let built_reserved = default_builder
        .build_destination(
            &NameBuildContext {
                source_path: &src1,
                destination_root: &sb.workspace,
                category: FileCategory::Other,
                fields: &empty_fields,
                mtime_ns: None,
                target_folder_template: "",
                rename_template: "CON.{ext}",
                rule_id: None,
                habit_id: None,
                primary_source: EvidenceSource::FileMetadata,
                batch_index: 0,
            },
            &mut collisions,
        )
        .expect("build sanitized reserved name");
    assert_eq!(built_reserved.filename, "_CON.pdf");
    assert!(!built_reserved.tokens.is_empty());
}

#[test]
fn normalization_must_not_silently_broaden_an_auto_rule() {
    let sb = TestSandbox::new();
    let store = RuleStore::new(sb.app_paths.rules_path());
    let draft: RuleDraft = serde_json::from_value(serde_json::json!({
      "name":"Narrow rule","enabled":true,
      "conditions":{"extIn":["pdf"],"allOf":[{"textContainsAll":["  "],"minSizeBytes":1}]},
      "action":{"autoApply":true,"targetFolderTemplate":"Finance"}
    }))
    .unwrap();
    assert!(store.upsert_rule(draft.clone()).is_err());
    assert!(filesmate_core::classify::draft_to_preview_rule(&draft).is_err());
    assert!(store.list_rules().unwrap().is_empty());
}

#[cfg(feature = "onnx")]
#[test]
fn onnx_and_calibrator_run_and_do_not_auto_apply_uncertain_files() {
    for (body, expected) in [
        (
            "boarding flight departure passenger",
            Some(FileCategory::Ticket),
        ),
        ("xqzx", None),
    ] {
        let ex = make_extraction(body, &[], false);
        let input =
            ClassificationInput::from_extraction(Path::new("xqzx.txt"), None, 100, None, &ex);
        let result = filesmate_core::classify::classify_local(&input, &[], &[]);
        assert!(
            result
                .evidence
                .iter()
                .any(|e| e.source == EvidenceSource::OnnxClassifier)
        );
        if let Some(category) = expected {
            assert_eq!(result.category, category);
        } else {
            assert_eq!(result.routing_decision, RoutingDecision::HoldForReview);
        }
        assert_ne!(result.routing_decision, RoutingDecision::AutoApply);
    }
}
