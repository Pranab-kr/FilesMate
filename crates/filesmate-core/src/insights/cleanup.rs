//! Read-only discovery. Mutations require paths from a server-held snapshot.
use crate::{
    FilesMateCore,
    domain::{
        AppError, ConfidenceBand, DecisionTrace, FileCategory, FileId, Proposal, RoutingDecision,
    },
    extract::{ExtractOptions, WorkerPool},
    journal::{BatchExecutionResult, MoveRequest},
    pipeline,
    safety::{PinnedDir, trash::trash_checked},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

fn invalid(s: &str) -> AppError {
    AppError::ValidationError(s.into())
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub path: PathBuf,
    pub size: u64,
    pub age_days: u64,
    pixels: u64,
    sharpness: u32,
    #[serde(skip)]
    hashes: Option<(u64, u64)>,
    #[serde(skip)]
    digest: String,
    #[serde(skip)]
    stamp: String,
    #[serde(skip)]
    root: PathBuf,
}
#[derive(Serialize)]
pub struct Group {
    pub kind: &'static str,
    pub items: Vec<Item>,
}
impl Group {
    fn copies(&self) -> bool {
        matches!(self.kind, "duplicates" | "photos")
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    pub scan_id: String,
    pub groups: Vec<Group>,
    pub total_reclaimable_bytes: u64,
    pub skipped: usize,
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashReport {
    pub trashed_count: usize,
    pub freed_bytes: u64,
    pub failed: Vec<String>,
}

fn hash(core: &FilesMateCore, root: &Path, path: &Path, stamp: &str) -> Result<String, AppError> {
    let allow = core.safety().allow_hydrated_cloud_files();
    let dir = PinnedDir::open_trusted_root(root, allow)?;
    let (dir, name) = PinnedDir::open_parent_under_root(&dir, path, allow)?;
    let mut f = dir.open_file_read_locked(&name, allow)?;
    if f.live_stat()?.preview_stamp() != stamp {
        return Err(invalid("File changed before scan"));
    }
    let (digest, _) = f.compute_blake3()?;
    if f.live_stat()?.preview_stamp() != stamp {
        return Err(invalid("File changed during scan"));
    }
    Ok(digest)
}

pub async fn scan(
    core: &FilesMateCore,
    worker: &WorkerPool,
    roots: &[PathBuf],
    age_days: u64,
    min_bytes: u64,
) -> Result<Scan, AppError> {
    if roots.is_empty() || roots.len() > 16 || min_bytes == 0 {
        return Err(invalid("Select 1–16 folders and a positive size."));
    }
    let safety = core
        .safety()
        .clone()
        .with_max_depth(pipeline::MAX_RECURSIVE_DEPTH);
    let mut groups = vec![];
    let mut skipped = vec![];
    let mut errors = 0;
    let now = chrono::Utc::now().timestamp();
    for (i, root) in roots.iter().enumerate() {
        pipeline::validate_scan_root(core.safety(), root)?;
        if roots[..i]
            .iter()
            .any(|r| r.starts_with(root) || root.starts_with(r))
        {
            return Err(invalid("Choose non-overlapping folders."));
        }
        let files = pipeline::discover_eligible_files(&safety, root, true, false, &mut skipped)?;
        let mut sizes = BTreeMap::new();
        for f in files {
            if !f.path.starts_with(root.join("Duplicates")) {
                sizes.entry(f.file_size).or_insert_with(Vec::new).push(f);
            }
        }
        let mut exact = BTreeMap::<String, Vec<Item>>::new();
        for (size, files) in sizes {
            let repeated = files.len() > 1;
            for f in files {
                let ext = f
                    .path
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let image = matches!(
                    ext.as_str(),
                    "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tiff" | "tif" | "gif"
                );
                let days = now.saturating_sub(f.mtime_ns / 1_000_000_000).max(0) as u64 / 86400;
                if !repeated
                    && !image
                    && (days < age_days || (size < min_bytes && !installer(core, &f.path)))
                {
                    continue;
                }
                let Ok(digest) = hash(core, root, &f.path, &f.preview_stamp) else {
                    errors += 1;
                    continue;
                };
                let mut item = Item {
                    path: f.path,
                    size,
                    age_days: days,
                    pixels: 0,
                    sharpness: 0,
                    hashes: None,
                    digest: digest.clone(),
                    stamp: f.preview_stamp,
                    root: root.clone(),
                };
                if image {
                    let opts = ExtractOptions {
                        compute_perceptual_hashes: true,
                        generate_thumbnail: false,
                        ..Default::default()
                    };
                    if let Ok(ex) = worker.extract_with_options(&item.path, opts).await
                        && ex.content_hash.hex() == digest
                        && let Some(meta) = ex.image
                    {
                        item.hashes = meta.phash.zip(meta.dhash);
                        item.pixels = u64::from(meta.width) * u64::from(meta.height);
                        item.sharpness = meta.sharpness.unwrap_or_default();
                    } else {
                        errors += 1;
                    }
                }
                exact.entry(digest).or_default().push(item);
            }
        }
        let mut singles = vec![];
        for mut items in exact.into_values() {
            if items.len() > 1 {
                items.sort_by(|a, b| a.path.cmp(&b.path));
                groups.push(Group {
                    kind: "duplicates",
                    items,
                });
            } else {
                singles.append(&mut items);
            }
        }
        let (photos, mut others) = photo_groups(singles);
        groups.extend(photos);
        others.retain(|item| item.age_days >= age_days);
        let (installers, mut large): (Vec<_>, Vec<_>) = others
            .into_iter()
            .partition(|item| installer(core, &item.path));
        large.retain(|i| i.size >= min_bytes);
        for (kind, items) in [("installer", installers), ("large", large)] {
            if !items.is_empty() {
                groups.push(Group { kind, items });
            }
        }
    }
    let total_reclaimable_bytes = groups
        .iter()
        .flat_map(|g| g.items.iter().skip(usize::from(g.copies())))
        .map(|i| i.size)
        .sum();
    Ok(Scan {
        scan_id: uuid::Uuid::now_v7().to_string(),
        groups,
        total_reclaimable_bytes,
        skipped: skipped.len() + errors,
    })
}
fn installer(core: &FilesMateCore, path: &Path) -> bool {
    core.safety()
        .environment()
        .downloads_dir
        .as_ref()
        .is_some_and(|dir| path.starts_with(dir))
        && path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "exe" | "msi" | "msix" | "deb" | "rpm" | "appimage"
            )
        })
}

