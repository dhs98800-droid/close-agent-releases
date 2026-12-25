//! v1.0.109-C — the workspace is a protocol, not a set of ad-hoc events.
//!
//! Three properties have to hold for the UI to be a pure renderer:
//!
//! 1. every call becomes a **sequenced item** (`request` → `answered`/`expired`),
//! 2. a client can **resume from a cursor** and see exactly what it missed,
//! 3. the log is **bounded and says so** when a cursor falls outside it.
//!
//! Each test drives the real HTTP handlers, so the wire shapes are what the page
//! actually receives.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::Json;
use http_body_util::BodyExt;
use serde_json::json;

use close_core::workspace::{CallKind, WorkspaceCall, WorkspaceItem, PROTOCOL_VERSION};
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};
use close_gui::workspace::{api_hello, api_result, api_stream, route_call};

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "close_wsc_{tag}_{}_{}",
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
        "test-token-c".to_string(),
    ));
    *st.workspace.roots.lock() = roots;
    st
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn stream(
    st: &Arc<ServerState>,
    since: u64,
    claim: Option<&str>,
    wait_ms: u64,
) -> serde_json::Value {
    let mut q = HashMap::new();
    q.insert("since".to_string(), since.to_string());
    q.insert("wait_ms".to_string(), wait_ms.to_string());
    if let Some(c) = claim {
        q.insert("claim".to_string(), c.to_string());
    }
    let body = body_text(api_stream(State(st.clone()), Query(q)).await).await;
    serde_json::from_str(&body).unwrap()
}

fn read_call(timeout_ms: u64) -> WorkspaceCall {
    WorkspaceCall {
        kind: CallKind::Read,
        payload: json!({ "what": "state" }),
        timeout_ms,
    }
}

fn types(v: &serde_json::Value) -> Vec<String> {
    v["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|i| i["type"].as_str().unwrap_or("?").to_string())
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------

/// A call that nobody answers must still leave a replayable story: the request
/// and its outcome are both in the log, in order.
#[tokio::test]
async fn a_timed_out_call_is_replayable_from_the_log() {
    let dir = temp_dir("expired");
    let st = state_with(&dir, vec![dir.clone()]);

    let err = {
        let st = st.clone();
        tokio::task::spawn_blocking(move || route_call(&st, read_call(1_000)))
            .await
            .unwrap()
            .unwrap_err()
    };
    assert!(err.contains("did not answer"), "{err}");

    let v = stream(&st, 0, None, 0).await;
    assert_eq!(v["protocol"], PROTOCOL_VERSION, "{v}");
    assert_eq!(types(&v), vec!["request", "expired"], "{v}");
    // The reason the model saw is the reason the log kept.
    let expired = &v["items"][1];
    assert!(
        expired["reason"].as_str().unwrap_or("").contains("did not answer"),
        "{expired}"
    );

    // Resuming from the cursor returns nothing new, and says so honestly.
    let cursor = v["cursor"].as_u64().unwrap();
    let after = stream(&st, cursor, None, 0).await;
    assert!(types(&after).is_empty(), "{after}");
    assert_eq!(after["truncated"], false, "{after}");
}

/// The happy path, over the protocol: claim → answer → the log says `answered`
/// and carries the page's JSON verbatim.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answered_call_is_logged_with_its_result() {
    let dir = temp_dir("answered");
    let st = state_with(&dir, vec![dir.clone()]);
    st.workspace.panel_touch();

    let worker = {
        let st = st.clone();
        tokio::task::spawn_blocking(move || route_call(&st, read_call(5_000)))
    };

    let mut offered = None;
    for _ in 0..10 {
        let v = stream(&st, 0, Some("panel-C"), 600).await;
        if let Some(first) = v["pending"].as_array().and_then(|a| a.first()) {
            offered = Some(first.clone());
            break;
        }
    }
    let offered = offered.expect("the protocol must offer the work");
    assert_eq!(offered["kind"], "read", "{offered}");

    let answered = body_text(
        api_result(
            State(st.clone()),
            Json(json!({
                "request_id": offered["id"],
                "owner": "panel-C",
                "result": { "ok": true, "via": "protocol" },
            })),
        )
        .await,
    )
    .await;
    assert!(answered.contains("\"ok\":true"), "{answered}");

    let out = worker.await.unwrap().unwrap();
    assert_eq!(out["via"], "protocol", "{out}");

    let v = stream(&st, 0, None, 0).await;
    assert_eq!(types(&v), vec!["request", "answered"], "{v}");
    let item = &v["items"][1];
    assert_eq!(item["ok"], true, "{item}");
    assert_eq!(item["result"]["via"], "protocol", "{item}");
}

/// A cursor behind the ring is reported instead of silently skipped: a renderer
/// that missed history must know to reset, not to render a hole.
#[tokio::test]
async fn a_cursor_outside_the_log_is_reported_as_truncated() {
    let dir = temp_dir("trunc");
    let st = state_with(&dir, vec![dir.clone()]);

    for i in 0..300 {
        st.workspace
            .log_item(WorkspaceItem::Deferred {
                seq: 0,
                request_id: format!("r{i}"),
            });
    }
    let cursor = st.workspace.cursor();
    assert_eq!(cursor, 300, "every item gets its own sequence");

    let from_zero = stream(&st, 0, None, 0).await;
    assert_eq!(from_zero["truncated"], true, "{from_zero}");
    assert_eq!(
        from_zero["items"].as_array().map(|a| a.len()),
        Some(256),
        "the ring keeps a bounded window"
    );

    let from_now = stream(&st, cursor, None, 0).await;
    assert_eq!(from_now["truncated"], false, "{from_now}");

    // A cursor from a previous process (ahead of us) must also be reported.
    let from_future = stream(&st, cursor + 50, None, 0).await;
    assert_eq!(from_future["truncated"], true, "{from_future}");
}

/// Numbers are strictly increasing and never reused, which is what makes
/// `since=<cursor>` safe.
#[tokio::test]
async fn item_sequences_are_strictly_increasing() {
    let dir = temp_dir("seq");
    let st = state_with(&dir, vec![dir.clone()]);
    for i in 0..5 {
        let seq = st.workspace.log_item(WorkspaceItem::Deferred {
            seq: 0,
            request_id: format!("r{i}"),
        });
        assert_eq!(seq, i + 1);
    }
    let v = stream(&st, 0, None, 0).await;
    let seqs: Vec<u64> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5], "{v}");
}

