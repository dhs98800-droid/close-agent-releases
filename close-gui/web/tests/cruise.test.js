// v5.3.1: Cruise Mode front-end contract.
//
// Loads the shipped web/cruise.js under a VM with the repo's DOM shim, a
// scripted fetch and fake timers. No DOM library, no browser: the real
// script runs, real clicks are dispatched, and the assertions cover:
//
//   * the four states (off / on / cruising / paused) on the button and the
//     ARIA attributes;
//   * the persistent status line (round, usage, pause reason, completed);
//   * the one-click Stop / Resume / Turn off actions and their REST bodies;
//   * the pending lock while a switch is in flight;
//   * session switches dropping stale responses;
//   * dictionary registration without overwriting existing keys.
//
// Run with: node --test close-gui/web/tests/cruise.test.js

const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const SOURCE = fs.readFileSync(path.join(__dirname, "..", "cruise.js"), "utf8");

function findById(root, id) {
  if (!root) return null;
  if (root.getAttribute && root.getAttribute("id") === id) return root;
  const kids = root.children || [];
  for (let i = 0; i < kids.length; i += 1) {
    const hit = findById(kids[i], id);
    if (hit) return hit;
  }
  return null;
}

function deferred() {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
}

function makeTimers() {
  let seq = 1;
  const timeouts = new Map();
  const intervals = new Map();
  return {
    setTimeout(fn, ms) { const id = seq++; timeouts.set(id, { fn, ms }); return id; },
    clearTimeout(id) { timeouts.delete(id); },
    setInterval(fn, ms) { const id = seq++; intervals.set(id, { fn, ms }); return id; },
    clearInterval(id) { intervals.delete(id); },
    fireTimeouts() {
      const items = Array.from(timeouts.values());
      timeouts.clear();
      items.forEach((t) => t.fn());
    },
    fireIntervals() {
      Array.from(intervals.values()).forEach((t) => t.fn());
    },
    pendingTimeouts() { return timeouts.size; },
  };
}

function makeFetch(queue) {
  const calls = [];
  function fetchStub(url, opts) {
    const method = (opts && opts.method) || "GET";
    const body = opts && opts.body ? JSON.parse(opts.body) : null;
    calls.push({ url: String(url), method, body });
    let item = queue.length ? queue.shift() : { ok: true };
    if (typeof item === "function") item = item(url, opts);
    if (item && item.deferred) {
      return item.deferred.promise.then((b) => ({ status: 200, json: () => Promise.resolve(b) }));
    }
    return Promise.resolve({ status: 200, json: () => Promise.resolve(item) });
  }
  fetchStub.calls = calls;
  fetchStub.queue = queue;
  return fetchStub;
}

function makeOff(extra) {
  return Object.assign({
    ok: true, session_id: "s1", enabled: false, state: "off", round: 0,
    last_round: 0, stalls: 0, tokens_used: 0, elapsed_secs: 0, last_outcome: null,
    limits: { max_rounds: 200, max_continuations: 200, max_stalls: 3, token_budget: 5000000, continue_prompt: "Continue" },
  }, extra || {});
}

function boot(opts) {
  opts = opts || {};
  const doc = DOM.createDocument();
  const btn = doc.createElement("button");
  btn.setAttribute("id", "cruise-btn");
  btn.className = "cruise-btn";
  const dot = doc.createElement("span");
  dot.className = "cruise-dot";
  btn.appendChild(dot);
  const label = doc.createElement("span");
  label.className = "cruise-label";
  label.textContent = "Cruise";
  btn.appendChild(label);
  const note = doc.createElement("div");
  note.setAttribute("id", "cruise-note");
  note.className = "cruise-note hidden";
  doc.body.appendChild(btn);
  doc.body.appendChild(note);
  doc.getElementById = function (id) { return findById(doc.body, id); };
  doc.readyState = "complete";

  const timers = makeTimers();
  const queue = (opts.responses || []).slice();
  const fetchStub = makeFetch(queue);
  const sandbox = {
    console: { log() {}, warn() {}, error() {}, debug() {} },
    document: doc,
    navigator: { language: "en" },
    fetch: fetchStub,
    apiUrl: (p) => p,
    setTimeout: timers.setTimeout,
    clearTimeout: timers.clearTimeout,
    setInterval: timers.setInterval,
    clearInterval: timers.clearInterval,
    UI_STRINGS: opts.strings || { en: {} },
    currentLang: "en",
  };
  if (opts.currentSessionId !== null) sandbox.currentSessionId = opts.currentSessionId || "s1";
  if (typeof opts.newSession === "function") sandbox.newSession = opts.newSession;
  sandbox.window = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(SOURCE, sandbox, { filename: "cruise.js" });
  return { sandbox, doc, btn, label, note, timers, fetch: fetchStub, api: sandbox.CruiseMode };
}

