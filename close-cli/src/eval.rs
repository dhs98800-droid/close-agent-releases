//! v1.0.117 (M6) — the eval runner behind `close eval run`.
//!
//! Ten tasks in three shapes:
//!   * `code`    — a throwaway crate with a failing test; the agent must make
//!                 `cargo test` pass. The TEST decides, not the model's prose.
//!   * `browser` — a local fixture page; the agent drives a real headless
//!                 browser, and the check reads the live page afterwards.
//!   * `ui`      — the real app in WebKit via `tests/ui/run_acceptance.sh`,
//!                 plus a screenshot ink check (pngstats) on the produced PNG.
//!
//! Everything that decides pass/fail is deterministic. The model is only the
//! actor, so two runs differing by more than one task means the tasks are too
//! loose — not that the model was unlucky.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

pub struct TaskResult {
    pub id: String,
    pub kind: String,
    pub passed: bool,
    pub skipped: bool,
    pub steps: usize,
    pub model_calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub duration_ms: u128,
    pub detail: String,
}

impl TaskResult {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "passed": self.passed,
            "skipped": self.skipped,
            "steps": self.steps,
            "model_calls": self.model_calls,
            "tokens": { "prompt": self.prompt_tokens, "completion": self.completion_tokens },
            "duration_ms": self.duration_ms,
            "detail": self.detail,
        })
    }
}

fn skipped(id: &str, kind: &str, why: &str) -> TaskResult {
    TaskResult {
        id: id.to_string(),
        kind: kind.to_string(),
        passed: false,
        skipped: true,
        steps: 0,
        model_calls: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        duration_ms: 0,
        detail: why.to_string(),
    }
}

/// A task that could not even be loaded or dispatched. Recorded as a FAILED
/// result so one broken task file does not abort the whole suite.
fn failed(id: &str, kind: &str, detail: String) -> TaskResult {
    TaskResult {
        id: id.to_string(),
        kind: kind.to_string(),
        passed: false,
        skipped: false,
        steps: 0,
        model_calls: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        duration_ms: 0,
        detail,
    }
}

fn log_result(r: &TaskResult) {
    eprintln!(
        "[{}] {} {} steps={} tokens={}+{} {}ms",
        if r.skipped { "SKIP" } else if r.passed { "PASS" } else { "FAIL" },
        r.id,
        r.kind,
        r.steps,
        r.prompt_tokens,
        r.completion_tokens,
        r.duration_ms
    );
}

fn copy_dir(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// One HTTP response per connection, enough for a static fixture page.
fn serve_fixtures(listener: TcpListener, root: PathBuf) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = s.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .trim_start_matches('/')
                .to_string();
            let file = root.join(if path.is_empty() { "index.html" } else { &path });
            let (status, body) = match std::fs::read(&file) {
                Ok(b) => ("200 OK", b),
                Err(_) => ("404 Not Found", b"not found".to_vec()),
            };
            let ctype = if path.ends_with(".html") || path.is_empty() {
                "text/html; charset=utf-8"
            } else {
                "text/plain; charset=utf-8"
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.write_all(&body);
        }
    });
}

/// Run the browser tool and return its text output.
fn browser_action(args: Value) -> anyhow::Result<String> {
    use close_core::tool::Tool;
    let tool = close_core::tools::browser::BrowserTool;
    tool.run(close_core::tool::ToolArgs::from(args))
}

// ------------------------------------------------------------------- kinds ---

