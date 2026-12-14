mod common;
#[path = "common/worker.rs"]
mod worker;
use common::TestSandbox;
use filesmate_core::{
    FilesMateCore,
    domain::FileCategory,
    extract::{ExtractionResult, WorkerPool},
    index::IndexStore,
    insights::{cleanup, spending, tax_export},
};
use filesmate_worker_api::ContentHash;
use std::{fs, io::Read};

#[test]
fn grouped_amounts_are_not_truncated_at_a_separator() {
    let s = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let mut db = IndexStore::open(&s.app_paths.index_db_path()).unwrap();
    for (i, amount) in ["$1,234,567.89", "INR 12,34,567.89", "12,34,567.89 INR"]
        .iter()
        .enumerate()
    {
        let path = s.downloads.join(format!("receipt{i}.txt"));
        let text = format!("Receipt\nTotal: {amount}");
        fs::write(&path, &text).unwrap();
        db.put(
            path.to_str().unwrap(),
            &ExtractionResult {
                text,
                ..Default::default()
            },
            FileCategory::Receipt,
            "v1",
            None,
        )
        .unwrap();
    }
    let report = spending::report(&core, &Default::default()).unwrap();
    assert_eq!(report.receipt_count, 3);
    for bucket in report.by_currency {
        for receipt in bucket.receipts {
            assert_eq!(receipt.amount, "1234567.89", "{}", receipt.source_path);
        }
    }
}

#[test]
fn ungrouped_symbol_amount_keeps_all_digits() {
    let s = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let mut db = IndexStore::open(&s.app_paths.index_db_path()).unwrap();
    let file = s.downloads.join("invoice.txt");
    let text = "Invoice\nTotal: ₹12345.67\nGST: ₹345.67";
    fs::write(&file, text).unwrap();
    db.put(
        file.to_str().unwrap(),
        &ExtractionResult {
            text: text.into(),
            ..Default::default()
        },
        FileCategory::Invoice,
        "v1",
        None,
    )
    .unwrap();
    let report = spending::report(&core, &Default::default()).unwrap();
    assert_eq!(report.by_currency[0].total, "12345.67");
    assert_eq!(report.by_currency[0].receipts[0].tax_amount, "345.67");
}

#[test]
fn separate_currencies_and_verify_archived_sources() {
    let s = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let mut db = IndexStore::open(&s.app_paths.index_db_path()).unwrap();
    for (n, amount) in ["USD 0.10", "USD 0.20", "EUR 12.00", "INR 1,000.50"]
        .iter()
        .enumerate()
    {
        let path = s.downloads.join(format!("bill,{n}.txt"));
        let text =
            format!("Receipt\nVendor: Café\n2025-05-06\nSubtotal: USD 1.00\nTotal: {amount}");
        fs::write(&path, &text).unwrap();
        let ex = ExtractionResult {
            content_hash: ContentHash::FullBlake3 {
                hex: common::blake3_hex(text.as_bytes()),
            },
            text,
            ..Default::default()
        };
        db.put(
            path.to_str().unwrap(),
            &ex,
            FileCategory::Receipt,
            "v1",
            None,
        )
        .unwrap();
    }
    let report = spending::report(&core, &Default::default()).unwrap();
    assert_eq!(report.receipt_count, 4);
    assert_eq!(
        report
            .by_currency
            .iter()
            .map(|b| (&*b.currency, &*b.total))
            .collect::<Vec<_>>(),
        [("EUR", "12.00"), ("INR", "1000.50"), ("USD", "0.30")]
    );
    assert_eq!(report.by_currency[2].months["2025-05"], "0.30");
    assert_eq!(report.by_currency[2].vendors["Café"], "0.30");
    assert_eq!(
        spending::report(
            &core,
            &spending::Filter {
                from: Some("2025-05-07".parse().unwrap()),
                ..Default::default()
            }
        )
        .unwrap()
        .receipt_count,
        0
    );
    let csv = s.desktop.join("receipts.csv");
    tax_export::export(&core, &report, &csv, false, true).unwrap();
    let bytes = fs::read(&csv).unwrap();
    assert!(bytes.starts_with(b"\xef\xbb\xbf"));
    let rows = csv::Reader::from_reader(&bytes[..])
        .records()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().any(|r| r[7].ends_with("bill,0.txt")));
    assert!(tax_export::export(&core, &report, &csv, false, false).is_err());
    let zip = s.desktop.join("tax.zip");
    tax_export::export(&core, &report, &zip, true, false).unwrap();
    let mut archive = zip::ZipArchive::new(fs::File::open(zip).unwrap()).unwrap();
    assert_eq!(archive.len(), 6);
    assert!(archive.by_name("summary.csv").is_ok());
    let manifest: serde_json::Value =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    for row in manifest["files"].as_array().unwrap() {
        let mut data = vec![];
        archive
            .by_name(row["entry"].as_str().unwrap())
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, fs::read(row["sourcePath"].as_str().unwrap()).unwrap());
    }
    fs::write(s.downloads.join("bill,1.txt"), "changed").unwrap();
    let stale = s.desktop.join("stale.zip");
    assert!(tax_export::export(&core, &report, &stale, true, false).is_err());
    assert!(!stale.exists());
}

