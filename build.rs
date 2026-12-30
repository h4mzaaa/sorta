//! Build script for Sorta.
//!
//! * Embeds the Windows application icon and version metadata via `winresource`.
//! * Guarantees `sorta_active.ico` and `sorta_paused.ico` exist in `OUT_DIR`:
//!   the design assets in `assets/icons/` are copied when present, otherwise a
//!   valid multi-resolution (16/32/48/256) fallback ICO is generated so the
//!   project always builds. Later batches load them with
//!   `include_bytes!(concat!(env!("OUT_DIR"), "/sorta_active.ico"))`.

use std::path::{Path, PathBuf};

fn main() {
    for asset in [
        "assets/icons/sorta.ico",
        "assets/icons/sorta_active.ico",
        "assets/icons/sorta_paused.ico",
        "SUPPORTERS.txt",
        "THIRD_PARTY_NOTICES.txt",
        "ui/assets/fonts/OFL-Cairo.txt",
    ] {
        println!("cargo:rerun-if-changed={asset}");
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));

    // Active state: the approved default amber gradient. Paused state: muted gray.
    ensure_icon(
        &out_dir,
        "sorta_active.ico",
        "assets/icons/sorta_active.ico",
        (0xF5, 0xB7, 0x66),
        (0xE0, 0x8A, 0x2E),
    );
    ensure_icon(
        &out_dir,
        "sorta_paused.ico",
        "assets/icons/sorta_paused.ico",
        (0x7A, 0x7A, 0x7F),
        (0x5A, 0x5A, 0x5F),
    );

    // Tauri's build script generates the Windows manifest/context for `--ui`
    // and parses `tauri.conf.json`, the `capabilities/` files and the bundled
    // `ui/` assets. When `tauri.conf.json` exists, any tauri-build failure
    // fails the build, and `tauri-build` owns the embedded Windows resources
    // (manifest, icon, version info) so they are not compiled twice. The
    // embedded icon is the generated/copied active icon in `OUT_DIR` (no
    // checked-in `.ico` is required), and the manifest is [`APP_MANIFEST`] so
    // the default agent mode keeps Common Controls v6 and Windows 10 support.
    println!("cargo:rerun-if-changed=tauri.conf.json");
    // Cargo only notices directory timestamps for directories, not edits to
    // files inside them, so list every bundled file explicitly: changing the
    // page, styles, icons or capability re-runs this script and re-embeds the
    // fresh `ui/` assets in the executable.
    rerun_if_changed_tree(Path::new("capabilities"));
    rerun_if_changed_tree(Path::new("ui"));
    let tauri_build_active = Path::new("tauri.conf.json").exists();
    if tauri_build_active {
        build_tauri(&out_dir);
    }

    #[cfg(windows)]
    if !tauri_build_active {
        embed_windows_resources(&out_dir);
    }
}

