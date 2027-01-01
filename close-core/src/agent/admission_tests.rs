use super::*;

/// The property that keeps a turn from dying with a 400: a request that is
/// larger than the window must be rewritten before it is sent, even when the
/// oversized message is the newest user message (pinned by design).
#[test]
fn oversized_pinned_message_still_fits_the_request() {
    let mut msgs = vec![
        ChatMessage::system("system"),
        ChatMessage::user("a".repeat(200_000)),
    ];
    let window = 2_000;
    let changed = fit_request_to_window(&mut msgs, window);
    assert!(
        changed,
        "an oversized request must be rewritten, not sent as-is"
    );
    assert!(
        transcript_tokens(&msgs) <= window,
        "request still over the window after admission: {} > {}",
        transcript_tokens(&msgs),
        window
    );
}

/// Compaction is a replacement, never an addition: a round must not grow the
/// transcript, and it must actually fold something.
#[test]
fn a_compaction_round_shrinks_and_folds() {
    let mut msgs = vec![ChatMessage::system("system")];
    for i in 0..80 {
        msgs.push(ChatMessage::user(format!("step {i} {}", "b".repeat(200))));
        msgs.push(ChatMessage::assistant("ok"));
    }
    let before = transcript_tokens(&msgs);
    let out = compact_messages(&msgs, 4_000, 12, CompactLevel::Auto);
    let after = transcript_tokens(&out.messages);
    assert!(
        after <= before,
        "compaction grew the transcript: {before} -> {after}"
    );
    assert!(
        out.summarized + out.truncated > 0,
        "a round that folds nothing is not a compaction"
    );
}

/// The checkpoint produced by that round must be readable as a protocol, not
/// as free text: eight labelled sections, in order.
#[test]
fn the_folded_round_carries_a_complete_checkpoint() {
    let mut msgs = vec![
        ChatMessage::system("system"),
        ChatMessage::user("Archive the docs; the mapping must be kept"),
    ];
    for i in 0..60 {
        msgs.push(ChatMessage::assistant(format!("step {i}")));
        msgs.push(ChatMessage::tool(
            format!("t{i}"),
            "run_shell".to_string(),
            "error: command failed".to_string(),
        ));
    }
    let out = compact_messages(&msgs, 4_000, 8, CompactLevel::Auto);
    let text = out
        .messages
        .iter()
        .find(|m| m.content.starts_with(COMPACT_MARKER))
        .map(|m| m.content.clone())
        .expect("compaction must leave a checkpoint message");
    let sections = checkpoint_sections(&text);
    let want: Vec<String> = CHECKPOINT_SECTIONS.iter().map(|s| s.to_string()).collect();
    assert_eq!(sections, want, "checkpoint lost a section in a real round");
}
