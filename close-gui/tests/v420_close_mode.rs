//! v4.2.0 — Close (Beta) local orchestration fixes.
//!
//! Real defects fixed in this release:
//! 1. a task left in `reviewing` when the process exited (the worker had already
//!    completed) was marked `stopped` on restart, throwing away completed work;
//! 2. the completion-summary token could fire for an item that still had
//!    `planned` tasks, and was consumed forever when the runtime refused the
//!    summary turn;
//! 3. `close_status` cut each task result at 160 characters and the brief at
//!    1200 — the exact “what is unverified” detail the summary turn needs;
//! 4. a blank task title could be stored by `plan_tasks`.

use std::sync::Arc;

use close_core::tool::{ToolArgs, ToolRegistry};
use close_gui::db::Db;
use close_gui::state::{AgentCommand, ServerState};
use serde_json::json;

fn temp_db(tag: &str) -> (tempfile::TempDir, Db, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{tag}.db"));
    let db = Db::open_at(&path).unwrap();
    (dir, db, path)
}

fn claim_first(db: &Db, item_id: &str, session: &str) -> items::PlannedTask {
    items::claim_planned_task(
        db,
        item_id,
        "1",
        session,
        &"2026-12-23T00:00:00Z".to_string(),
        |p| format!("[Close] {}", p.title),
    )
    .unwrap()
    .expect("a planned row")
}

use close_gui::items;

#[test]
fn a_reviewing_task_converges_to_done_when_the_app_restarted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review_recover.db");
    let (item_id, task_session);
    {
        let db = Db::open_at(&path).unwrap();
        let item = items::create_item_owned(&db, "Ship", "goal", "", "close-1").unwrap();
        item_id = item.id.clone();
        items::plan_tasks(&db, &item.id, &[("write page".into(), "renders at 1440".into())])
            .unwrap();
        claim_first(&db, &item.id, "s-review");
        items::mark_task_running(&db, "s-review").unwrap();
        items::settle_task(&db, "s-review", "completed", "page shipped; mobile untested")
            .unwrap();
        items::set_task_reviewing(&db, "s-review").unwrap();
        task_session = "s-review".to_string();
        // The process that owned the task is gone.
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute(
            "UPDATE item_tasks SET owner_pid=999999 WHERE session_id=?1",
            [&task_session],
        )
        .unwrap();
    }
    // Re-open: the startup sweep runs.
    let db = Db::open_at(&path).unwrap();
    let detail = items::get_item(&db, &item_id).unwrap().unwrap();
    let task = detail.tasks.iter().find(|t| t.session_id == task_session).unwrap();
    assert_eq!(
        task.status,
        items::TASK_DONE,
        "the worker had already finished; an interrupted review must not discard completed work"
    );
    assert!(
        task.result.contains("page shipped; mobile untested"),
        "the original result stays intact: {}",
        task.result
    );
    assert!(
        task.result.contains("Review interrupted"),
        "the row says the advisory review was interrupted: {}",
        task.result
    );
    assert_eq!(
        detail.item.status,
        items::ITEM_DONE,
        "the item can finish once the completed task returns to done"
    );
    assert!(
        detail.item.brief.contains("Task review interrupted: write page"),
        "the brief records the interruption honestly: {}",
        detail.item.brief
    );
}

