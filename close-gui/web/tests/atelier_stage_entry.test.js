// v5.2.0 — clicking "New task -> Atelier" or panel "New" moves the MAIN STAGE
// into an explicit Atelier workspace view, never leaving the generic
// "Hi, I'm Close Agent" empty greeting alone on the main screen.
// Normal (Close Agent) entry exits the Atelier view cleanly.

const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");
const HTML = fs.readFileSync(path.join(WEB, "index.html"), "utf8");

function extractBlock(startNeedle, closeTag) {
  const i = HTML.indexOf(startNeedle);
  assert.ok(i >= 0, "block present in index.html: " + startNeedle);
  const j = HTML.indexOf(closeTag, i);
  assert.ok(j > i, "closing tag found for " + startNeedle);
  return HTML.slice(i, j + closeTag.length);
}

function settle() {
  return Promise.resolve().then(() => Promise.resolve()).then(() => Promise.resolve());
}

function makeHarness(lang) {
  const doc = DOM.createDocument();
  const timers = [];
  const listeners = {};
  doc.readyState = "complete";
  const origAddEvent = doc.addEventListener ? doc.addEventListener.bind(doc) : null;
  doc.addEventListener = function (type, fn) {
    (listeners[type] || (listeners[type] = [])).push(fn);
    if (origAddEvent) { try { origAddEvent(type, fn); } catch (e) {} }
  };
  doc.dispatch = function (type) {
    (listeners[type] || []).forEach(function (fn) { fn({ type: type }); });
  };

  doc.getElementById = function (id) {
    function walk(n) {
      if (!n) return null;
      if (n.getAttribute && n.getAttribute("id") === id) return n;
      var cs = n.children || [];
      for (var i = 0; i < cs.length; i++) { var r = walk(cs[i]); if (r) return r; }
      return null;
    }
    return walk(doc.body);
  };
  doc.querySelector = function (sel) { return doc.body.querySelector ? doc.body.querySelector(sel) : null; };
  doc.querySelectorAll = function (sel) { return doc.body.querySelectorAll ? doc.body.querySelectorAll(sel) : []; };
  var origCreateEl = doc.createElement.bind(doc);
  doc.createElement = function (tag) { var el = origCreateEl(tag); if (!el.focus) el.focus = function () {}; return el; };
  // Mount real index.html fragments so tests exercise shipped markup.
  doc.body.innerHTML =
    extractBlock('<div id="new-task-wrap"', "</div>\n      </div>") +
    '<nav id="sidebar-nav"></nav>' +
    '<main id="stage" class="is-empty">' +
      extractBlock('<div id="empty-state-a"', "</div>\n") +
      '<div id="dialogue" class="dialogue hidden"><div id="message-list"></div></div>' +
      '<div id="welcome-tail" class="welcome-tail"><div id="default-suggest"></div></div>' +
    '</main>' +
    '<div class="composer"><div class="brand-mark">Close Agent</div><textarea id="task-input" placeholder="Original placeholder"></textarea></div>' +
    extractBlock('<aside id="atelier-panel"', "</aside>");

  // The stage section markup belongs inside #stage.
  const stage = doc.getElementById("stage");
  const stFrag = doc.createElement("div");
  stFrag.innerHTML = extractBlock('<section id="atelier-stage"', "</section>");
  const stSection = stFrag.querySelector("#atelier-stage");
  stage.appendChild(stSection);
  // Add chat-title into topbar-like host.
  const title = doc.createElement("span");
  title.setAttribute("id", "chat-title");
  title.setAttribute("data-i18n", "chat.title");
  title.textContent = "New chat";
  doc.body.appendChild(title);

  (doc.body.descendants ? doc.body.descendants() : []).forEach(function (el) { if (!el.focus) el.focus = function () {}; });
  // Wrap focus tracking on #task-input.
  const input = doc.getElementById("task-input");
  input.focusCalls = 0;
  input.focus = function () { input.focusCalls += 1; };

  const responder = function (url) {
    if (url.indexOf("/api/atelier/missions") !== -1) {
      return Promise.resolve({ ok: true, status: 200, json: function () { return Promise.resolve({ ok: true, missions: [
        { id: "m1", goal: "Ship Atelier view", status: "active", contracts_landed: 1, contracts_total: 1, witnesses: 0, tokens_used: 10, event_count: 3, budget: {} }
      ] }); } });
    }
    if (url.indexOf("/api/atelier/mission") !== -1) {
      return Promise.resolve({ ok: true, status: 200, json: function () { return Promise.resolve({ ok: true, id: "m1", goal: "Ship Atelier view", status: "active", contracts: [] }); } });
    }
    return Promise.reject(new Error("unexpected fetch in stage test: " + url));
  };

  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: lang || "en", languages: [lang || "en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/", hash: "" },
    setTimeout: function (fn) { timers.push(fn); return timers.length; },
    clearTimeout: function () {},
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function (url) { return responder(String(url)); },
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
  };
  const win = {
    document: doc, navigator: sandbox.navigator, localStorage: sandbox.localStorage,
    location: sandbox.location, addEventListener: function () {}, removeEventListener: function () {},
    matchMedia: function () { return { matches: false }; }, setTimeout: sandbox.setTimeout, clearTimeout: sandbox.clearTimeout,
  };
  win.window = win;
  sandbox.window = win;
  vm.createContext(sandbox);
  function load(file) {
    vm.runInContext(fs.readFileSync(path.join(WEB, file), "utf8"), sandbox, { filename: file });
  }
  sandbox.UI_STRINGS = { en: JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings };
  load("app-core.js");
  load("close-missions.js");
  load("sidebar-ia.js");

  return {
    doc: doc, sandbox: sandbox, M: sandbox.CloseMissions, IA: sandbox.SidebarIA, input: input,
    byId: function (id) { return doc.getElementById(id); },
    eval: function (code) { return vm.runInContext(code, sandbox); },
    fire: function (type) { doc.dispatch(type); },
  };
}

