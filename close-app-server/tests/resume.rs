//! P2: resume replays exactly the missing suffix; only ring overflow resyncs.
mod support;
use std::sync::Arc;
use close_app_server::SessionState;
use support::*;
#[tokio::test]
async fn resume_replays_the_missing_suffix_and_only_an_overflow_resyncs() {
    let state = fresh();
    let _ = run(
        state.clone(),
        Burst { count: 20 },
        vec![hello(None, 1), start("t-1", None), shutdown()],
    )
    .await;
    // turn_started=1, twenty deltas=2..21, turn_finished=22.
    let (missing, _, _) = run(
        state.clone(),
        Burst { count: 20 },
        vec![hello(Some("rs-1"), 1), resume("t-1", 5, Some("rs-1")), shutdown()],
    )
    .await;
    assert_eq!(
        seqs(&missing, "t-1"),
        (6..=22).collect::<Vec<u64>>(),
        "exactly the missing suffix: no duplicates, no gaps"
    );
    assert!(acks(&missing)
        .iter()
        .any(|(id, command, _)| id.as_deref() == Some("rs-1") && command == "resume"));
    // Asking again from a later point never re-sends what the client has.
    let (tail, _, _) = run(
        state.clone(),
        Burst { count: 20 },
        vec![hello(None, 1), resume("t-1", 21, None), shutdown()],
    )
    .await;
    assert_eq!(seqs(&tail, "t-1"), vec![22]);
    // A ring too small for the request must say so instead of hiding the hole.
    let small = Arc::new(SessionState::new(5));
    let _ = run(
        small.clone(),
        Burst { count: 20 },
        vec![hello(None, 1), start("t-1", None), shutdown()],
    )
    .await;
    let (overflow, _, _) = run(
        small.clone(),
        Burst { count: 20 },
        vec![hello(None, 1), resume("t-1", 1, None), shutdown()],
    )
    .await;
    assert_eq!(errors(&overflow)[0].0, "resync_needed");
    let (unknown, _, _) = run(
        fresh(),
        Burst { count: 1 },
        vec![hello(None, 1), resume("never", 0, None), shutdown()],
    )
    .await;
    assert_eq!(errors(&unknown)[0].0, "unknown_turn");
}