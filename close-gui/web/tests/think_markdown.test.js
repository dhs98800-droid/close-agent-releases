// v4.2.3 (req 5) — reasoning / thinking / reflection blocks render markdown.
//
// Run with: node --test close-gui/web/tests/*.test.js
//
// The shipped app-core/app-chat/app-tools/app-sessions slices are loaded in a
// vm sandbox with the real DOM shim (tests/dom.js), the vendored marked parser
// and a small DOMParser shim so sanitizeHtml() runs its real code path. The
// tests pin:
//   (a) streaming reflection renders markdown elements, not raw ** markers;
//   (b) collapse keeps the one-line label + dataset.full, re-expand re-renders;
//   (c) history replay reasoning expands into markdown (normal + degraded row);
//   (d) model-authored HTML is sanitized (<script> removed, onerror/href gone);
//   (e) the expanded block CSS no longer forces pre-wrap over markdown blocks.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

// ---------------------------------------------------------------------------
// Minimal DOMParser used by sanitizeHtml()/mergeShortParagraphs(). It is a real
// parser + TreeWalker + serializer, so removal of <script> and attributes is
// observable in the returned HTML (no vacuous assertion).
// ---------------------------------------------------------------------------
function makeDOMParser() {
  const VOID = { br: 1, img: 1, input: 1, hr: 1, meta: 1, link: 1, source: 1, area: 1, base: 1, col: 1, embed: 1, param: 1, track: 1, wbr: 1 };
  function decodeEntities(s) {
    return String(s)
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, '"')
      .replace(/&#39;/g, "'")
      .replace(/&amp;/g, "&");
  }
  function escText(s) {
    return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }
  function escAttr(s) {
    return String(s).replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }
  function ClassList(el) { this.el = el; }
  ClassList.prototype._list = function () { return String(this.el.getAttribute("class") || "").split(/\s+/).filter(Boolean); };
  ClassList.prototype._write = function (l) { this.el.setAttribute("class", l.join(" ")); };
  ClassList.prototype.contains = function (c) { return this._list().indexOf(c) !== -1; };
  ClassList.prototype.add = function (c) { const l = this._list(); if (l.indexOf(c) === -1) l.push(c); this._write(l); };
  ClassList.prototype.remove = function (c) { this._write(this._list().filter(function (x) { return x !== c; })); };

  function Node(tag, text) {
    this.nodeType = tag ? 1 : 3;
    this.tagName = tag ? String(tag).toUpperCase() : undefined;
    this.nodeName = tag ? this.tagName : "#text";
    this.nodeValue = text == null ? "" : String(text);
    this._attrs = [];
    this.childNodes = [];
    this.parentNode = null;
    this.parentElement = null;
    if (tag) this.classList = new ClassList(this);
  }
  Object.defineProperty(Node.prototype, "children", {
    get: function () { return this.childNodes.filter(function (n) { return n.nodeType === 1; }); },
  });
  Object.defineProperty(Node.prototype, "textContent", {
    get: function () {
      if (this.nodeType === 3) return this.nodeValue;
      return this.childNodes.map(function (c) { return c.textContent; }).join("");
    },
    set: function (v) {
      if (this.nodeType === 3) { this.nodeValue = String(v == null ? "" : v); return; }
      this.childNodes.forEach(function (c) { c.parentNode = null; c.parentElement = null; });
      this.childNodes = [];
      const s = String(v == null ? "" : v);
      if (s) this.appendChild(new Node(null, s));
    },
  });
  Object.defineProperty(Node.prototype, "attributes", {
    get: function () {
      return this._attrs.map(function (a) { return { name: a.name, localName: a.name.toLowerCase(), value: a.value }; });
    },
  });
  Node.prototype.getAttribute = function (name) {
    const want = String(name).toLowerCase();
    for (let i = 0; i < this._attrs.length; i += 1) {
      if (this._attrs[i].name.toLowerCase() === want) return this._attrs[i].value;
    }
    return null;
  };
  Node.prototype.setAttribute = function (name, value) {
    const want = String(name).toLowerCase();
    const v = String(value == null ? "" : value);
    for (let i = 0; i < this._attrs.length; i += 1) {
      if (this._attrs[i].name.toLowerCase() === want) { this._attrs[i].value = v; return; }
    }
    this._attrs.push({ name: String(name), value: v });
  };
  Node.prototype.removeAttribute = function (name) {
    const want = String(name).toLowerCase();
    this._attrs = this._attrs.filter(function (a) { return a.name.toLowerCase() !== want; });
  };
  Node.prototype.hasAttribute = function (name) { return this.getAttribute(name) !== null; };
  Node.prototype.appendChild = function (child) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    child.parentElement = this.nodeType === 1 ? this : null;
    this.childNodes.push(child);
    return child;
  };
  Node.prototype.insertBefore = function (child, ref) {
    if (child.parentNode) child.parentNode.removeChild(child);
    child.parentNode = this;
    child.parentElement = this.nodeType === 1 ? this : null;
    const i = ref ? this.childNodes.indexOf(ref) : -1;
    if (i === -1) this.childNodes.push(child);
    else this.childNodes.splice(i, 0, child);
    return child;
  };
  Node.prototype.removeChild = function (child) {
    const i = this.childNodes.indexOf(child);
    if (i !== -1) this.childNodes.splice(i, 1);
    if (child) { child.parentNode = null; child.parentElement = null; }
    return child;
  };
  Node.prototype.remove = function () { if (this.parentNode) this.parentNode.removeChild(this); };
  function matchSimple(node, sel) {
    if (!node || node.nodeType !== 1) return false;
    sel = String(sel || "").trim();
    if (!sel) return false;
    const attr = sel.match(/\[([^\]=]+)(?:=["']?([^\]"']*)["']?)?\]/);
    if (attr) {
      if (attr[2] === undefined) { if (!node.hasAttribute(attr[1])) return false; }
      else if (node.getAttribute(attr[1]) !== attr[2]) return false;
      sel = sel.replace(attr[0], "");
    }
    sel = sel.trim();
    if (!sel) return true;
    const parts = sel.match(/^([a-zA-Z][-a-zA-Z0-9]*)?((?:\.[A-Za-z0-9_-]+)*)$/);
    if (!parts) return false;
    if (parts[1] && node.tagName !== parts[1].toUpperCase()) return false;
    if (parts[2]) {
      const cls = parts[2].split(".").filter(Boolean);
      for (let i = 0; i < cls.length; i += 1) if (!node.classList.contains(cls[i])) return false;
    }
    return true;
  }
  Node.prototype.querySelectorAll = function (sel) {
    const sels = String(sel || "").split(",").map(function (s) { return s.trim(); }).filter(Boolean);
    const out = [];
    (function walk(n) {
      for (let i = 0; i < n.childNodes.length; i += 1) {
        const c = n.childNodes[i];
        if (c.nodeType === 1) {
          if (sels.some(function (s) { return matchSimple(c, s); })) out.push(c);
          walk(c);
        }
      }
    })(this);
    return out;
  };
  Node.prototype.querySelector = function (sel) {
    const all = this.querySelectorAll(sel);
    return all.length ? all[0] : null;
  };
  Node.prototype.closest = function (sel) {
    let n = this;
    while (n && n.nodeType === 1) {
      if (String(sel).split(",").some(function (s) { return matchSimple(n, s.trim()); })) return n;
      n = n.parentElement;
    }
    return null;
  };
  Object.defineProperty(Node.prototype, "innerHTML", {
    get: function () { return this.childNodes.map(serialize).join(""); },
    set: function (v) {
      this.childNodes.forEach(function (c) { c.parentNode = null; c.parentElement = null; });
      this.childNodes = [];
      parseInto(this, String(v == null ? "" : v));
    },
  });
  function serialize(node) {
    if (node.nodeType === 3) return escText(node.nodeValue);
    const tag = node.tagName.toLowerCase();
    const attrs = node._attrs.map(function (a) { return " " + a.name + '="' + escAttr(a.value) + '"'; }).join("");
    if (VOID[tag]) return "<" + tag + attrs + ">";
    return "<" + tag + attrs + ">" + node.childNodes.map(serialize).join("") + "</" + tag + ">";
  }
  function parseAttrs(el, raw) {
    const re = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?/g;
    let m;
    while ((m = re.exec(raw)) !== null) {
      const name = m[1];
      if (!name || name === "/") continue;
      const value = m[2] !== undefined ? m[2] : m[3] !== undefined ? m[3] : m[4] !== undefined ? m[4] : "";
      el.setAttribute(name, decodeEntities(value));
    }
  }
  function parseInto(parent, html) {
    const stack = [parent];
    let i = 0;
    let text = "";
    function flushText() {
      if (!text) return;
      stack[stack.length - 1].appendChild(new Node(null, decodeEntities(text)));
      text = "";
    }
    while (i < html.length) {
      if (html.charAt(i) === "<") {
        if (html.slice(i, i + 4) === "<!--") {
          const end = html.indexOf("-->", i);
          i = end === -1 ? html.length : end + 3;
          continue;
        }
        const close = html.indexOf(">", i);
        if (close === -1) { text += html.slice(i); break; }
        let tagText = html.slice(i + 1, close);
        if (tagText.charAt(0) === "!") { i = close + 1; continue; }
        if (tagText.charAt(0) === "/") {
          flushText();
          const closing = tagText.slice(1).trim().toUpperCase();
          for (let s = stack.length - 1; s > 0; s -= 1) {
            if (stack[s].tagName === closing) { stack.length = s; break; }
          }
          i = close + 1;
          continue;
        }
        const selfClosing = tagText.charAt(tagText.length - 1) === "/";
        if (selfClosing) tagText = tagText.slice(0, -1);
        const nameEnd = tagText.search(/\s/);
        const tagName = (nameEnd === -1 ? tagText : tagText.slice(0, nameEnd)).trim();
        const attrText = nameEnd === -1 ? "" : tagText.slice(nameEnd);
        flushText();
        const el = new Node(tagName);
        parseAttrs(el, attrText);
        stack[stack.length - 1].appendChild(el);
        if (!selfClosing && !VOID[tagName.toLowerCase()]) stack.push(el);
        i = close + 1;
        continue;
      }
      text += html.charAt(i);
      i += 1;
    }
    flushText();
  }
  function Parser() {}
  Parser.prototype.parseFromString = function (html) {
    const body = new Node("body");
    parseInto(body, String(html == null ? "" : html));
    return {
      body: body,
      createElement: function (tag) { return new Node(tag); },
      createTextNode: function (text) { return new Node(null, text); },
      createTreeWalker: function (root, show) {
        const nodes = [];
        (function walk(n) {
          for (let i = 0; i < n.childNodes.length; i += 1) {
            const c = n.childNodes[i];
            if (c.nodeType === 1 && (show & 1)) nodes.push(c);
            if (c.nodeType === 3 && (show & 4)) nodes.push(c);
            if (c.nodeType === 1) walk(c);
          }
        })(root);
        let idx = -1;
        return {
          get currentNode() { return idx >= 0 && idx < nodes.length ? nodes[idx] : root; },
          nextNode: function () { idx += 1; return idx < nodes.length ? nodes[idx] : null; },
        };
      },
    };
  };
  return Parser;
}

