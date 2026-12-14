mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use filesmate_core::FilesMateCore;
#[cfg(windows)]
use filesmate_core::domain::SafetyWarning;
use filesmate_core::domain::{AppError, OperationId, SafetyBlockReason};
use filesmate_core::safety::reparse::{
    FILE_ATTR_OFFLINE, FILE_ATTR_RECALL_ON_DATA_ACCESS, FILE_ATTR_REPARSE_POINT,
    IO_REPARSE_TAG_APPEXECLINK, IO_REPARSE_TAG_CLOUD, IO_REPARSE_TAG_MOUNT_POINT,
    IO_REPARSE_TAG_SYMLINK,
};
use filesmate_core::safety::{
    ChildProbe, CollisionStrategy, FileIdentity, MoveExecConfig, MoveOutcome, MoveWriteAheadHooks,
    NoopMoveHooks, PinnedDir, classify_reparse_tag, execute_move_no_clobber, trash_file,
};

use common::{TestSandbox, blake3_hex, write_bytes};

#[test]
fn reparse_tag_classifier_fails_closed_on_symlinks_junctions_cloud_and_unknown_tags() {
    assert!(classify_reparse_tag(0, 0, false).is_ok());

    for tag in [
        IO_REPARSE_TAG_SYMLINK,
        IO_REPARSE_TAG_MOUNT_POINT,
        IO_REPARSE_TAG_APPEXECLINK,
        0x8000_9999, // unknown tag MUST fail closed!
    ] {
        let err = classify_reparse_tag(tag, FILE_ATTR_REPARSE_POINT, true)
            .expect_err("reparse tag must fail closed");
        assert!(matches!(
            err,
            SafetyBlockReason::SymlinkOrReparsePoint { .. }
        ));
    }

    // Dehydrated cloud placeholder (RECALL_ON_DATA_ACCESS or OFFLINE) rejected even if hydrated allowed.
    assert_eq!(
        classify_reparse_tag(
            IO_REPARSE_TAG_CLOUD,
            FILE_ATTR_REPARSE_POINT | FILE_ATTR_RECALL_ON_DATA_ACCESS,
            true
        ),
        Err(SafetyBlockReason::CloudPlaceholderDehydrated)
    );
    assert_eq!(
        classify_reparse_tag(
            IO_REPARSE_TAG_CLOUD,
            FILE_ATTR_REPARSE_POINT | FILE_ATTR_OFFLINE,
            true
        ),
        Err(SafetyBlockReason::CloudPlaceholderDehydrated)
    );

    // Hydrated cloud placeholder blocked by default, allowed only when opted in.
    assert_eq!(
        classify_reparse_tag(IO_REPARSE_TAG_CLOUD, FILE_ATTR_REPARSE_POINT, false),
        Err(SafetyBlockReason::CloudPlaceholderDehydrated)
    );
    assert!(classify_reparse_tag(IO_REPARSE_TAG_CLOUD, FILE_ATTR_REPARSE_POINT, true).is_ok());
}

#[test]
fn pinned_handle_identity_roundtrip_and_real_reparse_rejection() {
    let sb = TestSandbox::new();
    let sample = sb.workspace.join("sample.txt");
    write_bytes(&sample, b"hello filesmate");

    let dir = PinnedDir::open_root(&sb.workspace, false).expect("pin workspace");
    let mut file = dir.open_file_read("sample.txt", false).expect("open file");
    let id = file.live_identity().expect("live identity");
    let db_str = id.to_db_string();
    let parsed = FileIdentity::parse(&db_str).expect("parse FileIdentity");
    assert_eq!(id, parsed);

    let (hash, len) = file.compute_blake3().expect("compute blake3");
    assert_eq!(hash, blake3_hex(b"hello filesmate"));
    assert_eq!(len, 15);
    drop(file);

    // Windows real NTFS directory junction rejection (works unprivileged via `cmd /C mklink /J`).
    #[cfg(windows)]
    {
        let target_dir = sb.root.join("outside_target");
        fs::create_dir_all(&target_dir).unwrap();
        let junction_dir = sb.workspace.join("linked_dir");

        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_dir.to_string_lossy(),
                &target_dir.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink /J");
        assert!(
            status.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );

        let probe = dir
            .probe_child("linked_dir", false)
            .expect("probe junction");
        assert!(
            matches!(probe, ChildProbe::SymlinkOrReparse { .. }),
            "expected SymlinkOrReparse for NTFS junction, got {probe:?}"
        );

        let safety_res = sb.safety.check_watch_root(&junction_dir);
        fs::write(target_dir.join("example.txt"), "fixture").unwrap();
        assert!(filesmate_worker_api::input::open(&target_dir.join("example.txt")).is_ok());
        assert!(filesmate_worker_api::input::open(&junction_dir.join("example.txt")).is_err());
        assert!(
            matches!(
                safety_res.reason,
                Some(SafetyBlockReason::SymlinkOrReparsePoint { .. })
            ),
            "FileSafety must reject NTFS junction root, got {safety_res:?}"
        );

        // Clean up junction cleanly before tempdir drops.
        let _ = fs::remove_dir(&junction_dir);
    }

    // Linux real symlink rejection.
    #[cfg(target_os = "linux")]
    {
        let outside = sb.root.join("outside.txt");
        write_bytes(&outside, b"secret");
        let link = sb.workspace.join("evil_link.txt");
        std::os::unix::fs::symlink(&outside, &link).expect("create symlink");

        let probe = dir.probe_child("evil_link.txt", false).expect("probe");
        assert!(matches!(probe, ChildProbe::SymlinkOrReparse { .. }));

        let safety_res = sb.safety.check_path(&link, &sb.workspace);
        assert!(matches!(
            safety_res.reason,
            Some(SafetyBlockReason::SymlinkOrReparsePoint { .. })
        ));
    }
}

struct RecordingHooks {
    candidates: Vec<PathBuf>,
    cross_device_entered: bool,
    staging_id_recorded: bool,
    staging_committed: bool,
    retire_paths: Vec<PathBuf>,
}

impl RecordingHooks {
    fn new() -> Self {
        Self {
            candidates: Vec::new(),
            cross_device_entered: false,
            staging_id_recorded: false,
            staging_committed: false,
            retire_paths: Vec::new(),
        }
    }
}

