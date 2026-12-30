//! Batch 4 integration tests for the local named-pipe IPC (`sorta::ipc`).
//!
//! These tests create **real** Windows named pipes, each with a unique name
//! under `\\.\pipe\Sorta.Test.*` so they never collide with the agent's own
//! pipe (`\\.\pipe\Sorta.Agent.v1.s<session>.<sid>`). Each pipe is restricted
//! with the same per-user DACL `IpcServer::bind` builds.
//!
//! No user files, no `%APPDATA%` and no real UI process are involved: the
//! request handler is an in-test stub, so every reply here is simulated. Real
//! agent behaviour over the pipe (settings, rules, organizing) is exercised in
//! `tests/batch4_agent.rs` using temporary folders and fake system boundaries.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use interprocess::os::windows::named_pipe::{
    pipe_mode, PipeListener, PipeListenerOptions, PipeMode, PipeStream,
};
use interprocess::ConnectWaitMode;
use sorta::ipc::{
    self, ErrorCode, IpcServer, Request, Response, MAX_MESSAGE_BYTES, PROTOCOL_VERSION,
};
use widestring::U16CString;
use windows_sys::Win32::System::Pipes::{GetNamedPipeInfo, PeekNamedPipe};

type RawStream = PipeStream<pipe_mode::Bytes, pipe_mode::Bytes>;
type Handler = dyn Fn(Request) -> Response + Send + Sync + 'static;

static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

fn unique_pipe(tag: &str) -> String {
    format!(
        r"\\.\pipe\Sorta.Test.{tag}.{}.{}",
        std::process::id(),
        NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
    )
}

/// A bound, serving test pipe. The server stops when the value is dropped.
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
            .name(format!("test-ipc-{tag}"))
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

fn raw_connect(pipe: &str) -> RawStream {
    let name = U16CString::from_str(pipe).expect("pipe name");
    PipeStream::connect_by_path_with_wait_mode(
        name.as_ucstr(),
        ConnectWaitMode::Timeout(Duration::from_secs(3)),
    )
    .expect("connect to the test pipe")
}

