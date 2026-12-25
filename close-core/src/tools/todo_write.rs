//! The model's plan tool, backed by the plan ledger.
//!
//! 3.0.5 and earlier: this tool WAS the whole plan system. It stored whatever
//! the model sent and counted the statuses the model wrote — so a step could be
//! "completed" with nothing behind it, and "progress" was a restatement of the
//! model's own claim.
//!
//! v3.0.6: the state lives in [crate::plan_ledger], which gates every
//! completion on a real action from the turn, computes the progress rate instead
//! of accepting one, refuses a structural plan edit that carries no reason, and
//! survives context compaction because the ledger is re-injected into every
//! request rather than read out of the transcript.
//!
//! This file is only the tool shell: parse the call, hand it to the ledger,
//! render what happened. The rules live in one place (plan_ledger) so the tool,
//! the loop and the tests cannot drift apart.

use crate::plan_ledger::{self, PlanRequest};
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

// The view types stay reachable at their historical path, so nothing that
// imports todo_write::TodoStatus breaks.
pub use crate::plan_ledger::{list_for, set_for, TodoItem, TodoList, TodoStatus};

/// Build the canonical tool description (fed to the model and embedded in the
/// manual). The FIRST sentence is unchanged from 3.0.5 on purpose: it is what
/// the prompt's tool index shows, and the prompt-budget test counts it.
pub fn description() -> String {
    "Create and maintain a task checklist for the current task. Use it \
     proactively when the work has 3+ distinct steps: first create the checklist, \
     then mark each step in_progress when you start it and completed when it is \
     actually done (after verification, not before). Exactly one step should be \
     in_progress at a time. States: pending, in_progress, completed, cancelled. \
     \n\
     A COMPLETED STEP MUST CARRY EVIDENCE. The harness only accepts a completion \
     when something real happened after the step started: a file the journal saw \
     change, a command that exited 0, or a read-back of a file this turn wrote. \
     A claim with nothing behind it is refused, the step is not ticked (a new or \
     pending step stays pending; an in-progress step stays in progress), and \
     the answer says what was missing — do the work, then tick it. A brand-new \
     step cannot arrive completed.\n\
     CHANGING THE PLAN NEEDS A REASON. Adding, removing, reordering or merging \
     items is a structural edit: pass a reason of one sentence saying why, or the \
     edit is refused and the stored plan is untouched. Status-only updates never \
     need a reason. The answer reports the computed progress \
     (evidenced_done / current_items) and the revision."
        .to_string()
}

pub struct TodoWriteTool;

