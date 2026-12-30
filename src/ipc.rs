//! Local IPC between the Agent process and the UI process (`sorta.exe --ui`).
//!
//! # Transport
//!
//! A Windows named pipe whose DACL grants access to the current user and
//! `SYSTEM` only (see [`pipe_sddl`]). The name includes the user's SID and the
//! Windows session id ([`agent_pipe_name`]), so two users on the same machine
//! (or the same user in two sessions) never share a pipe. The pipe is never
//! advertised on the network.
//!
//! # Protocol
//!
//! Newline-delimited JSON, one UTF-8 JSON object per line, in both directions:
//!
//! * the UI sends one [`Request`] per line (`{"cmd":"get_snapshot"}`);
//! * the agent answers with one [`Response`] per line (`{"kind":"snapshot",...}`).
//!
//! Messages are capped at [`MAX_MESSAGE_BYTES`] bytes of JSON (the newline and
//! an optional preceding `\r` are not counted). A malformed or oversized
//! request is answered with [`Response::Error`] carrying
//! [`ErrorCode::BadRequest`] and the connection is closed; the server keeps
//! running for the next client. Several requests may be sent over one
//! connection, one after the other.
//!
//! # Who touches user files
//!
//! Only the agent. The UI process never opens `config.toml`, `state.toml` or
//! the journal; everything it wants to read or change goes through this
//! protocol, and the agent re-validates every request (rule validation, the
//! preview-before-enable gate, cleanup confirmation fingerprints, update
//! opt-in, release-page URL allowlist, ...).

use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use interprocess::os::windows::named_pipe::{
    pipe_mode, PipeListener, PipeListenerOptions, PipeMode, PipeStream,
};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use interprocess::ConnectWaitMode;
use serde::{Deserialize, Serialize};
use widestring::U16CString;
use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED};
use windows_sys::Win32::System::Pipes::{GetNamedPipeInfo, PeekNamedPipe};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

use crate::cleaner::{CleanupFailure, CleanupPreview, CleanupRun};
use crate::config::{
    AppConfig, Conflict, LoadStatus, LogEntry, Rule, Stats, UpdateInfo,
};
use crate::engine::{PreviewReport, UndoOutcome};
use crate::recycle;
use crate::safety::RejectedRule;
use crate::updater::UpdateOutcome;
use crate::watcher::WatchedFolder;

/// Version of the request/response protocol. Bumped when a message shape
/// changes incompatibly; the UI and the agent are always shipped in the same
/// executable, so a mismatch is reported in [`Response::Pong`] and refused by
/// the UI.
///
/// * 1 - Batches 4-5.
/// * 2 - Batch 6: local profile requests/replies and bundled notices.
pub const PROTOCOL_VERSION: u32 = 2;

/// Largest accepted JSON payload of one message, in bytes (newline excluded).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Default overall deadline of one [`request`] call (connect + send + reply).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Prefix of every agent pipe name.
const PIPE_PREFIX: &str = r"\\.\pipe\Sorta.Agent.v1";

/// How long a connected client is kept while idle (no request bytes arriving).
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Deadline for writing one response back to a client.
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the client waits for the pipe to become available when connecting.
const CONNECT_TIMEOUT_CAP: Duration = Duration::from_secs(2);

/// Poll interval of the nonblocking accept loop.
const ACCEPT_POLL: Duration = Duration::from_millis(15);

/// Poll interval of the nonblocking client I/O loops.
const CLIENT_POLL: Duration = Duration::from_millis(2);

/// Poll interval of the nonblocking server connection loops.
const CONNECTION_POLL: Duration = Duration::from_millis(2);

/// Read chunk size.
const CHUNK: usize = 8192;

/// Pipe buffer size requested for both directions when the agent's pipe is
/// created. The `interprocess` default is 512 bytes, which turns a multi-KB
/// snapshot reply into dozens of nonblocking write/read round trips.
const PIPE_BUFFER_HINT: u32 = 64 * 1024;

/// Largest single nonblocking write we ever hand to the pipe.
const MAX_WRITE_CHUNK: usize = 64 * 1024;

/// Write chunk used when the pipe's real outbound buffer size cannot be
/// queried.
const FALLBACK_WRITE_CHUNK: usize = 4096;

// ---------------------------------------------------------------------------
// Protocol types
// ---------------------------------------------------------------------------

/// One command from the UI process to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Liveness / protocol handshake. Never touches state.
    Ping,
    /// Show (launching if needed) and focus the Sorta window.
    Focus,
    /// Return the full current [`Response::Snapshot`].
    GetSnapshot,
    /// Record acceptance of the Terms of Use and close the onboarding wizard.
    AcceptTerms,
    /// Set (or clear, with an empty name) the optional local profile name.
    /// Allowed before the terms are accepted so the welcome screen can ask.
    SetProfileName { name: String },
    /// Validate, resize and store the chosen PNG/JPG picture as the local
    /// profile photo. `path` comes from the native picker in the UI process;
    /// the agent performs every check and the only file read.
    SetProfilePicture { path: std::path::PathBuf },
    /// Delete the local profile picture and clear its flag.
    RemoveProfilePicture,
    /// Read-only: return the stored profile picture as base64 PNG.
    GetProfilePicture,
    /// Read-only: return the bundled third-party notices, Cairo font license
    /// and sanitized supporters list for the About page.
    GetNotices,
    /// Replace the user-editable settings with the ones in `config`.
    ///
    /// Agent-owned fields (terms acceptance, rules, last cleanup time,
    /// confirmed cleanup fingerprint, skipped version, local profile name and
    /// picture flag) are ignored.
    SaveConfig { config: Box<AppConfig> },
    /// The user reviewed the recovered settings: leave safe mode and unpause.
    ResumeAfterReview,
    /// Create (`id == 0`) or update a rule. A material edit disables the rule
    /// and requires a fresh preview before it can be enabled again.
    UpsertRule { rule: Box<Rule> },
    /// Remove a rule.
    DeleteRule { rule_id: u64 },
    /// Enable a previewed rule, or disable a rule.
    SetRuleEnabled { rule_id: u64, enabled: bool },
    /// Reorder rules (order is priority). `rule_ids` must list every existing
    /// rule id exactly once.
    ReorderRules { rule_ids: Vec<u64> },
    /// Read-only dry run of one rule; marks it previewed on success.
    PreviewRule { rule_id: u64 },
    /// Undo the most recent undoable move.
    UndoLast,
    /// Undo one specific activity-log entry (`index` into the log).
    UndoEntry { index: usize },
    /// Scan the configured cleanup folders; nothing is recycled.
    PreviewCleanup,
    /// Confirm the most recent cleanup preview with its fingerprint.
    ConfirmCleanup { fingerprint: String },
    /// Run cleanup now (still requires confirmation and a free file-op gate).
    RunCleanupNow,
    /// Import rules from a `.toml` or `.json` file.
    ImportRules { path: std::path::PathBuf },
    /// Export the current rules to a `.toml` or `.json` file.
    ExportRules { path: std::path::PathBuf },
    /// Run an opt-in update check now (never downloads or runs anything).
    CheckForUpdates,
    /// Remember a release version the user chose to skip.
    SkipUpdateVersion { version: String },
    /// Open the offered release's official GitHub page in the browser.
    OpenReleasePage,
    /// Open the configured donation URL in the browser.
    OpenDonationPage,
    /// Open `%APPDATA%\Sorta` in File Explorer.
    OpenAppFolder,
    /// Open the Windows Recycle Bin.
    OpenRecycleBin,
    /// Turn "Start with Windows" on or off (HKCU `Run`, current user only).
    SetAutoStart { enabled: bool },
    /// Reset all settings and rules to defaults. Never touches user files or
    /// the journal; also turns auto-start off.
    FactoryReset,
}

