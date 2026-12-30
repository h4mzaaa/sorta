//! Batch 2 integration tests for `sorta::engine` (moves, duplicates, undo,
//! recovery).
//!
//! Every test works only inside a uniquely named temporary folder under
//! `%TEMP%` that is removed on drop. The real Windows APIs (`MoveFileExW`,
//! `GetFileAttributesW`, lock probe, BLAKE3, attributes, junctions) are
//! exercised on those temp files. Multi-volume moves, the Recycle Bin and
//! crashes are **simulated** through the injectable backend:
//!
//! * volumes: the test backend reports volume 2 for the destination tree and
//!   volume 1 everywhere else (no second disk is required);
//! * Recycle Bin: a plain folder inside the temp folder receives "recycled"
//!   files through a normal rename (`trash::delete` is never called). The
//!   fail-closed pre-check (`check_recycle`) is simulated too: a test can
//!   refuse it outright (`refuse_recycle`), make only the recycle call fail
//!   (`fail_recycle_call`), or give the simulated bin a size limit
//!   (`bin_capacity`) and bytes already stored in it (`bin_used`), which every
//!   completed simulated recycle adds to. The real capability check and the
//!   real Recycle Bin are covered by the `#[ignore]` tests in
//!   `tests/recycle_real.rs`;
//! * crashes: injected panics caught with `catch_unwind`, plus hand-written
//!   journal records. No real power loss or process kill is involved.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use sorta::config::{
    now_unix, year_month_path, AppState, DuplicateMode, LogEntry, LogKind, Rule,
};
use sorta::engine::{
    gate_reason, Engine, EngineError, FileBackend, PlanAction, ProcessOutcome, RecycleFailure,
    RecycleRefusal, RecoveredOp, RecoveryOutcome, SkipReason, UndoOutcome, DUPLICATES_FOLDER,
    TEMP_FILE_PREFIX, TEMP_FILE_SUFFIX,
};
use sorta::journal::{
    Journal, JournalOp, JournalPhase, JournalRecord, JOURNAL_FILE, JOURNAL_VERSION,
};
use sorta::recycle::{fits_in_bin, BinSpace};
use sorta::safety::{
    hash_file, path_is_same_or_inside, sanitize_imported_rules, ProtectedKind, ProtectedRoots,
    RuleIssueKind,
};
use windows_sys::Win32::Storage::FileSystem::{
    SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

// ---------------------------------------------------------------------------
// Temporary folders
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b2_engine_{name}_{}_{n}",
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
    use std::os::windows::ffi::OsStrExt;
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
// Simulated backend (volumes, Recycle Bin, failures, crashes)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct BackendControl {
    /// Paths equal to or inside this folder report volume 2; everything else 1.
    other_volume_root: Option<PathBuf>,
    /// Simulated Recycle Bin folder (`None` = Recycle Bin unavailable).
    recycle_dir: Option<PathBuf>,
    /// Pre-check refusal reason. When set, `check_recycle` refuses every path
    /// with this reason, and `recycle_file` refuses too (defence in depth),
    /// even though `recycle_dir` is present.
    refuse_recycle: Option<String>,
    /// The pre-check passes, but the recycle call itself fails (simulates the
    /// Recycle Bin becoming unavailable between the check and the call).
    fail_recycle_call: bool,
    fail_copy: bool,
    corrupt_copy: bool,
    /// Write half of the file into the temp copy, then panic (crash mid-copy).
    panic_in_copy: bool,
    /// Copy the whole file, then panic (crash before verification).
    panic_after_copy: bool,
    /// Panic before recycling the source.
    panic_before_recycle: bool,
    /// Move the source into the simulated bin, then panic.
    panic_after_recycle: bool,
    /// Simulated Recycle Bin limit in bytes (`None` = no limit). When set,
    /// `check_recycle` refuses a file that would not fit into `bin_used` plus
    /// the file's size. Every completed `recycle_file` adds the recycled
    /// file's size to `bin_used`, so the live usage includes what this run
    /// already recycled, like the real Recycle Bin.
    bin_capacity: Option<u64>,
    /// Simulated bytes already in the Recycle Bin before the test started.
    bin_used: u64,
}

struct TestBackend {
    control: Mutex<BackendControl>,
    check_recycle_calls: AtomicU64,
    recycle_calls: AtomicU64,
    copy_calls: AtomicU64,
}

impl TestBackend {
    fn new(recycle_dir: Option<PathBuf>) -> Self {
        Self {
            control: Mutex::new(BackendControl {
                recycle_dir,
                ..BackendControl::default()
            }),
            check_recycle_calls: AtomicU64::new(0),
            recycle_calls: AtomicU64::new(0),
            copy_calls: AtomicU64::new(0),
        }
    }

    fn set(&self, update: impl FnOnce(&mut BackendControl)) {
        if let Ok(mut guard) = self.control.lock() {
            update(&mut guard);
        }
    }

    fn check_recycle_calls(&self) -> u64 {
        self.check_recycle_calls.load(Ordering::SeqCst)
    }

    fn recycle_calls(&self) -> u64 {
        self.recycle_calls.load(Ordering::SeqCst)
    }

    fn copy_calls(&self) -> u64 {
        self.copy_calls.load(Ordering::SeqCst)
    }
}

impl FileBackend for TestBackend {
    fn volume_id(&self, path: &Path) -> io::Result<u32> {
        let other = {
            let guard = self
                .control
                .lock()
                .map_err(|_| io::Error::other("backend lock poisoned"))?;
            guard.other_volume_root.clone()
        };
        match other {
            Some(root) if path_is_same_or_inside(path, &root) => Ok(2),
            _ => Ok(1),
        }
    }

    /// Simulated fail-closed pre-check: refuses when the test turned the
    /// simulated Recycle Bin off for a path (`refuse_recycle`), when there is
    /// no simulated bin at all, or when the file would not fit into the
    /// simulated bin limit (`bin_capacity` minus `bin_used`). Never touches
    /// the real Recycle Bin.
    fn check_recycle(&self, path: &Path) -> Result<BinSpace, RecycleRefusal> {
        self.check_recycle_calls.fetch_add(1, Ordering::SeqCst);
        let guard = self.control.lock().map_err(|_| RecycleRefusal {
            message: "backend lock poisoned".to_string(),
        })?;
        if let Some(reason) = &guard.refuse_recycle {
            return Err(RecycleRefusal {
                message: reason.clone(),
            });
        }
        if guard.recycle_dir.is_none() {
            return Err(RecycleRefusal {
                message: "simulated: Recycle Bin unavailable".to_string(),
            });
        }
        let used = guard.bin_used;
        if let Some(limit) = guard.bin_capacity {
            let size = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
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
            capacity_bytes: guard.bin_capacity.unwrap_or(u64::MAX / 2),
            used_bytes: used,
            planned_bytes: 0,
        })
    }

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64> {
        self.copy_calls.fetch_add(1, Ordering::SeqCst);
        let (fail, corrupt, panic_in, panic_after) = {
            let guard = self
                .control
                .lock()
                .map_err(|_| io::Error::other("backend lock poisoned"))?;
            (
                guard.fail_copy,
                guard.corrupt_copy,
                guard.panic_in_copy,
                guard.panic_after_copy,
            )
        };
        if fail {
            return Err(io::Error::other("simulated copy failure"));
        }
        if panic_in {
            let data = fs::read(from)?;
            let half = data.len() / 2;
            fs::write(to, &data[..half])?;
            std::panic::panic_any("simulated crash during copy");
        }
        if corrupt {
            let mut data = fs::read(from)?;
            if data.is_empty() {
                data.push(0);
            }
            data[0] ^= 0xFF;
            fs::write(to, &data)?;
            return Ok(data.len() as u64);
        }
        let written = fs::copy(from, to)?;
        if panic_after {
            std::panic::panic_any("simulated crash after copy");
        }
        Ok(written)
    }

    fn recycle_file(&self, path: &Path) -> Result<(), RecycleFailure> {
        self.recycle_calls.fetch_add(1, Ordering::SeqCst);
        let (bin, fail_call, refused, panic_before, panic_after) = {
            let guard = self
                .control
                .lock()
                .map_err(|_| RecycleFailure {
                    message: "backend lock poisoned".to_string(),
                })?;
            (
                guard.recycle_dir.clone(),
                guard.fail_recycle_call,
                guard.refuse_recycle.clone(),
                guard.panic_before_recycle,
                guard.panic_after_recycle,
            )
        };
        // Defence in depth, like `SystemBackend::recycle_file`: a path the
        // pre-check refuses is never handed to the simulated bin either.
        if let Some(reason) = refused {
            return Err(RecycleFailure { message: reason });
        }
        if panic_before {
            std::panic::panic_any("simulated crash before recycle");
        }
        let Some(bin) = bin else {
            return Err(RecycleFailure {
                message: "simulated: Recycle Bin unavailable".to_string(),
            });
        };
        if fail_call {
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
        if let Ok(meta) = fs::metadata(&target) {
            if let Ok(mut guard) = self.control.lock() {
                guard.bin_used = guard.bin_used.saturating_add(meta.len());
            }
        }
        if panic_after {
            std::panic::panic_any("simulated crash after recycle");
        }
        Ok(())
    }
}

/// Lets the engine own a `Box<dyn FileBackend>` while the test keeps access
/// to the same `TestBackend` for changing knobs between steps.
struct SharedBackend(Arc<TestBackend>);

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

    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64> {
        self.0.copy_file(from, to)
    }
}

// ---------------------------------------------------------------------------
// Workspace and fixture helpers
// ---------------------------------------------------------------------------

struct Workspace {
    dir: TempDir,
    src: PathBuf,
    dst: PathBuf,
    bin: PathBuf,
    app: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> io::Result<Self> {
        let dir = TempDir::new(name)?;
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        let bin = dir.path().join("simulated_recycle_bin");
        let app = dir.path().join("appdata");
        for path in [&src, &dst, &bin, &app] {
            fs::create_dir_all(path)?;
        }
        Ok(Self {
            dir,
            src,
            dst,
            bin,
            app,
        })
    }

    /// Backend with a working simulated Recycle Bin and a single volume.
    fn backend(&self) -> Arc<TestBackend> {
        Arc::new(TestBackend::new(Some(self.bin.clone())))
    }

    /// Backend that reports the destination tree as volume 2.
    fn cross_volume_backend(&self) -> Arc<TestBackend> {
        let backend = self.backend();
        let dst = self.dst.clone();
        backend.set(move |control| control.other_volume_root = Some(dst));
        backend
    }

    fn engine(&self, backend: &Arc<TestBackend>) -> Engine {
        Engine::with_parts(
            Journal::new(&self.app),
            Box::new(SharedBackend(backend.clone())),
            ProtectedRoots::none(),
            Duration::ZERO,
        )
    }

    fn engine_with_window(&self, backend: &Arc<TestBackend>, window: Duration) -> Engine {
        Engine::with_parts(
            Journal::new(&self.app),
            Box::new(SharedBackend(backend.clone())),
            ProtectedRoots::none(),
            window,
        )
    }

    fn journal(&self) -> Journal {
        Journal::new(&self.app)
    }

    fn records(&self) -> io::Result<Vec<JournalRecord>> {
        Ok(self.journal().load()?.records)
    }

    fn latest(&self, id: &str) -> io::Result<Option<JournalRecord>> {
        Ok(self
            .records()?
            .into_iter()
            .rev()
            .find(|record| record.id == id))
    }
}

fn accepted_state() -> AppState {
    let mut state = AppState::default();
    state.config.accept_terms();
    state
}

fn add_rule(state: &mut AppState, rule: Rule) -> u64 {
    let id = rule.id;
    state.config.rules.push(rule);
    id
}

fn preview_and_enable(engine: &Engine, state: &mut AppState, rule_id: u64) -> TestResult {
    engine.preview_rule(state, rule_id)?;
    engine.set_rule_enabled(state, rule_id, true)?;
    Ok(())
}

/// A pdf rule from `src` to `dst`, added to the state (disabled).
fn pdf_rule(state: &mut AppState, ws: &Workspace) -> u64 {
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".to_string()];
    add_rule(state, rule)
}

fn fingerprint(bytes: &[u8]) -> (u64, String) {
    (bytes.len() as u64, blake3::hash(bytes).to_hex().to_string())
}

fn temp_path(dst_dir: &Path, op_id: &str) -> PathBuf {
    dst_dir.join(format!("{TEMP_FILE_PREFIX}{op_id}{TEMP_FILE_SUFFIX}"))
}

fn bin_names(bin: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(bin)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn dir_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn skipped_reason(outcome: &ProcessOutcome) -> Option<SkipReason> {
    match outcome {
        ProcessOutcome::Skipped { reason, .. } => Some(*reason),
        _ => None,
    }
}

fn moved(outcome: ProcessOutcome) -> Result<sorta::engine::MovedInfo, String> {
    match outcome {
        ProcessOutcome::Moved(info) => Ok(info),
        other => Err(format!("expected Moved, got {other:?}")),
    }
}

// ---------------------------------------------------------------------------
// Gates
// ---------------------------------------------------------------------------

#[test]
fn engine_new_uses_production_defaults_without_touching_files() -> TestResult {
    let ws = Workspace::new("defaults")?;
    let engine = Engine::new(&ws.app);
    assert_eq!(engine.journal().path(), ws.app.join(JOURNAL_FILE));
    assert_eq!(
        engine.stability_window(),
        sorta::engine::DEFAULT_STABILITY_WINDOW
    );
    assert_eq!(engine.stability_window(), Duration::from_millis(500));
    assert_eq!(
        engine.protected().check(Path::new("C:/")),
        Some(ProtectedKind::DriveRoot)
    );
    assert!(!ws.journal().path().exists(), "constructing the engine touches nothing");
    Ok(())
}

#[test]
fn gates_block_every_operation_before_terms_are_accepted() -> TestResult {
    let ws = Workspace::new("gates")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = AppState::default(); // terms not accepted
    let file = ws.src.join("a.pdf");
    fs::write(&file, b"hello")?;

    assert_eq!(gate_reason(&state), Some(SkipReason::EulaNotAccepted));
    assert!(!state.file_ops_allowed());

    let outcome = engine.organize_file(&mut state, &file);
    assert_eq!(skipped_reason(&outcome), Some(SkipReason::EulaNotAccepted));
    assert!(file.exists(), "file untouched");
    assert!(!ws.journal().path().exists(), "no journal record without accepted terms");
    assert!(state.agent.logs.is_empty());

    // Preview is read-only but still requires the EULA.
    let rule_id = pdf_rule(&mut state, &ws);
    assert_eq!(
        engine.preview_rule(&mut state, rule_id),
        Err(EngineError::EulaNotAccepted)
    );
    assert!(!state.config.rules[0].previewed);

    match engine.undo_last(&mut state) {
        UndoOutcome::Blocked { reason } => assert!(reason.contains("Terms")),
        other => return Err(format!("undo must be blocked, got {other:?}").into()),
    }

    let report = engine.recover(&mut state);
    assert!(report.deferred, "recovery is deferred while terms are not accepted");
    assert_eq!(
        report.deferred_reason.as_deref(),
        Some(SkipReason::EulaNotAccepted.message())
    );
    assert!(report.outcomes.is_empty());
    assert!(!ws.journal().path().exists());
    Ok(())
}

#[test]
fn pause_and_safe_mode_block_operations_and_defer_recovery() -> TestResult {
    let ws = Workspace::new("pause")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let file = ws.src.join("a.pdf");
    fs::write(&file, b"payload")?;

    // Paused.
    state.config.paused = true;
    assert_eq!(gate_reason(&state), Some(SkipReason::Paused));
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &file)),
        Some(SkipReason::Paused)
    );
    assert!(file.exists());
    assert!(ws.records()?.is_empty(), "paused runs write nothing");
    // Previewing is still allowed while paused (read-only).
    assert!(engine.preview_rule(&mut state, rule_id).is_ok());

    // A pending journal record from an earlier crash must not be touched while paused.
    let mut pending = JournalRecord::planned(
        "op_paused".to_string(),
        JournalOp::Move,
        ws.src.join("ghost.pdf"),
    );
    pending.destination = Some(ws.dst.join("ghost.pdf"));
    ws.journal().append(&pending)?;
    let report = engine.recover(&mut state);
    assert!(report.deferred);
    assert_eq!(
        report.deferred_reason.as_deref(),
        Some(SkipReason::Paused.message())
    );
    assert_eq!(report.ops_checked, 0);
    assert!(report.outcomes.is_empty());
    assert_eq!(ws.records()?, vec![pending.clone()], "journal untouched while paused");
    // Remove the pending record again before continuing.
    ws.journal().compact(&[])?;

    // Safe mode blocks as well (order: EULA, safe mode, pause).
    state.config.paused = false;
    state.ui.safe_mode = true;
    assert_eq!(gate_reason(&state), Some(SkipReason::SafeMode));
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &file)),
        Some(SkipReason::SafeMode)
    );
    assert!(file.exists());

    // Both flags set: safe mode wins in the gate order.
    state.config.paused = true;
    assert_eq!(gate_reason(&state), Some(SkipReason::SafeMode));

    // Reviewing and resuming clears both gates.
    state.resume_after_review();
    assert_eq!(gate_reason(&state), None);
    let info = moved(engine.organize_file(&mut state, &file))?;
    assert_eq!(info.destination, ws.dst.join("a.pdf"));
    assert!(ws.dst.join("a.pdf").exists());
    assert!(!file.exists());
    Ok(())
}

