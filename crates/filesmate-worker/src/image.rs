use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fs::File;
use std::io::{BufReader, Cursor, Seek, SeekFrom};

use base64::Engine;
use exif::{In, Tag, Value};
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};

use crate::protocol::{ExtractFailure, ExtractOptions, ImageMeta, WorkerErrorCode, truncate_chars};

/// Hard maximum image dimension per axis (`16_384`, `AI_PIPELINE.md` §2.3).
pub const MAX_IMAGE_DIM: u32 = 16_384;

/// Hard maximum total decoded pixel budget (`100 MP`, `AI_PIPELINE.md` §2.3).
pub const MAX_IMAGE_PIXELS: u64 = 100_000_000;

/// Hard maximum decoder allocation budget (`128 MiB`).
pub const MAX_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

/// Hard cap on inline thumbnail payload bytes (`64 KiB`) to stay well under the 4 MiB frame cap.
const MAX_THUMBNAIL_BYTES: usize = 64 * 1024;

// Decode reduced JPEG blocks directly, without allocating the full RGB photo.
pub fn scaled_jpeg(input: impl std::io::Read) -> Result<DynamicImage, Box<dyn std::error::Error>> {
    let mut decoder = jpeg_decoder::Decoder::new(input);
    decoder.set_max_decoding_buffer_size(96 << 20);
    decoder.read_info()?;
    let info = decoder.info().ok_or("missing JPEG dimensions")?;
    if u32::from(info.width.max(info.height)) > MAX_IMAGE_DIM
        || u64::from(info.width) * u64::from(info.height) > MAX_IMAGE_PIXELS
    {
        return Err("JPEG exceeds pixel budget".into());
    }
    let (w, h) = decoder.scale(1280, 1280)?;
    let pixels = decoder.decode()?;
    let mut image = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => DynamicImage::ImageRgb8(
            image::RgbImage::from_raw(w.into(), h.into(), pixels).ok_or("invalid RGB JPEG")?,
        ),
        jpeg_decoder::PixelFormat::L8 => DynamicImage::ImageLuma8(
            image::GrayImage::from_raw(w.into(), h.into(), pixels)
                .ok_or("invalid grayscale JPEG")?,
        ),
        _ => return Err("unsupported large JPEG color format".into()),
    };
    if let Some(o) = decoder
        .exif_data()
        .and_then(image::metadata::Orientation::from_exif_chunk)
    {
        image.apply_orientation(o);
    }
    Ok(image)
}

#[derive(Debug)]
pub struct ImageExtraction {
    pub image: ImageMeta,
    pub metadata: BTreeMap<String, String>,
    pub partial_extraction: bool,
}

