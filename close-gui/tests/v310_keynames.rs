//! v3.0.10: one key, one name, on every platform.
//!
//! The user's rule, verbatim: the key that enters a command has to be special,
//! but it may not be a key the keyboard does not have; macOS and Windows are
//! unified, and everything is written the way Windows writes it.
//!
//! So: no command-key glyph on a Mac, no Mac-only spelling, no invented key
//! name, and no display path that branches on the platform — the two windows
//! must read word for word the same. This test scans the surfaces a user can
//! read (the web app, both Rust front ends, the shared text table, the current
//! docs) and then checks the sentences that name a key.
//!
//! Frozen records are history and are NOT scanned or rewritten: CHANGELOG-*,
//! HANDOFF-*, the archived review prompts, docs/evidence and docs/samples.
//! Test sources are skipped because a guard test legitimately quotes the
//! forbidden character it refuses.

use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("close-gui sits in the repo root")
        .to_path_buf()
}

fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | ".worktrees" | "node_modules" | "archive" | "evidence" | "samples"
            | "novel" | "tests" | "build" | "dist" | ".cargo"
    )
}

fn is_skipped_file(name: &str) -> bool {
    name.starts_with("CHANGELOG")
        || name.starts_with("HANDOFF")
        || name.starts_with("\u{5ba1}\u{67e5}\u{63d0}\u{793a}\u{8bcd}-")
        || name.starts_with("REVIEW-PROMPT-")
        || name == "Cargo.lock"
        || name == "COMMIT.txt"
        || name == "package-lock.json"
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
}

fn wanted_ext(name: &str) -> bool {
    matches!(
        Path::new(name).extension().and_then(|e| e.to_str()),
        Some("rs" | "js" | "md" | "json" | "html" | "toml" | "py" | "sh" | "css")
    )
}

/// Walk the repo and collect every user-readable file, as (path, text).
fn scanned_files() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if !is_skipped_dir(&name) {
                    walk(&path, out);
                }
                continue;
            }
            if is_skipped_file(&name) || !wanted_ext(&name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.len() > 400_000 {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            out.push((path, text));
        }
    }
    let mut out = Vec::new();
    walk(&repo_root(), &mut out);
    assert!(out.len() > 100, "the scan must see the real tree, saw {}", out.len());
    out
}

/// The names that may never stand for a key.
///
/// A glyph is one character; a name is a word plus the way a chord is written
/// next to it, so the Rust Fn trait and the Apple "Command Line Tools" package
/// are not false positives.
const FORBIDDEN_NAMES: &[&str] = &[
    "Cmd+", "Cmd-", "Cmd key", "Command+", "Command key", "Meta+", "Meta key", "Super+",
    "Super key", "Hyper+", "Hyper key", "Compose key", "Fn+", "Fn key",
];

/// macOS-only glyphs: command, option, control, shift.
const FORBIDDEN_GLYPHS: &[char] = &['\u{2318}', '\u{2325}', '\u{2303}', '\u{21e7}'];

fn rel(p: &Path) -> String {
    let root = repo_root();
    p.strip_prefix(&root).unwrap_or(p).display().to_string()
}

