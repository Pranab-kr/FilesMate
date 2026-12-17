use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::classify::deterministic::yearly_target_folder_template;
use crate::classify::{
    ClassificationInput, DeterministicClassification, HabitRecord, classify_local,
    classify_with_single_rule, draft_to_preview_rule, validate_rename_template,
};
use crate::config::AppSettings;
use crate::domain::{
    AppError, Proposal, RoutingDecision, Rule, RuleDraft, SafetyBlockReason, SafetyWarning,
    ScanFolderResponse, ScanStats, SkippedFile, WatchMode,
};
use crate::extract::WorkerPool;
use crate::extract::protocol::ExtractionResult;
use crate::naming::{CollisionTracker, DelimiterStyle, NameBuilder, NamingStyle};
use crate::safety::policy::{FileSafety, has_parent_dir_component, is_absolute_cross_os};
use crate::safety::reparse::{ChildProbe, PinnedDir};

pub(crate) const MAX_RECURSIVE_DEPTH: usize = 8;
const MAX_SCAN_FILES: usize = 10_000;
const ZERO_BYTE_NEW_THRESHOLD_SECS: i64 = 60;

pub async fn extract_local(
    worker: &WorkerPool,
    paths: &crate::config::AppPaths,
    path: &Path,
) -> Result<ExtractionResult, AppError> {
    extract_with_ocr(worker, paths, path, Default::default()).await
}

// Naming needs the file's BLAKE3 fingerprint, not duplicate-detection hashes.
// Avoid decoding every photo again before and after vision inference.
pub(crate) fn naming_options() -> crate::extract::ExtractOptions {
    crate::extract::ExtractOptions {
        compute_perceptual_hashes: false,
        ..Default::default()
    }
}

pub(crate) async fn extract_with_ocr(
    worker: &WorkerPool,
    paths: &crate::config::AppPaths,
    path: &Path,
    options: crate::extract::ExtractOptions,
) -> Result<ExtractionResult, AppError> {
    use crate::ai::{packs, tier2::rapid_ocr};
    let mut ex = worker.extract_with_options(path, options).await?;
    if !crate::ai::tier3::pause::flags(paths).blocked("ocr")
        && !rapid_ocr::pages(&ex).is_empty()
        && packs::active(paths, packs::find(packs::OCR)?).is_some()
        && let Err(error) = rapid_ocr::enrich(paths, worker, path, &mut ex).await
    {
        match error {
            AppError::WorkerCrashed(_)
            | AppError::WorkerTimeout(_)
            | AppError::ManualReviewRequired(_) => return Err(error),
            _ => {
                ex.partial_extraction = true;
                ex.metadata.insert("ocr_unavailable".into(), "true".into());
            }
        }
    }
    Ok(ex)
}

/// Watches and older callers retain the combined workflow. Manual previews
/// choose which parts of the destination may change before collision checks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewMode {
    Organize,
    Rename,
    #[default]
    Both,
}

impl PreviewMode {
    fn builder(self, mut style: NamingStyle) -> NameBuilder {
        if self == Self::Organize {
            style.delimiter = DelimiterStyle::KeepTemplate;
        }
        NameBuilder::new(style)
    }

    fn template(self) -> Option<&'static str> {
        (self == Self::Organize).then_some("{original}.{ext}")
    }

    fn organize_by_year(self, safety: &FileSafety) -> Result<bool, AppError> {
        Ok(self != Self::Rename
            && AppSettings::load_or_default(safety.app_paths())?.organize_by_year)
    }

    fn folder_template(
        self,
        classified: &DeterministicClassification,
        by_year: bool,
    ) -> Option<&'static str> {
        if self == Self::Rename {
            return Some("");
        }
        // Only override built-in destinations, never a saved rule or learned folder.
        (by_year && classified.rule_id.is_none() && classified.habit_id.is_none())
            .then(|| yearly_target_folder_template(classified.category))
    }
}

/// Options for dry-run proposals. Source files are never written.
#[derive(Debug, Clone)]
pub struct ScanFolderOptions {
    pub folder_path: PathBuf,
    pub recursive: bool,
    pub include_hidden: bool,
    pub rule_ids: Option<Vec<String>>,
    pub watch_mode: WatchMode,
    pub naming_style: NamingStyle,
    pub preview_mode: PreviewMode,
}