impl MoveWriteAheadHooks for RecordingHooks {
    fn on_candidate_dest(&mut self, dest_path: &Path) -> Result<(), AppError> {
        self.candidates.push(dest_path.to_path_buf());
        Ok(())
    }
    fn on_enter_cross_device(&mut self, _staging_path: &Path) -> Result<(), AppError> {
        self.cross_device_entered = true;
        Ok(())
    }
    fn on_staging_created(&mut self, _staging_identity: &FileIdentity) -> Result<(), AppError> {
        self.staging_id_recorded = true;
        Ok(())
    }
    fn on_staging_committed(
        &mut self,
        _dest_path: &Path,
        _dest_identity: &FileIdentity,
    ) -> Result<(), AppError> {
        self.staging_committed = true;
        Ok(())
    }
    fn on_retire_path_prepared(&mut self, retire_path: &Path) -> Result<(), AppError> {
        self.retire_paths.push(retire_path.to_path_buf());
        Ok(())
    }
}

#[test]
fn collision_suffix_writes_ahead_and_never_overwrites() {
    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("Invoices");
    fs::create_dir_all(&dst_dir).unwrap();

    // Occupy both `invoice.pdf` and `invoice (2).pdf`.
    write_bytes(&dst_dir.join("invoice.pdf"), b"existing-1");
    write_bytes(&dst_dir.join("invoice (2).pdf"), b"existing-2");

    let src = sb.workspace.join("incoming.pdf");
    write_bytes(&src, b"new-invoice-content");

    let pin_src = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let mut f = pin_src.open_file_read("incoming.pdf", false).unwrap();
    let src_id = f.live_identity().unwrap();
    let (src_hash, _) = f.compute_blake3().unwrap();
    drop(f);

    let mut hooks = RecordingHooks::new();
    let outcome = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src,
        &dst_dir.join("invoice.pdf"),
        &src_id,
        &src_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &MoveExecConfig::default(),
        &mut hooks,
    )
    .expect("move should succeed with suffix (3)");

    match outcome {
        MoveOutcome::Committed {
            final_dest_path,
            used_collision_suffix,
            is_cross_device,
            ..
        } => {
            assert!(used_collision_suffix);
            assert!(!is_cross_device);
            assert_eq!(final_dest_path, dst_dir.join("invoice (3).pdf"));
        }
        other => panic!("expected Committed, got {other:?}"),
    }

    assert_eq!(
        hooks.candidates.last(),
        Some(&dst_dir.join("invoice (3).pdf"))
    );
    assert_eq!(
        fs::read(dst_dir.join("invoice.pdf")).unwrap(),
        b"existing-1"
    );
    assert_eq!(
        fs::read(dst_dir.join("invoice (2).pdf")).unwrap(),
        b"existing-2"
    );
    assert_eq!(
        fs::read(dst_dir.join("invoice (3).pdf")).unwrap(),
        b"new-invoice-content"
    );
    assert!(!src.exists());
}

#[test]
fn kernel_handle_rename_no_clobber_atomically_rejects_existing_target() {
    use filesmate_core::safety::RenameOutcome;

    let sb = TestSandbox::new();
    let src = sb.workspace.join("race_src.txt");
    let occupied = sb.workspace.join("race_target.txt");
    write_bytes(&src, b"source-winner");
    write_bytes(&occupied, b"existing-must-survive");

    let dir = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let src_handle = dir.open_file_for_move("race_src.txt", false).unwrap();

    // Call kernel handle-based no-clobber rename directly WITHOUT any pre-probe!
    let res = src_handle
        .rename_no_clobber_into(&dir, "race_src.txt", &dir, "race_target.txt")
        .expect("kernel no-clobber call should return AlreadyExists cleanly");
    drop(src_handle);

    assert_eq!(res, RenameOutcome::AlreadyExists);
    assert_eq!(fs::read(&src).unwrap(), b"source-winner");
    assert_eq!(fs::read(&occupied).unwrap(), b"existing-must-survive");
}

#[test]
fn unsupported_filesystem_fails_closed_without_fallback() {
    let sb = TestSandbox::new();
    let src = sb.workspace.join("keep_me.pdf");
    write_bytes(&src, b"precious-bytes");
    let dst = sb.workspace.join("moved.pdf");

    let pin_src = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let mut f = pin_src.open_file_read("keep_me.pdf", false).unwrap();
    let src_id = f.live_identity().unwrap();
    let (src_hash, _) = f.compute_blake3().unwrap();
    drop(f);

    let cfg = MoveExecConfig {
        simulate_unsupported_fs: true,
        ..MoveExecConfig::default()
    };

    let err = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src,
        &dst,
        &src_id,
        &src_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg,
        &mut NoopMoveHooks,
    )
    .expect_err("must fail closed with UnsupportedFilesystem");

    assert!(matches!(err, AppError::UnsupportedFilesystem(_)));
    assert!(src.exists(), "source must remain untouched");
    assert_eq!(fs::read(&src).unwrap(), b"precious-bytes");
    assert!(!dst.exists(), "destination must not exist");
}

