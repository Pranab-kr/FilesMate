use std::env;
use std::path::{Component, Path, PathBuf};

use directories::{BaseDirs, UserDirs};

use crate::config::AppPaths;
use crate::domain::{
    AppError, RoutingDecision, SafetyBlockReason, SafetyCheckResult, SafetyWarning, WatchMode,
};
use crate::safety::reparse::{ChildProbe, ExistingPrefix, PinnedDir};

const LINUX_PROTECTED_OS_SUBTREES: &[&str] = &[
    "/bin",
    "/sbin",
    "/usr",
    "/etc",
    "/lib",
    "/lib64",
    "/boot",
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/var",
    "/opt",
    "/srv",
    "/root",
    "/snap",
    "/nix",
    "/lost+found",
];

const WINDOWS_PROTECTED_SYSTEM_SUBDIRS: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "recovery",
    "$recycle.bin",
    "system volume information",
    r"users\default",
    "perflogs",
];

const WINDOWS_ANY_DRIVE_PROTECTED_SUBDIRS: &[&str] = &["$recycle.bin", "system volume information"];

const WEAK_PROJECT_MARKERS: &[&str] = &[
    "package.json",
    "Makefile",
    "pyproject.toml",
    "Cargo.toml",
    "go.mod",
    "CMakeLists.txt",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "flake.nix",
    "composer.json",
    "Gemfile",
    "mix.exs",
    "deno.json",
    "deno.jsonc",
    "bun.lock",
    "bun.lockb",
    "pubspec.yaml",
    "stack.yaml",
    "Package.swift",
];

const COMPANION_SOURCE_DIRS: &[&str] = &[
    "src",
    "lib",
    "app",
    "cmd",
    "Sources",
    "tests",
    "node_modules",
];

const COMPANION_LOCKFILES: &[&str] = &[
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "Cargo.lock",
    "poetry.lock",
    "uv.lock",
    "composer.lock",
    "Gemfile.lock",
    "mix.lock",
    "deno.lock",
    "pubspec.lock",
];

#[derive(Debug, Clone)]
pub struct FileSafetyEnvironment {
    pub home_dir: Option<PathBuf>,
    pub extra_app_data_subtrees: Vec<PathBuf>,
    pub extra_sensitive_subtrees: Vec<PathBuf>,
    pub downloads_dir: Option<PathBuf>,
    pub desktop_dir: Option<PathBuf>,
}

impl FileSafetyEnvironment {
    /// Resolve real OS user directories (`BaseDirs` / `UserDirs`) for production enforcement.
    pub fn from_system() -> Self {
        let base = BaseDirs::new();
        let user = UserDirs::new();

        let home_dir = base.as_ref().map(|b| b.home_dir().to_path_buf());
        let mut extra_app_data_subtrees = Vec::new();
        let mut extra_sensitive_subtrees = Vec::new();

        if let Some(b) = &base {
            #[cfg(windows)]
            {
                extra_app_data_subtrees.push(b.config_dir().to_path_buf()); // %APPDATA%
                extra_app_data_subtrees.push(b.data_local_dir().to_path_buf()); // %LOCALAPPDATA%
            }
            #[cfg(not(windows))]
            {
                extra_app_data_subtrees.push(b.config_dir().to_path_buf()); // $XDG_CONFIG_HOME
                extra_app_data_subtrees.push(b.data_dir().to_path_buf()); // $XDG_DATA_HOME
                extra_app_data_subtrees.push(b.cache_dir().to_path_buf()); // $XDG_CACHE_HOME
                if let Some(state) = b.state_dir() {
                    extra_app_data_subtrees.push(state.to_path_buf());
                } else {
                    extra_app_data_subtrees.push(b.home_dir().join(".local").join("state"));
                }
            }

            let h = b.home_dir();
            extra_sensitive_subtrees.push(h.join(".ssh"));
            extra_sensitive_subtrees.push(h.join(".gnupg"));
            #[cfg(not(windows))]
            {
                extra_sensitive_subtrees.push(h.join(".mozilla"));
                extra_sensitive_subtrees.push(h.join(".thunderbird"));
                extra_sensitive_subtrees.push(h.join(".cargo"));
                extra_sensitive_subtrees.push(h.join(".rustup"));
            }
        }

        let downloads_dir = user
            .as_ref()
            .and_then(|u| u.download_dir().map(PathBuf::from));
        let desktop_dir = user
            .as_ref()
            .and_then(|u| u.desktop_dir().map(PathBuf::from));

        Self {
            home_dir,
            extra_app_data_subtrees,
            extra_sensitive_subtrees,
            downloads_dir,
            desktop_dir,
        }
    }
}

/// Pinned directory handle returned alongside an allowed `check_destination_with_anchor` result
/// so execution keeps the exact policy-validated destination parent (or deepest existing ancestor)
/// open and binds its `FileIdentity` from policy validation through mkdir & move execution (B2/B6).
#[derive(Debug)]
pub struct ValidatedDestAnchor {
    pub pinned_dir: PinnedDir,
    pub parent_exists: bool,
}

/// Core pre-flight filesystem safety gate enforcing Invariants 2 & 3 (SAFETY_AND_UNDO.md).
#[derive(Debug, Clone)]
pub struct FileSafety {
    app_paths: AppPaths,
    env: FileSafetyEnvironment,
    allow_hydrated_cloud_files: bool,
    max_depth: usize,
}

impl FileSafety {
    pub fn new(app_paths: AppPaths) -> Self {
        Self {
            app_paths,
            env: FileSafetyEnvironment::from_system(),
            allow_hydrated_cloud_files: false,
            max_depth: 1,
        }
    }

