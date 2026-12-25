//! v1.0.134 — a hover highlight must not outlive the hover.
//!
//! The model popover is a list of .popover-row buttons whose only background is
//! :hover { background: var(--accent-tint) }. The painter replaced that
//! background with an inline SVG, so every leave must repaint. It repainted in
//! the next animation frame, and the browser applies the :hover flag in its
//! lifecycle update — which can land AFTER the pointer event. The apply
//! therefore read the PREVIOUS hover value, painted the highlight the row was
//! about to lose, cached it under a "hovered" key, and no later event cleared
//! it: every model row the pointer crossed stayed lit.
//!
//! Two contracts, both behavioural (boa_engine, the shipped functions):
//!   1. a state event schedules a SECOND pass once the frame has settled;
//!   2. an apply that reads a transparent rest colour removes the inline shape
//!      and drops the cache, so the row is clean again.

mod common;

use std::path::PathBuf;


fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in squircle.js"));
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

const PREAMBLE: &str = r##"
var K = 0.45;
var MIN_SIZE = 8;
function getComputedStyle(el) { return el._cs; }
function baseCs(over) {
  var c = {
    display: "block",
    borderTopLeftRadius: "8px", borderTopRightRadius: "8px",
    borderBottomRightRadius: "8px", borderBottomLeftRadius: "8px",
    backgroundColor: "rgba(0, 0, 0, 0)",
    borderTopWidth: "0px", borderTopStyle: "none", borderTopColor: "rgba(0, 0, 0, 0)",
    backgroundImage: "none",
    transitionProperty: "background, color, transform",
    transitionDuration: "120ms, 120ms, 80ms",
    transitionTimingFunction: "ease, ease, ease-out",
    transitionDelay: "0s, 0s, 0s"
  };
  for (var k in over) c[k] = over[k];
  return c;
}
function FakeEl() {
  this.nodeType = 1;
  this.isConnected = true;
  this.offsetWidth = 200;
  this.offsetHeight = 32;
  this.style = {};
  this._cs = baseCs({});
}
function makeRow(fill) {
  var e = new FakeEl();
  e._cs = baseCs({ backgroundColor: fill });
  return e;
}
// A manually pumped animation frame queue: nothing runs until we say so.
var __frames = [];
function requestAnimationFrame(fn) { __frames.push(fn); return __frames.length; }
function cancelAnimationFrame() {}
function pumpFrame() {
  var list = __frames;
  __frames = [];
  for (var i = 0; i < list.length; i++) list[i]();
  return list.length;
}
function pendingFrames() { return __frames.length; }
// v1.1.2: the painter's transient-miss branch schedules a re-check through
// squircleEnqueue, which queues on the painter's real dirty set. The harness
// drives the re-check directly, so the enqueue is a stub here.
function squircleEnqueue() {}
"##;

const FUNCS: &[&str] = &[
    "squirclePx",
    "squircleRadii",
    "squircleIsPill",
    "squirclePath",
    "squircleSvgUrl",
    "squircleComplex",
    "squircleMotion",
    "squircleUnmotion",
    "squircleEligible",
    "squircleApply",
];

fn harness(body: &str) -> String {
    let src = web("squircle.js");
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    for name in FUNCS {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(&js_function(&src, "squircleSettle"));
    s.push('\n');
    // The settle pass re-runs the tracked chain; record instead of repainting.
    s.push_str("var __chained = [];\nfunction squircleChain(node) { __chained.push(node); }\n");
    s.push_str(body);
    s
}

/// The pass that fixes the bug: enqueue, wait for the frame to settle, re-run.
#[test]
fn a_state_event_rechecks_only_after_the_frame_settles() {
    let body = r##"
var el = makeRow("rgb(238, 240, 255)");
squircleSettle(el);
var afterCall = pendingFrames();
pumpFrame();                    // first frame: still inside the event's frame
var afterOne = { chained: __chained.length, pending: pendingFrames() };
pumpFrame();                    // second frame: the :hover flag has settled
print(JSON.stringify({ afterCall: afterCall, afterOne: afterOne, chained: __chained.length, same: __chained[0] === el }));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out, r#"{"afterCall":1,"afterOne":{"chained":0,"pending":1},"chained":1,"same":true}"#,
        "the settle pass must re-run the chain one frame later, not inside the event frame: {out}"
    );
}

