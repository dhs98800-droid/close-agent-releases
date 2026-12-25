//! v3.0.6 — the judge deadline is a SETTING, and it round-trips.
//!
//! The gate's fallback (close-core/tests/v306_approval_fallback.rs) is only
//! reachable if the deadline can be raised: on a local model 2 s is a coin flip,
//! and a user whose judge needs 6 s must be able to say so. This pins the
//! transport half:
//!
//! 1. `GET /api/settings` carries the field with the documented default;
//! 2. a save lands, and `Config::load_auto` — exactly what a turn reads when it
//!    builds the AgentConfig — sees it without a restart;
//! 3. 0 means the documented default and is stored as written;
//! 4. a negative, a word and a value above the ceiling are readable 400s and
//!    nothing is clamped or stored.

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

fn temp_state() -> (Arc<ServerState>, axum::Router, String) {
    let home = std::env::temp_dir().join("close_v306_judge_home");
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::remove_file(home.join("config.toml"));
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v306_judge_db_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let db = close_gui::db::Db::open_at(&dir.join("test.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    (state, app, token)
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
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
    )
}

/// What the NEXT turn would use: the worker reads exactly this when it builds
/// an AgentConfig, so "no restart needed" is this read.
fn next_turn_ms() -> u64 {
    close_core::config::Config::load_auto().tools.judge_timeout_ms
}

#[tokio::test]
async fn the_judge_deadline_round_trips_and_reaches_the_next_turn() {
    let _serial = SERIAL.lock().await;
    let (_state, app, token) = temp_state();

    // 1. present, with the documented default.
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["judge_timeout_ms"], 2000, "default is 2 s: {s}");

    // 2. saved, echoed, and visible to the next turn without a restart.
    let (st, body) = post_json(&app, "/api/settings", r#"{"judge_timeout_ms":750}"#, &token).await;
    assert_eq!(st, StatusCode::OK, "save failed: {body}");
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["judge_timeout_ms"], 750);
    assert_eq!(next_turn_ms(), 750, "the next turn must see the new deadline");

    // 3. zero is stored as written and means the documented default.
    let (st, body) = post_json(&app, "/api/settings", r#"{"judge_timeout_ms":0}"#, &token).await;
    assert_eq!(st, StatusCode::OK, "save 0 failed: {body}");
    assert_eq!(get_json(&app, "/api/settings", &token).await["judge_timeout_ms"], 0);
    assert_eq!(next_turn_ms(), 0, "0 means the default, and it is stored");
    assert_eq!(
        close_core::intercept::judge_timeout(0),
        std::time::Duration::from_millis(2000),
        "0 must resolve to the documented default, not to 1 ms"
    );

    // Back to a finite value for the refusal cases.
    let (st, _) = post_json(&app, "/api/settings", r#"{"judge_timeout_ms":750}"#, &token).await;
    assert_eq!(st, StatusCode::OK);

    // 4. readable refusals, and NOTHING is clamped or stored.
    for (body, needle) in [
        (r#"{"judge_timeout_ms":-5}"#, "负数"),
        (r#"{"judge_timeout_ms":"abc"}"#, "整数"),
        (r#"{"judge_timeout_ms":60001}"#, "60"),
    ] {
        let (st, payload) = post_json(&app, "/api/settings", body, &token).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body} must be refused, got {payload}");
        let message = payload["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(needle),
            "the refusal for {body} must explain itself ({needle}): {payload}"
        );
        assert_eq!(
            get_json(&app, "/api/settings", &token).await["judge_timeout_ms"],
            750,
            "a refused value must not be stored: {body}"
        );
        assert_eq!(next_turn_ms(), 750, "a refused value must not reach a turn");
    }

    // The boundary itself is accepted.
    let (st, body) = post_json(&app, "/api/settings", r#"{"judge_timeout_ms":60000}"#, &token).await;
    assert_eq!(st, StatusCode::OK, "60 s exactly must be accepted: {body}");
    assert_eq!(get_json(&app, "/api/settings", &token).await["judge_timeout_ms"], 60000);
}

/// The pane half: the field exists and is wired to the payload key.
#[test]
fn the_pane_has_a_judge_timeout_field() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let html = std::fs::read_to_string(root.join("index.html")).expect("index.html");
    assert!(
        html.contains(r#"id="set-judge-timeout""#),
        "the Safety pane must carry the judge deadline field"
    );
    let shell = std::fs::read_to_string(root.join("app-shell.js")).expect("app-shell.js");
    assert!(
        shell.contains("judge_timeout_ms"),
        "the pane must send the payload key the server validates"
    );
    let core = std::fs::read_to_string(root.join("app-core.js")).expect("app-core.js");
    // v4.0.0: the label lives in the string catalog (i18n-core.js); the
    // binding stays in app-core.js.
    let strings = std::fs::read_to_string(root.join("i18n-core.js")).expect("i18n-core.js");
    assert!(
        core.contains("set-judge-timeout") && strings.contains("set.judge.timeout"),
        "the field needs a binding and a label"
    );
}
