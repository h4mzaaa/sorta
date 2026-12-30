//! Tauri commands: the only functions the webview can call through Tauri IPC.
//!
//! Each command either forwards a typed [`Request`] to the agent
//! ([`super::bridge`]) or performs a narrow, UI-process-only action: a native
//! file picker that only returns a path string, or opening the fixed official
//! source URL. No command here reads or writes user files, `config.toml`,
//! `state.toml` or the journal; the agent validates and executes every state
//! change.

use serde::Serialize;

use super::bridge::{self, UiError};
use crate::config::PRODUCT_NAME;
use crate::ipc::{Request, Response, PROTOCOL_VERSION};

/// Official public source repository. The only URL `open_source_code` opens.
pub const SOURCE_URL: &str = "https://github.com/h4mzaaa/sorta";

/// File name suggested by the rules export dialog.
const DEFAULT_RULES_FILE_NAME: &str = "sorta-rules.toml";

/// Fixed metadata the webview reads once at boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UiInfo {
    /// Agent/UI protocol version this process was built for.
    pub protocol_version: u32,
    /// Installed Sorta version (`CARGO_PKG_VERSION`).
    pub version: String,
    /// Product name shared with the agent, tray and installer.
    pub product_name: String,
    /// Official source repository (shown on the About page).
    pub source_url: String,
}

/// Return the fixed metadata the webview needs before its first request.
#[tauri::command]
pub fn ui_info() -> UiInfo {
    UiInfo {
        protocol_version: PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").to_string(),
        product_name: PRODUCT_NAME.to_string(),
        source_url: SOURCE_URL.to_string(),
    }
}

/// Forward one typed [`Request`] to the agent over the per-user named pipe.
/// Runs on Tauri's blocking pool so a slow agent never stalls the event loop.
#[tauri::command]
pub async fn agent_request(request: Request) -> Result<Response, UiError> {
    match tauri::async_runtime::spawn_blocking(move || bridge::call_agent(&request)).await {
        Ok(result) => result,
        Err(err) => Err(UiError::new(
            "internal",
            format!("the request task failed: {err}"),
        )),
    }
}

/// Native folder picker. Returns the chosen folder as text, or `None` when the
/// user cancelled. The webview only ever receives the path string; the agent
/// still validates every path it is asked to use.
#[tauri::command]
pub async fn pick_folder(title: String) -> Result<Option<String>, UiError> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title(title)
            .pick_folder()
            .map(|path| path.to_string_lossy().into_owned())
    })
    .await;
    picked.map_err(|err| UiError::new("internal", format!("the folder picker failed: {err}")))
}

/// Native open/save dialog for a rules file (`.toml` or `.json`). `mode` is
/// `"open"` or `"save"`; anything else is rejected. The chosen file is only
/// handled by the agent (`ImportRules` / `ExportRules`); this command merely
/// returns its path as text, or `None` when cancelled.
#[tauri::command]
pub async fn pick_rules_file(mode: String, title: String) -> Result<Option<String>, UiError> {
    let save = match mode.as_str() {
        "open" => false,
        "save" => true,
        other => {
            return Err(UiError::new(
                "bad_request",
                format!("unknown rules file dialog mode: {other}"),
            ));
        }
    };
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let dialog = rfd::FileDialog::new()
            .set_title(title)
            .add_filter("Sorta rules (TOML, JSON)", &["toml", "json"]);
        let chosen = if save {
            dialog.set_file_name(DEFAULT_RULES_FILE_NAME).save_file()
        } else {
            dialog.pick_file()
        };
        chosen.map(|path| path.to_string_lossy().into_owned())
    })
    .await;
    picked.map_err(|err| UiError::new("internal", format!("the rules file dialog failed: {err}")))
}

/// Native picture picker for the optional local profile photo (PNG/JPG). The
/// webview only receives the chosen path as text; the agent validates, reads,
/// resizes and stores it. `None` means the user cancelled.
#[tauri::command]
pub async fn pick_profile_picture(title: String) -> Result<Option<String>, UiError> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title(title)
            .add_filter("Profile picture (PNG, JPG)", &["png", "jpg", "jpeg"])
            .pick_file()
            .map(|path| path.to_string_lossy().into_owned())
    })
    .await;
    picked.map_err(|err| UiError::new("internal", format!("the picture picker failed: {err}")))
}

/// Open the official Sorta source repository in the default browser. The URL
/// is the compile-time constant [`SOURCE_URL`]; no request argument, config
/// value or snapshot field can influence what is opened.
#[tauri::command]
pub async fn open_source_code() -> Result<(), UiError> {
    match tauri::async_runtime::spawn_blocking(|| open::that(SOURCE_URL)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(UiError::new(
            "io",
            format!("could not open the source page: {err}"),
        )),
        Err(err) => Err(UiError::new(
            "internal",
            format!("the open task failed: {err}"),
        )),
    }
}

/// Exit the UI process (used by the small "Exit" link on the welcome screen).
/// The agent keeps running in the tray and stays gated until the terms are
/// accepted; exiting the window never touches user files or settings.
#[tauri::command]
pub fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_info_matches_the_crate_metadata() {
        let info = ui_info();
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.product_name, "Sorta");
        assert_eq!(info.source_url, "https://github.com/h4mzaaa/sorta");
    }

    #[test]
    fn source_url_is_the_official_https_repository() {
        assert!(SOURCE_URL.starts_with("https://github.com/h4mzaaa/sorta"));
        assert!(!SOURCE_URL.contains(' '));
    }
}
