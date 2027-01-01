//! The TUI slash-command registry.
//!
//! One table drives everything the user sees about commands: the `/help`
//! overlay, Tab completion while typing a `/` command, the "did you mean"
//! suggestion on an unknown command, and the usage/error line when an argument
//! is wrong. Every entry here has a real handler in `app.rs`; a command is not
//! listed until its backend exists.

#[derive(Debug, Clone, Copy)]
pub struct SlashCommand {
    /// Primary name without the leading slash.
    pub name: &'static str,
    /// Alternative names, also without the leading slash.
    pub aliases: &'static [&'static str],
    /// Usage line, with the leading slash (e.g. `/load <n|id>`).
    pub usage: &'static str,
    /// One-line description shown by `/help`.
    pub summary: &'static str,
}

/// Every slash command the TUI implements, in the order `/help` lists them.
pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "help",
        aliases: &["h"],
        usage: "/help [command]",
        summary: "Show keys and all slash commands (or one command's usage)",
    },
    SlashCommand {
        name: "new",
        aliases: &[],
        usage: "/new",
        summary: "Start a new conversation",
    },
    SlashCommand {
        name: "clear",
        aliases: &["c"],
        usage: "/clear",
        summary: "Clear the screen (the stored conversation is untouched)",
    },
    SlashCommand {
        name: "sessions",
        aliases: &[],
        usage: "/sessions",
        summary: "Open the conversation list",
    },
    SlashCommand {
        name: "load",
        aliases: &["resume"],
        usage: "/load [n|id]",
        summary: "Open a stored conversation; no argument opens the list",
    },
    SlashCommand {
        name: "save",
        aliases: &[],
        usage: "/save",
        summary: "Show the stored conversation id",
    },
    SlashCommand {
        name: "rename",
        aliases: &[],
        usage: "/rename <title>",
        summary: "Rename the current conversation",
    },
    SlashCommand {
        name: "delete",
        aliases: &[],
        usage: "/delete",
        summary: "Open the list to delete a conversation (press d twice)",
    },
    SlashCommand {
        name: "model",
        aliases: &[],
        usage: "/model [id]",
        summary: "Open settings, or switch model/provider by config id",
    },
    SlashCommand {
        name: "provider",
        aliases: &["providers"],
        usage: "/provider [id]",
        summary: "List configured providers, or switch to one by id",
    },
    SlashCommand {
        name: "settings",
        aliases: &[],
        usage: "/settings",
        summary: "Open the settings sheet (model, sandbox, mode, thinking)",
    },
    SlashCommand {
        name: "think",
        aliases: &["reasoning"],
        usage: "/think [on|off|auto]",
        summary: "Show or set deep thinking for this session",
    },
    SlashCommand {
        name: "effort",
        aliases: &[],
        usage: "/effort [low|medium|high|max]",
        summary: "Show or set reasoning effort",
    },
    SlashCommand {
        name: "plan",
        aliases: &[],
        usage: "/plan [on|off]",
        summary: "Show the stored plan and mode, or switch Plan/Build",
    },
    SlashCommand {
        name: "history",
        aliases: &[],
        usage: "/history [n]",
        summary: "Show the last n messages of this conversation (default 10)",
    },
    SlashCommand {
        name: "search",
        aliases: &[],
        usage: "/search <query>",
        summary: "Search conversation titles and archived messages (FTS5)",
    },
    SlashCommand {
        name: "compact",
        aliases: &[],
        usage: "/compact",
        summary: "Compress older context into a checkpoint now",
    },
    SlashCommand {
        name: "tools",
        aliases: &[],
        usage: "/tools [name]",
        summary: "List registered tools, or show one tool's schema",
    },
    SlashCommand {
        name: "changes",
        aliases: &[],
        usage: "/changes [n]",
        summary: "Show recent file changes recorded in the journal",
    },
    SlashCommand {
        name: "jobs",
        aliases: &[],
        usage: "/jobs [list|all|show <id>|stop <id>]",
        summary: "List background jobs, show a job's log tail, or stop one",
    },
    // v5.3.0: the one-key stop. It cancels the turn in flight, kills the
    // children it started and stops the Atelier mission behind it.
    SlashCommand {
        name: "stop",
        aliases: &[],
        usage: "/stop",
        summary: "Stop the turn in flight and the Atelier mission behind it",
    },
    SlashCommand {
        name: "undo",
        aliases: &[],
        usage: "/undo",
        summary: "Undo the file changes of the last turn in this terminal",
    },
    SlashCommand {
        name: "redo",
        aliases: &[],
        usage: "/redo",
        summary: "Redo the last undone turn",
    },
    SlashCommand {
        name: "export",
        aliases: &[],
        usage: "/export [json|md] [path]",
        summary: "Export the current conversation to a file",
    },
    SlashCommand {
        name: "worktree",
        aliases: &["wt"],
        usage: "/worktree [enter <name> | exit]",
        summary: "Show the session's git worktree, or enter/leave one (nothing is merged)",
    },
    SlashCommand {
        name: "workspace",
        aliases: &[],
        usage: "/workspace",
        summary: "Show the working directory, allowed roots and sandbox mode",
    },
    SlashCommand {
        name: "mcp",
        aliases: &[],
        usage: "/mcp",
        summary: "List configured MCP servers",
    },
    SlashCommand {
        name: "allowlist",
        aliases: &[],
        usage: "/allowlist",
        summary: "List permanently allowed safety rules",
    },
    SlashCommand {
        name: "usage",
        aliases: &[],
        usage: "/usage",
        summary: "Show the local token-usage ledger (today / 7 days / 30 days)",
    },
    SlashCommand {
        name: "doctor",
        aliases: &[],
        usage: "/doctor",
        summary: "Run local diagnostics: config, database, providers, tools, sandbox",
    },
    SlashCommand {
        name: "automation",
        aliases: &["schedules"],
        usage: "/automation",
        summary: "Open the automation panel: schedules, goals, team tasks, workflows, webhooks",
    },
    // v5.3.0 (desktop parity): the three desktop panels the terminal lacked —
    // the Atelier mission drawer, the nine-tab settings overview, and the map
    // from a desktop panel to its terminal command.
    SlashCommand {
        name: "atelier",
        aliases: &["missions"],
        usage: "/atelier",
        summary: "List Atelier missions: status, progress, and how to open one",
    },
    SlashCommand {
        name: "reveal",
        aliases: &[],
        usage: "/reveal",
        summary: "Toggle credential masking in the transcript (hidden by default)",
    },

    SlashCommand {
        name: "config",
        aliases: &["prefs"],
        usage: "/config",
        summary: "Every setting the desktop app shows, grouped and read-only",
    },
    SlashCommand {
        name: "panels",
        aliases: &[],
        usage: "/panels [map]",
        summary: "Open the desktop panels in this terminal (or print the whole map)",
    },
    SlashCommand {
        name: "models",
        aliases: &["model-sheet"],
        usage: "/models [list|add|set|use|remove]",
        summary: "List, add, edit, switch or remove a model profile (writes config.toml)",
    },
    SlashCommand {
        name: "copy",
        aliases: &["clipboard"],
        usage: "/copy [n]",
        summary: "Copy the last answer (or message n) to the system clipboard",
    },
    SlashCommand {
        name: "archive",
        aliases: &["unarchive"],
        usage: "/archive [on|off]",
        summary: "Archive this conversation, or bring it back",
    },
    SlashCommand {
        name: "quit",
        aliases: &["q"],
        usage: "/quit",
        summary: "Quit Close",
    },
    // v3.2 (agent loop parity): followup / steer / inject queues. Placed at
    // the end so the first help page keeps its historical commands visible.
    SlashCommand {
        name: "steer",
        aliases: &[],
        usage: "/steer <text>",
        summary: "Steer the agent: deliver text at the next step boundary",
    },
    SlashCommand {
        name: "language",
        aliases: &["lang"],
        usage: "/language [status | list | export [file] | import <file> [name] | use <name|file> | reset]",
        summary: "Show, export, import, enable or reset the display language dictionary",
    },
    SlashCommand {
        name: "inject",
        aliases: &["in"],
        usage: "/inject <text>",
        summary: "Inject context for the next step (waits for a wake)",
    },
    SlashCommand {
        name: "followup",
        aliases: &["follow"],
        usage: "/followup <text>",
        summary: "Queue a followup prompt for the next turn",
    },
    // v5.3.1: runtime-level Cruise Mode. Toggling it off (or a stop gesture)
    // cancels the round in flight and clears it on the session row.
    SlashCommand {
        name: "cruise",
        aliases: &[],
        usage: "/cruise [on|off|pause|resume|status]",
        summary: "Keep working across rounds; stops when the model finishes, you stop, or a guardrail pauses it",
    },
];

