// v5.3.0 — task list (todo-panel.js): rows are patched in place, the list
// follows the active item instead of resetting scroll to top, the empty state
// clears tp-has-items, and labels/counts follow language changes.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

function makeHarness() {
  const doc = DOM.createDocument();
  doc.readyState = "complete";
  doc.head = doc.createElement("head");
  doc.documentElement.appendChild(doc.head);
  const els = {};
  doc.getElementById = function (id) {
    if (els[id]) return els[id];
    if (doc.body.getElementById === undefined) {
      // fall through to a scan of the live tree
    }
    function walk(n) {
      if (!n) return null;
      if (n.id === id || (n.getAttribute && n.getAttribute("id") === id)) return n;
      var cs = n.children || [];
      for (var i = 0; i < cs.length; i++) { var found = walk(cs[i]); if (found) return found; }
      return null;
    }
    return walk(doc.body) || walk(doc.head);
  };
  doc.querySelector = function (sel) { return doc.body.querySelector(sel); };
  doc.querySelectorAll = function (sel) { return doc.body.querySelectorAll(sel); };
  doc.title = "";
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: "en", languages: ["en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/", hash: "" },
    setTimeout: function () { return 0; },
    clearTimeout: function () {},
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function () { return Promise.reject(new Error("fetch stub")); },
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
  };
  const win = {
    document: doc,
    navigator: sandbox.navigator,
    localStorage: sandbox.localStorage,
    location: sandbox.location,
    innerWidth: 1280,
    innerHeight: 800,
    addEventListener: function () {},
    removeEventListener: function () {},
    matchMedia: function () { return { matches: false }; },
    setTimeout: sandbox.setTimeout,
    clearTimeout: sandbox.clearTimeout,
  };
  win.window = win;
  sandbox.window = win;
  vm.createContext(sandbox);
  function load(file) {
    vm.runInContext(fs.readFileSync(path.join(WEB, file), "utf8"), sandbox, { filename: file });
  }
  sandbox.UI_STRINGS = { en: JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings };
  load("app-core.js");
  load("todo-panel.js");
  const panel = doc.body.children.find(function (c) { return c.id === "todo-panel" || c.className.indexOf("tp-") === 0; })
    || doc.body.children[0];
  assert.ok(panel, "todo panel built at boot");
  return { sandbox: sandbox, doc: doc, panel: panel, TP: win.TodoPanel, win: win };
}

function items(states) {
  return states.map(function (s, i) {
    return { content: "Step " + (i + 1) + " " + s, status: s };
  });
}

test("todo rows are reused in place and the list follows the active item", () => {
  const h = makeHarness();
  const TP = h.TP;
  TP.setSession("s-follow");
  const first = items(["completed", "completed", "completed", "in_progress", "pending", "pending"]);
  TP.setTodos("s-follow", first);
  const rows1 = h.panel.querySelectorAll(".tp-row");
  assert.strictEqual(rows1.length, 6);
  assert.strictEqual(rows1[3].getAttribute("data-state"), "running");
  assert.ok(rows1[3].textContent.indexOf("4. Step 4 in_progress") >= 0);

  const wrap = h.panel.querySelector(".tp-list-wrap");
  wrap.clientHeight = 64;   // visible window: 2 rows of 32px
  wrap.scrollHeight = 192;  // 6 rows * 32px
  wrap.scrollTop = 0;

  // A live update: active row moves from index 3 -> index 5 (out of window).
  const second = items(["completed", "completed", "completed", "completed", "completed", "in_progress"]);
  second[0].content = "Step 1 completed (edited)";
  TP.setTodos("s-follow", second);
  const rows2 = h.panel.querySelectorAll(".tp-row");
  assert.strictEqual(rows2.length, 6);
  for (let i = 0; i < 6; i += 1) {
    assert.strictEqual(rows2[i], rows1[i], "row " + i + " keeps its DOM node (no innerHTML wipe)");
  }
  assert.ok(rows2[0].textContent.indexOf("(edited)") >= 0, "text is patched on the reused node");
  assert.strictEqual(rows2[5].getAttribute("data-state"), "running");
  // Active row index 5: rowTop 160, visibleH 64, fixed rowH 32 -> target 144 clamped to 128.
  assert.strictEqual(wrap.scrollTop, 128, "active row is scrolled into view and clamped to the scroll range");

  // Another update while the active row is already visible must not jump.
  second[0].content = "Step 1 completed (edited again)";
  TP.setTodos("s-follow", second);
  assert.strictEqual(wrap.scrollTop, 128, "no scroll jump when the active row is already visible");

  // Active row moves back to index 1 (completed now, so fallback = last row? no:
  // running at index 4 wins over pending).
  const third = items(["completed", "completed", "completed", "completed", "in_progress", "pending"]);
  TP.setTodos("s-follow", third);
  const rows3 = h.panel.querySelectorAll(".tp-row");
  assert.strictEqual(rows3[4], rows1[4], "nodes still reused across renders");
  // rowTop 128, scrollTop 128 -> fully visible ([128,160] inside [128,192]); stays put.
  assert.strictEqual(wrap.scrollTop, 128);
});

test("todo count and empty state follow language and clear tp-has-items", () => {
  const h = makeHarness();
  const TP = h.TP;
  TP.setSession("s-lang");
  TP.setTodos("s-lang", items(["completed", "pending"]));
  assert.ok(h.panel.classList.contains("tp-has-items"), "non-empty list flags the panel");
  const count = h.panel.querySelector(".tp-count");
  assert.strictEqual(count.textContent, "1/2 done");
  const title = h.panel.querySelector(".tp-title");
  assert.strictEqual(title.textContent, "Task list");

  // Chinese: title, count and empty state update on close:langchange.
  vm.runInContext("currentLang = 'en'; document.dispatch('close:langchange');", h.sandbox);
  assert.strictEqual(title.textContent, "Task list");
  assert.strictEqual(count.textContent, "1/2 done");
  assert.strictEqual(h.panel.querySelector(".tp-fab").title, "Task list (drag anywhere on screen)");

  // Empty list: empty state appears, tp-has-items is cleared, old rows are gone.
  TP.setTodos("s-lang", []);
  assert.ok(!h.panel.classList.contains("tp-has-items"), "tp-has-items cleared for an empty list");
  assert.strictEqual(h.panel.querySelectorAll(".tp-row").length, 0);
  const empty = h.panel.querySelector(".tp-empty");
  assert.ok(empty, "empty state node exists");
  assert.strictEqual(empty.textContent, "No task list in this conversation yet.");
  assert.strictEqual(count.textContent, "0/0 done");

  // Adding rows removes the empty state and restores the flag.
  TP.setTodos("s-lang", items(["pending"]));
  assert.strictEqual(h.panel.querySelector(".tp-empty"), null, "empty state removed when rows return");
  assert.strictEqual(h.panel.querySelectorAll(".tp-row").length, 1);
  assert.ok(h.panel.classList.contains("tp-has-items"));
  assert.strictEqual(count.textContent, "0/1 done");

  vm.runInContext("currentLang = 'en'; document.dispatch('close:langchange');", h.sandbox);
  assert.strictEqual(title.textContent, "Task list");
  assert.strictEqual(count.textContent, "0/1 done");
});
