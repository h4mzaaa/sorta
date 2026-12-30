//! The Sorta agent: the only process that touches user files or writes
//! `config.toml`, `state.toml` and the journal.
//!
//! # Modes
//!
//! `sorta.exe` (no arguments) starts the **agent** (this module). `sorta.exe
//! --ui` starts the separate UI process, which never opens user files or
//! settings directly: it talks to the agent over the user-restricted named
//! pipe in [`crate::ipc`]. The agent starts the UI process on demand
//! ([`UiControl::launch`]) or asks a running UI process to come forward
//! ([`UiControl::signal_focus`]).
//!
//! # What the agent runs
//!
//! * a pure-Rust Win32 **message loop** on the main thread that owns the tray
//!   icon ([`crate::tray`]) and reacts to its menu and left-click events;
//! * a **worker thread** (`sorta-agent`) that runs crash recovery once file
//!   operations are allowed, keeps a [`FolderWatcher`] in sync with the
//!   enabled rules, organizes new files through the engine and runs the
//!   opt-in weekly cleanup when it is due;
//! * the **IPC server** thread (`sorta-ipc`), plus one short-lived
//!   `sorta-ipc-conn` thread per connected UI client.
//!
//! # Persistence and failure policy
//!
//! * Loading a configuration never writes `config.toml`: a corrupt file is
//!   preserved and the last good backup is loaded **paused in safe mode**
//!   ([`Agent::new`]); nothing is organized until the user reviews it and
//!   sends [`Request::ResumeAfterReview`].
//! * Requests that change settings go through [`Agent::mutate`]: the change is
//!   applied to a copy of the state, the copy is written atomically (temp
//!   file + rename with a backup of the previous good file) and only then
//!   committed in memory. If writing fails, the in-memory state is left
//!   untouched and the request fails.
//! * File operations driven by the watcher, Undo and cleanup persist their
//!   results best-effort; a failed write is logged and surfaced as a non-fatal
//!   `conflict` instead of undoing a file operation that already happened.
//! * The agent never enables "Start with Windows" by itself. Auto-start only
//!   changes when the user sends [`Request::SetAutoStart`] (HKCU `Run`, current
//!   user) and is turned off by [`Request::FactoryReset`].
//! * Update checks are opt-in and off by default. The only network contact is
//!   the blocking HTTPS request to the GitHub Releases API on the updater's
//!   background thread; nothing is ever downloaded or executed. The release
//!   page opened by [`Request::OpenReleasePage`] must pass the updater's
//!   official-page allowlist.
//!
//! # Threading
//!
//! All shared state lives in `Arc<RwLock<AppState>>`. Lock order is always
//! **state lock first, then the cleanup-preview cache**; no code takes the
//! state lock while holding the preview cache. [`AutoStartControl::is_enabled`]
//! is called while the state lock is held (snapshots report the current
//! registry state), so implementations must be quick and must not call back
//! into the agent.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs;
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use auto_launch::{AutoLaunch, WindowsEnableMode};
use crossbeam_channel::RecvTimeoutError;
use muda::MenuEvent;
use serde::{Deserialize, Serialize};
use tray_icon::TrayIconEvent;
use widestring::U16CString;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE, HWND,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostMessageW, TranslateMessage, MSG, WM_APP,
};

use crate::cleaner::{Cleaner, CleanupError, CleanupPreview};
use crate::config::{
    self, load_agent_state_from, load_config_from, now_unix, save_agent_state_to, save_config_to,
    AgentState, AppConfig, AppState, Conflict, LogKind, Rule, UiState, MIN_CLEANUP_AGE_DAYS,
    PRODUCT_NAME, SCHEMA_VERSION, TERMS_VERSION,
};
use crate::engine::{
    Engine, EngineError, ProcessOutcome, SystemBackend, UndoOutcome, DEFAULT_STABILITY_WINDOW,
};
use crate::i18n::{
    cleanup_summary, moved_message, recycled_message, tr, update_available_message, MsgKey,
};
use crate::ipc::{
    CleanupRunDto, ErrorCode, LoadKind, Request, Response, Snapshot, UndoOutcomeDto,
    PROTOCOL_VERSION,
};
use crate::journal::Journal;
use crate::notices;
use crate::profile;
use crate::safety::{norm_key, sanitize_imported_rules, validate_rule, ProtectedRoots};
use crate::tray::{action_for_icon_event, action_for_menu_id, Tray, TrayAction, TrayView};
use crate::updater::{self, UpdateOutcome, Updater};
use crate::watcher::{watched_folders, FolderWatcher, WatchEvent};

/// Application id used by Windows toast notifications.
const NOTIFY_APP_ID: &str = "com.h4mzaaa.sorta";

/// Toast display timeout (Windows shows "short" toasts for less than 25 s).
const TOAST_TIMEOUT_MS: u32 = 5_000;

/// How long the worker waits for watcher events before re-checking recovery
/// and the cleanup schedule.
const WORKER_POLL: Duration = Duration::from_millis(250);

/// How long the worker waits before retrying a failed watcher start.
const WATCHER_RETRY: Duration = Duration::from_secs(5);

/// How long a file restored by Undo is left alone if it lands in a watched
/// folder. The watcher reports the restore as a new arrival; without this
/// window an enabled rule would immediately move the file again and Undo
/// would look like it did nothing. Longer than the watcher debounce (400 ms)
/// plus several worker polls, short enough that a file dropped later under the
/// same name is still organized.
const UNDO_QUIET_WINDOW: Duration = Duration::from_secs(5);

/// Format tag written into exported rule files.
const RULES_EXPORT_FORMAT: &str = "sorta-rules";

/// Format version written into exported rule files.
const RULES_EXPORT_VERSION: u32 = 1;

/// Largest rules file accepted by [`Request::ImportRules`] (2 MiB).
const MAX_IMPORT_BYTES: u64 = 2 * 1024 * 1024;

/// Longest donation URL kept in settings.
const MAX_DONATION_URL_LEN: usize = 2048;

/// Longest version string accepted by [`Request::SkipUpdateVersion`].
const MAX_SKIPPED_VERSION_LEN: usize = 64;

/// Message posted to the tray's hidden window to wake the message loop after
/// state changed (`WM_APP + 1`).
pub const WM_SORTA_WAKE: u32 = WM_APP + 1;

/// Name of the mutex that keeps the agent single-instance per logon session.
pub const AGENT_MUTEX_NAME: &str = r"Local\Sorta.Agent.v1";

/// Name of the mutex that keeps the UI process single-instance.
pub const UI_MUTEX_NAME: &str = r"Local\Sorta.Ui.v1";

/// Name of the auto-reset event a running UI process creates to receive
/// "come to the front" requests from the agent.
pub const UI_FOCUS_EVENT_NAME: &str = r"Local\Sorta.Ui.Focus.v1";

// ---------------------------------------------------------------------------
// Injectable system boundaries
// ---------------------------------------------------------------------------

/// Shows short toast notifications (quiet mode is handled by the agent: this
/// is only called when a toast should actually appear).
pub trait Notifier: Send + Sync {
    /// Show a toast with `title` and `body`.
    fn notify(&self, title: &str, body: &str);
}

/// Starts or focuses the separate UI process (`sorta.exe --ui`).
pub trait UiControl: Send + Sync {
    /// Ask an already running UI process to show and focus its window.
    /// Returns `false` when no UI process is listening.
    fn signal_focus(&self) -> bool;

    /// Start the UI process.
    fn launch(&self) -> io::Result<()>;
}

/// Reads and changes "Start with Windows" (HKCU `Run`, current user only).
/// Implementations must be quick and must not call back into the agent: the
/// agent calls [`AutoStartControl::is_enabled`] while holding its state lock.
pub trait AutoStartControl: Send + Sync {
    /// True when Sorta is registered to start at sign-in.
    fn is_enabled(&self) -> bool;

    /// Enable auto-start for the current user.
    fn enable(&self) -> Result<(), String>;

    /// Remove the auto-start registration.
    fn disable(&self) -> Result<(), String>;
}

/// Production toasts via `notify-rust` (Windows toast notifications).
#[derive(Debug, Default)]
pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn notify(&self, title: &str, body: &str) {
        let shown = notify_rust::Notification::new()
            .app_id(NOTIFY_APP_ID)
            .summary(title)
            .body(body)
            .timeout(notify_rust::Timeout::Milliseconds(TOAST_TIMEOUT_MS))
            .show();
        if let Err(err) = shown {
            eprintln!("Sorta: could not show a notification: {err}");
        }
    }
}

/// Production UI control: signals the running UI process's focus event or
/// launches `sorta.exe --ui`.
pub struct SystemUi {
    exe: PathBuf,
}

impl SystemUi {
    /// Use `exe` (the current Sorta executable) for both signalling and
    /// launching the UI process.
    pub fn new(exe: PathBuf) -> Self {
        Self { exe }
    }
}

impl UiControl for SystemUi {
    fn signal_focus(&self) -> bool {
        match signal_ui_focus() {
            Ok(true) => true,
            Ok(false) => false,
            Err(err) => {
                eprintln!("Sorta: could not signal the Sorta window: {err}");
                false
            }
        }
    }

    fn launch(&self) -> io::Result<()> {
        Command::new(&self.exe).arg("--ui").spawn().map(|_| ())
    }
}

/// Production auto-start via `auto-launch`, restricted to the current user's
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry. Constructing
/// it writes nothing.
pub struct SystemAutoStart {
    inner: AutoLaunch,
}

impl SystemAutoStart {
    /// Prepare the HKCU Run entry for `exe` (no arguments). Nothing is written
    /// until [`AutoStartControl::enable`] is called.
    pub fn new(exe: &Path) -> Self {
        let exe_string = exe.to_string_lossy().into_owned();
        let no_args: &[&str] = &[];
        let inner = AutoLaunch::new(PRODUCT_NAME, &exe_string, WindowsEnableMode::CurrentUser, no_args);
        Self { inner }
    }
}

impl AutoStartControl for SystemAutoStart {
    fn is_enabled(&self) -> bool {
        match self.inner.is_enabled() {
            Ok(enabled) => enabled,
            Err(err) => {
                eprintln!("Sorta: could not read the Start with Windows setting: {err}");
                false
            }
        }
    }

    fn enable(&self) -> Result<(), String> {
        self.inner.enable().map_err(|err| err.to_string())
    }

    fn disable(&self) -> Result<(), String> {
        self.inner.disable().map_err(|err| err.to_string())
    }
}

// ---------------------------------------------------------------------------
// Options
// ---------------------------------------------------------------------------

