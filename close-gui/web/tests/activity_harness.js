// Shared VM harness for the v5.0 activity / narrations suites.
// Loads the shipped client slices in index.html order with the real DOM shim,
// real i18n strings, real shared tool table and an in-memory localStorage that
// can be handed to a second harness to emulate a page reload.
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

function makeHarness(opts) {
  opts = opts || {};
  const doc = DOM.createDocument();
  const ids = {};
  function slot(id) {
    if (!ids[id]) ids[id] = doc.createElement("div");
    return ids[id];
  }
  doc.getElementById = function (id) {
    if (id === "dialogue" || id === "message-list") return slot(id);
    return null;
  };
  doc.querySelectorAll = function () { return []; };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";
  const timers = [];
  let nextTimer = 1;
  const storeData = opts.store || {};
  const localStorage = {
    getItem: function (k) { return Object.prototype.hasOwnProperty.call(storeData, k) ? storeData[k] : null; },
    setItem: function (k, v) { storeData[k] = String(v); },
    removeItem: function (k) { delete storeData[k]; },
  };
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: opts.lang || "zh", languages: [opts.lang || "zh"], userAgent: "node" },
    localStorage: localStorage,
    location: { pathname: "/", search: "", href: "http://localhost/" },
    setTimeout: function (fn, ms) { const id = nextTimer++; timers.push({ id: id, fn: fn, ms: ms }); return id; },
    clearTimeout: function (id) {
      const i = timers.findIndex(function (t) { return t.id === id; });
      if (i >= 0) timers.splice(i, 1);
    },
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function () { return Promise.reject(new Error("fetch stub")); },
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
    __reduce: false,
    __timers: timers,
    __store: storeData,
  };
  sandbox.__runTimers = function () {
    let n = 0;
    while (timers.length) {
      const t = timers.shift();
      t.fn();
      n += 1;
      if (n > 400) throw new Error("timer runaway");
    }
    return n;
  };
  const win = {
    document: doc,
    navigator: sandbox.navigator,
    localStorage: localStorage,
    location: sandbox.location,
    addEventListener: function () {},
    removeEventListener: function () {},
    matchMedia: function () { return { matches: !!sandbox.__reduce }; },
    requestAnimationFrame: sandbox.requestAnimationFrame,
    cancelAnimationFrame: sandbox.cancelAnimationFrame,
    setTimeout: sandbox.setTimeout,
    clearTimeout: sandbox.clearTimeout,
  };
  win.window = win;
  sandbox.window = win;
  vm.createContext(sandbox);
  function load(file) {
    vm.runInContext(fs.readFileSync(path.join(WEB, file), "utf8"), sandbox, { filename: file });
  }
  // index.html order (the slices the fold/narration paths touch).
  sandbox.UI_STRINGS = { en: JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings };
  load("marked.min.js");
  load("tool_text.js");
  load("app-core.js");
  load("tool_card.js");
  load("approval_float.js");
  load("app-chat.js");
  load("app-tools.js");
  load("activity.js");
  load("app-sessions.js");
  timers.length = 0;
  return {
    sandbox: sandbox,
    document: doc,
    messageList: slot("message-list"),
    store: storeData,
    reduce: function (on) { sandbox.__reduce = !!on; },
    runTimers: function () { return sandbox.__runTimers(); },
    // Append a live user turn opener (what selectSession/sendMessage does).
    userTurn: function (text, turnKey) {
      const u = doc.createElement("div");
      u.className = "msg user";
      if (turnKey) u.dataset.turnKey = turnKey;
      const b = doc.createElement("div");
      b.className = "bubble user";
      b.textContent = text || "goal";
      u.appendChild(b);
      slot("message-list").appendChild(u);
      return u;
    },
    // Feed one tool lifecycle pair through the shipped paths: activity event
    // first (like handleAgentEvent), then the card renderer/finisher.
    toolStart: function (callId, name, args, taskId) {
      const evt = { tool_call_id: callId, name: name, args: args || {}, task_id: taskId || "t1" };
      sandbox.CloseActivity.onEvent(Object.assign({ type: "tool_call_started" }, evt));
      return sandbox.renderToolCard(evt, true);
    },
    toolEnd: function (callId, name, status, output, taskId) {
      const evt = { tool_call_id: callId, name: name, status: status || "ok", output: output || "ok", task_id: taskId || "t1", args: {} };
      sandbox.CloseActivity.onEvent(Object.assign({ type: "tool_call_finished" }, evt));
      sandbox.handleToolFinished(evt);
      sandbox.__runTimers();
    },
  };
}

module.exports = { makeHarness: makeHarness, WEB: WEB };
