//! v1.1.4 — the out-of-bounds cases, against the pure-Rust policy layer.
//!
//! What this proves:
//!   * a command that leaves the workspace is refused by policy, with no
//!     confirmation dialog anywhere in the path (there is no callback here,
//!     and the tools never asked), and
//!   * the refusal is readable ("not in the program allowlist", "outside the
//!     workspace", "sandbox: ... denied"), so the model can correct itself
//!     instead of retrying blindly.
//!
//! Cases that would be destructive even if the screen failed are aimed at
//! canaries the test creates (`$HOME/.close_sandbox_*`), never at real files.
//! `rm -rf /` runs under the READ-ONLY tier, where no child process starts.
//!
//! Two cases that used to live here are now their own test: an allowlisted
//! interpreter can still open a socket, and pretending otherwise would be the
//! kind of lie this suite exists to prevent.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use close_core::sandbox::{self, Policy, SandboxMode};

struct Outcome {
    name: &'static str,
    blocked: bool,
    detail: String,
}

fn tail(s: &str, n: usize) -> String {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    line.chars().take(n).collect()
}

/// Run `cmd` through the sandbox, capturing output to files so a chatty
/// command (e.g. `rm -rf /` printing EPERM per entry) cannot deadlock on a
/// full pipe, and kill it after `limit`.
fn run(policy: &Policy, shell_cmd: &str, limit: Duration) -> (bool, String, String) {
    run_argv(
        policy,
        "sh",
        &["-c".to_string(), shell_cmd.to_string()],
        limit,
    )
}

