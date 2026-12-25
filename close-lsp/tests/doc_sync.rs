//! MCP-026 evidence: the same document is opened once and then updated with
//! `textDocument/didChange`, instead of being re-opened on every query.

use std::path::PathBuf;

fn mock_exe() -> &'static str {
    env!("CARGO_BIN_EXE_close-lsp-mock")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-lsp-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn references_open_once_then_send_changes() {
    let dir = temp_dir("doc-sync");
    let log = dir.join("mock.log");
    std::env::set_var("CLOSE_LSP_CMD", mock_exe());
    std::env::set_var("CLOSE_LSP_ROOT", &dir);
    std::env::set_var("CLOSE_LSP_MOCK_LOG", &log);

    let first = close_lsp::find_references("calculate_total").expect("lsp available");
    assert_eq!(first.len(), 2);
    let second = close_lsp::find_references("calculate_total").expect("lsp available");
    assert_eq!(second.len(), 2);

    let sent: Vec<String> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    let opens = sent.iter().filter(|m| *m == "textDocument/didOpen").count();
    let changes = sent.iter().filter(|m| *m == "textDocument/didChange").count();
    assert_eq!(opens, 1, "didOpen must be sent once per uri, saw {sent:?}");
    assert_eq!(changes, 1, "the second query must send didChange, saw {sent:?}");

    std::env::remove_var("CLOSE_LSP_CMD");
    std::env::remove_var("CLOSE_LSP_ROOT");
    std::env::remove_var("CLOSE_LSP_MOCK_LOG");
    let _ = std::fs::remove_dir_all(&dir);
}
