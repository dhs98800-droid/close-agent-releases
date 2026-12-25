//! v1.1.0 (P0-1) — the per-wire system-prompt contract.
//!
//! Before this module the product shipped ONE generic prompt
//! (agent::DEFAULT_SYSTEM_PROMPT) plus a pile of discipline blocks, so the
//! behaviour boundary a model actually saw was whatever that text happened to
//! say — and every model got the same text. the reference implementation keeps one system prompt per
//! model family (the reference system prompt, …), each with the same seven
//! sections, so the boundary is written down instead of hoped for.
//!
//! This module is the lookup table for that design: a wire string in, one
//! contract out, and the same seven section titles in all of them. The prose
//! lives in close-core/prompts/*.md — plain files, so a reviewer reads the
//! contract without reading Rust and a diff to it is a content diff.
//!
//! The selection rule is deliberately fail-safe: an unknown wire gets the
//! local contract, which is the most restrictive one (fewest tools, fewest
//! steps, most self-checks). A wrong guess must never hand a model MORE
//! autonomy than its wire was tested with.

/// OpenAI-family contract: apply_patch edits + an explicit command-approval
/// gate.
pub const OPENAI_PROMPT: &str = include_str!("../prompts/openai.md");

/// Anthropic-family contract: read-before-write, minimal edits.
pub const ANTHROPIC_PROMPT: &str = include_str!("../prompts/anthropic.md");

/// Local / unknown contract: few tools, few steps, self-check first. Also the
/// fallback for every wire this module does not recognise.
pub const LOCAL_PROMPT: &str = include_str!("../prompts/local.md");

/// The seven sections every contract must carry, in this order.
///
/// The list is the contract's schema: the v110_prompt_pack test fails when one
/// of these headings disappears from any file, so a contract cannot silently
/// lose the section that makes its model stop, edit, verify or report.
pub const REQUIRED_SECTIONS: &[&str] = &[
    "## 1. Identity and Tone",
    "## 2. Autonomy and Stopping Conditions",
    "## 3. Editing Protocol",
    "## 4. Approval and Sandbox",
    "## 5. Verification and Evidence",
    "## 6. Final Answer Format",
    "## 7. Prohibitions",
];

/// The seven section titles, in order.
pub fn required_sections() -> &'static [&'static str] {
    REQUIRED_SECTIONS
}

/// The wire families that have a contract of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireFamily {
    OpenAi,
    Anthropic,
    Local,
}

impl WireFamily {
    /// The stable name used in tests and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            WireFamily::OpenAi => "openai",
            WireFamily::Anthropic => "anthropic",
            WireFamily::Local => "local",
        }
    }
}

/// Map a wire_api setting to its contract family.
///
/// Accepted spellings are the ones the product actually writes: the settings UI
/// stores bare openai / anthropic / local, vendor presets may leave the field
/// empty ("auto"), and a hand-edited config can carry any casing or padding.
/// Matching is therefore trim + lowercase, with a few aliases that name the
/// same wire.
///
/// Anything else — empty, "gemini", a typo, a future wire — falls back to
/// WireFamily::Local. That is a safety rule, not a default: local is the
/// contract with the fewest tools, the fewest steps and the most self-checks,
/// so an unrecognised wire can only ever be given the narrower boundary.
pub fn family_for(wire_api: &str) -> WireFamily {
    match wire_api.trim().to_ascii_lowercase().as_str() {
        "openai" | "openai-compatible" | "openai_compatible" | "oai" => {
            WireFamily::OpenAi
        }
        "anthropic" | "claude" => WireFamily::Anthropic,
        "local" | "ollama" | "llama.cpp" | "llamacpp" | "vllm" | "lmstudio" => WireFamily::Local,
        _ => WireFamily::Local,
    }
}

/// The contract text for wire_api.
///
/// Never panics and never returns an empty string: every input resolves to one
/// of the three files through family_for.
pub fn prompt_for_wire(wire_api: &str) -> &'static str {
    match family_for(wire_api) {
        WireFamily::OpenAi => OPENAI_PROMPT,
        WireFamily::Anthropic => ANTHROPIC_PROMPT,
        WireFamily::Local => LOCAL_PROMPT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_unknown_wires_fall_back_to_local() {
        for w in ["", "  ", "gemini", "mistral", "some-new-wire", "OpenAIX"] {
            assert_eq!(family_for(w), WireFamily::Local, "wire {w:?}");
        }
    }

    #[test]
    fn known_wires_and_spellings_map_to_their_own_family() {
        for w in ["openai", " OpenAI ", "OpenAI-Compatible", "oai"] {
            assert_eq!(family_for(w), WireFamily::OpenAi, "wire {w:?}");
        }
        for w in ["anthropic", "ANTHROPIC", "claude"] {
            assert_eq!(family_for(w), WireFamily::Anthropic, "wire {w:?}");
        }
        for w in ["local", "Ollama", "vllm"] {
            assert_eq!(family_for(w), WireFamily::Local, "wire {w:?}");
        }
    }

    #[test]
    fn every_wire_yields_a_non_empty_contract() {
        for w in ["", "openai", "anthropic", "local", "gemini", "nonsense"] {
            assert!(!prompt_for_wire(w).trim().is_empty(), "wire {w:?}");
        }
    }
}
