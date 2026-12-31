// v5.3.0 — Atelier one-click mission control (close-missions.js):
// Stop / Pause / Resume buttons on list rows and in the detail header, POST to
// /api/atelier/mission/<action>, disable while in flight, update status
// immediately, refresh from the ledger, and surface failures as a visible toast.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

function jsonResponse(body, status) {
  const code = status == null ? 200 : status;
  return Promise.resolve({
    ok: code < 400,
    status: code,
    json: function () { return Promise.resolve(body); },
  });
}

async function settle(n) {
  const rounds = n || 40;
  for (let i = 0; i < rounds; i += 1) await Promise.resolve();
}

function summary(id, goal, status) {
  return {
    id: id,
    goal: goal,
    workspace: "/tmp/ws",
    created_at: 1700000000,
    status: status,
    contracts_total: 2,
    contracts_landed: status === "landed" ? 2 : 1,
    contracts_blocked: 0,
    witnesses: 0,
    tokens_used: 100,
    budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 },
    event_count: 3,
    elapsed_secs: 10,
  };
}

function detailFor(id, goal, status) {
  return {
    ok: true,
    id: id,
    goal: goal,
    workspace: "/tmp/ws",
    created_at: 1700000000,
    status: status,
    budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 },
    tokens_used: 100,
    checks_run: 0,
    event_count: 3,
    elapsed_secs: 10,
    contracts_total: 0,
    contracts: [],
    witnesses: [],
    receipts: [],
    memory_proposals: [],
  };
}

function makeHarness(opts) {
  opts = opts || {};
  const doc = DOM.createDocument();
  doc.readyState = "complete";
  const els = {};
  function mk(id, tag) {
    const e = doc.createElement(tag || "div");
    e.setAttribute("id", id);
    els[id] = e;
    return e;
  }
  mk("atelier-panel", "aside").classList.add("hidden");
  mk("atelier-body", "div");
  mk("atelier-missions-toggle", "button").classList.add("hidden");
  mk("atelier-refresh", "button");
  mk("atelier-close", "button");
  mk("toast", "div").classList.add("hidden");
  mk("toast-msg", "span");
  mk("toast-close", "button");
  doc.getElementById = function (id) { return els[id] || null; };
  doc.querySelector = function () { return null; };
  doc.querySelectorAll = function () { return []; };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";
  let responder = opts.responder || function () { return Promise.reject(new Error("fetch stub")); };
  const calls = [];
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: opts.lang || "en", languages: [opts.lang || "en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/", hash: "" },
    setTimeout: function () { return 0; },
    clearTimeout: function () {},
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function (url, init) {
      calls.push({ url: String(url), init: init || {}, method: (init && init.method) || "GET" });
      return responder(String(url), init || {});
    },
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
  };
  const win = {
    document: doc,
    navigator: sandbox.navigator,
    localStorage: sandbox.localStorage,
    location: sandbox.location,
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
  load("i18n-core.js");
  load("app-core.js");
  load("close-missions.js");
  return {
    sandbox: sandbox,
    document: doc,
    els: els,
    calls: calls,
    M: sandbox.CloseMissions,
    t: sandbox.t,
    setResponder: function (fn) { responder = fn; },
    panel: els["atelier-panel"],
    bodyEl: els["atelier-body"],
    toast: els["toast"],
    toastMsg: els["toast-msg"],
  };
}

function rowsIn(h) {
  return h.bodyEl.querySelectorAll(".atelier-mission-row");
}
function rowById(h, id) {
  return rowsIn(h).find(function (r) { return r.getAttribute("data-mission-id") === id; });
}
function buttonIn(scope, action) {
  return scope.querySelectorAll("button").find(function (b) { return b.getAttribute("data-action") === action; });
}

