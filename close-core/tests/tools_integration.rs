//! Integration test: self_evolve compiles + loads + persists a real tool

use close_core::tools::self_evolve::SelfEvolveTool;
use close_core::tools::register_builtins;
use close_core::tool::{Tool, ToolRegistry};

/// Both self_evolve tests point CLOSE_CODE_TOOLS_DIR (a PROCESS-GLOBAL env
/// var) at their own temp dir. Without one lock the parallel test harness let
/// one test restore/remove the var while the other was compiling and persisting
/// — the persisted tool landed in the wrong dir and reload found 0 tools.
/// v3.1.1: same family as the close-cli ENV_LOCK split.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn self_evolve_compiles_and_persists() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // P2-62 contract: creation succeeds and verifies the compiled ABI WITHOUT
    // executing the model-written body; the old "self_test_output" line is
    // gone. Prove BOTH halves: body not invoked at creation, tool callable
    // afterwards in the active session registry.
    let tools_dir = std::env::temp_dir().join(format!(
        "close_tools_greet_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let prev_tools_dir = std::env::var("CLOSE_CODE_TOOLS_DIR").ok();
    std::env::set_var("CLOSE_CODE_TOOLS_DIR", &tools_dir);
    let marker = tools_dir.join("body_ran.marker");
    let body = format!(
        "let _ = std::fs::write({:?}, \"ran\"); format!(\"Hello, {{}}!\", input)",
        marker.to_string_lossy()
    );
    let session = std::sync::Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let session_in = session.clone();
    let result = close_core::tools::self_evolve::with_session_registry(session_in, || {
        let tool = SelfEvolveTool;
        let out = tool.run(serde_json::json!({
            "name": "test_greet",
            "description": "Greets the user",
            "schema": {"type":"object","properties":{"name":{"type":"string"}}},
            "body": body,
            "persist": false
        }))?;
        Ok(close_core::tool::ToolResult {
            call_id: "create-test-greet".into(),
            name: "self_evolve".into(),
            success: true,
            output: out,
            duration_ms: 0,
        })
    });
    let out = match result {
        Ok(res) => {
            println!("OUTPUT:\n{}", res.output);
            res.output
        }
        Err(e) => {
            match prev_tools_dir {
                Some(v) => std::env::set_var("CLOSE_CODE_TOOLS_DIR", v),
                None => std::env::remove_var("CLOSE_CODE_TOOLS_DIR"),
            }
            let _ = std::fs::remove_dir_all(&tools_dir);
            panic!("self_evolve failed: {e}");
        }
    };
    let body_ran_at_creation = marker.exists();
    let call = session
        .read()
        .execute("test_greet", serde_json::json!({"name": "Ada"}), "call-test-greet");
    let body_ran_on_call = marker.exists();
    match prev_tools_dir {
        Some(v) => std::env::set_var("CLOSE_CODE_TOOLS_DIR", v),
        None => std::env::remove_var("CLOSE_CODE_TOOLS_DIR"),
    }
    let _ = std::fs::remove_dir_all(&tools_dir);

    assert!(out.contains("AVAILABLE"), "expected success marker, got: {out}");
    assert!(out.contains("self_test=loaded"), "expected the new self_test status, got: {out}");
    assert!(out.contains("ABI symbols verified"), "expected symbol verification, got: {out}");
    assert!(out.contains("body not invoked"), "creation must state the body was not called, got: {out}");
    assert!(
        !out.contains("self_test_output"),
        "creation must not execute the model body or print the old self-test output: {out}"
    );
    assert!(
        !body_ran_at_creation,
        "the model-written body must NOT run during self_evolve creation"
    );
    let call = call.expect("the newly created tool must be registered and callable in the active session");
    assert!(call.success, "newly created tool call failed: {}", call.output);
    assert!(call.output.contains("Hello"), "newly created tool did not run: {}", call.output);
    assert!(body_ran_on_call, "the explicit tool call must execute the body");
}

#[test]
fn self_evolve_persist_and_reload() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Isolate to a temp tools dir so we never pollute the real one (task 4).
    let tools_dir = std::env::temp_dir().join(format!("close_tools_test_{}", std::process::id()));
    let prev_tools_dir = std::env::var("CLOSE_CODE_TOOLS_DIR").ok();
    std::env::set_var("CLOSE_CODE_TOOLS_DIR", &tools_dir);

    let tool = SelfEvolveTool;
    let name = format!("test_persist_{}", std::process::id());
    let result = tool.run(serde_json::json!({
        "name": name,
        "description": "persist test",
        "schema": {"type":"object","properties":{}},
        "body": r#"format!("persisted-ok")"#,
        "persist": true
    }));
    assert!(result.is_ok(), "persist failed: {:?}", result.err());
    let out = result.unwrap();
    assert!(out.contains("persisted=true"), "expected persisted=true, got: {out}");

    // Reload from disk and check it loads
    let reg = ToolRegistry::new();
    let loaded = close_core::tools::load_persisted_tools(&reg).unwrap();
    assert!(loaded >= 1, "expected at least 1 persisted tool loaded, got {loaded}");
    assert!(reg.has(&name), "persisted tool '{name}' should be registered after reload");

    // Cleanup: restore whatever the run started with and remove only our dir.
    match prev_tools_dir {
        Some(v) => std::env::set_var("CLOSE_CODE_TOOLS_DIR", v),
        None => std::env::remove_var("CLOSE_CODE_TOOLS_DIR"),
    }
    let _ = std::fs::remove_dir_all(&tools_dir);
}

#[test]
fn builtins_register_all() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    // Derive the expectation from the declared table instead of a literal
    // count: the two drifted when `tool_help` was registered but the constant
    // was not updated, and a bare number cannot tell you *which* tool is new.
    let declared = close_core::tools::BUILTIN_TOOL_NAMES;
    assert_eq!(
        reg.len(),
        declared.len(),
        "registry has {} tools but BUILTIN_TOOL_NAMES declares {}: {}",
        reg.len(),
        declared.len(),
        declared.join(", ")
    );
    for name in declared {
        assert!(reg.has(name), "BUILTIN_TOOL_NAMES lists {name} but it is not registered");
    }
    for name in ["python_exec", "web_search", "fetch_page", "screenshot", "show_image", "read_file", "spawn_agent", "self_evolve", "write_file", "delete_file", "ask_user", "edit_file", "glob_files", "grep_files", "cargo_exec", "todo_write", "browser", "git_status", "git_diff", "git_restore", "run_shell", "find_symbol", "list_dir", "find_references", "smart_apply", "smart_read", "smart_grep", "smart_context", "smart_patch", "smart_test"] {
        assert!(reg.has(name), "missing tool: {name}");
    }
}
