//! v3.1.1 G06 GUI — command palette (Ctrl+K) and the help / shortcuts layer.
//!
//! The shipped `web/command-palette.js` is executed in-process by boa against
//! the real DOM shim, so the tests exercise the actual overlays: open, filter
//! in English and Chinese, arrow/Enter/Esc, mouse click, the help shortcut
//! table, the version/path metadata and the diagnostic entries.

mod common;

use std::collections::BTreeSet;
use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn run(program: &str) -> String {
    let script = format!(
        "var self = {{}};\n{}\n{}\n{}",
        web("tests/dom.js"),
        web("command-palette.js"),
        program
    );
    common::eval(&script)
}

fn assert_harness(out: &str, expected_pass: usize) {
    assert!(
        out.contains("SUMMARY failures=0"),
        "harness failed:\n{out}"
    );
    let passes = out.lines().filter(|l| l.starts_with("PASS ")).count();
    assert_eq!(passes, expected_pass, "the harness must run every check:\n{out}");
}

fn dict_block<'a>(app: &'a str, lang: &str) -> &'a str {
    let marker = format!("  {lang}: {{");
    let start = app
        .find(&marker)
        .unwrap_or_else(|| panic!("{lang} dictionary is missing"))
        + marker.len();
    let rest = &app[start..];
    let end = rest
        .find("\n  }")
        .unwrap_or_else(|| panic!("{lang} dictionary is not closed"));
    &rest[..end]
}

fn dict_keys(app: &str, lang: &str) -> BTreeSet<String> {
    dict_block(app, lang)
        .lines()
        .filter_map(|line| {
            let t = line.trim();
            let rest = t.strip_prefix('"')?;
            let end = rest.find("\":")?;
            Some(rest[..end].to_string())
        })
        .collect()
}