    pub fn with_environment(app_paths: AppPaths, env: FileSafetyEnvironment) -> Self {
        Self {
            app_paths,
            env,
            allow_hydrated_cloud_files: false,
            max_depth: 1,
        }
    }

    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth.max(1);
        self
    }

    pub fn with_allow_hydrated_cloud_files(mut self, allow: bool) -> Self {
        self.allow_hydrated_cloud_files = allow;
        self
    }

    pub fn app_paths(&self) -> &AppPaths {
        &self.app_paths
    }

    pub fn environment(&self) -> &FileSafetyEnvironment {
        &self.env
    }

    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    pub fn allow_hydrated_cloud_files(&self) -> bool {
        self.allow_hydrated_cloud_files
    }

    /// Enforce `QueueOnly` precedence (Invariant 3): a folder in `QueueOnly` mode NEVER auto-applies,
    /// even when a rule sets `auto_apply = true` or calibrated confidence exceeds threshold.
    pub fn enforce_watch_mode(mode: WatchMode, candidate: RoutingDecision) -> RoutingDecision {
        match (mode, candidate) {
            (WatchMode::QueueOnly, RoutingDecision::AutoApply) => RoutingDecision::HoldForReview,
            (_, decision) => decision,
        }
    }

    /// Returns `true` if `path` itself matches a standalone weak project marker flagged in
    /// `safety_result.warnings` (so callers can hold e.g. `Downloads/package.json` for review
    /// rather than auto-moving it, while still organizing unrelated files in `Downloads`).
    pub fn is_uncertain_project_marker_path(
        path: &Path,
        safety_result: &SafetyCheckResult,
    ) -> bool {
        safety_result.warnings.iter().any(|w| match w {
            SafetyWarning::UncertainProjectMarker {
                path: marker_path, ..
            } => paths_equal_normalized(path, Path::new(marker_path)),
            _ => false,
        })
    }

    /// Combined routing enforcement applying `FileSafety` block status, standalone weak-marker
    /// hold-for-review, and `WatchMode::QueueOnly` precedence.
    pub fn enforce_routing(
        mode: WatchMode,
        candidate: RoutingDecision,
        path: &Path,
        safety_result: &SafetyCheckResult,
    ) -> RoutingDecision {
        if !safety_result.allowed {
            return RoutingDecision::BlockedSafety;
        }
        if candidate == RoutingDecision::AutoApply
            && Self::is_uncertain_project_marker_path(path, safety_result)
        {
            return RoutingDecision::HoldForReview;
        }
        Self::enforce_watch_mode(mode, candidate)
    }

    /// Validate a candidate watched/target root directory before registering or scanning it.
    pub fn check_watch_root(&self, root: &Path) -> SafetyCheckResult {
        let Some(root_str) = root.to_str() else {
            return SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new());
        };

        // 1. Root-only denylist (exact match only — never prefix-block descendants!)
        if let Some(matched_root) = match_root_only_denylist(root_str) {
            return SafetyCheckResult::block(
                SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                Vec::new(),
            );
        }

        // 2. Reject relative paths and unresolved `..` traversal components fail-closed.
        if !is_absolute_cross_os(root_str) || has_parent_dir_component(root_str) {
            return SafetyCheckResult::block(
                SafetyBlockReason::PathEscapesAuthorizedRoot,
                Vec::new(),
            );
        }

        // 3. Protected AppData & OS subtrees (component-wise prefix match)
        if let Some(block) = self.check_protected_subtrees(root) {
            return SafetyCheckResult::block(block, Vec::new());
        }

        // 4. Dotfile component check
        if has_dotfile_component(root) {
            return SafetyCheckResult::block(SafetyBlockReason::HiddenOrSystemFile, Vec::new());
        }

        let mut warnings = Vec::new();

        // 5. Fail-closed ancestor & directory verification on native OS paths (rejects
        // intermediate/leaf symlinks, junctions, broken reparse points, non-dirs, hidden/system
        // attrs, Windows 8.3/SUBST aliases, and unexpected open/permission errors — NEVER fails open!).
        if is_native_os_absolute_path(root) {
            match PinnedDir::verify_existing_ancestors_with_chain(
                root,
                self.allow_hydrated_cloud_files,
            ) {
                Ok((ExistingPrefix::Full(pin), ancestors)) => {
                    if let Some(block) = self.check_canonical_pinned_dir(&pin, &[]) {
                        return SafetyCheckResult::block(block, warnings);
                    }
                    match pin.is_hidden_or_system() {
                        Ok(true) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::HiddenOrSystemFile,
                                warnings,
                            );
                        }
                        Ok(false) => {}
                        Err(_) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::FileLockedOrUnsettled,
                                warnings,
                            );
                        }
                    }
                    if let Err(reason) =
                        self.check_code_project_pinned(&pin, &ancestors, true, &mut warnings)
                    {
                        return SafetyCheckResult::block(reason, warnings);
                    }
                }
                Ok((
                    ExistingPrefix::Partial {
                        deepest_dir,
                        remaining,
                    },
                    ancestors,
                )) => {
                    if let Some(block) = self.check_canonical_pinned_dir(&deepest_dir, &remaining) {
                        return SafetyCheckResult::block(block, warnings);
                    }
                    if let Err(reason) = self.check_code_project_pinned(
                        &deepest_dir,
                        &ancestors,
                        false,
                        &mut warnings,
                    ) {
                        return SafetyCheckResult::block(reason, warnings);
                    }
                }
                Err(AppError::PathProtected { reason, .. }) => {
                    return SafetyCheckResult::block(reason, warnings);
                }
                Err(_) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::FileLockedOrUnsettled,
                        warnings,
                    );
                }
            }
        }

        SafetyCheckResult::allow(warnings)
    }

    /// Validate a single source file `path` strictly within `watched_root` (Invariant 2 + 3 + 4).
    pub fn check_path(&self, path: &Path, watched_root: &Path) -> SafetyCheckResult {
        let Some(path_str) = path.to_str() else {
            return SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new());
        };
        let Some(root_str) = watched_root.to_str() else {
            return SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new());
        };

        // 1. Validate root-only, absolute/no-`..`, watched_root, and protected subtrees.
        if let Some(matched_root) = match_root_only_denylist(path_str) {
            return SafetyCheckResult::block(
                SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                Vec::new(),
            );
        }
        if !is_absolute_cross_os(path_str)
            || has_parent_dir_component(path_str)
            || !is_absolute_cross_os(root_str)
            || has_parent_dir_component(root_str)
        {
            return SafetyCheckResult::block(
                SafetyBlockReason::PathEscapesAuthorizedRoot,
                Vec::new(),
            );
        }
        let root_check = self.check_watch_root(watched_root);
        if !root_check.allowed {
            return root_check;
        }
        if let Some(block) = self.check_protected_subtrees(path) {
            return SafetyCheckResult::block(block, root_check.warnings);
        }

        // 2. Check path containment inside watched_root (rejecting '..' escapes).
        let Some(rel_components) = relative_components_within(path, watched_root) else {
            return SafetyCheckResult::block(
                SafetyBlockReason::PathEscapesAuthorizedRoot,
                root_check.warnings,
            );
        };
        if rel_components.is_empty() {
            return SafetyCheckResult::block(
                SafetyBlockReason::NotRegularFile,
                root_check.warnings,
            );
        }

        // 3. Enforce max_depth (default = 1: loose top-level files only).
        if rel_components.len() > self.max_depth {
            return SafetyCheckResult::block(
                SafetyBlockReason::NotTopLevelLooseFile,
                root_check.warnings,
            );
        }

        // 4. Dotfile check on any component of path.
        if has_dotfile_component(path) {
            return SafetyCheckResult::block(
                SafetyBlockReason::HiddenOrSystemFile,
                root_check.warnings,
            );
        }

        // 5. Handle-based anti-TOCTOU verification on native OS paths (fail-closed!).
        let mut warnings = root_check.warnings;
        if is_native_os_absolute_path(watched_root) {
            let (root_pin, mut ancestor_chain) =
                match PinnedDir::verify_existing_ancestors_with_chain(
                    watched_root,
                    self.allow_hydrated_cloud_files,
                ) {
                    Ok((ExistingPrefix::Full(dir), ancestors)) => (dir, ancestors),
                    Ok((ExistingPrefix::Partial { .. }, _)) => {
                        return SafetyCheckResult::allow(warnings);
                    }
                    Err(AppError::PathProtected { reason, .. }) => {
                        return SafetyCheckResult::block(reason, warnings);
                    }
                    Err(_) => {
                        return SafetyCheckResult::block(
                            SafetyBlockReason::FileLockedOrUnsettled,
                            warnings,
                        );
                    }
                };

            if let Some(block) = self.check_canonical_pinned_dir(&root_pin, &rel_components) {
                return SafetyCheckResult::block(block, warnings);
            }

            let mut cur_dir = root_pin;
            for (seg_idx, seg) in rel_components[..rel_components.len() - 1]
                .iter()
                .enumerate()
            {
                match cur_dir.open_descendant_dir(Path::new(seg), self.allow_hydrated_cloud_files) {
                    Ok(next_dir) => {
                        if let Some(block) = self
                            .check_canonical_pinned_dir(&next_dir, &rel_components[seg_idx + 1..])
                        {
                            return SafetyCheckResult::block(block, warnings);
                        }
                        match next_dir.is_hidden_or_system() {
                            Ok(true) => {
                                return SafetyCheckResult::block(
                                    SafetyBlockReason::HiddenOrSystemFile,
                                    warnings,
                                );
                            }
                            Ok(false) => {}
                            Err(_) => {
                                return SafetyCheckResult::block(
                                    SafetyBlockReason::FileLockedOrUnsettled,
                                    warnings,
                                );
                            }
                        }
                        ancestor_chain.push(cur_dir);
                        if let Err(reason) = self.check_code_project_pinned(
                            &next_dir,
                            &ancestor_chain,
                            false,
                            &mut warnings,
                        ) {
                            return SafetyCheckResult::block(reason, warnings);
                        }
                        cur_dir = next_dir;
                    }
                    Err(AppError::PathProtected { reason, .. }) => {
                        return SafetyCheckResult::block(reason, warnings);
                    }
                    Err(AppError::FileNotFound(_)) => {
                        return SafetyCheckResult::allow(warnings);
                    }
                    Err(_) => {
                        return SafetyCheckResult::block(
                            SafetyBlockReason::FileLockedOrUnsettled,
                            warnings,
                        );
                    }
                }
            }

            let leaf_name = &rel_components[rel_components.len() - 1];
            match cur_dir.probe_child(leaf_name, self.allow_hydrated_cloud_files) {
                Ok(ChildProbe::Absent) => {}
                Ok(ChildProbe::RegularFile(pinned_file)) => match pinned_file.live_stat() {
                    Ok(stat) if stat.is_hidden_or_system => {
                        return SafetyCheckResult::block(
                            SafetyBlockReason::HiddenOrSystemFile,
                            warnings,
                        );
                    }
                    Ok(_) => {}
                    Err(_) => {
                        return SafetyCheckResult::block(
                            SafetyBlockReason::FileLockedOrUnsettled,
                            warnings,
                        );
                    }
                },
                Ok(ChildProbe::Directory { .. }) | Ok(ChildProbe::OtherNonRegular) => {
                    return SafetyCheckResult::block(SafetyBlockReason::NotRegularFile, warnings);
                }
                Ok(ChildProbe::SymlinkOrReparse { detail }) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::SymlinkOrReparsePoint { detail },
                        warnings,
                    );
                }
                Ok(ChildProbe::CloudPlaceholderDehydrated) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::CloudPlaceholderDehydrated,
                        warnings,
                    );
                }
                Err(AppError::FileLocked(_)) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::FileLockedOrUnsettled,
                        warnings,
                    );
                }
                Err(AppError::PathProtected { reason, .. }) => {
                    return SafetyCheckResult::block(reason, warnings);
                }
                Err(_) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::FileLockedOrUnsettled,
                        warnings,
                    );
                }
            }
        }

        SafetyCheckResult::allow(warnings)
    }

    /// Validate a candidate destination file path before creating subdirectories or moving a file
    /// into it (B5). Validates destination parent & full path against:
    /// - root-only denylist
    /// - protected OS & AppData subtrees
    /// - unresolved `..` / relative paths / path escape outside `watched_root` (unless strictly
    ///   inside an explicitly supplied `authorized_target_root` that itself passes `check_watch_root`)
    /// - hidden dot-directories and Windows HIDDEN/SYSTEM destination directories
    /// - code-project roots along existing ancestors
    /// - reparse-point / symlink ancestors (fail-closed!)
    pub fn check_destination(
        &self,
        dest_path: &Path,
        watched_root: &Path,
        authorized_target_root: Option<&Path>,
    ) -> SafetyCheckResult {
        self.check_destination_with_anchor(dest_path, watched_root, authorized_target_root)
            .0
    }

    /// Validate a destination path AND return the pinned `ValidatedDestAnchor` (keeping the exact
    /// verified destination parent or deepest existing ancestor open so callers can bind directory
    /// `FileIdentity` across validation -> mkdir -> move execution, B2/B6).
    pub fn check_destination_with_anchor(
        &self,
        dest_path: &Path,
        watched_root: &Path,
        authorized_target_root: Option<&Path>,
    ) -> (SafetyCheckResult, Option<ValidatedDestAnchor>) {
        let Some(dest_str) = dest_path.to_str() else {
            return (
                SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new()),
                None,
            );
        };
        let Some(watched_str) = watched_root.to_str() else {
            return (
                SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new()),
                None,
            );
        };
        if let Some(target_root) = authorized_target_root
            && target_root.to_str().is_none()
        {
            return (
                SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new()),
                None,
            );
        }

        // 1. Root-only denylist on full destination path and its parent.
        if let Some(matched_root) = match_root_only_denylist(dest_str) {
            return (
                SafetyCheckResult::block(
                    SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                    Vec::new(),
                ),
                None,
            );
        }

        // 2. Reject relative paths and unresolved `..` traversal components fail-closed.
        if !is_absolute_cross_os(dest_str)
            || has_parent_dir_component(dest_str)
            || !is_absolute_cross_os(watched_str)
            || has_parent_dir_component(watched_str)
        {
            return (
                SafetyCheckResult::block(SafetyBlockReason::PathEscapesAuthorizedRoot, Vec::new()),
                None,
            );
        }
        if let Some(target_root) = authorized_target_root {
            let target_str = target_root.to_str().unwrap_or("");
            if !is_absolute_cross_os(target_str) || has_parent_dir_component(target_str) {
                return (
                    SafetyCheckResult::block(
                        SafetyBlockReason::PathEscapesAuthorizedRoot,
                        Vec::new(),
                    ),
                    None,
                );
            }
        }

        let Some(dest_parent) = dest_path.parent() else {
            return (
                SafetyCheckResult::block(SafetyBlockReason::PathEscapesAuthorizedRoot, Vec::new()),
                None,
            );
        };
        if let Some(parent_str) = dest_parent.to_str()
            && let Some(matched_root) = match_root_only_denylist(parent_str)
        {
            return (
                SafetyCheckResult::block(
                    SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                    Vec::new(),
                ),
                None,
            );
        }

        // 3. Protected OS & AppData subtrees on both full path and parent directory.
        if let Some(block) = self.check_protected_subtrees(dest_path) {
            return (SafetyCheckResult::block(block, Vec::new()), None);
        }
        if let Some(block) = self.check_protected_subtrees(dest_parent) {
            return (SafetyCheckResult::block(block, Vec::new()), None);
        }

        // 4. Validate watched_root first.
        let watched_check = self.check_watch_root(watched_root);
        if !watched_check.allowed {
            return (watched_check, None);
        }

        // 5. Enforce containment inside `watched_root` or an explicitly `authorized_target_root`
        // (which MUST itself pass `check_watch_root`).
        let (effective_root, rel_components, mut warnings) =
            if let Some(rel) = relative_components_within(dest_path, watched_root) {
                if rel.is_empty() {
                    return (
                        SafetyCheckResult::block(
                            SafetyBlockReason::NotRegularFile,
                            watched_check.warnings,
                        ),
                        None,
                    );
                }
                (watched_root, rel, watched_check.warnings)
            } else if let Some(target_root) = authorized_target_root {
                let target_check = self.check_watch_root(target_root);
                if !target_check.allowed {
                    return (target_check, None);
                }
                let Some(rel) = relative_components_within(dest_path, target_root) else {
                    return (
                        SafetyCheckResult::block(
                            SafetyBlockReason::PathEscapesAuthorizedRoot,
                            target_check.warnings,
                        ),
                        None,
                    );
                };
                if rel.is_empty() {
                    return (
                        SafetyCheckResult::block(
                            SafetyBlockReason::NotRegularFile,
                            target_check.warnings,
                        ),
                        None,
                    );
                }
                let mut combined = watched_check.warnings;
                for w in target_check.warnings {
                    if !combined.contains(&w) {
                        combined.push(w);
                    }
                }
                (target_root, rel, combined)
            } else {
                return (
                    SafetyCheckResult::block(
                        SafetyBlockReason::PathEscapesAuthorizedRoot,
                        watched_check.warnings,
                    ),
                    None,
                );
            };

        // 6. Block dotfiles & hidden directories anywhere in destination path.
        if has_dotfile_component(dest_path) {
            return (
                SafetyCheckResult::block(SafetyBlockReason::HiddenOrSystemFile, warnings),
                None,
            );
        }

        // 7. Handle-relative traversal from `effective_root` through existing destination
        // ancestors, checking canonical aliases, reparse points, hidden/system dirs, code projects,
        // and leaf safety strictly via pinned handles, returning the pinned anchor handle!
        let mut anchor = None;
        if is_native_os_absolute_path(effective_root) {
            let (mut cur_dir, mut ancestor_chain) =
                match PinnedDir::verify_existing_ancestors_with_chain(
                    effective_root,
                    self.allow_hydrated_cloud_files,
                ) {
                    Ok((ExistingPrefix::Full(dir), ancestors)) => (dir, ancestors),
                    Ok((
                        ExistingPrefix::Partial {
                            deepest_dir,
                            remaining,
                        },
                        _,
                    )) => {
                        let mut tail = remaining;
                        tail.extend(rel_components.iter().cloned());
                        if let Some(block) = self.check_canonical_pinned_dir(&deepest_dir, &tail) {
                            return (SafetyCheckResult::block(block, warnings), None);
                        }
                        return (
                            SafetyCheckResult::allow(warnings),
                            Some(ValidatedDestAnchor {
                                pinned_dir: deepest_dir,
                                parent_exists: false,
                            }),
                        );
                    }
                    Err(AppError::PathProtected { reason, .. }) => {
                        return (SafetyCheckResult::block(reason, warnings), None);
                    }
                    Err(_) => {
                        return (
                            SafetyCheckResult::block(
                                SafetyBlockReason::FileLockedOrUnsettled,
                                warnings,
                            ),
                            None,
                        );
                    }
                };

            if let Some(block) = self.check_canonical_pinned_dir(&cur_dir, &rel_components) {
                return (SafetyCheckResult::block(block, warnings), None);
            }

            let mut dest_parent_exists = true;
            for (seg_idx, seg) in rel_components[..rel_components.len() - 1]
                .iter()
                .enumerate()
            {
                match cur_dir.open_descendant_dir(Path::new(seg), self.allow_hydrated_cloud_files) {
                    Ok(next_dir) => {
                        if let Some(block) = self
                            .check_canonical_pinned_dir(&next_dir, &rel_components[seg_idx + 1..])
                        {
                            return (SafetyCheckResult::block(block, warnings), None);
                        }
                        match next_dir.is_hidden_or_system() {
                            Ok(true) => {
                                return (
                                    SafetyCheckResult::block(
                                        SafetyBlockReason::HiddenOrSystemFile,
                                        warnings,
                                    ),
                                    None,
                                );
                            }
                            Ok(false) => {}
                            Err(_) => {
                                return (
                                    SafetyCheckResult::block(
                                        SafetyBlockReason::FileLockedOrUnsettled,
                                        warnings,
                                    ),
                                    None,
                                );
                            }
                        }
                        ancestor_chain.push(cur_dir);
                        if let Err(reason) = self.check_code_project_pinned(
                            &next_dir,
                            &ancestor_chain,
                            false,
                            &mut warnings,
                        ) {
                            return (SafetyCheckResult::block(reason, warnings), None);
                        }
                        cur_dir = next_dir;
                    }
                    Err(AppError::FileNotFound(_)) => {
                        dest_parent_exists = false;
                        break;
                    }
                    Err(AppError::PathProtected { reason, .. }) => {
                        return (SafetyCheckResult::block(reason, warnings), None);
                    }
                    Err(_) => {
                        return (
                            SafetyCheckResult::block(
                                SafetyBlockReason::FileLockedOrUnsettled,
                                warnings,
                            ),
                            None,
                        );
                    }
                }
            }

            if dest_parent_exists {
                let leaf_name = &rel_components[rel_components.len() - 1];
                match cur_dir.probe_child(leaf_name, self.allow_hydrated_cloud_files) {
                    Ok(ChildProbe::Absent) => {}
                    Ok(ChildProbe::RegularFile(pinned)) => match pinned.live_stat() {
                        Ok(stat) if stat.is_hidden_or_system => {
                            return (
                                SafetyCheckResult::block(
                                    SafetyBlockReason::HiddenOrSystemFile,
                                    warnings,
                                ),
                                None,
                            );
                        }
                        Ok(_) => {}
                        Err(_) => {
                            return (
                                SafetyCheckResult::block(
                                    SafetyBlockReason::FileLockedOrUnsettled,
                                    warnings,
                                ),
                                None,
                            );
                        }
                    },
                    Ok(ChildProbe::Directory { .. }) => {
                        match cur_dir.open_descendant_dir(
                            Path::new(leaf_name),
                            self.allow_hydrated_cloud_files,
                        ) {
                            Ok(dir_pin) => match dir_pin.is_hidden_or_system() {
                                Ok(true) => {
                                    return (
                                        SafetyCheckResult::block(
                                            SafetyBlockReason::HiddenOrSystemFile,
                                            warnings,
                                        ),
                                        None,
                                    );
                                }
                                Ok(false) => {}
                                Err(_) => {
                                    return (
                                        SafetyCheckResult::block(
                                            SafetyBlockReason::FileLockedOrUnsettled,
                                            warnings,
                                        ),
                                        None,
                                    );
                                }
                            },
                            Err(AppError::PathProtected { reason, .. }) => {
                                return (SafetyCheckResult::block(reason, warnings), None);
                            }
                            Err(_) => {
                                return (
                                    SafetyCheckResult::block(
                                        SafetyBlockReason::FileLockedOrUnsettled,
                                        warnings,
                                    ),
                                    None,
                                );
                            }
                        }
                    }
                    Ok(ChildProbe::SymlinkOrReparse { detail }) => {
                        return (
                            SafetyCheckResult::block(
                                SafetyBlockReason::SymlinkOrReparsePoint { detail },
                                warnings,
                            ),
                            None,
                        );
                    }
                    Ok(ChildProbe::CloudPlaceholderDehydrated) => {
                        return (
                            SafetyCheckResult::block(
                                SafetyBlockReason::CloudPlaceholderDehydrated,
                                warnings,
                            ),
                            None,
                        );
                    }
                    Ok(ChildProbe::OtherNonRegular) => {
                        return (
                            SafetyCheckResult::block(SafetyBlockReason::NotRegularFile, warnings),
                            None,
                        );
                    }
                    Err(AppError::PathProtected { reason, .. }) => {
                        return (SafetyCheckResult::block(reason, warnings), None);
                    }
                    Err(_) => {
                        return (
                            SafetyCheckResult::block(
                                SafetyBlockReason::FileLockedOrUnsettled,
                                warnings,
                            ),
                            None,
                        );
                    }
                }
            }

            anchor = Some(ValidatedDestAnchor {
                pinned_dir: cur_dir,
                parent_exists: dest_parent_exists,
            });
        }

        (SafetyCheckResult::allow(warnings), anchor)
    }

    /// Standalone path safety check (used by IPC `check_path_safety` when no `watched_root` is
    /// supplied, and by explicit `trash_file` when called without a watched root).
    /// Strictly fails closed on relative paths, `..` traversal, broken symlinks, and any
    /// ancestor or child probe error!
    pub fn check_standalone_path(&self, path: &Path) -> SafetyCheckResult {
        let Some(path_str) = path.to_str() else {
            return SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, Vec::new());
        };

        if let Some(matched_root) = match_root_only_denylist(path_str) {
            return SafetyCheckResult::block(
                SafetyBlockReason::RootDirectoryNotWatchable { matched_root },
                Vec::new(),
            );
        }

        if !is_absolute_cross_os(path_str) || has_parent_dir_component(path_str) {
            return SafetyCheckResult::block(
                SafetyBlockReason::PathEscapesAuthorizedRoot,
                Vec::new(),
            );
        }

        if let Some(block) = self.check_protected_subtrees(path) {
            return SafetyCheckResult::block(block, Vec::new());
        }

        if has_dotfile_component(path) {
            return SafetyCheckResult::block(SafetyBlockReason::HiddenOrSystemFile, Vec::new());
        }

        let mut warnings = Vec::new();
        if is_native_os_absolute_path(path) {
            let Some(parent) = path.parent() else {
                return SafetyCheckResult::block(
                    SafetyBlockReason::PathEscapesAuthorizedRoot,
                    warnings,
                );
            };
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                return SafetyCheckResult::block(SafetyBlockReason::InvalidUtf8Filename, warnings);
            };

            match PinnedDir::verify_existing_ancestors_with_chain(
                parent,
                self.allow_hydrated_cloud_files,
            ) {
                Ok((ExistingPrefix::Full(parent_pin), mut ancestors)) => {
                    if let Some(block) =
                        self.check_canonical_pinned_dir(&parent_pin, &[file_name.to_string()])
                    {
                        return SafetyCheckResult::block(block, warnings);
                    }
                    match parent_pin.probe_child(file_name, self.allow_hydrated_cloud_files) {
                        Ok(ChildProbe::Absent) => {
                            if let Err(reason) = self.check_code_project_pinned(
                                &parent_pin,
                                &ancestors,
                                false,
                                &mut warnings,
                            ) {
                                return SafetyCheckResult::block(reason, warnings);
                            }
                        }
                        Ok(ChildProbe::SymlinkOrReparse { detail }) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::SymlinkOrReparsePoint { detail },
                                warnings,
                            );
                        }
                        Ok(ChildProbe::CloudPlaceholderDehydrated) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::CloudPlaceholderDehydrated,
                                warnings,
                            );
                        }
                        Ok(ChildProbe::RegularFile(pinned)) => {
                            if let Ok(final_p) = pinned.final_path()
                                && let Some(block) = self.check_canonical_path_denylist(&final_p)
                            {
                                return SafetyCheckResult::block(block, warnings);
                            }
                            match pinned.live_stat() {
                                Ok(stat) if stat.is_hidden_or_system => {
                                    return SafetyCheckResult::block(
                                        SafetyBlockReason::HiddenOrSystemFile,
                                        warnings,
                                    );
                                }
                                Ok(_) => {}
                                Err(_) => {
                                    return SafetyCheckResult::block(
                                        SafetyBlockReason::FileLockedOrUnsettled,
                                        warnings,
                                    );
                                }
                            }
                            if let Err(reason) = self.check_code_project_pinned(
                                &parent_pin,
                                &ancestors,
                                false,
                                &mut warnings,
                            ) {
                                return SafetyCheckResult::block(reason, warnings);
                            }
                        }
                        Ok(ChildProbe::Directory { .. }) => {
                            match parent_pin.open_descendant_dir(
                                Path::new(file_name),
                                self.allow_hydrated_cloud_files,
                            ) {
                                Ok(dir_pin) => {
                                    if let Some(block) =
                                        self.check_canonical_pinned_dir(&dir_pin, &[])
                                    {
                                        return SafetyCheckResult::block(block, warnings);
                                    }
                                    match dir_pin.is_hidden_or_system() {
                                        Ok(true) => {
                                            return SafetyCheckResult::block(
                                                SafetyBlockReason::HiddenOrSystemFile,
                                                warnings,
                                            );
                                        }
                                        Ok(false) => {}
                                        Err(_) => {
                                            return SafetyCheckResult::block(
                                                SafetyBlockReason::FileLockedOrUnsettled,
                                                warnings,
                                            );
                                        }
                                    }
                                    ancestors.push(parent_pin);
                                    if let Err(reason) = self.check_code_project_pinned(
                                        &dir_pin,
                                        &ancestors,
                                        true,
                                        &mut warnings,
                                    ) {
                                        return SafetyCheckResult::block(reason, warnings);
                                    }
                                }
                                Err(AppError::PathProtected { reason, .. }) => {
                                    return SafetyCheckResult::block(reason, warnings);
                                }
                                Err(_) => {
                                    return SafetyCheckResult::block(
                                        SafetyBlockReason::FileLockedOrUnsettled,
                                        warnings,
                                    );
                                }
                            }
                        }
                        Ok(ChildProbe::OtherNonRegular) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::NotRegularFile,
                                warnings,
                            );
                        }
                        Err(AppError::PathProtected { reason, .. }) => {
                            return SafetyCheckResult::block(reason, warnings);
                        }
                        Err(_) => {
                            return SafetyCheckResult::block(
                                SafetyBlockReason::FileLockedOrUnsettled,
                                warnings,
                            );
                        }
                    }
                }
                Ok((
                    ExistingPrefix::Partial {
                        deepest_dir,
                        remaining,
                    },
                    ancestors,
                )) => {
                    let mut tail = remaining;
                    tail.push(file_name.to_string());
                    if let Some(block) = self.check_canonical_pinned_dir(&deepest_dir, &tail) {
                        return SafetyCheckResult::block(block, warnings);
                    }
                    if let Err(reason) = self.check_code_project_pinned(
                        &deepest_dir,
                        &ancestors,
                        false,
                        &mut warnings,
                    ) {
                        return SafetyCheckResult::block(reason, warnings);
                    }
                }
                Err(AppError::PathProtected { reason, .. }) => {
                    return SafetyCheckResult::block(reason, warnings);
                }
                Err(_) => {
                    return SafetyCheckResult::block(
                        SafetyBlockReason::FileLockedOrUnsettled,
                        warnings,
                    );
                }
            }
        }

        SafetyCheckResult::allow(warnings)
    }

    /// Convenience helper converting a blocked `SafetyCheckResult` into `Err(AppError::PathProtected)`.
    pub fn ensure_allowed(
        &self,
        path: &Path,
        watched_root: Option<&Path>,
    ) -> Result<Vec<SafetyWarning>, AppError> {
        let res = match watched_root {
            Some(root) => self.check_path(path, root),
            None => self.check_standalone_path(path),
        };
        if res.allowed {
            Ok(res.warnings)
        } else {
            Err(AppError::PathProtected {
                path: path.to_string_lossy().into_owned(),
                reason: res.reason.unwrap_or(SafetyBlockReason::NotRegularFile),
            })
        }
    }

    /// Convenience helper validating a destination path and returning `Err(AppError::PathProtected)`
    /// if blocked.
    pub fn ensure_destination_allowed(
        &self,
        dest_path: &Path,
        watched_root: &Path,
        authorized_target_root: Option<&Path>,
    ) -> Result<Vec<SafetyWarning>, AppError> {
        let res = self.check_destination(dest_path, watched_root, authorized_target_root);
        if res.allowed {
            Ok(res.warnings)
        } else {
            Err(AppError::PathProtected {
                path: dest_path.to_string_lossy().into_owned(),
                reason: res.reason.unwrap_or(SafetyBlockReason::NotRegularFile),
            })
        }
    }

    fn check_protected_subtrees(&self, path: &Path) -> Option<SafetyBlockReason> {
        // 1. FilesMate's own resolved AppPaths (always AppDataSubtree).
        for protected in self.app_paths.protected_subtrees() {
            if is_same_or_descendant(path, &protected) {
                return Some(SafetyBlockReason::AppDataSubtree {
                    matched_subtree: protected.to_string_lossy().into_owned(),
                });
            }
        }

        // 2. OS AppData / XDG directories.
        for protected in &self.env.extra_app_data_subtrees {
            if is_same_or_descendant(path, protected) {
                return Some(SafetyBlockReason::AppDataSubtree {
                    matched_subtree: protected.to_string_lossy().into_owned(),
                });
            }
        }

        // 3. Sensitive user directories (~/.ssh, ~/.gnupg, NTUSER*, etc.).
        for sensitive in &self.env.extra_sensitive_subtrees {
            if is_same_or_descendant(path, sensitive) {
                return Some(SafetyBlockReason::ProtectedOsSubtree {
                    matched_subtree: sensitive.to_string_lossy().into_owned(),
                });
            }
        }

        if let Some(home) = &self.env.home_dir
            && let Some(parent) = path.parent()
            && paths_equal_normalized(parent, home)
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.to_ascii_lowercase().starts_with("ntuser")
        {
            return Some(SafetyBlockReason::ProtectedOsSubtree {
                matched_subtree: format!(r"{}\NTUSER*", home.display()),
            });
        }

        // 4. Static Windows & POSIX OS protected subtrees + %SystemRoot%.
        if let Some(matched) = match_static_protected_os_subtree(path) {
            return Some(SafetyBlockReason::ProtectedOsSubtree {
                matched_subtree: matched,
            });
        }

        None
    }

    /// Resolve the kernel canonical path of a verified `PinnedDir` (expanding Windows 8.3 short
    /// names such as `C:\PROGRA~1` and `SUBST` drive aliases via `GetFinalPathNameByHandleW`)
    /// and re-check root-only and protected-subtree denylists fail-closed (B6).
    fn check_canonical_pinned_dir(
        &self,
        pinned_dir: &PinnedDir,
        remaining_tail: &[String],
    ) -> Option<SafetyBlockReason> {
        let mut canonical = match pinned_dir.final_path() {
            Ok(p) => p,
            Err(_) => return Some(SafetyBlockReason::FileLockedOrUnsettled),
        };
        for seg in remaining_tail {
            canonical.push(seg);
        }
        self.check_canonical_path_denylist(&canonical)
    }

    fn check_canonical_path_denylist(&self, canonical: &Path) -> Option<SafetyBlockReason> {
        if let Some(raw) = canonical.to_str()
            && let Some(matched_root) = match_root_only_denylist(raw)
        {
            return Some(SafetyBlockReason::RootDirectoryNotWatchable { matched_root });
        }
        self.check_protected_subtrees(canonical)
    }

    /// Walk `deepest_dir` and its already-pinned ancestor chain (`ancestors`, shallowest -> parent)
    /// for strong/weak code project markers strictly via open handles (`PinnedDir::list_entries`)
    /// with ZERO pathname `fs::read_dir` calls (B2, B6).
    fn check_code_project_pinned(
        &self,
        deepest_dir: &PinnedDir,
        ancestors: &[PinnedDir],
        is_direct_watch_root: bool,
        warnings: &mut Vec<SafetyWarning>,
    ) -> Result<(), SafetyBlockReason> {
        let chain = std::iter::once(deepest_dir).chain(ancestors.iter().rev());

        for (step_index, dir_pin) in chain.enumerate() {
            let dir_path = dir_pin.path();
            let is_home = self.env.home_dir.as_deref().is_some_and(|home| {
                paths_equal_normalized(dir_path, home)
                    || dir_pin
                        .final_path()
                        .ok()
                        .is_some_and(|fp| paths_equal_normalized(&fp, home))
            });

            // $HOME dotfile-repo stop boundary:
            // Stop before treating a `.git` repo directly inside `$HOME` as blocking `~/Downloads`
            // or `~/Desktop`, while still blocking watching `$HOME` itself directly if it has a marker.
            if is_home && (step_index > 0 || !is_direct_watch_root) {
                break;
            }

            let is_downloads_or_desktop_root = self.is_downloads_or_desktop_root(dir_path)
                || dir_pin
                    .final_path()
                    .ok()
                    .is_some_and(|fp| self.is_downloads_or_desktop_root(&fp));
            inspect_pinned_dir_project_markers(dir_pin, is_downloads_or_desktop_root, warnings)?;

            if is_home {
                break;
            }
        }

        Ok(())
    }

    fn is_downloads_or_desktop_root(&self, dir: &Path) -> bool {
        if let Some(dl) = &self.env.downloads_dir
            && paths_equal_normalized(dir, dl)
        {
            return true;
        }
        if let Some(dk) = &self.env.desktop_dir
            && paths_equal_normalized(dir, dk)
        {
            return true;
        }
        false
    }
}

