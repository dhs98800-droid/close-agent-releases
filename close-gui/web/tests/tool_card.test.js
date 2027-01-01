// v1.0.104 (audit **C-04 / C-05 / F-04 / F-05 / F-11 / TEST-PLAN §2.2**) —
// the tool-card behaviour that broke.
//
// Run with: `node --test close-gui/web/tests`
//
// These tests pin the four properties the 1.0.104 build violated:
//
//   1. a replayed card carries the tool call's ID, so a late live event can
//      bind to it;
//   2. a replayed card carries the arguments AND the result, so the transcript
//      after a session switch is the same transcript the user saw before;
//   3. the live card and the replayed card have the SAME structure;
//   4. two IDENTICAL tool calls produce two DISTINCT cards, and the second
//      one is the one that closes.
const test = require("node:test");
const assert = require("node:assert");
const DOM = require("./dom.js");
const TC = require("../tool_card.js");

/// The shape the backend persists for one finished tool row.
function persistedToolRow(over) {
  return Object.assign({
    name: "run_shell",
    status: "ok",
    output_truncated: "args={\"command\":\"cargo test\"} | 42ms",
    call_id: "run-0-call_1",
    args: "{\"command\":\"cargo test\"}",
    result: "test result: ok. 42 passed",
  }, over || {});
}

test("a replayed card carries the persisted call id", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: persistedToolRow().call_id,
    name: "run_shell",
    args: persistedToolRow().args,
    status: "ok",
    ms: 42,
    result: persistedToolRow().result,
    replay: true,
  });
  assert.strictEqual(card.getAttribute("data-call"), "run-0-call_1");
});

test("a replayed card carries the arguments and the result", () => {
  const doc = DOM.createDocument();
  const row = persistedToolRow();
  const card = TC.buildToolCard(doc, {
    id: row.call_id,
    name: row.name,
    args: row.args,
    status: row.status,
    ms: 42,
    result: row.result,
    replay: true,
  });
  const args = card.querySelector(".tool-args");
  const out = card.querySelector(".tool-out");
  assert.ok(args, "the card must have a .tool-args block");
  assert.ok(out, "the card must have a .tool-out block");
  assert.ok(args.textContent.indexOf("cargo test") !== -1, "the args must survive the replay");
  assert.ok(out.textContent.indexOf("42 passed") !== -1, "the result must survive the replay");
});

test("the live card and the replayed card have the SAME structure", () => {
  const doc = DOM.createDocument();
  const row = persistedToolRow();
  const live = TC.buildToolCard(doc, {
    id: row.call_id,
    name: row.name,
    args: row.args,
    status: "running",
    replay: false,
  });
  const replay = TC.buildToolCard(doc, {
    id: row.call_id,
    name: row.name,
    args: row.args,
    status: row.status,
    ms: 42,
    result: row.result,
    replay: true,
  });
  // Only the STRUCTURE is compared: the state classes ("running") legitimately
  // differ between a live and a finished card.
  //
  // v3.0.6: two more status-dependent nodes are excluded, because they are
  // deliberate rather than structural — the live card's highlighted command
  // literal (span.tl-lit) and the completion meta line (div.tool-meta, which
  // only exists once there is a duration/exit code to report). This suite had
  // no executor between v1.0.104 and v3.0.6, so its expected shape had gone
  // stale; the property it pins (one builder → one skeleton) is unchanged.
  const STATUS_ONLY = { "SPAN.tl-lit": 1, "DIV.tool-meta": 1 };
  const shape = function (card) {
    return card.descendants().map(function (d) {
      const base = String(d.className || "").split(" ")[0];
      return d.tagName + "." + base;
    }).filter(function (sig) { return !STATUS_ONLY[sig]; }).sort();
  };
  assert.deepStrictEqual(shape(live), shape(replay));
});

test("a running replayed card still looks running", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "run-0-call_1",
    name: "run_shell",
    args: "{}",
    status: "running",
    replay: true,
  });
  const sub = card.querySelector(".tool-sub");
  assert.ok(sub.classList.contains("running"), "a running tool must keep the running marker");
  assert.ok(sub.textContent.indexOf("running") !== -1);
});

test("two identical tool calls produce two DISTINCT cards", () => {
  // v1.0.104 (audit C-04): the id used to be hash(name + args), so two
  // identical calls shared one id and the frontend's querySelector found the
  // FIRST card — the second one spun forever.
  const doc = DOM.createDocument();
  const row = persistedToolRow();
  const first = TC.buildToolCard(doc, {
    id: "run-0-0-call_1",
    name: row.name,
    args: row.args,
    status: "running",
  });
  const second = TC.buildToolCard(doc, {
    id: "run-0-1-call_1",
    name: row.name,
    args: row.args,
    status: "running",
  });
  const host = doc.createElement("div");
  host.appendChild(first);
  host.appendChild(second);
  const cards = host.querySelectorAll(".tool-card");
  assert.strictEqual(cards.length, 2);
  assert.notStrictEqual(cards[0].getAttribute("data-call"), cards[1].getAttribute("data-call"));
  // The lookup the frontend performs must resolve to the SECOND card.
  const found = host.querySelector('.tool-card[data-call="run-0-1-call_1"]');
  assert.strictEqual(found, second);
});

