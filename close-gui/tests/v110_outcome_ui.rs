//! v1.1.0 (I) — the three turn-UX events must be readable, escapable and quiet.
//!
//! The backend now says three things the transcript never knew how to draw:
//!   * context_pressure  the window is filling (a strip above the composer,
//!                       never a line inside the conversation);
//!   * context_compacted what a compaction kept/summarized/dropped (one centred
//!                       system row, merged when compactions are adjacent);
//!   * turn_outcome      how the turn ended + the evidence (a badge under the
//!                       last assistant message, folded by default except for
//!                       needs_input / blocked).
//!
//! These tests execute the SHIPPED functions in boa_engine against a small
//! DOM shim, so they pin behaviour rather than source text:
//!   * one strip per kind per turn, dismissible, and silent once dismissed;
//!   * compacted counts merge and the fold reveals what was kept;
//!   * needs_input unfolds itself, done does not, a failed command is marked;
//!   * every string goes through textContent, so <script> stays text;
//!   * a malformed event inserts nothing and never throws.
//!
//! Two source-level tests guard the wiring and the colour discipline: the
//! stylesheet may only reuse existing tokens and may not add a theme branch.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one top-level `function name(...) { ... }` out of app.js, honouring
/// quotes and escapes so a brace inside a string cannot end it early.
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

/// The source region of one function, for the no-markup / no-storage checks.
fn fn_body(src: &str, name: &str) -> String {
    js_function(src, name)
}



/// A DOM small enough to read and strict enough to be honest: every node keeps
/// its own text, `textContent` escapes on serialisation, `innerHTML` stores raw
/// markup so a renderer that switched to it fails the XSS test, and every
/// element ever created is recorded so a `<script>` node cannot hide.
const PREAMBLE: &str = r##"
var __createdTags = [];
var fails = [];
function chk(cond, msg) { if (!cond) fails.push(String(msg)); }
function verdict() { print(fails.length ? ("FAIL: " + fails.join(" | ")) : "PASS"); }

function El(tag) {
  this.tagName = String(tag || "div").toLowerCase();
  this.className = "";
  this.dataset = {};
  this.attributes = {};
  this.childNodes = [];
  this.parentNode = null;
  this._text = "";
  this.__raw = null;
  this._listeners = {};
  var self = this;
  this.classList = {
    add: function () { for (var i = 0; i < arguments.length; i++) self._addClass(arguments[i]); },
    remove: function () { for (var i = 0; i < arguments.length; i++) self._delClass(arguments[i]); },
    contains: function (c) { return self._classes().indexOf(c) >= 0; },
    toggle: function (c, force) {
      var has = self._classes().indexOf(c) >= 0;
      var want = force === undefined ? !has : !!force;
      if (want) self._addClass(c); else self._delClass(c);
      return want;
    }
  };
}
El.prototype._classes = function () {
  return this.className ? this.className.split(/\s+/).filter(function (s) { return s.length > 0; }) : [];
};
El.prototype._addClass = function (c) {
  if (!c) return;
  var l = this._classes();
  if (l.indexOf(c) < 0) { l.push(c); this.className = l.join(" "); }
};
El.prototype._delClass = function (c) {
  this.className = this._classes().filter(function (s) { return s !== c; }).join(" ");
};
Object.defineProperty(El.prototype, "firstChild", {
  get: function () { return this.childNodes.length ? this.childNodes[0] : null; }
});
Object.defineProperty(El.prototype, "textContent", {
  get: function () {
    if (this.childNodes.length === 0) return this._text;
    var s = this._text;
    for (var i = 0; i < this.childNodes.length; i++) s += this.childNodes[i].textContent;
    return s;
  },
  set: function (v) {
    this.childNodes = [];
    this.__raw = null;
    this._text = v == null ? "" : String(v);
  }
});
Object.defineProperty(El.prototype, "innerHTML", {
  get: function () { return this.__raw != null ? this.__raw : htmlOf(this); },
  set: function (v) {
    this.childNodes = [];
    this._text = "";
    this.__raw = String(v);
  }
});
El.prototype.appendChild = function (n) {
  if (n.parentNode) n.parentNode.removeChild(n);
  n.parentNode = this;
  this.childNodes.push(n);
  return n;
};
El.prototype.insertBefore = function (n, ref) {
  if (n.parentNode) n.parentNode.removeChild(n);
  var at = this.childNodes.indexOf(ref);
  if (at < 0) at = this.childNodes.length;
  n.parentNode = this;
  this.childNodes.splice(at, 0, n);
  return n;
};
El.prototype.removeChild = function (n) {
  var at = this.childNodes.indexOf(n);
  if (at >= 0) { this.childNodes.splice(at, 1); n.parentNode = null; }
  return n;
};
El.prototype.setAttribute = function (k, v) { this.attributes[k] = String(v); };
El.prototype.getAttribute = function (k) {
  return this.attributes[k] === undefined ? null : this.attributes[k];
};
El.prototype.removeAttribute = function (k) { delete this.attributes[k]; };
El.prototype.addEventListener = function (ev, fn) {
  (this._listeners[ev] = this._listeners[ev] || []).push(fn);
};
El.prototype.click = function () {
  var l = this._listeners.click || [];
  for (var i = 0; i < l.length; i++) l[i]();
};