impl ScanFolderOptions {
    pub fn new(folder_path: PathBuf, recursive: bool) -> Self {
        Self {
            folder_path,
            recursive,
            include_hidden: false,
            rule_ids: None,
            watch_mode: WatchMode::QueueOnly,
            naming_style: NamingStyle::default(),
            preview_mode: PreviewMode::Both,
        }
    }
}

/// Discovered regular file verified via handle-pinned traversal before extraction.
pub(crate) struct EligibleFile {
    pub(crate) path: PathBuf,
    pub(crate) relative_path: String,
    pub(crate) file_size: u64,
    pub(crate) mtime_ns: i64,
    is_persistent_zero_byte: bool,
    pub(crate) preview_stamp: String,
    origin_host_fallback: Option<String>,
    safety_warnings: Vec<SafetyWarning>,
    safety_check: crate::domain::SafetyCheckResult,
}

/// Execute a full Phase 2 dry-run folder scan using the supervised `WorkerPool`.
/// Leaves source files intact. OCR and quarantine state stay in app storage.
pub async fn scan_folder(
    safety: &FileSafety,
    rules: &[Rule],
    habits: &[HabitRecord],
    worker: &WorkerPool,
    options: ScanFolderOptions,
) -> Result<ScanFolderResponse, AppError> {
    scan_folder_with_extractor(safety, rules, habits, options, |path| {
        let p = path.to_path_buf();
        async move { extract_local(worker, safety.app_paths(), &p).await }
    })
    .await
}

