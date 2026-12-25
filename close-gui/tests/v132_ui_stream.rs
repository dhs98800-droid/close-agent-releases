//! v1.0.132 contract tests — BEHAVIOURAL (boa_engine).
//!
//! These tests execute the SHIPPED functions from app.js, not string greps:
//!   * the typesetter batches every delta since the last tick into ONE span;
//!   * a stable prefix is re-rendered once, and NOT again while only the tail
//!     grows; an open code fence is never rendered as markdown;
//!   * a batch span is merged into a plain text node after the merge window;
//!   * reduced motion inserts plain text without a span;
//!   * the reasoning block uses the same controller without the rise;
//!   * a skeleton card is created once, updated in place, taken over by
//!     tool_call_started (same element), and removed when never claimed.

mod common;

use std::path::PathBuf;


fn web(name: &str) -> String {
    // v3.0: the client is five slices now; asking for "app.js" means the whole
    // client as one document, which is what this helper's callers assert on.
    if name == "app.js" {
        return close_gui::server::app_js_source();
    }
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Extract "function name(...) { ... }" by brace matching (strings respected).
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

/// The fake DOM, timers and collaborators every extracted function needs.
const PREAMBLE: &str = r##"
var __renders = [];
var __carets = 0;
var __reduce = false;
var __timers = {};
var __timerId = 0;
var __builds = 0;
function setTimeout(fn, ms) { __timerId += 1; __timers[__timerId] = fn; return __timerId; }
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
ClassList.prototype.contains = function (c) {
  return String(this.el.className || "").split(/\s+/).indexOf(c) >= 0;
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
    set: function (v) { self._html = String(v); self.children = []; self._text = ""; }
  });
}
El.prototype.appendChild = function (c) { c.parentNode = this; this.children.push(c); return c; };
El.prototype.removeChild = function (c) {
  var i = this.children.indexOf(c);
  if (i >= 0) { this.children.splice(i, 1); c.parentNode = null; }
};
El.prototype.querySelector = function () { return null; };
El.prototype.querySelectorAll = function () { return []; };
El.prototype.getAttribute = function (k) {
  return Object.prototype.hasOwnProperty.call(this.attrs, k) ? this.attrs[k] : null;
};
El.prototype.setAttribute = function (k, v) { this.attrs[k] = String(v); };
El.prototype.removeAttribute = function (k) { delete this.attrs[k]; };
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
function mountStreamCaret() { __carets += 1; }
function scrollToBottom() {}
function t(key, vars) {
  if (key === "tool.preparing") return "generating arguments " + vars.size;
  if (key === "tool.runningShort") return "running";
  return key;
}
var currentAssistantBubble = null;
var messageListEl = new El("div");
messageListEl.querySelectorAll = function (sel) {
  if (sel === ".tool-card[data-prep]") {
    return messageListEl.children.filter(function (c) {
      return String(c.className).split(/\s+/).indexOf("tool-card") >= 0
        && c.getAttribute("data-prep") !== null;
    });
  }
  return [];
};
function toolCardEl(callId) {
  for (var i = 0; i < messageListEl.children.length; i++) {
    if (messageListEl.children[i].getAttribute("data-call") === String(callId)) {
      return messageListEl.children[i];
    }
  }
  return null;
}
function toolStatusLabels() { return {}; }
function groupToolCard() {}
function summarizeArgs() { return "args"; }
function ensureToolCardRuntimeShape(card) {
  return { sub: card.querySelector(".tool-sub"), out: { textContent: "" } };
}
function makeCard() {
  __builds += 1;
  var card = new El("div");
  card.className = "tool-card";
  var sub = new El("div");
  sub.className = "tool-sub running";
  var preview = new El("div");
  card.appendChild(sub);
  card.appendChild(preview);
  card.querySelector = function (sel) {
    if (sel === ".tool-sub") return sub;
    if (sel === ".tool-args-preview") return preview;
    return null;
  };
  return card;
}
function buildToolCard(spec) {
  var card = makeCard();
  if (spec && spec.id) card.setAttribute("data-call", String(spec.id));
  return card;
}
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
function streamFollowInner() {}
function streamFollowKick() {}
// Mirrors app.js streamTyperFollow (v1.0.133). The real one is exercised in
// v133_stream_follow.rs; these suites only need the seam to exist.
function streamTyperFollow(host, st) {
  if (st.kind === "reflection") streamFollowInner(host);
  streamFollowKick();
}
function streamFollowStop() {}
var F = String.fromCharCode(96, 96, 96);
"##;