/// Outbound buffer size of `stream`'s pipe, as reported by the kernel.
fn out_buffer_size(stream: &RawStream) -> u32 {
    let mut out_size = 0u32;
    // SAFETY: `stream` owns a live pipe handle; the other output pointers are
    // optional (null) and `out_size` is a valid local that outlives the call.
    let ok = unsafe {
        GetNamedPipeInfo(
            std::os::windows::io::AsRawHandle::as_raw_handle(stream),
            std::ptr::null_mut(),
            &mut out_size,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert!(ok != 0 && out_size > 0, "GetNamedPipeInfo must report the pipe buffer size");
    out_size
}

/// True while the peer has not closed its end of the pipe.
///
/// `interprocess` runs pipes in `PIPE_NOWAIT` mode, where a nonblocking read
/// with no data returns `Ok(0)` — the same value it uses for a closed pipe —
/// so the raw test client asks the kernel directly, the same way `src/ipc.rs`
/// does.
fn peer_connected(stream: &RawStream) -> bool {
    let mut available = 0u32;
    // SAFETY: `stream` owns a live pipe handle; null output pointers are
    // optional and `available` is a valid local that outlives the call.
    let ok = unsafe {
        PeekNamedPipe(
            std::os::windows::io::AsRawHandle::as_raw_handle(stream),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut available,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    // ERROR_BROKEN_PIPE (109) / ERROR_PIPE_NOT_CONNECTED (233): peer is gone.
    !matches!(err.raw_os_error(), Some(109) | Some(233))
}

/// Write all of `data`, polling a nonblocking stream until `deadline`.
///
/// Writes are capped at the pipe's outbound buffer size: in `PIPE_NOWAIT`
/// mode a write larger than the free buffer space reports zero bytes written
/// instead of a partial write, so a big single write would never make
/// progress. No flush follows either: the bytes are visible to the reader as
/// soon as `write` accepts them, while `FlushFileBuffers` (what
/// `interprocess`'s `flush` calls) blocks until the peer has read everything —
/// which never happens for a request the server rejects early (for example an
/// oversized one) or a pipe nobody accepts.
fn write_all_bounded(stream: &mut RawStream, mut data: &[u8], deadline: Instant) {
    stream.set_nonblocking(true).expect("nonblocking mode");
    let limit = out_buffer_size(stream) as usize;
    let total = data.len();
    while !data.is_empty() {
        let take = data.len().min(limit);
        match stream.write(&data[..take]) {
            // The pipe buffer is full: wait for the server to drain it.
            Ok(0) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out writing to the pipe: {} of {total} bytes written",
                    total - data.len()
                );
                thread::sleep(Duration::from_millis(1));
            }
            Ok(n) => data = &data[n..],
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "timed out writing to the pipe: {} of {total} bytes written",
                    total - data.len()
                );
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => panic!("write to the pipe failed: {err}"),
        }
    }
}

/// Read one newline-terminated reply line (without the line ending) from a
/// nonblocking stream until `deadline`. Extra buffered bytes after the first
/// newline stay unread; tests that pipeline requests call this again.
fn read_line_bounded(stream: &mut RawStream, deadline: Instant) -> String {
    stream.set_nonblocking(true).expect("nonblocking mode");
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) if !peer_connected(stream) => panic!(
                "the server closed the connection before a full line arrived; got {:?}",
                String::from_utf8_lossy(&buf)
            ),
            // No data yet in PIPE_NOWAIT mode (or bytes that will be picked
            // up by the next iteration).
            Ok(0) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for a reply line; got {:?}",
                    String::from_utf8_lossy(&buf)
                );
                thread::sleep(Duration::from_millis(1));
            }
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    buf.truncate(pos);
                    if buf.last() == Some(&b'\r') {
                        buf.pop();
                    }
                    return String::from_utf8(buf).expect("the reply line is UTF-8");
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for a reply line; got {:?}",
                    String::from_utf8_lossy(&buf)
                );
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => panic!("read from the pipe failed: {err}"),
        }
    }
}

/// Wait until the server closes the connection without sending more bytes.
fn expect_closed(stream: &mut RawStream, deadline: Instant) {
    stream.set_nonblocking(true).expect("nonblocking mode");
    let mut chunk = [0u8; 128];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) if !peer_connected(stream) => return,
            // Connected with nothing (more) to read yet.
            Ok(0) => {
                assert!(
                    Instant::now() < deadline,
                    "the server did not close the connection"
                );
                thread::sleep(Duration::from_millis(1));
            }
            Ok(n) => panic!(
                "unexpected extra bytes after the reply: {:?}",
                String::from_utf8_lossy(&chunk[..n])
            ),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "the server did not close the connection"
                );
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::NotConnected
                ) =>
            {
                return;
            }
            Err(err) => panic!("read failed while waiting for the server to close: {err}"),
        }
    }
}

fn ping_stub() -> Response {
    Response::Pong {
        protocol_version: PROTOCOL_VERSION,
        version: "stub-version".to_string(),
    }
}

#[test]
fn real_pipe_round_trips_requests_and_survives_handler_errors() {
    let server = Server::start("roundtrip", |request| match request {
        Request::Ping => ping_stub(),
        _ => Response::Error {
            code: ErrorCode::Internal,
            message: "stub handler".to_string(),
        },
    });

    let reply = ipc::request(&server.pipe, &Request::Ping).expect("ping over the real pipe");
    assert!(
        matches!(
            reply,
            Response::Pong { protocol_version, ref version }
                if protocol_version == PROTOCOL_VERSION && version == "stub-version"
        ),
        "unexpected reply: {reply:?}"
    );

    let reply =
        ipc::request_with_timeout(&server.pipe, &Request::GetSnapshot, Duration::from_secs(5))
            .expect("second request on a new connection");
    assert!(
        matches!(
            reply,
            Response::Error {
                code: ErrorCode::Internal,
                ..
            }
        ),
        "unexpected reply: {reply:?}"
    );

    // The server keeps accepting new connections after an error response.
    let reply = ipc::request(&server.pipe, &Request::Ping).expect("ping again");
    assert!(matches!(reply, Response::Pong { .. }), "unexpected reply: {reply:?}");
}

