use std::env;
use std::path::PathBuf;

use filesmate_core::domain::AppError;

/// Packaging smoke check: require a real protocol round trip, without opening
/// the user's journal, touching their model store or starting a GUI.
pub fn check_worker() -> Result<(), AppError> {
    let tmp = tempfile::tempdir()?;
    let worker = filesmate_core::extract::WorkerPool::new(
        resolve_worker_binary_path()?,
        tmp.path().join("quarantine.json"),
    )?;
    let path = tmp.path().join("worker-check.txt");
    std::fs::write(&path, "FilesMate worker check")?;
    let runtime = tokio::runtime::Runtime::new()?;
    let reply = runtime.block_on(worker.extract(&path));
    // Close the worker's pipes before the runtime waits on its stderr drain.
    runtime.block_on(worker.shutdown())?;
    let reply = reply?;
    if reply.text.trim() != "FilesMate worker check" {
        return Err(AppError::WorkerCrashed("Unexpected worker response".into()));
    }
    Ok(())
}

#[cfg(debug_assertions)]
pub const WORKER_BIN_ENV_VAR: &str = "FILESMATE_WORKER_BIN";

fn worker_exe_name() -> &'static str {
    #[cfg(windows)]
    {
        "filesmate-worker.exe"
    }
    #[cfg(not(windows))]
    {
        "filesmate-worker"
    }
}

fn worker_triple_exe_name() -> Option<String> {
    let triple = option_env!("TAURI_ENV_TARGET_TRIPLE")?;
    #[cfg(windows)]
    {
        Some(format!("filesmate-worker-{triple}.exe"))
    }
    #[cfg(not(windows))]
    {
        Some(format!("filesmate-worker-{triple}"))
    }
}

/// Resolve the real `filesmate-worker` sidecar executable across packaged Tauri bundles,
/// `tauri dev` / `cargo run`, and `cargo test` harnesses.
pub fn resolve_worker_binary_path() -> Result<PathBuf, AppError> {
    let mut searched: Vec<PathBuf> = Vec::new();

    // 1. Explicit test/dev override via environment variable.
    #[cfg(debug_assertions)]
    if let Ok(raw) = env::var(WORKER_BIN_ENV_VAR) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_absolute() && p.is_file() {
                return Ok(p);
            }
            searched.push(p);
        }
    }

    // 2. Adjacent to the running desktop executable (canonical Tauri externalBin location
    //    in packaged builds and `cargo run` / `tauri dev`).
    if let Ok(exe) = env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let adjacent = exe_dir.join(worker_exe_name());
        if adjacent.is_file() {
            return Ok(adjacent);
        }
        searched.push(adjacent);

        if let Some(triple_name) = worker_triple_exe_name() {
            let adjacent_triple = exe_dir.join(triple_name);
            if adjacent_triple.is_file() {
                return Ok(adjacent_triple);
            }
            searched.push(adjacent_triple);
        }

        // 3. Parent of `target/<profile>/deps/` during `cargo test`.
        #[cfg(test)]
        if let Some(parent_dir) = exe_dir.parent() {
            let parent_bin = parent_dir.join(worker_exe_name());
            if parent_bin.is_file() {
                return Ok(parent_bin);
            }
            searched.push(parent_bin);
        }
    }

    // 4. Build-staged sidecar path emitted by `build.rs` (development / test fallback).
    #[cfg(any(test, debug_assertions))]
    if let Some(staged) = option_env!("FILESMATE_WORKER_SIDECAR_PATH") {
        let p = PathBuf::from(staged);
        if p.is_file() {
            return Ok(p);
        }
        searched.push(p);
    }

    let formatted = searched
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(AppError::FileNotFound(format!(
        "filesmate-worker sidecar executable not found (searched: {formatted})"
    )))
}
