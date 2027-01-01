// v3.2 tool parity UI: renders present-tool deliverables as clickable cards and
// exposes helper summaries for the reference-parity tool families. Kept in its own
// file so the pre-existing app-*.js files stay under the 4000-line budget.
(function (root) {
  "use strict";

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function fmtBytes(n) {
    n = Number(n || 0);
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
    return (n / (1024 * 1024)).toFixed(1) + " MB";
  }

  function baseName(p) {
    var s = String(p || "").replace(/[\\/]+$/, "");
    var i = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
    return i >= 0 ? s.slice(i + 1) : s;
  }

  function api(path) {
    return typeof apiUrl === "function" ? apiUrl(path) : path;
  }

  function activeSession() {
    try {
      if (typeof currentSessionId !== "undefined" && currentSessionId) return currentSessionId;
    } catch (e) { /* not defined yet */ }
    return "";
  }

  function mergeFiles(prev, next) {
    var out = (prev || []).slice();
    (next || []).forEach(function (f) {
      if (!f || !f.path) return;
      var idx = out.findIndex(function (x) { return x.path === f.path; });
      var item = {
        path: String(f.path),
        description: f.description || "",
        bytes: Number(f.bytes || 0),
        turn: f.turn || 0,
        created_at: f.created_at || ""
      };
      if (idx >= 0) out[idx] = item; else out.push(item);
    });
    return out;
  }

  function ensureCard(sessionId) {
    var list = document.getElementById("message-list");
    if (!list) return null;
    var id = "presented-" + String(sessionId || "current").replace(/[^a-zA-Z0-9_-]/g, "_");
    var card = document.getElementById(id);
    if (!card) {
      card = document.createElement("div");
      card.id = id;
      card.className = "present-deliverables";
      list.appendChild(card);
    }
    return card;
  }

  function paint(card, files) {
    if (!card) return;
    card.__files = files;
    if (!files.length) {
      card.classList.add("hidden");
      return;
    }
    card.classList.remove("hidden");
    var headText = (typeof t === "function") ? t("parity.presented", { n: files.length }) : ("Delivered " + files.length + " file(s)");
    var html = '<div class="present-deliverables-head"><span>' + esc(headText) + '</span></div>';
    files.forEach(function (f) {
      var name = esc(baseName(f.path));
      var desc = f.description ? '<span class="present-deliverables-desc">' + esc(f.description) + '</span>' : '';
      html += '<button type="button" class="present-deliverables-row" data-path="' + esc(f.path) + '">' +
        '<span><span class="present-deliverables-path">' + name + '</span>' + desc + '</span>' +
        '<span class="present-deliverables-size">' + fmtBytes(f.bytes) + '</span></button>';
    });
    card.innerHTML = html;
    Array.prototype.forEach.call(card.querySelectorAll(".present-deliverables-row"), function (btn) {
      btn.addEventListener("click", function () {
        var p = btn.getAttribute("data-path") || "";
        if (p && root.CloseWorkspace && root.CloseWorkspace.openPath) {
          try { root.CloseWorkspace.openPath(p, "preview"); } catch (e) { /* host has no preview */ }
        }
      });
    });
  }

  function renderDeliverables(files, sessionId) {
    var sid = sessionId || activeSession();
    var card = ensureCard(sid);
    if (!card) return;
    var merged = mergeFiles(card.__files || [], files);
    paint(card, merged);
  }

  function load() {
    var sid = activeSession();
    if (!sid) return Promise.resolve([]);
    return fetch(api("/api/deliverables?session=" + encodeURIComponent(sid)))
      .then(function (r) { return r.json(); })
      .then(function (data) {
        var presented = (data && data.presented) || [];
        if (presented.length) renderDeliverables(presented, sid);
        return presented;
      })
      .catch(function () { return []; });
  }

  function onEvent(evt) {
    if (!evt) return;
    if (evt.type === "deliverables_presented") {
      renderDeliverables(evt.files || [], evt.session_id || "");
    } else if (evt.type === "tool_call_finished" && evt.name === "present" && evt.status === "ok") {
      // Fallback for hosts that do not persist/forward the event: the result
      // text carries one "Presented <path>" line per file.
      var files = [];
      String(evt.result || evt.output || "").split("\n").forEach(function (line) {
        var m = line.match(/^Presented\s+(.+)$/);
        if (m) files.push({ path: m[1].trim(), description: "", bytes: 0 });
      });
      if (files.length) renderDeliverables(files, activeSession());
    } else if (evt.type === "session_title_changed" || evt.type === "resync_needed") {
      load();
    }
  }

  // Row-summary helper for the reference-parity tool families (used by tests and by
  // hosts that want a one-line description without the full card builder).
  function toolSummary(name, args) {
    var a = args && typeof args === "object" ? args : {};
    switch (String(name || "")) {
      case "terminal_open": return "open terminal " + (a.name || a.type || "shell");
      case "terminal_send": return "send to " + (a.sessionId || "terminal");
      case "terminal_read": return "read " + (a.sessionId || "terminal");
      case "terminal_signal": return (a.signal || "signal") + " -> " + (a.sessionId || "terminal");
      case "terminal_close": return "close " + (a.sessionId || "terminal");
      case "terminal_list": return "list terminals";
      case "run_code": return "code: " + String(a.description || "").slice(0, 60);
      case "present": return "present " + ((a.files && a.files.length) || 0) + " file(s)";
      case "document_read": return "read document " + baseName(a.input || "");
      case "document_create": return "create " + (a.format || "doc") + " " + baseName(a.path || "");
      case "document_convert": return "convert " + baseName(a.input || "") + " -> " + (a.format || "");
      case "document_render": return "render " + baseName(a.input || "");
      case "document_recalculate": return "recalculate " + baseName(a.input || "");
      case "session_search": return "search sessions: " + (a.query || "");
      case "session_event_search": return "search events: " + (a.query || "");
      case "session_trace": return "trace session " + (a.session_id || "current");
      case "session_event_trace": return "trace event #" + (a.seq != null ? a.seq : "?");
      case "session_event_read": return "read event #" + (a.seq != null ? a.seq : "?");
      case "list_session": return "list sessions";
      case "list_workspace": return "list workspaces";
      case "job_list": return "list jobs";
      case "job_output": return "read job " + (a.job_id || "");
      case "job_kill": return "kill job " + (a.job_id || "");
      default: return "";
    }
  }

  root.CloseParity = {
    onEvent: onEvent,
    renderDeliverables: renderDeliverables,
    load: load,
    toolSummary: toolSummary,
    _esc: esc,
    _fmtBytes: fmtBytes,
    _mergeFiles: mergeFiles
  };

  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("DOMContentLoaded", function () {
      setTimeout(function () { load(); }, 400);
    });
    root.addEventListener("focus", function () { load(); });
  }
})(typeof self !== "undefined" ? self : this);
