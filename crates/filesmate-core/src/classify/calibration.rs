use super::{ClassificationInput, DeterministicClassification};
use crate::domain::FileCategory;

/// Stable feature order from AI_PIPELINE §3.4. Missing signals use zero.
/// Only distribution coefficients are fitted in the synthetic baseline.
pub fn features(
    input: &ClassificationInput<'_>,
    known: &DeterministicClassification,
    category: FileCategory,
    prob: &[f32],
    logit: f32,
) -> [f32; 40] {
    let mut x = [0.; 40];
    let ex = input.extraction;
    x[0] = prob[0];
    x[1] = prob[1];
    x[2] = prob[0] - prob[1];
    x[3] = -prob
        .iter()
        .filter(|p| **p > 0.)
        .map(|p| p * p.ln())
        .sum::<f32>()
        / (FileCategory::COUNT as f32).ln();
    x[4] = logit;
    x[5] = prob[..3].iter().sum();
    x[6] = 1. / FileCategory::COUNT as f32;
    x[7] = (category == FileCategory::Other) as u8 as f32;
    x[8] = (category == known.category) as u8 as f32;
    let norm = known
        .category_candidates
        .iter()
        .map(|c| c.score * c.score)
        .sum::<f32>()
        .sqrt();
    x[9] = known
        .category_candidates
        .iter()
        .find(|c| c.category == category)
        .map_or(0., |c| c.score / norm.max(f32::EPSILON));
    x[10] = known.confidence;
    x[11] = known.evidence.len() as f32;
    x[12] = if input.extension.is_some() { x[8] } else { 0. };
    x[13] = (!ex.mime_ext_mismatch) as u8 as f32;
    x[14] = input
        .filename
        .split(|c: char| !c.is_alphanumeric())
        .any(|s| s.len() > 3 && ex.text.contains(s)) as u8 as f32;
    x[15] = if known.fields.origin_host.is_some() {
        x[8]
    } else {
        0.
    };
    if known.habit_id.is_some() {
        x[16] = known.confidence;
    }
    x[18] = (ex.image.is_some()
        && matches!(category, FileCategory::Photo | FileCategory::Screenshot)) as u8
        as f32;
    let n = ex.text.chars().count();
    x[19] = (n as f32).ln_1p();
    x[20] = ex.text.chars().filter(|c| !c.is_control()).count() as f32 / n.max(1) as f32;
    x[22] = ex
        .metadata
        .get("ocr_confidence")
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|x| x.is_finite())
        .unwrap_or(0.);
    x[21] = if x[22] > 0. {
        0.5
    } else if n > 0 {
        1.
    } else {
        0.
    };
    x[23] = (ex.pdf.as_ref().is_some_and(|p| p.is_scanned_pdf) && x[22] == 0.) as u8 as f32;
    x[24] = (input.filename.chars().filter(|c| c.is_alphabetic()).count() as f32 / 16.).min(1.);
    x[25] = (input.file_size as f32).ln_1p();
    x[26] = ex.pdf.as_ref().map_or(0., |p| p.page_count as f32);
    x[27] = known.fields.document_date.is_some() as u8 as f32;
    x[28] = known.fields.vendor_or_sender.is_some() as u8 as f32;
    x[29] = prob.iter().filter(|p| **p > 0.35).count().saturating_sub(1) as f32;
    x[30] = category.is_sensitive() as u8 as f32;
    if let Some(a) = &ex.archive {
        x[26] = a.total_entries as f32;
        let total = a.extension_histogram.values().sum::<usize>().max(1) as f32;
        x[31] = -a
            .extension_histogram
            .values()
            .filter(|n| **n > 0)
            .map(|n| {
                let p = *n as f32 / total;
                p * p.ln()
            })
            .sum::<f32>();
    }
    x[33] = ex.detected_language.as_ref().is_some_and(|s| s != "en") as u8 as f32;
    x[34] = (ex.partial_extraction || ex.text_truncated) as u8 as f32;
    x[35] = if x[22] > 0. { 3. } else { 1. };
    x
}
