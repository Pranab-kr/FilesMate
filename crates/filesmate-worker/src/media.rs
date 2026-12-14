use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::protocol::{ExtractFailure, MediaMeta, WorkerErrorCode, truncate_chars};

/// Maximum media header probe window (`2 MiB`, `AI_PIPELINE.md` §2.3).
pub const MAX_MEDIA_HEADER_BYTES: usize = 2 * 1024 * 1024;

/// Decode the first three minutes in the isolated parser. No user paths or
/// arbitrary container data are handed to the speech runtime.
pub fn decode(
    path: &std::path::Path,
    hash: &str,
    dir: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use symphonia::core::{
        audio::SampleBuffer, codecs::CODEC_TYPE_NULL, io::MediaSourceStream, probe::Hint,
    };
    let mut file = filesmate_worker_api::input::open(path)?;
    if blake3::Hasher::new()
        .update_reader(&file)?
        .finalize()
        .to_hex()
        .as_str()
        != hash
    {
        return Err("Media changed during indexing".into());
    }
    file.rewind()?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut reader = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            stream,
            &Default::default(),
            &Default::default(),
        )?
        .format;
    let track = reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL && t.codec_params.sample_rate.is_some())
        .ok_or("No supported audio track")?;
    let id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &Default::default())?;
    let mut wav = hound::WavWriter::new(
        std::io::BufWriter::new(File::create_new(dir.join("audio.wav"))?),
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )?;
    let mut phase = 0u64;
    let mut count = 0;
    let mut sum = 0.;
    let mut samples = 0;
    'packets: while let Ok(packet) = reader.next_packet() {
        if packet.track_id() != id {
            continue;
        }
        let decoded = decoder.decode(&packet)?;
        let spec = *decoded.spec();
        let channels = spec.channels.count();
        if channels == 0 || !(8000..=384000).contains(&spec.rate) {
            return Err("Invalid audio format".into());
        }
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks_exact(channels) {
            sum += frame.iter().sum::<f32>() / channels as f32;
            samples += 1;
            phase += 16000;
            if phase >= spec.rate as u64 {
                let sample = (sum / samples as f32 * 32767.) as i16;
                sum = 0.;
                samples = 0;
                while phase >= spec.rate as u64 {
                    wav.write_sample(sample)?;
                    phase -= spec.rate as u64;
                    count += 1;
                    if count == 180 * 16000 {
                        break 'packets;
                    }
                }
            }
        }
    }
    if count == 0 {
        return Err("No audio decoded".into());
    }
    wav.finalize()?;
    Ok(())
}

#[test]
fn decode_downmixes_and_resamples_stereo_input() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("stereo.wav");
    let mut input = hound::WavWriter::create(
        &src,
        hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..4800 {
        input.write_sample(2000i16).unwrap();
        input.write_sample(4000i16).unwrap();
    }
    input.finalize().unwrap();
    let hash = blake3::hash(&std::fs::read(&src).unwrap());
    decode(&src, hash.to_hex().as_str(), tmp.path()).unwrap();
    let mut output = hound::WavReader::open(tmp.path().join("audio.wav")).unwrap();
    assert_eq!(output.duration(), 1600);
    assert_eq!(output.spec().channels, 1);
    assert!((2998..=3000).contains(&output.samples::<i16>().next().unwrap().unwrap()));
}

#[derive(Debug)]
pub struct MediaExtraction {
    pub media: MediaMeta,
    pub metadata: BTreeMap<String, String>,
}

/// Pure-Rust bounded (`<= 2 MiB`) header probe for common audio/video containers
/// (WAV, MP3 ID3v2, FLAC, MP4/M4A/MOV, OGG, MKV/WEBM).
pub fn extract_media_headers(
    file: &mut File,
    file_size: u64,
    detected_mime: Option<&str>,
    extension: Option<&str>,
) -> Result<MediaExtraction, ExtractFailure> {
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("media seek failed: {err}"),
        )
    })?;

    let read_len = (file_size as usize).min(MAX_MEDIA_HEADER_BYTES);
    let mut buf = vec![0u8; read_len];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..]).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("media header read failed: {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);

    let mut media = MediaMeta::default();

    if buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WAVE" {
        parse_wav_header(&buf, &mut media);
    } else if buf.len() >= 4 && &buf[0..4] == b"fLaC" {
        parse_flac_header(&buf, &mut media);
    } else if buf.len() >= 10 && &buf[0..3] == b"ID3" {
        parse_mp3_id3v2(&buf, &mut media);
    } else if buf.len() >= 12 && &buf[4..8] == b"ftyp" {
        parse_mp4_header(&buf, &mut media);
    } else if buf.len() >= 4 && &buf[0..4] == b"OggS" {
        media.container = Some("ogg".to_string());
    } else if buf.len() >= 4 && buf[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        let is_webm = buf
            .windows(4)
            .take(512)
            .any(|w| w.eq_ignore_ascii_case(b"webm"));
        media.container = Some(if is_webm { "webm" } else { "mkv" }.to_string());
    } else {
        media.container = extension
            .map(|e| e.to_string())
            .or_else(|| detected_mime.map(|m| m.to_string()));
    }

    let mut metadata = BTreeMap::new();
    if let Some(ref title) = media.title {
        metadata.insert("title".to_string(), title.clone());
    }
    if let Some(ref artist) = media.artist {
        metadata.insert("artist".to_string(), artist.clone());
    }
    if let Some(ref album) = media.album {
        metadata.insert("album".to_string(), album.clone());
    }

    Ok(MediaExtraction { media, metadata })
}

