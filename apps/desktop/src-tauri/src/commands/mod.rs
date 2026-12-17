pub mod cleanup;
pub mod insights;
pub mod media;
pub mod os_integration;
pub mod search;
pub mod workspace;
use std::path::PathBuf;

use filesmate_core::FilesMateCore;
use filesmate_core::domain::{
    ApiError, ApiErrorCode, BatchSummary, PracticeFolderResult, Proposal, Rule, RuleDraft,
    SafetyCheckResult, ScanFolderResponse,
};
use filesmate_core::extract::{WorkerHealth, WorkerHealthStatus};
use filesmate_core::pipeline::ScanFolderOptions;
use serde::{Deserialize, Serialize};
use tauri::State;

use crate::AppState;

const MAX_HISTORY_LIMIT: u32 = 500;

#[tauri::command]
pub async fn pick_folder() -> Result<Option<String>, ApiError> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a folder")
        .pick_folder()
        .await
        .map(|folder| {
            folder.path().to_str().map(str::to_owned).ok_or_else(|| {
                ApiError::new(
                    ApiErrorCode::ValidationError,
                    "Folder path must be valid UTF-8",
                )
            })
        })
        .transpose()
}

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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRenameResponse {
    pub previews: Vec<Proposal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ListRulesResponse {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpsertRuleResponse {
    pub rule: Rule,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRuleResponse {
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReorderRulesResponse {
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TestRuleAgainstFolderResponse {
    pub matches: Vec<Proposal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RestartWorkerResponse {
    pub healthy: bool,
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

#[tauri::command]
pub async fn scan_folder(
    state: State<'_, AppState>,
    folder_path: String,
    recursive: Option<bool>,
    include_hidden: Option<bool>,
    rule_ids: Option<Vec<String>>,
    preview_mode: Option<filesmate_core::pipeline::PreviewMode>,
) -> Result<ScanFolderResponse, ApiError> {
    let trimmed = folder_path.trim().to_string();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            ApiErrorCode::ValidationError,
            "folderPath must not be empty",
        ));
    }

    let mut options = ScanFolderOptions::new(PathBuf::from(trimmed), recursive.unwrap_or(false));
    options.include_hidden = include_hidden.unwrap_or(false);
    options.rule_ids = rule_ids;
    options.preview_mode = preview_mode.unwrap_or_default();

    let core = state.core();
    let worker = state.worker();
    let result = core.scan_folder(&worker, options).await?;
    state.workspace.lock().unwrap().stage(&result.proposals);
    Ok(result)
}

#[tauri::command]
pub async fn preview_rename(
    state: State<'_, AppState>,
    paths: Vec<String>,
    template: String,
) -> Result<PreviewRenameResponse, ApiError> {
    let path_bufs: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let core = state.core();
    let worker = state.worker();
    let previews = core
        .preview_rename(&worker, &path_bufs, &template)
        .await
        .map_err(ApiError::from)?;

    state.workspace.lock().unwrap().stage(&previews);
    Ok(PreviewRenameResponse { previews })
}

#[tauri::command]
pub async fn create_practice_folder(
    state: State<'_, AppState>,
    parent_dir: Option<String>,
) -> Result<PracticeFolderResult, ApiError> {
    let cleaned_parent = match parent_dir {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(ApiError::new(
                    ApiErrorCode::ValidationError,
                    "parentDir must not be empty when provided",
                ));
            }
            Some(PathBuf::from(trimmed))
        }
        None => None,
    };

    let core = state.core();
    tokio::task::spawn_blocking(move || core.create_practice_folder(cleaned_parent.as_deref()))
        .await
        .map_err(|err| {
            ApiError::new(
                ApiErrorCode::Internal,
                format!("practice folder task failed: {err}"),
            )
        })?
        .map_err(ApiError::from)
}

#[tauri::command]
pub async fn list_rules(state: State<'_, AppState>) -> Result<ListRulesResponse, ApiError> {
    let core = state.core();
    let rules = tokio::task::spawn_blocking(move || core.rules().list_rules())
        .await
        .map_err(|err| {
            ApiError::new(
                ApiErrorCode::Internal,
                format!("list rules task failed: {err}"),
            )
        })?
        .map_err(ApiError::from)?;

    Ok(ListRulesResponse { rules })
}

#[tauri::command]
pub async fn upsert_rule(
    state: State<'_, AppState>,
    rule: RuleDraft,
) -> Result<UpsertRuleResponse, ApiError> {
    let core = state.core();
    let saved = tokio::task::spawn_blocking(move || core.rules().upsert_rule(rule))
        .await
        .map_err(|err| {
            ApiError::new(
                ApiErrorCode::Internal,
                format!("upsert rule task failed: {err}"),
            )
        })?
        .map_err(ApiError::from)?;

    Ok(UpsertRuleResponse { rule: saved })
}

#[tauri::command]
pub async fn delete_rule(
    state: State<'_, AppState>,
    rule_id: String,
) -> Result<DeleteRuleResponse, ApiError> {
    let core = state.core();
    let deleted = tokio::task::spawn_blocking(move || core.rules().delete_rule(&rule_id))
        .await
        .map_err(|err| {
            ApiError::new(
                ApiErrorCode::Internal,
                format!("delete rule task failed: {err}"),
            )
        })?
        .map_err(ApiError::from)?;

    Ok(DeleteRuleResponse { deleted })
}

#[tauri::command]
pub async fn reorder_rules(
    state: State<'_, AppState>,
    ordered_rule_ids: Vec<String>,
) -> Result<ReorderRulesResponse, ApiError> {
    let core = state.core();
    let rules = tokio::task::spawn_blocking(move || core.rules().reorder_rules(&ordered_rule_ids))
        .await
        .map_err(|err| {
            ApiError::new(
                ApiErrorCode::Internal,
                format!("reorder rules task failed: {err}"),
            )
        })?
        .map_err(ApiError::from)?;

    Ok(ReorderRulesResponse { rules })
}

#[tauri::command]
pub async fn test_rule_against_folder(
    state: State<'_, AppState>,
    rule: RuleDraft,
    folder_path: String,
) -> Result<TestRuleAgainstFolderResponse, ApiError> {
    let trimmed = folder_path.trim().to_string();
    if trimmed.is_empty() {
        return Err(ApiError::new(
            ApiErrorCode::ValidationError,
            "folderPath must not be empty",
        ));
    }

    let core = state.core();
    let worker = state.worker();
    let matches = core
        .test_rule_against_folder(&worker, &rule, &PathBuf::from(trimmed))
        .await
        .map_err(ApiError::from)?;

    Ok(TestRuleAgainstFolderResponse { matches })
}

#[tauri::command]
pub async fn get_worker_health(state: State<'_, AppState>) -> Result<WorkerHealth, ApiError> {
    let worker = state.worker();
    Ok(worker.health().await)
}

#[tauri::command]
pub async fn restart_worker(state: State<'_, AppState>) -> Result<RestartWorkerResponse, ApiError> {
    let worker = state.worker();
    worker.restart().await.map_err(ApiError::from)?;
    let health = worker.health().await;
    Ok(RestartWorkerResponse {
        healthy: health.status == WorkerHealthStatus::Healthy,
    })
}