const TS_FUNCS: &[&str] = &[
    "streamReducedMotion",
    "streamTickDelay",
    "streamStablePrefix",
    "streamBodyOf",
    "streamEnsureDom",
    "streamTyperState",
    "streamTyperAppend",
    "streamTyperSchedule",
    "streamTyperTick",
    "streamTyperRenderStable",
    "streamTyperBatch",
    "streamTyperDrainNow",
    "streamTyperFlush",
];

const CARD_FUNCS: &[&str] = &[
    "formatArgBytes",
    "preparingSubLabel",
    "preparingSkeletons",
    "preparingSkeletonFor",
    "updatePreparingSkeleton",
    "createPreparingSkeleton",
    "handleToolPreparing",
    "claimPreparingSkeleton",
    // v3.0.6: the claim path now decides completeness from the event, so this
    // helper is part of what the card code calls at runtime.
    "argsCompleteOf",
    "clearPreparingSkeletons",
    "renderToolCard",
    // R24: the live path no longer builds a row of its own - it remembers the
    // call's arguments and asks the ONE renderer (tool_card.js) to redraw the
    // line. These four are what that path calls, so they belong in here.
    "toolArgsText",
    "cardArgs",
    "rememberCardArgs",
    "cardArgsComplete",
];

/// Copy a numeric constant out of app.js so the tests exercise the SHIPPED
/// cadence, not a hard-coded copy that can drift from it.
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

fn harness(funcs: &[&str], body: &str) -> String {
    let src = close_gui::server::app_js_source();
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    for name in [
        "STREAM_TICK_MS",
        "STREAM_TICK_JITTER_MS",
        "STREAM_FADE_MS",
        "STREAM_MERGE_MS",
        "STREAM_FIRST_TICK_MS",
    ] {
        s.push_str(&js_number_const(&src, name));
        s.push('\n');
    }
    for name in funcs {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(body);
    s
}

// ---------------------------------------------------------------------------
// Task B: the batched typesetter
// ---------------------------------------------------------------------------

/// R: reverting appendAssistant to "render on every delta" makes two nodes and
/// a render, not one batch span and zero renders.
#[test]
fn a_tick_inserts_every_delta_since_the_last_tick_as_one_batch() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, "Hel", "assistant");
streamTyperAppend(bubble, "lo", "assistant");
var before = "0:" + __renders.length;
runNextTimer();
var tail = tailOf(bubble.body);
var span = tail.children[0];
print(before + "|" + tail.children.length + ":" + span.textContent + ":" + span.className);
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "0:0|1:Hello:stream-fade",
        "two deltas must become ONE batch span, and no markdown may be rendered for an unstable tail"
    );
}

/// R: a fixed interval (no jitter) or a cadence outside 200 +/- 40 is a
/// behaviour change the owner did not ask for.
#[test]
fn the_tick_cadence_is_200ms_with_forty_ms_of_jitter() {
    let body = r##"
var lo = 1000;
var hi = 0;
for (var i = 0; i < 200; i++) {
  var d = streamTickDelay();
  if (d < lo) lo = d;
  if (d > hi) hi = d;
}
print(lo + ":" + hi + ":" + (hi > lo));
"##;
    let out = run_js(&harness(TS_FUNCS, body));
    let (lo, hi, varies): (i64, i64, &str) = {
        let mut it = out.split(':');
        (
            it.next().unwrap().parse().unwrap(),
            it.next().unwrap().parse().unwrap(),
            it.next().unwrap().into(),
        )
    };
    assert!(lo >= 160, "a tick may never be faster than 200 - 40ms, got {lo}");
    assert!(hi <= 240, "a tick may never be slower than 200 + 40ms, got {hi}");
    assert!(
        hi - lo >= 65,
        "200 samples must spread across the jitter window (got {lo}..{hi}) — a fixed interval is not accepted"
    );
    assert_eq!(varies, "true", "the delay must be re-computed (jittered) every tick");
}

