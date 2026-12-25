//! v3.0.6 (I-42) — a close_* tool that could not write must not report success.
//!
//! The tools answered `Ok("close_plan failed: …")` on a database error. To the
//! harness that is a SUCCESSFUL call (`success: out.is_ok()`): the card showed a
//! tick, the failure never reached `Evidence.failures`, and the model's "planned"
//! was the only trace of a plan that was never written.
//!
//! The failure here is real, not mocked: the Close tables are dropped out from
//! under the tool, which is exactly the class of error (schema drift, a damaged
//! database) the honest answer matters for.

use std::sync::Arc;

use close_core::tool::{ToolArgs, ToolRegistry};
use close_gui::state::{AgentCommand, ServerState};

fn state_with_db(dir: &std::path::Path) -> (Arc<ServerState>, std::path::PathBuf) {
    let path = dir.join("test.db");
    let db = close_gui::db::Db::open_at(&path).expect("temp db");
    let (etx, _) = tokio::sync::broadcast::channel(32);
    let (ctx, _crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        etx,
        ctx,
        db,
        "token".to_string(),
    ));
    (state, path)
}

#[test]
fn a_close_tool_that_cannot_write_returns_an_error() {
    let dir = std::env::temp_dir().join(format!(
        "close_ops_honesty_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (state, db_path) = state_with_db(&dir);
    // The item exists, so the tool gets past its own preconditions.
    let item = close_gui::items::create_item(&state.db, "Ship it", "goal", "").expect("item");
    assert!(!item.id.is_empty());

    let registry = ToolRegistry::new();
    close_gui::close_ops::register_tools(&registry, state.clone());
    let tool = registry.tool("close_plan").expect("close_plan is registered");

    // Pull the table out from under the tool through a SECOND connection — the
    // same shape as a schema-drift error in the field, and no platform-specific
    // permission tricks.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("DROP TABLE item_tasks").unwrap();
    }

    close_gui::close_ops::set_turn_session("s-close");
    let args: ToolArgs = serde_json::json!({
        "goal": "ship the thing",
        "tasks": [{"title": "write the page", "note": "one page"}]
    });
    let out = tool.run(args);

    assert!(
        out.is_err(),
        "a write that did not happen must be an Err, not a sentence in an Ok: {}",
        match &out {
            Ok(s) => s.clone(),
            Err(e) => e.to_string(),
        }
    );
    let msg = out.unwrap_err().to_string();
    assert!(
        msg.contains("close_plan failed"),
        "and it must still say which tool failed: {msg}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
