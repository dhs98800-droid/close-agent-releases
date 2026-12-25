//! The handshake's revision check, driven against real child processes that
//! answer `@initialize` incorrectly.

// The fixtures are POSIX shell scripts (/bin/sh -c): the transport
// these exercise only exists at a real process boundary, and there is no
// equivalent scripted server on a host without a POSIX shell.
#![cfg(unix)]

use close_mcp::client::{McpClient, StdioTransport, PROTOCOL_VERSION};
use close_mcp::session::ServerTimeouts;

/// A one-shot MCP server implemented as a shell script.
fn server(script: &str) -> McpClient {
    let transport = StdioTransport::spawn(TEST_SHELL, &["-c".to_string(), script.to_string()], &[])
        .expect("spawn /bin/sh");
    McpClient::with_timeouts(Box::new(transport), "scripted", ServerTimeouts::from_millis(5000))
}

#[test]
fn an_incompatible_revision_names_both_revisions() {
    let mut client = server(
        r#"read line; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"1999-01-01"}}'"#,
    );
    let err = client.initialize().unwrap_err().to_string();
    assert!(err.contains("scripted"), "the failing server must be named: {err}");
    assert!(err.contains("1999-01-01"), "the server's revision must be quoted: {err}");
    assert!(err.contains(PROTOCOL_VERSION), "what we offered must be quoted: {err}");
    assert!(err.contains("2024-11-05"), "the supported list is part of the reason: {err}");
    assert_eq!(client.negotiated_version(), None, "no session may be recorded");
}

#[test]
fn a_reply_without_a_revision_is_refused() {
    let mut client =
        server(r#"read line; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}'"#);
    let err = client.initialize().unwrap_err().to_string();
    assert!(err.contains("no protocolVersion"), "{err}");
}

#[test]
fn an_older_revision_is_accepted_and_the_session_continues() {
    // initialize(id 1) -> 2024-11-05; the notification and tools/list(id 2) follow.
    let mut client = server(
        r#"read a; printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}}'; read b; read c; printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"e","inputSchema":{"type":"object"}}]}}'"#,
    );
    client.initialize().expect("an older supported revision is usable");
    assert_eq!(client.negotiated_version(), Some("2024-11-05"));
    let tools = client.list_tools().expect("tools/list after a downgrade");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
}

// Portable shell for fixtures: the pair keeps every target compiling, which is
// what platform-audit.py requires (a bare cfg! is a hard failure).
#[cfg(unix)]
const TEST_SHELL: &str = "/bin/sh";
#[cfg(not(unix))]
const TEST_SHELL: &str = "cmd";
