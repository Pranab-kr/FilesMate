mod common;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use filesmate_core::FilesMateCore;
use filesmate_core::domain::{
    AppError, FileCategory, RoutingDecision, RuleAction, RuleConditions, RuleDraft,
    SafetyBlockReason, UndoOptions, WatchMode,
};
use filesmate_core::extract::protocol::ExtractionResult;
use filesmate_core::journal::MoveRequest;
use filesmate_core::pipeline::{
    ScanFolderOptions, preview_rename_with_extractor, scan_folder_with_extractor,
    test_rule_against_folder_with_extractor,
};

use common::{TestSandbox, blake3_hex, write_bytes};

/// Lightweight in-process extractor used for pure-core tests (extracting plain text &
/// synthetic PDF/JPEG/PNG markers directly from file bytes without spawning a subprocess).
fn synthetic_extractor(path: &Path) -> Result<ExtractionResult, AppError> {
    let bytes = fs::read(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut metadata = BTreeMap::new();
    let mut text = String::new();

    match ext.as_str() {
        "txt" | "md" | "csv" => {
            text = String::from_utf8_lossy(&bytes).into_owned();
        }
        "pdf" => {
            // Pull readable ASCII literal lines from our synthetic PDF content streams.
            let raw = String::from_utf8_lossy(&bytes);
            for line in raw.lines() {
                if let Some(start) = line.find('(')
                    && let Some(end) = line.rfind(") Tj")
                    && end > start
                {
                    text.push_str(&line[start + 1..end]);
                    text.push('\n');
                }
            }
        }
        "png" => {
            if bytes.windows(13).any(|w| w == b"Snipping Tool") {
                metadata.insert("software".into(), "Snipping Tool".into());
            }
        }
        "jpg" | "jpeg" => {
            if bytes.windows(5).any(|w| w == b"Canon") {
                metadata.insert("make".into(), "Canon".into());
            }
            if bytes.windows(6).any(|w| w == b"EOS R6") {
                metadata.insert("model".into(), "EOS R6".into());
            }
            if bytes.windows(19).any(|w| w == b"2026:03:12 16:45:00") {
                metadata.insert("datetime_original".into(), "2026:03:12 16:45:00".into());
            }
        }
        _ => {}
    }

    Ok(ExtractionResult {
        text,
        metadata,
        mime_ext_mismatch: false,
        ..ExtractionResult::default()
    })
}

fn snapshot_tree_hashes(root: &Path) -> HashMap<PathBuf, String> {
    let mut map = HashMap::new();
    fn visit(base: &Path, dir: &Path, out: &mut HashMap<PathBuf, String>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    visit(base, &p, out);
                } else if p.is_file() {
                    let rel = p.strip_prefix(base).unwrap().to_path_buf();
                    let bytes = fs::read(&p).unwrap();
                    out.insert(rel, blake3_hex(&bytes));
                }
            }
        }
    }
    visit(root, root, &mut map);
    map
}