/// Everything [`Agent::new`] needs. Tests inject fakes for every boundary;
/// production code uses [`AgentOptions::production`].
pub struct AgentOptions {
    /// Folder holding `config.toml`, `state.toml` and the journal (created if
    /// missing). Never the real `%APPDATA%\Sorta` in tests.
    pub data_dir: PathBuf,
    pub notifier: Arc<dyn Notifier>,
    pub ui: Arc<dyn UiControl>,
    pub auto_start: Arc<dyn AutoStartControl>,
    /// Shared so the worker, the IPC handlers and tests reuse one updater.
    pub updater: Arc<Updater>,
    /// Stability window passed to the engine (`None` = 500 ms default; tests
    /// pass `Some(Duration::ZERO)`).
    pub stability_window: Option<Duration>,
    /// Protected folders (`None` = the real system list; tests pass
    /// `Some(ProtectedRoots::none())`).
    pub protected_roots: Option<ProtectedRoots>,
}

impl AgentOptions {
    /// Production wiring: real toasts, the real UI process launcher, the
    /// current user's HKCU Run entry, the real HTTPS updater and the system
    /// protected folders. Nothing is written and auto-start is not enabled.
    pub fn production(data_dir: PathBuf) -> Self {
        let exe = std::env::current_exe().unwrap_or_else(|err| {
            eprintln!("Sorta: could not locate the Sorta executable: {err}");
            PathBuf::from("sorta.exe")
        });
        Self {
            data_dir,
            notifier: Arc::new(SystemNotifier),
            ui: Arc::new(SystemUi::new(exe.clone())),
            auto_start: Arc::new(SystemAutoStart::new(&exe)),
            updater: Arc::new(Updater::new()),
            stability_window: None,
            protected_roots: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A failed request, mapped to an IPC [`Response::Error`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentError {
    /// The Terms of Use have not been accepted yet.
    EulaRequired,
    /// `what` (for example `rule 42` or `the rules file C:\x`) does not exist.
    NotFound(String),
    /// The rule must be previewed before it can be enabled.
    NotPreviewed(u64),
    /// Rule validation failed; the strings are human-readable problems.
    Validation(Vec<String>),
    /// Not allowed right now (safe mode, stale preview, bad link, ...).
    Blocked(String),
    /// A file, settings or network-adjacent operation failed.
    Io(String),
    /// The request itself made no sense.
    BadRequest(String),
    /// Unexpected internal problem.
    Internal(String),
}

impl AgentError {
    /// Machine-readable code for [`Response::Error`].
    pub fn code(&self) -> ErrorCode {
        match self {
            AgentError::EulaRequired => ErrorCode::EulaRequired,
            AgentError::NotFound(_) => ErrorCode::NotFound,
            AgentError::NotPreviewed(_) => ErrorCode::NotPreviewed,
            AgentError::Validation(_) => ErrorCode::Validation,
            AgentError::Blocked(_) => ErrorCode::Blocked,
            AgentError::Io(_) => ErrorCode::Io,
            AgentError::BadRequest(_) => ErrorCode::BadRequest,
            AgentError::Internal(_) => ErrorCode::Internal,
        }
    }

    /// Human-readable message for [`Response::Error`].
    pub fn message(&self) -> String {
        match self {
            AgentError::EulaRequired => {
                "the Terms of Use have not been accepted yet".to_string()
            }
            AgentError::NotFound(what) => format!("{what} was not found"),
            AgentError::NotPreviewed(id) => format!(
                "rule {id} must be previewed with a dry run before it can be enabled"
            ),
            AgentError::Validation(issues) => issues.join("; "),
            AgentError::Blocked(reason) => reason.clone(),
            AgentError::Io(message) => message.clone(),
            AgentError::BadRequest(message) => message.clone(),
            AgentError::Internal(message) => message.clone(),
        }
    }

    /// Turn this error into the IPC error reply.
    pub fn into_response(self) -> Response {
        Response::error(self.code(), self.message())
    }
}

impl From<EngineError> for AgentError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::RuleNotFound(id) => AgentError::NotFound(format!("rule {id}")),
            EngineError::NotPreviewed(id) => AgentError::NotPreviewed(id),
            EngineError::EulaNotAccepted => AgentError::EulaRequired,
            EngineError::Validation(issues) => {
                AgentError::Validation(issues.into_iter().map(|issue| issue.message).collect())
            }
            EngineError::Io(message) => AgentError::Io(message),
        }
    }
}

impl From<CleanupError> for AgentError {
    fn from(err: CleanupError) -> Self {
        match err {
            CleanupError::EulaNotAccepted => AgentError::EulaRequired,
            CleanupError::PreviewOutOfDate => AgentError::Blocked(err.to_string()),
        }
    }
}

/// What [`Agent::mutate`] has to persist before committing a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Persist {
    None,
    /// `config.toml` only.
    Config,
    /// `state.toml` only.
    State,
    /// `config.toml`, then `state.toml`.
    Both,
}

// ---------------------------------------------------------------------------
// Agent
// ---------------------------------------------------------------------------

