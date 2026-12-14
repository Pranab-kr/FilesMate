use crate::{AppState, tray};
use filesmate_core::{
    FilesMateCore,
    config::AppSettings,
    domain::{AppError, FileId, Proposal, RoutingDecision, UndoReport, WatchMode},
    journal::MoveRequest,
    pipeline::propose_settled,
    safety::FileStat,
    watcher::{FolderWatcher, WatchedFolder},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, Runtime};

const QUEUE_LIMIT: usize = 2048;
type Settled = (WatchedFolder, PathBuf, FileStat);

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Config {
    pub paused: bool,
    pub folders: Vec<WatchedFolder>,
}

#[derive(Default)]
pub struct Workspace {
    pub config: Config,
    pub active: BTreeMap<String, FolderWatcher>,
    pub queue: BTreeMap<FileId, Proposal>,
    pub previews: BTreeMap<FileId, Proposal>,
    pub error: Option<String>,
    cursor: usize,
}

impl Workspace {
    pub fn open(core: &FilesMateCore) -> Self {
        let mut workspace = Self::default();
        let path = core.paths().watched_folders_path();
        if path.exists() {
            match fs::read(path)
                .map_err(AppError::from)
                .and_then(|data| Ok(serde_json::from_slice(&data)?))
            {
                Ok(config) => workspace.config = config,
                Err(err) => {
                    workspace.error = Some(err.to_string());
                    return workspace;
                }
            }
            for folder in &workspace.config.folders {
                match FolderWatcher::start(core.safety(), folder.clone()) {
                    Ok(watch) => {
                        workspace.active.insert(folder.folder_id.clone(), watch);
                    }
                    Err(e) => {
                        workspace.error = Some(format!("{}: {e}", folder.folder_path.display()))
                    }
                }
            }
        }
        workspace
    }

    fn save(&mut self, core: &FilesMateCore, config: Config) -> Result<(), AppError> {
        let path = core.paths().watched_folders_path();
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
        let mut file = fs::File::create_new(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(&config)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, path)?;
        self.config = config;
        Ok(())
    }

    pub fn add(
        &mut self,
        core: &FilesMateCore,
        path: PathBuf,
        mode: WatchMode,
        delay: Option<u64>,
    ) -> Result<WatchedFolder, AppError> {
        let mut folder = WatchedFolder::new(path, mode);
        folder.settle_ms =
            delay.unwrap_or(AppSettings::load_or_default(core.paths())?.default_settle_ms);
        let watcher = FolderWatcher::start(core.safety(), folder.clone())?;
        let canonical = fs::canonicalize(&folder.folder_path)?;
        let mut config = self.config.clone();
        if config
            .folders
            .iter()
            .any(|f| fs::canonicalize(&f.folder_path).is_ok_and(|p| p == canonical))
        {
            return Err(AppError::ValidationError(
                "This folder is already watched".into(),
            ));
        }
        config.folders.push(folder.clone());
        self.save(core, config)?;
        self.active.insert(folder.folder_id.clone(), watcher);
        Ok(folder)
    }

    pub fn remove(&mut self, core: &FilesMateCore, id: &str) -> Result<bool, AppError> {
        let mut config = self.config.clone();
        let Some(index) = config.folders.iter().position(|f| f.folder_id == id) else {
            return Ok(false);
        };
        let removed = config.folders.remove(index);
        self.save(core, config)?;
        self.active.remove(id);
        self.queue
            .retain(|_, p| Path::new(&p.source_path).parent() != Some(&removed.folder_path));
        if self.active.len() == self.config.folders.len() {
            self.error = None;
        }
        Ok(true)
    }

    pub fn pause(
        &mut self,
        core: &FilesMateCore,
        id: Option<&str>,
        paused: bool,
    ) -> Result<(), AppError> {
        let mut config = self.config.clone();
        if let Some(id) = id {
            let folder = config
                .folders
                .iter_mut()
                .find(|f| f.folder_id == id)
                .ok_or_else(|| AppError::ValidationError("Unknown folder".into()))?;
            folder.paused = paused;
        } else {
            config.paused = paused;
        }
        self.save(core, config)?;
        if let Some(w) = id.and_then(|id| self.active.get_mut(id)) {
            w.set_paused(paused);
        }
        Ok(())
    }

    pub fn status(&self) -> Value {
        json!({"paused":self.config.paused,"queueCount":self.queue.len(),"active":self.active.keys().collect::<Vec<_>>(),"error":self.error})
    }

    pub fn stage(&mut self, proposals: &[Proposal]) {
        self.previews
            .extend(proposals.iter().map(|p| (p.file_id, p.clone())));
        while self.previews.len() > 30000 {
            self.previews.pop_first();
        }
    }

    pub fn remember(&mut self, path: &Path) {
        for watch in self.active.values_mut() {
            watch.remember(path);
        }
        self.queue.retain(|_, p| Path::new(&p.source_path) != path);
    }
    pub fn restored(&mut self, report: &UndoReport) {
        for item in &report.restored {
            self.remember(Path::new(&item.restored_to_path));
        }
    }

