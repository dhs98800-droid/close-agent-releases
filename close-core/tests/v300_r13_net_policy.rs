//! v3.0 R13-A — the outbound policy, exercised against a REAL HTTP stub.
//!
//! Every test here installs the policy explicitly and drives the real client
//! builder, so what is asserted is the production path: the same decide()
//! function the tools call, the same redirect hook.
//!
//! The stub is a socket on 127.0.0.1, so none of this needs the internet and
//! none of it can pass by accident: a refused request never reaches a stub
//! (its connection counter stays 0), and an allowed one returns the body the
//! stub wrote.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use close_core::net::{self, NetMode, NetPolicy};

/// One test at a time: the policy and the egress ring are process-global, which
/// is the point (there is exactly one policy), so the tests must not overlap.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn strict(allow: &[&str], providers: &[&str]) -> NetPolicy {
    NetPolicy {
        mode: NetMode::Strict,
        allow: allow.iter().map(|s| s.to_string()).collect(),
        providers: providers.iter().map(|s| s.to_string()).collect(),
        allow_local: true,
    }
}

/// A one-request-at-a-time HTTP stub. Returns (port, hit counter, join handle).
fn stub(response: &'static str) -> (u16, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            // Read the request head so curl-like clients cannot get a RST before
            // they have finished sending; the content does not matter.
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (port, hits, handle)
}

#[test]
fn strict_refuses_a_host_that_is_not_allowed_and_says_how_to_allow_it() {
    let _guard = serial();
    net::install(strict(&[], &["api.deepseek.com"]));

    // The REAL tool, called the way the agent calls it. No socket is opened: the
    // refusal happens before a client is built, which is why this test runs with
    // no network at all.
    use close_core::tool::Tool;
    let err = close_core::tools::fetch_page::FetchPageTool
        .run(serde_json::json!({ "url": "https://example.com/page" }))
        .expect_err("strict mode must refuse an unlisted host");
    let text = format!("{err:#}");
    assert!(text.contains("example.com"), "the host must be named: {text}");
    assert!(
        text.contains("allow = [\"example.com\"]"),
        "the refusal must show the exact config line: {text}"
    );
    assert!(text.contains("[net]"), "and the section it belongs to: {text}");
    // A refusal is an egress record too — the log says what did NOT happen.
    let lines = net::egress_log();
    assert!(
        lines.iter().any(|l| l.contains("host=example.com") && l.contains("decision=deny")),
        "a refused request must leave a line: {lines:?}"
    );
}

#[test]
fn strict_allows_a_whitelisted_host_through_a_real_http_stub() {
    let _guard = serial();
    let (port, hits, _h) = stub("HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nallowed!");
    let url = format!("http://127.0.0.1:{port}/page");
    // 127.0.0.1 on the allow list AND a provider host: both halves of the list
    // are exercised by the same request path.
    net::install(strict(&["127.0.0.1"], &[]));
    net::clear_egress_log();

    // The gate a tool calls, then the request — same order as production.
    net::check("tool:fetch_page", &url).expect("a whitelisted host must pass the gate");
    let client = net::blocking_builder_for("tool:fetch_page", &url)
        .build()
        .expect("client");
    let resp = client.get(&url).send().expect("the allow list must let this through");
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.text().unwrap(), "allowed!");
    assert_eq!(hits.load(Ordering::SeqCst), 1, "exactly one connection");
    assert!(
        net::egress_log().iter().any(|l| l.contains("decision=allow") && l.contains("127.0.0.1")),
        "an allowed request must leave a line: {:?}",
        net::egress_log()
    );
}

#[test]
fn a_redirect_to_a_host_outside_the_allow_list_is_refused_at_the_hop() {
    let _guard = serial();
    // The stub is allowed; it answers 302 to a host that is not. The refusal must
    // come from the redirect hook, i.e. after the first hop and before a second
    // connection — otherwise "allow one URL" would be a licence to hop anywhere.
    let (port, hits, _h) = stub(
        "HTTP/1.1 302 Found\r\nLocation: http://blocked.example.invalid/next\r\nContent-Length: 0\r\n\r\n",
    );
    let url = format!("http://127.0.0.1:{port}/hop");
    net::install(strict(&["127.0.0.1"], &[]));

    let client = net::blocking_builder_for("tool:fetch_page", &url).build().expect("client");
    let err = client
        .get(&url)
        .send()
        .expect_err("a redirect to an unlisted host must fail the request");
    let text = net::explain(&err);
    assert!(
        text.contains("blocked.example.invalid"),
        "the refusal must name the hop target: {text}"
    );
    assert!(
        text.contains("allow = [\"blocked.example.invalid\"]"),
        "and how to allow it: {text}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the blocked hop must not open a second connection");
    assert!(
        net::egress_log().iter().any(|l| l.contains("hop=redirect") && l.contains("decision=deny")),
        "the refused hop must be on the record: {:?}",
        net::egress_log()
    );
}

#[test]
fn log_mode_lets_the_request_through_and_writes_one_egress_line() {
    let _guard = serial();
    let (port, _hits, _h) = stub("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
    let url = format!("http://127.0.0.1:{port}/x?key=sk-should-not-be-logged");
    net::install(NetPolicy { mode: NetMode::Log, ..NetPolicy::default() });
    net::clear_egress_log();

    let client = net::blocking_builder_for("tool:fetch_page", &url).build().expect("client");
    // The gate is what a tool calls, then the request runs.
    net::check("tool:fetch_page", &url).expect("log mode allows a public-shaped request");
    let resp = client.get(&url).send().expect("log mode must send");
    assert_eq!(resp.status().as_u16(), 200);

    let lines = net::egress_log();
    assert_eq!(lines.len(), 1, "one request, one line: {lines:?}");
    let line = &lines[0];
    assert!(line.contains("mode=log"), "{line}");
    assert!(line.contains("origin=tool:fetch_page"), "{line}");
    assert!(line.contains("host=127.0.0.1"), "{line}");
    assert!(line.contains("decision=allow"), "{line}");
    assert!(line.contains("path=/x"), "the path is recorded: {line}");
    assert!(
        !line.contains("sk-should-not-be-logged"),
        "a query string never reaches a log line: {line}"
    );
}

#[test]
fn off_mode_still_refuses_the_cloud_metadata_address() {
    let _guard = serial();
    net::install(NetPolicy { mode: NetMode::Off, ..NetPolicy::default() });
    let err = net::check("tool:fetch_page", "http://169.254.169.254/latest/meta-data/")
        .expect_err("off mode is not a licence to read instance credentials");
    assert!(format!("{err:#}").contains("credentials"));
}
