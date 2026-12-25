//! v3.1.2 follow-up — `close close --status` reports a server error honestly.
//!
//! Runs the real binary against a stub HTTP server (the same runtime.json
//! contract the app serves). On the af18663 baseline an HTTP 500 from
//! /api/close/state was parsed as JSON without checking the status, fell into
//! the "no item yet" branch and exited 0.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn start_stub(state_status: u16, state_body: &'static str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // macOS lets an accepted socket inherit O_NONBLOCK from
                    // the listening socket: a read before the client's bytes
                    // arrived failed with WouldBlock, the empty request parsed
                    // as "/", and the stub answered 404. Clear the flag on the
                    // accepted stream and keep a bounded read deadline so a
                    // silent client cannot hang the stub thread.
                    stream
                        .set_nonblocking(false)
                        .expect("accepted stub stream must be blocking");
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .ok();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    loop {
                        match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(ref e)
                                if (e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut
                                    || e.kind() == std::io::ErrorKind::Interrupted)
                                    && std::time::Instant::now() < deadline =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf);
                    let first = text.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let (code, body): (u16, String) = if path == "/api/state" {
                        (200, "{\"ok\":true}".to_string())
                    } else if path == "/api/close/session" {
                        (200, "{\"ok\":true,\"session_id\":\"s-fake\"}".to_string())
                    } else if path.starts_with("/api/close/state") {
                        (state_status, state_body.to_string())
                    } else {
                        (404, "{\"ok\":false}".to_string())
                    };
                    let reason = if code == 200 { "OK" } else { "Internal Server Error" };
                    let resp = format!(
                        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    port
}

fn run_status(state_status: u16, state_body: &'static str) -> (i32, String, String) {
    let port = start_stub(state_status, state_body);
    let dir = std::env::temp_dir().join(format!(
        "close_cli_status_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("runtime.json"),
        format!("{{\"port\":{port},\"token\":\"t\"}}"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_close"))
        .args(["close", "--status"])
        .env("CLOSE_CODE_DATA_DIR", &dir)
        .env("CLOSE_CODE_HOME", &dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn close");
    let _ = std::fs::remove_dir_all(&dir);
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn close_status_reports_a_server_error_instead_of_no_item_yet() {
    let (code, stdout, stderr) = run_status(
        500,
        "{\"ok\":false,\"error\":\"db_error\",\"message\":\"failed to read the item\"}",
    );
    assert_ne!(code, 0, "a 500 must not exit 0; stdout={stdout} stderr={stderr}");
    assert!(
        !stdout.contains("no item yet"),
        "a failed read must not be reported as an empty Close conversation: {stdout}"
    );
    assert!(
        stderr.contains("failed to read the item") || stderr.contains("HTTP 500"),
        "the error must name what happened: {stderr}"
    );
}

#[test]
fn close_status_prints_the_item_on_success() {
    let (code, stdout, stderr) = run_status(
        200,
        "{\"ok\":true,\"close\":true,\"item\":{\"id\":\"i1\",\"title\":\"Ship\",\"goal\":\"ship the page\",\"status\":\"in_progress\",\"brief\":\"brief text\",\"tasks\":[{\"session_id\":\"s1\",\"title\":\"write hero\",\"status\":\"running\",\"result\":\"\"}]}}",
    );
    assert_eq!(code, 0, "success must exit 0: {stderr}");
    assert!(stdout.contains("ship the page"), "goal missing: {stdout}");
    assert!(stdout.contains("write hero"), "task missing: {stdout}");
    assert!(stdout.contains("brief text"), "brief missing: {stdout}");
}
