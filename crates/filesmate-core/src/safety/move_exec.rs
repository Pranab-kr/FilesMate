use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::Arc;

use crate::domain::{AppError, SafetyBlockReason, SafetyWarning};
use crate::safety::reparse::{
    ChildProbe, FileIdentity, LinuxRetireTestSeams, PinnedDir, PinnedFile, RenameOutcome,
    RetireOutcome, SurvivingCopyChecks, check_cross_volume_metadata_loss_risk,
    delete_verified_staging_file, relative_subpath_under, retire_source_after_cross_volume,
};
use crate::safety::sanitize::{
    MAX_FILENAME_BYTES, PathCapMode, SanitizedFilename, apply_collision_suffix,
    extract_locked_extension, sanitize_filename, validate_dest_path_with_suffix,
};

pub const MAX_COLLISION_SUFFIX: u32 = 999;
pub const MAX_CONCURRENT_RACE_RETRIES: u32 = 16;

/// Write-ahead persistence hooks invoked STRICTLY BEFORE each OS mutation / retry
/// so SQLite WAL (`synchronous = FULL`) always reflects exact in-flight targets.
pub trait MoveWriteAheadHooks {
    fn on_candidate_dest(&mut self, dest_path: &Path) -> Result<(), AppError>;
    fn on_enter_cross_device(&mut self, staging_path: &Path) -> Result<(), AppError>;
    fn on_staging_created(&mut self, staging_identity: &FileIdentity) -> Result<(), AppError>;
    fn on_staging_committed(
        &mut self,
        dest_path: &Path,
        dest_identity: &FileIdentity,
    ) -> Result<(), AppError>;
    fn on_retire_path_prepared(&mut self, retire_path: &Path) -> Result<(), AppError>;
    /// Invoked immediately once an OS rename or staging publish has mutated the destination
    /// path, so callers classify any subsequent error as `needs_manual_review` instead of a
    /// pre-mutation `failed` / `undo_failed` status (B11).
    fn on_mutation_published(&mut self) {}
}

/// No-op write-ahead hooks for standalone low-level tests (strictly gated out of production builds).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Default)]
pub struct NoopMoveHooks;

#[cfg(any(test, feature = "test-hooks"))]
impl MoveWriteAheadHooks for NoopMoveHooks {
    fn on_candidate_dest(&mut self, _dest_path: &Path) -> Result<(), AppError> {
        Ok(())
    }
    fn on_enter_cross_device(&mut self, _staging_path: &Path) -> Result<(), AppError> {
        Ok(())
    }
    fn on_staging_created(&mut self, _staging_identity: &FileIdentity) -> Result<(), AppError> {
        Ok(())
    }
    fn on_staging_committed(
        &mut self,
        _dest_path: &Path,
        _dest_identity: &FileIdentity,
    ) -> Result<(), AppError> {
        Ok(())
    }
    fn on_retire_path_prepared(&mut self, _retire_path: &Path) -> Result<(), AppError> {
        Ok(())
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub type PathTestHook = Arc<dyn Fn(&Path) + Send + Sync>;
#[cfg(any(test, feature = "test-hooks"))]
pub type DirNameTestHook = Arc<dyn Fn(&Path, &str) + Send + Sync>;

/// Execution configuration. All deterministic fault/race test knobs and hooks are strictly gated
/// behind `#[cfg(any(test, feature = "test-hooks"))]` so production builds cannot weaken
/// handle-sharing, force synthetic cross-device behavior, or inject arbitrary callbacks.
#[derive(Clone, Default)]
pub struct MoveExecConfig {
    pub allow_hydrated_cloud_files: bool,
    /// Forces execution through the complete EXDEV cross-volume staging + BLAKE3 re-read +
    /// identity-binding + retire protocol even when source and destination share a volume.
    #[cfg(any(test, feature = "test-hooks"))]
    pub force_cross_device: bool,
    /// Simulates a filesystem rejecting `RENAME_NOREPLACE` / `FileRenameInformationEx` so tests
    /// verify fail-closed `AppError::UnsupportedFilesystem` with zero fallback.
    #[cfg(any(test, feature = "test-hooks"))]
    pub simulate_unsupported_fs: bool,
    /// Test-only switch allowing a Windows race simulation test to modify the source file
    /// on disk right before Step 13 retirement so real NTFS BLAKE3 drift detection is exercised.
    #[cfg(any(test, feature = "test-hooks"))]
    pub test_allow_share_write_for_race_sim: bool,
    /// Test-only hook invoked right before the atomic rename syscall (after pre-probe & write-ahead)
    /// so concurrent destination-collision retry tests can create a racing file deterministically.
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_before_rename: Option<DirNameTestHook>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_before_source_retire: Option<PathTestHook>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_before_linux_retire_rename: Option<DirNameTestHook>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_after_linux_retire_verify: Option<PathTestHook>,
    /// Test-only hook invoked right AFTER Step 4 (`status = 'undo_in_progress'`, `restored_path`,
    /// `undo_expected_blake3`) commits to SQLite WAL and strictly BEFORE Step 5 recreates any
    /// missing original source parent directory.
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_before_undo_recreate_parent: Option<PathTestHook>,
    /// Test-only hook invoked right AFTER `FileSafety::check_destination_with_anchor` succeeds
    /// and strictly BEFORE mkdir / move execution begins, enabling validation-to-execution
    /// directory replacement regression tests (B2/B6).
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_after_policy_before_exec: Option<PathTestHook>,
}

impl MoveExecConfig {
    fn is_force_cross_device(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.force_cross_device
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            false
        }
    }

    fn is_simulate_unsupported_fs(&self) -> bool {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.simulate_unsupported_fs
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            false
        }
    }

