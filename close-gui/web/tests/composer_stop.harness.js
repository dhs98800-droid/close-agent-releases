// v3.0.6 behavioural harness: the Send/Stop button obeys the SERVER, not a
// stale local flag — and it obeys THIS conversation, not the process.
//
// Runs under JavaScriptCore (jsc) or Node; no dependency, no DOM library. The
// shipped module (web/composer_state.js) is loaded as-is, a real element is
// built from the repo's DOM shim, and the click handler the app binds is
// clicked here. Nothing is re-implemented.
//
// Why this file exists: the user reported "there was no Stop, only Send, so I
// could not stop it". A source grep passes on the broken build, so the contract
// is pinned by CLICKING the button in the state that used to trap the user.
// Section 7 pins the follow-up regression: a probe that read the PROCESS-wide
// status claimed an idle conversation was live, so a Send click cancelled some
// OTHER conversation's turn.

load("dom.js");
load("composer_state.js");

var failures = [];
var checks = 0;

function ok(cond, msg) {
  checks++;
  if (!cond) failures.push(msg);
}

function eq(actual, expected, msg) {
  checks++;
  if (String(actual) !== String(expected)) {
    failures.push(msg + " (expected " + expected + ", got " + actual + ")");
  }
}

/// A synchronous chainable thenable. bindClick/probeLiveTurn only require
/// .then/.catch, so the click path runs to completion here without a microtask
/// pump — the decisions under test are identical to the ones a real Promise
/// drives in the browser.
function chain(value) {
  var self = {
    __chain: true,
    value: value,
    then: function (fn) {
      var next;
      try {
        next = fn(value);
      } catch (e) {
        failures.push("then callback threw: " + e);
        next = undefined;
      }
      return next && next.__chain ? next : chain(next);
    },
    catch: function () {
      return self;
    },
  };
  return self;
}

function clickHarness(busy, serverStatus, probe) {
  var doc = CloseTestDom.createDocument();
  var button = doc.createElement("button");
  button.textContent = "Send";
  var calls = { send: 0, cancel: 0, probe: 0, live: [] };
  CloseComposer.bindClick({
    button: button,
    isBusy: function () { return !!busy; },
    probeLive: function () {
      calls.probe++;
      return probe ? probe() : chain(serverStatus);
    },
    onLive: function (status) {
      calls.live.push(status);
      // The app applies the server's status to the same button; do it here so
      // the test can assert the label the user would actually see next.
      button.textContent = CloseComposer.modeFor(status, false) === "stop" ? "Stop" : "Send";
    },
    onSend: function () { calls.send++; button.textContent = "Send"; },
    onCancel: function () { calls.cancel++; },
  });
  return { button: button, calls: calls };
}

// ── 1. the label ────────────────────────────────────────────────────────────
eq(CloseComposer.modeFor("running", false), "stop", "a running turn must show Stop");
eq(CloseComposer.modeFor("cancelling", false), "stop", "a cancelling turn is still live");
eq(CloseComposer.modeFor("idle", false), "send", "idle shows Send");
eq(CloseComposer.modeFor("completed", false), "send", "a finished turn shows Send");
eq(CloseComposer.modeFor("cancelled", false), "send", "a stopped turn shows Send again");
eq(CloseComposer.modeFor("running", true), "stopping", "an in-flight Stop says so");

// ── 2. what a click means ───────────────────────────────────────────────────
eq(CloseComposer.clickAction({ busy: true, live: "" }), "cancel", "busy clicks cancel");
eq(CloseComposer.clickAction({ busy: false, live: "running" }), "cancel", "a live turn cancels even when the local flag says idle");
eq(CloseComposer.clickAction({ busy: false, live: "" }), "send", "an idle composer sends");
eq(CloseComposer.clickAction({ busy: false, live: "completed" }), "send", "a finished turn sends");

// ── 3. clicking: the known-busy path ────────────────────────────────────────
(function () {
  var h = clickHarness(true, "");
  h.button.click();
  eq(h.calls.cancel, 1, "a click on Stop must reach the cancel path");
  eq(h.calls.send, 0, "a click on Stop must never send a message");
  eq(h.calls.probe, 0, "a known-busy click must not need the server");
})();

