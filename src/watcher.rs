//! Folder watcher: debounced filesystem notifications with a loop guard, a
//! rule-cycle guard and a safe rescan when events are lost.
//!
//! # How it works
//!
//! * [`watched_folders`] derives the folders to watch from the configured
//!   rules. Only rules that are **enabled and previewed**, pass
//!   [`validate_rule`], do not take part in a rule cycle
//!   ([`find_rule_cycles`]) and whose source folder is not inside any rule
//!   destination ([`is_inside_any_destination`]) contribute a folder. Rules
//!   whose sources overlap are merged (recursive wins). Rule order and "first
//!   match wins" are applied by the engine when a file is organized.
//! * [`FolderWatcher`] uses `notify`'s recommended OS backend
//!   (`ReadDirectoryChangesW` on Windows) behind `notify-debouncer-mini` with
//!   a 400 ms debounce ([`DEBOUNCE`]).
//! * Every candidate path passes the same guard as the engine's entry policy:
//!   it must be a regular, non-hidden, non-system, non-reparse, non-partial,
//!   non-placeholder file inside a watched folder, not inside `.git`,
//!   `node_modules` or `target`, not inside a protected folder, and **not
//!   inside any rule destination** (the loop guard). The final path component
//!   is never followed, so links are detected instead of followed.
//! * Files that already exist when the watcher starts are seeded as "known",
//!   so by default only newly arriving files produce events. Debounced
//!   changes for a known path are still delivered (a file that was skipped as
//!   unstable or locked can be retried when it changes again).
//! * **Lost events** (OS buffer overflow, sleep/resume): `notify-debouncer-mini`
//!   reports `Rescan` for every watched path when the OS says events were
//!   lost. The watcher then walks the watched folders and emits
//!   [`WatchEvent::Rescan`] with every candidate file it has never reported
//!   before. [`FolderWatcher::rescan_from_missed_events`] runs the same
//!   rescan on demand (for example after the machine wakes from sleep).
//!
//! The watcher never touches user files; it only reports paths.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use serde::{Deserialize, Serialize};
use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{
    new_debouncer, DebounceEventResult, DebouncedEventBatch, Debouncer,
};

use crate::config::{AppState, Rule};
use crate::safety::{
    classify_entry, file_attributes, find_rule_cycles, has_ignored_component,
    is_directory_attrs, is_hidden_or_system_attrs, is_ignored_dir_name,
    is_inside_any_destination, is_reparse_attrs, key_is_same_or_inside, norm_key,
    resolve_entry_path, resolve_path, validate_rule, ProtectedRoots,
};

/// Debounce window for filesystem events (400 ms).
pub const DEBOUNCE: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A folder the watcher monitors, derived from an enabled rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedFolder {
    /// Resolved folder path.
    pub path: PathBuf,
    /// Watch subfolders as well.
    pub recursive: bool,
}

/// Events delivered to the agent after debouncing and safety filtering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Candidate files changed in a watched folder (debounced; deduplicated
    /// within the batch, in event order).
    Changed(Vec<PathBuf>),
    /// Events may have been lost (OS buffer overflow, sleep/resume) or a
    /// rescan was requested. These candidate files were found by walking the
    /// watched folders and had never been reported before.
    Rescan(Vec<PathBuf>),
    /// The OS watcher reported an error.
    Error(String),
}

/// Why the watcher could not be created or reconfigured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchError {
    /// The OS watcher or its debounce thread could not be created.
    Init(String),
    /// A folder could not be watched.
    Watch { path: PathBuf, message: String },
    /// The watcher's shared state is poisoned (a handler panicked).
    Poisoned,
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WatchError::Init(message) => write!(f, "could not start the folder watcher: {message}"),
            WatchError::Watch { path, message } => {
                write!(f, "could not watch {}: {message}", path.display())
            }
            WatchError::Poisoned => f.write_str("the folder watcher state is unavailable"),
        }
    }
}

impl std::error::Error for WatchError {}

