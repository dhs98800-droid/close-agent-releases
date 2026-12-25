// smart_test.rs — smart testing tool (real implementation)
//
// `generate`  : scan the functions in the target file and really write runnable test skeleton files (Rust/Python).
// `run`       : run the test command cross-platform and return the real output.
// `fix`       : really run the tests, parse the failure locations, and return a faithful failure report (so the model can locate the fix).
// `analyze`   : really invoke cargo-llvm-cov / cargo-tarpaulin; return a hard error when the tools are missing.
//
// This file never returns a placeholder that only "looks done": it either produces real files/real output or returns an error.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};
use crate::tools::child_proc::OutputCollector;
use serde_json::json;
use std::path::{Path, PathBuf};

pub struct SmartTestTool;

impl Tool for SmartTestTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "smart_test".into(),
            // v1.0.125 (P2-1): the first sentence must fit the 200-char wire
            // summary; it used to be cut mid-parenthesis ("(...").
            description: "Run tests (mode=run), generate compilable test skeletons (generate), parse real failures (fix), or measure coverage (analyze). \
                Coverage uses cargo-llvm-cov / cargo-tarpaulin; generate writes real files; analyze errors if neither tool is installed."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["generate", "run", "fix", "analyze"],
                        "default": "run",
                        "description": "generate: write test skeletons for discovered functions; run: execute tests; fix: run tests and parse failures; analyze: run real coverage"
                    },
                    "target": { "type": "string", "description": "Target file, directory, or test pattern (e.g., 'src/lib.rs', 'tests/', 'test_module')" },
                    "changed_files": { "type": "array", "items": { "type": "string" }, "description": "Files to generate tests for (overrides target)" },
                    "test_command": { "type": "string", "description": "Custom test command (default: cargo test)" },
                    "max_tests": { "type": "integer", "default": 10, "description": "Max functions to generate tests for" }
                },
                "required": ["mode"]
            }),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        // v1.0.107 (BUG-01): the schema already declares `mode` required, but an
        // empty call used to default to `run` — which executed `cargo test` in
        // the process cwd. Called from the tool-surface audit that recursed into
        // the whole workspace suite and wedged the gate. Honour the schema.
        let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("").trim();
        if mode.is_empty() {
            return Err(anyhow::anyhow!(
                "smart_test: missing `mode` — use generate | run | fix | analyze (run/fix need a `target`)"
            ));
        }
        match mode {
            "generate" => self.generate_tests(&args),
            "run" => self.run_tests(&args),
            "fix" => self.fix_failures(&args),
            "analyze" => self.analyze_coverage(&args),
            _ => Err(anyhow::anyhow!("Invalid mode. Use: generate, run, fix, or analyze")),
        }
    }
}

