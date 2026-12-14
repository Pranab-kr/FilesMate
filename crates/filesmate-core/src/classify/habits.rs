use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::classify::rules::{validate_rename_template, validate_target_folder_template};
use crate::domain::{AppError, FileCategory};
use crate::safety::sanitize::split_locked_extension;

const HABITS_SCHEMA_VERSION: u32 = 1;

/// Minimum user confirmations before a Learned Habit activates (`AI_PIPELINE.md` §3.2).
pub const HABIT_MIN_CONFIRMS: u32 = 3;

/// Minimum consistency ratio (`dominant_count / total_count`) before a Learned Habit activates.
pub const HABIT_MIN_CONSISTENCY: f32 = 0.85;

/// Normalized composite signature keying a Learned Habit (`AI_PIPELINE.md` §3.2).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HabitKey {
    OriginHostExt {
        origin_host: String,
        ext_group: String,
    },
    VendorExt {
        vendor_token: String,
        ext_group: String,
    },
    FilenameSkeletonExt {
        skeleton: String,
        ext_group: String,
    },
}

impl HabitKey {
    /// Stable deterministic string identifier for serialization, maps, and `DecisionTrace`.
    pub fn canonical_id(&self) -> String {
        match self {
            Self::OriginHostExt {
                origin_host,
                ext_group,
            } => format!("habit:origin:{origin_host}:{ext_group}"),
            Self::VendorExt {
                vendor_token,
                ext_group,
            } => format!("habit:vendor:{vendor_token}:{ext_group}"),
            Self::FilenameSkeletonExt {
                skeleton,
                ext_group,
            } => format!("habit:skeleton:{skeleton}:{ext_group}"),
        }
    }
}

/// Target outcome preferred by the user for a given `HabitKey`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HabitOutcome {
    pub category: FileCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_folder_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rename_template: Option<String>,
}

/// Persisted learned-habit counters for one normalized signature key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HabitRecord {
    pub habit_id: String,
    pub key: HabitKey,
    pub dominant_outcome: HabitOutcome,
    pub confirm_count: u32,
    pub total_count: u32,
    /// Counts per serialized outcome key so conflicting user overrides update consistency accurately.
    #[serde(default)]
    pub outcome_counts: BTreeMap<String, u32>,
    pub updated_at: String,
}

impl HabitRecord {
    pub fn consistency_ratio(&self) -> f32 {
        if self.total_count == 0 {
            0.0
        } else {
            self.confirm_count as f32 / self.total_count as f32
        }
    }

    pub fn is_active(&self) -> bool {
        self.confirm_count >= HABIT_MIN_CONFIRMS
            && self.consistency_ratio() >= HABIT_MIN_CONSISTENCY
    }
}

