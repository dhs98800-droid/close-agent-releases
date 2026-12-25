//! v3.1.2 — compaction-engine wiring through the real Agent loop:
//! tool-result pruner, per-model pressure policy, overflow retry ceiling and
//! image offload repair.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{Agent, AgentConfig};
use close_core::compaction_engine::CompactionEngine;
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    VisionContent,
};
use close_core::tool::{object_schema, FnTool, ToolRegistry, ToolSpec};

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
        "deepseek-test"
    }
    fn model(&self) -> &str {
        "deepseek-test-model"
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

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "close_v312_compaction_engine_{}_{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn text_reply(s: &str) -> Step {
    Step::Ok(ChatResponse {
        content: s.to_string(),
        tool_calls: Vec::new(),
        usage: None,
        stop_reason: None,
    })
}

fn tool_call_reply(name: &str, args: serde_json::Value) -> Step {
    Step::Ok(ChatResponse {
        content: String::new(),
        tool_calls: vec![ModelToolCall {
            id: "call-1".into(),
            name: name.into(),
            arguments: args,
            signature: None,
        }],
        usage: None,
        stop_reason: None,
    })
}

struct Harness {
    agent: Agent,
    seen: Arc<Mutex<Vec<(Vec<ChatMessage>, Vec<VisionContent>)>>>,
    events: Arc<Mutex<Vec<String>>>,
}

fn build(
    tag: &str,
    script: Vec<Step>,
    window: usize,
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
    engine: Option<Arc<CompactionEngine>>,
) -> Harness {
    let dir = scratch(tag);
    let calls = Arc::new(Mutex::new(0usize));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptProvider {
        calls,
        seen: seen.clone(),
        script,
    });
    let cfg = AgentConfig {
        provider_id: "deepseek-test".into(),
        session_id: format!("v312-engine-{tag}"),
        task_id: format!("v312-engine-task-{tag}"),
        cwd: dir.to_string_lossy().to_string(),
        system_prompt: "SYS".into(),
        context_window: window,
        max_steps: 8,
        intercept: close_core::intercept::InterceptMode::Off,
        trust_mode: true,
        journal_enabled: false,
        loop_state_dir: Some(dir.join("loop_state").to_string_lossy().to_string()),
        ..Default::default()
    };
    let mut agent = Agent::new(providers, tools, cfg);
    if let Some(engine) = engine {
        agent = agent.with_compaction_engine(engine);
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    let agent = agent.with_event_sink(move |e: &str| {
        ev.lock().unwrap().push(e.to_string());
    });
    Harness { agent, seen, events }
}

fn registry_with_huge_tool() -> Arc<parking_lot::RwLock<ToolRegistry>> {
    let reg = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let r = reg.read();
        r.register(FnTool::new(
            ToolSpec {
                name: "huge_tool".into(),
                description: "returns a large deterministic output".into(),
                parameters: object_schema(Vec::<&str>::new(), json!({})),
            },
            move |_args| Ok("Q".repeat(10_000)),
        ));
    }
    reg
}

#[test]
fn tool_result_pruner_rewrites_huge_tool_result_before_compaction_in_agent() {
    let tools = registry_with_huge_tool();
    let engine = Arc::new(
        CompactionEngine::from_json(&json!({
            "thresholdRatio": 0.2,
            "headroomTokens": 0,
            "retainRatio": 0.1
        }))
        .unwrap(),
    );
    let h = build(
        "prune",
        vec![
            tool_call_reply("huge_tool", json!({})),
            text_reply("done\n[DONE]"),
        ],
        2000,
        tools,
        Some(engine),
    );
    let messages = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("please call huge_tool"),
    ];
    let out = h.agent.run_from(messages, None).expect("turn finishes");
    assert!(out.answer.contains("done"), "answer: {}", out.answer);
    let seen = h.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "tool call step + final step");
    let tool_msg = seen[1]
        .0
        .iter()
        .rev()
        .find(|m| m.role == close_core::provider::Role::Tool)
        .expect("tool result on the second request");
    assert!(
        tool_msg.content.contains("[... tool result middle pruned ...]"),
        "engine pruner must rewrite the huge tool result before compaction: {} chars",
        tool_msg.content.len()
    );
    assert!(
        tool_msg.content.len() < 6000,
        "pruned result must be bounded, got {}",
        tool_msg.content.len()
    );
    assert!(
        tool_msg.content.starts_with(&"Q".repeat(4096)),
        "head chunk must survive verbatim"
    );
    assert!(
        tool_msg.content.ends_with(&"Q".repeat(1024)),
        "tail chunk must survive verbatim"
    );
}

