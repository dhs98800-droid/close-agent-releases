//! v1.1.3 - the three complaints that survived 1.1.2, pinned where each lives.
//!
//! Measured in an isolated instance (fake model, throwaway data dir) by
//! overriding \`scrollTop\` with a stack-capturing setter and sampling every frame:
//!
//! 1. SEND JUMPS UP. A five-line draft grew the composer from 87px to 174px. The
//!    transcript is its flex sibling, so its viewport shrank by 87px and nobody
//!    re-pinned: the reader sat 87px above the bottom without moving. On send
//!    \`createUserBubble\` called \`scrollToBottom()\`, which wrote
//!    \`scrollTop = 1011\` in one go (clamped to 514) - a +148px single-frame
//!    shift. Now every small correction glides through the follower, and the
//!    composer's own resize feeds that follower instead of a hard pin.
//! 2. THE SEND KEY BLINKS ON HOVER. The squircle paints its fill into an SVG
//!    background-image and set \`backgroundColor: transparent\` underneath; a hover
//!    swaps that image for a new data URI, and \`#send-btn:hover\` also moved the
//!    button (\`translateY(-1px) scale(1.02)\` - measured rect 80x32 -> 81.6x32.64,
//!    top 657.7 -> 659). So the drawn box and the real box disagreed, and the
//!    backdrop was empty. Now the hover does not move the box and the author
//!    colour stays under the shape.
//! 3. SCROLLING UP IS PULLED BACK. \`autoScroll\` was only cleared once a gesture
//!    had left the viewport 80px from the bottom, so a 40px scroll-up kept follow
//!    mode armed and \`streamFollowStep\` overwrote it: 275 writes in 2.2s, ending
//!    at the bottom. Now any upward gesture unpins immediately, and follow mode is
//!    re-armed only when the viewport actually reaches the bottom.
//!
//! Each test fails if its fix is reverted.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// The body of the single function or method whose signature starts at \`needle\`.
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

/// Every rule body that uses \`selector\` exactly (a selector may be repeated).
fn rule_bodies(css: &str, selector: &str) -> Vec<String> {
    let needle = format!("{selector} {{");
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = css[from..].find(&needle) {
        let start = from + rel;
        let body_start = start + needle.len();
        let end = css[body_start..]
            .find('}')
            .map(|o| body_start + o)
            .expect("unterminated rule");
        out.push(css[body_start..end].to_string());
        from = end;
    }
    assert!(!out.is_empty(), "rule {selector} is missing");
    out
}

#[test]
fn sending_glides_the_transcript_instead_of_snapping_it() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function createUserBubble(");
    assert!(
        body.contains("streamFollowKick()"),
        "the send path must hand the move to the follower: {body}"
    );
    assert!(
        !body.contains("scrollToBottom()"),
        "an instant pin here is the +148px single-frame jump that was measured: {body}"
    );
}

#[test]
fn a_small_scroll_correction_glides_and_a_large_one_still_snaps() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function scrollToBottom()");
    // v1.1.6: both branches are now INTENTS to the single scrub writer: a small
    // correction files a kick, a scene change pins immediately.
    let glide = body
        .find("scrollScrubKick()")
        .expect("a small correction must glide through the scrub");
    let snap = body
        .find("scrollScrubPin()")
        .expect("a scene change must still snap");
    assert!(
        glide < snap,
        "the glide branch has to return before the explicit pin: {body}"
    );
    assert!(
        body.contains("clientHeight * 1.5"),
        "the branch needs a distance bound, or a conversation switch would glide: {body}"
    );
}

#[test]
fn an_upward_gesture_unpins_immediately() {
    let js = close_gui::server::app_js_source();
    let gesture = fn_body(&js, "function scrollGestureIsUpward(");
    assert!(
        gesture.contains("deltaY") && gesture.contains("< 0"),
        "wheel-up has to be readable as a direction: {gesture}"
    );
    let mark = fn_body(&js, "function markUserScroll(");
    assert!(
        mark.contains("scrollGestureIsUpward(e)") && mark.contains("detachScroll()"),
        "a user gesture that moves the viewport up must unpin at once: {mark}"
    );
}

#[test]
fn follow_mode_is_re_armed_only_at_the_bottom() {
    let js = close_gui::server::app_js_source();
    let at = js
        .find("dialogueEl.addEventListener(\"scroll\", function () {")
        .expect("the transcript scroll listener");
    let body = fn_body(&js[at..], "dialogueEl.addEventListener(\"scroll\", function () {");
    assert!(
        body.contains("if (atBottom()) autoScroll = true;"),
        "re-arming must require the bottom, not a tolerance window: {body}"
    );
    assert!(
        !body.contains("nearBottom()"),
        "nearBottom is an 80px tolerance; using it here re-arms the follower while the\
         reader is still 79px up, and the follower closes that distance for them: {body}"
    );
}

#[test]
fn a_change_in_the_composer_height_follows_instead_of_pinning() {
    let js = close_gui::server::app_js_source();
    let at = js.find("var composerResizeObs = new ResizeObserver(")
        .expect("the composer observer");
    let body = fn_body(&js[at..], "var composerResizeObs = new ResizeObserver(");
    assert!(
        body.contains("streamFollowKick()"),
        "a growing draft must not move the reader: {body}"
    );
    assert!(
        !body.contains("scrollToBottom()"),
        "pinning here is the same one-frame jump the send path had: {body}"
    );
}

#[test]
fn the_send_key_does_not_move_under_the_pointer() {
    let css = web("style.css");
    for body in rule_bodies(&css, "#send-btn:hover:not(:disabled)") {
        assert!(
            !body.contains("transform:"),
            "a hover that changes the button's own geometry moves the hit area out from\
             under the cursor and mismatches the already-drawn shape: {body}"
        );
    }
}

#[test]
fn a_painted_shape_never_sits_on_a_transparent_backdrop() {
    let js = web("squircle.js");
    assert!(
        !js.contains("el.style.backgroundColor = 'transparent';"),
        "swapping the shape to a new data URI leaves a frame with no image; the backdrop\
         must therefore never be transparent"
    );
    assert!(
        js.contains("el.__sqFill ="),
        "the painted fill has to be remembered so the backdrop can match it"
    );
}
