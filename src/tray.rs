//! System tray icon and its native context menu.
//!
//! The tray is pure Win32 (via `tray-icon` and `muda`): no WebView, no GPU,
//! no UI toolkit. It lives on the agent's message-loop thread and offers:
//!
//! * **Open** - show/focus the Sorta window (launches the UI process if needed)
//! * **Pause / Resume** - toggle the global pause
//! * **Quiet Mode** - checkable item that suppresses toasts while organizing
//!   continues
//! * **Run Cleanup Now** - manual cleanup (still gated by confirmation)
//! * **Open Recycle Bin** - opens `shell:RecycleBinFolder`
//! * **Exit** - stops the agent
//!
//! Left-clicking the icon opens the window as well. The icon shows
//! `sorta_active.ico` while active and `sorta_paused.ico` while paused; both
//! are generated or copied into `OUT_DIR` by `build.rs` and embedded with
//! `include_bytes!`, so the agent needs no files next to the executable.
//!
//! The menu event channel is global (`muda::MenuEvent::receiver()`); the
//! agent drains it from its message loop and maps each id to a [`TrayAction`]
//! with [`action_for_menu_id`].

use muda::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::i18n::{tr, Language, MsgKey};

/// Id of the tray icon this process creates.
pub const TRAY_ICON_ID: &str = "sorta";

/// Menu item ids (also the strings delivered by `muda::MenuEvent`).
pub const MENU_ID_OPEN: &str = "sorta.open";
pub const MENU_ID_PAUSE_RESUME: &str = "sorta.pause_resume";
pub const MENU_ID_QUIET: &str = "sorta.quiet";
pub const MENU_ID_RUN_CLEANUP: &str = "sorta.run_cleanup";
pub const MENU_ID_OPEN_RECYCLE: &str = "sorta.open_recycle";
pub const MENU_ID_EXIT: &str = "sorta.exit";

/// Embedded tray icons written to `OUT_DIR` by `build.rs`.
const ACTIVE_ICON_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sorta_active.ico"));
const PAUSED_ICON_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sorta_paused.ico"));

/// What a tray interaction asks the agent to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show/focus the Sorta window.
    Open,
    /// Pause when active, resume when paused.
    TogglePause,
    /// Turn quiet mode on or off.
    ToggleQuiet,
    /// Run cleanup now.
    RunCleanupNow,
    /// Open the Windows Recycle Bin.
    OpenRecycleBin,
    /// Quit the agent.
    Exit,
}

/// Map a menu item id to its action. Unknown ids (including the separator)
/// produce `None`.
pub fn action_for_menu_id(id: &str) -> Option<TrayAction> {
    match id {
        MENU_ID_OPEN => Some(TrayAction::Open),
        MENU_ID_PAUSE_RESUME => Some(TrayAction::TogglePause),
        MENU_ID_QUIET => Some(TrayAction::ToggleQuiet),
        MENU_ID_RUN_CLEANUP => Some(TrayAction::RunCleanupNow),
        MENU_ID_OPEN_RECYCLE => Some(TrayAction::OpenRecycleBin),
        MENU_ID_EXIT => Some(TrayAction::Exit),
        _ => None,
    }
}

/// Map a tray icon mouse event to an action: a left click (released) or a
/// left double-click on Sorta's own icon opens the window; everything else
/// is ignored.
pub fn action_for_icon_event(event: &TrayIconEvent) -> Option<TrayAction> {
    match event {
        TrayIconEvent::Click {
            id,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } if id.as_ref() == TRAY_ICON_ID => Some(TrayAction::Open),
        TrayIconEvent::DoubleClick {
            id,
            button: MouseButton::Left,
            ..
        } if id.as_ref() == TRAY_ICON_ID => Some(TrayAction::Open),
        _ => None,
    }
}

/// The slice of application state the tray displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    pub language: Language,
    pub paused: bool,
    pub quiet_mode: bool,
    pub safe_mode: bool,
    /// Hover tooltip, e.g. `"Sorta - Active"` / `"Sorta - Paused"`.
    pub tooltip: String,
}