#[test]
fn palette_opens_filters_in_both_languages_executes_and_closes() {
    let out = run(r#"
var DOM = self.CloseTestDom;
var doc = DOM.createDocument();
var STR = {
  "palette.title": "Command palette",
  "palette.placeholder": "Search commands and conversations",
  "palette.empty": "No matching commands",
  "palette.hint": "Up/Down to move - Enter to run - Esc to close"
};
function t(k) { return STR[k] !== undefined ? STR[k] : k; }
var calls = [];
var fails = [];
function check(cond, name) {
  if (!cond) fails.push(name);
  print((cond ? "PASS " : "FAIL ") + name);
}
var actions = [
  { id: "new-session", group: "Sessions", label: "New chat", hint: "Start a conversation",
    keywords: ["new", "session", "chat", "\u65b0", "\u65b0\u5efa", "\u4f1a\u8bdd", "\u5bf9\u8bdd"],
    run: function () { calls.push("new-session"); } },
  { id: "settings", group: "Settings", label: "Open settings", hint: "Model, usage, general, safety, tools",
    keywords: ["settings", "preferences", "\u8bbe\u7f6e", "\u6253\u5f00\u8bbe\u7f6e", "\u914d\u7f6e"],
    run: function () { calls.push("settings"); } },
  { id: "help", group: "Help", label: "Help and shortcuts", hint: "Shortcuts, version and diagnostics",
    keywords: ["help", "shortcuts", "keys", "\u5e2e\u52a9", "\u5feb\u6377\u952e"],
    run: function () { calls.push("help"); } }
];
var opened = 0;
var palette = self.ClosePalette.create({
  document: doc,
  t: t,
  getActions: function () { return actions; },
  onOpen: function () { opened += 1; }
});
function key(ev) {
  ev.preventDefault = ev.preventDefault || function () { ev.__prevented = true; };
  doc.dispatch("keydown", ev);
  return ev;
}
function bodyTarget() { return { tagName: "BODY" }; }

var ev = key({ key: "k", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: bodyTarget() });
check(palette.isOpen(), "Ctrl+K opens the palette");
check(ev.__prevented === true, "Ctrl+K is consumed");
check(opened === 1, "onOpen runs once");
var initial = palette.visibleIds();
check(initial.length === 3 && initial[0] === "new-session", "all actions are listed");

palette.setQuery("new");
check(palette.visibleIds().join(",") === "new-session", "English keyword filters");
palette.setQuery("\u8bbe\u7f6e");
check(palette.visibleIds().join(",") === "settings", "Chinese keyword filters");
palette.setQuery("\u65b0\u5efa");
check(palette.visibleIds().join(",") === "new-session", "Chinese keyword matches while UI is English");
palette.setQuery("shortcuts");
check(palette.visibleIds().join(",") === "help", "hint text is searchable");
palette.setQuery("zzzz");
check(palette.visibleIds().length === 0, "no match yields an empty result");
check(!palette.elements.empty.classList.contains("hidden"), "empty state is shown");
palette.setQuery("");
check(palette.elements.empty.classList.contains("hidden"), "empty state hides when results return");

// Typing into the real input element drives the same filter.
palette.elements.input.value = "settings";
palette.elements.input.dispatch("input", {});
check(palette.visibleIds().join(",") === "settings", "input event filters the list");
check(palette.elements.input.value === "settings", "input keeps what the user typed");

// Keyboard navigation + Enter execution.
palette.setQuery("");
palette.elements.list.children[0].dispatch("mouseenter", {});
check(palette.activeIndex() === 0, "hover selects the first row");
key({ key: "ArrowDown", target: palette.elements.input });
check(palette.activeIndex() === 1, "ArrowDown moves the selection");
key({ key: "ArrowDown", target: palette.elements.input });
check(palette.activeIndex() === 2, "ArrowDown wraps within the list");
key({ key: "ArrowUp", target: palette.elements.input });
check(palette.activeIndex() === 1, "ArrowUp moves back");
var enter = key({ key: "Enter", target: palette.elements.input });
check(enter.__prevented === true, "Enter is consumed");
check(calls.join(",") === "settings", "Enter runs the highlighted action");
check(!palette.isOpen(), "running an action closes the palette");

// A platform command key opens it too, without changing the displayed name.
var metaEv = key({ key: "k", ctrlKey: false, metaKey: true, altKey: false, shiftKey: false, target: bodyTarget() });
check(palette.isOpen(), "the platform command key opens the palette");
check(metaEv.__prevented === true, "the command chord is consumed");
palette.setQuery("new");
var esc = key({ key: "Escape", target: palette.elements.input });
check(esc.__prevented === true, "Esc is consumed");
check(!palette.isOpen(), "Esc closes the palette");

// Mouse click execution.
key({ key: "k", ctrlKey: true, target: bodyTarget() });
palette.setQuery("help");
check(palette.visibleIds().join(",") === "help", "query scoped to help");
palette.elements.list.children[0].click();
check(calls.join(",") === "settings,help", "clicking a row runs its action");
check(!palette.isOpen(), "clicking a row closes the palette");
key({ key: "k", ctrlKey: true, target: bodyTarget() });
check(palette.isOpen(), "the palette can be reopened");
check(palette.query() === "", "reopening starts with an empty query");
check(palette.elements.input.value === "", "reopening clears the input");
palette.close();

print("SUMMARY failures=" + fails.length);
"#);
    assert_harness(&out, 30);
}

#[test]
fn palette_leaves_existing_composer_shortcuts_alone() {
    let out = run(r#"
var DOM = self.CloseTestDom;
var doc = DOM.createDocument();
function t(k) { return k; }
var palette = self.ClosePalette.create({
  document: doc,
  t: t,
  getActions: function () {
    return [{ id: "new-session", label: "New chat", keywords: ["new"], run: function () {} }];
  }
});
var fails = [];
function check(cond, name) {
  if (!cond) fails.push(name);
  print((cond ? "PASS " : "FAIL ") + name);
}
function fire(ev) {
  ev.preventDefault = ev.preventDefault || function () { ev.__prevented = true; };
  doc.dispatch("keydown", ev);
  return ev;
}
var textarea = { tagName: "TEXTAREA", isContentEditable: false };

var send = fire({ key: "Enter", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: textarea });
check(send.__prevented !== true, "Ctrl+Enter is left to the composer");
check(!palette.isOpen() && !palette.isHelpOpen(), "Ctrl+Enter opens no overlay");

var cmdSend = fire({ key: "Enter", ctrlKey: false, metaKey: true, altKey: false, shiftKey: false, target: textarea });
check(cmdSend.__prevented !== true, "the platform send chord is left to the composer");
check(!palette.isOpen() && !palette.isHelpOpen(), "send chord opens no overlay");

var newline = fire({ key: "Enter", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: textarea });
check(newline.__prevented !== true, "Shift+Enter is left to the textarea");
var plain = fire({ key: "Enter", ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, target: textarea });
check(plain.__prevented !== true, "plain Enter is left to the textarea");

var qInput = fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: { tagName: "INPUT" } });
check(qInput.__prevented !== true && !palette.isHelpOpen(), "? does not trigger while an input is focused");
var qArea = fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: textarea });
check(qArea.__prevented !== true && !palette.isHelpOpen(), "? does not trigger while the composer is focused");
var qEdit = fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: { tagName: "DIV", isContentEditable: true } });
check(qEdit.__prevented !== true && !palette.isHelpOpen(), "? does not trigger in contenteditable");