// ---------------------------------------------------------------------------
// Sandbox: loads the four shipped slices unmodified, with the real DOM shim,
// real i18n strings and real marked. Timers are captured so tests flush ticks
// deterministically and no real handle keeps node alive.
// ---------------------------------------------------------------------------
function makeHarness() {
  const doc = DOM.createDocument();
  // The DOM shim has no layout/style object; app code reads el.style.height /
  // scrollBehavior while collapsing and scrolling, so give created elements a
  // plain style bag (and numeric scroll metrics where the follower reads them).
  const origCreate = doc.createElement;
  doc.createElement = function (tag) {
    const el = origCreate(tag);
    el.style = {};
    return el;
  };
  const ids = {};
  doc.getElementById = function (id) {
    if (id === "dialogue" || id === "message-list") {
      if (!ids[id]) ids[id] = doc.createElement("div");
      return ids[id];
    }
    return null;
  };
  doc.querySelectorAll = function () { return []; };
  doc.body = doc.createElement("body");
  doc.documentElement = doc.createElement("html");
  doc.title = "";

  const timers = [];
  let nextTimer = 1;
  const sandbox = {
    console: { log: function () {}, warn: function () {}, error: function () {} },
    document: doc,
    navigator: { language: "en", languages: ["en"], userAgent: "node" },
    localStorage: { getItem: function () { return null; }, setItem: function () {} },
    location: { pathname: "/", search: "", href: "http://localhost/" },
    setTimeout: function (fn, ms) { const id = nextTimer++; timers.push({ id: id, fn: fn, ms: ms }); return id; },
    clearTimeout: function (id) {
      const i = timers.findIndex(function (t) { return t.id === id; });
      if (i >= 0) timers.splice(i, 1);
    },
    setInterval: function () { return 0; },
    clearInterval: function () {},
    requestAnimationFrame: function () { return 0; },
    cancelAnimationFrame: function () {},
    fetch: function () { return Promise.reject(new Error("fetch stub")); },
    alert: function () {},
    DOMParser: makeDOMParser(),
    NodeFilter: { SHOW_ELEMENT: 1, SHOW_TEXT: 4 },
    __reduce: false,
    __timers: timers,
    __pwned: undefined,
  };
  sandbox.__runTimers = function () {
    let n = 0;
    while (timers.length) {
      const t = timers.shift();
      t.fn();
      n += 1;
      if (n > 200) throw new Error("timer runaway");
    }
    return n;
  };
  const win = {
    document: doc,
    navigator: sandbox.navigator,
    localStorage: sandbox.localStorage,
    location: sandbox.location,
    addEventListener: function () {},
    removeEventListener: function () {},
    matchMedia: function () { return { matches: !!sandbox.__reduce }; },
    requestAnimationFrame: sandbox.requestAnimationFrame,
    cancelAnimationFrame: sandbox.cancelAnimationFrame,
    setTimeout: sandbox.setTimeout,
    clearTimeout: sandbox.clearTimeout,
  };
  win.window = win;
  sandbox.window = win;
  vm.createContext(sandbox);
  function load(file) {
    vm.runInContext(fs.readFileSync(path.join(WEB, file), "utf8"), sandbox, { filename: file });
  }
  sandbox.UI_STRINGS = { en: JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings };
  load("marked.min.js");
  load("app-core.js");
  load("approval_float.js");
  load("app-chat.js");
  load("app-tools.js");
  load("activity.js");
  load("app-sessions.js");
  // Discard any init timers; tests only care about timers armed by the turn.
  timers.length = 0;
  return {
    sandbox: sandbox,
    document: doc,
    messageList: ids["message-list"],
    reduce: function (on) { sandbox.__reduce = !!on; },
    runTimers: function () { return sandbox.__runTimers(); },
  };
}

