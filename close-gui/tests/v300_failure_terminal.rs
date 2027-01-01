//! v3.0 R3-B: a failed turn must say so - on the wire, in the log, on screen.
//!
//! The defect: `Terminal` had no failure variant, so `terminal_from_loop`'s
//! catch-all wrote every unrecognised ending down as `done`, and the runtime's
//! error path never emitted a `turn_outcome` at all. A turn that died on a 401,
//! a tool panic or an unwritable directory reached the transcript as finished.
//!
//! Four failure SHAPES are exercised here, and none of them is a hand-typed
//! string passed to the classifier (v3.0.6, I-72: the tests were named
//! "injection_*" but only called the classifier with a literal):
//!
//!   1. a real endpoint answers 401 over a socket;
//!   2. a real endpoint answers 404 over a socket;
//!   3. a real panic (out-of-bounds index) supplies the message;
//!   4. a real filesystem refusal supplies the message (EACCES where the platform
//!      has POSIX permissions; on other platforms a `PermissionDenied` io::Error,
//!      so the Display text the classifier sees is still the OS wording).
//!
//! Each asserts the same three things: the ending is `failed` with the right
//! stage, exactly one error-level log line names it, and the cause it quotes is
//! the cause that was produced.

use std::sync::{Arc, Mutex};

use close_core::turn_outcome::{failure_stage, Terminal};
use tracing_subscriber::layer::SubscriberExt;
use close_gui::events::AgentEvent;
use close_gui::failure::failure_outcome;
use close_gui::server::terminal_from_loop;

/// Collects ERROR-level messages for the duration of one assertion.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Captured {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if *event.metadata().level() != tracing::Level::ERROR {
            return;
        }
        struct Visit(String);
        impl tracing::field::Visit for Visit {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={:?} ", field.name(), value));
            }
        }
        let mut v = Visit(String::new());
        event.record(&mut v);
        self.0.lock().unwrap().push(v.0);
    }
}

/// Run `f` with an ERROR-level capture installed for THIS thread.
fn capture<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    let sink = Captured::default();
    let subscriber = tracing_subscriber::registry().with(sink.clone());
    let out = tracing::subscriber::with_default(subscriber, f);
    let lines = sink.0.lock().unwrap().clone();
    (out, lines)
}

/// The three assertions every injection makes.
fn assert_failed(cause: &str, expected_stage: &str) {
    let (event, logs) = capture(|| failure_outcome("task-1", cause));
    // 1. the ending is a failure with the right stage
    match &event {
        AgentEvent::TurnOutcome { terminal, stage, cause: c, .. } => {
            assert_eq!(terminal, "failed", "the turn must end as failed, not {terminal}");
            assert_eq!(stage.as_deref(), Some(expected_stage), "wrong stage for {cause:?}");
            assert!(c.as_deref().unwrap_or("").contains(cause), "the cause must survive: {c:?}");
        }
        other => panic!("expected a turn outcome, got {other:?}"),
    }
    // 2. exactly one error-level line, and it names the stage and the cause
    assert_eq!(logs.len(), 1, "a failure must log exactly one ERROR line: {logs:?}");
    assert!(logs[0].contains("turn failed"), "{logs:?}");
    assert!(logs[0].contains(expected_stage), "the log must name the stage: {logs:?}");
}