/// Extract image dimensions, EXIF metadata (strictly omitting GPS coordinates), 64-bit
/// `dHash`/`pHash`, and optional bounded thumbnail within strict pixel/memory budgets.
pub fn extract_image(
    file: &mut File,
    _file_size: u64,
    detected_mime: Option<&str>,
    options: &ExtractOptions,
) -> Result<ImageExtraction, ExtractFailure> {
    // 1. Parse EXIF container first (safe, header-only, never allocates full raster).
    let exif_fields = extract_exif_metadata(file);

    // 2. Inspect image format and dimensions BEFORE full pixel decode.
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("image seek failed: {err}"),
        )
    })?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);

    let mut reader = ImageReader::new(BufReader::new(&*file))
        .with_guessed_format()
        .map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("failed to sniff image header: {err}"),
            )
        })?;
    reader.limits(limits.clone());

    let format = reader.format();
    let format_name = format
        .map(image_format_label)
        .or_else(|| detected_mime.map(|m| m.trim_start_matches("image/").to_string()));

    let (width, height) = match reader.into_dimensions() {
        Ok(dims) => dims,
        Err(image::ImageError::Limits(err)) => {
            return Err(ExtractFailure::new(
                WorkerErrorCode::FileTooLarge,
                format!("image header exceeds the decoder budget: {err}"),
            ));
        }
        Err(err) => {
            // If a valid container like HEIC/AVIF isn't decoded by `image`, still preserve EXIF if present.
            if detected_mime == Some("image/heif") || detected_mime == Some("image/heic") {
                return Ok(build_metadata_only_image(format_name, exif_fields));
            }
            if matches!(err, image::ImageError::Unsupported(_)) {
                return Err(ExtractFailure::new(
                    WorkerErrorCode::UnsupportedFormat,
                    format!("unsupported image format: {err}"),
                ));
            }
            return Err(ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("corrupt or unreadable image header: {err}"),
            ));
        }
    };

    if width == 0 || height == 0 {
        return Err(ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            "image header declares zero width or height",
        ));
    }

    let total_pixels = (width as u64).saturating_mul(height as u64);
    if width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM || total_pixels > MAX_IMAGE_PIXELS {
        return Err(ExtractFailure::new(
            WorkerErrorCode::FileTooLarge,
            format!(
                "image dimensions {width}x{height} ({total_pixels} px) exceed 16384x16384 / 100 MP budget"
            ),
        ));
    }

    let mut dhash = None;
    let mut phash = None;
    let mut sharpness = None;
    let mut thumbnail_base64 = None;
    let mut thumbnail_mime = None;
    let mut partial_extraction = false;

    if options.compute_perceptual_hashes || options.generate_thumbnail {
        file.seek(SeekFrom::Start(0)).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("image rewind failed: {err}"),
            )
        })?;

        let mut decode_reader = ImageReader::new(BufReader::new(&*file))
            .with_guessed_format()
            .map_err(|err| {
                ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("failed to prepare image decoder: {err}"),
                )
            })?;
        decode_reader.limits(limits);

        let decoded = if format == Some(ImageFormat::Jpeg) && total_pixels > 24_000_000 {
            scaled_jpeg(decode_reader.into_inner())
        } else {
            decode_reader.decode().map_err(Into::into)
        };
        match decoded {
            Ok(img) => {
                if options.compute_perceptual_hashes {
                    dhash = Some(compute_dhash_64(&img));
                    phash = Some(compute_phash_64(&img));
                    sharpness = Some(sharpness_score(&img));
                }
                if options.generate_thumbnail
                    && let Some((b64, mime)) = encode_bounded_thumbnail(&img)
                {
                    thumbnail_base64 = Some(b64);
                    thumbnail_mime = Some(mime);
                }
            }
            Err(err) => {
                // Dimensions & EXIF succeeded, but pixel decode hit a limit or truncated stream.
                // If completely corrupt with no EXIF, treat as CorruptFormat.
                if exif_fields.is_empty() {
                    return Err(ExtractFailure::new(
                        WorkerErrorCode::CorruptFormat,
                        format!("image pixel decode failed: {err}"),
                    ));
                }
                partial_extraction = true;
            }
        }
    }

    let mut metadata = BTreeMap::new();
    populate_exif_flat_metadata(&exif_fields, &mut metadata);

    let image = ImageMeta {
        width,
        height,
        format: format_name,
        make: exif_fields.make,
        model: exif_fields.model,
        software: exif_fields.software,
        datetime_original: exif_fields.datetime_original,
        has_gps: exif_fields.has_gps,
        dhash,
        phash,
        sharpness,
        thumbnail_base64,
        thumbnail_mime,
    };

    Ok(ImageExtraction {
        image,
        metadata,
        partial_extraction,
    })
}

fn build_metadata_only_image(format: Option<String>, exif_fields: ExifFields) -> ImageExtraction {
    let mut metadata = BTreeMap::new();
    populate_exif_flat_metadata(&exif_fields, &mut metadata);
    ImageExtraction {
        image: ImageMeta {
            width: 0,
            height: 0,
            format,
            make: exif_fields.make,
            model: exif_fields.model,
            software: exif_fields.software,
            datetime_original: exif_fields.datetime_original,
            has_gps: exif_fields.has_gps,
            dhash: None,
            phash: None,
            sharpness: None,
            thumbnail_base64: None,
            thumbnail_mime: None,
        },
        metadata,
        partial_extraction: true,
    }
}

fn image_format_label(fmt: ImageFormat) -> String {
    match fmt {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpeg",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Ico => "ico",
        ImageFormat::Avif => "avif",
        _ => "other",
    }
    .to_string()
}

#[derive(Default)]
struct ExifFields {
    make: Option<String>,
    model: Option<String>,
    software: Option<String>,
    datetime_original: Option<String>,
    /// Presence-only flag; coordinates are NEVER extracted or stored.
    has_gps: bool,
}

impl ExifFields {
    fn is_empty(&self) -> bool {
        self.make.is_none()
            && self.model.is_none()
            && self.software.is_none()
            && self.datetime_original.is_none()
            && !self.has_gps
    }
}

fn populate_exif_flat_metadata(exif: &ExifFields, metadata: &mut BTreeMap<String, String>) {
    if let Some(ref v) = exif.make {
        metadata.insert("make".to_string(), v.clone());
    }
    if let Some(ref v) = exif.model {
        metadata.insert("model".to_string(), v.clone());
    }
    if let Some(ref v) = exif.software {
        metadata.insert("software".to_string(), v.clone());
    }
    if let Some(ref v) = exif.datetime_original {
        metadata.insert("datetime_original".to_string(), v.clone());
    }
}

