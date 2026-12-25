//! v1.1.5 - the composer was measured by collapsing it, and that collapse moved
//! the transcript.
//!
//! `autoGrowTextarea` used to write `height:auto`, read scrollHeight, then write
//! the content height. The two writes are synchronous and never produce a
//! per-keystroke flip (the first version of this file claimed they did; the
//! review measured the 1.1.4 build and found zero oscillation, so that claim is
//! withdrawn). What the collapse DOES do is force a layout in which the
//! transcript is a line taller, and while the box is collapsed the browser
//! clamps scrollTop; restoring the height does not restore the scroll position.
//! Measured on 1.1.4: the clamp belongs to "box shrank while pinned" (a real
//! send measured +67px and 0 negative movement; the clear-first sequence showed
//! -41px on 1.1.4 and 0 on this build). What the mirror removes is the extra
//! layout the collapse forced, not an oscillation.
//!
//! The fix measures on a hidden mirror, so the real box is never collapsed. Two
//! secondary problems came out of the same review and are pinned here as well:
//! the mirror must carry the draft verbatim (a trailing newline measured every
//! draft one line too tall), and a failed send must leave exactly one copy of
//! the text - either the bubble or the draft, never both.
//!
//! These tests pin code shapes; the height tiers (empty 44, one line 44, two
//! lines 66, cap 176) are measured in the release probe, not here.

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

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
    let start = css.find(&needle).unwrap_or_else(|| panic!("rule {selector} missing"));
    let body_start = start + needle.len();
    let end = css[body_start..].find('}').map(|o| body_start + o).expect("unterminated");
    css[body_start..end].to_string()
}

#[test]
fn the_composer_is_never_collapsed_to_measure_itself() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function autoGrowTextarea(");
    assert!(
        !body.contains("style.height = \"auto\""),
        "collapsing the real textarea to measure it is the frame-splitting write that caused the bounce: {body}"
    );
    assert!(
        body.contains("composerMirrorEl()"),
        "measurement must happen on the hidden mirror: {body}"
    );
    assert_eq!(
        body.matches("taskInput.style.height =").count(),
        1,
        "exactly one height write per input: {body}"
    );
}

#[test]
fn the_measuring_mirror_is_offscreen_and_invisible() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function composerMirrorEl(");
    for needle in ["visibility = \"hidden\"", "left = \"-10000px\"", "aria-hidden"] {
        assert!(body.contains(needle), "the mirror must stay invisible ({needle}): {body}");
    }
}

#[test]
fn send_task_settles_the_composer_before_appending_the_bubble() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function sendTask(");
    let grow = body.find("autoGrowTextarea();").expect("sendTask must settle the composer");
    let bubble = body.find("createUserBubble(input").expect("sendTask appends the bubble");
    assert!(
        grow < bubble,
        "clearing the draft after the bubble is what made the follower chase a bottom that was about to move: {body}"
    );
    assert!(body.contains("taskInput.value = \"\""), "sendTask clears the draft: {body}");
}

#[test]
fn send_planned_uses_the_same_order() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function sendPlanned(");
    let grow = body.find("autoGrowTextarea();").expect("sendPlanned must settle the composer");
    let bubble = body.find("createUserBubble(input").expect("sendPlanned appends the bubble");
    assert!(grow < bubble, "same ordering rule as sendTask: {body}");
}

#[test]
fn the_response_handler_does_not_clear_the_draft_again() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function performChat(");
    assert!(
        !body.contains("taskInput.value = \"\""),
        "clearing it after the round-trip is the ordering bug this release removed: {body}"
    );
    assert!(
        body.contains("taskInput.value = input"),
        "a failed send must give the draft back: {body}"
    );
}

/// Review finding (1): appending a newline to the mirror measured EVERY draft
/// one line too tall (empty = 68px instead of the 44px CSS minimum). The shape
/// tests below could not see it, so this pins the value itself.
#[test]
fn the_mirror_measures_exactly_the_draft() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function autoGrowTextarea(");
    assert!(
        body.contains("m.value = taskInput.value;"),
        "the mirror must carry the draft verbatim: {body}"
    );
    assert!(
        !body.contains("+ \"\\n\""),
        "a padded value measures one line too tall: {body}"
    );
    assert!(
        body.contains("Math.min(Math.max(44, m.scrollHeight), MAX)"),
        "the height must be the mirror's scrollHeight, capped: {body}"
    );
    // Review: adding the border back made every tier 2px taller than 1.1.4 and
    // this test still passed. Pin the absence, not just the presence.
    assert!(
        !body.contains("bt + bb") && !body.contains("borderTopWidth) || 0"),
        "no border compensation: {body}"
    );
    // The mirror must be as wide as the real box, and it must copy the font:
    // both are silent-wrong-answer failures that layout cannot show in a unit test.
    assert!(
        body.contains("var w = taskInput.offsetWidth || taskInput.clientWidth;"),
        "measure the real width, unmodified: {body}"
    );
    assert!(
        body.contains("m.style.boxSizing = \"border-box\""),
        "the mirror must use the same box model: {body}"
    );
    assert!(
        body.contains("m.style.width = w + \"px\""),
        "the mirror must take the real width, not an adjusted one: {body}"
    );
    assert!(
        body.contains("m.style[p] = cs[p]"),
        "every wrapping-affecting property must be copied: {body}"
    );
    assert!(js.contains("\"fontFamily\""), "fontFamily must be in the copied list");
}

