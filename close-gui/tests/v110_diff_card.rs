//! v1.1.0 (P0-2b) — an apply_patch tool call must be reviewable as a diff.
//!
//! The generic tool card only knew how to print argument JSON, so a patch call
//! showed a tool name and a wall of escaped text: which files changed, and by
//! how many lines, was invisible. `renderPatchDiff` decorates the SAME card
//! (head, .tool-detail, .tool-toggle, data-call) instead of introducing a
//! second card type.
//!
//! These tests execute the shipped functions in boa_engine against a small
//! DOM shim, so they pin behaviour rather than source text:
//!   * one block per file, with per-file +/− counts;
//!   * `+++ b/file` / `--- a/file` headers never count as changed lines;
//!   * patch text is written through textContent, so <script> stays text;
//!   * empty / unparseable patches report Unparseable instead of throwing;
//!   * more than 40 lines folds behind Show all.
//!
//! Two source-level tests guard the wiring and the colour discipline: the
//! stylesheet may only reuse existing tokens and may not add a theme branch.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn css() -> String {
    web("style.css")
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

/// A DOM small enough to read and strict enough to be honest: every node keeps
/// its own text, `textContent` escapes on serialisation, and `innerHTML`
/// stores raw markup so a renderer that switched to it fails the XSS test.
const PREAMBLE: &str = r##"
var __createdTags = [];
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
  if (node.dataset && node.dataset.patch) attrs += ' data-patch="' + escHtml(node.dataset.patch) + '"';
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

/// The card the real builder produces for a patch call: head + tool-main +
/// .tool-args-preview + .tool-detail (args pre, out pre) + .tool-toggle.
const CARD_SHIM: &str = r##"
function makeCard(name, argsText) {
  var card = document.createElement("div");
  card.className = "tool-card";
  card.dataset.tool = name;
  var head = document.createElement("div");
  head.className = "tool-head";
  var main = document.createElement("div");
  main.className = "tool-main";
  var nameEl = document.createElement("div");
  nameEl.className = "tool-name";
  nameEl.textContent = name;
  var preview = document.createElement("div");
  preview.className = "tool-args-preview";
  preview.textContent = argsText || "";
  main.appendChild(nameEl);
  main.appendChild(preview);
  var sub = document.createElement("div");
  sub.className = "tool-sub";
  sub.textContent = "ok";
  var toggle = document.createElement("button");
  toggle.className = "tool-toggle";
  head.appendChild(main);
  head.appendChild(sub);
  head.appendChild(toggle);
  var detail = document.createElement("div");
  detail.className = "tool-detail";
  var argsPre = document.createElement("pre");
  argsPre.className = "tool-args";
  argsPre.textContent = argsText || "";
  var out = document.createElement("pre");
  out.className = "tool-out";
  out.textContent = "result";
  detail.appendChild(argsPre);
  detail.appendChild(out);
  card.appendChild(head);
  card.appendChild(detail);
  return card;
}
function blockAt(card, i) {
  return card.querySelectorAll(".tool-diff-file")[i];
}
"##;

const FUNCS: &[&str] = &[
    "diffLooksLikePatch",
    "diffPatchInput",
    "diffSplitLines",
    "diffCleanPath",
    "diffParsePatch",
    "renderPatchDiff",
];

fn harness(body: &str) -> String {
    let src = close_gui::server::app_js_source();
    let mut s = String::from(PREAMBLE);
    s.push('\n');
    s.push_str(&js_var(&src, "DIFF_PATCH_KEYS"));
    s.push('\n');
    s.push_str(&js_var(&src, "DIFF_PREVIEW_LINES"));
    s.push('\n');
    // v3.0.5 (B-13): the header vocabulary is shared by the detector and the
    // splitter, so the harness needs the three declarations too.
    for name in ["DIFF_FILE_HEADER", "DIFF_MOVE_HEADER", "DIFF_MARKER"] {
        s.push_str(&js_var(&src, name));
        s.push('\n');
    }
    for name in FUNCS {
        s.push_str(&js_function(&src, name));
        s.push('\n');
    }
    s.push_str(CARD_SHIM);
    s.push_str(body);
    s
}

