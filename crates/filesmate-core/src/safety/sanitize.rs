use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::domain::SafetyBlockReason;

pub const MAX_FILENAME_BYTES: usize = 180; // leaves headroom for " (999)" + temp suffix
pub const MAX_EXTENSION_BYTES: usize = 32; // prevents pathological fake extensions from starving stem
pub const MAX_WINDOWS_PATH_UTF16: usize = 240; // safe margin under Win32 MAX_PATH (260)
pub const MAX_LINUX_PATH_BYTES: usize = 4_000; // safe margin under PATH_MAX (4096)
pub const MIN_TRUNCATED_STEM_BYTES: usize = 16;

const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9", "LPT¹", "LPT²", "LPT³",
];

const COMPOUND_EXTENSIONS: &[&str] = &[".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathCapMode {
    CurrentOs,
    Windows,
    Linux,
}

impl PathCapMode {
    pub fn resolved(self) -> Self {
        match self {
            Self::CurrentOs => {
                #[cfg(windows)]
                {
                    Self::Windows
                }
                #[cfg(not(windows))]
                {
                    Self::Linux
                }
            }
            other => other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedFilename {
    pub filename: String,
    pub stem: String,
    /// Extension including leading dot (e.g. `".pdf"` or `".tar.gz"`), or empty if none.
    pub ext_with_dot: String,
    pub notes: Vec<String>,
}

/// Validate a raw `OsStr` filename for strict UTF-8 upfront (Invariant 6, Step 1).
pub fn validate_utf8_filename(name: &OsStr) -> Result<&str, SafetyBlockReason> {
    name.to_str().ok_or(SafetyBlockReason::InvalidUtf8Filename)
}

/// Sanitize an `OsStr` filename through the full 8-step cross-OS pipeline.
pub fn sanitize_os_filename(
    raw_name: &OsStr,
    locked_original_ext: Option<&str>,
) -> Result<SanitizedFilename, SafetyBlockReason> {
    // Step 1: UTF-8 validation.
    let utf8 = validate_utf8_filename(raw_name)?;
    Ok(sanitize_filename_with_budget(
        utf8,
        locked_original_ext,
        MAX_FILENAME_BYTES,
    ))
}

/// Sanitize a UTF-8 filename through the full 8-step deterministic pipeline with default
/// `MAX_FILENAME_BYTES` (`180`) cap.
///
/// If `locked_original_ext` is `Some(ext)` (with or without leading `.`), FilesMate freezes
/// that valid extension (clamped to `MAX_EXTENSION_BYTES`) and treats `raw_name` purely as stem
/// text unless it already ends with that exact extension.
pub fn sanitize_filename(raw_name: &str, locked_original_ext: Option<&str>) -> SanitizedFilename {
    sanitize_filename_with_budget(raw_name, locked_original_ext, MAX_FILENAME_BYTES)
}

/// Step 2 standalone helper: extract and lock a valid extension (including leading `.`,
/// preserving recognized compound extensions) from an original UTF-8 filename BEFORE NFC
/// normalization. Returns `None` if absent, exceeding `MAX_EXTENSION_BYTES` (32 bytes),
/// or containing whitespace, control/BiDi, or Windows-forbidden characters.
pub fn extract_locked_extension(original_filename: &str) -> Option<String> {
    split_locked_extension(original_filename).1
}

/// Keep the raw stem boundary. NFC can change the byte length of an extension.
pub(crate) fn split_locked_extension(original_filename: &str) -> (&str, Option<String>) {
    let (_, raw_ext) = split_stem_and_ext(original_filename);
    if raw_ext.is_empty() {
        return (original_filename, None);
    }
    let mut notes = Vec::new();
    let cleaned = sanitize_extension_candidate(&raw_ext, &mut notes);
    if cleaned.is_empty() {
        (original_filename, None)
    } else {
        (
            &original_filename[..original_filename.len() - raw_ext.len()],
            Some(cleaned),
        )
    }
}

/// Sanitize a UTF-8 filename through the strict 8-step pipeline with an explicit maximum
/// UTF-8 filename byte budget:
///
/// 1. UTF-8 validation (caller / `sanitize_os_filename`)
/// 2. Extract & lock original extension BEFORE NFC normalization (clamping > 32 bytes / illegal chars)
/// 3. Unicode NFC normalization
/// 4. Control & BiDi stripping
/// 5. Forbidden character replacement & whitespace/delimiter collapsing
/// 6. Edge-hazard trimming & Windows reserved-name pass
/// 7. Byte-length cap (`<= max_filename_bytes`) on valid UTF-8 char boundary
/// 8. Mandatory post-truncation re-validation (re-run Step 6 + enforce byte cap)
pub fn sanitize_filename_with_budget(
    raw_name: &str,
    locked_original_ext: Option<&str>,
    max_filename_bytes: usize,
) -> SanitizedFilename {
    let mut notes = Vec::new();

    // Step 2: Extract & lock original extension BEFORE NFC normalization.
    let (raw_stem, ext_with_dot) = if let Some(locked) = locked_original_ext {
        let cleaned_ext = sanitize_extension_candidate(locked, &mut notes);
        if cleaned_ext.is_empty() {
            // B14: An extensionless source MUST NOT acquire an arbitrary suggested extension
            // (e.g. README + suggested `payload.exe` -> `payload_exe`, NEVER `payload.exe`).
            if raw_name.contains('.') {
                notes.push(
                    "neutralized dots in stem so extensionless source cannot acquire an extension"
                        .into(),
                );
            }
            (raw_name.replace('.', "_"), String::new())
        } else {
            let stem_part = strip_matching_extension_suffix(raw_name, &cleaned_ext).to_string();
            (stem_part, cleaned_ext)
        }
    } else {
        let (stem_part, raw_ext) = split_stem_and_ext(raw_name);
        if raw_ext.is_empty() {
            (stem_part, String::new())
        } else {
            let cleaned_ext = sanitize_extension_candidate(&raw_ext, &mut notes);
            if cleaned_ext.is_empty() {
                // Invalid or oversized candidate extension is folded back into stem text.
                (raw_name.to_string(), String::new())
            } else {
                (stem_part, cleaned_ext)
            }
        }
    };

    // Step 3: Unicode NFC normalization (applied after extension boundary lock).
    let nfc_stem: String = raw_stem.nfc().collect();
    if nfc_stem != raw_stem {
        notes.push("normalized Unicode to NFC".into());
    }

    // Step 4: Control & BiDi stripping.
    let stripped_stem = strip_control_and_bidi(&nfc_stem);
    if stripped_stem != nfc_stem {
        notes.push("stripped control or BiDi override characters".into());
    }

    // Step 5: Forbidden character replacement & whitespace/delimiter collapsing.
    let replaced_stem = replace_forbidden_and_collapse(&stripped_stem);
    if replaced_stem != stripped_stem {
        notes.push("replaced forbidden filename characters".into());
    }

    // Step 6: Edge-hazard trimming & reserved-name pass.
    let mut stem = revalidate_stem(&replaced_stem, &mut notes);

    // Step 7: Byte-length cap (<= max_filename_bytes) on valid UTF-8 char boundary.
    let stem_budget = max_filename_bytes.saturating_sub(ext_with_dot.len());
    if stem.len() > stem_budget {
        stem = truncate_utf8_bytes(&stem, stem_budget);
        notes.push(format!("truncated stem to <= {stem_budget} UTF-8 bytes"));
    }

    // Step 8: Mandatory post-truncation re-validation (re-run Step 6 + enforce byte cap).
    stem = revalidate_within_budget(&stem, stem_budget, &mut notes);

    let filename = format!("{stem}{ext_with_dot}");
    SanitizedFilename {
        filename,
        stem,
        ext_with_dot,
        notes,
    }
}

/// Apply a deterministic collision suffix (e.g., `suffix = " (2)"` or `" (restored)"`)
/// while budgeting `stem + suffix + extension` together so ONLY `stem` is trimmed and the
/// collision suffix is NEVER truncated away, followed by Step 8 re-validation.
pub fn apply_collision_suffix(
    sanitized: &SanitizedFilename,
    suffix: &str,
    max_filename_bytes: usize,
) -> SanitizedFilename {
    let mut notes = sanitized.notes.clone();
    let max_total = max_filename_bytes.max(sanitized.ext_with_dot.len() + suffix.len() + 1);
    let stem_budget = max_total
        .saturating_sub(sanitized.ext_with_dot.len())
        .saturating_sub(suffix.len());

    let mut base_stem = if sanitized.stem.len() > stem_budget {
        notes.push(format!(
            "trimmed stem for collision suffix '{suffix}' within {max_total} bytes"
        ));
        truncate_utf8_bytes(&sanitized.stem, stem_budget)
    } else {
        sanitized.stem.clone()
    };

    // Re-validate base stem strictly within `stem_budget` so attaching `suffix` never overflows
    // or truncates `suffix`.
    base_stem = revalidate_within_budget(&base_stem, stem_budget, &mut notes);
    let mut combined_stem = format!("{base_stem}{suffix}");
    if is_windows_reserved_stem(&combined_stem) {
        let reduced_budget = stem_budget.saturating_sub(1);
        let reduced_base = revalidate_within_budget(&base_stem, reduced_budget, &mut notes);
        combined_stem = format!("_{reduced_base}{suffix}");
        notes.push(format!(
            "escaped reserved stem after suffix '{suffix}' without truncating suffix"
        ));
    }

    let filename = format!("{combined_stem}{}", sanitized.ext_with_dot);
    SanitizedFilename {
        filename,
        stem: combined_stem,
        ext_with_dot: sanitized.ext_with_dot.clone(),
        notes,
    }
}

/// Validate (and if necessary progressively truncate + re-validate) a destination path
/// against the OS path length cap (`<= 240` UTF-16 code units on Windows, `<= 4_000` UTF-8 bytes
/// on Linux) per Invariant 6 Steps 7–8.
pub fn validate_dest_path(
    parent_dir: &Path,
    filename: &str,
    cap_mode: PathCapMode,
) -> Result<PathBuf, SafetyBlockReason> {
    let base = sanitize_filename(filename, None);
    validate_dest_path_with_suffix(parent_dir, &base, "", cap_mode)
}

/// Validate and budget `stem + collision_suffix + extension` TOGETHER against BOTH
/// `MAX_FILENAME_BYTES` (`180` UTF-8 bytes) AND the OS path length cap (`<= 240` UTF-16 code
/// units on Windows, `<= 4_000` UTF-8 bytes on Linux).
///
/// Trims ONLY `base.stem` (down to `MIN_TRUNCATED_STEM_BYTES`) and re-runs Step 8
/// re-validation on every shrink step, guaranteeing `collision_suffix` (e.g. `" (2)"`,
/// `" (3)"`, `" (restored)"`) and `base.ext_with_dot` are NEVER truncated away.
pub fn validate_dest_path_with_suffix(
    parent_dir: &Path,
    base: &SanitizedFilename,
    collision_suffix: &str,
    cap_mode: PathCapMode,
) -> Result<PathBuf, SafetyBlockReason> {
    let parent_str = parent_dir
        .to_str()
        .ok_or(SafetyBlockReason::InvalidUtf8Filename)?;

    let mode = cap_mode.resolved();
    let limit = match mode {
        PathCapMode::Windows => MAX_WINDOWS_PATH_UTF16,
        PathCapMode::Linux | PathCapMode::CurrentOs => MAX_LINUX_PATH_BYTES,
    };

    let join_for_mode = |candidate_filename: &str| -> PathBuf {
        match mode {
            PathCapMode::Windows => {
                if cfg!(windows) {
                    parent_dir.join(candidate_filename)
                } else if parent_str.ends_with('\\') || parent_str.ends_with('/') {
                    PathBuf::from(format!("{parent_str}{candidate_filename}"))
                } else {
                    PathBuf::from(format!("{parent_str}\\{candidate_filename}"))
                }
            }
            PathCapMode::Linux | PathCapMode::CurrentOs => {
                if cfg!(not(windows)) {
                    parent_dir.join(candidate_filename)
                } else if parent_str.ends_with('/') {
                    PathBuf::from(format!("{parent_str}{candidate_filename}"))
                } else {
                    PathBuf::from(format!("{parent_str}/{candidate_filename}"))
                }
            }
        }
    };

    let measure = |candidate_filename: &str| -> usize {
        let sep_len = match mode {
            PathCapMode::Windows => {
                if parent_str.ends_with('/') || parent_str.ends_with('\\') {
                    0
                } else {
                    1
                }
            }
            PathCapMode::Linux | PathCapMode::CurrentOs => {
                if parent_str.ends_with('/') {
                    0
                } else {
                    1
                }
            }
        };
        match mode {
            PathCapMode::Windows => {
                parent_str.encode_utf16().count()
                    + sep_len
                    + candidate_filename.encode_utf16().count()
            }
            PathCapMode::Linux | PathCapMode::CurrentOs => {
                parent_str.len() + sep_len + candidate_filename.len()
            }
        }
    };

    let fixed_bytes = collision_suffix.len() + base.ext_with_dot.len();
    let max_stem_bytes_for_filename = MAX_FILENAME_BYTES.saturating_sub(fixed_bytes);
    if max_stem_bytes_for_filename == 0 {
        return Err(SafetyBlockReason::PathTooLong {
            length: measure(&format!(
                "{}{}{}",
                base.stem, collision_suffix, base.ext_with_dot
            )),
            limit,
        });
    }

    let build_candidate = |stem_budget: usize| -> String {
        let mut notes = Vec::new();
        let truncated = truncate_utf8_bytes(&base.stem, stem_budget);
        let validated_base = revalidate_within_budget(&truncated, stem_budget, &mut notes);
        let mut combined_stem = format!("{validated_base}{collision_suffix}");
        if is_windows_reserved_stem(&combined_stem) {
            let reduced_budget = stem_budget.saturating_sub(1);
            let reduced_base = revalidate_within_budget(&truncated, reduced_budget, &mut notes);
            combined_stem = format!("_{reduced_base}{collision_suffix}");
        }
        format!("{combined_stem}{}", base.ext_with_dot)
    };

    let mut current_stem_budget = base.stem.len().min(max_stem_bytes_for_filename);
    let mut candidate_filename = build_candidate(current_stem_budget);

    if measure(&candidate_filename) <= limit && candidate_filename.len() <= MAX_FILENAME_BYTES {
        return Ok(join_for_mode(&candidate_filename));
    }

    // Progressively trim ONLY `base.stem` down to MIN_TRUNCATED_STEM_BYTES (16 bytes),
    // re-running Step 8 after each shrink while preserving `collision_suffix` + `ext_with_dot`.
    while measure(&candidate_filename) > limit || candidate_filename.len() > MAX_FILENAME_BYTES {
        if current_stem_budget <= MIN_TRUNCATED_STEM_BYTES {
            return Err(SafetyBlockReason::PathTooLong {
                length: measure(&candidate_filename),
                limit,
            });
        }
        let truncated_prev = truncate_utf8_bytes(&base.stem, current_stem_budget);
        let next_budget = truncated_prev
            .len()
            .min(current_stem_budget)
            .saturating_sub(1);
        if next_budget < MIN_TRUNCATED_STEM_BYTES {
            // Try exact MIN_TRUNCATED_STEM_BYTES once if we haven't tested it yet.
            if current_stem_budget > MIN_TRUNCATED_STEM_BYTES {
                current_stem_budget = MIN_TRUNCATED_STEM_BYTES;
                candidate_filename = build_candidate(current_stem_budget);
                continue;
            }
            return Err(SafetyBlockReason::PathTooLong {
                length: measure(&candidate_filename),
                limit,
            });
        }
        current_stem_budget = next_budget;
        candidate_filename = build_candidate(current_stem_budget);
    }

    Ok(join_for_mode(&candidate_filename))
}

/// Step 6 standalone helper (also invoked as Step 8 after truncation):
/// strips leading/trailing edge hazards, checks `WINDOWS_RESERVED_STEMS` (both whole stem
/// and substring before first `.`), prefixes `_` if reserved, and falls back to `"Untitled"`.
pub fn revalidate_after_truncation(stem: &str) -> String {
    let mut notes = Vec::new();
    revalidate_stem(stem, &mut notes)
}

/// Returns `true` if `stem` (or the prefix before its first `.`) matches a Windows reserved
/// device name, including Unicode superscripts (`COM¹`–`COM³`, `LPT¹`–`LPT³`).
pub fn is_windows_reserved_stem(stem: &str) -> bool {
    let trimmed = stem.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        return false;
    }
    let first_segment = trimmed.split('.').next().unwrap_or(trimmed);
    let upper_whole = trimmed.to_uppercase();
    let upper_first = first_segment.to_uppercase();
    WINDOWS_RESERVED_STEMS
        .iter()
        .any(|reserved| upper_whole == *reserved || upper_first == *reserved)
}

/// Safely strip a matching locked extension suffix from `raw_name` strictly at dot boundaries
/// (NEVER slicing `raw_name` by byte lengths derived from `.to_lowercase()`, which panics on
/// Unicode characters whose lowercase expands in UTF-8 bytes such as `'İ'` -> `"i\u{0307}"`).
fn strip_matching_extension_suffix<'a>(raw_name: &'a str, cleaned_ext: &str) -> &'a str {
    if cleaned_ext.is_empty() {
        return raw_name;
    }
    let dot_count = cleaned_ext.bytes().filter(|&b| b == b'.').count();
    if dot_count == 0 {
        return raw_name;
    }

