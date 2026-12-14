use std::fs;

use filesmate_core::extract::protocol::{ContentHash, ExtractOptions, OriginSource};
use filesmate_core::extract::{WorkerHealthStatus, WorkerPool, WorkerPoolConfig};

mod common;
#[path = "common/worker.rs"]
mod worker;
use worker::real_worker_binary;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in bytes {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

/// Build a valid ZIP archive using stored entries (zero extra dependencies).
fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, data) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let checksum = crc32(data);
        let size = data.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory header
        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&checksum.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attr
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    out.extend_from_slice(&central_dir);

    // End of central directory
    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    out
}

/// Build a valid PDF 1.4 binary with real Info dictionary, Helvetica font, pages, and xref.
fn build_real_pdf(pages: &[String], title: &str, creator: &str, creation_date: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = vec![0];

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    let mut kids = String::new();
    for i in 0..pages.len() {
        kids.push_str(&format!("{} 0 R ", 5 + i * 2));
    }
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {kids}] /Count {} >>\nendobj\n",
            pages.len()
        )
        .as_bytes(),
    );

    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "4 0 obj\n<< /Title ({title}) /Creator ({creator}) /CreationDate ({creation_date}) >>\nendobj\n"
        )
        .as_bytes(),
    );

    for (i, text) in pages.iter().enumerate() {
        let page_obj = 5 + i * 2;
        let content_obj = page_obj + 1;
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );

        let stream = if text.is_empty() {
            "q 100 0 0 100 50 50 cm Q\n".to_string()
        } else {
            format!("BT\n/F1 12 Tf\n72 720 Td\n({text}) Tj\nET\n")
        };
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{content_obj} 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
                stream.len()
            )
            .as_bytes(),
        );
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

/// Build a valid RGB PNG (width x height) using uncompressed zlib stored blocks.
fn build_real_png(width: u32, height: u32) -> Vec<u8> {
    build_png_frame(width, height, 0)
}

fn build_png_frame(width: u32, height: u32, brightness: u8) -> Vec<u8> {
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let crc_start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let c = crc32(&out[crc_start..]);
        out.extend_from_slice(&c.to_be_bytes());
    }

    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // RGB
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_chunk(&mut png, b"IHDR", &ihdr);

    let mut raw_scanlines = Vec::new();
    for y in 0..height {
        raw_scanlines.push(0u8); // filter None
        for x in 0..width {
            raw_scanlines.push((((x * 7 + y) % 255) as u8).saturating_add(brightness));
            raw_scanlines.push(((y * 5) % 255) as u8);
            raw_scanlines.push(((x * 3 + 64) % 255) as u8);
        }
    }

    // Wrap raw scanlines in valid zlib stored block(s).
    let mut zlib = Vec::new();
    zlib.push(0x78); // CMF
    zlib.push(0x01); // FLG (check bits valid: 0x7801 % 31 == 0)
    let mut offset = 0usize;
    while offset < raw_scanlines.len() {
        let chunk_len = (raw_scanlines.len() - offset).min(65535);
        let is_last = offset + chunk_len >= raw_scanlines.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw_scanlines[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw_scanlines).to_be_bytes());
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

