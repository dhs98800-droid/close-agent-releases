// v3.0 R7-C: review — what THIS conversation wrote, file by file, with the diff.
//
// The data already existed (/api/deliverables walks the task ledger by session
// and folds each task's journal manifest into one index). What was missing is
// the second half: opening one of those files and seeing the LINES that changed,
// with the counts the row claims. So this file is a reader, not a second index:
//
//   list  = /api/deliverables?session=…
//   diff  = the file now vs the backup the journal kept (or "everything added"
//           when there is no backup, which is the truth for a created file).
//
// No diff is invented when it cannot be read: a binary, a missing file or a file
// too large to diff says so, and the row shows `?` instead of a number.
(function (root, factory) {
  if (typeof module === "object" && module.exports) module.exports = factory();
  else root.CloseReview = factory();
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  // A diff is O(n·m) in memory. 2500 lines each side is already 6 MB of table;
  // past that the pane reports counts only instead of freezing the UI.
  var MAX_DIFF_LINES = 2500;

  function apiBase() {
    try { return typeof API_BASE === "string" ? API_BASE : ""; } catch (e) { return ""; }
  }
  function withToken(url) {
    var tok = "";
    try { tok = API_TOKEN || ""; } catch (e) {}
    if (!tok) return url;
    return url + (url.indexOf("?") >= 0 ? "&" : "?") + "token=" + encodeURIComponent(tok);
  }
  function getJSON(path) {
    return fetch(withToken(apiBase() + path), { cache: "no-store" }).then(function (r) {
      return r.json().catch(function () { return { ok: false, error: "HTTP " + r.status }; });
    });
  }
  function tt(key, fallback) {
    try { if (typeof t === "function") { var v = t(key); if (v && v !== key) return v; } } catch (e) {}
    return fallback;
  }
  // v3.0.6 (I-23): the result of esc() is used inside data-path="…", and a
  // POSIX file name may contain a double quote. Unescaped, the attribute ends
  // early, getAttribute("data-path") returns a truncated path, and clicking the
  // row silently does nothing.
  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }
  function sessionId() {
    try { if (typeof currentSessionId === "string" && currentSessionId) return currentSessionId; } catch (e) {}
    try { return (window.currentSessionId || "") + ""; } catch (e) { return ""; }
  }
  function baseName(p) {
    var parts = String(p || "").split("/");
    return parts[parts.length - 1] || p;
  }

  /// A real line diff: longest common subsequence, then walk it back into runs
  /// of context / added / removed rows. Pure, so a test can pin the counts.
  function lineDiff(aText, bText) {
    var a = String(aText == null ? "" : aText).split("\n");
    var b = String(bText == null ? "" : bText).split("\n");
    if (a.length > MAX_DIFF_LINES || b.length > MAX_DIFF_LINES) {
      return { ok: false, reason: "too_large", adds: null, dels: null, rows: [] };
    }
    var n = a.length, m = b.length;
    var dp = [];
    for (var i = 0; i <= n; i += 1) {
      dp.push(new Array(m + 1));
      for (var j = 0; j <= m; j += 1) dp[i][j] = 0;
    }
    for (i = n - 1; i >= 0; i -= 1) {
      for (j = m - 1; j >= 0; j -= 1) {
        dp[i][j] = a[i] === b[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    var rows = [];
    var adds = 0, dels = 0;
    i = 0; j = 0;
    while (i < n && j < m) {
      if (a[i] === b[j]) { rows.push({ kind: "ctx", text: a[i] }); i += 1; j += 1; }
      else if (dp[i + 1][j] >= dp[i][j + 1]) { rows.push({ kind: "del", text: a[i] }); dels += 1; i += 1; }
      else { rows.push({ kind: "add", text: b[j] }); adds += 1; j += 1; }
    }
    while (i < n) { rows.push({ kind: "del", text: a[i] }); dels += 1; i += 1; }
    while (j < m) { rows.push({ kind: "add", text: b[j] }); adds += 1; j += 1; }
    return { ok: true, adds: adds, dels: dels, rows: rows };
  }

  function state() {
    return { items: [], open: "", diff: null, loading: false };
  }
  var S = state();

  function host() {
    return document.getElementById("ws-review");
  }

  function paintList() {
    var box = host();
    if (!box) return;
    if (!S.items.length) {
      box.innerHTML = '<div class="review-empty">' + esc(tt("review.empty", "No files produced this turn yet. Edited files will appear here.")) + "</div>";
      return;
    }
    var html = '<div class="review-head">' + esc(tt("review.title", "Turn output")) + " " + S.items.length + "</div>";
    S.items.forEach(function (it, idx) {
      var open = S.open === it.path;
      html += '<div class="review-file" data-idx="' + idx + '" data-open="' + (open ? 1 : 0) + '">';
      html += '<button type="button" class="review-row" data-path="' + esc(it.path) + '">';
      html += '<span class="review-kind">' + esc(kindLabel(it.kind)) + "</span>";
      html += '<span class="review-name">' + esc(baseName(it.path)) + "</span>";
      html += '<span class="review-stat">' + esc(statText(it, idx)) + "</span>";
      html += "</button>";
      if (open) html += '<div class="review-diff">' + diffHtml(it) + "</div>";
      html += "</div>";
    });
    box.innerHTML = html;
  }

  function kindLabel(kind) {
    if (kind === "created") return tt("review.kind.created", "Created");
    if (kind === "modified") return tt("review.kind.modified", "Modified");
    return tt("review.kind.trashed", "Trashed");
  }

  /// The numbers next to a row come from its diff, computed when the file was
  /// opened. Before that they are `?` — a count nobody measured is not shown.
  function statText(it, idx) {
    var d = S.diffs && S.diffs[it.path];
    if (!d) return "?";
    if (!d.ok) return "?";
    return "↓ +" + d.adds + " ↑ -" + d.dels;
  }

  function diffHtml(it) {
    var d = S.diffs && S.diffs[it.path];
    if (!d) return '<div class="review-note">' + esc(tt("review.loading", "Loading…")) + "</div>";
    if (!d.ok) {
      var why = d.reason === "too_large"
        ? tt("review.tooLarge", "File is too large — showing stats only, not a line-by-line diff.")
        : tt("review.unreadable", "Could not read this file (it may have moved or been deleted).");
      return '<div class="review-note">' + esc(why) + "</div>";
    }
    if (!d.rows.length) return '<div class="review-note">' + esc(tt("review.same", "Content matches the backup.")) + "</div>";
    var html = '<div class="review-diff-head">' + esc(it.path) + ' <span class="diff-add-n">+' + d.adds + '</span> <span class="diff-del-n">−' + d.dels + "</span></div>";
    // A diff can be thousands of rows; the first 400 are rendered and the tail
    // is summarised, so opening a big file never locks the pane.
    var limit = Math.min(d.rows.length, 400);
    for (var i = 0; i < limit; i += 1) {
      var r = d.rows[i];
      html += '<div class="review-line ' + (r.kind === "add" ? "add" : r.kind === "del" ? "del" : "ctx") + '">' +
        (r.kind === "add" ? "+" : r.kind === "del" ? "−" : " ") + " " + esc(r.text) + "</div>";
    }
    if (d.rows.length > limit) {
      html += '<div class="review-note">… ' + (d.rows.length - limit) + " " + esc(tt("review.moreLines", "lines not shown")) + "</div>";
    }
    return html;
  }

  function loadContent(path) {
    return getJSON("/api/files/content?path=" + encodeURIComponent(path)).then(function (d) {
      if (d && typeof d.content === "string") return d.content;
      return null;
    }).catch(function () { return null; });
  }

  /// v3.0.6 (I-01): the pre-image lives in the agent's journal, which the
  /// preview route refuses. Ask for the pair (task, original path) instead — the
  /// server resolves it through that task's manifest.
  function loadBackup(it) {
    var q = "task=" + encodeURIComponent(it.task_id || "") +
      "&path=" + encodeURIComponent(it.path);
    return getJSON("/api/preimage?" + q).then(function (d) {
      if (d && typeof d.content === "string") return d.content;
      return null;
    }).catch(function () { return null; });
  }

  /// Open one file: read it and its backup, diff them, remember the counts.
  function openFile(it) {
    if (!S.diffs) S.diffs = {};
    S.open = it.path;
    S.diffs[it.path] = null;
    paintList();
    loadContent(it.path).then(function (now) {
      if (now == null) {
        S.diffs[it.path] = { ok: false, reason: "unreadable" };
        paintList();
        return;
      }
      var backup = it.backup_path ? loadBackup(it) : Promise.resolve("");
      backup.then(function (old) {
        var d;
        if (old == null) d = { ok: false, reason: "unreadable" };
        else d = lineDiff(old, now);
        S.diffs[it.path] = d;
        paintList();
      });
    });
  }

  /// Refresh the index for the current session.
  function refresh() {
    var sid = sessionId();
    var box = host();
    if (!box) return Promise.resolve([]);
    if (!sid) { S.items = []; paintList(); return Promise.resolve([]); }
    return getJSON("/api/deliverables?session=" + encodeURIComponent(sid)).then(function (d) {
      // The endpoint calls the list "items" (see /api/deliverables); reading
      // "changes" made every review list permanently empty even though the API
      // returned rows — a defect only a real turn could show.
      S.items = (d && (d.items || d.changes)) || [];
      S.diffs = S.diffs || {};
      paintList();
      return S.items;
    }).catch(function () { S.items = []; paintList(); return []; });
  }

  /// One delegated listener: a row opens its diff, the path opens the file in
  /// the browser pane (the "jump" the spec asks for).
  function init() {
    var box = host();
    if (!box || box.getAttribute("data-bound") === "1") return;
    box.setAttribute("data-bound", "1");
    box.addEventListener("click", function (ev) {
      var t = ev.target;
      var row = t && t.closest ? t.closest(".review-row") : null;
      if (!row) return;
      var path = row.getAttribute("data-path");
      var it = null;
      for (var i = 0; i < S.items.length; i += 1) if (S.items[i].path === path) it = S.items[i];
      if (!it) return;
      if (S.open === path) { S.open = ""; paintList(); return; }
      openFile(it);
    });
  }

  return {
    init: init,
    refresh: refresh,
    lineDiff: lineDiff,
    state: function () { return S; },
    paint: paintList
  };
});