impl Request {
    /// True when this request can modify settings/state or launch something,
    /// so a client may want a fresh [`Response::Snapshot`] afterwards. Every
    /// mutating response already carries the new snapshot.
    pub fn is_mutating(&self) -> bool {
        !matches!(
            self,
            Request::Ping
                | Request::GetSnapshot
                | Request::Focus
                | Request::OpenRecycleBin
                | Request::OpenAppFolder
                | Request::OpenDonationPage
                | Request::OpenReleasePage
                | Request::CheckForUpdates
                | Request::GetProfilePicture
                | Request::GetNotices
        )
    }
}

/// Machine-readable kind of an [`Response::Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The message could not be parsed or made no sense for the current state.
    BadRequest,
    /// A rule or log entry with this id does not exist.
    NotFound,
    /// The rule must be previewed (dry run) before it can be enabled.
    NotPreviewed,
    /// The Terms of Use have not been accepted yet.
    EulaRequired,
    /// Rule validation failed; `message` lists the problems.
    Validation,
    /// The action is not allowed right now (safe mode, stale preview, an
    /// unverified release page URL, ...). Nothing was changed.
    Blocked,
    /// A file or settings read/write failed.
    Io,
    /// Unexpected internal problem.
    Internal,
}

/// One reply from the agent to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Response {
    /// Reply to [`Request::Ping`].
    Pong {
        protocol_version: u32,
        version: String,
    },
    /// Full current state.
    Snapshot { snapshot: Box<Snapshot> },
    /// Reply to [`Request::PreviewRule`].
    RulePreview {
        snapshot: Box<Snapshot>,
        report: PreviewReport,
    },
    /// Reply to [`Request::ImportRules`].
    Imported {
        snapshot: Box<Snapshot>,
        accepted: Vec<Rule>,
        rejected: Vec<RejectedRule>,
    },
    /// Reply to [`Request::ExportRules`].
    Exported {
        snapshot: Box<Snapshot>,
        path: std::path::PathBuf,
        count: usize,
    },
    /// Reply to [`Request::UndoLast`] / [`Request::UndoEntry`].
    Undo {
        snapshot: Box<Snapshot>,
        outcome: UndoOutcomeDto,
    },
    /// Reply to [`Request::PreviewCleanup`].
    CleanupPreview {
        snapshot: Box<Snapshot>,
        preview: CleanupPreview,
    },
    /// Reply to [`Request::RunCleanupNow`].
    CleanupRun {
        snapshot: Box<Snapshot>,
        run: CleanupRunDto,
    },
    /// Reply to [`Request::CheckForUpdates`].
    Update {
        snapshot: Box<Snapshot>,
        outcome: UpdateOutcome,
    },
    /// Reply to [`Request::SetAutoStart`].
    AutoStart {
        snapshot: Box<Snapshot>,
        enabled: bool,
    },
    /// Reply to [`Request::GetProfilePicture`]: base64 PNG, or `None` when no
    /// picture is stored.
    ProfilePicture { image: Option<String> },
    /// Reply to [`Request::GetNotices`]: bundled texts and sanitized names.
    Notices {
        third_party: String,
        cairo_license: String,
        supporters: Vec<String>,
    },
    /// Generic success with the updated state.
    Ok { snapshot: Box<Snapshot> },
    /// The request failed; nothing was changed unless the message says so.
    Error { code: ErrorCode, message: String },
}

impl Response {
    /// Build an error response.
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Response::Error {
            code,
            message: message.into(),
        }
    }

    /// The snapshot carried by this reply, if any.
    pub fn snapshot(&self) -> Option<&Snapshot> {
        match self {
            Response::Snapshot { snapshot }
            | Response::RulePreview { snapshot, .. }
            | Response::Imported { snapshot, .. }
            | Response::Exported { snapshot, .. }
            | Response::Undo { snapshot, .. }
            | Response::CleanupPreview { snapshot, .. }
            | Response::CleanupRun { snapshot, .. }
            | Response::Update { snapshot, .. }
            | Response::AutoStart { snapshot, .. }
            | Response::Ok { snapshot } => Some(snapshot),
            Response::Pong { .. }
            | Response::ProfilePicture { .. }
            | Response::Notices { .. }
            | Response::Error { .. } => None,
        }
    }
}

/// How the agent loaded its configuration at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadKind {
    /// `config.toml` loaded normally.
    Loaded,
    /// No configuration existed yet (first run).
    FirstRun,
    /// `config.toml` was corrupt or missing; the last good backup was loaded
    /// in paused safe mode.
    RecoveredFromBackup,
    /// `config.toml` was corrupt and no usable backup existed: safe defaults
    /// in paused safe mode.
    CorruptDefaults,
}

impl From<&LoadStatus> for LoadKind {
    fn from(status: &LoadStatus) -> Self {
        match status {
            LoadStatus::Loaded => LoadKind::Loaded,
            LoadStatus::FirstRun => LoadKind::FirstRun,
            LoadStatus::RecoveredFromBackup { .. } => LoadKind::RecoveredFromBackup,
            LoadStatus::CorruptDefaults { .. } => LoadKind::CorruptDefaults,
        }
    }
}

