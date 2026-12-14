use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::config::{AppPaths, PRACTICE_FOLDER_NAME};
use crate::domain::{AppError, PracticeFolderResult, SafetyBlockReason};
use crate::safety::policy::FileSafety;
use crate::safety::reparse::{ChildProbe, ExistingPrefix, PinnedDir};

/// A synthetic sample file materialized into the onboarding Practice Folder.
struct PracticeSample {
    filename: &'static str,
    bytes: Vec<u8>,
}

/// Create (or populate without overwriting existing files) the onboarding Practice Folder
/// strictly **outside** FilesMate's protected app-data directory and OS/code-project subtrees.
///
/// - When `parent_dir` is `None`, defaults to `<UserDocuments>/FilesMate Practice`.
/// - When `parent_dir` is `Some(dir)`, creates `<dir>/FilesMate Practice` after validating
///   both `dir` and `<dir>/FilesMate Practice` against `AppPaths::validate_practice_dir` and
///   `FileSafety::check_watch_root`.
/// - Uses handle-relative `PinnedDir` traversal and exclusive `create_staging_file` creation so
///   existing user/practice files are **never** overwritten and symlinks/junctions fail closed.
pub fn create_practice_folder(
    paths: &AppPaths,
    safety: &FileSafety,
    parent_dir: Option<&Path>,
) -> Result<PracticeFolderResult, AppError> {
    let target_dir = resolve_and_validate_practice_target(paths, safety, parent_dir)?;
    let practice_pin = ensure_practice_dir_pinned(&target_dir, safety)?;

    let samples = build_practice_samples();
    let mut created_files = Vec::new();

    for sample in samples {
        let dest_path = target_dir.join(sample.filename);
        match practice_pin.probe_child(sample.filename, false)? {
            ChildProbe::Absent => match practice_pin.create_staging_file(sample.filename) {
                Ok(mut pinned_file) => {
                    pinned_file.write_all_and_sync(&sample.bytes)?;
                    created_files.push(dest_path.to_string_lossy().into_owned());
                }
                Err(AppError::Io(ref io_err)) if io_err.kind() == ErrorKind::AlreadyExists => {
                    // Concurrent creation: never overwrite an existing file.
                }
                Err(err) => return Err(err),
            },
            ChildProbe::RegularFile(_)
            | ChildProbe::Directory { .. }
            | ChildProbe::OtherNonRegular => {
                // Invariant: NEVER overwrite existing files or entries in the practice folder.
            }
            ChildProbe::SymlinkOrReparse { detail } => {
                return Err(AppError::PathProtected {
                    path: dest_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                });
            }
            ChildProbe::CloudPlaceholderDehydrated => {
                return Err(AppError::PathProtected {
                    path: dest_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::CloudPlaceholderDehydrated,
                });
            }
        }
    }

    let _ = practice_pin.fsync();

    Ok(PracticeFolderResult {
        folder_path: target_dir.to_string_lossy().into_owned(),
        created_files,
    })
}

fn resolve_and_validate_practice_target(
    paths: &AppPaths,
    safety: &FileSafety,
    parent_dir: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let candidate = match parent_dir {
        Some(parent) => {
            if parent.as_os_str().is_empty() {
                return Err(AppError::ValidationError(
                    "parentDir must not be empty".to_string(),
                ));
            }
            let validated_parent = paths.validate_practice_dir_in(parent, safety.environment())?;
            let parent_check = safety.check_watch_root(&validated_parent);
            if !parent_check.allowed {
                return Err(AppError::PathProtected {
                    path: validated_parent.to_string_lossy().into_owned(),
                    reason: parent_check
                        .reason
                        .unwrap_or(SafetyBlockReason::NotRegularFile),
                });
            }
            validated_parent.join(PRACTICE_FOLDER_NAME)
        }
        None => paths.default_practice_dir()?,
    };

    let validated = paths.validate_practice_dir_in(&candidate, safety.environment())?;
    let root_check = safety.check_watch_root(&validated);
    if !root_check.allowed {
        return Err(AppError::PathProtected {
            path: validated.to_string_lossy().into_owned(),
            reason: root_check
                .reason
                .unwrap_or(SafetyBlockReason::NotRegularFile),
        });
    }

    Ok(validated)
}

