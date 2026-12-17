pub mod practice;

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::{BaseDirs, UserDirs};
use serde::{Deserialize, Serialize};

use crate::domain::{AppError, SafetyBlockReason};
use crate::safety::policy::{
    FileSafetyEnvironment, has_dotfile_component, has_parent_dir_component, is_absolute_cross_os,
    is_native_os_absolute_path, is_same_or_descendant, match_root_only_denylist,
    match_static_protected_os_subtree,
};
use crate::safety::reparse::{ExistingPrefix, PinnedDir};

pub const DATA_DIR_ENV_VAR: &str = "FILESMATE_DATA_DIR";
pub const PRACTICE_FOLDER_NAME: &str = "FilesMate Practice";

/// Canonical local application paths resolved via `directories::BaseDirs`
/// (never `ProjectDirs`, which double-nests `FilesMate\FilesMate` on Windows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl AppPaths {
    /// Resolve canonical platform paths, honoring `FILESMATE_DATA_DIR` for isolated
    /// automated tests and developer sandboxes.
    pub fn resolve() -> Result<Self, AppError> {
        if let Ok(override_dir) = env::var(DATA_DIR_ENV_VAR) {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return Ok(Self::from_override_root(PathBuf::from(trimmed)));
            }
        }

        let base = BaseDirs::new().ok_or_else(|| {
            AppError::Internal("unable to resolve OS base directories via BaseDirs".into())
        })?;

        Ok(Self::from_base_dirs(&base))
    }

    /// Construct isolated `AppPaths` rooted under an arbitrary directory (tests / sandboxes).
    pub fn from_override_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let data_dir = root.join("data");
        Self {
            config_dir: root.join("config"),
            models_dir: data_dir.join("models"),
            data_dir,
            cache_dir: root.join("cache"),
            logs_dir: root.join("logs"),
        }
    }

    fn from_base_dirs(base: &BaseDirs) -> Self {
        #[cfg(windows)]
        {
            // Windows:
            //   Config: %APPDATA%\FilesMate\config
            //   Data:   %LOCALAPPDATA%\FilesMate\data
            //   Models: %LOCALAPPDATA%\FilesMate\data\models
            //   Cache:  %LOCALAPPDATA%\FilesMate\cache
            //   Logs:   %LOCALAPPDATA%\FilesMate\logs
            let config_dir = base.config_dir().join("FilesMate").join("config");
            let local_root = base.data_local_dir().join("FilesMate");
            let data_dir = local_root.join("data");
            let models_dir = data_dir.join("models");
            let cache_dir = local_root.join("cache");
            let logs_dir = local_root.join("logs");

            Self {
                config_dir,
                data_dir,
                models_dir,
                cache_dir,
                logs_dir,
            }
        }

        #[cfg(target_os = "linux")]
        {
            // Linux XDG Base Directory Specification:
            //   Config: $XDG_CONFIG_HOME/filesmate (~/.config/filesmate)
            //   Data:   $XDG_DATA_HOME/filesmate (~/.local/share/filesmate)
            //   Models: $XDG_DATA_HOME/filesmate/models
            //   Cache:  $XDG_CACHE_HOME/filesmate (~/.cache/filesmate)
            //   Logs:   $XDG_STATE_HOME/filesmate/logs (~/.local/state/filesmate/logs)
            let config_dir = base.config_dir().join("filesmate");
            let data_dir = base.data_dir().join("filesmate");
            let models_dir = data_dir.join("models");
            let cache_dir = base.cache_dir().join("filesmate");
            let logs_dir = base
                .state_dir()
                .map(|dir| dir.join("filesmate").join("logs"))
                .unwrap_or_else(|| {
                    base.home_dir()
                        .join(".local")
                        .join("state")
                        .join("filesmate")
                        .join("logs")
                });

            Self {
                config_dir,
                data_dir,
                models_dir,
                cache_dir,
                logs_dir,
            }
        }

        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let config_dir = base.config_dir().join("filesmate");
            let data_dir = base.data_dir().join("filesmate");
            let models_dir = data_dir.join("models");
            let cache_dir = base.cache_dir().join("filesmate");
            let logs_dir = data_dir.join("logs");

            Self {
                config_dir,
                data_dir,
                models_dir,
                cache_dir,
                logs_dir,
            }
        }
    }

    pub fn journal_db_path(&self) -> PathBuf {
        self.data_dir.join("journal.db")
    }

    pub fn index_db_path(&self) -> PathBuf {
        self.data_dir.join("index.db")
    }

    pub fn quarantine_path(&self) -> PathBuf {
        self.data_dir.join("quarantine.json")
    }

    pub fn settings_path(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn rules_path(&self) -> PathBuf {
        self.config_dir.join("rules.json")
    }

    pub fn habits_path(&self) -> PathBuf {
        self.data_dir.join("learned_habits.json")
    }

    pub fn watched_folders_path(&self) -> PathBuf {
        self.config_dir.join("watched_folders.json")
    }

    /// Versioned immutable model pack storage: `<data_dir>/models/<pack-id>/<version>`
    pub fn model_pack_dir(&self, pack_id: &str, version: &str) -> PathBuf {
        self.models_dir.join(pack_id).join(version)
    }

    /// All app-owned directories that must be strictly protected from organization.
    pub fn protected_subtrees(&self) -> Vec<PathBuf> {
        vec![
            self.config_dir.clone(),
            self.data_dir.clone(),
            self.models_dir.clone(),
            self.cache_dir.clone(),
            self.logs_dir.clone(),
        ]
    }

    /// Ensure all application directories exist on disk.
    pub fn ensure_dirs(&self) -> Result<(), AppError> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.models_dir,
            &self.cache_dir,
            &self.logs_dir,
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    /// Resolve the default onboarding Practice Folder (`<UserDocuments>/FilesMate Practice`),
    /// verified to live strictly outside `self`'s protected `AppPaths`.
    pub fn default_practice_dir(&self) -> Result<PathBuf, AppError> {
        let base_docs = if let Some(user_dirs) = UserDirs::new() {
            if let Some(docs) = user_dirs.document_dir() {
                docs.to_path_buf()
            } else {
                user_dirs.home_dir().join("Documents")
            }
        } else if let Some(base) = BaseDirs::new() {
            base.home_dir().join("Documents")
        } else {
            return Err(AppError::Internal(
                "unable to resolve user Documents directory for Practice Folder".into(),
            ));
        };

        let candidate = base_docs.join(PRACTICE_FOLDER_NAME);
        self.validate_practice_dir(&candidate)
    }

    /// Verify that a candidate Practice Folder path is an absolute, traversal-free, non-reparse
    /// directory strictly outside protected roots, OS subtrees, dotfiles, and `AppPaths` / OS
    /// AppData subtrees (using component-wise normalized checks + existing ancestor handle
    /// verification, never naive lexical `starts_with`).
    pub fn validate_practice_dir(&self, candidate: &Path) -> Result<PathBuf, AppError> {
        self.validate_practice_dir_in(candidate, &FileSafetyEnvironment::from_system())
    }

    /// Use the same protected directories for practice creation and subsequent scans.
    pub(super) fn validate_practice_dir_in(
        &self,
        candidate: &Path,
        sys_env: &FileSafetyEnvironment,
    ) -> Result<PathBuf, AppError> {
        let Some(candidate_str) = candidate.to_str() else {
            return Err(AppError::PathProtected {
                path: candidate.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::InvalidUtf8Filename,
            });
        };

        // 1. Root-only denylist (`/`, `C:\`, `\\server\share`).
        if let Some(matched_root) = match_root_only_denylist(candidate_str) {
            return Err(AppError::PathProtected {
                path: candidate_str.to_string(),
                reason: SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
            });
        }

        // 2. Reject relative paths and unresolved `..` traversal components fail-closed.
        if !is_absolute_cross_os(candidate_str) || has_parent_dir_component(candidate_str) {
            return Err(AppError::PathProtected {
                path: candidate_str.to_string(),
                reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            });
        }

        let check_static_and_own_protected = |target: &Path,
                                              check_root_only: bool|
         -> Result<(), AppError> {
            let target_str = target.to_string_lossy();
            if check_root_only && let Some(matched_root) = match_root_only_denylist(&target_str) {
                return Err(AppError::PathProtected {
                    path: candidate_str.to_string(),
                    reason: SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                });
            }
            for protected in self.protected_subtrees() {
                if is_same_or_descendant(target, &protected) {
                    return Err(AppError::PathProtected {
                        path: candidate_str.to_string(),
                        reason: SafetyBlockReason::AppDataSubtree {
                            matched_subtree: protected.to_string_lossy().into_owned(),
                        },
                    });
                }
            }
            if let Some(matched_subtree) = match_static_protected_os_subtree(target) {
                return Err(AppError::PathProtected {
                    path: candidate_str.to_string(),
                    reason: SafetyBlockReason::ProtectedOsSubtree { matched_subtree },
                });
            }
            Ok(())
        };
        let check_sys_env_protected = |target: &Path| -> Result<(), AppError> {
            for protected in &sys_env.extra_app_data_subtrees {
                if is_same_or_descendant(target, protected) {
                    return Err(AppError::PathProtected {
                        path: candidate_str.to_string(),
                        reason: SafetyBlockReason::AppDataSubtree {
                            matched_subtree: protected.to_string_lossy().into_owned(),
                        },
                    });
                }
            }
            for sensitive in &sys_env.extra_sensitive_subtrees {
                if is_same_or_descendant(target, sensitive) {
                    return Err(AppError::PathProtected {
                        path: candidate_str.to_string(),
                        reason: SafetyBlockReason::ProtectedOsSubtree {
                            matched_subtree: sensitive.to_string_lossy().into_owned(),
                        },
                    });
                }
            }
            Ok(())
        };

        // 3 & 4. Lexical normalized checks against FilesMate AppPaths & static protected OS subtrees.
        check_static_and_own_protected(candidate, false)?;

        // 5. Reject hidden dot-directories / dotfiles.
        if has_dotfile_component(candidate) {
            return Err(AppError::PathProtected {
                path: candidate_str.to_string(),
                reason: SafetyBlockReason::HiddenOrSystemFile,
            });
        }

        // 6. Existing ancestor handle verification on native OS paths (rejects symlinks,
        // junctions, broken reparse points, non-directory ancestors, hidden/system dirs, AND
        // canonical filesystem aliases such as Windows 8.3 `C:\PROGRA~1` or SUBST drives, B6!).
        if is_native_os_absolute_path(candidate) {
            match PinnedDir::verify_existing_ancestors_with_chain(candidate, false) {
                Ok((ExistingPrefix::Full(pin), ancestors)) => {
                    match pin.is_hidden_or_system() {
                        Ok(true) => {
                            return Err(AppError::PathProtected {
                                path: candidate_str.to_string(),
                                reason: SafetyBlockReason::HiddenOrSystemFile,
                            });
                        }
                        Ok(false) => {}
                        Err(_) => {
                            return Err(AppError::PathProtected {
                                path: candidate_str.to_string(),
                                reason: SafetyBlockReason::FileLockedOrUnsettled,
                            });
                        }
                    }
                    let final_p = pin.final_path().map_err(|_| AppError::PathProtected {
                        path: candidate_str.to_string(),
                        reason: SafetyBlockReason::FileLockedOrUnsettled,
                    })?;
                    check_static_and_own_protected(&final_p, true)?;
                    check_sys_env_protected(&final_p)?;
                    if has_dotfile_component(&final_p) {
                        return Err(AppError::PathProtected {
                            path: candidate_str.to_string(),
                            reason: SafetyBlockReason::HiddenOrSystemFile,
                        });
                    }
                    for anc in &ancestors {
                        let anc_final = anc.final_path().map_err(|_| AppError::PathProtected {
                            path: candidate_str.to_string(),
                            reason: SafetyBlockReason::FileLockedOrUnsettled,
                        })?;
                        check_static_and_own_protected(&anc_final, false)?;
                        check_sys_env_protected(&anc_final)?;
                    }
                }
                Ok((
                    ExistingPrefix::Partial {
                        deepest_dir,
                        remaining,
                    },
                    ancestors,
                )) => {
                    let mut reconstructed =
                        deepest_dir
                            .final_path()
                            .map_err(|_| AppError::PathProtected {
                                path: candidate_str.to_string(),
                                reason: SafetyBlockReason::FileLockedOrUnsettled,
                            })?;
                    check_static_and_own_protected(&reconstructed, false)?;
                    check_sys_env_protected(&reconstructed)?;
                    for seg in &remaining {
                        reconstructed.push(seg);
                    }
                    check_static_and_own_protected(&reconstructed, true)?;
                    check_sys_env_protected(&reconstructed)?;
                    if has_dotfile_component(&reconstructed) {
                        return Err(AppError::PathProtected {
                            path: candidate_str.to_string(),
                            reason: SafetyBlockReason::HiddenOrSystemFile,
                        });
                    }
                    for anc in &ancestors {
                        let anc_final = anc.final_path().map_err(|_| AppError::PathProtected {
                            path: candidate_str.to_string(),
                            reason: SafetyBlockReason::FileLockedOrUnsettled,
                        })?;
                        check_static_and_own_protected(&anc_final, false)?;
                        check_sys_env_protected(&anc_final)?;
                    }
                }
                Err(AppError::PathProtected { path, reason }) => {
                    return Err(AppError::PathProtected { path, reason });
                }
                Err(_) => {
                    return Err(AppError::PathProtected {
                        path: candidate_str.to_string(),
                        reason: SafetyBlockReason::FileLockedOrUnsettled,
                    });
                }
            }
        }

        // 7. System OS AppData / XDG & sensitive subtrees (`%APPDATA%`, `%LOCALAPPDATA%`, `~/.ssh`, etc.).
        check_sys_env_protected(candidate)?;

        Ok(candidate.to_path_buf())
    }
}

