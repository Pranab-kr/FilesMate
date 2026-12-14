use super::{Embedder, IndexStore};
use crate::{
    FilesMateCore,
    ai::{
        packs,
        tier2::rapid_ocr,
        tier3::{self, whisper::Whisper},
    },
    classify::{ClassificationInput, classify_local},
    domain::AppError,
    extract::{ExtractOptions, WorkerPool},
    pipeline,
};
use std::{collections::HashSet, path::Path};

pub fn encoder(core: &FilesMateCore) -> Option<Box<dyn Embedder + Send>> {
    if tier3::pause::flags(core.paths()).blocked("search") {
        return None;
    }
    #[cfg(feature = "onnx")]
    {
        crate::ai::tier2::embedder::OnnxEmbedder::open(core.paths())
            .ok()
            .map(|v| Box::new(v) as Box<dyn Embedder + Send>)
    }
    #[cfg(not(feature = "onnx"))]
    {
        let _ = core;
        None
    }
}

pub async fn reindex(
    core: &FilesMateCore,
    worker: &WorkerPool,
    root: &Path,
    full: bool,
    progress: impl FnMut(usize, usize, &'static str),
) -> Result<usize, AppError> {
    reindex_cancellable(core, worker, root, full, || false, progress).await
}

pub async fn reindex_cancellable(
    core: &FilesMateCore,
    worker: &WorkerPool,
    root: &Path,
    full: bool,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(usize, usize, &'static str),
) -> Result<usize, AppError> {
    if cancelled() {
        return Err(AppError::Cancelled);
    }
    pipeline::validate_scan_root(core.safety(), root)?;
    let safety = core
        .safety()
        .clone()
        .with_max_depth(pipeline::MAX_RECURSIVE_DEPTH);
    let mut skipped = Vec::new();
    let files = pipeline::discover_eligible_files(&safety, root, true, false, &mut skipped)?;
    let mut db = IndexStore::open(&core.paths().index_db_path())?;
    let paused = tier3::pause::flags(core.paths());
    let mut enc = encoder(core);
    let ocr = packs::find(packs::OCR)?;
    let ocr_version = packs::active(core.paths(), ocr).map(|_| ocr.version.as_str());
    let speech = tier3::status(core.paths()).speech_ready;
    let mut whisper = None;
    let rules = core.rules().list_rules()?;
    let habits = core.habits().list_habits()?;
    let config = blake3::hash(&serde_json::to_vec(&(&rules, &habits))?);
    let pipeline = format!(
        "v1:{config}:{:?}:{ocr_version:?}:{}",
        enc.as_ref().map(|e| e.model()),
        cfg!(feature = "onnx")
    );
    let mut live = HashSet::new();
    let mut failures = 0;
    let total = files.len();
    for (i, f) in files.iter().enumerate() {
        if cancelled() {
            return Err(AppError::Cancelled);
        }
        progress(i, total, "Extract");
        let media = speech
            && f.path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| {
                    matches!(
                        s.to_ascii_lowercase().as_str(),
                        "wav" | "mp3" | "m4a" | "ogg" | "flac" | "mp4" | "mkv" | "webm"
                    )
                });
        let speech_version = if media {
            format!("{pipeline}:{}", packs::find(tier3::SPEECH)?.version)
        } else {
            pipeline.clone()
        };
        let path = f
            .path
            .to_str()
            .ok_or_else(|| AppError::ValidationError("invalid path".into()))?;
        let mut ex = match worker
            .extract_with_options(
                &f.path,
                ExtractOptions {
                    compute_full_blake3: true,
                    generate_thumbnail: false,
                    ..Default::default()
                },
            )
            .await
        {
            Ok(v) => v,
            Err(_) => {
                failures += 1;
                continue;
            }
        };
        live.insert(path.to_owned());
        // Avoid replacing enriched rows with incomplete results during a pause.
        let now = tier3::pause::flags(core.paths());
        if (media && (paused.blocked("speech") || now.blocked("speech")))
            || (ocr_version.is_some()
                && !rapid_ocr::pages(&ex).is_empty()
                && (paused.blocked("ocr") || now.blocked("ocr")))
            || ((paused.blocked("search") || now.blocked("search"))
                && packs::active(core.paths(), packs::find(packs::BGE)?).is_some())
        {
            failures += 1;
            continue;
        }
        if !full && db.is_current(path, ex.content_hash.hex(), &speech_version)? {
            db.refresh_metadata(path, &ex)?;
            continue;
        }
        let mut version = speech_version.as_str();
        let mut segments = vec![];
        if media {
            progress(i, total, "Transcribe");
            let runtime = whisper.get_or_insert_with(|| Whisper::open(core.paths()));
            if let Ok(runtime) = runtime
                && let Ok(lines) = runtime
                    .transcribe(core.paths(), worker, &f.path, ex.content_hash.hex())
                    .await
            {
                segments = lines;
            } else {
                failures += 1;
                version = "retry-speech";
            }
        }
        if media && tier3::pause::flags(core.paths()).blocked("speech") {
            return Err(AppError::Cancelled);
        }
        if ocr_version.is_some() && !rapid_ocr::pages(&ex).is_empty() {
            if tier3::pause::flags(core.paths()).blocked("ocr") {
                return Err(AppError::Cancelled);
            }
            progress(i, total, "Ocr");
            if rapid_ocr::enrich(core.paths(), worker, &f.path, &mut ex)
                .await
                .is_err()
            {
                failures += 1;
                version = "retry-ocr";
            }
        }
        let input = ClassificationInput::from_extraction(
            &f.path,
            Some(&f.relative_path),
            ex.file_size,
            Some(ex.mtime_ns),
            &ex,
        );
        let category = classify_local(&input, &rules, &habits).category;
        if enc.is_some() {
            if tier3::pause::flags(core.paths()).blocked("search") {
                return Err(AppError::Cancelled);
            }
            progress(i, total, "Embed");
        }
        db.put_transcript(
            path,
            &ex,
            category,
            version,
            enc.as_deref_mut().map(|e| e as &mut dyn Embedder),
            &segments,
        )?;
    }
    if cancelled() {
        return Err(AppError::Cancelled);
    }
    if !skipped.iter().any(|s| s.reason.contains("scan file limit")) {
        db.prune(root, &live)?;
    }
    progress(total, total, "Extract");
    Ok(failures + skipped.len())
}
