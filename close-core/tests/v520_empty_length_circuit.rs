//! v5.2.0 (P0): finish=length empty-content continuation loop & circuit breaker,
//! and keyword skill routing non-injection in the agent loop.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig, TurnOutcome};
use close_core::config::ReasoningEffort;
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, Role,
    StreamChunk,
};
use close_core::tool::ToolRegistry;
use close_core::turn_outcome::TRUNCATED_ANSWER_NOTE;
use serde_json::json;

fn scratch(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("close520-p0-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn make_agent(
    dir: &std::path::Path,
    provider: impl ModelProvider,
    tune: impl FnOnce(&mut AgentConfig),
) -> Agent {
    let providers = Arc::new(ProviderRegistry::new());
    let pid = provider.id().to_string();
    providers.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.write();
        close_core::tools::register_builtins(&reg);
    }
    close_core::sandbox::set_workspace(dir);
    let mut cfg = AgentConfig {
        provider_id: pid,
        max_steps: 10,
        cwd: dir.to_string_lossy().to_string(),
        trust_mode: true,
        context_window: 32_000,
        journal_enabled: false,
        intercept: close_core::intercept::InterceptMode::Off,
        reasoning: true,
        reasoning_effort: Some(ReasoningEffort::High),
        ..Default::default()
    };
    tune(&mut cfg);
    Agent::new(providers, tools, cfg)
}

struct EmptyLengthThenTool {
    calls: AtomicUsize,
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ModelProvider for EmptyLengthThenTool {
    fn id(&self) -> &str { "empty-len-then-tool" }
    fn model(&self) -> &str { "fake-model" }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        unreachable!("chat_stream_live is overridden")
    }
    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&StreamChunk),
    ) -> anyhow::Result<()> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req);
        match n {
            0 => {
                on_chunk(&StreamChunk::reflection("FIRST_ROUND_REASONING_MARKER: plan solve.py f(x)=x+1"));
                on_chunk(&StreamChunk::finish("length"));
            }
            1 => {
                on_chunk(&StreamChunk::reflection("SECOND_ROUND_REASONING_MARKER: write file directly next"));
                on_chunk(&StreamChunk::finish("length"));
            }
            2 => {
                on_chunk(&StreamChunk::tool(vec![ModelToolCall {
                    id: "w1".into(),
                    name: "write_file".into(),
                    arguments: json!({"path": "solve.py", "content": "def f(x):\n    return x + 1\n"}),
                    signature: None,
                }]));
                on_chunk(&StreamChunk::finish("tool_calls"));
            }
            _ => {
                on_chunk(&StreamChunk::text("Wrote solve.py.\n[DONE]"));
                on_chunk(&StreamChunk::finish("stop"));
            }
        }
        Ok(())
    }
}

