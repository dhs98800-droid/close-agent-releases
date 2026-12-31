//! CLI/TUI display strings — English only.
//!
//! Product decision for 5.0.0: the GUI stays multilingual, but the terminal
//! front end must be English-only. The `Lang` variants remain as inert API
//! shells for source compatibility: `detect` always resolves to `Lang::En`,
//! and every lookup returns the English string regardless of the caller's
//! locale, so `CLOSE_LANG=zh_CN`, `LC_ALL=ja_JP.UTF-8` or `LANG=de_DE`
//! can never make the CLI or TUI print a non-English word. Only English
//! strings live in this table; the other locale columns were removed.

#![allow(clippy::manual_range_contains)]

/// Locale handle. Every variant resolves to the same English catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
    Zh,
    Ja,
    Ko,
    De,
    Fr,
    Es,
    Pt,
    Ru,
}

impl Lang {
    pub const ALL: [Lang; 9] = [
        Lang::En,
        Lang::Zh,
        Lang::Ja,
        Lang::Ko,
        Lang::De,
        Lang::Fr,
        Lang::Es,
        Lang::Pt,
        Lang::Ru,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Zh => "zh",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::De => "de",
            Lang::Fr => "fr",
            Lang::Es => "es",
            Lang::Pt => "pt",
            Lang::Ru => "ru",
        }
    }

    /// Recognise a locale code. Recognition does not select a translation:
    /// the CLI catalogue has no non-English cell.
    pub fn from_code(code: &str) -> Option<Lang> {
        let head = code
            .trim()
            .to_lowercase()
            .replace('_', "-")
            .split(['-', '.', '@'])
            .next()
            .unwrap_or("")
            .to_string();
        Lang::ALL.iter().copied().find(|l| l.code() == head)
    }

    /// Parse an environment locale. Always English: the terminal is English-only.
    pub fn parse_locale(_raw: &str) -> Lang {
        Lang::En
    }

    /// Kept for source compatibility. The English catalogue carries no CJK.
    pub fn is_cjk(self) -> bool {
        false
    }

    /// Position of the locale code in the historical manifest order.
    pub fn index(self) -> usize {
        match self {
            Lang::En => 0,
            Lang::Zh => 1,
            Lang::Ja => 2,
            Lang::Ko => 3,
            Lang::De => 4,
            Lang::Fr => 5,
            Lang::Es => 6,
            Lang::Pt => 7,
            Lang::Ru => 8,
        }
    }

    /// The tool-row template table to read (close-core/data/tool-text.json).
    /// Always the English table now.
    pub fn tool_table(self) -> &'static str {
        "en"
    }
}

/// Detect the display locale. Always English, regardless of CLOSE_LANG or the
/// POSIX locale variables.
pub fn detect() -> Lang {
    Lang::En
}

/// Same as `detect` with an injectable lookup, for tests. Always English.
pub fn detect_with<F: Fn(&str) -> Option<String>>(_get: F) -> Lang {
    Lang::En
}

/// One English display string.
pub struct Entry {
    pub key: &'static str,
    pub en: &'static str,
}

macro_rules! entry {
    ($key:literal, $en:literal) => {
        Entry {
            key: $key,
            en: $en,
        }
    };
}

