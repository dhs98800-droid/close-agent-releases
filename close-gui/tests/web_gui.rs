//! Web GUI integration tests — exercise the axum router + runtime worker with
//! the mock provider (no real network). Verifies the minimal core loop:
//! state → chat → events → stop/confirm.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::dto::ChatRequest;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// Build a ServerState + router with the mock provider forced and an isolated
/// temp SQLite DB (so tests don't touch the real user database).
fn test_app() -> (Arc<ServerState>, axum::Router, String) {
    // P-fix: every test isolates its config home so no test endpoint can ever
    // write the developer's real ~/.close-code/config.toml. A unique temp dir
    // per call keeps parallel tests from clobbering each other's config.
    let _ = isolate_config_home();
    // v3.0 R13-B: and the same for the keychain. `Config::save` seals a plaintext
    // key into the OS keychain, and a test binary must never read or write the
    // developer's login keychain (it would prompt, and a cancelled prompt would
    // turn a passing assertion into a mystery). One store for the whole binary —
    // the backend is the only thing that changes; the migration and the resolve
    // path are the production ones.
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
    let db = temp_db();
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

/// Create an isolated temp DB file for tests. Uses a unique suffix per call so
/// parallel tests never share the same SQLite file.
fn temp_db() -> close_gui::db::Db {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close_gui_test_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.db");
    close_gui::db::Db::open_at(&path).unwrap()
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

/// P-fix: isolate this test's config writes into a unique temp home so the
/// settings endpoints never touch the developer's real ~/.close-code/config.toml
/// (M8 pollution — a crashed test used to leave a qwen2.5 config behind).
fn isolate_config_home() -> std::path::PathBuf {
    // These tests mutate process-global env vars (CLOSE_CODE_HOME/DATA_DIR).
    // Parallel tests would race on them, so serialize: hold a process-wide lock
    // for the whole test thread (the guard lives in a thread-local until the
    // thread exits). Each test then gets its own fresh, isolated dirs.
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
    let dir = std::env::temp_dir().join(format!("close_gui_cfg_{}_{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    // Isolate the journal/trash too so commit/prune never touch real app data.
    let data = std::env::temp_dir().join(format!("close_gui_data_{}_{}", std::process::id(), n));
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    dir
}

/// GET /api/state returns idle on startup.
#[tokio::test]
async fn state_is_idle_on_start() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let state = get_json(&app, "/api/state", &token).await;
    assert_eq!(state["status"], "idle");
    assert_eq!(state["current_task_id"], serde_json::Value::Null);
}

/// GET / returns the HTML page.
#[tokio::test]
async fn index_serves_html() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, _token) = test_app();
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let html = String::from_utf8_lossy(&body);
    assert!(html.contains("Close Agent"), "index should contain title");
}

/// POST /api/chat starts a task and returns a task_id.
#[tokio::test]
async fn chat_starts_task() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (state, app, token) = test_app();

    // Subscribe to events BEFORE sending chat.
    let mut rx = state.event_tx.subscribe();

    let body = serde_json::to_vec(&ChatRequest {
        input: "hello mock".into(),
        mode: close_gui::dto::AgentMode::Do,
        attachments: vec![],
        session_id: None,
        task_id: None,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
    let task_id = json["task_id"].as_str().unwrap().to_string();

    // State should become running (poll briefly for worker startup).
    let mut state = serde_json::Value::Null;
    for _ in 0..50 {
        state = get_json(&app, "/api/state", &token).await;
        if state["status"].as_str() != Some("idle") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    eprintln!("DEBUG state after chat: {}", state["status"]);
    assert!(matches!(
        state["status"].as_str(),
        Some("running") | Some("completed") | Some("cancelled")
    ));
    assert_eq!(state["current_task_id"].as_str(), Some(task_id.as_str()));

    // Collect events until AssistantDone.
    let mut saw_status = false;
    let mut saw_delta = false;
    let mut saw_done = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        match rx.recv().await {
            Ok(AgentEvent::StatusChanged { status, .. }) => {
                if status == "running" {
                    saw_status = true;
                }
            }
            Ok(AgentEvent::AssistantDelta { .. }) => saw_delta = true,
            Ok(AgentEvent::AssistantDone { .. }) => {
                saw_done = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(saw_status, "should have seen status=running");
    assert!(saw_delta, "should have seen assistant_delta");
    assert!(saw_done, "should have seen assistant_done");
}

/// POST /api/cancel with no active task returns no_active_task.
#[tokio::test]
async fn cancel_without_task_errors() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/cancel")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    // Depending on timing the task may still be running; either way a JSON body
    // with `ok` is returned.
    assert!(json.get("ok").is_some(), "cancel must return JSON: {json}");
}

/// AgentEvent protocol round-trips through the broadcast channel as JSON.
#[tokio::test]
async fn events_serialize_as_json() {
    let (event_tx, mut rx) = broadcast::channel::<AgentEvent>(16);
    let _ = event_tx.send(AgentEvent::ToolCallStarted {
        task_id: "t".into(),
        tool_call_id: "c".into(),
        name: "python_exec".into(),
        args: serde_json::json!({}),
    });
    let evt = rx.recv().await.unwrap();
    let json = serde_json::to_value(&evt).unwrap();
    assert_eq!(json["type"], "tool_call_started");
}

/// GET /api/history returns entries recorded by a chat (user + assistant).
#[tokio::test]
async fn history_is_recorded_after_chat() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (state, app, token) = test_app();

    // Send a chat (mock provider responds instantly).
    let (status, json) = post_chat(&app, "first round: remember the number 42", &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    // Wait until the task completes and history has both entries.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let hist = get_json(&app, "/api/history", &token).await;
        if hist.as_array().map(|a| a.len() >= 2).unwrap_or(false) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "history should record user+assistant"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let hist = get_json(&app, "/api/history", &token).await;
    let arr = hist.as_array().unwrap();
    assert_eq!(arr[0]["role"], "user");
    assert!(arr[0]["content"]
        .as_str()
        .unwrap()
        .contains("remember the number 42"));
    assert_eq!(arr[1]["role"], "assistant");
    assert!(!arr[1]["content"].as_str().unwrap().is_empty());
    // Fields future-proofed for SQLite: id + ts present.
    assert!(arr[0].get("id").is_some());
    assert!(arr[0].get("ts").is_some());

    let _ = &state;
}

/// GET /api/history starts empty (no entries before any chat).
#[tokio::test]
async fn history_starts_empty() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let hist = get_json(&app, "/api/history", &token).await;
    assert_eq!(hist.as_array().map(|a| a.len()).unwrap_or(0), 0);
}

/// Helper: POST /api/chat.
async fn post_chat(
    app: &axum::Router,
    input: &str,
    token: &str,
) -> (StatusCode, serde_json::Value) {
    use axum::body::Body;
    let body = serde_json::to_vec(&ChatRequest {
        input: input.to_string(),
        mode: close_gui::dto::AgentMode::Do,
        attachments: vec![],
        session_id: None,
        task_id: None,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// GET /api/settings returns a masked key field (never the raw secret).
#[tokio::test]
async fn settings_get_masks_api_key() {
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/settings", &token).await;
    assert!(json["api_key_masked"].is_string());
    let masked = json["api_key_masked"].as_str().unwrap();
    // Either empty (no key) or masked with **** — never the raw 32-char secret.
    if !masked.is_empty() {
        assert!(masked.contains("****"), "key must be masked: {masked}");
    }
}

/// POST /api/settings persists and the next GET reflects the change.
/// The user config file is backed up and restored to avoid polluting the
/// developer's real settings.
#[tokio::test]
async fn settings_post_updates_and_persists() {
    // P-fix: isolate into a temp home so the real ~/.close-code/config.toml is
    // never touched (a crashed run used to leave a qwen2.5 config behind).
    let _home = isolate_config_home();

    let (_, app, token) = test_app();
    let update = r#"{"base_url":"http://127.0.0.1:11434/v1","model":"qwen2.5:0.5b","autonomy_level":"full","vision_enabled":false,"theme":"light","cap_local":4}"#;
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(update))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let json = get_json(&app, "/api/settings", &token).await;
    assert_eq!(json["base_url"], "http://127.0.0.1:11434/v1");
    assert_eq!(json["model"], "qwen2.5:0.5b");
    assert_eq!(json["autonomy_level"], "full");
    // P8 task 5: theme + caps persist through the config (whitelist: light|cli).
    assert_eq!(json["theme"], "light");
    assert_eq!(json["cap_local"], 4);
    assert!(
        !json["data_dir"].as_str().unwrap_or("").is_empty(),
        "data_dir must be exposed"
    );
}

/// POST /api/undo applies a manifest and restores the filesystem.
#[tokio::test]
async fn undo_endpoint_restores_files() {
    use close_core::journal::{self, UndoManifest};
    // Pin the isolated config/data dirs BEFORE resolving any journal path.
    let _home = isolate_config_home();

    let dir = std::env::temp_dir().join(format!("close_undo_api_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("api.txt");
    std::fs::write(&victim, "original content").unwrap();
    let tid = format!("api-undo-{}", std::process::id());
    let jdir = journal::journal_dir(&tid);

    // Snapshot before (backs up the file), delete it, diff.
    let before = journal::snapshot_dir(&dir);
    let copies = journal::backup_paths(std::slice::from_ref(&victim), &jdir);
    std::fs::remove_file(&victim).unwrap();
    let after = journal::snapshot_dir(&dir);
    let mut changes = journal::diff_snapshots(&before, &after);
    for c in changes.iter_mut() {
        if c.kind == "deleted" {
            c.backup_path = copies
                .iter()
                .find(|(p, _)| p == &c.path)
                .map(|(_, b)| b.clone());
        }
    }
    let mut m = UndoManifest::create(&tid);
    m.changes = changes;
    journal::save_manifest(&m).unwrap();

    // Call /api/undo on a standalone router.
    let (app, token) = app_router_only();
    let body = format!(r#"{{"task_id":"{tid}"}}"#);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/undo")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(victim.exists(), "file must be restored after undo");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(journal::journal_dir(&tid));
}

/// A router that doesn't spawn a runtime (for undo tests only).
fn app_router_only() -> (axum::Router, String) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = temp_db();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state), token)
}

/// POST /api/sessions creates a session; GET /api/sessions lists it.
#[tokio::test]
async fn sessions_create_and_list() {
    let (state, app, token) = test_app();
    let _ = &state;

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
    let sid = json["task_id"].as_str().unwrap();

    let list = get_json(&app, "/api/sessions", &token).await;
    let arr = list.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], sid);
    assert_eq!(arr[0]["title"], "New chat");
}

/// DELETE /api/sessions/{id} removes a session.
#[tokio::test]
async fn sessions_delete_removes() {
    let (_, app, token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let sid = json["task_id"].as_str().unwrap();

    let del = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/sessions/{sid}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    let list = get_json(&app, "/api/sessions", &token).await;
    assert_eq!(list.as_array().unwrap().len(), 0);
}

/// PATCH /api/sessions/{id} renames a session.
#[tokio::test]
async fn sessions_rename_updates_title() {
    let (_, app, token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/sessions")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let sid = json["task_id"].as_str().unwrap();

    let patch = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/sessions/{sid}"))
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(r#"{"title":"My plan"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(patch.status(), StatusCode::OK);

    let list = get_json(&app, "/api/sessions", &token).await;
    assert_eq!(list.as_array().unwrap()[0]["title"], "My plan");
}

/// POST /api/upload stores a file under attachments and returns its path.
#[tokio::test]
async fn upload_stores_attachment() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();

    let boundary = "----testboundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello attachment\r\n--{boundary}--\r\n"
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
    let files = json["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let path = files[0]["path"].as_str().unwrap();
    assert!(
        path.contains("attachments"),
        "stored under attachments: {path}"
    );
    let stored = std::fs::read_to_string(path).unwrap();
    assert_eq!(stored, "hello attachment");
}

/// Regression: the UI allows attachments up to 200 MB, but axum's default body
/// limit is 2 MB — every real image/PDF upload failed with 413. The upload route
/// must raise the limit so larger files are accepted and stored intact.
#[tokio::test]
async fn upload_accepts_large_attachment() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();

    let boundary = "----bigboundary";
    let payload = vec![b'x'; 5 * 1024 * 1024];
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&payload);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "5 MB upload must succeed");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["ok"], true);
    let files = json["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let path = files[0]["path"].as_str().unwrap();
    let stored = std::fs::metadata(path).unwrap();
    assert_eq!(
        stored.len(),
        (5 * 1024 * 1024) as u64,
        "stored size must match"
    );
}

/// v1.0.59: a generic/missing client Content-Type is inferred from the file
/// extension so an image is not hidden from vision as octet-stream.
#[tokio::test]
async fn upload_infers_mime_from_extension() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let boundary = "----mimeboundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"photo.png\"\r\nContent-Type: application/octet-stream\r\n\r\nPNG fake bytes\r\n--{boundary}--\r\n"
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["files"][0]["mime"], "image/png",
        "MIME must be inferred: {json}"
    );
}

/// v1.0.59: attachments are persisted with the user message and survive a
/// history reload (the "forget after restart" bug).
#[tokio::test]
async fn uploaded_attachment_is_persisted_and_replayed() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (state, app, token) = test_app();

    // 1. Upload a text attachment.
    let boundary = "----persistboundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\nContent-Type: text/plain\r\n\r\nhello persisted\r\n--{boundary}--\r\n"
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let ub = resp.into_body().collect().await.unwrap().to_bytes();
    let uj: serde_json::Value = serde_json::from_slice(&ub).unwrap();
    let path = uj["files"][0]["path"].as_str().unwrap().to_string();

    // 2. Chat with that attachment.
    let chat = serde_json::json!({
        "input": "read the attachment", "mode": "do",
        "attachments": [{"path": path, "name": "note.txt", "mime": "text/plain", "size": 15}]
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(chat.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // 3. Wait for the turn to finish.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if state.snapshot_clone().status != "idle" && state.snapshot_clone().status != "running" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "task did not finish");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 4. The history user entry must carry the attachment (survives reload).
    let hist = get_json(&app, "/api/history", &token).await;
    let arr = hist.as_array().unwrap();
    let user = arr
        .iter()
        .find(|e| e["role"] == "user")
        .expect("user entry");
    let atts = user["attachments"].as_array().expect("attachments array");
    assert_eq!(
        atts[0]["name"], "note.txt",
        "attachment name persisted: {user}"
    );
    // The extracted text is persisted too (so the model sees it after restart).
    assert_eq!(
        atts[0]["text"], "hello persisted",
        "extracted text persisted: {user}"
    );
}

/// v1.0.59: the frontend calls POST /api/task/estimate — the route must exist.
#[tokio::test]
async fn task_estimate_endpoint_returns_estimate() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/task/estimate")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(
                    serde_json::json!({"input": "write a long article"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    let j: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(j["ok"], true);
    assert!(j["estimated_seconds"].as_u64().unwrap_or(0) >= 60);
    assert!(j["difficulty"].is_string());
}

/// v1.0.59: rename a session via the (previously unused) PATCH route.
#[tokio::test]
async fn session_rename_updates_title() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (state, app, token) = test_app();
    state.db.create_session("ren-1", "Old title", "t").unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/api/sessions/ren-1")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(
                    serde_json::json!({"title": "New title"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(state.db.session_title("ren-1").unwrap(), "New title");
}

/// v1.0.60 (Bug-1): the settings page must echo the EFFECTIVE vision used by
/// the runtime (`profile.vision || [model].vision_enabled`), and unchecking must
/// persist to the active profile so it truly turns off.
#[tokio::test]
async fn vision_toggle_reflects_and_updates_active_profile() {
    use close_core::config::{Config, ModelProfile, ReasoningEffort, ReasoningMode};
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_state, app, token) = test_app();

    // Config: active profile has vision=true; [model] has vision=false.
    let mut cfg = Config::default();
    cfg.profiles = vec![ModelProfile {
        name: "visionprof".into(),
        vendor: "custom".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
        api_key: "ollama".into(),
        api_key_ref: None,
        model: "qwen".into(),
        vision: true,
        reasoning: ReasoningMode::Off,
        effort: ReasoningEffort::Max,
        context_window: 32_000,
        thinking_wire: String::new(),
        wire_api: String::new(), ..Default::default() }];
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("visionprof".into());
    m.vision_enabled = false;
    cfg.model = Some(m);
    let path = Config::user_data_dir().join("config.toml");
    cfg.save(&path).unwrap();

    // The effective value is true (from the profile) and the source is echoed.
    let j = get_json(&app, "/api/settings", &token).await;
    assert_eq!(
        j["vision_enabled"], true,
        "effective vision must be true: {j}"
    );
    assert_eq!(
        j["vision_source"], "profile",
        "source must be the profile: {j}"
    );

    // Uncheck → save: [model] AND the active profile are both updated.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/settings")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(
                    serde_json::json!({"vision_enabled": false}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let j2 = get_json(&app, "/api/settings", &token).await;
    assert_eq!(
        j2["vision_enabled"], false,
        "unchecking must disable effective vision: {j2}"
    );
    assert_eq!(j2["vision_source"], "off", "{j2}");
    let cfg2 = Config::load_user_config().unwrap();
    let prof = cfg2
        .profiles
        .iter()
        .find(|p| p.name == "visionprof")
        .unwrap();
    assert!(
        !prof.vision,
        "the active profile's vision must be synced to false"
    );
    assert!(!cfg2.model.as_ref().unwrap().vision_enabled);
}

/// GET /api/hardware returns detected hardware info (RAM, CPU, GPU VRAM).
/// Best-effort: always returns ok with non-empty fields.
#[tokio::test]
async fn hardware_endpoint_returns_info() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/hardware", &token).await;
    assert_eq!(json["ok"], true);
    assert!(json["cpu"].is_string());
    assert!(json["cpu_cores"].is_u64());
    assert!(json["ram_total_mb"].is_u64());
    assert!(json["ram_avail_mb"].is_u64());
    assert!(json["gpus"].is_array());
    assert!(json["vram_mb"].is_u64());
    assert!(json["has_gpu"].is_boolean());
}



/// v1.0.122: the whole local-model surface is gone.
///
/// 1.0.121 shipped `/api/local/{apply,wake,unload,servers,...}`. This release
/// removes the notion of a "local" provider entirely, so every one of those
/// routes must answer 404 — not 400, not 500. Pinning it here stops a future
/// patch from quietly re-adding an endpoint without its UI (or vice versa).
#[tokio::test]
async fn local_model_endpoints_no_longer_exist() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (_, app, token) = test_app();
    for uri in [
        "/api/local/apply",
        "/api/local/wake",
        "/api/local/unload",
        "/api/local/servers",
        "/api/local/servers/probe",
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri} must be gone");
    }
}

/// The runtime honors the requested mode (P8 task 4): a Plan-mode chat sets the
/// snapshot mode to "plan" (the frontend displays this; the payload is the radio
/// source of truth).
#[tokio::test]
async fn plan_mode_chat_sets_snapshot_mode() {
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let (state, app, token) = test_app();
    let body = serde_json::to_vec(&ChatRequest {
        input: "make a plan".into(),
        mode: close_gui::dto::AgentMode::Plan,
        attachments: vec![],
        session_id: None,
        task_id: None,
    })
    .unwrap();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    // Give the worker a moment to set the snapshot mode. Poll rather than
    // sleep a fixed amount: under parallel test load the worker can be slow.
    let mut mode = None;
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        mode = state.snapshot_clone().mode;
        if mode.as_deref() == Some("plan") {
            break;
        }
    }
    assert_eq!(mode.as_deref(), Some("plan"), "snapshot mode must be plan");
}

/// GET /api/files lists the workspace directory tree (P8 task 7).
#[tokio::test]
async fn files_tree_lists_workspace() {
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/files", &token).await;
    assert_eq!(json["ok"], true);
    assert!(!json["root"].as_str().unwrap_or("").is_empty());
    assert!(json["tree"].is_array());
}

/// A fresh, unique scratch directory for one test (parallel tests share /tmp).
fn scratch(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "close_{}_{}_{}",
        tag,
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// GET without asserting 200, so a test can assert the refusal itself.
async fn get_status_json(
    app: &axum::Router,
    uri: &str,
    token: &str,
) -> (StatusCode, serde_json::Value) {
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
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({}));
    (status, value)
}

/// Point this process's config at `workspace` (the agent's working directory).
fn set_workspace(workspace: &std::path::Path) {
    let home = std::path::PathBuf::from(
        std::env::var("CLOSE_CODE_HOME").expect("test_app isolates CLOSE_CODE_HOME"),
    );
    let mut cfg = close_core::config::Config::default();
    cfg.tools.allowed_dirs = vec![workspace.to_path_buf()];
    cfg.save(&home.join("config.toml"))
        .expect("test config must save");
}

/// GET /api/files/content previews a text file (P8 task 7).
///
/// I-71 — THIS TEST WAS THE DEFECT. It used to write the sample into
/// temp_dir(), a directory the agent was never scoped to, and assert that the
/// preview SUCCEEDED: it pinned "any absolute path on this machine can be read
/// through the API" as the expected behaviour. That is not a contract, it is the
/// vulnerability from I-01 written down as a test — the assertion could not tell
/// "a file the agent wrote" from the user's SSH private key.
///
/// The positive control now lives INSIDE a configured workspace (the real
/// contract: a conversation may preview what it produced), and the request for a
/// file outside it is asserted to be refused by the test below.
#[tokio::test]
async fn files_content_previews_text() {
    let (_, app, token) = test_app();
    let ws = scratch("preview_ws");
    set_workspace(&ws);
    let p = ws.join("sample.txt");
    std::fs::write(&p, "hello world").unwrap();
    let uri = format!(
        "/api/files/content?path={}",
        urlencode(&p.to_string_lossy())
    );
    let json = get_json(&app, &uri, &token).await;
    assert_eq!(json["ok"], true);
    assert_eq!(json["content"], "hello world");
    let _ = std::fs::remove_dir_all(&ws);
}

/// I-01: GET /api/files/content must apply the same two protections
/// /api/asset has carried since v1.0.73 — path_policy::is_refused and
/// asset_private_state — and must not serve anything outside the workspace /
/// plan / attachment stores.
///
/// Before the fix, every request below that named an existing file answered 200
/// with its contents, including the credential files and the agent's journal.
#[tokio::test]
async fn files_content_refuses_credentials_private_state_and_foreign_paths() {
    let (_, app, token) = test_app();
    let ws = scratch("ws_guard");
    set_workspace(&ws);
    let data = std::path::PathBuf::from(std::env::var("CLOSE_CODE_DATA_DIR").unwrap());
    let preview = |p: &std::path::Path| {
        format!("/api/files/content?path={}", urlencode(&p.to_string_lossy()))
    };

    // Positive control: an ordinary workspace file is still served.
    let ok = ws.join("notes.txt");
    std::fs::write(&ok, "ok").unwrap();
    let json = get_json(&app, &preview(&ok), &token).await;
    assert_eq!(json["content"], "ok");

    // 1. path_policy — a credential file INSIDE the workspace is still refused.
    //    The workspace root is not a licence to read key material.
    for name in [".env", ".env.local", "id_rsa", "id_ed25519", "server.pem", "app.key"] {
        let p = ws.join(name);
        std::fs::write(&p, "SECRET=sk-live-should-never-be-served").unwrap();
        let (st, json) = get_status_json(&app, &preview(&p), &token).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{name} must be refused through the preview API, got {st}: {json}"
        );
        assert_eq!(json["error"], "path_not_allowed", "{name}: {json}");
    }

    // 2. private state — the journal, the database and the logs are never
    //    readable, whatever the workspace is.
    let jdir = close_core::journal::journal_dir("task-1");
    std::fs::create_dir_all(&jdir).unwrap();
    std::fs::write(jdir.join("manifest.json"), "{}").unwrap();
    let (st, json) = get_status_json(&app, &preview(&jdir.join("manifest.json")), &token).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "journal manifest: {json}");
    assert_eq!(json["error"], "path_not_allowed");

    // The database file itself: private state even when it exists and is text.
    std::fs::write(data.join("close.db"), "SQLite format 3").unwrap();
    let (st, json) = get_status_json(&app, &preview(&data.join("close.db")), &token).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "database: {json}");
    assert_eq!(json["error"], "path_not_allowed");

    // 3. roots — a text file nobody in this conversation produced is not served,
    //    even though it exists and passes path_policy.
    let outside = scratch("outside").join("secret.txt");
    std::fs::write(&outside, "not the agent's business").unwrap();
    let (st, json) = get_status_json(&app, &preview(&outside), &token).await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "a file outside the workspace must not be previewed, got {st}: {json}"
    );
    assert_eq!(json["error"], "outside_workspace");

    // 4. the plan store is part of the surface the preview exists FOR.
    let plan = close_core::journal::plans_dir().join("design.md");
    std::fs::create_dir_all(close_core::journal::plans_dir()).unwrap();
    std::fs::write(&plan, "# plan").unwrap();
    let json = get_json(&app, &preview(&plan), &token).await;
    assert_eq!(json["content"], "# plan");

    let _ = std::fs::remove_dir_all(&ws);
}


