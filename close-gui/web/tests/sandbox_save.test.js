// v5.3.1 (B-04) - the configured sandbox tier must survive an untrusted
// downgrade notice and a settings save that did not edit the selector.
//
// 1. permission-panel.render must not copy default_resolution back into
//    #set-sandbox (that selector mirrors config.toml, not the effective view).
// 2. saveSettings must omit the sandbox field unless the user changed the
//    selector; an explicit change is still sent, and a successful save clears
//    the dirty flag.
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const DOM = require("./dom.js");

const WEB = path.join(__dirname, "..");

function extractFunction(src, name) {
  const needle = "function " + name + "(";
  const start = src.indexOf(needle);
  assert.ok(start >= 0, "missing function " + name);
  const open = src.indexOf("{", start);
  let depth = 0;
  let i = open;
  let state = "code";
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (state === "code") {
      if (ch === "/" && next === "/") { state = "line"; i += 2; continue; }
      if (ch === "/" && next === "*") { state = "block"; i += 2; continue; }
      if (ch === '"' || ch === "'" || ch === "`") { state = ch; i += 1; continue; }
      if (ch === "{") depth += 1;
      else if (ch === "}") {
        depth -= 1;
        if (depth === 0) return src.slice(start, i + 1);
      }
      i += 1;
      continue;
    }
    if (state === "line") {
      if (ch === "\n") state = "code";
      i += 1;
      continue;
    }
    if (state === "block") {
      if (ch === "*" && next === "/") { state = "code"; i += 2; continue; }
      i += 1;
      continue;
    }
    if (ch === "\\") { i += 2; continue; }
    if (ch === state) state = "code";
    i += 1;
  }
  throw new Error("unbalanced function " + name);
}

function settle() {
  let p = Promise.resolve();
  for (let i = 0; i < 8; i += 1) p = p.then(function () { return Promise.resolve(); });
  return p;
}

test("permission-panel downgrade notice leaves the configured sandbox selector untouched", () => {
  const doc = DOM.createDocument();
  doc.readyState = "complete";
  const sandboxEl = doc.createElement("select");
  sandboxEl.setAttribute("id", "set-sandbox");
  sandboxEl.value = "danger";
  const noteEl = doc.createElement("div");
  noteEl.setAttribute("id", "pp-downgrade");
  doc.body.appendChild(sandboxEl);
  doc.body.appendChild(noteEl);
  doc.getElementById = function (id) {
    if (id === "set-sandbox") return sandboxEl;
    if (id === "pp-downgrade") return noteEl;
    return null;
  };
  const sandbox = {
    document: doc,
    window: {},
    fetch: function () { throw new Error("no fetch in this harness"); },
    setTimeout: function () { return 0; },
  };
  sandbox.window = sandbox;
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(path.join(WEB, "permission-panel.js"), "utf8"), sandbox, { filename: "permission-panel.js" });
  sandbox.ClosePermissionPanel.render({
    kernel: true,
    capability: "kernel",
    approval_policy: "ask",
    trust: "untrusted",
    current_preset: "workspace-write",
    catalog: { default_preset: "read-only", options: [] },
    downgrade: { message: "Project is untrusted: downgraded" },
    default_resolution: { sandbox: "read-only" },
  });
  assert.strictEqual(sandboxEl.value, "danger", "the persisted selector must keep the configured tier");
  assert.ok(noteEl.textContent.indexOf("downgraded") !== -1, "the downgrade notice is still shown");
});

test("saveSettings omits sandbox unless edited and still sends an explicit edit", async () => {
  const src = fs.readFileSync(path.join(WEB, "app-shell.js"), "utf8");
  const code = [
    "let sandboxDirty = false;",
    extractFunction(src, "applySandboxField"),
    extractFunction(src, "markSandboxEdited"),
    extractFunction(src, "turnCapSecsFromField"),
    extractFunction(src, "saveSettings"),
  ].join("\n");
  const field = function (v) { return { value: v == null ? "" : v, checked: true, textContent: "" }; };
  const posts = [];
  const errors = [];
  const sandbox = {
    setSandbox: { value: "danger" },
    setSandboxWarn: { textContent: "" },
    setWorkspace: field(""),
    setCapRemote: field(""),
    setCapLocal: field(""),
    setPythonPath: field(""),
    setNetMode: field("log"),
    setNetAllow: field(""),
    setIntercept: field("auto"),
    setJudgeEnabled: { checked: true },
    setApprovalTimeout: field(""),
    setJudgeTimeout: field(""),
    setMaxTurnMinutes: field(""),
    setMaxSteps: field(""),
    setSearchEndpoint: field(""),
    setSearchProvider: field(""),
    setSearchKey: field(""),
    setSearchUrl: field(""),
    setSearchEndpoints: field(""),
    setSounds: { checked: true },
    setTodoFab: { checked: true },
    setAutoUpdate: { checked: true },
    setUpdateHours: field(""),
    setUpdateSource: field(""),
    setUpdatePubkey: field(""),
    setMaxTokens: field(""),
    CURRENT_THEME: "auto",
    window: {},
    serverOffline: false,
    apiUrl: function (p) { return p; },
    t: function (k) { return k; },
    showError: function (m) { errors.push(m); },
    previewEffectiveIntercept: function () {},
    applyThemeValue: function () {},
    closeSettings: function () {},
    showToast: function () {},
    openCliTerminal: function () {},
    setTimeout: function () { return 0; },
    fetch: function (url, opts) {
      if (opts && opts.method === "POST" && String(url).indexOf("/api/settings") !== -1) {
        posts.push(JSON.parse(opts.body || "{}"));
      }
      return Promise.resolve({ json: function () { return Promise.resolve({ ok: true, warnings: [] }); } });
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(code, sandbox, { filename: "app-shell.js" });

  // 1. Opening settings prefilled "danger" (applySandboxField) clears dirty;
  //    saving another field must not send sandbox at all.
  sandbox.applySandboxField({ sandbox: "danger" });
  assert.strictEqual(sandbox.setSandbox.value, "danger");
  sandbox.saveSettings();
  await settle();
  assert.strictEqual(posts.length, 1, "the save posted once");
  assert.ok(!Object.prototype.hasOwnProperty.call(posts[0], "sandbox"),
    "an untouched sandbox selector must not be sent: " + JSON.stringify(posts[0].sandbox));
  assert.strictEqual(errors.length, 0, "no save error: " + errors.join("; "));

  // 2. An explicit user edit is dirty and IS sent.
  sandbox.setSandbox.value = "workspace";
  sandbox.markSandboxEdited();
  sandbox.saveSettings();
  await settle();
  assert.strictEqual(posts.length, 2);
  assert.strictEqual(posts[1].sandbox, "workspace", "an explicit edit must be saved");

  // 3. A successful save clears dirty, so the next unrelated save omits it.
  sandbox.saveSettings();
  await settle();
  assert.strictEqual(posts.length, 3);
  assert.ok(!Object.prototype.hasOwnProperty.call(posts[2], "sandbox"),
    "after a successful save the selector is clean again");
});
