use super::{AppError, AppPaths, LLAMA, SPEECH, VISION, WHISPER, packs, runtime};
use filesmate_worker_api::artifacts::Artifact;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Deserialize)]
struct Engine {
    version: String,
    exe: String,
    archive: Artifact,
    files: BTreeMap<String, String>,
}

fn spec(id: &str) -> Option<(Engine, &'static str)> {
    let (data, key) = match id {
        VISION => (include_str!("llama.json"), LLAMA),
        SPEECH => (include_str!("whisper.json"), WHISPER),
        _ => return None,
    };
    Some((
        serde_json::from_str(data).expect("embedded engine manifest"),
        key,
    ))
}
fn invalid() -> AppError {
    AppError::ValidationError("Engine verification failed. Repair it in Settings.".into())
}
fn check(dir: &Path, engine: &Engine) -> Result<(), AppError> {
    if !dir.is_dir() {
        return Err(invalid());
    }
    packs::directory(dir)?;
    if fs::read_dir(dir)?.count() != engine.files.len() {
        return Err(invalid());
    }
    for (entry, hash) in &engine.files {
        let path = dir.join(Path::new(entry).file_name().ok_or_else(invalid)?);
        let mut file = filesmate_worker_api::input::open(&path)?;
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        std::io::copy(&mut file, &mut digest)?;
        if format!("{:x}", digest.finalize()) != *hash {
            return Err(invalid());
        }
    }
    Ok(())
}
fn destination(paths: &AppPaths, id: &str, engine: &Engine) -> PathBuf {
    paths
        .models_dir
        .join(id)
        .join(format!("engine-{}", engine.version))
}
fn current(paths: &AppPaths, id: &str) -> Result<PathBuf, AppError> {
    let (engine, key) = spec(id).ok_or_else(invalid)?;
    if std::env::var_os(key).is_some() {
        return runtime(key);
    }
    let dir = destination(paths, id, &engine);
    check(&dir, &engine).map_err(|_| {
        AppError::ModelNotInstalled("Set up or repair this feature in Settings.".into())
    })?;
    Ok(dir.join(engine.exe))
}
// b13171's CPU archive has byte-identical files except for the Vulkan plugin.
// Keep verified offline installations usable until the user opts into the update.
pub(crate) fn legacy_cpu(paths: &AppPaths, id: &str) -> Option<PathBuf> {
    if id != VISION || std::env::var_os(LLAMA).is_some() {
        return None;
    }
    let (mut engine, _) = spec(id)?;
    engine.version = "b13171".into();
    engine.files.remove("ggml-vulkan.dll")?;
    let dir = destination(paths, id, &engine);
    check(&dir, &engine).ok()?;
    Some(dir.join(engine.exe))
}
pub fn resolve(paths: &AppPaths, id: &str) -> Result<PathBuf, AppError> {
    current(paths, id).or_else(|e| legacy_cpu(paths, id).ok_or(e))
}
pub fn needed(paths: &AppPaths, id: &str) -> u64 {
    spec(id).map_or(0, |(engine, _)| {
        if current(paths, id).is_ok() {
            0
        } else {
            engine.archive.bytes
        }
    })
}
pub fn ensure(
    paths: &AppPaths,
    id: &str,
    cancel: &AtomicBool,
    progress: impl FnMut(u64),
) -> Result<(), AppError> {
    static LOCK: Mutex<()> = Mutex::new(());
    let Some((engine, key)) = spec(id) else {
        return Ok(());
    };
    let _lock = LOCK.lock().map_err(|_| invalid())?;
    if std::env::var_os(key).is_some() {
        return runtime(key).map(|_| ());
    }
    if current(paths, id).is_ok() {
        return Ok(());
    }
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err(AppError::ModelNotInstalled(format!(
            "Configure {key} and its SHA-256 hash on this platform."
        )));
    }
    let check_cancel = || {
        if cancel.load(Ordering::Acquire) {
            Err(AppError::Cancelled)
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    let root = paths.models_dir.join(id);
    packs::directory(&paths.models_dir)?;
    packs::directory(&root)?;
    let stage = tempfile::tempdir_in(&root)?;
    let zip = stage.path().join("download.zip");
    let mut out = fs::File::create_new(&zip)?;
    packs::transfer(&engine.archive, &mut out, 0, cancel, packs::fetch, progress)?;
    drop(out);
    engine.archive.verify(&zip)?;
    let mut archive = zip::ZipArchive::new(fs::File::open(zip)?).map_err(|_| invalid())?;
    let dir = stage.path().join("verified");
    fs::create_dir(&dir)?;
    // Only manifest keys are looked up. Never use an archive path as an output path.
    for key in engine.files.keys() {
        check_cancel()?;
        let mut member = archive.by_name(key).map_err(|_| invalid())?;
        let mut output =
            fs::File::create_new(dir.join(Path::new(key).file_name().ok_or_else(invalid)?))?;
        std::io::copy(&mut member, &mut output)?;
        output.sync_all()?;
    }
    check(&dir, &engine)?;
    check_cancel()?;
    packs::replace_dir(&dir, &destination(paths, id, &engine))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unlisted_files_and_changed_binaries() {
        let tmp = tempfile::tempdir().unwrap();
        let mut engine = spec(VISION).unwrap().0;
        engine.files = BTreeMap::from([(
            "test.exe".into(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        )]);
        let exe = tmp.path().join("test.exe");
        fs::write(&exe, b"abc").unwrap();
        check(tmp.path(), &engine).unwrap();
        fs::write(&exe, b"bad").unwrap();
        assert!(check(tmp.path(), &engine).is_err());
        fs::write(exe, b"abc").unwrap();
        fs::write(tmp.path().join("extra.dll"), b"abc").unwrap();
        assert!(check(tmp.path(), &engine).is_err());
    }
}
