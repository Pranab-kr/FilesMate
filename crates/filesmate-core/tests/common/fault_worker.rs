use std::env;
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

fn write_frame<W: Write>(w: &mut W, payload: &[u8]) {
    let len = payload.len() as u32;
    let _ = w.write_all(&len.to_be_bytes());
    let _ = w.write_all(payload);
    let _ = w.flush();
}

fn read_request<R: Read>(r: &mut R) -> Option<String> {
    let mut len_buf = [0u8; 4];
    if r.read_exact(&mut len_buf).is_err() {
        return None;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    if r.read_exact(&mut buf).is_err() {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn extract_u64_field(json: &str, key: &str) -> u64 {
    let pat = format!("\"{key}\":");
    if let Some(idx) = json.find(&pat) {
        let rest = json[idx + pat.len()..].trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u64>().unwrap_or(0)
    } else {
        0
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.iter().any(|a| a == "--sleep-grandchild") {
        thread::sleep(Duration::from_secs(120));
        return;
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let mut processed: u64 = 0;

    while let Some(json) = read_request(&mut reader) {
        if json.contains("\"op\":\"shutdown\"") {
            return;
        }
        let req_id = extract_u64_field(&json, "request_id");
        if json.contains("\"op\":\"health_ping\"") {
            let pong = format!(
                "{{\"status\":\"health_pong\",\"request_id\":{req_id},\"rss_bytes\":1048576,\"processed_count\":{processed}}}"
            );
            write_frame(&mut writer, pong.as_bytes());
            continue;
        }

        processed += 1;

        if json.contains("trigger_oversized_frame") {
            // Emit a frame header declaring 4 MiB + 1 bytes (> MAX_FRAME_BYTES).
            let oversized: u32 = (4 * 1024 * 1024) + 1;
            let _ = writer.write_all(&oversized.to_be_bytes());
            let _ = writer.write_all(b"{\"status\":\"extracted\"}");
            let _ = writer.flush();
            thread::sleep(Duration::from_secs(10));
            return;
        }

        if json.contains("trigger_hang_forever") {
            // Spawn a sleeping grandchild so we verify full process-tree termination (no orphans!).
            if let Ok(exe) = env::current_exe() {
                if let Ok(child) = Command::new(exe)
                    .arg("--sleep-grandchild")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    if let Some(marker) = args.windows(2).find(|w| w[0] == "--grandchild-pid-file").map(|w| &w[1]) {
                        let _ = fs::write(marker, child.id().to_string());
                    }
                }
            }
            thread::sleep(Duration::from_secs(120));
            return;
        }

        if json.contains("trigger_crash_abort") {
            // Flood stderr with 256 KiB (> 64 KiB cap) before crashing abruptly.
            let spam = "STDERR_DIAG_LINE_0123456789ABCDEF\n".repeat(8192);
            let _ = io::stderr().write_all(spam.as_bytes());
            let _ = io::stderr().flush();
            std::process::exit(139);
        }

        // Normal valid response for healthy recovery verification.
        let ok = format!(
            "{{\"status\":\"extracted\",\"request_id\":{req_id},\"result\":{{\"text\":\"fault-worker-ok\",\"metadata\":{{}},\"mime_ext_mismatch\":false}}}}"
        );
        write_frame(&mut writer, ok.as_bytes());
    }
}