    fn open_source_handle(
        &self,
        src_dir: &PinnedDir,
        src_name: &str,
    ) -> Result<crate::safety::reparse::PinnedFile, AppError> {
        #[cfg(any(test, feature = "test-hooks"))]
        if self.test_allow_share_write_for_race_sim {
            return src_dir.open_file_for_move_with_weak_share_for_test(
                src_name,
                self.allow_hydrated_cloud_files,
            );
        }
        src_dir.open_file_for_move(src_name, self.allow_hydrated_cloud_files)
    }

    fn run_before_rename(&self, dst_dir: &Path, dst_name: &str) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &self.on_before_rename {
            hook(dst_dir, dst_name);
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = (dst_dir, dst_name);
    }

    fn run_before_source_retire(&self, source_path: &Path) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &self.on_before_source_retire {
            hook(source_path);
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = source_path;
    }

    pub(crate) fn run_before_undo_recreate_parent(&self, parent_dir: &Path) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &self.on_before_undo_recreate_parent {
            hook(parent_dir);
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = parent_dir;
    }

    pub(crate) fn run_after_policy_before_exec(&self, dest_dir: &Path) {
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(hook) = &self.on_after_policy_before_exec {
            hook(dest_dir);
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        let _ = dest_dir;
    }

    fn linux_retire_seams(&self) -> LinuxRetireTestSeams<'_> {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            LinuxRetireTestSeams {
                on_before_retire_rename: self
                    .on_before_linux_retire_rename
                    .as_deref()
                    .map(|f| f as &dyn Fn(&Path, &str)),
                on_after_verify_before_final_recheck: self
                    .on_after_linux_retire_verify
                    .as_deref()
                    .map(|f| f as &dyn Fn(&Path)),
            }
        }
        #[cfg(not(any(test, feature = "test-hooks")))]
        {
            LinuxRetireTestSeams::default()
        }
    }
}

