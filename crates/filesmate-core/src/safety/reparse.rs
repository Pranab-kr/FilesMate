use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::domain::{AppError, SafetyBlockReason, SafetyWarning};

const IO_BUF_SIZE: usize = 64 * 1024;
const MAX_ORIGIN_METADATA_BYTES: usize = 16 * 1024;
const MAX_ORIGIN_URL_BYTES: usize = 2048;

// Well-known Windows Reparse Tags (SAFETY_AND_UNDO.md §4.2)
pub const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
pub const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
pub const IO_REPARSE_TAG_APPEXECLINK: u32 = 0x8000_001B;
pub const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
pub const IO_REPARSE_TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;
pub const FILE_ATTR_REPARSE_POINT: u32 = 0x0000_0400;
pub const FILE_ATTR_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
pub const FILE_ATTR_HIDDEN: u32 = 0x0000_0002;
pub const FILE_ATTR_SYSTEM: u32 = 0x0000_0004;

/// Fail-closed classifier for Windows reparse tags & cloud placeholder attributes.
/// Exposed cross-platform so unit tests verify every reparse tag branch deterministically.
pub fn classify_reparse_tag(
    reparse_tag: u32,
    file_attributes: u32,
    allow_hydrated_cloud: bool,
) -> Result<(), SafetyBlockReason> {
    if (file_attributes & FILE_ATTR_REPARSE_POINT) == 0 {
        return Ok(());
    }

    let is_cloud_tag = (reparse_tag & IO_REPARSE_TAG_CLOUD_MASK) == IO_REPARSE_TAG_CLOUD;
    if is_cloud_tag {
        let is_dehydrated =
            (file_attributes & (FILE_ATTR_RECALL_ON_DATA_ACCESS | FILE_ATTR_OFFLINE)) != 0;
        if is_dehydrated || !allow_hydrated_cloud {
            return Err(SafetyBlockReason::CloudPlaceholderDehydrated);
        }
        return Ok(());
    }

    let detail = match reparse_tag {
        IO_REPARSE_TAG_SYMLINK => "Windows symbolic link (IO_REPARSE_TAG_SYMLINK)".to_string(),
        IO_REPARSE_TAG_MOUNT_POINT => {
            "Windows junction or mount point (IO_REPARSE_TAG_MOUNT_POINT)".to_string()
        }
        IO_REPARSE_TAG_APPEXECLINK => {
            "Windows app execution alias (IO_REPARSE_TAG_APPEXECLINK)".to_string()
        }
        unknown => format!("unknown or unsupported Windows reparse tag 0x{unknown:08x}"),
    };

    Err(SafetyBlockReason::SymlinkOrReparsePoint { detail })
}

/// Sanitized download-origin metadata captured directly from an open file handle/fd:
/// - Windows: handle-relative `:Zone.Identifier:$DATA` ADS (`HostUrl`, `ReferrerUrl`, `ZoneId`)
/// - Linux: `fgetxattr` on `user.xdg.origin.url` and `user.xdg.referrer.url`
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOriginMetadata {
    pub host_url: Option<String>,
    pub referrer_url: Option<String>,
    pub zone_id: Option<u32>,
}

impl DownloadOriginMetadata {
    pub fn is_empty(&self) -> bool {
        self.host_url.is_none() && self.referrer_url.is_none() && self.zone_id.is_none()
    }
}

/// Sanitize a raw download origin URL by stripping NUL/control/BiDi characters,
/// embedded credentials (`user:pass@`), query strings (`?...`), and fragments (`#...`),
/// and capping byte length cleanly on a UTF-8 boundary.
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

    // Strip fragment and query parameters to avoid persisting secret tokens.
    let no_frag = cleaned.split('#').next().unwrap_or(&cleaned);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);

    // Strip any embedded userinfo (`scheme://user:pass@host/...` -> `scheme://host/...`)
    // and cap URL path to at most 3 non-empty segments (AI_PIPELINE.md §164–170 privacy boundary).
    let stripped = if let Some(scheme_end) = no_query.find("://") {
        let scheme = &no_query[..scheme_end + 3];
        let rest = &no_query[scheme_end + 3..];
        let auth_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        let host = match authority.rfind('@') {
            Some(at_idx) => &authority[at_idx + 1..],
            None => authority,
        };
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

/// Parse Windows `Zone.Identifier` INI content (`[ZoneTransfer]` section) into sanitized
/// `DownloadOriginMetadata`.
pub fn parse_zone_identifier_content(content: &str) -> DownloadOriginMetadata {
    let mut meta = DownloadOriginMetadata::default();
    let mut in_zone_transfer = false;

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
                if let Ok(id) = val.parse::<u32>() {
                    meta.zone_id = Some(id);
                }
            } else if key.eq_ignore_ascii_case("HostUrl") {
                meta.host_url = sanitize_origin_url(val);
            } else if key.eq_ignore_ascii_case("ReferrerUrl") {
                meta.referrer_url = sanitize_origin_url(val);
            }
        }
    }

    meta
}

/// OS-native stable file identity verified directly on open file handles/descriptors:
/// - Windows: `(dwVolumeSerialNumber, nFileIndexHigh, nFileIndexLow)` serialized as `<vol>:<hi>:<lo>`
/// - Linux: `(st_dev, st_ino)` serialized as `<dev>:<ino>`
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileIdentity {
    #[cfg(windows)]
    pub volume_serial: u32,
    #[cfg(windows)]
    pub index_high: u32,
    #[cfg(windows)]
    pub index_low: u32,

    #[cfg(not(windows))]
    pub dev: u64,
    #[cfg(not(windows))]
    pub ino: u64,
}

impl FileIdentity {
    pub fn to_db_string(&self) -> String {
        self.to_string()
    }

    pub fn parse(s: &str) -> Result<Self, AppError> {
        Self::from_str(s)
    }
}

impl fmt::Display for FileIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(windows)]
        {
            write!(
                f,
                "{:08x}:{:08x}:{:08x}",
                self.volume_serial, self.index_high, self.index_low
            )
        }
        #[cfg(not(windows))]
        {
            write!(f, "{}:{}", self.dev, self.ino)
        }
    }
}

impl FromStr for FileIdentity {
    type Err = AppError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        #[cfg(windows)]
        {
            let parts: Vec<&str> = s.split(':').collect();
            if parts.len() != 3 {
                return Err(AppError::ValidationError(format!(
                    "invalid Windows FileIdentity '{s}' (expected vol:hi:lo)"
                )));
            }
            let volume_serial = u32::from_str_radix(parts[0], 16).map_err(|_| {
                AppError::ValidationError(format!("invalid volume serial in '{s}'"))
            })?;
            let index_high = u32::from_str_radix(parts[1], 16).map_err(|_| {
                AppError::ValidationError(format!("invalid file index high in '{s}'"))
            })?;
            let index_low = u32::from_str_radix(parts[2], 16).map_err(|_| {
                AppError::ValidationError(format!("invalid file index low in '{s}'"))
            })?;
            Ok(Self {
                volume_serial,
                index_high,
                index_low,
            })
        }
        #[cfg(not(windows))]
        {
            let parts: Vec<&str> = s.split(':').collect();
            if parts.len() != 2 {
                return Err(AppError::ValidationError(format!(
                    "invalid POSIX FileIdentity '{s}' (expected dev:ino)"
                )));
            }
            let dev = parts[0]
                .parse::<u64>()
                .map_err(|_| AppError::ValidationError(format!("invalid dev in '{s}'")))?;
            let ino = parts[1]
                .parse::<u64>()
                .map_err(|_| AppError::ValidationError(format!("invalid ino in '{s}'")))?;
            Ok(Self { dev, ino })
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameOutcome {
    Renamed,
    AlreadyExists,
    CrossDevice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirCreateOutcome {
    Created(FileIdentity),
    AlreadyExists,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveEmptyDirOutcome {
    Removed,
    NotEmpty,
    IdentityMismatch,
    NotDirectoryOrReparse,
    NotFound,
}

#[derive(Debug)]
pub enum ChildProbe {
    Absent,
    RegularFile(PinnedFile),
    Directory { identity: FileIdentity },
    SymlinkOrReparse { detail: String },
    CloudPlaceholderDehydrated,
    OtherNonRegular,
}

/// Result of walking existing directory ancestors from the filesystem/volume root
/// without following symlinks or reparse points.
#[derive(Debug)]
pub enum ExistingPrefix {
    /// Every component of the target directory exists and was pinned as a verified directory.
    Full(PinnedDir),
    /// Some trailing components do not exist yet, and every existing ancestor down to
    /// `deepest_dir` was verified as a non-reparse directory.
    Partial {
        deepest_dir: PinnedDir,
        remaining: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub identity: FileIdentity,
    pub size: u64,
    pub mtime_ns: i64,
    pub is_hidden_or_system: bool,
}

impl FileStat {
    /// Keep the full nanosecond value intact even across JSON/JavaScript.
    pub fn preview_stamp(&self) -> String {
        format!("{}:{}:{}", self.identity, self.size, self.mtime_ns)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireOutcome {
    Retired,
    PreservedNeedsReview { reason: String },
}

/// Two-phase surviving-copy verification callbacks passed into cross-volume retirement (B8):
/// - `verify_full`: runs full BLAKE3 + live identity + directory-entry verification on the
///   surviving published/restored copy BEFORE the retired source's final BLAKE3 re-verification.
/// - `verify_fast`: runs an O(1) stat (identity + size + mtime) + directory-entry check on the
///   surviving copy IMMEDIATELY BEFORE the final unlink/delete syscall AFTER the source's own
///   final BLAKE3 verification completes, eliminating any lengthy window on either side!
pub struct SurvivingCopyChecks<'a> {
    pub verify_full: &'a mut dyn FnMut() -> bool,
    pub verify_fast: &'a mut dyn FnMut() -> bool,
}

impl<'a> SurvivingCopyChecks<'a> {
    pub fn always_ok(f1: &'a mut dyn FnMut() -> bool, f2: &'a mut dyn FnMut() -> bool) -> Self {
        Self {
            verify_full: f1,
            verify_fast: f2,
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub type BeforeRetireRenameHook<'a> = &'a dyn Fn(&Path, &str);
#[cfg(any(test, feature = "test-hooks"))]
pub type AfterRetireVerifyHook<'a> = &'a dyn Fn(&Path);

/// Optional test seams for Linux `0o700` retire protocol regression tests (SAFETY_AND_UNDO.md §7).
/// Hook fields are strictly compiled out of production builds unless `test-hooks` is enabled.
#[derive(Default)]
pub struct LinuxRetireTestSeams<'a> {
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_before_retire_rename: Option<BeforeRetireRenameHook<'a>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_after_verify_before_final_recheck: Option<AfterRetireVerifyHook<'a>>,
    #[cfg(not(any(test, feature = "test-hooks")))]
    _marker: std::marker::PhantomData<&'a ()>,
}

/// Validate a single child filename component (rejects separators, `.`, `..`, empty, NUL).
pub fn validate_single_component(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(AppError::ValidationError(format!(
            "invalid single path component: '{name}'"
        )));
    }
    Ok(())
}

/// Stream-compute full 64-char lowercase hex BLAKE3 from an open `File` handle starting at offset 0.
pub fn blake3_stream_file(file: &mut File) -> Result<(String, u64), AppError> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; IO_BUF_SIZE];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((hasher.finalize().to_hex().to_string(), total))
}

/// Compute the relative normal-component path from `root` to `candidate` (rejecting any `..`
/// or path escaping `root`). Returns `Some(PathBuf::new())` when `candidate == root`.
pub(crate) fn relative_subpath_under(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let strip_verbatim = |p: &Path| -> String {
        let raw = p.to_string_lossy();
        let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        #[cfg(windows)]
        {
            stripped.replace('/', r"\")
        }
        #[cfg(not(windows))]
        {
            stripped
        }
    };

    let root_norm = strip_verbatim(root);
    let cand_norm = strip_verbatim(candidate);

    let mut root_cmp = Vec::new();
    for comp in Path::new(&root_norm).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                #[cfg(windows)]
                root_cmp.push(s.to_ascii_lowercase());
                #[cfg(not(windows))]
                root_cmp.push(s.into_owned());
            }
            Component::RootDir => root_cmp.push("/".to_string()),
            Component::Normal(s) => {
                let st = s.to_string_lossy();
                #[cfg(windows)]
                root_cmp.push(st.to_ascii_lowercase());
                #[cfg(not(windows))]
                root_cmp.push(st.into_owned());
            }
        }
    }

    let mut cand_cmp = Vec::new();
    let mut cand_orig = Vec::new();
    for comp in Path::new(&cand_norm).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                #[cfg(windows)]
                {
                    cand_cmp.push(s.to_ascii_lowercase());
                    cand_orig.push(s.into_owned());
                }
                #[cfg(not(windows))]
                {
                    let owned = s.into_owned();
                    cand_cmp.push(owned.clone());
                    cand_orig.push(owned);
                }
            }
            Component::RootDir => {
                cand_cmp.push("/".to_string());
                cand_orig.push("/".to_string());
            }
            Component::Normal(s) => {
                let st = s.to_string_lossy();
                #[cfg(windows)]
                {
                    cand_cmp.push(st.to_ascii_lowercase());
                    cand_orig.push(st.into_owned());
                }
                #[cfg(not(windows))]
                {
                    let owned = st.into_owned();
                    cand_cmp.push(owned.clone());
                    cand_orig.push(owned);
                }
            }
        }
    }

    if root_cmp.is_empty()
        || cand_cmp.len() < root_cmp.len()
        || cand_cmp[..root_cmp.len()] != root_cmp[..]
    {
        return None;
    }

    let mut rel = PathBuf::new();
    for seg in &cand_orig[root_cmp.len()..] {
        rel.push(seg);
    }
    Some(rel)
}