/// The handshake tells the page which protocol it is talking to and what the
/// server can do — a page must never guess at item shapes.
#[tokio::test]
async fn hello_announces_the_protocol_and_its_capabilities() {
    let dir = temp_dir("hello");
    let st = state_with(&dir, vec![dir.clone()]);
    let v: serde_json::Value =
        serde_json::from_str(&body_text(api_hello(State(st.clone())).await).await).unwrap();
    assert_eq!(v["protocol"], PROTOCOL_VERSION, "{v}");
    let caps = v["capabilities"].as_array().expect("capabilities");
    for want in ["claim", "replay", "long_poll", "items"] {
        assert!(
            caps.iter().any(|c| c == want),
            "missing capability {want}: {v}"
        );
    }
}

/// `open` keeps a second delivery channel because it is idempotent; the protocol
/// carries it on the same poll so the renderer has one story, not two.
#[tokio::test]
async fn the_desired_slot_travels_on_the_same_channel() {
    let dir = temp_dir("desired");
    let st = state_with(&dir, vec![dir.clone()]);
    {
        let mut slot = st.workspace.desired.lock();
        slot.0 = 7;
        slot.1 = Some(json!({ "path": "/tmp/x.html", "url": null, "view": null }));
    }
    let v = stream(&st, 0, Some("panel-C"), 0).await;
    assert_eq!(v["desired_seq"], 7, "{v}");
    assert_eq!(v["desired"]["path"], "/tmp/x.html", "{v}");
}

/// A long-poll must not spin: with nothing to deliver it holds the call, and it
/// returns the instant an item appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stream_holds_until_something_happens() {
    let dir = temp_dir("hold");
    let st = state_with(&dir, vec![dir.clone()]);
    let waited = {
        let st2 = st.clone();
        let handle = tokio::spawn(async move { stream(&st2, 0, Some("panel-H"), 1_500).await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!handle.is_finished(), "an idle stream must be held");
        st.workspace.log_item(WorkspaceItem::Deferred {
            seq: 0,
            request_id: "late".to_string(),
        });
        tokio::time::timeout(Duration::from_secs(4), handle)
            .await
            .expect("the held stream must return once an item exists")
            .unwrap()
    };
    assert_eq!(waited["items"][0]["request_id"], "late", "{waited}");
}

/// Sanity: the log starts empty and the cursor starts at zero.
#[tokio::test]
async fn a_fresh_state_has_an_empty_log() {
    let dir = temp_dir("fresh");
    let st = state_with(&dir, vec![dir.clone()]);
    let v = stream(&st, 0, None, 0).await;
    assert_eq!(v["cursor"], 0, "{v}");
    assert!(types(&v).is_empty(), "{v}");
    let _ = Instant::now();
}
