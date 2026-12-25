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

/// v3.1.2 (P2-23): a version-mismatched ledger was dropped from memory but
/// left at the ledger path; the next save overwrote the only copy.
#[test]
fn p2_23_version_mismatch_ledger_is_quarantined_before_a_new_plan_overwrites_it() {
    let id = format!("v312-p223-{}", std::process::id());
    let dir = std::env::temp_dir().join(format!("close-plan-p223-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    super::TEST_LEDGER_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));

    let mut p = Plan::new(&id);
    p.apply(&req(&[("old step", TodoStatus::Pending)], ""))
        .unwrap();
    store_plan(p);
    let path = ledger_path(&id);
    let raw = std::fs::read_to_string(&path).unwrap();
    let stale = raw.replacen("\"version\": 1", "\"version\": 999", 1);
    assert_ne!(raw, stale, "fixture must contain version 1: {raw}");
    std::fs::write(&path, &stale).unwrap();

    assert!(
        load_from_disk(&id).is_none(),
        "a mismatched ledger is not loaded"
    );
    let quarantine = path.with_extension("json.v999");
    assert!(
        quarantine.is_file(),
        "the old-version ledger was not quarantined before a new save: {:?}",
        std::fs::read_dir(&dir).map(|it| it
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect::<Vec<_>>())
    );
    assert!(
        !path.exists(),
        "the stale ledger still sits at the live path"
    );

    let mut p2 = Plan::new(&id);
    p2.apply(&req(&[("new step", TodoStatus::Pending)], ""))
        .unwrap();
    store_plan(p2);
    assert_eq!(
        std::fs::read_to_string(&quarantine).unwrap(),
        stale,
        "the next save overwrote the quarantined ledger"
    );
    reset(&id);
    super::TEST_LEDGER_DIR.with(|d| *d.borrow_mut() = None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// v3.1.2 (P2-24): regressed/rejected steps kept stale evidence, which the
/// render showed instead of the "completion claim rejected" note.
#[test]
fn p2_24_regressed_or_rejected_step_does_not_hide_its_note_behind_stale_evidence() {
    let mut p = Plan::new(&format!("v312-p224-{}", std::process::id()));
    p.apply(&req(&[("edit a.rs", TodoStatus::InProgress)], ""))
        .unwrap();
    p.push_action(
        ActionKind::FileChanged,
        "write_file",
        "a.rs",
        true,
        "created",
    );
    p.apply(&req(&[("edit a.rs", TodoStatus::Completed)], ""))
        .unwrap();
    assert_eq!(
        p.items[0].evidence.len(),
        1,
        "fixture: the step is evidenced"
    );

    p.apply(&req(
        &[("edit a.rs", TodoStatus::Pending)],
        "reopen to redo",
    ))
    .unwrap();
    assert!(
        p.items[0].evidence.is_empty(),
        "stale evidence survived the regression: {:?}",
        p.items[0].evidence
    );

    let report = p
        .apply(&req(&[("edit a.rs", TodoStatus::Completed)], ""))
        .unwrap();
    assert!(
        !report.rejected.is_empty(),
        "the claim must be rejected: {:?}",
        report.rejected
    );
    let rendered = p.render();
    assert!(
        rendered.contains("completion claim rejected"),
        "the rejection note is hidden behind old evidence:\n{rendered}"
    );
}

/// v3.1.2 (P2-25): emptying the list then rebuilding it was treated as a
/// first-time creation and skipped the structural-reason requirement.
#[test]
fn p2_25_clearing_then_rebuilding_the_plan_is_a_structural_edit_that_needs_a_reason() {
    let mut p = Plan::new(&format!("v312-p225-{}", std::process::id()));
    p.apply(&req(&[("one", TodoStatus::Pending)], "")).unwrap();
    p.apply(&req(&[], "clearing the plan to start over"))
        .unwrap();
    assert!(p.items.is_empty());
    let refused = p.apply(&req(&[("fresh", TodoStatus::Pending)], ""));
    assert!(
        refused.is_err(),
        "a rebuild after clearing bypassed the reason requirement: {:?}",
        refused.ok()
    );
}
