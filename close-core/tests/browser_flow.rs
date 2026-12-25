//! v1.0.117 (M2) — real-browser acceptance for the accessibility workflow.
//!
//! This drives the ACTUAL headless Chrome through the `browser` tool against a
//! real HTTP server; nothing here is mocked. The fixture page lives in
//! `tests/fixtures/login.html` and the port is ephemeral, so the test is
//! independent of this machine's layout and of whatever else is running.
//!
//! Skips (does not fail) when no Chromium-family browser is installed — the
//! same convention the existing browser smoke test uses.

use std::io::{Read, Write};
use std::net::TcpListener;

use close_core::tool::{Tool, ToolArgs};
use close_core::tools::browser::BrowserTool;

/// Resolve a fixture relative to the crate, never by an absolute path.
fn fixture(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("fixture {}: {e}", p.display()))
}

/// Minimal one-request-per-connection HTTP server on an ephemeral port.
struct FixtureServer {
    base: String,
}

impl FixtureServer {
    fn start(html: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let (status, ctype, body) = if path.starts_with("/missing") {
                    ("404 Not Found", "text/plain; charset=utf-8", "missing".to_string())
                } else if path.starts_with("/login") || path == "/" {
                    ("200 OK", "text/html; charset=utf-8", html.clone())
                } else {
                    ("404 Not Found", "text/plain; charset=utf-8", "not found".to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        Self { base: format!("http://127.0.0.1:{port}") }
    }
}

/// Pull the ref for a given (role, accessible name) line out of a snapshot.
fn ref_for(snapshot: &str, role: &str, name: &str) -> String {
    let needle = format!("{role} \"{name}\"");
    for line in snapshot.lines() {
        if line.contains(&needle) {
            if let Some((_, tail)) = line.rsplit_once("ref=") {
                return tail.trim_end_matches(']').trim().to_string();
            }
        }
    }
    panic!("no {role} named {name:?} in snapshot:\n{snapshot}");
}

#[test]
fn login_flow_with_refs_console_and_network() {
    let tool = BrowserTool;
    let server = FixtureServer::start(fixture("login.html"));
    let url = format!("{}/login.html", server.base);
    let run = |args: serde_json::Value| tool.run(ToolArgs::from(args));

    let nav = match run(serde_json::json!({"action": "navigate", "url": url})) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("browser unavailable, skipping: {e}");
            return;
        }
    };
    assert!(nav.contains("Welcome back"), "navigate must return page text: {nav}");

    // ---- the other three wait_for modes ---------------------------------
    for probe in [
        serde_json::json!({"action": "wait_for", "mode": "selector", "selector": "#go", "timeout_ms": 5000}),
        serde_json::json!({"action": "wait_for", "mode": "url", "url": "login.html", "timeout_ms": 5000}),
        serde_json::json!({"action": "wait_for", "mode": "network_idle", "timeout_ms": 5000}),
    ] {
        let out = run(probe.clone()).unwrap_or_else(|e| panic!("wait_for {probe}: {e}"));
        println!("--- {probe} ---\n{out}");
        assert!(out.contains("matched"), "{probe} -> {out}");
    }

    // ---- snapshot → refs -------------------------------------------------
    let snap = run(serde_json::json!({"action": "snapshot"})).expect("snapshot");
    println!("--- snapshot ---\n{snap}");
    let user_ref = ref_for(&snap, "textbox", "Username");
    let pass_ref = ref_for(&snap, "textbox", "Password");
    let go_ref = ref_for(&snap, "button", "Sign in");
    assert!(user_ref.contains('@'), "ref must embed its snapshot: {user_ref}");

    // ---- click / type by ref --------------------------------------------
    let clicked = run(serde_json::json!({"action": "click", "ref": user_ref})).expect("click username");
    println!("--- click ---\n{clicked}");
    assert!(clicked.contains("Username"), "click must name its target: {clicked}");
    let typed = run(serde_json::json!({"action": "type", "ref": user_ref, "text": "ada"}))
        .expect("type username");
    println!("--- type ---\n{typed}");
    assert!(typed.contains("\"ada\""), "the field must hold the typed text: {typed}");
    run(serde_json::json!({"action": "click", "ref": pass_ref})).expect("click password");
    run(serde_json::json!({"action": "type", "ref": pass_ref, "text": "s3cret"}))
        .expect("type password");

    run(serde_json::json!({"action": "click", "ref": go_ref})).expect("click submit");

    // ---- wait_for --------------------------------------------------------
    let waited = run(serde_json::json!({
        "action": "wait_for", "mode": "text", "text": "Welcome, ada", "timeout_ms": 5000
    }))
    .expect("wait_for text");
    println!("--- wait_for ---\n{waited}");
    assert!(waited.contains("matched"), "{waited}");

    // ---- console ---------------------------------------------------------
    let console = run(serde_json::json!({"action": "console", "level": "error"})).expect("console");
    println!("--- console ---\n{console}");
    assert!(
        console.contains("probe: console capture works"),
        "console.error must be captured: {console}"
    );

    // ---- network ---------------------------------------------------------
    let network = run(serde_json::json!({"action": "network", "filter": "/missing"}))
        .expect("network");
    println!("--- network ---\n{network}");
    assert!(network.contains("/missing"), "the 404 URL must be listed: {network}");
    assert!(network.contains("404"), "the 404 status must be listed: {network}");

    // ---- stale ref is an ERROR, never a silent click ---------------------
    let snap2 = run(serde_json::json!({"action": "snapshot"})).expect("second snapshot");
    assert_ne!(snap, snap2, "a new snapshot must get a new generation");
    let err = run(serde_json::json!({"action": "click", "ref": user_ref}))
        .expect_err("a ref from the previous snapshot must be refused")
        .to_string();
    println!("--- stale ref ---\n{err}");
    assert!(
        err.contains("belongs to snapshot"),
        "the error must say which snapshot the ref belongs to: {err}"
    );

    let _ = run(serde_json::json!({"action": "close"}));
}