/// Every terminal/CLI string. English only; no other locale columns exist.
pub static TABLE: &[Entry] = &[
    // ---- CLI refusal (bare `close` without a TTY) ----
    entry!("cli.noSubcommand", "close: no subcommand"),
    entry!("cli.helpHint", "close --help            list every command"),
    entry!(
        "cli.tuiHint",
        "run `close` in a terminal for the interactive interface"
    ),
    // ---- TUI: plan strip & diff ----
    entry!("tui.plan", "Plan"),
    entry!("tui.plan.expand", " · Enter/e to expand"),
    entry!("tui.plan.collapse", " · Enter/e to collapse"),
    entry!("tui.plan.more", "… {n} more"),
    entry!("tui.diff.more", "… {n} more lines"),
    // ---- TUI: run receipts (same semantics as tool-text.json sum.*/dur.*) ----
    entry!("sum.think", "{n} thoughts"),
    entry!("sum.run", "ran {n} commands"),
    entry!("sum.read", "viewed {n} files"),
    entry!("sum.write", "edited {n} files"),
    entry!("sum.search", "{n} searches"),
    entry!("sum.other", "{n} other"),
    entry!("sum.join", ", "),
    entry!("dur.sec", "{s}s"),
    entry!("dur.min", "{m}m {s}s"),
    entry!("turn.total", "{d} total"),
    // ---- TUI: status & footer ----
    entry!("tui.status.stopped", "Stopped"),
    entry!("tui.status.responding", "Responding"),
    entry!("tui.status.working", "Working"),
    entry!("tui.ready.hint", "press i to type"),
    entry!("tui.receipt.expand", "  Space expand"),
    entry!("tui.receipt.collapse", "  Space collapse"),
    entry!("tui.footer.filter.clear", "  Esc clear"),
    // ---- TUI: live fold summary ----
    entry!("tui.fold.thinking", "Thinking"),
    entry!("tui.fold.reading", "Reading {name}"),
    entry!("tui.fold.reading.generic", "Reading files"),
    entry!("tui.fold.editing", "Editing {name}"),
    entry!("tui.fold.editing.generic", "Editing files"),
    entry!("tui.fold.running", "Running {cmd}"),
    entry!("tui.fold.running.generic", "Running a command"),
    entry!("tui.fold.searching", "Searching {q}"),
    entry!("tui.fold.searching.generic", "Searching files"),
    entry!("tui.fold.calling", "Calling {tool}"),
    entry!("tui.fold.working", "Working"),
    entry!("tui.fold.edited", "Edited {n} files"),
    entry!("tui.fold.thought", "Thought {n} times"),
    entry!("tui.fold.viewed", "Viewed {n} files"),
    entry!("tui.fold.ran", "Ran {n} commands"),
    entry!("tui.fold.searched", "Searched {n} times"),
    entry!("tui.fold.other", "{n} other tools"),
    // ---- TUI: ask / approval cards ----
    entry!("tui.ask.header", "Question 1/1"),
    entry!("tui.ask.unanswered", " (1 unanswered)"),
    entry!("tui.ask.type", "Type your answer"),
    entry!("tui.ask.hint.free", "  Enter submit answer · Ctrl+C interrupt"),
    entry!("tui.ask.hint.options", "  Enter submit answer · ↑ ↓ choose · Esc interrupt"),
    entry!("tui.approval.title", "Approval needed"),
    entry!("tui.approval.tool", "  tool  "),
    entry!("tui.approval.hint", "  y approve · n deny · Esc deny · Ctrl+C cancel the turn"),
    entry!("tui.approval.approved_running", "Allowed — running…"),
    entry!("tui.approval.denied_now", "Denied · the model has been told"),
    entry!("tui.approval.timeout", "Timed out"),
    entry!("tui.approval.cancelled", "Cancelled"),
    entry!("tui.approval.unavailable", "No interface to ask — denied"),
    // ---- TUI: overlays ----
    entry!("tui.picker.title", "Conversations"),
    entry!("tui.picker.empty", "  no conversations yet"),
    entry!("tui.picker.hint", "  Enter open · n new · d delete · Esc close"),
    entry!("tui.picker.confirm_delete", "  press d again to delete '{t}'"),
    entry!("tui.settings.title", "Settings"),
    entry!("tui.settings.hint", "  Enter change · Esc close · providers & allowlists: change in the app"),
    entry!("tui.help.keys", "Keys"),
    entry!("tui.help.commands", "Commands"),
    // ---- Automation panel ----
    entry!("automation.title", "Automation"),
    entry!("automation.subtitle", "schedules, goals, team tasks, workflows, webhooks"),
    entry!("automation.empty", "no schedules, goals, team tasks, workflows or webhook rules yet"),
    entry!("automation.keys", "  j/k move · p/Enter pause/resume/claim/complete/toggle · d delete · r refresh · Esc close"),
    entry!("automation.keys.confirm", "  Press d again to delete · Esc cancel"),
    entry!("automation.schedules", "Schedules"),
    entry!("automation.goals", "Goal"),
    entry!("automation.team", "Team"),
    entry!("automation.webhooks", "Webhooks"),
    entry!("automation.workflows", "Workflows"),
    entry!("automation.unread", "unread"),
    entry!("automation.hint", "Run `close automation <section>` to list; `close <command> --help` for details."),
    entry!("auto.title", "Automation"),
    entry!("auto.empty", "  no schedules, goals, team tasks, workflows or webhook rules yet"),
    entry!("auto.hint", "  j/k move · p/Enter pause/resume/claim/complete/toggle · d delete · r refresh · Esc close"),
    entry!("auto.confirmDelete", "  Press d again to delete · Esc cancel"),
];

/// Raw English translation for `key`. The `lang` parameter is ignored: the
/// terminal is English-only. Returns `None` only for an unknown key.
pub fn lookup(_lang: Lang, key: &str) -> Option<&'static str> {
    TABLE.iter().find(|e| e.key == key).map(|e| e.en)
}

