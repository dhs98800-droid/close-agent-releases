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
        || name.starts_with("审查提示词-")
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

/// (4) The send key: Ctrl+Enter, named in both languages, bound once.
#[test]
fn the_send_key_is_ctrl_enter_in_both_languages_and_bound_once() {
    let web = repo_root().join("close-gui").join("web");
    let core = std::fs::read_to_string(web.join("i18n-core.js")).expect("i18n-core.js");
    let mut placeholders = 0;
    for line in core.lines() {
        let t = line.trim();
        if !t.starts_with("\"input.placeholder\"") {
            continue;
        }
        placeholders += 1;
        assert!(
            t.contains("Ctrl+Enter"),
            "the composer placeholder must name the send key as Ctrl+Enter: {t:?}"
        );
        assert!(
            !t.contains('\u{2318}'),
            "the placeholder may not use a macOS glyph: {t:?}"
        );
    }
    assert_eq!(placeholders, 2, "one placeholder per language");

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

/// (6) Both languages write the same shortcut token in the same message.
#[test]
fn every_translated_message_carries_the_same_shortcut_tokens() {
    let core = std::fs::read_to_string(repo_root().join("close-gui/web/i18n-core.js"))
        .expect("app-core.js");
    // "key": "value", — the dictionary is one entry per line, en block first.
    let mut dict: Vec<(String, Vec<String>)> = Vec::new();
    for line in core.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix('"') else { continue };
        let Some(end) = rest.find("\":") else { continue };
        let key = rest[..end].to_string();
        // rest is  key": "value",  — skip the closing quote and the colon, then
        // take the quoted value.
        let after_colon = &rest[end + 2..];
        let Some(open) = after_colon.find('"') else { continue };
        let vstart = end + 2 + open + 1;
        let Some(close) = rest[vstart..].find('"') else { continue };
        let value = rest[vstart..vstart + close].to_string();
        if !value.contains("Ctrl+")
            && !value.contains("Alt+")
            && !value.contains("Shift+")
            && !value.contains("Esc")
        {
            continue;
        }
        match dict.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(value),
            None => dict.push((key, vec![value])),
        }
    }
    assert!(
        dict.iter().any(|(k, _)| k == "input.placeholder"),
        "the composer placeholder must be one of them: {:?}",
        dict.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>()
    );
    let mut bad: Vec<String> = Vec::new();
    for (key, values) in &dict {
        assert_eq!(values.len(), 2, "{key}: every message needs both languages");
        let a = shortcut_tokens(&values[0]);
        let b = shortcut_tokens(&values[1]);
        if a != b {
            bad.push(format!("{key}: en {a:?} vs zh {b:?}"));
        }
    }
    assert!(
        bad.is_empty(),
        "the two languages must name the same keys:\n{}",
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
    let render = std::fs::read_to_string(repo_root().join("close-cli/src/tui/render.rs"))
        .expect("render.rs");
    for line in [
        "Enter send \u{b7} Alt+Enter newline \u{b7} Esc cancel",
        "Space / Enter",
        "alias: Ctrl+S",
        "alias: Ctrl+G",
    ] {
        assert!(render.contains(line), "the terminal key line lost {line:?}");
    }
    for stale in ["\u{23ce} send", "\u{2325}\u{23ce}", "\u{2303}S", "ctrl-n"] {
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