// ============================================================================
// WINDOWS IMPLEMENTATION (Genuine NT Kernel Handle-Relative NtOpenFile /
// NtCreateFile / NtSetInformationFile — ZERO pathname CreateFileW/MoveFileExW)
// ============================================================================
#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsStr;
    use std::mem::{offset_of, size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr;

    use windows_sys::Win32::Foundation::{
        DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY,
        ERROR_HANDLE_EOF, ERROR_INVALID_FUNCTION, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED,
        GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
        FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FILE_STREAM_INFO, FILE_TRAVERSE, FileAttributeTagInfo, FileBasicInfo,
        FileDispositionInfo, FileDispositionInfoEx, FileStreamInfo, FlushFileBuffers,
        GetFileInformationByHandle, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
        SYNCHRONIZE, SetFileInformationByHandle, VOLUME_NAME_DOS,
    };

    #[allow(clippy::upper_case_acronyms)]
    mod nt {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::HANDLE;

        pub type NTSTATUS = i32;

        pub const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;

        // Create dispositions
        pub const FILE_CREATE: u32 = 0x0000_0002;

        // Create / Open options
        pub const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
        pub const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
        pub const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
        pub const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x0000_4000;
        pub const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

        // FileInformationClass values
        pub const FILE_DIRECTORY_INFORMATION_CLASS: u32 = 1;
        pub const FILE_RENAME_INFORMATION_CLASS: u32 = 10;
        pub const FILE_NAMES_INFORMATION_CLASS: u32 = 12;
        pub const FILE_RENAME_INFORMATION_EX_CLASS: u32 = 65;

        // NTSTATUS codes
        pub const STATUS_NO_MORE_FILES: NTSTATUS = 0x8000_0006_u32 as i32;
        pub const STATUS_INVALID_INFO_CLASS: NTSTATUS = 0xC000_0003_u32 as i32;
        pub const STATUS_INVALID_PARAMETER: NTSTATUS = 0xC000_000D_u32 as i32;
        pub const STATUS_NO_SUCH_FILE: NTSTATUS = 0xC000_000F_u32 as i32;
        pub const STATUS_INVALID_DEVICE_REQUEST: NTSTATUS = 0xC000_0010_u32 as i32;
        pub const STATUS_ACCESS_DENIED: NTSTATUS = 0xC000_0022_u32 as i32;
        pub const STATUS_OBJECT_NAME_NOT_FOUND: NTSTATUS = 0xC000_0034_u32 as i32;
        pub const STATUS_OBJECT_NAME_COLLISION: NTSTATUS = 0xC000_0035_u32 as i32;
        pub const STATUS_OBJECT_PATH_NOT_FOUND: NTSTATUS = 0xC000_003A_u32 as i32;
        pub const STATUS_SHARING_VIOLATION: NTSTATUS = 0xC000_0043_u32 as i32;
        pub const STATUS_FILE_LOCK_CONFLICT: NTSTATUS = 0xC000_0054_u32 as i32;
        pub const STATUS_LOCK_NOT_GRANTED: NTSTATUS = 0xC000_0055_u32 as i32;
        pub const STATUS_FILE_IS_A_DIRECTORY: NTSTATUS = 0xC000_00BA_u32 as i32;
        pub const STATUS_NOT_SUPPORTED: NTSTATUS = 0xC000_00BB_u32 as i32;
        pub const STATUS_NOT_SAME_DEVICE: NTSTATUS = 0xC000_00D4_u32 as i32;
        pub const STATUS_DIRECTORY_NOT_EMPTY: NTSTATUS = 0xC000_0101_u32 as i32;
        pub const STATUS_NOT_A_DIRECTORY: NTSTATUS = 0xC000_0103_u32 as i32;

        #[repr(C)]
        pub struct UNICODE_STRING {
            pub length: u16,
            pub maximum_length: u16,
            pub buffer: *mut u16,
        }

        #[repr(C)]
        pub struct OBJECT_ATTRIBUTES {
            pub length: u32,
            pub root_directory: HANDLE,
            pub object_name: *const UNICODE_STRING,
            pub attributes: u32,
            pub security_descriptor: *mut c_void,
            pub security_quality_of_service: *mut c_void,
        }

        #[repr(C)]
        pub union IO_STATUS_BLOCK_0 {
            pub status: NTSTATUS,
            pub pointer: *mut c_void,
        }

        #[repr(C)]
        pub struct IO_STATUS_BLOCK {
            pub anonymous: IO_STATUS_BLOCK_0,
            pub information: usize,
        }

        #[repr(C)]
        pub struct FILE_RENAME_INFORMATION_EX {
            /// For `FileRenameInformationEx` (class 65): `Flags` (ULONG).
            /// For `FileRenameInformation` (class 10): `ReplaceIfExists` (BOOLEAN in low byte,
            /// followed by 3 padding bytes). Setting `flags = 0` disables replace-if-exists in both.
            pub flags: u32,
            pub root_directory: HANDLE,
            pub file_name_length: u32,
            pub file_name: [u16; 1],
        }

        #[repr(C)]
        pub struct FILE_DIRECTORY_INFORMATION {
            pub next_entry_offset: u32,
            pub file_index: u32,
            pub creation_time: i64,
            pub last_access_time: i64,
            pub last_write_time: i64,
            pub change_time: i64,
            pub end_of_file: i64,
            pub allocation_size: i64,
            pub file_attributes: u32,
            pub file_name_length: u32,
            pub file_name: [u16; 1],
        }

        #[repr(C)]
        pub struct FILE_NAMES_INFORMATION {
            pub next_entry_offset: u32,
            pub file_index: u32,
            pub file_name_length: u32,
            pub file_name: [u16; 1],
        }

        #[link(name = "ntdll")]
        unsafe extern "system" {
            pub fn NtOpenFile(
                file_handle: *mut HANDLE,
                desired_access: u32,
                object_attributes: *const OBJECT_ATTRIBUTES,
                io_status_block: *mut IO_STATUS_BLOCK,
                share_access: u32,
                open_options: u32,
            ) -> NTSTATUS;

            pub fn NtCreateFile(
                file_handle: *mut HANDLE,
                desired_access: u32,
                object_attributes: *const OBJECT_ATTRIBUTES,
                io_status_block: *mut IO_STATUS_BLOCK,
                allocation_size: *const i64,
                file_attributes: u32,
                share_access: u32,
                create_disposition: u32,
                create_options: u32,
                ea_buffer: *mut c_void,
                ea_length: u32,
            ) -> NTSTATUS;

            pub fn NtSetInformationFile(
                file_handle: HANDLE,
                io_status_block: *mut IO_STATUS_BLOCK,
                file_information: *const c_void,
                length: u32,
                file_information_class: u32,
            ) -> NTSTATUS;

            pub fn NtQueryDirectoryFile(
                file_handle: HANDLE,
                event: HANDLE,
                apc_routine: *mut c_void,
                apc_context: *mut c_void,
                io_status_block: *mut IO_STATUS_BLOCK,
                file_information: *mut c_void,
                length: u32,
                file_information_class: u32,
                return_single_entry: u8,
                file_name: *const UNICODE_STRING,
                restart_scan: u8,
            ) -> NTSTATUS;

            pub fn RtlNtStatusToDosError(status: NTSTATUS) -> u32;
        }
    }

    // Windows epoch (1601-01-01) to Unix epoch (1970-01-01) in 100-ns intervals.
    const WINDOWS_TO_UNIX_EPOCH_100NS: i64 = 116_444_736_000_000_000;

    // Pinned directories MUST strictly omit `FILE_SHARE_DELETE` so validated ancestor and
    // target directories cannot be renamed or substituted while pinned!
    const PINNED_DIR_SHARE_MODE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

    const DIR_TRAVERSE_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const DIR_READ_ACCESS: u32 =
        FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    const DIR_WRITE_ACCESS: u32 = FILE_LIST_DIRECTORY
        | FILE_ADD_FILE
        | FILE_ADD_SUBDIRECTORY
        | FILE_TRAVERSE
        | FILE_READ_ATTRIBUTES
        | SYNCHRONIZE;

    const CURRENT_PROCESS_PSEUDO_HANDLE: HANDLE = -1isize as HANDLE;

    struct WideUnicodeString {
        buf: Vec<u16>,
    }

    impl WideUnicodeString {
        fn new(s: &str) -> Result<Self, AppError> {
            let buf: Vec<u16> = OsStr::new(s).encode_wide().collect();
            let byte_len = buf
                .len()
                .checked_mul(size_of::<u16>())
                .ok_or_else(|| AppError::ValidationError("UTF-16 byte length overflow".into()))?;
            if byte_len > u16::MAX as usize {
                return Err(AppError::ValidationError(
                    "NT path component exceeds UNICODE_STRING byte limit".into(),
                ));
            }
            Ok(Self { buf })
        }

        fn as_unicode_string(&mut self) -> nt::UNICODE_STRING {
            let byte_len = (self.buf.len() * size_of::<u16>()) as u16;
            nt::UNICODE_STRING {
                length: byte_len,
                maximum_length: byte_len,
                buffer: if self.buf.is_empty() {
                    ptr::null_mut()
                } else {
                    self.buf.as_mut_ptr()
                },
            }
        }
    }

    fn nt_status_to_io_error(status: nt::NTSTATUS) -> std::io::Error {
        let dos = unsafe { nt::RtlNtStatusToDosError(status) };
        std::io::Error::from_raw_os_error(dos as i32)
    }

    fn nt_open_file_raw(
        root_dir: HANDLE,
        object_name: &str,
        desired_access: u32,
        share_access: u32,
        open_options: u32,
    ) -> Result<OwnedHandle, nt::NTSTATUS> {
        let mut wide =
            WideUnicodeString::new(object_name).map_err(|_| nt::STATUS_INVALID_PARAMETER)?;
        let us = wide.as_unicode_string();
        let oa = nt::OBJECT_ATTRIBUTES {
            length: size_of::<nt::OBJECT_ATTRIBUTES>() as u32,
            root_directory: root_dir,
            object_name: &us,
            attributes: nt::OBJ_CASE_INSENSITIVE,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        };
        let mut iosb: nt::IO_STATUS_BLOCK = unsafe { zeroed() };
        let mut raw_handle: HANDLE = ptr::null_mut();

        let status = unsafe {
            nt::NtOpenFile(
                &mut raw_handle,
                desired_access,
                &oa,
                &mut iosb,
                share_access,
                open_options,
            )
        };
        if status < 0 {
            return Err(status);
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(raw_handle as RawHandle) })
    }

    #[allow(clippy::too_many_arguments)]
    fn nt_create_file_raw(
        root_dir: HANDLE,
        object_name: &str,
        desired_access: u32,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
    ) -> Result<OwnedHandle, nt::NTSTATUS> {
        let mut wide =
            WideUnicodeString::new(object_name).map_err(|_| nt::STATUS_INVALID_PARAMETER)?;
        let us = wide.as_unicode_string();
        let oa = nt::OBJECT_ATTRIBUTES {
            length: size_of::<nt::OBJECT_ATTRIBUTES>() as u32,
            root_directory: root_dir,
            object_name: &us,
            attributes: nt::OBJ_CASE_INSENSITIVE,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        };
        let mut iosb: nt::IO_STATUS_BLOCK = unsafe { zeroed() };
        let mut raw_handle: HANDLE = ptr::null_mut();

        let status = unsafe {
            nt::NtCreateFile(
                &mut raw_handle,
                desired_access,
                &oa,
                &mut iosb,
                ptr::null(),
                file_attributes,
                share_access,
                create_disposition,
                create_options,
                ptr::null_mut(),
                0,
            )
        };
        if status < 0 {
            return Err(status);
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(raw_handle as RawHandle) })
    }

    fn duplicate_owned_handle(handle: RawHandle) -> Result<OwnedHandle, AppError> {
        let mut dup: HANDLE = ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                CURRENT_PROCESS_PSEUDO_HANDLE,
                handle as HANDLE,
                CURRENT_PROCESS_PSEUDO_HANDLE,
                &mut dup,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(dup as RawHandle) })
    }

    fn filetime_to_unix_ns(low: u32, high: u32) -> i64 {
        let ticks = ((high as u64) << 32) | (low as u64);
        let unix_100ns = (ticks as i64).saturating_sub(WINDOWS_TO_UNIX_EPOCH_100NS);
        unix_100ns.saturating_mul(100)
    }

    fn query_by_handle_info(handle: RawHandle) -> Result<BY_HANDLE_FILE_INFORMATION, AppError> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
        let ok = unsafe { GetFileInformationByHandle(handle as HANDLE, &mut info) };
        if ok == 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(info)
    }

    fn query_reparse_tag(handle: RawHandle) -> Result<FILE_ATTRIBUTE_TAG_INFO, AppError> {
        let mut tag_info: FILE_ATTRIBUTE_TAG_INFO = unsafe { zeroed() };
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle as HANDLE,
                FileAttributeTagInfo,
                (&mut tag_info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(tag_info)
    }

    fn identity_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileIdentity {
        FileIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            index_high: info.nFileIndexHigh,
            index_low: info.nFileIndexLow,
        }
    }

    fn stat_from_info(info: &BY_HANDLE_FILE_INFORMATION) -> FileStat {
        let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
        let mtime_ns = filetime_to_unix_ns(
            info.ftLastWriteTime.dwLowDateTime,
            info.ftLastWriteTime.dwHighDateTime,
        );
        let is_hidden_or_system =
            (info.dwFileAttributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0;
        FileStat {
            identity: identity_from_info(info),
            size,
            mtime_ns,
            is_hidden_or_system,
        }
    }

    fn check_handle_reparse(
        handle: RawHandle,
        info: &BY_HANDLE_FILE_INFORMATION,
        path: &Path,
        allow_hydrated_cloud: bool,
    ) -> Result<(), AppError> {
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            let tag_info = query_reparse_tag(handle)?;
            if let Err(reason) = classify_reparse_tag(
                tag_info.ReparseTag,
                tag_info.FileAttributes,
                allow_hydrated_cloud,
            ) {
                return Err(AppError::PathProtected {
                    path: path.to_string_lossy().into_owned(),
                    reason,
                });
            }
        }
        Ok(())
    }

    /// Parse an absolute Windows path into `(nt_volume_root, display_root, normal_components)`.
    /// Rejects relative paths, drive-relative paths (`C:foo`), and any `..` component fail-closed.
    fn parse_windows_volume_and_components(
        path: &Path,
    ) -> Result<(String, PathBuf, Vec<String>), AppError> {
        let raw = path.to_str().ok_or_else(|| AppError::PathProtected {
            path: path.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::InvalidUtf8Filename,
        })?;

        let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.to_string()
        };
        let norm = stripped.replace('/', r"\");

        let (nt_root, display_root, rest) = if let Some(unc) = norm.strip_prefix(r"\\") {
            let mut parts = unc.split('\\').filter(|s| !s.is_empty());
            let Some(server) = parts.next() else {
                return Err(AppError::PathProtected {
                    path: raw.to_string(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            };
            let Some(share) = parts.next() else {
                return Err(AppError::PathProtected {
                    path: raw.to_string(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            };
            let rem: Vec<&str> = parts.collect();
            (
                format!(r"\??\UNC\{server}\{share}\"),
                PathBuf::from(format!(r"\\{server}\{share}\")),
                rem.join(r"\"),
            )
        } else {
            let bytes = norm.as_bytes();
            if bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
            {
                let drive = (bytes[0] as char).to_ascii_uppercase();
                (
                    format!(r"\??\{drive}:\"),
                    PathBuf::from(format!(r"{drive}:\")),
                    norm[3..].to_string(),
                )
            } else {
                return Err(AppError::PathProtected {
                    path: raw.to_string(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            }
        };

        let mut comps = Vec::new();
        for seg in rest.split('\\') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(AppError::PathProtected {
                    path: raw.to_string(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            }
            validate_single_component(seg)?;
            comps.push(seg.to_string());
        }

        Ok((nt_root, display_root, comps))
    }

    fn nt_open_dir_component(
        parent_handle: HANDLE,
        object_name: &str,
        full_path: &Path,
        is_final: bool,
        allow_hydrated_cloud: bool,
    ) -> Result<(OwnedHandle, BY_HANDLE_FILE_INFORMATION), AppError> {
        let open_opts = nt::FILE_OPEN_FOR_BACKUP_INTENT
            | nt::FILE_OPEN_REPARSE_POINT
            | nt::FILE_SYNCHRONOUS_IO_NONALERT;

        let handle_res = if is_final {
            nt_open_file_raw(
                parent_handle,
                object_name,
                DIR_WRITE_ACCESS,
                PINNED_DIR_SHARE_MODE,
                open_opts,
            )
            .or_else(|status| {
                if status == nt::STATUS_ACCESS_DENIED {
                    nt_open_file_raw(
                        parent_handle,
                        object_name,
                        DIR_READ_ACCESS,
                        PINNED_DIR_SHARE_MODE,
                        open_opts,
                    )
                } else {
                    Err(status)
                }
            })
        } else {
            nt_open_file_raw(
                parent_handle,
                object_name,
                DIR_READ_ACCESS,
                PINNED_DIR_SHARE_MODE,
                open_opts,
            )
            .or_else(|status| {
                if status == nt::STATUS_ACCESS_DENIED {
                    nt_open_file_raw(
                        parent_handle,
                        object_name,
                        DIR_TRAVERSE_ACCESS,
                        PINNED_DIR_SHARE_MODE,
                        open_opts,
                    )
                } else {
                    Err(status)
                }
            })
        };

        let handle = match handle_res {
            Ok(h) => h,
            Err(nt::STATUS_OBJECT_NAME_NOT_FOUND | nt::STATUS_OBJECT_PATH_NOT_FOUND) => {
                return Err(AppError::FileNotFound(full_path.display().to_string()));
            }
            Err(
                nt::STATUS_SHARING_VIOLATION
                | nt::STATUS_FILE_LOCK_CONFLICT
                | nt::STATUS_LOCK_NOT_GRANTED,
            ) => {
                return Err(AppError::FileLocked(full_path.display().to_string()));
            }
            Err(nt::STATUS_NOT_A_DIRECTORY) => {
                return Err(AppError::PathProtected {
                    path: full_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::NotRegularFile,
                });
            }
            Err(nt::STATUS_ACCESS_DENIED) => {
                // Probe with FILE_READ_ATTRIBUTES only so reparse points with restrictive DACLs
                // still report SymlinkOrReparsePoint instead of a generic I/O error.
                if let Ok(attr_h) = nt_open_file_raw(
                    parent_handle,
                    object_name,
                    FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    PINNED_DIR_SHARE_MODE,
                    open_opts,
                ) && let Ok(info) = query_by_handle_info(attr_h.as_raw_handle())
                {
                    check_handle_reparse(
                        attr_h.as_raw_handle(),
                        &info,
                        full_path,
                        allow_hydrated_cloud,
                    )?;
                }
                return Err(AppError::Io(nt_status_to_io_error(
                    nt::STATUS_ACCESS_DENIED,
                )));
            }
            Err(status) => {
                return Err(AppError::Io(nt_status_to_io_error(status)));
            }
        };

        let info = query_by_handle_info(handle.as_raw_handle())?;
        check_handle_reparse(
            handle.as_raw_handle(),
            &info,
            full_path,
            allow_hydrated_cloud,
        )?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(AppError::PathProtected {
                path: full_path.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::NotRegularFile,
            });
        }

        Ok((handle, info))
    }

    fn final_path_from_handle(handle: RawHandle) -> Result<PathBuf, AppError> {
        let mut buf = vec![0u16; 512];
        loop {
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    handle as HANDLE,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    VOLUME_NAME_DOS,
                )
            };
            if len == 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            if (len as usize) < buf.len() {
                let raw = String::from_utf16_lossy(&buf[..len as usize]);
                let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
                    format!(r"\\{rest}")
                } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
                    rest.to_string()
                } else {
                    raw
                };
                return Ok(PathBuf::from(stripped));
            }
            buf.resize(len as usize + 1, 0);
        }
    }

    fn list_dir_handle_entries(handle: RawHandle) -> Result<Vec<(String, bool)>, AppError> {
        let dup = duplicate_owned_handle(handle)?;
        let mut storage = vec![0u64; 1024]; // 8192 bytes, 8-byte aligned
        let mut restart_scan: u8 = 1;
        let mut entries = Vec::new();

        loop {
            let mut iosb: nt::IO_STATUS_BLOCK = unsafe { zeroed() };
            let status = unsafe {
                nt::NtQueryDirectoryFile(
                    dup.as_raw_handle() as HANDLE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut iosb,
                    storage.as_mut_ptr().cast(),
                    (storage.len() * size_of::<u64>()) as u32,
                    nt::FILE_DIRECTORY_INFORMATION_CLASS,
                    0, // ReturnSingleEntry = FALSE
                    ptr::null(),
                    restart_scan,
                )
            };
            restart_scan = 0;

            if status == nt::STATUS_NO_MORE_FILES || status == nt::STATUS_NO_SUCH_FILE {
                return Ok(entries);
            }
            if status < 0 {
                return Err(AppError::Io(nt_status_to_io_error(status)));
            }

            let base_ptr = storage.as_ptr().cast::<u8>();
            let buf_bytes = storage.len() * size_of::<u64>();
            let mut offset = 0usize;

            loop {
                let entry_ptr = unsafe {
                    base_ptr
                        .add(offset)
                        .cast::<nt::FILE_DIRECTORY_INFORMATION>()
                };
                let entry = unsafe { &*entry_ptr };
                let name_bytes = entry.file_name_length as usize;
                let name_units = name_bytes / size_of::<u16>();
                let name_ptr = unsafe {
                    base_ptr
                        .add(offset + offset_of!(nt::FILE_DIRECTORY_INFORMATION, file_name))
                        .cast::<u16>()
                };
                let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_units) };
                let is_dot = slice == [b'.' as u16];
                let is_dotdot = slice == [b'.' as u16, b'.' as u16];
                if !is_dot
                    && !is_dotdot
                    && let Ok(name) = String::from_utf16(slice)
                {
                    let is_dir = (entry.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    entries.push((name, is_dir));
                }

                if entry.next_entry_offset == 0 {
                    break;
                }
                offset = offset.saturating_add(entry.next_entry_offset as usize);
                if offset >= buf_bytes {
                    break;
                }
            }
        }
    }

    fn is_dir_handle_empty(handle: RawHandle) -> Result<bool, AppError> {
        let mut storage = vec![0u64; 512]; // 4096 bytes, 8-byte aligned
        let mut restart_scan: u8 = 1;

        loop {
            let mut iosb: nt::IO_STATUS_BLOCK = unsafe { zeroed() };
            let status = unsafe {
                nt::NtQueryDirectoryFile(
                    handle as HANDLE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut iosb,
                    storage.as_mut_ptr().cast(),
                    (storage.len() * size_of::<u64>()) as u32,
                    nt::FILE_NAMES_INFORMATION_CLASS,
                    0, // ReturnSingleEntry = FALSE
                    ptr::null(),
                    restart_scan,
                )
            };
            restart_scan = 0;

            if status == nt::STATUS_NO_MORE_FILES || status == nt::STATUS_NO_SUCH_FILE {
                return Ok(true);
            }
            if status < 0 {
                return Err(AppError::Io(nt_status_to_io_error(status)));
            }

            let base_ptr = storage.as_ptr().cast::<u8>();
            let buf_bytes = storage.len() * size_of::<u64>();
            let mut offset = 0usize;

            loop {
                let entry_ptr =
                    unsafe { base_ptr.add(offset).cast::<nt::FILE_NAMES_INFORMATION>() };
                let entry = unsafe { &*entry_ptr };
                let name_bytes = entry.file_name_length as usize;
                let name_units = name_bytes / size_of::<u16>();
                let name_ptr = unsafe {
                    base_ptr
                        .add(offset + offset_of!(nt::FILE_NAMES_INFORMATION, file_name))
                        .cast::<u16>()
                };
                let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_units) };
                let is_dot = slice == [b'.' as u16];
                let is_dotdot = slice == [b'.' as u16, b'.' as u16];
                if !is_dot && !is_dotdot {
                    return Ok(false);
                }

                if entry.next_entry_offset == 0 {
                    break;
                }
                offset = offset.saturating_add(entry.next_entry_offset as usize);
                if offset >= buf_bytes {
                    break;
                }
            }
        }
    }

    fn delete_handle_disposition(handle: RawHandle) -> Result<(), AppError> {
        let mut disp_ex = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
        };
        let ok = unsafe {
            SetFileInformationByHandle(
                handle as HANDLE,
                FileDispositionInfoEx,
                (&mut disp_ex as *mut FILE_DISPOSITION_INFO_EX).cast(),
                size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
            )
        };
        if ok != 0 {
            return Ok(());
        }

        let code = unsafe { GetLastError() };
        if code == ERROR_INVALID_FUNCTION || code == ERROR_NOT_SUPPORTED {
            let mut disp = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            let fallback_ok = unsafe {
                SetFileInformationByHandle(
                    handle as HANDLE,
                    FileDispositionInfo,
                    (&mut disp as *mut FILE_DISPOSITION_INFO).cast(),
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            };
            if fallback_ok == 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            return Ok(());
        }

        Err(AppError::Io(std::io::Error::from_raw_os_error(code as i32)))
    }

    #[derive(Debug)]
    pub struct PinnedDir {
        handle: OwnedHandle,
        path: PathBuf,
        identity: FileIdentity,
    }

    impl PinnedDir {
        /// Pin a directory handle by walking strictly component-by-component from the volume
        /// root (`\??\C:\` or `\??\UNC\server\share\`) via kernel handle-relative `NtOpenFile`
        /// with `FILE_OPEN_REPARSE_POINT` and `FILE_SHARE_READ | FILE_SHARE_WRITE` ONLY
        /// (omitting `FILE_SHARE_DELETE`), failing closed on ANY intermediate or leaf reparse
        /// point or non-directory.
        pub fn open_root(path: &Path, allow_hydrated_cloud: bool) -> Result<Self, AppError> {
            match Self::verify_existing_ancestors(path, allow_hydrated_cloud)? {
                ExistingPrefix::Full(dir) => Ok(dir),
                ExistingPrefix::Partial { .. } => {
                    Err(AppError::FileNotFound(path.display().to_string()))
                }
            }
        }

        /// Semantic entrypoint for pinning a validated watched or authorized target root.
        pub fn open_trusted_root(
            path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            Self::open_root(path, allow_hydrated_cloud)
        }

        /// Walk from volume root component-by-component via handle-relative `NtOpenFile` with
        /// `FILE_OPEN_REPARSE_POINT` until either the entire directory path is pinned (`Full`)
        /// or a trailing component does not yet exist (`Partial`). Fails closed on any reparse
        /// point, broken reparse point, non-directory ancestor, or unexpected OS error.
        pub fn verify_existing_ancestors(
            path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<ExistingPrefix, AppError> {
            let (prefix, _ancestors) =
                Self::verify_existing_ancestors_with_chain(path, allow_hydrated_cloud)?;
            Ok(prefix)
        }

        /// Walk from volume root component-by-component via handle-relative `NtOpenFile` with
        /// `FILE_OPEN_REPARSE_POINT`, returning BOTH the deepest verified prefix AND the full
        /// open ancestor `PinnedDir` chain (from volume root down to the parent of the deepest
        /// directory) so `FileSafety` can inspect code-project markers strictly on pinned handles
        /// with zero pathname `fs::read_dir` calls (B2, B6).
        pub fn verify_existing_ancestors_with_chain(
            path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<(ExistingPrefix, Vec<Self>), AppError> {
            let (nt_root, display_root, comps) = parse_windows_volume_and_components(path)?;

            let (mut cur_handle, mut cur_info) = nt_open_dir_component(
                ptr::null_mut(),
                &nt_root,
                &display_root,
                comps.is_empty(),
                allow_hydrated_cloud,
            )?;
            let mut cur_path = display_root;
            let mut ancestors: Vec<Self> = Vec::with_capacity(comps.len());

            for (idx, seg) in comps.iter().enumerate() {
                let is_final = idx + 1 == comps.len();
                let next_path = cur_path.join(seg);
                match nt_open_dir_component(
                    cur_handle.as_raw_handle() as HANDLE,
                    seg,
                    &next_path,
                    is_final,
                    allow_hydrated_cloud,
                ) {
                    Ok((next_h, next_info)) => {
                        let prev = Self {
                            handle: cur_handle,
                            path: cur_path,
                            identity: identity_from_info(&cur_info),
                        };
                        ancestors.push(prev);
                        cur_handle = next_h;
                        cur_info = next_info;
                        cur_path = next_path;
                    }
                    Err(AppError::FileNotFound(_)) => {
                        let deepest = Self {
                            handle: cur_handle,
                            path: cur_path,
                            identity: identity_from_info(&cur_info),
                        };
                        return Ok((
                            ExistingPrefix::Partial {
                                deepest_dir: deepest,
                                remaining: comps[idx..].to_vec(),
                            },
                            ancestors,
                        ));
                    }
                    Err(err) => return Err(err),
                }
            }

            Ok((
                ExistingPrefix::Full(Self {
                    handle: cur_handle,
                    path: path.to_path_buf(),
                    identity: identity_from_info(&cur_info),
                }),
                ancestors,
            ))
        }

        /// Resolve the canonical Win32 DOS path of this pinned directory handle via
        /// `GetFinalPathNameByHandleW` (expanding 8.3 short aliases such as `C:\PROGRA~1` and
        /// `SUBST` drive aliases without pathname resolution, B6).
        pub fn final_path(&self) -> Result<PathBuf, AppError> {
            final_path_from_handle(self.handle.as_raw_handle())
        }

        /// List direct child entries `(name, is_dir)` strictly via `NtQueryDirectoryFile` on this
        /// pinned directory handle (ZERO pathname `fs::read_dir`, B2/B6).
        pub fn list_entries(&self) -> Result<Vec<(String, bool)>, AppError> {
            list_dir_handle_entries(self.handle.as_raw_handle())
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn identity(&self) -> &FileIdentity {
            &self.identity
        }

        pub fn live_identity(&self) -> Result<FileIdentity, AppError> {
            let info = query_by_handle_info(self.handle.as_raw_handle())?;
            Ok(identity_from_info(&info))
        }

        pub fn is_hidden_or_system(&self) -> Result<bool, AppError> {
            let info = query_by_handle_info(self.handle.as_raw_handle())?;
            Ok((info.dwFileAttributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0)
        }

        pub(crate) fn as_raw_handle(&self) -> RawHandle {
            self.handle.as_raw_handle()
        }

        /// Walk strictly component-by-component beneath `self` via kernel handle-relative
        /// `NtOpenFile(RootDirectory = cur_handle, ObjectName = seg)` with `FILE_OPEN_REPARSE_POINT`
        /// and `FILE_SHARE_READ | FILE_SHARE_WRITE` ONLY (omitting `FILE_SHARE_DELETE`).
        /// NEVER reconstructs an absolute pathname!
        pub fn open_descendant_dir(
            &self,
            rel: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            let mut segments = Vec::new();
            for comp in rel.components() {
                match comp {
                    Component::CurDir => continue,
                    Component::Normal(seg) => {
                        let seg_str = seg.to_str().ok_or_else(|| AppError::PathProtected {
                            path: rel.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::InvalidUtf8Filename,
                        })?;
                        validate_single_component(seg_str)?;
                        segments.push(seg_str.to_string());
                    }
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(AppError::PathProtected {
                            path: rel.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                        });
                    }
                }
            }

            if segments.is_empty() {
                let dup = duplicate_owned_handle(self.handle.as_raw_handle())?;
                let info = query_by_handle_info(dup.as_raw_handle())?;
                return Ok(Self {
                    handle: dup,
                    path: self.path.clone(),
                    identity: identity_from_info(&info),
                });
            }

            let mut cur_raw = self.handle.as_raw_handle() as HANDLE;
            let mut owned_cur: Option<OwnedHandle> = None;
            let mut cur_path = self.path.clone();
            let mut last_info: Option<BY_HANDLE_FILE_INFORMATION> = None;

            for (idx, seg) in segments.iter().enumerate() {
                let is_final = idx + 1 == segments.len();
                let next_path = cur_path.join(seg);
                let (next_h, next_info) = nt_open_dir_component(
                    cur_raw,
                    seg,
                    &next_path,
                    is_final,
                    allow_hydrated_cloud,
                )?;
                cur_raw = next_h.as_raw_handle() as HANDLE;
                owned_cur = Some(next_h);
                cur_path = next_path;
                last_info = Some(next_info);
            }

            let handle = owned_cur.ok_or_else(|| {
                AppError::Internal("descendant traversal yielded no handle".into())
            })?;
            let info = last_info
                .ok_or_else(|| AppError::Internal("descendant traversal yielded no info".into()))?;
            Ok(Self {
                handle,
                path: cur_path,
                identity: identity_from_info(&info),
            })
        }

        /// Backwards-compatible alias for `open_descendant_dir`.
        pub fn open_relative_dir(
            &self,
            rel: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            self.open_descendant_dir(rel, allow_hydrated_cloud)
        }

        /// Resolve `target_path`'s parent directory strictly beneath a pinned `root_dir`,
        /// returning `(pinned_parent, leaf_name)`.
        pub fn open_parent_under_root(
            root_dir: &PinnedDir,
            target_path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<(Self, String), AppError> {
            let parent = target_path.parent().ok_or_else(|| {
                AppError::ValidationError(format!(
                    "target path has no parent directory: {}",
                    target_path.display()
                ))
            })?;
            let leaf_name = target_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| AppError::PathProtected {
                    path: target_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::InvalidUtf8Filename,
                })?;
            validate_single_component(leaf_name)?;

            let Some(rel_parent) = relative_subpath_under(root_dir.path(), parent) else {
                return Err(AppError::PathProtected {
                    path: target_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            };

            let pinned_parent = root_dir.open_descendant_dir(&rel_parent, allow_hydrated_cloud)?;
            Ok((pinned_parent, leaf_name.to_string()))
        }

        /// Probe a direct child entry strictly via handle-relative `NtOpenFile` with
        /// `FILE_OPEN_REPARSE_POINT`.
        pub fn probe_child(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<ChildProbe, AppError> {
            validate_single_component(name)?;
            let child_path = self.path.join(name);
            let open_opts = nt::FILE_OPEN_FOR_BACKUP_INTENT
                | nt::FILE_OPEN_REPARSE_POINT
                | nt::FILE_SYNCHRONOUS_IO_NONALERT;

            let open_res = nt_open_file_raw(
                self.handle.as_raw_handle() as HANDLE,
                name,
                GENERIC_READ | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                open_opts,
            );

            let owned = match open_res {
                Ok(h) => h,
                Err(nt::STATUS_OBJECT_NAME_NOT_FOUND | nt::STATUS_OBJECT_PATH_NOT_FOUND) => {
                    return Ok(ChildProbe::Absent);
                }
                Err(
                    nt::STATUS_SHARING_VIOLATION
                    | nt::STATUS_FILE_LOCK_CONFLICT
                    | nt::STATUS_LOCK_NOT_GRANTED,
                ) => {
                    return Err(AppError::FileLocked(child_path.display().to_string()));
                }
                Err(status) => {
                    // Opening a directory or restricted reparse point with GENERIC_READ may fail;
                    // retry strictly handle-relative with FILE_READ_ATTRIBUTES only.
                    let attr_handle = match nt_open_file_raw(
                        self.handle.as_raw_handle() as HANDLE,
                        name,
                        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                        open_opts,
                    ) {
                        Ok(h) => h,
                        Err(_) => return Err(AppError::Io(nt_status_to_io_error(status))),
                    };

                    let info = query_by_handle_info(attr_handle.as_raw_handle())?;
                    if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                        let tag_info = query_reparse_tag(attr_handle.as_raw_handle())?;
                        return match classify_reparse_tag(
                            tag_info.ReparseTag,
                            tag_info.FileAttributes,
                            allow_hydrated_cloud,
                        ) {
                            Ok(()) => Ok(ChildProbe::OtherNonRegular),
                            Err(SafetyBlockReason::CloudPlaceholderDehydrated) => {
                                Ok(ChildProbe::CloudPlaceholderDehydrated)
                            }
                            Err(SafetyBlockReason::SymlinkOrReparsePoint { detail }) => {
                                Ok(ChildProbe::SymlinkOrReparse { detail })
                            }
                            Err(_) => Ok(ChildProbe::OtherNonRegular),
                        };
                    }
                    if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                        return Ok(ChildProbe::Directory {
                            identity: identity_from_info(&info),
                        });
                    }
                    return Err(AppError::Io(nt_status_to_io_error(status)));
                }
            };

            let info = query_by_handle_info(owned.as_raw_handle())?;
            if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                let tag_info = query_reparse_tag(owned.as_raw_handle())?;
                match classify_reparse_tag(
                    tag_info.ReparseTag,
                    tag_info.FileAttributes,
                    allow_hydrated_cloud,
                ) {
                    Ok(()) => {}
                    Err(SafetyBlockReason::CloudPlaceholderDehydrated) => {
                        return Ok(ChildProbe::CloudPlaceholderDehydrated);
                    }
                    Err(SafetyBlockReason::SymlinkOrReparsePoint { detail }) => {
                        return Ok(ChildProbe::SymlinkOrReparse { detail });
                    }
                    Err(_) => return Ok(ChildProbe::OtherNonRegular),
                }
            }

            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Ok(ChildProbe::Directory {
                    identity: identity_from_info(&info),
                });
            }

            let stat = stat_from_info(&info);
            Ok(ChildProbe::RegularFile(PinnedFile {
                file: File::from(owned),
                path: child_path,
                identity: stat.identity,
            }))
        }

        /// Open a regular file read-only strictly handle-relative via `NtOpenFile` with
        /// `FILE_OPEN_REPARSE_POINT`.
        pub fn open_file_read(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            match self.probe_child(name, allow_hydrated_cloud)? {
                ChildProbe::RegularFile(f) => Ok(f),
                ChildProbe::Absent => Err(AppError::FileNotFound(
                    self.path.join(name).display().to_string(),
                )),
                ChildProbe::SymlinkOrReparse { detail } => Err(AppError::PathProtected {
                    path: self.path.join(name).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                }),
                ChildProbe::CloudPlaceholderDehydrated => Err(AppError::PathProtected {
                    path: self.path.join(name).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::CloudPlaceholderDehydrated,
                }),
                ChildProbe::Directory { .. } | ChildProbe::OtherNonRegular => {
                    Err(AppError::PathProtected {
                        path: self.path.join(name).to_string_lossy().into_owned(),
                        reason: SafetyBlockReason::NotRegularFile,
                    })
                }
            }
        }

        /// Open a regular file read-only strictly handle-relative with `FILE_SHARE_READ` ONLY
        /// (omitting write & delete sharing so no concurrent app can modify or delete the
        /// published destination while retiring the source during cross-volume moves).
        pub fn open_file_read_locked(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_handle_relative(
                name,
                GENERIC_READ | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                allow_hydrated_cloud,
            )
        }

        /// Open a regular file for atomic handle-based move/retire strictly handle-relative:
        /// `GENERIC_READ | DELETE | SYNCHRONIZE`, `FILE_SHARE_READ` ONLY (omitting write/delete
        /// sharing!), `FILE_OPEN_REPARSE_POINT`.
        /// Open an attribute-only tracking handle (`FILE_READ_ATTRIBUTES`, full sharing) strictly
        /// handle-relative so OS Recycle Bin (`IFileOperation`) can move the file while FilesMate
        /// verifies the exact tracked file object relocated out of its original location (I3).
        pub fn open_file_tracker(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_handle_relative(
                name,
                FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                allow_hydrated_cloud,
            )
        }

        pub fn open_file_for_move(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_handle_relative(
                name,
                GENERIC_READ | DELETE | SYNCHRONIZE,
                FILE_SHARE_READ,
                allow_hydrated_cloud,
            )
        }

        #[cfg(any(test, feature = "test-hooks"))]
        pub fn open_file_for_move_with_weak_share_for_test(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_handle_relative(
                name,
                GENERIC_READ | DELETE | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                allow_hydrated_cloud,
            )
        }

        fn open_file_handle_relative(
            &self,
            name: &str,
            desired_access: u32,
            share_mode: u32,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            validate_single_component(name)?;
            let child_path = self.path.join(name);
            let open_opts = nt::FILE_OPEN_REPARSE_POINT | nt::FILE_SYNCHRONOUS_IO_NONALERT;

            let owned = match nt_open_file_raw(
                self.handle.as_raw_handle() as HANDLE,
                name,
                desired_access,
                share_mode,
                open_opts,
            ) {
                Ok(h) => h,
                Err(nt::STATUS_OBJECT_NAME_NOT_FOUND | nt::STATUS_OBJECT_PATH_NOT_FOUND) => {
                    return Err(AppError::FileNotFound(child_path.display().to_string()));
                }
                Err(
                    nt::STATUS_SHARING_VIOLATION
                    | nt::STATUS_FILE_LOCK_CONFLICT
                    | nt::STATUS_LOCK_NOT_GRANTED,
                ) => {
                    return Err(AppError::FileLocked(child_path.display().to_string()));
                }
                Err(nt::STATUS_FILE_IS_A_DIRECTORY) => {
                    return Err(AppError::PathProtected {
                        path: child_path.to_string_lossy().into_owned(),
                        reason: SafetyBlockReason::NotRegularFile,
                    });
                }
                Err(status) => {
                    return Err(AppError::Io(nt_status_to_io_error(status)));
                }
            };

            let info = query_by_handle_info(owned.as_raw_handle())?;
            check_handle_reparse(
                owned.as_raw_handle(),
                &info,
                &child_path,
                allow_hydrated_cloud,
            )?;
            if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return Err(AppError::PathProtected {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::NotRegularFile,
                });
            }

            let identity = identity_from_info(&info);
            Ok(PinnedFile {
                file: File::from(owned),
                path: child_path,
                identity,
            })
        }

        /// Create a brand-new exclusive staging file strictly handle-relative via `NtCreateFile`
        /// (`FILE_CREATE`, `GENERIC_READ | GENERIC_WRITE | DELETE | SYNCHRONIZE`, share mode 0,
        /// `FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT`).
        pub fn create_staging_file(&self, name: &str) -> Result<PinnedFile, AppError> {
            validate_single_component(name)?;
            let child_path = self.path.join(name);
            let owned = nt_create_file_raw(
                self.handle.as_raw_handle() as HANDLE,
                name,
                GENERIC_READ | GENERIC_WRITE | DELETE | SYNCHRONIZE,
                FILE_ATTRIBUTE_NORMAL,
                0,
                nt::FILE_CREATE,
                nt::FILE_NON_DIRECTORY_FILE
                    | nt::FILE_OPEN_REPARSE_POINT
                    | nt::FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(|status| AppError::Io(nt_status_to_io_error(status)))?;

            let info = query_by_handle_info(owned.as_raw_handle())?;
            let identity = identity_from_info(&info);
            Ok(PinnedFile {
                file: File::from(owned),
                path: child_path,
                identity,
            })
        }

        /// Create a direct child directory exclusively and strictly handle-relative via
        /// `NtCreateFile(..., FILE_CREATE, FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT)`.
        /// Returns `Created(identity)` directly from the newly created directory handle ONLY when
        /// FilesMate actually created it (never on `STATUS_OBJECT_NAME_COLLISION`).
        pub fn create_dir_exclusive(&self, name: &str) -> Result<DirCreateOutcome, AppError> {
            validate_single_component(name)?;
            let owned = match nt_create_file_raw(
                self.handle.as_raw_handle() as HANDLE,
                name,
                DIR_READ_ACCESS,
                FILE_ATTRIBUTE_DIRECTORY,
                PINNED_DIR_SHARE_MODE,
                nt::FILE_CREATE,
                nt::FILE_DIRECTORY_FILE
                    | nt::FILE_OPEN_REPARSE_POINT
                    | nt::FILE_SYNCHRONOUS_IO_NONALERT,
            ) {
                Ok(h) => h,
                Err(nt::STATUS_OBJECT_NAME_COLLISION) => {
                    return Ok(DirCreateOutcome::AlreadyExists);
                }
                Err(status) => {
                    return Err(AppError::Io(nt_status_to_io_error(status)));
                }
            };

            let info = query_by_handle_info(owned.as_raw_handle()).map_err(|err| {
                AppError::ManualReviewRequired(format!(
                    "directory '{}' was created on disk, but post-create identity query failed: {err}",
                    self.path.join(name).display()
                ))
            })?;
            Ok(DirCreateOutcome::Created(identity_from_info(&info)))
        }

        /// Check whether direct child directory `name` is strictly empty (zero entries, including
        /// hidden) strictly via handle-relative `NtOpenFile` + `NtQueryDirectoryFile`.
        pub fn is_dir_empty(&self, name: &str) -> Result<bool, AppError> {
            validate_single_component(name)?;
            let child = self.open_descendant_dir(Path::new(name), false)?;
            is_dir_handle_empty(child.as_raw_handle())
        }

        /// Remove an empty FilesMate-owned directory strictly handle-relative via
        /// `NtOpenFile(DELETE | FILE_LIST_DIRECTORY)` + identity & emptiness verification +
        /// `SetFileInformationByHandle(FileDispositionInfoEx)`.
        pub fn remove_empty_dir_verified(
            &self,
            name: &str,
            expected_identity: &FileIdentity,
        ) -> Result<RemoveEmptyDirOutcome, AppError> {
            validate_single_component(name)?;
            let open_opts = nt::FILE_OPEN_FOR_BACKUP_INTENT
                | nt::FILE_OPEN_REPARSE_POINT
                | nt::FILE_SYNCHRONOUS_IO_NONALERT;

            let owned = match nt_open_file_raw(
                self.handle.as_raw_handle() as HANDLE,
                name,
                DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                PINNED_DIR_SHARE_MODE,
                open_opts,
            ) {
                Ok(h) => h,
                Err(nt::STATUS_OBJECT_NAME_NOT_FOUND | nt::STATUS_OBJECT_PATH_NOT_FOUND) => {
                    return Ok(RemoveEmptyDirOutcome::NotFound);
                }
                Err(
                    nt::STATUS_SHARING_VIOLATION
                    | nt::STATUS_FILE_LOCK_CONFLICT
                    | nt::STATUS_LOCK_NOT_GRANTED,
                ) => {
                    return Err(AppError::FileLocked(
                        self.path.join(name).display().to_string(),
                    ));
                }
                Err(status) => return Err(AppError::Io(nt_status_to_io_error(status))),
            };

            let info = query_by_handle_info(owned.as_raw_handle())?;
            if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0
            {
                return Ok(RemoveEmptyDirOutcome::NotDirectoryOrReparse);
            }
            if &identity_from_info(&info) != expected_identity {
                return Ok(RemoveEmptyDirOutcome::IdentityMismatch);
            }

            if !is_dir_handle_empty(owned.as_raw_handle())? {
                return Ok(RemoveEmptyDirOutcome::NotEmpty);
            }

            match delete_handle_disposition(owned.as_raw_handle()) {
                Ok(()) => {
                    drop(owned);
                    Ok(RemoveEmptyDirOutcome::Removed)
                }
                Err(AppError::Io(err))
                    if err.raw_os_error() == Some(ERROR_DIR_NOT_EMPTY as i32)
                        || err.raw_os_error()
                            == Some(unsafe {
                                nt::RtlNtStatusToDosError(nt::STATUS_DIRECTORY_NOT_EMPTY)
                            } as i32) =>
                {
                    Ok(RemoveEmptyDirOutcome::NotEmpty)
                }
                Err(err) => Err(err),
            }
        }

        /// Check whether `name` currently exists as a regular file matching `expected_identity`.
        pub(crate) fn verify_child_file_identity(
            &self,
            name: &str,
            expected_identity: &FileIdentity,
        ) -> Result<bool, AppError> {
            match self.probe_child(name, true)? {
                ChildProbe::RegularFile(f) => Ok(f.live_identity()? == *expected_identity),
                _ => Ok(false),
            }
        }

        /// Flush directory metadata buffers (NTFS returns `ERROR_ACCESS_DENIED` on non-elevated
        /// directory `FlushFileBuffers`; NTFS metadata journaling handles directory commits atomically).
        pub fn fsync(&self) -> Result<(), AppError> {
            let ok = unsafe { FlushFileBuffers(self.handle.as_raw_handle() as HANDLE) };
            if ok == 0 {
                let code = unsafe { GetLastError() };
                if code == ERROR_ACCESS_DENIED || code == ERROR_INVALID_FUNCTION {
                    return Ok(());
                }
                return Err(AppError::Io(std::io::Error::from_raw_os_error(code as i32)));
            }
            Ok(())
        }
    }

    #[derive(Debug)]
    pub struct PinnedFile {
        file: File,
        path: PathBuf,
        identity: FileIdentity,
    }

    impl PinnedFile {
        pub(crate) fn stream(&mut self) -> &mut File {
            &mut self.file
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn cached_identity(&self) -> &FileIdentity {
            &self.identity
        }

        pub fn live_stat(&self) -> Result<FileStat, AppError> {
            let info = query_by_handle_info(self.file.as_raw_handle())?;
            Ok(stat_from_info(&info))
        }

        pub fn live_identity(&self) -> Result<FileIdentity, AppError> {
            Ok(self.live_stat()?.identity)
        }

        /// Resolve the current canonical Win32 path of this open file handle via
        /// `GetFinalPathNameByHandleW` (used by `trash.rs` to verify the tracked file moved).
        pub fn final_path(&self) -> Result<PathBuf, AppError> {
            final_path_from_handle(self.file.as_raw_handle())
        }

        /// Stream-compute full lowercase 64-hex BLAKE3 from offset 0 while re-verifying handle identity.
        pub fn compute_blake3(&mut self) -> Result<(String, u64), AppError> {
            let before = self.live_identity()?;
            if before != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "file handle identity changed before hashing".into(),
                ));
            }
            let (hex, bytes) = blake3_stream_file(&mut self.file)?;
            let after = self.live_identity()?;
            if after != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "file handle identity changed during hashing".into(),
                ));
            }
            Ok((hex, bytes))
        }

        /// Read sanitized download-origin metadata strictly handle-relative from the
        /// `:Zone.Identifier:$DATA` Alternate Data Stream (`NtOpenFile` with
        /// `RootDirectory = self.file` and `ObjectName = ":Zone.Identifier:$DATA"`).
        pub fn read_download_origin(&self) -> Result<Option<DownloadOriginMetadata>, AppError> {
            let raw_bytes = match self.read_zone_identifier_raw()? {
                Some(b) => b,
                None => return Ok(None),
            };
            let text = String::from_utf8_lossy(&raw_bytes);
            let meta = parse_zone_identifier_content(&text);
            if meta.is_empty() {
                Ok(None)
            } else {
                Ok(Some(meta))
            }
        }

        fn read_zone_identifier_raw(&self) -> Result<Option<Vec<u8>>, AppError> {
            let stream_handle = match nt_open_file_raw(
                self.file.as_raw_handle() as HANDLE,
                ":Zone.Identifier:$DATA",
                GENERIC_READ | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                nt::FILE_NON_DIRECTORY_FILE
                    | nt::FILE_OPEN_REPARSE_POINT
                    | nt::FILE_SYNCHRONOUS_IO_NONALERT,
            ) {
                Ok(h) => h,
                Err(
                    nt::STATUS_OBJECT_NAME_NOT_FOUND
                    | nt::STATUS_OBJECT_PATH_NOT_FOUND
                    | nt::STATUS_NOT_SUPPORTED
                    | nt::STATUS_INVALID_DEVICE_REQUEST,
                ) => return Ok(None),
                Err(status) => return Err(AppError::Io(nt_status_to_io_error(status))),
            };

            let stream_file = File::from(stream_handle);
            let mut buf = Vec::new();
            stream_file
                .take(MAX_ORIGIN_METADATA_BYTES as u64)
                .read_to_end(&mut buf)?;
            if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(buf))
            }
        }

        /// Copy all bytes from `self` into `staging`, preserve timestamps & basic attributes on
        /// `staging` (propagating ANY error!), and call `staging.sync_all()` AFTER metadata
        /// application (keeping `staging` strictly exclusive with `ShareAccess = 0`).
        pub fn copy_to_staging(
            &mut self,
            staging: &mut PinnedFile,
        ) -> Result<(u64, Vec<SafetyWarning>), AppError> {
            self.file.seek(SeekFrom::Start(0))?;
            staging.file.seek(SeekFrom::Start(0))?;
            staging.file.set_len(0)?;

            let mut buf = [0u8; IO_BUF_SIZE];
            let mut copied = 0u64;
            loop {
                let n = self.file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                staging.file.write_all(&buf[..n])?;
                copied += n as u64;
            }

            // Preserve timestamps & basic attributes (excluding readonly during staging rename)
            // directly on the pinned staging handle BEFORE sync_all(), propagating ALL errors!
            let mut src_basic: FILE_BASIC_INFO = unsafe { zeroed() };
            let read_ok = unsafe {
                GetFileInformationByHandleEx(
                    self.file.as_raw_handle() as HANDLE,
                    FileBasicInfo,
                    (&mut src_basic as *mut FILE_BASIC_INFO).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                )
            };
            if read_ok == 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }

            let preserved_attrs = src_basic.FileAttributes
                & !(FILE_ATTRIBUTE_READONLY
                    | FILE_ATTRIBUTE_HIDDEN
                    | FILE_ATTRIBUTE_SYSTEM
                    | FILE_ATTRIBUTE_REPARSE_POINT);
            let mut dst_basic = FILE_BASIC_INFO {
                CreationTime: src_basic.CreationTime,
                LastAccessTime: src_basic.LastAccessTime,
                LastWriteTime: src_basic.LastWriteTime,
                ChangeTime: src_basic.ChangeTime,
                FileAttributes: preserved_attrs,
            };
            let set_ok = unsafe {
                SetFileInformationByHandle(
                    staging.file.as_raw_handle() as HANDLE,
                    FileBasicInfo,
                    (&mut dst_basic as *mut FILE_BASIC_INFO).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                )
            };
            if set_ok == 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }

            // Mandatory: flush staging handle AFTER metadata preservation.
            staging.sync_all()?;
            Ok((copied, Vec::new()))
        }

        /// Overwrite this pinned file from offset 0 with `bytes` and durably flush via `sync_all()`.
        pub fn write_all_and_sync(&mut self, bytes: &[u8]) -> Result<(), AppError> {
            self.file.seek(SeekFrom::Start(0))?;
            self.file.set_len(0)?;
            self.file.write_all(bytes)?;
            self.file.sync_all()?;
            Ok(())
        }

        pub fn sync_all(&self) -> Result<(), AppError> {
            self.file.sync_all()?;
            Ok(())
        }

        /// Genuine kernel handle-relative atomic no-clobber rename using `ntdll.dll`
        /// `NtSetInformationFile(src_handle, &iosb, &FILE_RENAME_INFORMATION_EX { Flags: 0,
        /// RootDirectory: dst_dir_handle, FileNameLength, FileName: dst_name }, FileRenameInformationEx=65)`,
        /// falling back ONLY to handle-relative `FileRenameInformation=10` (`ReplaceIfExists = 0`,
        /// `RootDirectory = dst_dir_handle`) if `STATUS_INVALID_INFO_CLASS`.
        ///
        /// NEVER sets `RootDirectory = NULL`, NEVER calls `GetFinalPathNameByHandleW`, and NEVER
        /// falls back to pathname-based `MoveFileExW` — fails closed with `UnsupportedFilesystem`.
        pub fn rename_no_clobber_into(
            &self,
            _src_dir: &PinnedDir,
            _src_name: &str,
            dst_dir: &PinnedDir,
            dst_name: &str,
        ) -> Result<RenameOutcome, AppError> {
            validate_single_component(dst_name)?;

            let current_id = self.live_identity()?;
            if current_id != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "source handle identity diverged before handle-based rename".into(),
                ));
            }
            if dst_dir.live_identity()? != *dst_dir.identity() {
                return Err(AppError::ManualReviewRequired(
                    "destination directory handle identity diverged before rename".into(),
                ));
            }

            let name_utf16: Vec<u16> = OsStr::new(dst_name).encode_wide().collect();
            let name_byte_len = name_utf16
                .len()
                .checked_mul(size_of::<u16>())
                .ok_or_else(|| AppError::ValidationError("rename filename too large".into()))?;
            let header_offset = offset_of!(nt::FILE_RENAME_INFORMATION_EX, file_name);
            let total_size =
                (header_offset + name_byte_len).max(size_of::<nt::FILE_RENAME_INFORMATION_EX>());

            // Allocate 8-byte aligned buffer with trailing NUL room.
            let word_count = (total_size + size_of::<u16>()).div_ceil(size_of::<u64>());
            let mut storage = vec![0u64; word_count];
            let raw_ptr = storage
                .as_mut_ptr()
                .cast::<nt::FILE_RENAME_INFORMATION_EX>();

            unsafe {
                // Flags = 0 (FileRenameInformationEx) / ReplaceIfExists = 0 (FileRenameInformation).
                (*raw_ptr).flags = 0;
                // Strictly bind destination to the pinned destination directory handle (NEVER NULL!).
                (*raw_ptr).root_directory = dst_dir.as_raw_handle() as HANDLE;
                (*raw_ptr).file_name_length = name_byte_len as u32;
                let dst_chars = storage
                    .as_mut_ptr()
                    .cast::<u8>()
                    .add(header_offset)
                    .cast::<u16>();
                ptr::copy_nonoverlapping(name_utf16.as_ptr(), dst_chars, name_utf16.len());
            }

            let mut iosb: nt::IO_STATUS_BLOCK = unsafe { zeroed() };
            let mut status = unsafe {
                nt::NtSetInformationFile(
                    self.file.as_raw_handle() as HANDLE,
                    &mut iosb,
                    raw_ptr.cast(),
                    total_size as u32,
                    nt::FILE_RENAME_INFORMATION_EX_CLASS,
                )
            };

            if status == nt::STATUS_INVALID_INFO_CLASS {
                iosb = unsafe { zeroed() };
                status = unsafe {
                    nt::NtSetInformationFile(
                        self.file.as_raw_handle() as HANDLE,
                        &mut iosb,
                        raw_ptr.cast(),
                        total_size as u32,
                        nt::FILE_RENAME_INFORMATION_CLASS,
                    )
                };
            }

            if status >= 0 {
                return Ok(RenameOutcome::Renamed);
            }

            match status {
                nt::STATUS_OBJECT_NAME_COLLISION => Ok(RenameOutcome::AlreadyExists),
                nt::STATUS_NOT_SAME_DEVICE => Ok(RenameOutcome::CrossDevice),
                nt::STATUS_INVALID_INFO_CLASS
                | nt::STATUS_NOT_SUPPORTED
                | nt::STATUS_INVALID_DEVICE_REQUEST
                | nt::STATUS_INVALID_PARAMETER => Err(AppError::UnsupportedFilesystem(format!(
                    "volume rejected handle-relative NtSetInformationFile no-clobber rename (NTSTATUS 0x{:08x})",
                    status as u32
                ))),
                nt::STATUS_SHARING_VIOLATION
                | nt::STATUS_FILE_LOCK_CONFLICT
                | nt::STATUS_LOCK_NOT_GRANTED => {
                    Err(AppError::FileLocked(self.path.display().to_string()))
                }
                other => Err(AppError::Io(nt_status_to_io_error(other))),
            }
        }

        /// Handle-based deletion using `SetFileInformationByHandle(FileDispositionInfoEx)`
        /// with `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS`
        /// (falling back strictly to handle-based `FileDispositionInfo` on older NTFS builds).
        pub fn delete_by_handle(self) -> Result<(), AppError> {
            let current_id = self.live_identity()?;
            if current_id != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "handle identity diverged before FileDispositionInfoEx delete".into(),
                ));
            }
            delete_handle_disposition(self.file.as_raw_handle())?;
            drop(self.file);
            Ok(())
        }

        /// Enumerate NTFS Alternate Data Streams strictly on the pinned open handle via
        /// `GetFileInformationByHandleEx(FileStreamInfo)` (NEVER pathname-based `FindFirstStreamW`).
        /// Returns any non-default, non-`Zone.Identifier` stream names.
        pub fn enumerate_non_zone_ads(&self) -> Result<Vec<String>, AppError> {
            let mut buf_size: usize = 4096;
            let mut storage: Vec<u64>;

            loop {
                storage = vec![0u64; buf_size.div_ceil(size_of::<u64>())];
                let ok = unsafe {
                    GetFileInformationByHandleEx(
                        self.file.as_raw_handle() as HANDLE,
                        FileStreamInfo,
                        storage.as_mut_ptr().cast(),
                        buf_size as u32,
                    )
                };
                if ok != 0 {
                    break;
                }
                let code = unsafe { GetLastError() };
                if code == ERROR_MORE_DATA {
                    buf_size = buf_size.saturating_mul(2);
                    if buf_size > 16 * 1024 * 1024 {
                        return Err(AppError::ManualReviewRequired(
                            "FileStreamInfo buffer exceeded 16 MiB".into(),
                        ));
                    }
                    continue;
                }
                if code == ERROR_HANDLE_EOF {
                    return Ok(Vec::new());
                }
                // Fail closed if stream inspection fails (SAFETY_AND_UNDO.md §7.2).
                return Err(AppError::ManualReviewRequired(format!(
                    "NTFS FileStreamInfo inspection failed (Win32 error {code})"
                )));
            }

            let mut non_zone_streams = Vec::new();
            let base_ptr = storage.as_ptr().cast::<u8>();
            let mut offset: usize = 0;

            loop {
                let entry_ptr = unsafe { base_ptr.add(offset).cast::<FILE_STREAM_INFO>() };
                let entry = unsafe { &*entry_ptr };
                let name_bytes = entry.StreamNameLength as usize;
                if name_bytes > 0 {
                    let name_units = name_bytes / size_of::<u16>();
                    let name_ptr = unsafe {
                        base_ptr
                            .add(offset + offset_of!(FILE_STREAM_INFO, StreamName))
                            .cast::<u16>()
                    };
                    let slice = unsafe { std::slice::from_raw_parts(name_ptr, name_units) };
                    let stream_name = String::from_utf16_lossy(slice);
                    let lower = stream_name.to_lowercase();
                    if lower == ":zone.identifier:$data" {
                        // I2: Exclude Zone.Identifier from blocking ONLY if it is readable via our
                        // handle-relative capture path; if reading fails, surface metadata-loss risk!
                        if let Err(err) = self.read_zone_identifier_raw() {
                            non_zone_streams.push(format!("{stream_name} (unreadable: {err})"));
                        }
                    } else if lower != "::$data" {
                        non_zone_streams.push(stream_name);
                    }
                }
                if entry.NextEntryOffset == 0 {
                    break;
                }
                offset = offset.saturating_add(entry.NextEntryOffset as usize);
                if offset >= buf_size {
                    break;
                }
            }

            Ok(non_zone_streams)
        }
    }

    /// Windows cross-volume source retirement: re-verify `src_file` identity + BLAKE3 == expected
    /// on the pinned handle, invoke `surviving.verify_full()` and `surviving.verify_fast()` right
    /// at the deletion boundary (B8), then delete directly via `FileDispositionInfoEx`
    /// (classifying post-delete fsync errors as `ManualReviewRequired`, B11).
    #[allow(clippy::too_many_arguments)]
    pub fn retire_source_after_cross_volume(
        mut src_file: PinnedFile,
        src_dir: &PinnedDir,
        expected_identity: &FileIdentity,
        expected_blake3: &str,
        _op_id: &str,
        _on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
        surviving: &mut SurvivingCopyChecks<'_>,
        _test_seams: &LinuxRetireTestSeams<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let live_id = src_file.live_identity()?;
        if &live_id != expected_identity {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "cross_volume_source_identity_mismatch_before_retire".into(),
            });
        }
        let (actual_blake3, _) = src_file.compute_blake3()?;
        if actual_blake3 != expected_blake3 {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "cross_volume_source_modified_before_retire".into(),
            });
        }
        if !(surviving.verify_full)() {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "surviving_copy_verification_failed_at_retire_boundary".into(),
            });
        }
        if src_file.live_identity()? != *expected_identity || !(surviving.verify_fast)() {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "surviving_copy_fast_recheck_failed_at_retire_boundary".into(),
            });
        }
        src_file.delete_by_handle()?;
        src_dir.fsync().map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "source retired on disk, but parent fsync failed: {err}"
            ))
        })?;
        Ok(RetireOutcome::Retired)
    }

    /// Windows recovery helper: finalize an interrupted retire payload (if `retire_path` exists)
    /// or verify `src_file` via pinned handle and retire via `FileDispositionInfoEx`.
    /// Never uses `Path::exists()` — probes strictly via pinned directory handles.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_retire_in_recovery(
        src_dir: &PinnedDir,
        src_name: &str,
        expected_identity: &FileIdentity,
        expected_blake3: &str,
        op_id: &str,
        retire_path: Option<&Path>,
        allow_hydrated_cloud: bool,
        on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
        surviving: &mut SurvivingCopyChecks<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let expected_retire_dir_name = format!(".filesmate-retire-{op_id}.d");
        let expected_retire_dir = src_dir.path().join(&expected_retire_dir_name);
        let expected_payload = expected_retire_dir.join("payload");

        if let Some(rp) = retire_path {
            let matches_expected = relative_subpath_under(&expected_payload, rp)
                .is_some_and(|rel| rel.as_os_str().is_empty());
            if !matches_expected {
                return Ok(RetireOutcome::PreservedNeedsReview {
                    reason: "recovery_unexpected_retire_path".into(),
                });
            }

            match src_dir.probe_child(&expected_retire_dir_name, allow_hydrated_cloud) {
                Ok(ChildProbe::Directory {
                    identity: retire_dir_id,
                }) => {
                    let retire_dir = match src_dir.open_descendant_dir(
                        Path::new(&expected_retire_dir_name),
                        allow_hydrated_cloud,
                    ) {
                        Ok(d) => d,
                        Err(_) => {
                            return Ok(RetireOutcome::PreservedNeedsReview {
                                reason: "recovery_retire_dir_open_failed".into(),
                            });
                        }
                    };
                    match retire_dir.open_file_for_move("payload", allow_hydrated_cloud) {
                        Ok(mut payload_file) => {
                            let live_id = payload_file.live_identity()?;
                            if &live_id != expected_identity {
                                return Ok(RetireOutcome::PreservedNeedsReview {
                                    reason: "retire_payload_identity_mismatch".into(),
                                });
                            }
                            let (actual_blake3, _) = payload_file.compute_blake3()?;
                            if actual_blake3 != expected_blake3 {
                                return Ok(RetireOutcome::PreservedNeedsReview {
                                    reason: "retire_payload_blake3_mismatch".into(),
                                });
                            }
                            if !(surviving.verify_full)() || !(surviving.verify_fast)() {
                                return Ok(RetireOutcome::PreservedNeedsReview {
                                    reason: "surviving_copy_verification_failed_at_retire_boundary"
                                        .into(),
                                });
                            }
                            payload_file.delete_by_handle()?;
                            retire_dir.fsync().map_err(|err| {
                                AppError::ManualReviewRequired(format!(
                                    "retired payload deleted, but retire_dir fsync failed: {err}"
                                ))
                            })?;
                            drop(retire_dir);
                            match src_dir.remove_empty_dir_verified(
                                &expected_retire_dir_name,
                                &retire_dir_id,
                            )? {
                                RemoveEmptyDirOutcome::Removed
                                | RemoveEmptyDirOutcome::NotFound => {
                                    src_dir.fsync().map_err(|err| {
                                        AppError::ManualReviewRequired(format!(
                                            "retired payload deleted, but parent fsync failed: {err}"
                                        ))
                                    })?;
                                    return Ok(RetireOutcome::Retired);
                                }
                                _ => {
                                    return Ok(RetireOutcome::PreservedNeedsReview {
                                        reason: "retire_dir_cleanup_failed".into(),
                                    });
                                }
                            }
                        }
                        Err(AppError::FileNotFound(_)) => {
                            drop(retire_dir);
                            match src_dir.remove_empty_dir_verified(
                                &expected_retire_dir_name,
                                &retire_dir_id,
                            )? {
                                RemoveEmptyDirOutcome::Removed
                                | RemoveEmptyDirOutcome::NotFound => {
                                    src_dir.fsync().map_err(|err| {
                                        AppError::ManualReviewRequired(format!(
                                            "retire_dir removed, but parent fsync failed: {err}"
                                        ))
                                    })?;
                                    return Ok(RetireOutcome::Retired);
                                }
                                _ => {
                                    return Ok(RetireOutcome::PreservedNeedsReview {
                                        reason: "retire_dir_non_empty_without_payload".into(),
                                    });
                                }
                            }
                        }
                        Err(_) => {
                            return Ok(RetireOutcome::PreservedNeedsReview {
                                reason: "retire_payload_open_failed".into(),
                            });
                        }
                    }
                }
                Ok(ChildProbe::Absent) => {
                    // If retire_path dir is already gone and source is also gone, retirement already completed.
                    match src_dir.probe_child(src_name, allow_hydrated_cloud) {
                        Ok(ChildProbe::Absent) => return Ok(RetireOutcome::Retired),
                        Ok(ChildProbe::RegularFile(_)) => {}
                        _ => {
                            return Ok(RetireOutcome::PreservedNeedsReview {
                                reason: "recovery_retire_source_probe_failed".into(),
                            });
                        }
                    }
                }
                Ok(_) | Err(_) => {
                    return Ok(RetireOutcome::PreservedNeedsReview {
                        reason: "recovery_retire_dir_probe_failed".into(),
                    });
                }
            }
        }

        let src_file = src_dir.open_file_for_move(src_name, allow_hydrated_cloud)?;
        retire_source_after_cross_volume(
            src_file,
            src_dir,
            expected_identity,
            expected_blake3,
            op_id,
            on_retire_path,
            surviving,
            &LinuxRetireTestSeams::default(),
        )
    }
}