fn inspect_pinned_dir_project_markers(
    dir_pin: &PinnedDir,
    is_downloads_or_desktop_root: bool,
    warnings: &mut Vec<SafetyWarning>,
) -> Result<(), SafetyBlockReason> {
    let dir = dir_pin.path();
    // Strictly enumerate directly from the already-pinned handle/fd — NEVER pathname `fs::read_dir`,
    // and NEVER ignore `NotFound` or any enumeration error!
    let entries = dir_pin
        .list_entries()
        .map_err(|_| SafetyBlockReason::FileLockedOrUnsettled)?;

    let mut file_names: Vec<String> = Vec::new();
    let mut dir_names: Vec<String> = Vec::new();
    let mut any_names: Vec<String> = Vec::new();

    for (name, is_dir) in entries {
        any_names.push(name.clone());
        if is_dir {
            dir_names.push(name);
        } else {
            file_names.push(name);
        }
    }

    let eq_name = |a: &str, b: &str| -> bool {
        #[cfg(windows)]
        {
            a.eq_ignore_ascii_case(b)
        }
        #[cfg(not(windows))]
        {
            a == b
        }
    };

    let has_any = |target: &str| any_names.iter().any(|n| eq_name(n, target));
    let has_dir = |target: &str| dir_names.iter().any(|n| eq_name(n, target));
    let has_file = |target: &str| file_names.iter().any(|n| eq_name(n, target));

    // 1. Strong VCS & workspace markers (ALWAYS block!).
    for strong_vcs in [".git", ".hg", ".svn"] {
        if has_any(strong_vcs) {
            return Err(SafetyBlockReason::InsideCodeProject {
                project_root: dir.to_string_lossy().into_owned(),
                marker: strong_vcs.to_string(),
            });
        }
    }

    if has_file("Cargo.toml") && (has_dir("src") || has_file("Cargo.lock")) {
        return Err(SafetyBlockReason::InsideCodeProject {
            project_root: dir.to_string_lossy().into_owned(),
            marker: "Cargo.toml".to_string(),
        });
    }

    for name in &file_names {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".sln") || lower.ends_with(".csproj") || lower.ends_with(".fsproj") {
            return Err(SafetyBlockReason::InsideCodeProject {
                project_root: dir.to_string_lossy().into_owned(),
                marker: name.clone(),
            });
        }
    }

    // 2. Weak single-file manifest markers.
    let matched_weak: Vec<String> = WEAK_PROJECT_MARKERS
        .iter()
        .filter_map(|marker| file_names.iter().find(|n| eq_name(n, marker)).cloned())
        .collect();

    if matched_weak.is_empty() {
        return Ok(());
    }

    if !is_downloads_or_desktop_root {
        return Err(SafetyBlockReason::InsideCodeProject {
            project_root: dir.to_string_lossy().into_owned(),
            marker: matched_weak[0].clone(),
        });
    }

    // Directly at root of Downloads or Desktop:
    // Block ONLY if paired with a sibling source dir OR a distinct companion lockfile.
    let has_companion_dir = COMPANION_SOURCE_DIRS.iter().any(|d| has_dir(d));
    let has_distinct_companion_lock = matched_weak.iter().any(|weak| {
        COMPANION_LOCKFILES
            .iter()
            .any(|lock| !eq_name(weak, lock) && has_file(lock))
    });

    if has_companion_dir || has_distinct_companion_lock {
        return Err(SafetyBlockReason::InsideCodeProject {
            project_root: dir.to_string_lossy().into_owned(),
            marker: matched_weak[0].clone(),
        });
    }

    // Standalone weak marker in Downloads/Desktop: do NOT block the folder; emit warning!
    for marker in matched_weak {
        let marker_path = dir.join(&marker).to_string_lossy().into_owned();
        let warning = SafetyWarning::UncertainProjectMarker {
            path: marker_path,
            marker,
        };
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }

    Ok(())
}

