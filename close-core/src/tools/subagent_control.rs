//! The sub-agent control tools: `list_agents`, `send_message`, `wait_agent`
//! and `interrupt_agent`.
//!
//! `spawn_agent` dispatches work and returns a summary at the end. These four
//! tools are what turns that into a TREE the caller can steer: discover the
//! children, send one of them a new instruction while it runs, wait for what
//! it reports back, and stop one that goes the wrong way.
//!
//! The state they work on lives in `crate::subagent_registry`.
//!
//! Direction of a message:
//!
//! * the caller names a child: the message is steered into that child's
//!   inbox and the child picks it up at its next step;
//! * the caller names "parent" (and is itself a child): the message goes into
//!   the reply queue its parent is waiting on.

use std::time::Duration;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// The task id of the agent that is running this tool call.
fn current_task_id() -> String {
    crate::journal::current_task()
}

/// The registered child this call is running as, if any.
fn current_child() -> Option<crate::subagent_registry::SubagentEntry> {
    let task = current_task_id();
    if task.is_empty() {
        return None;
    }
    crate::subagent_registry::find_by_task_id(&task)
}

/// Format the list of children as one readable block.
fn render_list() -> String {
    render_views(crate::subagent_registry::list())
}

/// Format one snapshot of child views as a readable block.
fn render_views(views: Vec<crate::subagent_registry::AgentView>) -> String {
    if views.is_empty() {
        return "No sub-agent is running in this process.".to_string();
    }
    let mut out = String::new();
    for view in views {
        out.push_str(&format!(
            "{} [{}] {} ({} ms, {} sent, {} pending)",
            view.id,
            view.status,
            view.task,
            view.elapsed_ms,
            view.messages_sent,
            view.replies_pending
        ));
        if let Some(summary) = &view.summary {
            let first = summary.lines().next().unwrap_or("");
            out.push_str(&format!(" -> {}", first));
        }
        out.push('\n');
    }
    out.trim_end().to_string()
}

pub struct ListAgentsTool;

impl Tool for ListAgentsTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_agents".to_string(),
            description: "List the sub-agents running in this process with their id, task, status and pending messages. Use it to find the id a sub-agent can be addressed with. Read-only."
                .to_string(),
            parameters: crate::tool::object_schema(Vec::<&str>::new(), serde_json::json!({})),
        }
    }

    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        Ok(render_list())
    }

    fn read_only(&self) -> bool {
        true
    }
}

pub struct SendMessageTool;

impl Tool for SendMessageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "send_message".to_string(),
            description: "Send a message to a sub-agent. A running sub-agent takes it at its next step; one that already finished starts a new round with it. Use agent='parent' to send a message back to the agent that dispatched you. The agent id comes from list_agents. Read-only for the filesystem, but it changes what a sub-agent does."
                .to_string(),
            parameters: crate::tool::object_schema(
                vec!["message"],
                serde_json::json!({
                    "agent": {
                        "type": "string",
                        "description": "The id of the sub-agent to message, or 'parent' when you are the sub-agent."
                    },
                    "message": {
                        "type": "string",
                        "description": "The instruction or question to deliver."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("send_message: missing 'message' (the text to deliver)")
            })?;
        let target = args
            .get("agent")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .unwrap_or("");

        // A child talking to its parent: the message goes into the reply
        // queue the parent is waiting on.
        if target.eq_ignore_ascii_case("parent") {
            let Some(child) = current_child() else {
                return Err(anyhow::anyhow!(
                    "send_message: 'parent' is only meaningful when you are a sub-agent; name a sub-agent id from list_agents instead"
                ));
            };
            child.replies.push(message.to_string());
            return Ok(format!(
                "Message delivered to the parent agent ({}).",
                child.parent_task_id
            ));
        }
        if target.is_empty() {
            return Err(anyhow::anyhow!(
                "send_message: missing 'agent' (the sub-agent id from list_agents, or 'parent')"
            ));
        }
        let outcome = crate::subagent_registry::send(target, message)
            .map_err(|e| anyhow::anyhow!("send_message: {e}"))?;
        Ok(match outcome {
            crate::subagent_registry::SendOutcome::Steered => format!(
                "Message delivered to sub-agent {target}; it takes it at its next step."
            ),
            crate::subagent_registry::SendOutcome::Restarted => format!(
                "Sub-agent {target} had already finished; a new round started with your message. Use wait_agent to collect the result."
            ),
        })
    }
}