/// Translate `key`; an unknown key returns the key itself so a missing entry is
/// visible in tests instead of rendering a blank line.
pub fn t(lang: Lang, key: &'static str) -> &'static str {
    lookup(lang, key).unwrap_or(key)
}

/// Fill `{name}` placeholders. Unknown placeholders stay visible (like
/// close-core's tool_text::fill) so a missing variable can never vanish.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        match vars.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Translate and fill placeholders. Always the English string.
pub fn tf(lang: Lang, key: &str, vars: &[(&str, &str)]) -> String {
    match lookup(lang, key) {
        Some(tmpl) => fill(tmpl, vars),
        None => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[close + 1..];
        }
        out
    }

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            let u = c as u32;
            (0x3040..=0x30FF).contains(&u)
                || (0x3400..=0x4DBF).contains(&u)
                || (0x4E00..=0x9FFF).contains(&u)
                || (0xAC00..=0xD7AF).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
        })
    }

    #[test]
    fn tui_i18n_keys_are_unique_and_every_key_has_english_text() {
        let mut keys = BTreeSet::new();
        for e in TABLE {
            assert!(keys.insert(e.key), "duplicate i18n key {}", e.key);
            assert!(!e.en.trim().is_empty(), "{} has no English text", e.key);
        }
        assert!(TABLE.len() >= 70, "terminal English catalogue shrank: {}", TABLE.len());
        for key in ["tui.plan", "tui.picker.title", "tui.status.stopped", "automation.title"] {
            assert!(lookup(Lang::En, key).is_some(), "missing key {key}");
        }
    }

    #[test]
    fn tui_i18n_table_and_lookups_are_english_only_for_every_language() {
        for e in TABLE {
            assert!(
                !has_cjk(e.en),
                "English table leaked CJK in {}: {:?}",
                e.key,
                e.en
            );
            assert!(
                e.en.is_ascii() || !has_cjk(e.en),
                "non-ASCII non-English text in {}: {:?}",
                e.key,
                e.en
            );
        }
        for l in Lang::ALL {
            for e in TABLE {
                assert_eq!(
                    t(l, e.key),
                    e.en,
                    "locale {} must resolve {} to English",
                    l.code(),
                    e.key
                );
            }
            assert_eq!(t(l, "tui.plan"), "Plan");
            assert_eq!(tf(l, "tui.plan.more", &[("n", "8")]), "… 8 more");
            assert_eq!(tf(l, "sum.read", &[("n", "2")]), "viewed 2 files");
            assert_eq!(tf(l, "tui.fold.edited", &[("n", "14")]), "Edited 14 files");
            assert_eq!(
                t(l, "tui.approval.denied_now"),
                "Denied · the model has been told"
            );
        }
        for e in TABLE {
            assert!(!has_cjk(t(Lang::Zh, e.key)), "{} returned CJK for Zh", e.key);
            assert!(!has_cjk(t(Lang::Ja, e.key)), "{} returned CJK for Ja", e.key);
        }
    }

    #[test]
    fn tui_i18n_detection_always_resolves_to_english() {
        let get_zh = |name: &str| -> Option<String> {
            match name {
                "CLOSE_LANG" => Some("zh_CN.UTF-8".into()),
                "LC_ALL" => Some("ja_JP.UTF-8".into()),
                "LANG" => Some("de_DE.UTF-8".into()),
                _ => None,
            }
        };
        assert_eq!(detect_with(get_zh), Lang::En);
        assert_eq!(detect(), Lang::En);
        for l in Lang::ALL {
            assert_eq!(Lang::parse_locale(l.code()), Lang::En);
            assert_eq!(l.tool_table(), "en");
            assert_eq!(
                detect_with(|name| if name == "CLOSE_LANG" {
                    Some(l.code().to_string())
                } else {
                    None
                }),
                Lang::En
            );
        }
        assert_eq!(Lang::parse_locale("zh_CN.UTF-8"), Lang::En);
        assert_eq!(Lang::parse_locale("ja-JP"), Lang::En);
        assert_eq!(Lang::parse_locale("pt_BR"), Lang::En);
        assert_eq!(Lang::parse_locale("C"), Lang::En);
        assert_eq!(Lang::parse_locale("POSIX"), Lang::En);
    }

    #[test]
    fn placeholders_are_balanced_in_every_english_template() {
        for e in TABLE {
            let opened = e.en.matches('{').count();
            let closed = e.en.matches('}').count();
            assert_eq!(opened, closed, "unbalanced placeholders in {}", e.key);
            let _ = placeholders(e.en);
        }
    }

    #[test]
    fn fill_expands_known_placeholders_and_keeps_unknown_ones() {
        assert_eq!(fill("a {x} b {y}", &[("x", "1")]), "a 1 b {y}");
        assert_eq!(fill("bad {open", &[("open", "1")]), "bad {open");
        assert_eq!(tf(Lang::En, "sum.read", &[("n", "5")]), "viewed 5 files");
        assert_eq!(tf(Lang::Zh, "sum.read", &[("n", "5")]), "viewed 5 files");
        assert_eq!(tf(Lang::En, "missing.key", &[]), "missing.key");
    }
}