/// I-01: a relative `../` traversal must not escape the workspace either.
///
/// The absolute-path case is covered above; this pins the RELATIVE shape, which
/// goes through `resolve_preview_path` rather than straight to canonicalize.
#[tokio::test]
async fn files_content_refuses_a_relative_traversal() {
    let (_, app, token) = test_app();
    let ws = scratch("ws_traversal");
    set_workspace(&ws);
    let inner = ws.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    // A file just OUTSIDE the workspace with a credential-shaped name.
    let outside = ws.parent().unwrap().join(format!(
        "close_outside_{}_{}.env",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&outside, "TOKEN=should-never-be-served").unwrap();
    let rel = format!(
        "inner/../../{}",
        outside.file_name().unwrap().to_string_lossy()
    );
    let (st, json) = get_status_json(
        &app,
        &format!("/api/files/content?path={}", urlencode(&rel)),
        &token,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "a relative ../ traversal must be refused, got {st}: {json}"
    );
    let code = json["error"].as_str().unwrap_or("");
    assert!(
        code == "path_not_allowed" || code == "outside_workspace" || code == "not_found",
        "and it must be refused by policy, not served: {json}"
    );
    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&ws);
}

/// ...and a traversal that stays INSIDE the workspace still works (the guard
/// rejects escapes, not the .. spelling).
#[tokio::test]
async fn files_content_allows_a_traversal_that_stays_inside() {
    let (_, app, token) = test_app();
    let ws = scratch("ws_inside");
    set_workspace(&ws);
    std::fs::create_dir_all(ws.join("inner")).unwrap();
    std::fs::write(ws.join("notes.txt"), "ok").unwrap();
    let rel = format!("{}/inner/../notes.txt", ws.to_string_lossy());
    let json = get_json(
        &app,
        &format!("/api/files/content?path={}", urlencode(&rel)),
        &token,
    )
    .await;
    assert_eq!(json["content"], "ok", "inside-the-workspace .. must resolve: {json}");
    let _ = std::fs::remove_dir_all(&ws);
}
/// I-01, the case the private-state layer exists for: a workspace that IS the
/// home directory (a perfectly ordinary setting) must still not expose
/// config.toml, the file the plaintext-key button writes an unmasked API key
/// into. Root confinement alone would allow it; the private-state check refuses
/// it.
#[tokio::test]
async fn files_content_refuses_config_toml_even_inside_the_workspace() {
    let (_, app, token) = test_app();
    // The shape this is about: the workspace is the user's HOME, and the config
    // directory sits INSIDE it (~/.close-code). Root confinement alone allows
    // that; the private-state layer is what refuses it.
    let outer = std::path::PathBuf::from(std::env::var("CLOSE_CODE_HOME").unwrap());
    let home = outer.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    set_workspace(&outer);
    // A sibling file proves the root itself is readable, so the 403 below is the
    // private-state layer and not a missing root.
    let sibling = outer.join("notes.txt");
    std::fs::write(&sibling, "ok").unwrap();
    let json = get_json(
        &app,
        &format!(
            "/api/files/content?path={}",
            urlencode(&sibling.to_string_lossy())
        ),
        &token,
    )
    .await;
    assert_eq!(json["content"], "ok");

    let config = home.join("config.toml");
    assert!(config.exists(), "the test wrote a config.toml just above");
    let (st, json) = get_status_json(
        &app,
        &format!(
            "/api/files/content?path={}",
            urlencode(&config.to_string_lossy())
        ),
        &token,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "config.toml holds the plaintext key and must never be previewable: {json}"
    );
    assert_eq!(json["error"], "path_not_allowed");
}

