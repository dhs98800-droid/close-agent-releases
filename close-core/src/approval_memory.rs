//! Remembered approval decisions — "always allow this command / this tool".
//!
//! WHY THIS MODULE EXISTS
//!
//! The approval card answers ONE call at a time. A task that runs the same
//! build eight times therefore interrupts the user eight times, and that is
//! what makes an agent feel unreliable: every step is a decision the user has
//! to re-make. `permission_rules` already solves that for shell command
//! PREFIXES, but it is configured through the environment and the settings
//! pane, not through the card the user is looking at when they decide.
//!
//! This module is the card-side half: when the user ticks "remember my
//! choice", the decision becomes a LOCAL rule in a small JSON file under the
//! data root, and the intercept gate consults that file BEFORE it builds a
//! card. The next identical call runs without a prompt.
//!
//! THE FOUR INVARIANTS
//!
//! I1  A remembered decision replaces the CARD, never a safety gate. The
//!     sandbox, the path policy and the deny rules are evaluated first; a
//!     remembered "allow" only means "do not ask again".
//! I2  The scope is explicit. A command tool remembers the exact normalised
//!     command; every other tool remembers the tool name. A remembered
//!     "always allow run_shell" would be a hole, so it is never written.
//! I3  A malformed store is an ERROR, never a silent wipe: the user must
//!     never lose the rules they wrote because a file was half-written.
//! I4  Writes are atomic (temp file + rename) and the file is small, so a
//!     crash mid-write cannot leave a table the next launch refuses to read.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Subdirectory of the data root that holds the store.
pub const STORE_DIR_NAME: &str = "approvals";

/// File name of the store inside [`STORE_DIR_NAME`].
pub const STORE_FILE_NAME: &str = "remembered.json";

/// Ceiling on the number of remembered rules. The table is read on every
/// decision, so it must stay small.
pub const MAX_RULES: usize = 500;

/// Ceiling on one rule's value (a command line). Longer than this is a pasted
/// script, not a rule.
pub const MAX_VALUE_CHARS: usize = 500;

/// What the rule applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// One exact command (shell-like tools only).
    Command,
    /// One tool name (every other tool).
    Tool,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Tool => "tool",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "command" => Some(Self::Command),
            "tool" => Some(Self::Tool),
            _ => None,
        }
    }
}

/// What the user decided once and wants to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    /// Run it without asking again.
    Allow,
    /// Refuse it without asking again.
    Deny,
}

impl Choice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" | "approve" | "always" => Some(Self::Allow),
            "deny" | "never" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// One remembered decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The tool the rule is about (the MCP server prefix is part of it).
    pub tool: String,
    /// What the rule applies to.
    pub scope: Scope,
    /// The normalised command, or the tool name for [`Scope::Tool`].
    pub value: String,
    /// What to do without asking.
    pub choice: Choice,
}

impl Rule {
    /// A one-line, English description for a CLI / GUI listing.
    pub fn describe(&self) -> String {
        match (self.scope, self.choice) {
            (Scope::Command, Choice::Allow) => {
                format!("always allow \"{}\" for {}", self.value, self.tool)
            }
            (Scope::Command, Choice::Deny) => {
                format!("always deny \"{}\" for {}", self.value, self.tool)
            }
            (Scope::Tool, Choice::Allow) => format!("always allow {}", self.tool),
            (Scope::Tool, Choice::Deny) => format!("always deny {}", self.tool),
        }
    }
}

/// The store's path under the local data root.
pub fn store_path() -> PathBuf {
    crate::paths::data_root().join(STORE_DIR_NAME).join(STORE_FILE_NAME)
}

/// Read the table. A missing file means "no remembered decisions"; a malformed
/// one is an error (I3).
pub fn load(path: &Path) -> Result<Vec<Rule>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    let items = match value.get("rules") {
        Some(serde_json::Value::Array(items)) => items.clone(),
        Some(serde_json::Value::Null) | None => Vec::new(),
        Some(_) => return Err(format!("{} must hold a rules array", path.display())),
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let tool = item
            .get("tool")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if tool.is_empty() {
            continue;
        }
        let Some(scope) = item
            .get("scope")
            .and_then(|v| v.as_str())
            .and_then(Scope::parse)
        else {
            continue;
        };
        let Some(choice) = item
            .get("choice")
            .and_then(|v| v.as_str())
            .and_then(Choice::parse)
        else {
            continue;
        };
        let value = item
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if value.is_empty() {
            continue;
        }
        out.push(Rule {
            tool,
            scope,
            value,
            choice,
        });
    }
    Ok(out)
}

