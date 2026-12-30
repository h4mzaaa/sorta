//! Batch 3 integration tests for `sorta::cleaner` (preview, confirmation,
//! age threshold, entry policy, Recycle Bin pre-check, write-ahead journal,
//! statistics and crash recovery of cleanup recycles).
//!
//! Every test works only inside a uniquely named temporary folder under
//! `%TEMP%` that is removed on drop. The real Windows APIs (file attributes,
//! the lock probe, BLAKE3, timestamps) are exercised on those temp files.
//! The Recycle Bin is **simulated** through the injectable `FileBackend`: a
//! plain folder inside the temp folder receives "recycled" files through a
//! normal rename (`trash::delete` is never called and the real Recycle Bin is
//! never touched). The fail-closed pre-check (`check_recycle`) is simulated
//! too, including a refusal that only appears between the scan and the
//! recycle call, an unreadable current Recycle Bin usage, and a whole-drive
//! bin limit (`bin_capacity` / `bin_used`) that preview and run must stay
//! within: already-stored bytes plus everything this cleanup plans or has
//! already recycled. Real capabilities are covered by the `#[ignore]` tests
//! in `tests/recycle_real.rs`.
//!
//! Time is injected (`now` parameters) so the 30-day and 7-day thresholds are
//! tested by arithmetic, not by waiting.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sorta::cleaner::{
    settings_fingerprint, Cleaner, CleanupBlockReason, CleanupError, CleanupPreview,
    CleanupSkipReason, FolderRefusal, CLEANUP_INTERVAL_SECS, SECONDS_PER_DAY,
};
use sorta::config::{
    current_month_key, load_agent_state_from, month_key_from_unix, now_unix, save_agent_state_to,
    AppState, LogKind, STATE_FILE,
};
use sorta::engine::{
    Engine, FileBackend, RecycleFailure, RecycleRefusal, RecoveryOutcome, SkipReason,
};
use sorta::journal::{
    new_op_id, Journal, JournalOp, JournalPhase, JournalRecord, JOURNAL_FILE,
};
use sorta::recycle::{fits_in_bin, BinSpace};
use sorta::safety::{hash_file, norm_key, resolve_entry_path, resolve_path, ProtectedRoots};
use windows_sys::Win32::Storage::FileSystem::{
    SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const DAY: i64 = SECONDS_PER_DAY;

// ---------------------------------------------------------------------------
// Temporary folders and attributes
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b3_cleaner_{name}_{}_{n}",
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
        clear_attributes(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn clear_attributes(path: &Path) {
    if let Ok(attrs) = sorta::safety::file_attributes(path) {
        if attrs & 0x400 == 0 && attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            let _ = set_attrs(path, FILE_ATTRIBUTE_NORMAL);
        }
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let child = entry.path();
            let attrs = sorta::safety::file_attributes(&child).unwrap_or(0);
            if attrs & 0x400 == 0 {
                clear_attributes(&child);
            }
        }
    }
}

fn set_attrs(path: &Path, attrs: u32) -> io::Result<()> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path alive for the call and
    // SetFileAttributesW reads no other pointer.
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attrs) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Simulated backend (Recycle Bin + pre-check, never the real bin)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BackendControl {
    /// Simulated Recycle Bin folder (`None` = Recycle Bin unavailable).
    recycle_dir: Option<PathBuf>,
    /// When set, the pre-check refuses paths with this reason.
    refuse_recycle: Option<String>,
    /// With `refuse_recycle`: only refuse files with this name (a file name
    /// such as `"ok.txt"`); `None` refuses every path.
    refuse_only: Option<String>,
    /// When set, only the first N pre-checks succeed; later ones refuse
    /// (simulates the Recycle Bin becoming unavailable mid-run).
    allow_checks: Option<u64>,
    /// The pre-check passes, but the recycle call itself fails.
    fail_recycle_call: bool,
    /// With `fail_recycle_call`: also remove the file (the backend reports a
    /// failure yet the file is no longer at its path).
    remove_on_fail: bool,
    /// Simulated Recycle Bin limit in bytes (`None` = effectively unlimited).
    /// When set, the pre-check refuses a file that would not fit into
    /// `bin_used` plus the file's size, and the successful `BinSpace` carries
    /// this limit.
    bin_capacity: Option<u64>,
    /// Simulated bytes the current user's Recycle Bin on `C:\` already holds.
    /// Every completed `recycle_file` adds the recycled file's size, so later
    /// pre-checks see the live usage including what this run already recycled,
    /// like the real Recycle Bin.
    bin_used: u64,
    /// When set, the pre-check cannot read the current Recycle Bin usage and
    /// refuses with this reason (never treated as an empty bin).
    usage_error: Option<String>,
    /// `(n, extra)`: on the n-th `check_recycle` call (1-based, counted over
    /// the whole test), before that check is evaluated, `extra` bytes are
    /// added to `bin_used`. Simulates another program recycling something at
    /// that exact moment (e.g. between a run's scan and its recycle loop).
    /// Fires once.
    usage_jump_at_check: Option<(u64, u64)>,
}

impl BackendControl {
    /// The configured pre-check refusal that applies to `path`, if any.
    fn refusal_for(&self, path: &Path) -> Option<String> {
        let reason = self.refuse_recycle.as_ref()?;
        match &self.refuse_only {
            Some(name) => {
                let matches = path
                    .file_name()
                    .map(|file| file.to_string_lossy() == name.as_str())
                    .unwrap_or(false);
                if matches {
                    Some(reason.clone())
                } else {
                    None
                }
            }
            None => Some(reason.clone()),
        }
    }
}

struct BinBackend {
    control: Mutex<BackendControl>,
    check_calls: AtomicU64,
    recycle_calls: AtomicU64,
}

impl BinBackend {
    fn new(recycle_dir: Option<PathBuf>) -> Self {
        Self {
            control: Mutex::new(BackendControl {
                recycle_dir,
                ..BackendControl::default()
            }),
            check_calls: AtomicU64::new(0),
            recycle_calls: AtomicU64::new(0),
        }
    }

    fn set(&self, update: impl FnOnce(&mut BackendControl)) {
        if let Ok(mut guard) = self.control.lock() {
            update(&mut guard);
        }
    }

    fn check_calls(&self) -> u64 {
        self.check_calls.load(Ordering::SeqCst)
    }

    fn recycle_calls(&self) -> u64 {
        self.recycle_calls.load(Ordering::SeqCst)
    }

    fn bin_used(&self) -> u64 {
        self.control.lock().map(|guard| guard.bin_used).unwrap_or(0)
    }
}

impl FileBackend for BinBackend {
    fn volume_id(&self, _path: &Path) -> io::Result<u32> {
        Ok(1)
    }

    fn check_recycle(&self, path: &Path) -> Result<BinSpace, RecycleRefusal> {
        let call = self.check_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let mut guard = self.control.lock().map_err(|_| RecycleRefusal {
            message: "backend lock poisoned".to_string(),
        })?;
        if let Some((at, extra)) = guard.usage_jump_at_check {
            if call >= at {
                guard.bin_used = guard.bin_used.saturating_add(extra);
                guard.usage_jump_at_check = None;
            }
        }
        if let Some(reason) = guard.refusal_for(path) {
            return Err(RecycleRefusal { message: reason });
        }
        if let Some(allow) = guard.allow_checks {
            if call > allow {
                return Err(RecycleRefusal {
                    message: "simulated: Recycle Bin became unavailable after the scan"
                        .to_string(),
                });
            }
        }
        if guard.recycle_dir.is_none() {
            return Err(RecycleRefusal {
                message: "simulated: Recycle Bin unavailable".to_string(),
            });
        }
        if let Some(reason) = &guard.usage_error {
            return Err(RecycleRefusal {
                message: reason.clone(),
            });
        }
        let used = guard.bin_used;
        let capacity = guard.bin_capacity.unwrap_or(u64::MAX / 2);
        if let Some(limit) = guard.bin_capacity {
            let size = match fs::metadata(path) {
                Ok(meta) => meta.len(),
                Err(err) => {
                    return Err(RecycleRefusal {
                        message: format!("simulated: file size unreadable ({err})"),
                    });
                }
            };
            if !fits_in_bin(used, 0, size, limit) {
                return Err(RecycleRefusal {
                    message: format!(
                        "simulated: the file is {size} bytes, and the Recycle Bin on drive C: already holds {used} of {limit} bytes, so it would not fit"
                    ),
                });
            }
        }
        Ok(BinSpace {
            volume: "C:\\".to_string(),
            capacity_bytes: capacity,
            used_bytes: used,
            planned_bytes: 0,
        })
    }

    fn recycle_file(&self, path: &Path) -> Result<(), RecycleFailure> {
        self.recycle_calls.fetch_add(1, Ordering::SeqCst);
        let (bin, fail_call, refused, remove_on_fail) = {
            let guard = self
                .control
                .lock()
                .map_err(|_| RecycleFailure {
                    message: "backend lock poisoned".to_string(),
                })?;
            (
                guard.recycle_dir.clone(),
                guard.fail_recycle_call,
                guard.refusal_for(path),
                guard.remove_on_fail,
            )
        };
        // Defence in depth, like `SystemBackend::recycle_file`: a path the
        // pre-check refuses is never handed to the simulated bin either.
        if let Some(reason) = refused {
            return Err(RecycleFailure { message: reason });
        }
        let Some(bin) = bin else {
            return Err(RecycleFailure {
                message: "simulated: Recycle Bin unavailable".to_string(),
            });
        };
        if fail_call {
            if remove_on_fail {
                let _ = fs::remove_file(path);
            }
            return Err(RecycleFailure {
                message: "simulated: recycle call failed".to_string(),
            });
        }
        let name = path
            .file_name()
            .ok_or_else(|| RecycleFailure {
                message: "no file name".to_string(),
            })?
            .to_os_string();
        // A simulated bin never replaces an existing entry: it uses the same
        // `name (n).ext` collision scheme as the rest of Sorta.
        let mut target = bin.join(&name);
        let mut n = 1u32;
        while target.exists() {
            target = sorta::safety::collision_name(&bin, &name, n);
            n += 1;
        }
        fs::rename(path, &target).map_err(|err| RecycleFailure {
            message: format!("simulated bin move failed: {err}"),
        })?;
        // Like the real Recycle Bin, a completed recycle now counts towards
        // the bin's usage for the next pre-check.
        let moved = fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
        if let Ok(mut guard) = self.control.lock() {
            guard.bin_used = guard.bin_used.saturating_add(moved);
        }
        Ok(())
    }
}

