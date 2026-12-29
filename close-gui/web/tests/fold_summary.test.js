// v5.0 — activity block: live summary, auto-fold rules, persistent expansion.
//
// Drives the shipped CloseActivity + tool card renderers in a VM harness with
// the real DOM shim, real i18n strings and real shared tool table.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { makeHarness, WEB } = require("./activity_harness.js");

function heading(h) {
  const head = h.messageList.querySelector(".turn-head");
  return head ? head.querySelector(".turn-head-label") : null;
}

test("classifier follows the fixed eight-class table", () => {
  const h = makeHarness();
  const C = h.sandbox.CloseActivity;
  assert.strictEqual(C.classify("edit_file"), "edit");
  assert.strictEqual(C.classify("write_file"), "edit");
  assert.strictEqual(C.classify("read_file"), "read");
  assert.strictEqual(C.classify("run_command"), "run");
  assert.strictEqual(C.classify("grep"), "search");
  assert.strictEqual(C.classify("spawn_agent"), "agent");
  assert.strictEqual(C.classify("todo_write"), "other");
  assert.strictEqual(C.classify("mcp__demo__tool"), "unknown");
  const L = C.LIMITS;
  assert.strictEqual(L.FAILURES, 2);
  assert.strictEqual(L.LONG_CALLS, 8);
  assert.strictEqual(L.LONG_THOUGHTS, 10);
  assert.strictEqual(L.LONG_EDITS, 6);
  assert.strictEqual(L.LONG_MS, 90000);
});

test("live summary counts deduped edits, thoughts and the running action", () => {
  const h = makeHarness();
  h.userTurn("refactor the module");
  h.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t1" });
  h.toolStart("c1", "edit_file", { path: "src/a.js" });
  h.toolEnd("c1", "edit_file", "ok", "ok");
  h.toolStart("c2", "edit_file", { path: "src/a.js" });
  h.toolEnd("c2", "edit_file", "ok", "ok");
  h.toolStart("c3", "write_file", { path: "src/b.js" });
  h.toolEnd("c3", "write_file", "ok", "ok");
  let label = heading(h);
  assert.ok(label, "the activity head exists");
  assert.ok(/已编辑 2 个文件/.test(label.textContent), "the same file edited twice counts once: " + label.textContent);

  h.sandbox.handleReflection({ text: "**plan** the change" });
  h.runTimers();
  h.sandbox.CloseActivity.onEvent({ type: "reflection", task_id: "t1" });
  label = heading(h);
  assert.ok(/思考 1 次/.test(label.textContent), "thought segments are counted: " + label.textContent);

  h.toolStart("c4", "run_command", { command: "cargo test -p close-gui" });
  label = heading(h);
  assert.ok(/正在执行 cargo test/.test(label.textContent), "running action drives the live fragment: " + label.textContent);
  assert.strictEqual(h.messageList.querySelector(".turn-head").dataset.liveKind, "run");
  assert.strictEqual(heading(h).querySelector(".act-live").getAttribute("data-live-kind"), "tool");
  h.toolEnd("c4", "run_command", "ok", "ok");
  label = heading(h);
  assert.ok(/已执行 1 条命令/.test(label.textContent), "finished run joins the completed parts: " + label.textContent);
  assert.notStrictEqual(h.messageList.querySelector(".turn-head").dataset.liveKind, "tool", "the running tool fragment clears once the call finished");

  // read + edit live targets name the file / command
  h.toolStart("c5", "read_file", { path: "/repo/utils.js" });
  assert.ok(/正在查看 utils.js/.test(heading(h).textContent), "read live names the file: " + heading(h).textContent);
  h.toolEnd("c5", "read_file", "ok", "ok");
});