#[test]
fn one_connection_can_carry_several_requests_in_order() {
    let server = Server::start("pipeline", |request| match request {
        Request::Ping => ping_stub(),
        _ => Response::Error {
            code: ErrorCode::BadRequest,
            message: "unexpected request".to_string(),
        },
    });
    let mut stream = raw_connect(&server.pipe);
    let deadline = Instant::now() + Duration::from_secs(5);
    // Two requests in one write: LF terminated, then CRLF terminated.
    write_all_bounded(
        &mut stream,
        b"{\"cmd\":\"ping\"}\n{\"cmd\":\"ping\"}\r\n",
        deadline,
    );
    let first = read_line_bounded(&mut stream, deadline);
    let second = read_line_bounded(&mut stream, deadline);
    for line in [first, second] {
        let reply: Response = serde_json::from_str(&line).expect("reply parses as a Response");
        assert!(
            matches!(reply, Response::Pong { ref version, .. } if version == "stub-version"),
            "unexpected reply line: {line}"
        );
    }
    drop(stream);

    // The server is still healthy after the pipelined connection closes.
    let reply = ipc::request(&server.pipe, &Request::Ping).expect("ping after pipeline");
    assert!(matches!(reply, Response::Pong { .. }), "unexpected reply: {reply:?}");
}

#[test]
fn malformed_json_gets_a_bad_request_reply_and_closes_only_that_connection() {
    let server = Server::start("malformed", |request| match request {
        Request::Ping => ping_stub(),
        _ => Response::Error {
            code: ErrorCode::Internal,
            message: "unexpected request".to_string(),
        },
    });
    let mut stream = raw_connect(&server.pipe);
    let deadline = Instant::now() + Duration::from_secs(5);
    write_all_bounded(&mut stream, b"this is not json\n", deadline);
    let line = read_line_bounded(&mut stream, deadline);
    let reply: Response = serde_json::from_str(&line).expect("error reply parses");
    match reply {
        Response::Error { code, message } => {
            assert_eq!(code, ErrorCode::BadRequest);
            assert!(
                message.contains("invalid request"),
                "unexpected error message: {message}"
            );
        }
        other => panic!("expected a bad request error, got {other:?}"),
    }
    expect_closed(&mut stream, deadline);
    drop(stream);

    // A new client is served normally.
    let reply = ipc::request(&server.pipe, &Request::Ping).expect("server survives a bad client");
    assert!(matches!(reply, Response::Pong { .. }), "unexpected reply: {reply:?}");
}

#[test]
fn oversized_request_is_answered_with_bad_request_and_closes_the_connection() {
    let server = Server::start("oversized", |request| match request {
        Request::Ping => ping_stub(),
        _ => Response::Error {
            code: ErrorCode::Internal,
            message: "unexpected request".to_string(),
        },
    });
    let mut stream = raw_connect(&server.pipe);
    let deadline = Instant::now() + Duration::from_secs(15);
    // No newline anywhere: one unterminated message over the 1 MiB limit.
    let payload = vec![b'x'; MAX_MESSAGE_BYTES + 16];
    write_all_bounded(&mut stream, &payload, deadline);
    let line = read_line_bounded(&mut stream, deadline);
    let reply: Response = serde_json::from_str(&line).expect("error reply parses");
    match reply {
        Response::Error { code, message } => {
            assert_eq!(code, ErrorCode::BadRequest);
            assert!(
                message.contains("message limit"),
                "unexpected error message: {message}"
            );
        }
        other => panic!("expected a bad request error, got {other:?}"),
    }
    expect_closed(&mut stream, deadline);
    drop(stream);

    let reply =
        ipc::request(&server.pipe, &Request::Ping).expect("server keeps serving after oversize");
    assert!(matches!(reply, Response::Pong { .. }), "unexpected reply: {reply:?}");
}

