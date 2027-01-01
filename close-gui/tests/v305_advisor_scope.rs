//! v3.0.5 (B-16) — the GUI's model scope and the visible skip.
//!
//! The core guard is proven in `close-core/tests/v305_advisor_scope.rs`. This
//! file proves the GUI half:
//!
//!   * switching the model is GLOBAL — it clears every session binding, so the
//!     next conversation runs the same model ("set once, every conversation is the same");
//!   * `/api/profiles` and `/api/reasoning` report the GLOBAL model, not a
//!     conversation-bound one;
//!   * `/api/advisor` names the worker's model and refuses a same-model pick;
//!   * the transcript has a real "advisor = worker, skipped" event and the
//!     client renders it (never a silent fake review).

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn profile(name: &str, model: &str) -> close_core::config::ModelProfile {
    close_core::config::ModelProfile {
        name: name.into(),
        vendor: "custom".into(),
        base_url: "https://api.example/v1".into(),
        api_key: "sk-test".into(),
        api_key_ref: None,
        model: model.into(),
        vision: false,
        reasoning: close_core::config::ReasoningMode::Auto,
        effort: close_core::config::ReasoningEffort::High,
        context_window: 32_000,
        thinking_wire: String::new(),
        wire_api: "openai".into(), ..Default::default() }
}

fn write_config(cfg: &close_core::config::Config) {
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    cfg.save(&path).unwrap();
}

/// Two profiles: "worker" runs the worker model, "other" a different one.
fn two_profile_config() -> close_core::config::Config {
    let mut cfg = close_core::config::Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("worker".into());
    m.base_url = "https://api.example/v1".into();
    m.model_name = "model-a".into();
    m.api_key = "sk-test".into();
    cfg.model = Some(m);
    cfg.profiles = vec![profile("worker", "model-a"), profile("other", "model-b")];
    cfg
}

