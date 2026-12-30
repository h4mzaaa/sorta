//! Opt-in update check against the GitHub Releases API.
//!
//! # Privacy and safety model
//!
//! * **Opt-in, off by default.** Nothing here contacts the network unless
//!   [`crate::config::AppConfig::update_check_enabled`] is `true`. When it is
//!   off, [`Updater::check_if_enabled`] returns [`UpdateOutcome::Disabled`]
//!   and [`Updater::spawn_check`] never calls the transport at all.
//! * **One HTTPS endpoint.** The only URL the updater ever requests is
//!   `https://api.github.com/repos/h4mzaaa/sorta/releases/latest`
//!   ([`latest_release_url`]). Transport is `ureq` with `https_only(true)`,
//!   connect/global timeouts, a redirect cap and a response size cap. The real
//!   transport ([`HttpTransport`]) refuses any URL outside the Sorta releases
//!   API before opening a socket.
//! * **Background thread.** The blocking `ureq` call runs on a dedicated
//!   thread started by [`Updater::spawn_check`]; the UI/agent thread is never
//!   blocked by the network.
//! * **Never downloads or runs anything.** The updater only reads release
//!   metadata (`tag_name`, `html_url`, `body`). Installers and assets are
//!   ignored; there is no code path that downloads, executes or installs a
//!   file. A newer version is offered as an [`UpdateInfo`] and the UI may only
//!   open its release page (`UpdateInfo.url`, validated to be an official
//!   GitHub release page for this repository) in the default browser.
//! * **Skip this version.** [`skip_version`] stores the version the user
//!   skipped; a newer release is offered again.
//!
//! What the request reveals to GitHub: the user's IP address and the app
//! version in the `User-Agent` header. This is the only network use in Sorta
//! and is disclosed in the terms.

use std::fmt;
use std::io;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{AppState, UpdateInfo, PRODUCT_NAME};

/// GitHub repository (`owner/name`) that hosts Sorta's releases.
pub const GITHUB_REPO: &str = "h4mzaaa/sorta";

/// Connect timeout for the update request.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Total time budget for the update request (DNS, connect, TLS, response).
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(20);

/// Redirects followed at most (GitHub may redirect moved repositories).
pub const MAX_REDIRECTS: u32 = 2;

/// Largest release response body accepted (bytes).
pub const MAX_RESPONSE_BYTES: u64 = 512 * 1024;

/// Release notes longer than this many characters are truncated.
pub const MAX_NOTES_CHARS: usize = 2_000;

/// Longest accepted release page URL.
pub const MAX_URL_LEN: usize = 2048;

/// URL of the latest published release (the only endpoint Sorta contacts).
pub fn latest_release_url() -> String {
    format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest")
}

fn api_url_prefix() -> String {
    format!("https://api.github.com/repos/{GITHUB_REPO}/releases/")
}

fn release_page_prefix() -> String {
    format!("https://github.com/{GITHUB_REPO}/releases/")
}

fn user_agent() -> String {
    format!("{PRODUCT_NAME}/{}", env!("CARGO_PKG_VERSION"))
}

/// True only for the Sorta latest-release HTTPS API URL
/// (`https://api.github.com/repos/<repo>/releases/<one segment>`). Query
/// strings, fragments, extra path segments and dot segments are refused, so
/// the request cannot be redirected to another repository or API by path
/// tricks.
fn is_allowed_api_url(url: &str) -> bool {
    let prefix = api_url_prefix();
    match url.strip_prefix(&prefix) {
        Some(rest) => is_safe_segment(rest),
        None => false,
    }
}

/// True only for HTTPS *tag pages* of a Sorta release on GitHub
/// (`https://github.com/<repo>/releases/tag/<tag>`). Download URLs
/// (`.../releases/download/...`), other repositories, plain HTTP and every
/// other page shape are refused.
pub(crate) fn is_allowed_release_page(url: &str) -> bool {
    let prefix = release_page_prefix();
    match url
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_prefix("tag/"))
    {
        Some(tag) => is_safe_segment(tag),
        None => false,
    }
}

