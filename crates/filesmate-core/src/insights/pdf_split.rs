use crate::{
    FilesMateCore,
    ai::{packs, tier2::rapid_ocr},
    classify::{ClassificationInput, classify_local},
    domain::{
        AppError, BatchId, ConfidenceBand, DecisionTrace, FileCategory, FileId, Proposal,
        RoutingDecision,
    },
    extract::{ExtractOptions, ExtractionResult, PdfSplitRange, WorkerPool},
    safety::{PathCapMode, validate_dest_path},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub start_page: u32,
    pub end_page: u32,
    pub output_filename: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub source_hash: String,
    pub page_count: u32,
    pub segments: Vec<Segment>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitResult {
    pub batch_id: BatchId,
    pub created_paths: Vec<PathBuf>,
}

fn invalid(msg: &str) -> AppError {
    AppError::ValidationError(msg.into())
}

pub async fn preview(
    core: &FilesMateCore,
    worker: &WorkerPool,
    path: &Path,
) -> Result<Preview, AppError> {
    core.safety().ensure_allowed(path, None)?;
    let ex = worker
        .extract_with_options(
            path,
            ExtractOptions {
                max_pdf_pages: 256,
                ..Default::default()
            },
        )
        .await?;
    let pdf = ex
        .pdf
        .as_ref()
        .filter(|p| !p.encrypted && (2..=256).contains(&p.page_count))
        .ok_or_else(|| invalid("Choose an unencrypted PDF with 2–256 pages."))?;
    let hash = ex.content_hash.hex();
    let mut pages = vec![String::new(); pdf.page_count as usize];
    let text: Vec<_> = ex.text.chars().collect();
    let mut offsets: Vec<(usize, usize)> = ex
        .metadata
        .iter()
        .filter_map(|(key, value)| {
            Some((
                key.strip_prefix("page_offset_")?.parse().ok()?,
                value.parse::<usize>().ok()?.checked_sub(1)?,
            ))
        })
        .collect();
    offsets.retain(|&(pos, p)| pos < text.len() && p < pages.len());
    offsets.sort_unstable();
    offsets.push((text.len(), pages.len()));
    for pair in offsets.windows(2) {
        pages[pair[0].1] = text[pair[0].0..pair[1].0].iter().collect();
    }
    let ocr = packs::active(core.paths(), packs::find(packs::OCR)?).is_some();
    let mut starts = vec![1];
    let mut previous = None;
    let header = regex::Regex::new(
        r"(?i)^\s*(?:(?:tax\s+)?invoice|receipt|statement|contract|purchase order|page 1 of)\b",
    )
    .unwrap();
    for (i, page) in pages.iter_mut().enumerate() {
        if page.trim().is_empty()
            && ocr
            && i < 32
            && let Ok(result) = rapid_ocr::page(core.paths(), worker, path, hash, i as u32).await
        {
            *page = result.full_text;
        }
        if page.trim().is_empty() {
            continue;
        }
        let page_ex = ExtractionResult {
            text: page.clone(),
            ..Default::default()
        };
        let input = ClassificationInput::from_extraction(
            Path::new("page.pdf"),
            None,
            ex.file_size,
            None,
            &page_ex,
        );
        let category = classify_local(&input, &[], &[]).category;
        if i > 0
            && starts.len() < 64
            && (header.is_match(page)
                || (matches!(category, FileCategory::Receipt | FileCategory::Invoice)
                    && previous.is_some_and(|p| p != category)))
        {
            starts.push(i as u32 + 1);
        }
        previous = Some(category);
    }
    starts.push(pdf.page_count + 1);
    let segments = starts
        .windows(2)
        .enumerate()
        .map(|(i, pair)| Segment {
            start_page: pair[0],
            end_page: pair[1] - 1,
            output_filename: format!(
                "{}-{:02}.pdf",
                path.file_stem().unwrap_or_default().to_string_lossy(),
                i + 1
            ),
        })
        .collect();
    Ok(Preview {
        source_hash: hash.into(),
        page_count: pdf.page_count,
        segments,
    })
}

pub async fn execute(
    core: &FilesMateCore,
    worker: &WorkerPool,
    path: &Path,
    dir: &Path,
    preview: Preview,
) -> Result<SplitResult, AppError> {
    let root = path.parent().ok_or_else(|| invalid("Missing PDF parent"))?;
    core.safety().ensure_allowed(path, Some(root))?;
    if !(2..=64).contains(&preview.segments.len()) || !(2..=256).contains(&preview.page_count) {
        return Err(invalid("Choose 2–64 parts from a PDF of up to 256 pages."));
    }
    let mut next = 1;
    let mut ranges = Vec::new();
    let mut paths = Vec::new();
    let mut names = HashSet::new();
    for s in &preview.segments {
        if s.start_page != next || s.end_page < next || s.end_page > preview.page_count {
            return Err(invalid("Cover every page once, in order."));
        }
        next = s.end_page + 1;
        let name = &s.output_filename;
        let dest = validate_dest_path(dir, name, PathCapMode::CurrentOs)
            .map_err(|_| invalid("Invalid output filename"))?;
        if name.contains(['/', '\\'])
            || !name.to_lowercase().ends_with(".pdf")
            || dest != dir.join(name)
            || !names.insert(name.to_lowercase())
            || dest.try_exists()?
        {
            return Err(invalid("Choose unique, unused PDF filenames."));
        }
        core.safety()
            .ensure_destination_allowed(&dest, root, None)?;
        paths.push(dest);
        ranges.push(PdfSplitRange {
            start_page: s.start_page,
            end_page: s.end_page,
            output_filename: name.clone(),
        });
    }
    if next != preview.page_count + 1 {
        return Err(invalid("Missing final pages."));
    }
    let staging = tempfile::tempdir_in(&core.paths().cache_dir)?;
    let staged = worker
        .split_pdf(path, &preview.source_hash, ranges, staging.path())
        .await?;
    if staged.len() != paths.len() {
        return Err(invalid("Incomplete PDF split"));
    }
    let mut outputs = Vec::new();
    let mut remaining = 200 * 1024 * 1024;
    for (i, (out, dest)) in staged.iter().zip(&paths).enumerate() {
        let segment = &preview.segments[i];
        let file = staging.path().join(format!("{i}.pdf"));
        if out.file_size > remaining
            || out.start_page != segment.start_page
            || out.end_page != segment.end_page
        {
            return Err(invalid("Unexpected split output"));
        }
        let mut data = Vec::new();
        filesmate_worker_api::input::open(&file)?
            .take(out.file_size + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 != out.file_size
            || !data.starts_with(b"%PDF-")
            || blake3::hash(&data).to_hex().as_str() != out.blake3_hex
        {
            return Err(invalid("Staged output verification failed"));
        }
        remaining -= out.file_size;
        let category = FileCategory::Document;
        let routing_decision = RoutingDecision::AutoApply;
        outputs.push((
            dest.clone(),
            data,
            Proposal {
                file_id: FileId::new(),
                source_path: path.to_string_lossy().into_owned(),
                proposed_dest_path: dest.to_string_lossy().into_owned(),
                category,
                confidence: 1.,
                confidence_band: ConfidenceBand::High,
                routing_decision,
                decision_trace: DecisionTrace::minimal(category, 1., routing_decision, "pdf_split"),
                warnings: vec![],
                rule_id: None,
            },
        ));
    }
    let batch_id = core.journal().publish_split(root, path, outputs)?;
    Ok(SplitResult {
        batch_id,
        created_paths: paths,
    })
}