/// Build a valid baseline 8x8 JPEG containing a real APP1 EXIF TIFF block with
/// Make, Model, Software, DateTimeOriginal, AND a real GPSInfo IFD (GPSLatitude + GPSLongitude).
fn build_real_jpeg_with_exif_and_gps() -> Vec<u8> {
    // Build a clean Big-Endian ("MM") TIFF Exif payload.
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset = 8

    // IFD0 has 5 entries:
    // 0x010F Make (ASCII)
    // 0x0110 Model (ASCII)
    // 0x0131 Software (ASCII)
    // 0x8769 ExifIFDPointer (LONG)
    // 0x8825 GPSInfoIFDPointer (LONG)
    // Size of IFD0 = 2 + 5*12 + 4 = 66 bytes -> ends at 8 + 66 = 74.
    let make_bytes = b"Canon\0";
    let model_bytes = b"EOS R5\0";
    let software_bytes = b"Adobe Lightroom\0";
    let dt_bytes = b"2025:08:12 16:22:09\0";

    let ifd0_len = 2 + 5 * 12 + 4;
    let make_off = 8 + ifd0_len;
    let model_off = make_off + make_bytes.len();
    let software_off = model_off + model_bytes.len();
    // Align Exif IFD on even offset
    let exif_ifd_off = (software_off + software_bytes.len() + 1) & !1;
    // Exif IFD: 1 entry (0x9003 DateTimeOriginal) -> 2 + 12 + 4 = 18 bytes
    let dt_off = exif_ifd_off + 18;
    let gps_ifd_off = (dt_off + dt_bytes.len() + 1) & !1;
    // GPS IFD: 4 entries:
    // 0x0001 GPSLatitudeRef ("N\0") inline
    // 0x0002 GPSLatitude (3 RATIONAL = 24 bytes)
    // 0x0003 GPSLongitudeRef ("W\0") inline
    // 0x0004 GPSLongitude (3 RATIONAL = 24 bytes)
    let gps_ifd_len = 2 + 4 * 12 + 4;
    let gps_lat_off = gps_ifd_off + gps_ifd_len;
    let gps_lon_off = gps_lat_off + 24;

    // Write IFD0
    tiff.extend_from_slice(&5u16.to_be_bytes());
    let write_ifd_entry = |buf: &mut Vec<u8>, tag: u16, typ: u16, count: u32, val_or_off: u32| {
        buf.extend_from_slice(&tag.to_be_bytes());
        buf.extend_from_slice(&typ.to_be_bytes());
        buf.extend_from_slice(&count.to_be_bytes());
        buf.extend_from_slice(&val_or_off.to_be_bytes());
    };
    write_ifd_entry(
        &mut tiff,
        0x010F,
        2,
        make_bytes.len() as u32,
        make_off as u32,
    );
    write_ifd_entry(
        &mut tiff,
        0x0110,
        2,
        model_bytes.len() as u32,
        model_off as u32,
    );
    write_ifd_entry(
        &mut tiff,
        0x0131,
        2,
        software_bytes.len() as u32,
        software_off as u32,
    );
    write_ifd_entry(&mut tiff, 0x8769, 4, 1, exif_ifd_off as u32);
    write_ifd_entry(&mut tiff, 0x8825, 4, 1, gps_ifd_off as u32);
    tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0

    assert_eq!(tiff.len(), make_off);
    tiff.extend_from_slice(make_bytes);
    assert_eq!(tiff.len(), model_off);
    tiff.extend_from_slice(model_bytes);
    assert_eq!(tiff.len(), software_off);
    tiff.extend_from_slice(software_bytes);
    while tiff.len() < exif_ifd_off {
        tiff.push(0);
    }

    // Write Exif SubIFD
    tiff.extend_from_slice(&1u16.to_be_bytes());
    write_ifd_entry(&mut tiff, 0x9003, 2, dt_bytes.len() as u32, dt_off as u32);
    tiff.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(tiff.len(), dt_off);
    tiff.extend_from_slice(dt_bytes);
    while tiff.len() < gps_ifd_off {
        tiff.push(0);
    }

    // Write GPS SubIFD (San Francisco 37°46'30"N, 122°25'10"W)
    tiff.extend_from_slice(&4u16.to_be_bytes());
    write_ifd_entry(&mut tiff, 0x0001, 2, 2, u32::from_be_bytes([b'N', 0, 0, 0]));
    write_ifd_entry(&mut tiff, 0x0002, 5, 3, gps_lat_off as u32);
    write_ifd_entry(&mut tiff, 0x0003, 2, 2, u32::from_be_bytes([b'W', 0, 0, 0]));
    write_ifd_entry(&mut tiff, 0x0004, 5, 3, gps_lon_off as u32);
    tiff.extend_from_slice(&0u32.to_be_bytes());

    assert_eq!(tiff.len(), gps_lat_off);
    for (num, den) in [(37u32, 1u32), (46, 1), (30, 1)] {
        tiff.extend_from_slice(&num.to_be_bytes());
        tiff.extend_from_slice(&den.to_be_bytes());
    }
    assert_eq!(tiff.len(), gps_lon_off);
    for (num, den) in [(122u32, 1u32), (25, 1), (10, 1)] {
        tiff.extend_from_slice(&num.to_be_bytes());
        tiff.extend_from_slice(&den.to_be_bytes());
    }

    // Minimal valid grayscale 8x8 baseline JPEG with our APP1 Exif segment inserted right after SOI.
    let mut jpeg = Vec::new();
    jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI

    // APP1 Exif
    let mut app1_body = Vec::new();
    app1_body.extend_from_slice(b"Exif\0\0");
    app1_body.extend_from_slice(&tiff);
    let app1_len = (app1_body.len() + 2) as u16;
    jpeg.extend_from_slice(&[0xFF, 0xE1]);
    jpeg.extend_from_slice(&app1_len.to_be_bytes());
    jpeg.extend_from_slice(&app1_body);

    // DQT (table 0, all 16s)
    jpeg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    jpeg.extend_from_slice(&[16u8; 64]);

    // SOF0 (8-bit, 8x8, 1 component grayscale)
    jpeg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
    ]);

    // DHT DC table 0: 1 code of length 1 (symbol 0 = diff 0)
    jpeg.extend_from_slice(&[
        0xFF, 0xC4, 0x00, 0x14, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
    ]);
    // DHT AC table 0: 1 code of length 1 (symbol 0x00 = EOB)
    jpeg.extend_from_slice(&[
        0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00,
    ]);

    // SOS (1 component, DC/AC table 0) + encoded block (bit 0 = DC 0, bit 0 = AC EOB -> 0x3F padded)
    jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
    jpeg.push(0x3F); // 00 + 111111 padding
    jpeg.extend_from_slice(&[0xFF, 0xD9]); // EOI
    jpeg
}

