use super::{Process, SPEECH, prepare};
use crate::{config::AppPaths, domain::AppError, extract::WorkerPool};
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;

#[derive(Debug)]
pub struct Segment {
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}
#[derive(Deserialize)]
struct Transcript {
    transcription: Vec<Line>,
}
#[derive(Deserialize)]
struct Line {
    offsets: Offsets,
    text: String,
}
#[derive(Deserialize)]
struct Offsets {
    from: u32,
    to: u32,
}

pub fn parse(bytes: &[u8]) -> Result<Vec<Segment>, AppError> {
    let transcript: Transcript = serde_json::from_slice(bytes)?;
    let mut result = Vec::new();
    let mut previous = 0;
    let mut budget = 0;
    for line in transcript.transcription {
        let Offsets { from, to } = line.offsets;
        let text = line.text.trim();
        budget += text.len();
        if from >= to || from < previous || to > 180_000 || budget > 64000 || result.len() >= 1000 {
            return Err(AppError::ValidationError(
                "Invalid speech segment bounds".into(),
            ));
        }
        previous = from;
        if !text.is_empty() {
            result.push(Segment {
                start_ms: from,
                end_ms: to,
                text: text.into(),
            });
        }
    }
    Ok(result)
}
pub struct Whisper {
    exe: PathBuf,
    model: PathBuf,
}
impl Whisper {
    pub fn open(paths: &AppPaths) -> Result<Self, AppError> {
        let (exe, dir) = prepare(paths, SPEECH)?;
        Ok(Self {
            exe,
            model: dir.join("model.bin"),
        })
    }
    pub async fn transcribe(
        &self,
        paths: &AppPaths,
        worker: &WorkerPool,
        path: &Path,
        hash: &str,
    ) -> Result<Vec<Segment>, AppError> {
        super::pause::run(paths, "speech", async {
            let dir = tempfile::tempdir_in(&paths.cache_dir)?;
            worker.decode_audio(path, hash, dir.path()).await?;
            let mut cmd = Command::new(&self.exe);
            cmd.current_dir(dir.path())
                .arg("-m")
                .arg(&self.model)
                .args(["-f", "audio.wav", "-oj", "-of", "speech", "-l", "en", "-np"])
                .stderr(Stdio::null());
            let mut process = Process::spawn(cmd, 2 << 30)?;
            let result = tokio::time::timeout(Duration::from_secs(300), process.child.wait())
                .await
                .map_err(|_| AppError::WorkerTimeout("Speech recognition".into()))??;
            process.guard.mark_exited();
            if !result.success() {
                return Err(AppError::WorkerCrashed("Local transcription failed".into()));
            }
            let mut bytes = Vec::new();
            filesmate_worker_api::input::open(&dir.path().join("speech.json"))?
                .take(2 << 20)
                .read_to_end(&mut bytes)?;
            parse(&bytes)
        })
        .await
    }
}
