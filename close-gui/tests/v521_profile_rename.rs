//! v5.2.1: renaming a saved model from the model sheet persists.
//!
//! The edit sheet submits the new display name plus `rename_from`; the backend
//! replaces the profile in place, moves the active pointer, and refuses an
//! empty, invalid or conflicting name with a visible error instead of a fake
//! save.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::config::{Config, ModelProfile};
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-v521-rename-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    Config::invalidate_cache();
    close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::durable()));
    dir
}

fn test_app() -> (Arc<ServerState>, axum::Router, String) {
    static DB_SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = DB_SEQ.fetch_add(1, Ordering::SeqCst);
    let db_dir = std::env::temp_dir().join(format!("close-v521-db-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&db_dir);
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = close_gui::db::Db::open_at(&db_dir.join("test.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    spawn_runtime(state.clone(), command_rx);
    (state.clone(), router(state), token)
}

async fn send(
    app: &axum::Router,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

fn profile(name: &str, model: &str, window: u64) -> ModelProfile {
    ModelProfile {
        name: name.into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:9/v1".into(),
        model: model.into(),
        wire_api: "openai".into(),
        context_window: window,
        ..Default::default()
    }
}

fn write_config(dir: &PathBuf) {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("alpha".into());
    m.base_url = "http://127.0.0.1:9/v1".into();
    m.model_name = "alpha-model".into();
    cfg.model = Some(m);
    cfg.profiles = vec![profile("alpha", "alpha-model", 100_000), profile("beta", "beta-model", 250_000)];
    cfg.save(&dir.join("config.toml")).unwrap();
}

#[tokio::test]
async fn renaming_a_model_persists_and_moves_the_active_pointer() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = isolate("rename");
    write_config(&dir);
    let (_state, app, token) = test_app();

    let (status, body) = send(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({
            "action": "add",
            "profile": { "name": "alpha-renamed", "rename_from": "alpha" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rename must succeed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["active"], "alpha-renamed", "the active pointer follows the rename: {body}");
    let names: Vec<&str> = body["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha-renamed", "beta"], "renamed in place, order kept");

    // The file on disk carries the new name; the old one is gone.
    let on_disk = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(on_disk.contains("name = \"alpha-renamed\""), "{on_disk}");
    assert!(!on_disk.lines().any(|l| l.trim() == "name = \"alpha\""), "old name removed: {on_disk}");
    let reloaded = Config::load(&dir.join("config.toml")).unwrap();
    let a = reloaded.profiles.iter().find(|p| p.name == "alpha-renamed").expect("renamed profile");
    let b = reloaded.profiles.iter().find(|p| p.name == "beta").expect("beta kept");
    assert_eq!(a.context_window, 100_000, "rename keeps the profile's own fields");
    assert_eq!(b.context_window, 250_000, "other profile untouched");
    assert_eq!(reloaded.model.as_ref().unwrap().active_profile.as_deref(), Some("alpha-renamed"));

    // A fresh GET reports the new name as active.
    let (gstatus, gbody) = send(&app, &token, "GET", "/api/profiles", None).await;
    assert_eq!(gstatus, StatusCode::OK);
    assert_eq!(gbody["active"], "alpha-renamed");
    assert!(gbody["profiles"].as_array().unwrap().iter().any(|p| p["name"] == "alpha-renamed"));
}

#[tokio::test]
async fn invalid_and_conflicting_names_are_refused_with_a_message() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = isolate("errors");
    write_config(&dir);
    let (_state, app, token) = test_app();

    let (status, body) = send(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({ "action": "add", "profile": { "name": "   ", "rename_from": "alpha" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "missing_name");
    assert!(!body["message"].as_str().unwrap_or("").is_empty(), "visible reason: {body}");

    let (status, body) = send(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({ "action": "add", "profile": { "name": "bad\nname", "rename_from": "alpha" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_name");
    assert!(body["message"].as_str().unwrap_or("").contains("not allowed"), "{body}");

    let (status, body) = send(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({ "action": "add", "profile": { "name": "beta", "rename_from": "alpha" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "name_conflict");
    assert!(body["message"].as_str().unwrap_or("").contains("already exists"), "{body}");

    let reloaded = Config::load(&dir.join("config.toml")).unwrap();
    let names: Vec<&str> = reloaded.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta"], "refused saves leave the file unchanged");
}
