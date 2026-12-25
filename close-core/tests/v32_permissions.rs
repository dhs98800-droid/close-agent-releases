//! v3.2 — permission presets, per-session approval policy, approval audit
//! events and the project-trust matrix, exercised through the real intercept
//! gate (the same decide() path the agent loop calls).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::approval::{self, ApprovalRouter, Decision};
use close_core::intercept::{self, Gate, GatePolicy, GateState, InterceptMode};
use close_core::permissions::{
    self, ApprovalPolicy, PermissionResolution, PresetEntry,
};
use close_core::project_trust::{self, ProjectTrust};
use close_core::provider::ProviderRegistry;
use close_core::sandbox::SandboxMode;

/// Tests that mutate the process-wide session-permission table must not run
/// concurrently: `preset_switch_*` clears every session's policy, which wiped a
/// `Never` policy another test had just set (v4.0.1: same assertions, serialized).
static SESSION_POLICY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gate_decide(
    tool: &str,
    args: &serde_json::Value,
    session_id: &str,
    router: Option<ApprovalRouter>,
) -> Gate {
    let providers = ProviderRegistry::new();
    let args_json = serde_json::to_string(args).unwrap();
    let cwd_buf = std::env::temp_dir();
    let cwd = cwd_buf.to_str().unwrap();
    let policy = GatePolicy {
        mode: InterceptMode::Smart,
        judge_enabled: false,
        provider_id: "unused",
        bg_scope: false,
        auto_approve: false,
        cwd,
        providers: &providers,
        approval_timeout_secs: 5,
        judge_timeout_ms: 0,
        task_id: "task-v32",
        session_id,
        tool_call_id: "call-v32",
        cancel: None,
    };
    let mut state = GateState::default();
    approval::with_router(router, || {
        intercept::decide(&policy, tool, args, &args_json, &mut state)
    })
}

fn high_risk_args() -> serde_json::Value {
    serde_json::json!({"path": "/etc/passwd", "content": "x"})
}

#[test]
fn approval_card_path_writes_the_audit_pair_with_the_same_id() {
    let root = tempfile::tempdir().unwrap();
    let router: ApprovalRouter = Arc::new(|view: &approval::ApprovalView| {
        let _ = approval::resolve(&view.approval_id, Decision::Deny);
    });
    let gate = close_core::audit::with_test_root(root.path(), || {
        gate_decide("write_file", &high_risk_args(), "s-audit-deny", Some(router))
    });
    match gate {
        Gate::Answer { result, status } => {
            assert_eq!(status, "denied");
            assert!(result.contains("denied"), "{result}");
        }
        Gate::Allow => panic!("a denied card must not allow the call"),
    }
    let asked = close_core::audit::events_of(root.path(), "approval/asked");
    let decided = close_core::audit::events_of(root.path(), "approval/decided");
    assert_eq!(asked.len(), 1, "one asked event per card: {asked:?}");
    assert_eq!(decided.len(), 1, "one decided event per card: {decided:?}");
    assert_eq!(asked[0]["id"], decided[0]["id"], "the pair shares one approval id");
    assert_eq!(asked[0]["session_id"], "s-audit-deny");
    assert_eq!(asked[0]["tool"], "write_file");
    assert_eq!(asked[0]["call_id"], "call-v32");
    assert_eq!(asked[0]["policy"], "ask");
    assert_eq!(decided[0]["decision"], "deny");
    assert_eq!(decided[0]["outcome"], "rejected");
}

#[test]
fn approval_policy_never_rejects_without_any_answerer_or_card() {
    let _session_lock = SESSION_POLICY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let session = format!("s-never-{}", std::process::id());
    permissions::set_approval_policy(&session, ApprovalPolicy::Never);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let router: ApprovalRouter = Arc::new(move |view: &approval::ApprovalView| {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = approval::resolve(&view.approval_id, Decision::Approve);
    });
    let gate = close_core::audit::with_test_root(root.path(), || {
        gate_decide("write_file", &high_risk_args(), &session, Some(router))
    });
    assert_eq!(calls.load(Ordering::SeqCst), 0, "never policy must not dispatch any answerer");
    match gate {
        Gate::Answer { result, status } => {
            assert_eq!(status, "denied");
            assert!(result.contains("approval_never"), "{result}");
            assert!(result.contains("rejected automatically"), "{result}");
        }
        Gate::Allow => panic!("never policy must reject deterministically"),
    }
    let asked = close_core::audit::events_of(root.path(), "approval/asked");
    let decided = close_core::audit::events_of(root.path(), "approval/decided");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["policy"], "never");
    assert_eq!(decided[0]["outcome"], "rejected");
    assert_eq!(asked[0]["id"], decided[0]["id"]);
    // Other sessions stay on ask.
    assert_eq!(
        permissions::approval_policy_for("some-other-session"),
        ApprovalPolicy::Ask
    );
    permissions::clear_session_permissions(&session);
}

#[test]
fn approval_outcome_normalization_is_closed_and_fail_closed() {
    assert_eq!(permissions::outcome_name(Decision::Approve), "allowed-once");
    assert_eq!(permissions::outcome_name(Decision::Deny), "rejected");
    assert_eq!(permissions::outcome_name(Decision::Timeout), "unavailable");
    assert_eq!(permissions::outcome_name(Decision::Cancelled), "cancelled");
    assert_eq!(permissions::outcome_name(Decision::Unavailable), "unavailable");
}

