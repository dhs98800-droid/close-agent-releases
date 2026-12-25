// extensions-panel.js — local plugin market + versioned installed extensions:
// search over local index files, install/update/uninstall, enable/disable.
// Everything works offline from local folders; no remote market is contacted.
(function () {
  "use strict";
  var root = null, tabsEl = null, bodyEl = null, noteEl = null, activeTab = "installed";
  var marketState = { query: "", offset: 0, limit: 12, sort: "relevance", total: 0, entries: [], categories: [] };
  function el(tag, cls, text) { var n = document.createElement(tag); if (cls) n.className = cls; if (text !== undefined && text !== null) n.textContent = String(text); return n; }
  function injectStyle() {
    if (document.getElementById("ext-panel-style")) return;
    var st = document.createElement("style");
    st.id = "ext-panel-style";
    st.textContent = [
      "#ext-drawer{position:fixed;top:0;right:0;bottom:0;width:min(620px,96vw);z-index:9997;display:flex;flex-direction:column;background:var(--paper);color:var(--ink);border-left:1px solid var(--edge);box-shadow:var(--shadow-lg)}",
      "#ext-drawer.hidden{display:none}",
      "#ext-drawer .ext-head{display:flex;align-items:center;gap:var(--s8);padding:var(--s12) var(--s16);border-bottom:1px solid var(--edge)}",
      "#ext-drawer .ext-head h2{font-size:14px;font-weight:600;letter-spacing:-0.01em;margin:0;flex:1}",
      ".ext-tabs{display:flex;gap:var(--s6);padding:var(--s8) var(--s16);border-bottom:1px solid var(--edge);flex-wrap:wrap}",
      ".ext-tab{font-size:12px;padding:4px 10px;border-radius:var(--r-pill);border:1px solid var(--line);background:transparent;color:var(--muted);cursor:pointer}",
      ".ext-tab:hover{color:var(--ink);background:var(--tint)}",
      ".ext-tab.active{background:var(--accent-tint);border-color:transparent;color:var(--accent-ink)}",
      "#ext-drawer .ext-body{flex:1;overflow:auto;padding:var(--s14) var(--s16);display:flex;flex-direction:column;gap:var(--s10)}",
      ".ext-card{border:1px solid var(--edge);border-radius:var(--r-card);padding:var(--s10) var(--s12);background:var(--paper-raised)}",
      ".ext-row{display:flex;align-items:center;gap:var(--s6);flex-wrap:wrap}",
      ".ext-name{font-weight:600;font-size:13px}",
      ".ext-badge{font-size:11px;padding:1px 7px;border-radius:var(--r-pill);border:1px solid var(--edge);background:var(--tint);color:var(--muted)}",
      ".ext-meta{font-size:11px;color:var(--muted);margin-top:3px;word-break:break-word}",
      ".ext-btn{font-size:12px;padding:4px 10px;border-radius:var(--r-ctl);border:1px solid var(--line);background:transparent;color:var(--secondary);cursor:pointer}",
      ".ext-btn:hover{background:var(--tint);color:var(--ink)}",
      ".ext-btn:focus-visible{outline:2px solid var(--accent);outline-offset:1px}",
      ".ext-btn.primary{background:var(--accent);border-color:var(--accent);color:var(--paper)}",
      ".ext-input{font-size:12px;padding:6px 8px;border-radius:var(--r-ctl);border:1px solid var(--rule);background:var(--paper);color:var(--ink);flex:1;min-width:0}",
      ".ext-input:focus{outline:none;border-color:var(--accent)}",
      ".ext-note{font-size:12px;color:var(--muted)}"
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
    root = el("div"); root.id = "ext-drawer"; root.className = "hidden";
    var head = el("div", "ext-head");
    head.appendChild(el("h2", null, t("ext.title")));
    var close = el("button", "ext-btn", t("mcp.close")); close.onclick = function () { root.classList.add("hidden"); };
    head.appendChild(close);
    tabsEl = el("div", "ext-tabs");
    [["installed", t("ext.tab.installed")], ["market", t("ext.tab.market")], ["sources", t("ext.tab.sources")]].forEach(function (tab) {
      var b = el("button", "ext-tab" + (tab[0] === activeTab ? " active" : ""), tab[1]);
      b.onclick = function () { activeTab = tab[0]; Array.prototype.forEach.call(tabsEl.children, function (c) { c.classList.remove("active"); }); b.classList.add("active"); refresh(); };
      tabsEl.appendChild(b);
    });
    bodyEl = el("div", "ext-body");
    noteEl = el("div", "ext-note", "");
    bodyEl.appendChild(noteEl);
    root.appendChild(head); root.appendChild(tabsEl); root.appendChild(bodyEl);
    document.body.appendChild(root);
    root.addEventListener("click", function (e) { if (e.target === root) root.classList.add("hidden"); });
    return root;
  }
  function refresh() {
    build();
    if (activeTab === "installed") loadInstalled();
    else if (activeTab === "market") loadMarket();
    else loadSources();
  }
  function clear() { Array.prototype.slice.call(bodyEl.children).forEach(function (c) { if (c !== noteEl) bodyEl.removeChild(c); }); }
  function btn(label, cls, fn) { var b = el("button", "ext-btn" + (cls ? " " + cls : ""), label); b.type = "button"; b.onclick = function (ev) { ev.stopPropagation(); fn(); }; return b; }
  function loadInstalled() {
    clear(); noteEl.textContent = t("ext.loadingInstalled");
    api("GET", "/api/plugins").then(function (j) {
      if (!j.ok) { noteEl.textContent = j.error || t("ext.err.load"); return; }
      var plugins = j.plugins || [];
      noteEl.textContent = t("ext.installedCount", { n: plugins.length, m: (j.indexes || []).length });
      if (!plugins.length) { bodyEl.appendChild(el("div", "ext-note", t("ext.emptyInstalled"))); return; }
      plugins.forEach(function (p) {
        var card = el("div", "ext-card");
        var row = el("div", "ext-row");
        row.appendChild(el("span", "ext-name", p.name || p.id));
        row.appendChild(el("span", "ext-badge", "v" + p.version));
        row.appendChild(el("span", "ext-badge", p.kind));
        row.appendChild(el("span", "ext-badge", p.enabled ? t("ext.enabled") : t("ext.disabled")));
        if (p.signature_verified) row.appendChild(el("span", "ext-badge", t("ext.sigVerified")));
        card.appendChild(row);
        card.appendChild(el("div", "ext-meta", "id: " + p.id + " · source: " + (p.source || "-") + (p.blake3 ? " · blake3 " + String(p.blake3).slice(0, 12) + "..." : "")));
        var actions = el("div", "ext-row"); actions.style.marginTop = "6px";
        actions.appendChild(btn(p.enabled ? t("ext.disable") : t("ext.enable"), "", function () {
          api("POST", "/api/plugins/" + encodeURIComponent(p.id) + "/toggle", { enabled: !p.enabled }).then(function (r) {
            if (r.ok) { toast(p.enabled ? t("ext.toggledOff", { id: p.id }) : t("ext.toggledOn", { id: p.id }), true); loadInstalled(); } else toast(r.error || t("ext.failed"), false);
          });
        }));
        actions.appendChild(btn(t("ext.checkUpdate"), "", function () {
          api("POST", "/api/plugins/update", { name: p.market_name || p.name || p.id }).then(function (r) {
            if (r.ok) { var res = r.result || {}; toast(((res.updated || []).length ? t("ext.updated") : t("ext.upToDate")), true); loadInstalled(); }
            else toast(r.error || t("ext.updateFailed"), false);
          });
        }));
        actions.appendChild(btn(t("ext.uninstall"), "", function () {
          if (typeof confirm === "function" && !confirm(t("ext.confirmUninstall", { id: p.id }))) return;
          api("POST", "/api/plugins/uninstall", { id: p.id }).then(function (r) {
            if (r.ok) { toast(t("ext.uninstalled", { id: p.id }), true); loadInstalled(); } else toast(r.error || t("ext.uninstallFailed"), false);
          });
        }));
        card.appendChild(actions);
        bodyEl.appendChild(card);
      });
    }).catch(function (e) { noteEl.textContent = String(e); });
  }
  function loadMarket() {
    clear();
    var bar = el("div", "ext-row");
    var input = el("input", "ext-input"); input.placeholder = t("ext.searchPlaceholder"); input.value = marketState.query;
    input.onkeydown = function (e) { if (e.key === "Enter") { marketState.query = input.value.trim(); marketState.offset = 0; loadMarketResults(); } };
    bar.appendChild(input);
    var sort = document.createElement("select"); sort.className = "ext-input"; sort.style.flex = "0 0 auto";
    [["relevance", t("ext.sort.relevance")], ["index", t("ext.sort.index")], ["published", t("ext.sort.published")]].forEach(function (s) { var o = el("option", null, s[1]); o.value = s[0]; sort.appendChild(o); });
    sort.value = marketState.sort; sort.onchange = function () { marketState.sort = sort.value; marketState.offset = 0; loadMarketResults(); };
    bar.appendChild(sort);
    bar.appendChild(btn(t("ext.search"), "primary", function () { marketState.query = input.value.trim(); marketState.offset = 0; loadMarketResults(); }));
    bodyEl.appendChild(bar);
    var results = el("div"); results.id = "ext-market-results"; results.style.display = "flex"; results.style.flexDirection = "column"; results.style.gap = "10px";
    bodyEl.appendChild(results);
    loadMarketResults();
  }
  function loadMarketResults() {
    var results = document.getElementById("ext-market-results");
    if (!results) return;
    results.innerHTML = "";
    noteEl.textContent = t("ext.loadingMarket");
    var q = "/api/plugins/market?limit=" + marketState.limit + "&offset=" + marketState.offset + "&sort=" + encodeURIComponent(marketState.sort) + (marketState.query ? "&query=" + encodeURIComponent(marketState.query) : "");
    api("GET", q).then(function (j) {
      if (!j.ok) { noteEl.textContent = j.error || t("ext.marketFailed"); return; }
      marketState.total = j.total || 0;
      noteEl.textContent = t("ext.marketCount", { total: marketState.total, from: j.offset + 1, to: j.offset + (j.entries || []).length });
      (j.entries || []).forEach(function (e) {
        var card = el("div", "ext-card");
        var row = el("div", "ext-row");
        row.appendChild(el("span", "ext-name", e.title || e.name));
        row.appendChild(el("span", "ext-badge", e.name));
        if (e.default_version) row.appendChild(el("span", "ext-badge", "v" + e.default_version));
        var st = e.installation_status || "not-installed";
        row.appendChild(el("span", "ext-badge", st === "installed" ? t("ext.st.installed") + (e.installed_version ? " v" + e.installed_version : "") : (st === "update-available" ? t("ext.st.update") : (st === "different-version" ? t("ext.st.different") : t("ext.st.notInstalled")))));
        card.appendChild(row);
        if (e.description) card.appendChild(el("div", "ext-meta", e.description));
        var meta = [];
        if (e.author) meta.push(t("ext.author", { v: e.author }));
        if (e.category) meta.push(t("ext.category", { v: e.category }));
        if ((e.labels || []).length) meta.push(t("ext.labels", { v: e.labels.join(", ") }));
        if (meta.length) card.appendChild(el("div", "ext-meta", meta.join(" · ")));
        var actions = el("div", "ext-row"); actions.style.marginTop = "6px";
        actions.appendChild(btn(st === "installed" ? t("ext.reinstall") : (st === "update-available" ? t("ext.upgrade") : t("ext.install")), "primary", function () {
          api("POST", "/api/plugins/install", { source: e.name }).then(function (r) {
            if (r.ok) { toast(t("ext.installedToast", { name: e.name, version: (r.installed && r.installed.record ? r.installed.record.version : "") }), true); loadMarketResults(); }
            else toast(r.error || r.install_error || t("ext.installFailed"), false);
          });
        }));
        actions.appendChild(btn(t("ext.details"), "", function () {
          api("GET", "/api/plugins/market/detail?name=" + encodeURIComponent(e.name)).then(function (r) {
            if (!r.ok) { toast(r.error || t("ext.detailFailed"), false); return; }
            var p = r.plugin || {};
            var lines = [(p.title && (p.title.en || p.title)) || p.name, ""];
            (p.versions || []).forEach(function (v) { lines.push(v.version + "  [" + (v.kind || "manifest") + "]" + (v.yanked ? "  YANKED" : "") + (v.engines && v.engines.close ? "  close " + v.engines.close : "")); if (v.changelog) lines.push("    " + v.changelog); });
            if (typeof alert === "function") alert(lines.join("\n"));
          });
        }));
        card.appendChild(actions);
        results.appendChild(card);
      });
      var pager = el("div", "ext-row");
      if (marketState.offset > 0) pager.appendChild(btn(t("ext.prev"), "", function () { marketState.offset = Math.max(0, marketState.offset - marketState.limit); loadMarketResults(); }));
      if (j.nextOffset !== null && j.nextOffset !== undefined) pager.appendChild(btn(t("ext.next"), "", function () { marketState.offset = j.nextOffset; loadMarketResults(); }));
      bodyEl.appendChild(pager);
    }).catch(function (e) { noteEl.textContent = String(e); });
  }
  function loadSources() {
    clear(); noteEl.textContent = t("ext.loadingSources");
    api("GET", "/api/plugins/sources").then(function (j) {
      if (!j.ok) { noteEl.textContent = j.error || t("ext.err.load"); return; }
      noteEl.textContent = t("ext.sourcesNote");
      var row = el("div", "ext-row");
      var input = el("input", "ext-input"); input.placeholder = "/path/to/index.json";
      row.appendChild(input);
      row.appendChild(btn(t("ext.addSource"), "primary", function () {
        var src = input.value.trim(); if (!src) return;
        api("POST", "/api/plugins/sources", { add: src }).then(function (r) { if (r.ok) { toast(t("ext.addedSource"), true); loadSources(); } else toast(r.error || t("ext.addFailed"), false); });
      }));
      bodyEl.appendChild(row);
      (j.indexes || []).forEach(function (src) {
        var card = el("div", "ext-card");
        var r = el("div", "ext-row");
        r.appendChild(el("span", "ext-meta", src)); r.style.flex = "1";
        r.appendChild(btn(t("ext.remove"), "", function () {
          api("DELETE", "/api/plugins/sources?remove=" + encodeURIComponent(src)).then(function (x) { if (x.ok) { toast(t("ext.removed"), true); loadSources(); } else toast(x.error || t("ext.removeFailed"), false); });
        }));
        card.appendChild(r);
        bodyEl.appendChild(card);
      });
    });
  }
  // v4.0.0 QA (F2): build() caches the drawer; rebuild it when the locale changes.
  function relang() {
    if (!root) return;
    var wasOpen = !root.classList.contains("hidden");
    if (root.parentNode) root.parentNode.removeChild(root);
    root = null; tabsEl = null; bodyEl = null; noteEl = null;
    if (wasOpen) { build(); root.classList.remove("hidden"); refresh(); }
  }
  document.addEventListener("close:langchange", relang);
  window.CloseExtensionsPanel = {
    open: function () { build(); root.classList.remove("hidden"); refresh(); },
    close: function () { if (root) root.classList.add("hidden"); },
    refresh: refresh,
    relang: relang
  };
})();
