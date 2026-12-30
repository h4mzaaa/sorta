//! Persisted configuration, agent-owned runtime state, and shared app state.
//!
//! Two files live in `%APPDATA%\Sorta`:
//!
//! * `config.toml` - user settings ([`AppConfig`]), saved atomically (temp file
//!   then rename). The previous good file is kept as `config.toml.bak`.
//! * `state.toml` - activity log + dashboard statistics ([`AgentState`]).
//!   **Owned only by the agent**; the UI reads it over IPC and never writes it.
//!
//! Corrupt-config policy (see [`load_config_from`]):
//!
//! 1. If `config.toml` is unreadable or invalid TOML, it is **never**
//!    overwritten during loading. A byte-identical copy is kept as
//!    `config.toml.corrupt` (or `.corrupt-N`, never overwriting an older copy).
//! 2. The last good `config.toml.bak` is loaded instead, forced to
//!    `paused = true`, and the app starts in **safe mode**: no file operation
//!    is allowed until the user reviews the settings and resumes
//!    ([`AppState::file_ops_allowed`]).
//! 3. Saving never replaces `config.toml.bak` with a corrupt primary, so the
//!    good backup survives until a valid config replaces it.
//!
//! [`AppState`] is the agent-side shared state handed to threads as
//! `Arc<RwLock<AppState>>`. (The UI runs in its own process and talks to the
//! agent over a local named pipe; see the agent/IPC batches.)

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::i18n::Language;

/// Product name, kept in one constant so the app can be renamed easily.
/// Used for the app data folder (`%APPDATA%\<name>`) and the updater's
/// User-Agent string.
pub const PRODUCT_NAME: &str = "Sorta";

/// Maximum number of activity log entries kept (newest first).
pub const MAX_LOG_ENTRIES: usize = 50;

/// Current configuration schema version (for future migrations).
///
/// * 1 - Batch 1: rules, cleanup, updates, donation URL.
/// * 2 - Batch 2: `Rule::previewed`, `AppConfig::global_dry_run`.
/// * 3 - Batch 3: `AppConfig::cleanup_confirmed_fingerprint` (cleanup must be
///   previewed and confirmed again after any cleanup setting changes).
/// * 4 - Batch 5: `AppConfig::theme` (the UI palette chosen in the sidebar,
///   persisted with the other user settings).
/// * 5 - Batch 6: `AppConfig::profile_name` and `AppConfig::profile_picture`
///   (the optional local profile shown on the welcome screen and sidebar).
pub const SCHEMA_VERSION: u32 = 5;

/// Current agent-state schema version (for future migrations).
///
/// * 1 - Batch 1: statistics and activity log.
/// * 2 - Batch 3: `AgentState::first_seen` (first time Sorta saw each file in
///   a cleanup folder, used for the cleanup age threshold).
pub const STATE_SCHEMA_VERSION: u32 = 2;

/// Version of the terms/EULA a user must accept. Bump this whenever the terms
/// change materially so the user is asked to accept again.
///
/// * 1.0 - initial terms (Batch 5).
/// * 2.0 - warm plain-language welcome terms, including the local profile.
pub const TERMS_VERSION: &str = "2.0";

/// Default cleanup age threshold in days.
pub const DEFAULT_CLEANUP_AGE_DAYS: u32 = 30;

/// Minimum cleanup age threshold in days (enforced by the cleanup UI).
pub const MIN_CLEANUP_AGE_DAYS: u32 = 7;

/// Configuration file name inside the app data folder.
pub const CONFIG_FILE: &str = "config.toml";
/// Backup of the last good configuration.
pub const CONFIG_BACKUP_FILE: &str = "config.toml.bak";
/// Prefix for preserved copies of a corrupt configuration
/// (`config.toml.corrupt`, then `config.toml.corrupt-1`, ...).
pub const CONFIG_CORRUPT_PREFIX: &str = "config.toml.corrupt";

/// Agent-owned state file name inside the app data folder.
pub const STATE_FILE: &str = "state.toml";
/// Backup of the last good agent state.
pub const STATE_BACKUP_FILE: &str = "state.toml.bak";

/// The persisted configuration file (`%APPDATA%\Sorta\config.toml`).
///
/// Deliberately contains **no** logs or statistics: those live in the
/// agent-only `state.toml` ([`AgentState`]) so that config saves never rewrite
/// activity data and the UI never has to write user settings to read logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Schema version of this file.
    pub schema_version: u32,
    /// Terms version the user accepted (`None` until accepted).
    pub accepted_terms_version: Option<String>,
    /// Unix timestamp (seconds) when the user accepted the terms.
    pub accepted_terms_unix: Option<i64>,
    /// UI language (English / Arabic).
    pub language: Language,
    /// UI palette chosen in the sidebar (Amber default / Teal). Both are free.
    pub theme: Theme,
    /// Quiet mode suppresses toasts while organizing continues.
    pub quiet_mode: bool,
    /// Global pause: the watcher keeps running but no files are moved.
    pub paused: bool,
    /// Global dry-run: every rule only previews its planned moves; no file is
    /// touched (including the duplicate "recycle incoming" action).
    pub global_dry_run: bool,
    /// Automation rules. Order is priority: the first matching rule wins.
    pub rules: Vec<Rule>,
    /// Weekly cleanup is OFF by default.
    pub cleanup_enabled: bool,
    /// Folders the user explicitly opted into cleanup. Cleanup runs only here.
    pub cleanup_folders: Vec<PathBuf>,
    /// Files older than this many days are recycled (default 30, min 7).
    pub cleanup_after_days: u32,
    /// Unix timestamp (seconds) of the last completed cleanup run.
    pub last_cleanup_unix: Option<i64>,
    /// BLAKE3 fingerprint (hex) of the cleanup settings (age threshold and
    /// cleanup folders) the user last previewed and confirmed. `None` until
    /// the first confirmed preview; cleanup never runs while this does not
    /// match the current cleanup settings (see [`crate::cleaner`]).
    #[serde(default)]
    pub cleanup_confirmed_fingerprint: Option<String>,
    /// Opt-in update checks (OFF by default).
    pub update_check_enabled: bool,
    /// Version the user chose to skip ("Skip this version").
    pub skipped_version: Option<String>,
    /// Optional donation URL shown as "Support the project" in About when set.
    pub donation_url: Option<String>,
    /// Optional local display name (agent-owned; changed only by
    /// `SetProfileName`). Empty means no name was chosen yet.
    #[serde(default)]
    pub profile_name: String,
    /// True when the local profile picture `profile/avatar.png` exists
    /// (agent-owned; changed only by the profile picture requests).
    #[serde(default)]
    pub profile_picture: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            accepted_terms_version: None,
            accepted_terms_unix: None,
            language: Language::default(),
            theme: Theme::default(),
            quiet_mode: false,
            paused: false,
            global_dry_run: false,
            rules: Vec::new(),
            cleanup_enabled: false,
            cleanup_folders: Vec::new(),
            cleanup_after_days: DEFAULT_CLEANUP_AGE_DAYS,
            last_cleanup_unix: None,
            cleanup_confirmed_fingerprint: None,
            update_check_enabled: false,
            skipped_version: None,
            donation_url: None,
            profile_name: String::new(),
            profile_picture: false,
        }
    }
}

impl AppConfig {
    /// True once the user has accepted the current terms version.
    ///
    /// No file operation of any kind may run while this returns `false`.
    pub fn eula_accepted(&self) -> bool {
        self.accepted_terms_version.as_deref() == Some(TERMS_VERSION)
    }