/// Lets the cleaner own a `Box<dyn FileBackend>` while the test keeps access
/// to the same `BinBackend` for assertions and knobs.
struct SharedBackend(Arc<BinBackend>);

impl FileBackend for SharedBackend {
    fn volume_id(&self, path: &Path) -> io::Result<u32> {
        self.0.volume_id(path)
    }

    fn check_recycle(&self, path: &Path) -> Result<BinSpace, RecycleRefusal> {
        self.0.check_recycle(path)
    }

    fn recycle_file(&self, path: &Path) -> Result<(), RecycleFailure> {
        self.0.recycle_file(path)
    }
}

// ---------------------------------------------------------------------------
// Workspace and fixture helpers
// ---------------------------------------------------------------------------

struct Workspace {
    dir: TempDir,
    /// Primary cleanup folder.
    folder: PathBuf,
    /// Second cleanup folder (empty unless a test fills it).
    other: PathBuf,
    /// A folder that is not selected for cleanup.
    outside: PathBuf,
    /// Protected tree for the tests' `ProtectedRoots`.
    protected: PathBuf,
    /// Simulated Recycle Bin folder.
    bin: PathBuf,
    /// Journal / state folder.
    app: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> io::Result<Self> {
        let dir = TempDir::new(name)?;
        let folder = dir.path().join("cleanup");
        let other = dir.path().join("cleanup_too");
        let outside = dir.path().join("outside");
        let protected = dir.path().join("protected");
        let bin = dir.path().join("simulated_recycle_bin");
        let app = dir.path().join("appdata");
        for path in [&folder, &other, &outside, &protected, &bin, &app] {
            fs::create_dir_all(path)?;
        }
        Ok(Self {
            dir,
            folder,
            other,
            outside,
            protected,
            bin,
            app,
        })
    }

    /// Backend with a working simulated Recycle Bin.
    fn backend(&self) -> Arc<BinBackend> {
        Arc::new(BinBackend::new(Some(self.bin.clone())))
    }

    fn protected_roots(&self) -> ProtectedRoots {
        ProtectedRoots::custom([self.protected.clone()])
    }

    fn cleaner(&self, backend: &Arc<BinBackend>) -> Cleaner {
        Cleaner::with_parts(
            Journal::new(&self.app),
            Box::new(SharedBackend(backend.clone())),
            self.protected_roots(),
        )
    }

    fn journal(&self) -> Journal {
        Journal::new(&self.app)
    }

    fn records(&self) -> io::Result<Vec<JournalRecord>> {
        Ok(self.journal().load()?.records)
    }

    /// Accepted terms with the primary cleanup folder selected. Cleanup keeps
    /// its default (off, unconfirmed).
    fn accepted_state(&self) -> AppState {
        let mut state = AppState::default();
        state.config.accept_terms();
        state.config.cleanup_folders = vec![self.folder.clone()];
        state
    }
}

