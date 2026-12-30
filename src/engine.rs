//! The file-operation engine: the only code that moves, recycles or restores
//! user files.
//!
//! # Safety model
//!
//! Every public operation passes through the same gates:
//!
//! 1. **EULA / pause / safe mode** - mutating operations (`organize_file`,
//!    `undo_*`, `recover`) only run when [`AppState::file_ops_allowed`] is
//!    true. Previewing is read-only and only requires accepted terms.
//! 2. **Explicit folders only** - a file is processed only when it lies in the
//!    source folder of an enabled, previewed rule (the folder the user picked)
//!    and its name matches that rule. The first matching rule in config order
//!    wins. Entries inside any rule destination are ignored (loop guard).
//! 3. **Entry policy** - [`crate::safety::classify_entry`] skips hidden,
//!    system, reparse points, cloud placeholders, shortcuts, `desktop.ini`,
//!    `thumbs.db` and partial downloads; `.git`, `node_modules` and `target`
//!    folders are ignored; protected folders are refused.
//! 4. **Stability and locks** - a file must keep the same size and modified
//!    time for the whole stability window and must be renamable (no sharing
//!    violation), otherwise it is skipped and can be retried on a later event.
//! 5. **Never overwrite** - destinations are created with
//!    [`crate::safety::rename_no_replace`] (`MoveFileExW` with flags `0`).
//!    A collision is retried as `file (1).pdf`, `file (2).pdf`, ...; a racing
//!    file appearing between check and rename simply moves to the next name.
//! 6. **Never permanently delete** - nothing is ever deleted permanently:
//!    * before anything is copied, journaled or handed to the Recycle Bin,
//!      the engine asks the backend's [`FileBackend::check_recycle`] whether
//!      recycling is guaranteed for that path (fixed local NTFS drive, Recycle
//!      Bin enabled, the bytes already in the drive's Recycle Bin plus the
//!      file within the configured bin limit, and the current usage
//!      readable). If not, the file is skipped where it is and nothing is
//!      attempted. Every duplicate is checked again right before it is
//!      recycled, and because the check reads the live usage, files recycled
//!      earlier in the same burst are already counted;
//!    * files leave Sorta's hands only through [`FileBackend::recycle_file`]
//!      (real backend: `trash::delete`, which uses
//!      `ITransferSource::RecycleItem` and never falls back to a permanent
//!      delete, and which re-runs the capability check first);
//!    * the only `remove_file` calls are on a temp file (`.sorta-<op>.tmp`) or
//!      a placed copy that **this same operation** created, after its BLAKE3
//!      digest and size were verified against the source snapshot. They are
//!      used to roll back a cross-volume move or undo whose Recycle Bin step
//!      was unavailable, so the user's file is never lost and never
//!      duplicated.
//! 7. **Cross-volume moves** - copy to `.sorta-<op>.tmp` in the destination
//!    folder, verify the copy and the source (size + BLAKE3), rename the temp
//!    into place without replacing, then recycle the source. If recycling the
//!    source fails, the verified copy is removed and the source is kept.
//! 8. **Write-ahead journal** - a `Planned` record is flushed to disk before
//!    each operation starts; every later step is appended after it happens.
//!    [`Engine::recover`] reconciles operations left unfinished by a crash.
//! 9. **Duplicates** - same size, then BLAKE3 against files already in the
//!    target folder. The existing original is never touched. The incoming
//!    duplicate is skipped, moved to `_Duplicates`, or recycled (never
//!    deleted permanently).
//! 10. **Dry run** - a rule with `dry_run` (or the global `global_dry_run`)
//!     stops after planning and hashing: no journal record, no move, no
//!     recycle, no log entry.
//!
//! [`FileBackend`] isolates the operations that touch the outside world
//! (volume id, Recycle Bin capability check, copy, recycle). The real backend
//! is [`SystemBackend`]; tests inject a simulated backend to exercise
//! cross-volume moves, recycle refusals and failures and crashes without
//! touching anything outside temporary folders.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{now_unix, year_month_path, AppState, DuplicateMode, LogEntry, LogKind, Rule};
use crate::journal::{
    new_op_id, pending_ops, Journal, JournalOp, JournalPhase, JournalRecord,
};
use crate::recycle::BinSpace;
use crate::safety::{
    classify_entry, classify_raw, collision_name, exists_no_follow, file_attributes, file_stamp,
    find_rule_cycles, has_ignored_component, hash_file, is_directory_attrs,
    is_hidden_or_system_attrs, is_ignored_dir_name, is_inside_any_destination, is_reparse_attrs,
    key_is_same_or_inside, norm_key, probe_locked, rename_no_replace, resolve_entry_path,
    resolve_path, validate_rule, EntryProblem, FileStamp, ProtectedRoots, RenameError, RuleIssue,
};

/// How long a file must stay unchanged (same size and modified time) before
/// Sorta touches it. Uses [`DEFAULT_STABILITY_WINDOW`] unless a test injects a
/// shorter window.
pub const DEFAULT_STABILITY_WINDOW: Duration = Duration::from_millis(500);

/// Highest collision suffix tried (`file (9999).ext` at most).
pub const MAX_COLLISION_ATTEMPTS: u32 = 10_000;

/// Prefix of the temporary copy created in the destination folder during a
/// cross-volume move or undo.
pub const TEMP_FILE_PREFIX: &str = ".sorta-";

/// Suffix of the temporary copy. Also a partial-download extension, so no
/// other rule will ever pick a temp file up if one is left behind by a crash.
pub const TEMP_FILE_SUFFIX: &str = ".tmp";

/// Subfolder of the destination that receives incoming duplicates when the
/// rule's duplicate mode is [`DuplicateMode::MoveToDuplicates`].
pub const DUPLICATES_FOLDER: &str = "_Duplicates";

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

/// Why the Recycle Bin step failed. The file was **not** permanently deleted;
/// it is either still at its original path or the caller has to roll back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleFailure {
    pub message: String,
}

impl fmt::Display for RecycleFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RecycleFailure {}

/// Why the pre-recycle check refused a file. Nothing was attempted: recycling
/// cannot be guaranteed for this path, so the file must be left where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleRefusal {
    pub message: String,
}

impl fmt::Display for RecycleRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RecycleRefusal {}

/// The operations that reach outside the engine's own filesystem code.
///
/// Production code uses [`SystemBackend`]. Tests substitute a simulated
/// backend for cross-volume moves, Recycle Bin refusals and failures and
/// crash injection.
pub trait FileBackend: Send + Sync {
    /// Volume serial number for the volume holding `path` (or its nearest
    /// existing ancestor when `path` does not exist yet).
    fn volume_id(&self, path: &Path) -> io::Result<u32>;

    /// Pre-flight check made **before** anything is copied, journaled or
    /// handed to the Recycle Bin. Returning `Err` means recycling `path`
    /// cannot be guaranteed, so the engine skips the file and leaves it where
    /// it is; [`FileBackend::recycle_file`] is then never called.
    ///
    /// On success the backend reports the drive's Recycle Bin space as
    /// measured for this check ([`BinSpace`]: limit, bytes already in the
    /// current user's Recycle Bin, and `planned_bytes == 0`). The cleaner
    /// uses that measurement to keep a whole preview or run within the
    /// drive's bin capacity by adding what it already plans to recycle; a
    /// single off-screen recycle (duplicate, cross-volume move) simply
    /// ignores the returned value because its check already includes the
    /// live usage.
    fn check_recycle(&self, path: &Path) -> Result<BinSpace, RecycleRefusal>;

    /// Move `path` to the Windows Recycle Bin. Implementations must never
    /// fall back to a permanent delete: on any problem they return `Err` and
    /// the file stays where it is.
    fn recycle_file(&self, path: &Path) -> Result<(), RecycleFailure>;

    /// Copy the contents of `from` into the existing file `to`, returning the
    /// number of bytes copied.
    fn copy_file(&self, from: &Path, to: &Path) -> io::Result<u64> {
        fs::copy(from, to)
    }
}

/// Real Windows backend.
///
/// * `volume_id` - `GetFileInformationByHandle` volume serial number.
/// * `check_recycle` - [`crate::recycle::check`]: fixed local NTFS drive,
///   Recycle Bin enabled, current usage readable, and the bytes already in
///   the drive's Recycle Bin plus the file within the configured bin limit
///   (fail-closed; see that module for the full list). The live usage is
///   re-read on every call, so it already includes anything recycled earlier.
/// * `recycle_file` - runs `check_recycle` again and then calls
///   `trash::delete`, which on Windows calls `ITransferSource::RecycleItem`
///   only (never `IFileOperation::DeleteItem`, which can permanently delete
///   when recycling is impossible). Failures such as an unavailable or
///   too-full Recycle Bin leave the file in place.
/// * `copy_file` - `std::fs::copy`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBackend;

impl FileBackend for SystemBackend {
    fn volume_id(&self, path: &Path) -> io::Result<u32> {
        crate::safety::volume_id(path)
    }

    fn check_recycle(&self, path: &Path) -> Result<BinSpace, RecycleRefusal> {
        crate::recycle::check(path)
            .map(|capability| BinSpace {
                volume: capability.mount_point,
                capacity_bytes: capability.capacity_bytes,
                used_bytes: capability.used_bytes,
                planned_bytes: 0,
            })
            .map_err(|message| RecycleRefusal { message })
    }

    fn recycle_file(&self, path: &Path) -> Result<(), RecycleFailure> {
        // Defence in depth: never call into the Shell without the pre-check,
        // even if a caller forgets to ask `check_recycle` first. The check
        // re-reads the live Recycle Bin usage (including whatever this run has
        // already recycled), so the Shell is never handed a file that would
        // push the bin past its limit.
        let _ = self
            .check_recycle(path)
            .map_err(|refusal| RecycleFailure { message: refusal.message })?;
        trash::delete(path).map_err(|err| RecycleFailure {
            message: format!("{err}"),
        })
    }
}

// ---------------------------------------------------------------------------
// Errors and gates
// ---------------------------------------------------------------------------

/// Error returned by rule management and preview operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// No rule with this id exists in the configuration.
    RuleNotFound(u64),
    /// The rule must be previewed (dry run) before it can be enabled.
    NotPreviewed(u64),
    /// The Terms of Use have not been accepted yet.
    EulaNotAccepted,
    /// One or more rule validation problems.
    Validation(Vec<RuleIssue>),
    /// Filesystem or serialization problem.
    Io(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::RuleNotFound(id) => write!(f, "rule {id} was not found"),
            EngineError::NotPreviewed(id) => write!(
                f,
                "rule {id} must be previewed with a dry run before it can be enabled"
            ),
            EngineError::EulaNotAccepted => {
                f.write_str("the Terms of Use have not been accepted yet")
            }
            EngineError::Validation(issues) => {
                let text = issues
                    .iter()
                    .map(|issue| issue.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                write!(f, "the rule is not valid: {text}")
            }
            EngineError::Io(message) => write!(f, "file operation failed: {message}"),
        }
    }
}

