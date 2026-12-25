//! v1.0.133 contract tests — BEHAVIOURAL (boa_engine).
//!
//! 132 batched correctly but still re-rendered the whole stable prefix, moved
//! the caret every batch and pinned the viewport with scrollTop. These tests
//! execute the shipped functions and pin the three fixes:
//!   * stable blocks are rendered as DELTAS and inserted before an anchor, so
//!     earlier nodes are never re-created and the body is never re-rendered
//!     during streaming;
//!   * the caret is created once and stays after the tail;
//!   * the follower eases toward a live target, retargets without restarting,
//!     converges, and the first batch is released after the short first tick;
//!   * expanding a reasoning block mid-stream advances the typesetter so the
//!     pending batch is not appended twice.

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

const PREAMBLE: &str = r##"
var __renders = [];
var __carets = 0;
var __reduce = false;
var __timers = {};
var __timerId = 0;
var __delays = [];
var __bodyWrites = 0;
var streamFollowRaf = 0;
var streamFollowLast = 0;
var scrollScrubRaf = 0;
var scrollScrubLast = 0;
var scrollScrubHold = 0;
var autoScroll = true;
var dialogueEl = null;
function setTimeout(fn, ms) { __timerId += 1; __delays.push(ms); __timers[__timerId] = fn; return __timerId; }
function clearTimeout(id) { delete __timers[id]; }
function runNextTimer() {
  var ids = Object.keys(__timers);
  if (!ids.length) return false;
  var id = ids[0];
  var fn = __timers[id];
  delete __timers[id];
  fn();
  return true;
}
function runTimers(limit) {
  var n = 0;
  while (runNextTimer()) { n += 1; if (n > limit) throw new Error("timer runaway"); }
  return n;
}
function requestAnimationFrame() { return 1; }
function cancelAnimationFrame() {}
function updateScrollBottomBtn() {}
function scrollToBottom() {}
function mountStreamCaret() { __carets += 1; }
function streamFollowInner() {}
function streamFollowKick() {}
// Mirrors app.js streamTyperFollow (v1.0.133). The real one is exercised in
// v133_stream_follow.rs; these suites only need the seam to exist.
function streamTyperFollow(host, st) {
  if (st.kind === "reflection") streamFollowInner(host);
  streamFollowKick();
}
function ClassList(el) { this.el = el; }
ClassList.prototype.add = function (c) {
  var s = String(this.el.className || "").split(/\s+/).filter(Boolean);
  if (s.indexOf(c) < 0) s.push(c);
  this.el.className = s.join(" ");
};
ClassList.prototype.remove = function (c) {
  var s = String(this.el.className || "").split(/\s+/).filter(Boolean).filter(function (x) { return x !== c; });
  this.el.className = s.join(" ");
};
function El(tag) {
  var self = this;
  self.tagName = String(tag || "div").toUpperCase();
  self.children = [];
  self.parentNode = null;
  self.className = "";
  self.attrs = {};
  self.dataset = {};
  self.style = {};
  self._text = "";
  self._html = "";
  self.classList = new ClassList(self);
  Object.defineProperty(self, "textContent", {
    get: function () {
      if (self.children.length) {
        return self.children.map(function (c) { return c.textContent; }).join("");
      }
      return self._text;
    },
    set: function (v) { self.children = []; self._text = String(v); self._html = ""; }
  });
  Object.defineProperty(self, "innerHTML", {
    get: function () { return self._html; },
    set: function (v) { if (self._countWrites) __bodyWrites += 1; self._html = String(v); self.children = []; self._text = ""; }
  });
}
El.prototype.appendChild = function (c) { c.parentNode = this; this.children.push(c); return c; };
El.prototype.removeChild = function (c) {
  var i = this.children.indexOf(c);
  if (i >= 0) { this.children.splice(i, 1); c.parentNode = null; }
};
El.prototype.querySelector = function () { return null; };
El.prototype.querySelectorAll = function () { return []; };
El.prototype.setAttribute = function (k, v) { this.attrs[k] = String(v); };
El.prototype.replaceWith = function (node) {
  var p = this.parentNode;
  if (!p) return;
  var i = p.children.indexOf(this);
  if (i < 0) return;
  p.children[i] = node;
  node.parentNode = p;
  this.parentNode = null;
};
var document = {
  createElement: function (tag) { return new El(tag); },
  createTextNode: function (text) { var n = new El("#text"); n._text = String(text); return n; }
};
var window = { matchMedia: function () { return { matches: __reduce }; } };
function renderMarkdown(text) { __renders.push(String(text)); return "MD:" + String(text); }
function highlightBlocks() {}
function enhanceMarkdown() {}
function makeLongCodeCollapsible() {}
function streamReducedMotion() { return false; }
function makeBubble() {
  var body = new El("div");
  var bubble = new El("div");
  bubble.querySelector = function (sel) { return sel === ".md-body" ? body : null; };
  bubble.body = body;
  return bubble;
}
function tailOf(body) {
  for (var i = 0; i < body.children.length; i++) {
    if (String(body.children[i].className) === "md-tail") return body.children[i];
  }
  return body;
}
"##;