/// Write the table atomically (I4).
pub fn save(path: &Path, rules: &[Rule]) -> Result<(), String> {
    let mut kept: Vec<Rule> = rules.to_vec();
    kept.sort_by(|a, b| {
        a.tool
            .cmp(&b.tool)
            .then(a.scope.as_str().cmp(b.scope.as_str()))
            .then(a.value.cmp(&b.value))
    });
    kept.dedup_by(|a, b| a.tool == b.tool && a.scope == b.scope && a.value == b.value);
    if kept.len() > MAX_RULES {
        kept.drain(0..kept.len() - MAX_RULES);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create the store directory: {e}"))?;
    }
    let payload = serde_json::json!({ "rules": kept });
    let text =
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{\"rules\":[]}".to_string());
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text.as_bytes())
        .map_err(|e| format!("could not write the store: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace the store: {e}")
    })
}

/// Remember one decision. An existing rule for the same key is replaced.
pub fn remember(
    path: &Path,
    tool: &str,
    scope: Scope,
    value: &str,
    choice: Choice,
) -> Result<(), String> {
    let tool = tool.trim();
    if tool.is_empty() {
        return Err("a remembered decision needs a tool".to_string());
    }
    let value = value.trim();
    if value.is_empty() {
        return Err("a remembered decision needs a value".to_string());
    }
    if value.chars().count() > MAX_VALUE_CHARS {
        return Err(format!(
            "a remembered decision is longer than {MAX_VALUE_CHARS} characters"
        ));
    }
    let mut rules = load(path)?;
    rules.retain(|r| !(r.tool == tool && r.scope == scope && r.value == value));
    rules.push(Rule {
        tool: tool.to_string(),
        scope,
        value: value.to_string(),
        choice,
    });
    save(path, &rules)
}

/// Forget one decision. Returns whether a rule was removed.
pub fn forget(path: &Path, tool: &str, scope: Scope, value: &str) -> Result<bool, String> {
    let tool = tool.trim();
    let value = value.trim();
    let mut rules = load(path)?;
    let before = rules.len();
    rules.retain(|r| !(r.tool == tool && r.scope == scope && r.value == value));
    if rules.len() == before {
        return Ok(false);
    }
    save(path, &rules)?;
    Ok(true)
}

/// Remove every remembered decision.
pub fn clear(path: &Path) -> Result<(), String> {
    save(path, &[])
}

/// The remembered decision that applies to this call, if any.
///
/// The most specific scope wins: a remembered COMMAND beats a remembered TOOL.
/// At equal specificity a refusal beats an approval — a rule the user wrote to
/// stop something must not be overridden by an older "allow".
pub fn lookup(path: &Path, tool: &str, command: Option<&str>) -> Option<Choice> {
    let rules = match load(path) {
        Ok(rules) => rules,
        // An unreadable store must not fail the call; it only means "ask".
        Err(_) => return None,
    };
    let wanted = command.map(crate::permission_rules::normalize_rule);
    let mut tool_choice: Option<Choice> = None;
    let mut command_choice: Option<Choice> = None;
    for rule in rules {
        if rule.tool != tool {
            continue;
        }
        match rule.scope {
            Scope::Tool => {
                if rule.value != tool {
                    continue;
                }
                tool_choice = Some(merge(tool_choice, rule.choice));
            }
            Scope::Command => {
                let Some(wanted) = wanted.as_deref() else {
                    continue;
                };
                if !command_matches(&rule.value, wanted) {
                    continue;
                }
                command_choice = Some(merge(command_choice, rule.choice));
            }
        }
    }
    command_choice.or(tool_choice)
}

