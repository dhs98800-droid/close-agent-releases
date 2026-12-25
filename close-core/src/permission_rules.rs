//! v2.0 -- the command rule table.
//!
//! The approval card answers ONE call at a time. A task that runs cargo test
//! eight times therefore interrupts the user eight times, and that is what makes
//! an agent feel unreliable: every step is a decision the user has to re-make.
//! This module is the missing middle -- a prefix rule table, so a class of
//! command is decided ONCE.
//!
//! Rules come from the environment so a profile can set them without a schema
//! migration:
//!
//! CLOSE_PERMISSION_ALLOW and CLOSE_PERMISSION_DENY each take one ;-separated
//! list of command prefixes, for example:
//!   allow: cargo test ; cargo build ; npm run build ; pytest
//!   deny:  rm -rf ; git push --force ; curl
//!
//! DENY always wins over ALLOW. Anything not matched stays Ask, so the default
//! (no environment configured) is exactly today's behaviour.

use std::sync::OnceLock;

/// What the rule table says about one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Matched an allow rule: run it without a card.
    Allow,
    /// Matched a deny rule: refuse without a card.
    Deny,
    /// No rule matched: ask the user (the safe default).
    Ask,
}

#[derive(Debug, Default, Clone)]
pub struct Rules {
    allow: Vec<String>,
    deny: Vec<String>,
}

/// Trim, drop empties, and collapse internal whitespace so that a command typed
/// with extra spaces matches the same rule.
fn normalise(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_list(raw: Option<String>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(';')
        .map(normalise)
        .filter(|s| !s.is_empty())
        .collect()
}

impl Rules {
    pub fn new(allow: Vec<String>, deny: Vec<String>) -> Self {
        Self { allow, deny }
    }

    pub fn from_env() -> Self {
        static CACHE: OnceLock<Rules> = OnceLock::new();
        CACHE
            .get_or_init(|| {
                Rules::new(
                    split_list(std::env::var("CLOSE_PERMISSION_ALLOW").ok()),
                    split_list(std::env::var("CLOSE_PERMISSION_DENY").ok()),
                )
            })
            .clone()
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    /// Configured allow prefixes (for diagnostics / the CLI guard view).
    pub fn allow_rules(&self) -> &[String] {
        &self.allow
    }

    /// Configured deny prefixes (for diagnostics / the CLI guard view).
    pub fn deny_rules(&self) -> &[String] {
        &self.deny
    }

    /// Decide one shell command.
    ///
    /// Matching is on the normalised PREFIX at a word boundary, so a rule of
    /// cargo test matches "cargo test --workspace" but never "cargo tester".
    pub fn decide(&self, command: &str) -> Verdict {
        let cmd = normalise(command);
        if cmd.is_empty() {
            return Verdict::Ask;
        }
        let hits = |text: &str, rule: &str| -> bool {
            text == rule
                || (text.starts_with(rule)
                    && text[rule.len()..].starts_with(|c: char| c.is_whitespace()))
        };
        // P2-59: a rule is a prefix of ONE simple command, not of the whole
        // line. `cargo test && rm -rf ~` starts with the allowed prefix but the
        // second segment is not cargo test; a deny rule for `rm -rf` also
        // missed it. Split with the shell-aware parser the approval layer
        // already uses; a command the parser cannot model is never an Allow.
        let parser = crate::exec_policy::Policy::new(Vec::new());
        let segments: Option<Vec<String>> = match parser.decide(&cmd) {
            Ok(segs) if !segs.is_empty() => Some(segs.iter().map(|s| normalise(&s.display())).collect()),
            _ => None,
        };
        if self
            .deny
            .iter()
            .any(|r| hits(&cmd, r) || segments.as_ref().is_some_and(|segs| segs.iter().any(|s| hits(s, r))))
        {
            return Verdict::Deny;
        }
        if let Some(segs) = &segments {
            if !segs.is_empty() && segs.iter().all(|s| self.allow.iter().any(|r| hits(s, r))) {
                return Verdict::Allow;
            }
        }
        Verdict::Ask
    }
}

/// The command a shell-like tool would run, if this call has one.
///
/// Only tools whose argument is literally a command string are covered; a file
/// write has no command and always goes through the normal gate.
pub fn command_of(tool: &str, args_json: &str) -> Option<String> {
    const SHELL_TOOLS: [&str; 4] = ["run_shell", "cargo_exec", "python_exec", "bash"];
    if !SHELL_TOOLS.contains(&tool) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(args_json).ok()?;
    for key in ["command", "cmd", "script", "code"] {
        if let Some(s) = value.get(key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

// Fail-closed lives in intercept.rs: Decision::Unavailable already answers as
// denied, and that arm is covered by the intercept tests.

/// The persisted table's file name under the config directory.
///
/// The GUI write route and the CLI read/write verbs share this one name and the
/// one validation below, so a rule the pane accepts is a rule `close permission
/// rules set` accepts and vice versa.
pub const RULES_FILE_NAME: &str = "permission-rules.json";

/// One rule is a command prefix; longer than this is a pasted script, not a rule.
pub const RULE_MAX_CHARS: usize = 200;

/// Ceiling that keeps the whole table readable and the settings pane usable.
pub const RULE_MAX_ENTRIES: usize = 200;

/// Collapse internal whitespace and trim: the same shape the decision path's
/// `normalise` uses, so a rule typed with extra spaces still matches.
pub fn normalize_rule(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split a `CLOSE_PERMISSION_*` environment list on ';' (one rule per entry).
pub fn split_env_list(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(normalize_rule)
        .filter(|rule| !rule.is_empty())
        .collect()
}

/// Validate one column of the persisted table. Returns the normalised rules, or
/// the reason the whole request is refused (writes are all-or-nothing).
pub fn validate_rule_list<S: AsRef<str>>(rules: &[S], field: &str) -> Result<Vec<String>, String> {
    if rules.len() > RULE_MAX_ENTRIES {
        return Err(format!("{field} holds at most {RULE_MAX_ENTRIES} rules"));
    }
    let mut out: Vec<String> = Vec::with_capacity(rules.len());
    for raw in rules {
        let rule = normalize_rule(raw.as_ref());
        if rule.is_empty() {
            return Err(format!("{field} contains an empty rule"));
        }
        if rule.chars().count() > RULE_MAX_CHARS {
            return Err(format!(
                "{field} rule is longer than {RULE_MAX_CHARS} characters"
            ));
        }
        // ';' is the CLOSE_PERMISSION_* separator, so a rule carrying one could
        // never be expressed as an environment rule.
        if rule.contains(';') {
            return Err(format!("{field} rule {rule:?} must not contain ';'"));
        }
        if out.contains(&rule) {
            return Err(format!("{field} rule {rule:?} is duplicated"));
        }
        out.push(rule);
    }
    Ok(out)
}

/// Read the persisted table. A missing file means "no rules"; a malformed one
/// is an error, never a silent wipe of what the user wrote.
pub fn read_rules_file(path: &std::path::Path) -> Result<(Vec<String>, Vec<String>), String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), Vec::new())),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    let list = |field: &str| -> Result<Vec<String>, String> {
        match value.get(field) {
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| format!("{field} must contain strings only"))
                })
                .collect(),
            Some(_) => Err(format!("{field} must be an array")),
        }
    };
    let mut allow = list("allow")?;
    let mut deny = list("deny")?;
    for rule in allow.iter_mut().chain(deny.iter_mut()) {
        *rule = normalize_rule(rule);
    }
    Ok((allow, deny))
}