/// Execute a dry-run folder scan with an injected async extractor (for deterministic headless tests).
pub async fn scan_folder_with_extractor<F, Fut>(
    safety: &FileSafety,
    rules: &[Rule],
    habits: &[HabitRecord],
    options: ScanFolderOptions,
    mut extract_fn: F,
) -> Result<ScanFolderResponse, AppError>
where
    F: FnMut(&Path) -> Fut,
    Fut: Future<Output = Result<ExtractionResult, AppError>>,
{
    let started = Instant::now();
    let folder = &options.folder_path;

    validate_scan_root(safety, folder)?;

    let scan_safety = if options.recursive {
        safety.clone().with_max_depth(MAX_RECURSIVE_DEPTH)
    } else {
        safety.clone().with_max_depth(1)
    };

    let active_rules: Vec<Rule> = match options.rule_ids {
        Some(ref allowed_ids) => {
            let set: HashSet<&str> = allowed_ids.iter().map(|s| s.trim()).collect();
            rules
                .iter()
                .filter(|r| set.contains(r.rule_id.as_str()))
                .cloned()
                .collect()
        }
        None => rules.to_vec(),
    };

    let mut skipped: Vec<SkippedFile> = Vec::new();
    let eligible = discover_eligible_files(
        &scan_safety,
        folder,
        options.recursive,
        options.include_hidden,
        &mut skipped,
    )?;

    let mode = options.preview_mode;
    let by_year = mode.organize_by_year(safety)?;
    let name_builder = mode.builder(options.naming_style);
    let mut collisions = CollisionTracker::new();
    let mut proposals: Vec<Proposal> = Vec::with_capacity(eligible.len());

    for (idx, item) in eligible.iter().enumerate() {
        let item_started = Instant::now();
        let (mut extraction, fallback_warning) = match extract_fn(&item.path).await {
            Ok(res) => (res, None),
            Err(AppError::ValidationError(msg)) => (
                ExtractionResult::default(),
                Some(format!("metadata-only fallback: {msg}")),
            ),
            Err(err) => {
                skipped.push(SkippedFile {
                    path: item.path.to_string_lossy().into_owned(),
                    reason: format!("extraction skipped: {err}"),
                });
                continue;
            }
        };

        enrich_origin_host(&mut extraction, item.origin_host_fallback.as_deref());

        let input = ClassificationInput::from_extraction(
            &item.path,
            Some(&item.relative_path),
            item.file_size,
            Some(item.mtime_ns),
            &extraction,
        );

        let mut classified = classify_local(&input, &active_rules, habits);
        if let Some(warn) = fallback_warning {
            classified.validation_warnings.push(warn);
            if classified.routing_decision == RoutingDecision::AutoApply {
                classified.routing_decision = RoutingDecision::HoldForReview;
            }
        }
        if item.is_persistent_zero_byte && classified.routing_decision == RoutingDecision::AutoApply
        {
            classified.validation_warnings.push(
                "Zero-byte file is held for manual review rather than auto-applied".to_string(),
            );
            classified.routing_decision = RoutingDecision::HoldForReview;
        }

        let effective_routing = FileSafety::enforce_routing(
            options.watch_mode,
            classified.routing_decision,
            &item.path,
            &item.safety_check,
        );

        let elapsed_ms = item_started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        let destination_root = if mode == PreviewMode::Rename {
            item.path.parent().unwrap_or(folder)
        } else {
            folder.as_path()
        };
        let mut proposal = match name_builder.build_proposal(
            &item.path,
            destination_root,
            Some(item.mtime_ns),
            &classified,
            mode.folder_template(&classified, by_year),
            mode.template(),
            item.safety_warnings.clone(),
            effective_routing,
            idx,
            elapsed_ms,
            &mut collisions,
        ) {
            Ok(p) => p,
            Err(err) => {
                skipped.push(SkippedFile {
                    path: item.path.to_string_lossy().into_owned(),
                    reason: format!("naming failed: {err}"),
                });
                continue;
            }
        };

        // Second-line destination safety check before exposing any proposal.
        let dest_check =
            scan_safety.check_destination(Path::new(&proposal.proposed_dest_path), folder, None);
        if !dest_check.allowed {
            skipped.push(SkippedFile {
                path: item.path.to_string_lossy().into_owned(),
                reason: format!(
                    "proposed destination blocked by FileSafety: {:?}",
                    dest_check.reason
                ),
            });
            continue;
        }

        proposal.decision_trace.preview_blake3 = preview_hash(&extraction);
        proposal.decision_trace.preview_stamp = Some(item.preview_stamp.clone());
        proposal.decision_trace.preserve_filename = mode == PreviewMode::Organize;
        proposals.push(proposal);
    }

    let total_scanned = (proposals.len() + skipped.len()) as u32;
    let stats = ScanStats {
        total_scanned,
        proposed: proposals.len() as u32,
        skipped: skipped.len() as u32,
        elapsed_ms: started.elapsed().as_millis() as u64,
    };

    Ok(ScanFolderResponse {
        scan_id: Uuid::now_v7().hyphenated().to_string(),
        proposals,
        skipped,
        stats,
    })
}

fn preview_hash(ex: &ExtractionResult) -> Option<String> {
    let hash = &ex.content_hash;
    (hash.is_full_blake3() && hash.hex().len() == 64).then(|| hash.hex().to_owned())
}

pub async fn propose_settled(
    core: &crate::FilesMateCore,
    worker: &WorkerPool,
    path: &Path,
    mode: WatchMode,
) -> Result<Proposal, AppError> {
    let mut proposals =
        preview_selection(core, worker, &[path.to_owned()], mode, PreviewMode::Both).await?;
    Ok(proposals.remove(0))
}

/// Expand folder selections once, then plan the entire selection with a shared
/// collision tracker. No files are changed until Review approval.
pub async fn preview_shell_selection(
    core: &crate::FilesMateCore,
    worker: &WorkerPool,
    paths: Vec<PathBuf>,
    template: Option<&str>,
    preview_mode: PreviewMode,
) -> Result<Vec<Proposal>, AppError> {
    let mut files = vec![];
    for path in paths {
        if path.is_dir() {
            validate_scan_root(core.safety(), &path)?;
            let entries = discover_eligible_files(core.safety(), &path, false, false, &mut vec![])?;
            files.extend(entries.into_iter().map(|f| f.path));
        } else {
            files.push(path);
        }
        if files.len() > MAX_SCAN_FILES {
            return Err(AppError::ValidationError("Select fewer files.".into()));
        }
    }
    files.sort();
    files.dedup();
    if let Some(template) = template {
        core.preview_rename(worker, &files, template).await
    } else {
        preview_selection(core, worker, &files, WatchMode::QueueOnly, preview_mode).await
    }
}

