//! The terminal's answer to the desktop app's side panels.
//!
//! The desktop UI has a drawer for Atelier missions, a nine-tab settings
//! sheet and a command palette. The terminal had none of the three: a user
//! who had seen the desktop app opened the terminal and lost the ability to
//! look at their missions, or at any setting they could not reach from the
//! five-row settings sheet.
//!
//! This module renders those panels as text. Text, not a widget, because the
//! transcript is where a command's answer belongs: it scrolls, it can be
//! selected and copied, and it stays in the conversation the way the desktop
//! app's panels do not.
//!
//! Every row fits the width it is given, measured in display columns.

use crate::style;

/// The column width the mission rows align to.
const MISSION_ID_W: usize = 10;
/// The status column width.
const STATUS_W: usize = 8;

/// Fit a string to a column budget, on a word boundary.
fn fit(s: &str, budget: usize) -> String {
    crate::tui::theme::fit_words(s, budget)
}

/// A heading with a count, e.g. `Atelier missions · 2`.
fn head(title: &str, count: Option<usize>) -> String {
    match count {
        Some(n) => format!("{title} · {n}"),
        None => title.to_string(),
    }
}

/// The Atelier mission list -- the terminal's version of the desktop
/// "Atelier missions" drawer.
///
/// Same fields the drawer shows: the id, the status, how many root contracts
/// have landed, the goal, and whether the mission came from the older
/// single-agent mode.
pub fn atelier_lines(width: usize) -> Vec<String> {
    let cards = close_core::atelier::mission_cards();
    let mut out = vec![head("Atelier missions", Some(cards.len()))];
    if cards.is_empty() {
        out.push("  No Atelier missions yet.".to_string());
        out.push("  Start one with: close super \"<goal>\"".to_string());
        return out;
    }
    for c in &cards {
        let id = fit(&c.mission_id, MISSION_ID_W);
        let status = fit(&c.status, STATUS_W);
        let progress = format!("{}/{}", c.roots_landed, c.roots);
        let tail = if c.legacy {
            "  [legacy]".to_string()
        } else if !c.item_id.is_empty() {
            format!("  [item {}]", c.item_id)
        } else {
            String::new()
        };
        // id, status, progress, goal, tag -- the fixed columns come first so
        // the list reads as a table without a header row.
        let used = 2 + MISSION_ID_W + 2 + STATUS_W + 2 + progress.len() + 2 + tail.len();
        let room = width.saturating_sub(used).max(12);
        out.push(format!(
            "  {id:<MISSION_ID_W$}  {status:<STATUS_W$}  {progress}  {}{tail}",
            fit(&c.goal, room)
        ));
    }
    out.push(String::new());
    for line in wrap_note(
        "close mission show <id> · close mission dag <id> · close mission stop <id>",
        width,
    ) {
        out.push(format!("  {line}"));
    }
    out
}

