use super::*;
use crate::provider::ModelToolCall;

/// v3.0.6 (P1): the ladder measures CONTENT characters, but the budget
/// handed to it was scaled by the whole transcript's token count — which
/// includes tool-call arguments the ladder cannot see and nothing can
/// shrink. The arguments were charged twice, and the ladder picked a deeper
/// rung than the round needed.
#[test]
fn the_ladder_budget_charges_the_arguments_that_never_shrink() {
    let body = "x".repeat(100_000);
    let msgs = vec![
        ChatMessage::system("SYS"),
        ChatMessage::user("\u{5f52}\u{6863} docs\u{ff0c}\u{5fc5}\u{987b}\u{4fdd}\u{7559}\u{6620}\u{5c04}"),
        ChatMessage::assistant_with_tools(
            String::new(),
            vec![ModelToolCall {
                id: "c1".to_string(),
                name: "write_file".to_string(),
                arguments: serde_json::json!({ "path": "/repo/a.rs", "content": body }),
                signature: None,
            }],
        ),
        ChatMessage::tool("c1".to_string(), "write_file".to_string(), "ok".to_string()),
    ];
    let window = 30_000usize;
    let content_tokens: usize = msgs
        .iter()
        .map(|m| count_tokens_for_budget(&m.content))
        .sum();
    let content_chars: usize = msgs.iter().map(|m| m.content.chars().count()).sum();
    let fixed = context_used_tokens(&msgs).saturating_sub(content_tokens);
    assert!(
        fixed > 20_000,
        "the fixture must carry a large unshrinkable part: {fixed}"
    );

    let budget_chars = ladder_budget_chars(&msgs, window);
    let implied = budget_chars as u128 * content_tokens as u128 / content_chars as u128;
    let implied = implied as usize + fixed;
    assert!(
        implied <= window + 64,
        "the budget lets the ladder keep more than fits: {implied} > {window}"
    );
    assert!(
        implied + 1_024 >= window,
        "the budget starves the ladder: {implied} of {window}"
    );

    // The old formula, for contrast: it charged the arguments twice.
    let old = window * content_chars / context_used_tokens(&msgs);
    assert!(
        budget_chars > old * 2,
        "old={old} new={budget_chars}: the arguments are still being charged twice"
    );
}

/// v3.0.6 (P1): a full decision ledger kept the twelve OLDEST decisions and
/// silently refused every new one, so the decisions taken after the twelfth
/// never reached the next fold.
#[test]
fn a_full_decision_ledger_keeps_the_newest_decisions() {
    let mut msgs = vec![ChatMessage::system("SYS")];
    for i in 0..(LEDGER_MAX_DECISIONS + 3) {
        msgs.push(ChatMessage::user(format!(
            "\u{51b3}\u{5b9a} {i}: \u{5fc5}\u{987b}\u{4fdd}\u{7559}\u{7b2c} {i} \u{6761}\u{6620}\u{5c04}"
        )));
    }
    let idx: Vec<usize> = (0..msgs.len()).collect();
    let text = checkpoint_summary(&msgs, &idx);
    let back = DecisionLedger::parse(&text);
    assert_eq!(back.decisions.len(), LEDGER_MAX_DECISIONS);
    assert!(
        back.decisions.iter().any(|d| d.contains("\u{7b2c} 14 \u{6761}")),
        "the newest decision was never recorded: {:?}",
        back.decisions
    );
    assert!(
        !back.decisions.iter().any(|d| d.contains("\u{7b2c} 0 \u{6761}")),
        "the oldest decision should be the one evicted: {:?}",
        back.decisions
    );
}