impl std::error::Error for EngineError {}

/// Why an entry was not touched. Every skip is reported to the caller (and
/// logged by the agent layer) instead of being silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// No enabled rule covers the file's folder and file name.
    NoMatchingRule,
    /// The first matching rule has never been previewed.
    RuleNotPreviewed,
    /// The path lies inside a rule destination (loop protection).
    InDestination,
    /// The path lies inside a protected folder.
    ProtectedPath,
    /// The path lies inside `.git`, `node_modules` or `target`.
    IgnoredFolder,
    /// The file no longer exists.
    NotFound,
    /// The entry is a directory or another non-file object.
    NotAFile,
    /// Hidden attribute.
    Hidden,
    /// System attribute.
    System,
    /// Symlink, junction or another reparse point.
    ReparsePoint,
    /// Cloud placeholder (offline / recall attributes); never downloaded.
    CloudPlaceholder,
    /// `.lnk` or `.url` shortcut.
    LinkFile,
    /// `desktop.ini` or `thumbs.db`.
    SystemFile,
    /// `.crdownload`, `.part` or `.tmp` file.
    PartialDownload,
    /// Open in another app or not renamable.
    Locked,
    /// Size or modified time kept changing during the stability window.
    Unstable,
    /// Recycle Bin unavailable; the file was left in place.
    RecycleUnavailable,
    /// The file could not be read or inspected.
    Unreadable,
    /// The rule is unsafe (protected destination, destination inside source).
    UnsafeRule,
    /// No free collision name exists.
    NoFreeName,
    /// Terms of Use not accepted.
    EulaNotAccepted,
    /// Sorta is paused.
    Paused,
    /// Sorta is in safe mode after recovering a damaged configuration.
    SafeMode,
}

impl SkipReason {
    /// Short human-readable explanation.
    pub fn message(self) -> &'static str {
        match self {
            SkipReason::NoMatchingRule => "no enabled rule matches this file",
            SkipReason::RuleNotPreviewed => {
                "the matching rule has not been previewed yet, so it is not allowed to run"
            }
            SkipReason::InDestination => {
                "the file is inside a destination folder (loop protection)"
            }
            SkipReason::ProtectedPath => "the path is inside a protected folder",
            SkipReason::IgnoredFolder => {
                "the file is inside an ignored folder (.git, node_modules or target)"
            }
            SkipReason::NotFound => "the file no longer exists",
            SkipReason::NotAFile => "the entry is not a regular file",
            SkipReason::Hidden => "the file is hidden",
            SkipReason::System => "the file is a system file",
            SkipReason::ReparsePoint => "the entry is a link or junction (reparse point)",
            SkipReason::CloudPlaceholder => {
                "the file is a cloud placeholder that has not been downloaded"
            }
            SkipReason::LinkFile => "shortcuts (.lnk, .url) are left alone",
            SkipReason::SystemFile => {
                "system-managed files (desktop.ini, thumbs.db) are left alone"
            }
            SkipReason::PartialDownload => {
                "the file is still being downloaded or written (.crdownload, .part, .tmp)"
            }
            SkipReason::Locked => "the file is open in another app or cannot be renamed",
            SkipReason::Unstable => "the file kept changing while Sorta was checking it",
            SkipReason::RecycleUnavailable => {
                "the Recycle Bin is unavailable, so nothing was removed"
            }
            SkipReason::Unreadable => "the file could not be read or inspected",
            SkipReason::UnsafeRule => "the rule is unsafe and was not applied",
            SkipReason::NoFreeName => "no free file name could be found at the destination",
            SkipReason::EulaNotAccepted => "the Terms of Use have not been accepted yet",
            SkipReason::Paused => "Sorta is paused",
            SkipReason::SafeMode => {
                "Sorta is in safe mode until the recovered settings are reviewed"
            }
        }
    }
}

/// The gate that currently blocks file operations, if any.
///
/// Order: EULA, then safe mode, then pause. Previewing is read-only and only
/// checks the EULA; everything that mutates files uses this function.
pub fn gate_reason(state: &AppState) -> Option<SkipReason> {
    if !state.config.eula_accepted() {
        return Some(SkipReason::EulaNotAccepted);
    }
    if state.ui.safe_mode {
        return Some(SkipReason::SafeMode);
    }
    if state.config.paused {
        return Some(SkipReason::Paused);
    }
    None
}

/// Human-readable message for a gate reason.
pub fn gate_message(reason: SkipReason) -> &'static str {
    reason.message()
}

/// Map an entry classification problem to its skip reason.
pub fn skip_from_problem(problem: EntryProblem) -> SkipReason {
    match problem {
        EntryProblem::NotFound => SkipReason::NotFound,
        EntryProblem::NotAFile => SkipReason::NotAFile,
        EntryProblem::ReparsePoint => SkipReason::ReparsePoint,
        EntryProblem::Hidden => SkipReason::Hidden,
        EntryProblem::System => SkipReason::System,
        EntryProblem::CloudPlaceholder => SkipReason::CloudPlaceholder,
        EntryProblem::LinkFile => SkipReason::LinkFile,
        EntryProblem::SystemFile => SkipReason::SystemFile,
        EntryProblem::PartialDownload => SkipReason::PartialDownload,
    }
}

// ---------------------------------------------------------------------------
// Preview and outcome types
// ---------------------------------------------------------------------------

/// What the engine intends to do with a matching file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    /// Normal move into the target folder (`destination` is set).
    Move,
    /// Incoming duplicate moved into the `_Duplicates` subfolder.
    MoveDuplicate,
    /// Incoming duplicate left untouched.
    SkipDuplicate,
    /// Incoming duplicate sent to the Recycle Bin.
    RecycleDuplicate,
}

/// One planned (or dry-run) action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedItem {
    pub rule_id: u64,
    pub source: PathBuf,
    /// Target path for [`PlanAction::Move`] / [`PlanAction::MoveDuplicate`]
    /// (collision-free when planned); `None` for duplicate skip/recycle.
    pub destination: Option<PathBuf>,
    pub action: PlanAction,
    pub cross_volume: bool,
    /// True when the plain name was taken and a ` (n)` suffix was chosen.
    pub collision_renamed: bool,
}

/// A candidate file the preview (or a run) left alone, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSkip {
    pub path: PathBuf,
    pub reason: SkipReason,
}

/// Result of [`Engine::preview_rule`]. Previewing never modifies user files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewReport {
    pub rule_id: u64,
    /// True when live runs of this rule are currently dry-run (rule or global
    /// dry-run flag). The preview itself is always read-only.
    pub dry_run: bool,
    /// Number of files examined.
    pub scanned: usize,
    pub planned: Vec<PlannedItem>,
    pub skipped: Vec<PreviewSkip>,
}

/// Details of a completed move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedInfo {
    pub op_id: String,
    pub rule_id: u64,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub size: u64,
    pub blake3: String,
    pub cross_volume: bool,
    pub duplicate: bool,
    pub collision_renamed: bool,
}

/// Result of [`Engine::organize_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOutcome {
    /// The file was moved and logged.
    Moved(MovedInfo),
    /// Dry run: the file was only planned; nothing was changed or logged.
    DryRun(PlannedItem),
    /// Incoming duplicate left in place; `existing` is the original file.
    DuplicateSkipped {
        rule_id: u64,
        source: PathBuf,
        existing: PathBuf,
    },
    /// Incoming duplicate was sent to the Recycle Bin.
    DuplicateRecycled {
        rule_id: u64,
        source: PathBuf,
        size: u64,
    },
    /// Nothing was touched.
    Skipped {
        rule_id: Option<u64>,
        source: PathBuf,
        reason: SkipReason,
    },
    /// An operation failed; the file was left unchanged or rolled back.
    Failed {
        rule_id: Option<u64>,
        source: PathBuf,
        stage: &'static str,
        error: String,
    },
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// File-operation engine. See the module documentation for the safety model.
pub struct Engine {
    journal: Journal,
    backend: Box<dyn FileBackend>,
    protected: ProtectedRoots,
    stability_window: Duration,
}

impl Engine {
    /// Production engine: real Windows backend, real protected folders, the
    /// default 500 ms stability window.
    pub fn new(journal_dir: &Path) -> Self {
        Self {
            journal: Journal::new(journal_dir),
            backend: Box::new(SystemBackend),
            protected: ProtectedRoots::system(),
            stability_window: DEFAULT_STABILITY_WINDOW,
        }
    }

    /// Engine with injected parts (tests, future custom backends).
    pub fn with_parts(
        journal: Journal,
        backend: Box<dyn FileBackend>,
        protected: ProtectedRoots,
        stability_window: Duration,
    ) -> Self {
        Self {
            journal,
            backend,
            protected,
            stability_window,
        }
    }

    /// The journal used for write-ahead records and recovery.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Protected folders refused as source or destination.
    pub fn protected(&self) -> &ProtectedRoots {
        &self.protected
    }

    /// Stability window applied before a file is touched.
    pub fn stability_window(&self) -> Duration {
        self.stability_window
    }

    /// Validate every configured rule individually plus loops among the
    /// enabled rules.
    pub fn validate_rules(&self, state: &AppState) -> Vec<RuleIssue> {
        let mut issues: Vec<RuleIssue> = state
            .config
            .rules
            .iter()
            .flat_map(|rule| validate_rule(rule, &self.protected))
            .collect();
        let enabled: Vec<Rule> = state
            .config
            .rules
            .iter()
            .filter(|rule| rule.enabled)
            .cloned()
            .collect();
        issues.extend(find_rule_cycles(&enabled, &self.protected));
        issues
    }

    /// Mark an edited rule as needing a fresh preview (see [`Rule::mark_edited`]).
    pub fn mark_rule_edited(state: &mut AppState, rule_id: u64) -> Result<(), EngineError> {
        let rule = state
            .config
            .rules
            .iter_mut()
            .find(|rule| rule.id == rule_id)
            .ok_or(EngineError::RuleNotFound(rule_id))?;
        rule.mark_edited();
        Ok(())
    }

