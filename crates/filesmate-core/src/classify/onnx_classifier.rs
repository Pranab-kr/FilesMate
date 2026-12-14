use super::{
    ClassificationInput, DeterministicClassification, calibration, default_rename_template,
    default_target_folder_template,
};
use crate::domain::{
    CategoryScore, ConfidenceBand, EvidenceItem, EvidenceSource, FileCategory, RoutingDecision,
};
use ort::{session::Session, value::Tensor};
use sha2::{Digest, Sha256};
use std::sync::{LazyLock, Mutex};

struct Models {
    classifier: Session,
    calibrator: Session,
    labels: Vec<FileCategory>,
}
static MODELS: LazyLock<Option<Mutex<Models>>> = LazyLock::new(|| Models::open().map(Mutex::new));

impl Models {
    fn open() -> Option<Self> {
        let info: serde_json::Value =
            serde_json::from_str(include_str!("tier1/tier1_manifest.json")).ok()?;
        if info["heldOutEce"].as_f64()? > 0.05
            || info["precisionAt085"].as_f64()? < 0.97
            || info["sensitivePrecisionAt092"].as_f64()? < 0.99
        {
            return None;
        }
        let load = |data: &[u8], field: &str| {
            if format!("{:x}", Sha256::digest(data)) != info[field].as_str()? {
                return None;
            }
            Session::builder()
                .ok()?
                .with_intra_threads(2)
                .ok()?
                .with_inter_threads(1)
                .ok()?
                .commit_from_memory(data)
                .ok()
        };
        let labels: Vec<_> = info["classes"]
            .as_array()?
            .iter()
            .map(|s| FileCategory::from_db_str(s.as_str()?))
            .collect::<Option<_>>()?;
        if labels.len() != FileCategory::COUNT {
            return None;
        }
        Some(Self {
            labels,
            classifier: load(
                include_bytes!("tier1/doc_classifier_v1.onnx"),
                "classifierSha256",
            )?,
            calibrator: load(
                include_bytes!("tier1/confidence_calibrator_v1.onnx"),
                "calibratorSha256",
            )?,
        })
    }
}
fn hash(token: &str) -> usize {
    token.bytes().fold(2166136261_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16777619)
    }) as usize
}
fn vector(input: &ClassificationInput<'_>) -> Vec<f32> {
    let mut v = vec![0.; 4096];
    let text = input
        .extraction
        .text
        .chars()
        .take(4000)
        .collect::<String>()
        .to_lowercase();
    let name = input.filename.to_lowercase();
    for (source, weight) in [(&text, 1.), (&name, 2.)] {
        for word in source
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
        {
            v[hash(&format!("word:{word}")) % 3072] = weight;
        }
    }
    // Reserve separate buckets for structural signals and filename n-grams.
    let mut structural = |s: &str, value| v[3072 + hash(s) % 1024] = value;
    for n in 3..=5 {
        for gram in name.chars().collect::<Vec<_>>().windows(n) {
            structural(&gram.iter().collect::<String>(), 2.);
        }
    }
    for pair in text.split_whitespace().collect::<Vec<_>>().windows(2) {
        structural(&pair.join(" "), 1.);
    }
    for value in [
        input.metadata_value("origin_host"),
        input.extension.as_deref(),
        input.extraction.detected_mime.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        structural(value, 1.);
    }
    structural(&format!("size:{}", input.file_size.max(1).ilog2()), 1.);
    v
}

fn predict(
    input: &ClassificationInput<'_>,
    known: &DeterministicClassification,
) -> Option<(FileCategory, f32, f32)> {
    let mut models = MODELS.as_ref()?.lock().ok()?;
    let tensor = Tensor::from_array(([1, 4096], vector(input))).ok()?;
    let logits = models.classifier.run(ort::inputs![tensor]).ok()?[0]
        .try_extract_tensor::<f32>()
        .ok()?
        .1
        .to_vec();
    let (idx, &max) = logits
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))?;
    let category = *models.labels.get(idx)?;
    let mut probs: Vec<_> = logits.iter().map(|z| (z - max).exp()).collect();
    let sum = probs.iter().sum::<f32>();
    for p in &mut probs {
        *p /= sum
    }
    probs.sort_by(|a, b| b.total_cmp(a));
    let x = calibration::features(input, known, category, &probs, max);
    let tensor = Tensor::from_array(([1, 40], x.to_vec())).ok()?;
    let score = models.calibrator.run(ort::inputs![tensor]).ok()?[0]
        .try_extract_tensor::<f32>()
        .ok()?
        .1[0];
    score
        .is_finite()
        .then_some((category, score.clamp(0., 1.), probs[0]))
}

pub fn refine(input: &ClassificationInput<'_>, known: &mut DeterministicClassification) {
    if known.rule_id.is_some() || known.habit_id.is_some() {
        return;
    }
    let Some((category, score, top)) = predict(input, known) else {
        return;
    };
    known.evidence.push(EvidenceItem {
        source: EvidenceSource::OnnxClassifier,
        label: "Local document classifier".into(),
        detail: format!(
            "{} ({:.0}% model probability, {:.0}% calibrated)",
            category.display_label(),
            top * 100.,
            score * 100.
        ),
        weight: score,
    });
    // Synthetic training never grants permission to move a file. Only corroborate
    // an existing auto decision or suggest a category for generic documents.
    if category != known.category
        && top >= 0.55
        && category != FileCategory::Other
        && matches!(known.category, FileCategory::Other | FileCategory::Document)
    {
        known.category = category;
        known.primary_source = EvidenceSource::OnnxClassifier;
        known.target_folder_template = default_target_folder_template(category).into();
        known.rename_template = default_rename_template(category).into();
        known.category_candidates.retain(|c| c.category != category);
        known
            .category_candidates
            .insert(0, CategoryScore { category, score });
        known.confidence = score.min(0.78);
        known.routing_decision = RoutingDecision::HoldForReview;
    } else if category == known.category {
        known.confidence = known.confidence.min(score);
    }
    known.confidence_band =
        ConfidenceBand::from_confidence(known.confidence, known.category.is_sensitive());
    if category != known.category
        || known.confidence_band != ConfidenceBand::High
        || input.extraction.partial_extraction
        || input.extraction.mime_ext_mismatch
        || input.extraction.metadata.contains_key("ocr_confidence")
    {
        known.routing_decision = RoutingDecision::HoldForReview;
    }
}
