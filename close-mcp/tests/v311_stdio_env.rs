//! v3.1 P1 (D1): explicit per-server env entries must survive the inherited
//! secret scrub, while secrets inherited from the parent process are removed.

use close_mcp::client::StdioTransport;
use close_mcp::transport::Transport;
use std::time::Duration;

#[cfg(unix)]
#[test]
fn explicit_secret_named_env_reaches_the_child_but_inherited_secrets_do_not() {
    // The parent shell has secrets under names that scrub_secret_env matches.
    std::env::set_var("GITHUB_TOKEN", "parent-github-must-not-leak");
    std::env::set_var("OPENAI_API_KEY", "parent-openai-must-not-leak");
    std::env::set_var("V311_INHERITED_API_KEY", "inherited-must-not-leak");

    // The server config explicitly sets two of them; those must reach the child.
    let env = vec![
        ("GITHUB_TOKEN".to_string(), "explicit-github".to_string()),
        ("OPENAI_API_KEY".to_string(), "explicit-openai".to_string()),
        ("BENIGN_VAR".to_string(), "benign-value".to_string()),
    ];
    let script = "echo TOKEN=$GITHUB_TOKEN; echo OPENAI=$OPENAI_API_KEY; echo INHERITED=$V311_INHERITED_API_KEY; echo BENIGN=$BENIGN_VAR";
    let mut transport = StdioTransport::spawn("sh", &["-c".to_string(), script.to_string()], &env)
        .expect("spawn sh");
    let mut out = Vec::new();
    for _ in 0..10 {
        match transport.recv_line_timeout(Duration::from_secs(3)) {
            Ok(Some(line)) => out.push(line),
            _ => break,
        }
    }
    let joined = out.join(" | ");
    assert!(
        joined.contains("TOKEN=explicit-github"),
        "explicit GITHUB_TOKEN must reach the child, got: {joined}"
    );
    assert!(
        joined.contains("OPENAI=explicit-openai"),
        "explicit OPENAI_API_KEY must reach the child, got: {joined}"
    );
    assert!(
        !joined.contains("parent-github-must-not-leak") && !joined.contains("parent-openai-must-not-leak"),
        "inherited secrets must not leak: {joined}"
    );
    assert!(
        !joined.contains("inherited-must-not-leak"),
        "an inherited secret with no explicit override must be removed: {joined}"
    );
    assert!(joined.contains("BENIGN=benign-value"), "ordinary env must pass through: {joined}");

    std::env::remove_var("GITHUB_TOKEN");
    std::env::remove_var("OPENAI_API_KEY");
    std::env::remove_var("V311_INHERITED_API_KEY");
}
