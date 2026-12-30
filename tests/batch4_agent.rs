//! Batch 4 integration tests for `sorta::agent` (the agent core).
//!
//! Everything runs against throwaway folders under `%TEMP%`: every agent gets
//! its own temporary data directory (never `%APPDATA%\Sorta`) and every rule or
//! cleanup folder points inside a temporary folder (never a real user folder
//! and never a protected folder: the agents use `ProtectedRoots::none()`).
//!
//! All system boundaries are simulated in-process:
//!
//! * toasts (`Notifier`) are recorded instead of shown,
//! * the UI process (`UiControl`) is counted instead of launched,
//! * "Start with Windows" (`AutoStartControl`) is an in-memory fake (the real
//!   HKCU `Run` key is never touched),
//! * the update transport is an in-memory `ReleaseTransport` (no network).
//!
//! Real code exercised: configuration/state persistence, the file-operation
//! engine, the folder watcher (real `ReadDirectoryChangesW` on the temporary
//! folders), the engine journal, the cleanup scanner (real Recycle Bin
//! *capacity probe* only) and the agent worker thread. Nothing is ever sent to
//! the Recycle Bin in these tests (no file in a cleanup folder is old enough).
//!
//! Requests that would open an external handler in production (`OpenAppFolder`,
//! `OpenRecycleBin`, `OpenReleasePage`/`OpenDonationPage` with a valid target)
//! are never called with a valid target here, so no browser, Explorer window,
//! Recycle Bin or folder window is ever opened.

use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use sorta::agent::{Agent, AgentError, AgentOptions, AutoStartControl, Notifier, UiControl};
use sorta::cleaner::CleanupPreview;
use sorta::config::{
    save_agent_state_to, save_config_to, AgentState, AppConfig, LogEntry, LogKind, Rule, SeenFile,
    Stats, UpdateInfo, CONFIG_BACKUP_FILE, CONFIG_CORRUPT_PREFIX, CONFIG_FILE, PRODUCT_NAME,
    SCHEMA_VERSION, STATE_FILE, STATE_SCHEMA_VERSION, TERMS_VERSION,
};
use sorta::engine::PreviewReport;
use sorta::i18n::{moved_message, tr, update_available_message, Language, MsgKey};
use sorta::ipc::{
    CleanupRunDto, ErrorCode, LoadKind, Request, Response, Snapshot, UndoOutcomeDto,
    PROTOCOL_VERSION,
};
use sorta::safety::{ProtectedRoots, RejectedRule};
use sorta::tray::TrayAction;
use sorta::updater::{
    latest_release_url, FetchResponse, ReleaseTransport, UpdateOutcome, Updater,
};

type TestResult = Result<(), Box<dyn Error>>;

const PAGE_PREFIX: &str = "https://github.com/h4mzaaa/sorta/releases/tag/";

fn page_url(tag: &str) -> String {
    format!("{PAGE_PREFIX}{tag}")
}

// ---------------------------------------------------------------------------
// Temporary folders
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b4_agent_{name}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, part: &str) -> PathBuf {
        self.0.join(part)
    }

    fn dir(&self, part: &str) -> io::Result<PathBuf> {
        let path = self.0.join(part);
        fs::create_dir_all(&path)?;
        Ok(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn file_names(dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

// ---------------------------------------------------------------------------
// Simulated system boundaries
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeNotifier {
    toasts: Mutex<Vec<(String, String)>>,
}

impl FakeNotifier {
    fn toasts(&self) -> Vec<(String, String)> {
        self.toasts
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl Notifier for FakeNotifier {
    fn notify(&self, title: &str, body: &str) {
        if let Ok(mut guard) = self.toasts.lock() {
            guard.push((title.to_string(), body.to_string()));
        }
    }
}

#[derive(Default)]
struct FakeUiState {
    focus_calls: usize,
    launch_calls: usize,
    signal_result: bool,
    fail_launch: bool,
}

/// Simulated UI process boundary: counts focus signals and launches.
#[derive(Default)]
struct FakeUi {
    state: Mutex<FakeUiState>,
}

impl FakeUi {
    fn focus_calls(&self) -> usize {
        self.state.lock().map(|guard| guard.focus_calls).unwrap_or(0)
    }

    fn launch_calls(&self) -> usize {
        self.state.lock().map(|guard| guard.launch_calls).unwrap_or(0)
    }

    fn set_signal_result(&self, value: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.signal_result = value;
        }
    }

    fn set_fail_launch(&self, value: bool) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_launch = value;
        }
    }
}

impl UiControl for FakeUi {
    fn signal_focus(&self) -> bool {
        match self.state.lock() {
            Ok(mut guard) => {
                guard.focus_calls += 1;
                guard.signal_result
            }
            Err(_) => false,
        }
    }

    fn launch(&self) -> io::Result<()> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("fake UI lock poisoned"))?;
        guard.launch_calls += 1;
        if guard.fail_launch {
            Err(io::Error::other("simulated UI launch failure"))
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct FakeAutoStartState {
    enabled: bool,
    enable_calls: usize,
    disable_calls: usize,
    fail_enable: Option<String>,
    fail_disable: Option<String>,
}

/// In-memory "Start with Windows" fake (the real HKCU Run key is never touched).
#[derive(Default)]
struct FakeAutoStart {
    state: Mutex<FakeAutoStartState>,
}

impl FakeAutoStart {
    fn enable_calls(&self) -> usize {
        self.state.lock().map(|guard| guard.enable_calls).unwrap_or(0)
    }

    fn disable_calls(&self) -> usize {
        self.state
            .lock()
            .map(|guard| guard.disable_calls)
            .unwrap_or(0)
    }

    fn set_fail_enable(&self, message: Option<&str>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_enable = message.map(str::to_string);
        }
    }

    fn set_fail_disable(&self, message: Option<&str>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.fail_disable = message.map(str::to_string);
        }
    }
}

impl AutoStartControl for FakeAutoStart {
    fn is_enabled(&self) -> bool {
        self.state.lock().map(|guard| guard.enabled).unwrap_or(false)
    }

    fn enable(&self) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "fake auto-start lock poisoned".to_string())?;
        guard.enable_calls += 1;
        if let Some(message) = guard.fail_enable.clone() {
            return Err(message);
        }
        guard.enabled = true;
        Ok(())
    }

    fn disable(&self) -> Result<(), String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "fake auto-start lock poisoned".to_string())?;
        guard.disable_calls += 1;
        if let Some(message) = guard.fail_disable.clone() {
            return Err(message);
        }
        guard.enabled = false;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Fake update transport (no network; same shape as tests/batch3_updater.rs)
// ---------------------------------------------------------------------------

type Handler = dyn Fn(&str) -> Result<FetchResponse, String> + Send + Sync + 'static;

/// In-memory `ReleaseTransport`: records every URL and answers with a canned
/// response.
#[derive(Clone)]
struct FakeTransport {
    calls: Arc<Mutex<Vec<String>>>,
    handler: Arc<Handler>,
}