/// Everything the UI needs to render the current state in one object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub protocol_version: u32,
    /// Installed Sorta version (`CARGO_PKG_VERSION`).
    pub version: String,
    /// The folder that holds `config.toml`, `state.toml` and the journal.
    pub app_data_dir: std::path::PathBuf,
    /// Persisted configuration (`config.toml`).
    pub config: AppConfig,
    /// Activity log, newest first (at most 50 entries).
    pub logs: Vec<LogEntry>,
    /// Dashboard statistics.
    pub stats: Stats,
    /// True while the agent waits for the user to review recovered settings.
    pub safe_mode: bool,
    /// True while the first-run onboarding wizard should be shown.
    pub show_onboarding: bool,
    /// True only when file operations are allowed right now (terms accepted,
    /// not paused, not in safe mode).
    pub file_ops_allowed: bool,
    /// True when the current cleanup settings were previewed and confirmed.
    pub cleanup_confirmed: bool,
    /// True when the scheduled weekly cleanup should run now.
    pub cleanup_due: bool,
    /// Most recently organized file (drives the header pill and Undo).
    pub last_organized: Option<LogEntry>,
    /// Active non-fatal conflict, if any.
    pub conflict: Option<Conflict>,
    /// Pending update offer, if any.
    pub update: Option<UpdateInfo>,
    /// Folders the watcher is currently monitoring.
    pub watched_folders: Vec<WatchedFolder>,
    /// Current "Start with Windows" state (read from HKCU `Run`).
    pub auto_start: bool,
    /// How the configuration was loaded at startup.
    pub load_status: LoadKind,
    /// Version of the Terms of Use the user must accept (e.g. `"1.0"`).
    pub terms_version: String,
    /// True once the user has accepted the current terms version.
    pub terms_accepted: bool,
    /// One-click starter templates offered during onboarding. They are ready
    /// to use but always start disabled (and are never in `config.rules`
    /// until the user adds them).
    pub starter_templates: Vec<Rule>,
}

/// Serialisable form of [`UndoOutcome`] (`stage` is a `&'static str` in the
/// engine and becomes an ordinary string here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoOutcomeDto {
    /// One of `restored`, `changed`, `gone`, `not_undoable`, `blocked`, `failed`.
    pub outcome: String,
    pub from: Option<std::path::PathBuf>,
    pub to: Option<std::path::PathBuf>,
    pub path: Option<std::path::PathBuf>,
    pub collision_renamed: bool,
    pub cross_volume: bool,
    pub reason: Option<String>,
    pub stage: Option<String>,
    pub error: Option<String>,
}

impl From<&UndoOutcome> for UndoOutcomeDto {
    fn from(outcome: &UndoOutcome) -> Self {
        let mut dto = UndoOutcomeDto {
            outcome: String::new(),
            from: None,
            to: None,
            path: None,
            collision_renamed: false,
            cross_volume: false,
            reason: None,
            stage: None,
            error: None,
        };
        match outcome {
            UndoOutcome::Restored {
                from,
                to,
                collision_renamed,
                cross_volume,
            } => {
                dto.outcome = "restored".to_string();
                dto.from = Some(from.clone());
                dto.to = Some(to.clone());
                dto.collision_renamed = *collision_renamed;
                dto.cross_volume = *cross_volume;
            }
            UndoOutcome::Changed { path } => {
                dto.outcome = "changed".to_string();
                dto.path = Some(path.clone());
            }
            UndoOutcome::Gone { path } => {
                dto.outcome = "gone".to_string();
                dto.path = Some(path.clone());
            }
            UndoOutcome::NotUndoable { reason } => {
                dto.outcome = "not_undoable".to_string();
                dto.reason = Some(reason.clone());
            }
            UndoOutcome::Blocked { reason } => {
                dto.outcome = "blocked".to_string();
                dto.reason = Some(reason.clone());
            }
            UndoOutcome::Failed { stage, error } => {
                dto.outcome = "failed".to_string();
                dto.stage = Some((*stage).to_string());
                dto.error = Some(error.clone());
            }
        }
        dto
    }
}

/// One failed cleanup recycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupFailureDto {
    pub path: std::path::PathBuf,
    /// `"journal"` (nothing was touched) or `"recycle"`.
    pub stage: String,
    pub message: String,
}

impl From<&CleanupFailure> for CleanupFailureDto {
    fn from(failure: &CleanupFailure) -> Self {
        Self {
            path: failure.path.clone(),
            stage: failure.stage.to_string(),
            message: failure.message.clone(),
        }
    }
}

/// Serialisable form of [`CleanupRun`] (the engine's `stage` is a
/// `&'static str` there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRunDto {
    /// True when the run executed (it was not blocked).
    pub executed: bool,
    /// Why the run was blocked, if it was.
    pub blocked: Option<String>,
    pub folders: Vec<std::path::PathBuf>,
    pub refused_folders: Vec<crate::cleaner::RefusedFolder>,
    pub eligible: usize,
    pub recycled: Vec<crate::cleaner::RecycledFile>,
    pub skipped: Vec<crate::cleaner::CleanupSkip>,
    pub failed: Vec<CleanupFailureDto>,
    pub bytes: u64,
}

impl From<&CleanupRun> for CleanupRunDto {
    fn from(run: &CleanupRun) -> Self {
        Self {
            executed: run.executed(),
            blocked: run.blocked.as_ref().map(|reason| reason.message().to_string()),
            folders: run.folders.clone(),
            refused_folders: run.refused_folders.clone(),
            eligible: run.eligible,
            recycled: run.recycled.clone(),
            skipped: run.skipped.clone(),
            failed: run.failed.iter().map(CleanupFailureDto::from).collect(),
            bytes: run.bytes,
        }
    }
}

// ---------------------------------------------------------------------------
// Pipe naming and security
// ---------------------------------------------------------------------------

/// Name of the agent's pipe for the given user SID and Windows session id.
///
/// Kept separate from [`agent_pipe_name`] so it can be unit-tested without
/// Win32 calls.
pub fn pipe_name_for(sid: &str, session: u32) -> String {
    format!("{PIPE_PREFIX}.s{session}.{sid}")
}

/// Security descriptor (SDDL) for an agent pipe: protected DACL that grants
/// full access to the given user SID and to `SYSTEM` only.
pub fn pipe_sddl(sid: &str) -> String {
    format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
}

/// Name of the current user's agent pipe in this session.
///
/// Combines the current user's SID with the Windows session id of this
/// process, so another user or another session can neither connect nor
/// collide with this pipe name.
pub fn agent_pipe_name() -> io::Result<String> {
    let sid = recycle::current_user_sid().map_err(io::Error::other)?;
    let mut session: u32 = 0;
    // SAFETY: GetCurrentProcessId returns the calling process's id and takes
    // no arguments; ProcessIdToSessionId only writes one u32 through the
    // valid pointer we pass and owns no resources.
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pipe_name_for(&sid, session))
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// Result of looking for one complete newline-terminated message in a buffer.
enum Frame {
    /// No complete line yet and the buffer is still within the limit.
    Incomplete,
    /// The line (or the unterminated buffer) exceeds [`MAX_MESSAGE_BYTES`].
    TooLong,
    /// One complete payload, without the line terminator.
    Line(Vec<u8>),
}

