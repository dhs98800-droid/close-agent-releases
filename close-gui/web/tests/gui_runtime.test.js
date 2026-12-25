// v3.1.1 — GUI runtime robustness (bounded stream bookkeeping, stale replies).
//
// Run with: node --test close-gui/web/tests/*.test.js
//
// Every test drives the SHIPPED function sliced out of its app-*.js file in a
// small vm sandbox, so the regression is behavioural: the old tree fails the
// assertion, not a grep.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const WEB = path.join(__dirname, "..");

/// Extract `function name(...) { ... }` with balanced braces, skipping
/// strings, template literals and comments so braces inside them do not count.
function extractFunction(src, name) {
  const needle = "function " + name + "(";
  const start = src.indexOf(needle);
  assert.ok(start >= 0, "missing function " + name);
  const open = src.indexOf("{", start);
  let depth = 0;
  let i = open;
  let state = "code";
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (state === "code") {
      if (ch === "/" && next === "/") { state = "line"; i += 2; continue; }
      if (ch === "/" && next === "*") { state = "block"; i += 2; continue; }
      if (ch === '"' || ch === "'" || ch === "`") { state = ch; i += 1; continue; }
      if (ch === "{") depth += 1;
      else if (ch === "}") {
        depth -= 1;
        if (depth === 0) return src.slice(start, i + 1);
      }
      i += 1;
      continue;
    }
    if (state === "line") {
      if (ch === "\n") state = "code";
      i += 1;
      continue;
    }
    if (state === "block") {
      if (ch === "*" && next === "/") { state = "code"; i += 2; continue; }
      i += 1;
      continue;
    }
    // inside a string / template literal
    if (ch === "\\") { i += 2; continue; }
    if (ch === state) state = "code";
    i += 1;
  }
  throw new Error("unbalanced function " + name);
}

function microtasks(rounds) {
  let p = Promise.resolve();
  for (let i = 0; i < (rounds || 4); i += 1) {
    p = p.then(function () { return new Promise(function (r) { setImmediate(r); }); });
  }
  return p;
}

test("app-server stream bookkeeping stays bounded across thousands of turns and tool calls", () => {
  const src = fs.readFileSync(path.join(WEB, "app-shell.js"), "utf8");
  const fn = extractFunction(src, "appServerDispatch");
  const pruneIdx = src.indexOf("const APP_SERVER_TRACKED_TURNS");
  const helper = src.indexOf("function appServerPruneMap");
  let code = fn;
  if (helper >= 0 && pruneIdx >= 0) {
    code = src.slice(pruneIdx, src.indexOf(fn) + fn.length);
  }
  const sandbox = {
    appServer: { state: "idle", seq: {}, callNames: {}, lastEventId: "", resumed: false, attempts: 0 },
    currentSessionId: "s1",
    taskSessionMap: {},
    appServerHandshake: function () {},
    appServerFullRefresh: function () {},
    appServerEmit: function () {},
    appServerDegrade: function () {},
    handleAgentEvent: function () {},
    renderPlanStrip: function () {},
    handleTurnUxEvent: function () {},
    addSystemLine: function () {},
    ctxPressureHide: function () {},
    salvageToolArgs: function (p) { return { preview: p }; },
    t: function (k) { return k; },
  };
  vm.createContext(sandbox);
  vm.runInContext(code, sandbox);

  for (let i = 0; i < 1500; i += 1) {
    sandbox.appServerDispatch({ type: "message_delta", turn_id: "turn-" + i, session_id: "s1", seq: 1, text: "x" });
  }
  const seqKeys = Object.keys(sandbox.appServer.seq);
  assert.ok(seqKeys.length <= 512, "seq map must stay bounded, got " + seqKeys.length + " entries");
  assert.ok(sandbox.appServer.seq["turn-1499"] === 1, "newest turn must be kept");

  for (let i = 0; i < 2500; i += 1) {
    sandbox.appServerDispatch({
      type: "tool_call_started",
      turn_id: "turn-live",
      session_id: "s1",
      seq: i + 1,
      call_id: "call-" + i,
      name: "read_file",
      args: { full: '{"path":"/tmp/a"}' },
    });
  }
  const callKeys = Object.keys(sandbox.appServer.callNames);
  assert.ok(callKeys.length <= 1024, "callNames map must stay bounded, got " + callKeys.length + " entries");
  assert.ok(sandbox.appServer.callNames["call-2499"] === "read_file", "newest call must be kept");
});

test("a late running-status probe for the previous conversation cannot flip the visible composer", async () => {
  const src = fs.readFileSync(path.join(WEB, "app-core.js"), "utf8");
  const fn = extractFunction(src, "syncComposerForSession");
  const varIdx = src.indexOf("var composerSyncToken = 0;");
  const code = varIdx >= 0 && varIdx < src.indexOf(fn)
    ? src.slice(varIdx, src.indexOf(fn) + fn.length)
    : fn;
  const pendings = [];
  const statuses = [];
  const sandbox = {
    composerSyncToken: 0,
    apiUrl: function (p) { return p; },
    setStatus: function (s) { statuses.push(s); },
    softFail: function () {},
    fetch: function () {
      return new Promise(function (resolve) { pendings.push(resolve); });
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(code, sandbox);

  sandbox.syncComposerForSession("session-A");
  sandbox.syncComposerForSession("session-B");
  assert.strictEqual(pendings.length, 2, "each sync issues one request");
  // B (newest) answers first: idle. A (stale) answers second: running.
  pendings[1]({ json: function () { return Promise.resolve({ running: [] }); } });
  await microtasks(3);
  pendings[0]({ json: function () { return Promise.resolve({ running: ["session-A"] }); } });
  await microtasks(4);

  assert.deepStrictEqual(statuses, ["idle"], "stale probe result must be ignored, saw: " + JSON.stringify(statuses));
});

test("a late /api/chat reply after switching conversations does not touch the visible session", async () => {
  const src = fs.readFileSync(path.join(WEB, "app-tools.js"), "utf8");
  const code = extractFunction(src, "performChat");
  const calls = { status: [], scroll: 0, errors: [] };
  const sandbox = {
    currentSessionId: "session-A",
    taskSessionMap: {},
    taskInput: { value: "" },
    pendingAttachments: [],
    autoGrowTextarea: function () {},
    renderAttachmentChips: function () {},
    clearAttachments: function () {},
    uploadAttachments: function () { return Promise.reject(new Error("unexpected upload")); },
    showError: function (m) { calls.errors.push(String(m)); },
    apiUrl: function (p) { return p; },
    setStatus: function (s) { calls.status.push(s); },
    scrollToBottom: function () { calls.scroll += 1; },
    syncSessionPanels: function () {},
    t: function (k, v) { return k + ":" + ((v && v.err) || ""); },
    fetch: function () {
      return Promise.resolve({
        json: function () { return Promise.resolve({ ok: true, task_id: "task-1", session_id: "session-A" }); },
      });
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(code, sandbox);

  sandbox.performChat("hello", "do", [], null, []);
  // The user switches to another conversation before the POST reply lands.
  sandbox.currentSessionId = "session-B";
  await microtasks(5);

  assert.deepStrictEqual(calls.errors, [], "no send failure expected");
  assert.deepStrictEqual(calls.status, [], "must not set running on the now-visible conversation: " + JSON.stringify(calls.status));
  assert.strictEqual(calls.scroll, 0, "must not scroll another conversation");
  assert.strictEqual(sandbox.taskSessionMap["task-1"], "session-A", "the task map still records its owner");
});
