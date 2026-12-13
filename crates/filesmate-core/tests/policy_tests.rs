mod common;

use std::fs;
use std::path::Path;

use filesmate_core::domain::{RoutingDecision, SafetyBlockReason, SafetyWarning, WatchMode};
use filesmate_core::safety::FileSafety;

use common::{TestSandbox, write_bytes};

#[test]
fn root_only_denylist_blocks_roots_without_blocking_descendants() {
    let sb = TestSandbox::new();

    // Roots themselves MUST be blocked with RootDirectoryNotWatchable.
    for root in ["/", r"C:\", r"D:\", r"\\server\share\", r"\\server\share"] {
        let res = sb.safety.check_watch_root(Path::new(root));
        assert!(
            !res.allowed,
            "expected root '{root}' to be blocked, got {res:?}"
        );
        assert!(
            matches!(
                res.reason,
                Some(SafetyBlockReason::RootDirectoryNotWatchable { .. })
            ),
            "expected RootDirectoryNotWatchable for '{root}', got {:?}",
            res.reason
        );
    }

    // Normal descendants of `/` and `C:\` MUST NOT be blocked by the root-only rule.
    assert!(
        sb.safety
            .check_watch_root(Path::new("/home/alice/Downloads"))
            .allowed
    );
    assert!(
        sb.safety
            .check_watch_root(Path::new(r"C:\Users\alice\Downloads"))
            .allowed
    );
    assert!(sb.safety.check_watch_root(&sb.downloads).allowed);
}

#[test]
fn protected_os_and_app_data_subtrees_prefix_blocked_component_wise() {
    let sb = TestSandbox::new();

    let os_blocked = [
        r"C:\Windows",
        r"C:\Windows\System32\drivers",
        r"C:\Program Files",
        r"C:\Program Files\MyApp\bin",
        r"C:\Program Files (x86)\Legacy",
        r"C:\ProgramData\Microsoft",
        r"C:\$Recycle.Bin\S-1-5-21",
        r"D:\System Volume Information\data",
        "/bin",
        "/sbin",
        "/usr/local/bin",
        "/etc/ssh",
        "/lib/systemd",
        "/lib64",
        "/boot/grub",
        "/proc/1/status",
        "/sys/class",
        "/dev/null",
        "/run/user/1000",
    ];
    for p in os_blocked {
        let res = sb.safety.check_watch_root(Path::new(p));
        assert!(
            matches!(
                res.reason,
                Some(SafetyBlockReason::ProtectedOsSubtree { .. })
            ),
            "expected ProtectedOsSubtree for '{p}', got {res:?}"
        );
    }

    // Sibling prefix-lookalike names MUST NOT false-positive!
    assert!(
        sb.safety
            .check_watch_root(Path::new(r"C:\WindowsBackup\Archives"))
            .allowed
    );
    assert!(
        sb.safety
            .check_watch_root(Path::new("/usr2/documents"))
            .allowed
    );

    // Sensitive user dirs (~/.ssh, ~/.gnupg).
    for sensitive in [sb.fake_home.join(".ssh"), sb.fake_home.join(".gnupg")] {
        let res = sb.safety.check_watch_root(&sensitive);
        assert!(
            !res.allowed,
            "expected sensitive dir {} to be blocked",
            sensitive.display()
        );
    }

    // All resolved AppPaths MUST be blocked as AppDataSubtree.
    for app_dir in sb.app_paths.protected_subtrees() {
        let nested = app_dir.join("nested").join("journal.db");
        let res = sb.safety.check_standalone_path(&nested);
        assert!(
            matches!(res.reason, Some(SafetyBlockReason::AppDataSubtree { .. })),
            "expected AppDataSubtree for {}, got {res:?}",
            nested.display()
        );
    }

    // Practice Folder must live outside AppPaths.
    let practice = sb
        .app_paths
        .default_practice_dir()
        .expect("default practice dir");
    assert!(sb.app_paths.validate_practice_dir(&practice).is_ok());
    assert!(
        sb.app_paths
            .validate_practice_dir(&sb.app_paths.data_dir.join("FilesMate Practice"))
            .is_err()
    );
}

