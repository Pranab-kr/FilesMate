use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use flate2::read::GzDecoder;
use zip::ZipArchive;

use crate::protocol::{
    ArchiveMeta, ExtractFailure, ExtractOptions, WorkerErrorCode, truncate_chars,
};

/// Hard compression ratio threshold for zip-bomb detection in general ZIP archives (`100:1`).
const ARCHIVE_ZIP_BOMB_RATIO: u64 = 100;

/// Uncompressed threshold above which > 100:1 ratio triggers `ZipBombDetected` (`10 MiB` single entry
/// or `50 MiB` cumulative).
const ARCHIVE_SINGLE_BOMB_BYTES: u64 = 10 * 1024 * 1024;
const ARCHIVE_TOTAL_BOMB_BYTES: u64 = 50 * 1024 * 1024;

/// Maximum decompressed bytes read while iterating headers of a compressed TAR stream (`64 MiB`).
const MAX_COMPRESSED_TAR_BYTES: u64 = 64 * 1024 * 1024;

const MAX_SAMPLE_ENTRIES: usize = 100;

/// Inspect archive manifests strictly via header / central-directory iteration — ZERO disk extraction.
pub fn extract_archive(
    file: &mut File,
    file_size: u64,
    format: &str,
    options: &ExtractOptions,
) -> Result<ArchiveExtraction, ExtractFailure> {
    let max_entries = options.max_archive_entries.max(1);
    let archive_meta = match format {
        "zip" => inspect_zip_manifest(file, file_size, max_entries)?,
        "tar" => inspect_tar_manifest(file, "tar", max_entries)?,
        "tar.gz" => inspect_tar_gz_manifest(file, max_entries)?,
        "7z" => inspect_7z_manifest(file, file_size, max_entries)?,
        "tar.zst" => {
            file.rewind().map_err(|err| {
                ExtractFailure::new(WorkerErrorCode::InternalError, err.to_string())
            })?;
            let decoder = ruzstd::decoding::StreamingDecoder::new(file).map_err(|err| {
                ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("invalid Zstandard stream: {err}"),
                )
            })?;
            inspect_tar_reader(decoder.take(MAX_COMPRESSED_TAR_BYTES), format, max_entries)?
        }
        other => {
            return Err(ExtractFailure::new(
                WorkerErrorCode::UnsupportedFormat,
                format!("unsupported archive format: {other}"),
            ));
        }
    };

    let manifest_preview = archive_meta.sample_entries.join("\n");
    let (text, text_truncated) = truncate_chars(&manifest_preview, options.max_text_chars);
    let partial_extraction = archive_meta.truncated || text_truncated;

    Ok(ArchiveExtraction {
        text,
        text_truncated,
        partial_extraction,
        archive: archive_meta,
    })
}

fn inspect_7z_manifest(
    file: &mut File,
    file_size: u64,
    max_entries: usize,
) -> Result<ArchiveMeta, ExtractFailure> {
    // Decode only the archive header. Never open a member stream.
    file.rewind()
        .map_err(|err| ExtractFailure::new(WorkerErrorCode::InternalError, err.to_string()))?;
    let archive =
        sevenz_rust2::Archive::read(file, &sevenz_rust2::Password::empty()).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("invalid 7z header: {err}"),
            )
        })?;
    let mut dirs = BTreeSet::new();
    let mut manifest = ArchiveMeta {
        format: "7z".to_owned(),
        total_entries: archive.files.len(),
        inspected_entries: archive.files.len().min(max_entries),
        truncated: archive.files.len() > max_entries,
        ..Default::default()
    };
    for entry in archive.files.iter().take(max_entries) {
        manifest.total_uncompressed_bytes =
            manifest.total_uncompressed_bytes.saturating_add(entry.size);
        if manifest.total_uncompressed_bytes >= ARCHIVE_TOTAL_BOMB_BYTES
            && manifest.total_uncompressed_bytes
                > file_size.max(1).saturating_mul(ARCHIVE_ZIP_BOMB_RATIO)
        {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "7z cumulative uncompressed size {} bytes exceeds 100:1 archive ratio",
                    manifest.total_uncompressed_bytes
                ),
            ));
        }
        record_manifest_entry(
            &entry.name,
            entry.is_directory,
            &mut dirs,
            &mut manifest.extension_histogram,
            &mut manifest.sample_entries,
            &mut manifest.has_code_project_markers,
            &mut manifest.has_installer_markers,
        );
    }
    manifest.top_level_dirs = dirs.len();
    Ok(manifest)
}

