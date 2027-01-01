//! v4.2.2 regression tests: frontend drag-and-drop helpers + wiring.
//!
//! The shipped `web/drop_import.js` runs in-process through boa (no node
//! required, every platform) and the HTML wiring is pinned against the real
//! files so a Windows drop can never silently fall back to HTML5-only again.

mod common;

fn drop_js() -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/drop_import.js");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("missing {}: {e}", p.display()))
}
const SHELL_JS: &str = include_str!("../web/app-shell.js");
const TOOLS_JS: &str = include_str!("../web/app-tools.js");
const INDEX_HTML: &str = include_str!("../web/index.html");
const SERVER_RS: &str = include_str!("../src/server.rs");

fn program(body: &str) -> String {
    format!(
        r#"
var module = {{ exports: {{}} }};
{module}
var D = module.exports;
function eq(a, b, msg) {{
  if (a !== b) throw new Error((msg || "eq") + ": " + JSON.stringify(a) + " !== " + JSON.stringify(b));
}}
function deep(a, b, msg) {{
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error((msg || "deep") + ": " + JSON.stringify(a) + " !== " + JSON.stringify(b));
}}
{body}
print("OK");
"#,
        module = drop_js()
    )
}

fn run(body: &str) {
    let out = common::eval(&program(body));
    assert_eq!(out.trim(), "OK", "frontend helper assertions failed: {out}");
}

#[test]
fn drop_paths_normalize_windows_unc_and_unicode_and_dedupe() {
    run(r#"
deep(D.normalizePaths(["C:\\Users\\\u6f8d\u9ece\\a b.txt", "C:\\Users\\\u6f8d\u9ece\\a b.txt", "", 42, "\"C:/x/y.png\""]),
     ["C:\\Users\\\u6f8d\u9ece\\a b.txt", "C:/x/y.png"], "normalizePaths");
deep(D.normalizePaths({ paths: ["/tmp/a.md", null, "/tmp/a.md"] }), ["/tmp/a.md"], "object payload");
deep(D.normalizePaths("not-an-array"), [], "bad payload");
eq(D.basename("C:\\Users\\a\\b\\"), "b", "windows basename");
eq(D.basename("/tmp/\u4e2d\u6587/\u7b14\u8bb0.md"), "\u7b14\u8bb0.md", "unix basename");
eq(D.basename("C:\\"), "C:", "drive root");
eq(D.isWindowsAbsolute("C:\\a.txt"), true, "drive");
eq(D.isWindowsAbsolute("\\\\server\\share\\a"), true, "unc");
eq(D.isWindowsAbsolute("/tmp/a"), false, "unix");
"#);
}

#[test]
fn import_result_maps_attachments_and_reports_errors() {
    run(r#"
var out = D.importResult({
  files: [
    { path: "/data/attachments/s/u_note.md", name: "note.md", mime: "text/markdown", size: 12 },
    { path: "/data/attachments/s/pic.png", mime: "image/png", size: 34 },
    { path: "", name: "bad" }
  ],
  errors: ["cannot read missing.txt: not found", ""]
});
eq(out.files.length, 2, "two valid files");
eq(out.files[0].name, "note.md", "name kept");
eq(out.files[1].name, "pic.png", "fallback basename");
eq(out.errors.length, 1, "blank errors dropped");
eq(out.errors[0], "cannot read missing.txt: not found", "error kept");

var a = D.attachmentFromImported(out.files[0]);
eq(a.__preuploaded, true, "preuploaded flag");
eq(a.type, "text/markdown", "chip type from mime");
eq(a.mime, "text/markdown", "mime kept");
eq(a.name, "note.md", "chip name");
var reject = D.importResult("too many files");
eq(reject.files.length, 0, "string result has no files");
eq(reject.errors[0], "too many files", "string result is an error");
"#);
}

#[test]
fn desktop_uses_one_native_drop_path_and_keeps_html5_fallback() {
    assert!(
        INDEX_HTML.contains("<script src=\"drop_import.js\"></script>"),
        "index.html must load drop_import.js"
    );
    let tools_at = INDEX_HTML.find("app-tools.js").unwrap();
    let drop_at = INDEX_HTML.find("drop_import.js").unwrap();
    let sessions_at = INDEX_HTML.find("app-sessions.js").unwrap();
    assert!(
        tools_at < drop_at && drop_at < sessions_at,
        "drop_import.js must load after app-tools.js and before app-sessions.js"
    );
    assert!(
        SERVER_RS.contains("path: \"/drop_import.js\""),
        "drop_import.js must be in EMBEDDED_ASSETS"
    );
    assert!(
        SHELL_JS.contains("window.__CLOSE_NATIVE_DND__"),
        "HTML5 drop must yield to the native Tauri bridge"
    );
    assert!(
        SHELL_JS.contains("CloseDrop.collectDroppedFiles(e.dataTransfer)"),
        "browser drop must use the shared collector (folders included)"
    );
    assert!(
        SHELL_JS.contains("function setDropActive"),
        "drag over/leave must share one visual state helper"
    );
    assert!(
        TOOLS_JS.contains("file.__preuploaded"),
        "uploadAttachments must accept already-imported native attachments"
    );
    let drop_js = drop_js();
    assert!(
        drop_js.contains("import_dropped_paths"),
        "frontend must invoke the Tauri import command"
    );
    assert!(
        drop_js.contains("__closeNativeDrag"),
        "frontend must expose the native drop bridge"
    );
}
