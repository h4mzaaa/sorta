//! Weekly cleanup of old files in folders the user picked for cleanup.
//!
//! # Safety model
//!
//! 1. **Off by default.** [`crate::config::AppConfig::cleanup_enabled`] starts
//!    `false`; the scheduled entry point [`Cleaner::run_if_due`] does nothing
//!    while it is off. A manual "Run Cleanup Now" may call [`Cleaner::run`],
//!    which still requires every guard below.
//! 2. **Preview + confirmation.** Cleanup only runs when the current cleanup
//!    settings (the effective age threshold and the set of cleanup folders)
//!    match the fingerprint the user confirmed after a preview
//!    ([`settings_fingerprint`], [`Cleaner::preview`], [`Cleaner::confirm`]).
//!    Any change to the cleanup folders or the threshold invalidates the
//!    confirmation and forces a fresh preview.
//! 3. **Explicit folders only, top level only.** Only files directly inside
//!    [`crate::config::AppConfig::cleanup_folders`] are considered. Subfolders
//!    are never descended into or deleted. Relative, missing, non-folder,
//!    hidden/system, reparse-point, ignored (`.git`, `node_modules`, `target`)
//!    and protected folders are refused and reported.
//! 4. **Age from the latest activity.** A file is old enough only when `now`
//!    is at least the threshold (default 30 days, minimum 7) after the
//!    **latest** of its created time, its modified time and the first time
//!    Sorta saw it ([`SeenFile`]). First-seen records live in the agent-owned
//!    `state.toml` and are only ever created for files in cleanup folders.
//! 5. **Entry policy.** The same entry classification as the engine applies:
//!    hidden, system, reparse points, cloud placeholders, shortcuts
//!    (`desktop.ini`, `thumbs.db`, `.lnk`, `.url`) and partial downloads are
//!    skipped, and locked files are left alone.
//! 6. **Recycle Bin only, within the drive's bin capacity.** Every eligible
//!    file is checked with the backend's [`FileBackend::check_recycle`] (the
//!    same fail-closed pre-check the engine uses) during the preview **and**
//!    again right before it is touched. Files are handed only to
//!    [`FileBackend::recycle_file`], which never falls back to a permanent
//!    delete. When recycling is unavailable the file is skipped, the reason
//!    is reported and surfaced as a conflict; nothing is permanently deleted
//!    anywhere in this module.
//!
//!    That per-file check is not enough for a whole run: Windows purges the
//!    oldest items of a drive's Recycle Bin when a new item pushes it past
//!    the configured limit. The preview, and the run after it, therefore keep
//!    a per-drive budget ([`BinSpace`]): the bytes measured in the current
//!    user's Recycle Bin on that drive **plus** the bytes this preview or run
//!    already plans to recycle. A file that would not fit is skipped and
//!    left in place, and if the current usage cannot be read the file is
//!    skipped as well. The preview reports the budget per drive in
//!    [`CleanupPreview::bin_space`].
//! 7. **Write-ahead journal.** Each recycle is described by a `Planned`
//!    [`JournalOp::CleanupRecycle`] record flushed to disk before the Recycle
//!    Bin is called, then `Completed` (or `Aborted`/`NeedsAttention`).
//!    [`crate::engine::Engine::recover`] finishes the log and statistics for
//!    a recycle that crashed before they were written.
//!
//! Recycled files live in the Windows Recycle Bin. Windows may purge old
//! Recycle Bin items when the bin is full, so the UI never promises that
//! cleaned files are kept forever.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{
    AppConfig, AppState, Conflict, LogEntry, LogKind, SeenFile,
};
use crate::engine::{
    gate_reason, skip_from_problem, FileBackend, SkipReason, SystemBackend,
};
use crate::journal::{new_op_id, Journal, JournalOp, JournalPhase, JournalRecord};
use crate::recycle::{fits_in_bin, BinSpace};
use crate::safety::{
    classify_entry, classify_raw, exists_no_follow, file_attributes, file_stamp,
    has_ignored_component, hash_file, is_directory_attrs, is_hidden_or_system_attrs,
    is_reparse_attrs, key_is_same_or_inside, lexical_absolute, norm_key, probe_locked,
    resolve_entry_path, resolve_path, ProtectedRoots,
};

/// Seconds in one day.
pub const SECONDS_PER_DAY: i64 = 86_400;

/// Minimum time between two scheduled cleanup runs (weekly).
pub const CLEANUP_INTERVAL_SECS: i64 = 7 * SECONDS_PER_DAY;

/// Upper bound on remembered first-seen records. When the table is full the
/// oldest records are kept; a forgotten file is simply treated as newly seen
/// again, which only delays its eligibility.
pub const MAX_SEEN_ENTRIES: usize = 20_000;

const FINGERPRINT_DOMAIN: &[u8] = b"sorta-cleanup-settings-v1\n";

// ---------------------------------------------------------------------------
// Time helpers
// ---------------------------------------------------------------------------

/// Convert a `SystemTime` to whole Unix seconds. Times before the Unix epoch
/// are treated as unknown (`None`) so they can never make a file look old.
fn unix_from_system_time(time: SystemTime) -> Option<i64> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

/// The cleanup age reference: the latest of the file's created time, its
/// modified time and the first time Sorta saw it. Unknown timestamps are
/// ignored; `first_seen` is always known.
fn last_activity_unix(created: Option<i64>, modified: Option<i64>, first_seen: i64) -> i64 {
    let mut latest = first_seen;
    if let Some(value) = created {
        latest = latest.max(value);
    }
    if let Some(value) = modified {
        latest = latest.max(value);
    }
    latest
}

/// True when `now` is at least `days` full days after `last_activity`.
fn age_reached(now: i64, last_activity: i64, days: u32) -> bool {
    let threshold = i64::from(days).saturating_mul(SECONDS_PER_DAY);
    now.saturating_sub(last_activity) >= threshold
}

/// Resolved, case-folded comparison key for a cleanup folder. Falls back to
/// the plain key for relative paths (`crate::safety::resolve_path` fails only
/// for relative input).
fn folder_key(path: &Path) -> String {
    match resolve_path(path) {
        Ok(resolved) => norm_key(&resolved),
        Err(_) => norm_key(path),
    }
}

// ---------------------------------------------------------------------------
// Settings fingerprint (preview + confirmation)
// ---------------------------------------------------------------------------

