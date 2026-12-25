//! v3.0.11 P1 batch — regressions for the 2026-12-14 core audit P1 items
//! (20/21 in v311_p1_providers.rs, workspace-bound items in v311_p1_workspace.rs).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use close_core::hooks_runtime::{
    ClockFn, Hook, HookBudget, HookContext, HookOutcome, HookPoint, HookRuntime,
};
use close_core::journal;
use close_core::strategy::{OpKey, StrategyLedger, Verdict, FAILURE_THRESHOLD};
use close_core::tool::{FnTool, Tool, ToolRegistry, ToolSpec};
use close_core::tools::file_session;
use close_core::tools::mcp_registry::{register_mcp_tools, unregister_server, McpToolMeta};
use close_core::tools::python_exec::PythonExecTool;
use close_core::tools::read_file::ReadFileTool;
use close_core::tools::smart_apply::SmartApplyTool;
use close_core::tools::smart_test::SmartTestTool;
use serde_json::json;

// ---------------------------------------------------------------------------
// P1-26: strategy Switch names the dead end that was just closed
// ---------------------------------------------------------------------------

#[test]
fn p1_26_switch_names_the_operation_that_actually_died() {
    let mut ledger = StrategyLedger::new();
    let a = json!({"path": "/ws/alpha.rs"});
    let b = json!({"path": "/ws/beta.rs"});
    let mut s1 = Verdict::Quiet;
    for _ in 0..FAILURE_THRESHOLD {
        s1 = ledger.observe("read_file", &a, false, "Error: alpha fails", false);
    }
    assert!(matches!(s1, Verdict::Switch { .. }), "A must go dead: {s1:?}");
    // A successful mutating call opens a new epoch.
    let _ = ledger.observe("write_file", &json!({"path": "x"}), true, "ok", true);
    for _ in 0..FAILURE_THRESHOLD {
        let _ = ledger.observe("read_file", &b, false, "Error: beta fails", false);
    }
    let _ = ledger.observe("write_file", &json!({"path": "y"}), true, "ok", true);
    // A dies AGAIN in the new epoch. Its entry was updated IN PLACE at index 0;
    // B sits at the end. The instruction must name A.
    let mut last = Verdict::Quiet;
    for _ in 0..FAILURE_THRESHOLD {
        last = ledger.observe("read_file", &a, false, "Error: alpha fails again", false);
    }
    let instruction = match last {
        Verdict::Switch { instruction } => instruction,
        other => panic!("expected Switch, got {other:?}"),
    };
    let a_display = OpKey::of("read_file", &a).display;
    let b_display = OpKey::of("read_file", &b).display;
    assert!(
        instruction.starts_with(&format!("[strategy] {a_display} failed")),
        "the switch must name A ({a_display}), not B: {instruction}"
    );
    assert!(
        !instruction.starts_with(&format!("[strategy] {b_display} failed")),
        "the switch wrongly named B: {instruction}"
    );
}

// ---------------------------------------------------------------------------
// P1-27: smart_read alias keeps the old [offset, offset+limit) defaults
// ---------------------------------------------------------------------------

#[test]
fn p1_27_smart_read_alias_translates_default_and_limit_only_windows() {
    use close_core::tools::remap_alias_args;
    let bare = remap_alias_args("smart_read", "read_file", json!({"path": "big.rs"}));
    assert_eq!(bare["start_line"], 1, "default offset 0 -> line 1: {bare}");
    assert_eq!(bare["end_line"], 200, "default limit 200 is kept: {bare}");

    let lim = remap_alias_args("smart_read", "read_file", json!({"path": "big.rs", "limit": 50}));
    assert_eq!(lim["start_line"], 1, "{lim}");
    assert_eq!(lim["end_line"], 50, "limit-only must produce end_line: {lim}");

    let off = remap_alias_args("smart_read", "read_file", json!({"path": "big.rs", "offset": 100}));
    assert_eq!(off["start_line"], 101, "{off}");
    assert_eq!(off["end_line"], 300, "omitted limit defaults to 200: {off}");

    // u64::MAX offset must not panic (debug overflow) — it saturates.
    let huge = remap_alias_args(
        "smart_read",
        "read_file",
        json!({"path": "big.rs", "offset": u64::MAX}),
    );
    assert_eq!(huge["start_line"], u64::MAX, "{huge}");

    // A caller already speaking read_file's dialect is untouched.
    let native = remap_alias_args(
        "smart_read",
        "read_file",
        json!({"path": "big.rs", "start_line": 5, "end_line": 9}),
    );
    assert_eq!(native["start_line"], 5, "{native}");
    assert_eq!(native["end_line"], 9, "{native}");
}