impl FakeTransport {
    fn new(handler: impl Fn(&str) -> Result<FetchResponse, String> + Send + Sync + 'static) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            handler: Arc::new(handler),
        }
    }

    /// Always answers with `status` and `body`.
    fn replying(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        Self::new(move |_| {
            Ok(FetchResponse {
                status,
                body: body.clone(),
            })
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

impl ReleaseTransport for FakeTransport {
    fn fetch_latest(&self, url: &str) -> Result<FetchResponse, String> {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(url.to_string());
        }
        (self.handler)(url)
    }
}

/// A minimal GitHub "latest release" JSON document.
fn release_json(tag: &str, html_url: &str, body: &str, draft: bool, prerelease: bool) -> String {
    serde_json::json!({
        "url": "https://api.github.com/repos/h4mzaaa/sorta/releases/12345",
        "html_url": html_url,
        "id": 12345,
        "tag_name": tag,
        "target_commitish": "main",
        "name": format!("Sorta {tag}"),
        "draft": draft,
        "prerelease": prerelease,
        "created_at": "2026-12-01T10:00:00Z",
        "published_at": "2026-12-01T10:05:00Z",
        "body": body,
        "assets": [{
            "name": "Sorta-Setup.exe",
            "size": 12_345_678,
            "browser_download_url": "https://github.com/h4mzaaa/sorta/releases/download/v9.9.9/Sorta-Setup.exe"
        }]
    })
    .to_string()
}

#[derive(Clone)]
struct Fakes {
    notifier: Arc<FakeNotifier>,
    ui: Arc<FakeUi>,
    auto_start: Arc<FakeAutoStart>,
    transport: FakeTransport,
}

impl Fakes {
    fn new() -> Self {
        Self::with_transport(FakeTransport::replying(200, "{}"))
    }

    fn with_transport(transport: FakeTransport) -> Self {
        Self {
            notifier: Arc::new(FakeNotifier::default()),
            ui: Arc::new(FakeUi::default()),
            auto_start: Arc::new(FakeAutoStart::default()),
            transport,
        }
    }

    fn toasts(&self) -> Vec<(String, String)> {
        self.notifier.toasts()
    }

    fn focus_calls(&self) -> usize {
        self.ui.focus_calls()
    }

    fn launch_calls(&self) -> usize {
        self.ui.launch_calls()
    }

    fn agent(&self, data_dir: &Path) -> io::Result<Arc<Agent>> {
        let updater = Arc::new(Updater::with_transport(Box::new(self.transport.clone())));
        Agent::new(AgentOptions {
            data_dir: data_dir.to_path_buf(),
            notifier: self.notifier.clone(),
            ui: self.ui.clone(),
            auto_start: self.auto_start.clone(),
            updater,
            stability_window: Some(Duration::ZERO),
            protected_roots: Some(ProtectedRoots::none()),
        })
    }

    fn accepted_agent(&self, data_dir: &Path) -> io::Result<Arc<Agent>> {
        let agent = self.agent(data_dir)?;
        expect_ok(agent.handle(Request::AcceptTerms));
        Ok(agent)
    }
}

/// Starts the agent worker and guarantees it is stopped and joined before the
/// agent is dropped. `stop` asserts that the worker exited cleanly.
struct WorkerGuard {
    agent: Arc<Agent>,
    running: bool,
}

impl WorkerGuard {
    fn start(agent: &Arc<Agent>) -> io::Result<Self> {
        agent.start_worker()?;
        Ok(Self {
            agent: Arc::clone(agent),
            running: true,
        })
    }

    fn stop(&mut self) {
        if self.running {
            self.agent.request_shutdown();
            assert!(self.agent.join_worker(), "the agent worker did not exit cleanly");
            self.running = false;
        }
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if self.running {
            self.agent.request_shutdown();
            let _ = self.agent.join_worker();
            self.running = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Reply decoders and small helpers
// ---------------------------------------------------------------------------

fn expect_ok(response: Response) -> Snapshot {
    match response {
        Response::Ok { snapshot } => *snapshot,
        other => panic!("expected Ok, got {other:?}"),
    }
}

fn expect_error(response: Response, code: ErrorCode) -> String {
    match response {
        Response::Error {
            code: actual,
            message,
        } => {
            assert_eq!(actual, code, "unexpected error code for message: {message}");
            message
        }
        other => panic!("expected Error({code:?}), got {other:?}"),
    }
}

fn expect_undo(response: Response) -> (Snapshot, UndoOutcomeDto) {
    match response {
        Response::Undo { snapshot, outcome } => (*snapshot, outcome),
        other => panic!("expected Undo, got {other:?}"),
    }
}

fn expect_rule_preview(response: Response) -> (Snapshot, PreviewReport) {
    match response {
        Response::RulePreview { snapshot, report } => (*snapshot, report),
        other => panic!("expected RulePreview, got {other:?}"),
    }
}

fn expect_cleanup_preview(response: Response) -> (Snapshot, CleanupPreview) {
    match response {
        Response::CleanupPreview { snapshot, preview } => (*snapshot, preview),
        other => panic!("expected CleanupPreview, got {other:?}"),
    }
}

fn expect_cleanup_run(response: Response) -> (Snapshot, CleanupRunDto) {
    match response {
        Response::CleanupRun { snapshot, run } => (*snapshot, run),
        other => panic!("expected CleanupRun, got {other:?}"),
    }
}

fn expect_update(response: Response) -> (Snapshot, UpdateOutcome) {
    match response {
        Response::Update { snapshot, outcome } => (*snapshot, outcome),
        other => panic!("expected Update, got {other:?}"),
    }
}

fn expect_exported(response: Response) -> (Snapshot, PathBuf, usize) {
    match response {
        Response::Exported {
            snapshot,
            path,
            count,
        } => (*snapshot, path, count),
        other => panic!("expected Exported, got {other:?}"),
    }
}

fn expect_imported(response: Response) -> (Snapshot, Vec<Rule>, Vec<RejectedRule>) {
    match response {
        Response::Imported {
            snapshot,
            accepted,
            rejected,
        } => (*snapshot, accepted, rejected),
        other => panic!("expected Imported, got {other:?}"),
    }
}

fn expect_autostart(response: Response) -> (Snapshot, bool) {
    match response {
        Response::AutoStart { snapshot, enabled } => (*snapshot, enabled),
        other => panic!("expected AutoStart, got {other:?}"),
    }
}

fn snapshot_of(result: Result<Snapshot, AgentError>) -> Snapshot {
    match result {
        Ok(snapshot) => snapshot,
        Err(err) => panic!("expected Ok, got {err:?}"),
    }
}

fn upsert(agent: &Agent, rule: Rule) -> Response {
    agent.handle(Request::UpsertRule {
        rule: Box::new(rule),
    })
}

/// Clone the current settings, apply `change` and send them as `SaveConfig`.
fn save_config(agent: &Agent, change: impl FnOnce(&mut AppConfig)) -> Response {
    let mut config = agent.snapshot().config;
    change(&mut config);
    agent.handle(Request::SaveConfig {
        config: Box::new(config),
    })
}

fn read_config(dir: &Path) -> Result<AppConfig, Box<dyn Error>> {
    let text = fs::read_to_string(dir.join(CONFIG_FILE))?;
    Ok(toml::from_str(&text)?)
}

fn read_state(dir: &Path) -> Result<AgentState, Box<dyn Error>> {
    let text = fs::read_to_string(dir.join(STATE_FILE))?;
    Ok(toml::from_str(&text)?)
}

fn rule_with(name: &str, source: &Path, destination: &Path, extensions: &[&str]) -> Rule {
    let mut rule = Rule::new(name, source, destination);
    // `id == 0` asks the agent to create a new rule; `Rule::new` picks a fresh
    // id locally, which `UpsertRule` would treat as an edit of an unknown rule.
    rule.id = 0;
    rule.extensions = extensions.iter().map(|ext| ext.to_string()).collect();
    rule
}

fn rule_by_id(snapshot: &Snapshot, rule_id: u64) -> Rule {
    match snapshot.config.rules.iter().find(|rule| rule.id == rule_id) {
        Some(rule) => rule.clone(),
        None => panic!("rule {rule_id} is missing from the snapshot"),
    }
}

/// Create a rule through `UpsertRule` and return the stored rule.
fn add_rule(
    agent: &Agent,
    name: &str,
    source: &Path,
    destination: &Path,
    extensions: &[&str],
) -> Rule {
    let snapshot = expect_ok(upsert(
        agent,
        rule_with(name, source, destination, extensions),
    ));
    match snapshot.config.rules.last() {
        Some(rule) if rule.name == name => rule.clone(),
        other => panic!("new rule '{name}' was not stored: {other:?}"),
    }
}

/// Preview a rule and enable it, returning the stored rule.
fn preview_and_enable(agent: &Agent, rule_id: u64) -> Rule {
    let (_, report) = expect_rule_preview(agent.handle(Request::PreviewRule { rule_id }));
    assert_eq!(report.rule_id, rule_id);
    let snapshot = expect_ok(agent.handle(Request::SetRuleEnabled {
        rule_id,
        enabled: true,
    }));
    rule_by_id(&snapshot, rule_id)
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn parent_name(path: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn entry_file(entry: &LogEntry) -> String {
    entry
        .to
        .as_deref()
        .or(entry.from.as_deref())
        .map(file_name_of)
        .unwrap_or_default()
}

fn wait_until(what: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out after {timeout:?} waiting for {what}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Tagged TOML rules documents used to test header / version validation.
#[derive(Serialize)]
struct TomlDoc<'a> {
    format: &'a str,
    version: u32,
    rules: &'a [Rule],
}

/// Bare `[[rules]]` TOML document (no header fields).
#[derive(Serialize)]
struct BareToml<'a> {
    rules: &'a [Rule],
}

// ---------------------------------------------------------------------------
// First run, terms, settings
// ---------------------------------------------------------------------------

#[test]
fn first_run_starts_without_terms_auto_start_or_side_effects() -> TestResult {
    let data = TempDir::new("first_run")?;
    let data_path = data.join("appdata");
    assert!(!data_path.exists());
    let fakes = Fakes::new();
    let agent = fakes.agent(&data_path)?;
    assert!(data_path.is_dir());
    assert!(
        file_names(&data_path)?.is_empty(),
        "Agent::new must not write files on first run"
    );

    let snapshot = agent.snapshot();
    assert_eq!(snapshot.load_status, LoadKind::FirstRun);
    assert!(snapshot.show_onboarding);
    assert!(!snapshot.safe_mode);
    assert!(!snapshot.file_ops_allowed);
    assert!(!snapshot.auto_start);
    assert_eq!(snapshot.config, AppConfig::default());
    assert!(snapshot.logs.is_empty());
    assert_eq!(snapshot.stats, Stats::default());
    assert_eq!(snapshot.app_data_dir, data_path);
    assert_eq!(snapshot.protocol_version, PROTOCOL_VERSION);
    assert_eq!(snapshot.version, env!("CARGO_PKG_VERSION"));
    assert!(snapshot.last_organized.is_none());
    assert!(snapshot.conflict.is_none());
    assert!(snapshot.update.is_none());
    assert!(snapshot.watched_folders.is_empty());
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);

    assert_eq!(fakes.auto_start.enable_calls(), 0);
    assert_eq!(fakes.auto_start.disable_calls(), 0);
    assert!(!fakes.auto_start.is_enabled());
    assert!(fakes.transport.calls().is_empty());
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);
    assert!(fakes.toasts().is_empty());

    // Reading a snapshot still writes nothing.
    assert!(file_names(&data_path)?.is_empty());
    Ok(())
}

#[test]
fn accepting_terms_unlocks_the_onboarding_and_is_idempotent() -> TestResult {
    let data = TempDir::new("accept")?;
    let data_path = data.join("app_data");
    let fakes = Fakes::new();
    let agent = fakes.agent(&data_path)?;

    let first = expect_ok(agent.handle(Request::AcceptTerms));
    assert!(!first.show_onboarding);
    assert!(first.file_ops_allowed);
    assert_eq!(
        first.config.accepted_terms_version.as_deref(),
        Some(TERMS_VERSION)
    );
    let accepted_unix = first
        .config
        .accepted_terms_unix
        .ok_or("terms acceptance time was not recorded")?;
    assert!(accepted_unix > 0);
    assert_eq!(file_names(&data_path)?, vec![CONFIG_FILE.to_string()]);
    assert_eq!(read_config(&data_path)?, first.config);

    // Accepting again later keeps the original acceptance time.
    thread::sleep(Duration::from_millis(1100));
    let second = expect_ok(agent.handle(Request::AcceptTerms));
    assert_eq!(second.config.accepted_terms_unix, Some(accepted_unix));
    assert!(!second.show_onboarding);
    assert!(second.file_ops_allowed);
    assert_eq!(
        second.config.accepted_terms_version.as_deref(),
        Some(TERMS_VERSION)
    );

    assert!(fakes.transport.calls().is_empty());
    assert!(fakes.toasts().is_empty());
    assert_eq!(fakes.auto_start.enable_calls(), 0);
    assert_eq!(fakes.auto_start.disable_calls(), 0);
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);
    Ok(())
}

#[test]
fn save_config_only_applies_user_editable_fields_and_tracks_cleanup_confirmations() -> TestResult {
    let data = TempDir::new("save_config")?;
    let src = data.dir("src")?;
    let dst = data.dir("dst")?;
    let cleanup_a = data.dir("cleanup_a")?;
    let cleanup_b = data.dir("cleanup_b")?;
    let tag = "v2.0.0";
    let fakes = Fakes::with_transport(FakeTransport::replying(
        200,
        release_json(tag, &page_url(tag), "Release notes", false, false),
    ));
    let agent = fakes.accepted_agent(data.path())?;

    let stored_rule = add_rule(&agent, "PDFs", &src, &dst, &["pdf"]);
    let before = agent.snapshot();
    let accepted_unix = before.config.accepted_terms_unix;

    // The local profile is agent-owned too: a name set through its own
    // request survives a full SaveConfig.
    expect_ok(agent.handle(Request::SetProfileName {
        name: "Alex".to_string(),
    }));

    // Agent-owned fields in the incoming config are ignored; settings are
    // normalised (clamped days, sanitised donation URL).
    let mut incoming = before.config.clone();
    incoming.schema_version = 999;
    incoming.accepted_terms_version = Some("not-the-terms".to_string());
    incoming.accepted_terms_unix = Some(1);
    incoming.rules = vec![rule_with("Injected", &src, &dst, &["exe"])];
    incoming.last_cleanup_unix = Some(1);
    incoming.cleanup_confirmed_fingerprint = Some("bogus".to_string());
    incoming.skipped_version = Some("9.9.9".to_string());
    incoming.profile_name = "Injected".to_string();
    incoming.profile_picture = true;
    incoming.language = Language::Arabic;
    incoming.quiet_mode = true;
    incoming.paused = true;
    incoming.global_dry_run = true;
    incoming.cleanup_enabled = true;
    incoming.cleanup_folders = vec![cleanup_a.clone()];
    incoming.cleanup_after_days = 5;
    incoming.update_check_enabled = true;
    incoming.donation_url = Some("  https://example.org/donate  ".to_string());

    let snapshot = expect_ok(agent.handle(Request::SaveConfig {
        config: Box::new(incoming),
    }));
    assert_eq!(snapshot.config.schema_version, SCHEMA_VERSION);
    assert_eq!(
        snapshot.config.accepted_terms_version.as_deref(),
        Some(TERMS_VERSION)
    );
    assert_eq!(snapshot.config.accepted_terms_unix, accepted_unix);
    assert_eq!(snapshot.config.rules, vec![stored_rule.clone()]);
    assert_eq!(snapshot.config.last_cleanup_unix, None);
    assert_eq!(snapshot.config.cleanup_confirmed_fingerprint, None);
    assert_eq!(snapshot.config.skipped_version, None);
    assert_eq!(snapshot.config.profile_name, "Alex");
    assert!(!snapshot.config.profile_picture);
    assert_eq!(snapshot.config.language, Language::Arabic);
    assert!(snapshot.config.quiet_mode);
    assert!(snapshot.config.paused);
    assert!(snapshot.config.global_dry_run);
    assert!(snapshot.config.cleanup_enabled);
    assert_eq!(snapshot.config.cleanup_folders, vec![cleanup_a.clone()]);
    assert_eq!(snapshot.config.cleanup_after_days, 7);
    assert!(snapshot.config.update_check_enabled);
    assert_eq!(
        snapshot.config.donation_url.as_deref(),
        Some("https://example.org/donate")
    );
    assert_eq!(read_config(data.path())?, snapshot.config);

    // Quiet mode still offers the update but suppresses the toast.
    let (snapshot, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    match outcome {
        UpdateOutcome::Available(info) => assert_eq!(info.version, "2.0.0"),
        other => panic!("expected Available, got {other:?}"),
    }
    assert!(snapshot.update.is_some());
    assert!(fakes.toasts().is_empty());
    assert_eq!(fakes.transport.calls().len(), 1);

    // Upper clamp (3650 days) and turning update checks off drops the offer.
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.cleanup_after_days = 5000;
        cfg.update_check_enabled = false;
    }));
    assert_eq!(snapshot.config.cleanup_after_days, 3650);
    assert!(snapshot.update.is_none());
    assert_eq!(read_config(data.path())?.cleanup_after_days, 3650);

    // Donation URL sanitising table.
    let donation_cases: [(Option<&str>, Option<&str>); 11] = [
        (
            Some("  https://example.org/donate  "),
            Some("https://example.org/donate"),
        ),
        (Some("http://example.org/d"), Some("http://example.org/d")),
        (Some("https://example.org/a?b=c#d"), Some("https://example.org/a?b=c#d")),
        (Some("javascript:alert(1)"), None),
        (Some("https://user@example.org/donate"), None),
        (Some("https://example.org/do nate"), None),
        (Some("ftp://example.org/d"), None),
        (Some("   "), None),
        (Some("https://"), None),
        (Some("http://"), None),
        (None, None),
    ];
    for (raw, expected) in donation_cases {
        let snapshot = expect_ok(save_config(&agent, |cfg| {
            cfg.donation_url = raw.map(str::to_string);
        }));
        assert_eq!(
            snapshot.config.donation_url.as_deref(),
            expected,
            "raw donation URL {raw:?}"
        );
        assert_eq!(read_config(data.path())?.donation_url.as_deref(), expected);
    }

    // Cleanup preview / confirmation cache.
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.quiet_mode = false;
        cfg.language = Language::English;
        cfg.paused = false;
        cfg.cleanup_enabled = true;
        cfg.cleanup_folders = vec![cleanup_a.clone()];
        cfg.cleanup_after_days = 30;
    }));
    assert!(snapshot.file_ops_allowed);
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);

    let (snapshot, preview) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    assert!(!preview.fingerprint.is_empty());
    assert!(!snapshot.cleanup_confirmed);
    let fp30 = preview.fingerprint.clone();
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: fp30.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);
    assert_eq!(
        snapshot.config.cleanup_confirmed_fingerprint.as_deref(),
        Some(fp30.as_str())
    );
    assert!(snapshot.cleanup_due);
    assert_eq!(
        read_config(data.path())?.cleanup_confirmed_fingerprint.as_deref(),
        Some(fp30.as_str())
    );

    // An unrelated save keeps the confirmation and the pending preview.
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.quiet_mode = true;
        cfg.language = Language::Arabic;
    }));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: fp30.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);

    // Changing the age threshold invalidates the confirmation and the cache.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 15));
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: fp30.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );
    let (snapshot, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(!run.executed);
    assert_eq!(
        run.blocked.as_deref(),
        Some("cleanup must be previewed and confirmed first, and its settings have not changed since")
    );
    assert!(snapshot.config.last_cleanup_unix.is_none());

    // A fresh preview for 15 days has a different fingerprint from the 30-day one.
    let (_, preview2) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    assert_ne!(preview2.fingerprint, fp30);
    assert_eq!(preview2.days, 15);
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview2.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);

    // Changing the cleanup folders invalidates it as well.
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.cleanup_folders = vec![cleanup_a.clone(), cleanup_b.clone()];
    }));
    assert!(!snapshot.cleanup_confirmed);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: preview2.fingerprint.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );

    let (_, preview3) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    assert_eq!(preview3.folders.len(), 2);
    assert_eq!(preview3.days, 15);
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview3.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);

    // Saving the same effective settings keeps the confirmation and the preview.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 15));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview3.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);

    // Below the minimum clamps to 7 days and invalidates everything.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 1));
    assert_eq!(snapshot.config.cleanup_after_days, 7);
    assert!(!snapshot.cleanup_confirmed);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: preview3.fingerprint.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );
    Ok(())
}

