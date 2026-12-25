//! v3.0.6 — the loop ledger, driven through the real agent loop.
//!
//! These tests use the real builtin tools (read_file / grep_files / write_file)
//! and a scripted provider, so what they prove is the WIRING: which calls are
//! counted, what the model is told, and that the count is still there after a
//! real compaction round rebuilt the transcript.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{compact_messages, Agent, AgentConfig, CompactLevel};
use close_core::loop_guard::LoopGuard;
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, Role,
};
use close_core::tool::ToolRegistry;

/// Plays one scripted response per model call and records every request it saw.
struct RecordingProvider {
    calls: Arc<Mutex<usize>>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
    script: Vec<ChatResponse>,
}

impl ModelProvider for RecordingProvider {
    fn id(&self) -> &str {
        "recording"
    }
    fn model(&self) -> &str {
        "recording-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let mut n = self.calls.lock().unwrap();
        let idx = (*n).min(self.script.len() - 1);
        *n += 1;
        Ok(self.script[idx].clone())
    }
}

fn tool_call(id: &str, name: &str, args: serde_json::Value) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ModelToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args,
            signature: None,
        }],
        usage: None,
        stop_reason: None,
    }
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_loop_it_{}_{}", std::process::id(), tag));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(script: Vec<ChatResponse>, dir: &Path) -> (close_core::agent::AgentOutcome, Vec<Vec<ChatMessage>>, PathBuf) {
    let calls = Arc::new(Mutex::new(0usize));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(RecordingProvider {
        calls: calls.clone(),
        seen: seen.clone(),
        script,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let state_dir = dir.join("state");
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "recording".into(),
            max_steps: 16,
            cwd: dir.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "it-session".into(),
            task_id: "it-task".into(),
            journal_enabled: false,
            loop_state_dir: Some(state_dir.to_string_lossy().to_string()),
            ..Default::default()
        },
    );
    let outcome = agent.run("inspect the fixture").expect("the turn must run");
    let seen = seen.lock().unwrap().clone();
    (outcome, seen, state_dir)
}

fn any_request_contains(seen: &[Vec<ChatMessage>], needle: &str) -> bool {
    seen.iter().any(|msgs| msgs.iter().any(|m| m.content.contains(needle)))
}