    /// Record acceptance of the current terms version and date.
    pub fn accept_terms(&mut self) {
        self.accepted_terms_version = Some(TERMS_VERSION.to_string());
        self.accepted_terms_unix = Some(now_unix());
    }

    /// Cleanup age threshold clamped to the allowed range (7..=3650 days).
    pub fn effective_cleanup_days(&self) -> u32 {
        self.cleanup_after_days.clamp(MIN_CLEANUP_AGE_DAYS, 3650)
    }
}

// ---------------------------------------------------------------------------
// Agent-owned state (state.toml): activity log + statistics
// ---------------------------------------------------------------------------

/// Persisted usage statistics shown on the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// Bytes saved by collapsing duplicates (the duplicate file's size).
    /// Note: space is only truly freed once the Recycle Bin is emptied.
    pub duplicates_saved_bytes: u64,
    /// Bytes recycled by cleanup runs during the current month. Space is only
    /// truly freed once the user empties the Windows Recycle Bin.
    pub cleaned_this_month_bytes: u64,
    /// Total number of files organized (moved/renamed) by rules.
    pub files_organized: u64,
    /// Month key ("YYYY-MM") that `cleaned_this_month_bytes` belongs to.
    pub month_key: String,
}

impl Stats {
    /// Add cleaned bytes to the month bucket that `unix` falls in. When the
    /// month key changes the counter starts over at zero for the new month.
    /// Saturates instead of overflowing.
    pub fn add_cleaned_bytes(&mut self, unix: i64, bytes: u64) {
        let month = month_key_from_unix(unix);
        if self.month_key != month {
            self.month_key = month;
            self.cleaned_this_month_bytes = 0;
        }
        self.cleaned_this_month_bytes = self.cleaned_this_month_bytes.saturating_add(bytes);
    }
}

/// First time (Unix seconds) Sorta saw a file inside a cleanup folder.
///
/// Cleanup age is measured from the **latest** of the file's created time,
/// modified time and this value, so a file Sorta has only just discovered is
/// never cleaned before it has been known for the full threshold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeenFile {
    /// Resolved path of the file (parent folder canonicalised).
    pub path: PathBuf,
    /// Unix timestamp (seconds) when Sorta first saw this file.
    pub first_seen_unix: i64,
}

/// Kind of a logged action (used to pick the right icon/label in the UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogKind {
    /// File moved from `from` to `to`.
    Moved,
    /// File sent to the Windows Recycle Bin.
    Recycled,
    /// File renamed in place (collision auto-rename).
    Renamed,
    /// Weekly cleanup pass.
    Cleanup,
    /// Duplicate detected and handled.
    Duplicate,
    /// Generic informational entry.
    Info,
}

/// One activity log entry (newest first, last 50 kept).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Unix timestamp (seconds) when the action happened.
    pub unix: i64,
    /// What kind of action it was.
    pub kind: LogKind,
    /// Source path (for moves/renames) - `None` for informational entries.
    pub from: Option<PathBuf>,
    /// Destination path (for moves) - `None` for informational entries.
    pub to: Option<PathBuf>,
    /// Whether a one-click undo is possible.
    pub undoable: bool,
    /// Size in bytes of the moved file when the entry was recorded (used by
    /// Undo to detect that the file changed or was replaced).
    #[serde(default)]
    pub size: Option<u64>,
    /// BLAKE3 hex digest of the moved file when the entry was recorded.
    #[serde(default)]
    pub blake3: Option<String>,
}

/// Agent-owned runtime state persisted to `%APPDATA%\Sorta\state.toml`.
///
/// This file holds the activity log and dashboard statistics. It is written
/// **only by the agent process**; the UI process reads these values over the
/// local IPC channel and never touches `state.toml` directly. Keeping it out
/// of `config.toml` means saving settings never rewrites activity data and a
/// damaged state file can never affect the user's rules or safety settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentState {
    /// Schema version of this file.
    pub schema_version: u32,
    /// Dashboard statistics.
    pub stats: Stats,
    /// Activity log (newest first, capped at [`MAX_LOG_ENTRIES`]).
    pub logs: Vec<LogEntry>,
    /// First-seen records for files in cleanup folders (see [`SeenFile`]).
    /// Only cleanup folders are ever scanned for these records.
    #[serde(default)]
    pub first_seen: Vec<SeenFile>,
}

impl Default for AgentState {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            stats: Stats::default(),
            logs: Vec::new(),
            first_seen: Vec::new(),
        }
    }
}

impl AgentState {
    /// Prepend a log entry, keeping only the newest [`MAX_LOG_ENTRIES`].
    pub fn push_log(&mut self, entry: LogEntry) {
        self.logs.insert(0, entry);
        self.logs.truncate(MAX_LOG_ENTRIES);
    }
}

/// UI colour palette. Every colour lives in CSS custom properties in
/// `ui/styles.css`; the choice is stored with the other user settings so the
/// sidebar Theme control survives a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Warm charcoal surfaces with an amber accent (default).
    #[default]
    Amber,
    /// Calm neutral greys with a soft teal accent.
    Teal,
}

impl Theme {
    /// Every shipped theme, in display order.
    pub const ALL: [Theme; 2] = [Theme::Amber, Theme::Teal];

    /// Stable lowercase identifier shared with the UI (`data-theme`).
    pub fn id(self) -> &'static str {
        match self {
            Theme::Amber => "amber",
            Theme::Teal => "teal",
        }
    }
}

/// A single automation rule: watch `source`, move matching files to `destination`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// Stable unique id (used by the UI for keys and edits).
    pub id: u64,
    /// Human-readable name shown on the rule card.
    pub name: String,
    /// Folder being watched (canonicalized by the engine).
    pub source: PathBuf,
    /// Folder files are moved into (may contain YYYY/MM subfolders).
    pub destination: PathBuf,
    /// Lowercase extensions without the dot, e.g. ["jpg", "png"]. Empty = any.
    pub extensions: Vec<String>,
    /// Filename pattern constraints (all must match, case-insensitive).
    pub filename_rules: Vec<FilenameRule>,
    /// Whether the rule is active. New rules start `false` (must be previewed
    /// with a dry run before first enabling).
    pub enabled: bool,
    /// Set once [`crate::engine::Engine::preview_rule`] has produced a dry-run
    /// preview for the rule. Enabling requires this flag; editing a rule
    /// clears it (see [`Rule::mark_edited`]).
    #[serde(default)]
    pub previewed: bool,
    /// Create YYYY/MM subfolders inside the destination.
    pub date_subfolders: bool,
    /// How duplicate files are handled.
    pub duplicate_mode: DuplicateMode,
    /// Per-rule dry-run preview (no files are touched).
    pub dry_run: bool,
    /// Watch subfolders of `source` as well.
    pub recursive: bool,
}

impl Rule {
    /// Create a new rule. It starts **disabled** with conservative defaults so
    /// the user can preview it (dry run) before enabling it.
    pub fn new(
        name: impl Into<String>,
        source: impl Into<PathBuf>,
        destination: impl Into<PathBuf>,
    ) -> Self {
        Self {
            id: next_rule_id(),
            name: name.into(),
            source: source.into(),
            destination: destination.into(),
            extensions: Vec::new(),
            filename_rules: Vec::new(),
            enabled: false,
            previewed: false,
            date_subfolders: false,
            duplicate_mode: DuplicateMode::Skip,
            dry_run: false,
            recursive: true,
        }
    }

    /// Call after any material edit of a rule (source, destination, patterns,
    /// duplicate mode, ...). The rule is disabled again and must be previewed
    /// once more before it can be re-enabled.
    pub fn mark_edited(&mut self) {
        self.enabled = false;
        self.previewed = false;
    }