// ---------------------------------------------------------------------------
// Which folders to watch
// ---------------------------------------------------------------------------

/// Derive the folders to watch from the configured rules.
///
/// A rule contributes its source folder only when it is enabled, has been
/// previewed, passes [`validate_rule`], is not part of a rule cycle
/// ([`find_rule_cycles`]) and its source folder is not inside any rule
/// destination ([`is_inside_any_destination`], the loop guard). Folders that
/// resolve to the same path are merged (recursive wins); the order follows
/// the rule order.
pub fn watched_folders(state: &AppState, protected: &ProtectedRoots) -> Vec<WatchedFolder> {
    let rules = &state.config.rules;
    let eligible: Vec<Rule> = rules
        .iter()
        .filter(|rule| rule.enabled && rule.previewed && validate_rule(rule, protected).is_empty())
        .cloned()
        .collect();

    // Rules that form a cycle are rejected as a group: none of them is
    // watched, so files can never ping-pong between them.
    let mut cyclic_ids: HashSet<u64> = HashSet::new();
    for issue in find_rule_cycles(&eligible, protected) {
        cyclic_ids.extend(issue.rule_ids.iter().copied());
    }

    let mut folders: Vec<WatchedFolder> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for rule in &eligible {
        if cyclic_ids.contains(&rule.id) {
            continue;
        }
        let Ok(source) = resolve_path(&rule.source) else {
            continue;
        };
        if is_inside_any_destination(&source, rules) {
            continue;
        }
        let key = norm_key(&source);
        if let Some(&position) = positions.get(&key) {
            folders[position].recursive |= rule.recursive;
        } else {
            positions.insert(key, folders.len());
            folders.push(WatchedFolder {
                path: source,
                recursive: rule.recursive,
            });
        }
    }
    folders
}

// ---------------------------------------------------------------------------
// Shared state and filtering
// ---------------------------------------------------------------------------

/// A watched folder with its resolved comparison key.
#[derive(Debug, Clone)]
struct Watched {
    folder: WatchedFolder,
    key: String,
}

impl Watched {
    fn new(folder: WatchedFolder) -> Self {
        let key = norm_key(&folder.path);
        Self { folder, key }
    }
}

struct Shared {
    folders: Vec<Watched>,
    /// Every rule (enabled or not), for the loop guard, matching the engine.
    rules: Vec<Rule>,
    protected: ProtectedRoots,
    /// Keys of candidate paths that were seeded or already reported at least
    /// once. Only used to avoid reporting the same file again after a rescan.
    known: HashSet<String>,
}

/// Decide whether a raw event path is a candidate file the agent should see.
///
/// The path must resolve inside a watched folder (direct child for
/// non-recursive folders), pass the shared entry policy, not lie inside an
/// ignored folder, a protected tree or any rule destination. Returns the
/// resolved path (parent canonicalised, final component untouched so links
/// are never followed).
fn candidate_path(raw: &Path, shared: &Shared) -> Option<PathBuf> {
    let resolved = resolve_entry_path(raw).ok()?;
    let key = norm_key(&resolved);
    let in_scope = shared.folders.iter().any(|watched| {
        key_is_same_or_inside(&key, &watched.key)
            && (watched.folder.recursive
                || resolved
                    .parent()
                    .map(|parent| norm_key(parent) == watched.key)
                    .unwrap_or(false))
    });
    if !in_scope {
        return None;
    }
    if has_ignored_component(&resolved) {
        return None;
    }
    if shared.protected.check(&resolved).is_some() {
        return None;
    }
    if is_inside_any_destination(&resolved, &shared.rules) {
        return None;
    }
    match classify_entry(&resolved) {
        Ok(None) => Some(resolved),
        _ => None,
    }
}

/// Walk the watched folders and collect raw file paths (no filtering yet).
/// Never follows or descends into reparse points, hidden/system folders,
/// ignored folder names, protected trees or destination folders.
fn collect_raw_files(shared: &Shared) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for watched in &shared.folders {
        collect_dir(&watched.folder.path, watched.folder.recursive, shared, &mut out);
    }
    out
}

