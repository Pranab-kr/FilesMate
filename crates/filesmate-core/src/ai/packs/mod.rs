use crate::{config::AppPaths, domain::AppError};
use filesmate_worker_api::artifacts::Artifact;
pub use filesmate_worker_api::artifacts::{BGE, CATALOG, OCR, Pack};
use serde::Serialize;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub pack_id: String,
    pub version: String,
    pub license: String,
    pub total_bytes: u64,
    pub disk_bytes: u64,
    pub engine_update_bytes: u64,
    pub status: &'static str,
}
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Progress<'a> {
    pub pack_id: &'a str,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub stage: &'static str,
}

pub fn find(id: &str) -> Result<&'static Pack, AppError> {
    CATALOG
        .iter()
        .find(|p| p.pack_id == id)
        .ok_or_else(|| AppError::ValidationError("unknown model pack".into()))
}
pub(crate) fn directory(path: &Path) -> Result<(), AppError> {
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let m = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let reparse = std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0;
    #[cfg(not(windows))]
    let reparse = m.is_symlink();
    if !m.is_dir() || reparse {
        return Err(AppError::ValidationError("unsafe model directory".into()));
    }
    Ok(())
}
fn usage(dir: &Path) -> std::io::Result<u64> {
    if !dir.try_exists()? {
        return Ok(0);
    }
    let mut bytes = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_file() {
            bytes += entry.metadata()?.len()
        } else if kind.is_dir() {
            directory(&entry.path()).map_err(std::io::Error::other)?;
            bytes += usage(&entry.path())?;
        }
    }
    Ok(bytes)
}
pub fn active(paths: &AppPaths, pack: &Pack) -> Option<PathBuf> {
    let dir = paths.model_pack_dir(&pack.pack_id, &pack.version);
    let ptr = dir.parent()?.join("current.json");
    let mut data = Vec::new();
    filesmate_worker_api::input::open(&ptr)
        .ok()?
        .take(512)
        .read_to_end(&mut data)
        .ok()?;
    (serde_json::from_slice::<String>(&data).ok()? == pack.version && dir.is_dir()).then_some(dir)
}
pub fn list(paths: &AppPaths) -> Result<Vec<Status>, AppError> {
    CATALOG
        .iter()
        .map(|p| {
            let root = paths.models_dir.join(&p.pack_id);
            if root.try_exists()? {
                directory(&root)?;
            }
            let engine = super::tier3::managed::needed(paths, &p.pack_id);
            let legacy =
                engine > 0 && super::tier3::managed::legacy_cpu(paths, &p.pack_id).is_some();
            let status = if let Some(dir) = active(paths, p) {
                if (engine == 0 || legacy)
                    && p.files.iter().all(|a| a.verify(&dir.join(&a.name)).is_ok())
                {
                    "Ready"
                } else {
                    "Error"
                }
            } else {
                "NotInstalled"
            };
            Ok(Status {
                pack_id: p.pack_id.clone(),
                version: p.version.clone(),
                license: p.license.clone(),
                total_bytes: p.files.iter().map(|a| a.bytes).sum::<u64>() + engine,
                disk_bytes: usage(&root)?,
                engine_update_bytes: if legacy && status == "Ready" {
                    engine
                } else {
                    0
                },
                status,
            })
        })
        .collect()
}
pub fn delete(paths: &AppPaths, id: &str) -> Result<u64, AppError> {
    let root = paths.models_dir.join(&find(id)?.pack_id);
    if !root.try_exists()? {
        return Ok(0);
    }
    directory(&paths.models_dir)?;
    directory(&root)?;
    let bytes = usage(&root)?;
    fs::remove_dir_all(root)?;
    Ok(bytes)
}

pub(crate) fn fetch(a: &Artifact, start: u64) -> Result<(bool, Box<dyn Read>), AppError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .timeout_global(Some(Duration::from_secs(900)))
        .build()
        .into();
    let mut req = agent.get(&a.url).header("Accept-Encoding", "identity");
    if start > 0 {
        req = req.header("Range", format!("bytes={start}-"));
    }
    let response = req
        .call()
        .map_err(|e| AppError::Internal(format!("model download failed: {e}")))?;
    let partial = response.status() == 206;
    if partial {
        let expected = format!("bytes {start}-{}/{}", a.bytes - 1, a.bytes);
        if response
            .headers()
            .get("Content-Range")
            .and_then(|s| s.to_str().ok())
            != Some(&expected)
        {
            return Err(AppError::ValidationError("invalid download range".into()));
        }
    } else if response.status() != 200 {
        return Err(AppError::Internal("unexpected HTTP status".into()));
    }
    Ok((partial, Box::new(response.into_body().into_reader())))
}

