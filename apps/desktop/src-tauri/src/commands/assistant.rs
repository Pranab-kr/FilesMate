use super::search::blocking;
use crate::AppState;
use filesmate_core::{
    ai::tier3,
    domain::{ApiError, AppError},
    insights::{document, nl_rules, pdf_split, qa, summarize},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use tauri::{Emitter, Runtime, State, Window};
use uuid::Uuid;

#[tauri::command]
pub fn assistant_status(state: State<'_, AppState>) -> tier3::Status {
    tier3::status(state.core.paths())
}

#[tauri::command]
pub async fn ask_files_qa<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
    question: String,
    scope_paths: Option<Vec<String>>,
) -> Result<Value, ApiError> {
    if question.trim().is_empty() || question.len() > 2048 {
        return Err(
            AppError::ValidationError("Enter a question of up to 2048 bytes.".into()).into(),
        );
    }
    let core = state.core();
    let ai = state.assistant.clone();
    let id = Uuid::now_v7().to_string();
    let ack = json!({"requestId":id});
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        let result = blocking(move || {
            runtime.block_on(qa::ask(
                &core,
                &ai,
                &question,
                &scope_paths.unwrap_or_default(),
            ))
        })
        .await;
        let event = match result {
            Ok(answer) => {
                json!({"requestId":id,"answer":answer.answer,"citations":answer.citations,"grounded":answer.grounded})
            }
            Err(error) => json!({"requestId":id,"error":error.message}),
        };
        let _ = window.emit_to("main", "qa:completed", event);
    });
    Ok(ack)
}

#[tauri::command]
pub async fn summarize_files(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<Value, ApiError> {
    let core = state.core();
    let ai = state.assistant.clone();
    let runtime = tokio::runtime::Handle::current();
    blocking(move || {
        Ok(json!({"summary":runtime.block_on(summarize::summarize(&core,&ai,&paths))?}))
    })
    .await
}

#[tauri::command]
pub async fn analyze_document(
    state: State<'_, AppState>,
    path: PathBuf,
    page: u32,
) -> Result<document::Document, ApiError> {
    Ok(document::analyze(&state.core, &state.worker, &state.assistant, &path, page).await?)
}

#[tauri::command]
pub async fn parse_nl_rule(
    state: State<'_, AppState>,
    prompt: String,
) -> Result<nl_rules::RuleSuggestion, ApiError> {
    Ok(nl_rules::parse(state.core.paths(), &state.assistant, &prompt).await?)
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