/// Localized tray strings for one [`TrayView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayTexts {
    pub open: String,
    pub pause_resume: String,
    pub quiet: String,
    pub run_cleanup: String,
    pub open_recycle: String,
    pub exit: String,
}

impl TrayTexts {
    /// Resolve every tray label in the view's language. "Pause / Resume"
    /// follows the current pause state.
    pub fn for_view(view: &TrayView) -> Self {
        let lang = view.language;
        let pause_key = if view.paused {
            MsgKey::BtnResume
        } else {
            MsgKey::BtnPause
        };
        Self {
            open: tr(lang, MsgKey::TrayOpen).to_string(),
            pause_resume: tr(lang, pause_key).to_string(),
            quiet: tr(lang, MsgKey::QuietMode).to_string(),
            run_cleanup: tr(lang, MsgKey::BtnRunCleanupNow).to_string(),
            open_recycle: tr(lang, MsgKey::BtnOpenRecycleBin).to_string(),
            exit: tr(lang, MsgKey::TrayExit).to_string(),
        }
    }
}

/// The live tray icon plus the handles needed to update it in place.
///
/// Create it on the thread that runs the message loop; `tray-icon` keeps the
/// menu alive inside the icon. Not `Send` by design.
pub struct Tray {
    icon: TrayIcon,
    active_icon: Icon,
    paused_icon: Icon,
    open_item: MenuItem,
    pause_resume_item: MenuItem,
    quiet_item: CheckMenuItem,
    run_cleanup_item: MenuItem,
    open_recycle_item: MenuItem,
    exit_item: MenuItem,
    last: TrayView,
}

impl Tray {
    /// Create the tray icon and menu for `view`.
    ///
    /// Returns a descriptive error when the embedded icons cannot be decoded
    /// or Windows refuses the notification-area icon; the caller can keep the
    /// agent running headless in that case.
    pub fn new(view: &TrayView) -> Result<Self, String> {
        let active_icon = decode_icon(ACTIVE_ICON_BYTES)
            .map_err(|err| format!("the active tray icon could not be read: {err}"))?;
        let paused_icon = decode_icon(PAUSED_ICON_BYTES)
            .map_err(|err| format!("the paused tray icon could not be read: {err}"))?;

        let texts = TrayTexts::for_view(view);
        let open_item = MenuItem::with_id(MENU_ID_OPEN, &texts.open, true, None);
        let pause_resume_item =
            MenuItem::with_id(MENU_ID_PAUSE_RESUME, &texts.pause_resume, true, None);
        let quiet_item = CheckMenuItem::with_id(
            MENU_ID_QUIET,
            &texts.quiet,
            true,
            view.quiet_mode,
            None,
        );
        let run_cleanup_item =
            MenuItem::with_id(MENU_ID_RUN_CLEANUP, &texts.run_cleanup, true, None);
        let open_recycle_item =
            MenuItem::with_id(MENU_ID_OPEN_RECYCLE, &texts.open_recycle, true, None);
        let exit_item = MenuItem::with_id(MENU_ID_EXIT, &texts.exit, true, None);
        let separator = PredefinedMenuItem::separator();

        let menu = Menu::new();
        for appended in [
            menu.append(&open_item),
            menu.append(&pause_resume_item),
            menu.append(&quiet_item),
            menu.append(&run_cleanup_item),
            menu.append(&open_recycle_item),
            menu.append(&separator),
            menu.append(&exit_item),
        ] {
            appended.map_err(|err| format!("the tray menu could not be built: {err}"))?;
        }

        let initial_icon = if view.paused {
            paused_icon.clone()
        } else {
            active_icon.clone()
        };
        let icon = TrayIconBuilder::new()
            .with_id(TRAY_ICON_ID)
            .with_tooltip(&view.tooltip)
            .with_icon(initial_icon)
            .with_menu(Box::new(menu))
            // Left click opens the window; the menu stays on right click.
            .with_menu_on_left_click(false)
            .build()
            .map_err(|err| format!("the tray icon could not be created: {err}"))?;

        Ok(Self {
            icon,
            active_icon,
            paused_icon,
            open_item,
            pause_resume_item,
            quiet_item,
            run_cleanup_item,
            open_recycle_item,
            exit_item,
            last: view.clone(),
        })
    }

