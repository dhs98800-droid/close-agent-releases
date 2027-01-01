// v3.0.9 — a failed tool row names the object + failure reason only.
//
// The defect (user report): read_file on a PNG failed with a one-line error,
// and the row said "Read file v2-700.png all 1 lines · failed: Error: binary file
// not supported…" — a completion verb for a call that never completed, and a
// line count measured from the error text itself.
//
// Run with: node --test close-gui/web/tests/*.test.js
const test = require("node:test");
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

// The shipped table is what builds every sentence. Load it before tool_card.js
// reads it (the module looks up the global CloseToolText at call time).
global.CloseToolText = JSON.parse(
  fs.readFileSync(path.join(__dirname, "../../../close-core/data/tool-text.json"), "utf8")
);
const TC = require("../tool_card.js");

/// Every built-in tool name, read from the registry itself so a new tool cannot
/// be added without being covered by this guard.
function builtinToolNames() {
  const src = fs.readFileSync(
    path.join(__dirname, "../../../close-core/src/tools/mod.rs"),
    "utf8"
  );
  const m = src.match(/pub const BUILTIN_TOOL_NAMES:\s*\[&str;\s*\d+\]\s*=\s*\[([\s\S]*?)\];/);
  assert.ok(m, "BUILTIN_TOOL_NAMES must be readable from close-core/src/tools/mod.rs");
  const names = Array.from(m[1].matchAll(/"([^"]+)"/g)).map((x) => x[1]);
  assert.ok(names.length >= 40, "expected the real registry, got " + names.length);
  return names;
}

/// Deliberately digit-free arguments: any digit that shows up in a failed row
/// can only have come from the error text.
function fixtureArgs(name) {
  switch (name) {
    case "python_exec":
    case "cargo_exec":
    case "run_shell":
      return { command: "echo hi" };
    case "read_file":
      return { path: "/tmp/a.txt" };
    case "write_file":
      return { path: "/tmp/a.txt", content: "a\nb" };
    case "edit_file":
    case "multi_edit":
    case "smart_apply":
    case "smart_patch":
    case "apply_patch":
      return { path: "/src/a.rs", patch: "@@ -1 +1 @@\n-a\n+b" };
    case "grep_files":
    case "smart_grep":
      return { pattern: "needle" };
    case "list_dir":
    case "directory_tree":
    case "glob_files":
      return { path: "/tmp" };
    case "find_symbol":
    case "find_references":
      return { name: "main" };
    case "web_search":
      return { query: "rust" };
    case "fetch_page":
      return { url: "https://example.com/a" };
    case "spawn_agent":
      return { task: "check deps" };
    case "consult_advisor":
      return { model: "model-x" };
    case "todo_write":
      return { todos: [{ t: "x" }] };
    case "ask_user":
      return { question: "continue?" };
    case "tool_help":
      return { name: "run_shell" };
    case "use_skill":
      return { name: "pdf" };
    case "view_task":
      return { id: "t-42" };
    case "generate_image":
      return { prompt: "a red square" };
    case "delete_file":
      return { path: "/tmp/old.txt" };
    case "workspace_open":
    case "workspace_act":
    case "workspace_read":
      return { action: "open", target: "http://localhost" };
    default:
      return { name: "x" };
  }
}

test("every built-in tool failure row has no completion verb and no derived number", () => {
  const names = builtinToolNames();
  const err = "Error: binary file not supported";
  for (const name of names) {
    const args = fixtureArgs(name);
    const failed = TC.toolLine(name, args, "error", err);
    assert.ok(failed.includes("failed"), name + ": failed row must say failed: " + failed);
    assert.ok(
      !/(^| )(Ran|Read file|Edited|Listed|Searched|Looked up|Opened|Consulted advisor|Updated the plan|Asked the user|Used skill|Generated an image|Deleted|Workspace) /.test(failed),
      name + ": a failed row must not claim completion: " + failed
    );
    assert.ok(
      !/[0-9]/.test(failed),
      name + ": a failed row must not carry a number derived from the error text: " + failed
    );
    assert.ok(!failed.includes(" all "), name + ": derived line count leaked: " + failed);
    assert.ok(!failed.includes("\n"), name + ": one line only: " + failed);
    assert.ok(failed.length <= 80, name + ": too long: " + failed);

    const okResult = "hello";
    const ok = TC.toolLine(name, args, "ok", okResult);
    assert.ok(ok.trim().length > 0, name + ": success row became empty");
    assert.ok(!ok.includes("failed"), name + ": ok row marked failed: " + ok);
  }
});

test("read_file on a binary PNG names the file and reason, never Read file or all lines", () => {
  const args = { path: "/Users/example/workspace/astra-video/out/v2-700.png" };
  const err = "Error: binary file not supported by read_file; use screenshot/vision path instead";
  const failed = TC.toolLine("read_file", args, "error", err);
  assert.ok(failed.startsWith("v2-700.png \u00b7 failed: "), "got: " + failed);
  assert.ok(!failed.includes("Read file"), "got: " + failed);
  assert.ok(!failed.includes(" all "), "got: " + failed);
  assert.ok(!failed.includes("1 lines"), "got: " + failed);

  // Success path unchanged: a real one-line result still gets its count.
  const ok = TC.toolLine("read_file", { path: "/Users/x/a.txt" }, "ok", "one line only");
  assert.strictEqual(ok, "Read file a.txt all 1 lines");
});
