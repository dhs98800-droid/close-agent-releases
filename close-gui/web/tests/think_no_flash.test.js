// v5.2.0 — streaming reasoning must never flash or rebuild mounted blocks.
// Pushes 50 consecutive mock reasoning deltas through handleReflection and
// asserts existing nodes stay mounted with no fade-class re-application, no
// removeChild churn on stable blocks, and no height transition styles.
// Uses dom.js plus a real HTML parser + TreeWalker DOMParser so sanitizeHtml
// and markdown rendering execute their real DOM paths.

const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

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


function makeThinkHarness() {
  const doc = DOM.createDocument();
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
    console: { log: function () {}, warn: function () {}, error: function () {}, debug: function () {} },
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
  };
  sandbox.__runTimers = function () {
    let n = 0;
    while (timers.length) {
      const t = timers.shift();
      t.fn();
      n += 1;
      if (n > 400) throw new Error("timer runaway");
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
  timers.length = 0;
  return { sandbox: sandbox, document: doc, messageList: ids["message-list"], runTimers: function () { return sandbox.__runTimers(); } };
}

function elementChildren(node) {
  return Array.prototype.filter.call(node.children || [], function (c) {
    return String(c.tagName || "").toLowerCase() !== "#text" && c.nodeType !== 3;
  });
}

test("50 reasoning deltas never rebuild or re-fade already rendered thought blocks", () => {
  const h = makeThinkHarness();
  const parts = [];
  for (let i = 0; i < 50; i += 1) {
    parts.push("step " + i + " detail with plain words and numbers " + (i * 37) + ".");
  }

  h.sandbox.handleReflection({ text: parts[0] });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  assert.ok(think, "thinking block created");
  const body = think.querySelector(".ref-think-body");
  assert.ok(body, "thought body created: " + think.textContent.slice(0, 120));
  const p0 = elementChildren(body)[0];
  assert.ok(p0 && p0.tagName === "P", "first paragraph rendered as <p>");
  let expected = parts[0];
  assert.strictEqual(p0.textContent, expected, "first paragraph text exact");

  // Instrument AFTER first paint: count removals and fade class re-adds.
  let p0Removed = 0;
  let p0FadeAdds = 0;
  const origRemove = body.removeChild.bind(body);
  body.removeChild = function (child) {
    if (child === p0) p0Removed += 1;
    return origRemove(child);
  };
  const origAdd = p0.classList.add.bind(p0.classList);
  p0.classList.add = function (cls) {
    if (cls === "stream-fade" || cls === "ref-fade") p0FadeAdds += 1;
    return origAdd(cls);
  };

  for (let i = 1; i < 50; i += 1) {
    h.sandbox.handleReflection({ text: " " + parts[i] });
    h.runTimers();
    expected += " " + parts[i];
    assert.strictEqual(think.querySelector(".ref-think-body"), body, "delta " + i + ": body element identity preserved");
    assert.strictEqual(elementChildren(body)[0], p0, "delta " + i + ": growing paragraph node identity preserved");
    assert.strictEqual(elementChildren(body).length, 1, "delta " + i + ": still one paragraph block");
    assert.strictEqual(p0.textContent, expected, "delta " + i + ": exact streamed text without loss or duplication");
    assert.ok(String(p0.style && p0.style.maxHeight || "").indexOf("px") === -1, "no per-token max-height style");
    assert.ok(String(p0.style && p0.style.transition || "").indexOf("height") === -1, "no height transition style");
  }

  assert.strictEqual(p0Removed, 0, "growing paragraph must never be removed from the DOM");
  assert.strictEqual(p0FadeAdds, 0, "growing paragraph must never have fade classes re-added");
});

test("50 list/paragraph deltas keep earlier blocks and list items stable", () => {
  const h = makeThinkHarness();
  h.sandbox.handleReflection({ text: "Intro reasoning block\n\n- item 0" });
  h.runTimers();
  const think = h.messageList.querySelector(".ref-think");
  const body = think.querySelector(".ref-think-body");
  const introP = elementChildren(body)[0];
  const ul = body.querySelector("ul");
  assert.ok(introP && ul, "paragraph and list rendered");
  const li0 = ul.querySelectorAll("li")[0];
  assert.ok(li0, "first list item rendered");

  for (let i = 1; i < 50; i += 1) {
    h.sandbox.handleReflection({ text: "\n- item " + i });
    h.runTimers();
    assert.strictEqual(elementChildren(body)[0], introP, "delta " + i + ": intro paragraph untouched");
    assert.strictEqual(body.querySelector("ul"), ul, "delta " + i + ": list element identity preserved");
    assert.strictEqual(ul.querySelectorAll("li")[0], li0, "delta " + i + ": first li identity preserved");
  }
  assert.strictEqual(ul.querySelectorAll("li").length, 50, "all 50 list items rendered");

  h.sandbox.streamTyperFlush(think, true);
  assert.strictEqual(think.querySelectorAll(".stream-fade").length, 0, "flush leaves zero animated nodes");
  assert.strictEqual(ul.querySelectorAll("li").length, 50, "flush keeps all list items");
});
