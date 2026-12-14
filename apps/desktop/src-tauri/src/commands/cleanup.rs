use super::search::blocking;
use crate::{AppState, events};
use filesmate_core::{
    domain::{ApiError, AppError},
    insights::cleanup::{self, Scan, TrashReport},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{AppHandle, Runtime, State};

#[tauri::command]
pub async fn scan_cleanup_candidates(
    state: State<'_, AppState>,
    folder_paths: Vec<PathBuf>,
    age_days: Option<u64>,
    min_bytes: Option<u64>,
    categories: Option<Vec<String>>,
) -> Result<Value, ApiError> {
    let core = state.core();
    let worker = state.worker();
    let handle = tokio::runtime::Handle::current();
    let (scan, result) = blocking(move || {
        let mut scan = handle.block_on(cleanup::scan(
            &core,
            &worker,
            &folder_paths,
            age_days.unwrap_or(90),
            min_bytes.unwrap_or(100 * 1024 * 1024),
        ))?;
        if let Some(categories) = categories {
            scan.groups
                .retain(|g| categories.iter().any(|c| c == g.kind));
            scan.total_reclaimable_bytes = scan
                .groups
                .iter()
                .flat_map(|g| {
                    g.items
                        .iter()
                        .skip(usize::from(matches!(g.kind, "photos" | "duplicates")))
                })
                .map(|i| i.size)
                .sum();
        }
        let result = serde_json::to_value(&scan)?;
        Ok((scan, result))
    })
    .await?;
    *state.cleanup.lock().unwrap() = Some(Arc::new(scan));
    Ok(result)
}
fn snapshot(state: &AppState, id: &str) -> Result<Arc<Scan>, ApiError> {
    state
        .cleanup
        .lock()
        .unwrap()
        .as_ref()
        .filter(|s| s.scan_id == id)
        .cloned()
        .ok_or_else(|| AppError::ValidationError("Analyze the folder again.".into()).into())
}
#[tauri::command]
pub async fn organize_duplicates<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    scan_id: String,
    paths: Vec<PathBuf>,
) -> Result<Value, ApiError> {
    let scan = snapshot(&state, &scan_id)?;
    let core = state.core();
    let workspace = state.workspace.clone();
    let result = blocking(move || {
        let mut ws = workspace.lock().unwrap();
        let result = scan.organize(&core, &paths)?;
        for op in &result.succeeded {
            ws.remember(Path::new(&op.dest_path));
            ws.queue.retain(|_, p| p.source_path != op.source_path);
        }
        Ok(json!({
            "batchId": result.batch.batch_id,
            "moved": result.succeeded.len(),
            "failed": result.failed.len() + result.manual_review.len()
        }))
    })
    .await?;
    events::changed(&app);
    Ok(result)
}
#[tauri::command]
pub async fn trash_cleanup_items<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    scan_id: String,
    paths: Vec<PathBuf>,
    confirmed: bool,
) -> Result<TrashReport, ApiError> {
    let scan = snapshot(&state, &scan_id)?;
    let core = state.core();
    let workspace = state.workspace.clone();
    let result = blocking(move || {
        let mut ws = workspace.lock().unwrap();
        let result = scan.trash(&core, &paths, confirmed)?;
        ws.queue.retain(|_, p| {
            !paths
                .iter()
                .any(|f| f == Path::new(&p.source_path) && !f.exists())
        });
        Ok(result)
    })
    .await?;
    events::changed(&app);
    Ok(result)
}
