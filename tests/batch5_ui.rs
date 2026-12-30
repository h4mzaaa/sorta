//! Batch 5 integration tests for the UI <-> agent bridge (`sorta::ui::bridge`).
//!
//! Each test starts a **real** named pipe server (under `\\.\pipe\Sorta.Test.*`,
//! never the agent's own pipe) whose handler is a real [`Agent`] built on a
//! temporary data directory under `%TEMP%` with simulated system boundaries:
//! toasts, the UI launcher, "Start with Windows" and the update transport are
//! in-process fakes. `%APPDATA%\Sorta`, the registry and the network are never
//! touched, and no request that opens an external handler is sent.
//!
//! The requests sent here are exactly the typed [`Request`]s the webview's
//! `agent_request` command forwards through `bridge::call`, so these tests
//! cover the wire contract the UI relies on: handshake, first-run snapshot,
//! terms acceptance, onboarding templates created disabled, preview-before-
//! enable, config persistence, agent error forwarding and factory reset.

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use sorta::agent::{Agent, AgentOptions, AutoStartControl, Notifier, UiControl};
use sorta::config::{AppConfig, Rule, Theme, MAX_SAFE_RULE_ID};
use sorta::i18n::Language;
use sorta::ipc::{ErrorCode, IpcServer, Request, Response};
use sorta::safety::ProtectedRoots;
use sorta::ui::bridge;
use sorta::updater::{FetchResponse, ReleaseTransport, UpdateOutcome, Updater};

type TestResult = Result<(), Box<dyn Error>>;
type Handler = dyn Fn(Request) -> Response + Send + Sync + 'static;

// ---------------------------------------------------------------------------
// Temporary folders
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sorta_b5_ui_{name}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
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

// ---------------------------------------------------------------------------
// Simulated system boundaries (identical in spirit to tests/batch4_agent.rs)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FakeNotifier;

impl Notifier for FakeNotifier {
    fn notify(&self, _title: &str, _body: &str) {}
}

#[derive(Default)]
struct FakeUi;

impl UiControl for FakeUi {
    fn signal_focus(&self) -> bool {
        false
    }