test("(a) streaming reflection renders markdown elements while expanded", () => {
  const h = makeHarness();
  h.sandbox.handleReflection({ text: "**bold** reasoning and `code`\n\n- item one\n- item two" });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  assert.ok(think, "the thinking block must exist");
  assert.ok(think.classList.contains("expanded"), "a streaming thought block starts expanded");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body, "expanded reasoning must carry a markdown body");
  assert.ok(body.querySelector("strong"), "**bold** must become a <strong> element");
  assert.strictEqual(body.querySelector("strong").textContent, "bold");
  assert.ok(body.querySelector("code"), "inline backticks must become <code>");
  assert.strictEqual(body.querySelectorAll("li").length, 2, "list items must render as <li>");
  assert.ok(think.textContent.indexOf("**") === -1, "raw ** markers must not be shown: " + think.textContent);
  assert.strictEqual(think._fullText, "**bold** reasoning and `code`\n\n- item one\n- item two");
});

test("(b) collapse keeps the one-line label and re-expand renders markdown again", () => {
  const h = makeHarness();
  const raw = "**thought** with a list\n\n- alpha\n- beta";
  h.sandbox.handleReflection({ text: raw });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  assert.ok(think.querySelector(".ref-think-body strong"), "streaming render worked");

  // A user click folds it into the one-line label.
  think.click();
  assert.ok(think.classList.contains("collapsed"), "click collapses the block");
  assert.strictEqual(think.dataset.collapsed, "1");
  assert.strictEqual(think.dataset.full, raw, "the full reasoning text must be retained in dataset.full");
  assert.ok(!think.querySelector(".ref-think-body"), "the collapsed label is plain text, no markdown body remains");
  assert.ok(think.textContent.indexOf("**") === -1, "collapsed row shows the label, not raw markdown");
  assert.ok(think.textContent.indexOf("thought") === 0 || think.textContent.length > 0, "collapsed row has a visible label");

  // Re-expanding renders the saved text through markdown again.
  think.click();
  assert.ok(think.classList.contains("expanded"), "second click expands");
  assert.strictEqual(think.dataset.collapsed, "0");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body, "re-expanded block has the markdown body");
  assert.ok(body.querySelector("strong"), "bold renders again after re-expand");
  assert.strictEqual(body.querySelectorAll("li").length, 2, "list renders again after re-expand");
  assert.strictEqual(think.dataset.full, raw, "dataset.full survives collapse/expand");
  assert.ok(think.textContent.indexOf("**") === -1, "re-expanded block does not show raw ** markers");

  // Auto-collapse (turn moves on) uses the same label + dataset.full path.
  h.reduce(true);
  h.sandbox.collapseThinkingLine();
  assert.ok(think.classList.contains("collapsed"), "collapseThinkingLine collapses the block");
  assert.strictEqual(think.dataset.full, raw, "auto-collapse also stores dataset.full");
  assert.ok(think.dataset.label && think.dataset.label.length > 0, "auto-collapse stores the thought label");
  assert.ok(!think.querySelector(".ref-think-body"), "auto-collapse swaps to the one-line label");
  think.click();
  assert.ok(think.querySelector(".ref-think-body strong"), "expanding after auto-collapse renders markdown");
});

