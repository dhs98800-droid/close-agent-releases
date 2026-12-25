use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn gate_and_cards(command: &str) -> (Gate, usize) {
    let reg = crate::provider::ProviderRegistry::new();
    let cards = Arc::new(AtomicUsize::new(0));
    let router: crate::approval::ApprovalRouter = {
        let cards = cards.clone();
        Arc::new(move |view: &crate::approval::ApprovalView| {
            cards.fetch_add(1, Ordering::SeqCst);
            let _ = crate::approval::resolve(&view.approval_id, crate::approval::Decision::Approve);
        })
    };
    let args = json!({ "command": command });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = crate::permission_rules::Rules::new(Vec::new(), Vec::new());
    let exec = crate::exec_policy::Policy::from_prefix_lists(&[], &[]);
    let policy = GatePolicy {
        mode: InterceptMode::Smart,
        judge_enabled: true,
        provider_id: "missing-judge",
        bg_scope: false,
        auto_approve: false,
        cwd: "/tmp",
        providers: &reg,
        approval_timeout_secs: 2,
        judge_timeout_ms: 0,
        task_id: "t",
        session_id: "s",
        tool_call_id: "c",
        cancel: None,
    };
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &policy,
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    (gate, cards.load(Ordering::SeqCst))
}

#[test]
fn smart_dev_fast_path_does_not_bypass_the_gate_for_exec_arguments() {
    for command in [
        "find . -exec rm {} +",
        "awk 'BEGIN{system(\"id\")}'",
        "sort -o /tmp/close-p0-1 /etc/hosts",
        "git diff --output=/tmp/close-p0-1",
        "sed -n 'w /tmp/close-p0-1' /etc/hosts",
    ] {
        let (gate, cards) = gate_and_cards(command);
        assert_eq!(
            cards, 1,
            "{command} must reach the approval card (got gate {gate:?})"
        );
        assert_eq!(gate, Gate::Allow, "the test router approved the card");
    }
}
