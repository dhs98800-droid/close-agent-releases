// v3.0.6 — the composer's ONE button: Send, or Stop.
//
// The user's report: "it kept working after it said DONE, and the button said
// Send instead of Stop, so I could not stop it — I had to quit the app."
//
// Two separate failures live in that sentence, and this module owns the second:
// the button's state and what a click DOES.
//
// The decision used to be made by the local `busy` flag alone:
//
//   * `busy` is only ever set by a status event or a state snapshot, so any
//     dropped/rewritten event left the button on Send while the turn ran;
//   * the click handler then called `sendTask`, which is how a click meant as
//     "stop" queued yet another message;
//   * and `cancelTask` itself refused to act unless `busy` was true, so there
//     was no way back: the one action that stops a turn was gated on the very
//     flag that was wrong.
//
// The rules here are deliberately data-in / decision-out, so they can be tested
// without a browser (see web/tests/composer_stop.test.js):
//
//   * a live turn (status running/cancelling) ALWAYS renders Stop;
//   * a click on Stop ALWAYS asks the server to cancel, whatever the local
//     flag believes;
//   * a click that looks like Send first ASKS the server whether a turn is
//     live, and cancels if it is. One loopback request is a cheap price for a
//     Stop button that cannot lie.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseComposer = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  // Statuses that mean "a turn is executing right now".
  var LIVE = { running: true, cancelling: true, canceling: true, stopping: true };

  function isLiveStatus(status) {
    return !!LIVE[String(status == null ? "" : status).toLowerCase()];
  }

  /// What the button must show. `stopping` wins because a cancel in flight is
  /// still a live action, and the user must be able to see that it was taken.
  function modeFor(status, stopping) {
    if (stopping) return "stopping";
    return isLiveStatus(status) ? "stop" : "send";
  }

  /// Which live turn does THIS view own?
  ///
  /// The server answers this per session (`GET /api/sessions/running` →
  /// `{running: [session ids]}`). A *global* "something is running" flag — the
  /// process-wide `status` in `/api/state` — answers a different question, and
  /// using it here cancels the wrong conversation: it says "a turn is running"
  /// while the user is looking at a DIFFERENT, idle session, and `/api/cancel`
  /// is absolute (it stops every session). `/api/state`'s
  /// `active_session_id` does not help either: it is the session being
  /// VIEWED (POST /api/session/active), not the one that is running.
  function liveTurnFor(sessionId, runningList) {
    if (!sessionId) return "";
    var list = Array.isArray(runningList) ? runningList : [];
    for (var i = 0; i < list.length; i++) {
      if (String(list[i]) === String(sessionId)) return "running";
    }
    return "";
  }

  /// Ask the server whether a turn is live for THIS view.
  ///
  /// opts: {
  ///   fetchJson,        (url) -> Promise<parsed body>
  ///   currentSessionId, the conversation on screen
  /// }
  /// Resolves to "running" (this view owns a live turn) or "" (it does not).
  /// Every failure degrades to "" — a probe that cannot answer must not turn
  /// a Send click into a cancel.
  function probeLiveTurn(opts) {
    opts = opts || {};
    if (!opts.fetchJson) return null;
    var http;
    try {
      http = opts.fetchJson("/api/sessions/running");
    } catch (e) {
      return null;
    }
    if (!http || typeof http.then !== "function") return null;
    return http
      .then(function (data) {
        return liveTurnFor(opts.currentSessionId, data && data.running);
      })
      .catch(function () {
        return "";
      });
  }

  /// What a click means, given what we believe and what the server just said.
  ///
  /// `live` is the server's answer (a live status string, or ""). A click never
  /// means "send" when either source says the turn is running.
  function clickAction(state) {
    state = state || {};
    if (state.busy) return "cancel";
    if (isLiveStatus(state.live)) return "cancel";
    return "send";
  }

  /// Bind the button once. Everything it needs is injected, so the test drives
  /// the same code the app runs.
  ///
  /// opts: {
  ///   button,          the <button> element
  ///   guard,           optional click-rate guard (returns a wrapped handler)
  ///   isBusy,          () -> boolean, the local belief
  ///   probeLive,       () -> Promise<string>, the server's answer ("" = idle)
  ///   onLive,          (status) -> void, apply the server's live status first
  ///   onSend,          () -> void
  ///   onCancel,        () -> void
  /// }
  function bindClick(opts) {
    opts = opts || {};
    var handler = function () {
      if (opts.isBusy && opts.isBusy()) {
        opts.onCancel();
        return;
      }
      var probe;
      try {
        probe = opts.probeLive ? opts.probeLive() : null;
      } catch (e) {
        probe = null;
      }
      if (!probe || typeof probe.then !== "function") {
        // No way to ask: keep the old behaviour rather than block the user.
        opts.onSend();
        return;
      }
      probe.then(function (live) {
        if (clickAction({ busy: false, live: live }) === "cancel") {
          if (opts.onLive) opts.onLive(live);
          opts.onCancel();
        } else {
          opts.onSend();
        }
      }).catch(function () {
        opts.onSend();
      });
    };
    var wrapped = opts.guard ? opts.guard(handler) : handler;
    if (opts.button && opts.button.addEventListener) {
      opts.button.addEventListener("click", wrapped);
    }
    return wrapped;
  }

  return {
    isLiveStatus: isLiveStatus,
    modeFor: modeFor,
    clickAction: clickAction,
    liveTurnFor: liveTurnFor,
    probeLiveTurn: probeLiveTurn,
    bindClick: bindClick,
  };
});