#[test]
fn per_model_policy_overrides_legacy_ladder_in_agent_loop() {
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let target_used_min = 1700usize; // legacy 85% of 2000
    let policy_used_max = 1960usize; // policy 98% of 2000
    let mut chosen = String::new();
    for n in (1000..9000).step_by(50) {
        let candidate = "x".repeat(n);
        let msgs = vec![ChatMessage::system("SYS"), ChatMessage::user(candidate.clone())];
        let raw = close_core::agent::context_used_tokens(&msgs);
        let cons = close_core::agent::context_used_tokens_conservative(&msgs);
        if raw < 2000 && cons >= target_used_min && cons < policy_used_max {
            chosen = candidate;
            break;
        }
    }
    assert!(!chosen.is_empty(), "could not find a message in the policy band");

    // Legacy thresholds (policy not configured): 85% compact line fires.
    let legacy = build("policy-legacy", vec![text_reply("ok\n[DONE]")], 2000, tools.clone(), None);
    let msgs = vec![ChatMessage::system("SYS"), ChatMessage::user(chosen.clone())];
    let _ = legacy.agent.run_from(msgs.clone(), None).expect("legacy run");
    let legacy_events = legacy.events.lock().unwrap();
    assert!(
        legacy_events.iter().any(|e| e.contains("context_compacted")),
        "legacy 85% ladder must compact at this size: {:?}",
        *legacy_events
    );

    // Configured per-model 98% threshold: same size stays below the compact line.
    let engine = Arc::new(
        CompactionEngine::from_json(&json!({
            "thresholdRatio": 0.98,
            "headroomTokens": 0,
            "retainRatio": 0.1,
            "modelPolicies": [
                {"provider": "deepseek-test", "model": "deepseek-test-model", "thresholdRatio": 0.98}
            ]
        }))
        .unwrap(),
    );
    let policy = build("policy-override", vec![text_reply("ok\n[DONE]")], 2000, tools, Some(engine));
    let out = policy.agent.run_from(msgs, None).expect("policy run");
    let policy_events = policy.events.lock().unwrap();
    assert!(
        !policy_events.iter().any(|e| e.contains("context_compacted")),
        "per-model 98% policy must suppress the 85% compaction: {:?}",
        *policy_events
    );
    assert_eq!(out.steps, 1);
    assert_eq!(policy.seen.lock().unwrap().len(), 1);
}

#[test]
fn overflow_retry_honours_configured_ceiling() {
    // maxOverflowRetries = 2 allows two retries, then the third request succeeds.
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let engine = Arc::new(
        CompactionEngine::from_json(&json!({"maxOverflowRetries": 2})).unwrap(),
    );
    let h = build(
        "overflow-two",
        vec![
            Step::Err("context_length_exceeded: reduce the length of the messages".into()),
            Step::Err("context_length_exceeded: still too long".into()),
            text_reply("recovered\n[DONE]"),
        ],
        0,
        tools.clone(),
        Some(engine),
    );
    let msgs = vec![ChatMessage::system("SYS"), ChatMessage::user("hello")];
    let out = h.agent.run_from(msgs, None).expect("recovers after two retries");
    assert!(out.answer.contains("recovered"));
    assert_eq!(h.seen.lock().unwrap().len(), 3);

    // maxOverflowRetries = 0 disables recovery entirely.
    let engine0 = Arc::new(CompactionEngine::from_json(&json!({"maxOverflowRetries": 0})).unwrap());
    let h0 = build(
        "overflow-zero",
        vec![
            Step::Err("context_length_exceeded: reduce the length of the messages".into()),
            text_reply("should not be reached"),
        ],
        0,
        tools,
        Some(engine0),
    );
    let msgs = vec![ChatMessage::system("SYS"), ChatMessage::user("hello")];
    assert!(h0.agent.run_from(msgs, None).is_err());
    assert_eq!(h0.seen.lock().unwrap().len(), 1);
}

#[test]
fn image_offload_required_error_marks_oldest_vision_and_retries() {
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let h = build(
        "image-offload",
        vec![
            Step::Err("IMAGE_OFFLOAD_REQUIRED offload_images=1".into()),
            text_reply("seen\n[DONE]"),
        ],
        0,
        tools,
        None,
    );
    let msgs = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("what is in this image?"),
    ];
    let out = h
        .agent
        .run_from(msgs, Some(VisionContent::new("image/png", "aGVsbG8=")))
        .expect("turn recovers");
    assert!(out.answer.contains("seen"));
    let seen = h.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(!seen[0].1[0].offloaded, "first request sends the image bytes");
    assert!(seen[1].1[0].offloaded, "retry marks the oldest occurrence offloaded; flags={:?}", seen.iter().map(|(_, v)| v.iter().map(|i| i.offloaded).collect::<Vec<_>>()).collect::<Vec<_>>());
}

#[test]
fn explicit_policy_engine_from_config_enables_pruner_and_policy_flag() {
    let engine = CompactionEngine::from_json(&json!({
        "thresholdRatio": 0.8,
        "headroomTokens": 1000,
        "retainRatio": 0.16,
        "toolResultPruner": null
    }));
    // Unknown keys are rejected (toolResultPruner is not part of the reference config shape).
    assert!(engine.is_err());
    let engine = CompactionEngine::from_json(&json!({"thresholdRatio": 0.8})).unwrap();
    assert!(engine.policy_configured());
    assert!(engine.prune_config().is_some());
}
