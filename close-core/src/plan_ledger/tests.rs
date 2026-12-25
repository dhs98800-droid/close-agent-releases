use super::*;

fn req(items: &[(&str, TodoStatus)], reason: &str) -> PlanRequest {
    PlanRequest {
        items: items
            .iter()
            .map(|(c, s)| TodoItem {
                content: (*c).to_string(),
                status: *s,
            })
            .collect(),
        reason: reason.to_string(),
    }
}

fn plan(tag: &str) -> Plan {
    Plan::new(&format!("test-plan-{tag}"))
}

#[test]
fn a_completion_without_evidence_is_refused_and_stays_in_progress() {
    let mut p = plan("noev");
    p.apply(&req(
        &[
            ("edit src/lib.rs", TodoStatus::InProgress),
            ("write the docs", TodoStatus::Pending),
        ],
        "",
    ))
    .unwrap();
    let report = p
        .apply(&req(
            &[
                ("edit src/lib.rs", TodoStatus::Completed),
                ("write the docs", TodoStatus::Completed),
            ],
            "",
        ))
        .unwrap();
    assert_eq!(
        report.progress.done, 0,
        "no tick may be granted without evidence"
    );
    assert_eq!(report.progress.percent, 0);
    assert_eq!(report.rejected.len(), 2, "both claims must be named");
    assert!(report.rejected[0].contains("no action since this step started"));
    assert_eq!(p.items[0].status, TodoStatus::InProgress);
    assert!(p.items[0].note.contains("rejected"));
    assert!(p.changes.iter().any(|c| c.kind == "completion_rejected"));
}