// Only reconnect on transport failures. Disk and verification failures are final.
pub(crate) fn transfer(
    artifact: &Artifact,
    file: &mut fs::File,
    mut n: u64,
    cancel: &AtomicBool,
    mut download: impl FnMut(&Artifact, u64) -> Result<(bool, Box<dyn Read>), AppError>,
    mut progress: impl FnMut(u64),
) -> Result<(), AppError> {
    use std::io::Seek;
    let mut buf = [0; 65536];
    for attempt in 0..3 {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::Cancelled);
        }
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250 * attempt));
            if cancel.load(Ordering::Acquire) {
                return Err(AppError::Cancelled);
            }
        }
        let (append, mut reader) = match download(artifact, n) {
            Err(AppError::Internal(_)) if attempt < 2 => continue,
            other => other?,
        };
        if !append && n > 0 {
            file.set_len(0)?;
            file.rewind()?;
            n = 0;
        }
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(AppError::Cancelled);
            }
            let read = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            n += read as u64;
            if n > artifact.bytes {
                return Err(AppError::ValidationError(
                    "download exceeds pinned size".into(),
                ));
            }
            file.write_all(&buf[..read])?;
            progress(n);
            if n == artifact.bytes {
                return Ok(());
            }
        }
    }
    Err(AppError::Internal(
        "Download interrupted after three attempts. Check your connection and retry setup.".into(),
    ))
}

pub fn download(
    paths: &AppPaths,
    id: &str,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
) -> Result<(), AppError> {
    let p = find(id)?;
    let extra = super::tier3::managed::needed(paths, id);
    let total = extra + p.files.iter().map(|a| a.bytes).sum::<u64>();
    let valid = extra > 0
        && active(paths, p)
            .is_some_and(|dir| p.files.iter().all(|a| a.verify(&dir.join(&a.name)).is_ok()));
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let root = paths
            .models_dir
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        let mut available = 0;
        // SAFETY: root is NUL terminated and the output pointer is valid for this call.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                root.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        let required =
            if valid { 0 } else { total - extra } + if extra > 0 { extra + (160 << 20) } else { 0 };
        if ok != 0 && available < required {
            return Err(AppError::ValidationError(format!(
                "Free at least {} MiB for setup.",
                required.div_ceil(1 << 20)
            )));
        }
    }
    super::tier3::managed::ensure(paths, id, cancel, |n| {
        progress(Progress {
            pack_id: id,
            downloaded_bytes: n,
            total_bytes: if valid { extra } else { total },
            stage: "Setting up engine",
        })
    })?;
    if valid {
        return Ok(());
    }
    install(
        paths,
        p,
        cancel,
        |mut event| {
            event.downloaded_bytes += extra;
            event.total_bytes = total;
            progress(event)
        },
        fetch,
    )
}
fn install(
    paths: &AppPaths,
    p: &Pack,
    cancel: &AtomicBool,
    mut progress: impl FnMut(Progress),
    mut download: impl FnMut(&Artifact, u64) -> Result<(bool, Box<dyn Read>), AppError>,
) -> Result<(), AppError> {
    let root = paths.models_dir.join(&p.pack_id);
    let stage = root.join(format!(".{}.partial", p.version));
    let dest = root.join(&p.version);
    for dir in [&paths.models_dir, &root, &stage] {
        directory(dir)?;
    }
    let check = || {
        if cancel.load(Ordering::Acquire) {
            Err(AppError::Cancelled)
        } else {
            Ok(())
        }
    };
    let total_bytes = p.files.iter().map(|a| a.bytes).sum();
    let mut done = 0;
    let result = (|| {
        check()?;
        let exists = dest.try_exists()?;
        if exists {
            directory(&dest)?;
        }
        if exists
            && p.files
                .iter()
                .all(|a| a.verify(&dest.join(&a.name)).is_ok())
        {
            fs::remove_dir_all(&stage)?;
        } else {
            for a in &p.files {
                check()?;
                let path = stage.join(&a.name);
                // Recreate a partial in a fresh exclusive file. Never open a
                // pre-existing path for writing (including hard links).
                let mut file = tempfile::NamedTempFile::new_in(&stage)?;
                let mut n = 0;
                if path.try_exists()? {
                    let old = filesmate_worker_api::input::open(&path)?;
                    if old.metadata()?.len() <= a.bytes {
                        n = std::io::copy(&mut old.take(a.bytes), &mut file)?;
                    }
                }
                if n < a.bytes {
                    let result =
                        transfer(a, file.as_file_mut(), n, cancel, &mut download, |bytes| {
                            n = bytes;
                            progress(Progress {
                                pack_id: &p.pack_id,
                                downloaded_bytes: done + n,
                                total_bytes,
                                stage: "Downloading",
                            });
                        });
                    file.as_file().sync_all()?;
                    file.persist(&path).map_err(|e| e.error)?;
                    result?;
                }
                progress(Progress {
                    pack_id: &p.pack_id,
                    downloaded_bytes: done + n,
                    total_bytes,
                    stage: "VerifyingSha256",
                });
                if let Err(e) = a.verify(&path) {
                    fs::remove_file(&path)?;
                    return Err(e.into());
                }
                done += n;
            }
            check()?;
            replace_dir(&stage, &dest)?;
        }
        let mut ptr = tempfile::NamedTempFile::new_in(&root)?;
        serde_json::to_writer(&mut ptr, &p.version)?;
        ptr.as_file().sync_all()?;
        ptr.persist(root.join("current.json"))
            .map_err(|e| e.error)?;
        Ok(())
    })();
    if matches!(result, Err(AppError::Cancelled)) && stage.exists() {
        fs::remove_dir_all(stage)?;
    }
    result
}