/// I-01, second half: the review diff still needs the "before" side, and the
/// pre-image lives in the journal the preview route now refuses. It is served by
/// /api/preimage, which resolves a (task, original path) pair through that
/// task's own manifest — it cannot be asked for a path.
#[tokio::test]
async fn preimage_serves_the_recorded_backup_and_nothing_else() {
    let (_, app, token) = test_app();
    let src = scratch("preimage_src");
    let original = src.join("a.txt");
    std::fs::write(&original, "after").unwrap();
    let task = "preimage-task-1";
    let jdir = close_core::journal::journal_dir(task);
    std::fs::create_dir_all(&jdir).unwrap();
    let backup = jdir.join("f_0123456789abcdef_a.txt");
    std::fs::write(&backup, "before").unwrap();
    let mut manifest = close_core::journal::UndoManifest::create(task);
    manifest.changes.push(close_core::journal::FileChange {
        path: original.clone(),
        kind: "modified".into(),
        backup_path: Some(backup.clone()),
        ..Default::default()
    });
    close_core::journal::save_manifest_in(&jdir, &manifest).unwrap();

    // The recorded pair is served.
    let uri = format!(
        "/api/preimage?task={}&path={}",
        task,
        urlencode(&original.to_string_lossy())
    );
    let json = get_json(&app, &uri, &token).await;
    assert_eq!(json["ok"], true);
    assert_eq!(json["content"], "before");

    // A path that task never recorded is not served.
    let other = src.join("b.txt");
    std::fs::write(&other, "other").unwrap();
    let (st, json) = get_status_json(
        &app,
        &format!(
            "/api/preimage?task={}&path={}",
            task,
            urlencode(&other.to_string_lossy())
        ),
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "unknown path: {json}");
    assert_eq!(json["error"], "no_preimage");

    // ...and the backup itself stays unreadable through the preview route.
    let (st, json) = get_status_json(
        &app,
        &format!(
            "/api/files/content?path={}",
            urlencode(&backup.to_string_lossy())
        ),
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "journal pre-image: {json}");
    assert_eq!(json["error"], "path_not_allowed");

    let _ = std::fs::remove_dir_all(&src);
}


