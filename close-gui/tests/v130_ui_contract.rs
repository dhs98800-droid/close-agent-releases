//! v1.0.130 contract tests — one formula-driven corner scale, and discrete
//! tool events that follow smoothly instead of snapping.
//!
//! Every assertion is revert-sensitive by construction.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Body text of the function whose signature starts with `needle` (braces
/// balanced; comments are not parsed, so do not put unmatched braces in one).
fn fn_body(src: &str, needle: &str) -> String {
    let start = src
        .find(needle)
        .unwrap_or_else(|| panic!("signature not found: {needle}"));
    let open = src[start..].find('{').map(|o| start + o).expect("no body");
    let mut depth = 0usize;
    for (i, ch) in src[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return src[open..open + i].to_string();
                }
            }
            _ => {}
        }
    }
    panic!("unterminated body for {needle}");
}

/// The corner scale is defined ONCE and every value is a multiple of --u.
#[test]
fn the_corner_scale_is_formula_driven() {
    let css = web("style.css");
    assert!(css.contains("--u: 4px;"), "--u is the base unit");
    for (token, mult) in [("--r-hair", "1"), ("--r-ctl", "2"), ("--r-card", "3.5"), ("--r-sheet", "5.5")] {
        let formula = format!("calc(var(--u) * {mult})");
        let found = css.lines().any(|l| {
            let t = l.trim();
            t.starts_with(&format!("{token}:")) && t.contains(&formula)
        });
        assert!(found, "missing formula token: {token}: {formula}");
    }
    // The legacy names must be aliases, never their own pixel values.
    for legacy in ["--r3", "--r4", "--r6", "--r8", "--r12", "--r16", "--r999"] {
        let bad = format!("{legacy}: ");
        let mut found_px = false;
        for line in css.lines() {
            let t = line.trim();
            if t.starts_with(&bad) {
                let rest = t.trim_start_matches(&bad);
                if rest.starts_with(|c: char| c.is_ascii_digit()) {
                    found_px = true;
                }
            }
        }
        assert!(!found_px, "{legacy} still has a raw pixel value; it must alias a role");
    }
}

/// No rule may reintroduce a hand-written pixel radius: every corner is a role
/// token. 0 / 50% / var() are the only allowed values.
#[test]
fn no_raw_pixel_radius_survives() {
    let css = web("style.css");
    for line in css.lines() {
        let Some(i) = line.find("border-radius:") else { continue };
        let value = line[i + "border-radius:".len()..].trim();
        // Only the declaration up to `;` — a later `padding: 2px` is not a radius.
        let value = value.split(';').next().unwrap_or("").trim();
        // Multi-value shorthands are still var()/0 based; any bare Npx is a bug.
        for token in value.split(' ') {
            let t = token.trim();
            if t.is_empty() {
                continue;
            }
            if t.ends_with("px") && t.trim_end_matches("px").chars().all(|c| c.is_ascii_digit()) {
                panic!("raw pixel radius came back: {line}");
            }
        }
    }
}

/// A tool call is a discrete event: glide, don't snap. Streaming text keeps the
/// instant pin (a token delta would retarget the animation forever).
#[test]
fn discrete_tool_events_follow_smoothly() {
    let app = close_gui::server::app_js_source();
    assert!(app.contains("function scrollToBottomSmooth()"), "the glide helper must exist");
    // v1.1.6: the glide is an INTENT to the single scrub writer; it no longer owns
    // a cubic rAF loop (that second writer fought the streaming follower).
    let smooth = fn_body(&app, "function scrollToBottomSmooth()");
    assert!(
        smooth.contains("scrollScrubKick()"),
        "a discrete tool event must file a scrub intent: {smooth}"
    );
    // The card append and the terminal update are the two moments the transcript
    // used to jump.
    assert!(
        app.contains("groupToolCard(card);\n  scrollToBottomSmooth();"),
        "the tool card must glide into view"
    );
    // R24-A: the finished card rebuilds its ROW through the one renderer and
    // then glides. The old "addReturnLine" block is gone with the rest of the
    // live path's own rendering.
    let finished = fn_body(&app, "function handleToolFinished");
    assert!(
        finished.contains("CloseToolCard.updateRow("),
        "the finished card must rebuild its row through the shared renderer: {finished}"
    );
    assert!(
        finished.trim_end().ends_with("scrollToBottomSmooth();"),
        "the finished card must glide, not jump: {finished}"
    );
    // Streaming still pins instantly — through the one writer, never directly.
    let pin = fn_body(&app, "function scrollScrubPin()");
    assert!(
        pin.contains("c.scrollTop = c.scrollHeight;"),
        "the explicit pin must live in the scrub: {pin}"
    );
    let follow = fn_body(&app, "function streamFollowKick()");
    assert!(
        follow.contains("scrollScrubKick()"),
        "the streaming follower must delegate to the scrub, not write scrollTop: {follow}"
    );
}
