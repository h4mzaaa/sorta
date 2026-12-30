//! The Tauri 2 UI process (`sorta.exe --ui`).
//!
//! The UI is the approved plain HTML/CSS/JS app in `ui/`, embedded in the
//! executable from `tauri.conf.json` (`frontendDist: "ui"`). It is started on
//! demand by the agent and is a separate process from it, so closing the
//! window frees the WebView2 and GPU memory while the agent keeps running in
//! the tray.
//!
//! # Boundaries
//!
//! * The webview has no filesystem, shell, HTTP or dialog plugins. Its
//!   capability file grants only the core event bridge
//!   (`capabilities/default.json`).
//! * Every user action goes through the commands in [`commands`], which
//!   forward a typed request to the agent over the per-user named pipe
//!   ([`bridge`]). The webview never reads or writes user files,
//!   `config.toml`, `state.toml` or `journal.jsonl`.
//! * Only the commands registered below are callable from the page.
//!
//! # Single instance and focus
//!
//! `main.rs` acquires the UI mutex before calling [`run`]. A second
//! `sorta.exe --ui` launch fails to acquire the mutex, signals the running
//! window's focus event and exits. Inside this process a small listener thread
//! waits on that event and brings the window to the front; the page is also
//! told through the [`FOCUS_EVENT`] event so it can refresh its snapshot.

pub mod bridge;
mod commands;

use std::thread;

use tauri::{Emitter, Manager, WebviewWindow};

use crate::agent::{InstanceGuard, UiFocusEvent};

/// Tauri event emitted to the webview when the window is asked to come to the
/// front (a second launch or the tray's Open item). The page refreshes its
/// snapshot when it receives it.
pub const FOCUS_EVENT: &str = "sorta://focus";

/// Win32 `INFINITE` timeout for the focus listener.
const INFINITE_WAIT_MS: u32 = 0xFFFF_FFFF;

/// Build and run the Sorta window until it is closed; returns the process
/// exit code. `instance` is the UI single-instance guard and stays alive for
/// as long as the window is open.
pub fn run(instance: InstanceGuard, focus_event: UiFocusEvent) -> i32 {
    let builder = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            commands::ui_info,
            commands::agent_request,
            commands::pick_folder,
            commands::pick_rules_file,
            commands::pick_profile_picture,
            commands::open_source_code,
            commands::quit_app,
        ])
        .setup(move |app| {
            match app.get_webview_window("main") {
                Some(window) => spawn_focus_listener(window, focus_event),
                None => eprintln!(
                    "Sorta: the main window was not created; focus requests are unavailable"
                ),
            }
            Ok(())
        });

    let context = tauri::generate_context!();
    let app = match builder.build(context) {
        Ok(app) => app,
        Err(err) => {
            eprintln!("Sorta: could not create the Sorta window: {err}");
            return 1;
        }
    };
    let exit_code = app.run_return(|_handle, _event| {});
    // Keep the single-instance guard alive until the event loop has ended.
    drop(instance);
    exit_code
}

/// Wait for focus requests on a dedicated thread and bring the window to the
/// front each time one arrives.
fn spawn_focus_listener(window: WebviewWindow, focus_event: UiFocusEvent) {
    let spawned = thread::Builder::new()
        .name("sorta-ui-focus".to_string())
        .spawn(move || loop {
            match focus_event.wait(INFINITE_WAIT_MS) {
                Ok(true) => show_and_notify(&window),
                Ok(false) => {}
                Err(err) => {
                    eprintln!("Sorta: the focus listener stopped: {err}");
                    break;
                }
            }
        });
    if let Err(err) = spawned {
        eprintln!("Sorta: could not start the focus listener: {err}");
    }
}

/// Restore (if minimized), show and focus the main window, then tell the page
/// so it can refresh its snapshot.
fn show_and_notify(window: &WebviewWindow) {
    if let Err(err) = window
        .unminimize()
        .and_then(|_| window.show())
        .and_then(|_| window.set_focus())
    {
        eprintln!("Sorta: could not bring the window to the front: {err}");
    }
    if let Err(err) = window.emit(FOCUS_EVENT, ()) {
        eprintln!("Sorta: could not notify the window about the focus request: {err}");
    }
}
