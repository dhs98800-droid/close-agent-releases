//! v3.2 GUI/CLI shared tool surface: new tool families, present deliverable
//! persistence + SSE + /api/deliverables, real SQLite session-query provider,
//! and the tool-parity.js frontend module.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn app_with_db() -> (
    tempfile::TempDir,
    axum::Router,
    Arc<ServerState>,
    tokio::sync::broadcast::Receiver<AgentEvent>,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("tools.db")).unwrap();
    db.create_session("s1", "Parser fixes", "2026-01-01T00:00:00Z").unwrap();
    db.add_message("s1", "user", "please fix the parser bug", None, "2026-01-01T00:00:00Z").unwrap();
    db.add_message("s1", "assistant", "found parser bug in lexer", None, "2026-01-01T00:01:00Z").unwrap();
    db.add_message("s1", "tool", "tests passed", None, "2026-01-01T00:02:00Z").unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(32);
    let rx = event_tx.subscribe();
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "parity-token".to_string(),
    ));
    state.set_active_session("s1".to_string());
    (dir, router(state.clone()), state, rx)
}

async fn get_json(app: &axum::Router, uri: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("authorization", "Bearer parity-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

#[test]
fn shared_registry_exposes_new_tools_and_installs_session_provider() {
    let _dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&_dir.path().join("surface.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(4);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "tok".into(),
    ));
    let tools = close_gui::tool_surface::build_shared_registry(
        state,
        Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    let reg = tools.read();
    for name in [
        "terminal_open",
        "terminal_send",
        "run_code",
        "present",
        "document_read",
        "document_create",
        "document_convert",
        "document_render",
        "document_recalculate",
        "session_search",
        "session_event_search",
        "session_trace",
        "session_event_trace",
        "session_event_read",
        "list_session",
        "list_workspace",
        "job_list",
        "job_output",
        "job_kill",
    ] {
        assert!(reg.has(name), "shared tool surface missing {name}");
    }
    assert!(
        close_core::session_query::provider().is_some(),
        "build_shared_registry must install the SQLite session-query provider"
    );
}

#[test]
fn session_provider_reads_real_sqlite_sessions() {
    let (_dir, _app, _state, _rx) = app_with_db();
    let _tools = close_gui::tool_surface::build_shared_registry(
        _state,
        Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    let provider = close_core::session_query::provider().expect("provider installed");
    let sessions = provider.list_sessions(false).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "s1");
    assert_eq!(sessions[0].message_count, 3);
    let filter = close_core::session_query::EventFilter::default();
    let hits = provider.search_events("s1", "lexer", &filter, 10).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].role, "assistant");
    let window = provider.read_event("s1", hits[0].seq, 1, 1).unwrap();
    assert!(window.event.content.contains("lexer"));
    assert_eq!(window.before.len(), 1);
    assert_eq!(window.after.len(), 1);
    let session_hits = provider.search_sessions("parser", &filter, 10).unwrap();
    assert_eq!(session_hits.len(), 1);
    assert_eq!(session_hits[0].session.id, "s1");
    let trace = provider.trace_event("s1", hits[0].seq).unwrap();
    assert!(trace.event.preview.contains("lexer"));
    let ws = provider.list_workspaces().unwrap();
    assert_eq!(ws[0].session_count, 1);
}

#[tokio::test]
async fn present_persists_broadcasts_and_appears_in_api_deliverables() {
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("present.db")).unwrap();
    db.create_session("s-present", "Deliver", "2026-01-01T00:00:00Z").unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(32);
    let mut rx = event_tx.subscribe();
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "present-token".to_string(),
    ));
    let app = router(state.clone());
    let tools = close_gui::tool_surface::build_shared_registry(
        state.clone(),
        Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    let reported = dir.path().join("report.txt");
    std::fs::write(&reported, "deliverable contents").unwrap();
    let ctx = close_core::tool_ctx::ToolExecCtx {
        owner_id: "s-present".into(),
        session_id: "s-present".into(),
        cwd: dir.path().to_path_buf(),
        call_id: "present-call-1".into(),
        turn: 3,
        ..Default::default()
    };
    let res = close_core::tool_ctx::with_ctx(ctx, || {
        tools.read().execute(
            "present",
            serde_json::json!({
                "files": [{"path": "report.txt", "description": "Final report"}]
            }),
            "present-call-1",
        )
    })
    .expect("present executes");
    assert!(res.success, "present failed: {}", res.output);
    assert!(res.output.contains("Presented "), "{}", res.output);

    // Persisted row.
    let rows = state.db.list_presented_deliverables("s-present").unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["description"], "Final report");
    assert_eq!(rows[0]["turn"], 3);

    // SSE event was broadcast.
    let mut saw_event = false;
    while let Ok(evt) = rx.try_recv() {
        if let AgentEvent::DeliverablesPresented { session_id, files, .. } = evt {
            if session_id == "s-present" {
                assert_eq!(files.len(), 1);
                assert!(files[0].path.ends_with("report.txt"));
                saw_event = true;
            }
        }
    }
    assert!(saw_event, "deliverables_presented event was not broadcast");

    // API exposes the presented list alongside the journal items.
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/deliverables?session=s-present")
                .header("authorization", "Bearer present-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["presented_count"], 1, "{body}");
    assert_eq!(body["presented"][0]["description"], "Final report");
    assert!(body["presented"][0]["path"]
        .as_str()
        .unwrap()
        .ends_with("report.txt"));
    let _ = get_json(&app, "/api/deliverables?session=s-present").await;
}

