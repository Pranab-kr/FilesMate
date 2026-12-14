use super::spending::Report;
use crate::{
    FilesMateCore,
    domain::AppError,
    safety::{PinnedDir, RenameOutcome, reparse::delete_verified_staging_file},
};
use serde_json::json;
use std::{
    io::{Read, Write},
    path::Path,
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn invalid(e: impl std::fmt::Display) -> AppError {
    AppError::ValidationError(e.to_string())
}

fn csv(report: &Report, out: &mut impl Write, bom: bool) -> Result<(), AppError> {
    if bom {
        out.write_all(b"\xef\xbb\xbf")?;
    }
    let mut writer = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(out);
    writer
        .write_record([
            "date",
            "vendor",
            "category",
            "amount",
            "currency",
            "tax_amount",
            "invoice_number",
            "source_path",
        ])
        .map_err(invalid)?;
    for r in report.by_currency.iter().flat_map(|b| &b.receipts) {
        // Quoting alone doesn't stop spreadsheet programs evaluating formulas.
        writer
            .write_record(
                [
                    &r.date,
                    &r.vendor,
                    &r.category,
                    &r.amount,
                    &r.currency,
                    &r.tax_amount,
                    &r.invoice_number,
                    &r.source_path,
                ]
                .map(|s| {
                    if s.trim_start().starts_with(['=', '+', '-', '@']) {
                        format!("'{s}")
                    } else {
                        s.to_owned()
                    }
                }),
            )
            .map_err(invalid)?;
    }
    writer.flush()?;
    Ok(())
}

fn archive(core: &FilesMateCore, report: &Report, out: &mut std::fs::File) -> Result<(), AppError> {
    let mut zip = ZipWriter::new(out);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("summary.csv", options).map_err(invalid)?;
    csv(report, &mut zip, false)?;
    let mut files = Vec::new();
    let allow = core.safety().allow_hydrated_cloud_files();
    let mut buf = vec![0; 64 * 1024];
    for (i, r) in report
        .by_currency
        .iter()
        .flat_map(|b| &b.receipts)
        .enumerate()
    {
        let path = Path::new(&r.source_path);
        core.safety().ensure_allowed(path, None)?;
        let parent = PinnedDir::open_trusted_root(
            path.parent()
                .ok_or_else(|| invalid("Missing source folder"))?,
            allow,
        )?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| invalid("Invalid receipt name"))?;
        let mut source = parent.open_file_read_locked(name, allow)?;
        // Generate portable, unique entries. Preserve the original name in the manifest.
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.len() <= 12 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .unwrap_or("bin");
        let entry = format!("{}/{}/{:05}.{ext}", r.currency, r.category, i + 1);
        zip.start_file(&entry, options.large_file(true))
            .map_err(invalid)?;
        let mut hasher = blake3::Hasher::new();
        loop {
            let n = source.stream().read(&mut buf)?;
            if n == 0 {
                break;
            }
            zip.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
        }
        if hasher.finalize().to_hex().as_str() != r.digest
            || !parent.verify_child_file_identity(name, source.cached_identity())?
        {
            return Err(invalid(format!(
                "Reindex this changed or unverified receipt: {}",
                r.source_path
            )));
        }
        files.push(json!({"entry":entry,"sourcePath":r.source_path,"blake3":r.digest}));
    }
    zip.start_file("manifest.json", options).map_err(invalid)?;
    serde_json::to_writer_pretty(&mut zip, &json!({"files":files}))?;
    zip.finish().map_err(invalid)?;
    Ok(())
}

pub fn export(
    core: &FilesMateCore,
    report: &Report,
    destination: &Path,
    zip: bool,
    bom: bool,
) -> Result<(), AppError> {
    let extension = if zip { "zip" } else { "csv" };
    if report.receipt_count == 0
        || !destination.is_absolute()
        || !destination
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(extension))
    {
        return Err(invalid(format!(
            "Select receipts and a new .{extension} file."
        )));
    }
    let root = destination
        .parent()
        .ok_or_else(|| invalid("Missing destination folder"))?;
    let name = destination
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("Invalid export name"))?;
    core.safety()
        .ensure_destination_allowed(destination, root, None)?;
    let dir = PinnedDir::open_trusted_root(root, core.safety().allow_hydrated_cloud_files())?;
    let id = uuid::Uuid::now_v7().to_string();
    let tmp = format!(".filesmate-{id}.tmp");
    let mut stage = dir.create_staging_file(&tmp)?;
    let identity = stage.cached_identity().clone();
    let mut write = || -> Result<(), AppError> {
        if zip {
            archive(core, report, stage.stream())?;
        } else {
            csv(report, stage.stream(), bom)?;
        }
        stage.sync_all()?;
        match stage.rename_no_clobber_into(&dir, &tmp, &dir, name)? {
            RenameOutcome::Renamed => Ok(()),
            _ => Err(invalid(
                "Choose a new filename. Existing files are never replaced.",
            )),
        }
    };
    if let Err(err) = write() {
        delete_verified_staging_file(&dir, stage, &tmp, &identity, &id)?;
        return Err(err);
    }
    dir.fsync()?;
    Ok(())
}