test("list rows expose Stop / Pause by status and Stop one-clicks the API", async () => {
  const missions = [
    summary("m-aaa", "Ship stop control", "active"),
    summary("m-bbb", "Already landed", "landed"),
  ];
  const status = { "m-aaa": "active", "m-bbb": "landed" };
  let releasePost = null;
  let postBody = null;
  const h = makeHarness({
    responder: function (url, init) {
      const method = (init && init.method) || "GET";
      if (url.indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: missions.map(function (m) {
          return Object.assign({}, m, { status: status[m.id] });
        }) });
      }
      if (url.indexOf("/api/atelier/mission?") >= 0) {
        const id = decodeURIComponent(url.split("id=")[1]);
        return jsonResponse(detailFor(id, "Ship stop control", status[id]));
      }
      if (url.indexOf("/api/atelier/mission/stop") >= 0 && method === "POST") {
        postBody = JSON.parse(init.body || "{}");
        return new Promise(function (resolve) {
          releasePost = function () {
            status[postBody.id] = "stopped";
            resolve({
              ok: true, status: 200,
              json: function () {
                return Promise.resolve({
                  ok: true, id: postBody.id, action: "stop", changed: true, status: "stopped",
                  mission: summary(postBody.id, "Ship stop control", "stopped"),
                });
              },
            });
          };
        });
      }
      return jsonResponse({ ok: false, error: "unexpected", message: url }, 404);
    },
  });
  h.M.openDrawer();
  await settle();

  const activeRow = rowById(h, "m-aaa");
  assert.ok(activeRow, "active mission row rendered");
  assert.strictEqual(activeRow.tagName, "DIV", "row is a div so action buttons are not nested buttons");
  assert.strictEqual(activeRow.getAttribute("role"), "button");
  const stopBtn = buttonIn(activeRow, "stop");
  const pauseBtn = buttonIn(activeRow, "pause");
  assert.ok(stopBtn, "active row has a Stop button");
  assert.ok(pauseBtn, "active row has a Pause button");
  assert.ok(stopBtn.classList.contains("atelier-act-stop"), "Stop button carries the danger style class");
  assert.strictEqual(stopBtn.textContent, "Stop");
  assert.strictEqual(stopBtn.getAttribute("title"), h.t("atelier.action.stopTitle"));
  assert.strictEqual(pauseBtn.textContent, "Pause");
  const landedRow = rowById(h, "m-bbb");
  assert.strictEqual(landedRow.querySelectorAll(".atelier-mission-actions").length, 0, "landed row has no controls");

  // One click: POST fires immediately, every button for this mission disables.
  stopBtn.click();
  assert.strictEqual(h.M.state().controlPending["m-aaa"], "stop", "mission is marked pending");
  const posts = h.calls.filter(function (c) { return c.url.indexOf("/api/atelier/mission/stop") >= 0; });
  assert.strictEqual(posts.length, 1, "exactly one stop POST was sent");
  assert.strictEqual(posts[0].method, "POST");
  assert.deepStrictEqual(JSON.parse(posts[0].init.body), { id: "m-aaa" });

  const pendingRow = rowById(h, "m-aaa");
  const pendingStop = buttonIn(pendingRow, "stop");
  const pendingPause = buttonIn(pendingRow, "pause");
  assert.strictEqual(pendingStop.disabled, true, "Stop disabled while in flight");
  assert.strictEqual(pendingStop.getAttribute("disabled"), "disabled");
  assert.strictEqual(pendingStop.textContent, "Stopping...");
  assert.strictEqual(pendingStop.getAttribute("aria-busy"), "true");
  assert.strictEqual(pendingPause.disabled, true, "Pause for the same mission also disabled");
  assert.strictEqual(h.M.state().controlPending["m-aaa"], "stop");

  // A second click while pending must not send a duplicate request.
  pendingStop.click();
  pendingPause.click();
  assert.strictEqual(h.calls.filter(function (c) { return c.method === "POST"; }).length, 1, "duplicate click ignored");

  // Resolve the POST: status flips to stopped immediately, controls disappear.
  releasePost();
  await settle();
  assert.strictEqual(h.M.state().controlPending["m-aaa"], undefined, "pending cleared after success");
  const stoppedRow = rowById(h, "m-aaa");
  assert.strictEqual(stoppedRow.getAttribute("data-status"), "stopped");
  assert.strictEqual(stoppedRow.querySelectorAll(".atelier-mission-actions").length, 0, "no buttons remain on a stopped mission");
  const rowModel = h.M.state().missions.find(function (m) { return m.id === "m-aaa"; });
  assert.strictEqual(rowModel.status, "stopped");
  const postIndex = h.calls.findIndex(function (c) { return c.url.indexOf("/api/atelier/mission/stop") >= 0; });
  assert.ok(h.calls.slice(postIndex + 1).some(function (c) {
    return c.url.indexOf("/api/atelier/missions") >= 0 && c.method === "GET";
  }), "the list refreshes from the ledger after the action");
  assert.ok(h.toast.classList.contains("hidden"), "success shows no error toast");
});

