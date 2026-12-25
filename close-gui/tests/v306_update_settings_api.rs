//! v3.0.6 — the automatic-update switch is on the HTTP settings surface too.
//!
//! `close settings set` is covered by `close-cli/tests/v306_update_settings.rs`;
//! this file covers the other two thirds of the same contract: `GET` and
//! `POST /api/settings` (which the GUI pane calls), the readable refusals, and
//! the fact that what was saved is what the NEXT turn — and the next process —
//! reads back through `Config::load_auto`.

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
    let home = std::env::temp_dir().join(format!("close_v306_update_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::remove_var("CLOSE_UPDATE_PUBKEYS");
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v306_update_db_{}", std::process::id()));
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

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> serde_json::Value {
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
    assert_eq!(resp.status(), StatusCode::OK, "GET {uri}");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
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
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

/// What the next turn (and the next process) reads — not the in-memory copy.
fn stored() -> close_core::update::UpdateConfig {
    close_core::config::Config::load_auto().update
}

/// The pane and the API must name the same things. No browser needed: the four
/// controls the payload is built from have to exist in index.html, be bound in
/// app-core.js, and be posted by app-shell.js under the documented JSON keys.
/// This is the cheap half of "the GUI can turn it off" — the HTTP half is the
/// two tests below.
#[test]
fn the_settings_pane_has_the_controls_the_api_reads() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let html = std::fs::read_to_string(root.join("index.html")).expect("index.html");
    let core = std::fs::read_to_string(root.join("app-core.js")).expect("app-core.js");
    // v4.0.0: the UI string catalog lives in i18n-core.js (nine-locale split).
    let strings = std::fs::read_to_string(root.join("i18n-core.js")).expect("i18n-core.js");
    let shell = std::fs::read_to_string(root.join("app-shell.js")).expect("app-shell.js");

    for id in [
        "set-auto-update",
        "set-update-hours",
        "set-update-source",
        "set-update-pubkey",
        "set-update-key-hint",
    ] {
        assert!(html.contains(&format!("id=\"{id}\"")), "{id} is missing from index.html");
        assert!(
            core.contains(&format!("document.getElementById(\"{id}\")")),
            "{id} is not bound in app-core.js"
        );
    }
    for key in ["update_enabled", "update_check_hours", "update_source", "update_pubkey"] {
        assert!(
            shell.contains(&format!("{key}:")),
            "app-shell.js does not post {key}"
        );
    }
    // The two bilingual blocks must both carry the new labels, or the pane shows
    // a key name in one language.
    assert!(strings.contains("\"set.autoUpdate\""), "the label is not translated");
    assert_eq!(
        strings.matches("\"set.autoUpdate\":").count(),
        2,
        "one label per language block (en + zh)"
    );
}

#[tokio::test]
async fn the_update_settings_round_trip_over_http_and_survive_a_reload() {
    let _serial = SERIAL.lock().await;
    let (app, token) = temp_state();

    // 1. Out of the box: ON, 6 h, no source, no key.
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["update_enabled"], true, "the pane must show the switch ON");
    assert_eq!(s["update_check_hours"], 6);
    assert_eq!(s["update_source"], "");
    assert_eq!(s["update_trusted_keys"], 0);

    // 2. A save really lands.
    let key = "b".repeat(64);
    let body = format!(
        r#"{{"update_enabled":false,"update_check_hours":12,
             "update_source":"https://dl.example.com/latest.json","update_pubkey":"{key}"}}"#
    );
    let (st, payload) = post_json(&app, "/api/settings", &body, &token).await;
    assert_eq!(st, StatusCode::OK, "save: {payload}");

    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["update_enabled"], false);
    assert_eq!(s["update_check_hours"], 12);
    assert_eq!(s["update_source"], "https://dl.example.com/latest.json");
    assert_eq!(s["update_trusted_keys"], 1, "the key was written to the trust anchor file");
    assert_eq!(s["update_key_prefix"], "bbbbbbbbbbbb", "a prefix, never the whole key");

    // 3. ...and a fresh load of the file agrees: this is what a restart reads.
    let cfg = stored();
    assert!(!cfg.enabled, "OFF survives the restart");
    assert_eq!(cfg.interval_hours(), 12);
    assert_eq!(cfg.source_label(), "https://dl.example.com/latest.json");
    let keys = close_core::update::trusted_keys();
    assert_eq!(keys, vec![key.clone()], "the loader sees exactly the key the API stored");

    // 4. Back on again, with the default cadence.
    let (st, _) = post_json(&app, "/api/settings", r#"{"update_enabled":true,"update_check_hours":0}"#, &token).await;
    assert_eq!(st, StatusCode::OK);
    let cfg = stored();
    assert!(cfg.enabled);
    assert_eq!(cfg.interval_hours(), 6);
}

#[tokio::test]
async fn a_bad_value_is_a_readable_400_and_nothing_is_written() {
    let _serial = SERIAL.lock().await;
    let (app, token) = temp_state();

    // A cadence above the ceiling: named field, the limit in the sentence.
    let (st, payload) = post_json(&app, "/api/settings", r#"{"update_check_hours":200}"#, &token).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{payload}");
    let msg = payload["message"].as_str().unwrap_or_default();
    assert!(msg.contains("168"), "the refusal names the ceiling: {msg}");
    assert_eq!(get_json(&app, "/api/settings", &token).await["update_check_hours"], 6);
    assert_eq!(stored().interval_hours(), 6, "and the file was not touched");

    // A word where hours belong: also a 400, not a serde 422.
    let (st, payload) = post_json(&app, "/api/settings", r#"{"update_check_hours":"daily"}"#, &token).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{payload}");
    assert!(payload["message"].as_str().unwrap_or_default().contains("whole hours"));

    // A source the updater cannot use.
    let (st, payload) = post_json(&app, "/api/settings", r#"{"update_source":"ftp://nope"}"#, &token).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{payload}");
    assert!(payload["message"].as_str().unwrap_or_default().contains("https://"));
    assert_eq!(stored().source_label(), "");

    // A key that is not a 64-hex ed25519 public key.
    let (st, payload) = post_json(&app, "/api/settings", r#"{"update_pubkey":"nope"}"#, &token).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{payload}");
    assert!(payload["message"].as_str().unwrap_or_default().contains("64 hex"));
    assert_eq!(get_json(&app, "/api/settings", &token).await["update_trusted_keys"], 0);
}