fn parse_wav_header(buf: &[u8], media: &mut MediaMeta) {
    media.container = Some("wav".to_string());
    let mut offset = 12usize;
    let mut byte_rate: Option<u32> = None;
    let mut data_bytes: Option<u32> = None;

    while offset + 8 <= buf.len() {
        let chunk_id = &buf[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]);
        let body_start = offset + 8;
        if chunk_id == b"fmt " && body_start + 16 <= buf.len() {
            let audio_format = u16::from_le_bytes([buf[body_start], buf[body_start + 1]]);
            let codec = match audio_format {
                1 => "pcm",
                3 => "ieee_float",
                _ => "wav_compressed",
            };
            media.codecs.push(codec.to_string());
            byte_rate = Some(u32::from_le_bytes([
                buf[body_start + 8],
                buf[body_start + 9],
                buf[body_start + 10],
                buf[body_start + 11],
            ]));
        } else if chunk_id == b"data" {
            data_bytes = Some(chunk_size);
        }
        let step = (chunk_size as usize).saturating_add(chunk_size as usize % 2);
        offset = match body_start.checked_add(step) {
            Some(next) if next > offset => next,
            _ => break,
        };
    }

    if let (Some(rate), Some(bytes)) = (byte_rate, data_bytes)
        && rate > 0
    {
        media.duration_ms = Some((bytes as u64).saturating_mul(1000) / (rate as u64));
    }
}

fn parse_flac_header(buf: &[u8], media: &mut MediaMeta) {
    media.container = Some("flac".to_string());
    media.codecs.push("flac".to_string());
    let mut offset = 4usize;

    while offset + 4 <= buf.len() {
        let header = buf[offset];
        let is_last = (header & 0x80) != 0;
        let block_type = header & 0x7F;
        let block_len = ((buf[offset + 1] as usize) << 16)
            | ((buf[offset + 2] as usize) << 8)
            | (buf[offset + 3] as usize);
        let body_start = offset + 4;
        let body_end = body_start.saturating_add(block_len).min(buf.len());

        if block_type == 0 && body_end >= body_start + 18 {
            // STREAMINFO: sample rate (20 bits) + total samples (36 bits).
            let b = &buf[body_start..body_start + 18];
            let sample_rate =
                ((b[10] as u64) << 12) | ((b[11] as u64) << 4) | ((b[12] as u64) >> 4);
            let total_samples = (((b[13] & 0x0F) as u64) << 32)
                | ((b[14] as u64) << 24)
                | ((b[15] as u64) << 16)
                | ((b[16] as u64) << 8)
                | (b[17] as u64);
            if sample_rate > 0 && total_samples > 0 {
                media.duration_ms = Some(total_samples.saturating_mul(1000) / sample_rate);
            }
        } else if block_type == 4 {
            parse_vorbis_comment(&buf[body_start..body_end], media);
        }

        if is_last || body_end <= offset {
            break;
        }
        offset = body_end;
    }
}

fn parse_vorbis_comment(body: &[u8], media: &mut MediaMeta) {
    if body.len() < 8 {
        return;
    }
    let vendor_len = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
    let mut pos = 4usize.saturating_add(vendor_len);
    if pos + 4 > body.len() {
        return;
    }
    let count =
        u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
    pos += 4;

    for _ in 0..count.min(256) {
        if pos + 4 > body.len() {
            break;
        }
        let len =
            u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + len > body.len() {
            break;
        }
        let comment = String::from_utf8_lossy(&body[pos..pos + len]);
        if let Some((k, v)) = comment.split_once('=') {
            let val = truncate_chars(v.trim(), 256).0;
            if !val.is_empty() {
                if k.eq_ignore_ascii_case("title") {
                    media.title = Some(val);
                } else if k.eq_ignore_ascii_case("artist") {
                    media.artist = Some(val);
                } else if k.eq_ignore_ascii_case("album") {
                    media.album = Some(val);
                }
            }
        }
        pos += len;
    }
}

