//! v1.1 (P0 wiring, G) — the main loop's four new wires, pinned.
//!
//! These tests exercise the WIRING functions, not the decision modules (which
//! have their own suites: v110_context_budget, v110_compact_policy,
//! v110_turn_outcome). Everything here is deterministic and offline: no network
//! mock, no clock, no filesystem writes beyond one temp dir for the cwd.

use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{
    apply_compact_plan, command_run_for, compact_messages, context_pressure_event,
    context_used_tokens, parse_exit_code, resolve_context_window, sanitize_tool_pairing,
    TurnEvidence, CompactLevel, COMPACT_MARKER, CONSERVATIVE_CONTEXT_WINDOW,
};
use close_core::compact_policy::{Plan, DEFAULT_KEEP_RECENT};
use close_core::journal::FileChange as JournalChange;
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::ToolRegistry;
use close_core::turn_outcome::{classify, Terminal};

fn journal_change(path: &str, kind: &str) -> JournalChange {
    JournalChange {
        path: std::path::PathBuf::from(path),
        kind: kind.to_string(),
        backup_path: None,
        backup_status: "backed_up".to_string(),
        // v3.0.3 B-01: no content to measure in this fixture.
        ..Default::default()
    }
}

fn assistant_tool_call(id: &str) -> ChatMessage {
    ChatMessage::assistant_with_tools(
        "writing the file",
        vec![ModelToolCall {
            id: id.to_string(),
            name: "read_file".to_string(),
            arguments: json!({ "path": "a.rs" }),
            signature: None,
        }],
    )
}

// ===========================================================================
// 1. Window derivation
// ===========================================================================

#[test]
fn window_comes_from_the_caller_then_the_model_table_then_a_conservative_default() {
    // Unknown vendor: the conservative number, never 0 and never a guess upward.
    assert_eq!(
        resolve_context_window(0, "definitely-not-a-model-xyz"),
        CONSERVATIVE_CONTEXT_WINDOW
    );
    assert!(resolve_context_window(0, "") > 0, "an empty model name must not produce a 0 window");

    // A model the table knows resolves to the table's number.
    let known = close_core::config::known_context_window_opt("deepseek-chat")
        .expect("the table must know deepseek-chat");
    assert_eq!(resolve_context_window(0, "deepseek-chat"), known as usize);

    // An explicit caller value always wins, even for an unknown model.
    assert_eq!(resolve_context_window(200_000, "definitely-not-a-model-xyz"), 200_000);
    assert_eq!(resolve_context_window(4_096, "deepseek-chat"), 4_096);

    // 0 (or a table hit of 0) never panics and never yields "no window".
    assert_eq!(resolve_context_window(0, "x"), CONSERVATIVE_CONTEXT_WINDOW);
}

// ===========================================================================
// 2. Budget wiring: used/window -> the exact context_pressure event
// ===========================================================================

