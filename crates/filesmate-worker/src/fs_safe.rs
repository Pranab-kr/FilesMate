#[cfg(target_os = "linux")]
use std::fs;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocol::{
    ContentHash, DownloadOrigin, ExtractFailure, FULL_BLAKE3_THRESHOLD_BYTES, OriginSource,
    WorkerErrorCode,
};

const HASH_BUF_SIZE: usize = 64 * 1024;
const FAST_SAMPLE_BYTES: usize = 64 * 1024;
const MAX_ORIGIN_METADATA_BYTES: usize = 16 * 1024;
const MAX_ORIGIN_URL_BYTES: usize = 2048;

/// Convert a `SystemTime` into signed nanoseconds relative to Unix epoch.
pub fn system_time_to_unix_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_nanos()).unwrap_or(i64::MAX),
        Err(err) => {
            let neg = i64::try_from(err.duration().as_nanos()).unwrap_or(i64::MAX);
            neg.saturating_neg()
        }
    }
}

/// Open a regular file read-only strictly without following symlinks or Windows reparse points.
pub fn open_regular_readonly_no_follow(path: &Path) -> Result<(File, u64, i64), ExtractFailure> {
    let file = filesmate_worker_api::input::open(path).map_err(|e| map_io_open_error(path, e))?;
    let meta = file.metadata().map_err(|e| map_io_open_error(path, e))?;
    let mtime_ns = meta.modified().map(system_time_to_unix_ns).unwrap_or(0);
    Ok((file, meta.len(), mtime_ns))
}

fn map_io_open_error(path: &Path, err: std::io::Error) -> ExtractFailure {
    match err.kind() {
        std::io::ErrorKind::NotFound => ExtractFailure::new(
            WorkerErrorCode::NotFound,
            format!("file not found: {}", path.display()),
        ),
        std::io::ErrorKind::PermissionDenied => ExtractFailure::new(
            WorkerErrorCode::PermissionDenied,
            format!("permission denied opening {}: {err}", path.display()),
        ),
        std::io::ErrorKind::InvalidInput => {
            let msg = err.to_string();
            let code = if msg.contains("traversal") || msg.contains("absolute") {
                WorkerErrorCode::PermissionDenied
            } else {
                WorkerErrorCode::UnsupportedFormat
            };
            ExtractFailure::new(code, format!("invalid path {}: {msg}", path.display()))
        }
        _ => {
            #[cfg(target_os = "linux")]
            if err.raw_os_error() == Some(libc::ELOOP) {
                return ExtractFailure::new(
                    WorkerErrorCode::PermissionDenied,
                    format!("refusing to follow symlink: {}", path.display()),
                );
            }
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("failed to open {}: {err}", path.display()),
            )
        }
    }
}

/// Compute `ContentHash` directly over the pinned open file handle.
/// - Full streaming BLAKE3 when `force_full || file_size <= 128 MiB`.
/// - FastFingerprint (`head 64K + mid 64K + tail 64K + size_le`) above `128 MiB`.
pub fn compute_content_hash(
    file: &mut File,
    file_size: u64,
    compute_full_blake3: bool,
) -> Result<ContentHash, ExtractFailure> {
    if compute_full_blake3 && file_size <= FULL_BLAKE3_THRESHOLD_BYTES {
        file.seek(SeekFrom::Start(0)).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("seek failed: {err}"),
            )
        })?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0u8; HASH_BUF_SIZE];
        loop {
            let n = file.read(&mut buf).map_err(|err| {
                ExtractFailure::new(
                    WorkerErrorCode::InternalError,
                    format!("hash read failed: {err}"),
                )
            })?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(ContentHash::FullBlake3 {
            hex: hasher.finalize().to_hex().to_string(),
        })
    } else {
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; FAST_SAMPLE_BYTES];
        let mut sampled: u64 = 0;

        file.seek(SeekFrom::Start(0)).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("seek failed: {err}"),
            )
        })?;
        let n = read_up_to(file, &mut buf)?;
        hasher.update(&buf[..n]);
        sampled += n as u64;

        let mid_offset = (file_size / 2).saturating_sub((FAST_SAMPLE_BYTES / 2) as u64);
        file.seek(SeekFrom::Start(mid_offset)).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("seek failed: {err}"),
            )
        })?;
        let n = read_up_to(file, &mut buf)?;
        hasher.update(&buf[..n]);
        sampled += n as u64;

        let tail_offset = file_size.saturating_sub(FAST_SAMPLE_BYTES as u64);
        file.seek(SeekFrom::Start(tail_offset)).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("seek failed: {err}"),
            )
        })?;
        let n = read_up_to(file, &mut buf)?;
        hasher.update(&buf[..n]);
        sampled += n as u64;

        hasher.update(&file_size.to_le_bytes());
        Ok(ContentHash::FastFingerprint {
            hex: hasher.finalize().to_hex().to_string(),
            sampled_bytes: sampled,
        })
    }
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> Result<usize, ExtractFailure> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..]).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::InternalError,
                format!("read failed: {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

/// Sanitize a raw download origin URL (`AI_PIPELINE.md` §2.4):
/// - Strips NUL/control/BiDi characters
/// - Strips embedded credentials (`user:pass@`)
/// - Strips query string (`?...`) and fragment (`#...`)
/// - Retains scheme + host + at most 3 path segments
pub fn sanitize_origin_url(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{0000}'..='\u{001F}'
                    | '\u{007F}'..='\u{009F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{200E}'
                    | '\u{200F}'
            )
        })
        .collect();

    if cleaned.is_empty() {
        return None;
    }

    let no_frag = cleaned.split('#').next().unwrap_or(&cleaned);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);

    let stripped = if let Some(scheme_end) = no_query.find("://") {
        let scheme = &no_query[..scheme_end + 3];
        let rest = &no_query[scheme_end + 3..];
        let auth_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        let host = match authority.rfind('@') {
            Some(at_idx) => &authority[at_idx + 1..],
            None => authority,
        };
        if host.is_empty() {
            return None;
        }
        let path_part = &rest[auth_end..];
        let capped_segs: Vec<&str> = path_part
            .split('/')
            .filter(|seg| !seg.is_empty())
            .take(3)
            .collect();
        if capped_segs.is_empty() {
            format!("{scheme}{host}")
        } else {
            format!("{scheme}{host}/{}", capped_segs.join("/"))
        }
    } else {
        let capped_segs: Vec<&str> = no_query
            .split('/')
            .filter(|seg| !seg.is_empty())
            .take(3)
            .collect();
        capped_segs.join("/")
    };

    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.len() <= MAX_ORIGIN_URL_BYTES {
        Some(trimmed.to_string())
    } else {
        let mut end = MAX_ORIGIN_URL_BYTES;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        let capped = &trimmed[..end];
        if capped.is_empty() {
            None
        } else {
            Some(capped.to_string())
        }
    }
}

