//! v1.0.104 — the vendor behaviour table's contract.
//!
//! The registry in `close-core/src/vendors.rs` used to describe only the
//! THINKING dialect, so every vendor was handled with the generic OpenAI
//! rules: MiniMax lost its tool calls, `max_tokens` was mistaken for a
//! finished answer, and MiniMax's "1002 = rate limited" was treated as a
//! permanent failure. The behaviour table (`VendorWire`) is where a vendor
//! declares all of that — these tests pin the contract so a new vendor cannot
//! silently fall back to the generic behaviour.

use close_core::openai_provider::{is_vendor_retryable, normalized_finish_reason_for};
use close_core::provider::StopReason;
use close_core::vendors::{wire_for, wire_for_model};

/// Every vendor in the registry must resolve to a usable behaviour row.
///
/// A vendor with no special behaviour gets the generic row — that is fine —
/// but the row must exist, be complete, and carry the shared stop-reason
/// aliases (otherwise a truncated reply is presented as a finished one).
#[test]
fn every_vendor_resolves_to_a_usable_wire() {
    for v in close_core::vendors::VENDORS {
        let w = wire_for(v.id);
        assert!(
            !w.stop_reason_aliases.is_empty(),
            "vendor {} has no stop-reason aliases: a truncated reply would look finished",
            v.id
        );
        assert!(
            w.permanent_status_codes
                .iter()
                .all(|c| !w.retryable_status_codes.contains(c)),
            "vendor {} lists the same code as retryable and permanent",
            v.id
        );
    }
}

/// MiniMax declares the behaviour the audit found missing.
#[test]
fn minimax_declares_its_own_behaviour() {
    let w = wire_for("minimax");
    assert!(
        w.retryable_status_codes.contains(&1002),
        "MiniMax 1002 (rate limited) must be retryable"
    );
    assert!(
        w.permanent_status_codes.contains(&1004),
        "MiniMax 1004 (bad key) must be permanent"
    );
    assert!(
        w.permanent_status_codes.contains(&1008),
        "MiniMax 1008 (no balance) must be permanent"
    );
    assert!(
        w.reasoning_in_content,
        "MiniMax puts its reasoning inside the assistant content"
    );
    assert!(
        w.echoes_reasoning,
        "MiniMax wants its reasoning echoed back once tools are in play"
    );
    assert!(
        w.stop_reason_aliases.contains(&"max_tokens"),
        "MiniMax spells the output limit max_tokens"
    );
}

/// DeepSeek's reasoning echo is declared, not hard-coded in the agent.
#[test]
fn deepseek_echoes_its_reasoning() {
    let w = wire_for("deepseek");
    assert!(w.echoes_reasoning, "DeepSeek 400s without a reasoning echo");
}

/// MiniMax's rate limit is retryable; its key and balance errors are not.
#[test]
fn minimax_status_codes_classify_correctly() {
    assert!(
        is_vendor_retryable("minimax", r#"{"base_resp":{"status_code":1002,"status_msg":"rate limit"}}"#),
        "MiniMax 1002 must be retryable"
    );
    assert!(
        is_vendor_retryable("minimax", r#"{"code":1002}"#),
        "the code shape must classify the same way"
    );
    assert!(
        !is_vendor_retryable("minimax", r#"{"base_resp":{"status_code":1004}}"#),
        "MiniMax 1004 must be permanent"
    );
    assert!(
        !is_vendor_retryable("minimax", r#"{"base_resp":{"status_code":1008}}"#),
        "MiniMax 1008 must be permanent"
    );
    assert!(
        !is_vendor_retryable("openai", r#"{"base_resp":{"status_code":1002}}"#),
        "a code that belongs to another vendor must not classify this one"
    );
}

/// Every vendor's spelling of "the output limit was reached" normalises to
/// `Length`, so the auto-continue fires.
#[test]
fn stop_reason_aliases_normalise_to_length() {
    for raw in ["length", "max_tokens", "max_output_tokens", "token_limit", "truncated"] {
        assert_eq!(
            normalized_finish_reason_for("minimax", Some(raw)),
            StopReason::Length,
            "MiniMax must treat {raw} as a truncated turn"
        );
        assert_eq!(
            normalized_finish_reason_for("", Some(raw)),
            StopReason::Length,
            "the generic vendor must treat {raw} as a truncated turn"
        );
    }
    assert_eq!(
        normalized_finish_reason_for("minimax", Some("stop")),
        StopReason::Stop
    );
    assert_eq!(
        normalized_finish_reason_for("minimax", None),
        StopReason::Stop
    );
}

/// A relay serving a MiniMax model keeps MiniMax's dialect: the MODEL id is
/// the stronger signal, because a relay's host says nothing about the vendor
/// behind it.
#[test]
fn a_relay_serving_minimax_keeps_the_minimax_dialect() {
    let w = wire_for_model("MiniMax-M2", "api.openrouter.ai");
    assert!(
        w.retryable_status_codes.contains(&1002),
        "a relay serving MiniMax must keep MiniMax's error codes"
    );
    assert!(
        w.reasoning_in_content,
        "a relay serving MiniMax must keep MiniMax's reasoning dialect"
    );
}

/// A DeepSeek model behind a relay keeps DeepSeek's reasoning echo.
#[test]
fn a_relay_serving_deepseek_keeps_the_echo() {
    let w = wire_for_model("deepseek-chat", "api.siliconflow.cn");
    assert!(w.echoes_reasoning);
}

/// An unknown model on an unknown host gets the generic behaviour — never a
/// panic and never a wrong dialect.
#[test]
fn an_unknown_pair_resolves_to_the_generic_behaviour() {
    let w = wire_for_model("some-unreleased-model", "example.invalid");
    assert!(!w.echoes_reasoning);
    assert!(!w.reasoning_in_content);
    assert!(w.retryable_status_codes.is_empty());
    assert!(!w.stop_reason_aliases.is_empty());
}
