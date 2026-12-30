//! Batch 3 integration tests for `sorta::watcher`.
//!
//! Every test works only inside a uniquely named temporary folder under
//! `%TEMP%` that is removed on drop. The OS watcher (ReadDirectoryChangesW on
//! Windows, through `notify` and `notify-debouncer-mini`) is real; only the
//! debounce timeout is shortened so tests do not have to wait 400 ms per
//! event. Event delivery is asynchronous, so the helpers poll with a generous
//! deadline instead of assuming fixed sleeps.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::RecvTimeoutError;

use sorta::config::{AppState, Rule};
use sorta::safety::{
    find_rule_cycles, norm_key, resolve_entry_path, resolve_path, ProtectedRoots,
};
use sorta::watcher::{
    watched_folders, FolderWatcher, WatchError, WatchEvent, WatchedFolder, DEBOUNCE,
};
use windows_sys::Win32::Storage::FileSystem::{
    SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Short debounce used by the real-watcher tests.
const FAST_DEBOUNCE: Duration = Duration::from_millis(60);
/// Generous deadline for an expected event.
const WAIT: Duration = Duration::from_secs(10);
/// Window during which nothing may be reported.
const QUIET: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------
// Temporary folders and fixtures
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b3_watcher_{name}_{}_{n}",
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

/// Reset hidden/system attributes so the temporary tree can be removed.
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

struct Workspace {
    dir: TempDir,
    src: PathBuf,
    src_b: PathBuf,
    dst: PathBuf,
    dst_other: PathBuf,
    protected: PathBuf,
}

impl Workspace {
    fn new(name: &str) -> io::Result<Self> {
        let dir = TempDir::new(name)?;
        let src = dir.path().join("src");
        let src_b = dir.path().join("src_b");
        let dst = dir.path().join("dst");
        let dst_other = dir.path().join("dst_other");
        let protected = dir.path().join("protected");
        for path in [&src, &src_b, &dst, &dst_other, &protected] {
            fs::create_dir_all(path)?;
        }
        Ok(Self {
            dir,
            src,
            src_b,
            dst,
            dst_other,
            protected,
        })
    }

    fn protected_roots(&self) -> ProtectedRoots {
        ProtectedRoots::custom([self.protected.clone()])
    }
}

/// A rule that is ready to run (enabled and previously previewed).
fn active_rule(name: &str, source: &Path, destination: &Path, recursive: bool) -> Rule {
    let mut rule = Rule::new(name, source, destination);
    rule.enabled = true;
    rule.previewed = true;
    rule.recursive = recursive;
    rule
}

fn state_with(rules: Vec<Rule>) -> AppState {
    let mut state = AppState::default();
    state.config.accept_terms();
    state.config.rules = rules;
    state
}

fn resolved(path: &Path) -> PathBuf {
    resolve_entry_path(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Mark `path` hidden using the Win32 attribute call (test-only).
fn set_hidden(path: &Path) -> io::Result<()> {
    set_attrs(path, FILE_ATTRIBUTE_HIDDEN)
}

// ---------------------------------------------------------------------------
// Event helpers
// ---------------------------------------------------------------------------

/// Wait until a `Changed` event reports `expected` (resolved comparison).
/// Fails on timeout, on a watcher error, or if the channel disconnects.
fn wait_for_changed(watcher: &FolderWatcher, expected: &Path, within: Duration) -> Result<(), String> {
    let target = norm_key(expected);
    let deadline = Instant::now() + within;
    let mut seen: Vec<String> = Vec::new();
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("timed out waiting for Changed({target}); saw {seen:?}"));
        }
        match watcher.recv_timeout(deadline - now) {
            Ok(WatchEvent::Changed(paths)) => {
                for path in &paths {
                    let key = norm_key(path);
                    if key == target {
                        // Nothing else in the same batch may be unexpected
                        // noise from outside the watched scope.
                        for other in &paths {
                            assert!(
                                other.exists() || norm_key(other) == target,
                                "unexpected vanished path in batch: {}",
                                other.display()
                            );
                        }
                        return Ok(());
                    }
                    seen.push(key);
                }
            }
            Ok(WatchEvent::Rescan(paths)) => {
                seen.push(format!("Rescan({paths:?})"));
            }
            Ok(WatchEvent::Error(message)) => {
                return Err(format!("watcher reported an error: {message}"));
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!("timed out waiting for Changed({target}); saw {seen:?}"));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(format!(
                    "watcher channel disconnected while waiting for {target}; saw {seen:?}"
                ));
            }
        }
    }
}

