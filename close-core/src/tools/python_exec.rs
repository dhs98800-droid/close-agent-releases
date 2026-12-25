//! `python_exec` - execute Python code snippets or scripts
//!
//! Spawns the system Python, applies a timeout (default 120s, cap 600s), isolates environment
//! variables, and returns stdout/stderr/exit_code.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use crate::tools::child_proc::OutputCollector;

/// How much of a stream stays in memory (the old per-thread cap).
const OUTPUT_BYTE_CAP: usize = 2 * 1024 * 1024;
/// A CEILING on the wait for EOF, not a wait: see `child_proc`.
const COLLECT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

pub struct PythonExecTool;

impl Tool for PythonExecTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "python_exec".into(),
            description: "Execute a Python code snippet or script on the user's machine. \
                Use to check the Python environment (e.g. import sys; print(sys.version)), \
                run calculations, process data, or verify installed packages."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["code"],
                serde_json::json!({
                    "code": { "type": "string", "description": "Python code to execute" },
                    "timeout": { "type": "integer", "description": "Timeout in seconds (default 120, max 600)", "minimum": 1, "maximum": 600 }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
        let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
        if code.is_empty() {
            return Err(anyhow::anyhow!("python_exec: missing 'code' argument"));
        }
        // v3.0 R10-B: the configured per-call default, under the configured
        // ceiling; this tool's own 600s cap still applies on top.
        let timeout_secs =
            crate::tool_timeout::resolve_or_default(args.get("timeout").and_then(|v| v.as_u64()))
                .min(600);

        python_exec(code, timeout_secs as u32, &noop)
    }

    fn run_with_progress(
        &self,
        args: ToolArgs,
        on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
    ) -> anyhow::Result<ToolOutput> {
        let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
        if code.is_empty() {
            return Err(anyhow::anyhow!("python_exec: missing 'code' argument"));
        }
        // v3.0 R10-B: the configured per-call default, under the configured
        // ceiling; this tool's own 600s cap still applies on top.
        let timeout_secs =
            crate::tool_timeout::resolve_or_default(args.get("timeout").and_then(|v| v.as_u64()))
                .min(600);

        python_exec(code, timeout_secs as u32, on_progress)
    }
}

