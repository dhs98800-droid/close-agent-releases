//! v5.2.0 — the single normal-loop charter (Set A), shared by every wire family.
//!
//! Before 5.2.0 the normal loop shipped three separate per-wire contracts with
//! seven fixed sections including a verification/evidence obligation section.
//! 5.2.0 replaces all three with ONE wire-neutral charter, `prompts/normal.md`,
//! so behaviour boundaries no longer drift per provider wire and carry no
//! forced-verification ceremony. Tool-call encoding stays in provider adapters.
//!
//! Set B (Atelier) lives in `crate::atelier_prompts` and is never routed through
//! this module.

/// The single normal-loop system charter, shared verbatim by every wire API.
pub const NORMAL_PROMPT: &str = include_str!("../prompts/normal.md");

/// The title and five section headings every normal-loop charter must carry.
///
/// The v110_prompt_pack test asserts each appears exactly once, in this order,
/// with a non-empty body — so a silent section deletion or the return of a
/// verification-evidence section fails CI.
pub const REQUIRED_SECTIONS: &[&str] = &[
    "# Close Agent (Normal Loop)",
    "## Simplicity and asking",
    "## Trust and safety",
    "## Tools",
    "## Evidence and finishing",
    "## Mode boundary",
];

/// The required section headings, in order.
pub fn required_sections() -> &'static [&'static str] {
    REQUIRED_SECTIONS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_unknown_wires_use_the_single_normal_prompt() {
        for w in ["", "  ", "some-new-wire", "OpenAIX"] {
            let dir = tempfile::tempdir().unwrap();
            let prompt = crate::agent::build_system_prompt_for_wire(
                crate::config::AutonomyLevel::Balanced,
                dir.path().to_str().unwrap(),
                w,
            );
            assert!(prompt.contains(NORMAL_PROMPT.trim()), "wire {w:?} must use the single normal charter");
            assert!(!prompt.contains("Verification and Evidence"), "wire {w:?}");
        }
    }

    #[test]
    fn known_wires_and_spellings_all_yield_the_same_charter() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        for w in ["openai", " OpenAI ", "OpenAI-Compatible", "anthropic", "ANTHROPIC", "local", "Ollama"] {
            let prompt = crate::agent::build_system_prompt_for_wire(
                crate::config::AutonomyLevel::Balanced,
                cwd,
                w,
            );
            assert!(prompt.starts_with(NORMAL_PROMPT.trim()), "wire {w:?} head drifted");
        }
    }

    #[test]
    fn normal_prompt_is_non_empty_and_has_all_required_sections() {
        assert!(!NORMAL_PROMPT.trim().is_empty());
        assert_eq!(REQUIRED_SECTIONS.len(), 6);
        for heading in REQUIRED_SECTIONS {
            assert_eq!(NORMAL_PROMPT.matches(heading).count(), 1, "{heading}");
        }
        assert!(!NORMAL_PROMPT.contains("Verification and Evidence"));
    }
}
