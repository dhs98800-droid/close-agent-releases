//! v3.2 — GUI/status HTTP surface for sandbox capability, permission presets,
//! approval policy and project trust (and the new Settings panel asset).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_state() -> (axum::Router, String) {
    let home = std::env::temp_dir().join(format!("close_v32_sandbox_api_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v32_sandbox_db_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let db = close_gui::db::Db::open_at(&dir.join("test.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state), token)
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
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    body: &str,
    token: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn sandbox_status_endpoint_is_honest_and_matches_core() {
    let _guard = SERIAL.lock().await;
    let (app, token) = temp_state();
    let (status, body) = get_json(&app, "/api/sandbox/status", &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["capability"].as_str(),
        Some(close_core::sandbox::capability().as_str()),
        "{body}"
    );
    assert_eq!(body["kernel"].as_bool(), Some(close_core::sandbox::capability() == close_core::sandbox::Capability::Kernel));
    assert_eq!(body["trust"], "untrusted");
    assert_eq!(body["approval_policy"], "ask");
    assert_eq!(body["catalog"]["options"].as_array().unwrap().len(), 3);
    let danger = body["catalog"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == "danger-full-access")
        .unwrap();
    assert_eq!(danger["available"], false);
    #[cfg(target_os = "macos")]
    {
        assert_eq!(body["capability"], "kernel");
        assert_eq!(body["runner"], concat!("seat", "belt"));
        assert_eq!(body["enforcement"], "full");
    }
    let (status2, body2) = get_json(&app, "/api/permissions/presets", &token).await;
    assert_eq!(status2, StatusCode::OK);
    assert_eq!(body2["catalog"]["options"], body["catalog"]["options"]);
}

#[tokio::test]
async fn preset_trust_and_approval_endpoints_enforce_the_matrix() {
    let _guard = SERIAL.lock().await;
    let (app, token) = temp_state();
    // Untrusted project: danger request downgraded with explicit notice.
    let (status, body) = post_json(
        &app,
        "/api/permissions/preset",
        r#"{"preset":"danger-full-access"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["resolution"]["requested"], "danger-full-access");
    assert_eq!(body["resolution"]["preset"], "workspace-write");
    assert!(body["resolution"]["downgrade"]["message"].as_str().unwrap().contains("untrusted"), "{body}");
    assert_eq!(body["status"]["mode"], "workspace");
    assert_eq!(body["status"]["approval_policy"], "ask");
    // Trust the project, then the danger preset becomes selectable.
    let (status, body) = post_json(&app, "/api/project/trust", r#"{"trust":"trusted"}"#, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["trust"], "trusted");
    assert_eq!(body["status"]["trust"], "trusted");
    let (_, status_now) = get_json(&app, "/api/sandbox/status", &token).await;
    assert_eq!(status_now["trust"], "trusted");
    let danger = status_now["catalog"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == "danger-full-access")
        .unwrap();
    assert_eq!(danger["available"], true);
    let (status, body) = post_json(
        &app,
        "/api/permissions/preset",
        r#"{"preset":"danger-full-access"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["resolution"]["preset"], "danger-full-access");
    assert_eq!(body["resolution"]["sandbox"], "danger-full-access");
    assert_eq!(body["resolution"]["approval"], "never");
    assert_eq!(body["status"]["mode"], "danger");
    assert_eq!(body["status"]["approval_policy"], "never");
    // Approval policy endpoint (persisted default).
    let (status, body) = post_json(
        &app,
        "/api/permissions/approval",
        r#"{"approval_policy":"ask"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["approval_policy"], "ask");
    assert_eq!(body["status"]["approval_policy"], "ask");
    // Invalid inputs are readable 400s and write nothing.
    let (status, body) = post_json(&app, "/api/permissions/preset", r#"{"preset":"custom"}"#, &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "permission_reserved_name", "{body}");
    let (status, body) = post_json(&app, "/api/permissions/approval", r#"{"approval_policy":"sometimes"}"#, &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_approval_policy", "{body}");
    let (status, body) = post_json(&app, "/api/project/trust", r#"{"trust":"maybe"}"#, &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_trust", "{body}");
    // Live-session preset switch writes the session override without touching config.
    let (status, body) = post_json(
        &app,
        "/api/permissions/preset",
        r#"{"preset":"read-only","session_id":"gui-sess-v32"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["resolution"]["preset"], "read-only");
    assert_eq!(
        close_core::sandbox_policy::session_mode_override("gui-sess-v32"),
        Some(close_core::sandbox::SandboxMode::ReadOnly)
    );
    close_core::sandbox_policy::clear_session("gui-sess-v32");
    close_core::permissions::clear_session_permissions("gui-sess-v32");
}

#[tokio::test]
async fn settings_view_carries_the_sandbox_status_and_panel_asset_is_served() {
    let _guard = SERIAL.lock().await;
    let (app, token) = temp_state();
    let (status, view) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["sandbox_capability"].as_str(), Some(close_core::sandbox::capability().as_str()));
    assert_eq!(view["permission_presets"].as_array().unwrap().len(), 3);
    assert_eq!(view["approval_policy"], "ask");
    assert!(view["default_preset"].is_string());
    assert!(view["current_preset"].is_string());
    assert!(view["sandbox_trust"].is_string());
    #[cfg(target_os = "macos")]
    {
        assert_eq!(view["sandbox_capability"], "kernel");
        assert_eq!(view["sandbox_runner"], concat!("seat", "belt"));
        assert_eq!(view["sandbox_enforcement"], "full");
    }
    // The new panel script is embedded, served without API auth, and loaded by index.html.
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/permission-panel.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "permission-panel.js must be served");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let js = String::from_utf8_lossy(&bytes);
    assert!(js.contains("ClosePermissionPanel"), "served script must be the permission panel");
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&bytes);
    assert!(html.contains("permission-panel.js"), "index.html must load the panel");
    assert!(html.contains("set-permission-panel"), "index.html must contain the panel container");
}
