// v5.3.0 — Atelier main-stage mission cards:
// 1. clicking a mission card on the main stage opens that mission's detail in
//    the ledger (the old onSelect reloaded the list and dropped the detail);
// 2. list rows expose data-status + a proportional progress fill;
// 3. stage cards carry the one-click Stop button and update in place;
// 4. the Atelier layout resolves from the design formulas (U=8px spacing,
//    T(k) type scale, R(k) radius, 12-column grid, docked ledger width).
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");
const CSS = fs.readFileSync(path.join(WEB, "style.css"), "utf8");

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

function summary(id, goal, status, landed, total) {
  return {
    id: id, goal: goal, workspace: "/tmp/ws", created_at: 1700000000, status: status,
    contracts_total: total, contracts_landed: landed, contracts_blocked: 0,
    witnesses: 1, tokens_used: 100, budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 },
    event_count: 3, elapsed_secs: 10,
  };
}

function detailFor(id, goal, status) {
  return {
    ok: true, id: id, goal: goal, workspace: "/tmp/ws", created_at: 1700000000, status: status,
    budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 }, tokens_used: 100,
    checks_run: 0, event_count: 3, elapsed_secs: 10, contracts_total: 0, contracts: [],
    witnesses: [], receipts: [], memory_proposals: [],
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
  mk("stage", "main");
  mk("empty-state-a", "div");
  mk("dialogue", "div").classList.add("hidden");
  mk("welcome-tail", "div");
  mk("chat-title", "span");
  const input = mk("task-input", "textarea");
  input.placeholder = "";
  input.focus = function () {};
  mk("atelier-stage", "section").classList.add("hidden");
  mk("atelier-stage-missions", "div");
  mk("atelier-stage-count", "span");
  [
    "atelier-stage-welcome", "atelier-stage-subtitle", "atelier-stage-new-btn",
    "atelier-stage-ledger-btn", "atelier-stage-exit-btn", "atelier-stage-form-title",
    "atelier-stage-form-desc", "atelier-stage-focus-btn", "atelier-stage-list-title",
    "atelier-stage-eyebrow", "atelier-stage-list-sub", "atelier-head-sub",
  ].forEach(function (id) { mk(id, "div"); });
  const brand = doc.createElement("div");
  brand.className = "brand-mark";
  brand.textContent = "Close Agent";
  doc.getElementById = function (id) { return els[id] || null; };
  doc.querySelector = function (sel) { return sel === ".brand-mark" ? brand : null; };
  doc.querySelectorAll = function () { return []; };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";
  const missions = opts.missions || [
    summary("m-aaa", "Stage mission", "active", 1, 4),
    summary("m-bbb", "Paused mission", "paused", 2, 4),
  ];
  const status = {};
  missions.forEach(function (m) { status[m.id] = m.status; });
  const calls = [];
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
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
    fetch: function (url, init) {
      init = init || {};
      const method = init.method || "GET";
      calls.push({ url: String(url), init: init, method: method });
      if (String(url).indexOf("/api/atelier/missions") >= 0) {
        return jsonResponse({ ok: true, missions: missions.map(function (m) {
          return Object.assign({}, m, { status: status[m.id] });
        }) });
      }
      if (String(url).indexOf("/api/atelier/mission?") >= 0) {
        const id = decodeURIComponent(String(url).split("id=")[1]);
        const row = missions.find(function (m) { return m.id === id; });
        return jsonResponse(detailFor(id, row ? row.goal : id, status[id]));
      }
      if (String(url).indexOf("/api/atelier/mission/stop") >= 0 && method === "POST") {
        const body = JSON.parse(init.body || "{}");
        status[body.id] = "stopped";
        const row = missions.find(function (m) { return m.id === body.id; });
        return jsonResponse({
          ok: true, id: body.id, action: "stop", changed: true, status: "stopped",
          mission: Object.assign({}, row, { status: "stopped" }),
        });
      }
      return jsonResponse({ ok: false, error: "unexpected", message: String(url) }, 404);
    },
  };
  const win = {
    document: doc, navigator: sandbox.navigator, localStorage: sandbox.localStorage,
    location: sandbox.location, addEventListener: function () {}, removeEventListener: function () {},
    matchMedia: function () { return { matches: false }; },
    setTimeout: sandbox.setTimeout, clearTimeout: sandbox.clearTimeout,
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
    sandbox: sandbox, doc: doc, els: els, calls: calls, M: sandbox.CloseMissions,
    t: sandbox.t, stageHost: els["atelier-stage-missions"], bodyEl: els["atelier-body"],
    status: status, missions: missions,
  };
}

