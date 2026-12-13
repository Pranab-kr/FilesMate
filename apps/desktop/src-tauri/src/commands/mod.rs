use std::path::PathBuf;

use filesmate_core::FilesMateCore;
use filesmate_core::domain::{ApiError, ApiErrorCode, BatchSummary, SafetyCheckResult};
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::AppState;

const MAX_HISTORY_LIMIT: u32 = 500;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppPingResponse {
    pub app_version: String,
    pub core_version: String,
    pub platform: String,
    pub journal_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListHistoryBatchesResponse {
    pub batches: Vec<BatchSummary>,
    pub total: u64,
}

fn current_platform() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        std::env::consts::OS
    }
}

#[tauri::command]
pub async fn app_ping(state: State<'_, AppState>) -> Result<AppPingResponse, ApiError> {
    let core = state.core();
    let journal_ready =
        tokio::task::spawn_blocking(move || core.journal().is_wal_ready().unwrap_or(false))
            .await
            .map_err(|err| {
                ApiError::new(ApiErrorCode::Internal, format!("ping task failed: {err}"))
            })?;

    Ok(AppPingResponse {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        core_version: FilesMateCore::core_version().to_string(),
        platform: current_platform().to_string(),
        journal_ready,
    })
}

#[tauri::command]
pub async fn check_path_safety(
    state: State<'_, AppState>,
    path: String,
    watched_root: Option<String>,
) -> Result<SafetyCheckResult, ApiError> {
    let trimmed_path = path.trim().to_string();
    if trimmed_path.is_empty() {
        return Err(ApiError::new(
            ApiErrorCode::ValidationError,
            "path must not be empty",
        ));
    }

    let trimmed_root = watched_root
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let core = state.core();
    tokio::task::spawn_blocking(move || {
        let target_path = PathBuf::from(&trimmed_path);
        match trimmed_root {
            Some(root) => core.safety().check_path(&target_path, &PathBuf::from(root)),
            None => core.safety().check_standalone_path(&target_path),
        }
    })
    .await
    .map_err(|err| {
        ApiError::new(
            ApiErrorCode::Internal,
            format!("safety check task failed: {err}"),
        )
    })
}

#[tauri::command]
pub async fn list_history_batches(
    state: State<'_, AppState>,
    limit: u32,
    offset: u32,
    query: Option<String>,
) -> Result<ListHistoryBatchesResponse, ApiError> {
    let clamped_limit = limit.min(MAX_HISTORY_LIMIT);
    let cleaned_query = query
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let core = state.core();
    let (batches, total) = tokio::task::spawn_blocking(move || {
        core.journal()
            .list_history_batches(clamped_limit, offset, cleaned_query.as_deref())
    })
    .await
    .map_err(|err| {
        ApiError::new(
            ApiErrorCode::Internal,
            format!("history query task failed: {err}"),
        )
    })?
    .map_err(ApiError::from)?;

    Ok(ListHistoryBatchesResponse { batches, total })
}
