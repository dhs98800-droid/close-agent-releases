//! v5.3.1 (T07): the gate consults a REMEMBERED decision before it builds a
//! card.
//!
//! The remembered store lives under the local data root, so every test here
//! points `CLOSE_CODE_DATA_DIR` at its own temp directory. The env guard
//! restores the previous value, so a parallel test in this process never sees
//! the swap.

use super::*;
use serde_json::json;

/// A temp data root for one test; the guard restores the env on drop.
fn data_dir(tag: &str) -> (crate::test_support::EnvGuard, std::path::PathBuf) {
    let guard = crate::test_support::lock_env();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "close_gate_memory_{tag}_{}_{}",
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    (guard, dir)
}

fn policy<'a>(reg: &'a ProviderRegistry, cwd: &'a str) -> GatePolicy<'a> {
    GatePolicy {
        mode: InterceptMode::Smart,
        judge_enabled: false,
        provider_id: "unused",
        bg_scope: false,
        auto_approve: false,
        cwd,
        providers: reg,
        approval_timeout_secs: 2,
        judge_timeout_ms: 0,
        task_id: "t",
        session_id: "s",
        tool_call_id: "c",
        cancel: None,
    }
}

/// A router that counts the cards it receives and approves them.
fn counting_router(cards: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> crate::approval::ApprovalRouter {
    use std::sync::atomic::Ordering;
    let cards = cards.clone();
    std::sync::Arc::new(move |v: &crate::approval::ApprovalView| {
        cards.fetch_add(1, Ordering::SeqCst);
        let _ = crate::approval::resolve(&v.approval_id, crate::approval::Decision::Approve);
    })
}

#[test]
fn a_remembered_allow_replaces_the_card() {
    let (_guard, dir) = data_dir("allow");
    let store = crate::approval_memory::store_path();
    crate::approval_memory::remember(
        &store,
        "delete_file",
        crate::approval_memory::Scope::Tool,
        "delete_file",
        crate::approval_memory::Choice::Allow,
    )
    .unwrap();

    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let args = json!({"path": dir.join("a.txt").to_string_lossy()});
    let args_json = serde_json::to_string(&args).unwrap();
    let gate = crate::approval::with_router(Some(counting_router(&cards)), || {
        decide(
            &policy(&reg, dir.to_str().unwrap()),
            "delete_file",
            &args,
            &args_json,
            &mut GateState::default(),
        )
    });
    assert_eq!(gate, Gate::Allow, "a remembered decision allows the call");
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the user must not be asked again"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_remembered_deny_replaces_the_card() {
    let (_guard, dir) = data_dir("deny");
    let store = crate::approval_memory::store_path();
    crate::approval_memory::remember(
        &store,
        "delete_file",
        crate::approval_memory::Scope::Tool,
        "delete_file",
        crate::approval_memory::Choice::Deny,
    )
    .unwrap();

    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let args = json!({"path": dir.join("a.txt").to_string_lossy()});
    let args_json = serde_json::to_string(&args).unwrap();
    let gate = crate::approval::with_router(Some(counting_router(&cards)), || {
        decide(
            &policy(&reg, dir.to_str().unwrap()),
            "delete_file",
            &args,
            &args_json,
            &mut GateState::default(),
        )
    });
    assert!(
        gate.is_answer(),
        "a remembered refusal must refuse the call"
    );
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the user must not be asked again"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_a_remembered_decision_the_card_is_still_shown() {
    let (_guard, dir) = data_dir("ask");
    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let args = json!({"path": dir.join("a.txt").to_string_lossy()});
    let args_json = serde_json::to_string(&args).unwrap();
    let gate = crate::approval::with_router(Some(counting_router(&cards)), || {
        decide(
            &policy(&reg, dir.to_str().unwrap()),
            "delete_file",
            &args,
            &args_json,
            &mut GateState::default(),
        )
    });
    assert_eq!(gate, Gate::Allow, "the test router approved the card");
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "an unremembered decision must still ask"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_explicit_deny_rule_still_wins_over_a_remembered_allow() {
    let (_guard, dir) = data_dir("rule");
    let store = crate::approval_memory::store_path();
    crate::approval_memory::remember(
        &store,
        "run_shell",
        crate::approval_memory::Scope::Command,
        "cargo test",
        crate::approval_memory::Choice::Allow,
    )
    .unwrap();

    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let args = json!({"command": "cargo test"});
    let args_json = serde_json::to_string(&args).unwrap();
    // The deny rule the user wrote by hand is evaluated BEFORE the remembered
    // decision, so it must still refuse.
    let rules = crate::permission_rules::Rules::new(
        Vec::new(),
        vec!["cargo test".to_string()],
    );
    let exec = crate::exec_policy::Policy::new(Vec::new());
    let gate = crate::approval::with_router(Some(counting_router(&cards)), || {
        decide_with_layers(
            &policy(&reg, dir.to_str().unwrap()),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    assert!(
        gate.is_answer(),
        "a hand-written deny rule must not be overridden by a remembered allow"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_remembered_command_covers_only_the_exact_same_command() {
    let (_guard, dir) = data_dir("command");
    let store = crate::approval_memory::store_path();
    crate::approval_memory::remember(
        &store,
        "run_shell",
        crate::approval_memory::Scope::Command,
        "cargo test",
        crate::approval_memory::Choice::Allow,
    )
    .unwrap();

    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let args = json!({"command": "cargo test"});
    let args_json = serde_json::to_string(&args).unwrap();
    let gate = crate::approval::with_router(Some(counting_router(&cards)), || {
        decide(
            &policy(&reg, dir.to_str().unwrap()),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
        )
    });
    assert_eq!(gate, Gate::Allow, "the remembered exact command runs without a card");
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the user must not be asked again"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// P1 regression at the gate: a remembered "cargo test" must NOT allow
/// "cargo test && rm -rf x" or any other appended shell segment; the card must
/// still be raised. (Extra plain arguments such as "--workspace" are covered
/// exactly at the lookup layer; the base intercept policy may allow a plain
/// cargo test on its own, so the gate test uses metacharacter segments.)
#[test]
fn a_remembered_command_does_not_allow_an_appended_segment_or_extra_args() {
    for command in [
        "cargo test && rm -rf x",
        "cargo test ; rm -rf x",
        "cargo test | sh",
        "cargo test $(rm -rf x)",
        "cargo test `rm -rf x`",
        "cargo test > out.txt",
    ] {
        let (_guard, dir) = data_dir("command_bypass");
        let store = crate::approval_memory::store_path();
        crate::approval_memory::remember(
            &store,
            "run_shell",
            crate::approval_memory::Scope::Command,
            "cargo test",
            crate::approval_memory::Choice::Allow,
        )
        .unwrap();

        let reg = ProviderRegistry::new();
        let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let args = json!({"command": command});
        let args_json = serde_json::to_string(&args).unwrap();
        let _gate = crate::approval::with_router(Some(counting_router(&cards)), || {
            decide(
                &policy(&reg, dir.to_str().unwrap()),
                "run_shell",
                &args,
                &args_json,
                &mut GateState::default(),
            )
        });
        assert!(
            cards.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "a remembered exact command must not skip the card for {command:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---- resolve_with_remember: the UI-side "remember my choice" path ----

/// One view with a stable id, shaped like the card the gate builds.
fn view_for_tool(id: &str, tool: &str, args_json: &str) -> crate::approval::ApprovalView {
    let now = crate::approval::now_secs();
    crate::approval::ApprovalView {
        approval_id: id.to_string(),
        task_id: "t".to_string(),
        session_id: "s".to_string(),
        tool_call_id: "c".to_string(),
        tool: tool.to_string(),
        args_json: args_json.to_string(),
        args_summary: args_json.chars().take(160).collect(),
        preview: crate::confirm::preview_for(tool, &serde_json::json!({"path": "a.txt"}), "."),
        risk_class: Some("deletion".to_string()),
        risk_explanation: crate::safety::risk_explanation("deletion").to_string(),
        expires_at: now + 60,
        expires_at_iso: crate::approval::iso8601(now + 60),
    }
}

/// A router that records the card and leaves it pending for the test.
fn holding_router() -> crate::approval::ApprovalRouter {
    std::sync::Arc::new(|_v: &crate::approval::ApprovalView| {})
}

/// Park one card the way the runtime does: `request` runs on the thread that
/// installed the router (the agent thread), and the "UI" answers from a
/// helper thread once the id shows up in the registry.
fn park_and_answer(id: &str, decision: crate::approval::Decision, remember: bool) {
    let arrived = std::time::Instant::now();
    loop {
        if crate::approval::pending_view(id).is_some() {
            break;
        }
        assert!(
            arrived.elapsed() < std::time::Duration::from_secs(2),
            "the card never reached the registry"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    crate::approval::resolve_with_remember(id, decision, remember)
        .expect("the card is pending here");
}

#[test]
fn remembering_writes_the_rule_and_answers_the_call() {
    let (_guard, dir) = data_dir("remember");
    let view = view_for_tool("remember-1", "delete_file", r#"{"path":"a.txt"}"#);
    let ui = std::thread::spawn(move || {
        park_and_answer("remember-1", crate::approval::Decision::Approve, true);
    });
    let answer = crate::approval::with_router(Some(holding_router()), || {
        crate::approval::request(view, std::time::Duration::from_secs(5), None)
    });
    ui.join().unwrap();
    assert_eq!(answer, crate::approval::Decision::Approve);

    // The rule landed in the store under the key "remember" derives from
    // the call, and the card is gone from the registry.
    let store = crate::approval_memory::store_path();
    let rules = crate::approval_memory::load(&store).unwrap();
    assert_eq!(rules.len(), 1, "exactly one rule was stored");
    assert_eq!(rules[0].choice, crate::approval_memory::Choice::Allow);
    assert!(
        crate::approval::pending_view("remember-1").is_none(),
        "a resolved card must not stay registered"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plain_resolve_stores_nothing() {
    let (_guard, dir) = data_dir("plain");
    let view = view_for_tool("plain-1", "delete_file", r#"{"path":"a.txt"}"#);
    let ui = std::thread::spawn(move || {
        park_and_answer("plain-1", crate::approval::Decision::Deny, false);
    });
    let answer = crate::approval::with_router(Some(holding_router()), || {
        crate::approval::request(view, std::time::Duration::from_secs(5), None)
    });
    ui.join().unwrap();
    assert_eq!(answer, crate::approval::Decision::Deny);
    let store = crate::approval_memory::store_path();
    assert!(
        crate::approval_memory::load(&store).unwrap().is_empty(),
        "a decision without the remember tick must not write a rule"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_cancellation_is_never_remembered_even_when_asked() {
    let (_guard, dir) = data_dir("cancel");
    let view = view_for_tool("cancel-1", "delete_file", r#"{"path":"a.txt"}"#);
    let ui = std::thread::spawn(move || {
        park_and_answer("cancel-1", crate::approval::Decision::Cancelled, true);
    });
    let answer = crate::approval::with_router(Some(holding_router()), || {
        crate::approval::request(view, std::time::Duration::from_secs(5), None)
    });
    ui.join().unwrap();
    assert_eq!(answer, crate::approval::Decision::Cancelled);
    let store = crate::approval_memory::store_path();
    assert!(
        crate::approval_memory::load(&store).unwrap().is_empty(),
        "a cancellation is not an opinion about the tool and stores nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
