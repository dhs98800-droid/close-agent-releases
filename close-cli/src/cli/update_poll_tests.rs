use super::{update_poll_decision, UpdatePoll};
use std::time::Duration;

#[test]
fn a_non_busy_state_never_waits_forever() {
    // An error is surfaced for every state.
    assert_eq!(
        update_poll_decision("available", "disk full", false, Duration::ZERO),
        UpdatePoll::Failed("the update failed: disk full".to_string())
    );
    // Once progress was seen, dropping back to a non-busy state is a
    // stop/failure immediately.
    for st in [
        "available",
        "idle",
        "checking",
        "healthy",
        "relaunching",
        "",
    ] {
        assert!(
            matches!(
                update_poll_decision(st, "", true, Duration::from_millis(1)),
                UpdatePoll::Failed(_)
            ),
            "state {st:?} with no error must fail once the download had started"
        );
        // Before any busy state, a non-busy state is only tolerated for
        // the short start grace, never for the whole hour.
        assert_eq!(
            update_poll_decision(st, "", false, Duration::from_millis(0)),
            UpdatePoll::Wait
        );
        assert!(matches!(
            update_poll_decision(st, "", false, Duration::from_secs(2)),
            UpdatePoll::Failed(_)
        ));
    }
    for st in ["downloading", "verifying", "staging"] {
        assert_eq!(
            update_poll_decision(st, "", true, Duration::ZERO),
            UpdatePoll::Wait
        );
    }
    assert_eq!(
        update_poll_decision("installing", "", true, Duration::ZERO),
        UpdatePoll::Installing
    );
}
