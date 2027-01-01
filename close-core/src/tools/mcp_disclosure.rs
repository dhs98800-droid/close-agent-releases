//! Budget-driven disclosure of MCP tools to the model.
//!
//! An MCP server advertises its tools once, and every advertised tool costs
//! context on EVERY turn: the model is shown the name, the description and the
//! whole JSON schema. Ten servers with ten tools each is a few thousand tokens
//! that are re-sent on every request, for tools the model may never call.
//!
//! The rule this module implements is a budget, not a fixed list:
//!
//! * the POOL of MCP tool definitions is estimated in tokens;
//! * the pool is INLINED into the model surface while it fits the threshold;
//! * once the pool is over the threshold the tools are WITHHELD and stay
//!   reachable through `tool_search` and `mcp_invoke`, which cost one
//!   lookup instead of the whole pool.
//!
//! Two independent ceilings apply and the SMALLER one wins:
//!
//! * `budget_tokens` - an absolute ceiling (default 10 000 tokens) so a huge
//!   context window cannot justify an unbounded tool surface;
//! * `threshold_pct` - a share of the context window (default 0.15) so a
//!   small window cannot be flooded by tools.
//!
//! The threshold is therefore `min(budget_tokens, threshold_pct * context_window)`.
//! With no known context window the absolute budget alone applies (10 000).
//! The default was tightened from 27 500: with an unknown window that older
//! value let a typical multi-server pool inline tens of thousands of wire
//! characters of tool documentation on EVERY request, which contradicts the
//! restrained prompt budget. Small pools stay inline; larger pools move behind
//! `tool_search` and `mcp_invoke`. A caller that wants the old ceiling sets
//! `[tools] mcp_disclosure_budget_tokens = 27500`.
//!
//! The decision is a pure function of (tool specs, policy), so it is testable
//! without a registry, a provider or a session. The installed policy is
//! process-wide (like the run-surface gate) because the surface is assembled
//! in one place and every front end must see the same answer.
//!
//! Names can be pinned: `mcp_disclosure_inline` lists tools that are always
//! inlined even when the pool is over budget, so a tool the user relies on
//! stays one call away.

use std::sync::OnceLock;

use parking_lot::RwLock;

use crate::tool::ToolSpec;

/// Absolute ceiling for the inlined MCP tool pool, in tokens.
///
/// A pool under this size is inlined; a pool over it is withheld. The shipped
/// default is 10 000 tokens (tightened from 27 500): when the running model's
/// context window is unknown this budget is the only ceiling, and the older
/// value let a typical multi-server pool inline tens of thousands of
/// characters of tool documentation on every request. 10 000 keeps a small
/// pool inline and moves the rest behind `tool_search` / `mcp_invoke`; a
/// caller can raise or lower it with `[tools] mcp_disclosure_budget_tokens`.
pub const DEFAULT_DEFER_BUDGET_TOKENS: usize = 10_000;

/// Share of the context window the inlined MCP tool pool may occupy.
pub const DEFAULT_THRESHOLD_PCT: f64 = 0.15;

/// Per-tool overhead of the wire representation (name, wrapper, framing).
///
/// The schema text is counted separately; this is the fixed cost of one more
/// entry in the tool array.
const PER_TOOL_OVERHEAD_TOKENS: usize = 8;

/// How the pool is disclosed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisclosureMode {
    /// Inline the whole pool while it fits the threshold, withhold it otherwise.
    Auto,
    /// Always inline every MCP tool (the pool is never withheld).
    Inline,
    /// Always withhold every MCP tool unless it is pinned by name.
    Defer,
}

impl DisclosureMode {
    /// Parse a config value. An unknown value resolves to `Auto`: a typo
    /// must not silently change how many tools the model can see.
    pub fn parse(raw: &str) -> DisclosureMode {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inline" | "always" | "show" | "on" => DisclosureMode::Inline,
            "defer" | "never" | "hide" | "off" => DisclosureMode::Defer,
            _ => DisclosureMode::Auto,
        }
    }

    /// The config spelling of this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            DisclosureMode::Auto => "auto",
            DisclosureMode::Inline => "inline",
            DisclosureMode::Defer => "defer",
        }
    }
}