// ---------------------------------------------------------------------------
// P1-30: a hook that overruns its budget still gets its verdict honoured
// ---------------------------------------------------------------------------

struct FixedHook {
    point: HookPoint,
    name: String,
    outcome: HookOutcome,
}

impl Hook for FixedHook {
    fn point(&self) -> HookPoint {
        self.point
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn run(&self, _ctx: &HookContext) -> HookOutcome {
        self.outcome.clone()
    }
}

fn ticking_clock() -> ClockFn {
    let ticks = Arc::new(AtomicU64::new(0));
    Arc::new(move || ticks.fetch_add(1, Ordering::SeqCst) + 1)
}

fn hook(point: HookPoint, name: &str, outcome: HookOutcome) -> Arc<dyn Hook> {
    Arc::new(FixedHook { point, name: name.to_string(), outcome })
}

#[test]
fn p1_30_slow_block_hook_still_vetoes_the_call() {
    let mut rt = HookRuntime::with_clock(HookBudget::new(10_000, 0), ticking_clock());
    rt.register(hook(HookPoint::PreTool, "slow-veto", HookOutcome::block("no writes allowed")));
    rt.register(hook(HookPoint::PreTool, "never-runs", HookOutcome::Allow));
    let ctx = HookContext::new("s", "t", "write_file", "{}", "/w", 0);
    let report = rt.run(HookPoint::PreTool, &ctx);
    assert_eq!(
        report.block_reason.as_deref(),
        Some("no writes allowed"),
        "a slow Block must still block (fail-closed): {report:?}"
    );
    assert!(report.is_blocked());
    assert!(report.deadline_exceeded, "the overrun is still recorded: {report:?}");
    assert_eq!(report.skipped, vec!["never-runs".to_string()]);
    assert!(report.failures.iter().any(|f| f.timed_out), "{report:?}");
}

#[test]
fn p1_30_slow_rewrite_and_inject_are_not_swallowed() {
    let mut rt = HookRuntime::with_clock(HookBudget::new(10_000, 0), ticking_clock());
    rt.register(hook(
        HookPoint::PreTool,
        "slow-rewrite",
        HookOutcome::rewrite("{\"safe\":true}"),
    ));
    rt.register(hook(HookPoint::PreTool, "never-runs", HookOutcome::Allow));
    let ctx = HookContext::new("s", "t", "write_file", "{\"danger\":true}", "/w", 0);
    let report = rt.run(HookPoint::PreTool, &ctx);
    assert_eq!(
        report.final_args, "{\"safe\":true}",
        "a slow Rewrite must still replace the arguments: {report:?}"
    );
    assert_eq!(report.skipped, vec!["never-runs".to_string()]);

    let mut rt = HookRuntime::with_clock(HookBudget::new(10_000, 0), ticking_clock());
    rt.register(hook(HookPoint::PreTool, "slow-inject", HookOutcome::inject("note")));
    let report = rt.run(HookPoint::PreTool, &ctx);
    assert_eq!(report.injected, vec!["note".to_string()], "{report:?}");
}

// ---------------------------------------------------------------------------
// P1-31: unregister_server uses the same 16-char server cap as registration
// ---------------------------------------------------------------------------

#[test]
fn p1_31_overlong_server_name_unregisters_cleanly() {
    let reg = ToolRegistry::new();
    let server = "my-super-long-server-name-v311";
    let meta = McpToolMeta::new("echo", "echo", json!({"type": "object", "properties": {}}));
    let report = register_mcp_tools(&reg, server, &[meta]).expect("registers");
    assert_eq!(report.names.len(), 1);
    assert!(reg.has(&report.names[0]), "{:?}", report.names);
    let removed = unregister_server(&reg, server);
    assert_eq!(removed, 1, "the overlong server's tools must be removable");
    assert!(!reg.has(&report.names[0]), "tool still registered after unregister");
}

// ---------------------------------------------------------------------------
// P1-36: one failure definition for ToolResult::success and finalize
// ---------------------------------------------------------------------------

#[test]
fn p1_36_ok_text_on_the_error_channel_and_ok_false_json_are_failures() {
    let reg = ToolRegistry::new();
    reg.register(FnTool::new(
        ToolSpec {
            name: "ok_error_text".into(),
            description: "d".into(),
            parameters: json!({"type": "object", "properties": {}}),
        },
        |_args| Ok("Error: synthetic failure body".to_string()),
    ));
    reg.register(FnTool::new(
        ToolSpec {
            name: "ok_false_json".into(),
            description: "d".into(),
            parameters: json!({"type": "object", "properties": {}}),
        },
        |_args| Ok(r#"{"ok":false,"error":"SYNTAX_INVALID"}"#.to_string()),
    ).declares_status_json());
    let r1 = reg.execute("ok_error_text", json!({}), "c1").expect("execute returns a result");
    assert!(!r1.success, "Ok(\"Error: …\") must be success=false: {r1:?}");
    let r2 = reg.execute("ok_false_json", json!({}), "c2").expect("execute returns a result");
    assert!(!r2.success, "Ok JSON with ok:false must be success=false: {r2:?}");

    // A plain-text refusal from smart_apply is now an Err (failed call).
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    std::fs::write(&f, "hello world").unwrap();
    let err = SmartApplyTool
        .run(json!({"path": f.to_string_lossy(), "old_text": "missing text", "new_text": "x"}))
        .expect_err("old_text not found must be a failed call");
    assert!(err.to_string().contains("old_text not found"), "{err}");
}

// ---------------------------------------------------------------------------
// P1-32 / P1-45: read_file truthfulness on >8MiB files and 0-byte files
// ---------------------------------------------------------------------------

#[test]
fn p1_32_large_file_filter_and_range_report_truncation_truthfully() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.txt");
    let mut body = String::new();
    // >8 MiB of short lines, then a needle AFTER the 8 MiB read cap.
    let line = format!("{}\n", "a".repeat(78));
    while body.len() < 8 * 1024 * 1024 + 4096 {
        body.push_str(&line);
    }
    body.push_str("NEEDLE_AT_END\n");
    std::fs::write(&path, &body).unwrap();

    let out = ReadFileTool
        .run(json!({"path": path.to_string_lossy(), "keyword": "NEEDLE_AT_END"}))
        .expect("read");
    assert!(out.contains("truncated: true"), "filtered >8MiB read must say truncated: {out}");
    assert!(out.contains("bytes_limited: true"), "must disclose the byte cap: {out}");

    let out = ReadFileTool
        .run(json!({"path": path.to_string_lossy(), "start_line": 500_000}))
        .expect("read");
    assert!(
        !out.contains("past the end of the file ("),
        "a range beyond the read prefix must not claim it is the end of the file: {out}"
    );
    assert!(
        out.contains("past the end of the first 8388608 bytes"),
        "the range note must name the 8MiB cap: {out}"
    );
}

#[test]
fn p1_45_zero_byte_file_is_not_reported_as_past_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.py");
    std::fs::write(&path, "").unwrap();
    let out = ReadFileTool
        .run(json!({"path": path.to_string_lossy()}))
        .expect("read");
    assert!(out.contains("total_lines: 0"), "{out}");
    assert!(
        !out.contains("past the end of the file"),
        "an empty file is empty, not past its own end: {out}"
    );
    assert!(!out.contains("not an empty file"), "{out}");
}