fn inspect_zip_manifest(
    file: &mut File,
    file_size: u64,
    max_entries: usize,
) -> Result<ArchiveMeta, ExtractFailure> {
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("ZIP seek failed: {err}"),
        )
    })?;

    let mut archive = ZipArchive::new(file).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            format!("malformed ZIP archive: {err}"),
        )
    })?;

    let total_entries = archive.len();
    let inspect_count = total_entries.min(max_entries);
    let truncated = total_entries > max_entries;

    let mut top_dirs: BTreeSet<String> = BTreeSet::new();
    let mut ext_hist: BTreeMap<String, usize> = BTreeMap::new();
    let mut sample_entries: Vec<String> = Vec::new();
    let mut has_code_markers = false;
    let mut has_installer_markers = false;
    let mut total_uncompressed: u64 = 0;

    for idx in 0..inspect_count {
        let entry = archive.by_index_raw(idx).map_err(|err| {
            ExtractFailure::new(
                WorkerErrorCode::CorruptFormat,
                format!("corrupt ZIP central directory entry {idx}: {err}"),
            )
        })?;

        let name = entry.name().to_string();
        let compressed = entry.compressed_size();
        let uncompressed = entry.size();
        total_uncompressed = total_uncompressed.saturating_add(uncompressed);

        // Zip-bomb check on central directory ratios (never decompresses a single byte!).
        if uncompressed >= ARCHIVE_SINGLE_BOMB_BYTES
            && uncompressed > compressed.max(1).saturating_mul(ARCHIVE_ZIP_BOMB_RATIO)
        {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "ZIP member '{name}' exceeds 100:1 compression ratio ({uncompressed} / {compressed} bytes)"
                ),
            ));
        }

        if total_uncompressed >= ARCHIVE_TOTAL_BOMB_BYTES
            && total_uncompressed > file_size.max(1).saturating_mul(ARCHIVE_ZIP_BOMB_RATIO)
        {
            return Err(ExtractFailure::new(
                WorkerErrorCode::ZipBombDetected,
                format!(
                    "ZIP cumulative uncompressed size {total_uncompressed} bytes exceeds 100:1 archive ratio"
                ),
            ));
        }

        record_manifest_entry(
            &name,
            entry.is_dir(),
            &mut top_dirs,
            &mut ext_hist,
            &mut sample_entries,
            &mut has_code_markers,
            &mut has_installer_markers,
        );
    }

    Ok(ArchiveMeta {
        format: "zip".to_string(),
        total_entries,
        inspected_entries: inspect_count,
        truncated,
        top_level_dirs: top_dirs.len(),
        extension_histogram: ext_hist,
        sample_entries,
        has_code_project_markers: has_code_markers,
        has_installer_markers,
        total_uncompressed_bytes: total_uncompressed,
    })
}

fn inspect_tar_manifest(
    file: &mut File,
    format: &str,
    max_entries: usize,
) -> Result<ArchiveMeta, ExtractFailure> {
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("TAR seek failed: {err}"),
        )
    })?;
    inspect_tar_reader(file, format, max_entries)
}

fn inspect_tar_gz_manifest(
    file: &mut File,
    max_entries: usize,
) -> Result<ArchiveMeta, ExtractFailure> {
    file.seek(SeekFrom::Start(0)).map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::InternalError,
            format!("TAR.GZ seek failed: {err}"),
        )
    })?;
    let gz = GzDecoder::new(file).take(MAX_COMPRESSED_TAR_BYTES);
    inspect_tar_reader(gz, "tar.gz", max_entries)
}

fn inspect_tar_reader<R: Read>(
    reader: R,
    format: &str,
    max_entries: usize,
) -> Result<ArchiveMeta, ExtractFailure> {
    let mut tar_archive = tar::Archive::new(reader);
    let entries = tar_archive.entries().map_err(|err| {
        ExtractFailure::new(
            WorkerErrorCode::CorruptFormat,
            format!("malformed TAR archive: {err}"),
        )
    })?;

    let mut total_entries = 0usize;
    let mut inspected = 0usize;
    let mut truncated = false;
    let mut top_dirs: BTreeSet<String> = BTreeSet::new();
    let mut ext_hist: BTreeMap<String, usize> = BTreeMap::new();
    let mut sample_entries: Vec<String> = Vec::new();
    let mut has_code_markers = false;
    let mut has_installer_markers = false;
    let mut total_uncompressed: u64 = 0;

    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(err) => {
                if inspected > 0 && matches!(format, "tar.gz" | "tar.zst") {
                    // Hit the bounded stream cap after reading valid entries.
                    truncated = true;
                    break;
                }
                return Err(ExtractFailure::new(
                    WorkerErrorCode::CorruptFormat,
                    format!("corrupt TAR entry header: {err}"),
                ));
            }
        };

        total_entries += 1;
        if inspected >= max_entries {
            truncated = true;
            break;
        }
        inspected += 1;

        let path_cow = entry
            .path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_dir = entry.header().entry_type().is_dir();
        total_uncompressed = total_uncompressed.saturating_add(entry.size());

        record_manifest_entry(
            &path_cow,
            is_dir,
            &mut top_dirs,
            &mut ext_hist,
            &mut sample_entries,
            &mut has_code_markers,
            &mut has_installer_markers,
        );
    }

    Ok(ArchiveMeta {
        format: format.to_string(),
        total_entries,
        inspected_entries: inspected,
        truncated,
        top_level_dirs: top_dirs.len(),
        extension_histogram: ext_hist,
        sample_entries,
        has_code_project_markers: has_code_markers,
        has_installer_markers,
        total_uncompressed_bytes: total_uncompressed,
    })
}

