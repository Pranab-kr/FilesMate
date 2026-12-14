use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::domain::AppError;
use crate::extract::protocol::FULL_BLAKE3_THRESHOLD_BYTES;

const QUARANTINE_SCHEMA_VERSION: u32 = 1;
const HASH_BUF_SIZE: usize = 64 * 1024;
const FAST_SAMPLE_BYTES: usize = 64 * 1024;

/// A persisted record in `quarantine.json` keyed canonically by `(blake3_hex, mtime_ns)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantineEntry {
    pub blake3_hex: String,
    pub mtime_ns: i64,
    pub file_size: u64,
    pub path_hint: String,
    pub reason: String,
    pub error_code: String,
    pub quarantined_at: String,
    #[serde(default = "default_hit_count")]
    pub hit_count: u32,
}

fn default_hit_count() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuarantineFile {
    version: u32,
    entries: Vec<QuarantineEntry>,
}

/// File identity fingerprint computed for quarantine lookups and recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineFingerprint {
    pub blake3_hex: String,
    pub mtime_ns: i64,
    pub file_size: u64,
}

/// Convert a `SystemTime` into signed nanoseconds relative to the Unix epoch.
pub fn system_time_to_unix_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_nanos()).unwrap_or(i64::MAX),
        Err(err) => {
            let neg = i64::try_from(err.duration().as_nanos()).unwrap_or(i64::MAX);
            neg.saturating_neg()
        }
    }
}

/// Read basic file metadata (`file_size`, `mtime_ns`) without following symlinks.
pub fn stat_file_no_follow(path: &Path) -> Result<(u64, i64), AppError> {
    let meta = fs::symlink_metadata(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => AppError::FileNotFound(path.display().to_string()),
        std::io::ErrorKind::PermissionDenied => AppError::FileLocked(format!(
            "permission denied reading {}: {err}",
            path.display()
        )),
        _ => AppError::Io(err),
    })?;
    if meta.file_type().is_symlink() {
        return Err(AppError::ValidationError(format!(
            "refusing to fingerprint symlink: {}",
            path.display()
        )));
    }
    let mtime_ns = meta.modified().map(system_time_to_unix_ns).unwrap_or(0);
    Ok((meta.len(), mtime_ns))
}

/// Open a regular file read-only without following symlinks/reparse points and compute
/// its canonical quarantine fingerprint (`blake3_hex`, `mtime_ns`, `file_size`).
///
/// Files `<= 128 MiB` receive a full streaming BLAKE3 digest; larger files receive the
/// deterministic `head 64 KiB + mid 64 KiB + tail 64 KiB + size_le` BLAKE3 fingerprint.
pub fn fingerprint_file(path: &Path) -> Result<QuarantineFingerprint, AppError> {
    let mut file = open_regular_readonly_no_follow(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(AppError::ValidationError(format!(
            "target is not a regular file: {}",
            path.display()
        )));
    }
    let file_size = meta.len();
    let mtime_ns = meta.modified().map(system_time_to_unix_ns).unwrap_or(0);

    let blake3_hex = if file_size <= FULL_BLAKE3_THRESHOLD_BYTES {
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0u8; HASH_BUF_SIZE];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        hasher.finalize().to_hex().to_string()
    } else {
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; FAST_SAMPLE_BYTES];

        // Head 64 KiB
        file.seek(SeekFrom::Start(0))?;
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);

        // Mid 64 KiB
        let mid_offset = (file_size / 2).saturating_sub((FAST_SAMPLE_BYTES / 2) as u64);
        file.seek(SeekFrom::Start(mid_offset))?;
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);

        // Tail 64 KiB
        let tail_offset = file_size.saturating_sub(FAST_SAMPLE_BYTES as u64);
        file.seek(SeekFrom::Start(tail_offset))?;
        let n = read_up_to(&mut file, &mut buf)?;
        hasher.update(&buf[..n]);

        hasher.update(&file_size.to_le_bytes());
        hasher.finalize().to_hex().to_string()
    };

    Ok(QuarantineFingerprint {
        blake3_hex,
        mtime_ns,
        file_size,
    })
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = file.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

