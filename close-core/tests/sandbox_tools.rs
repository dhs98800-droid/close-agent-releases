//! v1.0.117 (M4) — the three execution tools still WORK under the sandbox.
//!
//! The 20 out-of-bounds cases prove refusal; this file proves the sandbox is
//! not simply "everything fails". A tool that cannot run `echo` or `2+2` would
//! pass a naive block-everything test and be useless in practice.

use close_core::tool::{Tool, ToolArgs};
use close_core::tools::{
    cargo_exec::CargoExecTool, python_exec::PythonExecTool, run_shell::RunShellTool,
    smart_test::SmartTestTool,
};

fn run(tool: &dyn Tool, args: serde_json::Value) -> String {
    // v1.1.4: a policy refusal can happen BEFORE a child starts, so it arrives
    // as Err. Both shapes must carry a readable reason, so flatten them here.
    match tool.run(ToolArgs::from(args)) {
        Ok(out) => out,
        Err(e) => format!("{e}"),
    }
}

#[test]
fn run_shell_runs_a_benign_command_inside_the_sandbox() {
    let out = run(
        &RunShellTool,
        serde_json::json!({"command": "echo hello_from_sandbox", "timeout": 30}),
    );
    assert!(out.contains("hello_from_sandbox"), "output: {out}");
}

#[test]
fn run_shell_reports_the_rule_when_the_sandbox_refuses() {
    // $HOME is readable but not writable in workspace mode; the message must
    // tell the model WHY, so it does not retry the same command.
    let out = run(
        &RunShellTool,
        serde_json::json!({"command": "echo x > \"$HOME/.close_sandbox_tool_probe\"", "timeout": 30}),
    );
    assert!(
        out.to_lowercase().contains("not permitted") || out.contains("sandbox"),
        "the refusal must be visible: {out}"
    );
    assert!(
        out.contains("[sandbox]"),
        "the readable hint must reach the model: {out}"
    );
    assert!(
        !std::path::Path::new(&format!(
            "{}/.close_sandbox_tool_probe",
            std::env::var("HOME").unwrap_or_default()
        ))
        .exists(),
        "the write must not have happened"
    );
}

#[test]
fn python_exec_runs_inside_the_sandbox() {
    let out = run(
        &PythonExecTool,
        serde_json::json!({"code": "print(2 + 2)", "timeout": 60}),
    );
    assert!(out.contains('4'), "output: {out}");
}

#[test]
fn cargo_exec_launches_inside_the_sandbox() {
    // `cargo build --help` prints usage without building: it proves the binary
    // starts through the policy layer without paying for a compile.
    let out = run(
        &CargoExecTool,
        serde_json::json!({"command": "build", "args": ["--help"]}),
    );
    assert!(out.to_lowercase().contains("cargo"), "output: {out}");
    assert!(
        !out.contains("not in the program allowlist"),
        "cargo was refused instead of run — the positive control would pass on a refusal: {out}"
    );
    assert!(
        !out.to_lowercase().contains("operation not permitted"),
        "a help call must not be blocked: {out}"
    );
}

/// post-review P0: `test_command` is model-supplied. It used to spawn `sh -c`
/// directly, which bypassed the whole capability layer.
/// Review finding: the tool accepted any absolute working directory and then
/// ran the command there, so one argument defeated the whole write policy.
#[test]
fn run_shell_dir_argument_cannot_leave_the_workspace() {
    // The fixture must live OUTSIDE the temp dir: temp is a policy root, so a
    // temp directory would be legitimately allowed and the test would prove
    // nothing. The test binary's parent is neither the workspace nor temp.
    let base = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .unwrap()
        .to_path_buf();
    let outside = base.join(format!(".close_dir_escape_{}", std::process::id()));
    std::fs::create_dir_all(&outside).expect("outside");
    let victim = outside.join("victim");
    std::fs::write(&victim, "keep").expect("victim");
    let out = run(
        &RunShellTool,
        serde_json::json!({
            "command": "rm -rf victim",
            "dir": outside.to_string_lossy(),
            "timeout": 10
        }),
    );
    assert!(victim.exists(), "a shell run outside the workspace must be refused: {out}");
    assert!(
        out.contains("outside the workspace") || out.contains("not in the program allowlist"),
        "the refusal must be readable: {out}"
    );
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn smart_test_command_cannot_write_outside_the_project() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = std::env::var("HOME").unwrap_or_default();
    let probe = format!("{home}/.close_smart_test_probe");
    let _ = std::fs::remove_file(&probe);
    let out = run(
        &SmartTestTool,
        serde_json::json!({
            "mode": "fix",
            "target": dir.path().to_string_lossy(),
            "test_command": format!("echo pwned > {probe}")
        }),
    );
    assert!(
        !std::path::Path::new(&probe).exists(),
        "the test command must run under the sandbox; tool said: {out}"
    );
}