#[test]
fn pressure_events_fire_at_the_70_85_95_boundaries() {
    let at = |used: usize| context_pressure_event(used, 1_000).map(|e| e.to_json());

    assert_eq!(at(0), None, "an empty context is not an event");
    assert_eq!(at(699), None, "just below 70% stays calm");

    assert_eq!(
        at(700).expect("70% must warn"),
        r#"{"type":"context_pressure","pressure":"warn","used":700,"window":1000}"#
    );
    assert!(at(849).unwrap().contains(r#""pressure":"warn""#));

    assert!(at(850).unwrap().contains(r#""pressure":"compact""#));
    assert!(at(949).unwrap().contains(r#""pressure":"compact""#));

    let reset = at(950).expect("95% must reset");
    assert!(reset.contains(r#""pressure":"reset""#));
    assert_eq!(
        reset,
        r#"{"type":"context_pressure","pressure":"reset","used":950,"window":1000}"#
    );
    assert!(at(1000).unwrap().contains(r#""pressure":"reset""#), "a full window resets");
    assert!(at(5_000).unwrap().contains(r#""pressure":"reset""#), "OVER the window resets");

    // A window of 0 means "not configured": calm, and no event, never a panic.
    assert_eq!(context_pressure_event(usize::MAX, 0), None);
}

#[test]
fn used_tokens_measure_the_message_list() {
    assert_eq!(context_used_tokens(&[]), 0);
    // 400 ASCII characters estimate at 100 tokens (4 chars per token).
    let msg = ChatMessage::user("a".repeat(400));
    assert_eq!(context_used_tokens(&[msg]), 100);
}

// ===========================================================================
// 3. Applying a plan mechanically
// ===========================================================================

#[test]
fn plan_application_keeps_truncates_summarises_and_drops() {
    let long_tool = format!("{}{}{}", "A".repeat(1_000), "M".repeat(3_000), "Z".repeat(1_000));
    let messages = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("original constraint"),
        assistant_tool_call("c1"),
        ChatMessage::tool("c1", "read_file", long_tool.clone()),
        ChatMessage::assistant("a long middle turn"),
        ChatMessage::user("last question"),
    ];
    let plan = Plan {
        keep: vec![0, 1, 2, 5],
        summarize: vec![4],
        drop: vec![],
        truncate_tool: vec![(3, 400, 200)],
    };

    let out = apply_compact_plan(&messages, &plan);

    assert_eq!(out.kept, 4);
    assert_eq!(out.summarized, 1);
    assert_eq!(out.dropped, 0);
    assert_eq!(out.truncated, 1);

    // Kept messages are byte-identical, in place, and the summary takes the
    // summarised message's position (chronology preserved).
    assert_eq!(out.messages.len(), 6);
    assert_eq!(out.messages[0].content, "SYS");
    assert_eq!(out.messages[1].content, "original constraint");
    assert_eq!(out.messages[2].tool_calls.len(), 1);

    // The tool message is a head+tail window, not a summary and not a drop.
    let tool = &out.messages[3];
    assert!(tool.content.starts_with(&"A".repeat(400)), "head must survive");
    assert!(tool.content.ends_with(&"Z".repeat(200)), "tail must survive");
    assert!(tool.content.contains("characters truncated by context compaction"));
    assert!(tool.content.chars().count() < long_tool.chars().count());

    // Exactly ONE summary, marked, at the summarised index.
    let marked: Vec<usize> = out
        .messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.content.starts_with(COMPACT_MARKER))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(marked, vec![4], "exactly one [compacted] message, in place");
    assert_eq!(
        out.messages[4].role,
        close_core::provider::Role::System,
        "the summary is a system message"
    );
    assert_eq!(out.messages[5].content, "last question");
}

#[test]
fn compaction_of_a_full_transcript_keeps_one_summary_and_drops_the_overflow() {
    // 20 messages: 2 pinned at the head, 7 short candidates, one message far too
    // large to summarise, 2 more candidates, and the recent window.
    let mut messages = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("original constraint"),
    ];
    for i in 2..=8 {
        messages.push(ChatMessage::assistant(format!("short turn {i}")));
    }
    messages.push(ChatMessage::assistant("B".repeat(40_000)));
    messages.push(ChatMessage::assistant("overflow turn a"));
    messages.push(ChatMessage::assistant("overflow turn b"));
    for i in 12..=19 {
        messages.push(ChatMessage::assistant(format!("recent turn {i}")));
    }
    assert_eq!(messages.len(), 20);

    let out = compact_messages(&messages, 1_200, DEFAULT_KEEP_RECENT, CompactLevel::Auto);

    assert_eq!(out.kept, 10, "system + first user + the 8 recent turns");
    assert_eq!(out.summarized, 7, "the seven short candidates fit a summary");
    assert_eq!(out.dropped, 3, "the huge turn and everything newer is dropped");
    assert_eq!(out.truncated, 0, "no tool messages in this fixture");
    assert_eq!(out.messages.len(), 11, "10 kept + 1 summary");

    assert_eq!(out.messages[0].content, "SYS");
    assert_eq!(out.messages[1].content, "original constraint");
    assert!(
        out.messages[2].content.starts_with(COMPACT_MARKER),
        "the single summary sits where the first summarised turn was"
    );
    let summary_count = out
        .messages
        .iter()
        .filter(|m| m.content.starts_with(COMPACT_MARKER))
        .count();
    assert_eq!(summary_count, 1, "never more than one summary");

    // The recent window survives verbatim, in order, behind the summary.
    let recent: Vec<&str> = out.messages[3..].iter().map(|m| m.content.as_str()).collect();
    let expected: Vec<String> = (12..=19).map(|i| format!("recent turn {i}")).collect();
    assert_eq!(recent, expected);

    // The oversized turn is gone entirely, and so is what followed it.
    assert!(!out.messages.iter().any(|m| m.content.len() > 10_000));
    assert!(!out.messages.iter().any(|m| m.content.contains("overflow turn")));
    // The summarised turns survive only AS the summary's quoted lines.
    assert!(
        out.messages[2].content.contains("short turn 8"),
        "the summary must quote what it replaces: {}",
        out.messages[2].content
    );
    assert!(
        !out.messages.iter().skip(3).any(|m| m.content == "short turn 8"),
        "a summarised turn must not also survive verbatim"
    );
}

#[test]
fn a_reset_targets_half_the_window_so_the_new_one_has_room() {
    let mut messages = vec![ChatMessage::system("SYS"), ChatMessage::user("go")];
    for i in 0..18 {
        messages.push(ChatMessage::assistant(format!("turn {i} {}", "x".repeat(2_000))));
    }
    let auto = compact_messages(&messages, 4_000, DEFAULT_KEEP_RECENT, CompactLevel::Auto);
    let reset = compact_messages(&messages, 4_000, DEFAULT_KEEP_RECENT, CompactLevel::Reset);
    assert!(
        reset.summarized + reset.dropped >= auto.summarized + auto.dropped,
        "a reset must not keep MORE than a compact: auto={:?} reset={:?}",
        (auto.kept, auto.summarized, auto.dropped),
        (reset.kept, reset.summarized, reset.dropped)
    );
    // v1.1.0 (review B2): the pinned window is now CAPPED so the result fits the
    // budget, so a smaller budget (Reset) legitimately pins fewer messages.
    // What must still hold is that neither result exceeds its own budget.
    assert!(
        reset.kept <= auto.kept,
        "a smaller budget must not pin MORE: auto={} reset={}",
        auto.kept,
        reset.kept
    );
    assert!(
        context_used_tokens(&auto.messages) <= 4_000,
        "an auto pass must fit its budget: {} tokens",
        context_used_tokens(&auto.messages)
    );
    assert!(
        context_used_tokens(&reset.messages) <= 2_000,
        "a reset pass must fit half the window: {} tokens",
        context_used_tokens(&reset.messages)
    );
}

#[test]
fn an_orphaned_tool_message_never_survives_a_compaction() {
    // The assistant echo was summarised away: keeping the bare tool result would
    // 400 the next request on a strict OpenAI-compatible provider.
    let messages = vec![
        ChatMessage::tool("c1", "read_file", "a result with no echo"),
        ChatMessage::user("after"),
    ];
    let out = sanitize_tool_pairing(messages);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].content, "after");
}

// ===========================================================================
// 4. Turn outcome: evidence in, terminal out
// ===========================================================================

#[test]
fn done_backed_by_a_real_file_and_a_passing_command_is_done() {
    let mut evidence = TurnEvidence::new();
    evidence.record_journal("write_file", &[journal_change("/tmp/a.rs", "modified")]);
    evidence.record_command(command_run_for(
        "run_shell",
        &json!({ "command": "cargo test -p close-core" }),
        true,
        "exit_code=0
running 12 tests",
        false,
    ));

    let verdict = classify(Terminal::Done, evidence.finish(), None);
    assert_eq!(verdict.terminal, Terminal::Done);
    assert!(verdict.downgrade_reason.is_none());
    assert_eq!(verdict.evidence.files.len(), 1);
    assert_eq!(verdict.evidence.files[0].path, "/tmp/a.rs");
    assert_eq!(verdict.evidence.commands[0].exit_code, 0);
    assert_eq!(verdict.evidence.commands[0].command, "cargo test -p close-core");
    assert!(!verdict.evidence.commands[0].skipped);
}

#[test]
fn done_without_evidence_degrades_to_needs_input_with_a_reason() {
    // Only one half of the proof: a command passed but nothing was written.
    let mut evidence = TurnEvidence::new();
    evidence.record_command(command_run_for(
        "run_shell",
        &json!({ "command": "true" }),
        true,
        "exit_code=0",
        false,
    ));
    let verdict = classify(Terminal::Done, evidence.finish(), None);
    assert_eq!(verdict.terminal, Terminal::NeedsInput);
    assert!(
        verdict.downgrade_reason.as_deref().is_some_and(|r| !r.trim().is_empty()),
        "a downgrade must say why: {:?}",
        verdict.downgrade_reason
    );
    assert_eq!(verdict.evidence.commands.len(), 1, "a downgrade never clears evidence");

    // Nothing at all: a pure answer has nothing to verify, so it stays Done.
    // (v1.1.0: downgrading this turned every ordinary question into a prompt.)
    let verdict = classify(Terminal::Done, TurnEvidence::new().finish(), None);
    assert_eq!(verdict.terminal, Terminal::Done);
    assert!(verdict.downgrade_reason.is_none());
}

#[test]
fn a_skipped_command_is_never_verification() {
    let mut evidence = TurnEvidence::new();
    evidence.record_journal("edit_file", &[journal_change("/tmp/b.rs", "modified")]);
    evidence.record_command(command_run_for(
        "run_shell",
        &json!({ "command": "cargo test" }),
        false,
        "",
        true,
    ));
    let run = &evidence.as_evidence().commands[0];
    assert!(run.skipped, "a refused call is recorded as skipped");
    assert_eq!(run.exit_code, -1);

    let verdict = classify(Terminal::Done, evidence.finish(), None);
    assert_eq!(
        verdict.terminal,
        Terminal::NeedsInput,
        "a skipped test run can never stand in for a pass"
    );
    assert!(verdict.downgrade_reason.is_some());
}

#[test]
fn a_user_stop_is_cancelled_and_keeps_its_evidence() {
    let mut evidence = TurnEvidence::new();
    evidence.record_journal("apply_patch", &[journal_change("/tmp/c.rs", "created")]);
    evidence.record_command(command_run_for(
        "run_shell",
        &json!({ "command": "cargo build" }),
        true,
        "exit_code=0",
        false,
    ));

    let verdict = classify(Terminal::Cancelled, evidence.finish(), None);
    assert_eq!(verdict.terminal, Terminal::Cancelled);
    assert!(verdict.downgrade_reason.is_none());
    assert_eq!(verdict.evidence.files.len(), 1, "a Stop keeps what already happened");
    assert_eq!(verdict.evidence.commands.len(), 1);
}

#[test]
fn evidence_only_counts_the_tools_that_are_supposed_to_produce_it() {
    // python_exec can write anything; it is not a code-change signal.
    let mut evidence = TurnEvidence::new();
    evidence.record_journal("python_exec", &[journal_change("/tmp/log.txt", "created")]);
    assert_eq!(evidence.file_count(), 0);

    evidence.record_journal("apply_patch", &[journal_change("/tmp/real.rs", "modified")]);
    assert_eq!(evidence.file_count(), 1);

    // A read-only tool is never a command run.
    assert!(command_run_for("read_file", &json!({ "path": "a" }), true, "", false).is_none());
    // An exec-class tool is.
    assert!(command_run_for("run_shell", &json!({ "command": "ls" }), true, "exit_code=0", false).is_some());
    // No command text, no record.
    assert!(command_run_for("run_shell", &json!({}), true, "exit_code=0", false).is_none());
}

#[test]
fn exit_codes_are_read_from_the_real_tool_output() {
    assert_eq!(parse_exit_code("exit_code=0
ok"), Some(0));
    assert_eq!(parse_exit_code("exit_code=3
boom"), Some(3));
    assert_eq!(parse_exit_code("exit_code=-1
"), Some(-1));
    assert_eq!(parse_exit_code("no code here"), None);
    assert_eq!(parse_exit_code("exit_code="), None);

    // cargo_exec is recorded as the command line a user would recognise.
    let run = command_run_for("cargo_exec", &json!({ "command": "test" }), false, "exit_code=101", false).unwrap();
    assert_eq!(run.command, "cargo test");
    assert_eq!(run.exit_code, 101);
}

#[test]
fn the_turn_outcome_wire_shape_is_pinned() {
    use close_core::event::LoopEvent;

    let mut evidence = TurnEvidence::new();
    evidence.record_journal("write_file", &[journal_change("a.rs", "modified")]);
    evidence.record_command(command_run_for(
        "run_shell",
        &json!({ "command": "cargo test" }),
        true,
        "exit_code=0",
        false,
    ));
    let verdict = classify(Terminal::Done, evidence.finish(), None);
    let event = LoopEvent::TurnOutcome {
        terminal: verdict.terminal,
        downgrade_reason: verdict.downgrade_reason.clone(),
        evidence: verdict.evidence.clone(),
        // v3.0 R3-B: a non-failure carries no stage or cause, and the wire stays
        // exactly what it was for a completed turn.
        stage: None,
        cause: None,
        // v3.0.3 F3: a non-timeout carries no limit, so the wire is unchanged.
        limit_secs: None,
    };
    assert_eq!(
        event.to_json(),
        r#"{"type":"turn_outcome","terminal":"done","downgrade_reason":null,"evidence":{"files":[{"path":"a.rs","added":0,"removed":0}],"commands":[{"command":"cargo test","exit_code":0,"skipped":false}],"notes":[]}}"#
    );
}

// ===========================================================================
// 5. One minimal end-to-end: the loop publishes turn_outcome
// ===========================================================================

/// A provider that answers every request with the same text — no network, no
/// clock, no tools. Enough to drive one marker-settled turn through the loop.
struct OnceProvider;

impl ModelProvider for OnceProvider {
    fn id(&self) -> &str {
        "once"
    }
    fn model(&self) -> &str {
        "once-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text("All done here.
[DONE]"))
    }
}

#[test]
fn the_loop_publishes_a_turn_outcome_for_a_pure_answer() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(OnceProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));

    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();

    let agent = close_core::agent::Agent::new(
        providers,
        tools,
        close_core::agent::AgentConfig {
            provider_id: "once".to_string(),
            max_steps: 3,
            cwd: std::env::temp_dir().to_string_lossy().to_string(),
            journal_enabled: false,
            ..Default::default()
        },
    )
    .with_event_sink(move |json| sink.lock().unwrap().push(json.to_string()));

    let outcome = agent.run("say hello").expect("the turn must run");

    assert_eq!(outcome.ended_by, "marker");
    // v1.1.0 (P0-4): "say hello" touches nothing, so there is nothing to
    // verify. It must end Done — downgrading a pure answer to needs_input was
    // the regression that made every ordinary question feel like an approval
    // prompt. The "changed a file but ran nothing" case is covered in
    // v110_turn_outcome (a_single_file_change_without_any_command_still_downgrades).
    assert_eq!(outcome.terminal, Terminal::Done);
    assert!(outcome.downgrade_reason.is_none());
    assert!(outcome.evidence.files.is_empty());

    let published = events.lock().unwrap().clone();
    let turn: Vec<&String> = published
        .iter()
        .filter(|e| e.contains(r#""type":"turn_outcome""#))
        .collect();
    assert_eq!(turn.len(), 1, "exactly one turn_outcome per turn: {published:?}");
    assert!(
        turn[0].starts_with(r#"{"type":"turn_outcome","terminal":"done","#),
        "the wire shape is pinned: {}",
        turn[0]
    );
    assert!(turn[0].contains(r#""evidence":{"files":[],"commands":[],"notes":[]}"#));
}

// ===========================================================================
// 6. Loop-level compaction: the plan must actually REPLACE the transcript
// ===========================================================================
//
// Review B2 (1.1.0): every earlier compaction test called the pure functions,
// so deleting the one line that assigns the compacted transcript back
// (messages = compacted.messages) left the whole suite green. This test drives
// the real loop with a tiny window and a provider that keeps asking for tools,
// then looks at what the provider actually RECEIVED.

/// A provider that asks for a tool for the first tool_rounds calls, then
/// settles with the terminal marker. It records every request it is given.
struct CompactingProvider {
    tool_rounds: usize,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl ModelProvider for CompactingProvider {
    fn id(&self) -> &str {
        "compacting"
    }
    fn model(&self) -> &str {
        "compacting-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let calls = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(req.messages.clone());
            seen.len()
        };
        if calls <= self.tool_rounds {
            // An unknown tool still produces a tool result message, which is all
            // this test needs: the transcript grows by two messages per round.
            return Ok(ChatResponse {
                // Long enough that a tiny window is crossed within two rounds.
                content: "working ".repeat(60),
                tool_calls: vec![ModelToolCall {
                    id: format!("call-{calls}"),
                    name: "no_such_tool_for_the_compaction_test".to_string(),
                    arguments: json!({}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            });
        }
        Ok(ChatResponse::text("done\n[DONE]"))
    }
}

#[test]
fn the_loop_sends_the_compacted_transcript_not_the_original() {
    let providers = Arc::new(ProviderRegistry::new());
    let seen: Arc<Mutex<Vec<Vec<ChatMessage>>>> = Arc::new(Mutex::new(Vec::new()));
    providers.register(CompactingProvider { tool_rounds: 8, seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));

    let agent = close_core::agent::Agent::new(
        providers,
        tools,
        close_core::agent::AgentConfig {
            provider_id: "compacting".to_string(),
            max_steps: 12,
            // v3.0 R2-A: a window must clear the uncompressible floor (system
            // prompt + tool schemas) or the turn refuses to start. A short
            // system prompt keeps the floor near zero, so this 1,200-token
            // window is still blown through by eight tool rounds — which is
            // what the test measures.
            system_prompt: "be brief".to_string(),
            context_window: 1_200,
            cwd: std::env::temp_dir().to_string_lossy().to_string(),
            journal_enabled: false,
            ..Default::default()
        },
    );

    let _ = agent.run("keep going until the transcript is compacted");

    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 4, "the loop must have asked several times: {}", seen.len());

    // Without compaction the transcript grows by exactly two messages per tool
    // round, so every request is longer than the one before it. Compaction is
    // only visible in the REQUESTS if the loop assigned the compacted transcript
    // back; otherwise this sequence is strictly increasing.
    let counts: Vec<usize> = seen.iter().map(|m| m.len()).collect();
    let shrank = counts.windows(2).any(|w| w[1] <= w[0]);
    assert!(
        shrank,
        "every request grew, so the compacted transcript never reached the \
         provider (counts={counts:?})"
    );
}

// ===========================================================================
// 7. The evidence gate: ONE tool-free round must not end the turn
// ===========================================================================
//
// Review B2 (R2): the fix for B1 (idle_rounds >= 2) had no test, and flipping
// it to >= 0 left the whole suite green. This drives the real loop with real
// builtin tools: write a file, run a passing command, then a tool-free round
// that only ANNOUNCES the next edit. That round must be nudged, not settled.

/// Plays a fixed script, one response per provider call, and records how many
/// calls it got.
struct ScriptedProvider {
    calls: Arc<Mutex<usize>>,
    script: Vec<ChatResponse>,
}

impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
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

#[test]
fn one_tool_free_round_does_not_end_a_turn_that_announces_more_work() {
    // CARGO_TARGET_TMPDIR, not /tmp: the journal snapshot has its own deny
    // rules and /tmp is outside the build tree on purpose. This keeps the test
    // inside the project's own scratch space.
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("close-nudge");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    let target = dir.join("a.txt");
    let target_s = target.to_string_lossy().to_string();

    let calls = Arc::new(Mutex::new(0usize));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptedProvider {
        calls: calls.clone(),
        script: vec![
            tool_call("c1", "write_file", json!({ "path": target_s, "content": "one" })),
            tool_call("c2", "run_shell", json!({ "command": "true" })),
            // Round 3: no tools, and it says it is NOT finished. The old rule
            // settled Done right here (evidence was already complete).
            ChatResponse::text("a.txt is written and the command passed. Next I will edit b.txt."),
            // Round 4: still no tools, now it really is done.
            ChatResponse::text("finished\n[DONE]"),
        ],
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }

    let agent = close_core::agent::Agent::new(
        providers,
        tools,
        close_core::agent::AgentConfig {
            provider_id: "scripted".to_string(),
            max_steps: 6,
            cwd: dir.to_string_lossy().to_string(),
            journal_enabled: true,
            trust_mode: true,
            ..Default::default()
        },
    );

    let outcome = agent.run("write a.txt then tell me your plan").expect("the turn must run");

    // Round 3 was tool-free and announced more work, so the loop had to ask
    // again: exactly four provider calls means the announcing round did not
    // settle the turn. (Whether that round would have settled on EVIDENCE is
    // pinned by `the_evidence_gate_requires_two_tool_free_rounds` below — the
    // journal snapshot produces no diff in this harness, so this test can only
    // observe the nudge itself.)
    assert_eq!(
        *calls.lock().unwrap(),
        4,
        "the turn must be nudged after the announcing round (ended_by={})",
        outcome.ended_by
    );
    assert!(target.exists(), "write_file did not create {}", target.display());
    std::fs::remove_dir_all(&dir).ok();
}

/// The gate itself: one tool-free round is not enough, two are.
///
/// This is the piece review R2 found untested: flipping the threshold to
/// `>= 0` restored the B1 bug while every suite stayed green.
#[test]
fn the_evidence_gate_requires_two_tool_free_rounds() {
    use close_core::agent::may_settle_on_evidence;

    assert!(!may_settle_on_evidence(0, "a.txt is done, next I will edit b.txt", true));
    assert!(!may_settle_on_evidence(1, "a.txt is done, next I will edit b.txt", true));
    assert!(may_settle_on_evidence(2, "a.txt is done", true));
    assert!(may_settle_on_evidence(3, "a.txt is done", true));

    // Empty text is never a settle, however many quiet rounds have passed.
    assert!(!may_settle_on_evidence(2, "   ", true));
    // And no evidence is never a settle, however much was said.
    assert!(!may_settle_on_evidence(9, "all done", false));
}

/// Review R2: one message bigger than the window cannot be fixed by compaction
/// (the newest user message is pinned), so the REQUEST is bounded instead.
#[test]
fn an_oversized_request_is_trimmed_around_a_marker_and_keeps_head_and_tail() {
    use close_core::agent::fit_request_to_window;
    use close_core::provider::ChatMessage;

    let mut huge = String::from("START-OF-INSTRUCTION ");
    huge.push_str(&"x".repeat(200_000));
    huge.push_str(" THE-QUESTION-AT-THE-END");
    let mut msgs = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user(huge),
        ChatMessage::assistant("ok"),
    ];
    let before: usize = msgs.iter().map(|m| m.content.len()).sum();

    // window in tokens; the 200k-char message alone is far past it
    assert!(fit_request_to_window(&mut msgs, 1_000), "must report that it trimmed");
    let after: usize = msgs.iter().map(|m| m.content.len()).sum();
    assert!(after < before / 10, "the request must shrink hard: {before} -> {after}");
    let trimmed = &msgs[1].content;
    assert!(trimmed.starts_with("START-OF-INSTRUCTION"), "the head must survive");
    assert!(trimmed.ends_with("THE-QUESTION-AT-THE-END"), "the tail must survive");
    assert!(
        trimmed.contains("truncated to fit the context window"),
        "the cut must be visible to the model and the user"
    );
    // The sentinels are intact: nothing was silently rewritten.
    assert_eq!(msgs[0].content, "SYS");
    assert_eq!(msgs[2].content, "ok");

    // Nothing to do: unchanged and reported as such.
    let mut small = vec![ChatMessage::user("hi")];
    assert!(!fit_request_to_window(&mut small, 10_000));
    assert_eq!(small[0].content, "hi");
    // A zero window means "no policy", not "delete everything".
    let mut untouched = vec![ChatMessage::user("hi")];
    assert!(!fit_request_to_window(&mut untouched, 0));
    assert_eq!(untouched[0].content, "hi");
}