test("detail header carries Stop and flips the status to stopped", async () => {
  const status = { "m-aaa": "active" };
  let releasePost = null;
  const h = makeHarness({
    responder: function (url, init) {
      const method = (init && init.method) || "GET";
      if (url.indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: [summary("m-aaa", "Ship stop control", status["m-aaa"])] });
      }
      if (url.indexOf("/api/atelier/mission?") >= 0) {
        const id = decodeURIComponent(url.split("id=")[1]);
        return jsonResponse(detailFor(id, "Ship stop control", status[id]));
      }
      if (url.indexOf("/api/atelier/mission/stop") >= 0 && method === "POST") {
        return new Promise(function (resolve) {
          releasePost = function () {
            status["m-aaa"] = "stopped";
            resolve({
              ok: true, status: 200,
              json: function () {
                return Promise.resolve({
                  ok: true, id: "m-aaa", action: "stop", changed: true, status: "stopped",
                  mission: summary("m-aaa", "Ship stop control", "stopped"),
                });
              },
            });
          };
        });
      }
      return jsonResponse({ ok: false, error: "unexpected", message: url }, 404);
    },
  });
  h.M.openDrawer();
  await settle();
  rowById(h, "m-aaa").click();
  await settle();
  assert.strictEqual(h.M.state().view, "detail");
  let detailStop = h.bodyEl.querySelectorAll(".atelier-act-stop")[0];
  assert.ok(detailStop, "detail header has a Stop button");
  assert.strictEqual(h.bodyEl.querySelector(".atelier-detail-goal").textContent, "Ship stop control");

  detailStop.click();
  const pendingStop = h.bodyEl.querySelectorAll(".atelier-act-stop")[0];
  assert.strictEqual(pendingStop.disabled, true, "detail Stop disabled while in flight");
  assert.strictEqual(pendingStop.textContent, "Stopping...");

  releasePost();
  await settle();
  assert.strictEqual(h.M.state().detail.status, "stopped");
  assert.strictEqual(h.bodyEl.querySelector(".atelier-detail-title-row .atelier-pill").getAttribute("data-status"), "stopped");
  assert.strictEqual(buttonIn(h.bodyEl, "stop"), undefined, "Stop button disappears once stopped");
  assert.ok(h.bodyEl.querySelector(".atelier-detail-goal"), "detail stays rendered (quiet refresh, no stuck loading)");
  assert.strictEqual(h.bodyEl.querySelector(".atelier-detail-goal").textContent, "Ship stop control");
  const detailGets = h.calls.filter(function (c) { return c.url.indexOf("/api/atelier/mission?id=m-aaa") >= 0; });
  assert.ok(detailGets.length >= 2, "detail is re-fetched from the ledger after the stop");
});