#[test]
fn corrupt_config_recovers_from_backup_in_safe_mode_and_never_runs_files() -> TestResult {
    let data = TempDir::new("corrupt")?;
    let src = data.dir("src")?;
    let sorted = data.dir("sorted")?;
    let mut rule = rule_with("PDFs", &src, &sorted, &["pdf"]);
    rule.id = 777;
    rule.enabled = true;
    rule.previewed = true;
    let good = AppConfig {
        accepted_terms_version: Some(TERMS_VERSION.to_string()),
        accepted_terms_unix: Some(1_700_000_000),
        rules: vec![rule.clone()],
        ..AppConfig::default()
    };
    // Two saves: the second one backs up the first (good) config to `.bak`.
    save_config_to(data.path(), &good)?;
    save_config_to(data.path(), &good)?;
    assert!(data.join(CONFIG_BACKUP_FILE).exists());
    let garbage = "this is [not valid toml = = =";
    fs::write(data.join(CONFIG_FILE), garbage)?;

    let fakes = Fakes::new();
    let agent = fakes.agent(data.path())?;
    let snapshot = agent.snapshot();
    assert_eq!(snapshot.load_status, LoadKind::RecoveredFromBackup);
    assert!(snapshot.safe_mode);
    assert!(snapshot.config.paused);
    assert!(!snapshot.file_ops_allowed);
    assert!(!snapshot.show_onboarding);
    assert_eq!(
        snapshot.config.accepted_terms_version.as_deref(),
        Some(TERMS_VERSION)
    );
    assert_eq!(snapshot.config.rules, vec![rule.clone()]);
    // The corrupt primary is preserved and copied, the good backup is untouched.
    assert!(data.join(CONFIG_CORRUPT_PREFIX).exists());
    assert_eq!(fs::read_to_string(data.join(CONFIG_FILE))?, garbage);
    assert!(data.join(CONFIG_BACKUP_FILE).exists());

    // While gated, a new file in the watched folder is left alone.
    let mut worker = WorkerGuard::start(&agent)?;
    assert_eq!(agent.snapshot().watched_folders.len(), 1);
    fs::write(src.join("a.pdf"), b"a")?;
    thread::sleep(Duration::from_millis(1600));
    assert!(src.join("a.pdf").exists());
    assert!(!sorted.join("a.pdf").exists());
    let snapshot = agent.snapshot();
    assert!(snapshot.logs.is_empty());
    assert!(fakes.toasts().is_empty());

    // Saving settings cannot leave safe mode or unpause.
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.paused = false;
        cfg.quiet_mode = true;
    }));
    assert!(snapshot.safe_mode);
    assert!(snapshot.config.paused);
    assert!(snapshot.config.quiet_mode);
    assert!(!snapshot.file_ops_allowed);
    assert!(read_config(data.path())?.paused);

    match agent.set_paused(false) {
        Err(AgentError::Blocked(message)) => {
            assert_eq!(message, "review the recovered settings and resume before unpausing");
        }
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert!(agent.snapshot().config.paused);

    // Reviewing the recovered settings explicitly resumes.
    let snapshot = expect_ok(agent.handle(Request::ResumeAfterReview));
    assert!(!snapshot.safe_mode);
    assert!(!snapshot.config.paused);
    assert!(snapshot.file_ops_allowed);
    assert_eq!(snapshot.config.rules, vec![rule.clone()]);
    assert!(!read_config(data.path())?.paused);
    assert!(src.join("a.pdf").exists());
    assert!(!sorted.join("a.pdf").exists());

    // Turn quiet mode back off so the toast for the next move is visible.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.quiet_mode = false));
    assert!(!snapshot.config.quiet_mode);

    fs::write(src.join("c.pdf"), b"c")?;
    wait_until("c.pdf organized after review", Duration::from_secs(10), || {
        sorted.join("c.pdf").exists()
            && agent.snapshot().logs.len() == 1
            && fakes.toasts().len() == 1
    });
    let snapshot = agent.snapshot();
    assert_eq!(snapshot.logs[0].kind, LogKind::Moved);
    assert!(snapshot.logs[0].undoable);
    assert_eq!(entry_file(&snapshot.logs[0]), "c.pdf");
    assert_eq!(
        fakes.toasts(),
        vec![(
            PRODUCT_NAME.to_string(),
            moved_message(Language::English, "c.pdf", "sorted"),
        )]
    );
    assert_eq!(
        moved_message(Language::English, "c.pdf", "sorted"),
        "Moved c.pdf -> sorted"
    );
    assert!(
        src.join("a.pdf").exists(),
        "the file reported while gated must not be organized later"
    );
    assert!(!sorted.join("a.pdf").exists());
    assert_eq!(read_state(data.path())?.logs.len(), 1);
    worker.stop();
    Ok(())
}

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

