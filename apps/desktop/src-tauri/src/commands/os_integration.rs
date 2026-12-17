use super::search::blocking;
use crate::{
    AppState,
    os_integration::{self, Request},
};
use filesmate_core::{
    domain::{ApiError, AppError, Proposal},
    pipeline,
};
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub async fn set_context_menu(manager: String, enabled: bool) -> Result<(), ApiError> {
    blocking(move || Ok(os_integration::configure(&manager, enabled)?)).await
}

#[tauri::command]
pub fn take_shell_requests(state: State<'_, AppState>) -> Vec<Request> {
    std::mem::take(&mut *state.shell.lock().unwrap())
}

#[tauri::command]
pub async fn preview_shell_selection(
    state: State<'_, AppState>,
    paths: Vec<PathBuf>,
    template: Option<String>,
    preview_mode: Option<pipeline::PreviewMode>,
) -> Result<Vec<Proposal>, ApiError> {
    let core = state.core();
    let worker = state.worker();
    if !(1..=1000).contains(&paths.len()) {
        return Err(AppError::ValidationError("Select up to 1,000 paths.".into()).into());
    }
    let proposals = pipeline::preview_shell_selection(
        &core,
        &worker,
        paths,
        template.as_deref(),
        preview_mode.unwrap_or_default(),
    )
    .await?;
    state.workspace.lock().unwrap().stage(&proposals);
    Ok(proposals)
}
