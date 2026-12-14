use super::{AppError, AppPaths};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};
use tokio::sync::watch;

#[derive(Default, Clone, Copy, Serialize, Deserialize)]
pub struct Flags {
    pub all: bool,
    pub vision: bool,
    pub speech: bool,
    pub ocr: bool,
    pub search: bool,
}
impl Flags {
    pub fn blocked(self, scope: &str) -> bool {
        self.all
            || match scope {
                "vision" => self.vision,
                "speech" => self.speech,
                "ocr" => self.ocr,
                "search" => self.search,
                _ => false,
            }
    }
}
type Channels = HashMap<PathBuf, watch::Sender<Flags>>;
static STATE: LazyLock<Mutex<Channels>> = LazyLock::new(Default::default);
fn channel<'a>(state: &'a mut Channels, paths: &AppPaths) -> &'a watch::Sender<Flags> {
    let file = paths.config_dir.join("ai-pause.json");
    state.entry(file.clone()).or_insert_with(|| {
        let flags = match std::fs::read(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Flags::default(),
            data => data
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Flags {
                    all: true,
                    ..Default::default()
                }),
        };
        watch::channel(flags).0
    })
}
pub fn flags(paths: &AppPaths) -> Flags {
    *channel(&mut STATE.lock().unwrap(), paths).borrow()
}
pub fn set(paths: &AppPaths, scope: &str, paused: bool) -> Result<(), AppError> {
    let mut state = STATE.lock().unwrap();
    let tx = channel(&mut state, paths);
    let mut next = *tx.borrow();
    *match scope {
        "all" => &mut next.all,
        "vision" => &mut next.vision,
        "speech" => &mut next.speech,
        "ocr" => &mut next.ocr,
        "search" => &mut next.search,
        _ => return Err(AppError::ValidationError("Unknown AI task".into())),
    } = paused;
    let mut file = tempfile::NamedTempFile::new_in(&paths.config_dir)?;
    serde_json::to_writer(&mut file, &next)?;
    file.as_file().sync_all()?;
    file.persist(paths.config_dir.join("ai-pause.json"))
        .map_err(|e| e.error)?;
    tx.send_replace(next);
    Ok(())
}
pub async fn run<T>(
    paths: &AppPaths,
    scope: &str,
    work: impl Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    let mut rx = channel(&mut STATE.lock().unwrap(), paths).subscribe();
    if rx.borrow_and_update().blocked(scope) {
        return Err(AppError::ValidationError(
            "This feature is paused in Settings.".into(),
        ));
    }
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            _=rx.changed()=>if rx.borrow_and_update().blocked(scope){return Err(AppError::Cancelled)},
            result=&mut work=>return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn pause_survives_restart_and_stops_running_work() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(tmp.path());
        paths.ensure_dirs().unwrap();
        let work = run::<()>(&paths, "speech", std::future::pending());
        tokio::pin!(work);
        tokio::select! {biased; _=&mut work=>panic!(),_=tokio::task::yield_now()=>{}}
        set(&paths, "speech", true).unwrap();
        assert!(matches!(work.await, Err(AppError::Cancelled)));
        set(&paths, "all", true).unwrap();
        set(&paths, "all", false).unwrap();
        STATE
            .lock()
            .unwrap()
            .remove(&paths.config_dir.join("ai-pause.json"));
        assert!(flags(&paths).speech);
        assert!(!flags(&paths).blocked("vision"));
    }
}