test("clicking a mission card on the main stage opens that mission's detail", async () => {
  const h = makeHarness();
  await h.M.enterAtelierStage({ drawer: "open", focusComposer: false });
  await settle();
  assert.ok(h.M.isStageActive(), "Atelier stage mode active");
  const stageRows = h.stageHost.querySelectorAll(".atelier-mission-row");
  assert.strictEqual(stageRows.length, 2, "two mission cards on the main stage");
  assert.ok(!stageRows[0].classList.contains("is-selected"));

  // Regression: this click used to call openDrawerPanel(), whose loadList()
  // bumped state.seq and reset view to list, silently dropping the detail.
  stageRows[0].click();
  await settle();
  const st = h.M.state();
  assert.strictEqual(st.view, "detail", "stage card click switches the ledger to detail");
  assert.strictEqual(st.selectedId, "m-aaa");
  assert.ok(st.detail && st.detail.id === "m-aaa", "detail payload for the clicked mission loaded");
  assert.ok(h.calls.some(function (c) { return c.url.indexOf("/api/atelier/mission?id=m-aaa") >= 0; }));
  assert.ok(!h.els["atelier-panel"].classList.contains("hidden"), "ledger drawer is visible");
  assert.strictEqual(h.bodyEl.querySelector(".atelier-detail-goal").textContent, "Stage mission");
  assert.ok(h.bodyEl.querySelector(".atelier-detail-actions .atelier-act-stop"), "detail offers Stop");

  const selected = h.stageHost.querySelectorAll(".atelier-mission-row")[0];
  assert.ok(selected.classList.contains("is-selected"), "stage card keeps the selected highlight");
  assert.strictEqual(selected.getAttribute("data-status"), "active");
  assert.strictEqual(selected.querySelector(".atelier-mission-progress-fill").style.width, "25%", "1/4 contracts = 25%");
  const pauseLine = h.stageHost.querySelectorAll(".atelier-mission-row")[1].querySelector(".atelier-mission-progress-fill");
  assert.strictEqual(pauseLine.style.width, "50%", "2/4 contracts = 50%");
});

test("stage cards carry a working Stop button that updates the card in place", async () => {
  const h = makeHarness();
  await h.M.enterAtelierStage({ drawer: "open", focusComposer: false });
  await settle();
  const first = h.stageHost.querySelectorAll(".atelier-mission-row")[0];
  assert.strictEqual(first.getAttribute("data-mission-id"), "m-aaa");
  const stop = first.querySelectorAll("button").find(function (b) { return b.getAttribute("data-action") === "stop"; });
  assert.ok(stop, "stage card exposes Stop");
  assert.ok(stop.classList.contains("atelier-act-stop"));
  assert.strictEqual(stop.textContent, "Stop");
  const pause = first.querySelectorAll("button").find(function (b) { return b.getAttribute("data-action") === "pause"; });
  assert.ok(pause, "stage card exposes Pause for an active mission");

  stop.click();
  await settle();
  const posts = h.calls.filter(function (c) { return c.url.indexOf("/api/atelier/mission/stop") >= 0; });
  assert.strictEqual(posts.length, 1, "one stop POST from the stage card");
  assert.strictEqual(posts[0].method, "POST");
  assert.deepStrictEqual(JSON.parse(posts[0].init.body), { id: "m-aaa" });
  const updated = h.stageHost.querySelectorAll(".atelier-mission-row")[0];
  assert.strictEqual(updated.getAttribute("data-status"), "stopped", "stage card updates to stopped");
  assert.strictEqual(updated.querySelectorAll(".atelier-mission-actions").length, 0, "stage controls disappear once stopped");
  const model = h.M.state().missions.find(function (m) { return m.id === "m-aaa"; });
  assert.strictEqual(model.status, "stopped");
});

test("list rows expose status and proportional progress for every mission", () => {
  const h = makeHarness();
  const box = h.doc.createElement("div");
  h.M.renderList(box, [
    summary("m-zero", "No contracts", "active", 0, 0),
    summary("m-half", "Half done", "active", 2, 4),
    summary("m-all", "All done", "landed", 3, 3),
    summary("m-blocked", "Blocked", "blocked", 1, 3),
  ], {});
  const rows = box.querySelectorAll(".atelier-mission-row");
  assert.strictEqual(rows.length, 4);
  const widths = rows.map(function (r) { return r.querySelector(".atelier-mission-progress-fill").style.width; });
  assert.deepStrictEqual(widths, ["0%", "50%", "100%", "33%"]);
  assert.deepStrictEqual(rows.map(function (r) { return r.getAttribute("data-status"); }), ["active", "active", "landed", "blocked"]);
  rows.forEach(function (r) {
    assert.strictEqual(r.tagName, "DIV");
    assert.strictEqual(r.getAttribute("role"), "button");
    assert.strictEqual(r.getAttribute("tabindex"), "0");
    assert.strictEqual(r.querySelector(".atelier-mission-progress").getAttribute("aria-hidden"), "true");
  });
  // Terminal statuses carry no control buttons; active rows do.
  assert.ok(rows[0].querySelectorAll(".atelier-act-stop").length === 1);
  assert.ok(rows[2].querySelectorAll(".atelier-mission-actions").length === 0);
  assert.ok(rows[3].querySelectorAll(".atelier-mission-actions").length === 0);
});

