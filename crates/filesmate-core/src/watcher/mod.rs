//! Native callbacks only enqueue. The consumer samples pinned files and releases
//! one settled path at a time, so extraction cannot build an unbounded backlog.
use crate::{
    domain::{AppError, ConfidenceBand, Proposal, RoutingDecision, WatchMode},
    pipeline::{match_active_download_or_temp, validate_scan_root},
    safety::{FileSafety, FileStat, PinnedDir},
};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, sync_channel},
    },
    time::{Duration, Instant},
};

pub const DEFAULT_SETTLE_MS: u64 = 2000;
pub const SETTLE_RANGE: std::ops::RangeInclusive<u64> = 1000..=10000;
const CAPACITY: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedFolder {
    pub folder_id: String,
    pub folder_path: PathBuf,
    pub mode: WatchMode,
    pub settle_ms: u64,
    pub paused: bool,
}

impl WatchedFolder {
    pub fn new(folder_path: PathBuf, mode: WatchMode) -> Self {
        Self {
            folder_id: uuid::Uuid::now_v7().to_string(),
            folder_path,
            mode,
            settle_ms: DEFAULT_SETTLE_MS,
            paused: false,
        }
    }

    pub fn can_apply(&self, proposal: &Proposal) -> bool {
        !self.paused
            && self.mode == WatchMode::AutoApplyHighConfidence
            && proposal.routing_decision == RoutingDecision::AutoApply
            && proposal.confidence_band == ConfidenceBand::High
            && proposal.decision_trace.preview_blake3.is_some()
            && proposal.warnings.is_empty()
            && proposal.decision_trace.validation_warnings.is_empty()
    }
}

struct Sample {
    stat: Option<FileStat>,
    since: Instant,
}

pub struct FolderWatcher {
    folder: WatchedFolder,
    _native: RecommendedWatcher,
    incoming: Receiver<notify::Result<Event>>,
    overflow: Arc<AtomicBool>,
    pending: HashMap<PathBuf, Sample>,
    delivered: HashMap<PathBuf, FileStat>,
    root_identity: crate::safety::FileIdentity,
}

