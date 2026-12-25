//! v3.1.1 deep-hunt regressions (close-core).
//!
//! Each test below fails on the 3.1.0 baseline (492a863) and passes on the
//! fixed tree:
//!   * smart_test counted "1 passed;" as zero tests (the summary token carries a
//!     semicolon), so a real passing cargo test run was rejected as "0 tests";
//!   * the registry's JSON status sniff marked raw JSON DATA returned by
//!     json_query as a failed call when it happened to contain "ok": false;
//!   * sed's w/e detection missed alternative delimiters (approval bypass) and
//!     flagged harmless scripts / file names as writers.

use close_core::tool::{Tool, ToolRegistry};
use close_core::tools::json_query::JsonQueryTool;
use close_core::tools::smart_apply::SmartApplyTool;
use close_core::tools::smart_test::SmartTestTool;
use serde_json::json;

#[cfg(unix)]

#[test]
fn v313_smart_test_counts_a_real_passing_test_summary() {
    let res = SmartTestTool.run(json!({
        "mode": "run",
        "target": ".",
        "test_command": "sh -c 'echo \"test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\"; exit 0'"
    }));
    match res {
        Ok(out) => assert!(
            out.contains("Test run PASSED"),
            "a summary with 1 passed must be a passing run: {out}"
        ),
        Err(e) => panic!("a real passing test run was rejected (summary token bug): {e}"),
    }
    // fix mode reads the same predicate: it must say there is nothing to fix.
    let fix = SmartTestTool.run(json!({
        "mode": "fix",
        "target": ".",
        "test_command": "sh -c 'echo \"test result: ok. 2 passed; 0 failed; 0 ignored\"; exit 0'"
    }));
    let text = fix.expect("fix mode must accept a passing run").to_string();
    assert!(text.contains("nothing to fix"), "{text}");
}

#[cfg(unix)]

#[test]
fn v313_smart_test_still_rejects_an_exit_zero_run_with_zero_tests() {
    let res = SmartTestTool.run(json!({
        "mode": "run",
        "target": ".",
        "test_command": "sh -c 'echo \"test result: ok. 0 passed; 0 failed; 0 ignored; 5 filtered out\"; exit 0'"
    }));
    let err = res.expect_err("zero tests must not be PASSED").to_string();
    assert!(err.contains("0 tests"), "{err}");
}

#[test]
fn v313_json_query_data_with_ok_false_is_not_a_failed_tool_call() {
    let reg = ToolRegistry::new();
    reg.register(JsonQueryTool);
    reg.register(SmartApplyTool);
    let r = reg
        .execute(
            "json_query",
            json!({ "json": r#"{"ok": false, "error": "upstream fixture", "items": [1, 2]}"# }),
            "c-json",
        )
        .expect("json_query executes");
    assert!(
        r.success,
        "raw JSON data containing ok:false is DATA, not a failed tool call: {r:?}"
    );
    let r2 = reg
        .execute(
            "json_query",
            json!({ "json": r#"{"action":"get","payload":{"error":"timeout","rows":[7]}}"#, "query": "$.payload" }),
            "c-json2",
        )
        .expect("json_query executes");
    assert!(r2.success, "a nested error field is data too: {r2:?}");
    assert!(r2.output.contains("timeout"), "data must be returned verbatim: {r2:?}");
}

#[test]
fn v313_status_json_tools_still_report_ok_false_as_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("broken.rs");
    std::fs::write(&file, "pub fn ok() -> i32 { 1 }\n").expect("seed");
    let reg = ToolRegistry::new();
    reg.register(SmartApplyTool);
    let r = reg
        .execute(
            "smart_apply",
            json!({
                "path": file.to_string_lossy(),
                "old_text": "pub fn ok() -> i32 { 1 }",
                "new_text": "pub fn ok() -> i32 { if true { 1 }"
            }),
            "c-apply",
        )
        .expect("smart_apply returns a JSON status body");
    assert!(!r.success, "a status JSON with ok:false IS a failed call: {r:?}");
    assert!(r.output.contains("SYNTAX_INVALID"), "{r:?}");
}

#[test]
fn v313_sed_write_and_exec_flags_are_not_read_only() {
    // P0-1 bypass: alternative sed delimiters hid the w/e flag from the old
    // boundary scan, so these were classified as read-only and auto-approved.
    for cmd in [
        "sed -n 's@.*@x@w /tmp/close-out' data.txt",
        "sed -n 's@.*@id@e' data.txt",
        "sed -n 's#a#b#w out.txt' data.txt",
        "sed -n 's,a,b,w out.txt' data.txt",
        "sed -n 's/a/b/e' data.txt",
        "sed -n '1w out.txt' data.txt",
        "sed -n '1,3{ s/a/b/; w out.txt }' data.txt",
        "sed -n -e 's/a/b/' -e 'w out.txt' data.txt",
        "sed -f script.sed data.txt",
    ] {
        assert!(
            !close_core::safety::shell_is_read_only(cmd),
            "must not be read-only: {cmd}"
        );
    }
}

#[test]
fn v313_plain_sed_on_a_file_named_like_an_exec_flag_is_read_only() {
    // The old scan also inspected FILE NAMES and replacement text, so these
    // pure readers were misclassified as writers.
    for cmd in [
        "sed -n 's/a/b/' error.rs",
        "sed -n 's/a/end/' data.txt",
        "sed -n '/wow/p' web.rs",
    ] {
        assert!(
            close_core::safety::shell_is_read_only(cmd),
            "plain sed must stay read-only: {cmd}"
        );
    }
}

#[test]
fn v313_fallback_dev_fast_path_uses_the_same_sed_rule() {
    // @-delimited w flag: the old dev fast path let it through as a dev command.
    let bypass = json!({"command": "sed -n 's@.*@x@w /tmp/close-out' data.txt"});
    assert_eq!(
        close_core::fallback::dev_command_low_risk("run_shell", &bypass),
        None,
        "a sed that writes a file is not a dev command"
    );
    let plain = json!({"command": "sed -n 's/a/b/' error.rs"});
    assert_eq!(
        close_core::fallback::dev_command_low_risk("run_shell", &plain),
        Some("dev_command"),
        "plain sed on error.rs is a normal dev reader"
    );
}

#[test]
fn v313_exec_policy_risk_tier_agrees_with_the_sed_read_only_verdict() {
    let policy = close_core::exec_policy::Policy::new(Vec::new());
    let segs = policy
        .decide("sed -n 's@.*@x@w /tmp/close-out' data.txt")
        .expect("the command parses");
    assert_eq!(segs.len(), 1);
    assert_eq!(
        segs[0].risk,
        close_core::exec_policy::Risk::NetworkOrExec,
        "a sed that writes files / executes is not a ReadOnly program: {:?}",
        segs[0]
    );
    let plain = policy.decide("sed -n 's/a/b/' error.rs").expect("parses");
    assert_eq!(
        plain[0].risk,
        close_core::exec_policy::Risk::ReadOnly,
        "plain sed stays ReadOnly: {:?}",
        plain[0]
    );
}
