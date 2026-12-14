use crate::{AppState, commands::workspace, events};
use filesmate_core::config::AppSettings;
use serde_json::Value;
use tauri::{
    AppHandle, Emitter, Manager, Runtime,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};
use tauri_plugin_notification::{Action, ActionType, NotificationExt};

struct Controls<R: Runtime> {
    queue: MenuItem<R>,
    pause: MenuItem<R>,
}

pub fn show<R: Runtime>(app: &AppHandle<R>, view: Option<&str>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if let Some(view) = view {
            let _ = app.emit_to("main", "desktop:navigate", view);
        }
    }
}

pub fn refresh<R: Runtime>(app: &AppHandle<R>, status: &Value) {
    if let Some(controls) = app.try_state::<Controls<R>>() {
        let _ = controls
            .queue
            .set_text(format!("Review Queue ({})", status["queueCount"]));
        let _ = controls.pause.set_text(if status["paused"] == true {
            "Resume Watcher"
        } else {
            "Pause Watcher"
        });
    }
}

pub fn notify<R: Runtime>(app: &AppHandle<R>, body: &str) {
    if app.try_state::<Notifications>().is_some() {
        let _ = app
            .notification()
            .builder()
            .title("FilesMate")
            .body(body)
            .show();
    }
}
struct Notifications;

pub fn watcher_notice<R: Runtime>(app: &AppHandle<R>, batch: &Value) {
    if app.try_state::<Notifications>().is_none() {
        return;
    }
    let builder = app.notification().builder().title("FilesMate");
    let notification = if batch.is_string() {
        builder
            .body("File organized. Open the ledger for details.")
            .action_type_id("organized")
            .extra("batchId", batch)
    } else {
        builder
            .body("A new file is ready for review.")
            .action_type_id("review")
    };
    let _ = notification.show();
}

fn notifications<R: Runtime>(app: &AppHandle<R>) {
    let queue = Action::builder("queue", "Open Queue").build();
    let pause = Action::builder("pause", "Pause Watcher").build();
    let undo = Action::builder("undo", "Undo Batch").build();
    let _ = app.notification().register_action_types(vec![
        ActionType::builder("review")
            .actions(vec![queue.clone(), pause.clone()])
            .build(),
        ActionType::builder("organized")
            .actions(vec![undo, queue, pause])
            .build(),
    ]);
    let app = app.clone();
    let handle = app.clone();
    let _ = app.notification().on_action(move |event| {
        let app = handle.clone();
        let batch = event
            .notification()
            .and_then(|n| n.extra().get("batchId"))
            .and_then(Value::as_str)
            .and_then(|id| id.parse().ok());
        match event.action_id() {
            "pause" => {
                tauri::async_runtime::spawn(async move {
                    if let Err(err) =
                        workspace::set_watcher_paused(app.clone(), app.state(), true, None).await
                    {
                        notify(&app, &err.message);
                    }
                });
            }
            "undo" => {
                show(&app, Some("ledger"));
                // A delayed notification must only ever target its own batch.
                if let Some(id) = batch {
                    tauri::async_runtime::spawn(async move {
                        match workspace::undo_batch(app.clone(), app.state(), id, None).await {
                            Ok(report) => {
                                let _ = app.emit_to("main", "desktop:undo", report);
                            }
                            Err(err) => notify(&app, &err.message),
                        }
                    });
                }
            }
            "tap" if batch.is_some() => show(&app, Some("ledger")),
            "tap" | "queue" => show(&app, Some("queue")),
            _ => {}
        }
    });
}

#[cfg(target_os = "linux")]
fn tray_host() -> bool {
    let Ok(bus) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(proxy) = zbus::blocking::fdo::DBusProxy::new(&bus) else {
        return false;
    };
    proxy
        .name_has_owner("org.kde.StatusNotifierWatcher".try_into().unwrap())
        .unwrap_or(false)
}

pub fn install<R: Runtime>(app: &AppHandle<R>) {
    app.manage(Notifications);
    notifications(app);
    #[cfg(windows)]
    if let Some(window) = app.get_webview_window("main") {
        use tauri::window::{Effect, EffectsBuilder};
        let _ = window.set_effects(
            EffectsBuilder::new()
                .effect(Effect::Mica)
                .effect(Effect::Acrylic)
                .build(),
        );
    }
    #[cfg(target_os = "linux")]
    if !tray_host() {
        return;
    }
    if let Err(error) = build(app) {
        tracing::warn!("Tray unavailable: {error}");
    }
}

fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let item = |id: &str, label: &str| MenuItem::with_id(app, id, label, true, None::<&str>);
    let open = item("open", "Open FilesMate")?;
    let queue = item("queue", "Review Queue")?;
    let pause = item("pause", "Pause Watcher")?;
    let undo = item("undo", "Undo Last Batch")?;
    let quit = item("quit", "Quit")?;
    let menu = Menu::with_items(app, &[&open, &queue, &pause, &undo, &quit])?;
    let mut builder = TrayIconBuilder::new().tooltip("FilesMate").menu(&menu);
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show(app, None),
            "queue" => show(app, Some("queue")),
            "pause" | "undo" => {
                let app = app.clone();
                let undo = event.id.as_ref() == "undo";
                tauri::async_runtime::spawn(async move {
                    let state = app.state::<AppState>();
                    if undo {
                        show(&app, Some("ledger"));
                        let core = state.core();
                        let latest = tokio::task::spawn_blocking(move || {
                            core.journal().list_history_batches(1, 0, None)
                        })
                        .await;
                        if let Ok(Ok((batches, _))) = latest
                            && let Some(last) = batches.first()
                            && last.undone_at.is_none()
                        {
                            match workspace::undo_batch(app.clone(), state, last.batch_id, None)
                                .await
                            {
                                Ok(report) => {
                                    let _ = app.emit_to("main", "desktop:undo", report);
                                }
                                Err(err) => notify(&app, &err.message),
                            }
                        } else {
                            notify(&app, "No recent batch to undo.");
                        }
                    } else {
                        let paused = state.workspace.lock().unwrap().config.paused;
                        if let Err(err) =
                            workspace::set_watcher_paused(app.clone(), state, !paused, None).await
                        {
                            notify(&app, &err.message);
                        }
                    }
                });
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    app.manage(Controls { queue, pause });
    events::changed(app);
    if let Some(window) = app.get_webview_window("main") {
        let main = window.clone();
        window.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && AppSettings::load_or_default(main.state::<AppState>().core.paths())
                    .is_ok_and(|s| s.minimize_to_tray)
                && main.hide().is_ok()
            {
                api.prevent_close();
            }
        });
    }
    Ok(())
}
