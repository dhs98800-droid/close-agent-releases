// session_ref.js - v5.3.1 (T09): cross-session references on `@` and quote
// replies from a selection.
//
// `@` inside the composer opens a small local candidate list. Choosing a
// local conversation inserts `@session:<id>`; the server expands that mention
// into a bounded, read-only, untrusted snapshot when the turn is sent (see
// close_core::session_reference), so the text the user typed stays exact.
//
// Selecting text inside a message shows Quote; it inserts a Markdown
// blockquote into the composer, and the transcript renders those lines inside
// a quoted block.
(function () {
  "use strict";

  function tr(key, fb) {
    try {
      if (typeof t === "function") {
        var v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) {}
    return fb;
  }

  // The @token under the caret, or null when the caret is not in a mention.
  // A token is bounded by a word boundary before the @ and whitespace after.
  function findAtToken(text, caret) {
    text = String(text || "");
    if (caret === undefined || caret === null || caret > text.length) caret = text.length;
    var before = text.slice(0, caret);
    var at = before.lastIndexOf("@");
    if (at < 0) return null;
    if (at > 0 && /[A-Za-z0-9_]/.test(text.charAt(at - 1))) return null;
    var token = before.slice(at + 1);
    if (/\s/.test(token)) return null;
    if (!/^[A-Za-z0-9:_-]*$/.test(token)) return null;
    return { at: at, query: token, end: caret };
  }

  // Replace the @token [at, end) with @session:<id> and a trailing space.
  function applyMention(text, span, id) {
    text = String(text || "");
    var mention = "@session:" + id + " ";
    return text.slice(0, span.at) + mention + text.slice(span.end);
  }

  // The Markdown blockquote for a selection.
  function quoteMarkdown(selection) {
    var lines = String(selection || "").replace(/\r\n?/g, "\n").split("\n");
    var out = lines.map(function (l) { return "> " + l; }).join("\n");
    return out + "\n\n";
  }

  // Append a quote to the draft without losing what is already typed.
  function appendQuote(draft, selection) {
    draft = String(draft || "");
    var q = quoteMarkdown(selection);
    if (!q.replace(/[>\s]/g, "")) return draft;
    if (!draft) return q;
    return draft.replace(/\s*$/, "\n\n") + q;
  }

  // True when the session query matches a session row.
  function sessionMatches(row, query) {
    if (!row || !row.id) return false;
    var q = String(query || "").toLowerCase();
    if (!q || q === "session:" || "session:".indexOf(q) === 0) return true;
    if (q.indexOf("session:") !== 0) return false;
    q = q.slice("session:".length);
    if (!q) return true;
    return String(row.id).toLowerCase().indexOf(q) >= 0 ||
      String(row.title || "").toLowerCase().indexOf(q) >= 0;
  }

  function queryOf(token) {
    if (token.indexOf("session:") === 0) return token.slice("session:".length);
    return "";
  }

  function init(opts) {
    opts = opts || {};
    var input = opts.input || (typeof document !== "undefined" ? document.getElementById("task-input") : null);
    var list = opts.list || (typeof document !== "undefined" ? (document.getElementById("dialogue") || document.getElementById("message-list")) : null);
    if (!input) return null;
    var doc = input.ownerDocument || document;
    var root = opts.root || (input.closest ? (input.closest("#composer") || input.parentNode) : input.parentNode) || doc.body;
    var state = { span: null, menu: null, quoteBtn: null, items: [] };

    function closeMenu() {
      if (state.menu && state.menu.parentNode) state.menu.parentNode.removeChild(state.menu);
      state.menu = null;
      state.items = [];
    }

    function choose(id) {
      if (!state.span) return;
      var next = applyMention(input.value, state.span, id);
      input.value = next;
      closeMenu();
      try { input.focus(); } catch (e) {}
      try { input.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
      input.selectionStart = next.length;
      input.selectionEnd = next.length;
    }

    function renderMenu(rows, span) {
      closeMenu();
      if (!rows.length) return;
      state.span = span;
      var menu = doc.createElement("div");
      menu.className = "at-menu";
      menu.setAttribute("role", "listbox");
      var head = doc.createElement("div");
      head.className = "at-menu-head";
      head.textContent = tr("at.sessionsTitle", "Reference a local session");
      menu.appendChild(head);
      rows.forEach(function (row) {
        var item = doc.createElement("button");
        item.type = "button";
        item.className = "at-menu-item";
        item.setAttribute("role", "option");
        item.setAttribute("data-session", row.id);
        var title = doc.createElement("span");
        title.className = "at-menu-title";
        title.textContent = row.title || row.id;
        var id = doc.createElement("span");
        id.className = "at-menu-id";
        id.textContent = "@session:" + row.id;
        item.appendChild(title);
        item.appendChild(id);
        item.addEventListener("mousedown", function (ev) {
          ev.preventDefault();
          choose(row.id);
        });
        menu.appendChild(item);
        state.items.push(item);
      });
      root.appendChild(menu);
      state.menu = menu;
    }

    function refreshAtMenu() {
      var span = findAtToken(input.value, input.selectionStart === undefined ? input.value.length : input.selectionStart);
      if (!span) { closeMenu(); return; }
      var q = span.query;
      // Only session references are offered in this menu.
      if (!(q === "" || "session:".indexOf(q) === 0 || q.indexOf("session:") === 0)) {
        closeMenu();
        return;
      }
      var query = queryOf(q);
      var fetcher = (window.CloseLocalUx && window.CloseLocalUx.fetchSessions) || function () { return Promise.resolve([]); };
      var mine = span;
      Promise.resolve(fetcher(query)).then(function (rows) {
        var current = findAtToken(input.value, input.selectionStart === undefined ? input.value.length : input.selectionStart);
        if (!current || current.at !== mine.at) return;
        var filtered = (rows || []).filter(function (r) { return sessionMatches(r, current.query); });
        renderMenu(filtered, current);
      }).catch(function () { closeMenu(); });
    }

    input.addEventListener("input", function () {
      try { refreshAtMenu(); } catch (e) {}
    });
    input.addEventListener("keydown", function (ev) {
      // Shared IME guard: Escape during composition closes the candidate window.
      if (typeof isImeEvent === "function" ? isImeEvent(ev) : (ev && (ev.isComposing || ev.keyCode === 229))) return;
      if (ev.key === "Escape" && state.menu) { closeMenu(); if (ev && ev.stopPropagation) ev.stopPropagation(); }
    });
    input.addEventListener("blur", function () { setTimeout(closeMenu, 120); });

    function hideQuote() {
      if (state.quoteBtn && state.quoteBtn.parentNode) state.quoteBtn.parentNode.removeChild(state.quoteBtn);
      state.quoteBtn = null;
    }

    function showQuoteButton(selectionText, rect) {
      hideQuote();
      var btn = doc.createElement("button");
      btn.type = "button";
      btn.className = "quote-action";
      btn.textContent = tr("quote.action", "Quote");
      btn.setAttribute("aria-label", tr("quote.action", "Quote"));
      if (rect) {
        try {
          btn.style.position = "fixed";
          btn.style.left = Math.max(8, rect.left + rect.width / 2 - 28) + "px";
          btn.style.top = Math.max(8, rect.top - 34) + "px";
        } catch (e) {}
      }
      btn.addEventListener("mousedown", function (ev) {
        ev.preventDefault();
        input.value = appendQuote(input.value, selectionText);
        hideQuote();
        try { input.focus(); } catch (e) {}
        try { input.dispatchEvent(new Event("input", { bubbles: true })); } catch (e) {}
        if (typeof showToast === "function") { try { showToast(tr("quote.inserted", "Quoted in the composer"), 1600); } catch (e) {} }
      });
      doc.body.appendChild(btn);
      state.quoteBtn = btn;
    }

    function onMouseUp() {
      try {
        var sel = window.getSelection ? window.getSelection() : null;
        if (!sel || sel.isCollapsed) { hideQuote(); return; }
        var text = String(sel.toString() || "").trim();
        if (!text) { hideQuote(); return; }
        var node = sel.anchorNode;
        var el = node && node.nodeType === 1 ? node : (node && node.parentElement ? node.parentElement : null);
        if (!el || !list || !list.contains || !list.contains(el)) { hideQuote(); return; }
        var bubble = el.closest ? el.closest(".msg, .bubble") : el;
        if (!bubble || !list.contains(bubble)) { hideQuote(); return; }
        var rect = null;
        try { rect = sel.getRangeAt(0).getBoundingClientRect(); } catch (e) {}
        showQuoteButton(text, rect);
      } catch (e) { hideQuote(); }
    }
    if (list && list.addEventListener) list.addEventListener("mouseup", onMouseUp);
    if (doc && doc.addEventListener) doc.addEventListener("mousedown", function (ev) {
      if (state.quoteBtn && ev.target !== state.quoteBtn) hideQuote();
      if (state.menu && state.menu !== ev.target && !state.menu.contains(ev.target)) closeMenu();
    });

    return {
      refreshAtMenu: refreshAtMenu,
      closeMenu: closeMenu,
      hideQuote: hideQuote,
      state: state
    };
  }

  window.CloseSessionRef = {
    findAtToken: findAtToken,
    applyMention: applyMention,
    quoteMarkdown: quoteMarkdown,
    appendQuote: appendQuote,
    sessionMatches: sessionMatches,
    init: init
  };

  if (typeof document !== "undefined" && document.addEventListener) {
    document.addEventListener("DOMContentLoaded", function () {
      try { init(); } catch (e) {}
    });
  }
})();
