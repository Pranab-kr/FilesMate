mod common;
#[path = "common/model.rs"]
mod model;
#[path = "common/worker.rs"]
mod worker;

#[tokio::test]
#[ignore = "requires an isolated vision model and a disposable test image"]
async fn live_vision_name_is_review_only() {
    use filesmate_core::{
        FilesMateCore, ai::tier3, extract::WorkerPool, insights::rename, naming::CollisionTracker,
    };
    let sandbox = common::TestSandbox::new();
    let mut paths = sandbox.app_paths.clone();
    paths.models_dir = model::paths(&sandbox.root.join("app_data"), tier3::VISION).models_dir;
    let core = FilesMateCore::open_with_safety(paths, sandbox.safety.clone()).unwrap();
    let pool = WorkerPool::new(
        worker::real_worker_binary(),
        sandbox.root.join("quarantine.json"),
    )
    .unwrap();
    let vision = tier3::Vision::default();
    for (index, input) in
        std::env::split_paths(&std::env::var_os("FILESMATE_TEST_IMAGE").unwrap()).enumerate()
    {
        let image = sandbox
            .workspace
            .join(format!("sample-{index}"))
            .with_extension(input.extension().unwrap());
        std::fs::copy(&input, &image).unwrap();
        let mut preview = core
            .preview_rename(&pool, std::slice::from_ref(&image), "{original}.{ext}")
            .await
            .unwrap()
            .remove(0);
        let start = std::time::Instant::now();
        let result = rename::suggest(&core, &pool, &vision, &preview).await;
        eprintln!("{input:?}: {:?}", start.elapsed());
        result
            .unwrap()
            .apply(&mut preview, &mut CollisionTracker::new())
            .unwrap();
        eprintln!("Vision preview: {}", preview.proposed_dest_path);
        assert!(image.exists());
        assert_eq!(
            std::path::Path::new(&preview.proposed_dest_path).extension(),
            image.extension()
        );
        assert!(!std::path::Path::new(&preview.proposed_dest_path).exists());
        assert!(preview.decision_trace.pipeline_tiers_used.contains(&3));
    }
    vision.unload().await;
}
