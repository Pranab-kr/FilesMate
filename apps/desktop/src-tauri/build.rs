use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const COMMANDS: &[&str] = &[
    // Phase 1
    "app_ping",
    "check_path_safety",
    "list_history_batches",
    // Phase 2
    "pick_folder",
    "scan_folder",
    "preview_rename",
    "create_practice_folder",
    "list_rules",
    "upsert_rule",
    "delete_rule",
    "reorder_rules",
    "test_rule_against_folder",
    "get_worker_health",
    "restart_worker",
    // Phase 3
    "search_files",
    "reindex_folder",
    "get_hardware_profile",
    "list_model_packs",
    "download_model_pack",
    "cancel_model_download",
    "delete_model_pack",
    // Phase 4
    "pick_files",
    "cancel_job",
    "list_directory",
    "get_file_inspector",
    "get_batch_details",
    "undo_batch",
    "delete_history",
    "undo_operation",
    "execute_batch",
    "resolve_conflict",
    "suggest_content_name",
    "list_review_queue",
    "reject_proposals",
    "list_watched_folders",
    "get_watcher_status",
    "add_watched_folder",
    "remove_watched_folder",
    "set_watcher_paused",
    "get_settings",
    "update_settings",
    // Phase 5
    "ai_status",
    "set_ai_paused",
    "split_pdf_preview",
    "split_pdf_execute",
    // Phase 6
    "get_spending_insights",
    "export_receipts_csv",
    "export_tax_pack_zip",
    "pick_export_path",
    "scan_cleanup_candidates",
    "organize_duplicates",
    "trash_cleanup_items",
    "set_context_menu",
    "take_shell_requests",
    "preview_shell_selection",
];

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by Cargo"),
    );
    let repo_root = manifest_dir
        .join("..")
        .join("..")
        .join("..")
        .canonicalize()
        .expect("resolve FilesMate workspace root from apps/desktop/src-tauri");

    let target = env::var("TARGET").expect("TARGET must be set by Cargo");
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());

    let staged_sidecar = ensure_worker_sidecar_staged(&manifest_dir, &repo_root, &target, &profile);
    println!(
        "cargo:rustc-env=FILESMATE_WORKER_SIDECAR_PATH={}",
        staged_sidecar.display()
    );

    // Recompile the Windows icon resource even on an incremental, icon-only build.
    println!("cargo:rerun-if-changed=icons");
    let app_manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    let attributes = tauri_build::Attributes::new().app_manifest(app_manifest);
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("failed to run tauri-build with explicit AppManifest commands: {error:#}");
    }
}

/// Ensure the real `filesmate-worker` binary is staged under
/// `apps/desktop/src-tauri/binaries/filesmate-worker-<target>[.exe]` before `tauri_build`
/// validates and copies `bundle.externalBin`.
///
/// Cargo's outer build holds the workspace target lock. Use a separate target directory
/// for the worker and let Cargo track its dependencies and incremental artifacts.
fn ensure_worker_sidecar_staged(
    manifest_dir: &Path,
    repo_root: &Path,
    target: &str,
    profile: &str,
) -> PathBuf {
    let worker_crate = repo_root.join("crates").join("filesmate-worker");
    let worker_api_crate = repo_root.join("crates").join("filesmate-worker-api");
    let worker_manifest = worker_crate.join("Cargo.toml");

    for input in [
        repo_root.join("Cargo.toml"),
        repo_root.join("Cargo.lock"),
        worker_manifest.clone(),
        worker_crate.join("src"),
        worker_api_crate.join("Cargo.toml"),
        worker_api_crate.join("src"),
    ] {
        println!("cargo:rerun-if-changed={}", input.display());
    }

    let exe_suffix = if target.contains("windows") {
        ".exe"
    } else {
        ""
    };
    let binaries_dir = manifest_dir.join("binaries");
    fs::create_dir_all(&binaries_dir).expect("create apps/desktop/src-tauri/binaries directory");

    let staged_path = binaries_dir.join(format!("filesmate-worker-{target}{exe_suffix}"));

    let cargo_bin = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let worker_target_dir = repo_root.join("target").join("worker-sidecar");

    let mut cmd = Command::new(cargo_bin);
    cmd.current_dir(repo_root)
        // Strip outer wrapper/flag env vars (e.g., clippy-driver, -D warnings, jobserver tokens)
        // so compiling the worker executable succeeds identically under `cargo clippy`, `test`, and `build`.
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_MAKEFLAGS")
        .env_remove("CARGO_TARGET_DIR")
        .arg("build")
        .arg("--locked")
        .arg("--manifest-path")
        .arg(&worker_manifest)
        .arg("--target-dir")
        .arg(&worker_target_dir)
        .arg("--target")
        .arg(target);

    if profile == "release" {
        cmd.arg("--release");
    }

    let status = cmd
        .status()
        .expect("failed to invoke cargo build for filesmate-worker sidecar");
    if !status.success() {
        panic!("building filesmate-worker sidecar failed with status {status}");
    }

    let built_path = worker_target_dir
        .join(target)
        .join(profile)
        .join(format!("filesmate-worker{exe_suffix}"));
    assert!(
        built_path.exists(),
        "expected compiled filesmate-worker binary at {}",
        built_path.display()
    );

    let tmp_path = binaries_dir.join(format!(
        ".filesmate-worker-{target}.{}.tmp{exe_suffix}",
        std::process::id()
    ));
    fs::copy(&built_path, &tmp_path).expect("copy filesmate-worker to temporary sidecar path");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&tmp_path, perms).expect("set executable bit on staged worker");
    }

    fs::rename(&tmp_path, &staged_path).expect("atomically stage filesmate-worker sidecar");
    staged_path
}
