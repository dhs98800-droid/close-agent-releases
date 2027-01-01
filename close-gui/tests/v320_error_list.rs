//! v3.0 R20 — the snapshot of the ONE error list.
//!
//! The keychain error was a paragraph per provider, printed into a red box.
//! Six broken models filled the settings page and the user could not use
//! it. The replacement is ONE component (`web/error_list.js`): a summary
//! line, the rows behind "View", a reason written once for the whole list,
//! a height cap, and only the most recent error set.
//!
//! What is pinned here is the WORDS. The rendered text of a list with 1, 6
//! and 20 rows is compared against `web/tests/error_list.snap`, so a change
//! to what the user reads has to be a deliberate one.
//!
//! v3.0.6 (I-74): the behavioural layer used to look for `node` or `jsc` and
//! silently skip when neither existed — a test that reports nothing is not a
//! gate. It now runs in the in-process engine (boa) on every platform, the same
//! engine the other frontend suites use.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The block the harness prints between the two markers.
fn snapshot_of(stdout: &str) -> String {
    let start = stdout
        .find("SNAPSHOT-BEGIN\n")
        .expect("the harness did not print the snapshot")
        + "SNAPSHOT-BEGIN\n".len();
    let end = stdout[start..]
        .find("\nSNAPSHOT-END")
        .expect("the harness did not close the snapshot");
    stdout[start..start + end].trim_end().to_string()
}

#[test]
fn the_error_list_renders_the_pinned_text() {
    let out = common::eval_with_modules(
        &[
            ("dom.js", &web("tests/dom.js")),
            ("module.js", &web("error_list.js")),
        ],
        &web("tests/error_list.harness.js"),
    );
    assert!(out.contains("ALL PASS"), "the harness failed\n--- output ---\n{out}");

    // The rendered text of 1, 6 and 20 rows is PINNED. This is the acceptance
    // criterion of the round: the words a user reads must not change by
    // accident, and the reason must appear once per cause.
    let expected = web("tests/error_list.snap");
    let actual = snapshot_of(&out);
    assert_eq!(
        actual.trim_end(),
        expected.trim_end(),
        "the rendered error list changed; update web/tests/error_list.snap on purpose"
    );
}
#[test]
fn the_error_list_component_is_served_and_loaded() {
    let html = web("index.html");
    let server = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("server.rs"),
    )
    .expect("server.rs");
    assert!(
        html.contains("<script src=\"error_list.js\"></script>"),
        "index.html must load the error list component"
    );
    assert!(
        server.contains("path: \"/error_list.js\""),
        "/error_list.js must be registered in EMBEDDED_ASSETS, or the page 404s in the middle of the program"
    );
}
