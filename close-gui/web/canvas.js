// v3.0 R8-F1: canvas — file cards laid out on a grid you can pan and marquee.
//
// What a conversation produces is files: a screenshot, a report, a patch. The
// workbench could list them (Files) and diff them (Review) but there was no place
// to PUT three of them side by side and then talk about them. This pane is that
// place, and nothing else: no freehand drawing, no zoom, no connectors. Three
// verbs — put a card down, send its path to the composer, take it off — plus
// the two motions a grid needs (pan, marquee) and one way to start over.
//
// The model is injected (document, load/save, onAddToChat) exactly like
// ws-tabs.js, so the shipped file runs unchanged under the DOM shim in tests.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseCanvas = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  function tt(key, fallback) {
    try {
      if (typeof t === "function") {
        var v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) { /* no dictionary under the shim */ }
    return fallback;
  }

  function baseName(p) {
    var parts = String(p || "").split("/");
    return parts[parts.length - 1] || String(p || "");
  }

  function filled(template, n) {
    return String(template).split("{n}").join(String(n));
  }

  /// The grid is persisted as a plain list of paths. Anything else (an object,
  /// a number, an entry without a path) is dropped on the way in: the file is
  /// user-writable and survives restarts, so it is validated like ws-tabs does.
  function normalizeCards(raw) {
    var out = [];
    var seen = {};
    if (!Array.isArray(raw)) return out;
    raw.forEach(function (c) {
      var path = typeof c === "string" ? c : (c && c.path);
      path = String(path || "");
      if (!path || seen[path]) return;
      seen[path] = true;
      out.push({ path: path });
    });
    return out;
  }

  function create(opts) {
    opts = opts || {};
    var doc = opts.document;
    var onAddToChat = typeof opts.onAddToChat === "function" ? opts.onAddToChat : function () {};
    var load = typeof opts.load === "function" ? opts.load : function (cb) { cb(null); };
    var save = typeof opts.save === "function" ? opts.save : function () {};

    var S = {
      cards: [],
      selected: {},
      tool: "grab",
      pan: { x: 0, y: 0 },
      host: null,
      stage: null,
      grid: null,
      picker: null,
      drag: null,
      marquee: null,
    };

    function emit() {
      try { save(snapshot()); } catch (e) { /* quota / offline: the grid still works */ }
    }

    function snapshot() {
      return { version: 1, cards: S.cards.map(function (c) { return { path: c.path }; }), view: viewState() };
    }

    function el(tag, cls, text) {
      var node = doc.createElement(tag);
      // className, not setAttribute("class"): the DOM shim (and one old
      // WebView) only keeps classList in sync through the property.
      if (cls) node.className = cls;
      if (text != null) node.textContent = text;
      return node;
    }

    /// Empty a container. innerHTML alone is not enough: the DOM shim keeps
    /// children separately, so a repaint that only cleared innerHTML stacked a
    /// new grid on top of the old one (six cards for three).
    function clearNode(node) {
      if (!node) return;
      node.innerHTML = "";
      while (node.children && node.children.length) node.removeChild(node.children[0]);
    }

    function count() { return S.cards.length; }

    function add(path) {
      path = String(path || "").trim();
      if (!path) return false;
      for (var i = 0; i < S.cards.length; i += 1) {
        if (S.cards[i].path === path) return false;
      }
      S.cards.push({ path: path });
      emit();
      paint();
      return true;
    }

    function remove(path) {
      var before = S.cards.length;
      S.cards = S.cards.filter(function (c) { return c.path !== path; });
      delete S.selected[path];
      if (S.cards.length !== before) {
        emit();
        paint();
        return true;
      }
      return false;
    }

    function clear() {
      S.cards = [];
      S.selected = {};
      S.pan = { x: 0, y: 0 };
      emit();
      paint();
    }

    function setTool(tool) {
      S.tool = tool === "select" ? "select" : "grab";
      paint();
    }

    /// Panel-wide state kept with the tab. A scroll offset is meaningless in a
    /// panned grid, so the pan and the active tool are what a reopened tab
    /// restores.
    function viewState() {
      return { tool: S.tool, pan: { x: S.pan.x, y: S.pan.y } };
    }

    function applyViewState(st) {
      if (!st || typeof st !== "object") return;
      S.tool = st.tool === "select" ? "select" : "grab";
      if (st.pan && typeof st.pan.x === "number" && typeof st.pan.y === "number") {
        S.pan = { x: st.pan.x, y: st.pan.y };
      }
      paint();
    }

    // ------------------------------------------------------------ the cards
    function card(path) {
      var box = el("div", "cv-card");
      box.setAttribute("data-path", path);
      if (S.selected[path]) box.setAttribute("data-selected", "1");
      box.appendChild(el("span", "cv-card-name", baseName(path)));
      var sub = el("span", "cv-card-path", path);
      sub.setAttribute("title", path);
      box.appendChild(sub);

      var acts = el("div", "cv-card-actions");
      var toChat = el("button", "cv-card-btn cv-to-chat", tt("ws.canvas.toChat", "To chat"));
      toChat.setAttribute("type", "button");
      // Listeners live on the elements, not on the pane: a delegated handler
      // would have to survive every repaint and would double-fire otherwise.
      toChat.addEventListener("click", function (ev) {
        if (ev && ev.stopPropagation) ev.stopPropagation();
        onAddToChat(path);
      });
      acts.appendChild(toChat);

      var off = el("button", "cv-card-btn cv-remove", tt("ws.canvas.remove", "Remove"));
      off.setAttribute("type", "button");
      off.addEventListener("click", function (ev) {
        if (ev && ev.stopPropagation) ev.stopPropagation();
        remove(path);
      });
      acts.appendChild(off);

      box.appendChild(acts);
      // Select mode: a click on the card toggles its selection.
      box.addEventListener("click", function () {
        if (S.tool !== "select") return;
        if (S.selected[path]) delete S.selected[path];
        else S.selected[path] = true;
        paint();
      });
      return box;
    }

    function paint() {
      if (!S.host) return;
      clearNode(S.host);
      S.host.appendChild(toolbar());

      var stage = el("div", "cv-stage");
      stage.setAttribute("data-tool", S.tool);
      S.stage = stage;

      var grid = el("div", "cv-grid");
      grid.setAttribute("style", "transform: translate(" + S.pan.x + "px," + S.pan.y + "px)");
      S.grid = grid;
      if (!S.cards.length) {
        grid.appendChild(el("div", "cv-empty", tt("ws.canvas.empty", "Pick a file from Add file to place a card here.")));
      }
      S.cards.forEach(function (c) {
        grid.appendChild(card(c.path));
      });
      stage.appendChild(grid);
      S.host.appendChild(stage);

      var marquee = el("div", "cv-marquee");
      marquee.setAttribute("data-show", "0");
      S.marquee = marquee;
      stage.appendChild(marquee);

      bind(stage);
    }

    function toolbar() {
      var bar = el("div", "cv-toolbar");

      var grab = el("button", "cv-tool" + (S.tool === "grab" ? " on" : ""), tt("ws.canvas.grab", "Pan"));
      grab.setAttribute("type", "button");
      grab.setAttribute("data-tool", "grab");
      grab.addEventListener("click", function () { setTool("grab"); });
      bar.appendChild(grab);

      var select = el("button", "cv-tool" + (S.tool === "select" ? " on" : ""), tt("ws.canvas.select", "Select"));
      select.setAttribute("type", "button");
      select.setAttribute("data-tool", "select");
      select.addEventListener("click", function () { setTool("select"); });
      bar.appendChild(select);

      var n = Object.keys(S.selected).length;
      var label = filled(tt("ws.canvas.count", "{n} cards"), count());
      if (n) label += " · " + filled(tt("ws.canvas.selected", "{n} selected"), n);
      var countEl = el("span", "cv-count", label);
      countEl.setAttribute("data-count", String(count()));
      bar.appendChild(countEl);

      var addBtn = el("button", "cv-add", tt("ws.canvas.add", "Add file"));
      addBtn.setAttribute("type", "button");
      addBtn.addEventListener("click", function () {
        // (path, open): the picker starts at the workspace root and descends.
        if (typeof opts.loadFiles === "function") opts.loadFiles("", openPicker);
      });
      bar.appendChild(addBtn);

      var clearBtn = el("button", "cv-clear", tt("ws.canvas.clear", "Clear all"));
      clearBtn.setAttribute("type", "button");
      clearBtn.setAttribute("data-count", String(count()));
      clearBtn.addEventListener("click", function () { closePicker(); clear(); });
      bar.appendChild(clearBtn);

      return bar;
    }

    // ------------------------------------------------------------- the picker
    // A card without content is a note; a card without a way to add one is a
    // dead pane. The picker lists the workspace through the SAME tree API the
    // Files tab uses, so there is one notion of "the workspace" in the app.
    function openPicker(list) {
      if (!S.host) return;
      closePicker();
      var box = el("div", "cv-picker");
      box.appendChild(el("div", "cv-picker-head", tt("ws.canvas.pick", "Choose a file")));
      var entries = Array.isArray(list) ? list : [];
      if (!entries.length) {
        box.appendChild(el("div", "cv-picker-empty", tt("ws.canvas.pickEmpty", "This folder is empty")));
      }
      entries.forEach(function (e) {
        // Folders are listed too, and open in place. A picker that only saw the
        // top level was useless the moment the file a conversation produced was
        // one directory down.
        var row = el("button", "cv-pick" + (e.dir ? " dir" : ""), (e.dir ? "▸ " : "") + e.name);
        row.setAttribute("type", "button");
        row.setAttribute("data-path", e.path);
        if (e.dir) row.setAttribute("data-dir", "1");
        row.addEventListener("click", function () {
          if (e.dir) {
            if (typeof opts.loadFiles === "function") opts.loadFiles(e.path, openPicker);
            return;
          }
          closePicker();
          add(e.path);
        });
        box.appendChild(row);
      });
      S.picker = box;
      S.host.appendChild(box);
    }

    function closePicker() {
      if (S.picker) { S.picker.remove(); S.picker = null; }
    }

    // ------------------------------------------------------------- the events
    function bind(stage) {
      // Grab: drag the stage to pan. Select: drag on empty space for a marquee.
      stage.addEventListener("pointerdown", function (ev) {
        var cardEl = nearestClass(ev.target, "cv-card");
        if (S.tool === "grab") {
          if (cardEl) return;   // a card is clicked, not panned
          S.drag = { kind: "pan", x: ev.clientX || 0, y: ev.clientY || 0, ox: S.pan.x, oy: S.pan.y };
          return;
        }
        if (S.tool !== "select" || cardEl) return;
        S.drag = { kind: "marquee", x: ev.clientX || 0, y: ev.clientY || 0, cx: ev.clientX || 0, cy: ev.clientY || 0 };
      });

      stage.addEventListener("pointermove", function (ev) {
        if (!S.drag) return;
        var x = ev.clientX || 0;
        var y = ev.clientY || 0;
        if (S.drag.kind === "pan") {
          S.pan = { x: S.drag.ox + (x - S.drag.x), y: S.drag.oy + (y - S.drag.y) };
          if (S.grid) S.grid.setAttribute("style", "transform: translate(" + S.pan.x + "px," + S.pan.y + "px)");
        } else if (S.marquee) {
          S.drag.cx = x;
          S.drag.cy = y;
          var left = Math.min(S.drag.x, x);
          var top = Math.min(S.drag.y, y);
          var w = Math.abs(x - S.drag.x);
          var h = Math.abs(y - S.drag.y);
          S.marquee.setAttribute("data-show", "1");
          S.marquee.setAttribute("style", "left:" + left + "px;top:" + top + "px;width:" + w + "px;height:" + h + "px");
        }
      });

      stage.addEventListener("pointerup", function () {
        var drag = S.drag;
        S.drag = null;
        if (!drag) return;
        if (S.marquee) S.marquee.setAttribute("data-show", "0");
        if (drag.kind === "marquee") {
          selectInRect(
            Math.min(drag.x, drag.cx),
            Math.min(drag.y, drag.cy),
            Math.abs(drag.cx - drag.x),
            Math.abs(drag.cy - drag.y)
          );
        }
      });
    }

    /// Select every card whose on-screen box intersects the rectangle.
    /// A host without layout (the shim) reports no rects, so nothing changes —
    /// which is the truth: there is nothing to point at.
    function selectInRect(x, y, w, h) {
      if (!S.grid || !S.grid.querySelectorAll) return;
      var cards = S.grid.querySelectorAll(".cv-card");
      var hit = {};
      cards.forEach(function (node) {
        var r = node.getBoundingClientRect ? node.getBoundingClientRect() : null;
        if (!r || !r.width || !r.height) return;
        var overlap = !(r.right < x || r.left > x + w || r.bottom < y || r.top > y + h);
        if (!overlap) return;
        var path = attrOf(node, "data-path");
        if (path) hit[path] = true;
      });
      S.selected = hit;
      paint();
    }

    // The shim's Element has no closest()/matches(); these do the same job
    // through children/parentElement so one code path serves both hosts.
    function hasClass(node, cls) {
      if (!node) return false;
      if (node.classList && node.classList.contains && node.classList.contains(cls)) return true;
      return (" " + ((node.getAttribute && node.getAttribute("class")) || "") + " ").indexOf(" " + cls + " ") !== -1;
    }
    function attrOf(node, name) {
      if (!node || !node.getAttribute) return "";
      return node.getAttribute(name) || "";
    }
    function nearestClass(node, cls) {
      var cur = node;
      while (cur) {
        if (hasClass(cur, cls)) return cur;
        cur = cur.parentElement;
      }
      return null;
    }

    function render(host) {
      S.host = host;
      paint();
      return S;
    }

    function arm() {
      // Idempotent: called every time the tab becomes active.
      load(function (blob) {
        var cards = normalizeCards(blob && blob.cards);
        // A first open with nothing saved keeps whatever is already on screen
        // (a card added before the load finished must not be thrown away).
        if (!S.cards.length) S.cards = cards;
        else if (cards.length) {
          S.cards = cards.concat(S.cards.filter(function (c) {
            return !cards.some(function (k) { return k.path === c.path; });
          }));
        }
        if (blob && blob.view) applyViewState(blob.view);
        paint();
      });
    }

    return {
      render: render,
      arm: arm,
      add: add,
      remove: remove,
      clear: clear,
      setTool: setTool,
      selectInRect: selectInRect,
      openPicker: openPicker,
      closePicker: closePicker,
      count: count,
      state: function () { return snapshot(); },
      viewState: viewState,
      applyViewState: applyViewState,
      selected: function () { return Object.keys(S.selected); },
    };
  }

  return { create: create, normalizeCards: normalizeCards };
});