    /// Bring the tray in line with `view`, touching only what changed.
    pub fn sync(&mut self, view: &TrayView) -> Result<(), String> {
        if view.language != self.last.language || view.paused != self.last.paused {
            let texts = TrayTexts::for_view(view);
            self.open_item.set_text(&texts.open);
            self.pause_resume_item.set_text(&texts.pause_resume);
            self.quiet_item.set_text(&texts.quiet);
            self.run_cleanup_item.set_text(&texts.run_cleanup);
            self.open_recycle_item.set_text(&texts.open_recycle);
            self.exit_item.set_text(&texts.exit);
        }
        if view.quiet_mode != self.last.quiet_mode {
            self.quiet_item.set_checked(view.quiet_mode);
        }
        if view.paused != self.last.paused {
            let icon = if view.paused {
                self.paused_icon.clone()
            } else {
                self.active_icon.clone()
            };
            self.icon
                .set_icon(Some(icon))
                .map_err(|err| format!("the tray icon could not be updated: {err}"))?;
        }
        if view.tooltip != self.last.tooltip {
            self.icon
                .set_tooltip(Some(view.tooltip.as_str()))
                .map_err(|err| format!("the tray tooltip could not be updated: {err}"))?;
        }
        self.last = view.clone();
        Ok(())
    }

    /// Native window handle of the tray's hidden message window, used to
    /// wake the message loop when state changes elsewhere.
    pub fn window_handle(&self) -> isize {
        self.icon.window_handle() as isize
    }

    /// The view the tray currently shows.
    pub fn view(&self) -> &TrayView {
        &self.last
    }
}

// ---------------------------------------------------------------------------
// Small built-in ICO decoder
// ---------------------------------------------------------------------------

/// An RGBA bitmap decoded from an ICO file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedIcon {
    /// Row-major RGBA pixels, top row first (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decode an ICO file and return the most suitable bitmap for the tray.
///
/// Only uncompressed 32-bit (`BI_RGB`) BMP entries are decoded; PNG-compressed
/// entries (and other bit depths) are ignored. The build script's fallback
/// icons contain 16/32/48/256-pixel 32-bit entries. Selection prefers 32 px,
/// then 48 px, then 16 px, then the smallest icon no larger than 64 px, then
/// the smallest available.
pub fn decode_ico_best(bytes: &[u8]) -> Result<DecodedIcon, String> {
    if bytes.len() < 6 {
        return Err("the icon file is too short for an ICO header".to_string());
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let kind = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]);
    if reserved != 0 || kind != 1 {
        return Err("the file is not an ICO icon (bad header)".to_string());
    }
    if count == 0 {
        return Err("the icon file contains no images".to_string());
    }
    let directory_end = 6usize
        .checked_add(16usize.saturating_mul(count as usize))
        .ok_or_else(|| "the icon directory is too large".to_string())?;
    if bytes.len() < directory_end {
        return Err("the icon directory is truncated".to_string());
    }

    let mut candidates: Vec<DecodedIcon> = Vec::new();
    for index in 0..count as usize {
        let entry = 6 + index * 16;
        let dir_width = if bytes[entry] == 0 {
            256u32
        } else {
            bytes[entry] as u32
        };
        let dir_height = if bytes[entry + 1] == 0 {
            256u32
        } else {
            bytes[entry + 1] as u32
        };
        let size = u32::from_le_bytes([
            bytes[entry + 8],
            bytes[entry + 9],
            bytes[entry + 10],
            bytes[entry + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            bytes[entry + 12],
            bytes[entry + 13],
            bytes[entry + 14],
            bytes[entry + 15],
        ]) as usize;
        if size == 0 {
            continue;
        }
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if end > bytes.len() {
            continue;
        }
        let entry_bytes = &bytes[offset..end];
        if let Some(decoded) = decode_bmp_entry(entry_bytes, dir_width, dir_height) {
            candidates.push(decoded);
        }
    }

    candidates
        .into_iter()
        .min_by_key(|icon| preference_key(icon.width, icon.height))
        .ok_or_else(|| {
            "the icon has no uncompressed 32-bit bitmap this build can decode".to_string()
        })
}