fn collect_dir(dir: &Path, recursive: bool, shared: &Shared, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(OsString, PathBuf)> = entries
        .flatten()
        .map(|entry| (entry.file_name(), entry.path()))
        .collect();
    items.sort_by(|a, b| {
        let left = a.0.to_string_lossy().to_lowercase();
        let right = b.0.to_string_lossy().to_lowercase();
        left.cmp(&right).then_with(|| a.0.cmp(&b.0))
    });
    for (name, path) in items {
        let Ok(attrs) = file_attributes(&path) else {
            continue;
        };
        if is_directory_attrs(attrs) {
            if !recursive
                || is_reparse_attrs(attrs)
                || is_hidden_or_system_attrs(attrs)
                || is_ignored_dir_name(&name)
            {
                continue;
            }
            if shared.protected.check(&path).is_some()
                || is_inside_any_destination(&path, &shared.rules)
            {
                continue;
            }
            collect_dir(&path, true, shared, out);
        } else {
            out.push(path);
        }
    }
}

/// Remember every candidate file that currently exists in the watched
/// folders as already known, without emitting anything.
fn seed_known(shared: &mut Shared) {
    let raw = collect_raw_files(shared);
    for path in raw {
        if let Some(resolved) = candidate_path(&path, shared) {
            shared.known.insert(norm_key(&resolved));
        }
    }
}

/// Walk the watched folders and return candidate files that have never been
/// reported before, remembering them as known.
fn rescan_unseen(shared: &mut Shared) -> Vec<PathBuf> {
    let raw = collect_raw_files(shared);
    let mut found: Vec<PathBuf> = Vec::new();
    for path in raw {
        if let Some(resolved) = candidate_path(&path, shared) {
            if shared.known.insert(norm_key(&resolved)) {
                found.push(resolved);
            }
        }
    }
    found.sort_by_key(|a| norm_key(a));
    found
}

/// Handle one debounced batch from `notify-debouncer-mini`. Runs on the
/// debouncer's thread; filters, updates the known set and forwards a
/// [`WatchEvent`] to the agent channel.
fn handle_batch(result: DebounceEventResult, shared: &Mutex<Shared>, tx: &Sender<WatchEvent>) {
    match result {
        Ok(DebouncedEventBatch::Events(events)) => {
            let mut guard = match shared.lock() {
                Ok(guard) => guard,
                Err(_) => {
                    let _ = tx.send(WatchEvent::Error(
                        "the folder watcher state is unavailable".to_string(),
                    ));
                    return;
                }
            };
            let mut changed: Vec<PathBuf> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            for event in events {
                let Some(resolved) = candidate_path(&event.path, &guard) else {
                    continue;
                };
                let key = norm_key(&resolved);
                guard.known.insert(key.clone());
                if seen.insert(key) {
                    changed.push(resolved);
                }
            }
            drop(guard);
            if !changed.is_empty() {
                let _ = tx.send(WatchEvent::Changed(changed));
            }
        }
        Ok(DebouncedEventBatch::Rescan) => {
            let mut guard = match shared.lock() {
                Ok(guard) => guard,
                Err(_) => {
                    let _ = tx.send(WatchEvent::Error(
                        "the folder watcher state is unavailable".to_string(),
                    ));
                    return;
                }
            };
            let paths = rescan_unseen(&mut guard);
            drop(guard);
            if !paths.is_empty() {
                let _ = tx.send(WatchEvent::Rescan(paths));
            }
        }
        Ok(_) => {}
        Err(err) => {
            let _ = tx.send(WatchEvent::Error(err.to_string()));
        }
    }
}

// ---------------------------------------------------------------------------
// FolderWatcher
// ---------------------------------------------------------------------------

