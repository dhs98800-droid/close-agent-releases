use super::*;

/// v3.1.2 (P2-16): {"error":"..."} is not an SseResponse shape; it used to
/// be skipped before frame_error was recorded, so [DONE] produced Ok.
#[test]
fn p2_16_string_error_frame_fails_the_stream_instead_of_being_skipped() {
    let mut acc = SseAccumulator::default();
    acc.push_line(r#"data: {"error":"upstream rate limit reached"}"#);
    acc.push_line("data: [DONE]");
    let failure = acc
        .finish()
        .expect_err("a string-shaped error frame is a failed stream, not an empty Ok");
    assert!(
        failure.message.contains("upstream rate limit reached"),
        "the provider's message was lost: {}",
        failure.message
    );
}