test("the detail pane opens and closes", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, { id: "x", name: "run_shell", args: "{}", status: "ok" });
  const detail = card.querySelector(".tool-detail");
  assert.ok(!detail.classList.contains("open"), "the detail starts closed");
  const toggle = card.querySelector(".tool-toggle");
  toggle.click();
  assert.ok(detail.classList.contains("open"), "the toggle opens the detail");
  toggle.click();
  assert.ok(!detail.classList.contains("open"), "the toggle closes the detail");
});

test("the toggle reports back to the host so a folded group can be re-measured", () => {
  const doc = DOM.createDocument();
  let seen = null;
  const card = TC.buildToolCard(doc, { id: "x", name: "run_shell", args: "{}", status: "ok" }, {
    onToggle: function (c) { seen = c; },
  });
  card.querySelector(".tool-toggle").click();
  assert.strictEqual(seen, card);
});

test("a malformed tool row still produces a card", () => {
  // v1.0.104: one unexpected value used to throw and take every remaining tool
  // card with it.
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: undefined,
    name: undefined,
    args: "not json at all",
    status: undefined,
    replay: true,
  });
  assert.ok(card, "a card must still be produced");
  assert.strictEqual(card.getAttribute("data-call"), null);
  assert.strictEqual(card.querySelector(".tool-name").textContent, "tool");
});

// ===== v1.0.126: the approval card =====
//
// The card is built from the SAME builder as a normal tool card, and the same
// spec is used for a live event and for a replayed persisted row. A refusal is
// an ordinary red tool result, not a card.

function approvalSpec(over) {
  return Object.assign({
    id: "appr-1",
    title: "Delete 1 file?",
    subtitle: "delete_file · needs your confirmation",
    badge: "High risk",
    note: "This call has not run. Your choice applies to this one call only.",
    riskLabel: "risk: deletion",
    previewText: "1 item · 10 B · /w/victim.txt",
    remainingText: "9 min left",
    approveText: "Allow once",
    denyText: "Deny",
    approvingText: "Approved — running…",
    denyingText: "Denied",
  }, over || {});
}

test("an awaiting card shows the human title, risk, preview and buttons", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "c-approval",
    name: "delete_file",
    args: '{"path":"victim.txt"}',
    status: "awaiting_approval",
    approval: approvalSpec(),
    replay: true,
  });
  const box = card.querySelector(".approval-card");
  assert.ok(box, "the card must contain .approval-card");
  assert.strictEqual(box.getAttribute("data-approval"), "appr-1");
  assert.strictEqual(card.querySelector(".approval-title").textContent, "Delete 1 file?");
  assert.ok(card.querySelector(".approval-sub").textContent.indexOf("delete_file") !== -1);
  assert.ok(card.querySelector(".approval-badge").textContent.indexOf("High risk") !== -1);
  assert.ok(card.querySelector(".approval-note").textContent.indexOf("this one call") !== -1);
  assert.ok(card.querySelector(".approval-risk").textContent.indexOf("deletion") !== -1);
  assert.ok(card.querySelector(".approval-preview").textContent.indexOf("10 B") !== -1);
  assert.ok(card.querySelector(".approval-remaining").textContent.indexOf("9 min") !== -1);
  const buttons = card.querySelectorAll(".approval-btn");
  assert.strictEqual(buttons.length, 2, "exactly Approve + Deny");
  assert.strictEqual(buttons[0].textContent, "Allow once");
  assert.strictEqual(buttons[1].textContent, "Deny");
});

test("the title mapping is executable and reverting it to generic is red", () => {
  const t = function (key, vars) { return key + "|" + JSON.stringify(vars || {}); };
  const cases = [
    ["delete_file", 3, "approval.title.delete"],
    ["write_file", 1, "approval.title.write"],
    ["edit_file", 1, "approval.title.edit"],
    ["multi_edit", 1, "approval.title.edit"],
    ["run_shell", 1, "approval.title.shell"],
    ["python_exec", 1, "approval.title.shell"],
    ["git_restore", 1, "approval.title.git"],
    ["browser", 1, "approval.title.browser"],
    ["todo_write", 1, "approval.title.generic"],
  ];
  for (const [tool, n, key] of cases) {
    assert.strictEqual(TC.approvalTitle(tool, n, t).split("|")[0], key, tool);
  }
});

test("the builder defaults are the v1.0.127 labels", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "c-bare",
    name: "delete_file",
    args: "{}",
    status: "awaiting_approval",
    approval: { id: "bare" },
  });
  assert.strictEqual(card.querySelector(".approval-title").textContent, "Allow this tool call?");
  const buttons = card.querySelectorAll(".approval-btn");
  assert.strictEqual(buttons[0].textContent, "Allow once");
  assert.strictEqual(buttons[1].textContent, "Deny");
  assert.strictEqual(card.querySelector(".approval-badge").textContent, "High risk");
});

