//! Guarded tool execution pipeline — the Close counterpart of reference
//! packages/core/tools/src/pipeline.ts (executionMode, prepare/pre-execute,
//! approval, guards, dispatch, post-execute, tools/result).
//!
//! Two contracts live here, in the registry, so every scheduler (Agent batch
//! scheduler and the PTC program bridge) shares one answer:
//!
//! 1. **Execution mode**: a tool is run in parallel only when its definition
//!    declares concurrency safety for THESE arguments (reference: isConcurrencySafe
//!    returns exact true; everything else is exclusive, fail-closed).
//! 2. **Guards**: allow / deny / ask rules evaluate in a fixed order —
//!    deny beats everything, then command rules, then allow, then ask. No rule
//!    returns None, leaving the call to the historical intercept gate.
//!
//! Rules come from two sources: the process environment (CLOSE_TOOL_ALLOW,
//! CLOSE_TOOL_DENY, CLOSE_TOOL_ASK, with ; or , separated names / glob
//! prefixes) and the [tools] config keys `allow_tools`, `deny_tools`,
//! `ask_tools` (merged into the registry at startup by the hosts).

use serde_json::Value;

/// How a call may be scheduled relative to sibling calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    /// Safe to overlap with other Parallel calls.
    Parallel,
    /// Must run alone, in submission order.
    Exclusive,
}

/// The decision of the registry guard layer for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// Explicit allow rule: run without an approval card or judge.
    Allow,
    /// Explicit deny rule: refuse without running the body.
    Deny { reason: String, code: String },
    /// Explicit ask rule: require the user's approval even if the judge would
    /// have allowed the call.
    Ask { reason: String },
}

/// Metadata attached to one registered tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolMeta {
    /// The tool changes nothing in the workspace or outside world.
    pub read_only: bool,
    /// The tool changes state and therefore needs a journal snapshot.
    pub side_effecting: bool,
    /// The definition declares isConcurrencySafe for these arguments.
    pub concurrency_safe: bool,
}

/// Tool-level and command-level guard configuration.
#[derive(Debug, Clone, Default)]
pub struct ToolGuards {
    /// Tool-name patterns allowed without a card. Trailing * matches a prefix.
    pub allow_tools: Vec<String>,
    /// Tool-name patterns refused outright.
    pub deny_tools: Vec<String>,
    /// Tool-name patterns forced through the approval card.
    pub ask_tools: Vec<String>,
    /// Shell-command prefix rules (the permission_rules table).
    pub command_rules: crate::permission_rules::Rules,
}