// ---------------------------------------------------------------------------
// Preview / enabling / validation
// ---------------------------------------------------------------------------

#[test]
fn preview_lists_planned_and_skipped_without_touching_anything() -> TestResult {
    let ws = Workspace::new("preview")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("All files", &ws.src, &ws.dst));

    for name in [
        "good.pdf",
        "shortcut.lnk",
        "site.url",
        "desktop.ini",
        "Thumbs.db",
        "movie.mp4.crdownload",
        "archive.zip.part",
        "scratch.tmp",
    ] {
        fs::write(ws.src.join(name), b"x")?;
    }
    let hidden = ws.src.join("hidden.pdf");
    fs::write(&hidden, b"x")?;
    set_attrs(&hidden, FILE_ATTRIBUTE_HIDDEN)?;
    fs::create_dir_all(ws.src.join("sub"))?;
    fs::write(ws.src.join("sub").join("inner.pdf"), b"inner")?;
    for ignored in [".git", "node_modules", "target"] {
        fs::create_dir_all(ws.src.join(ignored))?;
        fs::write(ws.src.join(ignored).join("buried.pdf"), b"buried")?;
    }
    fs::create_dir_all(ws.src.join("node_modules").join("pkg"))?;
    fs::write(ws.src.join("node_modules").join("pkg").join("package.json"), b"{}")?;

    let report = engine.preview_rule(&mut state, rule_id)?;
    assert!(!report.dry_run);
    assert_eq!(
        report.scanned, 10,
        "9 top-level files + 1 nested; ignored folders are not listed or descended"
    );
    let planned: Vec<String> = report
        .planned
        .iter()
        .map(|item| {
            item.source
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(planned, vec!["good.pdf", "inner.pdf"]);
    for item in &report.planned {
        assert_eq!(item.rule_id, rule_id);
        assert_eq!(item.action, PlanAction::Move);
        assert!(!item.cross_volume);
        assert!(!item.collision_renamed);
    }
    let reasons: HashMap<String, SkipReason> = report
        .skipped
        .iter()
        .map(|skip| {
            (
                skip.path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                skip.reason,
            )
        })
        .collect();
    assert_eq!(reasons.len(), 8);
    assert_eq!(reasons.get("shortcut.lnk"), Some(&SkipReason::LinkFile));
    assert_eq!(reasons.get("site.url"), Some(&SkipReason::LinkFile));
    assert_eq!(reasons.get("desktop.ini"), Some(&SkipReason::SystemFile));
    assert_eq!(reasons.get("Thumbs.db"), Some(&SkipReason::SystemFile));
    assert_eq!(reasons.get("movie.mp4.crdownload"), Some(&SkipReason::PartialDownload));
    assert_eq!(reasons.get("archive.zip.part"), Some(&SkipReason::PartialDownload));
    assert_eq!(reasons.get("scratch.tmp"), Some(&SkipReason::PartialDownload));
    assert_eq!(reasons.get("hidden.pdf"), Some(&SkipReason::Hidden));

    // Nothing changed on disk; only the in-memory preview flag was set.
    assert!(ws.src.join("good.pdf").exists());
    assert!(!ws.dst.join("good.pdf").exists());
    assert!(dir_names(&ws.dst)?.is_empty());
    assert!(!ws.journal().path().exists(), "preview never writes the journal");
    assert!(state.agent.logs.is_empty());
    assert!(state.config.rules[0].previewed);
    Ok(())
}

#[test]
fn enabling_requires_a_fresh_preview_and_editing_resets_it() -> TestResult {
    let ws = Workspace::new("enable")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("All", &ws.src, &ws.dst));
    fs::write(ws.src.join("a.pdf"), b"a")?;

    assert_eq!(
        engine.set_rule_enabled(&mut state, rule_id, true),
        Err(EngineError::NotPreviewed(rule_id))
    );
    assert_eq!(
        engine.set_rule_enabled(&mut state, 999_999, true),
        Err(EngineError::RuleNotFound(999_999))
    );
    assert!(!state.config.rules[0].enabled);
    // Disabling is always allowed.
    engine.set_rule_enabled(&mut state, rule_id, false)?;

    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.planned.len(), 1);
    assert!(state.config.rules[0].previewed);
    engine.set_rule_enabled(&mut state, rule_id, true)?;
    assert!(state.config.rules[0].enabled);

    // Any material edit disables the rule and clears the preview.
    Engine::mark_rule_edited(&mut state, rule_id)?;
    assert!(!state.config.rules[0].enabled);
    assert!(!state.config.rules[0].previewed);
    assert_eq!(
        engine.set_rule_enabled(&mut state, rule_id, true),
        Err(EngineError::NotPreviewed(rule_id))
    );

    // A rule hand-marked enabled without a preview must not run.
    state.config.rules[0].enabled = true;
    state.config.rules[0].previewed = false;
    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::RuleNotPreviewed, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(RuleNotPreviewed), got {other:?}").into()),
    }
    assert!(ws.src.join("a.pdf").exists(), "unpreviewed rule did not run");
    assert!(ws.records()?.is_empty());

    // Previewing again (and enabling through the gate) makes it acceptable.
    engine.preview_rule(&mut state, rule_id)?;
    engine.set_rule_enabled(&mut state, rule_id, true)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(info.rule_id, rule_id);
    Ok(())
}

#[test]
fn preview_reserves_collision_free_names_and_reports_dry_run_flags() -> TestResult {
    let ws = Workspace::new("preview_collision")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    fs::create_dir_all(ws.src.join("sub"))?;
    fs::write(ws.dst.join("report.pdf"), b"original")?;
    fs::write(ws.src.join("report.pdf"), b"first incoming")?;
    fs::write(ws.src.join("sub").join("report.pdf"), b"second incoming")?;
    let rule_id = add_rule(&mut state, Rule::new("All", &ws.src, &ws.dst));

    let report = engine.preview_rule(&mut state, rule_id)?;
    assert!(!report.dry_run);
    let destinations: Vec<Option<PathBuf>> =
        report.planned.iter().map(|item| item.destination.clone()).collect();
    assert_eq!(
        destinations,
        vec![
            Some(ws.dst.join("report (1).pdf")),
            Some(ws.dst.join("report (2).pdf"))
        ]
    );
    assert!(report.planned[0].collision_renamed);
    assert!(report.planned[1].collision_renamed);
    assert_eq!(fs::read(ws.dst.join("report.pdf"))?, b"original");
    assert_eq!(dir_names(&ws.dst)?, vec!["report.pdf".to_string()], "preview created nothing");
    assert!(!ws.journal().path().exists(), "preview writes no journal");

    // Rule dry-run flag.
    state.config.rules[0].dry_run = true;
    assert!(engine.preview_rule(&mut state, rule_id)?.dry_run);
    // Global dry-run flag applies to every rule.
    state.config.rules[0].dry_run = false;
    state.config.global_dry_run = true;
    assert!(engine.preview_rule(&mut state, rule_id)?.dry_run);
    Ok(())
}

#[test]
fn preview_rejects_invalid_rules_and_unknown_ids() -> TestResult {
    let ws = Workspace::new("preview_invalid")?;
    let protected_dir = ws.dir.path().join("Protected");
    fs::create_dir(&protected_dir)?;
    let backend = ws.backend();
    let engine = Engine::with_parts(
        Journal::new(&ws.app),
        Box::new(SharedBackend(backend)),
        ProtectedRoots::custom([protected_dir.clone()]),
        Duration::ZERO,
    );
    let mut state = accepted_state();

    let nested = add_rule(&mut state, Rule::new("Nested", &ws.src, ws.src.join("out")));
    match engine.preview_rule(&mut state, nested) {
        Err(EngineError::Validation(issues)) => {
            assert!(issues
                .iter()
                .any(|issue| issue.kind == RuleIssueKind::DestinationInsideSource));
        }
        other => return Err(format!("expected validation error, got {other:?}").into()),
    }
    assert!(!state.config.rules[0].previewed, "invalid rule is not marked previewed");

    let protected_dest = add_rule(
        &mut state,
        Rule::new("Protected dest", &ws.src, protected_dir.join("out")),
    );
    match engine.preview_rule(&mut state, protected_dest) {
        Err(EngineError::Validation(issues)) => {
            assert!(issues
                .iter()
                .any(|issue| issue.kind == RuleIssueKind::ProtectedDestination));
        }
        other => return Err(format!("expected validation error, got {other:?}").into()),
    }
    let protected_source = add_rule(
        &mut state,
        Rule::new("Protected source", &protected_dir, &ws.dst),
    );
    match engine.preview_rule(&mut state, protected_source) {
        Err(EngineError::Validation(issues)) => {
            assert!(issues
                .iter()
                .any(|issue| issue.kind == RuleIssueKind::ProtectedSource));
        }
        other => return Err(format!("expected validation error, got {other:?}").into()),
    }
    assert_eq!(
        engine.preview_rule(&mut state, 42),
        Err(EngineError::RuleNotFound(42))
    );
    Ok(())
}

#[test]
fn first_matching_rule_in_config_order_wins() -> TestResult {
    let ws = Workspace::new("first_match")?;
    let dst_a = ws.dir.path().join("dst_a");
    let dst_b = ws.dir.path().join("dst_b");
    fs::create_dir(&dst_a)?;
    fs::create_dir(&dst_b)?;
    fs::create_dir_all(ws.src.join("sub"))?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();

    // Rule A: only top-level PDFs -> dst_a.
    let mut rule_a = Rule::new("PDFs (top level)", &ws.src, &dst_a);
    rule_a.extensions = vec!["pdf".into()];
    rule_a.recursive = false;
    let id_a = add_rule(&mut state, rule_a);
    // Rule B: everything, recursively -> dst_b.
    let id_b = add_rule(&mut state, Rule::new("Everything else", &ws.src, &dst_b));
    preview_and_enable(&engine, &mut state, id_a)?;
    preview_and_enable(&engine, &mut state, id_b)?;

    fs::write(ws.src.join("top.pdf"), b"top")?;
    fs::write(ws.src.join("notes.txt"), b"notes")?;
    fs::write(ws.src.join("sub").join("nested.pdf"), b"nested")?;

    let top = moved(engine.organize_file(&mut state, &ws.src.join("top.pdf")))?;
    assert_eq!(top.rule_id, id_a, "first matching rule wins for top-level pdf");
    assert_eq!(top.destination, dst_a.join("top.pdf"));

    let notes = moved(engine.organize_file(&mut state, &ws.src.join("notes.txt")))?;
    assert_eq!(notes.rule_id, id_b, "rule A does not match txt");
    assert_eq!(notes.destination, dst_b.join("notes.txt"));

    let nested_file = ws.src.join("sub").join("nested.pdf");
    let nested = moved(engine.organize_file(&mut state, &nested_file))?;
    assert_eq!(nested.rule_id, id_b, "rule A is not recursive, so rule B gets nested files");
    assert_eq!(nested.destination, dst_b.join("nested.pdf"));
    Ok(())
}

// ---------------------------------------------------------------------------
// Basic moves, no-overwrite, dry run
// ---------------------------------------------------------------------------

#[test]
fn basic_move_journals_logs_and_updates_stats() -> TestResult {
    let ws = Workspace::new("basic_move")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let file = ws.src.join("a.pdf");
    let content = b"hello sorta";
    fs::write(&file, content)?;
    let (size, hash) = fingerprint(content);

    let info = moved(engine.organize_file(&mut state, &file))?;
    assert_eq!(info.rule_id, rule_id);
    assert_eq!(info.source, file);
    assert_eq!(info.destination, ws.dst.join("a.pdf"));
    assert_eq!(info.size, size);
    assert_eq!(info.blake3, hash);
    assert!(!info.cross_volume);
    assert!(!info.duplicate);
    assert!(!info.collision_renamed);
    assert!(!file.exists());
    assert_eq!(fs::read(&info.destination)?, content);

    // Activity log and statistics.
    assert_eq!(state.agent.logs.len(), 1);
    let entry = &state.agent.logs[0];
    assert_eq!(entry.kind, LogKind::Moved);
    assert_eq!(entry.from.as_deref(), Some(file.as_path()));
    assert_eq!(entry.to.as_deref(), Some(ws.dst.join("a.pdf").as_path()));
    assert!(entry.undoable);
    assert_eq!(entry.size, Some(size));
    assert_eq!(entry.blake3.as_deref(), Some(hash.as_str()));
    assert_eq!(state.agent.stats.files_organized, 1);

    // Journal: Planned was written before the move, Completed after it.
    let records = ws.records()?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].phase, JournalPhase::Planned);
    assert_eq!(records[1].phase, JournalPhase::Completed);
    for record in &records {
        assert_eq!(record.id, info.op_id);
        assert_eq!(record.version, JOURNAL_VERSION);
        assert_eq!(record.op, JournalOp::Move);
        assert_eq!(record.rule_id, Some(rule_id));
        assert_eq!(record.source, file);
        assert_eq!(record.destination, Some(ws.dst.join("a.pdf")));
        assert_eq!(record.size, size);
        assert_eq!(record.blake3.as_deref(), Some(hash.as_str()));
        assert!(!record.cross_volume);
        assert!(!record.duplicate);
    }
    assert!(records[0].unix <= records[1].unix);

    // Non-matching / missing / directory entries are reported as skips.
    fs::write(ws.src.join("notes.txt"), b"text")?;
    match engine.organize_file(&mut state, &ws.src.join("notes.txt")) {
        ProcessOutcome::Skipped { rule_id: None, reason: SkipReason::NoMatchingRule, .. } => {}
        other => return Err(format!("expected NoMatchingRule, got {other:?}").into()),
    }
    // The name matches the rule, so the rule id is reported together with
    // the reason the entry was left alone.
    match engine.organize_file(&mut state, &ws.src.join("ghost.pdf")) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::NotFound, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected NotFound, got {other:?}").into()),
    }
    let dir_named_pdf = ws.src.join("folder.pdf");
    fs::create_dir(&dir_named_pdf)?;
    match engine.organize_file(&mut state, &dir_named_pdf) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::NotAFile, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected NotAFile, got {other:?}").into()),
    }
    // A file outside every rule source is never matched.
    let outside = ws.dir.path().join("outside.pdf");
    fs::write(&outside, b"x")?;
    match engine.organize_file(&mut state, &outside) {
        ProcessOutcome::Skipped { rule_id: None, reason: SkipReason::NoMatchingRule, .. } => {}
        other => return Err(format!("expected NoMatchingRule, got {other:?}").into()),
    }
    assert_eq!(state.agent.logs.len(), 1, "skips add no log entries");
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}

#[test]
fn existing_files_are_never_overwritten_numbered_names_are_used() -> TestResult {
    let ws = Workspace::new("no_overwrite")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.dst.join("report.pdf"), b"ORIGINAL")?;

    fs::write(ws.src.join("report.pdf"), b"incoming one")?;
    let first = moved(engine.organize_file(&mut state, &ws.src.join("report.pdf")))?;
    assert_eq!(first.destination, ws.dst.join("report (1).pdf"));
    assert!(first.collision_renamed);
    assert_eq!(fs::read(ws.dst.join("report.pdf"))?, b"ORIGINAL");
    assert_eq!(fs::read(ws.dst.join("report (1).pdf"))?, b"incoming one");

    // Even when the (1) slot is taken by someone else, nothing is replaced.
    fs::write(ws.dst.join("report (1).pdf"), b"SOMEONE ELSE")?;
    fs::write(ws.src.join("report.pdf"), b"incoming two")?;
    let second = moved(engine.organize_file(&mut state, &ws.src.join("report.pdf")))?;
    assert_eq!(second.destination, ws.dst.join("report (2).pdf"));
    assert!(second.collision_renamed);
    assert_eq!(fs::read(ws.dst.join("report.pdf"))?, b"ORIGINAL");
    assert_eq!(fs::read(ws.dst.join("report (1).pdf"))?, b"SOMEONE ELSE");
    assert_eq!(fs::read(ws.dst.join("report (2).pdf"))?, b"incoming two");

    // (0), (1) and (2) are taken: the next free slot is (3).
    fs::write(ws.src.join("report.pdf"), b"incoming three")?;
    let third = moved(engine.organize_file(&mut state, &ws.src.join("report.pdf")))?;
    assert_eq!(third.destination, ws.dst.join("report (3).pdf"));
    assert!(third.collision_renamed);
    assert_eq!(fs::read(ws.dst.join("report (1).pdf"))?, b"SOMEONE ELSE");
    assert_eq!(fs::read(ws.dst.join("report.pdf"))?, b"ORIGINAL");
    Ok(())
}