function noteText(env) {
  const span = findById(env.note, "cruise-note-text");
  const all = env.note.children || [];
  for (let i = 0; i < all.length; i += 1) {
    if (String(all[i].className || "").indexOf("cruise-note-text") !== -1) return all[i].textContent;
  }
  return span ? span.textContent : env.note.textContent;
}

const flush = async (n) => {
  const rounds = n || 5;
  for (let i = 0; i < rounds; i += 1) await new Promise((r) => setImmediate(r));
};

test("initial GET renders the off state and registers dictionary keys without overwriting", async () => {
  const env = boot({
    strings: { en: { "cruise.label.on": "Custom on" } },
    responses: [makeOff()],
  });
  await flush();
  assert.equal(env.fetch.calls.length, 1);
  assert.equal(env.fetch.calls[0].method, "GET");
  assert.equal(env.fetch.calls[0].url, "/api/sessions/s1/cruise");
  assert.equal(env.label.textContent, "Cruise");
  assert.equal(env.btn.getAttribute("aria-pressed"), "false");
  assert.equal(env.btn.getAttribute("data-state"), "off");
  assert.equal(env.btn.disabled, false);
  assert.equal(env.note.className.includes("hidden"), true);
  assert.equal(env.api.isEnabled(), false);
  assert.equal(env.api.isKnown(), true);
  // A dictionary swap receives the Cruise keys; an existing translation wins.
  assert.equal(env.sandbox.UI_STRINGS.en["cruise.action.resume"], "Resume");
  assert.equal(env.sandbox.UI_STRINGS.en["cruise.label.on"], "Custom on");
});

test("GET armed renders 'Cruise on' and a click turns Cruise off", async () => {
  const env = boot({
    responses: [
      makeOff({ enabled: true, state: "on" }),
      makeOff({ enabled: false, state: "off" }),
    ],
  });
  await flush();
  assert.equal(env.label.textContent, "Cruise on");
  assert.equal(env.btn.classList.contains("active"), true);
  assert.equal(env.btn.getAttribute("aria-pressed"), "true");
  assert.equal(env.api.phase(), "on");

  env.btn.click();
  await flush();
  const post = env.fetch.calls[1];
  assert.equal(post.method, "POST");
  assert.equal(post.url, "/api/sessions/s1/cruise");
  assert.deepEqual(post.body, { action: "off" });
  assert.equal(env.api.phase(), "off");
  assert.equal(env.label.textContent, "Cruise");
  assert.equal(noteText(env), "Cruise Mode off.");
});

test("toggle from off posts action on and locks the button while pending", async () => {
  const env = boot({ responses: [makeOff()] });
  await flush();
  const gate = deferred();
  env.fetch.queue.push({ deferred: gate });
  env.btn.click();
  assert.equal(env.btn.disabled, true, "button locks while the switch is in flight");
  assert.equal(env.btn.getAttribute("aria-busy"), "true");
  assert.equal(env.api.state().pending, true);
  // A second click while pending must not send another request.
  env.btn.click();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.equal(posts.length, 1);
  assert.deepEqual(posts[0].body, { action: "on" });
  gate.resolve(makeOff({ enabled: true, state: "on" }));
  await flush();
  assert.equal(env.btn.disabled, false);
  assert.equal(env.label.textContent, "Cruise on");
  assert.equal(noteText(env), "Cruise Mode on. The agent keeps working across rounds until it finishes or hands back to you.");
});

