//! v1.0.126 contract tests — the approval card and the Safety pane.
//!
//! These are white-box on purpose: the frontend is plain JS with no build step,
//! so the "the control exists and is wired" half is a source assertion, and the
//! "the value really round-trips" half goes through the real HTTP handler.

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
    let home = std::env::temp_dir().join("close_v126_settings_home");
    let _ = std::fs::create_dir_all(&home);
    // A clean file per run: the test asserts what POST writes, not what a
    // previous run happened to leave.
    let _ = std::fs::remove_file(home.join("config.toml"));
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v126_db_{}", std::process::id()));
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

#[tokio::test]
async fn settings_expose_and_persist_the_approval_tier() {
    let _serial = SERIAL.lock().await;
    let (_state, app, token) = temp_state();

    let s = get_json(&app, "/api/settings", &token).await;
    assert!(s.get("intercept").is_some(), "intercept missing: {s}");
    assert!(s.get("intercept_effective").is_some(), "effective missing: {s}");
    assert!(s.get("intercept_source").is_some(), "source missing: {s}");
    assert!(s.get("judge_enabled").is_some());
    // v1.0.127: the judge is the turn's own model; there is no separate profile.
    assert!(s.get("judge_profile").is_none());
    assert!(s.get("judge_profiles").is_none());
    assert!(s.get("approval_timeout_secs").is_some());

    // The nine categories come from the backend table, not a copy in JS.
    let classes = s["risk_classes"].as_array().expect("risk_classes");
    assert_eq!(classes.len(), close_core::safety::RISK_CLASSES.len());
    for (i, c) in classes.iter().enumerate() {
        assert_eq!(c["id"], close_core::safety::RISK_CLASSES[i].id);
        assert_eq!(c["label"], close_core::safety::RISK_CLASSES[i].label);
    }

    // An unknown value normalises to smart, never to off.
    let (st, _) = post_json(
        &app,
        "/api/settings",
        r#"{"intercept":"definitely-not-a-tier","judge_enabled":false,"approval_timeout_secs":42}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["intercept"], "smart");
    assert_eq!(s["intercept_effective"], "smart");
    assert_eq!(s["intercept_source"], "explicit");
    assert_eq!(s["judge_enabled"], false);
    assert_eq!(s["approval_timeout_secs"], 42);

    // `auto` follows the sandbox: danger ⇒ off, and the UI is told so.
    let (st, _) = post_json(
        &app,
        "/api/settings",
        r#"{"intercept":"auto","sandbox":"danger"}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let s = get_json(&app, "/api/settings", &token).await;
    assert_eq!(s["intercept"], "auto");
    assert_eq!(s["intercept_source"], "sandbox");
    assert_eq!(s["intercept_effective"], "off");

    // Leave the sandbox explicit so a later render shows a safe tier.
    let (st, _) = post_json(
        &app,
        "/api/settings",
        r#"{"intercept":"smart","sandbox":"workspace"}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        get_json(&app, "/api/settings", &token).await["intercept_effective"],
        "smart"
    );
}

#[test]
fn the_safety_pane_has_every_control_and_no_dead_confirm_string() {
    let web = |name: &str| {
        std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("web")
                .join(name),
        )
        .unwrap()
    };
    let html = web("index.html");
    for id in [
        "set-intercept",
        "set-intercept-effective",
        "set-judge-enabled",
        "set-approval-timeout",
        "risk-classes",
    ] {
        assert!(html.contains(&format!("id=\"{id}\"")), "missing #{id}");
    }
    for value in ["auto", "smart", "block", "off"] {
        assert!(
            html.contains(&format!("<option value=\"{value}\"")),
            "intercept option {value} missing"
        );
    }
    assert!(!html.contains("set.confirm.timeout"));

    // v3.0: the client is five slices; this test asserts on the client as one
    // document, so it reads the same concatenation the browser executes.
    let js = close_gui::server::app_js_source();
    assert!(js.contains("renderEffectiveIntercept"));
    assert!(js.contains("/api/approve"));
    assert!(js.contains("risk_classes"));
    // The wording must be visible, not implied.
    assert!(js.contains("set.intercept.effectiveSandbox"));
    assert!(js.contains("Effective") || js.contains("set.intercept.effective"));
    assert!(!js.contains("set.confirm.timeout"));
    assert!(!js.contains("confirm_token"));
    // v5.3.1: one built-in language, English. The language is replaced only
    // through the dictionary interface, never chosen from the OS locale.
    assert!(js.contains("var currentLang = \"en\";"), "currentLang is pinned to English");
    assert!(!js.contains("navigator.language"), "the client no longer picks a locale from the OS");

    let card = web("tool_card.js");
    assert!(card.contains("approval-card"));
    assert!(card.contains("onDecision"));
    assert!(card.contains("approvalResult"));
    assert!(card.contains("approvalFailed"));
    assert!(card.contains("finishApproval"));

    // The four old endpoints stay dead. The only mentions allowed are comments
    // and the test that asserts their absence.
    let mut server = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server.rs"),
    )
    .unwrap();
    // v4.1.0 split: routes live in src/server/*.rs; scan the whole module.
    let server_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/server");
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&server_dir)
        .expect("server module dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rs"))
        .collect();
    files.sort();
    for f in files {
        server.push_str(&std::fs::read_to_string(&f).unwrap());
    }
    assert!(!server.contains("\"/api/confirm\""));
    assert!(!server.contains("\"/api/override\""));
    assert!(server.contains("\"/api/approve\""));
}

