//! v3.0.3 F1 — the turn ceiling is a SETTING, not a config-file secret.
//!
//! Four things are pinned here, in the order the requirement lists them:
//!
//! 1. `GET /api/settings` carries the field (default 30 minutes);
//! 2. a save really lands, and the NEXT turn sees it WITHOUT a restart — proven
//!    through `Config::load_auto`, which is exactly what the worker reads when it
//!    builds an AgentConfig per turn;
//! 3. 0 is a real value (no limit), not "unset";
//! 4. a negative and a word are a readable 400, and the stored value is left
//!    alone (no silent clamp). v5.3.1: the old 24-hour cap is gone, so a value
//!    above 24 h is accepted and stored as written.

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
    let home = std::env::temp_dir().join("close_v303_turn_cap_home");
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::remove_file(home.join("config.toml"));
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v303_db_{}", std::process::id()));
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

/// The value the NEXT turn would use. `run_one_task_blocking` reads exactly this
/// on every turn, so "no restart needed" is this read and not an opinion.
fn next_turn_secs() -> u64 {
    close_core::config::Config::load_auto().tools.max_turn_secs
}

#[tokio::test]
async fn the_turn_ceiling_round_trips_and_applies_to_the_next_turn() {
    let _serial = SERIAL.lock().await;
    let (_state, app, token) = temp_state();

    // 1. present, with the documented default of 30 minutes.
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["max_turn_secs"], 1800, "default is 30 minutes: {s}");

    // 2. saved, echoed, and visible to the next turn without a restart.
    let (st, body) = post_json(&app, "/api/settings", r#"{"max_turn_secs":3600}"#, &token).await;
    assert_eq!(st, StatusCode::OK, "save failed: {body}");
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["max_turn_secs"], 3600);
    assert_eq!(
        next_turn_secs(),
        3600,
        "the next turn must see the new ceiling without a restart"
    );

    // 3. zero is a value, not "unset".
    let (st, body) = post_json(&app, "/api/settings", r#"{"max_turn_secs":0}"#, &token).await;
    assert_eq!(st, StatusCode::OK, "save 0 failed: {body}");
    assert_eq!(get_json(&app, "/api/settings", &token).await["max_turn_secs"], 0);
    assert_eq!(next_turn_secs(), 0, "0 means no deadline, and it is stored");

    // Back to a finite ceiling for the refusal cases.
    let (st, _) = post_json(&app, "/api/settings", r#"{"max_turn_secs":3600}"#, &token).await;
    assert_eq!(st, StatusCode::OK);

    // 4. readable refusals, and NOTHING is clamped or stored.
    for (body, needle) in [
        (r#"{"max_turn_secs":-5}"#, "negative"),
        (r#"{"max_turn_secs":"abc"}"#, "whole number"),
    ] {
        let (st, payload) = post_json(&app, "/api/settings", body, &token).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body} must be refused, got {payload}");
        let message = payload["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(needle),
            "the refusal for {body} must explain itself ({needle}): {payload}"
        );
        assert_eq!(
            get_json(&app, "/api/settings", &token).await["max_turn_secs"],
            3600,
            "a refused value must not be stored: {body}"
        );
        assert_eq!(next_turn_secs(), 3600, "a refused value must not reach a turn");
    }

    // The old 24-hour cap is gone: values above it are accepted and stored
    // as written, and the next turn sees them.
    for secs in [86_400u64, 86_401, 604_800, 31_536_000] {
        let (st, body) = post_json(
            &app,
            "/api/settings",
            &format!(r#"{{"max_turn_secs":{secs}}}"#),
            &token,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::OK,
            "{secs} s must be accepted (no 24 h cap): {body}"
        );
        assert_eq!(
            get_json(&app, "/api/settings", &token).await["max_turn_secs"],
            secs
        );
        assert_eq!(next_turn_secs(), secs, "the next turn must see {secs} s");
    }
}

/// v3.0.3 F1, the pane half.
///
/// The backend round-trip is above; this pins the CONTROL the user asked for:
/// minutes, 0 = no limit, and a standing warning while it is 0. The front end
/// has no build step and no DOM runner here, so the assertions are on the
/// shipped files — the same contract the other UI suites use.
#[test]
fn the_pane_has_a_minutes_field_and_a_standing_no_limit_warning() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    let html = std::fs::read_to_string(root.join("index.html")).expect("index.html");
    assert!(
        html.contains(r#"id="set-max-turn-minutes""#),
        "the Safety pane must carry the turn-cap field"
    );
    assert!(
        html.contains(r#"id="set-max-turn-hint""#),
        "the field needs its own hint line"
    );
    // The hint is not a toast: it is a permanent line under the input.
    assert!(
        html.contains(r#"id="set-max-turn-hint" style="color: var(--err);""#),
        "the hint must be visible, not muted"
    );

    // The built-in UI catalogue is the English dictionary under lang/en.json.
    let core = std::fs::read_to_string(root.join("lang/en.json")).expect("lang/en.json");
    assert!(
        core.contains(
            "No limit: a turn can run for a long time, and the log carries one heartbeat every 10 minutes."
        ),
        "the exact sentence the requirement names"
    );
    assert!(
        core.contains("\"set.turnCap.hint\": \"No limit"),
        "the turn-cap hint must be in the catalogue"
    );

    let shell = std::fs::read_to_string(root.join("app-shell.js")).expect("app-shell.js");
    assert!(
        shell.contains("setMaxTurnHint.hidden = !unlimited;"),
        "the hint appears exactly when the field reads 0"
    );
    assert!(
        shell.contains("return Math.round(n * 60);"),
        "minutes go on the wire as seconds"
    );
    assert!(
        shell.contains("updateTurnCapHint();"),
        "the hint must be painted on load, not only after typing"
    );
}