/// Activated Learned Habit match used by the deterministic classifier & `DecisionTrace`.
#[derive(Debug, Clone, PartialEq)]
pub struct HabitMatch {
    pub habit_id: String,
    pub key: HabitKey,
    pub outcome: HabitOutcome,
    pub confirm_count: u32,
    pub total_count: u32,
    pub consistency_ratio: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HabitsFileEnvelope {
    schema_version: u32,
    habits: Vec<HabitRecord>,
}

/// Thread-safe, atomically persisted store for Learned Habits.
#[derive(Debug)]
pub struct HabitStore {
    path: PathBuf,
    io_lock: Mutex<()>,
}

impl HabitStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            io_lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load all persisted habit records.
    pub fn list_habits(&self) -> Result<Vec<HabitRecord>, AppError> {
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("habit store lock poisoned".into()))?;
        self.load_unlocked()
    }

    /// Record a user category/folder/rename confirmation or override for `key`,
    /// recomputing dominant outcome & consistency ratio and persisting atomically.
    pub fn record_feedback(
        &self,
        key: HabitKey,
        outcome: HabitOutcome,
    ) -> Result<HabitRecord, AppError> {
        let normalized_key = normalize_habit_key(key)?;
        if let Some(ref folder_tpl) = outcome.target_folder_template {
            validate_target_folder_template(folder_tpl)?;
        }
        if let Some(ref rename_tpl) = outcome.rename_template {
            validate_rename_template(rename_tpl)?;
        }

        let normalized_outcome = HabitOutcome {
            category: outcome.category,
            target_folder_template: outcome
                .target_folder_template
                .map(|s| s.trim().replace('\\', "/"))
                .filter(|s| !s.is_empty()),
            rename_template: outcome
                .rename_template
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        };

        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| AppError::Internal("habit store lock poisoned".into()))?;

        let mut habits = self.load_unlocked()?;
        let habit_id = normalized_key.canonical_id();
        let outcome_key = serde_json::to_string(&normalized_outcome)?;
        let now = Utc::now().to_rfc3339();

        let updated = if let Some(existing) = habits.iter_mut().find(|h| h.habit_id == habit_id) {
            *existing.outcome_counts.entry(outcome_key).or_insert(0) += 1;
            existing.total_count = existing.outcome_counts.values().copied().sum();

            // Recompute dominant outcome (highest count, deterministic tie-break on outcome JSON).
            if let Some((best_json, best_count)) = existing
                .outcome_counts
                .iter()
                .max_by(|(k1, v1), (k2, v2)| v1.cmp(v2).then_with(|| k2.cmp(k1)))
                && let Ok(parsed) = serde_json::from_str::<HabitOutcome>(best_json)
            {
                existing.dominant_outcome = parsed;
                existing.confirm_count = *best_count;
            }
            existing.updated_at = now;
            existing.clone()
        } else {
            let mut outcome_counts = BTreeMap::new();
            outcome_counts.insert(outcome_key, 1);
            let rec = HabitRecord {
                habit_id,
                key: normalized_key,
                dominant_outcome: normalized_outcome,
                confirm_count: 1,
                total_count: 1,
                outcome_counts,
                updated_at: now,
            };
            habits.push(rec.clone());
            rec
        };

        habits.sort_by(|a, b| a.habit_id.cmp(&b.habit_id));
        self.save_atomic_unlocked(&habits)?;
        Ok(updated)
    }

    /// Look up the highest-precedence ACTIVE learned habit (`confirm_count >= 3` and
    /// `consistency_ratio >= 0.85`) for a file's signals:
    /// 1. `(origin_host, ext_group)`
    /// 2. `(vendor_token, ext_group)`
    /// 3. `(filename_prefix_skeleton, ext_group)`
    pub fn lookup(
        &self,
        origin_host: Option<&str>,
        vendor: Option<&str>,
        filename: &str,
        ext: Option<&str>,
    ) -> Result<Option<HabitMatch>, AppError> {
        let habits = self.list_habits()?;
        Ok(lookup_habit_in_slice(
            &habits,
            origin_host,
            vendor,
            filename,
            ext,
        ))
    }

    fn load_unlocked(&self) -> Result<Vec<HabitRecord>, AppError> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let env: HabitsFileEnvelope = serde_json::from_str(&raw).map_err(|err| {
            AppError::ValidationError(format!(
                "invalid learned_habits.json at {}: {err}",
                self.path.display()
            ))
        })?;
        if env.schema_version != HABITS_SCHEMA_VERSION {
            return Err(AppError::ValidationError(format!(
                "unsupported learned_habits.json schemaVersion {}",
                env.schema_version
            )));
        }
        Ok(env.habits)
    }

    fn save_atomic_unlocked(&self, habits: &[HabitRecord]) -> Result<(), AppError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let parent_dir = self.path.parent().ok_or_else(|| {
            AppError::Internal("learned_habits.json path has no parent directory".into())
        })?;

        let env = HabitsFileEnvelope {
            schema_version: HABITS_SCHEMA_VERSION,
            habits: habits.to_vec(),
        };
        let json = serde_json::to_string_pretty(&env)?;
        let tmp_path = parent_dir.join(format!(".habits-{}.tmp", Uuid::now_v7()));

        let write_result = (|| -> Result<(), AppError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, &self.path)?;
            #[cfg(unix)]
            {
                if let Ok(dir_handle) = fs::File::open(parent_dir) {
                    let _ = dir_handle.sync_all();
                }
            }
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }
}

/// Pure in-memory lookup against a pre-loaded habit slice (avoids repeated disk reads during batch scans).
pub fn lookup_habit_in_slice(
    habits: &[HabitRecord],
    origin_host: Option<&str>,
    vendor: Option<&str>,
    filename: &str,
    ext: Option<&str>,
) -> Option<HabitMatch> {
    if habits.is_empty() {
        return None;
    }
    let ext_group = normalize_ext_group(ext.unwrap_or(""));
    let mut candidate_keys = Vec::with_capacity(3);

    if let Some(host) = origin_host
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
    {
        candidate_keys.push(HabitKey::OriginHostExt {
            origin_host: host,
            ext_group: ext_group.clone(),
        });
    }
    if let Some(v_tok) = vendor.and_then(normalize_vendor_token) {
        candidate_keys.push(HabitKey::VendorExt {
            vendor_token: v_tok,
            ext_group: ext_group.clone(),
        });
    }
    if let Some(skel) = extract_filename_skeleton(filename) {
        candidate_keys.push(HabitKey::FilenameSkeletonExt {
            skeleton: skel,
            ext_group,
        });
    }

    for key in candidate_keys {
        let id = key.canonical_id();
        if let Some(rec) = habits.iter().find(|h| h.habit_id == id && h.is_active()) {
            return Some(HabitMatch {
                habit_id: rec.habit_id.clone(),
                key: rec.key.clone(),
                outcome: rec.dominant_outcome.clone(),
                confirm_count: rec.confirm_count,
                total_count: rec.total_count,
                consistency_ratio: rec.consistency_ratio(),
            });
        }
    }
    None
}