#[test]
fn strong_and_weak_code_project_markers_and_downloads_nuance() {
    let sb = TestSandbox::new();

    // 1. Strong markers ALWAYS block: .git dir, .git worktree file, .hg, .svn, Cargo.toml+src/, .sln.
    let git_dir_proj = sb.workspace.join("git_dir_proj");
    fs::create_dir_all(git_dir_proj.join(".git")).unwrap();
    assert!(matches!(
        sb.safety.check_watch_root(&git_dir_proj).reason,
        Some(SafetyBlockReason::InsideCodeProject { ref marker, .. }) if marker == ".git"
    ));

    let git_file_proj = sb.workspace.join("git_worktree");
    write_bytes(
        &git_file_proj.join(".git"),
        b"gitdir: ../main/.git/worktrees/wt",
    );
    assert!(matches!(
        sb.safety.check_watch_root(&git_file_proj).reason,
        Some(SafetyBlockReason::InsideCodeProject { ref marker, .. }) if marker == ".git"
    ));

    let cargo_proj = sb.workspace.join("cargo_proj");
    write_bytes(&cargo_proj.join("Cargo.toml"), b"[package]\nname='x'\n");
    fs::create_dir_all(cargo_proj.join("src")).unwrap();
    assert!(matches!(
        sb.safety.check_watch_root(&cargo_proj).reason,
        Some(SafetyBlockReason::InsideCodeProject { ref marker, .. }) if marker == "Cargo.toml"
    ));

    let sln_proj = sb.workspace.join("dotnet_proj");
    write_bytes(
        &sln_proj.join("FilesMate.sln"),
        b"Microsoft Visual Studio Solution",
    );
    assert!(matches!(
        sb.safety.check_watch_root(&sln_proj).reason,
        Some(SafetyBlockReason::InsideCodeProject { .. })
    ));

    // 2. Expanded weak markers outside Downloads/Desktop MUST block.
    for weak in [
        "package.json",
        "Makefile",
        "pyproject.toml",
        "composer.json",
        "Gemfile",
        "mix.exs",
        "deno.json",
        "bun.lock",
        "pubspec.yaml",
        "stack.yaml",
        "Package.swift",
    ] {
        let dir = sb
            .workspace
            .join(format!("weak_{}", weak.replace('.', "_")));
        write_bytes(&dir.join(weak), b"manifest");
        let res = sb.safety.check_watch_root(&dir);
        assert!(
            matches!(
                res.reason,
                Some(SafetyBlockReason::InsideCodeProject { .. })
            ),
            "weak marker '{weak}' outside Downloads must block, got {res:?}"
        );
    }

    // 3. Standalone weak marker directly in Downloads emits UncertainProjectMarker warning
    // WITHOUT disabling organizing other loose files in Downloads!
    write_bytes(&sb.downloads.join("package.json"), b"{}");
    let invoice = sb.downloads.join("invoice.pdf");
    write_bytes(&invoice, b"%PDF-1.7");

    let dl_res = sb.safety.check_path(&invoice, &sb.downloads);
    assert!(
        dl_res.allowed,
        "lone package.json in Downloads must NOT disable organizing invoice.pdf: {dl_res:?}"
    );
    assert!(
        dl_res.warnings.iter().any(|w| matches!(
            w,
            SafetyWarning::UncertainProjectMarker { marker, .. } if marker == "package.json"
        )),
        "expected UncertainProjectMarker warning, got {:?}",
        dl_res.warnings
    );

    // 4. Pairing package.json with a companion lockfile or src/ directly in Downloads MUST block!
    write_bytes(&sb.downloads.join("pnpm-lock.yaml"), b"lockfileVersion: 9");
    let dl_paired = sb.safety.check_path(&invoice, &sb.downloads);
    assert!(
        matches!(
            dl_paired.reason,
            Some(SafetyBlockReason::InsideCodeProject { .. })
        ),
        "package.json + pnpm-lock.yaml in Downloads must block as code project: {dl_paired:?}"
    );
}