/// Which candidate to prefer: 32 px first, then 48, 16, anything up to 64 px
/// (smallest), then the smallest remaining size.
fn preference_key(width: u32, height: u32) -> (u8, u32) {
    let largest = width.max(height);
    let rank = if width == 32 && height == 32 {
        0
    } else if width == 48 && height == 48 {
        1
    } else if width == 16 && height == 16 {
        2
    } else if largest <= 64 {
        3
    } else {
        4
    };
    (rank, largest)
}

/// Decode one `BITMAPINFOHEADER` + bottom-up BGRA (+ AND mask) icon entry.
/// Returns `None` for PNG entries, other bit depths/compressions, truncated
/// data or sizes over 256 px.
fn decode_bmp_entry(data: &[u8], dir_width: u32, dir_height: u32) -> Option<DecodedIcon> {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.starts_with(&PNG_SIGNATURE) {
        return None;
    }
    if data.len() < 40 {
        return None;
    }
    let header_size = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let width = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let stored_height = i32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let bit_count = u16::from_le_bytes([data[14], data[15]]);
    let compression = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);

    // BI_RGB (0) only; 32 bits per pixel only; the height covers the XOR
    // bitmap and the AND mask, so it is twice the icon height.
    if bit_count != 32 || compression != 0 {
        return None;
    }
    if header_size < 40 || header_size > data.len() {
        return None;
    }
    if width <= 0 || stored_height <= 0 || stored_height % 2 != 0 {
        return None;
    }
    let width = width as u32;
    let height = (stored_height / 2) as u32;
    if width == 0 || height == 0 || width > 256 || height > 256 {
        return None;
    }
    // The directory entry and the bitmap header must agree; mismatches are a
    // malformed icon and are skipped rather than guessed at.
    if width != dir_width || height != dir_height {
        return None;
    }

    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let pixels_start = header_size;
    let pixels_end = pixels_start.checked_add(pixel_bytes)?;
    if data.len() < pixels_end {
        return None;
    }
    let pixels = &data[pixels_start..pixels_end];

    let mut rgba = vec![0u8; pixel_bytes];
    let row_bytes = width as usize * 4;
    for y in 0..height as usize {
        // Bottom-up: the first stored row is the bottom row of the image.
        let source_row = height as usize - 1 - y;
        let src = &pixels[source_row * row_bytes..(source_row + 1) * row_bytes];
        let dst = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        let (src_pixels, _) = src.as_chunks::<4>();
        let (dst_pixels, _) = dst.as_chunks_mut::<4>();
        for (src_px, dst_px) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
            *dst_px = [
                src_px[2], // R <- B
                src_px[1], // G
                src_px[0], // B <- R
                src_px[3], // A
            ];
        }
    }
    Some(DecodedIcon {
        rgba,
        width,
        height,
    })
}

/// Decode an ICO file into a `tray_icon::Icon`.
fn decode_icon(bytes: &[u8]) -> Result<Icon, String> {
    let decoded = decode_ico_best(bytes)?;
    Icon::from_rgba(decoded.rgba, decoded.width, decoded.height)
        .map_err(|err| format!("the tray icon bitmap is invalid: {err}"))
}