// ============================================================================
// LINUX IMPLEMENTATION (openat2 / O_NOFOLLOW / renameat2 / 0o700 retire_dirfd)
// ============================================================================
#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    const RESOLVE_BENEATH: u64 = 0x08;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RENAME_NOREPLACE: libc::c_uint = 1;

    const XATTR_ORIGIN_URL: &str = "user.xdg.origin.url";
    const XATTR_REFERRER_URL: &str = "user.xdg.referrer.url";

    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    fn cstring_from_path(path: &Path) -> Result<CString, AppError> {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            AppError::ValidationError(format!(
                "path contains interior NUL byte: {}",
                path.display()
            ))
        })
    }

    fn cstring_from_name(name: &str) -> Result<CString, AppError> {
        validate_single_component(name)?;
        CString::new(name.as_bytes())
            .map_err(|_| AppError::ValidationError(format!("component contains NUL: '{name}'")))
    }

    fn fsync_fd(fd: RawFd) -> Result<(), AppError> {
        let rc = unsafe { libc::fsync(fd) };
        if rc != 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    fn dup_fd_cloexec(fd: RawFd) -> Result<OwnedFd, AppError> {
        let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(unsafe { OwnedFd::from_raw_fd(dup) })
    }

    fn fstat_fd(fd: RawFd) -> Result<libc::stat, AppError> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstat(fd, &mut st) };
        if rc != 0 {
            return Err(AppError::Io(std::io::Error::last_os_error()));
        }
        Ok(st)
    }

    fn identity_from_stat(st: &libc::stat) -> FileIdentity {
        FileIdentity {
            dev: st.st_dev,
            ino: st.st_ino,
        }
    }

    fn stat_from_libc(st: &libc::stat) -> FileStat {
        let mtime_ns = st
            .st_mtime
            .saturating_mul(1_000_000_000)
            .saturating_add(st.st_mtime_nsec);
        FileStat {
            identity: identity_from_stat(st),
            size: st.st_size.max(0) as u64,
            mtime_ns,
            is_hidden_or_system: false,
        }
    }

    fn openat2_raw(
        dirfd: RawFd,
        rel_c: &CString,
        flags: u64,
        resolve: u64,
    ) -> Result<OwnedFd, i32> {
        let how = OpenHow {
            flags,
            mode: 0,
            resolve,
        };
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                dirfd,
                rel_c.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if fd < 0 {
            Err(std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO))
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
        }
    }

    fn renameat2_raw(
        src_dirfd: RawFd,
        src_name: &CString,
        dst_dirfd: RawFd,
        dst_name: &CString,
    ) -> Result<RenameOutcome, AppError> {
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                src_dirfd,
                src_name.as_ptr(),
                dst_dirfd,
                dst_name.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(RenameOutcome::Renamed);
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EEXIST) => Ok(RenameOutcome::AlreadyExists),
            Some(libc::EXDEV) => Ok(RenameOutcome::CrossDevice),
            Some(code)
                if code == libc::EINVAL
                    || code == libc::ENOSYS
                    || code == libc::EOPNOTSUPP
                    || code == libc::ENOTSUP =>
            {
                Err(AppError::UnsupportedFilesystem(format!(
                    "filesystem rejected renameat2(RENAME_NOREPLACE): {err}"
                )))
            }
            _ => Err(AppError::Io(err)),
        }
    }

    fn fgetxattr_bytes(fd: RawFd, name: &str) -> Result<Option<Vec<u8>>, AppError> {
        let c_name = CString::new(name.as_bytes())
            .map_err(|_| AppError::ValidationError(format!("invalid xattr name '{name}'")))?;
        let size = unsafe { libc::fgetxattr(fd, c_name.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            let err = std::io::Error::last_os_error();
            if let Some(code) = err.raw_os_error()
                && (code == libc::ENODATA || code == libc::ENOTSUP || code == libc::EOPNOTSUPP)
            {
                return Ok(None);
            }
            return Err(AppError::Io(err));
        }
        if size == 0 {
            return Ok(None);
        }
        let capped = (size as usize).min(MAX_ORIGIN_METADATA_BYTES);
        let mut buf = vec![0u8; capped];
        let actual = unsafe {
            libc::fgetxattr(
                fd,
                c_name.as_ptr(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
            )
        };
        if actual < 0 {
            let err = std::io::Error::last_os_error();
            if let Some(code) = err.raw_os_error()
                && (code == libc::ENODATA || code == libc::ENOTSUP || code == libc::EOPNOTSUPP)
            {
                return Ok(None);
            }
            return Err(AppError::Io(err));
        }
        buf.truncate(actual as usize);
        Ok(Some(buf))
    }

    fn fsetxattr_bytes(fd: RawFd, name: &str, value: &[u8]) -> Result<(), std::io::Error> {
        let c_name = CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        let rc = unsafe {
            libc::fsetxattr(
                fd,
                c_name.as_ptr(),
                value.as_ptr().cast::<libc::c_void>(),
                value.len(),
                0,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn open_single_dir_component(
        parent_fd: RawFd,
        seg_str: &str,
        full_path: &Path,
    ) -> Result<OwnedFd, AppError> {
        let c_seg = cstring_from_name(seg_str)?;
        let next_raw = unsafe {
            libc::openat(
                parent_fd,
                c_seg.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next_raw < 0 {
            let err = std::io::Error::last_os_error();
            return Err(match err.raw_os_error() {
                Some(libc::ENOENT) => AppError::FileNotFound(full_path.display().to_string()),
                Some(libc::ELOOP) => AppError::PathProtected {
                    path: full_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::SymlinkOrReparsePoint {
                        detail: "symbolic link encountered during component openat".into(),
                    },
                },
                Some(libc::ENOTDIR) => {
                    // Distinguish symlink-to-non-dir from an actual non-directory file.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    let stat_rc = unsafe {
                        libc::fstatat(
                            parent_fd,
                            c_seg.as_ptr(),
                            &mut st,
                            libc::AT_SYMLINK_NOFOLLOW,
                        )
                    };
                    if stat_rc == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
                        AppError::PathProtected {
                            path: full_path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::SymlinkOrReparsePoint {
                                detail: "symbolic link encountered during component openat".into(),
                            },
                        }
                    } else {
                        AppError::PathProtected {
                            path: full_path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::NotRegularFile,
                        }
                    }
                }
                _ => AppError::Io(err),
            });
        }
        Ok(unsafe { OwnedFd::from_raw_fd(next_raw) })
    }

    #[derive(Debug)]
    pub struct PinnedDir {
        fd: OwnedFd,
        path: PathBuf,
        identity: FileIdentity,
    }

    impl PinnedDir {
        /// Pin a directory by walking strictly component-by-component from `/` with
        /// `openat(..., O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` so even intermediate
        /// symlinks inside a watched root path are rejected fail-closed!
        pub fn open_root(path: &Path, allow_hydrated_cloud: bool) -> Result<Self, AppError> {
            match Self::verify_existing_ancestors(path, allow_hydrated_cloud)? {
                ExistingPrefix::Full(dir) => Ok(dir),
                ExistingPrefix::Partial { .. } => {
                    Err(AppError::FileNotFound(path.display().to_string()))
                }
            }
        }

        /// Semantic entrypoint for pinning a validated watched or authorized target root.
        pub fn open_trusted_root(
            path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            Self::open_root(path, allow_hydrated_cloud)
        }

        /// Walk from `/` strictly component-by-component with `O_DIRECTORY | O_NOFOLLOW` until
        /// the full directory is pinned (`Full`) or a trailing component is missing (`Partial`).
        /// Fails closed on any intermediate symlink, broken symlink, non-directory, or I/O error.
        pub fn verify_existing_ancestors(
            path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<ExistingPrefix, AppError> {
            let (prefix, _ancestors) =
                Self::verify_existing_ancestors_with_chain(path, allow_hydrated_cloud)?;
            Ok(prefix)
        }

        /// Walk from `/` strictly component-by-component with `O_DIRECTORY | O_NOFOLLOW`,
        /// returning BOTH the deepest verified prefix AND the full open ancestor `PinnedDir`
        /// chain (from `/` down to the parent of the deepest directory) so `FileSafety` inspects
        /// code-project markers strictly via open fds with zero pathname `fs::read_dir` (B2, B6).
        pub fn verify_existing_ancestors_with_chain(
            path: &Path,
            _allow_hydrated_cloud: bool,
        ) -> Result<(ExistingPrefix, Vec<Self>), AppError> {
            if !path.is_absolute() {
                return Err(AppError::PathProtected {
                    path: path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            }

            let mut comps = Vec::new();
            for comp in path.components() {
                match comp {
                    Component::RootDir | Component::CurDir => {}
                    Component::Normal(seg) => {
                        let seg_str = seg.to_str().ok_or_else(|| AppError::PathProtected {
                            path: path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::InvalidUtf8Filename,
                        })?;
                        validate_single_component(seg_str)?;
                        comps.push(seg_str.to_string());
                    }
                    Component::ParentDir | Component::Prefix(_) => {
                        return Err(AppError::PathProtected {
                            path: path.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                        });
                    }
                }
            }

            let c_root = CString::new("/").expect("static root slash");
            let root_raw = unsafe {
                libc::open(
                    c_root.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if root_raw < 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            let mut cur_fd = unsafe { OwnedFd::from_raw_fd(root_raw) };
            let mut cur_path = PathBuf::from("/");
            let mut ancestors: Vec<Self> = Vec::with_capacity(comps.len());

            for (idx, seg) in comps.iter().enumerate() {
                let next_path = cur_path.join(seg);
                match open_single_dir_component(cur_fd.as_raw_fd(), seg, &next_path) {
                    Ok(next_fd) => {
                        let st = fstat_fd(cur_fd.as_raw_fd())?;
                        ancestors.push(Self {
                            fd: cur_fd,
                            path: cur_path,
                            identity: identity_from_stat(&st),
                        });
                        cur_fd = next_fd;
                        cur_path = next_path;
                    }
                    Err(AppError::FileNotFound(_)) => {
                        let st = fstat_fd(cur_fd.as_raw_fd())?;
                        let deepest = Self {
                            fd: cur_fd,
                            path: cur_path,
                            identity: identity_from_stat(&st),
                        };
                        return Ok((
                            ExistingPrefix::Partial {
                                deepest_dir: deepest,
                                remaining: comps[idx..].to_vec(),
                            },
                            ancestors,
                        ));
                    }
                    Err(err) => return Err(err),
                }
            }

            let st = fstat_fd(cur_fd.as_raw_fd())?;
            Ok((
                ExistingPrefix::Full(Self {
                    fd: cur_fd,
                    path: path.to_path_buf(),
                    identity: identity_from_stat(&st),
                }),
                ancestors,
            ))
        }

        /// Resolve the kernel path for this pinned directory descriptor via `/proc/self/fd/<fd>`,
        /// falling back to `self.path` if `/proc` is unavailable.
        pub fn final_path(&self) -> Result<PathBuf, AppError> {
            match std::fs::read_link(format!("/proc/self/fd/{}", self.fd.as_raw_fd())) {
                Ok(p) => Ok(p),
                Err(_) => Ok(self.path.clone()),
            }
        }

        /// List direct child entries `(name, is_dir)` strictly via `openat(dirfd, ".")` +
        /// `fdopendir` + `readdir` + `fstatat(AT_SYMLINK_NOFOLLOW)` (ZERO pathname `fs::read_dir`, B2/B6).
        pub fn list_entries(&self) -> Result<Vec<(String, bool)>, AppError> {
            let c_dot = CString::new(".").expect("static dot");
            let raw = unsafe {
                libc::openat(
                    self.fd.as_raw_fd(),
                    c_dot.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            let dir_ptr = unsafe { libc::fdopendir(raw) };
            if dir_ptr.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe { libc::close(raw) };
                return Err(AppError::Io(err));
            }

            let mut out = Vec::new();
            let mut read_err: Option<std::io::Error> = None;
            loop {
                unsafe { *libc::__errno_location() = 0 };
                let entry = unsafe { libc::readdir(dir_ptr) };
                if entry.is_null() {
                    let errno = unsafe { *libc::__errno_location() };
                    if errno != 0 {
                        read_err = Some(std::io::Error::from_raw_os_error(errno));
                    }
                    break;
                }
                let name_c = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
                let bytes = name_c.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                let Ok(name) = std::str::from_utf8(bytes) else {
                    continue;
                };
                let d_type = unsafe { (*entry).d_type };
                let is_dir = match d_type {
                    libc::DT_DIR => true,
                    libc::DT_REG
                    | libc::DT_LNK
                    | libc::DT_FIFO
                    | libc::DT_SOCK
                    | libc::DT_BLK
                    | libc::DT_CHR => false,
                    _ => {
                        let mut st: libc::stat = unsafe { std::mem::zeroed() };
                        let rc = unsafe {
                            libc::fstatat(
                                self.fd.as_raw_fd(),
                                name_c.as_ptr(),
                                &mut st,
                                libc::AT_SYMLINK_NOFOLLOW,
                            )
                        };
                        if rc != 0 {
                            read_err = Some(std::io::Error::last_os_error());
                            break;
                        }
                        (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
                    }
                };
                out.push((name.to_string(), is_dir));
            }
            unsafe { libc::closedir(dir_ptr) };

            if let Some(err) = read_err {
                return Err(AppError::Io(err));
            }
            Ok(out)
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn identity(&self) -> &FileIdentity {
            &self.identity
        }

        pub fn live_identity(&self) -> Result<FileIdentity, AppError> {
            let st = fstat_fd(self.fd.as_raw_fd())?;
            Ok(identity_from_stat(&st))
        }

        pub fn is_hidden_or_system(&self) -> Result<bool, AppError> {
            Ok(false)
        }

        pub(crate) fn as_raw_fd(&self) -> RawFd {
            self.fd.as_raw_fd()
        }

        /// Resolve a relative directory path beneath `self` via
        /// `openat2(RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH)`, falling back cleanly to
        /// component-by-component `openat(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` on kernels
        /// < 5.6 or restricted seccomp profiles. NEVER calls `open_root` on a pathname!
        pub fn open_descendant_dir(
            &self,
            rel: &Path,
            _allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            let mut has_normal = false;
            for comp in rel.components() {
                match comp {
                    Component::CurDir => {}
                    Component::Normal(_) => has_normal = true,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(AppError::PathProtected {
                            path: rel.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                        });
                    }
                }
            }

            if !has_normal {
                let dup = dup_fd_cloexec(self.fd.as_raw_fd())?;
                let st = fstat_fd(dup.as_raw_fd())?;
                return Ok(Self {
                    fd: dup,
                    path: self.path.clone(),
                    identity: identity_from_stat(&st),
                });
            }

            let rel_c = cstring_from_path(rel)?;
            let flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
            match openat2_raw(
                self.fd.as_raw_fd(),
                &rel_c,
                flags,
                RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH,
            ) {
                Ok(fd) => {
                    let st = fstat_fd(fd.as_raw_fd())?;
                    Ok(Self {
                        fd,
                        path: self.path.join(rel),
                        identity: identity_from_stat(&st),
                    })
                }
                Err(libc::ENOSYS | libc::EPERM) => self.open_relative_dir_component_fallback(rel),
                Err(libc::ELOOP) => Err(AppError::PathProtected {
                    path: self.path.join(rel).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::SymlinkOrReparsePoint {
                        detail: "symlink encountered during openat2 traversal".into(),
                    },
                }),
                Err(libc::EXDEV) => Err(AppError::PathProtected {
                    path: self.path.join(rel).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                }),
                Err(libc::ENOTDIR) => Err(AppError::PathProtected {
                    path: self.path.join(rel).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::NotRegularFile,
                }),
                Err(libc::ENOENT) => Err(AppError::FileNotFound(
                    self.path.join(rel).display().to_string(),
                )),
                Err(code) => Err(AppError::Io(std::io::Error::from_raw_os_error(code))),
            }
        }

        /// Backwards-compatible alias for `open_descendant_dir`.
        pub fn open_relative_dir(
            &self,
            rel: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<Self, AppError> {
            self.open_descendant_dir(rel, allow_hydrated_cloud)
        }

        /// Resolve `target_path`'s parent directory strictly beneath a pinned `root_dir`,
        /// returning `(pinned_parent, leaf_name)`.
        pub fn open_parent_under_root(
            root_dir: &PinnedDir,
            target_path: &Path,
            allow_hydrated_cloud: bool,
        ) -> Result<(Self, String), AppError> {
            let parent = target_path.parent().ok_or_else(|| {
                AppError::ValidationError(format!(
                    "target path has no parent directory: {}",
                    target_path.display()
                ))
            })?;
            let leaf_name = target_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| AppError::PathProtected {
                    path: target_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::InvalidUtf8Filename,
                })?;
            validate_single_component(leaf_name)?;

            let Some(rel_parent) = relative_subpath_under(root_dir.path(), parent) else {
                return Err(AppError::PathProtected {
                    path: target_path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                });
            };

            let pinned_parent = root_dir.open_descendant_dir(&rel_parent, allow_hydrated_cloud)?;
            Ok((pinned_parent, leaf_name.to_string()))
        }

        fn open_relative_dir_component_fallback(&self, rel: &Path) -> Result<Self, AppError> {
            let mut cur_fd = self.fd.as_raw_fd();
            let mut owned_cur: Option<OwnedFd> = None;
            let mut cur_path = self.path.clone();

            for comp in rel.components() {
                match comp {
                    Component::CurDir => continue,
                    Component::Normal(seg) => {
                        let seg_str = seg.to_str().ok_or_else(|| AppError::PathProtected {
                            path: rel.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::InvalidUtf8Filename,
                        })?;
                        let next_path = cur_path.join(seg_str);
                        let next_owned = open_single_dir_component(cur_fd, seg_str, &next_path)?;
                        cur_fd = next_owned.as_raw_fd();
                        owned_cur = Some(next_owned);
                        cur_path = next_path;
                    }
                    _ => {
                        return Err(AppError::PathProtected {
                            path: rel.to_string_lossy().into_owned(),
                            reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
                        });
                    }
                }
            }

            let fd = match owned_cur {
                Some(fd) => fd,
                None => dup_fd_cloexec(self.fd.as_raw_fd())?,
            };
            let st = fstat_fd(fd.as_raw_fd())?;
            Ok(Self {
                fd,
                path: cur_path,
                identity: identity_from_stat(&st),
            })
        }

        pub fn probe_child(
            &self,
            name: &str,
            _allow_hydrated_cloud: bool,
        ) -> Result<ChildProbe, AppError> {
            let c_name = cstring_from_name(name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::fstatat(
                    self.fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENOENT) {
                    return Ok(ChildProbe::Absent);
                }
                return Err(AppError::Io(err));
            }

            let mode = st.st_mode & libc::S_IFMT;
            if mode == libc::S_IFLNK {
                return Ok(ChildProbe::SymlinkOrReparse {
                    detail: "POSIX symbolic link".into(),
                });
            }
            if mode == libc::S_IFDIR {
                return Ok(ChildProbe::Directory {
                    identity: identity_from_stat(&st),
                });
            }
            if mode != libc::S_IFREG {
                return Ok(ChildProbe::OtherNonRegular);
            }

            let raw = unsafe {
                libc::openat(
                    self.fd.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if raw < 0 {
                let err = std::io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(libc::ENOENT) => Ok(ChildProbe::Absent),
                    Some(libc::ELOOP) => Ok(ChildProbe::SymlinkOrReparse {
                        detail: "POSIX symbolic link race detected by O_NOFOLLOW".into(),
                    }),
                    _ => Err(AppError::Io(err)),
                };
            }
            let owned = unsafe { OwnedFd::from_raw_fd(raw) };
            let fd_st = fstat_fd(owned.as_raw_fd())?;
            if (fd_st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return Ok(ChildProbe::OtherNonRegular);
            }
            Ok(ChildProbe::RegularFile(PinnedFile {
                file: File::from(owned),
                path: self.path.join(name),
                identity: identity_from_stat(&fd_st),
            }))
        }

        pub fn open_file_read(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            match self.probe_child(name, allow_hydrated_cloud)? {
                ChildProbe::RegularFile(f) => Ok(f),
                ChildProbe::Absent => Err(AppError::FileNotFound(
                    self.path.join(name).display().to_string(),
                )),
                ChildProbe::SymlinkOrReparse { detail } => Err(AppError::PathProtected {
                    path: self.path.join(name).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                }),
                _ => Err(AppError::PathProtected {
                    path: self.path.join(name).to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::NotRegularFile,
                }),
            }
        }

        /// Open a pinned read-only descriptor and take an advisory non-blocking shared `flock`
        /// (`LOCK_SH | LOCK_NB`, defense-in-depth alongside final boundary revalidation, B8).
        pub fn open_file_read_locked(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            let f = self.open_file_read(name, allow_hydrated_cloud)?;
            let rc = unsafe { libc::flock(f.file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                    return Err(AppError::FileLocked(
                        self.path.join(name).display().to_string(),
                    ));
                }
                // Advisory flock unsupported on some virtual/network FS; rely on boundary revalidation.
            }
            Ok(f)
        }

        /// Open a pinned read-only tracking descriptor so OS Trash can rename the file while
        /// FilesMate confirms the tracked inode moved out of its original location (I3).
        pub fn open_file_tracker(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_read(name, allow_hydrated_cloud)
        }

        pub fn open_file_for_move(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_read(name, allow_hydrated_cloud)
        }

        #[cfg(any(test, feature = "test-hooks"))]
        pub fn open_file_for_move_with_weak_share_for_test(
            &self,
            name: &str,
            allow_hydrated_cloud: bool,
        ) -> Result<PinnedFile, AppError> {
            self.open_file_read(name, allow_hydrated_cloud)
        }

        pub fn create_staging_file(&self, name: &str) -> Result<PinnedFile, AppError> {
            let c_name = cstring_from_name(name)?;
            let raw = unsafe {
                libc::openat(
                    self.fd.as_raw_fd(),
                    c_name.as_ptr(),
                    libc::O_RDWR
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600 as libc::c_uint,
                )
            };
            if raw < 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            let owned = unsafe { OwnedFd::from_raw_fd(raw) };
            let st = fstat_fd(owned.as_raw_fd())?;
            Ok(PinnedFile {
                file: File::from(owned),
                path: self.path.join(name),
                identity: identity_from_stat(&st),
            })
        }

        pub fn create_dir_exclusive(&self, name: &str) -> Result<DirCreateOutcome, AppError> {
            let c_name = cstring_from_name(name)?;
            let rc = unsafe { libc::mkdirat(self.fd.as_raw_fd(), c_name.as_ptr(), 0o755) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EEXIST) {
                    return Ok(DirCreateOutcome::AlreadyExists);
                }
                return Err(AppError::Io(err));
            }
            let dir = self
                .open_descendant_dir(Path::new(name), false)
                .map_err(|err| {
                    AppError::ManualReviewRequired(format!(
                        "directory '{}' was created on disk, but post-mkdir open failed: {err}",
                        self.path.join(name).display()
                    ))
                })?;
            self.fsync().map_err(|err| {
                AppError::ManualReviewRequired(format!(
                    "directory '{}' was created on disk, but parent fsync failed: {err}",
                    self.path.join(name).display()
                ))
            })?;
            Ok(DirCreateOutcome::Created(dir.identity().clone()))
        }

        /// Check whether direct child directory `name` is strictly empty using the pinned
        /// directory descriptor (`openat` + `fdopendir` + `readdir`), NEVER pathname `read_dir`.
        pub fn is_dir_empty(&self, name: &str) -> Result<bool, AppError> {
            validate_single_component(name)?;
            let child = self.open_descendant_dir(Path::new(name), false)?;
            let raw_dup = dup_fd_cloexec(child.as_raw_fd())?.into_raw_fd();
            let dir_ptr = unsafe { libc::fdopendir(raw_dup) };
            if dir_ptr.is_null() {
                let err = std::io::Error::last_os_error();
                unsafe { libc::close(raw_dup) };
                return Err(AppError::Io(err));
            }

            let mut is_empty = true;
            let mut read_err: Option<std::io::Error> = None;
            loop {
                unsafe { *libc::__errno_location() = 0 };
                let entry = unsafe { libc::readdir(dir_ptr) };
                if entry.is_null() {
                    let errno = unsafe { *libc::__errno_location() };
                    if errno != 0 {
                        read_err = Some(std::io::Error::from_raw_os_error(errno));
                    }
                    break;
                }
                let name_c = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
                let bytes = name_c.to_bytes();
                if bytes != b"." && bytes != b".." {
                    is_empty = false;
                    break;
                }
            }
            unsafe { libc::closedir(dir_ptr) };

            if let Some(err) = read_err {
                return Err(AppError::Io(err));
            }
            Ok(is_empty)
        }

        pub fn remove_empty_dir_verified(
            &self,
            name: &str,
            expected_identity: &FileIdentity,
        ) -> Result<RemoveEmptyDirOutcome, AppError> {
            let c_name = cstring_from_name(name)?;
            match self.probe_child(name, false)? {
                ChildProbe::Absent => return Ok(RemoveEmptyDirOutcome::NotFound),
                ChildProbe::Directory { identity } => {
                    if &identity != expected_identity {
                        return Ok(RemoveEmptyDirOutcome::IdentityMismatch);
                    }
                }
                _ => return Ok(RemoveEmptyDirOutcome::NotDirectoryOrReparse),
            }

            if !self.is_dir_empty(name)? {
                return Ok(RemoveEmptyDirOutcome::NotEmpty);
            }

            let rc =
                unsafe { libc::unlinkat(self.fd.as_raw_fd(), c_name.as_ptr(), libc::AT_REMOVEDIR) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                return match err.raw_os_error() {
                    Some(libc::ENOTEMPTY | libc::EEXIST) => Ok(RemoveEmptyDirOutcome::NotEmpty),
                    Some(libc::ENOENT) => Ok(RemoveEmptyDirOutcome::NotFound),
                    _ => Err(AppError::Io(err)),
                };
            }
            self.fsync()?;
            Ok(RemoveEmptyDirOutcome::Removed)
        }

        pub(crate) fn verify_child_file_identity(
            &self,
            name: &str,
            expected_identity: &FileIdentity,
        ) -> Result<bool, AppError> {
            let c_name = cstring_from_name(name)?;
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let rc = unsafe {
                libc::fstatat(
                    self.fd.as_raw_fd(),
                    c_name.as_ptr(),
                    &mut st,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Ok(false);
            }
            Ok((st.st_mode & libc::S_IFMT) == libc::S_IFREG
                && identity_from_stat(&st) == *expected_identity)
        }

        /// Durably sync the pinned directory fd — NEVER ignores `EINVAL` or any other fsync error.
        pub fn fsync(&self) -> Result<(), AppError> {
            fsync_fd(self.fd.as_raw_fd())
        }
    }

    #[derive(Debug)]
    pub struct PinnedFile {
        file: File,
        path: PathBuf,
        identity: FileIdentity,
    }

    impl PinnedFile {
        pub(crate) fn stream(&mut self) -> &mut File {
            &mut self.file
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn cached_identity(&self) -> &FileIdentity {
            &self.identity
        }

        pub fn live_stat(&self) -> Result<FileStat, AppError> {
            let st = fstat_fd(self.file.as_raw_fd())?;
            Ok(stat_from_libc(&st))
        }

        pub fn live_identity(&self) -> Result<FileIdentity, AppError> {
            Ok(self.live_stat()?.identity)
        }

        /// Resolve the current kernel path of this open file descriptor via `/proc/self/fd/<fd>`.
        pub fn final_path(&self) -> Result<PathBuf, AppError> {
            std::fs::read_link(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
                .map_err(AppError::Io)
        }

        pub fn compute_blake3(&mut self) -> Result<(String, u64), AppError> {
            let before = self.live_identity()?;
            if before != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "fd identity changed before hashing".into(),
                ));
            }
            let (hex, bytes) = blake3_stream_file(&mut self.file)?;
            let after = self.live_identity()?;
            if after != self.identity {
                return Err(AppError::ManualReviewRequired(
                    "fd identity changed during hashing".into(),
                ));
            }
            Ok((hex, bytes))
        }

        /// Capture sanitized Linux download-origin xattrs (`user.xdg.origin.url` and
        /// `user.xdg.referrer.url`) directly from the pinned open file descriptor via `fgetxattr`.
        pub fn read_download_origin(&self) -> Result<Option<DownloadOriginMetadata>, AppError> {
            let fd = self.file.as_raw_fd();
            let host_url = fgetxattr_bytes(fd, XATTR_ORIGIN_URL)?
                .and_then(|b| sanitize_origin_url(&String::from_utf8_lossy(&b)));
            let referrer_url = fgetxattr_bytes(fd, XATTR_REFERRER_URL)?
                .and_then(|b| sanitize_origin_url(&String::from_utf8_lossy(&b)));
            let meta = DownloadOriginMetadata {
                host_url,
                referrer_url,
                zone_id: None,
            };
            if meta.is_empty() {
                Ok(None)
            } else {
                Ok(Some(meta))
            }
        }

        /// Stream-copy bytes to staging, strictly preserve POSIX mode & timestamps (propagating
        /// any `fchmod`/`futimens` failure!), best-effort copy download-origin xattrs (returning
        /// warnings instead of dropping failures), and `sync_all()` AFTER metadata application.
        pub fn copy_to_staging(
            &mut self,
            staging: &mut PinnedFile,
        ) -> Result<(u64, Vec<SafetyWarning>), AppError> {
            self.file.seek(SeekFrom::Start(0))?;
            staging.file.seek(SeekFrom::Start(0))?;
            staging.file.set_len(0)?;

            let mut buf = [0u8; IO_BUF_SIZE];
            let mut copied = 0u64;
            loop {
                let n = self.file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                staging.file.write_all(&buf[..n])?;
                copied += n as u64;
            }

            // Preserve POSIX mode & timestamps on staging fd BEFORE sync_all(), failing on error!
            let st = fstat_fd(self.file.as_raw_fd())?;
            let mode = st.st_mode & 0o777;
            if unsafe { libc::fchmod(staging.file.as_raw_fd(), mode) } != 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }
            let times = [
                libc::timespec {
                    tv_sec: st.st_atime,
                    tv_nsec: st.st_atime_nsec,
                },
                libc::timespec {
                    tv_sec: st.st_mtime,
                    tv_nsec: st.st_mtime_nsec,
                },
            ];
            if unsafe { libc::futimens(staging.file.as_raw_fd(), times.as_ptr()) } != 0 {
                return Err(AppError::Io(std::io::Error::last_os_error()));
            }

            // Best-effort copy download-origin xattrs, surfacing any failure as a warning.
            let mut warnings = Vec::new();
            for xattr_name in [XATTR_ORIGIN_URL, XATTR_REFERRER_URL] {
                match fgetxattr_bytes(self.file.as_raw_fd(), xattr_name) {
                    Ok(Some(val)) => {
                        if let Err(err) =
                            fsetxattr_bytes(staging.file.as_raw_fd(), xattr_name, &val)
                        {
                            warnings.push(SafetyWarning::MetadataLossRiskCrossVolume {
                                detail: format!(
                                    "failed to preserve Linux origin xattr '{xattr_name}' cross-volume: {err}"
                                ),
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warnings.push(SafetyWarning::MetadataLossRiskCrossVolume {
                            detail: format!(
                                "failed to read Linux origin xattr '{xattr_name}' from source: {err}"
                            ),
                        });
                    }
                }
            }

            staging.sync_all()?;
            Ok((copied, warnings))
        }

        /// Overwrite this pinned file from offset 0 with `bytes` and durably flush via `sync_all()`.
        pub fn write_all_and_sync(&mut self, bytes: &[u8]) -> Result<(), AppError> {
            self.file.seek(SeekFrom::Start(0))?;
            self.file.set_len(0)?;
            self.file.write_all(bytes)?;
            self.file.sync_all()?;
            Ok(())
        }

        pub fn sync_all(&self) -> Result<(), AppError> {
            self.file.sync_all()?;
            Ok(())
        }

        pub fn rename_no_clobber_into(
            &self,
            src_dir: &PinnedDir,
            src_name: &str,
            dst_dir: &PinnedDir,
            dst_name: &str,
        ) -> Result<RenameOutcome, AppError> {
            let src_c = cstring_from_name(src_name)?;
            let dst_c = cstring_from_name(dst_name)?;
            renameat2_raw(src_dir.as_raw_fd(), &src_c, dst_dir.as_raw_fd(), &dst_c)
        }

        /// Inspect Linux extended attributes on `src_fd` via `flistxattr`.
        /// Ignores download-origin attributes (`user.xdg.origin.url`, `user.xdg.referrer.url`).
        pub fn enumerate_non_origin_xattrs(&self) -> Result<Vec<String>, AppError> {
            let fd = self.file.as_raw_fd();
            let size = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0) };
            if size < 0 {
                let err = std::io::Error::last_os_error();
                if matches!(
                    err.raw_os_error(),
                    Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP
                ) {
                    return Ok(Vec::new());
                }
                return Err(AppError::ManualReviewRequired(format!(
                    "flistxattr failed on source file: {err}"
                )));
            }
            if size == 0 {
                return Ok(Vec::new());
            }
            let mut buf = vec![0u8; size as usize];
            let actual =
                unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
            if actual < 0 {
                return Err(AppError::ManualReviewRequired(format!(
                    "flistxattr read failed: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let mut critical = Vec::new();
            for entry in buf[..actual as usize].split(|&b| b == 0) {
                if entry.is_empty() {
                    continue;
                }
                let name = String::from_utf8_lossy(entry).into_owned();
                if name == XATTR_ORIGIN_URL || name == XATTR_REFERRER_URL {
                    continue;
                }
                if name.starts_with("user.") || name.starts_with("security.") {
                    critical.push(name);
                }
            }
            Ok(critical)
        }
    }

    /// Private `0o700` owner-only quarantine-rename + re-verify + unlink protocol used for
    /// cross-volume source retirement, staging cleanup, and `create_output` undo on Linux.
    #[allow(clippy::too_many_arguments)]
    fn retire_via_private_namespace(
        parent_dir: &PinnedDir,
        target_name: &str,
        retire_dir_name: &str,
        expected_identity: &FileIdentity,
        expected_blake3: Option<&str>,
        on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
        surviving: &mut SurvivingCopyChecks<'_>,
        test_seams: &LinuxRetireTestSeams<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let retire_dir_path = parent_dir.path().join(retire_dir_name);
        let retire_payload_path = retire_dir_path.join("payload");

        // Step 1: Persist retire_path write-ahead before creating dir.
        on_retire_path(&retire_payload_path)?;

        // Step 2: Create exclusive per-op 0o700 private directory & open retire_dirfd.
        let c_retire_dir = cstring_from_name(retire_dir_name)?;
        let rc = unsafe { libc::mkdirat(parent_dir.as_raw_fd(), c_retire_dir.as_ptr(), 0o700) };
        if rc != 0 {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: format!(
                    "retire_namespace_mkdir_failed: {}",
                    std::io::Error::last_os_error()
                ),
            });
        }
        let retire_raw = unsafe {
            libc::openat(
                parent_dir.as_raw_fd(),
                c_retire_dir.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if retire_raw < 0 {
            let _ = unsafe {
                libc::unlinkat(
                    parent_dir.as_raw_fd(),
                    c_retire_dir.as_ptr(),
                    libc::AT_REMOVEDIR,
                )
            };
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "retire_namespace_open_failed".into(),
            });
        }
        let retire_dirfd = unsafe { OwnedFd::from_raw_fd(retire_raw) };

        // Step 3: Verify protected namespace (0o700 + owner UID == geteuid()) — fail closed if unenforceable.
        let euid = unsafe { libc::geteuid() };
        let dir_st = fstat_fd(retire_dirfd.as_raw_fd())?;
        if (dir_st.st_mode & libc::S_IFMT) != libc::S_IFDIR
            || dir_st.st_uid != euid
            || (dir_st.st_mode & 0o777) != 0o700
        {
            drop(retire_dirfd);
            let _ = unsafe {
                libc::unlinkat(
                    parent_dir.as_raw_fd(),
                    c_retire_dir.as_ptr(),
                    libc::AT_REMOVEDIR,
                )
            };
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "retire_namespace_unprotected".into(),
            });
        }

        // Optional regression test seam BEFORE quarantine rename.
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = test_seams.on_before_retire_rename {
            hook(parent_dir.path(), target_name);
        }

        // Step 4: Atomically move target_name into protected 0o700 dir without deleting anything.
        let c_target_name = cstring_from_name(target_name)?;
        let c_payload = cstring_from_name("payload")?;
        match renameat2_raw(
            parent_dir.as_raw_fd(),
            &c_target_name,
            retire_dirfd.as_raw_fd(),
            &c_payload,
        )? {
            RenameOutcome::Renamed => {}
            _ => {
                drop(retire_dirfd);
                let _ = unsafe {
                    libc::unlinkat(
                        parent_dir.as_raw_fd(),
                        c_retire_dir.as_ptr(),
                        libc::AT_REMOVEDIR,
                    )
                };
                return Ok(RetireOutcome::PreservedNeedsReview {
                    reason: "retire_quarantine_rename_failed".into(),
                });
            }
        }
        fsync_fd(retire_dirfd.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "quarantine rename moved payload into retire_dir, but retire_dir fsync failed: {err}"
            ))
        })?;
        parent_dir.fsync().map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "quarantine rename moved payload into retire_dir, but parent fsync failed: {err}"
            ))
        })?;

        // Step 5–7: Verify invariants inside retire_dirfd, run surviving copy verification,
        // test seam, final quarantined-source BLAKE3/stat/flock recheck, and O(1) surviving
        // boundary check strictly before unlinkat (B8).
        verify_and_finalize_retired_payload(
            parent_dir,
            &c_target_name,
            &c_retire_dir,
            &retire_dir_path,
            retire_dirfd,
            expected_identity,
            expected_blake3,
            surviving,
            test_seams,
        )
    }

    /// Fail-closed 7-step Linux private `0o700` retire namespace protocol (SAFETY_AND_UNDO.md §4.1).
    #[allow(clippy::too_many_arguments)]
    pub fn retire_source_after_cross_volume(
        src_file: PinnedFile,
        src_dir: &PinnedDir,
        expected_identity: &FileIdentity,
        expected_blake3: &str,
        op_id: &str,
        on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
        surviving: &mut SurvivingCopyChecks<'_>,
        test_seams: &LinuxRetireTestSeams<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let src_name = src_file
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| AppError::ValidationError("invalid source filename".into()))?
            .to_string();
        drop(src_file);

        let retire_dir_name = format!(".filesmate-retire-{op_id}.d");
        retire_via_private_namespace(
            src_dir,
            &src_name,
            &retire_dir_name,
            expected_identity,
            Some(expected_blake3),
            on_retire_path,
            surviving,
            test_seams,
        )
    }

    /// Remove an already-verified `create_output` file on Linux strictly via the deterministic
    /// `.filesmate-retire-<op_id>.d` private `0o700` quarantine protocol using the IMMUTABLE
    /// journal `expected_identity` + `expected_blake3` and REAL `on_retire_path` WAL callback
    /// (B3, B7, B10, B11). NEVER recomputes a new baseline digest from the live file!
    #[allow(clippy::too_many_arguments)]
    pub(super) fn retire_verified_output_linux(
        dir: &PinnedDir,
        file: PinnedFile,
        name: &str,
        expected_identity: &FileIdentity,
        expected_blake3: &str,
        op_id: &str,
        on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
    ) -> Result<RetireOutcome, AppError> {
        if file.live_identity()? != *expected_identity {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "output_identity_diverged_before_retire".into(),
            });
        }
        drop(file);

        let retire_dir_name = format!(".filesmate-retire-{op_id}.d");
        let mut ok_full = || true;
        let mut ok_fast = || true;
        let mut surviving = SurvivingCopyChecks::always_ok(&mut ok_full, &mut ok_fast);
        retire_via_private_namespace(
            dir,
            name,
            &retire_dir_name,
            expected_identity,
            Some(expected_blake3),
            on_retire_path,
            &mut surviving,
            &LinuxRetireTestSeams::default(),
        )
    }

    /// Remove an already-verified staging file on Linux strictly via the deterministic
    /// `.filesmate-stage-retire-<op_id>.d` private `0o700` quarantine protocol using the
    /// immutable recorded `expected_identity` (B3, B10).
    pub(super) fn retire_verified_staging_linux(
        dir: &PinnedDir,
        file: PinnedFile,
        name: &str,
        expected_identity: &FileIdentity,
        op_id: &str,
    ) -> Result<(), AppError> {
        if file.live_identity()? != *expected_identity {
            return Err(AppError::ManualReviewRequired(
                "staging identity diverged before private 0o700 retirement".into(),
            ));
        }
        drop(file);

        let retire_dir_name = format!(".filesmate-stage-retire-{op_id}.d");
        let mut noop_wal = |_: &Path| Ok(());
        let mut ok_full = || true;
        let mut ok_fast = || true;
        let mut surviving = SurvivingCopyChecks::always_ok(&mut ok_full, &mut ok_fast);
        match retire_via_private_namespace(
            dir,
            name,
            &retire_dir_name,
            expected_identity,
            None,
            &mut noop_wal,
            &mut surviving,
            &LinuxRetireTestSeams::default(),
        )? {
            RetireOutcome::Retired => Ok(()),
            RetireOutcome::PreservedNeedsReview { reason } => Err(AppError::ManualReviewRequired(
                format!("staging retirement preserved object for manual review: {reason}"),
            )),
        }
    }

    /// Clean up an interrupted deterministic `.filesmate-stage-retire-<op_id>.d` quarantine
    /// directory during startup recovery if present on Linux (B10).
    pub(super) fn cleanup_interrupted_staging_retire_linux(
        dir: &PinnedDir,
        expected_identity: &FileIdentity,
        op_id: &str,
        allow_hydrated_cloud: bool,
    ) -> Result<RetireOutcome, AppError> {
        let retire_dir_name = format!(".filesmate-stage-retire-{op_id}.d");
        match dir.probe_child(&retire_dir_name, allow_hydrated_cloud) {
            Ok(ChildProbe::Absent) => Ok(RetireOutcome::Retired),
            Ok(ChildProbe::Directory { .. }) => {
                let c_retire_dir = cstring_from_name(&retire_dir_name)?;
                let retire_raw = unsafe {
                    libc::openat(
                        dir.as_raw_fd(),
                        c_retire_dir.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if retire_raw < 0 {
                    return Ok(RetireOutcome::PreservedNeedsReview {
                        reason: "recovery_staging_retire_dir_open_failed".into(),
                    });
                }
                let retire_dirfd = unsafe { OwnedFd::from_raw_fd(retire_raw) };
                let staging_name = format!(".filesmate-stage-{op_id}");
                let c_src_name = cstring_from_name(&staging_name)?;
                let retire_dir_path = dir.path().join(&retire_dir_name);
                let mut ok_full = || true;
                let mut ok_fast = || true;
                let mut surviving = SurvivingCopyChecks::always_ok(&mut ok_full, &mut ok_fast);
                verify_and_finalize_retired_payload(
                    dir,
                    &c_src_name,
                    &c_retire_dir,
                    &retire_dir_path,
                    retire_dirfd,
                    expected_identity,
                    None,
                    &mut surviving,
                    &LinuxRetireTestSeams::default(),
                )
            }
            Ok(_) | Err(_) => Ok(RetireOutcome::PreservedNeedsReview {
                reason: "recovery_staging_retire_dir_probe_failed".into(),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_and_finalize_retired_payload(
        src_dir: &PinnedDir,
        c_src_name: &CString,
        c_retire_dir: &CString,
        #[allow(unused_variables)] retire_dir_path: &Path,
        retire_dirfd: OwnedFd,
        expected_identity: &FileIdentity,
        expected_blake3: Option<&str>,
        surviving: &mut SurvivingCopyChecks<'_>,
        #[allow(unused_variables)] test_seams: &LinuxRetireTestSeams<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let c_payload = cstring_from_name("payload")?;
        let euid = unsafe { libc::geteuid() };

        let restore_on_mismatch = |reason: String| -> Result<RetireOutcome, AppError> {
            // Attempt fail-closed restoration back to src_name via RENAME_NOREPLACE (never overwrite!).
            if let Ok(RenameOutcome::Renamed) = renameat2_raw(
                retire_dirfd.as_raw_fd(),
                &c_payload,
                src_dir.as_raw_fd(),
                c_src_name,
            ) {
                if let Err(err) = fsync_fd(retire_dirfd.as_raw_fd()) {
                    tracing::warn!(error = %err, "fsync failed during retire rollback");
                }
                if let Err(err) = src_dir.fsync() {
                    tracing::warn!(error = %err, "src_dir fsync failed during retire rollback");
                }
                let _ = unsafe {
                    libc::unlinkat(
                        src_dir.as_raw_fd(),
                        c_retire_dir.as_ptr(),
                        libc::AT_REMOVEDIR,
                    )
                };
            }
            Ok(RetireOutcome::PreservedNeedsReview { reason })
        };

        let retired_raw = unsafe {
            libc::openat(
                retire_dirfd.as_raw_fd(),
                c_payload.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if retired_raw < 0 {
            return restore_on_mismatch("retire_payload_open_failed".into());
        }
        let mut retired_file = unsafe { File::from_raw_fd(retired_raw) };

        // Step 5a: Initial invariant checks inside retire_dirfd (fail fast before surviving hash).
        let st = fstat_fd(retired_file.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload quarantined, but fstat failed: {err}"
            ))
        })?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG
            || &identity_from_stat(&st) != expected_identity
        {
            drop(retired_file);
            return restore_on_mismatch("retire_payload_identity_mismatch".into());
        }
        if st.st_nlink != 1 {
            drop(retired_file);
            return restore_on_mismatch("retire_payload_multiple_hardlinks".into());
        }
        if let Some(expected_hash) = expected_blake3 {
            let (actual_blake3, _) = blake3_stream_file(&mut retired_file).map_err(|err| {
                AppError::ManualReviewRequired(format!(
                    "retired payload quarantined, but BLAKE3 verification I/O failed: {err}"
                ))
            })?;
            if actual_blake3 != expected_hash {
                drop(retired_file);
                return restore_on_mismatch("retire_payload_blake3_mismatch".into());
            }
        }
        let dir_st = fstat_fd(retire_dirfd.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload quarantined, but retire_dir fstat failed: {err}"
            ))
        })?;
        if dir_st.st_uid != euid || (dir_st.st_mode & 0o777) != 0o700 {
            drop(retired_file);
            return restore_on_mismatch("retire_namespace_unprotected".into());
        }

        // Step 5b (B8): Run full surviving-copy verification (identity + full BLAKE3 + dir binding)
        // BEFORE the quarantined source's own final verification, so any concurrent edit to the
        // quarantined source during destination hashing is ALWAYS caught by Step 6!
        if !(surviving.verify_full)() {
            drop(retired_file);
            return restore_on_mismatch(
                "surviving_copy_verification_failed_at_unlink_boundary".into(),
            );
        }

        // Post-verification test seam invoked STRICTLY BEFORE final permission, st_nlink==1,
        // and final source BLAKE3 rechecks.
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = test_seams.on_after_verify_before_final_recheck {
            hook(retire_dir_path);
        }

        // Step 6 (B8): Acquire exclusive advisory flock on `retired_file` (held through unlinkat!)
        // and perform FINAL verification of retire_dirfd (0o700 + euid) AND quarantined source
        // (identity, st_nlink==1, full BLAKE3, and post-hash stat invariance)!
        let flock_rc =
            unsafe { libc::flock(retired_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if flock_rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                drop(retired_file);
                return restore_on_mismatch("retire_payload_locked_by_concurrent_writer".into());
            }
        }

        let final_dir_st = fstat_fd(retire_dirfd.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload quarantined, but final retire_dir fstat failed: {err}"
            ))
        })?;
        if final_dir_st.st_uid != euid || (final_dir_st.st_mode & 0o777) != 0o700 {
            drop(retired_file);
            return restore_on_mismatch("retire_namespace_unprotected".into());
        }

        let pre_final_st = fstat_fd(retired_file.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload quarantined, but final payload fstat failed: {err}"
            ))
        })?;
        if (pre_final_st.st_mode & libc::S_IFMT) != libc::S_IFREG
            || pre_final_st.st_nlink != 1
            || &identity_from_stat(&pre_final_st) != expected_identity
        {
            drop(retired_file);
            return restore_on_mismatch("retire_payload_final_recheck_failed".into());
        }

        if let Some(expected_hash) = expected_blake3 {
            let (final_blake3, _) = blake3_stream_file(&mut retired_file).map_err(|err| {
                AppError::ManualReviewRequired(format!(
                    "retired payload quarantined, but final BLAKE3 recheck I/O failed: {err}"
                ))
            })?;
            if final_blake3 != expected_hash {
                drop(retired_file);
                return restore_on_mismatch("retire_payload_modified_before_unlink".into());
            }
            let post_final_st = fstat_fd(retired_file.as_raw_fd()).map_err(|err| {
                AppError::ManualReviewRequired(format!(
                    "retired payload quarantined, but post-hash fstat failed: {err}"
                ))
            })?;
            if post_final_st.st_nlink != 1
                || &identity_from_stat(&post_final_st) != expected_identity
                || post_final_st.st_size != pre_final_st.st_size
                || post_final_st.st_mtime != pre_final_st.st_mtime
                || post_final_st.st_mtime_nsec != pre_final_st.st_mtime_nsec
                || post_final_st.st_ctime != pre_final_st.st_ctime
                || post_final_st.st_ctime_nsec != pre_final_st.st_ctime_nsec
            {
                drop(retired_file);
                return restore_on_mismatch("retire_payload_mutated_during_final_recheck".into());
            }
        }

        // Step 6b (B8): O(1) surviving-copy metadata & directory-entry binding recheck immediately
        // before unlinkat (microsecond check, closing any window after source's final BLAKE3!).
        if !(surviving.verify_fast)() {
            drop(retired_file);
            return restore_on_mismatch(
                "surviving_copy_fast_recheck_failed_at_unlink_boundary".into(),
            );
        }

        // Step 7: All checks passed inside verified 0o700 owner-only retire_dirfd -> unlink while
        // `retired_file` still holds LOCK_EX, then drop fd, fsync, and rmdir.
        let rc = unsafe { libc::unlinkat(retire_dirfd.as_raw_fd(), c_payload.as_ptr(), 0) };
        drop(retired_file);
        if rc != 0 {
            return Err(AppError::ManualReviewRequired(format!(
                "retired payload quarantined, but final unlinkat failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        // B11: Once unlinkat succeeded, any subsequent fsync/rmdir failure MUST classify as
        // ManualReviewRequired so callers NEVER downgrade a post-mutation error to failed/undo_failed.
        fsync_fd(retire_dirfd.as_raw_fd()).map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload unlinked, but retire_dir fsync failed: {err}"
            ))
        })?;
        drop(retire_dirfd);
        let rmdir_rc = unsafe {
            libc::unlinkat(
                src_dir.as_raw_fd(),
                c_retire_dir.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        };
        if rmdir_rc != 0 {
            return Err(AppError::ManualReviewRequired(format!(
                "retired payload unlinked, but rmdir retire_dir failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        src_dir.fsync().map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "retired payload unlinked, but parent fsync failed: {err}"
            ))
        })?;
        Ok(RetireOutcome::Retired)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn complete_retire_in_recovery(
        src_dir: &PinnedDir,
        src_name: &str,
        expected_identity: &FileIdentity,
        expected_blake3: &str,
        op_id: &str,
        retire_path: Option<&Path>,
        allow_hydrated_cloud: bool,
        on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
        surviving: &mut SurvivingCopyChecks<'_>,
    ) -> Result<RetireOutcome, AppError> {
        let expected_retire_dir_name = format!(".filesmate-retire-{op_id}.d");
        let expected_retire_dir = src_dir.path().join(&expected_retire_dir_name);
        let expected_payload = expected_retire_dir.join("payload");

        // Probe retire_path strictly via pinned `src_dir` handle (NEVER `Path::exists()`).
        if let Some(rp) = retire_path {
            if rp != expected_payload {
                return Ok(RetireOutcome::PreservedNeedsReview {
                    reason: "recovery_unexpected_retire_path".into(),
                });
            }

            match src_dir.probe_child(&expected_retire_dir_name, allow_hydrated_cloud) {
                Ok(ChildProbe::Directory { .. }) => {
                    let c_retire_dir = cstring_from_name(&expected_retire_dir_name)?;
                    let retire_raw = unsafe {
                        libc::openat(
                            src_dir.as_raw_fd(),
                            c_retire_dir.as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                        )
                    };
                    if retire_raw < 0 {
                        return Ok(RetireOutcome::PreservedNeedsReview {
                            reason: "recovery_retire_dir_open_failed".into(),
                        });
                    }
                    let retire_dirfd = unsafe { OwnedFd::from_raw_fd(retire_raw) };
                    let c_src_name = cstring_from_name(src_name)?;
                    return verify_and_finalize_retired_payload(
                        src_dir,
                        &c_src_name,
                        &c_retire_dir,
                        &expected_retire_dir,
                        retire_dirfd,
                        expected_identity,
                        Some(expected_blake3),
                        surviving,
                        &LinuxRetireTestSeams::default(),
                    );
                }
                Ok(ChildProbe::Absent) => {
                    match src_dir.probe_child(src_name, allow_hydrated_cloud) {
                        Ok(ChildProbe::Absent) => return Ok(RetireOutcome::Retired),
                        Ok(ChildProbe::RegularFile(_)) => {}
                        _ => {
                            return Ok(RetireOutcome::PreservedNeedsReview {
                                reason: "recovery_retire_source_probe_failed".into(),
                            });
                        }
                    }
                }
                Ok(_) | Err(_) => {
                    return Ok(RetireOutcome::PreservedNeedsReview {
                        reason: "recovery_retire_dir_probe_failed".into(),
                    });
                }
            }
        }

        // Otherwise retire src_name through the full 7-step 0o700 protocol with the REAL
        // write-ahead `on_retire_path` SQLite persistence callback (NEVER a no-op!).
        let src_file = src_dir.open_file_for_move(src_name, allow_hydrated_cloud)?;
        retire_source_after_cross_volume(
            src_file,
            src_dir,
            expected_identity,
            expected_blake3,
            op_id,
            on_retire_path,
            surviving,
            &LinuxRetireTestSeams::default(),
        )
    }
}

