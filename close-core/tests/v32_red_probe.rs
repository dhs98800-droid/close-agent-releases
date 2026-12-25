//! v3.2 red probe — written ONLY against APIs that already exist in 3.1.1
//! (main 7ced90f). On the old tree every test here is RED (policy-only default,
//! no kernel confinement, no approval audit pair); on the v3.2 tree they pass.

use std::path::PathBuf;
use std::sync::Arc;

use close_core::approval::{self, ApprovalRouter, Decision};
use close_core::intercept::{self, Gate, GatePolicy, GateState, InterceptMode};
use close_core::provider::ProviderRegistry;
use close_core::sandbox::{self, Capability, Policy, SandboxMode};

fn home_canary() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    PathBuf::from(home).join(format!(".close_v32_red_probe_{}_{nanos}", std::process::id()))
}

#[test]
fn red_probe_default_build_macos_reports_kernel() {
    assert_eq!(
        sandbox::capability(),
        Capability::Kernel,
        "the default build must report kernel capability on a host with a working backend"
    );
    assert!(sandbox::enforces(), "enforces() must be true when capability is Kernel");
}

#[cfg(target_os = "macos")]
#[test]
fn red_probe_kernel_blocks_python_write_the_screen_cannot_see() {
    let ws = tempfile::tempdir().unwrap();
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    let canary = home_canary();
    let _ = std::fs::remove_file(&canary);
    let code = format!("open({:?}, 'w').write('escaped')", canary.to_string_lossy());
    let mut cmd = sandbox::command(&policy, "python3", &["-c".to_string(), code])
        .expect("python3 is allowlisted");
    cmd.stdin(std::process::Stdio::null());
    let out = cmd.output().expect("spawn python3");
    let escaped = canary.exists();
    let _ = std::fs::remove_file(&canary);
    assert!(
        !escaped,
        "policy-only baseline let a python child write outside the workspace; exit={:?} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "kernel denial exits non-zero");
}

#[test]
fn red_probe_approval_card_writes_asked_and_decided_audit_events() {
    let data = tempfile::tempdir().unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", data.path());
    let providers = ProviderRegistry::new();
    let args = serde_json::json!({"path": "/etc/passwd", "content": "x"});
    let args_json = serde_json::to_string(&args).unwrap();
    let cwd_buf = std::env::temp_dir();
    let cwd = cwd_buf.to_str().unwrap();
    let router: ApprovalRouter = Arc::new(|view: &approval::ApprovalView| {
        let _ = approval::resolve(&view.approval_id, Decision::Deny);
    });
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
        task_id: "red-task",
        session_id: "red-session",
        tool_call_id: "red-call",
        cancel: None,
    };
    let mut state = GateState::default();
    let gate = approval::with_router(Some(router), || {
        intercept::decide(&policy, "write_file", &args, &args_json, &mut state)
    });
    assert!(matches!(gate, Gate::Answer { .. }), "deny card must not allow");
    let audit = std::fs::read_to_string(data.path().join("audit.log")).unwrap_or_default();
    assert!(
        audit.contains("approval/asked") && audit.contains("approval/decided"),
        "approval audit pair missing from audit.log:\n{audit}"
    );
    std::env::remove_var("CLOSE_CODE_DATA_DIR");
}