fn open_regular_readonly_no_follow(path: &Path) -> Result<File, AppError> {
    filesmate_worker_api::input::open(path).map_err(|err| map_open_err(path, err))
}

fn map_open_err(path: &Path, err: std::io::Error) -> AppError {
    match err.kind() {
        std::io::ErrorKind::NotFound => AppError::FileNotFound(path.display().to_string()),
        std::io::ErrorKind::PermissionDenied => AppError::FileLocked(format!(
            "permission denied opening {}: {err}",
            path.display()
        )),
        _ => AppError::Io(err),
    }
}

/// Persistent quarantine ledger backed by atomic `quarantine.json`.
///
/// Entries are keyed by `(blake3_hex, mtime_ns)` so that:
/// - Poisoned files that crash, hang, or fail integrity bounds cannot crash-loop extraction.
/// - Editing/repairing a previously poisoned file changes `(blake3_hex, mtime_ns)` and allows
///   extraction to succeed automatically.
#[derive(Debug)]
pub struct QuarantineStore {
    path: PathBuf,
    entries: HashMap<(String, i64), QuarantineEntry>,
    mtimes: HashSet<i64>,
}

impl QuarantineStore {
    /// Load an existing `quarantine.json` or initialize an empty store if absent.
    /// Corrupt JSON is logged and recovered safely as an empty store rather than panicking.
    pub fn load_or_empty(path: PathBuf) -> Result<Self, AppError> {
        let mut store = Self {
            path,
            entries: HashMap::new(),
            mtimes: HashSet::new(),
        };

        if !store.path.exists() {
            return Ok(store);
        }

        let raw = match fs::read_to_string(&store.path) {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(store),
            Err(err) => return Err(AppError::Io(err)),
        };

        if raw.trim().is_empty() {
            return Ok(store);
        }

        match serde_json::from_str::<QuarantineFile>(&raw) {
            Ok(parsed) => {
                for entry in parsed.entries {
                    store.mtimes.insert(entry.mtime_ns);
                    store
                        .entries
                        .insert((entry.blake3_hex.clone(), entry.mtime_ns), entry);
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %store.path.display(),
                    error = %err,
                    "corrupt quarantine.json encountered; starting with clean quarantine table"
                );
            }
        }

        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// O(1) pre-filter check before paying for a full BLAKE3 stream read.
    pub fn might_contain_mtime(&self, mtime_ns: i64) -> bool {
        self.mtimes.contains(&mtime_ns)
    }

    pub fn lookup(&self, blake3_hex: &str, mtime_ns: i64) -> Option<QuarantineEntry> {
        self.entries
            .get(&(blake3_hex.to_string(), mtime_ns))
            .cloned()
    }

    pub fn entries(&self) -> Vec<QuarantineEntry> {
        let mut list: Vec<QuarantineEntry> = self.entries.values().cloned().collect();
        list.sort_by(|a, b| {
            a.quarantined_at
                .cmp(&b.quarantined_at)
                .then_with(|| a.blake3_hex.cmp(&b.blake3_hex))
        });
        list
    }

    /// Insert or update a quarantine entry and atomically persist `quarantine.json`.
    pub fn record(
        &mut self,
        fingerprint: &QuarantineFingerprint,
        path_hint: &Path,
        error_code: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<QuarantineEntry, AppError> {
        let key = (fingerprint.blake3_hex.clone(), fingerprint.mtime_ns);
        let now = Utc::now().to_rfc3339();
        let error_code = error_code.into();
        let reason = reason.into();

        let entry = if let Some(existing) = self.entries.get_mut(&key) {
            existing.hit_count = existing.hit_count.saturating_add(1);
            existing.path_hint = path_hint.to_string_lossy().into_owned();
            existing.error_code = error_code;
            existing.reason = reason;
            existing.quarantined_at = now;
            existing.clone()
        } else {
            let new_entry = QuarantineEntry {
                blake3_hex: fingerprint.blake3_hex.clone(),
                mtime_ns: fingerprint.mtime_ns,
                file_size: fingerprint.file_size,
                path_hint: path_hint.to_string_lossy().into_owned(),
                reason,
                error_code,
                quarantined_at: now,
                hit_count: 1,
            };
            self.mtimes.insert(fingerprint.mtime_ns);
            self.entries.insert(key, new_entry.clone());
            new_entry
        };

        self.persist_atomic()?;
        Ok(entry)
    }

    /// Remove a specific `(blake3_hex, mtime_ns)` entry and persist if modified.
    pub fn remove(&mut self, blake3_hex: &str, mtime_ns: i64) -> Result<bool, AppError> {
        let removed = self
            .entries
            .remove(&(blake3_hex.to_string(), mtime_ns))
            .is_some();
        if removed {
            self.rebuild_mtime_index();
            self.persist_atomic()?;
        }
        Ok(removed)
    }

    /// Remove stale entries referencing `path_hint` whose `(blake3, mtime_ns)` no longer match
    /// the freshly-succeeded file (e.g., after a user repaired or replaced a corrupt file).
    pub fn prune_stale_for_path(
        &mut self,
        path_hint: &Path,
        current_blake3: &str,
        current_mtime_ns: i64,
    ) -> Result<usize, AppError> {
        if self.entries.is_empty() {
            return Ok(0);
        }
        let target = path_hint.to_string_lossy();
        let before = self.entries.len();
        self.entries.retain(|(hash, mtime), entry| {
            !(entry.path_hint == target && (hash != current_blake3 || *mtime != current_mtime_ns))
        });
        let removed = before.saturating_sub(self.entries.len());
        if removed > 0 {
            self.rebuild_mtime_index();
            self.persist_atomic()?;
        }
        Ok(removed)
    }

    fn rebuild_mtime_index(&mut self) {
        self.mtimes.clear();
        for (_, mtime) in self.entries.keys() {
            self.mtimes.insert(*mtime);
        }
    }

    fn persist_atomic(&self) -> Result<(), AppError> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let payload = QuarantineFile {
            version: QUARANTINE_SCHEMA_VERSION,
            entries: self.entries(),
        };
        let serialized = serde_json::to_vec_pretty(&payload)?;
        let tmp_name = format!(".quarantine-{}.tmp", uuid::Uuid::now_v7());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> std::io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&serialized)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(err));
        }

        if let Err(err) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(err));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarantine_store_persists_reloads_and_prunes_stale_entries() {
        let tmp = tempfile::Builder::new()
            .prefix("filesmate_quarantine_")
            .tempdir()
            .expect("tempdir");
        let q_path = tmp.path().join("data").join("quarantine.json");
        let bad_file = tmp.path().join("poison.pdf");
        fs::write(&bad_file, b"%PDF-1.4 broken").expect("write poison");

        let fp = fingerprint_file(&bad_file).expect("fingerprint");
        assert_eq!(fp.blake3_hex.len(), 64);

        let mut store = QuarantineStore::load_or_empty(q_path.clone()).expect("load empty");
        assert!(store.is_empty());

        store
            .record(&fp, &bad_file, "corrupt_format", "invalid xref table")
            .expect("record");
        assert_eq!(store.len(), 1);
        assert!(store.might_contain_mtime(fp.mtime_ns));

        // Recording again bumps hit_count and overwrites atomically on Windows & Linux.
        let updated = store
            .record(&fp, &bad_file, "corrupt_format", "invalid xref table")
            .expect("record again");
        assert_eq!(updated.hit_count, 2);

        // Reload from disk.
        let mut reloaded = QuarantineStore::load_or_empty(q_path).expect("reload");
        assert_eq!(reloaded.len(), 1);
        let found = reloaded
            .lookup(&fp.blake3_hex, fp.mtime_ns)
            .expect("lookup hit");
        assert_eq!(found.hit_count, 2);
        assert_eq!(found.error_code, "corrupt_format");

        // Different hash/mtime is not matched and stale entry for same path can be pruned.
        assert!(
            reloaded
                .lookup("0".repeat(64).as_str(), fp.mtime_ns)
                .is_none()
        );
        let pruned = reloaded
            .prune_stale_for_path(&bad_file, &"f".repeat(64), fp.mtime_ns + 1)
            .expect("prune");
        assert_eq!(pruned, 1);
        assert!(reloaded.is_empty());
    }
}
