//! v3.1.2 — manual /compact over the GUI HTTP API (CompactionEngine seam).

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use close_gui::db::Db;
use close_gui::state::{AgentCommand, ServerState};
use http_body_util::BodyExt;
use serde_json::json;
use tokio::sync::broadcast;
use tower::ServiceExt;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn setup(tag: &str) -> (tempfile::TempDir, Arc<ServerState>, String) {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    // Leak the guard for the test duration by boxing is unnecessary: tests in
    // this file run with --test-threads=1; keep the lock only around setup.
    drop(_guard);
    let home = dir.path().join(format!("home-{tag}"));
    let data = dir.path().join(format!("data-{tag}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let db = Db::open_at(&data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel(64);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    (dir, state, token)
}

async fn post_compact(app: &axum::Router, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/compact")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(json!({})))
}

#[tokio::test]
async fn gui_compact_endpoint_folds_history_and_persists_checkpoint() {
    let (dir, state, token) = setup("compact");
    state.db.create_session("sess-compact", "Compact me", "2026-01-01T00:00:00Z").unwrap();
    for i in 0..12 {
        state
            .db
            .add_message("sess-compact", "user", &format!("user question {i} with enough textual detail to count toward the budget xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"), None, &format!("2026-01-01T00:00:{:02}Z", i * 2))
            .unwrap();
        state
            .db
            .add_message("sess-compact", "assistant", &format!("assistant answer {i} with enough textual detail to count toward the budget yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"), None, &format!("2026-01-01T00:00:{:02}Z", i * 2 + 1))
            .unwrap();
    }
    state.set_active_session("sess-compact".into());
    let app = close_gui::server::router(state.clone());

    let (status, body) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["compacted"], true, "{body}");
    assert!(body["text"].as_str().unwrap().starts_with("Compacted "), "{body}");
    assert!(body["shadowed_items"].as_u64().unwrap() >= 1, "{body}");
    let rows = state.db.list_messages("sess-compact").unwrap();
    assert!(
        rows.iter().any(|r| r.role == "system" && close_core::compaction_engine::is_compact_checkpoint_text(&r.content)),
        "compaction checkpoint must be persisted"
    );

    // Second call: the previous checkpoint is the starting point, nothing new to fold.
    let (status, again) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["ok"], true, "{again}");
    assert_eq!(again["compacted"], false, "{again}");
    assert_eq!(again["text"], "No compactable history yet.");

    // No active conversation is an actionable 400.
    state.set_active_session(String::new());
    let (status, err) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["ok"], false);
    drop(dir);
}

#[test]
fn palette_and_i18n_expose_manual_compact_action() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let shell = std::fs::read_to_string(root.join("web/app-shell.js")).unwrap();
    // v4.0.0: the UI string catalog moved from app-core.js to i18n-core.js
    // (eng-depth's nine-locale split); the dictionaries still live in exactly
    // one file and carry both the en and zh labels.
    let core = std::fs::read_to_string(root.join("web/i18n-core.js")).unwrap();
    assert!(shell.contains("apiUrl(\"/api/compact\")"), "palette action must call /api/compact");
    assert!(shell.contains("palette.action.compact"));
    assert_eq!(core.matches("\"palette.action.compact\"").count(), 2, "en + zh label");
    assert_eq!(core.matches("\"compact.done\"").count(), 2);
    assert!(core.contains("立即压缩上下文"));
}

// ---------------------------------------------------------------------------
// v4.0.0 (P1-1): /compact really folds history and uses the model summarizer.
// ---------------------------------------------------------------------------

