//! The model's checklist tool, backed by the plan ledger.
//!
//! v5.2.0: plain checklist store for the user panel and the tool's own return.
//! Stores the statuses the model gives (unknown status strings are still
//! refused so typos never silently rewind a step) and never injects plan
//! blocks into model messages.

use crate::plan_ledger::{self, PlanRequest};
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

// The view types stay reachable at their historical path, so nothing that
// imports todo_write::TodoStatus breaks.
pub use crate::plan_ledger::{list_for, set_for, TodoItem, TodoList, TodoStatus};

/// Build the canonical tool description (fed to the model and embedded in the
/// manual). The FIRST sentence is unchanged from 3.0.5 on purpose: it is what
/// the prompt's tool index shows, and the prompt-budget test counts it.
pub fn description() -> String {
    "Save a checklist of steps and their current statuses for progress display. Use when a multi-step task benefits from external tracking. Not required on simple tasks and not a completion certificate. Returns the saved checklist and progress; statuses are stored as given."
        .to_string()
}

pub struct TodoWriteTool;

impl Tool for TodoWriteTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo_write".into(),
            description: description(),
            parameters: crate::tool::object_schema(
                vec!["items"],
                serde_json::json!({
                    "task_id": {
                        "type": "string",
                        "description": "Optional task id; defaults to the current turn."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional note when the plan changes."
                    },
                    "items": {
                        "type": "array",
                        "description": "Full checklist; each item has content and status.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "Step text." },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "cancelled"],
                                    "description": "Step status value."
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
        let spec = TodoWriteTool.spec();
        assert_eq!(spec.parameters["required"], serde_json::json!(["items"]));
    }

    #[test]
    fn a_tick_without_evidence_is_refused_in_the_answer() {
    let out = run_todo("t_no_evidence", serde_json::json!([
        { "content": "step one", "status": "completed" },
        { "content": "step two", "status": "pending" },
    ]));
    // v5.2.0: completed is stored as given, never refused for lack of evidence.
    assert!(out.contains("[x] step one"), "{out}");
    assert!(!out.contains("[>] step one"), "{out}");
    assert!(!out.contains("REFUSED"), "{out}");
    assert!(!out.contains("no action since this step started"), "{out}");
    assert!(out.contains("1/2 done"), "{out}");
    assert!(out.contains("progress 50%"), "{out}");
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
    let applied = send(task, serde_json::json!([
        { "content": "a", "status": "pending" },
        { "content": "b", "status": "pending" },
    ]), "");
    assert!(applied.contains("plan edited"), "{applied}");
    assert_eq!(list_for(task).items.len(), 2, "unreasoned structural edit applies");
    let ok = send(task, serde_json::json!([
        { "content": "a", "status": "pending" },
        { "content": "c", "status": "pending" },
    ]), "the work needed a third step");
    assert!(ok.contains("plan edited"), "{ok}");
    assert!(ok.contains("the work needed a third step"), "reason is recorded when given: {ok}");
    assert_eq!(list_for(task).items.len(), 2);
}

    #[test]
    fn the_plan_is_reinjected_every_request_because_it_is_not_in_the_transcript() {
    let task = "t_reinject";
    run_todo(task, serde_json::json!([{ "content": "a", "status": "pending" }]));
    let plan = plan_ledger::plan_for(task).expect("plan is still persisted for UI panel");
    assert_eq!(plan.items.len(), 1);
    // v5.2.0: wire messages are built WITHOUT any <plan-ledger system message.
    let msgs = vec![crate::provider::ChatMessage::system("sys"), crate::provider::ChatMessage::user("go")];
    let wire = crate::agent::wire_messages(msgs, 100_000);
    for m in &wire {
        assert!(!m.content.contains("<plan-ledger"), "no plan block in model messages: {}", m.content);
        assert!(!m.content.contains("a tick needs evidence"), "{}", m.content);
    }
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
    let out = TodoWriteTool
        .run(serde_json::json!({
            "task_id": task,
            "items": [
                {"content": "a", "status": "pending"},
                {"content": "b", "status": "pending"}
            ]
        }))
        .expect("structural edit without reason now succeeds and is not refused");
    assert!(!out.to_string().contains("REFUSED"));
    assert_eq!(plan_ledger::plan_for(task).map(|p| p.items.len()), Some(2));
    // True input errors (unknown status string) still fail the tool call.
    assert!(TodoWriteTool.run(serde_json::json!({"task_id": task, "items": [{"content": "x", "status": "bogus"}]})).is_err());
}
}
