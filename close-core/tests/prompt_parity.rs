//! v1.0.104 — prompt/parser parity.
//!
//! The audit's **C-02** was not a parser bug in isolation: three layers
//! disagreed. The prompt said "your last line", the manual said "alone on the
//! final line", and the parser matched the six characters ANYWHERE. A model
//! that quoted the protocol settled the run.
//!
//! These tests read the literal out of `prompts::DONE_CONTRACT` — the text the
//! model is actually shown — and assert that the parser accepts exactly that
//! literal and rejects every near-miss. Prompt drift becomes a test failure
//! instead of a silent premature termination.

use close_core::verdict::{completion_verdict, CompletionVerdict};
use close_core::prompts::DONE_CONTRACT;

/// The marker literal extracted from the contract text the model sees.
///
/// The contract is prose, so the literal is located by shape: the first
/// bracketed token of the paragraph that names the LAST line.
fn contract_literal() -> String {
    let line = DONE_CONTRACT
        .lines()
        .find(|l| l.to_lowercase().contains("last non-empty line") || l.to_lowercase().contains("last line"))
        .expect("the contract must state where the marker goes");
    let start = line.find('[').expect("the contract must quote the marker literal");
    let end = line[start..].find(']').expect("the contract must close the marker literal") + start;
    line[start..=end].to_string()
}

#[test]
fn the_contract_quotes_the_marker_the_parser_accepts() {
    let literal = contract_literal();
    assert_eq!(literal, "[DONE]", "the contract must quote the exact literal");
    assert_eq!(
        completion_verdict(&format!("work is done\n{literal}")),
        CompletionVerdict::Done,
        "the literal the prompt shows must settle the turn"
    );
}

#[test]
fn the_other_terminal_verdicts_are_accepted() {
    assert_eq!(completion_verdict("x\n[FAILED]"), CompletionVerdict::Failed);
    assert_eq!(completion_verdict("x\n[BLOCKED]"), CompletionVerdict::Blocked);
}

#[test]
fn a_failed_or_blocked_marker_is_not_done() {
    // The two "I could not finish" verdicts must never be mistaken for a
    // successful settle — that is what makes an honest report possible.
    for text in ["x\n[FAILED]", "x\n[BLOCKED]"] {
        assert_ne!(completion_verdict(text), CompletionVerdict::Done, "must not be Done: {text:?}");
        assert_ne!(completion_verdict(text), CompletionVerdict::None, "must be a verdict: {text:?}");
    }
}

#[test]
fn every_near_miss_is_rejected() {
    // The three forms the audit calls out, plus the padding game.
    for text in [
        "the task is [done]",
        "I will now output [DONE] as instructed.",
        "[DONE] at the start",
        "text [DONE] more text",
        "done here [d o n e]",
        "no marker at all",
    ] {
        assert_eq!(
            completion_verdict(text),
            CompletionVerdict::None,
            "must NOT settle: {text:?}"
        );
    }
}

#[test]
fn the_marker_may_be_padded_or_full_width() {
    // BPE padding, case, trailing period and full-width brackets are all the
    // same token — a model should never burn a round for those.
    for text in [
        "[DONE]",
        "[done]",
        "  [DONE]  ",
        "[ DONE ]",
        "[D O N E]",
        "[DONE].",
        "\u{ff3b}DONE\u{ff3d}",
        "\u{3010}DONE\u{3011}",
        "summary line\n\n[DONE]\n\n",
    ] {
        assert_eq!(
            completion_verdict(text),
            CompletionVerdict::Done,
            "must settle: {text:?}"
        );
    }
}

#[test]
fn the_marked_limitation_is_shared_by_every_layer() {
    assert!(!DONE_CONTRACT.to_lowercase().contains("verified"), "DONE_CONTRACT must not promise verified");
    assert!(close_core::prompt_pack::NORMAL_PROMPT.contains(DONE_CONTRACT), "normal.md must embed DONE_CONTRACT verbatim");
    // The manual and the prompt must not disagree about placement: the manual
    // is rendered into the same prompt, so a difference here is a real bug in
    // what the model reads.
    let manual = close_core::manual::manual_rendered();
    let lower = manual.to_lowercase();
    assert!(
        lower.contains("last non-empty line") || lower.contains("final line"),
        "the manual must state the marker's placement"
    );
    assert!(
        lower.contains("alone"),
        "the manual must say the marker stands alone on its line"
    );
    assert!(
        !lower.contains("anywhere in your reply"),
        "the manual must not promise a looser grammar than the parser"
    );
}
