//! P4: the unified error model, with one fixture per typical refusal.
//!
//! SRV-006: four fixtures, four REAL comparisons. The old version compared only
//! two of them against the path that produces them; the third was built by hand
//! from the same constructor it was supposed to check, and the fourth compared
//! the code string and nothing else, so a wrong hint or a flipped retryable flag
//! in a fixture could not fail the test.

mod support;

use close_app_server::{
    negotiate, ApprovalDecision, ClientMessage, ErrorCode, IgnoreCommands, ProtocolVersion,
    ServerMessage,
};
use support::*;

fn fixture(name: &str) -> ServerMessage {
    let path = format!("{}/tests/fixtures/errors/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("valid error")
}

fn fields(message: &ServerMessage) -> (String, bool, Option<String>) {
    match message {
        ServerMessage::Error {
            code,
            retryable,
            hint,
            ..
        } => (code.clone(), *retryable, hint.clone()),
        other => panic!("expected an error, got {other:?}"),
    }
}

#[tokio::test]
async fn four_error_fixtures_match_the_real_paths() {
    let cases = [
        "version_mismatch.json",
        "unknown_command.json",
        "approval_expired.json",
        "unknown_turn.json",
    ];
    // Every fixture must agree with the catalog the server actually sends: the
    // code, the machine-readable retriable flag and the hint all come from
    // ErrorCode, so a fixture that drifts from the table fails here.
    for name in cases {
        let (code, retryable, hint) = fields(&fixture(name));
        let parsed = ErrorCode::from_wire(&code);
        assert_eq!(parsed.as_str(), code, "{name}: {code} is not in the catalog");
        assert_eq!(
            parsed.retriable(),
            retryable,
            "{name}: retriable disagrees with the catalog"
        );
        assert_eq!(
            parsed.hint(),
            hint.as_deref(),
            "{name}: the hint must be the catalog hint"
        );
    }

    // 1) version_mismatch - the handshake itself.
    let mismatch = negotiate(ProtocolVersion::new(2, 0))
        .expect_err("major mismatch")
        .into_message();
    assert_eq!(fields(&mismatch), fields(&fixture("version_mismatch.json")));

    // 2) unknown_command - a real unknown frame through the real loop.
    let (unknown, _, _) = run(
        fresh(),
        IgnoreCommands,
        vec![hello(None, 1), ClientMessage::Unknown, shutdown()],
    )
    .await;
    let (code, retryable, hint, _) = errors(&unknown).remove(0);
    assert_eq!(
        (code, retryable, hint),
        fields(&fixture("unknown_command.json"))
    );

    // 3) approval_expired - an answer that arrives after the deadline, through
    // the real server. The old test constructed this error itself, so it could
    // not fail when the server stopped sending it (which is exactly what was
    // happening: the late answer was acked as accepted).
    let state = fresh();
    assert!(state.request_approval("ap-fixture", "t-fixture", "run_shell", now_ms(), 0));
    let (late, _, _) = run(
        state,
        support::Scripted::new(fresh()),
        vec![
            hello(None, 1),
            approve("ap-fixture", ApprovalDecision::AllowOnce),
            shutdown(),
        ],
    )
    .await;
    let expired = errors(&late)
        .into_iter()
        .find(|(code, ..)| code == "approval_expired")
        .unwrap_or_else(|| panic!("the server must send approval_expired, got {late:?}"));
    assert_eq!(
        (expired.0, expired.1, expired.2),
        fields(&fixture("approval_expired.json"))
    );

    // 4) unknown_turn - a resume for a turn this session never started. All
    // three fields, not just the code.
    let (missing, _, _) = run(
        fresh(),
        IgnoreCommands,
        vec![hello(None, 1), resume("never", 0, None), shutdown()],
    )
    .await;
    let (code, retryable, hint, _) = errors(&missing).remove(0);
    assert_eq!(
        (code, retryable, hint),
        fields(&fixture("unknown_turn.json"))
    );
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