#[test]
fn forced_cross_volume_verified_move_and_concurrent_source_edit_hold() {
    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("CrossVolTarget");
    fs::create_dir_all(&dst_dir).unwrap();

    // 1. Clean forced EXDEV verified move.
    let src1 = sb.workspace.join("report.pdf");
    let data1 = b"quarterly financial report payload 2026";
    write_bytes(&src1, data1);

    let pin_src = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let mut f1 = pin_src.open_file_read("report.pdf", false).unwrap();
    let id1 = f1.live_identity().unwrap();
    let (hash1, _) = f1.compute_blake3().unwrap();
    drop(f1);

    let mut hooks1 = RecordingHooks::new();
    let cfg_exdev = MoveExecConfig {
        force_cross_device: true,
        ..MoveExecConfig::default()
    };
    let op1 = OperationId::new().to_string();
    let outcome1 = execute_move_no_clobber(
        &op1,
        &src1,
        &dst_dir.join("report_moved.pdf"),
        &id1,
        &hash1,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_exdev,
        &mut hooks1,
    )
    .expect("forced EXDEV move should commit");

    assert!(hooks1.cross_device_entered);
    assert!(hooks1.staging_id_recorded);
    assert!(hooks1.staging_committed);
    assert!(matches!(
        outcome1,
        MoveOutcome::Committed {
            is_cross_device: true,
            ..
        }
    ));
    assert!(!src1.exists(), "verified source must be retired cleanly");
    assert_eq!(fs::read(dst_dir.join("report_moved.pdf")).unwrap(), data1);
    assert!(
        !dst_dir.join(format!(".filesmate-stage-{op1}")).exists(),
        "staging artifact must be published/removed"
    );

    // 2. Concurrent source modification right before Step 13 MUST abort retirement & preserve BOTH files!
    let src2 = sb.workspace.join("concurrent.txt");
    let orig_data = b"original bytes before concurrent edit";
    let edited_data = b"CONCURRENTLY MODIFIED BY USER EDITOR!";
    write_bytes(&src2, orig_data);

    let mut f2 = pin_src.open_file_read("concurrent.txt", false).unwrap();
    let id2 = f2.live_identity().unwrap();
    let (hash2, _) = f2.compute_blake3().unwrap();
    drop(f2);

    let touched = Arc::new(Mutex::new(false));
    let touched_clone = Arc::clone(&touched);
    let cfg_race = MoveExecConfig {
        force_cross_device: true,
        test_allow_share_write_for_race_sim: true,
        on_before_source_retire: Some(Arc::new(move |source_path: &Path| {
            fs::write(source_path, edited_data).expect("simulate concurrent write");
            *touched_clone.lock().unwrap() = true;
        })),
        ..MoveExecConfig::default()
    };

    let op2 = OperationId::new().to_string();
    let outcome2 = execute_move_no_clobber(
        &op2,
        &src2,
        &dst_dir.join("concurrent_moved.txt"),
        &id2,
        &hash2,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_race,
        &mut RecordingHooks::new(),
    )
    .expect("race test should return NeedsManualReview rather than panic/delete");

    assert!(*touched.lock().unwrap());
    assert!(
        matches!(
            outcome2,
            MoveOutcome::NeedsManualReview {
                is_cross_device: true,
                ..
            }
        ),
        "expected NeedsManualReview on concurrent source modification, got {outcome2:?}"
    );
    // CRITICAL INVARIANT: BOTH source (with user's new bytes!) AND dest (with original bytes!) MUST survive!
    assert!(src2.exists(), "modified source MUST NOT be unlinked");
    assert_eq!(fs::read(&src2).unwrap(), edited_data);
    assert_eq!(
        fs::read(dst_dir.join("concurrent_moved.txt")).unwrap(),
        orig_data
    );
}

#[cfg(windows)]
#[test]
fn windows_ntfs_ads_handle_inspection_allows_zone_identifier_and_holds_custom_ads() {
    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("AdsTarget");
    fs::create_dir_all(&dst_dir).unwrap();

    // 1. File with ONLY `:Zone.Identifier` ADS succeeds cross-volume move.
    let zone_src = sb.workspace.join("downloaded.pdf");
    write_bytes(&zone_src, b"pdf-with-zone-id");
    let zone_stream = format!("{}:Zone.Identifier", zone_src.display());
    fs::write(
        &zone_stream,
        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://stripe.com\r\n",
    )
    .expect("write Zone.Identifier ADS");

    let pin = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let mut zf = pin.open_file_read("downloaded.pdf", false).unwrap();
    let zid = zf.live_identity().unwrap();
    let (zhash, _) = zf.compute_blake3().unwrap();
    drop(zf);

    let cfg = MoveExecConfig {
        force_cross_device: true,
        ..MoveExecConfig::default()
    };
    let z_outcome = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &zone_src,
        &dst_dir.join("downloaded.pdf"),
        &zid,
        &zhash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg,
        &mut NoopMoveHooks,
    )
    .expect("Zone.Identifier-only ADS must not block cross-volume move");
    match z_outcome {
        MoveOutcome::Committed { warnings, .. } => {
            assert!(
                warnings.is_empty(),
                "Zone.Identifier-only cross-volume move should succeed cleanly without spurious warnings, got {warnings:?}"
            );
        }
        other => panic!("expected Committed, got {other:?}"),
    }

    // 2. File with custom non-Zone.Identifier ADS MUST fail closed -> NeedsManualReview with MetadataLossRiskCrossVolume!
    let custom_src = sb.workspace.join("custom_ads.txt");
    write_bytes(&custom_src, b"important-file-with-custom-stream");
    let custom_stream = format!("{}:custom_meta", custom_src.display());
    fs::write(&custom_stream, b"extended-metadata-payload").expect("write custom NTFS ADS");

    let mut cf = pin.open_file_read("custom_ads.txt", false).unwrap();
    let cid = cf.live_identity().unwrap();
    let (chash, _) = cf.compute_blake3().unwrap();
    drop(cf);

    let c_outcome = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &custom_src,
        &dst_dir.join("custom_ads.txt"),
        &cid,
        &chash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg,
        &mut NoopMoveHooks,
    )
    .expect("custom ADS check should return NeedsManualReview");

    match c_outcome {
        MoveOutcome::NeedsManualReview { warnings, .. } => {
            assert!(
                warnings
                    .iter()
                    .any(|w| matches!(w, SafetyWarning::MetadataLossRiskCrossVolume { .. })),
                "expected MetadataLossRiskCrossVolume warning, got {warnings:?}"
            );
        }
        other => panic!("expected NeedsManualReview for non-Zone.Identifier ADS, got {other:?}"),
    }
    assert!(
        custom_src.exists(),
        "source with custom ADS must remain untouched"
    );
    assert!(!dst_dir.join("custom_ads.txt").exists());
}