#[test]
fn home_dotfile_git_repo_does_not_block_downloads_but_blocks_watching_home() {
    let sb = TestSandbox::new();
    // Common dotfile-manager setup: ~/.git exists directly inside $HOME.
    fs::create_dir_all(sb.fake_home.join(".git")).unwrap();

    // $HOME itself CANNOT be watched because it contains .git.
    let home_res = sb.safety.check_watch_root(&sb.fake_home);
    assert!(matches!(
        home_res.reason,
        Some(SafetyBlockReason::InsideCodeProject { ref marker, .. }) if marker == ".git"
    ));

    // ~/Downloads and files inside it MUST remain allowed!
    let dl_file = sb.downloads.join("receipt.pdf");
    write_bytes(&dl_file, b"receipt");
    let dl_res = sb.safety.check_path(&dl_file, &sb.downloads);
    assert!(
        dl_res.allowed,
        "$HOME/.git must not falsely block ~/Downloads: {dl_res:?}"
    );
}

#[test]
fn dotfiles_hidden_system_depth_escape_and_queue_only_precedence() {
    let sb = TestSandbox::new();

    // Dotfiles blocked.
    let dotfile = sb.workspace.join(".env");
    write_bytes(&dotfile, b"SECRET=1");
    assert_eq!(
        sb.safety.check_path(&dotfile, &sb.workspace).reason,
        Some(SafetyBlockReason::HiddenOrSystemFile)
    );

    // Depth > 1 blocked (max_depth = 1 default).
    let nested = sb.workspace.join("Subfolder").join("nested.pdf");
    write_bytes(&nested, b"nested");
    assert_eq!(
        sb.safety.check_path(&nested, &sb.workspace).reason,
        Some(SafetyBlockReason::NotTopLevelLooseFile)
    );

    // Parent traversal escape blocked.
    let escape = sb.workspace.join("..").join("escape.txt");
    assert_eq!(
        sb.safety.check_path(&escape, &sb.workspace).reason,
        Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
    );

    // Directory at leaf blocked as NotRegularFile.
    let sub_dir = sb.workspace.join("AlbumDir");
    fs::create_dir_all(&sub_dir).unwrap();
    assert_eq!(
        sb.safety.check_path(&sub_dir, &sb.workspace).reason,
        Some(SafetyBlockReason::NotRegularFile)
    );

    // Windows HIDDEN / SYSTEM file attribute check.
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
        };

        let hidden_file = sb.workspace.join("desktop.ini");
        write_bytes(&hidden_file, b"[.ShellClassInfo]");
        let wide: Vec<u16> = hidden_file
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let ok = unsafe {
            SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)
        };
        assert_ne!(ok, 0, "SetFileAttributesW should succeed");

        let res = sb.safety.check_path(&hidden_file, &sb.workspace);
        assert_eq!(res.reason, Some(SafetyBlockReason::HiddenOrSystemFile));
    }

    // QueueOnly ALWAYS overrides AutoApply.
    assert_eq!(
        FileSafety::enforce_watch_mode(WatchMode::QueueOnly, RoutingDecision::AutoApply),
        RoutingDecision::HoldForReview
    );
    assert_eq!(
        FileSafety::enforce_watch_mode(
            WatchMode::AutoApplyHighConfidence,
            RoutingDecision::AutoApply
        ),
        RoutingDecision::AutoApply
    );
}