#[test]
fn same_size_different_content_is_not_a_duplicate() -> TestResult {
    let ws = Workspace::new("not_dup")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    fs::write(ws.dst.join("report.pdf"), b"AAAA")?;
    fs::write(ws.src.join("report.pdf"), b"BBBB")?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("report.pdf")))?;
    assert_eq!(info.destination, ws.dst.join("report (1).pdf"));
    assert!(!info.duplicate);
    assert!(info.collision_renamed);
    assert_eq!(fs::read(ws.dst.join("report.pdf"))?, b"AAAA");
    assert_eq!(fs::read(ws.dst.join("report (1).pdf"))?, b"BBBB");
    Ok(())
}

#[test]
fn dry_run_rule_and_global_flags_prevent_every_change() -> TestResult {
    let ws = Workspace::new("dry_run")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("All", &ws.src, &ws.dst);
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    rule.dry_run = true;
    let rule_id = add_rule(&mut state, rule);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.src.join("a.pdf"), b"content")?;
    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::DryRun(item) => {
            assert_eq!(item.rule_id, rule_id);
            assert_eq!(item.source, ws.src.join("a.pdf"));
            assert_eq!(item.destination, Some(ws.dst.join("a.pdf")));
            assert_eq!(item.action, PlanAction::Move);
            assert!(!item.cross_volume);
            assert!(!item.collision_renamed);
        }
        other => return Err(format!("expected DryRun, got {other:?}").into()),
    }
    assert!(ws.src.join("a.pdf").exists(), "dry run leaves the file in place");
    assert!(dir_names(&ws.dst)?.is_empty());
    assert!(!ws.journal().path().exists(), "dry run writes no journal");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);

    // Global dry-run applies even when the rule flag is off.
    state.config.rules[0].dry_run = false;
    state.config.global_dry_run = true;
    assert!(matches!(
        engine.organize_file(&mut state, &ws.src.join("a.pdf")),
        ProcessOutcome::DryRun(_)
    ));
    assert!(ws.src.join("a.pdf").exists());
    assert!(!ws.journal().path().exists());

    // A duplicate that would be recycled is only previewed in dry-run mode.
    fs::write(ws.dst.join("original.pdf"), b"content")?;
    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::DryRun(item) => {
            assert_eq!(item.action, PlanAction::RecycleDuplicate);
            assert_eq!(item.destination, None);
            assert!(!item.cross_volume);
        }
        other => return Err(format!("expected DryRun for duplicate recycle, got {other:?}").into()),
    }
    assert!(ws.src.join("a.pdf").exists(), "dry run never recycles");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(!ws.journal().path().exists());
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    assert!(state.agent.logs.is_empty());

    // With both flags off the same duplicate is really handled (moved to _Duplicates).
    state.config.global_dry_run = false;
    state.config.rules[0].duplicate_mode = DuplicateMode::MoveToDuplicates;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(info.destination, ws.dst.join(DUPLICATES_FOLDER).join("a.pdf"));
    assert!(info.duplicate);
    Ok(())
}

// ---------------------------------------------------------------------------
// Duplicates
// ---------------------------------------------------------------------------

#[test]
fn date_subfolders_and_duplicate_skip_mode() -> TestResult {
    let ws = Workspace::new("dupes_skip")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.date_subfolders = true;
    rule.duplicate_mode = DuplicateMode::Skip;
    let rule_id = add_rule(&mut state, rule);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let dated = ws.dst.join(year_month_path(now_unix()));
    fs::write(ws.src.join("a.pdf"), b"AAA")?;
    let first = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(first.destination, dated.join("a.pdf"));

    // Same content under a different name: skipped as a duplicate.
    fs::write(ws.src.join("b.pdf"), b"AAA")?;
    match engine.organize_file(&mut state, &ws.src.join("b.pdf")) {
        ProcessOutcome::DuplicateSkipped { rule_id: id, source, existing } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, ws.src.join("b.pdf"));
            assert_eq!(existing, dated.join("a.pdf"));
        }
        other => return Err(format!("expected DuplicateSkipped, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("b.pdf"))?, b"AAA", "incoming duplicate stays untouched");
    assert_eq!(fs::read(dated.join("a.pdf"))?, b"AAA", "original untouched");
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);

    // Same size, different bytes: not a duplicate, moved normally.
    fs::write(ws.src.join("c.pdf"), b"BBB")?;
    let third = moved(engine.organize_file(&mut state, &ws.src.join("c.pdf")))?;
    assert_eq!(third.destination, dated.join("c.pdf"));
    assert!(!third.duplicate);
    assert_eq!(state.agent.stats.files_organized, 2);

    // Preview shows the duplicate action for the remaining incoming files.
    fs::write(ws.src.join("e.pdf"), b"AAA")?;
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.scanned, 2, "b.pdf and e.pdf remain in the source");
    assert_eq!(report.planned.len(), 2);
    for item in &report.planned {
        assert_eq!(item.action, PlanAction::SkipDuplicate);
        assert_eq!(item.destination, None);
    }
    assert!(report.skipped.is_empty());
    Ok(())
}

#[test]
fn duplicates_can_be_moved_into_a_duplicates_subfolder() -> TestResult {
    let ws = Workspace::new("dupes_folder")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.duplicate_mode = DuplicateMode::MoveToDuplicates;
    rule.date_subfolders = true;
    let rule_id = add_rule(&mut state, rule);
    preview_and_enable(&engine, &mut state, rule_id)?;
    let base = ws.dst.join(year_month_path(now_unix()));
    let dupes = base.join(DUPLICATES_FOLDER);

    fs::write(ws.src.join("a.pdf"), b"dup")?;
    let first = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(first.destination, base.join("a.pdf"));
    assert!(!first.duplicate);

    fs::write(ws.src.join("b.pdf"), b"dup")?;
    let second = moved(engine.organize_file(&mut state, &ws.src.join("b.pdf")))?;
    assert_eq!(second.destination, dupes.join("b.pdf"));
    assert!(second.duplicate);
    assert_eq!(fs::read(base.join("a.pdf"))?, b"dup", "original never touched");
    assert_eq!(fs::read(dupes.join("b.pdf"))?, b"dup");
    assert!(state.agent.logs[0].undoable, "duplicate moves are undoable moves");

    fs::write(ws.src.join("b.pdf"), b"dup")?;
    let third = moved(engine.organize_file(&mut state, &ws.src.join("b.pdf")))?;
    assert_eq!(third.destination, dupes.join("b (1).pdf"));
    assert!(third.duplicate);
    assert!(third.collision_renamed);
    assert_eq!(state.agent.stats.files_organized, 3);

    // Preview plans duplicates into _Duplicates as well.
    fs::write(ws.src.join("c.pdf"), b"dup")?;
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.planned.len(), 1);
    assert_eq!(report.planned[0].action, PlanAction::MoveDuplicate);
    assert_eq!(report.planned[0].destination, Some(dupes.join("c.pdf")));
    Ok(())
}

#[test]
fn duplicates_can_be_recycled_with_the_original_left_alone() -> TestResult {
    let ws = Workspace::new("dupes_recycle")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    let rule_id = add_rule(&mut state, rule);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.src.join("a.pdf"), b"dup")?;
    let first = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(!first.duplicate);
    assert_eq!(first.destination, ws.dst.join("a.pdf"));

    fs::write(ws.src.join("b.pdf"), b"dup")?;
    match engine.organize_file(&mut state, &ws.src.join("b.pdf")) {
        ProcessOutcome::DuplicateRecycled { rule_id: id, source, size } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, ws.src.join("b.pdf"));
            assert_eq!(size, 3);
        }
        other => return Err(format!("expected DuplicateRecycled, got {other:?}").into()),
    }
    assert!(!ws.src.join("b.pdf").exists(), "duplicate was handed to the (simulated) bin");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"dup", "original untouched");
    assert_eq!(bin_names(&ws.bin)?, vec!["b.pdf".to_string()]);
    assert_eq!(fs::read(ws.bin.join("b.pdf"))?, b"dup");
    let hash = hash_file(&ws.bin.join("b.pdf"))?;

    // Log entry is informational and not undoable.
    let entry = &state.agent.logs[0];
    assert_eq!(entry.kind, LogKind::Duplicate);
    assert!(!entry.undoable);
    assert_eq!(entry.from.as_deref(), Some(ws.src.join("b.pdf").as_path()));
    assert_eq!(entry.to, None);
    assert_eq!(entry.size, Some(3));
    assert_eq!(entry.blake3.as_deref(), Some(hash.as_str()));
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 3);
    assert_eq!(state.agent.stats.files_organized, 1);
    match engine.undo_entry(&mut state, 0) {
        UndoOutcome::NotUndoable { .. } => {}
        other => return Err(format!("duplicate entry must not be undoable, got {other:?}").into()),
    }

    // Journal: Planned before, Completed after.
    let recycle_records: Vec<JournalRecord> = ws
        .records()?
        .into_iter()
        .filter(|record| record.op == JournalOp::RecycleDuplicate)
        .collect();
    assert_eq!(recycle_records.len(), 2);
    assert_eq!(recycle_records[0].phase, JournalPhase::Planned);
    assert_eq!(recycle_records[1].phase, JournalPhase::Completed);
    assert_eq!(recycle_records[0].id, recycle_records[1].id);
    assert!(recycle_records[0].duplicate);
    assert_eq!(recycle_records[0].rule_id, Some(rule_id));
    assert_eq!(recycle_records[0].destination, None);
    Ok(())
}

#[test]
fn recycle_bin_unavailable_leaves_duplicate_in_place() -> TestResult {
    let ws = Workspace::new("dupes_recycle_fail")?;
    let backend = ws.backend();
    backend.set(|control| control.recycle_dir = None); // Recycle Bin unavailable
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    let rule_id = add_rule(&mut state, rule);
    fs::write(ws.dst.join("a.pdf"), b"dup")?; // the existing original
    preview_and_enable(&engine, &mut state, rule_id)?;

    let incoming = ws.src.join("b.pdf");
    fs::write(&incoming, b"dup")?;
    match engine.organize_file(&mut state, &incoming) {
        ProcessOutcome::Skipped { rule_id: Some(id), source, reason: SkipReason::RecycleUnavailable } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, incoming);
        }
        other => return Err(format!("expected Skipped(RecycleUnavailable), got {other:?}").into()),
    }
    assert_eq!(fs::read(&incoming)?, b"dup", "duplicate left in place");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"dup", "original untouched");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    let conflict = state.ui.conflict.clone().ok_or("conflict surfaced to the UI state")?;
    assert!(conflict.message.contains("Recycle Bin"), "{}", conflict.message);
    assert!(conflict.message.contains("simulated: Recycle Bin unavailable"), "{}", conflict.message);
    // Fail-closed pre-check: nothing was journaled, the duplicate was never
    // handed to the Recycle Bin, and the original is untouched.
    assert!(ws.records()?.is_empty(), "a refused pre-check writes no journal record");
    assert_eq!(backend.check_recycle_calls(), 1);
    assert_eq!(backend.recycle_calls(), 0, "the recycle call is never reached after a refusal");
    Ok(())
}

#[test]
fn recycle_precheck_refusal_skips_duplicate_without_recycling() -> TestResult {
    let ws = Workspace::new("dupes_precheck_refuse")?;
    let backend = ws.backend(); // simulated bin is present but the pre-check refuses
    backend.set(|control| {
        control.refuse_recycle =
            Some("simulated: Recycle Bin is turned off for drive D:".to_string())
    });
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    let rule_id = add_rule(&mut state, rule);
    fs::write(ws.dst.join("a.pdf"), b"dup")?; // the existing original
    preview_and_enable(&engine, &mut state, rule_id)?;

    let incoming = ws.src.join("b.pdf");
    fs::write(&incoming, b"dup")?;
    match engine.organize_file(&mut state, &incoming) {
        ProcessOutcome::Skipped { rule_id: Some(id), source, reason: SkipReason::RecycleUnavailable } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, incoming);
        }
        other => return Err(format!("expected Skipped(RecycleUnavailable), got {other:?}").into()),
    }
    // The duplicate stays in the source folder, the original is untouched,
    // the simulated bin stays empty, and nothing was journaled, logged or counted.
    assert_eq!(fs::read(&incoming)?, b"dup", "duplicate left in place");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"dup", "original untouched");
    assert!(bin_names(&ws.bin)?.is_empty(), "nothing was handed to the bin");
    assert!(ws.records()?.is_empty(), "a refused pre-check writes no journal record");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    let conflict = state.ui.conflict.clone().ok_or("conflict surfaced to the UI state")?;
    assert!(conflict.message.contains("turned off for drive D:"), "{}", conflict.message);
    assert!(conflict.message.contains("left in place"), "{}", conflict.message);
    assert_eq!(backend.check_recycle_calls(), 1);
    assert_eq!(backend.recycle_calls(), 0, "the recycle call is never reached after a refusal");
    Ok(())
}

#[test]
fn duplicates_beyond_the_recycle_bin_limit_are_skipped_in_place() -> TestResult {
    let ws = Workspace::new("dupes_recycle_limit")?;
    let backend = ws.backend(); // simulated bin with a whole-drive size limit
    let content: &[u8] = b"dup-payload";
    let size = content.len() as u64;
    backend.set(|control| {
        // The drive's Recycle Bin already holds 100 bytes and can hold
        // 100 + two duplicates + 5 spare bytes: room for exactly two of the
        // three duplicates below.
        control.bin_used = 100;
        control.bin_capacity = Some(100 + 2 * size + 5);
    });
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let mut rule = Rule::new("PDFs", &ws.src, &ws.dst);
    rule.extensions = vec!["pdf".into()];
    rule.duplicate_mode = DuplicateMode::RecycleBin;
    let rule_id = add_rule(&mut state, rule);
    fs::write(ws.dst.join("original.pdf"), content)?; // the existing original
    preview_and_enable(&engine, &mut state, rule_id)?;

    // The first two duplicates fit next to the 100 bytes already in the bin.
    for name in ["a.pdf", "b.pdf"] {
        let incoming = ws.src.join(name);
        fs::write(&incoming, content)?;
        match engine.organize_file(&mut state, &incoming) {
            ProcessOutcome::DuplicateRecycled { rule_id: id, source, size: got } => {
                assert_eq!(id, rule_id);
                assert_eq!(source, incoming);
                assert_eq!(got, size);
            }
            other => {
                return Err(format!("expected DuplicateRecycled for {name}, got {other:?}").into())
            }
        }
        assert!(!incoming.exists(), "{name} was handed to the simulated bin");
    }
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a.pdf".to_string(), "b.pdf".to_string()],
        "the simulated bin holds the two duplicates that fit"
    );
    assert_eq!(fs::read(ws.dst.join("original.pdf"))?, content, "original untouched");

    // State before the third duplicate: two journaled recycles, two log
    // entries, two counted duplicates.
    let records_before = ws.records()?;
    assert_eq!(records_before.len(), 4, "Planned + Completed for each recycled duplicate");
    assert_eq!(state.agent.logs.len(), 2);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 2 * size);
    let recycle_calls_before = backend.recycle_calls();
    assert_eq!(recycle_calls_before, 2);

    // The third duplicate would push the drive's bin past its limit: it is
    // skipped where it is, never handed to the bin, and nothing is journaled,
    // logged or counted for it.
    let third = ws.src.join("c.pdf");
    fs::write(&third, content)?;
    match engine.organize_file(&mut state, &third) {
        ProcessOutcome::Skipped { rule_id: Some(id), source, reason: SkipReason::RecycleUnavailable } => {
            assert_eq!(id, rule_id);
            assert_eq!(source, third);
        }
        other => return Err(format!("expected Skipped(RecycleUnavailable), got {other:?}").into()),
    }
    assert_eq!(fs::read(&third)?, content, "the third duplicate is left in place");
    assert_eq!(fs::read(ws.dst.join("original.pdf"))?, content, "original untouched");
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a.pdf".to_string(), "b.pdf".to_string()],
        "nothing more was handed to the bin"
    );
    assert_eq!(ws.records()?, records_before, "a refused pre-check writes no journal record");
    assert_eq!(state.agent.logs.len(), 2);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 2 * size);
    assert_eq!(state.agent.stats.files_organized, 0, "no file was moved");
    assert_eq!(
        backend.recycle_calls(),
        recycle_calls_before,
        "the third duplicate was never handed to the Recycle Bin"
    );
    assert_eq!(
        backend.check_recycle_calls(),
        3,
        "one pre-check for each of the three duplicates"
    );
    let conflict = state.ui.conflict.clone().ok_or("conflict surfaced to the UI state")?;
    assert!(conflict.message.contains("c.pdf"), "{}", conflict.message);
    assert!(conflict.message.contains("would not fit"), "{}", conflict.message);
    assert!(conflict.message.contains("left in place"), "{}", conflict.message);
    Ok(())
}