const FUNCS: &[&str] = &[
    "streamTickDelay",
    "streamStablePrefix",
    "streamEnsureDom",
    "streamTyperState",
    "streamTyperAppend",
    "streamTyperSchedule",
    "streamTyperTick",
    "streamTyperRenderStable",
    "streamTyperBatch",
    "streamTyperFlush",
    "streamTyperSyncDisplayed",
    "scrollScrollerOf",
    "scrollScrubStep",
];

fn js_number_const(src: &str, name: &str) -> String {
    let needle = format!("var {name} = ");
    for line in src.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(&needle) {
            let value = rest.trim().trim_end_matches(';').trim();
            return format!("var {name} = {value};");
        }
    }
    panic!("{name} not found in app.js");
}

fn harness(body: &str) -> String {
    let src = close_gui::server::app_js_source();
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    for name in [
        "STREAM_TICK_MS",
        "STREAM_TICK_JITTER_MS",
        "STREAM_FADE_MS",
        "STREAM_MERGE_MS",
        "STREAM_FIRST_TICK_MS",
        "STREAM_FOLLOW_TAU_MS",
        "SCROLL_SCRUB_TAU_MS",
        "SCROLL_SCRUB_SETTLE_PX",
    ] {
        s.push_str(&js_number_const(&src, name));
        s.push('\n');
    }
    for name in FUNCS {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(body);
    s
}

/// R: a full-prefix re-render makes render #2 receive both blocks.
#[test]
fn stable_blocks_are_rendered_as_deltas_and_never_rewrite_the_body() {
    let body = r##"
var bubble = makeBubble();
bubble.body._countWrites = true;
streamTyperAppend(bubble, "First block.\n\n", "assistant");
runTimers(20);
streamTyperAppend(bubble, "Second block.\n\n", "assistant");
runTimers(20);
print(__bodyWrites + ":" + __renders.length + ":" + (__renders[0] === "First block.\n\n") + ":" + (__renders[1] === "Second block.\n\n"));
streamTyperFlush(bubble, true);
print(__bodyWrites + ":" + (__renders[2] === "First block.\n\nSecond block.\n\n"));
"##;
    assert_eq!(
        run_js(&harness(body)),
        "0:2:true:true\n1:true",
        "only the newly stable delta may be rendered; the body is re-rendered once, at flush"
    );
}

/// R: mounting the caret per batch makes the count non-zero during streaming.
#[test]
fn the_caret_is_created_once_and_never_moves_per_batch() {
    let body = r##"
var bubble = makeBubble();
for (var i = 0; i < 3; i += 1) {
  streamTyperAppend(bubble, "x", "assistant");
  runTimers(4);
}
var during = __carets;
streamTyperFlush(bubble, true);
print(during + ":" + __carets);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "0:1",
        "streaming must not re-mount the caret; only the final render may"
    );
}

/// R: restarting the follower from a fixed origin per batch breaks monotonicity,
/// and a follower that never converges leaves a gap.
#[test]
fn the_follower_retargets_without_restarting_and_converges() {
    let body = r##"
var sc = { scrollHeight: 1000, clientHeight: 400, scrollTop: 0, style: {} };
dialogueEl = sc;
autoScroll = true;
scrollScrubStep(0);
var a = sc.scrollTop;
scrollScrubStep(16);
var b = sc.scrollTop;
sc.scrollHeight = 1400;
scrollScrubStep(32);
var c = sc.scrollTop;
var armed = 1;
for (var i = 0; i < 200; i += 1) { scrollScrubStep(64 + i * 16); armed = scrollScrubRaf; }
print((a > 0 && b > a && c > b) + ":" + (Math.abs(sc.scrollTop - 1000) < 1) + ":" + armed);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:true:0",
        "the scrub must move monotonically, settle on the live bottom, and STOP arming frames"
    );
}

/// R: the first release must not wait a full 200ms tick.
#[test]
fn the_first_batch_is_released_after_the_short_warmup_tick() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, "x", "assistant");
print(__delays[0]);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "70",
        "the first tick must be the short warmup, not the steady 200ms cadence"
    );
}

/// R: without the sync, a tick after expansion appends the last batch twice.
#[test]
fn expanding_a_reasoning_block_mid_stream_does_not_duplicate_text() {
    let body = r##"
var el = new El("div");
el._typer = { raw: "abcdef", rendered: 3, displayed: 3, timer: 0, kind: "reflection", done: false, dom: null };
streamTyperSyncDisplayed(el);
var synced = el._typer.displayed === 6 && el._typer.rendered === 6;
var more = streamTyperTick(el);
print(synced + ":" + more + ":" + el.children.length);
"##;
    assert_eq!(
        run_js(&harness(body)),
        "true:false:0",
        "expansion must advance the buffers; the next tick must append nothing"
    );
}
