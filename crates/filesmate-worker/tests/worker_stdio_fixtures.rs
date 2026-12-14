use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use flate2::Compression;
use flate2::write::GzEncoder;
use image::{ImageBuffer, ImageFormat, Rgb};
use serde_json::{Value, json};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

fn worker_bin() -> &'static str {
    env!("CARGO_BIN_EXE_filesmate-worker")
}

fn write_frame<W: Write>(writer: &mut W, payload: &Value) {
    let bytes = serde_json::to_vec(payload).expect("serialize request");
    let len = u32::try_from(bytes.len()).expect("u32 len");
    writer.write_all(&len.to_be_bytes()).expect("write len");
    writer.write_all(&bytes).expect("write body");
    writer.flush().expect("flush");
}

fn read_frame<R: Read>(reader: &mut R) -> Value {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).expect("read len");
    let len = u32::from_be_bytes(len_buf) as usize;
    assert!(len > 0 && len <= MAX_FRAME_BYTES, "invalid frame len {len}");
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).expect("read body");
    serde_json::from_slice(&body).expect("parse response json")
}

fn write_real_pdf(path: &Path, pages: &[&str], title: &str, creator: &str, creation_date: &str) {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets: Vec<usize> = vec![0]; // obj 0

    // 1: Catalog
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages (children are 5, 7, 9, ...)
    let mut kids = String::new();
    for i in 0..pages.len() {
        let page_obj = 5 + i * 2;
        kids.push_str(&format!("{page_obj} 0 R "));
    }
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {kids}] /Count {} >>\nendobj\n",
            pages.len()
        )
        .as_bytes(),
    );

    // 3: Helvetica font
    offsets.push(out.len());
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    // 4: Info dict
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

        let stream = format!("BT\n/F1 12 Tf\n72 720 Td\n({text}) Tj\nET\n");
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

    fs::write(path, out).expect("write pdf");
}

fn write_real_docx(path: &Path) {
    let file = File::create(path).expect("create docx");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"></Types>"#).unwrap();

    zip.start_file("docProps/core.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/">
  <dc:title>Acme &amp; Co Service Agreement</dc:title>
  <dc:creator>Legal Team</dc:creator>
  <dcterms:created>2026-02-14T09:30:00Z</dcterms:created>
</cp:coreProperties>"#,
    )
    .unwrap();

    zip.start_file("docProps/app.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
  <Application>Microsoft Office Word</Application>
</Properties>"#,
    )
    .unwrap();

    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Master Services Agreement &amp; NDA</w:t></w:r></w:p>
    <w:p><w:r><w:t>Total Retainer: $4,500 USD</w:t></w:r></w:p>
  </w:body>
</w:document>"#,
    )
    .unwrap();

    zip.finish().unwrap();
}

fn write_real_tar_gz(path: &Path) {
    let file = File::create(path).expect("create tar.gz");
    let gz = GzEncoder::new(file, Compression::default());
    let mut tar = tar::Builder::new(gz);

    let payload = b"[package]\nname = \"demo\"\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "my-app/Cargo.toml", &payload[..])
        .unwrap();

    let src = b"fn main() {}\n";
    let mut header2 = tar::Header::new_gnu();
    header2.set_size(src.len() as u64);
    header2.set_mode(0o644);
    header2.set_cksum();
    tar.append_data(&mut header2, "my-app/src/main.rs", &src[..])
        .unwrap();

    let gz = tar.into_inner().unwrap();
    gz.finish().unwrap();
}

#[test]
fn cli_version_and_health_flags_work() {
    let ver = Command::new(worker_bin())
        .arg("--version")
        .output()
        .expect("run --version");
    assert!(ver.status.success());
    let ver_str = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_str.contains("filesmate-worker"));

    let health = Command::new(worker_bin())
        .arg("--health")
        .output()
        .expect("run --health");
    assert!(health.status.success());
    let val: Value = serde_json::from_slice(&health.stdout).expect("parse health json");
    assert_eq!(val["status"], "ok");
    assert_eq!(val["protocol_version"], 1);
}

