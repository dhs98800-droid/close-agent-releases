// automation.js — v3.1.2 durable automation panel (schedules, goals, team
// tasks, workflows + ralph, webhooks + notifications).
//
// One new file on purpose: the five client slices stay under the 4000-line
// budget. Everything is built with DOM APIs / textContent (no user text ever
// passes through HTML parsing). The panel talks to the authenticated /api/schedule,
// /api/goal, /api/team, /api/workflows and /api/webhooks routes — the same
// durable stores the CLI and the model tools use.
(function () {
  "use strict";

  var PANEL_ID = "automation-panel";
  var open = false;
  var activeTab = "schedules";
  var data = { schedules: [], goal: null, team: [], definitions: [], runs: [], rules: [], notifications: [], unread: 0 };
  var seenNoticeIds = {};
  var firstNoticePoll = true;
  var pollTimer = null;
  var noticeTimer = null;
  var selectedScheduleId = null;
  var scheduleHistory = [];

  function sid() {
    try {
      if (typeof currentSessionId !== "undefined" && currentSessionId) return String(currentSessionId);
    } catch (e) {}
    try {
      if (window.CloseAutomation && window.CloseAutomation.sessionOverride) return String(window.CloseAutomation.sessionOverride);
    } catch (e2) {}
    return "default";
  }

  function toast(msg, err) {
    if (typeof showToast === "function") {
      try { showToast(msg, 3500, !!err); return; } catch (e) {}
    }
    var t = document.getElementById("automation-toast");
    if (!t) {
      t = document.createElement("div");
      t.id = "automation-toast";
      t.className = "toast";
      t.style.left = "50%";
      t.style.right = "auto";
      t.style.transform = "translateX(-50%)";
      document.body.appendChild(t);
    }
    t.classList.toggle("err", !!err);
    t.textContent = msg;
    t.classList.remove("hidden");
    clearTimeout(t._timer);
    t._timer = setTimeout(function () { t.classList.add("hidden"); }, 3500);
  }

  function api(path, opts) {
    var o = opts || {};
    var headers = Object.assign({ "Content-Type": "application/json" }, o.headers || {});
    return fetch(apiUrl(path), {
      method: o.method || "GET",
      headers: headers,
      body: o.body === undefined ? undefined : JSON.stringify(o.body)
    }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (j) {
        if (!r.ok) throw new Error(j.message || j.error || ("HTTP " + r.status));
        return j;
      });
    });
  }

  function el(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = String(text);
    return n;
  }

  function clear(node) { while (node && node.firstChild) node.removeChild(node.firstChild); }

  function button(label, cls, fn) {
    var b = el("button", "auto-btn" + (cls ? " " + cls : ""), label);
    b.type = "button";
    b.addEventListener("click", function (ev) { ev.preventDefault(); Promise.resolve(fn(ev)).catch(function (e) { toast(String(e.message || e), true); }); });
    return b;
  }

  function field(label, input) {
    var wrap = el("label", "auto-field");
    wrap.appendChild(el("span", "auto-field-label", label));
    wrap.appendChild(input);
    return wrap;
  }

  function input(type, placeholder, value) {
    var i = el("input", "auto-input");
    i.type = type || "text";
    if (placeholder) i.placeholder = placeholder;
    if (value !== undefined) i.value = value;
    return i;
  }

  function textarea(placeholder, value) {
    var t = el("textarea", "auto-input auto-textarea");
    t.rows = 2;
    if (placeholder) t.placeholder = placeholder;
    if (value !== undefined) t.value = value;
    return t;
  }

  function select(options) {
    var s = el("select", "auto-input");
    options.forEach(function (o) {
      var opt = el("option", null, o[1]);
      opt.value = o[0];
      s.appendChild(opt);
    });
    return s;
  }

  function injectCss() {
    if (document.getElementById("automation-css")) return;
    var style = document.createElement("style");
    style.id = "automation-css";
    style.textContent = [
      "#" + PANEL_ID + "{position:fixed;top:0;right:0;bottom:0;width:min(560px,96vw);z-index:90;display:none;flex-direction:column;background:var(--paper);color:var(--ink);border-left:1px solid var(--edge);box-shadow:var(--shadow-lg);font-size:12px}",
      "#" + PANEL_ID + ".open{display:flex}",
      ".auto-head{display:flex;align-items:center;gap:var(--s8);padding:var(--s12) var(--s16);border-bottom:1px solid var(--edge)}",
      ".auto-title{font-size:14px;font-weight:600;letter-spacing:-0.01em;flex:1}",
      ".auto-tabs{display:flex;gap:var(--s6);padding:var(--s8) var(--s16);border-bottom:1px solid var(--edge);flex-wrap:wrap}",
      ".auto-tab{border:none;background:transparent;color:var(--muted);padding:4px 10px;border-radius:var(--r-pill);font-size:12px;cursor:pointer}",
      ".auto-tab:hover{color:var(--ink);background:var(--tint)}",
      ".auto-tab.active{background:var(--accent-tint);color:var(--accent-ink);font-weight:600}",
      ".auto-body{flex:1;overflow:auto;padding:var(--s14) var(--s16) var(--s20)}",
      ".auto-card{border:1px solid var(--edge);border-radius:var(--r-card);padding:var(--s10) var(--s12);margin-bottom:var(--s8);background:var(--paper-raised)}",
      ".auto-card-head{display:flex;align-items:center;gap:var(--s6);margin-bottom:3px;flex-wrap:wrap}",
      ".auto-card-title{font-weight:600;flex:1;word-break:break-word}",
      ".auto-badge{font-size:10px;padding:1px 7px;border-radius:var(--r-pill);background:var(--tint);border:1px solid var(--edge);color:var(--muted)}",
      ".auto-badge.ok{color:var(--ok)}",
      ".auto-badge.warn{color:var(--warn)}",
      ".auto-badge.err{color:var(--err)}",
      ".auto-meta{color:var(--muted);font-size:11px;line-height:1.45;word-break:break-word}",
      ".auto-actions{display:flex;gap:var(--s6);flex-wrap:wrap;margin-top:var(--s6)}",
      ".auto-btn{border:1px solid var(--line);background:transparent;color:var(--secondary);border-radius:var(--r-ctl);padding:4px 10px;font-size:11px;cursor:pointer}",
      ".auto-btn:hover{background:var(--tint);color:var(--ink)}",
      ".auto-btn:focus-visible{outline:2px solid var(--accent);outline-offset:1px}",
      ".auto-btn.primary{background:var(--accent);color:var(--paper);border-color:var(--accent)}",
      ".auto-btn.danger{color:var(--err)}",
      ".auto-form{border:1px dashed var(--line);border-radius:var(--r-card);padding:var(--s10);margin-bottom:var(--s10);display:flex;flex-direction:column;gap:var(--s6)}",
      ".auto-field{display:flex;flex-direction:column;gap:2px}",
      ".auto-field-label{font-size:10px;color:var(--muted)}",
      ".auto-input{border:1px solid var(--rule);border-radius:var(--r-ctl);padding:5px 7px;font-size:12px;background:var(--paper);color:var(--ink);font-family:inherit}",
      ".auto-input:focus{outline:none;border-color:var(--accent)}",
      ".auto-textarea{resize:vertical;min-height:46px}",
      ".auto-row{display:flex;gap:var(--s6)}",
      ".auto-row>*{flex:1;min-width:0}",
      ".auto-section{font-size:11px;font-weight:600;color:var(--muted);margin:var(--s10) 0 var(--s6)}",
      ".auto-unread{background:var(--accent);color:var(--paper);border-radius:var(--r-pill);font-size:9px;padding:0 5px;margin-left:4px}",
      ".auto-empty{color:var(--muted);padding:var(--s8) 2px}",
      "#automation-btn{position:relative}"
    ].join("\n");
    document.head.appendChild(style);
  }

  function ensurePanel() {
    var panel = document.getElementById(PANEL_ID);
    if (panel) return panel;
    panel = el("aside");
    panel.id = PANEL_ID;
    panel.setAttribute("role", "region");
    panel.setAttribute("aria-label", t("auto.t0"));
    var head = el("div", "auto-head");
    head.appendChild(el("span", "auto-title", t("auto.t1")));
    head.appendChild(button(t("auto.t2"), "", function () { return refreshAll(); }));
    var closeBtn = el("button", "auto-btn", "✕");
    closeBtn.type = "button";
    closeBtn.title = t("auto.t3");
    closeBtn.addEventListener("click", close);
    head.appendChild(closeBtn);
    panel.appendChild(head);
    var tabs = el("div", "auto-tabs");
    [["schedules", t("auto.t4")], ["goal", t("auto.t5")], ["team", t("auto.t6")], ["workflows", t("auto.t7")], ["webhooks", t("auto.t8")]].forEach(function (pair) {
      var b = el("button", "auto-tab", pair[1]);
      b.type = "button";
      b.dataset.tab = pair[0];
      b.addEventListener("click", function () { activeTab = pair[0]; renderPanel(); refreshAll(); });
      tabs.appendChild(b);
    });
    panel.appendChild(tabs);
    var body = el("div", "auto-body");
    body.id = "auto-body";
    panel.appendChild(body);
    document.body.appendChild(panel);
    return panel;
  }

  function renderPanel() {
    var panel = ensurePanel();
    panel.classList.toggle("open", open);
    var tabs = panel.querySelectorAll(".auto-tab");
    Array.prototype.forEach.call(tabs, function (t) {
      t.classList.toggle("active", t.dataset.tab === activeTab);
    });
    var body = document.getElementById("auto-body");
    if (!body) return;
    clear(body);
    if (activeTab === "schedules") renderSchedules(body);
    else if (activeTab === "goal") renderGoal(body);
    else if (activeTab === "team") renderTeam(body);
    else if (activeTab === "workflows") renderWorkflows(body);
    else renderWebhooks(body);
  }

  // ------------------------------------------------------------------ schedules

  function renderSchedules(body) {
    var form = el("div", "auto-form");
    form.appendChild(el("div", "auto-section", t("auto.t9")));
    var fTitle = input("text", t("auto.t10"));
    var fPrompt = textarea(t("auto.t11"));
    var fKind = select([["after", t("auto.t12")], ["every", t("auto.t13")], ["rrule", "RRULE"], ["cron", "Cron"], ["daily", t("auto.t14")], ["weekly", t("auto.t15")]]);
    var fA = input("text", "after/every seconds", "60");
    var fB = textarea("DTSTART;TZID=UTC:20261216T090000\nRRULE:FREQ=DAILY;INTERVAL=1", "");
    var fC = input("text", "cron: */15 9 * * *  |  time: 09:00", "");
    var fTz = input("text", "UTC / Asia/Shanghai", "UTC");
    var fDays = input("text", "1,3,5 (Mon=1)", "");
    var fTarget = select([["this_session", t("auto.t16")], ["new_once", t("auto.t17")], ["new", t("auto.t18")]]);
    var fAField = field(t("auto.t19"), fA);
    var fBField = field("RRULE", fB);
    var fCField = field(t("auto.t20"), fC);
    var fTzField = field(t("auto.t21"), fTz);
    var fDaysField = field(t("auto.t22"), fDays);
    function syncKind() {
      var k = fKind.value;
      fAField.style.display = (k === "after" || k === "every") ? "" : "none";
      fBField.style.display = (k === "rrule") ? "" : "none";
      fCField.style.display = (k === "cron" || k === "daily" || k === "weekly") ? "" : "none";
      fTzField.style.display = (k === "cron" || k === "daily" || k === "weekly") ? "" : "none";
      fDaysField.style.display = (k === "weekly") ? "" : "none";
    }
    fKind.addEventListener("change", syncKind);
    syncKind();
    form.appendChild(field(t("auto.t23"), fTitle));
    form.appendChild(field(t("auto.t24"), fPrompt));
    form.appendChild(field(t("auto.t25"), fKind));
    form.appendChild(fAField);
    form.appendChild(fBField);
    form.appendChild(fCField);
    form.appendChild(fTzField);
    form.appendChild(fDaysField);
    form.appendChild(field(t("auto.t26"), fTarget));
    form.appendChild(button(t("auto.t27"), "primary", function () {
      var timing;
      var k = fKind.value;
      if (k === "after") timing = { kind: "after", after_seconds: parseInt(fA.value, 10) || 0 };
      else if (k === "every") timing = { kind: "every", every_seconds: parseInt(fA.value, 10) || 0 };
      else if (k === "rrule") timing = { kind: "rrule", rrule: fB.value };
      else if (k === "cron") timing = { kind: "cron", expression: fC.value, time_zone: fTz.value };
      else if (k === "daily") timing = { kind: "daily", time: fC.value, time_zone: fTz.value };
      else timing = { kind: "weekly", time: fC.value, time_zone: fTz.value, weekdays: fDays.value.split(",").map(function (x) { return parseInt(x.trim(), 10); }).filter(function (n) { return n >= 1 && n <= 7; }) };
      return api("/api/schedule", { method: "POST", body: { title: fTitle.value, prompt: fPrompt.value, timing: timing, target: fTarget.value, session_id: sid() } }).then(function () {
        toast(t("auto.t28"));
        return refreshAll();
      });
    }));
    body.appendChild(form);

    if (data.schedules.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t29")));
    data.schedules.forEach(function (task) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      head.appendChild(el("span", "auto-badge " + (task.status === "active" ? "ok" : task.status === "paused" ? "warn" : ""), task.status));
      head.appendChild(el("span", "auto-card-title", task.title || task.id));
      card.appendChild(head);
      var meta = el("div", "auto-meta");
      meta.textContent = task.kind + " · " + t("auto.t30") + (task.scheduledAtLocal || task.scheduledAt) + " · " + (task.id || "");
      card.appendChild(meta);
      if (task.prompt) {
        var p = el("div", "auto-meta");
        p.textContent = task.prompt;
        card.appendChild(p);
      }
      if (task.lastError) {
        var e = el("div", "auto-meta");
        e.style.color = "#d70015";
        e.textContent = t("auto.t31") + task.lastError;
        card.appendChild(e);
      }
      var actions = el("div", "auto-actions");
      actions.appendChild(button(t("auto.t32"), "", function () {
        return api("/api/schedule/" + encodeURIComponent(task.id) + "/run", { method: "POST", body: {} }).then(function () {
          toast(t("auto.t33"));
          return refreshAll();
        });
      }));
      actions.appendChild(button(task.status === "active" ? t("auto.t34") : t("auto.t35"), "", function () {
        return api("/api/schedule/" + encodeURIComponent(task.id), { method: "PATCH", body: { active: task.status !== "active", expectedUpdatedAt: task.updatedAt } }).then(function () {
          toast(t("auto.t36"));
          return refreshAll();
        });
      }));
      actions.appendChild(button(t("auto.t37"), "", function () {
        selectedScheduleId = task.id;
        return api("/api/schedule/history?id=" + encodeURIComponent(task.id)).then(function (res) {
          scheduleHistory = res.deliveries || [];
          renderPanel();
        });
      }));
      actions.appendChild(button(t("auto.t38"), "danger", function () {
        if (!window.confirm(t("auto.t39"))) return;
        return api("/api/schedule/" + encodeURIComponent(task.id) + "?expectedUpdatedAt=" + encodeURIComponent(task.updatedAt || ""), { method: "DELETE" }).then(function () {
          toast(t("auto.t40"));
          return refreshAll();
        });
      }));
      card.appendChild(actions);
      if (selectedScheduleId === task.id && scheduleHistory.length > 0) {
        var hist = el("div", "auto-meta");
        hist.style.marginTop = "6px";
        scheduleHistory.slice(0, 8).forEach(function (r) {
          hist.appendChild(el("div", null, r.deliveredAt + " → " + r.targetSessionId + (r.newSession ? t("auto.t41") : "")));
        });
        card.appendChild(hist);
      }
      body.appendChild(card);
    });
  }

  // ----------------------------------------------------------------------- goal

  function renderGoal(body) {
    var g = data.goal;
    var card = el("div", "auto-card");
    if (g) {
      var head = el("div", "auto-card-head");
      head.appendChild(el("span", "auto-badge " + (g.phase === "active" ? "ok" : g.phase === "complete" ? "" : "warn"), g.phase + " · " + g.activation));
      head.appendChild(el("span", "auto-card-title", g.objective));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", t("auto.t42") + g.roundsStarted + "/" + g.maxGoalRounds + " · " + g.id));
      if (g.blockedReason) card.appendChild(el("div", "auto-meta", t("auto.t43") + g.blockedReason.code + " — " + g.blockedReason.message));
      var actions = el("div", "auto-actions");
      if (g.phase === "active") actions.appendChild(button(t("auto.t34"), "", function () { return api("/api/goal/command", { method: "POST", body: { session_id: sid(), command: "pause" } }).then(refreshAll); }));
      else actions.appendChild(button(t("auto.t44"), "primary", function () { return api("/api/goal/command", { method: "POST", body: { session_id: sid(), command: "resume" } }).then(refreshAll); }));
      if (g.phase !== "complete") actions.appendChild(button(t("auto.t45"), "", function () { return api("/api/goal/command", { method: "POST", body: { session_id: sid(), command: "complete" } }).then(refreshAll); }));
      actions.appendChild(button(t("auto.t46"), "danger", function () {
        if (!window.confirm(t("auto.t47"))) return;
        return api("/api/goal/command", { method: "POST", body: { session_id: sid(), command: "clear" } }).then(refreshAll);
      }));
      card.appendChild(actions);
      var editRow = el("div", "auto-form");
      var editObj = textarea(t("auto.t48"), g.objective);
      editRow.appendChild(field(t("auto.t49"), editObj));
      editRow.appendChild(button(t("auto.t50"), "", function () {
        return api("/api/goal/command", { method: "POST", body: { session_id: sid(), command: "edit " + editObj.value } }).then(function () {
          toast(t("auto.t51"));
          return refreshAll();
        });
      }));
      card.appendChild(editRow);
    } else {
      card.appendChild(el("div", "auto-meta", t("auto.t52")));
    }
    body.appendChild(card);

    var form = el("div", "auto-form");
    form.appendChild(el("div", "auto-section", t("auto.t53")));
    var obj = textarea(t("auto.t54"));
    var rounds = input("number", "256", "64");
    form.appendChild(field(t("auto.t55"), obj));
    form.appendChild(field(t("auto.t56"), rounds));
    form.appendChild(button(g && g.phase !== "complete" ? t("auto.t57") : t("auto.t58"), "primary", function () {
      return api("/api/goal", { method: "POST", body: { session_id: sid(), objective: obj.value, max_goal_rounds: parseInt(rounds.value, 10) || 256 } }).then(function () {
        toast(t("auto.t59"));
        return refreshAll();
      });
    }));
    body.appendChild(form);
    body.appendChild(el("div", "auto-meta", t("auto.t60") + sid()));
  }

  // ----------------------------------------------------------------------- team

  function renderTeam(body) {
    var form = el("div", "auto-form");
    form.appendChild(el("div", "auto-section", t("auto.t61")));
    var subject = input("text", t("auto.t62"));
    var desc = textarea(t("auto.t63"));
    var deps = input("text", "task-1,task-2", "");
    var scopes = input("text", "src/a,src/b", "");
    form.appendChild(field(t("auto.t64"), subject));
    form.appendChild(field(t("auto.t65"), desc));
    form.appendChild(field(t("auto.t66"), deps));
    form.appendChild(field(t("auto.t67"), scopes));
    form.appendChild(button(t("auto.t27"), "primary", function () {
      var blocked = deps.value.split(",").map(function (s) { return s.trim(); }).filter(Boolean);
      var sc = scopes.value.split(",").map(function (s) { return s.trim(); }).filter(Boolean);
      return api("/api/team/tasks", { method: "POST", body: { root: sid(), subject: subject.value, description: desc.value, blocked_by: blocked, write_scopes: sc } }).then(function () {
        toast(t("auto.t68"));
        return refreshAll();
      });
    }));
    body.appendChild(form);

    if (data.team.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t69")));
    data.team.forEach(function (t) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      var cls = t.status === "completed" ? "ok" : t.status === "in_progress" ? "warn" : "";
      head.appendChild(el("span", "auto-badge " + cls, t.status));
      head.appendChild(el("span", "auto-card-title", t.subject));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", t.id + " · rev " + t.revision + " · " + t("auto.t70") + (t.owner || "-") + " · " + t("auto.t71") + (t.ready ? "yes" : "no")));
      card.appendChild(el("div", "auto-meta", t.description));
      if (t.blockedBy && t.blockedBy.length) card.appendChild(el("div", "auto-meta", t("auto.t72") + t.blockedBy.join(", ")));
      if (t.writeScopeWarnings && t.writeScopeWarnings.length) card.appendChild(el("div", "auto-meta", "⚠ " + t.writeScopeWarnings.join("; ")));
      var actions = el("div", "auto-actions");
      if (t.status === "pending") {
        actions.appendChild(button(t("auto.t73"), "primary", function () {
          return api("/api/team/tasks/" + encodeURIComponent(t.id) + "/update", { method: "POST", body: { root: sid(), caller: "root", expected_revision: t.revision, action: "claim" } }).then(function () {
            toast(t("auto.t74"));
            return refreshAll();
          });
        }));
      }
      if (t.status === "in_progress") {
        actions.appendChild(button(t("auto.t75"), "primary", function () {
          return api("/api/team/tasks/" + encodeURIComponent(t.id) + "/update", { method: "POST", body: { root: sid(), caller: "root", expected_revision: t.revision, action: "complete" } }).then(function () {
            toast(t("auto.t76"));
            return refreshAll();
          });
        }));
        actions.appendChild(button(t("auto.t77"), "", function () {
          return api("/api/team/tasks/" + encodeURIComponent(t.id) + "/update", { method: "POST", body: { root: sid(), caller: "root", expected_revision: t.revision, action: "release" } }).then(refreshAll);
        }));
      }
      if (t.status === "completed") {
        actions.appendChild(button(t("auto.t78"), "", function () {
          return api("/api/team/tasks/" + encodeURIComponent(t.id) + "/update", { method: "POST", body: { root: sid(), caller: "root", expected_revision: t.revision, action: "reopen" } }).then(refreshAll);
        }));
      }
      actions.appendChild(button(t("auto.t38"), "danger", function () {
        if (!window.confirm(t("auto.t79"))) return;
        return api("/api/team/tasks/" + encodeURIComponent(t.id) + "/update", { method: "POST", body: { root: sid(), caller: "root", expected_revision: t.revision, action: "delete" } }).then(refreshAll);
      }));
      card.appendChild(actions);
      body.appendChild(card);
    });
  }

  // ------------------------------------------------------------------ workflows

  function renderWorkflows(body) {
    var ralph = el("div", "auto-form");
    ralph.appendChild(el("div", "auto-section", "Ralph " + t("auto.t80")));
    var rObj = textarea(t("auto.t81"), "");
    var rMax = input("number", "max rounds", "16");
    ralph.appendChild(field(t("auto.t55"), rObj));
    ralph.appendChild(field(t("auto.t56"), rMax));
    ralph.appendChild(button(t("auto.t82"), "primary", function () {
      toast(t("auto.t83"));
      return api("/api/workflows/ralph", { method: "POST", body: { objective: rObj.value, max_rounds: parseInt(rMax.value, 10) || 16, session_id: sid() } }).then(function (res) {
        var r = res.result || {};
        toast("Ralph: " + (r.status || "done") + " · " + (r.rounds_started || 0) + t("auto.t84"));
        return refreshAll();
      });
    }));
    body.appendChild(ralph);

    var form = el("div", "auto-form");
    form.appendChild(el("div", "auto-section", t("auto.t85")));
    var defText = textarea(t("auto.t86"), "");
    form.appendChild(defText);
    form.appendChild(button(t("auto.t87"), "", function () {
      var parsed;
      try { parsed = JSON.parse(defText.value); } catch (e) { throw new Error(t("auto.t88") + e.message); }
      return api("/api/workflows", { method: "POST", body: parsed }).then(function () {
        toast(t("auto.t89"));
        return refreshAll();
      });
    }));
    body.appendChild(form);

    body.appendChild(el("div", "auto-section", t("auto.t90")));
    if (data.definitions.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t91")));
    data.definitions.forEach(function (d) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      head.appendChild(el("span", "auto-badge" + (d.builtin ? "" : " ok"), d.builtin ? "builtin" : "user"));
      head.appendChild(el("span", "auto-card-title", d.name));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", (d.steps || []).length + t("auto.t92") + (d.description || "")));
      var actions = el("div", "auto-actions");
      actions.appendChild(button(t("auto.t93"), "primary", function () {
        var raw = window.prompt(t("auto.t94"), "{}");
        if (raw === null) return;
        var args;
        try { args = JSON.parse(raw || "{}"); } catch (e) { throw new Error(t("auto.t88") + e.message); }
        toast(t("auto.t95"));
        return api("/api/workflows/" + encodeURIComponent(d.name) + "/run", { method: "POST", body: { args: args, session_id: sid() } }).then(function (res) {
          toast(d.name + ": " + ((res.run && res.run.status) || (res.ok ? "completed" : "failed")));
          return refreshAll();
        });
      }));
      if (!d.builtin) {
        actions.appendChild(button(t("auto.t38"), "danger", function () {
          if (!window.confirm(t("auto.t96"))) return;
          return api("/api/workflows/" + encodeURIComponent(d.name), { method: "DELETE" }).then(refreshAll);
        }));
      }
      card.appendChild(actions);
      body.appendChild(card);
    });

    body.appendChild(el("div", "auto-section", t("auto.t97")));
    if (data.runs.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t98")));
    data.runs.slice(0, 20).forEach(function (r) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      var cls = r.status === "completed" ? "ok" : r.status === "failed" || r.status === "cancelled" ? "err" : "warn";
      head.appendChild(el("span", "auto-badge " + cls, r.status));
      head.appendChild(el("span", "auto-card-title", r.workflow));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", r.id + " · " + t("auto.t99") + r.agents_started + (r.error ? " · " + r.error : "")));
      if (r.result !== null && r.result !== undefined) {
        var res = el("div", "auto-meta");
        res.textContent = JSON.stringify(r.result).slice(0, 400);
        card.appendChild(res);
      }
      body.appendChild(card);
    });
  }

  // ------------------------------------------------------------------- webhooks

  function renderWebhooks(body) {
    var form = el("div", "auto-form");
    form.appendChild(el("div", "auto-section", t("auto.t100")));
    var fName = input("text", t("auto.t101"));
    var fSecret = input("text", t("auto.t102"));
    var fEvent = input("text", t("auto.t103"));
    var fAction = select([["notify", t("auto.t104")], ["create_session", t("auto.t105")], ["chat", t("auto.t106")], ["workflow", t("auto.t107")], ["goal", t("auto.t58")]]);
    var fTitle = input("text", t("auto.t108"));
    var fPrompt = textarea(t("auto.t109"), "");
    var fSession = input("text", t("auto.t110"), "");
    var fWorkflow = input("text", t("auto.t111"), "");
    var fMsg = input("text", t("auto.t112"), "");
    form.appendChild(field(t("auto.t113"), fName));
    form.appendChild(field("Secret", fSecret));
    form.appendChild(field(t("auto.t114"), fEvent));
    form.appendChild(field(t("auto.t115"), fAction));
    form.appendChild(field(t("auto.t116"), fTitle));
    form.appendChild(field(t("auto.t117"), fPrompt));
    form.appendChild(field(t("auto.t118"), fSession));
    form.appendChild(field(t("auto.t119"), fWorkflow));
    form.appendChild(field(t("auto.t120"), fMsg));
    form.appendChild(button(t("auto.t121"), "primary", function () {
      var action;
      var kind = fAction.value;
      if (kind === "notify") action = { kind: "notify", title: fTitle.value, message: fMsg.value || fPrompt.value };
      else if (kind === "create_session") action = { kind: "create_session", title: fTitle.value, prompt: fPrompt.value };
      else if (kind === "chat") action = { kind: "chat", session_id: fSession.value, prompt: fPrompt.value };
      else if (kind === "workflow") action = { kind: "workflow", name: fWorkflow.value, args: {} };
      else action = { kind: "goal", session_id: fSession.value, objective: fPrompt.value };
      return api("/api/webhooks", { method: "POST", body: { name: fName.value, secret: fSecret.value || null, event_filter: fEvent.value || null, action: action } }).then(function (res) {
        toast(t("auto.t122") + ((res.rule && res.rule.id) || ""));
        return refreshAll();
      });
    }));
    body.appendChild(form);

    body.appendChild(el("div", "auto-section", t("auto.t123")));
    if (data.rules.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t124")));
    data.rules.forEach(function (r) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      head.appendChild(el("span", "auto-badge " + (r.enabled ? "ok" : "warn"), r.enabled ? "on" : "off"));
      head.appendChild(el("span", "auto-card-title", r.name));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", r.id + " · " + (r.action && r.action.kind) + " · " + t("auto.t125") + r.triggerCount + (r.hasSecret ? " · signed" : " · open")));
      card.appendChild(el("div", "auto-meta", "POST /hooks/" + r.id));
      var actions = el("div", "auto-actions");
      actions.appendChild(button(t("auto.t126"), "", function () {
        return api("/api/webhooks/" + encodeURIComponent(r.id) + "/test", { method: "POST", body: {} }).then(function (res) {
          toast(t("auto.t127") + ((res.dispatch && res.dispatch.action) || ""));
          return refreshAll();
        });
      }));
      actions.appendChild(button(r.enabled ? t("auto.t128") : t("auto.t129"), "", function () {
        return api("/api/webhooks/" + encodeURIComponent(r.id), { method: "PATCH", body: { enabled: !r.enabled } }).then(refreshAll);
      }));
      actions.appendChild(button(t("auto.t38"), "danger", function () {
        if (!window.confirm(t("auto.t130"))) return;
        return api("/api/webhooks/" + encodeURIComponent(r.id), { method: "DELETE" }).then(refreshAll);
      }));
      card.appendChild(actions);
      body.appendChild(card);
    });

    body.appendChild(el("div", "auto-section", t("auto.t131")));
    if (data.notifications.length > 0) {
      body.appendChild(button(t("auto.t132"), "", function () {
        return api("/api/webhooks/notifications/read", { method: "POST", body: { all: true } }).then(refreshAll);
      }));
    }
    if (data.notifications.length === 0) body.appendChild(el("div", "auto-empty", t("auto.t133")));
    data.notifications.slice(0, 30).forEach(function (n) {
      var card = el("div", "auto-card");
      var head = el("div", "auto-card-head");
      head.appendChild(el("span", "auto-badge " + (n.read ? "" : "warn"), n.read ? t("auto.t134") : t("auto.t135")));
      head.appendChild(el("span", "auto-card-title", n.title));
      card.appendChild(head);
      card.appendChild(el("div", "auto-meta", n.message));
      if (!n.read) {
        var actions = el("div", "auto-actions");
        actions.appendChild(button(t("auto.t136"), "", function () {
          return api("/api/webhooks/notifications/read", { method: "POST", body: { id: n.id } }).then(refreshAll);
        }));
        card.appendChild(actions);
      }
      body.appendChild(card);
    });
  }

  // --------------------------------------------------------------------- data

  function refreshAll() {
    var session = sid();
    var jobs = [];
    jobs.push(api("/api/schedule?limit=50").then(function (res) { data.schedules = res.items || []; }).catch(function () {}));
    jobs.push(api("/api/goal?session=" + encodeURIComponent(session)).then(function (res) { data.goal = res.goal || null; }).catch(function () {}));
    jobs.push(api("/api/team/tasks?root=" + encodeURIComponent(session)).then(function (res) { data.team = res.tasks || []; }).catch(function () {}));
    jobs.push(api("/api/workflows").then(function (res) { data.definitions = res.definitions || []; data.runs = res.runs || []; }).catch(function () {}));
    jobs.push(api("/api/webhooks").then(function (res) { data.rules = res.rules || []; data.notifications = res.notifications || []; data.unread = res.unread || 0; }).catch(function () {}));
    return Promise.all(jobs).then(function () {
      updateButtonBadge();
      if (open) renderPanel();
    });
  }

  function updateButtonBadge() {
    var btn = document.getElementById("automation-btn");
    if (!btn) return;
    var old = btn.querySelector(".auto-unread");
    if (old) old.parentNode.removeChild(old);
    if (data.unread > 0) {
      var b = el("span", "auto-unread", data.unread > 99 ? "99+" : String(data.unread));
      btn.appendChild(b);
    }
  }

  // Webhook notifications poll: updates the top-bar badge and toasts new notices.
  function pollNotifications() {
    if (!API_TOKEN) return;
    api("/api/webhooks/notifications?unread=true&limit=20").then(function (res) {
      var list = res.notifications || [];
      data.unread = res.unread || list.length;
      updateButtonBadge();
      var fresh = [];
      list.forEach(function (n) {
        if (!seenNoticeIds[n.id]) {
          seenNoticeIds[n.id] = true;
          if (!firstNoticePoll) fresh.push(n);
        }
      });
      firstNoticePoll = false;
      if (fresh.length > 0 && !open) {
        toast(t("auto.t137") + fresh[0].title + " — " + fresh[0].message);
      }
    }).catch(function () {});
  }

  // v4.0.0 QA (F2): the drawer's head and tabs are built once in ensurePanel();
  // drop the cached DOM on a language switch so the next render recreates the
  // labels in the new locale.
  function relang() {
    var panel = document.getElementById(PANEL_ID);
    if (panel && panel.parentNode) panel.parentNode.removeChild(panel);
    if (open) renderPanel();
  }

  function openPanel() {
    open = true;
    injectCss();
    ensurePanel();
    renderPanel();
    refreshAll();
    if (!pollTimer) pollTimer = setInterval(function () { if (open) refreshAll(); }, 4000);
    if (!noticeTimer) noticeTimer = setInterval(pollNotifications, 6000);
    pollNotifications();
  }

  function close() {
    open = false;
    var panel = document.getElementById(PANEL_ID);
    if (panel) panel.classList.remove("open");
    if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
  }

  function init() {
    injectCss();
    var btn = document.getElementById("automation-btn");
    if (btn) {
      btn.addEventListener("click", function (ev) {
        ev.preventDefault();
        if (open) close(); else openPanel();
      });
    }
    document.addEventListener("close:langchange", relang);
    document.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      if (e.key === "Escape" && open) close();
    });
    if (API_TOKEN) {
      pollNotifications();
      noticeTimer = setInterval(pollNotifications, 6000);
    }
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();

  window.CloseAutomation = {
    open: openPanel,
    close: close,
    refresh: refreshAll,
    relang: relang,
    tab: function (name) { activeTab = name; if (!open) openPanel(); else renderPanel(); refreshAll(); },
    get state() { return data; },
    sessionOverride: null
  };
})();