/// Safely materialize `target_dir` step-by-step from the deepest existing non-reparse ancestor
/// using handle-relative `PinnedDir::create_dir_exclusive` + `open_descendant_dir`.
fn ensure_practice_dir_pinned(
    target_dir: &Path,
    safety: &FileSafety,
) -> Result<PinnedDir, AppError> {
    let (prefix, _ancestors) = PinnedDir::verify_existing_ancestors_with_chain(target_dir, false)?;
    let current = match prefix {
        ExistingPrefix::Full(pin) => pin,
        ExistingPrefix::Partial {
            deepest_dir,
            remaining,
        } => {
            let mut dir = deepest_dir;
            for segment in remaining {
                if segment == "." || segment == ".." || segment.starts_with('.') {
                    return Err(AppError::PathProtected {
                        path: target_dir.to_string_lossy().into_owned(),
                        reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                    });
                }
                let _ = dir.create_dir_exclusive(&segment)?;
                dir = dir.open_descendant_dir(Path::new(&segment), false)?;
            }
            dir
        }
    };

    // Re-check final live pinned path through FileSafety before creating any files inside it.
    let final_check = safety.check_watch_root(current.path());
    if !final_check.allowed {
        return Err(AppError::PathProtected {
            path: current.path().to_string_lossy().into_owned(),
            reason: final_check
                .reason
                .unwrap_or(SafetyBlockReason::NotRegularFile),
        });
    }

    // Ensure final directory handle matches the requested target_dir.
    if current.is_hidden_or_system()? {
        return Err(AppError::PathProtected {
            path: target_dir.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::HiddenOrSystemFile,
        });
    }
    Ok(current)
}

fn build_practice_samples() -> Vec<PracticeSample> {
    vec![
        PracticeSample {
            filename: "scan_0042_acme.pdf",
            bytes: build_minimal_pdf(
                "Acme Cloud Services Invoice",
                &[
                    "Acme Cloud Services",
                    "TAX INVOICE",
                    "Invoice Number: INV-2026-0412",
                    "Invoice Date: 2026-03-15",
                    "Bill To: FilesMate Practice Workspace",
                    "Subtotal: USD 225.00",
                    "VAT: USD 24.00",
                    "Amount Due: USD 249.00",
                ],
            ),
        },
        PracticeSample {
            filename: "coffee_receipt_mar18.txt",
            bytes: concat!(
                "Nordic Roasters Cafe\n",
                "Payment Receipt\n",
                "Receipt #: REC-88412\n",
                "Date: 2026-03-18\n",
                "Paid via Visa ending 4242\n",
                "Total Paid: EUR 18.50\n",
                "Thank you for your purchase!\n"
            )
            .as_bytes()
            .to_vec(),
        },
        PracticeSample {
            filename: "statement_march_2026.pdf",
            bytes: build_minimal_pdf(
                "Horizon Bank Monthly Statement",
                &[
                    "Horizon Bank",
                    "Monthly Bank Statement",
                    "Statement Period: 2026-03-01 to 2026-03-31",
                    "Statement Date: 2026-03-31",
                    "IBAN: DE89370400440532013000",
                    "Opening Balance: USD 4,250.00",
                    "Closing Balance: USD 5,180.25",
                ],
            ),
        },
        PracticeSample {
            filename: "Screenshot 2026-03-20 101530.png",
            bytes: build_minimal_png("Snipping Tool"),
        },
        PracticeSample {
            filename: "IMG_4821.jpg",
            bytes: build_minimal_jpeg_with_exif("Canon", "EOS R6", "2026:03:12 16:45:00"),
        },
        PracticeSample {
            filename: "Q1_Expenses_2026.csv",
            bytes: concat!(
                "Date,Vendor,Category,Amount,Currency\n",
                "2026-03-01,Acme Cloud Services,Hosting,249.00,USD\n",
                "2026-03-12,Lufthansa Airlines,Travel,612.40,EUR\n",
                "2026-03-18,Nordic Roasters Cafe,Meals,18.50,EUR\n"
            )
            .as_bytes()
            .to_vec(),
        },
        PracticeSample {
            filename: "onboarding_notes.md",
            bytes: concat!(
                "# Project Atlas Study Guide\n",
                "Date: 2026-03-10\n",
                "Course: Distributed Systems\n\n",
                "Lecture notes on write-ahead logging, crash recovery, and deterministic file organization.\n"
            )
            .as_bytes()
            .to_vec(),
        },
        PracticeSample {
            filename: "flight_confirmation_LH402.txt",
            bytes: concat!(
                "Lufthansa Airlines\n",
                "Boarding Pass / E-Ticket\n",
                "Booking Reference: PNR-K9M4X2\n",
                "Flight: LH402\n",
                "Departure: 2026-04-02\n",
                "Gate: B22\n",
                "Seat: 14A\n"
            )
            .as_bytes()
            .to_vec(),
        },
    ]
}