test("Atelier layout resolves from the v5.3.0 design formulas and docked ledger", () => {
  const at = CSS.slice(CSS.indexOf("/* ===== v5.3.0 Atelier design system"), CSS.indexOf("/* v5.2.1: the selection highlight"));
  assert.ok(at.length > 1000, "Atelier design block present");
  // U = 8px spacing scale S(n) = n*U.
  ["--at-s1: 8px", "--at-s2: 16px", "--at-s3: 24px", "--at-s4: 32px", "--at-s5: 40px", "--at-s6: 48px"].forEach(function (tok) {
    assert.ok(at.indexOf(tok) >= 0, "spacing token missing: " + tok);
  });
  // T(k) = round(12 * 1.25^k * 2) / 2.
  ["--at-fs-0: 12px", "--at-fs-1: 15px", "--at-fs-2: 18.5px", "--at-fs-3: 23.5px", "--at-fs-4: 29.5px"].forEach(function (tok) {
    assert.ok(at.indexOf(tok) >= 0, "type token missing: " + tok);
  });
  // R(k) = 4k controls 8 / cards 12 / sheets 16, gutter S2 = 16.
  ["--at-r-ctl: 8px", "--at-r-card: 12px", "--at-r-sheet: 16px", "--at-gutter: 16px"].forEach(function (tok) {
    assert.ok(at.indexOf(tok) >= 0, "radius/gutter token missing: " + tok);
  });
  // Ledger dock width L(v): 432 default, 496 >= 1360, 384 <= 1180.
  assert.ok(at.indexOf("--at-ledger-w: 432px") >= 0, "default ledger width 432");
  assert.ok(/@media \(min-width: 1360px\)[\s\S]*?--at-ledger-w: 496px; --at-stage-pad-x: 32px/.test(at), "wide ledger 496 + padding 32");
  assert.ok(/@media \(max-width: 1180px\)[\s\S]*?--at-ledger-w: 384px; --at-stage-pad-x: 16px; --at-stage-pad-y: 24px/.test(at), "narrow ledger 384 + padding 16/24");
  // The workbench reserves the ledger column; the panel docks into it.
  assert.ok(/body\.atelier-open #workbench \{[\s\S]*?margin-right: var\(--at-ledger-w\);/.test(at), "workbench reserves the ledger width");
  assert.ok(/#atelier-panel \{[\s\S]*?position: fixed; top: var\(--topbar-h\); right: 0; bottom: 0;/.test(at), "panel docks below the top bar");
  assert.ok(/#atelier-panel \{[\s\S]*?width: var\(--at-ledger-w\);/.test(at), "panel width is the ledger width");
  assert.ok(!/margin-right: 560px/.test(at), "old overlay width override removed");
  // 12-column stage grid with S2 gutter and S3 row rhythm; children span all 12 columns.
  assert.ok(/#atelier-stage \{[\s\S]*?display: grid; grid-template-columns: repeat\(12, minmax\(0, 1fr\)\);/.test(at), "12-column stage grid");
  assert.ok(/column-gap: var\(--at-gutter\); row-gap: var\(--at-s3\);/.test(at), "stage rhythm uses gutter 16 / row 24");
  assert.ok(/#atelier-stage > \* \{ grid-column: 1 \/ -1; min-width: 0; \}/.test(at), "direct stage children span all columns");
  assert.ok(/#atelier-stage \{[\s\S]*?flex: 1 1 auto;[\s\S]*?overflow-y: auto;/.test(at), "stage scrolls inside its column");
  assert.ok(/\.atelier-grid \{ display: grid; grid-template-columns: minmax\(0, 1fr\); gap: var\(--at-s2\); \}/.test(at), "contract cards use a single column");
  // Mission control styling lives inside the Atelier system.
  assert.ok(/\.atelier-act-stop \{[\s\S]*?border-color: var\(--err\); color: var\(--err\);/.test(at), "Stop button uses the error color");
  assert.ok(/\.atelier-act-stop::before \{[\s\S]*?width: 8px; height: 8px; border-radius: 2px;/.test(at), "Stop glyph is an 8px square");
  assert.ok(at.indexOf(".atelier-detail-actions") >= 0, "detail action row styled");
});

test("new Atelier workspace labels exist in both dictionaries", () => {
  const h = makeHarness();
  const en = h.sandbox.UI_STRINGS.en;
  const zh = h.sandbox.UI_STRINGS.zh;
  const cjk = /[\u3400-\u9fff\u3040-\u30ff\uac00-\ud7af\uff00-\uffef]/;
  ["atelier.stage.eyebrow", "atelier.stage.listSub", "atelier.panel.sub"].forEach(function (k) {
    assert.strictEqual(typeof en[k], "string", "en missing " + k);
    assert.ok(en[k].length > 0 && !cjk.test(en[k]), "en must be ASCII: " + k);
    assert.strictEqual(typeof zh[k], "string", "zh missing " + k);
    assert.ok(cjk.test(zh[k]), "zh must carry Chinese: " + k);
  });
  assert.strictEqual(en["atelier.stage.eyebrow"], "Atelier workspace");
  assert.strictEqual(zh["atelier.stage.eyebrow"], "Atelier 工作台");
});
