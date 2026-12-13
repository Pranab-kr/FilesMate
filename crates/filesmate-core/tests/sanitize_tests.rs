use std::path::Path;

use filesmate_core::domain::SafetyBlockReason;
use filesmate_core::safety::{
    MAX_EXTENSION_BYTES, MAX_FILENAME_BYTES, MAX_LINUX_PATH_BYTES, MAX_WINDOWS_PATH_UTF16,
    PathCapMode, apply_collision_suffix, extract_locked_extension, is_windows_reserved_stem,
    revalidate_after_truncation, sanitize_filename, sanitize_filename_with_budget,
    validate_dest_path, validate_dest_path_with_suffix,
};
use proptest::prelude::*;

#[test]
fn nfc_bidi_rlo_control_and_forbidden_chars_sanitized() {
    // NFD 'e' + combining acute accent -> NFC 'é'
    let nfd = "Cafe\u{0301} Receipt.pdf";
    let res = sanitize_filename(nfd, None);
    assert_eq!(res.filename, "Café Receipt.pdf");

    // BiDi RLO extension spoofing attempt: "invoice\u{202E}fdp.exe"
    let bidi = "invoice\u{202E}fdp.exe";
    let res_bidi = sanitize_filename(bidi, Some(".pdf"));
    assert!(!res_bidi.filename.contains('\u{202E}'));
    assert!(res_bidi.filename.ends_with(".pdf"));

    // Control characters + forbidden characters (`:` -> `-`, others -> `_`, collapsed).
    let dirty = "2026:03:15\u{0000}\u{001F} <Acme/Corp> | *Invoice*?.pdf";
    let res_dirty = sanitize_filename(dirty, None);
    assert_eq!(res_dirty.filename, "2026-03-15 _Acme_Corp_ _ _Invoice_.pdf");
}

#[test]
fn windows_reserved_stems_and_unicode_superscripts_neutralized() {
    let cases = [
        "CON",
        "con.pdf",
        "PRN.txt",
        "AUX.log",
        "NUL.pdf",
        "com1.txt",
        "COM9.bin",
        "LPT1.pdf",
        "lpt9.doc",
        "CON.backup.pdf",
        "COM¹.txt",
        "COM².pdf",
        "com³.log",
        "LPT¹.txt",
        "lpt².pdf",
        "LPT³",
    ];

    for raw in cases {
        let res = sanitize_filename(raw, None);
        assert!(
            res.stem.starts_with('_'),
            "expected reserved stem '{raw}' to be escaped with '_', got '{}'",
            res.filename
        );
        assert!(
            !is_windows_reserved_stem(&res.stem),
            "escaped stem '{}' still detected as reserved",
            res.stem
        );
    }
}

#[test]
fn post_truncation_and_post_suffix_revalidation() {
    // Direct Step 8 re-validation: "CONSOLIDATION" truncated to 3 chars -> "CON" -> "_CON"
    assert_eq!(revalidate_after_truncation(&"CONSOLIDATION"[..3]), "_CON");

    // Multibyte boundary truncation lands on "CON", re-validated to "_CON" within 8 bytes ("_CON.pdf")
    let res = sanitize_filename_with_budget("CONé.pdf", None, 8);
    assert_eq!(res.filename, "_CON.pdf");
    assert!(res.filename.len() <= 8);

    // Trailing space stripped after truncation exposes "CON", re-validated to "_CON.pdf"
    let res2 = sanitize_filename_with_budget("CON   SOLIDATION.pdf", None, 8);
    assert_eq!(res2.filename, "_CON.pdf");

    // Collision suffix on a stem at the 180-byte cap stays <= 180 bytes and re-validates cleanly.
    let long_name = format!("{}.pdf", "A".repeat(220));
    let base = sanitize_filename(&long_name, None);
    assert!(base.filename.len() <= MAX_FILENAME_BYTES);
    let suffixed = apply_collision_suffix(&base, " (2)", MAX_FILENAME_BYTES);
    assert!(suffixed.filename.len() <= MAX_FILENAME_BYTES);
    assert!(suffixed.filename.ends_with(" (2).pdf"));
    assert!(!suffixed.stem.ends_with('.'));
    assert!(!suffixed.stem.starts_with('.'));
}