async fn preview_selection(
    core: &crate::FilesMateCore,
    worker: &WorkerPool,
    paths: &[PathBuf],
    mode: WatchMode,
    preview_mode: PreviewMode,
) -> Result<Vec<Proposal>, AppError> {
    let rules = core.rules().list_rules()?;
    let habits = core.habits().list_habits()?;
    propose_files(
        core.safety(),
        &rules,
        &habits,
        paths,
        (preview_mode, None),
        mode,
        |p| {
            let p = p.to_owned();
            async move { extract_local(worker, core.paths(), &p).await }
        },
    )
    .await
}

/// Preview in-place smart renames for a list of file paths using a user-supplied template.
/// Returns canonical `Proposal` objects with full `DecisionTrace` and batch collision handling.
/// Leaves source files intact. OCR and quarantine state stay in app storage.
pub async fn preview_rename(
    safety: &FileSafety,
    rules: &[Rule],
    habits: &[HabitRecord],
    worker: &WorkerPool,
    paths: &[PathBuf],
    template: &str,
) -> Result<Vec<Proposal>, AppError> {
    preview_rename_with_extractor(safety, rules, habits, paths, template, |path| {
        let p = path.to_path_buf();
        async move { extract_with_ocr(worker, safety.app_paths(), &p, naming_options()).await }
    })
    .await
}

/// Preview smart renames with an injected async extractor (for deterministic headless tests).
pub async fn preview_rename_with_extractor<F, Fut>(
    safety: &FileSafety,
    rules: &[Rule],
    habits: &[HabitRecord],
    paths: &[PathBuf],
    template: &str,
    mut extract_fn: F,
) -> Result<Vec<Proposal>, AppError>
where
    F: FnMut(&Path) -> Fut,
    Fut: Future<Output = Result<ExtractionResult, AppError>>,
{
    validate_rename_template(template)?;
    propose_files(
        safety,
        rules,
        habits,
        paths,
        (PreviewMode::Rename, Some(template.trim())),
        WatchMode::QueueOnly,
        &mut extract_fn,
    )
    .await
}