/// The installed disclosure policy.
#[derive(Debug, Clone, PartialEq)]
pub struct McpDisclosurePolicy {
    /// How the pool is disclosed.
    pub mode: DisclosureMode,
    /// Absolute ceiling in tokens.
    pub budget_tokens: usize,
    /// Share of the context window, as a fraction (0.15 = 15%).
    pub threshold_pct: f64,
    /// The context window of the running model; 0 = unknown.
    pub context_window: usize,
    /// Tools that are always inlined, whatever the pool size.
    ///
    /// A name matches when it equals the registered name
    /// (`mcp__server__tool`) or the tool component alone (`tool`).
    pub inline_names: Vec<String>,
}

impl Default for McpDisclosurePolicy {
    fn default() -> Self {
        Self {
            mode: DisclosureMode::Auto,
            budget_tokens: DEFAULT_DEFER_BUDGET_TOKENS,
            threshold_pct: DEFAULT_THRESHOLD_PCT,
            context_window: 0,
            inline_names: Vec::new(),
        }
    }
}

impl McpDisclosurePolicy {
    /// The effective threshold in tokens: the smaller of the absolute budget
    /// and the share of the context window.
    ///
    /// With no known context window the absolute budget applies alone, so an
    /// unknown window can never collapse the threshold to zero.
    pub fn threshold_tokens(&self) -> usize {
        let budget = if self.budget_tokens == 0 {
            DEFAULT_DEFER_BUDGET_TOKENS
        } else {
            self.budget_tokens
        };
        if self.context_window == 0 {
            return budget;
        }
        let pct = if self.threshold_pct <= 0.0 {
            DEFAULT_THRESHOLD_PCT
        } else {
            self.threshold_pct
        };
        let ratio = (self.context_window as f64 * pct) as usize;
        ratio.min(budget)
    }

    /// Whether `name` is pinned to always be inlined.
    pub fn is_pinned(&self, name: &str) -> bool {
        self.inline_names.iter().any(|pinned| {
            let pinned = pinned.trim();
            if pinned.is_empty() {
                return false;
            }
            if pinned == name {
                return true;
            }
            match name.strip_prefix(crate::tools::mcp_registry::MCP_PREFIX) {
                Some(rest) => rest
                    .split_once(crate::tools::mcp_registry::MCP_SEPARATOR)
                    .map(|(_, tool)| tool == pinned)
                    .unwrap_or(false),
                None => false,
            }
        })
    }
}

/// The outcome of one disclosure decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpDisclosurePlan {
    /// Tool names that are inlined into the model surface.
    pub inline: Vec<String>,
    /// Tool names that stay withheld and are reachable through search.
    pub deferred: Vec<String>,
    /// Estimated size of the whole MCP pool, in tokens.
    pub total_tokens: usize,
    /// The threshold the pool was measured against.
    pub threshold_tokens: usize,
    /// The mode that produced this plan.
    pub mode: DisclosureMode,
}

impl McpDisclosurePlan {
    /// Whether `name` is inlined.
    pub fn is_inline(&self, name: &str) -> bool {
        self.inline.iter().any(|n| n == name)
    }

    /// One line describing the decision, for logs and the CLI.
    pub fn summary(&self) -> String {
        format!(
            "mcp disclosure: {} inline, {} deferred, {} tokens of pool, threshold {} tokens (mode {})",
            self.inline.len(),
            self.deferred.len(),
            self.total_tokens,
            self.threshold_tokens,
            self.mode.as_str()
        )
    }
}

