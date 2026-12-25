use super::*;

fn item(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        content: content.to_string(),
        status,
    }
}

#[test]
fn a_corrupt_ledger_is_quarantined_not_overwritten() {
    let id = format!("p2-corrupt-{}", std::process::id());
    let dir = std::env::temp_dir().join(format!("close-plan-corrupt-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    TEST_LEDGER_DIR.with(|d| *d.borrow_mut() = Some(dir.clone()));
    let path = ledger_path(&id);
    std::fs::write(&path, b"{ this is not json").unwrap();

    assert!(plan_for(&id).is_none(), "a corrupt file reads as no plan");
    let quarantine = path.with_extension("json.corrupt");
    assert!(
        quarantine.exists(),
        "the damaged plan was discarded instead of preserved"
    );
    assert!(!path.exists(), "the damaged plan still blocks a new one");
    reset(&id);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_observers_do_not_lose_each_others_actions() {
    let id = format!("p2-rmw-{}", std::process::id());
    reset(&id);
    write(
        &id,
        PlanRequest {
            items: vec![item("Run the tests", TodoStatus::Pending)],
            reason: String::new(),
        },
    )
    .expect("create");

    let mut handles = Vec::new();
    for t in 0..8 {
        let id = id.clone();
        handles.push(std::thread::spawn(move || {
            for i in 0..20 {
                observe(
                    &id,
                    "run_shell",
                    &serde_json::json!({ "command": format!("echo {t}-{i}") }),
                    true,
                    "exit_code=0",
                    &[],
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let plan = plan_for(&id).expect("plan");
    assert_eq!(
        plan.actions.len(),
        160,
        "concurrent observers lost actions: {}",
        plan.actions.len()
    );
    reset(&id);
}

#[test]
fn p1_15_observe_keeps_tool_and_target_in_their_own_fields_and_ok_false() {
    let id = format!("p1-15-observe-{}", std::process::id());
    reset(&id);
    write(
        &id,
        PlanRequest {
            items: vec![item("edit the file", TodoStatus::Pending)],
            reason: String::new(),
        },
    )
    .expect("create");
    let change = crate::journal::FileChange {
        path: std::path::PathBuf::from("/repo/src/lib.rs"),
        kind: "modified".to_string(),
        ..Default::default()
    };
    observe(
        &id,
        "edit_file",
        &serde_json::json!({"path": "/repo/src/lib.rs"}),
        false,
        "boom",
        &[change],
    );
    observe(
        &id,
        "run_shell",
        &serde_json::json!({"command": "cargo test"}),
        false,
        "exit_code=1",
        &[],
    );
    let plan = plan_for(&id).expect("plan");
    let file_action = plan
        .actions
        .iter()
        .find(|a| a.kind == ActionKind::FileChanged)
        .expect("file action");
    assert_eq!(file_action.tool, "edit_file", "{file_action:?}");
    assert_eq!(file_action.target, "/repo/src/lib.rs", "{file_action:?}");
    assert!(
        !file_action.ok,
        "a failed call must be recorded ok=false: {file_action:?}"
    );
    let cmd_action = plan
        .actions
        .iter()
        .find(|a| a.kind == ActionKind::CommandFailed)
        .expect("failed command action");
    assert_eq!(cmd_action.tool, "run_shell", "{cmd_action:?}");
    assert_eq!(cmd_action.target, "cargo test", "{cmd_action:?}");
    assert!(
        !cmd_action.ok,
        "a failed command must carry ok=false: {cmd_action:?}"
    );
    reset(&id);
}
