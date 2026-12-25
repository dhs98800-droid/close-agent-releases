//! v3.1.2 — model tools for the automation modules.
//!
//! Thirteen exposed built-ins mirroring Agent Runtime's tool-goal,
//! tool-schedule, tool-agent-team, tool-workflow and tool-ralph surfaces:
//!
//! * schedule_create / schedule_list / schedule_view / schedule_edit
//! * get_goal / create_goal / update_goal
//! * team_task_create / team_task_list / team_task_get / team_task_update
//! * workflow, ralph
//!
//! Every tool rejects an empty call actionably (naming its required params) and
//! returns compact JSON through the same shared durable stores the GUI/CLI use.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::automation::goal::{self, GoalPhase, BLOCKED_AFTER_CONSECUTIVE_ROUNDS};
use crate::automation::ralph::{self, RalphSettings};
use crate::automation::schedule::{self, ScheduleCreateRequest, ScheduleListFilter, SchedulePatch, ScheduleTarget};
use crate::automation::schedule_time::Timing;
use crate::automation::team::{self, TeamListFilter, TeamUpdateRequest};
use crate::automation::workflow::{self, AgentCall, RunOptions, RunStatus, WorkflowDefinition, WorkflowStep};
use crate::automation::{current_goal_round, current_session, current_team_root};
use crate::tool::{object_schema, str_param, Tool, ToolArgs, ToolOutput, ToolSpec};

fn ok_json(v: Value) -> anyhow::Result<ToolOutput> {
    Ok(serde_json::to_string(&v).unwrap_or_else(|_| "{}".into()))
}

fn require_str<'a>(args: &'a Value, key: &str, tool: &str) -> anyhow::Result<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{tool}: missing required parameter {key}"))
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn timing_from_value(v: &Value) -> Result<Timing, String> {
    if let Some(s) = v.as_str() {
        return Ok(Timing::Rrule { rrule: s.to_string() });
    }
    let kind = v
        .get("kind")
        .and_then(|k| k.as_str())
        .ok_or_else(|| "timing.kind is required (after | at | every | daily | weekly | cron | rrule)".to_string())?;
    let get_u64 = |key: &str| -> Result<u64, String> {
        v.get(key)
            .and_then(|x| x.as_u64())
            .ok_or_else(|| format!("timing.{key} is required for kind {kind}"))
    };
    let get_s = |key: &str| -> Result<String, String> {
        v.get(key)
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .ok_or_else(|| format!("timing.{key} is required for kind {kind}"))
    };
    match kind {
        "after" => Ok(Timing::After { after_seconds: get_u64("after_seconds").or_else(|_| get_u64("afterSeconds"))? }),
        "at" => Ok(Timing::At { at: get_s("at")? }),
        "every" => Ok(Timing::Every { every_seconds: get_u64("every_seconds").or_else(|_| get_u64("everySeconds"))? }),
        "daily" => Ok(Timing::Daily { time: get_s("time")?, time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))? }),
        "weekly" => {
            let weekdays = v
                .get("weekdays")
                .and_then(|x| x.as_array())
                .ok_or_else(|| "timing.weekdays is required for kind weekly".to_string())?
                .iter()
                .filter_map(|x| x.as_u64().map(|n| n as u8))
                .collect::<Vec<u8>>();
            Ok(Timing::Weekly {
                time: get_s("time")?,
                time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))?,
                weekdays,
            })
        }
        "cron" => Ok(Timing::Cron {
            expression: get_s("expression")?,
            time_zone: get_s("time_zone").or_else(|_| get_s("timeZone"))?,
        }),
        "rrule" => Ok(Timing::Rrule { rrule: get_s("rrule")? }),
        other => Err(format!("unknown timing kind {other:?}")),
    }
}

fn parse_timing_args(args: &Value) -> Result<Timing, String> {
    if let Some(rrule) = args.get("rrule").and_then(|v| v.as_str()) {
        return Ok(Timing::Rrule { rrule: rrule.to_string() });
    }
    if let Some(t) = args.get("timing") {
        if !t.is_null() {
            return timing_from_value(t);
        }
    }
    if args.get("kind").is_some() {
        return timing_from_value(args);
    }
    Err("timing or rrule is required: pass a timing object {kind,...} or an rrule string".into())
}

