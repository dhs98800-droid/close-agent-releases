//! v5.0.0 — event narration (`[SAY]` line protocol) and unmapped-event invitations.
//!
//! Pinned here:
//!   * the `[SAY]` parser contract: line-start only, case-sensitive, streaming
//!     split handling, multiple lines, unfinished last line, sanitisation,
//!     length clip, credential-shape rejection;
//!   * the extraction-side anti-spam guard (max 3, dedupe, drop counters);
//!   * the unmapped-event invitation: appended to the MODEL-FACING tool result
//!     of a tool outside the built-in table, deduped per session, max 2 per
//!     turn, skipped for built-in tools;
//!   * the model-visible prompt contract mentions `[SAY]`.

use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::narration::{
    contains_secret_shape, event_invitation, extract_say, hold_prefix, invite_allowed,
    is_builtin_tool, reset_invites_for_tests, sanitize_say, split_say_lines, tool_invitation,
    SayGuard, SayStream, SAY_MAX_CHARS, SAY_MARKER,
};
use close_core::prompt_pack::{ANTHROPIC_PROMPT, LOCAL_PROMPT, OPENAI_PROMPT};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, Role,
};
use close_core::tool::ToolRegistry;
use serde_json::json;

fn unique_session(tag: &str) -> String {
    format!("v500-{tag}-{}", uuid::Uuid::new_v4())
}

#[test]
fn say_line_extracted_only_at_line_start_case_sensitive() {
    let mut buf = String::from("Checking files.\n[SAY] Reading the config now\nDone.\n");
    assert_eq!(extract_say(&mut buf).as_deref(), Some(" Reading the config now"));
    assert_eq!(buf, "Checking files.\nDone.\n");
    assert_eq!(extract_say(&mut buf), None);

    // Non-line-start and wrong case are NOT control lines.
    let mut plain = String::from("prefix [SAY] not extracted\n[say] lower case\n[Say] mixed\n");
    assert_eq!(extract_say(&mut plain), None);
    assert_eq!(plain, "prefix [SAY] not extracted\n[say] lower case\n[Say] mixed\n");

    // `[SAY]` at the very start of the buffer IS a line start.
    let mut first = String::from("[SAY] Opening the panel\n");
    assert_eq!(extract_say(&mut first).as_deref(), Some(" Opening the panel"));
    assert!(first.is_empty());
}

#[test]
fn say_stream_handles_split_markers_multiple_lines_and_unfinished_tail() {
    let mut s = SayStream::new();
    let (v1, s1) = s.push("Working.\n[SA");
    assert_eq!(v1, "Working.\n");
    assert!(s1.is_empty());
    let (v2, s2) = s.push("Y] Looking up the docs\n[SAY] Checking the result\n");
    assert_eq!(v2, "");
    assert_eq!(s2, vec![" Looking up the docs".to_string(), " Checking the result".to_string()]);
    // A final [SAY] line without a newline is closed by finish().
    let (v3, s3) = s.push("Almost done\n[SAY] Wrapping up now");
    assert_eq!(v3, "Almost done\n");
    assert!(s3.is_empty());
    let (v4, s4) = s.finish();
    assert_eq!(v4, "");
    assert_eq!(s4, vec![" Wrapping up now".to_string()]);
    assert!(s.held().is_empty());
}

#[test]
fn hold_prefix_holds_partial_marker_and_unfinished_say_line() {
    assert!(hold_prefix("text\n["));
    assert!(hold_prefix("text\n[SA"));
    assert!(hold_prefix("text\n[SAY]"));
    assert!(hold_prefix("text\n[SAY] half"));
    assert!(!hold_prefix("text\n[SAY] complete\n"));
    assert!(!hold_prefix("ordinary text\n"));
}

#[test]
fn say_line_never_leaks_into_visible_text() {
    let raw = "Intro\n[SAY] Running the linter now\noutro [SAY] inline stays\n";
    let (visible, says) = split_say_lines(raw);
    assert!(!visible.contains("[SAY] Running"));
    assert_eq!(visible, "Intro\noutro [SAY] inline stays\n");
    assert_eq!(says, vec![" Running the linter now".to_string()]);
    // Idempotent: the visible output contains no line-start [SAY].
    let (again, none) = split_say_lines(&visible);
    assert_eq!(again, visible);
    assert!(none.is_empty());
}

