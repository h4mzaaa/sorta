//! Local crash logging for Sorta.
//!
//! [`install_panic_hook`] registers a panic hook that, before the process
//! aborts (release profile uses `panic = "abort"`), appends a short entry to
//! `%APPDATA%\Sorta\panic.log`: UTC timestamp, thread name, source location
//! and panic message. The log is rotated to `panic.log.1` once it would exceed
//! [`MAX_PANIC_LOG_BYTES`] so it can never grow without bound.
//!
//! Nothing in the hook panics itself: every failure is swallowed (with a
//! best-effort note on stderr) so a crash can never turn into a double panic.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::config::{app_data_dir, now_unix, utc_datetime_string};

/// File name of the panic log inside the app data folder.
pub const PANIC_LOG_NAME: &str = "panic.log";

/// Rotate the panic log once it would grow beyond this many bytes.
pub const MAX_PANIC_LOG_BYTES: u64 = 256 * 1024;

/// Full path of the panic log: `%APPDATA%\Sorta\panic.log`.
pub fn panic_log_path() -> PathBuf {
    app_data_dir().join(PANIC_LOG_NAME)
}

/// Install the process-wide panic hook that writes to the local panic log
/// before the default hook runs and the process aborts.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = panic_message(info);
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "unknown location".to_string());
        let thread = std::thread::current()
            .name()
            .map(str::to_owned)
            .unwrap_or_else(|| "<unnamed>".to_string());

        let entry = format_panic_entry(now_unix(), &thread, &location, &message);
        if let Err(err) = append_panic_entry(&panic_log_path(), &entry) {
            // Best effort only - we are already crashing.
            let _ = writeln!(io::stderr(), "Sorta: could not write panic log: {err}");
        }

        previous(info);
    }));
}

/// Extract a printable message from a panic payload.
fn panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Format one panic log entry ending with a blank line.
pub fn format_panic_entry(unix: i64, thread: &str, location: &str, message: &str) -> String {
    // Keep the entry readable on one `message:` line set.
    let clean_message = message.replace('\r', "");
    format!(
        "==== Sorta panic: {} ====\nthread: {}\nlocation: {}\nmessage: {}\n\n",
        utc_datetime_string(unix),
        thread,
        location,
        clean_message
    )
}

/// Append `entry` to the panic log at `path`, creating parent folders and
/// rotating to `panic.log.1` when the file would exceed [`MAX_PANIC_LOG_BYTES`].
pub fn append_panic_entry(path: &Path, entry: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    if let Ok(meta) = fs::metadata(path) {
        if meta.len().saturating_add(entry.len() as u64) > MAX_PANIC_LOG_BYTES {
            let rotated = rotated_log_path(path);
            let _ = fs::remove_file(&rotated);
            fs::rename(path, &rotated)?;
        }
    }

    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(entry.as_bytes())?;
    file.flush()?;
    Ok(())
}

/// `panic.log` -> `panic.log.1` (keeps the `.log` part readable).
fn rotated_log_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "panic.log".into());
    name.push(".1");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> io::Result<Self> {
            static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "sorta_test_log_{name}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir)?;
            Ok(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn panic_entry_has_timestamp_thread_location_and_message() {
        let entry = format_panic_entry(
            1_700_000_000,
            "main",
            "src\\main.rs:42:13",
            "index out of bounds",
        );
        assert_eq!(
            entry,
            "==== Sorta panic: 2023-11-14 22:13:20 UTC ====\n\
             thread: main\n\
             location: src\\main.rs:42:13\n\
             message: index out of bounds\n\n"
        );
    }

    #[test]
    fn panic_entries_append_in_order_and_create_missing_folder() -> io::Result<()> {
        let dir = TempDir::new("append")?;
        // Nested, not-yet-existing folder (like %APPDATA%\Sorta on first run).
        let log = dir.path().join("Sorta").join(PANIC_LOG_NAME);

        let first = format_panic_entry(10, "main", "src\\a.rs:1:1", "first failure");
        let second = format_panic_entry(20, "worker", "src\\b.rs:2:2", "second failure");
        append_panic_entry(&log, &first)?;
        append_panic_entry(&log, &second)?;

        let text = fs::read_to_string(&log)?;
        assert_eq!(text, format!("{first}{second}"));
        let first_pos = text.find("first failure");
        let second_pos = text.find("second failure");
        assert!(matches!((first_pos, second_pos), (Some(a), Some(b)) if a < b));
        Ok(())
    }

    #[test]
    fn panic_log_rotates_when_it_would_exceed_cap() -> io::Result<()> {
        let dir = TempDir::new("rotate")?;
        let log = dir.path().join(PANIC_LOG_NAME);

        // A single oversized entry is written as-is (nothing to rotate yet).
        let huge_message = "x".repeat(MAX_PANIC_LOG_BYTES as usize + 1024);
        let huge = format_panic_entry(1, "main", "src\\a.rs:1:1", &huge_message);
        append_panic_entry(&log, &huge)?;
        assert_eq!(fs::metadata(&log)?.len(), huge.len() as u64);

        // The next entry would exceed the cap -> old file moves to panic.log.1.
        let small = format_panic_entry(2, "main", "src\\b.rs:2:2", "latest crash");
        append_panic_entry(&log, &small)?;

        let rotated = dir.path().join("panic.log.1");
        assert_eq!(fs::read_to_string(&rotated)?, huge);
        assert_eq!(fs::read_to_string(&log)?, small);
        assert!(fs::metadata(&log)?.len() < MAX_PANIC_LOG_BYTES);
        Ok(())
    }

    #[test]
    fn rotation_keeps_only_the_previous_log() -> io::Result<()> {
        let dir = TempDir::new("rotate_twice")?;
        let log = dir.path().join(PANIC_LOG_NAME);
        let huge_a =
            format_panic_entry(1, "main", "a", &"a".repeat(MAX_PANIC_LOG_BYTES as usize));
        let huge_b = format_panic_entry(2, "main", "b", &"b".repeat(MAX_PANIC_LOG_BYTES as usize));
        let small = format_panic_entry(3, "main", "c", "final");

        append_panic_entry(&log, &huge_a)?;
        append_panic_entry(&log, &huge_b)?; // rotates huge_a to panic.log.1
        append_panic_entry(&log, &small)?; // rotates huge_b to panic.log.1 (replaces)

        let rotated = dir.path().join("panic.log.1");
        assert_eq!(fs::read_to_string(&rotated)?, huge_b);
        assert_eq!(fs::read_to_string(&log)?, small);
        Ok(())
    }
}
