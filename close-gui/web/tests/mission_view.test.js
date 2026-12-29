// v5.1.0 — Atelier mission view (close-missions.js): rendering, budget bars,
// status badges, witnesses/evidence, i18n, Escape, error states and XSS safety.
//
// Drives the shipped close-missions.js in a VM with the real DOM shim and the
// real i18n catalogue + t() helper.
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

async function settle() {
  for (let i = 0; i < 16; i += 1) await Promise.resolve();
}

function makeHarness(opts) {
  opts = opts || {};
  const doc = DOM.createDocument();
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
  doc.getElementById = function (id) { return els[id] || null; };
  doc.querySelectorAll = function () { return []; };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";
  let responder = opts.responder || function () { return Promise.reject(new Error("fetch stub")); };
  const calls = [];
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
    document: doc,
    navigator: { language: opts.lang || "zh", languages: [opts.lang || "zh"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {}, removeItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/", hash: "" },
    setTimeout: function () { return 0; },
    clearTimeout: function () {},
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function (url, init) {
      calls.push(String(url));
      return responder(String(url), init);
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
    toggle: els["atelier-missions-toggle"],
    refreshBtn: els["atelier-refresh"],
    closeBtn: els["atelier-close"],
  };
}

function contract(over) {
  return Object.assign({
    id: "c",
    title: "Contract",
    parent: null,
    revision: 0,
    status: "ready",
    deps: [],
    deliverable: "out.txt",
    attempts: 0,
    attempt_limit: 3,
    acceptance: { checks: 1, artifacts: 1, write_scope: [], forbid: [], rubric: "" },
    last_attempt: null,
    witnesses: [],
    witness_count: 0,
    receipt: null,
    inspector: null,
    block_reason: null,
  }, over || {});
}

const LIST = [
  {
    id: "m-aaa111", goal: "Ship the mission view", workspace: "/tmp/ws",
    created_at: 1700000000, status: "active", contracts_total: 2, contracts_landed: 1,
    contracts_blocked: 0, witnesses: 1, tokens_used: 500,
    budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 }, event_count: 12,
  },
  {
    id: "m-bbb222", goal: "Blocked mission", workspace: "/tmp/ws2",
    created_at: 1699990000, status: "blocked", contracts_total: 1, contracts_landed: 0,
    contracts_blocked: 1, witnesses: 2, tokens_used: 20,
    budget: { max_tokens: 0, wall_secs: 300, max_checks: 0 }, event_count: 5,
  },
];

function detailFixture() {
  return {
    ok: true,
    id: "m-aaa111",
    goal: "Ship the mission view",
    workspace: "/tmp/ws",
    created_at: 1700000000,
    status: "active",
    budget: { max_tokens: 1000, wall_secs: 600, max_checks: 10 },
    tokens_used: 500,
    checks_run: 7,
    event_count: 12,
    elapsed_secs: 150,
    contracts_total: 2,
    contracts_landed: 1,
    contracts_blocked: 1,
    contracts: [
      contract({
        id: "a", title: "Write the deliverable", status: "landed", attempts: 1,
        deliverable: "out.txt",
        acceptance: { checks: 1, artifacts: 1, write_scope: ["out.txt"], forbid: ["secret/**"], rubric: "the deliverable matches the goal" },
        last_attempt: { status: "done", answer: "implemented out.txt", tokens: 321 },
        inspector: { verdict: "pass", reason: "artifact exists", independent: true, model: "insp" },
        receipt: {
          contract_id: "a", changed_files: ["out.txt"],
          checks: [
            { command: "test -f out.txt", passed: true, exit_code: 0 },
            { command: "false", passed: false, exit_code: 1 },
          ],
          artifacts: ["out.txt"], attempts: 1, at: 1700000100,
        },
      }),
      contract({
        id: "b", title: "Write the report", parent: "a", revision: 1, status: "blocked",
        deps: ["a"], deliverable: "report.md", attempts: 2, attempt_limit: 2,
        acceptance: { checks: 0, artifacts: 1, write_scope: [], forbid: ["secret/**"], rubric: "clear" },
        last_attempt: { status: "failed", answer: "could not finish", tokens: 99 },
        witnesses: [{
          contract_id: "b", attempt: 2, obligation: "artifact", expected: "report.md exists",
          actual: "report.md is missing", repro: "create report.md", signature: "sig-abc",
        }],
        witness_count: 1,
        block_reason: "artifact missing after the attempt limit",
      }),
    ],
    witnesses: [{
      contract_id: "b", attempt: 2, obligation: "artifact", expected: "report.md exists",
      actual: "report.md is missing", repro: "create report.md", signature: "sig-abc",
    }],
    receipts: [],
    memory_proposals: [{
      text: "Create the required artifact before finishing a contract.",
      confidence: "high", source_mission: "m-aaa111", created_at: 1700000200,
    }],
  };
}

function cardsIn(container) {
  return container.querySelectorAll(".atelier-contract");
}
function cardById(container, id) {
  return cardsIn(container).find(function (c) { return c.getAttribute("data-contract-id") === id; });
}

test("mission list renders goal, status pill, contracts, witnesses and tokens", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  h.M.renderList(box, LIST, {});
  const rows = box.querySelectorAll(".atelier-mission-row");
  assert.strictEqual(rows.length, 2);
  assert.strictEqual(rows[0].getAttribute("data-mission-id"), "m-aaa111");
  assert.ok(rows[0].textContent.indexOf("Ship the mission view") >= 0, "goal is shown");
  const pill = rows[0].querySelector(".atelier-pill");
  assert.strictEqual(pill.getAttribute("data-status"), "active");
  assert.strictEqual(pill.textContent, h.t("atelier.status.active"));
  assert.notStrictEqual(pill.textContent, "atelier.status.active", "status key is translated, not raw");
  assert.ok(rows[0].textContent.indexOf(h.t("atelier.list.contracts", { landed: 1, total: 2 })) >= 0, "landed/total contracts");
  assert.ok(rows[0].textContent.indexOf(h.t("atelier.list.witnesses", { n: 1 })) >= 0, "witness count");
  assert.ok(rows[0].textContent.indexOf(h.t("atelier.list.tokens", { used: 500, max: 1000 })) >= 0, "tokens / budget");
  assert.ok(rows[0].textContent.indexOf(h.t("atelier.summary.events", { n: 12 })) >= 0, "event count");
  // A mission without a token cap shows the uncapped form.
  assert.ok(rows[1].textContent.indexOf(h.t("atelier.list.tokensNoMax", { used: 20 })) >= 0);
  assert.strictEqual(rows[1].querySelector(".atelier-pill").getAttribute("data-status"), "blocked");
});

