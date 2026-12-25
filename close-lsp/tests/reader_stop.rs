//! MCP-025 evidence: a dead reader thread must be reported as "reader stopped /
//! server exited" immediately, not dressed up as a query timeout.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use close_lsp::LspClient;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-lsp-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn dead_reader_is_reported_and_later_queries_fail_fast() {
    let dir = temp_dir("reader-stop");
    // Every query for this symbol kills the server instead of answering.
    std::env::set_var("CLOSE_LSP_MOCK_DIE_ON", "die_now");

    let mut client =
        LspClient::spawn(env!("CARGO_BIN_EXE_close-lsp-mock"), &[], &dir).expect("spawn mock server");

    let started = Instant::now();
    let err = client.workspace_symbol("die_now").expect_err("server dies mid-query");
    let first = started.elapsed();
    let msg = err.to_string();
    assert!(
        msg.contains("reader stopped"),
        "the query that kills the reader must name the cause, got: {msg}"
    );
    assert!(!msg.contains("timed out"), "a dead server is not a timeout, got: {msg}");
    assert!(first < Duration::from_secs(1), "must fail fast, took {first:?}");

    let started = Instant::now();
    let err = client.workspace_symbol("calculate_total").expect_err("reader is gone");
    let second = started.elapsed();
    let msg = err.to_string();
    assert!(msg.contains("reader stopped"), "later queries need the same reason, got: {msg}");
    assert!(second < Duration::from_secs(1), "must fail fast, took {second:?}");

    std::env::remove_var("CLOSE_LSP_MOCK_DIE_ON");
    let _ = std::fs::remove_dir_all(&dir);
}
