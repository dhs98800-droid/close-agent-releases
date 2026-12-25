use super::*;

#[test]
fn an_overflow_reply_is_never_retried_as_a_transient_fault() {
    for msg in [
        "BadRequest: prompt is too long: 210000 tokens",
        "input token count exceeds the maximum for this model",
        "上下文超出模型窗口",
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