    /// Enable or disable a rule.
    ///
    /// * Disabling is always allowed.
    /// * Enabling requires a previous successful preview (`rule.previewed`),
    ///   a valid rule, and no loop with the other enabled rules.
    pub fn set_rule_enabled(
        &self,
        state: &mut AppState,
        rule_id: u64,
        enabled: bool,
    ) -> Result<(), EngineError> {
        let index = state
            .config
            .rules
            .iter()
            .position(|rule| rule.id == rule_id)
            .ok_or(EngineError::RuleNotFound(rule_id))?;
        if !enabled {
            state.config.rules[index].enabled = false;
            return Ok(());
        }
        if !state.config.rules[index].previewed {
            return Err(EngineError::NotPreviewed(rule_id));
        }
        let rule = state.config.rules[index].clone();
        let mut issues = validate_rule(&rule, &self.protected);
        let mut trial: Vec<Rule> = state
            .config
            .rules
            .iter()
            .filter(|other| other.enabled && other.id != rule_id)
            .cloned()
            .collect();
        trial.push(rule);
        issues.extend(find_rule_cycles(&trial, &self.protected));
        if !issues.is_empty() {
            return Err(EngineError::Validation(issues));
        }
        state.config.rules[index].enabled = true;
        Ok(())
    }

    /// Read-only dry run of one rule.
    ///
    /// Walks `rule.source` (sorted, recursive optional; ignored folders,
    /// reparse points and hidden/system directories are never descended into),
    /// applies the same skip policy and duplicate detection as a live run, and
    /// returns what would happen. Nothing is moved, journaled or logged. On
    /// success `rule.previewed` becomes `true`, which is required before the
    /// rule can be enabled.
    pub fn preview_rule(
        &self,
        state: &mut AppState,
        rule_id: u64,
    ) -> Result<PreviewReport, EngineError> {
        if !state.config.eula_accepted() {
            return Err(EngineError::EulaNotAccepted);
        }
        let index = state
            .config
            .rules
            .iter()
            .position(|rule| rule.id == rule_id)
            .ok_or(EngineError::RuleNotFound(rule_id))?;
        let rule = state.config.rules[index].clone();
        let issues = validate_rule(&rule, &self.protected);
        if !issues.is_empty() {
            return Err(EngineError::Validation(issues));
        }
        let dirs = self
            .rule_dirs(&rule)
            .map_err(|reason| EngineError::Io(reason.message().to_string()))?;
        let dry_run = rule.dry_run || state.config.global_dry_run;

        let mut files: Vec<PathBuf> = Vec::new();
        collect_candidate_files(&dirs.source, rule.recursive, &mut files);

        let mut report = PreviewReport {
            rule_id,
            dry_run,
            scanned: 0,
            planned: Vec::new(),
            skipped: Vec::new(),
        };
        let mut reserved: HashSet<String> = HashSet::new();
        for file in files {
            report.scanned += 1;
            if has_ignored_component(&file) {
                report.skipped.push(PreviewSkip {
                    path: file,
                    reason: SkipReason::IgnoredFolder,
                });
                continue;
            }
            if self.protected.check(&file).is_some() {
                report.skipped.push(PreviewSkip {
                    path: file,
                    reason: SkipReason::ProtectedPath,
                });
                continue;
            }
            if is_inside_any_destination(&file, &state.config.rules) {
                report.skipped.push(PreviewSkip {
                    path: file,
                    reason: SkipReason::InDestination,
                });
                continue;
            }
            let name = match file.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => {
                    report.skipped.push(PreviewSkip {
                        path: file,
                        reason: SkipReason::NotAFile,
                    });
                    continue;
                }
            };
            if !rule.matches(&name) {
                report.skipped.push(PreviewSkip {
                    path: file,
                    reason: SkipReason::NoMatchingRule,
                });
                continue;
            }
            match classify_entry(&file) {
                Ok(None) => {}
                Ok(Some(problem)) => {
                    report.skipped.push(PreviewSkip {
                        path: file,
                        reason: skip_from_problem(problem),
                    });
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    report.skipped.push(PreviewSkip {
                        path: file,
                        reason: SkipReason::NotFound,
                    });
                    continue;
                }
                Err(_) => {
                    report.skipped.push(PreviewSkip {
                        path: file,
                        reason: SkipReason::Unreadable,
                    });
                    continue;
                }
            }
            if let Err(reason) = probe_file_access(&file) {
                report.skipped.push(PreviewSkip { path: file, reason });
                continue;
            }
            match self.build_plan(&rule, &dirs, &file, &mut reserved) {
                Ok(plan) => report.planned.push(plan.item),
                Err(reason) => report.skipped.push(PreviewSkip {
                    path: file,
                    reason,
                }),
            }
        }
        state.config.rules[index].previewed = true;
        Ok(report)
    }
}

// ---------------------------------------------------------------------------
// Live processing
// ---------------------------------------------------------------------------

impl Engine {
    /// Process one filesystem entry (a path reported by the watcher, a scan or
    /// a manual "organize now" action).
    ///
    /// The entry is only touched when all gates pass (EULA, not paused, not
    /// in safe mode), it lies in the source folder of the first enabled rule
    /// that matches its name, it passes the entry policy, it is not locked,
    /// it stays unchanged for the stability window, and its content matches
    /// the plan made after hashing. Every other case is reported as
    /// [`ProcessOutcome::Skipped`] with a reason; nothing is ever overwritten
    /// or permanently deleted.
    pub fn organize_file(&self, state: &mut AppState, path: &Path) -> ProcessOutcome {
        let raw = path.to_path_buf();
        if let Some(reason) = gate_reason(state) {
            return ProcessOutcome::Skipped {
                rule_id: None,
                source: raw,
                reason,
            };
        }

        let source = match resolve_entry_path(path) {
            Ok(resolved) => resolved,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return ProcessOutcome::Skipped {
                    rule_id: None,
                    source: raw,
                    reason: SkipReason::NotFound,
                };
            }
            Err(_) => {
                return ProcessOutcome::Skipped {
                    rule_id: None,
                    source: raw,
                    reason: SkipReason::Unreadable,
                };
            }
        };
        if has_ignored_component(&source) {
            return skip(None, &source, SkipReason::IgnoredFolder);
        }
        if self.protected.check(&source).is_some() {
            return skip(None, &source, SkipReason::ProtectedPath);
        }
        if is_inside_any_destination(&source, &state.config.rules) {
            return skip(None, &source, SkipReason::InDestination);
        }
        let Some(file_name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return skip(None, &source, SkipReason::NotAFile);
        };

        // First enabled rule (in configuration order) whose source folder
        // covers this entry and whose patterns match the file name wins.
        let source_key = norm_key(&source);
        let mut matched: Option<usize> = None;
        for (index, rule) in state.config.rules.iter().enumerate() {
            if !rule.enabled {
                continue;
            }
            let Ok(rule_source) = resolve_path(&rule.source) else {
                continue;
            };
            let rule_source_key = norm_key(&rule_source);
            let in_scope = if rule.recursive {
                key_is_same_or_inside(&source_key, &rule_source_key)
            } else {
                source
                    .parent()
                    .map(|parent| norm_key(parent) == rule_source_key)
                    .unwrap_or(false)
            };
            if !in_scope || !rule.matches(&file_name) {
                continue;
            }
            matched = Some(index);
            break;
        }
        let Some(index) = matched else {
            return skip(None, &source, SkipReason::NoMatchingRule);
        };
        let rule = state.config.rules[index].clone();
        let rule_id = rule.id;

        // Defence in depth: a hand-edited config may mark an unpreviewed rule
        // as enabled; it still must not run.
        if !rule.previewed {
            return skip(Some(rule_id), &source, SkipReason::RuleNotPreviewed);
        }

        // Entry policy: hidden/system/reparse/placeholder/shortcut/partial.
        match classify_entry(&source) {
            Ok(None) => {}
            Ok(Some(problem)) => return skip(Some(rule_id), &source, skip_from_problem(problem)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return skip(Some(rule_id), &source, SkipReason::NotFound);
            }
            Err(_) => return skip(Some(rule_id), &source, SkipReason::Unreadable),
        }

        // Lock probe: opening for DELETE access must succeed.
        if let Err(reason) = probe_file_access(&source) {
            return skip(Some(rule_id), &source, reason);
        }

        // Stability: same size and modified time across the whole window.
        let Some(stable_stamp) = self.wait_until_stable(&source) else {
            let reason = if exists_no_follow(&source) {
                SkipReason::Unstable
            } else {
                SkipReason::NotFound
            };
            return skip(Some(rule_id), &source, reason);
        };

        let dirs = match self.rule_dirs(&rule) {
            Ok(dirs) => dirs,
            Err(reason) => return skip(Some(rule_id), &source, reason),
        };

        // Plan after hashing. Nothing has been changed yet.
        let mut reserved: HashSet<String> = HashSet::new();
        let plan = match self.build_plan(&rule, &dirs, &source, &mut reserved) {
            Ok(plan) => plan,
            Err(reason) => return skip(Some(rule_id), &source, reason),
        };