    /// Deterministic match test used by the engine (Batch 2).
    ///
    /// A file matches when its extension is in `extensions` (or the list is
    /// empty) and every filename pattern matches. Matching is case-insensitive.
    pub fn matches(&self, file_name: &str) -> bool {
        if !self.extensions.is_empty() {
            let ext = Path::new(file_name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !self.extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext)) {
                return false;
            }
        }
        self.filename_rules
            .iter()
            .all(|rule| rule.matches(file_name))
    }
}

/// Filename pattern used by [`Rule::matches`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilenameRule {
    /// Case-insensitive substring match.
    Contains(String),
    /// Case-insensitive prefix match.
    StartsWith(String),
    /// Case-insensitive suffix match.
    EndsWith(String),
}

impl FilenameRule {
    /// Case-insensitive test against a file name.
    pub fn matches(&self, file_name: &str) -> bool {
        let name = file_name.to_lowercase();
        match self {
            FilenameRule::Contains(p) => name.contains(&p.to_lowercase()),
            FilenameRule::StartsWith(p) => name.starts_with(&p.to_lowercase()),
            FilenameRule::EndsWith(p) => name.ends_with(&p.to_lowercase()),
        }
    }
}

/// How the engine treats an incoming file whose content already exists at the
/// destination (compared first by size, then by BLAKE3). The existing
/// original is never removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DuplicateMode {
    /// Leave the incoming duplicate untouched.
    #[default]
    Skip,
    /// Move the incoming duplicate into a `_Duplicates` subfolder of the destination.
    MoveToDuplicates,
    /// Send the incoming duplicate to the Windows Recycle Bin.
    RecycleBin,
}

/// One-click starter presets offered in the Rules tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetKind {
    Images,
    Videos,
    Documents,
    Apps,
    Archives,
}

impl PresetKind {
    /// All presets, in display order.
    pub const ALL: [PresetKind; 5] = [
        PresetKind::Images,
        PresetKind::Videos,
        PresetKind::Documents,
        PresetKind::Apps,
        PresetKind::Archives,
    ];

    /// Build a ready-to-use rule for this preset (source = user's Downloads).
    /// The rule starts disabled, like every new rule.
    pub fn rule(self) -> Rule {
        let downloads = user_profile().join("Downloads");
        let documents = user_profile().join("Documents");
        let (name, destination, extensions) = match self {
            PresetKind::Images => (
                "Images",
                user_profile().join("Pictures"),
                vec![
                    "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "bmp", "svg", "avif",
                    "tif", "tiff",
                ],
            ),
            PresetKind::Videos => (
                "Videos",
                user_profile().join("Videos"),
                vec![
                    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "3gp",
                ],
            ),
            PresetKind::Documents => (
                "Documents",
                documents.clone(),
                vec![
                    "pdf", "doc", "docx", "txt", "md", "rtf", "odt", "xls", "xlsx", "ppt", "pptx",
                    "csv", "ods", "odp",
                ],
            ),
            PresetKind::Apps => (
                "Apps & Installers",
                documents.join("Apps"),
                vec!["exe", "msi", "appx", "msix", "appxbundle", "msixbundle", "apk", "jar"],
            ),
            PresetKind::Archives => (
                "Archives",
                documents.join("Archives"),
                vec!["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso", "cab"],
            ),
        };
        let mut rule = Rule::new(name, downloads, destination);
        rule.extensions = extensions.into_iter().map(|e| e.to_string()).collect();
        rule
    }
}

/// Three one-click starter templates offered during first-run onboarding.
/// All three are created **disabled** (users preview and enable them later).
///
/// Templates are unsaved drafts, so their `id` is always `0` (the UI sends
/// `id: 0` when it adds one). Keeping it `0` also makes every snapshot
/// byte-for-byte stable: if each snapshot minted fresh ids, the UI's snapshot
/// comparison would see a change every poll and re-render the whole page.
pub fn starter_templates() -> Vec<Rule> {
    PresetKind::ALL
        .iter()
        .take(3)
        .map(|kind| {
            let mut rule = kind.rule();
            rule.id = 0;
            rule
        })
        .collect()
}

/// Largest rule id that survives every layer unchanged: TOML integers are
/// signed 64-bit (`i64`) and JSON numbers in the Tauri webview are IEEE-754
/// doubles, which represent integers exactly only up to `2^53 - 1`. Ids above
/// this would be rounded in the UI and break rule lookups.
pub const MAX_SAFE_RULE_ID: u64 = (1u64 << 53) - 1;

/// Milliseconds between the Unix epoch and 2020-01-01T00:00:00Z.
const RULE_ID_EPOCH_MS: u64 = 1_577_836_800_000;

/// Generate a unique rule id that fits in a TOML integer and in a JavaScript
/// safe integer (`<= MAX_SAFE_RULE_ID`).
///
/// Layout: milliseconds since 2020-01-01 shifted left 12 bits (room for 4096
/// ids per millisecond before spilling into the next slot), plus a process-wide
/// atomic sequence number. The millisecond base is non-decreasing and the
/// sequence number strictly increases, so the ids are strictly monotonic and
/// unique even when more than 4096 ids are requested within one millisecond.
/// Ids stay below `2^53` until the year 2095. A clock before 2020 contributes
/// 0 and ids stay unique thanks to the sequence number (which starts at 1, so
/// an id is never 0).
pub fn next_rule_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .saturating_sub(RULE_ID_EPOCH_MS);
    let base = (millis << 12) & MAX_SAFE_RULE_ID;
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let id = base.wrapping_add(seq) & MAX_SAFE_RULE_ID;
    if id == 0 {
        1
    } else {
        id
    }
}

/// Resolve the current user's profile folder (with a safe fallback).
pub fn user_profile() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Current Unix timestamp in seconds.
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `%APPDATA%\Sorta` (created on demand).
pub fn app_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(PRODUCT_NAME)
}

/// Path of the persisted configuration file.
pub fn config_path() -> PathBuf {
    app_data_dir().join(CONFIG_FILE)
}

/// Path of the backup of the last good configuration.
pub fn backup_config_path() -> PathBuf {
    app_data_dir().join(CONFIG_BACKUP_FILE)
}

/// Path of the agent-owned state file (activity log + statistics).
pub fn state_path() -> PathBuf {
    app_data_dir().join(STATE_FILE)
}

/// Path of the backup of the last good agent state.
pub fn backup_state_path() -> PathBuf {
    app_data_dir().join(STATE_BACKUP_FILE)
}

/// Ensure the app data directory exists.
pub fn ensure_app_dir() -> io::Result<PathBuf> {
    let dir = app_data_dir();
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }
    Ok(dir)
}

// ---------------------------------------------------------------------------
// Configuration loading / saving
// ---------------------------------------------------------------------------

/// Outcome of loading the configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadStatus {
    /// `config.toml` loaded normally.
    Loaded,
    /// No configuration existed yet (first run): safe defaults, onboarding due.
    FirstRun,
    /// `config.toml` was corrupt or missing and the last good backup was used.
    /// The app starts **paused in safe mode** ([`LoadStatus::needs_review`]).
    RecoveredFromBackup {
        /// Where a copy of the corrupt `config.toml` was kept (`None` if the
        /// primary was merely missing or could not be copied).
        corrupt_copy: Option<PathBuf>,
    },
    /// `config.toml` was corrupt and no usable backup existed: safe defaults
    /// (no accepted terms) in paused safe mode.
    CorruptDefaults {
        /// Where a copy of the corrupt `config.toml` was kept.
        corrupt_copy: Option<PathBuf>,
    },
}

