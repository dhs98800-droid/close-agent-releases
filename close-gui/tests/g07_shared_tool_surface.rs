//! v3.1.1 (G07) — the shared tool surface really has the GUI-only tools.
//!
//! `close_gui::tool_surface::build_shared_registry` is now the single place
//! that registers built-ins + `recall` + Close ops + bridges + MCP/WASM +
//! `bg_*`. These tests hold the surface itself: the names are present and the
//! tools really execute against the shared SQLite store.

use std::sync::Arc;

use serde_json::json;

use close_core::provider::ProviderRegistry;
use close_gui::close_ops::set_turn_session;
use close_gui::db::Db;
use close_gui::state::ServerState;

fn temp_state(tag: &str) -> (tempfile::TempDir, Arc<ServerState>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("g07-{tag}.db"));
    let db = Db::open_at(&path).expect("temp db");
    (dir, Arc::new(ServerState::headless(db)))
}

fn names(reg: &close_core::tool::ToolRegistry) -> Vec<String> {
    reg.specs().into_iter().map(|s| s.name).collect()
}

#[test]
fn shared_surface_contains_recall_close_ops_bridges_and_bg_tools() {
    let (_dir, state) = temp_state("surface");
    let reg = close_gui::tool_surface::build_shared_registry(
        state,
        Arc::new(ProviderRegistry::new()),
    );
    let names = names(&reg.read());
    for wanted in [
        "bg_start",
        "bg_read",
        "bg_append",
        "bg_stop",
        "bg_list",
        "recall",
        "close_plan",
        "close_dispatch",
        "close_status",
        "lsp_bridge",
        "mcp_bridge",
    ] {
        assert!(
            names.iter().any(|n| n == wanted),
            "shared surface is missing {wanted}; got {names:?}"
        );
    }
}

#[test]
fn recall_from_the_shared_registry_reads_the_turn_conversation() {
    let (_dir, state) = temp_state("recall");
    state
        .db
        .create_session("session-a", "Recall test", "2026-01-01T00:00:00Z")
        .unwrap();
    state
        .db
        .add_message(
            "session-a",
            "user",
            "remember the purple zebra migration",
            None,
            "2026-01-01T00:00:01Z",
        )
        .unwrap();
    // Another conversation must not leak in when this turn names its own id.
    state
        .db
        .create_session("session-b", "Other", "2026-01-01T00:00:00Z")
        .unwrap();
    state
        .db
        .add_message(
            "session-b",
            "user",
            "purple zebra lives here too",
            None,
            "2026-01-01T00:00:02Z",
        )
        .unwrap();

    let reg = close_gui::tool_surface::build_shared_registry(
        state,
        Arc::new(ProviderRegistry::new()),
    );
    set_turn_session("session-a");
    let tool = reg.read().tool("recall").expect("recall registered");
    let out = tool
        .run(json!({ "query": "purple zebra", "k": 5 }))
        .expect("recall must run");
    assert!(
        out.contains("migration"),
        "recall did not return the current conversation's hit: {out}"
    );
}

#[test]
fn bg_tools_are_executable_and_reject_bad_args_actionably() {
    let (_dir, state) = temp_state("bg");
    let reg = close_gui::tool_surface::build_shared_registry(
        state,
        Arc::new(ProviderRegistry::new()),
    );
    set_turn_session("session-bg");
    let list = reg.read().tool("bg_list").expect("bg_list registered");
    let out = list.run(json!({})).expect("bg_list must run");
    let v: serde_json::Value = serde_json::from_str(&out).expect("bg_list JSON");
    assert!(
        v.get("jobs").is_some(),
        "bg_list must include jobs: {out}"
    );
    assert!(
        v.get("job_limit").is_some(),
        "bg_list must include job_limit: {out}"
    );

    let start = reg.read().tool("bg_start").expect("bg_start registered");
    let err = start
        .run(json!({}))
        .expect_err("bg_start with no kind must be refused");
    let msg = err.to_string();
    assert!(
        msg.contains("kind"),
        "bg_start rejection must name the missing kind parameter: {msg}"
    );
}

#[test]
fn headless_state_starts_with_no_selected_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("headless.db");
    let db = Db::open_at(&path).unwrap();
    db.create_session("s-latest", "Latest", "2026-01-01T00:00:00Z")
        .unwrap();
    let state = ServerState::headless(db);
    assert!(
        state.active_session_id().is_empty(),
        "a headless CLI/TUI state must not silently pick an unrelated conversation"
    );
    state.set_active_session("s-turn".to_string());
    assert_eq!(state.active_session_id(), "s-turn");
}