/// Debounced watcher for the folders derived from the configured rules.
///
/// Dropping the value stops the OS watches and the debounce thread.
pub struct FolderWatcher {
    debouncer: Debouncer<RecommendedWatcher>,
    rx: Receiver<WatchEvent>,
    tx: Sender<WatchEvent>,
    shared: Arc<Mutex<Shared>>,
    protected: ProtectedRoots,
}

impl FolderWatcher {
    /// Start watching the folders derived from `state` with the default
    /// 400 ms debounce (see [`watched_folders`]).
    pub fn start(state: &AppState, protected: &ProtectedRoots) -> Result<Self, WatchError> {
        Self::start_with_timeout(state, protected, DEBOUNCE)
    }

    /// Like [`FolderWatcher::start`] with an explicit debounce timeout
    /// (tests use a short timeout).
    pub fn start_with_timeout(
        state: &AppState,
        protected: &ProtectedRoots,
        timeout: Duration,
    ) -> Result<Self, WatchError> {
        let folders = watched_folders(state, protected);
        let rules = state.config.rules.clone();
        Self::watch_folders(folders, rules, protected.clone(), timeout)
    }

    /// Watch an explicit set of folders. `rules` is the full rule list used
    /// by the loop guard (paths inside any rule destination are ignored).
    ///
    /// Folders must already be validated; an OS watch failure is returned as
    /// [`WatchError::Watch`] and stops the watcher.
    pub fn watch_folders(
        folders: Vec<WatchedFolder>,
        rules: Vec<Rule>,
        protected: ProtectedRoots,
        timeout: Duration,
    ) -> Result<Self, WatchError> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = Arc::new(Mutex::new(Shared {
            folders: folders.iter().cloned().map(Watched::new).collect(),
            rules,
            protected: protected.clone(),
            known: HashSet::new(),
        }));

        let handler_shared = Arc::clone(&shared);
        let handler_tx = tx.clone();
        let mut debouncer = new_debouncer(timeout, move |result: DebounceEventResult| {
            handle_batch(result, &handler_shared, &handler_tx);
        })
        .map_err(|err| WatchError::Init(err.to_string()))?;

        // Register the watches before seeding the known set: a file created
        // while we are seeding produces an event that is still delivered.
        for folder in &folders {
            let mode = if folder.recursive {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            debouncer
                .watcher()
                .watch(&folder.path, mode)
                .map_err(|err| WatchError::Watch {
                    path: folder.path.clone(),
                    message: err.to_string(),
                })?;
        }

        {
            let mut guard = shared.lock().map_err(|_| WatchError::Poisoned)?;
            seed_known(&mut guard);
        }

        Ok(Self {
            debouncer,
            rx,
            tx,
            shared,
            protected,
        })
    }

