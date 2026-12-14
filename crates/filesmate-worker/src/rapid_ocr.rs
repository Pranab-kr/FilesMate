//! Bounded PP-OCR detector, orientation classifier and CTC recognizer.
//! All image decoders and model execution stay inside the supervised process.
use filesmate_worker_api::{
    OcrConfidenceSource, OcrLine, OcrResult,
    artifacts::{CATALOG, OCR},
    input,
};
use image::{
    RgbImage,
    imageops::{self, FilterType},
};
use ort::{session::Session, value::Tensor};
use std::{io::Read, path::Path, time::Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_BYTES: u64 = 50 * 1024 * 1024;

fn decode(bytes: &[u8]) -> Result<RgbImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    if reader.format() == Some(image::ImageFormat::Jpeg) {
        let (w, h) =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg)
                .into_dimensions()?;
        if u64::from(w) * u64::from(h) > 24_000_000 {
            return Ok(crate::image::scaled_jpeg(bytes)?.into_rgb8());
        }
    }
    let mut img = reader.decode()?;
    if let Ok(meta) = exif::Reader::new().read_from_container(&mut std::io::Cursor::new(bytes))
        && let Some(o) = meta
            .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
            .and_then(|f| f.value.get_uint(0))
            .and_then(|n| u8::try_from(n).ok())
            .and_then(image::metadata::Orientation::from_exif)
    {
        img.apply_orientation(o);
    }
    if img.color().has_alpha() {
        // Dropping alpha can turn a transparent black icon into a solid black square.
        let mut rgba = img.into_rgba8();
        let light = rgba.pixels().filter(|p| p[3] > 0).fold(0i64, |sum, p| {
            sum + (i64::from(p[0]) + i64::from(p[1]) + i64::from(p[2]) - 384) * i64::from(p[3])
        }) > 0;
        let bg = if light { 32u16 } else { 255 };
        for p in rgba.pixels_mut() {
            let a = u16::from(p[3]);
            for c in &mut p.0[..3] {
                *c = ((u16::from(*c) * a + bg * (255 - a) + 127) / 255) as u8;
            }
        }
        img = image::DynamicImage::ImageRgba8(rgba);
    }
    Ok(img.into_rgb8())
}