#[test]
fn rule_lifecycle_preview_gate_material_edits_validation_and_order() -> TestResult {
    // Without accepted terms a rule can be stored but never previewed.
    let raw_data = TempDir::new("rules_raw")?;
    let raw_src = raw_data.dir("src")?;
    let raw_dst = raw_data.dir("sorted")?;
    let raw_fakes = Fakes::new();
    let raw = raw_fakes.agent(raw_data.path())?;
    let snapshot = expect_ok(upsert(
        &raw,
        rule_with("Raw PDFs", &raw_src, &raw_dst, &["pdf"]),
    ));
    let raw_rule = snapshot.config.rules[0].clone();
    assert_ne!(raw_rule.id, 0);
    let msg = expect_error(
        raw.handle(Request::PreviewRule {
            rule_id: raw_rule.id,
        }),
        ErrorCode::EulaRequired,
    );
    assert_eq!(msg, "the Terms of Use have not been accepted yet");
    assert!(!raw.snapshot().config.rules[0].previewed);
    assert!(!raw.snapshot().file_ops_allowed);
    drop(raw);

    let data = TempDir::new("rules")?;
    let src = data.dir("src")?;
    let sorted = data.dir("sorted")?;
    let sorted2 = data.dir("sorted2")?;
    let sorted3 = data.dir("sorted3")?;
    let fakes = Fakes::new();
    let agent = fakes.accepted_agent(data.path())?;

    // New rules always start disabled and unpreviewed, whatever the request says.
    let mut incoming = rule_with("PDFs", &src, &sorted, &["pdf"]);
    incoming.enabled = true;
    incoming.previewed = true;
    let snapshot = expect_ok(upsert(&agent, incoming));
    assert_eq!(snapshot.config.rules.len(), 1);
    let r1 = snapshot.config.rules[0].clone();
    assert_ne!(r1.id, 0);
    assert!(!r1.enabled);
    assert!(!r1.previewed);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Enabling before a preview is refused and changes nothing.
    let msg = expect_error(
        agent.handle(Request::SetRuleEnabled {
            rule_id: r1.id,
            enabled: true,
        }),
        ErrorCode::NotPreviewed,
    );
    assert_eq!(
        msg,
        format!(
            "rule {} must be previewed with a dry run before it can be enabled",
            r1.id
        )
    );
    let snapshot = agent.snapshot();
    assert!(!rule_by_id(&snapshot, r1.id).enabled);
    assert!(!rule_by_id(&snapshot, r1.id).previewed);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Preview marks it previewed (still disabled, nothing planned in an empty folder).
    let (snapshot, report) = expect_rule_preview(agent.handle(Request::PreviewRule { rule_id: r1.id }));
    assert_eq!(report.rule_id, r1.id);
    assert!(report.planned.is_empty());
    let previewed = rule_by_id(&snapshot, r1.id);
    assert!(previewed.previewed);
    assert!(!previewed.enabled);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Enable after preview.
    let snapshot = expect_ok(agent.handle(Request::SetRuleEnabled {
        rule_id: r1.id,
        enabled: true,
    }));
    assert!(rule_by_id(&snapshot, r1.id).enabled);
    assert!(rule_by_id(&snapshot, r1.id).previewed);
    assert_eq!(snapshot.watched_folders.len(), 1);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // A non-material edit (rename) keeps the enabled/previewed state.
    let mut renamed = rule_by_id(&snapshot, r1.id);
    renamed.name = "Renamed".to_string();
    let snapshot = expect_ok(upsert(&agent, renamed));
    let r1 = rule_by_id(&snapshot, r1.id);
    assert_eq!(r1.name, "Renamed");
    assert!(r1.enabled);
    assert!(r1.previewed);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // A material edit disables the rule and requires a fresh preview.
    let mut edited = r1.clone();
    edited.extensions = vec!["pdf".to_string(), "txt".to_string()];
    edited.enabled = true;
    edited.previewed = true;
    let snapshot = expect_ok(upsert(&agent, edited));
    let r1 = rule_by_id(&snapshot, r1.id);
    assert_eq!(r1.extensions, vec!["pdf".to_string(), "txt".to_string()]);
    assert!(!r1.enabled);
    assert!(!r1.previewed);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);
    let msg = expect_error(
        agent.handle(Request::SetRuleEnabled {
            rule_id: r1.id,
            enabled: true,
        }),
        ErrorCode::NotPreviewed,
    );
    assert_eq!(
        msg,
        format!(
            "rule {} must be previewed with a dry run before it can be enabled",
            r1.id
        )
    );

    // Preview again and enable.
    let r1 = preview_and_enable(&agent, r1.id);
    assert!(r1.enabled);
    assert!(r1.previewed);

    // An invalid edit rolls back completely: stored rule and flags are untouched.
    let before_rules = agent.snapshot().config.rules.clone();
    let persisted_before = read_config(data.path())?;
    let mut broken = r1.clone();
    broken.name = "Broken".to_string();
    broken.destination = src.clone();
    let msg = expect_error(upsert(&agent, broken), ErrorCode::Validation);
    assert!(
        msg.contains("rule 'Broken': the source and destination folders are the same"),
        "unexpected message: {msg}"
    );
    let snapshot = agent.snapshot();
    assert_eq!(snapshot.config.rules, before_rules);
    assert_eq!(rule_by_id(&snapshot, r1.id).name, "Renamed");
    assert!(rule_by_id(&snapshot, r1.id).enabled);
    assert!(rule_by_id(&snapshot, r1.id).previewed);
    assert_eq!(read_config(data.path())?, persisted_before);

    // An invalid new rule is rejected and not stored.
    let missing = rule_with("Missing source", &data.path().join("nope"), &sorted, &["pdf"]);
    let msg = expect_error(upsert(&agent, missing), ErrorCode::Validation);
    assert!(
        msg.contains("rule 'Missing source': the source folder does not exist"),
        "unexpected message: {msg}"
    );
    assert_eq!(agent.snapshot().config.rules, before_rules);
    assert_eq!(read_config(data.path())?, persisted_before);

    // Unknown rule ids fail with NotFound everywhere.
    let mut ghost = r1.clone();
    ghost.id = 999_999;
    for request in [
        Request::UpsertRule {
            rule: Box::new(ghost),
        },
        Request::SetRuleEnabled {
            rule_id: 999_999,
            enabled: true,
        },
        Request::SetRuleEnabled {
            rule_id: 999_999,
            enabled: false,
        },
        Request::PreviewRule { rule_id: 999_999 },
        Request::DeleteRule { rule_id: 999_999 },
    ] {
        let msg = expect_error(agent.handle(request), ErrorCode::NotFound);
        assert_eq!(msg, "rule 999999 was not found");
    }
    assert_eq!(agent.snapshot().config.rules, before_rules);

    // Reordering requires every existing rule exactly once.
    let r2 = add_rule(&agent, "Text", &src, &sorted2, &["txt"]);
    let r3 = add_rule(&agent, "Images", &src, &sorted3, &["png"]);
    let order = [r1.id, r2.id, r3.id];
    let before_rules = agent.snapshot().config.rules.clone();
    assert_eq!(
        before_rules.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        order
    );
    let persisted_before = read_config(data.path())?;
    for bad in [
        vec![r1.id, r2.id],
        vec![r1.id, r1.id, r2.id],
        vec![r1.id, r2.id, 999_999],
        Vec::new(),
    ] {
        let msg = expect_error(
            agent.handle(Request::ReorderRules { rule_ids: bad }),
            ErrorCode::BadRequest,
        );
        assert_eq!(
            msg,
            "the new rule order must list every existing rule exactly once"
        );
    }
    assert_eq!(agent.snapshot().config.rules, before_rules);
    assert_eq!(read_config(data.path())?, persisted_before);

    let snapshot = expect_ok(agent.handle(Request::ReorderRules {
        rule_ids: vec![r3.id, r1.id, r2.id],
    }));
    assert_eq!(
        snapshot.config.rules.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        [r3.id, r1.id, r2.id]
    );
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    let snapshot = expect_ok(agent.handle(Request::DeleteRule { rule_id: r2.id }));
    assert_eq!(
        snapshot.config.rules.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        [r3.id, r1.id]
    );
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);
    let msg = expect_error(
        agent.handle(Request::DeleteRule { rule_id: r2.id }),
        ErrorCode::NotFound,
    );
    assert_eq!(msg, format!("rule {} was not found", r2.id));
    Ok(())
}

// ---------------------------------------------------------------------------
// Worker: watcher, pause, quiet mode, undo
// ---------------------------------------------------------------------------

#[test]
fn watcher_organizes_respects_quiet_and_pause_and_undo_restores() -> TestResult {
    let data = TempDir::new("watcher")?;
    let src = data.dir("src")?;
    let sorted = data.dir("sorted")?;
    let fakes = Fakes::new();
    let agent = fakes.accepted_agent(data.path())?;

    let rule = add_rule(&agent, "PDFs", &src, &sorted, &["pdf"]);
    let (_, report) = expect_rule_preview(agent.handle(Request::PreviewRule { rule_id: rule.id }));
    assert_eq!(report.rule_id, rule.id);
    let snapshot = expect_ok(agent.handle(Request::SetRuleEnabled {
        rule_id: rule.id,
        enabled: true,
    }));
    assert!(snapshot.file_ops_allowed);
    assert_eq!(snapshot.watched_folders.len(), 1);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    let mut worker = WorkerGuard::start(&agent)?;
    thread::sleep(Duration::from_millis(900));

    // First file: moved, logged, persisted and toasted.
    fs::write(src.join("first.pdf"), b"first")?;
    wait_until("first.pdf moved", Duration::from_secs(10), || {
        sorted.join("first.pdf").exists()
            && agent.snapshot().logs.len() == 1
            && fakes.toasts().len() == 1
    });
    let snapshot = agent.snapshot();
    assert!(!src.join("first.pdf").exists());
    assert_eq!(snapshot.logs.len(), 1);
    let first = &snapshot.logs[0];
    assert_eq!(first.kind, LogKind::Moved);
    assert!(first.undoable);
    assert_eq!(entry_file(first), "first.pdf");
    let first_from = first.from.as_deref().ok_or("first entry has no source")?;
    let first_to = first.to.as_deref().ok_or("first entry has no destination")?;
    assert_eq!(parent_name(first_from), "src");
    assert_eq!(parent_name(first_to), "sorted");
    let last = snapshot
        .last_organized
        .clone()
        .ok_or("no last_organized after the first move")?;
    assert_eq!(last.to.as_deref(), Some(first_to));
    assert!(snapshot.stats.files_organized >= 1);
    assert_eq!(snapshot.config.language, Language::English);
    assert!(!snapshot.config.quiet_mode);
    assert!(!snapshot.config.paused);
    assert_eq!(
        fakes.toasts(),
        vec![(
            PRODUCT_NAME.to_string(),
            moved_message(Language::English, "first.pdf", "sorted"),
        )]
    );
    assert_eq!(
        moved_message(Language::English, "first.pdf", "sorted"),
        "Moved first.pdf -> sorted"
    );
    assert_eq!(read_state(data.path())?.logs.len(), 1);

    // Quiet mode: the second file is still organized, but no toast appears.
    let snapshot = snapshot_of(agent.set_quiet_mode(true));
    assert!(snapshot.config.quiet_mode);
    assert!(read_config(data.path())?.quiet_mode);
    fs::write(src.join("second.pdf"), b"second")?;
    wait_until("second.pdf moved", Duration::from_secs(10), || {
        sorted.join("second.pdf").exists() && agent.snapshot().logs.len() == 2
    });
    thread::sleep(Duration::from_millis(200));
    let snapshot = agent.snapshot();
    assert_eq!(entry_file(&snapshot.logs[0]), "second.pdf");
    assert_eq!(fakes.toasts().len(), 1);
    let snapshot = snapshot_of(agent.set_quiet_mode(false));
    assert!(!snapshot.config.quiet_mode);
    assert!(!read_config(data.path())?.quiet_mode);

    // Paused: a file that arrives while paused stays where it is, now and later.
    let snapshot = snapshot_of(agent.set_paused(true));
    assert!(snapshot.config.paused);
    assert!(!snapshot.file_ops_allowed);
    assert!(read_config(data.path())?.paused);
    fs::write(src.join("third.pdf"), b"third")?;
    thread::sleep(Duration::from_millis(1600));
    assert!(src.join("third.pdf").exists());
    assert!(!sorted.join("third.pdf").exists());
    let snapshot = agent.snapshot();
    assert_eq!(snapshot.logs.len(), 2);
    assert_eq!(fakes.toasts().len(), 1);

    // Resuming organizes new files only.
    let snapshot = snapshot_of(agent.set_paused(false));
    assert!(!snapshot.config.paused);
    assert!(snapshot.file_ops_allowed);
    assert!(!read_config(data.path())?.paused);
    fs::write(src.join("fourth.pdf"), b"fourth")?;
    wait_until("fourth.pdf moved", Duration::from_secs(10), || {
        sorted.join("fourth.pdf").exists()
            && agent.snapshot().logs.len() == 3
            && fakes.toasts().len() == 2
    });
    let snapshot = agent.snapshot();
    assert!(src.join("third.pdf").exists());
    assert!(!sorted.join("third.pdf").exists());
    let logged: Vec<String> = snapshot.logs.iter().map(entry_file).collect();
    assert_eq!(logged, ["fourth.pdf", "second.pdf", "first.pdf"]);
    assert_eq!(
        fakes.toasts()[1],
        (
            PRODUCT_NAME.to_string(),
            moved_message(Language::English, "fourth.pdf", "sorted")
        )
    );
    assert_eq!(entry_file(snapshot.last_organized.as_ref().ok_or("no last_organized")?), "fourth.pdf");

    // Stop the worker before undoing so nothing re-organizes the restored files.
    worker.stop();

    // Undo the newest move, then a specific entry, then the last remaining one.
    let (snapshot, outcome) = expect_undo(agent.handle(Request::UndoLast));
    assert_eq!(outcome.outcome, "restored");
    assert!(!sorted.join("fourth.pdf").exists());
    assert!(src.join("fourth.pdf").exists());
    assert!(!snapshot.logs[0].undoable);
    assert_eq!(
        snapshot.last_organized.as_ref().map(entry_file),
        Some("second.pdf".to_string())
    );

    let (snapshot, outcome) = expect_undo(agent.handle(Request::UndoEntry { index: 1 }));
    assert_eq!(outcome.outcome, "restored");
    assert!(!sorted.join("second.pdf").exists());
    assert!(src.join("second.pdf").exists());
    assert!(!snapshot.logs[1].undoable);
    assert_eq!(
        snapshot.last_organized.as_ref().map(entry_file),
        Some("first.pdf".to_string())
    );

    let (snapshot, outcome) = expect_undo(agent.handle(Request::UndoLast));
    assert_eq!(outcome.outcome, "restored");
    assert!(!sorted.join("first.pdf").exists());
    assert!(src.join("first.pdf").exists());
    assert!(snapshot.logs.iter().all(|entry| !entry.undoable));
    assert!(snapshot.last_organized.is_none());

    // Nothing left to undo.
    let (snapshot, outcome) = expect_undo(agent.handle(Request::UndoLast));
    assert_eq!(outcome.outcome, "not_undoable");
    assert_eq!(outcome.reason.as_deref(), Some("there is nothing to undo"));
    assert!(outcome.from.is_none());
    assert!(outcome.to.is_none());
    assert!(outcome.path.is_none());
    assert_eq!(snapshot.logs.len(), 3);
    assert!(snapshot.logs.iter().all(|entry| !entry.undoable));
    assert!(snapshot
        .logs
        .iter()
        .all(|entry| entry.from.as_deref().map(file_name_of).as_deref() != Some("third.pdf")
            && entry.to.as_deref().map(file_name_of).as_deref() != Some("third.pdf")));

    // Persisted activity: three entries, none undoable, and no mention of third.pdf.
    let state_text = fs::read_to_string(data.join(STATE_FILE))?;
    assert!(state_text.contains("undoable = false"));
    assert!(!state_text.contains("undoable = true"));
    let persisted = read_state(data.path())?;
    assert_eq!(persisted.logs.len(), 3);
    assert!(persisted.logs.iter().all(|entry| !entry.undoable));
    assert!(persisted.logs.iter().all(|entry| entry_file(entry) != "third.pdf"));
    Ok(())
}