        // The source must still be identical after hashing/planning.
        match file_stamp(&source) {
            Ok(stamp) if stamp == stable_stamp => {}
            Ok(_) => return skip(Some(rule_id), &source, SkipReason::Unstable),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return skip(Some(rule_id), &source, SkipReason::NotFound);
            }
            Err(_) => return skip(Some(rule_id), &source, SkipReason::Unreadable),
        }

        let dry_run = rule.dry_run || state.config.global_dry_run;
        let duplicate = plan.item.action == PlanAction::MoveDuplicate;
        match plan.item.action {
            PlanAction::SkipDuplicate => ProcessOutcome::DuplicateSkipped {
                rule_id,
                source,
                existing: plan.existing.clone().unwrap_or_default(),
            },
            PlanAction::RecycleDuplicate => {
                if dry_run {
                    return ProcessOutcome::DryRun(plan.item);
                }
                self.recycle_duplicate(state, rule_id, &source, plan.size, &plan.blake3)
            }
            PlanAction::Move | PlanAction::MoveDuplicate => {
                if dry_run {
                    return ProcessOutcome::DryRun(plan.item);
                }
                let file_name: OsString = match source.file_name() {
                    Some(name) => name.to_os_string(),
                    None => return skip(Some(rule_id), &source, SkipReason::NotAFile),
                };
                let request = MoveRequest {
                    op: JournalOp::Move,
                    rule_id: Some(rule_id),
                    source: source.clone(),
                    dest_dir: plan.dest_dir.clone(),
                    file_name,
                    size: plan.size,
                    blake3: plan.blake3.clone(),
                    duplicate,
                };
                match self.execute_move(&request) {
                    MoveDone::Moved {
                        completion,
                        destination,
                        cross_volume,
                        collision_renamed,
                    } => {
                        let op_id = completion.id.clone();
                        state.agent.push_log(LogEntry {
                            unix: now_unix(),
                            kind: LogKind::Moved,
                            from: Some(source.clone()),
                            to: Some(destination.clone()),
                            undoable: true,
                            size: Some(plan.size),
                            blake3: Some(plan.blake3.clone()),
                        });
                        state.agent.stats.files_organized =
                            state.agent.stats.files_organized.saturating_add(1);
                        // The move already happened; a journal failure here
                        // only leaves a pending record that recovery resolves.
                        let _ = self.journal.append(&completion);
                        ProcessOutcome::Moved(MovedInfo {
                            op_id,
                            rule_id,
                            source,
                            destination,
                            size: plan.size,
                            blake3: plan.blake3,
                            cross_volume,
                            duplicate,
                            collision_renamed,
                        })
                    }
                    MoveDone::RecycleUnavailable { error } => {
                        state.ui.conflict = Some(crate::config::Conflict {
                            message: format!(
                                "{}: the Recycle Bin is unavailable ({error}); the file was left where it was",
                                source.display()
                            ),
                            unix: now_unix(),
                        });
                        skip(Some(rule_id), &source, SkipReason::RecycleUnavailable)
                    }
                    MoveDone::Failed { stage, error } => ProcessOutcome::Failed {
                        rule_id: Some(rule_id),
                        source,
                        stage,
                        error,
                    },
                }
            }
        }
    }

    /// Send an incoming duplicate to the Recycle Bin. The existing original
    /// is never touched. If the Recycle Bin is unavailable the duplicate stays
    /// in place and the journal records the attempt as aborted.
    ///
    /// Fail closed first: unless the backend confirms that recycling is
    /// guaranteed for this file (`check_recycle`), nothing is journaled and
    /// nothing is handed to the Recycle Bin; the duplicate is skipped in place.
    fn recycle_duplicate(
        &self,
        state: &mut AppState,
        rule_id: u64,
        source: &Path,
        size: u64,
        blake3: &str,
    ) -> ProcessOutcome {
        if let Err(refusal) = self.backend.check_recycle(source) {
            state.ui.conflict = Some(crate::config::Conflict {
                message: format!(
                    "{}: the Recycle Bin cannot be used ({}); the duplicate was left in place",
                    source.display(),
                    refusal.message
                ),
                unix: now_unix(),
            });
            return skip(Some(rule_id), source, SkipReason::RecycleUnavailable);
        }

        let mut planned =
            JournalRecord::planned(new_op_id(), JournalOp::RecycleDuplicate, source.to_path_buf());
        planned.rule_id = Some(rule_id);
        planned.duplicate = true;
        planned.size = size;
        planned.blake3 = Some(blake3.to_string());

        // Write-ahead: nothing is handed to the Recycle Bin before this is on disk.
        if let Err(err) = self.journal.append(&planned) {
            return ProcessOutcome::Failed {
                rule_id: Some(rule_id),
                source: source.to_path_buf(),
                stage: "journal",
                error: err.to_string(),
            };
        }

        match self.backend.recycle_file(source) {
            Ok(()) => {
                let _ = self.journal.append(&planned.advance(JournalPhase::Completed, None));
                state.agent.push_log(LogEntry {
                    unix: now_unix(),
                    kind: LogKind::Duplicate,
                    from: Some(source.to_path_buf()),
                    to: None,
                    undoable: false,
                    size: Some(size),
                    blake3: Some(blake3.to_string()),
                });
                state.agent.stats.duplicates_saved_bytes = state
                    .agent
                    .stats
                    .duplicates_saved_bytes
                    .saturating_add(size);
                ProcessOutcome::DuplicateRecycled {
                    rule_id,
                    source: source.to_path_buf(),
                    size,
                }
            }
            Err(failure) => {
                if exists_no_follow(source) {
                    let note = format!(
                        "Recycle Bin unavailable: {}; duplicate left in place",
                        failure.message
                    );
                    let _ = self
                        .journal
                        .append(&planned.advance(JournalPhase::Aborted, Some(note.clone())));
                    state.ui.conflict = Some(crate::config::Conflict {
                        message: format!("{}: {note}", source.display()),
                        unix: now_unix(),
                    });
                    skip(Some(rule_id), source, SkipReason::RecycleUnavailable)
                } else {
                    // The backend reported a failure yet the file is gone.
                    // Without knowing where it went, stop and flag it.
                    let note = format!(
                        "Recycle Bin unavailable ({}), but the duplicate is no longer at its original path",
                        failure.message
                    );
                    let _ = self
                        .journal
                        .append(&planned.advance(JournalPhase::NeedsAttention, Some(note)));
                    ProcessOutcome::Failed {
                        rule_id: Some(rule_id),
                        source: source.to_path_buf(),
                        stage: "recycle",
                        error: failure.message,
                    }
                }
            }
        }
    }

    fn wait_until_stable(&self, path: &Path) -> Option<FileStamp> {
        let first = file_stamp(path).ok()?;
        if !self.stability_window.is_zero() {
            thread::sleep(self.stability_window);
        }
        let second = file_stamp(path).ok()?;
        if first == second {
            Some(second)
        } else {
            None
        }
    }

    fn volume_differs(&self, a: &Path, b: &Path) -> io::Result<bool> {
        let volume_a = self.backend.volume_id(a)?;
        let volume_b = self.backend.volume_id(b)?;
        Ok(volume_a != volume_b)
    }

    /// Resolved source, destination root and target folder (with the optional
    /// `YYYY/MM` subfolder) for a rule. Re-checks the protected and
    /// destination-inside-source rules at run time even if validation was
    /// skipped or the configuration was edited on disk.
    fn rule_dirs(&self, rule: &Rule) -> Result<RuleDirs, SkipReason> {
        let source = resolve_path(&rule.source).map_err(|_| SkipReason::UnsafeRule)?;
        let dest_root = resolve_path(&rule.destination).map_err(|_| SkipReason::UnsafeRule)?;
        if self.protected.check(&source).is_some() || self.protected.check(&dest_root).is_some() {
            return Err(SkipReason::ProtectedPath);
        }
        let source_key = norm_key(&source);
        let dest_key = norm_key(&dest_root);
        if dest_key == source_key || key_is_same_or_inside(&dest_key, &source_key) {
            return Err(SkipReason::UnsafeRule);
        }
        let mut base_dir = dest_root.clone();
        if rule.date_subfolders {
            base_dir = base_dir.join(year_month_path(now_unix()));
        }
        Ok(RuleDirs { source, base_dir })
    }

    /// Decide what to do with one matching source file. Read-only: hashes the
    /// source, compares it with files already in the target folder and picks a
    /// collision-free name (reserving it in `reserved` so later files in the
    /// same preview/run do not pick the same name).
    fn build_plan(
        &self,
        rule: &Rule,
        dirs: &RuleDirs,
        source: &Path,
        reserved: &mut HashSet<String>,
    ) -> Result<FilePlan, SkipReason> {
        let file_name = source.file_name().ok_or(SkipReason::NotAFile)?.to_os_string();
        let meta = fs::symlink_metadata(source).map_err(|_| SkipReason::Unreadable)?;
        if !meta.is_file() {
            return Err(SkipReason::NotAFile);
        }
        let size = meta.len();
        let blake3 = hash_file(source).map_err(|_| SkipReason::Unreadable)?;
        let cross_volume = self
            .volume_differs(source, &dirs.base_dir)
            .map_err(|_| SkipReason::Unreadable)?;
        let existing = self.find_duplicate(&dirs.base_dir, size, &blake3);

        let (action, dest_dir) = match &existing {
            Some(_) => match rule.duplicate_mode {
                DuplicateMode::Skip => {
                    return Ok(FilePlan {
                        item: PlannedItem {
                            rule_id: rule.id,
                            source: source.to_path_buf(),
                            destination: None,
                            action: PlanAction::SkipDuplicate,
                            cross_volume,
                            collision_renamed: false,
                        },
                        size,
                        blake3,
                        existing,
                        dest_dir: dirs.base_dir.clone(),
                    });
                }
                DuplicateMode::RecycleBin => {
                    return Ok(FilePlan {
                        item: PlannedItem {
                            rule_id: rule.id,
                            source: source.to_path_buf(),
                            destination: None,
                            action: PlanAction::RecycleDuplicate,
                            cross_volume,
                            collision_renamed: false,
                        },
                        size,
                        blake3,
                        existing,
                        dest_dir: dirs.base_dir.clone(),
                    });
                }
                DuplicateMode::MoveToDuplicates => (
                    PlanAction::MoveDuplicate,
                    dirs.base_dir.join(DUPLICATES_FOLDER),
                ),
            },
            None => (PlanAction::Move, dirs.base_dir.clone()),
        };

        if self.protected.check(&dest_dir).is_some() {
            return Err(SkipReason::ProtectedPath);
        }
        let resolved_dest_dir = resolve_path(&dest_dir).unwrap_or_else(|_| dest_dir.clone());
        let dest_key = norm_key(&resolved_dest_dir);
        let source_key = norm_key(&dirs.source);
        if dest_key == source_key || key_is_same_or_inside(&dest_key, &source_key) {
            return Err(SkipReason::UnsafeRule);
        }
        let (candidate, index) =
            reserve_free_name(&resolved_dest_dir, &file_name, reserved).ok_or(SkipReason::NoFreeName)?;
        Ok(FilePlan {
            item: PlannedItem {
                rule_id: rule.id,
                source: source.to_path_buf(),
                destination: Some(candidate),
                action,
                cross_volume,
                collision_renamed: index > 0,
            },
            size,
            blake3,
            existing,
            dest_dir: resolved_dest_dir,
        })
    }

    /// Find a file already in `dir` with the same size and BLAKE3 digest.
    ///
    /// Files Sorta would never manage (hidden, system, links, placeholders,
    /// shortcuts, partial downloads, the `_Duplicates` folder) are not treated
    /// as originals, so a placeholder is never hashed (which could force a
    /// cloud download). Candidates are checked in name order for determinism.
    fn find_duplicate(&self, dir: &Path, size: u64, hash: &str) -> Option<PathBuf> {
        let entries = fs::read_dir(dir).ok()?;
        let mut candidates: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            if is_sorta_temp_name(&name) || name.eq_ignore_ascii_case(DUPLICATES_FOLDER) {
                continue;
            }
            let Ok(attrs) = file_attributes(&path) else {
                continue;
            };
            if classify_raw(attrs, &name).is_some() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() != size {
                continue;
            }
            candidates.push(path);
        }
        candidates.sort_by_key(|path| norm_key(path));
        for candidate in candidates {
            if let Ok(candidate_hash) = hash_file(&candidate) {
                if candidate_hash.eq_ignore_ascii_case(hash) {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

struct RuleDirs {
    source: PathBuf,
    base_dir: PathBuf,
}

struct FilePlan {
    item: PlannedItem,
    size: u64,
    blake3: String,
    existing: Option<PathBuf>,
    dest_dir: PathBuf,
}

fn skip(rule_id: Option<u64>, source: &Path, reason: SkipReason) -> ProcessOutcome {
    ProcessOutcome::Skipped {
        rule_id,
        source: source.to_path_buf(),
        reason,
    }
}

/// Probe whether the file can be renamed away right now.
fn probe_file_access(path: &Path) -> Result<(), SkipReason> {
    match probe_locked(path) {
        Ok(true) => Err(SkipReason::Locked),
        Ok(false) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(SkipReason::NotFound),
        Err(_) => Err(SkipReason::Unreadable),
    }
}

/// Collect candidate files under `dir`, depth-first, sorted by name
/// (case-insensitive, then ordinal) for deterministic previews.
///
/// Never follows or descends into reparse points, hidden/system directories or
/// ignored folder names (`.git`, `node_modules`, `target`). Reparse-point
/// files are included so the preview can report them as skipped.
fn collect_candidate_files(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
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
            collect_candidate_files(&path, recursive, out);
        } else {
            out.push(path);
        }
    }
}

/// Pick the first collision-free candidate name in `dest_dir` that is neither
/// on disk nor already reserved. Returns the candidate and the suffix index.
fn reserve_free_name(
    dest_dir: &Path,
    file_name: &OsStr,
    reserved: &mut HashSet<String>,
) -> Option<(PathBuf, u32)> {
    for index in 0..MAX_COLLISION_ATTEMPTS {
        let candidate = collision_name(dest_dir, file_name, index);
        let resolved = resolve_path(&candidate).unwrap_or_else(|_| candidate.clone());
        let key = norm_key(&resolved);
        if reserved.contains(&key) || exists_no_follow(&candidate) {
            continue;
        }
        reserved.insert(key);
        return Some((candidate, index));
    }
    None
}

// ---------------------------------------------------------------------------
// Executing a move (shared by rules and undo)
// ---------------------------------------------------------------------------

/// Everything needed to move one file. `dest_dir` may be created.
struct MoveRequest {
    op: JournalOp,
    rule_id: Option<u64>,
    source: PathBuf,
    dest_dir: PathBuf,
    file_name: OsString,
    size: u64,
    blake3: String,
    duplicate: bool,
}

enum MoveDone {
    /// The file is at `destination` and its source has been recycled (cross
    /// volume) or renamed away (same volume). `completion` is the `Completed`
    /// record to append **after** the caller has logged the move.
    Moved {
        completion: Box<JournalRecord>,
        destination: PathBuf,
        cross_volume: bool,
        collision_renamed: bool,
    },
    /// Cross-volume only: the source could not be recycled, so the verified
    /// placed copy was removed and the source was kept.
    RecycleUnavailable {
        error: String,
    },
    /// Nothing was changed, or the operation was rolled back.
    Failed {
        stage: &'static str,
        error: String,
    },
}

fn base_record(request: &MoveRequest, op_id: &str, cross_volume: bool) -> JournalRecord {
    let mut record = JournalRecord::planned(op_id.to_string(), request.op, request.source.clone());
    record.rule_id = request.rule_id;
    record.cross_volume = cross_volume;
    record.duplicate = request.duplicate;
    record.size = request.size;
    record.blake3 = Some(request.blake3.clone());
    record
}

/// Name of the temporary copy for operation `op_id`.
fn own_temp_name(op_id: &str) -> String {
    format!("{TEMP_FILE_PREFIX}{op_id}{TEMP_FILE_SUFFIX}")
}

/// True for any Sorta temp-copy file name (`.sorta-*.tmp`, case-insensitive).
fn is_sorta_temp_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(TEMP_FILE_PREFIX) && lower.ends_with(TEMP_FILE_SUFFIX)
}