fn record_manifest_entry(
    raw_name: &str,
    is_dir: bool,
    top_dirs: &mut BTreeSet<String>,
    ext_hist: &mut BTreeMap<String, usize>,
    sample_entries: &mut Vec<String>,
    has_code_markers: &mut bool,
    has_installer_markers: &mut bool,
) {
    let normalized = raw_name.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./").trim_start_matches('/');
    if trimmed.is_empty() {
        return;
    }

    if sample_entries.len() < MAX_SAMPLE_ENTRIES {
        sample_entries.push(truncate_chars(trimmed, 200).0);
    }

    let mut segs = trimmed.split('/').filter(|s| !s.is_empty());
    if let Some(first) = segs.next() {
        if is_dir || trimmed.contains('/') {
            top_dirs.insert(first.to_string());
        }
        if first == ".git" {
            *has_code_markers = true;
        }
    }

    let file_name = trimmed
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let lower_name = file_name.to_ascii_lowercase();

    if matches!(
        lower_name.as_str(),
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "go.mod"
            | "pom.xml"
            | "cmakelists.txt"
            | "makefile"
            | "composer.json"
            | "gemfile"
    ) || lower_name.ends_with(".sln")
        || lower_name.ends_with(".csproj")
    {
        *has_code_markers = true;
    }

    if matches!(
        lower_name.as_str(),
        "setup.exe" | "install.exe" | "installer.exe" | "autorun.inf"
    ) || lower_name.ends_with(".msi")
        || lower_name.ends_with(".msix")
        || lower_name.ends_with(".deb")
        || lower_name.ends_with(".rpm")
        || lower_name.ends_with(".appimage")
    {
        *has_installer_markers = true;
    }

    if !is_dir && !trimmed.ends_with('/') {
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 16)
            .unwrap_or_else(|| "(none)".to_string());
        *ext_hist.entry(ext).or_insert(0) += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::io::Write;

    #[test]
    fn reads_real_7z_and_zstd_tar_manifests() {
        // bsdtar archives of sample.txt containing "A simple manifest fixture."
        for (format, fixture) in [
            (
                "7z",
                "N3q8ryccAAM8bRVBJQAAAAAAAABsAAAAAAAAAHdF/j0AIIgKZpObAS8izOSacVg8IqF2LG3DEkMR2CM55l2///+yngAAAQQGAAEJJQAHCwEAASMDAQEFXQAAgAAMGgAICgFSeLpgAAAFAREXAHMAYQBtAHAAbABlAC4AdAB4AHQAAAAUCgEAMYf3yQWL3QESCgEA11/3yQWL3QETCgEAMYf3yQWL3QEVBgEAIIC2gQAA",
            ),
            (
                "tar.zst",
                "KLUv/QRYXQMAEgURFpC1bQAm/w/iZw3/lze00FOTHI3dGhkkC2MPJXg1BRVIyzkQS6kBvhVp1bitYLm7UXDwDro552L+34yI/22PJTkQK2kNACiBHwiAAgacE0BGkIJRSIc1OfgNkgEHLoqZZgUtuI5NwAubevhD",
            ),
        ] {
            let mut file = tempfile::tempfile().unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(fixture)
                .unwrap();
            file.write_all(&bytes).unwrap();
            let result = extract_archive(
                &mut file,
                bytes.len() as u64,
                format,
                &ExtractOptions::default(),
            )
            .unwrap();
            assert_eq!(result.archive.sample_entries, ["sample.txt"]);
            assert_eq!(result.archive.total_uncompressed_bytes, 26);
        }
    }
}

#[derive(Debug)]
pub struct ArchiveExtraction {
    pub text: String,
    pub text_truncated: bool,
    pub partial_extraction: bool,
    pub archive: ArchiveMeta,
}
