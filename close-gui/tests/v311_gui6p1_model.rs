//! v3.0.11 GUI P1 #2 (audit B2): POST /api/model must keep [model].active_profile
//! consistent with the switch. The runtime resolves active_profile FIRST, so a
//! stale pointer silently keeps dialling the old profile/endpoint while the API
//! answers {ok:true}.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_model_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_model_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
}

fn profile(name: &str, model: &str, key: &str, base: &str) -> close_core::config::ModelProfile {
    close_core::config::ModelProfile {
        name: name.to_string(),
        vendor: "custom".to_string(),
        base_url: base.to_string(),
        api_key: key.to_string(),
        api_key_ref: None,
        model: model.to_string(),
        vision: false,
        reasoning: Default::default(),
        effort: Default::default(),
        context_window: 128_000,
        thinking_wire: String::new(),
        wire_api: String::new(), ..Default::default() }
}

fn write_cfg() {
    let home = std::env::var("CLOSE_CODE_HOME").unwrap();
    let mut cfg = close_core::config::Config::default();
    let mut m = close_core::config::ModelConfig::default();
    m.provider = "custom".to_string();
    m.api_key = "sk-old".to_string();
    m.base_url = "https://old.example/v1".to_string();
    m.model_name = "old-model".to_string();
    m.active_profile = Some("old".to_string());
    cfg.model = Some(m);
    cfg.profiles = vec![
        profile("old", "old-model", "sk-old", "https://old.example/v1"),
        profile("keyed", "keyed-model", "sk-keyed", "https://keyed.example/v1"),
        profile("keyless", "keyless-model", "", "https://keyless.example/v1"),
    ];
    cfg.save_plaintext(&std::path::Path::new(&home).join("config.toml"))
        .unwrap();
    close_core::config::Config::invalidate_cache();
}

fn read_cfg() -> close_core::config::Config {
    close_core::config::Config::invalidate_cache();
    close_core::config::Config::load_user_config().expect("config parses")
}

fn temp_app() -> (Arc<ServerState>, axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("model.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(32);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "model-token".to_string(),
    ));
    let app = router(state.clone());
    // Keep the tempdir alive for the duration of the call by boxing it? The db
    // connection is already open and the state owns it; dropping the TempDir
    // only unlinks the path, which SQLite tolerates for the short test.
    std::mem::forget(dir);
    (state, app, "model-token".to_string())
}

async fn post_model(app: &axum::Router, body: serde_json::Value) -> StatusCode {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/model")
                .header("content-type", "application/json")
                .header("authorization", "Bearer model-token")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        StatusCode::OK,
        "POST /api/model failed: {}",
        String::from_utf8_lossy(&bytes)
    );
    status
}

#[tokio::test]
async fn model_switch_clears_a_stale_active_profile() {
    init_env();
    let (_state, app, _token) = temp_app();

    // (1) Switch to a model with NO matching keyed profile: the old pointer
    // must be cleared, not kept, or the runtime keeps the old profile.
    write_cfg();
    post_model(&app, serde_json::json!({"name":"new-model"})).await;
    let cfg = read_cfg();
    let m = cfg.model.expect("model section");
    assert_eq!(m.model_name, "new-model");
    assert_eq!(
        m.active_profile, None,
        "a switch with no matching keyed profile must clear the stale active_profile"
    );

    // (2) A same-model profile WITHOUT a key is not a valid target either.
    write_cfg();
    post_model(&app, serde_json::json!({"name":"keyless-model"})).await;
    let cfg = read_cfg();
    let m = cfg.model.expect("model section");
    assert_eq!(m.model_name, "keyless-model");
    assert_eq!(
        m.active_profile, None,
        "a keyless profile must not be activated by a model switch"
    );

    // (3) An explicit base_url that differs from the matching profile's endpoint
    // must not silently activate that profile (it would dial another endpoint).
    write_cfg();
    post_model(
        &app,
        serde_json::json!({"name":"keyed-model","base_url":"https://other.example/v1"}),
    )
    .await;
    let cfg = read_cfg();
    let m = cfg.model.expect("model section");
    assert_eq!(
        m.active_profile, None,
        "the keyed profile serves a different endpoint and must not be activated"
    );

    // (4) The normal path still activates a keyed profile that owns this model.
    write_cfg();
    post_model(&app, serde_json::json!({"name":"keyed-model"})).await;
    let cfg = read_cfg();
    let m = cfg.model.expect("model section");
    assert_eq!(m.model_name, "keyed-model");
    assert_eq!(
        m.active_profile.as_deref(),
        Some("keyed"),
        "a matching keyed profile must still be activated"
    );

    // (5) Sibling clear path: POST /api/profile/active with an empty name also
    // clears the pointer, and it must survive the config write's unknown-key
    // merge (the old TOML value used to be copied back).
    write_cfg();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/profile/active")
                .header("content-type", "application/json")
                .header("authorization", "Bearer model-token")
                .body(Body::from(serde_json::json!({"name":""}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "clear active profile");
    let cfg = read_cfg();
    let m = cfg.model.expect("model section");
    assert_eq!(
        m.active_profile, None,
        "clearing via /api/profile/active must not be resurrected by the config merge"
    );
}
