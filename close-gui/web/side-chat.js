// v3.0 R8-F2: side chat — a second conversation in the workbench.
//
// The workbench needed a place to ask a question WITHOUT leaving the thread you
// are working in. That is all this is: same workspace, its own session id, its
// own history. It is not a second window and it does not share the main
// conversation's state: if the two ever shared a session id, a message sent
// here would land in the transcript over there, which is exactly the failure
// the acceptance forbids.
//
// Everything that talks to the server is injected (see create()), so this file
// is driven under the DOM shim in tests with a fake transport and runs against
// the real endpoints in the app.
//
// Transport (the app wires these to the REST API):
//   createSession(cb)            -> cb(id)          POST /api/sessions
//   history(sid, cb)             -> cb({messages})  GET  /api/history?session=
//   send(sid, text, cb)          -> cb({ok})        POST /api/chat
//   loadSession(cb)              -> cb(id | null)   GET  /api/sidechat
//   saveSession(id)                                 PUT  /api/sidechat
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseSideChat = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  var POLL_MS = 800;
  var MAX_POLLS = 45;   // ~36s: a side question is short, and silence must end.

  function tt(key, fallback) {
    try {
      if (typeof t === "function") {
        var v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) { /* no dictionary under the shim */ }
    return fallback;
  }

  function el(doc, tag, cls, text) {
    var node = doc.createElement(tag);
    // className, not setAttribute("class"): the DOM shim keeps classList in
    // sync only through the property.
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  }

  function create(opts) {
    opts = opts || {};
    var doc = opts.document;
    var api = opts.api || {};
    var pollMs = typeof opts.pollMs === "number" ? opts.pollMs : POLL_MS;
    var S = {
      sid: "",
      host: null,
      messages: [],
      pending: false,
      polls: 0,
      timer: 0,
      status: "",
      bound: false,
    };

    /// innerHTML alone does not empty a container under the DOM shim, so a
    /// repaint would stack transcripts (two replies where there is one).
    function clearNode(node) {
      if (!node) return;
      node.innerHTML = "";
      while (node.children && node.children.length) node.removeChild(node.children[0]);
    }

    function render() {
      if (!S.host) return;
      clearNode(S.host);
      S.host.appendChild(head());
      var log = el(doc, "div", "sc-log");
      log.setAttribute("data-role", "side");
      log.setAttribute("data-session", S.sid || "");
      if (!S.messages.length) {
        log.appendChild(el(doc, "div", "sc-empty", tt("ws.sidechat.empty",
          "This is a second conversation: same workspace, its own history.")));
      }
      S.messages.forEach(function (m) {
        var row = el(doc, "div", "sc-msg " + (m.role === "user" ? "user" : "bot"));
        row.setAttribute("data-role", m.role || "assistant");
        row.appendChild(el(doc, "span", "sc-who", m.role === "user" ? "You" : "Close"));
        row.appendChild(el(doc, "span", "sc-text", m.content || ""));
        log.appendChild(row);
      });
      S.host.appendChild(log);
      S.host.appendChild(composer());
    }

    function head() {
      var bar = el(doc, "div", "sc-head");
      bar.appendChild(el(doc, "span", "sc-title", tt("ws.sidechat.title", "Side chat")));
      if (S.sid) {
        var tag = el(doc, "span", "sc-session", S.sid.slice(0, 8));
        tag.setAttribute("data-session", S.sid);
        tag.setAttribute("title", S.sid);
        bar.appendChild(tag);
      }
      if (S.status) {
        var st = el(doc, "span", "sc-status", S.status);
        st.setAttribute("data-status", S.status);
        bar.appendChild(st);
      }
      var fresh = el(doc, "button", "sc-new", tt("ws.sidechat.new", "New side conversation"));
      fresh.setAttribute("type", "button");
      bar.appendChild(fresh);
      return bar;
    }

    function composer() {
      var form = el(doc, "form", "sc-form");
      var input = el(doc, "textarea", "sc-input");
      input.setAttribute("rows", "1");
      input.setAttribute("placeholder", tt("ws.sidechat.placeholder", "Ask something in a second conversation…"));
      form.appendChild(input);
      var btn = el(doc, "button", "sc-send", tt("ws.sidechat.send", "Send"));
      btn.setAttribute("type", "button");
      if (S.pending) btn.setAttribute("disabled", "1");
      form.appendChild(btn);
      return form;
    }

    function setStatus(status) {
      S.status = status || "";
      render();
    }

    /// Start (or keep) this pane's own session. A saved id is reused only when
    /// the server still has it; otherwise a fresh one is created, so a deleted
    /// conversation never makes this pane write into a dead id.
    function ensureSession(cb) {
      if (S.sid) { cb(S.sid); return; }
      var saved = typeof api.loadSession === "function" ? api.loadSession : function (done) { done(null); };
      saved(function (id) {
        id = typeof id === "string" ? id : "";
        if (id) {
          S.sid = id;
          if (typeof api.saveSession === "function") api.saveSession(id);
          cb(id);
          return;
        }
        var create = typeof api.createSession === "function" ? api.createSession : function (done) { done(""); };
        create(function (created) {
          S.sid = typeof created === "string" ? created : "";
          if (S.sid && typeof api.saveSession === "function") api.saveSession(S.sid);
          cb(S.sid);
        });
      });
    }

    function messagesOf(payload) {
      if (!payload) return [];
      if (Array.isArray(payload.messages)) return payload.messages;
      if (Array.isArray(payload.history)) return payload.history;
      if (Array.isArray(payload)) return payload;
      return [];
    }

    /// Read THIS session's history. The id is always explicit: the server's
    /// no-parameter fallback is the main conversation, and reading that here is
    /// precisely the cross-talk this pane must not have.
    function refresh(cb) {
      if (!S.sid) { if (cb) cb(); return; }
      if (typeof api.history !== "function") { if (cb) cb(); return; }
      api.history(S.sid, function (payload) {
        var list = messagesOf(payload);
        // v3.0.6 (I-37): an EMPTY history used to leave the previous array in
        // place, so an optimistic message the server never received stayed on
        // screen forever. The server is the authority, including when it says
        // "nothing here".
        S.messages = list.filter(function (m) {
          return m && (m.role === "user" || m.role === "assistant" || m.role === "tool");
        }).map(function (m) {
          return { role: m.role, content: String(m.content == null ? "" : m.content) };
        });
        render();
        if (cb) cb();
      });
    }

    function stopPolling() {
      if (S.timer) { clearTimeout(S.timer); S.timer = 0; }
    }

    function poll() {
      if (!S.pending) return;
      S.polls += 1;
      if (S.polls > MAX_POLLS) {
        S.pending = false;
        S.status = tt("ws.sidechat.timeout", "No reply arrived");
        render();
        return;
      }
      refresh(function () {
        var last = S.messages.length ? S.messages[S.messages.length - 1] : null;
        if (last && last.role === "assistant" && last.content) {
          S.pending = false;
          S.status = "";
          render();
          return;
        }
        S.timer = setTimeout(poll, pollMs);
      });
    }

    function send(text) {
      text = String(text || "").trim();
      if (!text || S.pending) return false;
      S.pending = true;
      S.polls = 0;
      // Optimistic: the user's own line appears immediately, in THIS pane.
      S.messages = S.messages.concat([{ role: "user", content: text }]);
      render();
      ensureSession(function (sid) {
        if (!sid) {
          S.pending = false;
          S.status = tt("ws.sidechat.failed", "the side conversation could not start");
          render();
          return;
        }
        var post = typeof api.send === "function" ? api.send : function (id, body, done) { done({ ok: false }); };
        post(sid, text, function (res) {
          if (res && res.ok === false) {
            S.pending = false;
            S.status = String(res.error || tt("ws.sidechat.failed", "the side conversation could not start"));
            render();
            return;
          }
          stopPolling();
          S.timer = setTimeout(poll, pollMs);
        });
      });
      return true;
    }

    function newSession() {
      S.sid = "";
      S.messages = [];
      S.status = "";
      S.pending = false;
      stopPolling();
      ensureSession(function () { render(); });
      render();
    }

    function bind() {
      if (S.bound || !S.host) return;
      S.bound = true;
      S.host.addEventListener("click", function (ev) {
        var t = ev.target;
        if (!t) return;
        if (cls(t, "sc-send")) {
          var input = byClass(S.host, "sc-input");
          if (input) {
            send(input.textContent || input.value || "");
            input.value = "";
          }
          return;
        }
        if (cls(t, "sc-new")) newSession();
      });
      S.host.addEventListener("keydown", function (ev) {
        // v3.1.1: while an IME composition is open Enter commits the candidate
        // text; sending here would submit half-written Chinese.
        if ((typeof isImeEvent === "function" && isImeEvent(ev)) || ev.isComposing || ev.keyCode === 229) return;
        if (ev.key !== "Enter" || ev.shiftKey) return;
        if (!cls(ev.target, "sc-input")) return;
        ev.preventDefault();
        var input = ev.target;
        send(input.value || input.textContent || "");
        input.value = "";
      });
    }

    function cls(node, name) {
      if (!node) return false;
      if (node.classList && node.classList.contains && node.classList.contains(name)) return true;
      return (" " + ((node.getAttribute && node.getAttribute("class")) || "") + " ").indexOf(" " + name + " ") !== -1;
    }
    function byClass(host, name) {
      var all = host.querySelectorAll("." + name);
      return all && all.length ? all[0] : null;
    }

    function render_into(host) {
      S.host = host;
      render();
      bind();
      return S.host;
    }

    function arm() {
      // Idempotent: every time the tab becomes active.
      var host = opts.host || null;
      if (host) render_into(host);
      ensureSession(function () {
        render();
        bind();
        refresh();
      });
    }

    return {
      render: render_into,
      arm: arm,
      send: send,
      refresh: refresh,
      newSession: newSession,
      status: function () { return S.status; },
      sessionId: function () { return S.sid; },
      messages: function () { return S.messages.slice(); },
      isPending: function () { return S.pending; },
    };
  }

  return { create: create, POLL_MS: POLL_MS, MAX_POLLS: MAX_POLLS };
});


