// v1.0.104 (audit **F-15 / R-15 / TEST-PLAN §2.2**) — a minimal DOM shim.
//
// The frontend is 7,700 lines of vanilla JS with NO test harness, so the one
// component that actually broke — the replay renderer — had zero behavioural
// coverage. This shim is the missing layer: it implements just enough of
// `document` / `Element` to build a card and assert on it.
//
// It supports: createElement, appendChild, insertBefore, removeChild,
// textContent, innerHTML, className, classList (add/remove/toggle/contains),
// dataset, setAttribute/getAttribute, addEventListener/dispatch, and
// querySelector / querySelectorAll for the selector shapes the frontend
// actually uses (tag, `.class`, `#id`, `[attr="value"]`, and a compound like
// `.tool-card[data-call="abc"]`).
//
// UMD, like the other frontend modules, so it runs under plain Node AND under
// any bare JavaScriptCore host.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseTestDom = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  function ClassList(el) {
    this._el = el;
  }
  ClassList.prototype._list = function () {
    return String(this._el._className || "").split(/\s+/).filter(Boolean);
  };
  ClassList.prototype._write = function (list) {
    this._el._className = list.join(" ");
  };
  ClassList.prototype.contains = function (name) {
    return this._list().indexOf(name) !== -1;
  };
  ClassList.prototype.add = function (name) {
    const l = this._list();
    if (l.indexOf(name) === -1) l.push(name);
    this._write(l);
  };
  ClassList.prototype.remove = function (name) {
    this._write(this._list().filter(function (c) { return c !== name; }));
  };
  ClassList.prototype.toggle = function (name, force) {
    const has = this.contains(name);
    const want = force === undefined ? !has : !!force;
    if (want) this.add(name); else this.remove(name);
    return want;
  };

  function Element(tag) {
    this.tagName = String(tag || "div").toUpperCase();
    this._className = "";
    this._attrs = {};
    this._dataset = {};
    this.children = [];
    this.parentElement = null;
    this._listeners = {};
    this._text = "";
    this._innerHTML = "";
    this.style = {};
    this.classList = new ClassList(this);
  }

  Object.defineProperty(Element.prototype, "className", {
    get: function () { return this._className; },
    set: function (v) { this._className = String(v == null ? "" : v); },
  });

  Object.defineProperty(Element.prototype, "dataset", {
    get: function () { return this._dataset; },
  });

  Object.defineProperty(Element.prototype, "textContent", {
    get: function () {
      if (this.children.length === 0) return this._text;
      return this.children.map(function (c) { return c.textContent; }).join("");
    },
    set: function (v) {
      this._text = String(v == null ? "" : v);
      this.children.length = 0;
    },
  });

  // v3.0.6 (I-77): innerHTML really builds children.
  //
  // The old setter stored the string and nothing else, so `innerHTML = html`
  // produced an element with NO children: any assertion of the form "after this
  // injection, querySelector must find nothing" passed vacuously, and the
  // `x.innerHTML = ...` path that the shipped renderers use was untested.
  // This is a deliberately small parser: tags, attributes, text, self-closing
  // tags and comments — the shapes the frontend produces.
  var VOID_TAGS = { br: 1, img: 1, input: 1, hr: 1, meta: 1, link: 1, source: 1, path: 1, circle: 1, rect: 1, use: 1 };

  function decodeEntities(s) {
    return String(s)
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, String.fromCharCode(34))
      .replace(/&#39;/g, "'")
      .replace(/&amp;/g, "&");
  }

  function parseAttrs(el, raw) {
    var re = /([a-zA-Z_:][-a-zA-Z0-9_:.]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+)))?/g;
    var m;
    while ((m = re.exec(raw)) !== null) {
      var name = m[1];
      var value = m[2] !== undefined ? m[2] : m[3] !== undefined ? m[3] : m[4] !== undefined ? m[4] : "";
      el.setAttribute(name, decodeEntities(value));
    }
  }

  function parseInto(parent, html) {
    var stack = [parent];
    var i = 0;
    var text = "";
    function flushText() {
      if (!text) return;
      var t = new Element("#text");
      t._text = decodeEntities(text);
      stack[stack.length - 1].appendChild(t);
      text = "";
    }
    while (i < html.length) {
      // Indexing, not charAt/substr: this shim also runs under embedded engines
      // that expose the ES5 string index without the legacy helpers.
      if (html[i] === "<") {
        if (html.slice(i, i + 4) === "<!--") {
          var end = html.indexOf("-->", i);
          i = end === -1 ? html.length : end + 3;
          continue;
        }
        var close = html.indexOf(">", i);
        if (close === -1) { text += html.slice(i); break; }
        var tagText = html.slice(i + 1, close);
        if (tagText.charAt(0) === "/") {
          flushText();
          var closing = tagText.slice(1).trim().toLowerCase();
          for (var s = stack.length - 1; s > 0; s -= 1) {
            if (stack[s].tagName === closing.toUpperCase()) { stack.length = s; break; }
          }
          i = close + 1;
          continue;
        }
        var selfClosing = tagText.charAt(tagText.length - 1) === "/";
        if (selfClosing) tagText = tagText.slice(0, -1);
        var nameEnd = tagText.search(/\s/);
        var tagName = (nameEnd === -1 ? tagText : tagText.slice(0, nameEnd)).trim();
        var attrText = nameEnd === -1 ? "" : tagText.slice(nameEnd);
        flushText();
        var el = new Element(tagName);
        parseAttrs(el, attrText);
        stack[stack.length - 1].appendChild(el);
        if (!selfClosing && !VOID_TAGS[tagName.toLowerCase()]) stack.push(el);
        i = close + 1;
        continue;
      }
      text += html.charAt(i);
      i += 1;
    }
    flushText();
  }

  Object.defineProperty(Element.prototype, "innerHTML", {
    get: function () { return this._innerHTML || ""; },
    set: function (v) {
      this._innerHTML = String(v == null ? "" : v);
      this.children.length = 0;
      parseInto(this, this._innerHTML);
    },
  });

  function siblings(el) {
    return el.parentElement && el.parentElement.children ? el.parentElement.children : [];
  }
  Object.defineProperty(Element.prototype, "previousElementSibling", {
    get: function () {
      const s = siblings(this);
      const i = s.indexOf(this);
      return i > 0 ? s[i - 1] : null;
    },
  });
  Object.defineProperty(Element.prototype, "nextElementSibling", {
    get: function () {
      const s = siblings(this);
      const i = s.indexOf(this);
      return i >= 0 && i < s.length - 1 ? s[i + 1] : null;
    },
  });
  Object.defineProperty(Element.prototype, "firstElementChild", {
    get: function () { return this.children.length ? this.children[0] : null; },
  });
  Object.defineProperty(Element.prototype, "lastElementChild", {
    get: function () { return this.children.length ? this.children[this.children.length - 1] : null; },
  });
  Object.defineProperty(Element.prototype, "firstChild", {
    get: function () { return this.children.length ? this.children[0] : null; },
  });
  Object.defineProperty(Element.prototype, "lastChild", {
    get: function () { return this.children.length ? this.children[this.children.length - 1] : null; },
  });
  Object.defineProperty(Element.prototype, "nextSibling", {
    get: function () { return this.nextElementSibling; },
  });

  Element.prototype.insertAdjacentElement = function (pos, el) {
    if (!el) return null;
    if (pos === "afterend") {
      if (!this.parentElement) return null;
      this.parentElement.insertBefore(el, this.nextElementSibling || null);
    } else if (pos === "beforebegin") {
      if (!this.parentElement) return null;
      this.parentElement.insertBefore(el, this);
    } else if (pos === "afterbegin") {
      this.insertBefore(el, this.firstChild || null);
    } else {
      this.appendChild(el);
    }
    return el;
  };
  Element.prototype.replaceWith = function (node) {
    if (!this.parentElement) return node;
    this.parentElement.insertBefore(node, this);
    this.parentElement.removeChild(this);
    return node;
  };
  Element.prototype.matches = function (sel) { return matches(this, sel); };
  Element.prototype.contains = function (node) {
    let n = node;
    while (n) {
      if (n === this) return true;
      n = n.parentElement;
    }
    return false;
  };

  Element.prototype.appendChild = function (child) {
    if (!child) return child;
    if (child.parentElement) child.parentElement.removeChild(child);
    child.parentElement = this;
    this.children.push(child);
    return child;
  };

  Element.prototype.insertBefore = function (child, ref) {
    if (!child) return child;
    if (child.parentElement) child.parentElement.removeChild(child);
    child.parentElement = this;
    const i = ref ? this.children.indexOf(ref) : -1;
    if (i === -1) this.children.push(child);
    else this.children.splice(i, 0, child);
    return child;
  };

  Element.prototype.removeChild = function (child) {
    const i = this.children.indexOf(child);
    if (i !== -1) this.children.splice(i, 1);
    if (child) child.parentElement = null;
    return child;
  };

  Element.prototype.remove = function () {
    if (this.parentElement) this.parentElement.removeChild(this);
  };

  Element.prototype.setAttribute = function (name, value) {
    this._attrs[name] = String(value);
    // v3.0.6 (I-77): the parsed/computed class attribute and the classList are
    // one thing. Without this, an element built from innerHTML had a class
    // attribute that classList/className could not see, and every selector on a
    // parsed class silently missed.
    if (name === "class") this._className = String(value);
    if (name.indexOf("data-") === 0) {
      const key = name.slice(5).replace(/-([a-z])/g, function (_, c) { return c.toUpperCase(); });
      this._dataset[key] = String(value);
    }
  };

  Element.prototype.getAttribute = function (name) {
    if (Object.prototype.hasOwnProperty.call(this._attrs, name)) return this._attrs[name];
    return null;
  };

  Element.prototype.hasAttribute = function (name) {
    return Object.prototype.hasOwnProperty.call(this._attrs, name);
  };

  Element.prototype.addEventListener = function (type, fn) {
    if (!this._listeners[type]) this._listeners[type] = [];
    this._listeners[type].push(fn);
  };

  Element.prototype.removeEventListener = function (type, fn) {
    if (!this._listeners[type]) return;
    this._listeners[type] = this._listeners[type].filter(function (f) { return f !== fn; });
  };

  /// Fire the listeners registered for `type` (the shim has no bubbling).
  Element.prototype.dispatch = function (type, event) {
    const ev = event || {};
    ev.type = type;
    ev.target = ev.target || this;
    ev.preventDefault = ev.preventDefault || function () {};
    (this._listeners[type] || []).forEach(function (fn) { fn.call(this, ev); }, this);
    return ev;
  };

  /// Convenience for tests: simulate a click.
  Element.prototype.click = function () {
    return this.dispatch("click", {});
  };

  /// Every descendant, depth first.
  Element.prototype.descendants = function () {
    const out = [];
    this.children.forEach(function (c) {
      out.push(c);
      c.descendants().forEach(function (d) { out.push(d); });
    });
    return out;
  };

  function matches(el, sel) {
    sel = String(sel || "").trim();
    if (!sel) return false;
    if (sel.indexOf(",") !== -1) {
      return sel.split(",").some(function (part) { return matches(el, part.trim()); });
    }
    // v3.0.6 (I-77): descendant selectors ("ancestor descendant") are part of
    // the shapes the frontend uses ("#x .y"); they used to return nothing at
    // all, which is a passing assertion waiting to happen.
    var parts = sel.split(/\s+(?![^\[]*\])/);
    if (parts.length > 1) {
      var last = parts.pop();
      if (!matches(el, last)) return false;
      var node = el.parentElement;
      while (node) {
        if (matches(node, parts.join(" "))) return true;
        node = node.parentElement;
      }
      return false;
    }
    // A compound selector: the tag/class/id part plus an optional [attr="v"].
    const attrMatch = sel.match(/\[([^\]=]+)(?:=["']?([^\]"']*)["']?)?\]/);
    let rest = sel;
    if (attrMatch) {
      rest = sel.slice(0, attrMatch.index) + sel.slice(attrMatch.index + attrMatch[0].length);
      const name = attrMatch[1];
      const want = attrMatch[2];
      if (want === undefined) {
        if (!el.hasAttribute(name)) return false;
      } else if (el.getAttribute(name) !== want) {
        return false;
      }
    }
    rest = rest.trim();
    if (!rest) return true;
    // v3.0.6 (I-77): a compound selector may name a TAG as well ("span.a"),
    // which used to be compared as a tag called "SPAN.A" and never matched.
    var compound = rest.match(/^([a-zA-Z][-a-zA-Z0-9]*)?(?:#([A-Za-z0-9_-]+))?((?:\.[A-Za-z0-9_-]+)*)$/);
    if (compound) {
      if (compound[1] && el.tagName !== compound[1].toUpperCase()) return false;
      if (compound[2] && el.getAttribute("id") !== compound[2]) return false;
      if (compound[3]) {
        var classes = compound[3].split(".").filter(Boolean);
        for (var ci = 0; ci < classes.length; ci += 1) {
          if (!el.classList.contains(classes[ci])) return false;
        }
      }
      return true;
    }
    if (rest.charAt(0) === ".") return el.classList.contains(rest.slice(1));
    if (rest.charAt(0) === "#") return el.getAttribute("id") === rest.slice(1);
    return el.tagName === rest.toUpperCase();
  }

  Element.prototype.querySelectorAll = function (sel) {
    return this.descendants().filter(function (d) { return matches(d, sel); });
  };

  Element.prototype.querySelector = function (sel) {
    const all = this.querySelectorAll(sel);
    return all.length ? all[0] : null;
  };

  /// A fresh document.
  ///
  /// v3.0 R10: a real document has addEventListener/dispatch, and code that
  /// closes a menu on "a click anywhere else" or on Escape registers there.
  /// The shim hands the same three methods the Element has, so a suite can
  /// dispatch on the document exactly as the browser would after a click far
  /// away from the menu.
  function createDocument() {
    const doc = {
      createElement: function (tag) { return new Element(tag); },
      // v3.0.6: the renderers insert spacing text nodes (tool_card.js:1041), and
      // a shim without createTextNode made every such card throw — invisible
      // while the suite had no executor.
      createTextNode: function (text) {
        var t = new Element("#text");
        t._text = String(text == null ? "" : text);
        return t;
      },
      // v3.0.6: the card builder creates its glyph with createElementNS
      // (tool_card.js:1604); the shim only had createElement, so a card without a
      // namespace-aware path threw before it could render.
      createElementNS: function (ns, tag) {
        var e = new Element(tag);
        e.namespaceURI = String(ns || "");
        return e;
      },
      body: new Element("body"),
      createDocumentFragment: function () { return new Element("#fragment"); },
      _listeners: {},
    };
    doc.addEventListener = Element.prototype.addEventListener;
    doc.removeEventListener = Element.prototype.removeEventListener;
    doc.dispatch = Element.prototype.dispatch;
    doc.documentElement = new Element("html");
    return doc;
  }

  return {
    Element: Element,
    createDocument: createDocument,
    matches: matches,
  };
});