#[test]
fn compound_extensions_preserved_and_oversized_extensions_clamped() {
    assert_eq!(
        extract_locked_extension("archive.tar.gz"),
        Some(".tar.gz".to_string())
    );
    assert_eq!(
        extract_locked_extension("backup.tar.zst"),
        Some(".tar.zst".to_string())
    );
    assert_eq!(extract_locked_extension("README"), None);
    assert_eq!(extract_locked_extension("bad.p df"), None);
    assert_eq!(extract_locked_extension("bad.pd\u{0000}f"), None);
    assert_eq!(extract_locked_extension("bad.\u{202E}pdf"), None);

    let comp = sanitize_filename("2026_backup.tar.gz", None);
    assert_eq!(comp.ext_with_dot, ".tar.gz");
    assert_eq!(comp.filename, "2026_backup.tar.gz");

    // Oversized pseudo-extension (> 32 bytes) must return None from extract_locked_extension
    // and be folded into stem, never starving stem budget.
    let fake_ext = format!(".{}", "x".repeat(MAX_EXTENSION_BYTES + 10));
    let raw = format!("real_document{fake_ext}");
    assert_eq!(extract_locked_extension(&raw), None);
    let clamped = sanitize_filename(&raw, None);
    assert!(clamped.ext_with_dot.is_empty());
    assert!(clamped.filename.len() <= MAX_FILENAME_BYTES);
    assert!(clamped.stem.starts_with("real_document"));
}

#[test]
fn unicode_casefold_byte_length_change_never_panics_and_preserves_extension() {
    // Regression test for B14: 'İ' (U+0130, 2 UTF-8 bytes) lowercases to "i\u{0307}" (3 bytes),
    // which previously panicked when slicing "é.İ" by `.to_lowercase()` byte length!
    let res = sanitize_filename("é.İ", Some(".i\u{0307}"));
    assert_eq!(res.stem, "é");
    assert_eq!(res.ext_with_dot, ".i\u{0307}");
    assert_eq!(res.filename, "é.i\u{0307}");

    // Compound extension check with non-ASCII long-s / Kelvin sign must also never panic.
    let res2 = sanitize_filename("é.tar.zſt", None);
    assert!(!res2.filename.is_empty());
    assert!(res2.filename.len() <= MAX_FILENAME_BYTES);

    // Locked extension from NFD input extracted before NFC normalization.
    let nfd_ext = extract_locked_extension("Cafe\u{0301}.pdf");
    assert_eq!(nfd_ext, Some(".pdf".to_string()));
    let nfd_sanitized = sanitize_filename("Cafe\u{0301}.exe", nfd_ext.as_deref());
    assert_eq!(nfd_sanitized.filename, "Café.exe.pdf");
}

