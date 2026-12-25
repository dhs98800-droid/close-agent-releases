// v3.1.2: long-term memory panel (settings -> Memory).
//
// Renders the same durable MemoryStore the memory_* tools and the CLI use:
// list/filter/search across scopes, add a fact (optional id, tags, scope) and
// delete one. Talks to /api/memory and /api/memory/delete.
(function () {
  "use strict";

  function memText(key, vars) {
    if (typeof window !== "undefined" && typeof window.t === "function") {
      try { return window.t("memory." + key, vars); } catch (e) {}
    }
    if (typeof t === "function") {
      try { return t("memory." + key, vars); } catch (e) {}
    }
    return key;
  }

  function escapeHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function url(path) {
    if (typeof window.apiUrl === "function") return window.apiUrl(path);
    return path;
  }

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  }

  var state = { q: "", scope: "" };

  function root() {
    return document.getElementById("memory-root");
  }

  function renderShell(host) {
    host.innerHTML = "";
    var hero = el("div", "models-hero");
    var heroText = el("div", "models-hero-text");
    heroText.appendChild(el("div", "models-hero-title", memText("title")));
    heroText.appendChild(el("div", "models-hero-sub", memText("subtitle")));
    hero.appendChild(heroText);
    host.appendChild(hero);

    var form = el("div", "settings-card memory-add-card");
    var row1 = el("div", "set-row");
    row1.appendChild(el("div", "set-name", memText("id")));
    var idInput = el("input");
    idInput.type = "text";
    idInput.id = "memory-id-input";
    idInput.placeholder = "build-nextest";
    row1.appendChild(idInput);
    form.appendChild(row1);

    var row2 = el("div", "set-row");
    row2.appendChild(el("div", "set-name", memText("text")));
    var textInput = el("textarea");
    textInput.id = "memory-text-input";
    textInput.rows = 2;
    textInput.placeholder = memText("placeholder");
    row2.appendChild(textInput);
    form.appendChild(row2);

    var row3 = el("div", "set-row");
    row3.appendChild(el("div", "set-name", memText("scope")));
    var scopeSel = document.createElement("select");
    scopeSel.id = "memory-scope-input";
    [["auto", memText("auto")], ["global", memText("global")], ["project", memText("project")], ["session", memText("session")]].forEach(function (pair) {
      var o = document.createElement("option");
      o.value = pair[0];
      o.textContent = pair[1];
      scopeSel.appendChild(o);
    });
    row3.appendChild(scopeSel);
    form.appendChild(row3);

    var row4 = el("div", "set-row");
    row4.appendChild(el("div", "set-name", memText("tags")));
    var tagsInput = el("input");
    tagsInput.type = "text";
    tagsInput.id = "memory-tags-input";
    tagsInput.placeholder = "build, ci";
    row4.appendChild(tagsInput);
    form.appendChild(row4);

    var actions = el("div", "set-row model-save-row");
    var save = el("button", "btn-primary", memText("save"));
    save.id = "memory-save-btn";
    save.type = "button";
    actions.appendChild(save);
    var status = el("div", "set-desc memory-status");
    status.id = "memory-status";
    actions.appendChild(status);
    form.appendChild(actions);
    host.appendChild(form);

    var toolbar = el("div", "memory-toolbar");
    var search = el("input");
    search.type = "search";
    search.id = "memory-search-input";
    search.placeholder = memText("searchPlaceholder");
    search.value = state.q;
    toolbar.appendChild(search);
    var filter = document.createElement("select");
    filter.id = "memory-filter-select";
    [["", memText("all")], ["global", memText("global")], ["project", memText("project")], ["session", memText("session")]].forEach(function (pair) {
      var o = document.createElement("option");
      o.value = pair[0];
      o.textContent = pair[1];
      filter.appendChild(o);
    });
    filter.value = state.scope;
    toolbar.appendChild(filter);
    var reload = el("button", "btn-ghost", memText("search"));
    reload.id = "memory-search-btn";
    reload.type = "button";
    toolbar.appendChild(reload);
    host.appendChild(toolbar);

    var list = el("div", "memory-list");
    list.id = "memory-list";
    host.appendChild(list);

    function runSearch() {
      state.q = search.value.trim();
      state.scope = filter.value;
      refresh();
    }
    search.addEventListener("keydown", function (ev) {
      if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
      if (ev.key === "Enter") {
        ev.preventDefault();
        runSearch();
      }
    });
    filter.addEventListener("change", runSearch);
    reload.addEventListener("click", runSearch);

    save.addEventListener("click", function () {
      var text = textInput.value.trim();
      if (!text) {
        status.textContent = memText("textRequired");
        return;
      }
      var body = {
        text: text,
        id: idInput.value.trim(),
        scope: scopeSel.value,
        tags: tagsInput.value.trim()
      };
      fetch(url("/api/memory"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (!data || data.ok === false) {
          status.textContent = memText("error", { err: (data && (data.message || data.error)) || "save failed" });
          return;
        }
        status.textContent = memText("saved") + " · " + (data.id || "");
        idInput.value = "";
        textInput.value = "";
        tagsInput.value = "";
        refresh();
      }).catch(function (e) {
        status.textContent = memText("error", { err: e && e.message ? e.message : String(e) });
      });
    });
  }

  function renderEntries(host, data) {
    var list = host.querySelector("#memory-list");
    if (!list) {
      renderShell(host);
      list = host.querySelector("#memory-list");
    }
    list.innerHTML = "";
    var entries = (data && data.entries) || [];
    if (!entries.length) {
      list.appendChild(el("div", "set-desc memory-empty", state.q ? memText("none") : memText("empty")));
      return;
    }
    entries.forEach(function (entry) {
      var card = el("div", "settings-card memory-entry");
      card.dataset.id = entry.id;
      var head = el("div", "memory-entry-head");
      head.appendChild(el("span", "memory-entry-id", entry.id));
      var scopeKey = entry.scope && entry.scope.kind === "project"
        ? "project:" + (entry.scope.root || "")
        : entry.scope && entry.scope.kind === "session"
          ? "session:" + (entry.scope.id || "")
          : (entry.scope && entry.scope.kind) || "global";
      head.appendChild(el("span", "memory-entry-scope", scopeKey));
      head.appendChild(el("span", "memory-entry-hits", memText("hits", { n: entry.hits || 0 })));
      var del = el("button", "btn-ghost memory-entry-del", memText("remove"));
      del.type = "button";
      del.addEventListener("click", function () {
        fetch(url("/api/memory/delete"), {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ id: entry.id })
        }).then(function (r) { return r.json(); }).then(function (res) {
          var status = host.querySelector("#memory-status");
          if (status) status.textContent = res && res.removed ? memText("deleted") : memText("error", { err: "not found" });
          refresh();
        });
      });
      head.appendChild(del);
      card.appendChild(head);
      card.appendChild(el("div", "memory-entry-text", entry.text || ""));
      if (entry.tags && entry.tags.length) {
        card.appendChild(el("div", "memory-entry-tags", entry.tags.join(" · ")));
      }
      list.appendChild(card);
    });
  }

  function refresh() {
    var host = root();
    if (!host) return;
    if (!host.querySelector("#memory-list")) renderShell(host);
    var list = host.querySelector("#memory-list");
    if (list) list.innerHTML = "";
    var params = [];
    if (state.q) params.push("q=" + encodeURIComponent(state.q));
    if (state.scope) params.push("scope=" + encodeURIComponent(state.scope));
    var qs = params.length ? "?" + params.join("&") : "";
    fetch(url("/api/memory" + qs)).then(function (r) { return r.json(); }).then(function (data) {
      if (!data || data.ok === false) {
        var status = host.querySelector("#memory-status");
        if (status) status.textContent = memText("error", { err: (data && data.message) || "load failed" });
        return;
      }
      renderEntries(host, data);
    }).catch(function (e) {
      var status = root() && root().querySelector("#memory-status");
      if (status) status.textContent = memText("error", { err: e && e.message ? e.message : String(e) });
    });
  }

  // v4.0.0 QA (F2): the shell's labels are injected once; rebuild + re-fetch
  // when the UI language changes so the open pane does not mix languages.
  function relang() {
    var host = root();
    if (!host) return;
    if (host.querySelector("#memory-list")) renderShell(host);
    refresh();
  }

  function init() {
    var host = root();
    if (host && !host.querySelector("#memory-list")) renderShell(host);
    document.addEventListener("close:langchange", relang);
    document.querySelectorAll('.settings-tab[data-tab="memory"]').forEach(function (tab) {
      tab.addEventListener("click", function () { setTimeout(refresh, 0); });
    });
    refresh();
  }

  if (typeof document !== "undefined") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", init);
    } else {
      init();
    }
  }

  if (typeof window !== "undefined") {
    window.CloseMemoryPanel = { refresh: refresh, init: init, relang: relang };
  }
  if (typeof module !== "undefined" && module.exports) {
    module.exports = { refresh: refresh, init: init };
  }
})();
