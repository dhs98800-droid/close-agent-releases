// close-missions.js — the Atelier mission view (v5.1.0; v5.3.0 controls).
//
// Atelier missions live in hash-chained ledgers under the data root. The panel
// reads GET /api/atelier/missions and GET /api/atelier/mission?id=<id> and
// renders mission cards, contract cards, witnesses, receipts and budget bars.
// v5.3.0 adds one-click stop / pause / resume: POST /api/atelier/mission/stop,
// /pause and /resume. Every server string is written with textContent (never
// innerHTML), so a goal or answer that contains markup is shown as text, not
// executed.
(function () {
  "use strict";

  // v5.1.1: Atelier is the formal mode. Loading the Atelier mode module in the
  // product page also turns the legacy Close conversation mode OFF: the rail
  // and its composer contract no longer activate for any conversation. The
  // standalone rail tests do not load this file, so their harness is unchanged.
  try {
    if (typeof window !== "undefined" && window) {
      window.CloseAtelierMode = { legacyCloseEnabled: false };
    }
  } catch (eMode) { /* ignore */ }

  var panel = null;
  var bodyEl = null;
  var toggleEl = null;
  var bound = false;

  var state = {
    view: "list",        // "list" | "detail"
    missions: [],
    selectedId: "",
    detail: null,
    loading: false,
    error: "",
    errorDetail: "",
    seq: 0,
    probed: false,
    // v5.3.0: mission id -> action ("stop" | "pause" | "resume") while the
    // POST is in flight. Buttons for that mission render disabled and a second
    // click cannot send a duplicate request.
    controlPending: {}
  };

  // Contract / mission statuses with a dedicated label. Anything else (a
  // future kernel status) falls back to the raw word instead of hiding it.
  var STATUS_KNOWN = {
    active: true, landed: true, blocked: true,
    ready: true, leased: true, repaired: true,
    // v5.1.0 kernel additions: pause/stop, legacy bridge missions and their
    // planned contracts. Unknown future statuses still fall back to the word.
    paused: true, stopped: true, legacy: true, planned: true
  };

  var INSPECTOR_KNOWN = { pass: true, fail: true };

  function byId(id) { return document.getElementById(id); }

  function tt(key, vars) {
    try { if (typeof t === "function") return t(key, vars); } catch (e) { /* fall through */ }
    return key;
  }

  function hasFetch() { return typeof fetch === "function"; }

  function apiPath(path) {
    try { if (typeof apiUrl === "function") return apiUrl(path); } catch (e) { /* fall through */ }
    return path;
  }

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = String(text);
    return node;
  }

  function clear(node) {
    if (!node) return;
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function num(v) {
    var n = Number(v);
    return isFinite(n) ? n : 0;
  }

  function clip(text, max) {
    var s = String(text == null ? "" : text);
    if (s.length <= max) return s;
    return s.slice(0, Math.max(1, max - 1)) + "\u2026";
  }

  function statusText(status) {
    var s = String(status == null ? "" : status);
    if (Object.prototype.hasOwnProperty.call(STATUS_KNOWN, s)) return tt("atelier.status." + s);
    return s;
  }

  function pill(status) {
    var s = String(status == null ? "" : status);
    var p = el("span", "atelier-pill", statusText(s));
    p.setAttribute("data-status", s);
    return p;
  }

  function formatTime(secs) {
    var n = num(secs);
    if (!n) return "";
    try {
      var d = new Date(n * 1000);
      if (isNaN(d.getTime())) return String(n);
      return d.toISOString().replace("T", " ").replace(/\.\d+Z$/, "Z");
    } catch (e) {
      return String(n);
    }
  }

  function addField(parent, label, value) {
    var row = el("div", "atelier-field");
    row.appendChild(el("span", "atelier-field-label", label));
    row.appendChild(el("span", "atelier-field-value", value == null ? "" : String(value)));
    parent.appendChild(row);
    return row;
  }

  // ---- budget bars -------------------------------------------------------

  function barRow(labelText, used, max) {
    var row = el("div", "atelier-bar-row");
    var u = Math.max(0, num(used));
    var m = Math.max(0, num(max));
    var pct = m > 0 ? Math.max(0, Math.min(100, Math.round((u / m) * 100))) : 0;
    row.appendChild(el("span", "atelier-bar-label", labelText));
    var track = el("div", "atelier-bar" + (m > 0 && u > m ? " is-over" : ""));
    track.setAttribute("role", "progressbar");
    track.setAttribute("aria-valuemin", "0");
    track.setAttribute("aria-valuemax", String(m));
    track.setAttribute("aria-valuenow", String(u));
    var fill = el("div", "atelier-bar-fill");
    fill.style.width = pct + "%";
    track.appendChild(fill);
    row.appendChild(track);
    row.appendChild(el("span", "atelier-bar-pct", pct + "%"));
    return row;
  }

  function budgetBars(detail) {
    var wrap = el("div", "atelier-budget");
    wrap.appendChild(el("div", "atelier-subhead", tt("atelier.budget.title")));
    var b = (detail && detail.budget) || {};
    var used = num(detail && detail.tokens_used);
    var maxTokens = num(b.max_tokens);
    if (maxTokens > 0) {
      wrap.appendChild(barRow(tt("atelier.budget.tokens", { used: used, max: maxTokens }), used, maxTokens));
    } else {
      wrap.appendChild(el("div", "atelier-bar-plain", tt("atelier.budget.tokensNoMax", { used: used })));
    }
    var checks = num(detail && detail.checks_run);
    var maxChecks = num(b.max_checks);
    if (maxChecks > 0) {
      wrap.appendChild(barRow(tt("atelier.budget.checks", { used: checks, max: maxChecks }), checks, maxChecks));
    } else {
      wrap.appendChild(el("div", "atelier-bar-plain", tt("atelier.budget.checksNoMax", { used: checks })));
    }
    var wall = num(b.wall_secs);
    var elapsed = detail && detail.elapsed_secs != null
      ? num(detail.elapsed_secs)
      : Math.max(0, Math.floor(Date.now() / 1000) - num(detail && detail.created_at));
    if (wall > 0) {
      wrap.appendChild(barRow(tt("atelier.budget.wall", { elapsed: elapsed, max: wall }), elapsed, wall));
    }
    return wrap;
  }

  // ---- receipt / contract / witness / memory renderers -------------------

  function receiptBox(r) {
    var box = el("div", "atelier-receipt");
    if (!r) {
      box.appendChild(el("div", "atelier-subhead", tt("atelier.contract.receipt")));
      box.appendChild(el("div", "atelier-muted", tt("atelier.contract.noReceipt")));
      return box;
    }
    var files = r.changed_files || [];
    box.appendChild(el("div", "atelier-receipt-label", tt("atelier.receipt.changed", { n: files.length })));
    if (!files.length) {
      box.appendChild(el("div", "atelier-muted", tt("atelier.receipt.changedEmpty")));
    } else {
      var ul = el("ul", "atelier-file-list");
      files.forEach(function (f) { ul.appendChild(el("li", "atelier-file", f)); });
      box.appendChild(ul);
    }
    var checks = r.checks || [];
    box.appendChild(el("div", "atelier-receipt-label", tt("atelier.receipt.checks", { n: checks.length })));
    if (!checks.length) {
      box.appendChild(el("div", "atelier-muted", tt("atelier.receipt.checksEmpty")));
    } else {
      checks.forEach(function (ck) {
        var passed = !!(ck && ck.passed);
        var row = el("div", "atelier-check " + (passed ? "is-pass" : "is-fail"));
        row.setAttribute("data-passed", passed ? "true" : "false");
        row.appendChild(el("span", "atelier-check-state", passed ? tt("atelier.receipt.pass") : tt("atelier.receipt.fail")));
        row.appendChild(el("span", "atelier-check-cmd", (ck && ck.command) || ""));
        if (ck && ck.exit_code != null) {
          row.appendChild(el("span", "atelier-check-exit", tt("atelier.receipt.exit", { code: ck.exit_code })));
        }
        box.appendChild(row);
      });
    }
    var arts = r.artifacts || [];
    box.appendChild(el("div", "atelier-receipt-label", tt("atelier.receipt.artifacts", { n: arts.length })));
    if (!arts.length) {
      box.appendChild(el("div", "atelier-muted", tt("atelier.receipt.artifactsEmpty")));
    } else {
      var al = el("ul", "atelier-file-list");
      arts.forEach(function (a) { al.appendChild(el("li", "atelier-file", a)); });
      box.appendChild(al);
    }
    box.appendChild(el("div", "atelier-muted", tt("atelier.receipt.attempts", { n: num(r.attempts) })));
    return box;
  }

  function contractCard(c) {
    c = c || {};
    var status = String(c.status || "");
    var card = el("article", "atelier-contract");
    card.setAttribute("data-contract-id", String(c.id || ""));
    card.setAttribute("data-status", status);

    var head = el("div", "atelier-contract-head");
    head.appendChild(el("span", "atelier-contract-id", "#" + String(c.id || "")));
    head.appendChild(el("span", "atelier-contract-title", c.title || ""));
    head.appendChild(pill(status));
    card.appendChild(head);

    var meta = el("div", "atelier-contract-meta");
    meta.appendChild(el("span", "atelier-meta-chip", tt("atelier.contract.revision", { rev: num(c.revision) })));
    meta.appendChild(el("span", "atelier-meta-chip", c.parent
      ? tt("atelier.contract.parent", { parent: c.parent })
      : tt("atelier.contract.root")));
    meta.appendChild(el("span", "atelier-meta-chip", tt("atelier.contract.attempts", {
      used: num(c.attempts), limit: num(c.attempt_limit)
    })));
    card.appendChild(meta);

    var deps = (c.deps && c.deps.length)
      ? tt("atelier.contract.deps", { deps: c.deps.join(", ") })
      : tt("atelier.contract.noDeps");
    card.appendChild(el("div", "atelier-contract-deps", deps));
    if (c.deliverable) {
      card.appendChild(el("div", "atelier-contract-deliverable", tt("atelier.contract.deliverable", { path: c.deliverable })));
    }

    // Acceptance summary: counts, write scope, forbid list, rubric.
    var acc = c.acceptance || {};
    var accBox = el("div", "atelier-acceptance");
    accBox.appendChild(el("div", "atelier-subhead", tt("atelier.contract.acceptance")));
    var accRow = el("div", "atelier-acceptance-row");
    accRow.appendChild(el("span", "atelier-chip", tt("atelier.contract.acceptance.checks", { n: num(acc.checks) })));
    accRow.appendChild(el("span", "atelier-chip", tt("atelier.contract.acceptance.artifacts", { n: num(acc.artifacts) })));
    if (acc.write_scope && acc.write_scope.length) {
      accRow.appendChild(el("span", "atelier-chip", tt("atelier.contract.acceptance.scope", { v: acc.write_scope.join(", ") })));
    }
    if (acc.forbid && acc.forbid.length) {
      accRow.appendChild(el("span", "atelier-chip", tt("atelier.contract.acceptance.forbid", { v: acc.forbid.join(", ") })));
    }
    accBox.appendChild(accRow);
    if (acc.rubric) {
      accBox.appendChild(el("div", "atelier-acceptance-rubric", tt("atelier.contract.acceptance.rubric", { v: acc.rubric })));
    }
    card.appendChild(accBox);

    // Witness badges for this contract.
    var ws = c.witnesses || [];
    if (ws.length) {
      var wbox = el("div", "atelier-contract-witnesses");
      var wcount = c.witness_count != null ? num(c.witness_count) : ws.length;
      wbox.appendChild(el("div", "atelier-subhead", tt("atelier.contract.witnesses", { n: wcount })));
      var chips = el("div", "atelier-witness-chips");
      ws.forEach(function (w) {
        var chip = el("span", "atelier-witness-chip", (w && (w.obligation || w.signature)) || "");
        chip.setAttribute("data-witness-sig", String((w && w.signature) || ""));
        chips.appendChild(chip);
      });
      wbox.appendChild(chips);
      card.appendChild(wbox);
    }

    // Last attempt: status, token count, bounded answer.
    var la = c.last_attempt;
    if (la) {
      var lbox = el("div", "atelier-attempt");
      lbox.appendChild(el("div", "atelier-subhead", tt("atelier.contract.lastAttempt", {
        status: la.status || "", tokens: num(la.tokens)
      })));
      if (la.answer) {
        var ans = el("div", "atelier-attempt-answer");
        ans.appendChild(el("span", "atelier-k", tt("atelier.contract.answer") + ": "));
        ans.appendChild(el("span", "atelier-v", clip(la.answer, 1500)));
        lbox.appendChild(ans);
      }
      card.appendChild(lbox);
    }

    // Inspector verdict.
    var insp = c.inspector;
    if (insp) {
      var ibox = el("div", "atelier-inspector");
      var verdict = String(insp.verdict || "");
      ibox.setAttribute("data-verdict", verdict);
      var vLabel = Object.prototype.hasOwnProperty.call(INSPECTOR_KNOWN, verdict)
        ? tt("atelier.contract.inspector." + verdict)
        : verdict;
      var ihead = tt("atelier.contract.inspector") + ": " + vLabel;
      if (insp.independent) ihead += " (" + tt("atelier.contract.inspector.independent") + ")";
      ibox.appendChild(el("div", "atelier-subhead", ihead));
      if (insp.reason) ibox.appendChild(el("div", "atelier-inspector-reason", clip(insp.reason, 2000)));
      card.appendChild(ibox);
    }

    // Block reason.
    if (c.block_reason) {
      var bbox = el("div", "atelier-block-reason");
      bbox.appendChild(el("span", "atelier-subhead", tt("atelier.contract.blockReason") + ": "));
      bbox.appendChild(el("span", "atelier-v", clip(c.block_reason, 2000)));
      card.appendChild(bbox);
    }

    card.appendChild(receiptBox(c.receipt));
    return card;
  }

  function witnessCard(w) {
    w = w || {};
    var card = el("article", "atelier-witness");
    card.setAttribute("data-contract-id", String(w.contract_id || ""));
    card.setAttribute("data-signature", String(w.signature || ""));
    var head = el("div", "atelier-witness-head");
    head.appendChild(el("span", "atelier-witness-contract", tt("atelier.witness.contract", { id: w.contract_id || "" })));
    head.appendChild(el("span", "atelier-witness-sig", tt("atelier.witness.signature") + ": " + String(w.signature || "")));
    card.appendChild(head);
    addField(card, tt("atelier.witness.obligation"), w.obligation);
    addField(card, tt("atelier.witness.expected"), w.expected);
    addField(card, tt("atelier.witness.actual"), w.actual);
    if (w.repro) addField(card, tt("atelier.witness.repro"), w.repro);
    return card;
  }

  function memoryCard(m) {
    m = m || {};
    var card = el("article", "atelier-memory");
    card.appendChild(el("div", "atelier-memory-text", m.text || ""));
    var meta = el("div", "atelier-memory-meta");
    meta.appendChild(el("span", "atelier-memory-confidence", tt("atelier.memory.confidence", { v: m.confidence || "" })));
    if (m.created_at) meta.appendChild(el("span", "atelier-memory-time", formatTime(m.created_at)));
    card.appendChild(meta);
    return card;
  }

  // ---- mission controls (stop / pause / resume) -------------------------

  function actionLabel(action) {
    if (action === "stop") return tt("atelier.action.stop");
    if (action === "pause") return tt("atelier.action.pause");
    return tt("atelier.action.resume");
  }

  function actionTitle(action) {
    if (action === "stop") return tt("atelier.action.stopTitle");
    if (action === "pause") return tt("atelier.action.pauseTitle");
    return tt("atelier.action.resumeTitle");
  }

  function actionBusyLabel(action) {
    if (action === "stop") return tt("atelier.action.stopping");
    if (action === "pause") return tt("atelier.action.pausing");
    return tt("atelier.action.resuming");
  }

  function actionButton(id, action, pending, opts) {
    var btn = el("button", "atelier-act atelier-act-" + action);
    btn.setAttribute("type", "button");
    btn.setAttribute("data-mission-id", id);
    btn.setAttribute("data-action", action);
    var busy = pending === action;
    btn.textContent = busy ? actionBusyLabel(action) : actionLabel(action);
    var label = actionTitle(action);
    btn.setAttribute("title", label);
    btn.setAttribute("aria-label", label);
    btn.disabled = false;
    if (pending) {
      btn.disabled = true;
      btn.setAttribute("disabled", "disabled");
      btn.classList.add("is-disabled");
      if (busy) btn.setAttribute("aria-busy", "true");
    }
    btn.addEventListener("click", function (e) {
      if (e && typeof e.stopPropagation === "function") e.stopPropagation();
      if (e && typeof e.preventDefault === "function") e.preventDefault();
      // Guarded twice: the disabled attribute plus the render-time pending
      // flag, so a fast double click cannot queue two requests.
      if (btn.disabled || pending) return;
      if (typeof opts.onAction === "function") opts.onAction(id, action);
    });
    return btn;
  }

  // Returns a container of control buttons for a mission status, or null when
  // the status is terminal (landed / blocked / stopped) and nothing is left to
  // stop. Active: Stop + Pause; paused: Stop + Resume; legacy: Stop.
  function missionActions(id, status, opts) {
    status = String(status == null ? "" : status);
    opts = opts || {};
    var pending = (opts.pending && opts.pending[id]) ? String(opts.pending[id]) : "";
    var wanted = [];
    if (status === "active" || status === "paused" || status === "legacy") wanted.push("stop");
    if (status === "active") wanted.push("pause");
    if (status === "paused") wanted.push("resume");
    if (!wanted.length) return null;
    var wrap = el("div", "atelier-mission-actions");
    wrap.setAttribute("data-mission-id", id);
    wanted.forEach(function (action) {
      wrap.appendChild(actionButton(id, action, pending, opts));
    });
    return wrap;
  }

  // ---- list & detail renderers (pure DOM, textContent only) --------------

  // Fill `container` with one card per mission. opts.onSelect(id) is called
  // when a row is activated; opts.onAction(id, action) handles stop/pause/resume
  // and opts.pending maps a mission id to its in-flight action. Returns container.
  function renderList(container, missions, opts) {
    if (!container) return container;
    opts = opts || {};
    clear(container);
    var list = Array.isArray(missions) ? missions : [];
    if (!list.length) {
      container.appendChild(el("div", "atelier-empty", tt("atelier.empty")));
      return container;
    }
    list.forEach(function (m) {
      m = m || {};
      var id = String(m.id || "");
      // A div with role=button, not a <button>: the row now contains action
      // buttons (Stop / Pause / Resume), and nested buttons are invalid HTML.
      var row = el("div", "atelier-mission-row");
      row.setAttribute("role", "button");
      row.setAttribute("tabindex", "0");
      row.setAttribute("data-mission-id", id);
      row.setAttribute("data-status", String(m.status || ""));
      if (opts.selectedId && opts.selectedId === id) row.classList.add("is-selected");

      var top = el("div", "atelier-mission-top");
      top.appendChild(el("span", "atelier-mission-goal", clip(m.goal || "", 200)));
      top.appendChild(pill(m.status));
      row.appendChild(top);

      var meta = el("div", "atelier-mission-meta");
      meta.appendChild(el("span", "atelier-meta-chip", tt("atelier.list.contracts", {
        landed: num(m.contracts_landed), total: num(m.contracts_total)
      })));
      meta.appendChild(el("span", "atelier-meta-chip", tt("atelier.list.witnesses", { n: num(m.witnesses) })));
      var budget = m.budget || {};
      var maxTokens = num(budget.max_tokens);
      meta.appendChild(el("span", "atelier-meta-chip", maxTokens > 0
        ? tt("atelier.list.tokens", { used: num(m.tokens_used), max: maxTokens })
        : tt("atelier.list.tokensNoMax", { used: num(m.tokens_used) })));
      meta.appendChild(el("span", "atelier-meta-chip", tt("atelier.summary.events", { n: num(m.event_count) })));
      row.appendChild(meta);

      // v5.3.0: proportional progress line under the meta chips. The numbers
      // above stay the source of truth; the bar only makes the ratio scannable.
      var total = num(m.contracts_total);
      var landed = num(m.contracts_landed);
      var pct = total > 0 ? Math.max(0, Math.min(100, Math.round((landed / total) * 100))) : 0;
      var progress = el("div", "atelier-mission-progress");
      progress.setAttribute("aria-hidden", "true");
      var progressFill = el("span", "atelier-mission-progress-fill");
      progressFill.style.width = pct + "%";
      progress.appendChild(progressFill);
      row.appendChild(progress);

      var acts = missionActions(id, m.status, opts);
      if (acts) row.appendChild(acts);

      row.addEventListener("click", function (e) {
        if (e && e.target && e.target !== row) {
          var t = e.target;
          if (t.getAttribute && t.getAttribute("data-action")) return;
          if (typeof t.closest === "function" && t.closest(".atelier-mission-actions")) return;
        }
        if (typeof opts.onSelect === "function") opts.onSelect(id);
      });
      row.addEventListener("keydown", function (e) {
        if (!e) return;
        // Shared IME guard (ime_guard.js).
        if (typeof isImeEvent === "function" ? isImeEvent(e) : (e.isComposing || e.keyCode === 229)) return;
        if (e.target && e.target !== row) return;
        var key = e.key || e.code || "";
        if (key === "Enter" || key === " " || key === "Spacebar" || e.keyCode === 13 || e.keyCode === 32) {
          if (typeof e.preventDefault === "function") e.preventDefault();
          if (typeof opts.onSelect === "function") opts.onSelect(id);
        }
      });
      container.appendChild(row);
    });
    return container;
  }

  // Fill `container` with the full mission view: header + budget bars,
  // contract cards, witnesses, memory proposals.
  function renderDetail(container, detail, opts) {
    if (!container) return container;
    opts = opts || {};
    clear(container);
    if (!detail) {
      container.appendChild(el("div", "atelier-empty", tt("atelier.empty")));
      return container;
    }
    var wrap = el("div", "atelier-detail");
    wrap.setAttribute("data-mission-id", String(detail.id || ""));

    // Header: goal, status, workspace, mission id, created time, budgets.
    var head = el("header", "atelier-detail-head");
    var titleRow = el("div", "atelier-detail-title-row");
    titleRow.appendChild(el("h3", "atelier-detail-goal", detail.goal || ""));
    titleRow.appendChild(pill(detail.status));
    head.appendChild(titleRow);

    // v5.3.0: the same Stop / Pause / Resume control as a list row, pinned at
    // the top of the detail so a running mission can be stopped without
    // scrolling back to the list.
    var detailActs = missionActions(String(detail.id || ""), detail.status, opts);
    if (detailActs) {
      var actRow = el("div", "atelier-detail-actions");
      actRow.appendChild(detailActs);
      head.appendChild(actRow);
    }

    var meta = el("div", "atelier-detail-meta");
    addField(meta, tt("atelier.meta.missionId"), detail.id || "");
    addField(meta, tt("atelier.meta.workspace"), detail.workspace || "");
    addField(meta, tt("atelier.meta.createdAt"), formatTime(detail.created_at));
    head.appendChild(meta);
    head.appendChild(budgetBars(detail));
    wrap.appendChild(head);

    // Contract cards.
    var contracts = detail.contracts || [];
    var csec = el("section", "atelier-section atelier-contracts");
    var ctotal = detail.contracts_total != null ? num(detail.contracts_total) : contracts.length;
    csec.appendChild(el("div", "atelier-section-title", tt("atelier.contracts", { n: ctotal })));
    if (!contracts.length) {
      csec.appendChild(el("div", "atelier-empty", tt("atelier.contracts.empty")));
    } else {
      var grid = el("div", "atelier-grid");
      contracts.forEach(function (c) { grid.appendChild(contractCard(c)); });
      csec.appendChild(grid);
    }
    wrap.appendChild(csec);

    // Witnesses.
    var ws = detail.witnesses || [];
    var wsec = el("section", "atelier-section atelier-witnesses");
    wsec.appendChild(el("div", "atelier-section-title", tt("atelier.witness.title", { n: ws.length })));
    if (!ws.length) {
      wsec.appendChild(el("div", "atelier-empty", tt("atelier.witness.empty")));
    } else {
      ws.forEach(function (w) { wsec.appendChild(witnessCard(w)); });
    }
    wrap.appendChild(wsec);

    // Memory proposals.
    var mem = detail.memory_proposals || [];
    var msec = el("section", "atelier-section atelier-memory-list");
    msec.appendChild(el("div", "atelier-section-title", tt("atelier.memory.title", { n: mem.length })));
    if (!mem.length) {
      msec.appendChild(el("div", "atelier-empty", tt("atelier.memory.empty")));
    } else {
      mem.forEach(function (m) { msec.appendChild(memoryCard(m)); });
    }
    wrap.appendChild(msec);

    container.appendChild(wrap);
    return container;
  }

  // ---- panel state & network ---------------------------------------------

  function errorBox() {
    var box = el("div", "atelier-error");
    box.setAttribute("role", "alert");
    box.appendChild(el("div", "atelier-error-title", tt("atelier.error")));
    if (state.errorDetail) {
      box.appendChild(el("div", "atelier-error-detail", clip(state.errorDetail, 300)));
    }
    return box;
  }

  function paintList() {
    if (!bodyEl) return;
    clear(bodyEl);
    if (state.error) {
      bodyEl.appendChild(errorBox());
      if (!state.missions.length) return;
    }
    if (state.loading && !state.missions.length) {
      bodyEl.appendChild(el("div", "atelier-loading", tt("atelier.loading")));
      return;
    }
    var host = el("div", "atelier-list");
    bodyEl.appendChild(host);
    renderList(host, state.missions, {
      onSelect: selectMission,
      selectedId: state.selectedId,
      onAction: missionAction,
      pending: state.controlPending
    });
  }

  function paintDetail() {
    if (!bodyEl) return;
    clear(bodyEl);
    var top = el("div", "atelier-detail-top");
    var back = el("button", "atelier-back", tt("atelier.back"));
    back.setAttribute("type", "button");
    back.addEventListener("click", function () { backToList(); });
    top.appendChild(back);
    bodyEl.appendChild(top);
    if (state.error) bodyEl.appendChild(errorBox());
    if (state.loading && !state.detail) {
      bodyEl.appendChild(el("div", "atelier-loading", tt("atelier.loading")));
      return;
    }
    if (!state.detail) {
      if (!state.error) bodyEl.appendChild(el("div", "atelier-empty", tt("atelier.empty")));
      return;
    }
    var host = el("div", "atelier-detail-host");
    bodyEl.appendChild(host);
    renderDetail(host, state.detail, { onAction: missionAction, pending: state.controlPending });
  }

  function paint() {
    if (!bodyEl) return;
    if (state.view === "detail") paintDetail(); else paintList();
  }

  function request(path, init) {
    if (!hasFetch()) return Promise.reject(new Error("fetch unavailable"));
    return fetch(apiPath(path), init).then(function (r) {
      if (!r) return null;
      var parsed = (typeof r.json === "function")
        ? r.json().then(function (body) { return body; }, function () { return null; })
        : Promise.resolve(null);
      return parsed.then(function (body) {
        if (r.ok === false || (typeof r.status === "number" && r.status >= 400)) {
          if (body && typeof body === "object") return body;
          return { ok: false, error: "http_" + r.status };
        }
        return body;
      });
    });
  }

  function errorTextOf(data, err) {
    if (data && typeof data === "object") {
      if (data.message) return String(data.message);
      if (data.error) return String(data.error);
    }
    if (err && err.message) return String(err.message);
    return "";
  }

  function loadList() {
    var seq = ++state.seq;
    state.view = "list";
    state.selectedId = "";
    state.loading = true;
    state.error = "";
    state.errorDetail = "";
    if (stageActive) renderStageMissions(state.missions || []);
    paint();
    return request("/api/atelier/missions").then(function (data) {
      if (seq !== state.seq) return;
      state.loading = false;
      if (!data || data.ok === false || !Array.isArray(data.missions)) {
        state.error = "list_failed";
        state.errorDetail = errorTextOf(data, null);
        paint();
        return;
      }
      state.missions = data.missions;
      state.probed = true;
      updateToggle();
      paint();
      if (stageActive) renderStageMissions(state.missions);
    }).catch(function (err) {
      if (seq !== state.seq) return;
      state.loading = false;
      state.error = "list_failed";
      state.errorDetail = errorTextOf(null, err);
      paint();
    });
  }

  // v5.3.0: quiet=true refreshes the open detail without clearing it first, so
  // a stop/pause/resume result stays on screen (no loading flash) while the
  // authoritative ledger state is fetched in the background.
  function loadDetail(id, quiet) {
    var seq = ++state.seq;
    var sid = String(id || "");
    var keep = !!(quiet && state.detail && String(state.detail.id || "") === sid);
    state.view = "detail";
    state.selectedId = sid;
    if (!keep) state.detail = null;
    state.loading = !keep;
    state.error = "";
    state.errorDetail = "";
    if (!keep) paint();
    return request("/api/atelier/mission?id=" + encodeURIComponent(state.selectedId)).then(function (data) {
      if (seq !== state.seq) return;
      state.loading = false;
      if (!data || data.ok === false || !data.id) {
        state.error = "detail_failed";
        state.errorDetail = errorTextOf(data, null);
        paint();
        return;
      }
      state.detail = data;
      paint();
    }).catch(function (err) {
      if (seq !== state.seq) return;
      state.loading = false;
      state.error = "detail_failed";
      state.errorDetail = errorTextOf(null, err);
      paint();
    });
  }

  // ---- v5.3.0 one-click mission control ----------------------------------

  function repaintControl() {
    if (bodyEl) paint();
    if (stageActive) renderStageMissions(state.missions || []);
  }

  function applyControlResult(id, action, data) {
    var fallback = action === "stop" ? "stopped" : (action === "pause" ? "paused" : "active");
    var status = String((data && data.status) || (data && data.mission && data.mission.status) || fallback);
    var list = state.missions || [];
    for (var i = 0; i < list.length; i++) {
      var row = list[i];
      if (!row || String(row.id || "") !== id) continue;
      if (data && data.mission && typeof data.mission === "object") {
        for (var k in data.mission) {
          if (Object.prototype.hasOwnProperty.call(data.mission, k)) row[k] = data.mission[k];
        }
      }
      row.status = status;
      break;
    }
    if (state.detail && String(state.detail.id || "") === id) {
      state.detail.status = status;
      if (data && data.status_reason != null) state.detail.status_reason = data.status_reason;
    }
    return status;
  }

  function showActionError(action, errMsg) {
    var detailText = String(errMsg == null ? "" : errMsg).trim();
    if (!detailText) detailText = tt("atelier.action.unknownError");
    detailText = clip(detailText, 240);
    var msg;
    if (action === "stop") msg = tt("atelier.action.stopFailed", { err: detailText });
    else if (action === "pause") msg = tt("atelier.action.pauseFailed", { err: detailText });
    else msg = tt("atelier.action.resumeFailed", { err: detailText });
    var shown = false;
    try {
      if (typeof showError === "function") { showError(msg); shown = true; }
    } catch (e) { /* fall through */ }
    if (!shown) {
      try {
        if (typeof showToast === "function") { showToast(msg, 6000, true); shown = true; }
      } catch (e2) { /* ignore */ }
    }
    if (!shown) {
      try { if (typeof console !== "undefined" && console.warn) console.warn(msg); } catch (e3) { /* ignore */ }
    }
    return msg;
  }

  function finishControl(id) {
    delete state.controlPending[id];
    repaintControl();
  }

  // One click on Stop / Pause / Resume: mark the mission pending, POST the
  // action, apply the returned status immediately, then refresh from the
  // ledger. A failure clears pending and raises a visible error toast.
  function missionAction(id, action) {
    id = String(id || "");
    action = String(action || "");
    if (!id || !action) return Promise.resolve();
    if (action !== "stop" && action !== "pause" && action !== "resume") return Promise.resolve();
    if (state.controlPending[id]) return Promise.resolve();
    state.controlPending[id] = action;
    repaintControl();
    if (!hasFetch()) {
      finishControl(id);
      showActionError(action, "fetch unavailable");
      return Promise.resolve();
    }
    return request("/api/atelier/mission/" + action, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ id: id })
    }).then(function (data) {
      if (!data || data.ok === false) {
        finishControl(id);
        showActionError(action, errorTextOf(data, null));
        return;
      }
      applyControlResult(id, action, data);
      delete state.controlPending[id];
      repaintControl();
      // Pull the authoritative ledger state after the immediate local update.
      var more = [];
      if (stageActive && !(isVisible() && state.view === "list")) more.push(loadStageMissions());
      if (isVisible()) {
        if (state.view === "detail" && state.selectedId) more.push(loadDetail(state.selectedId, true));
        else more.push(loadList());
      } else {
        more.push(probe());
      }
      return Promise.all(more);
    }).catch(function (err) {
      finishControl(id);
      showActionError(action, errorTextOf(null, err));
    });
  }

  function probe() {
    if (!hasFetch()) { updateToggle(); return Promise.resolve(); }
    return request("/api/atelier/missions").then(function (data) {
      if (data && data.ok !== false && Array.isArray(data.missions)) {
        state.probed = true;
        state.missions = data.missions;
      }
      updateToggle();
    }).catch(function () {
      updateToggle();
    });
  }

  // ---- open / close / navigation -----------------------------------------

  function isVisible() {
    return !!panel && !panel.classList.contains("hidden");
  }

  function showPanel() {
    if (!panel) return;
    panel.classList.remove("hidden");
    panel.setAttribute("aria-hidden", "false");
    if (document.body && document.body.classList) document.body.classList.add("atelier-open");
    if (toggleEl) toggleEl.setAttribute("aria-expanded", "true");
  }

  function closePanel() {
    if (!panel) return;
    panel.classList.add("hidden");
    panel.setAttribute("aria-hidden", "true");
    if (document.body && document.body.classList) document.body.classList.remove("atelier-open");
    if (toggleEl) toggleEl.setAttribute("aria-expanded", "false");
  }

  function open() {
    return enterAtelierStage({ drawer: "open", focusComposer: false });
  }

  function togglePanel() {
    if (isVisible()) { closePanel(); return Promise.resolve(); }
    return open();
  }

  function selectMission(id) {
    if (!id) return Promise.resolve();
    var pending = loadDetail(id);
    // Keep the main-stage mission list highlight on the selected mission.
    if (stageActive) renderStageMissions(state.missions || []);
    return pending;
  }

  function backToList() {
    state.detail = null;
    state.error = "";
    state.errorDetail = "";
    return loadList();
  }

  function refresh() {
    if (isVisible()) {
      return (state.view === "detail" && state.selectedId) ? loadDetail(state.selectedId) : loadList();
    }
    return probe();
  }

  // The toggle is hidden until there is something to show: a non-empty
  // mission list, or an attached app-server stream. In tests / static pages
  // where the API is absent the probe fails quietly and the button stays out
  // of the way.
  function appServerMode() {
    try {
      return !!(window.AppServer && typeof window.AppServer.state === "function");
    } catch (e) {
      return false;
    }
  }

  function updateToggle() {
    if (!toggleEl) return;
    var show = state.missions.length > 0 || appServerMode();
    toggleEl.classList.toggle("hidden", !show);
  }

  function relang() {
    if (isVisible()) paint();
    updateToggle();
  }

  function onKeydown(e) {
    if (!e) return;
    // IME composition: Enter/Escape belong to the candidate window, never to
    // the mission panel (same guard as every other GUI keydown handler).
    if (e.isComposing || e.keyCode === 229) return;
    var key = e.key || e.code || "";
    if (key === "Escape" || key === "Esc" || e.keyCode === 27) {
      if (isVisible()) {
        closePanel();
        if (typeof e.preventDefault === "function") e.preventDefault();
      }
    }
  }

  function init() {
    panel = byId("atelier-panel");
    bodyEl = byId("atelier-body");
    toggleEl = byId("atelier-missions-toggle");
    if (!panel || !bodyEl) return;
    if (bound) return;
    bound = true;
    if (toggleEl) {
      toggleEl.addEventListener("click", function (e) {
        if (e && typeof e.stopPropagation === "function") e.stopPropagation();
        togglePanel();
      });
    }
    var panelNewBtn = byId("atelier-panel-new");
    if (panelNewBtn) panelNewBtn.addEventListener("click", function () {
      enterAtelierStage({ drawer: false, focusComposer: true });
    });
    var stageNewBtn = byId("atelier-stage-new-btn");
    if (stageNewBtn) stageNewBtn.addEventListener("click", function () {
      enterAtelierStage({ drawer: false, focusComposer: true });
    });
    var stageFocusBtn = byId("atelier-stage-focus-btn");
    if (stageFocusBtn) stageFocusBtn.addEventListener("click", function () { focusStageInput(); });
    var stageLedgerBtn = byId("atelier-stage-ledger-btn");
    if (stageLedgerBtn) stageLedgerBtn.addEventListener("click", function () { openDrawerPanel(); });
    var stageExitBtn = byId("atelier-stage-exit-btn");
    if (stageExitBtn) stageExitBtn.addEventListener("click", function () { leaveAtelierStage(); });
    var sendBtnStage = byId("send-btn");
    if (sendBtnStage) sendBtnStage.addEventListener("click", function () { if (stageActive) leaveAtelierStage(); });
    var refreshBtn = byId("atelier-refresh");
    if (refreshBtn) refreshBtn.addEventListener("click", function () { refresh(); });
    var closeBtn = byId("atelier-close");
    if (closeBtn) closeBtn.addEventListener("click", function () { closePanel(); });
    if (typeof document.addEventListener === "function") {
      document.addEventListener("keydown", function (e) {
        // Shared IME guard (ime_guard.js): composition keys belong to the
        // candidate window, never to the mission panel.
        if (typeof isImeEvent === "function" ? isImeEvent(e) : (e && (e.isComposing || e.keyCode === 229))) return;
        onKeydown(e);
      });
      document.addEventListener("close:langchange", relang);
      document.addEventListener("close:langchange", function () {
        if (stageActive) {
          paintStageStatic();
          renderStageMissions(state.missions || []);
        }
      });
    }
    probe();
  }


  // ---- main-stage Atelier workspace (v5.2.0) -------------------------------
  // Entering Atelier must move the MAIN STAGE into an explicit Atelier view,
  // never leave "Hi, I'm Close Agent" sitting alone on the main screen.
  var stageActive = false;
  var stageSaved = null;
  var stageReqSeq = 0;

  function hasClass(el, cls) {
    return !!(el && el.classList && el.classList.contains(cls));
  }
  function setHiddenNode(el, hide) {
    if (!el || !el.classList) return;
    if (hide) el.classList.add("hidden"); else el.classList.remove("hidden");
  }

  function focusStageInput() {
    var inp = byId("task-input");
    if (inp && typeof inp.focus === "function") {
      try { inp.focus(); } catch (e) { /* ignore */ }
    }
  }

  function paintStageStatic() {
    var map = {
      "atelier-stage-greet": "atelier.stage.greeting",
      "atelier-stage-subtitle": "atelier.stage.subtitle",
      "atelier-stage-new-btn": "atelier.stage.newBtn",
      "atelier-stage-ledger-btn": "atelier.stage.openLedger",
      "atelier-stage-exit-btn": "atelier.stage.backChat",
      "atelier-stage-form-title": "atelier.stage.formTitle",
      "atelier-stage-form-desc": "atelier.stage.formDesc",
      "atelier-stage-focus-btn": "atelier.stage.focusComposer",
      "atelier-stage-list-title": "atelier.title",
      "atelier-stage-eyebrow": "atelier.stage.eyebrow",
      "atelier-stage-list-sub": "atelier.stage.listSub",
      "atelier-head-sub": "atelier.panel.sub",
      "atelier-panel-new": "atelier.stage.newShort"
    };
    for (var id in map) {
      if (Object.prototype.hasOwnProperty.call(map, id)) {
        var n = byId(id);
        if (n) n.textContent = tt(map[id]);
      }
    }
    if (stageActive) {
      var title = byId("chat-title");
      if (title) { title.textContent = tt("atelier.stage.title"); }
      var inp = byId("task-input");
      if (inp) { var ph = tt("atelier.stage.placeholder"); inp.placeholder = ph; if (inp.setAttribute) inp.setAttribute("placeholder", ph); }
    }
  }

  function renderStageMissions(missions) {
    var host = byId("atelier-stage-missions");
    var list = Array.isArray(missions) ? missions : [];
    var count = byId("atelier-stage-count");
    if (count) count.textContent = list.length ? String(list.length) : "";
    if (!host) return;
    renderList(host, list, {
      selectedId: state.view === "detail" ? state.selectedId : "",
      onAction: missionAction,
      pending: state.controlPending,
      onSelect: function (id) {
        // v5.3.0: open the ledger WITHOUT reloading it as a list. The old
        // order called openDrawerPanel(), whose loadList() bumped state.seq
        // and reset the view, silently cancelling the detail request, so
        // clicking a mission card on the stage never showed that mission.
        showPanel();
        selectMission(id);
      }
    });
  }

  function loadStageMissions() {
    var seq = ++stageReqSeq;
    renderStageMissions(state.missions || []);
    if (!hasFetch()) return Promise.resolve();
    return request("/api/atelier/missions").then(function (data) {
      if (seq !== stageReqSeq) return;
      if (data && data.ok !== false && Array.isArray(data.missions)) {
        state.missions = data.missions;
        state.probed = true;
        updateToggle();
        if (stageActive) renderStageMissions(state.missions);
      }
    }).catch(function () { /* stage hero stays usable even if list load fails */ });
  }

  function openDrawerPanel() {
    showPanel();
    return loadList();
  }

  function enterAtelierStage(opts) {
    opts = opts || {};
    var body = document.body || null;
    if (!stageActive) {
      var stage = byId("stage");
      var emptyA = byId("empty-state-a");
      var dialogue = byId("dialogue");
      var tail = byId("welcome-tail");
      var titleEl = byId("chat-title");
      var brand = (document.querySelector) ? document.querySelector(".brand-mark") : null;
      var inp = byId("task-input");
      stageSaved = {
        emptyAHidden: hasClass(emptyA, "hidden"),
        dialogueHidden: hasClass(dialogue, "hidden"),
        tailHidden: hasClass(tail, "hidden"),
        stageIsEmpty: hasClass(stage, "is-empty"),
        titleI18n: titleEl && titleEl.getAttribute ? titleEl.getAttribute("data-i18n") : null,
        brandText: brand ? brand.textContent : "",
        placeholder: inp ? ((inp.placeholder != null && inp.placeholder !== "") ? inp.placeholder : (inp.getAttribute ? inp.getAttribute("placeholder") : "")) : ""
      };
    }
    stageActive = true;
    if (body && body.classList) {
      body.classList.add("atelier-stage-mode");
      if (body.setAttribute) body.setAttribute("data-workspace-mode", "atelier");
    }
    var stageEl = byId("stage");
    if (stageEl) {
      if (stageEl.classList) stageEl.classList.add("is-empty");
      if (stageEl.setAttribute) stageEl.setAttribute("data-stage-mode", "atelier");
    }
    // Hide the generic Normal empty greeting (and message flow) while the
    // Atelier workspace owns the main stage.
    setHiddenNode(byId("empty-state-a"), true);
    setHiddenNode(byId("dialogue"), true);
    setHiddenNode(byId("welcome-tail"), true);
    var view = byId("atelier-stage");
    setHiddenNode(view, false);
    if (view && view.setAttribute) view.setAttribute("aria-hidden", "false");

    var titleEl = byId("chat-title");
    if (titleEl) {
      if (titleEl.setAttribute) titleEl.setAttribute("data-i18n", "atelier.stage.title");
      titleEl.textContent = tt("atelier.stage.title");
    }
    var brandEl = (document.querySelector) ? document.querySelector(".brand-mark") : null;
    if (brandEl) brandEl.textContent = "Atelier";

    paintStageStatic();

    if (opts.drawer === "open" || opts.drawer === undefined) {
      openDrawerPanel();
    } else {
      closePanel();
    }
    if (opts.focusComposer !== false) focusStageInput();
    return loadStageMissions();
  }

  function leaveAtelierStage() {
    if (!stageActive) return;
    stageActive = false;
    stageReqSeq += 1;
    var body = document.body || null;
    if (body && body.classList) {
      body.classList.remove("atelier-stage-mode");
      if (body.removeAttribute) body.removeAttribute("data-workspace-mode");
    }
    var stageEl = byId("stage");
    if (stageEl) {
      if (stageEl.setAttribute) stageEl.setAttribute("data-stage-mode", "chat");
      if (stageSaved && stageEl.classList) {
        if (stageSaved.stageIsEmpty) stageEl.classList.add("is-empty");
        else stageEl.classList.remove("is-empty");
      }
    }
    if (stageSaved) {
      setHiddenNode(byId("empty-state-a"), stageSaved.emptyAHidden);
      setHiddenNode(byId("dialogue"), stageSaved.dialogueHidden);
      setHiddenNode(byId("welcome-tail"), stageSaved.tailHidden);
      var titleEl = byId("chat-title");
      if (titleEl && titleEl.setAttribute && titleEl.removeAttribute) {
        if (stageSaved.titleI18n) titleEl.setAttribute("data-i18n", stageSaved.titleI18n);
        else titleEl.removeAttribute("data-i18n");
      }
      var brandEl = (document.querySelector) ? document.querySelector(".brand-mark") : null;
      if (brandEl) brandEl.textContent = stageSaved.brandText || "Close Agent";
      var inp = byId("task-input");
      if (inp) { inp.placeholder = stageSaved.placeholder || ""; if (inp.setAttribute) inp.setAttribute("placeholder", stageSaved.placeholder || ""); }
    }
    var view = byId("atelier-stage");
    setHiddenNode(view, true);
    if (view && view.setAttribute) view.setAttribute("aria-hidden", "true");
    stageSaved = null;
  }

  var CloseMissions = {
    renderList: renderList,
    renderDetail: renderDetail,
    control: missionAction,
    open: open,
    close: closePanel,
    toggle: togglePanel,
    refresh: refresh,
    select: selectMission,
    back: backToList,
    relang: relang,
    isOpen: isVisible,
    init: init,
    enterAtelierStage: enterAtelierStage,
    leaveAtelierStage: leaveAtelierStage,
    isStageActive: function () { return stageActive; },
    openDrawer: openDrawerPanel,
    state: function () { return state; }
  };
  // Same dual export as activity.js: the real browser global is window, while
  // the VM test harness runs the script with globalThis as the root.
  var root = (typeof globalThis !== "undefined" && globalThis)
    || (typeof self !== "undefined" && self)
    || (typeof window !== "undefined" && window)
    || this;
  root.CloseMissions = CloseMissions;
  try {
    if (typeof window !== "undefined" && window && window !== root) window.CloseMissions = CloseMissions;
  } catch (eW) { /* ignore */ }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