/// R: re-rendering the whole document on every tick makes render count grow.
#[test]
fn a_growing_tail_does_not_re_render_the_stable_prefix() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, "Para one.\n\n", "assistant");
runTimers(20);
var first = __renders.length;
streamTyperAppend(bubble, "tail words", "assistant");
runTimers(20);
var second = __renders.length;
print(first + ":" + second + ":" + (__renders[0] === "Para one.\n\n"));
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "1:1:true",
        "only the stable prefix may be rendered, and only when it grows"
    );
}

/// R: rendering an open fence as markdown makes the first count non-zero.
#[test]
fn an_open_code_fence_is_never_rendered_as_markdown() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, F + "js\nlet a = 1;\n", "assistant");
runTimers(20);
var open = __renders.length;
streamTyperAppend(bubble, F + "\n\n", "assistant");
runTimers(20);
print(open + ":" + __renders.length + ":" + (__renders[0] === F + "js\nlet a = 1;\n" + F + "\n\n"));
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "0:1:true",
        "a code block is rendered only once its fence closes — never while open"
    );
}

/// R: dropping the 300ms merge leaves a span in the DOM forever.
#[test]
fn a_batch_span_merges_into_a_text_node() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, "merge me", "assistant");
runNextTimer();
var tail = tailOf(bubble.body);
var span = tail.children[0];
var wasSpan = span.tagName === "SPAN";
runTimers(20);
print(wasSpan + ":" + tail.children.length + ":" + tail.children[0].tagName + ":" + tail.textContent);
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "true:1:#TEXT:merge me",
        "a batch span must become a plain text node so spans cannot pile up"
    );
}

/// R: ignoring prefers-reduced-motion still creates an animated span.
#[test]
fn reduced_motion_inserts_plain_text_without_a_span() {
    let body = r##"
__reduce = true;
var bubble = makeBubble();
streamTyperAppend(bubble, "plain", "assistant");
runTimers(20);
var tail = tailOf(bubble.body);
print(tail.children.length + ":" + tail.children[0].tagName + ":" + tail.textContent);
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "1:#TEXT:plain",
        "reduced motion must insert the batch directly, with no fade span"
    );
}

/// R: treating reasoning as normal prose loses the no-rise class.
#[test]
fn the_reasoning_block_uses_the_same_controller_without_the_rise() {
    let body = r##"
var think = new El("div");
streamTyperAppend(think, "hmm", "reflection");
runNextTimer();
var span = think.children[0];
print(span.className + ":" + span.textContent + ":" + think.textContent);
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "stream-fade ref-fade:hmm:hmm",
        "reasoning batches carry the no-rise class and still batch"
    );
}

/// R: a partial flush leaves pending text out of the final document.
#[test]
fn flush_renders_the_whole_buffer_immediately() {
    let body = r##"
var bubble = makeBubble();
streamTyperAppend(bubble, "one", "assistant");
streamTyperAppend(bubble, "two", "assistant");
streamTyperFlush(bubble, true);
print(__renders.length + ":" + (__renders[0] === "onetwo") + ":" + bubble.body.innerHTML + ":" + Object.keys(__timers).length);
"##;
    assert_eq!(
        run_js(&harness(TS_FUNCS, body)),
        "1:true:MD:onetwo:0",
        "flush must render the COMPLETE buffer (tail included) and cancel the tick"
    );
}

