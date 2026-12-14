use super::search::blocking;
use crate::AppState;
use chrono::NaiveDate;
use filesmate_core::{
    domain::ApiError,
    insights::{
        spending::{self, Filter, Report},
        tax_export,
    },
};
use serde_json::{Value, json};
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub async fn get_spending_insights(
    state: State<'_, AppState>,
    from_date: Option<NaiveDate>,
    to_date: Option<NaiveDate>,
    folder_filter: Option<PathBuf>,
) -> Result<Report, ApiError> {
    let core = state.core();
    blocking(move || {
        spending::report(
            &core,
            &Filter {
                from: from_date,
                to: to_date,
                folder: folder_filter,
            },
        )
    })
    .await
}
#[tauri::command]
pub async fn pick_export_path(zip: bool) -> Option<PathBuf> {
    let (name, ext) = if zip {
        ("Tax Pack", "zip")
    } else {
        ("Receipts", "csv")
    };
    rfd::AsyncFileDialog::new()
        .set_file_name(format!("{name}.{ext}"))
        .add_filter(name, &[ext])
        .save_file()
        .await
        .map(|f| f.path().to_owned())
}
#[tauri::command]
pub async fn export_receipts_csv(
    state: State<'_, AppState>,
    destination_path: PathBuf,
    include_utf8_bom: Option<bool>,
    from_date: Option<NaiveDate>,
    to_date: Option<NaiveDate>,
    folder_filter: Option<PathBuf>,
) -> Result<Value, ApiError> {
    let core = state.core();
    blocking(move || {
        let report = spending::report(
            &core,
            &Filter {
                from: from_date,
                to: to_date,
                folder: folder_filter,
            },
        )?;
        tax_export::export(
            &core,
            &report,
            &destination_path,
            false,
            include_utf8_bom.unwrap_or_default(),
        )?;
        Ok(json!({"path":destination_path,"exportedRows":report.receipt_count}))
    })
    .await
}
#[tauri::command]
pub async fn export_tax_pack_zip(
    state: State<'_, AppState>,
    destination_path: PathBuf,
    from_date: Option<NaiveDate>,
    to_date: Option<NaiveDate>,
    folder_filter: Option<PathBuf>,
) -> Result<Value, ApiError> {
    let core = state.core();
    blocking(move || {
        let report = spending::report(
            &core,
            &Filter {
                from: from_date,
                to: to_date,
                folder: folder_filter,
            },
        )?;
        tax_export::export(&core, &report, &destination_path, true, false)?;
        Ok(json!({"zipPath":destination_path,"includedFiles":report.receipt_count}))
    })
    .await
}
