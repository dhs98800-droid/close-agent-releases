//! v3.2 new-API red probe: concurrency declarations + retry policy + inbox +
//! lifecycle waterfall. This file only compiles on the new tree; on the
//! baseline archive it fails with unresolved imports, which is the recorded
//! red evidence that these seams did not exist before.

use std::sync::Arc;
use close_core::inbox::{AgentInbox, InboxTarget};
use close_core::llm_retry::{FailureCode, LlmFailure, RetryPolicy};
use close_core::loop_log::{LoopLogSink, MemoryLoopLog};
use close_core::loop_state::{LoopExtension, LoopExtensions};
use close_core::tool::{FnTool, Tool, ToolArgs, ToolRegistry, ToolSpec};
use close_core::tool_scheduler::ConcurrencyClass;
use serde_json::json;

struct SafeTool;
impl Tool for SafeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: "custom_safe".into(), description: "x".into(), parameters: json!({}) }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<String> { Ok("ok".into()) }
    fn concurrency_class(&self, _args: &ToolArgs) -> ConcurrencyClass { ConcurrencyClass::Parallel }
}

#[test]
fn new_loop_seams_are_callable() {
    let log: Arc<dyn LoopLogSink> = Arc::new(MemoryLoopLog::new());
    let inbox = AgentInbox::new(log);
    inbox.followup("next");
    inbox.steer("now");
    inbox.inject("context");
    assert_eq!(inbox.claim(InboxTarget::NextTurn, 1).len(), 3);
    let mut reg = ToolRegistry::new();
    reg.register(SafeTool);
    reg.register(FnTool::new(
        ToolSpec { name: "read_file".into(), description: "r".into(), parameters: json!({}) },
        |_| Ok(String::new()),
    ));
    assert_eq!(reg.concurrency_class("custom_safe", &json!({})), ConcurrencyClass::Parallel);
    assert_eq!(reg.concurrency_class("write_file", &json!({})), ConcurrencyClass::Exclusive);
    let policy = RetryPolicy::normal(3).with_delays(10, 100, 0.0);
    assert!(policy.accepts(FailureCode::Server));
    assert!(!policy.accepts(FailureCode::Auth));
    let f = LlmFailure::from_message("HTTP 503 unavailable");
    assert_eq!(f.code, FailureCode::Server);
    let exts = LoopExtensions::new();
    assert_eq!(exts.len(), 0);
    let _ = std::mem::size_of::<Arc<dyn LoopExtension>>();
}