var qBody = fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: { tagName: "BODY" } });
check(qBody.__prevented === true, "? is consumed when nothing editable has focus");
check(palette.isHelpOpen(), "? opens the help overlay");
var esc = fire({ key: "Escape", target: { tagName: "BODY" } });
check(esc.__prevented === true && !palette.isHelpOpen(), "Esc closes the help overlay");

var fromComposer = fire({ key: "k", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, target: textarea });
check(fromComposer.__prevented === true && palette.isOpen(), "Ctrl+K works while the composer has focus");
fire({ key: "Escape", target: palette.elements.input });
check(!palette.isOpen() && !palette.isHelpOpen(), "Esc closes the palette again");

// The displayed key names never leave the Windows spelling.
palette.shortcuts().forEach(function (sc) {
  check(sc.keys.indexOf("Command+") === -1 && sc.keys.indexOf("Cmd+") === -1, "display name has no command glyph word: " + sc.keys);
});
print("SUMMARY failures=" + fails.length);
"#);
    assert_harness(&out, 19);
}

#[test]
fn help_overlay_lists_real_shortcuts_metadata_and_diagnostic_links() {
    let out = run(r#"
var DOM = self.CloseTestDom;
var doc = DOM.createDocument();
var STR = {
  "palette.title": "Command palette",
  "palette.placeholder": "Search",
  "palette.empty": "No matching commands",
  "palette.hint": "Esc closes",
  "help.title": "Help and shortcuts",
  "help.close": "Close",
  "help.shortcuts": "Keyboard shortcuts",
  "help.about": "About this build",
  "help.version": "Version",
  "help.path.workspace": "Workspace",
  "help.path.data": "Data directory",
  "help.diagnostics": "Diagnostics",
  "help.link.general": "Settings - General",
  "help.link.tools": "Settings - Tools",
  "help.link.cli": "CLI terminal (close self-test)",
  "help.palette.note": "In the palette: Up/Down, Enter, Esc",
  "shortcut.palette": "Open the command palette",
  "shortcut.send": "Send the message",
  "shortcut.newline": "Insert a newline",
  "shortcut.help": "Open help and shortcuts",
  "shortcut.close": "Close overlay"
};
function t(k) { return STR[k] !== undefined ? STR[k] : k; }
var fails = [];
function check(cond, name) {
  if (!cond) fails.push(name);
  print((cond ? "PASS " : "FAIL ") + name);
}
var ran = [];
var palette = self.ClosePalette.create({
  document: doc,
  t: t,
  getActions: function () { return []; },
  loadHelpInfo: function (done) {
    done({ version: "3.1.1", platform: "macOS", workspace: "/repo/close-agent", dataDir: "/data/close" });
  },
  helpLinks: [
    { labelKey: "help.link.general", run: function () { ran.push("general"); } },
    { labelKey: "help.link.tools", run: function () { ran.push("tools"); } },
    { labelKey: "help.link.cli", run: function () { ran.push("cli"); } }
  ]
});
function fire(ev) {
  ev.preventDefault = ev.preventDefault || function () { ev.__prevented = true; };
  doc.dispatch("keydown", ev);
  return ev;
}
fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: { tagName: "BODY" } });
check(palette.isHelpOpen(), "? opens the help layer");
check(!palette.elements.helpOverlay.classList.contains("hidden"), "help overlay is visible");

