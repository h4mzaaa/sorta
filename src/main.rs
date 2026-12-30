//! Sorta - a lightweight, reliable Windows folder auto-organizer.
//!
//! One executable, two modes:
//!
//! * **Agent** (no arguments, the default): tray icon, folder watcher, weekly
//!   cleanup, all file operations and the Win32 message loop, with the UI
//!   served over the per-user named pipe ([`sorta::agent`]). Pure Rust: no
//!   WebView, no GPU context and no UI assets. A second agent launch focuses
//!   the running agent's window instead of starting a second copy.
//! * **UI** (`--ui`): the separate Tauri 2 window process ([`sorta::ui`]). It
//!   never touches user files or settings directly; it talks to the agent
//!   over IPC. A second UI launch asks the running window to come to the
//!   front, and closing the window frees the WebView while the agent keeps
//!   running in the tray.
//!
//! The local panic hook is installed before anything else so any later panic
//! is recorded first.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use sorta::agent;
use sorta::logging;

fn main() {
    // Local panic log first, so any later startup panic is recorded before abort.
    logging::install_panic_hook();

    let want_ui = std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_string_lossy() == "--ui");
    let code = if want_ui {
        run_ui_mode()
    } else {
        agent::run_agent()
    };
    std::process::exit(code);
}

/// The `--ui` process. Returns the process exit code.
fn run_ui_mode() -> i32 {
    match agent::acquire_ui_instance() {
        Ok(None) => {
            // Another UI window already owns the single-instance mutex: ask
            // it to show and focus itself, then exit.
            match agent::signal_ui_focus() {
                Ok(_) => 0,
                Err(err) => {
                    eprintln!("Sorta: could not signal the running Sorta window: {err}");
                    1
                }
            }
        }
        Ok(Some(instance)) => {
            // Become the UI process the agent can later signal. The focus
            // event lives until this process exits.
            match agent::create_ui_focus_event() {
                Ok(focus_event) => sorta::ui::run(instance, focus_event),
                Err(err) => {
                    eprintln!("Sorta: could not create the UI focus event: {err}");
                    1
                }
            }
        }
        Err(err) => {
            eprintln!("Sorta: could not check for another Sorta window: {err}");
            1
        }
    }
}