/// Build a valid POSIX ustar TAR archive in memory.
fn build_real_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, data) in entries {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len().min(100)]
            .copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"14000000000\0");
        header[148..156].copy_from_slice(b"        "); // checksum placeholder
        header[156] = b'0'; // regular file
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let checksum: u32 = header.iter().map(|&b| b as u32).sum();
        let cksum_str = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_str.as_bytes());

        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024)); // two 512-byte EOF blocks
    out
}

fn build_real_wav(duration_secs: u32) -> Vec<u8> {
    let sample_rate: u32 = 8000;
    let byte_rate: u32 = sample_rate * 2; // 16-bit mono
    let data_len: u32 = byte_rate * duration_secs;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend(std::iter::repeat_n(0u8, data_len as usize));
    wav
}

fn build_real_mp3_id3v2(title: &str, artist: &str) -> Vec<u8> {
    let mut frames = Vec::new();
    for (id, val) in [(b"TIT2", title), (b"TPE1", artist)] {
        let body_len = 1 + val.len();
        frames.extend_from_slice(id);
        frames.extend_from_slice(&(body_len as u32).to_be_bytes());
        frames.extend_from_slice(&[0, 0]);
        frames.push(3); // UTF-8
        frames.extend_from_slice(val.as_bytes());
    }
    let sz = frames.len() as u32;
    let synchsafe = [
        ((sz >> 21) & 0x7F) as u8,
        ((sz >> 14) & 0x7F) as u8,
        ((sz >> 7) & 0x7F) as u8,
        (sz & 0x7F) as u8,
    ];
    let mut mp3 = Vec::new();
    mp3.extend_from_slice(b"ID3");
    mp3.push(3); // ID3v2.3
    mp3.push(0);
    mp3.push(0);
    mp3.extend_from_slice(&synchsafe);
    mp3.extend_from_slice(&frames);
    // Minimal MPEG frame sync bytes
    mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00]);
    mp3
}

#[tokio::test]
async fn lazy_spawn_health_and_restart_lifecycle() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_lifecycle_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");
    let pool = WorkerPool::new(real_worker_binary(), quarantine_path).expect("WorkerPool::new");

    // Lazy spawn: no child process started until first extract or restart.
    let initial = pool.health().await;
    assert_eq!(initial.status, WorkerHealthStatus::Healthy);
    assert_eq!(initial.pid, None);
    assert_eq!(initial.restarts, 0);
    assert_eq!(initial.quarantined_count, 0);

    // Serialize WorkerHealth per ARCHITECTURE.md §3.2 contract.
    let json = serde_json::to_value(&initial).expect("serialize WorkerHealth");
    assert_eq!(json["status"], "Healthy");
    assert!(json.get("pid").is_none());
    assert_eq!(json["restarts"], 0);
    assert_eq!(json["quarantinedCount"], 0);

    let txt = tmp.path().join("hello.txt");
    fs::write(&txt, "FilesMate phase 2 worker hello").expect("write txt");
    let res = pool.extract(&txt).await.expect("extract txt");
    assert_eq!(res.text, "FilesMate phase 2 worker hello");

    let after_extract = pool.health().await;
    assert_eq!(after_extract.status, WorkerHealthStatus::Healthy);
    let pid_before = after_extract
        .pid
        .expect("worker pid populated after lazy spawn");
    assert_eq!(after_extract.restarts, 0);

    // Explicit restart replaces worker process with a verified fresh PID.
    pool.restart().await.expect("restart worker pool");
    let after_restart = pool.health().await;
    assert_eq!(after_restart.status, WorkerHealthStatus::Healthy);
    let pid_after = after_restart
        .pid
        .expect("worker pid populated after restart");
    assert_ne!(
        pid_before, pid_after,
        "restart must spawn a fresh worker PID"
    );
    assert_eq!(after_restart.restarts, 1);

    // Extraction still succeeds cleanly after restart.
    let res2 = pool.extract(&txt).await.expect("extract after restart");
    assert_eq!(res2.text, "FilesMate phase 2 worker hello");

    pool.shutdown().await.expect("shutdown pool");
}

