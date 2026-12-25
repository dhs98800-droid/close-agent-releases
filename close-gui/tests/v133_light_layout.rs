//! v1.0.133 light-mode alignment contracts.
//!
//! These are cascade tests, not substring tests. The stylesheet has eight
//! layered passes, so "the rule exists" proves nothing: what a user sees is the
//! winner after specificity and source order. Every assertion below resolves
//! the competing declarations for one property and checks WHICH one wins, so
//! re-ordering a block, adding a later same-specificity rule, or deleting the
//! winning selector all turn the test red.
//!
//! What is pinned, and the defect each one came from:
//!   1. the sidebar had three left insets (brand 14, head/search/chips 12, list
//!      rows 8), so its left edge was ragged on every scroll;
//!   2. .row-item reserved 2px with border-left: 2px solid transparent, which
//!      pushed every title 2px right of the search field's text;
//!   3. seven equal-width pills with their own outlines read as a cramped
//!      cluster; the row is now one segmented track with one white thumb;
//!   4. the sidebar and the transcript were both #fbfbfd, so the window read as
//!      one undivided sheet;
//!   5. the effort select was 25px wide with a 12px caret inset, leaving 11px
//!      for the value it had to show.

use std::path::PathBuf;

#[derive(Debug, Clone)]
struct Decl {
    selector: String,
    prop: String,
    value: String,
    /// (id, class/attr/pseudo-class, element) - the cascade's first three keys.
    spec: (u32, u32, u32),
    /// Source order; the fourth key, and the only tie-breaker left.
    order: usize,
}

fn css() -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("web")
        .join("style.css");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Remove comments so a commented-out rule cannot satisfy a test.
fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn specificity(selector: &str) -> (u32, u32, u32) {
    let (mut id, mut class, mut elem) = (0u32, 0u32, 0u32);
    let bytes = selector.as_bytes();
    let mut i = 0;
    let mut expect_element = true;
    while i < bytes.len() {
        match bytes[i] {
            b'#' => { id += 1; expect_element = false; }
            b'.' | b'[' => { class += 1; expect_element = false; }
            b':' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                    elem += 1;
                    i += 1;
                } else {
                    class += 1;
                }
                expect_element = false;
            }
            b' ' | b'>' | b'+' | b'~' | b',' => { expect_element = true; }
            b'(' | b')' | b'*' => {}
            c if (c as char).is_ascii_alphanumeric() || c == b'-' || c == b'_' => {
                elem += u32::from(expect_element);
                expect_element = false;
            }
            _ => {}
        }
        i += 1;
    }
    (id, class, elem)
}

/// Split a declaration block on ';', ignoring ';' inside quotes or parentheses
/// (the caret arrow is an inline SVG data URL and contains both).
fn split_decls(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let (mut quote, mut depth) = (0u8, 0i32);
    for ch in body.chars() {
        match ch {
            '"' | '\'' => {
                if quote == 0 {
                    quote = ch as u8;
                } else if quote == ch as u8 {
                    quote = 0;
                }
                cur.push(ch);
            }
            '(' if quote == 0 => { depth += 1; cur.push(ch); }
            ')' if quote == 0 => { depth -= 1; cur.push(ch); }
            ';' if quote == 0 && depth == 0 => {
                if let Some((p, v)) = cur.split_once(':') {
                    out.push((p.trim().to_string(), v.trim().to_string()));
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if let Some((p, v)) = cur.split_once(':') {
        out.push((p.trim().to_string(), v.trim().to_string()));
    }
    out
}

fn declarations() -> Vec<Decl> {
    let source = strip_comments(&css());
    let bytes = source.as_bytes();
    let mut decls = Vec::new();
    let mut order = 0usize;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let prelude = source[start..i].trim().to_string();
                if prelude.starts_with('@') {
                    i += 1;
                    start = i;
                    continue;
                }
                let mut depth = 1i32;
                let mut j = i + 1;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                let body = &source[i + 1..(j - 1).max(i + 1)];
                for selector in prelude.split(',') {
                    let selector = selector.trim().to_string();
                    let spec = specificity(&selector);
                    for (prop, value) in split_decls(body) {
                        decls.push(Decl {
                            selector: selector.clone(),
                            prop,
                            value,
                            spec,
                            order,
                        });
                        order += 1;
                    }
                }
                i = j;
                start = i;
            }
            b'}' => { i += 1; start = i; }
            _ => { i += 1; }
        }
    }
    decls
}

/// The declaration that actually applies: highest specificity, then last in
/// source order. Candidates are the selectors that could match the same box.
fn winner<'a>(decls: &'a [Decl], candidates: &[&str], prop: &str) -> &'a Decl {
    decls
        .iter()
        .filter(|d| d.prop == prop && candidates.contains(&d.selector.as_str()))
        .max_by_key(|d| (d.spec, d.order))
        .unwrap_or_else(|| panic!("no declaring rule for {prop} among {candidates:?}"))
}

