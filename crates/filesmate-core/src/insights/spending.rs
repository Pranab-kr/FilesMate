//! Derived from the rebuildable index. Money never crosses a currency boundary.
use crate::{
    FilesMateCore,
    classify::{
        ClassificationInput, analyze_known_document, known_docs::parse_currency_amount_in_slice,
        rules::money,
    },
    domain::AppError,
    extract::ExtractionResult,
    index::IndexStore,
};
use chrono::NaiveDate;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub struct Filter {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
    pub folder: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub date: String,
    pub vendor: String,
    pub category: String,
    pub amount: String,
    pub currency: String,
    pub tax_amount: String,
    pub invoice_number: String,
    pub source_path: String,
    pub(crate) digest: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub currency: String,
    pub total: String,
    pub months: BTreeMap<String, String>,
    pub vendors: BTreeMap<String, String>,
    pub categories: BTreeMap<String, String>,
    pub receipts: Vec<Receipt>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub by_currency: Vec<Bucket>,
    pub receipt_count: usize,
    pub skipped: usize,
}

// The supported document currencies have 0 or 2 decimal places. Keep any
// extra fractional digit rather than silently rounding an extracted amount.
fn decimal(n: u128, code: &str) -> String {
    if !n.is_multiple_of(10) {
        format!("{}.{:03}", n / 1000, n % 1000)
    } else if matches!(code, "JPY" | "KRW") && n.is_multiple_of(1000) {
        (n / 1000).to_string()
    } else {
        format!("{}.{:02}", n / 1000, n % 1000 / 10)
    }
}

#[derive(Default)]
struct Totals {
    sum: u128,
    months: BTreeMap<String, u128>,
    vendors: BTreeMap<String, u128>,
    categories: BTreeMap<String, u128>,
    rows: Vec<Receipt>,
}
impl Totals {
    fn finish(self, currency: String) -> Bucket {
        let render = |values: BTreeMap<String, u128>| {
            values
                .into_iter()
                .map(|(k, n)| (k, decimal(n, &currency)))
                .collect()
        };
        Bucket {
            total: decimal(self.sum, &currency),
            months: render(self.months),
            vendors: render(self.vendors),
            categories: render(self.categories),
            currency,
            receipts: self.rows,
        }
    }
}

pub fn report(core: &FilesMateCore, filter: &Filter) -> Result<Report, AppError> {
    if matches!((filter.from,filter.to),(Some(a),Some(b)) if a>b) {
        return Err(AppError::ValidationError(
            "End date must follow start date.".into(),
        ));
    }
    if let Some(folder) = &filter.folder {
        crate::pipeline::validate_scan_root(core.safety(), folder)?;
    }
    let mut totals = BTreeMap::<String, Totals>::new();
    let mut skipped = 0;
    let mut receipt_count = 0;
    IndexStore::open(&core.paths().index_db_path())?.receipts(
        |source_path, category, text, digest| {
            let path = Path::new(&source_path);
            if filter.folder.as_ref().is_some_and(|f| !path.starts_with(f)) {
                return;
            }
            if core.safety().ensure_allowed(path, None).is_err() {
                skipped += 1;
                return;
            }
            let ex = ExtractionResult {
                text,
                ..Default::default()
            };
            let fields = analyze_known_document(&ClassificationInput::from_extraction(
                path, None, 0, None, &ex,
            ))
            .fields;
            let date = fields
                .document_date
                .and_then(|v| v.value.parse::<NaiveDate>().ok());
            if filter.from.is_some_and(|f| date.is_none_or(|d| d < f))
                || filter.to.is_some_and(|t| date.is_none_or(|d| d > t))
            {
                return;
            }
            let Some((iso, value)) = fields
                .amount_currency
                .as_ref()
                .and_then(|m| money(&m.value))
            else {
                skipped += 1;
                return;
            };
            let tax_amount = ex
                .text
                .lines()
                .find_map(|line| {
                    let label = line
                        .trim_start()
                        .split([' ', ':'])
                        .next()?
                        .to_ascii_lowercase();
                    if !matches!(label.as_str(), "tax" | "vat" | "gst") {
                        return None;
                    }
                    let (field, code) = parse_currency_amount_in_slice(line)?;
                    let (_, v) = money(&field.value)?;
                    (code == iso).then(|| decimal(v.into(), iso))
                })
                .unwrap_or_default();
            let vendor = fields
                .vendor_or_sender
                .map_or_else(|| "Unknown vendor".into(), |v| v.value);
            let month = date.map_or_else(|| "Undated".into(), |d| d.format("%Y-%m").to_string());
            let bucket = totals.entry(iso.to_owned()).or_default();
            let value = u128::from(value);
            bucket.sum += value;
            *bucket.months.entry(month).or_default() += value;
            *bucket.vendors.entry(vendor.clone()).or_default() += value;
            *bucket.categories.entry(category.clone()).or_default() += value;
            bucket.rows.push(Receipt {
                date: date.map(|d| d.to_string()).unwrap_or_default(),
                vendor,
                category,
                amount: decimal(value, iso),
                currency: iso.into(),
                tax_amount,
                invoice_number: fields.reference_id.map(|v| v.value).unwrap_or_default(),
                source_path,
                digest,
            });
            receipt_count += 1;
        },
    )?;
    Ok(Report {
        receipt_count,
        skipped,
        by_currency: totals.into_iter().map(|(code, t)| t.finish(code)).collect(),
    })
}