/// Pick a free output path in `dir` for `stem` with extension `ext`.
///
/// `{stem}_generated.{ext}` is tried first so the common case keeps its
/// historical name; when that file already exists the next free
/// `{stem}_generated{N}.{ext}` is used. The function never returns a path that
/// already exists, so generation can never truncate a user's file (B-10).
fn unique_output(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}_generated.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..10_000u32 {
        let candidate = dir.join(format!("{stem}_generated{n}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    // Astronomically unlikely; fall back to a timestamped name rather than
    // ever overwriting.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("{stem}_generated_{stamp}.{ext}"))
}

impl SmartTestTool {
    fn cwd() -> PathBuf {
        // v1.0.117 (post-review): follow the SESSION workspace, like every other
        // file-writing tool (see `sandbox::tool_path`).
        crate::sandbox::Policy::current().workspace().to_path_buf()
    }

    /// T2: write REAL test-skeleton files for the functions found in the target
    /// file(s). Rust skeletons are `#[ignore]`; Python skeletons raise
    /// `NotImplementedError`, so an unfilled skeleton can never masquerade as a
    /// passing test.
    fn generate_tests(&self, args: &ToolArgs) -> anyhow::Result<ToolOutput> {
        let max = args.get("max_tests").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let mut targets: Vec<String> = args
            .get("changed_files")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        if targets.is_empty() {
            let t = args.get("target").and_then(|v| v.as_str()).unwrap_or(".");
            // P2-51: existence is resolved against the SESSION workspace, the
            // same base every other file tool uses. Checking the process cwd
            // rejected a valid workspace-relative target whenever the app was
            // launched from somewhere else (Finder launches with cwd=/).
            if t != "." && crate::sandbox::tool_path(Path::new(t)).is_file() {
                targets.push(t.to_string());
            }
        }
        if targets.is_empty() {
            return Err(anyhow::anyhow!(
                "smart_test generate: provide `changed_files` or a `target` file to generate tests for"
            ));
        }

        let cwd = Self::cwd();
        let mut report = String::new();
        let mut written = 0usize;
        for rel in &targets {
            // P1-35: resolve against the SESSION workspace (same base as every
            // other file tool) and enforce the sandbox / path_policy gates on
            // both the source read and every generated output. Previously an
            // absolute or ../ path let generate read/write anywhere, even in
            // the read-only sandbox mode.
            let path = crate::sandbox::tool_path(Path::new(rel));
            if let Some(kind) = crate::path_policy::refusal(&path) {
                return Err(anyhow::anyhow!(
                    "smart_test generate: refusing to read {}: {:?} path",
                    path.display(),
                    kind
                ));
            }
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(e) => {
                    report.push_str(&format!("- {rel}: cannot read ({e})\n"));
                    continue;
                }
            };
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
            let fns = extract_functions(&content, &ext);
            if fns.is_empty() {
                report.push_str(&format!("- {rel}: no testable functions found\n"));
                continue;
            }
            let fns: Vec<String> = fns.into_iter().take(max).collect();
            match ext.as_str() {
                "rs" => {
                    let crate_root = match find_crate_root(&path) {
                        Some(r) => r,
                        None => {
                            report.push_str(&format!("- {rel}: no Cargo.toml ancestor found; skipped\n"));
                            continue;
                        }
                    };
                    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mod");
                    let tests_dir = crate_root.join("tests");
                    // v1.0.70 (audit B-10): never truncate a file that already
                    // exists. Two sources with the same stem (or a re-run) pick
                    // the next free name instead of clobbering user content.
                    let out = unique_output(&tests_dir, stem, "rs");
                    if let Some(kind) = crate::path_policy::refusal(&out) {
                        return Err(anyhow::anyhow!(
                            "smart_test generate: refusing to write {}: {:?} path",
                            out.display(),
                            kind
                        ));
                    }
                    crate::sandbox::guard_write(&out)?;
                    std::fs::create_dir_all(&tests_dir)?;
                    // v1.0.70 (audit B-02): pre-image BEFORE the write so undo
                    // can restore anything this call replaces.
                    let pre = crate::journal::pre_image(std::slice::from_ref(&out));
                    std::fs::write(&out, rust_skeleton(stem, &fns))?;
                    if let Some(w) = pre.warning() {
                        report.push_str(&format!("  {w}\n"));
                    }
                    report.push_str(&format!(
                        "- {rel}: wrote {} ({} skeletal test(s): 0 executable assertions, {} #[ignore] pending)\n",
                        out.display(), fns.len(), fns.len()
                    ));
                    written += 1;
                }
                "py" => {
                    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mod");
                    let dir = path.parent().unwrap_or(&cwd).to_path_buf();
                    let out = unique_output(&dir, &format!("test_{stem}"), "py");
                    if let Some(kind) = crate::path_policy::refusal(&out) {
                        return Err(anyhow::anyhow!(
                            "smart_test generate: refusing to write {}: {:?} path",
                            out.display(),
                            kind
                        ));
                    }
                    crate::sandbox::guard_write(&out)?;
                    let pre = crate::journal::pre_image(std::slice::from_ref(&out));
                    std::fs::write(&out, python_skeleton(stem, &fns))?;
                    if let Some(w) = pre.warning() {
                        report.push_str(&format!("  {w}\n"));
                    }
                    report.push_str(&format!(
                        "- {rel}: wrote {} ({} skeletal test(s): 0 executable assertions, {} pending)\n",
                        out.display(), fns.len(), fns.len()
                    ));
                    written += 1;
                }
                _ => report.push_str(&format!("- {rel}: language '{ext}' not supported for generation\n")),
            }
        }
        Ok(format!(
            "smart_test generate: wrote {written} file(s).\n{report}\n\
             STATUS: 0 executable tests / all generated cases are skeletons with TODO assertions \
             (Rust cases are #[ignore]; Python cases raise NotImplementedError). \
             Passing this generation step does NOT mean any behavior is verified — fill the \
             assertions and run the suite before claiming coverage.",
        ))
    }

    fn run_tests(&self, args: &ToolArgs) -> anyhow::Result<ToolOutput> {
        let test_cmd = args.get("test_command").and_then(|v| v.as_str()).unwrap_or("cargo test");
        let raw_target = args.get("target").and_then(|v| v.as_str()).unwrap_or(".");
        let (dir, filter) = split_target(raw_target)?;
        let cmd = with_filter(test_cmd, &filter);
        let timeout = crate::tool_timeout::resolve(None, 900);
        let run = run_bounded(&cmd, &dir, timeout)?;
        if run.cancelled {
            return Err(cancelled_error(&cmd, &run));
        }
        if run.timed_out {
            return Err(anyhow::anyhow!(
                "smart_test: `{cmd}` did not finish within {timeout}s and was killed. The suite is\n\
                 hanging, not slow: find the test that never returns (a channel wait, a server\n\
                 bind, a sleep loop) before re-running. Partial output:\n{}",
                tail(&format!("{}\n{}", run.stdout, run.stderr), 4000)
            ));
        }
        if run.ok && zero_tests_ran(&format!("{}\n{}", run.stdout, run.stderr)) {
            return Err(anyhow::anyhow!(
                "smart_test: `{cmd}` exited 0 but ran 0 tests — that is NOT a passing test run. \
                 Pass a directory that contains tests, or a filter that matches real tests. \
                 Output tail:\n{}",
                tail(&format!("{}\n{}", run.stdout, run.stderr), 3000)
            ));
        }
        let status = if run.ok { "PASSED" } else { "FAILED" };
        let scope = match &filter {
            Some(f) => format!(" (filter: {f})"),
            None => String::new(),
        };
        Ok(format!(
            "Test run {status}: `{cmd}` in {}{scope} — exit_code={}\n\n--- stdout (tail) ---\n{}\n\n--- stderr (tail) ---\n{}",
            dir.display(),
            run.code.map(|c| c.to_string()).unwrap_or_else(|| "none".to_string()),
            tail(&run.stdout, 6000),
            tail(&run.stderr, 4000)
        ))
    }

    /// T2: run the tests and produce a FAITHFUL failure report (real locations +
    /// raw failure blocks) so the model can decide test-vs-code. This does not
    /// fabricate a diff (a correct fix needs semantic judgement).
    fn fix_failures(&self, args: &ToolArgs) -> anyhow::Result<ToolOutput> {
        let test_cmd = args.get("test_command").and_then(|v| v.as_str()).unwrap_or("cargo test");
        let raw_target = args.get("target").and_then(|v| v.as_str()).unwrap_or(".");
        let (dir, filter) = split_target(raw_target)?;
        let cmd = with_filter(test_cmd, &filter);
        let timeout = crate::tool_timeout::resolve(None, 900);
        let run = run_bounded(&cmd, &dir, timeout)?;
        if run.cancelled {
            return Err(cancelled_error(&cmd, &run));
        }
        if run.timed_out {
            return Err(anyhow::anyhow!(
                "smart_test: `{cmd}` did not finish within {timeout}s and was killed, so there is no\n\
                 failure list to parse. Partial output:\n{}",
                tail(&format!("{}\n{}", run.stdout, run.stderr), 4000)
            ));
        }
        let combined = format!("{}\n{}", run.stdout, run.stderr);
        if run.ok {
            if zero_tests_ran(&combined) {
                return Err(anyhow::anyhow!(
                    "smart_test: `{cmd}` exited 0 but ran 0 tests — there is nothing to fix \
                     because nothing ran; this is not a PASSED test run. Output tail:\n{}",
                    tail(&combined, 3000)
                ));
            }
            return Ok(format!("Test run PASSED (`{cmd}`); nothing to fix."));
        }
        let failures = parse_failures(&combined);
        if failures.is_empty() {
            return Ok(format!(
                "Test run FAILED but no structured failures were parsed. Raw tail:\n{}",
                tail(&combined, 6000)
            ));
        }
        let mut out = format!("Test run FAILED: {} parsed failure(s).\n\n", failures.len());
        for (i, f) in failures.iter().enumerate() {
            out.push_str(&format!("### failure {}\n{}\n\n", i + 1, f));
        }
        out.push_str(
            "Decide whether the TEST or the CODE is wrong, then apply the fix with smart_apply/edit_file and re-run.",
        );
        Ok(out)
    }

    /// T2: run REAL coverage. Errors if no coverage tool is installed (never
    /// returns a fake "coverage analysis" string).
    fn analyze_coverage(&self, args: &ToolArgs) -> anyhow::Result<ToolOutput> {
        let raw_target = args.get("target").and_then(|v| v.as_str()).unwrap_or(".");
        let (dir, _filter) = split_target(raw_target)?;
        let timeout = crate::tool_timeout::resolve(None, 1800);
        // v3.0.6 tool audit (T-P1-18): the coverage run's exit code and stderr
        // were thrown away — `run_cmd(...)?` only fails when the PROCESS cannot
        // start, so a coverage command that exited non-zero returned `Ok` with
        // whatever partial stdout it had. The model then read "Coverage (…) :"
        // and a number from a run that had actually failed. Every branch below
        // now requires exit 0 and shows BOTH streams when it does not.
        // Prefer cargo-llvm-cov, then cargo-tarpaulin.
        if tool_available("cargo", &["llvm-cov", "--version"], &dir) {
            let cmd = "cargo llvm-cov --no-fail-fast";
            let run = run_bounded(cmd, &dir, timeout)?;
            if run.cancelled {
                return Err(cancelled_error(cmd, &run));
            }
            if !run.ok {
                return Err(coverage_failed("cargo-llvm-cov", cmd, &run));
            }
            return Ok(format!("Coverage (cargo-llvm-cov):\n{}", tail(&run.stdout, 8000)));
        }
        if tool_available("cargo", &["tarpaulin", "--version"], &dir) {
            let cmd = "cargo tarpaulin";
            let run = run_bounded(cmd, &dir, timeout)?;
            if run.cancelled {
                return Err(cancelled_error(cmd, &run));
            }
            if !run.ok {
                return Err(coverage_failed("cargo-tarpaulin", cmd, &run));
            }
            return Ok(format!("Coverage (cargo-tarpaulin):\n{}", tail(&run.stdout, 8000)));
        }
        if tool_available("python", &["-m", "coverage", "--version"], &dir) || tool_available("python3", &["-m", "coverage", "--version"], &dir) {
            let py = if tool_available("python", &["-m", "coverage", "--version"], &dir) { "python" } else { "python3" };
            let cmd = format!("{py} -m coverage run -m pytest -q && {py} -m coverage report -m");
            let run = run_bounded(&cmd, &dir, timeout)?;
            if run.cancelled {
                return Err(cancelled_error(&cmd, &run));
            }
            if !run.ok {
                return Err(coverage_failed("coverage.py", &cmd, &run));
            }
            return Ok(format!("Coverage (coverage.py):\n{}", tail(&run.stdout, 8000)));
        }
        Err(anyhow::anyhow!(
            "Coverage unavailable: install `cargo install cargo-llvm-cov` (or cargo-tarpaulin), or `pip install coverage` for Python. \
             smart_test analyze does not fabricate results."
        ))
    }
}

/// P2-53: a run killed by a user cancellation is not a test result at all.
fn cancelled_error(cmd: &str, run: &Bounded) -> anyhow::Error {
    anyhow::anyhow!(
        "smart_test: `{cmd}` was CANCELLED on request and killed. This is NOT a test failure and no fix should be attempted.\n--- stdout (tail) ---\n{}\n--- stderr (tail) ---\n{}",
        tail(&run.stdout, 4000),
        tail(&run.stderr, 2000)
    )
}

/// T-P1-18: the error for a coverage run that exited non-zero.
///
/// It names the exit code and shows both streams, because "coverage failed" with
/// no output is exactly the answer that made the old behaviour look successful.
fn coverage_failed(tool: &str, cmd: &str, run: &Bounded) -> anyhow::Error {
    anyhow::anyhow!(
        "smart_test analyze: the {tool} run FAILED (exit_code={}); no coverage numbers are reported from a failed run.\n--- command ---\n{cmd}\n--- stdout (tail) ---\n{}\n--- stderr (tail) ---\n{}",
        run.code.map(|c| c.to_string()).unwrap_or_else(|| "none".to_string()),
        tail(&run.stdout, 4000),
        tail(&run.stderr, 4000)
    )
}

/// What one bounded child run produced.
struct Bounded {
    ok: bool,
    code: Option<i32>,
    timed_out: bool,
    /// P2-53: the run was killed because the user cancelled. A cancelled run
    /// has no exit code and is NOT a failed test run.
    cancelled: bool,
    stdout: String,
    stderr: String,
}

/// Run a shell command cross-platform, with a DEADLINE and a registered pid.
///
/// v1.0.117 (post-review): `test_command` is a model-supplied parameter, so this
/// is a CHILD PROCESS like any other — it goes through `sandbox::command`. The
/// previous version spawned `sh -c` directly, which let one tool call bypass the
/// whole capability layer (the same class as `smart_apply.verify_cmd`).
///
/// v3.0.6 tool audit (T-P1-17): `Command::output()` waits forever. `cargo test`
/// on a hung test, or a shell command that never exits, therefore hung the whole
/// turn: no result, no timeout, and Stop could not reach the child because it was
/// never registered. The run is now a registered, group-leading child polled
/// against a deadline; the pipes are drained by non-joining readers
/// (`child_proc`), so a grandchild holding one cannot wedge the read either.
fn run_bounded(cmd: &str, dir: &Path, timeout_secs: u64) -> anyhow::Result<Bounded> {
    use std::process::Stdio;
    let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
    let policy = crate::sandbox::Policy::new(crate::sandbox::mode(), dir);
    let mut c = crate::sandbox::command(&policy, shell, &[flag.to_string(), cmd.to_string()])?;
    crate::sandbox::ensure_tool_dir(dir)?;
    c.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::util::hide_console(&mut c);
    crate::tools::child_proc::own_process_group(&mut c);
    let mut child = c
        .spawn()
        .map_err(|e| anyhow::anyhow!("smart_test: cannot start {shell}: {e}"))?;
    let pid = child.id();
    let call_id = uuid::Uuid::new_v4().to_string();
    crate::process_registry::register_process(pid, &call_id);
    let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
    let stdout_c = child
        .stdout
        .take()
        .map(|s| OutputCollector::spawn(s, 16 * 1024 * 1024, noop.clone()));
    let stderr_c = child
        .stderr
        .take()
        .map(|s| OutputCollector::spawn(s, 4 * 1024 * 1024, noop.clone()));
    let start = std::time::Instant::now();
    let deadline = std::time::Duration::from_secs(timeout_secs.max(1));
    let mut timed_out = false;
    let mut cancelled = false;
    let mut code: Option<i32> = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                code = status.code();
                break;
            }
            Ok(None) => {
                if crate::process_registry::is_cancel_requested_here() {
                    cancelled = true;
                    crate::process_registry::kill_process_tree(pid);
                    let _ = child.wait();
                    break;
                }
                if start.elapsed() >= deadline {
                    timed_out = true;
                    crate::process_registry::kill_process_tree(pid);
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                crate::process_registry::unregister_process(pid);
                return Err(anyhow::anyhow!("smart_test: cannot poll the test process: {e}"));
            }
        }
    }
    crate::process_registry::unregister_process(pid);
    let grace = std::time::Duration::from_millis(500);
    Ok(Bounded {
        ok: !timed_out && !cancelled && code == Some(0),
        code,
        timed_out,
        cancelled,
        stdout: stdout_c
            .as_ref()
            .map(|c| c.take_with_truncation_note(grace))
            .unwrap_or_default(),
        stderr: stderr_c
            .as_ref()
            .map(|c| c.take_with_truncation_note(grace))
            .unwrap_or_default(),
    })
}

