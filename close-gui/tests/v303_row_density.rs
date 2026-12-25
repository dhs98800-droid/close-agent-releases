//! v3.0.3 B-05 — the tool-transcript density has ONE acceptance caliber, and
//! this test is where the document and the code agree about it.
//!
//! The backlog carried two incomparable numbers: 25 rows at 1280 × 720 (the real
//! 720p window) and a 28-row target nobody could reach without shrinking the
//! row. The round had to choose. It chose the 1400 × 900 caliber (33 rows), and
//! recorded the rejected alternative (a 20 px row) with its reason, so the
//! question cannot reopen as an opinion.

use std::path::Path;

fn architecture() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("repo root")
            .join("docs")
            .join("ARCHITECTURE.md"),
    )
    .expect("docs/ARCHITECTURE.md")
}

#[test]
fn the_density_caliber_is_written_down() {
    let doc = architecture();
    assert!(
        doc.contains("1400 × 900"),
        "the caliber must name the window it is measured in"
    );
    assert!(
        doc.contains("33 tool rows"),
        "the caliber must name the row count"
    );
    assert!(
        doc.contains("25 rows"),
        "the 720p measurement is reported as a measurement, not a target"
    );
    assert!(
        doc.contains("20 px") && doc.contains("I5"),
        "the rejected alternative and WHY it was rejected must stay on the record"
    );
}

#[test]
fn the_row_height_the_caliber_depends_on_is_still_22px() {
    // The caliber assumes the R24-A row: one line, 22 px. If a future change
    // moves the row height, this number and the paragraph must move together.
    let css = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join("style.css"),
    )
    .expect("style.css");
    assert!(
        css.contains("--tool-line-h: 22px") || css.contains("height: 22px"),
        "the 22 px row the acceptance caliber is stated for has moved; update the docs with it"
    );
}