/// Emit `cargo:rerun-if-changed` for every file below `dir` (missing
/// directories are ignored; the Tauri build step reports those itself).
fn rerun_if_changed_tree(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rerun_if_changed_tree(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// Runs Tauri's build script with the Sorta manifest and the generated active
/// icon. Kept separate so the Windows-specific attributes are easy to audit.
fn build_tauri(out_dir: &Path) {
    #[cfg(windows)]
    let attributes = {
        let icon = out_dir.join("sorta_active.ico");
        tauri_build::Attributes::new().windows_attributes(
            tauri_build::WindowsAttributes::new()
                .window_icon_path(icon)
                .app_manifest(APP_MANIFEST),
        )
    };
    #[cfg(not(windows))]
    let attributes = {
        let _ = out_dir;
        tauri_build::Attributes::new()
    };
    if let Err(err) = tauri_build::try_build(attributes) {
        eprintln!("build script error: tauri-build failed: {err:#}");
        std::process::exit(1);
    }
}

/// Application manifest for the pure-Win32 agent executable.
///
/// The tray/notification dependencies import `TaskDialogIndirect` and
/// `SetWindowSubclass` from `comctl32.dll`; those exports only exist when the
/// process opts into Common Controls version 6 through its manifest. Without
/// this the Windows loader stops the executable before `main` with
/// `STATUS_ENTRYPOINT_NOT_FOUND` (0xC0000139) on Windows 10.
#[cfg(windows)]
const APP_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Sorta" version="1.0.0.0" processorArchitecture="*"/>
  <description>Sorta - Folder Auto-Organizer</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#;

#[cfg(windows)]
fn embed_windows_resources(out_dir: &Path) {
    let mut res = winresource::WindowsResource::new();

    res.set_manifest(APP_MANIFEST);
    res.set("ProductName", "Sorta");
    res.set("FileDescription", "Sorta - Folder Auto-Organizer");
    res.set("CompanyName", "h4mza");
    res.set("LegalCopyright", "Copyright (c) 2026 h4mza. GPL-3.0-or-later.");
    res.set("OriginalFilename", "Sorta.exe");

    // Prefer a dedicated app icon, otherwise use the (generated or copied)
    // active tray icon.
    let dedicated = Path::new("assets/icons/sorta.ico");
    let icon_path = if dedicated.exists() {
        dedicated.to_path_buf()
    } else {
        out_dir.join("sorta_active.ico")
    };
    res.set_icon(&icon_path.to_string_lossy());

    if let Err(err) = res.compile() {
        println!("cargo:warning=winresource could not embed Windows resources: {err}");
    }
}

/// Copies the design asset into `OUT_DIR`, or generates a fallback ICO when the
/// asset is missing. Never fails the build on generation problems: it emits a
/// warning instead.
fn ensure_icon(out_dir: &Path, name: &str, asset: &str, c1: (u8, u8, u8), c2: (u8, u8, u8)) {
    let dest = out_dir.join(name);
    let asset_path = Path::new(asset);
    if asset_path.exists() {
        match std::fs::copy(asset_path, &dest) {
            Ok(_) => return,
            Err(err) => println!("cargo:warning=could not copy {asset}: {err}"),
        }
    }
    if let Err(err) = generate_ico(&dest, c1, c2) {
        println!("cargo:warning=could not generate {name}: {err}");
    }
}

/// Writes a multi-resolution Windows ICO (16, 32, 48, 256) with 32-bit
/// BGRA bitmaps and 1-bit AND masks.
fn generate_ico(path: &Path, c1: (u8, u8, u8), c2: (u8, u8, u8)) -> std::io::Result<()> {
    const SIZES: [u32; 4] = [16, 32, 48, 256];

    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(SIZES.len());
    for &size in &SIZES {
        let rgba = render_icon(size, c1, c2);
        images.push((size, bmp_entry(&rgba, size)));
    }

    let mut ico: Vec<u8> = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes()); // image count

    // ICONDIR is 6 bytes; each ICONDIRENTRY is 16 bytes.
    let mut offset: usize = 6 + 16 * images.len();
    for &(size, ref bmp) in &images {
        // A dimension of 256 is encoded as 0 in the directory entry.
        let dim = if size >= 256 { 0u8 } else { size as u8 };
        ico.push(dim); // width
        ico.push(dim); // height
        ico.push(0); // color count (0 = true color)
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // color planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(bmp.len() as u32).to_le_bytes()); // bytes in resource
        ico.extend_from_slice(&(offset as u32).to_le_bytes()); // image offset
        offset += bmp.len();
    }
    for (_, bmp) in &images {
        ico.extend_from_slice(bmp);
    }

    std::fs::write(path, ico)
}

/// Encodes one RGBA bitmap as an ICO bitmap resource:
/// `BITMAPINFOHEADER` + bottom-up BGRA pixels + 1-bit AND mask.
fn bmp_entry(rgba: &[u8], size: u32) -> Vec<u8> {
    let mask_row_bytes = size.div_ceil(32) * 4;
    let mut out = Vec::with_capacity(
        40 + (size as usize * size as usize * 4) + (mask_row_bytes as usize * size as usize),
    );

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage
    out.extend_from_slice(&0u32.to_le_bytes()); // biXPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biYPelsPerMeter
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    out.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    // XOR bitmap: BGRA, bottom-up.
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            out.push(rgba[i + 2]); // B
            out.push(rgba[i + 1]); // G
            out.push(rgba[i]); // R
            out.push(rgba[i + 3]); // A
        }
    }

    // AND mask: 1 bit per pixel, bottom-up, each row padded to 32 bits.
    // A set bit means "transparent" (ignored where alpha is present).
    for y in (0..size).rev() {
        let mut row = vec![0u8; mask_row_bytes as usize];
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            if rgba[i + 3] < 128 {
                row[(x / 8) as usize] |= 1 << (7 - (x % 8));
            }
        }
        out.extend_from_slice(&row);
    }

    out
}

