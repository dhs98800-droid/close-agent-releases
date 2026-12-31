// todo-panel.js - standalone floating todo-panel module (v2.2).
//
// v2.2 fixes:
//   - collapsed state moved to the right edge so it no longer overlaps the left session drawer
//   - dragging disabled while collapsed; only the expanded state is draggable
//   - fixed position restore when expanding from the collapsed state
//   - persisted position is now per mode
(function () {
  "use strict";

  // Bilingual helper: mirrors app.js currentLang without a hard dependency.
  function tr(zh, en) {
    return (typeof currentLang !== "undefined" && currentLang === "en") ? en : zh;
  }

  var SOURCE_TODO = "todo";
  var SOURCE_PLAN = "plan";

  // v1.4.0: ONE todo list per conversation, not one list for the window.
  //
  // Before this, the panel was a singleton: a `todo_write` in conversation B
  // overwrote A's list, and any `status_changed` end event hid whatever the
  // user was looking at. The store below is keyed by session id, survives a
  // reload through localStorage, and every mutator takes the owning session
  // explicitly so a mis-routed event cannot touch the visible panel.
  var STORE_KEY = "tp-store-v2";
  var STORE_VERSION = 2;
  var MAX_SESSIONS = 40; // localStorage is ~5 MB; a todo list is a few hundred bytes.
  var bySession = Object.create(null);
  var currentSession = "";

  // v3.0.5 (B-14): the FAB is RESIDENT, and the user may switch it off.
  //
  // The panel used to vanish whenever the list was empty OR the turn had ended,
  // which is exactly how the user lost it: the turn finished, the button went
  // with it, and there was no way back to the list. Now the ONLY thing that
  // hides the FAB is the user's own switch (Settings -> General), and the
  // switch defaults to ON. The server is the source of truth; the cached copy
  // below only avoids a one-frame flash before the settings answer lands.
  var ENABLED_KEY = "tp-enabled";
  var enabled = true;

  // State: "expanded" | "collapsed" | "hidden"
  var panelMode = "expanded";
  var dragState = null;

  // Panel dimensions
  var FAB_SIZE = 32;
  var POPUP_WIDTH = 280;
  var COLLAPSED_FAB_HEIGHT = 48;

  // v4.0.1: every colour/radius here resolves from the shared design tokens so
  // the floating list follows light, dark and auto themes instead of staying a
  // hard-coded white card.
  var CSS = [
    "@property --tp-fill { syntax: '<percentage>'; initial-value: 0%; inherits: false; }",
    "@keyframes tp-sweep { from { --tp-fill: 0%; } to { --tp-fill: 100%; } }",
    /* Panel container — default at TOP-LEFT */
    "#todo-panel { position: fixed; left: 16px; top: 56px;",
    "  z-index: 55; display: flex; flex-direction: column; align-items: flex-start;",
    "  transition: opacity .2s, transform .2s; }",
    "#todo-panel.tp-hidden { opacity: 0; pointer-events: none; transform: scale(0.8); }",
    /* FAB button */
    ".tp-fab { position: relative; width: 32px; height: 32px; border-radius: 50%;",
    "  border: 1px solid var(--edge);",
    "  background: var(--paper-raised); color: var(--ink);",
    "  box-shadow: var(--shadow-sm); cursor: grab;",
    "  display: flex; align-items: center; justify-content: center;",
    "  font-size: 14px; transition: opacity .2s, transform .2s, border-color .2s;",
    "  opacity: 0.55; user-select: none; }",
    ".tp-fab:active { cursor: grabbing; }",
    ".tp-fab:hover { opacity: 1; transform: scale(1.06); border-color: var(--rule); }",
    "#todo-panel.tp-has-items .tp-fab { opacity: 0.85; }",
    ".tp-fab .tp-fab-badge { position: absolute; top: -3px; right: -3px;",
    "  min-width: 14px; height: 14px; border-radius: var(--r-pill); padding: 0 3px;",
    "  background: var(--accent); color: var(--paper); font-size: 9px; font-weight: 700;",
    "  display: flex; align-items: center; justify-content: center; }",
    /* Panel popup */
    ".tp-popup { width: 280px; max-height: 50vh; display: none; flex-direction: column;",
    "  margin-left: 6px; background: var(--paper); color: var(--ink);",
    "  border: 1px solid var(--edge); border-radius: var(--r-card);",
    "  box-shadow: var(--shadow-lg); overflow: hidden; }",
    "#todo-panel.tp-open .tp-popup { display: flex; }",
    ".tp-head { display: flex; align-items: center; gap: var(--s8); padding: var(--s8) var(--s12);",
    "  border-bottom: 1px solid var(--edge); user-select: none; }",
    ".tp-title { font-size: 12px; font-weight: 600; color: var(--ink); flex: 1; }",
    ".tp-count { font-size: 11px; color: var(--muted); white-space: nowrap; }",
    ".tp-collapse-btn { width: 20px; height: 20px; border: none; background: transparent;",
    "  cursor: pointer; display: flex; align-items: center; justify-content: center;",
    "  border-radius: var(--r-hair); color: var(--muted); font-size: 12px; }",
    ".tp-collapse-btn:hover { background: var(--tint); color: var(--ink); }",
    ".tp-list-wrap { overflow-y: auto; padding: var(--s6) var(--s8); }",
    ".tp-empty { padding: var(--s12) var(--s8); font-size: 12px; color: var(--muted); line-height: 1.5; text-align: center; }",
    ".tp-row { display: flex; align-items: center; gap: var(--s8); padding: 5px 6px;",
    "  border-radius: var(--r-ctl); transition: background .15s; }",
    ".tp-row:hover { background: var(--tint); }",
    ".tp-ring { position: relative; width: 16px; height: 16px; flex-shrink: 0;",
    "  border: 2px solid var(--rule); border-radius: 50%; box-sizing: border-box;",
    "  background: transparent; overflow: hidden; }",
    ".tp-fill { position: absolute; inset: 0; border-radius: 50%; display: none; }",
    ".tp-fill-black { background: conic-gradient(from 0deg, var(--ink) 0%, var(--ink) var(--tp-fill), transparent var(--tp-fill)); }",
    ".tp-fill-white { background: conic-gradient(from 0deg, var(--paper) 0%, var(--paper) var(--tp-fill), transparent var(--tp-fill)); }",
    ".tp-check { position: absolute; inset: 0; display: none; align-items: center; justify-content: center;",
    "  color: var(--paper); font-size: 10px; font-weight: 700; }",
    ".tp-text { min-width: 0; font-size: 12px; color: var(--ink); line-height: 1.35; word-break: break-word; overflow-wrap: anywhere; }",
    /* --- row states --- */
    "#todo-panel .tp-row[data-state=\"running\"] .tp-fill { display: block; }",
    "#todo-panel .tp-row[data-state=\"running\"] .tp-fill-black { animation: tp-sweep 1.4s linear infinite; }",
    "#todo-panel .tp-row[data-state=\"running\"] .tp-fill-white { animation: tp-sweep 1.4s linear infinite; animation-delay: 1.4s; }",
    "#todo-panel .tp-row[data-state=\"running\"] .tp-ring { border-color: var(--ink); }",
    "#todo-panel .tp-row[data-state=\"done\"] .tp-ring { border-color: var(--ok); background: var(--ok); }",
    "#todo-panel .tp-row[data-state=\"done\"] .tp-check { display: flex; }",
    "#todo-panel .tp-row[data-state=\"cancelled\"] .tp-text { color: var(--ghost); text-decoration: line-through; }",
    "#todo-panel .tp-row[data-state=\"cancelled\"] .tp-ring { border-color: var(--rule); }",
    /* --- collapsed sidebar mode (RIGHT edge) --- */
    "#todo-panel.tp-collapsed { right: 0; top: 50%; transform: translateY(-50%);",
    "  flex-direction: column; align-items: flex-end; }",
    "#todo-panel.tp-collapsed .tp-popup { display: none !important; }",
    "#todo-panel.tp-collapsed .tp-fab { width: 24px; height: 48px; border-radius: var(--r-ctl) 0 0 var(--r-ctl);",
    "  font-size: 11px; opacity: 0.6; }",
    "#todo-panel.tp-collapsed .tp-fab:hover { opacity: 1; width: 28px; }",
    "#todo-panel.tp-collapsed .tp-sidebar-badge { display: flex; }",
    ".tp-sidebar-badge { display: none; position: absolute; top: 4px; left: 2px;",
    "  min-width: 12px; height: 12px; border-radius: var(--r-pill); padding: 0 2px;",
    "  background: var(--accent); color: var(--paper); font-size: 8px; font-weight: 700;",
    "  align-items: center; justify-content: center; }"
  ].join("\n");

  var panel = null;
  var listEl = null;
  var listWrapEl = null;
  var countEl = null;
  var titleEl = null;
  var collapseBtnEl = null;
  var fabEl = null;
  var emptyEl = null;
  // v5.3.0: rows are patched in place (never wiped) and the list auto-follows
  // the current item, so a todo_write update no longer resets the scroll to
  // the top and the user can watch progress without chasing the list.
  var rowNodes = [];
  var lastFollowKey = null;

  function injectCss() {
    if (document.getElementById("todo-panel-css")) return;
    var st = document.createElement("style");
    st.id = "todo-panel-css";
    st.textContent = CSS;
    (document.head || document.documentElement).appendChild(st);
  }

  // --- Drag with full viewport clamping (only in expanded mode) ---
  function savePosition() {
    if (!panel) return;
    try {
      var mode = panel.classList.contains("tp-collapsed") ? "collapsed" : "expanded";
      var posData = { mode: mode };
      if (mode === "collapsed") {
        // In collapsed mode, save top position (left is always 0)
        posData.top = panel.offsetTop;
      } else {
        posData.left = panel.offsetLeft;
        posData.top = panel.offsetTop;
      }
      localStorage.setItem("tp-pos", JSON.stringify(posData));
    } catch (e) {}
  }

  function loadPosition() {
    try {
      var raw = localStorage.getItem("tp-pos");
      if (!raw) return;
      var pos = JSON.parse(raw);
      if (!panel) return;
      if (pos.mode === "collapsed" && typeof pos.top === "number") {
        // Restore collapsed position (top only, right is 0)
        panel.style.top = clampTopCollapsed(pos.top) + "px";
      } else if (pos.mode === "expanded" && typeof pos.left === "number" && typeof pos.top === "number") {
        // Restore expanded position
        panel.style.left = clampLeft(pos.left) + "px";
        panel.style.top = clampTop(pos.top) + "px";
        panel.style.right = "auto";
        panel.style.transform = "none";
      }
    } catch (e) {}
  }

  function clampLeft(left) {
    // When popup is closed, only FAB width matters; when open, full popup width
    var maxLeft = window.innerWidth - FAB_SIZE - 16; // 16px margin
    return Math.max(16, Math.min(maxLeft, left));
  }

  function clampTop(top) {
    var maxTop = window.innerHeight - FAB_SIZE - 16;
    return Math.max(16, Math.min(maxTop, top));
  }

  function clampTopCollapsed(top) {
    // For collapsed mode, FAB is taller
    var maxTop = window.innerHeight - COLLAPSED_FAB_HEIGHT - 16;
    return Math.max(16, Math.min(maxTop, top));
  }

  function initDrag(fab) {
    var startX, startY, startLeft, startTop, moved;

    fab.addEventListener("mousedown", function (e) {
      if (e.button !== 0) return;
      // P34 fix: disable drag in collapsed mode — FAB should stay fixed at right edge
      if (panel.classList.contains("tp-collapsed")) return;
      e.preventDefault();
      moved = false;
      fab._tpMoved = false;
      startX = e.clientX;
      startY = e.clientY;
      var rect = panel.getBoundingClientRect();
      startLeft = rect.left;
      startTop = rect.top;
      panel.style.left = startLeft + "px";
      panel.style.top = startTop + "px";
      panel.style.right = "auto";
      panel.style.transform = "none";
      dragState = { startX: startX, startY: startY, startLeft: startLeft, startTop: startTop };
      document.addEventListener("mousemove", onDragMove);
      document.addEventListener("mouseup", onDragEnd);
    });

    function onDragMove(e) {
      if (!dragState) return;
      var dx = e.clientX - dragState.startX;
      var dy = e.clientY - dragState.startY;
      if (Math.abs(dx) > 3 || Math.abs(dy) > 3) { moved = true; fab._tpMoved = true; }
      if (!moved) return;
      var newLeft = dragState.startLeft + dx;
      var newTop = dragState.startTop + dy;
      // Clamp to viewport — account for popup if open
      var popupOpen = panel.classList.contains("tp-open");
      if (popupOpen) {
        newLeft = Math.max(16, Math.min(window.innerWidth - POPUP_WIDTH - FAB_SIZE - 24, newLeft));
        newTop = Math.max(16, Math.min(window.innerHeight - 300, newTop));
      } else {
        newLeft = Math.max(16, Math.min(window.innerWidth - FAB_SIZE - 16, newLeft));
        newTop = Math.max(16, Math.min(window.innerHeight - FAB_SIZE - 16, newTop));
      }
      panel.style.left = newLeft + "px";
      panel.style.top = newTop + "px";
    }

    function onDragEnd(e) {
      document.removeEventListener("mousemove", onDragMove);
      document.removeEventListener("mouseup", onDragEnd);
      if (moved) {
        savePosition();
        dragState = null;
        e.stopPropagation();
        return;
      }
      dragState = null;
    }

    // Prevent click after drag
    fab.addEventListener("click", function (e) {
      if (moved) { e.stopPropagation(); moved = false; return; }
    });
  }

  function build() {
    panel = document.createElement("div");
    panel.id = "todo-panel";
    panel.className = "tp-hidden";

    // FAB button
    var fab = document.createElement("button");
    fab.className = "tp-fab";
    fabEl = fab;
    fab.title = safeLabel("todo.fab.title") || "Task list";
    fab.textContent = "\uD83D\uDCCB";
    var badge = document.createElement("span");
    badge.className = "tp-fab-badge";
    badge.textContent = "0";
    badge.style.display = "none";
    fab.appendChild(badge);
    // Sidebar badge (visible when collapsed)
    var sidebarBadge = document.createElement("span");
    sidebarBadge.className = "tp-sidebar-badge";
    sidebarBadge.textContent = "0";
    fab.appendChild(sidebarBadge);

    fab.addEventListener("click", function (e) {
      e.stopPropagation();
      if (dragState) return;
      if (fab._tpMoved) { fab._tpMoved = false; return; }
      if (panelMode === "collapsed") {
        // Expand from sidebar — reset to top-left position
        setMode("expanded");
        // Reset position to top-left when expanding from sidebar
        panel.style.left = "16px";
        panel.style.top = "56px";
        panel.style.right = "auto";
        panel.style.transform = "none";
      } else {
        panel.classList.toggle("tp-open");
        // Opening the popup is the moment the wrap gets a real height; follow
        // the active row now because renders while closed cannot measure it.
        if (panel.classList.contains("tp-open")) followActive(visibleItems());
      }
    });

    initDrag(fab);

    // Popup panel
    var popup = document.createElement("div");
    popup.className = "tp-popup";

    var head = document.createElement("div");
    head.className = "tp-head";
    var title = document.createElement("span");
    title.className = "tp-title";
    titleEl = title;
    title.textContent = safeLabel("todo.title") || "Task list";
    countEl = document.createElement("span");
    countEl.className = "tp-count";

    // Collapse button
    var collapseBtn = document.createElement("button");
    collapseBtn.className = "tp-collapse-btn";
    collapseBtnEl = collapseBtn;
    collapseBtn.title = safeLabel("todo.collapse") || "Collapse";
    collapseBtn.textContent = "\u2039"; // ‹
    collapseBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      setMode("collapsed");
    });

    head.appendChild(title);
    head.appendChild(countEl);
    head.appendChild(collapseBtn);

    var wrap = document.createElement("div");
    wrap.className = "tp-list-wrap";
    listWrapEl = wrap;
    listEl = document.createElement("div");
    listEl.className = "tp-list";
    wrap.appendChild(listEl);

    popup.appendChild(head);
    popup.appendChild(wrap);
    panel.appendChild(fab);
    panel.appendChild(popup);
    document.body.appendChild(panel);

    // Click outside to close popup
    document.addEventListener("click", function (e) {
      if (panel.classList.contains("tp-open") && !panel.contains(e.target)) {
        panel.classList.remove("tp-open");
      }
    });

    // Restore position and mode
    loadPosition();
    restoreMode();
  }

  function setMode(mode) {
    panelMode = mode;
    if (!panel) return;
    panel.classList.remove("tp-collapsed", "tp-open");
    if (mode === "collapsed") {
      panel.classList.add("tp-collapsed");
      // In collapsed mode, position at RIGHT edge, vertical center
      panel.style.right = "0";
      panel.style.left = "auto";
      panel.style.top = "50%";
      panel.style.transform = "translateY(-50%)";
    } else if (mode === "expanded") {
      // When expanding from collapsed, ensure we're at a valid position
      if (panel.style.transform === "translateY(-50%)") {
        panel.style.left = "16px";
        panel.style.top = "56px";
        panel.style.right = "auto";
        panel.style.transform = "none";
      }
    }
    try { localStorage.setItem("tp-mode", mode); } catch (e) {}
  }

  function restoreMode() {
    try {
      var saved = localStorage.getItem("tp-mode");
      if (saved === "collapsed") setMode("collapsed");
    } catch (e) {}
  }

  function stateOf(status) {
    if (status === "completed" || status === "done" || status === "Completed") return "done";
    if (status === "in_progress" || status === "running" || status === "InProgress") return "running";
    if (status === "cancelled" || status === "Cancelled") return "cancelled";
    return "pending";
  }

  // ---- per-conversation store ----

  function loadStore() {
    try {
      var raw = localStorage.getItem(STORE_KEY);
      if (!raw) return;
      var data = JSON.parse(raw);
      if (!data || data.v !== STORE_VERSION || !data.sessions) return;
      Object.keys(data.sessions).forEach(function (sid) {
        var s = data.sessions[sid];
        if (!s || !Array.isArray(s.items)) return;
        var items = [];
        s.items.forEach(function (it) {
          if (!it || typeof it.content !== "string" || !it.content.trim()) return;
          items.push({ content: it.content, status: typeof it.status === "string" ? it.status : "pending" });
        });
        bySession[sid] = {
          items: items,
          source: (s.source === SOURCE_TODO || s.source === SOURCE_PLAN) ? s.source : null,
          ended: !!s.ended,
          updatedAt: Number(s.updatedAt) || 0
        };
      });
      if (typeof data.current === "string") currentSession = data.current;
    } catch (e) { /* a corrupt store must not break the panel */ }
  }

  function saveStore() {
    try {
      // Keep the newest N conversations; anything older is dropped whole.
      var ids = Object.keys(bySession).sort(function (a, b) {
        return (bySession[b].updatedAt || 0) - (bySession[a].updatedAt || 0);
      });
      ids.slice(MAX_SESSIONS).forEach(function (sid) { delete bySession[sid]; });
      var sessions = {};
      Object.keys(bySession).forEach(function (sid) { sessions[sid] = bySession[sid]; });
      localStorage.setItem(STORE_KEY, JSON.stringify({
        v: STORE_VERSION,
        current: currentSession,
        sessions: sessions
      }));
    } catch (e) {}
  }

  function sessionState(sid, create) {
    var id = String(sid);
    var st = bySession[id];
    if (!st && create) {
      st = { items: [], source: null, ended: false, updatedAt: 0 };
      bySession[id] = st;
    }
    return st || null;
  }

  function touch(st) { st.updatedAt = Date.now(); }

  function visibleItems() {
    var st = currentSession ? bySession[currentSession] : null;
    if (!st || !st.items.length) return [];
    return st.items;
  }

  // v3.0.5 (B-14): a finished turn must NOT take the list away.
  //
  // The panel used to treat `st.ended` as "nothing to show", so the moment a turn
  // finished the FAB vanished and the list became unreachable - the user could no
  // longer see what was done and what was left. `ended` now only means "stop
  // auto-updating"; visibility belongs to having items at all. The badge keeps the
  // outstanding count, so after a turn you can still read "3 left" at a glance.

  function safeLabel(key, vars) {
    try {
      if (typeof t === "function") {
        var s = t(key, vars);
        if (s != null && s !== "" && s !== key) return String(s);
      }
    } catch (e) { /* fall through to the English fallback */ }
    return "";
  }

  function applyStaticLabels() {
    if (fabEl) fabEl.title = safeLabel("todo.fab.title") || "Task list";
    if (titleEl) titleEl.textContent = safeLabel("todo.title") || "Task list";
    if (collapseBtnEl) collapseBtnEl.title = safeLabel("todo.collapse") || "Collapse";
  }

  function makeRowNode() {
    var row = document.createElement("div");
    row.className = "tp-row";
    var ring = document.createElement("span");
    ring.className = "tp-ring";
    var f1 = document.createElement("span");
    f1.className = "tp-fill tp-fill-black";
    var f2 = document.createElement("span");
    f2.className = "tp-fill tp-fill-white";
    var ck = document.createElement("span");
    ck.className = "tp-check";
    ck.textContent = "\u2713";
    ring.appendChild(f1);
    ring.appendChild(f2);
    ring.appendChild(ck);
    var txt = document.createElement("span");
    txt.className = "tp-text";
    row.appendChild(ring);
    row.appendChild(txt);
    row._tpText = txt;
    return row;
  }

  // Which row the list should keep on screen: the running item, otherwise
  // the first open item, otherwise the final row. This mirrors how a plan
  // advances: completed rows scroll away above, the live row stays visible.
  function activeIndex(items) {
    var run = -1, open = -1;
    for (var i = 0; i < items.length; i++) {
      var st = stateOf(items[i].status);
      if (st === "running" && run < 0) run = i;
      if (st === "pending" && open < 0) open = i;
    }
    if (run >= 0) return run;
    if (open >= 0) return open;
    return items.length ? items.length - 1 : -1;
  }

  // Keep the active row inside the scroll window. No jump when the row is
  // already visible; otherwise centre it and clamp to the scroll range. The
  // manual maths avoids relying on scrollIntoView in embedded WebViews.
  function followActive(items) {
    if (!listWrapEl) return;
    items = items || visibleItems();
    var idx = activeIndex(items);
    if (idx < 0 || !rowNodes[idx]) return;
    var wrap = listWrapEl;
    var row = rowNodes[idx];
    var visibleH = wrap.clientHeight || 0;
    if (!visibleH) return; // popup is closed (display:none) — follow again on open
    var scrollTop = wrap.scrollTop || 0;
    var wrapRect = typeof wrap.getBoundingClientRect === "function" ? wrap.getBoundingClientRect() : null;
    var rowRect = typeof row.getBoundingClientRect === "function" ? row.getBoundingClientRect() : null;
    var rowH = rowRect && rowRect.height ? rowRect.height : 32;
    var rowTop = (wrapRect && rowRect) ? (rowRect.top - wrapRect.top + scrollTop) : idx * rowH;
    var totalH = wrap.scrollHeight || (items.length * rowH);
    if (rowTop >= scrollTop && rowTop + rowH <= scrollTop + visibleH) return;
    var maxScroll = Math.max(0, totalH - visibleH);
    var target = Math.round(rowTop - (visibleH - rowH) / 2);
    target = Math.max(0, Math.min(maxScroll, target));
    wrap.scrollTop = target;
  }

  function render() {
    if (!listEl) return;
    var items = visibleItems();
    var badge = panel ? panel.querySelector(".tp-fab-badge") : null;
    var sidebarBadge = panel ? panel.querySelector(".tp-sidebar-badge") : null;
    if (panel && panel.classList) panel.classList.toggle("tp-has-items", items.length > 0);

    var done = 0;
    var cancelled = 0;
    items.forEach(function (item) {
      var st = stateOf(item.status);
      if (st === "done") done++;
      else if (st === "cancelled") cancelled++;
    });

    if (!items.length) {
      rowNodes.forEach(function (r) { if (r.parentElement) r.parentElement.removeChild(r); });
      rowNodes = [];
      if (!emptyEl) {
        emptyEl = document.createElement("div");
        emptyEl.className = "tp-empty";
      }
      emptyEl.textContent = safeLabel("todo.empty") || "No task list in this conversation yet.";
      if (emptyEl.parentElement !== listEl) listEl.appendChild(emptyEl);
    } else {
      if (emptyEl && emptyEl.parentElement) emptyEl.parentElement.removeChild(emptyEl);
      while (rowNodes.length > items.length) {
        var extra = rowNodes.pop();
        if (extra && extra.parentElement) extra.parentElement.removeChild(extra);
      }
      for (var i = 0; i < items.length; i++) {
        var item = items[i];
        var st = stateOf(item.status);
        var row = rowNodes[i];
        if (!row) {
          row = makeRowNode();
          rowNodes[i] = row;
          listEl.appendChild(row);
        }
        row.setAttribute("data-state", st);
        row.setAttribute("data-session", currentSession);
        row._tpText.textContent = (i + 1) + ". " + item.content;
      }
    }

    if (countEl) {
      countEl.textContent = items.length
        ? (safeLabel("todo.count", { done: done, total: items.length }) || (done + "/" + items.length + " done"))
        : (safeLabel("todo.count", { done: 0, total: 0 }) || "0/0 done");
    }
    var pending = Math.max(0, items.length - done - cancelled);
    if (badge) {
      badge.textContent = pending;
      badge.style.display = pending > 0 ? "flex" : "none";
    }
    if (sidebarBadge) sidebarBadge.textContent = pending;

    var key = items.map(function (it) { return stateOf(it.status) + ":" + it.content; }).join("\n");
    if (key !== lastFollowKey) {
      lastFollowKey = key;
      followActive(items);
    }
  }

  function show() {
    if (!panel) build();
    // A freshly built panel has an empty list node; paint it before revealing.
    render();
    panel.classList.remove("tp-hidden");
  }

  function hide() {
    if (panel) {
      panel.classList.add("tp-hidden");
      panel.classList.remove("tp-open");
      panel.classList.remove("tp-has-items");
    }
  }

  // v3.0.5 (B-14): visibility belongs to the SWITCH, not to the list.
  //
  // The old rule was "no list -> hide" and "the turn ended -> hide". Both took
  // the button away exactly when the user wanted it. The FAB now stays on
  // screen whenever the user has not switched it off; the list behind it may
  // be empty, and the badge shows what is still open.
  function syncPanel() {
    render();
    if (enabled) show();
    else hide();
  }

  // ---- the switch (Settings -> General) ----
  //
  // The server owns the value (config.toml); this copy only lets the button
  // come back with the right state after a reload, before the settings
  // answer arrives.
  function loadEnabled() {
    try {
      var raw = localStorage.getItem(ENABLED_KEY);
      if (raw === "0" || raw === "false") enabled = false;
      else if (raw === "1" || raw === "true") enabled = true;
    } catch (e) { /* a corrupt cache must not hide the panel */ }
  }

  function saveEnabled() {
    try { localStorage.setItem(ENABLED_KEY, enabled ? "1" : "0"); } catch (e) {}
  }

  function setEnabled(on) {
    enabled = !!on;
    saveEnabled();
    syncPanel();
    return this;
  }

  function isEnabled() {
    return enabled;
  }

  // How much is still open in a conversation. The badge reads this after the
  // turn ends, so the number survives the end of the turn.
  function pendingCount(sid) {
    var st = sessionState(sid == null ? currentSession : sid, false);
    if (!st) return 0;
    var pending = 0;
    st.items.forEach(function (item) {
      var s = stateOf(item.status);
      if (s !== "done" && s !== "cancelled") pending++;
    });
    return pending;
  }

  function itemCount(sid) {
    var st = sessionState(sid == null ? currentSession : sid, false);
    return st ? st.items.length : 0;
  }

  // ---- public API (every mutator names its session) ----

  function setSession(sid) {
    var id = sid == null ? "" : String(sid);
    currentSession = id;
    saveStore();
    syncPanel();
    return this;
  }

  function setTodos(sid, rows) {
    if (sid == null || String(sid) === "") return this;
    if (!Array.isArray(rows)) return this;
    var st = sessionState(sid, true);
    st.items = rows.map(function (r) {
      return {
        content: (r && r.content != null) ? String(r.content) : "",
        status: (r && r.status) ? String(r.status) : "pending"
      };
    }).filter(function (r) { return r.content.trim().length > 0; });
    st.source = st.items.length ? SOURCE_TODO : null;
    st.ended = false;
    touch(st);
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  function setPlanSteps(sid, planText) {
    if (sid == null || String(sid) === "") return this;
    var st = sessionState(sid, true);
    // todo_write is the stronger source: a plan event must not overwrite it.
    if (st.source === SOURCE_TODO && st.items.length) return this;
    var steps = parseSteps(planText || "");
    if (!steps.length) return this;
    st.items = steps.map(function (s) { return { content: s, status: "pending" }; });
    st.source = SOURCE_PLAN;
    st.ended = false;
    touch(st);
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  function markDone(sid, step) {
    var st = sessionState(sid, false);
    if (!st) return this;
    var idx = Number(step) - 1;
    if (isNaN(idx) || idx < 0 || idx >= st.items.length) return this;
    st.items[idx].status = "completed";
    touch(st);
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  function markRunning(sid, step) {
    var st = sessionState(sid, false);
    if (!st) return this;
    var idx = Number(step) - 1;
    if (isNaN(idx) || idx < 0 || idx >= st.items.length) return this;
    st.items.forEach(function (it) {
      if (it.status === "in_progress") it.status = "pending";
    });
    st.items[idx].status = "in_progress";
    touch(st);
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  // v3.0.5 (B-14): a finished turn stops the AUTO-UPDATE, nothing else.
  //
  // The panel used to be hidden by the end of a turn, which is how the button
  // disappeared for good. Now the ended flag only means "this conversation has
  // no live turn any more" - the list stays, the badge keeps the number of
  // open items, and the FAB stays where it is.
  function endTask(sid) {
    if (sid == null || String(sid) === "") return this;
    var st = sessionState(sid, false);
    if (!st) return this;
    st.ended = true;
    touch(st);
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  function resetSession(sid) {
    delete bySession[String(sid)];
    saveStore();
    if (String(sid) === currentSession) syncPanel();
    return this;
  }

  function snapshot(sid) {
    var st = sessionState(sid, false);
    if (!st) return null;
    return { items: st.items.slice(), source: st.source, ended: st.ended };
  }

  // v3.0.5 (B-14): "visible" means the FAB is ON SCREEN - not "the list has
  // rows". The panel is resident, so an empty list still shows the button.
  function isVisible() {
    return !!panel && !panel.classList.contains("tp-hidden");
  }

  function parseSteps(text) {
    if (!text) return [];
    var steps = [];
    var inList = false;
    String(text).split("\n").forEach(function (line) {
      var m = line.trim().match(/^(?:\d+[.)]|\d+[\u3001]|[-*]|Step\s*\d+\s*[:\uff1a])\s*(.+)$/i);
      if (m) {
        steps.push(m[1]);
        inList = true;
      } else if (inList && line.trim()) {
        steps[steps.length - 1] += " " + line.trim();
      }
    });
    return steps.filter(function (s) { return s.trim().length > 0; });
  }

  window.TodoPanel = {
    setSession: setSession,
    setTodos: setTodos,
    setPlanSteps: setPlanSteps,
    markDone: markDone,
    markRunning: markRunning,
    endTask: endTask,
    resetSession: resetSession,
    snapshot: snapshot,
    isVisible: isVisible,
    setEnabled: setEnabled,
    isEnabled: isEnabled,
    pendingCount: pendingCount,
    itemCount: itemCount
  };

  // v3.0.5 (B-14): the panel is built at boot, not on the first todo event.
  // A resident button that only exists after a task starts is the same bug
  // one level up: a reload used to leave the user without it.
  function boot() {
    loadStore();
    loadEnabled();
    injectCss();
    if (!panel) build();
    applyStaticLabels();
    syncPanel();
    if (typeof document.addEventListener === "function") {
      document.addEventListener("close:langchange", function () {
        applyStaticLabels();
        render();
      });
    }
  }

  if (typeof document !== "undefined" && document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();