#[test]
fn practice_folder_enforces_safety_and_never_overwrites_existing_files() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    // 1. Rejects FilesMate's own protected AppData subtrees.
    for protected in [
        sb.app_paths.data_dir.clone(),
        sb.app_paths.config_dir.clone(),
        sb.app_paths.cache_dir.clone(),
        sb.app_paths.logs_dir.clone(),
    ] {
        let err = core
            .create_practice_folder(Some(&protected))
            .expect_err("practice folder inside AppPaths MUST be rejected");
        assert!(matches!(
            err,
            AppError::PathProtected {
                reason: SafetyBlockReason::AppDataSubtree { .. },
                ..
            }
        ));
    }

    // 2. Rejects OS protected subtree, root-only, traversal, and code-project parent.
    #[cfg(windows)]
    let os_dir = PathBuf::from(r"C:\Windows");
    #[cfg(not(windows))]
    let os_dir = PathBuf::from("/etc");
    assert!(matches!(
        core.create_practice_folder(Some(&os_dir)),
        Err(AppError::PathProtected { .. })
    ));

    let traversal = sb.workspace.join("sub").join("..").join("escaped");
    assert!(matches!(
        core.create_practice_folder(Some(&traversal)),
        Err(AppError::PathProtected {
            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            ..
        })
    ));

    let code_repo = sb.workspace.join("my_repo");
    fs::create_dir_all(code_repo.join(".git")).unwrap();
    assert!(matches!(
        core.create_practice_folder(Some(&code_repo)),
        Err(AppError::PathProtected {
            reason: SafetyBlockReason::InsideCodeProject { .. },
            ..
        })
    ));

    // 3. NEVER overwrites pre-existing files inside the practice folder!
    let safe_parent = sb.fake_home.join("Documents");
    fs::create_dir_all(&safe_parent).unwrap();
    let practice_dir = safe_parent.join("FilesMate Practice");
    fs::create_dir_all(&practice_dir).unwrap();

    let preexisting = practice_dir.join("scan_0042_acme.pdf");
    let user_sentinel = b"USER-PRECIOUS-DO-NOT-OVERWRITE-BYTES";
    write_bytes(&preexisting, user_sentinel);

    let first = core
        .create_practice_folder(Some(&safe_parent))
        .expect("create practice folder in safe parent");
    assert_eq!(PathBuf::from(&first.folder_path), practice_dir);
    assert_eq!(
        fs::read(&preexisting).unwrap(),
        user_sentinel,
        "pre-existing practice file MUST NEVER be overwritten!"
    );
    assert!(
        !first
            .created_files
            .iter()
            .any(|p| p.ends_with("scan_0042_acme.pdf")),
        "pre-existing file must not be reported as newly created"
    );
    assert!(first.created_files.len() >= 6);

    // Re-running a second time creates 0 files and preserves every file byte-for-byte.
    let snap_before = snapshot_tree_hashes(&practice_dir);
    let second = core
        .create_practice_folder(Some(&safe_parent))
        .expect("idempotent second practice folder call");
    assert!(second.created_files.is_empty());
    assert_eq!(snapshot_tree_hashes(&practice_dir), snap_before);
}

#[tokio::test]
async fn practice_folder_dry_run_scan_journal_apply_and_undo_restores_byte_for_byte() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let safe_parent = sb.fake_home.join("Documents");
    fs::create_dir_all(&safe_parent).unwrap();

    let practice = core
        .create_practice_folder(Some(&safe_parent))
        .expect("create practice folder");
    let practice_dir = PathBuf::from(&practice.folder_path);
    assert_eq!(practice.created_files.len(), 8);

    // Add a hidden dotfile & an active partial download to verify scan_folder skips them safely!
    write_bytes(&practice_dir.join(".secret_env"), b"SECRET=1");
    write_bytes(&practice_dir.join("downloading.pdf.crdownload"), b"partial");

    let original_snapshot = snapshot_tree_hashes(&practice_dir);

    // 1. Dry-run scan_folder MUST produce valid Proposals with zero filesystem writes!
    let mut scan_opts = ScanFolderOptions::new(practice_dir.clone(), false);
    scan_opts.include_hidden = true;
    let scan = scan_folder_with_extractor(core.safety(), &[], &[], scan_opts, |p| {
        let p = p.to_path_buf();
        async move { synthetic_extractor(&p) }
    })
    .await
    .expect("dry-run scan_folder");

    // Zero writes occurred during dry-run!
    assert_eq!(snapshot_tree_hashes(&practice_dir), original_snapshot);
    assert_eq!(scan.proposals.len(), 8);
    assert_eq!(scan.skipped.len(), 2); // .secret_env + downloading.pdf.crdownload
    assert_eq!(scan.stats.proposed, 8);
    assert_eq!(scan.stats.skipped, 2);

    // Verify classification accuracy & 100% DecisionTrace token coverage across synthetic files!
    let find_prop = |name_part: &str| {
        scan.proposals
            .iter()
            .find(|p| p.source_path.contains(name_part))
            .unwrap_or_else(|| panic!("missing proposal for {name_part}"))
    };
    assert_eq!(
        find_prop("scan_0042_acme.pdf").category,
        FileCategory::Invoice
    );
    assert_eq!(
        find_prop("coffee_receipt_mar18.txt").category,
        FileCategory::Receipt
    );
    assert_eq!(
        find_prop("statement_march_2026.pdf").category,
        FileCategory::BankStatement
    );
    assert_eq!(
        find_prop("statement_march_2026.pdf").routing_decision,
        RoutingDecision::HoldForReview
    );
    assert_eq!(
        find_prop("Screenshot 2026-03-20").category,
        FileCategory::Screenshot
    );
    assert_eq!(find_prop("IMG_4821.jpg").category, FileCategory::Photo);
    assert_eq!(
        find_prop("Q1_Expenses_2026.csv").category,
        FileCategory::Spreadsheet
    );
    assert_eq!(
        find_prop("onboarding_notes.md").category,
        FileCategory::StudyMaterial
    );
    assert_eq!(
        find_prop("flight_confirmation_LH402.txt").category,
        FileCategory::Ticket
    );

    for prop in &scan.proposals {
        assert!(
            !prop.decision_trace.tokens.is_empty(),
            "proposal for {} must have non-empty DecisionTrace tokens",
            prop.source_path
        );
    }

    // 2. Execute ALL dry-run proposals through Phase 1's real SQLite WAL MoveJournal!
    let move_requests: Vec<MoveRequest> = scan
        .proposals
        .iter()
        .map(|p| MoveRequest {
            source_path: PathBuf::from(&p.source_path),
            dest_path: PathBuf::from(&p.proposed_dest_path),
            proposal: p.clone(),
            decision_trace: p.decision_trace.clone(),
        })
        .collect();

    let exec = core
        .journal()
        .execute_moves("review_approve", &practice_dir, move_requests)
        .expect("execute practice proposals via MoveJournal");
    assert_eq!(exec.batch.status, "completed");
    assert_eq!(exec.succeeded.len(), 8);
    assert!(exec.failed.is_empty());

    // Confirm all 8 files moved cleanly to organized destinations and originals are gone.
    for prop in &scan.proposals {
        assert!(!Path::new(&prop.source_path).exists());
        assert!(Path::new(&prop.proposed_dest_path).exists());
    }
    // Skipped files stayed untouched in place.
    assert!(practice_dir.join(".secret_env").exists());
    assert!(practice_dir.join("downloading.pdf.crdownload").exists());

    // 3. Undo the batch via Phase 1's real `undo_batch` -> byte-for-byte restoration!
    let undo_report = core
        .journal()
        .undo_batch(exec.batch.batch_id, UndoOptions::default())
        .expect("undo practice batch");
    assert_eq!(undo_report.batch_final_status, "undone");
    assert_eq!(undo_report.restored.len(), 8);
    assert!(undo_report.conflicts.is_empty());
    assert!(undo_report.failed.is_empty());
    assert!(!undo_report.removed_empty_dirs.is_empty());

    // Practice folder MUST be restored 100% byte-for-byte with zero leftover FilesMate dirs!
    assert_eq!(snapshot_tree_hashes(&practice_dir), original_snapshot);
    assert!(!practice_dir.join("Finance").exists());
    assert!(!practice_dir.join("Images").exists());
    assert!(!practice_dir.join("Travel").exists());
}