#[cfg(windows)]
#[test]
fn windows_active_write_handle_returns_file_locked() {
    use std::fs::OpenOptions;
    let sb = TestSandbox::new();
    let locked_path = sb.workspace.join("active_download.bin");
    write_bytes(&locked_path, b"partial");

    // Hold an open write handle on the file (simulating a browser/editor writing to it).
    let _writer = OpenOptions::new()
        .write(true)
        .open(&locked_path)
        .expect("open for write");

    let pin = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let err = pin
        .open_file_for_move("active_download.bin", false)
        .expect_err("FILE_SHARE_READ must reject actively written file");
    assert!(
        matches!(err, AppError::FileLocked(_)),
        "expected FileLocked, got {err:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_retire_namespace_regression_seams_preserve_files() {
    use std::os::unix::fs::PermissionsExt;

    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("LinuxCrossTarget");
    fs::create_dir_all(&dst_dir).unwrap();

    // (a) Leaf replacement right before quarantine rename restores unrelated file untouched.
    let src_a = sb.workspace.join("replace_me.txt");
    write_bytes(&src_a, b"original-a");
    let pin = PinnedDir::open_root(&sb.workspace, false).unwrap();
    let mut fa = pin.open_file_read("replace_me.txt", false).unwrap();
    let ida = fa.live_identity().unwrap();
    let (hasha, _) = fa.compute_blake3().unwrap();
    drop(fa);

    let cfg_a = MoveExecConfig {
        force_cross_device: true,
        on_before_linux_retire_rename: Some(Arc::new(|dir: &Path, name: &str| {
            let tmp = dir.join("unrelated_swap.tmp");
            fs::write(&tmp, b"UNRELATED-NEW-FILE").unwrap();
            fs::rename(&tmp, dir.join(name)).unwrap();
        })),
        ..MoveExecConfig::default()
    };

    let out_a = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src_a,
        &dst_dir.join("replace_me_dest.txt"),
        &ida,
        &hasha,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_a,
        &mut RecordingHooks::new(),
    )
    .expect("swap regression must return NeedsManualReview");
    assert!(matches!(out_a, MoveOutcome::NeedsManualReview { .. }));
    assert_eq!(fs::read(&src_a).unwrap(), b"UNRELATED-NEW-FILE");

    // (b) Post-verification test seam weakens retire dir permissions to 0o755 -> zero unlinks!
    let src_b = sb.workspace.join("weaken_mode.txt");
    write_bytes(&src_b, b"original-b");
    let mut fb = pin.open_file_read("weaken_mode.txt", false).unwrap();
    let idb = fb.live_identity().unwrap();
    let (hashb, _) = fb.compute_blake3().unwrap();
    drop(fb);

    let cfg_b = MoveExecConfig {
        force_cross_device: true,
        on_after_linux_retire_verify: Some(Arc::new(|retire_dir: &Path| {
            fs::set_permissions(retire_dir, fs::Permissions::from_mode(0o755)).unwrap();
        })),
        ..MoveExecConfig::default()
    };

    let out_b = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src_b,
        &dst_dir.join("weaken_mode_dest.txt"),
        &idb,
        &hashb,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_b,
        &mut RecordingHooks::new(),
    )
    .expect("weakened retire dir must fail closed");
    assert!(matches!(
        out_b,
        MoveOutcome::NeedsManualReview { ref conflict_reason, .. }
            if conflict_reason == "retire_namespace_unprotected"
    ));
    assert_eq!(fs::read(&src_b).unwrap(), b"original-b");
}

#[test]
fn trash_file_rejects_protected_paths_before_touching_os_trash() {
    let sb = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(sb.app_paths.clone(), sb.safety.clone())
        .expect("open core");

    let secret_in_appdata = sb.app_paths.data_dir.join("journal.db");
    let err = trash_file(
        &secret_in_appdata,
        None,
        "test_protected",
        core.safety(),
        core.journal(),
    )
    .expect_err("trash_file must refuse protected AppData files");
    assert!(matches!(
        err,
        AppError::PathProtected {
            reason: SafetyBlockReason::AppDataSubtree { .. },
            ..
        }
    ));

    // Also verify I3 `is_os_trash_location` strictly requires OS Trash storage paths and rejects
    // arbitrary live non-Trash paths (catching concurrent move + replacement races!).
    #[cfg(windows)]
    {
        assert!(filesmate_core::safety::trash::is_os_trash_location(
            Path::new(r"\\?\C:\$Recycle.Bin\S-1-5-21-1234\$RABCD12.pdf")
        ));
        assert!(!filesmate_core::safety::trash::is_os_trash_location(
            Path::new(r"C:\Temp\moved_away.pdf")
        ));
    }
    #[cfg(not(windows))]
    {
        assert!(filesmate_core::safety::trash::is_os_trash_location(
            Path::new("/home/alice/.local/share/Trash/files/old.pdf")
        ));
        assert!(filesmate_core::safety::trash::is_os_trash_location(
            Path::new("/mnt/data/.Trash-1000/files/old.pdf")
        ));
        assert!(!filesmate_core::safety::trash::is_os_trash_location(
            Path::new("/tmp/moved_away.pdf")
        ));
    }
}

#[test]
fn concurrent_collision_retry_persists_every_bumped_dest_path_write_ahead() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("RaceDest");
    fs::create_dir_all(&dst_dir).unwrap();

    let src = sb.workspace.join("incoming.pdf");
    write_bytes(&src, b"winner-payload");

    let pin = PinnedDir::open_trusted_root(&sb.workspace, false).unwrap();
    let mut f = pin.open_file_read("incoming.pdf", false).unwrap();
    let src_id = f.live_identity().unwrap();
    let (src_hash, _) = f.compute_blake3().unwrap();
    drop(f);

    // Inject two real concurrent destination collisions right AFTER pre-probe & write-ahead
    // and right BEFORE the kernel atomic no-clobber rename syscall:
    //   1st attempt (`report.pdf`)     -> competitor creates `report.pdf`     -> AlreadyExists
    //   2nd attempt (`report (2).pdf`) -> competitor creates `report (2).pdf` -> AlreadyExists
    //   3rd attempt (`report (3).pdf`) -> succeeds!
    let race_count = Arc::new(AtomicU32::new(0));
    let race_count_hook = Arc::clone(&race_count);
    let cfg = MoveExecConfig {
        on_before_rename: Some(Arc::new(move |dir: &Path, name: &str| {
            let n = race_count_hook.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                fs::write(dir.join(name), format!("competitor-{n}")).expect("create racer");
            }
        })),
        ..MoveExecConfig::default()
    };

    let mut hooks = RecordingHooks::new();
    let outcome = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src,
        &dst_dir.join("report.pdf"),
        &src_id,
        &src_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg,
        &mut hooks,
    )
    .expect("concurrent collision retries should succeed at (3)");

    match outcome {
        MoveOutcome::Committed {
            final_dest_path,
            used_collision_suffix,
            ..
        } => {
            assert!(used_collision_suffix);
            assert_eq!(final_dest_path, dst_dir.join("report (3).pdf"));
        }
        other => panic!("expected Committed at (3), got {other:?}"),
    }

    // CRITICAL: EVERY bumped candidate dest_path MUST have been persisted write-ahead in exact order!
    assert_eq!(
        hooks.candidates,
        vec![
            dst_dir.join("report.pdf"),
            dst_dir.join("report (2).pdf"),
            dst_dir.join("report (3).pdf"),
        ]
    );
    assert_eq!(
        fs::read(dst_dir.join("report.pdf")).unwrap(),
        b"competitor-0"
    );
    assert_eq!(
        fs::read(dst_dir.join("report (2).pdf")).unwrap(),
        b"competitor-1"
    );
    assert_eq!(
        fs::read(dst_dir.join("report (3).pdf")).unwrap(),
        b"winner-payload"
    );
    assert!(!src.exists());
}

