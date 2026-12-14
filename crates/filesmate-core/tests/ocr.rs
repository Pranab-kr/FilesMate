#[path = "common/model.rs"]
mod model;
#[path = "common/worker.rs"]
mod worker;
use filesmate_core::{ai::tier2::rapid_ocr, extract::WorkerPool};

#[tokio::test]
#[ignore = "requires pinned local RapidOCR artifacts"]
async fn scanned_png_and_pdf_are_recognized_and_cached() {
    let tmp = tempfile::tempdir().unwrap();
    let mut paths = model::paths(tmp.path(), filesmate_core::ai::packs::OCR);
    paths.cache_dir = tmp.path().join("cache");
    let pool = WorkerPool::new(
        worker::real_worker_binary(),
        tmp.path().join("quarantine.json"),
    )
    .unwrap();
    for name in ["receipt.png", "receipt.pdf"] {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let ex = pool.extract(&file).await.unwrap();
        assert_eq!(rapid_ocr::pages(&ex), vec![0]);
        let hash = ex.content_hash.hex();
        let result = rapid_ocr::page(&paths, &pool, &file, hash, 0)
            .await
            .unwrap();
        println!("{name} {result:?}");
        assert!(result.full_text.to_uppercase().contains("RECEIPT"));
        assert!(result.full_text.contains("12.50"));
        let cached = rapid_ocr::page(&paths, &pool, &tmp.path().join("missing"), hash, 0)
            .await
            .unwrap();
        assert_eq!(result, cached);
    }
}