/// Resolve the default Practice Folder (`<UserDocuments>/FilesMate Practice`) strictly
/// outside the resolved `AppPaths`.
pub fn default_practice_dir() -> Result<PathBuf, AppError> {
    let paths = AppPaths::resolve()?;
    paths.default_practice_dir()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub theme: ThemeMode,
    pub reduce_animations: bool,
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub organize_by_year: bool,
    pub default_settle_ms: u64,
    pub auto_apply_threshold: f32,
    pub sensitive_auto_apply_threshold: f32,
    pub review_threshold: f32,
    pub allow_hydrated_cloud_files: bool,
    pub max_depth: usize,
    pub offline_only: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            reduce_animations: false,
            minimize_to_tray: true,
            organize_by_year: false,
            default_settle_ms: 2_000,
            auto_apply_threshold: 0.85,
            sensitive_auto_apply_threshold: 0.92,
            review_threshold: 0.55,
            allow_hydrated_cloud_files: false,
            max_depth: 1,
            offline_only: true,
        }
    }
}

impl AppSettings {
    /// Load `settings.toml` from `AppPaths`, returning defaults if not yet created.
    pub fn load_or_default(paths: &AppPaths) -> Result<Self, AppError> {
        let path = paths.settings_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(&path)?;
        toml::from_str(&content).map_err(|err| {
            AppError::ValidationError(format!(
                "invalid settings.toml at {}: {err}",
                path.display()
            ))
        })
    }