#[test]
fn move_exec_locks_extension_strictly_from_source_path() {
    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("ExtLock");
    fs::create_dir_all(&dst_dir).unwrap();

    let src = sb.workspace.join("invoice.pdf");
    write_bytes(&src, b"%PDF-1.7-original");

    let pin = PinnedDir::open_trusted_root(&sb.workspace, false).unwrap();
    let mut f = pin.open_file_read("invoice.pdf", false).unwrap();
    let src_id = f.live_identity().unwrap();
    let (src_hash, _) = f.compute_blake3().unwrap();
    drop(f);

    // Attempt to rename `.pdf` to `.exe` — B14 MUST lock `.pdf` strictly from source_path!
    let outcome = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src,
        &dst_dir.join("spoofed_payload.exe"),
        &src_id,
        &src_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &MoveExecConfig::default(),
        &mut NoopMoveHooks,
    )
    .expect("move should succeed with locked source extension");

    match outcome {
        MoveOutcome::Committed {
            final_dest_path, ..
        } => {
            assert_eq!(final_dest_path, dst_dir.join("spoofed_payload.exe.pdf"));
        }
        other => panic!("expected Committed, got {other:?}"),
    }
    assert!(!dst_dir.join("spoofed_payload.exe").exists());
    assert_eq!(
        fs::read(dst_dir.join("spoofed_payload.exe.pdf")).unwrap(),
        b"%PDF-1.7-original"
    );

    // B14: Extensionless source (`README`) MUST NEVER acquire a suggested `.exe` extension!
    let readme = sb.workspace.join("README");
    write_bytes(&readme, b"plain-readme");
    let mut rf = pin.open_file_read("README", false).unwrap();
    let rid = rf.live_identity().unwrap();
    let (rhash, _) = rf.compute_blake3().unwrap();
    drop(rf);

    let extless_out = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &readme,
        &dst_dir.join("payload.exe"),
        &rid,
        &rhash,
        CollisionStrategy::DeterministicNumericSuffix,
        &MoveExecConfig::default(),
        &mut NoopMoveHooks,
    )
    .expect("extensionless source move should succeed without acquiring .exe");
    match extless_out {
        MoveOutcome::Committed {
            final_dest_path, ..
        } => {
            assert_eq!(final_dest_path, dst_dir.join("payload_exe"));
        }
        other => panic!("expected Committed to payload_exe, got {other:?}"),
    }
    assert!(!dst_dir.join("payload.exe").exists());
    assert_eq!(
        fs::read(dst_dir.join("payload_exe")).unwrap(),
        b"plain-readme"
    );

    // B13: In-place content modification between preflight hash and locked handle acquisition
    // MUST be rejected BEFORE any rename executes!
    let edited = sb.workspace.join("edited_before_lock.txt");
    write_bytes(&edited, b"version-1");
    let mut ef = pin.open_file_read("edited_before_lock.txt", false).unwrap();
    let eid = ef.live_identity().unwrap();
    let (ehash, _) = ef.compute_blake3().unwrap();
    drop(ef);
    fs::write(&edited, b"version-2-in-place-edit").unwrap();

    let edit_err = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &edited,
        &dst_dir.join("should_not_move.txt"),
        &eid,
        &ehash,
        CollisionStrategy::DeterministicNumericSuffix,
        &MoveExecConfig::default(),
        &mut NoopMoveHooks,
    )
    .expect_err("in-place edit before locked mutation handle MUST fail closed");
    assert!(matches!(edit_err, AppError::FileLocked(_)));
    assert!(edited.exists());
    assert!(!dst_dir.join("should_not_move.txt").exists());
}