// ---------------------------------------------------------------------------
// Cross-volume moves (volumes + Recycle Bin simulated)
// ---------------------------------------------------------------------------

#[test]
fn cross_volume_move_copies_verifies_renames_and_recycles_source() -> TestResult {
    let ws = Workspace::new("cross_ok")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    let content = b"cross volume payload";
    fs::write(ws.src.join("a.pdf"), content)?;
    let (size, hash) = fingerprint(content);

    // Preview already knows the move crosses volumes, and changes nothing.
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.planned.len(), 1);
    assert!(report.planned[0].cross_volume);
    assert!(report.planned[0].destination.is_some());
    assert!(!ws.dst.join("a.pdf").exists());
    engine.set_rule_enabled(&mut state, rule_id, true)?;

    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    assert!(!info.duplicate);
    assert!(!info.collision_renamed);
    assert_eq!(info.size, size);
    assert_eq!(info.blake3, hash);
    assert_eq!(info.destination, ws.dst.join("a.pdf"));
    assert!(!ws.src.join("a.pdf").exists());
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content);
    assert_eq!(hash_file(&ws.dst.join("a.pdf"))?, hash);
    // Source was handed to the (simulated) Recycle Bin, not deleted.
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()]);
    assert_eq!(fs::read(ws.bin.join("a.pdf"))?, content);
    // No temp file and no other leftovers in the destination.
    assert_eq!(dir_names(&ws.dst)?, vec!["a.pdf".to_string()]);

    // Journal phases in order, all sharing the operation id.
    let records = ws.records()?;
    let phases: Vec<JournalPhase> = records.iter().map(|record| record.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed,
            JournalPhase::Completed
        ]
    );
    for record in &records {
        assert_eq!(record.id, info.op_id);
        assert!(record.cross_volume);
        assert_eq!(record.op, JournalOp::Move);
        assert_eq!(record.destination, Some(ws.dst.join("a.pdf")));
        assert_eq!(record.temp, Some(temp_path(&ws.dst, &info.op_id)));
        assert_eq!(record.blake3.as_deref(), Some(hash.as_str()));
        assert_eq!(record.size, size);
    }
    // Log entry and stats.
    assert_eq!(state.agent.logs.len(), 1);
    assert!(state.agent.logs[0].undoable);
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}

#[test]
fn cross_volume_collision_never_overwrites() -> TestResult {
    let ws = Workspace::new("cross_collision")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.dst.join("a.pdf"), b"existing at destination")?;
    fs::write(ws.src.join("a.pdf"), b"incoming across volumes")?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    assert!(info.collision_renamed);
    assert_eq!(info.destination, ws.dst.join("a (1).pdf"));
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"existing at destination");
    assert_eq!(fs::read(ws.dst.join("a (1).pdf"))?, b"incoming across volumes");
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()]);

    let records = ws.records()?;
    let placed = records
        .iter()
        .find(|record| record.phase == JournalPhase::Placed)
        .ok_or("missing Placed record")?;
    assert_eq!(placed.destination, Some(ws.dst.join("a (1).pdf")));
    // TempCopied was re-written with the new candidate name before placing.
    let temp_copied: Vec<&JournalRecord> = records
        .iter()
        .filter(|record| record.phase == JournalPhase::TempCopied)
        .collect();
    assert_eq!(temp_copied.len(), 2);
    assert_eq!(temp_copied[1].destination, Some(ws.dst.join("a (1).pdf")));
    Ok(())
}

#[test]
fn cross_volume_copy_failure_leaves_source_and_no_temp() -> TestResult {
    let ws = Workspace::new("cross_copy_fail")?;
    let backend = ws.cross_volume_backend();
    backend.set(|control| control.fail_copy = true);
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    fs::write(ws.src.join("a.pdf"), b"payload")?;

    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Failed { rule_id: Some(id), stage, error, .. } => {
            assert_eq!(id, rule_id);
            assert_eq!(stage, "copy");
            assert!(error.contains("simulated copy failure"));
        }
        other => return Err(format!("expected Failed(copy), got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(dir_names(&ws.dst)?.is_empty(), "no temp or placed file left behind");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    let records = ws.records()?;
    assert_eq!(
        records.iter().map(|r| r.phase).collect::<Vec<_>>(),
        vec![JournalPhase::Planned, JournalPhase::Aborted]
    );
    Ok(())
}

#[test]
fn cross_volume_copy_is_verified_before_anything_is_placed() -> TestResult {
    let ws = Workspace::new("cross_verify_fail")?;
    let backend = ws.cross_volume_backend();
    backend.set(|control| control.corrupt_copy = true);
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    fs::write(ws.src.join("a.pdf"), b"payload")?;

    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Failed { rule_id: Some(id), stage, error, .. } => {
            assert_eq!(id, rule_id);
            assert_eq!(stage, "verify");
            assert!(error.contains("BLAKE3"), "unexpected error: {error}");
        }
        other => return Err(format!("expected Failed(verify), got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(dir_names(&ws.dst)?.is_empty(), "corrupt temp copy was removed");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    let records = ws.records()?;
    assert_eq!(records.last().map(|r| r.phase), Some(JournalPhase::Aborted));
    Ok(())
}

#[test]
fn cross_volume_recycle_failure_rolls_back_the_placed_copy() -> TestResult {
    let ws = Workspace::new("cross_recycle_fail")?;
    let backend = ws.cross_volume_backend();
    // The pre-check passes (bin present); the recycle call itself then fails.
    backend.set(|control| control.fail_recycle_call = true);
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    fs::write(ws.src.join("a.pdf"), b"payload")?;

    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::RecycleUnavailable, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(RecycleUnavailable), got {other:?}").into()),
    }
    // Rolled back: destination copy removed, source intact, exactly one copy.
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(dir_names(&ws.dst)?.is_empty());
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    let conflict = state.ui.conflict.clone().ok_or("conflict surfaced to the UI state")?;
    assert!(conflict.message.contains("simulated: recycle call failed"), "{}", conflict.message);
    assert_eq!(backend.check_recycle_calls(), 1);
    assert_eq!(backend.recycle_calls(), 1, "the pre-check passed, so the recycle call was made once");
    assert_eq!(backend.copy_calls(), 1);
    let records = ws.records()?;
    let phases: Vec<JournalPhase> = records.iter().map(|r| r.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed,
            JournalPhase::Aborted
        ]
    );
    let abort = records.last().ok_or("missing abort record")?;
    assert!(abort
        .note
        .as_deref()
        .unwrap_or_default()
        .contains("placed copy removed and source kept"));
    Ok(())
}

#[test]
fn cross_volume_precheck_refusal_stops_before_copying_or_journaling() -> TestResult {
    let ws = Workspace::new("cross_precheck_refuse")?;
    let backend = ws.cross_volume_backend(); // simulated bin present; pre-check refuses
    backend.set(|control| {
        control.refuse_recycle = Some("simulated: drive is a removable drive".to_string())
    });
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    fs::write(ws.src.join("a.pdf"), b"payload")?;

    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::RecycleUnavailable, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(RecycleUnavailable), got {other:?}").into()),
    }
    // Fail closed before anything happens: no copy, no temp file, no placed
    // copy, no journal record, no log entry, no recycle call.
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(dir_names(&ws.dst)?.is_empty());
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(ws.records()?.is_empty(), "a refused pre-check writes no journal record");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    let conflict = state.ui.conflict.clone().ok_or("conflict surfaced to the UI state")?;
    assert!(conflict.message.contains("removable drive"), "{}", conflict.message);
    assert_eq!(backend.check_recycle_calls(), 1);
    assert_eq!(backend.copy_calls(), 0, "no copy starts when recycling cannot be guaranteed");
    assert_eq!(backend.recycle_calls(), 0, "the recycle call is never reached after a refusal");
    Ok(())
}

// ---------------------------------------------------------------------------
// Locked, unstable, entry policy, ignored folders, links, protected folders
// ---------------------------------------------------------------------------

#[test]
fn locked_file_is_skipped_then_moved_after_release() -> TestResult {
    let ws = Workspace::new("locked")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    let file = ws.src.join("locked.pdf");
    fs::write(&file, b"locked content")?;

    // Another app holds the file without sharing (exclusive handle).
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&file)?;
    match engine.organize_file(&mut state, &file) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::Locked, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(Locked), got {other:?}").into()),
    }
    assert!(ws.records()?.is_empty(), "a locked file produces no journal record");
    assert!(state.agent.logs.is_empty());
    assert!(dir_names(&ws.dst)?.is_empty(), "the locked file was not moved");

    // Preview reports the same skip without touching the file.
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert!(report.planned.is_empty());
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, SkipReason::Locked);

    // Release the lock; the file is intact and is moved on the next attempt.
    drop(handle);
    assert_eq!(fs::read(&file)?, b"locked content");
    let info = moved(engine.organize_file(&mut state, &file))?;
    assert_eq!(info.destination, ws.dst.join("locked.pdf"));
    assert_eq!(fs::read(ws.dst.join("locked.pdf"))?, b"locked content");
    Ok(())
}

#[test]
fn file_still_being_written_is_skipped_as_unstable() -> TestResult {
    let ws = Workspace::new("unstable")?;
    let backend = ws.backend();
    let engine = ws.engine_with_window(&backend, Duration::from_millis(150));
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;
    let file = ws.src.join("growing.pdf");
    fs::write(&file, b"start")?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_writer = stop.clone();
    let writer_path = file.clone();
    let writer = thread::spawn(move || -> io::Result<()> {
        use std::io::Write;
        let mut handle = OpenOptions::new().append(true).open(&writer_path)?;
        while !stop_writer.load(Ordering::Relaxed) {
            handle.write_all(b"more data ")?;
            handle.flush()?;
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    });
    thread::sleep(Duration::from_millis(40)); // let the writer start
    match engine.organize_file(&mut state, &file) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::Unstable, .. } => {
            assert_eq!(id, rule_id);
        }
        other => {
            stop.store(true, Ordering::Relaxed);
            let _ = writer.join();
            return Err(format!("expected Skipped(Unstable), got {other:?}").into());
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().map_err(|_| "writer thread panicked")??;
    assert!(file.exists(), "unstable file was not touched");
    assert!(ws.records()?.is_empty());
    assert!(state.agent.logs.is_empty());

    // Once writing has stopped the file is stable and gets moved.
    let info = moved(engine.organize_file(&mut state, &file))?;
    assert_eq!(info.destination, ws.dst.join("growing.pdf"));
    assert!(ws.dst.join("growing.pdf").exists());
    Ok(())
}

#[test]
fn hidden_system_shortcuts_and_partial_files_are_skipped() -> TestResult {
    let ws = Workspace::new("entry_policy")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("All files", &ws.src, &ws.dst));
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Distinct contents so the two files are not duplicates of each other
    // once they become eligible below.
    let hidden = ws.src.join("hidden.pdf");
    fs::write(&hidden, b"hidden payload")?;
    set_attrs(&hidden, FILE_ATTRIBUTE_HIDDEN)?;
    match engine.organize_file(&mut state, &hidden) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::Hidden, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(Hidden), got {other:?}").into()),
    }

    let system = ws.src.join("system.pdf");
    fs::write(&system, b"system payload")?;
    set_attrs(&system, FILE_ATTRIBUTE_SYSTEM)?;
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &system)),
        Some(SkipReason::System)
    );

    for (name, reason) in [
        ("shortcut.lnk", SkipReason::LinkFile),
        ("site.url", SkipReason::LinkFile),
        ("desktop.ini", SkipReason::SystemFile),
        ("Thumbs.db", SkipReason::SystemFile),
        ("movie.mp4.crdownload", SkipReason::PartialDownload),
        ("archive.zip.part", SkipReason::PartialDownload),
        ("scratch.tmp", SkipReason::PartialDownload),
    ] {
        let path = ws.src.join(name);
        fs::write(&path, b"x")?;
        match engine.organize_file(&mut state, &path) {
            ProcessOutcome::Skipped { rule_id: Some(id), reason: got, .. } => {
                assert_eq!(id, rule_id);
                assert_eq!(got, reason, "file {name}");
            }
            other => return Err(format!("{name}: expected Skipped({reason:?}), got {other:?}").into()),
        }
        assert!(path.exists(), "{name} must stay where it is");
    }
    assert!(ws.records()?.is_empty(), "skipped entries are never journaled");
    assert!(state.agent.logs.is_empty());
    assert!(dir_names(&ws.dst)?.is_empty());

    // Clearing the attributes makes the previously hidden/system files eligible.
    set_attrs(&hidden, FILE_ATTRIBUTE_NORMAL)?;
    set_attrs(&system, FILE_ATTRIBUTE_NORMAL)?;
    assert!(matches!(
        engine.organize_file(&mut state, &hidden),
        ProcessOutcome::Moved(_)
    ));
    assert!(matches!(
        engine.organize_file(&mut state, &system),
        ProcessOutcome::Moved(_)
    ));
    Ok(())
}

#[test]
fn ignored_folders_are_never_descended_or_processed() -> TestResult {
    let ws = Workspace::new("ignored")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("All files", &ws.src, &ws.dst));
    let git_file = ws.src.join(".git").join("config");
    let nm_file = ws.src.join("node_modules").join("pkg").join("index.js");
    let target_file = ws.src.join("target").join("debug").join("app.exe");
    for path in [&git_file, &nm_file, &target_file] {
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, b"ignored")?;
    }
    fs::create_dir_all(ws.src.join("keep"))?;
    let good = ws.src.join("keep").join("good.pdf");
    fs::write(&good, b"good")?;

    // Direct events inside ignored folders are refused.
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &git_file)),
        Some(SkipReason::IgnoredFolder)
    );
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &nm_file)),
        Some(SkipReason::IgnoredFolder)
    );
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &target_file)),
        Some(SkipReason::IgnoredFolder)
    );

    // Preview never descends into them.
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.scanned, 1);
    assert_eq!(report.planned.len(), 1);
    assert_eq!(report.planned[0].source, good);
    assert!(
        report.skipped.is_empty(),
        "ignored folders are not even listed: {:?}",
        report.skipped
    );

    engine.set_rule_enabled(&mut state, rule_id, true)?;

    // Non-recursive rule: only files directly in the source folder.
    state.config.rules[0].recursive = false;
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.scanned, 0, "keep/good.pdf is in a subfolder");
    assert!(report.planned.is_empty());

    state.config.rules[0].recursive = true;
    let info = moved(engine.organize_file(&mut state, &good))?;
    assert_eq!(info.destination, ws.dst.join("good.pdf"));
    assert!(git_file.exists() && nm_file.exists() && target_file.exists());
    Ok(())
}

#[test]
fn junction_inside_source_is_not_followed_or_moved() -> TestResult {
    let ws = Workspace::new("junction")?;
    let target_dir = ws.dir.path().join("outside_target");
    fs::create_dir(&target_dir)?;
    let secret = target_dir.join("secret.pdf");
    fs::write(&secret, b"outside file")?;
    let junction = ws.src.join("linked");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target_dir)
        .current_dir(ws.dir.path())
        .status()?;
    if !status.success() {
        return Err("could not create a directory junction in the temp folder".into());
    }

    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("All files", &ws.src, &ws.dst));

    // Preview does not descend into the junction, so the outside file is invisible.
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.scanned, 0);
    assert!(report.planned.is_empty());
    engine.set_rule_enabled(&mut state, rule_id, true)?;

    // The junction itself is a directory/reparse point, never a file to move.
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &junction)),
        Some(SkipReason::NotAFile)
    );
    // An event "through" the junction resolves to the real target folder, which
    // is outside every rule source, so it is not matched (and not moved).
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &junction.join("secret.pdf"))),
        Some(SkipReason::NoMatchingRule)
    );
    assert_eq!(fs::read(&secret)?, b"outside file");
    assert!(ws.records()?.is_empty());
    assert!(dir_names(&ws.dst)?.is_empty());
    Ok(())
}

