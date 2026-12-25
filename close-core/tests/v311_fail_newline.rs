//! v3.1.1 — failed-call truth and newline preservation (red-first guards).
//!
//! Each test fails on the pre-v3.1.1 tree:
//!   * exec tools reporting a non-zero exit used to be success=true, so the
//!     GUI/CLI showed a green 已执行 row (plus output statistics) for a failed
//!     command;
//!   * strip_reflect_lines rewrote CRLF to LF and dropped a trailing newline;
//!   * OutputCollector invented a trailing newline for an unterminated line.

use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use serde_json::json;
use std::time::Duration;

fn fake_tool(name: &str, output: &'static str) -> FnTool {
    FnTool::new(
        ToolSpec {
            name: name.into(),
            description: "d".into(),
            parameters: json!({"type": "object", "properties": {}}),
        },
        move |_args| Ok(output.to_string()),
    )
}

#[test]
fn an_exec_tool_that_exits_nonzero_is_a_failed_call_not_a_success() {
    let reg = ToolRegistry::new();
    reg.register(fake_tool("run_shell", "exit_code=7\nstdout:\nline 1\nline 2\n"));
    reg.register(fake_tool("cargo_exec", "exit_code=101\nstderr:\nfailed\n"));
    reg.register(fake_tool("python_exec", "cancelled\nstdout:\npartial\n"));
    for name in ["run_shell", "cargo_exec", "python_exec"] {
        let out = reg.execute(name, json!({}), "c1").expect("execute returns a result");
        assert!(!out.success, "{name}: a failed exit/cancel must be success=false: {out:?}");
    }

    // A zero exit is still a successful call.
    let okreg = ToolRegistry::new();
    okreg.register(fake_tool("run_shell", "exit_code=0\nstdout:\nok\n"));
    let ok = okreg.execute("run_shell", json!({}), "c2").expect("execute");
    assert!(ok.success, "exit 0 must stay a success: {ok:?}");

    // A smart_test run that reports failed tests is a failed call.
    let smart = ToolRegistry::new();
    smart.register(fake_tool("smart_test", "Test run FAILED: 1 parsed failure(s)."));
    let st = smart.execute("smart_test", json!({}), "c3").expect("execute");
    assert!(!st.success, "smart_test FAILED must be success=false: {st:?}");

    // The predicate is tool-scoped: a read_file result that merely MENTIONS
    // exit_code=1 is not a failed call.
    let read = ToolRegistry::new();
    read.register(fake_tool("read_file", "exit_code=1 in a log"));
    let rd = read.execute("read_file", json!({}), "c4").expect("execute");
    assert!(rd.success, "read_file text mentioning exit_code=1 is not a failed call: {rd:?}");
}

#[test]
fn strip_reflect_lines_preserves_crlf_and_trailing_newlines() {
    let crlf = "[REFLECT] plan\r\nfirst\r\nsecond\r\n".to_string();
    assert_eq!(
        close_core::agent::strip_reflect_lines(crlf),
        "first\r\nsecond\r\n",
        "CRLF and the trailing newline must survive removing a [REFLECT] line"
    );
    let trailing_blank = "[REFLECT] plan\nline\n\n".to_string();
    assert_eq!(
        close_core::agent::strip_reflect_lines(trailing_blank),
        "line\n\n",
        "a trailing blank line must not be collapsed"
    );
}

#[test]
fn output_collector_does_not_invent_a_trailing_newline() {
    let (reader, mut writer) = std::io::pipe().expect("pipe");
    let collector = close_core::tools::child_proc::OutputCollector::spawn(
        reader,
        1024,
        std::sync::Arc::new(|_: &str| {}),
    );
    use std::io::Write;
    writer.write_all(b"no trailing newline").expect("write");
    drop(writer);
    let out = collector.take(Duration::from_secs(5));
    assert_eq!(out, "no trailing newline", "collector invented a newline: {out:?}");

    let (reader, mut writer) = std::io::pipe().expect("pipe");
    let collector = close_core::tools::child_proc::OutputCollector::spawn(
        reader,
        1024,
        std::sync::Arc::new(|_: &str| {}),
    );
    writer.write_all(b"one\r\ntwo\r\n").expect("write");
    drop(writer);
    let out = collector.take(Duration::from_secs(5));
    assert_eq!(out, "one\r\ntwo\r\n", "CRLF must be preserved verbatim");
}
