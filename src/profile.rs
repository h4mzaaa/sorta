//! Local profile: a display name and an optional, validated, resized picture.
//!
//! The profile is entirely local. Nothing here talks to the network, creates
//! an account, stores a password or uploads anything. The webview never reads
//! the user's picture file: the agent receives a path from the native picker,
//! checks the extension, magic bytes and size, decodes and center-crops the
//! image into a small PNG under `%APPDATA%\Sorta\profile\avatar.png`, and sends
//! that PNG to the UI over IPC as base64 (which the UI paints onto a canvas).
//!
//! Only the agent calls these functions. Factory reset deletes the whole
//! `profile` folder.

use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};

use crate::agent::AgentError;

/// Folder inside the app data folder that holds the local profile picture.
pub const PROFILE_DIR: &str = "profile";
/// File name of the resized profile picture (always a 160x160 PNG).
pub const PROFILE_PICTURE_NAME: &str = "avatar.png";
/// Largest picture file the user may pick (5 MiB). Checked before reading.
pub const MAX_PROFILE_PICTURE_BYTES: u64 = 5 * 1024 * 1024;
/// Edge length of the stored square profile picture, in pixels.
pub const PROFILE_PICTURE_SIZE: u32 = 160;
/// Maximum display-name length, in Unicode scalar values.
pub const MAX_PROFILE_NAME_CHARS: usize = 40;

/// Largest source image edge accepted by the decoder (pixels).
const MAX_SOURCE_DIMENSION: u32 = 4096;
/// Decoder allocation cap (bytes) so a small compressed file cannot exhaust RAM.
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
/// Largest stored PNG read back for the UI (a 160x160 PNG is far smaller).
const MAX_STORED_PICTURE_BYTES: u64 = 2 * 1024 * 1024;

const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];

/// The `profile` folder inside `data_dir`.
pub fn profile_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(PROFILE_DIR)
}

/// Path of the resized profile picture inside `data_dir`.
pub fn picture_path(data_dir: &Path) -> PathBuf {
    profile_dir(data_dir).join(PROFILE_PICTURE_NAME)
}

/// Trim and validate a display name. Empty is allowed (it clears the name);
/// control characters and names longer than [`MAX_PROFILE_NAME_CHARS`] are
/// refused with a [`AgentError::Validation`] error.
pub fn validate_profile_name(raw: &str) -> Result<String, AgentError> {
    let name = raw.trim();
    let mut issues = Vec::new();
    if name.chars().count() > MAX_PROFILE_NAME_CHARS {
        issues.push(format!(
            "the profile name must be {MAX_PROFILE_NAME_CHARS} characters or fewer"
        ));
    }
    if name.chars().any(|ch| ch.is_control()) {
        issues.push("the profile name must not contain control characters".to_string());
    }
    if issues.is_empty() {
        Ok(name.to_string())
    } else {
        Err(AgentError::Validation(issues))
    }
}

/// Validate, crop, resize and store `source` as `data_dir/profile/avatar.png`.
///
/// Checks, in order: extension (`.png`, `.jpg`, `.jpeg`), file type and size
/// (at most [`MAX_PROFILE_PICTURE_BYTES`], enforced again while reading so a
/// growing file is still refused), magic bytes matching the extension, then a
/// bounded decode using the pinned `image` crate. The stored file is written
/// atomically (temp file in the profile folder, then rename).
pub fn save_profile_picture(data_dir: &Path, source: &Path) -> Result<(), AgentError> {
    let extension = source
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let format = match extension.as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        _ => {
            return Err(AgentError::Validation(vec![
                "choose a PNG or JPG image".to_string(),
            ]))
        }
    };

    let metadata = fs::metadata(source).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => {
            AgentError::NotFound(format!("the image file {}", source.display()))
        }
        _ => AgentError::Io(format!("could not read {}: {err}", source.display())),
    })?;
    if !metadata.is_file() {
        return Err(AgentError::Validation(vec![
            "the chosen picture is not a file".to_string(),
        ]));
    }
    if metadata.len() == 0 {
        return Err(AgentError::Validation(vec![
            "the chosen picture is empty".to_string(),
        ]));
    }
    if metadata.len() > MAX_PROFILE_PICTURE_BYTES {
        return Err(AgentError::Validation(vec![too_large_message()]));
    }

    let file = fs::File::open(source)
        .map_err(|err| AgentError::Io(format!("could not open {}: {err}", source.display())))?;
    // Read at most one byte past the limit so a file that grew after the
    // metadata check is still refused.
    let mut limited = file.take(MAX_PROFILE_PICTURE_BYTES + 1);
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|err| AgentError::Io(format!("could not read {}: {err}", source.display())))?;
    if bytes.len() as u64 > MAX_PROFILE_PICTURE_BYTES {
        return Err(AgentError::Validation(vec![too_large_message()]));
    }
    if !magic_matches(&bytes, format) {
        return Err(AgentError::Validation(vec![
            "the file contents do not match its PNG or JPG extension".to_string(),
        ]));
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIMENSION);
    limits.max_image_height = Some(MAX_SOURCE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes.as_slice()), format);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| {
        AgentError::Validation(vec![
            "the chosen picture could not be read as a PNG or JPG image".to_string(),
        ])
    })?;

    let resized = decoded
        .resize_to_fill(PROFILE_PICTURE_SIZE, PROFILE_PICTURE_SIZE, FilterType::Lanczos3)
        .to_rgba8();
    let mut cursor = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(resized)
        .write_to(&mut cursor, ImageFormat::Png)
        .map_err(|_| AgentError::Internal("the profile picture could not be resized".to_string()))?;
    let png = cursor.into_inner();
    if png.len() as u64 > MAX_STORED_PICTURE_BYTES {
        return Err(AgentError::Internal(
            "the resized profile picture is unexpectedly large".to_string(),
        ));
    }

    write_picture_atomically(data_dir, &png)
}