var text = palette.elements.helpPanel.textContent;
var expected = [
  ["Ctrl+K", "Open the command palette"],
  ["Ctrl+Enter", "Send the message"],
  ["Shift+Enter", "Insert a newline"],
  ["?", "Open help and shortcuts"],
  ["Esc", "Close overlay"]
];
var shortcuts = palette.shortcuts();
check(shortcuts.length === 5, "the shortcut table has five entries");
expected.forEach(function (pair, i) {
  check(shortcuts[i].keys === pair[0], "shortcut key " + pair[0]);
  check(text.indexOf(pair[0]) !== -1, "help renders key " + pair[0]);
  check(text.indexOf(pair[1]) !== -1, "help renders description for " + pair[0]);
});
check(text.indexOf("Settings - General") !== -1, "diagnostic link general is rendered");
check(text.indexOf("Settings - Tools") !== -1, "diagnostic link tools is rendered");
check(text.indexOf("CLI terminal (close self-test)") !== -1, "diagnostic link cli is rendered");
check(palette.elements.helpLinks.children.length === 3, "three real diagnostic entries");
check(palette.elements.helpVersion.textContent.indexOf("3.1.1") !== -1, "version is loaded from the backend info");
check(palette.elements.helpVersion.textContent.indexOf("macOS") !== -1, "platform label is shown beside the version");
check(palette.elements.helpWorkspace.textContent === "/repo/close-agent", "workspace path is shown");
check(palette.elements.helpDataDir.textContent === "/data/close", "data directory is shown");
check(text.indexOf("In the palette") !== -1, "palette navigation note is shown");

palette.elements.helpLinks.children[2].click();
check(ran.join(",") === "cli", "clicking a diagnostic link runs its real action");
check(!palette.isHelpOpen(), "clicking a diagnostic link closes the help layer");

fire({ key: "?", ctrlKey: false, metaKey: false, altKey: false, shiftKey: true, target: { tagName: "BODY" } });
check(palette.isHelpOpen(), "help can be reopened");
var esc = fire({ key: "Escape", target: { tagName: "BODY" } });
check(esc.__prevented === true, "Esc is consumed by the help layer");
check(!palette.isHelpOpen(), "Esc closes the help layer");
check(palette.elements.helpOverlay.classList.contains("hidden"), "help overlay is hidden after Esc");
print("SUMMARY failures=" + fails.length);
"#);
    assert_harness(&out, 33);
}

#[test]
fn palette_and_help_are_loaded_served_and_wired_to_real_actions() {
    let html = web("index.html");
    let server = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src").join("server.rs"),
    )
    .expect("server.rs");
    let shell = web("app-shell.js");
    let palette = web("command-palette.js");
    let icons = web("icons.svg");

    assert!(
        html.contains("<script src=\"command-palette.js\"></script>"),
        "index.html must load command-palette.js"
    );
    let palette_at = html.find("command-palette.js").expect("palette script");
    let shell_at = html.find("app-shell.js").expect("shell script");
    assert!(palette_at < shell_at, "command-palette.js must load before app-shell.js");
    assert!(server.contains("path: \"/command-palette.js\""), "asset table must serve /command-palette.js");
    assert!(server.contains("include_str!(\"../web/command-palette.js\")"), "asset source is embedded");

    assert!(html.contains("id=\"palette-btn\""), "top bar needs a visible palette entry");
    assert!(html.contains("id=\"help-btn\""), "top bar needs a visible help entry");
    assert!(html.contains("Ctrl+K"), "the top bar entry must show the Ctrl+K hint");
    assert!(html.contains("data-i18n-title=\"title.palette\""), "palette entry title is translated");
    assert!(html.contains("data-i18n-title=\"title.help\""), "help entry title is translated");
    for id in ["i-search", "i-help"] {
        assert!(html.contains(&format!("symbol id=\"{id}\"")), "inline sprite lacks {id}");
        assert!(icons.contains(&format!("symbol id=\"{id}\"")), "icons.svg lacks {id}");
    }

    // The palette only calls functions the window already has.
    for needle in [
        "paletteOverlayOpen",
        "window.ClosePalette.boot",
        "buildPaletteActions",
        "newSession()",
        "selectSession(s.id)",
        "openSettings()",
        "openSettingsPane(",
        "switchProfile(p.name)",
        "CloseWorkspace.open",
        "CloseWorkspace.setTab(\"files\")",
        "openChangesDrawer()",
        "undoTask(lastTaskId)",
        "openCliTerminal()",
    ] {
        assert!(shell.contains(needle), "app-shell palette wiring lost {needle:?}");
    }
    for id in ["new-session", "session:", "settings", "usage", "switch-model", "profile:", "model-settings", "workspace", "workspace-files", "workspace-settings", "changes", "undo", "help", "terminal"] {
        assert!(shell.contains(&format!("\"{id}")), "palette action {id:?} is missing");
    }
    assert!(shell.contains("help.link.general") && shell.contains("help.link.tools") && shell.contains("help.link.cli"), "help diagnostic links must be wired");

    // The shortcut table is the one the code actually binds.
    for keys in ["Ctrl+K", "Ctrl+Enter", "Shift+Enter", "?", "Esc"] {
        assert!(palette.contains(&format!("keys: \"{keys}\"")) || palette.contains(&format!("key === \"{keys}\"")) || palette.contains(&format!("\"{keys}\"")));
    }
    assert!(palette.contains("e.ctrlKey || e.metaKey"), "palette must accept the platform command key");
    assert!(palette.contains("normalize(key) === \"k\""), "palette must bind the K key");
    assert!(palette.contains("key === \"?\""), "palette must bind ? for help");
    assert!(shell.contains("e.key === \"Enter\" && (e.ctrlKey || e.metaKey)"), "composer send binding drifted");
    assert!(shell.contains("if (paletteOverlayOpen()) return;"), "Escape must stay with the top overlay");

    // v5.3.1: one built-in English dictionary, web/lang/en.json (schema v1).
    let en_dict = web("lang/en.json");
    {
        let block = en_dict.as_str();
        for key in [
            "title.palette", "title.help", "palette.trigger", "palette.title",
            "palette.placeholder", "palette.empty", "palette.hint",
            "palette.session.untitled", "palette.desc.session", "palette.desc.profile",
            "palette.desc.undo", "palette.desc.changes", "palette.desc.help",
            "palette.desc.terminal", "palette.desc.usage", "palette.desc.workspace",
            "palette.desc.workspaceFiles", "palette.desc.workspaceSettings",
            "palette.desc.settings", "palette.desc.modelSettings",
            "palette.group.session", "palette.group.settings", "palette.group.models",
            "palette.group.workspace", "palette.group.changes", "palette.group.help",
            "palette.action.settings", "palette.action.modelSettings",
            "palette.action.workspace", "palette.action.workspaceFiles",
            "palette.action.workspaceSettings", "shortcut.palette", "shortcut.send",
            "shortcut.newline", "shortcut.help", "shortcut.close", "help.title",
            "help.shortcuts", "help.about", "help.version", "help.path.workspace",
            "help.path.data", "help.diagnostics", "help.link.general", "help.link.tools",
            "help.link.cli", "help.palette.note", "help.close",
        ] {
            assert!(
                block.contains(&format!("\"{key}\":")),
                "the built-in English dictionary lacks {key}"
            );
        }
        let parsed: serde_json::Value = serde_json::from_str(block).expect("lang/en.json parses");
        let count = parsed["strings"].as_object().expect("strings object").len();
        assert!(count > 100, "English dictionary parser drift");
    }
}

