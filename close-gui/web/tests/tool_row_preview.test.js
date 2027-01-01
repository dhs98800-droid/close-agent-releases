// v3.0.11 — preview remnants must not lose the object name.
//
// The user's 3.0.10 screenshot: write_file succeeded with
// "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)"
// while the row read "write_file - parameters unavailable" because the arguments were cut
// into {"preview":"<raw json prefix>"}.
//
// Run with: node --test close-gui/web/tests/*.test.js
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

global.CloseToolText = JSON.parse(
  fs.readFileSync(path.join(__dirname, "../../../close-core/data/tool-text.json"), "utf8")
);
const TC = require("../tool_card.js");

const RESULT =
  "wrote 18046 bytes to /Users/me/Desktop/theo-town-web.html (appended)";

const COMPLETE_PREVIEW = {
  preview: JSON.stringify({
    append: true,
    path: "/Users/me/Desktop/theo-town-web.html",
    content: "…",
  }),
};

const TRUNCATED_PREVIEW = {
  preview:
    '{"append":true,"content":"/* ======== \u4e16\u754c\u6570\u636e ======== */\\nconst W=120,H=90,…',
};

test("the screenshot preview case keeps the file name and never says parameters unavailable", () => {
  const row = TC.toolLine("write_file", COMPLETE_PREVIEW, "ok", RESULT);
  assert.ok(row.includes("theo-town-web.html"), "lost file name: " + row);
  assert.ok(!row.includes("parameters unavailable"), "success said parameters unavailable: " + row);
  assert.ok(row.startsWith("Edited "), "not the normal edit sentence: " + row);
  assert.ok(row.length <= 80, "too long: " + row);
});

test("a truly truncated preview on success takes only the result file name", () => {
  const row = TC.toolLine("write_file", TRUNCATED_PREVIEW, "ok", RESULT);
  assert.ok(row.includes("theo-town-web.html"), "lost result file name: " + row);
  assert.ok(!row.includes("parameters unavailable"), "success said parameters unavailable: " + row);
  assert.ok(!row.includes("18046"), "took a number from the result: " + row);
  assert.strictEqual(row, "Edited theo-town-web.html ? ?");
});

test("a failed preview remnant keeps the 3.0.9 object + reason row", () => {
  const row = TC.toolLine("write_file", COMPLETE_PREVIEW, "error", "Error: permission denied");
  assert.strictEqual(row, "theo-town-web.html \u00b7 failed: permission denied");
  assert.ok(!row.includes("Edited"), "failed row claimed completion: " + row);
  assert.ok(!row.includes("parameters unavailable"), "failed preview remnant said parameters unavailable: " + row);

  const row2 = TC.toolLine("write_file", TRUNCATED_PREVIEW, "error", "Error: permission denied");
  assert.strictEqual(row2, "write_file \u00b7 failed: permission denied");
});

test("a successful call with no usable arguments never says parameters unavailable", () => {
  for (const [name, args] of [
    ["write_file", {}],
    ["run_shell", {}],
    ["read_file", {}],
    ["some_future_tool", { x: 1 }],
  ]) {
    const row = TC.toolLine(name, args, "ok", null);
    assert.ok(!row.includes("parameters unavailable"), name + " said parameters unavailable: " + row);
    assert.ok(row.includes(name), name + " lost its tool name: " + row);
    assert.ok(row.includes(" done"), name + " lost its completed state: " + row);
    assert.ok(!row.includes("failed"), name + " marked a successful call failed: " + row);
  }
});

test("read_file range uses start_line/end_line and never underflows on 0/0", () => {
  assert.strictEqual(
    TC.toolLine("read_file", { path: "/tmp/a.txt", start_line: 12, end_line: 40 }, "ok", "hi"),
    "Read file a.txt lines 12\u201340"
  );
  assert.strictEqual(
    TC.toolLine("read_file", { path: "/tmp/a.txt", offset: 12, limit: 29 }, "ok", "hi"),
    "Read file a.txt lines 12\u201340"
  );
  assert.strictEqual(
    TC.toolLine("read_file", { path: "/tmp/a.txt", offset: 0, limit: 0 }, "ok", "hi"),
    "Read file a.txt lines 0\u20130"
  );
});

test("unknown tools summarize with the same key order and prefixes as the CLI", () => {
  assert.strictEqual(TC.toolLine("some_future_tool", { command: "ls -la" }, "ok", null), "Tool $ ls -la");
  assert.strictEqual(TC.toolLine("some_future_tool", { code: "x = 1" }, "ok", null), "Tool code: x = 1");
  assert.strictEqual(TC.toolLine("some_future_tool", { pattern: "TODO" }, "ok", null), "Tool pattern: TODO");
  assert.strictEqual(TC.toolLine("some_future_tool", { goal: "ship it" }, "ok", null), "Tool ship it");
});
