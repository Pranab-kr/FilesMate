use crate::{AppState, commands::search::blocking, events};
use filesmate_core::{
    config::AppSettings,
    domain::{
        ApiError, AppError, BatchId, FileId, OperationId, UndoOptions, UndoReport, WatchMode,
    },
    naming::CollisionTracker,
    pipeline,
    safety::{ChildProbe, PathCapMode, PinnedDir, extract_locked_extension, sanitize_filename},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Emitter, Runtime, State};

fn invalid(message: &str) -> AppError {
    AppError::ValidationError(message.into())
}

#[tauri::command]
pub async fn pick_files() -> Result<Vec<String>, ApiError> {
    rfd::AsyncFileDialog::new()
        .pick_files()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|file| {
            file.path()
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("Choose UTF-8 file paths").into())
        })
        .collect()
}

#[tauri::command]
pub async fn list_directory(
    state: State<'_, AppState>,
    path: PathBuf,
    sort_desc: Option<bool>,
) -> Result<Value, ApiError> {
    let core = state.core();
    blocking(move || {
        pipeline::validate_scan_root(core.safety(), &path)?;
        let dir = PinnedDir::open_trusted_root(&path, false)?;
        let mut entries = Vec::new();
        for (name, _) in dir.list_entries()? {
            if name.starts_with('.') || pipeline::match_active_download_or_temp(&name).is_some() {
                continue;
            }
            let child = path.join(&name);
            let directory = match dir.probe_child(&name, false) {
                Ok(ChildProbe::Directory { .. })
                    if core.safety().check_watch_root(&child).allowed =>
                {
                    true
                }
                Ok(ChildProbe::RegularFile(f))
                    if f.live_stat().is_ok_and(|s| !s.is_hidden_or_system) =>
                {
                    false
                }
                _ => continue,
            };
            entries.push((directory, name, child));
        }
        entries.sort_by(|a, b| {
            b.0.cmp(&a.0).then_with(|| {
                if sort_desc.unwrap_or(false) {
                    b.1.cmp(&a.1)
                } else {
                    a.1.cmp(&b.1)
                }
            })
        });
        let entries = entries.into_iter().map(|(directory, name, path)| {
            json!({"directory": directory, "name": name, "path": path})
        }).collect::<Vec<_>>();
        let mut breadcrumb = path.ancestors().collect::<Vec<_>>();
        breadcrumb.reverse();
        Ok(json!({"entries":entries,"breadcrumb":breadcrumb}))
    })
    .await
}

#[tauri::command]
pub async fn get_file_inspector(
    state: State<'_, AppState>,
    path: PathBuf,
) -> Result<Value, ApiError> {
    let parent = path.parent().ok_or_else(|| invalid("Choose a file"))?;
    let check = state.core.safety().check_path(&path, parent);
    if !check.allowed {
        return Err(invalid(&format!("Cannot inspect file: {:?}", check.reason)).into());
    }
    let ex = pipeline::extract_local(&state.worker, state.core.paths(), &path).await?;
    let core = state.core();
    blocking(move || {
        let history = core.journal().history_for_path(&path)?;
        Ok(json!({
            "metadata": {
                "size": ex.file_size, "modifiedMs": ex.mtime_ns / 1_000_000,
                "mime": ex.detected_mime, "fields": ex.metadata
            },
            "extractedSummary": ex.text.chars().take(8000).collect::<String>(),
            "history": history
        }))
    })
    .await
}

#[tauri::command]
pub async fn get_batch_details(
    state: State<'_, AppState>,
    batch_id: BatchId,
) -> Result<Value, ApiError> {
    let core = state.core();
    blocking(move || {
        let (batch, operations) = core.journal().get_batch_details(batch_id)?;
        Ok(json!({"batch":batch,"operations":operations}))
    })
    .await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryScope {
    Batch(BatchId),
    All,
}

#[tauri::command]
pub async fn delete_history<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    scope: HistoryScope,
) -> Result<usize, ApiError> {
    let id = match scope {
        HistoryScope::Batch(id) => Some(id),
        HistoryScope::All => None,
    };
    let core = state.core();
    let deleted = blocking(move || core.journal().delete_history(id)).await?;
    events::changed(&app);
    Ok(deleted)
}

#[tauri::command]
pub async fn undo_batch<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    batch_id: BatchId,
    options: Option<UndoOptions>,
) -> Result<UndoReport, ApiError> {
    let core = state.core();
    let space = state.workspace.clone();
    let result = blocking(move || {
        let mut ws = space.lock().unwrap();
        let result = core
            .journal()
            .undo_batch(batch_id, options.unwrap_or_default())?;
        ws.restored(&result);
        Ok(result)
    })
    .await?;
    events::changed(&app);
    Ok(result)
}

#[tauri::command]
pub async fn undo_operation<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    operation_id: OperationId,
    options: Option<UndoOptions>,
) -> Result<UndoReport, ApiError> {
    let core = state.core();
    let space = state.workspace.clone();
    let result = blocking(move || {
        let mut ws = space.lock().unwrap();
        let result = core
            .journal()
            .undo_operation(operation_id, options.unwrap_or_default())?;
        ws.restored(&result);
        Ok(result)
    })
    .await?;
    events::changed(&app);
    Ok(result)
}

