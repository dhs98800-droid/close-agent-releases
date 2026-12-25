//! view_task — the cross-conversation task board.
//!
//! A conversation can ask "what else is running, and where is it?" and get the
//! ledger rows other conversations wrote. With an id it returns the detail plus
//! the tail of that task's last assistant text, which is enough for another
//! agent to stand in the same scene without reading the whole transcript.

use crate::task_ledger::{now_ms, render_board, TaskLedger};
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct ViewTaskTool;

impl Tool for ViewTaskTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "view_task".into(),
            description: "Show tasks running in other chats, or one task by id. \
                Use it when the user says 'continue that task', 'what is the other window doing', \
                or asks you to take over work started elsewhere. Read-only."
                .into(),
            parameters: crate::tool::object_schema(
                Vec::<&str>::new(),
                serde_json::json!({
                    "id": {
                        "type": "string",
                        "description": "Task id (or unique prefix). Omit to list the board."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "With no id: include finished tasks, not just running ones."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let ledger = TaskLedger::default_ledger();
        let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
        let all = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        if !id.is_empty() {
            return match ledger.get(id) {
                Some(r) => Ok(format!(
                    "task: {id}\nsession: {session}\nstatus: {status}\ntitle: {title}\nmodel: {model} ({provider})\ncwd: {cwd}\nsteps: {steps} · tools: {tools}\nupdated: {updated} ms ago\nlast tool: {tool}\n--- last assistant text ---\n{summary}",
                    id = r.id,
                    session = r.session_id,
                    status = r.status,
                    title = r.title,
                    model = r.model,
                    provider = r.provider,
                    cwd = r.cwd,
                    steps = r.steps,
                    tools = r.tool_calls,
                    updated = now_ms().saturating_sub(r.updated_at),
                    tool = if r.last_tool.is_empty() { "-" } else { &r.last_tool },
                    summary = if r.summary.trim().is_empty() { "(no text recorded)" } else { r.summary.trim() }
                )),
                None => Ok(format!(
                    "view_task: no task matches {id:?}. Call view_task with no id to list what exists."
                )),
            };
        }
        let rows = if all { ledger.list(30) } else { ledger.active() };
        let body = if rows.is_empty() && !all {
            format!(
                "no task is running right now.\n{}",
                render_board(&ledger.list(8), now_ms())
            )
        } else {
            render_board(&rows, now_ms())
        };
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_is_read_only_and_optional() {
        let s = ViewTaskTool.spec();
        assert_eq!(s.name, "view_task");
        assert!(s.description.contains("other chats"), "the summary must name the scope: {}", s.description);
        assert_eq!(s.parameters["required"].as_array().map(|a| a.len()), Some(0));
    }

    #[test]
    fn unknown_id_returns_a_recoverable_message() {
        let out = ViewTaskTool
            .run(serde_json::json!({"id": "definitely-not-a-task-xyz"}))
            .unwrap();
        assert!(out.contains("no task matches"));
    }
}
