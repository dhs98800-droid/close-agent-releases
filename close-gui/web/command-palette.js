// v3.1.1: command palette (Ctrl+K) and the in-app help / shortcuts layer.
//
// One module owns both overlays:
//   - the palette lists real actions supplied by the shell, filters them in
//     English or Chinese, and runs the chosen action;
//   - the help layer lists the shortcuts this build actually binds, plus the
//     version, the key paths and the real diagnostic entries.
//
// Every word a user reads keeps the Windows key names on every platform
// (Ctrl+K, Ctrl+Enter, Shift+Enter). The keystroke handler accepts the
// platform command modifier as well, without ever displaying a different word.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.ClosePalette = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  // The only global shortcuts this build binds. Help renders from this table,
  // so the help layer and the key handler cannot drift apart.
  var SHORTCUTS = [
    { keys: "Ctrl+K", labelKey: "shortcut.palette" },
    { keys: "Ctrl+Enter", labelKey: "shortcut.send" },
    { keys: "Shift+Enter", labelKey: "shortcut.newline" },
    { keys: "?", labelKey: "shortcut.help" },
    { keys: "Esc", labelKey: "shortcut.close" }
  ];

  function isEditable(el) {
    if (!el) return false;
    var tag = String(el.tagName || "").toUpperCase();
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    return !!el.isContentEditable;
  }

  function normalize(s) {
    return String(s == null ? "" : s).toLowerCase();
  }

  function matchesQuery(action, query) {
    var tokens = normalize(query).split(/\s+/).filter(Boolean);
    if (!tokens.length) return true;
    var hay = normalize([
      action.label || "",
      action.hint || "",
      action.group || "",
      (action.keywords || []).join(" "),
      action.id || ""
    ].join(" "));
    for (var i = 0; i < tokens.length; i += 1) {
      if (hay.indexOf(tokens[i]) === -1) return false;
    }
    return true;
  }

  function create(config) {
    config = config || {};
    var doc = config.document;
    if (!doc) throw new Error("ClosePalette.create needs a document");
    var translate = typeof config.t === "function" ? config.t : function (key) { return key; };
    var getActions = typeof config.getActions === "function" ? config.getActions : function () { return []; };
    var helpLinks = Array.isArray(config.helpLinks) ? config.helpLinks : [];
    var loadHelpInfo = typeof config.loadHelpInfo === "function" ? config.loadHelpInfo : null;
    var state = { open: false, helpOpen: false, query: "", active: 0, filtered: [], helpInfo: {} };
    var previousFocus = null;

    function el(tag, cls) {
      var node = doc.createElement(tag);
      if (cls) node.className = cls;
      return node;
    }

    function reportError(err) {
      if (typeof config.onError === "function") {
        try { config.onError(err); } catch (e) {}
      }
    }

    function prevent(e) {
      if (e && typeof e.preventDefault === "function") e.preventDefault();
    }

    function setOverlay(overlay, show) {
      if (!overlay) return;
      if (overlay.classList) overlay.classList.toggle("hidden", !show);
      overlay.setAttribute("aria-hidden", show ? "false" : "true");
    }

    // ----- command palette ------------------------------------------------
    var paletteOverlay = el("div", "palette-overlay hidden");
    paletteOverlay.setAttribute("id", "command-palette");
    paletteOverlay.setAttribute("role", "dialog");
    paletteOverlay.setAttribute("aria-modal", "true");
    paletteOverlay.setAttribute("aria-hidden", "true");
    paletteOverlay.setAttribute("aria-label", translate("palette.title"));

    var palettePanel = el("div", "palette-panel");
    palettePanel.setAttribute("role", "document");

    var searchRow = el("div", "palette-search-row");
    var input = doc.createElement("input");
    input.setAttribute("id", "palette-input");
    input.setAttribute("type", "text");
    input.setAttribute("autocomplete", "off");
    input.setAttribute("spellcheck", "false");
    input.setAttribute("placeholder", translate("palette.placeholder"));
    input.setAttribute("aria-label", translate("palette.title"));
    input.value = "";
    searchRow.appendChild(input);

    var list = el("div", "palette-list");
    list.setAttribute("id", "palette-list");
    list.setAttribute("role", "listbox");

    var empty = el("div", "palette-empty hidden");
    empty.setAttribute("id", "palette-empty");
    empty.textContent = translate("palette.empty");

    var foot = el("div", "palette-foot");
    foot.setAttribute("id", "palette-hint");
    foot.textContent = translate("palette.hint");

    palettePanel.appendChild(searchRow);
    palettePanel.appendChild(list);
    palettePanel.appendChild(empty);
    palettePanel.appendChild(foot);
    paletteOverlay.appendChild(palettePanel);
    doc.body.appendChild(paletteOverlay);

    function syncActiveRow() {
      if (!list.children) return;
      for (var i = 0; i < list.children.length; i += 1) {
        var row = list.children[i];
        var on = i === state.active;
        if (row.classList) row.classList.toggle("active", on);
        row.setAttribute("aria-selected", on ? "true" : "false");
      }
    }

    function renderList() {
      list.textContent = "";
      state.filtered.forEach(function (action, idx) {
        var row = el("div", "palette-row" + (idx === state.active ? " active" : ""));
        row.setAttribute("role", "option");
        row.setAttribute("data-id", action.id || "");
        row.setAttribute("aria-selected", idx === state.active ? "true" : "false");
        var main = el("div", "palette-row-main");
        var label = el("div", "palette-row-label");
        label.textContent = action.label || action.id || "";
        main.appendChild(label);
        if (action.hint) {
          var desc = el("div", "palette-row-desc");
          desc.textContent = action.hint;
          main.appendChild(desc);
        }
        row.appendChild(main);
        if (action.group) {
          var group = el("span", "palette-row-group");
          group.textContent = action.group;
          row.appendChild(group);
        }
        row.addEventListener("click", function (ev) {
          if (ev && typeof ev.stopPropagation === "function") ev.stopPropagation();
          executeAction(action);
        });
        row.addEventListener("mouseenter", function () {
          if (state.active === idx) return;
          state.active = idx;
          syncActiveRow();
        });
        list.appendChild(row);
      });
      if (empty && empty.classList) empty.classList.toggle("hidden", state.filtered.length !== 0);
    }

    function refresh() {
      var all = [];
      try {
        all = getActions(controller) || [];
      } catch (e) {
        reportError(e);
        all = [];
      }
      state.filtered = all.filter(function (action) {
        return matchesQuery(action, state.query);
      });
      if (state.active >= state.filtered.length) {
        state.active = state.filtered.length ? state.filtered.length - 1 : 0;
      }
      if (state.active < 0) state.active = 0;
      renderList();
    }

    function setQuery(q) {
      state.query = String(q == null ? "" : q);
      if (input.value !== state.query) input.value = state.query;
      state.active = 0;
      refresh();
    }

    function move(delta) {
      if (!state.filtered.length) return;
      state.active = (state.active + delta + state.filtered.length) % state.filtered.length;
      syncActiveRow();
    }

    function executeAction(action) {
      if (!action) return;
      close();
      try {
        if (typeof action.run === "function") action.run();
      } catch (e) {
        reportError(e);
      }
    }

    function executeActive() {
      if (!state.filtered.length) return false;
      executeAction(state.filtered[state.active]);
      return true;
    }

    function open() {
      if (state.helpOpen) closeHelp();
      var wasOpen = state.open;
      if (!wasOpen && typeof doc.activeElement !== "undefined") previousFocus = doc.activeElement;
      state.open = true;
      state.query = "";
      state.active = 0;
      input.value = "";
      input.setAttribute("placeholder", translate("palette.placeholder"));
      paletteOverlay.setAttribute("aria-label", translate("palette.title"));
      refresh();
      setOverlay(paletteOverlay, true);
      if (input.focus) {
        try { input.focus(); } catch (e) {}
      }
      if (typeof config.onOpen === "function") {
        try { config.onOpen(controller); } catch (e) { reportError(e); }
      }
    }

    function close() {
      if (!state.open) return;
      state.open = false;
      setOverlay(paletteOverlay, false);
      if (previousFocus && typeof previousFocus.focus === "function") {
        try { previousFocus.focus(); } catch (e) {}
      }
      previousFocus = null;
    }

    // ----- help / shortcuts overlay --------------------------------------
    var helpOverlay = el("div", "palette-overlay help-overlay hidden");
    helpOverlay.setAttribute("id", "help-overlay");
    helpOverlay.setAttribute("role", "dialog");
    helpOverlay.setAttribute("aria-modal", "true");
    helpOverlay.setAttribute("aria-hidden", "true");
    helpOverlay.setAttribute("aria-label", translate("help.title"));

    var helpPanel = el("div", "palette-panel help-panel");
    var helpHead = el("div", "help-head");
    var helpTitle = el("div", "help-title");
    helpTitle.textContent = translate("help.title");
    var helpClose = el("button", "icon-btn sm help-close");
    helpClose.setAttribute("type", "button");
    helpClose.setAttribute("aria-label", translate("help.close"));
    helpClose.setAttribute("title", translate("help.close"));
    helpClose.textContent = "×";
    helpClose.addEventListener("click", function () { closeHelp(); });
    helpHead.appendChild(helpTitle);
    helpHead.appendChild(helpClose);

    var helpBody = el("div", "help-body");
    function section(titleText) {
      var sec = el("div", "help-sec");
      var head = el("div", "help-sec-title");
      head.textContent = titleText;
      sec.appendChild(head);
      helpBody.appendChild(sec);
      return sec;
    }

    var secShort = section(translate("help.shortcuts"));
    var shortList = el("div", "help-shortcuts");
    SHORTCUTS.forEach(function (sc) {
      var row = el("div", "help-shortcut-row");
      var keys = el("span", "help-keys");
      var kbd = el("kbd", "palette-kbd");
      kbd.textContent = sc.keys;
      keys.appendChild(kbd);
      var desc = el("span", "help-desc");
      desc.textContent = translate(sc.labelKey);
      row.appendChild(keys);
      row.appendChild(desc);
      shortList.appendChild(row);
    });
    secShort.appendChild(shortList);
    var note = el("div", "help-note");
    note.textContent = translate("help.palette.note");
    secShort.appendChild(note);

    var secAbout = section(translate("help.about"));
    function metaRow(labelKey, id) {
      var row = el("div", "help-meta-row");
      var lab = el("span", "help-meta-label");
      lab.textContent = translate(labelKey);
      var val = el("span", "help-meta-value");
      val.setAttribute("id", id);
      val.textContent = "—";
      row.appendChild(lab);
      row.appendChild(val);
      secAbout.appendChild(row);
      return val;
    }
    var versionEl = metaRow("help.version", "help-version");
    var workspaceEl = metaRow("help.path.workspace", "help-workspace");
    var dataEl = metaRow("help.path.data", "help-data-dir");

    var secDiag = section(translate("help.diagnostics"));
    var linkRow = el("div", "help-links");
    helpLinks.forEach(function (link) {
      var btn = el("button", "btn-ghost sm help-link");
      btn.setAttribute("type", "button");
      btn.textContent = translate(link.labelKey);
      btn.addEventListener("click", function () {
        closeHelp();
        try {
          if (typeof link.run === "function") link.run();
        } catch (e) {
          reportError(e);
        }
      });
      linkRow.appendChild(btn);
    });
    secDiag.appendChild(linkRow);

    helpPanel.appendChild(helpHead);
    helpPanel.appendChild(helpBody);
    helpOverlay.appendChild(helpPanel);
    doc.body.appendChild(helpOverlay);

    function setHelpInfo(info) {
      info = info || {};
      state.helpInfo = info;
      versionEl.textContent = info.version
        ? String(info.version) + (info.platform ? " · " + info.platform : "")
        : "—";
      workspaceEl.textContent = info.workspace ? String(info.workspace) : "—";
      dataEl.textContent = info.dataDir ? String(info.dataDir) : "—";
    }

    function openHelp() {
      if (state.open) close();
      state.helpOpen = true;
      setOverlay(helpOverlay, true);
      if (loadHelpInfo) {
        try {
          loadHelpInfo(function (info) { setHelpInfo(info); });
        } catch (e) {
          reportError(e);
        }
      }
    }

    function closeHelp() {
      if (!state.helpOpen) return;
      state.helpOpen = false;
      setOverlay(helpOverlay, false);
    }

    // ----- keyboard ------------------------------------------------------
    function handleKey(e) {
      if (!e || typeof e.key !== "string") return false;
      if (typeof isImeEvent === "function" && isImeEvent(e)) return false;
      var key = e.key;
      var composed = !!(e.isComposing || e.keyCode === 229);
      var hasCtrl = !!(e.ctrlKey || e.metaKey);
      var isCtrlK = hasCtrl && !e.altKey && !e.shiftKey && normalize(key) === "k";
      if (state.open) {
        if (composed) return false;
        if (key === "Escape" || key === "Esc") {
          prevent(e);
          close();
          return true;
        }
        if (key === "ArrowDown") {
          prevent(e);
          move(1);
          return true;
        }
        if (key === "ArrowUp") {
          prevent(e);
          move(-1);
          return true;
        }
        if (key === "Enter") {
          prevent(e);
          executeActive();
          return true;
        }
        if (isCtrlK) {
          prevent(e);
          return true;
        }
        return false;
      }
      if (state.helpOpen) {
        if (key === "Escape" || key === "Esc") {
          prevent(e);
          closeHelp();
          return true;
        }
        if (isCtrlK) {
          prevent(e);
          open();
          return true;
        }
        return false;
      }
      if (isCtrlK) {
        prevent(e);
        open();
        return true;
      }
      if (key === "?" && !hasCtrl && !e.altKey) {
        var target = e.target || doc.activeElement;
        if (isEditable(target)) return false;
        prevent(e);
        openHelp();
        return true;
      }
      return false;
    }

    doc.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      handleKey(e);
    });
    input.addEventListener("input", function () {
      state.query = String(input.value == null ? "" : input.value);
      state.active = 0;
      refresh();
    });
    paletteOverlay.addEventListener("mousedown", function (e) {
      if (e && e.target === paletteOverlay) close();
    });
    helpOverlay.addEventListener("mousedown", function (e) {
      if (e && e.target === helpOverlay) closeHelp();
    });

    var controller = {
      open: open,
      close: close,
      toggle: function () { if (state.open) close(); else open(); },
      isOpen: function () { return state.open; },
      setQuery: setQuery,
      query: function () { return state.query; },
      refresh: refresh,
      filtered: function () { return state.filtered.slice(); },
      visibleIds: function () {
        return state.filtered.map(function (a) { return a.id; });
      },
      activeIndex: function () { return state.active; },
      executeActive: executeActive,
      openHelp: openHelp,
      closeHelp: closeHelp,
      isHelpOpen: function () { return state.helpOpen; },
      setHelpInfo: setHelpInfo,
      handleKey: handleKey,
      shortcuts: function () { return SHORTCUTS.slice(); },
      elements: {
        overlay: paletteOverlay,
        input: input,
        list: list,
        empty: empty,
        hint: foot,
        helpOverlay: helpOverlay,
        helpPanel: helpPanel,
        helpClose: helpClose,
        helpVersion: versionEl,
        helpWorkspace: workspaceEl,
        helpDataDir: dataEl,
        helpLinks: linkRow
      }
    };
    return controller;
  }

  function boot(config) {
    var c = create(config);
    var doc = config && config.document;
    if (doc && typeof doc.getElementById === "function") {
      var p = doc.getElementById("palette-btn");
      if (p && p.addEventListener) p.addEventListener("click", function () { c.open(); });
      var h = doc.getElementById("help-btn");
      if (h && h.addEventListener) h.addEventListener("click", function () { c.openHelp(); });
    }
    return c;
  }

  return { create: create, boot: boot, SHORTCUTS: SHORTCUTS, matchesQuery: matchesQuery };
});