pub(crate) fn strip_windows_verbatim(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

/// Cross-OS absolute path check accepting POSIX absolute (`/foo/...`), Windows drive absolute
/// (`C:\foo\...` or `C:/foo/...`), and Windows UNC paths (`\\server\share\...`), while rejecting
/// relative paths (`foo/bar`, `./foo`, `../foo`, drive-relative `C:foo`, empty strings).
pub(crate) fn is_absolute_cross_os(raw_path: &str) -> bool {
    let stripped = strip_windows_verbatim(raw_path);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return false;
    }
    // POSIX absolute path (single or multiple leading `/`, not `\\` UNC)
    if trimmed.starts_with('/') {
        return true;
    }
    // Windows UNC path `\\server\share...`
    if let Some(unc) = trimmed.strip_prefix(r"\\") {
        let mut parts = unc.split(['\\', '/']).filter(|s| !s.is_empty());
        return parts.next().is_some() && parts.next().is_some();
    }
    // Windows drive-letter absolute path (`C:\...` or `C:/...`, rejecting drive-relative `C:foo`)
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Returns `true` if the path contains any unresolved `..` traversal component (across both
/// `/` and `\` separators).
pub(crate) fn has_parent_dir_component(raw_path: &str) -> bool {
    let stripped = strip_windows_verbatim(raw_path);
    stripped.split(['/', '\\']).any(|seg| seg == "..")
}

/// Returns `true` iff `path` is an absolute path native to the current host OS (so live
/// kernel handle checks run on native paths without misfiring on synthetic cross-OS unit-test
/// paths from the other OS).
pub(crate) fn is_native_os_absolute_path(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    let stripped = strip_windows_verbatim(raw);
    #[cfg(windows)]
    {
        if stripped.starts_with(r"\\") {
            return is_absolute_cross_os(&stripped);
        }
        let bytes = stripped.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/')
    }
    #[cfg(not(windows))]
    {
        stripped.starts_with('/')
    }
}

/// Root-only exact-match denylist (NEVER prefix-blocks descendants!).
/// Normalizes redundant slashes and `.` segments so normalized root spellings (`/.`, `/./.`,
/// `C:\.`, `\\server\share\.`) are rejected fail-closed (B6).
pub(crate) fn match_root_only_denylist(raw_path: &str) -> Option<String> {
    let stripped = strip_windows_verbatim(raw_path);
    let trimmed = stripped.trim();

    // POSIX root `/`, `///`, `/.`, `/./.`
    if trimmed.starts_with('/') {
        let non_dot = trimmed.split('/').any(|seg| !seg.is_empty() && seg != ".");
        if !non_dot {
            return Some("/".to_string());
        }
    }

    // Windows drive root: `C:`, `C:\`, `C:/`, `C:\.`, `C:\.\.`
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &trimmed[2..];
        let non_dot = rest
            .split(['\\', '/'])
            .any(|seg| !seg.is_empty() && seg != ".");
        if !non_dot {
            return Some(format!(r"{}:\", (bytes[0] as char).to_ascii_uppercase()));
        }
    }

    // Windows UNC share root: `\\server\share`, `\\server\share\`, `\\server\share\.`
    if let Some(unc_body) = trimmed.strip_prefix(r"\\") {
        let parts: Vec<&str> = unc_body
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if parts.len() <= 2 {
            return Some(trimmed.to_string());
        }
    }

    None
}

pub(crate) fn match_static_protected_os_subtree(path: &Path) -> Option<String> {
    let raw = strip_windows_verbatim(&path.to_string_lossy());
    if let Some(matched) = match_static_windows_protected_subtree(&raw) {
        return Some(matched);
    }
    if let Some(matched) = match_static_linux_protected_subtree(&raw) {
        return Some(matched);
    }
    if let Ok(sys_root) = env::var("SystemRoot")
        && !sys_root.trim().is_empty()
        && is_same_or_descendant(path, Path::new(&sys_root))
    {
        return Some(sys_root);
    }
    None
}

fn match_static_windows_protected_subtree(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let drive_upper = (bytes[0] as char).to_ascii_uppercase();
    let rest = raw[2..].replace('/', r"\");
    let trimmed_rest = rest.trim_start_matches('\\');
    if trimmed_rest.is_empty() {
        return None;
    }

    let comps: Vec<String> = trimmed_rest
        .split('\\')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if comps.is_empty() {
        return None;
    }

    // Any drive's `$Recycle.Bin` or `System Volume Information`.
    for protected in WINDOWS_ANY_DRIVE_PROTECTED_SUBDIRS {
        if comps[0] == *protected {
            return Some(format!(r"{drive_upper}:\{protected}"));
        }
    }

    // System drive (default C: or %SystemDrive%) protected OS subtrees.
    let system_drive_letter = env::var("SystemDrive")
        .ok()
        .and_then(|s| s.chars().next())
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('C');

    if drive_upper == system_drive_letter || drive_upper == 'C' {
        for protected in WINDOWS_PROTECTED_SYSTEM_SUBDIRS {
            let p_comps: Vec<&str> = protected.split('\\').collect();
            if comps.len() >= p_comps.len()
                && p_comps.iter().enumerate().all(|(i, seg)| comps[i] == *seg)
            {
                return Some(format!(r"{drive_upper}:\{protected}"));
            }
        }
    }

    None
}

fn match_static_linux_protected_subtree(raw: &str) -> Option<String> {
    if !raw.starts_with('/') {
        return None;
    }
    let comps: Vec<&str> = raw
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if comps.is_empty() {
        return None;
    }
    let first = format!("/{}", comps[0]);
    for &protected in LINUX_PROTECTED_OS_SUBTREES {
        if first == protected {
            return Some(protected.to_string());
        }
    }
    None
}

fn normalized_components(path: &Path) -> Vec<String> {
    let raw = strip_windows_verbatim(&path.to_string_lossy());
    #[cfg(windows)]
    let normalized = raw.replace('/', r"\");
    #[cfg(not(windows))]
    let normalized = raw;

    let mut out = Vec::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                #[cfg(windows)]
                out.push(s.to_ascii_lowercase());
                #[cfg(not(windows))]
                out.push(s.into_owned());
            }
            Component::RootDir => out.push("/".to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.push("..".to_string());
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                #[cfg(windows)]
                out.push(s.to_ascii_lowercase());
                #[cfg(not(windows))]
                out.push(s.into_owned());
            }
        }
    }
    out
}

pub(crate) fn paths_equal_normalized(a: &Path, b: &Path) -> bool {
    normalized_components(a) == normalized_components(b)
}

pub(crate) fn is_same_or_descendant(candidate: &Path, ancestor: &Path) -> bool {
    let c = normalized_components(candidate);
    let a = normalized_components(ancestor);
    if a.is_empty() || c.len() < a.len() {
        return false;
    }
    c[..a.len()] == a[..]
}

/// Return original-case relative normal components of `path` inside `root`,
/// or `None` if `path` escapes `root` (including any `..` traversal component).
fn relative_components_within(path: &Path, root: &Path) -> Option<Vec<String>> {
    let raw_path = strip_windows_verbatim(&path.to_string_lossy());
    let raw_root = strip_windows_verbatim(&root.to_string_lossy());

    #[cfg(windows)]
    let (p_norm, r_norm) = (raw_path.replace('/', r"\"), raw_root.replace('/', r"\"));
    #[cfg(not(windows))]
    let (p_norm, r_norm) = (raw_path, raw_root);

    // Reject explicit ParentDir (`..`) components outright (fail-closed containment).
    for comp in Path::new(&p_norm).components() {
        if matches!(comp, Component::ParentDir) {
            return None;
        }
    }

    let p_cmp = normalized_components(Path::new(&p_norm));
    let r_cmp = normalized_components(Path::new(&r_norm));
    if r_cmp.is_empty() || p_cmp.len() < r_cmp.len() || p_cmp[..r_cmp.len()] != r_cmp[..] {
        return None;
    }

    // Extract original-case normal components corresponding to the tail beyond `r_cmp`.
    let mut orig_comps = Vec::new();
    for comp in Path::new(&p_norm).components() {
        match comp {
            Component::CurDir => {}
            Component::Prefix(p) => orig_comps.push(p.as_os_str().to_string_lossy().into_owned()),
            Component::RootDir => orig_comps.push("/".to_string()),
            Component::Normal(s) => orig_comps.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => return None,
        }
    }
    Some(orig_comps[r_cmp.len()..].to_vec())
}

pub(crate) fn has_dotfile_component(path: &Path) -> bool {
    for comp in path.components() {
        if let Component::Normal(seg) = comp
            && let Some(s) = seg.to_str()
            && s.starts_with('.')
        {
            return true;
        }
    }
    false
}