/// F1 (review): the runtime 409 UI path has no DOM harness, so pin the actual
/// control flow in source: the ONLY `approvalResult` call must sit inside
/// `if (res.ok && res.body && res.body.ok)`, after the fetch, and every other
/// outcome must go to `approvalFailed`. Moving the success call before the
/// guard (the mutation a reviewer would try) makes this test red.
#[test]
fn send_approval_cannot_claim_success_before_a_200() {
    let js = close_gui::server::app_js_source();
    let start = js.find("function sendApproval").expect("sendApproval exists");
    let rest = &js[start..];
    let end = rest.find("\nfunction ").unwrap_or(rest.len());
    let body = &rest[..end];

    let fetch_at = body.find("fetch(apiUrl(\"/api/approve\")").expect("posts to /api/approve");
    let guard_at = body
        .find("res.ok && res.body && res.body.ok")
        .expect("checks the 200+ok guard");
    let result_at = body
        .find("CloseToolCard.approvalResult(")
        .expect("calls approvalResult on success");
    // The first approvalFailed is the missing-id early return; the failure
    // fallback we care about is the one AFTER the 200 guard.
    let failed_at = guard_at
        + body[guard_at..]
            .find("CloseToolCard.approvalFailed(")
            .expect("calls approvalFailed otherwise");

    assert!(fetch_at < guard_at, "fetch must happen before the guard");
    assert!(guard_at < result_at, "approvalResult must be inside the 200 guard");
    assert!(result_at < failed_at, "the failure path is the fallback");
    assert!(
        body[..result_at].contains("if (res.ok && res.body && res.body.ok)"),
        "approvalResult must be guarded by the exact 200 check"
    );
}

/// v1.0.127 (review blocker): the title mapping lives in `tool_card.js` and is
/// executed by the JSC probe; this test pins the DICTIONARY keys it resolves to.
/// Removing a tool-specific key (or restoring the old generic `approval.title`)
/// makes the mapping fall back to a key name in the UI and this test red.
#[test]
fn approval_title_keys_are_specific_and_the_old_generic_key_is_gone() {
    let js = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json")).expect("lang/en.json");
    for key in [
        "approval.title.delete",
        "approval.title.write",
        "approval.title.edit",
        "approval.title.shell",
        "approval.title.git",
        "approval.title.browser",
        "approval.title.generic",
    ] {
        assert!(js.contains(&format!("\"{key}\":")), "missing title key {key}");
    }
    assert!(
        !js.contains("\"approval.title\":"),
        "the old one-size-fits-all approval.title must stay gone"
    );
}
