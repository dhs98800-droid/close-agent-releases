/* Close Agent 1.0.107 — embedded workspace.
 *
 * One controller for the right-hand workbench:
 *   Browser  — a cross-origin iframe on the workspace content origin, driven by
 *              the injected bridge (real DOM events) and a visible pointer.
 *   Preview  — text/code/markdown/image/PDF preview of a workspace file.
 *   Files    — a read-only tree of the allowed roots.
 *   Terminal — real `sh -c` runs, streamed; also mirrors the agent's own runs.
 *
 * The panel is a flex sibling of #stage, so the message flow narrows instead of
 * being covered. Its width is integrated by a real spring (below), and the
 * message list keeps its anchor so nothing jumps while the width changes.
 *
 * No build step, no dependency: the app ships plain JS and so does this.
 */
(function () {
  "use strict";

  var STORE_KEY = "close.workspace.v1";
  var MIN_W = 340;
  // v3.0: this table is also the list of tabs setTab accepts — a tab missing
  // here silently falls back to "browser", which is how a new pane looks broken
  // while working perfectly in the markup.
  var HEADS = {
    browser: "Browser", preview: "Preview", files: "Files", terminal: "Terminal",
    agents: "Sub-agents"
  };

  // ---------------------------------------------------------------- utilities
  function $(id) {
    return document.getElementById(id);
  }
  function el(tag, cls, text) {
    var n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined && text !== null) n.textContent = text;
    return n;
  }
  function t(key, fallback) {
    try {
      if (typeof window.t === "function") {
        var v = window.t(key);
        if (v && v !== key) return v;
      }
    } catch (e) {}
    return fallback;
  }
  function reduceMotion() {
    try {
      return window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    } catch (e) {
      return false;
    }
  }
  function bytes(n) {
    if (!n && n !== 0) return "";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(n < 10240 ? 1 : 0) + " KB";
    return (n / 1048576).toFixed(1) + " MB";
  }
  function baseName(p) {
    if (!p) return "";
    var parts = String(p).split(/[\\/]/);
    return parts[parts.length - 1] || p;
  }
  function dirName(p) {
    if (!p) return "";
    var s = String(p).replace(/[\\/]+$/, "");
    var i = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
    return i > 0 ? s.slice(0, i) : s;
  }
  function api(path, opts) {
    return fetch(apiUrl_(path), opts);
  }
  function apiUrl_(p) {
    // v1.0.109-C: idempotent on purpose.
    //
    // Callers hand us `window.apiUrl(path)` results, which are already absolute
    // in the desktop shell (API_BASE is injected there). Prefixing again produced
    // `http://127.0.0.1:PORT` + `http://127.0.0.1:PORT/api/...` — a URL WebKit
    // rejects outright, so EVERY workspace request died before it left the page.
    // In a plain browser API_BASE is empty and the double prefix was invisible,
    // which is why the acceptance harness never saw it (1.0.107 → 1.0.108).
    if (/^https?:\/\//i.test(p)) return p;
    return typeof window.apiUrl === "function" ? window.apiUrl(p) : p;
  }
  function jsonFetch(path, opts) {
    return api(path, opts).then(function (r) {
      return r.json().catch(function () {
        return { ok: false, error: "HTTP " + r.status };
      });
    });
  }
  function postJSON(path, body) {
    return jsonFetch(path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body || {}),
    });
  }
  function debounce(fn, ms) {
    var h = null;
    return function () {
      clearTimeout(h);
      h = setTimeout(fn, ms);
    };
  }

  // ------------------------------------------------------------------- state
  var S = {
    open: false,
    tab: "browser",
    width: 520,
    zoom: 1,
    roots: [],
    cwd: "",
    home: "",
    origin: "",
    filesDir: "",
    browser: { url: "", kind: "", title: "", history: [], hi: -1, loading: false, ready: false },
    previewPath: "",
    // v3.0 R7-C: the terminal tab has two views — terminal and review.
    subview: "term",
    termHistory: [],
    delivered: [],
  };

  function saveState() {
    try {
      localStorage.setItem(
        STORE_KEY,
        JSON.stringify({
          // R23-B: the panel's open/closed state is NOT persisted. A cold start
          // is always closed, and the panel opens only from the toolbar button
          // or a workbench tool call. What is persisted is the panel's content:
          // which tabs exist, which one is active, how wide the panel is, and
          // each tab's own view (url / path / scroll).
          tab: S.tab,
          width: S.width,
          zoom: S.zoom,
          filesDir: S.filesDir,
          browserUrl: S.browser.url,
          browserKind: S.browser.kind,
          browserHistory: S.browser.history.slice(-25),
          browserHi: S.browser.hi,
          previewPath: S.previewPath,
          termHistory: S.termHistory.slice(-120),
          // v1.0.109-C: where the renderer got to in the item log. A reload
          // resumes from here instead of replaying (or losing) the tail.
          cursor: STREAM.cursor,
        })
      );
    } catch (e) {}
  }
  function loadState() {
    try {
      var raw = localStorage.getItem(STORE_KEY);
      if (!raw) return;
      var v = JSON.parse(raw);
      if (!v || typeof v !== "object") return;
      if (typeof v.width === "number" && v.width > 200) S.width = v.width;
      if (typeof v.zoom === "number" && v.zoom >= 0.25 && v.zoom <= 3) S.zoom = v.zoom;
      if (HEADS[v.tab]) S.tab = v.tab;
      if (typeof v.filesDir === "string") S.filesDir = v.filesDir;
      if (typeof v.previewPath === "string") S.previewPath = v.previewPath;
      if (Array.isArray(v.termHistory)) S.termHistory = v.termHistory;
      if (typeof v.cursor === "number" && v.cursor >= 0) STREAM.cursor = v.cursor;
      // R23-B: a payload written by an older build may still carry `open`. It
      // is ignored on purpose — restoring it is exactly the "panel comes back
      // open by itself" behaviour this round removes.
      if (typeof v.browserUrl === "string") {
        S.browser.url = v.browserUrl;
        S.browser.kind = v.browserKind || (/^https?:/i.test(v.browserUrl) ? "remote" : "file");
        S.browser.history = Array.isArray(v.browserHistory) ? v.browserHistory : [];
        S.browser.hi = typeof v.browserHi === "number" ? v.browserHi : S.browser.history.length - 1;
      }
    } catch (e) {}
  }

  // ------------------------------------------------------------------- spring
  /* A damped harmonic oscillator integrated in sub-steps. It drives ONE number
     (the panel width in px); nothing else on the page animates off it. */
  var SA = { value: 0, velocity: 0, target: 0, k: 280, c: 30, m: 1, running: false, last: 0, idle: 0 };
  function springKick() {
    if (SA.running) return;
    SA.running = true;
    SA.last = 0;
    requestAnimationFrame(springTick);
  }
  function springTick(now) {
    var dt = SA.last ? Math.min(0.032, (now - SA.last) / 1000) : 0.016;
    SA.last = now;
    var steps = 4;
    var h = dt / steps;
    for (var i = 0; i < steps; i++) {
      var f = -SA.k * (SA.value - SA.target) - SA.c * SA.velocity;
      SA.velocity += (f / SA.m) * h;
      SA.value += SA.velocity * h;
    }
    var settled = Math.abs(SA.value - SA.target) < 0.4 && Math.abs(SA.velocity) < 3;
    if (settled) {
      SA.value = SA.target;
      SA.velocity = 0;
    }
    applyWidth(SA.value);
    if (settled) {
      springDone();
      SA.running = false;
      return;
    }
    requestAnimationFrame(springTick);
  }
  function applyWidth(px) {
    var panel = $("workspace");
    if (!panel) return;
    // v1.0.118: the spring overshoots below 0 on the way out. `width: -0.3px`
    // is INVALID CSS, so the declaration is dropped and #workspace falls back
    // to `width:auto` for one frame (~500px) before `hidden` lands — that is
    // the "jerk"/flash on close. Clamp at 0 (and treat NaN as 0).
    if (!(px > 0)) px = 0;
    var rounded = Math.round(px * 10) / 10;
    panel.style.setProperty("--ws-w", rounded + "px");
  }
  /* Keep the message-flow anchor: a shrinking column rewraps text, so pin the
     transcript to its previous position (bottom-pinned stays bottom-pinned). */
  function preserveScroll() {
    var dg = $("dialogue");
    if (!dg) return;
    var nearBottom = dg.scrollHeight - dg.scrollTop - dg.clientHeight < 64;
    if (nearBottom) {
      dg.scrollTop = dg.scrollHeight;
    }
  }
  function springDone() {
    var panel = $("workspace");
    if (!panel) return;
    panel.classList.remove("animating");
    if (SA.target <= 0.5) {
      panel.classList.add("hidden");
      panel.setAttribute("aria-hidden", "true");
      panel.classList.remove("leaving");
      restoreFocus();
    } else {
      panel.classList.remove("entering");
      panel.removeAttribute("aria-hidden");
      S.width = Math.round(SA.target);
      saveState();
    }
    preserveScroll();
  }
  function clampWidth(w) {
    var shell = $("workbench") || document.body;
    var avail = shell.clientWidth || window.innerWidth || 1200;
    var max = Math.max(MIN_W, Math.min(1100, avail - 420));
    return Math.max(MIN_W, Math.min(max, w));
  }
  function animateWidth(to) {
    var panel = $("workspace");
    if (!panel) return;
    SA.target = Math.max(0, to);
    if (reduceMotion()) {
      SA.value = SA.target;
      SA.velocity = 0;
      applyWidth(SA.value);
      springDone();
      return;
    }
    panel.classList.add("animating");
    springKick();
  }

  // ---------------------------------------------------------------- pointer
  var P = { x: 0, y: 0, visible: false, node: null, label: null, anim: null, settle: null };
  function pointerNode() {
    if (P.node && document.body.contains(P.node)) return P.node;
    P.node = $("ws-ptr");
    P.label = P.node ? P.node.querySelector(".ws-ptr-label") : null;
    return P.node;
  }
  function pointerHide() {
    var n = pointerNode();
    if (!n) return;
    if (P.anim) {
      cancelAnimationFrame(P.anim);
      P.anim = null;
    }
    if (P.settle) {
      var settleHide = P.settle;
      P.settle = null;
      settleHide({ superseded: true });
    }
    n.classList.remove("on");
    P.visible = false;
    if (P.label) P.label.classList.remove("on");
  }
  function pointerShow() {
    var n = pointerNode();
    if (!n) return;
    n.classList.add("on");
    P.visible = true;
  }
  function pointerSet(x, y) {
    var n = pointerNode();
    if (!n) return;
    P.x = x;
    P.y = y;
    n.style.transform = "translate3d(" + x + "px," + y + "px,0) scale(1)";
  }
  /**
   * Glide the pointer to a local panel coordinate. Distance-proportional
   * duration (220–520ms) with an ease-out cubic, so long moves read as "reach"
   * and short ones as "nudge". Cancellable: a new move replaces the old one.
   */
  function pointerMoveTo(x, y, label) {
    var n = pointerNode();
    if (!n) return Promise.resolve();
    pointerShow();
    if (P.label) {
      if (label) {
        P.label.textContent = label;
        P.label.classList.add("on");
      } else {
        P.label.classList.remove("on");
      }
    }
    var fromX = P.visible ? P.x : x - 24;
    var fromY = P.visible ? P.y : y - 24;
    var dist = Math.sqrt((x - fromX) * (x - fromX) + (y - fromY) * (y - fromY));
    // A second request supersedes the first one. Settle the old promise instead
    // of just cancelling its frame: a stranded promise used to hang for the
    // whole 25s tool timeout even though the move had already happened.
    if (P.anim) {
      cancelAnimationFrame(P.anim);
      P.anim = null;
      if (P.settle) {
        var settleOld = P.settle;
        P.settle = null;
        settleOld({ superseded: true });
      }
    }
    if (reduceMotion() || dist < 2) {
      pointerSet(x, y);
      return Promise.resolve();
    }
    var dur = Math.max(200, Math.min(520, 120 + dist * 0.55));
    return new Promise(function (resolve) {
      var start = 0;
      var finished = false;
      // A hidden or occluded window stops requestAnimationFrame entirely in
      // WebKit — the promise then never settled and the whole tool call died on
      // a timeout even though nothing was wrong. The wall-clock guard settles it.
      var guard = setTimeout(function () {
        pointerSet(x, y);
        done({ x: x, y: y, skipped: true });
      }, dur + 450);
      function done(v) {
        if (finished) return;
        finished = true;
        clearTimeout(guard);
        if (P.anim) cancelAnimationFrame(P.anim);
        P.anim = null;
        if (P.settle === resolve) P.settle = null;
        resolve(v);
      }
      function frame(now) {
        if (finished) return;
        if (!start) start = now;
        var p = Math.min(1, (now - start) / dur);
        var e = 1 - Math.pow(1 - p, 3);
        pointerSet(fromX + (x - fromX) * e, fromY + (y - fromY) * e);
        if (p < 1) P.anim = requestAnimationFrame(frame);
        else done({ x: x, y: y });
      }
      P.settle = resolve;
      P.anim = requestAnimationFrame(frame);
    });
  }
  function pointerPress(on) {
    var n = pointerNode();
    if (!n) return;
    n.classList.toggle("press", !!on);
    if (on) {
      n.classList.remove("ripple");
      void n.offsetWidth;
      n.classList.add("ripple");
    }
  }
  function pointerRest() {
    pointerPress(false);
    setTimeout(function () {
      if (P.label) P.label.classList.remove("on");
    }, 900);
  }

  // ------------------------------------------------------- browser (iframe)
  var B = {
    frame: null,
    wrap: null,
    requests: new Map(),
    seq: 0,
    readyAt: 0,
    url: "",
  };

  function contentOrigin() {
    return S.origin || "";
  }
  // A document's URL is MINTED by the app origin: POST /api/workspace/doc (or
  // /file-url) returns an opaque, expiring handle that names exactly one
  // document. Nothing path-shaped ever reaches the page, so a page cannot
  // rewrite its own URL into another file on disk.
  function mintDoc(kind, target) {
    if (kind === "remote") {
      return postJSON(apiUrl_("/api/workspace/doc"), { url: target }).then(function (r) {
        if (!r || !r.ok) throw new Error((r && r.error) || "could not open that URL");
        return r.url;
      });
    }
    return jsonFetch(apiUrl_("/api/workspace/file-url") + "?path=" + encodeURIComponent(target)).then(
      function (r) {
        if (!r || !r.ok) throw new Error((r && r.error) || "cannot open " + target);
        return r.url;
      }
    );
  }

  function blankDoc() {
    return jsonFetch(apiUrl_("/api/workspace/blank")).then(function (r) {
      return (r && r.url) || "";
    });
  }

  function frameLoad(url) {
    var frame = B.frame;
    if (!frame) return;
    S.browser.loading = true;
    B.readyAt = 0;
    setOverlay("loading", t("ws.loading", "Loading…"));
    frame.setAttribute("src", url);
  }

  // ------------------------------------------------- request deadline budget
  //
  // Every tool → panel request carries `timeout_ms`. The panel must answer
  // inside it, always: an unanswered request used to leave the tool blocked for
  // its whole budget and then fail with a bare timeout, with no way to tell
  // "the event never arrived" from "the page stalled at step 3".
  //
  // v1.0.108: the budget used to live in ONE global (`REQ`), so two overlapping
  // `workspace_*` calls — a sub-agent acting while the main agent reads, or an
  // `act` landing on top of a slow `open` — overwrote each other's deadline and
  // the second `reqBegin` squeezed the first down to the 350 ms floor. The
  // symptom was a random "the page did not respond in time" that pointed at the
  // wrong cause. Two overlapping operations on ONE page cannot interleave
  // meaningfully anyway, so requests are now **serialised**: each carries its
  // own deadline anchored at arrival, and the queue guarantees that only one is
  // ever talking to the frame.
  var JOB = { current: null, queue: [], busy: false, seen: {}, seenOrder: [] };

  // v1.0.109: one request id is handled at most once per page.
  //
  // The server re-sends an unanswered request and the 1.5 s poll replays any
  // request it still has parked, so the same id can arrive two or three times.
  // Without this, a duplicate would open a second job, fight the queue, and
  // answer the tool twice.
  var SEEN_MAX = 128;
  function jobRemember(id) {
    if (!id) return;
    if (!JOB.seen[id]) {
      JOB.seen[id] = true;
      JOB.seenOrder.push(id);
      while (JOB.seenOrder.length > SEEN_MAX) {
        var old = JOB.seenOrder.shift();
        delete JOB.seen[old];
      }
    }
  }

  function reqBegin(job) {
    JOB.current = job;
  }
  function reqEnd() {
    JOB.current = null;
  }
  /** Milliseconds left in the current request, or a generous default outside one. */
  function budgetLeft() {
    var job = JOB.current;
    if (!job || !job.deadline) return 25000;
    return Math.max(0, job.deadline - Date.now());
  }
  /** Clamp an internal wait so it can never outlive the tool's own budget. */
  function clampBudget(wantMs, reserveMs) {
    var reserve = reserveMs == null ? 900 : reserveMs;
    return Math.max(350, Math.min(wantMs, budgetLeft() - reserve));
  }
  function markStage(name) {
    if (JOB.current) JOB.current.stage = name;
  }

  function bridgeSend(op, payload, timeoutMs) {
    var frame = B.frame;
    if (!frame || !frame.contentWindow) {
      return Promise.reject(new Error("no page loaded"));
    }
    var id = "r" + ++B.seq;
    var msg = { __close: 1, id: id, op: op };
    if (payload) for (var k in payload) msg[k] = payload[k];
    return new Promise(function (resolve, reject) {
      var budget = clampBudget(timeoutMs || 6000, 500);
      if (budget < 350) {
        reject(new Error("out of time before the page could answer (" + op + ")"));
        return;
      }
      var timer = setTimeout(function () {
        B.requests.delete(id);
        reject(new Error("page did not answer the bridge (" + op + ")"));
      }, budget);
      B.requests.set(id, { resolve: resolve, reject: reject, timer: timer });
      try {
        frame.contentWindow.postMessage(msg, "*");
      } catch (e) {
        clearTimeout(timer);
        B.requests.delete(id);
        reject(e);
      }
    });
  }

  function onFrameMessage(e) {
    var d = e.data;
    if (!d || d.__close !== 1) return;
    if (B.frame && e.source !== B.frame.contentWindow) return;
    var origin = contentOrigin();
    if (origin && e.origin !== origin) return;
    if (d.kind === "ready") {
      B.ready = true;
      B.readyAt = Date.now();
      setBadge(t("ws.bridge.on", "interactive"));
      setTitle(d.title || d.url || "");
      return;
    }
    var pending = B.requests.get(d.id);
    if (!pending) return;
    clearTimeout(pending.timer);
    B.requests.delete(d.id);
    if (d.ok) pending.resolve(d.data);
    else pending.reject(new Error(d.error || "bridge error"));
  }

  function setOverlay(mode, text, actions) {
    var ov = $("ws-overlay");
    if (!ov) return;
    if (!mode) {
      ov.setAttribute("data-show", "0");
      ov.innerHTML = "";
      return;
    }
    ov.setAttribute("data-show", "1");
    var card = el("div", "ws-overlay-card");
    if (mode === "loading") card.appendChild(el("div", "ws-spinner"));
    var strong = el("strong", null, mode === "loading" ? text || "Loading…" : t("ws.error", "Could not open"));
    card.appendChild(strong);
    if (mode !== "loading" && text) card.appendChild(el("div", null, text));
    if (actions && actions.length) {
      var row = el("div", "ws-overlay-actions");
      actions.forEach(function (a) {
        var b = el("button", "btn-secondary sm", a.label);
        b.type = "button";
        b.addEventListener("click", a.onClick);
        row.appendChild(b);
      });
      card.appendChild(row);
    }
    ov.innerHTML = "";
    ov.appendChild(card);
  }

  function setBadge(text) {
    var b = $("ws-badge");
    if (b) b.textContent = text || "";
  }
  function setTitle(text) {
    var n = $("ws-title");
    if (n) n.textContent = text || "";
    S.browser.title = text || "";
    updateStatus();
  }
  function updateStatus() {
    var left = $("ws-target");
    if (!left) return;
    if (S.tab === "browser") {
      left.textContent = S.browser.url || t("ws.nothing", "nothing open");
    } else if (S.tab === "preview") {
      left.textContent = S.previewPath || t("ws.nothing", "nothing open");
    } else if (S.tab === "files") {
      left.textContent = S.filesDir || S.cwd || "";
    } else {
      left.textContent = S.cwd || "~";
    }
    var addr = $("ws-addr");
    if (addr && document.activeElement !== addr) addr.value = S.browser.url || "";
    var zp = $("ws-zoom-label");
    if (zp) zp.textContent = Math.round(S.zoom * 100) + "%";
    var back = $("ws-back");
    var fwd = $("ws-fwd");
    if (back) back.disabled = S.browser.hi <= 0;
    if (fwd) fwd.disabled = S.browser.hi >= S.browser.history.length - 1;
  }

  function pushHistory(entry) {
    if (!entry || !entry.url) return;
    if (S.browser.history[S.browser.hi] && S.browser.history[S.browser.hi].url === entry.url) {
      updateStatus();
      return;
    }
    S.browser.history = S.browser.history.slice(0, S.browser.hi + 1);
    S.browser.history.push(entry);
    if (S.browser.history.length > 40) S.browser.history.shift();
    S.browser.hi = S.browser.history.length - 1;
    updateStatus();
    saveState();
  }

  /**
   * Load a target in the browser view.
   * `kind`: "file" (a local path), "remote" (an http(s) URL) or "raw"
   * (an already-minted content URL, e.g. a blank handle).
   */
  function browserOpen(target, kind, opts) {
    opts = opts || {};
    markStage("load");
    if (!S.origin) {
      // One retry, then give up: this used to recurse forever whenever the
      // config call failed, so the request never answered at all.
      if (opts.cfgTried) {
        return showError(
          t("ws.error", "Could not open") + " — the panel could not read its configuration",
          { error: "config unavailable" }
        );
      }
      var next = {};
      for (var ck in opts) next[ck] = opts[ck];
      next.cfgTried = true;
      return jsonFetch(apiUrl_("/api/workspace/config")).then(function (cfg) {
        applyConfig(cfg);
        return browserOpen(target, kind, next);
      });
    }
    if (!target && kind !== "raw") return Promise.resolve({ ok: false, error: "no target" });

    function showError(msg, probe) {
      // v3.0 R14-F (D-12): a PERMANENT refusal is not a flaky load. Offering
      // "Retry" on one was a button that could never work; the actionable next
      // step is the other action, which is always offered.
      var permanent = /^s*refused:/.test(String(msg || "")) ||
        (probe && probe.permanent === true);
      var actions = permanent ? [] : [
        { label: t("ws.retry", "Retry"), onClick: function () { browserOpen(target, kind, {}); } },
      ];
      actions.push(
        { label: t("ws.browser.pick", "Browse files"), onClick: function () { setTab("files"); } }
      );
      // v1.0.109: an HTML deliverable that cannot render still has source worth
      // reading. Without this the panel showed only an error card and the user
      // read it as "preview is broken".
      if (/\.html?$/i.test(String(target || ""))) {
        actions.push({
          label: t("ws.preview.source", "View source"),
          onClick: function () { openFileInBestView(target, "preview"); },
        });
      }
      B.ready = false;
      setBadge(t("ws.bridge.off", "not interactive"));
      setOverlay("error", msg || t("ws.error", "Could not open"), actions);
      if (kind !== "raw") pushHistory({ url: target, kind: kind, title: String(target) });
      updateStatus();
      saveState();
      var out = { ok: false, url: target, error: msg || "unreachable" };
      if (probe) out.probe = probe;
      return out;
    }

    // A cross-origin frame cannot tell us why it failed, so the server probes
    // first (no CORS in Rust, real status + real error text).
    var gate = Promise.resolve(true);
    if (kind === "remote" && !opts.probed) {
      gate = postJSON(apiUrl_("/api/workspace/probe"), { url: target }).then(function (pr) {
        if (pr && pr.ok) return true;
        return showError(
          (pr && (pr.error || ("HTTP " + pr.status + " from the page"))) || t("ws.error", "Could not open"),
          pr || {}
        );
      });
    }
    return gate.then(function (early) {
      if (early !== true) return early;
      if (kind === "raw") return target;
      return mintDoc(kind, target);
    }).then(function (url) {
      if (url && typeof url === "object") return url; // error card already shown
      if (!url) throw new Error("could not create a document handle");
      S.browser.url = target;
      S.browser.kind = kind;
      B.ready = false;
      setBadge(t("ws.bridge.wait", "loading…"));
      frameLoad(url);
      if (!opts.noHistory) pushHistory({ url: target, kind: kind, title: baseName(target) });
      updateStatus();
      saveState();
      return new Promise(function (resolve) {
        var started = Date.now();
        var done = false;
        function check() {
          if (done) return;
          if (B.ready || Date.now() - started > (opts.timeout || clampBudget(9000, 700))) {
            done = true;
            resolve({ ok: true, url: S.browser.url, ready: B.ready, waited_ms: Date.now() - started });
            return;
          }
          setTimeout(check, 120);
        }
        check();
      });
    }).catch(function (err) {
      return showError(String((err && err.message) || err));
    });
  }

  function applyConfig(cfg) {
    if (!cfg) return;
    S.origin = cfg.origin || "";
    S.roots = cfg.roots || [];
    S.cwd = cfg.cwd || "";
    S.home = cfg.home || "";
    if (!S.filesDir) S.filesDir = S.cwd || S.home || (S.roots[0] || "");
  }

  // ---------------------------------------------------------------- files
  function fileGlyph(entry) {
    if (entry.dir) return "▸";
    var ext = entry.ext || "";
    if (ext === "html" || ext === "htm") return "◈";
    if (ext === "md") return "≡";
    if (["png", "jpg", "jpeg", "gif", "webp", "svg", "avif", "bmp"].indexOf(ext) >= 0) return "▣";
    if (ext === "pdf") return "▤";
    return "·";
  }

  function loadDir(dir) {
    var q = dir ? "?path=" + encodeURIComponent(dir) : "";
    return jsonFetch(apiUrl_("/api/workspace/tree") + q).then(function (r) {
      var list = $("ws-files-list");
      var crumb = $("ws-crumb");
      if (!list) return r;
      if (!r || r.ok === false) {
        list.innerHTML = "";
        list.appendChild(el("div", "ws-empty", (r && r.error) || t("ws.files.error", "Cannot read this folder")));
        return r;
      }
      S.filesDir = r.path;
      if (crumb) crumb.textContent = r.path || "";
      list.innerHTML = "";
      if (r.parent && r.parent !== r.path) {
        var up = el("div", "ws-file-row dir");
        up.appendChild(el("span", "ws-file-glyph", "↑"));
        up.appendChild(el("span", "ws-file-name", ".."));
        up.addEventListener("click", function () {
          loadDir(r.parent);
        });
        list.appendChild(up);
      }
      (r.entries || []).forEach(function (e) {
        var row = el("div", "ws-file-row" + (e.dir ? " dir" : ""));
        row.setAttribute("data-path", e.path);
        row.appendChild(el("span", "ws-file-glyph", fileGlyph(e)));
        row.appendChild(el("span", "ws-file-name", e.name));
        if (!e.dir) row.appendChild(el("span", "ws-file-size", bytes(e.size)));
        row.addEventListener("click", function () {
          if (e.dir) loadDir(e.path);
          else openFileInBestView(e.path);
        });
        list.appendChild(row);
      });
      if (!r.entries || !r.entries.length) {
        list.appendChild(el("div", "ws-empty", t("ws.files.empty", "This folder is empty")));
      }
      updateStatus();
      saveState();
      return r;
    });
  }

  // -------------------------------------------------------------- preview
  function previewFile(path) {
    S.previewPath = path || "";
    updateStatus();
    saveState();
    var host = $("ws-preview");
    if (!host) return Promise.resolve(null);
    host.innerHTML = "";
    if (!path) {
      host.appendChild(el("div", "ws-empty", t("ws.preview.empty", "Open a file to preview it")));
      return Promise.resolve(null);
    }
    return jsonFetch(apiUrl_("/api/workspace/meta") + "?path=" + encodeURIComponent(path)).then(function (meta) {
      if (!meta || meta.ok === false) {
        host.appendChild(el("div", "ws-empty", (meta && meta.error) || t("ws.preview.missing", "File not found")));
        return meta;
      }
      var head = el("div", "ws-preview-head");
      head.appendChild(el("span", "ws-preview-name", meta.name || baseName(path)));
      head.appendChild(el("span", null, bytes(meta.size)));
      var openBtn = el("button", "ws-nav-btn", "↗");
      openBtn.type = "button";
      openBtn.title = t("ws.preview.inBrowser", "Open in browser");
      openBtn.addEventListener("click", function () {
        openFileInBrowser(path);
      });
      head.appendChild(openBtn);
      host.appendChild(head);
      var body = el("div", "ws-preview-body");
      host.appendChild(body);

      // v1.0.109: a refused document used to render `<img src="">` / an empty
      // iframe — a blank rectangle with no explanation. Say what happened and
      // keep a way forward.
      if ((meta.kind === "image" || meta.kind === "pdf") && !meta.url) {
        body.appendChild(
          el(
            "div",
            "ws-empty",
            meta.url_error ||
              t("ws.preview.noUrl", "This file cannot be previewed here — open it in the browser instead")
          )
        );
        var alt = el("button", "ws-nav-btn", t("ws.preview.inBrowser", "Open in browser"));
        alt.type = "button";
        alt.addEventListener("click", function () {
          openFileInBrowser(path);
        });
        body.appendChild(alt);
        return meta;
      }
      if (meta.kind === "image") {
        var img = document.createElement("img");
        img.alt = meta.name || "";
        // v1.0.109: a capability handle expires after 12 h and can be evicted by
        // the 512-entry LRU. The pane then shows a broken (invisible) image —
        // i.e. "preview is blank". Re-mint the handle exactly once.
        img.addEventListener("error", function () {
          if (img.getAttribute("data-retried")) {
            body.appendChild(el("div", "ws-empty", t("ws.preview.broken", "The preview link expired — reopen the file")));
            return;
          }
          img.setAttribute("data-retried", "1");
          previewFile(path);
        });
        img.src = meta.url;
        body.appendChild(img);
        return meta;
      }
      if (meta.kind === "pdf") {
        var ifr = document.createElement("iframe");
        ifr.setAttribute("src", meta.url);
        ifr.setAttribute("title", meta.name || "pdf");
        body.appendChild(ifr);
        return meta;
      }
      if (meta.kind === "text" || meta.kind === "html") {
        if (meta.size > 3.5 * 1024 * 1024) {
          body.appendChild(el("div", "ws-empty", t("ws.preview.tooBig", "File too large to preview — open it in the browser instead")));
          return meta;
        }
        return jsonFetch(apiUrl_("/api/workspace/text") + "?path=" + encodeURIComponent(path)).then(function (r) {
          if (!r || r.ok === false) {
            body.appendChild(el("div", "ws-empty", (r && r.error) || "…"));
            return r;
          }
          if ((meta.ext === "md" || meta.ext === "markdown") && typeof window.marked === "function") {
            var md = el("div", "ws-preview-md");
            try {
              // v3.0.6 (I-21): marked passes raw HTML through, and this path was
              // the ONLY markdown render in the app without the project's
              // sanitizer (app-core.js runs the same parse through
              // sanitizeHtml). Model-written .md is untrusted content: it must
              // not be able to place markup in this origin, which holds the API
              // token.
              var rendered = window.marked.parse(r.content);
              md.innerHTML = typeof window.sanitizeHtml === "function"
                ? window.sanitizeHtml(rendered)
                : rendered;
            } catch (e) {
              md.textContent = r.content;
            }
            body.appendChild(md);
            return r;
          }
          var pre = document.createElement("pre");
          var code = document.createElement("code");
          code.className = "language-" + (meta.ext || "text");
          if (typeof window.hljs !== "undefined" && window.hljs && meta.ext) {
            try {
              var res = window.hljs.highlight(r.content, { language: guessLang(meta.ext), ignoreIllegals: true });
              code.innerHTML = res.value;
              code.className = "hljs";
            } catch (e2) {
              code.textContent = r.content;
            }
          } else {
            code.textContent = r.content;
          }
          pre.appendChild(code);
          if (r.truncated) {
            var note = el("div", "ws-empty", t("ws.preview.truncated", "Preview truncated"));
            body.appendChild(note);
          }
          body.appendChild(pre);
          return r;
        });
      }
      body.appendChild(el("div", "ws-empty", t("ws.preview.binary", "Binary file — no inline preview")));
      return meta;
    });
  }

  function guessLang(ext) {
    var map = {
      js: "javascript", mjs: "javascript", ts: "typescript", jsx: "javascript", tsx: "typescript",
      py: "python", rs: "rust", go: "go", sh: "bash", zsh: "bash", json: "json", toml: "ini",
      yml: "yaml", yaml: "yaml", html: "xml", htm: "xml", svg: "xml", css: "css", md: "markdown",
      sql: "sql", c: "c", h: "c", cpp: "cpp", java: "java", swift: "swift", rb: "ruby", php: "php",
    };
    return map[ext] || "plaintext";
  }

  // ------------------------------------------------------------- deliverables
  var DELIVERED_MAX = 64;

  function noteDelivered(path, kind, size) {
    if (!path) return;
    var ext = (path.split(".").pop() || "").toLowerCase();
    if (["html", "htm", "md", "txt", "svg", "png", "jpg", "jpeg", "gif", "webp", "pdf", "json", "csv", "log"].indexOf(ext) < 0) return;
    for (var i = 0; i < S.delivered.length; i++) {
      if (S.delivered[i].path === path) return;
    }
    S.delivered.push({ path: path, kind: kind || "modified", size: size || 0 });
    S.deliveredTotal = (S.deliveredTotal || 0) + 1;
    // v1.0.108: bound the buffer. A turn that writes hundreds of files used to
    // keep one entry per file alive until the turn ended; the card only ever
    // shows a grid, so the oldest entries are dropped and counted instead.
    if (S.delivered.length > DELIVERED_MAX) {
      S.delivered.splice(0, S.delivered.length - DELIVERED_MAX);
    }
  }

  /* Render the turn's deliverables as one card at the end of the transcript.
     This is the "the agent produced something, click to open it" entry point;
     tool rows keep their diff affordance unchanged. */
  function flushDeliverables() {
    if (!S.delivered.length) return 0;
    var list = $("message-list");
    if (!list) return 0;
    var batch = S.delivered.splice(0, S.delivered.length);
    var total = Math.max(batch.length, S.deliveredTotal || 0);
    S.deliveredTotal = 0;
    var card = el("div", "deliver-card");
    var head = el("div", "deliver-head");
    head.appendChild(el("span", null, t("ws.deliver.title", "Produced")));
    head.appendChild(el("span", "deliver-count", String(total)));
    head.appendChild(el("span", null, t("ws.deliver.files", total === 1 ? "file" : "files")));
    if (total > batch.length) {
      head.appendChild(
        el(
          "span",
          "deliver-meta",
          t("ws.deliver.trimmed", "showing the last " + batch.length)
        )
      );
    }
    card.appendChild(head);
    var grid = el("div", "deliver-grid");
    batch.forEach(function (item) {
      var b = document.createElement("button");
      b.type = "button";
      b.className = "deliver-item";
      b.title = item.path;
      var glyph = el("span", "deliver-glyph");
      glyph.innerHTML = '<svg class="ic sm"><use href="#i-file"/></svg>';
      b.appendChild(glyph);
      b.appendChild(el("span", "deliver-name", baseName(item.path)));
      var ext = (item.path.split(".").pop() || "").toUpperCase();
      b.appendChild(el("span", "deliver-meta", ext + (item.size ? " · " + bytes(item.size) : "")));
      b.appendChild(el("span", "deliver-open", t("ws.deliver.open", "Open")));
      b.addEventListener("click", function () {
        openFileInBestView(item.path);
      });
      grid.appendChild(b);
    });
    card.appendChild(grid);
    list.appendChild(card);
    return batch.length;
  }

  // ----------------------------------------------------------------- terminal
  var TERM_MAX_NODES = 900;
  function termLine(text, cls) {
    var host = $("ws-term");
    if (!host) return;
    var line = el("div", cls || null, text);
    host.appendChild(line);
    // Long runs (and the mirrored agent output) must not grow the DOM without
    // bound: this view can stay mounted for the whole app lifetime.
    while (host.childNodes.length > TERM_MAX_NODES) host.removeChild(host.firstChild);
    host.scrollTop = host.scrollHeight;
    return line;
  }
  function termSystem(text, cls) {
    var line = termLine(text, cls);
    S.termHistory.push({ t: "agent", text: text });
    if (S.termHistory.length > 120) S.termHistory.shift();
    return line;
  }
  function termRestore() {
    var host = $("ws-term");
    if (!host) return;
    host.innerHTML = "";
    S.termHistory.slice(-60).forEach(function (h) {
      host.appendChild(el("div", h.err ? "t-err" : h.t === "cmd" ? "t-cmd" : "t-meta", h.text));
    });
    host.scrollTop = host.scrollHeight;
  }

  var runningCmd = null;
  function runCommand(cmd) {
    if (!cmd || !cmd.trim()) return Promise.resolve(null);
    if (runningCmd) {
      termLine(t("ws.term.busy", "a command is already running — wait or press Stop"), "t-err");
      return Promise.resolve(null);
    }
    runningCmd = cmd;
    termLine(cmd, "t-cmd");
    S.termHistory.push({ t: "cmd", text: cmd });
    saveState();
    var started = Date.now();
    var stopBtn = $("ws-term-stop");
    if (stopBtn) stopBtn.classList.remove("hidden");
    return fetch(apiUrl_("/api/workspace/exec"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ cmd: cmd, cwd: S.filesDir || S.cwd || "" }),
    })
      .then(function (res) {
        if (!res.ok) {
          // The endpoint answers with plain text on refusal (bad cwd, no cmd).
          // Printing it is the difference between "nothing happened" and a
          // diagnosable failure.
          return res.text().then(function (txt) {
            termLine("HTTP " + res.status + " — " + (txt || "no detail").slice(0, 300), "t-err");
            S.termHistory.push({ t: "out", text: "HTTP " + res.status + " " + txt.slice(0, 200), err: true });
            return { code: -1 };
          });
        }
        if (!res.body || !res.body.getReader) {
          return res.text().then(function (txt) {
            termLine(txt, "t-err");
            return { code: -1 };
          });
        }
        var reader = res.body.getReader();
        var dec = new TextDecoder();
        var buf = "";
        var result = { code: null };
        function pump() {
          return reader.read().then(function (chunk) {
            if (chunk.done) return result;
            buf += dec.decode(chunk.value, { stream: true });
            var frames = buf.split("\n\n");
            buf = frames.pop();
            frames.forEach(function (frame) {
              var payload = frame
                .split("\n")
                .filter(function (l) {
                  return l.indexOf("data:") === 0;
                })
                .map(function (l) {
                  return l.slice(5).trim();
                })
                .join("");
              if (!payload) return;
              var evt;
              try {
                evt = JSON.parse(payload);
              } catch (e) {
                return;
              }
              if (evt.type === "out") {
                termLine(evt.text, evt.err ? "t-err" : null);
                S.termHistory.push({ t: "out", text: evt.text, err: !!evt.err });
              } else if (evt.type === "error") {
                termLine(evt.text, "t-err");
                S.termHistory.push({ t: "out", text: evt.text, err: true });
              } else if (evt.type === "exit") {
                result.code = evt.code;
                var ms = evt.ms || Date.now() - started;
                termLine(
                  (evt.code === 0 ? "✓ " : "✗ ") + "exit " + evt.code + " · " + ms + "ms",
                  evt.code === 0 ? "t-ok" : "t-err"
                );
                S.termHistory.push({ t: "meta", text: "exit " + evt.code + " · " + ms + "ms" });
              }
            });
            if (S.termHistory.length > 200) S.termHistory = S.termHistory.slice(-120);
            saveState();
            return pump();
          });
        }
        return pump();
      })
      .catch(function (e) {
        termLine(String(e && e.message ? e.message : e), "t-err");
        return { code: -1 };
      })
      .then(function (r) {
        runningCmd = null;
        if (stopBtn) stopBtn.classList.add("hidden");
        return r;
      });
  }

  /* Mirror a real agent tool run into the terminal view. The command text comes
   * from the tool arguments we already have; the output from the finish event.
   * Nothing here executes anything — it is the same run the agent performed. */
  function mirrorTool(evt, phase) {
    if (!evt || !evt.name) return;
    var interesting = { run_shell: 1, python_exec: 1, cargo_exec: 1 };
    if (!interesting[evt.name]) return;
    var args = evt.args || {};
    var label =
      args.command || args.cmd || (args.code ? "python: " + String(args.code).slice(0, 60) : "") || evt.name;
    if (evt.name === "cargo_exec") label = "cargo " + (args.command || "build") + " " + (args.dir || "");
    if (phase === "start") {
      termSystem("⟳ " + label, "t-agent");
      S.termHistory.push({ t: "cmd", text: label });
    } else if (phase === "finish") {
      var out = evt.output || evt.error || "";
      if (out) {
        String(out)
          .split("\n")
          .slice(0, 400)
          .forEach(function (line) {
            termLine(line, evt.status === "ok" ? null : "t-err");
            S.termHistory.push({ t: "out", text: line, err: evt.status !== "ok" });
          });
      }
      termLine("— " + evt.name + " " + (evt.status || "done"), evt.status === "ok" ? "t-ok" : "t-err");
    }
    if (S.tab !== "terminal") markTab("terminal");
    saveState();
  }

  // ------------------------------------------------- v3.0 R7-B: tab model
  //
  // The panel used to have five fixed tabs. It now has a tab SET (ws-tabs.js)
  // that can be empty, can hold several tabs of the same kind, and is persisted
  // app-side. This file keeps owning the panes; it stops owning the strip.
  //
  // One live pane per KIND is deliberate for this first version: a tab is a
  // saved VIEW (its URL, folder, scroll), and switching restores that view into
  // the one pane. Two browsers therefore keep two addresses and two histories,
  // without a second webview.
  var TABS = null;
  var lastTabId = "";
  var TAB_KINDS = ["browser", "files", "canvas", "sidechat", "terminal", "agents"];

  function markTab(kind, on) {
    if (TABS && typeof TABS.setDot === "function") TABS.setDot(kind, on !== false);
  }

  /// The shelf the strip is stored in. It is the app's own data directory, not
  /// localStorage: the GUI is served on whichever local port is free, and a
  /// localStorage key is per-origin including the port — the tabs would be lost
  /// on every restart that landed on a different port.
  function tabStore() {
    return {
      load: function (cb) {
        jsonFetch(apiUrl_("/api/workbench")).then(function (d) {
          cb(d && d.state ? d.state : null);
        }).catch(function () { cb(null); });
      },
      // NOT debounce(): that helper drops its arguments, so the snapshot never
      // reached the request and the server answered 400 — the tabs were never
      // saved at all. This keeps the newest snapshot and sends THAT.
      save: (function () {
        var pending = null;
        var timer = 0;
        return function (snap) {
          pending = snap;
          if (timer) clearTimeout(timer);
          timer = setTimeout(function () {
            timer = 0;
            if (!pending) return;
            jsonFetch(apiUrl_("/api/workbench"), {
              method: "PUT",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify(pending),
            }).catch(function () {});
            pending = null;
          }, 250);
        };
      })(),
    };
  }

  /// Everything the current tab's pane is showing right now.
  function captureTabState() {
    if (!TABS || !lastTabId) return;
    var tabs = TABS.state().tabs;
    var tab = null;
    for (var i = 0; i < tabs.length; i += 1) if (tabs[i].id === lastTabId) tab = tabs[i];
    if (!tab) return;
    var p = {};
    if (tab.kind === "browser") {
      p.url = S.browser.url;
      p.srcKind = S.browser.kind;
      p.title = S.browser.title;
      p.history = S.browser.history.slice(-25);
      p.hi = S.browser.hi;
      p.view = S.tab === "preview" ? "preview" : "browser";
      p.previewPath = S.previewPath;
    } else if (tab.kind === "files") {
      p.dir = S.filesDir;
      var fl = $("ws-files-list");
      if (fl) p.scrollTop = fl.scrollTop || 0;
    } else if (tab.kind === "terminal") {
      var term = $("ws-term");
      if (term) p.scrollTop = term.scrollTop || 0;
      p.subview = S.subview === "review" ? "review" : "term";
    } else if (tab.kind === "agents") {
      var ag = $("ws-agents");
      if (ag) p.scrollTop = ag.scrollTop || 0;
    } else if (tab.kind === "canvas") {
      // v3.0 R8-F1: a panned grid has no scroll offset; the pan and the active
      // tool ARE its view, and the pane owns them.
      if (window.CloseCanvas && window.CloseCanvas.viewState) p.canvas = window.CloseCanvas.viewState();
    }
    TABS.patch(lastTabId, p, true);
  }

  function showView(name) {
    Array.prototype.forEach.call(document.querySelectorAll(".ws-view"), function (v) {
      v.setAttribute("data-active", v.getAttribute("data-ws-view") === name ? "1" : "0");
    });
    var toolbar = $("ws-toolbar");
    if (toolbar) toolbar.classList.toggle("hidden", name !== "browser");
  }

  function setSubView(which) {
    S.subview = which === "review" ? "review" : "term";
    Array.prototype.forEach.call(document.querySelectorAll(".ws-seg-btn"), function (b) {
      b.setAttribute("aria-selected", b.getAttribute("data-subview") === S.subview ? "true" : "false");
    });
    Array.prototype.forEach.call(document.querySelectorAll(".ws-subview"), function (v) {
      v.setAttribute("data-active", v.getAttribute("data-subview") === S.subview ? "1" : "0");
    });
    if (S.subview === "review" && window.CloseReview) {
      if (window.CloseReview.init) window.CloseReview.init();
      if (window.CloseReview.refresh) window.CloseReview.refresh();
    }
  }

  function restoreScroll(id, top) {
    var node = $(id);
    if (!node) return;
    var y = Number(top) || 0;
    if (y <= 0) return;
    setTimeout(function () { node.scrollTop = y; }, 40);
  }

  /// Put a tab's saved view back into the pane that renders its kind.
  function applyTabState(tab) {
    if (!tab) {
      S.tab = "";
      showView("");
      updateStatus();
      return;
    }
    var st = tab.state || {};
    var view = tab.kind;
    if (tab.kind === "browser") view = st.view === "preview" ? "preview" : "browser";
    S.tab = view;
    showView(view);
    if (tab.kind === "browser") {
      var want = typeof st.url === "string" ? st.url : "";
      if (want && want !== S.browser.url) {
        S.browser.history = Array.isArray(st.history) ? st.history.slice() : [];
        S.browser.hi = typeof st.hi === "number" ? st.hi : S.browser.history.length - 1;
        browserOpen(want, st.srcKind === "remote" ? "remote" : "file", { noHistory: true });
      } else if (!want) {
        // A fresh browser tab has no address yet: say so instead of showing the
        // previous tab's page under this tab's name.
        S.browser.url = "";
        S.browser.history = [];
        S.browser.hi = -1;
        setOverlay(
          "empty",
          t("ws.browser.empty", "Open an HTML file or a URL, or ask the agent to build something."),
          [{ label: t("ws.browser.pick", "Browse files"), onClick: function () { setTab("files"); } }]
        );
      }
      if (view === "preview" && st.previewPath && st.previewPath !== S.previewPath) {
        previewFile(st.previewPath);
      }
    } else if (tab.kind === "files") {
      if (st.dir && st.dir !== S.filesDir) S.filesDir = st.dir;
      // v3.0 W3 (K-06): the pane is a DOM FACT, not a promise. This read
      // #ws-files-list unconditionally, so whenever the list was not mounted
      // the switch died on "Cannot read properties of null (reading
      // 'childElementCount')" — and because the throw is inside this function,
      // it also skipped updateStatus() and saveState() below, leaving the
      // status bar and the persisted tab on the PREVIOUS tab's view. Resolve
      // the node once and let its absence mean "nothing to load yet"; the rest
      // of the switch still happens.
      var filesList = $("ws-files-list");
      if (filesList && !filesList.childElementCount) loadDir(S.filesDir);
      restoreScroll("ws-files-list", st.scrollTop);
    } else if (tab.kind === "terminal") {
      setSubView(st.subview);
      restoreScroll("ws-term", st.scrollTop);
    } else if (tab.kind === "agents") {
      restoreScroll("ws-agents", st.scrollTop);
      // v3.0 R8-F3: a tab opened AFTER start-up never ran workbench.js's arm()
      // (it only bound the tabs that existed then), so the pane stayed empty
      // until something happened to refresh it. Switching to it refreshes it.
      if (window.CloseWorkbench && window.CloseWorkbench.refresh) window.CloseWorkbench.refresh();
    } else if (tab.kind === "canvas") {
      // v3.0 R8-F1: the canvas owns its pane. The tab carries the pan and tool
      // it was closed with, so reopening it looks like leaving and coming back.
      if (window.CloseCanvas) {
        var cv = $("ws-canvas");
        if (cv) window.CloseCanvas.render(cv);
        if (st.canvas) window.CloseCanvas.applyViewState(st.canvas);
        window.CloseCanvas.arm();
      }
    } else if (tab.kind === "sidechat") {
      // v3.0 R8-F2: a second conversation, in its own session.
      if (window.CloseSideChat) window.CloseSideChat.arm();
    }
    updateStatus();
  }

  function onTabsChanged(reason, tab) {
    // Save the pane's current state under the tab that was showing it BEFORE
    // the DOM is rewritten for the new one.
    captureTabState();
    lastTabId = tab ? tab.id : "";
    applyTabState(tab);
    saveState();
  }

  function initTabs() {
    if (typeof CloseTabs === "undefined" || !CloseTabs.create) return false;
    var host = $("ws-tabs");
    if (!host) return false;
    TABS = CloseTabs.create({ document: document, store: tabStore(), onChange: onTabsChanged });
    // v3.0 R12-A: three hosts, three layers — the strip in the header, the
    // empty state in its own box INSIDE the body, and the + menu in a layer
    // that holds nothing else. The body was passed as the menu host, and
    // clearing it took #ws-empty (and the six panel views) out of the document.
    TABS.render(host, $("ws-empty"), $("ws-menu"));
    TABS.load(function () {
      var snap = TABS.state();
      if (!snap.tabs.length) {
        // Empty is a real state: no view, and no browser invented for the user.
        applyTabState(null);
        return;
      }
      // R23-B: restoring the strip must NOT open the panel. The tabs come back
      // (that is the persisted part); the panel stays closed until the user or
      // a tool opens it.
      lastTabId = snap.active;
      applyTabState(TABS.activeTab());
    });
    return true;
  }

  // ------------------------------------------------------------- view switch
  /// Open (or switch to) a tab of `kind`. Kept as the single entry point the
  /// rest of this file and the tool bridge already call.
  function setTab(tab, opts) {
    opts = opts || {};
    if (!TABS) return tab;
    // "preview" is not a kind: it is a browser tab showing a local file.
    var kind = tab === "preview" ? "browser" : tab;
    if (TAB_KINDS.indexOf(kind) === -1) kind = "browser";
    var snap = TABS.state();
    var found = null;
    for (var i = 0; i < snap.tabs.length; i += 1) {
      if (snap.tabs[i].kind === kind) { found = snap.tabs[i]; break; }
    }
    if (found) {
      if (snap.active !== found.id) TABS.activate(found.id);
      else applyTabState(found);
    } else {
      TABS.open(kind, tab === "preview" ? { view: "preview" } : {});
    }
    markTab(kind, false);
    return tab;
  }

  // ----------------------------------------------------------------- openers
  function inferViewFor(path) {
    var ext = (String(path).split(".").pop() || "").toLowerCase();
    if (["html", "htm"].indexOf(ext) >= 0) return "browser";
    return "preview";
  }

  function openFileInBrowser(path) {
    // NOTE: the `return` matters — callers (and the agent bridge) await this to
    // know when the page is loaded; without it the promise chain silently ended.
    return openPanel().then(function () {
      setTab("browser");
      return jsonFetch(apiUrl_("/api/workspace/meta") + "?path=" + encodeURIComponent(path)).then(function (meta) {
        if (!meta || meta.ok === false) {
          setOverlay("error", (meta && meta.error) || t("ws.preview.missing", "File not found"), [
            { label: t("ws.files.pick", "Browse files"), onClick: function () { setTab("files"); } },
          ]);
          return { ok: false, error: (meta && meta.error) || "missing" };
        }
        return browserOpen(meta.path || path, "file");
      });
    });
  }

  function openFileInBestView(path, view) {
    var v = view || inferViewFor(path);
    if (v === "browser") return openFileInBrowser(path);
    if (v === "files") {
      return openPanel().then(function () {
        setTab("files");
        return loadDir(dirName(path) || S.filesDir);
      });
    }
    if (v === "terminal") {
      return openPanel().then(function () {
        setTab("terminal");
        return null;
      });
    }
    return openPanel().then(function () {
      setTab("preview");
      return previewFile(path);
    });
  }

  function openUrl(url) {
    var isRemote = /^https?:\/\//i.test(url);
    return openPanel().then(function () {
      setTab("browser");
      if (isRemote) return browserOpen(url, "remote");
      return browserOpen(url, "file");
    });
  }

  // ---------------------------------------------------------------- panel
  var focusBefore = null;
  function openPanel(opts) {
    opts = opts || {};
    // v3.0: two right-hand surfaces cannot both own the width. With the Close
    // rail (340px) also open, a 520px workbench left the transcript about a
    // hundred pixels wide and every message turned into a vertical pillar of
    // single characters. The class lets CSS retire the rail while the workbench
    // is up; closePanel removes it, so the rail comes straight back.
    document.body.classList.add("workbench-open");
    markStage("panel");
    var panel = $("workspace");
    if (!panel) return Promise.resolve(false);
    if (!S.open) {
      focusBefore = document.activeElement;
      S.open = true;
      panel.classList.remove("hidden", "leaving");
      panel.classList.add("entering");
      panel.removeAttribute("aria-hidden");
      var target = clampWidth(S.width || 520);
      applyWidth(reduceMotion() ? target : 0);
      var btn = $("workspace-btn");
      if (btn) btn.classList.add("on");
      animateWidth(target);
      // v3.0 R12-B: drop `entering` on the NEXT frame, so the 140ms fade + slide
      // plays WHILE the panel grows instead of after it. It used to be removed
      // only in springDone(), which kept the content invisible for the whole
      // ~300ms spring and then faded it in on a panel that was already open —
      // from the outside that read as "nothing animates".
      if (!reduceMotion()) {
        requestAnimationFrame(function () {
          requestAnimationFrame(function () { panel.classList.remove("entering"); });
        });
      }
      // Focus only when the USER opened the panel (toolbar / keyboard). An
      // agent-triggered open must never steal the caret from a half-typed
      // message — the composer keeps its value and its focus.
      if (opts.focus) {
        var first = panel.querySelector(".ws-tab");
        if (first) {
          setTimeout(function () {
            try {
              first.focus({ preventScroll: true });
            } catch (e) {}
          }, 260);
        }
      }
      saveState();
      setTimeout(preserveScroll, 30);
    }
    return Promise.resolve(true);
  }
  function closePanel() {
    // The pane is about to be hidden; its tab must keep what it was showing.
    if (TABS && lastTabId) captureTabState();
    document.body.classList.remove("workbench-open");
    var panel = $("workspace");
    if (!panel || !S.open) return;
    S.open = false;
    panel.classList.add("leaving");
    animateWidth(0);
    var btn = $("workspace-btn");
    if (btn) btn.classList.remove("on");
    pointerHide();
    saveState();
  }
  function togglePanel() {
    if (S.open) closePanel();
    else openPanel();
  }
  function restoreFocus() {
    if (focusBefore && document.body.contains(focusBefore)) {
      try {
        focusBefore.focus({ preventScroll: true });
      } catch (e) {}
    }
    focusBefore = null;
  }

  // -------------------------------------------------------------- AI actions
  function pickTarget(p) {
    var t = {};
    if (p.ref !== null && p.ref !== undefined) t.ref = p.ref;
    if (p.selector) t.selector = p.selector;
    if (typeof p.x === "number" && typeof p.y === "number") {
      t.x = p.x;
      t.y = p.y;
    }
    return t;
  }

  function frameGeom() {
    var wrap = $("ws-frame-wrap") || B.frame;
    var r = wrap.getBoundingClientRect();
    return { left: r.left, top: r.top, w: r.width, h: r.height };
  }
  /** page coords (iframe viewport) → pointer-layer coords (panel space) */
  function toLayer(x, y) {
    var g = frameGeom();
    var layer = $("ws-pointer-layer");
    var lr = layer ? layer.getBoundingClientRect() : { left: g.left, top: g.top };
    return { x: g.left - lr.left + x * S.zoom, y: g.top - lr.top + y * S.zoom };
  }

  function ensureBrowserReady() {
    markStage("bridge");
    if (!S.browser.url) {
      return Promise.reject(new Error("nothing is open in the browser view — call workspace_open first"));
    }
    if (B.ready) return Promise.resolve(true);
    var started = Date.now();
    var cap = clampBudget(8000, 600);
    return new Promise(function (resolve, reject) {
      (function wait() {
        if (B.ready) return resolve(true);
        if (Date.now() - started > cap) {
          return reject(
            new Error(
              "the page never reported a working bridge (it may block scripts, or it failed to load)"
            )
          );
        }
        setTimeout(wait, 100);
      })();
    });
  }

  function pageState(what) {
    markStage("read");
    var opt = { elements: what !== "text" };
    if (what === "text") opt.max_chars = 12000;
    return bridgeSend("state", { opt: opt }, 8000).then(function (st) {
      // Drop keystroke-level noise; keep it readable for the model.
      return st;
    });
  }

  function actPayload(payload) {
    var action = String(payload.action || "").toLowerCase();
    if (["navigate", "back", "forward", "reload", "zoom"].indexOf(action) >= 0) {
      return navAction(action, payload);
    }
    var target = pickTarget(payload);
    var hasTarget = Object.keys(target).length > 0;
    var needsTarget = action === "click" || action === "type" || action === "select" || action === "drag";
    if (needsTarget && !hasTarget) {
      return Promise.reject(
        new Error("`" + action + "` needs a target: pass ref, selector, or x/y (workspace_read lists refs)")
      );
    }
    return ensureBrowserReady()
      .then(function () {
        if (!hasTarget) return { target: target, prep: null };
        return bridgeSend("prepare", { target: target }, 8000).then(function (prep) {
          return { target: target, prep: prep };
        });
      })
      .then(function (ctx) {
        var pt = ctx.prep ? ctx.prep.point : layerCenter();
        var layerPt = ctx.prep ? toLayer(pt.x, pt.y) : pt;
        return pointerMoveTo(layerPt.x, layerPt.y, payload.note || action).then(function () {
          return ctx;
        });
      })
      .then(function (ctx) {
        var note = payload.note || action;
        var body = {
          action: action,
          target: ctx.target,
          text: payload.text,
          dx: payload.dx,
          dy: payload.dy,
          steps: 10,
        };
        if (action === "drag" && ctx.prep) {
          // The page drags from the element's own centre, so hand the bridge the
          // resolved point (a selector alone carries no coordinates).
          body.target = {
            ref: ctx.target.ref,
            selector: ctx.target.selector,
            x: ctx.prep.point.x,
            y: ctx.prep.point.y,
            cx: ctx.prep.point.x,
            cy: ctx.prep.point.y,
          };
        }
        if (action === "move") {
          pointerPress(false);
          return bridgeSend("perform", body, 8000).then(function (res) {
            pointerRest();
            return { ctx: ctx, res: res };
          });
        }
        pointerPress(true);
        if (action === "drag" && ctx.prep) {
          var from = toLayer(ctx.prep.point.x, ctx.prep.point.y);
          var to = toLayer(ctx.prep.point.x + (Number(payload.dx) || 0), ctx.prep.point.y + (Number(payload.dy) || 0));
          return bridgeSend("perform", body, 12000).then(function (res) {
            return pointerMoveTo(to.x, to.y, note).then(function () {
              pointerPress(false);
              pointerRest();
              return { ctx: ctx, res: res };
            });
          });
        }
        return delay(90)
          .then(function () {
            return bridgeSend("perform", body, 12000);
          })
          .then(function (res) {
            pointerPress(false);
            return delay(action === "type" ? 160 : 90).then(function () {
              pointerRest();
              return { ctx: ctx, res: res };
            });
          });
      })
      .then(function (out) {
        var navTo = out.res && out.res.navigate_to;
        if (navTo) {
          var remote = /^https?:/i.test(navTo);
          return browserOpen(navTo, remote ? "remote" : "file").then(function () {
            return pageState("state").then(function (st) {
              return {
                ok: true,
                action: action,
                did: out.res || {},
                navigated_to: navTo,
                target: out.ctx.prep ? { label: out.ctx.prep.label, rect: out.ctx.prep.rect } : null,
                page: compactPage(st),
              };
            });
          });
        }
        return pageState("state").then(function (st) {
          return {
            ok: true,
            action: action,
            did: out.res || {},
            target: out.ctx.prep ? { label: out.ctx.prep.label, rect: out.ctx.prep.rect } : null,
            page: compactPage(st),
          };
        });
      });
  }

  /** Centre of the pointer layer, in layer coordinates. */
  function layerCenter() {
    var layer = $("ws-pointer-layer");
    if (!layer) return { x: 0, y: 0 };
    var r = layer.getBoundingClientRect();
    return { x: Math.round(r.width / 2), y: Math.round(r.height / 2) };
  }

  function compactPage(st) {
    if (!st) return null;
    return {
      url: st.url,
      title: st.title,
      scroll: st.scroll,
      text: st.text,
      text_truncated: st.text_truncated,
      focused: st.focused,
      errors: st.errors,
      elements: (st.elements || []).slice(0, 60),
    };
  }

  function delay(ms) {
    return new Promise(function (r) {
      setTimeout(r, ms);
    });
  }

  function navAction(action, payload) {
    if (action === "zoom") {
      var z = Math.max(0.25, Math.min(3, Number(payload.zoom) || 1));
      S.zoom = z;
      applyZoom();
      updateStatus();
      saveState();
      return Promise.resolve({ ok: true, action: "zoom", zoom: z, page: null });
    }
    if (action === "navigate") {
      var url = String(payload.url || "");
      var remote = /^https?:\/\//i.test(url);
      return browserOpen(url, remote ? "remote" : "file").then(function (r) {
        return pageState("state").then(function (st) {
          return { ok: !!r.ok, action: "navigate", url: url, ready: r.ready, page: compactPage(st) };
        });
      });
    }
    if (action === "back") {
      if (S.browser.hi > 0) {
        S.browser.hi -= 1;
        var e = S.browser.history[S.browser.hi];
        return browserOpen(e.url, e.kind, { noHistory: true }).then(function () {
          updateStatus();
          return { ok: true, action: "back", url: e.url };
        });
      }
      return Promise.resolve({ ok: false, action: "back", error: "no earlier page in history" });
    }
    if (action === "forward") {
      if (S.browser.hi < S.browser.history.length - 1) {
        S.browser.hi += 1;
        var f = S.browser.history[S.browser.hi];
        return browserOpen(f.url, f.kind, { noHistory: true }).then(function () {
          updateStatus();
          return { ok: true, action: "forward", url: f.url };
        });
      }
      return Promise.resolve({ ok: false, action: "forward", error: "no later page in history" });
    }
    // reload
    B.ready = false;
    if (!B.frame.getAttribute("src")) {
      return blankDoc().then(function (u) {
        if (u) frameLoad(u);
        return { ok: true, action: "reload", page: null };
      });
    }
    frameLoad(B.frame.getAttribute("src"));
    updateStatus();
    return ensureBrowserReady()
      .then(function () {
        return pageState("state");
      })
      .then(function (st) {
        return { ok: true, action: "reload", page: compactPage(st) };
      });
  }

  function applyZoom() {
    var frame = B.frame;
    if (!frame) return;
    frame.style.transform = "scale(" + S.zoom + ")";
    frame.style.width = 100 / S.zoom + "%";
    frame.style.height = 100 / S.zoom + "%";
  }

  function readPayload(payload) {
    var what = payload.what || "state";
    var ensure = S.browser.url ? ensureBrowserReady().catch(function (e) {
      return Promise.reject(e);
    }) : Promise.reject(new Error("nothing is open in the browser view — call workspace_open first"));
    return ensure.then(function () {
      if (what === "elements") {
        return bridgeSend("state", { opt: { elements: true, max_chars: 1 } }, 8000).then(function (st) {
          return { ok: true, view: "browser", page: { url: st.url, title: st.title, elements: st.elements, errors: st.errors } };
        });
      }
      var opt = { elements: true, max_chars: what === "text" ? payload.max_chars || 12000 : payload.max_chars || 4000 };
      return bridgeSend("state", { opt: opt }, 8000).then(function (st) {
        return { ok: true, view: S.tab, page: compactPage(st) };
      });
    });
  }

  function openPayload(payload) {
    var view = payload.view || null;
    var path = payload.path || null;
    var url = payload.url || null;
    return openPanel()
      .then(function () {
        if (path) {
          markStage("open-file");
          return openFileInBestView(path, view).then(function (r) {
            // The open may have failed (missing file, refused directory). Report
            // that instead of a blanket "ok" — the model used to be told a panel
            // was showing a file that was never opened.
            if (r && r.ok === false) {
              return {
                ok: false,
                view: S.tab,
                path: path,
                error: r.error || "could not open " + path,
                hint: "check the path (workspace_open needs a real file), or pass view=preview/files",
              };
            }
            return {
              ok: true,
              view: S.tab,
              path: S.previewPath || S.browser.url || path,
              title: S.browser.title || baseName(path),
              kind: inferViewFor(path),
              note: "the panel is open next to the message flow",
            };
          });
        }
        if (url) {
          return openUrl(url).then(function (r) {
            return { ok: true, view: "browser", url: url, ready: r && r.ready };
          });
        }
        setTab(view || "browser");
        return { ok: true, view: S.tab, note: "view focused" };
      });
  }

  // ---------------------------------------------- the workspace protocol channel
  //
  // v1.0.109-C. The panel is a RENDERER over a sequenced item log:
  //
  //   GET /api/workspace/stream?since=<cursor>&claim=<panelId>&wait_ms=1200
  //     → { protocol, cursor, truncated, items:[…], pending:[…], desired }
  //
  // Two streams in one reply, on purpose:
  //   * `items`   — what happened (request / answered / expired / deferred).
  //                 Sequenced, replayable, and the ONLY thing that drives the UI.
  //   * `pending` — what this page may claim and execute right now. Execution is
  //                 gated on ownership, so replaying a log never re-runs a click.
  //
  // The steady state has no `setInterval`: the server holds the call open, so an
  // occluded WebKit (which throttles timers, not in-flight fetches) keeps working
  // and a reloaded page resumes from its stored cursor.
  var STREAM = { busy: false, alive: false, cursor: 0, backoff_ms: 0, primed: false, desiredSeq: 0 };
  var PROTO = { version: 0 };
  var PANEL_ID =
    "p-" + Math.random().toString(36).slice(2, 10) + Date.now().toString(36).slice(-4);

  /** Render one item. This is the whole "UI = renderer" contract. */
  function applyItem(item) {
    if (!item || !item.type) return;
    switch (item.type) {
      case "request":
        markTab("browser", true);
        break;
      case "answered":
      case "expired":
        markTab("browser", false);
        break;
      case "deferred":
        // `open` was queued in the desired slot; the reply carries it below.
        break;
      default:
        break;
    }
  }

  function claimOne(p) {
    if (!p || !p.id || JOB.seen[p.id]) return;
    handleRequest({
      request_id: p.id,
      request: {
        kind: p.kind,
        payload: p.payload,
        timeout_ms: p.timeout_ms,
        age_ms: p.age_ms,
      },
    });
  }

  function applyDesired(r) {
    var seq = Number(r.desired_seq) || 0;
    if (!STREAM.primed) {
      // v1.0.131: the desired slot lives in THIS app process, so anything in it
      // was queued by a recent tool call — dropping it on cold start is exactly
      // how "workspace_open returned ok but the panel stayed blank" happened.
      // Apply it instead of skipping; only a truly empty slot is a no-op.
      STREAM.primed = true;
    }
    if (!r.desired || seq <= STREAM.desiredSeq) return;
    STREAM.desiredSeq = seq;
    var item = r.desired;
    if (!item.path && !item.url) return;
    markStage("sync");
    openPayload({ path: item.path || null, url: item.url || null, view: item.view || null }).catch(
      function () {}
    );
  }

  function pollChannel() {
    if (STREAM.busy || !STREAM.alive) return;
    STREAM.busy = true;
    var url =
      apiUrl_("/api/workspace/stream?since=" + STREAM.cursor) +
      "&claim=" + encodeURIComponent(PANEL_ID) +
      "&wait_ms=1200";
    // v4.0.0 QA (F4): this long-poll is retried here with backoff; a dropped
    // poll (tab switch, page unload, server restart) is expected and must not be
    // reported to /api/client-log as a client-side failure.
    jsonFetch(url, { quiet: true })
      .then(function (r) {
        STREAM.busy = false;
        if (!r || r.ok === false) {
          STREAM.backoff_ms = Math.min(4000, (STREAM.backoff_ms || 0) + 600);
          return;
        }
        STREAM.backoff_ms = 0;
        STREAM.lastOkAt = Date.now();
        if (typeof r.protocol === "number") PROTO.version = r.protocol;
        if (r.truncated) {
          // The cursor predates the ring (or belongs to a previous process):
          // reset instead of pretending the gap was not there.
          STREAM.cursor = 0;
        }
        (r.items || []).forEach(applyItem);
        if (typeof r.cursor === "number" && r.cursor > STREAM.cursor) STREAM.cursor = r.cursor;
        (r.pending || []).forEach(claimOne);
        applyDesired(r);
        saveState();
      })
      .catch(function () {
        STREAM.busy = false;
        STREAM.backoff_ms = Math.min(4000, (STREAM.backoff_ms || 0) + 600);
      })
      .then(function () {
        if (!STREAM.alive) return;
        if (STREAM.backoff_ms) setTimeout(pollChannel, STREAM.backoff_ms);
        else pollChannel(); // re-poll at once: the server is the one waiting
      });
  }

  function startChannel() {
    if (STREAM.alive) return;
    STREAM.alive = true;
    STREAM.lastOkAt = Date.now();
    pollChannel();
  }

  /// v1.0.131: has the poll loop stopped answering? A frozen panel used to stay
  /// frozen until the app restarted; the parent page can now notice and rebuild
  /// the channel + the document frame.
  function channelStalled() {
    if (!S.open || !STREAM.alive) return false;
    return Date.now() - (STREAM.lastOkAt || 0) > 15000;
  }

  /// Rebuild the channel and reload the current document so its bridge is new.
  function restartChannel() {
    STREAM.alive = false;
    STREAM.busy = false;
    STREAM.cursor = 0;
    STREAM.backoff_ms = 0;
    STREAM.primed = false;
    STREAM.desiredSeq = 0;
    var src = B.frame && B.frame.getAttribute("src");
    if (src) {
      try { B.frame.setAttribute("src", "about:blank"); } catch (e) {}
      setTimeout(function () {
        try { if (B.frame) B.frame.setAttribute("src", src); } catch (e) {}
      }, 40);
    }
    startChannel();
    return { ok: true, restarted: true };
  }

  /** SSE wake-up: the request is already parked, so pick it up now. */
  function wake() {
    if (!STREAM.alive) startChannel();
    else if (!STREAM.busy) pollChannel();
  }

  // v1.0.109: heartbeat. The channel above refreshes liveness too, but it used
  // to start only once `/api/workspace/config` answered — and "config never
  // answered" is one of the ways a page goes quiet. Announcing ourselves from
  // `init` means the server can always tell "no panel" from "panel froze".
  var HEART = { timer: null };
  function startHeartbeat() {
    if (HEART.timer) return;
    var beat = function () {
      jsonFetch(apiUrl_("/api/workspace/hello"))
        .then(function (r) {
          if (r && typeof r.protocol === "number") PROTO.version = r.protocol;
        })
        .catch(function () {});
    };
    beat();
    HEART.timer = setInterval(beat, 4000);
  }

  /** One terminal answer per request: posted, never twice, never none. */
  function answer(job, result) {
    if (job.answered) return Promise.resolve();
    job.answered = true;
    if (job.fuse) {
      clearTimeout(job.fuse);
      job.fuse = null;
    }
    // `owner` lets the server notice two windows racing for one request (it
    // logs the mismatch instead of silently letting the loser win).
    var bodyOut = { request_id: job.id, result: result, owner: PANEL_ID };
    // The result POST owns the tool's return value: retry a transient failure
    // instead of dropping the answer on the floor.
    function attempt(n) {
      return postJSON(apiUrl_("/api/workspace/result"), bodyOut).catch(function (err) {
        if (n > 0 && !/40[13]/.test(String(err && err.message))) {
          return new Promise(function (r) {
            setTimeout(r, 120);
          }).then(function () {
            return attempt(n - 1);
          });
        }
        throw err;
      });
    }
    var posted = attempt(2).catch(function () {});
    // Free the queue immediately: the next request must not wait on a network
    // round-trip it does not depend on.
    if (job.release) job.release();
    return posted;
  }

  /** The fuse: armed on arrival, fires below the tool's own budget. */
  function expire(job) {
    if (job.answered) return;
    answer(job, {
      ok: false,
      stage: job.stage,
      timedOut: true,
      error:
        "the panel was still at stage `" + job.stage + "` after " +
        (job.budget / 1000).toFixed(1) + "s and gave up. Nothing is wrong with the " +
        "request itself; this is the panel being slow (a heavy page, or the " +
        "window occluded so animation frames stop). Call workspace_read to see " +
        "the state before retrying.",
      hint: "workspace_read",
      view: S.tab,
      page_url: S.browser.url,
    });
  }

  function pump() {
    if (JOB.busy) return;
    var job = null;
    while (JOB.queue.length) {
      job = JOB.queue.shift();
      if (!job.answered) break;
      job = null;
    }
    if (!job) return;
    JOB.busy = true;
    reqBegin(job);
    job.startedAt = Date.now();
    if (!job.answered && job.deadline - Date.now() <= 250) {
      // It spent its whole budget waiting behind the previous request.
      JOB.busy = false;
      reqEnd();
      job.stage = "queued behind another request";
      expire(job);
      setTimeout(pump, 0);
      return;
    }
    job.release = function () {
      if (job.released) return;
      job.released = true;
      JOB.busy = false;
      if (JOB.current === job) reqEnd();
      setTimeout(pump, 0);
    };
    var p;
    try {
      if (job.kind === "open") p = openPayload(job.payload);
      else if (job.kind === "act") p = actPayload(job.payload);
      else p = readPayload(job.payload);
    } catch (e) {
      p = Promise.reject(e);
    }
    p.then(
      function (result) {
        return answer(job, result);
      },
      function (err) {
        var msg = String((err && err.message) || err);
        var hint = "";
        if (/bridge/.test(msg)) hint = "Call workspace_read to check whether any page is loaded.";
        else if (/out of time/.test(msg)) hint = "The page or the turn was too slow; call workspace_read.";
        return answer(job, {
          ok: false,
          stage: job.stage,
          error: msg,
          hint: hint,
          view: S.tab,
          page_url: S.browser.url,
        });
      }
    );
  }

  function handleRequest(event) {
    var req = event.request || {};
    var id = event.request_id;
    if (!id) return Promise.resolve();
    if (JOB.seen[id]) return Promise.resolve(); // retry / poll recovery duplicate
    jobRemember(id);
    // A request claimed from the poll has already spent `age_ms` of its budget
    // waiting on a channel that never delivered; do not grant it a fresh one.
    var age = Math.max(0, Number(req.age_ms) || 0);
    var budget = Math.max(1200, (Number(req.timeout_ms) || 12000) - age);
    var now = Date.now();
    var job = {
      id: id,
      kind: req.kind || "open",
      payload: req.payload || {},
      budget: budget,
      arrival: now,
      deadline: now + budget,
      stage: "queued",
      answered: false,
      released: false,
      startedAt: 0,
      fuse: null,
    };
    // Armed on arrival, not on start: a request stuck behind another one still
    // answers before the tool's own budget runs out.
    job.fuse = setTimeout(function () {
      expire(job);
    }, Math.max(700, budget - 800));
    JOB.queue.push(job);
    pump();
    return Promise.resolve();
  }

  // -------------------------------------------------------------------- init
  function wireEvents() {
    var btnClose = $("ws-close");
    if (btnClose) btnClose.addEventListener("click", closePanel);
    var btnToggle = $("workspace-btn");
    if (btnToggle)
      btnToggle.addEventListener("click", function () {
        if (S.open) closePanel();
        else openPanel({ focus: true });
      });

    // v3.0 R7-B: the strip draws and binds its own buttons (ws-tabs.js). What
    // still needs a listener here is the terminal tab's terminal/review switch.
    Array.prototype.forEach.call(document.querySelectorAll(".ws-seg-btn"), function (b) {
      b.addEventListener("click", function () { setSubView(b.getAttribute("data-subview")); });
    });
    // Per-tab scroll: a tab remembers where the user was reading it. The patch
    // is quiet, so scrolling never repaints the strip under the wheel.
    ["ws-files-list", "ws-term", "ws-agents"].forEach(function (id) {
      var n = $(id);
      if (!n) return;
      n.addEventListener("scroll", debounce(function () {
        if (TABS && lastTabId) captureTabState();
      }, 400));
    });

    var grip = $("ws-grip");
    if (grip) {
      var dragging = false;
      var startX = 0;
      var startW = 0;
      grip.addEventListener("pointerdown", function (e) {
        dragging = true;
        startX = e.clientX;
        startW = SA.value || S.width;
        grip.classList.add("dragging");
        grip.setPointerCapture && grip.setPointerCapture(e.pointerId);
        e.preventDefault();
      });
      window.addEventListener("pointermove", function (e) {
        if (!dragging) return;
        var next = clampWidth(startW + (startX - e.clientX));
        SA.value = next;
        applyWidth(next);
        preserveScroll();
      });
      window.addEventListener("pointerup", function () {
        if (!dragging) return;
        dragging = false;
        grip.classList.remove("dragging");
        S.width = Math.round(SA.value);
        animateWidth(clampWidth(S.width));
      });
    }

    var back = $("ws-back");
    if (back) back.addEventListener("click", function () { navAction("back", {}); });
    var fwd = $("ws-fwd");
    if (fwd) fwd.addEventListener("click", function () { navAction("forward", {}); });
    var reload = $("ws-reload");
    if (reload) reload.addEventListener("click", function () { navAction("reload", {}); });
    var zoomIn = $("ws-zoom-in");
    if (zoomIn) zoomIn.addEventListener("click", function () { navAction("zoom", { zoom: Math.min(3, S.zoom + 0.1) }); });
    var zoomOut = $("ws-zoom-out");
    if (zoomOut) zoomOut.addEventListener("click", function () { navAction("zoom", { zoom: Math.max(0.25, S.zoom - 0.1) }); });

    var addr = $("ws-addr");
    if (addr) {
      addr.addEventListener("keydown", function (e) {
        if (typeof isImeEvent === "function" && isImeEvent(e)) return;
        if (e.key !== "Enter") return;
        var v = addr.value.trim();
        if (!v) return;
        if (/^https?:\/\//i.test(v)) openUrl(v);
        else openFileInBrowser(v);
        addr.blur();
      });
    }

    var termCmd = $("ws-term-cmd");
    if (termCmd) {
      termCmd.addEventListener("keydown", function (e) {
        if (typeof isImeEvent === "function" && isImeEvent(e)) {
          e.preventDefault();
          return;
        }
      });
    }
    var form = $("ws-term-form");
    if (form) {
      form.addEventListener("submit", function (e) {
        e.preventDefault();
        if (typeof CloseIme !== "undefined" && CloseIme.isActive && CloseIme.isActive()) return;
        var input = $("ws-term-cmd");
        var cmd = input ? input.value : "";
        if (input) input.value = "";
        runCommand(cmd);
      });
    }
    var stop = $("ws-term-stop");
    if (stop) {
      stop.addEventListener("click", function () {
        postJSON(apiUrl_("/api/workspace/kill"), {}).then(function (r) {
          termLine(t("ws.term.killed", "killed") + " " + ((r && r.killed) || 0), "t-meta");
          runningCmd = null;
          stop.classList.add("hidden");
        });
      });
    }
    var clear = $("ws-term-clear");
    if (clear) {
      clear.addEventListener("click", function () {
        S.termHistory = [];
        var host = $("ws-term");
        if (host) host.innerHTML = "";
        saveState();
      });
    }

    window.addEventListener("message", onFrameMessage);
    window.addEventListener("resize", function () {
      if (S.open) {
        var w = clampWidth(SA.target);
        if (Math.abs(w - SA.target) > 1) animateWidth(w);
      }
    });
  }

  function init() {
    loadState();
    if (!$("workspace")) return false;
    B.frame = $("ws-frame");
    B.wrap = $("ws-frame-wrap");
    if (B.frame) {
      B.frame.addEventListener("load", function () {
        S.browser.loading = false;
        setTimeout(function () {
          if (!B.ready) setBadge(t("ws.bridge.off", "not interactive"));
          setOverlay(null);
        }, 120);
      });
    }
    wireEvents();
    // Announce the panel before anything else can fail: the server uses this to
    // bound a tool call instead of waiting out its whole budget (v1.0.109).
    startHeartbeat();
    // v1.0.109-B: start pulling work now, not after `/api/workspace/config`
    // answers — the channel must not depend on a second request succeeding.
    startChannel();
    applyZoom();
    // R23-B: a cold start is always CLOSED. The panel's open state is not
    // persisted, so there is no restore branch left: the width starts at zero,
    // the body class that makes room for it stays off, and the toolbar button
    // starts unlit. Opening happens only from the toolbar button (a user
    // click) or a workbench tool call.
    applyWidth(0);
    SA.value = 0;
    SA.target = 0;
    var closedPanel = $("workspace");
    if (closedPanel) closedPanel.classList.add("hidden");
    var closedBtn = $("workspace-btn");
    if (closedBtn) closedBtn.classList.remove("on");
    // v3.0 R7-B: the strip is restored from the app's data directory. Only when
    // the tab model is unavailable does the old single-view entry point run.
    if (!initTabs()) setTab(S.tab || "browser", { silent: true });
    jsonFetch(apiUrl_("/api/workspace/config")).then(function (cfg) {
      applyConfig(cfg);
      // A remembered folder can be gone (deleted/renamed) — fall back instead of
      // handing a stale cwd to the terminal.
      startChannel();
      if (S.filesDir) {
        jsonFetch(apiUrl_("/api/workspace/meta") + "?path=" + encodeURIComponent(S.filesDir))
          .then(function (m) {
            if (!m || m.ok === false) {
              S.filesDir = S.cwd || S.home || (S.roots[0] || "");
              saveState();
            }
          })
          .catch(function () {});
      }
      // R23-B: a tab's own view is restored whether or not the panel is open —
      // the panel is always closed now, and opening it has to show what was
      // there. With the tab model the strip restores each tab's state itself
      // (applyTabState), so this single-view restore only runs without it.
      if (!TABS) {
        if (S.browser.url) {
          browserOpen(S.browser.url, S.browser.kind === "remote" ? "remote" : "file", { noHistory: true });
        }
        if (S.tab === "files") loadDir(S.filesDir);
        if (S.tab === "preview" && S.previewPath) previewFile(S.previewPath);
        if (S.tab === "terminal") termRestore();
      }
    });
    return true;
  }

  // Public surface: app.js and the acceptance harness use only these.
  window.CloseWorkspace = {
    init: init,
    stalled: channelStalled,
    restart: restartChannel,
    open: openPanel,
    close: closePanel,
    toggle: togglePanel,
    isOpen: function () {
      return S.open;
    },
    setTab: setTab,
    // v3.0 R7-B: the activity dot of a KIND, kept by the tab model so it never
    // disappears when the strip repaints.
    setDot: function (kind, on) { if (TABS) TABS.setDot(kind, on); },
    tabs: function () { return TABS ? TABS.state() : { tabs: [], active: "" }; },
    openPath: function (p, view) {
      return openFileInBestView(p, view);
    },
    openUrl: openUrl,
    openFileInBrowser: openFileInBrowser,
    previewFile: previewFile,
    loadDir: loadDir,
    handleRequest: handleRequest,
    // v1.0.109-B: the SSE handler calls this — the event parks the request
    // server-side and this makes the panel pick it up immediately.
    wake: wake,
    panelId: function () {
      return PANEL_ID;
    },
    act: actPayload,
    read: readPayload,
    noteDelivered: noteDelivered,
    flushDeliverables: flushDeliverables,
    mirrorTool: mirrorTool,
    runCommand: runCommand,
    state: function () {
      return {
        open: S.open,
        tab: S.tab,
        width: Math.round(SA.value),
        target: Math.round(SA.target),
        zoom: S.zoom,
        browser: { url: S.browser.url, ready: B.ready, title: S.browser.title, history: S.browser.history.length, hi: S.browser.hi },
        previewPath: S.previewPath,
        filesDir: S.filesDir,
        origin: S.origin,
        roots: S.roots,
        terminalLines: S.termHistory.length,
        delivered: S.delivered.length,
        springRunning: SA.running,
        // v1.0.109-C: the renderer's position in the item log, and the protocol
        // version it negotiated (0 = the handshake has not answered yet).
        cursor: STREAM.cursor,
        protocol: PROTO.version,
        panelId: PANEL_ID,
      };
    },
    _spring: SA,
  };
})();