#[test]
fn help_shortcuts_match_the_live_bindings() {
    let palette = web("command-palette.js");
    let shell = web("app-shell.js");
    // The help table has no invented key: every row is backed by a handler or
    // by the textarea contract pinned in v3.1.1's enter test.
    for (keys, _) in [
        ("Ctrl+K", "palette handler"),
        ("Ctrl+Enter", "composer send"),
        ("Shift+Enter", "textarea newline"),
        ("?", "help handler"),
        ("Esc", "overlay close"),
    ] {
        assert!(palette.contains(&format!("\"{keys}\"")), "SHORTCUTS lost {keys}");
    }
    assert!(palette.contains("if (state.open) {"), "open palette state missing");
    assert!(palette.contains("if (key === \"Escape\" || key === \"Esc\")"), "Escape handler missing");
    assert!(palette.contains("if (key === \"ArrowDown\")"), "ArrowDown handler missing");
    assert!(palette.contains("if (key === \"ArrowUp\")"), "ArrowUp handler missing");
    assert!(palette.contains("if (key === \"Enter\")"), "Enter handler missing");
    assert!(shell.contains("e.key === \"Enter\" && (e.ctrlKey || e.metaKey)"), "send key drifted");
    assert_eq!(
        shell.matches("e.ctrlKey || e.metaKey").count(),
        1,
        "the composer send chord stays bound once"
    );
    assert!(shell.contains("e.isComposing || e.keyCode === 229"), "IME guard drifted");
    // No macOS glyph or platform-specific key name anywhere in the new module.
    for forbidden in ["Command+", "Cmd+", "Meta+", "Super+", "\u{2318}", "\u{2325}", "\u{2303}", "\u{21e7}"] {
        assert!(!palette.contains(forbidden), "command-palette.js contains forbidden {forbidden:?}");
    }
}
