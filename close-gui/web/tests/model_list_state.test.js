// v5.3.0 — model list state (app-chat.js):
// 1. the active-model card rebuilds when its shape flips between a profile and
//    the empty state (no stale Edit button, Add appears immediately);
// 2. the top-bar popover is rendered from two caches through one renderer, so
//    out-of-order /api/profiles and /api/models replies keep both halves and
//    re-opening never duplicates detection rows;
// 3. an older /api/profiles reply cannot overwrite the newer model manager list;
// 4. app-chat.js no longer carries raw NUL/control bytes (the old
//    modelNameProblem regex made the file binary to grep/diff).
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

async function settle(n) {
  const rounds = n || 24;
  for (let i = 0; i < rounds; i += 1) await Promise.resolve();
}

function makeHarness(opts) {
  opts = opts || {};
  const doc = DOM.createDocument();
  doc.readyState = "complete";
  const els = {};
  function idOf(id) {
    if (!els[id]) {
      const el = doc.createElement(id.indexOf("set-") === 0 || id === "model-discover-filter" ? "input" : "div");
      el.setAttribute("id", id);
      el.value = "";
      el.focus = function () {};
      el.blur = function () {};
      el.scrollIntoView = function () {};
      el.style = {};
      els[id] = el;
    }
    return els[id];
  }
  doc.getElementById = idOf;
  doc.querySelector = function (sel) { return doc.body.querySelector(sel); };
  doc.querySelectorAll = function (sel) { return doc.body.querySelectorAll(sel); };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";
  [
    "profile-manage-list", "model-active-card", "model-discovered-list",
    "profile-popover", "profile-list", "profile-text",
    "toast", "toast-msg", "toast-close",
  ].forEach(function (id) { doc.body.appendChild(idOf(id)); });
  idOf("profile-popover").classList.add("hidden");

  const state = {
    profiles: [
      { name: "alpha", model: "alpha-model", vendor: "custom", base_url: "https://api.example.com/v1", context_window: 100000, wire_api: "openai" },
      { name: "beta", model: "beta-model", vendor: "custom", base_url: "https://api.other.com/v1", context_window: 250000, wire_api: "openai" },
    ],
    active: "alpha",
    fetchHandler: null,
  };
  function answer(status, body) {
    return { ok: status < 400, status: status, json: function () { return Promise.resolve(body); } };
  }
  const calls = [];
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: opts.lang || "en", languages: [opts.lang || "en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/" },
    setTimeout: function () { return 0; },
    clearTimeout: function () {},
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
  };
  sandbox.fetch = function (url, init) {
    const u = String(url);
    calls.push({ url: u, init: init || {} });
    if (typeof state.fetchHandler === "function") return state.fetchHandler(u, init || {});
    if (u.indexOf("/api/profiles") !== -1) {
      return Promise.resolve(answer(200, { ok: true, profiles: JSON.parse(JSON.stringify(state.profiles)), active: state.active }));
    }
    if (u.indexOf("/api/models") !== -1) return Promise.resolve(answer(200, { ok: true, sources: [] }));
    return Promise.resolve(answer(200, { ok: true }));
  };
  const win = {
    document: doc,
    navigator: sandbox.navigator,
    localStorage: sandbox.localStorage,
    location: sandbox.location,
    addEventListener: function () {},
    removeEventListener: function () {},
    matchMedia: function () { return { matches: false }; },
    requestAnimationFrame: sandbox.requestAnimationFrame,
    cancelAnimationFrame: sandbox.cancelAnimationFrame,
    setTimeout: sandbox.setTimeout,
    clearTimeout: sandbox.clearTimeout,
    fetch: sandbox.fetch,
  };
  sandbox.guardRepeat = function (fn) { return fn; };
  win.window = win;
  sandbox.window = win;
  vm.createContext(sandbox);
  function load(file) {
    vm.runInContext(fs.readFileSync(path.join(WEB, file), "utf8"), sandbox, { filename: file });
  }
  sandbox.UI_STRINGS = { en: JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings };
  load("tool_text.js");
  load("app-core.js");
  load("approval_float.js");
  load("app-chat.js");
  return {
    sandbox: sandbox,
    doc: doc,
    state: state,
    calls: calls,
    el: idOf,
  };
}

function pendingFetch(h) {
  const pending = [];
  h.state.fetchHandler = function (url, init) {
    return new Promise(function (resolve) {
      pending.push({ url: String(url), init: init || {}, resolve: resolve });
    });
  };
  return pending;
}