impl std::fmt::Debug for MoveExecConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("MoveExecConfig");
        s.field(
            "allow_hydrated_cloud_files",
            &self.allow_hydrated_cloud_files,
        );
        #[cfg(any(test, feature = "test-hooks"))]
        {
            s.field("force_cross_device", &self.force_cross_device)
                .field("simulate_unsupported_fs", &self.simulate_unsupported_fs);
        }
        s.finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionStrategy {
    /// Advance deterministically through `stem (2).ext` .. `stem (999).ext`.
    DeterministicNumericSuffix,
    /// Undo restore-with-suffix mode: `stem (restored).ext`, `stem (restored 2).ext`, ...
    RestoreSuffix,
    /// Never append a suffix; fail immediately with `MoveOutcome::CollisionSkipped` on collision.
    NoSuffixFailClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOutcome {
    Committed {
        final_dest_path: PathBuf,
        dest_identity: FileIdentity,
        is_cross_device: bool,
        used_collision_suffix: bool,
        warnings: Vec<SafetyWarning>,
    },
    CollisionSkipped {
        occupied_path: PathBuf,
    },
    NeedsManualReview {
        final_dest_path: PathBuf,
        dest_identity: Option<FileIdentity>,
        is_cross_device: bool,
        conflict_reason: String,
        warnings: Vec<SafetyWarning>,
    },
}

/// Return the raw collision suffix string for `attempt` (`""` for attempt 0, `" (2)"`..`" (999)"`
/// for `DeterministicNumericSuffix`, `" (restored)"` / `" (restored N)"` for `RestoreSuffix`).
pub fn collision_suffix_for_attempt(attempt: u32, strategy: CollisionStrategy) -> Option<String> {
    if attempt == 0 {
        return Some(String::new());
    }
    match strategy {
        CollisionStrategy::NoSuffixFailClosed => None,
        CollisionStrategy::DeterministicNumericSuffix => {
            let suffix_num = attempt + 1; // attempt 1 => " (2)"
            if suffix_num > MAX_COLLISION_SUFFIX {
                return None;
            }
            Some(format!(" ({suffix_num})"))
        }
        CollisionStrategy::RestoreSuffix => {
            if attempt > MAX_COLLISION_SUFFIX {
                return None;
            }
            if attempt == 1 {
                Some(" (restored)".to_string())
            } else {
                Some(format!(" (restored {attempt})"))
            }
        }
    }
}

/// Deterministic candidate filename iterator (`stem.ext`, `stem (2).ext` .. `stem (999).ext`,
/// or `stem (restored).ext`, `stem (restored 2).ext` .. for Undo `RestoreWithSuffix`).
pub fn candidate_name_for_attempt(
    base: &SanitizedFilename,
    attempt: u32,
    strategy: CollisionStrategy,
) -> Option<SanitizedFilename> {
    let suffix = collision_suffix_for_attempt(attempt, strategy)?;
    if suffix.is_empty() {
        Some(base.clone())
    } else {
        Some(apply_collision_suffix(base, &suffix, MAX_FILENAME_BYTES))
    }
}

/// Execute a fail-closed, handle-based, no-clobber move from `source_path` to `target_dest_path`
/// (with deterministic collision resolution and verified cross-volume EXDEV fallback).
#[allow(clippy::too_many_arguments)]
pub fn execute_move_no_clobber(
    op_id: &str,
    source_path: &Path,
    target_dest_path: &Path,
    expected_source_identity: &FileIdentity,
    expected_source_blake3: &str,
    collision_strategy: CollisionStrategy,
    config: &MoveExecConfig,
    hooks: &mut dyn MoveWriteAheadHooks,
) -> Result<MoveOutcome, AppError> {
    execute_move_no_clobber_under_roots(
        op_id,
        None,
        source_path,
        None,
        target_dest_path,
        expected_source_identity,
        expected_source_blake3,
        collision_strategy,
        config,
        hooks,
    )
}

/// Execute a fail-closed, handle-based, no-clobber move resolving `source_path` and
/// `target_dest_path` strictly beneath optional pinned trusted roots (`openat2(RESOLVE_BENEATH |
/// RESOLVE_NO_SYMLINKS)` on Linux, handle-relative `NtOpenFile` on Windows).
#[allow(clippy::too_many_arguments)]
pub fn execute_move_no_clobber_under_roots(
    op_id: &str,
    src_trusted_root: Option<&PinnedDir>,
    source_path: &Path,
    dst_trusted_root: Option<&PinnedDir>,
    target_dest_path: &Path,
    expected_source_identity: &FileIdentity,
    expected_source_blake3: &str,
    collision_strategy: CollisionStrategy,
    config: &MoveExecConfig,
    hooks: &mut dyn MoveWriteAheadHooks,
) -> Result<MoveOutcome, AppError> {
    execute_move_impl(
        op_id,
        src_trusted_root,
        source_path,
        dst_trusted_root,
        target_dest_path,
        None,
        expected_source_identity,
        expected_source_blake3,
        collision_strategy,
        0,
        false,
        config,
        hooks,
    )
}

/// Validation-bound variant binding `dst_dir`'s live `FileIdentity` strictly to the directory
/// identity pinned during `FileSafety::check_destination_with_anchor` / `create_dir_owned_under_root`
/// so a directory swap between policy check and execution ALWAYS fails closed (B2, B6).
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_move_no_clobber_under_roots_bound(
    op_id: &str,
    src_trusted_root: Option<&PinnedDir>,
    source_path: &Path,
    dst_trusted_root: Option<&PinnedDir>,
    target_dest_path: &Path,
    expected_dest_parent_identity: Option<&FileIdentity>,
    expected_source_identity: &FileIdentity,
    expected_source_blake3: &str,
    collision_strategy: CollisionStrategy,
    config: &MoveExecConfig,
    hooks: &mut dyn MoveWriteAheadHooks,
) -> Result<MoveOutcome, AppError> {
    execute_move_impl(
        op_id,
        src_trusted_root,
        source_path,
        dst_trusted_root,
        target_dest_path,
        expected_dest_parent_identity,
        expected_source_identity,
        expected_source_blake3,
        collision_strategy,
        0,
        false,
        config,
        hooks,
    )
}

/// Undo restore variant: restores verbatim to the exact original `target_dest_path` filename on
/// attempt 0 (bypassing forward filename normalization so legal original names such as
/// `report__final.pdf` are never altered), falling back to `validate_dest_path_with_suffix` ONLY
/// when `attempt > 0` under `CollisionStrategy::RestoreSuffix` (B13).
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_restore_move_under_roots(
    op_id: &str,
    src_trusted_root: Option<&PinnedDir>,
    source_path: &Path,
    dst_trusted_root: Option<&PinnedDir>,
    original_source_path: &Path,
    expected_source_identity: &FileIdentity,
    expected_source_blake3: &str,
    collision_strategy: CollisionStrategy,
    initial_attempt: u32,
    config: &MoveExecConfig,
    hooks: &mut dyn MoveWriteAheadHooks,
) -> Result<MoveOutcome, AppError> {
    execute_move_impl(
        op_id,
        src_trusted_root,
        source_path,
        dst_trusted_root,
        original_source_path,
        None,
        expected_source_identity,
        expected_source_blake3,
        collision_strategy,
        initial_attempt,
        true,
        config,
        hooks,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_move_impl(
    op_id: &str,
    src_trusted_root: Option<&PinnedDir>,
    source_path: &Path,
    dst_trusted_root: Option<&PinnedDir>,
    target_dest_path: &Path,
    expected_dest_parent_identity: Option<&FileIdentity>,
    expected_source_identity: &FileIdentity,
    expected_source_blake3: &str,
    collision_strategy: CollisionStrategy,
    initial_attempt: u32,
    preserve_exact_first_attempt: bool,
    config: &MoveExecConfig,
    hooks: &mut dyn MoveWriteAheadHooks,
) -> Result<MoveOutcome, AppError> {
    let allow_cloud = config.allow_hydrated_cloud_files;

    // Resolve and pin both parent directories strictly via trusted-root handle traversal.
    let (src_dir, src_name, dst_dir, raw_dst_name, dst_parent) =
        match (src_trusted_root, dst_trusted_root) {
            (Some(s_root), Some(d_root)) => {
                let (s_dir, s_name) =
                    PinnedDir::open_parent_under_root(s_root, source_path, allow_cloud)?;
                let (d_dir, d_name) =
                    PinnedDir::open_parent_under_root(d_root, target_dest_path, allow_cloud)?;
                let d_parent = d_dir.path().to_path_buf();
                (s_dir, s_name, d_dir, d_name, d_parent)
            }
            (Some(s_root), None) => {
                let (s_dir, s_name) =
                    PinnedDir::open_parent_under_root(s_root, source_path, allow_cloud)?;
                let (d_dir, d_name) =
                    open_parent_relative_or_root(Some(&s_dir), target_dest_path, allow_cloud)?;
                let d_parent = d_dir.path().to_path_buf();
                (s_dir, s_name, d_dir, d_name, d_parent)
            }
            (None, Some(d_root)) => {
                let (d_dir, d_name) =
                    PinnedDir::open_parent_under_root(d_root, target_dest_path, allow_cloud)?;
                let (s_dir, s_name) =
                    open_parent_relative_or_root(Some(&d_dir), source_path, allow_cloud)?;
                let d_parent = d_dir.path().to_path_buf();
                (s_dir, s_name, d_dir, d_name, d_parent)
            }
            (None, None) => {
                let src_parent = source_path.parent().ok_or_else(|| {
                    AppError::ValidationError(format!(
                        "source path has no parent directory: {}",
                        source_path.display()
                    ))
                })?;
                let dst_parent_raw = target_dest_path.parent().ok_or_else(|| {
                    AppError::ValidationError(format!(
                        "destination path has no parent directory: {}",
                        target_dest_path.display()
                    ))
                })?;
                let s_name = extract_utf8_filename(source_path)?;
                let d_name = extract_utf8_filename(target_dest_path)?;

                if let Some(rel_dst) = relative_subpath_under(src_parent, dst_parent_raw) {
                    let s_dir = PinnedDir::open_trusted_root(src_parent, allow_cloud)?;
                    let d_dir = s_dir.open_descendant_dir(&rel_dst, allow_cloud)?;
                    let d_parent = d_dir.path().to_path_buf();
                    (s_dir, s_name, d_dir, d_name, d_parent)
                } else if let Some(rel_src) = relative_subpath_under(dst_parent_raw, src_parent) {
                    let d_dir = PinnedDir::open_trusted_root(dst_parent_raw, allow_cloud)?;
                    let s_dir = d_dir.open_descendant_dir(&rel_src, allow_cloud)?;
                    let d_parent = d_dir.path().to_path_buf();
                    (s_dir, s_name, d_dir, d_name, d_parent)
                } else {
                    let s_dir = PinnedDir::open_trusted_root(src_parent, allow_cloud)?;
                    let d_dir = PinnedDir::open_trusted_root(dst_parent_raw, allow_cloud)?;
                    let d_parent = d_dir.path().to_path_buf();
                    (s_dir, s_name, d_dir, d_name, d_parent)
                }
            }
        };

    // B2/B6: Bind executed destination parent directory strictly to the FileIdentity approved
    // during policy validation / tracked mkdir (preventing validation-to-execution directory swaps).
    if let Some(expected_dst_dir_id) = expected_dest_parent_identity {
        let live_dst_dir_id = dst_dir.live_identity()?;
        if &live_dst_dir_id != expected_dst_dir_id {
            return Err(AppError::PathProtected {
                path: dst_dir.path().to_string_lossy().into_owned(),
                reason: SafetyBlockReason::SymlinkOrReparsePoint {
                    detail: "destination directory identity diverged between policy validation and execution".into(),
                },
            });
        }
    }

    // Step 1: Open pinned source handle (Windows: GENERIC_READ | DELETE, FILE_SHARE_READ ONLY).
    let mut src_file = config.open_source_handle(&src_dir, &src_name)?;

    // Step 2: Re-verify BOTH source handle identity AND full 64-hex BLAKE3 directly on the
    // locked mutation handle BEFORE any OS rename syscall (closing the gap between pre-flight
    // hashing and mutation handle acquisition on Windows & Linux, B13)!
    let live_src_id = src_file.live_identity()?;
    if &live_src_id != expected_source_identity {
        return Err(AppError::FileLocked(format!(
            "source file identity changed before move: {}",
            source_path.display()
        )));
    }
    let (live_src_blake3, _) = src_file.compute_blake3()?;
    if live_src_blake3 != expected_source_blake3 {
        return Err(AppError::FileLocked(format!(
            "source file content changed before move: {}",
            source_path.display()
        )));
    }

    // B14: For forward moves, lock the original extension strictly from `source_path`
    // (NEVER trusting requested dest_path!). For undo restore suffix fallbacks, preserve the
    // original source filename's extension.
    let locked_ext_source = if preserve_exact_first_attempt {
        &raw_dst_name
    } else {
        &src_name
    };
    let locked_source_ext = extract_locked_extension(locked_ext_source);
    let base_sanitized = sanitize_filename(
        &raw_dst_name,
        Some(locked_source_ext.as_deref().unwrap_or("")),
    );

    // Same-volume fast path (unless forced cross-device for testing).
    if !config.is_force_cross_device() {
        let mut attempt = initial_attempt;
        let mut race_retries = 0u32;

        loop {
            let Some(suffix) = collision_suffix_for_attempt(attempt, collision_strategy) else {
                if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                    return Ok(MoveOutcome::CollisionSkipped {
                        occupied_path: target_dest_path.to_path_buf(),
                    });
                }
                return Err(AppError::CollisionUnresolved(
                    target_dest_path.display().to_string(),
                ));
            };

            let validated_path = if preserve_exact_first_attempt && attempt == 0 {
                // B13: Restore verbatim to exact original filename without forward normalization.
                dst_parent.join(&raw_dst_name)
            } else {
                // Budget stem + collision suffix + locked extension TOGETHER against filename & OS path caps!
                validate_dest_path_with_suffix(
                    &dst_parent,
                    &base_sanitized,
                    &suffix,
                    PathCapMode::CurrentOs,
                )
                .map_err(|reason| AppError::PathProtected {
                    path: dst_parent
                        .join(format!(
                            "{}{}{}",
                            base_sanitized.stem, suffix, base_sanitized.ext_with_dot
                        ))
                        .to_string_lossy()
                        .into_owned(),
                    reason,
                })?
            };
            let validated_name = validated_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| {
                    AppError::Internal("validated destination missing filename".into())
                })?;

            // Fast pre-probe avoids needless race retries while keeping OS atomic no-clobber authoritative.
            match dst_dir.probe_child(validated_name, allow_cloud)? {
                ChildProbe::Absent => {}
                _ => {
                    if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                        return Ok(MoveOutcome::CollisionSkipped {
                            occupied_path: validated_path,
                        });
                    }
                    attempt += 1;
                    continue;
                }
            }

            // Mandatory write-ahead persistence BEFORE every OS rename attempt (and every collision retry!).
            hooks.on_candidate_dest(&validated_path)?;

            if config.is_simulate_unsupported_fs() {
                return Err(AppError::UnsupportedFilesystem(
                    "simulated filesystem lacking atomic no-clobber rename".into(),
                ));
            }

            config.run_before_rename(&dst_parent, validated_name);

            match src_file.rename_no_clobber_into(&src_dir, &src_name, &dst_dir, validated_name)? {
                RenameOutcome::Renamed => {
                    hooks.on_mutation_published();
                    #[cfg(windows)]
                    let dest_identity = {
                        let id = src_file.live_identity()?;
                        if &id != expected_source_identity {
                            return Err(AppError::ManualReviewRequired(format!(
                                "same-device move identity diverged at {}",
                                validated_path.display()
                            )));
                        }
                        drop(src_file);
                        dst_dir.fsync()?;
                        src_dir.fsync()?;
                        id
                    };

                    // B3 (Linux): renameat2 operates on directory-relative names rather than src_fd,
                    // so open the actual published file through pinned `dst_dir` and verify BOTH
                    // `(st_dev, st_ino) == expected_source_identity` AND `BLAKE3 == expected_source_blake3`!
                    #[cfg(target_os = "linux")]
                    let dest_identity = {
                        drop(src_file);
                        dst_dir.fsync()?;
                        src_dir.fsync()?;
                        let mut published = dst_dir
                            .open_file_read(validated_name, allow_cloud)
                            .map_err(|err| {
                                AppError::ManualReviewRequired(format!(
                                    "same-device move post-publish open failed at {}: {err}",
                                    validated_path.display()
                                ))
                            })?;
                        let actual_id = published.live_identity()?;
                        if &actual_id != expected_source_identity {
                            return Err(AppError::ManualReviewRequired(format!(
                                "same-device move post-publish identity mismatch at {} (possible concurrent replacement before rename)",
                                validated_path.display()
                            )));
                        }
                        let (actual_blake3, _) = published.compute_blake3()?;
                        if actual_blake3 != expected_source_blake3 {
                            return Err(AppError::ManualReviewRequired(format!(
                                "same-device move post-publish BLAKE3 mismatch at {} (possible concurrent modification/replacement)",
                                validated_path.display()
                            )));
                        }
                        actual_id
                    };

                    return Ok(MoveOutcome::Committed {
                        final_dest_path: validated_path,
                        dest_identity,
                        is_cross_device: false,
                        used_collision_suffix: attempt > 0,
                        warnings: Vec::new(),
                    });
                }
                RenameOutcome::AlreadyExists => {
                    if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                        return Ok(MoveOutcome::CollisionSkipped {
                            occupied_path: validated_path,
                        });
                    }
                    race_retries += 1;
                    if race_retries > MAX_CONCURRENT_RACE_RETRIES {
                        return Err(AppError::CollisionUnresolved(format!(
                            "exceeded {MAX_CONCURRENT_RACE_RETRIES} concurrent collision retries for {}",
                            target_dest_path.display()
                        )));
                    }
                    attempt += 1;
                    continue;
                }
                RenameOutcome::CrossDevice => {
                    // Transition cleanly to Verified Cross-Volume Move Protocol (§7.2).
                    break;
                }
            }
        }
    }

    // =========================================================================
    // Cross-Volume (EXDEV / ERROR_NOT_SAME_DEVICE) Verified Move Protocol (§7.2)
    // =========================================================================

    // Step 3: Check NTFS ADS (handle-based FileStreamInfo) / Linux xattrs (flistxattr).
    let risky_metadata = match check_cross_volume_metadata_loss_risk(&src_file) {
        Ok(list) => list,
        Err(AppError::ManualReviewRequired(detail)) => {
            return Ok(MoveOutcome::NeedsManualReview {
                final_dest_path: target_dest_path.to_path_buf(),
                dest_identity: None,
                is_cross_device: true,
                conflict_reason: "cross_volume_metadata_inspection_failed".into(),
                warnings: vec![SafetyWarning::MetadataLossRiskCrossVolume { detail }],
            });
        }
        Err(e) => return Err(e),
    };
    if !risky_metadata.is_empty() {
        let detail = format!(
            "source file carries non-origin extended metadata streams/xattrs that cannot be safely preserved cross-volume: {}",
            risky_metadata.join(", ")
        );
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path: target_dest_path.to_path_buf(),
            dest_identity: None,
            is_cross_device: true,
            conflict_reason: "cross_volume_metadata_loss_risk".into(),
            warnings: vec![SafetyWarning::MetadataLossRiskCrossVolume { detail }],
        });
    }

    // Step 4: Persist cross-device & uniquely named staging_path write-ahead.
    let staging_name = format!(".filesmate-stage-{op_id}");
    let staging_path = dst_parent.join(&staging_name);
    hooks.on_enter_cross_device(&staging_path)?;

    // Step 5: Exclusively create staging file in pinned dst_dir and record staging_identity immediately.
    let mut staging_file = dst_dir.create_staging_file(&staging_name)?;
    let staging_identity = staging_file.cached_identity().clone();
    hooks.on_staging_created(&staging_identity)?;

    // Step 6 & 7: Stream copy src_handle -> staging_handle, apply timestamps/permissions (failing on error!),
    // best-effort preserve download-origin metadata, and sync_all().
    let (copied_bytes, copy_warnings) = match src_file.copy_to_staging(&mut staging_file) {
        Ok(res) => res,
        Err(err) => {
            return Err(cleanup_staging_or_escalate(
                &dst_dir,
                staging_file,
                &staging_name,
                &staging_identity,
                op_id,
                err,
            ));
        }
    };
    for w in &copy_warnings {
        tracing::warn!(warning = ?w, "cross-volume download-origin metadata warning");
    }

    // Step 8: Seek(0) & re-read staging_handle, assert identity == staging_identity and BLAKE3 == expected_source_blake3.
    let live_stage_id = staging_file.live_identity()?;
    if live_stage_id != staging_identity {
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path: target_dest_path.to_path_buf(),
            dest_identity: None,
            is_cross_device: true,
            conflict_reason: "staging_identity_mismatch_after_copy".into(),
            warnings: copy_warnings,
        });
    }
    let (staged_blake3, staged_bytes) = staging_file.compute_blake3()?;
    if staged_blake3 != expected_source_blake3 || staged_bytes != copied_bytes {
        let conflict_reason = match delete_verified_staging_file(
            &dst_dir,
            staging_file,
            &staging_name,
            &staging_identity,
            op_id,
        ) {
            Ok(()) => "staging_blake3_verification_failed".into(),
            Err(clean_err) => {
                format!("staging_blake3_verification_failed (cleanup_failed: {clean_err})")
            }
        };
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path: target_dest_path.to_path_buf(),
            dest_identity: None,
            is_cross_device: true,
            conflict_reason,
            warnings: copy_warnings,
        });
    }

    // Step 9 & 10: Atomic handle-based no-clobber publish staging -> final_dest_path.
    let mut attempt = initial_attempt;
    let mut race_retries = 0u32;
    let final_dest_path;
    let final_dest_name;

    loop {
        let Some(suffix) = collision_suffix_for_attempt(attempt, collision_strategy) else {
            let orig_err = if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                match delete_verified_staging_file(
                    &dst_dir,
                    staging_file,
                    &staging_name,
                    &staging_identity,
                    op_id,
                ) {
                    Ok(()) => {
                        return Ok(MoveOutcome::CollisionSkipped {
                            occupied_path: target_dest_path.to_path_buf(),
                        });
                    }
                    Err(clean_err) => {
                        return Err(AppError::ManualReviewRequired(format!(
                            "staging cleanup failed after NoSuffixFailClosed collision: {clean_err}"
                        )));
                    }
                }
            } else {
                AppError::CollisionUnresolved(target_dest_path.display().to_string())
            };
            return Err(cleanup_staging_or_escalate(
                &dst_dir,
                staging_file,
                &staging_name,
                &staging_identity,
                op_id,
                orig_err,
            ));
        };

        let validated_path = if preserve_exact_first_attempt && attempt == 0 {
            dst_parent.join(&raw_dst_name)
        } else {
            match validate_dest_path_with_suffix(
                &dst_parent,
                &base_sanitized,
                &suffix,
                PathCapMode::CurrentOs,
            ) {
                Ok(p) => p,
                Err(reason) => {
                    let orig_err = AppError::PathProtected {
                        path: dst_parent
                            .join(format!(
                                "{}{}{}",
                                base_sanitized.stem, suffix, base_sanitized.ext_with_dot
                            ))
                            .to_string_lossy()
                            .into_owned(),
                        reason,
                    };
                    return Err(cleanup_staging_or_escalate(
                        &dst_dir,
                        staging_file,
                        &staging_name,
                        &staging_identity,
                        op_id,
                        orig_err,
                    ));
                }
            }
        };
        let validated_name = validated_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| AppError::Internal("validated destination missing filename".into()))?
            .to_string();

        match dst_dir.probe_child(&validated_name, allow_cloud) {
            Ok(ChildProbe::Absent) => {}
            Ok(_) => {
                if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                    delete_verified_staging_file(
                        &dst_dir,
                        staging_file,
                        &staging_name,
                        &staging_identity,
                        op_id,
                    )
                    .map_err(|clean_err| {
                        AppError::ManualReviewRequired(format!(
                            "staging cleanup failed after collision skip: {clean_err}"
                        ))
                    })?;
                    return Ok(MoveOutcome::CollisionSkipped {
                        occupied_path: validated_path,
                    });
                }
                attempt += 1;
                continue;
            }
            Err(err) => {
                return Err(cleanup_staging_or_escalate(
                    &dst_dir,
                    staging_file,
                    &staging_name,
                    &staging_identity,
                    op_id,
                    err,
                ));
            }
        }

        // Write-ahead commit candidate dest_path before every publish attempt.
        if let Err(err) = hooks.on_candidate_dest(&validated_path) {
            return Err(cleanup_staging_or_escalate(
                &dst_dir,
                staging_file,
                &staging_name,
                &staging_identity,
                op_id,
                err,
            ));
        }

        if config.is_simulate_unsupported_fs() {
            return Err(cleanup_staging_or_escalate(
                &dst_dir,
                staging_file,
                &staging_name,
                &staging_identity,
                op_id,
                AppError::UnsupportedFilesystem(
                    "simulated filesystem lacking atomic no-clobber staging publish".into(),
                ),
            ));
        }

        config.run_before_rename(&dst_parent, &validated_name);

        match staging_file.rename_no_clobber_into(
            &dst_dir,
            &staging_name,
            &dst_dir,
            &validated_name,
        ) {
            Ok(RenameOutcome::Renamed) => {
                hooks.on_mutation_published();
                final_dest_path = validated_path;
                final_dest_name = validated_name;
                break;
            }
            Ok(RenameOutcome::AlreadyExists) => {
                if collision_strategy == CollisionStrategy::NoSuffixFailClosed {
                    delete_verified_staging_file(
                        &dst_dir,
                        staging_file,
                        &staging_name,
                        &staging_identity,
                        op_id,
                    )
                    .map_err(|clean_err| {
                        AppError::ManualReviewRequired(format!(
                            "staging cleanup failed after concurrent collision skip: {clean_err}"
                        ))
                    })?;
                    return Ok(MoveOutcome::CollisionSkipped {
                        occupied_path: validated_path,
                    });
                }
                race_retries += 1;
                if race_retries > MAX_CONCURRENT_RACE_RETRIES {
                    return Err(cleanup_staging_or_escalate(
                        &dst_dir,
                        staging_file,
                        &staging_name,
                        &staging_identity,
                        op_id,
                        AppError::CollisionUnresolved(format!(
                            "exceeded {MAX_CONCURRENT_RACE_RETRIES} publish collision retries"
                        )),
                    ));
                }
                attempt += 1;
                continue;
            }
            Ok(RenameOutcome::CrossDevice) => {
                return Err(cleanup_staging_or_escalate(
                    &dst_dir,
                    staging_file,
                    &staging_name,
                    &staging_identity,
                    op_id,
                    AppError::Internal(
                        "staging file and destination unexpectedly reported CrossDevice".into(),
                    ),
                ));
            }
            Err(err) => {
                return Err(cleanup_staging_or_escalate(
                    &dst_dir,
                    staging_file,
                    &staging_name,
                    &staging_identity,
                    op_id,
                    err,
                ));
            }
        }
    }

    drop(staging_file);

    // Step 11 (B8): fsync(pinned dst_dir); open dest_path via pinned dst_dir with read-lock sharing
    // (Windows: FILE_SHARE_READ ONLY, omitting write/delete sharing; Linux: pinned O_NOFOLLOW fd)
    // and KEEP `published_file` OPEN through Step 12 WAL commit AND Step 13/14 source retirement!
    dst_dir.fsync()?;
    let mut published_file = dst_dir.open_file_read_locked(&final_dest_name, allow_cloud)?;
    let dest_identity = published_file.live_identity()?;
    if dest_identity != staging_identity {
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path,
            dest_identity: Some(dest_identity),
            is_cross_device: true,
            conflict_reason: "published_dest_identity_mismatch_staging".into(),
            warnings: copy_warnings,
        });
    }
    let (pub_blake3, _) = published_file.compute_blake3()?;
    if pub_blake3 != expected_source_blake3 {
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path,
            dest_identity: Some(dest_identity),
            is_cross_device: true,
            conflict_reason: "published_dest_blake3_mismatch_staging".into(),
            warnings: copy_warnings,
        });
    }

    // Step 12: WAL commit staging_committed = 1, dest_path, dest_identity (= staging_identity).
    hooks.on_staging_committed(&final_dest_path, &dest_identity)?;

    // Optional test hook right before final destination/source verification & retirement (Step 13).
    config.run_before_source_retire(source_path);

    // B8: Re-verify STILL-OPEN `published_file` identity == `staging_identity`,
    // `BLAKE3(published_file) == expected_source_blake3`, and directory entry binding
    // immediately before retiring source!
    let dest_still_intact = published_file
        .live_identity()
        .is_ok_and(|id| id == staging_identity)
        && published_file
            .compute_blake3()
            .is_ok_and(|(hash, _)| hash == expected_source_blake3)
        && dst_dir
            .verify_child_file_identity(&final_dest_name, &staging_identity)
            .unwrap_or(false);
    if !dest_still_intact {
        return Ok(MoveOutcome::NeedsManualReview {
            final_dest_path,
            dest_identity: Some(dest_identity),
            is_cross_device: true,
            conflict_reason: "published_dest_verification_failed_before_retire".into(),
            warnings: copy_warnings,
        });
    }

    // Step 13 & 14: Final Source Verification & Fail-Closed Retirement while `published_file`
    // remains open and revalidated with two-phase SurvivingCopyChecks (B8)!
    let linux_seams = config.linux_retire_seams();
    let mut on_retire_path = |retire_path: &Path| hooks.on_retire_path_prepared(retire_path);
    let published_stat = published_file.live_stat()?;
    let published_cell = std::cell::RefCell::new(published_file);
    let mut verify_full = || -> bool {
        let mut pf = published_cell.borrow_mut();
        pf.live_identity().is_ok_and(|id| id == staging_identity)
            && pf
                .compute_blake3()
                .is_ok_and(|(hash, _)| hash == expected_source_blake3)
            && dst_dir
                .verify_child_file_identity(&final_dest_name, &staging_identity)
                .unwrap_or(false)
    };
    let mut verify_fast = || -> bool {
        let pf = published_cell.borrow();
        pf.live_stat().is_ok_and(|st| {
            st.identity == staging_identity
                && st.size == published_stat.size
                && st.mtime_ns == published_stat.mtime_ns
        }) && dst_dir
            .verify_child_file_identity(&final_dest_name, &staging_identity)
            .unwrap_or(false)
    };
    let mut surviving = SurvivingCopyChecks {
        verify_full: &mut verify_full,
        verify_fast: &mut verify_fast,
    };
    let retire_res = retire_source_after_cross_volume(
        src_file,
        &src_dir,
        expected_source_identity,
        expected_source_blake3,
        op_id,
        &mut on_retire_path,
        &mut surviving,
        &linux_seams,
    )?;

    // Only release `published_file` AFTER source retirement completes.
    drop(published_cell);

    match retire_res {
        RetireOutcome::Retired => Ok(MoveOutcome::Committed {
            final_dest_path,
            dest_identity,
            is_cross_device: true,
            used_collision_suffix: attempt > 0,
            warnings: copy_warnings,
        }),
        RetireOutcome::PreservedNeedsReview { reason } => Ok(MoveOutcome::NeedsManualReview {
            final_dest_path,
            dest_identity: Some(dest_identity),
            is_cross_device: true,
            conflict_reason: reason,
            warnings: copy_warnings,
        }),
    }
}