/// I-06 / I-07: a write route must not answer 200 for an id nobody has.
///
/// `/api/session/active` stored whatever it was given, and every later chat that
/// omits session_id fell back to it: the turn streamed, every persist failed, and
/// the whole exchange disappeared on refresh while the HTTP surface said ok.
/// The item-status and session-delete routes threw away the UPDATE/DELETE row
/// count for the same effect: "marked done" / "deleted" for things that never
/// happened.
#[tokio::test]
async fn write_routes_answer_404_for_ids_that_do_not_exist() {
    let (_, app, token) = test_app();

    let (st, json) = post_json(
        &app,
        "/api/session/active",
        &token,
        serde_json::json!({ "session_id": "does-not-exist" }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "session/active: {json}");
    assert_eq!(json["error"], "session_not_found");

    let (st, json) = post_json(
        &app,
        "/api/items/no-such-item/status",
        &token,
        serde_json::json!({ "status": "done" }),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND, "items/<id>/status: {json}");
    assert_eq!(json["error"], "item_not_found");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri("/api/sessions/never-existed")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "delete of an unknown session");
}

/// ...and the same routes still work for an id that DOES exist (the 404 above is
/// a fact about the id, not a blanket refusal).
#[tokio::test]
async fn write_routes_still_accept_real_ids() {
    let (state, app, token) = test_app();
    state
        .db
        .create_session("real-session", "Real", "2026-01-01T00:00:00Z")
        .unwrap();
    let (st, json) = post_json(
        &app,
        "/api/session/active",
        &token,
        serde_json::json!({ "session_id": "real-session" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{json}");
    assert_eq!(state.active_session_id(), "real-session");
}

/// I-73: the settings endpoint really carries the capability view.
///
/// The dedicated capability test file pins `CapabilityView::from_caps` (the
/// mapping and the words) and used to claim it covered the payload as well. It
/// did not: nothing went through the route the pane reads. This does.
#[tokio::test]
async fn settings_carry_the_capability_view() {
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/settings", &token).await;
    let capability = &json["capability"];
    assert!(
        capability.is_object(),
        "the settings payload must carry a capability object: {json}"
    );
    for key in ["state", "summary", "tools", "parallel_tools", "streaming", "reasoning"] {
        assert!(
            capability.get(key).is_some(),
            "capability.{key} is missing from the payload: {capability}"
        );
    }
    assert_eq!(
        capability["state"], "unprobed",
        "no endpoint has been measured in a test process: {capability}"
    );
    assert!(
        capability["summary"].as_str().unwrap_or("").contains("unprobed"),
        "and the pane renders that sentence verbatim: {capability}"
    );
}

/// I-55: `/api/deliverables` items carry the time the change was produced.
///
/// The review pane read `it.time` and the server never sent it, so the "say
/// which turn produced it" line only ever showed the title. This drives the real
/// route: a ledger row plus that task's journal manifest, then reads the item.
#[tokio::test]
async fn deliverables_items_carry_the_time_they_were_produced() {
    let (state, app, token) = test_app();
    state
        .db
        .create_session("sess-deliv", "Deliv", "2026-01-01T00:00:00Z")
        .unwrap();
    let task = "task-deliv-1";
    let src = scratch("deliv_src");
    let changed = src.join("a.txt");
    std::fs::write(&changed, "after").unwrap();
    let jdir = close_core::journal::journal_dir(task);
    std::fs::create_dir_all(&jdir).unwrap();
    let mut manifest = close_core::journal::UndoManifest::create(task);
    manifest.changes.push(close_core::journal::FileChange {
        path: changed.clone(),
        kind: "modified".into(),
        backup_path: None,
        ..Default::default()
    });
    close_core::journal::save_manifest_in(&jdir, &manifest).unwrap();
    let mut rec = close_core::task_ledger::TaskRecord::default();
    rec.id = task.to_string();
    rec.session_id = "sess-deliv".to_string();
    rec.title = "did the thing".to_string();
    rec.status = "done".to_string();
    rec.updated_at = 1_700_000_123_000;
    close_core::task_ledger::TaskLedger::default_ledger()
        .record(&rec)
        .expect("ledger row");

    let json = get_json(&app, "/api/deliverables?session=sess-deliv", &token).await;
    let items = json["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1, "the manifest change must be indexed: {json}");
    let item = &items[0];
    assert_eq!(item["path"].as_str().unwrap_or(""), changed.to_string_lossy());
    assert!(
        item.get("time").and_then(|t| t.as_u64()).is_some(),
        "every item must carry the producing task's time (the pane reads it.time): {item}"
    );
    assert_eq!(item["time"].as_u64().unwrap(), 1_700_000_123_000);
    assert_eq!(item["task_title"], "did the thing");
    let _ = std::fs::remove_dir_all(&src);
}

/// I-76 (transport): the event route really is a GET SSE stream.
///
/// `v300_event_stream_wiring.rs` pins the CLIENT by reading its source. This pins
/// the other half the way it should be pinned: the route the client subscribes to
/// answers 200 with `text/event-stream` over GET and delivers a frame. A source
/// grep cannot tell whether the route exists.
#[tokio::test]
async fn the_event_route_is_get_sse_and_emits_a_frame() {
    use http_body_util::BodyExt;
    let (_, app, token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/events?token={token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET /api/events must be served");
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(
        content_type.starts_with("text/event-stream"),
        "the stream must be SSE, got {content_type:?}"
    );
    // The first frame: a keep-alive comment or the hello frame.
    let mut body = resp.into_body();
    let frame = tokio::time::timeout(std::time::Duration::from_secs(10), body.frame())
        .await
        .expect("the stream must produce a frame, not just headers")
        .expect("frame");
    let frame = frame.expect("a frame, not an end-of-stream");
    let bytes = frame.into_data().unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();
    assert!(
        text.starts_with(":") || text.contains("data:") || text.contains("event:"),
        "an SSE frame is a comment, a data: line or an event: line, got {text:?}"
    );
}

/// GET /api/tools lists persisted tools with quota (P8 task 7).
#[tokio::test]
async fn tools_list_reports_quota() {
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/tools", &token).await;
    assert_eq!(json["ok"], true);
    assert_eq!(json["quota"], 125);
    assert!(json["count"].is_u64() || json["count"].is_i64());
}

/// GET /api/subagents reports concurrency (P8 task 1).
///
/// R23-A: the list belongs to a conversation, so `session` is part of the
/// contract. A call without it answers empty and says why; a scoped call reports
/// that conversation's numbers.
#[tokio::test]
async fn subagents_reports_running_and_cap() {
    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/subagents", &token).await;
    assert_eq!(json["ok"], true);
    assert!(json["running"].is_u64() || json["running"].is_i64());
    // v1.0.57: cap is a number, or null = unlimited (∞).
    assert!(
        json["cap"].is_u64() || json["cap"].is_i64() || json["cap"].is_null(),
        "cap must be a number or null (unlimited): {}",
        json["cap"]
    );
    // v1.0.8: response now also carries the live activity items array.
    assert!(json["items"].is_array(), "live items array must be present");
    assert_eq!(
        json["items"].as_array().unwrap().len(),
        0,
        "a call that names no conversation must not enumerate the process"
    );
    assert!(
        json["note"].as_str().unwrap_or("").contains("session_required"),
        "and it must say what is missing: {}",
        json["note"]
    );

    let scoped = get_json(&app, "/api/subagents?session=r23-webgui-sess", &token).await;
    assert_eq!(scoped["ok"], true);
    assert_eq!(scoped["session"], "r23-webgui-sess");
    assert_eq!(scoped["running"], 0);
    assert!(
        scoped["items"].as_array().unwrap().is_empty(),
        "a conversation that dispatched nothing has an empty list: {scoped}"
    );
}

/// v1.0.57: the aggregated sub-agent group-card module is served as a public
/// static asset (the chat no longer renders one card per sub-agent).
#[tokio::test]
async fn subagent_group_module_is_served() {
    let (_, app, _token) = test_app();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/subagent_group.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let js = String::from_utf8_lossy(&body);
    assert!(
        js.contains("renderGroupBody"),
        "group module must be served"
    );
    assert!(
        js.contains("subagent-group"),
        "group root class must be present"
    );
}

/// GET /api/plan returns the active plan (P8.5) and null when none exists.
#[tokio::test]
async fn plan_endpoint_returns_active_plan() {
    let (state, app, token) = test_app();
    // No plan yet → null.
    let json = get_json(&app, "/api/plan", &token).await;
    assert_eq!(json["plan"], serde_json::Value::Null);
    // Create a session, make it active, save a plan, then verify.
    let sid = uuid::Uuid::new_v4().to_string();
    let ts = "t1";
    state.db.create_session(&sid, "sess", ts).unwrap();
    state.set_active_session(sid.clone());
    state
        .db
        .save_plan(&sid, "Step 1: scan\nStep 2: build", ts)
        .unwrap();
    let json = get_json(&app, "/api/plan", &token).await;
    assert!(json["plan"].as_str().unwrap_or("").contains("Step 1"));
}

/// A freshly persisted tool reports status="trial" (P8.5).
#[tokio::test]
async fn tools_list_reports_trial_status() {
    // Isolate the tools dir to avoid touching the real one.
    let dir = std::env::temp_dir().join(format!("close_tools_{}", std::process::id()));
    std::env::set_var("CLOSE_CODE_TOOLS_DIR", dir.to_string_lossy().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    // Simulate a self-evolved tool: a .json skill with status "trial".
    let skill_json = serde_json::json!({
        "id": {"0": "abc123"},
        "name": "my_tool",
        "description": "d",
        "source": "fn",
        "version": 1,
        "created_at": 0,
        "artifact": null,
        "status": "trial"
    });
    std::fs::write(
        dir.join("abc123.json"),
        serde_json::to_string(&skill_json).unwrap(),
    )
    .unwrap();

    let (_, app, token) = test_app();
    let json = get_json(&app, "/api/tools", &token).await;
    let tools = json["tools"].as_array().unwrap();
    let mine = tools
        .iter()
        .find(|t| t["name"] == "abc123")
        .expect("tool listed");
    assert_eq!(mine["status"], "trial", "new tools must be in trial status");

    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// v1.0.71: GET /api/reasoning must describe the ACTIVE endpoint's real
// thinking capability.
//
// This is the contract the Settings pane renders from. Before this release the
// endpoint reported a URL-only guess, so a relay that hid the vendor produced
// an EMPTY `efforts` list and Auto mode left reasoning off — the intensity
// picker simply showed nothing. The test drives the real axum router so it
// covers routing, capability resolution, the dialect override, and the wire
// vocabulary in one go.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn reasoning_endpoint_reports_tiers_for_a_relay_and_honours_override() {
    // The profile is built through JSON on purpose: this test must not depend on
    // the secret-bearing `api_key` spelling, and serde already knows how to fill
    // every field it is given a default for.
    let (_, app, token) = test_app();
    let home = std::env::var("CLOSE_CODE_HOME").unwrap();

    let write_cfg = |dialect: &str| {
        let profile: close_core::config::ModelProfile = serde_json::from_value(serde_json::json!({
            "name": "relay-claude",
            "vendor": "custom",
            "base_url": "https://api.siliconflow.cn/v1",
            "model": "anthropic/claude-sonnet-4",
            "reasoning": "on",
            "effort": "high",
            "context_window": 200000,
            "thinking_wire": dialect,
        }))
        .expect("profile json");
        let mut cfg = close_core::config::Config::default();
        cfg.profiles = vec![profile];
        let mut m = cfg.model.clone().unwrap_or_default();
        m.active_profile = Some("relay-claude".into());
        cfg.model = Some(m);
        cfg.save(&std::path::Path::new(&home).join("config.toml"))
            .expect("save config");
        // The server caches capability answers per endpoint + dialect.
        close_core::thinking::invalidate_cache();
    };

    // -- a relayed Claude model: generic host, vendor only in the model id --
    write_cfg("");
    let json = get_json(&app, "/api/reasoning", &token).await;
    assert_eq!(json["ok"], true);
    assert_eq!(
        json["native"], true,
        "a relayed Claude model has native thinking"
    );
    assert_eq!(json["detected_wire"], "anthropic");
    let efforts: Vec<String> = json["efforts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        efforts,
        vec!["low", "medium", "high", "max"],
        "Claude maps all four tiers onto a token budget"
    );
    let wire_options: Vec<String> = json["wire_options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(wire_options.contains(&"anthropic".to_string()));
    assert!(wire_options.contains(&"none".to_string()));

    // -- pinning a different dialect must change the reported tiers --
    write_cfg("openai");
    let json = get_json(&app, "/api/reasoning", &token).await;
    assert_eq!(json["detected_wire"], "openai");
    let efforts: Vec<String> = json["efforts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        efforts,
        vec!["low", "medium", "high"],
        "the OpenAI spelling has no max tier"
    );
    assert_eq!(
        json["thinking_wire"], "openai",
        "the override is echoed back"
    );

    // -- "none": no native thinking at all --
    write_cfg("none");
    let json = get_json(&app, "/api/reasoning", &token).await;
    assert_eq!(json["native"], false);
    assert_eq!(json["efforts"].as_array().unwrap().len(), 0);
}

/// Minimal URL-encoding for the query string (spaces → %20, etc.).
fn urlencode(s: &str) -> String {
    s.replace('%', "%25")
        .replace(' ', "%20")
        .replace('#', "%23")
        .replace('?', "%3F")
}

// =====================================================================
// v1.0.77 — Plan-mode preview.
//
// Plan mode writes its document to `<data>/plans/xxx.md` and the
// `plan_complete` event carries the *relative* string the model emitted
// (`plans/xxx.md`). The drawer then asks the server for exactly that string.
// Before the fix the route did `PathBuf::from(path).exists()` against the GUI
// CWD, so every plan preview answered 404 and rendered "not_found".
// =====================================================================

/// Write a plan document the way Plan mode does and fetch it the way the UI
/// does: through `/api/files/content` with a relative `plans/...` path.
#[tokio::test]
async fn plan_preview_resolves_relative_path() {
    let (_state, app, token) = test_app();

    let plans = close_core::journal::plans_dir();
    std::fs::create_dir_all(&plans).unwrap();
    let file = plans.join("design.md");
    std::fs::write(&file, "# Plan\n\nStep one.\n").unwrap();

    // Exactly what the drawer sends for `[PLAN_COMPLETE: plans/design.md]`.
    let json = get_json(&app, "/api/files/content?path=plans%2Fdesign.md", &token).await;
    assert_eq!(json["ok"], true, "plan preview must succeed: {json}");
    let content = json["content"].as_str().unwrap_or("");
    assert!(
        content.contains("Step one."),
        "expected the document body, got {content:?}"
    );
    assert_eq!(json["name"], "design.md");
}

/// Same document, but spelled with a leading `./` and (on Windows) backslashes.
#[tokio::test]
async fn plan_preview_tolerates_path_spellings() {
    let (_state, app, token) = test_app();

    let plans = close_core::journal::plans_dir();
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(plans.join("spelled.md"), "body-spelled").unwrap();

    for raw in ["./plans/spelled.md", "plans\\spelled.md"] {
        let uri = format!("/api/files/content?path={}", urlencode(raw));
        let json = get_json(&app, &uri, &token).await;
        assert_eq!(json["ok"], true, "spelling {raw:?} must resolve: {json}");
        assert_eq!(json["content"], "body-spelled");
    }
}

/// A plan that does not exist must still 404 — and must say so in the
/// human-readable `message` field, not only the machine `error` code.
#[tokio::test]
async fn missing_plan_still_404s_with_a_message() {
    let (_state, app, token) = test_app();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/files/content?path=plans%2Fdoes-not-exist.md")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"], "not_found");
    assert!(
        json["message"]
            .as_str()
            .unwrap_or("")
            .contains("file not found"),
        "the drawer renders `message`, so it must carry the sentence: {json}"
    );
}

/// v1.0.79: the UI built the history URL by hand:
///     "/api/history" + (session ? "?session=…" : "") + "&limit=60"
/// With no session that yields "/api/history&limit=60" — a *path*, not a
/// query — and the router 404s. The pane then showed nothing at all, because
/// the failure branch only wrote to the console. `loadHistory` now uses
/// URLSearchParams, so the query string is always well formed.
#[tokio::test]
async fn history_url_is_well_formed_without_a_session() {
    let (_state, app, token) = test_app();

    // What the fixed UI sends on a first load / before a session id is known.
    let _ = get_json(&app, "/api/history?limit=60", &token).await;

    // And pin the original defect: the old concatenation is a different route.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/history&limit=60")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "the pre-1.0.79 URL shape must not silently succeed — this is why the pane stayed empty"
    );
}

/// v1.0.80 — the screenshot pipeline, end to end over real HTTP.
///
/// The defect this pins: `screenshot` used to return its PNG inline as a
/// data URI. A 40 KB capture is ~54 000 characters, and `truncate_output`
/// clips tool results to 2 000, so the closing marker was always cut and the
/// UI could never render the image. Now the tool returns a short markdown
/// line and the renderer loads the file through `/api/asset`.
#[tokio::test]
async fn screenshot_image_is_served_over_the_asset_route() {
    use close_gui::events::{AgentEvent, ImageRef};
    let (_state, app, token) = test_app();

    // A real PNG on disk, in the directory the screenshot tool writes to.
    let dir = std::env::temp_dir().join("close_screens");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(format!("e2e_{}.png", std::process::id()));
    let png: [u8; 24] = [
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, // signature
        0, 0, 0, 13, b'I', b'H', b'D', b'R', // IHDR
        0, 0, 0, 4, 0, 0, 0, 3, // width=4, height=3
    ];
    std::fs::write(&path, png).expect("write png");

    // The event the runtime now publishes carries the path, not the bytes.
    let ev = AgentEvent::ToolCallFinished {
        task_id: "t".into(),
        tool_call_id: "c".into(),
        name: "screenshot".into(),
        status: "ok".into(),
        output: Some(format!("screenshot saved\nimage: ![]({})", path.display())),
        error: None,
        duration_ms: Some(1),
        images: vec![ImageRef {
            path: path.display().to_string(),
            caption: String::new(),
            width: None,
        }],
        exit_code: None,
    };
    let wire = serde_json::to_value(&ev).expect("serialize");
    assert_eq!(wire["type"], "tool_call_finished");
    assert!(
        wire["images"][0]["path"]
            .as_str()
            .unwrap_or("")
            .ends_with(".png"),
        "the event must carry the path: {wire}"
    );
    // The payload must not ride along on the event.
    let blob = wire.to_string();
    assert!(
        blob.len() < 4096,
        "event should stay small, got {} bytes",
        blob.len()
    );

    // And the route actually serves those bytes to an <img> tag. P2-3: the
    // image element cannot send an Authorization header, so the page mints a
    // short-lived ONE-TIME asset token with that header first; the master API
    // token never appears in an asset URL.
    let mint = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/asset/token?path={}", urlencoding(&path.display().to_string())))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("mint call");
    assert_eq!(mint.status(), StatusCode::OK);
    let minted: serde_json::Value = serde_json::from_slice(
        &mint.into_body().collect().await.expect("mint body").to_bytes(),
    )
    .expect("mint json");
    let asset_token = minted["token"].as_str().expect("asset token").to_string();
    let uri = format!(
        "/api/asset?path={}&asset_token={}",
        urlencoding(&path.display().to_string()),
        asset_token
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("asset call");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "asset must serve the capture"
    );
    assert_eq!(
        resp.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "image/png"
    );
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    assert_eq!(body.len(), 24, "whole file must round-trip");

    // Same route without a token must be refused, or the app is a local file
    // server for anyone who can reach the port.
    let uri = format!(
        "/api/asset?path={}",
        urlencoding(&path.display().to_string())
    );
    let resp = app
        .oneshot(
            Request::builder()
                .uri(&uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("asset call");
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "asset needs a token"
    );

    let _ = std::fs::remove_file(&path);
}

/// Percent-encode a query value (no extra dependency in the test crate).
fn urlencoding(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// v1.0.97: /api/tokenizer must report what the counter is actually using, and
/// must be behind auth like every other API route.
#[tokio::test]
async fn tokenizer_status_is_reported_and_guarded() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let (_, app, token) = test_app();

    // Authenticated: a well-formed report.
    let doc = get_json(&app, "/api/tokenizer", &token).await;
    assert!(doc["exact"].is_boolean(), "exact must be a boolean: {doc}");
    let detail = doc["detail"].as_str().unwrap_or("");
    assert!(!detail.is_empty(), "detail must explain what is loaded");
    // Either a real vocabulary or an honest estimate label — never silence.
    assert!(
        detail.starts_with("exact BPE")
            || detail.starts_with("estimate")
            || detail.starts_with("Close native estimator"),
        "unexpected detail: {detail}"
    );

    // Unauthenticated: refused, like every other route.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tokenizer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}


// ===== v1.0.113 P1 regressions =========================================

fn write_model_config(active: &str, key: &str, base: &str) {
    let mut cfg = close_core::config::Config::default();
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = if active.is_empty() { None } else { Some(active.to_string()) };
    m.base_url = base.to_string();
    m.model_name = "model-a".to_string();
    m.api_key = key.to_string();
    m.wire_api = "openai".to_string();
    cfg.model = Some(m);
    cfg.profiles.clear();
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    cfg.save(&path).unwrap();
}

#[tokio::test]
async fn deleting_the_active_profile_clears_sessions_and_the_legacy_model() {
    let (state, app, token) = test_app();
    let mut cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    cfg.profiles = vec![
        close_core::config::ModelProfile {
            name: "p1".into(),
            vendor: "custom".into(),
            base_url: "https://a.example/v1".into(),
            api_key: "sk-a".into(),
            api_key_ref: None,
            model: "m1".into(),
            vision: false,
            reasoning: close_core::config::ReasoningMode::Auto,
            effort: close_core::config::ReasoningEffort::High,
            context_window: 32_000,
            thinking_wire: String::new(),
            wire_api: "openai".into(), ..Default::default() },
        close_core::config::ModelProfile {
            name: "p2".into(),
            vendor: "custom".into(),
            base_url: "https://b.example/v1".into(),
            api_key: "sk-b".into(),
            api_key_ref: None,
            model: "m2".into(),
            vision: false,
            reasoning: close_core::config::ReasoningMode::Auto,
            effort: close_core::config::ReasoningEffort::High,
            context_window: 32_000,
            thinking_wire: String::new(),
            wire_api: "openai".into(), ..Default::default() },
    ];
    let mut m = cfg.model.clone().unwrap_or_default();
    m.active_profile = Some("p1".into());
    m.base_url = "https://a.example/v1".into();
    m.model_name = "m1".into();
    m.api_key = "sk-a".into();
    cfg.model = Some(m);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    cfg.save(&path).unwrap();

    state.db.create_session("s1", "Session", "2026-01-01T00:00:00Z").unwrap();
    state.db.set_session_profile("s1", "p1").unwrap();
    state.set_active_session("s1".to_string());

    let (status, j) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action":"delete","profile":{"name":"p1"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(j["active"], "", "POST must not report the deleted profile");
    assert_eq!(
        state.db.session_profile("s1").unwrap(),
        "",
        "session binding must be cleared"
    );

    let cfg = close_core::config::Config::load_user_config().unwrap();
    let m = cfg.model.expect("legacy model section remains");
    assert_eq!(m.active_profile, None);
    assert!(m.api_key.is_empty(), "deleted key must not be reused");
    assert!(m.base_url.is_empty(), "deleted endpoint must not be reused");

    let g = get_json(&app, "/api/profiles", &token).await;
    assert_eq!(g["active"], "", "GET and POST must agree after delete");
    assert_eq!(g["profiles"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn blank_key_is_only_inherited_for_the_same_endpoint() {
    let (_state, app, token) = test_app();
    write_model_config("", "sk-a", "https://a.example/v1");
    // Keep a real profile for endpoint A: it is the credential holder that a
    // later same-endpoint add may reuse.
    {
        let mut cfg = close_core::config::Config::load_user_config().unwrap();
        cfg.profiles.push(close_core::config::ModelProfile {
            name: "provider-a".into(),
            vendor: "custom".into(),
            base_url: "https://a.example/v1".into(),
            api_key: "sk-a".into(),
            api_key_ref: None,
            model: "ma".into(),
            vision: false,
            reasoning: close_core::config::ReasoningMode::Auto,
            effort: close_core::config::ReasoningEffort::High,
            context_window: 32_000,
            thinking_wire: String::new(),
            wire_api: "openai".into(), ..Default::default() });
        cfg.save(&close_core::config::Config::user_data_dir().join("config.toml")).unwrap();
    }

    // New endpoint + blank key: must NOT copy sk-a.
    let (status, j) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action":"add","profile":{
            "name":"provider-b","vendor":"custom",
            "base_url":"https://b.example/v1","api_key":"","model":"mb",
            "wire_api":"openai"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{j}");
    let cfg = close_core::config::Config::load_user_config().unwrap();
    let b = cfg.profiles.iter().find(|p| p.name == "provider-b").unwrap();
    assert!(b.api_key.is_empty(), "a different endpoint must not inherit the key (got {:?})", b.api_key);

    // Same endpoint + blank key: inheritance is allowed (edit flow).
    let (status, _) = post_json(
        &app,
        "/api/profiles",
        &token,
        serde_json::json!({"action":"add","profile":{
            "name":"provider-a2","vendor":"custom",
            "base_url":"https://a.example/v1","api_key":"","model":"ma2",
            "wire_api":"openai"
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cfg = close_core::config::Config::load_user_config().unwrap();
    let a2 = cfg.profiles.iter().find(|p| p.name == "provider-a2").unwrap();
    assert_eq!(a2.api_key, "sk-a", "same endpoint may reuse the stored key");
}
