//! v1.0.101 — optional diagnostic: encode a few probe strings with a real
//! installed vocabulary and verify the round-trip. Ignored by default; run
//! with CLOSE_TOKENIZER_DIR=<dir> cargo test -p close-core --test tok_probe
//! -- --ignored --nocapture
#[test]
#[ignore]
fn probe_strings() {
    if std::env::var("CLOSE_TOKENIZER_DIR").is_err() {
        eprintln!("CLOSE_TOKENIZER_DIR not set; skipping");
        return;
    }
    for s in [
        "The quick brown fox jumps over the lazy dog.",
        "hello world",
        "internationalization",
        "\u{4f60}\u{597d}\u{4e16}\u{754c}",
        "def foo(bar):",
        "    let x = 42;",
    ] {
        let ids = close_core::tokenizer::encode_exact(s, "deepseek-chat").unwrap();
        let dec = close_core::tokenizer::decode_exact(&ids, "deepseek-chat").unwrap();
        eprintln!("{:?} : {} tokens, roundtrip_ok={}", s, ids.len(), dec == s);
        assert_eq!(dec, s);
    }
}
