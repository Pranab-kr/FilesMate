use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Core-only test runs can start without a worker or with one from an older build.
/// Let Cargo check its dependency graph once per test executable.
pub fn real_worker_binary() -> PathBuf {
    static WORKER: OnceLock<PathBuf> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let test = std::env::current_exe().expect("test path");
            let profile = test
                .ancestors()
                .find(|dir| {
                    matches!(
                        dir.file_name().and_then(|s| s.to_str()),
                        Some("debug" | "release")
                    )
                })
                .expect("Cargo build directory");
            let mut build = Command::new(env!("CARGO"));
            build.current_dir(env!("CARGO_MANIFEST_DIR")).args([
                "build",
                "--locked",
                "-p",
                "filesmate-worker",
            ]);
            if profile.ends_with("release") {
                build.arg("--release");
            }
            assert!(build.status().expect("build worker").success());
            let bin = profile.join(format!("filesmate-worker{}", std::env::consts::EXE_SUFFIX));
            assert!(bin.is_file(), "missing worker at {}", bin.display());
            bin
        })
        .clone()
}