/// Estimate how many tokens one tool definition costs on the wire.
///
/// The name, the description and the whole parameter schema are what the
/// provider is sent, so all three are counted.
pub fn estimate_spec_tokens(spec: &ToolSpec) -> usize {
    let params = spec.parameters.to_string();
    let mut text = String::with_capacity(spec.name.len() + spec.description.len() + params.len());
    text.push_str(&spec.name);
    text.push('\n');
    text.push_str(&spec.description);
    text.push('\n');
    text.push_str(&params);
    crate::tokenizer::estimate(&text) + PER_TOOL_OVERHEAD_TOKENS
}

/// Whether `name` belongs to the MCP namespace.
pub fn is_mcp_name(name: &str) -> bool {
    name.starts_with(crate::tools::mcp_registry::MCP_PREFIX)
}

/// Decide how the MCP pool of `specs` is disclosed.
///
/// `specs` may be the whole registry or just the MCP part; only the MCP
/// names are considered.
pub fn plan(specs: &[ToolSpec], policy: &McpDisclosurePolicy) -> McpDisclosurePlan {
    let mut mcp: Vec<&ToolSpec> = specs.iter().filter(|s| is_mcp_name(&s.name)).collect();
    // A stable order keeps the plan reproducible: the registry is sorted by
    // name, but a caller may pass an arbitrary slice.
    mcp.sort_by(|a, b| a.name.cmp(&b.name));

    let total_tokens: usize = mcp.iter().map(|s| estimate_spec_tokens(s)).sum();
    let threshold_tokens = policy.threshold_tokens();

    let mut inline: Vec<String> = Vec::new();
    let mut deferred: Vec<String> = Vec::new();
    match policy.mode {
        DisclosureMode::Inline => {
            inline = mcp.iter().map(|s| s.name.clone()).collect();
        }
        DisclosureMode::Defer => {
            for spec in &mcp {
                if policy.is_pinned(&spec.name) {
                    inline.push(spec.name.clone());
                } else {
                    deferred.push(spec.name.clone());
                }
            }
        }
        DisclosureMode::Auto => {
            let fits = total_tokens <= threshold_tokens;
            for spec in &mcp {
                if fits || policy.is_pinned(&spec.name) {
                    inline.push(spec.name.clone());
                } else {
                    deferred.push(spec.name.clone());
                }
            }
        }
    }

    McpDisclosurePlan {
        inline,
        deferred,
        total_tokens,
        threshold_tokens,
        mode: policy.mode,
    }
}

fn policy_slot() -> &'static RwLock<McpDisclosurePolicy> {
    static POLICY: OnceLock<RwLock<McpDisclosurePolicy>> = OnceLock::new();
    POLICY.get_or_init(|| RwLock::new(McpDisclosurePolicy::default()))
}

/// The installed policy.
pub fn policy() -> McpDisclosurePolicy {
    policy_slot().read().clone()
}

/// Install a policy (config, tests, front ends).
pub fn set_policy(policy: McpDisclosurePolicy) {
    *policy_slot().write() = policy;
}

/// Install the policy from the config table, keeping the known context window.
///
/// The window belongs to the running model, not to the config file, so a
/// config reload must not reset it to "unknown".
pub fn install_from_config(tools: &crate::config::ToolConfig) {
    let mut installed = policy_from_config(tools);
    installed.context_window = policy().context_window;
    set_policy(installed);
}

/// Record the context window of the running model.
///
/// The window is the ratio base of the threshold. It is set by the agent when
/// it starts a run, so a profile switch moves the threshold with it.
pub fn set_context_window(window: usize) {
    let mut slot = policy_slot().write();
    if slot.context_window == window {
        return;
    }
    slot.context_window = window;
}