impl FolderWatcher {
    pub fn start(safety: &FileSafety, folder: WatchedFolder) -> Result<Self, AppError> {
        let root = &folder.folder_path;
        validate_scan_root(safety, root)?;
        if !root.is_absolute() || !SETTLE_RANGE.contains(&folder.settle_ms) {
            return Err(AppError::ValidationError(
                "Choose an absolute directory and a delay of 1000–10000 ms".into(),
            ));
        }
        let pin = PinnedDir::open_trusted_root(root, false)?;
        let (tx, incoming) = sync_channel(CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let full = overflow.clone();
        let mut native = notify::recommended_watcher(move |event| {
            if tx.try_send(event).is_err() {
                full.store(true, Ordering::Release);
            }
        })
        .map_err(watch_error)?;
        native
            .watch(root, RecursiveMode::NonRecursive)
            .map_err(watch_error)?;
        Ok(Self {
            folder,
            _native: native,
            incoming,
            overflow,
            pending: HashMap::new(),
            delivered: HashMap::new(),
            root_identity: pin.identity().clone(),
        })
    }

    pub fn folder(&self) -> &WatchedFolder {
        &self.folder
    }
    pub fn set_paused(&mut self, paused: bool) {
        self.folder.paused = paused;
    }

    // Remember the actual output of a journal operation (including undo).
    // Later writes to the same name have a different identity, size or mtime.
    pub fn remember(&mut self, path: &Path) {
        if path.parent() == Some(&self.folder.folder_path)
            && let Ok(root) = PinnedDir::open_trusted_root(&self.folder.folder_path, false)
            && let Ok(stat) = sample(&root, path)
        {
            self.pending.remove(path);
            if self.delivered.len() >= CAPACITY {
                self.delivered.clear();
            }
            self.delivered.insert(path.to_owned(), stat);
        }
    }

    pub fn is_current(&self, path: &Path, expected: &FileStat) -> bool {
        PinnedDir::open_trusted_root(&self.folder.folder_path, false).is_ok_and(|root| {
            root.identity() == &self.root_identity
                && sample(&root, path).is_ok_and(|stat| &stat == expected)
        })
    }

    pub fn poll(&mut self, globally_paused: bool) -> Result<Option<(PathBuf, FileStat)>, AppError> {
        let root = PinnedDir::open_trusted_root(&self.folder.folder_path, false)?;
        if root.identity() != &self.root_identity {
            return Err(AppError::ManualReviewRequired(
                "Watched directory was replaced. Add it again.".into(),
            ));
        }
        let now = Instant::now();
        for event in self.incoming.try_iter().take(CAPACITY) {
            let event = event.map_err(watch_error)?;
            if event.need_rescan() {
                self.overflow.store(true, Ordering::Release);
            }
            if matches!(event.kind, EventKind::Access(_)) {
                continue;
            }
            for path in event.paths {
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if path.parent() != Some(&self.folder.folder_path)
                    || name.starts_with('.')
                    || match_active_download_or_temp(name).is_some()
                {
                    continue;
                }
                // A buffered removal can precede an already completed undo.
                // Only forget the delivered identity if the name is still absent.
                if matches!(event.kind, EventKind::Remove(_))
                    && matches!(sample(&root, &path), Err(AppError::FileNotFound(_)))
                {
                    self.pending.remove(&path);
                    self.delivered.remove(&path);
                    continue;
                }
                if self.pending.len() >= CAPACITY && !self.pending.contains_key(&path) {
                    self.overflow.store(true, Ordering::Release);
                    continue;
                }
                self.pending.insert(
                    path,
                    Sample {
                        stat: None,
                        since: now,
                    },
                );
            }
        }
        if self.overflow.swap(false, Ordering::AcqRel) {
            return Err(AppError::ManualReviewRequired(
                "Too many file changes. Scan the folder to check for missed files.".into(),
            ));
        }
        if globally_paused || self.folder.paused {
            return Ok(None);
        }
        let delay = Duration::from_millis(self.folder.settle_ms);
        let mut ready = None;
        self.pending.retain(|path, old| {
            let stat = match sample(&root, path) {
                Ok(stat) => stat,
                Err(AppError::FileNotFound(_) | AppError::PathProtected { .. }) => return false,
                Err(_) => {
                    old.stat = None;
                    return true;
                }
            };
            if stat.is_hidden_or_system || self.delivered.get(path) == Some(&stat) {
                return false;
            }
            if old.stat.as_ref() != Some(&stat) {
                *old = Sample {
                    stat: Some(stat),
                    since: now,
                };
            } else if ready.is_none() && now.duration_since(old.since) >= delay {
                if stat.size == 0
                    && chrono::Utc::now()
                        .timestamp()
                        .saturating_sub(stat.mtime_ns / 1_000_000_000)
                        < 60
                {
                    return true;
                }
                ready = Some((path.clone(), stat));
                return false;
            }
            true
        });
        if let Some((path, stat)) = &ready {
            if self.delivered.len() >= CAPACITY {
                self.delivered.clear();
            }
            self.delivered.insert(path.clone(), stat.clone());
        }
        Ok(ready)
    }

    pub fn retry(&mut self, path: PathBuf) {
        self.delivered.remove(&path);
        self.pending.insert(
            path,
            Sample {
                stat: None,
                since: Instant::now(),
            },
        );
    }
}

fn sample(root: &PinnedDir, path: &Path) -> Result<FileStat, AppError> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| AppError::ValidationError("Invalid filename".into()))?;
    root.open_file_read_locked(name, false)?.live_stat()
}

fn watch_error(error: notify::Error) -> AppError {
    AppError::Internal(error.to_string())
}