function resolvePending(pending, needle, body, status) {
  const code = status == null ? 200 : status;
  const i = pending.findIndex(function (p) { return p.url.indexOf(needle) !== -1; });
  assert.ok(i >= 0, "expected a pending request for " + needle + "; saw " + JSON.stringify(pending.map(function (p) { return p.url; })));
  const p = pending.splice(i, 1)[0];
  p.resolve({ ok: code < 400, status: code, json: function () { return Promise.resolve(body); } });
}

function popoverCounts(h) {
  const list = h.el("profile-list");
  const rows = list.querySelectorAll(".popover-row");
  return {
    profiles: rows.filter(function (r) { return !r.classList.contains("popover-detect-row"); }).length,
    detected: rows.filter(function (r) { return r.classList.contains("popover-detect-row"); }).length,
    headers: list.querySelectorAll(".popover-detect-header").length,
    vendors: list.querySelectorAll(".popover-vendor-header").length,
    text: list.textContent,
  };
}

test("active-model card rebuilds when profiles go active -> empty -> active", () => {
  const h = makeHarness();
  const s = h.sandbox;
  const card = h.el("model-active-card");

  s.applyProfilesToManageList({ profiles: JSON.parse(JSON.stringify(h.state.profiles)), active: "alpha" });
  assert.ok(!card.classList.contains("empty"), "active card has no empty class");
  assert.strictEqual(card.querySelector(".model-active-name").textContent, "alpha");
  assert.ok(card.querySelector(".model-active-edit"), "Edit button present when a profile is active");
  assert.strictEqual(card.querySelector(".model-active-add"), null, "no Add button while active");
  assert.strictEqual(card.querySelector(".model-active-edit").textContent, h.sandbox.t("models.edit"));

  // Delete the last profile: the stale Edit button must disappear and Add appear.
  s.applyProfilesToManageList({ profiles: [], active: "" });
  assert.ok(card.classList.contains("empty"), "empty shape gets the empty class");
  assert.strictEqual(card.querySelector(".model-active-edit"), null, "stale Edit button removed");
  assert.ok(card.querySelector(".model-active-add"), "Add button present in the empty state");
  assert.strictEqual(card.querySelector(".model-active-name").textContent, s.t("models.none"));
  assert.strictEqual(card.querySelector(".model-active-meta").textContent, s.t("models.none.sub"));
  assert.strictEqual(card.querySelector(".model-active-add").textContent, s.t("models.add"));
  const list = h.el("profile-manage-list");
  assert.strictEqual(list.querySelectorAll(".profile-manage-row").length, 0, "old profile rows removed");
  assert.ok(list.querySelector(".model-manager-empty"), "profile manager shows its empty state");

  // Add a profile back: Edit returns, Add is gone, and the row list is rebuilt.
  s.applyProfilesToManageList({ profiles: JSON.parse(JSON.stringify(h.state.profiles)), active: "beta" });
  assert.ok(!card.classList.contains("empty"));
  assert.strictEqual(card.querySelector(".model-active-add"), null);
  assert.ok(card.querySelector(".model-active-edit"), "Edit button returns with an active profile");
  assert.strictEqual(card.querySelector(".model-active-name").textContent, "beta");
  assert.strictEqual(list.querySelector(".model-manager-empty"), null, "empty state removed once profiles return");
  assert.strictEqual(list.querySelectorAll(".profile-manage-row").length, 2);

  // Both buttons act on fresh data: Edit opens the current active profile, Add opens a blank sheet.
  let opened = "unchanged";
  s.openModelModal = function (p) { opened = p; };
  card.querySelector(".model-active-edit").click();
  assert.ok(opened && opened.name === "beta", "Edit opens the current active profile");
  s.applyProfilesToManageList({ profiles: [], active: "" });
  card.querySelector(".model-active-add").click();
  assert.strictEqual(opened, null, "Add opens the new-model sheet");
});