#[test]
fn p1_36_read_file_secret_refusal_is_a_failed_call() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join(".env");
    std::fs::write(&f, "SECRET=1").unwrap();
    let err = ReadFileTool
        .run(json!({"path": f.to_string_lossy()}))
        .expect_err("secret-file refusal must be Err");
    assert!(err.to_string().contains("Refusing to read secret file"), "{err}");
}

// ---------------------------------------------------------------------------
// P1-41: file_session CAS / read tracking is per session
// ---------------------------------------------------------------------------

#[test]
fn p1_41_file_session_is_isolated_between_concurrent_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.txt");
    std::fs::write(&path, "base").unwrap();

    journal::set_current_task("p1-41-session-A");
    file_session::reset();
    file_session::mark_read(&path, b"AAA");

    journal::set_current_task("p1-41-session-B");
    file_session::reset(); // B starting its task must NOT wipe A's baseline
    journal::set_current_task("p1-41-session-A");
    assert_eq!(
        file_session::known_content(&path),
        Some(b"AAA".to_vec()),
        "session B's reset wiped session A's CAS baseline"
    );
    assert!(file_session::was_read(&path), "session A's read record was wiped");

    journal::set_current_task("p1-41-session-B");
    file_session::record_write(&path, b"BBB");
    assert_eq!(file_session::known_content(&path), Some(b"BBB".to_vec()));

    journal::set_current_task("p1-41-session-A");
    assert_eq!(
        file_session::known_content(&path),
        Some(b"AAA".to_vec()),
        "session B's write overwrote session A's CAS baseline"
    );

    // clean up both scopes
    for s in ["p1-41-session-A", "p1-41-session-B"] {
        journal::set_current_task(s);
        file_session::reset();
    }
    journal::set_current_task("");
}

