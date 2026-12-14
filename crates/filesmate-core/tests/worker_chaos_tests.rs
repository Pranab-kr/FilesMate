use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

use filesmate_core::domain::AppError;
use filesmate_core::extract::{WorkerHealthStatus, WorkerPool, WorkerPoolConfig};

#[path = "common/worker.rs"]
mod worker;
use worker::real_worker_binary;

/// Compile a tiny standalone std-only fault-injection worker binary ONCE per test process.
/// Keeps zero fault backdoors in the production `filesmate-worker` executable while running
/// natively on both Windows and Linux with zero external scripting runtimes.
fn fault_worker_binary() -> PathBuf {
    static FAULT_BIN: OnceLock<PathBuf> = OnceLock::new();
    FAULT_BIN
        .get_or_init(|| {
            let dir = std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .to_owned();
            let src_path =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/common/fault_worker.rs");
            let bin_path = dir.join(format!("fault_worker{}", std::env::consts::EXE_SUFFIX));

            let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
            let output = Command::new(&rustc)
                .args(["--edition=2024", "-O"])
                .arg(&src_path)
                .arg("-o")
                .arg(&bin_path)
                .output()
                .expect("invoke rustc for fault_worker");
            assert!(
                output.status.success(),
                "failed to compile fault_worker: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            bin_path
        })
        .clone()
}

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

struct BitWriter {
    bytes: Vec<u8>,
    acc: u32,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    fn push_lsb(&mut self, val: u32, count: u8) {
        self.acc |= (val & ((1u32 << count) - 1)) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.bytes.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn push_msb_code(&mut self, code: u32, count: u8) {
        let mut rev = 0u32;
        for i in 0..count {
            if (code & (1u32 << (count - 1 - i))) != 0 {
                rev |= 1u32 << i;
            }
        }
        self.push_lsb(rev, count);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.acc & 0xFF) as u8);
        }
        self.bytes
    }
}

/// Produce a 100% valid RFC-1951 raw DEFLATE stream encoding `prefix + spaces(1 + repeats*258) + suffix`,
/// achieving ~158:1 compression ratio with zero external crates.
fn build_deflate_bomb_payload(
    prefix: &[u8],
    repeats_258: usize,
    suffix: &[u8],
) -> (Vec<u8>, u32, u32) {
    let mut bw = BitWriter::new();
    bw.push_lsb(1, 1); // BFINAL = 1
    bw.push_lsb(0b01, 2); // BTYPE = fixed Huffman

    // Emit ASCII prefix bytes (all <= 143 -> 8-bit fixed code 0x30 + byte)
    for &b in prefix {
        assert!(b <= 143);
        bw.push_msb_code(0x30u32 + b as u32, 8);
    }
    // Emit one space literal (0x20 -> code 0x50)
    bw.push_msb_code(0x30 + 0x20, 8);
    // Repeat (length=258 -> sym 285 -> code 0xC5, dist=1 -> code 0 in 5 bits)
    for _ in 0..repeats_258 {
        bw.push_msb_code(0xC5, 8);
        bw.push_lsb(0, 5);
    }
    for &b in suffix {
        assert!(b <= 143);
        bw.push_msb_code(0x30u32 + b as u32, 8);
    }
    // End of block symbol 256 -> 7 zero bits
    bw.push_msb_code(0, 7);

    let compressed = bw.finish();

    // Compute exact uncompressed size & CRC-32.
    let space_count = 1 + repeats_258 * 258;
    let total_uncompressed = (prefix.len() + space_count + suffix.len()) as u32;
    let mut crc: u32 = 0xFFFF_FFFF;
    let feed = |crc: &mut u32, slice: &[u8]| {
        for &b in slice {
            *crc ^= b as u32;
            for _ in 0..8 {
                if (*crc & 1) != 0 {
                    *crc = (*crc >> 1) ^ 0xEDB8_8320;
                } else {
                    *crc >>= 1;
                }
            }
        }
    };
    feed(&mut crc, prefix);
    let block = [b' '; 4096];
    let mut rem = space_count;
    while rem > 0 {
        let take = rem.min(block.len());
        feed(&mut crc, &block[..take]);
        rem -= take;
    }
    feed(&mut crc, suffix);
    (compressed, total_uncompressed, !crc)
}