fn split_names(raw: &str) -> Vec<String> {
    raw.split(|c| c == ';' || c == ',' || c == '\n')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn split_commands(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect()
}

impl ToolGuards {
    /// Build guards explicitly (config, tests).
    pub fn new(
        allow_tools: Vec<String>,
        deny_tools: Vec<String>,
        ask_tools: Vec<String>,
        allow_commands: Vec<String>,
        deny_commands: Vec<String>,
    ) -> Self {
        Self {
            allow_tools: allow_tools.into_iter().map(|s| s.to_ascii_lowercase()).collect(),
            deny_tools: deny_tools.into_iter().map(|s| s.to_ascii_lowercase()).collect(),
            ask_tools: ask_tools.into_iter().map(|s| s.to_ascii_lowercase()).collect(),
            command_rules: crate::permission_rules::Rules::new(allow_commands, deny_commands),
        }
    }

    /// Read the process environment. Unlike permission_rules::from_env this is
    /// NOT cached: a test or a host reload may change the environment.
    pub fn from_env() -> Self {
        let allow = std::env::var("CLOSE_TOOL_ALLOW").unwrap_or_default();
        let deny = std::env::var("CLOSE_TOOL_DENY").unwrap_or_default();
        let ask = std::env::var("CLOSE_TOOL_ASK").unwrap_or_default();
        let allow_c = std::env::var("CLOSE_PERMISSION_ALLOW").unwrap_or_default();
        let deny_c = std::env::var("CLOSE_PERMISSION_DENY").unwrap_or_default();
        Self::new(
            split_names(&allow),
            split_names(&deny),
            split_names(&ask),
            split_commands(&allow_c),
            split_commands(&deny_c),
        )
    }

    /// Merge config-sourced lists on top of the environment-derived guards.
    pub fn merge_config(
        &mut self,
        allow_tools: &[String],
        deny_tools: &[String],
        ask_tools: &[String],
    ) {
        for s in allow_tools {
            let s = s.trim().to_ascii_lowercase();
            if !s.is_empty() && !self.allow_tools.contains(&s) {
                self.allow_tools.push(s);
            }
        }
        for s in deny_tools {
            let s = s.trim().to_ascii_lowercase();
            if !s.is_empty() && !self.deny_tools.contains(&s) {
                self.deny_tools.push(s);
            }
        }
        for s in ask_tools {
            let s = s.trim().to_ascii_lowercase();
            if !s.is_empty() && !self.ask_tools.contains(&s) {
                self.ask_tools.push(s);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.allow_tools.is_empty()
            && self.deny_tools.is_empty()
            && self.ask_tools.is_empty()
            && self.command_rules.is_empty()
    }

    /// Decide one call. None means no rule matched.
    pub fn decide(&self, tool: &str, args: &Value) -> Option<GuardDecision> {
        let name = tool.to_ascii_lowercase();
        let matches = |patterns: &[String]| -> bool {
            patterns.iter().any(|p| {
                if let Some(prefix) = p.strip_suffix('*') {
                    name.starts_with(prefix)
                } else {
                    name == *p
                }
            })
        };
        // Deny always wins: a denied tool is refused even if also allowed.
        if matches(&self.deny_tools) {
            return Some(GuardDecision::Deny {
                reason: format!("tool \"{tool}\" is denied by the tool guard policy"),
                code: "TOOL_GUARD_DENIED".to_string(),
            });
        }
        // Command-level rules apply to shell-like tools; parameter names are
        // the same list permission_rules::command_of understands.
        let args_json = args.to_string();
        if let Some(cmd) = crate::permission_rules::command_of(tool, &args_json) {
            match self.command_rules.decide(&cmd) {
                crate::permission_rules::Verdict::Deny => {
                    return Some(GuardDecision::Deny {
                        reason: format!("command denied by the permission rule table: {cmd}"),
                        code: "COMMAND_GUARD_DENIED".to_string(),
                    })
                }
                crate::permission_rules::Verdict::Allow => return Some(GuardDecision::Allow),
                crate::permission_rules::Verdict::Ask => {}
            }
        }
        if matches(&self.allow_tools) {
            return Some(GuardDecision::Allow);
        }
        if matches(&self.ask_tools) {
            return Some(GuardDecision::Ask {
                reason: format!("tool \"{tool}\" requires approval by the tool guard policy"),
            });
        }
        None
    }
}

/// Read-only tool names (any argument). browser is argument-sensitive and is
/// handled by default_concurrency_safe / default_read_only below.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "read_media",
    "grep_files",
    "glob_files",
    "web_search",
    "screenshot",
    "calc",
    "json_query",
    "smart_read",
    "smart_grep",
    "smart_context",
    "fetch_page",
    "git_status",
    "git_diff",
    "find_symbol",
    "list_dir",
    "find_references",
    "directory_tree",
    "categorize_session",
];

/// Default read-only classification for a built-in name (kept identical to the
/// historical is_read_only_tool list plus the v3.2 read-only tools).
pub fn default_read_only(name: &str) -> bool {
    READ_ONLY_TOOLS.contains(&name)
        || matches!(
            name,
            "terminal_list"
                | "terminal_read"
                | "document_read"
                | "document_render"
                | "session_search"
                | "session_event_search"
                | "session_trace"
                | "session_event_trace"
                | "session_event_read"
                | "list_session"
                | "list_workspace"
                | "job_list"
                | "job_output"
                | "lsp"
                | "exit_plan_mode"
        )
}

/// Tools that change state (journal snapshot + Plan-mode refusal).
pub fn default_side_effecting(name: &str) -> bool {
    matches!(
        name,
        "python_exec"
            | "self_evolve"
            | "write_file"
            | "delete_file"
            | "edit_file"
            | "multi_edit"
            | "cargo_exec"
            | "git_restore"
            | "run_shell"
            | "smart_apply"
            | "smart_test"
            | "apply_patch"
            | "terminal_open"
            | "terminal_send"
            | "terminal_signal"
            | "terminal_close"
            | "document_create"
            | "document_convert"
            | "document_recalculate"
            | "document_render"
            | "present"
            | "run_code"
            | "enter_worktree"
            | "exit_worktree"
            | "job_kill"
            // v4.0.0 (P0-1): workflow/ralph execute agent, tool and shell steps
            // on the caller's behalf; they must trigger the journal snapshot and
            // the Plan-mode refusal like any other mutating tool.
            | "workflow"
            | "ralph"
    )
}

/// Fail-closed concurrency classification for the legacy name-only surface.
/// The whole pool of read-only tools is concurrency-safe except browser, whose
/// read actions are safe only when the arguments say so.
pub fn default_concurrency_safe(name: &str, args: &Value) -> bool {
    if name == "browser" {
        return crate::safety::browser_action_is_read(args);
    }
    default_read_only(name)
}

/// JSON-schema validation used by the PTC bridge and the pipeline contract.
///
/// A deliberately small subset of JSON Schema (type, required, enum, items,
/// properties, minimum/maximum) sufficient for the tool contracts Close ships.
/// Returns human-readable violations naming the offending path.
pub fn validate_args(schema: &Value, args: &Value, root: &str) -> Vec<String> {
    let mut out = Vec::new();
    validate_inner(schema, args, root, &mut out);
    out
}

fn validate_inner(schema: &Value, value: &Value, path: &str, out: &mut Vec<String>) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    if let Some(expected) = obj.get("type").and_then(|v| v.as_str()) {
        let ok = match expected {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "integer" => value.is_i64() || value.is_u64(),
            "number" => value.is_number(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            _ => true,
        };
        if !ok {
            out.push(format!("{path}: expected {expected}"));
            return;
        }
    }
    if let Some(allowed) = obj.get("enum").and_then(|v| v.as_array()) {
        if !allowed.contains(value) {
            let names: Vec<String> = allowed.iter().map(|v| v.to_string()).collect();
            out.push(format!("{path}: must be one of {}", names.join(", ")));
        }
    }
    if let Some(required) = obj.get("required").and_then(|v| v.as_array()) {
        if let Some(map) = value.as_object() {
            for key in required.iter().filter_map(|v| v.as_str()) {
                if !map.contains_key(key) {
                    out.push(format!(
                        "{}: missing required parameter \"{key}\"",
                        if path.is_empty() { "arguments".to_string() } else { path.to_string() }
                    ));
                }
            }
        }
    }
    if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64()) {
        if let Some(n) = value.as_f64() {
            if n < min {
                out.push(format!("{path}: must be >= {min}"));
            }
        }
    }
    if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64()) {
        if let Some(n) = value.as_f64() {
            if n > max {
                out.push(format!("{path}: must be <= {max}"));
            }
        }
    }
    if let Some(items) = obj.get("items") {
        if let Some(arr) = value.as_array() {
            for (i, item) in arr.iter().enumerate() {
                validate_inner(items, item, &format!("{path}[{i}]"), out);
            }
        }
    }
    if let Some(props) = obj.get("properties").and_then(|v| v.as_object()) {
        if let Some(map) = value.as_object() {
            for (key, sub) in props {
                if let Some(v) = map.get(key) {
                    validate_inner(sub, v, &format!("{path}.{key}"), out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deny_beats_allow_and_ask() {
        let g = ToolGuards::new(
            vec!["terminal_*".into()],
            vec!["terminal_send".into()],
            vec!["terminal_send".into()],
            vec![],
            vec![],
        );
        let d = g.decide("terminal_send", &json!({})).unwrap();
        assert!(matches!(d, GuardDecision::Deny { .. }));
        assert_eq!(
            g.decide("terminal_list", &json!({})),
            Some(GuardDecision::Allow)
        );
    }

    #[test]
    fn ask_is_returned_when_no_stronger_rule_matches() {
        let g = ToolGuards::new(vec![], vec![], vec!["write_*".into()], vec![], vec![]);
        let d = g.decide("write_file", &json!({"path":"a"})).unwrap();
        assert!(matches!(d, GuardDecision::Ask { .. }));
        assert_eq!(g.decide("read_file", &json!({})), None);
    }

    #[test]
    fn command_rules_apply_to_shell_tools() {
        let g = ToolGuards::new(vec![], vec![], vec![], vec![], vec!["rm -rf".into()]);
        let d = g
            .decide("run_shell", &json!({"command": "echo ok && rm -rf /tmp/x"}))
            .unwrap();
        assert!(matches!(d, GuardDecision::Deny { .. }));
        // File tools are not command tools.
        assert_eq!(g.decide("write_file", &json!({"command": "rm -rf x"})), None);
    }

    #[test]
    fn concurrency_is_fail_closed_and_argument_sensitive_for_browser() {
        assert!(default_concurrency_safe("read_file", &json!({})));
        assert!(!default_concurrency_safe("write_file", &json!({})));
        assert!(!default_concurrency_safe("run_code", &json!({})));
        assert!(default_concurrency_safe(
            "browser",
            &json!({"action": "state"})
        ));
        assert!(!default_concurrency_safe(
            "browser",
            &json!({"action": "click", "selector": "#a"})
        ));
    }

    #[test]
    fn schema_validation_names_the_offending_path() {
        let schema = json!({
            "type": "object",
            "required": ["files"],
            "properties": {
                "files": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["path"],
                        "properties": {"path": {"type": "string"}}
                    }
                }
            }
        });
        let bad = json!({"files": [{"path": 3}]});
        let v = validate_args(&schema, &bad, "arguments");
        assert!(v.iter().any(|m| m.contains("files[0].path")), "{v:?}");
        let missing = json!({});
        let v = validate_args(&schema, &missing, "arguments");
        assert!(v.iter().any(|m| m.contains("files")), "{v:?}");
        assert!(validate_args(&schema, &json!({"files":[{"path":"a"}]}), "arguments").is_empty());
    }
}