pub use platform::{
    PinnedDir, PinnedFile, complete_retire_in_recovery, retire_source_after_cross_volume,
};

/// Clean up an already identity-verified staging file via pinned handle/dir using the immutable
/// recorded `expected_identity` and deterministic `op_id` quarantine directory (B3, B10).
/// - Windows: handle-based `FileDispositionInfoEx`
/// - Linux: deterministic `.filesmate-stage-retire-<op_id>.d` private `0o700` quarantine + unlink
pub fn delete_verified_staging_file(
    dir: &PinnedDir,
    file: PinnedFile,
    name: &str,
    expected_identity: &FileIdentity,
    op_id: &str,
) -> Result<(), AppError> {
    #[cfg(windows)]
    {
        let _ = (dir, name, op_id);
        if file.live_identity()? != *expected_identity {
            return Err(AppError::ManualReviewRequired(
                "staging identity diverged before delete".into(),
            ));
        }
        file.delete_by_handle()
    }
    #[cfg(target_os = "linux")]
    {
        platform::retire_verified_staging_linux(dir, file, name, expected_identity, op_id)
    }
}

/// Clean up any leftover deterministic staging quarantine directory (`.filesmate-stage-retire-<op_id>.d`)
/// during startup recovery if a crash happened mid-staging-cleanup.
pub fn cleanup_interrupted_staging_retire_dir(
    dir: &PinnedDir,
    expected_identity: &FileIdentity,
    op_id: &str,
    allow_hydrated_cloud: bool,
) -> Result<RetireOutcome, AppError> {
    #[cfg(windows)]
    {
        let _ = (dir, expected_identity, op_id, allow_hydrated_cloud);
        Ok(RetireOutcome::Retired)
    }
    #[cfg(target_os = "linux")]
    {
        platform::cleanup_interrupted_staging_retire_linux(
            dir,
            expected_identity,
            op_id,
            allow_hydrated_cloud,
        )
    }
}

