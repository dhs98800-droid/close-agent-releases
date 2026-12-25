//! v3.2: HTTP endpoints for the event log, telemetry, replay, recovery and
//! the new session-log.js asset.

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_slog_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_slog_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
    close_core::config::Config::invalidate_cache();
}

struct TestApp {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    _dir: tempfile::TempDir,
    db_path: PathBuf,
}

fn make_app() -> TestApp {
    init_env();
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("slog.db");
    let db = Db::open_at(&db_path).unwrap();
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "slog-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    TestApp {
        state,
        app,
        token,
        _dir: dir,
        db_path,
    }
}

async fn get(t: &TestApp, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {}", t.token))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    let resp = t.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

async fn post(t: &TestApp, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {}", t.token))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = t.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

async fn get_public(app: &axum::Router, uri: &str) -> (StatusCode, String, String) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, ct, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn events_telemetry_replay_and_recover_endpoints() {
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("s1", "Demo", ts).unwrap();
    {
        // Seed a crashed tail whose owning process is dead (inserting is
        // allowed on the append-only log; UPDATE/DELETE are refused).
        let conn = rusqlite::Connection::open(&t.db_path).unwrap();
        let rows = [
            (1i64, "turn/start", serde_json::json!({"turn":1,"owner_pid":999999_i64,"owner_instance":"dead-process"}), None),
            (2i64, "step/start", serde_json::json!({"turn":1,"step":1}), None),
            (3i64, "user/message", serde_json::json!({"message":{"content":"hello api"}}), Some("append")),
            (4i64, "tool/call", serde_json::json!({"callId":"c1","name":"run_shell","arguments":"{}","args_short":"{}"}), Some("append")),
            (5i64, "checkpoint", serde_json::json!({"kind":"model_request","turn":1,"step":1,"owner_pid":999999_i64,"owner_instance":"dead-process"}), None),
        ];
        for (seq, ty, data, surface) in rows {
            conn.execute(
                "INSERT INTO session_events (session_id, seq, type, ts, data, surface_op) VALUES ('s1', ?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![seq, ty, ts, data.to_string(), surface],
            )
            .unwrap();
        }
    }

    let (st, body) = get(&t, "/api/sessions/s1/events").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["session_id"], "s1");
    assert_eq!(body["format_version"], 4);
    let events = body["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["type"] == "user/message"));
    assert!(events.iter().any(|e| e["type"] == "checkpoint"));
    assert!(events.iter().any(|e| e["type"] == "tool/call"));

    let (st, filtered) = get(&t, "/api/sessions/s1/events?type=checkpoint").await;
    assert_eq!(st, StatusCode::OK);
    let fe = filtered["events"].as_array().unwrap();
    assert!(!fe.is_empty());
    assert!(fe.iter().all(|e| e["type"] == "checkpoint"));

    let (st, bad) = get(&t, "/api/sessions/s1/events?limit=999999").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(bad["error"], "bad_limit");

    let (st, tele) = get(&t, "/api/sessions/s1/telemetry").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tele["ok"], true);
    assert_eq!(tele["telemetry"]["format_version"], 4);
    assert_eq!(tele["telemetry"]["tool_calls"], 1);
    assert_eq!(tele["telemetry"]["checkpoints"], 1);

    // Replay repairs a wiped projection.
    {
        let conn = rusqlite::Connection::open(&t.db_path).unwrap();
        conn.execute("DELETE FROM messages WHERE session_id='s1'", []).unwrap();
    }
    let (st, replay) = post(&t, "/api/sessions/s1/replay", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(replay["ok"], true);
    assert_eq!(replay["repaired"], true);
    assert_eq!(replay["message_count"], 2);
    assert_eq!(replay["format_version"], 4);

    // Recover closes the open turn + unmatched tool call as unknown (not replayed).
    let (st, rec) = post(&t, "/api/sessions/s1/recover", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec["ok"], true);
    assert_eq!(rec["recovered"], true);
    let synth = rec["events"].as_array().unwrap();
    assert!(synth.iter().any(|e| e["type"] == "tool/result"
        && e["data"]["status"] == "unknown"
        && e["data"]["error_code"] == "TOOL_OUTCOME_UNKNOWN"));
    assert!(synth.iter().any(|e| e["type"] == "turn/end"
        && e["data"]["reason"]["kind"] == "interrupted"));
    // Idempotent second call.
    let (st, rec2) = post(&t, "/api/sessions/s1/recover", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rec2["recovered"], false);

    // Missing session -> 404.
    let (st, nf) = get(&t, "/api/sessions/nope/events").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(nf["error"], "session_not_found");
    let (st, _) = get(&t, "/api/sessions/nope/telemetry").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = post(&t, "/api/sessions/nope/replay", serde_json::json!({})).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn session_log_script_is_embedded_public_and_wired() {
    let t = make_app();
    let (st, ct, js) = get_public(&t.app, "/session-log.js").await;
    assert_eq!(st, StatusCode::OK, "session-log.js must be publicly served");
    assert!(ct.contains("javascript"));
    assert!(js.contains("CloseSessionLog"), "script missing its public API");
    assert!(js.is_empty() || !js.contains("__PLACEHOLDER__"));
    assert!(js.lines().count() <= 4000, "new UI file stays under the 4000-line budget");

    let (_, _, html) = get_public(&t.app, "/").await;
    assert!(html.contains("<script src=\"session-log.js\"></script>"), "index must load session-log.js");
    let shell = include_str!("../web/app-shell.js");
    assert!(shell.contains("CloseSessionLog.open"), "command palette must open the session log");
    let card = include_str!("../web/tool_card.js");
    assert!(card.contains("isUnknownStatus"), "tool card must render the unknown outcome");
    let style = include_str!("../web/style.css");
    assert!(style.contains("data-outcome=\"unknown\""), "unknown outcome style missing");
}

#[tokio::test]
async fn fork_and_truncate_http_endpoints_derive_from_the_event_log() {
    let t = make_app();
    let ts = "2026-01-01T00:00:00Z";
    t.state.db.create_session("src", "Source", ts).unwrap();
    t.state.db.begin_turn("src", ts).unwrap();
    let first = t.state.db.add_message("src", "user", "one", None, ts).unwrap();
    t.state.db.add_message("src", "assistant", "two", None, ts).unwrap();
    t.state.db.add_message("src", "user", "three", None, ts).unwrap();
    t.state.db.end_turn("src", "completed", None, ts).unwrap();

    // Fork at the first message: child gets the prefix event log + seed marker.
    let (st, fork) = post(&t, "/api/sessions/src/fork", serde_json::json!({ "from": first })).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fork["ok"], true);
    assert_eq!(fork["messages"], 1);
    let fork_id = fork["id"].as_str().unwrap().to_string();
    let (st, ev) = get(&t, &format!("/api/sessions/{fork_id}/events")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ev["header"]["origin"], "fork");
    assert_eq!(ev["header"]["parent_session"], "src");
    let fe = ev["events"].as_array().unwrap();
    assert!(fe.iter().any(|e| e["type"] == "session/end-seed" && e["data"]["inherited"] == true));
    let (st, child) = get(&t, &format!("/api/history?session={fork_id}")).await;
    assert_eq!(st, StatusCode::OK);
    let child_rows = child.as_array().unwrap();
    assert_eq!(child_rows.len(), 1);
    assert_eq!(child_rows[0]["content"], "one");

    // Truncate from the third message: append-only rewind event.
    let third = t.state.db.list_messages("src").unwrap()[2].id;
    let (st, tr) = post(
        &t,
        "/api/session/truncate",
        serde_json::json!({ "session_id": "src", "message_id": third }),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tr["ok"], true);
    assert_eq!(tr["removed"], 1);
    let (st, ev) = get(&t, "/api/sessions/src/events").await;
    assert_eq!(st, StatusCode::OK);
    let events = ev["events"].as_array().unwrap();
    assert!(events.iter().any(|e| e["type"] == "session/truncated"));
    assert!(events.iter().any(|e| e["type"] == "user/message" && e["data"]["message"]["content"] == "three"),
        "rewound event stays in the append-only log");
    let (st, hist) = get(&t, "/api/history?session=src").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist.as_array().unwrap().len(), 2);
    let (st, tele) = get(&t, "/api/sessions/src/telemetry").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tele["telemetry"]["rewind_count"], 1);
}

#[test]
fn session_log_js_evaluates_in_boa_and_exposes_api() {
    let mut ctx = boa_engine::Context::default();
    let src = include_str!("../web/session-log.js");
    let out = ctx.eval(boa_engine::Source::from_bytes(src));
    assert!(
        out.is_ok(),
        "session-log.js failed to parse/evaluate: {:?}",
        out.err().map(|e| e.to_string())
    );
    let check = ctx
        .eval(boa_engine::Source::from_bytes(
            "typeof CloseSessionLog === 'object' && typeof CloseSessionLog.open === 'function' && typeof CloseSessionLog.replay === 'function'",
        ))
        .expect("api probe evaluates");
    assert!(check.to_boolean(), "CloseSessionLog API missing");
}