    let Some((dot_idx, _)) = raw_name.rmatch_indices('.').nth(dot_count - 1) else {
        return raw_name;
    };
    if dot_idx == 0 {
        return raw_name;
    }

    let candidate_suffix = &raw_name[dot_idx..];
    let cand_fold: String = candidate_suffix.nfc().collect::<String>().to_lowercase();
    let ext_fold: String = cleaned_ext.nfc().collect::<String>().to_lowercase();
    if cand_fold == ext_fold {
        &raw_name[..dot_idx]
    } else {
        raw_name
    }
}

fn split_stem_and_ext(name: &str) -> (String, String) {
    // Check ASCII compound extensions strictly on char boundaries using ASCII case-folding
    // (never `.to_lowercase()` byte-length arithmetic).
    for compound in COMPOUND_EXTENSIONS {
        if name.len() > compound.len() {
            let split_idx = name.len() - compound.len();
            if name.is_char_boundary(split_idx) && name[split_idx..].eq_ignore_ascii_case(compound)
            {
                let stem = &name[..split_idx];
                if !stem.trim_matches('.').is_empty() {
                    return (stem.to_string(), name[split_idx..].to_string());
                }
            }
        }
    }

    if let Some(dot_idx) = name.rfind('.')
        && dot_idx > 0
    {
        let stem = &name[..dot_idx];
        let ext = &name[dot_idx..];
        if ext.len() > 1 {
            return (stem.to_string(), ext.to_string());
        }
    }

    (name.to_string(), String::new())
}