fn bin_names(bin: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(bin)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

/// Preview and confirm the current cleanup settings at `now`.
fn confirmed(
    cleaner: &Cleaner,
    state: &mut AppState,
    now: i64,
) -> Result<CleanupPreview, CleanupError> {
    let preview = cleaner.preview(state, now)?;
    cleaner.confirm(state, &preview)?;
    Ok(preview)
}

fn skip_map(skipped: &[sorta::cleaner::CleanupSkip]) -> Vec<(String, CleanupSkipReason)> {
    let mut out: Vec<(String, CleanupSkipReason)> = skipped
        .iter()
        .map(|skip| {
            (
                skip.path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                skip.reason.clone(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

// ---------------------------------------------------------------------------
// Defaults, gates, preview + confirmation
// ---------------------------------------------------------------------------

#[test]
fn cleanup_is_off_by_default_and_blocked_until_previewed_and_confirmed() -> TestResult {
    let ws = Workspace::new("defaults")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);

    let mut state = AppState::default();
    assert!(!state.config.cleanup_enabled, "cleanup must start off");
    assert!(state.config.cleanup_folders.is_empty());
    assert_eq!(state.config.effective_cleanup_days(), 30);
    assert!(state.config.cleanup_confirmed_fingerprint.is_none());
    assert!(!Cleaner::is_confirmed(&state));
    assert!(!Cleaner::is_due(&state, 1_900_000_000));

    // Without accepted terms nothing can be previewed or confirmed.
    let t = 1_900_000_000;
    assert_eq!(
        cleaner.preview(&mut state, t).unwrap_err(),
        CleanupError::EulaNotAccepted
    );
    state.config.accept_terms();
    let preview = cleaner.preview(&mut state, t)?;
    state.config.accepted_terms_version = None;
    assert_eq!(
        cleaner.confirm(&mut state, &preview),
        Err(CleanupError::EulaNotAccepted)
    );
    state.config.accept_terms();
    assert!(!Cleaner::is_confirmed(&state));

    // EULA accepted, no folders: scheduled cleanup is off, manual cleanup has
    // nothing to scan.
    let run = cleaner.run_if_due(&mut state, t);
    assert_eq!(run.blocked, Some(CleanupBlockReason::Disabled));
    assert!(!run.executed());
    assert_eq!(run.recycled.len() + run.skipped.len() + run.failed.len(), 0);
    let run = cleaner.run(&mut state, t);
    assert_eq!(run.blocked, Some(CleanupBlockReason::NoFolders));
    assert_eq!(state.config.last_cleanup_unix, None);

    // A folder without a confirmed preview is still refused.
    state.config.cleanup_folders = vec![ws.folder.clone()];
    let run = cleaner.run_if_due(&mut state, t);
    assert_eq!(run.blocked, Some(CleanupBlockReason::Disabled));
    let run = cleaner.run(&mut state, t);
    assert_eq!(
        run.blocked,
        Some(CleanupBlockReason::NeedsPreviewAndConfirmation)
    );
    assert!(!Cleaner::is_confirmed(&state));

    // Preview + confirm. Weekly cleanup is STILL off until opted in.
    let preview = cleaner.preview(&mut state, t)?;
    cleaner.confirm(&mut state, &preview)?;
    assert!(Cleaner::is_confirmed(&state));
    let run = cleaner.run_if_due(&mut state, t);
    assert_eq!(run.blocked, Some(CleanupBlockReason::Disabled));

    // Paused or in safe mode a run is gated, while previewing still works.
    state.config.paused = true;
    let run = cleaner.run(&mut state, t);
    assert_eq!(run.blocked, Some(CleanupBlockReason::Gate(SkipReason::Paused)));
    assert!(cleaner.preview(&mut state, t).is_ok());
    state.config.paused = false;
    state.ui.safe_mode = true;
    let run = cleaner.run(&mut state, t);
    assert_eq!(
        run.blocked,
        Some(CleanupBlockReason::Gate(SkipReason::SafeMode))
    );
    state.ui.safe_mode = false;
    state.config.accepted_terms_version = None;
    let run = cleaner.run(&mut state, t);
    assert_eq!(
        run.blocked,
        Some(CleanupBlockReason::Gate(SkipReason::EulaNotAccepted))
    );
    state.config.accept_terms();

    // Not one blocked attempt touched the backend or the journal.
    assert_eq!(backend.check_calls(), 0);
    assert_eq!(backend.recycle_calls(), 0);
    assert!(ws.records()?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.config.last_cleanup_unix, None);

    // Opting in lets the scheduled run execute.
    state.config.cleanup_enabled = true;
    assert!(Cleaner::is_due(&state, t));
    let run = cleaner.run_if_due(&mut state, t);
    assert!(run.blocked.is_none(), "unexpected block: {:?}", run.blocked);
    assert!(run.executed());
    assert_eq!(run.eligible, 0);
    assert_eq!(state.config.last_cleanup_unix, Some(t));
    Ok(())
}

#[test]
fn first_preview_lists_nothing_and_records_first_seen_in_state_toml() -> TestResult {
    let ws = Workspace::new("first_seen")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let a = ws.folder.join("a.txt");
    let b = ws.folder.join("b.txt");
    fs::write(&a, b"alpha")?;
    fs::write(&b, b"bravo-bytes")?;
    let nested = ws.folder.join("nested");
    fs::create_dir_all(&nested)?;
    fs::write(nested.join("deep.txt"), b"deep")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let preview = cleaner.preview(&mut state, t0)?;

    assert_eq!(preview.generated_unix, t0);
    assert_eq!(preview.days, 30);
    assert_eq!(preview.fingerprint, settings_fingerprint(&state.config));
    assert_eq!(preview.folders, vec![resolve_path(&ws.folder)?]);
    assert!(preview.refused_folders.is_empty());
    assert_eq!(preview.examined_files, 2, "subfolders are not scanned");
    assert!(preview.items.is_empty(), "files Sorta just saw are never eligible yet");
    assert!(preview.skipped.is_empty(), "too-recent files are not skips");
    assert_eq!(preview.total_bytes, 0);
    assert_eq!(state.ui.conflict, None);

    let resolved_a = resolve_entry_path(&a)?;
    let resolved_b = resolve_entry_path(&b)?;
    assert_eq!(
        state.agent.first_seen.len(),
        2,
        "only files directly in cleanup folders get a first-seen record"
    );
    let mut seen: Vec<PathBuf> = state
        .agent
        .first_seen
        .iter()
        .map(|seen| seen.path.clone())
        .collect();
    seen.sort();
    let mut expected = vec![resolved_a.clone(), resolved_b.clone()];
    expected.sort();
    assert_eq!(seen, expected);
    assert!(state
        .agent
        .first_seen
        .iter()
        .all(|seen| seen.first_seen_unix == t0));
    assert!(state
        .agent
        .first_seen
        .iter()
        .all(|seen| !norm_key(&seen.path).contains("deep.txt")));

    // The first-seen table is persisted in the agent-owned state.toml.
    save_agent_state_to(&ws.app, &state.agent)?;
    let loaded = load_agent_state_from(&ws.app);
    assert_eq!(loaded.first_seen, state.agent.first_seen);
    let text = fs::read_to_string(ws.app.join(STATE_FILE))?;
    assert!(text.contains("first_seen"));
    assert!(text.contains("first_seen_unix"));

    // A later preview does not refresh first-seen times.
    let later = cleaner.preview(&mut state, t0 + 5)?;
    assert!(later.items.is_empty());
    assert_eq!(later.examined_files, 2);
    assert!(state
        .agent
        .first_seen
        .iter()
        .all(|seen| seen.first_seen_unix == t0));

    assert_eq!(backend.recycle_calls(), 0);
    assert!(ws.records()?.is_empty());
    Ok(())
}

#[test]
fn file_becomes_eligible_only_after_full_threshold_since_first_seen() -> TestResult {
    let ws = Workspace::new("threshold")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let content = b"old content";
    let file = ws.folder.join("old.txt");
    fs::write(&file, content)?;

    let mut state = ws.accepted_state();
    // t0 is ahead of the real clock so the file's created/modified times can
    // never be later than its first-seen time.
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert!(first.items.is_empty());
    cleaner.confirm(&mut state, &first)?;

    let before = cleaner.preview(&mut state, t0 + 30 * DAY - 1)?;
    assert!(before.items.is_empty(), "one second short of 30 days is not enough");
    assert_eq!(before.examined_files, 1);
    assert!(before.skipped.is_empty());
    assert_eq!(before.total_bytes, 0);

    let at = cleaner.preview(&mut state, t0 + 30 * DAY)?;
    assert_eq!(at.items.len(), 1);
    let item = &at.items[0];
    let resolved = resolve_entry_path(&file)?;
    assert_eq!(item.path, resolved);
    assert_eq!(item.size, content.len() as u64);
    assert_eq!(item.first_seen_unix, t0);
    assert_eq!(item.last_activity_unix, t0);
    assert_eq!(at.total_bytes, content.len() as u64);
    assert_eq!(at.fingerprint, first.fingerprint);

    // Previewing never touches the file or the Recycle Bin.
    assert_eq!(backend.recycle_calls(), 0);
    assert!(ws.records()?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(fs::read(&file)?, content);
    Ok(())
}

#[test]
fn age_is_measured_from_the_latest_activity_and_threshold_is_clamped() -> TestResult {
    let ws = Workspace::new("latest_activity")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("edited.txt");
    fs::write(&file, b"v1")?;

    let mut state = ws.accepted_state();
    // "First seen" is earlier than the file's created/modified time, so the
    // later created/modified time must control the age.
    let first_now = now_unix() - 600;
    let first = cleaner.preview(&mut state, first_now)?;
    assert!(
        first.items.is_empty(),
        "the file was just discovered, whatever its file times say"
    );
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].first_seen_unix, first_now);

    // Long after first_seen + 30 days the file is listed and reveals the
    // activity time its age is really measured from.
    let preview = cleaner.preview(&mut state, first_now + 30 * DAY + 3_600)?;
    assert_eq!(preview.items.len(), 1);
    let item = preview.items[0].clone();
    assert_eq!(item.first_seen_unix, first_now);
    assert!(
        item.last_activity_unix > first_now,
        "created/modified ({}) must be later than first-seen ({first_now})",
        item.last_activity_unix
    );
    assert!(item.last_activity_unix <= now_unix());

    // 30 days after first_seen would have been enough if first-seen alone
    // counted. It does not: the later created/modified time moves the
    // eligibility point forward by the same amount.
    let from_first_seen = cleaner.preview(&mut state, first_now + 30 * DAY)?;
    assert!(
        from_first_seen.items.is_empty(),
        "eligibility must be measured from the latest activity, not first-seen"
    );

    let before = cleaner.preview(&mut state, item.last_activity_unix + 30 * DAY - 1)?;
    assert!(before.items.is_empty());
    let at = cleaner.preview(&mut state, item.last_activity_unix + 30 * DAY)?;
    assert_eq!(at.items.len(), 1);
    assert_eq!(at.items[0].last_activity_unix, item.last_activity_unix);
    assert_eq!(at.items[0].first_seen_unix, first_now);

    // Editing the file moves its age forward again: its modified time
    // becomes the newest activity (first-seen stays where it was). Wait for
    // the wall clock to tick over to the next second first, because file
    // times are compared at one-second resolution.
    let before_rewrite = now_unix();
    while now_unix() <= before_rewrite {
        std::thread::sleep(Duration::from_millis(25));
    }
    fs::write(&file, b"v2 with different content")?;
    let after_rewrite = now_unix();
    let refreshed = cleaner.preview(&mut state, after_rewrite + 30 * DAY)?;
    assert_eq!(refreshed.items.len(), 1);
    let rewritten = &refreshed.items[0];
    assert!(
        rewritten.last_activity_unix >= before_rewrite
            && rewritten.last_activity_unix <= after_rewrite,
        "the modified time must become the newest activity"
    );
    assert!(
        rewritten.last_activity_unix > item.last_activity_unix,
        "the rewrite must push the activity time forward"
    );
    assert_eq!(rewritten.first_seen_unix, first_now);
    let too_early_after_rewrite =
        cleaner.preview(&mut state, rewritten.last_activity_unix + 30 * DAY - 1)?;
    assert!(too_early_after_rewrite.items.is_empty());

    // Threshold below the minimum clamps to 7 days...
    state.config.cleanup_after_days = 1;
    let min_before = cleaner.preview(&mut state, rewritten.last_activity_unix + 7 * DAY - 1)?;
    assert_eq!(min_before.days, 7);
    assert!(min_before.items.is_empty());
    let min_at = cleaner.preview(&mut state, rewritten.last_activity_unix + 7 * DAY)?;
    assert_eq!(min_at.days, 7);
    assert_eq!(min_at.items.len(), 1);

    // ...and an enormous value clamps to 3650 days.
    state.config.cleanup_after_days = 99_999;
    let max = cleaner.preview(&mut state, rewritten.last_activity_unix + 7 * DAY)?;
    assert_eq!(max.days, 3650);
    assert!(max.items.is_empty());
    Ok(())
}

#[test]
fn changing_threshold_or_folders_invalidates_confirmation() -> TestResult {
    let ws = Workspace::new("fingerprint")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let mut state = ws.accepted_state();
    let t = now_unix() + 60;

    let first = cleaner.preview(&mut state, t)?;
    cleaner.confirm(&mut state, &first)?;
    assert!(Cleaner::is_confirmed(&state));

    // Changing the age threshold requires a fresh preview and confirmation.
    state.config.cleanup_after_days = 14;
    assert!(!Cleaner::is_confirmed(&state));
    assert_eq!(
        cleaner.run(&mut state, t).blocked,
        Some(CleanupBlockReason::NeedsPreviewAndConfirmation)
    );
    assert_eq!(
        cleaner.confirm(&mut state, &first),
        Err(CleanupError::PreviewOutOfDate)
    );
    let second = cleaner.preview(&mut state, t)?;
    assert_ne!(second.fingerprint, first.fingerprint);
    assert_eq!(second.days, 14);
    cleaner.confirm(&mut state, &second)?;
    assert!(Cleaner::is_confirmed(&state));

    // Adding a cleanup folder invalidates the confirmation too.
    state.config.cleanup_folders.push(ws.other.clone());
    assert!(!Cleaner::is_confirmed(&state));
    assert_eq!(
        cleaner.run(&mut state, t).blocked,
        Some(CleanupBlockReason::NeedsPreviewAndConfirmation)
    );
    assert_eq!(
        cleaner.confirm(&mut state, &second),
        Err(CleanupError::PreviewOutOfDate)
    );
    let third = cleaner.preview(&mut state, t)?;
    assert_eq!(third.folders.len(), 2);
    cleaner.confirm(&mut state, &third)?;
    assert!(Cleaner::is_confirmed(&state));

    // Removing a cleanup folder invalidates it as well.
    state.config.cleanup_folders.remove(0);
    assert!(!Cleaner::is_confirmed(&state));
    assert_eq!(
        cleaner.confirm(&mut state, &third),
        Err(CleanupError::PreviewOutOfDate)
    );
    confirmed(&cleaner, &mut state, t)?;
    assert!(Cleaner::is_confirmed(&state));

    // The fingerprint covers the folder *set*: re-listing the same folder,
    // in another order or spelling, is not a settings change.
    state.config.cleanup_folders.push(ws.other.clone());
    assert!(Cleaner::is_confirmed(&state));
    state.config.cleanup_folders = vec![
        PathBuf::from(ws.other.to_string_lossy().to_uppercase()),
        PathBuf::from(format!("{}\\", ws.other.display())),
    ];
    assert!(
        Cleaner::is_confirmed(&state),
        "the same folder spelled differently is the same cleanup setting"
    );
    let run = cleaner.run(&mut state, t);
    assert!(run.executed(), "unexpected block: {:?}", run.blocked);
    assert_eq!(run.folders.len(), 1, "a duplicated folder is scanned once");

    // Changing the threshold back is a new setting again.
    state.config.cleanup_after_days = 30;
    assert!(!Cleaner::is_confirmed(&state));
    confirmed(&cleaner, &mut state, t)?;
    assert!(Cleaner::is_confirmed(&state));
    Ok(())
}

// ---------------------------------------------------------------------------
// What cleanup considers: folders, entry policy, locks, pre-check
// ---------------------------------------------------------------------------

#[test]
fn preview_applies_entry_policy_and_never_enters_subfolders() -> TestResult {
    let ws = Workspace::new("entry_policy")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let normal = ws.folder.join("normal.txt");
    fs::write(&normal, b"normal content")?;
    let hidden = ws.folder.join("hidden.txt");
    let system = ws.folder.join("system.txt");
    fs::write(&hidden, b"h")?;
    fs::write(&system, b"s")?;
    set_attrs(&hidden, FILE_ATTRIBUTE_HIDDEN)?;
    set_attrs(&system, FILE_ATTRIBUTE_SYSTEM)?;
    let mut expected = vec![
        ("hidden.txt".to_string(), SkipReason::Hidden),
        ("system.txt".to_string(), SkipReason::System),
        ("shortcut.lnk".to_string(), SkipReason::LinkFile),
        ("site.url".to_string(), SkipReason::LinkFile),
        ("desktop.ini".to_string(), SkipReason::SystemFile),
        ("thumbs.db".to_string(), SkipReason::SystemFile),
        ("download.crdownload".to_string(), SkipReason::PartialDownload),
        ("archive.zip.part".to_string(), SkipReason::PartialDownload),
        ("scratch.tmp".to_string(), SkipReason::PartialDownload),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, _) in &expected {
        if *name != "hidden.txt" && *name != "system.txt" {
            fs::write(ws.folder.join(name), b"x")?;
        }
    }
    let nested = ws.folder.join("nested");
    fs::create_dir_all(&nested)?;
    fs::write(nested.join("inner.txt"), b"inner")?;
    fs::write(nested.join("inner.tmp"), b"inner partial")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert_eq!(first.examined_files, 1, "only the plain file is examined");
    assert!(first.items.is_empty());
    let actual: Vec<(String, CleanupSkipReason)> = skip_map(&first.skipped);
    assert_eq!(actual.len(), expected.len(), "skips: {actual:?}");
    for ((name, reason), (actual_name, actual_reason)) in expected.iter().zip(&actual) {
        assert_eq!(name, actual_name);
        assert_eq!(&CleanupSkipReason::Entry(*reason), actual_reason);
    }
    // Disallowed entries never get a first-seen record.
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolve_entry_path(&normal)?);

    // 30 days later only the plain file is eligible; subfolders were never
    // entered and the disallowed entries are still reported as skips.
    let at = cleaner.preview(&mut state, t0 + 30 * DAY)?;
    assert_eq!(at.examined_files, 1);
    assert_eq!(at.items.len(), 1);
    assert_eq!(at.items[0].path, resolve_entry_path(&normal)?);
    assert_eq!(at.total_bytes, b"normal content".len() as u64);
    assert_eq!(skip_map(&at.skipped), actual);
    assert_eq!(state.agent.first_seen.len(), 1, "nested files are not tracked");
    assert!(nested.join("inner.txt").exists());
    assert_eq!(backend.recycle_calls(), 0);
    Ok(())
}

#[test]
fn refused_cleanup_folders_are_reported_and_never_scanned() -> TestResult {
    let ws = Workspace::new("refused_folders")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);

    // A valid folder with one plain file.
    let keep = ws.folder.join("keep.txt");
    fs::write(&keep, b"keep")?;
    // A protected folder with a file that must never be examined.
    fs::write(ws.protected.join("guarded.txt"), b"guarded")?;
    // An ignored folder (.git) with a file.
    let git = ws.folder.join("repo").join(".git");
    fs::create_dir_all(&git)?;
    fs::write(git.join("config"), b"git config")?;
    // A plain file configured as if it were a folder.
    let plain = ws.outside.join("plain.txt");
    fs::write(&plain, b"not a folder")?;
    // A hidden folder.
    let hidden_dir = ws.dir.path().join("hidden_folder");
    fs::create_dir_all(&hidden_dir)?;
    fs::write(hidden_dir.join("inside.txt"), b"inside")?;
    set_attrs(&hidden_dir, FILE_ATTRIBUTE_HIDDEN)?;

    let missing = ws.dir.path().join("does-not-exist");
    let relative = PathBuf::from("relative\\cleanup");
    let mut state = ws.accepted_state();
    state.config.cleanup_folders = vec![
        ws.folder.clone(),
        relative.clone(),
        missing.clone(),
        plain.clone(),
        ws.protected.clone(),
        git.clone(),
        hidden_dir.clone(),
    ];

    let mut t0 = now_unix() + 60;
    let preview = cleaner.preview(&mut state, t0)?;
    assert_eq!(preview.folders, vec![resolve_path(&ws.folder)?]);
    assert_eq!(preview.refused_folders.len(), 6);
    let mut refused: Vec<(String, FolderRefusal)> = preview
        .refused_folders
        .iter()
        .map(|refused| (refused.path.to_string_lossy().to_lowercase(), refused.reason))
        .collect();
    refused.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = vec![
        (relative.to_string_lossy().to_lowercase(), FolderRefusal::Relative),
        (missing.to_string_lossy().to_lowercase(), FolderRefusal::Missing),
        (plain.to_string_lossy().to_lowercase(), FolderRefusal::NotAFolder),
        (ws.protected.to_string_lossy().to_lowercase(), FolderRefusal::Protected),
        (git.to_string_lossy().to_lowercase(), FolderRefusal::IgnoredFolder),
        (hidden_dir.to_string_lossy().to_lowercase(), FolderRefusal::HiddenOrSystem),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(refused, expected);
    assert!(preview
        .refused_folders
        .iter()
        .all(|refused| !refused.detail.is_empty()));
    assert_eq!(preview.examined_files, 1, "only keep.txt is directly in the valid folder");
    assert!(preview.items.is_empty());
    assert!(preview.skipped.is_empty());
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolve_entry_path(&keep)?);

    // Even after 30 days nothing in a refused folder is ever proposed.
    t0 += 30 * DAY;
    let at = cleaner.preview(&mut state, t0)?;
    assert_eq!(at.items.len(), 1);
    assert_eq!(at.items[0].path, resolve_entry_path(&keep)?);
    assert_eq!(at.refused_folders.len(), 6);
    assert!(ws.protected.join("guarded.txt").exists());
    assert!(hidden_dir.join("inside.txt").exists());
    assert_eq!(backend.check_calls(), 1, "only keep.txt reached the Recycle Bin pre-check");
    Ok(())
}

#[test]
fn preview_skips_locked_files_and_files_the_recycle_bin_refuses() -> TestResult {
    let ws = Workspace::new("preview_skips")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let locked = ws.folder.join("locked.txt");
    let ok = ws.folder.join("ok.txt");
    fs::write(&locked, b"in use")?;
    fs::write(&ok, b"free")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert!(first.skipped.is_empty(), "nothing is probed before a file is old enough");
    assert_eq!(state.agent.first_seen.len(), 2);
    let t1 = t0 + 30 * DAY;

    // Another app holds locked.txt without sharing.
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&locked)?;
    let preview = cleaner.preview(&mut state, t1)?;
    assert_eq!(preview.items.len(), 1);
    assert_eq!(preview.items[0].path, resolve_entry_path(&ok)?);
    assert_eq!(
        skip_map(&preview.skipped),
        vec![("locked.txt".to_string(), CleanupSkipReason::Locked)]
    );
    // Release the exclusive handle before reading the file back.
    drop(handle);
    assert_eq!(fs::read(&locked)?, b"in use");

    // The Recycle Bin pre-check refuses ok.txt: it is not offered, while the
    // released locked.txt is now eligible.
    backend.set(|control| {
        control.refuse_recycle =
            Some("simulated: the Recycle Bin is disabled for this drive".to_string());
        control.refuse_only = Some("ok.txt".to_string());
    });
    let preview = cleaner.preview(&mut state, t1)?;
    assert_eq!(preview.items.len(), 1, "the released file is eligible now");
    assert_eq!(preview.items[0].path, resolve_entry_path(&locked)?);
    assert_eq!(
        skip_map(&preview.skipped),
        vec![(
            "ok.txt".to_string(),
            CleanupSkipReason::RecycleUnavailable(
                "simulated: the Recycle Bin is disabled for this drive".to_string()
            )
        )]
    );
    assert_eq!(preview.total_bytes, b"in use".len() as u64);

    // A preview is read-only: no conflict is raised, nothing is journaled,
    // and both files are untouched.
    assert_eq!(state.ui.conflict, None);
    assert!(ws.records()?.is_empty());
    assert_eq!(backend.recycle_calls(), 0);
    assert!(ok.exists());
    assert!(locked.exists());
    assert!(bin_names(&ws.bin)?.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Running cleanup
// ---------------------------------------------------------------------------

#[test]
fn run_recycles_only_old_files_and_records_journal_log_and_stats() -> TestResult {
    let ws = Workspace::new("run")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let old = ws.folder.join("old.txt");
    let old_bytes: &[u8] = b"old and forgotten";
    fs::write(&old, old_bytes)?;
    let expected_hash = blake3::hash(old_bytes).to_hex().to_string();
    let resolved_old = resolve_entry_path(&old)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert!(first.items.is_empty());
    cleaner.confirm(&mut state, &first)?;

    // A file created after the preview is not old enough.
    let fresh = ws.folder.join("fresh.txt");
    fs::write(&fresh, b"just arrived")?;
    let resolved_fresh = resolve_entry_path(&fresh)?;

    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);
    assert_eq!(run.blocked, None);
    assert!(run.executed());
    assert_eq!(run.folders, vec![resolve_path(&ws.folder)?]);
    assert!(run.refused_folders.is_empty());
    assert_eq!(run.eligible, 1);
    assert!(run.skipped.is_empty(), "skips: {:?}", run.skipped);
    assert!(run.failed.is_empty());
    assert_eq!(run.bytes, old_bytes.len() as u64);
    assert_eq!(run.recycled.len(), 1);
    let recycled = &run.recycled[0];
    assert_eq!(recycled.path, resolved_old);
    assert_eq!(recycled.size, old_bytes.len() as u64);
    assert_eq!(recycled.blake3, expected_hash);

    // Files: the old one moved into the (simulated) Recycle Bin, the new one stayed.
    assert!(!old.exists());
    assert_eq!(fs::read(ws.bin.join("old.txt"))?, old_bytes);
    assert_eq!(bin_names(&ws.bin)?, vec!["old.txt".to_string()]);
    assert_eq!(fs::read(&fresh)?, b"just arrived");
    assert_eq!(backend.recycle_calls(), 1);
    assert_eq!(
        backend.check_calls(),
        2,
        "one pre-check in the run scan and one right before recycling"
    );

    // Write-ahead journal: Planned before the recycle, Completed after it.
    let records = ws.records()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].id, records[1].id);
    assert_eq!(records[0].op, JournalOp::CleanupRecycle);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[0].source, resolved_old);
    assert_eq!(records[0].size, old_bytes.len() as u64);
    assert_eq!(records[0].blake3.as_deref(), Some(expected_hash.as_str()));
    assert_eq!(records[1].op, JournalOp::CleanupRecycle);
    assert_eq!(records[1].phase, JournalPhase::Completed);
    assert_eq!(records[1].destination, None);
    let raw = fs::read_to_string(ws.journal().path())?;
    assert!(raw.contains("\"cleanup_recycle\""));
    assert!(!raw.contains("\"aborted\""));

    // Activity log and monthly statistics.
    assert_eq!(state.agent.logs.len(), 1);
    let entry = &state.agent.logs[0];
    assert_eq!(entry.unix, t1);
    assert_eq!(entry.kind, LogKind::Cleanup);
    assert_eq!(entry.from.as_deref(), Some(resolved_old.as_path()));
    assert_eq!(entry.to, None);
    assert!(!entry.undoable, "a cleaned file cannot be moved back by Sorta's Undo");
    assert_eq!(entry.size, Some(old_bytes.len() as u64));
    assert_eq!(entry.blake3.as_deref(), Some(expected_hash.as_str()));
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, old_bytes.len() as u64);
    assert_eq!(state.agent.stats.month_key, month_key_from_unix(t1));
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    assert_eq!(state.agent.stats.files_organized, 0);

    // First-seen: the recycled file's record is gone; the new file is tracked.
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolved_fresh);
    assert_eq!(state.agent.first_seen[0].first_seen_unix, t1);
    assert_eq!(state.config.last_cleanup_unix, Some(t1));
    assert_eq!(state.ui.conflict, None);

    // Running again right away finds nothing and touches nothing.
    let again = cleaner.run(&mut state, t1 + 10);
    assert!(again.executed());
    assert_eq!(again.eligible, 0);
    assert!(again.recycled.is_empty());
    assert_eq!(backend.recycle_calls(), 1);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, old_bytes.len() as u64);
    assert!(fresh.exists());
    assert_eq!(state.config.last_cleanup_unix, Some(t1 + 10));
    Ok(())
}