/// Collect every event that arrives within `window`.
fn collect_events(watcher: &FolderWatcher, window: Duration) -> Vec<WatchEvent> {
    let deadline = Instant::now() + window;
    let mut events = Vec::new();
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match watcher.recv_timeout(deadline - now) {
            Ok(event) => events.push(event),
            Err(_) => break,
        }
    }
    events
}

/// Assert that the watcher reports nothing for `window`.
fn assert_silent(watcher: &FolderWatcher, window: Duration, why: &str) -> TestResult {
    let events = collect_events(watcher, window);
    if !events.is_empty() {
        return Err(format!("expected no watcher events ({why}), got {events:?}").into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Which folders are watched
// ---------------------------------------------------------------------------

#[test]
fn watched_folders_keeps_only_enabled_previewed_valid_non_cyclic_non_destination_rules(
) -> TestResult {
    let ws = Workspace::new("selection")?;
    let protected = ws.protected_roots();
    let dst_x = ws.dir.path().join("dst_x");
    let inside_dst = ws.dst.join("sub");
    let missing = ws.dir.path().join("missing_source");
    let protected_sub = ws.protected.join("sub");
    for path in [&dst_x, &inside_dst, &protected_sub] {
        fs::create_dir_all(path)?;
    }

    // Watched: two overlapping rules for src merge into one folder (recursive wins).
    let r_plain = active_rule("plain", &ws.src, &ws.dst, false);
    let r_recursive = active_rule("recursive", &ws.src, &ws.dst_other, true);
    // Not watched: disabled or never previewed.
    let mut r_unpreviewed = active_rule("unpreviewed", &ws.src_b, &ws.dst, false);
    r_unpreviewed.previewed = false;
    let mut r_disabled = active_rule("disabled", &ws.src_b, &ws.dst, true);
    r_disabled.enabled = false;
    // Not watched: fails validation.
    let r_relative = active_rule("relative", Path::new("relative\\src"), &ws.dst, false);
    let r_missing = active_rule("missing", &missing, &ws.dst, false);
    let r_protected = active_rule("protected", &ws.protected, &ws.dst, false);
    let r_protected_sub = active_rule("protected sub", &protected_sub, &ws.dst, false);
    // Not watched: they form a cycle (src_c -> dst_x -> src_c).
    let src_c = ws.dir.path().join("src_c");
    fs::create_dir_all(&src_c)?;
    let r_cycle_a = active_rule("cycle a", &src_c, &dst_x, false);
    let r_cycle_b = active_rule("cycle b", &dst_x, &src_c, false);
    // Not watched: the source is inside another rule's destination (loop guard).
    let r_dest_source = active_rule("destination as source", &ws.dst, &ws.dst_other, false);
    let r_inside_dest = active_rule("inside destination", &inside_dst, &ws.dst_other, false);

    let state = state_with(vec![
        r_plain,
        r_recursive,
        r_unpreviewed,
        r_disabled,
        r_relative,
        r_missing,
        r_protected,
        r_protected_sub,
        r_cycle_a,
        r_cycle_b,
        r_dest_source,
        r_inside_dest,
    ]);

    let folders = watched_folders(&state, &protected);
    assert_eq!(
        folders,
        vec![WatchedFolder {
            path: resolve_path(&ws.src)?,
            recursive: true,
        }],
        "only src (merged, recursive) may be watched"
    );
    Ok(())
}

#[test]
fn a_cycle_only_disables_the_rules_involved_and_keeps_other_rules_watched() -> TestResult {
    let ws = Workspace::new("cycle_only")?;
    let protected = ws.protected_roots();
    let loop_dir = ws.dir.path().join("loop_dir");
    let fresh = ws.dir.path().join("fresh_src");
    for path in [&loop_dir, &fresh] {
        fs::create_dir_all(path)?;
    }

    // A: src -> dst (fine). B: loop_dir -> B_dest, C: B_dest -> loop_dir (cycle).
    let r_ok = active_rule("ok", &ws.src, &ws.dst, false);
    let r_b = active_rule("cycle b", &loop_dir, &ws.dst_other, false);
    let r_c = active_rule("cycle c", &ws.dst_other, &loop_dir, false);
    let mut state = state_with(vec![r_ok, r_b, r_c]);
    assert!(
        !find_rule_cycles(&state.config.rules, &protected).is_empty(),
        "B and C form a cycle"
    );

    // Only the rule that is not involved in the loop is watched.
    let folders = watched_folders(&state, &protected);
    assert_eq!(
        folders,
        vec![WatchedFolder {
            path: resolve_path(&ws.src)?,
            recursive: false,
        }]
    );

    // Disabling one member removes the cycle itself, but the loop guard is
    // wider than the cycle check: it protects every rule destination,
    // including the destination of a disabled rule. B's source is C's
    // destination, so B is still not watched, and the disabled C never is.
    // The unrelated rule A is unaffected.
    state.config.rules[2].enabled = false;
    let active: Vec<Rule> = state
        .config
        .rules
        .iter()
        .filter(|rule| rule.enabled)
        .cloned()
        .collect();
    assert!(
        find_rule_cycles(&active, &protected).is_empty(),
        "with C disabled there is no cycle among the active rules"
    );
    let folders = watched_folders(&state, &protected);
    let keys: Vec<String> = folders.iter().map(|folder| norm_key(&folder.path)).collect();
    assert_eq!(
        keys,
        vec![norm_key(&resolve_path(&ws.src)?)],
        "only the unrelated rule is watched"
    );

    // A new rule whose source is not inside any destination is watched even
    // though the formerly cyclic rules are still configured.
    state
        .config
        .rules
        .push(active_rule("fresh", &fresh, &ws.dst, false));
    let folders = watched_folders(&state, &protected);
    let keys: Vec<String> = folders.iter().map(|folder| norm_key(&folder.path)).collect();
    assert!(
        keys.contains(&norm_key(&resolve_path(&fresh)?)),
        "fresh rule watched: {keys:?}"
    );
    assert!(!keys.contains(&norm_key(&resolve_path(&loop_dir)?)));
    assert!(!keys.contains(&norm_key(&ws.dst_other)));
    Ok(())
}

// ---------------------------------------------------------------------------
// Real watcher on temporary folders
// ---------------------------------------------------------------------------

#[test]
fn watcher_starts_with_no_rules_and_reports_unwatchable_folders() -> TestResult {
    // The default debounce is the specified 400 ms.
    assert_eq!(DEBOUNCE, Duration::from_millis(400));

    let ws = Workspace::new("empty_start")?;
    let protected = ws.protected_roots();
    let state = state_with(Vec::new());
    assert!(watched_folders(&state, &protected).is_empty());

    let watcher = FolderWatcher::start(&state, &protected)?;
    assert!(watcher.folders().is_empty());
    assert!(watcher.try_recv().is_err(), "no folder, no events");
    assert_silent(&watcher, Duration::from_millis(250), "nothing is watched")?;

    // A folder that cannot be watched is reported as `WatchError::Watch`.
    let missing = ws.dir.path().join("no_such_folder");
    let error = match FolderWatcher::watch_folders(
        vec![WatchedFolder {
            path: missing.clone(),
            recursive: false,
        }],
        Vec::new(),
        protected,
        FAST_DEBOUNCE,
    ) {
        Ok(_) => return Err("watching a missing folder must fail".into()),
        Err(error) => error,
    };
    match &error {
        WatchError::Watch { path, message } => {
            assert_eq!(path, &missing);
            assert!(!message.is_empty());
        }
        other => return Err(format!("expected WatchError::Watch, got {other:?}").into()),
    }
    assert!(error.to_string().contains("could not watch"));
    Ok(())
}

#[test]
fn new_file_is_reported_while_a_preexisting_file_is_not() -> TestResult {
    let ws = Workspace::new("basic")?;
    let protected = ws.protected_roots();
    let existing = ws.src.join("existing.txt");
    fs::write(&existing, b"was here before Sorta started")?;
    let state = state_with(vec![active_rule("all", &ws.src, &ws.dst, false)]);

    let watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;
    assert_eq!(watcher.folders(), watched_folders(&state, &protected));
    assert_eq!(watcher.folders().len(), 1);

    // Pre-existing files are seeded as known: no event for them.
    assert_silent(&watcher, QUIET, "pre-existing files are not new arrivals")?;

    let new_file = ws.src.join("new.txt");
    fs::write(&new_file, b"just arrived")?;
    wait_for_changed(&watcher, &resolved(&new_file), WAIT)?;

    // The batch contained only the new file: the pre-existing one was not
    // reported alongside it or afterwards.
    assert_silent(&watcher, QUIET, "no event for the pre-existing file")?;

    // A second new file is reported too.
    let second = ws.src.join("second.pdf");
    fs::write(&second, b"%PDF")?;
    wait_for_changed(&watcher, &resolved(&second), WAIT)?;
    assert_silent(&watcher, QUIET, "nothing else changed")?;
    Ok(())
}

#[test]
fn partial_downloads_hidden_files_and_protected_paths_are_not_reported() -> TestResult {
    let ws = Workspace::new("filters")?;
    let protected = ws.protected_roots();
    let state = state_with(vec![active_rule("all", &ws.src, &ws.dst, false)]);
    let watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;

    // Partial downloads, shortcuts, system-managed files and hidden files are
    // filtered by the shared entry policy before the agent sees them.
    for name in [
        "movie.crdownload",
        "archive.zip.part",
        "scratch.tmp",
        "shortcut.lnk",
        "desktop.ini",
        "thumbs.db",
    ] {
        fs::write(ws.src.join(name), b"ignored")?;
    }
    let hidden = ws.src.join("hidden.txt");
    fs::write(&hidden, b"hidden")?;
    set_hidden(&hidden)?;
    assert_silent(&watcher, QUIET, "filtered entries never produce events")?;

    // A normal file is still reported, so the watcher is demonstrably alive.
    let normal = ws.src.join("normal.txt");
    fs::write(&normal, b"ok")?;
    wait_for_changed(&watcher, &resolved(&normal), WAIT)?;
    assert_silent(&watcher, QUIET, "only filtered entries were created")?;
    Ok(())
}

#[test]
fn non_recursive_rule_reports_only_direct_children() -> TestResult {
    let ws = Workspace::new("non_recursive")?;
    let protected = ws.protected_roots();
    let sub = ws.src.join("sub");
    fs::create_dir_all(&sub)?;
    let state = state_with(vec![active_rule("top only", &ws.src, &ws.dst, false)]);
    let watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;

    let nested = sub.join("nested.txt");
    fs::write(&nested, b"inside a subfolder")?;
    assert_silent(&watcher, QUIET, "subfolders are not watched for a non-recursive rule")?;

    let direct = ws.src.join("direct.txt");
    fs::write(&direct, b"direct child")?;
    wait_for_changed(&watcher, &resolved(&direct), WAIT)?;
    assert_silent(&watcher, QUIET, "the nested file is still ignored")?;
    Ok(())
}

#[test]
fn recursive_rule_reports_nested_files_but_not_ignored_folders_or_destinations() -> TestResult {
    let ws = Workspace::new("recursive")?;
    let protected = ws.protected_roots();
    let nested_dir = ws.src.join("nested");
    let git_dir = ws.src.join(".git");
    let node_dir = ws.src.join("node_modules");
    let target_dir = ws.src.join("target");
    for path in [&nested_dir, &git_dir, &node_dir, &target_dir] {
        fs::create_dir_all(path)?;
    }
    // Rule 1 watches src recursively. Rule 2 sends files from src_b into
    // src/sub_dst, which is inside the watched tree: that destination is the
    // loop guard for rule 1.
    let sub_dst = ws.src.join("sub_dst");
    fs::create_dir_all(&sub_dst)?;
    let state = state_with(vec![
        active_rule("tree", &ws.src, &ws.dst_other, true),
        active_rule("into tree", &ws.src_b, &sub_dst, false),
    ]);
    let watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;

    // Nested files in ignored folders are never reported.
    for path in [
        git_dir.join("config"),
        node_dir.join("package.js"),
        target_dir.join("out.bin"),
    ] {
        fs::write(&path, b"ignored")?;
    }
    // Files written into a rule destination inside the watched tree are
    // ignored too (loop guard).
    fs::write(sub_dst.join("dropped.txt"), b"moved output")?;
    assert_silent(&watcher, QUIET, "ignored folders and destinations are filtered")?;

    // A nested file in a normal subfolder is reported.
    let nested = nested_dir.join("report.txt");
    fs::write(&nested, b"nested")?;
    wait_for_changed(&watcher, &resolved(&nested), WAIT)?;
    assert_silent(&watcher, QUIET, "still nothing from ignored folders or destinations")?;

    // A new subfolder created while watching is picked up recursively.
    let later_dir = ws.src.join("later");
    fs::create_dir_all(&later_dir)?;
    let later = later_dir.join("deep.txt");
    fs::write(&later, b"deep")?;
    wait_for_changed(&watcher, &resolved(&later), WAIT)?;
    Ok(())
}

#[test]
fn rescan_reports_only_files_never_reported_before() -> TestResult {
    let ws = Workspace::new("rescan")?;
    let protected = ws.protected_roots();
    let existing = ws.src.join("existing.txt");
    fs::write(&existing, b"already known")?;
    let state = state_with(vec![active_rule("all", &ws.src, &ws.dst, false)]);

    // A long debounce keeps normal events pending while the rescan runs.
    let watcher = FolderWatcher::start_with_timeout(&state, &protected, Duration::from_millis(900))?;

    // Preexisting files are known: a rescan finds nothing to report.
    watcher.rescan_from_missed_events()?;
    assert_silent(&watcher, Duration::from_millis(350), "known files are not rescanned")?;

    // A file created before its debounced event fired: the rescan (the same
    // work the watcher does when the OS reports lost events) finds it.
    let missed = ws.src.join("missed.txt");
    fs::write(&missed, b"written while events were delayed")?;
    watcher.rescan_from_missed_events()?;
    match watcher.recv_timeout(Duration::from_millis(250)) {
        Ok(WatchEvent::Rescan(paths)) => {
            assert_eq!(paths, vec![resolved(&missed)]);
        }
        other => return Err(format!("expected Rescan([missed.txt]), got {other:?}").into()),
    }

    // Calling rescan again must not report the file a second time. The normal
    // debounced change for it still arrives (and is idempotent for the agent);
    // it is the only event that may arrive.
    watcher.rescan_from_missed_events()?;
    match watcher.recv_timeout(WAIT) {
        Ok(WatchEvent::Rescan(paths)) => {
            return Err(format!("rescan reported known files again: {paths:?}").into());
        }
        Ok(WatchEvent::Changed(paths)) => {
            for path in &paths {
                assert_eq!(
                    norm_key(path),
                    norm_key(&resolved(&missed)),
                    "unexpected change reported: {}",
                    path.display()
                );
            }
        }
        Ok(WatchEvent::Error(message)) => {
            return Err(format!("watcher error: {message}").into());
        }
        Err(RecvTimeoutError::Timeout) => {
            return Err("the normal debounced change never arrived".into());
        }
        Err(RecvTimeoutError::Disconnected) => {
            return Err("watcher channel disconnected".into());
        }
    }

    // With every file known, a final rescan is silent.
    watcher.rescan_from_missed_events()?;
    assert_silent(&watcher, Duration::from_millis(350), "nothing new exists")?;
    Ok(())
}

#[test]
fn refresh_watches_new_folders_seeds_them_and_drops_removed_ones() -> TestResult {
    let ws = Workspace::new("refresh")?;
    let protected = ws.protected_roots();
    let rule_a = active_rule("a", &ws.src, &ws.dst, false);
    let rule_b = active_rule("b", &ws.src_b, &ws.dst_other, false);
    let mut state = state_with(vec![rule_a]);
    let mut watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;
    assert_eq!(watcher.folders().len(), 1);

    // src_b is not watched yet: files created there produce nothing.
    let before_b = ws.src_b.join("before_b.txt");
    fs::write(&before_b, b"created before the rule")?;
    assert_silent(&watcher, QUIET, "src_b is not watched yet")?;

    // Add the second rule and refresh: src_b is watched and its existing
    // files are seeded as known.
    state.config.rules.push(rule_b.clone());
    watcher.refresh(&state)?;
    assert_eq!(watcher.folders(), watched_folders(&state, &protected));
    assert_eq!(watcher.folders().len(), 2);
    assert_silent(&watcher, QUIET, "files already in a newly watched folder are not new")?;

    let fresh = ws.src_b.join("fresh.txt");
    fs::write(&fresh, b"new arrival")?;
    wait_for_changed(&watcher, &resolved(&fresh), WAIT)?;
    assert_silent(&watcher, QUIET, "only fresh.txt changed")?;

    // Remove the second rule and refresh: src_b is no longer watched.
    state.config.rules.pop();
    watcher.refresh(&state)?;
    assert_eq!(watcher.folders().len(), 1);
    let after_b = ws.src_b.join("after_removal.txt");
    fs::write(&after_b, b"ignored now")?;
    assert_silent(&watcher, QUIET, "src_b was unwatched")?;
    // The first folder is still watched.
    let still = ws.src.join("still_watched.txt");
    fs::write(&still, b"hello")?;
    wait_for_changed(&watcher, &resolved(&still), WAIT)?;

    // Switching the first rule to recursive starts reporting nested files.
    let nested_dir = ws.src.join("sub");
    fs::create_dir_all(&nested_dir)?;
    let nested = nested_dir.join("nested.txt");
    fs::write(&nested, b"nested")?;
    assert_silent(&watcher, QUIET, "nested files are ignored while non-recursive")?;
    state.config.rules[0].recursive = true;
    watcher.refresh(&state)?;
    assert_eq!(watcher.folders().len(), 1);
    assert!(watcher.folders()[0].recursive);
    let later_nested = nested_dir.join("later.txt");
    fs::write(&later_nested, b"nested again")?;
    wait_for_changed(&watcher, &resolved(&later_nested), WAIT)?;

    // Removing every rule stops watching altogether.
    state.config.rules.clear();
    watcher.refresh(&state)?;
    assert!(watcher.folders().is_empty());
    let final_file = ws.src.join("final.txt");
    fs::write(&final_file, b"nobody is watching")?;
    assert_silent(&watcher, QUIET, "no rule, no watch")?;
    Ok(())
}

#[test]
fn destination_folder_of_another_rule_is_ignored_even_when_it_looks_like_a_source() -> TestResult {
    // A rule that is disabled still marks its destination for the loop guard:
    // a file inside any rule destination is never reported as a new arrival.
    let ws = Workspace::new("loop_guard_disabled")?;
    let protected = ws.protected_roots();
    let mut disabled = Rule::new("disabled", &ws.src_b, &ws.dst);
    disabled.previewed = true; // still disabled
    let state = state_with(vec![
        active_rule("top", &ws.src, &ws.dst_other, false),
        disabled,
    ]);
    let watcher = FolderWatcher::start_with_timeout(&state, &protected, FAST_DEBOUNCE)?;

    // dst is a destination of the disabled rule; files appearing there must
    // not become candidates even if dst were watched.
    let in_dest = ws.dst.join("output.txt");
    fs::write(&in_dest, b"rule output")?;
    assert_silent(&watcher, QUIET, "files in an unwatched destination folder are not reported")?;

    // Explicitly watching the destination folder (as a misconfiguration would)
    // still filters its files out because they lie inside a rule destination.
    let guard_watcher = FolderWatcher::watch_folders(
        vec![WatchedFolder {
            path: resolve_path(&ws.dst)?,
            recursive: false,
        }],
        state.config.rules.clone(),
        protected,
        FAST_DEBOUNCE,
    )?;
    let another = ws.dst.join("another.txt");
    fs::write(&another, b"still rule output")?;
    assert_silent(&guard_watcher, QUIET, "the loop guard filters destination files")?;

    // A file in the genuinely watched folder is reported, proving the watcher
    // instance is processing events.
    let real = ws.src.join("real.txt");
    fs::write(&real, b"new")?;
    wait_for_changed(&watcher, &resolved(&real), WAIT)?;
    Ok(())
}
