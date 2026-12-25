//! v3.0.11 P1 — workspace-bound regressions (P1-35 / P1-40 / P1-43).
//! Own test binary because these mutate the process-global sandbox workspace.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use close_core::sandbox::{self, Policy, SandboxMode};
use close_core::tool::Tool;
use close_core::tools::cargo_exec::CargoExecTool;
use close_core::tools::smart_test::SmartTestTool;
use close_core::tools::write_file::WriteFileTool;
use serde_json::json;

static LOCK: Mutex<()> = Mutex::new(());

struct PolicyGuard {
    ws: PathBuf,
    mode: &'static str,
}

impl PolicyGuard {
    fn install(ws: &Path, mode: &str) -> Self {
        let prev = Policy::current();
        let mode_name = match prev.mode() {
            SandboxMode::Workspace => "workspace",
            SandboxMode::ReadOnly => "read-only",
            SandboxMode::Danger => "danger",
        };
        let guard = Self { ws: prev.workspace().to_path_buf(), mode: mode_name };
        sandbox::set_workspace(ws);
        sandbox::set_mode(mode);
        guard
    }
}

impl Drop for PolicyGuard {
    fn drop(&mut self) {
        sandbox::set_workspace(&self.ws);
        sandbox::set_mode(self.mode);
    }
}

/// A scratch root inside the repo tree (NOT under the OS temp dir, which the
/// sandbox legitimately allows as writable).
fn scratch_root(tag: &str) -> PathBuf {
    let root = std::env::current_dir()
        .expect("cwd")
        .join(format!(".v311_p1_scratch_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

// ---------------------------------------------------------------------------
// P1-35: smart_test generate must stay inside the sandbox workspace
// ---------------------------------------------------------------------------

#[test]
fn p1_35_generate_refuses_files_outside_the_workspace() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = scratch_root("gen");
    let ws = root.join("ws");
    let outside = root.join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(outside.join("src")).unwrap();
    let victim = outside.join("src").join("x.py");
    std::fs::write(&victim, "def foo():\n    return 1\n").unwrap();

    {
        let _p = PolicyGuard::install(&ws, "workspace");
        let res = SmartTestTool.run(json!({
            "mode": "generate",
            "changed_files": [victim.to_string_lossy()]
        }));
        assert!(
            res.is_err(),
            "generate must refuse a target outside the workspace, got {res:?}"
        );
        let leaked = outside.join("src").join("test_x_generated.py");
        assert!(
            !leaked.exists(),
            "generate wrote a test file outside the workspace: {}",
            leaked.display()
        );

        // Positive control: an in-workspace file still generates fine.
        let good = ws.join("service.py");
        std::fs::write(&good, "def alpha():\n    return 1\n").unwrap();
        let ok = SmartTestTool.run(json!({
            "mode": "generate",
            "changed_files": ["service.py"]
        }));
        assert!(ok.is_ok(), "in-workspace generate must still work: {ok:?}");
        assert!(ws.join("test_service_generated.py").exists(), "expected generated test file in workspace");
    }
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// P1-40: the write_file symlink guard uses the session workspace, not cwd
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn p1_40_symlink_escape_is_refused_even_when_cwd_is_not_the_workspace() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = scratch_root("symlink");
    let ws = root.join("ws");
    let outside = root.join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "do not touch").unwrap();
    let link = ws.join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    {
        // Danger mode isolates the symlink guard from the ordinary write gate.
        let _p = PolicyGuard::install(&ws, "danger");
        let res = WriteFileTool.run(json!({"path": "link.txt", "content": "overwritten"}));
        assert!(
            res.is_err(),
            "writing through a workspace symlink that leaves the workspace must be refused, got {res:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "do not touch",
        "the file outside the workspace was modified"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// P1-43: cargo_exec marks output that hit the 2MiB capture cap
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn p1_43_cargo_exec_reports_capture_truncation_in_result_and_full_file() {
    use std::os::unix::fs::PermissionsExt;
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = scratch_root("cargo");
    let ws = root.join("ws");
    let bin = root.join("bin");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let fake_cargo = bin.join("cargo");
    std::fs::write(
        &fake_cargo,
        "#!/bin/sh\ndd if=/dev/zero bs=1024 count=2500 2>/dev/null | tr '\\0' 'A'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_cargo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let old_path = std::env::var("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    std::env::set_var("PATH", format!("{}{}{}", bin.display(), sep, old_path));

    let result = {
        let _p = PolicyGuard::install(&ws, "workspace");
        CargoExecTool.run(json!({
            "command": "build",
            "dir": ws.to_string_lossy(),
            "timeout": 60
        }))
    };
    std::env::set_var("PATH", old_path);
    let out = result.expect("cargo_exec returns output");
    assert!(
        out.contains("[capture truncated] stdout exceeded 2097152 bytes"),
        "cargo_exec must disclose the 2MiB capture cap in the result: head={:?}",
        out.chars().take(600).collect::<String>()
    );
    let marker = "[truncated] full output at: ";
    let path = out
        .lines()
        .find_map(|l| l.strip_prefix(marker))
        .map(|p| PathBuf::from(p.trim()));
    if let Some(p) = path {
        let full = std::fs::read_to_string(&p).unwrap_or_default();
        let _ = std::fs::remove_file(&p);
        assert!(
            full.contains("[capture truncated]"),
            "the 'full output' file must say it is incomplete: {} bytes",
            full.len()
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}