#[test]
fn sanitize_say_cleans_markdown_clips_and_drops_secrets() {
    assert_eq!(
        sanitize_say("  Checking **the** `config` file\nnow ").as_deref(),
        Some("Checking the config file now")
    );
    assert_eq!(
        sanitize_say("See [docs](https://example.com) here").as_deref(),
        Some("See docs https://example.com here")
    );
    let long = format!("Start {}", "z".repeat(400));
    assert_eq!(sanitize_say(&long).unwrap().chars().count(), SAY_MAX_CHARS);
    assert_eq!(sanitize_say("   "), None);
    assert_eq!(sanitize_say("... !!! ---"), None);
    for secret in [
        "Using sk-live-abc1234567890",
        "token ghp_abcdef012345",
        "key AKIAIOSFODNN7EXAMPLE",
        "Authorization Bearer abcdef",
        "url https://user:pass@example.com/path",
        "digest 0123456789abcdef0123456789abcdef",
    ] {
        assert_eq!(sanitize_say(secret), None, "secret shape must drop the whole note: {secret}");
        assert!(contains_secret_shape(secret));
    }
    assert!(sanitize_say("Reading task-list.toml").is_some(), "task- is not sk-");
}

#[test]
fn say_guard_caps_at_three_and_counts_drops() {
    let mut guard = SayGuard::default();
    assert!(guard.admit("Reading the first file").is_some());
    assert!(guard.admit("Reading the first file").is_none());
    assert!(guard.admit("Reading the first file.").is_none());
    assert!(guard.admit("Calling the second tool").is_some());
    assert!(guard.admit("Opening the third panel").is_some());
    assert!(guard.admit("Checking the fourth thing").is_none());
    assert!(guard.admit("   ").is_none());
    let stats = guard.stats();
    assert_eq!(stats.emitted, 3);
    assert_eq!(stats.dropped_duplicate, 2);
    assert_eq!(stats.dropped_limit, 1);
    assert_eq!(stats.dropped_invalid, 1);
}

#[test]
fn invitations_are_deduped_per_session_and_capped_per_turn_and_session() {
    reset_invites_for_tests();
    let session = unique_session("invite");
    let mut turn = 0usize;
    assert!(invite_allowed(&session, "tool:mcp__a__b", &mut turn));
    assert!(!invite_allowed(&session, "tool:mcp__a__b", &mut turn), "same key once per session");
    assert!(invite_allowed(&session, "tool:mcp__c__d", &mut turn));
    assert!(!invite_allowed(&session, "tool:mcp__e__f", &mut turn), "max 2 per turn");
    assert_eq!(turn, 2);
    for i in 0..8 {
        turn = 0;
        assert!(invite_allowed(&session, &format!("event:future_{i}"), &mut turn));
    }
    let mut last = 0usize;
    assert!(!invite_allowed(&session, "event:overflow", &mut last), "max 10 per session");
    let other = unique_session("invite-other");
    let mut other_turn = 0usize;
    assert!(invite_allowed(&other, "tool:mcp__a__b", &mut other_turn));
    reset_invites_for_tests();
}

#[test]
fn invitation_texts_are_english_and_name_tool_or_event() {
    let t = tool_invitation("mcp__docs__search");
    assert_eq!(
        t,
        "[narration] This tool (\"mcp__docs__search\") is not in the built-in activity table. If the user should know what you are doing and why, start a line with [SAY] followed by one plain sentence (no markdown, at most 140 characters, no file contents, no secrets). Otherwise just continue. Never invent actions you did not take."
    );
    let e = event_invitation("future_event");
    assert!(e.starts_with("[narration] Event \"future_event\" has no UI mapping."));
    assert!(e.contains("[SAY]"));
    assert!(e.contains("Never invent actions you did not take."));
    assert!(t.contains(SAY_MARKER));
}

#[test]
fn builtin_table_separates_builtin_from_external_tools() {
    assert!(is_builtin_tool("read_file"));
    assert!(is_builtin_tool("run_shell"));
    assert!(!is_builtin_tool("mcp__github__search"));
    assert!(!is_builtin_tool("my_self_evolved_tool"));
}

#[test]
fn prompts_describe_the_say_line_without_forcing_narration() {
    for (wire, prompt) in [
        ("openai", OPENAI_PROMPT),
        ("anthropic", ANTHROPIC_PROMPT),
        ("local", LOCAL_PROMPT),
    ] {
        assert!(prompt.contains("[SAY]"), "{wire} contract must name [SAY]");
        assert!(
            prompt.contains("stay silent"),
            "{wire} contract must make silence an option"
        );
        assert!(
            !prompt.contains("<narration>"),
            "{wire} contract still carries the retired tag"
        );
    }
}

// ===========================================================================
// Loop-level invitation tests (scripted provider, no network)
// ===========================================================================