#[test]
fn preset_switch_downgrades_untrusted_danger_and_writes_all_audit_events() {
    let _session_lock = SESSION_POLICY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let session = format!("s-preset-{}", std::process::id());
    permissions::clear_all_session_permissions();
    close_core::sandbox_policy::clear_all_sessions();
    let table = permissions::default_preset_table();
    close_core::audit::with_test_root(root.path(), || {
        // Untrusted (default) → danger request is downgraded with a notice.
        let untrusted = permissions::set_preset(&session, "danger-full-access", &table, ProjectTrust::Untrusted)
            .expect("request resolves");
        assert_eq!(untrusted.requested, "danger-full-access");
        assert_eq!(untrusted.preset, "workspace-write");
        assert_eq!(untrusted.sandbox, SandboxMode::Workspace);
        assert_eq!(untrusted.approval, ApprovalPolicy::Ask);
        let notice = untrusted.downgrade.as_ref().expect("downgrade notice");
        assert_eq!(notice.reason, "danger_full_access_requires_trust");
        assert!(notice.message.contains("untrusted"), "{}", notice.message);
        assert_eq!(
            close_core::sandbox_policy::session_mode_override(&session),
            Some(SandboxMode::Workspace)
        );
        assert_eq!(
            permissions::approval_policy_override(&session),
            Some(ApprovalPolicy::Ask)
        );
        // Trusted project → the same preset is allowed and applies danger+never.
        project_trust::set_trust(workspace.path(), ProjectTrust::Trusted).expect("trust store");
        let trusted = permissions::set_preset(&session, "danger-full-access", &table, ProjectTrust::Trusted)
            .expect("trusted danger");
        assert_eq!(trusted.preset, "danger-full-access");
        assert_eq!(trusted.sandbox, SandboxMode::Danger);
        assert_eq!(trusted.approval, ApprovalPolicy::Never);
        assert!(trusted.downgrade.is_none());
        assert_eq!(
            close_core::sandbox_policy::session_mode_override(&session),
            Some(SandboxMode::Danger)
        );
        assert_eq!(
            permissions::approval_policy_override(&session),
            Some(ApprovalPolicy::Never)
        );
        let presets = close_core::audit::events_of(root.path(), "permission/preset");
        assert!(presets.iter().any(|e| e["session_id"] == session.as_str() && e["preset"] == "workspace-write" && e["downgraded"] == true));
        assert!(presets.iter().any(|e| e["session_id"] == session.as_str() && e["preset"] == "danger-full-access"));
        let modes = close_core::audit::events_of(root.path(), "sandbox/mode");
        assert!(modes.iter().any(|e| e["mode"] == "workspace-write"));
        assert!(modes.iter().any(|e| e["mode"] == "danger-full-access"));
        let policies = close_core::audit::events_of(root.path(), "approval/policy");
        assert!(policies.iter().any(|e| e["policy"] == "ask"));
        assert!(policies.iter().any(|e| e["policy"] == "never"));
        // reserved names never become switch targets
        assert_eq!(
            permissions::set_preset(&session, "custom", &table, ProjectTrust::Trusted).unwrap_err().code(),
            "permission_reserved_name"
        );
    });
    permissions::clear_session_permissions(&session);
    close_core::sandbox_policy::clear_all_sessions();
    let _ = std::fs::remove_dir_all(root.path().join("project-trust.json"));
}

#[test]
fn trust_store_is_under_the_config_root_and_round_trips() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let prev = std::env::var_os("CLOSE_CODE_HOME");
    std::env::set_var("CLOSE_CODE_HOME", home.path());
    assert_eq!(project_trust::trust_for(project.path()), ProjectTrust::Untrusted);
    project_trust::set_trust(project.path(), ProjectTrust::Trusted).unwrap();
    assert_eq!(project_trust::trust_for(project.path()), ProjectTrust::Trusted);
    assert!(project_trust::store_path().starts_with(home.path()));
    assert!(project_trust::store_path().exists());
    assert_eq!(project_trust::list_trust().len(), 1);
    project_trust::clear_trust(project.path()).unwrap();
    assert_eq!(project_trust::trust_for(project.path()), ProjectTrust::Untrusted);
    match prev {
        Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
        None => std::env::remove_var("CLOSE_CODE_HOME"),
    }
}

#[test]
fn custom_preset_tables_validate_and_derive_custom_current() {
    let custom_table: Vec<PresetEntry> = vec![
        PresetEntry {
            name: "review".into(),
            sandbox: SandboxMode::ReadOnly,
            approval: ApprovalPolicy::Ask,
            label: Some("Review only".into()),
            description: None,
        },
        PresetEntry {
            name: "build".into(),
            sandbox: SandboxMode::Workspace,
            approval: ApprovalPolicy::Ask,
            label: None,
            description: None,
        },
    ];
    let validated = permissions::validate_preset_table(&custom_table).unwrap();
    assert_eq!(validated.len(), 2);
    assert_eq!(
        permissions::derive_preset(&validated, Some("build"), SandboxMode::Workspace, ApprovalPolicy::Ask),
        "build"
    );
    assert_eq!(
        permissions::derive_preset(&validated, None, SandboxMode::Danger, ApprovalPolicy::Never),
        "custom"
    );
    let catalog = permissions::catalog(&validated, Some("build"), ProjectTrust::Trusted);
    assert_eq!(catalog.default_preset, "build");
    assert!(catalog.options.iter().all(|o| o.available));
    let untrusted = permissions::resolve_effective(&validated, ProjectTrust::Untrusted, "build").unwrap();
    assert_eq!(untrusted.preset, "build");
    assert!(untrusted.downgrade.is_none());
    let _ = PermissionResolution::clone(&untrusted);
}
