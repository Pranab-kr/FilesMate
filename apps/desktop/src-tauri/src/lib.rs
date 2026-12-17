pub mod commands;
mod events;
mod os_integration;
pub mod sidecar;
mod tray;

use std::sync::Arc;
use tauri::Manager;

use filesmate_core::FilesMateCore;
use filesmate_core::extract::WorkerPool;

/// Managed Tauri state wrapping the thread-safe headless `FilesMateCore` engine
/// and lazy-spawned crash-isolated `WorkerPool` sidecar supervisor.
pub struct AppState {
    cleanup: std::sync::Mutex<Option<Arc<filesmate_core::insights::cleanup::Scan>>>,
    shell: std::sync::Mutex<Vec<os_integration::Request>>,
    media: filesmate_core::ai::tier3::Vision,
    workspace: Arc<std::sync::Mutex<events::Workspace>>,
    jobs: Arc<commands::search::Jobs>,
    core: Arc<FilesMateCore>,
    worker: Arc<WorkerPool>,
}

impl AppState {
    pub fn new(core: Arc<FilesMateCore>, worker: Arc<WorkerPool>) -> Self {
        Self {
            cleanup: Default::default(),
            shell: Default::default(),
            media: Default::default(),
            workspace: Arc::new(std::sync::Mutex::new(events::Workspace::open(&core))),
            core,
            worker,
            jobs: Default::default(),
        }
    }

    pub fn core(&self) -> Arc<FilesMateCore> {
        Arc::clone(&self.core)
    }

    pub fn worker(&self) -> Arc<WorkerPool> {
        Arc::clone(&self.worker)
    }
}

/// Register managed state and IPC handlers on any Tauri `Builder<R>`
/// (shared between the production runtime and `tauri::test::mock_builder()`).
pub fn configure_builder<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    core: Arc<FilesMateCore>,
) -> tauri::Builder<R> {
    let worker = create_worker(&core);
    configure_builder_with_worker(builder, core, worker)
}

fn create_worker(core: &FilesMateCore) -> Arc<WorkerPool> {
    let worker_path = sidecar::resolve_worker_binary_path()
        .expect("failed to resolve filesmate-worker sidecar binary");
    Arc::new(
        WorkerPool::new(worker_path, core.paths().quarantine_path())
            .expect("failed to construct filesmate-worker supervisor pool"),
    )
}

/// Register managed state with an explicitly constructed `WorkerPool`.
pub fn configure_builder_with_worker<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    core: Arc<FilesMateCore>,
    worker: Arc<WorkerPool>,
) -> tauri::Builder<R> {
    handlers(builder.manage(AppState::new(core, worker)))
}

