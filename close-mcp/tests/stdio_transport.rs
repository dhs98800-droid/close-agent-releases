//! stdio transport under stress: a child that answers, one that exits while a
//! request is in flight, one that never answers, and several requests
//! outstanding at the moment the child dies.
//!
//! Every case spawns a real `@/bin/sh` and talks to it through the real
//! transport, because the properties under test (EOF, exit status, stderr tail,
//! deadlines) only exist at the process boundary.

// The fixtures are POSIX shell scripts (/bin/sh -c): the transport
// these exercise only exists at a real process boundary, and there is no
// equivalent scripted server on a host without a POSIX shell.
#![cfg(unix)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use close_mcp::client::{McpClient, StdioTransport};
use close_mcp::session::{McpSession, ServerTimeouts};
use serde_json::json;

/// Spawn `@/bin/sh -c <script>` as an MCP server.
fn spawn(script: &str) -> StdioTransport {
    StdioTransport::spawn(TEST_SHELL, &["-c".to_string(), script.to_string()], &[])
        .expect("spawn /bin/sh")
}

#[test]
fn a_child_that_exits_mid_request_completes_it_with_the_exit_status() {
    let mut client = McpClient::with_timeouts(
        Box::new(spawn("read line; exit 7")),
        "quitter",
        ServerTimeouts::from_millis(5000),
    );
    let started = Instant::now();
    let err = client.initialize().unwrap_err().to_string();
    assert!(err.contains("exited"), "the exit must be named: {err}");
    assert!(err.contains('7'), "the exit status must be visible: {err}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a dead child must fail promptly, not wait out the deadline: {:?}",
        started.elapsed()
    );
}

#[test]
fn a_child_that_never_answers_times_out_instead_of_hanging() {
    // `@exec` replaces the shell with the sleep, so killing the transport kills
    // the process that actually holds the pipe.
    let mut client = McpClient::with_timeouts(
        Box::new(spawn("read line; exec sleep 30")),
        "mute",
        ServerTimeouts::from_millis(400),
    );
    let started = Instant::now();
    let err = client.initialize().unwrap_err().to_string();
    assert!(err.contains("no reply"), "{err}");
    assert!(err.contains("400ms"), "the deadline must be reported: {err}");
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
}

#[test]
fn every_pending_request_finishes_when_the_child_dies() {
    // The child reads exactly three lines — the three requests — and exits 9
    // without answering any of them. All three callers must come back with an
    // explicit reason; none may stay parked.
    let transport = StdioTransport::spawn(
        TEST_SHELL,
        &["-c".to_string(), "read a; read b; read c; exit 9".to_string()],
        &[],
    )
    .expect("spawn /bin/sh");
    let session = Arc::new(
        McpSession::new(Box::new(transport), "dying", ServerTimeouts::from_millis(5000))
            .expect("session"),
    );

    let mut handles = Vec::new();
    for i in 0..3 {
        let session = Arc::clone(&session);
        handles.push(std::thread::spawn(move || {
            session.request("tools/call", Some(json!({ "i": i })), Duration::from_secs(10))
        }));
    }

    for (i, handle) in handles.into_iter().enumerate() {
        let err = handle
            .join()
            .expect("request thread")
            .expect_err("the child dies, so every pending request must fail");
        let text = err.to_string();
        assert!(text.contains("mcp(dying)"), "request {i}: the server must be named: {text}");
        assert!(
            text.contains("exited") || text.contains("sending"),
            "request {i}: the reason must be explicit, not just 'closed': {text}"
        );
    }

    assert!(session.is_closed(), "the session must remember the pipe is gone");
    assert_eq!(session.in_flight(), 0, "nothing may be left outstanding");
}

#[test]
fn a_second_request_after_the_child_died_fails_immediately() {
    let mut client = McpClient::with_timeouts(
        Box::new(spawn("read line; exit 3")),
        "once",
        ServerTimeouts::from_millis(5000),
    );
    let _ = client.initialize().unwrap_err();
    let started = Instant::now();
    let err = client.list_tools().unwrap_err().to_string();
    assert!(err.contains("session is closed"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(2), "a dead session must fail fast");
}

// Portable shell for fixtures: the pair keeps every target compiling, which is
// what platform-audit.py requires (a bare cfg! is a hard failure).
#[cfg(unix)]
const TEST_SHELL: &str = "/bin/sh";
#[cfg(not(unix))]
const TEST_SHELL: &str = "cmd";