test("(c) history replay reasoning expands into rendered markdown", () => {
  const h = makeHarness();
  const reasoning = "**replayed** thought\n\n- one\n- two";
  const host = h.document.createElement("div");
  h.sandbox.renderOneHistoryEntry({ role: "assistant", content: "answer", reasoning: reasoning }, host);
  const th = host.querySelector(".ref-think");
  assert.ok(th, "history replay must render the reasoning block");
  assert.ok(th.classList.contains("collapsed"), "replayed reasoning starts collapsed");
  assert.strictEqual(th.dataset.full, reasoning, "replayed reasoning is stored in dataset.full");
  th.click();
  assert.ok(th.classList.contains("expanded"), "click expands the replayed reasoning");
  const body = th.querySelector(".ref-think-body");
  assert.ok(body, "expanded replayed reasoning has a markdown body");
  assert.ok(body.querySelector("strong"), "replayed **bold** renders as <strong>");
  assert.strictEqual(body.querySelectorAll("li").length, 2, "replayed list renders as <li>");
  assert.ok(th.textContent.indexOf("**") === -1, "replayed reasoning shows no raw ** markers");

  // The degraded fallback row must behave the same.
  const host2 = h.document.createElement("div");
  h.sandbox.appendDegradedEntry(host2, { role: "assistant", content: "answer", reasoning: "**fallback** reason" });
  const th2 = host2.querySelector(".ref-think");
  assert.ok(th2, "degraded row renders its reasoning block");
  th2.click();
  const body2 = th2.querySelector(".ref-think-body");
  assert.ok(body2 && body2.querySelector("strong"), "degraded row reasoning renders markdown on expand");
  assert.strictEqual(body2.querySelector("strong").textContent, "fallback");
});

