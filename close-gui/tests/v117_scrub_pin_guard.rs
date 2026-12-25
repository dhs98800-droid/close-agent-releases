//! v1.1.7 — the `scrollScrubPin` autoScroll guard is pinned by a test.
//!
//! 1.1.6 replaced every scrollTop writer with one resident scrub loop and made
//! the synchronous pin (`scrollScrubPin`, reached by the 22 non-streaming
//! `scrollToBottom()` call sites: tool output, stuck hint, model retry, plan
//! card, changes, history restore, …) honour `autoScroll`:
//!
//! ```js
//! if (typeof autoScroll !== "undefined" && !autoScroll) {
//!   updateScrollBottomBtn();
//!   return;
//! }
//! ```
//!
//! That guard is the ONLY thing keeping a reader who scrolled up from being
//! yanked back to the bottom in ONE frame — the 1.1.3 regression this release
//! exists to kill. It had no test: deleting the guard (replacing the condition
//! with `if (false)`) left the whole `close-gui` suite green, so the invariant
//! could vanish silently in a later refactor.
//!
//! These tests execute the SHIPPED `scrollScrubPin` / `scrollToBottom` in boa.
//! The fake element clamps writes at `scrollHeight - clientHeight` like a
//! browser does, so "the pin ran" means "the viewport reached max" — not just
//! "a number was assigned". Every detached case is paired with an attached
//! control that MUST write, which is what gives the detached assertion its
//! discriminating power.

mod common;

use std::path::PathBuf;

fn app_js() -> String {
    // v3.0: the client is five slices now; this test reads it as one document.
    close_gui::server::app_js_source()
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in app.js"));
    let bytes = src.as_bytes();
    let open = src[start..]
        .find('{')
        .map(|o| start + o)
        .expect("opening brace");
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                b'"' | b'\'' | b'\x60' => quote = Some(c),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return src[start..=i].to_string();
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    panic!("unterminated function {name}");
}

/// A scroll container that clamps like a browser and records every write.
///
/// Geometry: scrollHeight 2000, clientHeight 400 → max scrollTop 1600.
/// `__wheelUp(px)` reproduces the POST-condition of the real gesture path
/// (`markUserScroll` → `scrollGestureIsUpward` → `detachScroll`): autoScroll
/// goes false and the viewport leaves the bottom. The user's own gesture is not
/// an app write, so the write counter is cleared after it.
const SHIM: &str = r##"
var __writes = 0;
var __top = 1000;
var __height = 2000;
var __clientHeight = 400;
var __btn = 0;
var __reduce = false;
var autoScroll = true;
var scrollScrubRaf = 0;
var messageListEl = null;

function requestAnimationFrame() { return 1; }
function cancelAnimationFrame() { scrollScrubRaf = 0; }
function updateScrollBottomBtn() { __btn += 1; }
function streamReducedMotion() { return __reduce; }
// The scrub's ease path; the pin is what these tests judge, so an intent is
// only counted, never executed here.
function scrollScrubKick() { return 0; }

var dialogueEl = {
  style: {},
  get scrollTop() { return __top; },
  set scrollTop(v) {
    __writes += 1;
    var max = __height - __clientHeight;
    __top = v > max ? max : (v < 0 ? 0 : v);
  },
  get scrollHeight() { return __height; },
  get clientHeight() { return __clientHeight; }
};

function __maxTop() { return __height - __clientHeight; }
function __wheelUp(px) { autoScroll = false; __top = __top - px; __writes = 0; }
"##;

