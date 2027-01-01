//! v5.3.1 — the GUI dictionary endpoints, end to end.
//!
//! The GUI offers the same four operations on the interface dictionary as
//! the CLI (`close lang`) and the TUI (`/language`): view the current
//! dictionary, export the built-in English catalogue, import a dictionary of
//! another language, and restore English. This suite drives the real router.
//!
//! The non-English text is BUILT AT RUNTIME from code points and written into
//! a temporary directory, so nothing non-English is committed. The tests run
//! against an isolated `CLOSE_CODE_HOME`, so the real user configuration
//! folder is never touched.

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

/// A temporary configuration root plus the router that serves the API.
struct Sandbox {
    home: std::path::PathBuf,
    app: axum::Router,
    token: String,
}

fn temp_state(label: &str) -> Sandbox {
    let home = std::env::temp_dir().join(format!(
        "close_v531_i18n_{label}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).expect("the temporary home is created");
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::remove_var("CLOSE_I18N_FILE");
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!(
        "close_v531_i18n_db_{label}_{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let db = close_gui::db::Db::open_at(&dir.join("test.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    Sandbox {
        home,
        app: router(state),
        token,
    }
}

impl Sandbox {
    fn store(&self) -> std::path::PathBuf {
        self.home.join("i18n")
    }
}

async fn get(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, serde_json::Value) {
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
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

async fn post(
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
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, value)
}

/// Non-English text, built at runtime so the repository stays ASCII.
fn other_language_text() -> String {
    [0x8BF7u32, 0x95EEu32, 0x8BD5u32]
        .iter()
        .map(|cp| char::from_u32(*cp).expect("a valid scalar value"))
        .collect()
}

#[tokio::test]
async fn the_status_reports_the_built_in_english_dictionary() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("status");
    let (status, body) = get(&sandbox.app, "/api/i18n/status", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["active"], false);
    assert_eq!(body["source"], "builtin");
    assert_eq!(body["name"], "English");
    assert_eq!(body["locale"], "en");
    assert_eq!(body["fallback"], "en");
    assert_eq!(body["schema"], 1);
    assert!(body["english_keys"].as_u64().unwrap() > 1000);
    assert!(body["installed"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn the_bootstrap_serves_the_effective_english_strings() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("bootstrap");
    let (status, body) = get(&sandbox.app, "/api/i18n/bootstrap", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["locale"], "en");
    let strings = body["strings"].as_object().expect("the bootstrap carries strings");
    assert!(strings.len() > 1000);
    for key in ["app.title", "i18n.export", "i18n.import", "i18n.reset"] {
        assert!(strings.contains_key(key), "the bootstrap is missing {key}");
    }
    for (key, value) in strings {
        let text = value.as_str().unwrap_or_default();
        assert!(!text.trim().is_empty(), "{key} has no text");
    }
}

#[tokio::test]
async fn the_export_serves_the_built_in_english_catalogue() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("export");
    let resp = sandbox
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/i18n/export")
                .header("authorization", format!("Bearer {}", sandbox.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).expect("the export is UTF-8");
    assert!(text.contains("\"schema\": 1"));
    assert!(text.contains("\"locale\": \"en\""));
    assert!(
        text.is_ascii(),
        "the built-in English catalogue must be plain ASCII"
    );
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("the export is JSON");
    assert!(parsed["strings"].as_object().unwrap().len() > 1000);
}

#[tokio::test]
async fn an_imported_dictionary_becomes_active_and_the_reset_brings_english_back() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("import");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"fallback\":\"en\",\"strings\":{{\"app.title\":\"{other}\"}}}}"
    );
    let request = format!(
        "{{\"name\":\"custom\",\"activate\":true,\"dictionary\":{body}}}"
    );

    let (status, response) = post(&sandbox.app, "/api/i18n/import", &request, &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["ok"], true);
    assert_eq!(response["name"], "custom");
    assert_eq!(response["enabled"], true);
    assert!(sandbox.store().join("custom.json").is_file());
    assert!(sandbox.store().join("active").is_file());

    // View: the imported dictionary is the active one.
    let (status, view) = get(&sandbox.app, "/api/i18n/status", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["active"], true);
    assert_eq!(view["source"], "active");
    assert_eq!(view["name"], "Other language");
    assert_eq!(view["locale"], "xx");
    assert_eq!(view["installed"].as_array().unwrap().len(), 1);

    // The bootstrap now serves the imported text for the key it defines, and
    // the English text for every key it omits.
    let (status, boot) = get(&sandbox.app, "/api/i18n/bootstrap", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    let strings = boot["strings"].as_object().expect("the bootstrap carries strings");
    assert_eq!(
        strings.get("app.title").and_then(|v| v.as_str()),
        Some(other.as_str()),
        "the imported text must win for the key it defines"
    );
    assert_eq!(
        strings.get("i18n.export").and_then(|v| v.as_str()),
        Some("Export English"),
        "a key the dictionary omits must fall back to English"
    );

    // Restore English.
    let (status, response) = post(&sandbox.app, "/api/i18n/reset", "{}", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["ok"], true);
    assert_eq!(response["active"], false);
    assert!(
        sandbox.store().join("custom.json").is_file(),
        "the installed dictionary must stay installed"
    );

    let (_status, boot) = get(&sandbox.app, "/api/i18n/bootstrap", &sandbox.token).await;
    let strings = boot["strings"].as_object().expect("the bootstrap carries strings");
    assert_eq!(
        strings.get("app.title").and_then(|v| v.as_str()),
        Some("Close Agent"),
        "the reset must bring the built-in English back"
    );
}

#[tokio::test]
async fn an_installed_dictionary_can_be_enabled_again_by_name() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("activate");
    let other = other_language_text();
    let body = format!(
        "{{\"schema\":1,\"locale\":\"xx\",\"name\":\"Other language\",\"strings\":{{\"app.title\":\"{other}\"}}}}"
    );
    let request = format!(
        "{{\"name\":\"custom\",\"activate\":false,\"dictionary\":{body}}}"
    );
    let (status, response) = post(&sandbox.app, "/api/i18n/import", &request, &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["enabled"], false, "the import must not enable it");

    let (status, view) = get(&sandbox.app, "/api/i18n/status", &sandbox.token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["active"], false);

    let (status, response) = post(
        &sandbox.app,
        "/api/i18n/activate",
        "{\"name\":\"custom\"}",
        &sandbox.token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["active"], true);
    assert_eq!(response["name"], "Other language");
}

#[tokio::test]
async fn a_bad_dictionary_is_refused_and_the_interface_stays_english() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("bad");
    let request = "{\"name\":\"bad\",\"dictionary\":{\"schema\":2,\"strings\":{\"a\":\"b\"}}}";
    let (status, response) = post(&sandbox.app, "/api/i18n/import", request, &sandbox.token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["ok"], false);
    assert!(
        !sandbox.store().join("active").exists(),
        "a refused dictionary must not be enabled"
    );

    let (_status, view) = get(&sandbox.app, "/api/i18n/status", &sandbox.token).await;
    assert_eq!(view["active"], false);
    assert_eq!(view["name"], "English");
}

#[tokio::test]
async fn an_unknown_dictionary_name_is_refused() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("unknown");
    let (status, response) = post(
        &sandbox.app,
        "/api/i18n/activate",
        "{\"name\":\"nope\"}",
        &sandbox.token,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(response["ok"], false);
}

#[tokio::test]
async fn the_endpoints_need_the_api_token() {
    let _guard = SERIAL.lock().await;
    let sandbox = temp_state("auth");
    let resp = sandbox
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/i18n/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(
        resp.status() == StatusCode::UNAUTHORIZED || resp.status() == StatusCode::FORBIDDEN,
        "the dictionary endpoints must be protected, got {}",
        resp.status()
    );
}