fn too_large_message() -> String {
    format!(
        "the picture is too large; the limit is {} MB",
        MAX_PROFILE_PICTURE_BYTES / (1024 * 1024)
    )
}

fn magic_matches(bytes: &[u8], format: ImageFormat) -> bool {
    match format {
        ImageFormat::Png => bytes.starts_with(&PNG_MAGIC),
        ImageFormat::Jpeg => bytes.starts_with(&JPEG_MAGIC),
        _ => false,
    }
}

fn write_picture_atomically(data_dir: &Path, png: &[u8]) -> Result<(), AgentError> {
    let dir = profile_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|err| {
        AgentError::Io(format!(
            "could not create the profile folder {}: {err}",
            dir.display()
        ))
    })?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        "{PROFILE_PICTURE_NAME}.tmp-{}-{nonce}",
        process::id()
    ));
    fs::write(&tmp, png)
        .map_err(|err| AgentError::Io(format!("could not save the profile picture: {err}")))?;
    let path = dir.join(PROFILE_PICTURE_NAME);
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(AgentError::Io(format!(
            "could not save the profile picture: {err}"
        )));
    }
    Ok(())
}

/// Delete the stored profile picture. Succeeds when it is already gone and
/// removes the `profile` folder when it becomes empty.
pub fn remove_picture(data_dir: &Path) -> Result<(), AgentError> {
    let path = picture_path(data_dir);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(AgentError::Io(format!(
                "could not remove the profile picture: {err}"
            )))
        }
    }
    // Best effort: drop the folder too if nothing else is in it.
    let _ = fs::remove_dir(profile_dir(data_dir));
    Ok(())
}

/// Delete the whole local `profile` folder (used by Factory reset). Succeeds
/// when the folder does not exist.
pub fn remove_profile_dir(data_dir: &Path) -> Result<(), AgentError> {
    let dir = profile_dir(data_dir);
    match fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AgentError::Io(format!(
            "could not delete the local profile folder: {err}"
        ))),
    }
}