/// Does a remembered command rule cover this command?
///
/// EXACT match after normalisation, never a prefix. The permission rule table
/// keeps its hand-written prefix semantics, but a rule created from the
/// approval card is one decision about one command: remembering "cargo test"
/// must not allow "cargo test --workspace", and it must never allow
/// "cargo test && rm -rf x" or any other command that merely starts with the
/// remembered text. Shell metacharacters (; && || | > >> < $( ) backticks) are
/// therefore always part of the compared command, never a suffix that slips
/// past a prefix match.
fn command_matches(rule_value: &str, command: &str) -> bool {
    let rule = crate::permission_rules::normalize_rule(rule_value);
    let command = crate::permission_rules::normalize_rule(command);
    if rule.is_empty() {
        return false;
    }
    command == rule
}

/// A refusal wins over an approval at the same specificity.
fn merge(existing: Option<Choice>, incoming: Choice) -> Choice {
    match existing {
        Some(Choice::Deny) => Choice::Deny,
        _ => incoming,
    }
}

/// The key a "remember my choice" tick would store for this call.
///
/// A shell-like tool remembers the exact normalised command (I2); every other
/// tool remembers the tool name. There is deliberately no "always allow this
/// tool" for a shell: that would allow every command the tool can run.
pub fn key_for(tool: &str, args_json: &str) -> (Scope, String) {
    if let Some(command) = crate::permission_rules::command_of(tool, args_json) {
        let normalized = crate::permission_rules::normalize_rule(&command);
        if !normalized.is_empty() {
            return (Scope::Command, normalized);
        }
    }
    (Scope::Tool, tool.to_string())
}

