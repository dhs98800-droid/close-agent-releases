//! Close (Beta) — items and the tasks dispatched from them.
//!
//! The model is deliberately small, and it is the product's data model rather
//! than a mascot:
//!
//! * an **item** is a durable space: a title, a goal, one status, an optional
//!   local project folder, and a **brief** that only ever grows (a new section
//!   is appended, history is never rewritten);
//! * a **task** is ONE execution session dispatched from that item. Its status
//!   is written back from the runtime (queued → running → needs_you → done /
//!   stopped), so the item's progress is real state in SQLite, not a UI guess;
//! * when a task finishes, the advisor (if configured) reviews the result once
//!   and its verdict is appended to the brief. No advisor means the brief says
//!   so — we never claim a review that did not happen.
//!
//! Phase 1 only: no automatic decomposition, no re-planning, no cross-day
//! tracking, no cloud. Those are explicitly out of scope for 1.4.0.

use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::db::Db;

pub const ITEM_TODO: &str = "todo";
pub const ITEM_IN_PROGRESS: &str = "in_progress";
pub const ITEM_DONE: &str = "done";

pub const TASK_PLANNED: &str = "planned";
pub const TASK_QUEUED: &str = "queued";
pub const TASK_RUNNING: &str = "running";
pub const TASK_REVIEWING: &str = "reviewing";
pub const TASK_NEEDS_YOU: &str = "needs_you";
pub const TASK_DONE: &str = "done";
pub const TASK_STOPPED: &str = "stopped";

/// One durable item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub brief: String,
    pub cwd: String,
}

/// One execution session dispatched from an item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ItemTask {
    pub item_id: String,
    pub session_id: String,
    pub title: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub result: String,
}

/// List row: the item plus the three counters the sidebar/detail need.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemSummary {
    #[serde(flatten)]
    pub item: Item,
    pub tasks_total: i64,
    pub tasks_done: i64,
    pub tasks_needs_you: i64,
}

/// Detail: the item plus its tasks, newest first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemDetail {
    #[serde(flatten)]
    pub item: Item,
    pub tasks: Vec<ItemTask>,
}

fn trim_chars(s: &str, max: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max).collect();
    out.push('…');
    out
}

pub fn create_item(db: &Db, title: &str, goal: &str, cwd: &str) -> Result<Item> {
    create_item_owned(db, title, goal, cwd, "")
}

/// v1.5.0: create an item owned by a Close conversation.
pub fn create_item_owned(
    db: &Db,
    title: &str,
    goal: &str,
    cwd: &str,
    owner_session: &str,
) -> Result<Item> {
    let title = title.trim();
    anyhow::ensure!(!title.is_empty(), "an item needs a title");
    let id = uuid::Uuid::new_v4().to_string();
    let ts = crate::now_iso();
    let item = Item {
        id: id.clone(),
        title: title.to_string(),
        goal: goal.trim().to_string(),
        status: ITEM_TODO.to_string(),
        created_at: ts.clone(),
        updated_at: ts.clone(),
        brief: String::new(),
        cwd: cwd.trim().to_string(),
    };
    db.with_conn(|c| {
        c.execute(
            "INSERT INTO items (id,title,goal,status,created_at,updated_at,brief,cwd,owner_session) \
             VALUES (?1,?2,?3,?4,?5,?5,'',?6,?7)",
            params![item.id, item.title, item.goal, item.status, ts, item.cwd, owner_session.trim()],
        )?;
        Ok(())
    })
    .context("insert item")?;
    Ok(item)
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: row.get(0)?,
        title: row.get(1)?,
        goal: row.get(2)?,
        status: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        brief: row.get(6)?,
        cwd: row.get(7)?,
    })
}

pub fn list_items(db: &Db) -> Result<Vec<ItemSummary>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT i.id,i.title,i.goal,i.status,i.created_at,i.updated_at,i.brief,i.cwd, \
                    (SELECT COUNT(*) FROM item_tasks t WHERE t.item_id=i.id), \
                    (SELECT COUNT(*) FROM item_tasks t WHERE t.item_id=i.id AND t.status=?1), \
                    (SELECT COUNT(*) FROM item_tasks t WHERE t.item_id=i.id AND t.status=?2) \
             FROM items i ORDER BY i.updated_at DESC",
        )?;
        let rows = stmt
            .query_map(params![TASK_DONE, TASK_NEEDS_YOU], |r| {
                Ok(ItemSummary {
                    item: row_to_item(r)?,
                    tasks_total: r.get(8)?,
                    tasks_done: r.get(9)?,
                    tasks_needs_you: r.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get_item(db: &Db, id: &str) -> Result<Option<ItemDetail>> {
    db.with_conn(|c| {
        let item = c
            .query_row(
                "SELECT id,title,goal,status,created_at,updated_at,brief,cwd FROM items WHERE id=?1",
                params![id],
                row_to_item,
            )
            .optional()?;
        let Some(item) = item else { return Ok(None) };
        let mut stmt = c.prepare(
            "SELECT item_id,session_id,title,status,created_at,updated_at,result \
             FROM item_tasks WHERE item_id=?1 ORDER BY created_at DESC",
        )?;
        let tasks = stmt
            .query_map(params![id], |r| {
                Ok(ItemTask {
                    item_id: r.get(0)?,
                    session_id: r.get(1)?,
                    title: r.get(2)?,
                    status: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    result: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(ItemDetail { item, tasks }))
    })
}

/// Append one section to the brief. NEVER rewrites earlier text: the whole
/// point of a brief is that yesterday's conclusion survives today's update.
pub fn append_brief(db: &Db, item_id: &str, body: &str) -> Result<()> {
    let body = body.trim();
    if body.is_empty() {
        return Ok(());
    }
    let ts = crate::now_iso();
    let block = format!("\n\n---\n\n**{ts}**\n\n{body}\n");
    db.with_conn(|c| {
        c.execute(
            "UPDATE items SET brief = brief || ?1, updated_at=?2 WHERE id=?3",
            params![block, ts, item_id],
        )?;
        Ok(())
    })
    .context("append brief")?;
    Ok(())
}

/// The Close conversation's durable item: one per orchestrator session.
pub fn ensure_session_item(
    db: &Db,
    owner_session: &str,
    title: &str,
    goal: &str,
) -> Result<Item> {
    anyhow::ensure!(!owner_session.trim().is_empty(), "a close item needs its session");
    let existing: Option<Item> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT id,title,goal,status,created_at,updated_at,brief,cwd FROM items \
             WHERE owner_session=?1 ORDER BY updated_at DESC LIMIT 1",
            params![owner_session],
            row_to_item,
        )
        .optional()?)
    })?;
    if let Some(item) = existing {
        let goal = goal.trim();
        if !goal.is_empty() && goal != item.goal {
            let ts = crate::now_iso();
            db.with_conn(|c| {
                c.execute(
                    "UPDATE items SET goal=?1, updated_at=?2 WHERE id=?3",
                    params![goal, ts, item.id],
                )?;
                Ok(())
            })?;
        }
        return Ok(item);
    }
    create_item_owned(db, title, goal, "", owner_session)
}

/// Replace the item's PLANNED rows with a new plan. Dispatched rows are never
/// touched: a re-plan must not erase work that is already running.
///
/// v3.0.6 (I-12): the delete and the inserts run in ONE transaction. Without it
/// the DELETE was already committed when the second INSERT could fail (disk
/// full, SQLITE_BUSY, oversized value), leaving "old plan gone, new plan half
/// written" — an unrecoverable state the UI and the brief then disagree about.
pub fn plan_tasks(db: &Db, item_id: &str, tasks: &[(String, String)]) -> Result<usize> {
    anyhow::ensure!(!tasks.is_empty(), "a plan needs at least one task");
    // v4.2.0: a blank title used to become a task row whose rail label and
    // session title were empty; refuse it before the swap so the plan stays
    // actionable (the tool already skips blanks; the store enforces it too).
    for (title, _) in tasks {
        anyhow::ensure!(!title.trim().is_empty(), "a task needs a title");
    }
    let ts = crate::now_iso();
    db.with_conn(|c| {
        c.execute_batch("BEGIN IMMEDIATE")?;
        let swapped: Result<()> = (|| {
            c.execute(
                "DELETE FROM item_tasks WHERE item_id=?1 AND status=?2",
                params![item_id, TASK_PLANNED],
            )?;
            for (title, note) in tasks {
                let planned = format!("plan:{}", uuid::Uuid::new_v4());
                c.execute(
                    "INSERT INTO item_tasks (item_id,session_id,title,status,created_at,updated_at,result) \
                     VALUES (?1,?2,?3,?4,?5,?5,?6)",
                    params![item_id, planned, title.trim(), TASK_PLANNED, ts, note.trim()],
                )?;
            }
            c.execute(
                "UPDATE items SET status=?1, updated_at=?2, summary_at='' WHERE id=?3",
                params![ITEM_IN_PROGRESS, ts, item_id],
            )?;
            Ok(())
        })();
        match swapped {
            Ok(()) => {
                c.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = c.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    })
    .context("plan tasks")?;
    let lines: Vec<String> = tasks
        .iter()
        .enumerate()
        .map(|(i, (t, _))| format!("{}. {}", i + 1, t))
        .collect();
    append_brief(db, item_id, &format!("Plan ({} tasks):\n\n{}", tasks.len(), lines.join("\n")))?;
    Ok(tasks.len())
}

/// The item owned by a Close conversation, if any.
pub fn item_for_session(db: &Db, owner_session: &str) -> Result<Option<Item>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT id,title,goal,status,created_at,updated_at,brief,cwd FROM items \
             WHERE owner_session=?1 ORDER BY updated_at DESC LIMIT 1",
            params![owner_session],
            row_to_item,
        )
        .optional()?)
    })
}

