//! v3.1.2 G08 reverse probe (GUI HTTP surface).
//!
//! Self-contained: uses only symbols that exist on the pre-G08 baseline, so the
//! old tree compiles and fails on behaviour (missing snippet/group fields),
//! while the new tree passes. Kept as a permanent regression probe.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_g08_probe_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_g08_probe_data_{pid}"));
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

struct App {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    _dir: tempfile::TempDir,
}

fn make_app() -> App {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("probe.db")).unwrap();
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(100);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "probe-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    App {
        state,
        app,
        token,
        _dir: dir,
    }
}

fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

async fn get(a: &App, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {}", a.token))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    let resp = a.app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

#[tokio::test]
async fn probe_gui_search_returns_content_groups_snippet_and_message_location() {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let a = make_app();
    a.state
        .db
        .create_session("probe1", "Probe conversation", "2026-03-01T00:00:00Z")
        .unwrap();
    let msg_id = a
        .state
        .db
        .add_message(
            "probe1",
            "assistant",
            "the probeneedle answer lives in message content",
            None,
            "2026-03-01T00:01:00Z",
        )
        .unwrap();

    let (status, body) = get(&a, &format!("/api/sessions/search?q={}", enc("probeneedle"))).await;
    assert_eq!(status, StatusCode::OK, "search must be 200: {body}");
    let groups = body["content_groups"]
        .as_array()
        .unwrap_or_else(|| panic!("content_groups missing from search response: {body}"));
    assert_eq!(groups.len(), 1, "one grouped conversation: {body}");
    let hit = &groups[0]["hits"][0];
    assert_eq!(hit["message_id"], msg_id as i64, "hit carries message id: {body}");
    assert!(hit["seq"].as_i64().unwrap_or(0) > 0, "hit carries seq: {body}");
    assert!(
        hit["snippet"].as_str().unwrap_or("").contains("probeneedle"),
        "hit carries a snippet around the match: {body}"
    );
    assert!(
        hit["highlights"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "hit carries highlight ranges: {body}"
    );
    assert_eq!(body["total_hits"], 1, "total_hits is reported: {body}");
    assert_eq!(body["index_status"], "ok", "index status is reported: {body}");
}

#[tokio::test]
async fn probe_gui_search_special_characters_find_literal_content() {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let a = make_app();
    a.state
        .db
        .create_session("probe2", "Special probe", "2026-03-01T00:00:00Z")
        .unwrap();
    a.state
        .db
        .add_message(
            "probe2",
            "user",
            "literal alpha*beta (gamma) AND near:field",
            None,
            "2026-03-01T00:01:00Z",
        )
        .unwrap();
    let (status, body) = get(&a, &format!("/api/sessions/search?q={}", enc("alpha*beta"))).await;
    assert_eq!(status, StatusCode::OK, "special query must not 500: {body}");
    assert_eq!(
        body["total_hits"], 1,
        "FTS syntax characters are searched literally: {body}"
    );
    let (status, body) = get(&a, &format!("/api/sessions/search?q={}", enc("\" ( AND OR *"))).await;
    assert_eq!(status, StatusCode::OK, "syntax-only query must be safe: {body}");
}