test("one click disables both buttons and calls onDecision once", () => {
  const doc = DOM.createDocument();
  const seen = [];
  const card = TC.buildToolCard(doc, {
    id: "c-approval",
    name: "delete_file",
    args: "{}",
    status: "awaiting_approval",
    approval: approvalSpec(),
  }, {
    onDecision: function (box, id, decision) { seen.push([id, decision]); },
  });
  const approve = card.querySelector('[data-decision="approve"]');
  approve.click();
  approve.click();
  const deny = card.querySelector('[data-decision="deny"]');
  assert.strictEqual(seen.length, 1, "the second click must be ignored locally");
  assert.deepStrictEqual(seen[0], ["appr-1", "approve"]);
  assert.ok(deny.disabled, "both buttons must be disabled after a decision");
  assert.ok(card.querySelector(".approval-state"), "a local 'deciding' state is shown");
});

test("a denied finish removes the card — the denial is a normal red result", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "c-approval",
    name: "delete_file",
    args: "{}",
    status: "awaiting_approval",
    approval: approvalSpec(),
  });
  assert.ok(card.querySelector(".approval-card"));
  TC.finishApproval(card, "denied");
  assert.strictEqual(card.querySelector(".approval-card"), null, "no card after a refusal");
});

test("a 409 marks the card invalid and never 'approved'", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "c-approval",
    name: "delete_file",
    args: "{}",
    status: "awaiting_approval",
    approval: approvalSpec(),
  });
  const approve = card.querySelector('[data-decision="approve"]');
  approve.click();
  TC.approvalFailed(card, "This approval is no longer valid");
  const box = card.querySelector(".approval-card");
  assert.ok(box.classList.contains("invalid"), "the card must be invalid");
  assert.ok(!box.classList.contains("approved"), "a failed click must NOT look approved");
  assert.ok(box.querySelector(".approval-state").textContent.indexOf("no longer valid") !== -1);
  assert.ok(card.querySelector('[data-decision="approve"]').disabled);
});

// ===== v3.0.8 (B-16): "parameters unavailable" is not "failed" =====
//
// The user's screenshot: "Tool - parameters unavailable - failed" in red with a red left edge,
// while the kernel's status for all 13 calls of that session was `ok` and
// `error` was null. 3.0.3 fixed the rule (only the terminal status decides
// failure) in updateRow and left three renderers behind: the row text, the
// row's DOM, and the card's failed flag. These two tests run the card builder
// itself, which is the only place that sets the flag on a NEW card.

test("a card whose parameters are unavailable is not marked failed", () => {
  const doc = DOM.createDocument();
  // The user's real call, verbatim: an MCP tool, status ok, nothing printable
  // in the arguments ({"args":[...]} is not a key the row prints).
  const card = TC.buildToolCard(doc, {
    id: "mcp-0-call_1",
    name: "mcp__bili__status",
    args: "{}",
    status: "ok",
    ms: 42,
    result: '{"ok": true, "data": {"logged_in": true}}',
  });
  assert.strictEqual(card.dataset.failed, undefined, "a successful call must not carry the failed flag");
  assert.strictEqual(card.getAttribute("data-failed"), null, "and no red edge may be drawn");
  const row = card.querySelector(".tool-line");
  assert.ok(row, "the card must have a row");
  assert.ok(row.textContent.indexOf("failed") === -1, "no failure mark: " + row.textContent);
  assert.ok(
    row.textContent.indexOf("mcp__bili__status") !== -1,
    ".tool-name is hidden, so the row is the only place the tool can be named: " + row.textContent
  );
  // The full sentence ("<tool> - parameters unavailable") is pinned in the Rust suites,
  // which load the shared table (v301_r24_tool_row / v300_tool_line_cli).
  // This harness runs tool_card.js on its own, without tool_text.js, so the
  // table's tail is empty here — the tool's NAME and the absence of a failure
  // mark are still both visible and both catch the old renderer.
});

test("a card whose call failed still carries the mark", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "run-0-call_1",
    name: "run_shell",
    args: '{"command":"make"}',
    status: "error",
    ms: 42,
    result: "boom",
  });
  assert.strictEqual(card.dataset.failed, "1", "a failed call keeps the flag");
  const row = card.querySelector(".tool-line");
  assert.ok(row.textContent.indexOf("Failed") !== -1, "and the marker: " + row.textContent);
});

test("an approved running card keeps one line of state", () => {
  const doc = DOM.createDocument();
  const card = TC.buildToolCard(doc, {
    id: "c-approval",
    name: "delete_file",
    args: "{}",
    status: "awaiting_approval",
    approval: approvalSpec(),
  });
  TC.approvalResult(card, "Approved — running…");
  TC.finishApproval(card, "ok");
  const box = card.querySelector(".approval-card");
  assert.ok(box.classList.contains("approved"));
  assert.ok(card.dataset.approved === "1");
});
