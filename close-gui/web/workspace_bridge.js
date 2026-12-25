/* Close Agent 1.0.108 — workspace bridge.
 *
 * Injected by the workspace content origin into every HTML document it serves.
 * It runs INSIDE the previewed page, which lives on a different origin than the
 * app, so the app can never touch this DOM directly and this page can never
 * touch the app. Everything travels over postMessage, and the parent validates
 * `event.source === iframe.contentWindow`.
 *
 * Contract (parent → page): {__close:1, id, op, ...}
 *                          page → parent: {__close:1, id, ok, data|error}
 * Ops: ping | prepare | perform | state | highlight
 *
 * The bridge deliberately exposes DOM *primitives*, never a general eval: no
 * fetch, no storage access, no navigation control. That keeps a generated page
 * from turning into a way to drive the app.
 */
(function () {
  "use strict";
  if (window.__closeWorkspaceBridge) return;
  window.__closeWorkspaceBridge = 1;

  var REF_ATTR = "data-close-ref";
  var refSeq = 0;
  var errors = [];
  var lastPointer = null;
  var INTERACTIVE = "a,button,input,select,textarea,summary,label,[role=button],[role=link],[role=tab],[role=checkbox],[role=menuitem],[tabindex],[onclick],[contenteditable=true]";

  // v3.0.6 (I-22): WHO may drive this page.
  //
  // The bridge checked `e.source === window.parent` and nothing else, and the
  // content CSP lets any loopback port frame a workspace document. Any page on
  // another local port could therefore take the parent's place and drive
  // perform (click/type/drag) or read the document back through state.
  //
  // The parent's origin is known from `document.referrer` (the app embedder).
  // When the app strips the referrer, only a loopback origin can be the app, so
  // that is the fallback — never "anything".
  var parentOrigin = (function () {
    try {
      return document.referrer ? new URL(document.referrer).origin : "";
    } catch (e) {
      return "";
    }
  })();
  function isLoopbackOrigin(origin) {
    return /^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$/.test(String(origin || ""));
  }
  function trustedParent(origin) {
    if (!origin) return false;
    if (parentOrigin) return origin === parentOrigin;
    return isLoopbackOrigin(origin);
  }

  function post(msg) {
    msg.__close = 1;
    try {
      if (window.parent && window.parent !== window) {
        // Empty targetOrigin means "the app did not tell us"; postMessage with
        // "" would throw, so only then fall back to "*".
        window.parent.postMessage(msg, parentOrigin || "*");
      }
    } catch (e) {
      /* detached frame */
    }
  }

  function recordError(kind, text) {
    if (!text) return;
    errors.push({ kind: kind, text: String(text).slice(0, 300) });
    if (errors.length > 20) errors.shift();
  }

  window.addEventListener("error", function (e) {
    recordError("error", (e && e.message) || "script error");
  });
  window.addEventListener("unhandledrejection", function (e) {
    recordError("promise", (e && e.reason && (e.reason.message || e.reason)) || "unhandled rejection");
  });
  var origConsoleError = console.error;
  if (typeof origConsoleError === "function") {
    console.error = function () {
      try {
        var parts = [];
        for (var i = 0; i < arguments.length; i++) parts.push(String(arguments[i]));
        recordError("console", parts.join(" "));
      } catch (e) {}
      return origConsoleError.apply(console, arguments);
    };
  }

  function isVisible(el) {
    if (!el || !el.getBoundingClientRect) return false;
    var r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) return false;
    var cs = window.getComputedStyle(el);
    if (!cs) return false;
    if (cs.visibility === "hidden" || cs.display === "none") return false;
    if (parseFloat(cs.opacity || "1") < 0.05) return false;
    if (r.bottom < -2000 || r.top > (window.innerHeight || 0) + 4000) return false;
    return true;
  }

  function clip(s, n) {
    if (s === null || s === undefined) return "";
    var t = String(s).replace(/\s+/g, " ").trim();
    return t.length > n ? t.slice(0, n) + "…" : t;
  }

  function labelOf(el) {
    if (!el || !el.tagName) return "";
    var tag = el.tagName.toLowerCase();
    var role = el.getAttribute && el.getAttribute("role");
    var parts = [tag];
    if (role) parts.push("role=" + role);
    if (el.type) parts.push("type=" + el.type);
    if (el.id) parts.push("#" + el.id);
    var text =
      (el.getAttribute && (el.getAttribute("aria-label") || el.getAttribute("title"))) ||
      (tag === "input" || tag === "textarea" || tag === "select" ? el.value : "") ||
      el.innerText ||
      el.textContent ||
      (el.getAttribute && el.getAttribute("placeholder")) ||
      "";
    var out = parts.join(" ") + (text ? " \u201c" + clip(text, 70) + "\u201d" : "");
    if (el.href && tag === "a") out += " → " + clip(el.getAttribute("href"), 80);
    return out;
  }

  function ensureRef(el) {
    if (!el || !el.setAttribute) return null;
    var existing = el.getAttribute(REF_ATTR);
    if (existing) return parseInt(existing, 10);
    var n = ++refSeq;
    el.setAttribute(REF_ATTR, String(n));
    return n;
  }

  function rectOf(el) {
    var r = el.getBoundingClientRect();
    return {
      x: Math.round(r.left),
      y: Math.round(r.top),
      w: Math.round(r.width),
      h: Math.round(r.height),
      cx: Math.round(r.left + r.width / 2),
      cy: Math.round(r.top + r.height / 2),
    };
  }

  function collectElements(limit) {
    var out = [];
    var nodes = document.querySelectorAll(INTERACTIVE);
    for (var i = 0; i < nodes.length && out.length < limit; i++) {
      var el = nodes[i];
      if (!isVisible(el)) continue;
      var ref = ensureRef(el);
      if (ref === null) continue;
      out.push({
        ref: ref,
        label: labelOf(el),
        rect: rectOf(el),
        tag: el.tagName.toLowerCase(),
        disabled: !!el.disabled,
      });
    }
    return out;
  }

  function findByRef(ref) {
    if (ref === null || ref === undefined) return null;
    try {
      return document.querySelector("[" + REF_ATTR + '="' + String(ref).replace(/"/g, "") + '"]');
    } catch (e) {
      return null;
    }
  }

  function resolveTarget(t) {
    if (!t) return null;
    if (t.ref !== null && t.ref !== undefined) {
      var byRef = findByRef(t.ref);
      if (byRef) return byRef;
    }
    if (t.selector) {
      try {
        var bySel = document.querySelector(t.selector);
        if (bySel) return bySel;
      } catch (e) {
        return null;
      }
    }
    if (typeof t.x === "number" && typeof t.y === "number") {
      return document.elementFromPoint(t.x, t.y);
    }
    return null;
  }

  function scrollIntoViewIfNeeded(el) {
    if (!el || !el.scrollIntoView) return;
    var r = el.getBoundingClientRect();
    var vh = window.innerHeight || 0;
    var vw = window.innerWidth || 0;
    var outside = r.top < 8 || r.bottom > vh - 8 || r.left < 0 || r.right > vw;
    if (outside) {
      try {
        el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      } catch (e) {
        try {
          el.scrollIntoView();
        } catch (e2) {}
      }
    }
  }

  function pointFor(el, t) {
    if (typeof t.x === "number" && typeof t.y === "number") return { x: t.x, y: t.y };
    var r = el.getBoundingClientRect();
    return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) };
  }

  function fire(el, type, x, y, extra) {
    var base = {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: x,
      clientY: y,
      view: window,
    };
    if (extra) for (var k in extra) base[k] = extra[k];
    var ev;
    try {
      if (type.indexOf("pointer") === 0 && typeof PointerEvent === "function") {
        ev = new PointerEvent(type, base);
      } else if (type.indexOf("mouse") === 0) {
        ev = new MouseEvent(type, base);
      } else {
        ev = new Event(type, base);
      }
    } catch (e) {
      ev = document.createEvent("MouseEvents");
      ev.initMouseEvent(type, true, true, window, 1, 0, 0, x, y, false, false, false, false, 0, null);
    }
    try {
      el.dispatchEvent(ev);
    } catch (e) {}
    return ev;
  }

  /** Nearest ancestor (or self) that is a real link with an href. */
  function linkOf(el) {
    var node = el;
    while (node && node !== document.body) {
      if (node.tagName && node.tagName.toLowerCase() === "a" && node.getAttribute && node.getAttribute("href")) {
        return node;
      }
      node = node.parentNode;
    }
    return null;
  }

  function realClick(el, x, y) {
    fire(el, "pointerover", x, y, { pointerType: "mouse", isPrimary: true });
    fire(el, "mouseover", x, y);
    fire(el, "pointerdown", x, y, { pointerType: "mouse", isPrimary: true, buttons: 1, button: 0 });
    fire(el, "mousedown", x, y, { buttons: 1, button: 0 });
    try {
      if (el.focus) el.focus({ preventScroll: true });
    } catch (e) {}
    fire(el, "pointerup", x, y, { pointerType: "mouse", isPrimary: true, buttons: 0, button: 0 });
    fire(el, "mouseup", x, y, { buttons: 0, button: 0 });
    var ev = fire(el, "click", x, y, { buttons: 0, button: 0, detail: 1 });
    // A synthetic click on <a href> WOULD navigate the frame, which would drop
    // it out of the workspace's proxy/history model (and out of the bridge).
    // Cancel it and report the destination so the parent can route it.
    var link = linkOf(el);
    if (link) {
      try {
        ev.preventDefault();
      } catch (e) {}
      return { navigate_to: link.href, link_text: clip(link.textContent, 60) };
    }
    return null;
  }

  function nativeSetValue(el, value) {
    var proto = el.tagName === "TEXTAREA" ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
    var desc = Object.getOwnPropertyDescriptor(proto, "value");
    if (desc && desc.set) desc.set.call(el, value);
    else el.value = value;
  }

  function doType(el, text) {
    if (!el) return { ok: false, error: "no target element" };
    text = String(text === null || text === undefined ? "" : text);
    var tag = (el.tagName || "").toLowerCase();
    try {
      el.focus({ preventScroll: true });
    } catch (e) {}
    if (tag === "input" || tag === "textarea") {
      var prior = el.value || "";
      var next = prior + text;
      nativeSetValue(el, next);
      for (var i = 0; i < text.length; i++) {
        fire(el, "keydown", 0, 0, { key: text[i] });
      }
      fire(el, "input", 0, 0);
      fire(el, "keyup", 0, 0, { key: text[text.length - 1] || "" });
      fire(el, "change", 0, 0);
      return { ok: true, value_set: clip(next, 120) };
    }
    if (el.isContentEditable) {
      try {
        var sel = window.getSelection();
        var range = document.createRange();
        range.selectNodeContents(el);
        range.collapse(false);
        sel.removeAllRanges();
        sel.addRange(range);
        if (!document.execCommand || !document.execCommand("insertText", false, text)) {
          el.textContent = (el.textContent || "") + text;
        }
      } catch (e) {
        el.textContent = (el.textContent || "") + text;
      }
      fire(el, "input", 0, 0);
      return { ok: true, value_set: clip(el.textContent, 120) };
    }
    // Not a text field: at least deliver the keystrokes to it.
    for (var j = 0; j < text.length; j++) fire(el, "keydown", 0, 0, { key: text[j] });
    fire(el, "keyup", 0, 0, { key: text[text.length - 1] || "" });
    return { ok: true, note: "target is not a text field; keystrokes only", value_set: null };
  }

  function doScroll(dx, dy, el) {
    var sx = window.scrollX || 0;
    var sy = window.scrollY || 0;
    dx = Number(dx || 0);
    dy = Number(dy || 0);
    var target = el && el.scrollHeight > el.clientHeight ? el : null;
    if (target) {
      target.scrollTop += dy;
      target.scrollLeft += dx;
      fire(target, "scroll", 0, 0);
    } else {
      window.scrollBy(dx, dy);
    }
    // A wheel event too, so canvas/parallax listeners react like a real wheel.
    var wheelTarget = el || document.elementFromPoint((window.innerWidth || 2) / 2, (window.innerHeight || 2) / 2) || document.body;
    try {
      wheelTarget.dispatchEvent(
        new WheelEvent("wheel", { bubbles: true, cancelable: true, deltaX: dx, deltaY: dy, clientX: (window.innerWidth || 2) / 2, clientY: (window.innerHeight || 2) / 2 })
      );
    } catch (e) {}
    return { from: { x: Math.round(sx), y: Math.round(sy) }, to: { x: Math.round(window.scrollX || 0), y: Math.round(window.scrollY || 0) } };
  }

  function doDrag(fromEl, from, to, steps) {
    steps = Math.max(3, Math.min(24, steps || 10));
    var startEl = fromEl || document.elementFromPoint(from.x, from.y) || document.body;
    fire(startEl, "pointerdown", from.x, from.y, { pointerType: "mouse", isPrimary: true, buttons: 1, button: 0 });
    fire(startEl, "mousedown", from.x, from.y, { buttons: 1, button: 0 });
    for (var i = 1; i <= steps; i++) {
      var t = i / steps;
      var x = from.x + (to.x - from.x) * t;
      var y = from.y + (to.y - from.y) * t;
      var el = document.elementFromPoint(x, y) || document.body;
      fire(el, "pointermove", x, y, { pointerType: "mouse", isPrimary: true, buttons: 1 });
      fire(el, "mousemove", x, y, { buttons: 1 });
      if (startEl !== el) {
        fire(el, "pointerover", x, y, { pointerType: "mouse", isPrimary: true, buttons: 1 });
      }
    }
    var endEl = document.elementFromPoint(to.x, to.y) || document.body;
    fire(endEl, "pointerup", to.x, to.y, { pointerType: "mouse", isPrimary: true, buttons: 0 });
    fire(endEl, "mouseup", to.x, to.y, { buttons: 0 });
    fire(endEl, "click", to.x, to.y, { buttons: 0 });
    return { from: from, to: to, steps: steps };
  }

  var KEY_CODES = {
    Enter: 13, Escape: 27, Tab: 9, Backspace: 8, Delete: 46, Space: 32,
    ArrowUp: 38, ArrowDown: 40, ArrowLeft: 37, ArrowRight: 39,
    Home: 36, End: 35, PageUp: 33, PageDown: 34,
  };

  function doKey(name, el) {
    var target = el || document.activeElement || document.body;
    var key = String(name || "");
    var code = KEY_CODES[key] || (key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0);
    var init = { key: key, code: key, keyCode: code, which: code, bubbles: true, cancelable: true };
    var down = new KeyboardEvent("keydown", init);
    target.dispatchEvent(down);
    if (key === "Enter" && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || (target.form && key === "Enter"))) {
      fire(target, "change", 0, 0);
      if (target.form && typeof target.form.requestSubmit === "function" && target.type !== "button") {
        // Let the page's own submit handler see a real submit intent.
        if (!down.defaultPrevented) {
          try {
            target.form.requestSubmit();
          } catch (e) {}
        }
      }
    }
    target.dispatchEvent(new KeyboardEvent("keyup", init));
    return { ok: true, key: key };
  }

  function doSelect(el, text) {
    if (!el || el.tagName !== "SELECT") return { ok: false, error: "target is not a <select>" };
    var wanted = clip(text, 200);
    var found = -1;
    for (var i = 0; i < el.options.length; i++) {
      var o = el.options[i];
      if (clip(o.textContent, 200) === wanted || o.value === wanted) {
        found = i;
        break;
      }
    }
    if (found < 0) {
      var opts = [];
      for (var j = 0; j < el.options.length && j < 20; j++) opts.push(clip(el.options[j].textContent, 60));
      return { ok: false, error: "no option matching \u201c" + wanted + "\u201d", options: opts };
    }
    el.selectedIndex = found;
    fire(el, "input", 0, 0);
    fire(el, "change", 0, 0);
    return { ok: true, selected: clip(el.options[found].textContent, 120), value: el.value };
  }

  function pageState(opt) {
    opt = opt || {};
    var maxText = Math.max(200, Math.min(20000, opt.max_chars || 4000));
    var doc = document.documentElement;
    var text = "";
    try {
      text = (document.body && (document.body.innerText || document.body.textContent)) || "";
    } catch (e) {}
    text = String(text).replace(/\n{3,}/g, "\n\n").trim();
    var truncated = text.length > maxText;
    return {
      url: location.href,
      title: document.title || "",
      scroll: {
        x: Math.round(window.scrollX || 0),
        y: Math.round(window.scrollY || 0),
        height: Math.round((doc && doc.scrollHeight) || 0),
        viewport: { w: window.innerWidth || 0, h: window.innerHeight || 0 },
      },
      text: truncated ? text.slice(0, maxText) : text,
      text_truncated: truncated,
      elements: opt.elements === false ? [] : collectElements(opt.limit || 80),
      errors: errors.slice(-8),
      focused: document.activeElement && document.activeElement !== document.body ? labelOf(document.activeElement) : null,
    };
  }

  function highlight(el) {
    if (!el) return false;
    var prev = el.style.outline;
    el.style.outline = "2px solid rgba(79,70,229,.85)";
    el.style.outlineOffset = "2px";
    setTimeout(function () {
      el.style.outline = prev || "";
      el.style.outlineOffset = "";
    }, 420);
    return true;
  }

  function handle(msg) {
    var op = msg.op;
    var out = { __close: 1, id: msg.id, ok: true };
    try {
      if (op === "ping") {
        out.data = { pong: true, url: location.href };
      } else if (op === "prepare") {
        var el = resolveTarget(msg.target || {});
        if (!el) {
          out.ok = false;
          out.error = "target not found (stale ref? call workspace_read again)";
        } else {
          scrollIntoViewIfNeeded(el);
          var pt = pointFor(el, msg.target || {});
          lastPointer = pt;
          out.data = { rect: rectOf(el), label: labelOf(el), point: pt };
        }
      } else if (op === "perform") {
        var t = msg.target || {};
        var target = resolveTarget(t);
        var action = msg.action;
        if (action === "click") {
          if (!target) {
            out.ok = false;
            out.error = "target not found";
          } else {
            var p = pointFor(target, t);
            var nav = realClick(target, p.x, p.y);
            out.data = { clicked: labelOf(target), point: p };
            if (nav) out.data.navigate_to = nav.navigate_to;
          }
        } else if (action === "type") {
          out.data = doType(target, msg.text);
          if (!out.data.ok) {
            out.ok = false;
            out.error = out.data.error;
          }
        } else if (action === "scroll") {
          out.data = doScroll(msg.dx, msg.dy, target);
        } else if (action === "drag") {
          var from = { x: t.x, y: t.y };
          var to = { x: t.x + Number(msg.dx || 0), y: t.y + Number(msg.dy || 0) };
          if (typeof t.cx === "number") from = { x: t.cx, y: t.cy };
          out.data = doDrag(target, from, to, msg.steps);
        } else if (action === "key") {
          out.data = doKey(msg.text, target);
        } else if (action === "select") {
          out.data = doSelect(target, msg.text);
          if (!out.data.ok) {
            out.ok = false;
            out.error = out.data.error;
          }
        } else if (action === "move") {
          var mp = pointFor(target || document.body, t);
          var hoverEl = document.elementFromPoint(mp.x, mp.y) || document.body;
          fire(hoverEl, "pointerover", mp.x, mp.y, { pointerType: "mouse", isPrimary: true });
          fire(hoverEl, "mouseover", mp.x, mp.y);
          fire(hoverEl, "pointermove", mp.x, mp.y, { pointerType: "mouse", isPrimary: true });
          fire(hoverEl, "mousemove", mp.x, mp.y);
          out.data = { hovered: labelOf(hoverEl), point: mp };
        } else if (action === "highlight") {
          out.data = { highlighted: highlight(target) };
        } else {
          out.ok = false;
          out.error = "bridge does not perform action: " + action;
        }
      } else if (op === "state") {
        out.data = pageState(msg.opt || {});
      } else {
        out.ok = false;
        out.error = "unknown bridge op: " + op;
      }
    } catch (e) {
      out.ok = false;
      out.error = String((e && e.message) || e);
    }
    post(out);
  }

  window.addEventListener("message", function (e) {
    if (!e.data || e.data.__close !== 1) return;
    if (window.parent && e.source !== window.parent) return;
    // v3.0.6 (I-22): the origin check that was missing. A message from any
    // other local page is dropped before it can touch the DOM.
    if (!trustedParent(e.origin)) return;
    if (!parentOrigin && e.origin) parentOrigin = e.origin;
    handle(e.data);
  });

  // Announce readiness once the DOM is usable, and again after load so a page
  // that rewrote the title gets reported.
  function announce() {
    post({ kind: "ready", url: location.href, title: document.title, readyState: document.readyState });
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", announce);
  } else {
    announce();
  }
  window.addEventListener("load", announce);
  window.addEventListener("hashchange", announce);
  window.addEventListener("popstate", announce);
})();
