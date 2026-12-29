// v5.0 — CloseActivity: turn activity blocks, live summary, auto-fold,
// persistent expansion, narration notes, unmapped frames, think streamer.
//
// One slice of the client program, loaded after app-tools.js. It owns the
// turn-head functions that used to live in app-tools.js (buildTurnHead,
// ensureTurnHead, updateTurnHead, updateActiveTurnHead, toggleTurn, plus the
// turnScopeOf/turnCardsOf helpers) and upgrades that head into the activity
// block header. The block body is the existing transcript DOM: the turn's
// .ref-think blocks, .tool-group-head/.tool-group-body groups and .tool-card
// rows. No parallel render tree, no card is ever deleted.
(function (root) {
  "use strict";

  // Auto-fold rule constants. The CLI keeps the same values.
  var LIMITS = { FAILURES: 2, LONG_CALLS: 8, LONG_THOUGHTS: 10, LONG_EDITS: 6, LONG_MS: 90000 };
  var LS_KEY = "close.trace-fold.v1";
  var LRU_MAX = 500;
  var ACTIVE_HEAD_CLASS = "activity-head";

  // ---- classifier (design §2.2) ------------------------------------------
  var EDIT_RE = /^(write_file|create_file|edit_file|multi_edit|apply_patch|smart_patch|smart_apply|delete_file|git_restore|document_create|document_convert|document_recalculate|generate_image)$/;
  var READ_RE = /^(read_file|read_multiple_files|read|smart_read|view_image|show_image|read_image|read_media|view_task|document_read|document_render|job_output|session_event_read|git_status|git_diff)$/;
  var RUN_RE = /^(run_shell|python_exec|cargo_exec|bash|shell|run_command|exec_command)$/;
  var SEARCH_RE = /^(grep|grep_files|smart_grep|search|glob|glob_files|find_files|list_dir|directory_tree|ls|find_symbol|find_references|web_search|fetch_page|web_fetch|session_search|session_event_search|session_trace|session_event_trace|list_session|list_workspace|job_list|memory_search|memory_list)$/;
  var AGENT_RE = /^(spawn_agent|fork_agent|close_dispatch|delegate_external_agent)$/;
  var THINK_RE = /^(think|thinking|reason|reasoning)$/;
  var CLASS_ORDER = ["edit", "read", "think", "run", "search", "agent", "other", "unknown"];

  function classify(name) {
    var n = String(name || "").toLowerCase();
    if (!n) return "other";
    if (THINK_RE.test(n)) return "think";
    if (EDIT_RE.test(n)) return "edit";
    if (READ_RE.test(n)) return "read";
    if (RUN_RE.test(n)) return "run";
    if (SEARCH_RE.test(n)) return "search";
    if (AGENT_RE.test(n)) return "agent";
    if (n.indexOf("mcp__") === 0) return "unknown";
    return "other";
  }

  // ---- shared text table ------------------------------------------------
  function langNow() {
    try {
      if (typeof currentLang === "string" && currentLang) return currentLang;
    } catch (e) { /* declared later in app-core */ }
    return "zh";
  }

  // Same fallback rule as tool_card.rowTable: maybe-undefined -> zh for the
  // Boa harnesses, a recognized non-zh locale without its own column -> en.
  function table() {
    var T = (typeof CloseToolText !== "undefined") ? CloseToolText : null;
    if (!T) return {};
    var lang = langNow();
    if (T[lang]) return T[lang];
    return lang === "zh" ? (T.zh || {}) : (T.en || T.zh || {});
  }

  function tpl(key, vars) {
    var dict = table();
    var s = dict && typeof dict[key] === "string" ? dict[key] : key;
    if (vars) {
      Object.keys(vars).forEach(function (k) {
        s = s.split("{" + k + "}").join(String(vars[k]));
      });
    }
    return s;
  }

  function ui(key, vars) {
    try { if (typeof t === "function") return t(key, vars); } catch (e) { /* fall through */ }
    return key;
  }

  // ---- small helpers -----------------------------------------------------
  function clip(s, max) {
    var text = String(s == null ? "" : s).replace(/\s+/g, " ").trim();
    if (text.length <= max) return text;
    return text.slice(0, Math.max(1, max - 1)) + "\u2026";
  }

  function baseName(p) {
    var s = String(p == null ? "" : p).replace(/\\/g, "/").replace(/\/+$/, "");
    var i = s.lastIndexOf("/");
    return i === -1 ? s : s.slice(i + 1);
  }

  function workspaceRoot() {
    try {
      if (typeof currentWorkspace === "string" && currentWorkspace) return currentWorkspace.replace(/\\/g, "/").replace(/\/+$/, "");
    } catch (e) { /* app-core may not define it in a slice harness */ }
    return "";
  }

  function normalizePath(p) {
    var s = String(p == null ? "" : p).replace(/\\/g, "/").trim();
    if (!s) return "";
    if (/^[a-zA-Z]:\//.test(s) || s.charAt(0) === "/") return s;
    var ws = workspaceRoot();
    return ws ? ws + "/" + s.replace(/^\.\//, "") : s;
  }

  function moduleOf(path) {
    var p = normalizePath(path);
    if (!p) return "";
    var ws = workspaceRoot();
    if (ws && p.indexOf(ws + "/") === 0) p = p.slice(ws.length + 1);
    else if (p.charAt(0) === "/" || /^[a-zA-Z]:\//.test(p)) return "(external)";
    var parts = p.split("/").filter(Boolean);
    if (parts.length <= 1) return "(root)";
    if (parts[0] === "crates" && parts.length > 2) return parts[0] + "/" + parts[1];
    return parts[0];
  }

  function argsOf(card) {
    var args = {};
    try { args = (typeof cardArgs === "function") ? cardArgs(card) : {}; } catch (e) { args = {}; }
    if (typeof args === "string") { try { args = JSON.parse(args); } catch (e2) { args = {}; } }
    return (args && typeof args === "object") ? args : {};
  }

  function pathOf(args) {
    if (!args || typeof args !== "object") return "";
    var keys = ["path", "file_path", "file", "target_file", "target", "filename", "notebook_path"];
    for (var i = 0; i < keys.length; i += 1) {
      if (args[keys[i]] != null && String(args[keys[i]]).trim()) return String(args[keys[i]]).trim();
    }
    if (Array.isArray(args.files) && args.files.length && typeof args.files[0] === "string") return args.files[0];
    if (Array.isArray(args.paths) && args.paths.length && typeof args.paths[0] === "string") return args.paths[0];
    if (Array.isArray(args.edits) && args.edits.length && args.edits[0] && args.edits[0].path) return String(args.edits[0].path);
    return "";
  }

  function allPathsOf(args) {
    var out = [];
    var first = pathOf(args);
    if (first) out.push(first);
    if (args && typeof args === "object") {
      ["files", "paths"].forEach(function (k) {
        if (Array.isArray(args[k])) args[k].forEach(function (v) {
          if (typeof v === "string" && v.trim()) out.push(v.trim());
        });
      });
      if (Array.isArray(args.edits)) args.edits.forEach(function (e) {
        if (e && e.path) out.push(String(e.path));
      });
      var blob = args.patch || args.diff || args.input;
      if (blob) {
        var re = /\*\*\*\s*(?:Update|Add|Delete)\s+File:\s*(.+)|\+\+\+\s+b\/(.+)|^##\s+(.+)$/gm;
        var m;
        while ((m = re.exec(String(blob))) !== null && out.length < 40) {
          var hit = String(m[1] || m[2] || m[3] || "").trim();
          if (hit && hit !== "/dev/null") out.push(hit);
        }
      }
    }
    var seen = {};
    return out.filter(function (p) {
      if (!p || seen[p]) return false;
      seen[p] = true;
      return true;
    });
  }

  function commandOf(args) {
    if (!args || typeof args !== "object") return "";
    var keys = ["command", "cmd", "script", "shell", "code", "input"];
    for (var i = 0; i < keys.length; i += 1) {
      if (args[keys[i]] != null && String(args[keys[i]]).trim()) return String(args[keys[i]]).trim();
    }
    if (Array.isArray(args.argv)) return args.argv.join(" ");
    return "";
  }

  function isErrorState(card) {
    if (!card || !card.dataset) return false;
    var st = String(card.dataset.toolState || card.dataset.status || "");
    if (!st || st === "running" || st === "preparing" || st === "ok" || st === "success" || st === "done" || st === "completed") return false;
    if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.isErrorStatus === "function") {
      try { return !!CloseToolCard.isErrorStatus(st); } catch (e) { /* fall through */ }
    }
    return /error|fail|denied|cancel|timeout|blocked/.test(st);
  }

  function isFinishedState(card) {
    if (!card || !card.dataset) return false;
    var st = String(card.dataset.toolState || card.dataset.status || "");
    return !!st && st !== "running" && st !== "preparing";
  }

  // ---- live table helpers ------------------------------------------------
  function liveTarget(evt, cls) {
    var name = String((evt && evt.name) || "tool");
    var args = (evt && evt.args && typeof evt.args === "object") ? evt.args : {};
    if (cls === "read" || cls === "edit") {
      var p = pathOf(args);
      return p ? baseName(p) : name;
    }
    if (cls === "run") return clip(commandOf(args) || name, 40);
    if (cls === "search") {
      var q = args.pattern || args.query || args.regex || pathOf(args) || name;
      return clip(String(q), 40);
    }
    if (cls === "agent") return clip(args.task || args.title || args.prompt || name, 30);
    var p2 = pathOf(args);
    return clip(p2 ? baseName(p2) : name, 40);
  }

  function livePart(live) {
    if (!live) return "";
    if (live.kind === "approval") return tpl("act.live.approval", { name: clip(live.target || live.name || "tool", 40) });
    if (live.kind === "retry") return tpl("act.live.retry", { n: live.n || 1 });
    if (live.kind === "think") return tpl("act.live.think");
    if (live.kind === "answer") return tpl("act.live.answer");
    if (live.kind === "stalled") return tpl("act.live.stalled");
    if (live.kind === "tool") {
      var key = "act.live.tool";
      if (live.cls === "read") key = "act.live.read";
      else if (live.cls === "edit") key = "act.live.edit";
      else if (live.cls === "run") key = "act.live.run";
      else if (live.cls === "search") key = "act.live.search";
      else if (live.cls === "agent") key = "act.live.agent";
      var vars = {};
      if (key === "act.live.run") vars.cmd = clip(live.target || live.name || "", 40);
      else if (key === "act.live.search") vars.pattern = clip(live.target || live.name || "", 40);
      else if (key === "act.live.agent") vars.task = clip(live.target || live.name || "", 30);
      else vars.name = clip(live.target || live.name || "tool", 40);
      return tpl(key, vars);
    }
    return "";
  }

  // ---- DOM helpers -------------------------------------------------------
  function isUserNode(n) {
    return !!(n && n.classList && n.classList.contains("msg") && n.classList.contains("user"));
  }

  function topTurnRow(node) {
    if (!node) return null;
    if (isUserNode(node)) return node;
    var cur = node;
    var list = (typeof messageListEl !== "undefined") ? messageListEl : null;
    while (cur && cur.parentElement) {
      var p = cur.parentElement;
      if (p === list) break;
      // Stop at the transcript container: its children are top-level rows and
      // include the user messages that open turns.
      var hasUser = false;
      if (p.children) {
        for (var i = 0; i < p.children.length; i += 1) {
          if (isUserNode(p.children[i])) { hasUser = true; break; }
        }
      }
      if (hasUser) break;
      cur = p;
    }
    return cur;
  }

  function turnScopeOf(node) {
    var cur = topTurnRow(node);
    if (isUserNode(cur)) return cur;
    while (cur && cur.previousElementSibling) {
      cur = cur.previousElementSibling;
      if (isUserNode(cur)) return cur;
    }
    return null;
  }

  function turnNodes(scope) {
    var out = [];
    if (!scope) return out;
    var cur = scope.nextElementSibling;
    while (cur) {
      if (isUserNode(cur)) break;
      out.push(cur);
      cur = cur.nextElementSibling;
    }
    return out;
  }

  function turnCardsOf(scopeOrHead) {
    var out = [];
    var scope = null;
    if (isUserNode(scopeOrHead)) scope = scopeOrHead;
    else if (scopeOrHead && scopeOrHead.classList && scopeOrHead.classList.contains("turn-head")) scope = turnScopeOf(scopeOrHead);
    else if (scopeOrHead && scopeOrHead.classList && scopeOrHead.classList.contains("msg") && scopeOrHead.classList.contains("assistant")) scope = turnScopeOf(scopeOrHead);
    var nodes = scope ? turnNodes(scope) : [];
    nodes.forEach(function (n) {
      if (n.classList && n.classList.contains("tool-card")) out.push(n);
      else if (n.classList && n.classList.contains("tool-group-body")) {
        Array.prototype.push.apply(out, n.querySelectorAll(".tool-card"));
      }
    });
    return out;
  }

  function turnThinksOf(scope) {
    var out = [];
    turnNodes(scope).forEach(function (n) {
      if (!n.querySelectorAll) return;
      Array.prototype.push.apply(out, n.querySelectorAll(".ref-think"));
    });
    return out;
  }

  function scanTurn(scope, block) {
    var stats = {
      calls: 0, counts: { edit: 0, read: 0, think: 0, run: 0, search: 0, agent: 0, other: 0, unknown: 0, failed: 0 },
      files: { edited: {}, read: {} }, modules: {}, partial: false, hasBody: false,
      editedCount: 0, total: 0
    };
    if (!scope) return stats;
    var cards = turnCardsOf(scope);
    var thinks = turnThinksOf(scope);
    stats.calls = cards.length;
    stats.hasBody = cards.length > 0 || thinks.length > 0;
    stats.counts.think += thinks.length;
    cards.forEach(function (card) {
      var ds = card.dataset || {};
      var name = String(ds.tool || "");
      var cls = classify(name);
      if (String(ds.toolArgsComplete || "") === "0") stats.partial = true;
      var args = argsOf(card);
      if (!args || (typeof args === "object" && !Object.keys(args).length)) {
        if (ds.toolState === "running" && /noparams/.test(String(ds.toolHead || ""))) stats.partial = true;
      }
      var err = isErrorState(card);
      if (err) { stats.counts.failed += 1; return; }
      if (!isFinishedState(card)) return;
      var partialArgs = String(ds.toolArgsComplete || "") === "0";
      if (cls === "edit") {
        var paths = allPathsOf(args);
        if (!paths.length && !partialArgs && /^(edit_file|write_file|create_file|multi_edit|apply_patch|smart_patch|smart_apply|delete_file)$/.test(name.toLowerCase())) {
          paths = [name];
        }
        if (partialArgs && !paths.length) return;
        paths.forEach(function (p) {
          var key = normalizePath(p);
          if (!key) return;
          if (!stats.files.edited[key]) { stats.files.edited[key] = { add: 0, del: 0, ok: true }; stats.counts.edit += 1; }
          var mod = moduleOf(key);
          if (mod) { stats.modules[mod] = stats.modules[mod] || { edit: 0, read: 0 }; stats.modules[mod].edit += 1; }
        });
      } else if (cls === "read") {
        var rp = pathOf(args) || name;
        var rk = normalizePath(rp);
        if (rk && !stats.files.read[rk]) {
          stats.files.read[rk] = true; stats.counts.read += 1;
          var rm = moduleOf(rk);
          if (rm) { stats.modules[rm] = stats.modules[rm] || { edit: 0, read: 0 }; stats.modules[rm].read += 1; }
        }
      } else if (cls === "think") {
        stats.counts.think += 1;
      } else if (Object.prototype.hasOwnProperty.call(stats.counts, cls)) {
        stats.counts[cls] += 1;
      } else {
        stats.counts.other += 1;
      }
    });
    if (block && block.extraFailed) stats.counts.failed += block.extraFailed;
    stats.editedCount = stats.counts.edit;
    stats.total = stats.calls;
    return stats;
  }

  // ---- persistence -------------------------------------------------------
  function ls() {
    try { if (typeof localStorage !== "undefined" && localStorage) return localStorage; } catch (e) {}
    try { if (typeof window !== "undefined" && window.localStorage) return window.localStorage; } catch (e2) {}
    return null;
  }

  function readOpen() {
    var store = ls();
    if (!store) return {};
    try {
      var raw = store.getItem(LS_KEY);
      if (!raw) return {};
      var parsed = JSON.parse(raw);
      if (!parsed || parsed.version !== 1 || !parsed.open || typeof parsed.open !== "object") return {};
      return parsed.open;
    } catch (e) { return {}; }
  }

  function writeOpen(open) {
    var store = ls();
    if (!store) return;
    var keys = Object.keys(open || {});
    if (keys.length > LRU_MAX) {
      keys.sort(function (a, b) { return (Number(open[a] && open[a].at) || 0) - (Number(open[b] && open[b].at) || 0); });
      keys.slice(0, keys.length - LRU_MAX).forEach(function (k) { delete open[k]; });
    }
    try { store.setItem(LS_KEY, JSON.stringify({ version: 1, open: open })); } catch (e) { /* best-effort */ }
  }

  function setStoredOpen(key, open) {
    if (!key) return;
    var map = readOpen();
    if (open) map[key] = { at: Date.now() };
    else delete map[key];
    writeOpen(map);
  }

  function storedOpen(key) {
    if (!key) return false;
    return Object.prototype.hasOwnProperty.call(readOpen(), key);
  }

  function sessionId() {
    try { return (typeof currentSessionId !== "undefined" && currentSessionId) ? String(currentSessionId) : ""; } catch (e) { return ""; }
  }

  // ---- activity state ----------------------------------------------------
  var seq = 0;
  var unmappedSeen = {};
  var narrationSeen = {};

  function blockOf(userEl) {
    return userEl && userEl._activityBlock ? userEl._activityBlock : null;
  }

  function stateOf(block) {
    if (!block.state) {
      block.state = {
        openCalls: {}, openOrder: [], approval: null,
        retry: null, thinkAt: 0, answerAt: 0, stalled: false,
        extraFailed: 0
      };
    }
    return block.state;
  }

  function ensureBlock(scope, taskId) {
    if (!scope) return null;
    var block = blockOf(scope);
    if (block) {
      if (taskId && !block.taskId) {
        block.taskId = String(taskId);
        block.key = "live:" + block.taskId;
        var h = headOf(scope);
        if (h && h.dataset) h.dataset.activityKey = block.key;
      }
      return block;
    }
    var key = scope.dataset && scope.dataset.turnKey ? String(scope.dataset.turnKey) : "";
    if (!key && taskId) key = "live:" + String(taskId);
    if (!key) key = "live:" + (sessionId() || "s") + ":" + (++seq);
    block = {
      key: key,
      sessionId: sessionId(),
      taskId: taskId ? String(taskId) : "",
      startedAt: Date.now(),
      endedAt: 0,
      status: "running",
      counts: { edit: 0, read: 0, think: 0, run: 0, search: 0, agent: 0, other: 0, unknown: 0, failed: 0, partial: false },
      fold: { folded: false, source: "default", reason: null, latched: false },
      userChoice: "",
      replay: !!(scope.dataset && scope.dataset.turnKey),
      state: null,
      head: null,
      scope: scope,
      timer: 0
    };
    stateOf(block);
    scope._activityBlock = block;
    return block;
  }

  function headOf(scope) {
    if (!scope) return null;
    var next = scope.nextElementSibling;
    if (next && next.classList && next.classList.contains("turn-head")) return next;
    return null;
  }

  // ---- summary rendering -------------------------------------------------
  function appendNum(label, template, n) {
    var s = String(template);
    var at = s.indexOf("{n}");
    if (at === -1) { label.appendChild(document.createTextNode(s)); return; }
    if (at > 0) label.appendChild(document.createTextNode(s.slice(0, at)));
    var num = document.createElement("span");
    num.className = "tgh-num";
    num.textContent = String(n);
    label.appendChild(num);
    if (at + 3 < s.length) label.appendChild(document.createTextNode(s.slice(at + 3)));
  }

  function paintSummary(head, block, stats, live) {
    var label = head.querySelector(".turn-head-label");
    if (!label) return;
    label.textContent = "";
    var sep = tpl("act.sep");
    var parts = [];
    var failed = stats.counts.failed || 0;
    if (failed > 0) {
      var badge = document.createElement("span");
      badge.className = "act-badge act-badge-err";
      badge.textContent = tpl(failed === 1 ? "act.badge.failed.one" : "act.badge.failed", { n: failed });
      parts.push(badge);
    }
    var more = 0;
    CLASS_ORDER.forEach(function (cls) {
      var n = stats.counts[cls] || 0;
      if (!n) return;
      var span = document.createElement("span");
      span.className = "act-part act-part-" + cls;
      span.setAttribute("data-act-class", cls);
      appendNum(span, tpl("act.sum." + cls + (n === 1 ? ".one" : ""), { n: n }), n);
      parts.push(span);
    });
    if (stats.partial) {
      var partial = document.createElement("span");
      partial.className = "act-part act-partial";
      partial.textContent = tpl("act.partial");
      parts.push(partial);
    }
    if (parts.length > 4) {
      more = parts.length - 4;
      parts = parts.slice(0, 4);
    }
    parts.forEach(function (el, i) {
      if (i > 0) {
        var s = document.createElement("span");
        s.className = "act-sep";
        s.textContent = sep;
        label.appendChild(s);
      }
      label.appendChild(el);
    });
    if (more > 0) {
      if (parts.length) {
        var s2 = document.createElement("span");
        s2.className = "act-sep";
        s2.textContent = sep;
        label.appendChild(s2);
      }
      var m = document.createElement("span");
      m.className = "act-part act-more";
      m.textContent = tpl("act.more", { n: more });
      label.appendChild(m);
    }
    if (live) {
      var liveText = livePart(live);
      if (liveText) {
        if (label.children && label.children.length) {
          var s3 = document.createElement("span");
          s3.className = "act-sep";
          s3.textContent = sep;
          label.appendChild(s3);
        }
        var liveEl = document.createElement("span");
        liveEl.className = "act-part act-live";
        liveEl.setAttribute("data-live-kind", live.kind || "tool");
        liveEl.textContent = liveText;
        label.appendChild(liveEl);
      }
    }
    if (!label.children || !label.children.length) label.textContent = "";
  }

  // Design §2.4: the live fragment is chosen from event state only, never
  // from model prose.
  function computeLive(block, now) {
    // A finished turn has no live part: a recent answerAt/thinkAt must not
    // keep "Writing the reply" in a completed or failed block header.
    if (block.status && block.status !== "running") return null;
    var st = stateOf(block);
    if (st.approval && st.approval.name) return { kind: "approval", target: st.approval.name, at: st.approval.at };
    var lastId = null;
    for (var i = st.openOrder.length - 1; i >= 0; i -= 1) {
      var id = st.openOrder[i];
      if (id != null && st.openCalls[id]) {
        if (!lastId || (st.openCalls[id].at || 0) >= (st.openCalls[lastId].at || 0)) lastId = id;
      }
    }
    if (lastId != null) {
      var c = st.openCalls[lastId];
      return { kind: "tool", cls: c.cls, target: c.target, name: c.name, at: c.at };
    }
    if (st.retry && now - st.retry.at <= 2000) return { kind: "retry", n: st.retry.n, at: st.retry.at };
    if (st.thinkAt && now - st.thinkAt <= 1500) return { kind: "think", at: st.thinkAt };
    if (st.answerAt && now - st.answerAt <= 1500) return { kind: "answer", at: st.answerAt };
    if (st.stalled) return { kind: "stalled", at: now };
    return null;
  }

  function refreshHead(head) {
    if (!head) return;
    var scope = turnScopeOf(head);
    var block = blockOf(scope);
    if (!scope) return;
    if (!block) block = ensureBlock(scope, "");
    if (!block) return;
    block.head = head;
    block.scope = scope;
    var stats = scanTurn(scope, block);
    var live = computeLive(block, Date.now());
    var now = Date.now();
    if (!block.startedAt) block.startedAt = now;
    block.counts = stats.counts;
    block.counts.partial = stats.partial;
    block.stats = stats;
    block.live = live;
    if (head.dataset) {
      head.dataset.activityKey = block.key;
      head.dataset.state = block.status || "running";
      head.dataset.liveKind = live ? (live.kind === "tool" ? (live.cls || "tool") : live.kind) : "";
      head.dataset.foldReason = block.fold.reason || "";
    }
    if (typeof head.setAttribute === "function") {
      head.setAttribute("role", "group");
      head.setAttribute("aria-label", ui("activity.blockAria"));
    }
    paintSummary(head, block, stats, live);
    if (!block.replay) evaluateAutoFold(block, head, stats, now);
  }

  // ---- fold application --------------------------------------------------
  function thinkCollapse(el) {
    if (!el || !el.dataset) return;
    if (el.dataset.collapsed === "1") return;
    var start = Number(el.dataset.start || 0) || 0;
    var secs = start ? Math.max(0, Math.round((Date.now() - start) / 1000)) : 0;
    var label = secs > 0 && typeof t === "function" ? t("thought", { s: secs }) : ui("thought.saved");
    el.dataset.collapsed = "1";
    el.dataset.expanded = "0";
    el.dataset.full = el._fullText || el.dataset.full || "";
    el.dataset.label = label;
    el.title = secs > 0 ? ui("thought.expand") + " · " + secs + "s" : ui("thought.expand");
    if (el.classList) { el.classList.add("collapsed"); el.classList.remove("expanded", "collapsing"); }
    el.textContent = label;
    el.style.height = "";
    el.style.overflow = "";
  }

  function thinkExpand(el) {
    if (!el || !el.dataset) return;
    var full = "";
    try { full = (typeof thinkFullText === "function" ? thinkFullText(el) : "") || el.dataset.full || ""; } catch (e) { full = el.dataset.full || ""; }
    el.dataset.collapsed = "0";
    el.dataset.expanded = "1";
    if (el._fullText == null) el._fullText = full;
    el.dataset.full = full;
    if (el.classList) { el.classList.remove("collapsed"); el.classList.add("expanded"); }
    if (typeof renderThinkMarkdown === "function") {
      try { renderThinkMarkdown(el, full); } catch (e2) { el.textContent = full; }
    } else {
      el.textContent = full;
    }
    if (typeof streamTyperSyncDisplayed === "function") {
      try { streamTyperSyncDisplayed(el); } catch (e3) { /* optional */ }
    }
  }

  function applyFold(head, collapsed, opts) {
    opts = opts || {};
    var scope = turnScopeOf(head);
    var block = blockOf(scope);
    var nodes = scope ? turnNodes(scope) : [];
    nodes.forEach(function (node) {
      if (!node.classList) return;
      if (node.classList.contains("tool-card")) {
        // A single loose card (no group yet) is hidden via a class, never
        // removed, so expanding restores the exact same element.
        node.classList.toggle("act-folded", !!collapsed);
      }
      if (node.classList.contains("tool-group-body")) {
        var gh = node.previousElementSibling;
        if (gh && gh.classList && gh.classList.contains("tool-group-head") && typeof setGroupCollapsed === "function") {
          setGroupCollapsed(gh, node, !!collapsed);
        }
      }
      var thinks = node.querySelectorAll ? node.querySelectorAll(".ref-think") : [];
      for (var i = 0; i < thinks.length; i += 1) {
        if (collapsed) thinkCollapse(thinks[i]);
        else thinkExpand(thinks[i]);
      }
      if (collapsed && node.querySelectorAll) {
        var openDetails = node.querySelectorAll(".tool-detail.open");
        for (var j = 0; j < openDetails.length; j += 1) {
          openDetails[j].classList.remove("open");
          var card = openDetails[j].parentElement;
          var tg = card && card.querySelector ? card.querySelector(".tool-toggle") : null;
          if (tg) tg.classList.remove("open");
        }
      }
    });
    var btn = head.querySelector ? head.querySelector(".turn-head-toggle") : null;
    if (head.classList) head.classList.toggle("collapsed", !!collapsed);
    if (btn) {
      btn.classList.toggle("collapsed", !!collapsed);
      if (btn.setAttribute) btn.setAttribute("aria-expanded", collapsed ? "false" : "true");
    }
    if (head.dataset) head.dataset.fold = collapsed ? "collapsed" : "expanded";
    if (head.dataset && opts.reason) head.dataset.foldReason = opts.reason;
    if (block) {
      block.fold.folded = !!collapsed;
      if (opts.source) block.fold.source = opts.source;
      if (opts.reason) block.fold.reason = opts.reason;
      if (opts.user) {
        block.userChoice = collapsed ? "closed" : "open";
        block.fold.source = "user";
        if (head.dataset) head.dataset.userChoice = block.userChoice;
        setStoredOpen(block.key, !collapsed);
      }
    }
    if (head) refreshHead(head);
  }

  function evaluateAutoFold(block, head, stats, now) {
    if (!block || !head) return;
    if (block.userChoice) return;
    if (block.fold.latched) return;
    var st = stateOf(block);
    var status = String(block.status || "running");
    var reason = null;
    if (block.terminalReason && /^(failed|blocked|cancelled|error)$/.test(block.terminalReason)) reason = block.terminalReason;
    else if (status === "failed" || status === "error") reason = "failed";
    else if (status === "blocked") reason = "blocked";
    else if (status === "cancelled") reason = "cancelled";
    else if (st.anomaly) reason = "stuck";
    else if ((stats.counts.failed || 0) >= LIMITS.FAILURES) reason = "failures";
    else if ((stats.calls || 0) >= LIMITS.LONG_CALLS) reason = "long-calls";
    else if ((stats.counts.think || 0) >= LIMITS.LONG_THOUGHTS) reason = "long-think";
    else if ((stats.counts.edit || 0) >= LIMITS.LONG_EDITS) reason = "long-edits";
    else if (block.status === "running" && block.startedAt && now - block.startedAt >= LIMITS.LONG_MS) reason = "long-time";
    if (!reason) return;
    block.fold.latched = true;
    applyFold(head, true, { source: "auto", reason: reason });
  }

  function toggleHead(head, opts) {
    if (!head) return;
    var collapsed = !(head.classList && head.classList.contains("collapsed"));
    applyFold(head, collapsed, { source: "user", user: true });
    return collapsed;
  }

  // ---- turn head construction (migrated from app-tools.js) --------------
  function buildTurnHead() {
    var head = document.createElement("div");
    head.className = "turn-head";
    var btn = document.createElement("button");
    btn.type = "button";
    btn.className = "turn-head-toggle";
    btn.setAttribute("aria-expanded", "true");
    btn.innerHTML = '<svg class="ic chev"><use href="#i-chevron-down"/></svg>';
    var label = document.createElement("span");
    label.className = "turn-head-label";
    btn.appendChild(label);
    btn.addEventListener("click", function () { toggleHead(head, { user: true }); });
    head.appendChild(btn);
    var rate = document.createElement("span");
    rate.className = "turn-head-rate";
    head.appendChild(rate);
    head._label = label;
    head._rate = rate;
    return head;
  }

  function ensureHeadFor(node) {
    var scope = isUserNode(node) ? node : turnScopeOf(node);
    if (!scope || !scope.parentElement) return null;
    var block = ensureBlock(scope, "");
    if (!block) return null;
    var head = headOf(scope);
    if (!head) {
      head = buildTurnHead();
      scope.insertAdjacentElement("afterend", head);
    }
    if (head.classList) head.classList.add(ACTIVE_HEAD_CLASS);
    block.head = head;
    if (block.replay && !block.foldApplied) {
      block.foldApplied = true;
      var open = storedOpen(block.key);
      if (open) {
        block.userChoice = "open";
        block.fold.source = "user";
        applyFold(head, false, { source: "user" });
      } else {
        applyFold(head, true, { source: "default" });
      }
    }
    refreshHead(head);
    return head;
  }

  function ensureTurnHead(card) {
    if (!card) return null;
    return ensureHeadFor(card);
  }

  function ensureTurnHeadFor(scope) {
    if (!scope) return null;
    return ensureHeadFor(scope);
  }

  function updateTurnHead(head) {
    if (!head) return;
    if (head._label && !head.classList.contains(ACTIVE_HEAD_CLASS)) {
      // legacy receipt head: fall back to the original duration text
      var cards = turnCardsOf(head);
      var start = 0, end = 0, running = false;
      for (var i = 0; i < cards.length; i += 1) {
        var s = Number(cards[i].dataset.startedAt || 0);
        if (!s) continue;
        if (!start || s < start) start = s;
        var e = Number(cards[i].dataset.endedAt || 0);
        if (e) { if (e > end) end = e; } else running = true;
      }
      if (start && typeof CloseToolCard !== "undefined" && CloseToolCard.turnReceiptText) {
        var text = CloseToolCard.turnReceiptText(((running || !end) ? Date.now() : end) - start);
        if (text) head._label.textContent = text;
      }
      return;
    }
    refreshHead(head);
  }

  function updateActiveTurnHead() {
    var list = (typeof messageListEl !== "undefined") ? messageListEl : null;
    if (!list) return;
    var heads = list.querySelectorAll(".turn-head");
    if (heads.length) refreshHead(heads[heads.length - 1]);
  }

  function toggleTurn(head) {
    toggleHead(head, { user: true });
  }

  // ---- events ------------------------------------------------------------
  function activeScope(list) {
    if (!list || !list.children) return null;
    var kids = list.children;
    for (var i = kids.length - 1; i >= 0; i -= 1) {
      if (isUserNode(kids[i])) return kids[i];
    }
    return null;
  }

  function ensureActiveBlock(taskId) {
    var list = (typeof messageListEl !== "undefined") ? messageListEl : null;
    var scope = activeScope(list);
    if (!scope) return null;
    var block = ensureBlock(scope, taskId || "");
    if (taskId && block && !block.taskId) {
      block.taskId = String(taskId);
      block.key = "live:" + block.taskId;
    }
    if (block && !block.head) ensureHeadFor(scope);
    return block;
  }

  function ensureHeadForEvent(block) {
    if (!block || block.head || !block.scope) return;
    ensureHeadFor(block.scope);
  }

  function refreshBlock(block) {
    if (!block) return;
    if (!block.head) ensureHeadForEvent(block);
    if (block.head) refreshHead(block.head);
  }

  function startBlockTimer(block) {
    if (!block || block.timer) return;
    if (typeof setInterval !== "function") return;
    block.timer = setInterval(function () {
      if (!block.head) return;
      if (block.status !== "running") { clearInterval(block.timer); block.timer = 0; return; }
      refreshHead(block.head);
    }, 1000);
  }

  function stopBlockTimer(block) {
    if (block && block.timer) { clearInterval(block.timer); block.timer = 0; }
  }

  function onEvent(event) {
    if (!event || typeof event !== "object") return;
    var type = String(event.type || "");
    if (!type) return;
    if (type === "narration") {
      // Narration carries no session_id: attribute through taskSessionFor when
      // known so another conversation's narration never paints here.
      var nOwner = "";
      if (event.task_id && typeof taskSessionFor === "function") {
        try { nOwner = taskSessionFor(event) || ""; } catch (eOwn) { nOwner = ""; }
      }
      try {
        if (nOwner && typeof currentSessionId !== "undefined" && currentSessionId && nOwner !== currentSessionId) return;
      } catch (eCur) { /* unset session: paint in the current view */ }
      renderNarration(event);
      return;
    }
    var block = null;
    if (type === "status_changed") {
      var status = String(event.status || "");
      if (status === "running") {
        block = ensureActiveBlock(event.task_id || "");
        if (block) {
          block.status = "running";
          if (!block.startedAt) block.startedAt = Date.now();
          startBlockTimer(block);
          refreshBlock(block);
        }
      } else {
        block = ensureActiveBlock(event.task_id || "");
        if (block) {
          block.status = status || "completed";
          if (status && status !== "completed") block.terminalReason = status;
          if (status === "completed" || status === "failed" || status === "cancelled" || status === "error") block.endedAt = Date.now();
          stopBlockTimer(block);
          stateOf(block).openCalls = {};
          stateOf(block).openOrder = [];
          refreshBlock(block);
        }
      }
      return;
    }
    if (type === "tool_call_started") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      var st = stateOf(block);
      var cid = event.tool_call_id != null ? String(event.tool_call_id) : (event.call_id != null ? String(event.call_id) : "");
      var cls = classify(event.name || "");
      if (cid && !st.openCalls[cid]) st.openOrder.push(cid);
      if (cid) st.openCalls[cid] = { name: String(event.name || "tool"), cls: cls, target: liveTarget(event, cls), at: Date.now() };
      if (st.openOrder.length > 256) st.openOrder = st.openOrder.slice(-128);
      startBlockTimer(block);
      refreshBlock(block);
      return;
    }
    if (type === "tool_call_finished") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      var st2 = stateOf(block);
      var cid2 = event.tool_call_id != null ? String(event.tool_call_id) : (event.call_id != null ? String(event.call_id) : "");
      if (cid2) { delete st2.openCalls[cid2]; st2.openOrder = st2.openOrder.filter(function (x) { return x !== cid2; }); }
      // The tool card is updated by handleToolFinished AFTER onEvent; refresh
      // once on the current state and once after the DOM catches up so the
      // summary/failure rules read the finished card.
      refreshBlock(block);
      setTimeout(function () { refreshBlock(block); }, 0);
      return;
    }
    if (type === "tool_call_preparing" || type === "tool_call_progress") {
      block = ensureActiveBlock(event.task_id || "");
      refreshBlock(block);
      return;
    }
    if (type === "approval_requested") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      stateOf(block).approval = { name: String(event.tool || event.name || "tool"), at: Date.now() };
      refreshBlock(block);
      return;
    }
    if (type === "reflection") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      stateOf(block).thinkAt = Date.now();
      startBlockTimer(block);
      refreshBlock(block);
      return;
    }
    if (type === "assistant_delta") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      stateOf(block).answerAt = Date.now();
      refreshBlock(block);
      return;
    }
    if (type === "assistant_done") {
      block = ensureActiveBlock(event.task_id || "");
      if (block) {
        var st3 = stateOf(block);
        st3.openCalls = {};
        st3.openOrder = [];
        st3.approval = null;
        stopBlockTimer(block);
        refreshBlock(block);
      }
      return;
    }
    if (type === "model_retry_attempt") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      var st4 = stateOf(block);
      st4.retry = { n: Number(event.attempt || event.n || 1) || 1, at: Date.now() };
      st4.anomaly = true;
      refreshBlock(block);
      return;
    }
    if (type === "stuck" || type === "process_hanging") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      stateOf(block).stalled = true;
      stateOf(block).anomaly = true;
      refreshBlock(block);
      return;
    }
    if (type === "process_resolved") {
      block = ensureActiveBlock(event.task_id || "");
      if (block) { stateOf(block).stalled = false; refreshBlock(block); }
      return;
    }
    if (type === "blocked") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      stateOf(block).extraFailed += 1;
      block.terminalReason = "blocked";
      block.status = "blocked";
      refreshBlock(block);
      return;
    }
    if (type === "error") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      block.status = "failed";
      block.terminalReason = "error";
      stopBlockTimer(block);
      refreshBlock(block);
      return;
    }
    if (type === "cancelled") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      block.status = "cancelled";
      block.terminalReason = "cancelled";
      stopBlockTimer(block);
      refreshBlock(block);
      return;
    }
    if (type === "turn_outcome") {
      block = ensureActiveBlock(event.task_id || "");
      if (!block) return;
      var term = String(event.terminal || event.outcome || event.status || "");
      if (term) {
        block.status = term;
        if (/^(failed|blocked|cancelled|error)$/.test(term)) block.terminalReason = term;
      }
      stopBlockTimer(block);
      refreshBlock(block);
      return;
    }
    if (type === "turn_started") {
      block = ensureActiveBlock(event.task_id || "");
      if (block) { startBlockTimer(block); refreshBlock(block); }
      return;
    }
    if (type === "tool_file_changes" || type === "audit_summary" || type === "steer_queued") {
      block = ensureActiveBlock(event.task_id || "");
      refreshBlock(block);
      return;
    }
  }

  function onThinkCreated(el) {
    var block = ensureActiveBlock("");
    if (!block) return;
    if (stateOf(block).thinkAt === 0) stateOf(block).thinkAt = Date.now();
    stateOf(block).thinkAt = Date.now();
    startBlockTimer(block);
    refreshBlock(block);
  }

  function onThinkDelta() {
    var block = ensureActiveBlock("");
    if (!block) return;
    stateOf(block).thinkAt = Date.now();
    refreshBlock(block);
  }

  // ---- replay ------------------------------------------------------------
  function attachReplayTurn(userEl, head, durationText) {
    if (!userEl) return null;
    if (head && head.classList) head.classList.add(ACTIVE_HEAD_CLASS);
    var block = ensureBlock(userEl, "");
    if (!block) return null;
    block.replay = true;
    if (block.head !== head) block.head = head;
    if (head && head._label && durationText && !scanTurn(userEl, block).hasBody) head._label.textContent = durationText;
    var scopeOpen = storedOpen(block.key);
    if (scopeOpen) {
      block.userChoice = "open";
      block.fold.source = "user";
      block.fold.latched = true;
    }
    if (!block.foldApplied) {
      block.foldApplied = true;
      if (head) applyFold(head, !scopeOpen, { source: scopeOpen ? "user" : "default" });
    }
    refreshHead(head);
    return block;
  }

  function resetForHistory() {
    narrationSeen = {};
  }

  function reconcileLiveKey(explicitTaskId) {
    var list = (typeof messageListEl !== "undefined") ? messageListEl : null;
    if (!list) return;
    var map = readOpen();
    var keys = Object.keys(map);
    var liveKeys = keys.filter(function (k) { return k.indexOf("live:") === 0; });
    if (!liveKeys.length) return;
    var lastUser = activeScope(list);
    var stable = lastUser && lastUser.dataset && lastUser.dataset.turnKey ? String(lastUser.dataset.turnKey) : "";
    var changed = false;
    liveKeys.forEach(function (k) {
      if (explicitTaskId && k !== "live:" + explicitTaskId && stable) {
        // still move every live key of this render to the last stable turn if
        // it has no better home; only one live turn can be open on screen.
      }
      if (stable) {
        map[stable] = map[k];
        delete map[k];
        changed = true;
      } else {
        delete map[k];
        changed = true;
      }
    });
    if (changed) writeOpen(map);
  }

  // ---- narration ---------------------------------------------------------
  function renderNarration(payload, container) {
    if (!payload) return null;
    if (payload.task_id && typeof taskSessionFor === "function") {
      var nOwner = "";
      try { nOwner = taskSessionFor(payload) || ""; } catch (eOwn) { nOwner = ""; }
      try {
        if (nOwner && typeof currentSessionId !== "undefined" && currentSessionId && nOwner !== currentSessionId) return null;
      } catch (eCur) { /* unset session: render in the current view */ }
    }
    var text = clip(payload.text == null ? "" : payload.text, 160);
    if (!text) return null;
    var callId = payload.call_id != null ? String(payload.call_id) : "";
    var host = container || ((typeof messageListEl !== "undefined") ? messageListEl : null);
    if (!host) return null;
    var key = callId ? ("c:" + callId) : ("t:" + text);
    if (narrationSeen[key]) return null;
    var existing = host.querySelector ? host.querySelector('.narration-note[data-call-id="' + callId.replace(/"/g, '\\"') + '"]') : null;
    if (callId && existing) { narrationSeen[key] = true; return existing; }
    narrationSeen[key] = true;
    var keys = Object.keys(narrationSeen);
    if (keys.length > 1024) keys.slice(0, 512).forEach(function (k) { delete narrationSeen[k]; });
    var note = document.createElement("div");
    note.className = "narration-note";
    note.setAttribute("data-author", "model");
    if (callId) note.setAttribute("data-call-id", callId);
    note.title = ui("activity.narration.title");
    var label = document.createElement("span");
    label.className = "narration-label";
    label.textContent = ui("activity.narration.label");
    var body = document.createElement("span");
    body.className = "narration-text";
    body.textContent = text;
    note.appendChild(label);
    note.appendChild(body);
    var card = null;
    if (callId && host.querySelector) {
      card = host.querySelector('.tool-card[data-call-id="' + callId.replace(/"/g, '\\"') + '"], .tool-card[data-call="' + callId.replace(/"/g, '\\"') + '"]');
    }
    if (card && card.parentElement) {
      var gb = card.parentElement;
      if (gb.classList && gb.classList.contains("tool-group-body")) {
        gb.insertBefore(note, card.nextElementSibling || null);
      } else {
        gb.insertBefore(note, card.nextElementSibling || null);
      }
    } else {
      var bubble = null;
      if (typeof currentAssistantBubble !== "undefined" && currentAssistantBubble && host.contains && host.contains(currentAssistantBubble)) {
        bubble = currentAssistantBubble;
      }
      if (!bubble && host.querySelectorAll) {
        var bubbles = host.querySelectorAll(".msg.assistant .bubble");
        if (bubbles.length) bubble = bubbles[bubbles.length - 1];
      }
      if (bubble) bubble.appendChild(note);
      else host.appendChild(note);
    }
    return note;
  }

  // ---- unmapped frames ---------------------------------------------------
  function onUnmappedFrame(frame) {
    var type = typeof frame === "string" ? frame : String((frame && frame.type) || "unknown");
    if (unmappedSeen[type]) return false;
    unmappedSeen[type] = true;
    try {
      if (typeof console !== "undefined" && console.debug) console.debug("[CloseActivity] unmapped event: " + type);
    } catch (e) { /* console optional */ }
    return true;
  }

  // ---- thinking stream (staged diff; keeps stable blocks and fades the new tail)
  function streamThinkTick(el, st, mode) {
    if (!el || !st) return false;
    var full = "";
    try { full = (typeof thinkFullText === "function" ? thinkFullText(el) : "") || st.raw || ""; } catch (e) { full = st.raw || ""; }
    st.raw = full;
    var animate = mode !== "drain";
    if (full.length !== st.rendered || full.length > st.displayed) {
      if (typeof renderThinkMarkdown === "function") {
        renderThinkMarkdown(el, full, animate);
      } else if (el && st) {
        el.textContent = full;
      }
    }
    st.rendered = full.length;
    st.displayed = full.length;
    if (typeof streamTyperFollow === "function") streamTyperFollow(el, st);
    return false;
  }

  var CloseActivity = {
    LIMITS: LIMITS,
    LS_KEY: LS_KEY,
    LRU_MAX: LRU_MAX,
    classify: classify,
    tpl: tpl,
    scanTurn: function (scope) { return scanTurn(scope, blockOf(scope)); },
    ensureHeadFor: ensureHeadFor,
    ensureTurnHead: ensureTurnHead,
    ensureTurnHeadFor: ensureTurnHeadFor,
    onEvent: onEvent,
    onTurnEnd: onEvent,
    onThinkCreated: onThinkCreated,
    onThinkDelta: onThinkDelta,
    refreshHead: refreshHead,
    updateTurnHead: updateTurnHead,
    updateActiveTurnHead: updateActiveTurnHead,
    toggleHead: toggleHead,
    applyFold: applyFold,
    attachReplayTurn: attachReplayTurn,
    applyStored: function (container) {
      if (!container || !container.children) return;
      var kids = Array.prototype.slice.call(container.children);
      kids.forEach(function (n) {
        if (isUserNode(n)) attachReplayTurn(n, headOf(n), "");
      });
    },
    reconcileLiveKey: reconcileLiveKey,
    resetForHistory: resetForHistory,
    renderNarration: renderNarration,
    onNarration: renderNarration,
    onUnmappedFrame: onUnmappedFrame,
    streamThinkTick: streamThinkTick,
    readOpen: readOpen,
    storedOpen: storedOpen,
    setStoredOpen: setStoredOpen,
    _unmappedSeen: function () { return unmappedSeen; },
    _narrationSeen: function () { return narrationSeen; }
  };

  // Global functions kept for the existing call sites (app-tools/app-chat/
  // app-sessions/app-shell). Boa slice harnesses only see these when the
  // activity slice is loaded.
  root.CloseActivity = CloseActivity;
  try { if (typeof window !== "undefined" && window && window !== root) window.CloseActivity = CloseActivity; } catch (eW) {}
  root.turnScopeOf = turnScopeOf;
  root.turnCardsOf = turnCardsOf;
  root.buildTurnHead = buildTurnHead;
  root.ensureTurnHead = ensureTurnHead;
  root.ensureTurnHeadFor = ensureTurnHeadFor;
  root.updateTurnHead = updateTurnHead;
  root.updateActiveTurnHead = updateActiveTurnHead;
  root.toggleTurn = toggleTurn;
  root.foldTurnOnAbnormalEnd = function (reason) {
    var list = (typeof messageListEl !== "undefined") ? messageListEl : null;
    if (!list) return 0;
    var heads = list.querySelectorAll(".turn-head");
    var folded = 0;
    for (var i = 0; i < heads.length; i += 1) {
      var head = heads[i];
      var scope = turnScopeOf(head);
      var block = blockOf(scope);
      if (!block || block.userChoice) continue;
      if (!block.fold.latched && head.classList && !head.classList.contains("collapsed")) {
        block.fold.latched = true;
        applyFold(head, true, { source: "auto", reason: reason || "failed" });
        folded += 1;
      }
    }
    return folded;
  };
  root.renderNarration = renderNarration;
  root.streamThinkTick = streamThinkTick;
  root.streamThinkDom = function (el) {
    if (!el) return null;
    if (!el._thinkDom) {
      var body = el.querySelector ? el.querySelector(".ref-think-body") : null;
      if (!body) {
        body = document.createElement("div");
        body.className = "ref-think-body";
        el.textContent = "";
        el.appendChild(body);
      }
      var anchor = document.createElement("span");
      anchor.className = "ref-think-anchor";
      var tail = document.createElement("span");
      tail.className = "ref-think-tail";
      body.appendChild(anchor);
      body.appendChild(tail);
      el._thinkDom = { body: body, anchor: anchor, tail: tail };
    }
    return el._thinkDom;
  };
})(typeof globalThis !== "undefined" ? globalThis : (typeof window !== "undefined" ? window : this));