#[test]
fn a_new_file_reusing_a_recycled_name_ages_from_scratch() -> TestResult {
    let ws = Workspace::new("reuse_name")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("report.txt");
    fs::write(&file, b"first version")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;
    let resolved = resolve_entry_path(&file)?;

    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);
    assert_eq!(run.recycled.len(), 1);
    assert!(!file.exists());
    assert!(state.agent.first_seen.is_empty());

    // A brand-new file with the same name must be aged again from zero.
    fs::write(&file, b"second version")?;
    let second_hash = blake3::hash(b"second version").to_hex().to_string();
    let t2 = t1 + 17;
    let run = cleaner.run(&mut state, t2);
    assert!(run.executed());
    assert_eq!(run.eligible, 0, "the new file was just seen");
    assert!(run.recycled.is_empty());
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolved);
    assert_eq!(state.agent.first_seen[0].first_seen_unix, t2);

    let too_soon = cleaner.run(&mut state, t2 + 30 * DAY - 1);
    assert!(too_soon.recycled.is_empty());
    assert!(file.exists());

    let due_at = t2 + 30 * DAY;
    let due = cleaner.run(&mut state, due_at);
    assert_eq!(due.recycled.len(), 1);
    assert_eq!(due.recycled[0].path, resolved);
    assert_eq!(due.recycled[0].blake3, second_hash);
    assert!(!file.exists());
    assert_eq!(backend.recycle_calls(), 2);
    assert_eq!(state.agent.logs.len(), 2);
    assert_eq!(state.agent.logs[0].blake3.as_deref(), Some(second_hash.as_str()));

    // The first recycle was counted in the month of `t1`. The due run happens
    // two months later, so the "this month" counter has rolled over and only
    // counts the second file; the earlier bytes were reported in their month.
    assert_ne!(month_key_from_unix(t1), month_key_from_unix(due_at));
    assert_eq!(
        state.agent.stats.cleaned_this_month_bytes,
        b"second version".len() as u64
    );
    assert_eq!(state.agent.stats.month_key, month_key_from_unix(due_at));
    Ok(())
}

