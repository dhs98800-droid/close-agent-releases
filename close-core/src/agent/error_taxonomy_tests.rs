use super::*;

#[test]
fn an_overflow_reply_is_never_retried_as_a_transient_fault() {
    for msg in [
        "BadRequest: prompt is too long: 210000 tokens",
        "input token count exceeds the maximum for this model",
        "\u{4e0a}\u{4e0b}\u{6587}\u{8d85}\u{51fa}\u{6a21}\u{578b}\u{7a97}\u{53e3}",
    ] {
        assert!(
            crate::provider_error::is_context_overflow(msg),
            "the shared overflow classifier must see it: {msg}"
        );
        assert!(!is_retryable_turn_error(msg), "retrying cannot help: {msg}");
    }
    // A timeout that merely mentions context stays retryable.
    assert!(is_retryable_turn_error("context deadline exceeded"));
}