/// One block per file, and the counts come from the body lines only.
#[test]
fn two_files_render_two_blocks_with_exact_counts() {
    let body = r##"
var PATCH = [
"diff --git a/src/one.rs b/src/one.rs",
"index 1111111..2222222 100644",
"--- a/src/one.rs",
"+++ b/src/one.rs",
"@@ -1,3 +1,4 @@",
" fn one() {",
"-    old();",
"+    new();",
"+    more();",
" }",
"diff --git a/src/two.rs b/src/two.rs",
"--- a/src/two.rs",
"+++ b/src/two.rs",
"@@ -1,2 +1,2 @@",
" keep();",
"-gone();",
"+kept();"
].join("\n");
var args = JSON.stringify({ patch: PATCH });
var card = makeCard("apply_patch", args);
var drew = renderPatchDiff(card, { name: "apply_patch", args: args });
var blocks = card.querySelectorAll(".tool-diff-file");
var files = [];
for (var i = 0; i < blocks.length; i++) {
  files.push({
    path: blocks[i].querySelector(".tool-diff-path").textContent,
    add: blocks[i].querySelector(".tool-diff-stat .diff-add-n").textContent,
    del: blocks[i].querySelector(".tool-diff-stat .diff-del-n").textContent
  });
}
print(JSON.stringify({
  drew: drew,
  n: blocks.length,
  files: files,
  sum: card.querySelector(".tool-diff-sum").textContent,
  // R24-A: a patch card is ONE row like every other call. The diff is the
  // content behind the chevron, so the card must NOT open itself.
  open: card.querySelector(".tool-detail").classList.contains("open"),
  sumInDetail: !!card.querySelector(".tool-detail .tool-diff-sum"),
  stillTool: card.classList.contains("tool-card"),
  nested: card.querySelectorAll(".tool-card").length
}));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"{"drew":true,"n":2,"files":[{"path":"src/one.rs","add":"+2","del":"−1"},{"path":"src/two.rs","add":"+1","del":"−1"}],"sum":"2 files+3−2","open":false,"sumInDetail":true,"stillTool":true,"nested":0}"#,
        "two files, exact per-file/total counts, same card skeleton, one closed row: {out}"
    );
}

/// The header line that starts with "+++" is a path, not an addition.
#[test]
fn file_headers_never_count_as_changed_lines() {
    let body = r##"
var PATCH = ["--- a/x.txt", "+++ b/x.txt", "@@ -0,0 +1,2 @@", "+one", "+two"].join("\n");
var args = JSON.stringify({ patch: PATCH });
var card = makeCard("apply_patch", args);
renderPatchDiff(card, { name: "apply_patch", args: args });
var block = blockAt(card, 0);
var rows = card.querySelectorAll(".tool-diff-line");
var headerPlus = 0;
for (var i = 0; i < rows.length; i++) {
  if (rows[i].textContent.indexOf("+++ ") === 0) headerPlus += 1;
}
print(JSON.stringify({
  path: block.querySelector(".tool-diff-path").textContent,
  add: block.querySelector(".diff-add-n").textContent,
  del: block.querySelector(".diff-del-n").textContent,
  headerPlus: headerPlus
}));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"{"path":"x.txt","add":"+2","del":"−0","headerPlus":0}"#,
        "a +++ header must not be counted or rendered as an added line: {out}"
    );
}

/// Patch text can contain markup; it must be written as text, never parsed.
#[test]
fn patch_markup_stays_text() {
    let body = r##"
var PATCH = [
"--- a/x.html",
"+++ b/x.html",
"@@ -1 +1 @@",
"-<script>alert(1)</script>",
"+<img src=x onerror=alert(1)>"
].join("\n");
var args = JSON.stringify({ patch: PATCH });
var card = makeCard("apply_patch", args);
renderPatchDiff(card, { name: "apply_patch", args: args });
var html = htmlOf(card);
function countTag(t) {
  var n = 0;
  for (var i = 0; i < __createdTags.length; i++) if (__createdTags[i] === t) n += 1;
  return n;
}
print(JSON.stringify({
  scriptTags: countTag("script"),
  imgTags: countTag("img"),
  rawScript: html.indexOf("<script>") >= 0,
  rawImg: html.indexOf("<img") >= 0,
  escaped: html.indexOf("&lt;script&gt;alert(1)&lt;/script&gt;") >= 0,
  addText: card.querySelector(".tool-diff-line.diff-add").textContent
}));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"{"scriptTags":0,"imgTags":0,"rawScript":false,"rawImg":false,"escaped":true,"addText":"+<img src=x onerror=alert(1)>"}"#,
        "patch markup must be escaped text, never executable nodes: {out}"
    );
}

/// Empty / unparseable patches must not throw: the card says so instead.
#[test]
fn empty_and_broken_patches_report_unparseable() {
    let body = r##"
var cases = [
  { label: "empty", args: JSON.stringify({ patch: "" }) },
  { label: "garbage", args: JSON.stringify({ patch: "this is not a patch" }) },
  { label: "headers-only", args: JSON.stringify({ patch: ["--- a/x", "+++ b/x", ""].join("\n") }) },
  { label: "no-args", args: "" }
];
var out = [];
for (var i = 0; i < cases.length; i++) {
  var card = makeCard("apply_patch", cases[i].args);
  var threw = false;
  var drew = false;
  try {
    drew = renderPatchDiff(card, { name: "apply_patch", args: cases[i].args });
  } catch (e) {
    threw = true;
  }
  var err = card.querySelector(".tool-diff-error");
  var bad = card.querySelector(".tool-diff-bad");
  out.push({
    label: cases[i].label,
    threw: threw,
    drew: drew,
    err: err ? err.textContent : "",
    bad: bad ? bad.textContent : ""
  });
}
print(JSON.stringify(out));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"[{"label":"empty","threw":false,"drew":true,"err":"Could not parse the patch","bad":"Unparseable"},{"label":"garbage","threw":false,"drew":true,"err":"Could not parse the patch","bad":"Unparseable"},{"label":"headers-only","threw":false,"drew":true,"err":"Could not parse the patch","bad":"Unparseable"},{"label":"no-args","threw":false,"drew":false,"err":"","bad":""}]"#,
        "an empty/broken patch must report Unparseable without throwing, and a bare skeleton must wait: {out}"
    );
}

