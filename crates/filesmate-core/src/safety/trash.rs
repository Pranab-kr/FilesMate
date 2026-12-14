use std::path::Path;

use chrono::Utc;
use uuid::Uuid;

use crate::domain::{AppError, SafetyBlockReason, TrashAuditRecord};
use crate::journal::MoveJournal;
use crate::safety::policy::{FileSafety, paths_equal_normalized};
use crate::safety::reparse::{ChildProbe, PinnedDir};

/// Returns `true` iff `path` resolves inside the platform's OS Trash / Recycle Bin storage
/// directory (`$Recycle.Bin` on Windows; FreeDesktop.org `Trash/files` or `.Trash[-<uid>]/files`
/// on Linux), so post-trash verification proves the tracked file actually landed in OS Trash
/// rather than being moved elsewhere during a pathname replacement race (I3).
pub fn is_os_trash_location(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        let norm = raw.replace('\\', "/").to_ascii_lowercase();
        norm.contains("/$recycle.bin/")
    }
    #[cfg(not(windows))]
    {
        raw.contains("/Trash/files/")
            || (raw.contains("/.Trash-") && raw.contains("/files/"))
            || (raw.contains("/.Trash/") && raw.contains("/files/"))
    }
}

/// Send an explicitly user-confirmed file to the OS Trash / Recycle Bin using `trash >= 5.4.1`
/// (which enforces the Windows recycle-only safety fix so files are never silently permanently
/// deleted if the Recycle Bin is full or disabled):
/// 1. Enforce `FileSafety` invariants (root/subtree denylist, code project, hidden/system, reparse).
/// 2. Pin parent directory strictly via trusted root (keeping `parent_pin` open throughout OS Trash
///    delegation so the parent directory cannot be swapped or renamed underneath us, I3).
/// 3. Verify live handle identity + full 64-hex BLAKE3 on an exclusive-write-locked handle.
/// 4. Persist write-ahead audit record in `trash_audit_log` (`synchronous = FULL`) BEFORE calling
///    `trash::delete(path)` so a crash after OS Trash relocation never loses audit evidence (I3).
/// 5. Open a non-conflicting tracking handle (`open_file_tracker`) pinned to the exact verified
///    inode/FileIndex before dropping the exclusive handle, invoke `trash::delete(path)`, and
///    verify post-trash strictly that:
///    - `parent_pin.probe_child` returns `Ok(ChildProbe::Absent)` (failing closed on any `Err` or
///      unexpected entry!),
///    - `tracker.live_identity()` still equals `expected_identity`, AND
///    - `tracker.final_path()` resolves inside the OS Trash / Recycle Bin (`is_os_trash_location`)
///      and NOT at `canonical_target_path` (catching any concurrent move + replacement race!).
pub fn trash_file(
    path: &Path,
    watched_root: Option<&Path>,
    cleanup_reason: &str,
    safety: &FileSafety,
    journal: &MoveJournal,
) -> Result<TrashAuditRecord, AppError> {
    trash_checked(path, watched_root, cleanup_reason, safety, journal, None)
}

