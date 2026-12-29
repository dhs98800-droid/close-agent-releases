// close-rail.js — the read-only rail beside a Close conversation (v1.5.0).
//
// Close is a chat: the user states a goal, the orchestrator plans and dispatches
// tasks to independent sessions. This rail shows the durable item (goal, tasks,
// needs-you, append-only brief) so the user can watch progress without reading
// the workers' transcripts. v4.0.2 adds one control the rail genuinely missed —
// stopping a running task (through the item-scoped cancel endpoint) — while
// keeping every piece of state server-owned.
(function () {
  "use strict";

  var rail = null;
  var bodyEl = null;
  var sessionId = "";
  var timer = null;
  var hiddenByUser = false;
  // v1.7.0: the rail polls every 3s and every poll used to rebuild the body
  // from scratch, so a section the user had opened closed itself a few seconds
  // later. Rendering is gated by a STABLE signature of the item, and the open
  // state of each expandable block survives a real redraw.
  var lastSignature = null;

  // v5.1.1: the legacy Close conversation mode is disabled in the product GUI
  // (close-missions.js sets CloseAtelierMode.legacyCloseEnabled = false).
  // Evaluating the rail in isolation keeps the legacy default so the historical
  // rail unit harnesses remain meaningful.
  function legacyCloseModeEnabled() {
    return !(typeof window !== "undefined" && window &&
             window.CloseAtelierMode && window.CloseAtelierMode.legacyCloseEnabled === false);
  }

  // v1.7.1: the app-server protocol stream is the primary feed. The poll is
  // only the fallback — and while the stream is healthy it is not even armed,
  // so two sources can never fight over the same row.
  //
  //   plan_updated       -> the task rows (status in place, never a rebuild)
  //   tool_call_started  -> the running dot on the task being worked on
  //   tool_call_finished -> the dot clears
  //   turn_finished      -> one poll, then the plan overlay retires
  //
  // The polled item is the BASE (it is the only source that knows session ids,
  // results and the brief) and the live plan is applied on top, so a conflict
  // resolves to the event while the poll keeps filling what events never carry.
  var POLL_MS = 3000;
  var LIVE_CHECK_MS = 5000;
  var REFRESH_SOON_MS = 140;
  var STATUS_TERMINAL = { done: true, stopped: true };
  // Statuses whose worker session can still be cancelled.
  var STOPPABLE = { queued: true, running: true, needs_you: true };
  var feed = {
    mode: "polling",     // "live" | "polling"
    healthTimer: null,
    statusEl: null,
    statusShown: "",
    statusMode: "",
    base: null,          // last polled item: structure, results, brief
    plan: [],            // last plan_updated snapshot: task statuses
    calls: {},           // call_id -> session id the frame named ("" = unnamed)
    anonCalls: 0,
    activeSessions: {},  // worker sessions whose turn is live (from the stream)
    dropPlanOnPoll: false,
    lastItem: null,      // last painted item (event-merged)
    lastTasks: [],       // its tasks, for the dot attribution
    dotSig: "",          // the dot set currently in the DOM
    failing: false,
    refreshSeq: 0,       // only the newest state request may paint
    refreshSoonTimer: 0
  };

  function byId(id) { return document.getElementById(id); }
  function tt(key, vars) { return (typeof t === "function") ? t(key, vars) : key; }

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = String(text);
    return node;
  }

  function statusLabel(status) {
    var map = {
      planned: "close.task.planned",
      queued: "close.task.queued",
      running: "close.task.running",
      reviewing: "close.task.reviewing",
      needs_you: "close.task.needs_you",
      done: "close.task.done",
      stopped: "close.task.stopped",
      todo: "close.status.todo",
      in_progress: "close.status.in_progress"
    };
    return map[status] ? tt(map[status]) : String(status || "");
  }

  function pill(status) {
    var p = el("span", "close-pill", statusLabel(status));
    p.setAttribute("data-status", status || "");
    return p;
  }

  function showRail() {
    if (!rail) return;
    if (!rail.classList.contains("hidden") &&
        document.body.classList.contains("close-rail-open")) return;
    rail.classList.remove("hidden");
    rail.setAttribute("aria-hidden", "false");
    document.body.classList.add("close-rail-open");
  }

  function hideRail() {
    if (rail) {
      if (rail.classList.contains("hidden") &&
          !document.body.classList.contains("close-rail-open")) return;
      rail.classList.add("hidden");
      rail.setAttribute("aria-hidden", "true");
    }
    document.body.classList.remove("close-rail-open");
  }

  function stopPolling() {
    if (timer) { clearInterval(timer); timer = null; }
  }

  // The poll is armed only when no event stream is carrying the item. A hidden
  // rail does not poll either: the user asked for it to be quiet.
  function startPolling() {
    if (!sessionId || hiddenByUser) return;
    if (feed.mode === "live") { stopPolling(); return; }
    if (!timer) timer = setInterval(refresh, POLL_MS);
  }

  // Close mode changes the WELCOME too: a Close chat must not greet the user
  // with the generic "organize this folder" chips.
  function applyCloseMode(on) {
    var close = !!on;
    if (applyCloseMode.last !== close) {
      applyCloseMode.last = close;
      document.body.classList.toggle("close-session", close);
      [["default-welcome", "close-welcome"], ["default-helper", "close-helper"],
       ["default-suggest", "close-suggest"], ["default-hint", "close-hint"]].forEach(function (pair) {
        var generic = byId(pair[0]);
        var closeEl = byId(pair[1]);
        if (generic) generic.classList.toggle("hidden", close);
        if (closeEl) closeEl.classList.toggle("hidden", !close);
      });
      // v4.3.0: the task table must be openable from the top bar whenever the
      // conversation is a Close conversation — including after the user hid
      // the rail (previously Hide was a one-way door until a reload).
      var toggle = byId("close-rail-toggle");
      if (toggle) toggle.classList.toggle("hidden", !close);
    }
    var input = byId("task-input");
    if (input) {
      var ph = close ? tt("close.composer") : tt("input.placeholder");
      if (input.placeholder !== ph) input.placeholder = ph;
    }
  }

  function hide() {
    applyCloseMode(false);
    hideRail();
    stopPolling();
    disarmHealthCheck();
  }

  function resetFeed() {
    feed.base = null;
    feed.plan = [];
    feed.calls = {};
    feed.anonCalls = 0;
    feed.activeSessions = {};
    feed.dropPlanOnPoll = false;
    feed.lastItem = null;
    feed.lastTasks = [];
    feed.dotSig = "";
    feed.failing = false;
    feed.refreshSeq += 1;
    if (feed.refreshSoonTimer) { clearTimeout(feed.refreshSoonTimer); feed.refreshSoonTimer = 0; }
  }

  function setSession(sid) {
    var id = sid == null ? "" : String(sid);
    sessionId = id;
    hiddenByUser = false;
    // A different conversation must always paint, even when its item happens to
    // serialize exactly like the previous one.
    lastSignature = null;
    resetFeed();
    if (!id) { hide(); return; }
    if (!legacyCloseModeEnabled()) { hide(); return; }
    refresh();
    syncFeedMode();
  }

  // --- the tiny feed indicator (live / polling) -----------------------------
  // index.html owns the rail shell, so the node is created here and parks in the
  // header, right before the spacer. One word, never a badge.
  function buildFeedStatus() {
    if (!rail || feed.statusEl) return;
    var head = rail.querySelector(".close-rail-head");
    if (!head) return;
    var node = el("span", "close-rail-feed");
    node.setAttribute("data-mode", "polling");
    node.setAttribute("aria-live", "polite");
    feed.statusEl = node;
    var spacer = head.querySelector(".spacer");
    if (spacer) head.insertBefore(node, spacer);
    else head.appendChild(node);
    paintFeedStatus(true);
  }

  function paintFeedStatus(force) {
    if (!feed.statusEl) return;
    var live = feed.mode === "live";
    var label = tt(live ? "rail.live" : "rail.polling");
    var mode = live ? "live" : "polling";
    if (force || feed.statusShown !== label) {
      feed.statusEl.textContent = label;
      feed.statusShown = label;
    }
    if (force || feed.statusMode !== mode) {
      feed.statusEl.setAttribute("data-mode", mode);
      feed.statusEl.title = label;
      feed.statusMode = mode;
    }
  }

  function streamState() {
    if (window.AppServer && typeof window.AppServer.state === "function") {
      return String(window.AppServer.state() || "");
    }
    return "";
  }

  function syncFeedMode() {
    setFeedMode(streamState() === "live" ? "live" : "polling");
  }

  // Live means: stop polling, and check the stream's health instead. Anything
  // else means: the poll must be running, now.
  function setFeedMode(mode) {
    var was = feed.mode;
    feed.mode = mode === "live" ? "live" : "polling";
    if (feed.mode === "live") {
      stopPolling();
      armHealthCheck();
      // Recovered stream: catch up on anything missed while the poll was off.
      if (was !== "live" && sessionId && !hiddenByUser) refreshSoon(0);
    } else {
      disarmHealthCheck();
      startPolling();
      if (was === "live" && sessionId && !hiddenByUser) refreshSoon(0);
    }
    paintFeedStatus();
  }

  // The protocol has no heartbeat frame, so "still live" cannot be measured from
  // event volume — an idle turn is silent for minutes. The client's own state is
  // the truth, and it is re-read every 5s, which is exactly the budget the poll
  // has to come back within after a break.
  function armHealthCheck() {
    disarmHealthCheck();
    feed.healthTimer = setTimeout(function () {
      feed.healthTimer = null;
      if (feed.mode !== "live") return;
      if (streamState() === "live") { armHealthCheck(); return; }
      setFeedMode("polling");
      refresh();
    }, LIVE_CHECK_MS);
  }

  function disarmHealthCheck() {
    if (feed.healthTimer) { clearTimeout(feed.healthTimer); feed.healthTimer = null; }
  }

  // v4.0.2: coalesce event-driven refreshes. Several workers starting or
  // finishing within the same 140 ms window produce ONE state read instead of
  // one per frame.
  function refreshSoon(delayMs) {
    if (!sessionId || hiddenByUser) return;
    var wait = (delayMs == null) ? REFRESH_SOON_MS : Math.max(0, Number(delayMs) || 0);
    if (feed.refreshSoonTimer) clearTimeout(feed.refreshSoonTimer);
    feed.refreshSoonTimer = setTimeout(function () {
      feed.refreshSoonTimer = 0;
      refresh();
    }, wait);
  }

  function refresh() {
    if (!sessionId) { hide(); return; }
    var wanted = sessionId;
    var seq = ++feed.refreshSeq;
    fetch(apiUrl("/api/close/state?session=" + encodeURIComponent(sessionId)))
      .then(function (r) { return r.json(); })
      .then(function (data) {
        // A late reply for a conversation the user already left — or an older
        // reply that lost a race to a newer one — must not paint.
        if (wanted !== sessionId || seq !== feed.refreshSeq) return;
        // v3.0.6 (I-37): a FAILED answer is not an answer. It used to read as
        // "this is not a Close conversation" and the rail was hidden and its
        // poller stopped for the rest of the session — one transient error and
        // the rail never came back without a reload.
        if (!data || !data.ok) {
          if (!feed.failing) {
            feed.failing = true;
            if (typeof softFail === "function") softFail("CloseRail.refresh", "state read failed");
          }
          return;
        }
        feed.failing = false;
        var isClose = legacyCloseModeEnabled() && !!data.close;
        applyCloseMode(isClose);
        if (!isClose) { hideRail(); stopPolling(); disarmHealthCheck(); return; }
        // The turn is over: this poll is the authoritative snapshot, so the plan
        // overlay that described the turn retires with it.
        if (feed.dropPlanOnPoll) { feed.dropPlanOnPoll = false; feed.plan = []; }
        if (data.item) {
          feed.base = data.item;
          paint(compose());
          // No blank column before there is a plan: the rail opens WITH the item.
          if (hiddenByUser) hideRail(); else showRail();
        } else {
          feed.base = null;
          feed.plan = [];
          feed.activeSessions = {};
          feed.calls = {};
          paint(null);
          // v4.3.0: a Close conversation with no plan yet still has an openable
          // task table (it shows the empty state); Hide stays respected until
          // the user clicks the Tasks toggle again.
          if (hiddenByUser) hideRail(); else showRail();
        }
      })
      .catch(function (e) {
        if (wanted !== sessionId || seq !== feed.refreshSeq) return;
        // v3.0.6 (I-37): a single failed response used to be followed by
        // stopPolling() + disarmHealthCheck() further up, so the rail vanished
        // for the rest of the session after one transient error with no way
        // back short of a reload. The poll keeps its schedule; the failure is
        // reported once per streak.
        if (!feed.failing) {
          feed.failing = true;
          if (typeof softFail === "function") softFail("CloseRail.refresh", e);
        }
      });
  }

  function openSession(sid) {
    if (!sid || sid.indexOf("plan:") === 0) return;
    if (typeof selectSession === "function") selectSession(sid);
  }

  // --- stopping a task (v4.0.2) --------------------------------------------
  // The rail never writes task state itself: it asks the item-scoped cancel
  // endpoint, which validates that the row is still stoppable and tells the
  // runtime to cancel that ONE session. Other workers keep running.
  function stoppableSessionIds(item) {
    var out = [];
    var tasks = item && Array.isArray(item.tasks) ? item.tasks : [];
    for (var i = 0; i < tasks.length; i += 1) {
      var t = tasks[i];
      if (!t || !t.session_id) continue;
      var sid = String(t.session_id);
      if (sid.indexOf("plan:") === 0) continue;
      if (!STOPPABLE[String(t.status || "")]) continue;
      if (out.indexOf(sid) === -1) out.push(sid);
    }
    return out;
  }

  function canStopTask(task) {
    if (!task || !task.session_id) return false;
    if (String(task.session_id).indexOf("plan:") === 0) return false;
    return !!STOPPABLE[String(task.status || "")];
  }

  function cancelTaskRequest(itemId, sid) {
    try {
      if (typeof cancelItemTask === "function") return cancelItemTask(itemId, sid);
      if (typeof cancelSession === "function") return cancelSession(sid);
    } catch (e) {
      return null;
    }
    return null;
  }

  function reportStopFailure(where, err) {
    if (typeof softFail === "function") softFail(where, err || "cancel failed");
    if (typeof showToast === "function") showToast(tt("close.failed"), 4000, true);
  }

  function requestStopTask(itemId, sid, btn) {
    if (!sid) return;
    if (btn) btn.disabled = true;
    var settled = false;
    function done(ok, err) {
      if (settled) return;
      settled = true;
      if (!ok) {
        if (btn) btn.disabled = false;
        reportStopFailure("CloseRail.stop", err);
        return;
      }
      refreshSoon(200);
      // A cancel is honoured when the worker reaches a terminal state; until
      // then the button stays disabled, but not forever if the turn ignores it.
      setTimeout(function () {
        if (btn && btn.disabled) btn.disabled = false;
        refreshSoon(0);
      }, 1500);
    }
    var req = cancelTaskRequest(itemId, sid);
    if (!req || typeof req.then !== "function") { done(false, "no cancel transport"); return; }
    req.then(function (res) {
      if (res && res.ok === false) done(false, res.message || res.error || res);
      else done(true);
    }, function (e) { done(false, e); });
  }

  function stopAllFallback(item, ids, btn) {
    var remaining = ids.length;
    var failedErr = null;
    for (var i = 0; i < ids.length; i += 1) {
      (function (sid) {
        var settled = false;
        function settle(ok, err) {
          if (settled) return;
          settled = true;
          if (!ok && !failedErr) failedErr = err || "cancel failed";
          remaining -= 1;
          if (remaining > 0) return;
          if (btn) btn.disabled = false;
          if (failedErr) reportStopFailure("CloseRail.stopAll", failedErr);
          refreshSoon(200);
        }
        var req = cancelTaskRequest(item.id, sid);
        if (!req || typeof req.then !== "function") { settle(false, "no cancel transport"); return; }
        req.then(function (res) {
          if (res && res.ok === false) settle(false, res.message || res.error || res);
          else settle(true);
        }, function (e) { settle(false, e); });
      })(ids[i]);
    }
  }

  function stopAllTasks(btn) {
    var item = feed.lastItem;
    var ids = stoppableSessionIds(item);
    if (!item || !ids.length) return;
    if (btn) btn.disabled = true;
    // v4.3.0: unified pause — one atomic backend call stops every dispatched
    // task (queued + running + needs_you), updates the rows consistently and
    // cancels the worker sessions. Fall back to per-task cancels only when the
    // transport is unavailable (an older backend).
    var unified = (typeof stopAllItemTasks === "function") ? stopAllItemTasks(item.id) : null;
    if (!unified || typeof unified.then !== "function") {
      stopAllFallback(item, ids, btn);
      return;
    }
    unified.then(function (res) {
      if (res && res.ok !== false) {
        if (btn) btn.disabled = false;
        refreshSoon(120);
        return;
      }
      // Backend reachable but refused (or older route): try per-task cancels.
      stopAllFallback(item, ids, btn);
    }, function () {
      stopAllFallback(item, ids, btn);
    });
  }

  // v4.3.0: the top-bar Tasks toggle. Hide used to be permanent for the
  // session; now the same control opens and closes the task table.
  function toggleRail() {
    if (!sessionId) return;
    if (!hiddenByUser && rail && !rail.classList.contains("hidden")) {
      hiddenByUser = true;
      hideRail();
      stopPolling();
      disarmHealthCheck();
      return;
    }
    hiddenByUser = false;
    showRail();
    startPolling();
    refresh();
  }

  function paintStopAll() {
    var btn = byId("close-rail-stop-all");
    if (!btn) return;
    var ids = stoppableSessionIds(feed.lastItem);
    var label = tt("close.rail.stopAll");
    if (btn.title !== label) btn.title = label;
    if (btn.getAttribute("aria-label") !== label) btn.setAttribute("aria-label", label);
    var hidden = ids.length === 0;
    if (btn.classList.contains("hidden") !== hidden) btn.classList.toggle("hidden", hidden);
    if (hidden && btn.disabled) btn.disabled = false;
  }

  function buildStopButton(itemId, task) {
    if (!canStopTask(task)) return null;
    var btn = el("button", "close-rail-task-stop btn-ghost sm", tt("close.stop.task"));
    btn.type = "button";
    btn.title = tt("close.stop.task");
    btn.setAttribute("data-stop", String(task.session_id));
    btn.addEventListener("click", function (e) {
      if (e && e.stopPropagation) e.stopPropagation();
      requestStopTask(itemId, task.session_id, btn);
    });
    return btn;
  }

  function syncRowStopButton(row, itemId, task) {
    var existing = row.querySelector(".close-rail-task-stop");
    if (!canStopTask(task)) {
      if (existing && existing.parentNode) existing.parentNode.removeChild(existing);
      return;
    }
    if (existing) return; // keep the button instance (and its disabled state)
    var btn = buildStopButton(itemId, task);
    if (!btn) return;
    var top = row.querySelector(".close-rail-task-top");
    if (top) top.appendChild(btn); else row.appendChild(btn);
  }

  // Key-sorted JSON, so two structurally equal items always produce the same
  // string. A bare JSON.stringify depends on the key order the backend happened
  // to build the object in, which would repaint on every single poll.
  function stableStringify(value) {
    if (value === null || typeof value !== "object") {
      var prim = JSON.stringify(value);
      return prim === undefined ? "null" : prim;
    }
    if (Array.isArray(value)) {
      var items = [];
      for (var i = 0; i < value.length; i += 1) items.push(stableStringify(value[i]));
      return "[" + items.join(",") + "]";
    }
    var keys = Object.keys(value).sort();
    var parts = [];
    for (var k = 0; k < keys.length; k += 1) {
      parts.push(JSON.stringify(keys[k]) + ":" + stableStringify(value[keys[k]]));
    }
    return "{" + parts.join(",") + "}";
  }

  function railSignature(item) {
    return stableStringify(item === undefined ? null : item);
  }

  // `data-sec` is the stable identity of every expandable block: "brief" for
  // the brief, "task:<id>" for one task's result. The open state travels with
  // that key across a redraw instead of being lost with the old DOM.
  function collectOpenSections() {
    var open = {};
    if (!bodyEl) return open;
    var nodes = bodyEl.querySelectorAll("[data-sec]");
    for (var i = 0; i < nodes.length; i += 1) {
      var key = nodes[i].getAttribute("data-sec");
      if (key && nodes[i].open) open[key] = true;
    }
    return open;
  }

  function applyOpenSections(open) {
    if (!bodyEl) return;
    var nodes = bodyEl.querySelectorAll("[data-sec]");
    for (var i = 0; i < nodes.length; i += 1) {
      var key = nodes[i].getAttribute("data-sec");
      if (!key) continue;
      nodes[i].open = !!open[key];
    }
  }

  function normTitle(s) { return String(s == null ? "" : s).trim().toLowerCase(); }

  // One row's stable identity: its session when it has one, else its title (a
  // row the plan painted before the poll knew the session).
  function taskKey(task) {
    if (!task) return "";
    if (task.session_id) return "s:" + String(task.session_id);
    return "t:" + normTitle(task.title);
  }

  // PlanStatus (pending / in_progress / completed / blocked) -> the close item's
  // vocabulary (planned / running / done / needs_you).
  function planToRail(status) {
    switch (String(status || "")) {
      case "in_progress": return "running";
      case "completed": return "done";
      case "blocked": return "needs_you";
      default: return "planned";
    }
  }

  // A plan snapshot describes ONE turn: it may move a task forward, but it must
  // never reopen one the server already closed.
  function advanceStatus(prev, next) {
    if (!next) return prev || "";
    if (STATUS_TERMINAL[prev] && !STATUS_TERMINAL[next]) return prev;
    return next;
  }

  // The single item the rail paints: the polled base with the live plan applied
  // on top. Events win a conflict, the poll fills the fields events never carry
  // (session ids, results, brief, the item's own status).
  function compose() {
    var base = feed.base;
    if (!base) return null;
    var item = JSON.parse(JSON.stringify(base));
    var baseTasks = Array.isArray(item.tasks) ? item.tasks : [];
    var plan = feed.plan || [];
    if (!plan.length) { item.tasks = baseTasks; return item; }
    // v4.0.2: a plan snapshot carries statuses, NOT a new row order. Matching
    // plan steps in plan order used to reorder the rows and then let the next
    // poll restore the server order — a visible jump on every plan_updated.
    // Keep the base row order and only move each matched row's status forward.
    if (!baseTasks.length) {
      item.tasks = plan.map(function (pin) {
        return {
          session_id: "",
          title: String((pin && pin.title) || ""),
          status: planToRail(pin && pin.status),
          result: ""
        };
      });
      return item;
    }
    var byTitle = {};
    plan.forEach(function (pin) {
      var title = normTitle(pin && pin.title);
      if (!title) return;
      if (!byTitle[title]) byTitle[title] = [];
      byTitle[title].push(planToRail(pin && pin.status));
    });
    baseTasks.forEach(function (row) {
      var bucket = byTitle[normTitle(row && row.title)];
      if (bucket && bucket.length) {
        row.status = advanceStatus(row.status, bucket.shift());
      }
    });
    item.tasks = baseTasks;
    return item;
  }

  // --- the running dot ------------------------------------------------------
  // The protocol now names the session a frame belongs to, so a call is
  // attributed to its exact task. When a frame carries no session (an older
  // server), the only defensible fallback stays: every row the server reports
  // as running.
  function liveTaskKeys() {
    var tasks = feed.lastTasks || [];
    var keys = {};
    var bySession = {};
    var i;
    for (i = 0; i < tasks.length; i += 1) {
      if (tasks[i] && tasks[i].session_id) {
        bySession[String(tasks[i].session_id)] = taskKey(tasks[i]);
      }
    }
    var open = 0;
    var unresolved = false;
    Object.keys(feed.calls).forEach(function (id) {
      open += 1;
      var sid = feed.calls[id];
      if (sid && bySession[sid]) keys[bySession[sid]] = true;
      else unresolved = true;
    });
    Object.keys(feed.activeSessions).forEach(function (sid) {
      if (!feed.activeSessions[sid] || !bySession[sid]) return;
      var key = bySession[sid];
      // A lost turn_finished must not leave a finished/stopped row pulsing.
      for (var t = 0; t < tasks.length; t += 1) {
        if (tasks[t] && taskKey(tasks[t]) === key && !STATUS_TERMINAL[tasks[t].status]) {
          keys[key] = true;
          break;
        }
      }
    });
    if (open && unresolved) {
      for (i = 0; i < tasks.length; i += 1) {
        if (tasks[i] && tasks[i].status === "running") keys[taskKey(tasks[i])] = true;
      }
    }
    return keys;
  }

  // Only a change in the dot SET writes to the DOM: an unchanged item still
  // costs zero mutations, which is what keeps a section the user opened open.
  function syncDots() {
    if (!bodyEl) return;
    var keys = liveTaskKeys();
    var sig = Object.keys(keys).sort().join("|");
    if (sig === feed.dotSig) return;
    feed.dotSig = sig;
    var nodes = bodyEl.querySelectorAll(".close-rail-task");
    for (var i = 0; i < nodes.length; i += 1) {
      var live = !!keys[nodes[i].getAttribute("data-task") || ""];
      nodes[i].classList.toggle("is-live", live);
      if (live) nodes[i].setAttribute("aria-busy", "true");
      else nodes[i].removeAttribute("aria-busy");
    }
  }

  function noteCallStart(msg) {
    var id = String(msg.call_id || msg.tool_call_id || "");
    if (!id) { feed.anonCalls += 1; id = "call:" + feed.anonCalls; }
    feed.calls[id] = String(msg.session_id || "");
    syncDots();
  }

  function noteCallEnd(msg) {
    var id = String(msg.call_id || msg.tool_call_id || "");
    if (id && feed.calls[id] !== undefined) {
      delete feed.calls[id];
    } else if (!id) {
      // An unnamed call must still release its dot; otherwise one frame without
      // an id left the row pulsing forever.
      var anon = Object.keys(feed.calls).filter(function (k) { return k.indexOf("call:") === 0; });
      if (anon.length) delete feed.calls[anon[anon.length - 1]];
    }
    syncDots();
  }

  function clearCallsForSession(sid) {
    if (!sid) return;
    Object.keys(feed.calls).forEach(function (id) {
      if (feed.calls[id] === String(sid)) delete feed.calls[id];
    });
  }

  function progressText(item) {
    var tasks = item && Array.isArray(item.tasks) ? item.tasks : [];
    var done = 0;
    for (var i = 0; i < tasks.length; i += 1) {
      if (tasks[i] && tasks[i].status === "done") done += 1;
    }
    return tt("close.rail.progress", { done: done, total: tasks.length });
  }

  function hasNeedsYou(item) {
    var tasks = item && Array.isArray(item.tasks) ? item.tasks : [];
    for (var i = 0; i < tasks.length; i += 1) {
      if (tasks[i] && tasks[i].status === "needs_you") return true;
    }
    return false;
  }

  function stripTasks(item) {
    if (!item || typeof item !== "object") return item;
    var copy = JSON.parse(JSON.stringify(item));
    delete copy.tasks;
    return copy;
  }

  function needsSignature(tasks) {
    var parts = [];
    (tasks || []).forEach(function (t) {
      if (t && t.status === "needs_you") parts.push(taskKey(t));
    });
    return parts.join("|");
  }

  // A task row only changes its status in place. The rows, their results, the
  // needs-you block, the goal and the brief all keep the full path, which is
  // what restores the open `data-sec` blocks.
  function patchTaskList(prev, item) {
    if (!bodyEl) return false;
    var prevTasks = prev && Array.isArray(prev.tasks) ? prev.tasks : [];
    var nextTasks = Array.isArray(item.tasks) ? item.tasks : [];
    if (prevTasks.length !== nextTasks.length) return false;
    var rows = bodyEl.querySelectorAll(".close-rail-task");
    if (rows.length !== nextTasks.length) return false;
    var i;
    for (i = 0; i < nextTasks.length; i += 1) {
      var key = taskKey(nextTasks[i]);
      if (key !== taskKey(prevTasks[i])) return false;
      if (rows[i].getAttribute("data-task") !== key) return false;
      if (String(prevTasks[i].title) !== String(nextTasks[i].title)) return false;
      if (String(prevTasks[i].result || "") !== String(nextTasks[i].result || "")) return false;
    }
    for (i = 0; i < nextTasks.length; i += 1) {
      var status = String(nextTasks[i].status || "");
      if (rows[i].getAttribute("data-status") !== status) {
        rows[i].setAttribute("data-status", status);
        var pillNode = rows[i].querySelector(".close-pill");
        if (pillNode) {
          pillNode.textContent = statusLabel(status);
          pillNode.setAttribute("data-status", status);
        }
      }
      syncRowStopButton(rows[i], item.id, nextTasks[i]);
    }
    var progress = bodyEl.querySelector(".close-rail-progress");
    if (progress) progress.textContent = progressText(item);
    return true;
  }

  // v4.0.2: in-place reconciliation for the common live transitions (a task
  // gains its result, the brief grows, a status moves). The DOM nodes — and a
  // <details> the user opened, and the rail's scroll position — survive.
  function patchItem(prev, item) {
    if (!bodyEl || !prev || !item) return false;
    if (String(prev.id || "") !== String(item.id || "")) return false;
    if (String(prev.title || "") !== String(item.title || "")) return false;
    if (String(prev.goal || "") !== String(item.goal || "")) return false;
    var prevTasks = Array.isArray(prev.tasks) ? prev.tasks : [];
    var nextTasks = Array.isArray(item.tasks) ? item.tasks : [];
    if (prevTasks.length !== nextTasks.length) return false;
    var i;
    for (i = 0; i < nextTasks.length; i += 1) {
      var key = taskKey(nextTasks[i]);
      if (key !== taskKey(prevTasks[i])) return false;
      if (rowsTitle(prevTasks[i]) !== rowsTitle(nextTasks[i])) return false;
    }
    if (needsSignature(prevTasks) !== needsSignature(nextTasks)) return false;
    var rows = bodyEl.querySelectorAll(".close-rail-task");
    if (rows.length !== nextTasks.length) return false;
    for (i = 0; i < nextTasks.length; i += 1) {
      if (rows[i].getAttribute("data-task") !== taskKey(nextTasks[i])) return false;
    }
    var headPill = bodyEl.querySelector(".close-rail-summary .close-pill");
    if (headPill) {
      var itemStatus = String(item.status || "");
      if (headPill.getAttribute("data-status") !== itemStatus) {
        headPill.setAttribute("data-status", itemStatus);
        headPill.textContent = statusLabel(itemStatus);
      }
    }
    var progress = bodyEl.querySelector(".close-rail-progress");
    if (progress) {
      var ptext = progressText(item);
      if (progress.textContent !== ptext) progress.textContent = ptext;
    }
    for (i = 0; i < nextTasks.length; i += 1) {
      var task = nextTasks[i];
      var row = rows[i];
      var status = String(task.status || "");
      if (row.getAttribute("data-status") !== status) {
        row.setAttribute("data-status", status);
        var pillNode = row.querySelector(".close-pill");
        if (pillNode) {
          pillNode.textContent = statusLabel(status);
          pillNode.setAttribute("data-status", status);
        }
      }
      syncTaskResult(row, task, i);
      syncRowStopButton(row, item.id, task);
    }
    syncBrief(item.brief);
    return true;
  }

  function rowsTitle(task) { return String((task && task.title) || ""); }

  function syncTaskResult(row, task, idx) {
    var existing = row.querySelector(".close-rail-task-more");
    var text = task && task.result ? String(task.result) : "";
    if (!text) {
      if (existing && existing.parentNode) existing.parentNode.removeChild(existing);
      return;
    }
    var sec = "task:" + (task.session_id || String(idx));
    if (!existing) {
      var more = document.createElement("details");
      more.className = "close-rail-task-more";
      more.setAttribute("data-sec", "task:" + (task.session_id || String(idx)));
      var moreTitle = document.createElement("summary");
      moreTitle.className = "close-rail-task-more-title";
      moreTitle.textContent = tt("close.task.result");
      more.appendChild(moreTitle);
      more.appendChild(el("div", "close-rail-task-result", text));
      row.appendChild(more);
      return;
    }
    if (existing.getAttribute("data-sec") !== sec) existing.setAttribute("data-sec", sec);
    var body = existing.querySelector(".close-rail-task-result");
    if (body && body.textContent !== text) body.textContent = text;
  }

  function syncBrief(brief) {
    if (!bodyEl) return;
    var raw = brief == null ? "" : String(brief);
    var existing = bodyEl.querySelector(".close-rail-brief");
    if (!raw.trim()) {
      if (existing && existing.parentNode) existing.parentNode.removeChild(existing);
      return;
    }
    if (!existing) {
      var details = document.createElement("details");
      details.className = "close-rail-brief";
      details.setAttribute("data-sec", "brief");
      var summary = document.createElement("summary");
      summary.textContent = tt("close.rail.brief");
      details.appendChild(summary);
      details.appendChild(el("pre", "close-rail-brief-body", raw));
      bodyEl.appendChild(details);
      return;
    }
    var pre = existing.querySelector(".close-rail-brief-body");
    if (pre && pre.textContent !== raw) pre.textContent = raw;
  }

  // Every source (first paint, poll, plan_updated) lands here, so the 1.7.0 rule
  // holds for all of them: an unchanged item does no DOM work at all.
  function paint(item) {
    var signature = railSignature(item);
    var prev = feed.lastItem;
    if (signature === lastSignature) {
      feed.lastItem = item;
      feed.lastTasks = item && Array.isArray(item.tasks) ? item.tasks.slice() : [];
      syncDots();
      paintStopAll();
      return;
    }
    var statusOnly = !!item && !!prev &&
      railSignature(stripTasks(item)) === railSignature(stripTasks(prev)) &&
      !hasNeedsYou(item) && !hasNeedsYou(prev);
    var patched = false;
    if (statusOnly) {
      patched = patchTaskList(prev, item);
    } else if (item && prev) {
      patched = patchItem(prev, item);
    }
    feed.lastItem = item;
    feed.lastTasks = item && Array.isArray(item.tasks) ? item.tasks.slice() : [];
    if (patched) {
      lastSignature = signature;
      syncDots();
      paintStopAll();
      return;
    }
    render(item);
    // The rows are new nodes, so the dot set must be re-applied even when it is
    // the same set as before the rebuild.
    feed.dotSig = "";
    syncDots();
    paintStopAll();
  }

  function render(item) {
    if (!bodyEl) return;
    // v1.7.0: unchanged data means NO DOM work at all — that is what keeps a
    // block the user opened from closing on the next 3s poll.
    var signature = railSignature(item);
    if (signature === lastSignature) return;
    lastSignature = signature;
    var openState = collectOpenSections();
    // v4.0.2: a full redraw keeps the rail's own scroll position; on Windows a
    // classic scrollbar appearing mid-rebuild used to jump the list up.
    var prevScroll = bodyEl.scrollTop || 0;
    bodyEl.innerHTML = "";

    if (!item) {
      // v2.0: the same quiet shape as the other empty states — one glyph from
      // the existing .ic set, one sentence, no call to action.
      var emptyBox = el("div", "close-rail-empty");
      var emptyGlyph = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      emptyGlyph.setAttribute("class", "ic empty-ic");
      emptyGlyph.setAttribute("viewBox", "0 0 24 24");
      emptyGlyph.setAttribute("aria-hidden", "true");
      emptyGlyph.innerHTML = '<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>';
      emptyBox.appendChild(emptyGlyph);
      emptyBox.appendChild(el("span", "empty-text", tt("close.rail.empty")));
      bodyEl.appendChild(emptyBox);
      applyOpenSections(openState);
      return;
    }

    var tasks = Array.isArray(item.tasks) ? item.tasks : [];
    var done = tasks.filter(function (t) { return t.status === "done"; }).length;
    var waiting = tasks.filter(function (t) { return t.status === "needs_you"; });

    var head = el("div", "close-rail-summary");
    head.appendChild(pill(item.status));
    head.appendChild(el("span", "close-rail-progress", tt("close.rail.progress", { done: done, total: tasks.length })));
    bodyEl.appendChild(head);

    if (waiting.length) {
      var needs = el("section", "close-rail-needs");
      needs.appendChild(el("div", "close-rail-needs-title", tt("close.rail.needs", { n: waiting.length })));
      waiting.forEach(function (task) {
        var row = el("button", "close-rail-needs-row", task.title);
        row.type = "button";
        row.addEventListener("click", function () { openSession(task.session_id); });
        needs.appendChild(row);
      });
      bodyEl.appendChild(needs);
    }

    var goal = el("section", "close-rail-block");
    goal.appendChild(el("div", "close-rail-label", tt("close.goal")));
    goal.appendChild(el("div", "close-rail-goal", item.goal && item.goal.trim() ? item.goal : tt("close.no.goal")));
    bodyEl.appendChild(goal);

    var list = el("section", "close-rail-block");
    list.appendChild(el("div", "close-rail-label", tt("close.tasks")));
    if (!tasks.length) {
      list.appendChild(el("div", "close-rail-muted", tt("close.no.tasks")));
    } else {
      tasks.forEach(function (task, idx) {
        var row = el("div", "close-rail-task");
        row.setAttribute("data-status", task.status);
        // v1.7.1: the row's stable identity, so the running dot can be toggled
        // in place without repainting the list.
        row.setAttribute("data-task", taskKey(task));
        var top = el("div", "close-rail-task-top");
        var dot = el("span", "close-rail-task-live-dot");
        dot.setAttribute("aria-hidden", "true");
        top.appendChild(dot);
        top.appendChild(pill(task.status));
        var hasSession = task.session_id && String(task.session_id).indexOf("plan:") !== 0;
        var title;
        if (hasSession) {
          title = el("button", "close-rail-task-title", task.title);
          title.type = "button";
          title.title = tt("close.open.session");
          title.addEventListener("click", function () { openSession(task.session_id); });
        } else {
          // A planned row has no session to open yet: a static label instead of
          // a dead button.
          title = el("span", "close-rail-task-title is-static", task.title);
        }
        top.appendChild(title);
        var stopBtn = buildStopButton(item.id, task);
        if (stopBtn) top.appendChild(stopBtn);
        row.appendChild(top);
        if (task.result) {
          // v1.7.0: every expandable block carries a stable `data-sec` so the
          // open state can be restored after a redraw.
          var more = document.createElement("details");
          more.className = "close-rail-task-more";
          more.setAttribute("data-sec", "task:" + (task.session_id || String(idx)));
          var moreTitle = document.createElement("summary");
          moreTitle.className = "close-rail-task-more-title";
          moreTitle.textContent = tt("close.task.result");
          more.appendChild(moreTitle);
          more.appendChild(el("div", "close-rail-task-result", task.result));
          row.appendChild(more);
        }
        list.appendChild(row);
      });
    }
    bodyEl.appendChild(list);

    if (item.brief && item.brief.trim()) {
      var details = document.createElement("details");
      details.className = "close-rail-brief";
      details.setAttribute("data-sec", "brief");
      var summary = document.createElement("summary");
      summary.textContent = tt("close.rail.brief");
      details.appendChild(summary);
      var pre = el("pre", "close-rail-brief-body", item.brief);
      details.appendChild(pre);
      bodyEl.appendChild(details);
    }

    // Re-open exactly the blocks the user had open before this redraw.
    applyOpenSections(openState);
    if (prevScroll) bodyEl.scrollTop = prevScroll;
  }

  // --- the protocol feed (v1.7.1) ------------------------------------------
  // Called by app.js for every frame of the app-server stream, before it is
  // mapped onto the transcript. v4.0.2: frames carry the session that owns the
  // turn, so a worker's plan never overwrites the item's plan and its calls are
  // attributed to the right task row.
  function onProtocolEvent(msg) {
    if (!msg || !sessionId) return;
    var type = String(msg.type || "");
    var origin = msg.session_id ? String(msg.session_id) : "";
    var own = !origin || origin === sessionId;
    if (type === "stream_status") {
      setFeedMode(String(msg.state || "") === "live" ? "live" : "polling");
      return;
    }
    if (type === "hello_ack") { setFeedMode("live"); return; }
    if (type === "plan_updated") {
      // A worker session can have a plan of its own; it is not this item's plan.
      if (!own) return;
      feed.plan = Array.isArray(msg.items) ? msg.items : [];
      // No base yet means no session ids and no brief to paint around; the poll
      // is the only source that can build the rail, so ask for it once.
      if (!feed.base) { refresh(); return; }
      paint(compose());
      return;
    }
    if (type === "tool_call_started") { noteCallStart(msg); return; }
    if (type === "tool_call_finished") { noteCallEnd(msg); return; }
    if (type === "turn_started") {
      if (!own) {
        feed.activeSessions[origin] = true;
        syncDots();
        refreshSoon();
      }
      return;
    }
    if (type === "turn_finished") {
      if (!own) {
        // A dispatched worker finished: its caller turn is still alive, so only
        // this worker's dots clear and one coalesced snapshot brings in its
        // result. The orchestrator's plan overlay stays until its own turn ends.
        delete feed.activeSessions[origin];
        clearCallsForSession(origin);
        syncDots();
        refreshSoon(120);
        return;
      }
      feed.calls = {};
      syncDots();
      // Exactly one poll: it is the authoritative end-of-turn snapshot (results,
      // needs-you, the brief), and it retires the plan overlay with it.
      feed.dropPlanOnPoll = true;
      refresh();
      return;
    }
  }

  // The legacy /events stream is NOT a health signal — only the app-server is —
  // but where that route does not exist it is the only thing that can light the
  // dot, so it may drive the dot and nothing else.
  function onStreamEvent(event) {
    if (!event || !sessionId) return;
    var type = String(event.type || "");
    if (type === "tool_call_started") { noteCallStart(event); return; }
    if (type === "tool_call_finished") { noteCallEnd(event); return; }
    if (type === "status_changed" &&
        (event.status === "completed" || event.status === "error" || event.status === "cancelled")) {
      var origin = event.session_id ? String(event.session_id) : "";
      if (origin) {
        delete feed.activeSessions[origin];
        clearCallsForSession(origin);
        syncDots();
        return;
      }
      if (Object.keys(feed.calls).length) {
        feed.calls = {};
        syncDots();
      }
    }
  }

  function init() {
    rail = byId("close-rail");
    bodyEl = byId("close-rail-body");
    if (!rail) return;
    buildFeedStatus();
    if (window.AppServer && typeof window.AppServer.subscribe === "function") {
      window.AppServer.subscribe(onProtocolEvent);
    }
    var hideBtn = byId("close-rail-hide");
    if (hideBtn) hideBtn.addEventListener("click", function () {
      hiddenByUser = true;
      hideRail();
      stopPolling();
      disarmHealthCheck();
    });
    var toggleBtn = byId("close-rail-toggle");
    if (toggleBtn) toggleBtn.addEventListener("click", function (e) {
      if (e && e.stopPropagation) e.stopPropagation();
      toggleRail();
    });
    var refreshBtn = byId("close-rail-refresh");
    if (refreshBtn) refreshBtn.addEventListener("click", function () {
      hiddenByUser = false;
      startPolling();
      refresh();
    });
    var stopAllBtn = byId("close-rail-stop-all");
    if (stopAllBtn) stopAllBtn.addEventListener("click", function () {
      stopAllTasks(stopAllBtn);
    });
    // v4.0.2: recover from a background tab / sleep / re-shown window without
    // waiting for the next 3 s tick (timers are throttled while hidden).
    document.addEventListener("visibilitychange", function () {
      if (document.visibilityState === "visible" && sessionId && !hiddenByUser) {
        refreshSoon(0);
        if (feed.mode === "live") armHealthCheck();
      }
    });
    window.addEventListener("focus", function () {
      if (sessionId && !hiddenByUser) refreshSoon(0);
    });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }

  window.CloseRail = {
    setSession: setSession,
    refresh: refresh,
    refreshSoon: refreshSoon,
    hide: hide,
    toggle: toggleRail,
    open: function () { hiddenByUser = false; showRail(); startPolling(); refresh(); },
    relang: function () {
      paintFeedStatus(true);
      // Re-render with the new dictionary so every label in the rail (pills,
      // block titles, stop controls) switches language immediately. A forced
      // render (not the in-place patch, which reuses the old text nodes).
      lastSignature = null;
      feed.lastItem = null;
      feed.lastTasks = [];
      feed.dotSig = "";
      paint(compose());
      if (applyCloseMode.last !== undefined) applyCloseMode(applyCloseMode.last);
    },
    feedMode: function () { return feed.mode; },
    onProtocolEvent: onProtocolEvent,
    onStreamEvent: onStreamEvent,
    isVisible: function () { return !!rail && !rail.classList.contains("hidden"); }
  };
})();