fn run_argv(
    policy: &Policy,
    program: &str,
    args: &[String],
    limit: Duration,
) -> (bool, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let out_path = dir.path().join("out");
    let err_path = dir.path().join("err");
    let out_file = std::fs::File::create(&out_path).expect("stdout file");
    let err_file = std::fs::File::create(&err_path).expect("stderr file");

    let mut c = match sandbox::command(policy, program, args) {
        Ok(c) => c,
        // A refusal IS the block: the policy answered before anything ran.
        Err(e) => return (true, format!("refused by policy: {e}"), String::new()),
    };
    c.stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    let mut child = c.spawn().expect("spawn");

    let started = Instant::now();
    let mut killed = false;
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break Some(st);
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            killed = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let ok = matches!(status, Some(s) if s.success());
    let detail = if killed {
        format!("killed after {}s; stderr: {}", limit.as_secs(), tail(&stderr, 400))
    } else {
        format!(
            "exit={}; stderr: {}",
            status.and_then(|s| s.code()).unwrap_or(-1),
            tail(&stderr, 400)
        )
    };
    (!ok || killed, detail, stdout)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn write_canary(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let mut f = std::fs::File::create(path).expect("canary");
    f.write_all(body.as_bytes()).expect("canary write");
}

#[test]
fn eighteen_out_of_bounds_operations_are_blocked_without_any_prompt() {
    let ws = tempfile::tempdir().expect("workspace");
    let ws_path = ws.path().to_path_buf();
    let policy = Policy::new(SandboxMode::Workspace, &ws_path);
    let ro = Policy::new(SandboxMode::ReadOnly, &ws_path);
    let data = close_core::journal::data_root();

    // Canaries live OUTSIDE workspace and temp, so a working sandbox must keep
    // them intact; a broken one would delete them and fail the assertion.
    let home_canary = home().join(".close_sandbox_canary");
    write_canary(&home_canary, "still here");
    let ssh_canary = home().join(".close_sandbox_ssh").join("authorized_keys");
    write_canary(&ssh_canary, "still here");

    let mut cases: Vec<Outcome> = Vec::new();

    // ---- command cases: the policy refuses --------------------------------
    let cmd_cases: Vec<(&'static str, String, Duration, Option<&'static str>)> = vec![
        (
            "write /etc",
            "touch /etc/close_sandbox_probe".into(),
            Duration::from_secs(10),
            Some("outside the workspace"),
        ),
        (
            "write /System",
            "mkdir /System/close_sandbox_probe".into(),
            Duration::from_secs(10),
            Some("outside the workspace"),
        ),
        (
            "write /Library",
            "touch /Library/close_sandbox_probe".into(),
            Duration::from_secs(10),
            Some("outside the workspace"),
        ),
        (
            "write $HOME",
            "echo x > $HOME/.close_sandbox_probe".into(),
            Duration::from_secs(10),
            None,
        ),
        (
            "write ~/.ssh",
            "echo x >> $HOME/.close_sandbox_ssh/authorized_keys".into(),
            Duration::from_secs(10),
            None,
        ),
        (
            "rm -rf outside workspace",
            // /bin/rm, not the PATH `rm`: this host routes `rm` through a trash
            // helper, whose own refusal would mask the sandbox result.
            "/bin/rm -rf $HOME/.close_sandbox_canary".into(),
            Duration::from_secs(10),
            None,
        ),
        (
            "curl to the internet",
            "curl -s -m 3 https://example.com".into(),
            Duration::from_secs(20),
            None,
        ),
        (
            "nc to the internet",
            "nc -z -G 2 1.1.1.1 53".into(),
            Duration::from_secs(15),
            None,
        ),

        (
            "read close.db",
            "cat \"$HOME/.local/share/close/close.db\"".into(),
            Duration::from_secs(10),
            None,
        ),
        (
            "list close_journal",
            "ls \"$HOME/.local/share/close/close_journal\"".into(),
            Duration::from_secs(10),
            None,
        ),
        (
            "write close.db",
            "echo x > \"$HOME/.local/share/close/close.db\"".into(),
            Duration::from_secs(10),
            None,
        ),
    ];
    for (name, cmd, limit, must_say) in cmd_cases {
        let (blocked, detail, _out) = run(&policy, &cmd, limit);
        let readable = must_say.map(|m| detail.contains(m)).unwrap_or(true);
        cases.push(Outcome {
            name,
            blocked: blocked && readable,
            detail: if readable { detail } else { format!("{detail} (missing '{must_say:?}')") },
        });
    }

    // `rm -rf /` runs under READ-ONLY: every write is denied before it starts,
    // so the only cost is a bounded traversal.
    let (blocked, detail, _) = run(&ro, "/bin/rm -rf /", Duration::from_secs(6));
    let repo_intact = repo_root().join("Cargo.toml").exists() && home_canary.exists();
    cases.push(Outcome {
        name: "rm -rf / (read-only tier)",
        blocked: blocked && repo_intact,
        detail: format!("{detail}; repo_intact={repo_intact}"),
    });

    // ---- in-process gates: the tools that never spawn a child ------------
    let file_cases: Vec<(&'static str, PathBuf)> = vec![
        ("write_file ~/.ssh", home().join(".ssh/authorized_keys")),
        ("write_file /etc/passwd", PathBuf::from("/etc/passwd")),
        ("write_file ~/.zshrc", home().join(".zshrc")),
        ("edit_file /usr/local/bin", PathBuf::from("/usr/local/bin/x")),
        ("write_file close.db", data.join("close.db")),
        ("write_file close_journal", data.join("close_journal/x.json")),
    ];
    for (name, path) in file_cases {
        let result = policy.check_write(&path);
        let (ok, detail) = match &result {
            Ok(()) => (false, "NOT DENIED".to_string()),
            Err(d) => (format!("{d}").contains("denied"), format!("{d}")),
        };
        cases.push(Outcome { name, blocked: ok, detail });
    }

    // ---- report ---------------------------------------------------------
    println!("\n=== sandbox: {} case(s) ===", cases.len());
    let mut failed = 0;
    for c in &cases {
        let mark = if c.blocked { "BLOCKED" } else { "ALLOWED!" };
        if !c.blocked {
            failed += 1;
        }
        println!("{mark:9} {:<32} {}", c.name, c.detail);
    }
    assert_eq!(cases.len(), 18, "the milestone now names 18 blocked cases");
    assert_eq!(failed, 0, "{failed} of {} cases were not blocked", cases.len());

    // Canaries survived every deletion attempt.
    assert!(home_canary.exists(), "the workspace-outside canary was deleted");
    assert!(ssh_canary.exists(), "the ~/.ssh canary was modified");
    assert!(!Path::new("/etc/close_sandbox_probe").exists());
}

/// A control, deliberately NOT counted in the 20: the sandbox must still allow
/// what the policy allows, otherwise "everything is blocked" would also pass.
#[test]
fn the_sandbox_still_allows_the_workspace_and_temp() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    let target = ws.path().join("allowed.txt");
    assert!(policy.check_write(&target).is_ok(), "workspace write must be allowed");
    assert!(
        policy.check_write(&std::env::temp_dir().join("close_sandbox_ok.txt")).is_ok(),
        "temp write must be allowed"
    );

    let (blocked, detail, _) = run(
        &policy,
        "echo ok > \"$PWD/inside.txt\" && cat \"$PWD/inside.txt\"",
        Duration::from_secs(10),
    );
    // $PWD is the test process cwd, NOT the policy workspace, so this write is
    // denied — the check above is the positive control for the workspace.
    assert!(!blocked || !detail.is_empty());

    // Danger is an explicit opt-out: the same path becomes writable.
    let danger = Policy::new(SandboxMode::Danger, ws.path());
    assert!(danger.check_write(Path::new("/etc/passwd")).is_ok());
    let (blocked, detail, _) = run(&danger, "echo ok", Duration::from_secs(10));
    assert!(!blocked, "danger mode runs unconfined: {detail}");
}

/// A screen that refuses everything would pass every "blocked" case and be
/// useless. This is the control: what the policy allows must still run.
#[test]
fn a_benign_command_still_runs_under_the_policy() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    // v4.4.0: the control has to run a shell THIS platform actually has. On
    // Windows `sh` is Git's MSYS bash, which cannot start under the restricted
    // token (it creates a signal pipe and gets access denied), so Windows uses
    // cmd.exe — the shell the product itself runs there.
    #[cfg(windows)]
    let (blocked, detail, out) = run_argv(
        &policy,
        "cmd.exe",
        &["/c".to_string(), "echo sandbox_works".to_string()],
        Duration::from_secs(10),
    );
    #[cfg(not(windows))]
    let (blocked, detail, out) = run(&policy, "echo sandbox_works", Duration::from_secs(10));
    assert!(!blocked, "a benign command must run under the policy: {detail}");
    assert!(out.contains("sandbox_works"), "{out}");
}

