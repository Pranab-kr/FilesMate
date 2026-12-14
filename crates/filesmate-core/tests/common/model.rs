use filesmate_core::{ai::packs, config::AppPaths};

/// Real-model tests use a preinstalled pack unless explicitly asked to download
/// a verified copy to the test's temporary directory. Never touch the user's app data.
pub fn paths(temp: &std::path::Path, id: &str) -> AppPaths {
    if let Some(root) = std::env::var_os("FILESMATE_TEST_MODELS") {
        return AppPaths::from_override_root(root);
    }
    assert_eq!(
        std::env::var("FILESMATE_TEST_DOWNLOAD").as_deref(),
        Ok("1"),
        "set FILESMATE_TEST_MODELS to a test root or opt in with FILESMATE_TEST_DOWNLOAD=1"
    );
    let paths = AppPaths::from_override_root(temp);
    paths.ensure_dirs().unwrap();
    packs::download(
        &paths,
        id,
        &std::sync::atomic::AtomicBool::new(false),
        |_| {},
    )
    .unwrap();
    paths
}