#[test]
fn check_destination_enforces_subtrees_code_projects_hidden_dirs_external_roots_and_reparse() {
    let sb = TestSandbox::new();

    // 1. Valid destination inside watched_root (both existing and non-existing nested subdirs).
    let valid_dest = sb
        .workspace
        .join("Finance")
        .join("2026")
        .join("invoice.pdf");
    assert!(
        sb.safety
            .check_destination(&valid_dest, &sb.workspace, None)
            .allowed
    );

    // 2. Protected OS & AppData subtrees blocked.
    for (p, expect_app_data) in [
        (Path::new(r"C:\Windows\System32\evil.pdf"), false),
        (Path::new("/etc/evil.pdf"), false),
        (&sb.app_paths.data_dir.join("evil.pdf"), true),
    ] {
        let res = sb.safety.check_destination(p, &sb.workspace, None);
        assert!(!res.allowed, "expected {} to be blocked", p.display());
        if expect_app_data {
            assert!(matches!(
                res.reason,
                Some(SafetyBlockReason::AppDataSubtree { .. })
            ));
        } else {
            assert!(matches!(
                res.reason,
                Some(SafetyBlockReason::ProtectedOsSubtree { .. })
            ));
        }
    }

    // 3. Code-project subdirectory inside watched_root blocked even when targeting a new child dir.
    let repo_dir = sb.workspace.join("MyRepo");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    let dest_in_repo = repo_dir.join("NewSubdir").join("doc.pdf");
    let repo_res = sb
        .safety
        .check_destination(&dest_in_repo, &sb.workspace, None);
    assert!(matches!(
        repo_res.reason,
        Some(SafetyBlockReason::InsideCodeProject { .. })
    ));

    // 4. Hidden dot-directory and Windows HIDDEN directory blocked.
    let hidden_dot_dest = sb.workspace.join(".secret").join("doc.pdf");
    assert_eq!(
        sb.safety
            .check_destination(&hidden_dot_dest, &sb.workspace, None)
            .reason,
        Some(SafetyBlockReason::HiddenOrSystemFile)
    );

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

        let hidden_dir = sb.workspace.join("HiddenDestDir");
        fs::create_dir_all(&hidden_dir).unwrap();
        let wide: Vec<u16> = hidden_dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        assert_ne!(
            unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) },
            0
        );
        let res = sb
            .safety
            .check_destination(&hidden_dir.join("file.pdf"), &sb.workspace, None);
        assert_eq!(res.reason, Some(SafetyBlockReason::HiddenOrSystemFile));
    }

    // 5. External destination outside watched_root blocked unless authorized_target_root allows it.
    let external_dest = sb.desktop.join("Sorted").join("invoice.pdf");
    assert_eq!(
        sb.safety
            .check_destination(&external_dest, &sb.workspace, None)
            .reason,
        Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
    );
    assert!(
        sb.safety
            .check_destination(&external_dest, &sb.workspace, Some(&sb.desktop))
            .allowed
    );

    // Authorized target root that is itself a code project MUST still be blocked!
    let bad_target_root = sb.fake_home.join("ExternalCodeProj");
    fs::create_dir_all(bad_target_root.join(".git")).unwrap();
    let bad_target_res = sb.safety.check_destination(
        &bad_target_root.join("doc.pdf"),
        &sb.workspace,
        Some(&bad_target_root),
    );
    assert!(matches!(
        bad_target_res.reason,
        Some(SafetyBlockReason::InsideCodeProject { .. })
    ));

    // 6. Unresolved `..` traversal blocked even when lexically staying under watched_root.
    let traversal = sb.workspace.join("Sub").join("..").join("invoice.pdf");
    assert_eq!(
        sb.safety
            .check_destination(&traversal, &sb.workspace, None)
            .reason,
        Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
    );

    // 7. Reparse-point / symlink ancestor inside watched_root blocked fail-closed.
    #[cfg(windows)]
    {
        let outside_dir = sb.root.join("outside_dest_target");
        fs::create_dir_all(&outside_dir).unwrap();
        let junction_anc = sb.workspace.join("DestJunction");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_anc.to_string_lossy(),
                &outside_dir.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink /J");
        assert!(status.status.success());

        let through_junc = junction_anc.join("Sub").join("doc.pdf");
        let res = sb
            .safety
            .check_destination(&through_junc, &sb.workspace, None);
        assert!(matches!(
            res.reason,
            Some(SafetyBlockReason::SymlinkOrReparsePoint { .. })
        ));
        let _ = fs::remove_dir(&junction_anc);
    }

    #[cfg(target_os = "linux")]
    {
        let outside_dir = sb.root.join("outside_dest_target");
        fs::create_dir_all(&outside_dir).unwrap();
        let link_anc = sb.workspace.join("DestSymlink");
        std::os::unix::fs::symlink(&outside_dir, &link_anc).unwrap();

        let through_link = link_anc.join("Sub").join("doc.pdf");
        let res = sb
            .safety
            .check_destination(&through_link, &sb.workspace, None);
        assert!(matches!(
            res.reason,
            Some(SafetyBlockReason::SymlinkOrReparsePoint { .. })
        ));
    }
}

