//! The documentation gate: every message row in PROTOCOL.md names a test that
//! exists, and the row set equals the wire vocabulary.

use close_app_server::{ClientMessage, ServerMessage};

fn rust_sources() -> String {
    fn walk(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).expect("read source dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                out.push_str(&std::fs::read_to_string(&path).expect("read source"));
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out = String::new();
    walk(&root.join("src"), &mut out);
    walk(&root.join("tests"), &mut out);
    out
}

#[test]
fn every_documented_message_names_a_test() {
    let doc = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/v3/PROTOCOL.md"),
    )
    .expect("docs/v3/PROTOCOL.md must exist");
    let sources = rust_sources();
    let mut documented = Vec::new();
    let mut references = 0;
    for line in doc.lines() {
        let line = line.trim();
        if !line.starts_with('|') || !line.trim_start_matches('|').trim_start().starts_with('`') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let tag = cells[0].trim_matches('`').to_string();
        let tests: Vec<&str> = cells
            .last()
            .expect("a row has cells")
            .split('`')
            .skip(1)
            .step_by(2)
            .collect();
        assert!(!tests.is_empty(), "message {tag} has no test reference");
        for name in tests {
            assert!(
                sources.contains(&format!("fn {name}(")),
                "message {tag} names test {name}, which does not exist"
            );
            references += 1;
        }
        documented.push(tag);
    }
    let mut expected: Vec<&str> = ClientMessage::TAGS
        .into_iter()
        .chain(ServerMessage::TAGS)
        .collect();
    expected.sort_unstable();
    documented.sort_unstable();
    assert_eq!(documented, expected, "doc tables and wire vocabulary differ");
    println!(
        "PROTOCOL.md: {} messages, {} test references, all present",
        expected.len(),
        references
    );
}
