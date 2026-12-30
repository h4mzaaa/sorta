//! REAL Windows Recycle Bin verification tests.
//!
//! Every test in this file is `#[ignore]`, so a plain `cargo test` only
//! compiles them and never runs them. These tests touch the real Windows
//! Recycle Bin and the Recycle Bin settings (read-only). Run them yourself,
//! one at a time:
//!
//! ```text
//! cargo test --test recycle_real -- --ignored --nocapture --test-threads=1
//! ```
//!
//! * `real_recycle_backend_round_trip` - creates one uniquely named throwaway
//!   file in `%TEMP%`, runs the engine's real backend (`SystemBackend`:
//!   `recycle::check` + `trash::delete`), confirms the file is listed in the
//!   Recycle Bin, restores that single item and compares the bytes.
//! * `real_engine_recycles_duplicate_round_trip` - the full engine path: a
//!   throwaway PDF is detected as a duplicate of a throwaway original and
//!   sent to the Recycle Bin by `Engine::organize_file`; the test confirms
//!   the item is in the Recycle Bin, restores it and compares the bytes. The
//!   original is never touched.
//! * `real_cleanup_round_trip_restores_cleaned_files` - the full cleanup path:
//!   three uniquely named throwaway files (different sizes, run-unique
//!   contents) in a throwaway cleanup folder, with clean terms accepted, the
//!   folder configured for cleanup, a real preview (which also prints the
//!   drive's Recycle Bin space) and confirmation, then `Cleaner::run` with
//!   the time moved 31 days ahead. The test confirms each file is listed in
//!   the Recycle Bin, restores those three items and compares the bytes. The
//!   cleanup folder itself must still exist and be empty after the run.
//! * `manual_path_refusal_probe` - creates nothing; prints how `recycle::check`
//!   refuses UNC paths, a verbatim UNC path and a relative path.
//! * `manual_probe` - checks one throwaway file in the folder named by
//!   `SORTA_RECYCLE_PROBE_DIR` and prints `recycle::check`'s verdict. Optional
//!   environment variables: `SORTA_RECYCLE_PROBE_SIZE_MB` (sparse file of that
//!   many MiB, no disk space used), `SORTA_RECYCLE_PROBE_EXPECT=allow|refuse`
//!   (assert the verdict) and `SORTA_RECYCLE_PROBE_DELETE=1` (also call
//!   `SystemBackend::recycle_file`, i.e. the engine's real path).
//! * `manual_raw_delete_probe` - calls `trash::delete` directly on a
//!   throwaway file in `SORTA_RECYCLE_PROBE_DIR`, bypassing Sorta's pre-check,
//!   and reports what the Windows Shell actually did. Only this probe can
//!   permanently lose its file, and that file is a uniquely named throwaway.
//!
//! Rules followed by everything in this file:
//!
//! * only files and folders the test itself creates are ever touched; names
//!   contain the process id, nanoseconds and a counter
//!   (`sorta_throwaway_<pid>_<nanos>_<n>.<ext>`), so they cannot collide with
//!   user files;
//! * only the matching item is restored from the Recycle Bin, and
//!   `trash::os_limited::purge_all` is never called;
//! * no system setting is changed. The manual matrix (Recycle Bin disabled
//!   for a drive, a file larger than the bin limit, a removable drive, a
//!   network path) is described step by step in
//!   `docs/recycle-bin-verification.md`.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sorta::cleaner::{Cleaner, SECONDS_PER_DAY};
use sorta::config::{now_unix, AppState, DuplicateMode, LogKind, Rule};
use sorta::engine::{Engine, FileBackend, ProcessOutcome, SystemBackend};
use sorta::journal::{Journal, JournalOp, JournalPhase};
use sorta::recycle;
use sorta::safety::ProtectedRoots;
use trash::os_limited;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::IO::DeviceIoControl;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MEGABYTE: u64 = 1024 * 1024;
/// `FSCTL_SET_SPARSE` from `winioctl.h`. `windows-sys` does not export it, so
/// it is defined here (only this test file uses it, to make the oversized
/// probe file take no disk space).
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
/// Content of the small probe file (`SORTA_RECYCLE_PROBE_SIZE_MB=0`).
const SMALL_PROBE: &[u8] = b"Sorta throwaway Recycle Bin probe\n";

// ---------------------------------------------------------------------------
// Unique names and throwaway resources
// ---------------------------------------------------------------------------