#[cfg(windows)]
#[test]
fn windows_nt_handle_relative_traversal_rename_share_lock_junction_rejection_and_origin() {
    use filesmate_core::safety::RenameOutcome;
    use std::fs::OpenOptions;

    let sb = TestSandbox::new();
    let src_sub = sb.workspace.join("SrcSub");
    let dst_sub = sb.workspace.join("DstSub");
    fs::create_dir_all(&src_sub).unwrap();
    fs::create_dir_all(&dst_sub).unwrap();

    // 1. Pinned directory handle omits FILE_SHARE_DELETE: cannot be renamed or deleted while pinned!
    let pinned_lock_dir = sb.workspace.join("PinnedImmutableDir");
    fs::create_dir_all(&pinned_lock_dir).unwrap();
    let lock_pin = PinnedDir::open_trusted_root(&pinned_lock_dir, false).unwrap();
    assert!(
        fs::rename(&pinned_lock_dir, sb.workspace.join("RenamedWhilePinned")).is_err(),
        "pinned directory handle MUST omit FILE_SHARE_DELETE and block concurrent rename"
    );
    assert!(
        fs::remove_dir(&pinned_lock_dir).is_err(),
        "pinned directory handle MUST omit FILE_SHARE_DELETE and block concurrent delete"
    );
    drop(lock_pin);

    // 2. Genuine handle-relative NtOpenFile + NtSetInformationFile(RootDirectory = dst_dir_handle)
    // across distinct directories (plus no-clobber collision check).
    let src_file_path = src_sub.join("nt_moved.txt");
    write_bytes(&src_file_path, b"nt-handle-relative-payload");
    let zone_stream = format!("{}:Zone.Identifier", src_file_path.display());
    fs::write(
        &zone_stream,
        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://user:pw@billing.stripe.com/inv/1?secret=99\r\nReferrerUrl=https://mail.example.com/msg?tok=abc\r\n",
    )
    .expect("write Zone.Identifier ADS");

    let root_pin = PinnedDir::open_trusted_root(&sb.workspace, false).unwrap();
    let src_pin = root_pin
        .open_descendant_dir(Path::new("SrcSub"), false)
        .unwrap();
    let dst_pin = root_pin
        .open_descendant_dir(Path::new("DstSub"), false)
        .unwrap();

    // Verify I2 handle-relative Zone.Identifier ADS capture & sanitization.
    let read_f = src_pin.open_file_read("nt_moved.txt", false).unwrap();
    let origin = read_f
        .read_download_origin()
        .expect("read_download_origin should succeed")
        .expect("Zone.Identifier metadata should be present");
    assert_eq!(origin.zone_id, Some(3));
    assert_eq!(
        origin.host_url.as_deref(),
        Some("https://billing.stripe.com/inv/1")
    );
    assert_eq!(
        origin.referrer_url.as_deref(),
        Some("https://mail.example.com/msg")
    );
    drop(read_f);

    // Occupy `occupied.txt` in dst_sub and verify NtSetInformationFile(RootDirectory = dst_pin)
    // refuses to clobber it atomically.
    write_bytes(&dst_sub.join("occupied.txt"), b"keep-me");
    let move_handle = src_pin.open_file_for_move("nt_moved.txt", false).unwrap();
    let orig_id = move_handle.live_identity().unwrap();
    assert_eq!(
        move_handle
            .rename_no_clobber_into(&src_pin, "nt_moved.txt", &dst_pin, "occupied.txt")
            .unwrap(),
        RenameOutcome::AlreadyExists
    );
    assert_eq!(
        move_handle
            .rename_no_clobber_into(&src_pin, "nt_moved.txt", &dst_pin, "renamed_child.txt")
            .unwrap(),
        RenameOutcome::Renamed
    );
    assert_eq!(move_handle.live_identity().unwrap(), orig_id);
    drop(move_handle);
    assert!(!src_file_path.exists());
    assert_eq!(
        fs::read(dst_sub.join("renamed_child.txt")).unwrap(),
        b"nt-handle-relative-payload"
    );
    assert_eq!(fs::read(dst_sub.join("occupied.txt")).unwrap(), b"keep-me");

    // 3. Intermediate NTFS junction rejection on BOTH `open_root` AND `open_descendant_dir`!
    let real_target = sb.root.join("real_mid_target");
    let deep_child = real_target.join("DeepChild");
    fs::create_dir_all(&deep_child).unwrap();
    let junction_mid = sb.workspace.join("JunctionMid");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction_mid.to_string_lossy(),
            &real_target.to_string_lossy(),
        ])
        .output()
        .expect("invoke mklink /J");
    assert!(status.status.success());

    let err_open_root = PinnedDir::open_root(&junction_mid.join("DeepChild"), false)
        .expect_err("open_root MUST reject intermediate NTFS junction");
    assert!(matches!(
        err_open_root,
        AppError::PathProtected {
            reason: SafetyBlockReason::SymlinkOrReparsePoint { .. },
            ..
        }
    ));

    let err_desc = root_pin
        .open_descendant_dir(Path::new(r"JunctionMid\DeepChild"), false)
        .expect_err("open_descendant_dir MUST reject intermediate NTFS junction");
    assert!(matches!(
        err_desc,
        AppError::PathProtected {
            reason: SafetyBlockReason::SymlinkOrReparsePoint { .. },
            ..
        }
    ));
    let _ = fs::remove_dir(&junction_mid);

    // 4. B8: Cross-volume move keeps published destination handle open with FILE_SHARE_READ ONLY
    // through source retirement so concurrent apps CANNOT overwrite or delete dest_path!
    let xvol_src = sb.workspace.join("b8_src.txt");
    let xvol_dst = dst_sub.join("b8_dst.txt");
    write_bytes(&xvol_src, b"b8-protected-destination");
    let mut b8_f = root_pin.open_file_read("b8_src.txt", false).unwrap();
    let b8_id = b8_f.live_identity().unwrap();
    let (b8_hash, _) = b8_f.compute_blake3().unwrap();
    drop(b8_f);

    let xvol_dst_for_hook = xvol_dst.clone();
    let write_blocked = Arc::new(Mutex::new(false));
    let write_blocked_hook = Arc::clone(&write_blocked);
    let cfg_b8 = MoveExecConfig {
        force_cross_device: true,
        on_before_source_retire: Some(Arc::new(move |_src: &Path| {
            // Attempting to open published destination for writing MUST fail while move_exec
            // holds dest_handle with FILE_SHARE_READ ONLY!
            let write_attempt = OpenOptions::new().write(true).open(&xvol_dst_for_hook);
            *write_blocked_hook.lock().unwrap() = write_attempt.is_err();
        })),
        ..MoveExecConfig::default()
    };

    let b8_out = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &xvol_src,
        &xvol_dst,
        &b8_id,
        &b8_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_b8,
        &mut NoopMoveHooks,
    )
    .expect("B8 forced cross-volume move should commit");
    assert!(matches!(b8_out, MoveOutcome::Committed { .. }));
    assert!(
        *write_blocked.lock().unwrap(),
        "published destination MUST be protected against concurrent writes during source retirement"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_intermediate_symlink_rejection_and_same_device_post_publish_verification() {
    let sb = TestSandbox::new();

    // 1. B2: Intermediate symlink in root path rejected fail-closed by `open_root` & `open_descendant_dir`.
    let real_target = sb.root.join("real_mid_target");
    fs::create_dir_all(real_target.join("DeepChild")).unwrap();
    let sym_mid = sb.workspace.join("SymMid");
    std::os::unix::fs::symlink(&real_target, &sym_mid).unwrap();

    let err_root = PinnedDir::open_root(&sym_mid.join("DeepChild"), false)
        .expect_err("Linux open_root MUST walk from / and reject intermediate symlinks");
    assert!(matches!(
        err_root,
        AppError::PathProtected {
            reason: SafetyBlockReason::SymlinkOrReparsePoint { .. },
            ..
        }
    ));

    let root_pin = PinnedDir::open_trusted_root(&sb.workspace, false).unwrap();
    let err_desc = root_pin
        .open_descendant_dir(Path::new("SymMid/DeepChild"), false)
        .expect_err("open_descendant_dir MUST reject intermediate symlink");
    assert!(matches!(
        err_desc,
        AppError::PathProtected {
            reason: SafetyBlockReason::SymlinkOrReparsePoint { .. },
            ..
        }
    ));

    // 2. B3: Same-device concurrent source replacement before renameat2 caught by post-publish
    // identity + BLAKE3 check and returns ManualReviewRequired without deleting any file!
    let src = sb.workspace.join("b3_src.txt");
    let dst = sb.workspace.join("b3_dst.txt");
    write_bytes(&src, b"original-b3-content");

    let mut f = root_pin.open_file_read("b3_src.txt", false).unwrap();
    let src_id = f.live_identity().unwrap();
    let (src_hash, _) = f.compute_blake3().unwrap();
    drop(f);

    let src_for_hook = src.clone();
    let cfg = MoveExecConfig {
        on_before_rename: Some(Arc::new(move |_dir: &Path, _name: &str| {
            let tmp = src_for_hook.with_extension("swap");
            fs::write(&tmp, b"UNRELATED-SWAPPED-CONTENT").unwrap();
            fs::rename(&tmp, &src_for_hook).unwrap();
        })),
        ..MoveExecConfig::default()
    };

    let err = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &src,
        &dst,
        &src_id,
        &src_hash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg,
        &mut NoopMoveHooks,
    )
    .expect_err("concurrent source replacement before renameat2 MUST fail closed");
    assert!(matches!(err, AppError::ManualReviewRequired(_)));
    assert_eq!(fs::read(&dst).unwrap(), b"UNRELATED-SWAPPED-CONTENT");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_xattr_guard_multiple_hardlinks_and_interrupted_retire_recovery() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let sb = TestSandbox::new();
    let dst_dir = sb.workspace.join("LinuxMatrixDest");
    fs::create_dir_all(&dst_dir).unwrap();
    let root_pin = PinnedDir::open_trusted_root(&sb.workspace, false).unwrap();

    // 1. B17: Multiple hard links (`st_nlink > 1`) MUST be refused during cross-volume retirement,
    // preserving BOTH links untouched!
    let hl_src = sb.workspace.join("hardlinked_orig.txt");
    let hl_alias = sb.workspace.join("hardlinked_alias.txt");
    write_bytes(&hl_src, b"hardlink-protected-data");
    fs::hard_link(&hl_src, &hl_alias).expect("create hard link");

    let mut hf = root_pin
        .open_file_read("hardlinked_orig.txt", false)
        .unwrap();
    let hid = hf.live_identity().unwrap();
    let (hhash, _) = hf.compute_blake3().unwrap();
    drop(hf);

    let cfg_hl = MoveExecConfig {
        force_cross_device: true,
        ..MoveExecConfig::default()
    };
    let out_hl = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &hl_src,
        &dst_dir.join("hardlinked_dest.txt"),
        &hid,
        &hhash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_hl,
        &mut NoopMoveHooks,
    )
    .expect("multiple hardlinks must fail closed without error");
    assert!(matches!(
        out_hl,
        MoveOutcome::NeedsManualReview { ref conflict_reason, .. }
            if conflict_reason == "retire_payload_multiple_hardlinks"
    ));
    assert_eq!(fs::read(&hl_src).unwrap(), b"hardlink-protected-data");
    assert_eq!(fs::read(&hl_alias).unwrap(), b"hardlink-protected-data");

    // 2. B17: Linux critical xattr (`user.custom_meta`) blocks cross-volume move with
    // MetadataLossRiskCrossVolume (best-effort skip only if underlying test FS lacks xattr support).
    let xattr_src = sb.workspace.join("with_xattr.txt");
    write_bytes(&xattr_src, b"xattr-payload");
    let c_path = CString::new(xattr_src.as_os_str().as_bytes()).unwrap();
    let c_key = CString::new("user.custom_meta").unwrap();
    let val = b"critical-value";
    let set_rc = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c_key.as_ptr(),
            val.as_ptr().cast(),
            val.len(),
            0,
        )
    };
    if set_rc == 0 {
        let mut xf = root_pin.open_file_read("with_xattr.txt", false).unwrap();
        let xid = xf.live_identity().unwrap();
        let (xhash, _) = xf.compute_blake3().unwrap();
        drop(xf);
        let out_x = execute_move_no_clobber(
            &OperationId::new().to_string(),
            &xattr_src,
            &dst_dir.join("with_xattr_dest.txt"),
            &xid,
            &xhash,
            CollisionStrategy::DeterministicNumericSuffix,
            &cfg_hl,
            &mut NoopMoveHooks,
        )
        .expect("critical xattr cross-volume check should return NeedsManualReview");
        assert!(matches!(
            out_x,
            MoveOutcome::NeedsManualReview {
                ref conflict_reason,
                ref warnings,
                ..
            } if conflict_reason == "cross_volume_metadata_loss_risk"
                && warnings.iter().any(|w| matches!(w, filesmate_core::domain::SafetyWarning::MetadataLossRiskCrossVolume { .. }))
        ));
        assert!(xattr_src.exists());
    }

    // 3. B17: Interrupted Linux private-retirement recovery:
    // (a) valid 0o700 `.filesmate-retire-<op_id>.d/payload` completes retirement cleanly;
    // (b) weakened 0o755 retire dir refuses unlink and preserves payload (`needs_manual_review`).
    let op_ok = OperationId::new();
    let retire_dir_ok = sb.workspace.join(format!(".filesmate-retire-{op_ok}.d"));
    fs::create_dir(&retire_dir_ok).unwrap();
    fs::set_permissions(&retire_dir_ok, fs::Permissions::from_mode(0o700)).unwrap();
    let payload_ok = retire_dir_ok.join("payload");
    write_bytes(&payload_ok, b"interrupted-retire-ok");
    let ret_pin_ok = PinnedDir::open_trusted_root(&retire_dir_ok, false).unwrap();
    let mut pf_ok = ret_pin_ok.open_file_read("payload", false).unwrap();
    let pid_ok = pf_ok.live_identity().unwrap();
    let (phash_ok, _) = pf_ok.compute_blake3().unwrap();
    drop(pf_ok);
    drop(ret_pin_ok);

    let mut noop_wal = |_: &Path| Ok(());
    let mut ok_full = || true;
    let mut ok_fast = || true;
    let mut surviving_ok =
        filesmate_core::safety::SurvivingCopyChecks::always_ok(&mut ok_full, &mut ok_fast);
    let rec_ok = filesmate_core::safety::reparse::complete_retire_in_recovery(
        &root_pin,
        "gone_orig.txt",
        &pid_ok,
        &phash_ok,
        &op_ok.to_string(),
        Some(&payload_ok),
        false,
        &mut noop_wal,
        &mut surviving_ok,
    )
    .expect("valid 0o700 interrupted retire must complete");
    assert_eq!(
        rec_ok,
        filesmate_core::safety::reparse::RetireOutcome::Retired
    );
    assert!(!retire_dir_ok.exists());

    let op_bad = OperationId::new();
    let retire_dir_bad = sb.workspace.join(format!(".filesmate-retire-{op_bad}.d"));
    fs::create_dir(&retire_dir_bad).unwrap();
    fs::set_permissions(&retire_dir_bad, fs::Permissions::from_mode(0o755)).unwrap();
    let payload_bad = retire_dir_bad.join("payload");
    write_bytes(&payload_bad, b"interrupted-retire-weak");
    let ret_pin_bad = PinnedDir::open_trusted_root(&retire_dir_bad, false).unwrap();
    let mut pf_bad = ret_pin_bad.open_file_read("payload", false).unwrap();
    let pid_bad = pf_bad.live_identity().unwrap();
    let (phash_bad, _) = pf_bad.compute_blake3().unwrap();
    drop(pf_bad);
    drop(ret_pin_bad);

    let mut ok_full_bad = || true;
    let mut ok_fast_bad = || true;
    let mut surviving_bad =
        filesmate_core::safety::SurvivingCopyChecks::always_ok(&mut ok_full_bad, &mut ok_fast_bad);
    let rec_bad = filesmate_core::safety::reparse::complete_retire_in_recovery(
        &root_pin,
        "restored_on_weak.txt",
        &pid_bad,
        &phash_bad,
        &op_bad.to_string(),
        Some(&payload_bad),
        false,
        &mut noop_wal,
        &mut surviving_bad,
    )
    .expect("weakened 0o755 retire dir must fail closed");
    assert!(matches!(
        rec_bad,
        filesmate_core::safety::reparse::RetireOutcome::PreservedNeedsReview { ref reason }
            if reason == "retire_namespace_unprotected"
    ));
    assert!(
        sb.workspace.join("restored_on_weak.txt").exists() || payload_bad.exists(),
        "weakened retire dir MUST preserve file with zero data loss"
    );

    // 4. B8 + B17: Concurrent edit through a held writable fd AFTER destination verification
    // (inside `on_after_linux_retire_verify`) MUST be caught by Step 6 final BLAKE3 recheck and
    // preserved/restored — NEVER unlinked!
    let mod_src = sb.workspace.join("held_writer_source.txt");
    write_bytes(&mod_src, b"initial-before-concurrent-edit");
    let writer_fd = std::fs::OpenOptions::new()
        .write(true)
        .open(&mod_src)
        .expect("open held writable fd");
    let writer_cell = Arc::new(std::sync::Mutex::new(writer_fd));

    let mut mf = root_pin
        .open_file_read("held_writer_source.txt", false)
        .unwrap();
    let mid = mf.live_identity().unwrap();
    let (mhash, _) = mf.compute_blake3().unwrap();
    drop(mf);

    let writer_for_hook = Arc::clone(&writer_cell);
    let cfg_concurrent_edit = MoveExecConfig {
        force_cross_device: true,
        on_after_linux_retire_verify: Some(Arc::new(move |_retire_dir: &Path| {
            use std::io::{Seek, SeekFrom, Write};
            let mut wf = writer_for_hook.lock().unwrap();
            wf.seek(SeekFrom::Start(0)).unwrap();
            wf.write_all(b"EDITED-VIA-HELD-FD-DURING-RETIRE").unwrap();
            wf.sync_all().unwrap();
        })),
        ..MoveExecConfig::default()
    };
    let out_edit = execute_move_no_clobber(
        &OperationId::new().to_string(),
        &mod_src,
        &dst_dir.join("held_writer_dest.txt"),
        &mid,
        &mhash,
        CollisionStrategy::DeterministicNumericSuffix,
        &cfg_concurrent_edit,
        &mut NoopMoveHooks,
    )
    .expect("concurrent edit via held writable fd MUST fail closed to NeedsManualReview");
    assert!(
        matches!(
            out_edit,
            MoveOutcome::NeedsManualReview { ref conflict_reason, .. }
                if conflict_reason == "retire_payload_modified_before_unlink"
                    || conflict_reason == "retire_payload_mutated_during_final_recheck"
        ),
        "expected final BLAKE3 drift detection, got {out_edit:?}"
    );
    assert_eq!(
        fs::read(&mod_src).unwrap(),
        b"EDITED-VIA-HELD-FD-DURING-RETIRE",
        "concurrently edited source MUST be restored/preserved with zero data loss"
    );

    // 5. B10 + B17: End-to-end interrupted staging quarantine recovery (`.filesmate-stage-retire-<op_id>.d`)
    // via `cleanup_interrupted_staging_retire_dir` cleans verified 0o700 staging quarantine!
    let stage_op = OperationId::new();
    let stage_retire_dir = sb
        .workspace
        .join(format!(".filesmate-stage-retire-{stage_op}.d"));
    fs::create_dir(&stage_retire_dir).unwrap();
    fs::set_permissions(&stage_retire_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let stage_payload = stage_retire_dir.join("payload");
    write_bytes(&stage_payload, b"interrupted-stage-payload");
    let sr_pin = PinnedDir::open_trusted_root(&stage_retire_dir, false).unwrap();
    let spf = sr_pin.open_file_read("payload", false).unwrap();
    let spid = spf.live_identity().unwrap();
    drop(spf);
    drop(sr_pin);

    let stage_rec = filesmate_core::safety::reparse::cleanup_interrupted_staging_retire_dir(
        &root_pin,
        &spid,
        &stage_op.to_string(),
        false,
    )
    .expect("interrupted 0o700 staging retire dir cleanup must succeed");
    assert_eq!(
        stage_rec,
        filesmate_core::safety::reparse::RetireOutcome::Retired
    );
    assert!(!stage_retire_dir.exists());
}