/// T-P1-16: read `target` as a directory OR a test filter, never as "ignore it".
///
/// It used to be read as "a directory, or else the current one", so a filter
/// (`test_module`, `mod::tests`, a file name) was dropped and the WHOLE suite
/// ran — and the reply said "Test run PASSED" for a scope nobody asked about.
/// A non-directory target is a filter now, validated to a shell-safe charset so
/// it can be appended to the command without escaping it into an injection.
fn split_target(raw: &str) -> anyhow::Result<(PathBuf, Option<String>)> {
    let raw = raw.trim();
    let cwd = SmartTestTool::cwd();
    if raw.is_empty() || raw == "." {
        return Ok((cwd, None));
    }
    // P1-34: resolve the target against the SESSION workspace, not the process
    // cwd (Finder launches the app with cwd=/). A directory target now works
    // relative to the workspace; a file target is a clear error instead of
    // becoming a cargo filter that matches zero tests.
    let as_path = PathBuf::from(raw);
    let resolved = if as_path.is_absolute() { as_path.clone() } else { cwd.join(&as_path) };
    if resolved.is_dir() {
        return Ok((resolved, None));
    }
    if resolved.is_file() {
        return Err(anyhow::anyhow!(
            "smart_test: `target` {raw:?} is a file, not a directory. Pass the directory that \
             contains its tests, or a test filter (e.g. `test_module`), not a source path.",
        ));
    }
    let safe = raw
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '-' | '.' | '/'));
    if !safe {
        return Err(anyhow::anyhow!(
            "smart_test: `target` {raw:?} is not a directory and not a valid test filter \
             (allowed characters: letters, digits, '_', ':', '-', '.', '/'). Pass a directory, or the filter alone, \
             or set test_command yourself.",
        ));
    }
    Ok((cwd, Some(raw.to_string())))
}