impl LoadStatus {
    /// True when the user must review the recovered settings and explicitly
    /// resume before any file operation may run.
    pub fn needs_review(&self) -> bool {
        matches!(
            self,
            LoadStatus::RecoveredFromBackup { .. } | LoadStatus::CorruptDefaults { .. }
        )
    }
}

/// Result of [`load_config_from`] / [`load_config`].
#[derive(Debug, Clone)]
pub struct ConfigLoad {
    /// The configuration to run with (already forced to `paused = true` when
    /// recovery happened).
    pub config: AppConfig,
    /// How the configuration was obtained.
    pub status: LoadStatus,
}

impl ConfigLoad {
    /// True when the app must start in paused safe mode until the user
    /// reviews the recovered configuration and resumes.
    pub fn needs_review(&self) -> bool {
        self.status.needs_review()
    }

    /// Path of the preserved copy of the corrupt `config.toml`, if any.
    pub fn corrupt_copy(&self) -> Option<&Path> {
        match &self.status {
            LoadStatus::RecoveredFromBackup { corrupt_copy }
            | LoadStatus::CorruptDefaults { corrupt_copy } => corrupt_copy.as_deref(),
            LoadStatus::Loaded | LoadStatus::FirstRun => None,
        }
    }
}

/// What reading the primary `config.toml` produced.
enum PrimaryRead {
    Missing,
    // Boxed: the local profile fields push AppConfig past clippy's
    // large-enum-variant threshold for this short-lived parse result.
    Valid(Box<AppConfig>),
    Invalid,
}

fn read_primary(path: &Path) -> PrimaryRead {
    match fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<AppConfig>(&text) {
            Ok(config) => PrimaryRead::Valid(Box::new(config)),
            Err(err) => {
                eprintln!("Sorta: {} is corrupt: {err}", path.display());
                PrimaryRead::Invalid
            }
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => PrimaryRead::Missing,
        Err(err) => {
            eprintln!("Sorta: cannot read {}: {err}", path.display());
            PrimaryRead::Invalid
        }
    }
}

fn read_backup(path: &Path) -> Option<AppConfig> {
    match fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<AppConfig>(&text) {
            Ok(config) => Some(config),
            Err(err) => {
                eprintln!("Sorta: backup {} is unreadable: {err}", path.display());
                None
            }
        },
        Err(_) => None,
    }
}

/// Looks for an existing `config.toml.corrupt*` copy whose bytes are identical
/// to the corrupt primary, so repeated loads never pile up duplicates.
fn find_existing_copy(dir: &Path, original: &Path) -> Option<PathBuf> {
    let original_bytes = fs::read(original).ok()?;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy().into_owned();
        let is_copy = name == CONFIG_CORRUPT_PREFIX
            || name
                .strip_prefix(CONFIG_CORRUPT_PREFIX)
                .is_some_and(|rest| rest.starts_with('-'));
        if !is_copy {
            continue;
        }
        let path = entry.path();
        if fs::read(&path).ok().as_deref() == Some(original_bytes.as_slice()) {
            return Some(path);
        }
    }
    None
}

/// Keeps a byte-identical copy of the corrupt `config.toml` under a fresh
/// `config.toml.corrupt[-N]` name. Never overwrites an existing copy and never
/// touches the original file. Returns `None` if no copy could be made.
fn preserve_corrupt(dir: &Path, path: &Path) -> Option<PathBuf> {
    if let Some(existing) = find_existing_copy(dir, path) {
        return Some(existing);
    }
    for index in 0..1000u32 {
        let name = if index == 0 {
            CONFIG_CORRUPT_PREFIX.to_string()
        } else {
            format!("{CONFIG_CORRUPT_PREFIX}-{index}")
        };
        let candidate = dir.join(name);
        let mut source = match fs::File::open(path) {
            Ok(file) => file,
            Err(err) => {
                eprintln!(
                    "Sorta: could not open corrupt config {} to keep a copy: {err}",
                    path.display()
                );
                return None;
            }
        };
        // `create_new` guarantees we never overwrite an existing corrupt copy.
        let mut target = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                eprintln!(
                    "Sorta: could not keep a copy of the corrupt config: {err}"
                );
                return None;
            }
        };
        match io::copy(&mut source, &mut target) {
            Ok(_) => return Some(candidate),
            Err(err) => {
                drop(target);
                // Only removes the partial copy we just created, never the original.
                let _ = fs::remove_file(&candidate);
                eprintln!("Sorta: could not copy the corrupt config: {err}");
                return None;
            }
        }
    }
    eprintln!("Sorta: too many corrupt config copies already exist; not creating another");
    None
}

/// Load the configuration from `%APPDATA%\Sorta`.
pub fn load_config() -> ConfigLoad {
    load_config_from(&app_data_dir())
}

/// Load the configuration from `dir` (see the module docs for the policy).
///
/// * Valid `config.toml` -> [`LoadStatus::Loaded`], used as-is.
/// * Missing `config.toml` and missing backup -> [`LoadStatus::FirstRun`].
/// * Corrupt `config.toml` -> a copy is kept (never overwritten), and the
///   valid `config.toml.bak` is loaded **paused** in safe mode
///   ([`LoadStatus::RecoveredFromBackup`]). If the backup is missing or also
///   corrupt, safe defaults are used in paused safe mode
///   ([`LoadStatus::CorruptDefaults`]).
/// * `config.toml` missing but a valid backup present -> backup loaded paused
///   in safe mode.
///
/// This function never writes to `config.toml` or `config.toml.bak`; the only
/// file it may create is a new `config.toml.corrupt*` copy.
pub fn load_config_from(dir: &Path) -> ConfigLoad {
    let path = dir.join(CONFIG_FILE);
    let bak_path = dir.join(CONFIG_BACKUP_FILE);

    match read_primary(&path) {
        PrimaryRead::Valid(config) => ConfigLoad {
            config: *config,
            status: LoadStatus::Loaded,
        },
        PrimaryRead::Missing => match read_backup(&bak_path) {
            Some(mut config) => {
                // The primary vanished but a good backup exists: start paused
                // in safe mode so the user can review before anything runs.
                config.paused = true;
                ConfigLoad {
                    config,
                    status: LoadStatus::RecoveredFromBackup { corrupt_copy: None },
                }
            }
            None => ConfigLoad {
                config: AppConfig::default(),
                status: LoadStatus::FirstRun,
            },
        },
        PrimaryRead::Invalid => {
            // Keep a copy of the corrupt file; leave config.toml and
            // config.toml.bak exactly as they are on disk.
            let copy = preserve_corrupt(dir, &path);
            match read_backup(&bak_path) {
                Some(mut config) => {
                    // Recovered settings must never trigger file operations
                    // until the user reviews them and explicitly resumes.
                    config.paused = true;
                    ConfigLoad {
                        config,
                        status: LoadStatus::RecoveredFromBackup { corrupt_copy: copy },
                    }
                }
                None => {
                    let config = AppConfig {
                        paused: true,
                        ..AppConfig::default()
                    };
                    ConfigLoad {
                        config,
                        status: LoadStatus::CorruptDefaults { corrupt_copy: copy },
                    }
                }
            }
        }
    }
}

/// Persist the configuration to `%APPDATA%\Sorta` (see [`save_config_to`]).
pub fn save_config(config: &AppConfig) -> io::Result<()> {
    save_config_to(&app_data_dir(), config)
}