#[test]
fn protected_folders_are_refused_by_preview_and_organize() -> TestResult {
    let ws = Workspace::new("protected")?;
    let dropbox = ws.dir.path().join("dropbox");
    let protected_dir = dropbox.join("protected");
    let protected_file = protected_dir.join("secret.pdf");
    let normal_file = dropbox.join("ok.pdf");
    fs::create_dir_all(&protected_dir)?;
    fs::write(&protected_file, b"protected")?;
    fs::write(&normal_file, b"normal")?;

    let backend = ws.backend();
    let engine = Engine::with_parts(
        Journal::new(&ws.app),
        Box::new(SharedBackend(backend)),
        ProtectedRoots::custom([protected_dir.clone()]),
        Duration::ZERO,
    );
    let mut state = accepted_state();

    // A protected destination makes the rule invalid at preview time.
    let bad_dest = add_rule(&mut state, Rule::new("Into protected", &dropbox, &protected_dir));
    match engine.preview_rule(&mut state, bad_dest) {
        Err(EngineError::Validation(issues)) => {
            assert!(issues
                .iter()
                .any(|issue| issue.kind == RuleIssueKind::ProtectedDestination));
        }
        other => return Err(format!("expected validation error, got {other:?}").into()),
    }
    // A rule covering the dropbox skips the protected subtree at run time too.
    let rule_id = add_rule(&mut state, Rule::new("Dropbox", &dropbox, &ws.dst));
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.planned.len(), 1);
    assert_eq!(report.planned[0].source, normal_file);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].path, protected_file);
    assert_eq!(report.skipped[0].reason, SkipReason::ProtectedPath);
    engine.set_rule_enabled(&mut state, rule_id, true)?;

    // organize_file refuses the protected file before any rule is considered.
    match engine.organize_file(&mut state, &protected_file) {
        ProcessOutcome::Skipped { rule_id: None, reason: SkipReason::ProtectedPath, .. } => {}
        other => return Err(format!("expected ProtectedPath, got {other:?}").into()),
    }
    assert_eq!(fs::read(&protected_file)?, b"protected");
    assert!(ws.records()?.is_empty());

    // The normal file next to it is processed.
    let info = moved(engine.organize_file(&mut state, &normal_file))?;
    assert_eq!(info.destination, ws.dst.join("ok.pdf"));
    Ok(())
}

#[test]
fn rule_with_destination_inside_source_is_never_applied() -> TestResult {
    let ws = Workspace::new("nested_rule")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = add_rule(&mut state, Rule::new("Nested", &ws.src, ws.src.join("out")));
    fs::write(ws.src.join("a.pdf"), b"payload")?;

    match engine.preview_rule(&mut state, rule_id) {
        Err(EngineError::Validation(issues)) => {
            assert!(issues
                .iter()
                .any(|issue| issue.kind == RuleIssueKind::DestinationInsideSource));
        }
        other => return Err(format!("expected validation error, got {other:?}").into()),
    }
    // Even if the config on disk is hand-edited to bypass preview/enable, the
    // engine re-checks the rule when it runs.
    state.config.rules[0].previewed = true;
    state.config.rules[0].enabled = true;
    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Skipped { rule_id: Some(id), reason: SkipReason::UnsafeRule, .. } => {
            assert_eq!(id, rule_id);
        }
        other => return Err(format!("expected Skipped(UnsafeRule), got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(!ws.src.join("out").exists());
    assert!(ws.records()?.is_empty());
    Ok(())
}

#[test]
fn entries_inside_a_destination_are_ignored_even_when_another_rule_watches_it() -> TestResult {
    let ws = Workspace::new("loop_guard")?;
    let dst_a = ws.dst.clone();
    let dst_b = ws.dir.path().join("dst_b");
    fs::create_dir(&dst_b)?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();

    let rule_a = pdf_rule(&mut state, &ws); // src -> dst_a
    preview_and_enable(&engine, &mut state, rule_a)?;

    // Rule B watches rule A's destination (a chain: A -> B). Events inside a
    // destination are ignored by the loop guard, so B never re-processes output.
    let rule_b = add_rule(&mut state, Rule::new("From dst_a to dst_b", &dst_a, &dst_b));
    preview_and_enable(&engine, &mut state, rule_b)?;

    // Preview of B reports everything as InDestination.
    fs::write(dst_a.join("already_there.pdf"), b"x")?;
    let report = engine.preview_rule(&mut state, rule_b)?;
    assert_eq!(report.scanned, 1);
    assert!(report.planned.is_empty());
    assert_eq!(report.skipped[0].reason, SkipReason::InDestination);

    // Live events inside dst_a are ignored, even for a path that does not exist.
    match engine.organize_file(&mut state, &dst_a.join("already_there.pdf")) {
        ProcessOutcome::Skipped { rule_id: None, reason: SkipReason::InDestination, .. } => {}
        other => return Err(format!("expected InDestination, got {other:?}").into()),
    }
    // A file in src is still moved by rule A.
    fs::write(ws.src.join("fresh.pdf"), b"fresh")?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("fresh.pdf")))?;
    assert_eq!(info.rule_id, rule_a);
    assert_eq!(info.destination, dst_a.join("fresh.pdf"));
    // ...and the moved file itself is now inside a destination and ignored.
    assert_eq!(
        skipped_reason(&engine.organize_file(&mut state, &info.destination)),
        Some(SkipReason::InDestination)
    );
    assert!(dir_names(&dst_b)?.is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------

#[test]
fn undo_restores_file_and_marks_entry_not_undoable() -> TestResult {
    let ws = Workspace::new("undo_basic")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let content = b"undo me";
    let (size, hash) = fingerprint(content);
    fs::write(ws.src.join("a.pdf"), content)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(state.agent.logs.len(), 1);
    assert!(state.agent.logs[0].undoable);
    assert_eq!(state.agent.stats.files_organized, 1);

    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            from,
            to,
            collision_renamed,
            cross_volume,
        } => {
            assert_eq!(from, ws.dst.join("a.pdf"));
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(!collision_renamed);
            assert!(!cross_volume);
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(!ws.dst.join("a.pdf").exists());
    assert_eq!(state.agent.logs.len(), 1, "undo does not add log entries");
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.stats.files_organized, 1, "stats are not rolled back");

    // The undo is its own journaled operation with no rule id.
    let records = ws.records()?;
    let undo_records: Vec<&JournalRecord> = records
        .iter()
        .filter(|record| record.op == JournalOp::Undo)
        .collect();
    assert_eq!(undo_records.len(), 2);
    assert_eq!(undo_records[0].phase, JournalPhase::Planned);
    assert_eq!(undo_records[1].phase, JournalPhase::Completed);
    assert_eq!(undo_records[0].id, undo_records[1].id);
    assert_ne!(undo_records[0].id, info.op_id);
    for record in undo_records {
        assert_eq!(record.rule_id, None);
        assert_eq!(record.source, ws.dst.join("a.pdf"));
        assert_eq!(record.destination, Some(ws.src.join("a.pdf")));
        assert_eq!(record.size, size);
        assert_eq!(record.blake3.as_deref(), Some(hash.as_str()));
        assert!(!record.cross_volume);
    }

    // Nothing is left to undo.
    match engine.undo_last(&mut state) {
        UndoOutcome::NotUndoable { reason } => assert!(reason.contains("nothing to undo")),
        other => return Err(format!("expected NotUndoable, got {other:?}").into()),
    }
    Ok(())
}

#[test]
fn undo_never_overwrites_existing_file_restores_with_suffix() -> TestResult {
    let ws = Workspace::new("undo_collision")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.src.join("a.pdf"), b"moved content")?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(info.destination, ws.dst.join("a.pdf"));

    // New files took the original name while the move was in the destination.
    fs::write(ws.src.join("a.pdf"), b"new file with old name")?;
    fs::write(ws.src.join("a (1).pdf"), b"another new file")?;

    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            from,
            to,
            collision_renamed,
            cross_volume,
        } => {
            assert_eq!(from, ws.dst.join("a.pdf"));
            assert_eq!(to, ws.src.join("a (2).pdf"));
            assert!(collision_renamed);
            assert!(!cross_volume);
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"new file with old name");
    assert_eq!(fs::read(ws.src.join("a (1).pdf"))?, b"another new file");
    assert_eq!(fs::read(ws.src.join("a (2).pdf"))?, b"moved content");
    assert!(!ws.dst.join("a.pdf").exists());
    assert!(!state.agent.logs[0].undoable);

    let records = ws.records()?;
    let completed_undo = records
        .iter()
        .rev()
        .find(|record| record.op == JournalOp::Undo && record.phase == JournalPhase::Completed)
        .ok_or("missing completed undo record")?;
    assert_eq!(completed_undo.destination, Some(ws.src.join("a (2).pdf")));
    Ok(())
}

#[test]
fn undo_reports_changed_and_gone_files_without_touching_them() -> TestResult {
    let ws = Workspace::new("undo_changed_gone")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // 1. The moved file was edited after the move: report Changed, leave it.
    fs::write(ws.src.join("a.pdf"), b"alpha")?;
    moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    fs::write(ws.dst.join("a.pdf"), b"ALPHA WAS EDITED BY THE USER")?;
    match engine.undo_last(&mut state) {
        UndoOutcome::Changed { path } => assert_eq!(path, ws.dst.join("a.pdf")),
        other => return Err(format!("expected Changed, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"ALPHA WAS EDITED BY THE USER");
    assert!(!ws.src.join("a.pdf").exists(), "changed file was not copied back");
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.logs.len(), 1);

    // 2. The moved file was deleted after the move: report Gone.
    fs::write(ws.src.join("b.pdf"), b"bravo")?;
    moved(engine.organize_file(&mut state, &ws.src.join("b.pdf")))?;
    fs::remove_file(ws.dst.join("b.pdf"))?;
    match engine.undo_last(&mut state) {
        UndoOutcome::Gone { path } => assert_eq!(path, ws.dst.join("b.pdf")),
        other => return Err(format!("expected Gone, got {other:?}").into()),
    }
    assert!(!ws.src.join("b.pdf").exists());
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.logs.len(), 2);

    // 3. A folder now occupies the moved-to path: report Changed, leave it.
    fs::write(ws.src.join("c.pdf"), b"charlie")?;
    moved(engine.organize_file(&mut state, &ws.src.join("c.pdf")))?;
    fs::remove_file(ws.dst.join("c.pdf"))?;
    fs::create_dir(ws.dst.join("c.pdf"))?;
    fs::write(ws.dst.join("c.pdf").join("inside.txt"), b"keep")?;
    match engine.undo_last(&mut state) {
        UndoOutcome::Changed { path } => assert_eq!(path, ws.dst.join("c.pdf")),
        other => return Err(format!("expected Changed for folder, got {other:?}").into()),
    }
    assert!(ws.dst.join("c.pdf").is_dir());
    assert_eq!(fs::read(ws.dst.join("c.pdf").join("inside.txt"))?, b"keep");
    assert!(!ws.src.join("c.pdf").exists());
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.logs.len(), 3);

    // Every entry is now settled; nothing is undoable any more.
    assert!(state.agent.logs.iter().all(|entry| !entry.undoable));
    match engine.undo_last(&mut state) {
        UndoOutcome::NotUndoable { reason } => assert!(reason.contains("nothing to undo")),
        other => return Err(format!("expected NotUndoable, got {other:?}").into()),
    }
    assert_eq!(state.agent.stats.files_organized, 3, "undo never rewrites move stats");
    Ok(())
}

#[test]
fn undo_is_blocked_by_pause_without_changing_entry() -> TestResult {
    let ws = Workspace::new("undo_blocked")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.src.join("a.pdf"), b"payload")?;
    moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    let records_before = ws.records()?;

    // Paused: undo is blocked and the entry stays undoable.
    state.config.paused = true;
    match engine.undo_last(&mut state) {
        UndoOutcome::Blocked { reason } => assert!(reason.contains("paused"), "reason: {reason}"),
        other => return Err(format!("expected Blocked while paused, got {other:?}").into()),
    }
    assert!(state.agent.logs[0].undoable);
    assert!(ws.dst.join("a.pdf").exists());
    assert!(!ws.src.join("a.pdf").exists());
    assert_eq!(ws.records()?, records_before, "blocked undo writes no journal record");

    // Safe mode blocks as well and still keeps the entry undoable.
    state.config.paused = false;
    state.ui.safe_mode = true;
    match engine.undo_last(&mut state) {
        UndoOutcome::Blocked { reason } => assert!(reason.contains("safe mode"), "reason: {reason}"),
        other => return Err(format!("expected Blocked in safe mode, got {other:?}").into()),
    }
    assert!(state.agent.logs[0].undoable);
    assert_eq!(ws.records()?, records_before);
    assert_eq!(
        engine.undo_entry(&mut state, 0),
        UndoOutcome::Blocked {
            reason: SkipReason::SafeMode.message().to_string()
        }
    );

    // After reviewing and resuming, the same entry undoes normally.
    state.resume_after_review();
    match engine.undo_last(&mut state) {
        UndoOutcome::Restored { to, .. } => assert_eq!(to, ws.src.join("a.pdf")),
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"payload");
    assert!(!state.agent.logs[0].undoable);
    Ok(())
}

#[test]
fn undo_cross_volume_restores_and_recycles_the_moved_copy() -> TestResult {
    let ws = Workspace::new("undo_cross_ok")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let content = b"round trip across volumes";
    let (size, hash) = fingerprint(content);
    fs::write(ws.src.join("a.pdf"), content)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()]);

    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            from,
            to,
            collision_renamed,
            cross_volume,
        } => {
            assert_eq!(from, ws.dst.join("a.pdf"));
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(!collision_renamed);
            assert!(cross_volume, "undoing a cross-volume move crosses volumes again");
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    // The restored copy is in the source folder; the moved copy was handed to
    // the (simulated) Recycle Bin, never permanently deleted.
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert_eq!(dir_names(&ws.src)?, vec!["a.pdf".to_string()], "no temp copy left behind");
    assert!(dir_names(&ws.dst)?.is_empty());
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a (1).pdf".to_string(), "a.pdf".to_string()],
        "both the original source copy and the moved copy are in the simulated bin"
    );
    assert_eq!(fs::read(ws.bin.join("a.pdf"))?, content);
    assert_eq!(fs::read(ws.bin.join("a (1).pdf"))?, content);

    // The undo operation went through the full cross-volume journal sequence.
    let records = ws.records()?;
    let undo_records: Vec<&JournalRecord> = records
        .iter()
        .filter(|record| record.op == JournalOp::Undo)
        .collect();
    let phases: Vec<JournalPhase> = undo_records.iter().map(|record| record.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed,
            JournalPhase::Completed
        ]
    );
    let undo_id = undo_records[0].id.clone();
    for record in &undo_records {
        assert_eq!(record.id, undo_id);
        assert_ne!(record.id, info.op_id);
        assert_eq!(record.rule_id, None);
        assert!(record.cross_volume);
        assert_eq!(record.source, ws.dst.join("a.pdf"));
        assert_eq!(record.destination, Some(ws.src.join("a.pdf")));
        assert_eq!(record.temp, Some(temp_path(&ws.src, &undo_id)));
        assert_eq!(record.size, size);
        assert_eq!(record.blake3.as_deref(), Some(hash.as_str()));
    }

    assert_eq!(state.agent.logs.len(), 1);
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}

#[test]
fn undo_cross_volume_rolls_back_when_recycle_bin_unavailable() -> TestResult {
    let ws = Workspace::new("undo_cross_bin_fail")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let content = b"cannot finish undo without the bin";
    fs::write(ws.src.join("a.pdf"), content)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    let records_after_move = ws.records()?;

    // The recycle call fails after the pre-check passed: the restored copy is
    // rolled back and the moved copy stays untouched; the entry remains undoable.
    backend.set(|control| control.fail_recycle_call = true);
    match engine.undo_last(&mut state) {
        UndoOutcome::Blocked { reason } => {
            assert!(reason.contains("Recycle Bin"), "reason: {reason}");
        }
        other => return Err(format!("expected Blocked, got {other:?}").into()),
    }
    assert!(dir_names(&ws.src)?.is_empty(), "restored copy was rolled back");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content, "moved copy is intact");
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()], "no new bin entry");
    assert!(state.agent.logs[0].undoable, "entry stays undoable after a blocked undo");
    assert_eq!(state.agent.logs.len(), 1);

    let after_failed = ws.records()?;
    let undo_records: Vec<&JournalRecord> = after_failed
        .iter()
        .filter(|record| record.op == JournalOp::Undo)
        .collect();
    let phases: Vec<JournalPhase> = undo_records.iter().map(|record| record.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed,
            JournalPhase::Aborted
        ]
    );
    assert!(undo_records[3]
        .note
        .as_deref()
        .unwrap_or_default()
        .contains("placed copy removed and source kept"));
    assert_eq!(&after_failed[..records_after_move.len()], records_after_move.as_slice());

    // Once the Recycle Bin works again the same entry undoes cleanly.
    backend.set(|control| {
        control.fail_recycle_call = false;
        control.recycle_dir = Some(ws.bin.clone());
    });
    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            to,
            collision_renamed,
            cross_volume,
            ..
        } => {
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(!collision_renamed);
            assert!(cross_volume);
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert_eq!(dir_names(&ws.src)?, vec!["a.pdf".to_string()]);
    assert!(dir_names(&ws.dst)?.is_empty());
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a (1).pdf".to_string(), "a.pdf".to_string()]
    );
    assert!(!state.agent.logs[0].undoable);
    Ok(())
}