fn handlers<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        // Phase 1
        commands::app_ping,
        commands::check_path_safety,
        commands::list_history_batches,
        // Phase 2
        commands::pick_folder,
        commands::scan_folder,
        commands::preview_rename,
        commands::create_practice_folder,
        commands::list_rules,
        commands::upsert_rule,
        commands::delete_rule,
        commands::reorder_rules,
        commands::test_rule_against_folder,
        commands::get_worker_health,
        commands::restart_worker,
        // Phase 3
        commands::search::search_files,
        commands::search::reindex_folder,
        commands::search::get_hardware_profile,
        commands::search::list_model_packs,
        commands::search::download_model_pack,
        commands::search::cancel_model_download,
        commands::search::delete_model_pack,
        // Phase 4
        commands::workspace::pick_files,
        commands::search::cancel_job,
        commands::workspace::list_directory,
        commands::workspace::get_file_inspector,
        commands::workspace::get_batch_details,
        commands::workspace::undo_batch,
        commands::workspace::delete_history,
        commands::workspace::undo_operation,
        commands::workspace::execute_batch,
        commands::workspace::resolve_conflict,
        commands::workspace::suggest_content_name,
        commands::workspace::list_review_queue,
        commands::workspace::reject_proposals,
        commands::workspace::list_watched_folders,
        commands::workspace::get_watcher_status,
        commands::workspace::add_watched_folder,
        commands::workspace::remove_watched_folder,
        commands::workspace::set_watcher_paused,
        commands::workspace::get_settings,
        commands::workspace::update_settings,
        commands::media::ai_status,
        commands::media::set_ai_paused,
        commands::media::split_pdf_preview,
        commands::media::split_pdf_execute,
        commands::insights::get_spending_insights,
        commands::insights::pick_export_path,
        commands::insights::export_receipts_csv,
        commands::insights::export_tax_pack_zip,
        commands::cleanup::scan_cleanup_candidates,
        commands::cleanup::organize_duplicates,
        commands::cleanup::trash_cleanup_items,
        commands::os_integration::set_context_menu,
        commands::os_integration::take_shell_requests,
        commands::os_integration::preview_shell_selection,
    ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    if cfg!(windows)
        && let Some(main) = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|w| w.label == "main")
    {
        main.transparent = true;
    }
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            os_integration::enqueue(app, args);
            tray::show(app, None)
        }))
        .plugin(tauri_plugin_notification::init());
    handlers(builder)
        .setup(|app| {
            // Let the single-instance plugin forward a second launch before
            // trying to acquire the journal's exclusive process lock.
            let core = Arc::new(FilesMateCore::open_default()?);
            let worker = create_worker(&core);
            app.manage(AppState::new(core, worker));
            os_integration::enqueue(app.handle(), std::env::args().collect());
            tray::install(app.handle());
            events::start(app.handle().clone());
            Ok(())
        })
        .run(context)
        .expect("error while running FilesMate desktop application");
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use filesmate_core::FilesMateCore;
    use filesmate_core::config::AppPaths;
    use filesmate_core::domain::{
        DecisionTrace, FileCategory, FileId, PracticeFolderResult, Proposal, RoutingDecision,
        SafetyBlockReason, SafetyCheckResult, ScanFolderResponse,
    };
    use filesmate_core::extract::{WorkerHealth, WorkerHealthStatus};
    use filesmate_core::journal::MoveRequest;
    use filesmate_core::safety::{FileSafety, FileSafetyEnvironment};
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::webview::InvokeRequest;
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
    use tempfile::TempDir;

    use crate::commands::{
        AppPingResponse, DeleteRuleResponse, ListHistoryBatchesResponse, ListRulesResponse,
        PreviewRenameResponse, ReorderRulesResponse, RestartWorkerResponse,
        TestRuleAgainstFolderResponse, UpsertRuleResponse,
    };
    use crate::configure_builder;

    fn test_core(temp_root: &TempDir) -> Arc<FilesMateCore> {
        let paths = AppPaths::from_override_root(temp_root.path().join("appdata"));
        let fake_home = temp_root.path().join("home");
        let downloads = fake_home.join("Downloads");
        let desktop = fake_home.join("Desktop");
        fs::create_dir_all(&downloads).expect("create fake downloads");
        fs::create_dir_all(&desktop).expect("create fake desktop");

        let env = FileSafetyEnvironment {
            home_dir: Some(fake_home.clone()),
            extra_app_data_subtrees: vec![fake_home.join("AppDataLocal")],
            extra_sensitive_subtrees: vec![fake_home.join(".ssh"), fake_home.join(".gnupg")],
            downloads_dir: Some(downloads),
            desktop_dir: Some(desktop),
        };
        let safety = FileSafety::with_environment(paths.clone(), env);
        Arc::new(
            FilesMateCore::open_with_safety(paths, safety)
                .expect("open isolated test FilesMateCore"),
        )
    }

    fn build_mock_app(core: Arc<FilesMateCore>) -> tauri::App<tauri::test::MockRuntime> {
        let context = tauri::generate_context!();
        configure_builder(tauri::test::mock_builder(), core)
            .build(context)
            .expect("build mock Tauri app with real capabilities & AppManifest")
    }

    fn invoke_request(cmd: &str, body: serde_json::Value) -> InvokeRequest {
        #[cfg(target_os = "windows")]
        let origin = "http://tauri.localhost";
        #[cfg(not(target_os = "windows"))]
        let origin = "tauri://localhost";

        InvokeRequest {
            cmd: cmd.to_string(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: origin.parse().expect("valid platform Tauri origin url"),
            body: InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_string(),
        }
    }

    fn invoke_json<T: serde::de::DeserializeOwned>(
        window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
        cmd: &str,
        body: serde_json::Value,
    ) -> T {
        let raw = tauri::test::get_ipc_response(window, invoke_request(cmd, body))
            .unwrap_or_else(|err| panic!("IPC command `{cmd}` failed: {err:?}"));
        let val: serde_json::Value = raw.deserialize().expect("deserialize IPC JSON value");
        serde_json::from_value(val)
            .unwrap_or_else(|err| panic!("failed to decode `{cmd}` DTO: {err}"))
    }

    #[test]
    fn main_window_can_invoke_all_phase1_smoke_commands() {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_tauri_test_")
            .tempdir()
            .expect("tempdir");
        let core = test_core(&temp);
        let app = build_mock_app(Arc::clone(&core));

        let main_window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .expect("build main window for mock runtime")
        });

        // 1. app_ping
        let ping: AppPingResponse = invoke_json(&main_window, "app_ping", serde_json::json!({}));
        assert_eq!(ping.app_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(ping.core_version, FilesMateCore::core_version());
        assert!(ping.journal_ready);
        #[cfg(target_os = "windows")]
        assert_eq!(ping.platform, "windows");
        #[cfg(target_os = "linux")]
        assert_eq!(ping.platform, "linux");

        // 2. check_path_safety — protected OS path blocked
        #[cfg(target_os = "windows")]
        let protected = r"C:\Windows\System32";
        #[cfg(target_os = "linux")]
        let protected = "/etc/passwd";

        let blocked: SafetyCheckResult = invoke_json(
            &main_window,
            "check_path_safety",
            serde_json::json!({ "path": protected }),
        );
        assert!(!blocked.allowed);
        assert!(matches!(
            blocked.reason,
            Some(SafetyBlockReason::ProtectedOsSubtree { .. })
        ));

        // 2b. check_path_safety — safe user workspace file allowed
        let watched_root = temp.path().join("home").join("Downloads");
        let sample_file = watched_root.join("invoice.pdf");
        fs::write(&sample_file, b"sample invoice content").expect("write sample file");

        let allowed: SafetyCheckResult = invoke_json(
            &main_window,
            "check_path_safety",
            serde_json::json!({
                "path": sample_file.to_string_lossy(),
                "watchedRoot": watched_root.to_string_lossy()
            }),
        );
        assert!(allowed.allowed);
        assert!(allowed.reason.is_none());

        // 3. list_history_batches — empty initially
        let empty_history: ListHistoryBatchesResponse = invoke_json(
            &main_window,
            "list_history_batches",
            serde_json::json!({ "limit": 20, "offset": 0 }),
        );
        assert_eq!(empty_history.total, 0);
        assert!(empty_history.batches.is_empty());

        // Execute a real journaled move and confirm list_history_batches reflects it live
        let dest_path = watched_root.join("Finance").join("2026-03-15_Invoice.pdf");
        let trace = DecisionTrace::minimal(
            FileCategory::Invoice,
            0.95,
            RoutingDecision::AutoApply,
            "{date}_{category}",
        );
        let proposal = Proposal {
            file_id: FileId::new(),
            source_path: sample_file.to_string_lossy().into_owned(),
            proposed_dest_path: dest_path.to_string_lossy().into_owned(),
            category: FileCategory::Invoice,
            confidence: 0.95,
            confidence_band: filesmate_core::domain::ConfidenceBand::High,
            routing_decision: RoutingDecision::AutoApply,
            decision_trace: trace.clone(),
            warnings: vec![],
            rule_id: None,
        };
        core.journal()
            .execute_moves(
                "manual_organize",
                &watched_root,
                vec![MoveRequest {
                    source_path: sample_file,
                    dest_path,
                    proposal,
                    decision_trace: trace,
                }],
            )
            .expect("execute test batch");

        let populated_history: ListHistoryBatchesResponse = invoke_json(
            &main_window,
            "list_history_batches",
            serde_json::json!({ "limit": 20, "offset": 0 }),
        );
        assert_eq!(populated_history.total, 1);
        assert_eq!(populated_history.batches.len(), 1);
        assert_eq!(populated_history.batches[0].committed_ops, 2); // mkdir + move
    }

    #[test]
    fn main_window_can_invoke_all_phase2_commands_with_real_sidecar() {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_tauri_phase2_")
            .tempdir()
            .expect("tempdir");
        let core = test_core(&temp);
        let app = build_mock_app(Arc::clone(&core));

        let main_window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .expect("build main window for mock runtime")
        });

        // 1. create_practice_folder outside protected AppData
        let practice_parent = temp.path().join("home").join("Documents");
        fs::create_dir_all(&practice_parent).expect("create fake Documents");
        let practice: PracticeFolderResult = invoke_json(
            &main_window,
            "create_practice_folder",
            serde_json::json!({ "parentDir": practice_parent.to_string_lossy() }),
        );
        assert!(practice.folder_path.ends_with("FilesMate Practice"));
        assert!(!practice.created_files.is_empty());

        // 2. Rules CRUD: list -> upsert x2 -> reorder -> delete -> list
        let initial_rules: ListRulesResponse =
            invoke_json(&main_window, "list_rules", serde_json::json!({}));
        assert!(initial_rules.rules.is_empty());

        let upserted_a: UpsertRuleResponse = invoke_json(
            &main_window,
            "upsert_rule",
            serde_json::json!({
                "rule": {
                    "name": "Acme Invoices",
                    "enabled": true,
                    "conditions": {
                        "extIn": ["pdf"],
                        "textContainsAny": ["Acme Cloud Services"]
                    },
                    "action": {
                        "targetFolderTemplate": "Finance/Acme/{year}",
                        "renameTemplate": "{date}_{vendor}_{ref}.{ext}",
                        "autoApply": true
                    }
                }
            }),
        );
        let rule_a_id = upserted_a.rule.rule_id.clone();

        let upserted_b: UpsertRuleResponse = invoke_json(
            &main_window,
            "upsert_rule",
            serde_json::json!({
                "rule": {
                    "name": "CSV Expenses",
                    "enabled": true,
                    "conditions": {
                        "extIn": ["csv"]
                    },
                    "action": {
                        "targetFolderTemplate": "Finance/Spreadsheets",
                        "renameTemplate": "{date}_{original}.{ext}",
                        "autoApply": false
                    }
                }
            }),
        );
        let rule_b_id = upserted_b.rule.rule_id.clone();

        let reordered: ReorderRulesResponse = invoke_json(
            &main_window,
            "reorder_rules",
            serde_json::json!({ "orderedRuleIds": [rule_b_id, rule_a_id] }),
        );
        assert_eq!(reordered.rules.len(), 2);
        assert_eq!(reordered.rules[0].name, "CSV Expenses");
        assert_eq!(reordered.rules[0].priority, 0);
        assert_eq!(reordered.rules[1].name, "Acme Invoices");
        assert_eq!(reordered.rules[1].priority, 1);

        // 3. scan_folder (dry-run over Practice Folder via real filesmate-worker sidecar!)
        let scan: ScanFolderResponse = invoke_json(
            &main_window,
            "scan_folder",
            serde_json::json!({
                "folderPath": practice.folder_path,
                "recursive": false
            }),
        );
        assert!(!scan.scan_id.is_empty());
        assert_eq!(scan.proposals.len(), practice.created_files.len());
        assert_eq!(scan.stats.proposed as usize, scan.proposals.len());
        for proposal in &scan.proposals {
            assert!(
                !proposal.decision_trace.tokens.is_empty(),
                "every proposal must include non-empty DecisionTrace tokens"
            );
            assert!(
                std::path::Path::new(&proposal.source_path).exists(),
                "scan_folder must remain strictly dry-run with zero writes"
            );
        }

        // 4. preview_rename (returns Proposal[] with batch collision handling!)
        let rename_paths: Vec<String> = practice.created_files.iter().take(2).cloned().collect();
        let renamed: PreviewRenameResponse = invoke_json(
            &main_window,
            "preview_rename",
            serde_json::json!({
                "paths": rename_paths,
                "template": "BatchDoc.{ext}"
            }),
        );
        assert_eq!(renamed.previews.len(), 2);
        for p in &renamed.previews {
            assert!(!p.decision_trace.tokens.is_empty());
        }
        let sample = std::path::Path::new(&practice.folder_path).join("raw.TXT");
        std::fs::write(&sample, "# Garden planning notes\n").unwrap();
        let previews: PreviewRenameResponse = invoke_json(
            &main_window,
            "preview_rename",
            serde_json::json!({"paths":[sample],"template":"Updated_{original}.{ext}"}),
        );
        let p = &previews.previews[0];
        assert!(p.proposed_dest_path.ends_with("Updated_raw.TXT"));
        let updated: filesmate_core::domain::Proposal = invoke_json(
            &main_window,
            "suggest_content_name",
            serde_json::json!({"fileId":p.file_id}),
        );
        assert_eq!(
            std::path::Path::new(&updated.proposed_dest_path),
            sample.with_file_name("Garden planning notes.TXT")
        );
        assert!(sample.exists());
        std::fs::write(&sample, "# Changed document").unwrap();
        assert!(
            tauri::test::get_ipc_response(
                &main_window,
                invoke_request(
                    "suggest_content_name",
                    serde_json::json!({"fileId":p.file_id})
                )
            )
            .is_err()
        );
        std::fs::remove_file(sample).unwrap();

        // 5. test_rule_against_folder (returns matches: Proposal[])
        let tested: TestRuleAgainstFolderResponse = invoke_json(
            &main_window,
            "test_rule_against_folder",
            serde_json::json!({
                "folderPath": practice.folder_path,
                "rule": {
                    "name": "Match Flight Tickets",
                    "enabled": true,
                    "conditions": {
                        "extIn": ["txt"],
                        "textContainsAny": ["Boarding Pass"]
                    },
                    "action": {
                        "targetFolderTemplate": "Travel/{year}",
                        "renameTemplate": "{date}_{vendor}_{ref}.{ext}",
                        "autoApply": false
                    }
                }
            }),
        );
        assert_eq!(tested.matches.len(), 1);
        assert!(
            tested.matches[0]
                .source_path
                .contains("flight_confirmation")
        );

        // 6. get_worker_health & restart_worker
        let health: WorkerHealth =
            invoke_json(&main_window, "get_worker_health", serde_json::json!({}));
        assert_eq!(health.status, WorkerHealthStatus::Healthy);

        let restarted: RestartWorkerResponse =
            invoke_json(&main_window, "restart_worker", serde_json::json!({}));
        assert!(restarted.healthy);

        // 7. delete_rule
        let del: DeleteRuleResponse = invoke_json(
            &main_window,
            "delete_rule",
            serde_json::json!({ "ruleId": rule_b_id }),
        );
        assert!(del.deleted);
    }

    #[test]
    fn scanning_skips_quarantined_documents_and_continues_with_healthy_files() {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_mixed_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let folder = temp.path().join("home").join("Receipts");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("broken.pdf"), b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 999 0 R >>\nendobj\nxref\nCORRUPT_XREF_GARBAGE\n%%EOF\n").unwrap();
        fs::write(folder.join("healthy.txt"), "Receipt for coffee").unwrap();
        for _ in 0..2 {
            let scan: ScanFolderResponse = invoke_json(
                &window,
                "scan_folder",
                serde_json::json!({"folderPath": folder, "recursive": false}),
            );
            assert_eq!(scan.proposals.len(), 1);
            assert!(scan.proposals[0].source_path.ends_with("healthy.txt"));
            assert_eq!(scan.skipped.len(), 1);
            assert!(scan.skipped[0].path.ends_with("broken.pdf"));
            let health: WorkerHealth =
                invoke_json(&window, "get_worker_health", serde_json::json!({}));
            assert_eq!(health.quarantined_count, 1);
            assert_eq!(health.restarts, 1);
        }
    }

    #[test]
    fn real_worker_practice_scan_can_be_journaled_and_fully_undone() {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_roundtrip_")
            .tempdir()
            .unwrap();
        let core = test_core(&temp);
        let app = build_mock_app(Arc::clone(&core));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let parent = temp.path().join("home").join("Documents");
        fs::create_dir(&parent).unwrap();
        let practice = core.create_practice_folder(Some(&parent)).unwrap();
        let root = std::path::Path::new(&practice.folder_path);
        for mode in ["organize", "rename"] {
            let preview: ScanFolderResponse = invoke_json(
                &window,
                "scan_folder",
                serde_json::json!({"folderPath": root, "previewMode": mode}),
            );
            assert_eq!(preview.proposals.len(), practice.created_files.len());
            for item in preview.proposals {
                let src = std::path::Path::new(&item.source_path);
                let dest = std::path::Path::new(&item.proposed_dest_path);
                if mode == "organize" {
                    assert_eq!(src.file_name(), dest.file_name());
                } else {
                    assert_eq!(src.parent(), dest.parent());
                    assert!(!item.proposed_dest_path.contains("16-45-00"));
                }
            }
        }
        let before: Vec<_> = practice
            .created_files
            .iter()
            .map(|p| (p, fs::read(p).unwrap()))
            .collect();
        let scan: ScanFolderResponse = invoke_json(
            &window,
            "scan_folder",
            serde_json::json!({"folderPath": root, "recursive": false}),
        );
        assert!(scan.skipped.is_empty(), "{:?}", scan.skipped);
        assert_eq!(scan.proposals.len(), before.len());
        assert_eq!(fs::read_dir(root).unwrap().count(), before.len());
        for (path, bytes) in &before {
            assert_eq!(&fs::read(path).unwrap(), bytes);
        }
        for (name, category) in [
            ("scan_0042_acme.pdf", FileCategory::Invoice),
            ("coffee_receipt_mar18.txt", FileCategory::Receipt),
            ("statement_march_2026.pdf", FileCategory::BankStatement),
            ("flight_confirmation_LH402.txt", FileCategory::Ticket),
            ("IMG_4821.jpg", FileCategory::Photo),
            ("Screenshot 2026-03-20 101530.png", FileCategory::Screenshot),
            ("onboarding_notes.md", FileCategory::StudyMaterial),
            ("Q1_Expenses_2026.csv", FileCategory::Spreadsheet),
        ] {
            let item = scan
                .proposals
                .iter()
                .find(|p| p.source_path.ends_with(name))
                .unwrap();
            assert_eq!(item.category, category, "{name} {:?}", item.decision_trace);
            if category == FileCategory::Photo {
                assert!(item.proposed_dest_path.contains("2026-03-12"), "{item:?}");
                assert!(
                    item.decision_trace
                        .tokens
                        .iter()
                        .any(|t| t.token_name == "date"
                            && t.matched_snippet.as_deref() == Some("2026-03-12T16:45:00"))
                );
            }
            assert_ne!(item.routing_decision, RoutingDecision::AutoApply);
        }
        let requests = scan
            .proposals
            .into_iter()
            .map(|proposal| MoveRequest {
                source_path: proposal.source_path.clone().into(),
                dest_path: proposal.proposed_dest_path.clone().into(),
                decision_trace: proposal.decision_trace.clone(),
                proposal,
            })
            .collect();
        let moved = core
            .journal()
            .execute_moves("review_approve", root, requests)
            .unwrap();
        assert_eq!(moved.succeeded.len(), before.len(), "{:?}", moved.failed);
        assert!(
            before
                .iter()
                .all(|(path, _)| !std::path::Path::new(path).exists())
        );
        // Dropping and recreating the search DB must not disturb a live undo batch.
        let index_path = core.paths().index_db_path();
        drop(filesmate_core::index::IndexStore::open(&index_path).unwrap());
        fs::remove_file(&index_path).unwrap();
        drop(filesmate_core::index::IndexStore::open(&index_path).unwrap());
        let report = core
            .journal()
            .undo_batch(moved.batch.batch_id, Default::default())
            .unwrap();
        assert_eq!(report.restored.len(), before.len(), "{report:?}");
        assert_eq!(fs::read_dir(root).unwrap().count(), before.len());
        for (path, bytes) in before {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn main_window_indexes_updates_and_prunes_with_no_packs() {
        use serde_json::{Value, json};
        use tauri::Listener;
        let temp = tempfile::Builder::new()
            .prefix("filesmate_index_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let invoke = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let packs = invoke("list_model_packs", json!({}));
        for id in [
            "rapidocr",
            "bge-small-en-v1.5",
            "smolvlm",
            "whisper-base-en-q5",
        ] {
            assert!(
                packs["packs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["packId"] == id && p["status"] == "NotInstalled")
            );
        }
        let status = invoke("ai_status", json!({}));
        assert_eq!(packs["packs"].as_array().unwrap().len(), 4);
        assert_eq!(status["speechReady"], false);
        assert_eq!(packs["packs"][0]["status"], "NotInstalled");
        assert!(
            invoke("get_hardware_profile", json!({}))["cpuCores"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(
            invoke("cancel_model_download", json!({"packId":"rapidocr"}))["cancelled"],
            false
        );
        assert_eq!(
            invoke("delete_model_pack", json!({"packId":"rapidocr"}))["freedBytes"],
            0
        );
        assert!(
            tauri::test::get_ipc_response(
                &window,
                invoke_request("download_model_pack", json!({"packId":"../unknown"}))
            )
            .is_err()
        );
        let root = temp.path().join("home").join("Downloads");
        let file = root.join("page.txt");
        fs::write(&file, "groceries and coffee").unwrap();
        fs::write(root.join("hidden.part"), "groceries").unwrap();
        crate::os_integration::enqueue(
            app.handle(),
            vec![
                "FilesMate".into(),
                "--organize".into(),
                root.to_str().unwrap().into(),
                file.to_str().unwrap().into(),
            ],
        );
        let requests = invoke("take_shell_requests", json!({}));
        assert_eq!(requests, json!([{"action":"organize","paths":[root,file]}]));
        assert_eq!(invoke("take_shell_requests", json!({})), json!([]));
        let preview = invoke(
            "preview_shell_selection",
            json!({"paths":requests[0]["paths"]}),
        );
        assert_eq!(preview.as_array().unwrap().len(), 1);
        assert_eq!(preview[0]["sourcePath"], json!(file));
        assert_eq!(fs::read_to_string(&file).unwrap(), "groceries and coffee");
        assert_eq!(
            invoke("get_spending_insights", json!({}))["receiptCount"],
            0
        );
        let cleanup = invoke(
            "scan_cleanup_candidates",
            json!({"folderPaths":[root],"ageDays":0,"minBytes":1}),
        );
        assert_eq!(cleanup["groups"][0]["items"][0]["path"], json!(file));
        assert!(
            tauri::test::get_ipc_response(
                &window,
                invoke_request(
                    "trash_cleanup_items",
                    json!({"paths":[file],"scanId":cleanup["scanId"],"confirmed":false})
                )
            )
            .is_err()
        );
        assert!(file.exists());
        let (tx, rx) = std::sync::mpsc::channel();
        window.listen("index:completed", move |e| {
            let _ = tx.send(serde_json::from_str::<Value>(e.payload()).unwrap());
        });
        let run = || {
            let job = invoke("reindex_folder", json!({"folderPath":root}));
            let event = rx.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
            assert_eq!(event["jobId"], job["jobId"]);
            assert!(event.get("error").is_none(), "{event}");
        };
        let search = |q: &str| {
            invoke(
                "search_files",
                json!({"query":q,"mode":"Hybrid","filters":{"scopePaths":[root]}}),
            )
        };
        run();
        let first = search("groceries");
        assert_eq!(first["semanticAvailable"], false);
        assert_eq!(first["hits"].as_array().unwrap().len(), 1);
        invoke("set_ai_paused", json!({"scope":"all","paused":true}));
        assert_eq!(invoke("ai_status", json!({}))["paused"]["all"], true);
        run();
        assert_eq!(
            search("groceries")["hits"][0]["chunkId"],
            first["hits"][0]["chunkId"]
        );
        invoke("set_ai_paused", json!({"scope":"all","paused":false}));
        fs::write(&file, "stationery").unwrap();
        run();
        assert!(search("groceries")["hits"].as_array().unwrap().is_empty());
        assert_eq!(
            search("stationery")["hits"][0]["itemId"],
            first["hits"][0]["itemId"]
        );
        fs::remove_file(file).unwrap();
        run();
        assert!(search("stationery")["hits"].as_array().unwrap().is_empty());
    }

    #[test]
    #[cfg(windows)]
    #[ignore = "requires scripts/create_demo.py dependencies, Windows Speech and FFmpeg"]
    fn demo_folder_through_desktop_commands() {
        use serde_json::{Value, json};
        use tauri::Listener;
        let temp = tempfile::Builder::new()
            .prefix("filesmate_demo_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let call = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let kit = temp
            .path()
            .join("home")
            .join("Downloads")
            .join("FilesMate Demo");
        assert!(
            std::process::Command::new("py")
                .args(["-3", "../../../scripts/create_demo.py"])
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .arg(&kit)
                .status()
                .unwrap()
                .success()
        );
        let root = kit.join("Samples");
        let scan = call("scan_folder", json!({"folderPath":root,"recursive":true}));
        let proposals = scan["proposals"].as_array().unwrap();
        assert!(proposals.len() >= 25, "{}", scan["skipped"]);
        let paths = proposals
            .iter()
            .map(|p| &p["sourcePath"])
            .collect::<Vec<_>>();
        for template in [
            "{date}_{vendor}_{doc_type}_{subject}.{ext}",
            "Edited_{counter}_{original}.{ext}",
        ] {
            let names = call("preview_rename", json!({"paths":paths,"template":template}));
            let names = names["previews"].as_array().unwrap();
            assert_eq!(names.len(), paths.len());
            for item in names {
                let source = std::path::Path::new(item["sourcePath"].as_str().unwrap());
                let target = std::path::Path::new(item["proposedDestPath"].as_str().unwrap());
                assert_eq!(source.parent(), target.parent());
                assert_eq!(source.extension(), target.extension());
                assert!(source.exists());
                if template.starts_with("Edited") {
                    assert!(
                        target
                            .file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("Edited_"),
                        "{target:?}"
                    );
                }
            }
        }
        assert!(
            !proposals
                .iter()
                .any(|p| p["sourcePath"].as_str().unwrap().ends_with(".part"))
        );
        let photo = proposals
            .iter()
            .find(|p| p["sourcePath"].as_str().unwrap().ends_with("IMG_4432.jpg"))
            .unwrap();
        let source = root.join("Pictures/IMG_4432.jpg");
        let bytes = fs::read(&source).unwrap();
        let result = call("execute_batch", json!({"items":[photo["fileId"]]}));
        assert_eq!(result["succeeded"].as_array().unwrap().len(), 1, "{result}");
        assert!(!source.exists());
        call("undo_batch", json!({"batchId":result["batchId"]}));
        assert_eq!(fs::read(&source).unwrap(), bytes);

        let (tx, rx) = std::sync::mpsc::channel();
        window.listen("index:completed", move |event| {
            let _ = tx.send(serde_json::from_str::<Value>(event.payload()).unwrap());
        });
        let job = call("reindex_folder", json!({"folderPath":root}));
        let event = rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap();
        assert_eq!(event["jobId"], job["jobId"]);
        assert!(event.get("error").is_none(), "{event}");
        for query in ["Juniper", "marina", "greenhouse"] {
            let results = call(
                "search_files",
                json!({"query":query,"mode":"Hybrid","filters":{"scopePaths":[root]}}),
            );
            assert!(
                !results["hits"].as_array().unwrap().is_empty(),
                "missing {query}: {event}"
            );
        }
        let bills = root.join("Bills");
        let report = call(
            "get_spending_insights",
            json!({"folderFilter":bills,"fromDate":"2026-03-01","toDate":"2026-03-31"}),
        );
        assert_eq!(report["receiptCount"], 5, "{report}");
        for (currency, total) in [("EUR", "18.50"), ("INR", "123456.78"), ("USD", "1511.50")] {
            assert!(
                report["byCurrency"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["currency"] == currency && v["total"] == total),
                "{report}"
            );
        }
        for (cmd, name, count) in [
            ("export_receipts_csv", "receipts.csv", "exportedRows"),
            ("export_tax_pack_zip", "tax.zip", "includedFiles"),
        ] {
            let path = kit.join("Exports").join(name);
            let exported = call(cmd, json!({"folderFilter":bills,"destinationPath":path}));
            assert_eq!(exported[count], 5);
            assert!(fs::metadata(path).unwrap().len() > 0);
        }
        let pdf = root.join("Work/bundle.pdf");
        let preview = call("split_pdf_preview", json!({"pdfPath":pdf}));
        assert_eq!(preview["pageCount"], 4);
        let split = call(
            "split_pdf_execute",
            json!({"pdfPath":pdf,"outputDir":pdf.parent(),"sourceHash":preview["sourceHash"],"pageCount":4,
            "segments":[{"startPage":1,"endPage":2,"outputFilename":"Travel.pdf"},{"startPage":3,"endPage":4,"outputFilename":"Garden.pdf"}]}),
        );
        for path in split["createdPaths"].as_array().unwrap() {
            assert_eq!(
                call("split_pdf_preview", json!({"pdfPath":path}))["pageCount"],
                2
            );
        }
        assert!(root.join("Work/Travel.pdf").is_file());
        call("undo_batch", json!({"batchId":split["batchId"]}));
        assert!(!root.join("Work/Travel.pdf").exists() && pdf.is_file());
        let cleanup = call(
            "scan_cleanup_candidates",
            json!({"folderPaths":[root],"ageDays":90,"minBytes":1048576}),
        );
        for kind in ["photos", "duplicates", "large"] {
            assert!(
                cleanup["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|g| g["kind"] == kind),
                "{cleanup}"
            );
        }
        let copy = root.join("Cleanup/copy (2).txt");
        let moved = call(
            "organize_duplicates",
            json!({"scanId":cleanup["scanId"],"paths":[copy]}),
        );
        assert_eq!(moved["moved"], 1);
        assert!(!copy.exists());
        call("undo_batch", json!({"batchId":moved["batchId"]}));
        assert_eq!(
            fs::read(copy).unwrap(),
            fs::read(root.join("Cleanup/original.txt")).unwrap()
        );
    }

    #[test]
    fn content_names_resolve_duplicates_then_approve_and_undo() {
        use serde_json::{Value, json};
        let temp = tempfile::Builder::new()
            .prefix("filesmate_names_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let call = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let root = temp.path().join("home").join("Downloads");
        let files = [root.join("one.txt"), root.join("two.txt")];
        for (i, path) in files.iter().enumerate() {
            fs::write(path, format!("# Garden planning notes\nPart {i}")).unwrap();
        }
        let preview = call(
            "preview_rename",
            json!({"paths":files,"template":"new_{counter}.{ext}"}),
        );
        let mut ids = Vec::new();
        let mut names = std::collections::HashSet::new();
        for p in preview["previews"].as_array().unwrap() {
            let id = p["fileId"].clone();
            let update = call("suggest_content_name", json!({"fileId":id}));
            let path = std::path::PathBuf::from(update["proposedDestPath"].as_str().unwrap());
            assert_eq!(path.parent(), Some(root.as_path()));
            assert_eq!(path.extension().unwrap(), "txt");
            assert!(!path.exists());
            assert!(names.insert(path));
            ids.push(id);
        }
        assert_eq!(ids.len(), 2);
        assert!(files.iter().all(|p| p.exists()));
        let result = call("execute_batch", json!({"items":ids}));
        assert_eq!(result["succeeded"].as_array().unwrap().len(), 2, "{result}");
        assert!(names.iter().all(|p| p.exists()));
        call("undo_batch", json!({"batchId":result["batchId"]}));
        assert!(files.iter().all(|p| p.exists()));
        assert!(names.iter().all(|p| !p.exists()));
        assert_eq!(
            call(
                "delete_history",
                json!({"scope":{"batch":result["batchId"]}})
            ),
            1
        );
        assert_eq!(call("delete_history", json!({"scope":"all"})), 0);
        assert!(files.iter().all(|p| p.exists()));
    }

    #[test]
    fn year_folders_are_opt_in_for_scans_and_selected_files() {
        use serde_json::{Value, json};
        use std::path::Path;
        let temp = tempfile::Builder::new()
            .prefix("filesmate_years_")
            .tempdir()
            .unwrap();
        let core = test_core(&temp);
        let parent = temp.path().join("home").join("Downloads");
        let root = std::path::PathBuf::from(
            core.create_practice_folder(Some(&parent))
                .unwrap()
                .folder_path,
        );
        let app = build_mock_app(core);
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let call = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let photo = root.join("IMG_4821.jpg");
        let photos = root.join("Images/Photos");
        let selected = |mode: &str| {
            let preview = call(
                "preview_shell_selection",
                json!({"paths":[photo], "previewMode":mode}),
            );
            std::path::PathBuf::from(preview[0]["proposedDestPath"].as_str().unwrap())
        };
        assert_eq!(selected("organize"), photos.join("IMG_4821.jpg"));
        for enabled in [true, false] {
            call(
                "update_settings",
                json!({"patch":{"organizeByYear":enabled}}),
            );
            assert_eq!(
                call("get_settings", json!({}))["settings"]["organizeByYear"],
                enabled
            );
            let expected = if enabled {
                photos.join("2026")
            } else {
                photos.clone()
            };
            assert_eq!(selected("organize"), expected.join("IMG_4821.jpg"));
            assert_eq!(selected("rename").parent(), Some(root.as_path()));
            let scan: ScanFolderResponse = invoke_json(
                &window,
                "scan_folder",
                json!({"folderPath":root, "previewMode":"both"}),
            );
            let item = scan
                .proposals
                .iter()
                .find(|p| p.category == FileCategory::Photo)
                .unwrap();
            assert_eq!(
                Path::new(&item.proposed_dest_path).parent(),
                Some(expected.as_path())
            );
        }
    }

    #[test]
    fn organize_never_renames_when_destination_becomes_occupied_after_preview() {
        use serde_json::{Value, json};
        let temp = tempfile::Builder::new()
            .prefix("filesmate_organize_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let root = temp.path().join("home").join("Downloads");
        let file = root.join("Coffee receipt.txt");
        fs::write(&file, b"RECEIPT\nCoffee Shop\nTotal: $4.50").unwrap();
        let preview: Value = invoke_json(
            &window,
            "preview_shell_selection",
            json!({"paths":[file], "previewMode":"organize"}),
        );
        let dest = std::path::Path::new(preview[0]["proposedDestPath"].as_str().unwrap());
        assert_eq!(file.file_name(), dest.file_name());
        assert_ne!(file.parent(), dest.parent());
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(dest, b"occupied").unwrap();
        let result: Value = invoke_json(
            &window,
            "execute_batch",
            json!({"items":[preview[0]["fileId"]]}),
        );
        assert_eq!(result["succeeded"], json!([]));
        assert_eq!(result["failed"].as_array().unwrap().len(), 1);
        assert!(file.exists());
        assert_eq!(fs::read(dest).unwrap(), b"occupied");
    }

    #[test]
    fn review_rename_inspect_and_undo_through_main_window() {
        use serde_json::{Value, json};
        let temp = tempfile::Builder::new()
            .prefix("filesmate_review_")
            .tempdir()
            .unwrap();
        let app = build_mock_app(test_core(&temp));
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let call = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let root = temp.path().join("home").join("Downloads");
        let file = root.join("old.txt");
        fs::write(&file, b"paper clips").unwrap();
        let list = call("list_directory", json!({"path":root}));
        assert_eq!(list["entries"][0]["name"], "old.txt");
        let inspect = call("get_file_inspector", json!({"path":file}));
        assert!(
            inspect["extractedSummary"]
                .as_str()
                .unwrap()
                .contains("paper clips")
        );
        let preview = || {
            call(
                "preview_rename",
                json!({"paths":[file],"template":"new_{original}.{ext}"}),
            )["previews"][0]["fileId"]
                .clone()
        };
        let stale = preview();
        fs::write(&file, b"staples").unwrap();
        let apply = |id: Value| call("execute_batch", json!({"items":[id]}));
        let failed = apply(stale);
        assert_eq!(failed["failed"].as_array().unwrap().len(), 1, "{failed}");
        assert!(file.exists());
        let id = preview();
        call(
            "resolve_conflict",
            json!({"operationId":id,"strategy":"RenameCustom","customName":"edited.txt"}),
        );
        let result = apply(id);
        assert_eq!(result["succeeded"].as_array().unwrap().len(), 1, "{result}");
        let dest = root.join("edited.txt");
        assert!(dest.exists());
        let details = call("get_batch_details", json!({"batchId":result["batchId"]}));
        assert_eq!(details["operations"][0]["destPath"], json!(dest));
        fs::write(&file, b"occupied").unwrap();
        let blocked = call("undo_batch", json!({"batchId":result["batchId"]}));
        assert_eq!(
            blocked["conflicts"][0]["conflict"]["kind"],
            "sourceOccupied"
        );
        let restored = call(
            "undo_operation",
            json!({"operationId":details["operations"][0]["opId"],"options":{"allowModified":false,"onSourceConflict":"restoreWithSuffix"}}),
        );
        assert_eq!(
            restored["restored"][0]["usedSuffixFallback"], true,
            "{restored}"
        );
        assert_eq!(fs::read(file).unwrap(), b"occupied");
    }

    #[test]
    fn watched_folders_persist_pause_and_queue_then_apply_after_opt_in() {
        use serde_json::{Value, json};
        let temp = tempfile::Builder::new()
            .prefix("filesmate_watch_")
            .tempdir()
            .unwrap();
        let core = test_core(&temp);
        let app = build_mock_app(core.clone());
        let window = app.get_webview_window("main").unwrap_or_else(|| {
            WebviewWindowBuilder::new(&app, "main", WebviewUrl::default())
                .build()
                .unwrap()
        });
        let call = |cmd: &str, args: Value| invoke_json::<Value>(&window, cmd, args);
        let root = temp.path().join("home").join("Downloads");
        let file = root.join("report.txt");
        call(
            "upsert_rule",
            json!({"rule":{"name":"Reports","conditions":{"extIn":["txt"]},"action":{"targetFolderTemplate":"Reports","autoApply":true}}}),
        );
        for mode in ["queueOnly", "autoApplyHighConfidence"] {
            let folder = call(
                "add_watched_folder",
                json!({"folderPath":root,"mode":mode,"settleMs":1000}),
            )["folder"]
                .clone();
            let id = &folder["folderId"];
            call("set_watcher_paused", json!({"paused":true,"folderId":id}));
            assert!(crate::events::Workspace::open(&core).config.folders[0].paused);
            call("set_watcher_paused", json!({"paused":false,"folderId":id}));
            fs::write(&file, b"quarterly report").unwrap();
            let start = std::time::Instant::now();
            loop {
                tauri::async_runtime::block_on(crate::events::tick(app.handle())).unwrap();
                let queue = call("list_review_queue", json!({}));
                if mode == "queueOnly" && !queue["proposals"].as_array().unwrap().is_empty() {
                    assert!(file.exists());
                    break;
                }
                if mode != "queueOnly" && !file.exists() {
                    let latest = call("list_history_batches", json!({"limit":1,"offset":0}));
                    let report = call(
                        "undo_batch",
                        json!({"batchId":latest["batches"][0]["batchId"]}),
                    );
                    assert!(file.exists(), "{report}");
                    for _ in 0..21 {
                        std::thread::sleep(std::time::Duration::from_millis(60));
                        tauri::async_runtime::block_on(crate::events::tick(app.handle())).unwrap();
                    }
                    assert!(file.exists());
                    break;
                }
                assert!(start.elapsed().as_secs() < 8, "{mode} {queue}");
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            assert_eq!(
                call("remove_watched_folder", json!({"folderId":id}))["removed"],
                true
            );
            assert_eq!(
                call("get_watcher_status", json!({}))["status"]["queueCount"],
                0
            );
        }
    }

    #[test]
    fn unauthorized_window_is_rejected_by_tauri_acl_for_all_commands() {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_tauri_acl_")
            .tempdir()
            .expect("tempdir");
        let core = test_core(&temp);
        let app = build_mock_app(core);

        let untrusted = WebviewWindowBuilder::new(&app, "untrusted", WebviewUrl::default())
            .build()
            .expect("build unauthorized window for ACL test");

        for (cmd, payload) in [
            ("app_ping", serde_json::json!({})),
            ("pick_folder", serde_json::json!({})),
            (
                "check_path_safety",
                serde_json::json!({ "path": "/etc/passwd" }),
            ),
            (
                "list_history_batches",
                serde_json::json!({ "limit": 10, "offset": 0 }),
            ),
            (
                "scan_folder",
                serde_json::json!({ "folderPath": "/tmp", "recursive": false }),
            ),
            (
                "preview_rename",
                serde_json::json!({ "paths": [], "template": "{original}.{ext}" }),
            ),
            ("create_practice_folder", serde_json::json!({})),
            ("list_rules", serde_json::json!({})),
            (
                "upsert_rule",
                serde_json::json!({
                    "rule": {
                        "name": "Untrusted",
                        "enabled": true,
                        "conditions": { "extIn": ["pdf"] },
                        "action": { "targetFolderTemplate": "Docs", "autoApply": false }
                    }
                }),
            ),
            ("delete_rule", serde_json::json!({ "ruleId": "r1" })),
            ("reorder_rules", serde_json::json!({ "orderedRuleIds": [] })),
            (
                "test_rule_against_folder",
                serde_json::json!({
                    "folderPath": "/tmp",
                    "rule": {
                        "name": "Untrusted",
                        "enabled": true,
                        "conditions": { "extIn": ["pdf"] },
                        "action": { "targetFolderTemplate": "Docs", "autoApply": false }
                    }
                }),
            ),
            ("get_worker_health", serde_json::json!({})),
            ("restart_worker", serde_json::json!({})),
            ("search_files", serde_json::json!({})),
            ("reindex_folder", serde_json::json!({})),
            ("get_hardware_profile", serde_json::json!({})),
            ("list_model_packs", serde_json::json!({})),
            ("download_model_pack", serde_json::json!({})),
            ("cancel_model_download", serde_json::json!({})),
            ("delete_model_pack", serde_json::json!({})),
            ("pick_files", serde_json::json!({})),
            ("cancel_job", serde_json::json!({})),
            ("list_directory", serde_json::json!({})),
            ("get_file_inspector", serde_json::json!({})),
            ("get_batch_details", serde_json::json!({})),
            ("undo_batch", serde_json::json!({})),
            ("delete_history", serde_json::json!({"scope":"all"})),
            ("undo_operation", serde_json::json!({})),
            ("execute_batch", serde_json::json!({})),
            ("resolve_conflict", serde_json::json!({})),
            ("suggest_content_name", serde_json::json!({})),
            ("list_review_queue", serde_json::json!({})),
            ("reject_proposals", serde_json::json!({})),
            ("list_watched_folders", serde_json::json!({})),
            ("get_watcher_status", serde_json::json!({})),
            ("add_watched_folder", serde_json::json!({})),
            ("remove_watched_folder", serde_json::json!({})),
            ("set_watcher_paused", serde_json::json!({})),
            ("get_settings", serde_json::json!({})),
            ("update_settings", serde_json::json!({})),
            ("ai_status", serde_json::json!({})),
            ("set_ai_paused", serde_json::json!({})),
            ("split_pdf_preview", serde_json::json!({})),
            ("split_pdf_execute", serde_json::json!({})),
            ("get_spending_insights", serde_json::json!({})),
            ("pick_export_path", serde_json::json!({})),
            ("export_receipts_csv", serde_json::json!({})),
            ("export_tax_pack_zip", serde_json::json!({})),
            ("scan_cleanup_candidates", serde_json::json!({})),
            ("organize_duplicates", serde_json::json!({})),
            ("trash_cleanup_items", serde_json::json!({})),
            ("set_context_menu", serde_json::json!({})),
            ("take_shell_requests", serde_json::json!({})),
            ("preview_shell_selection", serde_json::json!({})),
        ] {
            let err = tauri::test::get_ipc_response(&untrusted, invoke_request(cmd, payload))
                .expect_err(&format!(
                    "command `{cmd}` MUST be rejected by Tauri v2 ACL for unauthorized window `untrusted`"
                ));
            let err_text = format!("{err:?}").to_lowercase();
            assert!(
                err_text.contains("not allowed")
                    || err_text.contains("permission")
                    || err_text.contains("acl"),
                "expected ACL/permission rejection for `{cmd}`, got: {err_text}"
            );
        }
    }
}
