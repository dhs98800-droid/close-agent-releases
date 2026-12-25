use super::*;

/// P2-26: the "N completion claim(s) were refused" line counted only the
/// last six change entries, so later accepted/edited entries pushed earlier
/// refusals out of the window and the count under-reported (or vanished).
#[test]
fn p2_26_refused_completion_count_covers_the_whole_change_log() {
    let mut plan = Plan::new("p2-26");
    let pending = || TodoItem {
        content: "Run the tests".to_string(),
        status: TodoStatus::Pending,
    };
    let completed = || TodoItem {
        content: "Run the tests".to_string(),
        status: TodoStatus::Completed,
    };
    plan.apply(&PlanRequest {
        items: vec![pending()],
        reason: "initial plan".to_string(),
    })
    .expect("initial apply");
    for _ in 0..7 {
        let report = plan
            .apply(&PlanRequest {
                items: vec![completed()],
                reason: String::new(),
            })
            .expect("apply returns a report");
        assert!(!report.rejected.is_empty(), "the claim must be refused");
    }
    let block = plan.render_block();
    assert!(
        block.contains("7 completion claim(s) were refused"),
        "all seven refusals must be counted, not only the last six:\n{block}"
    );
}