pub(crate) fn replace_dir(stage: &Path, dest: &Path) -> Result<(), AppError> {
    if !dest.try_exists()? {
        return Ok(fs::rename(stage, dest)?);
    }
    directory(dest)?;
    let backup = tempfile::tempdir_in(dest.parent().unwrap())?;
    let old = backup.path().join("previous");
    fs::rename(dest, &old)?;
    if let Err(e) = fs::rename(stage, dest) {
        if fs::rename(&old, dest).is_err() {
            let _ = backup.keep();
        }
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_file_tasks_are_available() {
        let ids = CATALOG
            .iter()
            .map(|p| p.pack_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 4);
        for id in [
            OCR,
            BGE,
            super::super::tier3::VISION,
            super::super::tier3::SPEECH,
        ] {
            assert!(ids.contains(&id));
        }
    }
    #[test]
    fn read_timeout_reconnects_at_last_written_byte() {
        struct Stall;
        impl Read for Stall {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::TimedOut.into())
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(temp.path());
        paths.ensure_dirs().unwrap();
        let pack = fixture();
        let mut requests = Vec::new();
        install(
            &paths,
            &pack,
            &AtomicBool::new(false),
            |_| {},
            |_, offset| {
                requests.push(offset);
                match offset {
                    0 => Ok((false, Box::new((&b"ab"[..]).chain(Stall)))),
                    2 => Ok((true, Box::new(&b"c"[..]))),
                    _ => panic!("unexpected offset"),
                }
            },
        )
        .unwrap();
        assert_eq!(requests, [0, 2]);
        assert_eq!(
            fs::read(active(&paths, &pack).unwrap().join("model")).unwrap(),
            b"abc"
        );
    }
    #[test]
    fn failed_update_keeps_working_version() {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(temp.path());
        paths.ensure_dirs().unwrap();
        let original = fixture();
        let cancel = AtomicBool::new(false);
        install(
            &paths,
            &original,
            &cancel,
            |_| {},
            |_, _| Ok((false, Box::new(&b"abc"[..]))),
        )
        .unwrap();
        let mut update = fixture();
        update.version = "next".into();
        assert!(
            install(
                &paths,
                &update,
                &cancel,
                |_| {},
                |_, _| Ok((false, Box::new(&b"bad"[..])))
            )
            .is_err()
        );
        assert!(active(&paths, &update).is_none());
        assert_eq!(
            fs::read(active(&paths, &original).unwrap().join("model")).unwrap(),
            b"abc"
        );
    }
    #[test]
    fn deleting_vision_leaves_transcription_installed() {
        use crate::ai::tier3::{SPEECH, VISION};
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(temp.path());
        for id in [SPEECH, VISION] {
            let dir = paths.models_dir.join(id).join("engine-test");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("engine"), b"installed").unwrap();
        }
        delete(&paths, VISION).unwrap();
        assert_eq!(
            fs::read(paths.models_dir.join(SPEECH).join("engine-test/engine")).unwrap(),
            b"installed"
        );
    }
    #[test]
    fn repair_corrupt_install() {
        let temp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(temp.path());
        let pack = fixture();
        let dir = paths.model_pack_dir(OCR, &pack.version);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("model"), b"bad").unwrap();
        install(
            &paths,
            &pack,
            &AtomicBool::new(false),
            |_| {},
            |_, _| Ok((false, Box::new(&b"abc"[..]))),
        )
        .unwrap();
        assert_eq!(fs::read(dir.join("model")).unwrap(), b"abc");
    }
    fn fixture() -> Pack {
        Pack {
            pack_id: OCR.into(),
            version: "test".into(),
            license: "test".into(),
            encoder: None,
            files: vec![Artifact {
                name: "model".into(),
                bytes: 3,
                url: "offline".into(),
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            }],
        }
    }
    #[test]
    fn offline_resume_verify_activate_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(dir.path());
        paths.ensure_dirs().unwrap();
        let pack = fixture();
        let cancel = AtomicBool::new(false);
        assert!(
            list(&paths)
                .unwrap()
                .iter()
                .all(|p| p.status == "NotInstalled")
        );
        assert!(delete(&paths, "../other").is_err());
        assert!(
            install(
                &paths,
                &pack,
                &cancel,
                |_| {},
                |_, _| Ok((false, Box::new(&b"ab"[..])))
            )
            .is_err()
        );
        assert!(active(&paths, &pack).is_none());
        let mut events = vec![];
        install(
            &paths,
            &pack,
            &cancel,
            |p| events.push((p.stage, p.downloaded_bytes)),
            |_, offset| {
                assert_eq!(offset, 2);
                Ok((true, Box::new(&b"c"[..])))
            },
        )
        .unwrap();
        assert_eq!(events.last(), Some(&("VerifyingSha256", 3)));
        assert_eq!(
            fs::read(active(&paths, &pack).unwrap().join("model")).unwrap(),
            b"abc"
        );
        install(
            &paths,
            &pack,
            &cancel,
            |_| {},
            |_, _| panic!("must not fetch installed pack"),
        )
        .unwrap();
        assert!(delete(&paths, OCR).unwrap() >= 3);
        assert!(active(&paths, &pack).is_none());
    }
    #[test]
    fn tampering_and_cancellation_do_not_activate_or_leave_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(dir.path());
        paths.ensure_dirs().unwrap();
        let pack = fixture();
        let cancel = AtomicBool::new(false);
        let err = install(
            &paths,
            &pack,
            &cancel,
            |_| {},
            |_, _| Ok((false, Box::new(&b"abd"[..]))),
        )
        .unwrap_err();
        assert!(err.to_string().contains("SHA-256"));
        let stage = paths.models_dir.join(OCR).join(".test.partial");
        assert!(!stage.join("model").exists());
        let result = install(
            &paths,
            &pack,
            &cancel,
            |_| cancel.store(true, Ordering::Release),
            |_, _| Ok((false, Box::new(&b"abc"[..]))),
        );
        assert!(matches!(result, Err(AppError::Cancelled)));
        assert!(!stage.exists());
        assert!(active(&paths, &pack).is_none());
    }
    #[test]
    #[ignore = "explicit network smoke test downloads both pinned packs into a temporary directory"]
    fn live_download() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_override_root(dir.path());
        paths.ensure_dirs().unwrap();
        for id in [OCR, BGE] {
            download(&paths, id, &AtomicBool::new(false), |_| {}).unwrap();
            assert!(
                list(&paths)
                    .unwrap()
                    .iter()
                    .any(|p| p.pack_id == id && p.status == "Ready")
            );
            assert!(delete(&paths, id).unwrap() > 0);
        }
    }
}
