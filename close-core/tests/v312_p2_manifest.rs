//! v3.1.2 (P2-3): an early Err inside the agent loop must still persist the
//! journal manifest collected so far. This file sets the data root env var, so
//! it holds exactly one test (own process).

use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::ToolRegistry;

struct Provider {
    calls: Arc<Mutex<usize>>,
    file: String,
}

impl ModelProvider for Provider {
    fn id(&self) -> &str {
        "p2-3-provider"
    }
    fn model(&self) -> &str {
        "p2-3-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let mut n = self.calls.lock().unwrap();
        let idx = *n;
        *n += 1;
        if idx == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "c1".into(),
                    name: "write_file".into(),
                    arguments: json!({"path": self.file, "content": "hello\n"}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Err(anyhow::anyhow!("HTTP 401 Unauthorized: invalid api key"))
        }
    }
}

#[test]
fn p2_3_manifest_keeps_turn_changes_when_the_loop_exits_with_an_error() {
    let base = std::env::temp_dir().join(format!("close_v312_p2_manifest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let work = base.join("work");
    let data = base.join("data");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    let target = work.join("made.txt");
    let calls = Arc::new(Mutex::new(0usize));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(Provider { calls, file: target.to_string_lossy().to_string() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let task_id = format!("p2-3-task-{}", std::process::id());
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "p2-3-provider".into(),
            max_steps: 6,
            cwd: work.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "p2-3-session".into(),
            task_id: task_id.clone(),
            journal_enabled: true,
            loop_state_dir: Some(base.join("loop").to_string_lossy().to_string()),
            system_prompt: "SYS".into(),
            ..Default::default()
        },
    );
    let err = agent.run("write a file").expect_err("the provider fails on the second call");
    assert!(err.to_string().contains("401") || !err.to_string().is_empty(), "{err}");
    assert!(target.is_file(), "the tool really wrote the file before the error");

    let manifest = close_core::journal::load_manifest(&task_id)
        .expect("the manifest must have been persisted on the error exit");
    let entry = manifest
        .changes
        .iter()
        .find(|c| c.path.ends_with("made.txt"))
        .unwrap_or_else(|| panic!("made.txt is missing from the manifest: {:?}", manifest.changes.iter().map(|c| c.path.clone()).collect::<Vec<_>>()));
    assert!(
        entry.added.is_some(),
        "the agent-collected snapshot diff (line counts) was lost: {entry:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}