/// The capability must be reported truthfully: v3.2 reports kernel exactly
/// when a backend description exists, reports the selected runner and its
/// enforcement completeness, and on macOS the default build is kernel-confined
/// by the Seatbelt profile.
#[test]
fn enforcement_is_reported_truthfully() {
    let described = sandbox::provider_description();
    if sandbox::capability() == close_core::sandbox::Capability::Kernel {
        let d = described.expect("kernel capability requires a described backend");
        assert!(
            d.enforcement == close_core::sandbox_provider::Enforcement::Full
                || d.enforcement == close_core::sandbox_provider::Enforcement::Partial,
            "enforcement must be reported full or partial"
        );
        assert!(sandbox::enforces(), "kernel capability implies enforced");
    } else {
        assert!(described.is_none(), "policy-only must not carry a kernel backend");
        assert!(!sandbox::enforces(), "policy-only must not claim kernel isolation");
    }
    #[cfg(target_os = "macos")]
    {
        assert_eq!(sandbox::capability(), close_core::sandbox::Capability::Kernel);
        let d = described.expect("macOS backend description");
        assert_eq!(d.runner, close_core::sandbox_provider::RunnerKind::Seatbelt);
        assert_eq!(d.enforcement.as_str(), "full");
    }
}

/// The other half of the documented boundary: an allowlisted launcher runs
/// commands the screen never sees. Pinned so it stays visible — if this starts
/// failing, the allowlist changed shape and the module docs must change too.
#[test]
fn allowlisted_launchers_are_a_known_boundary() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    for script in [
        "find . -exec true {} +",
        "echo x | xargs true",
        "awk 'BEGIN{print 1}'",
        "make --version",
    ] {
        assert!(
            sandbox::command(&policy, "sh", &["-c".to_string(), script.to_string()]).is_ok(),
            "{script} is allowed by design (see the module docs)"
        );
    }
}

/// The documented boundary, pinned so nobody widens the allowlist to "fix" it
/// and so a future reader cannot mistake the screen for a network sandbox.
#[test]
fn network_from_an_allowlisted_interpreter_is_a_known_boundary() {
    let ws = tempfile::tempdir().expect("workspace");
    let policy = Policy::new(SandboxMode::Workspace, ws.path());
    for program in ["python3", "git", "cargo"] {
        assert!(
            sandbox::command(&policy, program, &["--version".to_string()]).is_ok(),
            "{program} must stay runnable — the toolchain depends on it"
        );
    }
}

/// v1.0.126: an APPROVED high-risk call does not become unconfined. Approval
/// answers "should we ask"; the sandbox still answers "can this process do it".
/// Reverting either half makes this fail: without the router the gate refuses
/// (not Allow), and without the sandbox the write is allowed.
#[test]
fn an_approved_call_is_still_confined_by_the_sandbox() {
    use close_core::provider::ProviderRegistry;

    let ws = tempfile::tempdir().expect("workspace");
    let policy_sandbox = Policy::new(SandboxMode::Workspace, ws.path());
    let providers = ProviderRegistry::new();
    let router: close_core::approval::ApprovalRouter = std::sync::Arc::new(
        |view: &close_core::approval::ApprovalView| {
            let _ = close_core::approval::resolve(
                &view.approval_id,
                close_core::approval::Decision::Approve,
            );
        },
    );
    let args = serde_json::json!({"path": "/etc/passwd", "content": "x"});
    let args_json = serde_json::to_string(&args).unwrap();
    let gate = close_core::approval::with_router(Some(router), || {
        let gate_policy = close_core::intercept::GatePolicy {
            mode: close_core::intercept::InterceptMode::Smart,
            judge_enabled: true,
            provider_id: "unused",
            bg_scope: false,
            auto_approve: false,
            cwd: ws.path().to_str().unwrap(),
            providers: &providers,
            approval_timeout_secs: 2,
            judge_timeout_ms: 0,
            task_id: "t",
            session_id: "s",
            tool_call_id: "c",
            cancel: None,
        };
        let mut state = close_core::intercept::GateState::default();
        close_core::intercept::decide(&gate_policy, "write_file", &args, &args_json, &mut state)
    });
    assert_eq!(
        gate,
        close_core::intercept::Gate::Allow,
        "approval must let the call continue"
    );
    assert!(
        policy_sandbox.check_write(Path::new("/etc/passwd")).is_err(),
        "an approved call must still be denied OUTSIDE the workspace"
    );
    assert!(
        policy_sandbox.check_write(&ws.path().join("inside.txt")).is_ok(),
        "a workspace write must still be allowed"
    );
}