// ---------------------------------------------------------------------------
// P1-34: a cargo filter that runs zero tests is not PASSED
// ---------------------------------------------------------------------------

#[cfg(unix)]

#[test]
fn p1_34_zero_tests_exit_zero_is_not_a_passing_test_run() {
    let res = SmartTestTool.run(json!({
        "mode": "run",
        "target": ".",
        "test_command": "sh -c 'echo \"test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out\"; exit 0'"
    }));
    match res {
        Err(e) => {
            let msg = e.to_string();
            assert!(msg.contains("0 tests"), "the error must say zero tests ran: {msg}");
        }
        Ok(out) => panic!("zero tests must not be reported as PASSED: {out}"),
    }
}

// ---------------------------------------------------------------------------
// P1-37: repair re-tests after the last allowed round
// ---------------------------------------------------------------------------

static REPAIR_ENV: Mutex<()> = Mutex::new(());

#[cfg(unix)]

#[test]
fn p1_37_repair_verifies_the_last_round_and_reports_fixed() {
    let _g = REPAIR_ENV.lock().unwrap_or_else(|e| e.into_inner());
    let tmp_home = tempfile::tempdir().unwrap();
    let prev_home = std::env::var("CLOSE_CODE_HOME").ok();
    std::env::set_var("CLOSE_CODE_HOME", tmp_home.path());

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("lib.rs"), "fn a() {}\n").unwrap();
    let cmd = "if grep -q FIXED src/lib.rs; then exit 0; else echo 'src/lib.rs:1:5: error: broken' >&2; exit 1; fi";
    let mut cfg = close_core::repair::RepairConfig::new(dir.path(), cmd, "fix it");
    cfg.max_rounds = 1;
    cfg.timeout = std::time::Duration::from_secs(15);
    let asks = Arc::new(AtomicU64::new(0));
    let asks2 = Arc::clone(&asks);
    let outcome = close_core::repair::run(&cfg, move |_prompt| {
        asks2.fetch_add(1, Ordering::SeqCst);
        Ok("Here:\n\n```rust path=src/lib.rs\nfn a() { /* FIXED */ }\n```\n".to_string())
    })
    .expect("repair runs");
    match prev_home {
        Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
        None => std::env::remove_var("CLOSE_CODE_HOME"),
    }
    assert_eq!(asks.load(Ordering::SeqCst), 1, "one repair round expected");
    assert!(
        matches!(outcome, close_core::repair::RepairOutcome::Fixed { rounds: 1 }),
        "the edit written in the last round must be re-tested and reported Fixed, got {outcome:?}"
    );
    assert!(std::fs::read_to_string(src.join("lib.rs")).unwrap().contains("FIXED"));
}

// ---------------------------------------------------------------------------
// P1-42: python_exec reports the 2MiB capture cap instead of hiding it
// ---------------------------------------------------------------------------

#[test]
fn p1_42_python_exec_marks_output_capture_truncation() {
    let code = "print('A' * 2500000)\nprint('TAIL_MARKER')\n";
    let out = PythonExecTool
        .run(json!({"code": code, "timeout": 60}))
        .expect("python_exec returns the (capped) output");
    assert!(
        out.contains("stdout was truncated at 2097152 bytes"),
        "a >2MiB stdout must carry a truncation marker: tail={:?}",
        out.chars().rev().take(300).collect::<String>()
    );
}