test("(d) reasoning markdown is sanitized: no script, no onerror, no javascript: href", () => {
  const h = makeHarness();
  const evil = "**bold** <script>window.__pwned = 1;</script> <img src=x onerror=\"window.__pwned = 2\"> [click](javascript:alert(1))";
  h.sandbox.handleReflection({ text: evil });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body, "the reasoning body was rendered");
  assert.ok(body.querySelector("strong"), "legitimate markdown still renders");
  assert.ok(!body.querySelector("script"), "<script> must be stripped by sanitizeHtml");
  assert.ok(!body.querySelector("iframe"), "no dangerous tags may survive");
  const all = body.descendants();
  all.forEach(function (el) {
    assert.strictEqual(el.getAttribute("onerror"), null, "onerror attributes must be stripped: " + el.tagName);
    const href = el.getAttribute("href");
    if (href != null) assert.ok(!/^javascript:/i.test(String(href).trim()), "javascript: href must be stripped");
  });
  assert.strictEqual(h.sandbox.__pwned, undefined, "no script may have executed");
  assert.ok(think.textContent.indexOf("**") === -1, "raw markdown markers stay rendered");
});

test("(e) expanded thought block allows normal markdown layout", () => {
  const css = fs.readFileSync(path.join(WEB, "style.css"), "utf8");
  const m = css.match(/\.ref-think\.expanded\s*\{[^}]*\}/);
  assert.ok(m, ".ref-think.expanded rule must exist");
  assert.ok(!/white-space:\s*pre-wrap/.test(m[0]), "expanded block must not force pre-wrap over markdown blocks");
  assert.ok(/\.ref-think-body\s*\{[^}]*white-space:\s*normal/.test(css), "the inner body must normalize whitespace");
  assert.ok(/\.ref-think\.collapsed\s*\{[^}]*white-space:\s*nowrap/.test(css), "collapsed row stays a single nowrap line");
});

