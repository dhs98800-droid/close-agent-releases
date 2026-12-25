//! v3.0.5 (B-13) — the patch card tolerates exactly what the parser accepts.
//!
//! NUMBERING NOTE: B-13 had no row in docs/v3/BUG-BACKLOG.md. It was named in a
//! commit subject only ("docs/v3: B-13 (patch header tolerance) and B-14 …",
//! 6b5790e), and the diff of that commit added the B-14 row alone. So the defect
//! was RECORDED and never written down — a numbering slip, not a phantom. This
//! file is the missing record, and the row is written up in the changelog.
//!
//! What the defect was: the review card that renders apply_patch used a stricter
//! file-header regex than the parser that APPLIES the patch
//! (close-core/src/tools/apply_patch.rs). That parser:
//!   * strips a leading UTF-8 BOM;
//!   * strips a trailing CR;
//!   * compares "*** Begin Patch" / "*** End Patch" AFTER trim;
//!   * reads the path after "File:" with .trim(), so "*** Add File:foo.txt"
//!     (no space) is a valid header.
//! The card required exactly one space, so such a patch rendered as NO file
//! block: a change was about to happen and the card said nothing about it.
//!
//! The contract pinned here: for every header spelling the CORE accepts, the
//! CARD shows the file and its lines.

mod common;

use std::path::Path;

use close_core::tool::Tool;

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// Run a script against the shipped diff helpers and return its prints.
///
/// app-chat.js is a WHOLE browser module: its top-level statements want context,
/// bubbles and a live stream. Loading it wholesale in a bare realm therefore
/// fails on the first unrelated global. The patch helpers are one contiguous
/// region of that file (the DIFF_* constants and the four functions above
/// renderPatchDiff), so the harness slices exactly that region — the code under
/// test is the shipped code, not a copy.
fn run(script: &str) -> String {
    let all = web("app-chat.js");
    let start = all
        .find("var DIFF_PATCH_KEYS")
        .expect("app-chat.js lost its DIFF_PATCH_KEYS block");
    let end = all[start..]
        .find("function renderPatchDiff(")
        .map(|i| start + i)
        .expect("app-chat.js lost renderPatchDiff (the end of the helper block)");
    let helpers = &all[start..end];
    let src = format!("{helpers}\n{script}");
    common::eval(&src)
}

/// Parse a patch with the shipped diffParsePatch and print "path|adds|dels"
/// per file, so a test asserts on the card's own numbers.
fn parse(patch: &str) -> String {
    let script = format!(
        "var r = diffParsePatch({});\nprint(r.files.map(function (f) {{ return f.path + \"|\" + f.adds + \"|\" + f.dels; }}).join(\"\\n\"));",
        serde_json::to_string(patch).unwrap()
    );
    run(&script)
}

#[test]
fn a_header_without_a_space_after_the_colon_still_renders_a_file_block() {
    // The exact form the core accepts (strip_prefix("*** Add File:") then
    // .trim()) and the card used to drop.
    let out = parse("*** Begin Patch\n*** Add File:new.txt\n+hello\n*** End Patch\n");
    assert_eq!(
        out.trim(),
        "new.txt|1|0",
        "no-space header must render the file and its line: {out:?}"
    );
}

#[test]
fn the_spaced_header_keeps_working() {
    let out = parse("*** Begin Patch\n*** Add File: new.txt\n+hello\n*** End Patch\n");
    assert_eq!(out.trim(), "new.txt|1|0", "spaced header regression: {out:?}");
}

#[test]
fn a_leading_bom_and_crlf_are_tolerated_like_the_core_does() {
    // The core strips a BOM and a trailing CR before it looks at anything.
    let crlf = "\u{feff}*** Begin Patch\r\n*** Update File: src/a.rs\r\n@@\r\n-old\r\n+new\r\n*** End Patch\r\n";
    let out = parse(crlf);
    assert_eq!(
        out.trim(),
        "src/a.rs|1|1",
        "BOM + CRLF must not hide the file: {out:?}"
    );
}

#[test]
fn an_indented_or_padded_marker_is_tolerated_like_the_core_does() {
    // The core compares the markers after .trim().
    let out = parse("  *** Begin Patch  \n*** Delete File:x.txt\n*** End Patch\n");
    assert_eq!(
        out.trim(),
        "x.txt|0|0",
        "a padded marker must not stop the parse: {out:?}"
    );
}

#[test]
fn the_detector_agrees_with_the_parser_for_every_accepted_header() {
    // diffLooksLikePatch decides whether the card is used AT ALL. If it says no,
    // the user sees the generic tool card and no diff, so it must accept every
    // spelling the core accepts.
    let cases = [
        "*** Begin Patch\n*** Add File:new.txt\n+x\n*** End Patch\n",
        "*** Begin Patch\n*** Add File: new.txt\n+x\n*** End Patch\n",
        "*** Begin Patch\n*** Update File: a.rs\n@@\n-x\n+y\n*** End Patch\n",
        "  *** Begin Patch\n*** Delete File:x\n*** End Patch\n",
    ];
    for (i, case) in cases.iter().enumerate() {
        let script = format!(
            "print(diffLooksLikePatch({}) ? \"yes\" : \"no\");",
            serde_json::to_string(case).unwrap()
        );
        let out = run(&script);
        assert_eq!(out.trim(), "yes", "case {i} must look like a patch: {case:?}");
    }
    // And the negative stays negative: prose is not a patch.
    let script = "print(diffLooksLikePatch(\"just some words\") ? \"yes\" : \"no\");";
    let out = run(script);
    assert_eq!(out.trim(), "no", "prose must not be treated as a patch");
}

#[test]
fn the_core_really_accepts_the_header_the_card_now_renders() {
    // The card was aligned to the CORE, so the core's tolerance is the source of
    // truth: the parser's own normalisation steps, plus an end-to-end apply.
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("close-core/src/tools/apply_patch.rs"),
    )
    .expect("read apply_patch.rs");
    assert!(src.contains("strip_prefix('\\u{feff}')"), "the core strips a BOM");
    assert!(src.contains("fn strip_cr"), "the core strips a CR");
    assert!(
        src.contains("raw_path = rest.trim().to_string()"),
        "the core trims the path after the colon, so the no-space form is legal"
    );

    // End to end: the core really APPLIES the no-space header. The card was
    // aligned to this, so it has to be true of the real parser, not just of the
    // source text above.
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path();
    let prev = close_core::sandbox::Policy::current().workspace().to_path_buf();
    close_core::sandbox::set_workspace(ws);
    // Patch paths are relative to the workspace root - that is the tool's rule.
    let file = ws.join("no-space.txt");
    let patch = "*** Begin Patch\n*** Add File:no-space.txt\n+hello\n*** End Patch\n".to_string();
    let out = close_core::tools::apply_patch::ApplyPatchTool
        .run(serde_json::json!({ "patch": patch }));
    close_core::sandbox::set_workspace(prev);
    assert!(out.is_ok(), "the core must accept the no-space header: {out:?}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap_or_default(),
        "hello\n",
        "the core wrote the file the card now shows"
    );
}