async fn seed_twelve_rounds(state: &Arc<ServerState>, session: &str) {
    state.db.create_session(session, "Compact me", "2026-01-01T00:00:00Z").unwrap();
    for i in 0..12 {
        state
            .db
            .add_message(
                session,
                "user",
                &format!("user question {i} with enough textual detail to count toward the budget xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
                None,
                &format!("2026-01-01T00:00:{:02}Z", i * 2),
            )
            .unwrap();
        state
            .db
            .add_message(
                session,
                "assistant",
                &format!("assistant answer {i} with enough textual detail to count toward the budget yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy"),
                None,
                &format!("2026-01-01T00:00:{:02}Z", i * 2 + 1),
            )
            .unwrap();
    }
}

struct EnvRestore {
    force_mock: Option<String>,
    mock_reply: Option<String>,
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match &self.force_mock {
            Some(v) => std::env::set_var("CLOSE_CODE_FORCE_MOCK", v),
            None => std::env::remove_var("CLOSE_CODE_FORCE_MOCK"),
        }
        match &self.mock_reply {
            Some(v) => std::env::set_var("CLOSE_CODE_MOCK_REPLY", v),
            None => std::env::remove_var("CLOSE_CODE_MOCK_REPLY"),
        }
    }
}

#[tokio::test]
async fn gui_compact_folds_history_and_uses_model_summary_when_configured() {
    let (_dir, state, token) = setup("compact-model");
    // Scripted mock provider: the summarizer goes through the real provider
    // seam (ProviderSummarizer -> provider.chat) and returns this text.
    let _env = EnvRestore {
        force_mock: std::env::var("CLOSE_CODE_FORCE_MOCK").ok(),
        mock_reply: std::env::var("CLOSE_CODE_MOCK_REPLY").ok(),
    };
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    std::env::set_var("CLOSE_CODE_MOCK_REPLY", "MODEL_SUMMARY_ALPHA keeps the roadmap");
    seed_twelve_rounds(&state, "sess-model").await;
    state.set_active_session("sess-model".into());
    let app = close_gui::server::router(state.clone());

    let (status, body) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["compacted"], true, "{body}");
    assert_eq!(body["summarizer"], "model", "{body}");
    assert_eq!(body["degraded"], false, "{body}");

    let rows = state.db.list_messages("sess-model").unwrap();
    assert!(
        rows.len() < 24,
        "compaction must fold the old rows out of the projection, got {} rows",
        rows.len()
    );
    assert!(
        rows.iter().all(|r| r.role == "system"),
        "only the checkpoint system row may remain: {:?}",
        rows.iter().map(|r| (r.role.clone(), r.content.chars().take(40).collect::<String>())).collect::<Vec<_>>()
    );
    let summary = rows
        .iter()
        .find(|r| close_core::compaction_engine::is_compact_checkpoint_text(&r.content))
        .expect("framed checkpoint row");
    assert!(
        summary.content.contains("MODEL_SUMMARY_ALPHA"),
        "checkpoint must carry the model summary: {}",
        summary.content
    );
    assert!(
        rows.iter().all(|r| !r.content.contains("user question 0")),
        "old messages must no longer be in the projection"
    );
}

#[tokio::test]
async fn gui_compact_boundary_keeps_messages_written_during_the_summary_call() {
    let (_dir, state, _token) = setup("compact-race");
    seed_twelve_rounds(&state, "sess-race").await;
    // Snapshot at the start of /compact (what compact_session_blocking does
    // before the slow model summary call).
    let (rows, boundary) = state.db.compaction_snapshot("sess-race").unwrap();
    assert!(!rows.is_empty());
    // A new turn writes messages while the summarizer is still running.
    state
        .db
        .add_message(
            "sess-race",
            "user",
            "NEW_TURN_DURING_COMPACT marker",
            None,
            "2026-01-01T01:00:00Z",
        )
        .unwrap();
    state
        .db
        .add_message(
            "sess-race",
            "assistant",
            "NEW_ANSWER_DURING_COMPACT marker",
            None,
            "2026-01-01T01:00:01Z",
        )
        .unwrap();
    // The replacement folds only the snapshot boundary.
    state
        .db
        .add_compaction_replacement_until(
            "sess-race",
            "Compacted checkpoint: OLD SUMMARY",
            "2026-01-01T01:00:02Z",
            Some(boundary),
        )
        .unwrap();
    let after = state.db.list_messages("sess-race").unwrap();
    assert!(
        after.iter().any(|r| r.role == "user" && r.content.contains("NEW_TURN_DURING_COMPACT")),
        "messages written during compaction must stay in the projection: {after:?}"
    );
    assert!(
        after.iter().any(|r| r.content.contains("NEW_ANSWER_DURING_COMPACT")),
        "assistant reply written during compaction must stay visible"
    );
    assert!(
        after.iter().any(|r| r.role == "system" && r.content.contains("OLD SUMMARY")),
        "checkpoint must be present"
    );
    assert!(
        after.iter().all(|r| !r.content.contains("user question 0")),
        "old snapshot history must be folded out"
    );
}