/// Clean up a verified staging file on error; if cleanup fails for ANY reason (including
/// `ManualReviewRequired` after Linux quarantine mutation), escalate the error to
/// `AppError::ManualReviewRequired` so callers NEVER mark the op `failed` and strand staging! (B10/B11)
fn cleanup_staging_or_escalate(
    dst_dir: &PinnedDir,
    staging_file: PinnedFile,
    staging_name: &str,
    staging_identity: &FileIdentity,
    op_id: &str,
    original_err: AppError,
) -> AppError {
    match delete_verified_staging_file(dst_dir, staging_file, staging_name, staging_identity, op_id)
    {
        Ok(()) => original_err,
        Err(clean_err) => AppError::ManualReviewRequired(format!(
            "operation failed ({original_err}), and staging cleanup also failed ({clean_err}); preserving staging state for manual review"
        )),
    }
}

fn extract_utf8_filename(path: &Path) -> Result<String, AppError> {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned)
        .ok_or_else(|| AppError::PathProtected {
            path: path.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::InvalidUtf8Filename,
        })
}

fn open_parent_relative_or_root(
    possible_ancestor: Option<&PinnedDir>,
    target_path: &Path,
    allow_hydrated_cloud: bool,
) -> Result<(PinnedDir, String), AppError> {
    let parent = target_path.parent().ok_or_else(|| {
        AppError::ValidationError(format!(
            "path has no parent directory: {}",
            target_path.display()
        ))
    })?;
    let name = extract_utf8_filename(target_path)?;
    if let Some(anc) = possible_ancestor
        && let Some(rel) = relative_subpath_under(anc.path(), parent)
    {
        let pinned = anc.open_descendant_dir(&rel, allow_hydrated_cloud)?;
        return Ok((pinned, name));
    }
    let pinned = PinnedDir::open_trusted_root(parent, allow_hydrated_cloud)?;
    Ok((pinned, name))
}
