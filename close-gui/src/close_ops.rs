//! v1.5.0 — Close, the local orchestrator.
//!
//! Close is NOT a form and not a second dashboard. It is one conversation with a
//! different job: the user states a goal, Close splits it into a few tasks with
//! acceptance checks, dispatches each task to its OWN session, and reports.
//!
//! Three tools make that real:
//!   close_plan     — create/replace the durable item + its planned tasks
//!   close_dispatch — start one independent session for one planned task
//!   close_status   — read the item, its tasks and the brief (no polling loop)
//!
//! The tools are registered on the shared registry, but they resolve their
//! owning conversation through a per-turn thread-local: a tool call always
//! belongs to the session whose turn called it, even when the user switched the
//! visible conversation in the meantime.

use std::cell::RefCell;
use std::sync::Arc;

use close_core::tool::{object_schema, str_param, FnTool, ToolRegistry, ToolSpec};

use crate::dto::AgentMode;
use crate::state::{AgentCommand, ServerState};

thread_local! {
    /// Set by the runtime before a turn starts; read by the Close tools.
    static TURN_SESSION: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn set_turn_session(session: &str) {
    ensure_turn_session_bridge();
    TURN_SESSION.with(|c| *c.borrow_mut() = session.to_string());
}

/// v3.0.6 (I-10): the conversation of the turn running on THIS thread.
///
/// Set once at the start of every turn; tool closures run on the turn's thread,
/// so this is the identity a tool should use instead of the process-wide
/// "active" session, which changes while the turn is still running.
pub fn current_turn_session() -> String {
    TURN_SESSION.with(|c| c.borrow().clone())
}

/// v5.3.1: the turn session must survive the hop onto the tool thread.
///
/// `close_core::util::off_runtime` runs every tool body on its own OS thread
/// when the caller sits inside a Tokio runtime, and thread-locals do NOT cross
/// that boundary (the same silent-failure class close-core hit in v3.0.6).
/// Without this bridge the Close tools lose their owning conversation exactly
/// in the async paths, and `close_stop` answers "no owning conversation"
/// instead of stopping the Atelier mission behind the turn.
static BRIDGE_ONCE: std::sync::Once = std::sync::Once::new();

/// Snapshot the turn session on the calling thread and re-install it on the
/// thread that actually runs the tool body.
fn snapshot_turn_session() -> Option<close_core::util::ThreadSnapshot> {
    let session = current_turn_session();
    if session.is_empty() {
        return None;
    }
    // Install directly: calling set_turn_session here would re-enter the
    // Once that is already running on the other thread.
    Some(Box::new(move || {
        TURN_SESSION.with(|c| *c.borrow_mut() = session.clone());
    }))
}

/// Register the bridge exactly once, before the first turn of the process.
fn ensure_turn_session_bridge() {
    BRIDGE_ONCE.call_once(|| {
        close_core::util::register_thread_bridge(snapshot_turn_session);
    });
}

/// One dispatched item task handed to a local (non-GUI) runtime (v5.0.0).
#[derive(Clone, Debug)]
pub struct LocalTaskRequest {
    pub item_id: String,
    pub session_id: String,
    pub title: String,
    pub goal: String,
    pub note: String,
    pub instructions: String,
    pub cwd: String,
    /// The full first prompt for the worker session.
    pub prompt: String,
}

/// The pluggable local execution backend for the Close tools (v5.0.0).
///
/// The desktop runtime consumes `ServerState::command_tx` directly. A CLI or
/// TUI process has no consumer on that channel, so the Close tools fall back to
/// this trait; `close-cli` installs a headless implementation through the
/// factory hook below. `close-gui` never depends on `close-cli`.
pub trait LocalCloseRuntime: Send + Sync {
    /// Start one worker turn for a dispatched item task.
    fn dispatch_task(&self, req: LocalTaskRequest) -> anyhow::Result<()>;
    /// Request cancellation of one worker session; true when it is owned here.
    fn cancel_session(&self, session_id: &str) -> bool;
    /// Start the completion-summary turn in the owning Close conversation.
    fn start_summary(&self, owner_session: &str) -> anyhow::Result<()>;
}

type LocalRuntimeFactory = fn() -> Arc<dyn LocalCloseRuntime>;

static LOCAL_RUNTIME_FACTORY: std::sync::OnceLock<LocalRuntimeFactory> = std::sync::OnceLock::new();
static LOCAL_RUNTIME: std::sync::OnceLock<Arc<dyn LocalCloseRuntime>> = std::sync::OnceLock::new();

/// Register the factory that builds the local runtime (called by close-cli).
pub fn set_local_runtime_factory(factory: LocalRuntimeFactory) {
    let _ = LOCAL_RUNTIME_FACTORY.set(factory);
}

/// Install the local runtime instance. Idempotent: the first install wins.
pub fn install_local_runtime(rt: Arc<dyn LocalCloseRuntime>) {
    let _ = LOCAL_RUNTIME.set(rt);
}

/// The installed local runtime, if any.
pub fn local_runtime() -> Option<Arc<dyn LocalCloseRuntime>> {
    LOCAL_RUNTIME.get().cloned()
}

/// Install a local runtime from the registered factory, once. Called by
/// `tool_surface::build_shared_registry` so every shared registry (CLI, TUI,
/// headless turns) carries the local backend without per-call wiring.
pub fn ensure_local_runtime() -> Option<Arc<dyn LocalCloseRuntime>> {
    if let Some(rt) = LOCAL_RUNTIME.get() {
        return Some(rt.clone());
    }
    let factory = match LOCAL_RUNTIME_FACTORY.get() {
        Some(f) => *f,
        None => return None,
    };
    let _ = LOCAL_RUNTIME.set(factory());
    LOCAL_RUNTIME.get().cloned()
}

/// The orchestrator contract. Kept next to the tools so a prompt edit and a
/// tool-signature edit cannot drift apart silently.
pub const CLOSE_PROMPT: &str = r#"
# Atelier — the local orchestrator

You are Atelier, the user's local operations lead inside Close Agent. You do not write code, run commands or edit files yourself. You own the goal: split it, dispatch it, track it, verify it, report it.

## The loop
1. Restate the goal in one sentence. Split it into 2–5 tasks whenever the work has independent parts (two audiences, frontend + backend, research + writing, three files or bugs); one task only for a truly indivisible deliverable. Every task names a concrete deliverable and its acceptance check.
2. Call `close_plan` with the goal and tasks. It creates the durable item in the right rail.
3. Call `close_dispatch` once per task; each starts an independent session in parallel. Do not fake parallelism inside this conversation.
4. Tell the user how many tasks are running, then stop. When asked for progress, call `close_status` once.
5. When tasks finish, read their outcomes with `close_status` and summarise delivered, unverified and what needs the user. A done status alone is not proof; read the recorded summary.
6. Use `ask_user` only for a decision that changes the outcome. Never forward worker logs into the chat.

## Rules
- Stop or pause: call `close_stop` once, report what was stopped, and do not dispatch again unless asked.
- Dispatch every task: your first tool call is `close_plan`, then `close_dispatch` per task, then a short "Dispatched N tasks" reply. A short deliverable is still a task for a worker.
- NEVER edit files, run commands or write code here.
- Never invent progress; say when a task result is unread.
- Be concise. The item brief is append-only.
- If the goal is too vague to split, ask one question first.
"#;

/// Sent by the runtime when every task of an item is done AND reviewed. It is
/// a normal turn in the Close conversation, but a summary request — not a new
/// goal — so the orchestrator contract is deliberately skipped for it.
pub const SUMMARY_PROMPT: &str = "[Close system notice] All subtasks for this item are complete and the review verdicts are in the brief. Call close_status to read each task's result and review, then give the user one summary: what was delivered, what is unverified, and what needs the user's decision. Do not call close_plan / close_dispatch again, and do not redo the work." ;

/// The first prompt a dispatched Close worker receives (v4.0.1: one testable,
/// English-only builder shared by the orchestrator tool and the HTTP route).
pub fn item_task_prompt(
    title: &str,
    goal: &str,
    task: &str,
    note: &str,
    instructions: &str,
    cwd: &str,
) -> String {
    let mut prompt = format!(
        "[Close item] {title}\n\nItem goal: {}\n\nThis task: {task}\n",
        if goal.trim().is_empty() { "(not provided)" } else { goal.trim() },
    );
    if !note.trim().is_empty() {
        prompt.push_str(&format!("\nAcceptance criteria: {}\n", note.trim()));
    }
    if !instructions.trim().is_empty() {
        prompt.push_str(&format!("\nAdditional instructions: {}\n", instructions.trim()));
    }
    if !cwd.trim().is_empty() {
        prompt.push_str(&format!("\nProject directory: {}\n", cwd.trim()));
    }
    prompt.push_str(
        "\nWhen done, explain in one paragraph: where the deliverables are, what was verified, and what was not. Do not just write \"done\".",
    );
    prompt
}

/// Keep a stored task result whole up to `max` characters; only an
/// unexpectedly huge row is trimmed, and the cut is marked explicitly.
fn trim_for_status(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push_str("\n… (truncated)");
    out
}

/// The tail of the append-only brief, at most `max_chars` characters. When the
/// brief is longer than the budget the cut is marked instead of silently
/// dropping earlier verdicts.
pub fn brief_tail(brief: &str, max_chars: usize) -> String {
    let count = brief.chars().count();
    if count <= max_chars {
        return brief.to_string();
    }
    let tail: String = brief.chars().skip(count - max_chars).collect();
    format!("(... earlier brief omitted ...)\n{tail}")
}

/// Register the three Close tools on the shared registry.
pub fn register_tools(registry: &ToolRegistry, state: Arc<ServerState>) {
    // ---- close_plan -------------------------------------------------------
    let st = state.clone();
    registry.register(FnTool::new(
        ToolSpec {
            name: "close_plan".into(),
            description: "Close only: create or replace the durable plan for this conversation. Pass the goal and 2-5 tasks; each task must name a deliverable and its acceptance check. Re-planning replaces PLANNED tasks only, never work that is already dispatched."
                .into(),
            parameters: object_schema(
                vec!["goal", "tasks"],
                serde_json::json!({
                    "goal": str_param("The user's goal, one sentence"),
                    "tasks": {
                        "type": "array",
                        "description": "Each item: {title, note}. note = deliverable + acceptance check.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": str_param("Short task title"),
                                "note": str_param("Deliverable and how it will be accepted")
                            },
                            "required": ["title", "note"]
                        }
                    }
                }),
            ),
        },
        move |args| {
            let session = current_turn_session();
            if session.is_empty() {
                return Ok("close_plan: no owning conversation".to_string());
            }
            let goal = args.get("goal").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let mut tasks: Vec<(String, String)> = Vec::new();
            if let Some(arr) = args.get("tasks").and_then(|v| v.as_array()) {
                for t in arr {
                    if let Some(s) = t.as_str() {
                        if !s.trim().is_empty() {
                            tasks.push((s.trim().to_string(), String::new()));
                        }
                        continue;
                    }
                    let title = t.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if title.is_empty() { continue; }
                    let note = t.get("note").and_then(|v| v.as_str()).unwrap_or("").trim();
                    tasks.push((title.to_string(), note.to_string()));
                }
            }
            if tasks.is_empty() {
                return Ok("close_plan: refused — a plan needs at least one task".to_string());
            }
            // v3.0.6 (I-53): the cap is 8, and the old code truncated silently —
            // the reply said "planned 8 task(s)" and the user's 9th..Nth tasks
            // simply did not exist anywhere (close_status could not show them
            // either). Name what was dropped so the model can split the plan.
            let mut dropped: Vec<String> = Vec::new();
            if tasks.len() > 8 {
                dropped = tasks.drain(8..).map(|(t, _)| t).collect();
            }
            let title: String = if goal.is_empty() {
                "Close item".to_string()
            } else {
                goal.chars().take(60).collect()
            };
            match crate::items::ensure_session_item(&st.db, &session, &title, &goal) {
                Ok(item) => match crate::items::plan_tasks(&st.db, &item.id, &tasks) {
                    Ok(n) => {
                        // v5.1.0 (P1/P5): bridge the legacy Close item into an
                        // Atelier mission ledger (deterministic, idempotent, no
                        // GUI required). Best effort: never fails close_plan.
                        let bridge_tasks: Vec<(String, String)> =
                            tasks.iter().map(|(t, note)| (t.clone(), note.clone())).collect();
                        let _ = close_core::atelier::bridge_legacy_goal(
                            &item.id,
                            &item.title,
                            &goal,
                            &item.cwd,
                            &bridge_tasks,
                        );
                        let lines: Vec<String> = tasks
                            .iter()
                            .enumerate()
                            .map(|(i, (t, note))| {
                                if note.is_empty() {
                                    format!("{}. {}", i + 1, t)
                                } else {
                                    format!("{}. {} — {}", i + 1, t, note)
                                }
                            })
                            .collect();
                        let mut out = format!(
                            "planned {n} task(s) on item {}:\n{}",
                            item.id,
                            lines.join("\n")
                        );
                        if !dropped.is_empty() {
                            out.push_str(&format!(
                                "\n\nNOT planned (the cap is 8 tasks per plan): {}",
                                dropped.join("; ")
                            ));
                            out.push_str(
                                "\nCall close_plan again with the rest once these are dispatched.",
                            );
                        }
                        Ok(out)
                    }
                    // v3.0.6 (I-42): a database failure is a FAILURE, not a
                    // sentence. Returning Ok() here made the tool card say
                    // "success" and kept the failure out of Evidence.failures,
                    // so a turn could claim a plan existed that was never written.
                    Err(e) => Err(anyhow::anyhow!("close_plan failed: {e}")),
                },
                Err(e) => Err(anyhow::anyhow!("close_plan failed: {e}")),
            }
        },
    ));

    // ---- close_dispatch ---------------------------------------------------
    let st = state.clone();
    registry.register(FnTool::new(
        ToolSpec {
            name: "close_dispatch".into(),
            description: "Close only: start ONE independent session for a planned task. Identify it by 1-based index or exact title; returns the new session id. Call it once per task."
                .into(),
            parameters: object_schema(
                vec!["task"],
                serde_json::json!({
                    "task": str_param("1-based task index or the planned task title"),
                    "instructions": str_param("Optional extra instructions for the worker")
                }),
            ),
        },
        move |args| {
            let session = current_turn_session();
            if session.is_empty() {
                return Ok("close_dispatch: no owning conversation".to_string());
            }
            let task_ref = args.get("task").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if task_ref.is_empty() {
                return Ok("close_dispatch: refused — name the task".to_string());
            }
            let instructions = args.get("instructions").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            // v3.1.2 follow-up: a dispatch must never CREATE an empty item.
            // ensure_session_item used to conjure a "Close item" item with an
            // empty goal when the model skipped close_plan, leaving a ghost
            // entry in the rail before the tool even said "call close_plan first".
            let item = match crate::items::item_for_session(&st.db, &session) {
                Ok(Some(i)) => i,
                Ok(None) => {
                    return Ok(format!(
                        "close_dispatch: no planned task matches {task_ref:?}; call close_plan first"
                    ))
                }
                Err(e) => return Err(anyhow::anyhow!("close_dispatch failed: {e}")),
            };
            let child = uuid::Uuid::new_v4().to_string();
            let task_id = uuid::Uuid::new_v4().to_string();
            let ts = crate::now_iso();
            // v3.1.2 (audit P2 #25): select + create the close_task session +
            // bind the row in ONE transaction. Exactly one concurrent caller
            // can win a planned row; a loser leaves no session behind.
            let planned = match crate::items::claim_planned_task(
                &st.db,
                &item.id,
                &task_ref,
                &child,
                &ts,
                |p| format!("[Close] {}", p.title).chars().take(80).collect(),
            ) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    return Ok(format!(
                        "close_dispatch: no planned task matches {task_ref:?}; call close_plan first"
                    ))
                }
                Err(e) => return Err(anyhow::anyhow!("close_dispatch failed: {e}")),
            };
            // v3.1.2 follow-up: the prompt carries the item's project folder too,
            // so a Close task on an item with a cwd knows where the project lives.
            let prompt = item_task_prompt(
                &item.title,
                &item.goal,
                &planned.title,
                &planned.note,
                &instructions,
                &item.cwd,
            );
            let accepted = st
                .command_tx
                .send(AgentCommand::Chat {
                    task_id,
                    session_id: child.clone(),
                    input: prompt.clone(),
                    mode: AgentMode::Do,
                    attachments: Vec::new(),
                    already_persisted: false,
                })
                .is_ok();
            let started: anyhow::Result<()> = if accepted {
                Ok(())
            } else {
                // v5.0.0: a headless CLI/TUI state has no consumer on
                // command_tx. Fall back to the installed local runtime so Close
                // mode runs without a GUI process.
                match local_runtime() {
                    Some(rt) => rt.dispatch_task(LocalTaskRequest {
                        item_id: item.id.clone(),
                        session_id: child.clone(),
                        title: planned.title.clone(),
                        goal: item.goal.clone(),
                        note: planned.note.clone(),
                        instructions: instructions.clone(),
                        cwd: item.cwd.clone(),
                        prompt: prompt.clone(),
                    }),
                    None => Err(anyhow::anyhow!(
                        "the runtime is not accepting tasks and no local Close runtime is installed"
                    )),
                }
            };
            if let Err(e) = started {
                // v3.1.2 (audit P2 #25): the task was never started — undo the
                // claim (drop the orphan session, put the row back to planned).
                if let Err(cleanup) = crate::items::release_claimed_task(
                    &st.db,
                    &item.id,
                    &child,
                    &planned.planned_session,
                ) {
                    tracing::warn!(error = %cleanup, session = %child, "close_dispatch cleanup failed");
                }
                return Err(anyhow::anyhow!("close_dispatch failed: {e}"));
            }
            Ok(format!(
                "dispatched {:?} to session {child} (it runs in parallel; do not wait)",
                planned.title
            ))
        },
    ));

    // ---- close_status -----------------------------------------------------
    let st = state.clone();
    registry.register(FnTool::new(
        ToolSpec {
            name: "close_status".into(),
            description: "Close only: read this conversation's item, task statuses and results, plus the brief tail. Use when the user asks for progress; do not poll."
                .into(),
            parameters: object_schema(vec![], serde_json::json!({})),
        },
        move |_args| {
            let session = current_turn_session();
            let item = match crate::items::item_for_session(&st.db, &session) {
                Ok(Some(i)) => i,
                Ok(None) => return Ok("no item yet — call close_plan first".to_string()),
                Err(e) => return Err(anyhow::anyhow!("close_status failed: {e}")),
            };
            // v3.1.2 (audit P2 #26): a DB error is NOT "no item detail" — it
            // must reach the caller as a failed tool call, not a normal answer.
            let detail = match crate::items::get_item(&st.db, &item.id) {
                Ok(Some(d)) => d,
                Ok(None) => return Ok("no item detail".to_string()),
                Err(e) => return Err(anyhow::anyhow!("close_status failed: {e}")),
            };
            let mut out = format!(
                "item: {} [{}]\ngoal: {}\n\ntasks:\n",
                detail.item.title, detail.item.status, detail.item.goal
            );
            // v4.2.0: the status reply is what the summary turn reads to say
            // what was delivered and what is unverified. It used to cut each
            // result at 160 characters and the brief at 1200 — the review
            // verdicts and the "not verified" half of a result were exactly
            // what got cut. Show the full stored result (bounded at 1200 by
            // settle_task) and the longer brief tail.
            for t in &detail.tasks {
                let result = t.result.trim();
                out.push_str(&format!(
                    "- [{}] {} (session {})",
                    t.status, t.title, t.session_id
                ));
                if !result.is_empty() {
                    out.push_str(&format!("\n    result: {}", trim_for_status(result, 1500)));
                }
                out.push('\n');
            }
            let brief_tail = brief_tail(&detail.item.brief, 6000);
            if !brief_tail.trim().is_empty() {
                out.push_str("\nbrief tail:\n");
                out.push_str(&brief_tail);
            }
            Ok(out)
        },
    ));

    // ---- close_stop -------------------------------------------------------
    // v4.3.0: unified pause. The orchestrator's own words are not enough —
    // saying "all tasks stopped" without cancelling them leaves workers running.
    // This tool stops every dispatched task of the conversation's item
    // (queued / running / needs_you), drops queued work in the runtime and
    // reports exactly what was stopped.
    let st = state.clone();
    registry.register(FnTool::new(
        ToolSpec {
            name: "close_stop".into(),
            description: "Close only: stop every dispatched task of this conversation and its Atelier mission. Cancels queued and running tasks, stops the mission, and returns what was stopped.".into(),
            parameters: object_schema(vec![], serde_json::json!({})),
        },
        move |_args| {
            let session = current_turn_session();
            if session.is_empty() {
                return Ok("close_stop: no owning conversation".to_string());
            }
            // v5.3.1: stop the Atelier mission here, in the shared surface, so
            // the GUI and the terminal both reach it with one stop. An
            // Atelier mission is not a Close item task: it keeps forging
            // contracts in its own driver until its ledger says stopped.
            let mission_note = match close_core::atelier::stop_session_mission(&session, "stopped by close_stop") {
                Ok(ids) if !ids.is_empty() => {
                    format!("\nAtelier mission {} stopped.", ids.join(", "))
                }
                Ok(_) => String::new(),
                Err(e) => format!("\nThe Atelier mission could not be stopped: {e}"),
            };
            let item = match crate::items::item_for_session(&st.db, &session) {
                Ok(Some(i)) => i,
                Ok(None) => {
                    return Ok(format!(
                        "close_stop: no item yet — nothing was dispatched{mission_note}"
                    ))
                }
                Err(e) => return Err(anyhow::anyhow!("close_stop failed: {e}{mission_note}")),
            };
            let stopped = match crate::items::stop_all_tasks(&st.db, &item.id) {
                Ok(rows) => rows,
                Err(e) => return Err(anyhow::anyhow!("close_stop failed: {e}{mission_note}")),
            };
            let mut cancelled = 0usize;
            let mut runtime_down = false;
            for task in &stopped {
                match st.command_tx.send(AgentCommand::CancelSession {
                    session: task.session_id.clone(),
                }) {
                    Ok(()) => cancelled += 1,
                    Err(_) => {
                        // v5.0.0: no GUI runtime consumer — cancel through the
                        // local backend. The row is already stopped in SQLite,
                        // which is also what a worker in another process polls.
                        match local_runtime() {
                            Some(rt) if rt.cancel_session(&task.session_id) => cancelled += 1,
                            Some(_) => {}
                            None => runtime_down = true,
                        }
                    }
                }
            }
            st.broadcast(crate::events::AgentEvent::CloseStateChanged {
                session_id: session.clone(),
            });
            if stopped.is_empty() {
                return Ok(format!(
                    "close_stop: item {} has no queued, running or waiting tasks to stop{mission_note}",
                    item.id
                ));
            }
            let lines: Vec<String> = stopped
                .iter()
                .map(|t| format!("- {} (session {}) -> stopped", t.title, t.session_id))
                .collect();
            let mut out = format!(
                "close_stop: stopped {} task(s) on item {} (runtime cancelled {}):\n{}",
                stopped.len(),
                item.id,
                cancelled,
                lines.join("\n")
            );
            if runtime_down {
                out.push_str("\nNote: the runtime was not accepting cancels; rows are marked stopped and will not be resumed automatically.");
            }
            out.push_str(&mission_note);
            Ok(out)
        },
    ));
}