/// True when `path` is a regular file (not a link, not a folder) of exactly
/// `size` bytes whose BLAKE3 digest equals `blake3`.
fn record_file_matches(path: &Path, size: u64, blake3: &str) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == size => {}
        _ => return false,
    }
    match hash_file(path) {
        Ok(hash) => hash.eq_ignore_ascii_case(blake3),
        Err(_) => false,
    }
}

/// True when `path` matches the size and BLAKE3 fingerprint recorded in `record`.
fn record_matches_file(path: &Path, record: &JournalRecord) -> bool {
    let Some(hash) = record.blake3.as_deref() else {
        return false;
    };
    record_file_matches(path, record.size, hash)
}

impl Engine {
    fn abort_failed(
        &self,
        planned: &JournalRecord,
        stage: &'static str,
        err: impl fmt::Display,
    ) -> MoveDone {
        let message = err.to_string();
        let _ = self
            .journal
            .append(&planned.advance(JournalPhase::Aborted, Some(format!("{stage} failed: {message}"))));
        MoveDone::Failed {
            stage,
            error: message,
        }
    }

    /// Delete a temp file only when its name is exactly the one this operation
    /// created. Any other path is left alone.
    fn remove_own_temp(&self, temp: &Path, op_id: &str) {
        let Some(name) = temp.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if name != own_temp_name(op_id) {
            return;
        }
        let _ = fs::remove_file(temp);
    }

    fn execute_move(&self, request: &MoveRequest) -> MoveDone {
        let op_id = new_op_id();
        let cross_volume = match self.volume_differs(&request.source, &request.dest_dir) {
            Ok(value) => value,
            Err(err) => {
                return MoveDone::Failed {
                    stage: "volume",
                    error: err.to_string(),
                };
            }
        };
        if cross_volume {
            self.execute_cross_volume(request, op_id)
        } else {
            self.execute_same_volume(request, op_id)
        }
    }

    /// Same-volume move: a single atomic `MoveFileExW` per candidate name with
    /// no replace and no implicit copy.
    fn execute_same_volume(&self, request: &MoveRequest, op_id: String) -> MoveDone {
        let base = base_record(request, &op_id, false);
        for index in 0..MAX_COLLISION_ATTEMPTS {
            let candidate = collision_name(&request.dest_dir, &request.file_name, index);
            let mut planned = base.clone();
            planned.destination = Some(candidate.clone());
            // Write-ahead: the Planned record for this candidate is durable
            // before the rename is attempted.
            if let Err(err) = self.journal.append(&planned) {
                return MoveDone::Failed {
                    stage: "journal",
                    error: err.to_string(),
                };
            }
            if let Err(err) = fs::create_dir_all(&request.dest_dir) {
                return self.abort_failed(&planned, "create-dir", err);
            }
            match rename_no_replace(&request.source, &candidate) {
                Ok(()) => {
                    return MoveDone::Moved {
                        completion: Box::new(planned.advance(JournalPhase::Completed, None)),
                        destination: candidate,
                        cross_volume: false,
                        collision_renamed: index > 0,
                    };
                }
                // Someone else owns that name: try the next suffix. The new
                // candidate gets its own Planned record before the retry.
                Err(RenameError::Collision) => continue,
                Err(RenameError::Io(err)) => return self.abort_failed(&planned, "rename", err),
            }
        }
        MoveDone::Failed {
            stage: "rename",
            error: format!(
                "no free file name for {} after {MAX_COLLISION_ATTEMPTS} attempts",
                request.file_name.to_string_lossy()
            ),
        }
    }

    /// Cross-volume move:
    ///
    /// 0. Unless the backend confirms that the source can be recycled
    ///    (`check_recycle`), stop before anything is journaled or copied and
    ///    report [`MoveDone::RecycleUnavailable`].
    /// 1. `Planned` (destination candidate + temp path) is persisted.
    /// 2. Copy the source into `.sorta-<op>.tmp` in the destination folder.
    /// 3. Verify the temp copy and the source (size + BLAKE3), then persist
    ///    `TempCopied`.
    /// 4. Rename the temp into a collision-free name without replacing, then
    ///    persist `Placed`.
    /// 5. Recycle the source. If that fails, remove the verified placed copy
    ///    and report [`MoveDone::RecycleUnavailable`]; the source is kept.
    fn execute_cross_volume(&self, request: &MoveRequest, op_id: String) -> MoveDone {
        // Fail closed before any copy is made: a cross-volume move ends by
        // recycling the source, so it must not start unless that is guaranteed.
        if let Err(refusal) = self.backend.check_recycle(&request.source) {
            return MoveDone::RecycleUnavailable {
                error: refusal.message,
            };
        }
        let base = base_record(request, &op_id, true);
        let temp = request.dest_dir.join(own_temp_name(&op_id));

        let mut planned = base.clone();
        planned.destination = Some(collision_name(&request.dest_dir, &request.file_name, 0));
        planned.temp = Some(temp.clone());
        if let Err(err) = self.journal.append(&planned) {
            return MoveDone::Failed {
                stage: "journal",
                error: err.to_string(),
            };
        }
        if let Err(err) = fs::create_dir_all(&request.dest_dir) {
            return self.abort_failed(&planned, "create-dir", err);
        }

        // Create the temp file exclusively so an existing file is never
        // reused or truncated.
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => drop(file),
            Err(err) => return self.abort_failed(&planned, "temp", err),
        }

        if let Err(err) = self.backend.copy_file(&request.source, &temp) {
            self.remove_own_temp(&temp, &op_id);
            return self.abort_failed(&planned, "copy", err);
        }
        if let Err(err) = self.verify_copy(&temp, &request.source, request.size, &request.blake3) {
            self.remove_own_temp(&temp, &op_id);
            return self.abort_failed(&planned, "verify", err);
        }

        let mut copied = planned.advance(JournalPhase::TempCopied, None);
        if let Err(err) = self.journal.append(&copied) {
            self.remove_own_temp(&temp, &op_id);
            return self.abort_failed(&copied, "journal", err);
        }

