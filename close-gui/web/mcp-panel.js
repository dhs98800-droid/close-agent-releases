// mcp-panel.js — local MCP manager drawer: servers, status, per-tool toggles
// and resources. All data comes from /api/mcp/* (auth added by the global
// fetch wrapper in app-core.js). Local servers only.
(function () {
  "use strict";
  var root = null, listEl = null, noteEl = null, formEl = null, resourcesEl = null;
  function el(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = String(text);
    return n;
  }
  function esc(s) {
    return String(s === undefined || s === null ? "" : s)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }
  function injectStyle() {
    if (document.getElementById("mcp-panel-style")) return;
    var st = document.createElement("style");
    st.id = "mcp-panel-style";
    st.textContent = [
      "#mcp-drawer{position:fixed;top:0;right:0;bottom:0;width:min(560px,96vw);z-index:9997;display:flex;flex-direction:column;background:var(--paper);color:var(--ink);border-left:1px solid var(--edge);box-shadow:var(--shadow-lg)}",
      "#mcp-drawer.hidden{display:none}",
      "#mcp-drawer .mcp-head{display:flex;align-items:center;gap:var(--s8);padding:var(--s12) var(--s16);border-bottom:1px solid var(--edge)}",
      "#mcp-drawer .mcp-head h2{font-size:14px;font-weight:600;letter-spacing:-0.01em;margin:0;flex:1}",
      "#mcp-drawer .mcp-body{flex:1;overflow:auto;padding:var(--s14) var(--s16);display:flex;flex-direction:column;gap:var(--s10)}",
      ".mcp-card{border:1px solid var(--edge);border-radius:var(--r-card);padding:var(--s10) var(--s12);background:var(--paper-raised)}",
      ".mcp-row{display:flex;align-items:center;gap:var(--s6);flex-wrap:wrap}",
      ".mcp-name{font-weight:600;font-size:13px}",
      ".mcp-badge{font-size:11px;padding:1px 7px;border-radius:var(--r-pill);border:1px solid var(--edge);background:var(--tint);color:var(--muted)}",
      ".mcp-badge.ok{color:var(--ok)}.mcp-badge.fail{color:var(--err)}.mcp-badge.auth{color:var(--warn)}.mcp-badge.off{color:var(--muted)}",
      ".mcp-meta{font-size:11px;color:var(--muted);word-break:break-all;margin-top:3px}",
      ".mcp-btn{font-size:12px;padding:4px 10px;border-radius:var(--r-ctl);border:1px solid var(--line);background:transparent;color:var(--secondary);cursor:pointer}",
      ".mcp-btn:hover{background:var(--tint);color:var(--ink)}",
      ".mcp-btn:focus-visible{outline:2px solid var(--accent);outline-offset:1px}",
      ".mcp-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--paper)}",
      ".mcp-tools{display:flex;flex-direction:column;gap:3px;margin-top:6px;max-height:180px;overflow:auto}",
      ".mcp-tool{display:flex;gap:6px;align-items:center;font-size:12px}",
      ".mcp-tool code{font-size:11px;opacity:.85}",
      ".mcp-form{display:grid;grid-template-columns:1fr 1fr;gap:var(--s6);border:1px dashed var(--line);border-radius:var(--r-card);padding:var(--s10)}",
      ".mcp-form label{display:flex;flex-direction:column;font-size:11px;gap:2px;color:var(--muted)}",
      ".mcp-form input,.mcp-form select,.mcp-form textarea{font-size:12px;padding:5px 7px;border-radius:var(--r-ctl);border:1px solid var(--rule);background:var(--paper);color:var(--ink)}",
      ".mcp-form input:focus,.mcp-form select:focus,.mcp-form textarea:focus{outline:none;border-color:var(--accent)}",
      ".mcp-form .wide{grid-column:1 / -1}",
      ".mcp-note{font-size:12px;color:var(--muted)}",
      ".mcp-pre{font-size:11px;background:var(--tint);border:1px solid var(--edge);padding:var(--s8);border-radius:var(--r-ctl);max-height:180px;overflow:auto;white-space:pre-wrap}"
    ].join("\n");
    document.head.appendChild(st);
  }
  function api(method, path, body) {
    var opts = { method: method, headers: { "Content-Type": "application/json" } };
    if (body !== undefined) opts.body = JSON.stringify(body);
    return fetch(apiUrl(path), opts).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (j) {
        if (!r.ok && j && j.ok !== false) j = Object.assign({ ok: false, error: "HTTP " + r.status }, j);
        if (j && j.ok === false && !j.error) j.error = "HTTP " + r.status;
        return j;
      });
    });
  }
  function toast(msg, ok) {
    if (typeof showToast === "function") { try { showToast(msg, ok); return; } catch (e) {} }
    if (noteEl) noteEl.textContent = msg;
  }
  function build() {
    if (root) return root;
    injectStyle();
    root = el("div"); root.id = "mcp-drawer"; root.className = "hidden";
    var head = el("div", "mcp-head");
    head.appendChild(el("h2", null, t("mcp.title")));
    var refresh = el("button", "mcp-btn", t("mcp.refresh"));
    refresh.onclick = function () { refreshAll(); };
    var close = el("button", "mcp-btn", t("mcp.close"));
    close.onclick = function () { root.classList.add("hidden"); };
    head.appendChild(refresh); head.appendChild(close);
    var body = el("div", "mcp-body");
    noteEl = el("div", "mcp-note", "");
    listEl = el("div"); listEl.style.display = "flex"; listEl.style.flexDirection = "column"; listEl.style.gap = "10px";
    resourcesEl = el("pre", "mcp-pre"); resourcesEl.style.display = "none";
    formEl = buildForm();
    body.appendChild(noteEl); body.appendChild(listEl); body.appendChild(formEl); body.appendChild(resourcesEl);
    root.appendChild(head); root.appendChild(body);
    document.body.appendChild(root);
    root.addEventListener("click", function (e) { if (e.target === root) root.classList.add("hidden"); });
    return root;
  }
  function buildForm() {
    var form = el("div", "mcp-form");
    var fields = {};
    function field(key, label, tag, wide) {
      var wrap = el("label", wide ? "wide" : null);
      wrap.appendChild(document.createTextNode(label));
      var input = document.createElement(tag || "input");
      if (tag === "textarea") input.rows = 2;
      wrap.appendChild(input);
      form.appendChild(wrap);
      fields[key] = input;
      return input;
    }
    field("name", t("mcp.form.name"), "input");
    var transport = field("transport", t("mcp.form.transport"), "select");
    ["http", "sse", "stdio"].forEach(function (t) { var o = el("option", null, t); o.value = t; transport.appendChild(o); });
    field("url", t("mcp.form.url"), "input");
    field("command", t("mcp.form.command"), "input");
    field("args", t("mcp.form.args"), "textarea");
    field("headers", t("mcp.form.headers"), "textarea");
    field("env", t("mcp.form.env"), "textarea");
    field("timeout_ms", t("mcp.form.timeout"), "input");
    field("cwd", t("mcp.form.cwd"), "input");
    var save = el("button", "mcp-btn primary wide", t("mcp.form.save"));
    save.type = "button";
    save.onclick = function () { saveServer(fields); };
    form.appendChild(save);
    return form;
  }
  function parseKv(text) {
    var out = {};
    String(text || "").split(/\n/).forEach(function (line) {
      var i = line.indexOf("=");
      if (i > 0) out[line.slice(0, i).trim()] = line.slice(i + 1);
    });
    return out;
  }
  function saveServer(f) {
    var transport = f.transport.value;
    var body = { name: f.name.value.trim(), transport: transport };
    if (transport === "stdio") {
      body.command = f.command.value.trim();
      body.args = f.args.value.split(/\n/).map(function (s) { return s.trim(); }).filter(Boolean);
      var env = parseKv(f.env.value); if (Object.keys(env).length) body.env = env;
      if (f.cwd.value.trim()) body.cwd = f.cwd.value.trim();
    } else {
      body.url = f.url.value.trim();
      var headers = parseKv(f.headers.value); if (Object.keys(headers).length) body.headers = headers;
    }
    if (f.timeout_ms.value.trim()) body.timeout_ms = parseInt(f.timeout_ms.value, 10);
    if (!body.name) { toast(t("mcp.err.nameRequired"), false); return; }
    api("POST", "/api/mcp/servers", body).then(function (j) {
      if (j.ok) { toast(t("mcp.saved", { name: body.name }), true); refreshAll(); } else { toast(j.error || t("mcp.err.save"), false); }
    }).catch(function (e) { toast(String(e), false); });
  }
  function refreshAll() {
    build();
    noteEl.textContent = t("mcp.loading");
    api("GET", "/api/mcp/servers?connect=1&timeout_ms=2500").then(function (j) {
      if (!j.ok) { noteEl.textContent = j.error || t("mcp.err.load"); return; }
      var servers = j.servers || [];
      noteEl.textContent = t("mcp.serverCount", { n: servers.length }) + " · " + (j.config_path || "");
      renderServers(servers);
    }).catch(function (e) { noteEl.textContent = String(e); });
  }
  function renderServers(servers) {
    listEl.innerHTML = "";
    if (!servers.length) {
      listEl.appendChild(el("div", "mcp-note", t("mcp.empty")));
      return;
    }
    servers.forEach(function (s) { listEl.appendChild(renderCard(s)); });
  }
  function btn(label, cls, fn) {
    var b = el("button", "mcp-btn" + (cls ? " " + cls : ""), label);
    b.type = "button";
    b.onclick = function (ev) { ev.stopPropagation(); fn(); };
    return b;
  }
  function renderCard(s) {
    var card = el("div", "mcp-card");
    var row = el("div", "mcp-row");
    row.appendChild(el("span", "mcp-name", s.name));
    var phase = s.phase || "configured";
    var badgeCls = phase === "connected" ? "ok" : (phase === "failed" ? "fail" : (phase === "waiting_authorization" ? "auth" : (phase === "disabled" ? "off" : "")));
    row.appendChild(el("span", "mcp-badge " + badgeCls, phase));
    card.appendChild(row);
    // v5.3.1 (T08): a server URL may carry a password and a header/env value
    // is a credential by nature. The URL draws masked with a Reveal control;
    // header and env values are never sent to the page, only their names.
    var meta = el("div", "mcp-meta");
    var metaText = s.transport + " · " + (s.url || s.command || "");
    if (window.CloseLocalUx && CloseLocalUx.fillMaskedText) CloseLocalUx.fillMaskedText(meta, metaText);
    else meta.textContent = metaText;
    card.appendChild(meta);
    var secretNames = [];
    (s.header_names || []).forEach(function (n) { secretNames.push("header " + n); });
    (s.env_names || []).forEach(function (n) { secretNames.push("env " + n); });
    if (secretNames.length) {
      card.appendChild(el("div", "mcp-meta mcp-credentials", t("mcp.credentialsHidden", { names: secretNames.join(", ") })));
    }
    if (s.error) {
      var errLine = el("div", "mcp-meta");
      var errText = t("mcp.error", { err: s.error });
      if (window.CloseLocalUx && CloseLocalUx.fillMaskedText) CloseLocalUx.fillMaskedText(errLine, errText);
      else errLine.textContent = errText;
      card.appendChild(errLine);
    }
    var actions = el("div", "mcp-row"); actions.style.marginTop = "6px";
    actions.appendChild(btn(s.enabled ? t("mcp.disable") : t("mcp.enable"), "", function () {
      api("POST", "/api/mcp/servers/" + encodeURIComponent(s.name) + (s.enabled ? "/disable" : "/enable"), {}).then(function (j) {
        if (j.ok) refreshAll(); else toast(j.error || t("mcp.err.op"), false);
      });
    }));
    actions.appendChild(btn(t("mcp.probe"), "", function () {
      toast(t("mcp.probing", { name: s.name }), true);
      api("POST", "/api/mcp/servers/" + encodeURIComponent(s.name) + "/probe", {}).then(function (j) {
        if (j.ok && j.probe && j.probe.ok) toast(t("mcp.probeOk", { n: (j.probe.tools || []).length }), true);
        else toast(t("mcp.probeFail", { err: (j.probe && j.probe.error) || j.error || "" }), false);
        refreshAll();
      });
    }));
    actions.appendChild(btn(t("mcp.restart"), "", function () {
      api("POST", "/api/mcp/servers/" + encodeURIComponent(s.name) + "/restart", {}).then(function (j) {
        toast(j.ok ? t("mcp.restarted") : t("mcp.restartFail", { err: j.error || "" }), !!j.ok); refreshAll();
      });
    }));
    actions.appendChild(btn(t("mcp.resources"), "", function () {
      api("GET", "/api/mcp/servers/" + encodeURIComponent(s.name) + "/resources").then(function (j) {
        resourcesEl.style.display = "block";
        resourcesEl.textContent = j.ok ? JSON.stringify({ resources: j.resources, resourceTemplates: j.resourceTemplates }, null, 2) : (j.error || t("mcp.err.load"));
      });
    }));
    actions.appendChild(btn(t("mcp.delete"), "", function () {
      if (typeof confirm === "function" && !confirm(t("mcp.confirmDelete", { name: s.name }))) return;
      api("DELETE", "/api/mcp/servers/" + encodeURIComponent(s.name)).then(function (j) {
        toast(j.ok ? t("mcp.deleted") : (j.error || t("mcp.failed")), !!j.ok); refreshAll();
      });
    }));
    card.appendChild(actions);
    var tools = s.tools || [];
    if (tools.length) {
      var list = el("div", "mcp-tools");
      tools.forEach(function (tool) {
        var line = el("label", "mcp-tool");
        var cb = document.createElement("input"); cb.type = "checkbox"; cb.checked = !!tool.enabled; cb.style.width = "auto";
        cb.onchange = function () {
          api("POST", "/api/mcp/servers/" + encodeURIComponent(s.name) + "/tools/" + encodeURIComponent(tool.name) + "/toggle", { enabled: cb.checked })
            .then(function (j) { if (!j.ok) { cb.checked = !cb.checked; toast(j.error || t("mcp.err.toggle"), false); } else { toast(cb.checked ? t("mcp.enabledItem", { name: tool.registered_name }) : t("mcp.disabledItem", { name: tool.registered_name }), true); } });
        };
        line.appendChild(cb);
        var code = document.createElement("code"); code.textContent = tool.registered_name;
        line.appendChild(code);
        var desc = el("span", "mcp-meta", (tool.description || "").split("\n")[0].slice(0, 80));
        line.appendChild(desc);
        list.appendChild(line);
      });
      card.appendChild(list);
    } else if (s.tools_disabled > 0) {
      card.appendChild(el("div", "mcp-meta", t("mcp.toolsDisabled", { n: s.tools_disabled })));
    }
    return card;
  }
  // v4.0.0 QA (F2): build() caches the drawer; rebuild it when the locale changes.
  function relang() {
    if (!root) return;
    var wasOpen = !root.classList.contains("hidden");
    if (root.parentNode) root.parentNode.removeChild(root);
    root = null; listEl = null; noteEl = null; formEl = null; resourcesEl = null;
    if (wasOpen) { build(); root.classList.remove("hidden"); refreshAll(); }
  }
  document.addEventListener("close:langchange", relang);
  window.CloseMcpPanel = {
    open: function () { build(); root.classList.remove("hidden"); refreshAll(); },
    close: function () { if (root) root.classList.add("hidden"); },
    refresh: refreshAll,
    relang: relang
  };
})();
