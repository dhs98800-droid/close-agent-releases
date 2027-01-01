// v5.3.1: boot-guard.js must speak English only, whatever the browser locale.
//
// The guard runs before the dictionary client exists, so it cannot read
// UI_STRINGS. It used to pick Chinese strings from navigator.language and hid
// them behind unicode escapes. That is forbidden: no isZh(), no escaped
// non-Latin code points, and the two failure messages stay English.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const SOURCE = fs.readFileSync(path.join(__dirname, "..", "boot-guard.js"), "utf8");

test("boot-guard has no language branch and no escaped non-Latin text", () => {
  assert.ok(!SOURCE.includes("isZh"), "isZh() must stay deleted");
  assert.ok(!SOURCE.includes("navigator.language"), "boot-guard must not read the browser locale");
  assert.ok(!/\\u\{?[0-9a-fA-F]{4}/.test(SOURCE), "no \\uXXXX / \\u{XXXXX} escapes in boot-guard.js");
});

test("boot-guard keeps both failure messages in English", () => {
  assert.ok(SOURCE.includes('"UI failed to load (details in the console)"'),
    "the error box headline must be English");
  assert.ok(SOURCE.includes('"Startup timed out: app.js did not finish initialising within "'),
    "the timeout headline must be English");
});

test("a Chinese browser locale still gets the English error box", () => {
  const vm = require("node:vm");
  const listeners = {};
  let box = null;
  const fakeBox = {
    id: "",
    textContent: "",
    attrs: {},
    setAttribute: function (k, v) { this.attrs[k] = v; },
  };
  const document = {
    body: {
      appendChild: function (el) { box = el; },
    },
    documentElement: { setAttribute: function () {} },
    getElementById: function (id) {
      if (id === "boot-error") return box;
      if (id === "boot-splash") return { classList: { add: function () {} }, parentNode: null };
      return null;
    },
    createElement: function () { return fakeBox; },
    addEventListener: function () {},
  };
  const sandbox = {
    document: document,
    navigator: { language: "zh-CN", languages: ["zh-CN"] },
    console: { error: function () {} },
    setTimeout: function () { return 0; },
    window: null,
  };
  sandbox.window = sandbox;
  sandbox.window.addEventListener = function (type, fn) { listeners[type] = fn; };
  vm.createContext(sandbox);
  vm.runInContext(SOURCE, sandbox, { filename: "boot-guard.js" });
  assert.ok(typeof listeners.error === "function", "boot-guard registers an error listener");
  listeners.error({ message: "boom", filename: "app-core.js", lineno: 1 });
  assert.ok(box, "the error box is created");
  assert.ok(box.textContent.startsWith("UI failed to load (details in the console)"),
    "Chinese navigator.language must still render English: " + box.textContent);
});
