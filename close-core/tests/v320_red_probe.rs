//! Red probe for the v3.2 tool-parity work. This file uses ONLY APIs that
//! exist on the 7ced90f baseline so it compiles there and fails at runtime:
//!   * parity_tools_are_registered_on_this_tree — new reference-parity tools missing;
//!   * guard_env_denies_tool_before_body — CLOSE_TOOL_DENY ignored on baseline.
//! On the v3.2 tree both pass.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_core::tools::register_builtins;
use serde_json::json;

#[test]
fn parity_tools_are_registered_on_this_tree() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    let required = [
        "terminal_open",
        "terminal_send",
        "terminal_read",
        "terminal_signal",
        "terminal_close",
        "terminal_list",
        "run_code",
        "present",
        "document_read",
        "document_create",
        "document_convert",
        "document_render",
        "document_recalculate",
        "session_search",
        "session_event_search",
        "session_trace",
        "session_event_trace",
        "session_event_read",
        "list_session",
        "list_workspace",
        "job_list",
        "job_output",
        "job_kill",
    ];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|name| !reg.has(name))
        .collect();
    assert!(missing.is_empty(), "missing parity tools: {missing:?}");
}

#[test]
fn guard_env_denies_tool_before_body() {
    let saved = std::env::var_os("CLOSE_TOOL_DENY");
    std::env::set_var("CLOSE_TOOL_DENY", "echo_probe");
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    let ran = Arc::new(AtomicUsize::new(0));
    let ran2 = ran.clone();
    reg.register(FnTool::new(
        ToolSpec {
            name: "echo_probe".into(),
            description: "Echo probe.".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}}}),
        },
        move |args| {
            ran2.fetch_add(1, Ordering::SeqCst);
            Ok(format!("echo {}", args.get("text").and_then(|v| v.as_str()).unwrap_or("")))
        },
    ));
    let res = reg.execute("echo_probe", json!({"text":"hi"}), "red-probe").expect("result");
    if let Some(v) = saved {
        std::env::set_var("CLOSE_TOOL_DENY", v);
    } else {
        std::env::remove_var("CLOSE_TOOL_DENY");
    }
    assert!(
        !res.success && res.output.contains("guard"),
        "CLOSE_TOOL_DENY must refuse echo_probe via the registry guard: success={} output={:?}",
        res.success,
        res.output
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "denied tool body ran");
}