function matchSimple(node, part) {
  var m = String(part).match(/^([a-zA-Z]+)?((?:\.[A-Za-z0-9_-]+)*)$/);
  if (!m) return false;
  if (!m[1] && !m[2]) return false;
  if (m[1] && node.tagName !== m[1].toLowerCase()) return false;
  var classes = m[2] ? m[2].split(".").filter(function (s) { return s.length > 0; }) : [];
  for (var i = 0; i < classes.length; i++) {
    if (!node.classList.contains(classes[i])) return false;
  }
  return true;
}
function matchesSel(node, parts) {
  var i = parts.length - 1;
  if (!matchSimple(node, parts[i])) return false;
  i -= 1;
  var p = node.parentNode;
  while (i >= 0 && p) {
    if (matchSimple(p, parts[i])) i -= 1;
    p = p.parentNode;
  }
  return i < 0;
}
function queryAll(root, sel) {
  var parts = String(sel).trim().split(/\s+/);
  var out = [];
  (function walk(n) {
    for (var i = 0; i < n.childNodes.length; i++) {
      var c = n.childNodes[i];
      if (matchesSel(c, parts)) out.push(c);
      walk(c);
    }
  })(root);
  return out;
}
El.prototype.querySelector = function (sel) { return queryAll(this, sel)[0] || null; };
El.prototype.querySelectorAll = function (sel) { return queryAll(this, sel); };

function escHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}
function htmlOf(node) {
  if (!node || node.tagName == null) return "";
  var attrs = ' class="' + escHtml(node.className) + '"';
  if (node.__raw != null) {
    return "<" + node.tagName + attrs + ">" + node.__raw + "</" + node.tagName + ">";
  }
  var inner = "";
  if (node.childNodes.length) {
    for (var i = 0; i < node.childNodes.length; i++) inner += htmlOf(node.childNodes[i]);
  } else {
    inner = escHtml(node._text);
  }
  return "<" + node.tagName + attrs + ">" + inner + "</" + node.tagName + ">";
}

var document = {
  createElement: function (tag) {
    __createdTags.push(String(tag).toLowerCase());
    var e = new El(tag);
    e.ownerDocument = document;
    return e;
  }
};
"##;

/// The stage the renderers expect: #message-list inside a parent, and #composer
/// as a sibling, so the pressure strip can be inserted ABOVE the input row.
const STAGE_SHIM: &str = r##"
var stage = document.createElement("div");
stage.className = "stage";
var messageListEl = document.createElement("div");
messageListEl.className = "message-list";
stage.appendChild(messageListEl);
var composerEl = document.createElement("div");
composerEl.className = "composer";
stage.appendChild(composerEl);

function addAssistant(text) {
  var msg = document.createElement("div");
  msg.className = "msg assistant";
  var bubble = document.createElement("div");
  bubble.className = "bubble assistant";
  var body = document.createElement("div");
  body.className = "md-body";
  body.textContent = text || "";
  bubble.appendChild(body);
  msg.appendChild(bubble);
  messageListEl.appendChild(msg);
  return msg;
}
function doneEvent(extra) {
  var evt = { type: "turn_outcome", terminal: "done", downgrade_reason: null,
              evidence: { files: [], commands: [], notes: [] } };
  for (var k in (extra || {})) evt[k] = extra[k];
  return evt;
}
"##;