fn sanitize_extension_candidate(raw_ext: &str, notes: &mut Vec<String>) -> String {
    if raw_ext.is_empty() {
        return String::new();
    }
    let with_dot = if raw_ext.starts_with('.') {
        raw_ext.to_string()
    } else {
        format!(".{raw_ext}")
    };

    // Check raw extension before NFC against MAX_EXTENSION_BYTES and illegal characters.
    if with_dot.len() > MAX_EXTENSION_BYTES {
        notes.push(format!(
            "clamped oversized extension (> {MAX_EXTENSION_BYTES} bytes) into stem"
        ));
        return String::new();
    }

    if with_dot
        .chars()
        .any(|c| is_control_or_bidi(c) || c.is_whitespace() || is_forbidden_char(c))
    {
        notes.push("treated extension containing illegal or whitespace characters as stem".into());
        return String::new();
    }

    let trimmed = with_dot.trim_end_matches('.');
    if trimmed.len() <= 1 || !trimmed.starts_with('.') {
        return String::new();
    }

    // Apply NFC to the locked extension and re-verify byte limit & character safety.
    let nfc_ext: String = trimmed.nfc().collect();
    if nfc_ext.len() > MAX_EXTENSION_BYTES {
        notes.push(format!(
            "clamped NFC-normalized extension (> {MAX_EXTENSION_BYTES} bytes) into stem"
        ));
        return String::new();
    }
    if nfc_ext
        .chars()
        .any(|c| is_control_or_bidi(c) || c.is_whitespace() || is_forbidden_char(c))
    {
        return String::new();
    }

    nfc_ext
}