// ---------------------------------------------------------------------------
// The app: build the one instance and wire it to the real endpoints.
// ---------------------------------------------------------------------------
if (typeof window !== "undefined" && typeof document !== "undefined" && window.CloseSideChat) {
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

    var inst = CloseSideChat.create({
      document: document,
      host: document.getElementById("ws-sidechat"),
      api: {
        // detached: a second pane must not take over the active session.
        createSession: function (cb) {
          fetchJSON("/api/sessions?detached=1", { method: "POST" }).then(function (d) {
            cb(d && d.task_id ? d.task_id : "");
          }).catch(function () { cb(""); });
        },
        history: function (sid, cb) {
          fetchJSON("/api/history?session=" + encodeURIComponent(sid)).then(cb).catch(function () { cb(null); });
        },
        send: function (sid, text, cb) {
          fetchJSON("/api/chat", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            // session_id is explicit: without it the server falls back to the
            // MAIN conversation, which is the cross-talk this pane forbids.
            body: JSON.stringify({ input: text, session_id: sid, mode: "do" }),
          }).then(function (d) { cb(d || { ok: true }); })
            .catch(function (e) { cb({ ok: false, error: String(e && e.message ? e.message : e) }); });
        },
        loadSession: function (cb) {
          fetchJSON("/api/sidechat").then(function (d) {
            var st = d && d.state;
            cb(st && typeof st.session_id === "string" ? st.session_id : null);
          }).catch(function () { cb(null); });
        },
        saveSession: function (id) {
          fetchJSON("/api/sidechat", {
            method: "PUT",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ session_id: id }),
          }).catch(function () {});
        },
      },
    });

    CloseSideChat.arm = function () {
      inst.arm();
    };
    CloseSideChat.instance = inst;
  })();
}