/// One non-empty URL path segment made only of characters that cannot change
/// the meaning of the URL (no `/`, `?`, `#`, `%`, `\`, whitespace or `..`).
fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_URL_LEN
        && segment != "."
        && segment != ".."
        && segment.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'~')
        })
}

// ---------------------------------------------------------------------------
// Version
// ---------------------------------------------------------------------------

/// A strict `major.minor.patch` version (no pre-release or build suffix).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parse `X.Y.Z`, allowing one optional leading `v`/`V` (GitHub tags are
    /// usually `v1.2.3`). Leading zeros and extra components are rejected.
    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        let digits = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let mut parts = digits.split('.');
        let major = parse_number(parts.next()?)?;
        let minor = parse_number(parts.next()?)?;
        let patch = parse_number(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

fn parse_number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if text.len() > 1 && text.starts_with('0') {
        return None;
    }
    text.parse::<u64>().ok()
}

/// Compare two version strings, tolerating an optional leading `v`.
fn same_version(a: &str, b: &str) -> bool {
    match (Version::parse(a), Version::parse(b)) {
        (Some(left), Some(right)) => left == right,
        _ => a.trim() == b.trim(),
    }
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

/// HTTP status and body of a release lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResponse {
    pub status: u16,
    pub body: String,
}

/// How the updater reaches the release API.
///
/// Production uses [`HttpTransport`]. Tests inject a fake so no real network
/// request is made.
pub trait ReleaseTransport: Send + Sync {
    /// GET `url` and return the HTTP status and body without treating
    /// non-2xx statuses as transport errors.
    fn fetch_latest(&self, url: &str) -> Result<FetchResponse, String>;
}

/// Real HTTPS transport: blocking `ureq` agent with timeouts, HTTPS only, no
/// status-as-error, a redirect cap and a response size cap.
pub struct HttpTransport {
    agent: ureq::Agent,
}

impl HttpTransport {
    /// Build the agent. Does not open any connection.
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .http_status_as_error(false)
            .timeout_global(Some(TOTAL_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .max_redirects(MAX_REDIRECTS)
            .user_agent(user_agent())
            .build();
        let agent: ureq::Agent = config.into();
        Self { agent }
    }
}

impl Default for HttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReleaseTransport for HttpTransport {
    fn fetch_latest(&self, url: &str) -> Result<FetchResponse, String> {
        // Refuse anything that is not the Sorta releases API before a socket
        // is opened, even if a caller passes a different URL.
        if !is_allowed_api_url(url) {
            return Err(format!(
                "refusing to contact a URL that is not the {PRODUCT_NAME} GitHub Releases API: {url}"
            ));
        }
        let mut response = self
            .agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .call()
            .map_err(|err| format!("update request failed: {err}"))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_string()
            .map_err(|err| format!("could not read the update response: {err}"))?;
        Ok(FetchResponse { status, body })
    }
}

// ---------------------------------------------------------------------------
// Release metadata
// ---------------------------------------------------------------------------

/// Subset of the GitHub "latest release" JSON the updater reads. Asset and
/// download fields are deliberately not modelled: the updater never downloads
/// or runs anything.
#[derive(Debug, Deserialize)]
struct GithubRelease {
    #[serde(default)]
    tag_name: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// Trim release notes and cap them at [`MAX_NOTES_CHARS`] characters (on a
/// character boundary) with an ellipsis.
fn truncate_notes(body: Option<&str>) -> String {
    let text = body.unwrap_or("").trim();
    if text.chars().count() <= MAX_NOTES_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX_NOTES_CHARS - 1).collect();
    out.push('…');
    out
}

/// Result of an update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateOutcome {
    /// Update checks are turned off in settings; nothing was contacted.
    Disabled,
    /// A newer release is available and the user has not skipped it. The
    /// pages URL is an official GitHub release page for this repository.
    Available(UpdateInfo),
    /// The installed version is the latest (or newer than the published one).
    UpToDate { latest: String },
    /// The latest release is a version the user chose to skip.
    Skipped { version: String },
    /// The check failed (network, HTTP status or unreadable response).
    Failed { message: String },
}