/// Extract the normalized lowercase hostname (without port or userinfo) from a sanitized URL.
pub fn extract_host_from_url(sanitized_url: &str) -> Option<String> {
    let rest = match sanitized_url.find("://") {
        Some(idx) => &sanitized_url[idx + 3..],
        None => sanitized_url,
    };
    let authority = rest.split('/').next()?;
    let host_port = match authority.rfind('@') {
        Some(at_idx) => &authority[at_idx + 1..],
        None => authority,
    };
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .map(|h| h.trim_start_matches('['))
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() { None } else { Some(host) }
}

/// Parse Windows `Zone.Identifier` INI content (`[ZoneTransfer]` section) into `DownloadOrigin`.
#[cfg(any(windows, test))]
pub fn parse_zone_identifier(content: &str) -> Option<DownloadOrigin> {
    let mut in_zone_transfer = false;
    let mut zone_id: Option<u8> = None;
    let mut host_url: Option<String> = None;
    let mut referrer_url: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_zone_transfer = line.eq_ignore_ascii_case("[ZoneTransfer]");
            continue;
        }
        if !in_zone_transfer {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("ZoneId") {
                if let Ok(id) = val.parse::<u8>() {
                    zone_id = Some(id);
                }
            } else if key.eq_ignore_ascii_case("HostUrl") {
                host_url = sanitize_origin_url(val);
            } else if key.eq_ignore_ascii_case("ReferrerUrl") {
                referrer_url = sanitize_origin_url(val);
            }
        }
    }

    let primary_url = host_url.clone().or_else(|| referrer_url.clone())?;
    let host = extract_host_from_url(&primary_url)?;
    let referrer_host = referrer_url.as_deref().and_then(extract_host_from_url);

    Some(DownloadOrigin {
        host,
        sanitized_url: primary_url,
        referrer_host,
        zone_id,
        source: OriginSource::WindowsZoneIdentifier,
    })
}

/// Read sanitized download-origin metadata strictly handle-relative from the already-open file:
/// - **Windows**: `:Zone.Identifier:$DATA` NTFS ADS via `NtOpenFile(RootDirectory = file)`
/// - **Linux**: `fgetxattr(fd, "user.xdg.origin.url")` and `user.xdg.referrer.url`
pub fn read_download_origin(file: &File) -> Option<DownloadOrigin> {
    #[cfg(windows)]
    {
        read_windows_zone_identifier_handle_relative(file)
    }

    #[cfg(target_os = "linux")]
    {
        read_linux_xdg_origin_xattr(file)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = file;
        None
    }
}

