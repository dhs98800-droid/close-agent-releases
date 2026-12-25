// v3.0 R7-B: the right-hand workbench becomes a browser, not a fixed strip.
//
// Before this file the panel had five tabs that always existed: Browser /
// Preview / Files / Terminal / Sub-agents. You could not close one, could not
// open a second browser, and an empty workbench was impossible. What a browser
// gives a user is the state machine:
//
//   empty ──pick a card──▶ 1 tab ──plus, pick──▶ 2 tabs ──✕──▶ 1 ──✕──▶ empty
//
// This module owns that machine and its DOM (the strip, the empty state, the
// plus menu). It does NOT own a panel: workspace.js still draws the browser,
// files, terminal and sub-agents, and the canvas / review / side-chat panes are
// their own files. The model is injected with a `document` and a `store`, so
// the same code runs in the page and under the test shim.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseTabs = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  // The six entries of the empty state and of the plus menu, in the order the
  // spec lists them. `icon` is an id in web/icons.svg — no new artwork.
  var KINDS = [
    { kind: "browser", icon: "i-globe", key: "ws.entry.browser", fallback: "Browser" },
    { kind: "files", icon: "i-folder", key: "ws.entry.files", fallback: "Files" },
    { kind: "canvas", icon: "i-panel", key: "ws.entry.canvas", fallback: "Canvas" },
    { kind: "sidechat", icon: "i-bot", key: "ws.entry.sidechat", fallback: "Side chat" },
    { kind: "terminal", icon: "i-terminal", key: "ws.entry.terminal", fallback: "Terminal · Review" },
    { kind: "agents", icon: "i-cpu", key: "ws.entry.agents", fallback: "Sub-agents" }
  ];

  function kindSpec(kind) {
    for (var i = 0; i < KINDS.length; i += 1) {
      if (KINDS[i].kind === kind) return KINDS[i];
    }
    return null;
  }

  /// A label from the app's dictionary when it is loaded, the shipped Chinese
  /// otherwise (the test shim has no app-core).
  function label(key, fallback) {
    try {
      if (typeof t === "function") {
        var v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) { /* no dictionary */ }
    return fallback;
  }

  /// The tab a persisted blob describes, or null when it cannot be trusted.
  /// Persistence is user-writable and survives restarts, so it is validated on
  /// the way in — an unknown kind or a missing id must not become a broken tab.
  function normalizeTab(raw) {
    if (!raw || typeof raw !== "object") return null;
    var kind = String(raw.kind || "");
    if (!kindSpec(kind)) return null;
    var id = String(raw.id || "");
    if (!id) return null;
    var state = (raw.state && typeof raw.state === "object") ? raw.state : {};
    return { id: id, kind: kind, state: state };
  }

  function create(opts) {
    opts = opts || {};
    var doc = opts.document;
    var store = opts.store || null;
    var onChange = typeof opts.onChange === "function" ? opts.onChange : function () {};
    var S = {
      tabs: [], active: "", seq: 0, root: null, emptyRoot: null, menuRoot: null,
      menuOpen: false, dots: {},
      // v3.0 W3: the DOM the model keeps, so render() is a RECONCILE and not a
      // rebuild. `nodes` is keyed by tab id; `ghost` holds the nodes that are
      // already on their way out (a leaving tab, a fading menu) — they are
      // never reused, never counted, and removed only when their motion ends.
      nodes: {}, ghost: [], strip: null, add: null, empty: null, menu: null
    };

    function emit(reason) {
      try { onChange(reason, activeTab()); } catch (e) { /* a panel must not break the strip */ }
      save();
    }

    function save() {
      if (!store || typeof store.save !== "function") return;
      try { store.save(snapshot()); } catch (e) { /* quota / offline */ }
    }

    function snapshot() {
      return {
        version: 1,
        active: S.active,
        tabs: S.tabs.map(function (tb) {
          return { id: tb.id, kind: tb.kind, state: tb.state || {} };
        })
      };
    }

    function activeTab() {
      for (var i = 0; i < S.tabs.length; i += 1) {
        if (S.tabs[i].id === S.active) return S.tabs[i];
      }
      return null;
    }

    function indexOf(id) {
      for (var i = 0; i < S.tabs.length; i += 1) {
        if (S.tabs[i].id === id) return i;
      }
      return -1;
    }

    /// The tab's display name: the panel's own word, plus what it is showing
    /// when the panel knows (a URL's host, a file's name). Never a guess: an
    /// unnamed tab is just its kind.
    /// `full` keeps the whole name: the tooltip (and a tab narrowed to its
    /// 44px floor) must still say WHICH page, not "example.com…".
    function titleOf(tab, full) {
      var spec = kindSpec(tab.kind);
      var base = label(spec.key, spec.fallback);
      var st = tab.state || {};
      if (tab.kind === "browser") {
        var host = String(st.title || st.host || "");
        if (host) return full || host.length <= 18 ? host : host.slice(0, 18) + "…";
      }
      if (tab.kind === "files" && st.dir) {
        var parts = String(st.dir).split("/");
        var last = parts[parts.length - 1] || parts[parts.length - 2] || "";
        if (last) return last;
      }
      return base;
    }

    function open(kind, initState) {
      var spec = kindSpec(kind);
      if (!spec) return null;
      S.seq += 1;
      var tab = {
        id: "t" + Date.now().toString(36) + "-" + S.seq,
        kind: kind,
        state: (initState && typeof initState === "object") ? initState : {}
      };
      S.tabs.push(tab);
      S.active = tab.id;
      S.menuOpen = false;
      render();
      emit("open");
      return tab;
    }

    function activate(id) {
      if (indexOf(id) === -1) return false;
      if (S.active === id) return true;
      S.active = id;
      S.menuOpen = false;
      render();
      emit("activate");
      return true;
    }

    function close(id) {
      var i = indexOf(id);
      if (i === -1) return false;
      S.tabs.splice(i, 1);
      if (S.active === id) {
        // Closing the active tab lands on its neighbour, never on a new tab
        // nobody asked for; closing the LAST one lands on the empty state.
        var next = S.tabs[i] || S.tabs[i - 1] || null;
        S.active = next ? next.id : "";
      }
      // v3.0 W3 (K-05): open() and activate() already collapsed the menu; a
      // CLOSE did not, so closing the last tab left the six menu entries
      // floating over the six cards. The menu belongs to the tab set, and a
      // tab set that just changed is not a place to keep it open.
      S.menuOpen = false;
      render();
      emit("close");
      return true;
    }

    function closeAll() {
      S.tabs = [];
      S.active = "";
      S.menuOpen = false;
      render();
      emit("close");
    }

    /// Merge into one tab's own state (url, path, scroll …). `quiet` keeps the
    /// strip from repainting on a scroll position — the panel is not renamed by
    /// scrolling, and a repaint would steal the wheel.
    function patch(id, p, quiet) {
      var i = indexOf(id);
      if (i === -1 || !p) return false;
      var st = S.tabs[i].state || {};
      Object.keys(p).forEach(function (k) { st[k] = p[k]; });
      S.tabs[i].state = st;
      if (!quiet) render();
      save();
      return true;
    }

    /// Apply a persisted blob. Anything unusable is dropped; if the remembered
    /// active tab is gone, the first tab becomes active.
    function hydrate(raw) {
      var data = (raw && typeof raw === "object") ? raw : {};
      var list = Array.isArray(data.tabs) ? data.tabs : [];
      var tabs = [];
      list.forEach(function (item) {
        var tab = normalizeTab(item);
        if (tab) tabs.push(tab);
      });
      S.tabs = tabs;
      var want = String(data.active || "");
      S.active = indexOf(want) !== -1 ? want : (tabs[0] ? tabs[0].id : "");
      // Ids are stable across restarts; a new tab must not collide with one
      // that came back from disk.
      tabs.forEach(function (tb) {
        var n = parseInt(String(tb.id).split("-").pop(), 36);
        if (n > S.seq) S.seq = n;
      });
      return snapshot();
    }

    function load(done) {
      if (!store || typeof store.load !== "function") {
        if (done) done(snapshot());
        return;
      }
      try {
        store.load(function (raw) {
          hydrate(raw);
          render();
          if (done) done(snapshot());
        });
      } catch (e) {
        if (done) done(snapshot());
      }
    }

    // ---------------------------------------------------------------- render
    function icon(doc, id, cls) {
      // createElementNS is absent in the bare DOM shim; the element is the same
      // thing there, and the page always has the namespaced call.
      var svg = doc.createElementNS
        ? doc.createElementNS("http://www.w3.org/2000/svg", "svg")
        : doc.createElement("svg");
      svg.setAttribute("class", cls || "ic sm");
      svg.setAttribute("viewBox", "0 0 24 24");
      svg.setAttribute("aria-hidden", "true");
      svg.innerHTML = '<use href="#' + id + '"/>';
      return svg;
    }

    function entryButton(kind, cls) {
      var spec = kindSpec(kind);
      var b = doc.createElement("button");
      b.type = "button";
      b.className = cls;
      b.setAttribute("data-kind", kind);
      b.appendChild(icon(doc, spec.icon));
      var span = doc.createElement("span");
      span.className = "ws-entry-label";
      span.textContent = label(spec.key, spec.fallback);
      b.appendChild(span);
      b.addEventListener("click", function () { open(kind); });
      return b;
    }

    /// The six cards. The box is remembered, so a repaint that changed nothing
    /// (an activity dot, a save) does not replay their entrance.
    function renderEmpty(host) {
      var box = doc.createElement("div");
      box.className = "ws-empty";
      var title = doc.createElement("div");
      title.className = "ws-empty-title";
      title.textContent = label("ws.empty.title", "Choose a panel to open on the right");
      box.appendChild(title);
      var grid = doc.createElement("div");
      grid.className = "ws-empty-grid";
      KINDS.forEach(function (k) { grid.appendChild(entryButton(k.kind, "ws-entry")); });
      box.appendChild(grid);
      host.appendChild(box);
      S.empty = box;
      return box;
    }

    // ------------------------------------------------------- v3.0 W3: motion
    //
    // A tab is now a NODE WITH AN IDENTITY. render() used to empty the strip and
    // rebuild every button, so nothing could animate: the node the user was
    // looking at was replaced by a different node a frame later, and the + menu
    // was rebuilt underneath the pointer. The rules below are the whole design,
    // in the order they matter:
    //
    //   1. render() RECONCILES by data-id and never rebuilds a live tab.
    //   2. A node carrying ws-tab-leaving is NOT a reuse candidate. Rapid
    //      clicks must not resurrect a tab that is already on its way out.
    //   3. A leaving node is taken OUT OF FLOW at its measured box, so its
    //      shrinking width cannot drag the + button (or its neighbours) with it.
    //   4. Only the tab itself is disabled while it animates; the + stays
    //      clickable, and five clicks on it are five cheap reconciles.
    //   5. The DOM shim has no window and no frames: motion is skipped there and
    //      a removal is synchronous, which is what those suites assert on.
    var DUR = { enter: 140, leave: 120, menuIn: 120, menuOut: 100 };

    /// The browsing window, or null under the shim (which has a document and
    /// nothing else). Motion without a window is timers with no layout.
    function view() {
      try { return doc && doc.defaultView ? doc.defaultView : null; } catch (e) { return null; }
    }

    /// Motion runs wherever there is a window with frames. Reduced motion is
    /// the STYLESHEET's job (all four motions become 1ms and lose their
    /// translate there); duplicating that here would make the media query dead
    /// code and the two could drift apart.
    function canAnimate() {
      var w = view();
      return !!(w && w.requestAnimationFrame);
    }

    function hasClass(node, cls) {
      return !!(node && node.classList && node.classList.contains(cls));
    }

    /// A timer that degrades to "run now" where there is no event loop (the
    /// Rust suites run the shipped file in boa, which has no setTimeout), so a
    /// removal never depends on a callback that host will never fire.
    function later(fn, ms) {
      var w = view();
      if (w && w.setTimeout) return w.setTimeout(fn, ms);
      try { return setTimeout(fn, ms); } catch (e) { fn(); return 0; }
    }

    function forget(node) {
      for (var i = 0; i < S.ghost.length; i += 1) {
        if (S.ghost[i] === node) { S.ghost.splice(i, 1); break; }
      }
    }

    function detach(node) {
      if (!node) return;
      forget(node);
      var parent = node.parentElement || node.parentNode || null;
      if (parent && parent.removeChild) parent.removeChild(node);
    }

    /// Keep a node that is animating out, and remove it when the animation
    /// ends — with a timeout fallback, because an interrupted or never-started
    /// animation must not leave a corpse in the strip for ever.
    function bury(node, ms) {
      S.ghost.push(node);
      var done = false;
      function end(ev) {
        if (done) return;
        if (ev && ev.target && ev.target !== node) return;
        if (ev && ev.animationName && !/-out$/.test(ev.animationName)) return;
        done = true;
        detach(node);
      }
      if (node.addEventListener) node.addEventListener("animationend", end);
      later(end, ms);
    }

    /// Put a node where the model says, without re-inserting one that is
    /// already there (a re-insert restarts its animation).
    function place(host, node, prev) {
      if (node.parentElement !== host) { host.appendChild(node); return; }
      if (!prev) {
        var first = host.firstChild;
        if (first !== undefined && first !== node) host.insertBefore(node, first || null);
        return;
      }
      var next = prev.nextSibling;
      if (next === undefined) return; // no sibling API (shim): append order is enough
      if (next !== node) host.insertBefore(node, next || null);
    }

    /// Remove the children of a layer, but refuse a layer that CONTAINS another
    /// host we paint into — the same refusal clearOwned makes. The + menu layer
    /// never holds the strip or the cards; a caller that hands us a host which
    /// does must not lose them to a repaint.
    function sweep(host) {
      if (!host || !host.children) return;
      var others = [S.emptyRoot, S.empty, S.strip, S.add];
      for (var k = 0; k < others.length; k += 1) {
        if (others[k] && others[k] !== host && owns(host, others[k])) return;
      }
      var kids = Array.prototype.slice.call(host.children);
      for (var i = 0; i < kids.length; i += 1) {
        if (kids[i] === S.menu) continue;
        if (S.ghost.indexOf(kids[i]) !== -1) continue;
        detach(kids[i]);
      }
    }

    /// Everything about a tab that the MODEL owns (not its children's nodes).
    function syncTab(node, tab) {
      node.setAttribute("aria-selected", tab.id === S.active ? "true" : "false");
      node.setAttribute("data-kind", tab.kind);
      // v3.0 R10-A3: when the strip is squeezed the tab keeps its icon and the
      // label collapses; the full name stays reachable as a tooltip.
      node.setAttribute("title", titleOf(tab, true));
      if (node._wsTitle) node._wsTitle.textContent = titleOf(tab);
      // Activity dot (the terminal or a sub-agent is doing something). It is
      // per KIND, so switching tabs keeps it.
      var on = !!S.dots[tab.kind];
      if (on && !node._wsDot) {
        var dot = doc.createElement("span");
        dot.className = "ws-dot on";
        // The dot's localised tooltip is set here, from the same two keys the
        // old five fixed tabs carried.
        var dotKey = tab.kind === "agents" ? "ws.agents.activity" : "ws.term.activity";
        dot.setAttribute("data-i18n-title", dotKey);
        dot.setAttribute("title", label(dotKey, "activity"));
        node.insertBefore(dot, node._wsTitle || null);
        node._wsDot = dot;
      } else if (!on && node._wsDot) {
        detach(node._wsDot);
        node._wsDot = null;
      }
    }

    function buildTab(tab) {
      var spec = kindSpec(tab.kind);
      var b = doc.createElement("button");
      b.type = "button";
      b.className = "ws-tab";
      b.setAttribute("role", "tab");
      b.setAttribute("data-kind", tab.kind);
      b.setAttribute("data-id", tab.id);
      b.setAttribute("title", titleOf(tab, true));
      b.appendChild(icon(doc, spec.icon));
      var span = doc.createElement("span");
      span.className = "ws-tab-title";
      span.textContent = titleOf(tab);
      b.appendChild(span);
      b._wsTitle = span;
      var x = doc.createElement("span");
      x.className = "ws-tab-x";
      x.setAttribute("role", "button");
      x.setAttribute("tabindex", "0");
      x.setAttribute("data-close", tab.id);
      x.setAttribute("aria-label", label("ws.tab.close", "Close"));
      x.textContent = "×";
      // The × closes on its OWN listener as well as through the tab button: a
      // pointer event reaches it directly, and a bare test harness has no
      // bubbling, so the model must not depend on the parent to see it.
      x.addEventListener("click", function (ev) {
        if (ev && ev.stopPropagation) ev.stopPropagation();
        close(tab.id);
      });
      b.appendChild(x);
      b.addEventListener("click", function (ev) {
        var t = ev && ev.target;
        if (t && t.getAttribute && t.getAttribute("data-close")) {
          if (ev && ev.stopPropagation) ev.stopPropagation();
          close(t.getAttribute("data-close"));
          return;
        }
        activate(tab.id);
      });
      return b;
    }

    /// Enter: 140ms. The class is added on the NEXT frame on purpose — the node
    /// is laid out at its real width first, so a SYNCHRONOUS measurement (the
    /// geometry harness, any test) sees a tab and not a zero-width seed, while
    /// the first frame that is actually PAINTED already carries the animation.
    function enterTab(node) {
      if (!canAnimate()) return;
      var w = view();
      w.requestAnimationFrame(function () {
        // Gone (closed) before the first frame: nothing to animate.
        if (!node.parentElement || hasClass(node, "ws-tab-leaving")) return;
        node.classList.add("ws-tab-enter");
        var done = false;
        function end(ev) {
          if (done) return;
          if (ev && ev.target && ev.target !== node) return;
          if (ev && ev.animationName && !/-in$/.test(ev.animationName)) return;
          done = true;
          // Dropping the class is what re-enables the tab: ws-tab-enter is the
          // only thing that makes it non-clickable while it moves.
          if (node.classList) node.classList.remove("ws-tab-enter");
        }
        if (node.addEventListener) node.addEventListener("animationend", end);
        later(end, DUR.enter + 80);
      });
    }

    /// Leave: 120ms, and the node is removed only when the animation ends.
    /// Taking it out of flow at its measured box is what keeps the + still.
    function leaveTab(node) {
      if (!node || hasClass(node, "ws-tab-leaving")) return;
      node.classList.remove("ws-tab-enter");
      node.setAttribute("aria-hidden", "true");
      node.classList.add("ws-tab-leaving");
      if (!node.getBoundingClientRect || !S.root) { detach(node); return; }
      try {
        var box = node.getBoundingClientRect();
        var hostBox = S.root.getBoundingClientRect();
        var wide = Math.max(0, Math.round(box.width));
        node.style.position = "absolute";
        node.style.left = Math.round(box.left - hostBox.left) + "px";
        node.style.top = Math.round(box.top - hostBox.top) + "px";
        node.style.width = wide + "px";
        node.style.height = Math.max(0, Math.round(box.height)) + "px";
        node.style.margin = "0";
        if (node.style.setProperty) node.style.setProperty("--ws-tab-w", wide + "px");
      } catch (e) { /* no layout: the class alone still fades it out */ }
      if (!canAnimate()) { detach(node); return; }
      bury(node, DUR.leave + 140);
    }

    /// The strip and the + exist once and are kept: they are the shell every
    /// reconcile paints into. The + is a SIBLING of the scrolling strip, never
    /// its last child, so it can never be scrolled out of reach.
    function shell() {
      var root = S.root;
      if (!S.strip || S.strip.parentElement !== root) {
        // #ws-tabs is ours alone (index.html renders it empty). Rebuilding the
        // shell means any child left in it is stale — including a strip from a
        // previous model instance painting the same host.
        clearHost(root);
        S.strip = null;
        S.add = null;
        var strip = doc.createElement("div");
        strip.className = "ws-tabstrip";
        strip.setAttribute("role", "tablist");
        root.appendChild(strip);
        S.strip = strip;
      }
      if (!S.add || S.add.parentElement !== root) {
        var add = doc.createElement("button");
        add.type = "button";
        add.className = "ws-tab-add";
        add.setAttribute("aria-label", label("ws.tab.add", "New tab"));
        add.setAttribute("title", label("ws.tab.add", "New tab"));
        add.setAttribute("data-ws-add", "1");
        add.textContent = "+";
        add.addEventListener("click", function (ev) {
          if (ev && ev.stopPropagation) ev.stopPropagation();
          // K-05: the flag is the only state; the DOM follows on the next line,
          // and a click on the + can never leave a second menu behind.
          S.menuOpen = !S.menuOpen;
          render();
        });
        root.appendChild(add);
        S.add = add;
      }
      S.add.setAttribute("aria-expanded", S.menuOpen ? "true" : "false");
      return S.strip;
    }

    /// The reconcile. In model order: reuse, update, insert; anything in the DOM
    /// that the model no longer has is sent out through leaveTab().
    function syncStrip() {
      var strip = S.strip;
      var alive = {};
      S.tabs.forEach(function (tab) { alive[tab.id] = true; });
      Object.keys(S.nodes).forEach(function (id) {
        if (alive[id]) return;
        var node = S.nodes[id];
        delete S.nodes[id];
        leaveTab(node);
      });
      var prev = null;
      S.tabs.forEach(function (tab) {
        var node = S.nodes[tab.id];
        if (!node || node.parentElement !== strip || hasClass(node, "ws-tab-leaving")) {
          node = buildTab(tab);
          S.nodes[tab.id] = node;
          strip.appendChild(node);
          enterTab(node);
        }
        syncTab(node, tab);
        place(strip, node, prev);
        prev = node;
      });
    }

    /// The + menu: opened with a 120ms fade + 4px rise, closed with 100ms.
    /// It lives in its own layer, so clearing it can only ever remove a menu.
    function paintMenu() {
      var layer = S.menuRoot;
      if (!layer) { S.menu = null; return; }
      if (!S.menuOpen) { closeMenu(); return; }
      if (S.menu) {
        if (hasClass(S.menu, "ws-addmenu-closing")) {
          // Reopened while the old one was still fading: the new menu wins.
          detach(S.menu);
          S.menu = null;
        } else if (S.menu.parentElement === layer) {
          return; // already on screen, and re-inserting would restart its fade
        } else {
          S.menu = null;
        }
      }
      sweep(layer);
      var menu = doc.createElement("div");
      menu.className = "ws-addmenu";
      menu.setAttribute("role", "menu");
      menu.setAttribute("data-ws-menu", "1");
      KINDS.forEach(function (k) { menu.appendChild(entryButton(k.kind, "ws-entry ws-menu-entry")); });
      var add = S.add;
      // Land under the + , not under the strip's first pixel. The shim has no
      // layout, so this is only attempted where the API exists.
      try {
        if (menu.style && layer.getBoundingClientRect && add && add.getBoundingClientRect) {
          var layerBox = layer.getBoundingClientRect();
          var addBox = add.getBoundingClientRect();
          var left = Math.round(addBox.left - layerBox.left);
          var span = Math.max(0, Math.round((layerBox.width || 0) - 176));
          menu.style.left = Math.max(0, Math.min(left, span)) + "px";
        }
      } catch (e) { /* no layout: the layer's left is already right */ }
      layer.appendChild(menu);
      S.menu = menu;
    }

    /// Close the + menu: 100ms out, out of the hit test from the first frame.
    function closeMenu() {
      var node = S.menu;
      if (!node) return;
      S.menu = null;
      if (!canAnimate()) { detach(node); return; }
      node.classList.add("ws-addmenu-closing");
      node.setAttribute("aria-hidden", "true");
      bury(node, DUR.menuOut + 120);
    }

    /// The empty state is not a tab set: the strip, the + and every node that
    /// belonged to them go away synchronously.
    function teardownStrip() {
      Object.keys(S.nodes).forEach(function (id) { detach(S.nodes[id]); });
      S.nodes = {};
      while (S.ghost.length) detach(S.ghost[0]);
      detach(S.strip);
      detach(S.add);
      S.strip = null;
      S.add = null;
    }

    /// Paint the six cards, unless they are already exactly there.
    function paintEmpty(host) {
      if (!host) return;
      if (S.empty && S.empty.parentElement === host) return;
      clearOwned(host, [S.menuRoot]);
      renderEmpty(host);
    }

    /// Is `other` the same node as `host`, or inside it? Walks the parent
    /// chain by identity (the shim has parentElement, not contains).
    function owns(host, other) {
      var n = other;
      while (n) {
        if (n === host) return true;
        n = n.parentElement || n.parentNode || null;
      }
      return false;
    }

    /// Remove every child of a host. The DOM shim used by the tests has no
    /// `firstChild`, so the fallback clears through `children` — without it the
    /// tests measured accumulated nodes instead of the model's tabs.
    function clearHost(host) {
      if (!host) return;
      if (host.firstChild !== undefined) {
        while (host.firstChild) host.removeChild(host.firstChild);
        return;
      }
      while (host.children && host.children.length) host.removeChild(host.children[0]);
    }

    /// Clear ONE layer, and only when that layer is ours alone.
    ///
    /// A host that CONTAINS another host we paint into is never ours: in the
    /// real page #ws-empty lives inside #ws-body, so clearing the body removed
    /// the empty state's own node — the six cards were then drawn into a
    /// detached element and the panel showed an empty box. The body also holds
    /// the six panel views, so every repaint deleted those too.
    ///
    /// The guard is deliberately a refusal, not a relocation: if a caller hands
    /// us a host we must not clear, the stale menu stays in the DOM and the
    /// nested-host test goes red instead of the bug coming back silently.
    function clearOwned(host, keep) {
      if (!host) return;
      for (var i = 0; i < keep.length; i += 1) {
        var other = keep[i];
        if (other && other !== host && owns(host, other)) return;
      }
      clearHost(host);
    }

    /// Draw the strip, or the empty state. Called after every change.
    ///
    /// Three hosts on purpose, matching the page's nesting exactly:
    ///
    ///   #ws-tabs   the strip (inside the header)
    ///   #ws-menu   the + menu's own zero-height layer (inside the header)
    ///   #ws-empty  a child of #ws-body, holding the six cards
    ///
    /// `render` NEVER clears the body. The body is the panels' container, not a
    /// layer of this model.
    function render(stripHost, emptyHost, menuHost) {
      if (stripHost) S.root = stripHost;
      if (emptyHost) S.emptyRoot = emptyHost;
      if (menuHost) S.menuRoot = menuHost;
      var root = S.root;
      if (!root) return;
      var empty = S.emptyRoot || root;
      if (!S.tabs.length) {
        // Empty is a real state: no strip, no +, and the + menu is not a place
        // to be either. K-05: closing the last tab used to leave the menu
        // hanging over the six cards, because render() returned before the
        // menu layer was repainted.
        S.menuOpen = false;
        teardownStrip();
        S.empty = null;
        paintEmpty(empty);
        closeMenu();
        return;
      }
      // The cards go away with the first tab. The empty HOST is ours; the body
      // it lives in is not, and render() never clears that.
      if (empty && empty !== root) {
        if (S.empty || (empty.children && empty.children.length)) clearOwned(empty, [S.menuRoot]);
        S.empty = null;
      }
      shell();
      syncStrip();
      paintMenu();
    }

    /// Is `node` inside an element carrying `marker`? Walks the parent chain by
    /// attribute, not by identity: after a repaint the node that the browser is
    /// dispatching on is the one that was removed from the tree.
    function inside(node, marker) {
      var n = node;
      while (n && typeof n.getAttribute === "function") {
        if (n.getAttribute(marker) === "1") return true;
        n = n.parentElement || n.parentNode || null;
      }
      return false;
    }

    /// Close the + menu from anywhere. Returns whether it was open.
    function dismissMenu() {
      if (!S.menuOpen) return false;
      S.menuOpen = false;
      render();
      return true;
    }

    /// v3.0 R10-A2: two close paths the + did not have. A click outside the
    /// strip and outside the menu, and Escape — both on the document, because
    /// "anywhere else" is the whole point.
    function onDocumentClick(ev) {
      if (!S.menuOpen) return;
      var t = ev && ev.target;
      if (inside(t, "data-ws-add") || inside(t, "data-ws-menu")) return;
      dismissMenu();
    }

    function onDocumentKey(ev) {
      if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
      if (!ev || ev.key !== "Escape") return;
      if (dismissMenu() && typeof ev.preventDefault === "function") ev.preventDefault();
    }

    if (doc && typeof doc.addEventListener === "function") {
      doc.addEventListener("click", onDocumentClick);
      doc.addEventListener("keydown", onDocumentKey);
    }

    /// Turn the activity dot of one kind on or off.
    function setDot(kind, on) {
      var want = !!on;
      if (!!S.dots[kind] === want) return;
      S.dots[kind] = want;
      render();
    }

    return {
      kinds: KINDS,
      setDot: setDot,
      state: snapshot,
      activeTab: activeTab,
      titleOf: titleOf,
      open: open,
      activate: activate,
      close: close,
      closeAll: closeAll,
      patch: patch,
      hydrate: hydrate,
      load: load,
      render: render,
      dismissMenu: dismissMenu,
      save: save
    };
  }

  return { create: create, KINDS: KINDS, normalizeTab: normalizeTab };
});