/// The workspace of the current tool call (P1-5): the per-call ToolExecCtx
/// cwd when an Agent installed one, otherwise the sandbox policy workspace —
/// never the process current_dir, which for a Finder-launched app is "/".
fn tool_workspace_cwd() -> String {
    if let Some(ctx) = crate::tool_ctx::current() {
        if !ctx.cwd.as_os_str().is_empty() {
            return ctx.cwd.to_string_lossy().to_string();
        }
    }
    let ws = crate::sandbox::Policy::current().workspace().to_path_buf();
    if !ws.as_os_str().is_empty() {
        ws.to_string_lossy().to_string()
    } else {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".into())
    }
}

fn parse_target(args: &Value, session: &str) -> Result<ScheduleTarget, String> {
    let cwd = Some(tool_workspace_cwd());
    let choice = args
        .get("target")
        .and_then(|v| v.as_str())
        .unwrap_or("this_session");
    match choice {
        "this_session" | "session" => Ok(ScheduleTarget::Session { session_id: session.to_string() }),
        "new_once" => Ok(ScheduleTarget::NewOnce { session_id: String::new(), cwd }),
        "new" => Ok(ScheduleTarget::New { cwd }),
        other => Err(format!("target must be this_session, new_once or new (got {other:?})")),
    }
}

// ---------------------------------------------------------------------------
// Schedule tools
// ---------------------------------------------------------------------------

pub struct ScheduleCreateTool;

impl Tool for ScheduleCreateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedule_create".into(),
            description: "Create a durable scheduled task or reminder. It delivers a prompt to a session; at each occurrence the prompt arrives as a user message from the scheduler; after downtime only the latest missed occurrence is delivered. Returns the task id and next occurrence (UTC scheduledAt and scheduledAtLocal). Pass timing {kind: after|at|every|daily|weekly|cron|rrule,...} or an RFC 5545 rrule string; target defaults to this_session.".into(),
            parameters: object_schema(
                vec!["title", "prompt", "timing"],
                json!({
                    "title": str_param("Task name (<=80 chars): action + object, no ids or timing."),
                    "prompt": str_param("Instruction delivered at each occurrence."),
                    "timing": {
                        "type": "object",
                        "description": "Timing rule: {kind, after_seconds|every_seconds|at|time+time_zone(+weekdays)|expression+time_zone|rrule}. A string is treated as an rrule.",
                        "properties": {
                            "kind": { "type": "string", "enum": ["after","at","every","daily","weekly","cron","rrule"] },
                            "after_seconds": { "type": "integer" },
                            "every_seconds": { "type": "integer" },
                            "at": { "type": "string" },
                            "time": { "type": "string" },
                            "time_zone": { "type": "string" },
                            "weekdays": { "type": "array", "items": { "type": "integer" } },
                            "expression": { "type": "string" },
                            "rrule": { "type": "string" }
                        }
                    },
                    "rrule": str_param("Shorthand acceptable instead of timing: a two-line DTSTART/RRULE string."),
                    "target": {
                        "type": "string",
                        "enum": ["this_session", "new_once", "new"],
                        "description": "this_session delivers to this conversation; new_once opens one new session at first delivery and reuses it; new opens a fresh session per delivery."
                    }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let title = require_str(&args, "title", "schedule_create")?;
        let prompt = require_str(&args, "prompt", "schedule_create")
            .map_err(|_| anyhow::anyhow!("schedule_create: missing required parameter prompt"))?;
        let timing = match parse_timing_args(&args) {
            Ok(t) => t,
            Err(e) => return Err(anyhow::anyhow!("schedule_create: missing required parameter timing ({e})")),
        };
        let session = current_session();
        let target = match parse_target(&args, &session) {
            Ok(t) => t,
            Err(e) => return Err(anyhow::anyhow!("schedule_create: {e}")),
        };
        let record = schedule::create(ScheduleCreateRequest {
            title: title.to_string(),
            prompt: prompt.to_string(),
            timing,
            target,
        })
        .map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(schedule::model_task(&record))
    }
}

/// schedule_list accepts empty arguments (lists all tasks).
pub struct ScheduleListTool;

impl Tool for ScheduleListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedule_list".into(),
            description: "List scheduled tasks. Host-wide, active first ordered by scheduledAt; optional active filter and pagination.".into(),
            parameters: object_schema(
                vec![],
                json!({
                    "active": { "type": "boolean", "description": "true for active only; false for paused and ended only; omit for all." },
                    "limit": { "type": "integer", "description": "Page size 1..100 (default 50)." },
                    "offset": { "type": "integer", "description": "Rows to skip (default 0)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let filter = ScheduleListFilter {
            active: args.get("active").and_then(|v| v.as_bool()),
            limit: args.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize),
            offset: args.get("offset").and_then(|v| v.as_u64()).map(|n| n as usize),
        };
        let page = schedule::list(&filter).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(json!({
            "items": page.items.iter().map(schedule::model_task).collect::<Vec<_>>(),
            "shown": page.shown,
            "total": page.total,
            "limit": page.limit,
            "offset": page.offset,
        }))
    }
}

pub struct ScheduleViewTool;

impl Tool for ScheduleViewTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedule_view".into(),
            description: "View one scheduled task. Reading by id never activates its target session.".into(),
            parameters: object_schema(vec!["id"], json!({ "id": str_param("Task id returned by schedule_create or schedule_list.") })),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let id = require_str(&args, "id", "schedule_view")?;
        match schedule::view(id).map_err(|e| anyhow::anyhow!("{}", e))? {
            Some(rec) => ok_json(schedule::model_task(&rec)),
            None => ok_json(json!({ "id": id, "code": "schedule_not_found" })),
        }
    }
}