/// Stable fingerprint of the cleanup settings that require a fresh preview
/// and confirmation when they change: the effective age threshold
/// ([`AppConfig::effective_cleanup_days`]) and the set of cleanup folders
/// (resolved, case-folded, de-duplicated and order-independent).
pub fn settings_fingerprint(config: &AppConfig) -> String {
    let mut folders: Vec<String> = config
        .cleanup_folders
        .iter()
        .map(|folder| folder_key(folder))
        .collect();
    folders.sort();
    folders.dedup();

    let mut hasher = blake3::Hasher::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update(config.effective_cleanup_days().to_string().as_bytes());
    hasher.update(b"\n");
    for folder in &folders {
        hasher.update(folder.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

// ---------------------------------------------------------------------------
// Preview / run report types
// ---------------------------------------------------------------------------

/// Why a configured cleanup folder was refused. Nothing inside a refused
/// folder is ever examined or touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderRefusal {
    /// The configured path is not absolute.
    Relative,
    /// The folder does not exist (any more).
    Missing,
    /// The path exists but is not a folder.
    NotAFolder,
    /// Drive root, profile root, Windows, Program Files, ProgramData, AppData
    /// or another protected tree.
    Protected,
    /// The folder itself is a symlink/junction (reparse point).
    ReparsePoint,
    /// The folder has the hidden or system attribute.
    HiddenOrSystem,
    /// The folder is (inside) `.git`, `node_modules` or `target`.
    IgnoredFolder,
    /// The folder could not be inspected or listed.
    Unreadable,
}

impl FolderRefusal {
    /// Short human-readable explanation.
    pub fn label(self) -> &'static str {
        match self {
            FolderRefusal::Relative => "cleanup folders must be absolute paths",
            FolderRefusal::Missing => "the folder does not exist",
            FolderRefusal::NotAFolder => "the path is not a folder",
            FolderRefusal::Protected => "the folder is inside a protected location",
            FolderRefusal::ReparsePoint => "the folder is a link or junction (reparse point)",
            FolderRefusal::HiddenOrSystem => "the folder is hidden or a system folder",
            FolderRefusal::IgnoredFolder => {
                "the folder is inside an ignored folder (.git, node_modules or target)"
            }
            FolderRefusal::Unreadable => "the folder could not be read",
        }
    }
}

/// A configured cleanup folder that cleanup refused, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedFolder {
    /// The folder path as configured.
    pub path: PathBuf,
    /// Machine-checkable kind of refusal.
    pub reason: FolderRefusal,
    /// Human-readable explanation shown in the preview.
    pub detail: String,
}

/// Why a file in a cleanup folder is left alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupSkipReason {
    /// Rejected by the shared entry policy (hidden, system, link, partial
    /// download, shortcut, placeholder, system-managed file).
    Entry(SkipReason),
    /// Open in another app or not renamable.
    Locked,
    /// The fail-closed Recycle Bin pre-check refused this path. The file was
    /// left in place.
    RecycleUnavailable(String),
    /// The file could not be read or inspected.
    Unreadable,
    /// The file changed while cleanup was checking it, so it was dropped and
    /// will be considered again on the next run.
    Changed,
}

impl CleanupSkipReason {
    /// Human-readable explanation (includes the Recycle Bin's own reason when
    /// that is why the file was skipped).
    pub fn message(&self) -> String {
        match self {
            CleanupSkipReason::Entry(reason) => reason.message().to_string(),
            CleanupSkipReason::Locked => SkipReason::Locked.message().to_string(),
            CleanupSkipReason::RecycleUnavailable(detail) => {
                format!("{}: {detail}", SkipReason::RecycleUnavailable.message())
            }
            CleanupSkipReason::Unreadable => SkipReason::Unreadable.message().to_string(),
            CleanupSkipReason::Changed => {
                "the file changed while cleanup was checking it; left in place for the next run"
                    .to_string()
            }
        }
    }
}

impl fmt::Display for CleanupSkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// One file that cleanup would send to the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupItem {
    /// Resolved path of the file.
    pub path: PathBuf,
    /// Size in bytes when the preview was generated.
    pub size: u64,
    /// The latest of created time, modified time and first seen (Unix seconds).
    pub last_activity_unix: i64,
    /// First time Sorta saw this file (Unix seconds).
    pub first_seen_unix: i64,
}

/// A file that was left alone, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupSkip {
    pub path: PathBuf,
    pub reason: CleanupSkipReason,
}

/// Result of [`Cleaner::preview`]. Previewing never moves, recycles or
/// deletes a user file; it only reads metadata, probes the Recycle Bin
/// capability and records first-seen times for newly discovered files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupPreview {
    /// The `now` the preview was generated with.
    pub generated_unix: i64,
    /// Effective age threshold in days that was applied.
    pub days: u32,
    /// Fingerprint of the cleanup settings this preview applies to; pass the
    /// preview to [`Cleaner::confirm`] to confirm exactly these settings.
    pub fingerprint: String,
    /// Cleanup folders that were scanned.
    pub folders: Vec<PathBuf>,
    /// Configured cleanup folders that were refused.
    pub refused_folders: Vec<RefusedFolder>,
    /// Regular files examined in the scanned folders.
    pub examined_files: usize,
    /// Files that are old enough and passed every check (including the
    /// drive's Recycle Bin capacity), in scan order.
    pub items: Vec<CleanupItem>,
    /// Files that are left alone (entry policy, locked, Recycle Bin
    /// unavailable or too full, unreadable).
    pub skipped: Vec<CleanupSkip>,
    /// Sum of `items[i].size`, saturating.
    pub total_bytes: u64,
    /// Recycle Bin space per drive, in the order the drives were first seen:
    /// the configured limit, the bytes this user's Recycle Bin already held
    /// when the preview measured it, and the bytes this preview plans to add
    /// (`used_bytes + planned_bytes <= capacity_bytes` always holds). A drive
    /// whose usage could not be read has no entry; its files are listed in
    /// `skipped` with the reason instead.
    pub bin_space: Vec<BinSpace>,
}

/// A file cleanup could not hand to the Recycle Bin for an unexpected reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanupFailure {
    pub path: PathBuf,
    /// `"journal"` (could not persist the write-ahead record; nothing was
    /// touched) or `"recycle"` (the recycle call failed yet the file is gone
    /// from its path; flagged for review).
    pub stage: &'static str,
    pub message: String,
}

/// One file that cleanup sent to the Recycle Bin during this run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecycledFile {
    pub path: PathBuf,
    pub size: u64,
    pub blake3: String,
}

/// Why a cleanup run did nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupBlockReason {
    /// EULA not accepted, safe mode, or paused (see [`gate_reason`]).
    Gate(SkipReason),
    /// Weekly cleanup is turned off (`run_if_due` only).
    Disabled,
    /// The last completed cleanup was less than seven days ago.
    NotDue,
    /// No cleanup folders are configured.
    NoFolders,
    /// The current cleanup settings have never been previewed and confirmed,
    /// or they changed since the last confirmation.
    NeedsPreviewAndConfirmation,
}

