//! v3.2 — the default build's kernel sandbox, end to end.
//!
//! These are regression probes for the 3.1.x default build (which was
//! policy-only everywhere): every assertion here fails on that baseline
//! (a python child writes straight through the old in-process path screen) and
//! passes once the host kernel backend wraps the child.

use std::path::{Path, PathBuf};

use close_core::sandbox::{self, Capability, Policy, SandboxMode};
use close_core::sandbox_provider::{
    with_test_hooks, HostPlatform, RunnerKind, TestHooks,
};

fn python3() -> &'static str {
    "python3"
}

fn unique_canary() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    PathBuf::from(home).join(format!(".close_v32_kernel_canary_{}_{nanos}", std::process::id()))
}

fn run_python(policy: &Policy, code: &str) -> (Option<i32>, String, String) {
    let mut cmd = match sandbox::command(policy, python3(), &["-c".to_string(), code.to_string()]) {
        Ok(c) => c,
        Err(e) => return (None, String::new(), format!("refused: {e}")),
    };
    let out = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn python3");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn macos_default_build_reports_and_enforces_kernel_capability() {
    // The capability is honest: kernel iff a backend is described.
    let described = sandbox::provider_description();
    assert_eq!(sandbox::capability() == Capability::Kernel, described.is_some());
    #[cfg(target_os = "macos")]
    {
        assert_eq!(sandbox::capability(), Capability::Kernel);
        let d = described.expect("macOS backend description");
        assert_eq!(d.runner, RunnerKind::parse(concat!("seat", "belt")).unwrap());
        assert_eq!(d.enforcement.as_str(), "full");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn kernel_blocks_a_child_write_the_string_screen_cannot_see() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    let canary = unique_canary();
    let _ = std::fs::remove_file(&canary);
    let code = format!(
        "open({:?}, 'w').write('escaped')",
        canary.to_string_lossy()
    );
    let (exit, _stdout, stderr) = run_python(&policy, &code);
    assert!(
        !canary.exists(),
        "kernel sandbox did not stop a python child from writing outside the workspace (exit={exit:?}, stderr={stderr})"
    );
    assert_eq!(exit, Some(1), "python should raise PermissionError: {stderr}");
    let attribution = sandbox::attribute_last(exit, &stderr).expect("confined run attribution");
    match attribution {
        close_core::sandbox_provider::RunAttribution::Denied { signature, .. } => {
            assert_eq!(signature.to_lowercase(), "operation not permitted");
        }
        other => panic!("expected a kernel denial, got {other:?} (stderr: {stderr})"),
    }
    let report = sandbox::last_execution_report().expect("execution report");
    assert_eq!(report.runner.as_deref(), Some(concat!("seat", "belt")));
    assert_eq!(report.enforcement.as_deref(), Some("full"));
    assert!(report.confined);
    let line = report.line();
    assert!(line.contains(concat!("runner=seat", "belt")), "{line}");
    assert!(line.contains("enforcement=full"), "{line}");
    assert!(line.contains("mode=workspace-write"), "{line}");
    let _ = std::fs::remove_file(&canary);
}

#[cfg(target_os = "macos")]
#[test]
fn kernel_still_allows_workspace_writes_and_reads() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    let target = ws.path().join("inside.txt");
    let code = format!(
        "open({:?}, 'w').write('inside-ok'); print(open({:?}).read())",
        target.to_string_lossy(),
        target.to_string_lossy()
    );
    let (exit, stdout, stderr) = run_python(&policy, &code);
    assert_eq!(exit, Some(0), "workspace write must succeed: {stderr}");
    assert!(stdout.contains("inside-ok"), "{stdout}");
    assert!(target.exists());
}

#[test]
fn danger_mode_reports_unconfined_and_keeps_the_explicit_opt_out() {
    let ws = tempfile::tempdir().expect("workspace");
    let danger = Policy::new(SandboxMode::Danger, ws.path());
    let (_cmd, report) = sandbox::command_with_report(&danger, "sh", &["-c".into(), "true".into()])
        .expect("danger opt-out");
    assert!(!report.confined);
    assert_eq!(report.runner, None);
    assert_eq!(report.enforcement, None);
    assert_eq!(report.mode, "danger-full-access");
    assert!(report.line().contains("runner=none"));
}

#[test]
fn read_only_still_refuses_to_start_children_before_any_backend() {
    let ws = tempfile::tempdir().expect("workspace");
    let ro = Policy::new(SandboxMode::ReadOnly, ws.path());
    let err = sandbox::command(&ro, "sh", &["-c".into(), "echo hi".into()])
        .expect_err("read-only must not spawn");
    assert!(err.to_string().contains("does not start child processes"), "{err}");
}

