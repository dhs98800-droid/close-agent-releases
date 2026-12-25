//! v1.1.2 - five UI regressions, pinned at the level each one lives.
//!
//! 1. apply_patch diff card: after scrolling a long line right, the +/- tint
//!    stopped where the visible area ended. A block is only as wide as the
//!    scroll viewport; the tint has to follow the content width.
//! 2. Sending in a long conversation: clearing a multi-line draft shrinks the
//!    composer, the transcript grows, and the pin taken at send time is no
//!    longer the bottom - the view sits a composer-height above the newest text
//!    until the follower glides back down.
//! 3. The send key blinking out on hover: a mid-layout measurement (a button
//!    momentarily 0px wide) counted as "not paintable" and the painter erased
//!    the shape; the next frame repainted it.
//! 4. A user message is plain text, so none of the markdown word-break rules
//!    applied: one long URL overflowed the bubble instead of wrapping.
//! 5. After the model finished, a reader who had scrolled up was dragged back
//!    down by the end-of-turn follower kick.
//!
//! The two CSS ones were measured in a probe (see the changelog for numbers);
//! these tests pin the code shapes that produce those measurements and each one
//! fails if its fix is reverted.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Balanced-brace body of the first `{ ... }` after `needle`.
/// A fixed byte window is not a function boundary: performChat outgrew the
/// old 4,000-byte slice (scrollToBottom now sits at +4213), so the pin was
/// reported missing while the code still pinned.
fn fn_body(src: &str, needle: &str) -> String {
    let start = src.find(needle).unwrap_or_else(|| panic!("not found: {needle}"));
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
    panic!("unterminated body for {needle}")
}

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
fn a_diff_line_is_as_wide_as_its_text_so_the_tint_follows_the_scroll() {
    let css = web("style.css");
    let line = rule_body(&css, ".tool-diff-line");
    assert!(
        line.contains("width: max-content"),
        "the line must grow to its content width, or the tint stops at the viewport edge: {line}"
    );
    assert!(
        line.contains("min-width: 100%"),
        "short lines must still fill the row: {line}"
    );
}

#[test]
fn a_user_bubble_wraps_one_long_unbroken_string() {
    let css = web("style.css");
    let bubble = rule_body(&css, ".bubble");
    assert!(
        bubble.contains("overflow-wrap: anywhere"),
        "a pasted URL has no spaces to break at; without overflow-wrap it overflows the bubble: {bubble}"
    );
}

#[test]
fn clearing_the_draft_re_pins_the_transcript() {
    // v1.1.5 moved the clear earlier: it now happens in sendTask, BEFORE the
    // bubble is appended, because the /api/chat round-trip was long enough for
    // the follower to glide toward a bottom that was about to move.
    let js = close_gui::server::app_js_source();
    let start = js.find("function sendTask(").expect("sendTask");
    let end = js
        .find("function sendPlanned(")
        .expect("sendPlanned");
    let body = &js[start..end];
    let clear = body
        .find("taskInput.value = \"\"")
        .expect("sendTask must clear the draft");
    let grow = body.find("autoGrowTextarea();").expect("autoGrowTextarea call");
    let bubble = body
        .find("createUserBubble(input")
        .expect("the bubble is appended in sendTask");
    assert!(
        clear < grow && grow < bubble,
        "clear -> resize -> append (clear {clear}, grow {grow}, bubble {bubble})"
    );
    let pin_body = fn_body(&js, "function performChat(");
    assert!(
        pin_body.contains("scrollToBottom();"),
        "the reply still pins once it lands"
    );
}

#[test]
fn finishing_a_turn_does_not_drag_a_scrolled_up_reader_back_down() {
    let js = close_gui::server::app_js_source();
    let at = js.find("case \"assistant_done\":").expect("assistant_done handler");
    let block = &js[at..js.len().min(at + 3_200)];
    // v1.1.6 (review BLOCK, finalGap): the decision must be taken from the
    // follow state BEFORE the final render. Measuring nearBottom() right after
    // appendAssistantFlush() compared the new geometry with the old scrollTop
    // and permanently detached a following reader.
    let snap = block
        .find("var wasFollowing = autoScroll;")
        .expect("the follow state must be snapshotted");
    let flush = block
        .find("\n      appendAssistantFlush();")
        .expect("the final render must still happen");
    assert!(
        snap < flush,
        "the snapshot must be taken BEFORE the flush, or it reads stale geometry: {block}"
    );
    assert!(
        block.contains("if (!wasFollowing && !nearBottom())")
            && block.contains("streamFollowStop();"),
        "only a reader who was ALREADY detached may be let go: {block}"
    );
    assert!(
        block.contains("autoScroll = false;"),
        "the follow flag must agree with what is on screen: {block}"
    );
}

#[test]
fn a_transient_unpaintable_frame_keeps_the_existing_paint() {
    let js = web("squircle.js");
    let at = js.find("if (!paintable) {").expect("the not-paintable branch");
    // v1.1.8: the branch gained the border-sentinel restore (one line), so the
    // search window grew with it. The assertions below are unchanged: what the
    // test pins is that the deferral happens INSIDE this branch.
    let block = &js[at..js.len().min(at + 1_100)];
    assert!(
        block.contains("el.__sqImg && (el.__sqMissRetries || 0) < 1"),
        "one bad measurement must defer the erase to a re-check (that is the send-key blink): {block}"
    );
    assert!(
        block.contains("el.__sqMissRetries = (el.__sqMissRetries || 0) + 1"),
        "the deferral must be counted, or it never terminates: {block}"
    );
    assert!(
        block.contains("el.style.backgroundImage = el.__sqImg;"),
        "the existing paint must be restored for the re-check: {block}"
    );
    assert!(
        block.contains("requestAnimationFrame("),
        "and the deferred pass must actually be scheduled: {block}"
    );
}
