//! v1.1.1 - two front-end regressions, pinned at the level they live.
//!
//! 1. Workspace tabs (browser / terminal): switching by clicking one tab left the
//!    OTHER one highlighted. The tab's selected background comes from the
//!    [aria-selected="true"] attribute selector, and the continuous-corner
//!    painter replaces that background with an inline SVG. It repainted on
//!    class and disabled only, so an aria-driven switch never repainted: the tab
//!    you left kept the paint. Second half of the same bug: even when it did
//!    repaint, it measured the background in the middle of a CSS colour
//!    transition and read the OLD colour, so the highlight lagged one toggle.
//! 2. Add-model sheet: the provider preset row is a flex child of a column with
//!    max-height 88vh, so it was shrunk to 24px and its chips to 13px high. An
//!    11.5px label with 6px of vertical padding then overflowed the button
//!    ("OpenAI" sat outside its box).
//!
//! The painter and the sheet need a real renderer to measure, so the geometry was
//! verified in a probe page with the real stylesheets (see the changelog); these
//! tests pin the code contracts that produce those numbers, and each one fails if
//! its fix is reverted.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Extract the declarations of the first rule whose selector line is exactly the
/// one asked for, so a declaration written anywhere else cannot satisfy a test.
fn rule_body(css: &str, selector: &str) -> String {
    let needle = format!("{selector} {{");
    let start = css
        .find(&needle)
        .unwrap_or_else(|| panic!("rule {selector} is missing"));
    let body_start = start + needle.len();
    let end = css[body_start..]
        .find('}')
        .map(|o| body_start + o)
        .expect("unterminated rule");
    css[body_start..end].to_string()
}

#[test]
fn the_painter_watches_the_attribute_tabs_actually_switch_on() {
    let js = web("squircle.js");
    assert!(
        js.contains("'aria-selected'"),
        "the painter must repaint when aria-selected changes, or the tab you left stays lit"
    );
    let css = web("workspace.css");
    assert!(
        css.contains(".ws-tab[aria-selected=\"true\"]"),
        "the tab highlight is driven by aria-selected - the fix must keep tracking that"
    );
}

#[test]
fn the_painter_measures_before_it_clears_and_with_transitions_suppressed() {
    let js = web("squircle.js");
    let apply_at = js.find("function squircleApply(el)").expect("squircleApply is missing");
    let apply = &js[apply_at..js.len().min(apply_at + 1_600)];

    // Ordering is the fix: suppress + measure FIRST, clear second. Reading a
    // colour mid-transition returns the old value and paints the wrong state.
    let motion = apply
        .find("squircleMotion(el, getComputedStyle(el));")
        .expect("squircleApply must call squircleMotion before measuring");
    let clear = apply
        .find("el.style.backgroundImage = '';")
        .expect("squircleApply must clear its inline paint before reading the author colours");
    assert!(
        motion < clear,
        "transitions must be suppressed before the inline paint is cleared (motion at {motion}, clear at {clear})"
    );
    assert!(
        !apply.contains("if (painted) squircleMotion"),
        "the transition guard must not be conditional on an existing paint"
    );
}

#[test]
fn the_add_model_preset_row_cannot_be_shrunk() {
    let css = web("style.css");
    let row = rule_body(&css, ".model-preset-row");
    assert!(
        row.contains("flex: 0 0 auto"),
        "the preset row is a flex child of a max-height column; without flex 0 0 auto it is squeezed to 24px and the chips overflow: {row}"
    );
    let chip = rule_body(&css, ".model-preset");
    assert!(
        chip.contains("flex: 0 0 auto"),
        "the chips must not shrink either: {chip}"
    );
}