    fn next(&mut self) -> Result<Option<Settled>, (String, AppError)> {
        let count = self.active.len();
        for _ in 0..count {
            self.cursor = (self.cursor + 1) % count;
            let (id, watch) = self.active.iter_mut().nth(self.cursor).unwrap();
            match watch.poll(self.config.paused) {
                Ok(Some((path, stat))) => return Ok(Some((watch.folder().clone(), path, stat))),
                Ok(None) => {}
                Err(e) => return Err((id.clone(), e)),
            }
        }
        Ok(None)
    }

    fn finish(
        &mut self,
        core: &FilesMateCore,
        folder: &WatchedFolder,
        path: &Path,
        stat: &FileStat,
        mut p: Proposal,
    ) -> Result<Option<(&'static str, Value)>, AppError> {
        let id = &folder.folder_id;
        let Some(watch) = self.active.get_mut(id) else {
            return Ok(None);
        };
        if self.config.paused || watch.folder().paused || !watch.is_current(path, stat) {
            watch.retry(path.to_owned());
            return Ok(None);
        }
        if p.decision_trace.preview_stamp.as_deref() != Some(&stat.preview_stamp()) {
            watch.retry(path.to_owned());
            return Ok(None);
        }
        self.queue.retain(|_, old| old.source_path != p.source_path);
        if watch.folder().can_apply(&p) && p.source_path != p.proposed_dest_path {
            let result = core.journal().execute_moves_with_policy(
                "watcher",
                &folder.folder_path,
                watch.folder().mode,
                None,
                vec![request(p.clone())],
            )?;
            if result
                .failed
                .iter()
                .any(|failure| failure.error_code == "FILE_LOCKED")
            {
                watch.retry(path.to_owned());
                return Ok(None);
            }
            if let Some(op) = result.succeeded.first() {
                self.remember(Path::new(&op.dest_path));
                return Ok(Some((
                    "watcher:auto_applied",
                    json!({"folderId":id,"batchId":result.batch.batch_id,"operation":op}),
                )));
            }
            p.decision_trace.validation_warnings.push(
                result
                    .failed
                    .first()
                    .map(|f| f.error_message.clone())
                    .unwrap_or_else(|| "Check the ledger before retrying.".into()),
            );
        }
        if self.queue.len() >= QUEUE_LIMIT {
            return Err(AppError::ManualReviewRequired(
                "Review queue full. Scan this folder after clearing the queue.".into(),
            ));
        }
        if p.routing_decision == RoutingDecision::AutoApply {
            p.routing_decision = RoutingDecision::HoldForReview;
            p.decision_trace.routing_decision = p.routing_decision;
        }
        let message = json!({"folderId":id,"proposal":p});
        self.queue.insert(p.file_id, p);
        Ok(Some(("watcher:proposal_ready", message)))
    }
}

pub fn request(p: Proposal) -> MoveRequest {
    MoveRequest {
        source_path: p.source_path.clone().into(),
        dest_path: p.proposed_dest_path.clone().into(),
        decision_trace: p.decision_trace.clone(),
        proposal: p,
    }
}

pub fn changed<R: Runtime>(app: &AppHandle<R>) {
    let status = app.state::<AppState>().workspace.lock().unwrap().status();
    tray::refresh(app, &status);
    let _ = app.emit_to("main", "watcher:status", status);
}

pub async fn tick<R: Runtime>(app: &AppHandle<R>) -> Result<(), (String, AppError)> {
    let state = app.state::<AppState>();
    let space = state.workspace.clone();
    let next = tokio::task::spawn_blocking(move || space.lock().unwrap().next())
        .await
        .unwrap()?;
    let Some((folder, path, stat)) = next else {
        return Ok(());
    };
    let id = folder.folder_id.clone();
    let _ = app.emit_to(
        "main",
        "watcher:file_settled",
        json!({"folderId":id,"path":path}),
    );
    let proposal = propose_settled(&state.core, &state.worker, &path, folder.mode)
        .await
        .map_err(|e| (id.clone(), e))?;
    let space = state.workspace.clone();
    let core = state.core();
    let event = tokio::task::spawn_blocking(move || {
        space
            .lock()
            .unwrap()
            .finish(&core, &folder, &path, &stat, proposal)
    })
    .await
    .unwrap()
    .map_err(|e| (id, e))?;
    if let Some((event, payload)) = event {
        tray::watcher_notice(app, &payload["batchId"]);
        let _ = app.emit_to("main", event, payload);
        changed(app);
    }
    Ok(())
}

pub fn start<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(125)).await;
            if let Err((id, e)) = tick(&app).await {
                let message = e.to_string();
                let state = app.state::<AppState>();
                {
                    let mut space = state.workspace.lock().unwrap();
                    if space.error.as_ref() == Some(&message) {
                        continue;
                    }
                    space.error = Some(message.clone());
                }
                let _ = app.emit_to(
                    "main",
                    "watcher:error",
                    json!({"folderId":id,"message":message}),
                );
                changed(&app);
            }
        }
    });
}
