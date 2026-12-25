//! v3.1 P1 (D5): references are queried at the definition's reported column,
//! not always at character 0.

#[test]
fn references_query_the_definitions_reported_column() {
    let dir = std::env::temp_dir().join(format!("close-lsp-indented-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::env::set_var("CLOSE_LSP_CMD", env!("CARGO_BIN_EXE_close-lsp-mock"));
    std::env::set_var("CLOSE_LSP_ROOT", &dir);
    std::env::set_var("CLOSE_LSP_MOCK_INDENTED", "1");

    let refs = close_lsp::find_references("calculate_total").expect("lsp available");
    assert_eq!(
        refs.len(),
        2,
        "the mock only answers references for the reported column 4; querying character 0 returned {refs:?}"
    );

    std::env::remove_var("CLOSE_LSP_CMD");
    std::env::remove_var("CLOSE_LSP_ROOT");
    std::env::remove_var("CLOSE_LSP_MOCK_INDENTED");
    let _ = std::fs::remove_dir_all(&dir);
}