#[test]
fn a_completion_backed_by_a_real_action_is_accepted() {
    let mut p = plan("ev");
    p.apply(&req(&[("edit src/lib.rs", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "apply_patch",
        "/repo/src/lib.rs",
        true,
        "modified",
    );
    let report = p
        .apply(&req(&[("edit src/lib.rs", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(report.progress.done, 1);
    assert_eq!(report.progress.total, 1);
    assert_eq!(report.progress.percent, 100);
    assert!(p.items[0].evidence[0].target.contains("lib.rs"));
    assert!(report.render.contains("evidence: apply_patch changed"));
}

#[test]
fn evidence_from_before_the_step_started_does_not_count() {
    let mut p = plan("stale");
    p.push_action(
        ActionKind::CommandOk,
        "run_shell",
        "cargo check",
        true,
        "exit_code=0",
    );
    p.apply(&req(&[("run cargo check", TodoStatus::InProgress)], ""))
        .unwrap();
    let report = p
        .apply(&req(&[("run cargo check", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(
        report.progress.done, 0,
        "an old pass must not be borrowed by a step that started later"
    );
    p.push_action(
        ActionKind::CommandOk,
        "run_shell",
        "cargo check",
        true,
        "exit_code=0",
    );
    let report = p
        .apply(&req(&[("run cargo check", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(report.progress.done, 1);
}

#[test]
fn a_verify_step_is_not_satisfied_by_a_file_write() {
    let mut p = plan("kind");
    p.apply(&req(&[("run the tests", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "/repo/tests/it.rs",
        true,
        "created",
    );
    let report = p
        .apply(&req(&[("run the tests", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(report.progress.done, 0, "writing a test is not running it");
    p.push_action(
        ActionKind::CommandOk,
        "run_shell",
        "cargo test",
        true,
        "exit_code=0",
    );
    let report = p
        .apply(&req(&[("run the tests", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(report.progress.done, 1);
}

#[test]
fn a_failed_command_is_never_evidence() {
    let mut p = plan("failed");
    p.apply(&req(&[("run cargo check", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::CommandFailed,
        "run_shell",
        "cargo check",
        false,
        "exit_code=1",
    );
    let report = p
        .apply(&req(&[("run cargo check", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(
        report.progress.done, 0,
        "a non-zero exit is never verification"
    );
    assert!(
        report.rejected[0].contains("failed"),
        "{}",
        report.rejected[0]
    );
}

#[test]
fn progress_is_recomputed_after_an_item_is_added() {
    let mut p = plan("add");
    p.apply(&req(&[("one", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "a.txt",
        true,
        "created",
    );
    p.apply(&req(&[("one", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(p.progress().percent, 100);
    let report = p
        .apply(&req(
            &[("one", TodoStatus::Completed), ("two", TodoStatus::Pending)],
            "the work needed a second step",
        ))
        .unwrap();
    assert_eq!(report.progress.total, 2);
    assert_eq!(report.progress.done, 1);
    assert_eq!(report.progress.percent, 50);
    assert_eq!(p.changes.last().unwrap().kind, "plan_edited");
    assert!(p.changes.last().unwrap().reason.contains("second step"));
}

#[test]
fn a_structural_edit_without_a_reason_is_refused_and_changes_nothing() {
    let mut p = plan("reason");
    p.apply(&req(&[("one", TodoStatus::Pending)], "")).unwrap();
    let before = p.clone();
    let err = p
        .apply(&req(
            &[("one", TodoStatus::Pending), ("two", TodoStatus::Pending)],
            "   ",
        ))
        .unwrap_err();
    assert!(err.message.contains("STRUCTURE changed"), "{}", err.message);
    assert!(err.message.contains("reason field"));
    assert_eq!(p.items.len(), before.items.len(), "nothing applied");
    assert_eq!(p.revision, before.revision, "revision untouched");
}

#[test]
fn a_merge_and_a_removal_are_structural_too() {
    let mut p = plan("merge");
    p.apply(&req(
        &[
            ("patch a", TodoStatus::Pending),
            ("patch b", TodoStatus::Pending),
        ],
        "",
    ))
    .unwrap();
    assert!(p
        .apply(&req(&[("patch a and b together", TodoStatus::Pending)], ""))
        .is_err());
    let report = p
        .apply(&req(
            &[("patch a", TodoStatus::Pending)],
            "b was folded into a",
        ))
        .unwrap();
    assert_eq!(report.progress.total, 1);
    let last = p.changes.last().unwrap();
    assert_eq!(last.kind, "plan_edited");
    assert!(last.detail.contains("removed 1"), "{}", last.detail);
    assert!(p.changes.last().unwrap().reason.contains("folded"));
}

#[test]
fn reordering_requires_a_reason() {
    let mut p = plan("order");
    p.apply(&req(
        &[
            ("first", TodoStatus::Pending),
            ("second", TodoStatus::Pending),
        ],
        "",
    ))
    .unwrap();
    assert!(p
        .apply(&req(
            &[
                ("second", TodoStatus::Pending),
                ("first", TodoStatus::Pending)
            ],
            "",
        ))
        .is_err());
    let report = p
        .apply(&req(
            &[
                ("second", TodoStatus::Pending),
                ("first", TodoStatus::Pending),
            ],
            "second must run before first",
        ))
        .unwrap();
    assert!(report.structural.unwrap().contains("reordered"));
    assert_eq!(p.items[0].content, "second");
}

#[test]
fn cancelling_shrinks_the_denominator() {
    let mut p = plan("cancel");
    p.apply(&req(
        &[
            ("one", TodoStatus::InProgress),
            ("two", TodoStatus::Pending),
        ],
        "",
    ))
    .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "a.txt",
        true,
        "created",
    );
    p.apply(&req(
        &[("one", TodoStatus::Completed), ("two", TodoStatus::Pending)],
        "",
    ))
    .unwrap();
    assert_eq!(p.progress().percent, 50);
    p.apply(&req(
        &[
            ("one", TodoStatus::Completed),
            ("two", TodoStatus::Cancelled),
        ],
        "two is out of scope now",
    ))
    .unwrap();
    assert_eq!(p.progress().total, 1);
    assert_eq!(p.progress().percent, 100);
}

#[test]
fn a_new_item_can_never_arrive_completed() {
    let mut p = plan("newdone");
    p.apply(&req(&[("one", TodoStatus::Pending)], "")).unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "a.txt",
        true,
        "created",
    );
    let report = p
        .apply(&req(
            &[
                ("one", TodoStatus::Pending),
                ("brand new", TodoStatus::Completed),
            ],
            "added a step",
        ))
        .unwrap();
    assert_eq!(report.progress.done, 0);
    // v3.1.1: a brand-new item claimed completed and refused settles at
    // pending — it was never work in progress.
    assert_eq!(p.items[1].status, TodoStatus::Pending);
    assert_eq!(report.progress.in_progress, 0);
}

#[test]
fn the_prompt_block_is_bounded_and_states_the_rule() {
    let mut p = plan("block");
    let rows: Vec<TodoItem> = (0..30)
        .map(|i| TodoItem {
            content: format!("step number {i} with a fairly long description here"),
            status: TodoStatus::Pending,
        })
        .collect();
    p.apply(&PlanRequest {
        items: rows,
        reason: String::new(),
    })
    .unwrap();
    let block = p.render_block();
    assert!(block.starts_with("<plan-ledger"));
    assert!(block.ends_with("</plan-ledger>"));
    assert!(
        block.chars().count() <= PROMPT_BLOCK_MAX_CHARS + 32,
        "block grew to {} chars",
        block.chars().count()
    );
    assert!(block.contains("a tick needs evidence"));
    assert!(block.contains("more steps"), "the tail must be summarised");
}

#[test]
fn a_plan_round_trips_through_disk() {
    let id = format!("test-plan-disk-{}", std::process::id());
    let dir = std::env::temp_dir().join(format!("close-plan-ledger-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    TEST_LEDGER_DIR.with(|d| *d.borrow_mut() = Some(dir));
    let mut p = Plan::new(&id);
    p.apply(&req(&[("one", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "a.txt",
        true,
        "created",
    );
    p.apply(&req(&[("one", TodoStatus::Completed)], ""))
        .unwrap();
    store_plan(p.clone());
    {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.as_mut().unwrap().remove(&id);
    }
    let back = plan_for(&id).expect("plan must come back from disk");
    assert_eq!(back.progress().done, 1);
    assert_eq!(back.items[0].evidence.len(), 1);
    reset(&id);
}

/// The second save must REPLACE the first on disk, not leave it there.
///
/// This is the one platform difference this module has: rename-over is a
/// single call on Unix and a failure on Windows. The test is written for the
/// invariant, so it guards both.
#[test]
fn a_later_save_replaces_the_file_on_disk() {
    let id = format!("test-plan-replace-{}", std::process::id());
    let dir = std::env::temp_dir().join(format!("close-plan-replace-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    TEST_LEDGER_DIR.with(|d| *d.borrow_mut() = Some(dir));
    let mut p = Plan::new(&id);
    p.apply(&req(&[("one", TodoStatus::Pending)], "")).unwrap();
    store_plan(p.clone());
    let mut p2 = p.clone();
    p2.apply(&req(&[("one", TodoStatus::InProgress)], ""))
        .unwrap();
    store_plan(p2);
    let raw = std::fs::read_to_string(ledger_path(&id)).expect("the ledger file");
    assert!(
        raw.contains("in_progress"),
        "the file still holds the FIRST revision: {raw}"
    );
    let back = load_from_disk(&id).expect("the file must parse");
    assert_eq!(back.revision, 2, "disk must hold the latest revision");
    reset(&id);
}

#[test]
fn the_model_cannot_repoint_the_task_id_mid_turn() {
    let scope = TaskScope::install("the-real-task");
    assert_eq!(resolve_task("invented"), "the-real-task");
    drop(scope);
    assert_eq!(resolve_task(""), "default");
    assert_eq!(resolve_task("mine"), "mine");
}
