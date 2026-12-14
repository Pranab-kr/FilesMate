#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--check-worker")) {
        if let Err(error) = filesmate_desktop_lib::sidecar::check_worker() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    filesmate_desktop_lib::run();
}