/// Persist the configuration atomically (write temp file, then rename).
///
/// * The current `config.toml` only replaces `config.toml.bak` when it is
///   itself a valid, loadable config. A corrupt primary is never copied over
///   the good backup.
/// * If the current `config.toml` is corrupt, a copy is kept as
///   `config.toml.corrupt*` before the new, valid config replaces it. This is
///   the explicit "resume" path: loading alone never gets here.
pub fn save_config_to(dir: &Path, config: &AppConfig) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(CONFIG_FILE);
    let bak = dir.join(CONFIG_BACKUP_FILE);
    let tmp = dir.join("config.toml.tmp");

    if let Ok(existing) = fs::read_to_string(&path) {
        if toml::from_str::<AppConfig>(&existing).is_ok() {
            if let Err(err) = fs::copy(&path, &bak) {
                eprintln!("Sorta: could not back up configuration: {err}");
            }
        } else if let Some(copy) = preserve_corrupt(dir, &path) {
            eprintln!(
                "Sorta: kept a copy of the corrupt configuration at {}",
                copy.display()
            );
        }
    }

    let text = toml::to_string_pretty(config)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Agent state loading / saving (state.toml)
// ---------------------------------------------------------------------------

/// Load the agent state from `%APPDATA%\Sorta\state.toml`.
pub fn load_agent_state() -> AgentState {
    load_agent_state_from(&app_data_dir())
}

/// Load the agent state from `dir`: `state.toml`, then `state.toml.bak`,
/// then fresh defaults. Corrupt state never affects config or safety rules.
pub fn load_agent_state_from(dir: &Path) -> AgentState {
    for name in [STATE_FILE, STATE_BACKUP_FILE] {
        let path = dir.join(name);
        match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<AgentState>(&text) {
                Ok(state) => return state,
                Err(err) => eprintln!("Sorta: ignoring unreadable {}: {err}", path.display()),
            },
            Err(_) => continue,
        }
    }
    AgentState::default()
}

/// Persist the agent state to `%APPDATA%\Sorta\state.toml`.
pub fn save_agent_state(state: &AgentState) -> io::Result<()> {
    save_agent_state_to(&app_data_dir(), state)
}

/// Persist the agent state atomically (temp file then rename) with a backup of
/// the previous valid state. Agent process only.
pub fn save_agent_state_to(dir: &Path, state: &AgentState) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(STATE_FILE);
    let bak = dir.join(STATE_BACKUP_FILE);
    let tmp = dir.join("state.toml.tmp");

    if let Ok(existing) = fs::read_to_string(&path) {
        if toml::from_str::<AgentState>(&existing).is_ok() {
            if let Err(err) = fs::copy(&path, &bak) {
                eprintln!("Sorta: could not back up agent state: {err}");
            }
        }
    }

    let text = toml::to_string_pretty(state)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Date / time helpers (no external date crate)
// ---------------------------------------------------------------------------

/// Current month key, e.g. "2026-12" (UTC-based, deterministic).
pub fn current_month_key() -> String {
    month_key_from_unix(now_unix())
}

/// Convert a Unix timestamp (seconds) into a "YYYY-MM" key.
pub fn month_key_from_unix(unix: i64) -> String {
    let (year, month, _) = civil_from_unix(unix);
    format!("{year:04}-{month:02}")
}

/// Convert a Unix timestamp (seconds) into a "YYYY/MM" path fragment used by
/// rules with `date_subfolders` enabled.
pub fn year_month_path(unix: i64) -> String {
    let (year, month, _) = civil_from_unix(unix);
    format!("{year:04}/{month:02}")
}

/// Format a Unix timestamp (seconds) as `YYYY-MM-DD HH:MM:SS UTC`.
pub fn utc_datetime_string(unix: i64) -> String {
    let (year, month, day) = civil_from_unix(unix);
    let secs_of_day = unix.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Civil calendar date (year, month, day) from a Unix timestamp.
///
/// Uses Howard Hinnant's `civil_from_days` algorithm - no date crate needed.
fn civil_from_unix(unix: i64) -> (i64, i64, i64) {
    let days = unix.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

// ---------------------------------------------------------------------------
// Shared application state
// ---------------------------------------------------------------------------

/// Current top-level view of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Dashboard,
    Rules,
    Cleanup,
    Logs,
    Settings,
    About,
}

/// A non-fatal conflict surfaced as a calm header badge (never a popup).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    /// Human-readable description (e.g. "invoice.pdf is locked by another app").
    pub message: String,
    /// Unix timestamp when the conflict was detected.
    pub unix: i64,
}

/// Information about a pending GitHub release update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    /// Release tag/version, e.g. "1.1.0".
    pub version: String,
    /// URL of the release page (opened with the `open` crate).
    pub url: String,
    /// Short release notes.
    pub notes: String,
}

/// Ephemeral agent-side runtime state (never persisted; rebuilt on launch).
#[derive(Debug, Clone, Default)]
pub struct UiState {
    /// Currently visible tab.
    pub active_tab: Tab,
    /// Most recently organized file (drives the header pill + Undo).
    pub last_organized: Option<LogEntry>,
    /// Active non-fatal conflict, if any.
    pub conflict: Option<Conflict>,
    /// Pending update info, if any.
    pub update: Option<UpdateInfo>,
    /// Whether the first-run onboarding wizard should be shown.
    pub show_onboarding: bool,
    /// True when the config was recovered from backup / corrupt state and the
    /// user has not yet reviewed the settings and resumed. While true no file
    /// operation is allowed.
    pub safe_mode: bool,
}

/// Shared application state: persisted config + agent-owned state + ephemeral
/// runtime state.
///
/// Shared as `Arc<RwLock<AppState>>` between the agent's watcher threads, the
/// tray message loop, and the IPC server.
#[derive(Debug, Clone, Default)]
pub struct AppState {
    /// User settings (`config.toml`).
    pub config: AppConfig,
    /// Agent-owned activity log + statistics (`state.toml`, agent-only).
    pub agent: AgentState,
    /// Ephemeral runtime / UI state.
    pub ui: UiState,
}

impl AppState {
    /// Build the shared state from a configuration load and the agent state.
    ///
    /// A load that needed recovery puts the app into paused safe mode
    /// (`ui.safe_mode = true`, `config.paused = true`).
    pub fn from_load(load: ConfigLoad, agent: AgentState) -> Self {
        let safe_mode = load.needs_review();
        let show_onboarding = !load.config.eula_accepted();
        Self {
            config: load.config,
            agent,
            ui: UiState {
                show_onboarding,
                safe_mode,
                ..Default::default()
            },
        }
    }

    /// Single gate every file operation must pass.
    ///
    /// True only when the terms are accepted, the app is not paused, and the
    /// app is not waiting for the user to review a recovered configuration.
    pub fn file_ops_allowed(&self) -> bool {
        self.config.eula_accepted() && !self.config.paused && !self.ui.safe_mode
    }

    /// Called after the user reviewed the recovered settings and chose to
    /// resume. Clears the pause and the safe-mode gate; the caller should
    /// persist the config with [`save_config`] right afterwards.
    pub fn resume_after_review(&mut self) {
        self.config.paused = false;
        self.ui.safe_mode = false;
    }
}