pub(crate) fn is_control_or_bidi(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{200E}'
            | '\u{200F}'
    )
}

fn is_forbidden_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn strip_control_and_bidi(input: &str) -> String {
    input.chars().filter(|&c| !is_control_or_bidi(c)).collect()
}

fn replace_forbidden_and_collapse(input: &str) -> String {
    let replaced: String = input
        .chars()
        .map(|c| match c {
            ':' => '-',
            '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            other => other,
        })
        .collect();

    let mut collapsed = String::with_capacity(replaced.len());
    let mut prev: Option<char> = None;
    for ch in replaced.chars() {
        let normalized_ch = if ch.is_whitespace() { ' ' } else { ch };
        let is_collapsible = matches!(normalized_ch, ' ' | '_' | '-');
        if is_collapsible && prev == Some(normalized_ch) {
            continue;
        }
        collapsed.push(normalized_ch);
        prev = Some(normalized_ch);
    }
    collapsed
}

fn revalidate_stem(input: &str, notes: &mut Vec<String>) -> String {
    let mut stem = input.to_string();

    // Strip leading whitespace/dots and trailing whitespace/dots repeatedly until stable.
    loop {
        let next = stem
            .trim()
            .trim_start_matches('.')
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
            .to_string();
        if next == stem {
            break;
        }
        stem = next;
    }

    if stem.is_empty() {
        notes.push("replaced empty stem with 'Untitled'".into());
        return "Untitled".to_string();
    }

    if is_windows_reserved_stem(&stem) {
        notes.push(format!("escaped Windows reserved device name '{stem}'"));
        stem = format!("_{stem}");
    }

    stem
}

