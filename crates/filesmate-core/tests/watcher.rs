mod common;
#[path = "common/worker.rs"]
mod worker;
use filesmate_core::{
    FilesMateCore,
    domain::{RoutingDecision, WatchMode},
    extract::WorkerPool,
    pipeline::propose_settled,
    watcher::{FolderWatcher, WatchedFolder},
};
use std::{
    fs,
    thread::sleep,
    time::{Duration, Instant},
};

#[tokio::test]
async fn native_download_settles_once_and_queue_only_overrides_rule() {
    let s = common::TestSandbox::new();
    let core = FilesMateCore::open_with_safety(s.app_paths.clone(), s.safety.clone()).unwrap();
    let worker =
        WorkerPool::new(worker::real_worker_binary(), core.paths().quarantine_path()).unwrap();
    core.rules().upsert_rule(serde_json::from_value(serde_json::json!({
 "name":"PDFs","conditions":{"extIn":["pdf"]},"action":{"targetFolderTemplate":"Docs","autoApply":true}
 })).unwrap()).unwrap();
    let mut watch = FolderWatcher::start(
        &s.safety,
        WatchedFolder::new(s.downloads.clone(), WatchMode::QueueOnly),
    )
    .unwrap();
    let partial = s.downloads.join("report.pdf.crdownload");
    let file = s.downloads.join("report.pdf");
    let bytes = filesmate_core::config::practice::build_minimal_pdf("Report", &["Sample report"]);
    fs::write(&partial, &bytes[..32]).unwrap();
    sleep(Duration::from_millis(100));
    assert!(watch.poll(false).unwrap().is_none());
    fs::write(&partial, &bytes).unwrap();
    fs::write(s.downloads.join("~$lock.docx"), b"lock").unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(2200) {
        assert!(watch.poll(false).unwrap().is_none());
        sleep(Duration::from_millis(60));
    }
    fs::rename(&partial, &file).unwrap();
    let start = Instant::now();
    loop {
        if let Some((path, _)) = watch.poll(false).unwrap() {
            assert_eq!(path, file);
            assert!(start.elapsed() >= Duration::from_secs(2));
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        sleep(Duration::from_millis(60));
    }
    let p = propose_settled(&core, &worker, &file, WatchMode::QueueOnly)
        .await
        .unwrap();
    assert!(p.rule_id.is_some());
    assert_eq!(p.routing_decision, RoutingDecision::HoldForReview);
    let auto = propose_settled(&core, &worker, &file, WatchMode::AutoApplyHighConfidence)
        .await
        .unwrap();
    assert!(
        WatchedFolder::new(s.downloads.clone(), WatchMode::AutoApplyHighConfidence)
            .can_apply(&auto),
        "{auto:?}"
    );
    assert!(!watch.folder().can_apply(&auto));
    assert!(watch.poll(false).unwrap().is_none());
    sleep(Duration::from_millis(2100));
    assert!(watch.poll(false).unwrap().is_none());
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[test]
fn pause_both_scopes_and_suppress_undo() {
    let s = common::TestSandbox::new();
    let mut config = WatchedFolder::new(s.downloads.clone(), WatchMode::QueueOnly);
    config.settle_ms = 1000;
    let mut watch = FolderWatcher::start(&s.safety, config).unwrap();
    let file = s.downloads.join("new.txt");
    fs::write(&file, b"one").unwrap();
    for _ in 0..5 {
        sleep(Duration::from_millis(50));
        assert!(watch.poll(true).unwrap().is_none());
    }
    watch.set_paused(true);
    for _ in 0..5 {
        sleep(Duration::from_millis(50));
        assert!(watch.poll(false).unwrap().is_none());
    }
    watch.set_paused(false);
    assert!(watch.poll(false).unwrap().is_none());
    fs::write(&file, b"longer").unwrap();
    let start = Instant::now();
    while watch.poll(false).unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(4));
        sleep(Duration::from_millis(25));
    }
    assert!(start.elapsed() >= Duration::from_millis(1000));
    fs::write(&file, b"restored").unwrap();
    watch.remember(&file);
    for _ in 0..24 {
        sleep(Duration::from_millis(50));
        assert!(watch.poll(false).unwrap().is_none());
    }
    drop(watch);
    fs::remove_file(file).unwrap();
    fs::remove_dir(&s.downloads).unwrap();
}

#[test]
fn empty_files_wait_then_require_review() {
    let s = common::TestSandbox::new();
    let mut config = WatchedFolder::new(s.downloads.clone(), WatchMode::AutoApplyHighConfidence);
    config.settle_ms = 1000;
    let mut watcher = FolderWatcher::start(&s.safety, config).unwrap();
    let path = s.downloads.join("empty.txt");
    fs::write(&path, []).unwrap();
    for _ in 0..24 {
        sleep(Duration::from_millis(50));
        assert!(watcher.poll(false).unwrap().is_none());
    }
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(65))
        .unwrap();
    let start = Instant::now();
    while watcher.poll(false).unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(4));
        sleep(Duration::from_millis(80));
    }
}

#[cfg(windows)]
#[test]
fn open_writer_defers_extraction_even_if_size_does_not_change() {
    let s = common::TestSandbox::new();
    let mut config = WatchedFolder::new(s.downloads.clone(), WatchMode::QueueOnly);
    config.settle_ms = 1000;
    let mut watcher = FolderWatcher::start(&s.safety, config).unwrap();
    let path = s.downloads.join("writing.txt");
    let mut file = fs::File::create(&path).unwrap();
    std::io::Write::write_all(&mut file, b"not done").unwrap();
    for _ in 0..25 {
        sleep(Duration::from_millis(50));
        assert!(watcher.poll(false).unwrap().is_none());
    }
    drop(file);
    let start = Instant::now();
    while watcher.poll(false).unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(5));
        sleep(Duration::from_millis(80));
    }
    assert!(start.elapsed() >= Duration::from_secs(1));
}
