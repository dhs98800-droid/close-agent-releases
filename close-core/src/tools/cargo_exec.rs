//! `cargo_exec` — P20 task 2: run/build/test a Rust project via cargo.
//!
//! 300s default timeout (compilation is slow). On timeout the process is NOT
//! killed — it goes into the hanging registry so the model can escalate
//! (extend / kill / pivot). Large output is truncated to a temp file.

use std::sync::Arc;

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use crate::tools::child_proc::OutputCollector;

/// How much of a stream stays in memory (the old per-thread cap).
const OUTPUT_BYTE_CAP: usize = 2 * 1024 * 1024;
/// How long the collector waits for EOF after the child is gone. A grandchild
/// may still hold the pipe (see `child_proc`), so this is a CEILING, not a wait.
const COLLECT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

pub struct CargoExecTool;

impl Tool for CargoExecTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "cargo_exec".into(),
            description: "Run a Rust project via cargo (run/test/build). Default 300s timeout. \
                Streams build/test output live so progress is visible while it runs. \
                Large output is truncated to a temp file and its path returned."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["command"],
                serde_json::json!({
                    "command": { "type": "string", "enum": ["run", "test", "build"], "description": "Cargo subcommand" },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Extra args (e.g. ['--release'])" },
                    "dir": { "type": "string", "description": "Project directory (default cwd)" },
                    "timeout": { "type": "integer", "description": "Timeout seconds (default 300, max 600)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let noop: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|_| {});
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(command, "run" | "test" | "build") {
            return Err(anyhow::anyhow!("cargo_exec: 'command' must be run|test|build"));
        }
        // v1.0.130: resolve against the agent workspace, never the app cwd.
        let dir = crate::sandbox::resolve_tool_dir(
            args.get("dir").and_then(|v| v.as_str()).unwrap_or(""),
        )
        .to_string_lossy()
        .to_string();
        // v3.0 R10-B: a build's own default (300s) stands unless the call asks
        // for something else; the configured ceiling still clamps the ask.
        let timeout =
            crate::tool_timeout::resolve(args.get("timeout").and_then(|v| v.as_u64()), 300).min(600);
        let extra: Vec<String> = args.get("args").and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();

        cargo_exec(command, &dir, &extra, timeout as u32, &noop)
    }

    fn run_with_progress(
        &self,
        args: ToolArgs,
        on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> anyhow::Result<ToolOutput> {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(command, "run" | "test" | "build") {
            return Err(anyhow::anyhow!("cargo_exec: 'command' must be run|test|build"));
        }
        // v1.0.130: resolve against the agent workspace, never the app cwd.
        let dir = crate::sandbox::resolve_tool_dir(
            args.get("dir").and_then(|v| v.as_str()).unwrap_or(""),
        )
        .to_string_lossy()
        .to_string();
        // v3.0 R10-B: a build's own default (300s) stands unless the call asks
        // for something else; the configured ceiling still clamps the ask.
        let timeout =
            crate::tool_timeout::resolve(args.get("timeout").and_then(|v| v.as_u64()), 300).min(600);
        let extra: Vec<String> = args.get("args").and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();

        cargo_exec(command, &dir, &extra, timeout as u32, on_progress)
    }
}

fn cargo_exec(
    command: &str,
    dir: &str,
    extra: &[String],
    timeout_secs: u32,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    use std::process::Stdio;

    // v1.0.117 (M4): cargo (and every rustc it spawns) runs confined.
    let policy = crate::sandbox::Policy::current();
    let mut args: Vec<String> = Vec::with_capacity(extra.len() + 1);
    args.push(command.to_string());
    args.extend(extra.iter().cloned());
    let mut cmd = crate::sandbox::command(&policy, "cargo", &args)?;
    crate::sandbox::ensure_tool_dir(dir)?;
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::util::hide_console(&mut cmd);
    // T-P1-12: lead its own process group, so `kill -<pid>` (the tree kill)
    // reaches the rustc processes cargo started instead of silently missing.
    crate::tools::child_proc::own_process_group(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Err(anyhow::anyhow!(
                "cargo_exec: cargo not found or failed to start: {e}. Make sure Rust (rustup) is installed and on PATH."
            ));
        }
    };
    let pid = child.id();
    let start = std::time::Instant::now();
    let call_id = uuid::Uuid::new_v4().to_string();
    crate::process_registry::register_process(pid, &call_id);

    // Read stdout/stderr on dedicated threads so a child producing more output
    // than the OS pipe buffer (~4KB on Windows) never blocks try_wait() and
    // gets falsely reported as a timeout. H2: raw bytes are decoded lossily
    // (GBK console output on Windows would otherwise abort read_to_string).
    // P-fix: each complete line is forwarded to `on_progress` for live streaming.
    //
    // T-P1-12: the threads are NEVER joined. A reader only sees EOF when every
    // holder of the write end has closed it, and a rustc/test binary that
    // outlives cargo keeps it open — `join()` there was an unbounded wait that
    // hung the whole turn (`child_proc` explains the shape).
    let stdout_c = child
        .stdout
        .take()
        .map(|s| OutputCollector::spawn(s, OUTPUT_BYTE_CAP, on_progress.clone()));
    let stderr_c = child
        .stderr
        .take()
        .map(|s| OutputCollector::spawn(s, OUTPUT_BYTE_CAP, on_progress.clone()));
    let collect = |c: &Option<OutputCollector>| {
        c.as_ref()
            .map(|c| c.take(COLLECT_GRACE))
            .unwrap_or_default()
    };

    let status = loop {
        // T-P2-51: `try_wait()?` returned early without unregistering the pid, so
        // the registry kept a stale entry a later Stop would act on.
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                crate::process_registry::unregister_process(pid);
                return Err(anyhow::anyhow!("cargo_exec: cannot poll cargo: {e}"));
            }
        }
        if crate::process_registry::is_cancel_requested_here() {
            crate::process_registry::kill_process_tree(pid);
            let _ = child.wait();
            crate::process_registry::unregister_process(pid);
            let stdout = collect(&stdout_c);
            let stderr = collect(&stderr_c);
            return Ok(format!("cancelled\nstdout:\n{stdout}\nstderr:\n{stderr}"));
        }
        if start.elapsed() >= std::time::Duration::from_secs(timeout_secs as u64) {
            // P22 task 4: hard timeout — kill the process tree immediately.
            // P25 task 3: structured timeout result — the model can self-serve a
            // larger timeout instead of treating this as a hard failure.
            crate::process_registry::kill_process_tree(pid);
            let _ = child.wait();
            crate::process_registry::unregister_process(pid);
            let stdout = collect(&stdout_c);
            let stderr = collect(&stderr_c);
            // P2-83: name the ceiling that ACTUALLY clamps this tool
            // (min(configured ceiling, 600)), not a hard-coded 600 — when the
            // configured ceiling is lower the message told the user to retry
            // with a larger value that would be clamped right back.
            let max_secs = {
                let ceiling = crate::tool_timeout::current().ceiling_secs;
                let cap = if ceiling == 0 { 600 } else { ceiling.min(600) };
                cap.max(u64::from(timeout_secs))
            };
            return Err(anyhow::anyhow!(crate::tool_timeout::timed_out_message(
                u64::from(timeout_secs),
                max_secs,
                &stdout,
                &stderr
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    crate::process_registry::unregister_process(pid);

    let stdout = collect(&stdout_c);
    let stderr = collect(&stderr_c);
    let stdout_truncated = stdout_c.as_ref().is_some_and(|c| c.is_truncated());
    let stderr_truncated = stderr_c.as_ref().is_some_and(|c| c.is_truncated());
    let exit = status.code().unwrap_or(-1);

    // P20 task 2: truncate large output (>2000 lines / 50KB) to a temp file.
    let (stdout_summary, stdout_extra) = truncate_output(&stdout);
    let (stderr_summary, stderr_extra) = truncate_output(&stderr);

    let mut result = format!("exit_code={exit}\n");
    if stdout_truncated {
        // P1-43: captured output stopped at OUTPUT_BYTE_CAP. Anything after it
        // is missing from the summary AND from the "full output" file below;
        // say so rather than presenting that file as complete.
        result.push_str(&format!(
            "[capture truncated] stdout exceeded {} bytes; bytes after the cap were never collected.\n",
            OUTPUT_BYTE_CAP
        ));
    }
    if stderr_truncated {
        result.push_str(&format!(
            "[capture truncated] stderr exceeded {} bytes; bytes after the cap were never collected.\n",
            OUTPUT_BYTE_CAP
        ));
    }
    if !stdout_summary.is_empty() {
        result.push_str(&format!("stdout:\n{stdout_summary}\n"));
    }
    if !stderr_summary.is_empty() {
        result.push_str(&format!("stderr:\n{stderr_summary}\n"));
    }
    if !stdout_extra.is_empty() || !stderr_extra.is_empty() {
        // H5: write to the read_file allow-root (temp/close_downloads) so the
        // model can read the full output back instead of hitting permission
        // denied on an anonymous system-temp dir.
        let dl = std::env::temp_dir().join("close_downloads");
        let _ = std::fs::create_dir_all(&dl);
        let path = dl.join(format!("cargo_output_{call_id}.txt"));
        let mut full = String::new();
        if !stdout_extra.is_empty() {
            full.push_str(&format!("stdout:\n{stdout_extra}\n"));
        }
        if !stderr_extra.is_empty() {
            full.push_str(&format!("stderr:\n{stderr_extra}\n"));
        }
        if stdout_truncated || stderr_truncated {
            full.push_str(&format!(
                "\n[capture truncated] one or both streams exceeded {} bytes while being captured; the bytes after that cap were NEVER collected, so this file is not the complete output.\n",
                OUTPUT_BYTE_CAP
            ));
        }
        std::fs::write(&path, &full)?;
        result.push_str(&format!("[truncated] full output at: {}\n", path.display()));
    }
    Ok(result.trim_end().to_string())
}

/// Split output into (summary, overflow): if over 2000 lines / 50KB, keep the
/// head and move the rest to overflow.
fn truncate_output(s: &str) -> (String, String) {
    // T-P2-50: the two limits were compared in different units — the line count
    // against 2000, the byte length against 50 000, and then the cut was taken
    // with `chars().take(50_000)`, which is neither. A 40 000-character CJK log
    // is 120 000 bytes but only 40 000 chars: it passed the byte test, then the
    // char cut did nothing, so a limit that had already fired silently did not
    // apply. One scan, one unit (bytes), with the line limit as a second stop.
    const MAX_LINES: usize = 2_000;
    const MAX_BYTES: usize = 50_000;
    if s.len() <= MAX_BYTES && s.lines().count() <= MAX_LINES {
        return (s.to_string(), String::new());
    }
    let mut cut = s.len();
    let mut seen_lines = 0usize;
    for (i, ch) in s.char_indices() {
        if ch == '\n' {
            seen_lines += 1;
            if seen_lines > MAX_LINES {
                cut = i + 1;
                break;
            }
        }
        // Cut at the START of the character that would cross the ceiling, so the
        // head can never exceed it and never splits a character.
        if i + ch.len_utf8() > MAX_BYTES {
            cut = i;
            break;
        }
    }
    let cut = cut.min(s.len());
    (s[..cut].to_string(), s[cut..].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_requires_command() {
        let t = CargoExecTool;
        assert!(t.spec().parameters["required"].as_array().unwrap().contains(&serde_json::json!("command")));
    }

    /// T-P2-50: both ceilings must actually fire, in one unit.
    #[test]
    fn truncation_respects_both_ceilings_in_bytes() {
        // Short enough for both limits: kept whole.
        let small = "line\n".repeat(10);
        let (head, over) = truncate_output(&small);
        assert_eq!(head, small);
        assert!(over.is_empty());
        // A CJK log over the BYTE ceiling but under the CHAR count used to slip
        // through the cut entirely.
        let cjk = "中".repeat(20_000); // 60 000 bytes, 20 000 chars
        let (head, over) = truncate_output(&cjk);
        assert!(head.len() <= 50_000, "the byte ceiling must hold: {}", head.len());
        assert!(!over.is_empty(), "the rest must go to the overflow file");
        assert_eq!(head.len() + over.len(), cjk.len(), "no byte may be lost or duplicated");
        assert!(std::str::from_utf8(head.as_bytes()).is_ok(), "the cut stays on a char boundary");
        // The LINE ceiling alone also cuts.
        let many = "x\n".repeat(3_000);
        let (head, over) = truncate_output(&many);
        assert_eq!(head.lines().count(), 2_001, "2000 lines + the line that hit the limit");
        assert!(!over.is_empty());
    }

    #[test]
    fn invalid_command_errors() {
        let t = CargoExecTool;
        assert!(t.run(serde_json::json!({"command": "nope"})).is_err());
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-83: same hard-coded "max 600s" bug in cargo_exec.
    #[cfg(unix)]
    #[test]
    fn p2_83_timeout_message_names_the_effective_ceiling() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::test_support::lock_env();
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let dir = std::env::temp_dir().join(format!("close_p2c_cargo_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bindir = dir.join("bin");
        std::fs::create_dir_all(&bindir).unwrap();
        let fake = bindir.join("cargo");
        std::fs::write(&fake, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prev_path = std::env::var_os("PATH");
        let mut pathed = std::ffi::OsString::from(bindir.as_os_str());
        pathed.push(":");
        pathed.push(prev_path.clone().unwrap_or_default());
        std::env::set_var("PATH", &pathed);
        let err = crate::tool_timeout::with_limits(
            crate::tool_timeout::Limits { default_secs: 1, ceiling_secs: 1 },
            || CargoExecTool.run(serde_json::json!({"command": "build", "dir": dir.to_string_lossy()})),
        )
        .expect_err("must time out");
        match prev_path {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
        crate::process_registry::reset_cancel();
        let msg = err.to_string();
        assert!(msg.contains("Tool timeout after 1s"), "{msg}");
        assert!(msg.contains("max 1s"), "message must name the effective ceiling: {msg}");
        assert!(!msg.contains("max 600s"), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