#[test]
fn undo_cross_volume_precheck_refusal_blocks_without_touching_anything() -> TestResult {
    let ws = Workspace::new("undo_cross_precheck")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let content = b"undo must not start when recycling cannot be guaranteed";
    fs::write(ws.src.join("a.pdf"), content)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    let records_after_move = ws.records()?;
    let checks_before = backend.check_recycle_calls();
    assert_eq!(checks_before, 1, "the move ran the pre-check once");
    assert_eq!(backend.recycle_calls(), 1);
    assert_eq!(backend.copy_calls(), 1);

    // Pre-check refuses: the undo must stop before copying, journaling or
    // recycling anything, and the entry stays undoable.
    backend.set(|control| {
        control.refuse_recycle = Some("simulated: Recycle Bin is turned off for drive D:".to_string())
    });
    match engine.undo_last(&mut state) {
        UndoOutcome::Blocked { reason } => {
            assert!(reason.contains("Recycle Bin"), "reason: {reason}");
            assert!(reason.contains("turned off for drive D:"), "reason: {reason}");
            assert!(reason.contains("left where it is"), "reason: {reason}");
        }
        other => return Err(format!("expected Blocked, got {other:?}").into()),
    }
    assert!(dir_names(&ws.src)?.is_empty(), "nothing was restored to the source folder");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content, "moved copy is intact");
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()], "no new bin entry");
    assert!(state.agent.logs[0].undoable, "entry stays undoable after a refused undo");
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(ws.records()?, records_after_move, "a refused pre-check writes no journal record");
    assert_eq!(backend.check_recycle_calls(), checks_before + 1, "one pre-check, no retry");
    assert_eq!(backend.copy_calls(), 1, "no copy was started for the refused undo");
    assert_eq!(backend.recycle_calls(), 1, "the recycle call is never reached after a refusal");

    // Once the pre-check passes again the same entry undoes cleanly.
    backend.set(|control| control.refuse_recycle = None);
    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            to,
            collision_renamed,
            cross_volume,
            ..
        } => {
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(!collision_renamed);
            assert!(cross_volume);
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(dir_names(&ws.dst)?.is_empty());
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a (1).pdf".to_string(), "a.pdf".to_string()]
    );
    assert!(!state.agent.logs[0].undoable);
    Ok(())
}

#[test]
fn undo_refuses_entries_without_fingerprint() -> TestResult {
    let ws = Workspace::new("undo_no_fingerprint")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();

    // Empty log: nothing to undo, nothing written.
    match engine.undo_last(&mut state) {
        UndoOutcome::NotUndoable { reason } => assert!(reason.contains("nothing to undo")),
        other => return Err(format!("expected NotUndoable, got {other:?}").into()),
    }
    match engine.undo_entry(&mut state, 0) {
        UndoOutcome::NotUndoable { reason } => assert!(reason.contains("no longer exists")),
        other => return Err(format!("expected NotUndoable for missing entry, got {other:?}").into()),
    }
    assert!(!ws.journal().path().exists());

    // A legacy entry with neither size nor digest cannot be verified.
    fs::write(ws.dst.join("legacy.pdf"), b"legacy content")?;
    let mut entry = LogEntry {
        unix: now_unix(),
        kind: LogKind::Moved,
        from: Some(ws.src.join("legacy.pdf")),
        to: Some(ws.dst.join("legacy.pdf")),
        undoable: true,
        size: None,
        blake3: None,
    };
    state.agent.logs.push(entry.clone());
    match engine.undo_last(&mut state) {
        UndoOutcome::NotUndoable { reason } => {
            assert!(reason.contains("fingerprint"), "reason: {reason}");
        }
        other => return Err(format!("expected NotUndoable, got {other:?}").into()),
    }
    assert!(!state.agent.logs[0].undoable);
    assert_eq!(fs::read(ws.dst.join("legacy.pdf"))?, b"legacy content");
    assert!(!ws.src.join("legacy.pdf").exists());
    assert!(!ws.journal().path().exists(), "refused undo writes no journal record");

    // Partial fingerprint (size but no digest) is refused the same way.
    entry.size = Some(14);
    entry.undoable = true;
    let entry_index = state.agent.logs.len();
    state.agent.logs.push(entry);
    match engine.undo_entry(&mut state, entry_index) {
        UndoOutcome::NotUndoable { reason } => {
            assert!(reason.contains("fingerprint"), "reason: {reason}");
        }
        other => return Err(format!("expected NotUndoable, got {other:?}").into()),
    }
    assert!(!state.agent.logs[entry_index].undoable);
    assert_eq!(fs::read(ws.dst.join("legacy.pdf"))?, b"legacy content");
    assert!(!ws.journal().path().exists());
    Ok(())
}

#[test]
fn undo_works_while_dry_run_is_enabled() -> TestResult {
    let ws = Workspace::new("undo_dry_run")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    fs::write(ws.src.join("a.pdf"), b"dry run does not block undo")?;
    moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;

    // Dry run only previews new rule work; it must not trap a moved file.
    state.config.global_dry_run = true;
    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            from,
            to,
            collision_renamed,
            cross_volume,
        } => {
            assert_eq!(from, ws.dst.join("a.pdf"));
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(!collision_renamed);
            assert!(!cross_volume);
        }
        other => return Err(format!("expected Restored while dry-run is on, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, b"dry run does not block undo");
    assert!(!ws.dst.join("a.pdf").exists());
    assert!(!state.agent.logs[0].undoable);
    let records = ws.records()?;
    assert!(records
        .iter()
        .any(|record| record.op == JournalOp::Undo && record.phase == JournalPhase::Completed));
    Ok(())
}

// ---------------------------------------------------------------------------
// Crash recovery
// ---------------------------------------------------------------------------
//
// Crashes are simulated in two ways, both inside temporary folders:
//
// * injected panics in the test backend, caught with `catch_unwind`, which
//   unwind out of the engine at the same points where a process kill or power
//   loss would stop it (the engine's journal is already flushed at each step);
// * hand-written journal records describing every on-disk state recovery can
//   meet. No real power loss or process kill is performed.

fn completed_note(op: &RecoveredOp) -> Result<String, String> {
    match &op.outcome {
        RecoveryOutcome::Completed { note } => Ok(note.clone().unwrap_or_default()),
        other => Err(format!("{}: expected Completed, got {other:?}", op.id)),
    }
}

fn rolled_back_note(op: &RecoveredOp) -> Result<String, String> {
    match &op.outcome {
        RecoveryOutcome::RolledBack { note } => Ok(note.clone().unwrap_or_default()),
        other => Err(format!("{}: expected RolledBack, got {other:?}", op.id)),
    }
}

fn attention_note(op: &RecoveredOp) -> Result<String, String> {
    match &op.outcome {
        RecoveryOutcome::NeedsAttention { note } => Ok(note.clone()),
        other => Err(format!("{}: expected NeedsAttention, got {other:?}", op.id)),
    }
}

/// Hand-built same-volume move record in the given phase.
fn same_record(
    id: &str,
    phase: JournalPhase,
    source: PathBuf,
    destination: PathBuf,
    content: &[u8],
) -> JournalRecord {
    let mut record = JournalRecord::planned(id.to_string(), JournalOp::Move, source);
    record.phase = phase;
    record.rule_id = Some(1);
    record.destination = Some(destination);
    let (size, hash) = fingerprint(content);
    record.size = size;
    record.blake3 = Some(hash);
    record
}

/// Hand-built cross-volume move record for `dest_dir/<dest_name>` with its
/// own temp path `.sorta-<id>.tmp` in `dest_dir`.
fn cross_record(
    id: &str,
    phase: JournalPhase,
    source: PathBuf,
    dest_dir: &Path,
    dest_name: &str,
    content: &[u8],
) -> JournalRecord {
    let mut record = JournalRecord::planned(id.to_string(), JournalOp::Move, source);
    record.phase = phase;
    record.rule_id = Some(1);
    record.cross_volume = true;
    record.destination = Some(dest_dir.join(dest_name));
    record.temp = Some(temp_path(dest_dir, id));
    let (size, hash) = fingerprint(content);
    record.size = size;
    record.blake3 = Some(hash);
    record
}

/// Hand-built duplicate-recycle record in the given phase.
fn duplicate_record(
    id: &str,
    phase: JournalPhase,
    source: PathBuf,
    content: &[u8],
) -> JournalRecord {
    let mut record =
        JournalRecord::planned(id.to_string(), JournalOp::RecycleDuplicate, source);
    record.phase = phase;
    record.rule_id = Some(3);
    record.duplicate = true;
    let (size, hash) = fingerprint(content);
    record.size = size;
    record.blake3 = Some(hash);
    record
}

#[test]
fn recovery_after_crash_during_recycle_with_bin_available_completes_and_logs() -> TestResult {
    let ws = Workspace::new("recover_after_recycle")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Simulated crash: the source was recycled (moved to the simulated bin)
    // and then the process died before logging or journaling completion.
    let content = b"survives a crash";
    let (size, hash) = fingerprint(content);
    fs::write(ws.src.join("a.pdf"), content)?;
    backend.set(|control| control.panic_after_recycle = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        engine.organize_file(&mut state, &ws.src.join("a.pdf"))
    }));
    assert!(crashed.is_err(), "the simulated crash must unwind out of organize_file");

    // State on disk after the crash.
    assert!(!ws.src.join("a.pdf").exists());
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content);
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()]);
    assert!(state.agent.logs.is_empty(), "the crash happened before logging");
    assert_eq!(state.agent.stats.files_organized, 0);
    let pending = ws.records()?;
    let phases: Vec<JournalPhase> = pending.iter().map(|record| record.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed
        ]
    );
    let op_id = pending[0].id.clone();

    // "Restart": recovery finishes the operation, logs it once and counts it.
    backend.set(|control| control.panic_after_recycle = false);
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.invalid_lines, 0);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    let outcome = &report.outcomes[0];
    assert_eq!(outcome.id, op_id);
    assert_eq!(outcome.op, JournalOp::Move);
    assert_eq!(outcome.destination, Some(ws.dst.join("a.pdf")));
    assert!(completed_note(outcome)?.contains("already gone"));

    assert_eq!(state.agent.logs.len(), 1);
    let entry = &state.agent.logs[0];
    assert_eq!(entry.kind, LogKind::Moved);
    assert!(entry.undoable);
    assert_eq!(entry.from.as_deref(), Some(ws.src.join("a.pdf").as_path()));
    assert_eq!(entry.to.as_deref(), Some(ws.dst.join("a.pdf").as_path()));
    assert_eq!(entry.size, Some(size));
    assert_eq!(entry.blake3.as_deref(), Some(hash.as_str()));
    assert_eq!(state.agent.stats.files_organized, 1);

    // The finished operation was compacted out of the journal.
    let contents = ws.journal().load()?;
    assert!(contents.records.is_empty());
    assert_eq!(contents.invalid_lines, 0);
    assert!(!contents.partial_tail);

    // A second pass finds nothing to do and changes nothing.
    let second = engine.recover(&mut state);
    assert!(!second.deferred);
    assert_eq!(second.ops_checked, 0);
    assert!(second.outcomes.is_empty());
    assert!(!second.compacted);
    assert_eq!(second.error, None);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);

    // The recovered move is undoable like any other move.
    match engine.undo_last(&mut state) {
        UndoOutcome::Restored {
            from,
            to,
            cross_volume,
            ..
        } => {
            assert_eq!(from, ws.dst.join("a.pdf"));
            assert_eq!(to, ws.src.join("a.pdf"));
            assert!(cross_volume);
        }
        other => return Err(format!("expected Restored, got {other:?}").into()),
    }
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    Ok(())
}

#[test]
fn recovery_rolls_back_placed_copy_when_bin_unavailable() -> TestResult {
    let ws = Workspace::new("recover_bin_unavailable")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Simulated crash right before the source would be recycled.
    let content = b"copied and placed, source still here";
    fs::write(ws.src.join("a.pdf"), content)?;
    backend.set(|control| control.panic_before_recycle = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        engine.organize_file(&mut state, &ws.src.join("a.pdf"))
    }));
    assert!(crashed.is_err());
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content, "placed copy exists twice after the crash");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(backend.recycle_calls(), 1, "the single recycle call crashed before doing anything");
    let pending = ws.records()?;
    let op_id = pending[0].id.clone();
    assert_eq!(
        pending.iter().map(|record| record.phase).collect::<Vec<_>>(),
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed
        ]
    );

    // Restart with the Recycle Bin unavailable: recovery re-verifies the
    // placed copy, removes it, and keeps the source, so there is never two.
    backend.set(|control| {
        control.panic_before_recycle = false;
        control.recycle_dir = None;
    });
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].id, op_id);
    let note = rolled_back_note(&report.outcomes[0])?;
    assert!(note.contains("Recycle Bin is unavailable"), "note: {note}");
    assert!(note.contains("placed copy was removed and the source was kept"), "note: {note}");

    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(dir_names(&ws.dst)?.is_empty(), "placed copy was removed");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert_eq!(backend.recycle_calls(), 1, "the refused pre-check ended recovery without a recycle call");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    assert!(ws.records()?.is_empty(), "rolled-back operation was compacted away");

    // Nothing else changes on a second pass.
    let second = engine.recover(&mut state);
    assert_eq!(second.ops_checked, 0);
    assert!(!second.compacted);
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    Ok(())
}

#[test]
fn recovery_precheck_refusal_rolls_back_placed_copy_without_calling_recycle() -> TestResult {
    let ws = Workspace::new("recover_precheck")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Simulated crash right before the source would be recycled: the placed
    // copy exists next to the source and one recycle call was already made.
    let content = b"placed copy, source kept, crash before recycle";
    fs::write(ws.src.join("a.pdf"), content)?;
    backend.set(|control| control.panic_before_recycle = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        engine.organize_file(&mut state, &ws.src.join("a.pdf"))
    }));
    assert!(crashed.is_err());
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content, "placed copy exists twice after the crash");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(backend.recycle_calls(), 1);
    let pending = ws.records()?;
    let op_id = pending[0].id.clone();
    assert_eq!(
        pending.iter().map(|record| record.phase).collect::<Vec<_>>(),
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed
        ]
    );

    // Restart: recovery's pre-check refuses. Recovery must roll back like any
    // failed recycle - remove the verified placed copy and keep the source -
    // without ever calling the recycle backend again.
    backend.set(|control| {
        control.panic_before_recycle = false;
        control.refuse_recycle =
            Some("simulated: the file is larger than the Recycle Bin limit".to_string());
    });
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].id, op_id);
    let note = rolled_back_note(&report.outcomes[0])?;
    assert!(note.contains("Recycle Bin is unavailable"), "note: {note}");
    assert!(note.contains("larger than the Recycle Bin limit"), "note: {note}");
    assert!(note.contains("placed copy was removed and the source was kept"), "note: {note}");

    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(dir_names(&ws.dst)?.is_empty(), "placed copy was removed");
    assert!(bin_names(&ws.bin)?.is_empty());
    assert_eq!(backend.recycle_calls(), 1, "recovery never called the recycle backend after a refusal");
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    assert!(ws.records()?.is_empty(), "rolled-back operation was compacted away");
    Ok(())
}