/// Build a valid ZIP archive where each entry can be stored (method 0) or pre-deflated (method 8),
/// optionally with a forged declared uncompressed size to verify live streaming zip-bomb detection.
fn build_custom_zip(entries: &[(&str, u16, &[u8], u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, method, compressed_data, declared_uncompressed, checksum) in entries {
        let local_offset = out.len() as u32;
        let name_bytes = name.as_bytes();
        let comp_size = compressed_data.len() as u32;

        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&comp_size.to_le_bytes());
        out.extend_from_slice(&declared_uncompressed.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(compressed_data);

        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&method.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&checksum.to_le_bytes());
        central_dir.extend_from_slice(&comp_size.to_le_bytes());
        central_dir.extend_from_slice(&declared_uncompressed.to_le_bytes());
        central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());
        central_dir.extend_from_slice(&0u32.to_le_bytes());
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    out.extend_from_slice(&central_dir);

    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn build_minimal_valid_pdf(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n");
    let mut offsets = vec![0usize];
    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n");
    offsets.push(out.len());
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );
    let stream = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET\n");
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{stream}endstream\nendobj\n",
            stream.len()
        )
        .as_bytes(),
    );
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

/// Check whether an OS PID is currently alive (used to verify zero orphan grandchildren).
fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && exit_code == STILL_ACTIVE as u32
    }

    #[cfg(target_os = "linux")]
    {
        // `kill(pid, 0)` returns 0 if process exists (check `/proc/<pid>/stat` isn't zombie 'Z').
        let alive = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
        if !alive {
            return false;
        }
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(after_comm) = stat.rsplit_once(')')
            && after_comm.1.trim_start().starts_with('Z')
        {
            return false;
        }
        true
    }
}

#[tokio::test]
async fn chaos_malformed_pdf_quarantines_and_recovers_when_repaired() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_pdf_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");
    let pool = WorkerPool::new(real_worker_binary(), quarantine_path.clone()).expect("pool");

    let bad_pdf = tmp.path().join("malformed.pdf");
    fs::write(
        &bad_pdf,
        b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 999 0 R >>\nendobj\nxref\nCORRUPT_XREF_GARBAGE\n%%EOF\n",
    )
    .expect("write malformed pdf");

    // 1. First extract fails cleanly and records file in quarantine.json.
    let err = pool
        .extract(&bad_pdf)
        .await
        .expect_err("malformed PDF must fail");
    assert!(
        matches!(err, AppError::WorkerCrashed(ref m) if m.to_lowercase().contains("corrupt")),
        "expected corrupt format error, got: {err:?}"
    );
    assert!(quarantine_path.exists(), "quarantine.json must be written");
    assert_eq!(pool.health().await.quarantined_count, 1);
    assert_eq!(pool.health().await.status, WorkerHealthStatus::Healthy);
    assert_eq!(pool.health().await.restarts, 1);

    // 2. Host & worker remain healthy for valid documents immediately afterwards.
    let valid_txt = tmp.path().join("healthy.txt");
    fs::write(&valid_txt, "Healthy document after malformed PDF").expect("write txt");
    let ok = pool.extract(&valid_txt).await.expect("valid file succeeds");
    assert_eq!(ok.text, "Healthy document after malformed PDF");

    // 3. Re-extracting the unchanged malformed PDF hits quarantine immediately (no re-parse loop).
    let second_err = pool
        .extract(&bad_pdf)
        .await
        .expect_err("quarantined file must be blocked");
    assert!(
        matches!(second_err, AppError::ManualReviewRequired(ref m) if m.contains("quarantined")),
        "expected quarantine rejection, got: {second_err:?}"
    );

    // 4. Persisted quarantine.json survives a fresh WorkerPool instance.
    let pool_reloaded =
        WorkerPool::new(real_worker_binary(), quarantine_path.clone()).expect("reloaded pool");
    assert_eq!(pool_reloaded.health().await.quarantined_count, 1);
    assert!(matches!(
        pool_reloaded.extract(&bad_pdf).await,
        Err(AppError::ManualReviewRequired(_))
    ));

    // 5. Repairing the file (new bytes + new mtime) allows extraction to succeed & prunes stale quarantine.
    tokio::time::sleep(Duration::from_millis(25)).await;
    fs::write(
        &bad_pdf,
        build_minimal_valid_pdf("Repaired valid PDF content"),
    )
    .expect("repair pdf");
    let repaired = pool_reloaded
        .extract(&bad_pdf)
        .await
        .expect("repaired pdf should succeed");
    assert!(repaired.text.contains("Repaired valid PDF content"));
    assert_eq!(pool_reloaded.health().await.quarantined_count, 0);
}

