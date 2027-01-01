// v5.3.1 (T07) — the approval card: remember tick, risk explanation, and the
// keyboard entry point. Drives the shipped CloseToolCard.buildApproval in the
// VM harness with the real DOM shim and real i18n strings.
const test = require("node:test");
const assert = require("node:assert");
const { makeHarness } = require("./activity_harness.js");

function card(h, extra) {
  const spec = Object.assign({
    id: "ap-1",
    title: "Run this command?",
    subtitle: "run_shell · needs your confirmation",
    riskLabel: "risk: deletion",
    riskExplanation: "Files or directories are removed; what is gone may not come back.",
    rememberText: "Remember this choice for this command (or tool)",
    previewText: "1 item",
    approveText: "Allow once",
    denyText: "Deny",
    note: "This call has not run.",
  }, extra || {});
  const decisions = [];
  const box = h.sandbox.CloseToolCard.buildApproval(h.document, spec, {
    onDecision: function (b, id, d, remember) {
      decisions.push({ id: id, d: d, remember: remember });
    },
  });
  return { box: box, decisions: decisions, spec: spec };
}

test("the card shows the remember tick and the risk explanation", () => {
  const h = makeHarness();
  const { box, spec } = card(h);
  const tick = box.querySelector(".approval-remember-box");
  assert.ok(tick, "the remember tick exists");
  assert.strictEqual(tick.type, "checkbox", "the tick is a checkbox, not a button");
  assert.ok(!tick.checked, "unticked by default: one call only");
  const label = box.querySelector(".approval-remember span");
  assert.strictEqual(label.textContent, spec.rememberText);
  const explanation = box.querySelector(".approval-risk-explanation");
  assert.ok(explanation, "the risk explanation exists");
  assert.strictEqual(explanation.textContent, spec.riskExplanation);
});

test("the keyboard entry point answers through the same decide path", () => {
  const h = makeHarness();
  const { box, decisions } = card(h);
  assert.strictEqual(typeof box.__closeDecide, "function", "Enter/Esc route exists");
  box.__closeDecide("approve", true);
  assert.deepStrictEqual(decisions, [{ id: "ap-1", d: "approve", remember: true }]);
  // A busy card ignores everything: no double answers.
  box.__closeDecide("deny", true);
  assert.strictEqual(decisions.length, 1, "a busy card does not answer twice");
});

test("the tick state rides with the answer, and a card without the fields still renders", () => {
  const h = makeHarness();
  const { box, decisions } = card(h, { riskExplanation: "", rememberText: "" });
  assert.ok(box.querySelector(".approval-remember-box"), "the tick exists even with a blank label");
  assert.ok(
    !box.querySelector(".approval-risk-explanation"),
    "no explanation block when the backend ships none and the class is unknown"
  );
  const tick = box.querySelector(".approval-remember-box");
  tick.checked = true;
  box.__closeDecide("deny", tick.checked);
  assert.deepStrictEqual(decisions, [{ id: "ap-1", d: "deny", remember: true }]);
});