#[tauri::command]
pub async fn execute_batch<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    items: Vec<FileId>,
    dry_run: Option<bool>,
) -> Result<Value, ApiError> {
    let core = state.core();
    let space = state.workspace.clone();
    let ui = app.clone();
    let result = blocking(move || {
        let mut ws = space.lock().unwrap();
        if items.is_empty()
            || items.len() > 10000
            || items.iter().collect::<HashSet<_>>().len() != items.len()
        {
            return Err(invalid("Choose unique files to approve"));
        }
        let mut groups = BTreeMap::new();
        let mut sources = HashSet::new();
        for id in items {
            let p = ws
                .queue
                .get(&id)
                .or_else(|| ws.previews.get(&id))
                .ok_or_else(|| invalid("Preview expired. Scan again."))?;
            if p.decision_trace.preview_blake3.is_none() {
                return Err(invalid(
                    "Missing content hash. Scan again before approving.",
                ));
            }
            if !sources.insert(&p.source_path) {
                return Err(invalid("Choose one proposal per file."));
            }
            let root = Path::new(&p.source_path).parent().unwrap().to_owned();
            // A recursive scan may route a nested file back to its scan root.
            // Only backend-staged paths participate in choosing the journal roots.
            let target = root
                .ancestors()
                .find(|r| Path::new(&p.proposed_dest_path).starts_with(r))
                .ok_or_else(|| invalid("Unrelated target folder"))?;
            let target = (target != root).then(|| target.to_owned());
            groups
                .entry((root, target))
                .or_insert_with(Vec::new)
                .push(events::request(p.clone()));
        }
        if dry_run.unwrap_or_default() {
            return Ok(json!({"dryRun":true,"count":sources.len()}));
        }
        let mut succeeded = Vec::new();
        let mut failed = Vec::new();
        let mut batches = Vec::new();
        for ((root, target), requests) in groups {
            let result = match core.journal().execute_with_progress(
                "review_approve",
                &root,
                WatchMode::QueueOnly,
                target.as_deref(),
                requests,
                |id, completed, total, path| {
                    let _ = ui.emit_to(
                        "main",
                        "batch:progress",
                        json!({
                            "batchId":id,"completed":completed,"total":total,"currentPath":path
                        }),
                    );
                },
            ) {
                Ok(result) => result,
                Err(e) => {
                    failed.push(e.to_string());
                    continue;
                }
            };
            let id = result.batch.batch_id;
            batches.push(id);
            for op in &result.succeeded {
                ws.queue.retain(|_, p| p.source_path != op.source_path);
                ws.remember(Path::new(&op.dest_path));
                ws.previews.remove(&op.proposal.file_id);
            }
            let _ = ui.emit_to(
                "main",
                "batch:completed",
                json!({
                    "batchId":id,"succeeded":result.succeeded.len(),
                    "failed":result.failed.len()+result.manual_review.len()
                }),
            );
            succeeded.extend(result.succeeded);
            failed.extend(
                result
                    .failed
                    .into_iter()
                    .map(|v| format!("{}: {}", v.source_path, v.error_message)),
            );
            failed.extend(
                result
                    .manual_review
                    .into_iter()
                    .map(|v| format!("Check History for {}", v.source_path)),
            );
        }
        Ok(json!({
            "batchId":batches.first(), "batchIds":batches, "succeeded":succeeded, "failed":failed
        }))
    })
    .await?;
    events::changed(&app);
    Ok(result)
}

#[tauri::command]
pub async fn suggest_content_name<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    file_id: FileId,
) -> Result<filesmate_core::domain::Proposal, ApiError> {
    let space = state.workspace.clone();
    let expired = || invalid("Preview changed. Scan again.");
    let original = space
        .lock()
        .unwrap()
        .previews
        .get(&file_id)
        .cloned()
        .ok_or_else(expired)?;
    let media = state.media.with_device_listener(move |device| {
        let _ = app.emit_to(
            "main",
            "vision:device",
            json!({"fileId":file_id,"device":device}),
        );
    });
    let suggestion =
        filesmate_core::insights::rename::suggest(&state.core, &state.worker, &media, &original)
            .await?;
    blocking(move || {
        let mut ws = space.lock().unwrap();
        let mut tracker = CollisionTracker::new();
        for other in ws.previews.values().chain(ws.queue.values()) {
            if other.source_path != original.source_path {
                tracker.claim(Path::new(&other.proposed_dest_path))
            }
        }
        let p = ws
            .previews
            .get_mut(&file_id)
            .filter(|p| **p == original)
            .ok_or_else(expired)?;
        suggestion.apply(p, &mut tracker)?;
        Ok(p.clone())
    })
    .await
}