#[tokio::test]
async fn scan_folder_enforces_queue_only_precedence_and_recursive_code_project_pruning() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    // Auto-apply rule persisted in rules.json
    core.rules()
        .upsert_rule(RuleDraft {
            rule_id: None,
            name: "Auto PDFs".into(),
            description: None,
            enabled: true,
            priority: None,
            conditions: RuleConditions {
                ext_in: vec!["pdf".into()],
                ..Default::default()
            },
            action: RuleAction {
                target_folder_template: "Sorted".into(),
                rename_template: Some("{original}.{ext}".into()),
                auto_apply: true,
                set_category: None,
            },
        })
        .unwrap();

    let safe_sub = sb.workspace.join("SubFolder");
    let code_sub = sb.workspace.join("CodeProject");
    fs::create_dir_all(&safe_sub).unwrap();
    fs::create_dir_all(code_sub.join(".git")).unwrap();

    write_bytes(&sb.workspace.join("top.pdf"), b"top-pdf");
    write_bytes(&safe_sub.join("nested.pdf"), b"nested-pdf");
    write_bytes(&code_sub.join("inside_repo.pdf"), b"must-never-scan");

    let rules = core.rules().list_rules().unwrap();

    // QueueOnly mode MUST override rule auto_apply = true!
    let mut opts = ScanFolderOptions::new(sb.workspace.clone(), true);
    opts.watch_mode = WatchMode::QueueOnly;
    let res = scan_folder_with_extractor(core.safety(), &rules, &[], opts, |p| {
        let p = p.to_path_buf();
        async move { synthetic_extractor(&p) }
    })
    .await
    .unwrap();

    assert_eq!(res.proposals.len(), 2);
    for p in &res.proposals {
        assert_eq!(
            p.routing_decision,
            RoutingDecision::HoldForReview,
            "QueueOnly MUST always take precedence over rule auto_apply=true"
        );
        assert!(!p.source_path.contains("CodeProject"));
    }
    assert!(
        res.skipped
            .iter()
            .any(|s| s.path.contains("CodeProject") && s.reason.contains("InsideCodeProject")),
        "recursive scan MUST prune code project subtrees and record them in skipped"
    );
}