/// Take one line out of `buf`, if a complete one is available.
///
/// A line is at most [`MAX_MESSAGE_BYTES`] bytes of JSON, optionally followed
/// by `\r` before the `\n`.
fn take_frame(buf: &mut Vec<u8>) -> Frame {
    if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let mut end = pos;
        if end > 0 && buf[end - 1] == b'\r' {
            end -= 1;
        }
        if end > MAX_MESSAGE_BYTES {
            return Frame::TooLong;
        }
        let mut line: Vec<u8> = buf.drain(..=pos).collect();
        line.pop(); // '\n'
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        return Frame::Line(line);
    }
    // One extra byte is tolerated so a `\r` right before the `\n` does not
    // count against the payload limit.
    if buf.len() > MAX_MESSAGE_BYTES + 1 {
        return Frame::TooLong;
    }
    Frame::Incomplete
}

fn is_would_block(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
}

// ---------------------------------------------------------------------------
// Server
// ---------------------------------------------------------------------------

type Conn = PipeStream<pipe_mode::Bytes, pipe_mode::Bytes>;

/// Listening end of the agent pipe.
pub struct IpcServer {
    listener: PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>,
}

impl IpcServer {
    /// Bind the pipe `pipe_name` for the current user (DACL built from the
    /// current user's SID and `SYSTEM`). Fails closed when the user's SID
    /// cannot be determined, rather than creating a pipe with a weaker
    /// descriptor.
    pub fn bind(pipe_name: &str) -> io::Result<Self> {
        let sid = recycle::current_user_sid().map_err(io::Error::other)?;
        let sddl = pipe_sddl(&sid);
        Self::bind_with_sddl(pipe_name, &sddl)
    }

    /// Bind the pipe `pipe_name` with an explicit SDDL security descriptor.
    pub fn bind_with_sddl(pipe_name: &str, sddl: &str) -> io::Result<Self> {
        let name = U16CString::from_str(pipe_name).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the pipe name contains a NUL character",
            )
        })?;
        let sddl_wide = U16CString::from_str(sddl).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the security descriptor contains a NUL character",
            )
        })?;
        let descriptor = SecurityDescriptor::deserialize(sddl_wide.as_ucstr())?;
        let mut options = PipeListenerOptions::new()
            .path(name.as_ucstr())
            .mode(PipeMode::Bytes)
            .nonblocking(true)
            .security_descriptor(Some(descriptor));
        options.input_buffer_size_hint = PIPE_BUFFER_HINT;
        options.output_buffer_size_hint = PIPE_BUFFER_HINT;
        let listener = options.create_duplex::<pipe_mode::Bytes>()?;
        Ok(Self { listener })
    }

    /// Accept connections until `shutdown` becomes true, handling each
    /// connection on its own thread.
    ///
    /// `handler` runs on the connection's thread and must be `Send + Sync`;
    /// the agent passes a closure around its `Arc<Agent>`. Accept errors are
    /// logged and retried, never fatal.
    pub fn serve(
        self,
        handler: Arc<dyn Fn(Request) -> Response + Send + Sync + 'static>,
        shutdown: Arc<AtomicBool>,
    ) {
        while !shutdown.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok(conn) => {
                    let handler = Arc::clone(&handler);
                    let spawned = thread::Builder::new()
                        .name("sorta-ipc-conn".to_string())
                        .spawn(move || serve_connection(conn, handler.as_ref()));
                    if let Err(err) = spawned {
                        eprintln!("Sorta: could not start an IPC connection thread: {err}");
                    }
                }
                Err(err) if is_would_block(&err) => {
                    // The listener is nonblocking: poll, and accept promptly
                    // so a waiting client is never left on a dead connection.
                    thread::sleep(ACCEPT_POLL);
                }
                Err(err) => {
                    eprintln!("Sorta: IPC accept failed: {err}");
                    thread::sleep(ACCEPT_POLL);
                }
            }
        }
    }
}

/// Serve one connected client: read requests line by line and reply to each.
fn serve_connection(mut conn: Conn, handler: &(dyn Fn(Request) -> Response + Send + Sync)) {
    if let Err(err) = conn.set_nonblocking(true) {
        eprintln!("Sorta: could not configure an IPC connection: {err}");
        return;
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; CHUNK];
    let mut deadline = Instant::now() + CONNECTION_IDLE_TIMEOUT;

    loop {
        match take_frame(&mut buf) {
            Frame::Line(line) => {
                let (response, close) = match serde_json::from_slice::<Request>(&line) {
                    Ok(request) => (handler(request), false),
                    Err(err) => (
                        Response::error(
                            ErrorCode::BadRequest,
                            format!("invalid request: {err}"),
                        ),
                        true,
                    ),
                };
                let write_deadline = Instant::now() + RESPONSE_WRITE_TIMEOUT;
                if write_response(&mut conn, &response, write_deadline).is_err() {
                    return;
                }
                if close {
                    return;
                }
                deadline = Instant::now() + CONNECTION_IDLE_TIMEOUT;
            }
            Frame::TooLong => {
                let response = Response::error(
                    ErrorCode::BadRequest,
                    format!("the request exceeds the {MAX_MESSAGE_BYTES}-byte message limit"),
                );
                let write_deadline = Instant::now() + RESPONSE_WRITE_TIMEOUT;
                let _ = write_response(&mut conn, &response, write_deadline);
                return;
            }
            Frame::Incomplete => {}
        }

        match read_step(&mut conn, &mut chunk) {
            Ok(ReadStep::Data(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                deadline = Instant::now() + CONNECTION_IDLE_TIMEOUT;
            }
            Ok(ReadStep::WouldBlock) => {
                if Instant::now() >= deadline {
                    return;
                }
                thread::sleep(CONNECTION_POLL);
            }
            // EOF: drop a partial line silently, the client went away.
            Ok(ReadStep::Eof) | Err(_) => return,
        }
    }
}

/// One step of a nonblocking pipe read.
enum ReadStep {
    /// This many bytes were read into the caller's buffer.
    Data(usize),
    /// Nothing is available right now; the pipe is still connected.
    WouldBlock,
    /// The peer closed its end and every buffered byte has been read.
    Eof,
}

/// Read once from a nonblocking pipe without ever blocking.
///
/// `interprocess` 2.4 runs Windows named pipes in `PIPE_NOWAIT` mode, where a
/// read that finds no data completes with `Ok(0)` — the same value its `Read`
/// impl reports for a disconnected pipe. A zero-length read is therefore
/// disambiguated with `PeekNamedPipe`: it succeeds while the pipe is connected
/// and fails with `ERROR_BROKEN_PIPE` (or `ERROR_PIPE_NOT_CONNECTED`) once the
/// peer is gone.
fn read_step(conn: &mut Conn, buf: &mut [u8]) -> io::Result<ReadStep> {
    loop {
        match conn.read(buf) {
            Ok(0) => match peek(conn) {
                // Connected with nothing to read yet (or bytes that arrived
                // just after the read; the caller's next poll picks them up).
                Ok(()) => return Ok(ReadStep::WouldBlock),
                Err(PeekError::Closed) => return Ok(ReadStep::Eof),
                Err(PeekError::Io(err)) => return Err(err),
            },
            Ok(n) => return Ok(ReadStep::Data(n)),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if is_would_block(&err) => return Ok(ReadStep::WouldBlock),
            // `PIPE_NOWAIT` reads report "no data" as `ERROR_NO_DATA`; some
            // Windows versions / pipe states surface it as a real error
            // instead of a zero-length completion.
            Err(err) if err.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                return Ok(ReadStep::WouldBlock);
            }
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => return Ok(ReadStep::Eof),
            Err(err) => return Err(err),
        }
    }
}

