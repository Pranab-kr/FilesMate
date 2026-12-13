fn main() {
    let app_manifest = tauri_build::AppManifest::new().commands(&[
        "app_ping",
        "check_path_safety",
        "list_history_batches",
    ]);

    let attributes = tauri_build::Attributes::new().app_manifest(app_manifest);
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("failed to run tauri-build with explicit AppManifest commands: {error:#}");
    }
}