/// Delete an already identity- and digest-verified `create_output` file during explicit user Undo
/// strictly against the IMMUTABLE journal `expected_identity` and `expected_blake3` with a real
/// write-ahead `on_retire_path` SQLite callback (B3, B7, B10, B11).
/// - Windows: handle-based digest re-verify + `FileDispositionInfoEx` + post-delete `dir.fsync()`
/// - Linux: deterministic `.filesmate-retire-<op_id>.d` private `0o700` quarantine + immutable
///   identity/nlink/BLAKE3 re-verify + unlink
#[allow(clippy::too_many_arguments)]
pub fn delete_verified_output_file(
    dir: &PinnedDir,
    #[cfg_attr(target_os = "linux", allow(unused_mut))] mut file: PinnedFile,
    name: &str,
    expected_identity: &FileIdentity,
    expected_blake3: &str,
    op_id: &str,
    on_retire_path: &mut dyn FnMut(&Path) -> Result<(), AppError>,
) -> Result<RetireOutcome, AppError> {
    #[cfg(windows)]
    {
        let _ = (name, op_id, on_retire_path);
        if file.live_identity()? != *expected_identity {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "output_identity_diverged_before_delete".into(),
            });
        }
        let (recheck_hash, _) = file.compute_blake3()?;
        if recheck_hash != expected_blake3 {
            return Ok(RetireOutcome::PreservedNeedsReview {
                reason: "output_modified_before_delete".into(),
            });
        }
        file.delete_by_handle()?;
        dir.fsync().map_err(|err| {
            AppError::ManualReviewRequired(format!(
                "create_output deleted on disk, but parent fsync failed: {err}"
            ))
        })?;
        Ok(RetireOutcome::Retired)
    }
    #[cfg(target_os = "linux")]
    {
        platform::retire_verified_output_linux(
            dir,
            file,
            name,
            expected_identity,
            expected_blake3,
            op_id,
            on_retire_path,
        )
    }
}

