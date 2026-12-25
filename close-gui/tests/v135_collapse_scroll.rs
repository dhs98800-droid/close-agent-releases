//! v1.0.135 — collapsing a block above the viewport must not throw the
//! transcript upwards.
//!
//! Every turn ends its thinking phase by collapsing .ref-think from up to 360px
//! to a single 22px line. That block is ABOVE the viewport, so each frame the
//! browser clamps scrollTop: a transcript pinned to the bottom jumps up to older
//! content, and the streaming follower then eases back down. The user reported
//! exactly that on every question ("flashes up, then glides down").
//!
//! The fix pins the bottom on every frame of the collapse, and does nothing when
//! the user has scrolled up to read. These tests execute the shipped
//! springCollapseHeight in boa_engine.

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
var __t = 0;
function requestAnimationFrame(fn) { __t += 16; fn(__t); return 1; }
function cancelAnimationFrame() {}
var __reduce = false;
var window = { matchMedia: function (q) { return { matches: __reduce }; } };
// A scroll container that records every write, so we can prove the pin happens
// on every frame rather than once at the end.
var __writes = 0;
var __top = 500;
var __height = 2000;
var dialogueEl = {
  get scrollTop() { return __top; },
  set scrollTop(v) { __writes += 1; __top = v; },
  get scrollHeight() { return __height; }
};
var autoScroll = true;
var __done = 0;
var __kicks = 0;
var __kickMode = "pin";
// v1.1.6: springCollapseHeight no longer writes scrollTop itself; it files an
// intent. "pin" models the scrub landing on the bottom in the same frame;
// "none" proves the spring issued no direct write of its own.
function scrollScrubKick() { __kicks += 1; if (__kickMode === "pin") dialogueEl.scrollTop = dialogueEl.scrollHeight; }
function El() { this.style = {}; }
"##;

fn harness(body: &str) -> String {
    let src = app_js();
    let mut s = String::from(SHIM);
    s.push('\n');
    s.push_str(&js_function(&src, "springCollapseHeight"));
    s.push('\n');
    s.push_str(body);
    s
}

/// The contract: while the block shrinks, the view stays on the newest text.
#[test]
fn a_collapse_above_the_viewport_keeps_the_transcript_at_the_bottom() {
    let body = r##"
var el = new El();
__height = 2000;
springCollapseHeight(el, 360, 22, function () { __done += 1; });
print(JSON.stringify({ top: __top, height: __height, writes: __writes, h: el.style.height, done: __done }));
"##;
    let out = run_js(&harness(body));
    // scrollTop must have tracked scrollHeight (2000), been written on multiple
    // frames, and the collapse must have finished at exactly 22px.
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v["top"], 2000, "the transcript must end glued to the bottom: {out}");
    assert_eq!(v["height"], 2000);
    assert_eq!(v["h"], "22px", "the block must finish collapsed: {out}");
    assert_eq!(v["done"], 1, "done runs exactly once: {out}");
    assert!(
        v["writes"].as_u64().unwrap_or(0) >= 3,
        "the pin must run on every frame, not once at the end: {out}"
    );
}

/// v1.1.6: the spring must only FILE an intent. If a future change re-adds a
/// direct `scrollTop` write inside springCollapseHeight, this goes red while the
/// pin still lands through the (stubbed) scrub.
#[test]
fn the_spring_files_an_intent_and_never_writes_scrolltop_itself() {
    let body = r##"
__kickMode = "none";
var el = new El();
springCollapseHeight(el, 360, 22, function () { __done += 1; });
print(JSON.stringify({ writes: __writes, kicks: __kicks, h: el.style.height, done: __done }));
"##;
    let out = run_js(&harness(body));
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v["writes"], 0, "the spring itself must not write scrollTop: {out}");
    assert!(v["kicks"].as_u64().unwrap_or(0) >= 1, "it must file intents: {out}");
    assert_eq!(v["h"], "22px");
    assert_eq!(v["done"], 1);
}

/// Respect the reader: a user who scrolled up keeps their place.
#[test]
fn a_scrolled_up_reader_is_not_yanked_back_to_the_bottom() {
    let body = r##"
autoScroll = false;
var el = new El();
springCollapseHeight(el, 360, 22, function () { __done += 1; });
print(JSON.stringify({ top: __top, writes: __writes, h: el.style.height }));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out, r#"{"top":500,"writes":0,"h":"22px"}"#,
        "with autoScroll off the collapse must not touch scrollTop: {out}"
    );
}

/// Reduced motion says "no spring", not "no compensation".
#[test]
fn reduced_motion_still_compensates_the_shrink() {
    let body = r##"
__reduce = true;
var el = new El();
springCollapseHeight(el, 360, 22, function () { __done += 1; });
print(JSON.stringify({ top: __top, h: el.style.height, done: __done }));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out, r#"{"top":2000,"h":"22px","done":1}"#,
        "the jump collapse must pin too, or reduced-motion users see the flash: {out}"
    );
}
