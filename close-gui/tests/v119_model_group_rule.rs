//! v1.1.9 — the model list's per-group hairline.
//!
//! The settings → models list separates rows with a top hairline that is set by
//! a sibling rule: `.profile-manage-row + .profile-manage-row`. The FIRST row of
//! every group follows its `.profile-vendor-header`, not another row, so the rule
//! never matched it and that row alone stayed fully transparent — measured
//! `border-top-color: rgba(0, 0, 0, 0)` against `rgba(17, 17, 17, 0.07)` on every
//! following row, i.e. the group's first name had no outline while the rest did.
//!
//! CSS cascade behaviour is not reachable from the boa DOM shim (it executes no
//! stylesheet), so this pins the selector and its declaration instead. It fails
//! if the second selector is deleted or its colour is changed away from the token
//! the sibling rule uses — the two must stay identical or a group looks patched.

use std::path::PathBuf;

fn css() -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join("style.css");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn the_first_row_of_every_model_group_gets_the_same_hairline() {
    let css = css();

    let sibling = ".model-manager-list .profile-manage-row + .profile-manage-row { border-top-color: var(--glass-border); }";
    assert!(
        css.contains(sibling),
        "the between-rows hairline must stay: it is what every later row gets"
    );

    let first = ".model-manager-list .profile-vendor-header + .profile-manage-row { border-top-color: var(--glass-border); }";
    assert!(
        css.contains(first),
        "the first row of a group must get the same hairline, or that one entry \
         looks unframed while its siblings are separated"
    );

    // Both rules must paint the same colour; a divergent literal would be
    // invisible in a diff and visible on screen.
    let sibling_colour = sibling.rsplit("border-top-color:").next().unwrap().trim();
    let first_colour = first.rsplit("border-top-color:").next().unwrap().trim();
    assert_eq!(
        sibling_colour, first_colour,
        "the group's first hairline and the between-rows hairline must be one colour"
    );
}
