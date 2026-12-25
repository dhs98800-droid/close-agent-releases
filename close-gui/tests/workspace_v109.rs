//! v1.0.109 — the request channel stops being a coin flip.
//!
//! The failure these tests pin: a tool call broadcast one SSE event, and if the
//! page did not dispatch it (reload in flight, occluded WebView with throttled
//! timers, dead JS context) the tool burned its whole budget and reported a bare
//! timeout. Nothing re-sent the request, nothing noticed the panel was gone, and
//! the acceptance suite could not see any of it because it called
//! `handleRequest()` directly instead of going through this path.
//!
//! Each test below fails against 1.0.108.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use http_body_util::BodyExt;
use serde_json::json;

use close_core::workspace::{CallKind, WorkspaceCall};
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};
use close_gui::workspace::{api_desired, api_hello, api_meta, route_call, PendingCall};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "close_ws109_{tag}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn state_with(db_dir: &std::path::Path, roots: Vec<std::path::PathBuf>) -> Arc<ServerState> {
    let (event_tx, _) = tokio::sync::broadcast::channel::<AgentEvent>(256);
    let (command_tx, _rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&db_dir.join("t.db")).unwrap();
    let st = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "test-token-v109".to_string(),
    ));
    *st.workspace.roots.lock() = roots;
    st
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

fn read_call(timeout_ms: u64) -> WorkspaceCall {
    WorkspaceCall {
        kind: CallKind::Read,
        payload: json!({ "what": "state" }),
        timeout_ms,
    }
}

/// A panel that never checked in cannot answer, and the tool must not spend its
/// whole 12 s budget discovering that. The error also has to name the state, so
/// the model (or the user) knows whether to reopen the app window or the panel.
#[test]
fn a_missing_panel_fails_fast_and_says_why() {
    let dir = temp_dir("nopanel");
    let st = state_with(&dir, vec![dir.clone()]);
    assert!(!st.workspace.panel_alive(), "no poll has run yet");

    let started = Instant::now();
    let err = route_call(&st, read_call(12_000)).unwrap_err();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(4),
        "a dead panel must not eat the budget (took {elapsed:?})"
    );
    assert!(err.contains("did not answer"), "{err}");
    assert!(
        err.contains("No panel has ever connected"),
        "the error must name the state: {err}"
    );
}

/// The normal path still works: broadcast → the page answers → the tool returns
/// the page's JSON and stops waiting immediately.
#[test]
fn a_live_panel_answer_ends_the_wait() {
    let dir = temp_dir("live");
    let st = state_with(&dir, vec![dir.clone()]);
    st.workspace.panel_touch();
    assert!(st.workspace.panel_alive());

    let mut rx = st.event_tx.subscribe();
    let worker = {
        let st = st.clone();
        std::thread::spawn(move || route_call(&st, read_call(8_000)))
    };

    // Act as the page: take the request id off the wire, answer it.
    let request_id = loop {
        match rx.try_recv() {
            Ok(AgentEvent::WorkspaceRequest { request_id, .. }) => break request_id,
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("event stream died: {e}"),
        }
    };
    let parked = st
        .workspace
        .pending
        .lock()
        .remove(&request_id)
        .expect("the request must be parked before it is broadcast");
    parked
        .sender
        .send(r#"{"ok":true,"via":"test"}"#.to_string())
        .unwrap();

    let out = worker.join().unwrap().expect("the answer must be returned");
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["via"], "test", "{out}");
}

/// One dropped frame must not cost the whole call: the same request id is sent
/// again (twice), and the page ignores an id it already owns.
#[test]
fn an_unanswered_request_is_sent_again() {
    let dir = temp_dir("retry");
    let st = state_with(&dir, vec![dir.clone()]);
    let mut rx = st.event_tx.subscribe();
    let worker = {
        let st = st.clone();
        std::thread::spawn(move || route_call(&st, read_call(12_000)))
    };

    let mut seen = 0usize;
    let deadline = Instant::now() + Duration::from_millis(2_200);
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(AgentEvent::WorkspaceRequest { .. }) => seen += 1,
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(_) => break,
        }
    }
    let _ = worker.join();
    assert!(
        seen >= 3,
        "expected the first send plus two re-sends, saw {seen}"
    );
}