test("cruise_continued renders round, usage and a one-click Stop that pauses", async () => {
  const env = boot({
    responses: [
      makeOff({ enabled: true, state: "on" }),
      makeOff({
        enabled: true, state: "paused", round: 0, last_round: 2,
        last_outcome: {
          code: "paused_by_user",
          message: "Cruise paused: you stopped the run. Resume to continue.",
          round: 2,
        },
      }),
    ],
  });
  await flush();
  env.api.onEvent({
    type: "cruise_continued", session_id: "s1", task_id: "t1", round: 2,
    max_rounds: 200, tokens_used: 12000, elapsed_secs: 75,
  });
  assert.equal(env.label.textContent, "Cruising");
  assert.equal(env.btn.classList.contains("cruising"), true);
  assert.equal(env.btn.getAttribute("data-state"), "cruising");
  assert.match(env.btn.title, /round 2/);
  assert.equal(env.note.className.includes("hidden"), false);
  assert.match(noteText(env), /round 2 of 200/);
  assert.match(noteText(env), /12K tokens/);
  assert.match(noteText(env), /1m 15s/);
  const stop = findById(env.note, "cruise-note-stop");
  assert.ok(stop, "the status line carries a Stop button");
  assert.equal(stop.textContent, "Stop");

  // Clicking the Cruise button while cruising pauses (not off).
  env.btn.click();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.deepEqual(posts[posts.length - 1].body, { action: "pause" });
  assert.equal(env.api.phase(), "paused");
  assert.equal(env.label.textContent, "Cruise paused");
  assert.equal(env.btn.classList.contains("paused"), true);
  assert.match(noteText(env), /Cruise paused: you stopped the turn\./);
  assert.ok(findById(env.note, "cruise-note-resume"));
  assert.ok(findById(env.note, "cruise-note-off"));
  assert.equal(findById(env.note, "cruise-note-stop"), null);
});

test("the status-line Stop button posts pause", async () => {
  const env = boot({ responses: [makeOff({ enabled: true, state: "on" })] });
  await flush();
  env.api.onEvent({ type: "cruise_continued", session_id: "s1", task_id: "t1", round: 1, max_rounds: 200, tokens_used: 0, elapsed_secs: 0 });
  env.fetch.queue.push(makeOff({
    enabled: true, state: "paused", round: 1,
    last_outcome: { code: "paused_by_user", message: "Cruise paused: you stopped the run. Resume to continue.", round: 1 },
  }));
  findById(env.note, "cruise-note-stop").click();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.equal(posts.length, 1);
  assert.deepEqual(posts[0].body, { action: "pause" });
  assert.equal(env.api.phase(), "paused");
});

test("a guardrail pause shows the localized reason and Resume starts round 1", async () => {
  const env = boot({
    responses: [
      makeOff({ enabled: true, state: "cruising", round: 3, tokens_used: 500, elapsed_secs: 9 }),
      makeOff({ enabled: true, state: "cruising", round: 1 }),
    ],
  });
  await flush();
  assert.equal(env.label.textContent, "Cruising");
  env.api.onEvent({
    type: "cruise_state_changed", session_id: "s1", enabled: true, phase: "paused",
    reason: "Cruise stopped: no progress for 3 consecutive rounds.",
    reason_code: "no_progress", round: 3, tokens_used: 500, elapsed_secs: 9,
  });
  assert.equal(env.api.phase(), "paused");
  assert.equal(env.label.textContent, "Cruise paused");
  assert.equal(env.api.state().lastOutcome.code, "no_progress");
  assert.equal(
    noteText(env),
    "Cruise paused: no progress for 3 consecutive rounds."
  );
  const resume = findById(env.note, "cruise-note-resume");
  assert.ok(resume);
  assert.equal(resume.textContent, "Resume");
  resume.click();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.deepEqual(posts[0].body, { action: "resume" });
  assert.equal(env.api.phase(), "cruising");
  assert.equal(env.api.state().round, 1);
  assert.match(noteText(env), /round 1 of 200/);
});

test("Turn off in the paused line posts action off", async () => {
  const env = boot({ responses: [makeOff({ enabled: true, state: "paused", last_outcome: { code: "awaiting_user", message: "Cruise paused: waiting for you.", round: 0 } })] });
  await flush();
  assert.equal(env.label.textContent, "Cruise paused");
  assert.equal(noteText(env), "Cruise paused: the model ended its turn and is waiting for you.");
  env.fetch.queue.push(makeOff());
  findById(env.note, "cruise-note-off").click();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.deepEqual(posts[0].body, { action: "off" });
  assert.equal(env.api.phase(), "off");
  assert.equal(env.label.textContent, "Cruise");
});