#[test]
fn run_if_due_runs_weekly_after_confirmation() -> TestResult {
    let ws = Workspace::new("weekly")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    fs::write(&file, b"weekly cleanup")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert!(first.items.is_empty());
    cleaner.confirm(&mut state, &first)?;
    state.config.cleanup_enabled = true;

    let t1 = t0 + 30 * DAY;
    assert!(Cleaner::is_due(&state, t1));
    let run = cleaner.run_if_due(&mut state, t1);
    assert!(run.executed(), "unexpected block: {:?}", run.blocked);
    assert_eq!(run.recycled.len(), 1);
    assert_eq!(state.config.last_cleanup_unix, Some(t1));
    assert_eq!(backend.recycle_calls(), 1);

    // Six days, 23:59:59 later: not due.
    let nearly = t1 + CLEANUP_INTERVAL_SECS - 1;
    assert!(!Cleaner::is_due(&state, nearly));
    let blocked = cleaner.run_if_due(&mut state, nearly);
    assert_eq!(blocked.blocked, Some(CleanupBlockReason::NotDue));
    assert!(!blocked.executed());
    assert!(blocked.recycled.is_empty());
    assert_eq!(backend.recycle_calls(), 1);
    assert_eq!(state.config.last_cleanup_unix, Some(t1));

    // Exactly seven days later: due again.
    let t2 = t1 + CLEANUP_INTERVAL_SECS;
    assert_eq!(CLEANUP_INTERVAL_SECS, 7 * DAY);
    assert!(Cleaner::is_due(&state, t2));
    let run = cleaner.run_if_due(&mut state, t2);
    assert!(run.executed());
    assert_eq!(state.config.last_cleanup_unix, Some(t2));
    assert_eq!(backend.recycle_calls(), 1, "nothing was old enough on the second run");
    Ok(())
}

#[test]
fn run_time_recycle_precheck_refusal_skips_without_journal_and_sets_conflict() -> TestResult {
    let ws = Workspace::new("precheck_refusal")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    let content = b"precious";
    fs::write(&file, content)?;
    let resolved = resolve_entry_path(&file)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    // The scan's pre-check passes; the pre-check right before the recycle
    // call refuses (the Recycle Bin became unavailable mid-run).
    backend.set(|control| control.allow_checks = Some(1));
    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);

    assert!(run.executed());
    assert_eq!(run.eligible, 1);
    assert!(run.recycled.is_empty());
    assert!(run.failed.is_empty());
    assert_eq!(run.bytes, 0);
    assert_eq!(
        run.skipped,
        vec![sorta::cleaner::CleanupSkip {
            path: resolved.clone(),
            reason: CleanupSkipReason::RecycleUnavailable(
                "simulated: Recycle Bin became unavailable after the scan".to_string()
            ),
        }]
    );
    assert_eq!(backend.check_calls(), 2);
    assert_eq!(backend.recycle_calls(), 0, "the recycle call was never attempted");
    assert!(ws.records()?.is_empty(), "nothing was planned, so nothing is journaled");
    assert_eq!(fs::read(&file)?, content);
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.agent.first_seen.len(), 1, "the file is still tracked");
    assert_eq!(state.config.last_cleanup_unix, Some(t1));

    let conflict = state.ui.conflict.clone().ok_or("a conflict must be raised")?;
    assert_eq!(conflict.unix, t1);
    assert!(conflict.message.contains(&file.display().to_string()));
    assert!(conflict
        .message
        .contains("simulated: Recycle Bin became unavailable after the scan"));
    Ok(())
}

#[test]
fn scan_time_recycle_refusal_skips_and_keeps_the_file() -> TestResult {
    let ws = Workspace::new("scan_refusal")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    let content = b"still here";
    fs::write(&file, content)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    backend.set(|control| {
        control.refuse_recycle = Some("simulated: drive has no usable Recycle Bin".to_string())
    });
    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);

    assert!(run.executed());
    assert_eq!(run.eligible, 0, "a refused file is never listed as eligible");
    assert!(run.recycled.is_empty());
    assert!(run.failed.is_empty());
    assert_eq!(run.bytes, 0);
    let reason = CleanupSkipReason::RecycleUnavailable(
        "simulated: drive has no usable Recycle Bin".to_string(),
    );
    assert_eq!(run.skipped.len(), 1);
    assert_eq!(run.skipped[0].reason, reason);
    assert!(run.skipped[0].reason.message().contains("Recycle Bin"));
    assert!(run.skipped[0]
        .reason
        .message()
        .contains("simulated: drive has no usable Recycle Bin"));
    assert_eq!(run.skipped[0].path, resolve_entry_path(&file)?);

    assert_eq!(backend.check_calls(), 1);
    assert_eq!(backend.recycle_calls(), 0);
    assert!(ws.records()?.is_empty());
    assert_eq!(fs::read(&file)?, content);
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.ui.conflict, None, "the file was skipped, not half-touched");
    Ok(())
}