fn num(value: &str) -> f64 {
    value
        .trim_end_matches("px")
        .trim()
        .parse::<f64>()
        .unwrap_or_else(|_| panic!("expected a px length, got {value:?}"))
}

#[test]
fn every_sidebar_block_starts_on_one_inset() {
    let decls = declarations();
    let inset = winner(&decls, &[":root"], "--side-inset");
    assert_eq!(num(&inset.value), 12.0, "the sidebar inset is three grid units");

    let brand = winner(
        &decls,
        &[".sidebar-brand", "#session-drawer .sidebar-brand"],
        "padding",
    );
    assert!(
        brand.value.contains("var(--side-inset)"),
        "the brand row must share the sidebar inset, got {:?}",
        brand.value
    );

    let list = winner(
        &decls,
        &["#session-list", "#session-drawer #session-list"],
        "padding",
    );
    assert!(
        list.value.contains("var(--side-inset)"),
        "the session list must share the sidebar inset, got {:?}",
        list.value
    );
    // The list scrolls, so its 11px scrollbar used to come out of the same 12px
    // inset and pull every row 11px left of the search field. The gutter is now
    // reserved and subtracted from the padding, not from the row.
    let list_sel = ["#session-list", "#session-drawer #session-list"];
    let gutter = winner(&decls, &list_sel, "scrollbar-gutter");
    assert_eq!(gutter.value, "stable", "a short list must not change row width");
    let scroll_w = winner(&decls, &[":root"], "--scroll-w");
    assert_eq!(num(&scroll_w.value), 11.0);
    assert_eq!(
        list.value,
        "var(--s4) calc(var(--side-inset) - var(--scroll-w)) var(--s8) var(--side-inset)",
        "the row's right edge must land on the search field's right edge"
    );

    let legacy = decls
        .iter()
        .find(|d| d.selector == "#session-list" && d.prop == "padding")
        .expect("the legacy #session-list padding is missing");
    assert!(
        (list.spec, list.order) > (legacy.spec, legacy.order),
        "the aligned list padding must outrank the legacy 8px one"
    );
}

#[test]
fn the_row_marker_no_longer_indents_the_title() {
    let decls = declarations();
    let deps = [".row-item", "#session-drawer #session-list .row-item"];
    let border = winner(&decls, &deps, "border-left");
    assert_eq!(
        border.value, "0",
        "the 2px transparent marker border must be gone, got {:?}",
        border.value
    );
    let padding = winner(&decls, &deps, "padding-left");
    assert_eq!(
        padding.value, "calc(var(--side-text) - var(--side-inset))",
        "titles must be positioned by the shared text column, not by a border"
    );
    let text = winner(&decls, &[":root"], "--side-text");
    assert_eq!(num(&text.value), 20.0);
    let input_padding = winner(&decls, &[".session-search-row input"], "padding")
        .value
        .clone();
    assert!(
        input_padding.contains("8px"),
        "the search field's own text inset changed, got {input_padding:?}"
    );
}