test("model completion returns to armed with a 'task finished' line, never cruising", async () => {
  const env = boot({ responses: [makeOff({ enabled: true, state: "cruising", round: 1 })] });
  await flush();
  env.api.onEvent({ type: "cruise_completed", session_id: "s1", round: 1 });
  assert.equal(env.api.phase(), "on");
  assert.equal(env.label.textContent, "Cruise on");
  assert.equal(env.btn.classList.contains("cruising"), false);
  assert.equal(env.btn.classList.contains("active"), true);
  assert.equal(noteText(env), "Task finished. Cruise stays on for the next task.");
  assert.equal(findById(env.note, "cruise-note-stop"), null);

  // A duplicate status event from another bridge must not wipe the line.
  env.api.onEvent({ type: "status_changed", status: "running", task_id: "t2" });
  assert.equal(noteText(env), "Task finished. Cruise stays on for the next task.");
  // A real new task (the backend retires the old chain) clears the line, quietly.
  env.api.onEvent({ type: "cruise_state_changed", session_id: "s1", enabled: true, phase: "on", reason_code: "new_task", round: 0 });
  assert.equal(env.note.className.includes("hidden"), true);
  assert.equal(env.api.phase(), "on");
});

test("a refreshed paused page renders the persisted reason from GET", async () => {
  const env = boot({
    responses: [makeOff({
      enabled: true, state: "paused", round: 0, last_round: 2, tokens_used: 3000, elapsed_secs: 40,
      last_outcome: { code: "interrupted", message: "Cruise paused: the app restarted while a round was running. Resume to continue.", round: 2 },
    })],
  });
  await flush();
  assert.equal(env.label.textContent, "Cruise paused");
  assert.equal(env.api.phase(), "paused");
  assert.match(noteText(env), /the previous session ended before the chain finished/);
  assert.ok(findById(env.note, "cruise-note-resume"));
  assert.ok(findById(env.note, "cruise-note-off"));
});

test("events for another conversation never move this window's button", async () => {
  const env = boot({ responses: [makeOff()] });
  await flush();
  env.api.onEvent({ type: "cruise_continued", session_id: "other", task_id: "t9", round: 4 });
  env.api.onEvent({ type: "cruise_completed", session_id: "other", round: 4 });
  env.api.onEvent({
    type: "cruise_state_changed", session_id: "other", enabled: true, phase: "paused",
    reason_code: "no_progress", reason: "Cruise stopped: no progress.", round: 4,
  });
  assert.equal(env.api.phase(), "off");
  assert.equal(env.label.textContent, "Cruise");
});

test("switching conversations drops a late answer for the previous one", async () => {
  const s1 = deferred();
  const s2 = deferred();
  const env = boot({ responses: [{ deferred: s1 }, { deferred: s2 }] });
  assert.equal(env.fetch.calls.length, 1);
  env.sandbox.currentSessionId = "s2";
  env.api.setSession("s2");
  await flush(2);
  assert.equal(env.fetch.calls.length, 2);
  assert.equal(env.fetch.calls[1].url, "/api/sessions/s2/cruise");
  s2.resolve(makeOff({ session_id: "s2", enabled: true, state: "paused", last_outcome: { code: "awaiting_user", message: "Cruise paused: waiting for you.", round: 0 } }));
  await flush();
  assert.equal(env.api.phase(), "paused");
  // The stale answer for s1 (armed, on) must not overwrite s2's paused state.
  s1.resolve(makeOff({ session_id: "s1", enabled: true, state: "on" }));
  await flush();
  assert.equal(env.api.phase(), "paused");
  assert.equal(env.label.textContent, "Cruise paused");
});

test("a failed switch shows the server message and re-reads the truth", async () => {
  const env = boot({
    responses: [
      makeOff({ enabled: true, state: "on" }),
      { ok: false, error: "worker_down", message: "runtime worker unavailable" },
      makeOff({ enabled: true, state: "paused", last_outcome: { code: "worker_unavailable", message: "Cruise paused: the runtime worker is unavailable.", round: 1 } }),
    ],
  });
  await flush();
  env.btn.click();
  await flush();
  assert.equal(env.api.phase(), "paused");
  assert.match(noteText(env), /Cruise paused: the runtime worker is unavailable/);
  assert.equal(env.btn.disabled, false);
  const gets = env.fetch.calls.filter((c) => c.method === "GET");
  assert.equal(gets.length, 2, "a failed switch triggers a fresh GET");
});