/// Review finding (5/6): a rejected send used to leave the optimistic bubble in
/// the timeline while the draft was gone; a caught failure restored the draft
/// and kept the bubble, so the same text appeared twice.
#[test]
fn a_failed_send_returns_the_draft_and_drops_the_bubble() {
    let js = close_gui::server::app_js_source();
    let body = fn_body(&js, "function performChat(");
    assert!(body.contains("function sendFailed("), "one failure path: {body}");
    assert!(body.contains("removeChild(host)"), "the optimistic bubble must go: {body}");
    assert!(body.contains("taskInput.value = input;"), "the draft comes back: {body}");
    // Review N1: the global lastUserBubbleEl pointed at whichever bubble was
    // appended LAST, so a slow failure removed the next message. The bubble has
    // to be the one this send created.
    assert!(
        body.contains("const host = sentBubble &&"),
        "the withdrawal must target this send's bubble: {body}"
    );
    assert!(
        !body.contains("lastUserBubbleEl && lastUserBubbleEl.parentNode"),
        "the global slot must not decide which bubble dies: {body}"
    );
    // N2/N3: nothing typed since -> the draft AND its attachments come back;
    // something typed -> the bubble stays as the single copy.
    // N2: a constant here silently disables one of the two branches.
    assert!(
        body.contains("const typedSince = !!taskInput.value.trim();"),
        "typedSince must read the live draft, not a constant: {body}"
    );
    // N2: without .slice() the snapshot aliases the live array, and
    // clearAttachments() empties it in place, so nothing can ever be restored.
    // The snapshot is taken in sendTask, outside this function's body.
    assert!(
        js.contains("const sentAttachments = pendingAttachments.slice();"),
        "the attachment snapshot must be a copy"
    );
    // N2: the node that dies must be host, reached from sentBubble.
    assert!(
        body.contains("host.parentNode.removeChild(host)"),
        "remove exactly the captured host: {body}"
    );
    assert!(
        !body.contains("firstElementChild"),
        "never reach for 'the first message' instead: {body}"
    );
    // N1: restoring must not clobber attachments added during the round-trip.
    assert!(
        body.contains("!pendingAttachments.length"),
        "restore only when nothing new is pending: {body}"
    );
    let guard = body.find("if (!typedSince)").expect("the restore must be guarded");
    let restore = body.find("taskInput.value = input;").expect("restore");
    assert!(
        guard < restore,
        "an unguarded restore would overwrite a draft typed during the round-trip: {body}"
    );
    assert!(
        body.contains("sentAttachments.forEach"),
        "attachments must come back with the draft: {body}"
    );
    assert!(
        body.matches("sendFailed(").count() >= 3,
        "both the rejected and the thrown path use it: {body}"
    );
}

/// Horizontal padding of a rule: "10px 12px" -> 12, "10px" -> 10.
fn horizontal_padding(body: &str) -> f32 {
    let value = body
        .split("padding:")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let parts: Vec<f32> = value
        .split_whitespace()
        .map(|p| p.trim_end_matches("px").parse::<f32>().unwrap_or(0.0))
        .collect();
    match parts.len() {
        0 => 0.0,
        1 => parts[0],
        _ => parts[1],
    }
}

fn number_after(css: &str, key: &str) -> f32 {
    css.split(key)
        .nth(1)
        .and_then(|s| s.split(';').next())
        .map(|s| s.trim().trim_end_matches("px").to_string())
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0)
}

/// Review finding (4): 30 bars at min-width 6 + gap 4 needed 296px in a 255px
/// chart, so the last bars were clipped. Pin the arithmetic, not the constant.
#[test]
fn thirty_bars_fit_the_chart_at_the_default_window() {
    // #usage-chart client width at 1280x880 with the settings drawer open.
    // The INNER width is derived from the rule's own padding, so widening the
    // padding cannot silently pass (review N4).
    const CHART_CLIENT_PX: f32 = 279.0;
    let css = web("style.css");
    let bar = rule_body(&css, ".usage-bar");
    let chart = rule_body(&css, ".usage-chart");
    let min = number_after(&bar, "min-width:");
    let gap = number_after(&chart, "gap:");
    let pad = horizontal_padding(&chart);
    let inner = CHART_CLIENT_PX - 2.0 * pad;
    assert!(min >= 5.0, "bars thinner than 5px are unreadable: {min}");
    let needed = 30.0 * min + 29.0 * gap;
    assert!(
        needed <= inner,
        "30 daily bars need {needed}px but the chart gives {inner}px (min-width {min}, gap {gap}, padding {pad})"
    );
}