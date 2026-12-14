use super::search::blocking;
use crate::AppState;
use filesmate_core::domain::ApiError;
use filesmate_core::{ai::tier3, insights::pdf_split};
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub async fn ai_status(state: State<'_, AppState>) -> Result<tier3::Status, ApiError> {
    let core = state.core();
    blocking(move || Ok(tier3::status(core.paths()))).await
}

#[tauri::command]
pub async fn set_ai_paused(
    state: State<'_, AppState>,
    scope: String,
    paused: bool,
) -> Result<(), ApiError> {
    tier3::pause::set(state.core.paths(), &scope, paused)?;
    if paused && matches!(scope.as_str(), "all" | "vision") {
        state.media.unload().await;
    }
    Ok(())
}

#[tauri::command]
pub async fn split_pdf_preview(
    state: State<'_, AppState>,
    pdf_path: PathBuf,
) -> Result<pdf_split::Preview, ApiError> {
    let core = state.core();
    let worker = state.worker();
    let runtime = tokio::runtime::Handle::current();
    blocking(move || runtime.block_on(pdf_split::preview(&core, &worker, &pdf_path))).await
}

#[tauri::command]
pub async fn split_pdf_execute(
    state: State<'_, AppState>,
    pdf_path: PathBuf,
    output_dir: PathBuf,
    source_hash: String,
    page_count: u32,
    segments: Vec<pdf_split::Segment>,
) -> Result<pdf_split::SplitResult, ApiError> {
    let core = state.core();
    let worker = state.worker();
    let runtime = tokio::runtime::Handle::current();
    blocking(move || {
        runtime.block_on(pdf_split::execute(
            &core,
            &worker,
            &pdf_path,
            &output_dir,
            pdf_split::Preview {
                source_hash,
                page_count,
                segments,
            },
        ))
    })
    .await
}
