// v5.2.1 — model settings save + selection highlight stability.
//
// 1. Editing a model's display name submits a real rename; the saved name
//    survives a reload of the profiles list.
// 2. Empty / conflicting names show a visible error and never report a fake
//    save.
// 3. Selecting a model updates the existing row nodes in place (the node under
//    the pointer is not replaced, so its highlight cannot twitch), and the
//    stylesheet's hover rules never repaint an .active row transparent.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

function settle() {
  let p = Promise.resolve();
  for (let i = 0; i < 6; i += 1) p = p.then(function () { return Promise.resolve(); });
  return p;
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
  ["profile-manage-list", "model-active-card", "model-discovered-list", "toast", "toast-msg", "toast-close"].forEach(function (id) {
    doc.body.appendChild(idOf(id));
  });

  const timers = [];
  let seq = 1;
  const state = opts.state || {
    profiles: [
      { name: "alpha", model: "alpha-model", vendor: "custom", base_url: "https://api.example.com/v1", context_window: 100000, wire_api: "openai" },
      { name: "beta", model: "beta-model", vendor: "custom", base_url: "https://api.other.com/v1", context_window: 250000, wire_api: "openai" },
    ],
    active: "alpha",
    posts: [],
    failNext: null,
  };
  function answer(status, body) {
    return Promise.resolve({ ok: status < 400, status: status, json: function () { return Promise.resolve(body); } });
  }
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: opts.lang || "en", languages: [opts.lang || "en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/" },
    setTimeout: function (fn, ms) { const id = seq++; timers.push({ id: id, fn: fn, ms: ms }); return id; },
    clearTimeout: function (id) { const i = timers.findIndex(function (t) { return t.id === id; }); if (i >= 0) timers.splice(i, 1); },
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    alert: function () {},
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
  };
  sandbox.fetch = function (url, o) {
    const u = String(url);
    o = o || {};
    if (u.indexOf("/api/profiles") !== -1) {
      if (o.method === "POST") {
        const body = JSON.parse(o.body || "{}");
        state.posts.push(body);
        if (state.failNext) {
          const f = state.failNext;
          state.failNext = null;
          return answer(f.status || 409, f.body);
        }
        const p = body.profile || {};
        if (body.action === "add") {
          const old = p.rename_from;
          if (old && old !== p.name && state.profiles.some(function (x) { return x.name === p.name; })) {
            return answer(409, { ok: false, error: "name_conflict", message: "a model named '" + p.name + "' already exists" });
          }
          const idx = state.profiles.findIndex(function (x) { return x.name === (old || p.name); });
          const merged = Object.assign({}, idx >= 0 ? state.profiles[idx] : {}, p);
          delete merged.rename_from;
          if (idx >= 0) state.profiles[idx] = merged; else state.profiles.push(merged);
          if (old && state.active === old) state.active = p.name;
          if (!old) state.active = p.name;
        }
        return answer(200, { ok: true, profiles: JSON.parse(JSON.stringify(state.profiles)), active: state.active });
      }
      return answer(200, { ok: true, profiles: JSON.parse(JSON.stringify(state.profiles)), active: state.active });
    }
    if (u.indexOf("/api/profile/active") !== -1) {
      const body = JSON.parse(o.body || "{}");
      if (state.profiles.some(function (x) { return x.name === body.name; })) state.active = body.name;
      return answer(200, { ok: true });
    }
    return answer(200, { ok: true });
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
  // guardRepeat lives in app-shell.js; the row builder only needs its
  // pass-through shape (repeat-guard wraps the delete confirmation).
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
  timers.length = 0;
  return { sandbox: sandbox, doc: doc, state: state, el: idOf, load: load, timers: timers };
}

test("editing a model name submits a rename and the new name survives a reload", async () => {
  const h = makeHarness();
  const s = h.sandbox;
  s.MODEL_EDIT_NAME = "alpha";
  h.el("set-model-name").value = "alpha-renamed";
  h.el("set-model").value = "alpha-model";
  h.el("set-base-url").value = "https://api.example.com/v1";
  h.el("set-api-key").value = "";
  s.addProfile();
  await settle();

  const post = h.state.posts.find(function (b) { return b.action === "add"; });
  assert.ok(post, "the edit must POST a profile save");
  assert.strictEqual(post.profile.name, "alpha-renamed", "the typed name is submitted, not the old one");
  assert.strictEqual(post.profile.rename_from, "alpha", "the old name travels as rename_from");
  assert.deepStrictEqual(h.state.profiles.map(function (p) { return p.name; }), ["alpha-renamed", "beta"]);
  assert.strictEqual(h.state.active, "alpha-renamed");

  // Reload: a fresh page with the persisted store shows the new name.
  const h2 = makeHarness({ state: h.state });
  h2.sandbox.renderProfileManage();
  await settle();
  const rows = h2.el("profile-manage-list").querySelectorAll(".profile-manage-row");
  const names = rows.map(function (r) { return r.querySelector(".pm-name").textContent; });
  assert.ok(names.indexOf("alpha-renamed") !== -1, "the reloaded list shows the saved name: " + names);
  assert.ok(names.indexOf("alpha") === -1, "the old name is gone: " + names);
});