enum PeekError {
    /// The peer closed the pipe.
    Closed,
    /// `PeekNamedPipe` failed for some other reason.
    Io(io::Error),
}

/// Ask the kernel whether the pipe behind `conn` is still connected.
fn peek(conn: &Conn) -> Result<(), PeekError> {
    let handle = conn.as_raw_handle();
    let mut available: u32 = 0;
    // SAFETY: `handle` is the live pipe handle owned by `conn` for the whole
    // call. The null output pointers are documented as optional, and
    // `available` is a valid local `u32` that outlives the call.
    let ok = unsafe {
        PeekNamedPipe(
            handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(code) if code == ERROR_BROKEN_PIPE as i32 || code == ERROR_PIPE_NOT_CONNECTED as i32 => {
            Err(PeekError::Closed)
        }
        _ => Err(PeekError::Io(err)),
    }
}

/// Write a whole response line. No flush is needed: bytes written to a named
/// pipe are visible to the peer immediately, and `FlushFileBuffers` (which
/// `interprocess`'s `flush` calls) blocks until the peer has read everything,
/// ignoring our deadline. When the connection is dropped, `interprocess`
/// hands the handle to its linger pool, which flushes before closing so the
/// client never sees EOF before it has read the reply.
fn write_response(conn: &mut Conn, response: &Response, deadline: Instant) -> io::Result<()> {
    let mut payload = serde_json::to_vec(response)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    payload.push(b'\n');
    write_all_deadline(conn, &payload, deadline)
}

/// Write all of `data` to a nonblocking pipe, waiting (bounded by `deadline`)
/// whenever the pipe buffer is full.
///
/// Writes are handed to the pipe in pieces no larger than its outbound buffer:
/// in `PIPE_NOWAIT` mode a write that cannot fit in the buffer reports zero
/// bytes written instead of doing a partial write, so asking for more than the
/// buffer can hold would never make progress.
fn write_all_deadline(conn: &mut Conn, mut data: &[u8], deadline: Instant) -> io::Result<()> {
    let max_chunk = pipe_out_buffer_size(conn)
        .map(|size| (size as usize).clamp(1, MAX_WRITE_CHUNK))
        .unwrap_or(FALLBACK_WRITE_CHUNK);
    let mut chunk_limit = max_chunk;
    let mut stalled_polls: u32 = 0;
    while !data.is_empty() {
        let take = data.len().min(chunk_limit);
        let written = match conn.write(&data[..take]) {
            Ok(n) => Ok(n),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if is_would_block(&err) => Ok(0),
            Err(err) => Err(err),
        };
        match written {
            Ok(0) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out writing to the IPC connection",
                    ));
                }
                // The buffer is full (the reader has not drained it yet).
                // Wait and retry; if the pipe keeps refusing a chunk of this
                // size, try smaller ones so a buffer smaller than reported
                // can never stall the exchange.
                stalled_polls = stalled_polls.saturating_add(1);
                if stalled_polls >= 8 && chunk_limit > 1 {
                    chunk_limit /= 2;
                    stalled_polls = 0;
                }
                thread::sleep(CONNECTION_POLL);
            }
            Ok(n) => {
                data = &data[n..];
                stalled_polls = 0;
                chunk_limit = max_chunk;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Outbound buffer size reported for `conn`'s pipe, if it can be queried.
fn pipe_out_buffer_size(conn: &Conn) -> Option<u32> {
    let handle = conn.as_raw_handle();
    let mut out_size: u32 = 0;
    // SAFETY: `handle` is the live pipe handle owned by `conn` for the whole
    // call. The null output pointers are documented as optional, and
    // `out_size` is a valid local `u32` that outlives the call.
    let ok = unsafe {
        GetNamedPipeInfo(
            handle,
            std::ptr::null_mut(),
            &mut out_size,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0 && out_size > 0).then_some(out_size)
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Send one request to the agent and wait for its reply, with the default
/// timeout ([`DEFAULT_REQUEST_TIMEOUT`]).
pub fn request(pipe_name: &str, request: &Request) -> io::Result<Response> {
    request_with_timeout(pipe_name, request, DEFAULT_REQUEST_TIMEOUT)
}

/// Send one request to the agent and wait for its reply.
///
/// `timeout` bounds the whole exchange: waiting for the pipe to become
/// available, sending the request and reading the reply. Every wait is a
/// bounded poll, so a missing or hung agent produces an error (typically
/// [`io::ErrorKind::TimedOut`], [`io::ErrorKind::NotFound`] when no agent
/// pipe exists, or [`io::ErrorKind::UnexpectedEof`] when the server closes
/// the connection without replying) instead of blocking the caller.
pub fn request_with_timeout(
    pipe_name: &str,
    request: &Request,
    timeout: Duration,
) -> io::Result<Response> {
    let name = U16CString::from_str(pipe_name).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the pipe name contains a NUL character",
        )
    })?;
    let mut payload = serde_json::to_vec(request)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the request exceeds the {MAX_MESSAGE_BYTES}-byte message limit"),
        ));
    }
    payload.push(b'\n');

    let deadline = Instant::now() + timeout;
    let connect_wait = timeout.min(CONNECT_TIMEOUT_CAP);
    let mut stream = match PipeStream::<pipe_mode::Bytes, pipe_mode::Bytes>::connect_by_path_with_wait_mode(
        name.as_ucstr(),
        ConnectWaitMode::Timeout(connect_wait),
    ) {
        Ok(stream) => stream,
        Err(err) if is_would_block(&err) => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for the Sorta agent to accept the connection",
            ));
        }
        Err(err) => return Err(err),
    };
    stream.set_nonblocking(true)?;

    // Every early exit from here on closes the handle immediately
    // (`evade_limbo`) instead of handing it to `interprocess`'s linger pool:
    // a request that failed or timed out may never be read by a server, and
    // lingering would leave a thread blocked in `FlushFileBuffers`. Once the
    // reply is in hand the server has necessarily read the whole request, so
    // closing immediately is safe there too.
    if let Err(err) = write_all_deadline(&mut stream, &payload, deadline) {
        stream.evade_limbo();
        return Err(err);
    }

    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; CHUNK];
    let reply = loop {
        match take_frame(&mut buf) {
            Frame::Line(line) => {
                break serde_json::from_slice::<Response>(&line).map_err(|err| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("the Sorta agent sent an unreadable reply: {err}"),
                    )
                });
            }
            Frame::TooLong => {
                break Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("the Sorta agent's reply exceeds the {MAX_MESSAGE_BYTES}-byte message limit"),
                ));
            }
            Frame::Incomplete => {}
        }

        match read_step(&mut stream, &mut chunk) {
            Ok(ReadStep::Data(n)) => buf.extend_from_slice(&chunk[..n]),
            Ok(ReadStep::Eof) => {
                break Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the Sorta agent closed the connection before replying",
                ));
            }
            Ok(ReadStep::WouldBlock) => {
                if Instant::now() >= deadline {
                    break Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for the Sorta agent's reply",
                    ));
                }
                thread::sleep(CLIENT_POLL);
            }
            Err(err) => break Err(err),
        }
    };
    stream.evade_limbo();
    reply
}