#[test]
fn the_category_row_is_one_segment_track() {
    let decls = declarations();
    let track_sel = "#session-drawer .session-category-bar";
    let track_bg = winner(&decls, &[".session-category-bar", track_sel], "background");
    assert!(
        track_bg.value.starts_with("rgba("),
        "the filter row must be one translucent track, got {:?}",
        track_bg.value
    );
    assert_eq!(track_sel, track_bg.selector, "the segmented track must win");
    let track_pad = winner(&decls, &[".session-category-bar", track_sel], "padding");
    assert_eq!(track_pad.value, "2px");
    let track_radius = winner(&decls, &[".session-category-bar", track_sel], "border-radius");
    assert_eq!(track_radius.value, "var(--r-ctl)");

    let chip = "#session-drawer .session-category-bar .cat-chip";
    let radius = winner(&decls, &[".cat-chip", chip], "border-radius");
    assert_eq!(
        radius.value, "calc(var(--r-ctl) - 2px)",
        "chips must be segments inside the track, not capsules"
    );
    let border = winner(&decls, &[".cat-chip", chip], "border");
    assert_eq!(border.value, "0", "a segment carries no outline of its own");
    let flex = winner(&decls, &[".cat-chip", chip], "flex");
    assert_eq!(flex.value, "1 1 0", "seven filters must share the width evenly");
    let active = winner(
        &decls,
        &[
            ".cat-chip.active",
            "#session-drawer .session-category-bar .cat-chip.active",
        ],
        "background",
    );
    assert_eq!(active.value, "var(--paper)", "the selected segment is the thumb");
}

#[test]
fn the_sidebar_and_the_transcript_are_two_panes() {
    let decls = declarations();
    let drawer = winner(
        &decls,
        &[
            "body.has-sidebar #session-drawer",
            "body.has-sidebar #session-drawer.hidden",
        ],
        "background",
    );
    assert_eq!(
        drawer.value, "var(--tint)",
        "the sidebar must be a distinct, flat surface, got {:?}",
        drawer.value
    );
    assert!(
        !drawer.value.contains("gradient"),
        "a 1-2% vertical ramp only reads as a seam at the pane boundary"
    );
}

#[test]
fn the_reasoning_select_has_room_for_its_value() {
    let decls = declarations();
    let sel = ".reasoning-effort-select";
    let min_width = winner(&decls, &[sel], "min-width");
    assert!(
        num(&min_width.value) >= 34.0,
        "the effort control must not collapse below its value, got {}",
        min_width.value
    );
    let padding = winner(&decls, &[sel], "padding");
    assert!(
        padding.value.contains("13px"),
        "the caret needs its own inset so the value is not clipped, got {:?}",
        padding.value
    );
    let position = winner(&decls, &[sel], "background-position");
    assert!(
        position.value.starts_with("right 2px"),
        "the caret must sit at the control's edge, got {:?}",
        position.value
    );
}

/// v4.0.0 QA (F3) restored a real dark theme: the same palette tokens are
/// declared a second time, once each, as a full override inside the single
/// `html[data-theme="dark"]` block. A colour token therefore has exactly one
/// light definition (`:root`) and exactly one dark definition; every other
/// definition is still a duplicate palette.
const DARK_THEME: &str = "html[data-theme=\"dark\"]";

fn is_dark_theme_scope(selector: &str) -> bool {
    selector == DARK_THEME
        || selector.starts_with("html[data-theme=\"dark\"]")
        || selector.contains(".theme-dark")
}

