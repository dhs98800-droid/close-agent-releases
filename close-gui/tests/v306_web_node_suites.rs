//! v3.0.6 (I-78): the two node test suites run HERE, on every platform, with no
//! node installed.
//!
//! `close-gui/web/tests/tool_card.test.js` and `subagent_group.test.js` are
//! written for `node --test`: they require `node:test`, `node:assert`, the DOM
//! shim and one frontend module. Nothing in this repository executed them (CI had
//! no node step either), so 19 tests that pin the tool-card and sub-agent group
//! rendering were decoration.
//!
//! This file supplies the four builtins they need (test / assert / module +
//! require) inside boa_engine and runs the SHIPPED test files unmodified. The DOM
//! shim is the real one, including its innerHTML parser (I-77), so a renderer
//! that builds markup and then queries it is actually exercised.

mod common;

use std::path::PathBuf;

fn web(rel: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// A module table: name -> wrapped factory function source.
fn module(name: &str, src: &str) -> String {
    format!("__MOD[{name:?}] = function (module, exports, require) {{\n{src}\n}};\n")
}

/// The CommonJS + node:test surface the two suites use.
const PREAMBLE: &str = r#"
var __MOD = {};
var __CACHE = {};
var __TESTS = [];

function __deepEqual(a, b) {
  if (a === b) return true;
  if (typeof a !== typeof b) return false;
  if (a && b && typeof a === "object") {
    var ka = Object.keys(a), kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (var i = 0; i < ka.length; i += 1) {
      var k = ka[i];
      if (Object.prototype.hasOwnProperty.call(b, k) === false) return false;
      if (!__deepEqual(a[k], b[k])) return false;
    }
    return true;
  }
  return false;
}

var __assert = {
  ok: function (v, m) { if (!v) throw new Error(m || ("expected truthy, got " + String(v))); },
  strictEqual: function (a, b, m) {
    if (a !== b) throw new Error((m || "strictEqual") + ": " + String(a) + " !== " + String(b));
  },
  notStrictEqual: function (a, b, m) {
    if (a === b) throw new Error((m || "notStrictEqual") + ": both are " + String(a));
  },
  deepStrictEqual: function (a, b, m) {
    if (!__deepEqual(a, b)) {
      throw new Error((m || "deepStrictEqual") + ": " + JSON.stringify(a) + " !== " + JSON.stringify(b));
    }
  },
};

function require(p) {
  if (p === "node:test") {
    return function (name, fn) { __TESTS.push({ name: String(name), fn: fn }); };
  }
  if (p === "node:assert") return __assert;
  var factory = __MOD[p];
  if (!factory) throw new Error("module not found: " + p);
  if (__CACHE[p]) return __CACHE[p].exports;
  var module = { exports: {} };
  __CACHE[p] = module;
  factory(module, module.exports, require);
  return module.exports;
}
"#;

/// Run one suite file and return (total, failed, failure lines).
fn run_suite(suite: &str) -> (usize, usize, Vec<String>) {
    let mut script = String::from(PREAMBLE);
    script.push_str(&module("./dom.js", &web("tests/dom.js")));
    script.push_str(&module("../tool_card.js", &web("tool_card.js")));
    script.push_str(&module("../subagent_group.js", &web("subagent_group.js")));
    script.push_str(&module("__suite__", &web(&format!("tests/{suite}"))));
    script.push_str(
        r#"
require("__suite__");
var __failed = 0;
for (var i = 0; i < __TESTS.length; i += 1) {
  var t = __TESTS[i];
  try {
    var r = t.fn();
    if (r && typeof r.then === "function") throw new Error("async test not supported here: " + t.name);
  } catch (e) {
    if (typeof __DEBUG_THROW !== "undefined" && __DEBUG_THROW) throw e; // TEMP */
    /* TEMP */
    __failed += 1;
    print("FAIL " + t.name + ": " + ((e && (e.message + " @@ " + (e.stack || ""))) || String(e)));
  }
}
if (typeof __DEBUG_THROW === "undefined") { var __DEBUG_THROW = true; } print("SUITE total=" + __TESTS.length + " failed=" + __failed);
"#
    );
    let out = common::eval(&script);
    let mut total = 0usize;
    let mut failed = 0usize;
    let mut failures = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("SUITE ") {
            for part in rest.split_whitespace() {
                if let Some(v) = part.strip_prefix("total=") {
                    total = v.parse().unwrap_or(0);
                }
                if let Some(v) = part.strip_prefix("failed=") {
                    failed = v.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("FAIL ") {
            failures.push(rest.to_string());
        }
    }
    (total, failed, failures)
}

/// I-78: the tool-card suite really runs.
#[test]
fn the_tool_card_suite_runs_and_passes() {
    let (total, failed, failures) = run_suite("tool_card.test.js");
    assert_eq!(
        failed, 0,
        "{failed} of {total} tool-card tests failed: {failures:#?}"
    );
    // v3.0.8 (B-16): 15 -> 17, the two card-builder tests for a call whose
    // parameters are unavailable (it is not a failed call).
    assert_eq!(total, 17, "every test in the file must have run");
}

/// I-78: and so does the sub-agent group suite.
#[test]
fn the_subagent_group_suite_runs_and_passes() {
    let (total, failed, failures) = run_suite("subagent_group.test.js");
    assert_eq!(
        failed, 0,
        "{failed} of {total} sub-agent group tests failed: {failures:#?}"
    );
    assert_eq!(total, 4, "every test in the file must have run");
}

/// I-77: the DOM shim parses innerHTML, so an injection assertion cannot pass
/// vacuously.
#[test]
fn the_dom_shim_really_parses_innerhtml() {
    let mut script = String::from(PREAMBLE);
    script.push_str(&module("./dom.js", &web("tests/dom.js")));
    script.push_str(
        r#"
print("probe charAt=" + typeof "abc".charAt + " slice=" + typeof "abc".slice + " substr=" + typeof "abc".substr + " indexOf=" + typeof "abc".indexOf);
var DOM = require("./dom.js");
var doc = DOM.createDocument();
var host = doc.createElement("div");
host.innerHTML = '<span class="a">hi</span><img src="x" onerror="boom()"><div class="a"><b>deep</b></div>';
print("children " + host.children.length);
print("span " + (host.querySelector("span.a") ? "found" : "missing"));
print("nested " + (host.querySelector(".a b") ? "found" : "missing"));
print("attr " + (host.querySelector('[src="x"]') ? "found" : "missing"));
print("text " + host.textContent);
"#
    );
    let out = common::eval(&script);
    assert!(out.contains("children 3"), "innerHTML must build three children: {out}");
    assert!(out.contains("span found"), "a parsed class must be selectable: {out}");
    assert!(out.contains("nested found"), "descendant selectors must work: {out}");
    assert!(out.contains("attr found"), "parsed attributes must be selectable: {out}");
    assert!(out.contains("text hideep"), "text nodes must be readable: {out}");
}