/// A planned row, as the dispatcher needs it.
#[derive(Debug, Clone)]
pub struct PlannedTask {
    pub planned_session: String,
    pub title: String,
    pub note: String,
}

/// Pick a planned row by 1-based index or by title (exact, else substring).
fn pick_planned_row(
    rows: &[(String, String, String)],
    task_ref: &str,
) -> Option<(String, String, String)> {
    if rows.is_empty() {
        return None;
    }
    let wanted = task_ref.trim().to_ascii_lowercase();
    if let Ok(n) = wanted.parse::<usize>() {
        if n >= 1 && n <= rows.len() {
            return Some(rows[n - 1].clone());
        }
        return None;
    }
    rows.iter()
        .find(|(_, t, _)| t.trim().to_ascii_lowercase() == wanted)
        .or_else(|| rows.iter().find(|(_, t, _)| t.to_ascii_lowercase().contains(&wanted)))
        .cloned()
}

/// Pick a planned task by 1-based index or by title (exact, else substring).
pub fn take_planned(db: &Db, item_id: &str, task_ref: &str) -> Result<Option<PlannedTask>> {
    let rows: Vec<(String, String, String)> = db.with_conn(|c| {
        let mut stmt = c.prepare(
            // v3.0.6 (I-35): every row of one plan is written with the SAME
            // created_at, so "index 2 of the plan" depended on whatever order
            // the query planner happened to return — dispatch could run the
            // wrong task. rowid is the insertion order, which IS the plan order.
            "SELECT session_id,title,result FROM item_tasks \
             WHERE item_id=?1 AND status=?2 ORDER BY created_at, rowid",
        )?;
        let v = stmt
            .query_map(params![item_id, TASK_PLANNED], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    })?;
    Ok(pick_planned_row(&rows, task_ref)
        .map(|(planned_session, title, note)| PlannedTask { planned_session, title, note }))
}

/// v3.1.2 (audit P2 #25): ATOMICALLY claim a planned task for dispatch.
///
/// The old path was take_planned (a read), then create_session_kind, then
/// bind_dispatched — three separate statements. Two concurrent dispatches
/// could pick the SAME planned row and both create a `close_task` session; the
/// loser's bind failed and left its session behind as an orphan. Here the
/// selection, the session row and the planned→queued transition share one
/// BEGIN IMMEDIATE transaction, so exactly ONE caller wins and a failure
/// leaves neither a bound task nor a session.
pub fn claim_planned_task(
    db: &Db,
    item_id: &str,
    task_ref: &str,
    real_session: &str,
    ts: &str,
    make_session_title: impl FnOnce(&PlannedTask) -> String,
) -> Result<Option<PlannedTask>> {
    anyhow::ensure!(!real_session.trim().is_empty(), "a dispatched task needs a session");
    db.with_conn(|c| {
        c.execute_batch("BEGIN IMMEDIATE")?;
        let outcome: Result<Option<PlannedTask>> = (|| {
            let rows: Vec<(String, String, String)> = {
                let mut stmt = c.prepare(
                    "SELECT session_id,title,result FROM item_tasks \
                     WHERE item_id=?1 AND status=?2 ORDER BY created_at, rowid",
                )?;
                let v = stmt
                    .query_map(params![item_id, TASK_PLANNED], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                v
            };
            let Some((planned_session, title, note)) = pick_planned_row(&rows, task_ref) else {
                return Ok(None);
            };
            let planned = PlannedTask { planned_session, title, note };
            let session_title: String = make_session_title(&planned);
            let moved = c.execute(
                "UPDATE item_tasks SET session_id=?1, status=?2, updated_at=?3, owner_pid=?7 \
                 WHERE item_id=?4 AND session_id=?5 AND status=?6",
                params![
                    real_session,
                    TASK_QUEUED,
                    ts,
                    item_id,
                    planned.planned_session,
                    TASK_PLANNED,
                    std::process::id() as i64
                ],
            )?;
            anyhow::ensure!(moved == 1, "planned task was claimed by another dispatcher");
            c.execute(
                "INSERT INTO sessions (id, title, created_at, updated_at, kind, folder_id) \
                 VALUES (?1, ?2, ?3, ?3, 'close_task', ?4)",
                params![real_session, session_title, ts, crate::db::DEFAULT_FOLDER_ID],
            )?;
            // Claiming a planned row is the moment the item starts progressing;
            // without this an item whose status was todo stayed todo with a
            // queued task until the runtime got around to mark_task_running.
            c.execute(
                "UPDATE items SET status=?1, updated_at=?2, summary_at='' \
                 WHERE id=?3 AND status<>?1",
                params![ITEM_IN_PROGRESS, ts, item_id],
            )?;
            Ok(Some(planned))
        })();
        match outcome {
            Ok(v) => {
                c.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = c.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    })
}

/// v3.1.2 (audit P2 #25): undo an atomic claim whose runtime send failed.
/// Removes the just-created `close_task` session and returns the planned row
/// to `planned` so it can be dispatched again — never an orphan session.
pub fn release_claimed_task(
    db: &Db,
    item_id: &str,
    claimed_session: &str,
    planned_session: &str,
) -> Result<()> {
    let ts = crate::now_iso();
    db.with_conn(|c| {
        c.execute_batch("BEGIN IMMEDIATE")?;
        let outcome: Result<()> = (|| {
            c.execute(
                "UPDATE item_tasks SET session_id=?1, status=?2, updated_at=?3 \
                 WHERE item_id=?4 AND session_id=?5",
                params![planned_session, TASK_PLANNED, ts, item_id, claimed_session],
            )?;
            c.execute(
                "DELETE FROM sessions WHERE id=?1 AND kind='close_task'",
                params![claimed_session],
            )?;
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                c.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(e) => {
                let _ = c.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    })?;
    let _ = recompute_item_status(db, item_id);
    Ok(())
}

/// Turn a planned row into a dispatched one, preserving its identity.
pub fn bind_dispatched(
    db: &Db,
    item_id: &str,
    planned_session: &str,
    real_session: &str,
) -> Result<()> {
    let ts = crate::now_iso();
    db.with_conn(|c| {
        let n = c.execute(
            "UPDATE item_tasks SET session_id=?1, status=?2, updated_at=?3 \
             WHERE item_id=?4 AND session_id=?5",
            params![real_session, TASK_QUEUED, ts, item_id, planned_session],
        )?;
        anyhow::ensure!(n == 1, "planned task disappeared before dispatch");
        Ok(())
    })
}

/// Planned rows for the rail (title + note).
pub fn planned_rows(db: &Db, item_id: &str) -> Result<Vec<(String, String)>> {
    db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT title,result FROM item_tasks WHERE item_id=?1 AND status=?2 ORDER BY created_at, rowid",
        )?;
        let v = stmt
            .query_map(params![item_id, TASK_PLANNED], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    })
}

/// Record a dispatch. Called before the session starts so the UI can show a
/// queued row immediately; `mark_task_running` moves it when the runtime does.
pub fn dispatch_task(
    db: &Db,
    item_id: &str,
    session_id: &str,
    title: &str,
    prompt: &str,
) -> Result<()> {
    anyhow::ensure!(!session_id.trim().is_empty(), "a task needs its session id");
    let ts = crate::now_iso();
    let title = title.trim().to_string();
    db.with_conn(|c| {
        let exists: Option<String> = c
            .query_row("SELECT id FROM items WHERE id=?1", params![item_id], |r| r.get(0))
            .optional()?;
        anyhow::ensure!(exists.is_some(), "item not found");
        // v3.0.6 (I-35): INSERT OR REPLACE deletes the conflicting row and
        // inserts a new one, so re-dispatching the same (item, session) reset a
        // DONE row to queued — losing its result, its created_at and any review
        // that had run. A dispatch only ever moves a row FORWARD.
        let n = c.execute(
            "INSERT INTO item_tasks \
             (item_id,session_id,title,status,created_at,updated_at,result,owner_pid) \
             VALUES (?1,?2,?3,?4,?5,?5,'',?9) \
             ON CONFLICT(item_id,session_id) DO UPDATE SET \
                status = CASE WHEN item_tasks.status IN (?6,?7,?8) \
                              THEN item_tasks.status ELSE excluded.status END, \
                owner_pid = CASE WHEN item_tasks.status IN (?6,?7,?8) \
                              THEN item_tasks.owner_pid ELSE excluded.owner_pid END, \
                updated_at = excluded.updated_at",
            params![
                item_id,
                session_id,
                title,
                TASK_QUEUED,
                ts,
                TASK_DONE,
                TASK_REVIEWING,
                TASK_STOPPED,
                std::process::id() as i64
            ],
        )?;
        let _ = n;
        // A new task always means the item is in progress again: the old
        // condition (status='todo') left a COMPLETED item showing "Done" while
        // its newly dispatched task sat queued/running.
        c.execute(
            "UPDATE items SET status=?1, updated_at=?2, summary_at='' \
             WHERE id=?3 AND status<>?1",
            params![ITEM_IN_PROGRESS, ts, item_id],
        )?;
        Ok(())
    })
    .context("dispatch task")?;
    append_brief(
        db,
        item_id,
        &format!("Dispatched task: {title}\n\n- session: `{session_id}`\n- prompt: {}", trim_chars(prompt, 400)),
    )?;
    Ok(())
}

/// queued → running. Returns true when a row actually moved.
pub fn mark_task_running(db: &Db, session_id: &str) -> Result<bool> {
    let ts = crate::now_iso();
    db.with_conn(|c| {
        let n = c.execute(
            "UPDATE item_tasks SET status=?1, updated_at=?2 \
             WHERE session_id=?3 AND status=?4",
            params![TASK_RUNNING, ts, session_id, TASK_QUEUED],
        )?;
        if n > 0 {
            c.execute(
                "UPDATE items SET status=?1, updated_at=?2 \
                 WHERE id=(SELECT item_id FROM item_tasks WHERE session_id=?3)",
                params![ITEM_IN_PROGRESS, ts, session_id],
            )?;
        }
        Ok(n > 0)
    })
}

/// The task is waiting on a human decision (ask_user / approval). Only the
/// decision itself is recorded — never process logs.
/// v3.0.6 (I-13): the UPDATE's row count decides whether anything is really
/// waiting on a human. ask_user can arrive after the task already reached a
/// terminal state (cancel / timeout race); the UPDATE then matches 0 rows, and
/// the old code appended the brief anyway. A brief is append-only and can never
/// be revised, so that left a permanent record claiming the task is blocked on
/// a decision nobody is being asked for.
pub fn mark_needs_you(db: &Db, session_id: &str, question: &str) -> Result<bool> {
    let ts = crate::now_iso();
    let (item_id, moved) = db.with_conn(|c| {
        let id: Option<String> = c
            .query_row(
                "SELECT item_id FROM item_tasks WHERE session_id=?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let mut moved = 0usize;
        if id.is_some() {
            moved = c.execute(
                "UPDATE item_tasks SET status=?1, result=?2, updated_at=?3 \
                 WHERE session_id=?4 AND status IN (?5,?6,?7)",
                params![
                    TASK_NEEDS_YOU,
                    trim_chars(question, 500),
                    ts,
                    session_id,
                    TASK_QUEUED,
                    TASK_RUNNING,
                    TASK_NEEDS_YOU
                ],
            )?;
        }
        Ok((id, moved))
    })?;
    if moved == 0 {
        return Ok(false);
    }
    if let Some(ref id) = item_id {
        append_brief(
            db,
            &id,
            &format!("Needs your decision: {}", trim_chars(question, 500)),
        )?;
    }
    Ok(true)
}

/// The human answered; the task is running again.
pub fn clear_needs_you(db: &Db, session_id: &str) -> Result<()> {
    let ts = crate::now_iso();
    db.with_conn(|c| {
        c.execute(
            "UPDATE item_tasks SET status=?1, updated_at=?2 \
             WHERE session_id=?3 AND status=?4",
            params![TASK_RUNNING, ts, session_id, TASK_NEEDS_YOU],
        )?;
        Ok(())
    })
}

/// Write back the turn's terminal state. Returns the item id when the session
/// belonged to an item (the caller may then review it).
pub fn settle_task(
    db: &Db,
    session_id: &str,
    outcome: &str,
    summary: &str,
) -> Result<Option<String>> {
    let task_status = match outcome {
        "completed" => TASK_DONE,
        "failed" | "cancelled" => TASK_STOPPED,
        _ => return Ok(None),
    };
    // A turn can reach a terminal state through more than one path (success
    // path, Err path, the "still cancelling" sweep). Once the row is terminal,
    // a second settlement must not append a contradictory brief entry.
    // v3.0.6 (I-35): the read and the write used to live in two separate lock
    // scopes, so two callers could both read "running", both write a terminal
    // status, and both append a "task finished" line — two contradictory
    // settlements for one turn, and two review spawns. The transition is now one
    // conditional UPDATE whose ROW COUNT decides who owns the settlement.
    let ts = crate::now_iso();
    let summary = trim_chars(summary, 1200);
    let settled: Option<(String, String)> = db.with_conn(|c| {
        let item_id: Option<String> = c
            .query_row(
                "SELECT item_id FROM item_tasks WHERE session_id=?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let Some(item_id) = item_id else {
            return Ok(None);
        };
        let moved = c.execute(
            "UPDATE item_tasks SET status=?1, result=?2, updated_at=?3 \
             WHERE session_id=?4 AND status NOT IN (?5,?6,?7)",
            params![
                task_status,
                summary,
                ts,
                session_id,
                TASK_DONE,
                TASK_STOPPED,
                TASK_REVIEWING
            ],
        )?;
        if moved == 0 {
            // Already settled: the caller must NOT spawn a second review.
            return Ok(None);
        }
        let title: String = c
            .query_row(
                "SELECT title FROM item_tasks WHERE item_id=?1 AND session_id=?2",
                params![item_id, session_id],
                |r| r.get(0),
            )
            .unwrap_or_default();
        Ok(Some((item_id, title)))
    })?;
    let Some((item_id, title)) = settled else {
        return Ok(None);
    };
    append_brief(
        db,
        &item_id,
        &format!(
            "Task finished: {title} — {task_status}\n\n{}",
            if summary.is_empty() { "(no output summary recorded)" } else { &summary }
        ),
    )?;
    recompute_item_status(db, &item_id)?;
    Ok(Some(item_id))
}

/// A completed task is under review: the row says so while the advisor reads
/// the result, instead of pretending the review already happened.
pub fn set_task_reviewing(db: &Db, session_id: &str) -> Result<()> {
    let ts = crate::now_iso();
    let item_id: Option<String> = db.with_conn(|c| {
        let changed = c.execute(
            "UPDATE item_tasks SET status=?1, updated_at=?2 \
             WHERE session_id=?3 AND status=?4",
            params![TASK_REVIEWING, ts, session_id, TASK_DONE],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(c.query_row(
            "SELECT item_id FROM item_tasks WHERE session_id=?1",
            params![session_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })?;
    if let Some(id) = item_id {
        // v3.1.2 follow-up: settle_task had already marked the item done when the
        // last task finished; moving that task to "reviewing" must also move the
        // item back to in_progress, or the rail shows "Done" while the review
        // is still running.
        recompute_item_status(db, &id)?;
    }
    Ok(())
}

/// The review finished (pass, fail, or \"no advisor configured\"); the task row
/// returns to `done` either way — the verdict lives in the brief, not in a
/// status that would imply the result was accepted.
pub fn finish_review(db: &Db, session_id: &str) -> Result<()> {
    let ts = crate::now_iso();
    let item_id: Option<String> = db.with_conn(|c| {
        let changed = c.execute(
            "UPDATE item_tasks SET status=?1, updated_at=?2 \
             WHERE session_id=?3 AND status=?4",
            params![TASK_DONE, ts, session_id, TASK_REVIEWING],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(c.query_row(
            "SELECT item_id FROM item_tasks WHERE session_id=?1",
            params![session_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })?;
    if let Some(id) = item_id {
        // Reviewing used to leave the item stuck on in_progress: the task left
        // "done" while the advisor ran and nothing recomputed it afterwards.
        recompute_item_status(db, &id)?;
    }
    Ok(())
}

/// One task row by its worker session id (v5.0.0: used by the local CLI
/// runtime for status polling, stop detection and --wait reporting).
pub fn task_for_session(db: &Db, session_id: &str) -> Result<Option<ItemTask>> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT item_id,session_id,title,status,created_at,updated_at,result \
             FROM item_tasks WHERE session_id=?1 LIMIT 1",
            params![session_id],
            |r| {
                Ok(ItemTask {
                    item_id: r.get(0)?,
                    session_id: r.get(1)?,
                    title: r.get(2)?,
                    status: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    result: r.get(6)?,
                })
            },
        )
        .optional()?)
    })
}

/// The status of one task row, by worker session id.
pub fn task_status_for(db: &Db, session_id: &str) -> Result<Option<String>> {
    Ok(task_for_session(db, session_id)?.map(|t| t.status))
}

/// Record which process owns a queued task row. Used when the CLI hands a
/// task to a detached local worker so the startup sweep treats it as alive.
pub fn set_task_owner_pid(db: &Db, session_id: &str, pid: i64) -> Result<()> {
    db.with_conn(|c| {
        c.execute(
            "UPDATE item_tasks SET owner_pid=?1 WHERE session_id=?2",
            params![pid, session_id],
        )?;
        Ok(())
    })?;
    Ok(())
}

/// Startup convergence over the shared store (runs the same sweep Db::init
/// performs, for a runtime installed against an already-open database).
pub fn recover_interrupted(db: &Db) -> Result<usize> {
    db.with_conn(|c| recover_interrupted_tasks(c))
}

/// The task's own title (the row the panel shows), by session.
pub fn task_title_for(db: &Db, session_id: &str) -> Option<String> {
    db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT title FROM item_tasks WHERE session_id=?1",
            params![session_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })
    .ok()
    .flatten()
}


/// The Close conversation that owns the item a dispatched task belongs to.
/// Empty / None for a task row with no owner (CLI or legacy items).
pub fn owner_for_task(db: &Db, session_id: &str) -> Result<Option<String>> {
    let owner: Option<String> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT i.owner_session FROM item_tasks t JOIN items i ON i.id=t.item_id \
             WHERE t.session_id=?1 LIMIT 1",
            params![session_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })?;
    Ok(owner.filter(|o| !o.trim().is_empty()))
}

/// The Close conversation that owns an item (empty for CLI/legacy items).
pub fn owner_for_item(db: &Db, item_id: &str) -> Result<Option<String>> {
    db.with_conn(|c| {
        let owner: Option<String> = c
            .query_row(
                "SELECT owner_session FROM items WHERE id=?1",
                params![item_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(owner.filter(|o| !o.trim().is_empty()))
    })
}

/// Claim the one completion-summary turn for an item. Atomic: two reviews that
/// finish at the same time cannot both trigger it. Returns the Close session.
pub fn take_summary_token(db: &Db, item_id: &str) -> Result<Option<String>> {
    let ts = crate::now_iso();
    let changed = db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE items SET summary_at=?1 \
             WHERE id=?2 AND summary_at='' AND status=?3 \
               AND NOT EXISTS (SELECT 1 FROM item_tasks \
                               WHERE item_id=?2 AND status IN (?4,?5,?6,?7,?8))",
            params![ts, item_id, ITEM_DONE, TASK_QUEUED, TASK_RUNNING, TASK_NEEDS_YOU, TASK_REVIEWING, TASK_PLANNED],
        )?)
    })?;
    if changed == 0 {
        return Ok(None);
    }
    owner_for_item(db, item_id)
}

/// v4.2.0: put the summary token back when the runtime refused the summary
/// turn. The token was consumed before the send, so a failed send left the
/// item done with no summary and no way to ever trigger one again.
pub fn release_summary_token(db: &Db, item_id: &str) -> Result<bool> {
    let n = db.with_conn(|c| {
        Ok(c.execute(
            "UPDATE items SET summary_at='' WHERE id=?1 AND summary_at<>''",
            params![item_id],
        )?)
    })?;
    Ok(n > 0)
}

/// The review of a completed task has landed; recompute and let the caller
/// decide whether the whole item is now ready for a summary.
pub fn task_owner_after_review(db: &Db, session_id: &str) -> Result<Option<String>> {
    let item: Option<String> = db.with_conn(|c| {
        Ok(c.query_row(
            "SELECT item_id FROM item_tasks WHERE session_id=?1",
            params![session_id],
            |r| r.get(0),
        )
        .optional()?)
    })?;
    Ok(item)
}

/// The item's status is derived from its tasks, never set by hand here.
pub fn recompute_item_status(db: &Db, item_id: &str) -> Result<String> {
    db.with_conn(|c| recompute_with_conn(c, item_id))
        .context("recompute item status")
}

/// The same derivation on a caller-held connection (used by the startup sweep
/// inside `Db::init`, where the mutex is already held — calling
/// `recompute_item_status` there would deadlock).
pub(crate) fn recompute_with_conn(c: &rusqlite::Connection, item_id: &str) -> Result<String> {
    // v3.1.2 (audit P2 #24): reviewing is work in progress (awaiting review), NOT done —
    // an item whose tasks are all under review was reported done too early.
    // planned rows are counted in `total` as tasks that have not started yet:
    // all-planned is todo, a mix of done + planned is still in progress.
    let (total, done, active, planned): (i64, i64, i64, i64) = c.query_row(
        "SELECT \
            (SELECT COUNT(*) FROM item_tasks WHERE item_id=?1), \
            (SELECT COUNT(*) FROM item_tasks WHERE item_id=?1 AND status=?2), \
            (SELECT COUNT(*) FROM item_tasks WHERE item_id=?1 AND status IN (?3,?4,?5,?6)), \
            (SELECT COUNT(*) FROM item_tasks WHERE item_id=?1 AND status=?7)",
        params![
            item_id,
            TASK_DONE,
            TASK_QUEUED,
            TASK_RUNNING,
            TASK_NEEDS_YOU,
            TASK_REVIEWING,
            TASK_PLANNED
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let status = if total > 0 && done == total {
        ITEM_DONE
    } else if total == 0 || (active == 0 && done == 0 && planned == total) {
        // Nothing has been dispatched yet (or everything is still planned).
        ITEM_TODO
    } else {
        // Work was attempted (done / running / reviewing / waiting / stopped).
        // A stopped-only item is NOT "todo": a failed task must not make the
        // item look like it was never started.
        ITEM_IN_PROGRESS
    };
    let ts = crate::now_iso();
    c.execute(
        "UPDATE items SET status=?1, updated_at=?2 WHERE id=?3",
        params![status, ts, item_id],
    )?;
    Ok(status.to_string())
}

/// v4.3.0: every task of an item that can still be stopped (queued, running or
/// waiting for the user) — the unified-pause work set. Planned rows have not
/// been dispatched and stay planned; done/stopped/reviewing rows are terminal.
pub fn stoppable_tasks(db: &Db, item_id: &str) -> Result<Vec<ItemTask>> {
    let detail = get_item(db, item_id)?
        .ok_or_else(|| anyhow::anyhow!("item not found: {item_id}"))?;
    Ok(detail
        .tasks
        .into_iter()
        .filter(|t| matches!(t.status.as_str(), TASK_QUEUED | TASK_RUNNING | TASK_NEEDS_YOU))
        .collect())
}

/// v4.3.0: unified pause — stop EVERY dispatched task of an item in one
/// consistent transition.
///
/// Rows in queued/running/needs_you move to `stopped` atomically, a clear
/// note is stored for the ones with no result yet, one brief entry records the
/// pause, and the item status is recomputed. The caller is responsible for
/// telling the runtime to cancel the returned sessions (the HTTP route and the
/// Close orchestrator tool both do this immediately after).
pub fn stop_all_tasks(db: &Db, item_id: &str) -> Result<Vec<ItemTask>> {
    let ts = crate::now_iso();
    let note = "Stopped by the user (stop all): the task did not finish.";
    let stopped: Vec<ItemTask> = db.with_conn(|c| {
        let mut stmt = c.prepare(
            "SELECT item_id, session_id, title, status, created_at, updated_at, result \
             FROM item_tasks WHERE item_id=?1 AND status IN (?2,?3,?4) \
             ORDER BY created_at ASC",
        )?;
        let rows: Vec<ItemTask> = stmt
            .query_map(
                params![item_id, TASK_QUEUED, TASK_RUNNING, TASK_NEEDS_YOU],
                |r| {
                    Ok(ItemTask {
                        item_id: r.get(0)?,
                        session_id: r.get(1)?,
                        title: r.get(2)?,
                        status: r.get(3)?,
                        created_at: r.get(4)?,
                        updated_at: r.get(5)?,
                        result: r.get(6)?,
                    })
                },
            )?
            .filter_map(|r| r.ok())
            .collect();
        for row in &rows {
            c.execute(
                "UPDATE item_tasks SET status=?1, \
                    result=CASE WHEN trim(COALESCE(result,''))='' THEN ?2 ELSE result || ' — ' || ?2 END, \
                    updated_at=?3 \
                 WHERE item_id=?4 AND session_id=?5 AND status IN (?6,?7,?8)",
                params![
                    TASK_STOPPED,
                    note,
                    ts,
                    item_id,
                    row.session_id,
                    TASK_QUEUED,
                    TASK_RUNNING,
                    TASK_NEEDS_YOU
                ],
            )?;
        }
        recompute_with_conn(c, item_id)?;
        Ok(rows)
    })?;
    if !stopped.is_empty() {
        let names: Vec<String> = stopped
            .iter()
            .map(|t| format!("{} ({})", t.title, t.session_id))
            .collect();
        append_brief(
            db,
            item_id,
            &format!(
                "All dispatched tasks stopped by the user ({}): {}\n\n{}",
                stopped.len(),
                names.join(", "),
                note
            ),
        )?;
    }
    Ok(stopped)
}

/// v4.3.0: a single dispatched task moved to stopped by the unified pause (or
/// by the per-task stop control before its worker ever started). Keeps the
/// row terminal so a late runtime settlement cannot flip it back or duplicate
/// the brief entry.
pub fn mark_task_stopped_now(db: &Db, session_id: &str, note: &str) -> Result<bool> {
    let ts = crate::now_iso();
    let changed = db.with_conn(|c| {
        let moved = c.execute(
            "UPDATE item_tasks SET status=?1, \
                result=CASE WHEN trim(COALESCE(result,''))='' THEN ?2 ELSE result || ' — ' || ?2 END, \
                updated_at=?3 \
             WHERE session_id=?4 AND status IN (?5,?6,?7)",
            params![TASK_STOPPED, note, ts, session_id, TASK_QUEUED, TASK_RUNNING, TASK_NEEDS_YOU],
        )?;
        if moved > 0 {
            if let Some(item_id) = c
                .query_row(
                    "SELECT item_id FROM item_tasks WHERE session_id=?1",
                    params![session_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                recompute_with_conn(c, &item_id)?;
            }
        }
        Ok(moved > 0)
    })?;
    Ok(changed)
}

/// Startup convergence for Close tasks interrupted by the process exiting.
///
/// A dispatched task is an in-process turn. If the process that owned it is
/// gone (crash / force quit / upgrade), its row can never reach a terminal
/// state from the runtime — without this sweep it stays queued/running/
/// reviewing/needs_you forever after a restart, the rail shows it as still
/// executing, and the item can never finish again. The row is marked stopped
/// with an honest reason and a brief entry, and the item status is recomputed.
///
/// The owning pid is recorded on dispatch, and the same rule as the bg_jobs
/// sweep applies: a row owned by this very process or by another LIVE process
/// sharing the database (the CLI, a second open in tests) is left alone.
pub fn recover_interrupted_tasks(conn: &rusqlite::Connection) -> Result<usize> {
    let now = crate::now_iso();
    let rows: Vec<(String, String, String, String, Option<i64>)> = {
        let mut stmt = conn.prepare(
            "SELECT item_id, session_id, title, status, owner_pid FROM item_tasks \
             WHERE status IN ('queued','running','needs_you','reviewing')",
        )?;
        let v = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        v
    };
    let mut interrupted: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    // v4.2.0: a row in `reviewing` means the worker ALREADY finished; only the
    // advisory review was interrupted. Marking it stopped threw away completed
    // work (the item could never reach done). It converges to done with a note
    // that the verdict was not recorded.
    let mut review_interrupted: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (item_id, session_id, title, status, owner) in rows {
        let keep = match owner {
            Some(pid) if pid == std::process::id() as i64 => true,
            Some(pid) if pid > 0 => crate::process_alive::is_alive(pid as u32),
            _ => false,
        };
        if keep {
            continue;
        }
        if status == "reviewing" {
            conn.execute(
                "UPDATE item_tasks SET status=?1, result = result || ?2, updated_at=?3 \
                 WHERE item_id=?4 AND session_id=?5 AND status=?6",
                params![
                    TASK_DONE,
                    "\n\nReview interrupted: the app exited before the review finished; the task stays done.",
                    now,
                    item_id,
                    session_id,
                    status
                ],
            )?;
            review_interrupted.entry(item_id).or_default().push(title);
            continue;
        }
        let why = match status.as_str() {
            "needs_you" => "Interrupted: the task was waiting for your decision when the app exited; marked stopped, and it can be dispatched again.",
            _ => "Interrupted: the task was not finished when the app exited; marked stopped, and it can be dispatched again.",
        };
        conn.execute(
            "UPDATE item_tasks SET status=?1, result=?2, updated_at=?3 \
             WHERE item_id=?4 AND session_id=?5 AND status=?6",
            params![TASK_STOPPED, why, now, item_id, session_id, status],
        )?;
        interrupted.entry(item_id).or_default().push(title);
    }
    let count: usize = interrupted.values().map(|v| v.len()).sum::<usize>()
        + review_interrupted.values().map(|v| v.len()).sum::<usize>();
    for (item_id, titles) in &interrupted {
        let block = format!(
            "\n\n---\n\n**{now}**\n\nTask interrupted: {} — the app exited before the task finished; marked stopped and can be dispatched again.\n",
            titles.join(", ")
        );
        conn.execute(
            "UPDATE items SET brief = brief || ?1, updated_at=?2 WHERE id=?3",
            params![block, now, item_id],
        )?;
        let _ = recompute_with_conn(conn, item_id)?;
    }
    for (item_id, titles) in &review_interrupted {
        let block = format!(
            "\n\n---\n\n**{now}**\n\nTask review interrupted: {} — the task finished and stays done; the review verdict was not recorded and the output above is intact.\n",
            titles.join(", ")
        );
        conn.execute(
            "UPDATE items SET brief = brief || ?1, updated_at=?2 WHERE id=?3",
            params![block, now, item_id],
        )?;
        let _ = recompute_with_conn(conn, item_id)?;
    }
    Ok(count)
}

/// Manual status change (the panel's "mark done / reopen").
///
/// v3.0.6 (I-07): returns whether a row actually changed. `execute`'s row count
/// used to be discarded, so an unknown id came back as `Ok(())}` and the handler
/// answered 200 `{ok:true}` — the UI showed "marked done" for a write that never
/// happened.
pub fn set_item_status(db: &Db, item_id: &str, status: &str) -> Result<bool> {
    anyhow::ensure!(
        matches!(status, ITEM_TODO | ITEM_IN_PROGRESS | ITEM_DONE),
        "unknown item status: {status}"
    );
    let ts = crate::now_iso();
    let changed = db.with_conn(|c| {
        let n = c.execute(
            "UPDATE items SET status=?1, updated_at=?2 WHERE id=?3",
            params![status, ts, item_id],
        )?;
        Ok(n)
    })?;
    Ok(changed > 0)
}

/// The model-visible question sent to the advisor for a Close task review
/// (v4.0.1: one English constant, testable).
pub const REVIEW_QUESTION: &str = "Judge THIS task against its own contract only: delivered, unverified, acceptable? Do not require the other tasks of the item. Answer in at most 120 words.";

/// One review pass, using the existing advisor (a SECOND model). No advisor
/// configured is a recorded fact, not a silent success.
/// `contract` is THIS task's dispatched prompt (title + acceptance + extra
/// instructions). A reviewer that reads only the item goal will flag every
/// single task for "not doing the other half", which is a false negative.
pub fn review_answer(
    item_title: &str,
    task_title: &str,
    contract: &str,
    answer: &str,
) -> (String, Option<String>) {
    let cfg = close_core::config::Config::load_auto();
    let worker = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .unwrap_or_default();
    // v3.0.5 (B-16): the worker and the advisor share one scope, and the skip
    // reason is now a fact we can state instead of a guess.
    let advisor = match close_core::advisor::resolve(&cfg, &worker) {
        close_core::advisor::AdvisorStart::Ready(a) => a,
        close_core::advisor::AdvisorStart::Skipped(skip) => {
            let why = match skip.code() {
                "same_as_worker" | "same_model_as_worker" => {
                    "Review skipped: the advisor is the same model as the worker.".to_string()
                }
                "profile_missing" => {
                    "Not reviewed: [advisor].profile points to a model profile that does not exist.".to_string()
                }
                "provider_failed" => "Not reviewed: the advisor model endpoint could not connect.".to_string(),
                _ => "Not reviewed: no advisor model is available (config.toml [advisor] is not configured).".to_string(),
            };
            return (why, None);
        }
    };
    let brief = format!(
        "## Item\n{item_title}\n\n## This task's contract (judge ONLY this)\n{}\n\n## The task's output\n{}",
        trim_chars(if contract.trim().is_empty() { "(no contract recorded)" } else { contract }, 3000),
        trim_chars(answer, 6000)
    );
    let question = REVIEW_QUESTION;
    match advisor.consult(
        &brief,
        question,
        close_core::advisor::AdvisorTrigger::OnDemand,
    ) {
        Some(advice) => (advice.text, Some(advice.model)),
        None => (
            format!(
                "Review not completed: {}",
                advisor
                    .last_error()
                    .unwrap_or_else(|| "the advisor returned no suggestion".to_string())
            ),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(tag: &str) -> Db {
        let path = std::env::temp_dir().join(format!(
            "close-items-{}-{}.db",
            tag,
            uuid::Uuid::new_v4()
        ));
        Db::open_at(&path).expect("temp db")
    }

    #[test]
    fn the_two_tables_have_the_contracted_columns() {
        let db = temp_db("columns");
        let cols = |table: &str| -> Vec<String> {
            db.with_conn(|c| {
                let mut stmt = c.prepare(&format!("PRAGMA table_info({table})"))?;
                let v = stmt
                    .query_map([], |r| r.get::<_, String>(1))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(v)
            })
            .unwrap()
        };
        for want in ["id", "title", "goal", "status", "created_at", "updated_at", "brief"] {
            assert!(cols("items").contains(&want.to_string()), "items.{want} is missing");
        }
        for want in ["item_id", "session_id", "title", "status", "created_at", "updated_at"] {
            assert!(
                cols("item_tasks").contains(&want.to_string()),
                "item_tasks.{want} is missing"
            );
        }
    }

    #[test]
    fn create_list_and_read_one_item() {
        let db = temp_db("crud");
        let item = create_item(&db, "  Ship 1.4  ", "a local-first item space", "/tmp/proj").unwrap();
        assert_eq!(item.title, "Ship 1.4");
        assert_eq!(item.status, ITEM_TODO);
        let all = list_items(&db).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].tasks_total, 0);
        let detail = get_item(&db, &item.id).unwrap().unwrap();
        assert_eq!(detail.item.goal, "a local-first item space");
        assert!(detail.tasks.is_empty());
        assert!(create_item(&db, "   ", "", "").is_err(), "a blank title is refused");
    }

    #[test]
    fn dispatch_then_settle_writes_back_to_the_task_and_the_brief() {
        let db = temp_db("flow");
        let item = create_item(&db, "Landing page", "ship a one-page site", "").unwrap();
        dispatch_task(&db, &item.id, "sess-1", "write hero", "make a hero section").unwrap();

        let d = get_item(&db, &item.id).unwrap().unwrap();
        assert_eq!(d.item.status, ITEM_IN_PROGRESS, "dispatching starts the item");
        assert_eq!(d.tasks.len(), 1);
        assert_eq!(d.tasks[0].status, TASK_QUEUED);

        assert!(mark_task_running(&db, "sess-1").unwrap());
        assert!(!mark_task_running(&db, "sess-1").unwrap(), "the second call is a no-op");
        assert_eq!(get_item(&db, &item.id).unwrap().unwrap().tasks[0].status, TASK_RUNNING);

        assert!(mark_needs_you(&db, "sess-1", "pick A or B?").unwrap());
        assert_eq!(
            get_item(&db, &item.id).unwrap().unwrap().tasks[0].status,
            TASK_NEEDS_YOU
        );
        clear_needs_you(&db, "sess-1").unwrap();
        assert_eq!(get_item(&db, &item.id).unwrap().unwrap().tasks[0].status, TASK_RUNNING);

        let reviewed = settle_task(&db, "sess-1", "completed", "hero shipped, CTA untested").unwrap();
        assert_eq!(reviewed.as_deref(), Some(item.id.as_str()));
        let d = get_item(&db, &item.id).unwrap().unwrap();
        assert_eq!(d.tasks[0].status, TASK_DONE);
        assert!(d.tasks[0].result.contains("CTA untested"));
        assert_eq!(d.item.status, ITEM_DONE, "the only task finished");

        let brief = &d.item.brief;
        assert!(brief.contains("Dispatched task: write hero"), "dispatch is in the brief");
        assert!(brief.contains("Needs your decision: pick A or B?"), "the decision is in the brief");
        assert!(brief.contains("Task finished: write hero — done"), "the outcome is in the brief");
        assert!(
            brief.find("Dispatched task").unwrap() < brief.find("Task finished").unwrap(),
            "the brief keeps chronological order"
        );
    }

    #[test]
    fn a_failed_or_cancelled_task_stops_without_claiming_done() {
        let db = temp_db("fail");
        let item = create_item(&db, "x", "", "").unwrap();
        dispatch_task(&db, &item.id, "s-f", "t", "p").unwrap();
        settle_task(&db, "s-f", "failed", "boom").unwrap();
        let d = get_item(&db, &item.id).unwrap().unwrap();
        assert_eq!(d.tasks[0].status, TASK_STOPPED);
        assert_ne!(d.item.status, ITEM_DONE);
    }

    /// I-12: a re-plan that fails half way must leave the OLD plan intact.
    ///
    /// Fault injection without a special build: `summary_at` is dropped from
    /// `items`, so the statement that follows the DELETE+INSERTs fails. Without
    /// the transaction the DELETE was already committed and the old plan was
    /// gone forever; with it the whole swap rolls back.
    #[test]
    fn a_failed_replan_keeps_the_previous_plan() {
        let db = temp_db("replan");
        let item = create_item(&db, "keep my plan", "", "").unwrap();
        plan_tasks(
            &db,
            &item.id,
            &[
                ("old one".to_string(), "".to_string()),
                ("old two".to_string(), "".to_string()),
            ],
        )
        .unwrap();
        // Break the LAST statement of the swap (the items UPDATE).
        db.with_conn(|c| {
            c.execute_batch("ALTER TABLE items DROP COLUMN summary_at")?;
            Ok(())
        })
        .unwrap();

        let failed = plan_tasks(&db, &item.id, &[("new one".to_string(), "".to_string())]);
        assert!(failed.is_err(), "the broken UPDATE must surface as an error");

        let titles: Vec<String> = db
            .with_conn(|c| {
                let mut stmt = c.prepare(
                    "SELECT title FROM item_tasks WHERE item_id=?1 ORDER BY created_at, rowid",
                )?;
                let v = stmt
                    .query_map(params![item.id], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(v)
            })
            .unwrap();
        assert_eq!(
            titles,
            vec!["old one".to_string(), "old two".to_string()],
            "the previous plan must still be there after a failed re-plan"
        );
    }

    /// I-13: an ask that arrives after the task is already over must not write a
    /// brief claiming a human is needed.
    #[test]
    fn needs_you_is_not_recorded_for_a_finished_task() {
        let db = temp_db("needs_you_done");
        let item = create_item(&db, "x", "", "").unwrap();
        dispatch_task(&db, &item.id, "sess-d", "t", "p").unwrap();
        mark_task_running(&db, "sess-d").unwrap();
        settle_task(&db, "sess-d", "completed", "done").unwrap();

        assert!(
            !mark_needs_you(&db, "sess-d", "still there?").unwrap(),
            "a task that already finished is not waiting on anyone"
        );
        let brief = get_item(&db, &item.id).unwrap().unwrap().item.brief;
        assert!(
            !brief.contains("Needs your decision"),
            "no evidence-free brief may claim the task is blocked: {brief}"
        );
    }

    #[test]
    fn a_foreign_session_is_ignored() {
        let db = temp_db("foreign");
        assert!(settle_task(&db, "nope", "completed", "x").unwrap().is_none());
        assert!(!mark_task_running(&db, "nope").unwrap());
        assert!(!mark_needs_you(&db, "nope", "?").unwrap());
    }

    #[test]
    fn the_brief_only_ever_appends() {
        let db = temp_db("brief");
        let item = create_item(&db, "b", "", "").unwrap();
        append_brief(&db, &item.id, "first conclusion").unwrap();
        append_brief(&db, &item.id, "second conclusion").unwrap();
        let brief = get_item(&db, &item.id).unwrap().unwrap().item.brief;
        assert!(brief.contains("first conclusion"));
        assert!(brief.contains("second conclusion"));
        assert!(brief.find("first").unwrap() < brief.find("second").unwrap());
    }

#[test]
    fn a_completed_task_can_be_marked_reviewing_and_back() {
        let db = temp_db("review");
        let item = create_item(&db, "r", "", "").unwrap();
        dispatch_task(&db, &item.id, "s-r", "t", "p").unwrap();
        settle_task(&db, "s-r", "completed", "ok").unwrap();
        set_task_reviewing(&db, "s-r").unwrap();
        assert_eq!(
            get_item(&db, &item.id).unwrap().unwrap().tasks[0].status,
            TASK_REVIEWING
        );
        // A second settlement while the review runs must not append again.
        let before = get_item(&db, &item.id).unwrap().unwrap().item.brief;
        settle_task(&db, "s-r", "failed", "late").unwrap();
        let after = get_item(&db, &item.id).unwrap().unwrap().item.brief;
        assert_eq!(before, after, "a second settlement is a no-op");
        finish_review(&db, "s-r").unwrap();
        let d = get_item(&db, &item.id).unwrap().unwrap();
        assert_eq!(d.tasks[0].status, TASK_DONE);
        // The review must not leave the item stuck on in_progress.
        assert_eq!(d.item.status, ITEM_DONE);
    }

#[test]
    fn a_plan_dispatches_without_losing_its_identity() {
        let db = temp_db("plan");
        let item = ensure_session_item(&db, "close-1", "Goal", "ship it").unwrap();
        let again = ensure_session_item(&db, "close-1", "Goal", "ship it better").unwrap();
        assert_eq!(item.id, again.id, "one item per Close conversation");
        assert_eq!(again.goal, "ship it", "the stored goal is returned unchanged");

        plan_tasks(
            &db,
            &item.id,
            &[
                ("write hero".to_string(), "hero renders at 1440".to_string()),
                ("write api".to_string(), "endpoint returns 200".to_string()),
            ],
        )
        .unwrap();
        let planned = planned_rows(&db, &item.id).unwrap();
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].0, "write hero");

        let picked = take_planned(&db, &item.id, "2").unwrap().unwrap();
        assert_eq!(picked.title, "write api");
        bind_dispatched(&db, &item.id, &picked.planned_session, "sess-api").unwrap();

        let detail = get_item(&db, &item.id).unwrap().unwrap();
        assert!(detail
            .tasks
            .iter()
            .any(|t| t.session_id == "sess-api" && t.status == TASK_QUEUED));

        // Re-planning replaces PLANNED rows only; dispatched work survives.
        plan_tasks(&db, &item.id, &[("write footer".to_string(), "".to_string())]).unwrap();
        let detail = get_item(&db, &item.id).unwrap().unwrap();
        assert!(detail.tasks.iter().any(|t| t.session_id == "sess-api"));
        assert!(detail.tasks.iter().any(|t| t.title == "write footer"));
        assert!(!detail.tasks.iter().any(|t| t.title == "write hero"));
        assert!(!take_planned(&db, &item.id, "write hero").unwrap().is_some());
    }


    #[test]
    fn the_completion_summary_fires_once_and_only_when_done() {
        let db = temp_db("summary");
        let item = create_item_owned(&db, "s", "goal", "", "close-1").unwrap();
        assert_eq!(owner_for_item(&db, &item.id).unwrap().as_deref(), Some("close-1"));
        dispatch_task(&db, &item.id, "a", "one", "p").unwrap();
        dispatch_task(&db, &item.id, "b", "two", "p").unwrap();
        settle_task(&db, "a", "completed", "ok").unwrap();
        // One of two: the item is not done yet, so there is no summary turn.
        assert!(take_summary_token(&db, &item.id).unwrap().is_none());
        settle_task(&db, "b", "completed", "ok").unwrap();
        // All done: exactly one token, bound to the owning Close chat.
        assert_eq!(
            take_summary_token(&db, &item.id).unwrap().as_deref(),
            Some("close-1")
        );
        // A second review finishing must not fire another summary.
        assert!(take_summary_token(&db, &item.id).unwrap().is_none());
    }

    #[test]
    fn the_item_status_follows_its_tasks() {
        let db = temp_db("status");
        let item = create_item(&db, "s", "", "").unwrap();
        dispatch_task(&db, &item.id, "a", "one", "p").unwrap();
        dispatch_task(&db, &item.id, "b", "two", "p").unwrap();
        settle_task(&db, "a", "completed", "ok").unwrap();
        assert_eq!(
            get_item(&db, &item.id).unwrap().unwrap().item.status,
            ITEM_IN_PROGRESS,
            "one of two done is still in progress"
        );
        settle_task(&db, "b", "completed", "ok").unwrap();
        assert_eq!(get_item(&db, &item.id).unwrap().unwrap().item.status, ITEM_DONE);
    }
}