#[test]
fn recycle_call_failure_with_file_present_aborts_and_sets_conflict() -> TestResult {
    let ws = Workspace::new("recycle_fail_present")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    let content = b"still intact";
    fs::write(&file, content)?;
    let resolved = resolve_entry_path(&file)?;
    let hash = hash_file(&resolved)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    backend.set(|control| control.fail_recycle_call = true);
    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);

    assert!(run.executed());
    assert_eq!(run.eligible, 1);
    assert!(run.recycled.is_empty());
    assert!(run.failed.is_empty(), "a clean refusal is not an unexpected failure");
    assert_eq!(run.bytes, 0);
    assert_eq!(
        run.skipped,
        vec![sorta::cleaner::CleanupSkip {
            path: resolved.clone(),
            reason: CleanupSkipReason::RecycleUnavailable("simulated: recycle call failed".to_string()),
        }]
    );
    assert_eq!(backend.recycle_calls(), 1);

    // The write-ahead record was planned and then aborted; the file stayed.
    let records = ws.records()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].id, records[1].id);
    assert_eq!(records[0].op, JournalOp::CleanupRecycle);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[0].blake3.as_deref(), Some(hash.as_str()));
    assert_eq!(records[1].op, JournalOp::CleanupRecycle);
    assert_eq!(records[1].phase, JournalPhase::Aborted);
    let note = records[1].note.clone().unwrap_or_default();
    assert!(note.contains("Recycle Bin unavailable"), "note: {note}");
    assert!(note.contains("file left in place"), "note: {note}");

    assert_eq!(fs::read(&file)?, content);
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.config.last_cleanup_unix, Some(t1));

    let conflict = state.ui.conflict.clone().ok_or("a conflict must be raised")?;
    assert_eq!(conflict.unix, t1);
    assert!(conflict.message.contains(&file.display().to_string()));
    assert!(conflict.message.contains("simulated: recycle call failed"));
    Ok(())
}

#[test]
fn recycle_call_failure_with_file_gone_flags_needs_attention() -> TestResult {
    let ws = Workspace::new("recycle_fail_gone")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    fs::write(&file, b"vanishing")?;
    let resolved = resolve_entry_path(&file)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    backend.set(|control| {
        control.fail_recycle_call = true;
        control.remove_on_fail = true;
    });
    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);

    assert!(run.executed());
    assert_eq!(run.eligible, 1);
    assert!(run.recycled.is_empty());
    assert!(run.skipped.is_empty(), "the file is not simply left in place");
    assert_eq!(run.bytes, 0);
    assert_eq!(run.failed.len(), 1);
    assert_eq!(run.failed[0].path, resolved);
    assert_eq!(run.failed[0].stage, "recycle");
    assert_eq!(run.failed[0].message, "simulated: recycle call failed");
    assert!(!file.exists());

    let records = ws.records()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].phase, JournalPhase::NeedsAttention);
    let note = records[1].note.clone().unwrap_or_default();
    assert!(note.contains("no longer at its original path"), "note: {note}");

    // Nothing is logged or counted as cleaned: Sorta does not know where the
    // file went, so a human must look at it.
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.ui.conflict, None);
    Ok(())
}

#[test]
fn journal_failure_leaves_the_file_untouched_and_reports_it() -> TestResult {
    let ws = Workspace::new("journal_failure")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let file = ws.folder.join("old.txt");
    let content = b"not touched";
    fs::write(&file, content)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    // Make the journal path unwritable: a folder occupies the journal file
    // name, so appending the Planned record fails.
    fs::create_dir(ws.app.join(JOURNAL_FILE))?;

    let t1 = t0 + 30 * DAY;
    let run = cleaner.run(&mut state, t1);

    assert!(run.executed());
    assert_eq!(run.eligible, 1);
    assert!(run.recycled.is_empty());
    assert!(run.skipped.is_empty());
    assert_eq!(run.bytes, 0);
    assert_eq!(run.failed.len(), 1);
    assert_eq!(run.failed[0].path, resolve_entry_path(&file)?);
    assert_eq!(run.failed[0].stage, "journal");
    assert!(!run.failed[0].message.is_empty());

    // Without a durable Planned record the Recycle Bin is never called.
    assert_eq!(backend.recycle_calls(), 0);
    assert_eq!(fs::read(&file)?, content);
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.agent.first_seen.len(), 1);
    Ok(())
}

// ---------------------------------------------------------------------------
// Crash recovery of cleanup recycles (hand-written journal records)
// ---------------------------------------------------------------------------

fn cleanup_engine(ws: &Workspace, backend: &Arc<BinBackend>) -> Engine {
    Engine::with_parts(
        Journal::new(&ws.app),
        Box::new(SharedBackend(backend.clone())),
        ProtectedRoots::none(),
        Duration::ZERO,
    )
}

#[test]
fn recovery_logs_a_cleanup_recycle_that_crashed_before_logging_once() -> TestResult {
    let ws = Workspace::new("recover_completed")?;
    let backend = Arc::new(BinBackend::new(None));
    let engine = cleanup_engine(&ws, &backend);

    let file = ws.folder.join("gone.txt");
    let content: &[u8] = b"recycled before the crash";
    fs::write(&file, content)?;
    let resolved = resolve_entry_path(&file)?;
    let hash = hash_file(&resolved)?;
    // The recycle happened, then the process died before the log/stats update.
    fs::rename(&file, ws.bin.join("gone.txt"))?;

    let mut planned = JournalRecord::planned(new_op_id(), JournalOp::CleanupRecycle, resolved.clone());
    planned.size = content.len() as u64;
    planned.blake3 = Some(hash.clone());
    ws.journal().append(&planned)?;

    let mut state = AppState::default();
    state.config.accept_terms();
    let before = now_unix();
    let report = engine.recover(&mut state);
    let after = now_unix();

    assert!(!report.deferred, "deferred: {:?}", report.deferred_reason);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert_eq!(report.outcomes.len(), 1);
    let outcome = &report.outcomes[0];
    assert_eq!(outcome.id, planned.id);
    assert_eq!(outcome.op, JournalOp::CleanupRecycle);
    assert_eq!(outcome.source, resolved);
    assert!(matches!(outcome.outcome, RecoveryOutcome::Completed { .. }));
    assert!(report.compacted);
    assert!(ws.records()?.is_empty(), "the resolved record is compacted away");

    // Exactly one log entry and one statistics increment.
    assert_eq!(state.agent.logs.len(), 1);
    let entry = &state.agent.logs[0];
    assert!(entry.unix >= before && entry.unix <= after);
    assert_eq!(entry.kind, LogKind::Cleanup);
    assert_eq!(entry.from.as_deref(), Some(resolved.as_path()));
    assert_eq!(entry.to, None);
    assert!(!entry.undoable);
    assert_eq!(entry.size, Some(content.len() as u64));
    assert_eq!(entry.blake3.as_deref(), Some(hash.as_str()));
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, content.len() as u64);
    assert_eq!(state.agent.stats.month_key, current_month_key());
    assert_eq!(state.agent.stats.month_key, month_key_from_unix(entry.unix));

    // Recovery never calls the Recycle Bin again for a cleanup record.
    assert_eq!(backend.recycle_calls(), 0);
    assert_eq!(backend.check_calls(), 0);
    assert!(!file.exists());

    // A second recovery pass is a no-op.
    let second = engine.recover(&mut state);
    assert_eq!(second.ops_checked, 0);
    assert!(second.outcomes.is_empty());
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, content.len() as u64);

    // Even if the same Planned record were left pending again (the completion
    // append was lost too), the log and statistics are not duplicated.
    ws.journal().append(&planned)?;
    let third = engine.recover(&mut state);
    assert_eq!(third.ops_checked, 1);
    assert!(matches!(
        third.outcomes[0].outcome,
        RecoveryOutcome::Completed { .. }
    ));
    assert_eq!(state.agent.logs.len(), 1, "the log entry must not be duplicated");
    assert_eq!(
        state.agent.stats.cleaned_this_month_bytes,
        content.len() as u64,
        "cleaned bytes must not be counted twice"
    );
    assert!(ws.records()?.is_empty());
    Ok(())
}

#[test]
fn recovery_aborts_when_the_file_is_intact_and_flags_when_it_changed() -> TestResult {
    // --- The recycle never happened: the exact recorded file is still there.
    let ws = Workspace::new("recover_abort")?;
    let backend = Arc::new(BinBackend::new(Some(ws.bin.clone())));
    let engine = cleanup_engine(&ws, &backend);
    let file = ws.folder.join("intact.txt");
    let content: &[u8] = b"left in place";
    fs::write(&file, content)?;
    let resolved = resolve_entry_path(&file)?;
    let hash = hash_file(&resolved)?;
    let mut planned = JournalRecord::planned(new_op_id(), JournalOp::CleanupRecycle, resolved.clone());
    planned.size = content.len() as u64;
    planned.blake3 = Some(hash);
    ws.journal().append(&planned)?;

    let mut state = AppState::default();
    state.config.accept_terms();
    let report = engine.recover(&mut state);
    assert_eq!(report.ops_checked, 1);
    assert_eq!(report.outcomes.len(), 1);
    match &report.outcomes[0].outcome {
        RecoveryOutcome::RolledBack { note } => {
            let note = note.clone().unwrap_or_default();
            assert!(note.contains("left in place"), "note: {note}");
        }
        other => return Err(format!("expected RolledBack, got {other:?}").into()),
    }
    assert!(report.compacted);
    assert!(ws.records()?.is_empty());
    assert_eq!(fs::read(&file)?, content);
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(backend.recycle_calls(), 0);

    // --- The file at the recorded path is no longer the recorded file.
    let ws = Workspace::new("recover_changed")?;
    let backend = Arc::new(BinBackend::new(Some(ws.bin.clone())));
    let engine = cleanup_engine(&ws, &backend);
    let file = ws.folder.join("changed.txt");
    let original: &[u8] = b"what cleanup hashed";
    fs::write(&file, original)?;
    let resolved = resolve_entry_path(&file)?;
    let hash = hash_file(&resolved)?;
    let mut planned = JournalRecord::planned(new_op_id(), JournalOp::CleanupRecycle, resolved.clone());
    planned.size = original.len() as u64;
    planned.blake3 = Some(hash);
    ws.journal().append(&planned)?;

    // Someone replaced the file with different content before recovery ran.
    let replacement: &[u8] = b"a completely different file";
    fs::write(&file, replacement)?;

    let mut state = AppState::default();
    state.config.accept_terms();
    let report = engine.recover(&mut state);
    assert_eq!(report.ops_checked, 1);
    assert_eq!(report.outcomes.len(), 1);
    match &report.outcomes[0].outcome {
        RecoveryOutcome::NeedsAttention { note } => {
            assert!(note.contains("no longer the file"), "note: {note}");
        }
        other => return Err(format!("expected NeedsAttention, got {other:?}").into()),
    }
    // The journal is compacted, but the unresolved record is kept in it.
    assert!(report.compacted);
    assert_eq!(fs::read(&file)?, replacement, "the changed file is left untouched");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    let kept = ws.records()?;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, planned.id);
    assert_eq!(kept[0].phase, JournalPhase::NeedsAttention);

    // The unresolved record is reported again on the next pass and still
    // nothing is changed.
    let again = engine.recover(&mut state);
    assert_eq!(again.ops_checked, 1);
    assert!(matches!(
        again.outcomes[0].outcome,
        RecoveryOutcome::NeedsAttention { .. }
    ));
    assert_eq!(ws.records()?.len(), 1);
    assert_eq!(fs::read(&file)?, replacement);
    assert_eq!(backend.recycle_calls(), 0);
    Ok(())
}