#[test]
fn the_palette_is_defined_once_and_on_one_ink() {
    let decls = declarations();
    // Every colour token resolves in exactly one place per theme. Four :root
    // blocks used to redefine --ink/--tint/--accent/--edge with slightly
    // different values, so two borders on the same screen could come from two
    // palettes. The dark theme may override each colour token, but only once
    // and only inside its one token block.
    let colour_tokens = [
        "--ink", "--secondary", "--muted", "--ghost", "--rule", "--edge", "--line",
        "--paper", "--paper-flat", "--tint", "--glass", "--err", "--ok", "--warn",
        "--accent", "--accent-ink", "--accent-tint", "--accent-soft",
        "--glass-bg", "--glass-border",
    ];
    let shared_tokens = ["--sans", "--mono"];
    for token in colour_tokens.iter().chain(shared_tokens.iter()).copied() {
        let light: Vec<&Decl> = decls
            .iter()
            .filter(|d| d.prop == token && !is_dark_theme_scope(&d.selector))
            .collect();
        assert_eq!(
            light.len(),
            1,
            "{token} must be defined exactly once outside the dark theme, found {}: {:?}",
            light.len(),
            light.iter().map(|d| d.selector.as_str()).collect::<Vec<_>>()
        );
        assert_eq!(
            light[0].selector, ":root",
            "{token} must live in the one light :root palette, not {}",
            light[0].selector
        );
        let dark_elsewhere = decls
            .iter()
            .filter(|d| {
                d.prop == token && d.selector != DARK_THEME && is_dark_theme_scope(&d.selector)
            })
            .count();
        assert_eq!(
            dark_elsewhere, 0,
            "{token} must not be redefined inside a dark component selector"
        );
        let dark_defined = decls
            .iter()
            .filter(|d| d.prop == token && d.selector == DARK_THEME)
            .count();
        let expect_dark = if colour_tokens.contains(&token) { 1 } else { 0 };
        assert_eq!(
            dark_defined, expect_dark,
            "{token} must be overridden exactly once in the single {DARK_THEME} block              when it is a colour token, found {dark_defined}"
        );
    }

    // One ink base for every translucent border, divider and shadow in the
    // light palette. The old set mixed cool rgba(16,24,40) with pure
    // rgba(0,0,0) - two different greys on one card is exactly what "the
    // colours do not match" looked like. The dark theme deliberately paints
    // its own shadows/overlays with black alpha on a dark surface, so it is
    // checked as a separate palette instead of being compared against light.
    for forbidden in [
        "rgba(16, 24, 40", "rgba(16,18,24", "rgba(16, 18, 24",
        "rgba(20, 20, 26", "rgba(0, 0, 0, 0.", "rgba(0, 0, 0, .",
    ] {
        let leaked: Vec<&Decl> = decls
            .iter()
            .filter(|d| !is_dark_theme_scope(&d.selector) && d.value.contains(forbidden))
            .collect();
        assert!(
            leaked.is_empty(),
            "a second ink base survived outside the dark theme: {forbidden} in {:?}",
            leaked
                .iter()
                .map(|d| (d.selector.as_str(), d.value.as_str()))
                .collect::<Vec<_>>()
        );
    }
    let edge = winner(&decls, &[":root"], "--edge");
    assert_eq!(edge.value, "rgba(17, 17, 17, 0.08)");
    let border = winner(&decls, &[":root"], "--glass-border");
    assert_eq!(border.value, "rgba(17, 17, 17, 0.07)");
    let light_ink = winner(&decls, &[":root"], "--ink");
    assert_eq!(light_ink.value, "#1d1d1f", "the light palette keeps its ink");
    let dark_ink = winner(&decls, &[DARK_THEME], "--ink");
    assert_eq!(dark_ink.value, "#f5f5f7", "the dark palette overrides ink once");
}

#[test]
fn no_second_accent_or_candy_status_colour_survives() {
    let css = css();
    // Nine accents, five greens, five reds and six ambers shipped at once.
    for forbidden in [
        "#0071e3", "#0077ed", "#0a63c9", "#6366f1", "#6e5cf6", "#4a4fd0",
        "#3730a3", "#3b82f6", "#58a6ff", "#2f5fe3", "#34c759", "#2f9e44",
        "#2d7a48", "#ef4444", "#dc2626", "#b42318", "#d68a1f", "#b06f10",
        "#c9821f", "#9a5f0a", "#f59e0b",
    ] {
        assert!(
            !css.to_lowercase().contains(forbidden),
            "{forbidden} is a one-off colour; the token exists"
        );
    }
    let decls = declarations();
    // A filled tint must be opaque: the same selected row sat on paper, tint and
    // glass, and a 7% alpha fill came out three different colours.
    let tint = winner(&decls, &[":root"], "--accent-tint");
    assert_eq!(tint.value, "#EEF0FF", "the filled accent tint must be opaque");
    let accent = winner(&decls, &[":root"], "--accent");
    assert_eq!(accent.value, "#4F46E5");
    let ok = winner(&decls, &[":root"], "--ok");
    let err = winner(&decls, &[":root"], "--err");
    let warn = winner(&decls, &[":root"], "--warn");
    assert_eq!((ok.value.as_str(), err.value.as_str(), warn.value.as_str()), ("#3A6B4A", "#8B3A3A", "#8B6B4A"));
}