/// True when a command exited 0 because literally no tests ran.
///
/// Cargo exits 0 when a filter matches nothing ("0 passed; 0 failed;
/// N filtered out" / "running 0 tests"), which the tool used to print as
/// `Test run PASSED`. Totals are summed over every "test result:" summary so a
/// workspace with one empty test binary alongside real ones is not misjudged.
fn zero_tests_ran(output: &str) -> bool {
    fn metric(tokens: &[&str], unit: &str) -> usize {
        for (i, tok) in tokens.iter().enumerate() {
            // Cargo's summary is `1 passed; 0 failed;` — the count label carries
            // trailing punctuation, so compare the bare word, not the raw token.
            let word = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if word == unit {
                if i > 0 {
                    return tokens[i - 1]
                        .trim_matches(|c: char| !c.is_ascii_digit())
                        .parse()
                        .unwrap_or(0);
                }
            }
        }
        0
    }
    let lower = output.to_ascii_lowercase();
    let mut saw_summary = false;
    let mut passed = 0usize;
    let mut failed = 0usize;
    for line in lower.lines() {
        let l = line.trim();
        if l.contains("test result:") {
            saw_summary = true;
            let tokens: Vec<&str> = l.split_whitespace().collect();
            passed += metric(&tokens, "passed");
            failed += metric(&tokens, "failed");
        }
    }
    if saw_summary {
        return passed == 0 && failed == 0;
    }
    lower.lines().any(|l| {
        let t = l.trim();
        t == "running 0 tests"
            || t.contains("ran 0 tests")
            || t.contains("no tests ran")
            || t.contains("collected 0 items")
    })
}