// Compare with the best frame, not the previous frame: a chain of nearly
// matching images must not turn into a recommendation to remove unrelated ones.
fn photo_groups(mut items: Vec<Item>) -> (Vec<Group>, Vec<Item>) {
    items.sort_by_key(|i| (std::cmp::Reverse((i.pixels, i.sharpness)), i.path.clone()));
    let mut photos = Vec::<Group>::new();
    let mut others = vec![];
    for item in items {
        let Some((p, d)) = item.hashes else {
            others.push(item);
            continue;
        };
        if let Some(g) = photos.iter_mut().find(|g| {
            g.items[0]
                .hashes
                .is_some_and(|(a, b)| (a ^ p).count_ones() <= 6 && (b ^ d).count_ones() <= 6)
        }) {
            g.items.push(item);
        } else {
            photos.push(Group {
                kind: "photos",
                items: vec![item],
            });
        }
    }
    photos.retain_mut(|g| {
        if g.items.len() == 1 {
            others.append(&mut g.items);
            false
        } else {
            true
        }
    });
    (photos, others)
}

impl Scan {
    fn selected<'a>(
        &'a self,
        core: &FilesMateCore,
        paths: &[PathBuf],
        organize: bool,
    ) -> Result<Vec<&'a Item>, AppError> {
        let set: HashSet<_> = paths.iter().collect();
        if paths.is_empty() || paths.len() != set.len() {
            return Err(invalid("Select unique cleanup candidates."));
        }
        let mut selected = vec![];
        for g in &self.groups {
            let picks = g
                .items
                .iter()
                .filter(|item| set.contains(&item.path))
                .collect::<Vec<_>>();
            if picks.is_empty() {
                continue;
            }
            if organize && !g.copies() {
                return Err(invalid("Only duplicate and photo groups can be organized."));
            }
            if g.copies()
                && !g.items.iter().any(|i| {
                    !set.contains(&i.path)
                        && hash(core, &i.root, &i.path, &i.stamp)
                            .is_ok_and(|digest| digest == i.digest)
                })
            {
                return Err(invalid("Keep at least one unchanged file in each group."));
            }
            selected.extend(picks);
        }
        if selected.len() != paths.len() {
            return Err(invalid("Selection is outside the scan."));
        }
        Ok(selected)
    }
    pub fn organize(
        &self,
        core: &FilesMateCore,
        paths: &[PathBuf],
    ) -> Result<BatchExecutionResult, AppError> {
        let items = self.selected(core, paths, true)?;
        let root = &items[0].root;
        let mut requests = vec![];
        for item in items {
            if &item.root != root {
                return Err(invalid("Organize one root at a time."));
            }
            let dest = root.join("Duplicates").join(
                item.path
                    .file_name()
                    .ok_or_else(|| invalid("Missing filename"))?,
            );
            let mut trace = DecisionTrace::minimal(
                FileCategory::Other,
                1.,
                RoutingDecision::AutoApply,
                "{original}",
            );
            trace.preview_blake3 = Some(item.digest.clone());
            trace.preview_stamp = Some(item.stamp.clone());
            let proposal = Proposal {
                file_id: FileId::new(),
                source_path: item.path.to_string_lossy().into_owned(),
                proposed_dest_path: dest.to_string_lossy().into_owned(),
                category: FileCategory::Other,
                confidence: 1.,
                confidence_band: ConfidenceBand::High,
                routing_decision: RoutingDecision::AutoApply,
                decision_trace: trace.clone(),
                warnings: vec![],
                rule_id: None,
            };
            requests.push(MoveRequest {
                source_path: item.path.clone(),
                dest_path: dest,
                proposal,
                decision_trace: trace,
            });
        }
        core.journal().organize_scanned_duplicates(root, requests)
    }
    pub fn trash(
        &self,
        core: &FilesMateCore,
        paths: &[PathBuf],
        confirmed: bool,
    ) -> Result<TrashReport, AppError> {
        if !confirmed {
            return Err(invalid("Confirm the selected files first."));
        }
        let mut result = TrashReport::default();
        let safety = core
            .safety()
            .clone()
            .with_max_depth(pipeline::MAX_RECURSIVE_DEPTH);
        for item in self.selected(core, paths, false)? {
            match trash_checked(
                &item.path,
                Some(&item.root),
                "confirmed cleanup",
                &safety,
                core.journal(),
                Some((&item.stamp, &item.digest)),
            ) {
                Ok(record) => {
                    result.trashed_count += 1;
                    result.freed_bytes += record.file_size;
                }
                Err(e) => result.failed.push(format!("{}: {e}", item.path.display())),
            }
        }
        Ok(result)
    }
}
