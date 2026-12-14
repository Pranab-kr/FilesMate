pub mod gbnf;
mod llama_server;
pub mod whisper;
pub use llama_server::Assistant;

use crate::{
    ai::{hardware, packs},
    config::AppPaths,
    domain::AppError,
    extract::containment::{WorkerContainment, configure_command_containment},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::PathBuf, process::Stdio};
use tokio::process::{Child, Command};

pub const TEXT: &str = "qwen3.5-2b";
pub const LEGACY_TEXT: &str = "qwen2.5-3b";
pub const VISION: &str = "smolvlm";
pub const SPEECH: &str = "whisper-base-en-q5";
const LLAMA: &str = "FILESMATE_LLAMA_SERVER";
const WHISPER: &str = "FILESMATE_WHISPER_CLI";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub text_ready: bool,
    pub vision_ready: bool,
    pub speech_ready: bool,
    pub llama_configured: bool,
    pub whisper_configured: bool,
    pub total_ram_mb: u64,
}
fn configured(key: &str) -> bool {
    std::env::var_os(key).is_some_and(|p| PathBuf::from(p).is_absolute())
        && std::env::var(format!("{key}_SHA256"))
            .is_ok_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn text_pack(paths: &AppPaths) -> Option<&'static str> {
    [TEXT, LEGACY_TEXT].into_iter().find(|id| {
        packs::find(id)
            .ok()
            .and_then(|pack| packs::active(paths, pack))
            .is_some()
    })
}

#[test]
fn upgraded_text_pack_takes_priority_without_removing_the_offline_fallback() {
    let root = tempfile::tempdir().unwrap();
    let paths = AppPaths::from_override_root(root.path());
    let activate = |id: &str| {
        let pack = packs::find(id).unwrap();
        let dir = paths.model_pack_dir(id, &pack.version);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.parent().unwrap().join("current.json"),
            serde_json::to_vec(&pack.version).unwrap(),
        )
        .unwrap();
    };
    let legacy_listed = || {
        packs::list(&paths)
            .unwrap()
            .iter()
            .any(|pack| pack.pack_id == LEGACY_TEXT)
    };
    assert!(!legacy_listed());
    activate(LEGACY_TEXT);
    assert_eq!(text_pack(&paths), Some(LEGACY_TEXT));
    activate(TEXT);
    assert_eq!(text_pack(&paths), Some(TEXT));
    assert!(legacy_listed());
    packs::delete(&paths, TEXT).unwrap();
    assert_eq!(text_pack(&paths), Some(LEGACY_TEXT));
}

pub fn status(paths: &AppPaths) -> Status {
    let total_ram_mb = hardware::profile().total_ram_mb;
    let llama_configured = configured(LLAMA);
    let whisper_configured = configured(WHISPER);
    let installed = |id| {
        packs::find(id)
            .ok()
            .and_then(|p| packs::active(paths, p))
            .is_some()
    };
    Status {
        text_ready: total_ram_mb >= 7500 && llama_configured && text_pack(paths).is_some(),
        vision_ready: total_ram_mb >= 7500 && llama_configured && installed(VISION),
        speech_ready: total_ram_mb >= 3800 && whisper_configured && installed(SPEECH),
        total_ram_mb,
        llama_configured,
        whisper_configured,
    }
}

/// Runtime trust pins come from the local launcher, never the webview,
/// downloaded files, a PATH lookup or the document being processed.
fn runtime(key: &str) -> Result<PathBuf, AppError> {
    let missing = || {
        AppError::ModelNotInstalled(format!(
            "Configure {key} and {key}_SHA256 for the local runtime."
        ))
    };
    let path = PathBuf::from(std::env::var_os(key).ok_or_else(missing)?);
    let expected = std::env::var(format!("{key}_SHA256")).map_err(|_| missing())?;
    let mut file = filesmate_worker_api::input::open(&path)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest)?;
    if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&expected) {
        return Err(AppError::ValidationError(format!("{key} SHA-256 mismatch")));
    }
    Ok(path)
}

fn prepare(paths: &AppPaths, id: &str) -> Result<(PathBuf, PathBuf), AppError> {
    let required = if id == SPEECH { 3800 } else { 7500 };
    if hardware::profile().total_ram_mb < required {
        return Err(AppError::InsufficientHardware(format!(
            "{required} MiB RAM required for {id}"
        )));
    }
    let pack = packs::find(id)?;
    let dir = packs::active(paths, pack)
        .ok_or_else(|| AppError::ModelNotInstalled(format!("Download {id} in Settings.")))?;
    let exe = runtime(if id == SPEECH { WHISPER } else { LLAMA })?;
    for file in &pack.files {
        file.verify(&dir.join(&file.name))?;
    }
    Ok((exe, dir))
}

struct Process {
    child: Child,
    guard: WorkerContainment,
}
impl Process {
    fn spawn(mut cmd: Command, limit: u64) -> Result<Self, AppError> {
        // Allow address space for GPU mappings in addition to model memory.
        configure_command_containment(&mut cmd, limit, limit * 4);
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let guard = WorkerContainment::attach(&child, limit)?;
        Ok(Self { child, guard })
    }
    fn alive(&mut self) -> Result<bool, AppError> {
        if self.child.try_wait()?.is_some() {
            self.guard.mark_exited();
            return Ok(false);
        }
        Ok(true)
    }
}