/// Process id + nanoseconds + counter: unique across runs and threads.
fn unique_token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{}_{}_{}", std::process::id(), nanos, n)
}

/// A uniquely named folder created for one test and removed on drop.
struct ThrowawayDir {
    path: PathBuf,
}

impl ThrowawayDir {
    /// `create_dir` (not `create_dir_all`) fails instead of ever reusing an
    /// existing folder.
    fn new_in(base: &Path, prefix: &str) -> io::Result<Self> {
        let path = base.join(format!("{prefix}_{}", unique_token()));
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ThrowawayDir {
    fn drop(&mut self) {
        // Only the uniquely named folder this test created is removed.
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Removes one uniquely named throwaway file on drop if it still exists
/// (used by the probes, which work in a folder the user chose).
struct FileGuard {
    path: PathBuf,
}

impl FileGuard {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Create a uniquely named throwaway file inside `dir` and write `content`
/// into it. `create_new(true)` guarantees an existing file is never touched.
fn create_throwaway_file(
    dir: &Path,
    prefix: &str,
    extension: &str,
    content: &[u8],
) -> io::Result<PathBuf> {
    let path = dir.join(format!("{prefix}_{}.{extension}", unique_token()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&path)?;
    file.write_all(content)?;
    file.sync_all()?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// Recycle Bin helpers
// ---------------------------------------------------------------------------

/// Lower-case path with forward slashes turned into backslashes, trailing
/// separators removed and a verbatim `\\?\` prefix stripped, so a path we
/// created and the `original_parent` reported by the Shell can be compared.
fn normalize_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    let lower = text.trim_end_matches('\\').to_ascii_lowercase();
    match lower.strip_prefix(r"\\?\") {
        Some(rest) => rest.to_string(),
        None => lower,
    }
}

/// Items currently in the Recycle Bin whose name and original folder match
/// the uniquely named throwaway file. Never returns any other item.
fn find_in_bin(name: &str, parent: &Path) -> Result<Vec<trash::TrashItem>, trash::Error> {
    let parent_key = normalize_path(parent);
    Ok(os_limited::list()?
        .into_iter()
        .filter(|item| {
            item.name.to_string_lossy().as_ref() == name
                && normalize_path(&item.original_parent) == parent_key
        })
        .collect())
}

/// Safety net for a throwaway file that was handed to the Recycle Bin: if it
/// is still listed in the bin when this guard is dropped (for example because
/// an assertion failed before the restore step), restore that one item.
/// Disarmed once the test has restored the item itself.
struct BinGuard {
    name: String,
    parent: PathBuf,
    armed: bool,
}

impl BinGuard {
    fn new(name: &str, parent: &Path) -> Self {
        Self {
            name: name.to_string(),
            parent: parent.to_path_buf(),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BinGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match find_in_bin(&self.name, &self.parent) {
            Ok(items) if items.is_empty() => {}
            Ok(items) => {
                let count = items.len();
                match os_limited::restore_all(items) {
                    Ok(()) => println!(
                        "cleanup: restored {count} throwaway item(s) named {} from the Recycle Bin to {}",
                        self.name,
                        self.parent.display()
                    ),
                    Err(err) => println!(
                        "cleanup: the throwaway item '{}' (original folder {}) is still in the Recycle Bin and could not be restored automatically ({err}); restore or delete that one item by hand",
                        self.name,
                        self.parent.display()
                    ),
                }
            }
            Err(err) => println!(
                "cleanup: could not list the Recycle Bin ({err}); if '{}' (original folder {}) is still in it, restore or delete that one item by hand",
                self.name,
                self.parent.display()
            ),
        }
    }
}

/// Confirms the throwaway file is listed in the Recycle Bin exactly once,
/// prints what the Shell reports, restores that single item and checks the
/// restored file's length. Disarms `guard` once the item is restored.
fn restore_and_verify(file: &Path, expected_len: u64, guard: &mut BinGuard) -> TestResult {
    let mut items = find_in_bin(&guard.name, &guard.parent)?;
    if items.len() != 1 {
        return Err(format!(
            "expected exactly one '{}' from {} in the Recycle Bin, found {}: {items:?}",
            guard.name,
            guard.parent.display(),
            items.len()
        )
        .into());
    }
    let item = items.remove(0);
    let metadata = os_limited::metadata(&item)?;
    println!(
        "found in the Recycle Bin: id={:?}, name={:?}, original_parent={}, size={:?}, time_deleted={}",
        item.id,
        item.name,
        item.original_parent.display(),
        metadata.size.size(),
        item.time_deleted
    );
    if metadata.size.size() != Some(expected_len) {
        return Err(format!(
            "the Recycle Bin reports size {:?} for the item, expected {expected_len} bytes",
            metadata.size.size()
        )
        .into());
    }
    let original_path = item.original_path();
    if normalize_path(&original_path) != normalize_path(file) {
        return Err(format!(
            "the Recycle Bin item's original path is {}, expected {}",
            original_path.display(),
            file.display()
        )
        .into());
    }
    // Restore ONLY our single item.
    os_limited::restore_all([item])?;
    guard.disarm();
    let restored_len = fs::metadata(file)?.len();
    if restored_len != expected_len {
        return Err(format!(
            "the restored file has {restored_len} bytes, expected {expected_len}"
        )
        .into());
    }
    let leftover = find_in_bin(&guard.name, &guard.parent)?;
    if !leftover.is_empty() {
        return Err(format!(
            "the throwaway item is still listed in the Recycle Bin after restore: {leftover:?}"
        )
        .into());
    }
    Ok(())
}

/// After a raw Shell call, print where the throwaway file ended up. If the
/// item is in the Recycle Bin, restore it (and disarm the guard). Returns
/// `Ok(true)` when a matching item was found in the Recycle Bin.
fn recover_if_recycled(
    file: &Path,
    expected_len: u64,
    bin_guard: &mut BinGuard,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mut items = find_in_bin(&bin_guard.name, &bin_guard.parent)?;
    let exists = file.exists();
    println!(
        "file still in its folder: {exists}; matching items in the Recycle Bin: {}",
        items.len()
    );
    if items.len() != 1 {
        return Ok(false);
    }
    let item = items.remove(0);
    println!(
        "found in the Recycle Bin: id={:?}, original_parent={}, time_deleted={}",
        item.id,
        item.original_parent.display(),
        item.time_deleted
    );
    os_limited::restore_all([item])?;
    bin_guard.disarm();
    let len = fs::metadata(file)?.len();
    println!(
        "restored to {} ({len} bytes, expected {expected_len})",
        file.display()
    );
    if len != expected_len {
        return Err(format!("restored file has {len} bytes, expected {expected_len}").into());
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Real round trips (uniquely named throwaway files only)
// ---------------------------------------------------------------------------

#[test]
#[ignore = "touches the real Windows Recycle Bin; run it yourself, see docs/recycle-bin-verification.md"]
fn real_recycle_backend_round_trip() -> TestResult {
    let dir = ThrowawayDir::new_in(&env::temp_dir(), "sorta_recycle_real")?;
    let token = unique_token();
    let name = format!("sorta_throwaway_{token}.txt");
    let content = format!("Sorta throwaway Recycle Bin round-trip probe {token}\n").into_bytes();
    let file = dir.path().join(&name);
    {
        let mut handle = OpenOptions::new().write(true).create_new(true).open(&file)?;
        handle.write_all(&content)?;
        handle.sync_all()?;
    }
    println!("throwaway file: {}", file.display());

    if let Err(reason) = recycle::check(&file) {
        return Err(format!(
            "recycle::check refused the throwaway file on this machine: {reason}"
        )
        .into());
    }
    println!("recycle::check: ALLOW");

    let backend = SystemBackend;
    if let Err(refusal) = backend.check_recycle(&file) {
        return Err(format!(
            "SystemBackend::check_recycle refused the throwaway file: {}",
            refusal.message
        )
        .into());
    }

    // Safety net: if anything below fails before the item is restored, put
    // the one throwaway item back from the Recycle Bin.
    let mut guard = BinGuard::new(&name, dir.path());

    if let Err(failure) = backend.recycle_file(&file) {
        return Err(format!("recycle_file failed: {}", failure.message).into());
    }
    assert!(!file.exists(), "the recycled file must leave its folder");
    assert!(dir.path().is_dir(), "the folder itself must still exist");
    assert!(
        fs::read_dir(dir.path())?.next().is_none(),
        "the folder must be empty after recycling"
    );
    println!("the file is gone from its folder; looking it up in the Recycle Bin");

    restore_and_verify(&file, content.len() as u64, &mut guard)?;
    assert_eq!(fs::read(&file)?, content, "restored bytes must be identical");
    println!("ROUND TRIP OK: recycled, found in the Recycle Bin, restored with identical bytes");
    Ok(())
}

#[test]
#[ignore = "touches the real Windows Recycle Bin; run it yourself, see docs/recycle-bin-verification.md"]
fn real_engine_recycles_duplicate_round_trip() -> TestResult {
    let ws = ThrowawayDir::new_in(&env::temp_dir(), "sorta_recycle_engine")?;
    let root = ws.path();
    let src = root.join("src");
    let dst = root.join("dst");
    let app = root.join("appdata");
    for folder in [&src, &dst, &app] {
        fs::create_dir_all(folder)?;
    }
    let token = unique_token();
    let name = format!("sorta_throwaway_{token}.pdf");
    let content = format!("%PDF-1.4 Sorta throwaway duplicate probe {token}\n").into_bytes();
    // The existing original in the destination, and the incoming duplicate.
    let original = dst.join(&name);
    fs::write(&original, &content)?;
    let incoming = src.join(&name);
    {
        let mut handle = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&incoming)?;
        handle.write_all(&content)?;
        handle.sync_all()?;
    }
    println!("throwaway duplicate: {}", incoming.display());

    // Real engine, real backend, real journal. `ProtectedRoots::none()` and a
    // zero stability window only because the workspace is a throwaway folder
    // inside `%TEMP%` (which lives under AppData, a protected tree).
    let engine = Engine::with_parts(
        Journal::new(&app),
        Box::new(SystemBackend),
        ProtectedRoots::none(),
        Duration::ZERO,
    );
    let mut state = AppState::default();
    state.config.accept_terms();
    let mut rule = Rule::new("Throwaway probe", &src, &dst);
    rule.extensions = vec!["pdf".to_string()];
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    let rule_id = rule.id;
    state.config.rules.push(rule);
    engine.preview_rule(&mut state, rule_id)?;
    engine.set_rule_enabled(&mut state, rule_id, true)?;

    // Safety net: if anything fails before the test restores the item, put
    // the one throwaway duplicate back from the Recycle Bin.
    let mut guard = BinGuard::new(&name, &src);

    match engine.organize_file(&mut state, &incoming) {
        ProcessOutcome::DuplicateRecycled {
            rule_id: id,
            source,
            size,
        } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, incoming);
            assert_eq!(size, content.len() as u64);
        }
        other => return Err(format!("expected DuplicateRecycled, got {other:?}").into()),
    }
    assert!(!incoming.exists(), "the recycled duplicate must leave the source folder");
    assert_eq!(fs::read(&original)?, content, "the existing original must be untouched");
    assert!(state.ui.conflict.is_none(), "no conflict expected: {:?}", state.ui.conflict);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, content.len() as u64);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.logs[0].kind, LogKind::Duplicate);
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.logs[0].from.as_deref(), Some(incoming.as_path()));
    assert_eq!(state.agent.logs[0].to, None);

    let records = Journal::new(&app).load()?.records;
    assert_eq!(records.len(), 2, "Planned + Completed: {records:?}");
    assert_eq!(records[0].op, JournalOp::RecycleDuplicate);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[1].phase, JournalPhase::Completed);
    assert_eq!(records[0].id, records[1].id);
    let expected_hash = blake3::hash(&content).to_hex().to_string();
    assert_eq!(records[0].blake3.as_deref(), Some(expected_hash.as_str()));
    println!("engine: duplicate recycled through SystemBackend (trash::delete)");

    restore_and_verify(&incoming, content.len() as u64, &mut guard)?;
    assert_eq!(fs::read(&incoming)?, content, "restored bytes must be identical");
    assert_eq!(fs::read(&original)?, content, "the existing original is still untouched");
    println!("ROUND TRIP OK: duplicate recycled by the engine, found in the Recycle Bin, restored");
    Ok(())
}

#[test]
#[ignore = "touches the real Windows Recycle Bin; run it yourself, see docs/recycle-bin-verification.md"]
fn real_cleanup_round_trip_restores_cleaned_files() -> TestResult {
    let ws = ThrowawayDir::new_in(&env::temp_dir(), "sorta_recycle_cleanup")?;
    let root = ws.path();
    let folder = root.join("cleanup");
    let app = root.join("appdata");
    for dir in [&folder, &app] {
        fs::create_dir_all(dir)?;
    }
    let token = unique_token();

    // Throwaway files with different sizes and run-unique contents, each
    // created with `create_new(true)` so no existing file is ever touched.
    let specs: [(&str, &str, usize); 3] = [
        ("sorta_throwaway_cleanup_small", "txt", 64),
        ("sorta_throwaway_cleanup_page", "bin", 4_096),
        ("sorta_throwaway_cleanup_large", "dat", 200_000),
    ];
    let mut files: Vec<(PathBuf, Vec<u8>, BinGuard)> = Vec::new();
    for (prefix, extension, len) in specs {
        let seed = format!("Sorta throwaway cleanup probe {token} ({prefix})\n");
        let content: Vec<u8> = (0..len)
            .map(|index| seed.as_bytes()[index % seed.len()])
            .collect();
        let path = create_throwaway_file(&folder, prefix, extension, &content)?;
        let name = path
            .file_name()
            .ok_or("throwaway file has no file name")?
            .to_string_lossy()
            .into_owned();
        println!("throwaway file: {} ({len} bytes)", path.display());
        // Safety net created before anything is recycled: if an assertion
        // fails before the restore step below, the guard's Drop restores
        // this one uniquely named item from the Recycle Bin.
        files.push((path, content, BinGuard::new(&name, &folder)));
    }
    let total: u64 = files.iter().map(|(_, content, _)| content.len() as u64).sum();

    // Real cleaner, real backend, real journal. `ProtectedRoots::none()` only
    // because the workspace is a throwaway folder inside `%TEMP%` (which
    // lives under AppData, a protected tree).
    let cleaner = Cleaner::with_parts(
        Journal::new(&app),
        Box::new(SystemBackend),
        ProtectedRoots::none(),
    );
    let mut state = AppState::default();
    state.config.accept_terms();
    state.config.cleanup_folders = vec![folder.clone()];

    // The first preview only records when Sorta first saw the files.
    let generated = now_unix();
    let first = cleaner.preview(&mut state, generated)?;
    assert!(first.items.is_empty(), "nothing is old enough on the first preview");
    cleaner.confirm(&mut state, &first)?;

    // 31 days later the three throwaway files are old enough. Time is
    // injected, so no file timestamp is edited and nothing waits.
    let cleanup_at = generated + 31 * SECONDS_PER_DAY;
    let preview = cleaner.preview(&mut state, cleanup_at)?;
    if preview.items.len() != files.len() || preview.total_bytes != total {
        return Err(format!(
            "expected all {} throwaway files ({} bytes total) in the cleanup preview, got {} items ({} bytes), {} skipped (bin space: {:?}; skipped: {:?})",
            files.len(),
            total,
            preview.items.len(),
            preview.total_bytes,
            preview.skipped.len(),
            preview.bin_space,
            preview.skipped
        )
        .into());
    }
    assert_eq!(
        preview.bin_space.len(),
        1,
        "all throwaway files live on one drive: {:?}",
        preview.bin_space
    );
    let space = &preview.bin_space[0];
    println!(
        "Recycle Bin space on drive {}: {} bytes already in the bin, this cleanup plans {} bytes, limit {} bytes, {} bytes would remain",
        space.volume,
        space.used_bytes,
        space.planned_bytes,
        space.capacity_bytes,
        space.remaining_bytes()
    );
    assert!(
        space.capacity_bytes > 0,
        "configured Recycle Bin limit: {}",
        space.capacity_bytes
    );
    assert_eq!(space.planned_bytes, total);
    assert!(
        recycle::fits_in_bin(space.used_bytes, 0, total, space.capacity_bytes),
        "the cleanup preview must only plan files that fit into the drive's Recycle Bin"
    );
    assert_eq!(
        space.remaining_bytes(),
        space.capacity_bytes - space.used_bytes - space.planned_bytes
    );
    cleaner.confirm(&mut state, &preview)?;

    let run = cleaner.run(&mut state, cleanup_at);
    assert!(run.blocked.is_none(), "cleanup was blocked: {:?}", run.blocked);
    assert!(run.executed());
    assert_eq!(run.eligible, files.len());
    assert!(run.failed.is_empty(), "failed: {:?}", run.failed);
    assert!(run.skipped.is_empty(), "skipped: {:?}", run.skipped);
    assert_eq!(run.recycled.len(), files.len());
    assert_eq!(run.bytes, total);
    println!(
        "cleaner: {} throwaway files ({} bytes) recycled through SystemBackend (trash::delete)",
        run.recycled.len(),
        run.bytes
    );
    assert!(folder.is_dir(), "the cleanup folder itself must still exist");
    assert!(
        fs::read_dir(&folder)?.next().is_none(),
        "the cleanup folder must be empty after the run"
    );
    assert!(state.ui.conflict.is_none(), "no conflict expected: {:?}", state.ui.conflict);
    assert_eq!(state.agent.logs.len(), files.len());
    assert!(state
        .agent
        .logs
        .iter()
        .all(|entry| entry.kind == LogKind::Cleanup && !entry.undoable));
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, total);
    assert_eq!(state.config.last_cleanup_unix, Some(cleanup_at));

    let records = Journal::new(&app).load()?.records;
    assert_eq!(
        records.len(),
        2 * files.len(),
        "Planned + Completed for every recycled file: {records:?}"
    );
    assert!(records
        .iter()
        .all(|record| record.op == JournalOp::CleanupRecycle));
    assert_eq!(
        records
            .iter()
            .filter(|record| record.phase == JournalPhase::Planned)
            .count(),
        files.len()
    );
    assert_eq!(
        records
            .iter()
            .filter(|record| record.phase == JournalPhase::Completed)
            .count(),
        files.len()
    );
    println!("all three cleaned files are gone from the folder; looking them up in the Recycle Bin");

    // Confirm each throwaway file in the Recycle Bin, restore that item and
    // compare the bytes. Only these uniquely named items are restored.
    for (path, content, guard) in files.iter_mut() {
        restore_and_verify(path, content.len() as u64, guard)?;
        assert_eq!(
            fs::read(&*path)?,
            *content,
            "restored bytes must be identical: {}",
            path.display()
        );
    }
    println!(
        "ROUND TRIP OK: cleanup recycled {} throwaway files, all found in the Recycle Bin and restored with identical bytes",
        files.len()
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Manual matrix probes (need SORTA_RECYCLE_PROBE_DIR)
// ---------------------------------------------------------------------------

fn probe_dir() -> Result<Option<PathBuf>, Box<dyn std::error::Error>> {
    let Some(value) = env::var_os("SORTA_RECYCLE_PROBE_DIR") else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(None);
    }
    let dir = PathBuf::from(value);
    if !dir.is_dir() {
        return Err(format!(
            "SORTA_RECYCLE_PROBE_DIR is not an existing folder: {}",
            dir.display()
        )
        .into());
    }
    Ok(Some(dir))
}

fn probe_size_mb() -> Result<u64, Box<dyn std::error::Error>> {
    match env::var("SORTA_RECYCLE_PROBE_SIZE_MB") {
        Ok(text) if !text.trim().is_empty() => {
            let trimmed = text.trim();
            let size: u64 = trimmed.parse().map_err(|_| {
                format!("SORTA_RECYCLE_PROBE_SIZE_MB must be a whole number of MiB, got {trimmed:?}")
            })?;
            Ok(size)
        }
        _ => Ok(0),
    }
}

fn probe_expect() -> Result<Option<bool>, Box<dyn std::error::Error>> {
    match env::var("SORTA_RECYCLE_PROBE_EXPECT") {
        Ok(text) => match text.trim().to_ascii_lowercase().as_str() {
            "" => Ok(None),
            "allow" => Ok(Some(true)),
            "refuse" => Ok(Some(false)),
            other => Err(format!(
                "SORTA_RECYCLE_PROBE_EXPECT must be 'allow' or 'refuse', got {other:?}"
            )
            .into()),
        },
        Err(_) => Ok(None),
    }
}

fn env_flag(name: &str) -> bool {
    match env::var(name) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        ),
        Err(_) => false,
    }
}