#[test]
fn fail_closed_standalone_policy_practice_dir_and_uncertain_marker_helper() {
    let sb = TestSandbox::new();

    // 1. Standalone path & watch root reject relative paths and unresolved `..` fail-closed.
    for bad in [
        "relative/file.pdf",
        "./local.pdf",
        "../escape.pdf",
        "/home/alice/../etc/passwd",
        r"C:\Users\alice\..\Windows\win.ini",
        r"C:drive_relative.txt",
    ] {
        let res = sb.safety.check_standalone_path(Path::new(bad));
        assert!(
            !res.allowed,
            "check_standalone_path MUST reject '{bad}', got {res:?}"
        );
        assert_eq!(
            res.reason,
            Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
        );
    }
    assert_eq!(
        sb.safety
            .check_watch_root(Path::new("relative/watch_root"))
            .reason,
        Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
    );
    assert_eq!(
        sb.safety
            .check_watch_root(Path::new("/home/alice/../bob/Downloads"))
            .reason,
        Some(SafetyBlockReason::PathEscapesAuthorizedRoot)
    );

    // 2. Hardened `validate_practice_dir` rejects relative, `..`, roots, OS subtrees, dotfiles,
    // and existing symlink/junction ancestors!
    for bad_practice in [
        "FilesMate Practice",
        "./FilesMate Practice",
        "/home/alice/Documents/../.config/Practice",
        r"C:\Users\alice\Documents\..\AppData\Practice",
        "/",
        r"C:\",
        r"C:\Windows\FilesMate Practice",
        "/etc/FilesMate Practice",
        "/home/alice/.hidden/FilesMate Practice",
    ] {
        assert!(
            sb.app_paths
                .validate_practice_dir(Path::new(bad_practice))
                .is_err(),
            "validate_practice_dir MUST reject '{bad_practice}'"
        );
    }

    #[cfg(windows)]
    {
        let target = sb.root.join("practice_real_target");
        fs::create_dir_all(&target).unwrap();
        let junction = sb.workspace.join("PracticeJunction");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink /J");
        assert!(status.status.success());

        let err = sb
            .app_paths
            .validate_practice_dir(&junction.join("FilesMate Practice"))
            .expect_err("junction ancestor in practice dir MUST fail closed");
        assert!(matches!(
            err,
            filesmate_core::domain::AppError::PathProtected {
                reason: SafetyBlockReason::SymlinkOrReparsePoint { .. },
                ..
            }
        ));
        let _ = fs::remove_dir(&junction);
    }

    // 3. I6: `has_uncertain_project_marker()` & `enforce_routing()` hold standalone weak
    // markers (Downloads/package.json) while allowing unrelated Downloads/invoice.pdf to auto-apply.
    let pkg = sb.downloads.join("package.json");
    let inv = sb.downloads.join("invoice.pdf");
    write_bytes(&pkg, b"{}");
    write_bytes(&inv, b"%PDF-1.7");

    let pkg_check = sb.safety.check_path(&pkg, &sb.downloads);
    assert!(pkg_check.allowed);
    assert!(pkg_check.has_uncertain_project_marker());
    assert!(FileSafety::is_uncertain_project_marker_path(
        &pkg, &pkg_check
    ));
    assert_eq!(
        FileSafety::enforce_routing(
            WatchMode::AutoApplyHighConfidence,
            RoutingDecision::AutoApply,
            &pkg,
            &pkg_check,
        ),
        RoutingDecision::HoldForReview
    );

    let inv_check = sb.safety.check_path(&inv, &sb.downloads);
    assert!(inv_check.allowed);
    assert!(inv_check.has_uncertain_project_marker());
    assert!(!FileSafety::is_uncertain_project_marker_path(
        &inv, &inv_check
    ));
    assert_eq!(
        FileSafety::enforce_routing(
            WatchMode::AutoApplyHighConfidence,
            RoutingDecision::AutoApply,
            &inv,
            &inv_check,
        ),
        RoutingDecision::AutoApply
    );
}