#[test]
fn windows_240_utf16_path_cap_budgets_stem_suffix_and_ext_without_collapsing_suffix() {
    // Construct a parent directory leaving ~38 UTF-16 code units under MAX_WINDOWS_PATH_UTF16 (240).
    let win_parent = format!(r"C:\{}", "VeryLongDirectorySegment\\".repeat(8));
    let parent_utf16 = win_parent.encode_utf16().count();
    assert!(
        (195..=205).contains(&parent_utf16),
        "unexpected parent UTF-16 length: {parent_utf16}"
    );

    let base = sanitize_filename(
        &format!("{}.pdf", "QuarterlyInvoice".repeat(10)),
        Some(".pdf"),
    );
    let mut seen = std::collections::HashSet::new();

    for suffix in ["", " (2)", " (3)", " (999)", " (restored)", " (restored 2)"] {
        let validated = validate_dest_path_with_suffix(
            Path::new(&win_parent),
            &base,
            suffix,
            PathCapMode::Windows,
        )
        .unwrap_or_else(|e| panic!("suffix '{suffix}' should fit by trimming stem, got {e:?}"));

        let full_str = validated.to_string_lossy();
        let utf16_len = full_str.encode_utf16().count();
        assert!(
            utf16_len <= MAX_WINDOWS_PATH_UTF16,
            "path '{full_str}' UTF-16 len {utf16_len} > {MAX_WINDOWS_PATH_UTF16}"
        );
        let expected_tail = format!("{suffix}.pdf");
        assert!(
            full_str.ends_with(&expected_tail),
            "collision suffix '{suffix}' was truncated away in '{full_str}'"
        );
        assert!(
            seen.insert(full_str.into_owned()),
            "collision suffix '{suffix}' collapsed onto a previously produced path!"
        );
    }

    // Linux 4000-byte path cap also trims ONLY stem and preserves collision suffix.
    let linux_parent = format!("/{}", "segment_dir/".repeat(328));
    let l_base = sanitize_filename(&format!("{}.pdf", "LongReport".repeat(15)), Some(".pdf"));
    let l_p2 = validate_dest_path_with_suffix(
        Path::new(&linux_parent),
        &l_base,
        " (2)",
        PathCapMode::Linux,
    )
    .expect("linux suffix (2) should fit");
    let l_p3 = validate_dest_path_with_suffix(
        Path::new(&linux_parent),
        &l_base,
        " (3)",
        PathCapMode::Linux,
    )
    .expect("linux suffix (3) should fit");
    assert!(l_p2.to_string_lossy().len() <= MAX_LINUX_PATH_BYTES);
    assert!(l_p3.to_string_lossy().len() <= MAX_LINUX_PATH_BYTES);
    assert!(l_p2.to_string_lossy().ends_with(" (2).pdf"));
    assert!(l_p3.to_string_lossy().ends_with(" (3).pdf"));
    assert_ne!(l_p2, l_p3);
}

#[test]
fn destination_path_caps_enforced_for_windows_utf16_and_linux_bytes() {
    // Windows 240 UTF-16 code-unit cap: trims long stem cleanly.
    let win_parent = Path::new(
        r"C:\Users\alice\Documents\Finance\Invoices\2026\Quarterly\Reports\Archive\LongFolderName1234567890",
    );
    let long_file = format!("{}.pdf", "InvoiceReport".repeat(15));
    let validated = validate_dest_path(win_parent, &long_file, PathCapMode::Windows)
        .expect("should trim to fit");
    let utf16_len = validated.to_string_lossy().encode_utf16().count();
    assert!(
        utf16_len <= MAX_WINDOWS_PATH_UTF16,
        "Windows path UTF-16 len {utf16_len} exceeded {MAX_WINDOWS_PATH_UTF16}"
    );
    assert!(validated.to_string_lossy().ends_with(".pdf"));

    // Impossible Windows parent path fails closed with PathTooLong.
    let impossible_parent = format!(r"C:\{}", "deepfolder\\".repeat(23));
    let err = validate_dest_path(
        Path::new(&impossible_parent),
        "statement_2026.pdf",
        PathCapMode::Windows,
    )
    .expect_err("must reject impossible parent path");
    assert!(matches!(
        err,
        SafetyBlockReason::PathTooLong {
            limit: MAX_WINDOWS_PATH_UTF16,
            ..
        }
    ));

    // Linux 4000-byte cap: rejects impossible parent cleanly.
    let huge_linux_parent = format!("/{}", "seg/".repeat(1010));
    let linux_err = validate_dest_path(
        Path::new(&huge_linux_parent),
        "document.pdf",
        PathCapMode::Linux,
    )
    .expect_err("must reject >4000 byte Linux path");
    assert!(matches!(
        linux_err,
        SafetyBlockReason::PathTooLong {
            limit: MAX_LINUX_PATH_BYTES,
            ..
        }
    ));
}