fn describe_size(size_mb: u64) -> String {
    if size_mb == 0 {
        format!("small file ({} bytes)", SMALL_PROBE.len())
    } else {
        format!("{size_mb} MiB, sparse (takes no disk space on NTFS)")
    }
}

/// Create the throwaway probe file in `dir`: a small text file when
/// `size_mb` is 0, otherwise a sparse file whose logical length is `size_mb`
/// MiB. Returns the path and the expected length in bytes. If the file
/// system cannot make sparse files the probe removes its file and stops
/// instead of allocating gigabytes.
fn create_probe_file(
    dir: &Path,
    size_mb: u64,
) -> Result<(PathBuf, u64), Box<dyn std::error::Error>> {
    if size_mb == 0 {
        let path = create_throwaway_file(dir, "sorta_throwaway_probe", "txt", SMALL_PROBE)?;
        let len = fs::metadata(&path)?.len();
        return Ok((path, len));
    }
    let Some(size) = size_mb.checked_mul(MEGABYTE) else {
        return Err(format!("SORTA_RECYCLE_PROBE_SIZE_MB={size_mb} is too large").into());
    };
    let path = dir.join(format!("sorta_throwaway_probe_{}.bin", unique_token()));
    let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
    let mut returned: u32 = 0;
    // SAFETY: `file` is an open handle to the file just created and stays open
    // for the call; FSCTL_SET_SPARSE takes no input or output buffer, so null
    // pointers with zero sizes are correct; `returned` is a valid out-pointer.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle() as HANDLE,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(format!(
            "this folder's file system does not support sparse files ({err}); the probe did not create a {size_mb} MiB file. Use SORTA_RECYCLE_PROBE_SIZE_MB=0 for drive-type checks, or choose a real size that fits on the drive."
        )
        .into());
    }
    file.set_len(size)?;
    file.sync_all()?;
    drop(file);
    Ok((path, size))
}