#[tauri::command]
pub async fn resolve_conflict(
    state: State<'_, AppState>,
    operation_id: FileId,
    strategy: String,
    custom_name: Option<String>,
) -> Result<Value, ApiError> {
    let space = state.workspace.clone();
    blocking(move || {
        let mut ws = space.lock().unwrap();
        let id = operation_id;
        if strategy == "Skip" {
            ws.queue.remove(&id);
            ws.previews.remove(&id);
            return Ok(json!({"updatedProposal":null}));
        }
        let mut tracker = CollisionTracker::new();
        let queued = ws.queue.contains_key(&id);
        let store = if queued {
            &mut ws.queue
        } else {
            &mut ws.previews
        };
        for (other, p) in store.iter() {
            if *other != id {
                tracker.claim(Path::new(&p.proposed_dest_path));
            }
        }
        let p = store
            .get_mut(&id)
            .ok_or_else(|| invalid("Preview expired. Scan again."))?;
        let dest = Path::new(&p.proposed_dest_path);
        let leaf = dest
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid("Missing filename"))?;
        let name = match strategy.as_str() {
            "KeepBoth" => leaf,
            "RenameCustom" => custom_name
                .as_deref()
                .filter(|s| !s.trim().is_empty() && !s.contains(['/', '\\']))
                .ok_or_else(|| invalid("Enter a single filename"))?,
            _ => return Err(invalid("Unknown strategy")),
        };
        let ext = extract_locked_extension(leaf);
        let base = sanitize_filename(name, ext.as_deref());
        let (path, _) = tracker.resolve_unique(
            Path::new(&p.source_path),
            dest.parent().unwrap(),
            &base,
            PathCapMode::CurrentOs,
        )?;
        p.proposed_dest_path = path.to_string_lossy().into_owned();
        p.decision_trace
            .sanitization_notes
            .push("Destination confirmed during review.".into());
        Ok(json!({"updatedProposal":p}))
    })
    .await
}

#[tauri::command]
pub async fn list_review_queue(state: State<'_, AppState>) -> Result<Value, ApiError> {
    let ws = state.workspace.lock().unwrap();
    Ok(json!({"proposals":ws.queue.values().collect::<Vec<_>>() }))
}
#[tauri::command]
pub async fn reject_proposals<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    items: Vec<FileId>,
) -> Result<(), ApiError> {
    {
        let mut ws = state.workspace.lock().unwrap();
        for id in items {
            ws.queue.remove(&id);
            ws.previews.remove(&id);
        }
    }
    events::changed(&app);
    Ok(())
}
#[tauri::command]
pub async fn list_watched_folders(state: State<'_, AppState>) -> Result<Value, ApiError> {
    let ws = state.workspace.lock().unwrap();
    Ok(json!({"folders":ws.config.folders,"status":ws.status()}))
}
#[tauri::command]
pub async fn get_watcher_status(state: State<'_, AppState>) -> Result<Value, ApiError> {
    Ok(json!({"status":state.workspace.lock().unwrap().status()}))
}
#[tauri::command]
pub async fn add_watched_folder<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    folder_path: PathBuf,
    mode: WatchMode,
    settle_ms: Option<u64>,
) -> Result<Value, ApiError> {
    let folder = state
        .workspace
        .lock()
        .unwrap()
        .add(&state.core, folder_path, mode, settle_ms)?;
    events::changed(&app);
    Ok(json!({"folder":folder}))
}
#[tauri::command]
pub async fn remove_watched_folder<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    folder_id: String,
) -> Result<Value, ApiError> {
    let removed = state
        .workspace
        .lock()
        .unwrap()
        .remove(&state.core, &folder_id)?;
    events::changed(&app);
    Ok(json!({"removed":removed}))
}
#[tauri::command]
pub async fn set_watcher_paused<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    paused: bool,
    folder_id: Option<String>,
) -> Result<Value, ApiError> {
    state
        .workspace
        .lock()
        .unwrap()
        .pause(&state.core, folder_id.as_deref(), paused)?;
    events::changed(&app);
    get_watcher_status(state).await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsPatch {
    minimize_to_tray: Option<bool>,
    organize_by_year: Option<bool>,
    default_settle_ms: Option<u64>,
}
#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<Value, ApiError> {
    Ok(json!({"settings":AppSettings::load_or_default(state.core.paths())?}))
}
#[tauri::command]
pub async fn update_settings(
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<Value, ApiError> {
    let _guard = state.workspace.lock().unwrap();
    let paths = state.core.paths();
    let mut settings = AppSettings::load_or_default(paths)?;
    if let Some(v) = patch.minimize_to_tray {
        settings.minimize_to_tray = v;
    }
    if let Some(v) = patch.organize_by_year {
        settings.organize_by_year = v;
    }
    if let Some(v) = patch.default_settle_ms {
        if !filesmate_core::watcher::SETTLE_RANGE.contains(&v) {
            return Err(invalid("Use 1000–10000 ms").into());
        }
        settings.default_settle_ms = v;
    }
    settings.save(paths)?;
    Ok(json!({"settings":settings}))
}