#[tokio::test]
async fn preview_rename_and_test_rule_handle_batch_collisions_and_enforce_safety() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();

    let f1 = sb.workspace.join("a.txt");
    let f2 = sb.workspace.join("b.txt");
    let f3 = sb.workspace.join("c.txt");
    write_bytes(
        &f1,
        b"Nordic Roasters Cafe\nPayment Receipt\nDate: 2026-03-18\nTotal Paid: EUR 12.00",
    );
    write_bytes(
        &f2,
        b"Nordic Roasters Cafe\nPayment Receipt\nDate: 2026-03-18\nTotal Paid: EUR 15.00",
    );
    write_bytes(&f3, b"Random plain note");

    // 1. preview_rename resolves in-batch collisions deterministically with zero disk writes.
    let previews = preview_rename_with_extractor(
        core.safety(),
        &[],
        &[],
        &[f1.clone(), f2.clone()],
        "{date}_{vendor}_Receipt.{ext}",
        |p| {
            let p = p.to_path_buf();
            async move { synthetic_extractor(&p) }
        },
    )
    .await
    .expect("preview_rename");

    assert_eq!(previews.len(), 2);
    assert!(
        previews[0]
            .proposed_dest_path
            .ends_with("2026-03-18_Nordic_Roasters_Cafe_Receipt.txt")
    );
    assert!(
        previews[1]
            .proposed_dest_path
            .ends_with("2026-03-18_Nordic_Roasters_Cafe_Receipt (2).txt")
    );
    assert!(f1.exists() && f2.exists());

    // 2. preview_rename rejects traversal template and protected path!
    assert!(matches!(
        preview_rename_with_extractor(
            core.safety(),
            &[],
            &[],
            std::slice::from_ref(&f1),
            "../evil.{ext}",
            |p| {
                let p = p.to_path_buf();
                async move { synthetic_extractor(&p) }
            }
        )
        .await,
        Err(AppError::ValidationError(_))
    ));
    assert!(matches!(
        preview_rename_with_extractor(
            core.safety(),
            &[],
            &[],
            &[sb.workspace.join("..").join("escape.txt")],
            "{original}.{ext}",
            |p| {
                let p = p.to_path_buf();
                async move { synthetic_extractor(&p) }
            }
        )
        .await,
        Err(AppError::PathProtected {
            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            ..
        })
    ));

    // 3. test_rule_against_folder matches only the 2 receipts (not f3), resolves collision, zero writes!
    let draft = RuleDraft {
        rule_id: None,
        name: "Coffee Receipts".into(),
        description: None,
        enabled: false, // dry-run tester evaluates unsaved/disabled drafts too
        priority: None,
        conditions: RuleConditions {
            text_contains_any: vec!["Nordic Roasters".into()],
            ..Default::default()
        },
        action: RuleAction {
            target_folder_template: "Finance/Coffee".into(),
            rename_template: Some("{date}_Coffee.{ext}".into()),
            auto_apply: false,
            set_category: Some(FileCategory::Receipt),
        },
    };
    let matches =
        test_rule_against_folder_with_extractor(core.safety(), &draft, &sb.workspace, |p| {
            let p = p.to_path_buf();
            async move { synthetic_extractor(&p) }
        })
        .await
        .expect("test_rule_against_folder");

    assert_eq!(matches.len(), 2);
    assert!(
        matches[0]
            .proposed_dest_path
            .ends_with("2026-03-18_Coffee.txt")
    );
    assert!(
        matches[1]
            .proposed_dest_path
            .ends_with("2026-03-18_Coffee (2).txt")
    );
    assert!(!sb.workspace.join("Finance").exists());
}

#[tokio::test]
async fn preview_rejects_duplicate_and_incomplete_sources() {
    let sb = TestSandbox::new();
    let path = sb.workspace.join("note.txt");
    let partial = sb.workspace.join("note.txt.crdownload");
    for file in [&path, &partial] {
        write_bytes(file, b"test");
    }
    for paths in [vec![path.clone(), path], vec![partial]] {
        let result =
            preview_rename_with_extractor(&sb.safety, &[], &[], &paths, "{original}.{ext}", |p| {
                std::future::ready(synthetic_extractor(p))
            })
            .await;
        assert!(result.is_err(), "{paths:?}");
    }
}
