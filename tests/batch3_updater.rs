//! Batch 3 integration tests for `sorta::updater`.
//!
//! No real network request is made in these tests. The release API is
//! replaced by an in-memory `ReleaseTransport` that records the URLs it is
//! asked for and returns canned statuses/bodies (or errors). The real
//! `HttpTransport` is only asked to refuse URLs that are not the Sorta
//! GitHub Releases API, which happens before any socket is opened.

use std::io;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use sorta::config::{AppState, UpdateInfo};
use sorta::updater::{
    latest_release_url, skip_version, FetchResponse, HttpTransport, ReleaseTransport, UpdateOutcome,
    Updater, MAX_NOTES_CHARS,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PAGE_PREFIX: &str = "https://github.com/h4mzaaa/sorta/releases/tag/";

fn page_url(tag: &str) -> String {
    format!("{PAGE_PREFIX}{tag}")
}

// ---------------------------------------------------------------------------
// Fake transport
// ---------------------------------------------------------------------------

type Handler = dyn Fn(&str) -> Result<FetchResponse, String> + Send + Sync + 'static;

/// In-memory `ReleaseTransport`: records every URL and answers with a canned
/// response (or runs a custom handler for in-flight side effects).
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

    /// Always fails like an offline machine.
    fn failing(message: &str) -> Self {
        let message = message.to_string();
        Self::new(move |_| Err(message.clone()))
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn call_count(&self) -> usize {
        self.calls.lock().map(|guard| guard.len()).unwrap_or(0)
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

/// A minimal GitHub "latest release" JSON document. Asset and download
/// fields are included on purpose: the updater must ignore them.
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
        "tarball_url": "https://api.github.com/repos/h4mzaaa/sorta/tarball/v9.9.9",
        "zipball_url": "https://api.github.com/repos/h4mzaaa/sorta/zipball/v9.9.9",
        "assets": [{
            "name": "Sorta-Setup.exe",
            "size": 12_345_678,
            "browser_download_url": "https://github.com/h4mzaaa/sorta/releases/download/v9.9.9/Sorta-Setup.exe"
        }]
    })
    .to_string()
}

fn available_json(tag: &str) -> String {
    release_json(tag, &page_url(tag), "Release notes", false, false)
}

fn updater_with(fake: &FakeTransport, current: &str) -> Updater {
    Updater::with_transport(Box::new(fake.clone())).with_current_version(current)
}

fn enabled_state() -> AppState {
    let mut state = AppState::default();
    state.config.update_check_enabled = true;
    state
}

