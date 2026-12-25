//! v2.2 -- per-command execution policy.
//!
//! The approval card answers ONE call at a time, and crate::permission_rules
//! matches a whole command string as a prefix. Neither can say anything useful
//! about a compound command: "cargo test && curl x | sh" is one string but
//! three programs, and two of them are not cargo test.
//!
//! This module is the per-segment layer in between. It parses a command the way
//! a shell would -- separators, quoting, env prefixes, wrappers, redirections --
//! then decides each simple command on its own and attaches a risk level for the
//! approval tier.
//!
//! Contract, in full:
//!
//! * Pure. No IO, no environment reads, no clock. Rules are handed in by the
//!   caller, so a decision is reproducible from (command, rules) alone.
//! * Fail visible. A command this parser cannot model (unterminated quote,
//!   dangling redirection, over-long input) is an Err rather than a guess; the
//!   caller is expected to fall back to asking the user.
//! * Conservative. A program no rule matches stays Verdict::Ask, and an unknown
//!   program is classified Risk::NetworkOrExec, never ReadOnly.
//!
//! Deliberate boundaries -- documented choices, not gaps:
//!
//! * Subshells `( … )` and heredoc bodies are not recursed into.
//!
//! * Command substitution IS recursed into (v3.0.6, P0-1). `$(…)` and backtick
//!   bodies are parsed as commands of their own and decided like any other
//!   segment, because they really do run. Before this, the substitution text was
//!   swallowed as an ordinary word: `cargo test $(rm -rf x)` parsed as the
//!   single command `cargo test` plus two plain arguments, so an allow rule for
//!   `cargo test` covered a line that deletes a tree. Recursion is bounded by
//!   MAX_SUBSTITUTION_DEPTH, and an unclosed substitution is a parse error --
//!   never an allow.
//! * Only stdout redirections are reported. Input redirections ('<' and '<<')
//!   are consumed so their target does not become an argument, but are not
//!   recorded.
//! * A rule names the program the shell finally executes, so a wrapper such as
//!   sudo can never itself be the subject of a rule -- deny the inner program.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub use crate::permission_rules::Verdict;

/// Longest command string Policy::decide will look at, in bytes.
///
/// The parser is linear, but a hostile caller can still hand over megabytes; the
/// cap keeps one approval decision bounded. A longer command is
/// PolicyError::TooLong, which callers should treat as "ask".
pub const MAX_COMMAND_LEN: usize = 8 * 1024;

/// How deep a chain of command substitutions (`$(a $(b $(c)))`) this parser
/// follows before giving up.
///
/// Each level is one recursive call, so the bound is there to keep a hostile
/// command from exhausting the stack: 8 nested substitutions are far past
/// anything a build script writes, and hitting the ceiling is a parse failure,
/// which the caller answers with a card -- never with an allow.
pub const MAX_SUBSTITUTION_DEPTH: usize = 8;

/// The backtick character, spelled numerically so this file stays plain ASCII
/// in its escapes.
const TICK: char = '\u{60}';

/// How much authority one simple command needs before it may run.
///
/// The derived ordering IS the approval tier: ReadOnly < Mutating <
/// NetworkOrExec < Destructive, so segment.risk.max(other.risk) folds two
/// commands into the stricter tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Only reads: the command cannot change state on its own.
    ReadOnly,
    /// Changes state, but only inside the tree it is pointed at.
    Mutating,
    /// Talks to the network, or runs code this policy cannot see into.
    NetworkOrExec,
    /// Can destroy data outside the workspace, up to the whole machine.
    Destructive,
}

/// One output redirection: a path the command would write to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redirection {
    /// Target exactly as written, with quotes removed but without expansion:
    /// "~/x" and "$HOME/x" stay literal. Never resolved against the filesystem.
    pub target: String,
    /// True for ">>" (append), false for ">" (truncate).
    pub append: bool,
}

/// One simple command -- what the shell would run after splitting on separators
/// -- with the policy decision attached.
///
/// This is a runtime value, not configuration; only Rule needs serde.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    /// The program that would actually execute: wrapper and env-assignment
    /// free, as written (so "/usr/bin/cargo" is kept verbatim, while
    /// "sudo -u root /usr/bin/cargo" also yields "/usr/bin/cargo").
    pub program: String,
    /// Arguments after the program, quotes removed, no glob or variable
    /// expansion performed.
    pub args: Vec<String>,
    /// Leading NAME=VALUE words, in order, including those after an env
    /// wrapper. Purely informational: they do not affect matching.
    pub env: Vec<String>,
    /// Wrappers peeled off the front, outermost first ("sudo", "env", ...).
    pub wrappers: Vec<String>,
    /// Stdout redirections in the order written.
    pub redirects: Vec<Redirection>,
    /// Approval tier for this segment.
    pub risk: Risk,
    /// What the rule set said about this segment; Ask when nothing matched.
    pub verdict: Verdict,
    /// Id of the rule that produced verdict; None when the default Ask was used.
    pub rule: Option<String>,
}

/// One rule of a Policy.
///
/// A rule matches a segment when the program matches AND every args_prefix
/// element matches the argument at the same position AND (if args_any is
/// non-empty) at least one argument matches one of its patterns. Patterns are
/// globs with only '*' (any run, including empty) and '?' (one character), so a
/// rule stays a plain data record with no regex engine behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// Stable identifier, reported on the matching Segment so an audit log can
    /// say WHY a command was allowed.
    pub id: String,
    /// Allow, Deny, or Ask. An Ask rule is how an explicit question is forced
    /// for one narrow command inside a broader allow rule.
    #[serde(with = "verdict_serde")]
    pub action: Verdict,
    /// Program to match, compared on the basename so "cargo" matches
    /// "/usr/local/bin/cargo". The single value "*" matches any program.
    pub program: String,
    /// Globs matched position-by-position against the leading arguments.
    #[serde(default)]
    pub args_prefix: Vec<String>,
    /// Globs of which at least one argument must match, anywhere in the args.
    #[serde(default)]
    pub args_any: Vec<String>,
}