test("a failed action shows a visible error toast and re-enables the buttons", async () => {
  const status = { "m-aaa": "active" };
  let mode = "http";
  const h = makeHarness({
    responder: function (url, init) {
      const method = (init && init.method) || "GET";
      if (url.indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: [summary("m-aaa", "Ship stop control", status["m-aaa"])] });
      }
      if (url.indexOf("/api/atelier/mission?") >= 0) {
        return jsonResponse(detailFor("m-aaa", "Ship stop control", status["m-aaa"]));
      }
      if (url.indexOf("/api/atelier/mission/stop") >= 0 && method === "POST") {
        if (mode === "network") return Promise.reject(new Error("network down"));
        return jsonResponse({ ok: false, error: "ledger_error", message: "mission ledger could not be updated: disk full" }, 500);
      }
      return jsonResponse({ ok: false, error: "unexpected", message: url }, 404);
    },
  });
  h.M.openDrawer();
  await settle();
  buttonIn(rowById(h, "m-aaa"), "stop").click();
  await settle();

  assert.ok(!h.toast.classList.contains("hidden"), "error toast is visible");
  assert.ok(h.toast.classList.contains("err"), "toast uses the error style");
  assert.strictEqual(
    h.toastMsg.textContent,
    h.t("atelier.action.stopFailed", { err: "mission ledger could not be updated: disk full" })
  );
  assert.strictEqual(h.M.state().controlPending["m-aaa"], undefined, "pending cleared on failure");
  const row = rowById(h, "m-aaa");
  assert.strictEqual(row.getAttribute("data-status"), "active", "status unchanged after failure");
  const stopAgain = buttonIn(row, "stop");
  assert.strictEqual(stopAgain.disabled, false, "buttons are usable again after failure");
  assert.strictEqual(stopAgain.textContent, "Stop");

  // Network rejection also surfaces a readable toast.
  h.toast.classList.add("hidden");
  h.toastMsg.textContent = "";
  mode = "network";
  stopAgain.click();
  await settle();
  assert.ok(!h.toast.classList.contains("hidden"));
  assert.strictEqual(h.toastMsg.textContent, h.t("atelier.action.stopFailed", { err: "network down" }));
  assert.strictEqual(rowById(h, "m-aaa").getAttribute("data-status"), "active");
});

test("paused and legacy rows show the right controls; Resume posts and flips back to active", async () => {
  const status = { "m-paused": "paused", "m-legacy": "legacy", "m-active": "active", "m-stopped": "stopped", "m-blocked": "blocked" };
  const h = makeHarness({
    lang: "zh",
    responder: function (url, init) {
      const method = (init && init.method) || "GET";
      if (url.indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: Object.keys(status).map(function (id) {
          return summary(id, "任务 " + id, status[id]);
        }) });
      }
      if (url.indexOf("/api/atelier/mission?") >= 0) {
        return jsonResponse({ ok: false, error: "not_used" }, 404);
      }
      if (url.indexOf("/api/atelier/mission/resume") >= 0 && method === "POST") {
        const body = JSON.parse(init.body || "{}");
        status[body.id] = "active";
        return jsonResponse({
          ok: true, id: body.id, action: "resume", changed: true, status: "active",
          mission: summary(body.id, "任务 " + body.id, "active"),
        });
      }
      return jsonResponse({ ok: false, error: "unexpected", message: url }, 404);
    },
  });
  h.M.openDrawer();
  await settle();

  const paused = rowById(h, "m-paused");
  assert.ok(buttonIn(paused, "stop"), "paused row has Stop");
  assert.ok(buttonIn(paused, "resume"), "paused row has Resume");
  assert.strictEqual(buttonIn(paused, "pause"), undefined, "paused row has no Pause");
  assert.strictEqual(buttonIn(paused, "stop").textContent, "停止");
  assert.strictEqual(buttonIn(paused, "resume").textContent, "继续");

  const legacy = rowById(h, "m-legacy");
  assert.ok(buttonIn(legacy, "stop"), "legacy row has Stop");
  assert.strictEqual(buttonIn(legacy, "resume"), undefined);
  assert.strictEqual(buttonIn(legacy, "pause"), undefined);

  const active = rowById(h, "m-active");
  assert.strictEqual(buttonIn(active, "stop").textContent, "停止");
  assert.strictEqual(buttonIn(active, "pause").textContent, "暂停");
  assert.strictEqual(rowById(h, "m-stopped").querySelectorAll(".atelier-mission-actions").length, 0);
  assert.strictEqual(rowById(h, "m-blocked").querySelectorAll(".atelier-mission-actions").length, 0);

  buttonIn(paused, "resume").click();
  await settle();
  const posts = h.calls.filter(function (c) { return c.url.indexOf("/api/atelier/mission/resume") >= 0; });
  assert.strictEqual(posts.length, 1, "Resume posts exactly once");
  assert.deepStrictEqual(JSON.parse(posts[0].init.body), { id: "m-paused" });
  const nowActive = rowById(h, "m-paused");
  assert.strictEqual(nowActive.getAttribute("data-status"), "active");
  assert.ok(buttonIn(nowActive, "stop"), "active row keeps Stop");
  assert.strictEqual(buttonIn(nowActive, "resume"), undefined, "Resume gone after resuming");
  assert.strictEqual(buttonIn(nowActive, "pause").textContent, "暂停");
});

