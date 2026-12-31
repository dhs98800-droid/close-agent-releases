use super::*;

use crate::config::{Config, ModelConfig, ModelProfile, ReasoningEffort, ReasoningMode};
use crate::provider::{ChatResponse, ModelProvider, ProviderRegistry, Role};
use crate::tool::{FnTool, Tool, ToolSpec};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct SeenRequest {
    model: String,
    messages: Vec<ChatMessage>,
    reasoning: bool,
    reasoning_effort: Option<ReasoningEffort>,
    max_tokens: Option<u32>,
    temperature: Option<f64>,
}

/// Records every request and, on its first call, asks for one tool when
/// `tool_on_first` is set. The reply names the provider so a later turn can
/// prove which model wrote what.
struct SwitchProvider {
    id: &'static str,
    model: &'static str,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
    tool_on_first: bool,
    calls: AtomicUsize,
}

impl SwitchProvider {
    fn new(
        id: &'static str,
        model: &'static str,
        seen: Arc<Mutex<Vec<SeenRequest>>>,
        tool_on_first: bool,
    ) -> Self {
        Self {
            id,
            model,
            seen,
            tool_on_first,
            calls: AtomicUsize::new(0),
        }
    }
}

impl ModelProvider for SwitchProvider {
    fn id(&self) -> &str {
        self.id
    }
    fn model(&self) -> &str {
        self.model
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(SeenRequest {
            model: req.model.clone(),
            messages: req.messages.clone(),
            reasoning: req.reasoning,
            reasoning_effort: req.reasoning_effort,
            max_tokens: req.max_tokens,
            temperature: req.temperature,
        });
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.tool_on_first && call == 0 {
            return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![crate::provider::ModelToolCall {
                    id: "call-a-1".into(),
                    name: "lookup_note".into(),
                    arguments: serde_json::json!({}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            });
        }
        Ok(ChatResponse::text(format!(
            "answer from {}\n[DONE]",
            self.id
        )))
    }
}

fn switch_config() -> Config {
    let mut cfg = Config::default();
    cfg.model = Some(ModelConfig {
        temperature: 0.25,
        max_tokens: 4096,
        max_steps: Some(8),
        active_profile: None,
        ..Default::default()
    });
    cfg.profiles = vec![
        ModelProfile {
            name: "model-a".into(),
            vendor: "custom".into(),
            base_url: "https://alpha.example.test/v1".into(),
            api_key: "key-a".into(),
            model: "alpha-model".into(),
            reasoning: ReasoningMode::On,
            effort: ReasoningEffort::Low,
            context_window: 111_111,
            wire_api: "openai".into(),
            vision: true,
            ..Default::default()
        },
        ModelProfile {
            name: "model-b".into(),
            vendor: "custom".into(),
            base_url: "https://beta.example.test/v1".into(),
            api_key: "key-b".into(),
            model: "beta-model".into(),
            reasoning: ReasoningMode::Off,
            effort: ReasoningEffort::Max,
            context_window: 222_222,
            wire_api: "anthropic".into(),
            audio: true,
            ..Default::default()
        },
    ];
    cfg
}

fn tool_registry() -> Arc<RwLock<ToolRegistry>> {
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "lookup_note".into(),
            description: "Return a note".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("tool-output-A".to_string()),
    ));
    tools
}