impl Tool for TodoWriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_write".into(),
            description: description(),
            parameters: crate::tool::object_schema(
                vec!["task_id", "items"],
                serde_json::json!({
                    "task_id": {
                        "type": "string",
                        "description": "The current task id (use the value from the system prompt). Optional: the runtime knows which task this turn belongs to."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why the PLAN changed. Required when items are added, removed, reordered or merged; ignored for status-only updates."
                    },
                    "items": {
                        "type": "array",
                        "description": "The full checklist to persist. Include EVERY item with its current state; missing items are dropped (and dropping one is a structural edit).",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "A specific, actionable step." },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "cancelled"],
                                    "description": "pending (not started), in_progress (working now), completed (done AND backed by an action this turn), cancelled (no longer needed)."
                                }
                            },
                            "required": ["content", "status"]
                        }
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let task_id = plan_ledger::resolve_task(
            args.get("task_id").and_then(|v| v.as_str()).unwrap_or(""),
        );
        let reason = args
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let raw_items = args.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut items = Vec::new();
        for it in &raw_items {
            let content = it.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if content.trim().is_empty() {
                continue;
            }
            // T-P2-71: `TodoStatus::parse` maps anything it does not know to
            // `pending`, so "in-progress", "in progress" or "done" silently
            // REWOUND a step that was already in flight. An unknown status is a
            // mistake with a one-line fix, so it is refused and named.
            let status_raw = it
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("pending")
                .trim();
            let status = match status_raw {
                "" | "pending" | "in_progress" | "completed" | "cancelled" => {
                    TodoStatus::parse(status_raw)
                }
                other => {
                    return Err(anyhow::anyhow!(
                        "todo_write: unknown status {other:?} on item {}. Use pending | in_progress | completed | cancelled. Nothing was written.",
                        items.len() + 1
                    ))
                }
            };
            items.push(TodoItem { content, status });
        }

        match plan_ledger::write(&task_id, PlanRequest { items, reason }) {
            Ok(report) => {
                let mut out = report.render;
                if !report.rejected.is_empty() {
                    out.push_str("\n\nREFUSED completions (the step was NOT marked done; do the work it names, then tick it again):\n");
                    for line in &report.rejected {
                        out.push_str(&format!("- {line}\n"));
                    }
                }
                if let Some(delta) = report.structural {
                    out.push_str(&format!("plan edited: {delta}\n"));
                }
                Ok(ToolOutput::from(out))
            }
            Err(refused) => {
                // P2-90: the plan did NOT change, so this is a FAILED tool call
                // (success=false) — not an Ok whose text happens to say
                // "unchanged". Show the state so the model can see what it is
                // editing, and tell it exactly what to send.
                let current = plan_ledger::plan_for(&task_id)
                    .map(|p| p.render())
                    .unwrap_or_else(|| "(empty list)".to_string());
                Err(anyhow::anyhow!(
                    "{}\n\nCurrent plan (unchanged):\n{}",
                    refused.message, current
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test = one task id, decided by the test. The ledger is process-wide,
    /// so a shared id would let a parallel test edit this one's plan.
    /// T-P2-71: `TodoStatus::parse` maps anything unknown to `pending`, so
    /// "in-progress" silently REWOUND a step that was in flight.
    #[test]
    fn an_unknown_status_is_refused_instead_of_becoming_pending() {
        let err = TodoWriteTool
            .run(serde_json::json!({
                "task_id": "t-status",
                "items": [{ "content": "step one", "status": "in-progress" }]
            }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown status"), "{err}");
        assert!(err.contains("in_progress"), "the allowed set must be named: {err}");
    }

    fn run_todo(task_id: &str, items_json: serde_json::Value) -> String {
        plan_ledger::reset(task_id);
        send(task_id, items_json, "")
    }

    /// One more call against the SAME plan (no reset) — the normal turn shape.
    fn send(task_id: &str, items_json: serde_json::Value, reason: &str) -> String {
        send_result(task_id, items_json, reason).unwrap()
    }

    fn send_result(task_id: &str, items_json: serde_json::Value, reason: &str) -> anyhow::Result<String> {
        let tool = TodoWriteTool;
        let mut args = serde_json::json!({
            "task_id": task_id,
            "items": items_json,
        });
        if !reason.is_empty() {
            args["reason"] = serde_json::json!(reason);
        }
        tool.run(args).map(|o| o.to_string())
    }

    #[test]
    fn creates_and_renders() {
        let out = run_todo("t_create", serde_json::json!([
            { "content": "step one", "status": "in_progress" },
            { "content": "step two", "status": "pending" },
        ]));
        assert!(out.contains("[>] step one"), "{out}");
        assert!(out.contains("[ ] step two"), "{out}");
        assert!(out.contains("0/2 done"), "{out}");
        assert!(out.contains("1 in progress"), "{out}");
        assert!(out.contains("progress 0%"), "{out}");
    }

    #[test]
    fn a_tick_without_evidence_is_refused_in_the_answer() {
        let out = run_todo("t_no_evidence", serde_json::json!([
            { "content": "step one", "status": "completed" },
            { "content": "step two", "status": "pending" },
        ]));
        // v3.1.1: the refused item is NOT ticked and is NOT turned into a
        // running step either — it stays pending.
        assert!(out.contains("[ ] step one"), "the step must stay pending: {out}");
        assert!(!out.contains("[>] step one"), "a refused claim must not invent in_progress: {out}");
        assert!(out.contains("REFUSED completions"), "{out}");
        assert!(out.contains("no action since this step started"), "{out}");
        assert!(out.contains("0/2 done"), "{out}");
        assert!(out.contains("0 in progress"), "no step may be running: {out}");
    }

    /// v3.0.6: a completion really is stored once the turn produced the action.
    /// The 3.0.5 version of this test asserted that a model-claimed "completed"
    /// was stored verbatim; that claim is exactly what the ledger now rejects,
    /// so the test asserts the stronger contract: the tick is stored AFTER the
    /// action, and the evidence is attached to it.
    #[test]
    fn updates_state_when_the_action_happened() {
        let task = "t_update";
        run_todo(task, serde_json::json!([
            { "content": "step one", "status": "in_progress" },
            { "content": "step two", "status": "in_progress" },
        ]));
        let mut plan = plan_ledger::plan_for(task).expect("plan");
        plan.push_action(
            plan_ledger::ActionKind::FileChanged,
            "write_file",
            "note.txt",
            true,
            "created",
        );
        plan_ledger::store_plan(plan);
        let out = send(task, serde_json::json!([
            { "content": "step one", "status": "completed" },
            { "content": "step two", "status": "in_progress" },
        ]), "");
        assert!(out.contains("1/2 done"), "{out}");
        assert!(out.contains("progress 50%"), "{out}");
        let list = list_for(task);
        assert_eq!(list.items.len(), 2);
        assert_eq!(list.items[0].status, TodoStatus::Completed);
        assert_eq!(list.items[1].status, TodoStatus::InProgress);
        assert!(list.summary().contains("1/2 done"));
    }

    #[test]
    fn drops_empty_content() {
        let out = run_todo("t_drop", serde_json::json!([
            { "content": "", "status": "pending" },
            { "content": "valid step", "status": "pending" },
        ]));
        assert!(!out.contains("2."), "empty item must not produce a numbered row: {out}");
        assert!(out.contains("1. [ ] valid step"), "only the non-empty item should render: {out}");
        assert!(out.contains("0/1 done"), "count must reflect dropped items: {out}");
    }

    #[test]
    fn a_structural_edit_needs_a_reason_and_says_so() {
        let task = "t_reason";
        run_todo(task, serde_json::json!([{ "content": "a", "status": "pending" }]));
        // P2-90: a refused structural edit is now a failed tool call (Err).
        let refused = send_result(task, serde_json::json!([
            { "content": "a", "status": "pending" },
            { "content": "b", "status": "pending" },
        ]), "")
            .expect_err("a refused structural edit must be an Err")
            .to_string();
        assert!(refused.contains("STRUCTURE changed"), "{refused}");
        assert!(refused.contains("Current plan (unchanged)"), "{refused}");
        assert_eq!(list_for(task).items.len(), 1, "nothing may be applied");
        let ok = send(
            task,
            serde_json::json!([
                { "content": "a", "status": "pending" },
                { "content": "b", "status": "pending" },
            ]),
            "the work needed a second step",
        );
        assert!(ok.contains("plan edited"), "{ok}");
        assert!(ok.contains("the work needed a second step"), "{ok}");
        assert_eq!(list_for(task).items.len(), 2);
    }

    #[test]
    fn the_plan_is_reinjected_every_request_because_it_is_not_in_the_transcript() {
        let task = "t_reinject";
        run_todo(task, serde_json::json!([{ "content": "a", "status": "pending" }]));
        let block = plan_ledger::prompt_block_for(task).expect("a plan must produce a block");
        assert!(block.contains("<plan-ledger"), "{block}");
        assert!(block.contains("1. [ ] a"), "{block}");
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-90: a refused structural edit was returned as Ok(ToolOutput) with
    /// success=true, so downstream counted a refused plan edit as a success.
    #[test]
    fn p2_90_refused_structural_edit_is_a_failed_tool_call() {
        let task = "p2c_t90";
        plan_ledger::reset(task);
        TodoWriteTool
            .run(serde_json::json!({"task_id": task, "items": [{"content": "a", "status": "pending"}]}))
            .unwrap();
        let err = TodoWriteTool
            .run(serde_json::json!({
                "task_id": task,
                "items": [
                    {"content": "a", "status": "pending"},
                    {"content": "b", "status": "pending"}
                ]
            }))
            .expect_err("a refused structural edit must not report success")
            .to_string();
        assert!(err.contains("STRUCTURE changed"), "{err}");
        assert!(err.contains("Current plan (unchanged)"), "{err}");
        assert_eq!(plan_ledger::plan_for(task).map(|p| p.items.len()), Some(1));
    }
}
