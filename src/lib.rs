//! Sorta library: modules shared by the main binary and the test suite.
//!
//! * Batch 1 - configuration/state model ([`config`]), localization
//!   ([`i18n`]) and the local panic log ([`logging`]).
//! * Batch 2 - safety policy ([`safety`]), the write-ahead operation journal
//!   ([`journal`]) and the file-operation engine ([`engine`]), plus the
//!   read-only, fail-closed Recycle Bin capability check ([`recycle`]) the
//!   engine runs before anything is sent to the Recycle Bin.
//! * Batch 3 - the debounced folder watcher with loop guard and lost-event
//!   rescan ([`watcher`]), the opt-in weekly cleaner with preview,
//!   confirmation and the same Recycle Bin pre-check ([`cleaner`]), and the
//!   opt-in background update check against the GitHub Releases API
//!   ([`updater`]).
//! * Batch 4 - the agent ([`agent`]): the single process that touches user
//!   files and writes settings, with the background worker (recovery, watcher
//!   sync, cleanup schedule, opt-in update check), single-instance mutexes and
//!   the pure-Rust tray message loop ([`tray`]); and the user-restricted
//!   local named-pipe protocol the UI process uses to talk to it ([`ipc`]).
//! * Batch 5 - the Tauri 2 UI process ([`ui`]): the thin command layer that
//!   forwards the approved plain HTML/CSS/JS interface in `ui/` to the agent
//!   over IPC. It never lives in the agent, so the agent stays pure Rust with
//!   no WebView.
//! * Batch 6 - the local profile ([`profile`]) and build-time notices
//!   ([`notices`]) shown in About, plus packaging and documentation.

pub mod agent;
pub mod cleaner;
pub mod config;
pub mod engine;
pub mod i18n;
pub mod ipc;
pub mod journal;
pub mod logging;
pub mod notices;
pub mod profile;
pub mod recycle;
pub mod safety;
pub mod tray;
pub mod ui;
pub mod updater;
pub mod watcher;
