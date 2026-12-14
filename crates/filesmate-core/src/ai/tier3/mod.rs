pub mod gbnf;
mod llama_server;
pub mod managed;
pub mod pause;
pub mod whisper;
pub use llama_server::Vision;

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

pub const VISION: &str = "smolvlm";
pub const SPEECH: &str = "whisper-base-en-q5";
const LLAMA: &str = "FILESMATE_LLAMA_SERVER";
const WHISPER: &str = "FILESMATE_WHISPER_CLI";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub paused: pause::Flags,
    pub vision_ready: bool,
    pub speech_ready: bool,
    pub llama_configured: bool,
    pub whisper_configured: bool,
    pub total_ram_mb: u64,
}
pub fn status(paths: &AppPaths) -> Status {
    let total_ram_mb = hardware::profile().total_ram_mb;
    let llama_configured = managed::resolve(paths, VISION).is_ok();
    let whisper_configured = managed::resolve(paths, SPEECH).is_ok();
    let installed = |id| {
        packs::find(id)
            .ok()
            .and_then(|p| packs::active(paths, p))
            .is_some()
    };
    Status {
        paused: pause::flags(paths),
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
    let dir = packs::active(paths, pack).ok_or_else(|| {
        let feature = if id == VISION {
            "Name pictures and scans"
        } else {
            "Search spoken words"
        };
        AppError::ModelNotInstalled(format!(
            "Set up “{feature}” in Settings → AI on this device."
        ))
    })?;
    let exe = managed::resolve(paths, id)?;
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
    fn spawn(cmd: Command, limit: u64) -> Result<Self, AppError> {
        Self::spawn_with_output(cmd, limit, Stdio::null())
    }
    fn spawn_with_output(mut cmd: Command, limit: u64, stdout: Stdio) -> Result<Self, AppError> {
        // Allow address space for GPU mappings in addition to model memory.
        configure_command_containment(&mut cmd, limit, limit * 4);
        let child = cmd
            .stdin(Stdio::null())
            .stdout(stdout)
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
