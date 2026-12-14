use filesmate_core::{
    ai::tier3::whisper,
    domain::FileCategory,
    extract::ExtractionResult,
    index::{IndexStore, SearchMode},
};
#[path = "common/model.rs"]
mod model;
#[path = "common/worker.rs"]
mod worker;

#[tokio::test]
#[ignore = "requires a pinned whisper-cli, English pack and a local speech fixture"]
async fn live_whisper_indexes_spoken_phrase() {
    use filesmate_core::{ai::tier3, extract::WorkerPool};
    let dir = tempfile::tempdir().unwrap();
    let mut paths = model::paths(dir.path(), tier3::SPEECH);
    paths.cache_dir = dir.path().to_owned();
    let pool = WorkerPool::new(
        worker::real_worker_binary(),
        dir.path().join("quarantine.json"),
    )
    .unwrap();
    let file = std::path::PathBuf::from(std::env::var_os("FILESMATE_TEST_AUDIO").unwrap());
    let phrase = std::env::var("FILESMATE_TEST_PHRASE").unwrap();
    let ex = pool.extract(&file).await.unwrap();
    let lines = whisper::Whisper::open(&paths)
        .unwrap()
        .transcribe(&paths, &pool, &file, ex.content_hash.hex())
        .await
        .unwrap();
    let mut db = IndexStore::open(&dir.path().join("index.db")).unwrap();
    db.put_transcript(
        file.to_str().unwrap(),
        &ex,
        FileCategory::Audio,
        "speech",
        None,
        &lines,
    )
    .unwrap();
    let result = db
        .search(&phrase, SearchMode::Keyword, &Default::default(), 5, None)
        .unwrap();
    assert!(
        result
            .hits
            .iter()
            .any(|h| h.start_ms.is_some() && h.end_ms > h.start_ms)
    );
}

#[test]
fn transcripts_remain_searchable_with_exact_times() {
    let segments=whisper::parse(br#"{"transcription":[{"offsets":{"from":2500,"to":6200},"text":"Critical update tonight"}]}"#).unwrap();
    let mut db = IndexStore::open(std::path::Path::new(":memory:")).unwrap();
    db.put_transcript(
        "call.mp3",
        &ExtractionResult::default(),
        FileCategory::Other,
        "v1",
        None,
        &segments,
    )
    .unwrap();
    let hits = db
        .search("tonight", SearchMode::Keyword, &Default::default(), 1, None)
        .unwrap()
        .hits;
    assert_eq!(hits[0].start_ms, Some(2500));
    assert_eq!(hits[0].end_ms, Some(6200));
    assert!(
        whisper::parse(br#"{"transcription":[{"offsets":{"from":300,"to":200},"text":"bad"}]}"#)
            .is_err()
    );
}