// ---------------------------------------------------------------------------
// The app: build the one instance and wire it to the real endpoints.
//
// Guarded on window/document so the DOM shim (which has neither) still loads
// this file as a pure module. Everything it needs from the app — jsonFetch,
// apiUrl_ — is looked up at call time, so a pane can never be the reason the
// shell fails to boot.
// ---------------------------------------------------------------------------
if (typeof window !== "undefined" && typeof document !== "undefined" && window.CloseCanvas) {
  (function () {
    "use strict";

    // The app's own request helper lives inside workspace.js's closure, so this
    // file carries the four lines it needs. Same rule as app-core: the token
    // rides the Authorization header, never the URL.
    function url(path) {
      var base = "";
      try { if (typeof API_BASE === "string") base = API_BASE; } catch (e) {}
      return base + path;
    }
    function fetchJSON(path, init) {
      init = init || {};
      var headers = {};
      var extra = init.headers || {};
      Object.keys(extra).forEach(function (k) { headers[k] = extra[k]; });
      try {
        if (typeof API_TOKEN === "string" && API_TOKEN) headers.Authorization = "Bearer " + API_TOKEN;
      } catch (e) { /* no token: the request will be refused, loudly */ }
      init.headers = headers;
      return fetch(url(path), init).then(function (r) {
        return r.json().catch(function () { return { ok: false, error: "HTTP " + r.status }; });
      });
    }

    /// Put the card's path in the composer. A path, not a blob: the agent reads
    /// files with its own tools, so the message only has to name one.
    function insertPath(path) {
      var input = document.getElementById("task-input");
      if (!input || !path) return;
      var cur = input.value || "";
      if (cur.indexOf(path) !== -1) { input.focus(); return; }
      var sep = !cur ? "" : (/\n$/.test(cur) ? "" : "\n");
      input.value = cur + sep + path;
      try {
        input.dispatchEvent(new Event("input", { bubbles: true }));
      } catch (e) { /* older WebView: the value is what matters */ }
      input.focus();
      try { input.setSelectionRange(input.value.length, input.value.length); } catch (e) {}
    }

    var inst = CloseCanvas.create({
      document: document,
      onAddToChat: insertPath,
      load: function (cb) {
        fetchJSON("/api/canvas").then(function (d) {
          cb(d && d.state ? d.state : null);
        }).catch(function () { cb(null); });
      },
      save: function (snap) {
        fetchJSON("/api/canvas", {
          method: "PUT",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(snap),
        }).catch(function () { /* the grid still works; the next save retries */ });
      },
      // The picker lists the workspace through the same tree API as Files,
      // one folder at a time.
      loadFiles: function (path, open) {
        var url = "/api/workspace/tree";
        if (path) url += "?path=" + encodeURIComponent(path);
        fetchJSON(url).then(function (r) {
          var entries = r && r.entries ? r.entries : [];
          if (r && r.parent && r.parent !== r.path) {
            entries = [{ name: "..", path: r.parent, dir: true }].concat(entries);
          }
          open(entries);
        }).catch(function () { open([]); });
      },
    });

    // workspace.js drives the pane by these names; they delegate to the one
    // instance so the pane's state survives a tab switch.
    CloseCanvas.render = function (host) { return inst.render(host || document.getElementById("ws-canvas")); };
    CloseCanvas.arm = function () { inst.arm(); };
    CloseCanvas.viewState = function () { return inst.viewState(); };
    CloseCanvas.applyViewState = function (st) { inst.applyViewState(st); };
    CloseCanvas.instance = inst;
  })();
}

