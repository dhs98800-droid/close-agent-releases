// v3.2 (agent loop parity) — live agent-loop status chip.
//
// Shows the backend turn/step state machine phase, inbox queue depths
// (followup / steer / inject) and the model-request retry state, driven by
// the SSE loop_state / retry_scheduled / retry_started / turn_outcome events.
// Kept in its own file so the five client slices stay under the 4000-line cap.
(function () {
  "use strict";
  if (typeof document === "undefined") return;

  var state = {
    visible: false,
    turn: 0,
    step: 0,
    phase: "idle",
    queuedTurn: 0,
    queuedStep: 0,
    retry: null,
    retrySeq: 0,
    hideTimer: 0
  };
  var chip = null;
  var textEl = null;
  var dotEl = null;

  function isZh() {
    try {
      var lang = (document.documentElement && document.documentElement.lang) || "";
      if (lang) return lang.toLowerCase().indexOf("zh") === 0;
      return (navigator.language || "").toLowerCase().indexOf("zh") === 0;
    } catch (e) {
      return true;
    }
  }

  function ensureStyle() {
    if (document.getElementById("loop-status-style")) return;
    var style = document.createElement("style");
    style.id = "loop-status-style";
    // v4.0.1: design tokens instead of a dark hard-coded pill, and the chip
    // yields to an open approval card so it never sits on the decision buttons.
    style.textContent =
      "#loop-status{position:fixed;right:18px;bottom:84px;z-index:35;display:none;" +
      "align-items:center;gap:7px;max-width:min(440px,calc(100vw - 36px));" +
      "padding:5px 11px;border-radius:var(--r-pill);font:12px/1.35 var(--mono);" +
      "background:var(--paper-raised);color:var(--muted);" +
      "border:1px solid var(--edge);box-shadow:var(--shadow-sm);" +
      "pointer-events:none;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;opacity:.94}" +
      "#loop-status.show{display:inline-flex}" +
      "body.has-approval #loop-status{display:none !important}" +
      "#loop-status .ls-dot{width:7px;height:7px;border-radius:50%;background:var(--ghost);flex:none}" +
      "#loop-status.running .ls-dot{background:var(--accent);animation:ls-pulse 1.2s ease-in-out infinite}" +
      "#loop-status.retrying .ls-dot{background:var(--warn)}" +
      "#loop-status.queued .ls-dot{background:var(--ok)}" +
      "@keyframes ls-pulse{0%,100%{opacity:.35}50%{opacity:1}}";
    (document.head || document.documentElement).appendChild(style);
  }

  function ensureChip() {
    if (chip && document.body && document.body.contains(chip)) return;
    if (!document.body) return;
    ensureStyle();
    chip = document.createElement("div");
    chip.id = "loop-status";
    chip.setAttribute("role", "status");
    chip.setAttribute("aria-live", "polite");
    dotEl = document.createElement("span");
    dotEl.className = "ls-dot";
    textEl = document.createElement("span");
    textEl.className = "ls-text";
    chip.appendChild(dotEl);
    chip.appendChild(textEl);
    document.body.appendChild(chip);
  }

  function phaseLabel(phase) {
    var key = "loop.phase." + (phase || "idle");
    var v = (typeof t === "function") ? t(key) : key;
    return (v && v !== key) ? v : (phase || "idle");
  }

  function render() {
    ensureChip();
    if (!chip || !textEl) return;
    var parts = [];
    if (state.turn > 0) {
      parts.push(t("loop.turnStep", { turn: state.turn, step: state.step }));
    }
    parts.push(phaseLabel(state.phase));
    if (state.queuedTurn > 0 || state.queuedStep > 0) {
      parts.push(t("loop.queued", { followup: state.queuedTurn, steer: state.queuedStep }));
    }
    if (state.retry) {
      var r = state.retry;
      if (r.started) {
        parts.push(t("loop.retryStarting", { retry: r.retry }));
      } else {
        var limit = r.max_retries ? "/" + r.max_retries : "";
        parts.push(t("loop.retryBackoff", { retry: r.retry, limit: limit, code: r.code, ms: r.delay_ms }));
      }
    }
    textEl.textContent = parts.join(" — ");
    chip.classList.toggle("show", state.visible);
    chip.classList.toggle("running", state.phase !== "idle" && state.phase !== "turn_stopping");
    chip.classList.toggle("retrying", !!state.retry);
    chip.classList.toggle("queued", state.queuedTurn > 0 || state.queuedStep > 0);
    chip.title = textEl.textContent || "";
  }

  function scheduleHide(ms) {
    if (state.hideTimer) clearTimeout(state.hideTimer);
    state.hideTimer = setTimeout(function () {
      state.hideTimer = 0;
      state.visible = false;
      state.retry = null;
      state.phase = "idle";
      render();
    }, ms);
  }

  function onStreamEvent(evt) {
    if (!evt || typeof evt !== "object") return;
    if (evt.task_id && typeof currentSessionId !== "undefined" && currentSessionId &&
        typeof taskSessionFor === "function") {
      var owner = taskSessionFor(evt);
      if (owner && owner !== currentSessionId) return;
    }
    switch (evt.type) {
      case "loop_state":
        if (state.hideTimer) { clearTimeout(state.hideTimer); state.hideTimer = 0; }
        state.turn = Number(evt.turn) || 0;
        state.step = Number(evt.step) || 0;
        state.phase = String(evt.phase || "idle");
        state.queuedTurn = Number(evt.queued_turn) || 0;
        state.queuedStep = Number(evt.queued_step) || 0;
        state.visible = state.phase !== "idle" || state.queuedTurn > 0 || state.queuedStep > 0;
        if (state.phase === "idle") state.retry = null;
        render();
        break;
      case "retry_scheduled":
        state.retrySeq += 1;
        state.retry = {
          seq: state.retrySeq,
          retry: Number(evt.retry) || 0,
          max_retries: evt.max_retries == null ? null : Number(evt.max_retries),
          delay_ms: Number(evt.delay_ms) || 0,
          code: String(evt.code || ""),
          started: false
        };
        state.visible = true;
        render();
        break;
      case "retry_started":
        state.retry = {
          retry: Number(evt.retry) || 0,
          max_retries: state.retry ? state.retry.max_retries : null,
          delay_ms: 0,
          code: state.retry ? state.retry.code : "",
          started: true
        };
        state.visible = true;
        render();
        break;
      case "turn_outcome":
      case "cancelled":
      case "assistant_done":
        state.retry = null;
        state.phase = "idle";
        state.visible = state.queuedTurn > 0 || state.queuedStep > 0;
        render();
        scheduleHide(2500);
        break;
      case "status_changed":
        if (evt.status && evt.status !== "running") {
          state.retry = null;
          state.phase = "idle";
          state.visible = false;
          render();
        }
        break;
      default:
        break;
    }
  }

  window.LoopStatus = {
    onStreamEvent: onStreamEvent,
    reset: function () {
      state.visible = false;
      state.turn = 0;
      state.step = 0;
      state.phase = "idle";
      state.queuedTurn = 0;
      state.queuedStep = 0;
      state.retry = null;
      render();
    },
    snapshot: function () {
      return {
        visible: state.visible, turn: state.turn, step: state.step, phase: state.phase,
        queued_turn: state.queuedTurn, queued_step: state.queuedStep, retry: state.retry
      };
    }
  };
})();
