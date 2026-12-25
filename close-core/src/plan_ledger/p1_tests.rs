use super::*;

fn item(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        content: content.to_string(),
        status,
    }
}

fn apply(plan: &mut Plan, items: Vec<TodoItem>) -> ApplyReport {
    let req = PlanRequest {
        items,
        reason: "the patch step had to be split".to_string(),
    };
    plan.apply(&req).expect("a reasoned edit is never refused")
}

/// Only the SPELLING of the step changed; the evidence it earned must stay.
#[test]
fn a_case_only_edit_keeps_the_evidence() {
    let mut plan = Plan::new("p1-case");
    apply(
        &mut plan,
        vec![item("Edit /repo/src/lib.rs", TodoStatus::Pending)],
    );
    plan.push_action(
        ActionKind::FileChanged,
        "write_file",
        "/repo/src/lib.rs",
        true,
        "modified",
    );
    let first = apply(
        &mut plan,
        vec![item("Edit /repo/src/lib.rs", TodoStatus::Completed)],
    );
    assert_eq!(first.progress.done, 1, "the fixture must earn a tick first");

    // The model re-sends the same step in lower case. Before 3.0.6 this was
    // a NEW step: evidence gone, status back to in progress.
    let again = apply(
        &mut plan,
        vec![item("edit /repo/src/lib.rs", TodoStatus::Completed)],
    );
    assert_eq!(again.progress.done, 1, "a case-only edit lost the tick");
    assert_eq!(plan.items.len(), 1, "it must still be ONE step");
    assert!(!plan.items[0].evidence.is_empty(), "evidence was dropped");
    assert_eq!(plan.items[0].status, TodoStatus::Completed);
    assert_eq!(
        plan.items[0].content, "edit /repo/src/lib.rs",
        "the newest wording wins"
    );
}

/// Adding a step must not invalidate the actions already taken for the
/// steps around it.
#[test]
fn adding_a_step_does_not_invalidate_actions_already_taken() {
    let mut plan = Plan::new("p1-watermark");
    apply(
        &mut plan,
        vec![item("Write /repo/src/a.rs", TodoStatus::Pending)],
    );
    plan.push_action(
        ActionKind::FileChanged,
        "write_file",
        "/repo/src/a.rs",
        true,
        "created",
    );
    // The model splits the NEXT step, so the list grows and the untouched one
    // is re-sent exactly as it was.
    apply(
        &mut plan,
        vec![
            item("Write /repo/src/a.rs", TodoStatus::Pending),
            item("Write /repo/src/b.rs", TodoStatus::Pending),
        ],
    );
    let report = apply(
        &mut plan,
        vec![
            item("Write /repo/src/a.rs", TodoStatus::Completed),
            item("Write /repo/src/b.rs", TodoStatus::Pending),
        ],
    );
    assert!(
        report.rejected.is_empty(),
        "re-sending the list voided the actions already taken: {:?}",
        report.rejected
    );
    assert_eq!(report.progress.done, 1);
}

/// A read is not an edit.
#[test]
fn a_read_cannot_back_an_edit() {
    let mut plan = Plan::new("p1-read");
    apply(
        &mut plan,
        vec![item("Edit /repo/src/lib.rs", TodoStatus::Pending)],
    );
    plan.push_action(
        ActionKind::ReadBack,
        "read_file",
        "/repo/src/lib.rs",
        true,
        "read",
    );
    let report = apply(
        &mut plan,
        vec![item("Edit /repo/src/lib.rs", TodoStatus::Completed)],
    );
    assert_eq!(report.progress.done, 0, "a read ticked an edit");
    assert!(!report.rejected.is_empty(), "the claim must be refused");
    // v3.1.1: the pending item stays pending; refusal never promotes it.
    assert_eq!(plan.items[0].status, TodoStatus::Pending);
    assert_eq!(plan.progress().in_progress, 0);
}

/// The step being worked on has to be in the block the model re-reads.
#[test]
fn the_in_progress_step_is_in_the_injected_block() {
    let mut plan = Plan::new("p1-block");
    let mut items: Vec<TodoItem> = (0..20)
        .map(|i| item(&format!("step {i}"), TodoStatus::Pending))
        .collect();
    items[18].status = TodoStatus::InProgress;
    apply(&mut plan, items);
    let block = plan.render_block();
    assert!(
        block.contains("step 18"),
        "the live step is missing from the injected block:\n{block}"
    );
    assert!(
        block.contains("[>]"),
        "the in-progress mark is missing:\n{block}"
    );
    assert!(
        block.contains("1 in progress"),
        "the block does not say anything is in progress:\n{block}"
    );
}

/// A pruned evidence window must say so, not claim nothing happened.
#[test]
fn a_pruned_evidence_window_is_not_reported_as_nothing_happened() {
    let mut plan = Plan::new("p1-pruned");
    apply(&mut plan, vec![item("Run the tests", TodoStatus::Pending)]);
    plan.push_action(
        ActionKind::CommandOk,
        "cargo_exec",
        "cargo test",
        true,
        "exit_code=0",
    );
    for i in 0..(MAX_ACTIONS + 40) {
        plan.push_action(
            ActionKind::CommandFailed,
            "cargo_exec",
            &format!("cargo test --test t{i}"),
            false,
            "exit_code=1",
        );
    }
    assert!(
        plan.actions.iter().all(|a| a.seq != 1),
        "the good action must be pruned"
    );
    let report = apply(
        &mut plan,
        vec![item("Run the tests", TodoStatus::Completed)],
    );
    assert!(!report.rejected.is_empty(), "the claim must be refused");
    assert!(
        report.rejected[0].contains("pruned"),
        "the refusal claims nothing happened although the window was pruned: {}",
        report.rejected[0]
    );
}
