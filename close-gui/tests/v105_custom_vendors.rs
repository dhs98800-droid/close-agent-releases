//! End-to-end user vendor preset coverage through the real authenticated router.

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn test_app(
    config_home: &std::path::Path,
) -> (
    axum::Router,
    String,
    tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
) {
    std::env::set_var("CLOSE_CODE_HOME", config_home);
    let data = config_home.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let initial = close_core::config::Config {
        model: Some(close_core::config::ModelConfig::default()),
        ..close_core::config::Config::default()
    };
    initial.save(&config_home.join("config.toml")).unwrap();

    let (event_tx, _) = broadcast::channel::<AgentEvent>(32);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&config_home.join("test.db")).unwrap();
    let token = "vendor-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state), token, command_rx)
}

async fn request(
    app: &axum::Router,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value, String) {
    let raw = body.map(|b| b.to_string()).unwrap_or_default();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(raw))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({ "raw": text }));
    (status, json, text)
}

#[tokio::test]
async fn custom_vendor_drives_profiles_reasoning_persistence_and_safe_delete() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let (app, token, _command_rx) = test_app(dir.path());
    let preset = serde_json::json!({
        "id": "acme",
        "label": "Acme AI",
        "hosts": ["API.ACME.example/v1"],
        "kind": "cloud",
        "wire": "openai",
        "context_window": 222000,
        "vision": true,
        "default_effort": "low",
        "efforts": ["high", "low"]
    });

    let (status, created, _) = request(
        &app,
        &token,
        "POST",
        "/api/vendors",
        Some(serde_json::json!({
            "action": "add", "vendor": preset
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["ok"], true);

    let (status, catalog, catalog_text) = request(&app, &token, "GET", "/api/vendors", None).await;
    assert_eq!(status, StatusCode::OK);
    let entry = catalog["vendors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "acme")
        .unwrap();
    assert_eq!(entry["custom"], true);
    assert_eq!(entry["efforts"], serde_json::json!(["low", "high"]));
    assert_eq!(entry["hosts"], serde_json::json!(["api.acme.example/v1"]));
    assert!(
        !catalog_text.contains("secret"),
        "vendor catalog must never contain credentials"
    );

    let (status, added, _) = request(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({
            "action": "add",
            "profile": {
                "name": "acme-model", "vendor": "acme", "base_url": "https://api.acme.example/v1",
                "model": "acme-reasoner", "api_key": "secret"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{added}");

    let (_, profiles, _) = request(&app, &token, "GET", "/api/profiles", None).await;
    let profile = profiles["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "acme-model")
        .unwrap();
    assert_eq!(profile["effort"], "low");
    assert_eq!(profile["context_window"], 222000);
    assert_eq!(profile["vision"], true);
    assert_ne!(profile["api_key"], "secret");

    let (_, reasoning, _) = request(&app, &token, "GET", "/api/reasoning?session_id=", None).await;
    assert_eq!(reasoning["detected_wire"], "openai");
    assert_eq!(reasoning["thinking_wire"], "openai");
    assert_eq!(reasoning["effort"], "low");
    assert_eq!(reasoning["efforts"], serde_json::json!(["low", "high"]));

    let (status, rejected, _) = request(
        &app,
        &token,
        "POST",
        "/api/profiles",
        Some(serde_json::json!({
            "action": "add", "profile": { "name": "acme-model", "effort": "medium" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(rejected["error"], "invalid_effort");
    let (_, reasoning, _) = request(&app, &token, "GET", "/api/reasoning?session_id=", None).await;
    assert_eq!(
        reasoning["effort"], "low",
        "a rejected update must not change the profile"
    );

    // A fresh parse proves this is persisted config, not merely process memory.
    let saved = close_core::config::Config::load(&dir.path().join("config.toml")).unwrap();
    assert_eq!(saved.vendors.len(), 1);
    assert_eq!(saved.profiles[0].effort.as_str(), "low");
    assert_eq!(
        saved.thinking_wire_for_profile(&saved.profiles[0]),
        "openai"
    );

    let (status, deleted, _) = request(
        &app,
        &token,
        "POST",
        "/api/vendors",
        Some(serde_json::json!({
            "action": "delete", "vendor": { "id": "acme" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(deleted["detached_profiles"], 1);
    let saved = close_core::config::Config::load(&dir.path().join("config.toml")).unwrap();
    assert!(saved.vendors.is_empty());
    assert_eq!(
        saved.profiles[0].thinking_wire, "openai",
        "delete must pin the existing profile's dialect"
    );

    let (_, catalog, _) = request(&app, &token, "GET", "/api/vendors", None).await;
    assert!(catalog["vendors"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["id"] != "acme"));
    let (_, reasoning, _) = request(&app, &token, "GET", "/api/reasoning?session_id=", None).await;
    assert_eq!(reasoning["detected_wire"], "openai");
    assert_eq!(reasoning["effort"], "low");
}

#[tokio::test]
async fn invalid_vendor_ids_and_unsupported_efforts_are_rejected_without_writes() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let (app, token, _command_rx) = test_app(dir.path());
    for preset in [
        serde_json::json!({"id":"openai", "label":"Shadow", "wire":"openai"}),
        serde_json::json!({"id":"acme", "label":"Acme", "wire":"openai", "efforts":["max"]}),
        serde_json::json!({"id":"Bad ID", "label":"Acme", "wire":"openai"}),
    ] {
        let (status, body, _) = request(
            &app,
            &token,
            "POST",
            "/api/vendors",
            Some(serde_json::json!({
                "action": "add", "vendor": preset
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"], "invalid_vendor");
    }
    let saved = close_core::config::Config::load(&dir.path().join("config.toml")).unwrap();
    assert!(saved.vendors.is_empty());
}