impl CleanupBlockReason {
    /// Short human-readable explanation.
    pub fn message(&self) -> &'static str {
        match self {
            CleanupBlockReason::Gate(reason) => reason.message(),
            CleanupBlockReason::Disabled => "weekly cleanup is turned off",
            CleanupBlockReason::NotDue => "cleanup already ran within the last 7 days",
            CleanupBlockReason::NoFolders => "no cleanup folders are configured",
            CleanupBlockReason::NeedsPreviewAndConfirmation => {
                "cleanup must be previewed and confirmed first, and its settings have not changed since"
            }
        }
    }
}

impl fmt::Display for CleanupBlockReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// Result of [`Cleaner::run`] / [`Cleaner::run_if_due`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CleanupRun {
    /// Set when the run was blocked and nothing was attempted.
    pub blocked: Option<CleanupBlockReason>,
    /// Cleanup folders that were scanned.
    pub folders: Vec<PathBuf>,
    /// Configured cleanup folders that were refused.
    pub refused_folders: Vec<RefusedFolder>,
    /// Files that were old enough when the run started.
    pub eligible: usize,
    /// Files sent to the Recycle Bin by this run.
    pub recycled: Vec<RecycledFile>,
    /// Files left alone (entry policy, locked, Recycle Bin unavailable,
    /// changed while checking).
    pub skipped: Vec<CleanupSkip>,
    /// Unexpected failures (see [`CleanupFailure::stage`]).
    pub failed: Vec<CleanupFailure>,
    /// Total bytes sent to the Recycle Bin by this run.
    pub bytes: u64,
}

impl CleanupRun {
    fn blocked(reason: CleanupBlockReason) -> Self {
        Self {
            blocked: Some(reason),
            ..Self::default()
        }
    }

    /// True when the run executed (it was not blocked). A run that found
    /// nothing to clean still executed and updates the last-run timestamp.
    pub fn executed(&self) -> bool {
        self.blocked.is_none()
    }
}

/// Error returned by [`Cleaner::preview`] and [`Cleaner::confirm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupError {
    /// The Terms of Use have not been accepted yet.
    EulaNotAccepted,
    /// The cleanup settings changed after the preview was generated; the
    /// user must preview the current settings again.
    PreviewOutOfDate,
}

impl fmt::Display for CleanupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CleanupError::EulaNotAccepted => {
                f.write_str("the Terms of Use have not been accepted yet")
            }
            CleanupError::PreviewOutOfDate => f.write_str(
                "the cleanup settings changed after this preview; preview cleanup again before confirming",
            ),
        }
    }
}

impl std::error::Error for CleanupError {}

// ---------------------------------------------------------------------------
// Per-run Recycle Bin capacity budget
// ---------------------------------------------------------------------------

/// Recycle Bin space accounting for one preview or one run.
///
/// The first time a drive is seen, the measured space returned by the
/// backend ([`BinSpace`]: limit and current usage) is recorded as that
/// drive's baseline. Every file the preview or run accepts adds its size to
/// `planned_bytes`, and a file is accepted only when
/// `used_bytes + planned_bytes + size` does not exceed `capacity_bytes`.
/// The baseline is not refreshed during a preview or run: bytes this run
/// recycles itself are counted through `planned_bytes` instead, so the
/// accounting is right even for a backend whose reported usage does not yet
/// include them. Reserved bytes are not released if the recycle call later
/// fails, which can only make the accounting more cautious.
#[derive(Debug, Clone, Default)]
struct BinBudget {
    /// One entry per drive, in the order the drives were first seen.
    volumes: Vec<BinSpace>,
}

impl BinBudget {
    fn new() -> Self {
        Self {
            volumes: Vec::new(),
        }
    }

    /// Account for `size` more bytes on the drive described by `space`.
    /// On success the size is added to that drive's `planned_bytes`; on
    /// failure nothing changes and a human-readable reason is returned.
    fn try_reserve(&mut self, space: &BinSpace, size: u64) -> Result<(), String> {
        let index = match self
            .volumes
            .iter()
            .position(|seen| seen.volume == space.volume)
        {
            Some(index) => index,
            None => {
                self.volumes.push(BinSpace {
                    planned_bytes: 0,
                    ..space.clone()
                });
                self.volumes.len() - 1
            }
        };
        let volume = &mut self.volumes[index];
        if !fits_in_bin(volume.used_bytes, volume.planned_bytes, size, volume.capacity_bytes) {
            return Err(bin_capacity_problem(volume, size));
        }
        volume.planned_bytes = volume.planned_bytes.saturating_add(size);
        Ok(())
    }

    /// The recorded space per drive, in the order the drives were first seen.
    fn spaces(&self) -> Vec<BinSpace> {
        self.volumes.clone()
    }
}

/// Why a `size`-byte file does not fit into the drive's remaining budget.
fn bin_capacity_problem(space: &BinSpace, size: u64) -> String {
    // `C:\` and `C:` both name drive C: in the message; a mounted volume
    // folder such as `C:\Mount\Vol\` keeps its full path.
    let drive = space.volume.trim_end_matches('\\').trim_end_matches(':');
    format!(
        "the file is {size} bytes and would not fit in the Recycle Bin for drive {drive}: {} bytes are already in the Recycle Bin, this cleanup already plans {} bytes, and the limit is {} bytes; recycling it would make Windows purge older Recycle Bin items",
        space.used_bytes, space.planned_bytes, space.capacity_bytes
    )
}

// ---------------------------------------------------------------------------
// Cleaner
// ---------------------------------------------------------------------------

/// Cleanup engine. See the module documentation for the safety model.
pub struct Cleaner {
    journal: Journal,
    backend: Box<dyn FileBackend>,
    protected: ProtectedRoots,
}

impl Cleaner {
    /// Production cleaner: real Windows backend (the same
    /// [`SystemBackend`] / Recycle Bin pre-check the engine uses), real
    /// protected folders.
    pub fn new(journal_dir: &Path) -> Self {
        Self {
            journal: Journal::new(journal_dir),
            backend: Box::new(SystemBackend),
            protected: ProtectedRoots::system(),
        }
    }

    /// Cleaner with injected parts (tests, future custom backends).
    pub fn with_parts(
        journal: Journal,
        backend: Box<dyn FileBackend>,
        protected: ProtectedRoots,
    ) -> Self {
        Self {
            journal,
            backend,
            protected,
        }
    }

    /// The journal used for write-ahead cleanup records.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Protected folders refused as cleanup folders.
    pub fn protected(&self) -> &ProtectedRoots {
        &self.protected
    }