pub struct WaitAgentTool;

impl Tool for WaitAgentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "wait_agent".to_string(),
            description: "Return the next message or final result from a sub-agent. It waits up to the timeout and answers with a timeout note when nothing arrives in time. The agent id comes from list_agents."
                .to_string(),
            parameters: crate::tool::object_schema(
                vec!["agent"],
                serde_json::json!({
                    "agent": {
                        "type": "string",
                        "description": "The id of the sub-agent to wait for."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "How long to wait, in seconds. 0 or omitted = 30 seconds."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let target = args
            .get("agent")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("wait_agent: missing 'agent' (the sub-agent id from list_agents)")
            })?;
        let secs = args
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .filter(|&n| n > 0)
            .unwrap_or(30);
        let outcome = crate::subagent_registry::wait(target, Duration::from_secs(secs))
            .map_err(|e| anyhow::anyhow!("wait_agent: {e}"))?;
        Ok(match outcome {
            crate::subagent_registry::WaitOutcome::Message(message) => {
                format!("Sub-agent {target} reported:\n{message}")
            }
            crate::subagent_registry::WaitOutcome::Finished(summary) => {
                format!("Sub-agent {target} finished:\n{summary}")
            }
            crate::subagent_registry::WaitOutcome::Timeout => format!(
                "Sub-agent {target} reported nothing within {secs} seconds. It is still running; wait again or send it a message."
            ),
        })
    }
}

pub struct InterruptAgentTool;

impl Tool for InterruptAgentTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "interrupt_agent".to_string(),
            description: "Interrupt a running sub-agent: it is asked to stop and the processes it started are killed. The stop is cooperative, so the sub-agent winds down on its own. The agent id comes from list_agents."
                .to_string(),
            parameters: crate::tool::object_schema(
                vec!["agent"],
                serde_json::json!({
                    "agent": {
                        "type": "string",
                        "description": "The id of the sub-agent to interrupt."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let target = args
            .get("agent")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "interrupt_agent: missing 'agent' (the sub-agent id from list_agents)"
                )
            })?;
        let message = crate::subagent_registry::interrupt(target)
            .map_err(|e| anyhow::anyhow!("interrupt_agent: {e}"))?;
        Ok(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    #[test]
    fn listing_without_any_child_says_so() {
        // Render an EMPTY snapshot: other tests in this process may register
        // children in the shared registry, so the empty case is checked on
        // the formatter directly.
        let out = render_views(Vec::new());
        assert!(out.contains("No sub-agent"), "{out}");
    }

    #[test]
    fn listing_is_read_only() {
        assert!(ListAgentsTool.read_only());
    }

    #[test]
    fn sending_without_a_message_is_refused_with_the_argument_name() {
        let err = SendMessageTool
            .run(serde_json::json!({ "agent": "abc" }))
            .expect_err("must refuse");
        assert!(err.to_string().contains("message"), "{err}");
    }

    #[test]
    fn sending_to_an_unknown_agent_is_refused() {
        let err = SendMessageTool
            .run(serde_json::json!({ "agent": "does-not-exist", "message": "hi" }))
            .expect_err("must refuse");
        assert!(err.to_string().contains("does-not-exist"), "{err}");
    }

    #[test]
    fn waiting_without_an_agent_is_refused_with_the_argument_name() {
        let err = WaitAgentTool.run(serde_json::json!({})).expect_err("must refuse");
        assert!(err.to_string().contains("agent"), "{err}");
    }

    #[test]
    fn interrupting_without_an_agent_is_refused_with_the_argument_name() {
        let err = InterruptAgentTool.run(serde_json::json!({})).expect_err("must refuse");
        assert!(err.to_string().contains("agent"), "{err}");
    }

    #[test]
    fn a_registered_child_shows_up_in_the_list() {
        let _guard = crate::subagent_registry::test_lock();
        let entry = crate::subagent_registry::register(
            "task-visible-1",
            "parent-task",
            "visible child",
            "session-1",
            crate::subagent_registry::new_inbox(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(|message: &str| Ok(message.to_string())),
        );
        let out = ListAgentsTool.run(serde_json::json!({})).expect("must render");
        assert!(out.contains(&entry.id), "{out}");
        assert!(out.contains("visible child"), "{out}");
    }
}