        // Place the verified temp copy under a collision-free name.
        let mut placed: Option<JournalRecord> = None;
        let mut placed_index: u32 = 0;
        for index in 0..MAX_COLLISION_ATTEMPTS {
            let candidate = collision_name(&request.dest_dir, &request.file_name, index);
            if copied.destination.as_deref() != Some(candidate.as_path()) {
                // Another file took the previous candidate name: persist the
                // new candidate before trying again.
                copied = copied.advance(JournalPhase::TempCopied, None);
                copied.destination = Some(candidate.clone());
                if let Err(err) = self.journal.append(&copied) {
                    self.remove_own_temp(&temp, &op_id);
                    return self.abort_failed(&copied, "journal", err);
                }
            }
            match rename_no_replace(&temp, &candidate) {
                Ok(()) => {
                    placed = Some(copied.advance(JournalPhase::Placed, None));
                    placed_index = index;
                    break;
                }
                Err(RenameError::Collision) => continue,
                Err(RenameError::Io(err)) => {
                    self.remove_own_temp(&temp, &op_id);
                    return self.abort_failed(&copied, "place", err);
                }
            }
        }
        let Some(placed) = placed else {
            self.remove_own_temp(&temp, &op_id);
            return self.abort_failed(
                &copied,
                "place",
                format!("no free file name after {MAX_COLLISION_ATTEMPTS} attempts"),
            );
        };
        let Some(destination) = placed.destination.clone() else {
            return self.abort_failed(&placed, "place", "no destination recorded");
        };
        if let Err(err) = self.journal.append(&placed) {
            // The copy is placed but could not be journaled as such. Roll the
            // copy back (it is byte-identical to the source, which is intact).
            if record_file_matches(&destination, request.size, &request.blake3) {
                let _ = fs::remove_file(&destination);
            }
            return self.abort_failed(&placed, "journal", err);
        }

        // Everything is verified and in place: recycle the source.
        match self.backend.recycle_file(&request.source) {
            Ok(()) => MoveDone::Moved {
                completion: Box::new(placed.advance(JournalPhase::Completed, None)),
                destination,
                cross_volume: true,
                collision_renamed: placed_index > 0,
            },
            Err(failure) => {
                // Never leave two copies: the source is still intact, so
                // remove the placed copy after re-verifying it.
                if !record_file_matches(&destination, request.size, &request.blake3) {
                    let note = format!(
                        "Recycle Bin unavailable ({}) and the placed copy could not be verified; both locations were left for manual review",
                        failure.message
                    );
                    let _ = self
                        .journal
                        .append(&placed.advance(JournalPhase::NeedsAttention, Some(note.clone())));
                    return MoveDone::Failed {
                        stage: "rollback",
                        error: note,
                    };
                }
                match fs::remove_file(&destination) {
                    Ok(()) => {
                        let note = format!(
                            "Recycle Bin unavailable: {}; placed copy removed and source kept",
                            failure.message
                        );
                        let _ = self
                            .journal
                            .append(&placed.advance(JournalPhase::Aborted, Some(note)));
                        MoveDone::RecycleUnavailable {
                            error: failure.message,
                        }
                    }
                    Err(err) => {
                        let note = format!(
                            "Recycle Bin unavailable ({}) and the placed copy could not be removed ({err}); source and copy were both left in place",
                            failure.message
                        );
                        let _ = self
                            .journal
                            .append(&placed.advance(JournalPhase::NeedsAttention, Some(note.clone())));
                        MoveDone::Failed {
                            stage: "rollback",
                            error: note,
                        }
                    }
                }
            }
        }
    }

    /// Check that the temp copy and the source are still byte-identical to the
    /// snapshot taken when the move was planned (size + BLAKE3).
    fn verify_copy(&self, copy: &Path, source: &Path, size: u64, blake3: &str) -> io::Result<()> {
        let meta = fs::symlink_metadata(copy)?;
        if !meta.is_file() || meta.len() != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "size mismatch after copy: expected {size} bytes, found {}",
                    meta.len()
                ),
            ));
        }
        let copy_hash = hash_file(copy)?;
        if !copy_hash.eq_ignore_ascii_case(blake3) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the BLAKE3 digest of the copy does not match the source",
            ));
        }
        let source_hash = hash_file(source)?;
        if !source_hash.eq_ignore_ascii_case(blake3) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the source file changed while it was being copied",
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------

/// Result of undoing a move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum UndoOutcome {
    /// The file was moved back to its original folder (`(n)` suffix when the
    /// original name was taken by another file).
    Restored {
        from: PathBuf,
        to: PathBuf,
        collision_renamed: bool,
        cross_volume: bool,
    },
    /// The file at the moved-to path is no longer the file Sorta moved (size
    /// or BLAKE3 differs, or it was replaced by a folder/link). Left untouched
    /// and the log entry is no longer undoable.
    Changed {
        path: PathBuf,
    },
    /// The moved file is gone. The log entry is no longer undoable.
    Gone {
        path: PathBuf,
    },
    /// The entry cannot be undone (wrong kind, already undone, no fingerprint).
    NotUndoable {
        reason: String,
    },
    /// Undo is currently not allowed; nothing was changed and the entry stays
    /// undoable.
    Blocked {
        reason: String,
    },
    /// The undo failed; the file was left unchanged or rolled back.
    Failed {
        stage: &'static str,
        error: String,
    },
}

impl Engine {
    /// Undo the most recent undoable move in the activity log.
    pub fn undo_last(&self, state: &mut AppState) -> UndoOutcome {
        if let Some(reason) = gate_reason(state) {
            return UndoOutcome::Blocked {
                reason: reason.message().to_string(),
            };
        }
        let index = state.agent.logs.iter().position(|entry| {
            entry.undoable
                && entry.kind == LogKind::Moved
                && entry.from.is_some()
                && entry.to.is_some()
        });
        match index {
            Some(index) => self.undo_entry(state, index),
            None => UndoOutcome::NotUndoable {
                reason: "there is nothing to undo".to_string(),
            },
        }
    }

    /// Undo one specific log entry (index into `state.agent.logs`).
    ///
    /// Before touching anything the file at the moved-to path is verified
    /// against the size and BLAKE3 digest recorded when it was moved. The
    /// restore uses [`Engine::execute_move`], so it never overwrites an
    /// existing file (the restored file gets a ` (n)` suffix instead), goes
    /// through the journal, and across volumes recycles the moved copy only
    /// after the restored copy is verified in place. Undo runs even while
    /// dry-run is active; it is still blocked by the EULA, pause and safe-mode
    /// gates.
    pub fn undo_entry(&self, state: &mut AppState, index: usize) -> UndoOutcome {
        if let Some(reason) = gate_reason(state) {
            return UndoOutcome::Blocked {
                reason: reason.message().to_string(),
            };
        }
        let Some(entry) = state.agent.logs.get(index).cloned() else {
            return UndoOutcome::NotUndoable {
                reason: "that log entry no longer exists".to_string(),
            };
        };
        if entry.kind != LogKind::Moved || !entry.undoable {
            return UndoOutcome::NotUndoable {
                reason: "that log entry is not a move that can be undone".to_string(),
            };
        }
        let (Some(original), Some(current)) = (entry.from.clone(), entry.to.clone()) else {
            return UndoOutcome::NotUndoable {
                reason: "that log entry has no recorded paths".to_string(),
            };
        };
        let (Some(size), Some(hash)) = (entry.size, entry.blake3.clone()) else {
            // Entries written before fingerprints were recorded cannot be
            // verified; refuse rather than move an unknown file.
            state.agent.logs[index].undoable = false;
            return UndoOutcome::NotUndoable {
                reason: "this entry has no recorded fingerprint (size and BLAKE3), so Sorta cannot verify the file before undoing it".to_string(),
            };
        };

        // Locate the moved file; resolve its parent but keep the final name.
        let current_resolved = match resolve_entry_path(&current) {
            Ok(resolved) => resolved,
            Err(_) => {
                state.agent.logs[index].undoable = false;
                return UndoOutcome::Gone { path: current };
            }
        };
        match fs::symlink_metadata(&current_resolved) {
            Err(_) => {
                state.agent.logs[index].undoable = false;
                return UndoOutcome::Gone { path: current };
            }
            Ok(meta) if !meta.is_file() => {
                state.agent.logs[index].undoable = false;
                return UndoOutcome::Changed {
                    path: current_resolved,
                };
            }
            Ok(_) => {}
        }
        match file_attributes(&current_resolved) {
            Ok(attrs) if !is_reparse_attrs(attrs) && !is_directory_attrs(attrs) => {}
            _ => {
                state.agent.logs[index].undoable = false;
                return UndoOutcome::Changed {
                    path: current_resolved,
                };
            }
        }
        if !record_file_matches(&current_resolved, size, &hash) {
            state.agent.logs[index].undoable = false;
            return UndoOutcome::Changed {
                path: current_resolved,
            };
        }

        // Protected-folder checks before planning the restore.
        let original_resolved = resolve_path(&original).unwrap_or_else(|_| original.clone());
        let Some(original_name) = original_resolved.file_name().map(|n| n.to_os_string()) else {
            return UndoOutcome::NotUndoable {
                reason: "the original path had no file name".to_string(),
            };
        };
        let Some(restore_dir) = original_resolved.parent().map(Path::to_path_buf) else {
            return UndoOutcome::NotUndoable {
                reason: "the original path had no folder".to_string(),
            };
        };
        if self.protected.check(&current_resolved).is_some()
            || self.protected.check(&original_resolved).is_some()
            || self.protected.check(&restore_dir).is_some()
        {
            return UndoOutcome::Blocked {
                reason: "the original or current location is a protected folder".to_string(),
            };
        }

        let request = MoveRequest {
            op: JournalOp::Undo,
            rule_id: None,
            source: current_resolved.clone(),
            dest_dir: restore_dir,
            file_name: original_name,
            size,
            blake3: hash,
            duplicate: false,
        };
        match self.execute_move(&request) {
            MoveDone::Moved {
                completion,
                destination,
                cross_volume,
                collision_renamed,
            } => {
                let _ = self.journal.append(&completion);
                state.agent.logs[index].undoable = false;
                UndoOutcome::Restored {
                    from: current_resolved,
                    to: destination,
                    collision_renamed,
                    cross_volume,
                }
            }
            MoveDone::RecycleUnavailable { error } => UndoOutcome::Blocked {
                reason: format!(
                    "the Recycle Bin is unavailable ({error}), so the moved copy was kept and the file was left where it is"
                ),
            },
            MoveDone::Failed { stage, error } => UndoOutcome::Failed { stage, error },
        }
    }
}

// ---------------------------------------------------------------------------
// Crash recovery
// ---------------------------------------------------------------------------

/// What recovery decided for one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryOutcome {
    /// The operation is known to have finished; the file is at its destination.
    Completed { note: Option<String> },
    /// The operation was rolled back or never changed anything; the source
    /// file is where it was.
    RolledBack { note: Option<String> },
    /// Recovery could not decide safely. Nothing was changed and the record is
    /// kept in the journal for a human to look at.
    NeedsAttention { note: String },
}

