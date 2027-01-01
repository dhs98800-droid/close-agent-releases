// v5.3.1 (T08/T09) - secret mask, quote rendering and the @ session menu.
// Drives the shipped local_ux.js and session_ref.js in the VM harness with
// the real DOM shim.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { makeHarness, WEB } = require("./activity_harness.js");

function loadUx() {
  const h = makeHarness();
  vm.runInContext(fs.readFileSync(path.join(WEB, "local_ux.js"), "utf8"), h.sandbox, { filename: "local_ux.js" });
  vm.runInContext(fs.readFileSync(path.join(WEB, "session_ref.js"), "utf8"), h.sandbox, { filename: "session_ref.js" });
  return {
    h: h,
    ux: h.sandbox.window.CloseLocalUx,
    ref: h.sandbox.window.CloseSessionRef,
    doc: h.document,
  };
}

const KEY = "sk-abcdefghijklmnopqrstuvwxyz0123456789";

test("t08/t09 every UI key used by the new modules exists in the English dictionary", () => {
  const dict = JSON.parse(fs.readFileSync(path.join(WEB, "lang", "en.json"), "utf8")).strings;
  const sources = ["local_ux.js", "session_ref.js", "mcp-panel.js"].map(function (f) {
    return fs.readFileSync(path.join(WEB, f), "utf8");
  }).join("\n");
  const keys = new Set();
  const re = /(?:\btr|\bt)\(\s*"([a-z][A-Za-z0-9_.]+)"/g;
  let m;
  while ((m = re.exec(sources))) keys.add(m[1]);
  const required = [
    "approval.remember", "mcp.credentialsHidden", "secret.reveal", "secret.hide",
    "secret.hiddenTitle", "secret.revealMessage", "secret.revealCredential",
    "msg.copy", "msg.copied", "msg.copyOriginal", "quote.action", "quote.inserted",
    "at.sessionsTitle",
  ];
  required.forEach(function (k) { keys.add(k); });
  assert.ok(keys.size >= required.length, "keys were discovered: " + keys.size);
  keys.forEach(function (k) {
    assert.strictEqual(typeof dict[k], "string", "dictionary key missing: " + k);
    assert.ok(dict[k].length > 0, "dictionary value is empty: " + k);
  });
});

test("t08 the web rule table matches the core rule table entry for entry", () => {
  const { ux } = loadUx();
  const src = fs.readFileSync(path.join(WEB, "..", "..", "close-core", "src", "secret_mask.rs"), "utf8");
  const re = /Format \{ kind: "([^"]+)", prefix: "([^"]+)", min_len: (\d+) \}/g;
  const core = [];
  let m;
  while ((m = re.exec(src))) core.push({ kind: m[1], prefix: m[2], min_len: Number(m[3]) });
  assert.ok(core.length >= 20, "the core table was parsed: " + core.length);
  assert.deepStrictEqual(JSON.parse(JSON.stringify(ux.FORMATS)), core);
});

test("t08 a credential is masked to the same length and keeps its short prefix", () => {
  const { ux } = loadUx();
  const text = "my key is " + KEY + " keep it";
  const masked = ux.maskText(text);
  assert.ok(masked.indexOf("sk-ab") >= 0, "prefix readable: " + masked);
  assert.ok(masked.indexOf("abcdefghijklmnop") < 0, "tail hidden: " + masked);
  assert.strictEqual(masked.length, text.length, "same length, so layout and diffs line up");
  assert.strictEqual(ux.maskText("task-3 risk-7"), "task-3 risk-7", "ordinary words untouched");
});

test("t08 the user bubble hides a credential until Reveal, and keeps the original for copy", async () => {
  const { ux, doc, h } = loadUx();
  let copied = "";
  h.sandbox.navigator.clipboard = { writeText: function (t) { copied = t; return Promise.resolve(); } };
  const bubble = doc.createElement("div");
  bubble.className = "bubble user";
  const original = "deploy with " + KEY + " now";
  ux.fillUserText(bubble, original);
  assert.strictEqual(bubble._rawText, original, "the original is kept beside the display copy");
  assert.ok(bubble.textContent.indexOf("abcdefghijklmnop") < 0, "masked on screen: " + bubble.textContent);
  const span = bubble.querySelector(".secret-masked");
  assert.ok(span, "the masked span exists");
  const btn = bubble.querySelector(".secret-reveal-btn");
  assert.ok(btn, "the reveal control exists");
  btn.dispatch("click", {});
  assert.ok(bubble.textContent.indexOf(KEY) >= 0, "revealed text is the original: " + bubble.textContent);
  assert.strictEqual(bubble._rawText, original, "reveal never mutates the stored text");
  btn.dispatch("click", {});
  assert.ok(bubble.textContent.indexOf("abcdefghijklmnop") < 0, "hidden again");

  const msg = doc.createElement("div");
  msg.className = "msg user";
  msg.appendChild(bubble);
  const copyBtn = doc.createElement("button");
  h.sandbox.window.appendUserCopyButton(msg, bubble);
  const btnNode = msg.querySelector(".msg-copy-btn");
  assert.ok(btnNode, "the copy button is appended to the message row");
  btnNode.dispatch("click", {});
  assert.strictEqual(copied, original, "copy yields the original, not the masked display copy");
});

test("t08 an MCP URL with a password is masked and the MCP panel uses the mask", () => {
  const { ux, doc } = loadUx();
  const meta = doc.createElement("div");
  ux.fillMaskedText(meta, "http · https://user:hunter2pass@mcp.example.com/sse");
  assert.ok(meta.textContent.indexOf("hunter2pass") < 0, "the password is hidden: " + meta.textContent);
  assert.ok(meta.textContent.indexOf("mcp.example.com") >= 0, "the host stays readable");
  const btn = meta.querySelector(".secret-reveal-btn");
  assert.ok(btn, "a Reveal control exists");
  btn.dispatch("click", { stopPropagation: function () {} });
  assert.ok(meta.textContent.indexOf("hunter2pass") >= 0, "Reveal restores the URL on screen");
  const panel = fs.readFileSync(path.join(WEB, "mcp-panel.js"), "utf8");
  assert.ok(panel.indexOf("fillMaskedText") >= 0, "the MCP panel masks its URL line");
  assert.ok(panel.indexOf("mcp.credentialsHidden") >= 0, "header/env credential values are never shown");
});

test("t09 a quoted reply renders as a blockquote in the user bubble", () => {
  const { ux, doc } = loadUx();
  const bubble = doc.createElement("div");
  ux.fillUserText(bubble, "> the parser crashes on empty input\n> second line\nlook at this");
  const quote = bubble.querySelector("blockquote");
  assert.ok(quote, "a quoted block is rendered");
  assert.ok(quote.textContent.indexOf("the parser crashes") >= 0, quote.textContent);
  assert.ok(bubble.textContent.indexOf("look at this") >= 0, "the reply text follows");
});

test("t09 @session mentions parse, complete and only start at a word boundary", () => {
  const { ref } = loadUx();
  assert.deepStrictEqual(JSON.parse(JSON.stringify(ref.findAtToken("see @", 5))), { at: 4, query: "", end: 5 });
  assert.strictEqual(ref.findAtToken("mail user@", 10), null, "an email tail is not a mention");
  assert.strictEqual(ref.findAtToken("@session:ab", 11).query, "session:ab");
  const span = ref.findAtToken("see @sess", 9);
  assert.strictEqual(ref.applyMention("see @sess here", span, "abc-1"), "see @session:abc-1  here");
  assert.strictEqual(ref.sessionMatches({ id: "abc-1", title: "Parser" }, "session:par"), true);
  assert.strictEqual(ref.sessionMatches({ id: "abc-1", title: "Parser" }, "session:zzz"), false);
  assert.strictEqual(ref.sessionMatches({ id: "abc-1", title: "Parser" }, ""), true);
});

test("t09 quote helpers prefix every line and keep the existing draft", () => {
  const { ref } = loadUx();
  assert.strictEqual(ref.quoteMarkdown("one\ntwo"), "> one\n> two\n\n");
  assert.strictEqual(ref.appendQuote("", "one"), "> one\n\n");
  assert.strictEqual(ref.appendQuote("draft", "one"), "draft\n\n> one\n\n");
});

test("t09 the @ menu lists local sessions and inserts @session:<id>", async () => {
  const { ux, ref, doc, h } = loadUx();
  ux.fetchSessions = function () {
    return Promise.resolve([{ id: "abc-123", title: "Parser work" }, { id: "def-456", title: "Other" }]);
  };
  const composer = doc.createElement("div");
  composer.id = "composer";
  const input = doc.createElement("textarea");
  input.value = "see @";
  input.selectionStart = 5;
  composer.appendChild(input);
  const ctl = ref.init({ input: input, root: composer, list: doc.createElement("div") });
  ctl.refreshAtMenu();
  await new Promise(function (r) { setImmediate(r); });
  await new Promise(function (r) { setImmediate(r); });
  const menu = composer.querySelector(".at-menu");
  assert.ok(menu, "the @ menu opens");
  const items = composer.querySelectorAll(".at-menu-item");
  assert.strictEqual(items.length, 2, "both local sessions are offered");
  assert.ok(composer.textContent.indexOf("Parser work") >= 0);
  items[0].dispatch("mousedown", { preventDefault: function () {} });
  assert.strictEqual(input.value, "see @session:abc-123 ", "the mention is inserted");
});
