//! v1.0.133 — the reasoning block must follow its own stream.
//!
//! Two defects, both behavioural and both invisible to a string match:
//!
//!   1. the follower was kicked when a delta ARRIVED, not when the tick put it
//!      in the page. The kick therefore read an unchanged scrollHeight, found
//!      nothing to follow and stopped; a burst that landed entirely between two
//!      200ms ticks never moved the viewport. Answers looked fine because a
//!      token delta happens to arrive after most ticks; reasoning arrives in
//!      bursts, so the chain of thought stopped following.
//!   2. the block's own scroll listener treated every programmatic scrollTop
//!      write as a user gesture. The eased follower is far from the bottom for
//!      its first frames, so the very first frame of its own animation set
//!      _stickBottom = false and streamFollowInner then refused to run for the
//!      rest of the turn.
//!
//! These tests execute the shipped functions in boa_engine.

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
    let open = src[start..].find('{').map(|o| start + o).expect("opening brace");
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

fn run_js(script: &str) -> String {
    common::eval(script)
}

const SHIM: &str = r##"
var STREAM_FOLLOW_TAU_MS = 90;
var STREAM_FADE_MS = 150;
var STREAM_MERGE_MS = 320;
var STREAM_TICK_MS = 200;
var __kicks = 0;
var __inners = 0;
var __clock = 0;
function streamFollowKick() { __kicks += 1; }
function streamFollowInner(el) { __inners += 1; }
function streamReducedMotion() { return false; }
function updateScrollBottomBtn() {}
function scrollToBottom() {}

function El(tag) {
  this.tagName = String(tag || "div").toUpperCase();
  this.children = [];
  this.dataset = {};
  this.style = {};
  this._text = "";
  this._listeners = {};
  this.className = "";
}
El.prototype.addEventListener = function (type, fn) {
  (this._listeners[type] = this._listeners[type] || []).push(fn);
};
El.prototype.dispatch = function (type) {
  var l = this._listeners[type] || [];
  for (var i = 0; i < l.length; i += 1) l[i]({ type: type });
};
El.prototype.appendChild = function (child) {
  this.children.push(child);
  child.parentNode = this;
  return child;
};
Object.defineProperty(El.prototype, "textContent", {
  get: function () {
    if (this.children.length) {
      return this.children.map(function (c) { return String(c.textContent); }).join("");
    }
    return this._text;
  },
  set: function (v) { this.children = []; this._text = String(v); }
});

var document = {
  createElement: function (t) { return new El(t); },
  createTextNode: function (t) { return { nodeType: 3, textContent: String(t), parentNode: null }; }
};
var setTimeout = function () { return 0; };
var clearTimeout = function () {};

// Streams every frame synchronously, with a bounded clock so a follower that
// never converges fails instead of hanging.
function requestAnimationFrame(fn) {
  __clock += 16;
  if (__clock > 20000) throw new Error("rAF runaway: the follower never converged");
  fn(__clock);
  return 1;
}
function cancelAnimationFrame() {}
"##;

fn script(fns: &[&str], body: &str) -> String {
    let src = app_js();
    let mut out = String::from(SHIM);
    for name in fns {
        out.push('\n');
        out.push_str(&js_function(&src, name));
        out.push('\n');
    }
    out.push('\n');
    out.push_str(body);
    out
}

#[test]
fn a_reflection_batch_kicks_the_page_follower_after_the_dom_grew() {
    let s = script(
        &["streamTyperFollow", "streamTyperBatch"],
        r##"
var host = new El("div");
host.dataset.collapsed = "0";
var tail = new El("span");
function streamEnsureDom() { return { body: host, tail: tail, anchor: null }; }
var st = { kind: "reflection", raw: "abc", rendered: 0, displayed: 0, dom: null };
streamTyperBatch(host, st, "abc", true); // reduce: no fade span, no timers
print(JSON.stringify({ kicks: __kicks, inners: __inners, tail: tail.textContent }));
"##,
    );
    let out = run_js(&s);
    assert_eq!(
        out, r#"{"kicks":1,"inners":1,"tail":"abc"}"#,
        "a reasoning batch must kick BOTH the page follower and the block follower: {out}"
    );
}

#[test]
fn a_tick_with_nothing_new_still_kicks_the_follower() {
    // The else branch matters: a burst can arrive, be drained by the previous
    // tick, and the next tick then has nothing to append - the page still has to
    // be followed, because the growth from an image or a block render landed in
    // between.
    let s = script(
        &["streamTyperFollow", "streamTyperTick"],
        r##"
var host = new El("div");
host.dataset.collapsed = "0";
host._typer = { kind: "reflection", raw: "done", rendered: 4, displayed: 4, dom: null, timer: 0 };
var more = streamTyperTick(host);
print(JSON.stringify({ kicks: __kicks, inners: __inners, more: more }));
"##,
    );
    let out = run_js(&s);
    assert_eq!(
        out, r#"{"kicks":1,"inners":1,"more":false}"#,
        "a tick with no pending text must still follow: {out}"
    );
}

#[test]
fn a_programmatic_scroll_does_not_detach_the_reasoning_block() {
    let s = script(
        &["stickReflectionToBottom"],
        r##"
var el = new El("div");
el.scrollHeight = 2000;
el.clientHeight = 360;
el.scrollTop = 0;           // the follower's first frames are far from the bottom
stickReflectionToBottom(el);
el.dispatch("scroll");      // this is the follower's own write, not a gesture
print(JSON.stringify({ stick: el._stickBottom === false ? false : true }));
"##,
    );
    let out = run_js(&s);
    assert_eq!(
        out, r#"{"stick":true}"#,
        "a programmatic scroll must not detach follow-mode: {out}"
    );
}

#[test]
fn a_user_wheel_gesture_detaches_and_returning_to_the_bottom_reattaches() {
    let s = script(
        &["stickReflectionToBottom"],
        r##"
var el = new El("div");
el.scrollHeight = 2000;
el.clientHeight = 360;
el.scrollTop = 0;
stickReflectionToBottom(el);
el.dispatch("wheel");       // a real gesture
el.dispatch("scroll");      // ... and its effect
var detached = el._stickBottom === false;
el.scrollTop = 1640;        // the user scrolled back to the bottom
el.dispatch("wheel");
el.dispatch("scroll");
print(JSON.stringify({ detached: detached, reattached: el._stickBottom === true }));
"##,
    );
    let out = run_js(&s);
    assert_eq!(
        out, r#"{"detached":true,"reattached":true}"#,
        "a user gesture must detach, and reaching the bottom must reattach: {out}"
    );
}

#[test]
fn the_inner_follower_converges_on_the_bottom() {
    let s = script(
        &["streamFollowInner"],
        r##"
var el = new El("div");
el.scrollHeight = 2000;
el.clientHeight = 360;
el.scrollTop = 0;
streamFollowInner(el);
print(JSON.stringify({ top: Math.round(el.scrollTop), max: 1640 }));
"##,
    );
    let out = run_js(&s);
    assert_eq!(
        out, r#"{"top":1640,"max":1640}"#,
        "the eased follower must reach the bottom without a user gesture: {out}"
    );
}