/// The 1.5 s poll is also the recovery channel: it refreshes liveness and lists
/// what is still parked, so a page that missed the event can claim it by id.
#[tokio::test]
async fn the_poll_lists_parked_requests_and_counts_as_a_heartbeat() {
    let dir = temp_dir("poll");
    let st = state_with(&dir, vec![dir.clone()]);
    let (tx, _rx) = std::sync::mpsc::channel::<String>();
    st.workspace.pending.lock().insert(
        "req-parked".to_string(),
        PendingCall {
            sender: tx,
            kind: "read".to_string(),
            payload: json!({ "what": "state" }),
            timeout_ms: 5_000,
            created: Instant::now(),
            owner: None,
            claimed_at: None,
        },
    );
    assert!(!st.workspace.panel_alive());

    let resp = api_desired(State(st.clone()), Query(HashMap::new())).await;
    let body = body_text(resp).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let pending = v["pending"].as_array().expect("pending must be a list");
    assert!(
        pending
            .iter()
            .any(|p| p["id"] == "req-parked" && p["kind"] == "read"),
        "the parked request must be claimable from the poll: {body}"
    );
    assert!(
        st.workspace.panel_alive(),
        "polling the desired slot proves the page is running"
    );
}

/// The wire contract `app.js` switches on. This is the one shape that, when it
/// drifts, makes every request silently invisible to the page.
#[test]
fn the_request_event_carries_the_shape_the_page_dispatches_on() {
    let evt = AgentEvent::WorkspaceRequest {
        task_id: None,
        request_id: "req-1".to_string(),
        request: json!({ "kind": "read", "payload": { "what": "state" }, "timeout_ms": 1000 }),
    };
    let v = serde_json::to_value(&evt).unwrap();
    assert_eq!(v["type"], "workspace_request", "{v}");
    assert_eq!(v["request_id"], "req-1", "{v}");
    assert_eq!(v["request"]["kind"], "read", "{v}");
}

/// A cold page announces itself before the first tool call.
#[tokio::test]
async fn hello_marks_a_panel_attached() {
    let dir = temp_dir("hello");
    let st = state_with(&dir, vec![dir.clone()]);
    assert!(!st.workspace.panel_alive());
    let resp = api_hello(State(st.clone())).await;
    let body = body_text(resp).await;
    assert!(body.contains("\"ok\":true"), "{body}");
    assert!(st.workspace.panel_alive(), "hello is a liveness signal");
}

/// Preview used to hand the page an empty URL for any document it could not
/// serve, which rendered a blank `<img>`/`<iframe>` with no explanation. The
/// reason must travel with the answer — in both failure shapes:
///
///  * a refused path is rejected before a URL exists (`ok:false` + text), and
///  * a dead content origin used to return `Ok("")` — a capability URL that is
///    the empty string, i.e. silence. That one now carries `url_error`.
#[tokio::test]
async fn a_refused_document_explains_itself_instead_of_rendering_blank() {
    let dir = temp_dir("meta");
    let st = state_with(&dir, vec![dir.clone()]);

    // (a) refused before minting.
    let secret = dir.join("id_rsa");
    std::fs::write(&secret, "PRIVATE KEY").unwrap();
    let mut q = HashMap::new();
    q.insert("path".to_string(), secret.to_string_lossy().to_string());
    let v: serde_json::Value =
        serde_json::from_str(&body_text(api_meta(State(st.clone()), Query(q)).await).await)
            .unwrap();
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        !v["error"].as_str().unwrap_or_default().is_empty(),
        "a refusal must be printable: {v}"
    );

    // (b) minting fails because the content origin never bound.
    let note = dir.join("note.md");
    std::fs::write(&note, "# hi").unwrap();
    *st.workspace.content_port.lock() = 0;
    let mut q = HashMap::new();
    q.insert("path".to_string(), note.to_string_lossy().to_string());
    let v: serde_json::Value =
        serde_json::from_str(&body_text(api_meta(State(st.clone()), Query(q)).await).await)
            .unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["url"], "", "there is no capability URL without a port");
    let err = v["url_error"].as_str().unwrap_or_default();
    assert!(
        err.contains("content server"),
        "the panel needs a printable reason, not an empty string: {v}"
    );
}

/// A plain readable document still gets a working URL — the guard above must not
/// have broken the happy path.
#[tokio::test]
async fn a_readable_document_still_gets_a_url() {
    let dir = temp_dir("metaok");
    let st = state_with(&dir, vec![dir.clone()]);
    *st.workspace.content_port.lock() = 45701;
    let note = dir.join("note.md");
    std::fs::write(&note, "# hi").unwrap();

    let mut q = HashMap::new();
    q.insert("path".to_string(), note.to_string_lossy().to_string());
    let resp = api_meta(State(st.clone()), Query(q)).await;
    let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(v["kind"], "text", "{v}");
    let url = v["url"].as_str().unwrap_or_default();
    assert!(
        url.starts_with("http://127.0.0.1:45701/d/"),
        "a previewable file must carry a content URL: {v}"
    );
    assert!(v["url_error"].is_null(), "{v}");
}