#[tokio::test]
async fn split_is_bound_to_preview_and_undo_removes_only_the_generated_pages() {
    use filesmate_core::{FilesMateCore, insights::pdf_split};
    let sb = common::TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone()).unwrap();
    let worker = WorkerPool::new(real_worker_binary(), sb.root.join("quarantine.json")).unwrap();
    let root = sb.workspace.clone();
    let path = root.join("bundle.pdf");
    let bytes = build_real_pdf(
        &[
            "Invoice Acme 123".into(),
            "continued account".into(),
            "Receipt West 321".into(),
        ],
        "Bundle",
        "Tests",
        "D:20260401112233Z",
    );
    fs::write(&path, &bytes).unwrap();
    let preview = pdf_split::preview(&core, &worker, &path).await.unwrap();
    assert_eq!(preview.segments.len(), 2);
    assert_eq!(preview.segments[0].end_page, 2);
    let mut invalid = preview.clone();
    invalid.segments[1].start_page = 2;
    assert!(
        pdf_split::execute(&core, &worker, &path, &root, invalid)
            .await
            .is_err()
    );
    fs::write(&path, [bytes.as_slice(), b"\n"].concat()).unwrap();
    assert!(
        pdf_split::execute(&core, &worker, &path, &root, preview.clone())
            .await
            .is_err()
    );
    fs::write(&path, &bytes).unwrap();
    let result = pdf_split::execute(&core, &worker, &path, &root, preview.clone())
        .await
        .unwrap();
    assert_eq!(result.created_paths.len(), 2);
    let first = worker.extract(&result.created_paths[0]).await.unwrap();
    assert_eq!(first.pdf.unwrap().page_count, 2);
    assert!(first.text.contains("continued") && !first.text.contains("West"));
    let last = worker.extract(&result.created_paths[1]).await.unwrap();
    assert_eq!(last.pdf.unwrap().page_count, 1);
    assert!(last.text.contains("West"));
    assert!(
        pdf_split::execute(&core, &worker, &path, &root, preview)
            .await
            .is_err()
    );
    core.journal()
        .undo_batch(result.batch_id, Default::default())
        .unwrap();
    assert!(result.created_paths.iter().all(|p| !p.exists()));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[tokio::test]
async fn extracts_real_pdf_multipage_fast_pass_and_scanned_detection() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_pdf_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    // 1. Standard invoice PDF
    let invoice_pdf = tmp.path().join("stripe_invoice.pdf");
    fs::write(
        &invoice_pdf,
        build_real_pdf(
            &["Tax Invoice INV-99421 Stripe Billing Total Due $249.00 USD".to_string()],
            "Stripe Tax Invoice",
            "Stripe PDF Generator",
            "D:20260401112233Z",
        ),
    )
    .expect("write pdf");

    let res = pool.extract(&invoice_pdf).await.expect("extract pdf");
    assert!(res.text.contains("INV-99421"));
    assert!(res.text.contains("249.00"));
    assert_eq!(
        res.metadata.get("title").map(String::as_str),
        Some("Stripe Tax Invoice")
    );
    assert_eq!(
        res.metadata.get("software").map(String::as_str),
        Some("Stripe PDF Generator")
    );
    assert_eq!(
        res.metadata.get("datetime_original").map(String::as_str),
        Some("2026-04-01T11:22:33")
    );
    assert!(!res.mime_ext_mismatch);
    assert!(matches!(res.content_hash, ContentHash::FullBlake3 { ref hex } if hex.len() == 64));
    let pdf_meta = res.pdf.expect("pdf meta");
    assert_eq!(pdf_meta.page_count, 1);
    assert_eq!(pdf_meta.pages_inspected, 1);
    assert!(!pdf_meta.is_scanned_pdf);

    // 2. 20-page PDF exercises fast pass cap (first 12 + last 2 = 14 pages).
    let long_pages: Vec<String> = (1..=20)
        .map(|p| format!("Document section marker PAGE_{p:02}_CONTENT with narrative text"))
        .collect();
    let long_pdf = tmp.path().join("annual_report.pdf");
    fs::write(
        &long_pdf,
        build_real_pdf(&long_pages, "Annual Report", "ReportBuilder", "D:20260115"),
    )
    .expect("write 20-page pdf");

    let long_res = pool.extract(&long_pdf).await.expect("extract 20-page pdf");
    let long_meta = long_res.pdf.expect("long pdf meta");
    assert_eq!(long_meta.page_count, 20);
    assert_eq!(long_meta.pages_inspected, 14);
    assert!(long_res.partial_extraction);
    assert!(long_res.text.contains("PAGE_01_CONTENT"));
    assert!(long_res.text.contains("PAGE_12_CONTENT"));
    assert!(long_res.text.contains("PAGE_20_CONTENT"));
    assert!(
        !long_res.text.contains("PAGE_15_CONTENT"),
        "middle page 15 should be skipped by 14-page fast pass"
    );

    // 3. Scanned-style PDF (pages with no text operators -> is_scanned_pdf == true)
    let scanned_pdf = tmp.path().join("scanned_receipt.pdf");
    fs::write(
        &scanned_pdf,
        build_real_pdf(
            &[String::new(), String::new()],
            "Scan001",
            "Epson Scan",
            "D:20260501",
        ),
    )
    .expect("write scanned pdf");
    let scanned_res = pool
        .extract(&scanned_pdf)
        .await
        .expect("extract scanned pdf");
    assert!(scanned_res.pdf.expect("scanned meta").is_scanned_pdf);
}