#[tokio::test]
async fn chaos_zip_bombs_caught_and_quarantined_without_exhausting_memory() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_zipbomb_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");
    let pool = WorkerPool::new(real_worker_binary(), quarantine_path.clone()).expect("pool");

    // 1. DOCX XML zip bomb: 12 MiB decompressed XML compressed to ~77 KiB (~158:1 ratio).
    let prefix = br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>"#;
    let suffix = br#"</w:t></w:r></w:p></w:body></w:document>"#;
    let (bomb_deflate, bomb_uncomp_size, bomb_crc) =
        build_deflate_bomb_payload(prefix, 48_771, suffix);
    assert!(
        bomb_deflate.len() < 100_000,
        "compressed bomb should be tiny"
    );
    assert!(bomb_uncomp_size > 12 * 1024 * 1024, "uncompressed > 12 MiB");

    let docx_bomb_path = tmp.path().join("bomb.docx");
    let ct = br#"<?xml version="1.0"?><Types/>"#;
    let docx_bomb_bytes = build_custom_zip(&[
        ("[Content_Types].xml", 0, ct, ct.len() as u32, crc32(ct)),
        (
            "word/document.xml",
            8,
            &bomb_deflate,
            bomb_uncomp_size,
            bomb_crc,
        ),
    ]);
    fs::write(&docx_bomb_path, docx_bomb_bytes).expect("write docx bomb");

    let err1 = pool
        .extract(&docx_bomb_path)
        .await
        .expect_err("DOCX zip bomb must be rejected");
    assert!(
        matches!(err1, AppError::WorkerCrashed(ref m) if m.to_lowercase().contains("zip bomb")),
        "expected zip bomb error for DOCX, got: {err1:?}"
    );

    // 2. Forged-header DOCX zip bomb (central directory lies about uncompressed size = 256 bytes,
    //    while actual deflate stream expands to 12 MiB -> live streaming byte cap catches it!).
    let forged_bomb_path = tmp.path().join("forged_bomb.docx");
    let forged_bytes = build_custom_zip(&[
        ("[Content_Types].xml", 0, ct, ct.len() as u32, crc32(ct)),
        ("word/document.xml", 8, &bomb_deflate, 256, bomb_crc),
    ]);
    fs::write(&forged_bomb_path, forged_bytes).expect("write forged bomb");

    let err2 = pool
        .extract(&forged_bomb_path)
        .await
        .expect_err("forged-header zip bomb must be caught during streaming decompression");
    assert!(
        matches!(err2, AppError::WorkerCrashed(ref m) if m.to_lowercase().contains("zip bomb")),
        "expected zip bomb error for forged-header DOCX, got: {err2:?}"
    );

    // 3. General ZIP archive bomb (> 10 MiB at > 100:1 ratio)
    let zip_bomb_path = tmp.path().join("archive_bomb.zip");
    let zip_bomb_bytes = build_custom_zip(&[(
        "huge_zeros.bin",
        8,
        &bomb_deflate,
        bomb_uncomp_size,
        bomb_crc,
    )]);
    fs::write(&zip_bomb_path, zip_bomb_bytes).expect("write zip bomb");

    let err3 = pool
        .extract(&zip_bomb_path)
        .await
        .expect_err("ZIP archive bomb must be rejected");
    assert!(
        matches!(err3, AppError::WorkerCrashed(ref m) if m.to_lowercase().contains("zip bomb")),
        "expected zip bomb error for ZIP archive, got: {err3:?}"
    );

    // All three bombs recorded in quarantine.json, host and worker remain healthy!
    assert_eq!(pool.health().await.quarantined_count, 3);
    assert_eq!(pool.health().await.status, WorkerHealthStatus::Healthy);
    assert_eq!(pool.health().await.restarts, 3);

    let healthy = tmp.path().join("after_bombs.txt");
    fs::write(&healthy, "Still healthy after three zip bombs").expect("write healthy");
    let ok = pool.extract(&healthy).await.expect("worker still healthy");
    assert_eq!(ok.text, "Still healthy after three zip bombs");
}