/// Resolve a typed command (with or without the leading slash) including aliases.
pub fn find(typed: &str) -> Option<&'static SlashCommand> {
    let name = typed.trim().trim_start_matches('/');
    if name.is_empty() {
        return None;
    }
    COMMANDS
        .iter()
        .find(|c| c.name == name || c.aliases.iter().any(|a| *a == name))
}

/// Commands matching the first token of a `/` draft. Empty once the user has
/// moved on to arguments (`/load 1`) or stopped typing a slash command.
pub fn suggestions(input: &str) -> Vec<&'static SlashCommand> {
    let trimmed = input.trim_start();
    let Some(rest) = trimmed.strip_prefix('/') else {
        return Vec::new();
    };
    if rest.chars().any(|c| c.is_whitespace()) {
        return Vec::new();
    }
    let prefix = rest.to_ascii_lowercase();
    let mut hits: Vec<&'static SlashCommand> = COMMANDS
        .iter()
        .filter(|c| {
            c.name.starts_with(&prefix)
                || c.aliases.iter().any(|a| a.starts_with(&prefix))
        })
        .collect();
    hits.sort_by(|a, b| a.name.cmp(b.name));
    hits
}

/// Tab completion for the command token. A partial command becomes the first
/// matching command; a complete command name (or alias) is left alone.
pub fn next_completion(input: &str) -> Option<String> {
    let trimmed = input.trim_start();
    if !trimmed.starts_with('/') || trimmed.chars().any(|c| c.is_whitespace()) {
        return None;
    }
    let typed = trimmed.trim_start_matches('/');
    let hits = suggestions(trimmed);
    if hits.is_empty() {
        return None;
    }
    if hits
        .iter()
        .any(|c| c.name == typed || c.aliases.iter().any(|a| *a == typed))
    {
        return None;
    }
    Some(format!("/{}", hits[0].name))
}

fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Best "did you mean" candidate for a mistyped command.
pub fn closest(typed: &str) -> Option<&'static SlashCommand> {
    let name = typed.trim().trim_start_matches('/').to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut best: Option<(usize, &'static SlashCommand)> = None;
    for c in COMMANDS {
        let mut d = distance(&name, c.name);
        for a in c.aliases {
            d = d.min(distance(&name, a));
        }
        if name.len() >= 2 && (c.name.starts_with(&name) || c.aliases.iter().any(|a| a.starts_with(&name))) {
            d = d.min(1);
        }
        if best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, c));
        }
    }
    match best {
        Some((d, c)) if d <= 3 => Some(c),
        _ => None,
    }
}

/// `(usage, summary)` rows for the help overlay and `/help <command>`.
pub fn help_rows() -> Vec<(String, String)> {
    COMMANDS
        .iter()
        .map(|c| (c.usage.to_string(), c.summary.to_string()))
        .collect()
}

/// Plain-text help for one command: usage + summary + aliases.
pub fn help_for(cmd: &SlashCommand) -> String {
    let mut out = format!("{} — {}", cmd.usage, cmd.summary);
    if !cmd.aliases.is_empty() {
        out.push_str(&format!(
            "\nAliases: {}",
            cmd.aliases.iter().map(|a| format!("/{a}")).collect::<Vec<_>>().join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod v32_loop_command_tests {
    use super::*;

    #[test]
    fn queue_commands_are_registered_and_documented() {
        for (name, usage) in [
            ("steer", "/steer <text>"),
            ("inject", "/inject <text>"),
            ("followup", "/followup <text>"),
        ] {
            let cmd = find(name).unwrap_or_else(|| panic!("missing /{name} command"));
            assert_eq!(cmd.usage, usage);
            assert!(!cmd.summary.is_empty());
            assert!(help_rows().iter().any(|(u, _)| u.contains(name)));
        }
        // Aliases resolve to the same entry.
        assert_eq!(find("in").map(|c| c.name), Some("inject"));
        assert_eq!(find("follow").map(|c| c.name), Some("followup"));
    }
}
