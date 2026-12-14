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
fn directory(path: &Path) -> Result<(), AppError> {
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
        // Keep previously downloaded packs available for offline use and removal.
        .filter(|p| {
            p.pack_id != super::tier3::LEGACY_TEXT || paths.models_dir.join(&p.pack_id).exists()
        })
        .map(|p| {
            let root = paths.models_dir.join(&p.pack_id);
            if root.try_exists()? {
                directory(&root)?;
            }
            let status = if let Some(dir) = active(paths, p) {
                if p.files.iter().all(|a| a.verify(&dir.join(&a.name)).is_ok()) {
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
                total_bytes: p.files.iter().map(|a| a.bytes).sum(),
                disk_bytes: usage(&root)?,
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

fn fetch(a: &Artifact, start: u64) -> Result<(bool, Box<dyn Read>), AppError> {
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

pub fn download(
    paths: &AppPaths,
    id: &str,
    cancel: &AtomicBool,
    progress: impl FnMut(Progress),
) -> Result<(), AppError> {
    install(paths, find(id)?, cancel, progress, fetch)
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
        if dest.try_exists()? {
            directory(&dest)?;
            for a in &p.files {
                a.verify(&dest.join(&a.name))?;
            }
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
                    let (append, mut reader) = download(a, n)?;
                    if !append && n > 0 {
                        file = tempfile::NamedTempFile::new_in(&stage)?;
                        n = 0;
                    }
                    let mut buf = [0; 65536];
                    let transfer = (|| {
                        loop {
                            check()?;
                            let read = reader.read(&mut buf)?;
                            if read == 0 {
                                break;
                            }
                            n += read as u64;
                            if n > a.bytes {
                                return Err(AppError::ValidationError(
                                    "download exceeds pinned size".into(),
                                ));
                            }
                            file.write_all(&buf[..read])?;
                            progress(Progress {
                                pack_id: &p.pack_id,
                                downloaded_bytes: done + n,
                                total_bytes,
                                stage: "Downloading",
                            });
                        }
                        Ok(())
                    })();
                    if n <= a.bytes {
                        file.as_file().sync_all()?;
                        file.persist(&path).map_err(|e| e.error)?;
                    }
                    transfer?;
                }
                if n < a.bytes {
                    return Err(AppError::Internal(
                        "download interrupted, retry to resume".into(),
                    ));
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
            fs::rename(&stage, &dest)?;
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

#[cfg(test)]
mod tests {
    use super::*;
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
