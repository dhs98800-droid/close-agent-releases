//! v1.0.130 — the configured workspace IS the tools' working directory.
//!
//! Regression: `run_shell` handed its raw `dir` (default `"."`) to
//! `Command::current_dir`, which resolves against the APP process cwd. A
//! Finder launch has cwd `/`, so the Workspace setting appeared to do nothing.
//! The path-based tools had the same defect through
//! `PathBuf::from(dir).canonicalize()`.
//!
//! This is its own test binary (own process), so mutating the process-global
//! workspace here cannot race the lib tests.

use close_core::sandbox::Policy;
use close_core::tool::Tool;
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());

fn with_workspace<T>(f: impl FnOnce(&std::path::Path) -> T) -> T {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = Policy::current().workspace().to_path_buf();
    let dir = tempfile::tempdir().expect("tempdir");
    close_core::sandbox::set_workspace(dir.path());
    let out = f(dir.path());
    close_core::sandbox::set_workspace(prev);
    out
}

/// The first stdout line of a run_shell result.
fn pwd_line(out: &str) -> &str {
    let mut it = out.lines();
    while let Some(l) = it.next() {
        if l.starts_with("stdout:") {
            return it.next().unwrap_or("").trim();
        }
    }
    ""
}

fn canon(p: &std::path::Path) -> String {
    p.canonicalize()
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .to_string()
}

#[cfg(unix)]

#[test]
fn shell_without_dir_runs_in_the_configured_workspace() {
    with_workspace(|ws| {
        let out = close_core::tools::run_shell::RunShellTool
            .run(serde_json::json!({ "command": "pwd" }))
            .expect("run pwd");
        assert_eq!(
            pwd_line(&out),
            canon(ws),
            "pwd must be EXACTLY the workspace, got: {out}"
        );
    });
}

#[cfg(unix)]

#[test]
fn shell_relative_dir_is_joined_to_the_workspace() {
    with_workspace(|ws| {
        std::fs::create_dir_all(ws.join("sub")).expect("sub dir");
        let out = close_core::tools::run_shell::RunShellTool
            .run(serde_json::json!({ "command": "pwd", "dir": "sub" }))
            .expect("run pwd in sub");
        assert_eq!(
            pwd_line(&out),
            canon(&ws.join("sub")),
            "relative dir must join the workspace: {out}"
        );
    });
}

#[test]
fn shell_missing_dir_is_a_clear_error() {
    with_workspace(|ws| {
        let err = close_core::tools::run_shell::RunShellTool
            .run(serde_json::json!({ "command": "pwd", "dir": "nope" }))
            .expect_err("missing dir must fail")
            .to_string();
        assert!(
            err.contains("working directory does not exist"),
            "the error must name the problem: {err}"
        );
        assert!(err.contains(&*ws.to_string_lossy()), "the error must name the path: {err}");
    });
}

/// The same default must hold for the path-based tools: with no `dir`, listing
/// and searching operate on the workspace, not the app process cwd.
#[test]
fn listing_and_searching_default_to_the_workspace() {
    with_workspace(|ws| {
        std::fs::write(ws.join("alpha.txt"), "needle-here").expect("alpha");
        std::fs::write(ws.join("beta.rs"), "fn main() {}").expect("beta");

        let out = close_core::tools::list_dir::ListDirTool
            .run(serde_json::json!({}))
            .expect("list_dir");
        assert!(out.contains("alpha.txt"), "list_dir must list the workspace: {out}");

        let out = close_core::tools::grep_files::GrepFilesTool
            .run(serde_json::json!({ "query": "needle-here" }))
            .expect("grep_files");
        assert!(out.contains("alpha.txt"), "grep_files must search the workspace: {out}");

        let out = close_core::tools::glob_files::GlobFilesTool
            .run(serde_json::json!({ "pattern": "*.rs" }))
            .expect("glob_files");
        assert!(out.contains("beta.rs"), "glob_files must search the workspace: {out}");
    });
}

#[test]
fn resolve_dir_is_a_pure_mapping() {
    let ws = std::path::Path::new("/tmp/ws");
    assert_eq!(close_core::sandbox::resolve_dir_in(ws, ""), ws);
    assert_eq!(close_core::sandbox::resolve_dir_in(ws, "   "), ws);
    assert_eq!(close_core::sandbox::resolve_dir_in(ws, "."), ws);
    assert_eq!(close_core::sandbox::resolve_dir_in(ws, "a/b"), ws.join("a/b"));
    assert_eq!(
        close_core::sandbox::resolve_dir_in(ws, "/abs"),
        std::path::PathBuf::from("/abs")
    );
}