#[tokio::test]
async fn the_model_is_global_and_switching_it_clears_every_session_binding() {
    let _home = isolate_config_home();
    let (state, app, token) = test_app();
    write_config(&two_profile_config());

    // Two conversations, both with a stale binding to the profile the user is
    // about to leave. This is exactly the state an older version left behind.
    state
        .db
        .create_session("s1", "One", "2026-01-01T00:00:00Z")
        .unwrap();
    state
        .db
        .create_session("s2", "Two", "2026-01-01T00:00:01Z")
        .unwrap();
    state.db.set_session_profile("s1", "other").unwrap();
    state.db.set_session_profile("s2", "other").unwrap();
    state.set_active_session("s1".into());

    // One switch, from ONE conversation.
    let (status, j) = post_json(
        &app,
        "/api/profile/active",
        &token,
        serde_json::json!({"name": "worker"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "switch failed: {j}");

    // The switch is global: both conversations now run the same model, and no
    // binding is left to drag either one back.
    assert_eq!(
        state.db.session_profile("s1").unwrap(),
        "",
        "the conversation that switched must not keep a private model"
    );
    assert_eq!(
        state.db.session_profile("s2").unwrap(),
        "",
        "the OTHER conversation must not keep a private model either"
    );

    // The list the top bar renders reports the same model for every
    // conversation, because there is only one.
    for sid in ["s1", "s2"] {
        state.set_active_session(sid.into());
        let list = get_json(&app, "/api/profiles", &token).await;
        assert_eq!(
            list["active"], "worker",
            "conversation {sid} must report the global model"
        );
        assert_eq!(
            list["active_model"], "model-a",
            "conversation {sid} must report the global model id"
        );
    }
}

/// v3.0.5 (B-16, review follow-up): GET and POST /api/profiles must answer from
/// the SAME resolver.
///
/// The panel trusts the POST response (it is the authoritative post-write list,
/// so the GUI needs no second read). POST used to read the session binding
/// first, so on an upgraded database — one that still carries a stale
/// `sessions.profile` — the panel showed a model the runtime was NOT using.
/// That is this defect's exact symptom, moved one handler over.
///
/// The POST here deletes a profile that does not exist: it changes nothing
/// (no auto-activation), so it exercises the RESPONSE path only. That is the
/// point — the bug lived in the response, not in the write.
#[tokio::test]
async fn get_and_post_profiles_report_the_same_global_active_model() {
    let _home = isolate_config_home();
    let (state, app, token) = test_app();
    write_config(&two_profile_config());

    // A conversation left behind by an older version: bound to "other" while the
    // global active profile is "worker".
    state
        .db
        .create_session("s1", "One", "2026-01-01T00:00:00Z")
        .unwrap();
    state.db.set_session_profile("s1", "other").unwrap();
    state.set_active_session("s1".into());

    let get_before = get_json(&app, "/api/profiles", &token).await;
    let (status, post) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action": "delete", "profile": {"name": "does-not-exist"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "POST /api/profiles failed: {post}");
    let get_after = get_json(&app, "/api/profiles", &token).await;

    assert_eq!(
        get_before["active"], "worker",
        "GET must report the GLOBAL active profile, not the stale binding: {get_before}"
    );
    assert_eq!(
        post["active"], "worker",
        "POST must report the SAME value GET does — a panel that trusts this \
         response would otherwise show a model that never runs: {post}"
    );
    assert_eq!(
        get_before["active"], post["active"],
        "the two handlers must never disagree about the active model"
    );
    assert_eq!(
        post["active"], get_after["active"],
        "and the value POST reports is the one the next read sees"
    );
    assert_eq!(
        get_before["active_model"], "model-a",
        "the model id behind it is the active profile's: {get_before}"
    );
}

#[tokio::test]
async fn the_reasoning_header_reads_the_global_profile_not_a_conversation_binding() {
    let _home = isolate_config_home();
    let (state, app, token) = test_app();
    // The two profiles disagree about effort, so the reported value says which
    // one the header really resolved.
    let mut cfg = two_profile_config();
    cfg.profiles[0].effort = close_core::config::ReasoningEffort::High;
    cfg.profiles[1].effort = close_core::config::ReasoningEffort::Low;
    write_config(&cfg);
    state
        .db
        .create_session("s1", "One", "2026-01-01T00:00:00Z")
        .unwrap();
    // A binding that disagrees with the global active profile. It must NOT
    // decide what the header reports (v3.0.5 B-16: the model is global).
    state.db.set_session_profile("s1", "other").unwrap();
    state.set_active_session("s1".into());

    let j = get_json(&app, "/api/reasoning?session_id=s1", &token).await;
    assert_eq!(
        j["effort"], "high",
        "the header must resolve the GLOBAL profile (high), not the stale binding (low): {j}"
    );

    // And with no binding at all the answer is the same - switching
    // conversations cannot change it.
    state.db.set_session_profile("s1", "").unwrap();
    let j2 = get_json(&app, "/api/reasoning?session_id=s1", &token).await;
    assert_eq!(
        j2["effort"], j["effort"],
        "the header must not depend on whether a conversation has a binding"
    );
}

#[tokio::test]
async fn the_advisor_pane_names_the_worker_model_and_refuses_the_same_model() {
    let _home = isolate_config_home();
    let (state, app, token) = test_app();
    let mut cfg = two_profile_config();
    cfg.advisor.enabled = true;
    cfg.advisor.profile = "other".into();
    write_config(&cfg);
    state
        .db
        .create_session("s1", "One", "2026-01-01T00:00:00Z")
        .unwrap();
    state.set_active_session("s1".into());

    // A genuinely different model: usable, no warning.
    let j = get_json(&app, "/api/advisor", &token).await;
    assert_eq!(j["worker_profile"], "worker");
    assert_eq!(
        j["worker_model"], "model-a",
        "the pane must know which model does the work: {j}"
    );
    assert_eq!(j["chosen_model"], "model-b");
    assert_eq!(j["warning"], "", "a different model is a valid advisor");
    assert_eq!(j["usable"], true);

    // The SAME model under another profile name: refused, and named as such.
    let mut cfg = two_profile_config();
    cfg.profiles = vec![profile("worker", "model-a"), profile("twin", "model-a")];
    cfg.advisor.enabled = true;
    cfg.advisor.profile = "twin".into();
    write_config(&cfg);
    let j = get_json(&app, "/api/advisor", &token).await;
    assert_eq!(
        j["warning"], "same_model_as_worker",
        "a second profile on the same model is the same self-review: {j}"
    );
    assert_eq!(j["usable"], false);
    // And the pane can grey that row out.
    let twins: Vec<&serde_json::Value> = j["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["is_worker_model"] == true)
        .collect();
    assert!(
        !twins.is_empty(),
        "the same-model profile must be marked in the list: {j}"
    );
}

/// The event exists on the wire, and the client renders it — a turn that was
/// NOT reviewed must not look reviewed.
#[test]
fn the_skip_is_a_real_event_and_the_client_renders_it() {
    let evt = close_gui::events::AgentEvent::AdvisorSkipped {
        task_id: Some("t1".into()),
        reason: "same_as_worker".into(),
        worker_model: "model-a".into(),
        advisor_model: "model-a".into(),
    };
    let json = serde_json::to_value(&evt).unwrap();
    assert_eq!(json["type"], "advisor_skipped");
    assert_eq!(json["reason"], "same_as_worker");
    assert_eq!(json["worker_model"], "model-a");

    let app = close_gui::server::app_js_source();
    assert!(
        app.contains("case \"advisor_skipped\":"),
        "the client must handle the skip event"
    );
    assert!(
        app.contains("renderAdvisorSkipped(event)"),
        "the skip must be rendered, not swallowed"
    );
    // The English catalogue carries the sentence, and it says what happened.
    let catalogue = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/lang/en.json"),
    )
    .expect("lang/en.json");
    for key in ["\"advisor.skipped\"", "\"advisor.skipped.detail\""] {
        assert!(
            catalogue.matches(key).count() >= 1,
            "{key} must exist in the English catalogue"
        );
    }
}

// ── harness ──────────────────────────────────────────────────────────────────

fn test_app() -> (
    Arc<close_gui::state::ServerState>,
    axum::Router,
    String,
) {
    use tokio::sync::broadcast;

    let _ = isolate_config_home();
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
        });
    }
    let (event_tx, _) = broadcast::channel::<close_gui::events::AgentEvent>(256);
    let (command_tx, command_rx) =
        tokio::sync::mpsc::unbounded_channel::<close_gui::state::AgentCommand>();
    let db = temp_db();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(close_gui::state::ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    close_gui::runtime::spawn_runtime(state.clone(), command_rx);
    (state.clone(), close_gui::server::router(state), token)
}

fn temp_db() -> close_gui::db::Db {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_v305_scope_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    close_gui::db::Db::open_at(&dir.join("test.db")).unwrap()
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
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    token: &str,
    body: serde_json::Value,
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
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn isolate_config_home() -> PathBuf {
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    thread_local! {
        static ENV_GUARD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
            const { std::cell::RefCell::new(None) };
    }
    ENV_GUARD.with(|g| {
        let mut b = g.borrow_mut();
        if b.is_none() {
            *b = Some(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        }
    });

    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_v305_scope_cfg_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    let data = std::env::temp_dir().join(format!("close_v305_scope_data_{}_{}", std::process::id(), n));
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    dir
}