// ---------------------------------------------------------------------------
// Tests (pure helpers only; real pipes are exercised in tests/batch4_ipc.rs)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{PlanAction, PlannedItem, PreviewSkip, SkipReason};
    use std::path::PathBuf;

    #[test]
    fn pipe_name_includes_session_and_sid() {
        assert_eq!(
            pipe_name_for("S-1-5-21-1-2-3-1001", 2),
            r"\\.\pipe\Sorta.Agent.v1.s2.S-1-5-21-1-2-3-1001"
        );
        assert_ne!(pipe_name_for("S-1-5-21-1", 1), pipe_name_for("S-1-5-21-2", 1));
        assert_ne!(pipe_name_for("S-1-5-21-1", 1), pipe_name_for("S-1-5-21-1", 2));
    }

    #[test]
    fn sddl_is_a_protected_dacl_for_the_user_and_system_only() {
        assert_eq!(
            pipe_sddl("S-1-5-21-1-2-3-1001"),
            "D:P(A;;GA;;;S-1-5-21-1-2-3-1001)(A;;GA;;;SY)"
        );
        let sddl = pipe_sddl("S-1-5-18");
        assert!(sddl.starts_with("D:P"));
        // No Everyone / Authenticated Users / anonymous ACEs.
        assert!(!sddl.contains(";;;WD)"));
        assert!(!sddl.contains(";;;AU)"));
        assert!(!sddl.contains(";;;AN)"));
    }

    #[test]
    fn ping_serializes_with_its_tag() {
        let text = serde_json::to_string(&Request::Ping).unwrap_or_default();
        assert_eq!(text, r#"{"cmd":"ping"}"#);
        let back: Request = serde_json::from_str(&text).unwrap_or(Request::Ping);
        assert_eq!(back, Request::Ping);
    }

    #[test]
    fn requests_round_trip_through_json() {
        let requests = vec![
            Request::Focus,
            Request::GetSnapshot,
            Request::AcceptTerms,
            Request::SetProfileName {
                name: "Alex".to_string(),
            },
            Request::SetProfilePicture {
                path: PathBuf::from(r"C:\tmp\photo.png"),
            },
            Request::RemoveProfilePicture,
            Request::GetProfilePicture,
            Request::GetNotices,
            Request::ResumeAfterReview,
            Request::DeleteRule { rule_id: 42 },
            Request::SetRuleEnabled {
                rule_id: 7,
                enabled: true,
            },
            Request::ReorderRules {
                rule_ids: vec![3, 1, 2],
            },
            Request::PreviewRule { rule_id: 9 },
            Request::UndoLast,
            Request::UndoEntry { index: 2 },
            Request::PreviewCleanup,
            Request::ConfirmCleanup {
                fingerprint: "abc".to_string(),
            },
            Request::RunCleanupNow,
            Request::ImportRules {
                path: PathBuf::from(r"C:\tmp\rules.json"),
            },
            Request::ExportRules {
                path: PathBuf::from(r"C:\tmp\rules.toml"),
            },
            Request::CheckForUpdates,
            Request::SkipUpdateVersion {
                version: "1.2.3".to_string(),
            },
            Request::OpenReleasePage,
            Request::OpenDonationPage,
            Request::OpenAppFolder,
            Request::OpenRecycleBin,
            Request::SetAutoStart { enabled: true },
            Request::FactoryReset,
            Request::SaveConfig {
                config: Box::new(AppConfig::default()),
            },
            Request::UpsertRule {
                rule: Box::new(Rule::new("Docs", r"C:\src", r"C:\dst")),
            },
        ];
        for request in requests {
            let text = serde_json::to_string(&request).unwrap_or_default();
            let back: Request = serde_json::from_str(&text).unwrap_or_else(|err| {
                panic!("round trip failed for {text}: {err}");
            });
            assert_eq!(back, request, "round trip changed {text}");
        }
    }

    #[test]
    fn request_tags_are_stable_snake_case() {
        let cases = [
            (Request::GetSnapshot, r#"{"cmd":"get_snapshot"}"#),
            (Request::AcceptTerms, r#"{"cmd":"accept_terms"}"#),
            (
                Request::SetProfileName {
                    name: "Alex".to_string(),
                },
                r#"{"cmd":"set_profile_name","name":"Alex"}"#,
            ),
            (
                Request::SetProfilePicture {
                    path: PathBuf::from(r"C:\tmp\photo.png"),
                },
                r#"{"cmd":"set_profile_picture","path":"C:\\tmp\\photo.png"}"#,
            ),
            (Request::RemoveProfilePicture, r#"{"cmd":"remove_profile_picture"}"#),
            (Request::GetProfilePicture, r#"{"cmd":"get_profile_picture"}"#),
            (Request::GetNotices, r#"{"cmd":"get_notices"}"#),
            (Request::RunCleanupNow, r#"{"cmd":"run_cleanup_now"}"#),
            (Request::FactoryReset, r#"{"cmd":"factory_reset"}"#),
            (Request::OpenRecycleBin, r#"{"cmd":"open_recycle_bin"}"#),
            (Request::UndoLast, r#"{"cmd":"undo_last"}"#),
        ];
        for (request, expected) in cases {
            assert_eq!(serde_json::to_string(&request).unwrap_or_default(), expected);
        }
    }

    #[test]
    fn unknown_or_malformed_requests_are_rejected() {
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"no_such_command"}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"delete_rule"}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"delete_rule","rule_id":"x"}"#).is_err());
        assert!(serde_json::from_str::<Request>("not json").is_err());
        assert!(serde_json::from_str::<Request>("[]").is_err());
    }

    #[test]
    fn responses_round_trip_and_carry_snapshots() {
        let snapshot = Box::new(Snapshot {
            protocol_version: PROTOCOL_VERSION,
            version: "1.0.0".to_string(),
            app_data_dir: PathBuf::from(r"C:\data\Sorta"),
            config: AppConfig::default(),
            logs: Vec::new(),
            stats: Stats::default(),
            safe_mode: false,
            show_onboarding: true,
            file_ops_allowed: false,
            cleanup_confirmed: false,
            cleanup_due: false,
            last_organized: None,
            conflict: None,
            update: None,
            watched_folders: Vec::new(),
            auto_start: false,
            load_status: LoadKind::FirstRun,
            terms_version: crate::config::TERMS_VERSION.to_string(),
            terms_accepted: false,
            starter_templates: Vec::new(),
        });
        let responses = vec![
            Response::Pong {
                protocol_version: PROTOCOL_VERSION,
                version: "1.0.0".to_string(),
            },
            Response::Snapshot {
                snapshot: snapshot.clone(),
            },
            Response::RulePreview {
                snapshot: snapshot.clone(),
                report: PreviewReport {
                    rule_id: 5,
                    dry_run: true,
                    scanned: 1,
                    planned: vec![PlannedItem {
                        rule_id: 5,
                        source: PathBuf::from(r"C:\src\a.pdf"),
                        destination: Some(PathBuf::from(r"C:\dst\a.pdf")),
                        action: PlanAction::Move,
                        cross_volume: false,
                        collision_renamed: false,
                    }],
                    skipped: vec![PreviewSkip {
                        path: PathBuf::from(r"C:\src\b.tmp"),
                        reason: SkipReason::NoMatchingRule,
                    }],
                },
            },
            Response::Imported {
                snapshot: snapshot.clone(),
                accepted: vec![Rule::new("Imported", r"C:\src", r"C:\dst")],
                rejected: vec![RejectedRule {
                    name: "Bad".to_string(),
                    reasons: vec!["source is protected".to_string()],
                }],
            },
            Response::Exported {
                snapshot: snapshot.clone(),
                path: PathBuf::from(r"C:\tmp\rules.json"),
                count: 2,
            },
            Response::Undo {
                snapshot: snapshot.clone(),
                outcome: UndoOutcomeDto::from(&UndoOutcome::Failed {
                    stage: "rename",
                    error: "denied".to_string(),
                }),
            },
            Response::Update {
                snapshot: snapshot.clone(),
                outcome: UpdateOutcome::UpToDate {
                    latest: "1.0.0".to_string(),
                },
            },
            Response::AutoStart {
                snapshot: snapshot.clone(),
                enabled: true,
            },
            Response::ProfilePicture {
                image: Some("iVBORw0KGgo=".to_string()),
            },
            Response::ProfilePicture { image: None },
            Response::Notices {
                third_party: "Third-party notices".to_string(),
                cairo_license: "SIL OFL 1.1".to_string(),
                supporters: vec!["Alex".to_string(), "سارة".to_string()],
            },
            Response::Ok {
                snapshot: snapshot.clone(),
            },
            Response::Error {
                code: ErrorCode::Validation,
                message: "bad rule".to_string(),
            },
        ];
        for response in responses {
            let text = serde_json::to_string(&response).unwrap_or_default();
            let back: Response = serde_json::from_str(&text).unwrap_or_else(|err| {
                panic!("round trip failed for {text}: {err}");
            });
            assert_eq!(back, response);
        }
        let snapshot_response = Response::Snapshot {
            snapshot: snapshot.clone(),
        };
        let text = serde_json::to_string(&snapshot_response).unwrap_or_default();
        assert!(text.starts_with(r#"{"kind":"snapshot","snapshot":{"protocol_version":2"#));
        assert!(text.contains(r#""terms_version":"2.0""#));
        assert!(text.contains(r#""profile_name":"""#));
        assert!(text.contains(r#""profile_picture":false"#));
        assert!(snapshot_response.snapshot().is_some());
        assert!(Response::Pong {
            protocol_version: PROTOCOL_VERSION,
            version: "1.0.0".to_string()
        }
        .snapshot()
        .is_none());
        assert!(Response::ProfilePicture { image: None }.snapshot().is_none());
        assert!(Response::Notices {
            third_party: String::new(),
            cairo_license: String::new(),
            supporters: Vec::new(),
        }
        .snapshot()
        .is_none());
    }

    #[test]
    fn error_codes_serialize_as_snake_case() {
        let text = serde_json::to_string(&Response::error(ErrorCode::EulaRequired, "accept first"))
            .unwrap_or_default();
        assert_eq!(text, r#"{"kind":"error","code":"eula_required","message":"accept first"}"#);
        let back: Response = serde_json::from_str(&text).unwrap_or(Response::error(ErrorCode::Internal, ""));
        assert_eq!(
            back,
            Response::Error {
                code: ErrorCode::EulaRequired,
                message: "accept first".to_string()
            }
        );
        for (code, expected) in [
            (ErrorCode::BadRequest, "bad_request"),
            (ErrorCode::NotFound, "not_found"),
            (ErrorCode::NotPreviewed, "not_previewed"),
            (ErrorCode::EulaRequired, "eula_required"),
            (ErrorCode::Validation, "validation"),
            (ErrorCode::Blocked, "blocked"),
            (ErrorCode::Io, "io"),
            (ErrorCode::Internal, "internal"),
        ] {
            assert_eq!(serde_json::to_string(&code).unwrap_or_default(), format!("\"{expected}\""));
        }
    }

    #[test]
    fn load_kind_maps_every_load_status() {
        assert_eq!(LoadKind::from(&LoadStatus::Loaded), LoadKind::Loaded);
        assert_eq!(LoadKind::from(&LoadStatus::FirstRun), LoadKind::FirstRun);
        assert_eq!(
            LoadKind::from(&LoadStatus::RecoveredFromBackup { corrupt_copy: None }),
            LoadKind::RecoveredFromBackup
        );
        assert_eq!(
            LoadKind::from(&LoadStatus::CorruptDefaults { corrupt_copy: None }),
            LoadKind::CorruptDefaults
        );
        assert_eq!(
            serde_json::to_string(&LoadKind::RecoveredFromBackup).unwrap_or_default(),
            "\"recovered_from_backup\""
        );
    }

    #[test]
    fn undo_dto_maps_every_outcome() {
        let restored = UndoOutcomeDto::from(&UndoOutcome::Restored {
            from: PathBuf::from(r"C:\dst\a.pdf"),
            to: PathBuf::from(r"C:\src\a.pdf"),
            collision_renamed: true,
            cross_volume: false,
        });
        assert_eq!(restored.outcome, "restored");
        assert_eq!(restored.from, Some(PathBuf::from(r"C:\dst\a.pdf")));
        assert_eq!(restored.to, Some(PathBuf::from(r"C:\src\a.pdf")));
        assert!(restored.collision_renamed);
        assert!(!restored.cross_volume);
        assert!(restored.reason.is_none());

        assert_eq!(
            UndoOutcomeDto::from(&UndoOutcome::Changed {
                path: PathBuf::from(r"C:\dst\a.pdf")
            })
            .outcome,
            "changed"
        );
        assert_eq!(
            UndoOutcomeDto::from(&UndoOutcome::Gone {
                path: PathBuf::from(r"C:\dst\a.pdf")
            })
            .outcome,
            "gone"
        );
        let not_undoable = UndoOutcomeDto::from(&UndoOutcome::NotUndoable {
            reason: "already undone".to_string(),
        });
        assert_eq!(not_undoable.outcome, "not_undoable");
        assert_eq!(not_undoable.reason.as_deref(), Some("already undone"));
        let blocked = UndoOutcomeDto::from(&UndoOutcome::Blocked {
            reason: "paused".to_string(),
        });
        assert_eq!(blocked.outcome, "blocked");
        let failed = UndoOutcomeDto::from(&UndoOutcome::Failed {
            stage: "rename",
            error: "denied".to_string(),
        });
        assert_eq!(failed.outcome, "failed");
        assert_eq!(failed.stage.as_deref(), Some("rename"));
        assert_eq!(failed.error.as_deref(), Some("denied"));
    }

    #[test]
    fn cleanup_run_dto_maps_blocked_and_executed_runs() {
        let blocked = CleanupRun {
            blocked: Some(crate::cleaner::CleanupBlockReason::NeedsPreviewAndConfirmation),
            ..CleanupRun::default()
        };
        let dto = CleanupRunDto::from(&blocked);
        assert!(!dto.executed);
        assert!(dto.blocked.is_some());
        assert!(dto.recycled.is_empty());

        let executed = CleanupRun {
            blocked: None,
            eligible: 3,
            bytes: 10,
            failed: vec![CleanupFailure {
                path: PathBuf::from(r"C:\tmp\x.bin"),
                stage: "journal",
                message: "disk full".to_string(),
            }],
            ..CleanupRun::default()
        };
        let dto = CleanupRunDto::from(&executed);
        assert!(dto.executed);
        assert!(dto.blocked.is_none());
        assert_eq!(dto.eligible, 3);
        assert_eq!(dto.failed.len(), 1);
        assert_eq!(dto.failed[0].stage, "journal");
    }

    #[test]
    fn frame_extraction_handles_lf_crlf_and_limits() {
        let mut buf = b"{\"cmd\":\"ping\"}\n{\"cmd\":\"focus\"}\r\n".to_vec();
        match take_frame(&mut buf) {
            Frame::Line(line) => assert_eq!(line, b"{\"cmd\":\"ping\"}"),
            _ => panic!("expected the first line"),
        }
        match take_frame(&mut buf) {
            Frame::Line(line) => assert_eq!(line, b"{\"cmd\":\"focus\"}"),
            _ => panic!("expected the second line"),
        }
        assert!(matches!(take_frame(&mut buf), Frame::Incomplete));

        // A payload of exactly the limit is accepted, with or without \r.
        let mut exact = vec![b'a'; MAX_MESSAGE_BYTES];
        exact.push(b'\n');
        assert!(matches!(take_frame(&mut exact), Frame::Line(line) if line.len() == MAX_MESSAGE_BYTES));
        let mut exact_crlf = vec![b'a'; MAX_MESSAGE_BYTES];
        exact_crlf.extend_from_slice(b"\r\n");
        assert!(matches!(take_frame(&mut exact_crlf), Frame::Line(line) if line.len() == MAX_MESSAGE_BYTES));

        // One byte over the limit is refused.
        let mut over = vec![b'a'; MAX_MESSAGE_BYTES + 1];
        over.push(b'\n');
        assert!(matches!(take_frame(&mut over), Frame::TooLong));

        // Unterminated data is tolerated up to MAX + 1 bytes, then refused.
        let mut partial = vec![b'a'; MAX_MESSAGE_BYTES + 1];
        assert!(matches!(take_frame(&mut partial), Frame::Incomplete));
        partial.push(b'b');
        assert!(matches!(take_frame(&mut partial), Frame::TooLong));
    }

    #[test]
    fn mutating_requests_are_classified() {
        assert!(!Request::Ping.is_mutating());
        assert!(!Request::GetSnapshot.is_mutating());
        assert!(!Request::CheckForUpdates.is_mutating());
        assert!(!Request::OpenRecycleBin.is_mutating());
        assert!(!Request::GetProfilePicture.is_mutating());
        assert!(!Request::GetNotices.is_mutating());
        assert!(Request::SetProfileName {
            name: "Alex".to_string()
        }
        .is_mutating());
        assert!(Request::SetProfilePicture {
            path: PathBuf::from(r"C:\tmp\photo.png")
        }
        .is_mutating());
        assert!(Request::RemoveProfilePicture.is_mutating());
        assert!(Request::SaveConfig {
            config: Box::new(AppConfig::default())
        }
        .is_mutating());
        assert!(Request::FactoryReset.is_mutating());
        assert!(Request::UndoLast.is_mutating());
    }
}
