//! v4.2.1 regression tests: API-key slot crosstalk.
//!
//! The user's report: after changing the DeepSeek key in Settings, requests
//! still failed with 401 ****7IdY (the old key from the legacy [model] slot).
//! These tests run the REAL GUI router against an isolated config home and a
//! durable in-memory keyring, with a loopback endpoint that records the
//! Authorization header each request actually carried.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::config::{Config, ModelProfile};
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-v421-slots-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    Config::invalidate_cache();
    // A fresh durable memory keyring per test: saves really seal into keyring
    // slots, with no OS prompt and no cross-test slot leakage.
    close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::durable()));
    dir
}

fn test_app() -> (Arc<ServerState>, axum::Router, String) {
    static DB_SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = DB_SEQ.fetch_add(1, Ordering::SeqCst);
    let db_dir = std::env::temp_dir().join(format!("close-v421-db-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&db_dir);
    std::fs::create_dir_all(&db_dir).unwrap();
    let db = close_gui::db::Db::open_at(&db_dir.join("test.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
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
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

fn save_two_slot_config(dir: &PathBuf, base: &str) {
    let mut cfg = Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("deepseek-flash".into());
    m.base_url = base.into();
    m.model_name = "deepseek-flash".into();
    m.api_key.clear();
    m.api_key_ref = Some("keyring:model".into());
    m.wire_api = "openai".into();
    cfg.model = Some(m);
    cfg.profiles = vec![ModelProfile {
        name: "deepseek-flash".into(),
        vendor: "custom".into(),
        base_url: base.into(),
        api_key: String::new(),
        api_key_ref: Some("keyring:profile:deepseek-flash".into()),
        model: "deepseek-flash".into(),
        wire_api: "openai".into(),
        context_window: 128_000,
        ..Default::default()
    }];
    cfg.save(&dir.join("config.toml")).unwrap();
}

/// Loopback endpoint that records every request (request line + headers) and
/// answers 200 with a small JSON body. The /models probe used by profile switch
/// verification hits exactly this endpoint.
fn spawn_recorder() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind recorder");
    let addr = listener.local_addr().expect("addr");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let Ok(n) = s.read(&mut tmp) else { break };
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let head = String::from_utf8_lossy(&buf)
                .split("\r\n\r\n")
                .next()
                .unwrap_or("")
                .to_string();
            seen_bg.lock().unwrap().push(head);
            let body = "{\"data\":[]}";
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(reply.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{addr}/v1"), seen)
}

fn raw_config(dir: &PathBuf) -> String {
    std::fs::read_to_string(dir.join("config.toml")).unwrap()
}

/// The exact user journey: edit deepseek-flash with a new key, then switch to
/// it. The automatic GET /models verification must carry the NEW key, and the
/// old keyring:model slot must not flow back into the profile.
#[tokio::test]
async fn changing_a_profile_key_then_switching_sends_the_new_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = isolate("switch");
    let (base, seen) = spawn_recorder();
    save_two_slot_config(&dir, &base);
    // Old key in both slots, then a real load populates the process key cache
    // exactly like the boot prewarm did in the user's session.
    close_core::secrets::put("model", "sk-old-key-7IdY").unwrap();
    close_core::secrets::put("profile:deepseek-flash", "sk-old-key-7IdY").unwrap();
    let loaded = Config::load_user_config().unwrap();
    assert_eq!(
        loaded.profiles.iter().find(|p| p.name == "deepseek-flash").unwrap().api_key,
        "sk-old-key-7IdY"
    );

    let (_state, app, token) = test_app();
    let (status, saved) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action":"add","profile":{
            "name":"deepseek-flash","vendor":"custom","base_url":base,
            "api_key":"sk-new-key-914e","model":"deepseek-flash","wire_api":"openai"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "profile save failed: {saved}");

    // Switching immediately (same millisecond) used to resolve the OLD cached
    // key from keyring:profile:deepseek-flash, fail 401, and re-seal the old
    // value over the slot. The mock answers 200 for any key; we assert WHICH
    // key the request carried instead of relying on its status.
    let (status, switched) = post_json(
        &app,
        "/api/profile/active",
        &token,
        serde_json::json!({"name":"deepseek-flash"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "profile switch failed: {switched}");

    let requests = seen.lock().unwrap().clone();
    let lowered: Vec<String> = requests.iter().map(|r| r.to_ascii_lowercase()).collect();
    assert!(
        lowered
            .iter()
            .any(|r| r.contains("authorization: bearer sk-new-key-914e")),
        "verification must carry the new key; seen: {requests:?}"
    );
    assert!(
        lowered.iter().all(|r| !r.contains("sk-old-key-7idY")),
        "the old key must never be sent after the edit; seen: {requests:?}"
    );

    let on_disk = Config::load_user_config().unwrap();
    let profile = on_disk.profiles.iter().find(|p| p.name == "deepseek-flash").unwrap();
    assert_eq!(profile.api_key, "sk-new-key-914e");
    let model = on_disk.model.as_ref().unwrap();
    assert_eq!(model.api_key, "sk-new-key-914e");
    assert_eq!(
        model.api_key_ref.as_deref(),
        Some("keyring:profile:deepseek-flash"),
        "[model] must point at the profile's slot, not a separate keyring:model copy"
    );
    let raw = raw_config(&dir);
    let model_section = raw.split("[[profiles]]").next().unwrap_or(&raw);
    assert!(
        model_section.contains("api_key_ref = \"keyring:profile:deepseek-flash\""),
        "[model] ref must be the profile slot:\n{raw}"
    );
}

/// A plain Settings save (no api_key in the body) must NOT copy the stale
/// [model] key back over the active profile's newly fixed key.
#[tokio::test]
async fn saving_settings_without_a_key_keeps_the_profiles_new_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = isolate("settings");
    let base = "http://127.0.0.1:9/v1";
    save_two_slot_config(&dir, base);
    close_core::secrets::put("model", "sk-old-key-7IdY").unwrap();
    close_core::secrets::put("profile:deepseek-flash", "sk-new-key-914e").unwrap();
    let loaded = Config::load_user_config().unwrap();
    assert_eq!(loaded.model.as_ref().unwrap().api_key, "sk-old-key-7IdY");
    assert_eq!(
        loaded.profiles.iter().find(|p| p.name == "deepseek-flash").unwrap().api_key,
        "sk-new-key-914e"
    );

    let (_state, app, token) = test_app();
    let (status, saved) = post_json(
        &app,
        "/api/settings",
        &token,
        serde_json::json!({"theme":"dark"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "settings save failed: {saved}");

    let on_disk = Config::load_user_config().unwrap();
    let profile = on_disk.profiles.iter().find(|p| p.name == "deepseek-flash").unwrap();
    assert_eq!(
        profile.api_key, "sk-new-key-914e",
        "a Settings save must not overwrite the profile with the stale [model] key"
    );
    let model = on_disk.model.as_ref().unwrap();
    assert_eq!(model.api_key, "sk-new-key-914e");
    assert_eq!(
        model.api_key_ref.as_deref(),
        Some("keyring:profile:deepseek-flash"),
        "[model] mirrors the active profile's credential slot"
    );
    assert_eq!(
        close_core::secrets::resolve("keyring:profile:deepseek-flash").unwrap(),
        "sk-new-key-914e"
    );
}

/// Editing an existing profile with a blank key must keep its OWN reference
/// even when that slot cannot be read — never inherit the legacy [model] key
/// as a "fallback".
#[tokio::test]
async fn blank_key_profile_edit_keeps_own_ref_and_never_inherits_legacy_key() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = isolate("blank");
    let base = "http://127.0.0.1:9/v1";
    save_two_slot_config(&dir, base);
    close_core::secrets::put("model", "sk-old-key-7IdY").unwrap();
    // The profile slot is missing on purpose (keychain read failure / deleted).
    let _ = Config::load_user_config().unwrap();

    let (_state, app, token) = test_app();
    let (status, saved) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action":"add","profile":{
            "name":"deepseek-flash","vendor":"custom","base_url":base,
            "api_key":"","model":"deepseek-flash","wire_api":"openai"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "blank-key profile save failed: {saved}");

    let raw = raw_config(&dir);
    let profiles_part = raw.split("[[profiles]]").nth(1).unwrap_or("");
    assert!(
        profiles_part.contains("api_key_ref = \"keyring:profile:deepseek-flash\""),
        "existing profile must keep its own reference:\n{raw}"
    );
    assert!(
        !profiles_part.contains("sk-old-key-7IdY"),
        "legacy [model] key must never be inherited into the profile:\n{raw}"
    );
    assert!(
        close_core::secrets::resolve("keyring:profile:deepseek-flash").is_err(),
        "the missing profile slot must not be filled with the legacy key"
    );
    let on_disk = Config::load_user_config().unwrap();
    let model = on_disk.model.as_ref().unwrap();
    assert_eq!(
        model.api_key_ref.as_deref(),
        Some("keyring:profile:deepseek-flash"),
        "[model] must point at the profile's slot, not keep the stale keyring:model"
    );
}