test("Chinese failure toast is localized", async () => {
  const h = makeHarness({
    lang: "zh",
    responder: function (url, init) {
      const method = (init && init.method) || "GET";
      if (url.indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: [summary("m-aaa", "任务", "active")] });
      }
      if (url.indexOf("/api/atelier/mission?") >= 0) return jsonResponse({ ok: false, error: "not_used" }, 404);
      if (url.indexOf("/api/atelier/mission/pause") >= 0 && method === "POST") {
        return jsonResponse({ ok: false, error: "invalid_state", message: "cannot pause right now" }, 409);
      }
      return jsonResponse({ ok: false, error: "unexpected", message: url }, 404);
    },
  });
  h.M.openDrawer();
  await settle();
  buttonIn(rowById(h, "m-aaa"), "pause").click();
  await settle();
  assert.ok(!h.toast.classList.contains("hidden"), "zh toast visible");
  assert.strictEqual(h.toastMsg.textContent, h.t("atelier.action.pauseFailed", { err: "cannot pause right now" }));
  assert.ok(h.toastMsg.textContent.indexOf("暂停任务失败") >= 0);
});

test("action i18n keys exist in both languages and en stays CJK-free", () => {
  const h = makeHarness();
  const en = h.sandbox.UI_STRINGS.en;
  const zh = h.sandbox.UI_STRINGS.zh;
  const cjk = /[\u3400-\u9fff\u3040-\u30ff\uac00-\ud7af\uff00-\uffef]/;
  [
    "atelier.action.stop", "atelier.action.pause", "atelier.action.resume",
    "atelier.action.stopping", "atelier.action.pausing", "atelier.action.resuming",
    "atelier.action.stopTitle", "atelier.action.pauseTitle", "atelier.action.resumeTitle",
    "atelier.action.stopFailed", "atelier.action.pauseFailed", "atelier.action.resumeFailed",
    "atelier.action.unknownError",
  ].forEach(function (k) {
    assert.strictEqual(typeof en[k], "string", "en missing " + k);
    assert.ok(en[k].length > 0, "en empty " + k);
    assert.ok(!cjk.test(en[k]), "en must stay ASCII: " + k + " = " + en[k]);
    assert.strictEqual(typeof zh[k], "string", "zh missing " + k);
    assert.ok(zh[k].length > 0, "zh empty " + k);
    assert.ok(cjk.test(zh[k]), "zh should be translated: " + k + " = " + zh[k]);
  });
  assert.ok(en["atelier.action.stopFailed"].indexOf("{err}") >= 0);
  assert.ok(zh["atelier.action.stopFailed"].indexOf("{err}") >= 0);
});