pub(crate) fn trash_checked(
    path: &Path,
    watched_root: Option<&Path>,
    cleanup_reason: &str,
    safety: &FileSafety,
    journal: &MoveJournal,
    preview: Option<(&str, &str)>,
) -> Result<TrashAuditRecord, AppError> {
    if cleanup_reason.trim().is_empty() {
        return Err(AppError::ValidationError(
            "cleanup_reason must be non-empty when trashing a file".into(),
        ));
    }

    // 1. Enforce FileSafety invariants (root/subtree denylist, code project, hidden/system, reparse).
    safety.ensure_allowed(path, watched_root)?;

    let allow_cloud = safety.allow_hydrated_cloud_files();

    // 2. Pin parent strictly via trusted root (and keep `parent_pin` held through OS Trash!).
    let (parent_pin, name) = if let Some(root) = watched_root {
        let root_pin = PinnedDir::open_trusted_root(root, allow_cloud)?;
        PinnedDir::open_parent_under_root(&root_pin, path, allow_cloud)?
    } else {
        let parent = path.parent().ok_or_else(|| {
            AppError::ValidationError(format!(
                "cannot trash path without parent: {}",
                path.display()
            ))
        })?;
        let leaf =
            path.file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| AppError::PathProtected {
                    path: path.to_string_lossy().into_owned(),
                    reason: SafetyBlockReason::InvalidUtf8Filename,
                })?;
        let pin = PinnedDir::open_trusted_root(parent, allow_cloud)?;
        (pin, leaf.to_string())
    };

    let mut pinned_file = parent_pin.open_file_for_move(&name, allow_cloud)?;
    let stat = pinned_file.live_stat()?;
    if stat.is_hidden_or_system {
        return Err(AppError::PathProtected {
            path: path.to_string_lossy().into_owned(),
            reason: SafetyBlockReason::HiddenOrSystemFile,
        });
    }
    let stamp = stat.preview_stamp();
    let expected_identity = stat.identity;
    let (blake3_hex, file_size) = pinned_file.compute_blake3()?;
    if preview.is_some_and(|(expected, digest)| stamp != expected || digest != blake3_hex) {
        return Err(AppError::FileLocked(
            "File changed since cleanup scan. Scan again.".into(),
        ));
    }
    let canonical_target_path = pinned_file
        .final_path()
        .unwrap_or_else(|_| path.to_path_buf());

    // 3. Re-verify handle & directory binding, then open non-conflicting tracker handle on the
    // exact verified object BEFORE releasing the write-blocking handle.
    let live_identity = pinned_file.live_identity()?;
    let parent_intact = parent_pin.live_identity()? == *parent_pin.identity();
    let entry_intact = parent_pin.verify_child_file_identity(&name, &expected_identity)?;
    if live_identity != expected_identity || !parent_intact || !entry_intact {
        return Err(AppError::FileLocked(format!(
            "file or parent identity changed immediately before OS trash: {}",
            path.display()
        )));
    }

    let tracker = parent_pin.open_file_tracker(&name, allow_cloud)?;
    if tracker.live_identity()? != expected_identity {
        return Err(AppError::FileLocked(format!(
            "file identity changed while acquiring trash tracking handle: {}",
            path.display()
        )));
    }

    let trash_id = Uuid::now_v7().hyphenated().to_string();
    let record = TrashAuditRecord {
        trash_id: trash_id.clone(),
        original_path: path.to_string_lossy().into_owned(),
        blake3_hex,
        file_size,
        cleanup_reason: cleanup_reason.to_string(),
        trashed_at: Utc::now().to_rfc3339(),
    };

    // 4. Write-ahead durable persistence into `trash_audit_log` (WAL, synchronous = FULL)
    // STRICTLY BEFORE delegating to OS Trash so a crash after relocation never drops audit proof.
    journal.record_trash_audit(&record)?;

    tracing::info!(
        trash_id = %record.trash_id,
        path = %path.display(),
        identity = %expected_identity,
        blake3 = %record.blake3_hex,
        file_size = record.file_size,
        cleanup_reason = %record.cleanup_reason,
        "write-ahead trash audit persisted; delegating to OS Trash / Recycle Bin"
    );

    // Release exclusive move handle while KEEPING `parent_pin` and `tracker` open.
    // Note: OS Trash APIs (`IFileOperation` / FreeDesktop `trash::delete`) accept only a pathname;
    // step 6 strictly verifies that our exact tracked object landed inside OS Trash.
    drop(pinned_file);

    // 5. Delegate strictly to OS Trash / Recycle Bin (`trash >= 5.4.1`) using the verified canonical path.
    let trash_result = trash::delete(&canonical_target_path);

    if let Err(err) = trash_result {
        // Roll back the write-ahead audit row ONLY if our exact verified file (same identity AND
        // identical BLAKE3 digest) is still intact at `path`!
        let still_intact = match parent_pin.probe_child(&name, allow_cloud) {
            Ok(ChildProbe::RegularFile(mut live)) => {
                live.live_identity().ok().as_ref() == Some(&expected_identity)
                    && live.compute_blake3().ok().map(|(h, _)| h).as_deref()
                        == Some(record.blake3_hex.as_str())
            }
            _ => false,
        };
        drop(tracker);
        drop(parent_pin);
        if still_intact {
            let _ = journal.delete_trash_audit(&trash_id);
            return Err(AppError::Internal(format!(
                "OS Trash / Recycle Bin refused to move '{}': {err}",
                path.display()
            )));
        }
        return Err(AppError::ManualReviewRequired(format!(
            "OS Trash returned error '{err}', and original file '{}' could not be confirmed intact with expected identity and digest (audit row {trash_id} preserved)",
            path.display()
        )));
    }

    // 6. Strict post-trash tracking verification (I3):
    // - `parent_pin.probe_child` MUST return `Ok(ChildProbe::Absent)` (any `Err` or surviving entry fails closed);
    // - `tracker.live_identity()` MUST still equal `expected_identity`; AND
    // - `tracker.final_path()` MUST resolve inside OS Trash (`is_os_trash_location`) and NOT at origin!
    let origin_confirmed_absent = matches!(
        parent_pin.probe_child(&name, allow_cloud),
        Ok(ChildProbe::Absent)
    );
    let tracker_id_intact = tracker.live_identity().ok().as_ref() == Some(&expected_identity);
    let tracker_after_path = tracker.final_path().ok();
    let relocated_into_os_trash = tracker_after_path.as_ref().is_some_and(|after_path| {
        !paths_equal_normalized(after_path, &canonical_target_path)
            && is_os_trash_location(after_path)
    });

    drop(tracker);
    drop(parent_pin);

    if !(origin_confirmed_absent && tracker_id_intact && relocated_into_os_trash) {
        tracing::error!(
            trash_id = %record.trash_id,
            path = %path.display(),
            origin_confirmed_absent,
            tracker_id_intact,
            after_path = ?tracker_after_path,
            "CRITICAL: OS Trash post-verification failed — tracked file did not confirm relocation into OS Trash"
        );
        return Err(AppError::ManualReviewRequired(format!(
            "OS Trash reported success for '{}', but tracked verified file did not confirm relocation into OS Trash (origin_absent={origin_confirmed_absent}, id_intact={tracker_id_intact}, after_path={tracker_after_path:?}; audit row {} preserved)",
            path.display(),
            record.trash_id
        )));
    }

    Ok(record)
}