fn stale_offer() -> UpdateInfo {
    UpdateInfo {
        version: "0.0.1".to_string(),
        url: page_url("v0.0.1"),
        notes: "stale".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Opt-in and metadata
// ---------------------------------------------------------------------------

#[test]
fn update_check_is_off_by_default_and_never_calls_the_transport() -> TestResult {
    let fake = FakeTransport::replying(200, available_json("v9.9.9"));
    let mut state = AppState::default();
    assert!(
        !state.config.update_check_enabled,
        "update checks must be opt-in"
    );
    assert!(state.config.skipped_version.is_none());

    // Production wiring: real transport, official endpoint, installed version.
    let production = Updater::new();
    assert_eq!(production.endpoint(), latest_release_url());
    assert_eq!(
        latest_release_url(),
        "https://api.github.com/repos/h4mzaaa/sorta/releases/latest"
    );
    assert_eq!(production.current_version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(Updater::default().endpoint(), latest_release_url());

    // With the opt-in off, even an installed updater does nothing.
    let mut state_with_default = AppState::default();
    assert_eq!(
        production.check_if_enabled(&mut state_with_default),
        UpdateOutcome::Disabled
    );
    assert!(state_with_default.ui.update.is_none());

    // Injected transport, opt-in off: Disabled and zero transport calls.
    let updater = updater_with(&fake, "1.0.0");
    assert_eq!(updater.endpoint(), latest_release_url());
    assert_eq!(updater.current_version(), "1.0.0");

    state.ui.update = Some(stale_offer());
    let outcome = updater.check_if_enabled(&mut state);
    assert_eq!(outcome, UpdateOutcome::Disabled);
    assert_eq!(outcome.available(), None);
    assert_eq!(fake.call_count(), 0, "a disabled check must not touch the network");
    assert!(state.ui.update.is_none(), "a disabled check clears any stale offer");
    assert!(state.config.skipped_version.is_none());
    Ok(())
}

#[test]
fn newer_release_is_offered_with_validated_metadata_and_one_request() -> TestResult {
    let notes = "## What's new\n- Faster rules\n- Safer cleanup";
    let mut state = enabled_state();
    let fake = FakeTransport::replying(
        200,
        release_json("v1.1.0", &page_url("v1.1.0"), notes, false, false),
    );
    let updater = updater_with(&fake, "1.0.0");

    let outcome = updater.check_if_enabled(&mut state);
    let expected_url = page_url("v1.1.0");
    match &outcome {
        UpdateOutcome::Available(info) => {
            assert_eq!(info.version, "1.1.0");
            assert_eq!(info.url, expected_url);
            assert_eq!(info.notes, notes);
        }
        other => return Err(format!("expected Available, got {other:?}").into()),
    }
    assert_eq!(outcome.available(), state.ui.update.as_ref());
    let offered = state.ui.update.as_ref().ok_or("offer missing from UI state")?;
    assert_eq!(offered.version, "1.1.0");
    assert_eq!(offered.url, expected_url);
    assert_eq!(offered.notes, notes);

    // Exactly one request, to the official releases API. Nothing downloads or
    // opens the attached installer; the release page is only offered as a URL.
    assert_eq!(fake.calls(), vec![latest_release_url()]);
    assert!(offered.url.starts_with("https://github.com/h4mzaaa/sorta/releases/"));
    assert!(!offered.url.contains("download"));
    assert!(!offered.url.ends_with(".exe"));
    assert_eq!(state.config.skipped_version, None);

    // A `v`-prefixed tag is normalized to plain x.y.z, and `V`/no prefix work too.
    for tag in ["v1.2.3", "V1.2.3", "1.2.3"] {
        let fake = FakeTransport::replying(200, available_json(tag));
        let mut state = enabled_state();
        let outcome = updater_with(&fake, "1.0.0").check_if_enabled(&mut state);
        match outcome {
            UpdateOutcome::Available(info) => assert_eq!(info.version, "1.2.3", "tag {tag}"),
            other => return Err(format!("tag {tag}: expected Available, got {other:?}").into()),
        }
    }
    Ok(())
}

#[test]
fn up_to_date_and_older_releases_offer_nothing_and_clear_an_old_offer() -> TestResult {
    // same version, older version: nothing to offer
    for (current, tag) in [("1.0.0", "v1.0.0"), ("1.0.0", "0.9.0"), ("1.0.0", "0.0.1")] {
        let fake = FakeTransport::replying(200, available_json(tag));
        let mut state = enabled_state();
        state.ui.update = Some(stale_offer());
        let outcome = updater_with(&fake, current).check_if_enabled(&mut state);
        let expected_latest = tag.trim_start_matches('v');
        assert_eq!(
            outcome,
            UpdateOutcome::UpToDate {
                latest: expected_latest.to_string()
            },
            "current {current}, tag {tag}"
        );
        assert!(state.ui.update.is_none(), "an old offer is cleared");
        assert_eq!(fake.call_count(), 1);
    }

    // Numeric, not lexicographic, comparison.
    let fake = FakeTransport::replying(200, available_json("v1.9.9"));
    let mut state = enabled_state();
    assert_eq!(
        updater_with(&fake, "1.10.0").check_if_enabled(&mut state),
        UpdateOutcome::UpToDate {
            latest: "1.9.9".to_string()
        }
    );
    let fake = FakeTransport::replying(200, available_json("v1.10.0"));
    let mut state = enabled_state();
    match updater_with(&fake, "1.9.9").check_if_enabled(&mut state) {
        UpdateOutcome::Available(info) => assert_eq!(info.version, "1.10.0"),
        other => return Err(format!("expected Available, got {other:?}").into()),
    }

    // A skipped version that is not newer than the installed one is simply
    // up to date (no update is offered either way).
    let fake = FakeTransport::replying(200, available_json("v1.0.0"));
    let mut state = enabled_state();
    state.config.skipped_version = Some("1.0.0".to_string());
    assert_eq!(
        updater_with(&fake, "1.0.0").check_if_enabled(&mut state),
        UpdateOutcome::UpToDate {
            latest: "1.0.0".to_string()
        }
    );
    assert!(state.ui.update.is_none());
    Ok(())
}

#[test]
fn skip_this_version_hides_only_that_version() -> TestResult {
    let mut state = enabled_state();
    let fake = FakeTransport::replying(200, available_json("v1.1.0"));
    let updater = updater_with(&fake, "1.0.0");

    // First check offers v1.1.0.
    assert!(matches!(
        updater.check_if_enabled(&mut state),
        UpdateOutcome::Available(_)
    ));
    assert_eq!(state.ui.update.as_ref().map(|u| u.version.as_str()), Some("1.1.0"));

    // "Skip this version" remembers it and hides the current offer.
    skip_version(&mut state, "1.1.0");
    assert_eq!(state.config.skipped_version.as_deref(), Some("1.1.0"));
    assert!(state.ui.update.is_none());

    // The next check reports the skip instead of offering it again.
    assert_eq!(
        updater.check_if_enabled(&mut state),
        UpdateOutcome::Skipped {
            version: "1.1.0".to_string()
        }
    );
    assert!(state.ui.update.is_none());
    assert_eq!(fake.call_count(), 2, "the check still asked the API once");

    // A newer release is offered again, even though the old one stays skipped.
    let newer = FakeTransport::replying(200, available_json("v1.1.1"));
    let outcome = updater_with(&newer, "1.0.0").check_if_enabled(&mut state);
    match &outcome {
        UpdateOutcome::Available(info) => assert_eq!(info.version, "1.1.1"),
        other => return Err(format!("expected Available(1.1.1), got {other:?}").into()),
    }
    assert_eq!(state.ui.update.as_ref().map(|u| u.version.as_str()), Some("1.1.1"));
    assert_eq!(state.config.skipped_version.as_deref(), Some("1.1.0"));

    // Skipping with a `v` prefix matches the normalized offered version.
    skip_version(&mut state, "v1.1.1");
    assert_eq!(state.config.skipped_version.as_deref(), Some("v1.1.1"));
    assert!(state.ui.update.is_none(), "the matching offer is hidden");
    assert_eq!(
        updater_with(&newer, "1.0.0").check_if_enabled(&mut state),
        UpdateOutcome::Skipped {
            version: "1.1.1".to_string()
        }
    );

    // Skipping a different version leaves the current offer alone.
    let latest = FakeTransport::replying(200, available_json("v2.0.0"));
    let outcome = updater_with(&latest, "1.0.0").check_if_enabled(&mut state);
    assert!(matches!(outcome, UpdateOutcome::Available(_)));
    skip_version(&mut state, "1.5.0");
    assert_eq!(state.config.skipped_version.as_deref(), Some("1.5.0"));
    assert_eq!(
        state.ui.update.as_ref().map(|u| u.version.as_str()),
        Some("2.0.0"),
        "an offer for another version stays visible"
    );
    Ok(())
}

#[test]
fn notes_are_trimmed_and_capped_at_the_limit_on_a_character_boundary() -> TestResult {
    assert_eq!(MAX_NOTES_CHARS, 2_000);

    // Trimmed, short notes are kept as they are.
    let fake = FakeTransport::replying(
        200,
        release_json("v1.1.0", &page_url("v1.1.0"), "  short notes \n", false, false),
    );
    let mut state = enabled_state();
    match updater_with(&fake, "1.0.0").check_if_enabled(&mut state) {
        UpdateOutcome::Available(info) => assert_eq!(info.notes, "short notes"),
        other => return Err(format!("expected Available, got {other:?}").into()),
    }

    // Overlong notes (multi-byte characters) are cut at MAX_NOTES_CHARS
    // characters with an ellipsis, never in the middle of a character.
    let long: String = "é".repeat(MAX_NOTES_CHARS + 250);
    let fake = FakeTransport::replying(
        200,
        release_json("v1.1.0", &page_url("v1.1.0"), &long, false, false),
    );
    let mut state = enabled_state();
    match updater_with(&fake, "1.0.0").check_if_enabled(&mut state) {
        UpdateOutcome::Available(info) => {
            assert_eq!(info.notes.chars().count(), MAX_NOTES_CHARS);
            assert!(info.notes.ends_with('…'));
            assert!(info.notes.chars().all(|c| c == 'é' || c == '…'));
        }
        other => return Err(format!("expected Available, got {other:?}").into()),
    }

    // A missing `body` field is treated as empty notes.
    let json = r#"{"tag_name":"v1.1.0","html_url":"https://github.com/h4mzaaa/sorta/releases/tag/v1.1.0"}"#;
    let fake = FakeTransport::replying(200, json);
    let mut state = enabled_state();
    match updater_with(&fake, "1.0.0").check_if_enabled(&mut state) {
        UpdateOutcome::Available(info) => assert_eq!(info.notes, ""),
        other => return Err(format!("expected Available, got {other:?}").into()),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Failures: every unusable answer is refused without an offer
// ---------------------------------------------------------------------------

#[test]
fn failed_and_untrustworthy_responses_never_produce_an_offer() -> TestResult {
    // (description, fake transport, expected fragment of the failure message)
    let good_url = page_url("v1.1.0");
    let cases: Vec<(&str, FakeTransport, &str)> = vec![
        (
            "transport error",
            FakeTransport::failing("update request failed: simulated offline"),
            "simulated offline",
        ),
        (
            "HTTP 404",
            FakeTransport::replying(404, r#"{"message":"Not Found"}"#),
            "404",
        ),
        ("HTTP 500", FakeTransport::replying(500, "oops"), "HTTP 500"),
        ("HTTP 301", FakeTransport::replying(301, ""), "HTTP 301"),
        ("HTTP 403", FakeTransport::replying(403, "rate limited"), "HTTP 403"),
        (
            "non-JSON body",
            FakeTransport::replying(200, "<html>maintenance</html>"),
            "could not be read",
        ),
        // A JSON array is not a release object; it lacks every field.
        (
            "JSON array",
            FakeTransport::replying(200, "[]"),
            "no version tag",
        ),
        (
            "missing tag",
            FakeTransport::replying(
                200,
                r#"{"html_url":"https://github.com/h4mzaaa/sorta/releases/tag/v1.1.0"}"#,
            ),
            "no version tag",
        ),
        (
            "tag is not a version",
            FakeTransport::replying(
                200,
                release_json("nightly", &good_url, "notes", false, false),
            ),
            "not a valid x.y.z version",
        ),
        (
            "draft release",
            FakeTransport::replying(
                200,
                release_json("v1.1.0", &good_url, "notes", true, false),
            ),
            "draft",
        ),
        (
            "pre-release",
            FakeTransport::replying(
                200,
                release_json("v1.1.0", &good_url, "notes", false, true),
            ),
            "pre-release",
        ),
        (
            "missing page URL",
            FakeTransport::replying(200, r#"{"tag_name":"v1.1.0","body":"notes"}"#),
            "no page URL",
        ),
        (
            "plain HTTP page URL",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "http://github.com/h4mzaaa/sorta/releases/tag/v1.1.0",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "another repository's release page",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "https://github.com/someone/else/releases/tag/v1.1.0",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "installer download URL instead of a release page",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "https://github.com/h4mzaaa/sorta/releases/download/v1.1.0/Sorta-Setup.exe",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "foreign host",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "https://evil.example/h4mzaaa/sorta/releases/tag/v1.1.0",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "host that merely starts with the GitHub name",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "https://github.com.evil.example/h4mzaaa/sorta/releases/tag/v1.1.0",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "path traversal in the release page URL",
            FakeTransport::replying(
                200,
                release_json(
                    "v1.1.0",
                    "https://github.com/h4mzaaa/sorta/releases/tag/../../../evil",
                    "notes",
                    false,
                    false,
                ),
            ),
            "official",
        ),
        (
            "script URL",
            FakeTransport::replying(
                200,
                release_json("v1.1.0", "javascript:alert(1)", "notes", false, false),
            ),
            "official",
        ),
    ];

    for (name, fake, expected) in cases {
        let mut state = enabled_state();
        state.ui.update = Some(stale_offer());
        let outcome = updater_with(&fake, "1.0.0").check_if_enabled(&mut state);
        match &outcome {
            UpdateOutcome::Failed { message } => {
                assert!(
                    message.contains(expected),
                    "{name}: message {message:?} should contain {expected:?}"
                );
            }
            other => return Err(format!("{name}: expected Failed, got {other:?}").into()),
        }
        assert_eq!(outcome.available(), None, "{name}");
        assert!(state.ui.update.is_none(), "{name}: a failed check clears the old offer");
        assert_eq!(fake.call_count(), 1, "{name}: exactly one request");
        assert!(state.config.skipped_version.is_none(), "{name}");
    }

    // An unparsable installed version fails before any request is made.
    let fake = FakeTransport::replying(200, available_json("v1.1.0"));
    let mut state = enabled_state();
    let outcome = updater_with(&fake, "not-a-version").check_if_enabled(&mut state);
    match outcome {
        UpdateOutcome::Failed { message } => {
            assert!(message.contains("not a valid x.y.z version"), "{message}");
        }
        other => return Err(format!("expected Failed, got {other:?}").into()),
    }
    assert_eq!(fake.call_count(), 0);
    assert!(state.ui.update.is_none());
    Ok(())
}

#[test]
fn real_http_transport_refuses_foreign_urls_before_opening_a_socket() -> TestResult {
    // Error paths only: none of these URLs reaches the network.
    let transport = HttpTransport::new();
    for url in [
        "http://api.github.com/repos/h4mzaaa/sorta/releases/latest",
        "https://api.github.com/repos/someone/else/releases/latest",
        "https://api.github.com/repos/h4mzaaa/sorta/releases/latest?per_page=100",
        "https://example.com/repos/h4mzaaa/sorta/releases/latest",
        "file:///C:/Windows/win.ini",
    ] {
        let error = transport
            .fetch_latest(url)
            .err()
            .ok_or_else(|| format!("{url} must be refused"))?;
        assert!(error.contains("refusing to contact"), "{url}: {error}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Background thread
// ---------------------------------------------------------------------------

#[test]
fn spawn_check_with_opt_in_off_returns_disabled_without_a_request() -> TestResult {
    let fake = FakeTransport::replying(200, available_json("v9.9.9"));
    let updater = Arc::new(updater_with(&fake, "1.0.0"));
    let state = Arc::new(RwLock::new(AppState::default()));
    assert!(!state.read().map_err(|_| "poisoned")?.config.update_check_enabled);

    let handle = updater.spawn_check(&state)?;
    let outcome = handle.join().map_err(|_| "update thread panicked")?;
    assert_eq!(outcome, UpdateOutcome::Disabled);
    assert_eq!(fake.call_count(), 0, "disabled means no network at all");
    assert!(state.read().map_err(|_| "poisoned")?.ui.update.is_none());
    Ok(())
}

#[test]
fn spawn_check_runs_on_the_update_thread_and_sets_the_offer() -> TestResult {
    let observed_thread: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let recorder = Arc::clone(&observed_thread);
    let fake = FakeTransport::new(move |_| {
        if let Ok(mut guard) = recorder.lock() {
            *guard = std::thread::current().name().map(str::to_string);
        }
        // Simulate some network latency so the caller demonstrably continues.
        std::thread::sleep(Duration::from_millis(30));
        Ok(FetchResponse {
            status: 200,
            body: available_json("v1.1.0"),
        })
    });
    let updater = Arc::new(updater_with(&fake, "1.0.0"));
    let state = Arc::new(RwLock::new(enabled_state()));

    let handle = updater.spawn_check(&state)?;
    let outcome = handle.join().map_err(|_| "update thread panicked")?;
    let expected_url = page_url("v1.1.0");
    match &outcome {
        UpdateOutcome::Available(info) => {
            assert_eq!(info.version, "1.1.0");
            assert_eq!(info.url, expected_url);
        }
        other => return Err(format!("expected Available, got {other:?}").into()),
    }

    let thread_name = observed_thread.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(
        thread_name.as_deref(),
        Some("sorta-update-check"),
        "the blocking request must run on the background thread"
    );
    assert_eq!(fake.calls(), vec![latest_release_url()]);
    let guard = state.read().map_err(|_| "poisoned")?;
    let offered = guard.ui.update.as_ref().ok_or("offer missing from UI state")?;
    assert_eq!(offered.version, "1.1.0");
    assert_eq!(offered.url, expected_url);
    assert_eq!(guard.config.skipped_version, None);
    Ok(())
}

#[test]
fn spawn_check_respects_opt_out_while_the_request_is_in_flight() -> TestResult {
    let state = Arc::new(RwLock::new(enabled_state()));
    let in_flight = Arc::clone(&state);
    let fake = FakeTransport::new(move |_| {
        // The user turns update checks off while the request is on the wire.
        if let Ok(mut guard) = in_flight.write() {
            guard.config.update_check_enabled = false;
        }
        Ok(FetchResponse {
            status: 200,
            body: available_json("v1.1.0"),
        })
    });
    let updater = Arc::new(updater_with(&fake, "1.0.0"));

    let handle = updater.spawn_check(&state)?;
    let outcome = handle.join().map_err(|_| "update thread panicked")?;
    assert_eq!(outcome, UpdateOutcome::Disabled);
    assert_eq!(fake.call_count(), 1, "the request had already started");
    let guard = state.read().map_err(|_| "poisoned")?;
    assert!(!guard.config.update_check_enabled);
    assert!(
        guard.ui.update.is_none(),
        "an offer must not appear after the user opted out"
    );
    Ok(())
}

#[test]
fn spawn_check_respects_skipping_while_the_request_is_in_flight() -> TestResult {
    let state = Arc::new(RwLock::new(enabled_state()));
    let in_flight = Arc::clone(&state);
    let fake = FakeTransport::new(move |_| {
        // The user clicks "Skip this version" while the request is on the wire.
        if let Ok(mut guard) = in_flight.write() {
            skip_version(&mut guard, "1.1.0");
        }
        Ok(FetchResponse {
            status: 200,
            body: available_json("v1.1.0"),
        })
    });
    let updater = Arc::new(updater_with(&fake, "1.0.0"));

    let handle = updater.spawn_check(&state)?;
    let outcome = handle.join().map_err(|_| "update thread panicked")?;
    assert_eq!(
        outcome,
        UpdateOutcome::Skipped {
            version: "1.1.0".to_string()
        }
    );
    assert_eq!(fake.call_count(), 1);
    let guard = state.read().map_err(|_| "poisoned")?;
    assert_eq!(guard.config.skipped_version.as_deref(), Some("1.1.0"));
    assert!(guard.ui.update.is_none(), "the skipped version must not be offered");
    Ok(())
}

#[test]
fn spawn_check_honours_a_version_skipped_before_the_request_and_clears_old_offers(
) -> TestResult {
    // Already skipped before the check starts.
    let fake = FakeTransport::replying(200, available_json("v1.1.0"));
    let updater = Arc::new(updater_with(&fake, "1.0.0"));
    let mut state = enabled_state();
    state.config.skipped_version = Some("v1.1.0".to_string());
    let state = Arc::new(RwLock::new(state));
    let outcome = updater
        .spawn_check(&state)?
        .join()
        .map_err(|_| "update thread panicked")?;
    assert_eq!(
        outcome,
        UpdateOutcome::Skipped {
            version: "1.1.0".to_string()
        }
    );
    assert_eq!(fake.call_count(), 1);
    assert!(state.read().map_err(|_| "poisoned")?.ui.update.is_none());

    // A failing background check clears an offer left over from an earlier check.
    let fake = FakeTransport::failing("update request failed: simulated timeout");
    let updater = Arc::new(updater_with(&fake, "1.0.0"));
    let mut state = enabled_state();
    state.ui.update = Some(stale_offer());
    let state = Arc::new(RwLock::new(state));
    let outcome = updater
        .spawn_check(&state)?
        .join()
        .map_err(|_| "update thread panicked")?;
    match outcome {
        UpdateOutcome::Failed { message } => assert!(message.contains("simulated timeout")),
        other => return Err(format!("expected Failed, got {other:?}").into()),
    }
    assert!(state.read().map_err(|_| "poisoned")?.ui.update.is_none());
    Ok(())
}

#[test]
fn spawn_check_can_be_called_again_after_a_finished_check() -> TestResult {
    // Two consecutive checks work; the second one sees a newer release.
    let state = Arc::new(RwLock::new(enabled_state()));
    let first = Arc::new(updater_with(
        &FakeTransport::replying(200, available_json("v1.1.0")),
        "1.0.0",
    ));
    let outcome = first
        .spawn_check(&state)?
        .join()
        .map_err(|_| "update thread panicked")?;
    assert!(matches!(outcome, UpdateOutcome::Available(info) if info.version == "1.1.0"));

    let second_fake = FakeTransport::replying(200, available_json("v1.2.0"));
    let second = Arc::new(updater_with(&second_fake, "1.0.0"));
    let outcome = second
        .spawn_check(&state)?
        .join()
        .map_err(|_| "update thread panicked")?;
    assert!(matches!(outcome, UpdateOutcome::Available(info) if info.version == "1.2.0"));
    assert_eq!(second_fake.call_count(), 1);
    assert_eq!(
        state
            .read()
            .map_err(|_| "poisoned")?
            .ui
            .update
            .as_ref()
            .map(|u| u.version.as_str()),
        Some("1.2.0")
    );
    Ok(())
}

// Keep the `io` import meaningful: `spawn_check` returns `io::Result`.
#[test]
fn spawn_check_returns_an_io_result() -> TestResult {
    let fake = FakeTransport::replying(200, available_json("v9.9.9"));
    let updater = Arc::new(updater_with(&fake, "1.0.0"));
    let state = Arc::new(RwLock::new(AppState::default()));
    let result: io::Result<_> = updater.spawn_check(&state);
    let handle = result?;
    let _ = handle.join().map_err(|_| "update thread panicked")?;
    Ok(())
}