// ── 4. clicking: THE reported state (stale flag, turn really running) ───────
(function () {
  var h = clickHarness(false, "running");
  h.button.click();
  eq(h.calls.cancel, 1, "a stale local flag must not hide the Stop: the click must cancel");
  eq(h.calls.send, 0, "and must not queue another message");
  eq(h.calls.probe, 1, "the click must ask the server");
  eq(h.calls.live.length, 1, "the server's live status must be applied");
  eq(h.calls.live[0], "running", "applied status is the server's");
  eq(h.button.textContent, "Stop", "the button the user sees now says Stop");
})();

// ── 5. clicking: genuinely idle ─────────────────────────────────────────────
(function () {
  var h = clickHarness(false, "");
  h.button.click();
  eq(h.calls.send, 1, "an idle composer sends");
  eq(h.calls.cancel, 0, "and does not cancel");
})();

// ── 6. the rate guard is still honoured (send/stop share one button) ────────
(function () {
  var doc = CloseTestDom.createDocument();
  var button = doc.createElement("button");
  var cancels = 0;
  var guarded = 0;
  CloseComposer.bindClick({
    button: button,
    guard: function (fn) {
      return function () { guarded++; return fn.apply(this, arguments); };
    },
    isBusy: function () { return true; },
    onCancel: function () { cancels++; },
    onSend: function () {},
  });
  button.click();
  eq(guarded, 1, "the guard must wrap the bound handler");
  eq(cancels, 1, "the guarded handler still cancels");
})();

// ── 7. the live-turn probe is PER SESSION ───────────────────────────────────
(function () {
  // The server's per-session answer: only A is running.
  var serverList = ["session-A"];
  var asked = [];
  function fetchJson(url) {
    asked.push(url);
    return chain({ ok: true, running: serverList });
  }

  // (a) the old shape, reproduced explicitly: same server, viewing B.
  function oldProbe(viewed) {
    var state = { status: "running", active_session_id: viewed };
    var st = state.status;
    if (st !== "running" && st !== "cancelling") return "";
    var owner = state.active_session_id;
    if (!viewed || !owner || owner === viewed) return st;
    return "";
  }
  eq(oldProbe("session-B"), "running", "the OLD probe claims B is live while A runs — this is the regression");

  // (b) the shipped probe, same server, viewing B.
  var viewingB = CloseComposer.probeLiveTurn({ fetchJson: fetchJson, currentSessionId: "session-B" });
  eq(viewingB.value, "", "viewing B while A runs: the probe must report B is NOT live");
  // (c) viewing A: it owns the turn.
  var viewingA = CloseComposer.probeLiveTurn({ fetchJson: fetchJson, currentSessionId: "session-A" });
  eq(viewingA.value, "running", "viewing A: the probe must report the live turn");
  // (d) a brand-new chat owns nothing, whatever is running elsewhere.
  var noSession = CloseComposer.probeLiveTurn({ fetchJson: fetchJson, currentSessionId: "" });
  eq(noSession.value, "", "no conversation pinned: the probe owns nothing");
  eq(asked[0], "/api/sessions/running", "the probe must ask the PER-SESSION endpoint");

  // (e) and the click: A running, B on screen -> B's message must be sent.
  var h = clickHarness(false, "", function () {
    return CloseComposer.probeLiveTurn({ fetchJson: fetchJson, currentSessionId: "session-B" });
  });
  h.button.click();
  eq(h.calls.cancel, 0, "A running / B on screen: a click must NOT cancel A's turn");
  eq(h.calls.send, 1, "A running / B on screen: the click must send B's message");
  eq(h.button.textContent, "Send", "B's button stays on Send");
})();

// ── 8. a probe that cannot answer must not cancel ───────────────────────────
(function () {
  var h = clickHarness(false, "", function () { return null; });
  h.button.click();
  eq(h.calls.send, 1, "no probe available: the click sends");
  eq(h.calls.cancel, 0, "no probe available: the click must not cancel");
})();

if (failures.length) {
  print("FAILURES (" + failures.length + " of " + checks + "):");
  for (var i = 0; i < failures.length; i++) print(" - " + failures[i]);
  throw new Error("composer_stop harness failed");
}
print("composer_stop: " + checks + " checks, ALL PASS");