test("an empty or conflicting name shows a visible error and never reports a fake save", async () => {
  const h = makeHarness();
  const s = h.sandbox;
  s.MODEL_EDIT_NAME = "alpha";
  h.el("set-model-name").value = "   ";
  h.el("set-model").value = "alpha-model";
  h.el("set-base-url").value = "https://api.example.com/v1";
  s.addProfile();
  await settle();
  assert.strictEqual(h.state.posts.length, 0, "an empty name must not be sent");
  const toast = h.el("toast");
  assert.ok(!toast.classList.contains("hidden"), "the error toast is visible");
  assert.ok(/empty/i.test(h.el("toast-msg").textContent), "toast says why: " + h.el("toast-msg").textContent);

  // A conflict rejected by the backend must surface its message verbatim.
  h.el("set-model-name").value = "beta";
  h.state.failNext = { status: 409, body: { ok: false, error: "name_conflict", message: "a model named 'beta' already exists" } };
  s.addProfile();
  await settle();
  assert.ok(/already exists/.test(h.el("toast-msg").textContent), "conflict message is shown: " + h.el("toast-msg").textContent);
  assert.ok(!h.el("toast").classList.contains("hidden"), "the conflict toast stays visible");
  assert.deepStrictEqual(h.state.profiles.map(function (p) { return p.name; }), ["alpha", "beta"], "nothing was renamed");
});

test("selecting a model moves the active class on the same row nodes", async () => {
  const h = makeHarness();
  const s = h.sandbox;
  s.applyProfilesToManageList({ profiles: JSON.parse(JSON.stringify(h.state.profiles)), active: "alpha" });
  const list = h.el("profile-manage-list");
  const rows = list.querySelectorAll(".profile-manage-row");
  const byName = {};
  rows.forEach(function (r) { byName[r.dataset.profileName] = r; });
  assert.strictEqual(byName.alpha.classList.contains("active"), true);
  assert.strictEqual(byName.beta.classList.contains("active"), false);

  s.applyProfilesToManageList({ profiles: JSON.parse(JSON.stringify(h.state.profiles)), active: "beta" });
  const rows2 = list.querySelectorAll(".profile-manage-row");
  const byName2 = {};
  rows2.forEach(function (r) { byName2[r.dataset.profileName] = r; });
  assert.strictEqual(byName2.alpha, byName.alpha, "alpha keeps its DOM node (no rebuild)");
  assert.strictEqual(byName2.beta, byName.beta, "beta keeps its DOM node (no rebuild)");
  assert.strictEqual(byName2.alpha.classList.contains("active"), false);
  assert.strictEqual(byName2.beta.classList.contains("active"), true);
  assert.strictEqual(byName2.beta.querySelector(".pm-badge").style.display, "");
  assert.strictEqual(byName2.alpha.querySelector(".pm-badge").style.display, "none");

  // Re-rendering the same active state changes nothing at all.
  s.applyProfilesToManageList({ profiles: JSON.parse(JSON.stringify(h.state.profiles)), active: "beta" });
  const rows3 = list.querySelectorAll(".profile-manage-row");
  assert.strictEqual(rows3.length, 2);
  rows3.forEach(function (r, i) { assert.strictEqual(r, rows2[i], "unchanged list keeps every node"); });
});

test("clicking a discovered model chip toggles selected on the same node", () => {
  const h = makeHarness();
  const s = h.sandbox;
  s.DISCOVERED = { "m-one": { id: "m-one" }, "m-two": { id: "m-two" } };
  s.DISCOVERED_SELECTED = {};
  s.renderDiscoveredModels();
  const chips = h.el("model-discovered-list").querySelectorAll(".model-chip-pick");
  assert.strictEqual(chips.length, 2);
  const first = chips[0];
  first.click();
  assert.strictEqual(s.DISCOVERED_SELECTED["m-one"], true);
  const after = h.el("model-discovered-list").querySelectorAll(".model-chip-pick");
  assert.strictEqual(after[0], first, "the clicked chip keeps its node");
  assert.strictEqual(first.classList.contains("selected"), true);
  assert.strictEqual(after[1].classList.contains("selected"), false);
  first.click();
  assert.strictEqual(first.classList.contains("selected"), false);
});

