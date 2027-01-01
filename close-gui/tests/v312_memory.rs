//! v3.1.2 — long-term memory end to end: shared tool surface, GUI API and
//! the web panel contract.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use close_core::provider::ProviderRegistry;
use close_gui::db::Db;
use close_gui::state::{AgentCommand, ServerState};
use http_body_util::BodyExt;
use serde_json::json;
use tokio::sync::broadcast;
use tower::ServiceExt;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Isolated {
    _guard: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    home: PathBuf,
    data: PathBuf,
}

fn isolate(tag: &str) -> Isolated {
    let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(format!("home-{tag}"));
    let data = dir.path().join(format!("data-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    Isolated { _guard: guard, _dir: dir, home, data }
}

fn state_with_token(iso: &Isolated) -> (Arc<ServerState>, String) {
    let db = Db::open_at(&iso.data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel(64);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    (state, token)
}

async fn post_json(app: &axum::Router, uri: &str, token: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(json!({})))
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(json!({})))
}

#[test]
fn shared_tool_surface_registers_and_runs_cross_session_memory_tools() {
    let iso = isolate("tools");
    let (state, _token) = state_with_token(&iso);
    let reg = close_gui::tool_surface::build_shared_registry(state.clone(), Arc::new(ProviderRegistry::new()));
    let names: Vec<String> = reg.read().specs().into_iter().map(|s| s.name).collect();
    for wanted in ["memory_write", "memory_search", "memory_list", "memory_delete", "recall"] {
        assert!(names.iter().any(|n| n == wanted), "shared surface missing {wanted}: {names:?}");
    }

    state.set_active_session("session-A".into());
    let write = reg.read().tool("memory_write").expect("memory_write");
    let out = write
        .run(json!({"text": "deployment uses blue-green", "id": "deploy", "scope": "session", "tags": ["ops"]}))
        .unwrap();
    assert!(out.contains("Saved memory 'deploy'"), "{out}");
    assert!(out.contains("session:session-A"), "{out}");

    // A DIFFERENT conversation recalls the fact by default (cross-session).
    state.set_active_session("session-B".into());
    let search = reg.read().tool("memory_search").expect("memory_search");
    let hits = search.run(json!({"query": "blue-green"})).unwrap();
    assert!(hits.contains("deploy") && hits.contains("session:session-A"), "{hits}");
    // Scoped to the new session: nothing there. ("session" matches every
    // session scope; an exact session:<id> narrows to one conversation.)
    let mine = search.run(json!({"query": "blue-green", "scope": "session:session-B"})).unwrap();
    assert_eq!(mine, "(no matching memories)");
    let all_sessions = search.run(json!({"query": "blue-green", "scope": "session"})).unwrap();
    assert!(all_sessions.contains("session:session-A"), "{all_sessions}");

    // Add a global fact and list across scopes.
    write.run(json!({"text": "prefer terse replies", "id": "terse", "scope": "global"})).unwrap();
    let list = reg.read().tool("memory_list").expect("memory_list").run(json!({})).unwrap();
    assert!(list.contains("[global] terse") && list.contains("[session:session-A] deploy"), "{list}");

    // Delete one, the other survives.
    let del = reg.read().tool("memory_delete").expect("memory_delete").run(json!({"id": "terse"})).unwrap();
    assert!(del.contains("Deleted"));
    let list2 = reg.read().tool("memory_list").expect("memory_list").run(json!({"scope": "global"})).unwrap();
    assert_eq!(list2, "(no memories)");
}

#[tokio::test]
async fn memory_http_api_lists_adds_searches_and_deletes() {
    let iso = isolate("api");
    let (state, token) = state_with_token(&iso);
    state.set_active_session("sess-api".into());
    let app = close_gui::server::router(state.clone());

    let (status, body) = post_json(
        &app,
        "/api/memory",
        &token,
        json!({"text": "validation drink is lapsang-77", "id": "drink", "scope": "global", "tags": "pref, drink"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["id"], "drink");
    assert_eq!(body["scope"], "global");
    assert_eq!(body["replaced"], false);

    // Auto id + session scope resolves against the active conversation.
    let (status, body) = post_json(
        &app,
        "/api/memory",
        &token,
        json!({"text": "session only fact about deploy", "scope": "session"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scope"], "session:sess-api");
    assert!(body["id"].as_str().unwrap().starts_with("mem-"));

    let (status, list) = get_json(&app, "/api/memory?q=lapsang", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["count"], 1);
    assert_eq!(list["entries"][0]["id"], "drink");
    assert_eq!(list["entries"][0]["tags"][0], "pref");
    assert!(list["scopes"].as_array().unwrap().iter().any(|s| s == "global"));

    // Filter to session: only the session fact, not the global one.
    let (_, session_list) = get_json(&app, "/api/memory?scope=session", &token).await;
    assert_eq!(session_list["count"], 1);
    assert!(session_list["entries"][0]["text"].as_str().unwrap().contains("deploy"));

    // Missing text is a 400 with a reason.
    let (status, err) = post_json(&app, "/api/memory", &token, json!({"text": "   "})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["ok"], false);

    // Delete removes the entry.
    let (status, del) = post_json(&app, "/api/memory/delete", &token, json!({"id": "drink"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del["removed"], true);
    let (_, after) = get_json(&app, "/api/memory?q=lapsang", &token).await;
    assert_eq!(after["count"], 0);
    let (_, del_again) = post_json(&app, "/api/memory/delete", &token, json!({"id": "drink"})).await;
    assert_eq!(del_again["removed"], false);
}

#[test]
fn memory_panel_is_embedded_and_wired_into_settings_with_the_english_dictionary() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let index = std::fs::read_to_string(root.join("web/index.html")).unwrap();
    // The GUI ships one English dictionary; the memory labels live in it.
    let dict_src = std::fs::read_to_string(root.join("web/lang/en.json")).unwrap();
    let dict: serde_json::Value = serde_json::from_str(&dict_src).expect("en.json parses");
    let core = dict["strings"].as_object().expect("strings object");
    let panel = std::fs::read_to_string(root.join("web/memory-panel.js")).unwrap();
    let server = std::fs::read_to_string(root.join("src/server.rs")).unwrap();

    assert!(index.contains("data-tab=\"memory\""), "settings tab missing");
    assert!(index.contains("data-pane=\"memory\""), "settings pane missing");
    assert!(index.contains("id=\"memory-root\""), "memory root missing");
    assert!(index.contains("memory-panel.js"), "script tag missing");
    assert!(panel.lines().count() < 4000, "frontend file budget");
    assert!(panel.contains("/api/memory") && panel.contains("/api/memory/delete"));
    assert!(server.contains("path: \"/memory-panel.js\""));
    assert!(server.contains("include_str!(\"../web/memory-panel.js\")"));
    assert_eq!(
        core.get("settings.memory").and_then(|v| v.as_str()),
        Some("Memory"),
        "the settings tab label"
    );
    assert_eq!(
        core.get("memory.title").and_then(|v| v.as_str()),
        Some("Long-term memory"),
        "the memory pane title"
    );
    assert!(
        core.get("memory.subtitle")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.contains("memory_write / memory_search")),
        "the memory hint must name the tools"
    );
    assert!(panel.contains("/api/memory"));
    assert!(panel.contains("typeof isImeEvent === \"function\""));
    assert!(!panel.trim().is_empty());
}
