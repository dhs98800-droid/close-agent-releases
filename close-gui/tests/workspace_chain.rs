//! v1.0.109-B — the request channel is a queue the panel pulls, not a frame it
//! must be lucky enough to receive.
//!
//! This file is the half that was missing all along: the tool↔panel path driven
//! over **real HTTP** (park → claim → answer → tool returns). The old acceptance
//! suite called `CloseWorkspace.handleRequest()` straight from JavaScript, so it
//! proved the panel's executor and never the transport — which is exactly how
//! 23/23 could pass while every real call timed out.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use http_body_util::BodyExt;
use serde_json::json;

use close_core::workspace::{CallKind, WorkspaceCall};
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};
use close_gui::workspace::{
    api_desired, claim_decision, route_call, Claim, PendingCall,
};

const TOKEN: &str = "test-token-v109b";

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "close_wsb_{tag}_{}_{}",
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
        TOKEN.to_string(),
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

fn park(st: &Arc<ServerState>, id: &str) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    st.workspace.pending.lock().insert(
        id.to_string(),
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
    rx
}

fn whose(resp: &serde_json::Value) -> Vec<(String, String)> {
    resp["pending"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    (
                        p["id"].as_str().unwrap_or("").to_string(),
                        p["claim"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The missing half: a real HTTP round trip
// ---------------------------------------------------------------------------

/// A tool call parks a request; a panel on **another socket** claims it with a
/// real `GET` and answers with a real `POST`; the blocked tool thread returns.
///
/// Every step of that is the production path: router, bearer auth, JSON, and the
/// blocking wait. Nothing is injected into the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_request_round_trips_over_http() {
    let dir = temp_dir("http");
    let st = state_with(&dir, vec![dir.clone()]);
    st.workspace.panel_touch();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = close_gui::server::router(st.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let worker = {
        let st = st.clone();
        tokio::task::spawn_blocking(move || route_call(&st, read_call(8_000)))
    };

    // The test server is on 127.0.0.1; a system proxy must not intercept it.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut offered: Option<serde_json::Value> = None;
    for _ in 0..20 {
        let r: serde_json::Value = client
            .get(format!(
                "http://{addr}/api/workspace/desired?claim=panel-http&wait_ms=600"
            ))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(first) = r["pending"].as_array().and_then(|a| a.first()) {
            offered = Some(first.clone());
            break;
        }
    }
    let offered = offered.expect("the panel must be offered the request over HTTP");
    assert_eq!(offered["kind"], "read", "{offered}");
    assert_eq!(offered["claim"], "new", "{offered}");

    let answered: serde_json::Value = client
        .post(format!("http://{addr}/api/workspace/result"))
        .bearer_auth(TOKEN)
        .json(&json!({
            "request_id": offered["id"],
            "owner": "panel-http",
            "result": { "ok": true, "via": "http" },
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(answered["ok"], true, "{answered}");

    let out = worker
        .await
        .expect("the tool thread must not panic")
        .expect("the tool must receive the panel's answer");
    assert_eq!(out["via"], "http", "{out}");
    server.abort();
}

/// The long call is what removes the timer from the steady state: the server
/// holds the poll open and returns the moment work appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_poll_is_held_open_until_work_arrives() {
    let dir = temp_dir("held");
    let st = state_with(&dir, vec![dir.clone()]);

    let waiter = {
        let st = st.clone();
        tokio::spawn(async move {
            let mut q = HashMap::new();
            q.insert("claim".to_string(), "panel-W".to_string());
            q.insert("wait_ms".to_string(), "1500".to_string());
            api_desired(State(st), Query(q)).await
        })
    };

    // Nothing is parked yet: the call must sit and wait, not answer "nothing".
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiter.is_finished(), "an idle poll must be held, not returned");
    park(&st, "req-late");

    let resp = tokio::time::timeout(Duration::from_secs(4), waiter)
        .await
        .expect("the held poll must return once work arrives")
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&body_text(resp).await).unwrap();
    assert_eq!(v["pending"][0]["id"], "req-late", "{v}");
}

// ---------------------------------------------------------------------------
// Exclusivity
// ---------------------------------------------------------------------------

/// Two pages must not execute the same action. The first claim owns it; the
/// second gets nothing (until the first goes quiet — see `claim_decision`).
#[tokio::test]
async fn only_the_claiming_panel_is_offered_a_request() {
    let dir = temp_dir("owner");
    let st = state_with(&dir, vec![dir.clone()]);
    let _rx = park(&st, "req-owned");

    let mut q = HashMap::new();
    q.insert("claim".to_string(), "panel-A".to_string());
    let first: serde_json::Value =
        serde_json::from_str(&body_text(api_desired(State(st.clone()), Query(q)).await).await)
            .unwrap();
    assert_eq!(whose(&first), vec![("req-owned".to_string(), "new".to_string())]);

    let mut q = HashMap::new();
    q.insert("claim".to_string(), "panel-B".to_string());
    let second: serde_json::Value =
        serde_json::from_str(&body_text(api_desired(State(st.clone()), Query(q)).await).await)
            .unwrap();
    assert!(
        whose(&second).is_empty(),
        "a request owned by a fresh claim must not be handed out twice: {second}"
    );

    // …and the owner is offered it again after the redelivery window, which is
    // how a page that reloaded mid-flight recovers its work.
    std::thread::sleep(Duration::from_millis(1_600));
    let mut q = HashMap::new();
    q.insert("claim".to_string(), "panel-A".to_string());
    let again: serde_json::Value =
        serde_json::from_str(&body_text(api_desired(State(st.clone()), Query(q)).await).await)
            .unwrap();
    assert_eq!(
        whose(&again),
        vec![("req-owned".to_string(), "redeliver".to_string())],
        "{again}"
    );
}

/// A snapshot (no `claim`) reports but never takes ownership — that is what
/// diagnostics and the older poll shape use.
#[tokio::test]
async fn a_snapshot_does_not_claim() {
    let dir = temp_dir("snap");
    let st = state_with(&dir, vec![dir.clone()]);
    let _rx = park(&st, "req-snap");

    let v: serde_json::Value = serde_json::from_str(
        &body_text(api_desired(State(st.clone()), Query(HashMap::new())).await).await,
    )
    .unwrap();
    assert_eq!(v["pending"][0]["id"], "req-snap", "{v}");
    assert!(v["pending"][0].get("claim").is_none(), "{v}");
    assert!(
        st.workspace
            .pending
            .lock()
            .get("req-snap")
            .map(|p| p.owner.is_none())
            .unwrap_or(false),
        "a snapshot must leave ownership alone"
    );
}

/// The release rules as a pure function, so they can be pinned without sleeping
/// six seconds.
#[test]
fn claim_decisions_release_and_steal_on_a_schedule() {
    // Nobody owns it.
    assert_eq!(claim_decision(None, None, "A"), Claim::New);
    // Fresh claim by someone else: hands off.
    assert_eq!(claim_decision(Some("B"), Some(10), "A"), Claim::Skip);
    // Fresh claim by us: nothing new to do.
    assert_eq!(claim_decision(Some("A"), Some(10), "A"), Claim::Skip);
    // Ours, but old enough that we may have reloaded and lost it.
    assert_eq!(claim_decision(Some("A"), Some(1_500), "A"), Claim::Redeliver);
    // Someone else's, but they went quiet past the TTL: take it.
    assert_eq!(claim_decision(Some("B"), Some(6_000), "A"), Claim::Steal);
    // A claim with no timestamp still belongs to its owner.
    assert_eq!(claim_decision(Some("A"), None, "A"), Claim::Redeliver);
}