fn harness(body: &str) -> String {
    let src = app_js();
    let mut s = String::from(SHIM);
    // The shipped bodies, in dependency order. scrollScrubStop() is what the
    // pin calls on the attached path, so it comes along instead of being stubbed.
    for name in [
        "scrollScrollerOf",
        "scrollScrubStop",
        "scrollScrubPin",
        "scrollToBottom",
    ] {
        s.push('\n');
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(body);
    s
}

/// BLOCK #9 (v1.1.7): a reader who scrolled up stays put. Zero writes.
#[test]
fn a_detached_reader_sees_no_scrolltop_write_from_the_pin() {
    let body = r##"
// Pin to the bottom first, then the user wheels up 500px — the exact state the
// 1.1.3 regression walked into at the next tool turn.
__top = __maxTop();
__wheelUp(500);
var before = __top;
scrollScrubPin();
print(JSON.stringify({
  writes: __writes,
  top: __top,
  before: before,
  gap: __maxTop() - __top,
  btn: __btn
}));
"##;
    let out = common::eval(&harness(body));
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(
        v["writes"], 0,
        "scrollScrubPin must not write scrollTop while autoScroll is false: {out}"
    );
    assert_eq!(v["top"], v["before"], "the viewport must not move: {out}");
    assert_eq!(
        v["gap"], 500,
        "the 500px the reader claimed must survive: {out}"
    );
    assert!(
        v["btn"].as_u64().unwrap_or(0) >= 1,
        "the jump-to-bottom affordance must still refresh on the guarded path: {out}"
    );
}

/// Positive control for the test above: the SAME geometry with autoScroll on
/// must write, and must land on max. Without this the detached assertion could
/// pass on a harness that never observes writes at all.
#[test]
fn an_attached_viewport_is_pinned_to_max_in_one_write() {
    let body = r##"
autoScroll = true;
__top = __maxTop() - 900;
__writes = 0;
var before = __top;
scrollScrubPin();
print(JSON.stringify({
  writes: __writes,
  top: __top,
  before: before,
  max: __maxTop()
}));
"##;
    let out = common::eval(&harness(body));
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert!(
        before_is_700(&v),
        "setup: the viewport must start 900px up: {out}"
    );
    assert!(
        v["writes"].as_u64().unwrap_or(0) >= 1,
        "an attached pin MUST write scrollTop: {out}"
    );
    assert_eq!(
        v["top"], 1600,
        "an attached pin lands exactly on max: {out}"
    );
    assert_eq!(
        v["top"], v["max"],
        "max is scrollHeight - clientHeight: {out}"
    );
}

fn before_is_700(v: &serde_json::Value) -> bool {
    v["before"] == 700
}

/// The guard has to hold through the real entry point of the 22 call sites,
/// not only when `scrollScrubPin` is called directly.
#[test]
fn scroll_to_bottom_from_a_detached_reader_writes_nothing() {
    let body = r##"
__top = __maxTop();
__wheelUp(500);
var before = __top;
scrollToBottom();
print(JSON.stringify({ writes: __writes, top: __top, before: before, gap: __maxTop() - __top }));
"##;
    let out = common::eval(&harness(body));
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(
        v["writes"], 0,
        "scrollToBottom must not yank a detached reader: {out}"
    );
    assert_eq!(v["top"], v["before"], "the viewport must not move: {out}");
    assert_eq!(v["gap"], 500);
}

/// Positive control for the entry point: attached + far from the bottom (gap
/// 900 > clientHeight * 1.5) skips the glide and pins in one write.
#[test]
fn scroll_to_bottom_attached_reaches_max() {
    let body = r##"
autoScroll = true;
__top = __maxTop() - 900;
__writes = 0;
scrollToBottom();
print(JSON.stringify({ writes: __writes, top: __top, max: __maxTop() }));
"##;
    let out = common::eval(&harness(body));
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert!(
        v["writes"].as_u64().unwrap_or(0) >= 1,
        "attached must write: {out}"
    );
    assert_eq!(
        v["top"], 1600,
        "attached scrollToBottom lands on max: {out}"
    );
}

/// Contract fallback: even if a future harness cannot reach the branch, the
/// shipped body must still carry the guard verbatim. Whitespace-insensitive so
/// a reformat is not a failure, but a deletion or an inverted condition is.
#[test]
fn the_pin_body_still_carries_the_autoscroll_guard() {
    let src = app_js();
    let body: String = js_function(&src, "scrollScrubPin")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let guard: String = r#"if (typeof autoScroll !== "undefined" && !autoScroll) {
      updateScrollBottomBtn();
      return;
    }"#
    .chars()
    .filter(|c| !c.is_whitespace())
    .collect();
    assert!(
        body.contains(&guard),
        "scrollScrubPin lost its autoScroll guard (the 1.1.3 yank is back):\n{body}"
    );
    let write_at = body
        .find("c.scrollTop=c.scrollHeight")
        .expect("the pin must write the bottom");
    let guard_at = body.find(&guard).expect("guard present");
    assert!(
        guard_at < write_at,
        "the guard must run BEFORE the write:\n{body}"
    );
}