#[test]
fn empty_length_truncation_preserves_reasoning_and_recovers_with_tool_write() {
    let dir = scratch("recover");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let provider = EmptyLengthThenTool { calls: AtomicUsize::new(0), seen: seen.clone() };
    let agent = make_agent(&dir, provider, |c| c.max_steps = 8);
    let outcome = agent.run("Write solve.py with f(x) = x + 1").expect("turn runs");

    assert_eq!(outcome.tool_calls, 1, "the model recovered and ran write_file: {outcome:?}");
    let body = std::fs::read_to_string(dir.join("solve.py")).expect("solve.py written");
    assert!(body.contains("return x + 1"), "{body}");

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 4, "2 empty length + 1 tool call + 1 final answer = 4 requests");

    // Request 2 (index 1): prior reasoning is visible in assistant CONTENT, no empty assistant bubble.
    let r2 = &reqs[1].messages;
    assert!(
        r2.iter().any(|m| m.role == Role::Assistant && m.content.contains("FIRST_ROUND_REASONING_MARKER")),
        "prior reasoning trace must reach the next request content: {r2:?}"
    );
    assert!(
        r2.iter().all(|m| m.role != Role::Assistant || !m.content.trim().is_empty() || !m.tool_calls.is_empty()),
        "never push an empty-content, zero-tool-call assistant message"
    );
    let last_user = r2.iter().rev().find(|m| m.role == Role::User).unwrap();
    assert!(last_user.content.contains("immediately call a tool to write the code"), "{}", last_user.content);
    assert!(!last_user.content.contains("Continue EXACTLY"), "{}", last_user.content);

    // Request 3 (index 2): after two consecutive empty length cuts, reasoning effort drops to Low.
    assert_eq!(reqs[0].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(reqs[1].reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(reqs[2].reasoning_effort, Some(ReasoningEffort::Low), "3rd request must downshift reasoning effort");
    assert_eq!(reqs[3].reasoning_effort, Some(ReasoningEffort::High), "effort resets after a productive round");

    let _ = std::fs::remove_dir_all(&dir);
}

struct AlwaysEmptyLength {
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ModelProvider for AlwaysEmptyLength {
    fn id(&self) -> &str { "always-empty-len" }
    fn model(&self) -> &str { "fake-model" }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        unreachable!("chat_stream_live is overridden")
    }
    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&StreamChunk),
    ) -> anyhow::Result<()> {
        let n = self.seen.lock().unwrap().len();
        self.seen.lock().unwrap().push(req);
        on_chunk(&StreamChunk::reflection(format!("long deliberation round {n} without committing to output")));
        on_chunk(&StreamChunk::finish("length"));
        Ok(())
    }
}

#[test]
fn three_consecutive_empty_length_truncations_trip_circuit_breaker() {
    let dir = scratch("breaker");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let agent = make_agent(&dir, AlwaysEmptyLength { seen: seen.clone() }, |c| c.max_steps = 12);
    let outcome = agent.run("Write a large module").expect("turn runs and stops cleanly");

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 3, "circuit breaker must stop after 3 consecutive empty length cuts, got {}", reqs.len());
    assert_eq!(outcome.outcome, TurnOutcome::Truncated, "{outcome:?}");
    assert!(outcome.answer.contains(TRUNCATED_ANSWER_NOTE), "{}", outcome.answer);
    assert!(
        outcome.answer.contains("Three consecutive replies hit the output token limit"),
        "the stop reason must be stated honestly: {}",
        outcome.answer
    );
    for r in reqs.iter() {
        for m in &r.messages {
            assert!(
                m.role != Role::Assistant || !m.content.trim().is_empty() || !m.tool_calls.is_empty(),
                "no empty assistant message may be pushed into history"
            );
        }
    }
    assert!(reqs[1].messages.iter().any(|m| m.content.contains("long deliberation round 0")));
    assert_eq!(reqs[2].reasoning_effort, Some(ReasoningEffort::Low));
    let _ = std::fs::remove_dir_all(&dir);
}

struct TextOnce {
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ModelProvider for TextOnce {
    fn id(&self) -> &str { "text-once" }
    fn model(&self) -> &str { "fake-model" }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        unreachable!("chat_stream_live is overridden")
    }
    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&StreamChunk),
    ) -> anyhow::Result<()> {
        self.seen.lock().unwrap().push(req);
        on_chunk(&StreamChunk::text("42\n[DONE]"));
        on_chunk(&StreamChunk::finish("stop"));
        Ok(())
    }
}

#[test]
fn english_word_prompt_does_not_inject_office_skill_reminder() {
    let dir = scratch("word");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let agent = make_agent(&dir, TextOnce { seen: seen.clone() }, |_| {});
    let prompt = "Solve this word problem: transpose a matrix word by word and explain each word";
    let _ = agent.run(prompt).expect("turn completes");

    let reqs = seen.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let msgs: Vec<&ChatMessage> = reqs[0].messages.iter().collect();
    assert!(msgs.iter().any(|m| m.role == Role::User && m.content == prompt), "user prompt untouched");
    for m in &msgs {
        assert!(
            !m.content.contains("Skill routing")
                && !m.content.contains("A skill matches this task")
                && !m.content.contains("started acting without loading"),
            "no keyword-triggered skill reminder may be injected: {}",
            m.content
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
