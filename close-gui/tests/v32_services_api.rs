//! v3.2 service tree + profile HMR API tests on the real axum router.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::dto::ChatRequest;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, serde_json::Value, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json, text)
}

async fn send_json_body(
    app: &axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value, String) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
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
    let text = String::from_utf8_lossy(&bytes).to_string();
    let json = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    (status, json, text)
}

#[tokio::test]
async fn services_api_profile_reload_and_frontend_asset_end_to_end() {
    // Isolate config + data roots for this process.
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));

    let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&data.join("v32.db")).unwrap();
    let token = "v32-services-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx.clone(),
        db,
        token.clone(),
    ));
    spawn_runtime(state.clone(), command_rx);
    let app = router(state);

    // --- auth is enforced for /api/services --------------------------------
    let (status, _, _) = send(&app, "GET", "/api/services", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "services API must require the API token");

    // --- GET /api/services --------------------------------------------------
    // The runtime worker builds the shared tool registry on its own thread and
    // installs it into the service tree; wait for that wiring to settle.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (mut status, mut body, mut raw) = send(&app, "GET", "/api/services", Some(&token)).await;
    loop {
        let ready = body["services"]
            .as_array()
            .map(|arr| {
                arr.iter().any(|s| {
                    s["name"] == "tools"
                        && s["provider"].as_str().unwrap_or("").contains("runtime:tools")
                        && s["detail"]["tool_count"].as_u64().unwrap_or(0) >= 47
                })
            })
            .unwrap_or(false);
        if ready || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        (status, body, raw) = send(&app, "GET", "/api/services", Some(&token)).await;
    }
    assert_eq!(status, StatusCode::OK, "GET /api/services failed: {raw}");
    let names: Vec<String> = body["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    for required in ["provider", "tools", "sandbox", "storage", "approval", "mcp", "plugins"] {
        assert!(names.contains(&required.to_string()), "missing service {required}: {names:?}");
    }
    let plugins = body["plugins"].as_array().unwrap();
    let plugin_state = |id: &str| -> Option<String> {
        plugins
            .iter()
            .find(|p| p["id"] == id)
            .and_then(|p| p["state"].as_str().map(str::to_string))
    };
    assert_eq!(plugin_state("service-mcp").as_deref(), Some("active"));
    assert_eq!(plugin_state("service-tools").as_deref(), Some("active"));
    assert!(body["profile"]["ok"].as_bool().unwrap_or(false));
    assert_eq!(body["profile"]["profile"], "default");
    assert!(body["hmr"]["interval_ms"].is_u64());
    assert!(body["hmr"]["running"].is_boolean());
    assert!(body["event_names"].as_array().is_some());
    // The live tool registry installed by the shared tool surface is visible.
    let tools_entry = body["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "tools")
        .unwrap();
    assert!(
        tools_entry["detail"]["tool_count"].as_u64().unwrap_or(0) >= 47,
        "tools detail: {tools_entry}"
    );
    assert!(tools_entry["provider"].as_str().unwrap().contains("runtime:tools"));

    // --- layered profile + HMR through POST /api/profile/reload ------------
    let prof_dir = home.join("profiles/default");
    std::fs::create_dir_all(&prof_dir).unwrap();
    std::fs::write(
        prof_dir.join("profile.toml"),
        "[profile]\nname = \"default\"\nbundles = [\"@close/base\"]\n",
    )
    .unwrap();
    let patch = prof_dir.join("close.patch.toml");
    std::fs::write(
        &patch,
        "[[patch]]\nid = \"service-mcp\"\nname = \"@close/mcp\"\ndisabled = true\n",
    )
    .unwrap();
    let (status, reload, raw) = send(&app, "POST", "/api/profile/reload", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "reload failed: {raw}");
    assert_eq!(reload["ok"], true);
    assert_eq!(reload["event"]["profile"], "default");
    assert_eq!(reload["event"]["ok"], true);
    let (status, body, raw) = send(&app, "GET", "/api/services", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    let plugins = body["plugins"].as_array().unwrap().clone();
    assert!(
        !plugins.iter().any(|p| p["id"] == "service-mcp"),
        "disabled service-mcp row must unmount the plugin: {plugins:?}"
    );
    let names: Vec<String> = body["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(!names.contains(&"mcp".to_string()), "mcp service must be withdrawn: {names:?}");
    let row = body["profile"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "service-mcp")
        .unwrap();
    assert_eq!(row["disabled"], true);

    // Re-enable through the patch -> reload mounts the plugin again.
    std::fs::write(
        &patch,
        "[[patch]]\nid = \"service-mcp\"\nname = \"@close/mcp\"\ndisabled = false\n",
    )
    .unwrap();
    let (status, reload, raw) = send(&app, "POST", "/api/profile/reload", Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert_eq!(reload["ok"], true);
    let (status, body, _) = send(&app, "GET", "/api/services", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    let plugins = body["plugins"].as_array().unwrap();
    assert!(plugins
        .iter()
        .any(|p| p["id"] == "service-mcp" && p["state"] == "active"));

    // --- plugin manager toggle through the API ----------------------------
    let (status, body, raw) = send_json_body(
        &app,
        "POST",
        "/api/services/plugin/toggle",
        &token,
        serde_json::json!({ "id": "service-mcp", "name": "@close/mcp", "enabled": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "toggle disable failed: {raw}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["changed"], true);
    assert_eq!(body["enabled"], false);
    let (status, body, _) = send(&app, "GET", "/api/services", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !body["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "service-mcp"),
        "toggle disable must unmount service-mcp immediately"
    );
    let row = body["profile"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "service-mcp")
        .unwrap();
    assert_eq!(row["disabled"], true);
    // Toggle back on: mounts and becomes active again.
    let (status, body, raw) = send_json_body(
        &app,
        "POST",
        "/api/services/plugin/toggle",
        &token,
        serde_json::json!({ "id": "service-mcp", "name": "@close/mcp", "enabled": true }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "toggle enable failed: {raw}");
    assert_eq!(body["ok"], true);
    let (status, body, _) = send(&app, "GET", "/api/services", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == "service-mcp" && p["state"] == "active"));
    // Unknown row: 422 with an explanation.
    let (status, body, _) = send_json_body(
        &app,
        "POST",
        "/api/services/plugin/toggle",
        &token,
        serde_json::json!({ "id": "no-such-row", "enabled": false }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["ok"], false);

    // Malformed patch -> 422, previous composition stays active.
    std::fs::write(&patch, "[[patch]]\nid = 7\n").unwrap();
    let (status, body, raw) = send(&app, "POST", "/api/profile/reload", Some(&token)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "expected 422: {raw}");
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap_or("").len() > 0);
    let (status, body, _) = send(&app, "GET", "/api/services", Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["hmr"]["last_error"].as_str().is_some());
    let plugins = body["plugins"].as_array().unwrap();
    assert!(plugins.iter().any(|p| p["id"] == "service-mcp"), "last good stays mounted");
    // HMR counters advanced.
    assert!(body["hmr"]["reloads"].as_u64().unwrap_or(0) >= 2);
    assert!(body["hmr"]["failures"].as_u64().unwrap_or(0) >= 1);

    // --- static frontend asset ---------------------------------------------
    let (status, _, js) = send(&app, "GET", "/services-panel.js", None).await;
    assert_eq!(status, StatusCode::OK, "services-panel.js must be served without a token");
    assert!(js.contains("loadServicesPanel"));
    let (status, _, html) = send(&app, "GET", "/", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("data-tab=\"services\""));
    assert!(html.contains("src=\"services-panel.js\""));
    // Silence unused import warning if ChatRequest isn't used.
    let _ = std::mem::size_of::<ChatRequest>();
}