fn parse_mp3_id3v2(buf: &[u8], media: &mut MediaMeta) {
    media.container = Some("mp3".to_string());
    media.codecs.push("mp3".to_string());
    if buf.len() < 10 {
        return;
    }
    let version = buf[3];
    if version != 3 && version != 4 {
        return;
    }
    let tag_size = decode_synchsafe_u32(&buf[6..10]) as usize;
    let tag_end = (10usize.saturating_add(tag_size)).min(buf.len());
    let mut pos = 10usize;

    while pos + 10 <= tag_end {
        let frame_id = &buf[pos..pos + 4];
        if frame_id == [0, 0, 0, 0] {
            break;
        }
        let frame_size = if version == 4 {
            decode_synchsafe_u32(&buf[pos + 4..pos + 8]) as usize
        } else {
            u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize
        };
        let body_start = pos + 10;
        let body_end = body_start.saturating_add(frame_size).min(tag_end);
        if frame_size == 0 || body_end <= body_start {
            break;
        }
        let body = &buf[body_start..body_end];
        if let Some(text) = decode_id3_text_frame(body) {
            match frame_id {
                b"TIT2" => media.title = Some(text),
                b"TPE1" => media.artist = Some(text),
                b"TALB" => media.album = Some(text),
                _ => {}
            }
        }
        pos = body_end;
    }
}

fn decode_synchsafe_u32(b: &[u8]) -> u32 {
    (((b[0] & 0x7F) as u32) << 21)
        | (((b[1] & 0x7F) as u32) << 14)
        | (((b[2] & 0x7F) as u32) << 7)
        | ((b[3] & 0x7F) as u32)
}

fn decode_id3_text_frame(body: &[u8]) -> Option<String> {
    if body.len() < 2 {
        return None;
    }
    let encoding = body[0];
    let payload = &body[1..];
    let decoded = match encoding {
        0 => encoding_rs::WINDOWS_1252.decode(payload).0.into_owned(),
        1 => {
            if payload.starts_with(&[0xFF, 0xFE]) {
                encoding_rs::UTF_16LE
                    .decode_without_bom_handling(&payload[2..])
                    .0
                    .into_owned()
            } else if payload.starts_with(&[0xFE, 0xFF]) {
                encoding_rs::UTF_16BE
                    .decode_without_bom_handling(&payload[2..])
                    .0
                    .into_owned()
            } else {
                String::from_utf8_lossy(payload).into_owned()
            }
        }
        2 => encoding_rs::UTF_16BE
            .decode_without_bom_handling(payload)
            .0
            .into_owned(),
        3 => String::from_utf8_lossy(payload).into_owned(),
        _ => return None,
    };
    let clean = decoded.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if clean.is_empty() {
        None
    } else {
        Some(truncate_chars(clean, 256).0)
    }
}

fn parse_mp4_header(buf: &[u8], media: &mut MediaMeta) {
    let brand = String::from_utf8_lossy(&buf[8..12])
        .trim()
        .to_ascii_lowercase();
    media.container = Some(
        if brand == "qt" {
            "mov"
        } else if brand.starts_with("m4a") {
            "m4a"
        } else {
            "mp4"
        }
        .to_string(),
    );

    // Scan top-level boxes for `moov` -> `mvhd` to read duration when present in header window.
    let mut offset = 0usize;
    while offset + 8 <= buf.len() {
        let size = u32::from_be_bytes([
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ]) as usize;
        let box_type = &buf[offset + 4..offset + 8];
        if size < 8 {
            break;
        }
        let end = offset.saturating_add(size).min(buf.len());
        if box_type == b"moov" {
            scan_mp4_moov(&buf[offset + 8..end], media);
            break;
        }
        if end <= offset {
            break;
        }
        offset = end;
    }
}

fn scan_mp4_moov(moov: &[u8], media: &mut MediaMeta) {
    let mut offset = 0usize;
    while offset + 8 <= moov.len() {
        let size = u32::from_be_bytes([
            moov[offset],
            moov[offset + 1],
            moov[offset + 2],
            moov[offset + 3],
        ]) as usize;
        let box_type = &moov[offset + 4..offset + 8];
        if size < 8 {
            break;
        }
        let end = offset.saturating_add(size).min(moov.len());
        if box_type == b"mvhd" && offset + 8 + 20 <= end {
            let body = &moov[offset + 8..end];
            let version = body[0];
            if version == 0 && body.len() >= 20 {
                let timescale = u32::from_be_bytes([body[12], body[13], body[14], body[15]]) as u64;
                let duration = u32::from_be_bytes([body[16], body[17], body[18], body[19]]) as u64;
                if timescale > 0 && duration > 0 {
                    media.duration_ms = Some(duration.saturating_mul(1000) / timescale);
                }
            } else if version == 1 && body.len() >= 32 {
                let timescale = u32::from_be_bytes([body[20], body[21], body[22], body[23]]) as u64;
                let duration = u64::from_be_bytes([
                    body[24], body[25], body[26], body[27], body[28], body[29], body[30], body[31],
                ]);
                if timescale > 0 && duration > 0 {
                    media.duration_ms = Some(duration.saturating_mul(1000) / timescale);
                }
            }
            break;
        }
        if end <= offset {
            break;
        }
        offset = end;
    }
}
