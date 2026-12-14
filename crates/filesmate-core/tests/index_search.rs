use filesmate_core::{
    domain::{AppError, FileCategory},
    extract::{ContentHash, ExtractionResult},
    index::{Embedder, IndexStore, SearchFilters, SearchMode},
};
fn doc(s: &str) -> ExtractionResult {
    ExtractionResult {
        text: s.into(),
        content_hash: ContentHash::FullBlake3 {
            hex: blake3::hash(s.as_bytes()).to_hex().to_string(),
        },
        ..Default::default()
    }
}
#[test]
fn ranked_search_incremental_update_and_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.db");
    let mut db = IndexStore::open(&path).unwrap();
    for i in 0..5000 {
        let s = if i == 4242 {
            "Café payment confirmation"
        } else {
            "ordinary memo"
        };
        db.put(
            &format!("notes/{i}.txt"),
            &doc(s),
            FileCategory::Document,
            "1",
            None,
        )
        .unwrap();
    }
    let r = db
        .search("cafe", SearchMode::Hybrid, &Default::default(), 10, None)
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert!(r.hits[0].snippet.contains("[Café]"));
    assert!(!r.semantic_available);
    println!("5000 docs, keyword search {}ms", r.took_ms);
    assert!(r.took_ms < 50);
    let s = "updated";
    db.put("notes/4242.txt", &doc(s), FileCategory::Document, "1", None)
        .unwrap();
    assert!(
        db.is_current("notes/4242.txt", doc(s).content_hash.hex(), "1")
            .unwrap()
    );
    assert!(
        db.search("cafe", SearchMode::Semantic, &Default::default(), 10, None)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(
        db.search(
            "4242.txt",
            SearchMode::Keyword,
            &Default::default(),
            10,
            None
        )
        .unwrap()
        .hits[0]
            .item_id,
        r.hits[0].item_id
    );
    assert!(
        db.search(
            "updated",
            SearchMode::Keyword,
            &SearchFilters {
                scope_paths: vec!["note".into()],
                ..Default::default()
            },
            10,
            None
        )
        .unwrap()
        .hits
        .is_empty()
    );
    drop(db);
    std::fs::remove_file(&path).unwrap();
    assert!(
        IndexStore::open(&path)
            .unwrap()
            .search("updated", SearchMode::Hybrid, &Default::default(), 10, None)
            .unwrap()
            .hits
            .is_empty()
    );
}
struct Mock;
impl Embedder for Mock {
    fn model(&self) -> &str {
        "test"
    }
    fn encode(&mut self, text: &str, _: bool) -> Result<Vec<f32>, AppError> {
        let mut v = vec![0.; 384];
        if text.contains("bad") {
            return Ok(v);
        }
        v[usize::from(text.contains("airplane") || text.contains("flight"))] = 1.;
        Ok(v)
    }
}
fn semantic(e: &mut dyn Embedder) {
    let d = tempfile::tempdir().unwrap();
    let mut db = IndexStore::open(&d.path().join("index.db")).unwrap();
    for (path, text) in [
        ("a.txt", "chocolate cookie recipe"),
        ("b.txt", "airplane boarding pass to Berlin"),
    ] {
        db.put(path, &doc(text), FileCategory::Document, "2", Some(e))
            .unwrap();
    }
    let query = "flight reservation";
    let r = db
        .search(query, SearchMode::Keyword, &Default::default(), 5, None)
        .unwrap();
    assert!(r.hits.is_empty());
    let r = db
        .search(query, SearchMode::Hybrid, &Default::default(), 5, Some(e))
        .unwrap();
    assert!(r.semantic_available);
    assert_eq!(r.hits[0].path, "b.txt");
    assert!(
        db.put(
            "b.txt",
            &doc("bad"),
            FileCategory::Document,
            "2",
            Some(&mut Mock)
        )
        .is_err()
    );
    db.put(
        "b.txt",
        &doc("different"),
        FileCategory::Document,
        "3",
        None,
    )
    .unwrap();
    let r = db
        .search(query, SearchMode::Semantic, &Default::default(), 5, Some(e))
        .unwrap();
    assert_eq!(r.hits.len(), 1);
    assert_eq!(r.hits[0].path, "a.txt");
}
#[test]
fn transactional_vector_replacement() {
    semantic(&mut Mock)
}
#[cfg(feature = "onnx")]
#[path = "common/model.rs"]
mod model;
#[cfg(feature = "onnx")]
#[test]
#[ignore = "requires local pinned BGE artifacts"]
fn real_embeddings() {
    let temp = tempfile::tempdir().unwrap();
    let paths = model::paths(temp.path(), filesmate_core::ai::packs::BGE);
    semantic(&mut filesmate_core::ai::tier2::embedder::OnnxEmbedder::open(&paths).unwrap());
}

#[test]
fn snippets_keep_page_numbers_and_unicode_offsets_with_filters() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = IndexStore::open(&dir.path().join("index.db")).unwrap();
    let mut ex = doc("Caf\u{e9}\n\nTravel expenses");
    ex.mtime_ns = 42;
    ex.metadata.insert("page_offset_0".into(), "1".into());
    ex.metadata.insert("page_offset_6".into(), "5".into());
    db.put("scan.pdf", &ex, FileCategory::Receipt, "1", None)
        .unwrap();
    let mut filters = SearchFilters {
        scope_paths: vec!["scan.pdf".into()],
        category: Some(FileCategory::Receipt),
        extension: Some(".PDF".into()),
        modified_after_ns: Some(40),
        ..Default::default()
    };
    let search = |filters: &SearchFilters| {
        db.search("travel", SearchMode::Hybrid, filters, 10, None)
            .unwrap()
            .hits
    };
    let hits = search(&filters);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].page_number, Some(5));
    assert_eq!(hits[0].char_offset, 6);
    filters.modified_before_ns = Some(41);
    assert!(search(&filters).is_empty());
}