test("popover keeps profiles and detected models when replies arrive in either order", async () => {
  for (const order of ["models-first", "profiles-first"]) {
    const h = makeHarness();
    const s = h.sandbox;
    const pending = pendingFetch(h);
    const profilesBody = {
      ok: true,
      profiles: [
        { name: "alpha", model: "alpha-model", vendor: "custom", base_url: "https://api.example.com/v1" },
      ],
      active: "alpha",
      active_model: "alpha-model",
    };
    const modelsBody = {
      ok: true,
      sources: [
        { name: "Endpoint A", base_url: "https://api.example.com/v1", models: ["m-one", "m-two"] },
      ],
    };
    s.toggleProfilePopover();
    assert.strictEqual(pending.length, 2, "opening fetches both /api/profiles and /api/models");
    if (order === "models-first") {
      resolvePending(pending, "/api/models", modelsBody);
      await settle();
      resolvePending(pending, "/api/profiles", profilesBody);
      await settle();
    } else {
      resolvePending(pending, "/api/profiles", profilesBody);
      await settle();
      resolvePending(pending, "/api/models", modelsBody);
      await settle();
    }
    let counts = popoverCounts(h);
    assert.strictEqual(counts.profiles, 1, order + ": saved profile row survives");
    assert.strictEqual(counts.detected, 2, order + ": detected models survive");
    assert.strictEqual(counts.headers, 1, order + ": one detection header");
    assert.strictEqual(counts.vendors, 1, order + ": one vendor header");
    assert.ok(counts.text.indexOf("Endpoint A") >= 0);
    assert.ok(counts.text.indexOf("m-one") >= 0);
    assert.ok(!h.el("profile-popover").classList.contains("hidden"));

    // Close and reopen: the next pair of replies must replace, never append twice.
    s.toggleProfilePopover();
    assert.ok(h.el("profile-popover").classList.contains("hidden"), "second toggle closes the popover");
    s.toggleProfilePopover();
    assert.strictEqual(pending.length, 2, "reopening refreshes both requests");
    resolvePending(pending, "/api/models", modelsBody);
    await settle();
    resolvePending(pending, "/api/profiles", profilesBody);
    await settle();
    counts = popoverCounts(h);
    assert.strictEqual(counts.profiles, 1, order + ": no duplicated profile rows after reopen");
    assert.strictEqual(counts.detected, 2, order + ": no duplicated detection rows after reopen");
    assert.strictEqual(counts.headers, 1, order + ": detection header not duplicated after reopen");
  }
});

test("a stale /api/profiles reply cannot overwrite the newer model manager list", async () => {
  const h = makeHarness();
  const s = h.sandbox;
  const pending = pendingFetch(h);
  s.renderProfileManage();
  s.renderProfileManage();
  assert.strictEqual(pending.length, 2, "two /api/profiles requests in flight");
  // The second (newer) request answers first with beta active.
  const newer = pending.splice(1, 1)[0];
  newer.resolve({
    ok: true,
    status: 200,
    json: function () {
      return Promise.resolve({
        ok: true,
        active: "beta",
        profiles: [
          { name: "beta", model: "beta-model", vendor: "custom", base_url: "https://api.other.com/v1" },
        ],
      });
    },
  });
  await settle();
  const list = h.el("profile-manage-list");
  let rows = list.querySelectorAll(".profile-manage-row");
  assert.strictEqual(rows.length, 1);
  assert.strictEqual(rows[0].dataset.profileName, "beta");
  assert.ok(rows[0].classList.contains("active"));

  // The first (older) request answers last with alpha: it must be ignored.
  const older = pending.splice(0, 1)[0];
  older.resolve({
    ok: true,
    status: 200,
    json: function () {
      return Promise.resolve({
        ok: true,
        active: "alpha",
        profiles: [
          { name: "alpha", model: "alpha-model", vendor: "custom", base_url: "https://api.example.com/v1" },
        ],
      });
    },
  });
  await settle();
  rows = list.querySelectorAll(".profile-manage-row");
  assert.strictEqual(rows.length, 1, "stale reply must not replace the list");
  assert.strictEqual(rows[0].dataset.profileName, "beta");
  assert.ok(rows[0].classList.contains("active"), "beta stays the active row");
});

test("app-chat.js carries no raw NUL or control bytes", () => {
  const buf = fs.readFileSync(path.join(WEB, "app-chat.js"));
  const badByte = [];
  for (let i = 0; i < buf.length; i += 1) {
    const b = buf[i];
    if (b === 0 || b === 0x7f || (b >= 0x01 && b <= 0x08) || b === 0x0b || b === 0x0c || (b >= 0x0e && b <= 0x1f)) {
      badByte.push({ offset: i, byte: b });
      if (badByte.length >= 5) break;
    }
  }
  assert.deepStrictEqual(badByte, [], "app-chat.js must not contain raw control bytes");
  const src = buf.toString("utf8");
  assert.ok(src.indexOf("\\u0000") >= 0, "modelNameProblem uses the escaped control range");
  assert.ok(src.indexOf("modelNameProblem") >= 0);
});
