#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(windows)]
mod windows;
use crate::AppState;
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Emitter, Manager, Runtime};

const ACTIONS: [(&str, &str); 3] = [
    ("organize", "Organize with FilesMate"),
    ("smart-rename", "Smart Rename"),
    ("ask", "Ask FilesMate"),
];

#[derive(Serialize)]
pub struct Request {
    action: String,
    paths: Vec<PathBuf>,
}
fn parse(args: Vec<String>) -> Option<Request> {
    let mut args = args.into_iter().skip(1);
    let flag = args.next()?;
    let action = flag.strip_prefix("--")?;
    let paths: Vec<_> = args.map(PathBuf::from).collect();
    if !ACTIONS.iter().any(|(key, _)| *key == action)
        || !(1..=1000).contains(&paths.len())
        || paths.iter().any(|p| {
            !p.is_absolute() || p.components().any(|c| c == std::path::Component::ParentDir)
        })
    {
        return None;
    }
    Some(Request {
        action: action.to_owned(),
        paths,
    })
}
pub fn enqueue<R: Runtime>(app: &AppHandle<R>, args: Vec<String>) {
    if let Some(request) = parse(args)
        && let Some(state) = app.try_state::<AppState>()
    {
        state.shell.lock().unwrap().push(request);
        let _ = app.emit_to("main", "shell:pending", ());
    }
}
pub fn configure(manager: &str, enabled: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        windows::configure(manager, enabled)
    }
    #[cfg(target_os = "linux")]
    {
        linux::configure(manager, enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_accepts_supported_preview_requests() {
        let root = std::env::temp_dir();
        let file = root.join("résumé (1).pdf");
        let args = |flag: &str| {
            vec![
                "app".into(),
                flag.into(),
                file.to_str().unwrap().into(),
                root.to_str().unwrap().into(),
            ]
        };
        assert_eq!(
            parse(args("--ask")).unwrap().paths,
            [file.clone(), root.clone()]
        );
        assert!(parse(args("--delete")).is_none());
        let mut mixed = args("--organize");
        mixed.push("../other".into());
        assert!(parse(mixed).is_none());
    }
}