#[test]
fn normalized_root_spellings_windows_8_3_aliases_and_non_utf8_names_fail_closed() {
    let sb = TestSandbox::new();

    // 1. B6: Normalized root spellings (`/.`, `/./.`, `C:\.`, `C:\.\`, `\\server\share\.`)
    // MUST match RootDirectoryNotWatchable!
    for root_alias in [
        "/.",
        "/./.",
        "//.",
        r"C:\.",
        r"C:\.\.",
        r"C:/.",
        r"\\server\share\.",
    ] {
        let res = sb.safety.check_watch_root(Path::new(root_alias));
        assert!(
            !res.allowed
                && matches!(
                    res.reason,
                    Some(SafetyBlockReason::RootDirectoryNotWatchable { .. })
                ),
            "normalized root alias '{root_alias}' MUST fail closed as RootDirectoryNotWatchable, got {res:?}"
        );
    }

    // 2. B6 (Windows): Windows 8.3 short-name alias `C:\PROGRA~1` resolves via
    // `GetFinalPathNameByHandleW` to `C:\Program Files` and MUST be blocked as ProtectedOsSubtree!
    #[cfg(windows)]
    {
        let short_prog = Path::new(r"C:\PROGRA~1");
        if short_prog.exists() {
            let res = sb.safety.check_standalone_path(short_prog);
            assert!(
                !res.allowed
                    && matches!(
                        res.reason,
                        Some(SafetyBlockReason::ProtectedOsSubtree { .. })
                    ),
                "Windows 8.3 alias C:\\PROGRA~1 MUST resolve canonically and block as ProtectedOsSubtree, got {res:?}"
            );
            let nested = Path::new(r"C:\PROGRA~1\NonExistentSubdir\evil.pdf");
            let res_nested = sb.safety.check_standalone_path(nested);
            assert!(
                !res_nested.allowed
                    && matches!(
                        res_nested.reason,
                        Some(SafetyBlockReason::ProtectedOsSubtree { .. })
                    ),
                "descendant under Windows 8.3 alias C:\\PROGRA~1 MUST block as ProtectedOsSubtree, got {res_nested:?}"
            );
        }
    }

    // 3. B17: Non-UTF-8 OS filenames MUST fail closed with InvalidUtf8Filename!
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let bad_os =
            OsString::from_wide(&[b'b' as u16, b'a' as u16, 0xD800, b'.' as u16, b'p' as u16]);
        let bad_path = sb.workspace.join(&bad_os);
        assert_eq!(
            filesmate_core::safety::sanitize_os_filename(&bad_os, None),
            Err(SafetyBlockReason::InvalidUtf8Filename)
        );
        assert_eq!(
            sb.safety.check_path(&bad_path, &sb.workspace).reason,
            Some(SafetyBlockReason::InvalidUtf8Filename)
        );
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let bad_os = OsStr::from_bytes(b"bad\xffname.pdf");
        let bad_path = sb.workspace.join(bad_os);
        assert_eq!(
            filesmate_core::safety::sanitize_os_filename(bad_os, None),
            Err(SafetyBlockReason::InvalidUtf8Filename)
        );
        assert_eq!(
            sb.safety.check_path(&bad_path, &sb.workspace).reason,
            Some(SafetyBlockReason::InvalidUtf8Filename)
        );
    }
}