fn run_code(root: &Path, task: &Value, provider: Option<&str>, cap: usize) -> anyhow::Result<TaskResult> {
    let id = task["id"].as_str().unwrap_or("code").to_string();
    let fixture = task["fixture"].as_str().unwrap_or("");
    let prompt = task["prompt"].as_str().unwrap_or("");
    let max_steps = task["max_steps"].as_u64().map(|n| (n as usize).min(cap)).unwrap_or(cap);
    let test_cmd = task["check"]["test_cmd"].as_str().unwrap_or("cargo test -q");

    let src = root.join("evals/fixtures").join(fixture);
    if !src.is_dir() {
        return Ok(skipped(&id, "code", &format!("fixture {} is missing", src.display())));
    }
    let tmp = tempfile::tempdir()?;
    copy_dir(&src, tmp.path())?;
    // Keep cargo's state inside the sandbox workspace: M4 denies writes to
    // ~/.cargo, and a denied registry lock would fail the task for the wrong
    // reason.
    // Restore afterwards: the UI tasks run later in the same process and must
    // NOT inherit a CARGO_HOME pointing at this (soon deleted) temp dir.
    let prev_env: Vec<(&str, Option<std::ffi::OsString>)> = ["CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_NET_OFFLINE"]
        .iter()
        .map(|k| (*k, std::env::var_os(k)))
        .collect();
    std::env::set_var("CARGO_HOME", tmp.path().join(".cargo"));
    std::env::set_var("CARGO_TARGET_DIR", tmp.path().join("target"));
    std::env::set_var("CARGO_NET_OFFLINE", "true");

    let started = Instant::now();
    let ov = crate::ProviderOverrides::default();
    // The tools resolve relative paths against the PROCESS cwd, not
    // `AgentConfig.cwd` (that field drives the prompt, journal and sandbox).
    // Without this, `edit_file("src/lib.rs")` edits the repo, not the fixture.
    let previous = std::env::current_dir()?;
    std::env::set_current_dir(tmp.path())?;
    let outcome = crate::run_agent_in(tmp.path(), prompt, max_steps, false, provider, false, Some(0.0), &ov, None);
    std::env::set_current_dir(&previous)?;
    let outcome = match outcome {
        Ok(o) => o,
        Err(e) => {
            for (key, value) in prev_env {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
            return Ok(TaskResult {
                id,
                kind: "code".into(),
                passed: false,
                skipped: false,
                steps: 0,
                model_calls: 0,
                prompt_tokens: 0,
                completion_tokens: 0,
                duration_ms: started.elapsed().as_millis(),
                detail: format!("agent error: {e}"),
            });
        }
    };
    for (key, value) in prev_env {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
    let duration_ms = started.elapsed().as_millis();

    // The task author writes the check as a shell one-liner, so the runner has
    // to pick the platform's own shell. Naming `sh` unconditionally is what made
    // `close eval` a POSIX-only command.
    let (shell, flag) = if cfg!(windows) { ("cmd.exe", "/C") } else { ("sh", "-c") };
    let check = std::process::Command::new(shell)
        .arg(flag)
        .arg(test_cmd)
        .current_dir(tmp.path())
        .env("CARGO_HOME", tmp.path().join(".cargo"))
        .env("CARGO_TARGET_DIR", tmp.path().join("target"))
        .output()?;
    let tail: String = String::from_utf8_lossy(&check.stderr)
        .lines()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ");

    Ok(TaskResult {
        id,
        kind: "code".into(),
        passed: check.status.success(),
        skipped: false,
        steps: outcome.steps,
        model_calls: outcome.model_calls,
        prompt_tokens: outcome.total_prompt_tokens,
        completion_tokens: outcome.total_completion_tokens,
        duration_ms,
        detail: if check.status.success() { "tests pass".into() } else { tail },
    })
}

fn run_browser(root: &Path, task: &Value, provider: Option<&str>, cap: usize) -> anyhow::Result<TaskResult> {
    let id = task["id"].as_str().unwrap_or("browser").to_string();
    let fixture = task["fixture"].as_str().unwrap_or("");
    let prompt_t = task["prompt"].as_str().unwrap_or("");
    let max_steps = task["max_steps"].as_u64().map(|n| (n as usize).min(cap)).unwrap_or(cap);

    let root_fx = root.join("evals/fixtures/browser");
    if !root_fx.join(fixture).is_file() {
        return Ok(skipped(&id, "browser", &format!("fixture {fixture} is missing")));
    }
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    serve_fixtures(listener, root_fx.clone());
    let url = format!("http://127.0.0.1:{port}/{fixture}");
    let prompt = prompt_t.replace("{{url}}", &url);

    let started = Instant::now();
    let ov = crate::ProviderOverrides::default();
    // A task that burns its step budget is a FAILED TASK, never an aborted
    // suite: one bad task must not hide the other nine results.
    let outcome = match crate::run_agent_in(root, &prompt, max_steps, false, provider, false, Some(0.0), &ov, None) {
        Ok(o) => o,
        Err(e) => {
            let _ = browser_action(json!({"action": "close"}));
            return Ok(TaskResult {
                id,
                kind: "browser".into(),
                passed: false,
                skipped: false,
                steps: max_steps,
                model_calls: 0,
                prompt_tokens: 0,
                completion_tokens: 0,
                duration_ms: started.elapsed().as_millis(),
                detail: format!("agent error: {e}"),
            });
        }
    };
    let duration_ms = started.elapsed().as_millis();

    // The check reads the LIVE page: whatever the agent left behind must show
    // the promised result. A closed session means the task is unverifiable.
    let mut detail = String::new();
    let mut passed = true;
    if let Some(expect) = task["check"]["expect_text"].as_str() {
        let text = browser_action(json!({"action": "eval", "expression": "document.body ? document.body.innerText : ''"}))
            .unwrap_or_else(|e| format!("browser error: {e}"));
        if !text.contains(expect) {
            passed = false;
            detail = format!("page text lacks {expect:?}: {}", text.chars().take(160).collect::<String>());
        }
    }
    if let Some(expect) = task["check"]["expect_console"].as_str() {
        let console = browser_action(json!({"action": "console", "level": "error"}))
            .unwrap_or_else(|e| format!("browser error: {e}"));
        if !console.contains(expect) {
            passed = false;
            detail = format!("console lacks {expect:?}: {}", console.chars().take(160).collect::<String>());
        }
    }
    let _ = browser_action(json!({"action": "close"}));
    if detail.is_empty() {
        detail = "page state matches".into();
    }

    Ok(TaskResult {
        id,
        kind: "browser".into(),
        passed,
        skipped: false,
        steps: outcome.steps,
        model_calls: outcome.model_calls,
        prompt_tokens: outcome.total_prompt_tokens,
        completion_tokens: outcome.total_completion_tokens,
        duration_ms,
        detail,
    })
}

/// pngstats prints `chat=  0.7` (the value is column-aligned, so it is NOT the
/// same whitespace-separated token as the label).
fn parse_metric(line: &str, key: &str) -> Option<f64> {
    let i = line.find(key)? + key.len();
    let rest = line[i..].trim_start();
    let num: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    num.parse().ok()
}

fn parse_inks(out: &str) -> (f64, f64) {
    let mut chat = 0.0;
    let mut panel = 0.0;
    for line in out.lines() {
        if let Some(v) = parse_metric(line, "chat=") {
            chat = v;
        }
        if let Some(v) = parse_metric(line, "panel=") {
            panel = v;
        }
    }
    (chat, panel)
}

fn run_ui(root: &Path, task: &Value) -> anyhow::Result<TaskResult> {
    let id = task["id"].as_str().unwrap_or("ui").to_string();
    let steps = task["steps"].as_str().unwrap_or("");
    let steps_path = root.join(steps);
    if !steps_path.is_file() {
        return Ok(skipped(&id, "ui", &format!("scenario {steps} is missing")));
    }
    let outdir = tempfile::tempdir()?;
    let started = Instant::now();
    // A fixed 8912 collides the moment two evals run at once; take an
    // ephemeral port from the OS and hand it to the harness.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(8912);
    // `tests/ui/run_acceptance.sh` is a bash script driving a real browser; no
    // Windows port exists. Say so instead of failing with "program not found",
    // which reads like a broken install.
    #[cfg(windows)]
    {
        return Ok(skipped(
            &id,
            "ui",
            "the browser acceptance harness is a POSIX script; no Windows port",
        ));
    }
    let mut harness_cmd = std::process::Command::new("bash");
    harness_cmd
        .arg(root.join("tests/ui/run_acceptance.sh"))
        .arg(&steps_path)
        .arg(outdir.path())
        .env("CLOSE_TEST_PORT", port.to_string())
        .current_dir(root);
    // The harness builds close-gui; a CARGO_HOME inherited from a code task
    // would point at a deleted temp dir and fail the build.
    for k in ["CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_NET_OFFLINE"] {
        harness_cmd.env_remove(k);
    }
    let harness = harness_cmd.output()?;
    let duration_ms = started.elapsed().as_millis();
    let stdout = String::from_utf8_lossy(&harness.stdout).to_string();

    let report: Value = std::fs::read_to_string(outdir.path().join("report.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let step_name = task["check"]["step"].as_str().unwrap_or("");
    let step = report["steps"]
        .as_array()
        .and_then(|a| a.iter().find(|s| s["name"] == step_name))
        .cloned()
        .unwrap_or(Value::Null);
    let result = &step["result"];

    let mut passed = harness.status.success() && !step.is_null() && step["error"].is_null();
    let mut detail = String::new();

    if let Some(field) = task["check"]["field"].as_str() {
        let actual = &result[field];
        if let Some(want) = task["check"]["equals"].as_bool() {
            if actual.as_bool() != Some(want) {
                passed = false;
                detail.push_str(&format!("{field}={actual} (want {want}); "));
            }
        }
        if let Some(min) = task["check"]["at_least"].as_f64() {
            if actual.as_f64().unwrap_or(0.0) < min {
                passed = false;
                detail.push_str(&format!("{field}={actual} (< {min}); "));
            }
        }
    }

    // Screenshot comparison: a blank panel is a pixel fact, not a JS claim.
    let shots = outdir.path().join("shots");
    let pattern = format!("{}/*.png", shots.display());
    let png = std::process::Command::new("python3")
        .arg(root.join("tests/ui/pngstats.py"))
        .arg(&pattern)
        .output()?;
    let png_out = String::from_utf8_lossy(&png.stdout).to_string();
    let (chat_ink, panel_ink) = parse_inks(&png_out);
    let shot_count = std::fs::read_dir(&shots).map(|d| d.count()).unwrap_or(0);
    if let Some(min) = task["check"]["min_chat_ink"].as_f64() {
        if chat_ink < min {
            passed = false;
            detail.push_str(&format!("chat ink {chat_ink}% < {min}%; "));
        }
    }
    if let Some(min) = task["check"]["min_panel_ink"].as_f64() {
        if panel_ink < min {
            passed = false;
            detail.push_str(&format!("panel ink {panel_ink}% < {min}%; "));
        }
    }

    if detail.is_empty() {
        detail = format!("chat ink {chat_ink}% panel ink {panel_ink}%");
    }
    if chat_ink == 0.0 && panel_ink == 0.0 {
        detail.push_str(&format!(
            " [png rc={:?} out={:?} err={:?}]",
            png.status.code(),
            png_out.chars().take(120).collect::<String>(),
            String::from_utf8_lossy(&png.stderr).chars().take(120).collect::<String>()
        ));
    }
    // A failed harness (or no screenshots at all) always contributes its exit
    // code and the tail of what it printed. The old fallback guarded on
    // `detail.is_empty()`, which could never be true here: the ink summary two
    // blocks above already filled `detail`.
    if shot_count == 0 || !harness.status.success() {
        let tail: Vec<&str> = stdout.lines().rev().take(3).collect();
        let tail: Vec<&str> = tail.into_iter().rev().collect();
        detail.push_str(&format!(
            " [harness rc={:?} shots={shot_count} out={:?}]",
            harness.status.code(),
            tail
        ));
    }

    Ok(TaskResult {
        id,
        kind: "ui".into(),
        passed,
        skipped: false,
        steps: 0,
        model_calls: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        duration_ms,
        detail,
    })
}

// ------------------------------------------------------------------- entry ---

pub fn run(
    root: &Path,
    only: Option<&str>,
    provider: Option<&str>,
    step_cap: usize,
) -> anyhow::Result<Value> {
    let tasks_dir = root.join("evals/tasks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&tasks_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    if files.is_empty() {
        anyhow::bail!("no eval tasks in {}", tasks_dir.display());
    }

    let mut results: Vec<TaskResult> = Vec::new();
    for f in files {
        // One unreadable or malformed task file is THAT task's failure, not
        // the end of the suite: record it, keep going, and let the summary
        // count it as failed.
        let stem = f
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("task")
            .to_string();
        let raw = match std::fs::read_to_string(&f) {
            Ok(raw) => raw,
            Err(e) => {
                let r = failed(
                    &stem,
                    "invalid",
                    format!("could not read task file {}: {e}", f.display()),
                );
                log_result(&r);
                results.push(r);
                continue;
            }
        };
        let task: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                let r = failed(
                    &stem,
                    "invalid",
                    format!("invalid task JSON in {}: {e}", f.display()),
                );
                log_result(&r);
                results.push(r);
                continue;
            }
        };
        let id = task["id"].as_str().unwrap_or("").to_string();
        if let Some(only) = only {
            if id != only {
                continue;
            }
        }
        let kind = task["kind"].as_str().unwrap_or("");
        let outcome = match kind {
            "code" => run_code(root, &task, provider, step_cap),
            "browser" => run_browser(root, &task, provider, step_cap),
            "ui" => run_ui(root, &task),
            other => Ok(skipped(&id, other, "unknown kind")),
        };
        let r = match outcome {
            Ok(r) => r,
            Err(e) => failed(&id, kind, format!("task error: {e:#}")),
        };
        log_result(&r);
        results.push(r);
    }

    let total = results.len();
    let skipped_n = results.iter().filter(|r| r.skipped).count();
    let passed = results.iter().filter(|r| r.passed && !r.skipped).count();
    let counted = total - skipped_n;
    // v1.0.117 (post-review P2): "10/10" must not read as "the agent solved 10
    // tasks". UI tasks are scripted scenarios with pixel checks (no model), and
    // the report says so.
    let agent_tasks = results.iter().filter(|r| r.kind != "ui" && !r.skipped).count();
    let scripted_tasks = results.iter().filter(|r| r.kind == "ui" && !r.skipped).count();
    let prompt_tokens: u64 = results.iter().map(|r| r.prompt_tokens).sum();
    let completion_tokens: u64 = results.iter().map(|r| r.completion_tokens).sum();
    let steps: usize = results.iter().map(|r| r.steps).sum();

    Ok(json!({
        "version": close_core::CORE_VERSION,
        "started_at": chrono::Local::now().to_rfc3339(),
        "summary": {
            "total": total,
            "counted": counted,
            "passed": passed,
            "failed": counted.saturating_sub(passed),
            "skipped": skipped_n,
            "pass_rate": if counted == 0 { 0.0 } else { passed as f64 / counted as f64 },
            "steps": steps,
            "agent_tasks": agent_tasks,
            "scripted_tasks": scripted_tasks,
            "tokens": { "prompt": prompt_tokens, "completion": completion_tokens },
        },
        "tasks": results.iter().map(|r| r.to_json()).collect::<Vec<_>>(),
    }))
}