#[test]
fn summary_token_skips_planned_rows_and_can_be_released_after_a_failed_send() {
    let (_dir, db, _path) = temp_db("summary_token");
    let item = items::create_item_owned(&db, "Ship", "goal", "", "close-1").unwrap();
    items::plan_tasks(&db, &item.id, &[("only task".into(), "accept".into())]).unwrap();
    claim_first(&db, &item.id, "s-1");
    items::mark_task_running(&db, "s-1").unwrap();
    items::settle_task(&db, "s-1", "completed", "done").unwrap();

    // The token fires once for a really finished item.
    assert_eq!(
        items::take_summary_token(&db, &item.id).unwrap().as_deref(),
        Some("close-1")
    );
    assert!(
        items::take_summary_token(&db, &item.id).unwrap().is_none(),
        "the token is atomic: a second review cannot double-fire"
    );
    // The runtime refused the summary turn: release the token so it can fire
    // again; it was previously consumed forever.
    assert!(items::release_summary_token(&db, &item.id).unwrap());
    assert_eq!(
        items::take_summary_token(&db, &item.id).unwrap().as_deref(),
        Some("close-1")
    );
    assert!(
        items::release_summary_token(&db, &item.id).unwrap(),
        "the second take was consumed too, so it can be released again"
    );
    assert!(
        !items::release_summary_token(&db, &item.id).unwrap(),
        "nothing left to release"
    );

    // A manually marked-done item that still has a PLANNED task must not get a
    // completion summary: the plan is not finished.
    let item2 = items::create_item_owned(&db, "Other", "goal", "", "close-2").unwrap();
    items::plan_tasks(
        &db,
        &item2.id,
        &[("a".into(), "".into()), ("b".into(), "".into())],
    )
    .unwrap();
    claim_first(&db, &item2.id, "s-2");
    items::mark_task_running(&db, "s-2").unwrap();
    items::settle_task(&db, "s-2", "completed", "done").unwrap();
    items::set_item_status(&db, &item2.id, items::ITEM_DONE).unwrap();
    assert!(
        items::take_summary_token(&db, &item2.id).unwrap().is_none(),
        "a planned row still waiting means the item is not finished"
    );
}

#[test]
fn plan_tasks_refuses_a_blank_title_without_touching_the_old_plan() {
    let (_dir, db, _path) = temp_db("plan_blank");
    let item = items::create_item(&db, "Plan", "goal", "").unwrap();
    items::plan_tasks(&db, &item.id, &[("keep me".into(), "note".into())]).unwrap();
    let err = items::plan_tasks(
        &db,
        &item.id,
        &[("new one".into(), "".into()), ("   ".into(), "".into())],
    )
    .unwrap_err();
    assert!(err.to_string().contains("a task needs a title"), "{err}");
    let rows = items::planned_rows(&db, &item.id).unwrap();
    assert_eq!(rows.len(), 1, "the previous plan is intact");
    assert_eq!(rows[0].0, "keep me");
}

#[test]
fn brief_tail_marks_the_cut_instead_of_dropping_it_silently() {
    let short = "one line";
    assert_eq!(close_gui::close_ops::brief_tail(short, 100), short);
    let long = format!("START-{}", "a".repeat(80)) + &"-END".repeat(5);
    let tail = close_gui::close_ops::brief_tail(&long, 20);
    assert!(tail.starts_with("(... earlier brief omitted ...)\n"), "{tail}");
    assert!(tail.ends_with("-END"), "the newest text is kept: {tail}");
    assert!(!tail.contains("START-"), "the old head is the omitted part: {tail}");
}

#[test]
fn close_status_shows_the_full_result_and_a_longer_brief() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close_status.db");
    let item_id;
    {
        let db = Db::open_at(&path).unwrap();
        let item = items::create_item_owned(&db, "Ship", "goal", "", "close-status").unwrap();
        item_id = item.id.clone();
        items::dispatch_task(&db, &item.id, "s-status", "write page", "prompt").unwrap();
        drop(db);
        let long_result = format!("{}TAIL-MARKER", "R".repeat(320));
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute(
            "UPDATE item_tasks SET status='done', result=?1 WHERE session_id='s-status'",
            [&long_result],
        )
        .unwrap();
        raw.execute(
            "UPDATE items SET status='done', brief=?1 WHERE id=?2",
            rusqlite::params![
                format!("EARLY-{}-MID-MARKER-{}-LATE", "x".repeat(1400), "y".repeat(1400)),
                item_id
            ],
        )
        .unwrap();
    }
    let db = Db::open_at(&path).unwrap();
    let (etx, _) = tokio::sync::broadcast::channel::<close_gui::events::AgentEvent>(32);
    let (ctx, _crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        etx,
        ctx,
        db,
        "token".to_string(),
    ));
    let registry = ToolRegistry::new();
    close_gui::close_ops::register_tools(&registry, state.clone());
    let tool = registry.tool("close_status").expect("close_status");
    let _ = item_id;

    close_gui::close_ops::set_turn_session("close-status");
    let args: ToolArgs = json!({});
    let out = tool.run(args).expect("close_status ok");
    assert!(
        out.contains("TAIL-MARKER"),
        "the result must not be cut at 160 chars: {out}"
    );
    assert!(
        out.contains("MID-MARKER"),
        "the brief tail must carry more than the last 1200 chars: {out}"
    );
    assert!(out.contains("LATE"), "the newest brief text is present: {out}");
}