#[test]
fn a_read_loop_is_named_with_its_count_and_the_turn_keeps_going() {
    let dir = scratch("read");
    let target = dir.join("a.rs");
    std::fs::write(&target, "fn answer() -> u32 { 42 }
").unwrap();
    let args = json!({ "path": target.to_string_lossy() });
    let mut script: Vec<ChatResponse> = (0..4)
        .map(|i| tool_call(&format!("r{i}"), "read_file", args.clone()))
        .collect();
    script.push(ChatResponse::text("done\n[DONE]"));

    let (outcome, seen, state) = run(script, &dir);

    // 3.0.5 stopped this turn at the 4th call through the convergence guard and
    // never told the model what it was repeating. Every scripted read must run.
    assert_eq!(outcome.tool_calls, 4, "the turn must not be cut short at the loop");
    let notice = seen
        .iter()
        .flat_map(|m| m.iter())
        .find(|m| m.role == Role::User && m.content.contains("[loop]"))
        .map(|m| m.content.clone())
        .expect("the model must be told, not silently retried");
    assert!(notice.contains("4 times"), "the notice must count the road: {notice}");
    assert!(notice.contains("Already tried"), "the notice must list what was tried: {notice}");
    assert!(
        notice.contains("grep_files"),
        "the notice must offer an untried approach: {notice}"
    );

    let file = state.join("loop-it-session.jsonl");
    let text = std::fs::read_to_string(&file).expect("session state must exist");
    assert!(text.contains("\"kind\":\"loop\""), "a readable loop line must be recorded: {text}");
    assert!(text.contains("returned the same observation 4 times"), "{text}");
}

#[test]
fn a_changed_file_can_be_read_again_without_a_loop_record() {
    let dir = scratch("productive");
    let target = dir.join("a.rs");
    std::fs::write(&target, "v1\n").unwrap();
    let path = target.to_string_lossy().to_string();
    let read = json!({ "path": path });

    // read, edit, read, edit, read, edit, read: the observation changes every
    // time, which DeLoop calls a productive repeat, not a loop.
    let mut script = Vec::new();
    for (i, body) in ["v1", "v2", "v3", "v4"].iter().enumerate() {
        script.push(tool_call(&format!("r{i}"), "read_file", read.clone()));
        if *body != "v4" {
            script.push(tool_call(
                &format!("w{i}"),
                "write_file",
                json!({ "path": path, "content": body }),
            ));
        }
    }
    script.push(ChatResponse::text("done\n[DONE]"));

    let (_outcome, seen, state) = run(script, &dir);
    assert!(
        !any_request_contains(&seen, "[loop]"),
        "a re-read after an edit is productive: {seen:#?}"
    );
    let text = std::fs::read_to_string(state.join("loop-it-session.jsonl")).expect("state exists");
    assert!(!text.contains("\"kind\":\"loop\""), "no loop line expected: {text}");
}

#[test]
fn three_confirmation_reads_are_not_a_loop() {
    let dir = scratch("confirm");
    let target = dir.join("a.rs");
    std::fs::write(&target, "fn answer() -> u32 { 42 }
").unwrap();
    let args = json!({ "path": target.to_string_lossy() });
    let mut script: Vec<ChatResponse> = (0..3)
        .map(|i| tool_call(&format!("r{i}"), "read_file", args.clone()))
        .collect();
    script.push(ChatResponse::text("confirmed\n[DONE]"));

    let (outcome, seen, _state) = run(script, &dir);
    assert_eq!(outcome.tool_calls, 3);
    assert!(!any_request_contains(&seen, "[loop]"), "three reads are a confirmation");
}

#[test]
fn a_repeated_search_with_identical_output_is_named() {
    let dir = scratch("search");
    let fixture = dir.join("src");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(fixture.join("lib.rs"), "fn needle() {}\n").unwrap();
    let args = json!({ "query": "needle", "dir": fixture.to_string_lossy() });
    let mut script: Vec<ChatResponse> = (0..4)
        .map(|i| tool_call(&format!("g{i}"), "grep_files", args.clone()))
        .collect();
    script.push(ChatResponse::text("done\n[DONE]"));

    let (_outcome, seen, state) = run(script, &dir);
    let notice = seen
        .iter()
        .flat_map(|m| m.iter())
        .find(|m| m.role == Role::User && m.content.contains("[loop]"))
        .map(|m| m.content.clone())
        .expect("a repeated search must be named too");
    assert!(notice.contains("grep_files"), "{notice}");
    assert!(notice.contains("4 times"), "{notice}");
    let text = std::fs::read_to_string(state.join("loop-it-session.jsonl")).unwrap();
    assert!(text.contains("grep_files"), "{text}");
}

#[test]
fn the_count_survives_a_real_compaction_round() {
    let dir = scratch("compaction");
    let target = dir.join("a.rs");
    std::fs::write(&target, "body\n").unwrap();
    let args = json!({ "path": target.to_string_lossy() });
    let state = dir.join("state");

    // Three reads recorded...
    {
        let mut g = LoopGuard::for_session("it-session", "it-task", Some(state.to_str().unwrap()));
        for _ in 0..3 {
            assert!(g.observe("read_file", &args, "SAME BODY").is_none());
        }
    }

    // ...then a REAL compaction round folds those observations out of the
    // transcript (the model can no longer look them up)...
    let mut messages = vec![ChatMessage::system("system prompt")];
    for i in 0..3 {
        messages.push(ChatMessage::assistant_with_tools(
            "",
            vec![ModelToolCall {
                id: format!("c{i}"),
                name: "read_file".into(),
                arguments: args.clone(),
                signature: None,
            }],
        ));
        messages.push(ChatMessage::tool(format!("c{i}"), "read_file", "SAME BODY"));
    }
    let compacted = compact_messages(&messages, 40, 2, CompactLevel::Auto);
    let folded = compacted.summarized + compacted.dropped + compacted.truncated;
    assert!(folded > 0, "the round must actually fold the transcript");
    let still_verbatim = compacted
        .messages
        .iter()
        .filter(|m| m.role == Role::Tool && m.content == "SAME BODY")
        .count();
    assert!(still_verbatim < 3, "compaction must remove the earlier observations");
    assert!(
        compacted.messages.len() < messages.len(),
        "the compacted transcript must be shorter than the original"
    );

    // ...and the 4th read, in the post-compaction window, still fires.
    let mut g = LoopGuard::for_session("it-session", "it-task", Some(state.to_str().unwrap()));
    let n = g
        .observe("read_file", &args, "SAME BODY")
        .expect("the 4th read across the compaction must be recognised");
    assert_eq!(n.repeats, 4);
    assert!(n.message.contains("4 times"));
}

