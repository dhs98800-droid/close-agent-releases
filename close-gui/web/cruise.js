// v5.3.1: Cruise Mode in the desktop front end.
//
// Cruise Mode is a runtime switch, not a prompt. The backend keeps the flag
// on the conversation, decides at every round boundary whether the work
// continues, and starts the next round itself. The chain can also pause: a
// Stop gesture, a guardrail, a failed turn or the model handing control back
// keeps Cruise on but paused with a visible reason, and the user can resume.
//
// This file only mirrors that state: the button beside Send shows whether the
// conversation is off, on (armed), cruising or paused; the click asks the
// backend to switch it; SSE events keep every window in step; and the status
// line under the composer carries the round, usage, the pause reason and the
// one-click Resume / Stop controls.
//
// Every user-visible string lives in CRUISE_STRINGS and is registered (never
// overwritten) into the project's English dictionary catalog, so a later
// dictionary swap can localize the feature without touching this file.

(function () {
  "use strict";

  var CRUISE_STRINGS = {
    en: {
      "cruise.label": "Cruise",
      "cruise.label.on": "Cruise on",
      "cruise.label.cruising": "Cruising",
      "cruise.label.paused": "Cruise paused",
      "cruise.title.off": "Cruise Mode: keep working across rounds; it stops when the model finishes or hands back, when you stop it, or when a guardrail pauses it. Click to turn on.",
      "cruise.title.on": "Cruise Mode is on and idle. The next task keeps going across rounds until the model finishes or hands back. Click to turn off.",
      "cruise.title.cruising": "Cruise Mode is running round {round}. Click to pause.",
      "cruise.title.paused": "Cruise Mode is paused. Click to turn off.",
      "cruise.title.pending": "Switching Cruise Mode...",
      "cruise.aria.off": "Cruise Mode, off. Click to turn on.",
      "cruise.aria.on": "Cruise Mode, on and idle. Click to turn off.",
      "cruise.aria.cruising": "Cruise Mode, running round {round}. Click to pause.",
      "cruise.aria.paused": "Cruise Mode, paused. Click to turn off.",
      "cruise.note.on": "Cruise Mode on. The agent keeps working across rounds until it finishes or hands back to you.",
      "cruise.note.off": "Cruise Mode off.",
      "cruise.note.preparing": "Preparing a new conversation...",
      "cruise.note.fail": "Cruise Mode could not be switched.",
      "cruise.note.failDetail": "Cruise Mode could not be switched: {detail}",
      "cruise.note.cruising": "Cruising - round {round} of {max}. Stops when the model finishes or hands back, you stop it, or a guardrail pauses it.",
      "cruise.note.cruisingOpen": "Cruising - round {round}. Stops when the model finishes or hands back, you stop it, or a guardrail pauses it.",
      "cruise.note.cruisingUsage": "Cruising - round {round} of {max} ({usage}). Stops when the model finishes or hands back, you stop it, or a guardrail pauses it.",
      "cruise.note.cruisingOpenUsage": "Cruising - round {round} ({usage}). Stops when the model finishes or hands back, you stop it, or a guardrail pauses it.",
      "cruise.note.completed": "Task finished. Cruise stays on for the next task.",
      "cruise.note.paused": "Cruise paused: {reason}",
      "cruise.note.resumed": "Cruise resumed - round {round}.",
      "cruise.pause.awaiting_user": "the model ended its turn and is waiting for you.",
      "cruise.pause.blocked": "the model reported it is blocked.",
      "cruise.pause.cancelled": "you stopped the turn.",
      "cruise.pause.paused_by_user": "you stopped the turn.",
      "cruise.pause.failed": "the round failed.",
      "cruise.pause.time_limit": "the round hit the per-turn time limit without progress.",
      "cruise.pause.interrupted": "the previous session ended before the chain finished.",
      "cruise.pause.worker_unavailable": "the runtime worker is unavailable.",
      "cruise.pause.busy": "the conversation was busy.",
      "cruise.pause.no_progress": "no progress for {stalls} consecutive rounds.",
      "cruise.pause.max_continuations": "round limit reached ({rounds} automatic rounds).",
      "cruise.pause.token_budget": "token budget reached ({budget} tokens).",
      "cruise.pause.generic": "the chain stopped.",
      "cruise.action.pause": "Stop",
      "cruise.action.pause.title": "Stop the running round. Cruise stays on and can be resumed.",
      "cruise.action.resume": "Resume",
      "cruise.action.resume.title": "Start a new automatic round for this conversation.",
      "cruise.action.off": "Turn off",
      "cruise.action.off.title": "Turn Cruise Mode off for this conversation.",
      "cruise.action.busy": "Working..."
    }
  };

  function registerStrings() {
    try {
      if (typeof UI_STRINGS !== "undefined" && UI_STRINGS && UI_STRINGS.en) {
        for (var k in CRUISE_STRINGS.en) {
          if (Object.prototype.hasOwnProperty.call(CRUISE_STRINGS.en, k) && UI_STRINGS.en[k] === undefined) {
            UI_STRINGS.en[k] = CRUISE_STRINGS.en[k];
          }
        }
      }
    } catch (e) {}
  }

  function hasKey(key) {
    try {
      if (typeof UI_STRINGS !== "undefined" && UI_STRINGS) {
        var lang = (typeof currentLang !== "undefined" && currentLang) ? currentLang : "en";
        if (UI_STRINGS[lang] && UI_STRINGS[lang][key] !== undefined) return true;
        if (UI_STRINGS.en && UI_STRINGS.en[key] !== undefined) return true;
      }
    } catch (e) {}
    return Object.prototype.hasOwnProperty.call(CRUISE_STRINGS.en, key);
  }

  function fill(template, vars) {
    var s = String(template == null ? "" : template);
    if (!vars) return s;
    for (var k in vars) {
      if (!Object.prototype.hasOwnProperty.call(vars, k)) continue;
      s = s.split("{" + k + "}").join(String(vars[k]));
    }
    return s;
  }

  function cruiseText(key, vars) {
    var s = null;
    try {
      if (typeof UI_STRINGS !== "undefined" && UI_STRINGS) {
        var lang = (typeof currentLang !== "undefined" && currentLang) ? currentLang : "en";
        var d = UI_STRINGS[lang];
        if (d && d[key] !== undefined) s = d[key];
        else if (UI_STRINGS.en && UI_STRINGS.en[key] !== undefined) s = UI_STRINGS.en[key];
      } else if (typeof t === "function") {
        var v = t(key, CRUISE_STRINGS.en[key] || key);
        if (typeof v === "string" && v && v !== key) s = v;
      }
    } catch (e) {}
    if (s == null) s = CRUISE_STRINGS.en[key] || key;
    return fill(s, vars);
  }

  function formatTokens(n) {
    n = Number(n) || 0;
    if (n < 1000) return String(Math.round(n));
    if (n < 1000000) return (Math.round(n / 100) / 10) + "K";
    return (Math.round(n / 100000) / 10) + "M";
  }

  function formatElapsed(secs) {
    secs = Math.max(0, Math.floor(Number(secs) || 0));
    if (secs < 60) return secs + "s";
    var m = Math.floor(secs / 60);
    var s = secs % 60;
    if (m < 60) return m + "m " + (s < 10 ? "0" : "") + s + "s";
    var h = Math.floor(m / 60);
    m = m % 60;
    return h + "h " + (m < 10 ? "0" : "") + m + "m";
  }

  function initialState() {
    return {
      sid: null,
      enabled: false,
      known: false,
      phase: "off", // off | on | cruising | paused
      round: 0,
      tokens: 0,
      elapsed: 0,
      limits: { max_rounds: 0, max_continuations: 0, max_stalls: 0, token_budget: 0, continue_prompt: "" },
      lastStop: null, // { code, message, round }
      pending: false
    };
  }

  /// Fold a REST answer (GET or POST /cruise) into a state object.
  function applyServer(d, state) {
    if (!d || d.ok === false) return state;
    var next = {};
    for (var k in state) next[k] = state[k];
    next.limits = {};
    for (var l in state.limits) next.limits[l] = state.limits[l];
    if (d.limits && typeof d.limits === "object") {
      for (var key in d.limits) {
        if (Object.prototype.hasOwnProperty.call(d.limits, key)) next.limits[key] = d.limits[key];
      }
      // Older answers only carry max_continuations; treat it as max_rounds.
      if (d.limits.max_rounds === undefined && d.limits.max_continuations !== undefined) {
        next.limits.max_rounds = Math.max(0, Number(d.limits.max_continuations) || 0);
      }
    }
    next.enabled = !!d.enabled;
    var st = typeof d.state === "string" ? d.state : (next.enabled ? "on" : "off");
    next.phase = !next.enabled ? "off" : (st === "cruising" || st === "paused" ? st : "on");
    next.round = Math.max(0, Number(d.round) || 0);
    next.tokens = Math.max(0, Number(d.tokens_used) || 0);
    next.elapsed = Math.max(0, Number(d.elapsed_secs) || 0);
    next.lastStop = null;
    if (d.last_outcome && d.last_outcome.code) {
      next.lastStop = {
        code: String(d.last_outcome.code),
        message: d.last_outcome.message ? String(d.last_outcome.message) : null,
        round: Math.max(0, Number(d.last_outcome.round) || 0)
      };
    } else if (d.reason_code) {
      next.lastStop = {
        code: String(d.reason_code),
        message: d.reason ? String(d.reason) : null,
        round: Math.max(0, Number(d.round) || 0)
      };
    }
    next.known = true;
    return next;
  }

  /// Fold one SSE event into a state object. Returns the same object so the
  /// caller can render once. Events for another conversation are ignored.
  function applyEvent(event, state, currentSid) {
    if (!event || !event.type) return state;
    var eventSid = event.session_id ? String(event.session_id) : "";
    if (!currentSid) return state;
    if (eventSid && eventSid !== String(currentSid)) return state;
    var t = event.type;
    if (t === "cruise_state_changed") {
      var code = event.reason_code ? String(event.reason_code) : "";
      var enabled = !!event.enabled;
      var ph = typeof event.phase === "string" && event.phase ? event.phase : "";
      if (!enabled || ph === "off") {
        state.enabled = false;
        state.phase = "off";
        state.round = 0;
        state.tokens = 0;
        state.elapsed = 0;
        state.lastStop = null;
      } else if (ph === "paused") {
        state.enabled = true;
        state.phase = "paused";
        state.round = Math.max(0, Number(event.round) || 0);
        state.tokens = Math.max(0, Number(event.tokens_used) || 0);
        state.elapsed = Math.max(0, Number(event.elapsed_secs) || 0);
        state.lastStop = {
          code: code || "paused",
          message: event.reason ? String(event.reason) : null,
          round: state.round
        };
      } else {
        state.enabled = true;
        state.phase = "on";
        state.round = 0;
        state.tokens = 0;
        state.elapsed = 0;
        state.lastStop = null;
      }
      state.known = true;
      return state;
    }
    if (t === "cruise_continued") {
      state.enabled = true;
      state.phase = "cruising";
      state.round = Math.max(1, Number(event.round) || 1);
      state.tokens = Math.max(0, Number(event.tokens_used) || 0);
      state.elapsed = Math.max(0, Number(event.elapsed_secs) || 0);
      if (Number(event.max_rounds) > 0) {
        state.limits.max_rounds = Number(event.max_rounds);
        state.limits.max_continuations = Number(event.max_rounds);
      }
      state.lastStop = null;
      state.known = true;
      return state;
    }
    if (t === "cruise_completed") {
      state.enabled = true;
      state.phase = "on";
      state.round = 0;
      state.lastStop = { code: "completed", message: null, round: Math.max(0, Number(event.round) || 0) };
      state.known = true;
      return state;
    }
    return state;
  }

  /// The configured round ceiling: max_rounds first, then the one-release
  /// max_continuations alias. Zero means unlimited. Never a hard-coded 24.
  function maxRoundsOf(limits) {
    if (!limits) return 0;
    if (limits.max_rounds !== undefined && limits.max_rounds !== null) {
      return Math.max(0, Number(limits.max_rounds) || 0);
    }
    return Math.max(0, Number(limits.max_continuations) || 0);
  }

  function pauseReasonText(lastStop, limits) {
    if (!lastStop) return cruiseText("cruise.pause.generic");
    var code = String(lastStop.code || "");
    // Older rows/events called the user stop by its old name.
    if (code === "paused_by_user") code = "cancelled";
    var vars = {
      stalls: (limits && limits.max_stalls) || 3,
      rounds: maxRoundsOf(limits) || 200,
      budget: (limits && limits.token_budget) || 5000000
    };
    var key = "cruise.pause." + code;
    if (hasKey(key)) return cruiseText(key, vars);
    if (lastStop.message) return String(lastStop.message).replace(/^Cruise (paused|stopped):\s*/i, "");
    return cruiseText("cruise.pause.generic");
  }

  function cruisingText(state) {
    var max = maxRoundsOf(state.limits);
    var round = Math.max(1, Number(state.round) || 1);
    var hasUsage = state.tokens > 0 || state.elapsed > 0;
    if (!hasUsage) {
      return max > 0
        ? cruiseText("cruise.note.cruising", { round: round, max: max })
        : cruiseText("cruise.note.cruisingOpen", { round: round });
    }
    // Elapsed seconds only land at round boundaries, so a fresh round shows
    // the token count without a "0s" suffix.
    var usage = formatTokens(state.tokens) + " tokens";
    if (state.elapsed > 0) usage += ", " + formatElapsed(state.elapsed);
    return max > 0
      ? cruiseText("cruise.note.cruisingUsage", { round: round, max: max, usage: usage })
      : cruiseText("cruise.note.cruisingOpenUsage", { round: round, usage: usage });
  }

  function buttonLabel(state) {
    if (state.pending) return cruiseText("cruise.label");
    if (state.phase === "cruising") return cruiseText("cruise.label.cruising");
    if (state.phase === "paused") return cruiseText("cruise.label.paused");
    if (state.phase === "on") return cruiseText("cruise.label.on");
    return cruiseText("cruise.label");
  }

  function buttonTitle(state) {
    if (state.pending) return cruiseText("cruise.title.pending");
    if (state.phase === "cruising") return cruiseText("cruise.title.cruising", { round: Math.max(1, state.round || 1) });
    if (state.phase === "paused") return cruiseText("cruise.title.paused");
    if (state.phase === "on") return cruiseText("cruise.title.on");
    return cruiseText("cruise.title.off");
  }

  // --- runtime wiring -----------------------------------------------------

  var state = initialState();
  var note = { text: "", tone: "", stop: false, resume: false, off: false, ttlSeq: 0 };
  var noteTimer = 0;
  var lastSessionSeen = null;
  var fetchSeq = 0;
  var sessionPoll = 0;
  // Bumped by every event applied to this view. A REST answer is only applied
  // when no event arrived while it was in flight: the event stream is newer.
  var eventRev = 0;

  function byId(id) {
    try { return document.getElementById(id); } catch (e) { return null; }
  }

  function btn() {
    return byId("cruise-btn");
  }

  function currentSession() {
    try {
      if (typeof currentSessionId !== "undefined" && currentSessionId) return String(currentSessionId);
    } catch (e) {}
    var wrapped = (typeof window !== "undefined" && window.currentSessionId) ? window.currentSessionId : null;
    return wrapped ? String(wrapped) : null;
  }

  function apiBase() {
    return (typeof apiUrl === "function") ? apiUrl : function (p) { return p; };
  }

  function clearTimer() {
    if (noteTimer) {
      try { clearTimeout(noteTimer); } catch (e) {}
      noteTimer = 0;
    }
  }

  function setNote(text, tone, opts) {
    opts = opts || {};
    clearTimer();
    note.text = text || "";
    note.tone = tone || "";
    note.stop = !!opts.stop;
    note.resume = !!opts.resume;
    note.off = !!opts.off;
    var ttl = Number(opts.ttl) || 0;
    if (note.text && ttl > 0) {
      var mine = ++note.ttlSeq;
      noteTimer = setTimeout(function () {
        if (mine !== note.ttlSeq) return;
        noteTimer = 0;
        note.text = "";
        note.tone = "";
        note.stop = false;
        note.resume = false;
        note.off = false;
        renderNote();
      }, ttl);
    }
    renderNote();
  }

  function clearNote() {
    setNote("", "", {});
  }

  /// The persistent status line for the current state, or null when the state
  /// itself has nothing to say.
  function stateNote() {
    if (state.pending) return null;
    if (state.phase === "cruising") {
      return { text: cruisingText(state), tone: "cruising", stop: true };
    }
    if (state.phase === "paused") {
      return {
        text: cruiseText("cruise.note.paused", { reason: pauseReasonText(state.lastStop, state.limits) }),
        tone: "paused",
        resume: true,
        off: true
      };
    }
    if (state.phase === "on" && state.lastStop && state.lastStop.code === "completed") {
      return { text: cruiseText("cruise.note.completed"), tone: "done" };
    }
    return null;
  }

  function renderNote() {
    var el = byId("cruise-note");
    if (!el) return;
    var persistent = stateNote();
    var text = note.text;
    var tone = note.tone;
    var showStop = note.stop;
    var showResume = note.resume;
    var showOff = note.off;
    if (persistent) {
      text = persistent.text;
      tone = persistent.tone;
      showStop = !!persistent.stop;
      showResume = !!persistent.resume;
      showOff = !!persistent.off;
    }
    if (!text) {
      el.textContent = "";
      el.className = "cruise-note hidden";
      el.setAttribute("data-tone", "");
      markNoteSpace(false, 0);
      return;
    }
    el.className = "cruise-note" + (tone ? " " + tone : "");
    el.setAttribute("data-tone", tone || "");
    el.textContent = "";
    var span = document.createElement("span");
    span.className = "cruise-note-text";
    if (span.setAttribute) span.setAttribute("id", "cruise-note-text");
    span.textContent = text;
    el.appendChild(span);
    if (showStop) el.appendChild(noteButton("cruise-note-stop", "cruise.action.pause", "cruise.action.pause.title", "pause"));
    if (showResume) el.appendChild(noteButton("cruise-note-resume", "cruise.action.resume", "cruise.action.resume.title", "resume"));
    if (showOff) el.appendChild(noteButton("cruise-note-off", "cruise.action.off", "cruise.action.off.title", "off"));
    var h = 30;
    try {
      if (typeof el.getBoundingClientRect === "function") h = Math.round(el.getBoundingClientRect().height);
    } catch (e2) {}
    markNoteSpace(true, h || 30);
  }

  /// The status line grows the composer; the floating loop chip reads the
  /// extra height from a CSS variable so it stays above the composer instead
  /// of covering the Send/Stop button.
  function markNoteSpace(open, height) {
    try {
      if (!document.body) return;
      document.body.classList.toggle("cruise-note-open", !!open);
      if (document.documentElement && document.documentElement.style &&
          typeof document.documentElement.style.setProperty === "function") {
        document.documentElement.style.setProperty("--cruise-note-h", Math.max(0, height || 0) + "px");
      }
    } catch (e) {}
  }

  function noteButton(id, labelKey, titleKey, action) {
    var b = document.createElement("button");
    b.type = "button";
    b.id = id;
    if (b.setAttribute) b.setAttribute("id", id);
    b.className = "cruise-note-btn" + (action === "resume" ? " primary" : "");
    b.textContent = cruiseText(labelKey);
    b.title = cruiseText(titleKey);
    b.setAttribute("aria-label", cruiseText(titleKey));
    b.addEventListener("click", function (ev) {
      if (ev && ev.preventDefault) ev.preventDefault();
      if (state.pending) return;
      postAction(action);
    });
    return b;
  }

  function render() {
    var el = btn();
    if (el) {
      el.classList.toggle("active", state.enabled && !state.pending && state.phase !== "off");
      el.classList.toggle("cruising", state.phase === "cruising" && !state.pending);
      el.classList.toggle("paused", state.phase === "paused" && !state.pending);
      el.classList.toggle("pending", !!state.pending);
      el.setAttribute("data-state", state.pending ? "pending" : state.phase);
      el.setAttribute("aria-pressed", state.enabled ? "true" : "false");
      el.setAttribute("aria-busy", state.pending ? "true" : "false");
      el.disabled = !!state.pending;
      var label = el.querySelector ? el.querySelector(".cruise-label") : null;
      if (label) label.textContent = buttonLabel(state);
      var title = buttonTitle(state);
      el.title = title;
      el.setAttribute("aria-label", title);
    }
    renderNote();
  }

  function toast(event) {
    if (!event || !event.type) return;
    var sid = currentSession();
    if (!sid) return;
    var eventSid = event.session_id ? String(event.session_id) : "";
    if (eventSid && eventSid !== sid) return;
    var t = event.type;
    if (t === "cruise_state_changed") {
      var code = event.reason_code ? String(event.reason_code) : "";
      if (event.enabled && String(event.phase || "") === "paused") {
        // The persistent paused line already says why.
        clearTimer();
        return;
      }
      if (!event.enabled || String(event.phase || "") === "off") {
        setNote(cruiseText("cruise.note.off"), "", { ttl: 5000 });
        return;
      }
      if (event.enabled && (String(event.phase || "") === "on" || !event.phase)) {
        // "new_task" is the backend retiring the previous chain's outcome
        // line when the user sends a message under an armed mode. It is not
        // a switch-on gesture, so it stays quiet.
        if (code !== "new_task") setNote(cruiseText("cruise.note.on"), "", { ttl: 5000 });
      }
      return;
    }
    if (t === "cruise_continued") {
      clearTimer();
      return;
    }
    if (t === "cruise_completed") {
      clearTimer();
      return;
    }
    if (t === "status_changed" && String(event.status || "") === "running") {
      // A new task started: drop a stale transient line.
      if (state.phase === "on" && !(state.lastStop && state.lastStop.code === "completed") && note.text) {
        clearTimer();
        note.text = "";
        note.tone = "";
        note.stop = false;
        note.resume = false;
        note.off = false;
      }
      renderNote();
    }
  }

  function failNote(detail) {
    var d = detail ? String(detail) : "";
    if (d) setNote(cruiseText("cruise.note.failDetail", { detail: d }), "error", { ttl: 6000 });
    else setNote(cruiseText("cruise.note.fail"), "error", { ttl: 6000 });
  }

  // --- REST -----------------------------------------------------------------

  function applyAnswer(d) {
    state = applyServer(d, state);
    render();
  }

  function refresh() {
    var sid = currentSession();
    if (!sid) {
      fetchSeq += 1;
      state = initialState();
      clearTimer();
      note = { text: "", tone: "", stop: false, resume: false, off: false, ttlSeq: note.ttlSeq };
      render();
      return;
    }
    var mine = ++fetchSeq;
    fetch(apiBase()("/api/sessions/" + encodeURIComponent(sid) + "/cruise"), { headers: { Accept: "application/json" } })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        if (mine !== fetchSeq) return;
        if (currentSession() !== sid) return;
        if (!d || d.ok !== true) return;
        state.sid = sid;
        state.pending = false;
        applyAnswer(d);
        // Only persistent state speaks on its own; transient notes stay.
        renderNote();
      })
      .catch(function () {
        // A failed read is not a product failure: the button keeps its last
        // state and the next event corrects it.
      });
  }

  function postAction(action, opts) {
    opts = opts || {};
    if (state.pending) return;
    var sid = currentSession();
    if (!sid) {
      if (action !== "on") return;
      if (typeof newSession !== "function") {
        setNote(cruiseText("cruise.note.fail"), "error", { ttl: 6000 });
        return;
      }
      state.pending = true;
      setNote(cruiseText("cruise.note.preparing"), "", {});
      render();
      try { newSession(); } catch (e) {}
      var tries = 0;
      var wait = (typeof setInterval === "function") ? setInterval(function () {
        tries += 1;
        if (currentSession()) {
          clearInterval(wait);
          state.pending = false;
          postAction("on");
        } else if (tries > 30) {
          clearInterval(wait);
          state.pending = false;
          setNote(cruiseText("cruise.note.fail"), "error", { ttl: 6000 });
          render();
        }
      }, 100) : null;
      return;
    }
    state.pending = true;
    state.sid = sid;
    var revAtStart = eventRev;
    render();
    var body = { action: action };
    if (opts.mode) body.mode = opts.mode;
    fetch(apiBase()("/api/sessions/" + encodeURIComponent(sid) + "/cruise"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    }).then(function (r) {
      return r.json().catch(function () { return { ok: false, message: "HTTP " + r.status }; });
    }).then(function (d) {
      state.pending = false;
      if (currentSession() !== sid) { render(); return; }
      if (!d || d.ok !== true) {
        failNote((d && (d.message || d.error)) || "");
        render();
        // Re-read the truth (the backend may have paused the chain).
        refresh();
        return;
      }
      if (eventRev !== revAtStart) {
        // Events for this conversation arrived while the request was in
        // flight (for example a resume round that already completed). The
        // response describes an older moment; keep the event state and only
        // refresh the limits.
        if (d.limits && typeof d.limits === "object") state.limits = d.limits;
        render();
        return;
      }
      applyAnswer(d);
      if (action === "on") setNote(cruiseText("cruise.note.on"), "", { ttl: 5000 });
      else if (action === "off") setNote(cruiseText("cruise.note.off"), "", { ttl: 5000 });
      else if (action === "resume") {
        // The cruising progress line takes over immediately; the transient
        // line is only shown when the backend answered paused/on instead.
        if (state.phase !== "cruising") setNote(cruiseText("cruise.note.resumed", { round: 1 }), "", { ttl: 4000 });
      } else if (action === "pause") {
        // stateNote() renders the paused reason.
      }
      render();
    }).catch(function (e) {
      state.pending = false;
      if (currentSession() === sid) failNote((e && e.message) || "");
      render();
    });
  }

  function toggle() {
    if (state.pending) return;
    var action = "on";
    if (state.phase === "cruising") action = "pause";
    else if (state.phase === "on" || state.phase === "paused") action = "off";
    postAction(action);
  }

  function onEvent(event) {
    if (!event || !event.type) return;
    var sid = currentSession();
    if (!sid) return;
    var eventSid = event.session_id ? String(event.session_id) : "";
    if (eventSid && eventSid !== sid) return;
    // "status_changed" can carry only a task id; ignore it unless it belongs
    // to this view when the app can tell.
    if (!eventSid && event.task_id && typeof taskSessionFor === "function") {
      var owner = "";
      try { owner = taskSessionFor(event); } catch (e) {}
      if (owner && owner !== sid) return;
    }
    // Events are applied even while a switch is in flight: the event stream
    // is the newer truth, and postAction keeps them over a stale answer.
    state = applyEvent(event, state, sid);
    eventRev += 1;
    render();
    toast(event);
  }

  function bind() {
    var el = btn();
    if (el && el.addEventListener) {
      el.addEventListener("click", function (ev) {
        if (ev && ev.preventDefault) ev.preventDefault();
        toggle();
      });
    }
    render();
  }

  function onLangChange() {
    render();
  }

  if (typeof document !== "undefined") {
    if (document.readyState === "loading" && document.addEventListener) {
      document.addEventListener("DOMContentLoaded", bind);
    } else {
      bind();
    }
    if (document.addEventListener) document.addEventListener("close:langchange", onLangChange);
  }

  registerStrings();

  // The other front ends read the same REST route, so the window that opens
  // a conversation asks for the state once and re-reads when the view moves
  // or the event stream reconnects. The tick is only a safety net for a
  // switch driven from outside the hooks below.
  function watchSession() {
    var sid = currentSession();
    if (sid === lastSessionSeen) return;
    lastSessionSeen = sid;
    clearTimer();
    setNote("", "", {});
    refresh();
  }
  watchSession();
  if (typeof setInterval === "function") {
    sessionPoll = setInterval(watchSession, 1000);
  }

  window.CruiseMode = {
    onEvent: onEvent,
    refresh: function (sid) {
      if (typeof sid === "string" && sid) {
        // Explicit switch requested by a caller that just changed the view.
        if (sid !== lastSessionSeen) { lastSessionSeen = sid; clearTimer(); setNote("", "", {}); }
      }
      refresh();
    },
    isEnabled: function () { return !!state.enabled; },
    isKnown: function () { return !!state.known; },
    phase: function () { return state.phase; },
    state: function () {
      return {
        enabled: state.enabled,
        phase: state.phase,
        round: state.round,
        roundLimit: maxRoundsOf(state.limits),
        tokensUsed: state.tokens,
        elapsedSecs: state.elapsed,
        lastOutcome: state.lastStop ? { code: state.lastStop.code, message: state.lastStop.message } : null,
        pending: !!state.pending
      };
    },
    toggle: toggle,
    pause: function () { postAction("pause"); },
    resume: function () { postAction("resume"); },
    turnOff: function () { postAction("off"); },
    setSession: function (sid) {
      if (sid !== lastSessionSeen) { lastSessionSeen = sid ? String(sid) : null; clearTimer(); setNote("", "", {}); }
      refresh();
    },
    _core: {
      CRUISE_STRINGS: CRUISE_STRINGS,
      initialState: initialState,
      applyServer: applyServer,
      applyEvent: applyEvent,
      pauseReasonText: pauseReasonText,
      cruisingText: cruisingText,
      buttonLabel: buttonLabel,
      buttonTitle: buttonTitle,
      formatTokens: formatTokens,
      formatElapsed: formatElapsed
    }
  };
})();