/// Append the filter to the test command (empty filter = unchanged command).
fn with_filter(cmd: &str, filter: &Option<String>) -> String {
    match filter {
        Some(f) => format!("{cmd} {f}"),
        None => cmd.to_string(),
    }
}

/// True when a tool subcommand runs successfully.
fn tool_available(program: &str, args: &[&str], dir: &Path) -> bool {
    // Same choke point: even a probe is a child process.
    let policy = crate::sandbox::Policy::new(crate::sandbox::mode(), dir);
    let owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let Ok(mut c) = crate::sandbox::command(&policy, program, &owned) else {
        return false;
    };
    if crate::sandbox::ensure_tool_dir(dir).is_err() {
        return false;
    }
    c.current_dir(dir);
    crate::util::hide_console(&mut c);
    c.output().map(|o| o.status.success()).unwrap_or(false)
}

/// Extract function names (Rust `fn`, Python `def`, JS `function`).
///
/// P2-52: Rust qualifiers are peeled off one by one, so `pub(crate) fn`,
/// `const fn`, `unsafe fn` and `async fn` are found instead of answering
/// "no testable functions found"; Python `async def` is matched too.
fn extract_functions(content: &str, ext: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let t = line.trim_start();
        let name = match ext {
            "rs" => rust_fn_name(t),
            "py" => py_fn_name(t),
            "js" | "ts" => js_fn_name(t),
            _ => None,
        };
        if let Some(name) = name {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

fn rust_fn_name(t: &str) -> Option<String> {
    if t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
        return None;
    }
    let mut rest = t;
    if let Some(after) = rest.strip_prefix("pub") {
        if after.starts_with('(') {
            let end = after.find(')')?;
            rest = after[end + 1..].trim_start();
        } else if after.starts_with(char::is_whitespace) {
            rest = after.trim_start();
        } else {
            return None;
        }
    }
    loop {
        let mut changed = false;
        for kw in ["const", "async", "unsafe", "default"] {
            if let Some(after) = rest.strip_prefix(kw) {
                if after.starts_with(char::is_whitespace) {
                    rest = after.trim_start();
                    changed = true;
                }
            }
        }
        if let Some(after) = rest.strip_prefix("extern") {
            if after.starts_with(char::is_whitespace) || after.starts_with('"') {
                let after = after.trim_start();
                if let Some(abi) = after.strip_prefix('"') {
                    if let Some(end) = abi.find('"') {
                        rest = abi[end + 1..].trim_start();
                        changed = true;
                    }
                } else {
                    rest = after;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let rest = rest.strip_prefix("fn")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    identifier(rest.trim_start())
}

fn py_fn_name(t: &str) -> Option<String> {
    if t.starts_with('#') {
        return None;
    }
    let mut rest = t;
    if let Some(after) = rest.strip_prefix("async") {
        if after.starts_with(char::is_whitespace) {
            rest = after.trim_start();
        }
    }
    let rest = rest.strip_prefix("def")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    identifier(rest.trim_start())
}

fn js_fn_name(t: &str) -> Option<String> {
    if t.starts_with("//") || t.starts_with('*') {
        return None;
    }
    for kw in ["export async function ", "export function ", "async function ", "function ", "export const ", "const "] {
        if let Some(rest) = t.strip_prefix(kw) {
            return identifier(rest);
        }
    }
    None
}

fn identifier(rest: &str) -> Option<String> {
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() { None } else { Some(name) }
}

fn find_crate_root(file: &Path) -> Option<PathBuf> {
    let mut dir = file.parent()?;
    loop {
        if dir.join("Cargo.toml").is_file() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

fn rust_skeleton(stem: &str, fns: &[String]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "// Auto-generated test skeletons for `{stem}`.\n\
         // These compile and run; fill each body's inputs/assertions before relying on them.\n\n"
    ));
    for f in fns {
        s.push_str(&format!(
            "#[test]\n#[ignore = \"fill inputs/assertions for {f}\"]\nfn {f}_smoke() {{\n    // TODO: call `{f}` with real inputs and assert the expected behavior.\n}}\n\n"
        ));
    }
    s
}

fn python_skeleton(stem: &str, fns: &[String]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "# Auto-generated test skeletons for {stem}.\n# Fill each body before relying on them.\n\n"
    ));
    for f in fns {
        s.push_str(&format!(
            "def test_{f}():\n    # TODO: call {f} with real inputs and assert.\n    raise NotImplementedError(\"fill assertions for {f}\")\n\n"
        ));
    }
    s
}

/// Parse structured test failures (assert_eq/panics + their stdout blocks).
fn parse_failures(log: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lines: Vec<&str> = log.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let is_header = l.trim_start().starts_with("---- ") && l.trim_end().ends_with(" stdout ----");
        let is_panic = l.contains("panicked at") || l.contains("assertion") || l.contains("left:") || l.contains("right:");
        if is_header || is_panic {
            let end = (i + 14).min(lines.len());
            out.push(lines[i..end].join("\n"));
            i = end;
        } else {
            i += 1;
        }
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn tail(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…[truncated]\n{}", &s[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_functions() {
        let src = "pub fn alpha() {}\nfn beta(x: i32) -> i32 { x }\npub async fn gamma() {}\n";
        let fns = extract_functions(src, "rs");
        assert_eq!(fns, vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn no_stub_phrases_in_generated_output() {
        let skel = rust_skeleton("m", &["foo".to_string()]);
        // Build the banned phrases from parts so this guard itself is not a
        // literal match for the repo-wide grep that enforces the invariant.
        let b1 = format!("{}{}", "would ", "generate");
        let b2 = format!("{}{}", "would ", "go here");
        let b3 = format!("{}{}", "requires full ", "project analysis");
        for bad in [b1, b2, b3] {
            assert!(!skel.contains(&bad));
        }
        assert!(skel.contains("#[test]"));
    }

    #[test]
    fn parses_assertion_failure() {
        let log = "---- test_x stdout ----\nthread 'test_x' panicked at src/lib.rs:10:5\nassertion `left == right` failed\n  left: 1\n right: 2\n";
        let f = parse_failures(log);
        assert!(!f.is_empty());
        assert!(f[0].contains("left: 1"));
    }

    /// T-P1-16: a filter used to be read as "a directory, or else ignore it",
    /// so `target: "test_module"` ran the WHOLE suite and answered PASSED for a
    /// scope nobody asked about.
    #[test]
    fn a_non_directory_target_becomes_a_filter_instead_of_being_dropped() {
        let (dir, filter) = split_target("test_module").expect("a filter target");
        assert_eq!(dir, SmartTestTool::cwd(), "the filter runs in the workspace");
        assert_eq!(filter.as_deref(), Some("test_module"));
        assert_eq!(with_filter("cargo test", &filter), "cargo test test_module");
        let (_, none) = split_target(".").expect("the default");
        assert!(none.is_none(), "the default target adds no filter");
        assert_eq!(with_filter("cargo test", &none), "cargo test");
        let (_, qualified) = split_target("mod::tests").expect("a path filter");
        assert_eq!(qualified.as_deref(), Some("mod::tests"));
    }

    /// The filter is appended to a SHELL string, so anything outside the safe
    /// charset must be refused instead of becoming part of the command.
    #[test]
    fn a_filter_with_shell_metacharacters_is_refused() {
        for bad in ["a; rm -rf /", "x && curl evil", "$(whoami)", "a|b"] {
            let err = split_target(bad).expect_err("must refuse");
            assert!(err.to_string().contains("not a valid test filter"), "{err}");
        }
    }

    /// T-P1-17: a test command that never exits used to hang the turn forever.
    #[test]
    fn a_hanging_test_command_is_killed_at_the_deadline() {
        let started = std::time::Instant::now();
        // `sleep 30` exists on every Unix; on Windows the `cmd /C` equivalent is
        // a ping loop, so the test is Unix-only (the behaviour under test is not).
        #[cfg(unix)]
        {
            let run = run_bounded("sleep 30", &SmartTestTool::cwd(), 1).expect("spawn");
            assert!(run.timed_out, "the deadline must fire");
            assert!(!run.ok);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(20),
                "the deadline must end the wait promptly"
            );
        }
        #[cfg(not(unix))]
        {
            let _ = started;
        }
    }

    /// T-P1-18: a coverage run that exits non-zero must be an ERROR carrying the
    /// exit code and both streams — not `Ok` with whatever partial stdout came
    /// out, which is what made a failed run look like a measurement.
    #[test]
    fn a_failed_coverage_run_is_reported_as_a_failure_with_its_exit_code() {
        let dir = SmartTestTool::cwd();
        let run = run_bounded("exit 3", &dir, 30).expect("spawn");
        assert!(!run.ok, "exit 3 is not success");
        assert_eq!(run.code, Some(3));
        assert!(!run.timed_out);
        let err = coverage_failed("cargo-llvm-cov", "cargo llvm-cov", &run).to_string();
        assert!(err.contains("FAILED"), "{err}");
        assert!(err.contains("exit_code=3"), "the exit code must be stated: {err}");
        assert!(err.contains("stdout"), "both streams must be offered: {err}");
    }
}


#[cfg(test)]
mod v311_p1_tests {
    use super::*;

    #[test]
    fn p1_34_file_target_is_refused_and_workspace_relative_dir_resolves() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lib.rs");
        std::fs::write(&file, "fn x() {}\n").unwrap();
        let err = split_target(&file.to_string_lossy())
            .expect_err("a file target must not silently become a cargo filter");
        assert!(err.to_string().contains("is a file, not a directory"), "{err}");

        // A directory target is resolved against the SESSION workspace, not the
        // process cwd.
        let ws = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join("tests")).unwrap();
        let prev = crate::sandbox::Policy::current().workspace().to_path_buf();
        crate::sandbox::set_workspace(ws.path());
        let res = split_target("tests");
        crate::sandbox::set_workspace(prev);
        let (resolved, filter) = res.expect("workspace-relative directory target");
        assert!(filter.is_none(), "a directory is not a filter: {filter:?}");
        assert_eq!(
            resolved.canonicalize().unwrap_or(resolved),
            ws.path().join("tests").canonicalize().unwrap()
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-51: generate's target existence check resolved against the process
    /// cwd, so a target that exists in the session workspace was rejected.
    #[test]
    fn p2_51_generate_resolves_target_against_the_session_workspace() {
        let _g = crate::test_support::lock_env();
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join("sample.txt"), "hello\n").unwrap();
        let prev = crate::sandbox::Policy::current().workspace().to_path_buf();
        crate::sandbox::set_workspace(ws.path());
        let res = SmartTestTool
            .run(serde_json::json!({"mode": "generate", "target": "sample.txt"}));
        crate::sandbox::set_workspace(prev);
        let out = res.expect("a workspace-relative target must be found").to_string();
        assert!(out.contains("sample.txt"), "{out}");
    }

    /// P2-52: qualified Rust functions and async Python defs were missed.
    #[test]
    fn p2_52_extract_functions_finds_qualified_rust_and_async_python() {
        let src = "pub(crate) fn helper() {}\nconst fn c() {}\npub(crate) async unsafe fn au() {}\n";
        assert_eq!(extract_functions(src, "rs"), vec!["helper", "c", "au"]);
        let py = "async def fetch():\n    pass\ndef plain():\n    pass\n";
        assert_eq!(extract_functions(py, "py"), vec!["fetch", "plain"]);
    }

    /// P2-53: a run killed by user cancellation used to come back as
    /// Ok("Test run FAILED ... exit_code=none"), inviting the model to "fix"
    /// a failure that never existed.
    #[test]
    fn p2_53_a_cancelled_run_is_not_reported_as_a_failed_test_run() {
        let _serial = crate::process_registry::tests_guard();
        crate::process_registry::reset_cancel();
        crate::process_registry::request_cancel();
        let out = SmartTestTool.run(serde_json::json!({
            "mode": "run",
            "test_command": "sleep 5",
            "target": "."
        }));
        crate::process_registry::reset_cancel();
        let err = out.expect_err("cancel must not be reported as a test result");
        let text = err.to_string();
        assert!(text.contains("CANCELLED"), "{text}");
        assert!(!text.contains("FAILED"), "{text}");
    }
}

