// v3.0 R20 — the snapshot of the ONE error list.
//
// What is pinned here is the WORDS: the summary line, the reason (written
// ONCE for the whole list, not once per row) and every row. A change to
// any of them is a change to what the user reads, so it has to be a
// deliberate one.
//
// The harness runs under JavaScriptCore (`jsc`) or any ES5+ engine; no
// dependency, no browser, no bundler.

// Dual-engine bootstrap: JavaScriptCore exposes load()/print(); Node does not.
var __isNode = typeof process !== "undefined" && !!process.versions && !!process.versions.node;
if (__isNode) {
  var fs = require("fs");
  global.print = function () { console.log.apply(console, arguments); };
  global.load = function (f) { eval(fs.readFileSync(f, "utf8")); };
}

load("dom.js");
var DOM = (typeof module === "object" && module.exports) ? module.exports : this.CloseTestDom;
load("module.js");
var EL = (typeof module === "object" && module.exports) ? module.exports : this.CloseErrorList;

var ACTIONS = [
  { id: "retry", label: "Retry keychain" },
  { id: "refill", label: "Refill" },
];
var REASONS = {
  unauthorized: "Reason: the keychain did not respond (locked, or this build has not been granted access)",
  missing: "Reason: the entry has been deleted from the keychain",
  unavailable: "Reason: the keychain is temporarily unavailable",
};
var STATUS = {
  unauthorized: "Unauthorized",
  missing: "Entry deleted",
  unavailable: "Unavailable",
  ok: "Available",
};
var NAMES = ["Provider Alpha", "Provider Beta", "Provider Gamma", "Provider Delta", "Provider Epsilon", "Local runtime"];
var TOGGLE = { collapsed: "Show", expanded: "Collapse" };

function item(i, state) {
  return {
    id: "profile:" + i,
    label: i < NAMES.length ? NAMES[i] : ("Model " + (i + 1)),
    status: STATUS[state],
    reason: state,
    actions: ACTIONS,
  };
}

// One row, six rows, twenty rows — the three shapes the pane must hold.
var ONE = [item(0, "unauthorized")];
var SIX = [
  item(0, "unauthorized"), item(1, "unauthorized"), item(2, "missing"),
  item(3, "unauthorized"), item(4, "missing"), item(5, "unauthorized"),
];
var TWENTY = [];
var STATES = ["unauthorized", "missing", "unavailable"];
for (var i = 0; i < 20; i++) TWENTY.push(item(i, STATES[i % 3]));

function spec(items, expanded) {
  return {
    summary: items.length + " model key(s) could not be read from the keychain",
    reasons: REASONS,
    items: items,
    expanded: expanded,
    toggle: TOGGLE,
    summaryAction: { id: "retry-all", label: "Retry all" },
  };
}

// --- the snapshot --------------------------------------------------
print("SNAPSHOT-BEGIN");
print("--- 1 row ---");
print(EL.renderText(spec(ONE, true)));
print("--- 6 rows ---");
print(EL.renderText(spec(SIX, true)));
print("--- 20 rows ---");
print(EL.renderText(spec(TWENTY, true)));
print("--- 6 rows, collapsed ---");
print(EL.renderText(spec(SIX, false)));
print("SNAPSHOT-END");

// --- the behaviour -------------------------------------------------
var failures = 0;
function ok(cond, msg) {
  if (cond) print("PASS " + msg);
  else { failures++; print("FAIL " + msg); }
}

// The collapsed list is ONE line. This is the whole point of the module:
// a wall of errors must never be what the user sees first.
var collapsed = EL.renderText(spec(SIX, false));
ok(collapsed.split("\n").length === 1, "collapsed: the list is one line");
ok(collapsed.indexOf("Show") >= 0, "collapsed: the toggle is on the line");
ok(collapsed.indexOf("Provider") < 0, "collapsed: no row is shown");

// The SAME reason is written ONCE for the whole list. Six rows with two
// causes produce two reason lines, not six.
var sixText = EL.renderText(spec(SIX, true));
var sixLines = sixText.split("\n");
var reasonLines = 0;
for (var i = 0; i < sixLines.length; i++) {
  if (sixLines[i].indexOf("Reason:") === 0) reasonLines++;
}
ok(reasonLines === 2, "six rows, two causes: two reason lines, not six");
ok(sixLines.length === 1 + 2 + 6, "six rows: summary + reasons + rows");

// Twenty rows: three causes, three reason lines, twenty rows.
var twentyLines = EL.renderText(spec(TWENTY, true)).split("\n");
var twentyReasons = 0;
for (var j = 0; j < twentyLines.length; j++) {
  if (twentyLines[j].indexOf("Reason:") === 0) twentyReasons++;
}
ok(twentyReasons === 3, "twenty rows, three causes: three reason lines");
ok(twentyLines.length === 1 + 3 + 20, "twenty rows: summary + reasons + rows");

// The DOM says the same thing as the text.
var doc = DOM.createDocument();
var box = doc.createElement("div");
doc.body.appendChild(box);
var toggles = 0;
EL.render(box, spec(SIX, true), {
  doc: doc,
  onToggle: function () { toggles++; },
});
var rows = box.querySelectorAll(".errlist-row");
ok(rows.length === 6, "the DOM has one row per item");
ok(box.querySelectorAll(".errlist-reason").length === 2, "the DOM writes the reason once per cause");
ok(box.querySelector(".errlist-summary-text").textContent === "6 model key(s) could not be read from the keychain", "the summary says the count");
ok(rows[0].getAttribute("data-slot") === "profile:0", "a row knows its slot");
ok(rows[0].querySelectorAll(".errlist-row-btn").length === 2, "a row carries its actions");
// v3.0 R20-B: the summary line carries the ONE action that needs no input
// (retry everything) next to the disclosure.
ok(box.querySelector(".errlist-summary-btn") !== null, "the summary carries the one-click recovery");
ok(box.querySelector(".errlist-summary-btn").getAttribute("data-action") === "retry-all",
   "and the summary action knows what it is");

// The default is COLLAPSED: no rows in the DOM until the user opens it.
var box2 = doc.createElement("div");
doc.body.appendChild(box2);
EL.render(box2, spec(SIX, false), { doc: doc });
ok(box2.querySelectorAll(".errlist-row").length === 0, "collapsed: no rows in the DOM");
ok(box2.querySelector(".errlist-toggle") !== null, "collapsed: the toggle is there");

// Only the MOST RECENT error set is kept. History never stacks up.
EL.render(box, spec(ONE, true), { doc: doc });
ok(box.querySelectorAll(".errlist-row").length === 1, "a new set replaces the old one");
ok(box.querySelectorAll(".errlist-reason").length === 1, "and it replaces its reasons too");

// Nothing wrong: the block is hidden, and there is no red line on the page.
var box3 = doc.createElement("div");
doc.body.appendChild(box3);
EL.render(box3, spec([], false), { doc: doc });
ok(box3.classList.contains("hidden"), "no errors: the block is hidden");
ok(box3.querySelectorAll(".errlist-row").length === 0, "no errors: no rows");

print(failures === 0 ? "ALL PASS" : ("FAILURES " + failures));
if (failures) throw new Error("error-list harness failed");