    /// True when the current cleanup settings (effective age threshold and
    /// cleanup folders) were previewed and confirmed by the user.
    pub fn is_confirmed(state: &AppState) -> bool {
        match state.config.cleanup_confirmed_fingerprint.as_deref() {
            Some(saved) => saved == settings_fingerprint(&state.config).as_str(),
            None => false,
        }
    }

    /// True when the scheduled weekly cleanup should run now: cleanup is
    /// enabled, at least one cleanup folder is configured, the current
    /// settings are previewed and confirmed, and no completed run happened in
    /// the last seven days.
    pub fn is_due(state: &AppState, now: i64) -> bool {
        if !state.config.cleanup_enabled
            || state.config.cleanup_folders.is_empty()
            || !Self::is_confirmed(state)
        {
            return false;
        }
        match state.config.last_cleanup_unix {
            Some(last) => now.saturating_sub(last) >= CLEANUP_INTERVAL_SECS,
            None => true,
        }
    }

    /// Build a preview of what cleanup would send to the Recycle Bin for the
    /// current cleanup settings.
    ///
    /// Read-only for user files: nothing is moved, recycled or deleted. The
    /// only state change is recording `first_seen = now` for files in the
    /// cleanup folders that Sorta has not seen before, pruning records that
    /// are no longer inside a configured cleanup folder, and capping the
    /// table at [`MAX_SEEN_ENTRIES`].
    ///
    /// Each candidate is also checked against the drive's whole Recycle Bin
    /// capacity: the usage measured in the current user's Recycle Bin on that
    /// drive plus the bytes this preview already plans to add must leave room
    /// for the file. A file that would not fit, or whose drive's bin usage
    /// cannot be read, is listed in `skipped` and left where it is; the
    /// per-drive figures for the files that do fit are in
    /// [`CleanupPreview::bin_space`].
    ///
    /// Requires accepted terms; works while paused or in safe mode because it
    /// does not touch user files.
    pub fn preview(&self, state: &mut AppState, now: i64) -> Result<CleanupPreview, CleanupError> {
        if !state.config.eula_accepted() {
            return Err(CleanupError::EulaNotAccepted);
        }
        Ok(self.scan(state, now))
    }

    /// Confirm a preview: remembers the fingerprint of the cleanup settings
    /// that `preview` was generated for. Fails with
    /// [`CleanupError::PreviewOutOfDate`] when the cleanup folders or the age
    /// threshold changed after that preview, so a stale preview can never
    /// authorise cleanup of different settings.
    pub fn confirm(
        &self,
        state: &mut AppState,
        preview: &CleanupPreview,
    ) -> Result<(), CleanupError> {
        if !state.config.eula_accepted() {
            return Err(CleanupError::EulaNotAccepted);
        }
        let current = settings_fingerprint(&state.config);
        if preview.fingerprint != current {
            return Err(CleanupError::PreviewOutOfDate);
        }
        state.config.cleanup_confirmed_fingerprint = Some(current);
        Ok(())
    }

    /// Scheduled weekly entry point. Runs cleanup only when weekly cleanup is
    /// enabled, the last completed run is at least seven days ago, and every
    /// guard of [`Cleaner::run`] passes; otherwise returns a blocked
    /// [`CleanupRun`] explaining why.
    pub fn run_if_due(&self, state: &mut AppState, now: i64) -> CleanupRun {
        if !state.config.cleanup_enabled {
            return CleanupRun::blocked(CleanupBlockReason::Disabled);
        }
        if let Some(last) = state.config.last_cleanup_unix {
            if now.saturating_sub(last) < CLEANUP_INTERVAL_SECS {
                return CleanupRun::blocked(CleanupBlockReason::NotDue);
            }
        }
        self.run(state, now)
    }

