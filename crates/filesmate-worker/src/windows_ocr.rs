use filesmate_worker_api::{OcrConfidenceSource, OcrLine, OcrResult};
use windows::{
    ApplicationModel::Package,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Security::Cryptography::CryptographicBuffer,
};

pub fn recognize(img: &image::RgbImage, page: u32) -> Option<OcrResult> {
    let start = std::time::Instant::now();
    Package::Current().ok()?;
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().ok()?;
    let grey = image::DynamicImage::ImageRgb8(img.clone()).into_luma8();
    let buf = CryptographicBuffer::CreateFromByteArray(grey.as_raw()).ok()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buf,
        BitmapPixelFormat::Gray8,
        img.width() as i32,
        img.height() as i32,
    )
    .ok()?;
    let full_text = engine
        .RecognizeAsync(&bitmap)
        .ok()?
        .join()
        .ok()?
        .Text()
        .ok()?
        .to_string();
    let words: Vec<_> = full_text.split_whitespace().collect();
    let quality = words
        .iter()
        .filter(|s| s.len() <= 48 && s.chars().any(char::is_alphanumeric))
        .count() as f32
        / words.len().max(1) as f32;
    if words.len() < 2 || quality < 0.75 {
        return None;
    }
    let confidence = quality * 0.78;
    let lines = full_text
        .lines()
        .map(|s| OcrLine {
            text: s.into(),
            confidence,
            page_index: page,
        })
        .collect();
    Some(OcrResult {
        full_text,
        mean_confidence: confidence,
        confidence_source: OcrConfidenceSource::HeuristicEstimated,
        lines,
        engine_used: "Windows.Media.Ocr".into(),
        pages_processed: 1,
        elapsed_ms: start.elapsed().as_millis() as u32,
    })
}