// ---------------------------------------------------------------------------
// Tests (no real tray icon is created here; see tests/batch4_agent.rs for the
// headless system-level checks)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tray_icon::dpi::PhysicalPosition;
    use tray_icon::{Rect, TrayIconId};

    /// Build a synthetic 32-bit BMP icon entry of the given size filled with
    /// one opaque RGBA colour.
    fn synthetic_entry(size: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(size as i32).to_le_bytes());
        out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 20]);
        for _ in 0..size * size {
            out.push(rgba[2]);
            out.push(rgba[1]);
            out.push(rgba[0]);
            out.push(rgba[3]);
        }
        out
    }

    /// Assemble an ICO file from `(size, entry_bytes)` pairs.
    fn synthetic_ico(entries: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut ico = Vec::new();
        ico.extend_from_slice(&0u16.to_le_bytes());
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        let mut offset = 6 + 16 * entries.len();
        for (size, entry) in entries {
            let dim = if *size >= 256 { 0u8 } else { *size as u8 };
            ico.push(dim);
            ico.push(dim);
            ico.push(0);
            ico.push(0);
            ico.extend_from_slice(&1u16.to_le_bytes());
            ico.extend_from_slice(&32u16.to_le_bytes());
            ico.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            ico.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += entry.len();
        }
        for (_, entry) in entries {
            ico.extend_from_slice(entry);
        }
        ico
    }

    #[test]
    fn embedded_active_and_paused_icons_decode_to_the_32_pixel_bitmap() {
        let active = decode_ico_best(ACTIVE_ICON_BYTES).expect("active icon decodes");
        let paused = decode_ico_best(PAUSED_ICON_BYTES).expect("paused icon decodes");
        assert_eq!((active.width, active.height), (32, 32));
        assert_eq!((paused.width, paused.height), (32, 32));
        assert_eq!(active.rgba.len(), 32 * 32 * 4);
        assert_eq!(paused.rgba.len(), 32 * 32 * 4);
        assert_ne!(active.rgba, paused.rgba, "active and paused icons must differ");
        // Both are drawn on transparency with fully opaque pixels in the middle.
        let (pixels, _) = active.rgba.as_chunks::<4>();
        assert!(pixels.iter().any(|px| px[3] == 0));
        assert!(pixels.iter().any(|px| px[3] == 255));
        // The decoded pixels are not all identical (a real gradient/arrow).
        let first = pixels[0];
        assert!(pixels.iter().any(|px| *px != first));
    }

    #[test]
    fn embedded_icons_convert_to_tray_icons() {
        assert!(decode_icon(ACTIVE_ICON_BYTES).is_ok());
        assert!(decode_icon(PAUSED_ICON_BYTES).is_ok());
    }

    #[test]
    fn icon_selection_prefers_32_then_48_then_16_then_small_then_smallest() {
        let red = [255u8, 0, 0, 255];
        let all: Vec<(u32, Vec<u8>)> = [16u32, 48, 256, 32, 24]
            .iter()
            .map(|&size| (size, synthetic_entry(size, red)))
            .collect();
        let ico = synthetic_ico(&all);
        let picked = decode_ico_best(&ico).expect("synthetic icon decodes");
        assert_eq!((picked.width, picked.height), (32, 32));

        let without_32: Vec<(u32, Vec<u8>)> = [16u32, 48, 256, 24]
            .iter()
            .map(|&size| (size, synthetic_entry(size, red)))
            .collect();
        let picked = decode_ico_best(&synthetic_ico(&without_32)).expect("decodes");
        assert_eq!(picked.width, 48);

        let without_32_48: Vec<(u32, Vec<u8>)> = [24u32, 64, 16]
            .iter()
            .map(|&size| (size, synthetic_entry(size, red)))
            .collect();
        let picked = decode_ico_best(&synthetic_ico(&without_32_48)).expect("decodes");
        assert_eq!(picked.width, 16);

        // No 16/32/48: smallest icon no larger than 64 px.
        let small: Vec<(u32, Vec<u8>)> = [64u32, 24, 96]
            .iter()
            .map(|&size| (size, synthetic_entry(size, red)))
            .collect();
        let picked = decode_ico_best(&synthetic_ico(&small)).expect("decodes");
        assert_eq!(picked.width, 24);

        // Only large icons: the smallest remaining.
        let large: Vec<(u32, Vec<u8>)> = [128u32, 256, 96]
            .iter()
            .map(|&size| (size, synthetic_entry(size, red)))
            .collect();
        let picked = decode_ico_best(&synthetic_ico(&large)).expect("decodes");
        assert_eq!(picked.width, 96);
    }

    #[test]
    fn top_row_is_decoded_first_and_channels_are_rgba() {
        // 2x2 icon: bottom row is blue, top row is [red, green].
        let mut entry = Vec::new();
        entry.extend_from_slice(&40u32.to_le_bytes());
        entry.extend_from_slice(&2i32.to_le_bytes());
        entry.extend_from_slice(&4i32.to_le_bytes());
        entry.extend_from_slice(&1u16.to_le_bytes());
        entry.extend_from_slice(&32u16.to_le_bytes());
        entry.extend_from_slice(&0u32.to_le_bytes());
        entry.extend_from_slice(&[0u8; 20]);
        // Stored bottom row first (BGRA): blue, blue.
        entry.extend_from_slice(&[255, 0, 0, 255, 255, 0, 0, 255]);
        // Top row: red, green.
        entry.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 128]);
        // AND mask: 2 rows of 4 bytes.
        entry.extend_from_slice(&[0u8; 8]);
        let ico = synthetic_ico(&[(2, entry)]);
        let picked = decode_ico_best(&ico).expect("decodes");
        assert_eq!(picked.width, 2);
        assert_eq!(picked.height, 2);
        assert_eq!(
            picked.rgba,
            vec![
                255, 0, 0, 255, // top-left: red
                0, 255, 0, 128, // top-right: green, translucent
                0, 0, 255, 255, // bottom-left: blue
                0, 0, 255, 255, // bottom-right: blue
            ]
        );
    }

    #[test]
    fn png_only_and_corrupt_icons_are_refused_with_a_reason() {
        let png_entry = {
            let mut data = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
            data.extend_from_slice(&[0u8; 64]);
            data
        };
        let ico = synthetic_ico(&[(256, png_entry)]);
        let err = decode_ico_best(&ico).expect_err("PNG-only ICO is refused");
        assert!(err.contains("uncompressed 32-bit"));

        assert!(decode_ico_best(&[]).is_err());
        assert!(decode_ico_best(b"not an icon at all").is_err());
        let mut bad_type = synthetic_ico(&[(16, synthetic_entry(16, [1, 2, 3, 255]))]);
        bad_type[2] = 2; // cursor, not icon
        assert!(decode_ico_best(&bad_type).is_err());

        // Truncated pixel data is skipped.
        let mut short = synthetic_entry(16, [1, 2, 3, 255]);
        short.truncate(short.len() - 10);
        assert!(decode_ico_best(&synthetic_ico(&[(16, short)])).is_err());

        // 24-bit entries are not decoded.
        let mut entry24 = synthetic_entry(16, [1, 2, 3, 255]);
        entry24[14] = 24;
        assert!(decode_ico_best(&synthetic_ico(&[(16, entry24)])).is_err());

        // Compressed (BI_BITFIELDS) entries are not decoded.
        let mut compressed = synthetic_entry(16, [1, 2, 3, 255]);
        compressed[16] = 3;
        assert!(decode_ico_best(&synthetic_ico(&[(16, compressed)])).is_err());

        // A directory that is cut off before its entry is complete.
        let mut truncated_dir = synthetic_ico(&[(16, synthetic_entry(16, [1, 2, 3, 255]))]);
        truncated_dir.truncate(14);
        assert!(decode_ico_best(&truncated_dir).is_err());
    }

    #[test]
    fn menu_ids_map_to_actions_and_unknown_ids_are_ignored() {
        assert_eq!(action_for_menu_id(MENU_ID_OPEN), Some(TrayAction::Open));
        assert_eq!(
            action_for_menu_id(MENU_ID_PAUSE_RESUME),
            Some(TrayAction::TogglePause)
        );
        assert_eq!(
            action_for_menu_id(MENU_ID_QUIET),
            Some(TrayAction::ToggleQuiet)
        );
        assert_eq!(
            action_for_menu_id(MENU_ID_RUN_CLEANUP),
            Some(TrayAction::RunCleanupNow)
        );
        assert_eq!(
            action_for_menu_id(MENU_ID_OPEN_RECYCLE),
            Some(TrayAction::OpenRecycleBin)
        );
        assert_eq!(action_for_menu_id(MENU_ID_EXIT), Some(TrayAction::Exit));
        assert_eq!(action_for_menu_id(""), None);
        assert_eq!(action_for_menu_id("sorta.unknown"), None);
        assert_eq!(action_for_menu_id("1234"), None);
    }

    #[test]
    fn icon_events_open_on_left_click_and_ignore_everything_else() {
        let own = TrayIconId::new(TRAY_ICON_ID);
        let other = TrayIconId::new("someone-else");
        let position = PhysicalPosition::new(10.0, 20.0);
        let rect = Rect::default();

        let left_up = TrayIconEvent::Click {
            id: own.clone(),
            position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            activation_token: None,
        };
        assert_eq!(action_for_icon_event(&left_up), Some(TrayAction::Open));

        let left_down = TrayIconEvent::Click {
            id: own.clone(),
            position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Down,
            activation_token: None,
        };
        assert_eq!(action_for_icon_event(&left_down), None);

        let right_up = TrayIconEvent::Click {
            id: own.clone(),
            position,
            rect,
            button: MouseButton::Right,
            button_state: MouseButtonState::Up,
            activation_token: None,
        };
        assert_eq!(action_for_icon_event(&right_up), None);

        let double = TrayIconEvent::DoubleClick {
            id: own,
            position,
            rect,
            button: MouseButton::Left,
        };
        assert_eq!(action_for_icon_event(&double), Some(TrayAction::Open));

        let other_click = TrayIconEvent::Click {
            id: other.clone(),
            position,
            rect,
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            activation_token: None,
        };
        assert_eq!(action_for_icon_event(&other_click), None);

        let enter = TrayIconEvent::Enter {
            id: other,
            position,
            rect,
        };
        assert_eq!(action_for_icon_event(&enter), None);
    }

    #[test]
    fn tray_texts_follow_language_and_pause_state() {
        let active = TrayView {
            language: Language::English,
            paused: false,
            quiet_mode: false,
            safe_mode: false,
            tooltip: "Sorta - Active".to_string(),
        };
        let texts = TrayTexts::for_view(&active);
        assert_eq!(texts.open, "Open Sorta");
        assert_eq!(texts.pause_resume, "Pause");
        assert_eq!(texts.run_cleanup, "Run Cleanup Now");
        assert_eq!(texts.open_recycle, "Open Recycle Bin");
        assert_eq!(texts.exit, "Exit");
        assert_eq!(texts.quiet, tr(Language::English, MsgKey::QuietMode));

        let paused = TrayView {
            paused: true,
            language: Language::Arabic,
            ..active.clone()
        };
        let texts = TrayTexts::for_view(&paused);
        assert_eq!(texts.open, tr(Language::Arabic, MsgKey::TrayOpen));
        assert_eq!(texts.pause_resume, tr(Language::Arabic, MsgKey::BtnResume));
        assert_eq!(texts.exit, tr(Language::Arabic, MsgKey::TrayExit));
        assert_eq!(texts.run_cleanup, tr(Language::Arabic, MsgKey::BtnRunCleanupNow));
        assert_eq!(texts.open_recycle, tr(Language::Arabic, MsgKey::BtnOpenRecycleBin));
        assert!(!texts.exit.is_empty());
        assert_ne!(texts.exit, tr(Language::English, MsgKey::TrayExit));
        assert_ne!(texts.pause_resume, tr(Language::English, MsgKey::BtnResume));

        let arabic_active = TrayView {
            language: Language::Arabic,
            paused: false,
            ..active
        };
        assert_eq!(
            TrayTexts::for_view(&arabic_active).pause_resume,
            tr(Language::Arabic, MsgKey::BtnPause)
        );
    }
}
