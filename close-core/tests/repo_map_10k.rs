//! v1.0.117 (M3) — the 10k-file gate.
//!
//! The milestone promises: a map of 10k files generated in ≤2s and capped at
//! ≤2k tokens. Both are measured here on a synthetic tree, with the clock
//! around the SCAN+RENDER only (building the fixture is not part of the cost).

use std::io::Write;

#[test]
fn ten_thousand_files_under_two_seconds_and_two_k_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    // 100 × 100: realistic directory fan-out, not one flat directory (a flat
    // 10k dir measures the filesystem, not the map).
    for d in 0..100 {
        let sub = root.join(format!("crate{d:03}/src"));
        std::fs::create_dir_all(&sub).expect("mkdir");
        for f in 0..100 {
            let p = sub.join(format!("mod{f:03}.rs"));
            let mut file = std::fs::File::create(p).expect("create");
            let body = format!(
                "//! generated module {f} of crate {d}\n\
                 use crate::core::{d};\n\
                 pub struct Item{d}_{f};\n\
                 pub enum Kind{d}_{f} {{ A, B }}\n\
                 pub fn build_{d}_{f}() -> Item{d}_{f} {{ Item{d}_{f} }}\n\
                 fn helper_{d}_{f}() {{}}\n"
            );
            file.write_all(body.as_bytes()).expect("write");
        }
    }

    let started = std::time::Instant::now();
    let report = close_core::repo_map::render_report(root, 2_000);
    let elapsed = started.elapsed();

    println!(
        "10k: files={} symbols={} shown={} tokens={} chars={} elapsed_ms={}",
        report.files, report.symbols, report.shown, report.tokens, report.chars, report.elapsed_ms
    );

    assert_eq!(report.files, 10_000, "the scan must see every file");
    assert!(
        elapsed.as_millis() < 2_000,
        "map generation took {}ms (limit 2000ms)",
        elapsed.as_millis()
    );
    assert!(
        report.tokens <= 2_048,
        "map must fit the 2k-token budget, got {} tokens",
        report.tokens
    );
    assert!(
        report.text.contains("more file(s) not shown"),
        "a truncated 10k map must say so explicitly"
    );
    // The header must still report the true size, not the shown slice.
    assert!(report.text.contains("10000 file(s)"));
}
