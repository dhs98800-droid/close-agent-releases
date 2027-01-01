use super::*;
use crate::provider::ModelToolCall;

fn call(id: &str, name: &str) -> ModelToolCall {
    ModelToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: serde_json::json!({ "path": format!("/tmp/{id}.rs") }),
        signature: None,
    }
}

/// A transcript with real call/result pairs, long enough to need work.
fn paired_transcript(rounds: usize, body: usize) -> Vec<ChatMessage> {
    let mut msgs = vec![
        ChatMessage::system("SYS: archive the docs"),
        ChatMessage::user("\u{5f52}\u{6863} docs\u{ff0c}\u{5fc5}\u{987b}\u{4fdd}\u{7559}\u{6620}\u{5c04}"),
    ];
    for i in 0..rounds {
        let id = format!("c{i}");
        msgs.push(ChatMessage::assistant_with_tools(
            "",
            vec![call(&id, "read_file")],
        ));
        msgs.push(ChatMessage::tool(id, "read_file", "row ".repeat(body)));
    }
    msgs.push(ChatMessage::assistant("done"));
    msgs
}

/// Every announced call is answered, and no result is orphaned.
fn assert_pairs_whole(messages: &[ChatMessage]) {
    use std::collections::HashSet;
    let mut announced: HashSet<&str> = HashSet::new();
    for m in messages {
        if m.role == crate::provider::Role::Tool {
            let id = m
                .tool_call_id
                .as_deref()
                .expect("a tool message must carry the id it answers");
            assert!(announced.contains(id), "orphan tool result for {id}");
        }
        for c in &m.tool_calls {
            announced.insert(c.id.as_str());
        }
    }
    let results: HashSet<&str> = messages
        .iter()
        .filter(|m| m.role == crate::provider::Role::Tool)
        .filter_map(|m| m.tool_call_id.as_deref())
        .collect();
    for m in messages {
        for c in &m.tool_calls {
            assert!(
                results.contains(c.id.as_str()),
                "call {} has no result",
                c.id
            );
        }
    }
}

#[test]
fn the_selected_ladder_rung_is_reported() {
    let msgs = paired_transcript(60, 120);
    let (out, report) = compact_messages_with_report(&msgs, 2_000, 8, CompactLevel::Auto);
    assert!(
        out.messages.len() < msgs.len(),
        "the round must fold something"
    );
    assert_ne!(
        report.ladder_level, "none",
        "an over-budget transcript cannot stop at rung 1"
    );
    assert!(
        report
            .summary()
            .contains(&format!("compaction[{}]", report.ladder_level)),
        "the rung must be in the report line: {}",
        report.summary()
    );
    assert!(
        report.folded() > 0,
        "the report must count what the checkpoint stands for"
    );
}

#[test]
fn tool_pairs_stay_whole_through_a_round() {
    let msgs = paired_transcript(40, 200);
    let (out, _) = compact_messages_with_report(&msgs, 1_500, 8, CompactLevel::Auto);
    assert_pairs_whole(&out.messages);
    assert!(
        out.messages.len() > 1,
        "a round must leave a usable transcript"
    );
}

#[test]
fn a_round_never_grows_the_transcript() {
    let msgs = paired_transcript(50, 160);
    let before = transcript_tokens(&msgs);
    let (out, report) = compact_messages_with_report(&msgs, 1_000, 8, CompactLevel::Auto);
    assert_eq!(report.tokens_before, before);
    assert!(
        report.tokens_after <= before,
        "compaction grew the transcript: {before} -> {}",
        report.tokens_after
    );
    assert!(transcript_tokens(&out.messages) <= before);
}

#[test]
fn the_checkpoint_keeps_all_eight_sections_in_order() {
    let msgs = paired_transcript(45, 180);
    let (out, _) = compact_messages_with_report(&msgs, 1_200, 8, CompactLevel::Auto);
    let checkpoint = out
        .messages
        .iter()
        .find(|m| m.content.starts_with(COMPACT_MARKER))
        .expect("a round that folds must leave a checkpoint");
    let want: Vec<String> = CHECKPOINT_SECTIONS.iter().map(|s| s.to_string()).collect();
    assert_eq!(checkpoint_sections(&checkpoint.content), want);
}

#[test]
fn an_empty_transcript_is_a_no_op() {
    for level in [CompactLevel::Auto, CompactLevel::Reset] {
        let (out, report) = compact_messages_with_report(&[], 4_000, 8, level);
        assert!(out.messages.is_empty(), "an empty input must stay empty");
        assert_eq!(report.ladder_level, "none");
        assert_eq!(report.folded(), 0);
        assert_eq!(report.tokens_after, 0);
    }
}

#[test]
fn a_zero_budget_round_does_not_panic() {
    let msgs = paired_transcript(6, 40);
    for level in [CompactLevel::Auto, CompactLevel::Reset] {
        let (out, report) = compact_messages_with_report(&msgs, 0, 8, level);
        assert_pairs_whole(&out.messages);
        assert!(!report.ladder_fits, "nothing can fit a zero budget");
        let _ = report.summary();
    }
}

#[test]
fn one_oversized_message_is_reported_not_hidden() {
    let msgs = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("x".repeat(120_000)),
    ];
    let (out, report) = compact_messages_with_report(&msgs, 2_000, 8, CompactLevel::Auto);
    assert!(!out.messages.is_empty(), "the question must survive");
    assert!(
        !report.ladder_fits && report.ladder_overflow_chars > 0,
        "the ladder must report the overflow it may not cut: {}",
        report.summary()
    );
    // Requirement 2: no new failure path — the existing request bound still
    // trims what compaction cannot.
    let mut request = out.messages.clone();
    assert!(
        fit_request_to_window(&mut request, 2_000),
        "the existing request bound must still apply"
    );
}

#[test]
fn a_reset_pins_no_more_than_an_auto_round() {
    let msgs = paired_transcript(30, 600);
    let (auto, auto_report) = compact_messages_with_report(&msgs, 4_000, 8, CompactLevel::Auto);
    let (reset, reset_report) = compact_messages_with_report(&msgs, 4_000, 8, CompactLevel::Reset);
    assert!(auto_report.folded() + auto.truncated > 0);
    assert!(reset_report.folded() + reset.truncated > 0);
    assert!(
        reset.kept <= auto.kept,
        "a smaller budget must not pin more: auto={} reset={}",
        auto.kept,
        reset.kept
    );
    assert!(
        reset_report.tokens_after <= 2_000,
        "a reset must fit half the window: {}",
        reset_report.tokens_after
    );
}