/// What recovery did for one unfinished operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredOp {
    pub id: String,
    pub op: JournalOp,
    pub source: PathBuf,
    pub destination: Option<PathBuf>,
    pub outcome: RecoveryOutcome,
}

/// Result of [`Engine::recover`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    /// True when recovery did nothing because file operations are gated
    /// (EULA, pause or safe mode). The journal was only read, never written.
    pub deferred: bool,
    pub deferred_reason: Option<String>,
    /// Number of unfinished operations examined.
    pub ops_checked: usize,
    pub outcomes: Vec<RecoveredOp>,
    /// Corrupt, torn or unknown-version journal lines found and dropped.
    pub invalid_lines: usize,
    /// True when the journal was compacted after resolving operations.
    pub compacted: bool,
    /// Journal read/write problems (recovery still did everything it could).
    pub error: Option<String>,
}

struct RecoveryDecision {
    phase: JournalPhase,
    note: String,
    /// Replacement destination (salvaged copy placed under a new name).
    destination: Option<PathBuf>,
}

enum TempCleanup {
    Removed,
    Absent,
    Failed(io::Error),
    NotOwned,
}

fn completed_decision(note: impl Into<String>, destination: Option<PathBuf>) -> RecoveryDecision {
    RecoveryDecision {
        phase: JournalPhase::Completed,
        note: note.into(),
        destination,
    }
}

fn aborted_decision(note: impl Into<String>) -> RecoveryDecision {
    RecoveryDecision {
        phase: JournalPhase::Aborted,
        note: note.into(),
        destination: None,
    }
}

fn attention_decision(note: impl Into<String>) -> RecoveryDecision {
    RecoveryDecision {
        phase: JournalPhase::NeedsAttention,
        note: note.into(),
        destination: None,
    }
}

impl Engine {
    /// Reconcile operations left unfinished in the journal by a crash or
    /// power loss.
    ///
    /// Recovery is idempotent and never overwrites or permanently deletes user
    /// data. For every unfinished operation (latest record is `Planned`,
    /// `TempCopied` or `Placed`):
    ///
    /// * it looks at what is actually on disk (source, temp copy, destination)
    ///   and compares sizes and BLAKE3 digests with the journal fingerprint;
    /// * it finishes the operation only when the verified copy is already in
    ///   place (recycling the source; if the Recycle Bin is unavailable the
    ///   verified copy is removed and the source kept);
    /// * it rolls back by deleting only Sorta's own temp file (or a verified
    ///   placed copy when the source is still intact);
    /// * a verified temp copy whose source is already gone is salvaged into a
    ///   free name at the destination instead of being deleted;
    /// * anything ambiguous is left untouched and marked `NeedsAttention`;
    ///   such records stay in the journal and are reported again next time.
    ///
    /// A completed move that is missing from the activity log (crash before
    /// the log was updated) is added to the log once. Completed undos mark
    /// the original log entry as no longer undoable. A cleanup recycle that
    /// finished before its log/statistics update is added once (see
    /// [`crate::cleaner`]). The journal is compacted afterwards, keeping only
    /// records that still need attention.
    ///
    /// While file operations are gated (EULA, pause, safe mode) recovery is
    /// deferred: it reports `deferred = true` and touches nothing.
    pub fn recover(&self, state: &mut AppState) -> RecoveryReport {
        let mut report = RecoveryReport::default();
        if let Some(reason) = gate_reason(state) {
            report.deferred = true;
            report.deferred_reason = Some(reason.message().to_string());
            return report;
        }
        let contents = match self.journal.load() {
            Ok(contents) => contents,
            Err(err) => {
                report.error = Some(format!("could not read the journal: {err}"));
                return report;
            }
        };
        report.invalid_lines = contents.invalid_lines;
        let pending = pending_ops(&contents.records);
        report.ops_checked = pending.len();

        let mut keep: Vec<JournalRecord> = Vec::new();
        let mut resolved_any = false;

        for record in pending {
            if record.phase == JournalPhase::NeedsAttention {
                // Unresolved from an earlier pass: keep it and report it again
                // without touching any file.
                let note = record
                    .note
                    .clone()
                    .unwrap_or_else(|| "this operation needs a manual check".to_string());
                keep.push(record.clone());
                report.outcomes.push(RecoveredOp {
                    id: record.id,
                    op: record.op,
                    source: record.source,
                    destination: record.destination,
                    outcome: RecoveryOutcome::NeedsAttention { note },
                });
                continue;
            }

            let decision = self.reconcile(&record);
            let mut updated = record.advance(decision.phase, Some(decision.note.clone()));
            if let Some(destination) = decision.destination.clone() {
                updated.destination = Some(destination);
            }

            if let Err(err) = self.journal.append(&updated) {
                // The decision could not be made durable. Report what was
                // found; the record stays pending for the next pass.
                let note = format!(
                    "the journal could not be updated ({err}); the operation was left for the next recovery pass"
                );
                keep.push(record.clone());
                report.outcomes.push(RecoveredOp {
                    id: record.id,
                    op: record.op,
                    source: record.source,
                    destination: record.destination,
                    outcome: RecoveryOutcome::NeedsAttention { note },
                });
                continue;
            }
            resolved_any = true;

            match decision.phase {
                JournalPhase::Completed => {
                    match updated.op {
                        JournalOp::Move => self.ensure_move_logged(state, &updated),
                        JournalOp::Undo => self.settle_undo_logged(state, &updated),
                        JournalOp::RecycleDuplicate => {
                            self.ensure_duplicate_logged(state, &updated)
                        }
                        JournalOp::CleanupRecycle => {
                            self.ensure_cleanup_logged(state, &updated)
                        }
                    }
                    report.outcomes.push(RecoveredOp {
                        id: updated.id,
                        op: updated.op,
                        source: updated.source,
                        destination: updated.destination,
                        outcome: RecoveryOutcome::Completed {
                            note: Some(decision.note),
                        },
                    });
                }
                JournalPhase::Aborted => {
                    report.outcomes.push(RecoveredOp {
                        id: updated.id,
                        op: updated.op,
                        source: updated.source,
                        destination: updated.destination,
                        outcome: RecoveryOutcome::RolledBack {
                            note: Some(decision.note),
                        },
                    });
                }
                _ => {
                    keep.push(updated.clone());
                    report.outcomes.push(RecoveredOp {
                        id: updated.id,
                        op: updated.op,
                        source: updated.source,
                        destination: updated.destination,
                        outcome: RecoveryOutcome::NeedsAttention {
                            note: decision.note,
                        },
                    });
                }
            }
        }

        let had_dirty_tail = contents.invalid_lines > 0 || contents.partial_tail;
        if resolved_any || had_dirty_tail {
            match self.journal.compact(&keep) {
                Ok(()) => report.compacted = true,
                Err(err) => {
                    let message = format!("could not compact the journal: {err}");
                    report.error = Some(match report.error.take() {
                        Some(previous) => format!("{previous}; {message}"),
                        None => message,
                    });
                }
            }
        }
        report
    }

    /// Decide the outcome of one unfinished operation from what is on disk.
    fn reconcile(&self, record: &JournalRecord) -> RecoveryDecision {
        // Duplicate recycling never involves a destination or a temp copy.
        if record.op == JournalOp::RecycleDuplicate {
            if !exists_no_follow(&record.source) {
                return completed_decision(
                    "the duplicate is no longer at its source path, so it was recycled (the Recycle Bin may hold it)",
                    None,
                );
            }
            if record_matches_file(&record.source, record) {
                return aborted_decision(
                    "the duplicate was left in place because the operation did not finish",
                );
            }
            return attention_decision(
                "the file at the source path is no longer the duplicate that was recorded; left untouched for manual review",
            );
        }

        // Cleanup recycling is the same single-file Recycle Bin operation,
        // without a destination or temp copy.
        if record.op == JournalOp::CleanupRecycle {
            if !exists_no_follow(&record.source) {
                return completed_decision(
                    "the file is no longer at its source path, so it was recycled by cleanup (the Recycle Bin may hold it)",
                    None,
                );
            }
            if record_matches_file(&record.source, record) {
                return aborted_decision(
                    "the file was left in place because the cleanup could not finish",
                );
            }
            return attention_decision(
                "the file at the source path is no longer the file that was recorded for cleanup; left untouched for manual review",
            );
        }

        let Some(destination) = record.destination.clone() else {
            return attention_decision(
                "the journal record has no destination, so recovery cannot check it; left for manual review",
            );
        };
        if record.blake3.is_none() {
            return attention_decision(
                "the journal record has no fingerprint (BLAKE3), so the copy cannot be verified; left for manual review",
            );
        }

        match record.phase {
            JournalPhase::Planned => {
                if record.cross_volume {
                    if exists_no_follow(&record.source) {
                        // The source never left; the temp copy (if any) is
                        // ours and can be removed.
                        match self.cleanup_record_temp(record) {
                            TempCleanup::Removed => aborted_decision(
                                "the file was never moved: the temporary copy was removed and the source is unchanged",
                            ),
                            TempCleanup::Absent => aborted_decision(
                                "the file was never moved; the source is unchanged",
                            ),
                            TempCleanup::Failed(err) => attention_decision(format!(
                                "the source file is intact, but a temporary copy could not be removed ({err}); left for manual review"
                            )),
                            TempCleanup::NotOwned => attention_decision(
                                "the source file is intact, but the recorded temporary path is not a Sorta temp file for this operation; left for manual review",
                            ),
                        }
                    } else {
                        attention_decision(
                            "the source file is missing and the operation had not recorded a verified copy; left for manual review",
                        )
                    }
                } else if exists_no_follow(&record.source) {
                    // A same-volume rename is atomic: if the source is still
                    // there, the rename did not happen. The destination (if
                    // any) belongs to someone else and is not touched.
                    aborted_decision("the file was never moved; the source is unchanged")
                } else if record_matches_file(&destination, record) {
                    completed_decision(
                        "the file was already moved to its destination",
                        Some(destination),
                    )
                } else {
                    attention_decision(
                        "the source file is missing and the destination does not contain a verified copy; left for manual review",
                    )
                }
            }
            JournalPhase::TempCopied => {
                if record_matches_file(&destination, record) {
                    // The verified temp was already renamed into place and the
                    // crash happened before `Placed` was written.
                    self.finish_placed_copy(record, &destination)
                } else if exists_no_follow(&record.source) {
                    match self.cleanup_record_temp(record) {
                        TempCleanup::Removed => aborted_decision(
                            "the copy was not placed: the temporary copy was removed and the source is unchanged",
                        ),
                        TempCleanup::Absent => aborted_decision(
                            "the copy was not placed; the source is unchanged",
                        ),
                        TempCleanup::Failed(err) => attention_decision(format!(
                            "the source is unchanged, but the temporary copy could not be removed ({err}); left for manual review"
                        )),
                        TempCleanup::NotOwned => attention_decision(
                            "the source is unchanged, but the recorded temporary path is not a Sorta temp file for this operation; left for manual review",
                        ),
                    }
                } else {
                    // The source is gone: the verified temp copy may be the
                    // only copy of the file. Move it into place, never delete.
                    self.salvage_temp(record, &destination)
                }
            }
            JournalPhase::Placed => {
                if record_matches_file(&destination, record) {
                    self.finish_placed_copy(record, &destination)
                } else if exists_no_follow(&record.source) {
                    match self.cleanup_record_temp(record) {
                        TempCleanup::Removed => aborted_decision(
                            "the source is unchanged and the placed copy was missing or did not match; the temporary copy was removed",
                        ),
                        TempCleanup::Absent => aborted_decision(
                            "the source is unchanged and the placed copy was missing or did not match the recorded fingerprint",
                        ),
                        TempCleanup::Failed(err) => attention_decision(format!(
                            "the source is unchanged, but a leftover temporary copy could not be removed ({err}); left for manual review"
                        )),
                        TempCleanup::NotOwned => attention_decision(
                            "the source is unchanged, but the recorded temporary path is not a Sorta temp file for this operation; left for manual review",
                        ),
                    }
                } else {
                    attention_decision(
                        "the source file is missing and the destination does not contain the expected file; left for manual review",
                    )
                }
            }
            other => attention_decision(format!(
                "unexpected journal phase {other:?} for an unfinished operation; left for manual review"
            )),
        }
    }