#[cfg(windows)]
fn read_windows_zone_identifier_handle_relative(file: &File) -> Option<DownloadOrigin> {
    use std::ffi::{OsStr, c_void};
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr;

    use windows_sys::Win32::Foundation::{GENERIC_READ, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
    };

    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: HANDLE,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    union IoStatusBlock0 {
        status: i32,
        pointer: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        anonymous: IoStatusBlock0,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtOpenFile(
            file_handle: *mut HANDLE,
            desired_access: u32,
            object_attributes: *const ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            share_access: u32,
            open_options: u32,
        ) -> i32;
    }

    let mut wide: Vec<u16> = OsStr::new(":Zone.Identifier:$DATA").encode_wide().collect();
    let byte_len = u16::try_from(wide.len() * size_of::<u16>()).ok()?;
    let us = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: wide.as_mut_ptr(),
    };
    let oa = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root_directory: file.as_raw_handle() as HANDLE,
        object_name: &us,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: ptr::null_mut(),
        security_quality_of_service: ptr::null_mut(),
    };

    let mut iosb: IoStatusBlock = unsafe { zeroed() };
    let mut raw_stream: HANDLE = ptr::null_mut();
    let status = unsafe {
        NtOpenFile(
            &mut raw_stream,
            GENERIC_READ | SYNCHRONIZE,
            &oa,
            &mut iosb,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_SYNCHRONOUS_IO_NONALERT | FILE_NON_DIRECTORY_FILE,
        )
    };
    if status < 0 || raw_stream.is_null() {
        return None;
    }

    let owned = unsafe { OwnedHandle::from_raw_handle(raw_stream as RawHandle) };
    let stream_file = File::from(owned);
    let mut raw_bytes = Vec::new();
    stream_file
        .take(MAX_ORIGIN_METADATA_BYTES as u64)
        .read_to_end(&mut raw_bytes)
        .ok()?;
    let content = String::from_utf8_lossy(&raw_bytes);
    parse_zone_identifier(&content)
}

#[cfg(target_os = "linux")]
fn read_linux_xdg_origin_xattr(file: &File) -> Option<DownloadOrigin> {
    use std::ffi::CString;
    use std::os::unix::io::AsRawFd;

    fn read_fd_xattr(fd: libc::c_int, name: &str) -> Option<String> {
        let cname = CString::new(name).ok()?;
        let mut buf = vec![0u8; MAX_ORIGIN_METADATA_BYTES];
        let n = unsafe { libc::fgetxattr(fd, cname.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        let raw = String::from_utf8_lossy(&buf);
        sanitize_origin_url(&raw)
    }

    let fd = file.as_raw_fd();
    let origin_url = read_fd_xattr(fd, "user.xdg.origin.url");
    let referrer_url = read_fd_xattr(fd, "user.xdg.referrer.url");

    let primary_url = origin_url.or_else(|| referrer_url.clone())?;
    let host = extract_host_from_url(&primary_url)?;
    let referrer_host = referrer_url.as_deref().and_then(extract_host_from_url);

    Some(DownloadOrigin {
        host,
        sanitized_url: primary_url,
        referrer_host,
        zone_id: None,
        source: OriginSource::LinuxXattr,
    })
}

/// Query this worker process's own resident working set / RSS bytes (`HealthPong`).
pub fn current_process_rss_bytes() -> u64 {
    #[cfg(windows)]
    {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 {
            counters.WorkingSetSize as u64
        } else {
            0
        }
    }

    #[cfg(target_os = "linux")]
    {
        let Ok(statm) = fs::read_to_string("/proc/self/statm") else {
            return 0;
        };
        let Some(resident_pages) = statm
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
        else {
            return 0;
        };
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if page_size <= 0 {
            return 0;
        }
        resident_pages.saturating_mul(page_size as u64)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_origin_url_strips_tokens_credentials_and_deep_paths() {
        let raw = "https://alice:secret@billing.stripe.com/v1/invoices/inv_123/extra/secret?token=abc&sig=xyz#frag";
        let sanitized = sanitize_origin_url(raw).expect("sanitized");
        assert_eq!(sanitized, "https://billing.stripe.com/v1/invoices/inv_123");
        assert!(!sanitized.contains("secret"));
        assert!(!sanitized.contains("token"));
        assert!(!sanitized.contains("frag"));
        assert_eq!(
            extract_host_from_url(&sanitized).as_deref(),
            Some("billing.stripe.com")
        );
    }

    #[test]
    fn parse_zone_identifier_extracts_sanitized_host_and_referrer() {
        let ini = "\
[ZoneTransfer]
ZoneId=3
ReferrerUrl=https://mail.google.com/mail/u/0/inbox?auth=secret
HostUrl=https://files.stripe.com/downloads/receipts/2026/extra/deep?sig=12345#top
";
        let origin = parse_zone_identifier(ini).expect("parsed origin");
        assert_eq!(origin.host, "files.stripe.com");
        assert_eq!(
            origin.sanitized_url,
            "https://files.stripe.com/downloads/receipts/2026"
        );
        assert_eq!(origin.referrer_host.as_deref(), Some("mail.google.com"));
        assert_eq!(origin.zone_id, Some(3));
        assert_eq!(origin.source, OriginSource::WindowsZoneIdentifier);
    }
}