/// A null target (an event on a text node) must not schedule anything.
#[test]
fn a_settle_pass_without_a_target_is_a_no_op() {
    let body = r##"
squircleSettle(null);
squircleSettle(undefined);
print(JSON.stringify({ pending: pendingFrames() }));
"##;
    let out = run_js(&harness(body));
    assert_eq!(out, r#"{"pending":0}"#, "no target, no frame: {out}");
}

/// The visible contract: a row that was painted while hovered must be clean
/// again once the author colour is transparent.
#[test]
fn leaving_the_hover_removes_the_painted_highlight() {
    let body = r##"
var el = makeRow("rgb(238, 240, 255)");   // :hover background
squircleApply(el);
var hovered = { img: (el.style.backgroundImage || "").length > 0, key: el.__sqKey.length > 0 };
el._cs = baseCs({});                      // pointer left: background: none
squircleApply(el);
// v1.1.2: one bad measurement no longer erases the shape; the painter keeps it
// and schedules a re-check. Pump the frames it asked for, then read.
var firstPass = (el.style.backgroundImage || "").length > 0;
// The deferred pass schedules squircleEnqueue, which the shim stubs out; drive
// the re-check directly — the second consecutive miss is what clears.
squircleApply(el);
print(JSON.stringify({
  hovered: hovered,
  deferred: firstPass,
  restImg: el.style.backgroundImage || "",
  restKey: el.__sqKey,
  restImgCache: el.__sqImg
}));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"{"hovered":{"img":true,"key":true},"deferred":true,"restImg":"","restKey":"","restImgCache":""}"#,
        "a rest-colour apply must keep the shape for one frame, then drop it and the cache: {out}"
    );
}

/// And the next hover must paint again — an emptied cache is not a dead cache.
#[test]
fn the_next_hover_paints_again_after_the_cache_was_dropped() {
    let body = r##"
var el = makeRow("rgb(238, 240, 255)");
squircleApply(el);
el._cs = baseCs({});
squircleApply(el);
el._cs = baseCs({ backgroundColor: "rgb(238, 240, 255)" });
squircleApply(el);
print(JSON.stringify({ img: (el.style.backgroundImage || "").indexOf("data:image/svg+xml") >= 0, key: el.__sqKey.length > 0 }));
"##;
    let out = run_js(&harness(body));
    assert_eq!(out, r#"{"img":true,"key":true}"#, "re-hover must repaint: {out}");
}

/// Wiring: the semantic tests above call squircleSettle directly, so they stay
/// green if the state-event handler stops scheduling the settle pass. This pins
/// the call site itself: a pointer/focus state change must schedule BOTH the
/// immediate chain repaint and the post-frame re-check.
#[test]
fn the_state_event_handler_schedules_the_settle_pass() {
    let src = web("squircle.js");
    let loop_at = src
        .find("var stateEvents = ['pointerover'")
        .expect("the state-event loop moved or was removed");
    let block = &src[loop_at..src.len().min(loop_at + 900)];
    assert!(
        block.contains("squircleChain(e.target);"),
        "the handler must still repaint immediately: {block}"
    );
    assert!(
        block.contains("squircleSettle(e.target);"),
        "the handler must schedule the post-frame re-check, or a stale :hover \
         value freezes the highlight: {block}"
    );
    assert!(
        src.contains("function squircleSettle("),
        "squircleSettle was removed"
    );
    // And it must be the two-frame variant: one frame is inside the event's own
    // lifecycle update, where the :hover flag has not been applied yet.
    let settle_at = src.find("function squircleSettle(").unwrap();
    let settle = &src[settle_at..src.len().min(settle_at + 400)];
    assert_eq!(
        settle.matches("requestAnimationFrame(").count(),
        2,
        "the settle pass must wait two frames: {settle}"
    );
}