impl UpdateOutcome {
    /// The offered update, when there is one.
    pub fn available(&self) -> Option<&UpdateInfo> {
        match self {
            UpdateOutcome::Available(info) => Some(info),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Updater
// ---------------------------------------------------------------------------

/// Update checker. Blocking: call [`Updater::check`] /
/// [`Updater::check_if_enabled`] from a background thread (or use
/// [`Updater::spawn_check`]).
pub struct Updater {
    transport: Box<dyn ReleaseTransport>,
    endpoint: String,
    current_version: String,
}

impl Updater {
    /// Production updater: real HTTPS transport, official releases endpoint,
    /// installed version from `CARGO_PKG_VERSION`.
    pub fn new() -> Self {
        Self {
            transport: Box::new(HttpTransport::new()),
            endpoint: latest_release_url(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    /// Updater with an injected transport (tests). Uses the official endpoint
    /// and installed version unless overridden.
    pub fn with_transport(transport: Box<dyn ReleaseTransport>) -> Self {
        Self {
            transport,
            endpoint: latest_release_url(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }

    /// Override the endpoint URL (tests). The real [`HttpTransport`] still
    /// refuses anything but the official GitHub releases API URL before
    /// opening a connection; only an injected transport sees other URLs.
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }

    /// Override the installed version the release is compared against (tests).
    pub fn with_current_version(mut self, version: impl Into<String>) -> Self {
        self.current_version = version.into();
        self
    }

    /// The endpoint this updater contacts.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The installed version this updater compares against.
    pub fn current_version(&self) -> &str {
        &self.current_version
    }

    /// Perform the blocking update check. Pure with respect to application
    /// state: the caller decides what to do with the outcome.
    pub fn check(&self, skipped_version: Option<&str>) -> UpdateOutcome {
        let Some(current) = Version::parse(&self.current_version) else {
            return UpdateOutcome::Failed {
                message: format!(
                    "the installed version '{}' is not a valid x.y.z version",
                    self.current_version
                ),
            };
        };
        let response = match self.transport.fetch_latest(&self.endpoint) {
            Ok(response) => response,
            Err(message) => return UpdateOutcome::Failed { message },
        };
        if response.status == 404 {
            return UpdateOutcome::Failed {
                message: "no published release was found (HTTP 404)".to_string(),
            };
        }
        if !(200..300).contains(&response.status) {
            return UpdateOutcome::Failed {
                message: format!(
                    "the release server answered with HTTP {}",
                    response.status
                ),
            };
        }
        let release: GithubRelease = match serde_json::from_str(&response.body) {
            Ok(release) => release,
            Err(err) => {
                return UpdateOutcome::Failed {
                    message: format!("the release information could not be read: {err}"),
                };
            }
        };
        if release.draft || release.prerelease {
            return UpdateOutcome::Failed {
                message:
                    "the latest release is marked as a draft or pre-release, so it is not offered"
                        .to_string(),
            };
        }
        let Some(tag) = release.tag_name.as_deref() else {
            return UpdateOutcome::Failed {
                message: "the release has no version tag".to_string(),
            };
        };
        let Some(latest) = Version::parse(tag) else {
            return UpdateOutcome::Failed {
                message: format!("the release tag '{tag}' is not a valid x.y.z version"),
            };
        };
        let Some(url) = release.html_url.as_deref() else {
            return UpdateOutcome::Failed {
                message: "the release has no page URL".to_string(),
            };
        };
        if !is_allowed_release_page(url) {
            return UpdateOutcome::Failed {
                message: format!(
                    "the release page URL is not an official {PRODUCT_NAME} GitHub release page, so the update is not offered"
                ),
            };
        }
        let version = latest.to_string();
        if latest <= current {
            return UpdateOutcome::UpToDate { latest: version };
        }
        if let Some(skipped) = skipped_version {
            if same_version(skipped, &version) {
                return UpdateOutcome::Skipped { version };
            }
        }
        UpdateOutcome::Available(UpdateInfo {
            version,
            url: url.to_string(),
            notes: truncate_notes(release.body.as_deref()),
        })
    }

    /// Check only when the user opted in. Updates `state.ui.update` with the
    /// offered release (and clears it when there is nothing to offer). With
    /// update checks off this returns [`UpdateOutcome::Disabled`] without
    /// calling the transport.
    pub fn check_if_enabled(&self, state: &mut AppState) -> UpdateOutcome {
        if !state.config.update_check_enabled {
            state.ui.update = None;
            return UpdateOutcome::Disabled;
        }
        let skipped = state.config.skipped_version.clone();
        let outcome = self.check(skipped.as_deref());
        match &outcome {
            UpdateOutcome::Available(info) => state.ui.update = Some(info.clone()),
            _ => state.ui.update = None,
        }
        outcome
    }

    /// Run the update check on a background thread with blocking `ureq`.
    ///
    /// The opt-in is checked before any request is made (so a disabled
    /// setting never touches the network) and again after the request
    /// finishes (so turning update checks off, or skipping the offered
    /// version, while the request was in flight is respected). The background
    /// thread only reads release metadata; it never downloads or runs
    /// anything.
    pub fn spawn_check(
        self: &Arc<Self>,
        state: &Arc<RwLock<AppState>>,
    ) -> io::Result<JoinHandle<UpdateOutcome>> {
        let updater = Arc::clone(self);
        let shared = Arc::clone(state);
        thread::Builder::new()
            .name("sorta-update-check".to_string())
            .spawn(move || {
                // Never contact the network when the opt-in is off.
                let (enabled, skipped) = match shared.read() {
                    Ok(guard) => (
                        guard.config.update_check_enabled,
                        guard.config.skipped_version.clone(),
                    ),
                    Err(_) => {
                        return UpdateOutcome::Failed {
                            message: "application state is unavailable".to_string(),
                        };
                    }
                };
                if !enabled {
                    return UpdateOutcome::Disabled;
                }
                let outcome = updater.check(skipped.as_deref());

                // Re-check the opt-in after the blocking request.
                match shared.write() {
                    Ok(mut guard) => {
                        if !guard.config.update_check_enabled {
                            guard.ui.update = None;
                            return UpdateOutcome::Disabled;
                        }
                        match outcome {
                            UpdateOutcome::Available(info) => {
                                let skipped_now = guard
                                    .config
                                    .skipped_version
                                    .as_deref()
                                    .map(|skipped| same_version(skipped, &info.version))
                                    .unwrap_or(false);
                                if skipped_now {
                                    guard.ui.update = None;
                                    UpdateOutcome::Skipped {
                                        version: info.version,
                                    }
                                } else {
                                    guard.ui.update = Some(info.clone());
                                    UpdateOutcome::Available(info)
                                }
                            }
                            other => {
                                guard.ui.update = None;
                                other
                            }
                        }
                    }
                    // The offered update only lives in `state.ui.update`; if
                    // the state is unavailable the outcome is still returned.
                    Err(_) => outcome,
                }
            })
    }
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

/// Remember that the user chose "Skip this version" for `version`. The
/// skipped release is not offered again; a newer release is.
pub fn skip_version(state: &mut AppState, version: &str) {
    state.config.skipped_version = Some(version.to_string());
    let hide = state
        .ui
        .update
        .as_ref()
        .map(|info| same_version(&info.version, version))
        .unwrap_or(false);
    if hide {
        state.ui.update = None;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parses_x_y_z_with_optional_v() {
        assert_eq!(
            Version::parse("1.2.3"),
            Some(Version {
                major: 1,
                minor: 2,
                patch: 3
            })
        );
        assert_eq!(Version::parse("v1.2.3"), Version::parse("1.2.3"));
        assert_eq!(Version::parse("V0.0.1"), Version::parse("0.0.1"));
        assert_eq!(Version::parse(" 2.10.0 "), Version::parse("2.10.0"));
    }

    #[test]
    fn version_rejects_malformed_input() {
        for bad in [
            "", "v", "1", "1.2", "1.2.3.4", "1.2.3-rc1", "1.2.3+build", "1.2.x", "1..3", "1.2.",
            ".1.2", "01.2.3", "1.02.3", "vv1.2.3", "1.2.3 ", "1.2.-3", "1.2.3beta", "١.٢.٣",
        ] {
            let parsed = Version::parse(bad);
            if bad == "1.2.3 " {
                // Surrounding whitespace is trimmed on purpose.
                assert_eq!(parsed, Version::parse("1.2.3"));
            } else {
                assert_eq!(parsed, None, "should reject {bad:?}");
            }
        }
        assert_eq!(Version::parse(&format!("1.2.{}", u64::MAX)), Version::parse("1.2.18446744073709551615"));
        assert_eq!(Version::parse("1.2.18446744073709551616"), None);
    }

    #[test]
    fn version_ordering_is_numeric_not_lexicographic() {
        assert!(Version::parse("1.10.0") > Version::parse("1.9.9"));
        assert!(Version::parse("0.9.9") < Version::parse("1.0.0"));
        assert!(Version::parse("1.0.0") < Version::parse("1.0.1"));
        assert_eq!(Version::parse("v1.0.0"), Version::parse("1.0.0"));
        assert!(Version::parse("2.0.0") > Version::parse("1.99.99"));
    }

    #[test]
    fn display_round_trips() {
        let version = Version::parse("v12.34.56").expect("valid version literal");
        assert_eq!(version.to_string(), "12.34.56");
    }

    #[test]
    fn same_version_tolerates_v_prefix_and_falls_back_to_text() {
        assert!(same_version("v1.1.0", "1.1.0"));
        assert!(!same_version("1.1.0", "1.1.1"));
        assert!(same_version("not-a-version", "not-a-version"));
        assert!(!same_version("not-a-version", "1.0.0"));
    }

    #[test]
    fn api_url_must_be_the_sorta_releases_api_over_https() {
        assert!(is_allowed_api_url(&latest_release_url()));
        assert!(is_allowed_api_url(&format!(
            "https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
        )));
        // Never plain HTTP, never another host, repository or path.
        assert!(!is_allowed_api_url(&latest_release_url().replace("https://", "http://")));
        assert!(!is_allowed_api_url("https://api.github.com/repos/someone/else/releases/latest"));
        assert!(!is_allowed_api_url(&format!(
            "https://api.github.com/repos/{GITHUB_REPO}/releases/latest?per_page=1"
        )));
        assert!(!is_allowed_api_url(&format!(
            "https://api.github.com/repos/{GITHUB_REPO}/releases/latest/../../other"
        )));
        assert!(!is_allowed_api_url(&format!("https://api.github.com/repos/{GITHUB_REPO}/releases/")));
        assert!(!is_allowed_api_url("https://evil.example/repos/h4mzaaa/sorta/releases/latest"));
        assert!(!is_allowed_api_url("file:///C:/Windows/win.ini"));
        assert!(!is_allowed_api_url(""));
        // A trailing-slash trick on the host is not the GitHub API either.
        assert!(!is_allowed_api_url(
            "https://api.github.com.evil.example/repos/h4mzaaa/sorta/releases/latest"
        ));
    }

    #[test]
    fn release_page_must_be_the_official_github_release_url() {
        let good = format!("https://github.com/{GITHUB_REPO}/releases/tag/v1.1.0");
        assert!(is_allowed_release_page(&good));
        assert!(is_allowed_release_page(&format!(
            "https://github.com/{GITHUB_REPO}/releases/tag/v1.2.3-rc.1"
        )));
        assert!(!is_allowed_release_page("http://github.com/h4mzaaa/sorta/releases/tag/v1.1.0"));
        assert!(!is_allowed_release_page("https://github.com/someone/else/releases/tag/v1.1.0"));
        assert!(!is_allowed_release_page("https://github.com/h4mzaaa/sorta/releases/download/v1.1.0/setup.exe"));
        assert!(!is_allowed_release_page(&format!("https://github.com/{GITHUB_REPO}/releases/")));
        assert!(!is_allowed_release_page("https://evil.example/h4mzaaa/sorta/releases/tag/v1.1.0"));
        assert!(!is_allowed_release_page(&format!(
            "https://github.com/{GITHUB_REPO}/releases/tag/../../../evil"
        )));
        assert!(!is_allowed_release_page("javascript:alert(1)"));
        assert!(!is_allowed_release_page(""));
    }

    #[test]
    fn repository_is_h4mzaaa_sorta_and_the_old_owner_is_refused() {
        assert_eq!(GITHUB_REPO, "h4mzaaa/sorta");
        assert_eq!(
            latest_release_url(),
            "https://api.github.com/repos/h4mzaaa/sorta/releases/latest"
        );
        assert!(is_allowed_api_url("https://api.github.com/repos/h4mzaaa/sorta/releases/latest"));
        assert!(is_allowed_release_page("https://github.com/h4mzaaa/sorta/releases/tag/v1.1.0"));
        // The old repository path (the previous owner name, without the
        // trailing "aa") is just another repository now: it must never be
        // contacted or opened. The path is assembled here so the old literal
        // does not appear anywhere in the project.
        let old_repo = concat!("h4mz", "a/", "sorta");
        assert!(!is_allowed_api_url(&format!(
            "https://api.github.com/repos/{old_repo}/releases/latest"
        )));
        assert!(!is_allowed_release_page(&format!(
            "https://github.com/{old_repo}/releases/tag/v1.1.0"
        )));
        assert!(!is_allowed_api_url(&format!(
            "https://api.github.com/repos/{old_repo}/releases/latest?per_page=1"
        )));
    }

    #[test]
    fn notes_are_trimmed_and_truncated_on_a_character_boundary() {
        assert_eq!(truncate_notes(None), "");
        assert_eq!(truncate_notes(Some("  hello \n")), "hello");
        let short = "a".repeat(MAX_NOTES_CHARS);
        assert_eq!(truncate_notes(Some(&short)), short);
        let long = "é".repeat(MAX_NOTES_CHARS + 50);
        let cut = truncate_notes(Some(&long));
        assert_eq!(cut.chars().count(), MAX_NOTES_CHARS);
        assert!(cut.ends_with('…'));
        assert!(cut.chars().all(|c| c == 'é' || c == '…'));
    }

    #[test]
    fn user_agent_names_the_product_and_version() {
        let ua = user_agent();
        assert!(ua.starts_with(&format!("{PRODUCT_NAME}/")));
        assert!(ua.ends_with(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn http_transport_refuses_foreign_urls_without_network() {
        let transport = HttpTransport::new();
        for url in [
            "http://api.github.com/repos/h4mzaaa/sorta/releases/latest",
            "https://example.com/releases/latest",
            "https://api.github.com/repos/someone/else/releases/latest",
            "not a url",
        ] {
            let err = transport
                .fetch_latest(url)
                .expect_err("a non-API URL must be refused before any request");
            assert!(err.contains("refusing to contact"), "unexpected error: {err}");
        }
    }
}