/// Read the stored PNG and return it as base64 for the UI canvas. Returns
/// `Ok(None)` when no usable picture exists (missing, not a regular file or
/// unexpectedly large), so the UI falls back to initials.
pub fn read_picture_base64(data_dir: &Path) -> Result<Option<String>, AgentError> {
    let path = picture_path(data_dir);
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AgentError::Io(format!(
                "could not read the profile picture: {err}"
            )))
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_STORED_PICTURE_BYTES {
        return Ok(None);
    }
    match fs::read(&path) {
        Ok(bytes) if !bytes.is_empty() => Ok(Some(STANDARD.encode(bytes))),
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AgentError::Io(format!(
            "could not read the profile picture: {err}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempData(PathBuf);

    impl TempData {
        fn new(tag: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "sorta_profile_test_{tag}_{}_{nonce}",
                process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempData {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, bytes).expect("write test source image");
        path
    }

    fn encoded(format: ImageFormat, width: u32, height: u32) -> Vec<u8> {
        let mut buffer = image::RgbaImage::new(width, height);
        // Paint a recognizable pixel so the resize/crop is not a blank image.
        buffer.put_pixel(width / 2, height / 2, image::Rgba([240, 166, 74, 255]));
        let image = DynamicImage::ImageRgba8(buffer);
        let mut cursor = Cursor::new(Vec::new());
        image
            .write_to(&mut cursor, format)
            .expect("encode test image");
        cursor.into_inner()
    }

    #[test]
    fn names_are_trimmed_and_limited() {
        assert_eq!(validate_profile_name("  Alex  ").unwrap_or_default(), "Alex");
        assert_eq!(validate_profile_name("   ").unwrap_or_default(), "");
        assert_eq!(
            validate_profile_name(&"a".repeat(MAX_PROFILE_NAME_CHARS)).unwrap_or_default(),
            "a".repeat(MAX_PROFILE_NAME_CHARS)
        );
        assert!(matches!(
            validate_profile_name(&"a".repeat(MAX_PROFILE_NAME_CHARS + 1)),
            Err(AgentError::Validation(_))
        ));
        assert!(matches!(
            validate_profile_name("bad\nname"),
            Err(AgentError::Validation(_))
        ));
    }

    #[test]
    fn png_and_jpeg_are_resized_to_a_square_160_png_in_app_data() {
        let temp = TempData::new("resize");
        let sources = TempData::new("sources");
        for (name, format) in [
            ("photo.png", ImageFormat::Png),
            ("photo.jpg", ImageFormat::Jpeg),
            ("photo.JPEG", ImageFormat::Jpeg),
        ] {
            let data_dir = temp.0.join(name.replace('.', "_"));
            let source = write_source(&sources.0, name, &encoded(format, 640, 360));
            save_profile_picture(&data_dir, &source).expect("save profile picture");
            let stored = picture_path(&data_dir);
            assert!(stored.is_file());
            assert!(stored.starts_with(data_dir.join(PROFILE_DIR)));
            let bytes = fs::read(&stored).expect("read stored picture");
            assert!(bytes.starts_with(&PNG_MAGIC), "stored picture is a PNG");
            let decoded = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
                .expect("decode stored picture");
            assert_eq!(decoded.width(), PROFILE_PICTURE_SIZE);
            assert_eq!(decoded.height(), PROFILE_PICTURE_SIZE);
            assert!(read_picture_base64(&data_dir)
                .expect("read base64")
                .is_some_and(|text| !text.is_empty()));
        }
    }

    #[test]
    fn wrong_extension_magic_mismatch_and_garbage_are_refused() {
        let temp = TempData::new("refuse");
        let sources = TempData::new("sources_bad");
        let png = encoded(ImageFormat::Png, 32, 32);
        let jpeg = encoded(ImageFormat::Jpeg, 32, 32);

        let gif = write_source(&sources.0, "photo.gif", &png);
        assert!(matches!(
            save_profile_picture(&temp.0, &gif),
            Err(AgentError::Validation(_))
        ));

        // A PNG renamed to .jpg is refused by the magic-byte check.
        let disguised = write_source(&sources.0, "disguised.jpg", &png);
        assert!(matches!(
            save_profile_picture(&temp.0, &disguised),
            Err(AgentError::Validation(_))
        ));

        // A JPEG named .png is refused too.
        let swapped = write_source(&sources.0, "swapped.png", &jpeg);
        assert!(matches!(
            save_profile_picture(&temp.0, &swapped),
            Err(AgentError::Validation(_))
        ));

        // Correct magic bytes followed by garbage fail in the bounded decoder.
        let broken = write_source(&sources.0, "broken.png", &PNG_MAGIC);
        assert!(matches!(
            save_profile_picture(&temp.0, &broken),
            Err(AgentError::Validation(_))
        ));

        let empty = write_source(&sources.0, "empty.png", &[]);
        assert!(matches!(
            save_profile_picture(&temp.0, &empty),
            Err(AgentError::Validation(_))
        ));

        assert!(matches!(
            save_profile_picture(&temp.0, &sources.0.join("missing.png")),
            Err(AgentError::NotFound(_))
        ));
        assert!(!picture_path(&temp.0).exists());
    }

    #[test]
    fn oversized_files_are_refused_before_decoding() {
        let temp = TempData::new("oversized");
        let sources = TempData::new("sources_big");
        let mut huge = PNG_MAGIC.to_vec();
        huge.resize(MAX_PROFILE_PICTURE_BYTES as usize + 1, 0);
        let source = write_source(&sources.0, "huge.png", &huge);
        match save_profile_picture(&temp.0, &source) {
            Err(AgentError::Validation(issues)) => {
                assert!(issues.join(" ").contains("too large"));
            }
            other => panic!("expected validation error, got {other:?}"),
        }
        assert!(!picture_path(&temp.0).exists());
    }

    #[test]
    fn remove_and_read_behave_when_no_picture_exists() {
        let temp = TempData::new("remove");
        assert_eq!(read_picture_base64(&temp.0).expect("read missing"), None);
        remove_picture(&temp.0).expect("remove missing is idempotent");
        remove_profile_dir(&temp.0).expect("remove missing dir is idempotent");
    }

    #[test]
    fn remove_picture_deletes_the_file_and_empty_folder() {
        let temp = TempData::new("remove_real");
        let sources = TempData::new("sources_remove");
        let source = write_source(&sources.0, "photo.png", &encoded(ImageFormat::Png, 48, 48));
        save_profile_picture(&temp.0, &source).expect("save picture");
        assert!(picture_path(&temp.0).is_file());
        remove_picture(&temp.0).expect("remove picture");
        assert!(!picture_path(&temp.0).exists());
        assert!(!profile_dir(&temp.0).exists());
        assert_eq!(read_picture_base64(&temp.0).expect("read removed"), None);
    }

    #[test]
    fn remove_profile_dir_deletes_nested_files() {
        let temp = TempData::new("remove_dir");
        let dir = profile_dir(&temp.0);
        fs::create_dir_all(dir.join("nested")).expect("create nested profile dir");
        fs::write(dir.join("nested").join("extra.bin"), b"x").expect("write extra profile file");
        remove_profile_dir(&temp.0).expect("remove profile dir");
        assert!(!dir.exists());
    }
}