async fn propose_files<F, Fut>(
    safety: &FileSafety,
    rules: &[Rule],
    habits: &[HabitRecord],
    paths: &[PathBuf],
    (preview_mode, template): (PreviewMode, Option<&str>),
    mode: WatchMode,
    mut extract_fn: F,
) -> Result<Vec<Proposal>, AppError>
where
    F: FnMut(&Path) -> Fut,
    Fut: Future<Output = Result<ExtractionResult, AppError>>,
{
    if paths.len() > MAX_SCAN_FILES {
        return Err(AppError::ValidationError(format!(
            "preview_rename path count ({}) exceeds limit ({MAX_SCAN_FILES})",
            paths.len()
        )));
    }

    let by_year = preview_mode.organize_by_year(safety)?;
    let name_builder = preview_mode.builder(NamingStyle::default());
    let mut collisions = CollisionTracker::new();
    let mut sources = HashSet::new();
    let mut previews = Vec::with_capacity(paths.len());
    let allow_cloud = safety.allow_hydrated_cloud_files();

    for (idx, file_path) in paths.iter().enumerate() {
        let item_started = Instant::now();
        let Some(path_str) = file_path.to_str() else {
            return Err(AppError::PathProtected {
                path: file_path.to_string_lossy().into_owned(),
                reason: SafetyBlockReason::InvalidUtf8Filename,
            });
        };
        if path_str.trim().is_empty() {
            return Err(AppError::ValidationError(
                "preview_rename path must not be empty".to_string(),
            ));
        }
        if !is_absolute_cross_os(path_str) || has_parent_dir_component(path_str) {
            return Err(AppError::PathProtected {
                path: path_str.to_string(),
                reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            });
        }

        let Some(parent_dir) = file_path.parent() else {
            return Err(AppError::PathProtected {
                path: path_str.to_string(),
                reason: SafetyBlockReason::PathEscapesAuthorizedRoot,
            });
        };
        let Some(leaf_name) = file_path.file_name().and_then(|n| n.to_str()) else {
            return Err(AppError::PathProtected {
                path: path_str.to_string(),
                reason: SafetyBlockReason::InvalidUtf8Filename,
            });
        };

        #[cfg(windows)]
        let key = path_str.replace('/', r"\").to_lowercase();
        #[cfg(not(windows))]
        let key = file_path;
        if !sources.insert(key) || match_active_download_or_temp(leaf_name).is_some() {
            return Err(AppError::ValidationError(format!(
                "duplicate or incomplete rename source: {path_str}"
            )));
        }
        let path_check = safety.check_path(file_path, parent_dir);
        if !path_check.allowed {
            return Err(AppError::PathProtected {
                path: path_str.to_string(),
                reason: path_check
                    .reason
                    .unwrap_or(SafetyBlockReason::NotRegularFile),
            });
        }

        // Verify live file via handle-pinned probe (no symlink following!).
        let parent_pin = PinnedDir::open_trusted_root(parent_dir, allow_cloud)?;
        let (file_size, mtime_ns, origin_fallback, stamp) =
            match parent_pin.probe_child(leaf_name, allow_cloud)? {
                ChildProbe::Absent => return Err(AppError::FileNotFound(path_str.to_string())),
                ChildProbe::RegularFile(pinned_file) => {
                    let stat = pinned_file.live_stat()?;
                    if stat.is_hidden_or_system {
                        return Err(AppError::PathProtected {
                            path: path_str.to_string(),
                            reason: SafetyBlockReason::HiddenOrSystemFile,
                        });
                    }
                    let origin_host = pinned_file
                        .read_download_origin()
                        .ok()
                        .flatten()
                        .and_then(|m| m.host_url)
                        .and_then(|u| host_from_url(&u));
                    (stat.size, stat.mtime_ns, origin_host, stat.preview_stamp())
                }
                ChildProbe::SymlinkOrReparse { detail } => {
                    return Err(AppError::PathProtected {
                        path: path_str.to_string(),
                        reason: SafetyBlockReason::SymlinkOrReparsePoint { detail },
                    });
                }
                ChildProbe::CloudPlaceholderDehydrated => {
                    return Err(AppError::PathProtected {
                        path: path_str.to_string(),
                        reason: SafetyBlockReason::CloudPlaceholderDehydrated,
                    });
                }
                ChildProbe::Directory { .. } | ChildProbe::OtherNonRegular => {
                    return Err(AppError::PathProtected {
                        path: path_str.to_string(),
                        reason: SafetyBlockReason::NotRegularFile,
                    });
                }
            };

        let (mut extraction, fallback_warn) = match extract_fn(file_path).await {
            Ok(res) => (res, None),
            Err(AppError::ValidationError(msg)) => (
                ExtractionResult::default(),
                Some(format!("metadata-only fallback: {msg}")),
            ),
            Err(err) => return Err(err),
        };
        enrich_origin_host(&mut extraction, origin_fallback.as_deref());

        let input = ClassificationInput::from_extraction(
            file_path,
            Some(leaf_name),
            file_size,
            Some(mtime_ns),
            &extraction,
        );
        let mut classified = classify_local(&input, rules, habits);
        if file_size == 0 {
            classified
                .validation_warnings
                .push("Empty file requires review".into());
            classified.routing_decision = RoutingDecision::HoldForReview;
        }
        if let Some(warn) = fallback_warn {
            classified.validation_warnings.push(warn);
            classified.routing_decision = RoutingDecision::HoldForReview;
        }

        let effective_routing =
            FileSafety::enforce_routing(mode, classified.routing_decision, file_path, &path_check);

        let elapsed_ms = item_started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        let mut proposal = name_builder.build_proposal(
            file_path,
            parent_dir,
            Some(mtime_ns),
            &classified,
            preview_mode.folder_template(&classified, by_year),
            template.or_else(|| preview_mode.template()),
            path_check.warnings.clone(),
            effective_routing,
            idx,
            elapsed_ms,
            &mut collisions,
        )?;

        let dest_check =
            safety.check_destination(Path::new(&proposal.proposed_dest_path), parent_dir, None);
        if !dest_check.allowed {
            return Err(AppError::PathProtected {
                path: proposal.proposed_dest_path,
                reason: dest_check
                    .reason
                    .unwrap_or(SafetyBlockReason::PathEscapesAuthorizedRoot),
            });
        }

        proposal.decision_trace.preview_blake3 = preview_hash(&extraction);
        proposal.decision_trace.preview_stamp = Some(stamp);
        proposal.decision_trace.preserve_filename = preview_mode == PreviewMode::Organize;
        previews.push(proposal);
    }

    Ok(previews)
}

/// Dry-run test an unsaved/draft rule against all safe top-level loose files in `folder_path`.
/// Returns matching `Proposal` records with full `DecisionTrace` and batch collision handling.
/// Leaves source files intact. OCR and quarantine state stay in app storage.
pub async fn test_rule_against_folder(
    safety: &FileSafety,
    worker: &WorkerPool,
    draft: &RuleDraft,
    folder_path: &Path,
) -> Result<Vec<Proposal>, AppError> {
    test_rule_against_folder_with_extractor(safety, draft, folder_path, |path| {
        let p = path.to_path_buf();
        async move { extract_local(worker, safety.app_paths(), &p).await }
    })
    .await
}

/// Dry-run test a draft rule with an injected async extractor (for deterministic headless tests).
pub async fn test_rule_against_folder_with_extractor<F, Fut>(
    safety: &FileSafety,
    draft: &RuleDraft,
    folder_path: &Path,
    mut extract_fn: F,
) -> Result<Vec<Proposal>, AppError>
where
    F: FnMut(&Path) -> Fut,
    Fut: Future<Output = Result<ExtractionResult, AppError>>,
{
    let preview_rule = draft_to_preview_rule(draft)?;
    validate_scan_root(safety, folder_path)?;

    let scan_safety = safety.clone().with_max_depth(1);
    let mut skipped = Vec::new();
    let eligible = discover_eligible_files(&scan_safety, folder_path, false, false, &mut skipped)?;

    let name_builder = NameBuilder::default();
    let mut collisions = CollisionTracker::new();
    let mut matches = Vec::new();

    for (idx, item) in eligible.iter().enumerate() {
        let item_started = Instant::now();
        let mut extraction = match extract_fn(&item.path).await {
            Ok(res) => res,
            Err(AppError::ValidationError(_)) => ExtractionResult::default(),
            Err(_) => continue,
        };
        enrich_origin_host(&mut extraction, item.origin_host_fallback.as_deref());

        let input = ClassificationInput::from_extraction(
            &item.path,
            Some(&item.relative_path),
            item.file_size,
            Some(item.mtime_ns),
            &extraction,
        );

        let Some(classified) = classify_with_single_rule(&input, &preview_rule) else {
            continue;
        };

        let effective_routing = FileSafety::enforce_routing(
            WatchMode::QueueOnly,
            classified.routing_decision,
            &item.path,
            &item.safety_check,
        );

        let elapsed_ms = item_started.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
        let proposal = name_builder.build_proposal(
            &item.path,
            folder_path,
            Some(item.mtime_ns),
            &classified,
            None,
            None,
            item.safety_warnings.clone(),
            effective_routing,
            idx,
            elapsed_ms,
            &mut collisions,
        )?;

        let dest_check = scan_safety.check_destination(
            Path::new(&proposal.proposed_dest_path),
            folder_path,
            None,
        );
        if !dest_check.allowed {
            continue;
        }

        matches.push(proposal);
    }

    Ok(matches)
}

pub fn validate_scan_root(safety: &FileSafety, folder_path: &Path) -> Result<(), AppError> {
    let Some(folder_str) = folder_path.to_str() else {
        return Err(AppError::PathProtected {
            path: folder_path.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::InvalidUtf8Filename,
        });
    };
    if folder_str.trim().is_empty() {
        return Err(AppError::ValidationError(
            "folderPath must not be empty".to_string(),
        ));
    }

    let root_check = safety.check_watch_root(folder_path);
    if !root_check.allowed {
        return Err(AppError::PathProtected {
            path: folder_str.to_string(),
            reason: root_check
                .reason
                .unwrap_or(SafetyBlockReason::NotRegularFile),
        });
    }

    if !folder_path.exists() {
        return Err(AppError::FileNotFound(folder_str.to_string()));
    }

    Ok(())
}

pub(crate) fn discover_eligible_files(
    scan_safety: &FileSafety,
    root: &Path,
    recursive: bool,
    include_hidden: bool,
    skipped: &mut Vec<SkippedFile>,
) -> Result<Vec<EligibleFile>, AppError> {
    let allow_cloud = scan_safety.allow_hydrated_cloud_files();
    let root_pin = PinnedDir::open_trusted_root(root, allow_cloud)?;
    let mut out = Vec::new();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    walk_pinned_dir(
        scan_safety,
        root,
        &root_pin,
        "",
        1,
        recursive,
        include_hidden,
        now_secs,
        &mut out,
        skipped,
    )?;

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_pinned_dir(
    scan_safety: &FileSafety,
    root: &Path,
    dir_pin: &PinnedDir,
    rel_prefix: &str,
    depth: usize,
    recursive: bool,
    include_hidden: bool,
    now_secs: i64,
    out: &mut Vec<EligibleFile>,
    skipped: &mut Vec<SkippedFile>,
) -> Result<(), AppError> {
    let allow_cloud = scan_safety.allow_hydrated_cloud_files();
    let mut entries = dir_pin.list_entries()?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, _hint_is_dir) in entries {
        if out.len() >= MAX_SCAN_FILES {
            skipped.push(SkippedFile {
                path: dir_pin.path().join(&name).to_string_lossy().into_owned(),
                reason: format!("scan file limit ({MAX_SCAN_FILES}) reached"),
            });
            break;
        }

        let child_path = dir_pin.path().join(&name);
        let rel_path = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };

        // Invariant 2.3: dotfiles are ALWAYS blocked by FileSafety.
        if name.starts_with('.') {
            if include_hidden {
                skipped.push(SkippedFile {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: "HiddenOrSystemFile: dotfiles are blocked by FileSafety".to_string(),
                });
            }
            continue;
        }

        match dir_pin.probe_child(&name, allow_cloud) {
            Ok(ChildProbe::Absent) => continue,
            Ok(ChildProbe::SymlinkOrReparse { detail }) => {
                skipped.push(SkippedFile {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: format!("SymlinkOrReparsePoint: {detail}"),
                });
                continue;
            }
            Ok(ChildProbe::CloudPlaceholderDehydrated) => {
                skipped.push(SkippedFile {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: "CloudPlaceholderDehydrated".to_string(),
                });
                continue;
            }
            Ok(ChildProbe::OtherNonRegular) => {
                skipped.push(SkippedFile {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: "NotRegularFile".to_string(),
                });
                continue;
            }
            Ok(ChildProbe::Directory { .. }) => {
                if !recursive || depth >= MAX_RECURSIVE_DEPTH {
                    continue;
                }
                // Check subdirectory against FileSafety (prunes code projects, hidden dirs, etc.).
                let sub_check = scan_safety.check_watch_root(&child_path);
                if !sub_check.allowed {
                    skipped.push(SkippedFile {
                        path: child_path.to_string_lossy().into_owned(),
                        reason: format!(
                            "subdirectory pruned by FileSafety: {:?}",
                            sub_check.reason
                        ),
                    });
                    continue;
                }
                match dir_pin.open_descendant_dir(Path::new(&name), allow_cloud) {
                    Ok(sub_pin) => {
                        if sub_pin.is_hidden_or_system().unwrap_or(true) {
                            if include_hidden {
                                skipped.push(SkippedFile {
                                    path: child_path.to_string_lossy().into_owned(),
                                    reason: "HiddenOrSystemFile".to_string(),
                                });
                            }
                            continue;
                        }
                        walk_pinned_dir(
                            scan_safety,
                            root,
                            &sub_pin,
                            &rel_path,
                            depth + 1,
                            recursive,
                            include_hidden,
                            now_secs,
                            out,
                            skipped,
                        )?;
                    }
                    Err(err) => {
                        skipped.push(SkippedFile {
                            path: child_path.to_string_lossy().into_owned(),
                            reason: format!("unable to open subdirectory safely: {err}"),
                        });
                    }
                }
            }
            Ok(ChildProbe::RegularFile(pinned_file)) => {
                let stat = match pinned_file.live_stat() {
                    Ok(s) => s,
                    Err(err) => {
                        skipped.push(SkippedFile {
                            path: child_path.to_string_lossy().into_owned(),
                            reason: format!("FileLockedOrUnsettled: {err}"),
                        });
                        continue;
                    }
                };

                if stat.is_hidden_or_system {
                    if include_hidden {
                        skipped.push(SkippedFile {
                            path: child_path.to_string_lossy().into_owned(),
                            reason: "HiddenOrSystemFile".to_string(),
                        });
                    }
                    continue;
                }

                if let Some(pattern) = match_active_download_or_temp(&name) {
                    skipped.push(SkippedFile {
                        path: child_path.to_string_lossy().into_owned(),
                        reason: format!("ActiveDownloadOrTempFile: matched '{pattern}'"),
                    });
                    continue;
                }

                let mut is_persistent_zero_byte = false;
                if stat.size == 0 {
                    let mtime_secs = stat.mtime_ns / 1_000_000_000;
                    if now_secs.saturating_sub(mtime_secs) < ZERO_BYTE_NEW_THRESHOLD_SECS {
                        skipped.push(SkippedFile {
                            path: child_path.to_string_lossy().into_owned(),
                            reason: "ZeroByteNewFile".to_string(),
                        });
                        continue;
                    }
                    is_persistent_zero_byte = true;
                }

                let file_check = scan_safety.check_path(&child_path, root);
                if !file_check.allowed {
                    skipped.push(SkippedFile {
                        path: child_path.to_string_lossy().into_owned(),
                        reason: format!("FileSafety blocked: {:?}", file_check.reason),
                    });
                    continue;
                }

                let origin_host_fallback = pinned_file
                    .read_download_origin()
                    .ok()
                    .flatten()
                    .and_then(|m| m.host_url)
                    .and_then(|u| host_from_url(&u));

                let safety_warnings = file_check.warnings.clone();
                out.push(EligibleFile {
                    path: child_path,
                    relative_path: rel_path,
                    file_size: stat.size,
                    mtime_ns: stat.mtime_ns,
                    is_persistent_zero_byte,
                    preview_stamp: stat.preview_stamp(),
                    origin_host_fallback,
                    safety_warnings,
                    safety_check: file_check,
                });
            }
            Err(err) => {
                skipped.push(SkippedFile {
                    path: child_path.to_string_lossy().into_owned(),
                    reason: format!("probe blocked: {err}"),
                });
            }
        }
    }

    Ok(())
}