    fn launch(&self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeAutoStart {
    enabled: AtomicBool,
    disable_calls: AtomicU64,
}

impl AutoStartControl for FakeAutoStart {
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    fn enable(&self) -> Result<(), String> {
        self.enabled.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn disable(&self) -> Result<(), String> {
        self.disable_calls.fetch_add(1, Ordering::SeqCst);
        self.enabled.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// Offline release transport: any network attempt would fail loudly instead of
/// reaching the internet. No test here checks for updates.
struct OfflineTransport;

impl ReleaseTransport for OfflineTransport {
    fn fetch_latest(&self, _url: &str) -> Result<FetchResponse, String> {
        Err("the test transport is offline".to_string())
    }
}

// ---------------------------------------------------------------------------
// Real pipe server + real agent
// ---------------------------------------------------------------------------

static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

fn unique_pipe(tag: &str) -> String {
    format!(
        r"\\.\pipe\Sorta.Test.B5.{tag}.{}.{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    )
}

/// A bound pipe served by `handler`; stops and joins its thread on drop.
struct Server {
    pipe: String,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start(tag: &str, handler: impl Fn(Request) -> Response + Send + Sync + 'static) -> Self {
        let pipe = unique_pipe(tag);
        let server = IpcServer::bind(&pipe).expect("bind a unique test pipe for the current user");
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let handler: Arc<Handler> = Arc::new(handler);
        let handle = thread::Builder::new()
            .name(format!("test-ui-bridge-{tag}"))
            .spawn(move || server.serve(handler, flag))
            .expect("spawn the test IPC server thread");
        Self {
            pipe,
            shutdown,
            handle: Some(handle),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn build_agent(dir: &Path, auto_start: Arc<FakeAutoStart>) -> io::Result<Arc<Agent>> {
    let updater = Arc::new(Updater::with_transport(Box::new(OfflineTransport)));
    Agent::new(AgentOptions {
        data_dir: dir.to_path_buf(),
        notifier: Arc::new(FakeNotifier),
        ui: Arc::new(FakeUi),
        auto_start,
        updater,
        stability_window: Some(Duration::ZERO),
        protected_roots: Some(ProtectedRoots::none()),
    })
}

/// Start an agent on `data_dir` behind a real test pipe and return both.
fn serve(tag: &str, data_dir: &Path) -> io::Result<(Server, Arc<Agent>, Arc<FakeAutoStart>)> {
    let auto_start = Arc::new(FakeAutoStart::default());
    let agent = build_agent(data_dir, Arc::clone(&auto_start))?;
    let handler_agent = Arc::clone(&agent);
    let server = Server::start(tag, move |request| handler_agent.handle(request));
    Ok((server, agent, auto_start))
}

fn call(pipe: &str, request: Request) -> Response {
    match bridge::call(pipe, &request) {
        Ok(response) => response,
        Err(err) => panic!("bridge call failed unexpectedly: {err:?}"),
    }
}

fn expect_ok(response: Response) -> sorta::ipc::Snapshot {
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

fn new_rule(name: &str, source: &Path, destination: &Path, extensions: &[&str]) -> Rule {
    let mut rule = Rule::new(name, source, destination);
    // The UI sends `id: 0` for a new rule (a locally generated id would be
    // treated as an edit of an unknown rule).
    rule.id = 0;
    rule.extensions = extensions.iter().map(|e| e.to_string()).collect();
    rule
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn bridge_handshake_and_first_run_snapshot_over_a_real_pipe() -> TestResult {
    let dir = TempDir::new("first_run")?;
    let (server, _agent, _auto) = serve("first_run", dir.path())?;

    match call(&server.pipe, Request::Ping) {
        Response::Pong {
            protocol_version,
            version,
        } => {
            assert_eq!(protocol_version, sorta::ipc::PROTOCOL_VERSION);
            assert_eq!(version, env!("CARGO_PKG_VERSION"));
        }
        other => panic!("expected Pong, got {other:?}"),
    }

    let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    assert!(!snapshot.terms_accepted, "first run must show the terms gate");
    assert!(snapshot.show_onboarding, "first run offers onboarding");
    assert_eq!(
        snapshot.starter_templates.len(),
        3,
        "onboarding offers three starter templates"
    );
    assert!(snapshot.config.rules.is_empty());
    assert!(!snapshot.file_ops_allowed);
    assert!(!snapshot.safe_mode, "a fresh data folder is not safe mode");
    assert!(!snapshot.auto_start);
    assert!(!snapshot.cleanup_confirmed);
    Ok(())
}

#[test]
fn onboarding_templates_are_created_disabled_and_need_a_preview() -> TestResult {
    let dir = TempDir::new("onboarding")?;
    let (server, _agent, _auto) = serve("onboarding", dir.path())?;

    // What the UI does first: read the pre-accept snapshot to learn whether
    // onboarding should be offered, then accept the terms.
    let Response::Snapshot { snapshot: before } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    assert!(before.show_onboarding);
    let templates = before.starter_templates.clone();
    let accepted = expect_ok(call(&server.pipe, Request::AcceptTerms));
    assert!(accepted.terms_accepted);
    assert!(accepted.file_ops_allowed);
    assert!(!accepted.show_onboarding, "accepting the terms closes onboarding");

    // Finish onboarding: add every chosen template. The UI asks for each
    // template disabled, and even a tampered request asking for enabled +
    // previewed is forced back to disabled and unpreviewed by the agent.
    for template in &templates {
        let mut rule = template.clone();
        rule.id = 0;
        rule.enabled = true;
        rule.previewed = true;
        expect_ok(call(&server.pipe, Request::UpsertRule { rule: Box::new(rule) }));
    }
    let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    assert_eq!(snapshot.config.rules.len(), 3);
    let mut ids = std::collections::BTreeSet::new();
    for rule in &snapshot.config.rules {
        assert_ne!(rule.id, 0);
        assert!(rule.id <= MAX_SAFE_RULE_ID);
        assert!(ids.insert(rule.id), "rule ids must be unique");
        assert!(!rule.enabled, "onboarding rules must start disabled");
        assert!(!rule.previewed, "onboarding rules must start unpreviewed");
    }

    // Trying to switch an unpreviewed starter template on is refused with
    // not_previewed. The templates keep pointing at real user folders, so this
    // test never previews them; the preview-before-enable flow below runs on a
    // rule whose source and destination are temporary folders.
    let template_id = snapshot.config.rules[0].id;
    let message = expect_error(
        call(
            &server.pipe,
            Request::SetRuleEnabled {
                rule_id: template_id,
                enabled: true,
            },
        ),
        ErrorCode::NotPreviewed,
    );
    assert!(!message.is_empty());

    // Create a rule in temporary folders, then: enable -> not_previewed,
    // preview (read-only, empty temp source) -> previewed but still disabled,
    // enable -> enabled.
    let source = dir.dir("onboarding_in")?;
    let destination = dir.dir("onboarding_out")?;
    let created = expect_ok(call(
        &server.pipe,
        Request::UpsertRule {
            rule: Box::new(new_rule("Temp Docs", &source, &destination, &["pdf"])),
        },
    ));
    let temp_id = created
        .config
        .rules
        .iter()
        .find(|r| r.name == "Temp Docs")
        .expect("the new temp rule is in the snapshot")
        .id;
    assert_ne!(temp_id, template_id);
    expect_error(
        call(
            &server.pipe,
            Request::SetRuleEnabled {
                rule_id: temp_id,
                enabled: true,
            },
        ),
        ErrorCode::NotPreviewed,
    );
    match call(&server.pipe, Request::PreviewRule { rule_id: temp_id }) {
        Response::RulePreview { snapshot, report } => {
            assert_eq!(report.rule_id, temp_id);
            assert!(report.planned.is_empty());
            let rule = snapshot
                .config
                .rules
                .iter()
                .find(|r| r.id == temp_id)
                .expect("previewed rule still exists");
            assert!(rule.previewed);
            assert!(!rule.enabled, "previewing alone does not enable the rule");
        }
        other => panic!("expected RulePreview, got {other:?}"),
    }
    let after = expect_ok(call(
        &server.pipe,
        Request::SetRuleEnabled {
            rule_id: temp_id,
            enabled: true,
        },
    ));
    let enabled = after
        .config
        .rules
        .iter()
        .find(|r| r.id == temp_id)
        .expect("rule still exists");
    assert!(enabled.enabled);
    assert!(after.file_ops_allowed);
    Ok(())
}

#[test]
fn config_changes_from_the_ui_persist_in_the_agents_data_dir() -> TestResult {
    let dir = TempDir::new("config")?;
    let (server, _agent, _auto) = serve("config", dir.path())?;
    expect_ok(call(&server.pipe, Request::AcceptTerms));

    // The UI edits a copy of the snapshot's config and sends the whole object.
    let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    let mut config = snapshot.config.clone();
    config.language = Language::Arabic;
    config.theme = Theme::Teal;
    config.quiet_mode = true;
    config.global_dry_run = true;
    let saved = expect_ok(call(
        &server.pipe,
        Request::SaveConfig {
            config: Box::new(config.clone()),
        },
    ));
    assert_eq!(saved.config.language, Language::Arabic);
    assert_eq!(saved.config.theme, Theme::Teal);
    assert!(saved.config.quiet_mode);
    assert!(saved.config.global_dry_run);
    assert!(saved.terms_accepted, "acceptance is agent-owned and kept");

    // The webview receives enums as plain JSON strings (Language::Arabic ->
    // "Arabic", Theme::Teal -> "teal") exactly as app.js expects.
    let wire = serde_json::to_value(sorta::ipc::Snapshot::clone(&saved))?;
    assert_eq!(wire["config"]["language"], "Arabic");
    assert_eq!(wire["config"]["theme"], "teal");

    // Persisted on disk in the temporary data folder.
    let text = fs::read_to_string(dir.path().join(sorta::config::CONFIG_FILE))?;
    let on_disk: AppConfig = toml::from_str(&text)?;
    assert_eq!(on_disk.language, Language::Arabic);
    assert_eq!(on_disk.theme, Theme::Teal);
    assert!(on_disk.quiet_mode);
    assert!(on_disk.global_dry_run);

    // Pause through the same path: file operations are no longer allowed.
    let mut paused = config;
    paused.paused = true;
    let paused_snapshot = expect_ok(call(
        &server.pipe,
        Request::SaveConfig {
            config: Box::new(paused),
        },
    ));
    assert!(paused_snapshot.config.paused);
    assert!(!paused_snapshot.file_ops_allowed);

    // A brand-new agent on the same folder sees the persisted settings.
    let reopened = build_agent(dir.path(), Arc::new(FakeAutoStart::default()))?;
    let fresh = reopened.snapshot();
    assert_eq!(fresh.config.language, Language::Arabic);
    assert_eq!(fresh.config.theme, Theme::Teal);
    assert!(fresh.config.quiet_mode);
    assert!(fresh.terms_accepted);
    Ok(())
}

#[test]
fn agent_errors_are_forwarded_as_error_replies_not_transport_failures() -> TestResult {
    let dir = TempDir::new("errors")?;
    let (server, _agent, _auto) = serve("errors", dir.path())?;
    expect_ok(call(&server.pipe, Request::AcceptTerms));

    // Unknown rule id.
    expect_error(
        call(&server.pipe, Request::PreviewRule { rule_id: 999_999 }),
        ErrorCode::NotFound,
    );
    expect_error(
        call(&server.pipe, Request::DeleteRule { rule_id: 999_999 }),
        ErrorCode::NotFound,
    );

    // Confirming cleanup without a cached preview is blocked.
    expect_error(
        call(
            &server.pipe,
            Request::ConfirmCleanup {
                fingerprint: "not-a-real-preview".to_string(),
            },
        ),
        ErrorCode::Blocked,
    );
    Ok(())
}

#[test]
fn rule_ids_created_over_the_bridge_survive_json_exactly() -> TestResult {
    let dir = TempDir::new("rule_ids")?;
    let source = dir.dir("in")?;
    let destination = dir.dir("out")?;
    let (server, _agent, _auto) = serve("rule_ids", dir.path())?;
    expect_ok(call(&server.pipe, Request::AcceptTerms));

    // Create 40 rules in one burst: more than fits in a single millisecond's
    // 12-bit slot, so this also exercises id generation under load.
    let mut created = Vec::new();
    for index in 0..40 {
        let rule = new_rule(
            &format!("Rule {index}"),
            &source,
            &destination,
            &["png", "jpg"],
        );
        let snapshot = expect_ok(call(
            &server.pipe,
            Request::UpsertRule {
                rule: Box::new(rule),
            },
        ));
        created.push(
            snapshot
                .config
                .rules
                .last()
                .expect("the created rule is in the snapshot")
                .id,
        );
    }
    let unique: std::collections::BTreeSet<u64> = created.iter().copied().collect();
    assert_eq!(unique.len(), created.len(), "ids must be unique");

    // Round-trip the snapshot through JSON, the way Tauri hands it to the
    // webview, and check every id is an exact JSON integer and an exact f64.
    let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    let text = serde_json::to_string(&*snapshot)?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let rules = value["config"]["rules"]
        .as_array()
        .expect("rules array in JSON");
    assert_eq!(rules.len(), 40);
    for (index, rule) in rules.iter().enumerate() {
        let id = rule["id"].as_u64().expect("rule id is a JSON integer");
        assert_eq!(id, created[index]);
        assert!(id <= MAX_SAFE_RULE_ID);
        assert_eq!(id as f64 as u64, id, "rule id must be exact as f64");
    }
    Ok(())
}

#[test]
fn factory_reset_returns_the_ui_to_the_terms_gate() -> TestResult {
    let dir = TempDir::new("factory")?;
    let (server, _agent, auto) = serve("factory", dir.path())?;
    expect_ok(call(&server.pipe, Request::AcceptTerms));

    let mut config = {
        let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
            panic!("expected Snapshot");
        };
        snapshot.config.clone()
    };
    config.language = Language::Arabic;
    config.theme = Theme::Teal;
    config.quiet_mode = true;
    expect_ok(call(
        &server.pipe,
        Request::SaveConfig {
            config: Box::new(config),
        },
    ));
    let source = dir.dir("in")?;
    let destination = dir.dir("out")?;
    expect_ok(call(
        &server.pipe,
        Request::UpsertRule {
            rule: Box::new(new_rule("Docs", &source, &destination, &["pdf"])),
        },
    ));
    auto.enabled.store(true, Ordering::SeqCst);

    let reset = expect_ok(call(&server.pipe, Request::FactoryReset));
    assert!(!reset.terms_accepted, "the terms gate must reappear");
    assert!(reset.show_onboarding, "first-run onboarding is offered again");
    assert!(reset.config.rules.is_empty());
    assert_eq!(reset.config.language, Language::English);
    assert_eq!(reset.config.theme, Theme::Amber);
    assert!(!reset.config.quiet_mode);
    assert!(!reset.auto_start);
    assert!(!reset.file_ops_allowed);
    assert!(
        auto.disable_calls.load(Ordering::SeqCst) >= 1,
        "factory reset turns Start with Windows off through the boundary"
    );
    assert!(!auto.is_enabled());
    Ok(())
}

#[test]
fn update_outcome_wire_shape_matches_the_ui_parser() -> TestResult {
    use sorta::config::UpdateInfo;

    assert_eq!(serde_json::to_value(UpdateOutcome::Disabled)?, "Disabled");
    let available = serde_json::to_value(UpdateOutcome::Available(UpdateInfo {
        version: "9.9.9".to_string(),
        url: "https://github.com/h4mzaaa/sorta/releases/tag/v9.9.9".to_string(),
        notes: "Notes".to_string(),
    }))?;
    assert_eq!(available["Available"]["version"], "9.9.9");
    assert!(available["Available"]["url"].is_string());
    let up_to_date = serde_json::to_value(UpdateOutcome::UpToDate {
        latest: "0.1.0".to_string(),
    })?;
    assert_eq!(up_to_date["UpToDate"]["latest"], "0.1.0");
    let skipped = serde_json::to_value(UpdateOutcome::Skipped {
        version: "9.9.9".to_string(),
    })?;
    assert_eq!(skipped["Skipped"]["version"], "9.9.9");
    let failed = serde_json::to_value(UpdateOutcome::Failed {
        message: "offline".to_string(),
    })?;
    assert_eq!(failed["Failed"]["message"], "offline");
    Ok(())
}

#[test]
fn cleanup_skip_reason_wire_shape_matches_the_ui_parser() -> TestResult {
    use sorta::cleaner::CleanupSkipReason;
    use sorta::engine::SkipReason;

    // Unit variants cross the pipe as plain snake_case strings.
    assert_eq!(serde_json::to_value(CleanupSkipReason::Locked)?, "locked");
    assert_eq!(
        serde_json::to_value(CleanupSkipReason::Unreadable)?,
        "unreadable"
    );
    assert_eq!(
        serde_json::to_value(CleanupSkipReason::Changed)?,
        "changed"
    );
    // Data variants cross as single-key objects. The browser parser must read
    // these exact keys; before this was fixed the chip showed "[object Object]".
    assert_eq!(
        serde_json::to_value(CleanupSkipReason::Entry(SkipReason::PartialDownload))?,
        serde_json::json!({ "entry": "partial_download" })
    );
    assert_eq!(
        serde_json::to_value(CleanupSkipReason::RecycleUnavailable("detail".to_string()))?,
        serde_json::json!({ "recycle_unavailable": "detail" })
    );

    // ui/app.js is embedded into the binary at compile time, so the shape
    // above and `cleanupSkipLabel` can never drift apart silently.
    let ui = include_str!("../ui/app.js");
    let start = ui
        .find("function cleanupSkipLabel(reason)")
        .expect("cleanupSkipLabel is present in ui/app.js");
    let rest = &ui[start..];
    let end = rest
        .find("\n  }\n")
        .expect("cleanupSkipLabel has an end");
    let body = &rest[..end];
    assert!(body.contains("reason.entry"), "reads the entry key");
    assert!(
        body.contains("reason.recycle_unavailable"),
        "reads the recycle_unavailable key"
    );
    assert!(
        body.contains("'cleanup.skip.unreadable'"),
        "falls back to a readable label, never raw JSON"
    );
    // The labels the parser looks up exist in both English and Arabic.
    let strings = &ui[..start];
    for key in [
        "'skip.partial_download':",
        "'cleanup.skip.bin':",
        "'cleanup.skip.locked':",
        "'cleanup.skip.changed':",
        "'cleanup.skip.unreadable':",
    ] {
        assert!(
            strings.matches(key).count() >= 2,
            "{key} must exist in the English and Arabic tables"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local profile and bundled notices (welcome screen + sidebar profile + About)
// ---------------------------------------------------------------------------

/// Write a small real PNG or JPEG under `path` (JPEG is RGB, PNG is RGBA).
fn write_test_image(
    path: &Path,
    format: image::ImageFormat,
    width: u32,
    height: u32,
) -> TestResult {
    let mut cursor = io::Cursor::new(Vec::new());
    if format == image::ImageFormat::Jpeg {
        let mut buffer = image::RgbImage::new(width, height);
        for (x, y, pixel) in buffer.enumerate_pixels_mut() {
            *pixel = image::Rgb([(x % 256) as u8, (y % 256) as u8, 160]);
        }
        image::DynamicImage::ImageRgb8(buffer).write_to(&mut cursor, format)?;
    } else {
        let mut buffer = image::RgbaImage::new(width, height);
        for (x, y, pixel) in buffer.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x % 256) as u8, (y % 256) as u8, 160, 255]);
        }
        image::DynamicImage::ImageRgba8(buffer).write_to(&mut cursor, format)?;
    }
    fs::write(path, cursor.into_inner())?;
    Ok(())
}

fn decode_avatar_size(png_bytes: &[u8]) -> Result<(u32, u32), Box<dyn Error>> {
    let decoded = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)?;
    Ok((decoded.width(), decoded.height()))
}

#[test]
fn local_profile_and_notices_round_trip_over_the_pipe() -> TestResult {
    use base64::Engine as _;

    let dir = TempDir::new("profile")?;
    let (server, _agent, _auto) = serve("profile", dir.path())?;

    // -- Before the terms are accepted: the welcome screen may already set an
    // optional name and photo. Nothing here accepts the terms or unlocks file
    // operations on its own.
    let named = expect_ok(call(
        &server.pipe,
        Request::SetProfileName {
            name: "  Alex  ".to_string(),
        },
    ));
    assert_eq!(named.config.profile_name, "Alex", "names are trimmed");
    assert!(!named.terms_accepted, "setting a name does not accept the terms");
    assert!(!named.file_ops_allowed);
    assert!(!named.config.profile_picture);

    // Invalid names are refused and leave the stored name untouched.
    expect_error(
        call(
            &server.pipe,
            Request::SetProfileName {
                name: "a".repeat(sorta::profile::MAX_PROFILE_NAME_CHARS + 1),
            },
        ),
        ErrorCode::Validation,
    );
    expect_error(
        call(
            &server.pipe,
            Request::SetProfileName {
                name: "Bad\nName".to_string(),
            },
        ),
        ErrorCode::Validation,
    );
    let Response::Snapshot { snapshot } = call(&server.pipe, Request::GetSnapshot) else {
        panic!("expected Snapshot");
    };
    assert_eq!(snapshot.config.profile_name, "Alex");

    // No picture yet -> null image.
    match call(&server.pipe, Request::GetProfilePicture) {
        Response::ProfilePicture { image } => assert!(image.is_none()),
        other => panic!("expected ProfilePicture, got {other:?}"),
    }

    // Seed real image files in the temporary folder.
    let png_path = dir.path().join("photo.png");
    let jpg_path = dir.path().join("photo.jpg");
    write_test_image(&png_path, image::ImageFormat::Png, 400, 300)?;
    write_test_image(&jpg_path, image::ImageFormat::Jpeg, 512, 512)?;

    // A PNG picked before consent is validated, resized and stored by the agent.
    let with_png = expect_ok(call(
        &server.pipe,
        Request::SetProfilePicture {
            path: png_path.clone(),
        },
    ));
    assert!(with_png.config.profile_picture);
    assert!(!with_png.terms_accepted, "the photo alone does not accept the terms");
    let stored_path = sorta::profile::picture_path(dir.path());
    let stored_png = fs::read(&stored_path)?;
    assert_eq!(
        decode_avatar_size(&stored_png)?,
        (
            sorta::profile::PROFILE_PICTURE_SIZE,
            sorta::profile::PROFILE_PICTURE_SIZE
        ),
        "the stored picture is center-cropped to a square 160x160 PNG"
    );

    // Read back over the pipe: base64 PNG, byte-identical to what is on disk.
    let Response::ProfilePicture { image } = call(&server.pipe, Request::GetProfilePicture) else {
        panic!("expected ProfilePicture");
    };
    let encoded = image.expect("a stored picture is returned as base64");
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(&encoded)?, stored_png);
    let wire = serde_json::to_value(Response::ProfilePicture {
        image: Some(encoded.clone()),
    })?;
    assert_eq!(wire["kind"], "profile_picture");
    assert_eq!(wire["image"], encoded);
    assert_eq!(
        serde_json::to_value(Response::ProfilePicture { image: None })?,
        serde_json::json!({ "kind": "profile_picture", "image": null })
    );

    // Refusals: wrong extension, contents that do not match the extension, a
    // missing file, an oversized file, a corrupt image and a directory. None
    // of them replaces the stored picture.
    let gif_path = dir.path().join("photo.gif");
    fs::write(&gif_path, &stored_png)?;
    expect_error(
        call(&server.pipe, Request::SetProfilePicture { path: gif_path }),
        ErrorCode::Validation,
    );
    let fake_png = dir.path().join("fake.png");
    fs::write(&fake_png, fs::read(&jpg_path)?)?;
    expect_error(
        call(&server.pipe, Request::SetProfilePicture { path: fake_png }),
        ErrorCode::Validation,
    );
    expect_error(
        call(
            &server.pipe,
            Request::SetProfilePicture {
                path: dir.path().join("missing.png"),
            },
        ),
        ErrorCode::NotFound,
    );
    let huge_png = dir.path().join("huge.png");
    fs::write(
        &huge_png,
        vec![0u8; usize::try_from(sorta::profile::MAX_PROFILE_PICTURE_BYTES + 1)?],
    )?;
    let too_large = expect_error(
        call(
            &server.pipe,
            Request::SetProfilePicture { path: huge_png },
        ),
        ErrorCode::Validation,
    );
    assert!(too_large.contains("too large"), "message explains the limit: {too_large}");
    let broken_png = dir.path().join("broken.png");
    fs::write(&broken_png, [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4])?;
    expect_error(
        call(&server.pipe, Request::SetProfilePicture { path: broken_png }),
        ErrorCode::Validation,
    );
    let folder_png = dir.path().join("folder.png");
    fs::create_dir_all(&folder_png)?;
    expect_error(
        call(&server.pipe, Request::SetProfilePicture { path: folder_png }),
        ErrorCode::Validation,
    );
    assert_eq!(
        fs::read(&stored_path)?,
        stored_png,
        "refused pictures never replace the stored one"
    );

    // Accept the terms, then replace the picture with a JPEG.
    let accepted = expect_ok(call(&server.pipe, Request::AcceptTerms));
    assert!(accepted.terms_accepted);
    assert_eq!(accepted.config.profile_name, "Alex");
    assert!(accepted.config.profile_picture);
    let replaced = expect_ok(call(
        &server.pipe,
        Request::SetProfilePicture {
            path: jpg_path.clone(),
        },
    ));
    assert!(replaced.config.profile_picture);
    let stored_jpeg_source = fs::read(&stored_path)?;
    assert_ne!(stored_jpeg_source, stored_png);
    assert_eq!(
        decode_avatar_size(&stored_jpeg_source)?,
        (
            sorta::profile::PROFILE_PICTURE_SIZE,
            sorta::profile::PROFILE_PICTURE_SIZE
        )
    );

    // The local profile survives a full SaveConfig (agent-owned fields).
    let mut incoming = replaced.config.clone();
    incoming.profile_name = "Injected".to_string();
    incoming.profile_picture = false;
    let saved = expect_ok(call(
        &server.pipe,
        Request::SaveConfig {
            config: Box::new(incoming),
        },
    ));
    assert_eq!(saved.config.profile_name, "Alex");
    assert!(saved.config.profile_picture);

    // A brand-new agent on the same data folder sees the same profile.
    let reopened = build_agent(dir.path(), Arc::new(FakeAutoStart::default()))?;
    let fresh = reopened.snapshot();
    assert_eq!(fresh.config.profile_name, "Alex");
    assert!(fresh.config.profile_picture);
    assert!(fresh.terms_accepted);
    match reopened.handle(Request::GetProfilePicture) {
        Response::ProfilePicture { image: Some(again) } => {
            assert_eq!(again, encoded_again(&stored_jpeg_source));
        }
        other => panic!("expected the stored picture, got {other:?}"),
    }

    // -- Bundled notices: third-party text, Cairo OFL and sanitized supporters.
    match call(&server.pipe, Request::GetNotices) {
        Response::Notices {
            third_party,
            cairo_license,
            supporters,
        } => {
            assert!(!third_party.trim().is_empty());
            assert!(cairo_license.contains("SIL OPEN FONT LICENSE"));
            assert!(
                supporters.is_empty(),
                "the shipped SUPPORTERS.txt has no names, so About hides the card"
            );
            let wire = serde_json::to_value(Response::Notices {
                third_party: third_party.clone(),
                cairo_license: cairo_license.clone(),
                supporters: supporters.clone(),
            })?;
            assert_eq!(wire["kind"], "notices");
            assert_eq!(wire["third_party"], third_party);
            assert_eq!(wire["cairo_license"], cairo_license);
            assert_eq!(wire["supporters"], serde_json::json!([]));
        }
        other => panic!("expected Notices, got {other:?}"),
    }

    // -- Removing the picture clears the flag and deletes the stored file. When
    // the flag is false a stray file is never read back.
    let removed = expect_ok(call(&server.pipe, Request::RemoveProfilePicture));
    assert!(!removed.config.profile_picture);
    assert_eq!(removed.config.profile_name, "Alex");
    assert!(!stored_path.exists());
    assert!(!sorta::profile::profile_dir(dir.path()).exists());
    fs::create_dir_all(sorta::profile::profile_dir(dir.path()))?;
    fs::write(&stored_path, &stored_png)?;
    match call(&server.pipe, Request::GetProfilePicture) {
        Response::ProfilePicture { image: None } => {}
        other => panic!("a picture without its flag must not be returned, got {other:?}"),
    }
    fs::remove_file(&stored_path)?;

    // -- Factory reset deletes the local profile folder and returns to the
    // welcome screen with a clean profile.
    expect_ok(call(
        &server.pipe,
        Request::SetProfilePicture { path: png_path },
    ));
    let source = dir.dir("in")?;
    let destination = dir.dir("out")?;
    expect_ok(call(
        &server.pipe,
        Request::UpsertRule {
            rule: Box::new(new_rule("Docs", &source, &destination, &["pdf"])),
        },
    ));
    assert!(stored_path.exists());
    let reset = expect_ok(call(&server.pipe, Request::FactoryReset));
    assert!(!reset.terms_accepted, "the welcome screen reappears");
    assert_eq!(reset.config.profile_name, "", "the name is cleared");
    assert!(!reset.config.profile_picture);
    assert!(reset.config.rules.is_empty());
    assert!(
        !sorta::profile::profile_dir(dir.path()).exists(),
        "factory reset deletes the profile folder"
    );
    assert!(!stored_path.exists());
    match call(&server.pipe, Request::GetProfilePicture) {
        Response::ProfilePicture { image: None } => {}
        other => panic!("expected no picture after reset, got {other:?}"),
    }
    Ok(())
}

fn encoded_again(png_bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(png_bytes)
}

#[test]
fn missing_agent_pipe_surfaces_as_agent_unavailable() {
    let pipe = unique_pipe("missing_agent");
    let err = bridge::call(&pipe, &Request::Ping).expect_err("no server listens on this pipe");
    assert_eq!(err.code, "agent_unavailable");
    assert!(!err.message.is_empty());
}