#[test]
fn undo_restores_into_a_watched_folder_without_the_enabled_rule_moving_it_again() -> TestResult {
    let data = TempDir::new("undo_quiet")?;
    let src = data.dir("src")?;
    let sorted = data.dir("sorted")?;
    let fakes = Fakes::new();
    let agent = fakes.accepted_agent(data.path())?;

    let rule = add_rule(&agent, "PDFs", &src, &sorted, &["pdf"]);
    preview_and_enable(&agent, rule.id);
    let mut worker = WorkerGuard::start(&agent)?;
    thread::sleep(Duration::from_millis(900));

    fs::write(src.join("first.pdf"), b"first")?;
    wait_until("first.pdf moved", Duration::from_secs(10), || {
        sorted.join("first.pdf").exists() && agent.snapshot().logs.len() == 1
    });

    // Undo while the worker and the enabled rule are still running.
    let (snapshot, outcome) = expect_undo(agent.handle(Request::UndoLast));
    assert_eq!(outcome.outcome, "restored");
    assert!(src.join("first.pdf").exists());
    assert!(!sorted.join("first.pdf").exists());
    let moved_before = snapshot.stats.files_organized;

    // Wait longer than the watcher debounce plus several worker polls: the
    // restore must not be treated as a new arrival by the enabled rule.
    thread::sleep(Duration::from_millis(1800));
    let snapshot = agent.snapshot();
    assert!(
        src.join("first.pdf").exists(),
        "the restored file was moved again right after Undo"
    );
    assert!(!sorted.join("first.pdf").exists());
    assert_eq!(snapshot.logs.len(), 1, "Undo led to a second move entry");
    assert_eq!(snapshot.stats.files_organized, moved_before);

    // The watcher still organizes genuinely new files afterwards.
    fs::write(src.join("later.pdf"), b"later")?;
    wait_until("later.pdf moved", Duration::from_secs(10), || {
        sorted.join("later.pdf").exists() && agent.snapshot().logs.len() == 2
    });
    assert!(src.join("first.pdf").exists());
    assert!(sorted.join("later.pdf").exists());
    worker.stop();
    Ok(())
}

// ---------------------------------------------------------------------------
// Weekly cleanup: preview, confirm, run, schedule
// ---------------------------------------------------------------------------