// ---------------------------------------------------------------------------
// Task C: skeleton cards
// ---------------------------------------------------------------------------

/// R: re-creating the card on every preparing event yields two cards.
#[test]
fn preparing_creates_one_skeleton_and_updates_its_bytes() {
    let body = r##"
handleToolPreparing({ index: 0, name: "write_file", args_bytes: 0 });
var first = messageListEl.children.length;
handleToolPreparing({ index: 0, name: "write_file", args_bytes: 12595 });
var sub = messageListEl.children[0].querySelector(".tool-sub");
print(first + ":" + messageListEl.children.length + ":" + sub.textContent + ":" + (messageListEl.children[0].getAttribute("data-prep") === "0"));
"##;
    assert_eq!(
        run_js(&harness(CARD_FUNCS, body)),
        "1:1:generating arguments 12.3 KB:true",
        "a second update of the same call must update the byte count, never add a card"
    );
}

/// R: not claiming the skeleton on tool_call_started builds a second card.
#[test]
fn started_takes_over_the_same_skeleton_in_place() {
    let body = r##"
handleToolPreparing({ index: 0, name: "write_file", args_bytes: 512 });
var skel = messageListEl.children[0];
var got = renderToolCard({ tool_call_id: "call_1", name: "write_file", args: { path: "a" } }, true);
var again = renderToolCard({ tool_call_id: "call_1", name: "write_file", args: { path: "a" } }, true);
print((got === skel) + ":" + (again === skel) + ":" + messageListEl.children.length + ":"
  + got.getAttribute("data-call") + ":" + (got.getAttribute("data-prep") === null) + ":" + __builds);
"##;
    assert_eq!(
        run_js(&harness(CARD_FUNCS, body)),
        "true:true:1:call_1:true:1",
        "the authoritative start must reuse the skeleton element, exactly once"
    );
}

/// R: a provider without deltas must fall back to building the card normally,
/// and a missing event must not throw.
#[test]
fn a_call_without_a_skeleton_still_builds_a_normal_card() {
    let body = r##"
var got = renderToolCard({ tool_call_id: "call_2", name: "run_shell", args: {} }, true);
var missing = handleToolPreparing(null);
print(messageListEl.children.length + ":" + got.getAttribute("data-call") + ":" + __builds + ":" + missing);
"##;
    assert_eq!(
        run_js(&harness(CARD_FUNCS, body)),
        "1:call_2:1:null",
        "no preparing signal must degrade to the old single-card path, not an error"
    );
}

/// R: keeping unclaimed skeletons leaves a ghost card after the turn ends.
#[test]
fn unclaimed_skeletons_are_removed_when_the_turn_ends() {
    let body = r##"
handleToolPreparing({ index: 0, name: "write_file", args_bytes: 0 });
handleToolPreparing({ index: 1, name: "run_shell", args_bytes: 10 });
renderToolCard({ tool_call_id: "c1", name: "write_file", args: {} }, true);
var removed = clearPreparingSkeletons();
print(removed + ":" + messageListEl.children.length + ":" + messageListEl.children[0].getAttribute("data-call"));
"##;
    assert_eq!(
        run_js(&harness(CARD_FUNCS, body)),
        "1:1:c1",
        "only the never-claimed skeleton may be removed; the real card survives"
    );
}

// ---------------------------------------------------------------------------
// Task A: the live operations overlay is gone
// ---------------------------------------------------------------------------

#[test]
fn the_live_operations_panel_is_gone() {
    for file in ["index.html", "app.js", "style.css"] {
        let src = web(file);
        for needle in ["ops-panel", "opsStart", "opsStream", "opsFinish", "ops-body"] {
            assert!(
                !src.contains(needle),
                "{file} still references {needle} — the overlay was only half removed"
            );
        }
    }
    let app = close_gui::server::app_js_source();
    assert!(!app.contains(".ops-"), "app.js still has ops class names");
    assert!(!app.contains("\"ops."), "app.js still has ops i18n keys");
}