    /// Run cleanup now (scheduled or manual "Run Cleanup Now").
    ///
    /// Blocked when a file-operation gate is active (EULA, safe mode, pause),
    /// when no cleanup folders are configured, or when the current cleanup
    /// settings have not been previewed and confirmed. Does not require
    /// `cleanup_enabled`, so a manual run works once the settings are
    /// confirmed.
    ///
    /// Each eligible file is re-checked (entry policy, lock, age, Recycle Bin
    /// pre-check), hashed, journaled as `Planned`, handed to
    /// [`FileBackend::recycle_file`], and only then recorded in the activity
    /// log and monthly statistics. A completed run stores `last_cleanup_unix`.
    ///
    /// Capacity is re-checked for every file against the drive's Recycle Bin
    /// as it is right before this file is touched: the usage measured when
    /// the drive is first seen during the run, plus the bytes this run has
    /// already handed to the bin (or reserved for it), plus this file. A file
    /// that would not fit is skipped, left in place and reported as a
    /// conflict, exactly like any other Recycle Bin refusal.
    pub fn run(&self, state: &mut AppState, now: i64) -> CleanupRun {
        if let Some(reason) = gate_reason(state) {
            return CleanupRun::blocked(CleanupBlockReason::Gate(reason));
        }
        if state.config.cleanup_folders.is_empty() {
            return CleanupRun::blocked(CleanupBlockReason::NoFolders);
        }
        if !Self::is_confirmed(state) {
            return CleanupRun::blocked(CleanupBlockReason::NeedsPreviewAndConfirmation);
        }

        // Rescan with the same rules as the preview: the run must stand on its
        // own even when the preview was generated days ago.
        let preview = self.scan(state, now);
        let mut run = CleanupRun {
            blocked: None,
            folders: preview.folders.clone(),
            refused_folders: preview.refused_folders.clone(),
            eligible: preview.items.len(),
            recycled: Vec::new(),
            skipped: preview.skipped.clone(),
            failed: Vec::new(),
            bytes: 0,
        };

        let mut seen_index: HashMap<String, i64> = HashMap::with_capacity(state.agent.first_seen.len());
        for seen in &state.agent.first_seen {
            seen_index
                .entry(norm_key(&seen.path))
                .or_insert(seen.first_seen_unix);
        }
        let days = preview.days;
        let mut recycled_keys: HashSet<String> = HashSet::new();
        // Whole-drive Recycle Bin capacity for the recycle loop: the measured
        // usage of each drive as seen during this run, plus what this run has
        // already recycled (or reserved for a recycle attempt).
        let mut run_budget = BinBudget::new();

        for item in &preview.items {
            let key = norm_key(&item.path);
            let first_seen = seen_index.get(&key).copied().unwrap_or(item.first_seen_unix);
            let skip = |run: &mut CleanupRun, reason: CleanupSkipReason| {
                run.skipped.push(CleanupSkip {
                    path: item.path.clone(),
                    reason,
                });
            };

            // Re-check the entry policy right before touching the file.
            match classify_entry(&item.path) {
                Ok(None) => {}
                Ok(Some(problem)) => {
                    skip(&mut run, CleanupSkipReason::Entry(skip_from_problem(problem)));
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    skip(&mut run, CleanupSkipReason::Unreadable);
                    continue;
                }
            }

            // Lock probe: a file another app holds open is left alone.
            match probe_locked(&item.path) {
                Ok(false) => {}
                Ok(true) => {
                    skip(&mut run, CleanupSkipReason::Locked);
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    skip(&mut run, CleanupSkipReason::Unreadable);
                    continue;
                }
            }

            // Same fail-closed Recycle Bin pre-check as the engine (including
            // the bin's current usage and this file against the limit).
            // Refused: skip, record why, surface a calm conflict, touch nothing.
            let space = match self.backend.check_recycle(&item.path) {
                Ok(space) => space,
                Err(refusal) => {
                    let note = format!(
                        "the Recycle Bin cannot be used ({}); the file was left in place",
                        refusal.message
                    );
                    state.ui.conflict = Some(Conflict {
                        message: format!("{}: {note}", item.path.display()),
                        unix: now,
                    });
                    skip(&mut run, CleanupSkipReason::RecycleUnavailable(refusal.message));
                    continue;
                }
            };

            // Re-check size and age now that we are about to act.
            let Ok(stamp) = file_stamp(&item.path) else {
                skip(&mut run, CleanupSkipReason::Unreadable);
                continue;
            };
            let created = fs::metadata(&item.path)
                .ok()
                .and_then(|meta| meta.created().ok())
                .and_then(unix_from_system_time);
            let modified = stamp.modified.and_then(unix_from_system_time);
            let last_activity = last_activity_unix(created, modified, first_seen);
            if stamp.size != item.size || !age_reached(now, last_activity, days) {
                skip(&mut run, CleanupSkipReason::Changed);
                continue;
            }

            // Whole-drive capacity: the measured usage of this drive plus what
            // this run has already recycled (or reserved) must leave room for
            // this file, otherwise Windows would purge older Recycle Bin
            // items. Refused: skip, leave in place, surface a calm conflict.
            if let Err(problem) = run_budget.try_reserve(&space, stamp.size) {
                let note = format!("{problem}; the file was left in place");
                state.ui.conflict = Some(Conflict {
                    message: format!("{}: {note}", item.path.display()),
                    unix: now,
                });
                skip(&mut run, CleanupSkipReason::RecycleUnavailable(problem));
                continue;
            }

            // Fingerprint the content for the journal and the log.
            let hash = match hash_file(&item.path) {
                Ok(hash) => hash,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    skip(&mut run, CleanupSkipReason::Unreadable);
                    continue;
                }
            };
            match file_stamp(&item.path) {
                Ok(after) if after == stamp => {}
                Ok(_) => {
                    skip(&mut run, CleanupSkipReason::Changed);
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => {
                    skip(&mut run, CleanupSkipReason::Unreadable);
                    continue;
                }
            }

            // Write-ahead: nothing is handed to the Recycle Bin before the
            // Planned record is flushed to disk.
            let mut planned = JournalRecord::planned(
                new_op_id(),
                JournalOp::CleanupRecycle,
                item.path.clone(),
            );
            planned.size = stamp.size;
            planned.blake3 = Some(hash.clone());
            if let Err(err) = self.journal.append(&planned) {
                run.failed.push(CleanupFailure {
                    path: item.path.clone(),
                    stage: "journal",
                    message: err.to_string(),
                });
                continue;
            }

            match self.backend.recycle_file(&item.path) {
                Ok(()) => {
                    // A failed completion append is repaired by recovery
                    // (`Engine::recover` -> `ensure_cleanup_logged`).
                    let _ = self.journal.append(
                        &planned.advance(JournalPhase::Completed, None),
                    );
                    state.agent.push_log(LogEntry {
                        unix: now,
                        kind: LogKind::Cleanup,
                        from: Some(item.path.clone()),
                        to: None,
                        undoable: false,
                        size: Some(stamp.size),
                        blake3: Some(hash.clone()),
                    });
                    state.agent.stats.add_cleaned_bytes(now, stamp.size);
                    run.bytes = run.bytes.saturating_add(stamp.size);
                    run.recycled.push(RecycledFile {
                        path: item.path.clone(),
                        size: stamp.size,
                        blake3: hash,
                    });
                    recycled_keys.insert(key);
                }
                Err(failure) => {
                    if exists_no_follow(&item.path) {
                        let note = format!(
                            "Recycle Bin unavailable: {}; file left in place",
                            failure.message
                        );
                        let _ = self
                            .journal
                            .append(&planned.advance(JournalPhase::Aborted, Some(note.clone())));
                        state.ui.conflict = Some(Conflict {
                            message: format!("{}: {note}", item.path.display()),
                            unix: now,
                        });
                        skip(&mut run, CleanupSkipReason::RecycleUnavailable(failure.message));
                    } else {
                        // The backend reported a failure yet the file is gone.
                        // Without knowing where it went, stop and flag it.
                        let note = format!(
                            "Recycle Bin unavailable ({}), but the file is no longer at its original path",
                            failure.message
                        );
                        let _ = self
                            .journal
                            .append(&planned.advance(JournalPhase::NeedsAttention, Some(note)));
                        run.failed.push(CleanupFailure {
                            path: item.path.clone(),
                            stage: "recycle",
                            message: failure.message,
                        });
                    }
                }
            }
        }

        // Recycled files must not keep an old first-seen time: a new file that
        // reuses the same name has to be seen and aged again from scratch.
        if !recycled_keys.is_empty() {
            state
                .agent
                .first_seen
                .retain(|seen| !recycled_keys.contains(&norm_key(&seen.path)));
        }
        state.config.last_cleanup_unix = Some(now);
        run
    }

    /// Scan the cleanup folders and build a [`CleanupPreview`] at `now`.
    fn scan(&self, state: &mut AppState, now: i64) -> CleanupPreview {
        let mut scan = Scan::new(self, state, now);
        scan.run();
        scan.finish()
    }