    /// The destination is verified to hold the file, but the source still
    /// exists: recycle the source now. If the Recycle Bin is unavailable,
    /// remove the verified placed copy so the file is not duplicated.
    ///
    /// Fail closed: the capability check runs first, and a refusal is handled
    /// exactly like a failed recycle so the source is kept and nothing is
    /// deleted permanently.
    fn finish_placed_copy(&self, record: &JournalRecord, destination: &Path) -> RecoveryDecision {
        if !exists_no_follow(&record.source) {
            return completed_decision(
                "the file is at its destination and the source is already gone",
                Some(destination.to_path_buf()),
            );
        }
        let recycle = match self.backend.check_recycle(&record.source) {
            Ok(_) => self.backend.recycle_file(&record.source),
            Err(refusal) => Err(RecycleFailure {
                message: refusal.message,
            }),
        };
        match recycle {
            Ok(()) => completed_decision(
                "the verified copy is at its destination and the source was recycled (the Recycle Bin may hold the source copy)",
                Some(destination.to_path_buf()),
            ),
            Err(failure) => {
                if !record_matches_file(destination, record) {
                    return attention_decision(format!(
                        "the Recycle Bin is unavailable ({}) and the placed copy could not be re-verified; both the source and the copy were left in place",
                        failure.message
                    ));
                }
                match fs::remove_file(destination) {
                    Ok(()) => aborted_decision(format!(
                        "the Recycle Bin is unavailable ({}) so the placed copy was removed and the source was kept; the move was rolled back",
                        failure.message
                    )),
                    Err(err) => attention_decision(format!(
                        "the Recycle Bin is unavailable ({}) and the placed copy could not be removed ({err}); both the source and the copy were left in place",
                        failure.message
                    )),
                }
            }
        }
    }

    /// The source is gone, the destination does not hold the file, and the
    /// journal says a verified temp copy existed. Move that temp copy into a
    /// collision-free name at the destination. Never deletes the temp copy.
    fn salvage_temp(&self, record: &JournalRecord, destination: &Path) -> RecoveryDecision {
        let Some(temp) = record.temp.clone() else {
            return attention_decision(
                "the source is missing and no temporary copy was recorded; left for manual review",
            );
        };
        if !self.record_temp_is_owned(record, &temp) {
            return attention_decision(
                "the source is missing and the recorded temporary path is not a Sorta temp file for this operation; left for manual review",
            );
        }
        if !record_matches_file(&temp, record) {
            return attention_decision(format!(
                "the source is missing and the temporary copy at {} is missing or does not match the recorded fingerprint; left for manual review",
                temp.display()
            ));
        }
        let (Some(dest_dir), Some(file_name)) = (destination.parent(), destination.file_name())
        else {
            return attention_decision(
                "the source is missing and the recorded destination has no folder; left for manual review",
            );
        };
        let _ = fs::create_dir_all(dest_dir);
        for index in 0..MAX_COLLISION_ATTEMPTS {
            let candidate = collision_name(dest_dir, file_name, index);
            match rename_no_replace(&temp, &candidate) {
                Ok(()) => {
                    let note = if index > 0 {
                        "the verified temporary copy was moved into place under a free name (the planned name was taken)"
                    } else {
                        "the verified temporary copy was moved into place"
                    };
                    return completed_decision(note, Some(candidate));
                }
                Err(RenameError::Collision) => continue,
                Err(RenameError::Io(err)) => {
                    return attention_decision(format!(
                        "the source is missing and the verified temporary copy could not be moved into place ({err}); the copy is still at {}",
                        temp.display()
                    ));
                }
            }
        }
        attention_decision(format!(
            "the source is missing and no free destination name could be found; the verified copy is still at {}",
            temp.display()
        ))
    }

    /// True when `temp` is exactly the temp file this operation would have
    /// created: named `.sorta-<id>.tmp` and sitting in the destination folder.
    fn record_temp_is_owned(&self, record: &JournalRecord, temp: &Path) -> bool {
        let expected_name = own_temp_name(&record.id);
        let name_matches = temp
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.eq_ignore_ascii_case(&expected_name))
            .unwrap_or(false);
        if !name_matches {
            return false;
        }
        let temp_parent = temp.parent();
        let dest_parent = record
            .destination
            .as_deref()
            .and_then(Path::parent)
            .or_else(|| record.temp.as_deref().and_then(Path::parent));
        match (temp_parent, dest_parent) {
            (Some(a), Some(b)) => {
                let left = resolve_path(a).unwrap_or_else(|_| a.to_path_buf());
                let right = resolve_path(b).unwrap_or_else(|_| b.to_path_buf());
                norm_key(&left) == norm_key(&right)
            }
            _ => false,
        }
    }

    /// Remove the temp copy recorded in `record`, but only when it is exactly
    /// this operation's own temp file (same name and folder).
    fn cleanup_record_temp(&self, record: &JournalRecord) -> TempCleanup {
        let Some(temp) = record.temp.as_ref() else {
            return TempCleanup::Absent;
        };
        if !self.record_temp_is_owned(record, temp) {
            return TempCleanup::NotOwned;
        }
        match fs::symlink_metadata(temp) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => TempCleanup::Absent,
            Err(err) => TempCleanup::Failed(err),
            Ok(meta) => {
                if !meta.is_file() {
                    return TempCleanup::NotOwned;
                }
                match fs::remove_file(temp) {
                    Ok(()) => TempCleanup::Removed,
                    Err(err) => TempCleanup::Failed(err),
                }
            }
        }
    }

    /// Add a completed move to the activity log unless the same move (same
    /// destination, same BLAKE3) is already logged.
    fn ensure_move_logged(&self, state: &mut AppState, record: &JournalRecord) {
        let Some(destination) = record.destination.clone() else {
            return;
        };
        let Some(hash) = record.blake3.clone() else {
            return;
        };
        let already = state.agent.logs.iter().any(|entry| {
            entry.kind == LogKind::Moved
                && entry
                    .to
                    .as_deref()
                    .map(|path| norm_key(path) == norm_key(&destination))
                    .unwrap_or(false)
                && entry.blake3.as_deref() == Some(hash.as_str())
        });
        if already {
            return;
        }
        state.agent.push_log(LogEntry {
            unix: now_unix(),
            kind: LogKind::Moved,
            from: Some(record.source.clone()),
            to: Some(destination),
            undoable: true,
            size: Some(record.size),
            blake3: Some(hash),
        });
        state.agent.stats.files_organized = state.agent.stats.files_organized.saturating_add(1);
    }

    /// A recovered undo put the file back; the log entry that pointed at its
    /// old location is no longer undoable.
    fn settle_undo_logged(&self, state: &mut AppState, record: &JournalRecord) {
        for entry in state.agent.logs.iter_mut() {
            if entry.undoable
                && entry.kind == LogKind::Moved
                && entry
                    .to
                    .as_deref()
                    .map(|path| norm_key(path) == norm_key(&record.source))
                    .unwrap_or(false)
                && entry.blake3.as_deref() == record.blake3.as_deref()
            {
                entry.undoable = false;
            }
        }
    }

    /// Add a completed duplicate recycling to the activity log and statistics
    /// unless it is already recorded.
    fn ensure_duplicate_logged(&self, state: &mut AppState, record: &JournalRecord) {
        let Some(hash) = record.blake3.clone() else {
            return;
        };
        let already = state.agent.logs.iter().any(|entry| {
            entry.kind == LogKind::Duplicate
                && entry
                    .from
                    .as_deref()
                    .map(|path| norm_key(path) == norm_key(&record.source))
                    .unwrap_or(false)
                && entry.blake3.as_deref() == Some(hash.as_str())
        });
        if already {
            return;
        }
        state.agent.push_log(LogEntry {
            unix: now_unix(),
            kind: LogKind::Duplicate,
            from: Some(record.source.clone()),
            to: None,
            undoable: false,
            size: Some(record.size),
            blake3: Some(hash),
        });
        state.agent.stats.duplicates_saved_bytes = state
            .agent
            .stats
            .duplicates_saved_bytes
            .saturating_add(record.size);
    }

    /// Add a cleanup recycle that finished before a crash to the activity log
    /// and monthly statistics unless it is already recorded.
    fn ensure_cleanup_logged(&self, state: &mut AppState, record: &JournalRecord) {
        let Some(hash) = record.blake3.clone() else {
            return;
        };
        let already = state.agent.logs.iter().any(|entry| {
            entry.kind == LogKind::Cleanup
                && entry
                    .from
                    .as_deref()
                    .map(|path| norm_key(path) == norm_key(&record.source))
                    .unwrap_or(false)
                && entry.blake3.as_deref() == Some(hash.as_str())
        });
        if already {
            return;
        }
        let unix = now_unix();
        state.agent.push_log(LogEntry {
            unix,
            kind: LogKind::Cleanup,
            from: Some(record.source.clone()),
            to: None,
            undoable: false,
            size: Some(record.size),
            blake3: Some(hash),
        });
        state.agent.stats.add_cleaned_bytes(unix, record.size);
    }
}

