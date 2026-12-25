//! The launch contract, one test per row of `docs/CLI-LAUNCH-PLAN.md` §5.
//!
//! These run the real binary (`CARGO_BIN_EXE_close`), not a copy of the parsing
//! logic, because the bug they pin was in `main()`'s error handling: before
//! v1.1.10 every parse error fell through to `tui::run_tui()`, so a typo opened
//! a full-screen pane and the only message was `Device not configured (os error
//! 6)`. A unit test of the parser would have passed straight through that.

use std::process::{Command, Stdio};

fn close() -> Command {
    Command::new(env!("CARGO_BIN_EXE_close"))
}

/// Run with no terminal attached, which is how a script or a pipe sees us.
fn run_no_tty(mut cmd: Command) -> (i32, String, String) {
    let out = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn close");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_typo_reports_the_typo_and_exits_two() {
    let mut cmd = close();
    cmd.arg("modles");
    let (code, _stdout, stderr) = run_no_tty(cmd);
    assert_eq!(code, 2, "stderr was: {stderr}");
    assert!(
        stderr.contains("unrecognized subcommand"),
        "clap's own message must survive: {stderr}"
    );
    assert!(
        !stderr.contains("os error 6"),
        "the TUI must never be entered to report a parse error: {stderr}"
    );
}

#[test]
fn an_unknown_flag_exits_two_with_usage() {
    let mut cmd = close();
    cmd.arg("--badflag");
    let (code, _stdout, stderr) = run_no_tty(cmd);
    assert_eq!(code, 2, "stderr was: {stderr}");
    assert!(
        stderr.contains("unexpected argument"),
        "stderr was: {stderr}"
    );
}

#[test]
fn a_bare_close_without_a_terminal_refuses_in_three_lines() {
    let (code, stdout, stderr) = run_no_tty(close());
    assert_eq!(code, 2, "stdout: {stdout} stderr: {stderr}");
    assert!(
        stderr.contains("no subcommand"),
        "stderr was: {stderr}"
    );
    assert!(
        stderr.contains("--help"),
        "the refusal must name the next command: {stderr}"
    );
    assert!(
        stdout.is_empty(),
        "a refusal belongs on stderr, not stdout: {stdout}"
    );
    assert!(
        !stderr.contains("os error 6"),
        "no TUI was entered, so no terminal error may appear: {stderr}"
    );
}

#[test]
fn help_goes_to_stdout_and_exits_zero() {
    let mut cmd = close();
    cmd.arg("--help");
    let (code, stdout, stderr) = run_no_tty(cmd);
    assert_eq!(code, 0, "stderr was: {stderr}");
    assert!(stdout.contains("Usage"), "stdout was: {stdout}");
}

#[test]
fn version_matches_the_bundle_version() {
    let mut cmd = close();
    cmd.arg("--version");
    let (code, stdout, stderr) = run_no_tty(cmd);
    assert_eq!(code, 0, "stderr was: {stderr}");
    assert!(
        stdout.contains(close_core::CORE_VERSION),
        "the CLI must report CORE_VERSION ({}), got: {stdout}",
        close_core::CORE_VERSION
    );
}