/// Build a valid minimal PDF 1.4 document with exact xref byte offsets and embedded Helvetica text.
pub fn build_minimal_pdf(title: &str, lines: &[&str]) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets: Vec<usize> = Vec::with_capacity(6);

    // Obj 1: Catalog
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Obj 2: Pages
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    // Obj 3: Page
    offsets.push(pdf.len());
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
    );

    // Obj 4: Font
    offsets.push(pdf.len());
    pdf.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    // Obj 5: Content stream
    let mut stream = String::from("BT\n/F1 12 Tf\n72 720 Td\n16 TL\n");
    for (idx, line) in lines.iter().enumerate() {
        let escaped = escape_pdf_literal(line);
        if idx == 0 {
            stream.push_str(&format!("({escaped}) Tj\n"));
        } else {
            stream.push_str(&format!("T* ({escaped}) Tj\n"));
        }
    }
    stream.push_str("ET\n");
    let stream_bytes = stream.as_bytes();

    offsets.push(pdf.len());
    pdf.extend_from_slice(
        format!("5 0 obj\n<< /Length {} >>\nstream\n", stream_bytes.len()).as_bytes(),
    );
    pdf.extend_from_slice(stream_bytes);
    pdf.extend_from_slice(b"endstream\nendobj\n");

    // Obj 6: Info dictionary
    offsets.push(pdf.len());
    let escaped_title = escape_pdf_literal(title);
    pdf.extend_from_slice(
        format!("6 0 obj\n<< /Title ({escaped_title}) /Creator (FilesMate Practice) >>\nendobj\n")
            .as_bytes(),
    );

    // Cross-reference table
    let xref_offset = pdf.len();
    pdf.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }

    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size 7 /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

fn escape_pdf_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