/// (1) No macOS glyph, (2) no key name that only one platform has, (3) no
/// lowercase ctrl-x chord in a sentence a user reads.
#[test]
fn no_platform_specific_key_name_survives_in_a_readable_file() {
    let mut bad: Vec<String> = Vec::new();
    for (path, text) in scanned_files() {
        for (i, line) in text.lines().enumerate() {
            for g in FORBIDDEN_GLYPHS {
                if line.contains(*g) {
                    bad.push(format!("{}:{}: glyph {g:?} in {line:?}", rel(&path), i + 1));
                }
            }
            for name in FORBIDDEN_NAMES {
                if line.contains(name) {
                    bad.push(format!("{}:{}: {name:?} in {line:?}", rel(&path), i + 1));
                }
            }
            // ctrl-s is the terminal world's spelling; the product writes Ctrl+S.
            // Shell and Python files are exempt: dpkg-deb --ctrl-tarfile is a
            // command-line flag, not a key.
            let code = matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("rs" | "js" | "md" | "html")
            );
            if code && has_lowercase_chord(line) {
                bad.push(format!("{}:{}: lowercase chord in {line:?}", rel(&path), i + 1));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "one key must have one name on every platform — found {}:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

fn has_lowercase_chord(line: &str) -> bool {
    let bytes = line.as_bytes();
    for i in 0..bytes.len().saturating_sub(5) {
        if bytes[i..].starts_with(b"ctrl-") {
            let next = bytes.get(i + 5).copied().unwrap_or(b' ');
            if next.is_ascii_lowercase() {
                return true;
            }
        }
    }
    false
}

/// (4) The send key: Ctrl+Enter, named in the built-in English dictionary, bound once.
#[test]
fn the_send_key_is_ctrl_enter_in_the_english_catalogue_and_bound_once() {
    let web = repo_root().join("close-gui").join("web");
    let raw = std::fs::read_to_string(web.join("lang/en.json")).expect("lang/en.json");
    let dict: serde_json::Value = serde_json::from_str(&raw).expect("lang/en.json parses");
    let strings = dict["strings"].as_object().expect("strings object");
    let placeholder = strings
        .get("input.placeholder")
        .and_then(|v| v.as_str())
        .expect("the composer placeholder is in the English dictionary");
    assert!(
        placeholder.contains("Ctrl+Enter"),
        "the composer placeholder must name the send key as Ctrl+Enter: {placeholder:?}"
    );
    assert!(
        !placeholder.contains('\u{2318}'),
        "the placeholder may not use a macOS glyph: {placeholder:?}"
    );

    let shell = std::fs::read_to_string(web.join("app-shell.js")).expect("app-shell.js");
    // v3.1.1: the DISPLAY stays the Windows name Ctrl+Enter on both platforms,
    // and Ctrl+Enter still sends; on macOS Command+Enter (metaKey) must send
    // too because that is the key next to the user's thumb.
    assert!(
        shell.contains("e.key === \"Enter\" && (e.ctrlKey || e.metaKey)"),
        "the composer must send on Ctrl+Enter, and on Command+Enter (metaKey) on macOS"
    );
    assert_eq!(
        shell.matches("e.ctrlKey || e.metaKey").count(),
        1,
        "the send chord must be bound once, not in two competing handlers"
    );
    assert!(
        shell.contains("e.isComposing || e.keyCode === 229"),
        "Enter during an IME composition must not submit the message"
    );
    for name in ["index.html", "tool_card.js", "app-tools.js", "app-sessions.js"] {
        let text = std::fs::read_to_string(web.join(name)).unwrap_or_default();
        assert!(!text.contains("metaKey"), "{name} binds the command key");
    }
}

/// (5) No display path branches on the platform.
#[test]
fn nothing_in_the_web_app_branches_its_words_on_the_platform() {
    let web = repo_root().join("close-gui").join("web");
    let Ok(entries) = std::fs::read_dir(&web) else { panic!("no web dir") };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".js") || name.ends_with(".min.js") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        for needle in ["navigator.platform", "navigator.userAgent", "IS_MACOS", "__IS_MAC"] {
            assert!(
                !text.contains(needle),
                "{name} branches on {needle}: the Windows and macOS windows must show the \
                 same words, so there is nothing to branch on"
            );
        }
    }
}

/// (6) The English dictionary writes shortcut tokens in canonical form.
#[test]
fn every_shortcut_message_uses_canonical_tokens() {
    let raw = std::fs::read_to_string(repo_root().join("close-gui/web/lang/en.json"))
        .expect("lang/en.json");
    let dict: serde_json::Value = serde_json::from_str(&raw).expect("lang/en.json parses");
    let strings = dict["strings"].as_object().expect("strings object");
    assert!(
        strings.contains_key("input.placeholder"),
        "the composer placeholder must be in the English dictionary"
    );
    let mut bad: Vec<String> = Vec::new();
    for (key, value) in strings {
        let text = value.as_str().unwrap_or_default();
        let mentions = text.contains("Ctrl+")
            || text.contains("Alt+")
            || text.contains("Shift+")
            || text.contains("Esc");
        if !mentions {
            continue;
        }
        if text.contains("ctrl+") || text.contains("alt+") || text.contains("shift+") {
            bad.push(format!("{key}: lowercase modifier in {text:?}"));
        }
        if shortcut_tokens(text).is_empty() && !text.contains("Esc") {
            bad.push(format!("{key}: shortcut mentioned without a key name in {text:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "shortcut messages must use canonical modifiers and key names:\n{}",
        bad.join("\n")
    );
}

fn shortcut_tokens(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for modifier in ["Ctrl+", "Alt+", "Shift+"] {
        let mut from = 0;
        while let Some(at) = s[from..].find(modifier) {
            let start = from + at + modifier.len();
            let tail: String = s[start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !tail.is_empty() {
                out.push(format!("{modifier}{tail}"));
            }
            from = start;
        }
    }
    if s.contains("Esc") {
        out.push("Esc".to_string());
    }
    out.sort();
    out
}

/// (7) The terminal's own key line names the same keys, in the same words.
#[test]
fn the_terminal_names_its_keys_the_windows_way_too() {
    // v5.3.1: the key line moved into the status bar / help panes; the renderer
    // itself keeps only the rendering primitives.
    let bar = std::fs::read_to_string(repo_root().join("close-cli/src/tui/status_bar.rs"))
        .expect("status_bar.rs");
    assert!(bar.contains("Enter send"), "the status bar lost its send key hint");
    let help = std::fs::read_to_string(repo_root().join("close-cli/src/tui/help.rs"))
        .expect("help.rs");
    assert!(help.contains("Space / Enter"), "the help overlay lost its Space / Enter hint");
    let render = std::fs::read_to_string(repo_root().join("close-cli/src/tui/render.rs"))
        .expect("render.rs");
    for stale in ["\u{23ce} send", "\u{2325}\u{23ce}", "\u{2303}S"] {
        assert!(!render.contains(stale), "the terminal still prints {stale:?}");
    }
}

/// (8) The README teaches the key that actually sends.
#[test]
fn the_readme_teaches_the_key_that_actually_sends() {
    let readme = std::fs::read_to_string(repo_root().join("README.md")).expect("README.md");
    assert!(
        readme.contains("Ctrl+Enter"),
        "the quick start must name the send key, or a new user presses Enter and gets a newline"
    );
    assert!(
        !readme.contains("\u{2192} press Enter."),
        "the quick start used to promise that Enter sends; it does not"
    );
}