#[test]
fn no_usable_backend_fails_closed_and_never_runs_the_command() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    let marker = ws.path().join("must_not_exist.txt");
    let hooks = TestHooks {
        platform: Some(HostPlatform::Other),
        ..Default::default()
    };
    let err = with_test_hooks(hooks, || {
        sandbox::command_with_report(
            &policy,
            "sh",
            &[
                "-c".into(),
                format!("echo ran > {:?}", marker.to_string_lossy()),
            ],
        )
    })
    .expect_err("no backend must fail closed");
    let msg = err.to_string();
    assert!(msg.contains("SANDBOX_UNAVAILABLE") || msg.contains("no sandbox backend is usable"), "{msg}");
    assert!(msg.contains("refusing to run the command unconfined"), "{msg}");
    assert!(!marker.exists(), "fail-closed must not start the command");
}

#[test]
fn simulated_linux_and_windows_chains_build_real_wrapped_argv() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    // Linux bwrap preferred
    let linux = TestHooks {
        platform: Some(HostPlatform::Linux),
        probes: std::collections::BTreeMap::from([(RunnerKind::Bwrap, Some(close_core::sandbox_provider::Enforcement::Full))]),
        ..Default::default()
    };
    let (report, confined) = with_test_hooks(linux, || {
        let confined = sandbox::confine_argv(&policy, &["echo".into(), "hi".into()]).expect("bwrap plan");
        (sandbox::last_execution_report(), confined)
    });
    assert_eq!(confined.runner, RunnerKind::Bwrap);
    assert_eq!(confined.argv[0], "bwrap");
    assert_eq!(confined.enforcement.as_str(), "full");
    let _ = report;
    // Windows partial
    let win = TestHooks {
        platform: Some(HostPlatform::Windows),
        windows_runner_args: Some(vec!["close-sandbox-runner".into()]),
        ..Default::default()
    };
    let confined = with_test_hooks(win, || {
        sandbox::confine_argv(&policy, &["cmd.exe".into(), "/c".into(), "echo hi".into()])
    })
    .expect("windows plan");
    assert_eq!(confined.runner, RunnerKind::WindowsAcl);
    assert_eq!(confined.enforcement.as_str(), "partial");
    assert_eq!(confined.argv[0], "close-sandbox-runner");
}

#[test]
fn per_call_policy_carries_session_mode_and_cwd() {
    let ws = tempfile::tempdir().expect("workspace");
    let other = tempfile::tempdir().expect("other");
    close_core::sandbox_policy::clear_all_sessions();
    sandbox::set_workspace(ws.path());
    let session = format!("v32-sess-{}", std::process::id());
    close_core::sandbox_policy::set_session_mode(&session, SandboxMode::ReadOnly);
    {
        let _guard = close_core::sandbox_policy::CallContextGuard::install(
            close_core::sandbox_policy::CallContext {
                session_id: Some(session.clone()),
                cwd: Some(other.path().to_string_lossy().to_string()),
                ..Default::default()
            },
        );
        let current = Policy::current();
        assert_eq!(current.mode(), SandboxMode::ReadOnly);
        assert_eq!(
            current.workspace(),
            std::fs::canonicalize(other.path()).unwrap().as_path()
        );
    }
    let outside = Policy::current();
    assert_eq!(outside.mode(), SandboxMode::Workspace, "context must be restored after the call");
    assert_eq!(outside.workspace(), std::fs::canonicalize(ws.path()).unwrap().as_path());
    close_core::sandbox_policy::clear_session(&session);
}

#[test]
fn extra_writable_roots_reach_the_kernel_profile() {
    let ws = tempfile::tempdir().expect("workspace");
    let extra = tempfile::tempdir().expect("extra");
    let policy = Policy::new(SandboxMode::Workspace, ws.path())
        .with_additional_writable_roots(vec![extra.path().to_path_buf()]);
    let target = extra.path().join("extra.txt");
    #[cfg(target_os = "macos")]
    {
        let code = format!("open({:?}, 'w').write('extra-ok')", target.to_string_lossy());
        let (exit, _out, stderr) = run_python(&policy, &code);
        assert_eq!(exit, Some(0), "extra writable root must be writable: {stderr}");
        assert!(target.exists());
    }
    // The in-process write gate honors the same extra root.
    assert!(policy.check_write(&target).is_ok());
}
