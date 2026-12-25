// v1.0.57 — unit tests for the sub-agent group-card aggregation.
// Pure Node (no DOM / no browser): run with `node --test close-gui/web/tests`.
const test = require("node:test");
const assert = require("node:assert");
const SG = require("../subagent_group.js");

test("3 finished sub-agents aggregate into ONE group card with 3 entries", () => {
  const items = [
    { task_id: "a", task: "alpha", status: "done", elapsed_ms: 1200, report_path: "/r/a.md" },
    { task_id: "b", task: "beta", status: "done", elapsed_ms: 2400, report_path: "/r/b.md" },
    { task_id: "c", task: "gamma", status: "done", elapsed_ms: 600, report_path: "/r/c.md" },
  ];
  const model = SG.buildModel(items);
  assert.strictEqual(model.total, 3);
  assert.strictEqual(model.done, 3);
  assert.strictEqual(model.running, 0);

  const html = SG.renderGroupBody(model, { collapsed: true, labels: { title: "Sub-agents", done: "done" } });
  // Exactly ONE group root in the message stream.
  assert.strictEqual((html.match(/class="subagent-group/g) || []).length, 1);
  // One header, three expandable entries.
  assert.strictEqual((html.match(/sa-group-head/g) || []).length, 1);
  assert.strictEqual((html.match(/class="sa-group-entry"/g) || []).length, 3);
  // Default collapsed (details reachable by expanding).
  assert.ok(html.includes("subagent-group collapsed"), "must default to collapsed");
  // Each finished entry exposes an open-report action.
  assert.strictEqual((html.match(/sa-group-open/g) || []).length, 3);
});

test("running sub-agents are counted and ordered first", () => {
  const items = [
    { task_id: "a", task: "done-one", status: "done", elapsed_ms: 100, report_path: "/r/a.md" },
    { task_id: "b", task: "live-one", status: "running", elapsed_ms: 50 },
    { task_id: "c", task: "live-two", status: "running", elapsed_ms: 80 },
  ];
  const model = SG.buildModel(items);
  assert.strictEqual(model.total, 3);
  assert.strictEqual(model.running, 2);
  assert.strictEqual(model.done, 1);
  assert.strictEqual(model.entries[0].status, "running");
  assert.strictEqual(model.entries[1].status, "running");
  assert.strictEqual(model.entries[2].status, "done");

  const html = SG.renderGroupBody(model, { collapsed: true, labels: { title: "Sub-agents", running: "running", done: "done" } });
  assert.ok(html.includes("2 running"), "header must surface the running count");
});

test("expanding renders the same single root with details visible", () => {
  const items = [{ task_id: "a", task: "alpha", status: "done", report_path: "/r/a.md" }];
  const collapsed = SG.renderGroupBody(SG.buildModel(items), { collapsed: true, labels: {} });
  const expanded = SG.renderGroupBody(SG.buildModel(items), { collapsed: false, labels: {} });
  assert.ok(collapsed.includes("collapsed"));
  assert.ok(!expanded.includes("subagent-group collapsed"));
  assert.strictEqual((expanded.match(/class="subagent-group/g) || []).length, 1);
});

test("escapes untrusted task text", () => {
  const model = SG.buildModel([{ task_id: "x", task: "<script>alert(1)</script>", status: "done" }]);
  const html = SG.renderGroupBody(model, { collapsed: true, labels: {} });
  assert.ok(!html.includes("<script>alert(1)</script>"));
  assert.ok(html.includes("&lt;script&gt;"));
});