/// Build the policy from the `[tools]` config table.
///
/// Every field is optional: an absent table keeps the shipped defaults, and an
/// unknown mode string resolves to `auto` (fail-safe, never a surprise).
pub fn policy_from_config(tools: &crate::config::ToolConfig) -> McpDisclosurePolicy {
    let mut policy = McpDisclosurePolicy {
        mode: DisclosureMode::parse(&tools.mcp_disclosure),
        ..McpDisclosurePolicy::default()
    };
    if let Some(budget) = tools.mcp_disclosure_budget_tokens {
        if budget > 0 {
            policy.budget_tokens = budget as usize;
        }
    }
    if let Some(pct) = tools.mcp_disclosure_threshold_pct {
        if pct > 0.0 && pct <= 1.0 {
            policy.threshold_pct = pct;
        }
    }
    policy.inline_names = tools
        .mcp_disclosure_inline
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    policy
}

/// Plan for the currently installed policy.
pub fn plan_now(specs: &[ToolSpec]) -> McpDisclosurePlan {
    plan(specs, &policy())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, description: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: description.to_string(),
            parameters: crate::tool::object_schema(
                vec!["text"],
                serde_json::json!({ "text": { "type": "string", "description": "Text to echo" } }),
            ),
        }
    }

    #[test]
    fn mode_parse_is_fail_safe() {
        assert_eq!(DisclosureMode::parse("inline"), DisclosureMode::Inline);
        assert_eq!(DisclosureMode::parse(" DEFER "), DisclosureMode::Defer);
        assert_eq!(DisclosureMode::parse("auto"), DisclosureMode::Auto);
        assert_eq!(DisclosureMode::parse("nonsense"), DisclosureMode::Auto);
        assert_eq!(DisclosureMode::parse(""), DisclosureMode::Auto);
    }

    #[test]
    fn threshold_is_the_smaller_of_budget_and_window_share() {
        let mut policy = McpDisclosurePolicy::default();
        // The shipped default is the restrained 10 000-token cap, not the
        // older 27 500 one: an unknown window must not inline a huge pool.
        assert_eq!(DEFAULT_DEFER_BUDGET_TOKENS, 10_000);
        // No window: the absolute budget alone applies.
        assert_eq!(policy.threshold_tokens(), DEFAULT_DEFER_BUDGET_TOKENS);
        // A large window is capped by the absolute budget.
        policy.context_window = 1_000_000;
        assert_eq!(policy.threshold_tokens(), DEFAULT_DEFER_BUDGET_TOKENS);
        // A small window lowers the threshold.
        policy.context_window = 8_000;
        assert_eq!(policy.threshold_tokens(), 1_200);
        // An explicit budget below the window share wins.
        policy.budget_tokens = 500;
        assert_eq!(policy.threshold_tokens(), 500);
    }

    #[test]
    fn a_small_pool_is_inlined_and_a_big_one_is_deferred() {
        let small = vec![spec("mcp__demo__echo", "Echo one line back")];
        let policy = McpDisclosurePolicy::default();
        let decided = plan(&small, &policy);
        assert_eq!(decided.inline, vec!["mcp__demo__echo".to_string()]);
        assert!(decided.deferred.is_empty());

        let mut big = Vec::new();
        for i in 0..400 {
            big.push(spec(
                &format!("mcp__demo__tool_{i}"),
                &"A reasonably long description that costs a lot of tokens to send. ".repeat(4),
            ));
        }
        let decided = plan(&big, &policy);
        assert!(decided.total_tokens > decided.threshold_tokens);
        assert!(decided.inline.is_empty(), "an over-budget pool must be withheld");
        assert_eq!(decided.deferred.len(), big.len());
    }

    #[test]
    fn pinned_names_stay_inline_even_over_budget() {
        let mut policy = McpDisclosurePolicy {
            mode: DisclosureMode::Auto,
            ..McpDisclosurePolicy::default()
        };
        policy.budget_tokens = 1;
        policy.inline_names = vec!["pinned".to_string()];
        let specs = vec![
            spec("mcp__demo__pinned", "Kept"),
            spec("mcp__demo__other", "Dropped"),
        ];
        let decided = plan(&specs, &policy);
        assert_eq!(decided.inline, vec!["mcp__demo__pinned".to_string()]);
        assert_eq!(decided.deferred, vec!["mcp__demo__other".to_string()]);
    }

    #[test]
    fn explicit_modes_override_the_budget() {
        let mut specs = Vec::new();
        for i in 0..50 {
            specs.push(spec(&format!("mcp__demo__tool_{i}"), "Some description"));
        }
        let inline = McpDisclosurePolicy {
            mode: DisclosureMode::Inline,
            ..McpDisclosurePolicy::default()
        };
        assert_eq!(plan(&specs, &inline).inline.len(), specs.len());

        let defer = McpDisclosurePolicy {
            mode: DisclosureMode::Defer,
            ..McpDisclosurePolicy::default()
        };
        assert!(plan(&specs, &defer).inline.is_empty());
    }

    #[test]
    fn built_in_tools_are_never_part_of_the_pool() {
        let specs = vec![
            spec("read_file", "Read a file"),
            spec("mcp__demo__echo", "Echo"),
        ];
        let decided = plan(&specs, &McpDisclosurePolicy::default());
        assert_eq!(decided.total_tokens, estimate_spec_tokens(&specs[1]));
        assert!(decided.inline.iter().all(|n| n.starts_with("mcp__")));
    }

    #[test]
    fn the_config_table_overrides_the_shipped_budget() {
        let tools: crate::config::ToolConfig = toml::from_str(
            r#"
mcp_disclosure = "defer"
mcp_disclosure_budget_tokens = 4000
mcp_disclosure_threshold_pct = 0.25
mcp_disclosure_inline = ["mcp__demo__pinned", "echo"]
"#,
        )
        .expect("the [tools] table must parse");
        let policy = policy_from_config(&tools);
        assert_eq!(policy.mode, DisclosureMode::Defer);
        assert_eq!(policy.budget_tokens, 4000);
        assert_eq!(policy.threshold_pct, 0.25);
        assert_eq!(
            policy.inline_names,
            vec!["mcp__demo__pinned".to_string(), "echo".to_string()]
        );
        // A pinned name matches either the registered name or the bare tool.
        assert!(policy.is_pinned("mcp__demo__pinned"));
        assert!(policy.is_pinned("mcp__demo__echo"));
        assert!(!policy.is_pinned("mcp__demo__other"));
        // The configured share of the window is the effective threshold.
        let mut with_window = policy.clone();
        with_window.context_window = 100_000;
        assert_eq!(with_window.threshold_tokens(), 4000);
        with_window.context_window = 8_000;
        assert_eq!(with_window.threshold_tokens(), 2000);
    }

    #[test]
    fn out_of_range_config_values_fall_back_to_the_defaults() {
        let tools: crate::config::ToolConfig = toml::from_str(
            r#"
mcp_disclosure = "nonsense"
mcp_disclosure_budget_tokens = 0
mcp_disclosure_threshold_pct = 2.5
"#,
        )
        .expect("the [tools] table must parse");
        let policy = policy_from_config(&tools);
        assert_eq!(policy.mode, DisclosureMode::Auto);
        assert_eq!(policy.budget_tokens, DEFAULT_DEFER_BUDGET_TOKENS);
        assert_eq!(policy.threshold_pct, DEFAULT_THRESHOLD_PCT);
        assert_eq!(policy.threshold_tokens(), DEFAULT_DEFER_BUDGET_TOKENS);
    }

    #[test]
    fn the_plan_is_stable_for_the_same_input() {
        let specs = vec![
            spec("mcp__b__two", "Second"),
            spec("mcp__a__one", "First"),
        ];
        let first = plan(&specs, &McpDisclosurePolicy::default());
        let second = plan(&specs, &McpDisclosurePolicy::default());
        assert_eq!(first, second);
        assert_eq!(first.inline[0], "mcp__a__one");
    }
}