/// Check cross-volume extended metadata loss risk on a pinned open file handle:
/// - Windows: handle-based `GetFileInformationByHandleEx(FileStreamInfo)` (non-`Zone.Identifier` ADS)
/// - Linux: `flistxattr` (non-`user.xdg.origin.url` / `user.xdg.referrer.url` `user.*` & `security.*` xattrs)
pub fn check_cross_volume_metadata_loss_risk(file: &PinnedFile) -> Result<Vec<String>, AppError> {
    #[cfg(windows)]
    {
        file.enumerate_non_zone_ads()
    }
    #[cfg(target_os = "linux")]
    {
        file.enumerate_non_origin_xattrs()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_identifier_parser_sanitizes_urls_and_strips_queries_and_userinfo() {
        let content = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://user:secret@mail.example.com/inbox/2026/q1/secret-msg/extra?token=abc#top\r\nHostUrl=https://stripe.com/invoices/2026.pdf?sig=xyz\r\n";
        let meta = parse_zone_identifier_content(content);
        assert_eq!(meta.zone_id, Some(3));
        assert_eq!(
            meta.host_url.as_deref(),
            Some("https://stripe.com/invoices/2026.pdf")
        );
        assert_eq!(
            meta.referrer_url.as_deref(),
            Some("https://mail.example.com/inbox/2026/q1")
        );
    }
}