fn extract_exif_metadata(file: &mut File) -> ExifFields {
    let mut fields = ExifFields::default();
    if file.seek(SeekFrom::Start(0)).is_err() {
        return fields;
    }

    let mut reader = BufReader::new(&*file);
    let Ok(exif_data) = exif::Reader::new().read_from_container(&mut reader) else {
        return fields;
    };

    fields.make = read_exif_ascii(&exif_data, Tag::Make);
    fields.model = read_exif_ascii(&exif_data, Tag::Model);
    fields.software = read_exif_ascii(&exif_data, Tag::Software);
    fields.datetime_original = read_exif_ascii(&exif_data, Tag::DateTimeOriginal)
        .or_else(|| read_exif_ascii(&exif_data, Tag::DateTimeDigitized))
        .or_else(|| read_exif_ascii(&exif_data, Tag::DateTime))
        .map(|s| normalize_exif_datetime(&s));

    // Presence-only boolean; GPS coordinates are NEVER read or serialized (`AI_PIPELINE.md` §2.3).
    fields.has_gps = exif_data.get_field(Tag::GPSLatitude, In::PRIMARY).is_some()
        || exif_data
            .get_field(Tag::GPSLongitude, In::PRIMARY)
            .is_some();

    fields
}

fn read_exif_ascii(exif_data: &exif::Exif, tag: Tag) -> Option<String> {
    let field = exif_data.get_field(tag, In::PRIMARY)?;
    let raw = match &field.value {
        Value::Ascii(chunks) => {
            let mut joined = String::new();
            for chunk in chunks {
                let s = String::from_utf8_lossy(chunk);
                let trimmed = s.trim_matches(|c: char| c.is_whitespace() || c == '\0');
                if !trimmed.is_empty() {
                    if !joined.is_empty() {
                        joined.push(' ');
                    }
                    joined.push_str(trimmed);
                }
            }
            joined
        }
        _ => field
            .display_value()
            .to_string()
            .trim_matches(|c: char| c == '"' || c.is_whitespace() || c == '\0')
            .to_string(),
    };

    let clean = raw.trim();
    if clean.is_empty() {
        None
    } else {
        Some(truncate_chars(clean, 256).0)
    }
}

/// Normalize EXIF `"YYYY:MM:DD HH:MM:SS"` into ISO-like `"YYYY-MM-DDTHH:MM:SS"`.
pub fn normalize_exif_datetime(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_ascii() {
        return trimmed.to_owned();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 19
        && bytes[4] == b':'
        && bytes[7] == b':'
        && (bytes[10] == b' ' || bytes[10] == b'T')
    {
        format!(
            "{}-{}-{}T{}",
            &trimmed[0..4],
            &trimmed[5..7],
            &trimmed[8..10],
            &trimmed[11..19]
        )
    } else if bytes.len() >= 10 && bytes[4] == b':' && bytes[7] == b':' {
        format!("{}-{}-{}", &trimmed[0..4], &trimmed[5..7], &trimmed[8..10])
    } else {
        trimmed.to_string()
    }
}

/// Compute 64-bit `dHash` (9x8 grayscale horizontal gradient comparison, `AI_PIPELINE.md` §2.3).
fn sharpness_score(img: &DynamicImage) -> u32 {
    let gray = img.thumbnail(256, 256).to_luma8();
    let (w, h) = gray.dimensions();
    if w < 3 || h < 3 {
        return 0;
    }
    let pixel = |x, y| i32::from(gray.get_pixel(x, y)[0]);
    let mut total = 0u64;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let laplace = 4 * pixel(x, y)
                - pixel(x - 1, y)
                - pixel(x + 1, y)
                - pixel(x, y - 1)
                - pixel(x, y + 1);
            total += (laplace * laplace) as u64;
        }
    }
    (total / u64::from((w - 2) * (h - 2))) as u32
}