// ---------------------------------------------------------------------------
// Tests (temp folders only)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-cleaning temporary directory for tests.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> io::Result<Self> {
            static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "sorta_test_{name}_{}_{n}",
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

    fn accepted_config() -> AppConfig {
        let mut cfg = AppConfig::default();
        cfg.accept_terms();
        cfg
    }

    fn sample_log(unix: i64) -> LogEntry {
        LogEntry {
            unix,
            kind: LogKind::Moved,
            from: Some(PathBuf::from(format!("C:/src/{unix}.pdf"))),
            to: Some(PathBuf::from(format!("C:/dst/{unix}.pdf"))),
            undoable: true,
            size: Some(1024),
            blake3: Some("0".repeat(64)),
        }
    }

    fn copy_names(dir: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.starts_with(CONFIG_CORRUPT_PREFIX) {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    #[test]
    fn starter_templates_are_stable_unsaved_drafts() {
        let first = starter_templates();
        let second = starter_templates();
        assert_eq!(first.len(), 3);
        assert_eq!(first, second, "snapshots must not change from poll to poll");
        for rule in &first {
            assert_eq!(rule.id, 0, "templates are unsaved drafts");
            assert!(!rule.enabled);
            assert!(!rule.previewed);
        }
    }

    // ---- 1. Corrupt config -> .bak in paused safe mode --------------------

    #[test]
    fn first_run_returns_defaults_and_blocks_file_ops() -> io::Result<()> {
        let dir = TempDir::new("first_run")?;
        let load = load_config_from(dir.path());
        assert_eq!(load.status, LoadStatus::FirstRun);
        assert!(!load.needs_review());
        assert!(!load.config.paused);
        assert!(!load.config.eula_accepted());

        let state = AppState::from_load(load, AgentState::default());
        assert!(!state.ui.safe_mode);
        assert!(!state.file_ops_allowed(), "EULA not accepted yet");
        Ok(())
    }

    #[test]
    fn valid_accepted_config_allows_file_ops() -> io::Result<()> {
        let dir = TempDir::new("valid")?;
        save_config_to(dir.path(), &accepted_config())?;

        let load = load_config_from(dir.path());
        assert_eq!(load.status, LoadStatus::Loaded);
        assert!(!load.needs_review());
        assert!(!load.config.paused);

        let state = AppState::from_load(load, AgentState::default());
        assert!(!state.ui.safe_mode);
        assert!(state.file_ops_allowed());
        Ok(())
    }

    #[test]
    fn saved_pause_is_respected_on_next_load() -> io::Result<()> {
        let dir = TempDir::new("paused")?;
        let mut cfg = accepted_config();
        cfg.paused = true;
        save_config_to(dir.path(), &cfg)?;

        let load = load_config_from(dir.path());
        assert_eq!(load.status, LoadStatus::Loaded);
        assert!(load.config.paused);
        assert!(!AppState::from_load(load, AgentState::default()).file_ops_allowed());
        Ok(())
    }

    #[test]
    fn schema_4_config_without_profile_fields_loads_with_local_profile_defaults() -> io::Result<()>
    {
        // A Batch 5 config has no profile_name / profile_picture keys and only
        // accepted terms 1.0. It must load normally (no safe mode), default the
        // local profile, and ask for the new terms version.
        let mut value = toml::Value::try_from(AppConfig::default()).map_err(io::Error::other)?;
        let table = value
            .as_table_mut()
            .ok_or_else(|| io::Error::other("config serializes as a table"))?;
        assert!(table.remove("profile_name").is_some());
        assert!(table.remove("profile_picture").is_some());
        table.insert("schema_version".to_string(), toml::Value::Integer(4));
        table.insert(
            "accepted_terms_version".to_string(),
            toml::Value::String("1.0".to_string()),
        );
        table.insert(
            "accepted_terms_unix".to_string(),
            toml::Value::Integer(1_700_000_000),
        );
        let dir = TempDir::new("schema4_profile")?;
        fs::write(
            dir.path().join(CONFIG_FILE),
            toml::to_string(&value).map_err(io::Error::other)?,
        )?;

        let load = load_config_from(dir.path());
        assert_eq!(load.status, LoadStatus::Loaded);
        assert!(!load.needs_review());
        assert_eq!(load.config.profile_name, "");
        assert!(!load.config.profile_picture);
        assert_eq!(load.config.schema_version, 4);
        assert_eq!(load.config.accepted_terms_version.as_deref(), Some("1.0"));
        assert!(
            !load.config.eula_accepted(),
            "terms 1.0 must not count as accepting terms 2.0"
        );
        let state = AppState::from_load(load, AgentState::default());
        assert!(!state.file_ops_allowed(), "the welcome screen reappears");
        Ok(())
    }

    #[test]
    fn corrupt_config_recovers_backup_in_paused_safe_mode() -> io::Result<()> {
        let dir = TempDir::new("corrupt_recover")?;
        let mut first = accepted_config();
        first.language = Language::Arabic;
        first.rules.push(Rule::new("Docs", "C:/src", "C:/dst"));
        save_config_to(dir.path(), &first)?; // config.toml = first

        let mut second = first.clone();
        second.language = Language::English;
        save_config_to(dir.path(), &second)?; // config.toml = second, .bak = first

        let config_path = dir.path().join(CONFIG_FILE);
        let bak_path = dir.path().join(CONFIG_BACKUP_FILE);
        let good_backup = fs::read(&bak_path)?;
        assert!(
            toml::from_str::<AppConfig>(&String::from_utf8_lossy(&good_backup)).is_ok(),
            "precondition: backup must be valid"
        );

        // Corrupt the primary config file (invalid UTF-8 + broken TOML).
        let corrupt: Vec<u8> = b"\x00\xff this is [not valid toml = ".to_vec();
        fs::write(&config_path, &corrupt)?;

        let load = load_config_from(dir.path());
        let copy_from_status = match &load.status {
            LoadStatus::RecoveredFromBackup {
                corrupt_copy: Some(copy),
            } => copy.clone(),
            other => {
                return Err(io::Error::other(format!(
                    "expected RecoveredFromBackup with a copy, got {other:?}"
                )));
            }
        };
        assert!(copy_from_status.starts_with(dir.path()));
        assert_eq!(load.corrupt_copy(), Some(copy_from_status.as_path()));

        // Recovered from the good backup, forced paused + review needed.
        assert!(load.needs_review());
        assert!(load.config.paused, "recovered config must start paused");
        assert_eq!(load.config.language, Language::Arabic);
        assert_eq!(load.config.rules.len(), 1);
        assert!(load.config.eula_accepted());

        // Loader never rewrote the corrupt config or the good backup.
        assert_eq!(fs::read(&config_path)?, corrupt, "config.toml untouched");
        assert_eq!(fs::read(&bak_path)?, good_backup, "backup untouched");

        // A byte-identical copy of the corrupt file was kept.
        assert_eq!(fs::read(&copy_from_status)?, corrupt);

        // Safe mode blocks every file operation even though the EULA is accepted.
        let state = AppState::from_load(load, AgentState::default());
        assert!(state.ui.safe_mode);
        assert!(state.config.paused);
        assert!(!state.file_ops_allowed(), "no file operations in safe mode");
        Ok(())
    }

    #[test]
    fn corrupt_copy_is_not_overwritten_by_later_corruption() -> io::Result<()> {
        let dir = TempDir::new("corrupt_unique")?;
        let mut cfg = accepted_config();
        cfg.paused = false;
        save_config_to(dir.path(), &cfg)?;
        save_config_to(dir.path(), &cfg)?; // create a backup

        let config_path = dir.path().join(CONFIG_FILE);
        let corrupt_a = b"first corrupt content [[[".to_vec();
        let corrupt_b = b"second, different corruption !!!".to_vec();

        fs::write(&config_path, &corrupt_a)?;
        let first = load_config_from(dir.path());
        let copy_a = first
            .corrupt_copy()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("no corrupt copy for first corruption"))?;

        // Loading the same corrupt bytes again reuses the existing copy.
        let again = load_config_from(dir.path());
        assert_eq!(again.corrupt_copy(), Some(copy_a.as_path()));
        assert_eq!(copy_names(dir.path())?.len(), 1);

        // A different corruption gets its own copy; the first copy survives.
        fs::write(&config_path, &corrupt_b)?;
        let second = load_config_from(dir.path());
        let copy_b = second
            .corrupt_copy()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("no corrupt copy for second corruption"))?;
        assert_ne!(copy_a, copy_b);
        assert_eq!(fs::read(&copy_a)?, corrupt_a, "older copy must be intact");
        assert_eq!(fs::read(&copy_b)?, corrupt_b);
        assert_eq!(fs::read(&config_path)?, corrupt_b);
        assert_eq!(copy_names(dir.path())?.len(), 2);
        Ok(())
    }

    #[test]
    fn corrupt_config_without_backup_uses_paused_defaults() -> io::Result<()> {
        let dir = TempDir::new("corrupt_no_bak")?;
        let config_path = dir.path().join(CONFIG_FILE);
        let corrupt = b"not toml at all {{{{".to_vec();
        fs::write(&config_path, &corrupt)?;

        let load = load_config_from(dir.path());
        let copy = match &load.status {
            LoadStatus::CorruptDefaults {
                corrupt_copy: Some(copy),
            } => copy.clone(),
            other => {
                return Err(io::Error::other(format!(
                    "expected CorruptDefaults with a copy, got {other:?}"
                )));
            }
        };
        assert!(load.needs_review());
        assert!(load.config.paused);
        assert!(!load.config.eula_accepted());
        assert_eq!(fs::read(&config_path)?, corrupt, "corrupt file untouched");
        assert_eq!(fs::read(&copy)?, corrupt, "copy kept");

        let state = AppState::from_load(load, AgentState::default());
        assert!(state.ui.safe_mode);
        assert!(!state.file_ops_allowed());
        Ok(())
    }

    #[test]
    fn corrupt_config_with_corrupt_backup_uses_paused_defaults() -> io::Result<()> {
        let dir = TempDir::new("both_corrupt")?;
        let config_path = dir.path().join(CONFIG_FILE);
        let bak_path = dir.path().join(CONFIG_BACKUP_FILE);
        let corrupt_a = b"primary corrupt".to_vec();
        let corrupt_b = b"backup corrupt".to_vec();
        fs::write(&config_path, &corrupt_a)?;
        fs::write(&bak_path, &corrupt_b)?;

        let load = load_config_from(dir.path());
        assert!(matches!(load.status, LoadStatus::CorruptDefaults { .. }));
        assert!(load.config.paused);
        assert_eq!(fs::read(&config_path)?, corrupt_a);
        assert_eq!(fs::read(&bak_path)?, corrupt_b, "corrupt backup untouched");
        Ok(())
    }

    #[test]
    fn missing_config_with_valid_backup_starts_paused_in_safe_mode() -> io::Result<()> {
        let dir = TempDir::new("missing_primary")?;
        let mut first = accepted_config();
        first.quiet_mode = true;
        save_config_to(dir.path(), &first)?;
        let mut second = first.clone();
        second.quiet_mode = false;
        save_config_to(dir.path(), &second)?; // .bak = first (quiet)
        fs::remove_file(dir.path().join(CONFIG_FILE))?;

        let load = load_config_from(dir.path());
        assert_eq!(
            load.status,
            LoadStatus::RecoveredFromBackup { corrupt_copy: None }
        );
        assert!(load.config.paused);
        assert!(load.config.quiet_mode);
        assert!(!AppState::from_load(load, AgentState::default()).file_ops_allowed());
        Ok(())
    }

    #[test]
    fn review_then_resume_persists_and_preserves_backup_and_corrupt_copy() -> io::Result<()> {
        let dir = TempDir::new("resume")?;
        let mut first = accepted_config();
        first.quiet_mode = true;
        save_config_to(dir.path(), &first)?;
        let mut second = first.clone();
        second.quiet_mode = false;
        save_config_to(dir.path(), &second)?; // .bak = first (quiet_mode = true)

        let config_path = dir.path().join(CONFIG_FILE);
        let bak_path = dir.path().join(CONFIG_BACKUP_FILE);
        let good_backup = fs::read(&bak_path)?;
        let corrupt = b"\x00not valid config".to_vec();
        fs::write(&config_path, &corrupt)?;

        // Load -> safe mode.
        let load = load_config_from(dir.path());
        let corrupt_copy = load
            .corrupt_copy()
            .map(Path::to_path_buf)
            .ok_or_else(|| io::Error::other("expected corrupt copy"))?;
        let mut state = AppState::from_load(load, AgentState::default());
        assert!(!state.file_ops_allowed());

        // User reviewed the settings and resumes.
        state.resume_after_review();
        assert!(!state.ui.safe_mode);
        assert!(!state.config.paused);
        assert!(state.file_ops_allowed());

        save_config_to(dir.path(), &state.config)?;

        // The good backup and the corrupt copy were not clobbered.
        assert_eq!(fs::read(&bak_path)?, good_backup, "good backup preserved");
        assert_eq!(fs::read(&corrupt_copy)?, corrupt, "corrupt copy preserved");

        // config.toml is now valid and loads without safe mode.
        let text = fs::read_to_string(&config_path)?;
        assert!(toml::from_str::<AppConfig>(&text).is_ok());
        let reloaded = load_config_from(dir.path());
        assert_eq!(reloaded.status, LoadStatus::Loaded);
        assert!(!reloaded.needs_review());
        assert!(!reloaded.config.paused);
        assert!(reloaded.config.quiet_mode);
        assert!(AppState::from_load(reloaded, AgentState::default()).file_ops_allowed());
        Ok(())
    }

    #[test]
    fn saving_recovered_config_without_resuming_keeps_safe_mode_paused() -> io::Result<()> {
        let dir = TempDir::new("save_while_paused")?;
        let cfg = accepted_config();
        save_config_to(dir.path(), &cfg)?;
        save_config_to(dir.path(), &cfg)?; // .bak exists
        fs::write(dir.path().join(CONFIG_FILE), b"corrupt!")?;

        let load = load_config_from(dir.path());
        let mut state = AppState::from_load(load, AgentState::default());
        // e.g. the user changed a setting before resuming
        state.config.quiet_mode = true;
        save_config_to(dir.path(), &state.config)?;

        let reloaded = load_config_from(dir.path());
        assert_eq!(reloaded.status, LoadStatus::Loaded);
        assert!(reloaded.config.paused, "still paused until explicit resume");
        assert!(reloaded.config.quiet_mode);
        assert!(!AppState::from_load(reloaded, AgentState::default()).file_ops_allowed());
        Ok(())
    }

    #[test]
    fn save_never_backs_up_a_corrupt_primary_over_the_good_backup() -> io::Result<()> {
        let dir = TempDir::new("save_guard")?;
        let mut a = accepted_config();
        a.quiet_mode = false;
        save_config_to(dir.path(), &a)?;
        let mut b = a.clone();
        b.quiet_mode = true;
        save_config_to(dir.path(), &b)?; // config.toml = b, .bak = a

        let config_path = dir.path().join(CONFIG_FILE);
        let bak_path = dir.path().join(CONFIG_BACKUP_FILE);
        let good_backup = fs::read(&bak_path)?;

        // Primary becomes corrupt without going through load_config_from.
        let corrupt = b"corrupt primary without prior load".to_vec();
        fs::write(&config_path, &corrupt)?;

        let mut c = accepted_config();
        c.language = Language::Arabic;
        save_config_to(dir.path(), &c)?;

        // Good backup survived; corrupt primary was copied before replacement.
        assert_eq!(fs::read(&bak_path)?, good_backup);
        let copy = dir.path().join(CONFIG_CORRUPT_PREFIX);
        assert_eq!(fs::read(&copy)?, corrupt);
        let reloaded = load_config_from(dir.path());
        assert_eq!(reloaded.status, LoadStatus::Loaded);
        assert_eq!(reloaded.config.language, Language::Arabic);
        Ok(())
    }

    // ---- 2. Logs and stats live in agent-owned state.toml -----------------

    #[test]
    fn config_toml_contains_no_logs_or_stats() -> io::Result<()> {
        let dir = TempDir::new("split_config")?;
        let mut cfg = accepted_config();
        cfg.rules.push(Rule::new("Docs", "C:/src", "C:/dst"));
        save_config_to(dir.path(), &cfg)?;

        let text = fs::read_to_string(dir.path().join(CONFIG_FILE))?;
        for forbidden in [
            "stats",
            "logs",
            "duplicates_saved_bytes",
            "cleaned_this_month_bytes",
            "files_organized",
            "[[logs]]",
            "undoable",
        ] {
            assert!(
                !text.contains(forbidden),
                "config.toml must not contain `{forbidden}`:\n{text}"
            );
        }
        assert!(text.contains("schema_version"));
        assert!(text.contains("accepted_terms_version"));
        Ok(())
    }

    #[test]
    fn agent_state_roundtrips_logs_and_stats_and_caps_logs() -> io::Result<()> {
        let dir = TempDir::new("agent_state")?;
        let cfg = accepted_config();
        save_config_to(dir.path(), &cfg)?;

        let mut agent = AgentState::default();
        for i in 0..(MAX_LOG_ENTRIES as i64 + 7) {
            agent.push_log(sample_log(i));
        }
        assert_eq!(agent.logs.len(), MAX_LOG_ENTRIES, "log capped at 50");
        assert_eq!(agent.logs[0].unix, MAX_LOG_ENTRIES as i64 + 6, "newest first");
        assert_eq!(agent.logs[MAX_LOG_ENTRIES - 1].unix, 7, "oldest 7 dropped");
        agent.stats.files_organized = 42;
        agent.stats.duplicates_saved_bytes = 123_456;
        agent.stats.month_key = "2026-12".to_string();

        save_agent_state_to(dir.path(), &agent)?;
        assert!(dir.path().join(STATE_FILE).exists());
        let loaded = load_agent_state_from(dir.path());
        assert_eq!(loaded, agent);

        // State lives beside the config, never inside it.
        let state_text = fs::read_to_string(dir.path().join(STATE_FILE))?;
        for forbidden in [
            "accepted_terms",
            "cleanup_enabled",
            "quiet_mode",
            "cleanup_folders",
            "rules",
        ] {
            assert!(
                !state_text.contains(forbidden),
                "state.toml must not contain `{forbidden}`:\n{state_text}"
            );
        }
        assert!(state_text.contains("logs"));
        assert!(state_text.contains("stats"));

        // Saving config afterwards does not disturb the agent state.
        let mut cfg2 = cfg.clone();
        cfg2.quiet_mode = true;
        save_config_to(dir.path(), &cfg2)?;
        assert_eq!(load_agent_state_from(dir.path()), agent);

        // And config.toml still carries no logs/stats after state writes.
        let config_text = fs::read_to_string(dir.path().join(CONFIG_FILE))?;
        assert!(!config_text.contains("logs"));
        assert!(!config_text.contains("duplicates_saved_bytes"));
        Ok(())
    }

    #[test]
    fn agent_state_falls_back_to_backup_then_defaults() -> io::Result<()> {
        let dir = TempDir::new("state_backup")?;

        let mut older = AgentState::default();
        older.stats.files_organized = 7;
        older.push_log(sample_log(1));
        save_agent_state_to(dir.path(), &older)?;

        let mut newer = AgentState::default();
        newer.stats.files_organized = 8;
        newer.push_log(sample_log(2));
        save_agent_state_to(dir.path(), &newer)?; // .bak = older

        assert_eq!(load_agent_state_from(dir.path()), newer);

        // Corrupt the primary state file -> backup is used.
        fs::write(dir.path().join(STATE_FILE), b"broken state {{{")?;
        assert_eq!(load_agent_state_from(dir.path()), older);

        // Corrupt the backup too -> fresh defaults (never an error loop).
        fs::write(dir.path().join(STATE_BACKUP_FILE), b"broken backup {{{")?;
        assert_eq!(load_agent_state_from(dir.path()), AgentState::default());
        Ok(())
    }

    #[test]
    fn cleanup_days_clamp_to_minimum() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.effective_cleanup_days(), DEFAULT_CLEANUP_AGE_DAYS);
        cfg.cleanup_after_days = 1;
        assert_eq!(cfg.effective_cleanup_days(), MIN_CLEANUP_AGE_DAYS);
        cfg.cleanup_after_days = 90;
        assert_eq!(cfg.effective_cleanup_days(), 90);
    }

    #[test]
    fn utc_datetime_string_known_values() {
        assert_eq!(utc_datetime_string(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_datetime_string(1_700_000_000), "2023-11-14 22:13:20 UTC");
    }

    #[test]
    fn rule_ids_are_unique_and_fit_in_a_toml_integer() {
        let ids: Vec<u64> = (0..5000).map(|_| next_rule_id()).collect();
        let unique: std::collections::HashSet<u64> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len());
        for id in ids {
            assert_ne!(id, 0);
            assert!(
                i64::try_from(id).is_ok(),
                "rule id {id} does not fit in a TOML integer"
            );
            // The Tauri webview receives ids as JSON numbers (IEEE-754
            // doubles); anything above 2^53 - 1 would be rounded there.
            assert!(
                id <= MAX_SAFE_RULE_ID,
                "rule id {id} does not fit in a JavaScript safe integer"
            );
            assert_eq!(id as f64 as u64, id, "rule id {id} is not exact as f64");
        }
    }

    #[test]
    fn new_rule_ids_survive_a_json_round_trip_exactly() -> io::Result<()> {
        // Regression: ids used to be microsecond timestamps shifted left by
        // 8 bits (~4.6e17), which a JavaScript client rounds to a nearby
        // double, so the UI could no longer address the rule it just created.
        let rule = Rule::new("Images", "C:\\In", "C:\\Out");
        assert!(rule.id <= MAX_SAFE_RULE_ID);
        let json = serde_json::to_string(&rule).map_err(io::Error::other)?;
        let parsed: Rule = serde_json::from_str(&json).map_err(io::Error::other)?;
        assert_eq!(parsed.id, rule.id);
        Ok(())
    }

    #[test]
    fn rule_ids_round_trip_through_toml() -> io::Result<()> {
        // Regression: ids larger than i64::MAX were written by `toml` as
        // unsigned integers that `toml` then refused to read back.
        let dir = TempDir::new("rule_id_round_trip")?;
        let mut rule = Rule::new("PDFs", "C:/src", "C:/dst");
        rule.extensions = vec!["pdf".to_string()];
        let mut config = accepted_config();
        config.rules = vec![rule];
        save_config_to(dir.path(), &config)?;
        let loaded = load_config_from(dir.path());
        assert_eq!(loaded.status, LoadStatus::Loaded);
        assert_eq!(loaded.config, config);
        Ok(())
    }
}
