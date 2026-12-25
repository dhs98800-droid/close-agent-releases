//! v3.1.2 (P2 batch) — agent-loop regression tests (P2-2, P2-4, P2-6).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    VisionContent,
};
use close_core::tool::ToolRegistry;

enum Step {
    Ok(ChatResponse),
    Err(String),
}

struct ScriptProvider {
    calls: Arc<Mutex<usize>>,
    seen: Arc<Mutex<Vec<(Vec<ChatMessage>, Vec<VisionContent>)>>>,
    script: Vec<Step>,
}

impl ModelProvider for ScriptProvider {
    fn id(&self) -> &str {
        "p2-script"
    }
    fn model(&self) -> &str {
        "p2-script-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen
            .lock()
            .unwrap()
            .push((req.messages.clone(), req.vision.clone()));
        let mut n = self.calls.lock().unwrap();
        let idx = (*n).min(self.script.len() - 1);
        *n += 1;
        match &self.script[idx] {
            Step::Ok(r) => Ok(r.clone()),
            Step::Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}

fn scripted(script: Vec<Step>, dir: &PathBuf) -> (Agent, Arc<Mutex<Vec<(Vec<ChatMessage>, Vec<VisionContent>)>>>) {
    scripted_with_window(script, dir, 0)
}

fn scripted_with_window(
    script: Vec<Step>,
    dir: &PathBuf,
    context_window: usize,
) -> (Agent, Arc<Mutex<Vec<(Vec<ChatMessage>, Vec<VisionContent>)>>>) {
    let calls = Arc::new(Mutex::new(0usize));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptProvider {
        calls,
        seen: seen.clone(),
        script,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "p2-script".into(),
            max_steps: 16,
            cwd: dir.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "p2-session".into(),
            task_id: "p2-task".into(),
            journal_enabled: false,
            loop_state_dir: Some(dir.join("loop_state").to_string_lossy().to_string()),
            system_prompt: "SYS".into(),
            context_window,
            ..Default::default()
        },
    );
    (agent, seen)
}

fn text_reply(s: &str) -> Step {
    Step::Ok(ChatResponse {
        content: s.to_string(),
        tool_calls: Vec::new(),
        usage: None,
        stop_reason: None,
    })
}

fn write_call(id: &str, path: &PathBuf) -> Step {
    Step::Ok(ChatResponse {
        content: String::new(),
        tool_calls: vec![ModelToolCall {
            id: id.to_string(),
            name: "write_file".into(),
            arguments: json!({"path": path.to_string_lossy(), "content": "same content\n"}),
            signature: None,
        }],
        usage: None,
        stop_reason: None,
    })
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_v312_p2_agent_{}_{}", std::process::id(), tag));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ── P2-2: doom-loop second rejection only broke the for(call) loop ─────────
#[test]
fn p2_2_second_doom_loop_rejection_closes_the_turn_as_a_guard_stop() {
    let dir = scratch("doom");
    let target = dir.join("a.txt");
    let mut script: Vec<Step> = Vec::new();
    for i in 0..16 {
        script.push(write_call(&format!("c{i}"), &target));
    }
    let (agent, _seen) = scripted(script, &dir);
    let out = agent.run("write the same file").expect("run finishes");
    assert_eq!(
        out.ended_by, "guard",
        "the second doom-loop rejection must close the turn, got steps={} ended_by={}",
        out.steps, out.ended_by
    );
    assert!(
        out.answer.contains("doom loop"),
        "the stop must be visible in the answer: {:?}",
        out.answer
    );
    assert!(out.steps < 16, "the turn must not grind to max_steps: steps={}", out.steps);
}

// ── P2-6: ContextOverflow retry lost pending_vision ────────────────────────
#[test]
fn p2_6_vision_survives_the_context_overflow_retry() {
    let dir = scratch("vision");
    let script = vec![
        Step::Err("context_length_exceeded: reduce the length of the messages".into()),
        text_reply("looked at it [DONE]"),
    ];
    let (agent, seen) = scripted(script, &dir);
    let vision = VisionContent {
        mime: "image/png".into(),
        base64: "aGVsbG8=".into(),
        offloaded: false,
    };
    let messages = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("what is in this image?".to_string()),
    ];
    let _ = agent.run_from(messages, Some(vision));
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "the retry must issue a second request, saw {}", seen.len());
    assert_eq!(seen[0].1.len(), 1, "the first request carried the image");
    assert_eq!(
        seen[1].1.len(),
        1,
        "the compacted retry lost the image (vision={} on request 2)",
        seen[1].1.len()
    );
}
