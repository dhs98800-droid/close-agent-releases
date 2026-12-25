// v1.4.0 §1 behavioural harness: the todo/plan panel is per conversation.
// Behavioural harness for the v1.4.0 per-conversation todo store.
// Runs under JavaScriptCore (`jsc`) or any ES5+ engine; no dependency.

var storage = {};
var localStorage = {
  getItem: function (k) { return Object.prototype.hasOwnProperty.call(storage, k) ? storage[k] : null; },
  setItem: function (k, v) { storage[k] = String(v); },
  removeItem: function (k) { delete storage[k]; }
};

function makeEl(tag) {
  var classes = {};
  var e = { tagName: tag, children: [], style: {}, dataset: {}, attrs: {}, _text: "" };
  Object.defineProperty(e, "className", {
    get: function () { return Object.keys(classes).join(" "); },
    set: function (v) { classes = {}; String(v || "").split(/\s+/).forEach(function (c) { if (c) classes[c] = 1; }); }
  });
  Object.defineProperty(e, "textContent", {
    get: function () { return e._text; },
    set: function (v) { e._text = String(v); }
  });
  e.classList = {
    add: function (c) { classes[c] = 1; },
    remove: function (c) { delete classes[c]; },
    toggle: function (c) { if (classes[c]) delete classes[c]; else classes[c] = 1; },
    contains: function (c) { return !!classes[c]; }
  };
  e.appendChild = function (c) { e.children.push(c); c.parentNode = e; return c; };
  e.removeChild = function (c) { var i = e.children.indexOf(c); if (i >= 0) e.children.splice(i, 1); };
  e.insertBefore = function (c) { e.children.unshift(c); return c; };
  e.setAttribute = function (k, v) { e.attrs[k] = v; };
  e.getAttribute = function (k) { return Object.prototype.hasOwnProperty.call(e.attrs, k) ? e.attrs[k] : null; };
  e.addEventListener = function () {};
  e.removeEventListener = function () {};
  e.contains = function (n) { return n === e || e.children.indexOf(n) >= 0; };
  e.querySelector = function (sel) { return findIn(e, sel); };
  e.querySelectorAll = function () { return []; };
  e.getBoundingClientRect = function () { return { left: 0, top: 0, width: 280, height: 200 }; };
  e.offsetLeft = 0;
  e.offsetTop = 0;
  return e;
}
function findIn(root, sel) {
  var match = sel.charAt(0) === "." ? function (n) { return n.classList.contains(sel.slice(1)); }
    : sel.charAt(0) === "#" ? function (n) { return n.id === sel.slice(1); }
    : function () { return false; };
  for (var i = 0; i < root.children.length; i++) {
    var c = root.children[i];
    if (match(c)) return c;
    var d = findIn(c, sel);
    if (d) return d;
  }
  return null;
}

var document = {
  getElementById: function () { return null; },
  createElement: makeEl,
  head: makeEl("head"),
  body: makeEl("body"),
  documentElement: makeEl("html"),
  addEventListener: function () {}
};
var window = { innerWidth: 1440, innerHeight: 900, addEventListener: function () {} };
var currentLang = "en";
function t(k) { return k; }

// Dual-engine bootstrap: JavaScriptCore exposes load()/print(); Node does not.
var __isNode = typeof process !== "undefined" && !!process.versions && !!process.versions.node;
if (__isNode) {
  var fs = require("fs");
  global.print = function () { console.log.apply(console, arguments); };
  global.load = function (f) { eval(fs.readFileSync(f, "utf8")); };
}
load("module.js");

var TP = window.TodoPanel;
var failures = 0;
function ok(cond, msg) {
  if (cond) { print("PASS " + msg); }
  else { failures++; print("FAIL " + msg); }
}
function contents(sid) {
  var s = TP.snapshot(sid);
  return s ? s.items.map(function (i) { return i.content; }).join("|") : "<none>";
}
function stateOf(sid) { return TP.snapshot(sid); }

