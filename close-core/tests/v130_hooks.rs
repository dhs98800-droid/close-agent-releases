//! v1.3.0: hooks really gate and annotate tool calls inside the loop.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;

struct Worker {
    calls: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
    tool: &'static str,
    args: serde_json::Value,
}

impl ModelProvider for Worker {
    fn id(&self) -> &str {
        "worker-hooks"
    }
    fn model(&self) -> &str {
        "worker-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req.messages.clone());
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call-1".into(),
                    name: self.tool.into(),
                    arguments: self.args.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("done"))
        }
    }
}

fn run_with_hooks(tool: &'static str, args: serde_json::Value, hooks_json: &str) -> (Vec<ChatMessage>, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    let close = ws.join(".close");
    std::fs::create_dir_all(&close).unwrap();
    std::fs::write(close.join("hooks.json"), hooks_json).unwrap();

    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(Worker {
        calls: Arc::new(AtomicUsize::new(0)),
        seen: seen.clone(),
        tool,
        args,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    register_builtins(&tools.read());

    let cfg = AgentConfig {
        max_steps: 3,
        provider_id: "worker-hooks".into(),
        cwd: ws.to_string_lossy().to_string(),
        task_id: "t".into(),
        session_id: "s".into(),
        journal_enabled: false,
        intercept: close_core::intercept::InterceptMode::Off,
        judge_enabled: false,
        ..Default::default()
    };
    let agent = Agent::new(providers, tools, cfg);
    agent.run("do it").unwrap();
    let seen = seen.lock().unwrap().clone();
    // keep the temp dir alive for assertions that need the file
    std::mem::forget(dir);
    (seen[1].clone(), ws)
}

fn tool_text(msgs: &[ChatMessage]) -> String {
    msgs.iter()
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(unix)]
#[test]
fn a_pre_tool_hook_can_veto_a_write() {
    let (second, ws) = run_with_hooks(
        "write_file",
        serde_json::json!({"path": "blocked.txt", "content": "x"}),
        r#"{"hooks":[{"event":"pre_tool_use","matcher":"write_file","command":"echo no writes here >&2; exit 2"}]}"#,
    );
    let text = tool_text(&second);
    assert!(text.contains("[blocked by pre_tool_use hook]"), "got: {text}");
    assert!(text.contains("no writes here"), "the hook's reason must reach the model: {text}");
    assert!(
        !ws.join("blocked.txt").exists(),
        "the vetoed write must not have happened"
    );
    std::fs::remove_dir_all(&ws).ok();
}

#[test]
fn a_post_tool_hook_can_annotate_the_result() {
    // v1.x tool-surface convergence: `calc` is a hidden built-in now (a pure
    // arithmetic helper is not worth a surface slot next to `run_shell`), so
    // the fixture uses an exposed tool. What this test pins is the HOOK, not
    // which tool ran: a post_tool_use hook must append its stdout to the real
    // result, and the real result must survive.
    let (second, ws) = run_with_hooks(
        "run_shell",
        serde_json::json!({"command": "echo 2"}),
        r#"{"hooks":[{"event":"post_tool_use","matcher":"run_shell","command":"echo lint-ok"}]}"#,
    );
    let text = tool_text(&second);
    assert!(text.contains("[hook output]"), "got: {text}");
    assert!(text.contains("lint-ok"), "the hook's stdout must be appended: {text}");
    assert!(text.contains("2"), "the real tool result must still be there");
    std::fs::remove_dir_all(&ws).ok();
}