#[test]
fn transparent_icons_retain_foreground_contrast() {
    for color in [0, 255] {
        let mut icon = image::RgbaImage::new(3, 3);
        icon.put_pixel(1, 1, image::Rgba([color, color, color, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        icon.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let rgb = decode(png.get_ref()).unwrap();
        assert!(rgb.get_pixel(0, 0)[0].abs_diff(rgb.get_pixel(1, 1)[0]) > 200);
    }
}

fn raster(bytes: &[u8], page: u32) -> Result<RgbImage> {
    if !bytes.starts_with(b"%PDF-") {
        return decode(bytes);
    }
    // Use the largest embedded scan at native resolution, without executing PDF actions.
    let doc = lopdf::Document::load_mem(bytes)?;
    let id = *doc.get_pages().get(&(page + 1)).ok_or("missing page")?;
    let img = doc
        .get_page_images(id)?
        .into_iter()
        .max_by_key(|im| im.width.saturating_mul(im.height))
        .ok_or("no scanned page image")?;
    let (w, h) = (u32::try_from(img.width)?, u32::try_from(img.height)?);
    if w == 0 || h == 0 || w.saturating_mul(h) > 25_000_000 {
        return Err("scan exceeds pixel limit".into());
    }
    let filters = img.filters.unwrap_or_default();
    if filters == ["DCTDecode"] {
        return decode(img.content);
    }
    let mut pixels = Vec::new();
    if filters == ["FlateDecode"] {
        flate2::read::ZlibDecoder::new(img.content)
            .take(u64::from(w * h) * 3 + 1)
            .read_to_end(&mut pixels)?;
    } else if filters.is_empty() {
        pixels.extend_from_slice(img.content)
    } else {
        return Err("unsupported scan encoding".into());
    }
    if img.bits_per_component != Some(8) {
        return Err("unsupported scan bit depth".into());
    }
    match img.color_space.as_deref() {
        Some("DeviceRGB") if pixels.len() == (w * h * 3) as usize => {
            Ok(RgbImage::from_raw(w, h, pixels).ok_or("invalid RGB scan")?)
        }
        Some("DeviceGray") if pixels.len() == (w * h) as usize => {
            Ok(image::DynamicImage::ImageLuma8(
                image::GrayImage::from_raw(w, h, pixels).ok_or("invalid grayscale scan")?,
            )
            .into_rgb8())
        }
        _ => Err("unsupported scanned PDF image".into()),
    }
}

fn model(dir: &Path, name: &str) -> Result<Session> {
    let artifact = CATALOG
        .iter()
        .find(|p| p.pack_id == OCR)
        .ok_or("missing OCR catalog")?
        .artifact(name)?;
    let data = artifact.read_verified(&dir.join(name))?;
    Ok(Session::builder()?
        .with_intra_threads(2)?
        .with_inter_threads(1)?
        .commit_from_memory(&data)?)
}
fn tensor(img: &RgbImage, w: u32, h: u32, det: bool) -> Result<Tensor<f32>> {
    let scaled = if det {
        w
    } else {
        ((img.width() as f32 * h as f32 / img.height() as f32).ceil() as u32).clamp(1, w)
    };
    let rgb = imageops::resize(img, scaled, h, FilterType::Triangle);
    let mut data = vec![0.; (w * h * 3) as usize];
    for (x, y, p) in rgb.enumerate_pixels() {
        for c in 0..3 {
            let v = p[2 - c] as f32 / 255.;
            data[c * (w * h) as usize + (y * w + x) as usize] = if det {
                (v - [0.485, 0.456, 0.406][c]) / [0.229, 0.224, 0.225][c]
            } else {
                v * 2. - 1.
            };
        }
    }
    Ok(Tensor::from_array(([1, 3, h as usize, w as usize], data))?)
}

// Project the detector probability map onto rows. Expand each detected band
// to include ascenders, descenders and the edges of the first/last glyph.
fn detect(img: &RgbImage, det: &mut Session) -> Result<Vec<RgbImage>> {
    let (iw, ih) = img.dimensions();
    let scale = (768. / iw.max(ih) as f32).min(1.);
    let side = |v| ((v as f32 * scale / 32.).round() as u32).max(1) * 32;
    let (w, h) = (side(iw), side(ih));
    let out = det.run(ort::inputs![tensor(img, w, h, true)?])?;
    let (_, map) = out[0].try_extract_tensor::<f32>()?;
    if map.len() != (w * h) as usize {
        return Err("unexpected detector output".into());
    }
    let mut lines = Vec::new();
    let mut top = None;
    let (mut left, mut right) = (w, 0);
    for y in 0..=h {
        let mut active = false;
        if y < h {
            for x in 0..w {
                if map[(y * w + x) as usize] > 0.3 {
                    left = left.min(x);
                    right = right.max(x);
                    active = true;
                }
            }
        }
        if active {
            top.get_or_insert(y);
            continue;
        }
        if let Some(t) = top.take() {
            let margin = (y - t) / 2 + 2;
            if y - t >= 2 && right - left >= 3 {
                let x0 = left.saturating_sub(margin) * iw / w;
                let x1 = ((right + margin + 1).min(w) * iw / w).max(x0 + 1);
                let y0 = t.saturating_sub(margin) * ih / h;
                let y1 = ((y + margin).min(h) * ih / h).max(y0 + 1);
                lines.push(imageops::crop_imm(img, x0, y0, x1 - x0, y1 - y0).to_image());
                if lines.len() >= 100 {
                    break;
                }
            }
            left = w;
            right = 0;
        }
    }
    Ok(lines)
}
fn verified_raster(path: &Path, page: u32, expected: &str) -> Result<RgbImage> {
    let mut bytes = Vec::new();
    input::open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES || blake3::hash(&bytes).to_hex().as_str() != expected {
        return Err("scan changed or exceeds size limit".into());
    }
    raster(&bytes, page)
}

pub fn vision_page(path: &Path, page: u32, expected: &str) -> Result<String> {
    use base64::Engine;
    let mut image = image::DynamicImage::ImageRgb8(verified_raster(path, page, expected)?);
    // Upscaling icons adds vision tiles without adding any detail.
    if image.width().max(image.height()) > 1280 {
        image = image.thumbnail(1280, 1280);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85).encode_image(&image)?;
    if jpeg.len() > 2 * 1024 * 1024 {
        return Err("Vision page too large".into());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(jpeg))
}

pub fn recognize(path: &Path, page: u32, dir: &Path, expected: &str) -> Result<OcrResult> {
    let start = Instant::now();
    let img = verified_raster(path, page, expected)?;
    #[cfg(windows)]
    if std::env::var_os("FILESMATE_WINDOWS_OCR").is_some_and(|s| s == "1")
        && let Some(result) = crate::windows_ocr::recognize(&img, page)
    {
        return Ok(result);
    }
    let bands = detect(&img, &mut model(dir, "det.onnx")?)?;
    drop(img);
    let mut cls = model(dir, "cls.onnx")?;
    let mut rec = model(dir, "rec.onnx")?;
    let dictionary = rec
        .metadata()?
        .custom("character")
        .ok_or("no OCR alphabet")?;
    let alphabet: Vec<_> = std::iter::once("")
        .chain(dictionary.lines())
        .chain([" "])
        .collect();
    let mut lines = Vec::new();
    for mut line in bands {
        let rotation = cls.run(ort::inputs![tensor(&line, 192, 48, false)?])?;
        if rotation[0]
            .try_extract_tensor::<f32>()?
            .1
            .get(1)
            .is_some_and(|p| *p > 0.9)
        {
            imageops::rotate180_in_place(&mut line);
        }
        let width = (line.width() * 48 / line.height()).clamp(320, 1280);
        let output = rec.run(ort::inputs![tensor(&line, width, 48, false)?])?;
        let (shape, data) = output[0].try_extract_tensor::<f32>()?;
        if shape.last().copied() != Some(alphabet.len() as i64) {
            return Err("incorrect OCR alphabet length".into());
        }
        let mut text = String::new();
        let (mut prev, mut sum, mut count) = (0, 0., 0);
        for row in data.chunks_exact(alphabet.len()) {
            let (id, prob) = row
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .unwrap();
            if id != 0 && id != prev {
                text.push_str(alphabet[id]);
                sum += prob;
                count += 1;
            }
            prev = id;
        }
        if count > 0 && sum / count as f32 >= 0.5 {
            lines.push(OcrLine {
                text,
                confidence: sum / count as f32,
                page_index: page,
            });
        }
    }
    Ok(OcrResult {
        full_text: lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        mean_confidence: lines.iter().map(|l| l.confidence).sum::<f32>()
            / lines.len().max(1) as f32,
        confidence_source: OcrConfidenceSource::NativePerLine,
        lines,
        engine_used: "RapidOCR".into(),
        pages_processed: 1,
        elapsed_ms: start.elapsed().as_millis() as u32,
    })
}