// ---------------------------------------------------------------------------
// Whole-drive Recycle Bin capacity (simulated sizes)
// ---------------------------------------------------------------------------

/// The files in `items`, in scan order, as `(file name, size)` pairs.
fn planned_names(items: &[sorta::cleaner::CleanupItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            item.path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn preview_and_run_stay_within_the_drive_recycle_bin_limit() -> TestResult {
    let ws = Workspace::new("bin_capacity")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    // The drive's Recycle Bin already holds 40 bytes and its limit is 130
    // bytes, so this cleanup may add at most 90 bytes. (All sizes simulated.)
    backend.set(|control| {
        control.bin_capacity = Some(130);
        control.bin_used = 40;
    });
    let files = [
        ("a.txt", 30usize),
        ("b.txt", 30),
        ("c.txt", 30),
        ("d.txt", 1),
    ];
    for (name, len) in files {
        fs::write(ws.folder.join(name), vec![b'x'; len])?;
    }
    let resolved_d = resolve_entry_path(&ws.folder.join("d.txt"))?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    assert!(first.items.is_empty(), "nothing is old enough yet");
    cleaner.confirm(&mut state, &first)?;

    // Preview: a, b and c fill the remaining 90 bytes exactly; d (1 byte)
    // does not fit on top of them and is skipped before anything happens.
    let t1 = t0 + 30 * DAY;
    let preview = cleaner.preview(&mut state, t1)?;
    assert_eq!(planned_names(&preview.items), vec!["a.txt", "b.txt", "c.txt"]);
    assert_eq!(preview.total_bytes, 90);
    let skips = skip_map(&preview.skipped);
    assert_eq!(skips.len(), 1, "skips: {skips:?}");
    assert_eq!(skips[0].0, "d.txt");
    let CleanupSkipReason::RecycleUnavailable(detail) = &skips[0].1 else {
        return Err(format!("expected RecycleUnavailable for d.txt, got {:?}", skips[0].1).into());
    };
    assert!(detail.contains("the file is 1 bytes"), "{detail}");
    assert!(detail.contains("drive C:"), "{detail}");
    assert!(detail.contains("40 bytes are already in the Recycle Bin"), "{detail}");
    assert!(detail.contains("this cleanup already plans 90 bytes"), "{detail}");
    assert!(detail.contains("limit is 130 bytes"), "{detail}");
    assert!(detail.contains("purge older Recycle Bin items"), "{detail}");

    // The preview shows the whole-drive budget it planned against.
    assert_eq!(
        preview.bin_space,
        vec![BinSpace {
            volume: "C:\\".to_string(),
            capacity_bytes: 130,
            used_bytes: 40,
            planned_bytes: 90,
        }]
    );
    assert_eq!(preview.bin_space[0].remaining_bytes(), 0);
    // A preview is read-only: no conflict, no journal record, no recycle.
    assert_eq!(state.ui.conflict, None);
    assert!(ws.records()?.is_empty());
    assert_eq!(backend.recycle_calls(), 0);
    assert_eq!(backend.bin_used(), 40);
    cleaner.confirm(&mut state, &preview)?;

    // Run: the same three files fill the bin to its limit; d stays.
    let run_at = t1 + 1;
    let run = cleaner.run(&mut state, run_at);
    assert_eq!(run.blocked, None);
    assert!(run.executed());
    assert_eq!(run.eligible, 3);
    assert_eq!(run.recycled.len(), 3);
    assert_eq!(run.bytes, 90);
    assert!(run.failed.is_empty());
    let run_skips = skip_map(&run.skipped);
    assert_eq!(run_skips.len(), 1, "skips: {run_skips:?}");
    assert_eq!(run_skips[0].0, "d.txt");
    assert!(matches!(run_skips[0].1, CleanupSkipReason::RecycleUnavailable(_)));
    assert_eq!(state.ui.conflict, None);

    // The simulated bin now holds a, b and c (40 + 90 = 130 bytes, exactly
    // the limit); d is left where it is.
    assert_eq!(bin_names(&ws.bin)?, vec!["a.txt", "b.txt", "c.txt"]);
    for name in ["a.txt", "b.txt", "c.txt"] {
        assert!(!ws.folder.join(name).exists(), "{name} was recycled");
    }
    assert_eq!(fs::read(ws.folder.join("d.txt"))?, vec![b'x'; 1]);
    assert_eq!(backend.bin_used(), 130);
    assert_eq!(backend.recycle_calls(), 3);
    // Checks: 4 in the preview scan (a, b, c, d), 4 in the run scan (a, b, c,
    // d), 3 in the recycle loop (a, b, c). d never reaches the recycle loop.
    assert_eq!(backend.check_calls(), 11);

    // Journal: Planned + Completed for each recycled file, nothing for d.
    let records = ws.records()?;
    assert_eq!(records.len(), 6);
    assert!(records.iter().all(|record| record.op == JournalOp::CleanupRecycle));
    assert_eq!(records.iter().filter(|r| r.phase == JournalPhase::Planned).count(), 3);
    assert_eq!(records.iter().filter(|r| r.phase == JournalPhase::Completed).count(), 3);
    assert!(records.iter().all(|record| record.source != resolved_d), "d.txt was never journaled");

    // Activity log and statistics cover only the three recycled files.
    assert_eq!(state.agent.logs.len(), 3);
    assert!(state.agent.logs.iter().all(|entry| entry.kind == LogKind::Cleanup && !entry.undoable));
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 90);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    // Only d.txt is still tracked as present in the cleanup folder.
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolved_d);
    assert_eq!(state.config.last_cleanup_unix, Some(run_at));
    Ok(())
}

#[test]
fn unreadable_recycle_bin_usage_skips_every_candidate() -> TestResult {
    let ws = Workspace::new("bin_usage_unreadable")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    let a = ws.folder.join("a.txt");
    let b = ws.folder.join("b.txt");
    fs::write(&a, b"first")?;
    fs::write(&b, b"second")?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    // The drive's current Recycle Bin usage cannot be read. Unknown usage is
    // never treated as an empty bin, so every candidate is skipped.
    let reason = "simulated: the current Recycle Bin usage for drive C: could not be read (access denied)";
    backend.set(|control| control.usage_error = Some(reason.to_string()));

    let t1 = t0 + 30 * DAY;
    let preview = cleaner.preview(&mut state, t1)?;
    assert!(preview.items.is_empty(), "nothing may be offered when the bin usage is unknown");
    assert_eq!(preview.total_bytes, 0);
    assert!(preview.bin_space.is_empty(), "no space figures without a readable usage");
    let expected_skips = vec![
        ("a.txt".to_string(), CleanupSkipReason::RecycleUnavailable(reason.to_string())),
        ("b.txt".to_string(), CleanupSkipReason::RecycleUnavailable(reason.to_string())),
    ];
    assert_eq!(skip_map(&preview.skipped), expected_skips);
    // A preview stays read-only and calm: no conflict, no journal, no recycle.
    assert_eq!(state.ui.conflict, None);
    assert!(ws.records()?.is_empty());
    assert_eq!(backend.recycle_calls(), 0);
    assert_eq!(backend.check_calls(), 2, "one check per file in the preview scan");
    cleaner.confirm(&mut state, &preview)?;

    // A run rescans under the same rules: 0 eligible, nothing recycled, both
    // files untouched and still tracked, nothing journaled, logged or counted.
    let run_at = t1 + 1;
    let run = cleaner.run(&mut state, run_at);
    assert_eq!(run.blocked, None);
    assert!(run.executed());
    assert_eq!(run.eligible, 0);
    assert!(run.recycled.is_empty());
    assert!(run.failed.is_empty());
    assert_eq!(run.bytes, 0);
    assert_eq!(skip_map(&run.skipped), expected_skips);
    assert_eq!(state.ui.conflict, None);
    assert_eq!(backend.check_calls(), 4, "two checks in the preview scan and two in the run scan");
    assert_eq!(backend.recycle_calls(), 0, "the recycle call is never attempted");
    assert!(ws.records()?.is_empty());
    assert_eq!(fs::read(&a)?, b"first");
    assert_eq!(fs::read(&b)?, b"second");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.config.last_cleanup_unix, Some(run_at));
    assert_eq!(state.agent.first_seen.len(), 2);
    Ok(())
}