/// Map concrete extensions into stable extension groups for Learned Habits.
pub fn normalize_ext_group(ext: &str) -> String {
    let norm = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    match norm.as_str() {
        "" => "none".to_string(),
        "pdf" => "pdf".to_string(),
        "jpg" | "jpeg" | "png" | "webp" | "heic" | "heif" | "bmp" | "tiff" | "tif" | "gif" => {
            "image".to_string()
        }
        "doc" | "docx" | "odt" | "rtf" => "document".to_string(),
        "txt" | "md" | "markdown" => "text".to_string(),
        "xls" | "xlsx" | "ods" | "csv" | "tsv" => "spreadsheet".to_string(),
        "ppt" | "pptx" | "odp" => "presentation".to_string(),
        "zip" | "tar" | "tar.gz" | "tgz" | "tar.xz" | "tar.zst" | "tar.bz2" | "7z" | "rar" => {
            "archive".to_string()
        }
        "exe" | "msi" | "msix" | "deb" | "rpm" | "appimage" => "installer".to_string(),
        "mp3" | "wav" | "flac" | "m4a" | "ogg" => "audio".to_string(),
        "mp4" | "mkv" | "webm" | "mov" => "video".to_string(),
        other => other.to_string(),
    }
}

/// Normalize a vendor name into a lowercase slug token (`"Acme Cloud Inc."` -> `"acme_cloud_inc"`).
pub fn normalize_vendor_token(vendor: &str) -> Option<String> {
    let parts: Vec<String> = vendor
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let joined = parts.join("_");
    if joined.len() >= 2 && joined.chars().any(|c| c.is_ascii_alphabetic()) {
        Some(joined)
    } else {
        None
    }
}

/// Build a normalized filename prefix skeleton replacing numeric/date segments with `#`.
/// Example: `"Statement_2026_03_0042.pdf"` -> `Some("statement_#")`.
pub fn extract_filename_skeleton(filename: &str) -> Option<String> {
    let (stem, _) = split_locked_extension(filename);

    let mut tokens: Vec<String> = Vec::new();
    let mut alpha_chars = 0usize;
    for raw in stem.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        if raw.chars().all(|c| c.is_ascii_digit()) {
            if tokens.last().map(String::as_str) != Some("#") {
                tokens.push("#".to_string());
            }
        } else {
            let lower = raw.to_ascii_lowercase();
            alpha_chars += lower.chars().filter(|c| c.is_ascii_alphabetic()).count();
            tokens.push(lower);
        }
    }

    if alpha_chars < 3 || tokens.is_empty() {
        return None;
    }
    tokens.truncate(4);
    Some(tokens.join("_"))
}

fn normalize_habit_key(key: HabitKey) -> Result<HabitKey, AppError> {
    match key {
        HabitKey::OriginHostExt {
            origin_host,
            ext_group,
        } => {
            let host = origin_host.trim().to_ascii_lowercase();
            if host.is_empty() {
                return Err(AppError::ValidationError(
                    "origin_host must not be empty".to_string(),
                ));
            }
            Ok(HabitKey::OriginHostExt {
                origin_host: host,
                ext_group: normalize_ext_group(&ext_group),
            })
        }
        HabitKey::VendorExt {
            vendor_token,
            ext_group,
        } => {
            let tok = normalize_vendor_token(&vendor_token).ok_or_else(|| {
                AppError::ValidationError("vendor_token must contain alphabetic characters".into())
            })?;
            Ok(HabitKey::VendorExt {
                vendor_token: tok,
                ext_group: normalize_ext_group(&ext_group),
            })
        }
        HabitKey::FilenameSkeletonExt {
            skeleton,
            ext_group,
        } => {
            let trimmed = skeleton.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                return Err(AppError::ValidationError(
                    "skeleton must not be empty".to_string(),
                ));
            }
            Ok(HabitKey::FilenameSkeletonExt {
                skeleton: trimmed,
                ext_group: normalize_ext_group(&ext_group),
            })
        }
    }
}
