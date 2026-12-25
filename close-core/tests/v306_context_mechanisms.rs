//! v3.0.6 M1/M3 — the pieces the live-turn test cannot isolate.
//!
//! The end-to-end test (v306_live_turn.rs) drives a real HTTP turn; this file
//! pins the two behaviours that need exact inputs:
//!
//! * M3: WHERE the checkpoint lands. AgentFold §3.2 builds its context as
//!   (1) question, (2) tools, (3) multi-scale state summaries, (4) LATEST
//!   INTERACTION — the summary sits immediately before the newest turn. This
//!   measures the index, and proves the move cannot split a tool pair.
//! * M1: the tool refuses a checkpoint that carries neither done nor conclusion,
//!   and refuses when no sink is installed, instead of silently doing nothing.

use close_core::agent::{compact_messages, place_checkpoint_near_tail, CompactLevel, COMPACT_MARKER};
use close_core::provider::ChatMessage;
use close_core::tool::Tool;
use close_core::tools::context_window::{
    with_checkpoint_sink, ContextCheckpointTool, ModelCheckpoint,
};
use serde_json::json;
use std::sync::{Arc, Mutex};

fn user(text: impl Into<String>) -> ChatMessage {
    ChatMessage::user(text.into())
}

fn assistant(text: impl Into<String>) -> ChatMessage {
    ChatMessage::assistant(text.into())
}

/// A transcript long enough that "the tail" is a meaningful place to be.
fn long_transcript() -> Vec<ChatMessage> {
    let mut messages = vec![ChatMessage::system("system prompt"), user("the goal")];
    let filler = "x".repeat(300);
    for i in 0..30 {
        messages.push(assistant(format!("step {i} {filler}")));
        messages.push(ChatMessage::tool(
            format!("call-{i}"),
            "read_file".to_string(),
            format!("result {i} {filler}"),
        ));
        if i % 5 == 0 {
            messages.push(user(format!("note {i}")));
        }
    }
    messages.push(assistant("final answer"));
    messages
}

/// M3, measured: after a fold plus the move, the checkpoint sits immediately
/// before the kept tail — not at the head, not in the middle.
#[test]
fn the_checkpoint_sits_immediately_before_the_kept_tail() {
    const KEEP: usize = 4;
    let messages = long_transcript();
    let compacted = compact_messages(&messages, 900, KEEP, CompactLevel::Auto);
    let mut out = compacted.messages;
    let before = out.len();

    let at = place_checkpoint_near_tail(&mut out, KEEP).expect("a checkpoint must exist");
    println!();
    println!("transcript {} -> {} messages, checkpoint at {at}", before, out.len());
    for (i, m) in out.iter().enumerate() {
        let head: String = m.content.chars().take(40).collect();
        println!("  [{i}] {:?}: {}", m.role, head.replace('\n', " "));
    }

    assert!(out[at].content.starts_with(COMPACT_MARKER), "index {at} is the checkpoint");
    // Everything after the checkpoint is the kept tail (<= KEEP messages), so the
    // checkpoint is adjacent to the newest turn.
    let after = out.len() - at - 1;
    assert!(
        after <= KEEP,
        "the checkpoint must be adjacent to the tail: {after} messages follow it"
    );
    assert!(after >= 1, "the newest turn must still follow the checkpoint");
    // And it is not the head: at least the system prompt precedes it.
    assert!(at >= 1, "the checkpoint cannot be the leading system prompt");
}

/// M3, safety: moving a message must never split an assistant/tool pair.
#[test]
fn moving_the_checkpoint_never_splits_a_tool_pair() {
    const KEEP: usize = 5;
    let messages = long_transcript();
    let mut out = compact_messages(&messages, 900, KEEP, CompactLevel::Auto).messages;
    place_checkpoint_near_tail(&mut out, KEEP).expect("a checkpoint must exist");

    let mut open: Vec<String> = Vec::new();
    for message in &out {
        match message.role {
            close_core::provider::Role::Assistant => {
                for call in &message.tool_calls {
                    open.push(call.id.clone());
                }
            }
            close_core::provider::Role::Tool => {
                let id = message.tool_call_id.clone().unwrap_or_default();
                assert!(
                    open.iter().any(|o| *o == id),
                    "tool result {id} has no visible assistant call after the move"
                );
                open.retain(|o| *o != id);
            }
            _ => {}
        }
    }
}

/// M1: a checkpoint with no conclusion is refused, not silently accepted.
#[test]
fn a_checkpoint_without_done_or_conclusion_is_refused() {
    let seen: Arc<Mutex<Vec<ModelCheckpoint>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_seen = seen.clone();
    let sink: close_core::tools::context_window::CheckpointSink =
        Arc::new(move |cp| sink_seen.lock().unwrap().push(cp));
    let out = with_checkpoint_sink(sink, || {
        ContextCheckpointTool
            .run(json!({ "done": "did something" }))
            .expect("the tool answers, it does not fail")
    });
    assert!(
        out.contains("refusing a checkpoint"),
        "a checkpoint with no conclusion must be refused: {out}"
    );
    assert!(seen.lock().unwrap().is_empty(), "nothing may be armed");
}

/// M1: with a sink installed, the four sections arrive intact.
#[test]
fn a_complete_checkpoint_reaches_the_sink() {
    let seen: Arc<Mutex<Vec<ModelCheckpoint>>> = Arc::new(Mutex::new(Vec::new()));
    let sink_seen = seen.clone();
    let sink: close_core::tools::context_window::CheckpointSink =
        Arc::new(move |cp| sink_seen.lock().unwrap().push(cp));
    let out = with_checkpoint_sink(sink, || {
        ContextCheckpointTool
            .run(json!({
                "done": "ported the loader",
                "conclusion": "SQLite, port 5432",
                "next": "wire it into boot",
                "must_keep": ["close-core/src/config.rs", "  "]
            }))
            .expect("the tool answers")
    });
    assert!(out.contains("checkpoint recorded"), "{out}");
    let got = seen.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].done, "ported the loader");
    assert_eq!(got[0].conclusion, "SQLite, port 5432");
    assert_eq!(got[0].next, "wire it into boot");
    assert_eq!(
        got[0].must_keep,
        vec!["close-core/src/config.rs".to_string()],
        "blank facts are dropped"
    );
}

/// M1: with NO sink installed the tool says so instead of pretending.
#[test]
fn a_checkpoint_without_a_sink_says_so() {
    let out = ContextCheckpointTool
        .run(json!({ "done": "d", "conclusion": "c" }))
        .expect("the tool answers");
    assert!(
        out.contains("no sink is installed"),
        "an unroutable checkpoint must say so: {out}"
    );
}