#[test]
fn cleanup_requires_terms_preview_and_confirmation_and_runs_when_due() -> TestResult {
    let data = TempDir::new("cleanup")?;
    let cleanup_a = data.dir("cleanup_a")?;
    let cleanup_b = data.dir("cleanup_b")?;
    let old_bin = cleanup_a.join("old.bin");
    fs::write(&old_bin, b"old")?;
    let fakes = Fakes::new();
    let agent = fakes.agent(data.path())?;

    // Before the terms are accepted nothing can be previewed, confirmed or run.
    let msg = expect_error(agent.handle(Request::PreviewCleanup), ErrorCode::EulaRequired);
    assert_eq!(msg, "the Terms of Use have not been accepted yet");
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: "anything".to_string(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );
    let (snapshot, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(!run.executed);
    assert_eq!(
        run.blocked.as_deref(),
        Some("the Terms of Use have not been accepted yet")
    );
    assert!(run.recycled.is_empty());
    assert_eq!(run.eligible, 0);
    assert!(snapshot.config.last_cleanup_unix.is_none());
    assert!(old_bin.exists());
    assert!(fakes.toasts().is_empty());

    expect_ok(agent.handle(Request::AcceptTerms));
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.cleanup_enabled = true;
        cfg.cleanup_folders = vec![cleanup_a.clone()];
        cfg.cleanup_after_days = 30;
        cfg.paused = false;
    }));
    assert!(snapshot.file_ops_allowed);
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);

    // Configured but never previewed: the run is blocked.
    let (snapshot, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(!run.executed);
    assert_eq!(
        run.blocked.as_deref(),
        Some("cleanup must be previewed and confirmed first, and its settings have not changed since")
    );
    assert!(snapshot.config.last_cleanup_unix.is_none());
    assert!(old_bin.exists());

    // Preview: the fresh file is examined (and its first-seen time recorded in
    // state.toml) but it is far too new to be recycled.
    let (snapshot, preview) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    assert!(!preview.fingerprint.is_empty());
    assert!(preview.items.is_empty());
    assert_eq!(preview.days, 30);
    assert!(preview.refused_folders.is_empty());
    assert_eq!(preview.folders.len(), 1);
    assert!(!snapshot.cleanup_confirmed);
    let state_text = fs::read_to_string(data.join(STATE_FILE))?;
    assert!(state_text.contains("first_seen"));
    assert!(state_text.contains("old.bin"));

    // A preview can only be confirmed with its own fingerprint.
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: "not-the-preview".to_string(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(msg, "this cleanup preview is out of date; preview cleanup again");
    assert!(!agent.snapshot().cleanup_confirmed);

    let fp = preview.fingerprint.clone();
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: fp.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);
    assert_eq!(
        snapshot.config.cleanup_confirmed_fingerprint.as_deref(),
        Some(fp.as_str())
    );
    assert!(snapshot.cleanup_due);
    assert_eq!(
        read_config(data.path())?.cleanup_confirmed_fingerprint.as_deref(),
        Some(fp.as_str())
    );

    // Running now: executes, records the run, and clears the pending preview.
    let before_run = unix_now();
    let (snapshot, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(run.executed);
    assert!(run.blocked.is_none());
    assert!(run.recycled.is_empty());
    assert_eq!(run.eligible, 0);
    assert_eq!(run.bytes, 0);
    assert!(old_bin.exists());
    let last = snapshot
        .config
        .last_cleanup_unix
        .ok_or("a completed cleanup run must be recorded")?;
    assert!(last >= before_run - 5, "last_cleanup_unix {last} is older than the run start {before_run}");
    assert!(!snapshot.cleanup_due);
    assert_eq!(read_config(data.path())?.last_cleanup_unix, Some(last));
    assert!(fakes.toasts().is_empty());
    assert!(snapshot.logs.is_empty());

    // The executed run consumed the preview: confirming it again is refused.
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: fp.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );

    // A new preview + confirm, then a changed age threshold invalidates both.
    let (_, preview2) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview2.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 15));
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: preview2.fingerprint.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );
    let (_, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(!run.executed);
    assert_eq!(
        run.blocked.as_deref(),
        Some("cleanup must be previewed and confirmed first, and its settings have not changed since")
    );

    // A new preview + confirm, then a changed folder list invalidates both.
    let (_, preview3) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview3.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(save_config(&agent, |cfg| {
        cfg.cleanup_folders = vec![cleanup_a.clone(), cleanup_b.clone()];
    }));
    assert!(!snapshot.cleanup_confirmed);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: preview3.fingerprint.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );

    // A new preview + confirm, then saving the same effective settings keeps it,
    // while lowering the threshold to 1 day clamps to 7 and invalidates it.
    let (_, preview4) = expect_cleanup_preview(agent.handle(Request::PreviewCleanup));
    assert_eq!(preview4.folders.len(), 2);
    let snapshot = expect_ok(agent.handle(Request::ConfirmCleanup {
        fingerprint: preview4.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 15));
    assert!(snapshot.cleanup_confirmed);
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.cleanup_after_days = 1));
    assert_eq!(snapshot.config.cleanup_after_days, 7);
    assert!(!snapshot.cleanup_confirmed);
    let msg = expect_error(
        agent.handle(Request::ConfirmCleanup {
            fingerprint: preview4.fingerprint.clone(),
        }),
        ErrorCode::Blocked,
    );
    assert_eq!(
        msg,
        "there is no cleanup preview to confirm; preview cleanup again"
    );
    drop(agent);

    // Scheduled cleanup: the worker runs a due, confirmed cleanup on its own,
    // reports nothing as a toast when nothing was recycled, and records the run.
    let sched = TempDir::new("cleanup_sched")?;
    let sched_dir = sched.dir("sched_cleanup")?;
    let sched_bin = sched_dir.join("sched.bin");
    fs::write(&sched_bin, b"sched")?;
    let sched_fakes = Fakes::new();
    let sched_agent = sched_fakes.accepted_agent(sched.path())?;
    expect_ok(save_config(&sched_agent, |cfg| {
        cfg.cleanup_enabled = true;
        cfg.cleanup_folders = vec![sched_dir.clone()];
        cfg.cleanup_after_days = 30;
    }));
    let (_, sched_preview) = expect_cleanup_preview(sched_agent.handle(Request::PreviewCleanup));
    let snapshot = expect_ok(sched_agent.handle(Request::ConfirmCleanup {
        fingerprint: sched_preview.fingerprint.clone(),
    }));
    assert!(snapshot.cleanup_due);

    let mut worker = WorkerGuard::start(&sched_agent)?;
    wait_until("scheduled cleanup", Duration::from_secs(10), || {
        sched_agent.snapshot().config.last_cleanup_unix.is_some()
    });
    let snapshot = sched_agent.snapshot();
    worker.stop();
    assert!(sched_bin.exists());
    assert!(!snapshot.cleanup_due);
    let sched_last = snapshot
        .config
        .last_cleanup_unix
        .ok_or("scheduled cleanup did not record its run time")?;
    assert_eq!(read_config(sched.path())?.last_cleanup_unix, Some(sched_last));
    assert!(snapshot.logs.is_empty());
    assert!(sched_fakes.toasts().is_empty());
    assert!(sched_fakes.transport.calls().is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Rules files: export / import
// ---------------------------------------------------------------------------

#[test]
fn rules_export_import_round_trip_sanitizes_and_rejects_bad_files() -> TestResult {
    let data = TempDir::new("rules_io")?;
    let src1 = data.dir("src1")?;
    let dst1 = data.dir("dst1")?;
    let src2 = data.dir("src2")?;
    let dst2 = data.dir("dst2")?;
    let files_dir = data.dir("files")?;
    let fakes = Fakes::new();
    let agent = fakes.accepted_agent(data.path())?;

    let rule1_new = add_rule(&agent, "PDFs", &src1, &dst1, &["pdf"]);
    let rule1 = preview_and_enable(&agent, rule1_new.id);
    assert!(rule1.enabled);
    assert!(rule1.previewed);
    let rule2 = add_rule(&agent, "Text", &src2, &dst2, &["txt"]);
    assert!(!rule2.enabled);
    assert!(!rule2.previewed);

    // Export as JSON.
    let json_path = files_dir.join("rules.json");
    let (snapshot, exported_path, count) =
        expect_exported(agent.handle(Request::ExportRules { path: json_path.clone() }));
    assert_eq!(count, 2);
    assert_eq!(exported_path, json_path);
    assert_eq!(snapshot.config.rules, vec![rule1.clone(), rule2.clone()]);
    let exported_json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json_path)?)?;
    assert_eq!(exported_json["format"], "sorta-rules");
    assert_eq!(exported_json["version"], 1);
    let json_rules = exported_json["rules"]
        .as_array()
        .ok_or("exported JSON has no rules array")?;
    assert_eq!(json_rules.len(), 2);
    assert_eq!(json_rules[0]["id"], serde_json::json!(rule1.id));
    assert_eq!(json_rules[0]["name"], "PDFs");
    assert_eq!(json_rules[1]["name"], "Text");

    // Export as TOML.
    let toml_path = files_dir.join("rules.toml");
    let (snapshot, exported_path, count) =
        expect_exported(agent.handle(Request::ExportRules { path: toml_path.clone() }));
    assert_eq!(count, 2);
    assert_eq!(exported_path, toml_path);
    assert_eq!(snapshot.config.rules, vec![rule1.clone(), rule2.clone()]);
    let exported_toml: toml::Value = toml::from_str(&fs::read_to_string(&toml_path)?)?;
    assert_eq!(
        exported_toml.get("format").and_then(toml::Value::as_str),
        Some("sorta-rules")
    );
    assert_eq!(
        exported_toml.get("version").and_then(toml::Value::as_integer),
        Some(1)
    );
    let toml_rules = exported_toml
        .get("rules")
        .and_then(toml::Value::as_array)
        .ok_or("exported TOML has no rules array")?;
    assert_eq!(toml_rules.len(), 2);
    assert_eq!(
        toml_rules[0].get("name").and_then(toml::Value::as_str),
        Some("PDFs")
    );
    assert_eq!(
        toml_rules[1].get("name").and_then(toml::Value::as_str),
        Some("Text")
    );

    // Only .toml / .json names are accepted for export.
    for bad_name in ["rules.txt", "rules", "rules.json.bak"] {
        let path = files_dir.join(bad_name);
        let msg = expect_error(
            agent.handle(Request::ExportRules { path: path.clone() }),
            ErrorCode::BadRequest,
        );
        assert_eq!(msg, "the rules file name must end in .toml or .json");
        assert!(!path.exists());
    }
    let missing_parent = data.path().join("missing_dir").join("rules.json");
    let msg = expect_error(
        agent.handle(Request::ExportRules {
            path: missing_parent.clone(),
        }),
        ErrorCode::Io,
    );
    assert!(
        msg.starts_with(&format!("could not write {}", missing_parent.display())),
        "unexpected message: {msg}"
    );
    assert!(!missing_parent.exists());

    // Import the JSON export: two fresh, disabled and unpreviewed copies are added.
    let existing_ids: HashSet<u64> = [rule1.id, rule2.id].into_iter().collect();
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: json_path.clone() }));
    assert!(rejected.is_empty());
    assert_eq!(accepted.len(), 2);
    assert_eq!(snapshot.config.rules.len(), 4);
    assert_eq!(snapshot.config.rules[..2], [rule1.clone(), rule2.clone()]);
    for (imported, original) in accepted.iter().zip([&rule1, &rule2]) {
        assert_ne!(imported.id, 0);
        assert!(!existing_ids.contains(&imported.id));
        assert!(!imported.enabled);
        assert!(!imported.previewed);
        assert_eq!(imported.name, original.name);
        assert_eq!(imported.source, original.source);
        assert_eq!(imported.destination, original.destination);
        assert_eq!(imported.extensions, original.extensions);
    }
    assert_ne!(accepted[0].id, accepted[1].id);
    assert_eq!(snapshot.config.rules[2..], accepted[..]);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Import the TOML export the same way.
    let before_rules = snapshot.config.rules.clone();
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: toml_path.clone() }));
    assert!(rejected.is_empty());
    assert_eq!(accepted.len(), 2);
    assert_eq!(snapshot.config.rules.len(), 6);
    assert_eq!(snapshot.config.rules[..4], before_rules[..]);
    let known_ids: HashSet<u64> = before_rules.iter().map(|rule| rule.id).collect();
    for (imported, original) in accepted.iter().zip([&rule1, &rule2]) {
        assert_ne!(imported.id, 0);
        assert!(!known_ids.contains(&imported.id));
        assert!(!imported.enabled);
        assert!(!imported.previewed);
        assert_eq!(imported.name, original.name);
        assert_eq!(imported.source, original.source);
        assert_eq!(imported.destination, original.destination);
        assert_eq!(imported.extensions, original.extensions);
    }
    assert_ne!(accepted[0].id, accepted[1].id);
    assert_eq!(snapshot.config.rules[4..], accepted[..]);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // A bare JSON array: valid rules are normalised, invalid ones reported.
    let mut good_a = rule_with(
        "  Normalised  ",
        &src1,
        &dst1,
        &[" .PDF ", "Docx", "", "   ", ".png"],
    );
    good_a.id = 900_001;
    good_a.enabled = true;
    good_a.previewed = true;
    let mut good_b = rule_with("Plain", &src2, &dst2, &["txt"]);
    good_b.id = 900_002;
    good_b.enabled = true;
    good_b.previewed = true;
    let mut same = rule_with("Same", &src1, &src1, &["pdf"]);
    same.id = 900_003;
    let mut missing = rule_with("Missing", &data.path().join("ws").join("nope"), &dst1, &["pdf"]);
    missing.id = 900_004;
    let array_path = files_dir.join("import_array.json");
    fs::write(
        &array_path,
        serde_json::to_string_pretty(&[good_a.clone(), good_b.clone(), same, missing])?,
    )?;

    let ids_before: HashSet<u64> = agent.snapshot().config.rules.iter().map(|rule| rule.id).collect();
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: array_path }));
    assert_eq!(accepted.len(), 2);
    assert_eq!(rejected.len(), 2);
    assert_eq!(rejected[0].name, "Same");
    assert!(
        rejected[0]
            .reasons
            .iter()
            .any(|reason| reason.contains("source and destination folders are the same")),
        "reasons: {:?}",
        rejected[0].reasons
    );
    assert_eq!(rejected[1].name, "Missing");
    assert!(
        rejected[1]
            .reasons
            .iter()
            .any(|reason| reason.contains("source folder does not exist")),
        "reasons: {:?}",
        rejected[1].reasons
    );
    assert!(!rejected[0].reasons.is_empty());
    assert!(!rejected[1].reasons.is_empty());

    let first = &accepted[0];
    assert_eq!(first.name, "  Normalised  ");
    assert_eq!(
        first.extensions,
        vec!["pdf".to_string(), "docx".to_string(), "png".to_string()]
    );
    assert_ne!(first.id, 0);
    assert_ne!(first.id, 900_001);
    assert!(!ids_before.contains(&first.id));
    assert!(!first.enabled);
    assert!(!first.previewed);
    assert_eq!(first.source, src1);
    assert_eq!(first.destination, dst1);
    let second = &accepted[1];
    assert_eq!(second.name, "Plain");
    assert_ne!(second.id, 0);
    assert_ne!(second.id, 900_002);
    assert!(!ids_before.contains(&second.id));
    assert_ne!(second.id, first.id);
    assert!(!second.enabled);
    assert!(!second.previewed);
    assert_eq!(snapshot.config.rules.len(), 8);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Malformed files are refused with a clear error and change nothing.
    let import_err = |name: &str, content: &[u8], code: ErrorCode| -> Result<String, Box<dyn Error>> {
        let path = files_dir.join(name);
        fs::write(&path, content)?;
        Ok(expect_error(agent.handle(Request::ImportRules { path }), code))
    };

    let msg = import_err(
        "wrong_format.json",
        br#"{"format":"other-app","version":1,"rules":[]}"#,
        ErrorCode::BadRequest,
    )?;
    assert!(msg.contains("not a Sorta rules export"), "unexpected message: {msg}");
    assert!(msg.contains("other-app"), "unexpected message: {msg}");
    let msg = import_err(
        "wrong_version.json",
        br#"{"format":"sorta-rules","version":2,"rules":[]}"#,
        ErrorCode::BadRequest,
    )?;
    assert!(msg.contains("unsupported version 2"), "unexpected message: {msg}");
    let msg = import_err(
        "no_rules.json",
        br#"{"format":"sorta-rules","version":1}"#,
        ErrorCode::BadRequest,
    )?;
    assert!(
        msg.contains("not a valid Sorta rules document"),
        "unexpected message: {msg}"
    );
    let msg = import_err("broken.json", b"{ not json", ErrorCode::BadRequest)?;
    assert!(msg.contains("not valid JSON"), "unexpected message: {msg}");
    let msg = import_err("scalar.json", b"42", ErrorCode::BadRequest)?;
    assert_eq!(
        msg,
        "the rules file must contain a list of rules or a Sorta rules document"
    );

    let rules_slice = std::slice::from_ref(&rule1);
    let doc = TomlDoc {
        format: "other-app",
        version: 1,
        rules: rules_slice,
    };
    let msg = import_err(
        "wrong_format.toml",
        toml::to_string(&doc)?.as_bytes(),
        ErrorCode::BadRequest,
    )?;
    assert!(msg.contains("not a Sorta rules export"), "unexpected message: {msg}");
    let doc = TomlDoc {
        format: "sorta-rules",
        version: 3,
        rules: rules_slice,
    };
    let msg = import_err(
        "wrong_version.toml",
        toml::to_string(&doc)?.as_bytes(),
        ErrorCode::BadRequest,
    )?;
    assert!(msg.contains("unsupported version 3"), "unexpected message: {msg}");

    // An empty list is valid and adds nothing.
    let empty_path = files_dir.join("empty.json");
    fs::write(&empty_path, b"[]")?;
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: empty_path }));
    assert!(accepted.is_empty());
    assert!(rejected.is_empty());
    assert_eq!(snapshot.config.rules.len(), 8);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // A bare TOML `[[rules]]` document and a bare JSON array are both detected
    // even when the extension is neither .toml nor .json.
    let plain = rule_with("Plain", &src2, &dst2, &["txt"]);
    let sniff_toml_path = files_dir.join("sniff_toml.rules");
    fs::write(
        &sniff_toml_path,
        toml::to_string(&BareToml {
            rules: std::slice::from_ref(&plain),
        })?,
    )?;
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: sniff_toml_path }));
    assert!(rejected.is_empty());
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].name, "Plain");
    assert!(!accepted[0].enabled);
    assert!(!accepted[0].previewed);
    assert_eq!(snapshot.config.rules.len(), 9);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    let sniff_json_path = files_dir.join("sniff_json.txt");
    fs::write(&sniff_json_path, serde_json::to_string(&[plain])?)?;
    let (snapshot, accepted, rejected) =
        expect_imported(agent.handle(Request::ImportRules { path: sniff_json_path }));
    assert!(rejected.is_empty());
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0].name, "Plain");
    assert!(!accepted[0].enabled);
    assert!(!accepted[0].previewed);
    assert_eq!(snapshot.config.rules.len(), 10);
    assert_eq!(read_config(data.path())?.rules, snapshot.config.rules);

    // Garbage, missing paths, folders, non-UTF-8 and oversized files.
    let msg = import_err(
        "garbage.dat",
        b"this is neither json nor toml {{{",
        ErrorCode::BadRequest,
    )?;
    assert!(
        msg.contains("not valid Sorta TOML rules"),
        "unexpected message: {msg}"
    );

    let missing_path = files_dir.join("nope.json");
    let msg = expect_error(
        agent.handle(Request::ImportRules {
            path: missing_path.clone(),
        }),
        ErrorCode::NotFound,
    );
    assert_eq!(
        msg,
        format!("the rules file {} was not found", missing_path.display())
    );

    let msg = expect_error(
        agent.handle(Request::ImportRules {
            path: files_dir.clone(),
        }),
        ErrorCode::BadRequest,
    );
    assert_eq!(msg, format!("{} is not a file", files_dir.display()));

    let binary_path = files_dir.join("binary.json");
    fs::write(&binary_path, [0xff, 0xfe, 0x00, 0x7b])?;
    let msg = expect_error(
        agent.handle(Request::ImportRules {
            path: binary_path.clone(),
        }),
        ErrorCode::BadRequest,
    );
    assert_eq!(msg, format!("{} is not valid UTF-8", binary_path.display()));

    let large_path = files_dir.join("large.json");
    fs::write(&large_path, vec![b' '; 2 * 1024 * 1024 + 1])?;
    let msg = expect_error(
        agent.handle(Request::ImportRules { path: large_path }),
        ErrorCode::BadRequest,
    );
    assert!(msg.contains("too large"), "unexpected message: {msg}");

    // None of the failures changed the rule list: ten rules, all ids unique.
    let rules = agent.snapshot().config.rules;
    assert_eq!(rules.len(), 10);
    let unique: HashSet<u64> = rules.iter().map(|rule| rule.id).collect();
    assert_eq!(unique.len(), rules.len());
    assert_eq!(read_config(data.path())?.rules, rules);
    Ok(())
}

