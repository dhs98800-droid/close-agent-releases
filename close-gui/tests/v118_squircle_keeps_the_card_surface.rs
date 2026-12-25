//! v1.1.8 — the corner painter must not erase an inline-authored background.
//!
//! Symptom (reported on 1.1.7, and still present after a first, wrong fix): the
//! file/diff viewer opened as an outline with NOTHING inside — its white card was
//! gone, so the transcript behind it showed straight through. Measured on the
//! live window: every pixel inside the card read 189/255 (paper 252 under the 25%
//! scrim), where an opaque card reads 255.
//!
//! Cause: squircle.js paints continuous-curvature corners by replacing an
//! element's background with one inline SVG path. To read the AUTHOR colours it
//! first clears the element's own inline paint (backgroundImage / backgroundColor
//! / borderColor). That works for class-styled surfaces, but the viewer card
//! carries its colour ONLY as an inline style: clearing it leaves
//! getComputedStyle answering 'transparent', so the painter drew fill="none"
//! with just the border. The card became hollow, exactly as reported.
//!
//! Reproduced in a real browser: the same markup renders a white card with
//! style.css alone, and turns into an outline the moment squircle.js is loaded.
//! (An earlier hypothesis — WKWebView compositing — was wrong: the card was
//! hollow in Chromium too, once the painter ran.)
//!
//! These tests pin the three parts of the fix. Delete any of them and the
//! hollow-card regression can come back silently.

use std::path::PathBuf;

fn web_file(name: &str) -> String {
    // v3.0: the client is five slices now; asking for "app.js" means the whole
    // client as one document, which is what this helper's callers assert on.
    if name == "app.js" {
        return close_gui::server::app_js_source();
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn the_painter_leaves_the_content_viewer_alone() {
    let src = web_file("squircle.js");
    assert!(
        src.contains("el.id === 'content-viewer'"),
        "squircleEligible must refuse the viewer by id"
    );
    assert!(
        src.contains("closest('#content-viewer, #content-viewer-scrim')"),
        "the viewer's descendants must be refused too (the card is a child of the overlay)"
    );
    // Applied in BOTH entry points: a tracked element can be repainted later by
    // ResizeObserver or a hover chain without passing eligibility again.
    let apply_at = src.find("function squircleApply(el)").expect("squircleApply");
    let guard = src[apply_at..]
        .find("closest('#content-viewer")
        .expect("squircleApply must bail out for the viewer");
    let clear = src[apply_at..]
        .find("el.style.backgroundImage = ''")
        .expect("the painter clears inline paint");
    assert!(
        guard < clear,
        "the viewer guard must come BEFORE the clear, or the paint is already wiped"
    );
}

#[test]
fn an_inline_authored_fill_survives_the_clear() {
    let src = web_file("squircle.js");
    assert!(
        src.contains("if (ownBg === el.__sqFill) ownBg = el.__sqFromInline ? (el.__sqAuthorBg || '') : '';"),
        "the author value we replaced must be recovered on the next pass"
    );
    assert!(
        src.contains("el.__sqFromInline = fromInline;"),
        "the painter must record whether the author colour came from an inline style"
    );
    assert!(
        src.contains("fill = ownBg;"),
        "when the computed style says transparent, the remembered inline colour is the author colour"
    );
    assert!(
        src.contains("squircleComplex(cs) || ownComplex"),
        "an inline gradient must still count as too complex to flatten, even though the clear hides it"
    );
    // v1.1.8 (d): the same provenance rule for the hairline. The one-frame hold
    // must keep the border sentinel, and a bail-out may only put back a colour
    // the AUTHOR wrote inline — copying a stylesheet colour into the slot would
    // freeze it against the next rule change.
    assert!(
        src.contains("if (el.__sqAuthorBorder) el.style.borderColor = 'transparent';"),
        "the held frame must re-establish the border sentinel, or the author's inline border colour is dropped there"
    );
    assert!(
        src.contains("if (ownBorder && borderFromInline) el.style.borderColor = ownBorder;"),
        "the bail-out may only restore an INLINE border colour; a stylesheet colour must be left to the cascade"
    );
    assert!(
        src.contains("el.__sqAuthorBorderFromInline = borderFromInline;"),
        "the painter must record where the author border came from"
    );
    assert!(
        src.contains("if (ownBorder === 'transparent' && el.__sqAuthorBorderFromInline)"),
        "the painted sentinel may only be resolved back when the author wrote the border INLINE; \
         replaying the recorded computed colour freezes the hairline on a stylesheet colour, \
         so a later rule change can never reach it"
    );
}

#[test]
fn bailing_out_gives_the_inline_paint_back() {
    let src = web_file("squircle.js");
    let bail = src
        .find("squircleUnmotion(el);")
        .expect("the not-paintable bail-out must exist");
    let window = &src[bail.saturating_sub(400)..bail];
    assert!(
        window.contains("el.style.backgroundColor = ownBg;"),
        "the bail-out path must restore the inline background; returning after the clear is the bug"
    );
}

#[test]
fn the_viewer_still_paints_its_own_card() {
    // The viewer is excluded from the painter, so it must keep supplying its own
    // surface. This also pins that nobody fixes the next report by making the
    // card transparent again. v4.0.1 moved that surface from an inline white
    // literal to the shared tokens (light/dark); the opaque fill + border
    // contract is the same, only the paint source changed.
    let app = web_file("app.js");
    let start = app.find("function openContentViewer(").expect("openContentViewer");
    let end = app[start..]
        .find("\nfunction closeContentViewer(")
        .map(|o| start + o)
        .expect("closeContentViewer follows");
    let body = &app[start..end];
    assert!(
        body.contains("content-viewer-box"),
        "the card must keep its own class-styled surface: the outline-without-fill state is the bug"
    );
    let css = web_file("style.css");
    let rule = css
        .find("#content-viewer .content-viewer-box")
        .expect("the viewer card rule moved without this test");
    let tail = &css[rule..];
    let block_end = tail.find('}').expect("viewer card rule closes");
    let block = &tail[..block_end];
    assert!(
        block.contains("background: var(--paper);"),
        "the viewer card must keep its own opaque background: {block}"
    );
    assert!(
        block.contains("border: 1px solid var(--edge);"),
        "the viewer card must keep its own border: {block}"
    );
}