    /// The folders currently watched.
    pub fn folders(&self) -> Vec<WatchedFolder> {
        match self.shared.lock() {
            Ok(guard) => guard.folders.iter().map(|w| w.folder.clone()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Receive the next event without blocking.
    pub fn try_recv(&self) -> Result<WatchEvent, TryRecvError> {
        self.rx.try_recv()
    }

    /// Receive the next event, waiting at most `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<WatchEvent, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Re-derive the watched folders from `state` (call after rules change).
    ///
    /// Watches for removed folders are dropped, new folders are watched and
    /// existing files in newly watched folders are seeded as known so they are
    /// not reported as new arrivals. Known paths are kept.
    pub fn refresh(&mut self, state: &AppState) -> Result<(), WatchError> {
        let folders = watched_folders(state, &self.protected);
        let rules = state.config.rules.clone();

        let old: Vec<Watched> = {
            let guard = self.shared.lock().map_err(|_| WatchError::Poisoned)?;
            guard.folders.clone()
        };

        // Never call into the debouncer while holding the shared lock: its
        // handler thread locks the same state.
        for watched in &old {
            let still_same = folders.iter().any(|folder| {
                norm_key(&folder.path) == watched.key
                    && folder.recursive == watched.folder.recursive
            });
            if !still_same {
                let _ = self.debouncer.watcher().unwatch(&watched.folder.path);
            }
        }
        for folder in &folders {
            let key = norm_key(&folder.path);
            let already = old
                .iter()
                .any(|watched| watched.key == key && watched.folder.recursive == folder.recursive);
            if !already {
                let mode = if folder.recursive {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                self.debouncer
                    .watcher()
                    .watch(&folder.path, mode)
                    .map_err(|err| WatchError::Watch {
                        path: folder.path.clone(),
                        message: err.to_string(),
                    })?;
            }
        }

        let mut guard = self.shared.lock().map_err(|_| WatchError::Poisoned)?;
        guard.folders = folders.iter().cloned().map(Watched::new).collect();
        guard.rules = rules;
        // Existing files in newly watched folders are not new arrivals.
        seed_known(&mut guard);
        Ok(())
    }

    /// Scan the watched folders now and report candidate files that were never
    /// reported before as [`WatchEvent::Rescan`].
    ///
    /// This is the same safe rescan the watcher runs automatically when the
    /// OS reports lost events; call it explicitly after sleep/resume if the
    /// OS did not report the loss.
    pub fn rescan_from_missed_events(&self) -> Result<(), WatchError> {
        let mut guard = self.shared.lock().map_err(|_| WatchError::Poisoned)?;
        let paths = rescan_unseen(&mut guard);
        drop(guard);
        if !paths.is_empty() {
            let _ = self.tx.send(WatchEvent::Rescan(paths));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests (temporary folders only)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use notify_debouncer_mini::{DebouncedEvent, DebouncedEventKind};
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> io::Result<Self> {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "sorta_unit_watcher_{name}_{}_{n}",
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

    fn any_event(path: &Path) -> DebouncedEvent {
        DebouncedEvent::new(path.to_path_buf(), DebouncedEventKind::Any)
    }

    fn setup(dir: &Path, folder: WatchedFolder) -> (Mutex<Shared>, Sender<WatchEvent>, Receiver<WatchEvent>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = Mutex::new(Shared {
            folders: vec![Watched::new(folder)],
            rules: Vec::new(),
            protected: ProtectedRoots::custom([dir.join("protected")]),
            known: HashSet::new(),
        });
        (shared, tx, rx)
    }

    #[test]
    fn events_keep_only_candidates_inside_watched_folders() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("events")?;
        let watch = temp.path().join("watch");
        let outside = temp.path().join("outside");
        let protected = temp.path().join("protected");
        fs::create_dir_all(&watch)?;
        fs::create_dir_all(&outside)?;
        fs::create_dir_all(&protected)?;

        let good = watch.join("new.txt");
        let second = watch.join("second.pdf");
        let part = watch.join("download.crdownload");
        let outside_file = outside.join("elsewhere.txt");
        let protected_file = protected.join("guarded.txt");
        for path in [&good, &second, &part, &outside_file, &protected_file] {
            fs::write(path, b"x")?;
        }

        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch.clone(),
                recursive: false,
            },
        );
        let batch = DebouncedEventBatch::Events(vec![
            any_event(&good),
            any_event(&outside_file),
            any_event(&part),
            any_event(&protected_file),
            any_event(&watch),
            any_event(&good.join("missing-parent").join("ghost.txt")),
            any_event(&good),
        ]);
        handle_batch(Ok(batch), &shared, &tx);

        match rx.try_recv()? {
            WatchEvent::Changed(paths) => {
                // `good` appears twice in the batch but is reported once; the
                // partial download, the directory, the missing path, the
                // protected file and the file outside the watched folder are
                // all dropped.
                assert_eq!(paths, vec![resolve_entry_path(&good)?]);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn non_recursive_folder_ignores_files_in_subfolders() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("nonrecursive")?;
        let watch = temp.path().join("watch");
        let sub = watch.join("sub");
        fs::create_dir_all(&sub)?;
        let direct = watch.join("direct.txt");
        let nested = sub.join("nested.txt");
        fs::write(&direct, b"x")?;
        fs::write(&nested, b"y")?;

        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch.clone(),
                recursive: false,
            },
        );
        handle_batch(
            Ok(DebouncedEventBatch::Events(vec![any_event(&nested), any_event(&direct)])),
            &shared,
            &tx,
        );
        match rx.try_recv()? {
            WatchEvent::Changed(paths) => assert_eq!(paths, vec![resolve_entry_path(&direct)?]),
            other => panic!("unexpected event: {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn recursive_folder_accepts_nested_files_but_not_ignored_folders(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("recursive")?;
        let watch = temp.path().join("watch");
        let sub = watch.join("sub");
        let git = watch.join(".git");
        fs::create_dir_all(&sub)?;
        fs::create_dir_all(&git)?;
        let nested = sub.join("nested.txt");
        let ignored = git.join("config");
        fs::write(&nested, b"y")?;
        fs::write(&ignored, b"z")?;

        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch.clone(),
                recursive: true,
            },
        );
        handle_batch(
            Ok(DebouncedEventBatch::Events(vec![any_event(&ignored), any_event(&nested)])),
            &shared,
            &tx,
        );
        match rx.try_recv()? {
            WatchEvent::Changed(paths) => assert_eq!(paths, vec![resolve_entry_path(&nested)?]),
            other => panic!("unexpected event: {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn rescan_batch_reports_only_unseen_candidates() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("rescan")?;
        let watch = temp.path().join("watch");
        fs::create_dir_all(&watch)?;
        let existing = watch.join("existing.txt");
        let hidden_part = watch.join("partial.tmp");
        fs::write(&existing, b"old")?;
        fs::write(&hidden_part, b"partial")?;

        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch.clone(),
                recursive: false,
            },
        );
        {
            let mut guard = shared.lock().map_err(|_| "poisoned")?;
            seed_known(&mut guard);
        }

        // Files created while events were lost.
        let missed_a = watch.join("missed-a.txt");
        let missed_b = watch.join("missed-b.txt");
        fs::write(&missed_a, b"a")?;
        fs::write(&missed_b, b"b")?;

        handle_batch(Ok(DebouncedEventBatch::Rescan), &shared, &tx);
        match rx.try_recv()? {
            WatchEvent::Rescan(paths) => {
                assert_eq!(
                    paths,
                    vec![resolve_entry_path(&missed_a)?, resolve_entry_path(&missed_b)?]
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }
        // A second rescan with nothing new emits nothing.
        handle_batch(Ok(DebouncedEventBatch::Rescan), &shared, &tx);
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn events_for_a_known_path_are_still_delivered() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("known")?;
        let watch = temp.path().join("watch");
        fs::create_dir_all(&watch)?;
        let file = watch.join("growing.bin");
        fs::write(&file, b"1")?;

        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch.clone(),
                recursive: false,
            },
        );
        {
            let mut guard = shared.lock().map_err(|_| "poisoned")?;
            seed_known(&mut guard);
        }
        // The seeded file changes again: a debounced change must still reach
        // the agent so a file skipped as unstable can be retried.
        handle_batch(Ok(DebouncedEventBatch::Events(vec![any_event(&file)])), &shared, &tx);
        match rx.try_recv()? {
            WatchEvent::Changed(paths) => assert_eq!(paths, vec![resolve_entry_path(&file)?]),
            other => panic!("unexpected event: {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn empty_batches_emit_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("empty")?;
        let watch = temp.path().join("watch");
        fs::create_dir_all(&watch)?;
        let (shared, tx, rx) = setup(
            temp.path(),
            WatchedFolder {
                path: watch,
                recursive: false,
            },
        );
        handle_batch(Ok(DebouncedEventBatch::Events(Vec::new())), &shared, &tx);
        handle_batch(Ok(DebouncedEventBatch::Rescan), &shared, &tx);
        assert!(rx.try_recv().is_err());
        Ok(())
    }
}
