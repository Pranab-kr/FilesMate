pub mod commands;

use std::sync::Arc;

use filesmate_core::FilesMateCore;

/// Managed Tauri state wrapping the thread-safe headless `FilesMateCore` engine.
pub struct AppState {
    core: Arc<FilesMateCore>,
}

impl AppState {
    pub fn new(core: Arc<FilesMateCore>) -> Self {
        Self { core }
    }

    pub fn core(&self) -> Arc<FilesMateCore> {
        Arc::clone(&self.core)
    }
}

/// Register managed state and Phase 1 IPC handlers on any Tauri `Builder<R>`
/// (shared between the production runtime and `tauri::test::mock_builder()`).
pub fn configure_builder<R: tauri::Runtime>(
    builder: tauri::Builder<R>,
    core: Arc<FilesMateCore>,
) -> tauri::Builder<R> {
    builder
        .manage(AppState::new(core))
        .invoke_handler(tauri::generate_handler![
            commands::app_ping,
            commands::check_path_safety,
            commands::list_history_batches,
        ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let core = Arc::new(
        FilesMateCore::open_default()
            .expect("failed to initialize FilesMateCore and reconcile journal.db"),
    );

    configure_builder(tauri::Builder::default(), core)
        .run(tauri::generate_context!())
        .expect("error while running FilesMate desktop application");
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use filesmate_core::FilesMateCore;
    use filesmate_core::config::AppPaths;
    use filesmate_core::domain::{
        DecisionTrace, FileCategory, FileId, Proposal, RoutingDecision, SafetyBlockReason,
        SafetyCheckResult,
    };
    use filesmate_core::journal::MoveRequest;
    use filesmate_core::safety::{FileSafety, FileSafetyEnvironment};
    use tauri::ipc::{CallbackFn, InvokeBody};
    use tauri::webview::InvokeRequest;
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
    use tempfile::TempDir;

    use crate::commands::{AppPingResponse, ListHistoryBatchesResponse};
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
        let ping: AppPingResponse = tauri::test::get_ipc_response(
            &main_window,
            invoke_request("app_ping", serde_json::json!({})),
        )
        .map(|body| serde_json::from_value(body.deserialize().expect("json")).expect("ping dto"))
        .expect("main window must be allowed to invoke app_ping");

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

        let blocked: SafetyCheckResult = tauri::test::get_ipc_response(
            &main_window,
            invoke_request(
                "check_path_safety",
                serde_json::json!({ "path": protected }),
            ),
        )
        .map(|body| serde_json::from_value(body.deserialize().expect("json")).expect("safety dto"))
        .expect("main window must be allowed to invoke check_path_safety");

        assert!(!blocked.allowed);
        assert!(matches!(
            blocked.reason,
            Some(SafetyBlockReason::ProtectedOsSubtree { .. })
        ));

        // 2b. check_path_safety — safe user workspace file allowed
        let watched_root = temp.path().join("home").join("Downloads");
        let sample_file = watched_root.join("invoice.pdf");
        fs::write(&sample_file, b"sample invoice content").expect("write sample file");

        let allowed: SafetyCheckResult = tauri::test::get_ipc_response(
            &main_window,
            invoke_request(
                "check_path_safety",
                serde_json::json!({
                    "path": sample_file.to_string_lossy(),
                    "watchedRoot": watched_root.to_string_lossy()
                }),
            ),
        )
        .map(|body| serde_json::from_value(body.deserialize().expect("json")).expect("safety dto"))
        .expect("main window safety check on valid file must succeed");

        assert!(allowed.allowed);
        assert!(allowed.reason.is_none());

        // 3. list_history_batches — empty initially
        let empty_history: ListHistoryBatchesResponse = tauri::test::get_ipc_response(
            &main_window,
            invoke_request(
                "list_history_batches",
                serde_json::json!({ "limit": 20, "offset": 0 }),
            ),
        )
        .map(|body| serde_json::from_value(body.deserialize().expect("json")).expect("history dto"))
        .expect("main window must be allowed to invoke list_history_batches");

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

        let populated_history: ListHistoryBatchesResponse = tauri::test::get_ipc_response(
            &main_window,
            invoke_request(
                "list_history_batches",
                serde_json::json!({ "limit": 20, "offset": 0 }),
            ),
        )
        .map(|body| serde_json::from_value(body.deserialize().expect("json")).expect("history dto"))
        .expect("populated list_history_batches must succeed");

        assert_eq!(populated_history.total, 1);
        assert_eq!(populated_history.batches.len(), 1);
        assert_eq!(populated_history.batches[0].committed_ops, 2); // mkdir + move
    }

    #[test]
    fn unauthorized_window_is_rejected_by_tauri_acl() {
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
            (
                "check_path_safety",
                serde_json::json!({ "path": "/etc/passwd" }),
            ),
            (
                "list_history_batches",
                serde_json::json!({ "limit": 10, "offset": 0 }),
            ),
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
