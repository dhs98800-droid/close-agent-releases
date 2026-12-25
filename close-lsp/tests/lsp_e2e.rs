//! Hermetic LSP E2E: point the client at the in-crate mock server via the
//! `CLOSE_LSP_CMD` override and verify workspace/symbol + references.

#[test]
fn lsp_roundtrip_against_mock_server() {
    let exe = env!("CARGO_BIN_EXE_close-lsp-mock");
    let dir = std::env::temp_dir().join(format!("close-lsp-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_LSP_CMD", exe);
    std::env::set_var("CLOSE_LSP_ROOT", &dir);

    let defs = close_lsp::find_symbol("calculate_total").expect("lsp available");
    assert_eq!(defs.len(), 1);
    assert!(defs[0].path.contains("def.rs"));
    assert_eq!(defs[0].line, 3);

    let refs = close_lsp::find_references("calculate_total").expect("lsp available");
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().any(|r| r.path.contains("use.rs")));

    std::env::remove_var("CLOSE_LSP");
    let _ = std::fs::remove_dir_all(&dir);
}