pub struct ScheduleEditTool;

impl Tool for ScheduleEditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "schedule_edit".into(),
            description: "Edit, pause, resume or delete a scheduled task. Only create or modify scheduled tasks at the user's explicit request. update applies the provided fields (at least one of title, prompt, timing/rrule, target, active); active=false pauses, active=true resumes only when a future occurrence exists. delete removes the task.".into(),
            parameters: object_schema(
                vec!["id", "action"],
                json!({
                    "id": str_param("Task id."),
                    "action": { "type": "string", "enum": ["update", "delete"], "description": "update or delete." },
                    "title": str_param("New task name."),
                    "prompt": str_param("New instruction delivered at each occurrence."),
                    "timing": { "type": "object", "description": "Replacement timing object (same shape as schedule_create.timing)." },
                    "rrule": str_param("Replacement rrule string."),
                    "target": { "type": "string", "enum": ["this_session", "new_once", "new"] },
                    "active": { "type": "boolean", "description": "false pauses; true resumes." },
                    "expectedUpdatedAt": str_param("updatedAt from the latest result; if the task changed, nothing changes and schedule_conflict is returned.")
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let id = require_str(&args, "id", "schedule_edit")?;
        let action = require_str(&args, "action", "schedule_edit")?;
        let expected = opt_str(&args, "expectedUpdatedAt");
        let session = current_session();
        if action == "delete" {
            for f in ["title", "prompt", "timing", "rrule", "target", "active"] {
                if args.get(f).is_some() {
                    return Err(anyhow::anyhow!(
                        "schedule_edit: delete accepts only id, action and expectedUpdatedAt"
                    ));
                }
            }
            return match schedule::edit_at(id, None, true, expected, None, crate::automation::now_ms()) {
                Ok(schedule::ScheduleEditOutcome::Deleted { id }) => ok_json(json!({"id": id, "deleted": true})),
                Ok(_) => unreachable!(),
                Err(e) if e.code == "schedule_not_found" => ok_json(json!({"id": id, "code": "schedule_not_found"})),
                Err(e) if e.code == "schedule_conflict" => ok_json(json!({"id": id, "code": "schedule_conflict"})),
                Err(e) => Err(anyhow::anyhow!("{}", e)),
            };
        }
        if action != "update" {
            return Err(anyhow::anyhow!("schedule_edit: action must be update or delete"));
        }
        let mut patch = SchedulePatch::default();
        let mut any = false;
        if let Some(t) = opt_str(&args, "title") {
            patch.title = Some(t.to_string());
            any = true;
        }
        if let Some(p) = opt_str(&args, "prompt") {
            patch.prompt = Some(p.to_string());
            any = true;
        }
        if args.get("rrule").and_then(|v| v.as_str()).is_some() || args.get("timing").is_some() {
            match parse_timing_args(&args) {
                Ok(t) => {
                    patch.timing = Some(t);
                    any = true;
                }
                Err(e) => return Err(anyhow::anyhow!("schedule_edit: invalid_rule: {e}")),
            }
        }
        if args.get("target").is_some() {
            match parse_target(&args, &session) {
                Ok(t) => {
                    patch.target = Some(t);
                    any = true;
                }
                Err(e) => return Err(anyhow::anyhow!("schedule_edit: {e}")),
            }
        }
        if let Some(a) = args.get("active").and_then(|v| v.as_bool()) {
            patch.active = Some(a);
            any = true;
        }
        if !any {
            return Err(anyhow::anyhow!(
                "schedule_edit: update requires at least one of title, prompt, timing/rrule, target, or active"
            ));
        }
        match schedule::edit_at(id, Some(&patch), false, expected, None, crate::automation::now_ms()) {
            Ok(schedule::ScheduleEditOutcome::Updated(rec)) => ok_json(schedule::model_task(&rec)),
            Ok(_) => unreachable!(),
            Err(e) if e.code == "schedule_not_found" => ok_json(json!({"id": id, "code": "schedule_not_found"})),
            Err(e) if e.code == "schedule_conflict" => ok_json(json!({"id": id, "code": "schedule_conflict"})),
            Err(e) => Err(anyhow::anyhow!("{}", e)),
        }
    }
}

// ---------------------------------------------------------------------------
// Goal tools
// ---------------------------------------------------------------------------

pub struct GetGoalTool;

impl Tool for GetGoalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "get_goal".into(),
            description: "Read the current session goal. Returns the id and revision that update_goal requires.".into(),
            parameters: object_schema(vec![], json!({})),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let session = current_session();
        match goal::get(&session).map_err(|e| anyhow::anyhow!("{}", e))? {
            Some(g) => ok_json(g.tool_value()),
            None => ok_json(json!({"goal": null})),
        }
    }
}