#[test]
fn stdio_protocol_extracts_real_pdf_docx_png_targz_and_fallback() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_worker_stdio_")
        .tempdir()
        .expect("tempdir");

    let pdf_path = tmp.path().join("invoice_acme.pdf");
    write_real_pdf(
        &pdf_path,
        &["Invoice INV-2026-0091 Acme Cloud Services Amount Due $199.00 USD"],
        "Acme Monthly Invoice",
        "Stripe Billing Engine",
        "D:20260315101500Z",
    );

    let docx_path = tmp.path().join("agreement.docx");
    write_real_docx(&docx_path);

    let png_path = tmp.path().join("screenshot.png");
    let img = ImageBuffer::from_fn(96, 64, |x, y| Rgb([(x * 2) as u8, (y * 3) as u8, 128]));
    img.save_with_format(&png_path, ImageFormat::Png)
        .expect("save png");

    let targz_path = tmp.path().join("project.tar.gz");
    write_real_tar_gz(&targz_path);

    let unsupported_path = tmp.path().join("opaque.xyz");
    fs::write(&unsupported_path, [0x01, 0x02, 0x00, 0xFF, 0xFE, 0x10]).expect("write xyz");

    let mut child = Command::new(worker_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn worker");

    let mut writer = BufWriter::new(child.stdin.take().expect("stdin"));
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));

    // 1. HealthPing
    write_frame(
        &mut writer,
        &json!({ "op": "health_ping", "request_id": 1 }),
    );
    let pong = read_frame(&mut reader);
    assert_eq!(pong["status"], "health_pong");
    assert_eq!(pong["request_id"], 1);
    assert_eq!(pong["processed_count"], 0);

    // 2. PDF
    write_frame(
        &mut writer,
        &json!({ "op": "extract", "request_id": 2, "path": pdf_path.to_string_lossy() }),
    );
    let pdf_resp = read_frame(&mut reader);
    assert_eq!(pdf_resp["status"], "extracted");
    assert_eq!(pdf_resp["request_id"], 2);
    let pdf_res = &pdf_resp["result"];
    assert!(pdf_res["text"].as_str().unwrap().contains("INV-2026-0091"));
    assert_eq!(pdf_res["metadata"]["title"], "Acme Monthly Invoice");
    assert_eq!(pdf_res["metadata"]["software"], "Stripe Billing Engine");
    assert_eq!(
        pdf_res["metadata"]["datetime_original"],
        "2026-03-15T10:15:00"
    );
    assert_eq!(pdf_res["pdf"]["page_count"], 1);
    assert_eq!(pdf_res["pdf"]["is_scanned_pdf"], false);
    assert_eq!(pdf_res["mime_ext_mismatch"], false);

    // 3. DOCX
    write_frame(
        &mut writer,
        &json!({ "op": "extract", "request_id": 3, "path": docx_path.to_string_lossy() }),
    );
    let docx_resp = read_frame(&mut reader);
    assert_eq!(docx_resp["status"], "extracted");
    assert!(
        docx_resp["result"]["text"]
            .as_str()
            .unwrap()
            .contains("Master Services Agreement & NDA")
    );
    assert_eq!(
        docx_resp["result"]["metadata"]["title"],
        "Acme & Co Service Agreement"
    );
    assert_eq!(
        docx_resp["result"]["metadata"]["software"],
        "Microsoft Office Word"
    );
    assert_eq!(docx_resp["result"]["office"]["format"], "docx");

    // 4. PNG with thumbnail requested
    write_frame(
        &mut writer,
        &json!({
            "op": "extract",
            "request_id": 4,
            "path": png_path.to_string_lossy(),
            "options": { "generate_thumbnail": true }
        }),
    );
    let png_resp = read_frame(&mut reader);
    assert_eq!(png_resp["status"], "extracted");
    assert_eq!(png_resp["result"]["image"]["width"], 96);
    assert_eq!(png_resp["result"]["image"]["height"], 64);
    assert!(png_resp["result"]["image"]["dhash"].is_u64());
    assert!(png_resp["result"]["image"]["phash"].is_u64());
    assert!(
        png_resp["result"]["image"]["thumbnail_base64"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 5. TAR.GZ archive manifest (zero extraction to disk)
    write_frame(
        &mut writer,
        &json!({ "op": "extract", "request_id": 5, "path": targz_path.to_string_lossy() }),
    );
    let tar_resp = read_frame(&mut reader);
    assert_eq!(tar_resp["status"], "extracted");
    assert_eq!(tar_resp["result"]["archive"]["format"], "tar.gz");
    assert_eq!(tar_resp["result"]["archive"]["total_entries"], 2);
    assert_eq!(
        tar_resp["result"]["archive"]["has_code_project_markers"],
        true
    );
    assert!(
        !tmp.path().join("my-app").exists(),
        "archive must NEVER extract to disk"
    );

    // 6. Unsupported extension metadata-only fallback
    write_frame(
        &mut writer,
        &json!({ "op": "extract", "request_id": 6, "path": unsupported_path.to_string_lossy() }),
    );
    let xyz_resp = read_frame(&mut reader);
    assert_eq!(xyz_resp["status"], "extracted");
    assert_eq!(xyz_resp["result"]["text"], "");
    assert_eq!(xyz_resp["result"]["extension"], "xyz");
    assert_eq!(xyz_resp["result"]["file_size"], 6);
    assert_eq!(xyz_resp["result"]["mime_ext_mismatch"], false);

    // 7. Clean shutdown
    write_frame(&mut writer, &json!({ "op": "shutdown" }));
    let status = child.wait().expect("wait worker exit");
    assert!(status.success());
}