    /// Atomically persist `settings.toml` (write temp + `sync_all` + rename).
    pub fn save(&self, paths: &AppPaths) -> Result<(), AppError> {
        fs::create_dir_all(&paths.config_dir)?;
        let path = paths.settings_path();
        let tmp_path = paths
            .config_dir
            .join(format!(".settings-{}.tmp", uuid::Uuid::now_v7()));
        let serialized = toml::to_string_pretty(self).map_err(|err| {
            AppError::Internal(format!("failed to serialize settings.toml: {err}"))
        })?;

        {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
        }

        fs::rename(&tmp_path, &path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_base_dirs_avoids_double_nested_filesmate() {
        let base = BaseDirs::new().expect("BaseDirs available");
        let paths = AppPaths::from_base_dirs(&base);

        #[cfg(windows)]
        {
            let cfg_str = paths.config_dir.to_string_lossy().to_lowercase();
            let data_str = paths.data_dir.to_string_lossy().to_lowercase();
            assert!(!cfg_str.contains(r"filesmate\filesmate"));
            assert!(!data_str.contains(r"filesmate\filesmate"));
            assert!(cfg_str.ends_with(r"filesmate\config"));
            assert!(data_str.ends_with(r"filesmate\data"));
            assert!(paths.models_dir.ends_with(r"data\models"));
            assert!(
                paths
                    .cache_dir
                    .to_string_lossy()
                    .to_lowercase()
                    .ends_with(r"filesmate\cache")
            );
            assert!(
                paths
                    .logs_dir
                    .to_string_lossy()
                    .to_lowercase()
                    .ends_with(r"filesmate\logs")
            );
        }

        #[cfg(target_os = "linux")]
        {
            assert!(paths.config_dir.ends_with("filesmate"));
            assert!(paths.data_dir.ends_with("filesmate"));
            assert!(paths.models_dir.ends_with("filesmate/models"));
            assert!(paths.cache_dir.ends_with("filesmate"));
            assert!(paths.logs_dir.ends_with("filesmate/logs"));
        }
    }

    #[test]
    fn default_practice_dir_is_outside_app_paths() {
        let base = BaseDirs::new().expect("BaseDirs available");
        let paths = AppPaths::from_base_dirs(&base);
        let practice = paths
            .default_practice_dir()
            .expect("practice dir should resolve cleanly");
        assert!(practice.ends_with(PRACTICE_FOLDER_NAME));
        assert!(paths.validate_practice_dir(&practice).is_ok());

        let inside_data = paths.data_dir.join(PRACTICE_FOLDER_NAME);
        assert!(matches!(
            paths.validate_practice_dir(&inside_data),
            Err(AppError::PathProtected {
                reason: SafetyBlockReason::AppDataSubtree { .. },
                ..
            })
        ));
    }

    #[test]
    fn settings_roundtrip_toml() {
        let tmp = tempfile::Builder::new()
            .prefix("filesmate_cfg_")
            .tempdir()
            .expect("tempdir");
        let paths = AppPaths::from_override_root(tmp.path());
        let settings = AppSettings {
            theme: ThemeMode::Dark,
            default_settle_ms: 3_500,
            ..Default::default()
        };
        settings.save(&paths).expect("save settings");

        let loaded = AppSettings::load_or_default(&paths).expect("load settings");
        assert_eq!(loaded, settings);
    }

    #[cfg(windows)]
    #[test]
    fn practice_folder_rejects_windows_8_3_protected_alias() {
        let tmp = tempfile::Builder::new()
            .prefix("filesmate_practice_alias_")
            .tempdir()
            .expect("tempdir");
        let paths = AppPaths::from_override_root(tmp.path());

        let alias_root = Path::new(r"C:\PROGRA~1");
        if alias_root.exists() {
            let alias_practice = alias_root.join("FilesMatePracticeTest");
            let err = paths.validate_practice_dir(&alias_practice).expect_err(
                "Practice Folder under Windows 8.3 alias C:\\PROGRA~1 MUST be rejected",
            );
            assert!(
                matches!(
                    err,
                    AppError::PathProtected {
                        reason: SafetyBlockReason::ProtectedOsSubtree { .. },
                        ..
                    }
                ),
                "expected ProtectedOsSubtree for C:\\PROGRA~1 practice dir, got: {err:?}"
            );
        }
    }
}