/// The settings overview -- the terminal's version of the desktop settings
/// drawer.
///
/// The drawer has nine tabs; the terminal sheet edits five settings and says
/// where the rest live. This is the other half: every setting the desktop
/// pane can show, in the same four groups, read-only, so "where is that
/// option" has an answer in the terminal too.
///
/// `pairs` is [`crate::parity::settings_pairs`] -- the one list the CLI's
/// `close settings show` prints, so the two can never disagree.
pub fn config_lines(pairs: &[(&'static str, String)], width: usize) -> Vec<String> {
    // The groups mirror the desktop drawer's tabs: what the model is, what
    // is allowed, what the interface looks like, and what leaves the machine.
    const GROUPS: &[(&str, &[&str])] = &[
        (
            "Model",
            &[
                "model",
                "profile",
                "base-url",
                "api-key",
                "wire",
                "context",
                "max-tokens",
                "vision",
                "video",
                "audio",
                "thinking",
                "effort",
            ],
        ),
        (
            "Safety",
            &[
                "sandbox",
                "intercept",
                "autonomy",
                "trust-mode",
                "approval-policy",
                "approval-timeout",
                "judge-enabled",
                "judge-timeout-ms",
                "max-turn-secs",
                "confirm-timeout",
                "allowlist",
                "allowed-dirs",
            ],
        ),
        (
            "General",
            &[
                "theme",
                "sounds",
                "todo-fab",
                "workspace",
                "max-steps",
                "python-path",
                "cap-cloud",
                "cap-local",
            ],
        ),
        (
            "Network and updates",
            &[
                "net-mode",
                "net-allow",
                "search-endpoint",
                "search-provider",
                "search-key",
                "search-url",
                "search-endpoints",
                "auto-update",
                "update-check-hours",
                "update-source",
                "update-pubkey",
            ],
        ),
    ];

    let mut out = vec![head("settings", Some(pairs.len()))];
    let mut shown: Vec<&str> = Vec::new();
    // The key column grows to fit the longest key, capped so a stray long
    // name cannot eat the value column.
    let key_w = pairs
        .iter()
        .map(|(k, _)| k.len())
        .max()
        .unwrap_or(0)
        .clamp(14, 22);
    for (title, keys) in GROUPS {
        out.push(String::new());
        out.push(format!("  {title}"));
        for key in keys.iter() {
            if let Some((_, value)) = pairs.iter().find(|(k, _)| k == key) {
                out.push(format!(
                    "    {:<key_w$}  {}",
                    fit(key, key_w),
                    fit(value, width.saturating_sub(key_w + 6))
                ));
                shown.push(key);
            }
        }
    }
    // A setting that is in the list but not in a group above is still shown:
    // the overview must never be less complete than the data behind it.
    let rest: Vec<&(&'static str, String)> =
        pairs.iter().filter(|(k, _)| !shown.contains(k)).collect();
    if !rest.is_empty() {
        out.push(String::new());
        out.push("  Other".to_string());
        for (key, value) in rest {
            out.push(format!(
                "    {:<key_w$}  {}",
                fit(key, key_w),
                fit(value, width.saturating_sub(key_w + 6))
            ));
        }
    }
    out.push(String::new());
    for line in wrap_note(
        "close settings set <key> <value> writes the same config.toml the desktop app writes",
        width,
    ) {
        out.push(format!("  {line}"));
    }
    out
}

/// A hint wrapped to the width, indented two columns.
fn wrap_note(text: &str, width: usize) -> Vec<String> {
    style::wrap_cols(text, width.saturating_sub(2).max(12))
}

/// One desktop panel and the terminal command that opens it.
///
/// `runnable` is `Some` when the terminal can open the panel on its own;
/// `None` means the panel is reachable only through a CLI verb, and the row
/// says which one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PanelEntry {
    pub panel: &'static str,
    pub commands: &'static str,
    pub runnable: Option<&'static str>,
}

/// Every desktop panel and where it lives in the terminal.
///
/// v5.3.1: this table is the DATA behind `/panels`. The overlay walks it and
/// runs the command, and the printed map reads the same table, so the two can
/// never drift apart.
pub fn panel_entries() -> Vec<PanelEntry> {
    vec![
        PanelEntry { panel: "Sessions", commands: "/sessions · /load · /rename · /delete · /export", runnable: Some("/sessions") },
        PanelEntry { panel: "Settings", commands: "/config · /settings", runnable: Some("/settings") },
        PanelEntry { panel: "Models", commands: "/models · /model <id>", runnable: Some("/models") },
        PanelEntry { panel: "Providers", commands: "/provider [id]", runnable: Some("/provider") },
        PanelEntry { panel: "Missions", commands: "/atelier · close mission", runnable: Some("/atelier") },
        PanelEntry { panel: "Automation", commands: "/automation", runnable: Some("/automation") },
        PanelEntry { panel: "Usage", commands: "/usage", runnable: Some("/usage") },
        PanelEntry { panel: "Changes", commands: "/changes", runnable: Some("/changes") },
        PanelEntry { panel: "Undo", commands: "/undo · /redo", runnable: Some("/undo") },
        PanelEntry { panel: "Jobs", commands: "/jobs", runnable: Some("/jobs") },
        PanelEntry { panel: "Tools", commands: "/tools [name]", runnable: Some("/tools") },
        PanelEntry { panel: "MCP servers", commands: "/mcp", runnable: Some("/mcp") },
        PanelEntry { panel: "Allowlist", commands: "/allowlist", runnable: Some("/allowlist") },
        PanelEntry { panel: "Workspace", commands: "/workspace", runnable: Some("/workspace") },
        PanelEntry { panel: "Search", commands: "/search <query>", runnable: Some("/search") },
        PanelEntry { panel: "History", commands: "/history [n]", runnable: Some("/history") },
        PanelEntry { panel: "Compact", commands: "/compact", runnable: Some("/compact") },
        PanelEntry { panel: "Doctor", commands: "/doctor", runnable: Some("/doctor") },
        PanelEntry { panel: "Queue control", commands: "/steer · /inject · /followup", runnable: Some("/steer") },
        PanelEntry { panel: "Memory", commands: "close memory list|add|search|remove", runnable: None },
        PanelEntry { panel: "Advisor", commands: "close advisor status|ask|use|off|on", runnable: None },
        PanelEntry { panel: "Image generation", commands: "close image show|set|test", runnable: None },
        PanelEntry { panel: "Services", commands: "close services", runnable: None },
        PanelEntry { panel: "Plugins", commands: "close plugin list", runnable: None },
        PanelEntry { panel: "Network policy", commands: "close net status|egress", runnable: None },
        PanelEntry { panel: "Keychain", commands: "close auth status|migrate|retry", runnable: None },
        PanelEntry { panel: "Update", commands: "close update status|download|install", runnable: None },
        PanelEntry { panel: "Deliverables", commands: "close session deliverables <id>", runnable: None },
        PanelEntry { panel: "Session log", commands: "close session log|telemetry|replay|recover", runnable: None },
    ]
}

/// Where each desktop panel lives in the terminal.
///
/// The parity contract in one screen: the user who knows the desktop app can
/// find the terminal equivalent without reading documentation, and the
/// auditor can see at a glance what is and is not reachable.
pub fn panels_lines() -> Vec<String> {
    let rows = panel_entries();
    let label_w = 18usize;
    let mut out = vec![head("Where each desktop panel lives here", None)];
    for entry in &rows {
        out.push(format!(
            "  {:<label_w$}  {command}",
            fit(entry.panel, label_w),
            command = entry.commands
        ));
    }
    out.push(String::new());
    for line in wrap_note(
        "Anything not listed here is desktop-only: a browser pane, a canvas or a file picker has no terminal equivalent. The list is kept in step with the parity table in the docs.",
        78,
    ) {
        out.push(format!("  {line}"));
    }
    out
}

/// Join lines into the text of one system message.
#[allow(dead_code)] // used by app.rs; some test harnesses include this module without it
pub fn block(lines: &[String]) -> String {
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_atelier_panel_always_says_something() {
        let lines = atelier_lines(80);
        assert!(lines[0].starts_with("Atelier missions"), "{lines:?}");
        assert!(lines.len() >= 2, "{lines:?}");
    }

    #[test]
    fn the_settings_overview_shows_every_key_it_is_given() {
        let pairs: Vec<(&'static str, String)> = vec![
            ("model", "deepseek-chat".to_string()),
            ("sandbox", "workspace".to_string()),
            ("theme", "auto".to_string()),
            ("net-mode", "log".to_string()),
            ("a-key-nobody-grouped", "x".to_string()),
        ];
        let lines = config_lines(&pairs, 80);
        let all = lines.join("\n");
        for (k, _) in &pairs {
            assert!(all.contains(*k), "the overview dropped {k}: {all}");
        }
        assert!(all.contains("Model"), "{all}");
        assert!(all.contains("Safety"), "{all}");
        assert!(
            all.contains("Other"),
            "the ungrouped key gets a section: {all}"
        );
    }

    #[test]
    fn every_panel_row_fits_its_width() {
        for width in [40usize, 60, 80] {
            for line in config_lines(
                &[(
                    "model",
                    "a-very-long-model-name-that-keeps-going".to_string(),
                )],
                width,
            ) {
                assert!(
                    style::display_width(&line) <= width,
                    "a {width}-column overview overflowed: {line:?}"
                );
            }
        }
    }

    #[test]
    fn the_panel_map_names_the_major_desktop_panels() {
        let all = panels_lines().join("\n");
        for panel in [
            "Sessions",
            "Settings",
            "Missions",
            "Automation",
            "Usage",
            "Tools",
        ] {
            assert!(
                all.contains(panel),
                "{panel} is missing from the map: {all}"
            );
        }
        assert!(all.contains("/atelier"), "{all}");
        assert!(all.contains("/config"), "{all}");
    }
}
