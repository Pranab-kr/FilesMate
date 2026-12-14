use crate::AppState;
use filesmate_core::{
    ai::{hardware, packs},
    domain::{ApiError, AppError},
    index::{IndexStore, SearchFilters, SearchMode, SearchResponse, jobs},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{Emitter, Runtime, State, Window};
use uuid::Uuid;

#[derive(Default)]
pub struct Jobs {
    index_jobs: Mutex<HashMap<String, Arc<AtomicBool>>>,
    downloads: Mutex<HashMap<String, Arc<AtomicBool>>>,
    progress: Mutex<HashMap<String, Value>>,
    indexing: tokio::sync::Mutex<()>,
    encoder: Mutex<Option<Box<dyn filesmate_core::index::Embedder + Send>>>,
}
pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(Into::into)
}

#[tauri::command]
pub async fn search_files(
    state: State<'_, AppState>,
    query: String,
    mode: SearchMode,
    filters: Option<SearchFilters>,
    limit: Option<usize>,
) -> Result<SearchResponse, ApiError> {
    let core = state.core();
    let jobs = state.jobs.clone();
    blocking(move || {
        let db = IndexStore::open(&core.paths().index_db_path())?;
        let mut encoder = jobs
            .encoder
            .lock()
            .map_err(|_| AppError::Internal("encoder unavailable".into()))?;
        if filesmate_core::ai::tier3::pause::flags(core.paths()).blocked("search") {
            encoder.take();
        } else if encoder.is_none() && mode != SearchMode::Keyword {
            *encoder = jobs::encoder(&core);
        }
        db.search(
            &query,
            mode,
            &filters.unwrap_or_default(),
            limit.unwrap_or(30),
            encoder
                .as_deref_mut()
                .map(|e| e as &mut dyn filesmate_core::index::Embedder),
        )
    })
    .await
}

#[tauri::command]
pub async fn reindex_folder<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
    folder_path: String,
    full_rebuild: Option<bool>,
) -> Result<Value, ApiError> {
    let core = state.core();
    let worker = state.worker();
    let jobs = state.jobs.clone();
    let root = PathBuf::from(folder_path);
    let check = core.safety().check_watch_root(&root);
    if !check.allowed || !root.is_dir() {
        return Err(
            AppError::ValidationError(format!("invalid index root: {:?}", check.reason)).into(),
        );
    }
    let id = Uuid::now_v7().to_string();
    let response = json!({"jobId":id});
    let cancel = Arc::new(AtomicBool::new(false));
    jobs.index_jobs
        .lock()
        .unwrap()
        .insert(id.clone(), cancel.clone());
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        let _guard = jobs.indexing.lock().await;
        let ui = window.clone();
        let job = id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            runtime.block_on(jobs::reindex_cancellable(
                &core,
                &worker,
                &root,
                full_rebuild.unwrap_or(false),
                || cancel.load(Ordering::Acquire),
                |indexed, total, phase| {
                    let _ = ui.emit_to(
                        "main",
                        "index:progress",
                        json!({"jobId":job,"indexed":indexed,"total":total,"phase":phase}),
                    );
                },
            ))
        })
        .await;
        jobs.index_jobs.lock().unwrap().remove(&id);
        let result = match outcome {
            Ok(Ok(skipped)) => json!({"jobId":id,"skipped":skipped}),
            Ok(Err(e)) => json!({"jobId":id,"error":e.to_string()}),
            Err(e) => json!({"jobId":id,"error":e.to_string()}),
        };
        let _ = window.emit_to("main", "index:completed", result);
    });
    Ok(response)
}

#[tauri::command]
pub fn cancel_job(state: State<'_, AppState>, job_id: String) -> Value {
    let jobs = state.jobs.index_jobs.lock().unwrap();
    json!({"cancelled":jobs.get(&job_id).is_some_and(|flag|!flag.swap(true,Ordering::AcqRel))})
}

