use crate::{
    ai::packs,
    config::AppPaths,
    domain::AppError,
    extract::{ExtractionResult, OcrResult, WorkerPool},
};
use std::{fs, path::Path};

pub fn pages(ex: &ExtractionResult) -> Vec<u32> {
    if let Some(pdf) = &ex.pdf
        && pdf.is_scanned_pdf
        && !pdf.encrypted
        && pdf.page_count > 0
    {
        let mut pages: Vec<_> = (0..pdf.page_count.min(3)).collect();
        if pdf.page_count > 3 {
            pages.push(pdf.page_count - 1)
        }
        return pages;
    }
    if let Some(img) = &ex.image
        && img.width >= 200
        && img.height >= 100
        && img.make.is_none()
        && img.model.is_none()
    {
        return vec![0];
    }
    vec![]
}

pub async fn page(
    paths: &AppPaths,
    worker: &WorkerPool,
    path: &Path,
    hash: &str,
    page: u32,
) -> Result<OcrResult, AppError> {
    if crate::ai::tier3::pause::flags(paths).blocked("ocr") {
        return Err(AppError::Cancelled);
    }
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::ValidationError("invalid OCR cache key".into()));
    }
    let pack = packs::find(packs::OCR)?;
    let models = packs::active(paths, pack)
        .ok_or_else(|| AppError::ModelNotInstalled(pack.pack_id.clone()))?;
    let dir = paths.cache_dir.join("ocr-cache").join(&pack.version);
    let cache = dir.join(format!("{hash}-{page}.json"));
    if let Ok(file) = filesmate_worker_api::input::open(&cache)
        && let Ok(value) = serde_json::from_reader(std::io::Read::take(file, 4 * 1024 * 1024))
    {
        return Ok(value);
    }
    let result = worker.ocr_page(path, page, &models, hash).await?;
    fs::create_dir_all(&dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, &result)?;
    tmp.persist(cache).map_err(|e| e.error)?;
    Ok(result)
}

pub async fn enrich(
    paths: &AppPaths,
    worker: &WorkerPool,
    path: &Path,
    ex: &mut ExtractionResult,
) -> Result<(), AppError> {
    let mut text = String::new();
    let mut confidence = 0.;
    let pages = pages(ex);
    let mut offsets = Vec::new();
    for &i in &pages {
        let result = page(paths, worker, path, ex.content_hash.hex(), i).await?;
        offsets.push((
            format!("page_offset_{}", text.chars().count()),
            (i + 1).to_string(),
        ));
        text.push_str(&result.full_text);
        text.push('\u{c}');
        confidence += result.mean_confidence;
    }
    if !text.trim().is_empty() {
        ex.metadata.retain(|k, _| !k.starts_with("page_offset_"));
        ex.metadata.extend(offsets);
        ex.text = text.trim_end().chars().take(16000).collect();
        ex.metadata.insert(
            "ocr_confidence".into(),
            (confidence / pages.len() as f32).to_string(),
        );
    }
    Ok(())
}