#[test]
#[ignore = "manual probe: read-only check of network and relative paths; creates no files"]
fn manual_path_refusal_probe() -> TestResult {
    println!("== Sorta path refusal probe (no files are created) ==");
    let cases: [(&str, &str); 4] = [
        (r"\\server\share\folder\sorta_probe.pdf", "network"),
        (r"\\localhost\C$\sorta_probe.pdf", "network"),
        (r"\\?\UNC\server\share\sorta_probe.pdf", "network"),
        (r"relative\folder\sorta_probe.pdf", "absolute"),
    ];
    for (path, expected_word) in cases {
        let verdict = recycle::check(Path::new(path));
        match verdict {
            Ok(capability) => {
                return Err(format!(
                    "expected {path} to be refused, but the check allowed it: {capability:?}"
                )
                .into());
            }
            Err(reason) => {
                println!("{path} -> REFUSE - {reason}");
                if !reason.contains(expected_word) {
                    return Err(format!(
                        "refusal for {path} does not mention '{expected_word}': {reason}"
                    )
                    .into());
                }
            }
        }
    }
    println!("all network and relative path forms were refused without touching the network");
    Ok(())
}

#[test]
#[ignore = "manual probe: needs SORTA_RECYCLE_PROBE_DIR; see docs/recycle-bin-verification.md"]
fn manual_probe() -> TestResult {
    let Some(dir) = probe_dir()? else {
        return Err(
            "SORTA_RECYCLE_PROBE_DIR is not set. Set it to an existing folder on the drive or path you want to probe (see docs/recycle-bin-verification.md)."
                .into(),
        );
    };
    let size_mb = probe_size_mb()?;
    let expect = probe_expect()?;
    let run_delete = env_flag("SORTA_RECYCLE_PROBE_DELETE");

    println!("== Sorta Recycle Bin probe ==");
    println!("folder: {}", dir.display());
    println!("requested size: {}", describe_size(size_mb));
    println!(
        "expected verdict: {}",
        match expect {
            Some(true) => "allow",
            Some(false) => "refuse",
            None => "(not set: report only)",
        }
    );

    let (file, expected_len) = create_probe_file(&dir, size_mb)?;
    // Declaration order matters for cleanup: `bin_guard` is declared after
    // `_file_guard`, so on drop it restores the throwaway item first, and then
    // `_file_guard` removes the restored throwaway file from the folder.
    let _file_guard = FileGuard::new(&file);
    let name = file
        .file_name()
        .ok_or("probe file has no name")?
        .to_string_lossy()
        .into_owned();
    let parent = file
        .parent()
        .ok_or("probe file has no parent")?
        .to_path_buf();
    let mut bin_guard = BinGuard::new(&name, &parent);
    println!("throwaway file: {}", file.display());

    let verdict = recycle::check(&file);
    match &verdict {
        Ok(capability) => println!("recycle::check verdict: ALLOW {capability:?}"),
        Err(reason) => println!("recycle::check verdict: REFUSE - {reason}"),
    }
    match (expect, &verdict) {
        (Some(true), Ok(_)) => println!("expectation met: recycling is allowed here"),
        (Some(true), Err(reason)) => {
            return Err(format!("expected ALLOW but the check refused: {reason}").into());
        }
        (Some(false), Err(reason)) => println!("expectation met: recycling is refused ({reason})"),
        (Some(false), Ok(capability)) => {
            return Err(
                format!("expected REFUSE but the check allowed the file: {capability:?}").into(),
            );
        }
        (None, _) => println!("no expectation set: reporting only"),
    }

    if !run_delete {
        println!(
            "SystemBackend::recycle_file not called (set SORTA_RECYCLE_PROBE_DELETE=1 to call it on this throwaway file)"
        );
        return Ok(());
    }

    println!("-- engine path: SystemBackend::recycle_file (pre-check + trash::delete) --");
    let prechecked = recycle::check(&file);
    let outcome = SystemBackend.recycle_file(&file);
    match (prechecked, outcome) {
        (Err(refusal), Err(failure)) => {
            println!("REFUSED before the Shell was called: {}", failure.message);
            if failure.message != refusal {
                return Err("the backend refusal differs from the pre-check reason".into());
            }
            if !file.exists() {
                return Err("a refused file disappeared from its folder".into());
            }
            if !find_in_bin(&name, &parent)?.is_empty() {
                return Err("a refused file appeared in the Recycle Bin".into());
            }
            println!("the file is still in its folder and nothing was added to the Recycle Bin");
        }
        (Ok(_), Ok(())) => {
            println!("the Shell accepted the file");
            if file.exists() {
                return Err("recycle_file returned Ok but the file is still in its folder".into());
            }
            restore_and_verify(&file, expected_len, &mut bin_guard)?;
            println!("found it in the Recycle Bin and restored it to its folder");
        }
        (Ok(_), Err(failure)) => {
            println!(
                "the pre-check allowed the file, but the Shell call failed: {}",
                failure.message
            );
            let recycled = recover_if_recycled(&file, expected_len, &mut bin_guard)?;
            if recycled {
                println!("the Shell had recycled it anyway; the probe restored it");
            } else if file.exists() {
                println!("the file was left untouched in its folder");
            } else {
                println!(
                    "FINDING: the file is gone from its folder and is not in the Recycle Bin (permanently deleted by the Shell)"
                );
            }
        }
        (Err(refusal), Ok(())) => {
            return Err(format!(
                "inconsistent: the pre-check refused ({refusal}) but recycle_file succeeded"
            )
            .into());
        }
    }
    Ok(())
}