#[test]
fn a_recycle_bin_that_fills_after_the_preview_is_rechecked_during_the_run() -> TestResult {
    let ws = Workspace::new("bin_fills_after_preview")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    backend.set(|control| {
        control.bin_capacity = Some(100);
        control.bin_used = 0;
    });
    let a = ws.folder.join("a.txt");
    let b = ws.folder.join("b.txt");
    fs::write(&a, vec![b'a'; 30])?;
    fs::write(&b, vec![b'b'; 30])?;
    let resolved_a = resolve_entry_path(&a)?;
    let resolved_b = resolve_entry_path(&b)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    // At preview time the bin is empty, so both files fit (60 of 100 bytes).
    let t1 = t0 + 30 * DAY;
    let preview = cleaner.preview(&mut state, t1)?;
    assert_eq!(planned_names(&preview.items), vec!["a.txt", "b.txt"]);
    assert_eq!(preview.total_bytes, 60);
    assert!(preview.skipped.is_empty());
    assert_eq!(
        preview.bin_space,
        vec![BinSpace {
            volume: "C:\\".to_string(),
            capacity_bytes: 100,
            used_bytes: 0,
            planned_bytes: 60,
        }]
    );
    cleaner.confirm(&mut state, &preview)?;

    // Before the run, other activity puts 60 more bytes into the bin. Only
    // 40 bytes remain: a (30 bytes) fits, b (30 bytes) no longer does.
    backend.set(|control| control.bin_used = 60);
    let run_at = t1 + 1;
    let run = cleaner.run(&mut state, run_at);
    assert_eq!(run.blocked, None);
    assert_eq!(run.eligible, 1);
    assert_eq!(run.recycled.len(), 1);
    assert_eq!(run.recycled[0].path, resolved_a);
    assert_eq!(run.recycled[0].size, 30);
    assert_eq!(run.bytes, 30);
    assert!(run.failed.is_empty());
    let skips = skip_map(&run.skipped);
    assert_eq!(skips.len(), 1, "skips: {skips:?}");
    assert_eq!(skips[0].0, "b.txt");
    let CleanupSkipReason::RecycleUnavailable(detail) = &skips[0].1 else {
        return Err(format!("expected RecycleUnavailable for b.txt, got {:?}", skips[0].1).into());
    };
    assert!(detail.contains("the file is 30 bytes"), "{detail}");
    assert!(detail.contains("drive C:"), "{detail}");
    assert!(detail.contains("60 bytes are already in the Recycle Bin"), "{detail}");
    assert!(detail.contains("this cleanup already plans 30 bytes"), "{detail}");
    assert!(detail.contains("limit is 100 bytes"), "{detail}");
    assert!(detail.contains("purge older Recycle Bin items"), "{detail}");
    assert_eq!(state.ui.conflict, None, "a scan-time capacity skip is reported, not a conflict");

    // Only a was handed to the bin; b is untouched and still tracked.
    assert!(!a.exists(), "a.txt was recycled");
    assert_eq!(fs::read(&b)?, vec![b'b'; 30]);
    assert_eq!(bin_names(&ws.bin)?, vec!["a.txt".to_string()]);
    assert_eq!(backend.recycle_calls(), 1);
    assert_eq!(backend.bin_used(), 90, "60 already there + 30 recycled = 90 of 100");
    assert_eq!(state.agent.first_seen.len(), 1);
    assert_eq!(state.agent.first_seen[0].path, resolved_b);
    let records = ws.records()?;
    assert_eq!(records.len(), 2, "Planned + Completed for a.txt only");
    assert_eq!(records[0].op, JournalOp::CleanupRecycle);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[0].source, resolved_a);
    assert_eq!(records[1].phase, JournalPhase::Completed);
    assert!(records.iter().all(|record| record.source != resolved_b));
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.logs[0].kind, LogKind::Cleanup);
    assert_eq!(state.agent.logs[0].from.as_deref(), Some(resolved_a.as_path()));
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 30);
    assert_eq!(state.config.last_cleanup_unix, Some(run_at));
    Ok(())
}

#[test]
fn recycle_loop_rechecks_capacity_and_keeps_files_that_no_longer_fit() -> TestResult {
    let ws = Workspace::new("bin_fills_during_run")?;
    let backend = ws.backend();
    let cleaner = ws.cleaner(&backend);
    backend.set(|control| {
        control.bin_capacity = Some(100);
        control.bin_used = 0;
        // The scan and the recycle loop see different usage: call 1-3 are the
        // preview's checks (a, b, c), calls 4-6 the run's own scan (a, b, c),
        // and call 7 is the first check in the recycle loop (a). At that
        // moment another program recycles 50 bytes, so the live usage is 50.
        control.usage_jump_at_check = Some((7, 50));
    });
    let a = ws.folder.join("a.txt");
    let b = ws.folder.join("b.txt");
    let c = ws.folder.join("c.txt");
    fs::write(&a, vec![b'a'; 40])?;
    fs::write(&b, vec![b'b'; 30])?;
    fs::write(&c, vec![b'c'; 30])?;
    let resolved_a = resolve_entry_path(&a)?;
    let resolved_b = resolve_entry_path(&b)?;
    let resolved_c = resolve_entry_path(&c)?;

    let mut state = ws.accepted_state();
    let t0 = now_unix() + 60;
    let first = cleaner.preview(&mut state, t0)?;
    cleaner.confirm(&mut state, &first)?;

    // Preview and the run's own scan both see an empty bin: 40 + 30 + 30 =
    // exactly 100 bytes fit, so all three files are eligible.
    let t1 = t0 + 30 * DAY;
    let preview = cleaner.preview(&mut state, t1)?;
    assert_eq!(planned_names(&preview.items), vec!["a.txt", "b.txt", "c.txt"]);
    assert_eq!(preview.total_bytes, 100);
    assert!(preview.skipped.is_empty());
    assert_eq!(
        preview.bin_space,
        vec![BinSpace {
            volume: "C:\\".to_string(),
            capacity_bytes: 100,
            used_bytes: 0,
            planned_bytes: 100,
        }]
    );
    cleaner.confirm(&mut state, &preview)?;

    // The recycle call for a fails (the bin changed underneath the run), so a
    // stays where it is. Its 40 reserved bytes are not released: with the 50
    // bytes now in the bin, b and c would each fit on their own (50 + 30 <=
    // 100) but not on top of what this run already set aside for a (50 + 40 +
    // 30 > 100), so the run skips both without ever handing them to the bin.
    backend.set(|control| control.fail_recycle_call = true);
    let run_at = t1 + 1;
    let run = cleaner.run(&mut state, run_at);

    assert_eq!(run.blocked, None);
    assert_eq!(run.eligible, 3, "the run's scan accepted all three files");
    assert!(run.recycled.is_empty());
    assert_eq!(run.bytes, 0);
    assert!(
        run.failed.is_empty(),
        "the failed recycle left a is a clean refusal, not an unexpected failure: {:?}",
        run.failed
    );

    let cumulative = "the file is 30 bytes and would not fit in the Recycle Bin for drive C: 50 bytes are already in the Recycle Bin, this cleanup already plans 40 bytes, and the limit is 100 bytes; recycling it would make Windows purge older Recycle Bin items";
    assert_eq!(
        run.skipped,
        vec![
            sorta::cleaner::CleanupSkip {
                path: resolved_a.clone(),
                reason: CleanupSkipReason::RecycleUnavailable("simulated: recycle call failed".to_string()),
            },
            sorta::cleaner::CleanupSkip {
                path: resolved_b.clone(),
                reason: CleanupSkipReason::RecycleUnavailable(cumulative.to_string()),
            },
            sorta::cleaner::CleanupSkip {
                path: resolved_c.clone(),
                reason: CleanupSkipReason::RecycleUnavailable(cumulative.to_string()),
            },
        ]
    );

    // Only a reached the recycle call (and it failed); b and c were stopped
    // by the budget before hashing, journaling or recycling.
    assert_eq!(backend.recycle_calls(), 1);
    // Checks: 3 in the preview, 3 in the run scan, 3 in the recycle loop (a,
    // b, c each pass the per-file check against the live 50 bytes).
    assert_eq!(backend.check_calls(), 9);
    assert_eq!(backend.bin_used(), 50, "the external 50 bytes only");

    // Every file is still in place and unchanged.
    assert_eq!(fs::read(&a)?, vec![b'a'; 40]);
    assert_eq!(fs::read(&b)?, vec![b'b'; 30]);
    assert_eq!(fs::read(&c)?, vec![b'c'; 30]);
    assert!(bin_names(&ws.bin)?.is_empty());

    // Journal: a was planned and its recycle aborted; b and c were never
    // journaled. Nothing was logged or counted.
    let records = ws.records()?;
    assert_eq!(records.len(), 2, "records: {records:?}");
    assert_eq!(records[0].id, records[1].id);
    assert_eq!(records[0].op, JournalOp::CleanupRecycle);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[0].source, resolved_a);
    assert_eq!(records[1].phase, JournalPhase::Aborted);
    assert!(records.iter().all(|record| record.source != resolved_b && record.source != resolved_c));
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.cleaned_this_month_bytes, 0);
    assert_eq!(state.agent.first_seen.len(), 3, "all three files are still tracked");
    assert_eq!(state.config.last_cleanup_unix, Some(run_at));

    // The last skip (c) is the conflict surfaced to the user.
    let conflict = state.ui.conflict.clone().ok_or("a conflict must be raised")?;
    assert_eq!(conflict.unix, run_at);
    assert!(conflict.message.contains(&c.display().to_string()), "{}", conflict.message);
    assert!(conflict.message.contains("already plans 40 bytes"), "{}", conflict.message);
    assert!(conflict.message.contains("50 bytes are already in the Recycle Bin"), "{}", conflict.message);
    assert!(conflict.message.contains("limit is 100 bytes"), "{}", conflict.message);
    assert!(conflict.message.contains("left in place"), "{}", conflict.message);
    Ok(())
}