fn revalidate_within_budget(input: &str, max_stem_bytes: usize, notes: &mut Vec<String>) -> String {
    if max_stem_bytes == 0 {
        return String::new();
    }

    let mut current = truncate_utf8_bytes(input, max_stem_bytes);
    for _ in 0..8 {
        let validated = revalidate_stem(&current, notes);
        if validated.len() <= max_stem_bytes {
            return validated;
        }
        // Only happens when escaping a reserved name prefixed '_' right at the byte boundary,
        // or fallback "Untitled" exceeded a tiny budget. Shrink by one char and re-validate.
        let shrink_target = max_stem_bytes.saturating_sub(1);
        if shrink_target == 0 {
            return "_".to_string();
        }
        current = truncate_utf8_bytes(&validated, shrink_target);
        // Ensure we didn't turn it back into a reserved name or edge hazard on next iteration.
        let check = revalidate_stem(&current, notes);
        if check.len() <= max_stem_bytes {
            return check;
        }
        current = truncate_utf8_bytes(&current, current.len().saturating_sub(1));
    }

    truncate_utf8_bytes(&revalidate_stem(&current, notes), max_stem_bytes)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_extension_preserves_the_raw_stem_boundary() {
        assert_eq!(
            split_locked_extension("ledger.e\u{301}"),
            ("ledger", Some(".é".to_owned()))
        );
    }

    #[test]
    fn superscript_reserved_names_are_escaped() {
        for name in [
            "COM¹.txt",
            "com².pdf",
            "COM³",
            "LPT¹.log",
            "lpt².txt",
            "LPT³",
        ] {
            let res = sanitize_filename(name, None);
            assert!(
                res.stem.starts_with('_'),
                "expected reserved superscript '{name}' to be escaped, got '{}'",
                res.filename
            );
            assert!(!is_windows_reserved_stem(&res.stem));
        }
    }

    #[test]
    fn post_truncation_revalidation_escapes_consolidation_to_con() {
        // Direct post-truncation revalidation: "CONSOLIDATION" truncated to 3 chars -> "CON" -> "_CON"
        let truncated = truncate_utf8_bytes("CONSOLIDATION", 3);
        assert_eq!(truncated, "CON");
        assert_eq!(revalidate_after_truncation(&truncated), "_CON");

        // Multibyte boundary truncation: "CONé" (5 bytes) capped to 4-byte stem -> "CON" -> "_CON" (4 bytes!)
        let res = sanitize_filename_with_budget("CONé.pdf", None, 8);
        assert_eq!(res.filename, "_CON.pdf");

        // Space-stripping after truncation: "CON   SOLIDATION.pdf" collapses to "CON SOLIDATION.pdf";
        // capped to 8 bytes (4-byte stem) -> "CON " -> "CON" -> "_CON.pdf"
        let res2 = sanitize_filename_with_budget("CON   SOLIDATION.pdf", None, 8);
        assert_eq!(res2.filename, "_CON.pdf");
    }

    #[test]
    fn unicode_casefold_byte_length_change_does_not_panic() {
        // 'İ' (2 bytes) lowercases to "i\u{0307}" (3 bytes), previously panicking on byte slice into 'é'.
        let res = sanitize_filename("é.İ", Some(".i\u{0307}"));
        assert_eq!(res.stem, "é");
        assert_eq!(res.ext_with_dot, ".i\u{0307}");
        assert_eq!(res.filename, "é.i\u{0307}");
    }
}