#[tauri::command]
pub fn get_hardware_profile() -> hardware::HardwareProfile {
    hardware::profile()
}

#[tauri::command]
pub async fn list_model_packs(state: State<'_, AppState>) -> Result<Value, ApiError> {
    let core = state.core();
    let jobs = state.jobs.clone();
    blocking(move || {
        Ok(json!({"packs":packs::list(core.paths())?,"progress":&*jobs.progress.lock().unwrap()}))
    })
    .await
}

#[tauri::command]
pub async fn download_model_pack<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
    pack_id: String,
) -> Result<Value, ApiError> {
    let pack = packs::find(&pack_id)?;
    let core = state.core();
    let jobs = state.jobs.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut running = jobs.downloads.lock().unwrap();
        if running.contains_key(&pack_id) {
            return Err(AppError::FileLocked(pack_id).into());
        }
        running.insert(pack_id.clone(), cancel.clone());
        jobs.progress.lock().unwrap().insert(
            pack_id.clone(),
            json!({
                "packId":pack_id,"stage":"Starting","downloadedBytes":0,
                "totalBytes":pack.files.iter().map(|a|a.bytes).sum::<u64>()
            }),
        );
    }
    let id = Uuid::now_v7().to_string();
    let response = json!({"downloadJobId":id});
    tokio::spawn(async move {
        let ui = window.clone();
        let pack = pack_id.clone();
        let active = jobs.clone();
        let result = tokio::task::spawn_blocking(move || {
            packs::download(core.paths(), &pack, &cancel, |progress| {
                active
                    .progress
                    .lock()
                    .unwrap()
                    .insert(pack.clone(), json!(progress));
                let _ = ui.emit_to("main", "model:download_progress", progress);
            })
        })
        .await;
        jobs.progress.lock().unwrap().remove(&pack_id);
        jobs.downloads.lock().unwrap().remove(&pack_id);
        let (status, error) = match result {
            Ok(Ok(())) => ("Ready", None),
            Ok(Err(AppError::Cancelled)) => ("NotInstalled", None),
            Ok(Err(e)) => ("Error", Some(e.to_string())),
            Err(e) => ("Error", Some(e.to_string())),
        };
        let _ = window.emit_to(
            "main",
            "model:status_changed",
            json!({"packId":pack_id,"status":status,"error":error,"downloadJobId":id}),
        );
    });
    Ok(response)
}

#[tauri::command]
pub fn cancel_model_download(state: State<'_, AppState>, pack_id: String) -> Value {
    let running = state.jobs.downloads.lock().unwrap();
    let cancelled = running
        .get(&pack_id)
        .is_some_and(|flag| !flag.swap(true, Ordering::AcqRel));
    json!({"cancelled":cancelled})
}

#[tauri::command]
pub async fn delete_model_pack<R: Runtime>(
    window: Window<R>,
    state: State<'_, AppState>,
    pack_id: String,
) -> Result<Value, ApiError> {
    let core = state.core();
    let jobs = state.jobs.clone();
    let media = state.media.clone();
    let _index_guard = jobs.indexing.lock().await;
    let jobs = jobs.clone();
    blocking(move || {
        let running = jobs.downloads.lock().unwrap();
        if running.contains_key(&pack_id) {
            return Err(AppError::FileLocked(pack_id));
        }
        let bytes = match pack_id.as_str() {
            filesmate_core::ai::tier3::VISION => media.delete_pack(core.paths(), &pack_id)?,
            _ => packs::delete(core.paths(), &pack_id)?,
        };
        if pack_id == packs::BGE {
            jobs.encoder.lock().unwrap().take();
        }
        drop(running);
        let _ = window.emit_to(
            "main",
            "model:status_changed",
            json!({"packId":pack_id,"status":"NotInstalled"}),
        );
        Ok(json!({"freedBytes":bytes}))
    })
    .await
}