    /// Validate a configured cleanup folder before anything inside it is read.
    fn check_folder(&self, raw: &Path) -> Result<PathBuf, RefusedFolder> {
        let refuse = |reason: FolderRefusal, detail: String| RefusedFolder {
            path: raw.to_path_buf(),
            reason,
            detail,
        };
        let lexical = lexical_absolute(raw).map_err(|_| {
            refuse(
                FolderRefusal::Relative,
                FolderRefusal::Relative.label().to_string(),
            )
        })?;
        if let Some(kind) = self.protected.check(&lexical) {
            return Err(refuse(
                FolderRefusal::Protected,
                format!("{} ({})", FolderRefusal::Protected.label(), kind.label()),
            ));
        }
        if has_ignored_component(&lexical) {
            return Err(refuse(
                FolderRefusal::IgnoredFolder,
                FolderRefusal::IgnoredFolder.label().to_string(),
            ));
        }
        let attrs = match file_attributes(&lexical) {
            Ok(attrs) => attrs,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(refuse(
                    FolderRefusal::Missing,
                    FolderRefusal::Missing.label().to_string(),
                ));
            }
            Err(err) => {
                return Err(refuse(
                    FolderRefusal::Unreadable,
                    format!("{}: {err}", FolderRefusal::Unreadable.label()),
                ));
            }
        };
        if is_reparse_attrs(attrs) {
            return Err(refuse(
                FolderRefusal::ReparsePoint,
                FolderRefusal::ReparsePoint.label().to_string(),
            ));
        }
        if !is_directory_attrs(attrs) {
            return Err(refuse(
                FolderRefusal::NotAFolder,
                FolderRefusal::NotAFolder.label().to_string(),
            ));
        }
        if is_hidden_or_system_attrs(attrs) {
            return Err(refuse(
                FolderRefusal::HiddenOrSystem,
                FolderRefusal::HiddenOrSystem.label().to_string(),
            ));
        }
        let resolved = resolve_path(&lexical).map_err(|err| {
            refuse(
                FolderRefusal::Unreadable,
                format!("{}: {err}", FolderRefusal::Unreadable.label()),
            )
        })?;
        // Re-check the resolved path: a parent junction could point at a
        // protected or ignored tree even though the configured path looked
        // harmless.
        if let Some(kind) = self.protected.check(&resolved) {
            return Err(refuse(
                FolderRefusal::Protected,
                format!("{} ({})", FolderRefusal::Protected.label(), kind.label()),
            ));
        }
        if has_ignored_component(&resolved) {
            return Err(refuse(
                FolderRefusal::IgnoredFolder,
                FolderRefusal::IgnoredFolder.label().to_string(),
            ));
        }
        Ok(resolved)
    }
}

/// Read the direct entries of `dir`, sorted by name (case-insensitive, then
/// ordinal) so previews are deterministic. Never descends into subfolders.
fn read_sorted_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut items: Vec<(OsString, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dir)?.flatten() {
        items.push((entry.file_name(), entry.path()));
    }
    items.sort_by(|a, b| {
        let left = a.0.to_string_lossy().to_lowercase();
        let right = b.0.to_string_lossy().to_lowercase();
        left.cmp(&right).then_with(|| a.0.cmp(&b.0))
    });
    Ok(items.into_iter().map(|(_, path)| path).collect())
}

// ---------------------------------------------------------------------------
// Scan (shared by preview and run)
// ---------------------------------------------------------------------------

/// One scan pass: walks the cleanup folders, records first-seen times and
/// fills a [`CleanupPreview`].
struct Scan<'a> {
    cleaner: &'a Cleaner,
    state: &'a mut AppState,
    now: i64,
    days: u32,
    /// Key -> position in `state.agent.first_seen` for O(1) lookups.
    index: HashMap<String, usize>,
    /// Whole-drive Recycle Bin capacity for this scan: measured usage per
    /// drive plus what this scan already plans to add.
    budget: BinBudget,
    preview: CleanupPreview,
}

impl<'a> Scan<'a> {
    fn new(cleaner: &'a Cleaner, state: &'a mut AppState, now: i64) -> Self {
        let days = state.config.effective_cleanup_days();
        let fingerprint = settings_fingerprint(&state.config);
        let mut index = HashMap::with_capacity(state.agent.first_seen.len());
        for (position, seen) in state.agent.first_seen.iter().enumerate() {
            index.entry(norm_key(&seen.path)).or_insert(position);
        }
        Self {
            cleaner,
            state,
            now,
            days,
            index,
            budget: BinBudget::new(),
            preview: CleanupPreview {
                generated_unix: now,
                days,
                fingerprint,
                folders: Vec::new(),
                refused_folders: Vec::new(),
                examined_files: 0,
                items: Vec::new(),
                skipped: Vec::new(),
                total_bytes: 0,
                bin_space: Vec::new(),
            },
        }
    }

    fn run(&mut self) {
        let configured = self.state.config.cleanup_folders.clone();
        let mut scanned: HashSet<String> = HashSet::new();
        for raw in &configured {
            if !scanned.insert(folder_key(raw)) {
                // The same folder is listed twice; scan it once.
                continue;
            }
            let resolved = match self.cleaner.check_folder(raw) {
                Ok(path) => path,
                Err(refused) => {
                    self.preview.refused_folders.push(refused);
                    continue;
                }
            };
            let entries = match read_sorted_entries(&resolved) {
                Ok(entries) => entries,
                Err(err) => {
                    self.preview.refused_folders.push(RefusedFolder {
                        path: raw.clone(),
                        reason: FolderRefusal::Unreadable,
                        detail: format!("{}: {err}", FolderRefusal::Unreadable.label()),
                    });
                    continue;
                }
            };
            self.preview.folders.push(resolved);
            for path in entries {
                self.scan_entry(&path);
            }
        }
    }

