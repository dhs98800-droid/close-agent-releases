// sidebar-ia.js — the sidebar's information architecture (v1.4.0).
//
// One rule decides what is on this list: THE BACKEND MUST EXIST. The reference
// design has entries for mini apps, scheduled runs, websites and a remote
// runtime; this build has no backend for any of them, so they are not in the
// table at all. They are not disabled, not greyed, not "coming soon" — they are
// absent. The scope control is the single exception the product spec makes:
// "Local" is selected and remote endpoints are explicitly unsupported, because pretending
// the app can switch runtimes would be a lie about where data goes.
//
// Every entry has a stable `data-entry` id so a contract test can prove both
// what exists and what was deliberately left out.
(function () {
  "use strict";

  function byId(id) { return document.getElementById(id); }
  function tt(key) { return (typeof t === "function") ? t(key) : key; }


  // Open the ONE persistent Close conversation. Shared by the nav entry and the
  // "New task" menu so the two can never diverge.
  // v1.6.2: `fresh` really starts a new Close conversation. Without it the
  // server hands back the latest one, which made "New task -> Close" look
  // broken: the same conversation reopened and nothing new appeared.
  function openClose(fresh) {
    var path = "/api/close/session" + (fresh ? "?new=1" : "");
    fetch(apiUrl(path), { method: "POST" })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        if (!d || !d.ok || !d.session_id) {
          if (typeof showError === "function") showError(tt("close.new.fail"));
          return;
        }
        if (typeof selectSession !== "function") return;
        var go = function () { selectSession(d.session_id); };
        if (typeof loadSessions === "function") loadSessions().then(go, go);
        else go();
      })
      .catch(function (e) {
        if (typeof softFail === "function") softFail("Close.open", e);
      });
  }

  function openNewChat() {
    if (typeof newSession === "function") newSession();
  }

  // v2.0: opening the menu moves focus INTO it, so the keyboard path is
  // trigger -> first option; closing hands focus back to the trigger.
  function menuOptions() {
    var menu = byId("new-task-menu");
    return menu ? Array.prototype.slice.call(menu.querySelectorAll(".new-task-option")) : [];
  }

  function setMenu(open, focusFirst) {
    var menu = byId("new-task-menu");
    var btn = byId("new-session-btn");
    if (!menu || !btn) return;
    menu.classList.toggle("hidden", !open);
    btn.setAttribute("aria-expanded", open ? "true" : "false");
    if (open && focusFirst !== false) {
      var items = menuOptions();
      if (items.length) items[0].focus();
    }
  }

  // Arrow keys move between options, Tab cycles inside the panel instead of
  // leaving it, Esc closes and returns focus to the trigger. Enter/Space are
  // native: the options are real <button>s.
  function wireMenuKeys(menu) {
    if (!menu || menu.dataset.keysWired === "1") return;
    menu.dataset.keysWired = "1";
    menu.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      var items = menuOptions();
      if (!items.length) return;
      var idx = items.indexOf(document.activeElement);
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        var step = e.key === "ArrowDown" ? 1 : -1;
        var from = idx < 0 ? (step > 0 ? -1 : 0) : idx;
        items[(from + step + items.length) % items.length].focus();
        return;
      }
      if (e.key === "Tab") {
        e.preventDefault();
        var at = idx < 0 ? 0 : idx + (e.shiftKey ? -1 : 1);
        items[(at + items.length) % items.length].focus();
        return;
      }
      if (e.key === "Escape" || e.key === "Esc") {
        e.preventDefault();
        setMenu(false);
        var btn = byId("new-session-btn");
        if (btn) btn.focus();
      }
    });
  }

  function toggleMenu() {
    var menu = byId("new-task-menu");
    if (!menu) return;
    setMenu(menu.classList.contains("hidden"));
  }

  // Real capabilities only. Adding an id here without a working `run` is the
  // exact defect this release removes.
  var ENTRIES = [
    {
      id: "close",
      icon: "i-bot",
      label: "side.close",
      // v1.7.0: the entry is "Close list", not "the Close conversation" — the
      // subtitle says what clicking it does.
      sub: "side.close.sub",
      beta: true,
      available: function () { return true; }, // /api/close/session ships in this build
      // v1.7.0: clicking the entry shows the Close LIST (kindFilter=close). It
      // never silently opens an existing conversation and only creates one when
      // the list is empty.
      run: function () {
        if (typeof openCloseList === "function") { openCloseList(); return; }
        openClose();
      }
    },
    {
      id: "workspace",
      icon: "i-folder",
      label: "side.workspace",
      available: function () { return !!window.CloseWorkspace; },
      run: function () {
        window.CloseWorkspace.open({ focus: true });
        if (window.CloseWorkspace.setTab) window.CloseWorkspace.setTab("files");
      }
    },
    {
      id: "mcp",
      icon: "i-cpu",
      label: "side.mcp",
      available: function () { return !!window.CloseMcpPanel; },
      run: function () { window.CloseMcpPanel.open(); }
    },
    {
      id: "extensions",
      icon: "i-list",
      label: "side.extensions",
      available: function () { return !!window.CloseExtensionsPanel; },
      run: function () { window.CloseExtensionsPanel.open(); }
    }
    // Deliberately absent (no backend in 1.4.0):
    //   mini-apps, scheduled tasks, website hosting, remote runtime,
    //   and the plugin/skill manager (CLI-only today).
  ];

  function build() {
    var nav = byId("sidebar-nav");
    if (!nav) return;
    // Remove previously rendered entries (idempotent re-render).
    Array.prototype.forEach.call(nav.querySelectorAll("[data-entry]"), function (n) {
      n.parentNode.removeChild(n);
    });
    ENTRIES.forEach(function (entry) {
      var ok = typeof entry.available === "function" ? !!entry.available() : !!entry.available;
      if (!ok) return; // never render an entry that cannot do anything
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = "side-item";
      btn.setAttribute("data-entry", entry.id);
      // v4.0.0 QA (F2): tooltip + accessible name are rebuilt with the label on
      // every render, so a language switch cannot leave stale Chinese behind.
      btn.title = tt(entry.label);
      btn.setAttribute("aria-label", tt(entry.label));
      var icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
      icon.setAttribute("class", "ic sm");
      icon.innerHTML = '<use href="#' + entry.icon + '"/>';
      btn.appendChild(icon);
      var label = document.createElement("span");
      label.className = "side-label" + (entry.sub ? " side-label-sub" : "");
      label.textContent = tt(entry.label);
      if (entry.sub) {
        // v1.7.0: a subtitle says what the entry DOES, so "Close list" cannot be
        // mistaken for "start a Close task".
        var sub = document.createElement("small");
        sub.className = "side-sub";
        sub.textContent = tt(entry.sub);
        label.appendChild(sub);
      }
      btn.appendChild(label);
      if (entry.beta) {
        var beta = document.createElement("span");
        beta.className = "side-beta";
        beta.textContent = tt("close.beta");
        btn.appendChild(beta);
      }
      btn.addEventListener("click", function () { entry.run(); });
      nav.appendChild(btn);
    });
  }

  function restore() {
    var projectsOpen = true;
    try {
      if (localStorage.getItem("sidebar-projects-open") === "0") projectsOpen = false;
    } catch (e) {}
    applyProjects(projectsOpen);
  }

  function applyProjects(open) {
    var bar = byId("session-category-bar");
    var toggle = byId("side-projects-toggle");
    if (bar) bar.classList.toggle("hidden", !open);
    if (toggle) toggle.setAttribute("aria-expanded", open ? "true" : "false");
    var section = byId("sidebar-projects");
    if (section) section.classList.toggle("is-closed", !open);
    try { localStorage.setItem("sidebar-projects-open", open ? "1" : "0"); } catch (e) {}
  }

  function init() {
    build();
    // v4.0.0 QA (F2): app-core's applyLang announces close:langchange after a
    // locale switch; rebuild the entries so text, title and aria-label follow.
    document.addEventListener("close:langchange", function () { build(); });
    wireMenuKeys(byId("new-task-menu"));
    var newBtn = byId("new-session-btn");
    if (newBtn) newBtn.addEventListener("click", function (e) { e.stopPropagation(); toggleMenu(); });
    var chatOpt = byId("new-chat-option");
    if (chatOpt) chatOpt.addEventListener("click", function () { setMenu(false); openNewChat(); });
    var closeOpt = byId("new-close-option");
    if (closeOpt) closeOpt.addEventListener("click", function () { setMenu(false); openClose(true); });
    document.addEventListener("click", function (e) {
      var wrap = byId("new-task-wrap");
      if (wrap && !wrap.contains(e.target)) setMenu(false);
    });
    document.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      if (e.key === "Escape") setMenu(false);
    });
    var projects = byId("side-projects-toggle");
    if (projects) {
      projects.addEventListener("click", function () {
        var bar = byId("session-category-bar");
        applyProjects(!!(bar && bar.classList.contains("hidden")));
      });
    }
  }

  function openEntry(id) {
    for (var i = 0; i < ENTRIES.length; i++) {
      if (ENTRIES[i].id === id) { ENTRIES[i].run(); return true; }
    }
    return false;
  }

  window.SidebarIA = {
    entries: ENTRIES,
    render: build,
    init: init,
    openEntry: openEntry,
    // v1.7.0: the Close LIST entry defers creation to this, so "create only when
    // the list is empty" lives in one place.
    openClose: openClose,
    // No collapse state exists any more: the sidebar is always expanded.
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
