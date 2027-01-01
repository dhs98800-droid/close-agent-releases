//! v4.0.2 — GUI model page + settings API coverage for video/audio input.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn isolate_config_home() -> std::path::PathBuf {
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
    let dir = std::env::temp_dir().join(format!("close_gui_v402_cfg_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    let data = std::env::temp_dir().join(format!("close_gui_v402_data_{}_{}", std::process::id(), n));
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    dir
}

fn test_app() -> (Arc<ServerState>, axum::Router, String) {
    let _ = isolate_config_home();
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            close_core::secrets::set_store(std::sync::Arc::new(
                close_core::secrets::MemoryStore::new(),
            ));
        });
    }
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!(
        "close_gui_v402_db_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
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
    spawn_runtime(state.clone(), command_rx);
    (state.clone(), router(state), token)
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
    assert_eq!(resp.status(), StatusCode::OK, "GET {uri} should be 200");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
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
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}));
    (status, value)
}

#[tokio::test]
async fn settings_echo_and_sync_video_audio_with_active_profile() {
    use close_core::config::{Config, ModelProfile};
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_state, app, token) = test_app();

    let mut cfg = Config::default();
    cfg.profiles = vec![ModelProfile {
        name: "mm".into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        api_key: "local".into(),
        model: "local-vl".into(),
        video: true,
        audio: false,
        ..Default::default()
    }];
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("mm".into());
    m.video_enabled = false;
    m.audio_enabled = true;
    cfg.model = Some(m);
    let path = Config::user_data_dir().join("config.toml");
    std::fs::create_dir_all(Config::user_data_dir()).unwrap();
    cfg.save(&path).unwrap();

    let j = get_json(&app, "/api/settings", &token).await;
    assert_eq!(j["video_enabled"], true, "profile video must be effective: {j}");
    assert_eq!(j["video_source"], "profile", "{j}");
    assert_eq!(j["audio_enabled"], true, "model audio must be effective: {j}");
    assert_eq!(j["audio_source"], "user", "{j}");

    let (status, _) = post_json(
        &app,
        "/api/settings",
        &token,
        serde_json::json!({"video_enabled": false, "audio_enabled": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let j2 = get_json(&app, "/api/settings", &token).await;
    assert_eq!(j2["video_enabled"], false, "{j2}");
    assert_eq!(j2["video_source"], "off", "{j2}");
    assert_eq!(j2["audio_enabled"], false, "{j2}");
    assert_eq!(j2["audio_source"], "off", "{j2}");
    let cfg2 = Config::load_user_config().unwrap();
    let prof = cfg2.profiles.iter().find(|p| p.name == "mm").unwrap();
    assert!(!prof.video && !prof.audio, "profile flags must be synced to false");
    let m2 = cfg2.model.as_ref().unwrap();
    assert!(!m2.video_enabled && !m2.audio_enabled);

    // Per-model profile API persists video/audio declarations and echoes them.
    let (status, body) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({
            "action": "add",
            "profile": {
                "name": "av-model",
                "vendor": "custom",
                "base_url": "http://127.0.0.1:11434/v1",
                "model": "av-local",
                "vision": true,
                "video": true,
                "audio": true
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let profiles = body["profiles"].as_array().expect("profiles array");
    let av = profiles
        .iter()
        .find(|p| p["name"] == "av-model")
        .expect("saved profile in response");
    assert_eq!(av["video"], true, "{av}");
    assert_eq!(av["audio"], true, "{av}");
    let cfg3 = Config::load_user_config().unwrap();
    let stored = cfg3.profiles.iter().find(|p| p.name == "av-model").unwrap();
    assert!(stored.video && stored.audio, "profile video/audio must persist");
}

#[test]
fn model_page_and_bilingual_i18n_expose_video_and_audio_options() {
    let html = include_str!("../web/index.html");
    assert!(html.contains("id=\"set-video\""), "video checkbox missing");
    assert!(html.contains("id=\"set-audio\""), "audio checkbox missing");
    assert!(html.contains("data-i18n=\"set.video\""), "video label i18n missing");
    assert!(html.contains("data-i18n=\"set.audio\""), "audio label i18n missing");
    assert!(html.contains("id=\"set-video-effective\""), "video effective line missing");
    assert!(html.contains("id=\"set-audio-effective\""), "audio effective line missing");

    // v5.3.1: the web client ships one built-in English dictionary
    // (close-gui/web/lang/en.json, schema v1 in docs/i18n.md); a custom
    // dictionary overlays it at runtime.
    let i18n = include_str!("../web/lang/en.json");
    for needle in [
        "\"set.video\": \"Enable video input (video_enabled)\"",
        "\"set.audio\": \"Enable audio input (audio_enabled)\"",
        "\"set.video.effective\"",
        "\"set.audio.effective\"",
        "\"set.video.desc\"",
        "\"set.audio.desc\"",
    ] {
        assert!(i18n.contains(needle), "lang/en.json missing {needle}");
    }
    let shell = include_str!("../web/app-shell.js");
    assert!(shell.contains("s.video_enabled"), "settings load does not bind video_enabled");
    assert!(shell.contains("s.audio_enabled"), "settings load does not bind audio_enabled");
    assert!(shell.contains("prof.video") && shell.contains("prof.audio"), "profile prefill missing video/audio");
    let chat = include_str!("../web/app-chat.js");
    assert!(chat.contains("setVideo") && chat.contains("setAudio"), "model form does not bind video/audio");
    assert!(
        chat.contains("video: video, audio: audio"),
        "profile save payload must send video and audio"
    );
}
