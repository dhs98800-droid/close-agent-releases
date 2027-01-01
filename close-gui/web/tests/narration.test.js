// v5.0 — model narration notes: quiet annotation, deduped by call_id/text,
// attached next to the narrated tool card or the assistant bubble, never a
// tool card or conversation bubble, and never counted by the activity block.
const test = require("node:test");
const assert = require("node:assert");
const { makeHarness } = require("./activity_harness.js");

test("live narration attaches after the matching tool card and dedupes by call_id", () => {
  const h = makeHarness();
  h.userTurn("inspect the repo");
  h.sandbox.CloseActivity.onEvent({ type: "status_changed", status: "running", task_id: "t1" });
  const card = h.toolStart("call-9", "mcp__demo__tool", { path: "x" });
  const evt = { type: "narration", task_id: "t1", call_id: "call-9", text: "Checking what the external tool returned." };
  h.sandbox.CloseActivity.onEvent(evt);
  const notes = h.messageList.querySelectorAll(".narration-note");
  assert.strictEqual(notes.length, 1, "one quiet note is added");
  const note = notes[0];
  assert.strictEqual(note.getAttribute("data-author"), "model");
  assert.strictEqual(note.getAttribute("data-call-id"), "call-9");
  assert.ok(/Note/.test(note.textContent), "the label comes from activity.narration.label: " + note.textContent);
  assert.ok(/Checking what the external tool returned/.test(note.textContent));
  assert.ok(!note.classList.contains("tool-card"), "not a tool card");
  assert.ok(!note.classList.contains("bubble"), "not a conversation bubble");
  // It sits right after the narrated card (group body or transcript level).
  assert.strictEqual(note.parentElement, card.parentElement);
  assert.strictEqual(note.previousElementSibling.getAttribute("data-call"), "call-9");
  // Reconnect replay of the same frame must not duplicate it.
  h.sandbox.CloseActivity.onEvent(evt);
  h.sandbox.CloseActivity.onEvent(evt);
  assert.strictEqual(h.messageList.querySelectorAll(".narration-note").length, 1, "same call_id is not painted twice");
  // A narration is not activity work: the summary counts stay unchanged.
  const label = h.messageList.querySelector(".turn-head-label").textContent;
  assert.ok(!/Note/.test(label), "narration never enters the summary: " + label);
  assert.strictEqual(h.messageList.querySelectorAll(".tool-card").length, 1, "narration is not a tool call");
});

test("narration without a call_id attaches after the last assistant bubble and dedupes by text", () => {
  const h = makeHarness();
  h.sandbox.appendAssistant("Here is the answer.");
  h.sandbox.appendAssistantFlush();
  const evt = { type: "narration", task_id: null, call_id: null, text: "I interpreted the request as a refactor." };
  h.sandbox.CloseActivity.onEvent(evt);
  const notes = h.messageList.querySelectorAll(".narration-note");
  assert.strictEqual(notes.length, 1);
  const bubble = h.messageList.querySelector(".msg.assistant .bubble");
  assert.strictEqual(notes[0].parentElement, bubble, "the note lives in the assistant bubble");
  assert.ok(bubble.querySelector(".md-body"), "the answer body stays untouched");
  assert.ok(!bubble.querySelector(".md-body .narration-note"), "the note is not inside the markdown body");
  h.sandbox.CloseActivity.onEvent(evt);
  assert.strictEqual(h.messageList.querySelectorAll(".narration-note").length, 1, "same text without call_id dedupes");
});

test("history replay of a [narration] system row uses the same note renderer", () => {
  const h = makeHarness();
  const host = h.document.createElement("div");
  const card = h.sandbox.buildToolCard({ id: "call-3", name: "mcp__x__y", args: "{}", status: "ok", ms: 2, result: "ok", replay: true });
  card.dataset.toolState = "ok";
  card.dataset.status = "ok";
  card.dataset.finalized = "1";
  host.appendChild(card);
  h.sandbox.renderOneHistoryEntry({
    role: "system",
    content: '[narration] {"text":"I called an external tool to check.","call_id":"call-3"}'
  }, host);
  const notes = host.querySelectorAll(".narration-note");
  assert.strictEqual(notes.length, 1, "the persisted row renders a note");
  assert.strictEqual(notes[0].getAttribute("data-author"), "model");
  assert.strictEqual(notes[0].parentElement, host);
  assert.strictEqual(notes[0].previousElementSibling, card, "replayed note lands after its tool card");
  // A second identical row is deduped by call_id.
  h.sandbox.renderOneHistoryEntry({
    role: "system",
    content: '[narration] {"text":"I called an external tool to check.","call_id":"call-3"}'
  }, host);
  assert.strictEqual(host.querySelectorAll(".narration-note").length, 1);
});

test("unmapped frames are logged once per type and never painted into the transcript", () => {
  const h = makeHarness();
  const C = h.sandbox.CloseActivity;
  assert.strictEqual(C.onUnmappedFrame({ type: "brand_new_event" }), true);
  assert.strictEqual(C.onUnmappedFrame({ type: "brand_new_event" }), false, "dedupe by frame type");
  assert.strictEqual(h.messageList.children.length, 0, "no transcript noise for unmapped frames");
});