#[test]
#[ignore = "manual raw probe: calls trash::delete directly on a throwaway file; needs SORTA_RECYCLE_PROBE_DIR"]
fn manual_raw_delete_probe() -> TestResult {
    let Some(dir) = probe_dir()? else {
        return Err(
            "SORTA_RECYCLE_PROBE_DIR is not set. Set it to an existing folder on the drive or path you want to probe (see docs/recycle-bin-verification.md)."
                .into(),
        );
    };
    let size_mb = probe_size_mb()?;
    println!("== Sorta raw trash::delete probe (BYPASSES Sorta's pre-check) ==");
    println!("folder: {}", dir.display());
    println!("requested size: {}", describe_size(size_mb));

    let (file, expected_len) = create_probe_file(&dir, size_mb)?;
    let _file_guard = FileGuard::new(&file);
    let name = file
        .file_name()
        .ok_or("probe file has no name")?
        .to_string_lossy()
        .into_owned();
    let parent = file
        .parent()
        .ok_or("probe file has no parent")?
        .to_path_buf();
    let mut bin_guard = BinGuard::new(&name, &parent);
    println!("throwaway file: {}", file.display());
    match recycle::check(&file) {
        Ok(capability) => println!("Sorta's pre-check says: ALLOW {capability:?}"),
        Err(reason) => println!("Sorta's pre-check says: REFUSE - {reason}"),
    }

    let result = trash::delete(&file);
    let existed_after = file.exists();
    let in_bin = recover_if_recycled(&file, expected_len, &mut bin_guard)?;
    match &result {
        Ok(()) => println!("trash::delete returned: Ok(())"),
        Err(err) => println!("trash::delete returned: Err({err})"),
    }
    match (existed_after, in_bin) {
        (false, true) => println!(
            "RESULT: the Shell moved the file to the Recycle Bin (found there and restored by this probe)"
        ),
        (true, false) => {
            println!("RESULT: the file was NOT moved; it is still in its folder, untouched")
        }
        (true, true) => println!(
            "RESULT: unusual - a matching item is in the Recycle Bin and a file with the same name is still in the folder"
        ),
        (false, false) => println!(
            "RESULT: FINDING - the file is gone from its folder and is NOT in the Recycle Bin: the Shell deleted it PERMANENTLY. This is what Sorta's pre-check prevents."
        ),
    }
    Ok(())
}
