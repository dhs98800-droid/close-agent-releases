//! v3.1 P1 (D5): when the symbol has no trustworthy column and LSP returns no
//! references, the client reports unavailable (so the caller falls back to text
//! search) instead of answering "0 references".

#[test]
fn empty_references_at_an_untrusted_column_fall_back_to_text_search() {
    let dir = std::env::temp_dir().join(format!("close-lsp-fallback-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let def = dir.join("def.rs");
    std::fs::write(&def, "fn a() {}\n\n    fn calculate_total() {}\n").expect("write def.rs");
    std::env::set_var("CLOSE_LSP_CMD", env!("CARGO_BIN_EXE_close-lsp-mock"));
    std::env::set_var("CLOSE_LSP_ROOT", &dir);
    std::env::set_var("CLOSE_LSP_MOCK_NO_CHAR", "1");
    std::env::set_var("CLOSE_LSP_MOCK_DEF_URI", close_lsp::path_to_uri(&def));

    let refs = close_lsp::find_references("calculate_total");
    assert!(
        refs.is_none(),
        "an empty result from a missing column must be reported unavailable, got {refs:?}"
    );

    std::env::remove_var("CLOSE_LSP_CMD");
    std::env::remove_var("CLOSE_LSP_ROOT");
    std::env::remove_var("CLOSE_LSP_MOCK_NO_CHAR");
    std::env::remove_var("CLOSE_LSP_MOCK_DEF_URI");
    let _ = std::fs::remove_dir_all(&dir);
}