test("New task -> Atelier menu click switches main stage to Atelier view (never Close Agent greeting)", async () => {
  const h = makeHarness("en");
  const dw = h.byId("default-welcome");
  assert.ok(dw && dw.textContent.indexOf("Close Agent") !== -1, "precondition: default welcome starts on main stage");
  assert.ok(!h.byId("atelier-stage").classList.contains("hidden") === false, "atelier stage starts hidden");

  // Open new-task menu and click the Atelier option.
  h.byId("new-session-btn").dispatch("click", { stopPropagation: function () {} });
  assert.ok(!h.byId("new-task-menu").classList.contains("hidden"), "menu opened");
  h.byId("new-atelier-option").click();
  await settle();

  assert.ok(h.M.isStageActive(), "Atelier stage mode active");
  assert.ok(!h.byId("atelier-stage").classList.contains("hidden"), "Atelier stage view visible on main stage");
  assert.strictEqual(h.byId("atelier-stage").getAttribute("aria-hidden"), "false");
  assert.ok(h.byId("empty-state-a").classList.contains("hidden"), "default Close Agent empty greeting hidden");
  assert.ok(h.byId("default-welcome").textContent.indexOf("Close Agent") !== -1, "default-welcome untouched in DOM but hidden");
  assert.strictEqual(h.byId("atelier-stage-welcome").textContent, "Hi, I'm Atelier", "main-stage hero greets with Atelier");
  assert.ok(h.byId("atelier-stage-subtitle").textContent.toLowerCase().indexOf("atelier") !== -1, "Atelier workshop subtitle visible");
  assert.strictEqual(h.byId("chat-title").textContent, "Atelier", "topbar title shows Atelier");
  assert.strictEqual(h.doc.querySelector(".brand-mark").textContent, "Atelier", "composer brand shows Atelier");
  assert.ok(h.M.isOpen(), "mission ledger drawer also opens for workspace context");

  // Mission rows from real API render into main stage list.
  await settle();
  assert.ok(h.byId("atelier-stage-missions").querySelectorAll(".atelier-mission-row").length >= 1, "Atelier mission cards rendered on main stage");

  // The one built-in language is English: the greeting is Hi, I'm Atelier, never Close Agent.
  h.eval("currentLang = 'en'");
  (h.byId('sidebar-nav').descendants ? h.byId('sidebar-nav').descendants() : []).forEach(function (n) { n.parentNode = h.byId('sidebar-nav'); });
  h.fire("close:langchange");
  assert.strictEqual(h.byId("atelier-stage-welcome").textContent, "Hi, I'm Atelier", "the hero greets with Atelier");
  assert.strictEqual(h.byId("atelier-stage-new-btn").textContent, "New Atelier mission", "the New button label comes from the dictionary");
});