#[test]
fn client_gives_up_on_a_pipe_that_never_accepts() {
    // A real listener that is never asked to accept: connections wait in the
    // kernel until the client's own deadline expires.
    let pipe = unique_pipe("noaccept");
    let name = U16CString::from_str(&pipe).expect("pipe name");
    let _listener: PipeListener<pipe_mode::Bytes, pipe_mode::Bytes> = PipeListenerOptions::new()
        .path(name.as_ucstr())
        .mode(PipeMode::Bytes)
        .create_duplex::<pipe_mode::Bytes>()
        .expect("create a listener without accepting");

    let started = Instant::now();
    let err = ipc::request_with_timeout(&pipe, &Request::Ping, Duration::from_millis(300))
        .expect_err("a pipe nobody accepts must not produce a reply");
    let elapsed = started.elapsed();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::TimedOut,
        "unexpected error: {err}"
    );
    assert!(
        elapsed >= Duration::from_millis(200),
        "gave up before the timeout: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the request was not bounded by its timeout: {elapsed:?}"
    );
}

#[test]
fn client_reports_a_missing_agent_without_hanging() {
    let pipe = unique_pipe("missing");
    let started = Instant::now();
    let err = ipc::request_with_timeout(&pipe, &Request::Ping, Duration::from_millis(500))
        .expect_err("no pipe with this name exists");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "the missing pipe was not reported promptly: {elapsed:?}"
    );
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::TimedOut
        ),
        "unexpected error kind: {err:?}"
    );
}

#[test]
fn pipe_names_are_per_user_and_bad_descriptors_are_refused() {
    let name = ipc::agent_pipe_name().expect("current user SID and session id are available");
    assert!(
        name.starts_with(r"\\.\pipe\Sorta.Agent.v1.s"),
        "unexpected pipe name: {name}"
    );
    let (prefix, sid) = name
        .rsplit_once('.')
        .expect("the pipe name ends with the user SID");
    assert!(
        prefix.ends_with(|c: char| c.is_ascii_digit()),
        "the session id is missing: {name}"
    );
    assert!(sid.starts_with("S-1-"), "unexpected SID suffix: {sid}");
    assert_eq!(
        name,
        ipc::agent_pipe_name().expect("stable pipe name"),
        "the pipe name must be deterministic for this process"
    );
    assert_eq!(
        ipc::pipe_sddl(sid),
        format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)"),
        "the DACL must grant the current user and SYSTEM only"
    );

    let bad = unique_pipe("badsddl");
    assert!(
        IpcServer::bind_with_sddl(&bad, "this is not a security descriptor").is_err(),
        "an unreadable SDDL descriptor must fail closed"
    );
    assert!(
        IpcServer::bind_with_sddl(&bad, "D:P(A;;GA;;;SY)\0trailing").is_err(),
        "an interior NUL in the SDDL must be refused"
    );
    // A trailing NUL is just the C-string terminator; it must not create a
    // second, weaker descriptor and is accepted as the same SDDL.
    let terminating = unique_pipe("sddlterm");
    assert!(
        IpcServer::bind_with_sddl(&terminating, "D:P(A;;GA;;;SY)\0").is_ok(),
        "a trailing NUL is the terminator of the SDDL, not an extra rule"
    );
    assert!(
        IpcServer::bind("bad\0name").is_err(),
        "a NUL in the pipe name must be refused"
    );
}