/// More than 40 lines: the first 40 render, the rest sits behind Show all, and
/// the toggle works both ways without persisting anything.
#[test]
fn long_files_fold_after_forty_lines() {
    let body = r##"
var adds = [];
for (var i = 1; i <= 45; i++) adds.push("+line " + i);
var PATCH = ["--- a/big.txt", "+++ b/big.txt", "@@ -0,0 +1,45 @@"].concat(adds).join("\n");
var args = JSON.stringify({ patch: PATCH });
var card = makeCard("apply_patch", args);
renderPatchDiff(card, { name: "apply_patch", args: args });
var block = blockAt(card, 0);
var before = block.querySelectorAll(".tool-diff-line").length;
var more = block.querySelector(".tool-diff-more");
var moreText = more ? more.textContent : "";
if (more) more.click();
var after = block.querySelectorAll(".tool-diff-line").length;
var afterBtn = block.querySelector(".tool-diff-more");
var collapseText = afterBtn ? afterBtn.textContent : "";
if (afterBtn) afterBtn.click();
var again = block.querySelectorAll(".tool-diff-line").length;
print(JSON.stringify({
  before: before, moreText: moreText, after: after,
  collapseText: collapseText, again: again,
  stored: typeof localStorage !== "undefined"
}));
"##;
    let out = run_js(&harness(body));
    assert_eq!(
        out,
        r#"{"before":40,"moreText":"Show all 46 lines","after":46,"collapseText":"Collapse","again":40,"stored":false}"#,
        "a 46-row file must show 40 rows plus Show all, and fold again: {out}"
    );
}

/// Colour discipline: the new block may only reference existing tokens.
#[test]
fn the_diff_styles_reuse_tokens_with_no_new_colour_and_no_theme_branch() {
    let css = css();
    let start = css
        .find("v1.1.0 (P0-2b): apply_patch diff card")
        .expect("the apply_patch diff style block is missing");
    let end = css[start..]
        .find("end v1.1.0 diff card")
        .map(|i| start + i)
        .expect("the apply_patch diff style block end marker is missing");
    let block = &css[start..end];
    for token in [
        "var(--ok)",
        "var(--err)",
        "var(--paper)",
        "var(--tint)",
        "var(--rule)",
        "var(--mono)",
    ] {
        assert!(
            block.contains(token),
            "the diff card must reuse the existing token {token}: {block}"
        );
    }
    for bad in ["rgba(", "rgb(", "hsl(", "#"] {
        assert!(
            !block.contains(bad),
            "no new colour literal ({bad}) may appear in the diff block: {block}"
        );
    }
    assert!(
        !block.contains("data-theme"),
        "the diff block must not introduce a theme selector: {block}"
    );
    assert!(
        !block.contains("prefers-color-scheme"),
        "the diff block must not add an appearance branch: {block}"
    );
}

/// Wiring: the live builder AND the skeleton takeover must both decorate, and
/// the renderer must never persist or set markup.
#[test]
fn the_builder_and_the_skeleton_takeover_both_decorate_patches() {
    let src = close_gui::server::app_js_source();
    fn until_next_function(src: &str, at: usize) -> &str {
        let end = src[at..]
            .find("\nfunction ")
            .map(|i| at + i)
            .unwrap_or(src.len());
        &src[at..end]
    }
    let build_at = src
        .find("function buildToolCard(spec) {")
        .expect("buildToolCard is missing");
    let build = until_next_function(&src, build_at);
    assert!(
        build.contains("renderPatchDiff(card, spec);"),
        "the shared builder must decorate a patch card: {build}"
    );
    let claim_at = src
        .find("function claimPreparingSkeleton(evt) {")
        .expect("claimPreparingSkeleton is missing");
    let claim = until_next_function(&src, claim_at);
    assert!(
        claim.contains("renderPatchDiff(card, { name: name, args: evt.args });"),
        "a claimed preparing skeleton must be decorated once the args arrive: {claim}"
    );
    let fn_at = src
        .find("function renderPatchDiff(card, spec) {")
        .expect("renderPatchDiff is missing");
    let renderer = until_next_function(&src, fn_at);
    assert!(
        !renderer.contains("localStorage"),
        "fold state must stay in the DOM, not in storage: {renderer}"
    );
    assert!(
        !renderer.contains("innerHTML"),
        "patch text must never be assigned as markup: {renderer}"
    );
    assert!(
        renderer.contains("textContent"),
        "patch text must be written through textContent: {renderer}"
    );
}
