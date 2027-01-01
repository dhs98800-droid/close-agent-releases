//! v5.2.0 — Set A single-charter prompt pack contract.
//!
//! All wire families share ONE normal-loop charter (`prompts/normal.md`).
//! Properties pinned here:
//!   1. every wire (and unknown wires) builds the exact same Set A system prompt;
//!   2. all six required headings appear once, in order, with non-empty bodies;
//!   3. `Verification and Evidence` and retired doctrine never return;
//!   4. assembled prompt stays inside tightened character and token budgets;
//!   5. FNV-1a snapshot hashes (identical across wires by design).

use close_core::agent::{build_system_prompt, build_system_prompt_for_wire};
use close_core::config::AutonomyLevel;
use close_core::prompt_pack::{required_sections, NORMAL_PROMPT, REQUIRED_SECTIONS};

const WIRES: [&str; 3] = ["openai", "anthropic", "local"];

/// Tightened from 15_800 in v5.2.0 (Set A is a single charter + compact manual).
const ASSEMBLED_PROMPT_CEILING: usize = 12_500;
const CONTRACT_MIN_CHARS: usize = 1_500;
const CONTRACT_MAX_CHARS: usize = 8_000;

fn empty_workspace() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir for the prompt build")
}

fn assembled(wire: &str) -> String {
    let dir = empty_workspace();
    let cwd = dir.path().to_str().expect("utf8 path");
    build_system_prompt_for_wire(AutonomyLevel::Balanced, cwd, wire)
}

fn normalized(wire: &str) -> String {
    let root = close_core::journal::data_root().to_string_lossy().to_string();
    assembled(wire).replace(&root, "<DATA_ROOT>")
}

fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn section_body<'a>(contract: &'a str, heading: &str) -> Option<&'a str> {
    let start = contract.find(heading)? + heading.len();
    let rest = &contract[start..];
    let end = rest.find("\n#").unwrap_or(rest.len());
    Some(rest[..end].trim())
}

#[test]
fn each_wire_selects_the_single_shared_charter() {
    let base = normalized("openai");
    assert!(base.contains(NORMAL_PROMPT.trim()));
    for w in WIRES {
        assert_eq!(normalized(w), base, "wire {w} must share the single normal charter");
    }
    let dir = empty_workspace();
    let cwd = dir.path().to_str().unwrap();
    let root = close_core::journal::data_root().to_string_lossy().to_string();
    let via_default = build_system_prompt(AutonomyLevel::Balanced, cwd).replace(&root, "<DATA_ROOT>");
    assert_eq!(via_default, base);
}

#[test]
fn unknown_wire_falls_back_to_local_without_panicking() {
    let junk = ["", "   ", "gemini", "OpenAIX", "some-future-wire", "\u{672c}\u{5730}", "openai\u{0}anthropic"];
    for w in junk {
        assert_eq!(normalized(w), normalized("local"), "unknown wire {w:?} still yields Set A");
    }
    let long = "x".repeat(10_000);
    assert_eq!(normalized(&long), normalized("local"));
}

#[test]
fn every_contract_carries_all_required_sections() {
    let sections = required_sections();
    assert_eq!(sections, REQUIRED_SECTIONS);
    assert_eq!(sections.len(), 6, "title + five charter sections");
    let mut last = 0usize;
    for heading in sections {
        let hits = NORMAL_PROMPT.matches(heading).count();
        assert_eq!(hits, 1, "heading {heading:?} must appear once, found {hits}");
        let body = section_body(NORMAL_PROMPT, heading)
            .unwrap_or_else(|| panic!("section {heading:?} has no body"));
        assert!(body.chars().count() >= 40, "section {heading:?} body too short: {body}");
        let at = NORMAL_PROMPT.find(heading).unwrap();
        assert!(at >= last, "section {heading:?} out of order");
        last = at;
    }
    assert!(!NORMAL_PROMPT.contains("Verification and Evidence"));
    assert!(!NORMAL_PROMPT.contains("Stop only when verified"));
}