// v5.0 — streaming reflection keeps the progressive reveal: newly arrived
// blocks carry .stream-fade.ref-fade, unchanged blocks are reused as-is, the
// final flush is static, and prefers-reduced-motion disables the animation.
test("(f) streaming reflection fades only newly arrived blocks", () => {
  const h = makeHarness();
  h.sandbox.handleReflection({ text: "**bold** one" });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body, "the reasoning body must exist after the first tick");
  const firstP = body.children[0];
  assert.ok(firstP, "first block rendered");
  assert.ok(firstP.classList.contains("stream-fade"), "a new block starts with stream-fade");
  assert.ok(firstP.classList.contains("ref-fade"), "reasoning fades to the muted .ref-fade keyframe");

  h.sandbox.handleReflection({ text: "\n\n- item one\n- item two" });
  h.runTimers();
  const body2 = think.querySelector(".ref-think-body");
  assert.strictEqual(body2.children[0], firstP, "the unchanged prefix block is reused, not re-created");
  const list = body2.querySelector("ul");
  assert.ok(list, "the newly arrived list renders as a block");
  assert.ok(list.classList.contains("stream-fade") && list.classList.contains("ref-fade"), "only the new tail block fades in");
  assert.strictEqual(body2.querySelectorAll("li").length, 2, "the new list carries both items");
  assert.strictEqual(body2.children[0].classList.contains("stream-fade"), true, "earlier faded block keeps its class without reflow");
  assert.ok(body2.querySelector("strong"), "markdown still renders during streaming");
});

test("(g) streaming reflection respects prefers-reduced-motion", () => {
  const h = makeHarness();
  h.reduce(true);
  h.sandbox.handleReflection({ text: "**plain** reasoning\n\n- one" });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body && body.querySelector("strong"), "content still renders under reduced motion");
  assert.strictEqual(body.querySelectorAll(".stream-fade").length, 0, "no fade class may be applied under reduced motion");
});

test("(h) final flush renders static markdown without re-running the fade", () => {
  const h = makeHarness();
  h.sandbox.handleReflection({ text: "**bold** reasoning\n\n- alpha" });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  assert.ok(think.querySelector(".ref-think-body .stream-fade"), "streaming applied the fade");
  h.sandbox.streamTyperFlush(think, true);
  assert.strictEqual(think._typer.done, true, "flush marks the typesetter done");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body && body.querySelector("strong"), "the final markdown document is complete");
  assert.strictEqual(body.querySelectorAll(".stream-fade").length, 0, "the final render must not animate again");
});

test("(i) style.css keeps the reflect fade keyframes and reduced-motion guard", () => {
  const css = fs.readFileSync(path.join(WEB, "style.css"), "utf8");
  assert.ok(/\.stream-fade\.ref-fade\s*\{[^}]*animation-name:\s*stream-fade-in-reflect/.test(css), "reasoning batches use the reflect animation");
  assert.ok(/@keyframes\s+stream-fade-in-reflect\s*\{[^}]*from\s*\{\s*opacity:\s*0;\s*\}[^}]*to\s*\{\s*opacity:\s*\.7;\s*\}/.test(css), "the reflect keyframes fade 0 -> .7");
  assert.ok(/@media\s*\(prefers-reduced-motion:\s*reduce\)\s*\{[\s\S]*?\.stream-fade,\s*\.stream-fade\.ref-fade\s*\{\s*animation:\s*none;\s*\}/.test(css), "reduced motion disables the stream fade");
});
