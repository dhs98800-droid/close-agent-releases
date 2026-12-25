//! v3.1.1 QA blockers for the CLI/TUI: PTY behaviour for cancel/terminal restore
//! and tool-row persistence. The pty driver lives in tui_pty_qa.py so this test
//! exercises the shipped binary in a real pseudo-terminal.
//!
//! v4.4.0: the driver opens a real PTY with Python's `pty`/`fcntl`, neither of
//! which exists on Windows, so the suite is unix-only.
#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_close")
}

fn run_pty_scenario(name: &str) {
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("tui_pty_qa.py");
    let out = Command::new("python3")
        .arg(&script)
        .arg(name)
        .arg(bin())
        .output()
        .unwrap_or_else(|e| panic!("python3 is required for the PTY scenario: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "PTY scenario {name} failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    assert!(
        stdout.contains("OK "),
        "PTY scenario {name} produced no OK receipt: {stdout} {stderr}"
    );
}

#[test]
fn tui_ctrl_c_cancels_running_turn_and_stays_until_second_press() {
    run_pty_scenario("ctrlc");
}

#[test]
fn tui_tool_rows_are_persisted_to_the_shared_session_database() {
    run_pty_scenario("toolrow");
}

#[test]
fn tui_sigterm_restores_the_terminal_before_dying() {
    run_pty_scenario("sigterm");
}