// ---------------------------------------------------------------------------
// Start with Windows and factory reset
// ---------------------------------------------------------------------------

#[test]
fn auto_start_is_opt_in_and_factory_reset_clears_settings_but_never_user_files() -> TestResult {
    let data = TempDir::new("autostart")?;
    let seeded = AgentState {
        schema_version: STATE_SCHEMA_VERSION,
        stats: Stats {
            duplicates_saved_bytes: 4096,
            cleaned_this_month_bytes: 2048,
            files_organized: 7,
            month_key: "2026-12".to_string(),
        },
        logs: vec![LogEntry {
            unix: 1_700_000_000,
            kind: LogKind::Moved,
            from: Some(PathBuf::from(r"C:\somewhere\a.txt")),
            to: Some(PathBuf::from(r"C:\somewhere\sorted\a.txt")),
            undoable: true,
            size: Some(3),
            blake3: Some("abc".to_string()),
        }],
        first_seen: vec![SeenFile {
            path: PathBuf::from(r"C:\somewhere\old.bin"),
            first_seen_unix: 1_700_000_000,
        }],
    };
    save_agent_state_to(data.path(), &seeded)?;
    let fakes = Fakes::new();
    let agent = fakes.agent(data.path())?;

    // Loading never touches auto-start or writes config.toml; the saved activity is loaded.
    let snapshot = agent.snapshot();
    assert_eq!(snapshot.logs.len(), 1);
    assert_eq!(
        snapshot.logs[0].from.as_deref(),
        Some(Path::new(r"C:\somewhere\a.txt"))
    );
    assert_eq!(snapshot.stats.files_organized, 7);
    assert!(!snapshot.auto_start);
    assert_eq!(fakes.auto_start.enable_calls(), 0);
    assert_eq!(fakes.auto_start.disable_calls(), 0);
    assert!(!fakes.auto_start.is_enabled());
    assert_eq!(file_names(data.path())?, vec![STATE_FILE.to_string()]);

    // Start with Windows is only changed on explicit request, never by saving settings.
    let (snapshot, enabled) = expect_autostart(agent.handle(Request::SetAutoStart { enabled: true }));
    assert!(enabled);
    assert!(snapshot.auto_start);
    assert!(fakes.auto_start.is_enabled());
    assert_eq!(fakes.auto_start.enable_calls(), 1);
    assert!(!data.join(CONFIG_FILE).exists());

    let (snapshot, enabled) = expect_autostart(agent.handle(Request::SetAutoStart { enabled: false }));
    assert!(!enabled);
    assert!(!snapshot.auto_start);
    assert!(!fakes.auto_start.is_enabled());
    assert_eq!(fakes.auto_start.disable_calls(), 1);

    // A failing enable changes nothing and is reported verbatim.
    fakes.auto_start.set_fail_enable(Some("registry access denied"));
    let msg = expect_error(
        agent.handle(Request::SetAutoStart { enabled: true }),
        ErrorCode::Io,
    );
    assert_eq!(
        msg,
        "could not change the Start with Windows setting: registry access denied"
    );
    assert!(!agent.snapshot().auto_start);
    assert!(!fakes.auto_start.is_enabled());
    assert_eq!(fakes.auto_start.enable_calls(), 2);
    assert!(!data.join(CONFIG_FILE).exists());
    fakes.auto_start.set_fail_enable(None);

    let (_, enabled) = expect_autostart(agent.handle(Request::SetAutoStart { enabled: true }));
    assert!(enabled);
    assert_eq!(fakes.auto_start.enable_calls(), 3);

    // A failing disable leaves auto-start on and is reported verbatim.
    fakes.auto_start.set_fail_disable(Some("registry is read-only"));
    let msg = expect_error(
        agent.handle(Request::SetAutoStart { enabled: false }),
        ErrorCode::Io,
    );
    assert_eq!(
        msg,
        "could not change the Start with Windows setting: registry is read-only"
    );
    assert!(agent.snapshot().auto_start);
    assert!(fakes.auto_start.is_enabled());
    assert_eq!(fakes.auto_start.disable_calls(), 2);
    fakes.auto_start.set_fail_disable(None);
    let (_, enabled) = expect_autostart(agent.handle(Request::SetAutoStart { enabled: false }));
    assert!(!enabled);
    assert_eq!(fakes.auto_start.disable_calls(), 3);
    assert!(!agent.snapshot().auto_start);

    // Set up a fully configured installation, then reset it.
    let src = data.dir("reset_src")?;
    let sorted = data.dir("reset_sorted")?;
    let cleanup = data.dir("reset_cleanup")?;
    let user_dir = data.dir("user")?;
    expect_ok(agent.handle(Request::AcceptTerms));
    expect_ok(save_config(&agent, |cfg| {
        cfg.language = Language::Arabic;
        cfg.quiet_mode = true;
        cfg.global_dry_run = true;
        cfg.cleanup_enabled = true;
        cfg.cleanup_folders = vec![cleanup.clone()];
        cfg.cleanup_after_days = 14;
        cfg.update_check_enabled = true;
        cfg.donation_url = Some("https://example.org/donate".to_string());
    }));
    let rule = add_rule(&agent, "Reset Me", &src, &sorted, &["pdf"]);
    let rule = preview_and_enable(&agent, rule.id);
    assert!(rule.enabled);
    let journal_text = "{\"sentinel\":true}\n";
    let journal_path = data.join("journal.jsonl");
    fs::write(&journal_path, journal_text)?;
    let keep_path = user_dir.join("keep.txt");
    fs::write(&keep_path, b"user file")?;

    let before = agent.snapshot();
    assert!(before.config.update_check_enabled);
    assert_eq!(before.watched_folders.len(), 1);
    assert_eq!(before.stats.files_organized, 7);
    assert_eq!(before.logs.len(), 1);
    assert!(before.config.eula_accepted());

    let disable_before = fakes.auto_start.disable_calls();
    let snapshot = expect_ok(agent.handle(Request::FactoryReset));
    assert_eq!(fakes.auto_start.disable_calls(), disable_before + 1);
    assert_eq!(snapshot.config, AppConfig::default());
    assert!(snapshot.logs.is_empty());
    assert_eq!(snapshot.stats, Stats::default());
    assert!(snapshot.last_organized.is_none());
    assert!(snapshot.update.is_none());
    assert!(snapshot.conflict.is_none());
    assert!(snapshot.show_onboarding);
    assert!(!snapshot.safe_mode);
    assert!(!snapshot.file_ops_allowed);
    assert!(!snapshot.auto_start);
    assert!(!snapshot.cleanup_confirmed);
    assert!(!snapshot.cleanup_due);
    assert!(snapshot.watched_folders.is_empty());
    assert!(snapshot.config.accepted_terms_version.is_none());
    assert!(snapshot.config.accepted_terms_unix.is_none());
    assert_eq!(read_config(data.path())?, AppConfig::default());
    assert_eq!(read_state(data.path())?, AgentState::default());
    assert!(!fakes.auto_start.is_enabled());
    // The journal and user files are never touched by a reset.
    assert_eq!(fs::read_to_string(&journal_path)?, journal_text);
    assert_eq!(fs::read(&keep_path)?, b"user file");

    // If auto-start cannot be turned off, the settings are still reset, the
    // failure is reported, and it is surfaced as a non-fatal conflict.
    let data2 = TempDir::new("autostart_fail")?;
    let src2 = data2.dir("src")?;
    let sorted2 = data2.dir("sorted")?;
    let fakes2 = Fakes::new();
    let agent2 = fakes2.accepted_agent(data2.path())?;
    expect_ok(save_config(&agent2, |cfg| cfg.quiet_mode = true));
    add_rule(&agent2, "Some rule", &src2, &sorted2, &["pdf"]);
    let (_, enabled) = expect_autostart(agent2.handle(Request::SetAutoStart { enabled: true }));
    assert!(enabled);
    fakes2.auto_start.set_fail_disable(Some("access denied"));
    let disable_before = fakes2.auto_start.disable_calls();
    let expected = "settings were reset, but Start with Windows could not be turned off: access denied";
    let msg = expect_error(agent2.handle(Request::FactoryReset), ErrorCode::Io);
    assert_eq!(msg, expected);
    assert_eq!(fakes2.auto_start.disable_calls(), disable_before + 1);
    let snapshot = agent2.snapshot();
    assert_eq!(snapshot.config, AppConfig::default());
    assert!(snapshot.show_onboarding);
    assert!(snapshot.logs.is_empty());
    assert_eq!(
        snapshot.conflict.as_ref().map(|conflict| conflict.message.as_str()),
        Some(expected)
    );
    assert!(snapshot.auto_start);
    assert!(fakes2.auto_start.is_enabled());
    assert_eq!(read_config(data2.path())?, AppConfig::default());
    assert_eq!(read_state(data2.path())?, AgentState::default());
    Ok(())
}

// ---------------------------------------------------------------------------
// Opt-in update checks
// ---------------------------------------------------------------------------

