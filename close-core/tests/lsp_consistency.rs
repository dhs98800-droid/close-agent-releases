//! W2 / T1.5-3 evidence: LSP-first `find_symbol` / `find_references` with a
//! guaranteed text fallback, exercised on this repository itself.
//!
//! Ladder: (a) `rust-analyzer` is installed and used as the live server. The
//! test asserts the hard safety property: with LSP disabled the output is the
//! text-search output (today's behaviour), and with LSP enabled the output is
//! either project-aware results from rust-analyzer or an identical fallback
//! (500 ms query timeout / empty). Run with `--nocapture` for the raw output.

use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;

fn repo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn w2_find_symbol_and_references_lsp_vs_text() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    let dir = repo_root().to_string_lossy().to_string();
    let sym = "register_builtins";

    // 1) LSP disabled → text-search behaviour.
    std::env::set_var("CLOSE_LSP", "0");
    let text_sym = reg
        .execute("find_symbol", serde_json::json!({"symbol": sym, "dir": dir}), "t1")
        .unwrap()
        .output;
    let text_ref = reg
        .execute("find_references", serde_json::json!({"symbol": sym, "dir": dir}), "t2")
        .unwrap()
        .output;
    std::env::remove_var("CLOSE_LSP");
    println!("W2: [LSP disabled] find_symbol output:\n{text_sym}");
    // Byte slicing a String panics when the cut lands inside a multi-byte
    // character, and this output contains Chinese file paths from the repo:
    // with the v3.0.6 tree the 400th byte fell inside a 3-byte CJK character. Truncate by
    // CHARACTERS — the printed prefix is all this line is for.
    let text_ref_head: String = text_ref.chars().take(400).collect();
    println!("W2: [LSP disabled] find_references output (first 400 chars):\n{text_ref_head}");
    assert!(text_sym.contains(sym), "text search must locate the symbol");

    // 2) LSP enabled → rust-analyzer (rung a). Falls back safely if it is slow.
    std::env::set_var("CLOSE_LSP_CMD", "rust-analyzer");
    std::env::set_var("CLOSE_LSP_ROOT", &dir);
    let lsp_sym = reg
        .execute("find_symbol", serde_json::json!({"symbol": sym, "dir": dir}), "t3")
        .unwrap()
        .output;
    std::env::remove_var("CLOSE_LSP_CMD");
    std::env::remove_var("CLOSE_LSP_ROOT");
    println!("W2: [LSP enabled] find_symbol output:\n{lsp_sym}");

    if lsp_sym == text_sym {
        println!("W2: LSP path returned nothing within 500 ms → fell back to text (output identical). SAFE.");
    } else {
        assert!(lsp_sym.contains(sym), "LSP output must reference the symbol");
        assert!(lsp_sym.contains("definition(s)"), "LSP output must keep the tool's shape (I8)");
        println!("W2: LSP path produced project-aware results (differs from text; same shape).");
    }
}
