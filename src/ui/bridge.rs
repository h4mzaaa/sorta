//! Pure request bridge between the Tauri command layer and the running agent.
//!
//! The UI process never reads or writes user files, `config.toml`,
//! `state.toml` or `journal.jsonl`. Every request is serialized as an
//! [`ipc::Request`] and sent to the agent over the user-restricted named pipe;
//! the agent validates and executes it and answers with [`ipc::Response`].
//!
//! Kept free of Tauri types so it can be unit-tested against a real pipe
//! without starting a webview.

use std::io;
use std::time::Duration;

use serde::Serialize;

use crate::ipc::{self, Request, Response};

/// Deadline for one UI -> agent round trip. Snapshots, previews and cleanup
/// runs finish well within this; a hung agent surfaces as a calm "agent
/// unavailable" state instead of freezing the window forever.
pub const UI_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Error returned to the webview when a request never reached the agent or no
/// readable reply came back.
///
/// Errors *reported by the agent* are ordinary [`Response::Error`] replies and
/// are returned as `Ok`; only transport-level failures use this type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UiError {
    /// `agent_unavailable` (no agent, timeout, closed pipe), `transport`
    /// (unreadable reply or other I/O failure) or `internal` (task failed).
    pub code: String,
    /// Human-readable detail (English; the UI shows it after a localized
    /// prefix and inside an LTR isolate).
    pub message: String,
}

impl UiError {
    /// Build an error with a machine-readable `code` and a readable `message`.
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }

    /// Classify a pipe I/O failure for the webview.
    fn from_io(err: &io::Error) -> Self {
        let code = match err.kind() {
            // No agent pipe, no free pipe instance, a timeout or an agent that
            // hung up: from the user's point of view the agent is unreachable.
            io::ErrorKind::NotFound
            | io::ErrorKind::TimedOut
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => "agent_unavailable",
            _ => "transport",
        };
        Self::new(code, err.to_string())
    }
}

/// Send `request` to the agent listening on `pipe_name` and return its reply.
///
/// Transport failures become [`UiError`]; an agent-side [`Response::Error`] is
/// returned as `Ok` so the caller can inspect its error code.
pub fn call(pipe_name: &str, request: &Request) -> Result<Response, UiError> {
    match ipc::request_with_timeout(pipe_name, request, UI_REQUEST_TIMEOUT) {
        Ok(response) => Ok(response),
        Err(err) => Err(UiError::from_io(&err)),
    }
}

/// Resolve this user's agent pipe and send `request` to it.
pub fn call_agent(request: &Request) -> Result<Response, UiError> {
    let pipe_name = ipc::agent_pipe_name().map_err(|err| {
        UiError::new(
            "transport",
            format!("could not determine the agent pipe name: {err}"),
        )
    })?;
    call(&pipe_name, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_are_classified_for_the_webview() {
        let missing = io::Error::new(io::ErrorKind::NotFound, "no pipe");
        assert_eq!(UiError::from_io(&missing).code, "agent_unavailable");
        let timeout = io::Error::new(io::ErrorKind::TimedOut, "slow");
        assert_eq!(UiError::from_io(&timeout).code, "agent_unavailable");
        let garbage = io::Error::new(io::ErrorKind::InvalidData, "bad json");
        assert_eq!(UiError::from_io(&garbage).code, "transport");
        assert_eq!(UiError::from_io(&garbage).message, "bad json");
    }

    #[test]
    fn missing_pipe_is_reported_as_agent_unavailable() {
        let pipe = format!(
            r"\\.\pipe\Sorta.Test.BridgeMissing.{}.{}",
            std::process::id(),
            crate::config::next_rule_id()
        );
        let err = call(&pipe, &Request::Ping).expect_err("no server is listening on this pipe");
        assert_eq!(err.code, "agent_unavailable");
        assert!(!err.message.is_empty());
    }

    #[test]
    fn ui_error_serializes_with_code_and_message() {
        let text = serde_json::to_string(&UiError::new("agent_unavailable", "pipe missing"))
            .unwrap_or_default();
        assert_eq!(text, r#"{"code":"agent_unavailable","message":"pipe missing"}"#);
    }
}