/// Detect partial-download / temporary lock filenames per `SAFETY_AND_UNDO.md` Invariant 5.
pub fn match_active_download_or_temp(filename: &str) -> Option<&'static str> {
    let lower = filename.to_ascii_lowercase();
    if lower.starts_with("~$") {
        return Some("~$*");
    }
    if lower.starts_with(".~lock.") && lower.ends_with('#') {
        return Some(".~lock.*#");
    }
    if lower.starts_with(".syncthing.") && lower.ends_with(".tmp") {
        return Some(".syncthing.*.tmp");
    }

    const PARTIAL_SUFFIXES: &[&str] = &[
        ".crdownload",
        ".part",
        ".tmp",
        ".temp",
        ".partial",
        ".download",
        ".opdownload",
        ".filepart",
        ".aria2",
        ".!ut",
        ".!qb",
        ".bc!",
    ];
    for suffix in PARTIAL_SUFFIXES {
        if lower.ends_with(suffix) {
            return Some(*suffix);
        }
    }
    None
}

fn enrich_origin_host(extraction: &mut ExtractionResult, fallback_host: Option<&str>) {
    let missing = extraction
        .metadata
        .get("origin_host")
        .is_none_or(|v| v.trim().is_empty());
    if missing && let Some(host) = fallback_host {
        extraction
            .metadata
            .insert("origin_host".to_string(), host.to_string());
    }
}

fn host_from_url(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, after)| after).unwrap_or(url);
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next()?.trim().to_ascii_lowercase();
    if host.is_empty() { None } else { Some(host) }
}