test("hover rules never repaint a selected row: the last hover override excludes .active", () => {
  const css = fs.readFileSync(path.join(WEB, "style.css"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  function lastRule(selectorNeedle, prop) {
    let found = null;
    const re = /([^{}]+)\{([^{}]*)\}/g;
    let m;
    while ((m = re.exec(css))) {
      const sel = m[1].trim();
      const body = m[2];
      if (sel.indexOf(selectorNeedle) === -1) continue;
      if (body.indexOf(prop + ":") === -1) continue;
      found = { sel: sel, body: body };
    }
    return found;
  }
  const rowHover = lastRule(".profile-manage-row:hover", "background");
  assert.ok(rowHover, "the row hover background rule exists");
  assert.ok(
    /:not\(\.active\)/.test(rowHover.sel) || /\.active:hover/.test(rowHover.sel),
    "the last .profile-manage-row:hover background rule must exclude .active, got: " + rowHover.sel
  );
  const itemHover = lastRule(".row-item:hover", "background");
  assert.ok(itemHover && (/not\(\.active\)/.test(itemHover.sel) || /\.active:hover/.test(itemHover.sel)),
    "the last .row-item:hover background rule must exclude .active, got: " + (itemHover && itemHover.sel));
  const chipHover = lastRule(".model-chip-pick:hover", "color");
  assert.ok(chipHover && (/not\(\.selected\)/.test(chipHover.sel) || /\.selected:hover/.test(chipHover.sel)),
    "the last chip hover colour rule must exclude .selected, got: " + (chipHover && chipHover.sel));
  assert.ok(/html\[data-theme="dark"\] \.profile-manage-row\.active:hover/.test(css), "dark theme keeps the active background on hover");
  assert.ok(/\.profile-manage-row\.active,\s*\n\.profile-manage-row\.active:hover \{ background: var\(--accent-tint\); \}/.test(css),
    "the selected model row keeps the accent tint while hovered");
});

// v5.2.2 — opening the edit sheet for a saved model must not flash the
// Model name field at the top of the sheet. The legacy editProfileToForm()
// applied a .form-flash highlight to that row and removed it 1.3s later,
// which rendered as the model name lighting up and then fading out.
test("opening the edit sheet never flashes the Model name row", () => {
  const h = makeHarness();
  const s = h.sandbox;
  const input = h.el("set-model-name");
  const row = h.doc.createElement("div");
  row.className = "set-row";
  row.appendChild(input);
  h.doc.body.appendChild(row);
  const profile = {
    name: "alpha", model: "alpha-model", base_url: "https://api.example.com/v1",
    context_window: 100000, wire_api: "openai", api_key: "sk-a",
  };
  s.openModelModal(profile);
  assert.ok(!h.el("model-modal").classList.contains("hidden"), "the edit sheet opens");
  assert.strictEqual(input.value, "alpha", "the sheet is prefilled with the profile name");
  assert.ok(row.className.indexOf("form-flash") === -1, "no flash class on the Model name row: " + row.className);
  assert.ok(!/form-flash/.test(row.className), "no animation class of any kind");
  const flashTimer = h.timers.find(function (tm) { return tm.ms === 1300; });
  assert.strictEqual(flashTimer, undefined, "no 1.3s delayed class removal is scheduled");
  // The only scheduled callback is the focus handoff to the API Key field.
  assert.ok(h.timers.every(function (tm) { return tm.ms === 30; }), "only the 30ms focus timer remains");
  // A second open must also keep the row plain.
  s.closeModelModal();
  s.openModelModal(Object.assign({}, profile, { name: "beta" }));
  assert.ok(row.className.indexOf("form-flash") === -1, "reopening the sheet stays flash-free");
});

test("the retired form-flash animation is gone from the stylesheet and client", () => {
  const css = fs.readFileSync(path.join(WEB, "style.css"), "utf8");
  const chat = fs.readFileSync(path.join(WEB, "app-chat.js"), "utf8");
  assert.ok(css.indexOf("form-flash") === -1, "style.css no longer carries the form-flash animation");
  assert.ok(chat.indexOf('classList.add("form-flash")') === -1, "app-chat.js no longer adds form-flash");
  assert.ok(chat.indexOf('classList.remove("form-flash")') === -1, "app-chat.js no longer schedules removing form-flash");
});

