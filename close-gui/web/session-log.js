// v3.2: Session event log, durability checkpoints and telemetry drawer.
//
// The append-only session event log is the source of truth (see
// close-gui/src/session_log.rs); this panel lets a user inspect the log,
// checkpoints, replayed projection and log-derived telemetry, and trigger
// replay / recovery / fork without leaving the conversation.
//
// Own file on purpose: the five client slices are capped at 4000 lines.
(function (root) {
  "use strict";

  // Every visible string comes from the shared i18n catalogue (sessionLog.*);
  // `t` is app-core's translator, exposed on the global object.
  function t(key) {
    return (typeof root.t === "function") ? root.t(key) : key;
  }

  var STATE = {
    open: false,
    sessionId: "",
    events: [],
    telemetry: null,
    header: null,
    formatVersion: 0,
    tab: "events",
    typeFilter: "",
    query: "",
    busy: false,
    lastReport: null
  };

  function doc() { return root.document; }

  function esc(s) {
    if (typeof root.escapeHtml === "function") {
      try { return root.escapeHtml(s); } catch (e) {}
    }
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function toast(msg, isErr) {
    if (typeof root.showToast === "function") {
      try { root.showToast(msg, isErr); return; } catch (e) {}
    }
    if (isErr) console.warn("[session-log]", msg); else console.log("[session-log]", msg);
  }

  function currentId() {
    try {
      if (STATE.sessionId) return STATE.sessionId;
      if (typeof currentSessionId !== "undefined" && currentSessionId) return currentSessionId;
    } catch (e) {}
    return STATE.sessionId || "";
  }

  function api(path) {
    var base = (typeof apiUrl === "function") ? apiUrl(path) : path;
    return base;
  }

  function ensureStyle() {
    if (!doc() || doc().getElementById("close-session-log-style")) return;
    var st = doc().createElement("style");
    st.id = "close-session-log-style";
    st.textContent = [
      "#close-session-log-overlay{position:fixed;inset:0;z-index:4600;background:var(--overlay,rgba(12,16,24,.46));display:none;align-items:center;justify-content:center;padding:24px;}",
      "#close-session-log-overlay.open{display:flex;}",
      ".csl-card{width:min(1080px,96vw);height:min(760px,92vh);background:var(--paper);color:var(--ink);border:1px solid var(--edge);border-radius:var(--r-sheet);box-shadow:var(--shadow-lg);display:flex;flex-direction:column;overflow:hidden;font:13px/1.5 var(--sans);}",
      ".csl-head{display:flex;align-items:center;gap:10px;padding:14px 18px;border-bottom:1px solid var(--line);background:var(--tint);}",
      ".csl-head h2{margin:0;font-size:15px;font-weight:650;flex:0 0 auto;}",
      ".csl-sub{color:var(--muted);font-size:12px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1 1 auto;}",
      ".csl-x{border:0;background:transparent;font-size:20px;line-height:1;cursor:pointer;color:var(--muted);padding:2px 8px;border-radius:var(--r-ctl);}",
      ".csl-x:hover{background:var(--tint);color:var(--ink);}",
      ".csl-actions{display:flex;gap:8px;padding:10px 18px;flex-wrap:wrap;border-bottom:1px solid var(--line);align-items:center;}",
      ".csl-btn{border:1px solid var(--rule);background:var(--paper);color:var(--ink);border-radius:var(--r-ctl);padding:5px 11px;font-size:12px;cursor:pointer;}",
      ".csl-btn:hover{background:var(--tint);}",
      ".csl-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--paper);}",
      ".csl-btn:disabled{opacity:.5;cursor:default;}",
      ".csl-spacer{flex:1 1 auto;}",
      ".csl-tabs{display:flex;gap:4px;padding:8px 18px 0;border-bottom:1px solid var(--line);}",
      ".csl-tab{border:0;background:transparent;padding:7px 12px;font-size:12px;cursor:pointer;border-bottom:2px solid transparent;color:var(--muted);}",
      ".csl-tab.on{color:var(--ink);border-bottom-color:var(--accent);font-weight:600;}",
      ".csl-body{flex:1 1 auto;overflow:auto;padding:12px 18px 18px;}",
      ".csl-stats{display:grid;grid-template-columns:repeat(auto-fill,minmax(132px,1fr));gap:10px;margin:8px 0 14px;}",
      ".csl-stat{border:1px solid var(--edge);border-radius:var(--r-card);padding:8px 10px;background:var(--tint);}",
      ".csl-stat .k{font-size:11px;color:var(--muted);}",
      ".csl-stat .v{font-size:15px;font-weight:650;margin-top:2px;}",
      ".csl-stat.warn .v{color:var(--warn);}",
      ".csl-ev{border:1px solid var(--edge);border-radius:var(--r-ctl);margin:5px 0;overflow:hidden;background:var(--paper);}",
      ".csl-ev-h{display:flex;gap:8px;align-items:center;padding:6px 9px;cursor:pointer;font-size:12px;}",
      ".csl-ev-h:hover{background:var(--tint);}",
      ".csl-seq{font-family:var(--mono);color:var(--muted);min-width:42px;}",
      ".csl-type{font-family:var(--mono);font-size:11px;padding:1px 7px;border-radius:var(--r-pill);background:var(--tint);color:var(--accent-ink);}",
      ".csl-type.tool{background:var(--tint);color:var(--ok);}",
      ".csl-type.approval{background:var(--tint);color:var(--warn);}",
      ".csl-type.checkpoint{background:var(--tint);color:var(--accent-ink);}",
      ".csl-type.compaction{background:var(--tint);color:var(--secondary);}",
      ".csl-type.session{background:var(--tint);color:var(--muted);}",
      ".csl-type.turn,.csl-type.step,.csl-type.request{background:var(--tint);color:var(--accent-ink);}",
      ".csl-sum{color:var(--secondary);flex:1 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;}",
      ".csl-ev-b{display:none;padding:8px 10px;border-top:1px solid var(--line);background:var(--tint);}",
      ".csl-ev.open .csl-ev-b{display:block;}",
      ".csl-ev-b pre{margin:0;white-space:pre-wrap;word-break:break-word;font-size:11px;max-height:220px;overflow:auto;}",
      ".csl-empty{color:var(--muted);padding:24px 4px;text-align:center;}",
      ".csl-filter{display:flex;gap:8px;align-items:center;margin-bottom:8px;}",
      ".csl-filter select,.csl-filter input{border:1px solid var(--rule);border-radius:var(--r-ctl);padding:5px 8px;font-size:12px;background:var(--paper);color:var(--ink);}",
      ".csl-report{border:1px solid var(--edge);background:var(--tint);border-radius:var(--r-card);padding:10px 12px;margin-bottom:10px;font-size:12px;}",
      ".tool-card[data-outcome=unknown]{border-left:3px solid var(--warn);}",
      ".tool-card[data-outcome=unknown] .tool-sub{color:var(--warn);font-weight:600;}",
      ".csl-err{color:var(--err);}"
    ].join("\n");
    doc().head.appendChild(st);
  }

  function ensureDom() {
    if (!doc()) return null;
    var overlay = doc().getElementById("close-session-log-overlay");
    if (overlay) return overlay;
    overlay = doc().createElement("div");
    overlay.id = "close-session-log-overlay";
    overlay.innerHTML =
      '<div class="csl-card" role="dialog" aria-modal="true" aria-label="Session log">' +
        '<div class="csl-head">' +
          '<h2>' + esc(t("sessionLog.title")) + '</h2>' +
          '<div class="csl-sub" id="csl-sub"></div>' +
          '<button type="button" class="csl-x" id="csl-close" title="' + esc(t("sessionLog.close")) + '">×</button>' +
        '</div>' +
        '<div class="csl-actions">' +
          '<button type="button" class="csl-btn" id="csl-refresh">' + esc(t("sessionLog.refresh")) + '</button>' +
          '<button type="button" class="csl-btn primary" id="csl-replay">' + esc(t("sessionLog.replay")) + '</button>' +
          '<button type="button" class="csl-btn" id="csl-recover">' + esc(t("sessionLog.recover")) + '</button>' +
          '<button type="button" class="csl-btn" id="csl-fork">' + esc(t("sessionLog.fork")) + '</button>' +
          '<span class="csl-spacer"></span>' +
          '<span id="csl-status" class="csl-sub"></span>' +
        '</div>' +
        '<div class="csl-tabs">' +
          '<button type="button" class="csl-tab on" data-csl-tab="events">' + esc(t("sessionLog.tab.events")) + '</button>' +
          '<button type="button" class="csl-tab" data-csl-tab="checkpoints">' + esc(t("sessionLog.tab.checkpoints")) + '</button>' +
          '<button type="button" class="csl-tab" data-csl-tab="telemetry">' + esc(t("sessionLog.tab.telemetry")) + '</button>' +
        '</div>' +
        '<div class="csl-body" id="csl-body"></div>' +
      '</div>';
    doc().body.appendChild(overlay);
    overlay.addEventListener("click", function (ev) {
      if (ev.target === overlay) closePanel();
    });
    doc().getElementById("csl-close").addEventListener("click", closePanel);
    doc().getElementById("csl-refresh").addEventListener("click", function () { refresh(); });
    doc().getElementById("csl-replay").addEventListener("click", runReplay);
    doc().getElementById("csl-recover").addEventListener("click", runRecover);
    doc().getElementById("csl-fork").addEventListener("click", runFork);
    Array.prototype.forEach.call(overlay.querySelectorAll("[data-csl-tab]"), function (btn) {
      btn.addEventListener("click", function () {
        STATE.tab = btn.getAttribute("data-csl-tab");
        Array.prototype.forEach.call(overlay.querySelectorAll("[data-csl-tab]"), function (b) {
          b.classList.toggle("on", b === btn);
        });
        render();
      });
    });
    return overlay;
  }

  function setStatus(text, isErr) {
    if (!doc()) return;
    var el = doc().getElementById("csl-status");
    if (!el) return;
    el.textContent = text || "";
    el.className = "csl-sub" + (isErr ? " csl-err" : "");
  }

  function typeGroup(type) {
    var p = String(type || "").split("/")[0];
    if (p === "tool" || p === "approval" || p === "checkpoint" || p === "compaction" || p === "session" || p === "turn" || p === "step" || p === "request") return p;
    if (p === "user" || p === "assistant" || p === "system" || p === "message") return "session";
    return "session";
  }

  function eventSummary(ev) {
    var d = ev.data || {};
    var t = ev.type || "";
    if (t === "user/message" || t === "assistant/message" || t === "system/message") {
      var m = d.message || {};
      var c = String(m.content || "").replace(/\s+/g, " ").trim();
      return c.length > 120 ? c.slice(0, 120) + "…" : c;
    }
    if (t === "tool/call") return (d.name || "tool") + " · " + String(d.arguments || "").slice(0, 80);
    if (t === "tool/result") return (d.name || "tool") + " → " + (d.status || "ok") + (d.error_code ? " · " + d.error_code : "");
    if (t === "checkpoint") return "kind=" + (d.kind || "?") + (d.call_id ? " · call=" + d.call_id : "") + (d.step ? " · step " + d.step : "");
    if (t === "approval/request") return (d.tool || "tool") + " · awaiting approval";
    if (t === "approval/decision") return (d.decision || "") + " · call=" + (d.callId || "");
    if (t === "turn/start" || t === "turn/end") return "turn " + (d.turn || "?") + (t === "turn/end" ? " · " + ((d.reason && d.reason.kind) || "") : "");
    if (t === "step/start" || t === "step/end") return "turn " + (d.turn || "?") + " step " + (d.step || "?") + (d.usage ? " · usage " + JSON.stringify(d.usage) : "");
    if (t === "request/header") return (d.reason || "header") + " · " + JSON.stringify(d.header || {});
    if (t === "compaction/summary") return String(d.content || "").slice(0, 100);
    if (t === "compaction/start" || t === "compaction/end") return "kind=" + (d.kind || "") + (d.clear_non_system ? " · clear non-system" : "");
    if (t === "session/truncated") return "rewind at seq " + (d.cut_event_seq == null ? "?" : d.cut_event_seq) + " · removed " + (d.removed || 0);
    if (t === "session/end-seed") return "inherited=" + (d.inherited ? "true" : "false") + (d.parent_session ? " · parent=" + d.parent_session : "");
    if (t === "assistant/attempt") return "attempt " + (d.attempt || "?") + "/" + (d.max || "?");
    if (t === "message/reasoning") return "reasoning for seq " + (d.event_seq == null ? "?" : d.event_seq);
    return t;
  }

  function visibleEvents() {
    var list = STATE.events || [];
    if (STATE.tab === "checkpoints") list = list.filter(function (e) { return e.type === "checkpoint"; });
    if (STATE.typeFilter) list = list.filter(function (e) { return e.type === STATE.typeFilter; });
    if (STATE.query) {
      var q = STATE.query.toLowerCase();
      list = list.filter(function (e) {
        return String(e.type || "").toLowerCase().indexOf(q) >= 0
          || JSON.stringify(e.data || {}).toLowerCase().indexOf(q) >= 0;
      });
    }
    return list;
  }

  function renderEvents(container) {
    var types = {};
    (STATE.events || []).forEach(function (e) { types[e.type] = true; });
    var names = Object.keys(types).sort();
    var filter = doc().createElement("div");
    filter.className = "csl-filter";
    var sel = doc().createElement("select");
    var optAll = doc().createElement("option");
    optAll.value = ""; optAll.textContent = t("sessionLog.allTypes");
    sel.appendChild(optAll);
    names.forEach(function (n) {
      var o = doc().createElement("option");
      o.value = n; o.textContent = n;
      if (STATE.typeFilter === n) o.selected = true;
      sel.appendChild(o);
    });
    sel.addEventListener("change", function () { STATE.typeFilter = sel.value; render(); });
    var inp = doc().createElement("input");
    inp.type = "search";
    inp.placeholder = t("sessionLog.searchPh");
    inp.value = STATE.query || "";
    inp.addEventListener("input", function () { STATE.query = inp.value; render(); });
    filter.appendChild(sel);
    filter.appendChild(inp);
    container.appendChild(filter);

    var list = visibleEvents();
    if (!list.length) {
      var empty = doc().createElement("div");
      empty.className = "csl-empty";
      empty.textContent = t("sessionLog.noMatch");
      container.appendChild(empty);
      return;
    }
    list.slice().reverse().forEach(function (ev) {
      var wrap = doc().createElement("div");
      wrap.className = "csl-ev";
      var head = doc().createElement("div");
      head.className = "csl-ev-h";
      head.innerHTML =
        '<span class="csl-seq">#' + esc(ev.seq) + '</span>' +
        '<span class="csl-type ' + esc(typeGroup(ev.type)) + '">' + esc(ev.type) + '</span>' +
        '<span class="csl-sum">' + esc(eventSummary(ev)) + '</span>' +
        '<span class="csl-seq">' + esc(String(ev.ts || "").replace("T", " ").replace("Z", "")) + '</span>';
      var body = doc().createElement("div");
      body.className = "csl-ev-b";
      var pre = doc().createElement("pre");
      pre.textContent = JSON.stringify(ev.data || {}, null, 2);
      body.appendChild(pre);
      head.addEventListener("click", function () { wrap.classList.toggle("open"); });
      wrap.appendChild(head);
      wrap.appendChild(body);
      container.appendChild(wrap);
    });
  }

  function stat(label, value, warn) {
    return '<div class="csl-stat' + (warn ? " warn" : "") + '"><div class="k">' + esc(label) + '</div><div class="v">' + esc(value) + '</div></div>';
  }

  function renderTelemetry(container) {
    var t = STATE.telemetry;
    if (!t) {
      container.innerHTML = '<div class="csl-empty">' + esc(t("sessionLog.noTelemetry")) + '</div>';
      return;
    }
    var html = '<div class="csl-stats">';
    html += stat(t("sessionLog.stat.format"), "v" + t.format_version);
    html += stat(t("sessionLog.stat.events"), t.event_count);
    html += stat(t("sessionLog.stat.visible"), t.messages_visible);
    html += stat(t("sessionLog.stat.turns"), t.turns_started);
    html += stat(t("sessionLog.stat.steps"), t.steps_started);
    html += stat(t("sessionLog.stat.llm"), t.llm_requests);
    html += stat(t("sessionLog.stat.toolCalls"), t.tool_calls);
    html += stat(t("sessionLog.stat.toolResults"), t.tool_results);
    html += stat(t("sessionLog.stat.toolErrors"), t.tool_errors, t.tool_errors > 0);
    html += stat(t("sessionLog.stat.unknown"), t.tool_unknown_outcomes, t.tool_unknown_outcomes > 0);
    html += stat(t("sessionLog.stat.approvals"), t.approvals_requested);
    html += stat(t("sessionLog.stat.invalidated"), t.approvals_invalidated, t.approvals_invalidated > 0);
    html += stat(t("sessionLog.stat.compactions"), t.compactions + t.compactions_cleared);
    html += stat(t("sessionLog.stat.checkpoints"), t.checkpoints);
    html += stat(t("sessionLog.stat.rewinds"), t.rewind_count);
    html += stat(t("sessionLog.stat.input"), t.input_tokens);
    html += stat(t("sessionLog.stat.output"), t.output_tokens);
    html += stat(t("sessionLog.stat.cacheRead"), t.cache_read_tokens);
    html += stat(t("sessionLog.stat.attempts"), t.assistant_attempts);
    html += '</div>';
    var kinds = t.checkpoints_by_kind || {};
    var rows = Object.keys(kinds).sort().map(function (k) {
      return "<li><code>" + esc(k) + "</code> × " + esc(kinds[k]) + "</li>";
    }).join("");
    html += '<div class="csl-report"><b>' + esc(t("sessionLog.lineage")) + '</b><br>origin: ' + esc(t.origin || "new") +
      (t.parent_session ? " · parent: " + esc(t.parent_session) : "") +
      (t.inherited_count ? " · inherited events: " + esc(t.inherited_count) : "") +
      "<br>first: " + esc(t.first_ts || "-") + " · last: " + esc(t.last_ts || "-") +
      (rows ? '<br><b>' + esc(t("sessionLog.checkpointKinds")) + '</b><ul>' + rows + "</ul>" : "") + "</div>";
    if (STATE.lastReport) {
      html += '<div class="csl-report"><b>' + esc(t("sessionLog.lastReplay")) + '</b><br>events=' + esc(STATE.lastReport.event_count) +
        " · messages=" + esc(STATE.lastReport.message_count) +
        " · repaired=" + esc(String(!!STATE.lastReport.repaired)) + "</div>";
    }
    container.innerHTML = html;
  }

  function render() {
    if (!doc()) return;
    var body = doc().getElementById("csl-body");
    if (!body) return;
    var sub = doc().getElementById("csl-sub");
    if (sub) {
      var h = STATE.header || {};
      sub.textContent = (STATE.sessionId || t("sessionLog.noSession")) +
        " · v" + (STATE.formatVersion || "-") +
        " · " + (STATE.events || []).length + " events" +
        (h.origin ? " · " + h.origin : "");
    }
    body.innerHTML = "";
    if (STATE.tab === "telemetry") {
      renderTelemetry(body);
    } else {
      renderEvents(body);
    }
  }

  function load(sessionId) {
    STATE.sessionId = sessionId || currentId();
    if (!STATE.sessionId) {
      setStatus(t("sessionLog.openFirst"), true);
      render();
      return;
    }
    setStatus(t("sessionLog.loading"));
    Promise.all([
      root.fetch(api("/api/sessions/" + encodeURIComponent(STATE.sessionId) + "/events")).then(function (r) { return r.json(); }),
      root.fetch(api("/api/sessions/" + encodeURIComponent(STATE.sessionId) + "/telemetry")).then(function (r) { return r.json(); })
    ]).then(function (parts) {
      var ev = parts[0] || {};
      var tm = parts[1] || {};
      STATE.events = ev.events || [];
      STATE.header = ev.header || (tm && tm.header) || null;
      STATE.formatVersion = ev.format_version || (tm.telemetry && tm.telemetry.format_version) || 0;
      STATE.telemetry = tm.telemetry || null;
      setStatus("");
      render();
    }).catch(function (e) {
      setStatus(t("sessionLog.loadFailed") + ((e && e.message) || e), true);
    });
  }

  function refresh() {
    STATE.sessionId = currentId();
    load(STATE.sessionId);
  }

  function busy(fn) {
    if (STATE.busy) return;
    STATE.busy = true;
    ["csl-replay", "csl-recover", "csl-fork", "csl-refresh"].forEach(function (id) {
      var b = doc().getElementById(id);
      if (b) b.disabled = true;
    });
    Promise.resolve().then(fn).finally(function () {
      STATE.busy = false;
      ["csl-replay", "csl-recover", "csl-fork", "csl-refresh"].forEach(function (id) {
        var b = doc().getElementById(id);
        if (b) b.disabled = false;
      });
    });
  }

  function runReplay() {
    var id = currentId();
    if (!id) return;
    busy(function () {
      setStatus(t("sessionLog.replaying"));
      return root.fetch(api("/api/sessions/" + encodeURIComponent(id) + "/replay"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}"
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (!data || data.ok === false) throw new Error((data && data.error) || "replay failed");
        STATE.lastReport = data;
        setStatus(t("sessionLog.replayDone") + "events=" + data.event_count + " messages=" + data.message_count + " repaired=" + !!data.repaired);
        try { if (typeof loadHistory === "function" && currentSessionId === id) loadHistory(id); } catch (e) {}
        return load(id);
      }).catch(function (e) {
        setStatus(t("sessionLog.replayFailed") + ((e && e.message) || e), true);
      });
    });
  }

  function runRecover() {
    var id = currentId();
    if (!id) return;
    busy(function () {
      setStatus(t("sessionLog.recovering"));
      return root.fetch(api("/api/sessions/" + encodeURIComponent(id) + "/recover"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}"
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (!data || data.ok === false) throw new Error((data && data.error) || "recover failed");
        setStatus(data.recovered ? t("sessionLog.recoveredPrefix") + data.synthetic_events + t("sessionLog.recoveredSuffix") : t("sessionLog.nothingToRecover"));
        try { if (typeof loadHistory === "function" && currentSessionId === id) loadHistory(id); } catch (e) {}
        return load(id);
      }).catch(function (e) {
        setStatus(t("sessionLog.recoverFailed") + ((e && e.message) || e), true);
      });
    });
  }

  function runFork() {
    var id = currentId();
    if (!id) return;
    busy(function () {
      setStatus(t("sessionLog.forking"));
      return root.fetch(api("/api/sessions/" + encodeURIComponent(id) + "/fork"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}"
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (!data || data.ok === false) throw new Error((data && (data.message || data.error)) || "fork failed");
        setStatus(t("sessionLog.forkedPrefix") + (data.session_id || data.id || ""));
        toast(t("sessionLog.forkedToast"));
        try { if (typeof loadSessions === "function") loadSessions(); } catch (e) {}
      }).catch(function (e) {
        setStatus(t("sessionLog.forkFailed") + ((e && e.message) || e), true);
      });
    });
  }

  function openPanel(sessionId) {
    ensureStyle();
    var overlay = ensureDom();
    if (!overlay) return;
    STATE.sessionId = sessionId || currentId();
    STATE.tab = "events";
    STATE.typeFilter = "";
    STATE.query = "";
    overlay.classList.add("open");
    STATE.open = true;
    render();
    load(STATE.sessionId);
  }

  function closePanel() {
    var overlay = doc() && doc().getElementById("close-session-log-overlay");
    if (overlay) overlay.classList.remove("open");
    STATE.open = false;
  }

  root.CloseSessionLog = {
    open: openPanel,
    close: closePanel,
    refresh: refresh,
    replay: runReplay,
    recover: runRecover,
    fork: runFork,
    state: STATE
  };
})(typeof self !== "undefined" ? self : this);