    /// Consider one direct entry of a cleanup folder.
    fn scan_entry(&mut self, path: &Path) {
        let Some(file_name) = path.file_name().map(|name| name.to_string_lossy().into_owned())
        else {
            return;
        };
        let attrs = match file_attributes(path) {
            Ok(attrs) => attrs,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.preview.skipped.push(CleanupSkip {
                    path: path.to_path_buf(),
                    reason: CleanupSkipReason::Unreadable,
                });
                return;
            }
        };
        if is_directory_attrs(attrs) {
            // Cleanup is top level only: subfolders are never entered.
            return;
        }
        // Shared entry policy: hidden, system, reparse points, placeholders,
        // shortcuts, desktop.ini/thumbs.db, partial downloads.
        if let Some(problem) = classify_raw(attrs, &file_name) {
            self.preview.skipped.push(CleanupSkip {
                path: path.to_path_buf(),
                reason: CleanupSkipReason::Entry(skip_from_problem(problem)),
            });
            return;
        }
        let resolved = match resolve_entry_path(path) {
            Ok(resolved) => resolved,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.preview.skipped.push(CleanupSkip {
                    path: path.to_path_buf(),
                    reason: CleanupSkipReason::Unreadable,
                });
                return;
            }
        };
        let meta = match fs::metadata(&resolved) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.preview.skipped.push(CleanupSkip {
                    path: resolved,
                    reason: CleanupSkipReason::Unreadable,
                });
                return;
            }
        };
        self.preview.examined_files += 1;

        // First time Sorta saw this file: remember it, or use the recorded time.
        let key = norm_key(&resolved);
        let first_seen = match self.index.get(&key).copied() {
            Some(position) => self.state.agent.first_seen[position].first_seen_unix,
            None => {
                let position = self.state.agent.first_seen.len();
                self.state.agent.first_seen.push(SeenFile {
                    path: resolved.clone(),
                    first_seen_unix: self.now,
                });
                self.index.insert(key, position);
                self.now
            }
        };

        let created = meta.created().ok().and_then(unix_from_system_time);
        let modified = meta.modified().ok().and_then(unix_from_system_time);
        let last_activity = last_activity_unix(created, modified, first_seen);
        if !age_reached(self.now, last_activity, self.days) {
            // Too recent: not old enough to clean. Not listed as a skip.
            return;
        }

        match probe_locked(&resolved) {
            Ok(false) => {}
            Ok(true) => {
                self.preview.skipped.push(CleanupSkip {
                    path: resolved,
                    reason: CleanupSkipReason::Locked,
                });
                return;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                self.preview.skipped.push(CleanupSkip {
                    path: resolved,
                    reason: CleanupSkipReason::Unreadable,
                });
                return;
            }
        }

        // The same fail-closed Recycle Bin pre-check the engine runs,
        // including the drive's current Recycle Bin usage: files that cannot
        // be recycled are never listed as cleanup candidates.
        let space = match self.cleaner.backend.check_recycle(&resolved) {
            Ok(space) => space,
            Err(refusal) => {
                self.preview.skipped.push(CleanupSkip {
                    path: resolved,
                    reason: CleanupSkipReason::RecycleUnavailable(refusal.message),
                });
                return;
            }
        };

        // Whole-drive capacity: what is already in the drive's Recycle Bin
        // plus what this cleanup already plans to add must leave room for
        // this file; otherwise Windows would purge older bin items.
        if let Err(problem) = self.budget.try_reserve(&space, meta.len()) {
            self.preview.skipped.push(CleanupSkip {
                path: resolved,
                reason: CleanupSkipReason::RecycleUnavailable(problem),
            });
            return;
        }

        self.preview.total_bytes = self.preview.total_bytes.saturating_add(meta.len());
        self.preview.items.push(CleanupItem {
            path: resolved,
            size: meta.len(),
            last_activity_unix: last_activity,
            first_seen_unix: first_seen,
        });
    }

    /// Prune first-seen records that are no longer inside any configured
    /// cleanup folder, cap the table, and return the preview.
    fn finish(self) -> CleanupPreview {
        let root_keys: Vec<String> = self
            .state
            .config
            .cleanup_folders
            .iter()
            .map(|folder| folder_key(folder))
            .collect();
        self.state.agent.first_seen.retain(|seen| {
            let key = norm_key(&seen.path);
            root_keys
                .iter()
                .any(|root| key_is_same_or_inside(&key, root))
        });
        if self.state.agent.first_seen.len() > MAX_SEEN_ENTRIES {
            // Keep the oldest records: they are the ones closest to eligibility.
            self.state.agent.first_seen.sort_by(|a, b| {
                a.first_seen_unix
                    .cmp(&b.first_seen_unix)
                    .then_with(|| a.path.cmp(&b.path))
            });
            self.state.agent.first_seen.truncate(MAX_SEEN_ENTRIES);
        }
        let mut preview = self.preview;
        preview.bin_space = self.budget.spaces();
        preview
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn last_activity_is_the_latest_of_created_modified_and_first_seen() {
        // first seen is the latest -> it controls eligibility
        assert_eq!(last_activity_unix(Some(100), Some(200), 300), 300);
        // modified is the latest (file edited after Sorta first saw it)
        assert_eq!(last_activity_unix(Some(100), Some(500), 300), 500);
        // created is the latest
        assert_eq!(last_activity_unix(Some(900), Some(500), 300), 900);
        // unknown timestamps are ignored
        assert_eq!(last_activity_unix(None, None, 300), 300);
        assert_eq!(last_activity_unix(None, Some(400), 300), 400);
        assert_eq!(last_activity_unix(Some(250), None, 300), 300);
    }

    #[test]
    fn age_threshold_is_inclusive_and_measured_in_full_days() {
        let day = SECONDS_PER_DAY;
        assert!(!age_reached(1_000, 1_000, 7));
        assert!(!age_reached(1_000 + 7 * day - 1, 1_000, 7));
        assert!(age_reached(1_000 + 7 * day, 1_000, 7));
        assert!(age_reached(1_000 + 30 * day + 5, 1_000, 30));
        // A timestamp in the future (clock skew) is never old enough.
        assert!(!age_reached(1_000, 2_000, 7));
        // Extreme values neither overflow nor panic. The saturated difference
        // between the largest and smallest `i64` is astronomically large, so
        // that file is old enough; the reverse (future timestamp) is not.
        assert!(age_reached(i64::MAX, i64::MIN, 3650));
        assert!(!age_reached(i64::MIN, i64::MAX, 7));
        assert!(!age_reached(i64::MAX, i64::MAX - 3650 * day + 1, 3650));
        assert!(age_reached(i64::MAX, i64::MAX - 3650 * day, 3650));
    }

    #[test]
    fn system_time_before_the_epoch_is_unknown() {
        let before = UNIX_EPOCH - Duration::from_secs(10);
        assert_eq!(unix_from_system_time(before), None);
        assert_eq!(
            unix_from_system_time(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            Some(1_700_000_000)
        );
    }

    #[test]
    fn fingerprint_depends_on_effective_days_and_folder_set() {
        let a = AppConfig {
            cleanup_folders: vec![
                PathBuf::from(r"C:\SortaTest\Old"),
                PathBuf::from(r"C:\SortaTest\Temp"),
            ],
            ..AppConfig::default()
        };
        let base = settings_fingerprint(&a);

        // Order of folders does not matter.
        let mut b = a.clone();
        b.cleanup_folders.reverse();
        assert_eq!(base, settings_fingerprint(&b));

        // Case and trailing separator do not matter.
        let mut c = a.clone();
        c.cleanup_folders = vec![
            PathBuf::from(r"c:\sortatest\old\"),
            PathBuf::from(r"C:\SORTATEST\TEMP"),
        ];
        assert_eq!(base, settings_fingerprint(&c));

        // Duplicate entries do not matter.
        let mut d = a.clone();
        d.cleanup_folders.push(PathBuf::from(r"C:\SortaTest\Old"));
        assert_eq!(base, settings_fingerprint(&d));

        // Adding or removing a folder changes the fingerprint.
        let mut e = a.clone();
        e.cleanup_folders.pop();
        assert_ne!(base, settings_fingerprint(&e));
        let mut f = a.clone();
        f.cleanup_folders.push(PathBuf::from(r"C:\SortaTest\Other"));
        assert_ne!(base, settings_fingerprint(&f));

        // Changing the threshold changes the fingerprint.
        let mut g = a.clone();
        g.cleanup_after_days = 31;
        assert_ne!(base, settings_fingerprint(&g));

        // Values that clamp to the same effective threshold are equivalent
        // (1 -> 7, 99999 -> 3650).
        let h = AppConfig {
            cleanup_after_days: 7,
            ..AppConfig::default()
        };
        let i = AppConfig {
            cleanup_after_days: 1,
            ..AppConfig::default()
        };
        assert_eq!(settings_fingerprint(&h), settings_fingerprint(&i));
        let j = AppConfig {
            cleanup_after_days: 3650,
            ..AppConfig::default()
        };
        let k = AppConfig {
            cleanup_after_days: 99_999,
            ..AppConfig::default()
        };
        assert_eq!(settings_fingerprint(&j), settings_fingerprint(&k));

        // No folders at all still yields a stable fingerprint.
        assert_eq!(
            settings_fingerprint(&AppConfig::default()),
            settings_fingerprint(&AppConfig::default())
        );
    }

    #[test]
    fn cleanup_is_off_and_unconfirmed_by_default() {
        let state = AppState::default();
        assert!(!state.config.cleanup_enabled);
        assert!(state.config.cleanup_folders.is_empty());
        assert_eq!(state.config.effective_cleanup_days(), 30);
        assert!(state.config.cleanup_confirmed_fingerprint.is_none());
        assert!(!Cleaner::is_confirmed(&state));
        assert!(!Cleaner::is_due(&state, 1_900_000_000));
    }

    #[test]
    fn skip_reason_messages_include_the_recycle_bin_detail() {
        let reason = CleanupSkipReason::RecycleUnavailable("access is denied".to_string());
        let text = reason.message();
        assert!(text.contains("Recycle Bin"));
        assert!(text.contains("access is denied"));
        assert_eq!(CleanupBlockReason::NoFolders.message(), "no cleanup folders are configured");
        assert_eq!(
            CleanupBlockReason::Gate(SkipReason::Paused).message(),
            SkipReason::Paused.message()
        );
    }

    fn space(volume: &str, capacity_bytes: u64, used_bytes: u64) -> BinSpace {
        BinSpace {
            volume: volume.to_string(),
            capacity_bytes,
            used_bytes,
            planned_bytes: 0,
        }
    }

    #[test]
    fn bin_budget_counts_existing_usage_plus_what_this_run_planned() {
        let mut budget = BinBudget::new();
        let drive = space(r"C:\", 100, 40);

        // 40 already in the bin, limit 100: 60 bytes of room for this run.
        assert!(budget.try_reserve(&drive, 30).is_ok());
        assert!(budget.try_reserve(&drive, 30).is_ok(), "40 + 30 + 30 = 100 fits exactly");
        let refused = budget
            .try_reserve(&drive, 1)
            .expect_err("one byte over the limit must be refused");
        assert!(refused.contains("drive C: 40 bytes are already in the Recycle Bin"), "{refused}");
        assert!(!refused.contains("C::"), "drive names must not get a doubled colon: {refused}");
        assert!(refused.contains("already plans 60 bytes"), "{refused}");
        assert!(refused.contains("limit is 100 bytes"), "{refused}");
        assert!(refused.contains("purge older Recycle Bin items"), "{refused}");

        // The refused file did not change the accounting.
        let spaces = budget.spaces();
        assert_eq!(spaces.len(), 1);
        assert_eq!(spaces[0].used_bytes, 40);
        assert_eq!(spaces[0].planned_bytes, 60);
        assert_eq!(spaces[0].remaining_bytes(), 0);
        assert!(budget.try_reserve(&drive, 0).is_ok(), "an empty file still fits");
        assert_eq!(budget.spaces()[0].planned_bytes, 60);
    }

    #[test]
    fn bin_budget_keeps_one_baseline_per_drive_and_tracks_drives_independently() {
        let mut budget = BinBudget::new();
        let c_first = space(r"C:\", 100, 20);
        let d_first = space(r"D:\", 50, 50);
        let c_later = space(r"C:\", 1_000, 90);

        // The first measurement of a drive is its baseline; later
        // measurements of the same drive (which may already include bytes
        // this run recycled) do not replace it or double count.
        assert!(budget.try_reserve(&c_first, 50).is_ok());
        assert!(budget.try_reserve(&d_first, 1).is_err(), "drive D: is full");
        let c_refused = budget.try_reserve(&c_later, 40).expect_err("20 + 50 + 40 > 100");
        assert!(c_refused.contains("drive C:"), "{c_refused}");
        assert!(budget.try_reserve(&c_later, 30).is_ok(), "20 + 50 + 30 = 100 fits");

        let spaces = budget.spaces();
        assert_eq!(
            spaces,
            vec![
                BinSpace {
                    volume: r"C:\".to_string(),
                    capacity_bytes: 100,
                    used_bytes: 20,
                    planned_bytes: 80,
                },
                BinSpace {
                    volume: r"D:\".to_string(),
                    capacity_bytes: 50,
                    used_bytes: 50,
                    planned_bytes: 0,
                },
            ]
        );
        // A later measurement with a bigger limit never raises the recorded
        // capacity of a drive that is already being tracked.
        assert!(budget.try_reserve(&space(r"C:\", 5_000, 0), 1).is_err());
    }

    #[test]
    fn bin_budget_saturates_on_extreme_sizes() {
        let mut budget = BinBudget::new();
        let huge = space(r"C:\", u64::MAX, u64::MAX - 5);
        assert!(budget.try_reserve(&huge, 5).is_ok());
        assert!(budget.try_reserve(&huge, 1).is_err());
        assert!(budget.try_reserve(&space(r"C:\", 10, 0), 1).is_err());
        assert_eq!(budget.spaces()[0].planned_bytes, 5);

        let mut zero = BinBudget::new();
        assert!(zero.try_reserve(&space(r"C:\", 0, 0), 0).is_ok());
        assert!(zero.try_reserve(&space(r"C:\", 0, 0), 1).is_err());
    }
}