fn python_exec(
    code: &str,
    timeout_secs: u32,
    on_progress: &std::sync::Arc<dyn Fn(&str) + Send + Sync>,
) -> anyhow::Result<ToolOutput> {
    use std::process::Stdio;

    // P12 task 5: bundled embeddable Python first, then configured path, then
    // system python.
    // v1.0.71: the raw fallback was the literal "python", which does not exist
    // on a stock macOS (only "python3" does), so on a machine with no bundled
    // runtime every python_exec call failed with ENOENT instead of using the
    // system interpreter.
    let python = crate::ast_scan::find_python()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "python".to_string()
            } else {
                "python3".to_string()
            }
        });

    // Write code to a temp file to avoid quoting issues
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("script.py");
    std::fs::write(&script, code)?;

    // Sanitize environment: only keep a minimal safe set.
    // v1.0.117 (M4): the interpreter runs inside the same sandbox as any other
    // child — Python is the easiest way to reach the network or the home dir.
    let policy = crate::sandbox::Policy::current();
    let mut cmd = crate::sandbox::command(
        &policy,
        &python,
        &[script.to_string_lossy().to_string()],
    )?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // T-P2-53: the child inherited the APP process's working directory. Under a
    // Finder launch that is `/`, so `open("data.csv")` looked at the filesystem
    // root, and in danger mode (where the other directory checks stand down)
    // nothing corrected it. Every other child tool resolves against the session
    // workspace; this one does now too.
    cmd.current_dir(crate::sandbox::Policy::current().workspace());
    crate::util::hide_console(&mut cmd);

    // v1.0.72 (audit P1-1): secret stripping used to be Windows-only, so on
    // macOS/Linux the model could read every API key straight out of
    // os.environ. The list is now applied on every platform.
    #[cfg(unix)]
    {
        cmd.env_clear();
        cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
        cmd.env("LANG", "C.UTF-8");
    }
    {
        // Strip any secret-bearing / proxy vars so model-controlled code can
        // never exfiltrate them via os.environ (applies to all platforms).
        for k in [
            "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN",
            "OPENAI_API_KEY", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
            "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "GEMINI_API_KEY",
            "GOOGLE_API_KEY", "AZURE_OPENAI_API_KEY", "OPENAI_API_BASE",
            "DEEPSEEK_API_KEY", "DASHSCOPE_API_KEY", "HF_TOKEN",
            "HUGGING_FACE_HUB_TOKEN", "ELEVENLABS_API_KEY", "SERPAPI_API_KEY",
            "TAVILY_API_KEY", "BRAVE_API_KEY", "GITHUB_TOKEN", "GITLAB_TOKEN",
            "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
            "http_proxy", "https_proxy", "all_proxy",
        ] {
            cmd.env_remove(k);
        }
    }
    #[cfg(windows)]
    {
        // H2: force UTF-8 so a Chinese-locale console (GBK) cannot produce
        // bytes that the reader below would reject as invalid UTF-8.
        cmd.env("PYTHONIOENCODING", "utf-8");
        cmd.env("PYTHONUTF8", "1");
    }

    // W3.1/G5a: keep the bundled interpreter self-contained — never read the
    // user's ~/.local / %APPDATA%\Python site-packages.
    cmd.env("PYTHONNOUSERSITE", "1");

    // v1.0.84: NEVER write bytecode caches.
    //
    // The bundled interpreter lives inside the app bundle, and its stdlib /
    // site-packages are imported from there. Without this, the first run writes
    // hundreds of `__pycache__/*.pyc` files INTO `Contents/Resources`, which
    // macOS "App Management" reports as an application trying to modify an
    // installed app — the permission dialog users kept seeing. Read-only
    // execution is also simply correct: the bundle is signed, so mutating it
    // invalidates the signature.
    cmd.env("PYTHONDONTWRITEBYTECODE", "1");

    // W3.1/G5b: point a bundled (relocatable) CPython at its own home/prefix so
    // it resolves its stdlib from the app resources, not the host.
    if let Some(dir) = crate::ast_scan::bundled_python_dir() {
        if std::path::Path::new(&python).parent() == Some(dir.as_path()) {
            let sep = if cfg!(windows) { ";" } else { ":" };
            cmd.env("PYTHONHOME", &dir);
            cmd.env(
                "PYTHONPATH",
                format!("{}{sep}{}", dir.display(), dir.join("Lib").display()),
            );
        }
    }

    // T-P1-13: lead its own process group, so the tree kill reaches a forked
    // grandchild instead of missing it and leaving the pipes held open.
    crate::tools::child_proc::own_process_group(&mut cmd);

    let mut child = cmd.spawn()?;
    let pid = child.id();
    let start = std::time::Instant::now();

    // Register the child so a hard-cancel can kill it (and its tree).
    let call_id = uuid::Uuid::new_v4().to_string();
    crate::process_registry::register_process(pid, &call_id);

    // Read stdout/stderr on dedicated threads immediately so a child that
    // writes more than the OS pipe buffer (~4KB on Windows) never blocks
    // try_wait() and gets falsely reported as a timeout.
    // H2: read raw bytes and decode lossily — reading to String would abort on
    // the first invalid-UTF8 byte and silently drop a GBK console's output.
    // P-fix: each complete line is forwarded to `on_progress` immediately so
    // the UI streams live command output instead of waiting for exit.
    //
    // T-P1-13: never joined (see `child_proc`). A forked grandchild that the
    // kill did not reach keeps the write end open, so `join()` was an unbounded
    // wait — the tool never returned and Stop could not reach it either.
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

    // Wait with timeout and cancel support: poll child status.
    let status = loop {
        // T-P2-52: `try_wait()?` returned early on an error WITHOUT unregistering
        // the pid, so the process registry kept a stale entry that a later Stop
        // or watchdog would act on.
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                crate::process_registry::unregister_process(pid);
                return Err(anyhow::anyhow!("python_exec: cannot poll the interpreter: {e}"));
            }
        }
        // Hard-cancel: kill the process tree immediately.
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
            // P25 task 3: structured timeout result — self-serve a larger timeout.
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

    let mut stdout = collect(&stdout_c);
    let mut stderr = collect(&stderr_c);
    // P1-42: the collector stops at 2 MiB. Say so instead of presenting the
    // prefix as the complete stdout/stderr (a trailing FAILED could be gone).
    if stdout_c.as_ref().is_some_and(|c| c.is_truncated()) {
        stdout.push_str(&format!(
            "\n[stdout was truncated at {} bytes during capture; the rest was NOT captured or returned.]",
            OUTPUT_BYTE_CAP
        ));
    }
    if stderr_c.as_ref().is_some_and(|c| c.is_truncated()) {
        stderr.push_str(&format!(
            "\n[stderr was truncated at {} bytes during capture; the rest was NOT captured or returned.]",
            OUTPUT_BYTE_CAP
        ));
    }
    let exit = status.code().unwrap_or(-1);

    // Friendly format
    let mut result = format!("exit_code={}\n", exit);
    if !stdout.trim().is_empty() {
        result.push_str(&format!("stdout:\n{}\n", stdout.trim_end()));
    }
    if !stderr.trim().is_empty() {
        result.push_str(&format!("stderr:\n{}\n", stderr.trim_end()));
    }
    if result.trim().is_empty() {
        result.push_str("(no output)");
    }
    Ok(result.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_has_required_code() {
        let t = PythonExecTool;
        let spec = t.spec();
        assert_eq!(spec.name, "python_exec");
        assert!(spec.parameters["required"].as_array().unwrap().contains(&serde_json::json!("code")));
    }

    #[test]
    fn empty_code_errors() {
        let t = PythonExecTool;
        let r = t.run(serde_json::json!({}));
        assert!(r.is_err());
    }

    #[test]
    fn timeout_kills_process() {
        let _g = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        // Run a 10s sleep with a 1s timeout: the process MUST be killed (P22).
        let t = PythonExecTool;
        let r = t.run(serde_json::json!({"code": "import time; time.sleep(10)", "timeout": 1}));
        // v3.0 R10-B: the timeout is a failed call (Err) whose text still
        // reports the timeout and the kill, so both the model and the job
        // runner keep the information they had.
        let err = r.expect_err("a timed-out call must be a failure, not a success");
        let out = err.to_string();
        assert!(out.contains("Tool timeout after 1s"), "output should report the timeout: {out}");
        assert!(out.contains("killed"), "output should say killed: {out}");
        assert_eq!(crate::process_registry::hanging_count(), 0, "no hanging processes on hard kill");
        crate::process_registry::reset_cancel();
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-83: with a configured ceiling of 1s the timeout message still said
    /// "max 600s", advising a retry that would be clamped straight back.
    #[test]
    fn p2_83_timeout_message_names_the_effective_ceiling() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        let err = crate::tool_timeout::with_limits(
            crate::tool_timeout::Limits { default_secs: 1, ceiling_secs: 1 },
            || PythonExecTool.run(serde_json::json!({"code": "import time; time.sleep(5)"})),
        )
        .expect_err("must time out");
        crate::process_registry::reset_cancel();
        let msg = err.to_string();
        assert!(msg.contains("Tool timeout after 1s"), "{msg}");
        assert!(msg.contains("max 1s"), "message must name the effective ceiling: {msg}");
        assert!(!msg.contains("max 600s"), "{msg}");
    }
}
