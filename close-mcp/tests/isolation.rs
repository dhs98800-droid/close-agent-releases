//! Per-server isolation and namespacing, exercised through the real registration
//! path (`register_servers`) with real child processes.
//!
//! The point of both tests: one server's failure, slowness or name choice must
//! never change what any other server contributes.

use std::collections::BTreeMap;

use close_core::tool::ToolRegistry;
use close_mcp::config::ServerEntry;
use serde_json::json;

fn entry(value: serde_json::Value) -> ServerEntry {
    serde_json::from_value(value).expect("server entry")
}

fn mock_exe() -> String {
    env!("CARGO_BIN_EXE_close-mcp-mock").to_string()
}

// The mute server is `/bin/cat` and the broken one a POSIX path.
#[cfg(unix)]
#[test]
fn a_broken_server_and_a_mute_one_do_not_stop_a_working_one() {
    let mut servers = BTreeMap::new();
    // 1: cannot even be spawned.
    servers.insert("1-broken".to_string(), entry(json!({ "command": "/nonexistent/close-mcp-broken" })));
    // 2: spawns and echoes, but never answers a request (its own 300 ms deadline).
    servers.insert("2-mute".to_string(), entry(json!({ "command": "/bin/cat", "timeout_ms": 300 })));
    // 3: healthy.
    servers.insert("3-mock".to_string(), entry(json!({ "command": mock_exe() })));
    // 4: disabled on purpose.
    servers.insert("4-off".to_string(), entry(json!({ "command": mock_exe(), "enabled": false })));

    let registry = ToolRegistry::new();
    let reports = close_mcp::register_servers(&registry, &servers);
    assert_eq!(reports.len(), 4, "every configured server is reported");

    let report = |name: &str| reports.iter().find(|r| r.name == name).expect("report").clone();

    let broken = report("1-broken");
    assert!(!broken.ok);
    assert!(
        broken.error.as_deref().unwrap_or("").contains("/nonexistent/close-mcp-broken"),
        "the command that failed must appear: {:?}",
        broken.error
    );

    let mute = report("2-mute");
    assert!(!mute.ok, "a server that never answers is not healthy");
    assert_eq!(mute.tools, 0);
    assert!(
        mute.error.as_deref().unwrap_or("").contains("no reply"),
        "a timeout must say so: {:?}",
        mute.error
    );

    assert!(!report("4-off").ok);
    assert_eq!(report("4-off").error.as_deref(), Some("disabled"));

    let mock = report("3-mock");
    assert!(mock.ok, "the healthy server must be unaffected: {:?}", mock.error);
    assert_eq!(mock.tools, 2, "both of its tools are registered");
    assert!(registry.has("mcp__3-mock__echo"));
    assert!(registry.has("mcp__3-mock__add"));
}

#[test]
fn two_servers_whose_names_sanitise_alike_collide_instead_of_shadowing() {
    // "a b" and "a_b" both sanitise to "a_b", so both would want mcp__a_b__echo.
    let mut servers = BTreeMap::new();
    servers.insert("a b".to_string(), entry(json!({ "command": mock_exe() })));
    servers.insert("a_b".to_string(), entry(json!({ "command": mock_exe() })));

    let registry = ToolRegistry::new();
    let reports = close_mcp::register_servers(&registry, &servers);
    let report = |name: &str| reports.iter().find(|r| r.name == name).expect("report").clone();

    let first = report("a b");
    assert!(first.ok);
    assert_eq!(first.tools, 2, "the first server keeps the names");
    assert!(first.error.is_none());

    let second = report("a_b");
    assert!(second.ok, "the server connected; only its names were refused");
    assert_eq!(second.tools, 0, "the shadowed server must not replace them");
    let note = second.error.as_deref().unwrap_or("");
    assert!(note.contains("both map"), "the collision must be explained: {note}");
    assert!(note.contains("a b"), "the winner must be named: {note}");

    // The surviving name is still wired to a working client.
    assert!(registry.has("mcp__a_b__echo"));
    let out = registry
        .execute("mcp__a_b__echo", json!({ "t": "hello" }), "call-1")
        .expect("the surviving tool must still run");
    assert!(out.success && out.output.contains("hello"), "{:?}", out.output);
}