#[tokio::test]
async fn extracts_real_docx_xlsx_and_pptx_with_metadata() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_office_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    // 1. DOCX
    let docx_path = tmp.path().join("contract.docx");
    let docx_bytes = build_stored_zip(&[
        (
            "[Content_Types].xml",
            br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>"#,
        ),
        (
            "docProps/core.xml",
            br#"<?xml version="1.0"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/">
  <dc:title>Consulting &amp; Advisory Contract</dc:title>
  <dc:creator>Jordan Rivera</dc:creator>
  <dcterms:created>2026-03-10T08:00:00Z</dcterms:created>
</cp:coreProperties>"#,
        ),
        (
            "docProps/app.xml",
            br#"<?xml version="1.0"?><Properties><Application>LibreOffice Writer</Application></Properties>"#,
        ),
        (
            "word/document.xml",
            br#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Non-Disclosure &amp; Consulting Agreement</w:t></w:r></w:p>
    <w:p><w:r><w:t>Governing Law: State of Delaware</w:t></w:r></w:p>
  </w:body>
</w:document>"#,
        ),
    ]);
    fs::write(&docx_path, docx_bytes).expect("write docx");

    let docx = pool.extract(&docx_path).await.expect("extract docx");
    assert!(!docx.mime_ext_mismatch);
    assert!(docx.text.contains("Non-Disclosure & Consulting Agreement"));
    assert!(docx.text.contains("Governing Law: State of Delaware"));
    assert_eq!(
        docx.metadata.get("title").map(String::as_str),
        Some("Consulting & Advisory Contract")
    );
    assert_eq!(
        docx.metadata.get("software").map(String::as_str),
        Some("LibreOffice Writer")
    );
    assert_eq!(
        docx.metadata.get("datetime_original").map(String::as_str),
        Some("2026-03-10T08:00:00Z")
    );
    assert_eq!(docx.office.expect("docx meta").format, "docx");

    // 2. XLSX
    let xlsx_path = tmp.path().join("q1_budget.xlsx");
    let xlsx_bytes = build_stored_zip(&[
        (
            "xl/workbook.xml",
            br#"<?xml version="1.0"?><workbook><sheets><sheet name="Expenses" sheetId="1"/><sheet name="Summary" sheetId="2"/></sheets></workbook>"#,
        ),
        (
            "xl/sharedStrings.xml",
            br#"<?xml version="1.0"?><sst><si><t>Vendor</t></si><si><t>CloudFlare Inc</t></si></sst>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>Amount</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>89.50</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    fs::write(&xlsx_path, xlsx_bytes).expect("write xlsx");

    let xlsx = pool.extract(&xlsx_path).await.expect("extract xlsx");
    assert!(!xlsx.mime_ext_mismatch);
    assert!(xlsx.text.contains("CloudFlare Inc"));
    assert!(xlsx.text.contains("89.50"));
    let xlsx_meta = xlsx.office.expect("xlsx meta");
    assert_eq!(xlsx_meta.format, "xlsx");
    assert_eq!(xlsx_meta.sheet_names, vec!["Expenses", "Summary"]);

    // 3. PPTX
    let pptx_path = tmp.path().join("roadmap.pptx");
    let pptx_bytes = build_stored_zip(&[
        ("ppt/presentation.xml", br#"<?xml version="1.0"?><p:presentation/>"#),
        (
            "ppt/slides/slide1.xml",
            br#"<?xml version="1.0"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:p><a:r><a:t>Q2 Product Roadmap</a:t></a:r></a:p></p:sld>"#,
        ),
        (
            "ppt/slides/slide2.xml",
            br#"<?xml version="1.0"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:p><a:r><a:t>Local First Privacy Milestone</a:t></a:r></a:p></p:sld>"#,
        ),
    ]);
    fs::write(&pptx_path, pptx_bytes).expect("write pptx");

    let pptx = pool.extract(&pptx_path).await.expect("extract pptx");
    assert!(!pptx.mime_ext_mismatch);
    assert!(pptx.text.contains("Q2 Product Roadmap"));
    assert!(pptx.text.contains("Local First Privacy Milestone"));
    let pptx_meta = pptx.office.expect("pptx meta");
    assert_eq!(pptx_meta.format, "pptx");
    assert_eq!(pptx_meta.slide_count, Some(2));
}

#[tokio::test]
async fn extracts_real_jpeg_exif_strips_gps_coordinates_and_computes_hashes() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_exif_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    let jpg_path = tmp.path().join("vacation_photo.jpg");
    fs::write(&jpg_path, build_real_jpeg_with_exif_and_gps()).expect("write jpeg");

    let res = pool.extract(&jpg_path).await.expect("extract jpeg");
    assert!(!res.mime_ext_mismatch);
    assert_eq!(res.metadata.get("make").map(String::as_str), Some("Canon"));
    assert_eq!(
        res.metadata.get("model").map(String::as_str),
        Some("EOS R5")
    );
    assert_eq!(
        res.metadata.get("software").map(String::as_str),
        Some("Adobe Lightroom")
    );
    assert_eq!(
        res.metadata.get("datetime_original").map(String::as_str),
        Some("2025-08-12T16:22:09")
    );

    let img_meta = res.image.as_ref().expect("image meta");
    assert_eq!(img_meta.width, 8);
    assert_eq!(img_meta.height, 8);
    assert!(img_meta.has_gps, "GPS presence boolean flag should be true");
    assert!(img_meta.dhash.is_some());
    assert!(img_meta.phash.is_some());

    // Privacy invariant: exact GPS coordinates (37/46/30, 122/25/10) must NEVER leak into output.
    let serialized = serde_json::to_string(&res).expect("serialize result");
    assert!(
        !serialized.contains("122") && !serialized.contains("37.775"),
        "GPS coordinates must never be persisted: {serialized}"
    );
    assert!(
        res.metadata
            .keys()
            .all(|k| !k.to_ascii_lowercase().contains("gps")),
        "no GPS coordinate keys may enter metadata map"
    );
}

#[tokio::test]
async fn cleanup_finds_burst_across_small_color_changes_and_keeps_one_frame() {
    use filesmate_core::{FilesMateCore, insights::cleanup};
    let s = common::TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let pool = WorkerPool::new(real_worker_binary(), s.root.join("quarantine.json")).unwrap();
    for b in [0, 4] {
        fs::write(
            s.downloads.join(format!("frame-{b}.png")),
            build_png_frame(64, 64, b),
        )
        .unwrap();
    }
    let scan = cleanup::scan(
        &core,
        &pool,
        std::slice::from_ref(&s.downloads),
        90,
        1024 * 1024,
    )
    .await
    .unwrap();
    assert_eq!(scan.groups.len(), 1);
    let group = &scan.groups[0];
    assert_eq!(group.kind, "photos");
    assert_eq!(group.items.len(), 2);
    let result = scan
        .organize(&core, std::slice::from_ref(&group.items[0].path))
        .unwrap();
    assert_eq!(result.succeeded.len(), 1);
    assert!(group.items[1].path.exists());
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn extracts_real_png_with_thumbnail_and_text_markdown_csv_utf16() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_png_txt_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    let png_path = tmp.path().join("capture.png");
    fs::write(&png_path, build_real_png(48, 32)).expect("write png");

    let opts = ExtractOptions {
        generate_thumbnail: true,
        ..Default::default()
    };
    let png_res = pool
        .extract_with_options(&png_path, opts)
        .await
        .expect("extract png");
    let img_meta = png_res.image.expect("png meta");
    assert_eq!(img_meta.width, 48);
    assert_eq!(img_meta.height, 32);
    assert!(img_meta.dhash.is_some());
    assert!(img_meta.phash.is_some());
    assert!(img_meta.sharpness.is_some_and(|v| v > 0));
    assert!(img_meta.thumbnail_base64.is_some());
    assert_eq!(img_meta.thumbnail_mime.as_deref(), Some("image/png"));

    // Markdown + CSV + UTF-16LE + char truncation
    let md_path = tmp.path().join("notes.md");
    fs::write(
        &md_path,
        "# Architecture Notes\n\nBody paragraph about FilesMate.",
    )
    .expect("write md");
    let md_res = pool.extract(&md_path).await.expect("extract md");
    assert_eq!(
        md_res.metadata.get("title").map(String::as_str),
        Some("Architecture Notes")
    );
    assert!(md_res.text.contains("Body paragraph"));

    let big_txt = tmp.path().join("long.csv");
    fs::write(&big_txt, "a,b,c\n".repeat(4_000)).expect("write big csv");
    let trunc_opts = ExtractOptions {
        max_text_chars: 500,
        ..Default::default()
    };
    let big_res = pool
        .extract_with_options(&big_txt, trunc_opts)
        .await
        .expect("extract big csv");
    assert_eq!(big_res.text.chars().count(), 500);
    assert!(big_res.text_truncated);
}

#[tokio::test]
async fn extracts_real_zip_and_tar_manifests_without_disk_extraction_and_caps_entries() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_archive_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    // 1. ZIP with 1,050 entries -> capped at 1,000, zero extraction to disk!
    let names: Vec<String> = (0..1_050)
        .map(|i| {
            if i == 0 {
                "repo/Cargo.toml".to_string()
            } else {
                format!("repo/src/file_{i:04}.rs")
            }
        })
        .collect();
    let entry_refs: Vec<(&str, &[u8])> =
        names.iter().map(|s| (s.as_str(), b"x" as &[u8])).collect();
    let zip_path = tmp.path().join("bundle.zip");
    fs::write(&zip_path, build_stored_zip(&entry_refs)).expect("write zip");

    let zip_res = pool.extract(&zip_path).await.expect("extract zip");
    let arch = zip_res.archive.expect("zip archive meta");
    assert_eq!(arch.format, "zip");
    assert_eq!(arch.total_entries, 1_050);
    assert_eq!(arch.inspected_entries, 1_000);
    assert!(arch.truncated);
    assert!(arch.has_code_project_markers);
    assert_eq!(arch.top_level_dirs, 1);
    assert!(arch.extension_histogram.get("rs").copied().unwrap_or(0) >= 999);
    assert!(
        !tmp.path().join("repo").exists(),
        "archive inspection must NEVER extract entries to disk"
    );

    // 2. TAR archive with installer marker
    let tar_path = tmp.path().join("release.tar");
    fs::write(
        &tar_path,
        build_real_tar(&[("pkg/setup.exe", b"MZ"), ("pkg/README.txt", b"hello")]),
    )
    .expect("write tar");

    let tar_res = pool.extract(&tar_path).await.expect("extract tar");
    let tar_meta = tar_res.archive.expect("tar archive meta");
    assert_eq!(tar_meta.format, "tar");
    assert_eq!(tar_meta.total_entries, 2);
    assert!(tar_meta.has_installer_markers);
    assert!(!tmp.path().join("pkg").exists());
}

#[tokio::test]
async fn extracts_media_headers_detects_mime_mismatch_and_unsupported_fallback() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_misc_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    // 1. WAV + MP3 ID3v2 headers
    let wav_path = tmp.path().join("memo.wav");
    fs::write(&wav_path, build_real_wav(2)).expect("write wav");
    let wav_res = pool.extract(&wav_path).await.expect("extract wav");
    let wav_meta = wav_res.media.expect("wav media meta");
    assert_eq!(wav_meta.container.as_deref(), Some("wav"));
    assert_eq!(wav_meta.duration_ms, Some(2000));

    let mp3_path = tmp.path().join("podcast.mp3");
    fs::write(&mp3_path, build_real_mp3_id3v2("Episode 42", "Tech Daily")).expect("write mp3");
    let mp3_res = pool.extract(&mp3_path).await.expect("extract mp3");
    assert_eq!(
        mp3_res.metadata.get("title").map(String::as_str),
        Some("Episode 42")
    );
    assert_eq!(
        mp3_res.metadata.get("artist").map(String::as_str),
        Some("Tech Daily")
    );

    // 2. MIME-extension mismatch: real PNG disguised as `.pdf`
    let disguised_png = tmp.path().join("actually_png.pdf");
    fs::write(&disguised_png, build_real_png(16, 16)).expect("write disguised png");
    let mismatch_res = pool
        .extract(&disguised_png)
        .await
        .expect("extract disguised png");
    assert!(mismatch_res.mime_ext_mismatch);
    assert_eq!(mismatch_res.detected_mime.as_deref(), Some("image/png"));
    assert!(mismatch_res.image.is_some());

    // 3. MIME-extension mismatch: real PDF disguised as `.dat`
    let disguised_pdf = tmp.path().join("hidden.dat");
    fs::write(
        &disguised_pdf,
        build_real_pdf(
            &["Disguised PDF text".to_string()],
            "Hidden Doc",
            "Test",
            "D:20260101",
        ),
    )
    .expect("write disguised pdf");
    let pdf_mismatch = pool
        .extract(&disguised_pdf)
        .await
        .expect("extract disguised pdf");
    assert!(pdf_mismatch.mime_ext_mismatch);
    assert_eq!(
        pdf_mismatch.detected_mime.as_deref(),
        Some("application/pdf")
    );
    assert!(pdf_mismatch.text.contains("Disguised PDF text"));

    // 4. Unsupported extension gets clean metadata-only fallback (no error!)
    let custom_path = tmp.path().join("sensor_dump.qzx");
    let payload = [0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x42, 0x99, 0x10];
    fs::write(&custom_path, payload).expect("write unsupported");
    let fallback = pool
        .extract(&custom_path)
        .await
        .expect("unsupported extension must succeed with metadata-only fallback");
    assert!(fallback.text.is_empty());
    assert_eq!(fallback.file_size, payload.len() as u64);
    assert_eq!(fallback.extension.as_deref(), Some("qzx"));
    assert!(!fallback.mime_ext_mismatch);
    assert!(
        matches!(fallback.content_hash, ContentHash::FullBlake3 { ref hex } if hex.len() == 64)
    );
}