test("empty mission list shows the localized empty state", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  h.M.renderList(box, [], {});
  assert.strictEqual(box.querySelectorAll(".atelier-mission-row").length, 0);
  assert.strictEqual(box.textContent, h.t("atelier.empty"));
  assert.notStrictEqual(box.textContent, "atelier.empty");
});

test("detail view renders header, budget bars, contract cards, witnesses and memory", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  h.M.renderDetail(box, detailFixture());

  // Header: goal, status, workspace, mission id.
  assert.strictEqual(box.querySelector(".atelier-detail-goal").textContent, "Ship the mission view");
  assert.strictEqual(box.querySelector(".atelier-detail-goal").tagName, "H3");
  const headPill = box.querySelector(".atelier-detail-title-row .atelier-pill");
  assert.strictEqual(headPill.getAttribute("data-status"), "active");
  assert.ok(box.textContent.indexOf("/tmp/ws") >= 0, "workspace shown");
  assert.ok(box.textContent.indexOf("m-aaa111") >= 0, "mission id shown");

  // Budget bars: tokens 500/1000, checks 7/10, wall 150/600.
  const bars = box.querySelectorAll(".atelier-bar");
  assert.strictEqual(bars.length, 3, "three budget bars");
  const widths = bars.map(function (b) { return b.querySelector(".atelier-bar-fill").style.width; });
  assert.deepStrictEqual(widths, ["50%", "70%", "25%"]);
  const rows = box.querySelectorAll(".atelier-bar-row");
  assert.ok(rows[0].textContent.indexOf("500") >= 0 && rows[0].textContent.indexOf("1000") >= 0, "token numbers");
  assert.ok(rows[1].textContent.indexOf("7") >= 0 && rows[1].textContent.indexOf("10") >= 0, "check numbers");
  assert.ok(rows[2].textContent.indexOf("150") >= 0 && rows[2].textContent.indexOf("600") >= 0, "wall numbers");
  assert.strictEqual(bars[0].getAttribute("role"), "progressbar");
  assert.strictEqual(bars[0].getAttribute("aria-valuenow"), "500");
  assert.strictEqual(bars[0].getAttribute("aria-valuemax"), "1000");

  // Contract cards.
  const cards = cardsIn(box);
  assert.strictEqual(cards.length, 2);
  const a = cardById(box, "a");
  const b = cardById(box, "b");
  assert.ok(a && b, "both contract cards exist");
  assert.strictEqual(a.getAttribute("data-status"), "landed");
  assert.strictEqual(b.getAttribute("data-status"), "blocked");
  assert.strictEqual(a.querySelector(".atelier-pill").textContent, h.t("atelier.status.landed"));
  assert.strictEqual(b.querySelector(".atelier-pill").textContent, h.t("atelier.status.blocked"));
  assert.ok(a.textContent.indexOf("Write the deliverable") >= 0);
  // revision / parent / root
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.revision", { rev: 0 })) >= 0);
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.root")) >= 0);
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.parent", { parent: "a" })) >= 0);
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.revision", { rev: 1 })) >= 0);
  // deps + attempts
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.noDeps")) >= 0);
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.deps", { deps: "a" })) >= 0);
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.attempts", { used: 1, limit: 3 })) >= 0);
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.attempts", { used: 2, limit: 2 })) >= 0);
  // acceptance summary
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.acceptance.checks", { n: 1 })) >= 0);
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.acceptance.artifacts", { n: 1 })) >= 0);
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.acceptance.scope", { v: "out.txt" })) >= 0);
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.acceptance.forbid", { v: "secret/**" })) >= 0);
  assert.ok(a.textContent.indexOf("the deliverable matches the goal") >= 0, "rubric shown");
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.acceptance.checks", { n: 0 })) >= 0);
  // last attempt + answer
  assert.ok(a.textContent.indexOf(h.t("atelier.contract.lastAttempt", { status: "done", tokens: 321 })) >= 0);
  assert.ok(a.textContent.indexOf("implemented out.txt") >= 0);
  assert.ok(b.textContent.indexOf("could not finish") >= 0);
  // witness badge on the contract
  const chips = b.querySelectorAll(".atelier-witness-chip");
  assert.strictEqual(chips.length, 1);
  assert.strictEqual(chips[0].textContent, "artifact");
  assert.strictEqual(chips[0].getAttribute("data-witness-sig"), "sig-abc");
  assert.ok(b.textContent.indexOf(h.t("atelier.contract.witnesses", { n: 1 })) >= 0);
  // inspector verdict
  const inspector = a.querySelector(".atelier-inspector");
  assert.ok(inspector, "inspector block exists");
  assert.strictEqual(inspector.getAttribute("data-verdict"), "pass");
  assert.ok(inspector.textContent.indexOf(h.t("atelier.contract.inspector.pass")) >= 0);
  assert.ok(inspector.textContent.indexOf("artifact exists") >= 0);
  assert.ok(inspector.textContent.indexOf(h.t("atelier.contract.inspector.independent")) >= 0);
  assert.strictEqual(b.querySelector(".atelier-inspector"), null);
  // block reason
  const block = b.querySelector(".atelier-block-reason");
  assert.ok(block, "block reason block exists");
  assert.strictEqual(block.textContent, h.t("atelier.contract.blockReason") + ": " + "artifact missing after the attempt limit");
  assert.strictEqual(a.querySelector(".atelier-block-reason"), null);
  // receipt: changed files + pass/fail checks + artifacts + attempts
  const receipt = a.querySelector(".atelier-receipt");
  assert.ok(receipt, "receipt block exists");
  assert.ok(receipt.textContent.indexOf("out.txt") >= 0, "changed file shown");
  assert.ok(receipt.textContent.indexOf(h.t("atelier.receipt.changed", { n: 1 })) >= 0);
  const checks = receipt.querySelectorAll(".atelier-check");
  assert.strictEqual(checks.length, 2);
  assert.strictEqual(checks[0].getAttribute("data-passed"), "true");
  assert.strictEqual(checks[0].textContent.indexOf(h.t("atelier.receipt.pass")), 0, "pass label first");
  assert.ok(checks[0].textContent.indexOf("test -f out.txt") >= 0);
  assert.ok(checks[0].textContent.indexOf(h.t("atelier.receipt.exit", { code: 0 })) >= 0);
  assert.strictEqual(checks[1].getAttribute("data-passed"), "false");
  assert.strictEqual(checks[1].textContent.indexOf(h.t("atelier.receipt.fail")), 0, "fail label first");
  assert.ok(checks[1].textContent.indexOf(h.t("atelier.receipt.exit", { code: 1 })) >= 0);
  assert.ok(checks[1].classList.contains("is-fail"));
  const files = receipt.querySelectorAll(".atelier-file");
  assert.ok(files.some(function (f) { return f.textContent === "out.txt"; }), "artifact listed");
  assert.ok(receipt.textContent.indexOf(h.t("atelier.receipt.attempts", { n: 1 })) >= 0);
  // Not-landed card shows the no-receipt state.
  assert.ok(b.querySelector(".atelier-receipt").textContent.indexOf(h.t("atelier.contract.noReceipt")) >= 0);

  // Witnesses section.
  const wcards = box.querySelectorAll(".atelier-witness");
  assert.strictEqual(wcards.length, 1);
  const w = wcards[0];
  assert.strictEqual(w.getAttribute("data-signature"), "sig-abc");
  assert.strictEqual(w.getAttribute("data-contract-id"), "b");
  const fields = w.querySelectorAll(".atelier-field");
  const byLabel = {};
  fields.forEach(function (f) {
    byLabel[f.querySelector(".atelier-field-label").textContent] = f.querySelector(".atelier-field-value").textContent;
  });
  assert.strictEqual(byLabel[h.t("atelier.witness.obligation")], "artifact");
  assert.strictEqual(byLabel[h.t("atelier.witness.expected")], "report.md exists");
  assert.strictEqual(byLabel[h.t("atelier.witness.actual")], "report.md is missing");
  assert.strictEqual(byLabel[h.t("atelier.witness.repro")], "create report.md");
  assert.ok(w.textContent.indexOf(h.t("atelier.witness.signature") + ": sig-abc") >= 0);
  assert.ok(w.textContent.indexOf(h.t("atelier.witness.contract", { id: "b" })) >= 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.witness.title", { n: 1 })) >= 0);

  // Memory proposals.
  const mem = box.querySelectorAll(".atelier-memory");
  assert.strictEqual(mem.length, 1);
  assert.ok(mem[0].textContent.indexOf("Create the required artifact before finishing a contract.") >= 0);
  assert.ok(mem[0].textContent.indexOf(h.t("atelier.memory.confidence", { v: "high" })) >= 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.memory.title", { n: 1 })) >= 0);
});

test("detail view renders empty states for contracts, witnesses and memory", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  h.M.renderDetail(box, {
    id: "m-empty", goal: "Nothing yet", workspace: "/tmp/ws", created_at: 1700000000,
    status: "active", budget: { max_tokens: 0, wall_secs: 0, max_checks: 0 },
    tokens_used: 0, checks_run: 0, event_count: 1, elapsed_secs: 0,
    contracts_total: 0, contracts: [], witnesses: [], receipts: [], memory_proposals: [],
  });
  assert.strictEqual(box.querySelectorAll(".atelier-contract").length, 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.contracts.empty")) >= 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.witness.empty")) >= 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.memory.empty")) >= 0);
  // Uncapped budgets render as plain numeric lines, not bars.
  assert.strictEqual(box.querySelectorAll(".atelier-bar").length, 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.budget.tokensNoMax", { used: 0 })) >= 0);
  assert.ok(box.textContent.indexOf(h.t("atelier.budget.checksNoMax", { used: 0 })) >= 0);
  // An over-budget bar is flagged.
  const box2 = h.document.createElement("div");
  h.M.renderDetail(box2, {
    id: "m-over", goal: "Over", workspace: "/tmp/ws", created_at: 1700000000, status: "active",
    budget: { max_tokens: 100, wall_secs: 10, max_checks: 2 }, tokens_used: 250, checks_run: 1,
    event_count: 1, elapsed_secs: 30, contracts_total: 0, contracts: [], witnesses: [],
    receipts: [], memory_proposals: [],
  });
  const over = box2.querySelectorAll(".atelier-bar");
  assert.strictEqual(over.length, 3);
  assert.strictEqual(over[0].querySelector(".atelier-bar-fill").style.width, "100%", "bar clamps at 100%");
  assert.ok(over[0].classList.contains("is-over"), "token bar flagged over budget");
  assert.ok(over[2].classList.contains("is-over"), "wall bar flagged over budget");
  assert.ok(!over[1].classList.contains("is-over"));
});

test("status badges cover ready, leased, landed, blocked and repaired", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  const statuses = ["ready", "leased", "landed", "blocked", "repaired", "paused", "stopped", "legacy", "planned"];
  h.M.renderDetail(box, {
    id: "m-st", goal: "Statuses", workspace: "/tmp/ws", created_at: 1, status: "active",
    budget: {}, tokens_used: 0, checks_run: 0, event_count: 1, elapsed_secs: 0,
    contracts_total: statuses.length,
    contracts: statuses.map(function (s, i) { return contract({ id: "s" + i, title: "T " + s, status: s }); }),
    witnesses: [], receipts: [], memory_proposals: [],
  });
  const cards = cardsIn(box);
  assert.strictEqual(cards.length, statuses.length);
  statuses.forEach(function (s, i) {
    const badge = cards[i].querySelector(".atelier-pill");
    assert.strictEqual(badge.getAttribute("data-status"), s);
    assert.strictEqual(badge.textContent, h.t("atelier.status." + s));
    assert.notStrictEqual(badge.textContent, "atelier.status." + s, s + " must be translated");
    assert.ok(badge.textContent.length > 0);
  });
  // An unknown future status is shown verbatim rather than as a raw key.
  const box2 = h.document.createElement("div");
  h.M.renderDetail(box2, {
    id: "m-x", goal: "Future", workspace: "/tmp", created_at: 1, status: "mystery",
    budget: {}, tokens_used: 0, checks_run: 0, event_count: 1, elapsed_secs: 0,
    contracts: [contract({ id: "x", status: "mystery" })], witnesses: [], receipts: [], memory_proposals: [],
  });
  assert.strictEqual(cardById(box2, "x").querySelector(".atelier-pill").textContent, "mystery");
  assert.strictEqual(box2.querySelector(".atelier-detail-title-row .atelier-pill").textContent, "mystery");
});

test("every atelier.* i18n key exists in en and zh with matching key sets", () => {
  const h = makeHarness();
  const src = fs.readFileSync(path.join(WEB, "close-missions.js"), "utf8");
  const keys = new Set();
  let m;
  const re = /tt\("(atelier\.[a-z0-9_.]+)"/g;
  while ((m = re.exec(src)) !== null) {
    if (!/\.$/.test(m[1])) keys.add(m[1]); // skip the dynamic prefixes ("atelier.status." + s)
  }
  // Keys built by concatenation: "atelier.status." + status, "atelier.contract.inspector." + verdict.
  ["active", "landed", "blocked", "ready", "leased", "repaired"].forEach(function (s) { keys.add("atelier.status." + s); });
  ["pass", "fail"].forEach(function (v) { keys.add("atelier.contract.inspector." + v); });
  assert.ok(keys.size >= 50, "expected the full atelier key family, saw " + keys.size);
  assert.ok(src.indexOf('"atelier.status."') >= 0 && src.indexOf('"atelier.contract.inspector."') >= 0);
  const en = h.sandbox.UI_STRINGS.en;
  const zh = h.sandbox.UI_STRINGS.zh;
  const cjk = /[\u3400-\u9fff\u3040-\u30ff\uac00-\ud7af\uff00-\uffef]/;
  keys.forEach(function (k) {
    assert.strictEqual(typeof en[k], "string", "en missing " + k);
    assert.ok(en[k].length > 0, "en empty for " + k);
    assert.ok(!cjk.test(en[k]), "en must stay CJK-free: " + k + " = " + en[k]);
    assert.strictEqual(typeof zh[k], "string", "zh missing " + k);
    assert.ok(zh[k].length > 0, "zh empty for " + k);
  });
  const enAtelier = Object.keys(en).filter(function (k) { return k.indexOf("atelier.") === 0; }).sort();
  const zhAtelier = Object.keys(zh).filter(function (k) { return k.indexOf("atelier.") === 0; }).sort();
  assert.deepStrictEqual(zhAtelier, enAtelier, "en and zh carry the same atelier.* key set");
  for (const k of keys) assert.ok(enAtelier.indexOf(k) >= 0, "key used in JS but absent from catalogue: " + k);
  // zh values actually translated (at least some CJK).
  const translated = enAtelier.filter(function (k) { return cjk.test(zh[k]); }).length;
  assert.ok(translated >= enAtelier.length - 2, "zh atelier keys should carry Chinese text (" + translated + "/" + enAtelier.length + ")");
  // The title/toggle labels referenced from index.html also exist.
  for (const k of ["atelier.toggle", "atelier.toggleTitle", "atelier.title", "atelier.aria", "atelier.refresh", "atelier.close"]) {
    assert.strictEqual(typeof en[k], "string", "index.html key missing from en: " + k);
    assert.strictEqual(typeof zh[k], "string", "index.html key missing from zh: " + k);
  }
});

test("toggle opens the panel, selecting a mission loads its detail, Escape closes it", async () => {
  const detail = detailFixture();
  const h = makeHarness({
    responder: function (url) {
      if (url.indexOf("/api/atelier/missions") >= 0) return jsonResponse({ ok: true, missions: LIST });
      if (url.indexOf("/api/atelier/mission?") >= 0) return jsonResponse(detail);
      return jsonResponse({ ok: false, error: "unexpected" }, 404);
    },
  });
  await settle();
  assert.ok(h.calls.some(function (u) { return u.indexOf("/api/atelier/missions") >= 0; }), "boot probe hit the mission list");
  assert.ok(!h.toggle.classList.contains("hidden"), "toggle is shown when missions exist");
  assert.ok(h.panel.classList.contains("hidden"), "panel starts hidden");

  // Open via the toggle button.
  h.toggle.click();
  await settle();
  assert.ok(!h.panel.classList.contains("hidden"), "panel is visible after toggle click");
  assert.strictEqual(h.panel.getAttribute("aria-hidden"), "false");
  assert.ok(h.document.body.classList.contains("atelier-open"));
  const rows = h.bodyEl.querySelectorAll(".atelier-mission-row");
  assert.strictEqual(rows.length, 2, "mission rows rendered in the panel");
  assert.ok(h.bodyEl.textContent.indexOf("Ship the mission view") >= 0);

  // Select the first mission -> detail view.
  rows[0].click();
  await settle();
  assert.ok(h.calls.some(function (u) { return u.indexOf("/api/atelier/mission?id=m-aaa111") >= 0; }), "detail requested with ?id=");
  assert.ok(h.bodyEl.querySelector(".atelier-back"), "detail view has a back button");
  assert.strictEqual(h.bodyEl.querySelector(".atelier-detail-goal").textContent, "Ship the mission view");
  assert.strictEqual(h.bodyEl.querySelectorAll(".atelier-contract").length, 2);

  // Refresh refetches the current (detail) view.
  const before = h.calls.length;
  h.refreshBtn.click();
  await settle();
  assert.ok(h.calls.length > before, "refresh triggers a fetch");
  assert.ok(h.calls[h.calls.length - 1].indexOf("/api/atelier/mission?id=m-aaa111") >= 0, "refresh keeps the selected mission");

  // Back returns to the list.
  h.bodyEl.querySelector(".atelier-back").click();
  await settle();
  assert.strictEqual(h.bodyEl.querySelectorAll(".atelier-mission-row").length, 2, "back shows the list again");

  // Escape closes the panel from the document.
  assert.ok(h.M.isOpen());
  h.document.dispatch("keydown", { key: "Escape" });
  assert.ok(h.panel.classList.contains("hidden"), "Escape closes the panel");
  assert.strictEqual(h.panel.getAttribute("aria-hidden"), "true");
  assert.ok(!h.document.body.classList.contains("atelier-open"));
  assert.ok(!h.M.isOpen());
  // A second Escape is harmless.
  h.document.dispatch("keydown", { key: "Escape" });
  assert.ok(h.panel.classList.contains("hidden"));

  // The close button also closes it.
  h.toggle.click();
  await settle();
  assert.ok(h.M.isOpen());
  h.closeBtn.click();
  assert.ok(h.panel.classList.contains("hidden"), "close button closes the panel");
});

test("toggle stays hidden and the panel shows a localized error when the API is absent", async () => {
  // Default harness: fetch rejects (API absent, e.g. a static page).
  const h = makeHarness();
  await settle();
  assert.ok(h.toggle.classList.contains("hidden"), "toggle hidden when the probe fails and no app-server mode");
  assert.ok(h.panel.classList.contains("hidden"));
  assert.ok(h.M.state().missions.length === 0);

  // Opening anyway (e.g. a caller invokes open) shows the error state, not a crash.
  h.setResponder(function (url) {
    if (url.indexOf("/api/atelier/missions") >= 0) return jsonResponse({ ok: false, error: "ledger_error", message: "mission ledger could not be read: corrupt" }, 500);
    return jsonResponse({ ok: false, error: "mission_not_found", message: "mission not found" }, 404);
  });
  await h.M.open();
  await settle();
  const err = h.bodyEl.querySelector(".atelier-error");
  assert.ok(err, "error box shown");
  assert.ok(err.textContent.indexOf(h.t("atelier.error")) >= 0, "localized error title");
  assert.ok(err.textContent.indexOf("corrupt") >= 0, "server message shown as text");

  // Selecting a detail that 404s shows the localized error + message.
  h.setResponder(function () {
    return jsonResponse({ ok: false, error: "mission_not_found", message: "mission not found" }, 404);
  });
  await h.M.select("m-missing");
  await settle();
  assert.ok(h.bodyEl.querySelector(".atelier-back"), "detail view keeps the back button on error");
  const derr = h.bodyEl.querySelector(".atelier-error");
  assert.ok(derr && derr.textContent.indexOf("mission not found") >= 0);
});

test("XSS: server strings containing markup are rendered as text, never as HTML", () => {
  const h = makeHarness();
  const evilGoal = '<img src=x onerror="alert(1)">';
  const evilTitle = '<script>alert("x")</script>';
  const evilActual = '<img src=x onerror=alert(2)>';
  const evilMemory = "<b>bold</b><svg onload=alert(3)>";
  const evilBlock = "<iframe src=javascript:alert(4)></iframe>";

  const listBox = h.document.createElement("div");
  h.M.renderList(listBox, [Object.assign({}, LIST[0], { goal: evilGoal })], {});
  assert.strictEqual(listBox.querySelectorAll("img").length, 0, "no <img> was created from the goal");
  assert.strictEqual(listBox.querySelectorAll("script").length, 0);
  assert.ok(listBox.textContent.indexOf(evilGoal) >= 0, "goal shown literally as text");

  const detail = detailFixture();
  detail.goal = evilGoal;
  detail.workspace = "<b>/tmp/ws</b>";
  detail.contracts[0].title = evilTitle;
  detail.contracts[0].deliverable = "<i>out.txt</i>";
  detail.contracts[0].last_attempt.answer = '<img src=x onerror="alert(5)">';
  detail.contracts[0].receipt.changed_files = ["<img src=x onerror=alert(6)>"];
  detail.contracts[0].receipt.checks[0].command = "<script>alert(7)</script>";
  detail.contracts[1].block_reason = evilBlock;
  detail.witnesses[0].actual = evilActual;
  detail.memory_proposals[0].text = evilMemory;

  const box = h.document.createElement("div");
  h.M.renderDetail(box, detail);
  assert.strictEqual(box.querySelectorAll("img").length, 0, "no <img> element from any server string");
  assert.strictEqual(box.querySelectorAll("script").length, 0, "no <script> element from any server string");
  assert.strictEqual(box.querySelectorAll("b").length, 0, "no <b> element from memory text");
  assert.strictEqual(box.querySelectorAll("i").length, 0);
  assert.strictEqual(box.querySelectorAll("iframe").length, 0, "no <iframe> element from block reason");
  assert.strictEqual(box.querySelectorAll("svg").length, 0);
  assert.ok(box.textContent.indexOf(evilGoal) >= 0, "goal literal");
  assert.ok(box.textContent.indexOf(evilTitle) >= 0, "title literal");
  assert.ok(box.textContent.indexOf(evilActual) >= 0, "witness actual literal");
  assert.ok(box.textContent.indexOf(evilMemory) >= 0, "memory literal");
  assert.ok(box.textContent.indexOf(evilBlock) >= 0, "block reason literal");

  // The script never assigns innerHTML (or any other HTML string sink).
  const src = fs.readFileSync(path.join(WEB, "close-missions.js"), "utf8");
  assert.ok(!/\.innerHTML\s*[+]?=/.test(src), "close-missions.js must not assign innerHTML");
  assert.ok(!/insertAdjacentHTML|\.outerHTML\s*[+]?=|document\.write/.test(src));
});

test("no Beta label in the mission view sources or atelier strings", () => {
  const h = makeHarness();
  const src = fs.readFileSync(path.join(WEB, "close-missions.js"), "utf8");
  const en = h.sandbox.UI_STRINGS.en;
  const zh = h.sandbox.UI_STRINGS.zh;
  assert.ok(!/\bbeta\b/i.test(src), "close-missions.js must not mention Beta");
  Object.keys(en).filter(function (k) { return k.indexOf("atelier.") === 0; }).forEach(function (k) {
    assert.ok(!/\bbeta\b/i.test(en[k]), "en atelier string mentions Beta: " + k);
    assert.ok(!/\bbeta\b/i.test(zh[k]), "zh atelier string mentions Beta: " + k);
  });
  const html = fs.readFileSync(path.join(WEB, "index.html"), "utf8");
  assert.ok(html.indexOf('id="atelier-missions-toggle"') >= 0, "top bar exposes the missions toggle");
  assert.ok(html.indexOf('id="atelier-panel"') >= 0, "panel markup exists");
  assert.ok(html.indexOf('<script src="close-missions.js"></script>') >= 0, "index loads close-missions.js");
  assert.ok(html.indexOf('<script src="close-rail.js"></script>') < html.indexOf('<script src="close-missions.js"></script>'), "loads after close-rail.js");
  assert.ok(!/Beta/.test(html.slice(html.indexOf('id="atelier-missions-toggle"') - 160, html.indexOf('id="atelier-missions-toggle"') + 600)), "no Beta near the atelier toggle");
});

test("renderers survive malformed payloads without throwing", () => {
  const h = makeHarness();
  const box = h.document.createElement("div");
  h.M.renderList(box, null, {});
  assert.strictEqual(box.textContent, h.t("atelier.empty"));
  h.M.renderDetail(box, null);
  assert.strictEqual(box.textContent, h.t("atelier.empty"));
  h.M.renderDetail(box, { id: "m-sparse" });
  assert.ok(box.querySelectorAll(".atelier-contract").length === 0);
  h.M.renderList(box, [{ id: "m-sparse" }], {});
  assert.ok(box.querySelectorAll(".atelier-mission-row").length === 1);
});