#[test]
fn recovery_removes_partial_temp_after_crash_during_copy() -> TestResult {
    let ws = Workspace::new("recover_partial_temp")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Simulated crash in the middle of the copy: only half the bytes reached
    // the temp file and `TempCopied` was never journaled.
    let content = b"half copied payload";
    fs::write(ws.src.join("a.pdf"), content)?;
    backend.set(|control| control.panic_in_copy = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        engine.organize_file(&mut state, &ws.src.join("a.pdf"))
    }));
    assert!(crashed.is_err());

    let pending = ws.records()?;
    assert_eq!(pending.len(), 1, "crash happened before any later phase was journaled");
    let planned = &pending[0];
    assert_eq!(planned.phase, JournalPhase::Planned);
    assert_eq!(planned.op, JournalOp::Move);
    assert!(planned.cross_volume);
    let temp = planned.temp.clone().ok_or("Planned record must name the temp file")?;
    assert_eq!(temp, temp_path(&ws.dst, &planned.id));
    assert!(temp.exists(), "the partial temp copy is on disk after the crash");
    assert!(
        fs::metadata(&temp)?.len() < content.len() as u64,
        "the temp copy really is incomplete"
    );
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content, "source is still in place");
    assert!(!ws.dst.join("a.pdf").exists());
    assert!(state.agent.logs.is_empty());

    backend.set(|control| control.panic_in_copy = false);
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    let note = rolled_back_note(&report.outcomes[0])?;
    assert!(note.contains("temporary copy was removed"), "note: {note}");

    assert!(!temp.exists(), "partial temp copy was removed");
    assert!(dir_names(&ws.dst)?.is_empty());
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    assert!(ws.records()?.is_empty());

    // The file is still processed normally afterwards.
    backend.set(|control| control.other_volume_root = None); // plain move
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(info.destination, ws.dst.join("a.pdf"));
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content);
    Ok(())
}

#[test]
fn recovery_removes_complete_temp_after_crash_before_verify() -> TestResult {
    let ws = Workspace::new("recover_complete_temp")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    // Simulated crash after the copy finished but before it was verified and
    // before `TempCopied` was journaled.
    let content = b"fully copied but never verified";
    fs::write(ws.src.join("a.pdf"), content)?;
    backend.set(|control| control.panic_after_copy = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| {
        engine.organize_file(&mut state, &ws.src.join("a.pdf"))
    }));
    assert!(crashed.is_err());

    let pending = ws.records()?;
    assert_eq!(pending.len(), 1);
    let planned = &pending[0];
    assert_eq!(planned.phase, JournalPhase::Planned);
    let temp = planned.temp.clone().ok_or("Planned record must name the temp file")?;
    assert!(temp.exists(), "the complete temp copy is on disk after the crash");
    assert_eq!(fs::read(&temp)?, content, "temp copy is complete, just not journaled as verified");
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(!ws.dst.join("a.pdf").exists());
    assert!(state.agent.logs.is_empty());

    // Recovery does not trust an unverified temp copy: it rolls back (removes
    // only its own temp file) and leaves the identical source untouched.
    backend.set(|control| control.panic_after_copy = false);
    let report = engine.recover(&mut state);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    let note = rolled_back_note(&report.outcomes[0])?;
    assert!(note.contains("temporary copy was removed"), "note: {note}");

    assert!(!temp.exists());
    assert!(dir_names(&ws.dst)?.is_empty());
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content);
    assert!(bin_names(&ws.bin)?.is_empty());
    assert!(state.agent.logs.is_empty());
    assert_eq!(state.agent.stats.files_organized, 0);
    assert!(ws.records()?.is_empty());
    Ok(())
}

#[test]
fn recovery_reconciles_hand_built_same_volume_records() -> TestResult {
    let ws = Workspace::new("recover_same_volume")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let journal = ws.journal();

    // 1. The move happened before the crash, but it was never logged.
    let moved_content = b"already at destination";
    let done = same_record(
        "same_done",
        JournalPhase::Planned,
        ws.src.join("moved.pdf"),
        ws.dst.join("moved.pdf"),
        moved_content,
    );
    fs::write(ws.dst.join("moved.pdf"), moved_content)?;

    // 2. The rename never happened; another file with the planned
    //    destination name belongs to the user and must not be touched.
    let source_content = b"never moved";
    let untouched = same_record(
        "same_untouched",
        JournalPhase::Planned,
        ws.src.join("kept.pdf"),
        ws.dst.join("user.pdf"),
        source_content,
    );
    fs::write(ws.src.join("kept.pdf"), source_content)?;
    fs::write(ws.dst.join("user.pdf"), b"USER FILE, NOT SORTA'S")?;

    // 3. Both sides are missing: recovery must not guess.
    let both_missing = same_record(
        "same_both_missing",
        JournalPhase::Planned,
        ws.src.join("ghost.pdf"),
        ws.dst.join("ghost.pdf"),
        b"ghost payload",
    );

    // 4. Source still there, destination never created.
    let source_only = same_record(
        "same_src_only",
        JournalPhase::Planned,
        ws.src.join("stay.pdf"),
        ws.dst.join("stay.pdf"),
        b"stays",
    );
    fs::write(ws.src.join("stay.pdf"), b"stays")?;

    for record in [&done, &untouched, &both_missing, &source_only] {
        journal.append(record)?;
    }

    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 4);
    assert_eq!(report.invalid_lines, 0);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 4);
    let order: Vec<&str> = report.outcomes.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        order,
        vec!["same_done", "same_untouched", "same_both_missing", "same_src_only"]
    );
    let by_id: HashMap<&str, &RecoveredOp> = report
        .outcomes
        .iter()
        .map(|outcome| (outcome.id.as_str(), outcome))
        .collect();

    // 1. Completed and logged once.
    assert_eq!(by_id["same_done"].destination, Some(ws.dst.join("moved.pdf")));
    assert!(completed_note(by_id["same_done"])?.contains("already moved"));

    // 2. Rolled back: the user's file at the planned destination is intact.
    assert!(rolled_back_note(by_id["same_untouched"])?.contains("source is unchanged"));
    assert_eq!(fs::read(ws.dst.join("user.pdf"))?, b"USER FILE, NOT SORTA'S");
    assert_eq!(fs::read(ws.src.join("kept.pdf"))?, source_content);

    // 3. Needs attention and kept.
    assert!(attention_note(by_id["same_both_missing"])?.contains("manual review"));
    assert!(!ws.dst.join("ghost.pdf").exists());

    // 4. Rolled back, source intact, nothing created at the destination.
    assert!(rolled_back_note(by_id["same_src_only"])?.contains("source is unchanged"));
    assert_eq!(fs::read(ws.src.join("stay.pdf"))?, b"stays");
    assert!(!ws.dst.join("stay.pdf").exists());

    // Only the completed move was logged and counted.
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    let entry = &state.agent.logs[0];
    assert_eq!(entry.kind, LogKind::Moved);
    assert!(entry.undoable);
    assert_eq!(entry.from.as_deref(), Some(ws.src.join("moved.pdf").as_path()));
    assert_eq!(entry.to.as_deref(), Some(ws.dst.join("moved.pdf").as_path()));

    // Compaction keeps only the unresolved record, updated with its note.
    let kept = ws.records()?;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].id, "same_both_missing");
    assert_eq!(kept[0].phase, JournalPhase::NeedsAttention);
    let kept_note = kept[0].note.clone().unwrap_or_default();
    assert!(
        kept_note.contains("does not contain a verified copy"),
        "note: {kept_note}"
    );

    // A second pass re-reports the record without touching files or the journal.
    let before = fs::read(journal.path())?;
    let second = engine.recover(&mut state);
    assert_eq!(second.ops_checked, 1);
    assert_eq!(second.outcomes.len(), 1);
    assert_eq!(second.outcomes[0].id, "same_both_missing");
    assert_eq!(attention_note(&second.outcomes[0])?, kept_note);
    assert!(!second.compacted, "nothing changed, so the journal is not rewritten");
    assert_eq!(fs::read(journal.path())?, before);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}

#[test]
fn recovery_reconciles_hand_built_cross_volume_records() -> TestResult {
    let ws = Workspace::new("recover_cross_volume")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let journal = ws.journal();

    // (a) The verified temp was renamed into place and the source was
    //     recycled, but the crash happened before `Placed` was written.
    let placed_content = b"placed copy payload";
    let placed = cross_record(
        "x_placed",
        JournalPhase::TempCopied,
        ws.src.join("placed.pdf"),
        &ws.dst,
        "placed.pdf",
        placed_content,
    );
    fs::write(ws.dst.join("placed.pdf"), placed_content)?;

    // (b) Source gone, destination empty, the verified temp copy is the only
    //     copy left: salvage it into the planned destination.
    let salvage_content = b"only copy left in temp";
    let salvage = cross_record(
        "x_salvage",
        JournalPhase::TempCopied,
        ws.src.join("salvaged.pdf"),
        &ws.dst,
        "salvaged.pdf",
        salvage_content,
    );
    let salvage_temp = temp_path(&ws.dst, "x_salvage");
    fs::write(&salvage_temp, salvage_content)?;

    // (c) Same salvage, but someone else took the planned destination name:
    //     the verified copy gets a free name instead of overwriting.
    let rename_content = b"salvage needs another name";
    let rename = cross_record(
        "x_rename",
        JournalPhase::TempCopied,
        ws.src.join("salvage.pdf"),
        &ws.dst,
        "salvage.pdf",
        rename_content,
    );
    let rename_temp = temp_path(&ws.dst, "x_rename");
    fs::write(&rename_temp, rename_content)?;
    fs::write(ws.dst.join("salvage.pdf"), b"OTHER USER FILE AT PLANNED NAME")?;

    // (d) Source still exists and the temp copy exists: roll back (remove
    //     only this operation's own temp file).
    let abort_content = b"kept source payload";
    let abort = cross_record(
        "x_abort",
        JournalPhase::TempCopied,
        ws.src.join("kept.pdf"),
        &ws.dst,
        "kept.pdf",
        abort_content,
    );
    fs::write(ws.src.join("kept.pdf"), abort_content)?;
    let abort_temp = temp_path(&ws.dst, "x_abort");
    fs::write(&abort_temp, b"partial temp")?;

    // (e) Source gone, temp missing, destination missing: cannot decide.
    let lost = cross_record(
        "x_lost",
        JournalPhase::TempCopied,
        ws.src.join("lost.pdf"),
        &ws.dst,
        "lost.pdf",
        b"lost payload",
    );

    // (f) Placed, source gone, but the destination was changed afterwards:
    //     leave it untouched and flag it.
    let tampered = cross_record(
        "x_tampered",
        JournalPhase::Placed,
        ws.src.join("tampered.pdf"),
        &ws.dst,
        "tampered.pdf",
        b"original payload",
    );
    fs::write(ws.dst.join("tampered.pdf"), b"TAMPERED AFTERWARDS")?;

    // (g) Planned (not verified as copied), source intact, partial temp.
    let partial_content = b"source intact payload";
    let partial = cross_record(
        "x_partial",
        JournalPhase::Planned,
        ws.src.join("partial.pdf"),
        &ws.dst,
        "partial.pdf",
        partial_content,
    );
    fs::write(ws.src.join("partial.pdf"), partial_content)?;
    let partial_temp = temp_path(&ws.dst, "x_partial");
    fs::write(&partial_temp, b"half")?;

    // (h) Planned, source gone and no verified copy was ever recorded.
    let unknown = cross_record(
        "x_unknown",
        JournalPhase::Planned,
        ws.src.join("unknown.pdf"),
        &ws.dst,
        "unknown.pdf",
        b"unknown payload",
    );

    for record in [
        &placed, &salvage, &rename, &abort, &lost, &tampered, &partial, &unknown,
    ] {
        journal.append(record)?;
    }

    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 8);
    assert_eq!(report.invalid_lines, 0);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 8);
    let order: Vec<&str> = report.outcomes.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        order,
        vec![
            "x_placed",
            "x_salvage",
            "x_rename",
            "x_abort",
            "x_lost",
            "x_tampered",
            "x_partial",
            "x_unknown"
        ]
    );
    let by_id: HashMap<&str, &RecoveredOp> = report
        .outcomes
        .iter()
        .map(|outcome| (outcome.id.as_str(), outcome))
        .collect();

    // (a) Already in place, source gone: completed.
    assert_eq!(by_id["x_placed"].destination, Some(ws.dst.join("placed.pdf")));
    assert!(completed_note(by_id["x_placed"])?.contains("already gone"));

    // (b) The only copy was salvaged into the planned destination.
    assert_eq!(by_id["x_salvage"].destination, Some(ws.dst.join("salvaged.pdf")));
    assert!(completed_note(by_id["x_salvage"])?.contains("moved into place"));
    assert_eq!(fs::read(ws.dst.join("salvaged.pdf"))?, salvage_content);
    assert!(!salvage_temp.exists(), "temp was renamed into place, not copied");

    // (c) Salvaged under a free name; the other file was not overwritten.
    assert_eq!(
        by_id["x_rename"].destination,
        Some(ws.dst.join("salvage (1).pdf"))
    );
    assert!(completed_note(by_id["x_rename"])?.contains("free name"));
    assert_eq!(fs::read(ws.dst.join("salvage (1).pdf"))?, rename_content);
    assert_eq!(
        fs::read(ws.dst.join("salvage.pdf"))?,
        b"OTHER USER FILE AT PLANNED NAME"
    );
    assert!(!rename_temp.exists());

    // (d) Rolled back: only the temp copy was removed, source intact.
    assert!(rolled_back_note(by_id["x_abort"])?.contains("temporary copy was removed"));
    assert!(!abort_temp.exists());
    assert_eq!(fs::read(ws.src.join("kept.pdf"))?, abort_content);
    assert!(!ws.dst.join("kept.pdf").exists());

    // (e) Ambiguous: flagged, nothing invented.
    assert!(attention_note(by_id["x_lost"])?.contains("missing or does not match"));
    assert!(!ws.dst.join("lost.pdf").exists());

    // (f) Destination changed by someone else: untouched and flagged.
    assert!(
        attention_note(by_id["x_tampered"])?.contains("does not contain the expected file")
    );
    assert_eq!(
        fs::read(ws.dst.join("tampered.pdf"))?,
        b"TAMPERED AFTERWARDS",
        "tampered destination must not be modified"
    );
    assert!(!ws.src.join("tampered.pdf").exists());

    // (g) Rolled back: partial temp removed, source intact.
    assert!(rolled_back_note(by_id["x_partial"])?.contains("temporary copy was removed"));
    assert!(!partial_temp.exists());
    assert_eq!(fs::read(ws.src.join("partial.pdf"))?, partial_content);
    assert!(!ws.dst.join("partial.pdf").exists());

    // (h) Source gone with no verified copy: flagged.
    assert!(attention_note(by_id["x_unknown"])?.contains("had not recorded a verified copy"));
    assert!(!ws.dst.join("unknown.pdf").exists());

    // Exactly the three completed moves were logged and counted.
    assert_eq!(state.agent.logs.len(), 3);
    assert_eq!(state.agent.stats.files_organized, 3);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    let log_summary: Vec<(String, String)> = state
        .agent
        .logs
        .iter()
        .map(|entry| {
            assert_eq!(entry.kind, LogKind::Moved);
            assert!(entry.undoable);
            assert!(entry.size.is_some() && entry.blake3.is_some());
            (
                entry
                    .to
                    .as_deref()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into_owned(),
                entry
                    .from
                    .as_deref()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    for expected in [
        (
            ws.dst.join("placed.pdf").to_string_lossy().into_owned(),
            ws.src.join("placed.pdf").to_string_lossy().into_owned(),
        ),
        (
            ws.dst.join("salvaged.pdf").to_string_lossy().into_owned(),
            ws.src.join("salvaged.pdf").to_string_lossy().into_owned(),
        ),
        (
            ws.dst.join("salvage (1).pdf").to_string_lossy().into_owned(),
            ws.src.join("salvage.pdf").to_string_lossy().into_owned(),
        ),
    ] {
        assert!(
            log_summary.contains(&expected),
            "missing log entry {expected:?} in {log_summary:?}"
        );
    }

    // Compaction keeps only the three records that still need attention.
    let kept = ws.records()?;
    let kept_ids: Vec<&str> = kept.iter().map(|record| record.id.as_str()).collect();
    assert_eq!(kept_ids, vec!["x_lost", "x_tampered", "x_unknown"]);
    for record in &kept {
        assert_eq!(record.phase, JournalPhase::NeedsAttention);
        assert_eq!(record.op, JournalOp::Move);
        assert!(record.cross_volume);
        assert!(record
            .note
            .as_deref()
            .map(|note| !note.is_empty())
            .unwrap_or(false));
    }

    // A second pass re-reports the same three records and changes nothing.
    let second = engine.recover(&mut state);
    assert_eq!(second.ops_checked, 3);
    assert_eq!(second.outcomes.len(), 3);
    let second_ids: Vec<&str> = second.outcomes.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(second_ids, vec!["x_lost", "x_tampered", "x_unknown"]);
    for outcome in &second.outcomes {
        assert!(matches!(outcome.outcome, RecoveryOutcome::NeedsAttention { .. }));
    }
    assert!(!second.compacted);
    assert_eq!(state.agent.logs.len(), 3);
    assert_eq!(state.agent.stats.files_organized, 3);
    assert_eq!(
        fs::read(ws.dst.join("salvage.pdf"))?,
        b"OTHER USER FILE AT PLANNED NAME"
    );
    assert_eq!(fs::read(ws.dst.join("tampered.pdf"))?, b"TAMPERED AFTERWARDS");
    assert_eq!(fs::read(ws.dst.join("salvage (1).pdf"))?, rename_content);
    assert_eq!(fs::read(ws.dst.join("salvaged.pdf"))?, salvage_content);
    Ok(())
}

#[test]
fn recovery_reconciles_hand_built_duplicate_recycle_records() -> TestResult {
    let ws = Workspace::new("recover_duplicates")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let journal = ws.journal();

    // Recycled before the crash, never logged or counted.
    let gone_content = b"duplicate that reached the bin";
    let (gone_size, gone_hash) = fingerprint(gone_content);
    let gone = duplicate_record(
        "dup_gone",
        JournalPhase::Planned,
        ws.src.join("gone.pdf"),
        gone_content,
    );

    // The duplicate is still at its source: the recycle never happened.
    let kept_content = b"duplicate still in place";
    let kept = duplicate_record(
        "dup_abort",
        JournalPhase::Planned,
        ws.src.join("kept.pdf"),
        kept_content,
    );
    fs::write(ws.src.join("kept.pdf"), kept_content)?;

    // The file at the source is not the duplicate that was recorded.
    let changed = duplicate_record(
        "dup_changed",
        JournalPhase::Planned,
        ws.src.join("changed.pdf"),
        b"duplicate as recorded",
    );
    fs::write(ws.src.join("changed.pdf"), b"SOMETHING ELSE ENTIRELY")?;

    // Crash after the duplicate was logged and counted but before the journal
    // recorded completion: recovery must not log or count it a second time.
    let logged_content = b"duplicate already logged";
    let (logged_size, logged_hash) = fingerprint(logged_content);
    let logged = duplicate_record(
        "dup_logged",
        JournalPhase::Planned,
        ws.src.join("logged.pdf"),
        logged_content,
    );
    state.agent.push_log(LogEntry {
        unix: now_unix(),
        kind: LogKind::Duplicate,
        from: Some(ws.src.join("logged.pdf")),
        to: None,
        undoable: false,
        size: Some(logged_size),
        blake3: Some(logged_hash.clone()),
    });
    state.agent.stats.duplicates_saved_bytes = logged_size;

    for record in [&gone, &kept, &changed, &logged] {
        journal.append(record)?;
    }

    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 4);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 4);
    let by_id: HashMap<&str, &RecoveredOp> = report
        .outcomes
        .iter()
        .map(|outcome| (outcome.id.as_str(), outcome))
        .collect();

    // Recycled: completed, logged once, bytes counted once.
    assert_eq!(by_id["dup_gone"].op, JournalOp::RecycleDuplicate);
    assert_eq!(by_id["dup_gone"].destination, None);
    assert!(completed_note(by_id["dup_gone"])?.contains("no longer at its source"));

    // Not recycled: rolled back, file untouched.
    assert!(rolled_back_note(by_id["dup_abort"])?.contains("left in place"));
    assert_eq!(fs::read(ws.src.join("kept.pdf"))?, kept_content);

    // Changed: needs attention, file untouched.
    assert!(attention_note(by_id["dup_changed"])?.contains("no longer the duplicate"));
    assert_eq!(fs::read(ws.src.join("changed.pdf"))?, b"SOMETHING ELSE ENTIRELY");

    // Already logged: completed without a second log entry or extra bytes.
    assert!(completed_note(by_id["dup_logged"])?.contains("no longer at its source"));

    assert_eq!(
        state.agent.logs.len(),
        2,
        "dup_gone was added once; dup_logged must not be added twice"
    );
    let gone_entry = state
        .agent
        .logs
        .iter()
        .find(|entry| entry.from.as_deref() == Some(ws.src.join("gone.pdf").as_path()))
        .ok_or("missing log entry for the recycled duplicate")?;
    assert_eq!(gone_entry.kind, LogKind::Duplicate);
    assert!(!gone_entry.undoable);
    assert_eq!(gone_entry.to, None);
    assert_eq!(gone_entry.size, Some(gone_size));
    assert_eq!(gone_entry.blake3.as_deref(), Some(gone_hash.as_str()));
    let logged_entry = state
        .agent
        .logs
        .iter()
        .find(|entry| entry.from.as_deref() == Some(ws.src.join("logged.pdf").as_path()))
        .ok_or("pre-existing log entry must be kept")?;
    assert_eq!(logged_entry.kind, LogKind::Duplicate);
    assert_eq!(logged_entry.blake3.as_deref(), Some(logged_hash.as_str()));
    assert_eq!(
        state.agent.stats.duplicates_saved_bytes,
        gone_size + logged_size,
        "already logged duplicate must not be counted twice"
    );
    assert_eq!(
        state.agent.stats.files_organized, 0,
        "recycled duplicates are not counted as organized moves"
    );

    // Only the unresolved duplicate stays in the journal.
    let kept_records = ws.records()?;
    assert_eq!(kept_records.len(), 1);
    assert_eq!(kept_records[0].id, "dup_changed");
    assert_eq!(kept_records[0].phase, JournalPhase::NeedsAttention);
    assert_eq!(kept_records[0].op, JournalOp::RecycleDuplicate);
    assert_eq!(fs::read(ws.src.join("changed.pdf"))?, b"SOMETHING ELSE ENTIRELY");
    Ok(())
}