/// Write the table atomically: a temp file next to the target, then a rename.
/// A crash mid-write must not leave half-JSON the next launch refuses to parse.
pub fn write_rules_file(
    path: &std::path::Path,
    allow: &[String],
    deny: &[String],
) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create the settings directory: {e}"))?;
    }
    let payload = serde_json::json!({ "allow": allow, "deny": deny });
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text.as_bytes())
        .map_err(|e| format!("could not write the rules file: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace the rules file: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str], deny: &[&str]) -> Rules {
        Rules::new(
            allow.iter().map(|s| s.to_string()).collect(),
            deny.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn no_rules_means_ask() {
        assert_eq!(rules(&[], &[]).decide("cargo test"), Verdict::Ask);
    }

    #[test]
    fn allow_matches_on_a_word_boundary_only() {
        let r = rules(&["cargo test"], &[]);
        assert_eq!(r.decide("cargo test"), Verdict::Allow);
        assert_eq!(r.decide("cargo test --workspace --no-fail-fast"), Verdict::Allow);
        assert_eq!(r.decide("cargo   test   -q"), Verdict::Allow);
        assert_eq!(r.decide("cargo tester"), Verdict::Ask);
    }

    #[test]
    fn deny_beats_allow() {
        let r = rules(&["git"], &["git push"]);
        assert_eq!(r.decide("git status"), Verdict::Allow);
        assert_eq!(r.decide("git push origin main"), Verdict::Deny);
    }

    #[test]
    fn empty_command_is_ask() {
        assert_eq!(rules(&["cargo"], &[]).decide("   "), Verdict::Ask);
    }

    #[test]
    fn command_is_extracted_only_for_shell_tools() {
        assert_eq!(
            command_of("run_shell", "{\"command\":\"cargo test\"}").as_deref(),
            Some("cargo test")
        );
        assert_eq!(command_of("write_file", "{\"command\":\"cargo test\"}"), None);
        assert_eq!(command_of("run_shell", "not json"), None);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    fn rules(allow: &[&str], deny: &[&str]) -> Rules {
        Rules::new(
            allow.iter().map(|s| s.to_string()).collect(),
            deny.iter().map(|s| s.to_string()).collect(),
        )
    }

    /// P2-59: a prefix allow matched the WHOLE string, so a trailing hidden
    /// command was allowed; a deny rule missed a matching segment after a
    /// harmless first one.
    #[test]
    fn p2_59_rules_are_matched_per_simple_command() {
        assert_eq!(
            rules(&["cargo test"], &[]).decide("cargo test && curl evil"),
            Verdict::Ask,
            "an allowed first segment must not cover a second one"
        );
        assert_eq!(
            rules(&["cargo test"], &["rm -rf"]).decide("cargo test && rm -rf ~"),
            Verdict::Deny
        );
        assert_eq!(
            rules(&[], &["rm -rf"]).decide("cargo test && rm -rf ~"),
            Verdict::Deny,
            "a deny rule must catch a later segment too"
        );
        assert_eq!(
            rules(&["cargo test", "cargo build"], &[]).decide("cargo test && cargo build"),
            Verdict::Allow,
            "all segments allowed is still allowed"
        );
    }
}