test("normal short turns stay open; 8 calls auto-fold once and stay latched", () => {
  const h = makeHarness();
  h.userTurn("build");
  h.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t1" });
  for (let i = 0; i < 7; i += 1) {
    h.toolStart("c" + i, "read_file", { path: "src/f" + i + ".js" });
    h.toolEnd("c" + i, "read_file", "ok", "ok");
  }
  const head = h.messageList.querySelector(".turn-head");
  assert.ok(!head.classList.contains("collapsed"), "a short running turn is not folded");
  h.toolStart("c7", "read_file", { path: "src/f7.js" });
  assert.ok(head.classList.contains("collapsed"), "the 8th call triggers automatic folding");
  assert.strictEqual(head.dataset.fold, "collapsed");
  assert.strictEqual(head.dataset.foldReason, "long-calls");
  const body = h.messageList.querySelector(".tool-group-body");
  assert.ok(body && body.classList.contains("collapsed"), "the turn's tool group is collapsed");
  assert.ok(h.messageList.querySelectorAll(".tool-card").length >= 8, "no card is deleted by folding");
  // A subsequent event must not re-fold or undo the latched state.
  h.toolEnd("c7", "read_file", "ok", "ok");
  assert.strictEqual(head.dataset.foldReason, "long-calls");
});

test("six edited files auto-fold; failed turns auto-fold and keep the failure badge", () => {
  const h = makeHarness();
  h.userTurn("edit many");
  h.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t2" });
  for (let i = 0; i < 6; i += 1) {
    h.toolStart("e" + i, "edit_file", { path: "src/m" + i + ".js" });
    h.toolEnd("e" + i, "edit_file", "ok", "ok");
  }
  const head = h.messageList.querySelector(".turn-head");
  assert.strictEqual(head.dataset.foldReason, "long-edits");
  assert.ok(head.classList.contains("collapsed"));

  const h2 = makeHarness();
  h2.userTurn("failing turn");
  h2.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t3" });
  h2.toolStart("x1", "run_command", { command: "false" });
  h2.sandbox.CloseActivity.onEvent({ type: "error", task_id: "t3", message: "boom" });
  const head2 = h2.messageList.querySelector(".turn-head");
  assert.ok(head2.classList.contains("collapsed"), "an error turn folds automatically");
  assert.strictEqual(head2.dataset.foldReason, "error");
  assert.ok(h2.messageList.querySelector(".tool-card").classList.contains("act-folded"), "a loose card is hidden, not deleted");
  const h3 = makeHarness();
  h3.userTurn("cancelled turn");
  h3.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t4" });
  h3.toolStart("y1", "read_file", { path: "a.js" });
  h3.sandbox.CloseActivity.onEvent({ type: "cancelled", task_id: "t4" });
  const head3 = h3.messageList.querySelector(".turn-head");
  assert.ok(head3.classList.contains("collapsed"), "a cancelled turn folds automatically");
  assert.strictEqual(head3.dataset.foldReason, "cancelled");
});

test("user expand persists per session-independent block key and survives reload replay", () => {
  const store = {};
  const h = makeHarness({ store: store });
  const user = h.userTurn("long task");
  h.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t9" });
  h.toolStart("k1", "run_command", { command: "make" });
  h.sandbox.CloseActivity.onEvent({ type: "error", task_id: "t9", message: "boom" });
  const head = h.messageList.querySelector(".turn-head");
  assert.ok(head.classList.contains("collapsed"), "error auto-folds first");
  assert.strictEqual(head.dataset.activityKey, "live:t9");
  // The reader clicks the header to open it.
  head.querySelector(".turn-head-toggle").click();
  assert.ok(!head.classList.contains("collapsed"), "click expands the block");
  assert.ok(!h.messageList.querySelector(".tool-card").classList.contains("act-folded"), "click restores the hidden card");
  const raw = JSON.parse(store["close.trace-fold.v1"]);
  assert.strictEqual(raw.version, 1);
  assert.ok(raw.open["live:t9"] && typeof raw.open["live:t9"].at === "number", "only the explicit expand is stored");

  // First history refresh after the turn reconciles live:<task> -> seq:<seq>.
  user.dataset.turnKey = "seq:42";
  h.sandbox.CloseActivity.reconcileLiveKey("t9");
  const after = JSON.parse(store["close.trace-fold.v1"]);
  assert.ok(after.open["seq:42"], "live key reconciles to the stable turn key");
  assert.ok(!after.open["live:t9"], "the live key is replaced, not duplicated");

  // Reload: a new harness shares localStorage; replay the same turn.
  const h2 = makeHarness({ store: store });
  h2.userTurn("long task", "seq:42");
  const card = h2.sandbox.buildToolCard({ id: "k1", name: "run_command", args: '{"command":"make"}', status: "ok", ms: 10, result: "ok", replay: true });
  card.dataset.toolState = "ok";
  card.dataset.status = "ok";
  card.dataset.finalized = "1";
  h2.messageList.appendChild(card);
  h2.sandbox.attachHistoryTurnReceipts(h2.messageList);
  const rhead = h2.messageList.querySelector(".turn-head");
  assert.ok(rhead, "replay builds an activity head");
  assert.strictEqual(rhead.dataset.activityKey, "seq:42");
  assert.strictEqual(rhead.dataset.fold, "expanded", "stored user expansion restores on replay");
  assert.strictEqual(rhead.querySelector(".turn-head-toggle").getAttribute("aria-expanded"), "true");
  assert.ok(/已执行 1 条命令/.test(rhead.querySelector(".turn-head-label").textContent), "replay summary is built from the replayed cards");
});

