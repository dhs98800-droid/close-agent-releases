//! v3.1.1 QA blockers (GUI side): startup ordering, send mutex, concurrent DB
//! migration, and the empty-file upload sentence.

use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

fn fn_body(src: &str, needle: &str) -> String {
    let start = src.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
    let open = src[start..].find('{').map(|o| start + o).expect("open brace");
    let mut depth = 0usize;
    for (i, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return src[open..open + i].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated {needle}");
}

#[test]
fn session_search_bindings_are_initialised_before_the_shell_iife_runs() {
    let shell = web("app-shell.js");
    let tools = web("app-tools.js");
    let decl = shell
        .find("const sessionSearchEl = document.getElementById(\"session-search\");")
        .expect("app-shell must declare sessionSearchEl");
    let iife = shell
        .find("if (!sessionSearchEl) return;")
        .expect("app-shell must keep the search IIFE");
    assert!(
        decl < iife,
        "sessionSearchEl is read by the search IIFE before its declaration (TDZ crash)"
    );
    // The shared search state belongs in app-tools.js, where renderSessions
    // reads it, and must not be redeclared in the shell (duplicate top-level
    // let across classic scripts is a SyntaxError).
    assert!(
        tools.contains("let sessionSearchQuery = \"\";"),
        "sessionSearchQuery must live in app-tools.js"
    );
    assert!(
        tools.contains("let sessionLocalQuery = \"\";"),
        "sessionLocalQuery must live next to sessionSearchQuery in app-tools.js"
    );
    let q = tools.find("let sessionSearchQuery = \"\";").unwrap();
    let local = tools.find("let sessionLocalQuery = \"\";").unwrap();
    assert!(q < local, "sessionLocalQuery must follow sessionSearchQuery");
    assert!(
        !shell.contains("let sessionLocalQuery"),
        "app-shell.js must not redeclare sessionLocalQuery"
    );
    assert!(
        !shell.contains("let sessionSearchQuery"),
        "app-shell.js must not redeclare sessionSearchQuery"
    );
}

#[test]
fn send_task_has_an_in_flight_mutex_and_releases_it() {
    let tools = web("app-tools.js");
    let send = fn_body(&tools, "function sendTask()");
    assert!(
        send.contains("if (sendInFlight) return;"),
        "a second send while the first /api/chat is in flight must be a no-op: {send}"
    );
    assert!(
        send.contains("sendInFlight = true;"),
        "sendTask must take the in-flight slot: {send}"
    );
    let chat = fn_body(&tools, "function performChat(");
    assert!(
        chat.contains("sendInFlight = false;"),
        "performChat must release the slot when the request settles: {chat}"
    );
    assert!(
        chat.matches("sendInFlight = false;").count() >= 2,
        "both the resolved and rejected paths must release the slot: {chat}"
    );
    let cancel = fn_body(&tools, "function cancelTask");
    assert!(
        cancel.contains("sendInFlight = false;"),
        "Stop must restore the send entry: {cancel}"
    );
}

#[test]
fn concurrent_open_and_migration_on_a_fresh_database_is_safe() {
    // A database created before the folder_id column: two openers used to both
    // read "column missing" and the loser failed with duplicate column name.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("close.db");
    {
        let conn = rusqlite::Connection::open(&path).expect("seed old db");
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT 'New chat',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );",
        )
        .expect("old schema");
    }
    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let path = path.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            close_gui::db::Db::open_at(&path)
        }));
    }
    for h in handles {
        match h.join().expect("thread") {
            Ok(_) => {}
            Err(e) => panic!("concurrent open failed: {e}"),
        }
    }
    let conn = rusqlite::Connection::open(&path).expect("inspect");
    let mut cols: Vec<String> = Vec::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(sessions)").unwrap();
        for row in stmt.query_map([], |r| r.get::<_, String>(1)).unwrap() {
            cols.push(row.unwrap());
        }
    }
    for want in ["gist", "profile", "archived", "folder_id", "kind"] {
        assert!(cols.iter().any(|c| c == want), "missing migrated column {want}: {cols:?}");
    }
    // Repeat on completely fresh databases (the TUI race measured by QA).
    for round in 0..6 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fresh.db");
        let barrier = Arc::new(Barrier::new(6));
        let mut handles = Vec::new();
        for _ in 0..6 {
            let path = path.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                close_gui::db::Db::open_at(&path)
            }));
        }
        for h in handles {
            if let Err(e) = h.join().expect("thread").map(|_| ()).map_err(|e| e.to_string()) {
                panic!("round {round}: concurrent fresh open failed: {e}");
            }
        }
    }
}

fn test_app() -> (axum::Router, String) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().expect("tempdir");
    let db = close_gui::db::Db::open_at(&dir.path().join("upload.db")).expect("db");
    let token = "upload-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state), token)
}

static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[tokio::test]
async fn uploading_an_empty_file_says_empty_file_not_no_file() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let data_dir = tempfile::tempdir().expect("data dir");
    std::env::set_var("CLOSE_CODE_DATA_DIR", data_dir.path());
    std::env::set_var("CLOSE_CODE_HOME", data_dir.path());
    let (app, token) = test_app();
    let boundary = "----close-qa-boundary";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"empty.txt\"\r\nContent-Type: text/plain\r\n\r\n\r\n--{b}--\r\n",
        b = boundary
    );
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload")
                .header("content-type", format!("multipart/form-data; boundary={boundary}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        ),
    )
    .await
    .expect("upload request timed out")
    .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {text}");
    assert!(
        text.contains("empty_file") && text.to_lowercase().contains("empty file"),
        "an empty upload must be named as an empty file: {text}"
    );
    assert!(
        !text.contains("no_file") && !text.contains("no file provided"),
        "an actual empty file is not 'no file provided': {text}"
    );
}

#[tokio::test]
async fn chat_on_a_brand_new_app_returns_a_real_session_id() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let data_dir = tempfile::tempdir().expect("data dir");
    std::env::set_var("CLOSE_CODE_DATA_DIR", data_dir.path());
    std::env::set_var("CLOSE_CODE_HOME", data_dir.path());
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&data_dir.path().join("chat.db")).expect("db");
    let token = "chat-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(r#"{"input":"hello","mode":"do"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(status, StatusCode::OK, "body: {v}");
    let sid = v["session_id"].as_str().unwrap_or("");
    assert!(
        !sid.is_empty(),
        "a first chat in a fresh app must return the created session id: {v}"
    );
    let sessions = state.db.list_sessions().expect("sessions");
    assert!(
        sessions.iter().any(|s| s.id == sid),
        "the returned session id must exist in the database: {sid} / {sessions:?}"
    );
    assert_eq!(state.active_session_id(), sid);
    assert!(
        v["task_id"].as_str().map(|t| !t.is_empty()).unwrap_or(false),
        "the response must carry the task id: {v}"
    );
}