#[test]
fn contract_length_is_in_range() {
    let n = NORMAL_PROMPT.chars().count();
    assert!(n >= CONTRACT_MIN_CHARS, "charter too short: {n}");
    assert!(n <= CONTRACT_MAX_CHARS, "charter too long: {n}");
}

#[test]
fn every_wire_stays_inside_the_prompt_budget() {
    for w in WIRES {
        let n = normalized(w).chars().count();
        assert!(n < ASSEMBLED_PROMPT_CEILING, "wire {w} prompt {n} chars over {ASSEMBLED_PROMPT_CEILING}");
        assert!(n * 10 / 35 < 7_000, "wire {w} c35 token upper bound >= 7_000 ({n} chars)");
        assert!(n * 10 / 30 < 7_000, "wire {w} c3 token upper bound >= 7_000 ({n} chars)");
    }
}

#[test]
fn assembled_prompt_is_deterministic_for_a_wire() {
    for w in WIRES {
        assert_eq!(normalized(w), normalized(w), "wire {w} is not byte-stable");
    }
}

/// Snapshot hashes of the assembled Set A prompt.
///
/// Re-recorded for v5.2.0 in the clean isolated environment (empty
/// CLOSE_CODE_HOME and CLOSE_CODE_DATA_DIR, no third-party skill packs).
/// Deliberate model-visible changes since v5.1.1:
///   1. the three per-wire contracts were replaced by one shared `normal.md`;
///   2. all discipline/self-audit/verification blocks, DONE_CONTRACT duplicate,
///      Build version line and resident repo_map were removed from the head;
///   3. compact manual (`Tool Facts`) and new lookup INDEX_HEADER, plus updated
///      first sentences of the 11 core tool descriptions in the index.
/// Previous v5.1.1 values: openai 0x6bca_af22_b6eb_0724 /
/// anthropic 0x8576_5430_6d26_3e60 / local 0xf739_7874_8e40_df34.
/// All three wires now intentionally record the SAME new hash.
#[test]
fn assembled_prompt_hash_is_stable_per_wire() {
    // 5.3.0 Set A value (identical for all three wires by design):
    // 0xcc9c_b87c_68da_e0ba. Re-recorded in the same clean isolated environment
    // (empty CLOSE_CODE_HOME/CLOSE_CODE_DATA_DIR, no third-party skill packs) as
    // v5.2.1. Changed by v5.3.0: normal.md rewritten to principles (5,151 ->
    // 4,156 chars), atelier core/cards and manual.md tightened, tool index rows
    // and skill list rows switched to ASCII separators, and the use_skill
    // description neutralized (B-07: no "BEFORE planning or acting" order).
    // Intermediate 5.3.0 value before B-07: 0x0b0f_7e96_00ab_77a9.
    // Previous 5.2.1 value: 0x5b3c_6dc0_e767_e430.
    //
    // 5.3.1 value: 0x5d8f_373a_c7df_7c1d (identical for all three wires).
    // Changed by v5.3.1: the tool index grew by the seven model-visible tools
    // added on the local-core line (mcp_invoke, enter_worktree, exit_worktree,
    // list_agents, send_message, wait_agent, interrupt_agent), so their rows
    // appear in the assembled prompt. No charter, manual or contract text was
    // edited on any wire; the previous 5.3.0 value was 0xcc9c_b87c_68da_e0ba.
    const NEW_SNAPSHOT: u64 = 0x5d8f_373a_c7df_7c1d;
    const SNAPSHOTS: &[(&str, u64)] = &[
        ("openai", NEW_SNAPSHOT),
        ("anthropic", NEW_SNAPSHOT),
        ("local", NEW_SNAPSHOT),
    ];
    let mut failures = Vec::new();
    for (wire, want) in SNAPSHOTS {
        let got = fnv1a64(&normalized(wire));
        if got != *want {
            failures.push(format!("(\"{wire}\", 0x{got:016x})"));
        }
    }
    assert!(
        failures.is_empty(),
        "prompt snapshot drifted; new values:\n{}",
        failures.join("\n")
    );
}