/// A one-line description of what a key means, for a card or a listing.
pub fn describe_key(tool: &str, scope: Scope, value: &str) -> String {
    match scope {
        Scope::Command => format!("always apply this choice to \"{value}\" ({tool})"),
        Scope::Tool => format!("always apply this choice to every {tool} call"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "close_approval_memory_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(STORE_FILE_NAME)
    }

    #[test]
    fn a_missing_store_means_no_remembered_decisions() {
        let path = temp_store("missing");
        assert!(load(&path).unwrap().is_empty());
        assert_eq!(lookup(&path, "run_shell", Some("cargo test")), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_remembered_command_is_consulted_before_the_card() {
        let path = temp_store("command");
        remember(&path, "run_shell", Scope::Command, "cargo test", Choice::Allow).unwrap();
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test")),
            Some(Choice::Allow)
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo   test")),
            Some(Choice::Allow),
            "the command is normalised before it is compared"
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test --workspace")),
            None,
            "a remembered command is exact: extra arguments must ask again"
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo build")),
            None,
            "a different command must still ask"
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo tester")),
            None,
            "a remembered command never covers a longer word"
        );
        assert_eq!(lookup(&path, "write_file", Some("cargo test")), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// P1 regression: remembering "cargo test" must never allow a command that
    /// merely starts with it, especially one that adds shell operators or a
    /// command substitution that runs another program.
    #[test]
    fn a_remembered_command_never_allows_an_appended_shell_segment() {
        let path = temp_store("bypass_allow");
        remember(&path, "run_shell", Scope::Command, "cargo test", Choice::Allow).unwrap();
        for appended in [
            "cargo test && rm -rf x",
            "cargo test || true",
            "cargo test ; rm -rf x",
            "cargo test | sh",
            "cargo test > out.txt",
            "cargo test >> out.txt",
            "cargo test < in.txt",
            "cargo test $(rm -rf x)",
            "cargo test `rm -rf x`",
            "cargo test --workspace",
            "cargo test -- --nocapture",
        ] {
            assert_eq!(
                lookup(&path, "run_shell", Some(appended)),
                None,
                "a remembered allow must not cover {appended:?}"
            );
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The same bypass with a remembered refusal: an appended segment is a
    /// different command, so the gate must still ask instead of auto-denying.
    #[test]
    fn a_remembered_refusal_never_covers_an_appended_shell_segment() {
        let path = temp_store("bypass_deny");
        remember(&path, "run_shell", Scope::Command, "cargo test", Choice::Deny).unwrap();
        for appended in [
            "cargo test && rm -rf x",
            "cargo test ; rm -rf x",
            "cargo test | sh",
            "cargo test $(rm -rf x)",
            "cargo test `rm -rf x`",
        ] {
            assert_eq!(
                lookup(&path, "run_shell", Some(appended)),
                None,
                "a remembered refusal must not cover {appended:?}"
            );
        }
        // The exact command itself is still refused without a card.
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test")),
            Some(Choice::Deny)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An exact command that genuinely contains shell metacharacters can still
    /// be remembered by its own exact text; only the exact text matches.
    #[test]
    fn metacharacter_commands_match_only_their_exact_text() {
        let path = temp_store("meta_exact");
        remember(
            &path,
            "run_shell",
            Scope::Command,
            "cargo test && cargo clippy",
            Choice::Allow,
        )
        .unwrap();
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test && cargo clippy")),
            Some(Choice::Allow)
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test && cargo clippy && rm -rf x")),
            None
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_remembered_tool_applies_to_every_call_of_that_tool() {
        let path = temp_store("tool");
        remember(&path, "write_file", Scope::Tool, "write_file", Choice::Allow).unwrap();
        assert_eq!(lookup(&path, "write_file", None), Some(Choice::Allow));
        assert_eq!(lookup(&path, "delete_file", None), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_command_scope_wins_over_the_tool_scope() {
        let path = temp_store("scope");
        remember(&path, "run_shell", Scope::Tool, "run_shell", Choice::Allow).unwrap();
        remember(
            &path,
            "run_shell",
            Scope::Command,
            "cargo test",
            Choice::Deny,
        )
        .unwrap();
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test")),
            Some(Choice::Deny),
            "the exact command is the more specific rule"
        );
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo build")),
            Some(Choice::Allow)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_refusal_wins_over_an_approval_at_the_same_scope() {
        let path = temp_store("deny");
        remember(
            &path,
            "run_shell",
            Scope::Command,
            "cargo test",
            Choice::Allow,
        )
        .unwrap();
        remember(
            &path,
            "run_shell",
            Scope::Command,
            "cargo test",
            Choice::Deny,
        )
        .unwrap();
        assert_eq!(
            lookup(&path, "run_shell", Some("cargo test")),
            Some(Choice::Deny),
            "the later refusal replaces the approval for the same key"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn remembering_twice_replaces_the_rule_instead_of_growing_the_table() {
        let path = temp_store("replace");
        remember(&path, "write_file", Scope::Tool, "write_file", Choice::Allow).unwrap();
        remember(&path, "write_file", Scope::Tool, "write_file", Choice::Deny).unwrap();
        let rules = load(&path).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].choice, Choice::Deny);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_forgotten_rule_stops_applying() {
        let path = temp_store("forget");
        remember(&path, "write_file", Scope::Tool, "write_file", Choice::Allow).unwrap();
        assert!(forget(&path, "write_file", Scope::Tool, "write_file").unwrap());
        assert!(!forget(&path, "write_file", Scope::Tool, "write_file").unwrap());
        assert_eq!(lookup(&path, "write_file", None), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_malformed_store_is_an_error_not_a_silent_wipe() {
        let path = temp_store("broken");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load(&path).is_err());
        // A broken store must not make the gate fail the call: it only means
        // "ask the user".
        assert_eq!(lookup(&path, "run_shell", Some("cargo test")), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_key_of_a_shell_call_is_the_command_and_of_others_the_tool() {
        assert_eq!(
            key_for("run_shell", r#"{"command":"cargo   test"}"#),
            (Scope::Command, "cargo test".to_string())
        );
        assert_eq!(
            key_for("write_file", r#"{"path":"a.txt"}"#),
            (Scope::Tool, "write_file".to_string())
        );
        assert_eq!(
            key_for("mcp__github__create_issue", "{}"),
            (Scope::Tool, "mcp__github__create_issue".to_string())
        );
    }

    #[test]
    fn a_rule_is_written_atomically_and_reads_back() {
        let path = temp_store("atomic");
        remember(&path, "run_shell", Scope::Command, "cargo test", Choice::Allow).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("run_shell"));
        assert!(!path.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