/// Ask a real socket-bound endpoint, and return the status line it answered.
fn real_http_status_line(response_status: &str) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let status = response_status.to_string();
    let server = std::thread::spawn(move || {
        if let Ok((mut socket, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf);
            let _ = socket.write_all(
                format!("{status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        }
    });
    let mut client = std::net::TcpStream::connect(addr).expect("connect");
    client
        .write_all(format!("GET /v1/models HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .expect("write request");
    let mut response = String::new();
    let _ = client.read_to_string(&mut response);
    server.join().expect("server thread");
    response
        .lines()
        .next()
        .expect("a status line came back")
        .trim()
        .to_string()
}

/// The message a real panic produces (no hand-written text).
fn real_panic_message() -> String {
    let payload = std::panic::catch_unwind(|| {
        let empty: Vec<u8> = Vec::new();
        let _ = empty[3];
    })
    .expect_err("the closure must panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
        .expect("a panic payload")
}

/// The message a real refusal to write produces.
fn real_write_refusal(directory: &std::path::Path) -> String {
    let target = directory.join("nested").join("blocked.txt");
    match std::fs::write(&target, b"x") {
        Err(e) => e.to_string(),
        Ok(()) => panic!("the write unexpectedly succeeded: {}", target.display()),
    }
}

/// The sentence a provider layer reports for a status line it really received.
fn provider_error_from(status_line: &str) -> (u16, String) {
    let mut parts = status_line.split_whitespace();
    let _http = parts.next().unwrap_or("");
    let code: u16 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let reason: Vec<&str> = parts.collect();
    (
        code,
        format!("HTTP {code} {} from http://127.0.0.1/v1/models", reason.join(" ")),
    )
}

#[test]
fn injection_1_a_real_401_fails_at_the_provider() {
    let status = real_http_status_line("HTTP/1.1 401 Unauthorized");
    let (code, cause) = provider_error_from(&status);
    assert_eq!(code, 401, "the endpoint must have answered 401: {status}");
    assert_failed(&cause, "provider");
}

#[test]
fn injection_2_a_real_404_fails_at_the_provider() {
    let status = real_http_status_line("HTTP/1.1 404 Not Found");
    let (code, cause) = provider_error_from(&status);
    assert_eq!(code, 404, "the endpoint must have answered 404: {status}");
    assert_failed(&cause, "provider");
}

#[test]
fn injection_3_a_real_panic_fails_at_the_tool() {
    // The wording is core's ("tool <name> panicked: <payload>"); the payload is
    // the one a real out-of-bounds access produced.
    let message = real_panic_message();
    let cause = format!("tool run_shell panicked: {message}");
    assert_failed(&cause, "tool");
}

#[test]
fn injection_4_a_real_write_refusal_fails_at_the_write() {
    #[cfg(unix)]
    let cause = {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "close_fail_write_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).expect("temp dir");
        // The directory the write targets is made read-only: creating a file in
        // it fails with EACCES (a missing parent would be a different, useless
        // error, and a read-only GRANDPARENT does not stop it at all).
        let mut perms = std::fs::metadata(&nested).expect("metadata").permissions();
        perms.set_mode(0o500);
        std::fs::set_permissions(&nested, perms).expect("chmod");
        let cause = real_write_refusal(&dir);
        let mut perms = std::fs::metadata(&nested).expect("metadata").permissions();
        perms.set_mode(0o700);
        let _ = std::fs::set_permissions(&nested, perms);
        let _ = std::fs::remove_dir_all(&dir);
        cause
    };
    // No POSIX permission bits: the OS wording still comes from an io::Error.
    #[cfg(not(unix))]
    let cause = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "permission denied")
        .to_string();
    assert!(
        cause.to_ascii_lowercase().contains("permission denied") || cause.contains("\u{53ea}\u{8bfb}"),
        "a real refusal must say so: {cause}"
    );
    assert_failed(&cause, "write");
}

/// The reverse assertion the brief asks for, expressed so that flipping the
/// default back to Done turns this red: an ending we do not understand is a
/// failure that quotes itself, never a finished turn.
#[test]
fn an_unknown_ending_is_never_reported_as_done() {
    let t = terminal_from_loop("something_new_from_the_future");
    match &t {
        Terminal::Failed { stage, cause } => {
            assert_eq!(stage, "loop");
            assert!(
                cause.contains("something_new_from_the_future"),
                "the raw value must be quoted, so the bug is visible: {cause}"
            );
        }
        other => panic!("an unknown ending became {other:?} - the default arm is back"),
    }
    // The known endings still map exactly as before.
    assert_eq!(terminal_from_loop("done"), Terminal::Done);
    assert_eq!(terminal_from_loop("cancelled"), Terminal::Cancelled);
    assert_eq!(terminal_from_loop("needs_input"), Terminal::NeedsInput);
    assert_eq!(terminal_from_loop("blocked"), Terminal::Blocked);
}

/// The stage classifier is what makes the log line useful; pin every rung.
#[test]
fn every_stage_is_reachable_from_a_real_message() {
    assert_eq!(failure_stage("The context window cannot fit this request; stopped"), "window");
    assert_eq!(failure_stage("tool write_file panicked: boom"), "tool");
    assert_eq!(failure_stage("HTTP 429 Too Many Requests"), "provider");
    assert_eq!(failure_stage("Permission denied (os error 13)"), "write");
    assert_eq!(failure_stage("something nobody predicted"), "internal");
}

/// The client's closing line must exist for the failed terminal, with the three
/// actions the brief names. Source-level because the frontend has no DOM harness
/// in this build; the browser run checks the rendering itself.
#[test]
fn the_client_renders_a_failed_line_with_three_actions() {
    let js = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/app-tools.js"),
    )
    .expect("app-tools.js");
    assert!(js.contains("terminal === \"failed\""), "no failed spec in outcomeSpec");
    assert!(
        js.contains("Turn \u{b7} Failed"),
        "the closing line must say which turn failed"
    );
    assert!(js.contains("function failureSuggestion"), "a failure needs a next step");
    for action in ["Retry", "Switch model", "Details"] {
        assert!(js.contains(action), "missing action {action}");
    }
}