#[tokio::test]
async fn cleanup_scans_without_mutating_and_rejects_stale_selections() {
    let s = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let pool =
        WorkerPool::new(worker::real_worker_binary(), s.root.join("quarantine.json")).unwrap();
    for name in [
        "first.txt",
        "second.txt",
        "app.MSI",
        "app.AppImage",
        "big.bin",
    ] {
        fs::write(
            s.downloads.join(name),
            if name.ends_with("txt") { "same" } else { name },
        )
        .unwrap();
    }
    let nested = s.downloads.join("Nested");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("third.txt"), "same").unwrap();
    let scan = cleanup::scan(&core, &pool, std::slice::from_ref(&s.downloads), 0, 1)
        .await
        .unwrap();
    assert_eq!(
        scan.groups
            .iter()
            .filter(|g| g.kind == "installer")
            .flat_map(|g| &g.items)
            .count(),
        2
    );
    assert!(scan.groups.iter().any(|g| g.kind == "large"));
    let group = scan.groups.iter().find(|g| g.kind == "duplicates").unwrap();
    let paths = group
        .items
        .iter()
        .map(|i| i.path.clone())
        .collect::<Vec<_>>();
    assert!(scan.organize(&core, &paths).is_err());
    let selected = [s.downloads.join("second.txt"), nested.join("third.txt")];
    let result = scan.organize(&core, &selected).unwrap();
    assert!(s.downloads.join("Duplicates/second.txt").exists());
    assert!(s.downloads.join("Duplicates/third.txt").exists());
    core.journal()
        .undo_batch(result.batch.batch_id, Default::default())
        .unwrap();
    assert!(selected.iter().all(|path| path.exists()));
    fs::write(&selected[1], "edited").unwrap();
    assert!(scan.trash(&core, &selected[1..], false).is_err());
    assert_eq!(
        scan.trash(&core, &selected[1..], true)
            .unwrap()
            .trashed_count,
        0
    );
    assert_eq!(fs::read(&selected[1]).unwrap(), b"edited");
    assert!(core.journal().list_trash_audit(10, 0).unwrap().is_empty());
}

#[tokio::test]
#[ignore = "sends a newly generated test fixture to the actual OS Trash"]
async fn explicit_trash_audits_only_the_confirmed_fixture() {
    let s = TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let pool =
        WorkerPool::new(worker::real_worker_binary(), s.root.join("quarantine.json")).unwrap();
    let nested = s.downloads.join("Nested");
    fs::create_dir(&nested).unwrap();
    let file = nested.join("FilesMate-disposable-test-fixture.txt");
    fs::write(&file, "FilesMate OS Trash verification").unwrap();
    let scan = cleanup::scan(&core, &pool, std::slice::from_ref(&s.downloads), 0, 1)
        .await
        .unwrap();
    let result = scan
        .trash(&core, std::slice::from_ref(&file), true)
        .unwrap();
    assert_eq!(result.trashed_count, 1, "{:?}", result.failed);
    assert!(!file.exists());
    let audit = core.journal().list_trash_audit(10, 0).unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].original_path, file.to_str().unwrap());
    assert!(core.journal().history_for_path(&file).unwrap().is_empty());
}