#[tokio::test]
async fn repeated_compact_keeps_only_the_latest_checkpoint_row() {
    let (_dir, state, token) = setup("compact-repeat");
    let _env = EnvRestore {
        force_mock: std::env::var("CLOSE_CODE_FORCE_MOCK").ok(),
        mock_reply: std::env::var("CLOSE_CODE_MOCK_REPLY").ok(),
    };
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    std::env::set_var("CLOSE_CODE_MOCK_REPLY", "SUMMARY_ONE_FIRST");
    seed_twelve_rounds(&state, "sess-repeat").await;
    state.set_active_session("sess-repeat".into());
    let app = close_gui::server::router(state.clone());

    let (status, first) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["compacted"], true, "{first}");
    let rows = state.db.list_messages("sess-repeat").unwrap();
    assert_eq!(
        rows.iter().filter(|r| r.role == "system").count(),
        1,
        "one checkpoint after first compact: {rows:?}"
    );

    // More history arrives, then a second /compact runs.
    for i in 0..12 {
        state
            .db
            .add_message(
                "sess-repeat",
                "user",
                &format!("second round question {i} with enough detail zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
                None,
                &format!("2026-01-01T02:00:{:02}Z", i * 2),
            )
            .unwrap();
        state
            .db
            .add_message(
                "sess-repeat",
                "assistant",
                &format!("second round answer {i} with enough detail wwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwwww"),
                None,
                &format!("2026-01-01T02:00:{:02}Z", i * 2 + 1),
            )
            .unwrap();
    }
    std::env::set_var("CLOSE_CODE_MOCK_REPLY", "SUMMARY_TWO_SECOND");
    let (status, second) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["compacted"], true, "second compact must fold new history: {second}");

    let rows = state.db.list_messages("sess-repeat").unwrap();
    let sys: Vec<&close_gui::db::MessageRow> = rows.iter().filter(|r| r.role == "system").collect();
    assert_eq!(
        sys.len(),
        1,
        "repeated compaction must not accumulate old checkpoint system rows: {sys:?}"
    );
    assert!(sys[0].content.contains("SUMMARY_TWO_SECOND"), "{}", sys[0].content);
    assert!(
        !rows.iter().any(|r| r.content.contains("SUMMARY_ONE_FIRST")),
        "old checkpoint must be gone from the projection/history/export: {rows:?}"
    );
    assert!(
        rows.iter().all(|r| r.role == "system"),
        "all old non-system rows must be folded: {:?}",
        rows.iter().map(|r| (r.role.clone(), r.content.chars().take(40).collect::<String>())).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn gui_compact_without_model_marks_deterministic_fallback_and_folds_rows() {
    let (_dir, state, token) = setup("compact-degraded");
    seed_twelve_rounds(&state, "sess-degraded").await;
    state.set_active_session("sess-degraded".into());
    let app = close_gui::server::router(state.clone());
    let (status, body) = post_compact(&app, &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["compacted"], true, "{body}");
    assert_eq!(body["summarizer"], "deterministic", "{body}");
    assert_eq!(body["degraded"], true, "{body}");
    assert!(
        body["degraded_reason"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "the degraded response must name the reason: {body}"
    );
    let rows = state.db.list_messages("sess-degraded").unwrap();
    assert!(rows.len() < 24, "old rows must be folded, got {}", rows.len());
    assert!(rows.iter().all(|r| r.role == "system"));
}
