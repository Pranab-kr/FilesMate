#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use filesmate_core::config::AppPaths;
use filesmate_core::domain::{
    ConfidenceBand, DecisionTrace, FileCategory, FileId, Proposal, RoutingDecision,
};
use filesmate_core::journal::MoveRequest;
use filesmate_core::safety::{FileSafety, FileSafetyEnvironment};
use tempfile::TempDir;

/// Isolated filesystem sandbox whose directory name never starts with `.` (so FilesMate's
/// strict dotfile guard stays 100% active without false positives) and whose `FileSafety`
/// environment isolates fake home/appdata inside the sandbox while keeping all real OS
/// subtrees enforced.
pub struct TestSandbox {
    _temp: TempDir,
    pub root: PathBuf,
    pub app_paths: AppPaths,
    pub fake_home: PathBuf,
    pub downloads: PathBuf,
    pub desktop: PathBuf,
    pub workspace: PathBuf,
    pub safety: FileSafety,
}

impl TestSandbox {
    pub fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("filesmate_test_")
            .tempdir()
            .expect("create tempdir");
        let root = temp.path().to_path_buf();
        let app_data_root = root.join("app_data");
        let app_paths = AppPaths::from_override_root(&app_data_root);
        app_paths.ensure_dirs().expect("ensure app dirs");

        let fake_home = root.join("home");
        let downloads = fake_home.join("Downloads");
        let desktop = fake_home.join("Desktop");
        let workspace = fake_home.join("Workspace");
        let fake_roaming = fake_home.join("AppDataRoaming");
        let fake_local = fake_home.join("AppDataLocal");

        for d in [
            &fake_home,
            &downloads,
            &desktop,
            &workspace,
            &fake_roaming,
            &fake_local,
        ] {
            fs::create_dir_all(d).expect("create sandbox dir");
        }

        let env = FileSafetyEnvironment {
            home_dir: Some(fake_home.clone()),
            extra_app_data_subtrees: vec![fake_roaming, fake_local],
            extra_sensitive_subtrees: vec![fake_home.join(".ssh"), fake_home.join(".gnupg")],
            downloads_dir: Some(downloads.clone()),
            desktop_dir: Some(desktop.clone()),
        };

        let safety = FileSafety::with_environment(app_paths.clone(), env);

        Self {
            _temp: temp,
            root,
            app_paths,
            fake_home,
            downloads,
            desktop,
            workspace,
            safety,
        }
    }

    pub fn make_move_request(&self, source_path: &Path, dest_path: &Path) -> MoveRequest {
        let trace = DecisionTrace::minimal(
            FileCategory::Invoice,
            0.95,
            RoutingDecision::AutoApply,
            "{date}_{vendor}_{category}",
        );
        let proposal = Proposal {
            file_id: FileId::new(),
            source_path: source_path.to_string_lossy().into_owned(),
            proposed_dest_path: dest_path.to_string_lossy().into_owned(),
            category: FileCategory::Invoice,
            confidence: 0.95,
            confidence_band: ConfidenceBand::High,
            routing_decision: RoutingDecision::AutoApply,
            decision_trace: trace.clone(),
            warnings: Vec::new(),
            rule_id: None,
        };
        MoveRequest {
            source_path: source_path.to_path_buf(),
            dest_path: dest_path.to_path_buf(),
            proposal,
            decision_trace: trace,
        }
    }
}

pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

pub fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, bytes).expect("write test bytes");
}