#[tokio::test]
async fn extracts_download_origin_and_sanitizes_secret_url_params() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_origin_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    let sample = tmp.path().join("downloaded_invoice.txt");
    fs::write(&sample, "Invoice #5501 from Stripe").expect("write sample");

    #[cfg(windows)]
    {
        use std::fs::File;
        use std::io::Write;
        let ads_path = format!("{}:Zone.Identifier", sample.to_string_lossy());
        let mut ads = File::create(&ads_path).expect("write Zone.Identifier ADS on NTFS");
        ads.write_all(
            b"[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://mail.google.com/mail/u/0?sid=secret\r\nHostUrl=https://user:pass@billing.stripe.com/v1/invoices/inv_5501/secret_segment?sig=TOPSECRET#frag\r\n",
        )
        .expect("write ADS payload");
        drop(ads);

        let res = pool
            .extract(&sample)
            .await
            .expect("extract with ADS origin");
        assert_eq!(
            res.metadata.get("origin_host").map(String::as_str),
            Some("billing.stripe.com")
        );
        let origin = res.origin.expect("DownloadOrigin populated");
        assert_eq!(origin.host, "billing.stripe.com");
        assert_eq!(
            origin.sanitized_url,
            "https://billing.stripe.com/v1/invoices/inv_5501"
        );
        assert_eq!(origin.referrer_host.as_deref(), Some("mail.google.com"));
        assert_eq!(origin.zone_id, Some(3));
        assert_eq!(origin.source, OriginSource::WindowsZoneIdentifier);
        assert!(!origin.sanitized_url.contains("TOPSECRET"));
        assert!(!origin.sanitized_url.contains("pass"));
        assert!(!origin.sanitized_url.contains("frag"));
    }

    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        let c_path = CString::new(sample.to_string_lossy().as_bytes()).expect("c path");
        let c_name = CString::new("user.xdg.origin.url").expect("c name");
        let val =
            b"https://user:pass@billing.stripe.com/v1/invoices/inv_5501/extra?sig=TOPSECRET#frag";
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                val.as_ptr().cast(),
                val.len(),
                0,
            )
        };
        if rc == 0 {
            let res = pool
                .extract(&sample)
                .await
                .expect("extract with xattr origin");
            assert_eq!(
                res.metadata.get("origin_host").map(String::as_str),
                Some("billing.stripe.com")
            );
            let origin = res.origin.expect("DownloadOrigin populated");
            assert_eq!(origin.host, "billing.stripe.com");
            assert_eq!(
                origin.sanitized_url,
                "https://billing.stripe.com/v1/invoices/inv_5501"
            );
            assert_eq!(origin.source, OriginSource::LinuxXattr);
            assert!(!origin.sanitized_url.contains("TOPSECRET"));
        }
    }
}

#[tokio::test]
async fn concurrent_worker_pool_extractions_succeed() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_pool_concurrent_")
        .tempdir()
        .expect("tempdir");

    let mut cfg = WorkerPoolConfig::new(real_worker_binary(), tmp.path().join("quarantine.json"));
    cfg.pool_size = 2;
    let pool = WorkerPool::with_config(cfg).expect("pool");

    let mut paths = Vec::new();
    for i in 0..8 {
        let p = tmp.path().join(format!("doc_{i}.txt"));
        fs::write(&p, format!("Concurrent document payload #{i}")).expect("write doc");
        paths.push(p);
    }

    let mut handles = Vec::new();
    for (i, p) in paths.into_iter().enumerate() {
        let pool_clone = pool.clone();
        handles.push(tokio::spawn(async move {
            let res = pool_clone.extract(&p).await.expect("concurrent extract");
            assert_eq!(res.text, format!("Concurrent document payload #{i}"));
        }));
    }

    for h in handles {
        h.await.expect("join task");
    }

    let health = pool.health().await;
    assert_eq!(health.status, WorkerHealthStatus::Healthy);
    assert_eq!(health.restarts, 0);
}