pub fn compute_dhash_64(img: &DynamicImage) -> u64 {
    let small = img.resize_exact(9, 8, FilterType::Triangle).into_luma8();
    let mut hash: u64 = 0;
    let mut bit: u32 = 0;
    for y in 0..8 {
        for x in 0..8 {
            let left = small.get_pixel(x, y)[0];
            let right = small.get_pixel(x + 1, y)[0];
            if left > right {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

/// Compute 64-bit `pHash` (32x32 grayscale 2D DCT-II top-left 8x8 block, `AI_PIPELINE.md` §2.3).
pub fn compute_phash_64(img: &DynamicImage) -> u64 {
    let small = img.resize_exact(32, 32, FilterType::Triangle).into_luma8();

    // 1. Precompute 1D DCT-II cosine table for N = 32, keeping first 8 frequency rows.
    let mut cos_table = [[0.0f64; 32]; 8];
    for (u, row) in cos_table.iter_mut().enumerate() {
        for (x, cell) in row.iter_mut().enumerate() {
            *cell = (((2 * x + 1) as f64) * (u as f64) * PI / 64.0).cos();
        }
    }

    // 2. Separable row-wise 1D DCT (32 rows -> 32x8 intermediate).
    let mut row_dct = [[0.0f64; 8]; 32];
    for (y, row_out) in row_dct.iter_mut().enumerate() {
        for (u, cell_out) in row_out.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            for (x, &cos_ux) in cos_table[u].iter().enumerate() {
                let px = small.get_pixel(x as u32, y as u32)[0] as f64;
                sum += px * cos_ux;
            }
            let alpha = if u == 0 {
                (1.0f64 / 32.0).sqrt()
            } else {
                (2.0f64 / 32.0).sqrt()
            };
            *cell_out = alpha * sum;
        }
    }

    // 3. Column-wise 1D DCT on the first 8 columns -> 8x8 low-frequency block.
    let mut dct_8x8 = [0.0f64; 64];
    for (v, cos_row) in cos_table.iter().enumerate() {
        let alpha_v = if v == 0 {
            (1.0f64 / 32.0).sqrt()
        } else {
            (2.0f64 / 32.0).sqrt()
        };
        for u in 0..8 {
            let mut sum = 0.0f64;
            for (y, &cos_vy) in cos_row.iter().enumerate() {
                sum += row_dct[y][u] * cos_vy;
            }
            dct_8x8[v * 8 + u] = alpha_v * sum;
        }
    }

    // 4. Median over the 63 AC coefficients (excluding DC at index 0).
    let mut ac: Vec<f64> = dct_8x8[1..].to_vec();
    ac.sort_by(|a, b| a.total_cmp(b));
    let median = ac[ac.len() / 2];

    let mut hash: u64 = 0;
    for (idx, &val) in dct_8x8.iter().enumerate() {
        if val > median {
            hash |= 1u64 << idx;
        }
    }
    hash
}

fn encode_bounded_thumbnail(img: &DynamicImage) -> Option<(String, String)> {
    let thumb = img.thumbnail(160, 160);
    let mut cursor = Cursor::new(Vec::new());
    thumb.write_to(&mut cursor, ImageFormat::Png).ok()?;
    let bytes = cursor.into_inner();
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return None;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some((encoded, "image/png".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    #[test]
    fn dhash_and_phash_match_for_similar_and_diverge_for_distinct_images() {
        let make_scene = |brightness_offset: i32| {
            DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 64, |x, y| {
                let base = if x < 32 && y < 32 {
                    40 + (x * 4) as i32
                } else if x >= 32 && y < 32 {
                    200 - (y * 3) as i32
                } else if x < 32 {
                    160 - ((x + y) as i32)
                } else {
                    60 + (y * 2) as i32
                };
                let c = (base + brightness_offset).clamp(0, 255) as u8;
                Rgb([c, c, c])
            }))
        };

        let img1 = make_scene(0);
        let img2 = make_scene(8);
        let distinct = DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 64, |x, y| {
            let v = if ((x / 8) + (y / 8)) % 2 == 0 {
                240
            } else {
                15
            };
            Rgb([v, v, v])
        }));

        let d1 = compute_dhash_64(&img1);
        let d2 = compute_dhash_64(&img2);
        let d_diff = compute_dhash_64(&distinct);

        let p1 = compute_phash_64(&img1);
        let p2 = compute_phash_64(&img2);
        let p_diff = compute_phash_64(&distinct);

        assert!(
            (d1 ^ d2).count_ones() <= 4,
            "dHash should stay close on slight brightness shift (dist={})",
            (d1 ^ d2).count_ones()
        );
        assert!(
            (p1 ^ p2).count_ones() <= 4,
            "pHash should stay close on slight brightness shift (dist={})",
            (p1 ^ p2).count_ones()
        );
        assert!(
            (d1 ^ d_diff).count_ones() >= 12 || (p1 ^ p_diff).count_ones() >= 12,
            "distinct images should have high perceptual hash distance"
        );
    }

    #[test]
    fn normalize_exif_datetime_formats_iso() {
        assert_eq!(normalize_exif_datetime("2025:07:1é"), "2025:07:1é");
        assert_eq!(
            normalize_exif_datetime("2025:07:19 18:45:10"),
            "2025-07-19T18:45:10"
        );
    }
}