#[tokio::test]
async fn chaos_oversized_frame_kills_respawns_and_quarantines() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_frame_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");

    let mut cfg = WorkerPoolConfig::new(fault_worker_binary(), quarantine_path.clone());
    cfg.pool_size = 1;
    let pool = WorkerPool::with_config(cfg).expect("pool");

    let trigger = tmp.path().join("trigger_oversized_frame.txt");
    fs::write(&trigger, "oversized frame trigger").expect("write trigger");

    let err = pool
        .extract(&trigger)
        .await
        .expect_err("oversized > 4 MiB frame must fail");
    assert!(
        matches!(err, AppError::WorkerCrashed(ref m) if m.contains("oversized frame")),
        "expected WorkerCrashed for oversized frame, got: {err:?}"
    );

    let health = pool.health().await;
    assert_eq!(health.status, WorkerHealthStatus::Healthy);
    assert_eq!(health.restarts, 1, "worker must auto-respawn");
    assert_eq!(health.quarantined_count, 1);

    // Repeating same file hits quarantine without triggering another kill/respawn!
    let repeat_err = pool
        .extract(&trigger)
        .await
        .expect_err("repeat must hit quarantine");
    assert!(matches!(repeat_err, AppError::ManualReviewRequired(_)));
    assert_eq!(pool.health().await.restarts, 1);

    // Subsequent valid file succeeds cleanly on the respawned worker.
    let ok_file = tmp.path().join("normal_after_oversized.txt");
    fs::write(&ok_file, "ok").expect("write ok");
    let res = pool.extract(&ok_file).await.expect("respawned worker ok");
    assert_eq!(res.text, "fault-worker-ok");
}

#[tokio::test]
async fn chaos_worker_hang_enforces_timeout_kills_process_tree_respawns_and_quarantines() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_hang_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");
    let grandchild_marker = tmp.path().join("grandchild.pid");

    let mut cfg = WorkerPoolConfig::new(fault_worker_binary(), quarantine_path.clone());
    cfg.pool_size = 1;
    cfg.text_image_timeout = Duration::from_millis(700);
    cfg.document_timeout = Duration::from_millis(700);
    cfg.worker_args = vec![
        "--grandchild-pid-file".to_string(),
        grandchild_marker.to_string_lossy().into_owned(),
    ];
    let pool = WorkerPool::with_config(cfg).expect("pool");

    let hang_file = tmp.path().join("trigger_hang_forever.txt");
    fs::write(&hang_file, "hang payload").expect("write hang trigger");

    let err = pool
        .extract(&hang_file)
        .await
        .expect_err("hung worker must time out");
    assert!(
        matches!(err, AppError::WorkerTimeout(_)),
        "expected WorkerTimeout, got: {err:?}"
    );

    // Verify full process-tree kill: the grandchild spawned by the hung worker MUST be dead!
    if let Ok(pid_str) = fs::read_to_string(&grandchild_marker)
        && let Ok(gc_pid) = pid_str.trim().parse::<u32>()
    {
        // Give OS kernel a brief moment to finalize process teardown.
        let mut dead = false;
        for _ in 0..20 {
            if !is_process_alive(gc_pid) {
                dead = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            dead,
            "grandchild PID {gc_pid} survived timeout kill — process-tree containment leaked!"
        );
    }

    let health = pool.health().await;
    assert_eq!(health.status, WorkerHealthStatus::Healthy);
    assert_eq!(health.restarts, 1);
    assert_eq!(health.quarantined_count, 1);

    // Subsequent valid file succeeds on respawned worker.
    let ok_file = tmp.path().join("after_hang.txt");
    fs::write(&ok_file, "ok").expect("write ok");
    let res = pool.extract(&ok_file).await.expect("respawned worker ok");
    assert_eq!(res.text, "fault-worker-ok");

    // Re-extracting hung file hits quarantine immediately (no second timeout!).
    assert!(matches!(
        pool.extract(&hang_file).await,
        Err(AppError::ManualReviewRequired(_))
    ));
    assert_eq!(pool.health().await.restarts, 1);
}

