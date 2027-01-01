// local_ux.js - v5.3.1 (T08/T09): shared local interaction helpers.
//
// T08 Secret Mask: a credential the user sent (or a tool printed) is drawn
// with its tail covered so a screen share, a screenshot or a shoulder does
// not capture it. The mask is a DISPLAY copy: the stored message, the text
// sent to the model and the copy action keep the original.
//
// The rule table below mirrors close-core/src/secret_mask.rs FORMATS entry
// for entry; the Rust test `t08_the_web_rule_table_matches_the_core` parses
// this file and compares the two, so the two front ends never disagree.
//
// T09 session reference and quote: the composer offers local sessions on
// `@`; a selection inside a message offers Quote, which inserts a Markdown
// blockquote and renders it as a quoted block in the transcript.
(function () {
  "use strict";

  var DEFAULT_VISIBLE_PREFIX = 8;

  // Use the UI catalog when it is loaded; the English literal is the fallback
  // so this module also runs standalone in its tests.
  function tr(key, fb) {
    try {
      if (typeof t === "function") {
        var v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) {}
    return fb;
  }

  var FORMATS = [
    { kind: "openai", prefix: "sk-", min_len: 12 },
    { kind: "openai_live", prefix: "sk_live_", min_len: 24 },
    { kind: "openai_test", prefix: "sk_test_", min_len: 24 },
    { kind: "stripe_live", prefix: "rk_live_", min_len: 24 },
    { kind: "google", prefix: "AIza", min_len: 30 },
    { kind: "github", prefix: "ghp_", min_len: 30 },
    { kind: "github_oauth", prefix: "gho_", min_len: 30 },
    { kind: "github_user", prefix: "ghu_", min_len: 30 },
    { kind: "github_server", prefix: "ghs_", min_len: 30 },
    { kind: "github_refresh", prefix: "ghr_", min_len: 30 },
    { kind: "github_pat", prefix: "github_pat_", min_len: 40 },
    { kind: "gitlab", prefix: "glpat-", min_len: 20 },
    { kind: "npm", prefix: "npm_", min_len: 20 },
    { kind: "huggingface", prefix: "hf_", min_len: 20 },
    { kind: "aws_access", prefix: "AKIA", min_len: 16 },
    { kind: "aws_temp", prefix: "ASIA", min_len: 16 },
    { kind: "alibaba", prefix: "LTAI", min_len: 20 },
    { kind: "alicloud", prefix: "AKID", min_len: 20 },
    { kind: "slack", prefix: "xoxb-", min_len: 20 },
    { kind: "slack_app", prefix: "xapp-", min_len: 40 },
    { kind: "shopify", prefix: "shpat_", min_len: 20 },
    { kind: "figma", prefix: "figd_", min_len: 20 },
    { kind: "sendgrid", prefix: "SG.", min_len: 24 },
    { kind: "digitalocean", prefix: "dop_v1_", min_len: 30 },
    { kind: "jwt", prefix: "eyJ", min_len: 24 }
  ];

  function isSecretChar(c) {
    return /[A-Za-z0-9\-_./+=~:]/.test(c);
  }

  function atWordBoundary(text, start) {
    if (start <= 0) return true;
    var prev = text.charAt(start - 1);
    return !/[A-Za-z0-9_]/.test(prev);
  }

  function secretRun(text, start) {
    var end = start;
    for (var i = start; i < text.length; i++) {
      if (!isSecretChar(text.charAt(i))) break;
      end = i + 1;
    }
    while (end > start) {
      var last = text.charAt(end - 1);
      if (last === "." || last === "-" || last === "_" || last === ":" || last === "+" || last === "=") end--;
      else break;
    }
    return end;
  }

  function pushSpan(spans, start, end, kind) {
    if (end <= start) return;
    var last = spans.length ? spans[spans.length - 1] : null;
    if (last && start < last.end) {
      if (end > last.end) last.end = end;
      return;
    }
    spans.push({ start: start, end: end, kind: kind });
  }

  function scanUrlPassword(text, spans) {
    var cursor = 0;
    while (true) {
      var rel = text.indexOf("://", cursor);
      if (rel < 0) break;
      var schemeEnd = rel + 3;
      var rest = text.slice(schemeEnd);
      var stop = rest.search(/[\/?\s#]/);
      var authorityEnd = stop < 0 ? text.length : schemeEnd + stop;
      var authority = text.slice(schemeEnd, authorityEnd);
      var at = authority.lastIndexOf("@");
      if (at >= 0) {
        var userinfo = authority.slice(0, at);
        var colon = userinfo.indexOf(":");
        if (colon >= 0) pushSpan(spans, schemeEnd + colon + 1, schemeEnd + at, "url_password");
      }
      cursor = Math.max(authorityEnd, schemeEnd);
      if (cursor >= text.length) break;
    }
  }

  function scanBearer(text, spans) {
    var cursor = 0;
    while (true) {
      var rel = text.indexOf("Bearer ", cursor);
      if (rel < 0) break;
      var start = rel + 7;
      var end = secretRun(text, start);
      if (end - start >= 16) pushSpan(spans, start, end, "bearer");
      cursor = start;
    }
  }

  function scanPrefixed(text, spans) {
    for (var f = 0; f < FORMATS.length; f++) {
      var format = FORMATS[f];
      var cursor = 0;
      while (true) {
        var rel = text.indexOf(format.prefix, cursor);
        if (rel < 0) break;
        if (!atWordBoundary(text, rel)) {
          cursor = rel + format.prefix.length;
          continue;
        }
        var end = secretRun(text, rel);
        if (end - rel >= format.min_len) {
          pushSpan(spans, rel, end, format.kind);
          cursor = end;
        } else {
          cursor = rel + format.prefix.length;
        }
      }
    }
  }

  // Every credential in a text, as character spans.
  function scanSecrets(text) {
    text = String(text === undefined || text === null ? "" : text);
    var spans = [];
    scanUrlPassword(text, spans);
    scanBearer(text, spans);
    scanPrefixed(text, spans);
    spans.sort(function (a, b) { return a.start - b.start; });
    var merged = [];
    spans.forEach(function (span) {
      var last = merged.length ? merged[merged.length - 1] : null;
      if (last && span.start < last.end) {
        if (span.end > last.end) last.end = span.end;
      } else {
        merged.push({ start: span.start, end: span.end, kind: span.kind });
      }
    });
    return merged;
  }

  function keepCount(len, visible) {
    var v = visible === undefined ? DEFAULT_VISIBLE_PREFIX : visible;
    return Math.min(v, Math.max(0, len - 1), Math.floor(len / 2));
  }

  // The display copy of a text: same length, secrets covered.
  function maskText(text, visible) {
    text = String(text === undefined || text === null ? "" : text);
    var spans = scanSecrets(text);
    if (!spans.length) return text;
    var out = "";
    var last = 0;
    spans.forEach(function (span) {
      if (span.start < last) return;
      out += text.slice(last, span.start);
      var secret = text.slice(span.start, span.end);
      var keep = keepCount(secret.length, visible);
      out += secret.slice(0, keep) + new Array(secret.length - keep + 1).join("*");
      last = span.end;
    });
    return out + text.slice(last);
  }

  function containsSecret(text) {
    return scanSecrets(text).length > 0;
  }

  function appendMaskedText(parent, text, doc) {
    var spans = scanSecrets(text);
    if (!spans.length) {
      parent.appendChild(doc.createTextNode(text));
      return;
    }
    var last = 0;
    spans.forEach(function (span) {
      if (span.start > last) parent.appendChild(doc.createTextNode(text.slice(last, span.start)));
      var secret = text.slice(span.start, span.end);
      var keep = keepCount(secret.length);
      var masked = secret.slice(0, keep) + new Array(secret.length - keep + 1).join("*");
      var el = doc.createElement("span");
      el.className = "secret-masked";
      el.setAttribute("data-kind", span.kind);
      el.setAttribute("title", tr("secret.hiddenTitle", "Credential hidden - click to reveal"));
      el.textContent = masked;
      el._secretRaw = secret;
      el._secretMasked = masked;
      parent.appendChild(el);
      last = span.end;
    });
    if (last < text.length) parent.appendChild(doc.createTextNode(text.slice(last)));
  }

  function toggleSecretSpans(root, reveal) {
    var spans = root.querySelectorAll(".secret-masked");
    for (var i = 0; i < spans.length; i++) {
      var el = spans[i];
      if (reveal) {
        el.textContent = el._secretRaw || el.textContent;
        el.classList.add("secret-revealed");
      } else {
        el.textContent = el._secretMasked || el.textContent;
        el.classList.remove("secret-revealed");
      }
    }
  }

  // Fill a container with the display copy of a user message. Markdown quote
  // lines (starting with "> ") render as quoted blocks; credentials render
  // covered and reveal on click. `root._rawText` keeps the original exactly.
  function fillUserText(root, text) {
    text = String(text === undefined || text === null ? "" : text);
    var doc = root.ownerDocument || (typeof document !== "undefined" ? document : null);
    root._rawText = text;
    root._revealed = false;
    while (root.firstChild) root.removeChild(root.firstChild);
    var lines = text.split("\n");
    var i = 0;
    var quote = null;
    while (i < lines.length) {
      if (lines[i].indexOf("> ") === 0 || lines[i] === ">") {
        if (!quote) {
          quote = doc.createElement("blockquote");
          quote.className = "quoted-block";
          root.appendChild(quote);
        }
        var body = lines[i] === ">" ? "" : lines[i].slice(2);
        if (quote.children.length) quote.appendChild(doc.createTextNode("\n"));
        appendMaskedText(quote, body, doc);
      } else {
        quote = null;
        if (root.children.length) root.appendChild(doc.createTextNode("\n"));
        appendMaskedText(root, lines[i], doc);
      }
      i++;
    }
    if (containsSecret(text)) {
      var btn = doc.createElement("button");
      btn.type = "button";
      btn.className = "secret-reveal-btn";
      btn.textContent = tr("secret.reveal", "Reveal");
      btn.setAttribute("aria-label", tr("secret.revealMessage", "Reveal credentials in this message"));
      btn.addEventListener("click", function (ev) {
        if (ev && ev.stopPropagation) ev.stopPropagation();
        root._revealed = !root._revealed;
        toggleSecretSpans(root, root._revealed);
        btn.textContent = root._revealed ? tr("secret.hide", "Hide") : tr("secret.reveal", "Reveal");
      });
      root.appendChild(btn);
    }
    root.addEventListener("click", function (ev) {
      var t = ev.target;
      if (t && t.classList && t.classList.contains("secret-masked")) {
        root._revealed = !root._revealed;
        toggleSecretSpans(root, root._revealed);
      }
    });
  }

  function apiUrl(path) {
    if (typeof window !== "undefined" && typeof window.apiUrl === "function") return window.apiUrl(path);
    if (typeof apiUrl === "function") return apiUrl(path);
    return path;
  }

  // T09: sessions for the `@` menu. Bounded, local only.
  function fetchSessions(query) {
    var url = apiUrl("/api/sessions");
    return fetch(url, { credentials: "same-origin" })
      .then(function (r) { return r.json().catch(function () { return {}; }); })
      .then(function (j) {
        var rows = Array.isArray(j) ? j : (j.sessions || j.rows || []);
        var q = String(query || "").toLowerCase();
        return rows.filter(function (row) {
          if (!row || !row.id) return false;
          if (!q) return true;
          return String(row.id).toLowerCase().indexOf(q) >= 0 ||
            String(row.title || "").toLowerCase().indexOf(q) >= 0;
        }).slice(0, 12);
      })
      .catch(function () { return []; });
  }

  // Plain masked line (tool URL, MCP meta): covered spans plus a Reveal
  // control when the text actually carries a credential.
  function fillMaskedText(root, text) {
    text = String(text === undefined || text === null ? "" : text);
    var doc = root.ownerDocument || (typeof document !== "undefined" ? document : null);
    root._rawText = text;
    while (root.firstChild) root.removeChild(root.firstChild);
    if (!containsSecret(text)) {
      root.textContent = text;
      return;
    }
    appendMaskedText(root, text, doc);
    var btn = doc.createElement("button");
    btn.type = "button";
    btn.className = "secret-reveal-btn";
    btn.textContent = tr("secret.reveal", "Reveal");
    btn.setAttribute("aria-label", tr("secret.revealCredential", "Reveal the credential"));
    btn.addEventListener("click", function (ev) {
      if (ev && ev.stopPropagation) ev.stopPropagation();
      var on = !root._revealed;
      root._revealed = on;
      toggleSecretSpans(root, on);
      btn.textContent = on ? tr("secret.hide", "Hide") : tr("secret.reveal", "Reveal");
    });
    root.appendChild(btn);
  }

  window.appendUserCopyButton = function (msg, bubble) {
    var doc = msg.ownerDocument || document;
    var btn = doc.createElement("button");
    btn.type = "button";
    btn.className = "msg-copy-btn";
    btn.textContent = tr("msg.copy", "Copy");
    btn.setAttribute("aria-label", tr("msg.copyOriginal", "Copy the original message text"));
    btn.addEventListener("click", function (ev) {
      if (ev && ev.stopPropagation) ev.stopPropagation();
      var raw = bubble._rawText !== undefined ? bubble._rawText : bubble.textContent;
      var done = function () { btn.textContent = tr("msg.copied", "Copied"); setTimeout(function () { btn.textContent = tr("msg.copy", "Copy"); }, 1200); };
      try {
        if (typeof window.copyText === "function") { window.copyText(raw); done(); }
        else if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(raw).then(done, function () {});
        else {
          var ta = doc.createElement("textarea");
          ta.value = raw;
          doc.body.appendChild(ta);
          ta.select();
          doc.execCommand("copy");
          doc.body.removeChild(ta);
          done();
        }
      } catch (e) { /* a blocked clipboard leaves the label alone */ }
    });
    msg.appendChild(btn);
  };

  window.CloseLocalUx = {
    DEFAULT_VISIBLE_PREFIX: DEFAULT_VISIBLE_PREFIX,
    fillMaskedText: fillMaskedText,
    FORMATS: FORMATS,
    scanSecrets: scanSecrets,
    maskText: maskText,
    containsSecret: containsSecret,
    fillUserText: fillUserText,
    appendMaskedText: appendMaskedText,
    toggleSecretSpans: toggleSecretSpans,
    fetchSessions: fetchSessions
  };
})();