test("toggle without a session creates one first, then switches Cruise on", async () => {
  let created = false;
  const env = boot({
    currentSessionId: null,
    responses: [
      makeOff({ session_id: "new1", enabled: false, state: "off" }),
      makeOff({ session_id: "new1", enabled: true, state: "on" }),
    ],
    newSession: function () {
      if (created) return;
      created = true;
      env.sandbox.currentSessionId = "new1";
    },
  });
  await flush();
  env.btn.click();
  await flush(2);
  assert.equal(noteText(env), "Preparing a new conversation...");
  env.timers.fireIntervals();
  await flush();
  const posts = env.fetch.calls.filter((c) => c.method === "POST");
  assert.equal(posts.length, 1);
  assert.equal(posts[0].url, "/api/sessions/new1/cruise");
  assert.deepEqual(posts[0].body, { action: "on" });
  assert.equal(env.api.phase(), "on");
  assert.equal(env.label.textContent, "Cruise on");
});

test("the cruising line without a fixed cap omits the ceiling", async () => {
  const env = boot({
    responses: [makeOff({
      enabled: true, state: "cruising", round: 4,
      limits: { max_rounds: 0, max_continuations: 0, max_stalls: 3, token_budget: 0, continue_prompt: "Continue" },
    })],
  });
  await flush();
  assert.match(noteText(env), /^Cruising - round 4\./);
  assert.doesNotMatch(noteText(env), / of 0/);
});

test("events that land during a resume request win over its stale answer", async () => {
  const env = boot({
    responses: [makeOff({
      enabled: true, state: "paused", round: 0,
      last_outcome: { code: "paused_by_user", message: "Cruise paused: you stopped the run. Resume to continue.", round: 1 },
    })],
  });
  await flush();
  await flush(2);
  const gate = deferred();
  env.fetch.queue.push({ deferred: gate });
  findById(env.note, "cruise-note-resume").click();
  await flush(2);
  assert.equal(env.api.state().pending, true);
  // The resumed round starts and finishes before the HTTP answer arrives.
  env.api.onEvent({ type: "cruise_continued", session_id: "s1", task_id: "t1", round: 1, max_rounds: 200, tokens_used: 0, elapsed_secs: 0 });
  env.api.onEvent({ type: "cruise_completed", session_id: "s1", round: 1 });
  gate.resolve(makeOff({ enabled: true, state: "cruising", round: 1 }));
  await flush();
  assert.equal(env.api.state().pending, false);
  assert.equal(env.api.phase(), "on");
  assert.equal(env.label.textContent, "Cruise on");
  assert.equal(env.api.state().lastOutcome.code, "completed");
  assert.equal(noteText(env), "Task finished. Cruise stays on for the next task.");
});

test("core codes blocked, time_limit and cancelled each have their own sentence", async () => {
  const env = boot({ responses: [makeOff({ enabled: true, state: "cruising", round: 1 })] });
  await flush();
  env.api.onEvent({
    type: "cruise_state_changed", session_id: "s1", enabled: true, phase: "paused",
    reason_code: "blocked", reason: "Cruise paused: the model reported it is blocked.", round: 1,
  });
  assert.equal(noteText(env), "Cruise paused: the model reported it is blocked.");
  env.api.onEvent({
    type: "cruise_state_changed", session_id: "s1", enabled: true, phase: "paused",
    reason_code: "time_limit", reason: "Cruise paused: the round hit the per-turn time limit without progress.", round: 1,
  });
  assert.equal(noteText(env), "Cruise paused: the round hit the per-turn time limit without progress.");
  env.api.onEvent({
    type: "cruise_state_changed", session_id: "s1", enabled: true, phase: "paused",
    reason_code: "cancelled", reason: "Cruise paused: you stopped the turn.", round: 1,
  });
  assert.equal(noteText(env), "Cruise paused: you stopped the turn.");
});

test("the max_continuations alias is read when max_rounds is absent, never a hard-coded 24", async () => {
  const env = boot({
    responses: [makeOff({
      enabled: true, state: "cruising", round: 2,
      limits: { max_continuations: 7, max_stalls: 3, token_budget: 0, continue_prompt: "Continue" },
    })],
  });
  await flush();
  assert.match(noteText(env), /round 2 of 7/);
  assert.equal(env.api.state().roundLimit, 7);
});