#[tokio::test]
async fn chaos_worker_crash_with_noisy_stderr_respawns_and_quarantines() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_crash_")
        .tempdir()
        .expect("tempdir");
    let quarantine_path = tmp.path().join("quarantine.json");

    let mut cfg = WorkerPoolConfig::new(fault_worker_binary(), quarantine_path.clone());
    cfg.pool_size = 1;
    let pool = WorkerPool::with_config(cfg).expect("pool");

    // Warm up slot 0 to capture initial PID.
    let warmup = tmp.path().join("warmup.txt");
    fs::write(&warmup, "warmup").expect("write warmup");
    pool.extract(&warmup).await.expect("warmup");
    let pid_before = pool.health().await.pid.expect("initial pid");

    // Trigger abrupt crash after flooding 256 KiB to stderr (> 64 KiB cap).
    let crash_file = tmp.path().join("trigger_crash_abort.txt");
    fs::write(&crash_file, "crash payload").expect("write crash trigger");

    let err = pool
        .extract(&crash_file)
        .await
        .expect_err("crashed worker must return WorkerCrashed");
    assert!(
        matches!(err, AppError::WorkerCrashed(_)),
        "expected WorkerCrashed, got: {err:?}"
    );

    let health = pool.health().await;
    assert_eq!(health.status, WorkerHealthStatus::Healthy);
    assert_eq!(health.restarts, 1);
    assert_eq!(health.quarantined_count, 1);
    let pid_after = health.pid.expect("respawned pid");
    assert_ne!(pid_before, pid_after, "respawned worker must have new PID");

    // Repeat call blocked by quarantine with zero crash-looping.
    assert!(matches!(
        pool.extract(&crash_file).await,
        Err(AppError::ManualReviewRequired(_))
    ));
    assert_eq!(pool.health().await.restarts, 1);

    // Healthy file extracts cleanly on respawned worker.
    let ok = pool.extract(&warmup).await.expect("healthy after crash");
    assert_eq!(ok.text, "fault-worker-ok");
}

#[tokio::test]
async fn worker_recycles_cleanly_after_job_count_threshold() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_recycle_")
        .tempdir()
        .expect("tempdir");

    let mut cfg = WorkerPoolConfig::new(real_worker_binary(), tmp.path().join("quarantine.json"));
    cfg.pool_size = 1;
    cfg.recycle_after_jobs = 2;
    let pool = WorkerPool::with_config(cfg).expect("pool");

    let sample = tmp.path().join("sample.txt");
    fs::write(&sample, "Recycle test payload").expect("write sample");

    pool.extract(&sample).await.expect("job 1");
    let pid1 = pool.health().await.pid.expect("pid 1");

    // Job 2 hits recycle_after_jobs == 2 and cleanly shuts down the worker.
    pool.extract(&sample).await.expect("job 2");
    assert_eq!(
        pool.health().await.pid,
        None,
        "slot should recycle cleanly after threshold"
    );

    // Job 3 spawns a fresh worker process seamlessly.
    let res3 = pool.extract(&sample).await.expect("job 3");
    assert_eq!(res3.text, "Recycle test payload");
    let pid2 = pool.health().await.pid.expect("pid 2");
    assert_ne!(pid1, pid2);
    assert_eq!(pool.health().await.status, WorkerHealthStatus::Healthy);
    assert_eq!(pool.health().await.restarts, 0);
}