pub struct CreateGoalTool;

impl Tool for CreateGoalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "create_goal".into(),
            description: "Create a durable goal with automatic continuation rounds. Use it when the direct human request is a long-running objective, even if the user did not say goal; not for single-turn work.".into(),
            parameters: object_schema(
                vec!["objective"],
                json!({
                    "objective": str_param("The concrete completion objective inferred from the direct human request."),
                    "max_goal_rounds": { "type": "integer", "description": "Optional positive limit on automatic continuation rounds (default 256)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let objective = require_str(&args, "objective", "create_goal")?;
        let cap = args
            .get("max_goal_rounds")
            .and_then(|v| v.as_u64())
            .map(|n| n.min(u32::MAX as u64) as u32);
        let session = current_session();
        let g = goal::create(&session, objective, cap).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(g.tool_value())
    }
}

pub struct UpdateGoalTool;

impl Tool for UpdateGoalTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "update_goal".into(),
            description: "Edit, pause, resume, complete or block the current goal. Actions: edit, pause, resume, complete, blocked. Use goal_id and revision from get_goal. Mark complete only when the objective is actually achieved. Mark blocked only after the same blocking condition persists for at least 3 consecutive goal rounds and give a concrete blocked_reason.".into(),
            parameters: object_schema(
                vec!["goal_id", "revision", "action"],
                json!({
                    "goal_id": str_param("Exact id returned by get_goal."),
                    "revision": { "type": "integer", "description": "Exact positive revision returned by get_goal." },
                    "action": {
                        "type": "string",
                        "enum": ["edit", "pause", "resume", "complete", "blocked"],
                        "description": "edit/pause/resume require the human to ask; complete and blocked are allowed during an automatic round; blocked is refused before the configured minimum round count."
                    },
                    "objective": str_param("Replacement objective; valid only with action edit."),
                    "max_goal_rounds": { "type": "integer", "description": "Replacement cap; valid only with action edit." },
                    "blocked_reason": str_param("Required with action blocked: the concrete condition that persisted across rounds.")
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let goal_id = require_str(&args, "goal_id", "update_goal")?;
        let revision = args
            .get("revision")
            .and_then(|v| v.as_u64())
            .filter(|n| *n >= 1)
            .ok_or_else(|| anyhow::anyhow!("update_goal: revision must be a positive integer"))?;
        let action = require_str(&args, "action", "update_goal")?;
        let session = current_session();
        let current = goal::get(&session)
            .map_err(|e| anyhow::anyhow!("{}", e))?
            .ok_or_else(|| anyhow::anyhow!("GOAL_NOT_FOUND: no goal is currently set"))?;
        let out = match action {
            "edit" => {
                let objective = opt_str(&args, "objective").filter(|s| !s.is_empty());
                let cap = args
                    .get("max_goal_rounds")
                    .and_then(|v| v.as_u64())
                    .filter(|n| *n > 0)
                    .map(|n| n.min(u32::MAX as u64) as u32);
                if objective.is_none() && cap.is_none() {
                    return Err(anyhow::anyhow!(
                        "update_goal: edit requires objective and/or max_goal_rounds"
                    ));
                }
                goal::edit(&session, goal_id, revision, objective, cap)
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            }
            "pause" => goal::pause(&session, goal_id, revision)
                .map_err(|e| anyhow::anyhow!("{}", e))?,
            "resume" => {
                if current.id == goal_id && current.revision == revision && current.phase == GoalPhase::Paused {
                    return Err(anyhow::anyhow!(
                        "GOAL_TOOL_RESUME_PAUSED: the model cannot resume a paused goal; the user must resume it"
                    ));
                }
                goal::resume(&session, goal_id, revision).map_err(|e| anyhow::anyhow!("{}", e))?
            }
            "complete" => goal::complete(&session, goal_id, revision)
                .map_err(|e| anyhow::anyhow!("{}", e))?,
            "blocked" => {
                let reason = require_str(&args, "blocked_reason", "update_goal")
                    .map_err(|_| anyhow::anyhow!("update_goal: blocked_reason is required with action blocked"))?;
                if current.id == goal_id
                    && current.revision == revision
                    && current_goal_round().as_deref() == Some(goal_id)
                    && current.rounds_started < BLOCKED_AFTER_CONSECUTIVE_ROUNDS
                {
                    return Err(anyhow::anyhow!(
                        "GOAL_TOOL_BLOCK_THRESHOLD: blocked requires at least {BLOCKED_AFTER_CONSECUTIVE_ROUNDS} consecutive goal rounds; current round is {}",
                        current.rounds_started
                    ));
                }
                goal::block(&session, goal_id, revision, "model-reported", reason)
                    .map_err(|e| anyhow::anyhow!("{}", e))?
            }
            other => return Err(anyhow::anyhow!("update_goal: unknown action {other:?}")),
        };
        ok_json(out.tool_value())
    }
}

// ---------------------------------------------------------------------------
// Team task board tools
// ---------------------------------------------------------------------------

fn str_array(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for it in items {
                let s = it
                    .as_str()
                    .ok_or_else(|| format!("{key} must be an array of strings"))?;
                out.push(s.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(format!("{key} must be an array of strings")),
    }
}

pub struct TeamTaskCreateTool;

impl Tool for TeamTaskCreateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "team_task_create".into(),
            description: "Create a shared team task. One unowned pending task on the Team board; use blocked_by task ids to order work and write_scopes (workspace-relative prefixes) to record advisory file ownership.".into(),
            parameters: object_schema(
                vec!["subject", "description"],
                json!({
                    "subject": str_param("Concise task title."),
                    "description": str_param("Complete task details and acceptance criteria."),
                    "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Task ids that must complete first." },
                    "write_scopes": { "type": "array", "items": { "type": "string" }, "description": "Advisory workspace-relative file or directory prefixes." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let subject = require_str(&args, "subject", "team_task_create")?;
        let description = require_str(&args, "description", "team_task_create")?;
        let blocked_by = str_array(&args, "blocked_by").map_err(|e| anyhow::anyhow!("{}", e))?.unwrap_or_default();
        let scopes = str_array(&args, "write_scopes").map_err(|e| anyhow::anyhow!("{}", e))?.unwrap_or_default();
        let root = current_team_root();
        let v = team::create(&root, subject, description, &blocked_by, &scopes).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(v)
    }
}

pub struct TeamTaskListTool;

impl Tool for TeamTaskListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "team_task_list".into(),
            description: "List shared team tasks. Includes readiness, owner, revision, blockers and write-scope warnings.".into(),
            parameters: object_schema(
                vec![],
                json!({
                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] },
                    "owner": { "type": "string", "description": "Owner agent name filter (cannot combine with unowned)." },
                    "unowned": { "type": "boolean", "description": "Filter by whether a task has no owner." },
                    "ready": { "type": "boolean", "description": "Readiness filter." },
                    "cursor": { "type": "integer", "description": "Zero-based offset (default 0)." },
                    "limit": { "type": "integer", "description": "Rows 1..100 (default 50)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let filter = TeamListFilter {
            status: opt_str(&args, "status").map(str::to_string),
            owner: opt_str(&args, "owner").map(str::to_string),
            unowned: args.get("unowned").and_then(|v| v.as_bool()),
            ready: args.get("ready").and_then(|v| v.as_bool()),
            cursor: args.get("cursor").and_then(|v| v.as_u64()).map(|n| n as usize),
            limit: args.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize),
        };
        let root = current_team_root();
        let v = team::list(&root, &filter).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(v)
    }
}

pub struct TeamTaskGetTool;

impl Tool for TeamTaskGetTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "team_task_get".into(),
            description: "Read one shared team task. Get its complete latest value before changing or executing it.".into(),
            parameters: object_schema(vec!["task_id"], json!({ "task_id": str_param("Shared task id.") })),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let task_id = require_str(&args, "task_id", "team_task_get")?;
        let root = current_team_root();
        let v = team::get(&root, task_id).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(v)
    }
}

pub struct TeamTaskUpdateTool;

impl Tool for TeamTaskUpdateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "team_task_update".into(),
            description: "Compare-and-set a shared team task action. Use the latest revision from team_task_get or team_task_list. Workflow: list, get, claim with the current revision, perform the work, then complete. Task readiness never starts an owner; send a message when another agent must act.".into(),
            parameters: object_schema(
                vec!["task_id", "expected_revision", "action"],
                json!({
                    "task_id": str_param("Shared task id."),
                    "expected_revision": { "type": "integer", "description": "Current task revision used as the CAS precondition." },
                    "action": {
                        "type": "string",
                        "enum": ["claim", "release", "edit", "set_dependencies", "complete", "reopen", "reassign", "delete"],
                        "description": "Task transition to apply."
                    },
                    "subject": str_param("Replacement title for edit."),
                    "description": str_param("Replacement details for edit."),
                    "blocked_by": { "type": "array", "items": { "type": "string" }, "description": "Complete blocker list for set_dependencies." },
                    "write_scopes": { "type": "array", "items": { "type": "string" }, "description": "Replacement workspace-relative write scopes for edit; [] clears them." },
                    "owner": { "type": "string", "description": "Agent name for root-only reassign; omit to unassign." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let task_id = require_str(&args, "task_id", "team_task_update")?;
        let expected_revision = args
            .get("expected_revision")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| anyhow::anyhow!("team_task_update: expected_revision must be a non-negative integer"))?;
        let action = require_str(&args, "action", "team_task_update")?;
        let caller = crate::automation::current_agent_name();
        let subject = opt_str(&args, "subject").map(str::to_string);
        let description = opt_str(&args, "description").map(str::to_string);
        let blocked_by = str_array(&args, "blocked_by").map_err(|e| anyhow::anyhow!("{}", e))?;
        let write_scopes = str_array(&args, "write_scopes").map_err(|e| anyhow::anyhow!("{}", e))?;
        let owner = match action {
            "reassign" => Some(opt_str(&args, "owner").map(str::to_string)),
            _ => None,
        };
        let req = TeamUpdateRequest {
            task_id: task_id.to_string(),
            expected_revision,
            action: action.to_string(),
            subject,
            description,
            blocked_by,
            write_scopes,
            owner,
        };
        let root = current_team_root();
        let v = team::update(&root, &caller, &req).map_err(|e| anyhow::anyhow!("{}", e))?;
        ok_json(v)
    }
}

// ---------------------------------------------------------------------------
// Workflow + Ralph tools
// ---------------------------------------------------------------------------

fn parse_inline_steps(meta: &Value, steps: &Value) -> Result<WorkflowDefinition, String> {
    let name = meta
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("inline")
        .to_string();
    let description = meta.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let when_to_use = meta.get("whenToUse").or_else(|| meta.get("when_to_use")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let phases: Vec<workflow::WorkflowPhase> = meta
        .get("phases")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let title = p.get("title").and_then(|t| t.as_str())?.to_string();
                    let detail = p.get("detail").and_then(|d| d.as_str()).unwrap_or("").to_string();
                    Some(workflow::WorkflowPhase { title, detail })
                })
                .collect()
        })
        .unwrap_or_default();
    let steps: Vec<WorkflowStep> = serde_json::from_value(steps.clone())
        .map_err(|e| format!("invalid workflow steps: {e}"))?;
    Ok(WorkflowDefinition {
        name,
        description,
        when_to_use,
        phases,
        steps,
        max_agents: meta.get("maxAgents").or_else(|| meta.get("max_agents")).and_then(|v| v.as_u64()).map(|n| n as u32),
        builtin: false,
    })
}