/// Switching models inside one session keeps the complete transcript: earlier
/// user turns, the assistant tool-call step, the tool result and earlier
/// assistant answers all reach the new model. Switching back works the same
/// way, so history is owned by the session, never by the profile.
#[test]
fn switching_model_keeps_complete_transcript_with_tool_results() {
    let cfg = switch_config();
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SwitchProvider::new(
        "model-a",
        "alpha-model",
        seen_a.clone(),
        true,
    ));
    providers.register(SwitchProvider::new(
        "model-b",
        "beta-model",
        seen_b.clone(),
        false,
    ));

    let mut ac = AgentConfig::default();
    ac.apply_config_for_provider(&cfg, "model-a");
    ac.provider_id = "model-a".into();
    let mut agent = Agent::new(providers, tool_registry(), ac);

    let history = vec![
        ChatMessage::system("system contract"),
        ChatMessage::user("first question"),
    ];
    let out_a = agent.run_continued(history, "use the tool").unwrap();
    assert_eq!(out_a.answer.trim(), "answer from model-a");
    assert!(
        out_a.transcript.iter().any(|m| m.role == Role::Tool && m.content.starts_with("tool-output-A")),
        "the turn transcript must carry the tool result: {:?}",
        out_a.transcript.iter().map(|m| (m.role.clone(), m.content.clone())).collect::<Vec<_>>()
    );
    assert!(
        out_a.transcript
            .iter()
            .any(|m| m.role == Role::Assistant && !m.tool_calls.is_empty() && m.tool_calls[0].name == "lookup_note"),
        "the assistant tool-call step must be replayed on the next request"
    );
    let last_a_msg = out_a.transcript.last().expect("final assistant message");
    assert_eq!(last_a_msg.content, "answer from model-a");
    assert!(
        !last_a_msg.content.contains("[DONE]"),
        "the completion control marker is stripped from the stored transcript"
    );

    // Switch live to model-b: no history is discarded.
    agent.apply_provider_config(&cfg, "model-b");
    let out_b = agent.run_continued(out_a.transcript.clone(), "second question").unwrap();
    assert_eq!(out_b.answer.trim(), "answer from model-b");
    let b_reqs = seen_b.lock().unwrap();
    let b_first = b_reqs.first().expect("model-b must be called");
    let has = |role: Role, text: &str| {
        b_first
            .messages
            .iter()
            .any(|m| m.role == role && m.content.contains(text))
    };
    assert!(has(Role::System, "system contract"), "system prompt survives the switch");
    assert!(has(Role::User, "first question"), "first user turn survives the switch");
    assert!(has(Role::User, "use the tool"), "second user turn survives the switch");
    assert!(has(Role::Assistant, "answer from model-a"), "model-a's answer survives the switch");
    assert!(
        b_first
            .messages
            .iter()
            .any(|m| m.role == Role::Tool && m.content.starts_with("tool-output-A")),
        "model-b's request must include model-a's tool result"
    );
    assert!(
        b_first.messages.iter().any(|m| m.role == Role::Assistant
            && !m.tool_calls.is_empty()
            && m.tool_calls[0].name == "lookup_note"),
        "model-b's request must include model-a's assistant tool call"
    );
    assert!(has(Role::User, "second question"), "the new turn is appended");
    assert_eq!(b_first.model, "beta-model", "the request uses model-b's model id");
    assert!(!b_first.reasoning, "model-b's reasoning flag is applied");
    assert_eq!(b_first.reasoning_effort, Some(ReasoningEffort::Max));
    drop(b_reqs);

    // Switch back to model-a: history is symmetric and still complete.
    agent.apply_provider_config(&cfg, "model-a");
    let out_c = agent.run_continued(out_b.transcript.clone(), "third question").unwrap();
    assert_eq!(out_c.answer.trim(), "answer from model-a");
    let a_reqs = seen_a.lock().unwrap();
    let a_last = a_reqs.last().expect("model-a must be called again");
    assert!(a_last.messages.iter().any(|m| m.role == Role::Assistant && m.content.contains("answer from model-b")));
    assert!(a_last.messages.iter().any(|m| m.role == Role::Tool && m.content.starts_with("tool-output-A")));
    assert!(a_last.messages.iter().any(|m| m.role == Role::User && m.content == "first question"));
    assert!(a_last.messages.iter().any(|m| m.role == Role::User && m.content == "third question"));
    assert_eq!(a_last.model, "alpha-model");
    assert!(a_last.reasoning, "model-a's reasoning flag is applied");
    assert_eq!(a_last.reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(a_last.max_tokens, Some(4096));
    assert_eq!(a_last.temperature, Some(0.25));
}

/// Model parameters are isolated per selection: switching refreshes every one
/// of them and never leaves the previous profile's window, wire, reasoning or
/// media flags behind.
#[test]
fn provider_selection_refreshes_every_model_parameter_without_bleed() {
    let cfg = switch_config();
    let mut ac = AgentConfig::default();
    ac.apply_config_for_provider(&cfg, "model-a");
    assert_eq!(ac.wire_api, "openai");
    assert_eq!(ac.context_window, 111_111);
    assert_eq!(
        ac.context_thresholds,
        crate::capability::thresholds_for_window(111_111, cfg.tools.context_thresholds())
    );
    assert!(ac.reasoning);
    assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::Low));
    assert!(ac.vision_enabled && !ac.video_enabled && !ac.audio_enabled);
    assert_eq!(ac.temperature, Some(0.25));
    assert_eq!(ac.max_tokens, Some(4096));
    assert_eq!(ac.max_steps, 8);

    ac.apply_config_for_provider(&cfg, "model-b");
    assert_eq!(ac.wire_api, "anthropic");
    assert_eq!(ac.context_window, 222_222);
    assert_eq!(
        ac.context_thresholds,
        crate::capability::thresholds_for_window(222_222, cfg.tools.context_thresholds())
    );
    assert!(!ac.reasoning);
    assert_eq!(ac.reasoning_effort, Some(ReasoningEffort::Max));
    assert!(!ac.vision_enabled && !ac.video_enabled && ac.audio_enabled);
    assert_eq!(ac.temperature, Some(0.25));
    assert_eq!(ac.max_tokens, Some(4096));
}

/// A profile with no explicit window resolves from its own model, never from
/// the legacy `[model].context_window` slot another profile mirrored there.
#[test]
fn unset_profile_window_does_not_inherit_legacy_slot() {
    let mut cfg = switch_config();
    cfg.model.as_mut().unwrap().context_window = Some(999_999);
    cfg.profiles.push(ModelProfile {
        name: "model-c".into(),
        model: "unknown-model-xyz".into(),
        context_window: 0,
        ..Default::default()
    });
    let view = cfg.for_provider("model-c");
    assert_eq!(view.context_window(), 32_768);
    let mut ac = AgentConfig::default();
    ac.apply_config_for_provider(&cfg, "model-c");
    assert_eq!(ac.context_window, 32_768);
}
