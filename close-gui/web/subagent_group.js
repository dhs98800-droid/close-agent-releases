// v1.0.57 — pure aggregation logic for the chat-stream sub-agent GROUP card.
//
// The old UI appended one artifact card per finished sub-agent, flooding the
// chat (N sub-agents = N cards). This module builds ONE collapsible group model
// and renders ONE card body from the live sub-agent items. It is a standalone
// UMD module so it can be unit-tested with plain Node (no DOM, no browser).
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.SubAgentGroup = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function statusClass(s) {
    if (s === "running") return "running";
    if (s === "cancelled") return "cancelled";
    return "done";
  }

  function fmtElapsed(ms) {
    if (ms == null) return "";
    var s = Math.floor(ms / 1000);
    if (s < 60) return s + "s";
    var m = Math.floor(s / 60);
    s = s % 60;
    if (m < 60) return m + "m" + s + "s";
    return Math.floor(m / 60) + "h" + (m % 60) + "m";
  }

  // Aggregate the live sub-agent items into a single group model.
  // Running entries sort first (they must stay visible); then by elapsed desc.
  function buildModel(items) {
    var list = (items || []).filter(Boolean);
    var running = 0, done = 0, cancelled = 0;
    list.forEach(function (it) {
      var st = it.status || (it.report_path ? "done" : "running");
      if (st === "running") running++;
      else if (st === "cancelled") cancelled++;
      else done++;
    });
    // v3.0.3 R27: this card is a view of ONE conversation, and the server no
    // longer returns records that name none (they live behind the popover's
    // "unknown session" row). A record that names no conversation must never be drawn
    // here — that was the R26 regression, one conversation's work on another.
    var ordered = list.slice().sort(function (a, b) {
      var ar = a.status === "running" ? 0 : 1;
      var br = b.status === "running" ? 0 : 1;
      if (ar !== br) return ar - br;
      return (b.elapsed_ms || 0) - (a.elapsed_ms || 0);
    });
    return { total: list.length, running: running, done: done, cancelled: cancelled, entries: ordered };
  }

  // Render the WHOLE group card (a single `.subagent-group` root) as an HTML
  // string. Exactly one root and one `.sa-group-entry` per sub-agent are
  // produced, so the chat stream can never show more than one group card.
  // opts: { collapsed: bool, labels: { title, running, done, cancelled, open, empty } }
  function renderGroupBody(model, opts) {
    opts = opts || {};
    var labels = opts.labels || {};
    var collapsed = opts.collapsed !== false; // default collapsed
    var m = model || buildModel([]);

    var head = '<div class="sa-group-head" role="button" tabindex="0" aria-expanded="' +
      (collapsed ? "false" : "true") + '">';
    head += '<span class="sa-group-chevron">' + (collapsed ? "\u25b8" : "\u25be") + "</span>";
    head += '<span class="sa-group-title">' + esc(labels.title || "Sub-agents") + " \u00b7 " + m.total + "</span>";
    var counts = [];
    if (m.running) counts.push('<span class="sa-group-running">' + m.running + " " + esc(labels.running || "running") + "</span>");
    if (m.done) counts.push(m.done + " " + esc(labels.done || "done"));
    if (m.cancelled) counts.push(m.cancelled + " " + esc(labels.cancelled || "stopped"));
    head += '<span class="sa-group-counts">' + counts.join(" \u00b7 ") + "</span>";
    head += "</div>";

    var body = '<div class="sa-group-body">';
    if (!m.total) {
      body += '<div class="sa-group-empty">' + esc(labels.empty || "No sub-agents") + "</div>";
    }
    m.entries.forEach(function (it) {
      var st = it.status || (it.report_path ? "done" : "running");
      var cls = statusClass(st);
      var label = st === "running"
        ? (labels.running || "running")
        : (st === "cancelled" ? (labels.cancelled || "stopped") : (labels.done || "done"));
      body += '<div class="sa-group-entry" data-id="' + esc(it.task_id || "") + '">';
      body += '<div class="sa-group-entry-row"><span class="sa-item-status ' + cls + '"></span>';
      body += '<span class="sa-group-entry-status">' + esc(label) +
        (it.elapsed_ms != null ? " \u00b7 " + fmtElapsed(it.elapsed_ms) : "") + "</span>";
      if (it.report_path) {
        body += '<button type="button" class="btn-ghost sm sa-group-open" data-id="' +
          esc(it.task_id || "") + '">' + esc(labels.open || "Open") + "</button>";
      }
      body += "</div>";
      body += '<div class="sa-group-entry-task" title="' + esc(it.task || "") + '">' +
        esc((it.task || "").substring(0, 140)) + "</div>";
      body += "</div>";
    });
    body += "</div>";

    return '<div class="subagent-group' + (collapsed ? " collapsed" : "") + '">' + head + body + "</div>";
  }

  return {
    buildModel: buildModel,
    renderGroupBody: renderGroupBody,
    fmtElapsed: fmtElapsed,
    statusClass: statusClass,
    esc: esc,
  };
});