test("Sidebar Atelier entry and Atelier panel New button also land on explicit main-stage Atelier views", async () => {
  const h = makeHarness("en");
  // Click sidebar Atelier entry (data-entry=atelier).
  const entry = h.byId("sidebar-nav").querySelector('[data-entry="atelier"]');
  assert.ok(entry, "sidebar Atelier entry rendered");
  entry.click();
  await settle();
  assert.ok(h.M.isStageActive(), "sidebar Atelier activates main stage view");
  assert.strictEqual(h.byId("atelier-stage-welcome").textContent, "Hi, I'm Atelier");

  // Click panel New button: closes drawer, shows main stage Atelier new-task view, focuses composer.
  h.input.focusCalls = 0;
  h.byId("atelier-panel-new").click();
  await settle();
  assert.ok(h.M.isStageActive(), "panel New keeps Atelier main-stage view active");
  assert.ok(!h.M.isOpen(), "panel New closes the side drawer so main stage is unobstructed");
  assert.ok(!h.byId("atelier-stage").classList.contains("hidden"), "main stage Atelier new-task view visible");
  assert.ok(!h.byId("atelier-new-task-card").classList.contains("hidden"), "Atelier new-mission card visible");
  assert.strictEqual(h.byId("atelier-stage-form-title").textContent, "New Atelier mission");
  assert.strictEqual(h.input.placeholder, "Describe your Atelier goal, deliverables and acceptance checks...");
  assert.ok(h.input.focusCalls >= 1, "composer input focused for Atelier goal");
});

test("Normal Close Agent entry exits Atelier stage and restores original greeting and composer", async () => {
  const h = makeHarness("en");
  h.byId("new-atelier-option").click();
  await settle();
  assert.ok(h.M.isStageActive(), "in Atelier stage mode");

  // Click Normal chat option in the same new-task menu.
  h.byId("new-chat-option").click();
  assert.ok(!h.M.isStageActive(), "Normal menu option leaves Atelier stage mode synchronously");
  assert.ok(h.byId("atelier-stage").classList.contains("hidden"), "Atelier stage view hidden");
  assert.ok(!h.byId("empty-state-a").classList.contains("hidden"), "original empty greeting restored");
  assert.strictEqual(h.byId("atelier-stage-welcome").textContent, "Hi, I'm Atelier", "Atelier hero text retained for next visit");
  assert.strictEqual(h.doc.querySelector(".brand-mark").textContent, "Close Agent", "composer brand restored to Close Agent");
  assert.strictEqual(h.input.placeholder, "Original placeholder", "composer placeholder restored");
});

test("the English dictionary carries the atelier.stage.* keys", () => {
  const h = makeHarness("en");
  const keys = h.eval("Object.keys(UI_STRINGS.en).filter(function(k){ return k.indexOf('atelier.stage.') === 0; }).sort()");
  assert.ok(keys.length >= 11, "atelier.stage keys defined");
  assert.strictEqual(new Set(Array.from(keys)).size, keys.length, "the atelier.stage key set has no duplicates");
});