#[test]
fn recovery_tolerates_torn_journal_tail_and_compacts() -> TestResult {
    use std::io::Write;

    let ws = Workspace::new("recover_torn")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let journal = ws.journal();

    // Simulated crash in the middle of a journal append: one complete
    // `Planned` record for a move that already happened, then raw bytes
    // without a newline.
    let content = b"moved before the torn write";
    let record = same_record(
        "torn_done",
        JournalPhase::Planned,
        ws.src.join("a.pdf"),
        ws.dst.join("a.pdf"),
        content,
    );
    fs::write(ws.dst.join("a.pdf"), content)?;
    journal.append(&record)?;
    {
        let mut file = OpenOptions::new().append(true).open(journal.path())?;
        file.write_all(b"{\"version\":1,\"id\":\"torn_done\",\"op\":\"mo")?;
        file.flush()?;
    }
    let before = journal.load()?;
    assert_eq!(before.records, vec![record.clone()]);
    assert_eq!(before.invalid_lines, 1);
    assert!(before.partial_tail, "an unterminated torn line is reported");

    // Recovery still sees and completes the valid record before the junk.
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert_eq!(report.invalid_lines, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].id, "torn_done");
    assert!(completed_note(&report.outcomes[0])?.contains("already moved"));
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    let entry = &state.agent.logs[0];
    assert_eq!(entry.kind, LogKind::Moved);
    assert_eq!(entry.from.as_deref(), Some(ws.src.join("a.pdf").as_path()));
    assert_eq!(entry.to.as_deref(), Some(ws.dst.join("a.pdf").as_path()));

    // The journal is clean again: the torn tail is gone and the resolved
    // operation was compacted away.
    let after = journal.load()?;
    assert!(after.records.is_empty());
    assert_eq!(after.invalid_lines, 0);
    assert!(!after.partial_tail);

    // A journal that contains nothing but junk is repaired as well, without
    // logging or counting anything a second time.
    fs::write(journal.path(), b"\xff\xfe not json and no newline")?;
    let junk = journal.load()?;
    assert!(junk.records.is_empty());
    assert_eq!(junk.invalid_lines, 1);
    assert!(junk.partial_tail);

    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 0);
    assert!(report.outcomes.is_empty());
    assert_eq!(report.invalid_lines, 1);
    assert!(report.compacted, "a dirty journal is compacted even with no pending ops");

    let cleaned = journal.load()?;
    assert!(cleaned.records.is_empty());
    assert_eq!(cleaned.invalid_lines, 0);
    assert!(!cleaned.partial_tail);
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}

#[test]
fn recovery_completes_undo_after_crash_mid_undo() -> TestResult {
    let ws = Workspace::new("recover_undo")?;
    let backend = ws.cross_volume_backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let rule_id = pdf_rule(&mut state, &ws);
    preview_and_enable(&engine, &mut state, rule_id)?;

    let content = b"moved then undone";
    fs::write(ws.src.join("a.pdf"), content)?;
    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert!(info.cross_volume);
    assert!(state.agent.logs[0].undoable);
    assert_eq!(bin_names(&ws.bin)?, vec!["a.pdf".to_string()]);

    // Simulated crash during undo, after the restored copy was placed and the
    // moved copy was handed to the (simulated) Recycle Bin.
    backend.set(|control| control.panic_after_recycle = true);
    let crashed = catch_unwind(AssertUnwindSafe(|| engine.undo_last(&mut state)));
    assert!(crashed.is_err(), "the simulated crash must unwind out of undo_last");
    assert_eq!(fs::read(ws.src.join("a.pdf"))?, content, "restored copy is in place");
    assert!(!ws.dst.join("a.pdf").exists(), "moved copy went to the simulated bin");
    assert_eq!(
        bin_names(&ws.bin)?,
        vec!["a (1).pdf".to_string(), "a.pdf".to_string()]
    );
    assert!(state.agent.logs[0].undoable, "the log was not updated before the crash");
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);

    let records = ws.records()?;
    let undo_records: Vec<&JournalRecord> = records
        .iter()
        .filter(|record| record.op == JournalOp::Undo)
        .collect();
    let phases: Vec<JournalPhase> = undo_records.iter().map(|record| record.phase).collect();
    assert_eq!(
        phases,
        vec![
            JournalPhase::Planned,
            JournalPhase::TempCopied,
            JournalPhase::Placed
        ]
    );
    let undo_id = undo_records[0].id.clone();
    let latest_undo = ws.latest(&undo_id)?.ok_or("missing undo record")?;
    assert_eq!(latest_undo.phase, JournalPhase::Placed);
    assert_eq!(latest_undo.rule_id, None);
    assert_eq!(latest_undo.source, ws.dst.join("a.pdf"));
    assert_eq!(latest_undo.destination, Some(ws.src.join("a.pdf")));
    assert!(latest_undo.cross_volume);

    // Restart: only the unfinished undo is checked; the finished move is not.
    backend.set(|control| control.panic_after_recycle = false);
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1, "the completed move is ignored");
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].id, undo_id);
    assert_eq!(report.outcomes[0].op, JournalOp::Undo);
    assert_eq!(report.outcomes[0].destination, Some(ws.src.join("a.pdf")));
    assert!(completed_note(&report.outcomes[0])?.contains("already gone"));

    // The undo is settled in the log: nothing new logged, stats unchanged.
    assert_eq!(state.agent.logs.len(), 1);
    assert!(!state.agent.logs[0].undoable, "the original move is no longer undoable");
    assert_eq!(state.agent.stats.files_organized, 1);
    assert_eq!(state.agent.stats.duplicates_saved_bytes, 0);
    assert!(ws.records()?.is_empty(), "resolved undo was compacted away");
    match engine.undo_last(&mut state) {
        UndoOutcome::NotUndoable { reason } => assert!(reason.contains("nothing to undo")),
        other => {
            return Err(format!("expected NotUndoable after the recovered undo, got {other:?}").into())
        }
    }
    Ok(())
}

#[test]
fn recover_defers_while_paused_and_does_nothing() -> TestResult {
    let ws = Workspace::new("recover_paused")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();
    let journal = ws.journal();

    // Pending record describing a same-volume move that already happened.
    let content = b"pending move from before the crash";
    let record = same_record(
        "pending_paused",
        JournalPhase::Planned,
        ws.src.join("a.pdf"),
        ws.dst.join("a.pdf"),
        content,
    );
    fs::write(ws.dst.join("a.pdf"), content)?;
    journal.append(&record)?;
    let before = fs::read(journal.path())?;

    // Paused: recovery is deferred and touches neither journal nor log.
    state.config.paused = true;
    let report = engine.recover(&mut state);
    assert!(report.deferred);
    assert_eq!(
        report.deferred_reason.as_deref(),
        Some(SkipReason::Paused.message())
    );
    assert_eq!(report.ops_checked, 0);
    assert!(report.outcomes.is_empty());
    assert!(!report.compacted);
    assert_eq!(report.error, None);
    assert!(state.agent.logs.is_empty(), "no log entry reconstructed while paused");
    assert_eq!(state.agent.stats.files_organized, 0);
    assert_eq!(ws.records()?, vec![record.clone()], "journal records untouched");
    assert_eq!(fs::read(journal.path())?, before, "journal bytes untouched while paused");
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, content, "file untouched while paused");

    // Safe mode defers recovery too.
    state.config.paused = false;
    state.ui.safe_mode = true;
    let report = engine.recover(&mut state);
    assert!(report.deferred);
    assert_eq!(
        report.deferred_reason.as_deref(),
        Some(SkipReason::SafeMode.message())
    );
    assert_eq!(report.ops_checked, 0);
    assert!(report.outcomes.is_empty());
    assert!(!report.compacted);
    assert_eq!(fs::read(journal.path())?, before);
    assert!(state.agent.logs.is_empty());

    // Once the gates are cleared, the same record is reconciled normally.
    state.ui.safe_mode = false;
    let report = engine.recover(&mut state);
    assert!(!report.deferred);
    assert_eq!(report.error, None);
    assert_eq!(report.ops_checked, 1);
    assert!(report.compacted);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].id, "pending_paused");
    assert!(completed_note(&report.outcomes[0])?.contains("already moved"));
    assert_eq!(state.agent.logs.len(), 1);
    assert_eq!(state.agent.stats.files_organized, 1);
    assert!(ws.records()?.is_empty(), "resolved record was compacted away");
    Ok(())
}

#[test]
fn imported_rules_must_be_previewed_before_enabling_and_then_run() -> TestResult {
    let ws = Workspace::new("imported_rules")?;
    let backend = ws.backend();
    let engine = ws.engine(&backend);
    let mut state = accepted_state();

    // Imported rules arrive enabled and "previewed"; sanitizing forces them
    // back to disabled and unpreviewed with a fresh id.
    let mut incoming = Rule::new("Imported PDFs", &ws.src, &ws.dst);
    incoming.enabled = true;
    incoming.previewed = true;
    incoming.extensions = vec![" .PDF ".to_string()];
    let imported = sanitize_imported_rules(vec![incoming], engine.protected());
    assert!(imported.rejected.is_empty());
    assert_eq!(imported.accepted.len(), 1);
    let rule = imported.accepted[0].clone();
    assert!(!rule.enabled, "imported rules always start disabled");
    assert!(!rule.previewed, "imported rules must be previewed before use");
    let rule_id = add_rule(&mut state, rule);

    fs::write(ws.src.join("a.pdf"), b"imported payload")?;

    // Enabling through the API is refused until a preview exists.
    assert_eq!(
        engine.set_rule_enabled(&mut state, rule_id, true),
        Err(EngineError::NotPreviewed(rule_id))
    );
    assert!(!state.config.rules[0].enabled);

    // Even if the config on disk is hand-edited to enabled, the engine will
    // not run an unpreviewed rule.
    state.config.rules[0].enabled = true;
    match engine.organize_file(&mut state, &ws.src.join("a.pdf")) {
        ProcessOutcome::Skipped {
            rule_id: Some(id),
            reason: SkipReason::RuleNotPreviewed,
            ..
        } => assert_eq!(id, rule_id),
        other => return Err(format!("expected Skipped(RuleNotPreviewed), got {other:?}").into()),
    }
    assert!(ws.src.join("a.pdf").exists(), "unpreviewed rule must not move anything");
    assert!(ws.records()?.is_empty());
    assert!(state.agent.logs.is_empty());
    state.config.rules[0].enabled = false;

    // Preview (read-only), enable, then run.
    let report = engine.preview_rule(&mut state, rule_id)?;
    assert_eq!(report.scanned, 1);
    assert_eq!(report.planned.len(), 1);
    assert_eq!(report.planned[0].destination, Some(ws.dst.join("a.pdf")));
    assert!(ws.src.join("a.pdf").exists(), "preview is read-only");
    assert!(ws.records()?.is_empty(), "preview writes no journal record");
    engine.set_rule_enabled(&mut state, rule_id, true)?;
    assert!(state.config.rules[0].enabled);

    let info = moved(engine.organize_file(&mut state, &ws.src.join("a.pdf")))?;
    assert_eq!(info.rule_id, rule_id);
    assert_eq!(info.destination, ws.dst.join("a.pdf"));
    assert_eq!(fs::read(ws.dst.join("a.pdf"))?, b"imported payload");
    assert_eq!(state.agent.stats.files_organized, 1);
    Ok(())
}