#[tokio::test]
async fn chaos_oversized_image_dimensions_rejected_before_allocation() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_bigimg_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    // Tiny PNG claiming 20,000 x 20,000 (400 MP > 16,384 / 100 MP hard pixel budget).
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&20_000u32.to_be_bytes());
    ihdr.extend_from_slice(&20_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    png.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
    let crc_start = png.len();
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc32(&png[crc_start..]).to_be_bytes());
    png.extend_from_slice(&0u32.to_be_bytes());
    let iend_crc_start = png.len();
    png.extend_from_slice(b"IEND");
    png.extend_from_slice(&crc32(&png[iend_crc_start..]).to_be_bytes());

    let giant_png = tmp.path().join("giant_400mp.png");
    fs::write(&giant_png, png).expect("write giant png");

    let err = pool
        .extract(&giant_png)
        .await
        .expect_err("400 MP image header must be rejected before decoding");
    assert!(
        matches!(err, AppError::ValidationError(ref m) if m.contains("size limit") || m.contains("100 MP") || m.contains("budget")),
        "expected FileTooLarge validation error, got: {err:?}"
    );
    assert_eq!(pool.health().await.status, WorkerHealthStatus::Healthy);
}

#[tokio::test]
async fn chaos_cancelled_extract_cleans_up_worker_and_preserves_protocol_sync() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_cancel_")
        .tempdir()
        .expect("tempdir");
    let mut cfg = WorkerPoolConfig::new(fault_worker_binary(), tmp.path().join("quarantine.json"));
    cfg.pool_size = 1;
    cfg.text_image_timeout = Duration::from_secs(10);
    let pool = WorkerPool::with_config(cfg).expect("pool");

    let hang = tmp.path().join("trigger_hang_forever.txt");
    fs::write(&hang, "cancel me").expect("write hang");

    // Start extraction and cancel its future mid-flight after 150ms.
    let cancelled = tokio::time::timeout(Duration::from_millis(150), pool.extract(&hang)).await;
    assert!(
        cancelled.is_err(),
        "outer timeout should cancel extract future"
    );

    // Dropping RunningWorker must immediately clear stale slot_pid and kill the child.
    assert_eq!(pool.health().await.pid, None);

    // Next healthy job spawns a fresh clean worker with zero protocol desync.
    let ok = tmp.path().join("after_cancel.txt");
    fs::write(&ok, "fresh job").expect("write ok");
    let res = pool
        .extract(&ok)
        .await
        .expect("fresh job after cancellation must succeed cleanly");
    assert_eq!(res.text, "fault-worker-ok");
    assert!(pool.health().await.pid.is_some());
}

#[tokio::test]
async fn chaos_relative_and_traversal_paths_rejected_by_worker() {
    let tmp = tempfile::Builder::new()
        .prefix("filesmate_chaos_paths_")
        .tempdir()
        .expect("tempdir");
    let pool =
        WorkerPool::new(real_worker_binary(), tmp.path().join("quarantine.json")).expect("pool");

    let valid = tmp.path().join("safe.txt");
    fs::write(&valid, "safe").expect("write safe");

    let rel_err = pool
        .extract(Path::new("relative_path.txt"))
        .await
        .expect_err("relative path must be rejected");
    assert!(matches!(rel_err, AppError::FileLocked(_)));

    let trav = tmp.path().join("nested").join("..").join("safe.txt");
    let trav_err = pool
        .extract(&trav)
        .await
        .expect_err("parent traversal path must be rejected");
    assert!(matches!(trav_err, AppError::FileLocked(_)));

    // Healthy absolute file still works right after.
    let ok = pool.extract(&valid).await.expect("valid file succeeds");
    assert_eq!(ok.text, "safe");
}