pub struct WorkflowTool;

impl Tool for WorkflowTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "workflow".into(),
            description: "Run a workflow definition that fans out subagents. Named or inline DAG of agent/tool/shell/script/map steps returning its final JSON value. Use ONLY when the user explicitly asks for a workflow or large multi-agent orchestration; for one or two delegations prefer spawn_agent. Steps read {{args.x}}, {{item}} and {{steps.<id>}}; run_in_background returns an owned job id immediately.".into(),
            parameters: object_schema(
                vec!["definition"],
                json!({
                    "definition": str_param("Stored workflow definition name, or inline when passing steps."),
                    "meta": { "type": "object", "description": "Inline metadata {name, description, whenToUse, phases, maxAgents}." },
                    "steps": { "type": "array", "description": "Inline steps [{id, kind: agent|tool|shell|script|map, prompt, tool, args, command, script, depends_on, items, max_concurrency, phase}]. A script step runs bounded JS with args and steps as data globals (no fs/net/process) and returns its completion value. Required when definition is inline or unknown-and-inline.", "items": { "type": "object" } },
                    "args": { "type": "object", "description": "JSON object exposed to the script as {{args.<field>}}." },
                    "run_in_background": { "type": "boolean", "description": "Return immediately with {kind:'background', jobId, runId}; collect via job tools." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let name = args
            .get("definition")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("workflow: missing required parameter definition (a name, or inline with steps)"))?;
        let host = workflow::global_host().ok_or_else(|| {
            anyhow::anyhow!("workflow runner is not available in this host (no WorkflowHost installed)")
        })?;
        let call_args = args.get("args").cloned().unwrap_or(Value::Null);
        let background = args.get("run_in_background").and_then(|v| v.as_bool()).unwrap_or(false);
        let session = current_session();

        if name == "ralph-loop" && args.get("steps").is_none() {
            let objective = call_args
                .get("objective")
                .or_else(|| args.get("objective"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("workflow: ralph-loop requires args.objective"))?;
            let max_rounds = call_args.get("maxRounds").and_then(|v| v.as_u64()).map(|n| n as u32);
            return run_ralph_with_host(objective, max_rounds, host, &session);
        }

        let def = if let Some(steps) = args.get("steps").filter(|s| s.is_array()) {
            let meta = args.get("meta").cloned().unwrap_or_else(|| json!({"name": name}));
            let mut d = parse_inline_steps(&meta, steps).map_err(|e| anyhow::anyhow!("workflow: {e}"))?;
            if name != "inline" {
                d.name = name.to_string();
            }
            d.validate().map_err(|e| anyhow::anyhow!("{e}"))?;
            d
        } else {
            workflow::get_definition(name)
                .map_err(|e| anyhow::anyhow!("{}", e))?
                .ok_or_else(|| anyhow::anyhow!("WORKFLOW_NOT_FOUND: no workflow definition named {name:?}"))?
        };
        def.validate().map_err(|e| anyhow::anyhow!("{e}"))?;
        let cwd = tool_workspace_cwd();
        let opts = RunOptions {
            session_id: session.clone(),
            cwd,
            max_agents: None,
            background,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        if background {
            let job_id = match workflow::job_sink() {
                Some(sink) => sink.register("", &def.name, &session).ok(),
                None => None,
            };
            let run_id = crate::automation::new_id("wfrun");
            let def_for_thread = def.clone();
            let args_for_thread = call_args.clone();
            let opts_for_thread = RunOptions {
                session_id: session.clone(),
                cwd: opts.cwd.clone(),
                max_agents: None,
                background: true,
                cancel: opts.cancel.clone(),
            };
            let host_for_thread = host.clone();
            let sink = workflow::job_sink();
            let run_id_thread = run_id.clone();
            let job_id_thread = job_id.clone();
            std::thread::spawn(move || {
                let record = workflow::execute_definition(&def_for_thread, &args_for_thread, &opts_for_thread, host_for_thread.as_ref());
                let finished = record.as_ref().map(|r| r.id.clone()).unwrap_or_else(|_| run_id_thread.clone());
                let ok = matches!(&record, Ok(r) if r.status == RunStatus::Completed);
                let summary = match &record {
                    Ok(rec) => match &rec.error {
                        Some(e) => e.clone(),
                        None => serde_json::to_string(&rec.result.clone().unwrap_or(Value::Null)).unwrap_or_default(),
                    },
                    Err(e) => e.message.clone(),
                };
                if let (Some(sink), Some(job_id)) = (sink, job_id_thread) {
                    sink.finish(&job_id, &finished, ok, &summary);
                }
            });
            return ok_json(json!({
                "kind": "background",
                "jobId": job_id.unwrap_or_else(|| run_id.clone()),
                "runId": run_id,
            }));
        }
        let rec = workflow::execute_definition(&def, &call_args, &opts, host.as_ref())
            .map_err(|e| anyhow::anyhow!("{}", e))?;
        match rec.status {
            RunStatus::Completed => ok_json(json!({
                "kind": "foreground",
                "runId": rec.id,
                "agentsStarted": rec.agents_started,
                "result": rec.result.unwrap_or(Value::Null),
            })),
            RunStatus::Cancelled => Err(anyhow::anyhow!(
                "CANCELLED: workflow run was cancelled ({})",
                rec.id
            )),
            RunStatus::Failed => Err(anyhow::anyhow!(
                "{}: workflow run failed: {}",
                rec.error_code.as_deref().unwrap_or("RUN_FAILED"),
                rec.error.unwrap_or_else(|| "unknown error".into())
            )),
            RunStatus::Running => Err(anyhow::anyhow!("RUN_FAILED: workflow run did not settle")),
        }
    }
}

fn run_ralph_with_host(
    objective: &str,
    max_rounds: Option<u32>,
    host: Arc<dyn workflow::WorkflowHost>,
    session: &str,
) -> anyhow::Result<ToolOutput> {
    let settings = RalphSettings::default();
    let mut runner = |round: &ralph::RalphRound| -> Result<String, String> {
        let call = AgentCall {
            prompt: round.prompt.clone(),
            step_id: format!("ralph-round-{}", round.round),
            phase: Some("Fresh-agent rounds".into()),
            item: None,
            cwd: tool_workspace_cwd(),
            session_id: session.to_string(),
        };
        host.run_agent(&call)
    };
    let cancel = || false;
    let result = ralph::run_ralph(objective, max_rounds, &settings, session, &mut runner, &cancel)
        .map_err(|e| anyhow::anyhow!("{}", e))?;
    match result.status {
        ralph::RalphRunStatus::Complete | ralph::RalphRunStatus::Blocked | ralph::RalphRunStatus::BudgetLimited => {
            let text = ralph::render_result_text(&result, settings.max_result_chars);
            Ok(text)
        }
        ralph::RalphRunStatus::RoundFailed => Err(anyhow::anyhow!(
            "{}: {}",
            result.error_code.as_deref().unwrap_or("RALPH_ROUND_FAILED"),
            result.error.unwrap_or_else(|| "ralph round failed".into())
        )),
        ralph::RalphRunStatus::Cancelled => Err(anyhow::anyhow!("ABORTED: ralph run was cancelled")),
    }
}

pub struct RalphTool;

impl Tool for RalphTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ralph".into(),
            description: "Run a fresh-agent Ralph loop toward an objective. Each round starts a new child with no conversation seed and receives only the previous bounded structured handoff; the shared workspace is the durable memory. Use ONLY when the direct human explicitly asks for a Ralph loop or fresh-agent iterative execution. Completion and blockers are worker reports, not independent verification.".into(),
            parameters: object_schema(
                vec!["objective"],
                json!({
                    "objective": str_param("Immutable completion objective for every fresh round."),
                    "max_rounds": { "type": "integer", "description": "Optional round cap override (1..deployment ceiling, default 256)." }
                }),
            ),
        }
    }
    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let objective = require_str(&args, "objective", "ralph")?;
        let max_rounds = args.get("max_rounds").and_then(|v| v.as_u64()).map(|n| n as u32);
        let host = workflow::global_host().ok_or_else(|| {
            anyhow::anyhow!("RALPH_PROVIDER_UNAVAILABLE: no fresh-agent runner is installed in this host")
        })?;
        let session = current_session();
        run_ralph_with_host(objective, max_rounds, host, &session)
    }
}