#[test]
fn update_checks_are_opt_in_and_skipping_never_opens_anything() -> TestResult {
    let data = TempDir::new("updates")?;
    let tag = "v2.0.0";
    let notes = "## What's new\n- Faster rules";
    let fakes = Fakes::with_transport(FakeTransport::replying(
        200,
        release_json(tag, &page_url(tag), notes, false, false),
    ));
    let agent = fakes.accepted_agent(data.path())?;
    let no_offer = "there is no offered update to open";

    // Off by default: no network contact, no offer, no toast.
    let (snapshot, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    assert_eq!(outcome, UpdateOutcome::Disabled);
    assert!(snapshot.update.is_none());
    assert!(fakes.transport.calls().is_empty());
    assert!(fakes.toasts().is_empty());

    let msg = expect_error(agent.handle(Request::OpenReleasePage), ErrorCode::Blocked);
    assert_eq!(msg, no_offer);
    let msg = expect_error(agent.handle(Request::OpenDonationPage), ErrorCode::Blocked);
    assert_eq!(msg, "no donation link is configured");

    // Opt in: one HTTPS request to the official endpoint, one offer, one toast.
    expect_ok(save_config(&agent, |cfg| cfg.update_check_enabled = true));
    let (snapshot, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    let info = UpdateInfo {
        version: "2.0.0".to_string(),
        url: page_url(tag),
        notes: notes.to_string(),
    };
    assert_eq!(outcome, UpdateOutcome::Available(info.clone()));
    assert_eq!(snapshot.update.as_ref(), Some(&info));
    assert_eq!(fakes.transport.calls(), vec![latest_release_url()]);
    assert_eq!(
        fakes.toasts(),
        vec![(
            PRODUCT_NAME.to_string(),
            update_available_message(Language::English, "2.0.0"),
        )]
    );
    assert_eq!(
        update_available_message(Language::English, "2.0.0"),
        "Update available: Sorta 2.0.0"
    );

    // Turning the opt-in off removes the offer and stops all network contact.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.update_check_enabled = false));
    assert!(snapshot.update.is_none());
    assert!(!read_config(data.path())?.update_check_enabled);
    let (snapshot, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    assert_eq!(outcome, UpdateOutcome::Disabled);
    assert!(snapshot.update.is_none());
    assert_eq!(fakes.transport.calls().len(), 1);
    assert_eq!(fakes.toasts().len(), 1);

    // Opting back in checks again and offers again.
    expect_ok(save_config(&agent, |cfg| cfg.update_check_enabled = true));
    let (_, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    assert_eq!(outcome, UpdateOutcome::Available(info.clone()));
    assert_eq!(fakes.transport.calls().len(), 2);
    assert_eq!(fakes.toasts().len(), 2);

    // "Skip this version" only accepts short plain version strings.
    let long_version = "1".repeat(65);
    for bad in ["", "   ", "2.0.0 beta", "2.0.0;calc", long_version.as_str()] {
        let msg = expect_error(
            agent.handle(Request::SkipUpdateVersion {
                version: bad.to_string(),
            }),
            ErrorCode::BadRequest,
        );
        assert_eq!(msg, "the version to skip is not a valid version");
        let snapshot = agent.snapshot();
        assert!(snapshot.config.skipped_version.is_none());
        assert_eq!(snapshot.update.as_ref(), Some(&info));
    }
    assert_eq!(fakes.transport.calls().len(), 2);

    let snapshot = expect_ok(agent.handle(Request::SkipUpdateVersion {
        version: "  2.0.0  ".to_string(),
    }));
    assert_eq!(snapshot.config.skipped_version.as_deref(), Some("2.0.0"));
    assert!(snapshot.update.is_none());
    assert_eq!(
        read_config(data.path())?.skipped_version.as_deref(),
        Some("2.0.0")
    );

    // Later checks remember the skip: the release is not offered again.
    let (snapshot, outcome) = expect_update(agent.handle(Request::CheckForUpdates));
    assert_eq!(
        outcome,
        UpdateOutcome::Skipped {
            version: "2.0.0".to_string()
        }
    );
    assert!(snapshot.update.is_none());
    assert_eq!(fakes.transport.calls().len(), 3);
    assert_eq!(fakes.toasts().len(), 2);
    let msg = expect_error(agent.handle(Request::OpenReleasePage), ErrorCode::Blocked);
    assert_eq!(msg, no_offer);
    Ok(())
}

#[test]
fn worker_checks_for_updates_at_startup_only_when_enabled_and_respects_quiet() -> TestResult {
    let tag = "v2.0.0";
    let expected_url = page_url(tag);
    let transport = FakeTransport::replying(
        200,
        release_json(tag, &expected_url, "Release notes", false, false),
    );

    // Enabled + quiet: the check runs once at startup, offers the update, no toast.
    let quiet_data = TempDir::new("update_worker_quiet")?;
    let fakes = Fakes::with_transport(transport);
    let agent = fakes.accepted_agent(quiet_data.path())?;
    expect_ok(save_config(&agent, |cfg| {
        cfg.update_check_enabled = true;
        cfg.quiet_mode = true;
    }));
    let mut worker = WorkerGuard::start(&agent)?;
    wait_until("startup update check", Duration::from_secs(10), || {
        agent
            .snapshot()
            .update
            .as_ref()
            .map(|info| info.version.as_str())
            == Some("2.0.0")
    });
    thread::sleep(Duration::from_millis(700));
    let snapshot = agent.snapshot();
    worker.stop();
    assert_eq!(fakes.transport.calls().len(), 1);
    assert!(fakes.toasts().is_empty());
    assert_eq!(
        snapshot.update.as_ref().map(|info| info.url.as_str()),
        Some(expected_url.as_str())
    );
    assert!(snapshot.config.quiet_mode);

    // Disabled (the default): the worker never contacts the network.
    let off_data = TempDir::new("update_worker_off")?;
    let off_fakes = Fakes::with_transport(FakeTransport::replying(
        200,
        release_json(tag, &expected_url, "Release notes", false, false),
    ));
    let off_agent = off_fakes.accepted_agent(off_data.path())?;
    let mut off_worker = WorkerGuard::start(&off_agent)?;
    thread::sleep(Duration::from_millis(800));
    off_worker.stop();
    assert!(off_fakes.transport.calls().is_empty());
    assert!(off_agent.snapshot().update.is_none());
    assert!(off_fakes.toasts().is_empty());
    Ok(())
}

// ---------------------------------------------------------------------------
// Tray actions, UI focus and shutdown
// ---------------------------------------------------------------------------

#[test]
fn tray_actions_ping_pause_quiet_language_ui_focus_cleanup_and_exit() -> TestResult {
    let data = TempDir::new("tray")?;
    let fakes = Fakes::new();
    let agent = fakes.accepted_agent(data.path())?;

    // Liveness handshake: reports version and protocol, touches nothing.
    match agent.handle(Request::Ping) {
        Response::Pong {
            protocol_version,
            version,
        } => {
            assert_eq!(protocol_version, PROTOCOL_VERSION);
            assert_eq!(version, env!("CARGO_PKG_VERSION"));
        }
        other => panic!("expected Pong, got {other:?}"),
    }
    assert!(fakes.transport.calls().is_empty());
    assert!(fakes.toasts().is_empty());
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);

    // Initial tray view: active, not quiet, not in safe mode, English tooltip.
    let view = agent.tray_view();
    assert_eq!(view.language, Language::English);
    assert!(!view.paused);
    assert!(!view.quiet_mode);
    assert!(!view.safe_mode);
    assert_eq!(view.tooltip, format!("{PRODUCT_NAME} - Active"));
    assert_eq!(
        view.tooltip,
        format!("{PRODUCT_NAME} - {}", tr(Language::English, MsgKey::StatusActive))
    );

    // Tray Pause: pauses, gates file operations and persists the flag.
    assert!(!agent.handle_tray_action(TrayAction::TogglePause));
    let snapshot = agent.snapshot();
    assert!(snapshot.config.paused);
    assert!(!snapshot.file_ops_allowed);
    assert!(read_config(data.path())?.paused);
    let view = agent.tray_view();
    assert!(view.paused);
    assert_eq!(
        view.tooltip,
        format!("{PRODUCT_NAME} - {}", tr(Language::English, MsgKey::StatusPaused))
    );
    assert_eq!(view.tooltip, format!("{PRODUCT_NAME} - Paused"));
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);

    // Tray Resume: returns to active and persists the flag.
    assert!(!agent.handle_tray_action(TrayAction::TogglePause));
    let snapshot = agent.snapshot();
    assert!(!snapshot.config.paused);
    assert!(snapshot.file_ops_allowed);
    assert!(!read_config(data.path())?.paused);
    let view = agent.tray_view();
    assert!(!view.paused);
    assert_eq!(view.tooltip, format!("{PRODUCT_NAME} - Active"));
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);

    // Tray Quiet Mode: suppresses toasts only; organizing stays allowed.
    assert!(!agent.handle_tray_action(TrayAction::ToggleQuiet));
    let snapshot = agent.snapshot();
    assert!(snapshot.config.quiet_mode);
    assert!(snapshot.file_ops_allowed);
    assert!(read_config(data.path())?.quiet_mode);
    let view = agent.tray_view();
    assert!(view.quiet_mode);
    assert!(!view.paused);
    assert_eq!(view.tooltip, format!("{PRODUCT_NAME} - Active"));
    assert_eq!(fakes.focus_calls(), 0);
    assert_eq!(fakes.launch_calls(), 0);

    assert!(!agent.handle_tray_action(TrayAction::ToggleQuiet));
    let snapshot = agent.snapshot();
    assert!(!snapshot.config.quiet_mode);
    assert!(!read_config(data.path())?.quiet_mode);
    assert!(!agent.tray_view().quiet_mode);

    // The tray tooltip follows the selected language.
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.language = Language::Arabic));
    assert_eq!(snapshot.config.language, Language::Arabic);
    let view = agent.tray_view();
    assert_eq!(view.language, Language::Arabic);
    assert_eq!(
        view.tooltip,
        format!("{PRODUCT_NAME} - {}", tr(Language::Arabic, MsgKey::StatusActive))
    );
    assert!(!agent.handle_tray_action(TrayAction::TogglePause));
    let view = agent.tray_view();
    assert!(view.paused);
    assert_eq!(
        view.tooltip,
        format!("{PRODUCT_NAME} - {}", tr(Language::Arabic, MsgKey::StatusPaused))
    );
    assert!(!agent.handle_tray_action(TrayAction::TogglePause));
    assert!(!agent.tray_view().paused);
    let snapshot = expect_ok(save_config(&agent, |cfg| cfg.language = Language::English));
    assert_eq!(snapshot.config.language, Language::English);
    assert_eq!(agent.tray_view().tooltip, format!("{PRODUCT_NAME} - Active"));

    // Tray Open: when no UI is running, launch it once.
    assert!(!agent.handle_tray_action(TrayAction::Open));
    assert_eq!(fakes.focus_calls(), 1);
    assert_eq!(fakes.launch_calls(), 1);

    // When a UI process is running, Open only signals it to focus.
    fakes.ui.set_signal_result(true);
    assert!(!agent.handle_tray_action(TrayAction::Open));
    assert!(!agent.handle_tray_action(TrayAction::Open));
    assert_eq!(fakes.focus_calls(), 3);
    assert_eq!(fakes.launch_calls(), 1);

    // The UI's explicit Focus request behaves the same way.
    let _ = expect_ok(agent.handle(Request::Focus));
    assert_eq!(fakes.focus_calls(), 4);
    assert_eq!(fakes.launch_calls(), 1);

    // A failing launch is swallowed (reported on stderr only), not fatal.
    fakes.ui.set_signal_result(false);
    fakes.ui.set_fail_launch(true);
    assert!(!agent.handle_tray_action(TrayAction::Open));
    assert_eq!(fakes.focus_calls(), 5);
    assert_eq!(fakes.launch_calls(), 2);
    fakes.ui.set_fail_launch(false);

    // Tray Run Cleanup Now without a confirmed cleanup opens the window so the
    // user can see why nothing ran; nothing is recycled or recorded.
    assert!(!agent.handle_tray_action(TrayAction::RunCleanupNow));
    let snapshot = agent.snapshot();
    assert_eq!(fakes.focus_calls(), 6);
    assert_eq!(fakes.launch_calls(), 3);
    assert!(snapshot.config.last_cleanup_unix.is_none());
    assert!(snapshot.logs.is_empty());
    assert!(fakes.toasts().is_empty());
    assert!(!read_config(data.path())?.cleanup_enabled);

    // A manual run request reports the same blocked state without focusing.
    let (_, run) = expect_cleanup_run(agent.handle(Request::RunCleanupNow));
    assert!(!run.executed);
    assert_eq!(
        run.blocked.as_deref(),
        Some("no cleanup folders are configured")
    );
    assert_eq!(fakes.focus_calls(), 6);
    assert_eq!(fakes.launch_calls(), 3);
    assert!(fakes.toasts().is_empty());

    // Exit asks the worker to stop and asks the message loop to leave.
    assert!(!agent.is_shutting_down());
    assert!(agent.handle_tray_action(TrayAction::Exit));
    assert!(agent.is_shutting_down());
    assert!(fakes.transport.calls().is_empty());
    assert!(fakes.toasts().is_empty());
    assert_eq!(fakes.focus_calls(), 6);
    assert_eq!(fakes.launch_calls(), 3);
    Ok(())
}