/// Renders the fallback icon: a rounded folder silhouette (body + tab) with a
/// vertical gradient and a white sorting arrow, on a transparent background.
fn render_icon(size: u32, c1: (u8, u8, u8), c2: (u8, u8, u8)) -> Vec<u8> {
    let s = size as f64;
    let mut buf = vec![0u8; (size as usize) * (size as usize) * 4];

    // Geometry in pixel units.
    let body = (0.10 * s, 0.32 * s, 0.90 * s, 0.86 * s); // x0, y0, x1, y1
    let tab = (0.10 * s, 0.20 * s, 0.48 * s, 0.38 * s);
    let r_body = 0.07 * s;
    let r_tab = 0.05 * s;

    for y in 0..size {
        for x in 0..size {
            let xf = x as f64 + 0.5;
            let yf = y as f64 + 0.5;

            let mut color: Option<(u8, u8, u8)> = None;

            // Tab first, then body on top (the tab rises above the body).
            if in_rounded(xf, yf, tab.0, tab.1, tab.2, tab.3, r_tab) {
                color = Some(gradient(c1, c2, yf, body.1, body.3));
            }
            if in_rounded(xf, yf, body.0, body.1, body.2, body.3, r_body) {
                color = Some(gradient(c1, c2, yf, body.1, body.3));
            }
            // Sorting arrow overlay on the folder.
            if color.is_some() && in_arrow(xf, yf, s) {
                color = Some((255, 255, 255));
            }

            if let Some((r, g, b)) = color {
                let i = ((y * size + x) * 4) as usize;
                buf[i] = r;
                buf[i + 1] = g;
                buf[i + 2] = b;
                buf[i + 3] = 255;
            }
        }
    }

    buf
}

/// Vertical linear gradient between `c1` (top) and `c2` (bottom).
fn gradient(c1: (u8, u8, u8), c2: (u8, u8, u8), y: f64, y0: f64, y1: f64) -> (u8, u8, u8) {
    let t = if y1 > y0 { (y - y0) / (y1 - y0) } else { 0.0 };
    lerp(c1, c2, t)
}

fn lerp(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    (
        (a.0 as f64 + (b.0 as f64 - a.0 as f64) * t).round() as u8,
        (a.1 as f64 + (b.1 as f64 - a.1 as f64) * t).round() as u8,
        (a.2 as f64 + (b.2 as f64 - a.2 as f64) * t).round() as u8,
    )
}

/// True when (x, y) lies inside the rounded rectangle, including its border.
fn in_rounded(x: f64, y: f64, x0: f64, y0: f64, x1: f64, y1: f64, r: f64) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

/// Right-pointing sorting arrow (shaft + triangular head), centered on the
/// folder body. All coordinates are fractions of the icon size `s`.
fn in_arrow(x: f64, y: f64, s: f64) -> bool {
    // Shaft: horizontal bar.
    let shaft = x >= 0.28 * s && x <= 0.60 * s && y >= 0.55 * s && y <= 0.65 * s;

    // Head: triangle with base at x = 0.60s (y in [0.46s, 0.74s]) and apex at
    // (0.80s, 0.60s).
    let mut head = false;
    if x >= 0.60 * s && x <= 0.80 * s {
        let frac = (x - 0.60 * s) / (0.20 * s); // 0 at base, 1 at apex
        let half_height = 0.14 * s * (1.0 - frac);
        let center_y = 0.60 * s;
        head = (y - center_y).abs() <= half_height;
    }

    shaft || head
}
