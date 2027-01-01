// workbench.js - the right-hand workbench (v3.0).
//
// The panel already had Browser / Preview / Files / Terminal. What it did not
// have is the one thing a Close conversation produces most: sub-agents. They
// were reachable only through a popover of counters, and their live output only
// as a finished report - so watching a worker work meant waiting for it to stop.
//
// This module owns that one tab and the two top-bar entries that open the
// workbench directly. It is a separate file because the frontend is already one
// long script: a new pane must not make it longer.
(function () {
  "use strict";

  var POLL_MS = 2000;
  var timer = 0;
  var lastItems = [];
  // The last running count and cap, kept beside the items. A structural repaint
  // (the row toggle) must not lose them: passing 0 made the header read "N/0"
  // and the live dot claim activity that did not exist.
  var lastRunning = 0;
  var lastCap = 0;
  var expanded = {};   // task_id -> true while its log is open
  var lastPaint = "";

  function byId(id) { return document.getElementById(id); }
  function tt(key, fallback) {
    try { if (typeof t === "function") { var v = t(key); if (v && v !== key) return v; } } catch (e) {}
    return fallback;
  }
  /// Escape a value for use INSIDE a quoted CSS attribute selector.
  ///
  /// v3.0.6 (I-37): task ids were concatenated raw, so an id containing a quote
  /// produced an invalid selector, querySelector threw, and the caller swallowed
  /// the exception — the elapsed column simply stopped updating.
  function cssEscape(s) {
    if (window.CSS && typeof window.CSS.escape === "function") return window.CSS.escape(s);
    return String(s).replace(/["\\\]\[]/g, "\\$&");
  }

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  function apiBase() {
    try { return typeof API_BASE === "string" ? API_BASE : ""; } catch (e) { return ""; }
  }
  function withToken(url) {
    var tok = "";
    try { tok = API_TOKEN || ""; } catch (e) {}
    if (!tok) return url;
    return url + (url.indexOf("?") >= 0 ? "&" : "?") + "token=" + encodeURIComponent(tok);
  }

  function currentTab() {
    try { return window.CloseWorkspace.state().tab; } catch (e) { return ""; }
  }
  function panelOpen() {
    try { return !!window.CloseWorkspace.isOpen(); } catch (e) { return false; }
  }

  function elapsed(ms) {
    var s = Math.max(0, Math.round((ms || 0) / 1000));
    if (s < 60) return s + "s";
    return Math.floor(s / 60) + "m " + (s % 60) + "s";
  }

  // The log is a bounded tail: a worker that has run 400 steps must not
  // rebuild a 400-row list every two seconds.
  function logLines(item) {
    var raw = item && item.log;
    if (!raw) return [];
    if (typeof raw === "string") return raw.split("\n");
    if (Array.isArray(raw)) return raw.map(function (l) { return String(l); });
    return [];
  }

  // v3.0 R7 §C7: the finished list opens on ten rows and grows ten at a time.
  // The footer says how many are LEFT (computed), because "show 37 more" for a
  // page of ten would be a number nobody measured.
  var FINISHED_PAGE = 10;
  var finishedShown = FINISHED_PAGE;

  function isFinished(status) {
    var s = String(status || "").toLowerCase();
    return s === "done" || s === "ok" || s === "failed" || s === "error" ||
      s === "cancelled" || s === "canceled" || s === "completed";
  }

  function paint(items, running, cap) {
    var host = byId("ws-agents");
    if (!host) return;
    var live = [];
    var done = [];
    items.forEach(function (it) { (isFinished(it.status) ? done : live).push(it); });
    var sig = JSON.stringify([running, cap, finishedShown, live.length, done.length, items.map(function (i) {
      return [i.task_id, i.status, i.step, i.tool_calls, (i.log || []).length];
    })]);
    // A repaint that changes nothing is what made the old rail flicker, so a
    // stable signature short-circuits it. The elapsed clock is the one value
    // that must still move: it is written straight into the DOM below.
    var structural = sig !== lastPaint;
    if (structural) {
      lastPaint = sig;
      var html = "";
      html += '<div class="wb-agents-head"><span>' +
        esc(tt("wb.agents.count", "Sub-agents")) + " " + items.length + "/" + (cap || 0) +
        (running ? ' <span class="wb-live-dot"></span>' : "") + "</span></div>";
      if (!items.length) {
        html += '<div class="wb-empty">' + esc(tt("wb.agents.empty", "No sub-agent is running. When a goal is split into several tasks, they appear here with their live output.")) + "</div>";
      }
      if (live.length) {
        html += '<div class="wb-agents-sub">' + esc(tt("wb.agents.live", "Running")) + " " + live.length + "</div>";
      }
      live.forEach(function (it, idx) {
        var open = !!expanded[it.task_id];
        html += '<div class="wb-agent" data-agent-id="' + esc(it.task_id) + '" data-open="' + (open ? 1 : 0) + '">';
        html += '<div class="wb-agent-row" role="button" tabindex="0">';
        html += '<span class="wb-dot ' + esc(it.status || "running") + '"></span>';
        html += '<span class="wb-agent-task">' + esc((it.task || "").slice(0, 120)) + "</span>";
        html += '<span class="wb-agent-meta">' + esc(it.status || "") +
          " · " + esc(tt("wb.step", "step")) + " " + (it.step || 0) +
          " · " + (it.tool_calls || 0) + " " + esc(tt("wb.calls", "calls")) + "</span>";
        html += '<span class="wb-agent-elapsed" data-elapsed-for="' + esc(it.task_id) + '">' + esc(elapsed(it.elapsed_ms)) + "</span>";
        html += "</div>";
        if (open) {
          var lines = logLines(it).slice(-200);
          html += '<pre class="wb-agent-log">' +
            esc(lines.length ? lines.join("\n") : tt("wb.agents.nolog", "(no output yet)")) + "</pre>";
        }
        html += "</div>";
      });
      if (done.length) {
        // Done: ten rows, then one footer that adds ten more and says how
        // many are still hidden. §C7 is judged on this list.
        var shown = done.slice(0, finishedShown);
        html += '<div class="wb-agents-sub">' + esc(tt("wb.agents.done", "Completed")) + " " + done.length + "</div>";
        shown.forEach(function (it) {
          var open = !!expanded[it.task_id];
          html += '<div class="wb-agent" data-agent-id="' + esc(it.task_id) + '" data-open="' + (open ? 1 : 0) + '">';
          html += '<div class="wb-agent-row" role="button" tabindex="0">';
          html += '<span class="wb-dot ' + esc(it.status || "done") + '"></span>';
          html += '<span class="wb-agent-task">' + esc((it.task || "").slice(0, 120)) + "</span>";
          html += '<span class="wb-agent-meta">' + esc(it.status || "") +
            " · " + esc(tt("wb.step", "step")) + " " + (it.step || 0) +
            " · " + (it.tool_calls || 0) + " " + esc(tt("wb.calls", "calls")) + "</span>";
          html += "</div>";
          if (open) {
            var flines = logLines(it).slice(-200);
            html += '<pre class="wb-agent-log">' +
              esc(flines.length ? flines.join("\n") : tt("wb.agents.nolog", "(no output yet)")) + "</pre>";
          }
          html += "</div>";
        });
        var left = done.length - shown.length;
        if (left > 0) {
          html += '<button type="button" class="wb-more">' +
            esc(tt("wb.agents.more", "Show {n} more").split("{n}").join(String(left))) + "</button>";
        }
      }
      host.innerHTML = html;
    } else {
      items.forEach(function (it) {
        // v3.0.6 (I-37): an id with a quote in it made the selector throw, and
        // the throw was swallowed by the caller — the elapsed column silently
        // stopped updating. CSS.escape is the standard answer; the fallback keeps
        // older WebViews working.
        var el = host.querySelector('[data-elapsed-for="' + cssEscape(String(it.task_id)) + '"]');
        if (el) el.textContent = elapsed(it.elapsed_ms);
      });
      // An open log keeps growing while the worker runs: refresh only that one.
      items.forEach(function (it) {
        if (!expanded[it.task_id]) return;
        var box = host.querySelector('[data-agent-id="' + cssEscape(String(it.task_id)) + '"] .wb-agent-log');
        if (!box) return;
        var lines = logLines(it).slice(-200);
        var text = lines.length ? lines.join("\n") : tt("wb.agents.nolog", "(no output yet)");
        if (box.textContent !== text) box.textContent = text;
      });
    }
    paintStatusDot(items.length);
  }

  function paintStatusDot(n) {
    // v3.0 R7-B: the dot belongs to the tab MODEL now (the strip is redrawn on
    // every change), so it is set there instead of on a DOM node that may be
    // replaced a frame later.
    try {
      if (window.CloseWorkspace && window.CloseWorkspace.setDot) window.CloseWorkspace.setDot("agents", n > 0);
    } catch (e) {}
  }

  function refresh() {
    // R23-A: this pane showed the whole process. It asks for the conversation
    // on screen, and a window with no conversation has nothing to show.
    var session = "";
    try { session = (typeof currentSessionId === "string" && currentSessionId) ? currentSessionId : ""; } catch (e) {}
    if (!session) {
      lastItems = [];
      lastRunning = 0;
      paint(lastItems, lastRunning, lastCap);
      return Promise.resolve(lastItems);
    }
    var url = withToken(apiBase() + "/api/subagents?session=" + encodeURIComponent(session));
    return fetch(url, { cache: "no-store" })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        lastItems = (d && d.items) || [];
        lastRunning = (d && d.running) || 0;
        lastCap = (d && d.cap) || 0;
        paint(lastItems, lastRunning, lastCap);
        return lastItems;
      })
      .catch(function () { return lastItems; });
  }

  // v3.0: the pane is EVENT-driven. app.js already exposes the protocol stream
  // as window.AppServer.subscribe, so a sub-agent starting, finishing or calling
  // a tool repaints this pane within a frame. The timer is the fallback for a
  // degraded stream only — a live stream plus a 2s poll is precisely the
  // "always two seconds late" cost this release exists to remove.
  // v3.0.6 (I-14): sub_agent_report is the name the backend actually emits.
  // "subagent_started" / "subagent_progress" were never produced by anything in
  // this tree; they are gone rather than left as names to wait for.
  var SUBAGENT_EVENTS = ["sub_agent_report",
    "tool_call_started", "tool_call_finished", "status_changed", "turn_outcome", "error"];
  var subscribed = false;
  var debounce = 0;

  function scheduleRefresh() {
    if (debounce) return;
    debounce = setTimeout(function () {
      debounce = 0;
      refresh();
    }, 120);
  }

  function onStreamEvent(msg) {
    if (!panelOpen() || currentTab() !== "agents") return;
    var type = msg && msg.type;
    if (SUBAGENT_EVENTS.indexOf(type) === -1) return;
    scheduleRefresh();
  }

  function arm() {
    stop();
    if (!subscribed && window.AppServer && window.AppServer.subscribe) {
      window.AppServer.subscribe(onStreamEvent);
      subscribed = true;
    }
    if (!panelOpen() || currentTab() !== "agents") return;
    refresh();
    var live = false;
    try { live = window.AppServer && window.AppServer.state && window.AppServer.state() === "live"; } catch (e) {}
    if (!live) timer = setInterval(refresh, POLL_MS);
  }
  function stop() {
    if (timer) { clearInterval(timer); timer = 0; }
    if (debounce) { clearTimeout(debounce); debounce = 0; }
  }

  function bindPane() {
    var host = byId("ws-agents");
    if (!host || host.getAttribute("data-bound") === "1") return;
    host.setAttribute("data-bound", "1");
    host.addEventListener("click", function (ev) {
      var more = ev.target.closest ? ev.target.closest(".wb-more") : null;
      if (more) {
        finishedShown += FINISHED_PAGE;
        lastPaint = "";
        paint(lastItems, lastRunning, lastCap);
        return;
      }
      var row = ev.target.closest ? ev.target.closest(".wb-agent-row") : null;
      if (!row) return;
      var box = row.parentElement;
      var id = box && box.getAttribute("data-agent-id");
      if (!id) return;
      expanded[id] = !expanded[id];
      lastPaint = "";   // force one structural repaint for the toggle
      paint(lastItems, lastRunning, lastCap);
    });
    host.addEventListener("keydown", function (ev) {
      if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
      if (ev.key !== "Enter" && ev.key !== " ") return;
      var row = ev.target.closest ? ev.target.closest(".wb-agent-row") : null;
      if (!row) return;
      ev.preventDefault();
      row.click();
    });
  }

  function openTab(tab) {
    try {
      if (!panelOpen()) window.CloseWorkspace.open();
      window.CloseWorkspace.setTab(tab);
    } catch (e) {}
    setTimeout(arm, 30);
  }

  function bindTopbar() {
    var term = byId("tb-terminal");
    if (term) term.addEventListener("click", function () { openTab("terminal"); });
    var deliv = byId("tb-deliverables");
    if (deliv) deliv.addEventListener("click", function () { openTab("files"); });
  }

  function init() {
    bindPane();
    bindTopbar();
    // A tab switch is the only event that can turn this pane on or off.
    // v3.0 W3: the strip is RECONCILED now (ws-tabs.js keeps its nodes), but
    // new tabs are still created after this runs — a listener bound per node
    // missed them, so the poll kept running on a tab nobody was looking at.
    // The host is static; delegate on it.
    var strip = byId("ws-tabs");
    if (strip) {
      strip.addEventListener("click", function (ev) {
        var t = ev && ev.target;
        if (!t || !t.closest || !t.closest(".ws-tab")) return;
        setTimeout(arm, 30);
      });
    }
    var wsClose = byId("ws-close");
    if (wsClose) wsClose.addEventListener("click", stop);
    // The workspace panel can also open from a model tool call; watch for it.
    document.addEventListener("close:workspace-opened", function () { setTimeout(arm, 30); });
  }

  window.CloseWorkbench = {
    init: init,
    openAgents: function () { openTab("agents"); },
    openTerminal: function () { openTab("terminal"); },
    refresh: refresh
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