test("replayed turns without a stored expansion open collapsed", () => {
  const h = makeHarness({ store: {} });
  h.userTurn("old task", "seq:7");
  const card = h.sandbox.buildToolCard({ id: "z1", name: "read_file", args: '{"path":"a.js"}', status: "ok", ms: 5, result: "ok", replay: true });
  card.dataset.toolState = "ok";
  card.dataset.status = "ok";
  card.dataset.finalized = "1";
  h.messageList.appendChild(card);
  h.sandbox.attachHistoryTurnReceipts(h.messageList);
  const head = h.messageList.querySelector(".turn-head");
  assert.ok(head && head.classList.contains("collapsed"), "replay defaults to folded");
  assert.strictEqual(head.dataset.fold, "collapsed");
  assert.ok(/已读取 1 个文件/.test(head.querySelector(".turn-head-label").textContent));
  head.querySelector(".turn-head-toggle").click();
  assert.ok(!head.classList.contains("collapsed"), "clicking a replayed block expands it");
  const stored = JSON.parse(h.store["close.trace-fold.v1"]);
  assert.ok(stored.open["seq:7"], "expanding a replayed block persists too");
});

test("wiring contract: activity.js is the slice, app-shell calls it, i18n en+zh keys exist", () => {
  const shell = fs.readFileSync(path.join(WEB, "app-shell.js"), "utf8");
  const html = fs.readFileSync(path.join(WEB, "index.html"), "utf8");
  const act = fs.readFileSync(path.join(WEB, "activity.js"), "utf8");
  const core = fs.readFileSync(path.join(WEB, "i18n-core.js"), "utf8");
  assert.ok(html.indexOf('src="activity.js"') > html.indexOf('src="app-tools.js"'), "activity.js loads after app-tools.js");
  assert.ok(html.indexOf('src="activity.js"') < html.indexOf('src="app-shell.js"'), "activity.js loads before app-shell.js");
  assert.ok(shell.includes("CloseActivity.onEvent(event)"), "handleAgentEvent feeds CloseActivity");
  assert.ok(shell.includes('case "narration":'), "narration has a handler");
  assert.ok(shell.includes("CloseActivity.onUnmappedFrame"), "unmapped frames are reported");
  assert.ok(act.includes("function ensureTurnHead("), "ensureTurnHead is defined by activity.js");
  const tools = fs.readFileSync(path.join(WEB, "app-tools.js"), "utf8");
  assert.ok(!/^function ensureTurnHead\(/m.test(tools), "app-tools.js no longer duplicates the migrated head builder");
  for (const key of ["activity.expand", "activity.collapse", "activity.jump", "activity.autoFold", "activity.narration.label", "activity.narration.title", "activity.blockAria"]) {
    assert.strictEqual(core.split(`"${key}":`).length - 1, 2, key + " must exist in both en and zh");
  }
  const table = h => h.sandbox.CloseToolText;
  const h = makeHarness();
  const T = table(h);
  assert.ok(T.zh["act.sep"] && T.en["act.sep"], "act templates exist in both columns");
  assert.strictEqual(Object.keys(T.zh).length, Object.keys(T.en).length, "zh/en act key sets stay paired");
  for (const key of ["act.sum.edit", "act.sum.edit.one", "act.live.stalled", "act.badge.failed.one", "act.item.module"]) {
    assert.ok(T.zh[key] && T.en[key], key + " present in zh and en");
  }
});