/// Build a valid 16x16 RGB PNG with a `tEXt` Software metadata chunk and valid CRC32/Adler32.
pub fn build_minimal_png(software: &str) -> Vec<u8> {
    let width: u32 = 16;
    let height: u32 = 16;

    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    // IHDR: 16x16, bit depth 8, color type 2 (RGB), compression 0, filter 0, interlace 0
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    write_png_chunk(&mut png, b"IHDR", &ihdr);

    // tEXt: Software\0<software>
    let mut text_data = Vec::new();
    text_data.extend_from_slice(b"Software");
    text_data.push(0);
    text_data.extend_from_slice(software.as_bytes());
    write_png_chunk(&mut png, b"tEXt", &text_data);

    // Raw uncompressed scanlines: height * (1 filter byte + width * 3 RGB bytes) = 784 bytes
    let row_bytes = 1 + (width as usize) * 3;
    let mut raw = Vec::with_capacity(row_bytes * height as usize);
    for y in 0..height {
        raw.push(0u8); // filter type 0 (None)
        for x in 0..width {
            raw.push((x * 12) as u8);
            raw.push((y * 12) as u8);
            raw.push(180u8);
        }
    }

    // Wrap raw bytes in a valid uncompressed zlib (RFC 1950 + RFC 1951 stored block) stream.
    let raw_len = raw.len() as u16;
    let mut zlib = Vec::with_capacity(2 + 5 + raw.len() + 4);
    zlib.push(0x78); // CMF: deflate, 32K window
    zlib.push(0x01); // FLG: no dict, check bits valid (0x7801 % 31 == 0)
    zlib.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    zlib.extend_from_slice(&raw_len.to_le_bytes());
    zlib.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    write_png_chunk(&mut png, b"IDAT", &zlib);

    write_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32_ieee(&crc_input).to_be_bytes());
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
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
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in bytes {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

/// Build a valid minimal 1x1 baseline JPEG containing an authentic EXIF APP1 block with
/// `Make`, `Model`, and `DateTimeOriginal` tags (parseable by `kamadak-exif` and `image`).
pub fn build_minimal_jpeg_with_exif(make: &str, model: &str, datetime_original: &str) -> Vec<u8> {
    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0);
    let mut model_bytes = model.as_bytes().to_vec();
    model_bytes.push(0);
    let mut dt_bytes = datetime_original.as_bytes().to_vec();
    dt_bytes.push(0);

    // Big-endian TIFF layout:
    // 0..8:    TIFF header ("MM", 0x002A, offset 8)
    // 8..50:   IFD0 (2 byte count=3 + 3*12=36 bytes entries + 4 byte next=0 => 42 bytes, ends at 50)
    // 50..:    out-of-line data (> 4 bytes) for Make, Model, then Exif SubIFD, then DateTimeOriginal
    let ifd0_start: u32 = 8;
    let ifd0_size: u32 = 2 + 3 * 12 + 4; // 42
    let mut cursor: u32 = ifd0_start + ifd0_size;

    let make_val = if make_bytes.len() <= 4 {
        inline_tiff_u32(&make_bytes)
    } else {
        let off = cursor;
        cursor += (make_bytes.len() + (make_bytes.len() % 2)) as u32;
        off
    };
    let model_val = if model_bytes.len() <= 4 {
        inline_tiff_u32(&model_bytes)
    } else {
        let off = cursor;
        cursor += (model_bytes.len() + (model_bytes.len() % 2)) as u32;
        off
    };
    let exif_ifd_offset: u32 = cursor;
    let exif_ifd_size: u32 = 2 + 12 + 4; // 18
    cursor += exif_ifd_size;
    let dt_val = if dt_bytes.len() <= 4 {
        inline_tiff_u32(&dt_bytes)
    } else {
        cursor
    };

    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM"); // Big-endian
    tiff.extend_from_slice(&0x002Au16.to_be_bytes());
    tiff.extend_from_slice(&ifd0_start.to_be_bytes());

    // IFD0: 3 entries sorted ascending by tag ID
    tiff.extend_from_slice(&3u16.to_be_bytes());
    // 0x010F Make (ASCII = type 2)
    write_tiff_entry(&mut tiff, 0x010F, 2, make_bytes.len() as u32, make_val);
    // 0x0110 Model (ASCII = type 2)
    write_tiff_entry(&mut tiff, 0x0110, 2, model_bytes.len() as u32, model_val);
    // 0x8769 ExifIFDPointer (LONG = type 4, count = 1, inline value = exif_ifd_offset)
    write_tiff_entry(&mut tiff, 0x8769, 4, 1, exif_ifd_offset);
    tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0

    if make_bytes.len() > 4 {
        tiff.extend_from_slice(&make_bytes);
        if make_bytes.len() % 2 == 1 {
            tiff.push(0);
        }
    }
    if model_bytes.len() > 4 {
        tiff.extend_from_slice(&model_bytes);
        if model_bytes.len() % 2 == 1 {
            tiff.push(0);
        }
    }

    // Exif SubIFD: 1 entry (0x9003 DateTimeOriginal)
    tiff.extend_from_slice(&1u16.to_be_bytes());
    write_tiff_entry(&mut tiff, 0x9003, 2, dt_bytes.len() as u32, dt_val);
    tiff.extend_from_slice(&0u32.to_be_bytes());
    if dt_bytes.len() > 4 {
        tiff.extend_from_slice(&dt_bytes);
    }

    let mut app1_payload = Vec::with_capacity(6 + tiff.len());
    app1_payload.extend_from_slice(b"Exif\0\0");
    app1_payload.extend_from_slice(&tiff);
    let app1_len = (app1_payload.len() + 2) as u16;

    // Minimal valid 1x1 baseline grayscale JPEG body (after SOI).
    #[rustfmt::skip]
    const MINIMAL_1X1_JPEG_BODY: &[u8] = &[
        // DQT (quantization table 0, 64 bytes of 16)
        0xFF, 0xDB, 0x00, 0x43, 0x00,
        16, 11, 10, 16, 24, 40, 51, 61,
        12, 12, 14, 19, 26, 58, 60, 55,
        14, 13, 16, 24, 40, 57, 69, 56,
        14, 17, 22, 29, 51, 87, 80, 62,
        18, 22, 37, 56, 68, 109, 103, 77,
        24, 35, 55, 64, 81, 104, 113, 92,
        49, 64, 78, 87, 103, 121, 120, 101,
        72, 92, 95, 98, 112, 100, 103, 99,
        // SOF0: precision 8, height 1, width 1, 1 component (grayscale)
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00,
        // DHT: DC table 0 (1 symbol: 0x00 -> code '0')
        0xFF, 0xC4, 0x00, 0x14, 0x00,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
        // DHT: AC table 0 (1 symbol: 0x00 EOB -> code '0')
        0xFF, 0xC4, 0x00, 0x14, 0x10,
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00,
        // SOS: 1 component, DC=0, AC=0, Ss=0, Se=63, Ah/Al=0
        0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        // Entropy-coded 1x1 block (DC diff=0 -> '0', AC EOB -> '0', padded with 1s -> 0x3F)
        0x3F,
        // EOI
        0xFF, 0xD9,
    ];

    let mut jpeg = Vec::with_capacity(2 + 2 + app1_len as usize + MINIMAL_1X1_JPEG_BODY.len());
    jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
    jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1
    jpeg.extend_from_slice(&app1_len.to_be_bytes());
    jpeg.extend_from_slice(&app1_payload);
    jpeg.extend_from_slice(MINIMAL_1X1_JPEG_BODY);
    jpeg
}

fn inline_tiff_u32(bytes: &[u8]) -> u32 {
    let mut arr = [0u8; 4];
    for (dst, src) in arr.iter_mut().zip(bytes.iter()) {
        *dst = *src;
    }
    u32::from_be_bytes(arr)
}

fn write_tiff_entry(
    out: &mut Vec<u8>,
    tag: u16,
    field_type: u16,
    count: u32,
    value_or_offset: u32,
) {
    out.extend_from_slice(&tag.to_be_bytes());
    out.extend_from_slice(&field_type.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&value_or_offset.to_be_bytes());
}