/// Why a command could not be turned into segments.
///
/// Every variant means "this policy cannot speak about the command"; none of
/// them means "safe". Callers should surface the message and ask the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// The command exceeds MAX_COMMAND_LEN.
    #[error("command is {len} bytes, over the {max} byte policy limit")]
    TooLong {
        /// Actual length in bytes.
        len: usize,
        /// Configured ceiling.
        max: usize,
    },
    /// A quote was opened and never closed.
    #[error("unterminated {quote} quote in command")]
    UnterminatedQuote {
        /// The quote character that stayed open.
        quote: char,
    },
    /// A '>', '>>' or '<' operator has no target.
    #[error("redirection at end of command has no target")]
    DanglingRedirect,
    /// '&&', '||' or '|' is not followed by a command.
    #[error("separator {sep} is not followed by a command")]
    DanglingOperator {
        /// The separator, for the message.
        sep: &'static str,
    },
    /// Two separators with no command between them, or a leading separator.
    #[error("empty command between separators")]
    EmptySegment,
    /// A command substitution was opened and never closed, so the command it
    /// would run is unknown. v3.0.6 P0-1: this used to be tokenized as an
    /// ordinary word, which let a prefix allow rule speak for a command it
    /// never saw.
    #[error("unterminated command substitution starting with {what}")]
    UnclosedSubstitution {
        /// The opening spelling: "$(", "$((" or a backtick.
        what: &'static str,
    },
    /// Substitutions nested deeper than MAX_SUBSTITUTION_DEPTH. Bounded so a
    /// hostile command cannot exhaust the stack; the caller asks the user.
    #[error("command substitution nested deeper than {max} levels")]
    TooDeepNesting {
        /// The ceiling this parser applies.
        max: usize,
    },
}

/// A rule set plus the decision function over it.
///
/// The policy holds no state and reads nothing global; two policies built from
/// the same rules always decide the same way. Precedence inside one segment is
/// Deny > Ask > Allow, and then the more specific rule wins; ties keep the
/// earlier rule in the list, so the outcome depends on nothing but the rule
/// order the caller supplied.
#[derive(Debug, Clone, Default)]
pub struct Policy {
    rules: Vec<Rule>,
}

/// Environment variable naming the command prefixes a segment may run without
/// asking the user.
///
/// The syntax and the source are shared with crate::permission_rules: one
/// semicolon-separated list of command prefixes in CLOSE_PERMISSION_ALLOW (and
/// its DENY counterpart). One configuration, two readings -- the prefix table
/// answers for the WHOLE command string, this module answers for each simple
/// command inside it.
pub const ALLOW_ENV: &str = "CLOSE_PERMISSION_ALLOW";

/// Deny counterpart of [`ALLOW_ENV`]; a deny prefix always wins.
pub const DENY_ENV: &str = "CLOSE_PERMISSION_DENY";

/// Serde adapter: Verdict lives in crate::permission_rules and carries no serde
/// derives of its own, but a rule file has to spell the action out.
mod verdict_serde {
    use super::Verdict;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(verdict: &Verdict, serializer: S) -> Result<S::Ok, S::Error> {
        let name = match verdict {
            Verdict::Allow => "allow",
            Verdict::Ask => "ask",
            Verdict::Deny => "deny",
        };
        name.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Verdict, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "allow" => Ok(Verdict::Allow),
            "ask" => Ok(Verdict::Ask),
            "deny" => Ok(Verdict::Deny),
            other => Err(<D::Error as serde::de::Error>::custom(format!(
                "unknown rule action {other:?}"
            ))),
        }
    }
}

/// A shell operator the tokenizer recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// '&&'
    And,
    /// '||'
    Or,
    /// ';', a newline, or a background '&'
    Semi,
    /// '|'
    Pipe,
    /// '>' -- write, truncating.
    Out,
    /// '>>' -- write, appending.
    Append,
    /// '<' or '<<' -- read. Consumed, never recorded.
    In,
}

/// One lexical unit. Words carry no quoting metadata, because quotes are already
/// resolved and nothing downstream needs to know how a value was spelled.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    /// A literal word.
    Word(String),
    /// An operator.
    Op(Op),
}

/// The words and redirects of one simple command.
#[derive(Debug, Default)]
struct Slot {
    words: Vec<String>,
    redirects: Vec<Redirection>,
}

/// Wrappers that stand in front of the program that actually runs.
const WRAPPERS: [&str; 9] = [
    "sudo", "doas", "env", "time", "nohup", "command", "exec", "nice", "stdbuf",
];

mod policy;
mod risk;
mod tokenize;

use policy::action_rank;
use policy::basename;
use policy::glob_matches;
use policy::prefix_rule;
use policy::subcommand;
pub use policy::worst_verdict;
use risk::build_segment;
use tokenize::flush_sep;
use tokenize::flush_word;
use tokenize::group;
pub use tokenize::has_command_substitution;
use tokenize::is_assignment;
use tokenize::scan_arith;
use tokenize::scan_balanced;
use tokenize::scan_tick;
use tokenize::separator_count;
use tokenize::skip_wrapper_flags;
use tokenize::strip_wrappers;
use tokenize::substitution;
use tokenize::tokenize;
use tokenize::wrapper_value_flags;

#[cfg(test)]
mod p0_v311_tests;
#[cfg(test)]
mod tests;