#[test]
fn frontend_tool_parity_module_helpers_and_wiring() {
    let js = include_str!("../web/tool-parity.js");
    let script = format!(
        "var self = {{}};\n{js}\n\
var merged = self.CloseParity._mergeFiles([], [{{path:'/tmp/a.pdf', description:'Report', bytes: 2048}}]);\n\
print(merged.length + '|' + merged[0].path + '|' + self.CloseParity.toolSummary('present', {{files:[1,2]}}) + '|' + self.CloseParity.toolSummary('document_convert', {{input:'/x/a.docx', format:'pdf'}}));",
        js = js
    );
    let out = common::eval(&script);
    assert_eq!(out, "1|/tmp/a.pdf|present 2 file(s)|convert a.docx -> pdf", "{out}");
    let index = include_str!("../web/index.html");
    assert!(index.contains("<script src=\"tool-parity.js\"></script>"));
    assert!(index.contains("tool-parity.css"));
    let shell = include_str!("../web/app-shell.js");
    assert!(shell.contains("deliverables_presented"));
    assert!(shell.contains("CloseParity.onEvent"));
}

#[test]
fn new_tool_families_render_identically_in_gui_and_cli() {
    let table = include_str!("../web/tool_text.js");
    let js = include_str!("../web/tool_card.js");
    let cases = [
        ("present", r#"{"files":[{"path":"/a.pdf"},{"path":"/b.pdf"}]}"#, "ok", "Presented /a.pdf"),
        ("document_convert", r#"{"input":"/tmp/report.docx","format":"pdf"}"#, "ok", "Converted"),
        ("document_convert", r#"{"input":"/tmp/report.docx","format":"pdf"}"#, "error", "Error: failed"),
        ("terminal_open", r#"{"type":"shell","name":"main"}"#, "ok", "started"),
        ("terminal_send", r#"{"sessionId":"pty-1","text":"echo hi"}"#, "ok", "hi"),
        ("run_code", r#"{"code":"1","description":"Count TODO markers"}"#, "ok", "4"),
        ("session_event_read", r#"{"seq":7}"#, "ok", "event"),
        ("job_kill", r#"{"job_id":"job-1"}"#, "ok", "requested"),
        ("document_read", r#"{"input":"/tmp/book.xlsx"}"#, "ok", "read"),
        ("document_read", r#"{"input":"/tmp/book.xlsx"}"#, "error", "Error: missing"),
    ];
    for (name, args, status, result) in cases {
        let ok = status == "ok";
        let script = format!(
            "var self = {{}};\nvar currentLang = 'en';\n{table}\n{js}\nprint(self.CloseToolCard.toolLine({name:?}, {args}, {status:?}, {result:?}));",
        );
        let gui = common::eval(&script);
        let cli = close_cli::tool_row::tool_row_text(name, args, ok, Some(result));
        assert_eq!(gui, cli, "{name} ({status}) GUI/CLI disagree");
        if !ok {
            assert!(gui.contains("failed"), "{name}: failed row must say failed: {gui:?}");
            assert!(!gui.contains(" done") && !gui.contains("Edited ") && !gui.contains("Read file ") && !gui.contains("Ran ") && !gui.contains("Opened ") && !gui.contains("Started "), "{name}: failed row claims completion: {gui:?}");
        }
    }
}