/// The agent core: shared state, engine, cleaner, system boundaries and the
/// background worker.
pub struct Agent {
    data_dir: PathBuf,
    shared: Arc<RwLock<AppState>>,
    engine: Engine,
    cleaner: Cleaner,
    notifier: Arc<dyn Notifier>,
    ui: Arc<dyn UiControl>,
    auto_start: Arc<dyn AutoStartControl>,
    updater: Arc<Updater>,
    load_kind: LoadKind,
    /// True once crash recovery completed (or found nothing to do) while file
    /// operations were allowed.
    recovery_done: AtomicBool,
    /// Bumped after every change that affects the watched folders or rules;
    /// the worker refreshes its watcher when it sees a new value.
    rules_generation: AtomicU64,
    /// The preview the user is about to confirm. Lock order: state lock
    /// first, then this mutex.
    last_cleanup_preview: Mutex<Option<CleanupPreview>>,
    /// Normalized paths recently restored by Undo, with the instant of the
    /// restore: the watcher's echo of a restore into a watched folder is
    /// ignored for [`UNDO_QUIET_WINDOW`] so an enabled rule does not undo the
    /// Undo. Lock order: state lock first, then this mutex.
    recently_restored: Mutex<Vec<(String, Instant)>>,
    /// HWND (as `usize`) of the tray's hidden window, or 0 before the tray
    /// exists / after it is gone.
    tray_waker: AtomicUsize,
    shutdown: Arc<AtomicBool>,
    worker_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Agent {
    /// Load the configuration and agent state from `options.data_dir` (never
    /// writing `config.toml` or `state.toml` while loading) and build the
    /// agent. Call [`Agent::start_worker`] to begin watching and organizing.
    pub fn new(options: AgentOptions) -> io::Result<Arc<Self>> {
        let AgentOptions {
            data_dir,
            notifier,
            ui,
            auto_start,
            updater,
            stability_window,
            protected_roots,
        } = options;
        fs::create_dir_all(&data_dir)?;
        let protected = protected_roots.unwrap_or_else(ProtectedRoots::system);

        let loaded = load_config_from(&data_dir);
        if let Some(copy) = loaded.corrupt_copy() {
            eprintln!(
                "Sorta: kept a copy of the corrupt configuration at {}",
                copy.display()
            );
        }
        if loaded.needs_review() {
            eprintln!(
                "Sorta: configuration recovered; starting in paused safe mode until reviewed."
            );
        }
        let load_kind = LoadKind::from(&loaded.status);
        let agent_state = load_agent_state_from(&data_dir);
        let state = AppState::from_load(loaded, agent_state);

        let engine = Engine::with_parts(
            Journal::new(&data_dir),
            Box::new(SystemBackend),
            protected.clone(),
            stability_window.unwrap_or(DEFAULT_STABILITY_WINDOW),
        );
        let cleaner = Cleaner::with_parts(
            Journal::new(&data_dir),
            Box::new(SystemBackend),
            protected,
        );

        Ok(Arc::new(Self {
            data_dir,
            shared: Arc::new(RwLock::new(state)),
            engine,
            cleaner,
            notifier,
            ui,
            auto_start,
            updater,
            load_kind,
            recovery_done: AtomicBool::new(false),
            rules_generation: AtomicU64::new(0),
            last_cleanup_preview: Mutex::new(None),
            recently_restored: Mutex::new(Vec::new()),
            tray_waker: AtomicUsize::new(0),
            shutdown: Arc::new(AtomicBool::new(false)),
            worker_handle: Mutex::new(None),
        }))
    }

    /// The folder holding `config.toml`, `state.toml` and the journal.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    // -- Lock helpers (poisoning is recovered: a panicked thread never leaves
    //    a half-written draft because drafts are committed with one store) --

    fn read_state(&self) -> RwLockReadGuard<'_, AppState> {
        self.shared
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_state(&self) -> RwLockWriteGuard<'_, AppState> {
        self.shared
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn preview_cache(&self) -> MutexGuard<'_, Option<CleanupPreview>> {
        self.last_cleanup_preview
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // -- Persistence --

    fn save_config_file(&self, state: &AppState) -> Result<(), AgentError> {
        save_config_to(&self.data_dir, &state.config)
            .map_err(|err| AgentError::Io(format!("could not save settings: {err}")))
    }

    fn save_state_file(&self, state: &AppState) -> Result<(), AgentError> {
        save_agent_state_to(&self.data_dir, &state.agent)
            .map_err(|err| AgentError::Io(format!("could not save activity data: {err}")))
    }

    /// Apply `change` to a copy of the state, persist what it asks for, and
    /// only then commit the copy in memory. On a persistence error nothing is
    /// committed. With [`Persist::Both`] the configuration is saved first
    /// (fatal on error) and the activity data second (the configuration and
    /// the in-memory state are still committed, and the error is returned
    /// afterwards so the user learns that activity data was not saved).
    fn mutate<T>(
        &self,
        change: impl FnOnce(&mut AppState) -> Result<(T, Persist), AgentError>,
    ) -> Result<T, AgentError> {
        let mut guard = self.write_state();
        let mut draft = guard.clone();
        let (value, persist) = change(&mut draft)?;
        let mut deferred: Option<AgentError> = None;
        match persist {
            Persist::None => {}
            Persist::Config => self.save_config_file(&draft)?,
            Persist::State => self.save_state_file(&draft)?,
            Persist::Both => {
                self.save_config_file(&draft)?;
                if let Err(err) = self.save_state_file(&draft) {
                    deferred = Some(err);
                }
            }
        }
        *guard = draft;
        drop(guard);
        self.notify_ui_changed();
        match deferred {
            Some(err) => Err(err),
            None => Ok(value),
        }
    }

    /// Persist the result of an action that already changed files on disk
    /// (organize, undo, cleanup). A failed write cannot undo the file
    /// operation, so it is logged and surfaced as a non-fatal conflict.
    fn persist_live_best_effort(&self, state: &mut AppState, persist: Persist) {
        let config_result = match persist {
            Persist::Config | Persist::Both => self.save_config_file(state),
            Persist::None | Persist::State => Ok(()),
        };
        let state_result = match persist {
            Persist::State | Persist::Both => self.save_state_file(state),
            Persist::None | Persist::Config => Ok(()),
        };
        if let Some(err) = config_result.err().or_else(|| state_result.err()) {
            let message = err.message();
            eprintln!("Sorta: {message}");
            state.ui.conflict = Some(Conflict {
                message: format!("Sorta could not save its data: {message}"),
                unix: now_unix(),
            });
        }
    }

    // -- Snapshots --

    /// Build a snapshot from `state`, taking the auto-start flag as given.
    fn snapshot_from(&self, state: &AppState, auto_start: bool) -> Snapshot {
        Snapshot {
            protocol_version: PROTOCOL_VERSION,
            version: env!("CARGO_PKG_VERSION").to_string(),
            app_data_dir: self.data_dir.clone(),
            config: state.config.clone(),
            logs: state.agent.logs.clone(),
            stats: state.agent.stats.clone(),
            safe_mode: state.ui.safe_mode,
            show_onboarding: state.ui.show_onboarding,
            file_ops_allowed: state.file_ops_allowed(),
            cleanup_confirmed: Cleaner::is_confirmed(state),
            cleanup_due: Cleaner::is_due(state, now_unix()),
            last_organized: state.ui.last_organized.clone(),
            conflict: state.ui.conflict.clone(),
            update: state.ui.update.clone(),
            watched_folders: watched_folders(state, self.engine.protected()),
            auto_start,
            load_status: self.load_kind,
            terms_version: TERMS_VERSION.to_string(),
            terms_accepted: state.config.eula_accepted(),
            starter_templates: config::starter_templates(),
        }
    }

    /// Build a snapshot while the caller holds the state lock. Reads the
    /// current auto-start registration (see the trait note: it must not call
    /// back into the agent).
    fn snapshot_in(&self, state: &AppState) -> Snapshot {
        let auto_start = self.auto_start.is_enabled();
        self.snapshot_from(state, auto_start)
    }

    /// The full current state.
    pub fn snapshot(&self) -> Snapshot {
        let auto_start = self.auto_start.is_enabled();
        let state = self.read_state();
        self.snapshot_from(&state, auto_start)
    }

    fn ok(&self) -> Response {
        Response::Ok {
            snapshot: Box::new(self.snapshot()),
        }
    }

    /// What the tray should currently display.
    pub fn tray_view(&self) -> TrayView {
        let state = self.read_state();
        let language = state.config.language;
        let status_key = if state.config.paused {
            MsgKey::StatusPaused
        } else {
            MsgKey::StatusActive
        };
        TrayView {
            language,
            paused: state.config.paused,
            quiet_mode: state.config.quiet_mode,
            safe_mode: state.ui.safe_mode,
            tooltip: format!("{} - {}", PRODUCT_NAME, tr(language, status_key)),
        }
    }

    // -- IPC entry point --

    /// Handle one request from the UI process. Never panics: failures become
    /// [`Response::Error`].
    pub fn handle(&self, request: Request) -> Response {
        match self.dispatch(request) {
            Ok(response) => response,
            Err(err) => err.into_response(),
        }
    }

    fn dispatch(&self, request: Request) -> Result<Response, AgentError> {
        match request {
            Request::Ping => Ok(Response::Pong {
                protocol_version: PROTOCOL_VERSION,
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
            Request::Focus => {
                self.focus_or_launch_ui();
                Ok(self.ok())
            }
            Request::GetSnapshot => Ok(Response::Snapshot {
                snapshot: Box::new(self.snapshot()),
            }),
            Request::AcceptTerms => self.accept_terms(),
            Request::SetProfileName { name } => self.set_profile_name(name),
            Request::SetProfilePicture { path } => self.set_profile_picture(&path),
            Request::RemoveProfilePicture => self.remove_profile_picture(),
            Request::GetProfilePicture => self.get_profile_picture(),
            Request::GetNotices => Ok(Response::Notices {
                third_party: notices::THIRD_PARTY_NOTICES.to_string(),
                cairo_license: notices::CAIRO_LICENSE.to_string(),
                supporters: notices::supporters(),
            }),
            Request::SaveConfig { config } => self.save_config_request(*config),
            Request::ResumeAfterReview => self.resume_after_review(),
            Request::UpsertRule { rule } => self.upsert_rule(*rule),
            Request::DeleteRule { rule_id } => self.delete_rule(rule_id),
            Request::SetRuleEnabled { rule_id, enabled } => {
                self.set_rule_enabled_request(rule_id, enabled)
            }
            Request::ReorderRules { rule_ids } => self.reorder_rules(rule_ids),
            Request::PreviewRule { rule_id } => self.preview_rule_request(rule_id),
            Request::UndoLast => self.undo_request(None),
            Request::UndoEntry { index } => self.undo_request(Some(index)),
            Request::PreviewCleanup => self.preview_cleanup(),
            Request::ConfirmCleanup { fingerprint } => self.confirm_cleanup(&fingerprint),
            Request::RunCleanupNow => Ok(self.run_cleanup(false)),
            Request::ImportRules { path } => self.import_rules(&path),
            Request::ExportRules { path } => self.export_rules(&path),
            Request::CheckForUpdates => self.check_for_updates(),
            Request::SkipUpdateVersion { version } => self.skip_update_version(&version),
            Request::OpenReleasePage => self.open_release_page(),
            Request::OpenDonationPage => self.open_donation_page(),
            Request::OpenAppFolder => self.open_app_folder(),
            Request::OpenRecycleBin => {
                open_external("shell:RecycleBinFolder", "the Recycle Bin")?;
                Ok(self.ok())
            }
            Request::SetAutoStart { enabled } => self.set_auto_start(enabled),
            Request::FactoryReset => self.factory_reset(),
        }
    }

    // -- Terms and settings --

    fn accept_terms(&self) -> Result<Response, AgentError> {
        self.mutate(|state| {
            if state.config.eula_accepted() {
                // Idempotent: keep the original acceptance time.
                state.ui.show_onboarding = false;
                return Ok(((), Persist::None));
            }
            state.config.accept_terms();
            state.ui.show_onboarding = false;
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    // -- Local profile --

    fn set_profile_name(&self, name: String) -> Result<Response, AgentError> {
        let name = profile::validate_profile_name(&name)?;
        self.mutate(|state| {
            state.config.profile_name = name;
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    fn set_profile_picture(&self, path: &Path) -> Result<Response, AgentError> {
        let had_picture = self.read_state().config.profile_picture;
        profile::save_profile_picture(&self.data_dir, path)?;
        let saved = self.mutate(|state| {
            state.config.profile_picture = true;
            Ok(((), Persist::Config))
        });
        if saved.is_err() && !had_picture {
            // Do not leave an unreferenced picture behind when the setting
            // could not be saved.
            let _ = profile::remove_picture(&self.data_dir);
        }
        saved?;
        Ok(self.ok())
    }

    fn remove_profile_picture(&self) -> Result<Response, AgentError> {
        profile::remove_picture(&self.data_dir)?;
        self.mutate(|state| {
            state.config.profile_picture = false;
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    fn get_profile_picture(&self) -> Result<Response, AgentError> {
        let enabled = self.read_state().config.profile_picture;
        let image = if enabled {
            profile::read_picture_base64(&self.data_dir)?
        } else {
            None
        };
        Ok(Response::ProfilePicture { image })
    }

    fn save_config_request(&self, incoming: AppConfig) -> Result<Response, AgentError> {
        let donation = sanitize_donation_url(incoming.donation_url.as_deref());
        let days = incoming
            .cleanup_after_days
            .clamp(MIN_CLEANUP_AGE_DAYS, 3650);
        self.mutate(|state| {
            let previous_days = state.config.effective_cleanup_days();
            let previous_folders = state.config.cleanup_folders.clone();

            // Only the user-editable fields are taken from the request. Terms
            // acceptance, rules, last cleanup time, the confirmed cleanup
            // fingerprint, the skipped version and the local profile stay
            // agent-owned.
            state.config.language = incoming.language;
            state.config.theme = incoming.theme;
            state.config.quiet_mode = incoming.quiet_mode;
            // Safe mode always keeps file operations paused until the user
            // reviews the recovered settings and resumes explicitly.
            state.config.paused = if state.ui.safe_mode {
                true
            } else {
                incoming.paused
            };
            state.config.global_dry_run = incoming.global_dry_run;
            state.config.cleanup_enabled = incoming.cleanup_enabled;
            state.config.cleanup_folders = incoming.cleanup_folders;
            state.config.cleanup_after_days = days;
            state.config.update_check_enabled = incoming.update_check_enabled;
            state.config.donation_url = donation;
            state.config.schema_version = SCHEMA_VERSION;

            if !state.config.update_check_enabled {
                state.ui.update = None;
            }
            if previous_days != state.config.effective_cleanup_days()
                || previous_folders != state.config.cleanup_folders
            {
                // A pending preview describes the old cleanup settings.
                *self.preview_cache() = None;
            }
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    fn resume_after_review(&self) -> Result<Response, AgentError> {
        self.mutate(|state| {
            if state.ui.safe_mode {
                state.resume_after_review();
                Ok(((), Persist::Config))
            } else {
                Ok(((), Persist::None))
            }
        })?;
        Ok(self.ok())
    }

    // -- Rules --

    fn upsert_rule(&self, incoming: Rule) -> Result<Response, AgentError> {
        self.mutate(|state| {
            let stored = if incoming.id == 0 {
                let mut rule = incoming.clone();
                rule.id = unique_rule_id(state);
                // New rules always start disabled and must be previewed.
                rule.enabled = false;
                rule.previewed = false;
                state.config.rules.push(rule.clone());
                rule
            } else {
                let existing = state
                    .config
                    .rules
                    .iter_mut()
                    .find(|rule| rule.id == incoming.id)
                    .ok_or_else(|| AgentError::NotFound(format!("rule {}", incoming.id)))?;
                let material = material_change(existing, &incoming);
                let mut rule = incoming.clone();
                // Enabling only happens through SetRuleEnabled, which checks
                // the preview gate. A material edit disables the rule and
                // requires a fresh preview; other edits keep both flags.
                rule.enabled = if material { false } else { existing.enabled };
                rule.previewed = if material { false } else { existing.previewed };
                rule.id = existing.id;
                *existing = rule.clone();
                rule
            };
            let issues = validate_rule(&stored, self.engine.protected());
            if !issues.is_empty() {
                return Err(AgentError::Validation(
                    issues.into_iter().map(|issue| issue.message).collect(),
                ));
            }
            Ok(((), Persist::Config))
        })?;
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        Ok(self.ok())
    }

    fn delete_rule(&self, rule_id: u64) -> Result<Response, AgentError> {
        self.mutate(|state| {
            let index = state
                .config
                .rules
                .iter()
                .position(|rule| rule.id == rule_id)
                .ok_or_else(|| AgentError::NotFound(format!("rule {rule_id}")))?;
            state.config.rules.remove(index);
            Ok(((), Persist::Config))
        })?;
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        Ok(self.ok())
    }

    fn set_rule_enabled_request(&self, rule_id: u64, enabled: bool) -> Result<Response, AgentError> {
        self.mutate(|state| {
            self.engine.set_rule_enabled(state, rule_id, enabled)?;
            Ok(((), Persist::Config))
        })?;
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        Ok(self.ok())
    }

    fn reorder_rules(&self, rule_ids: Vec<u64>) -> Result<Response, AgentError> {
        self.mutate(|state| {
            let existing: HashSet<u64> = state.config.rules.iter().map(|rule| rule.id).collect();
            let requested: HashSet<u64> = rule_ids.iter().copied().collect();
            let valid = rule_ids.len() == state.config.rules.len()
                && requested.len() == rule_ids.len()
                && existing == requested;
            if !valid {
                return Err(AgentError::BadRequest(
                    "the new rule order must list every existing rule exactly once".to_string(),
                ));
            }
            let mut reordered: Vec<Rule> = Vec::with_capacity(state.config.rules.len());
            for id in &rule_ids {
                if let Some(rule) = state.config.rules.iter().find(|rule| rule.id == *id) {
                    reordered.push(rule.clone());
                }
            }
            state.config.rules = reordered;
            Ok(((), Persist::Config))
        })?;
        // Rule order is priority; refresh the watcher's copy of the rules.
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        Ok(self.ok())
    }

    fn preview_rule_request(&self, rule_id: u64) -> Result<Response, AgentError> {
        let (report, snapshot) = self.mutate(|state| {
            let report = self.engine.preview_rule(state, rule_id)?;
            let snapshot = self.snapshot_in(state);
            Ok(((report, snapshot), Persist::Config))
        })?;
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        Ok(Response::RulePreview {
            snapshot: Box::new(snapshot),
            report,
        })
    }

    // -- Undo --

    fn undo_request(&self, index: Option<usize>) -> Result<Response, AgentError> {
        let mut guard = self.write_state();
        let outcome = match index {
            Some(index) => self.engine.undo_entry(&mut guard, index),
            None => self.engine.undo_last(&mut guard),
        };
        if !matches!(outcome, UndoOutcome::Blocked { .. }) {
            refresh_last_organized(&mut guard);
            self.persist_live_best_effort(&mut guard, Persist::State);
        }
        // Remember where the file was restored while still holding the state
        // lock: the worker takes the same lock before organizing watcher
        // events, so it cannot move the file before the quiet window starts.
        if let UndoOutcome::Restored { to, .. } = &outcome {
            self.remember_restored(to);
        }
        let snapshot = self.snapshot_in(&guard);
        drop(guard);
        self.notify_ui_changed();
        Ok(Response::Undo {
            snapshot: Box::new(snapshot),
            outcome: UndoOutcomeDto::from(&outcome),
        })
    }

    /// Record a path restored by Undo so the watcher's echo of that restore is
    /// not organized again straight away.
    fn remember_restored(&self, path: &Path) {
        let now = Instant::now();
        let mut guard = self
            .recently_restored
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|(_, at)| now.saturating_duration_since(*at) < UNDO_QUIET_WINDOW);
        guard.push((norm_key(path), now));
    }

    /// Drop watcher candidates that are echoes of a recent Undo restore. The
    /// entry stays for the whole quiet window (not consumed by the first
    /// event) so repeated notifications for the same restore are all ignored.
    fn without_recent_restores(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let now = Instant::now();
        let mut guard = self
            .recently_restored
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|(_, at)| now.saturating_duration_since(*at) < UNDO_QUIET_WINDOW);
        if guard.is_empty() {
            return paths.to_vec();
        }
        paths
            .iter()
            .filter(|path| {
                let key = norm_key(path);
                !guard.iter().any(|(restored, _)| restored == &key)
            })
            .cloned()
            .collect()
    }

    // -- Cleanup --

    fn preview_cleanup(&self) -> Result<Response, AgentError> {
        let mut guard = self.write_state();
        let preview = self.cleaner.preview(&mut guard, now_unix())?;
        *self.preview_cache() = Some(preview.clone());
        // Previewing records first-seen times for newly discovered files.
        self.persist_live_best_effort(&mut guard, Persist::State);
        let snapshot = self.snapshot_in(&guard);
        drop(guard);
        self.notify_ui_changed();
        Ok(Response::CleanupPreview {
            snapshot: Box::new(snapshot),
            preview,
        })
    }

    fn confirm_cleanup(&self, fingerprint: &str) -> Result<Response, AgentError> {
        let fingerprint = fingerprint.to_string();
        self.mutate(|state| {
            let preview = self.preview_cache().clone().ok_or_else(|| {
                AgentError::Blocked(
                    "there is no cleanup preview to confirm; preview cleanup again".to_string(),
                )
            })?;
            if preview.fingerprint != fingerprint {
                return Err(AgentError::Blocked(
                    "this cleanup preview is out of date; preview cleanup again".to_string(),
                ));
            }
            self.cleaner.confirm(state, &preview)?;
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    /// Run cleanup now (not scheduled). Returns the IPC reply.
    pub fn run_cleanup_now(&self) -> Response {
        self.run_cleanup(false)
    }

    fn run_cleanup(&self, scheduled: bool) -> Response {
        let mut guard = self.write_state();
        let now = now_unix();
        let run = if scheduled {
            self.cleaner.run_if_due(&mut guard, now)
        } else {
            self.cleaner.run(&mut guard, now)
        };
        let executed = run.executed();
        if executed {
            // Any executed run supersedes a pending preview.
            *self.preview_cache() = None;
            self.persist_live_best_effort(&mut guard, Persist::Both);
        }
        let snapshot = self.snapshot_in(&guard);
        let quiet = guard.config.quiet_mode;
        let language = guard.config.language;
        drop(guard);
        if executed {
            if !quiet && !run.recycled.is_empty() {
                self.notifier.notify(
                    PRODUCT_NAME,
                    &cleanup_summary(language, run.recycled.len() as u64, run.bytes),
                );
            }
            self.notify_ui_changed();
        }
        Response::CleanupRun {
            snapshot: Box::new(snapshot),
            run: CleanupRunDto::from(&run),
        }
    }

    // -- Updates --

    fn check_for_updates(&self) -> Result<Response, AgentError> {
        let outcome = self.run_update_check()?;
        self.after_update_outcome(&outcome);
        Ok(Response::Update {
            snapshot: Box::new(self.snapshot()),
            outcome,
        })
    }

    /// Run one blocking check on the updater's own background thread and wait
    /// for it. With update checks disabled this makes no network contact.
    fn run_update_check(&self) -> Result<UpdateOutcome, AgentError> {
        let handle = self.updater.spawn_check(&self.shared).map_err(|err| {
            AgentError::Io(format!("could not start the update check: {err}"))
        })?;
        match handle.join() {
            Ok(outcome) => Ok(outcome),
            Err(_) => Ok(UpdateOutcome::Failed {
                message: "the update check stopped unexpectedly".to_string(),
            }),
        }
    }

    /// After a check that produced an offer: wake the tray and (unless quiet
    /// mode is on) show one toast. Only called with update checks enabled.
    fn after_update_outcome(&self, outcome: &UpdateOutcome) {
        let Some(info) = outcome.available() else {
            return;
        };
        let (enabled, quiet, language, offered) = {
            let state = self.read_state();
            (
                state.config.update_check_enabled,
                state.config.quiet_mode,
                state.config.language,
                state
                    .ui
                    .update
                    .as_ref()
                    .map(|pending| pending.version == info.version)
                    .unwrap_or(false),
            )
        };
        if !enabled || !offered {
            return;
        }
        self.notify_ui_changed();
        if !quiet {
            self.notifier.notify(
                PRODUCT_NAME,
                &update_available_message(language, &info.version),
            );
        }
    }

    fn skip_update_version(&self, version: &str) -> Result<Response, AgentError> {
        let version = version.trim();
        let valid = !version.is_empty()
            && version.len() <= MAX_SKIPPED_VERSION_LEN
            && version
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
        if !valid {
            return Err(AgentError::BadRequest(
                "the version to skip is not a valid version".to_string(),
            ));
        }
        let version = version.to_string();
        self.mutate(|state| {
            updater::skip_version(state, &version);
            Ok(((), Persist::Config))
        })?;
        Ok(self.ok())
    }

    fn open_release_page(&self) -> Result<Response, AgentError> {
        let url = {
            let state = self.read_state();
            state.ui.update.as_ref().map(|info| info.url.clone())
        };
        let url = url.ok_or_else(|| {
            AgentError::Blocked("there is no offered update to open".to_string())
        })?;
        // Defence in depth: only the official release page of this repository
        // is ever opened, even if the stored offer were somehow wrong.
        if !updater::is_allowed_release_page(&url) {
            return Err(AgentError::Blocked(
                "the offered update link is not an official Sorta release page".to_string(),
            ));
        }
        open_external(&url, "the release page")?;
        Ok(self.ok())
    }

    // -- Shell helpers --

    fn open_donation_page(&self) -> Result<Response, AgentError> {
        let raw = {
            let state = self.read_state();
            state.config.donation_url.clone()
        };
        let url = sanitize_donation_url(raw.as_deref()).ok_or_else(|| {
            AgentError::Blocked("no donation link is configured".to_string())
        })?;
        open_external(&url, "the donation page")?;
        Ok(self.ok())
    }

    fn open_app_folder(&self) -> Result<Response, AgentError> {
        fs::create_dir_all(&self.data_dir).map_err(|err| {
            AgentError::Io(format!("could not create the Sorta app folder: {err}"))
        })?;
        let folder = self.data_dir.to_string_lossy().into_owned();
        open_external(&folder, "the Sorta app folder")?;
        Ok(self.ok())
    }

    // -- Auto-start --

    fn set_auto_start(&self, enabled: bool) -> Result<Response, AgentError> {
        let result = if enabled {
            self.auto_start.enable()
        } else {
            self.auto_start.disable()
        };
        result.map_err(|err| {
            AgentError::Io(format!(
                "could not change the Start with Windows setting: {err}"
            ))
        })?;
        // Report what the registry (or the injected fake) actually says.
        let actual = self.auto_start.is_enabled();
        Ok(Response::AutoStart {
            snapshot: Box::new(self.snapshot()),
            enabled: actual,
        })
    }

    // -- Factory reset --

    fn factory_reset(&self) -> Result<Response, AgentError> {
        // Turn auto-start off first so a failed reset cannot leave a
        // half-reset app that still starts at sign-in.
        let disable_result = self.auto_start.disable();
        let reset_result = self.mutate(|state| {
            *state = AppState {
                config: AppConfig::default(),
                agent: AgentState::default(),
                ui: UiState {
                    show_onboarding: true,
                    ..UiState::default()
                },
            };
            Ok(((), Persist::Both))
        });
        // The local profile folder (optional picture) is deleted as part of
        // every reset, even when another step below reports a problem.
        let profile_result = profile::remove_profile_dir(&self.data_dir);
        // Whatever happened, no stale preview or watcher may survive.
        *self.preview_cache() = None;
        self.rules_generation.fetch_add(1, Ordering::SeqCst);
        reset_result?;
        let mut failure: Option<String> = None;
        if let Err(err) = disable_result {
            failure = Some(format!(
                "settings were reset, but Start with Windows could not be turned off: {err}"
            ));
        }
        if let Err(err) = profile_result {
            let message = format!(
                "settings were reset, but the local profile could not be deleted: {}",
                err.message()
            );
            if failure.is_none() {
                failure = Some(message);
            } else {
                eprintln!("Sorta: {message}");
            }
        }
        if let Some(message) = failure {
            {
                let mut guard = self.write_state();
                guard.ui.conflict = Some(Conflict {
                    message: message.clone(),
                    unix: now_unix(),
                });
            }
            self.notify_ui_changed();
            return Err(AgentError::Io(message));
        }
        Ok(self.ok())
    }

    // -- Rules files --

    fn import_rules(&self, path: &Path) -> Result<Response, AgentError> {
        let candidates = read_import_file(path)?;
        let sanitized = sanitize_imported_rules(candidates, self.engine.protected());
        let rejected = sanitized.rejected;
        let accepted_candidates = sanitized.accepted;

        let (added, snapshot) = self.mutate(|state| {
            let mut added: Vec<Rule> = Vec::with_capacity(accepted_candidates.len());
            for candidate in &accepted_candidates {
                let mut rule = candidate.clone();
                // Fresh ids, guaranteed not to collide with existing rules;
                // imported rules always arrive disabled and unpreviewed.
                rule.id = unique_rule_id(state);
                rule.enabled = false;
                rule.previewed = false;
                state.config.rules.push(rule.clone());
                added.push(rule);
            }
            let persist = if added.is_empty() {
                Persist::None
            } else {
                Persist::Config
            };
            let snapshot = self.snapshot_in(state);
            Ok(((added, snapshot), persist))
        })?;
        if !added.is_empty() {
            self.rules_generation.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Response::Imported {
            snapshot: Box::new(snapshot),
            accepted: added,
            rejected,
        })
    }

    fn export_rules(&self, path: &Path) -> Result<Response, AgentError> {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase());
        let format = match extension.as_deref() {
            Some("json") => "json",
            Some("toml") => "toml",
            _ => {
                return Err(AgentError::BadRequest(
                    "the rules file name must end in .toml or .json".to_string(),
                ))
            }
        };
        if path.file_name().is_none() {
            return Err(AgentError::BadRequest(
                "the rules file name must end in .toml or .json".to_string(),
            ));
        }
        let (rules, snapshot) = {
            let state = self.read_state();
            (state.config.rules.clone(), self.snapshot_in(&state))
        };
        let count = rules.len();
        let export = RulesExport {
            format: RULES_EXPORT_FORMAT,
            version: RULES_EXPORT_VERSION,
            rules: &rules,
        };
        let text = match format {
            "json" => serde_json::to_string_pretty(&export).map_err(|err| {
                AgentError::Internal(format!("could not encode the rules as JSON: {err}"))
            })?,
            _ => toml::to_string_pretty(&export).map_err(|err| {
                AgentError::Internal(format!("could not encode the rules as TOML: {err}"))
            })?,
        };
        fs::write(path, text)
            .map_err(|err| AgentError::Io(format!("could not write {}: {err}", path.display())))?;
        Ok(Response::Exported {
            snapshot: Box::new(snapshot),
            path: path.to_path_buf(),
            count,
        })
    }

    // -- Organizing (worker) --

    /// Organize the given candidate paths through the engine. Paths that were
    /// reported while file operations were gated (paused, safe mode, terms
    /// not accepted) are left alone: only changes that arrive while
    /// organizing is allowed are moved.
    fn organize_paths(&self, paths: &[PathBuf]) {
        // A file that Undo just put back into a watched folder is not a new
        // arrival: leave it where the user restored it.
        let paths = self.without_recent_restores(paths);
        if paths.is_empty() {
            return;
        }
        let paths = paths.as_slice();
        let mut toasts: Vec<(String, String)> = Vec::new();
        let changed = {
            let mut guard = self.write_state();
            if !guard.file_ops_allowed() {
                return;
            }
            let mut any_change = false;
            for path in paths {
                match self.engine.organize_file(&mut guard, path) {
                    ProcessOutcome::Moved(info) => {
                        any_change = true;
                        if !guard.config.quiet_mode {
                            let language = guard.config.language;
                            let file = file_label(&info.source);
                            let destination = destination_label(
                                &guard.config.rules,
                                info.rule_id,
                                &info.destination,
                            );
                            toasts.push((
                                PRODUCT_NAME.to_string(),
                                moved_message(language, &file, &destination),
                            ));
                        }
                    }
                    ProcessOutcome::DuplicateRecycled { source, .. } => {
                        any_change = true;
                        if !guard.config.quiet_mode {
                            let language = guard.config.language;
                            let file = file_label(&source);
                            toasts.push((
                                PRODUCT_NAME.to_string(),
                                recycled_message(language, &file),
                            ));
                        }
                    }
                    // Dry runs, skipped files and failures are already
                    // recorded by the engine (logs/statistics/conflict).
                    _ => {}
                }
            }
            if any_change {
                refresh_last_organized(&mut guard);
                self.persist_live_best_effort(&mut guard, Persist::State);
            }
            any_change
        };
        if changed {
            self.notify_ui_changed();
        }
        for (title, body) in toasts {
            self.notifier.notify(&title, &body);
        }
    }

    // -- Worker --

    /// Start the background worker thread (`sorta-agent`). Calling it again
    /// while the worker is running does nothing.
    pub fn start_worker(self: &Arc<Self>) -> io::Result<()> {
        let mut guard = self
            .worker_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return Ok(());
        }
        let agent = Arc::clone(self);
        let handle = thread::Builder::new()
            .name("sorta-agent".to_string())
            .spawn(move || agent.worker_loop())?;
        *guard = Some(handle);
        Ok(())
    }

    /// Ask the worker to stop and wait for it. Returns `true` when the worker
    /// exited cleanly (or was never started).
    pub fn join_worker(&self) -> bool {
        let handle = {
            let mut guard = self
                .worker_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        match handle {
            Some(handle) => handle.join().is_ok(),
            None => true,
        }
    }

    /// Ask the worker and the message loop to stop.
    pub fn request_shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }

    /// True once shutdown was requested.
    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Shared flag the IPC server polls to stop accepting connections.
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    fn worker_loop(self: Arc<Self>) {
        self.startup_update_check();

        let mut watcher: Option<FolderWatcher> = None;
        let mut seen_generation: u64 = self.rules_generation.load(Ordering::SeqCst);
        let mut reload = true;
        let mut retry_after: Option<Instant> = None;

        while !self.is_shutting_down() {
            self.try_recovery();

            let generation = self.rules_generation.load(Ordering::SeqCst);
            if generation != seen_generation {
                seen_generation = generation;
                reload = true;
            }
            self.sync_watcher(&mut watcher, reload, &mut retry_after);
            reload = false;

            match watcher.as_ref() {
                Some(active) => match active.recv_timeout(WORKER_POLL) {
                    Ok(WatchEvent::Changed(paths)) | Ok(WatchEvent::Rescan(paths)) => {
                        self.organize_paths(&paths);
                    }
                    Ok(WatchEvent::Error(message)) => {
                        eprintln!("Sorta: folder watcher error: {message}");
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        eprintln!("Sorta: the folder watcher stopped; restarting it shortly");
                        watcher = None;
                        retry_after = Some(Instant::now() + WATCHER_RETRY);
                    }
                },
                None => thread::sleep(WORKER_POLL),
            }

            self.maybe_scheduled_cleanup();
        }
    }

    /// Start, refresh or retry the folder watcher according to `reload` and
    /// the rules generation.
    fn sync_watcher(
        &self,
        watcher: &mut Option<FolderWatcher>,
        reload: bool,
        retry_after: &mut Option<Instant>,
    ) {
        if reload {
            *retry_after = None;
            if let Some(existing) = watcher.as_mut() {
                let refreshed = {
                    let state = self.read_state();
                    existing.refresh(&state)
                };
                match refreshed {
                    Ok(()) => return,
                    Err(err) => {
                        eprintln!(
                            "Sorta: could not apply the rule changes to the folder watcher: {err}"
                        );
                        // Drop it and try to start a fresh watcher right away.
                        *watcher = None;
                    }
                }
            }
        }
        if watcher.is_some() {
            return;
        }
        if let Some(deadline) = *retry_after {
            if Instant::now() < deadline {
                return;
            }
        }
        let started = {
            let state = self.read_state();
            FolderWatcher::start(&state, self.engine.protected())
        };
        match started {
            Ok(new_watcher) => {
                *watcher = Some(new_watcher);
                *retry_after = None;
            }
            Err(err) => {
                eprintln!("Sorta: {err}");
                *retry_after = Some(Instant::now() + WATCHER_RETRY);
            }
        }
    }

    /// Finish any interrupted operation recorded in the journal, once file
    /// operations are allowed. While the app is gated (terms not accepted,
    /// paused, safe mode) nothing is touched and the check repeats later.
    fn try_recovery(&self) {
        if self.recovery_done.load(Ordering::SeqCst) {
            return;
        }
        let mut guard = self.write_state();
        if !guard.file_ops_allowed() {
            return;
        }
        let report = self.engine.recover(&mut guard);
        if let Some(error) = report.error {
            // Keep recovery_done false: the journal is still readable, so a
            // later pass may succeed.
            eprintln!("Sorta: could not finish recovery from the journal: {error}");
            return;
        }
        let changed = !report.outcomes.is_empty() || report.compacted;
        if changed {
            refresh_last_organized(&mut guard);
            self.persist_live_best_effort(&mut guard, Persist::State);
        }
        self.recovery_done.store(true, Ordering::SeqCst);
        drop(guard);
        if changed {
            self.notify_ui_changed();
        }
    }

    fn maybe_scheduled_cleanup(&self) {
        let due = {
            let state = self.read_state();
            state.file_ops_allowed() && Cleaner::is_due(&state, now_unix())
        };
        if due {
            let response = self.run_cleanup(true);
            if let Response::CleanupRun { run, .. } = response {
                if run.executed {
                    eprintln!("Sorta: scheduled cleanup ran");
                }
            }
        }
    }

    /// Opt-in startup check: only runs when the user enabled update checks.
    /// With checks disabled this returns without spawning a thread or touching
    /// the network.
    fn startup_update_check(&self) {
        let enabled = {
            let state = self.read_state();
            state.config.update_check_enabled
        };
        if !enabled {
            return;
        }
        match self.run_update_check() {
            Ok(outcome) => self.after_update_outcome(&outcome),
            Err(err) => eprintln!("Sorta: {}", err.message()),
        }
    }

    // -- Tray-facing API --

    /// Pause or resume organizing. Unpausing is refused in safe mode until the
    /// recovered settings are reviewed with [`Request::ResumeAfterReview`].
    pub fn set_paused(&self, paused: bool) -> Result<Snapshot, AgentError> {
        self.mutate(|state| {
            if !paused && state.ui.safe_mode {
                return Err(AgentError::Blocked(
                    "review the recovered settings and resume before unpausing".to_string(),
                ));
            }
            state.config.paused = paused;
            Ok(((), Persist::Config))
        })?;
        Ok(self.snapshot())
    }

    /// Turn quiet mode on or off (suppresses toasts while organizing goes on).
    pub fn set_quiet_mode(&self, quiet: bool) -> Result<Snapshot, AgentError> {
        self.mutate(|state| {
            state.config.quiet_mode = quiet;
            Ok(((), Persist::Config))
        })?;
        Ok(self.snapshot())
    }

    /// Show and focus the Sorta window, starting the UI process when no UI is
    /// running.
    pub fn focus_or_launch_ui(&self) {
        if self.ui.signal_focus() {
            return;
        }
        if let Err(err) = self.ui.launch() {
            eprintln!("Sorta: could not start the Sorta window process: {err}");
        }
    }

    /// Perform a tray action. Returns `true` when the message loop should
    /// exit (only [`TrayAction::Exit`]).
    pub fn handle_tray_action(&self, action: TrayAction) -> bool {
        match action {
            TrayAction::Open => self.focus_or_launch_ui(),
            TrayAction::TogglePause => {
                let paused = self.read_state().config.paused;
                if let Err(err) = self.set_paused(!paused) {
                    eprintln!("Sorta: {}", err.message());
                    self.focus_or_launch_ui();
                }
            }
            TrayAction::ToggleQuiet => {
                let quiet = self.read_state().config.quiet_mode;
                if let Err(err) = self.set_quiet_mode(!quiet) {
                    eprintln!("Sorta: {}", err.message());
                }
            }
            TrayAction::RunCleanupNow => match self.run_cleanup(false) {
                Response::CleanupRun { run, .. } if run.executed => {}
                Response::Error { message, .. } => {
                    eprintln!("Sorta: {message}");
                    self.focus_or_launch_ui();
                }
                // Blocked (for example, cleanup was never previewed and
                // confirmed): open the window so the user sees why.
                _ => self.focus_or_launch_ui(),
            },
            TrayAction::OpenRecycleBin => {
                if let Err(err) = open_external("shell:RecycleBinFolder", "the Recycle Bin") {
                    eprintln!("Sorta: {}", err.message());
                }
            }
            TrayAction::Exit => {
                self.request_shutdown();
                return true;
            }
        }
        false
    }

    // -- Message-loop wakeups --

    /// Register the tray's hidden window as the wake-up target. Called on the
    /// message-loop thread once the tray exists.
    pub fn set_tray_waker(&self, hwnd: isize) {
        self.tray_waker.store(hwnd as usize, Ordering::SeqCst);
    }

    /// Forget the wake-up target (before the tray is dropped).
    pub fn clear_tray_waker(&self) {
        self.tray_waker.store(0, Ordering::SeqCst);
    }

    /// Wake the message loop so the tray re-reads the current state.
    fn notify_ui_changed(&self) {
        let raw = self.tray_waker.load(Ordering::SeqCst);
        if raw == 0 {
            return;
        }
        let hwnd = raw as HWND;
        // SAFETY: `hwnd` is the tray icon's hidden window handle registered by
        // the message-loop thread and cleared before the tray is dropped.
        // PostMessageW only queues a message to that window and does not
        // dereference the handle; a failure (for example a closing window) is
        // deliberately ignored.
        unsafe {
            PostMessageW(hwnd, WM_SORTA_WAKE, 0, 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// Keep the newest undoable move in `ui.last_organized`.
fn refresh_last_organized(state: &mut AppState) {
    state.ui.last_organized = state
        .agent
        .logs
        .iter()
        .find(|entry| {
            entry.undoable
                && entry.kind == LogKind::Moved
                && entry.from.is_some()
                && entry.to.is_some()
        })
        .cloned();
}

/// True when `incoming` changes anything that affects which files are touched
/// or how. Renaming a rule does not count; enabling is handled separately.
fn material_change(existing: &Rule, incoming: &Rule) -> bool {
    existing.source != incoming.source
        || existing.destination != incoming.destination
        || existing.extensions != incoming.extensions
        || existing.filename_rules != incoming.filename_rules
        || existing.date_subfolders != incoming.date_subfolders
        || existing.duplicate_mode != incoming.duplicate_mode
        || existing.dry_run != incoming.dry_run
        || existing.recursive != incoming.recursive
}

/// A fresh rule id that is not zero and not used by any rule in `state`.
fn unique_rule_id(state: &AppState) -> u64 {
    loop {
        let id = config::next_rule_id();
        if id != 0 && !state.config.rules.iter().any(|rule| rule.id == id) {
            return id;
        }
    }
}

/// File name for toast messages, falling back to the full path.
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

/// Human-friendly destination for toast messages: the rule's destination
/// folder name when available, else the moved file's parent folder name,
/// else the full destination path.
fn destination_label(rules: &[Rule], rule_id: u64, destination: &Path) -> String {
    let rule_folder = rules
        .iter()
        .find(|rule| rule.id == rule_id)
        .and_then(|rule| rule.destination.file_name());
    let parent_folder = destination.parent().and_then(|parent| parent.file_name());
    match rule_folder.or(parent_folder) {
        Some(name) if !name.is_empty() => name.to_string_lossy().into_owned(),
        _ => destination.display().to_string(),
    }
}

/// Keep a donation URL only when it is a plain `http://` or `https://` link
/// with a non-empty host, no credentials (`@`) and no whitespace or control
/// characters. Returns the trimmed URL.
fn sanitize_donation_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DONATION_URL_LEN {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return None;
    }
    Some(trimmed.to_string())
}

/// Open an external target (`http(s)` URL, folder or shell: folder) with the
/// default Windows handler. Blocking only for the short shell hand-off.
fn open_external(target: &str, what: &str) -> Result<(), AgentError> {
    open::that(target).map_err(|err| AgentError::Io(format!("could not open {what}: {err}")))
}

// ---------------------------------------------------------------------------
// Rules import / export
// ---------------------------------------------------------------------------

/// Rules written to an export file: a tagged envelope so an unrelated TOML or
/// JSON file is not silently treated as a rules list.
#[derive(Debug, Serialize)]
struct RulesExport<'a> {
    format: &'static str,
    version: u32,
    rules: &'a [Rule],
}

#[derive(Debug, Deserialize)]
struct JsonRulesDocument {
    format: String,
    version: u32,
    rules: Vec<Rule>,
}

#[derive(Debug, Deserialize)]
struct TomlRulesDocument {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    version: Option<u32>,
    /// Defaulted so exporting zero rules still imports back cleanly (TOML has
    /// no empty `[[rules]]` table to write).
    #[serde(default)]
    rules: Vec<Rule>,
}

/// Read and parse a rules file. Only regular files up to [`MAX_IMPORT_BYTES`]
/// of valid UTF-8 are read; nothing is written or imported here.
fn read_import_file(path: &Path) -> Result<Vec<Rule>, AgentError> {
    let metadata = fs::metadata(path).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => {
            AgentError::NotFound(format!("the rules file {}", path.display()))
        }
        _ => AgentError::Io(format!("could not read {}: {err}", path.display())),
    })?;
    if !metadata.is_file() {
        return Err(AgentError::BadRequest(format!(
            "{} is not a file",
            path.display()
        )));
    }
    if metadata.len() > MAX_IMPORT_BYTES {
        return Err(AgentError::BadRequest(format!(
            "the rules file is too large ({} bytes); the limit is {MAX_IMPORT_BYTES} bytes",
            metadata.len()
        )));
    }
    let file = fs::File::open(path)
        .map_err(|err| AgentError::Io(format!("could not open {}: {err}", path.display())))?;
    // Read at most one byte past the limit so a file that grew after the
    // metadata check is still refused.
    let mut limited = file.take(MAX_IMPORT_BYTES + 1);
    let mut bytes = Vec::new();
    limited
        .read_to_end(&mut bytes)
        .map_err(|err| AgentError::Io(format!("could not read {}: {err}", path.display())))?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(AgentError::BadRequest(format!(
            "the rules file is too large; the limit is {MAX_IMPORT_BYTES} bytes"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| AgentError::BadRequest(format!("{} is not valid UTF-8", path.display())))?;
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    parse_rules_text(&text, extension.as_deref())
}

/// Parse rules text. `.json` and `.toml` choose the format explicitly; any
/// other extension is sniffed (JSON objects and arrays are tried first, then
/// TOML, so a TOML `[[rules]]` document is still recognised).
fn parse_rules_text(text: &str, extension: Option<&str>) -> Result<Vec<Rule>, AgentError> {
    match extension {
        Some("json") => parse_rules_json(text),
        Some("toml") => parse_rules_toml(text),
        _ => {
            if text.trim_start().starts_with('{') {
                parse_rules_json(text)
            } else if let Ok(rules) = parse_rules_json(text) {
                Ok(rules)
            } else {
                parse_rules_toml(text)
            }
        }
    }
}

/// Accept either a bare JSON array of rules or a Sorta rules document
/// (`{"format":"sorta-rules","version":1,"rules":[...]}`).
fn parse_rules_json(text: &str) -> Result<Vec<Rule>, AgentError> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|err| AgentError::BadRequest(format!("the rules file is not valid JSON: {err}")))?;
    match value {
        serde_json::Value::Array(_) => serde_json::from_value::<Vec<Rule>>(value).map_err(|err| {
            AgentError::BadRequest(format!(
                "the rules file does not contain valid Sorta rules: {err}"
            ))
        }),
        serde_json::Value::Object(_) => {
            let document: JsonRulesDocument =
                serde_json::from_value(value).map_err(|err| {
                    AgentError::BadRequest(format!(
                        "the rules file is not a valid Sorta rules document: {err}"
                    ))
                })?;
            check_export_header(Some(&document.format), Some(document.version))?;
            Ok(document.rules)
        }
        _ => Err(AgentError::BadRequest(
            "the rules file must contain a list of rules or a Sorta rules document".to_string(),
        )),
    }
}

/// Accept a `[[rules]]` TOML document whose `format` and `version` header
/// fields are optional but, when present, must be Sorta's.
fn parse_rules_toml(text: &str) -> Result<Vec<Rule>, AgentError> {
    let document: TomlRulesDocument = toml::from_str(text).map_err(|err| {
        AgentError::BadRequest(format!(
            "the rules file is not valid Sorta TOML rules: {err}"
        ))
    })?;
    check_export_header(document.format.as_deref(), document.version)?;
    Ok(document.rules)
}

fn check_export_header(format: Option<&str>, version: Option<u32>) -> Result<(), AgentError> {
    if let Some(format) = format {
        if format != RULES_EXPORT_FORMAT {
            return Err(AgentError::BadRequest(format!(
                "the rules file is not a Sorta rules export (expected format \"{RULES_EXPORT_FORMAT}\", found \"{format}\")"
            )));
        }
    }
    if let Some(version) = version {
        if version != RULES_EXPORT_VERSION {
            return Err(AgentError::BadRequest(format!(
                "the rules file uses unsupported version {version} (this version of Sorta reads version {RULES_EXPORT_VERSION})"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Single instance, focus event and Win32 helpers
// ---------------------------------------------------------------------------

/// Which single-instance mutex to acquire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceKind {
    /// The agent process (`sorta.exe`).
    Agent,
    /// The UI process (`sorta.exe --ui`).
    Ui,
}

impl InstanceKind {
    /// Name of the named mutex for this mode.
    pub fn mutex_name(self) -> &'static str {
        match self {
            InstanceKind::Agent => AGENT_MUTEX_NAME,
            InstanceKind::Ui => UI_MUTEX_NAME,
        }
    }
}

/// Held while this process is the primary instance of its mode. The mutex is
/// released when the guard (or the process) goes away.
pub struct InstanceGuard {
    handle: HANDLE,
}

// The guard is only ever used on the thread that created it (main), and a
// Win32 mutex handle is owned by the process, so it is safe to move it.
// SAFETY: closing the handle is valid from any thread; an unowned mutex is
// released by the OS when the handle closes.
unsafe impl Send for InstanceGuard {}

impl InstanceGuard {
    /// Try to become the single instance of `kind`. Returns `Ok(None)` when
    /// another process already holds that mode's mutex.
    pub fn acquire(kind: InstanceKind) -> io::Result<Option<Self>> {
        acquire_named_mutex(kind.mutex_name())
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is a live mutex handle returned by
        // CreateMutexW and is closed exactly once here.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// Acquire the named mutex `name` (session-local `Local\...` namespace).
fn acquire_named_mutex(name: &str) -> io::Result<Option<InstanceGuard>> {
    let wide = U16CString::from_str(name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the instance name contains a NUL character",
        )
    })?;
    // SAFETY: `wide` is a NUL-terminated UTF-16 name that outlives the call;
    // null security attributes request the default descriptor and 0 requests
    // an unowned mutex. CreateMutexW returns a new owned handle or null.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: GetLastError reads the calling thread's last error code and
    // touches no memory. It is checked immediately after CreateMutexW.
    let last = unsafe { GetLastError() };
    if last == ERROR_ALREADY_EXISTS {
        // SAFETY: `handle` is the live handle CreateMutexW just returned and
        // is not used again after being closed here.
        unsafe {
            CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(InstanceGuard { handle }))
}

/// Try to become the single UI process. Returns `Ok(None)` when a UI process
/// already exists (the caller should signal its focus event instead).
pub fn acquire_ui_instance() -> io::Result<Option<InstanceGuard>> {
    InstanceGuard::acquire(InstanceKind::Ui)
}

/// The auto-reset event a UI process creates to receive focus requests. It
/// disappears automatically when the UI process exits.
pub struct UiFocusEvent {
    handle: HANDLE,
}

// SAFETY: a Win32 event handle is process-wide; signalling and closing it are
// valid from any thread.
unsafe impl Send for UiFocusEvent {}

impl UiFocusEvent {
    /// Create (or open) the UI focus event for this logon session.
    pub fn create() -> io::Result<Self> {
        create_named_event(UI_FOCUS_EVENT_NAME)
    }

    /// Wait up to `timeout_ms` for a focus request. Returns `true` when the
    /// event was signalled (the auto-reset event consumes the signal, so one
    /// signal wakes exactly one wait), `false` on timeout, and an error for
    /// any other wait failure.
    pub fn wait(&self, timeout_ms: u32) -> io::Result<bool> {
        // SAFETY: `self.handle` is a live event handle owned by this value for
        // the duration of the call; WaitForSingleObject only observes it and
        // does not take ownership.
        let result = unsafe { WaitForSingleObject(self.handle, timeout_ms) };
        match result {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for UiFocusEvent {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is a live event handle returned by
        // CreateEventW and is closed exactly once here.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

/// Create (or open) an auto-reset, initially unsignaled event named `name`.
fn create_named_event(name: &str) -> io::Result<UiFocusEvent> {
    let wide = U16CString::from_str(name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the event name contains a NUL character",
        )
    })?;
    // SAFETY: `wide` is a NUL-terminated UTF-16 name alive for the call; null
    // security attributes request the default descriptor; 0 = auto-reset and
    // initially unsignaled. CreateEventW returns a new owned handle or null.
    let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(UiFocusEvent { handle })
}

/// Create the UI focus event (called by the UI process once it is ready to
/// receive focus requests). Provided as a free function for `main.rs`.
pub fn create_ui_focus_event() -> io::Result<UiFocusEvent> {
    UiFocusEvent::create()
}

/// Ask the running UI process to show and focus its window.
///
/// Returns `Ok(true)` when a UI process's focus event was signalled,
/// `Ok(false)` when no event exists (no UI process is running), and an error
/// for any other Win32 failure.
pub fn signal_ui_focus() -> io::Result<bool> {
    signal_named_event(UI_FOCUS_EVENT_NAME)
}

/// Open and signal the event `name`. Returns `Ok(false)` when it does not
/// exist.
fn signal_named_event(name: &str) -> io::Result<bool> {
    let wide = U16CString::from_str(name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the event name contains a NUL character",
        )
    })?;
    // SAFETY: `wide` is a NUL-terminated UTF-16 name alive for the call.
    // OpenEventW returns an owned handle or null and writes nothing.
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, wide.as_ptr()) };
    if handle.is_null() {
        // SAFETY: GetLastError reads the calling thread's last error code and
        // touches no memory. It is checked immediately after OpenEventW.
        let code = unsafe { GetLastError() };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    // SAFETY: `handle` is a live event handle opened with EVENT_MODIFY_STATE,
    // which is the access SetEvent requires.
    let ok = unsafe { SetEvent(handle) };
    let set_error = if ok == 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    // SAFETY: `handle` was opened above and is closed exactly once here.
    unsafe {
        CloseHandle(handle);
    }
    match set_error {
        Some(err) => Err(err),
        None => Ok(true),
    }
}

// ---------------------------------------------------------------------------
// Process entry points (called from main.rs)
// ---------------------------------------------------------------------------

/// A second agent launch focuses the running agent's window. The pipe may not
/// exist for a moment right after the first agent wins the mutex, so a few
/// quick retries are made before giving up.
pub fn focus_existing_agent() {
    let pipe = match ipc_pipe_name() {
        Ok(pipe) => pipe,
        Err(err) => {
            eprintln!("Sorta: could not determine the agent pipe name: {err}");
            return;
        }
    };
    for attempt in 0..8 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(150));
        }
        match crate::ipc::request_with_timeout(&pipe, &Request::Focus, Duration::from_millis(500))
        {
            Ok(_) => return,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                eprintln!("Sorta: could not contact the running Sorta agent: {err}");
                return;
            }
        }
    }
    eprintln!("Sorta: the running Sorta agent did not answer");
}

fn ipc_pipe_name() -> io::Result<String> {
    crate::ipc::agent_pipe_name()
}

/// Production agent entry point: acquire the single-instance mutex, build the
/// agent from `%APPDATA%\Sorta`, start the worker and IPC server, and run the
/// tray message loop until the user chooses Exit. Returns the process exit
/// code.
pub fn run_agent() -> i32 {
    // Held until this function returns; released automatically if the process
    // exits earlier.
    let _instance = match InstanceGuard::acquire(InstanceKind::Agent) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            focus_existing_agent();
            return 0;
        }
        Err(err) => {
            eprintln!("Sorta: could not check for another running agent: {err}");
            return 1;
        }
    };

    let options = AgentOptions::production(config::app_data_dir());
    let agent = match Agent::new(options) {
        Ok(agent) => agent,
        Err(err) => {
            eprintln!("Sorta: could not start: {err}");
            return 1;
        }
    };
    if let Err(err) = agent.start_worker() {
        eprintln!("Sorta: could not start the background worker: {err}");
    }
    start_ipc_server(&agent);

    let exit_code = run_message_loop(&agent);

    agent.clear_tray_waker();
    agent.request_shutdown();
    if !agent.join_worker() {
        eprintln!("Sorta: the background worker stopped unexpectedly");
    }
    exit_code
}

/// Bind the per-user pipe and serve it on a background thread. IPC problems
/// are logged but never stop the agent.
fn start_ipc_server(agent: &Arc<Agent>) {
    let pipe_name = match ipc_pipe_name() {
        Ok(name) => name,
        Err(err) => {
            eprintln!("Sorta: could not determine the IPC pipe name: {err}");
            return;
        }
    };
    let server = match crate::ipc::IpcServer::bind(&pipe_name) {
        Ok(server) => server,
        Err(err) => {
            eprintln!("Sorta: could not open the IPC pipe: {err}");
            return;
        }
    };
    let shutdown = agent.shutdown_flag();
    let handler_agent = Arc::clone(agent);
    let spawned = thread::Builder::new()
        .name("sorta-ipc".to_string())
        .spawn(move || {
            server.serve(
                Arc::new(move |request| handler_agent.handle(request)),
                shutdown,
            );
        });
    if let Err(err) = spawned {
        eprintln!("Sorta: could not start the IPC thread: {err}");
    }
}

/// Create the tray and pump the Win32 message loop until Exit is chosen
/// (returns 0) or the loop fails (returns 1). If the tray cannot be created
/// the agent keeps running headless until the process is ended.
fn run_message_loop(agent: &Arc<Agent>) -> i32 {
    let mut tray = match Tray::new(&agent.tray_view()) {
        Ok(tray) => tray,
        Err(err) => {
            eprintln!("Sorta: {err}; running without a tray icon");
            while !agent.is_shutting_down() {
                thread::sleep(Duration::from_millis(250));
            }
            return 0;
        }
    };
    agent.set_tray_waker(tray.window_handle());
    let mut exit_code = 0;
    while !agent.is_shutting_down() {
        let mut message = MaybeUninit::<MSG>::zeroed();
        // SAFETY: `message` is a valid, aligned MSG buffer that GetMessageW
        // initializes; a null window handle with filter 0 retrieves messages
        // for the calling thread. Return values: > 0 a message was retrieved,
        // 0 is WM_QUIT, -1 is an error.
        let result = unsafe { GetMessageW(message.as_mut_ptr(), std::ptr::null_mut(), 0, 0) };
        if result == 0 {
            break;
        }
        if result == -1 {
            eprintln!("Sorta: the tray message loop failed");
            exit_code = 1;
            break;
        }
        // SAFETY: GetMessageW returned > 0, so it initialized `message`.
        let message = unsafe { message.assume_init() };
        // SAFETY: `message` is an initialized MSG valid for the duration of
        // these calls; neither function retains the pointer.
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        if drain_tray_events(agent) {
            agent.request_shutdown();
            break;
        }
        if let Err(err) = tray.sync(&agent.tray_view()) {
            eprintln!("Sorta: {err}");
        }
    }
    // Stop wake-ups before the tray (and its window) goes away.
    agent.clear_tray_waker();
    exit_code
}

/// Handle every pending tray menu and icon event. Returns `true` when Exit
/// was chosen.
fn drain_tray_events(agent: &Agent) -> bool {
    let mut exit = false;
    while let Ok(event) = MenuEvent::receiver().try_recv() {
        if let Some(action) = action_for_menu_id(event.id.as_ref()) {
            if agent.handle_tray_action(action) {
                exit = true;
            }
        }
    }
    while let Ok(event) = TrayIconEvent::receiver().try_recv() {
        if let Some(action) = action_for_icon_event(&event) {
            if agent.handle_tray_action(action) {
                exit = true;
            }
        }
    }
    exit
}

// Silence the unused-import warning for `c_void` on platforms where the
// windows-sys handle aliases are plain pointers with a different spelling.
const _: () = {
    let _ = std::mem::size_of::<*mut c_void>();
};

// ---------------------------------------------------------------------------
// Unit tests (pure helpers + uniquely named Win32 kernel objects only)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    static NEXT_NAME: AtomicU64 = AtomicU64::new(0);

    /// A kernel object name unique to this process and test.
    fn unique_name(tag: &str) -> String {
        format!(
            "Local\\Sorta.Test.{tag}.{}.{}",
            std::process::id(),
            NEXT_NAME.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn instance_names_are_session_local_and_distinct() {
        assert!(AGENT_MUTEX_NAME.starts_with(r"Local\"));
        assert!(UI_MUTEX_NAME.starts_with(r"Local\"));
        assert!(UI_FOCUS_EVENT_NAME.starts_with(r"Local\"));
        assert_ne!(AGENT_MUTEX_NAME, UI_MUTEX_NAME);
        assert_ne!(InstanceKind::Agent.mutex_name(), InstanceKind::Ui.mutex_name());
        assert_eq!(InstanceKind::Agent.mutex_name(), AGENT_MUTEX_NAME);
        assert_eq!(InstanceKind::Ui.mutex_name(), UI_MUTEX_NAME);
    }

    #[test]
    fn named_mutex_allows_only_one_holder_until_released() {
        let name = unique_name("Mutex");
        let first = acquire_named_mutex(&name).expect("first acquire");
        assert!(first.is_some(), "first holder becomes the primary instance");
        let second = acquire_named_mutex(&name).expect("second acquire");
        assert!(second.is_none(), "a second holder must be refused");
        drop(first);
        let third = acquire_named_mutex(&name).expect("third acquire");
        assert!(third.is_some(), "the mutex can be acquired after release");
        drop(third);
        let fourth = acquire_named_mutex(&name).expect("fourth acquire");
        assert!(fourth.is_some(), "and again after a second release");
    }

    #[test]
    fn focus_event_signals_while_it_exists_and_reports_absence_afterwards() {
        let name = unique_name("Focus");
        assert!(
            !signal_named_event(&name).expect("missing event is not an error"),
            "a missing event means no UI process is listening"
        );
        let event = create_named_event(&name).expect("create focus event");
        assert!(signal_named_event(&name).expect("signal existing event"));
        drop(event);
        assert!(
            !signal_named_event(&name).expect("dropped event is not an error"),
            "the event disappears with its owner"
        );
    }

    #[test]
    fn focus_event_wait_reports_timeouts_signals_and_consumes_them() {
        let name = unique_name("FocusWait");
        let event = create_named_event(&name).expect("create focus event");
        assert!(!event.wait(1).expect("idle wait times out"));
        assert!(signal_named_event(&name).expect("signal existing event"));
        assert!(event.wait(1000).expect("signalled wait succeeds"));
        assert!(
            !event.wait(1).expect("the auto-reset event is consumed"),
            "one signal wakes exactly one wait"
        );
    }

    #[test]
    fn kernel_names_with_nul_are_rejected() {
        assert!(acquire_named_mutex("Local\\bad\0name").is_err());
        assert!(create_named_event("Local\\bad\0name").is_err());
        assert!(signal_named_event("Local\\bad\0name").is_err());
    }

    #[test]
    fn donation_urls_are_restricted_to_plain_http_and_https_links() {
        assert_eq!(sanitize_donation_url(None), None);
        assert_eq!(sanitize_donation_url(Some("")), None);
        assert_eq!(sanitize_donation_url(Some("   ")), None);
        assert_eq!(
            sanitize_donation_url(Some("https://example.com/donate")),
            Some("https://example.com/donate".to_string())
        );
        assert_eq!(
            sanitize_donation_url(Some("  http://example.com/support?src=sorta#top  ")),
            Some("http://example.com/support?src=sorta#top".to_string())
        );

        for rejected in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://example.com/file",
            "file:///C:/Windows/System32/calc.exe",
            "HTTPS://example.com/donate",
            "https://",
            "https:///path",
            "https://?query",
            "https://#fragment",
            "https://user@example.com/donate",
            "https://user:pass@example.com/donate",
            "https://example.com/path with space",
            "https://example.com/path\twith\ttab",
            "https://example.com/line\nbreak",
            "https://example.com\\evil",
            "//example.com/donate",
            "example.com/donate",
        ] {
            assert_eq!(
                sanitize_donation_url(Some(rejected)),
                None,
                "{rejected:?} must be refused"
            );
        }

        let base = "https://example.com/";
        let exact = format!("{base}{}", "a".repeat(MAX_DONATION_URL_LEN - base.len()));
        assert_eq!(exact.len(), MAX_DONATION_URL_LEN);
        assert_eq!(sanitize_donation_url(Some(&exact)), Some(exact.clone()));
        let too_long = format!("{exact}b");
        assert_eq!(sanitize_donation_url(Some(&too_long)), None);
    }

    #[test]
    fn event_and_mutex_names_use_the_local_namespace() {
        let name = unique_name("Whatever");
        assert!(name.starts_with("Local\\Sorta.Test."));
        // Two calls produce different names.
        assert_ne!(name, unique_name("Whatever"));
    }

    #[test]
    fn labels_prefer_file_names_and_rule_destination_names() {
        assert_eq!(file_label(Path::new(r"C:\src\invoice.pdf")), "invoice.pdf");
        assert_eq!(file_label(Path::new(r"C:\src\")), "src");

        let mut rule = Rule::new("Docs", r"C:\src", r"C:\Users\me\Documents\Work");
        rule.id = 7;
        let rules = vec![rule];
        assert_eq!(
            destination_label(&rules, 7, Path::new(r"C:\Users\me\Documents\Work\2026\invoice.pdf")),
            "Work",
            "the rule's destination folder name is preferred"
        );
        assert_eq!(
            destination_label(&rules, 99, Path::new(r"C:\Elsewhere\Out\a.pdf")),
            "Out",
            "an unknown rule falls back to the moved file's parent folder"
        );
        assert_eq!(
            destination_label(&rules, 99, Path::new(r"D:\loose.pdf")),
            r"D:\loose.pdf",
            "no folder name at all falls back to the full path"
        );

        let mut root_rule = Rule::new("Root", r"C:\src", r"D:\");
        root_rule.id = 8;
        let root_rules = vec![root_rule];
        assert_eq!(
            destination_label(&root_rules, 8, Path::new(r"D:\Docs\a.pdf")),
            "Docs",
            "a drive-root destination uses the moved file's parent folder"
        );
    }

    #[test]
    fn material_changes_cover_everything_that_affects_file_operations() {
        let base = Rule::new("Docs", r"C:\src", r"C:\dst");
        assert!(!material_change(&base, &base.clone()));

        let mut renamed = base.clone();
        renamed.name = "Renamed".to_string();
        assert!(!material_change(&base, &renamed), "a rename touches no files");

        let mut changed = base.clone();
        changed.source = PathBuf::from(r"C:\other");
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.destination = PathBuf::from(r"C:\other-dst");
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.extensions = vec!["pdf".to_string()];
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.filename_rules = vec![crate::config::FilenameRule::Contains("inv".to_string())];
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.date_subfolders = true;
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.duplicate_mode = crate::config::DuplicateMode::MoveToDuplicates;
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.dry_run = true;
        assert!(material_change(&base, &changed));
        let mut changed = base.clone();
        changed.recursive = false;
        assert!(material_change(&base, &changed));
    }

    #[test]
    fn tray_view_tooltip_follows_language_and_pause_state() {
        // Pure construction check mirroring Agent::tray_view without an agent:
        // English "Sorta - Active" / "Sorta - Paused".
        let active = format!(
            "{} - {}",
            PRODUCT_NAME,
            tr(crate::i18n::Language::English, MsgKey::StatusActive)
        );
        let paused = format!(
            "{} - {}",
            PRODUCT_NAME,
            tr(crate::i18n::Language::English, MsgKey::StatusPaused)
        );
        assert_eq!(active, "Sorta - Active");
        assert_eq!(paused, "Sorta - Paused");
    }
}
