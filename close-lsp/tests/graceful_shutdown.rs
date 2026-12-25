//! MCP-024 evidence: dropping a client must ask the server to shut down (with a
//! short bound) instead of killing it outright, and must never hang.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use close_lsp::LspClient;

fn mock_exe() -> &'static str {
    env!("CARGO_BIN_EXE_close-lsp-mock")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-lsp-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn methods(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn drop_sends_shutdown_then_exit_and_never_hangs() {
    let dir = temp_dir("graceful");
    let log = dir.join("mock.log");
    std::env::set_var("CLOSE_LSP_MOCK_LOG", &log);
    // Worst case for a grace period: the server takes `shutdown` but never answers.
    std::env::set_var("CLOSE_LSP_MOCK_IGNORE_SHUTDOWN", "1");

    let mut client = LspClient::spawn(mock_exe(), &[], &dir).expect("spawn mock server");
    let defs = client.workspace_symbol("calculate_total").expect("symbol query");
    assert_eq!(defs.len(), 1);

    let started = Instant::now();
    drop(client);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "Drop must stay bounded, took {elapsed:?}");

    let sent = methods(&log);
    let shutdown = sent.iter().position(|m| m == "shutdown");
    let exit = sent.iter().position(|m| m == "exit");
    assert!(shutdown.is_some(), "Drop must send a shutdown request, saw {sent:?}");
    assert!(exit.is_some(), "Drop must send an exit notification, saw {sent:?}");
    assert!(
        shutdown.unwrap() < exit.unwrap(),
        "shutdown must be sent before exit, saw {sent:?}"
    );

    std::env::remove_var("CLOSE_LSP_MOCK_LOG");
    std::env::remove_var("CLOSE_LSP_MOCK_IGNORE_SHUTDOWN");
    let _ = std::fs::remove_dir_all(&dir);
}