/// Scripted provider: returns the queued responses in order and records every
/// request's message list so the test can inspect what the MODEL received.
struct ScriptedProvider {
    script: Mutex<Vec<ChatResponse>>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl ScriptedProvider {
    fn new(script: Vec<ChatResponse>, seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>) -> Self {
        Self { script: Mutex::new(script), seen }
    }
}

impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        "v500-scripted"
    }
    fn model(&self) -> &str {
        "v500-scripted-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let mut script = self.script.lock().unwrap();
        if script.is_empty() {
            return Ok(ChatResponse::text("done\n[DONE]"));
        }
        Ok(script.remove(0))
    }
}

fn call(name: &str, id: &str) -> ChatResponse {
    ChatResponse {
        content: "Working.\n[SAY] checking the external tool".into(),
        tool_calls: vec![ModelToolCall {
            id: id.to_string(),
            name: name.to_string(),
            arguments: json!({}),
            signature: None,
        }],
        usage: None,
        stop_reason: None,
    }
}

fn run_script(tag: &str, script: Vec<ChatResponse>) -> Vec<Vec<ChatMessage>> {
    let providers = Arc::new(ProviderRegistry::new());
    let seen: Arc<Mutex<Vec<Vec<ChatMessage>>>> = Arc::new(Mutex::new(Vec::new()));
    providers.register(ScriptedProvider::new(script, seen.clone()));
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "v500-scripted".to_string(),
            max_steps: 8,
            system_prompt: "be brief".to_string(),
            cwd: std::env::temp_dir().to_string_lossy().to_string(),
            journal_enabled: false,
            session_id: unique_session(tag),
            ..Default::default()
        },
    );
    let _ = agent.run("do the task");
    let out = seen.lock().unwrap().clone();
    out
}

fn tool_messages(reqs: &[Vec<ChatMessage>]) -> Vec<String> {
    let mut out = Vec::new();
    for req in reqs {
        for m in req {
            if m.role == Role::Tool {
                out.push(m.content.clone());
            }
        }
    }
    out
}

#[test]
fn unknown_tool_result_carries_invitation_in_model_context_only() {
    let reqs = run_script("tool-invite", vec![call("mcp__demo__lookup", "c1")]);
    assert!(reqs.len() >= 2, "the loop must make a follow-up request: {}", reqs.len());
    let tools = tool_messages(&reqs);
    let invited: Vec<&String> = tools
        .iter()
        .filter(|t| t.contains(tool_invitation("mcp__demo__lookup").as_str()))
        .collect();
    assert_eq!(invited.len(), 1, "exactly one tool result carries the invitation: {tools:?}");
    assert!(
        invited[0].contains("[SAY]"),
        "invitation tells the model about the [SAY] line"
    );
    // The invitation is part of the tool result, not a separate role=tool message.
    for req in &reqs {
        let tool_turns = req.iter().filter(|m| m.role == Role::Tool).count();
        assert!(tool_turns <= 1, "no extra role=tool message may be invented for the invite");
    }
    // No user/system message pretends to be the invitation.
    for req in &reqs {
        for m in req {
            if m.role != Role::Tool {
                assert!(!m.content.contains("is not in the built-in activity table"));
            }
        }
    }
}

#[test]
fn builtin_tool_gets_no_invitation() {
    let reqs = run_script("builtin-no-invite", vec![call("read_file", "c1")]);
    let tools = tool_messages(&reqs);
    assert!(!tools.is_empty(), "the built-in call must produce a tool result");
    for t in &tools {
        assert!(
            !t.contains("is not in the built-in activity table"),
            "built-in tools never receive an invitation: {t}"
        );
    }
}

#[test]
fn per_turn_invitation_cap_is_two_distinct_external_tools() {
    let resp = ChatResponse {
        content: String::new(),
        tool_calls: vec![
            ModelToolCall { id: "c1".into(), name: "mcp__a__one".into(), arguments: json!({}), signature: None },
            ModelToolCall { id: "c2".into(), name: "mcp__b__two".into(), arguments: json!({}), signature: None },
            ModelToolCall { id: "c3".into(), name: "mcp__c__three".into(), arguments: json!({}), signature: None },
        ],
        usage: None,
        stop_reason: None,
    };
    let reqs = run_script("turn-cap", vec![resp]);
    let tools = tool_messages(&reqs);
    let invited = tools
        .iter()
        .filter(|t| t.contains("is not in the built-in activity table"))
        .count();
    assert_eq!(invited, 2, "at most 2 invitations per turn: {tools:?}");
}