#[test]
fn extensionless_source_cannot_acquire_suggested_extension() {
    // B14: When source is extensionless (e.g., `README`), locked extension is `Some("")`, so
    // suggesting `payload.exe` MUST neutralize dots and NEVER produce `payload.exe`!
    assert_eq!(extract_locked_extension("README"), None);
    let sanitized = sanitize_filename("payload.exe", Some(""));
    assert_eq!(sanitized.ext_with_dot, "");
    assert_eq!(sanitized.filename, "payload_exe");
    assert!(!sanitized.filename.ends_with(".exe"));

    let multi = sanitize_filename("evil.tar.gz", Some(""));
    assert_eq!(multi.ext_with_dot, "");
    assert_eq!(multi.filename, "evil_tar_gz");
}

#[test]
fn linux_path_cap_counts_trailing_backslash_as_filename_char_not_separator() {
    // B9: On Linux, `\` is a regular filename character, NOT a path separator!
    // A 3,999-byte parent ending in `\` plus a 1-byte filename needs an extra `/` separator
    // (3999 + 1 + 1 = 4001 > 4000), so it MUST return Err(PathTooLong) rather than 4001 bytes!
    let parent_3999 = format!("/{}\\", "a".repeat(3997));
    assert_eq!(parent_3999.len(), 3999);
    let err = validate_dest_path(Path::new(&parent_3999), "x", PathCapMode::Linux).expect_err(
        "3999-byte Linux parent ending in \\ + 1-byte filename MUST exceed 4000-byte cap",
    );
    assert!(matches!(
        err,
        SafetyBlockReason::PathTooLong {
            limit: MAX_LINUX_PATH_BYTES,
            ..
        }
    ));

    // A 3,998-byte parent ending in `\` + `/` + `x` == exactly 4,000 bytes -> MUST succeed and stay <= 4000!
    let parent_3998 = format!("/{}\\", "a".repeat(3996));
    assert_eq!(parent_3998.len(), 3998);
    let ok = validate_dest_path(Path::new(&parent_3998), "x", PathCapMode::Linux).expect(
        "3998-byte Linux parent ending in \\ + 1-byte filename must equal exactly 4000 bytes",
    );
    let ok_str = ok.to_str().unwrap();
    assert_eq!(ok_str.len(), MAX_LINUX_PATH_BYTES);
    assert!(
        ok_str.ends_with("\\/x"),
        "Linux join must insert `/` after literal `\\`"
    );
}

proptest! {
    #[test]
    fn prop_sanitized_filenames_always_satisfy_cross_os_invariants(raw in ".*") {
        let res = sanitize_filename(&raw, None);
        prop_assert!(!res.filename.is_empty());
        prop_assert!(res.filename.len() <= MAX_FILENAME_BYTES);
        prop_assert!(!res.filename.starts_with('.'));
        prop_assert!(!res.stem.ends_with('.'));
        prop_assert!(!res.stem.ends_with(' '));
        prop_assert!(!is_windows_reserved_stem(&res.stem));
        for ch in res.filename.chars() {
            let is_forbidden = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*');
            prop_assert!(!is_forbidden);
            let is_ctrl_or_bidi = matches!(
                ch,
                '\u{0000}'..='\u{001F}'
                    | '\u{007F}'..='\u{009F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{200E}'
                    | '\u{200F}'
            );
            prop_assert!(!is_ctrl_or_bidi);
        }
    }

    #[test]
    fn prop_locked_extension_never_panics_on_arbitrary_unicode(raw in ".*", locked in ".*") {
        let res = sanitize_filename(&raw, Some(&locked));
        prop_assert!(!res.filename.is_empty());
        prop_assert!(res.filename.len() <= MAX_FILENAME_BYTES);
        prop_assert!(res.ext_with_dot.len() <= MAX_EXTENSION_BYTES);
    }
}