const FUNCS: &[&str] = &[
    "ctxPressureNum",
    "ctxPressurePercent",
    "ctxPressureText",
    "ensureCtxPressureEl",
    "ctxPressureHide",
    "ctxPressureResetTurn",
    "renderContextPressure",
    "ctxCompactCount",
    // v3.0 R11-B3: the row says how much a round reclaimed.
    "ctxCompactTokens",
    "paintCtxCompacted",
    "renderContextCompacted",
    "outcomeSpec",
    "turnOutcomeOpen",
    "paintOutcomeEvidence",
    "turnOutcomeHost",
    "renderTurnOutcome",
    "handleTurnUxEvent",
];

fn js_var(src: &str, name: &str) -> String {
    let needle = format!("var {name} = ");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found in app.js"));
    let end = src[start..].find(';').map(|i| start + i).expect("semicolon");
    src[start..=end].to_string()
}

fn run_js(script: &str) -> String {
    common::eval(script)
}

fn harness(body: &str) -> String {
    let src = close_gui::server::app_js_source();
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    // The renderers own two module-level bits of state; load the real ones.
    s.push_str(&js_var(&src, "ctxPressureEl"));
    s.push('\n');
    s.push_str(&js_var(&src, "ctxPressureSeen"));
    s.push('\n');
    for name in FUNCS {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(STAGE_SHIM);
    s.push_str(body);
    s
}

fn assert_pass(body: &str) {
    let out = run_js(&harness(body));
    assert_eq!(out, "PASS", "{out}");
}

/// A warn hint is ONE strip above the input row, and a second warn in the same
/// turn refreshes it instead of stacking another line.
#[test]
fn a_pressure_warning_is_one_strip_above_the_composer() {
    let body = r##"
var first = renderContextPressure({ type: "context_pressure", pressure: "warn", used: 12000, window: 32000 });
var second = renderContextPressure({ type: "context_pressure", pressure: "warn", used: 12500, window: 32000 });
var boxes = stage.querySelectorAll(".ctx-pressure");
chk(boxes.length === 1, "two warns must paint one strip, got " + boxes.length);
chk(first === second, "the second warn must reuse the strip, not add one");
chk(first.parentNode === stage, "the strip lives outside the message flow");
chk(stage.childNodes.indexOf(first) < stage.childNodes.indexOf(composerEl),
    "the strip sits above the composer, not below it");
chk(boxes[0].querySelector(".ctx-pressure-text").textContent ===
    "Context 12,500 / 32,000 (39%)",
    "warn wording: " + boxes[0].querySelector(".ctx-pressure-text").textContent);
chk(!boxes[0].querySelector(".ctx-pressure-close").classList.contains("hidden"),
    "a warn hint is dismissible");
chk(boxes[0].getAttribute("data-pressure") === "warn", "the kind is on the node");

var third = renderContextPressure({ type: "context_pressure", pressure: "compact" });
chk(stage.querySelectorAll(".ctx-pressure").length === 1, "compact reuses the same strip");
chk(third.querySelector(".ctx-pressure-text").textContent === "Compacting context\u{2026}",
    "compact wording: " + third.querySelector(".ctx-pressure-text").textContent);
chk(third.querySelector(".ctx-pressure-close").classList.contains("hidden"),
    "compacting is progress, not a dismissal prompt");

renderContextPressure({ type: "context_pressure", pressure: "reset" });
chk(stage.querySelectorAll(".ctx-pressure")[0].querySelector(".ctx-pressure-text").textContent
    === "Switched to a new context window", "reset wording");

chk(stage.querySelectorAll(".msg").length === 0, "a pressure hint must never enter the message flow");
verdict();
"##;
    assert_pass(body);
}

/// Dismissed means dismissed for the turn — but the next turn may warn again.
#[test]
fn a_dismissed_hint_stays_dismissed_until_the_turn_ends() {
    let body = r##"
renderContextPressure({ type: "context_pressure", pressure: "warn", used: 1, window: 2 });
var box = stage.querySelector(".ctx-pressure");
box.querySelector(".ctx-pressure-close").click();
chk(stage.querySelectorAll(".ctx-pressure").length === 0, "close must remove the strip");
renderContextPressure({ type: "context_pressure", pressure: "warn", used: 1, window: 2 });
chk(stage.querySelectorAll(".ctx-pressure").length === 0,
    "a dismissed warn must not come back inside the same turn");

addAssistant("\u{5b8c}\u{6210}");
renderTurnOutcome(doneEvent({}));
renderContextPressure({ type: "context_pressure", pressure: "warn", used: 1, window: 2 });
chk(stage.querySelectorAll(".ctx-pressure").length === 1,
    "the next turn gets its own hint");
verdict();
"##;
    assert_pass(body);
}

/// Adjacent compactions are one row with added counts, and the fold says what
/// was kept -- three separate "Compacted 4 messages" lines would say less.
#[test]
fn adjacent_compactions_merge_into_one_system_row() {
    let body = r##"
renderContextCompacted({ type: "context_compacted", kept: 8, summarized: 12, dropped: 3, reason: "auto" });
renderContextCompacted({ type: "context_compacted", kept: 2, summarized: 3, dropped: 1, reason: "auto" });
var rows = stage.querySelectorAll(".ctx-compacted");
chk(rows.length === 1, "adjacent rows must merge, got " + rows.length);
var line = rows[0].querySelector(".ctx-compacted-line");
chk(line.textContent === "Compacted 15 messages (kept 10, dropped 4)",
    "merged wording: " + line.textContent);
chk(rows[0].dataset.kept === "10", "the merged kept count is stored");
chk(rows[0].dataset.dropped === "4", "the merged dropped count is stored");

var more = rows[0].querySelector(".ctx-compacted-more");
chk(more.classList.contains("hidden"), "the detail starts folded");
chk(line.getAttribute("aria-expanded") === "false", "folded is announced");
line.click();
chk(!more.classList.contains("hidden"), "click reveals what was kept");
chk(line.getAttribute("aria-expanded") === "true", "expanded is announced");
chk(more.querySelectorAll(".ctx-compacted-row").length === 4,
    "kept / summarized / dropped / reason");
chk(more.textContent.indexOf("Kept") >= 0 && more.textContent.indexOf("10 kept") >= 0,
    "kept detail: " + more.textContent);

addAssistant("\u{7ee7}\u{7eed}");
renderContextCompacted({ type: "context_compacted", kept: 1, summarized: 2, dropped: 0, reason: "manual" });
chk(stage.querySelectorAll(".ctx-compacted").length === 2,
    "a compaction after another message is not adjacent and keeps its own row");

var bad = renderContextCompacted({ type: "context_compacted", kept: 0, summarized: 0, dropped: 0 });
chk(bad === null, "an empty compaction reports nothing");
chk(stage.querySelectorAll(".ctx-compacted").length === 2, "and inserts nothing");
verdict();
"##;
    assert_pass(body);
}

/// v3.0 R11-B3: a turn may compact more than once, so the row has to say
/// WHICH round it was and how much it reclaimed. The message counts alone said
/// "something was folded" without saying when or how big.
#[test]
fn a_compaction_row_says_which_step_and_how_much_it_reclaimed() {
    let body = r##"
renderContextCompacted({ type: "context_compacted", step: 42, tokens_before: 24000, tokens_after: 9000, kept: 8, summarized: 12, dropped: 3, reason: "auto" });
var row = stage.querySelectorAll(".ctx-compacted")[0];
var line = row.querySelector(".ctx-compacted-line");
chk(line.textContent === "Step 42 \u{b7} Compacted 15k tokens, kept 8, dropped 3",
    "line: " + line.textContent);
chk(row.dataset.reclaimed === "15000", "reclaimed stored: " + row.dataset.reclaimed);
chk(row.dataset.step === "42", "step stored: " + row.dataset.step);
var more = row.querySelector(".ctx-compacted-more");
line.click();
chk(more.textContent.indexOf("Step 42") >= 0, "which step: " + more.textContent);
chk(more.textContent.indexOf("Reclaimed") >= 0, "how much: " + more.textContent);
chk(more.textContent.indexOf("15k tokens") >= 0, "how much: " + more.textContent);
chk(more.textContent.indexOf("9k tokens") >= 0, "what survived: " + more.textContent);

// A second round merges into the same row: the total reclaimed grows, and the
// row keeps the LAST step it reached.
renderContextCompacted({ type: "context_compacted", step: 88, tokens_before: 20000, tokens_after: 6000, kept: 4, summarized: 6, dropped: 1, reason: "auto" });
chk(stage.querySelectorAll(".ctx-compacted").length === 1, "adjacent rounds share one row");
chk(row.dataset.step === "88", "the row keeps the latest step: " + row.dataset.step);
chk(row.dataset.reclaimed === "29000", "reclaim totals add up: " + row.dataset.reclaimed);
verdict();
"##;
    assert_pass(body);
}

/// done: green check, folded, evidence one click away.
#[test]
fn a_done_outcome_hangs_under_the_last_assistant_message_and_folds() {
    let body = r##"
var msg = addAssistant("\u{5168}\u{90e8}\u{901a}\u{8fc7}\u{3002}");
var card = renderTurnOutcome(doneEvent({
  evidence: {
    files: [{ path: "close-gui/web/app.js", added: 3, removed: 1 }],
    commands: [{ command: "cargo test", exit_code: 0, skipped: false }],
    notes: ["\u{4e00}\u{5207}\u{6b63}\u{5e38}"]
  }
}));
chk(!!card, "done must render a badge");
chk(card.parentNode === msg, "the badge hangs under the last assistant message");
chk(card.querySelector(".turn-outcome-label").textContent === "Done",
    "label: " + card.querySelector(".turn-outcome-label").textContent);
chk(card.querySelector(".turn-outcome-mark").textContent === "✓", "the green check glyph");
chk(card.className.indexOf("tone-ok") >= 0, "done is the ok tone");
chk(card.querySelector(".turn-outcome-head").getAttribute("aria-expanded") === "false",
    "done is folded by default");
chk(card.querySelector(".turn-outcome-body").classList.contains("hidden"),
    "the evidence must not take up space until asked");
chk(card.querySelector(".turn-outcome-path").textContent === "close-gui/web/app.js", "file path");
chk(card.querySelector(".turn-outcome-cmd").textContent === "cargo test", "command text");
chk(card.querySelector(".turn-outcome-exit").textContent === "exit 0", "exit code is shown");
chk(card.querySelectorAll(".is-fail").length === 0, "a clean command is not marked failed");
chk(card.querySelector(".turn-outcome-note").textContent === "\u{4e00}\u{5207}\u{6b63}\u{5e38}", "note text");

card.querySelector(".turn-outcome-head").click();
chk(!card.querySelector(".turn-outcome-body").classList.contains("hidden"),
    "the badge folds and unfolds on click");
chk(card.querySelector(".turn-outcome-head").getAttribute("aria-expanded") === "true", "aria follows");

renderTurnOutcome(doneEvent({}));
chk(msg.querySelectorAll(".turn-outcome").length === 1, "a repeated outcome replaces the badge");
verdict();
"##;
    assert_pass(body);
}

/// needs_input: amber, open, reason visible without a click.
#[test]
fn needs_input_opens_itself_and_shows_the_reason() {
    let body = r##"
addAssistant("\u{8981}\u{53d1}\u{5e03}\u{5417}\u{ff1f}");
var card = renderTurnOutcome(doneEvent({
  terminal: "needs_input",
  downgrade_reason: "\u{9700}\u{8981}\u{786e}\u{8ba4}\u{662f}\u{5426}\u{63a8}\u{9001}\u{5230}\u{8fdc}\u{7aef}",
  evidence: { files: [], commands: [], notes: [] }
}));
chk(!!card, "needs_input must render");
chk(card.querySelector(".turn-outcome-label").textContent === "Needs your confirmation",
    "label: " + card.querySelector(".turn-outcome-label").textContent);
chk(card.className.indexOf("tone-warn") >= 0, "needs_input is the warn tone");
chk(card.querySelector(".turn-outcome-head").getAttribute("aria-expanded") === "true",
    "needs_input is expanded by default");
chk(!card.querySelector(".turn-outcome-body").classList.contains("hidden"),
    "the reason must be readable without a click");
chk(card.querySelector(".turn-outcome-reason").textContent === "\u{9700}\u{8981}\u{786e}\u{8ba4}\u{662f}\u{5426}\u{63a8}\u{9001}\u{5230}\u{8fdc}\u{7aef}",
    "downgrade_reason: " + card.querySelector(".turn-outcome-reason").textContent);
verdict();
"##;
    assert_pass(body);
}

/// blocked: red, open, and notes are labelled as the stop point.
#[test]
fn a_blocked_outcome_opens_itself_and_shows_the_stop_point() {
    let body = r##"
addAssistant("\u{505c}\u{5728}\u{8fd9}\u{91cc}\u{3002}");
var card = renderTurnOutcome(doneEvent({
  terminal: "blocked",
  evidence: { files: [], commands: [], notes: ["\u{627e}\u{4e0d}\u{5230} <\u{5165}\u{53e3}> \u{6587}\u{4ef6}"] }
}));
chk(card.querySelector(".turn-outcome-label").textContent === "Blocked",
    "label: " + card.querySelector(".turn-outcome-label").textContent);
chk(card.className.indexOf("tone-err") >= 0, "blocked is the error tone");
chk(!card.querySelector(".turn-outcome-body").classList.contains("hidden"),
    "blocked is expanded by default");
chk(card.querySelector(".turn-outcome-sec-title").textContent === "Stop point",
    "the notes section is the stop point: " +
    card.querySelector(".turn-outcome-sec-title").textContent);
chk(card.querySelector(".turn-outcome-note").textContent === "\u{627e}\u{4e0d}\u{5230} <\u{5165}\u{53e3}> \u{6587}\u{4ef6}",
    "note text is intact: " + card.querySelector(".turn-outcome-note").textContent);
verdict();
"##;
    assert_pass(body);
}

/// cancelled: quiet, folded, and it never pretends to be a success.
#[test]
fn a_cancelled_outcome_is_quiet_and_folded() {
    let body = r##"
addAssistant("\u{505c}\u{4e0b}\u{4e86}\u{3002}");
var card = renderTurnOutcome(doneEvent({ terminal: "cancelled" }));
chk(card.querySelector(".turn-outcome-label").textContent === "Cancelled",
    "label: " + card.querySelector(".turn-outcome-label").textContent);
chk(card.className.indexOf("tone-muted") >= 0, "cancelled is the grey tone");
chk(card.querySelector(".turn-outcome-head").getAttribute("aria-expanded") === "false",
    "cancelled is folded by default");
verdict();
"##;
    assert_pass(body);
}

/// A non-zero exit is the one thing that colours a row: exit 2 is a failure,
/// exit 0 is not.
#[test]
fn a_failed_command_is_marked_and_a_clean_one_is_not() {
    let body = r##"
addAssistant("\u{8dd1}\u{5b8c}\u{4e86}\u{3002}");
var card = renderTurnOutcome(doneEvent({
  evidence: {
    files: [],
    commands: [
      { command: "cargo test", exit_code: 2, skipped: false },
      { command: "cargo fmt --check", exit_code: 0, skipped: false }
    ],
    notes: []
  }
}));
var rows = card.querySelectorAll(".turn-outcome-row");
chk(rows.length === 2, "two command rows, got " + rows.length);
chk(rows[0].classList.contains("is-fail"), "exit 2 must be marked failed");
chk(rows[0].querySelector(".turn-outcome-exit").classList.contains("turn-outcome-exit-fail"),
    "the failed exit code carries the fail class");
chk(rows[0].querySelector(".turn-outcome-exit").textContent === "exit 2",
    "exit code text: " + rows[0].querySelector(".turn-outcome-exit").textContent);
chk(!rows[1].classList.contains("is-fail"), "exit 0 must not be marked failed");
chk(!rows[1].querySelector(".turn-outcome-exit").classList.contains("turn-outcome-exit-fail"),
    "the clean exit code is not red");
verdict();
"##;
    assert_pass(body);
}

/// Every string is model output: `<script>` must stay text and must not become
/// a node. This is the test the un-escaped build fails.
#[test]
fn evidence_text_is_escaped_and_no_script_node_is_ever_created() {
    let body = r##"
addAssistant("\u{770b}\u{8bc1}\u{636e}\u{3002}");
var evil = "<script>alert(1)</script>";
var card = renderTurnOutcome(doneEvent({
  terminal: "blocked",
  evidence: {
    files: [{ path: "<img src=x onerror=alert(2)>", added: 1, removed: 0 }],
    commands: [{ command: "echo <b>&</b>", exit_code: 1, skipped: false }],
    notes: [evil]
  }
}));
chk(__createdTags.indexOf("script") < 0,
    "no script element may be created: " + __createdTags.join(","));
chk(stage.querySelectorAll("script").length === 0, "no script node in the flow");
var html = card.innerHTML;
chk(html.indexOf("&lt;script&gt;") >= 0, "the note serialises as escaped text: " + html);
chk(html.indexOf("<script>") < 0, "the note must never become a node: " + html);
chk(html.indexOf("onerror=alert(2)") > 0 && html.indexOf("<img") < 0,
    "the path is text, not an image element: " + html);
chk(card.querySelector(".turn-outcome-note").textContent === evil, "the text itself is intact");
chk(card.querySelector(".turn-outcome-cmd").textContent === "echo <b>&</b>",
    "the command keeps its text");
verdict();
"##;
    assert_pass(body);
}

/// Malformed payloads are dropped: no node, no throw. The SSE switch carries
/// the whole transcript, so one bad event may not stop the stream.
#[test]
fn malformed_events_insert_nothing_and_never_throw() {
    let body = r##"
var before = stage.childNodes.length;
chk(handleTurnUxEvent(null) === false, "null is not an event");
chk(handleTurnUxEvent(undefined) === false, "undefined is not an event");
chk(handleTurnUxEvent("turn_outcome") === false, "a string is not an event");
chk(handleTurnUxEvent({ type: "no_such_type" }) === false, "an unknown type is not ours");

handleTurnUxEvent({ type: "turn_outcome" });
handleTurnUxEvent({ type: "turn_outcome", evidence: {} });
handleTurnUxEvent({ type: "turn_outcome", terminal: "exploded", evidence: {} });
handleTurnUxEvent({ type: "turn_outcome", terminal: "done" });
handleTurnUxEvent({ type: "turn_outcome", terminal: "done", evidence: "nope" });
handleTurnUxEvent({ type: "turn_outcome", terminal: "done", evidence: [1, 2] });
handleTurnUxEvent({ type: "turn_outcome", terminal: "done", evidence: null });
handleTurnUxEvent({ type: "context_pressure" });
handleTurnUxEvent({ type: "context_pressure", pressure: "panic", used: 1, window: 2 });
handleTurnUxEvent({ type: "context_compacted", kept: "x", summarized: null, dropped: undefined });

chk(stage.childNodes.length === before, "nothing may be inserted, got " +
    (stage.childNodes.length - before) + " node(s)");
chk(stage.querySelectorAll(".turn-outcome").length === 0, "no badge");
chk(stage.querySelectorAll(".ctx-compacted").length === 0, "no compaction row");
chk(stage.querySelectorAll(".ctx-pressure").length === 0, "no strip");
verdict();
"##;
    assert_pass(body);
}

/// A single wrong-typed FIELD is ignored, not fatal: the part we can read still
/// renders, the part we cannot is left out.
#[test]
fn a_wrong_typed_field_is_ignored_not_fatal() {
    let body = r##"
renderContextPressure({ type: "context_pressure", pressure: "warn", used: "lots", window: null });
chk(stage.querySelectorAll(".ctx-pressure")[0].querySelector(".ctx-pressure-text").textContent
    === "Context is near its limit", "an unreadable pair falls back to words, not NaN%");

addAssistant("\u{7ed3}\u{675f}\u{3002}");
var card = renderTurnOutcome(doneEvent({
  evidence: { files: "close-gui/web/app.js", commands: {}, notes: [42, "\u{4fdd}\u{7559}\u{7684}\u{4e00}\u{6761}"] }
}));
chk(!!card, "a readable terminal still renders");
chk(card.querySelectorAll(".turn-outcome-sec").length === 1, "only the notes section survives");
chk(card.querySelector(".turn-outcome-note").textContent === "\u{4fdd}\u{7559}\u{7684}\u{4e00}\u{6761}",
    "the non-string note is skipped, not printed");

var card2 = renderTurnOutcome(doneEvent({ downgrade_reason: { why: "x" } }));
chk(!!card2, "a non-string downgrade_reason is ignored");
chk(card2.querySelectorAll(".turn-outcome-reason").length === 0, "and renders no reason line");
verdict();
"##;
    assert_pass(body);
}

/// Wiring: the SSE switch must route the three names into the one entry point.
#[test]
fn the_sse_switch_routes_the_three_turn_ux_events() {
    let src = close_gui::server::app_js_source();
    let at = src
        .find("function handleAgentEvent(")
        .expect("handleAgentEvent is missing");
    let end = src[at..]
        .find("\n// --- state init ---")
        .map(|i| at + i)
        .unwrap_or(src.len());
    let body = &src[at..end];
    let call = body
        .find("handleTurnUxEvent(event);")
        .expect("handleAgentEvent must call handleTurnUxEvent(event)");
    for ty in ["context_pressure", "context_compacted", "turn_outcome"] {
        let needle = format!("case \"{ty}\":");
        let pos = body
            .find(&needle)
            .unwrap_or_else(|| panic!("{ty} is not dispatched by handleAgentEvent"));
        assert!(pos < call, "{ty} must be handled by the same case block: {body}");
    }
    assert!(
        src.contains("function handleTurnUxEvent("),
        "the entry point was removed"
    );
}

/// The renderers write text, never markup; the badge state lives in the DOM.
#[test]
fn the_renderers_write_text_never_markup() {
    let src = close_gui::server::app_js_source();
    // The ones that write strings must do it through textContent; the two
    // orchestrators may delegate, but none of them may touch markup storage.
    for name in [
        "renderContextPressure",
        "renderTurnOutcome",
        "paintOutcomeEvidence",
        "paintCtxCompacted",
    ] {
        let body = fn_body(&src, name);
        assert!(
            body.contains("textContent"),
            "{name} must write through textContent: {body}"
        );
    }
    for name in [
        "renderContextPressure",
        "renderContextCompacted",
        "renderTurnOutcome",
        "paintOutcomeEvidence",
        "paintCtxCompacted",
    ] {
        let body = fn_body(&src, name);
        assert!(
            !body.contains("innerHTML"),
            "{name} must never assign markup: {body}"
        );
        assert!(
            !body.contains("insertAdjacentHTML"),
            "{name} must never assign markup: {body}"
        );
        assert!(
            !body.contains("localStorage"),
            "{name} must keep its state in the DOM: {body}"
        );
    }
}

/// Colour discipline: the new block may only reuse existing tokens, and it may
/// not add a theme branch.
#[test]
fn the_new_style_block_reuses_tokens_only() {
    let css = web("style.css");
    let start = css
        .find("v1.1.0 (I): turn UX")
        .expect("the v1.1.0 (I) style block is missing");
    let tail = &css[start..];
    let end = tail
        .find("end v1.1.0 (I) turn UX")
        .expect("the v1.1.0 (I) style block is not closed");
    let block = &tail[..end];
    // No literal colour at all: not a hex, not a functional notation.
    assert!(
        !block.contains('#'),
        "no new colour literal may appear in the turn-UX block: {block}"
    );
    for bad in ["rgb(", "rgba(", "hsl(", "hsla("] {
        assert!(
            !block.contains(bad),
            "no new colour literal ({bad}) may appear in the turn-UX block: {block}"
        );
    }
    assert!(
        !block.contains("data-theme"),
        "the turn-UX block must not introduce a theme selector: {block}"
    );
    assert!(
        !block.contains("prefers-color-scheme"),
        "the turn-UX block must not add an appearance branch: {block}"
    );
    // And the tokens it needs are the ones the palette already ships.
    for token in [
        "var(--ok)",
        "var(--err)",
        "var(--warn)",
        "var(--ghost)",
        "var(--paper)",
        "var(--tint)",
        "var(--rule)",
        "var(--mono)",
    ] {
        assert!(block.contains(token), "the block should use {token}: {block}");
    }
}