// A runs and has a list.
TP.setSession("A");
TP.setTodos("A", [{ content: "a1", status: "pending" }, { content: "a2", status: "pending" }]);
ok(TP.isVisible(), "A: list is visible after todo_write");
ok(contents("A") === "a1|a2", "A: both rows stored");

// v3.0.5 (B-14): the FAB is RESIDENT. A finished turn stops the auto-update
// and nothing else: the panel stays, the list stays, and the badge keeps the
// number of open items.
TP.endTask("A");
ok(TP.isVisible(), "A: end keeps A's panel");
ok(contents("A") === "a1|a2", "A: the list is kept after the turn ends");
ok(stateOf("A").ended === true, "A: ended flag is per session");
ok(TP.pendingCount("A") === 2, "A: the badge keeps the open count after the turn ends");

// Switch to a brand-new empty chat: the button is still there, the list is empty.
TP.setSession("B");
ok(TP.isVisible(), "B (new, empty): the FAB is still there");
ok(TP.itemCount("B") === 0, "B: the new chat has no rows");
ok(TP.snapshot("B") === null, "B: no store entry was invented");

// B starts a task with a plan.
TP.setPlanSteps("B", "1. first\n2. second");
ok(TP.isVisible(), "B: plan steps show");
ok(contents("B") === "first|second", "B: plan parsed into two rows");
TP.markDone("B", 1);
ok(stateOf("B").items[0].status === "completed", "B: step 1 marked done");

// The crucial leak: A gets a todo_write while B is on screen.
TP.setTodos("A", [{ content: "a3", status: "pending" }]);
ok(contents("B") === "first|second", "B: A's event did not touch B's list");
ok(stateOf("B").items[0].status === "completed", "B: A's event did not reset B's progress");
ok(TP.isVisible(), "B: still visible");

// Ending A while B is visible must not hide B.
TP.endTask("A");
ok(TP.isVisible(), "end of A does not hide B's panel");
ok(contents("B") === "first|second", "B: list intact after A ended");

// Switching back to A restores A's own list - and the panel is still there.
TP.setSession("A");
ok(TP.isVisible(), "A: switching back to an ended task keeps the panel");
ok(contents("A") === "a3", "A: switching back restores A's own list");
TP.setTodos("A", [{ content: "a4", status: "running" }]);
ok(TP.isVisible(), "A: new work re-arms the panel");

// todo_write wins over a later plan event for the same session.
TP.setSession("C");
TP.setTodos("C", [{ content: "c1", status: "pending" }]);
TP.setPlanSteps("C", "1. plan-only");
ok(contents("C") === "c1", "C: todo_write wins over plan steps");

// Unknown ownership must not touch anything.
TP.endTask("");
ok(TP.isVisible(), "empty owner is ignored");
TP.setTodos("", [{ content: "ghost" }]);
ok(contents("C") === "c1", "empty session id cannot create a list");

// v3.0.5 (B-14): the switch is the ONE thing that takes the button away.
ok(TP.isEnabled() === true, "the FAB switch is on by default");
TP.setEnabled(false);
ok(!TP.isVisible(), "switching it off takes the panel away");
ok(contents("C") === "c1", "switching it off keeps the list in the store");
TP.setEnabled(true);
ok(TP.isVisible(), "switching it on brings the panel back");
ok(localStorage.getItem("tp-enabled") === "1", "the switch state survives a reload");

// Persistence shape: both sessions are stored, versioned, with the current one.
var raw = localStorage.getItem("tp-store-v2");
ok(!!raw, "localStorage carries the store");
var parsed = JSON.parse(raw);
ok(parsed.v === 2, "store is versioned");
ok(!!parsed.sessions.A && !!parsed.sessions.B && !!parsed.sessions.C, "all three sessions persisted");
ok(parsed.current === "C", "the viewed session is persisted");

print(failures === 0 ? "ALL PASS" : ("FAILURES " + failures));
if (failures) throw new Error("todo-scope harness failed");
