//! v1.1.0 (P0-1) — the per-wire prompt contract.
//!
//! The product used to ship ONE generic system prompt, so every model got the
//! same boundary: the same editing protocol, the same autonomy, the same
//! answer format, whether it could even use apply_patch or not. the reference implementation keeps a
//! system prompt per model family with the same seven sections; this test is
//! what makes that a contract instead of a convention.
//!
//! Four properties are pinned here:
//!   1. a wire selects its own file, and an unknown wire falls back (never
//!      panics, never widens);
//!   2. every file carries all seven sections — delete one and this fails;
//!   3. the assembled prompt is byte-stable for a given wire (snapshot hash);
//!   4. a contract stays a readable size — too short means it says nothing,
//!      too long means it is padding the context on every single turn.

use close_core::agent::build_system_prompt_for_wire;
use close_core::config::AutonomyLevel;
use close_core::prompt_pack::{
    family_for, prompt_for_wire, required_sections, WireFamily, ANTHROPIC_PROMPT, LOCAL_PROMPT,
    OPENAI_PROMPT,
};

const WIRES: [&str; 3] = ["openai", "anthropic", "local"];

/// The prompt_budget.rs ceiling: a contract layer may not push the assembled
/// prompt past it. Mirrored here so the per-wire paths are bounded too — the
/// budget test only measures the fallback wire.
const ASSEMBLED_PROMPT_CEILING: usize = 15_800;

/// A contract must be substantial enough to state seven rules, and short
/// enough that it is a contract rather than a manual.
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

/// The assembled prompt with the one machine-dependent path masked out.
///
/// journal/trash live under the Close data root, so the raw prompt differs per
/// machine. Everything else in it is a fact about this binary, which is what
/// makes a hard-coded hash a meaningful snapshot.
fn normalized(wire: &str) -> String {
    let root = close_core::journal::data_root().to_string_lossy().to_string();
    assembled(wire).replace(&root, "<DATA_ROOT>")
}

/// FNV-1a 64: tiny, dependency-free and version-independent, so a snapshot is
/// comparable across toolchains (DefaultHasher is not).
fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The body of one section: text from its heading to the next heading.
fn section_body<'a>(contract: &'a str, heading: &str) -> Option<&'a str> {
    let start = contract.find(heading)? + heading.len();
    let rest = &contract[start..];
    let end = rest.find("\n## ").unwrap_or(rest.len());
    Some(rest[..end].trim())
}

#[test]
fn each_wire_selects_its_own_contract() {
    assert_eq!(prompt_for_wire("openai"), OPENAI_PROMPT, "openai wire");
    assert_eq!(prompt_for_wire("anthropic"), ANTHROPIC_PROMPT, "anthropic wire");
    assert_eq!(prompt_for_wire("local"), LOCAL_PROMPT, "local wire");
    // Normalisation: the settings UI and hand-edited configs differ in casing
    // and padding, not in intent.
    assert_eq!(prompt_for_wire(" OpenAI "), OPENAI_PROMPT);
    assert_eq!(prompt_for_wire("ANTHROPIC"), ANTHROPIC_PROMPT);
    // The three files must actually differ — three copies of one text would
    // satisfy "a file per wire" while delivering nothing.
    assert_ne!(OPENAI_PROMPT, ANTHROPIC_PROMPT);
    assert_ne!(OPENAI_PROMPT, LOCAL_PROMPT);
    assert_ne!(ANTHROPIC_PROMPT, LOCAL_PROMPT);
    // And the assembled prompt really carries the selected file.
    for w in WIRES {
        assert!(
            assembled(w).contains(prompt_for_wire(w)),
            "the assembled prompt for wire {w} must contain its contract"
        );
    }
}

#[test]
fn unknown_wire_falls_back_to_local_without_panicking() {
    let junk = [
        "",
        "   ",
        "gemini",
        "OpenAIX",
        "some-future-wire",
        "本地",
        "openai\u{0}anthropic",
    ];
    for w in junk {
        assert_eq!(family_for(w), WireFamily::Local, "wire {w:?} must fall back");
        assert_eq!(prompt_for_wire(w), LOCAL_PROMPT, "wire {w:?} must fall back");
    }
    // A fallback is only a fallback if the assembled prompt is the local one.
    assert_eq!(normalized("gemini"), normalized("local"));
    // A very long unknown string must not blow up either.
    let long = "x".repeat(10_000);
    assert_eq!(family_for(&long), WireFamily::Local);
    assert_eq!(prompt_for_wire(&long), LOCAL_PROMPT);
}

#[test]
fn every_contract_carries_all_seven_sections() {
    let sections = required_sections();
    assert_eq!(sections.len(), 7, "the contract has seven sections");

    for (wire, contract) in [
        ("openai", OPENAI_PROMPT),
        ("anthropic", ANTHROPIC_PROMPT),
        ("local", LOCAL_PROMPT),
    ] {
        for heading in sections {
            let hits = contract.matches(heading).count();
            assert_eq!(
                hits, 1,
                "contract {wire}: section {heading:?} appears {hits} times, want exactly 1"
            );
            let body = section_body(contract, heading)
                .unwrap_or_else(|| panic!("contract {wire}: section {heading:?} has no body"));
            assert!(
                body.chars().count() >= 40,
                "contract {wire}: section {heading:?} is empty or a placeholder ({} chars)",
                body.chars().count()
            );
        }
        // The sections must appear in the documented order: a contract whose
        // "禁止事项" sits before "身份与语气" reads as a different document.
        let mut last = 0usize;
        for heading in sections {
            let at = contract.find(heading).expect("section present");
            assert!(at >= last, "contract {wire}: {heading:?} is out of order");
            last = at;
        }
    }
}

#[test]
fn contract_length_is_in_range() {
    for (wire, contract) in [
        ("openai", OPENAI_PROMPT),
        ("anthropic", ANTHROPIC_PROMPT),
        ("local", LOCAL_PROMPT),
    ] {
        let n = contract.chars().count();
        assert!(
            n >= CONTRACT_MIN_CHARS,
            "contract {wire} is {n} chars: too short to be a contract"
        );
        assert!(
            n <= CONTRACT_MAX_CHARS,
            "contract {wire} is {n} chars: padding the context on every turn"
        );
    }
}

#[test]
fn every_wire_stays_inside_the_prompt_budget() {
    // The budget test measures the fallback wire only. An openai/anthropic
    // contract that quietly grew must fail here, not in production.
    for w in WIRES {
        let n = normalized(w).chars().count();
        assert!(
            n < ASSEMBLED_PROMPT_CEILING,
            "assembled prompt for wire {w} is {n} chars, over the {ASSEMBLED_PROMPT_CEILING} budget"
        );
    }
}

#[test]
fn assembled_prompt_is_deterministic_for_a_wire() {
    // Two builds of the same (wire, cwd) must be byte-identical: the prompt is
    // the cached prefix on every provider, so a wobble here costs tokens on
    // every turn.
    for w in WIRES {
        assert_eq!(normalized(w), normalized(w), "wire {w} is not byte-stable");
    }
}

/// Snapshot hashes of the assembled prompt, per wire.
///
/// A change here is a change to what EVERY model of that wire is told. Update
/// it only for a deliberate contract edit, and say why in the commit message.
#[test]
fn assembled_prompt_hash_is_stable_per_wire() {
    // v1.1.0 merge note: the assembled prompt carries the builtin tool index,
    // so registering `apply_patch` (39 -> 40 tools, P0-2) moves all three
    // hashes. That is a deliberate change to what every model is told; the
    // values below were re-recorded from the merged tree on 2026-11-29.
    // Release note: the assembled prompt carries the version string, so every
    // version bump moves all three hashes. Re-recorded for 1.1.1 (previous
    // values pinned 1.1.0). Any other drift is a contract change and needs a
    // reason here.
    //
    // Re-recorded for 1.1.4 (same procedure: setting CORE_VERSION back to
    // "1.1.3" reproduced the previous three hashes exactly, so no prompt text
    // moved with this bump — only the version string).
    //
    // Re-recorded for 1.1.3. Verified first that the drift is the version
    // string alone: setting CORE_VERSION back to "1.1.2" reproduces the previous
    // three hashes exactly, so no prompt text moved with this bump.
    // Re-recorded for 1.1.6 (verified: CORE_VERSION 1.1.5 reproduces the previous
    // three hashes). Only the version string moved, no prompt text.
    //
    // Re-recorded for 1.1.7 (verified: CORE_VERSION 1.1.6 reproduces the previous
    // three hashes). 1.1.7 adds no prompt text, no tool and no skill: the
    // assembled prompt is byte-identical apart from the version string.
    //
    // Re-recorded for 1.1.8 (verified the same way: CORE_VERSION "1.1.7"
    // reproduces the three values above exactly). 1.1.8 is a frontend-only fix —
    // the content viewer moved to a top-layer <dialog> — so no prompt text, tool
    // or skill moved either; only the version string in the assembled prompt.
    //
    // Re-recorded for 1.1.9 (verified the same way: with CORE_VERSION "1.1.8"
    // this test passes against the three 1.1.8 values above, so nothing but the
    // version string moved). 1.1.9 is frontend-only tooling — the outcome card
    // and a tap-target pass — no prompt text, tool or skill changed.
    //
    // Re-recorded for 1.1.10 (verified the same way: with CORE_VERSION "1.1.9"
    // the three 1.1.9 values above still pass, so only the version string in the
    // assembled prompt moved). 1.1.10 adds the CLI launch contract and touches no
    // prompt text, tool or skill.
    //
    // Re-recorded for 1.1.12 (verified the same way: with CORE_VERSION "1.1.11"
    // the three 1.1.11 values above still pass, reproduced here on 1.1.12). 1.1.12
    // gives the terminal the app's feature set — session list, settings sheet,
    // `ask_user`, the todo checklist — and changes no prompt text, tool or skill.
    // Re-recorded for 1.1.13 (verified the same way: with CORE_VERSION "1.1.12"
    // the three 1.1.12 values above still pass). 1.1.13 closes the terminal/app
    // gap — session, settings, plan, jobs, undo, changes, files, allowlist and
    // `ask --session` — and changes no prompt text, tool or skill.
    // Re-recorded for 1.1.16 (verified the same way: with CORE_VERSION "1.1.15"
    // the three values above still pass). 1.1.16 carries the profile's
    // `reasoning`/`effort` into the terminal's agent; it changes no prompt text,
    // tool or skill.
    // Re-recorded for 1.1.14 (same check: CORE_VERSION "1.1.13" + this file from
    // the 1.1.13 commit still passes). 1.1.14 fixes what the 1.1.13 review
    // blocked: `ask --session` resolves and rejects ids, a turn mints a journal
    // task id so `undo`/`changes` see terminal work, and a Plan-mode turn stores
    // its plan. No prompt text, tool or skill changed.
    // Re-recorded for 1.1.18 (verified the same way: with CORE_VERSION "1.1.17"
    // the three 1.1.17 values above still pass). 1.1.18 is terminal-only —
    // the persistence outcome of a thinking/effort change now reaches the
    // status line — and changes no prompt text, tool or skill.
    // Re-recorded for 1.1.20 (verified the same way: with CORE_VERSION "1.1.19"
    // the three 1.1.19 values above still pass, so only the version string in
    // the assembled prompt moved). 1.1.20 is terminal-only: the task checklist
    // scrolls instead of hiding its tail behind "+N more". No prompt text, tool
    // or skill changed.
    // Re-recorded for 1.1.21 (verified the same way: with CORE_VERSION "1.1.20"
    // the three 1.1.20 values above still pass, so only the version string in
    // the assembled prompt moved). 1.1.21 is presentation only — the app's empty
    // screen centres the composer under the greeting, the model name moves to the
    // top-right chip alone, and the terminal's composer gets a viewport. No
    // prompt text, tool or skill changed.
    //
    // Re-recorded for 1.1.22. The drift is deliberate and has three named causes:
    //  1. three new built-in tools (consult_advisor / use_skill / view_task) add
    //     three rows to the injected tool index and the generated manual;
    //  2. the version string in the assembled prompt moved 1.1.21 -> 1.1.22;
    //  3. the skill INDEX is appended after the manual. With no third-party
    //     pack installed it is the empty string, so it contributes no bytes —
    //     a reviewer can verify that by installing nothing and reproducing
    //     these values.
    //
    // Re-recorded for 1.2.0: the version string in the assembled prompt moved
    // 1.1.22 -> 1.2.0. No prompt text, tool or skill changed with this bump —
    // the advisor/skills/ledger tools were already in the 1.1.22 index, and the
    // 1.2.0 additions (the settings pane, the standing metrics strip) are
    // frontend-only. A reviewer can reproduce the 1.1.22 values by setting
    // CORE_VERSION back to "1.1.22".
    //
    // Re-recorded for 1.3.0: the version string moved 1.2.0 -> 1.3.0. No prompt
    // text, tool or skill changed with this bump (the 1.3.0 work is model
    // hygiene, skill parsing and session management). Setting CORE_VERSION back
    // to "1.2.0" reproduces the previous three values.
    //
    // Re-recorded for 1.3.5: the version string moved 1.3.4 -> 1.3.5. The only
    // prompt change in this release is nothing at all — the updater is a
    // service, not a tool, so the model's manual is untouched. Setting
    // CORE_VERSION back to "1.3.4" reproduces the previous three values.
    //
    // Re-recorded for 1.4.0: the version string moved 1.3.5 -> 1.4.0. The agent
    // tool manual is UNCHANGED: the sidebar, the Close item panel, the /api/items
    // routes and `close item` are UI/CLI surfaces, not agent tools. Setting
    // CORE_VERSION back to "1.3.5" reproduces all three previous values: every
    // wire's assembled prompt carries `Build: Close Agent v<CORE_VERSION>`.
    //
    // Re-recorded for 1.5.0: one bullet was added to §6 of all three contracts
    // ("lead with the outcome; do not narrate the tool process"). That is a real
    // content change, so all three wires move. Setting CORE_VERSION back to
    // "1.4.0" reproduces the previous three values only if that bullet is also
    // removed. The values below are for 1.5.0 (bullet + version string).
    //
    // Re-recorded for 1.6.0: only the version string moved; the tool manual did
    // not change (the parity work is documentation plus the winreg removal).
    // Setting CORE_VERSION back to "1.5.0" reproduces the previous three values.
    // Re-recorded for 1.6.1: version string only (the Close summary/fold work is
    // runtime behavior, not part of the tool manual).
    // Re-recorded for 1.6.2: version string only again (a new Close conversation
    // is a server route plus a sidebar predicate, not an agent tool).
    // Re-recorded for 1.7.0: version string only. Chat folders, the tool-run
    // receipt and the Close list entry are UI/server surfaces; no agent tool was
    // added, renamed or re-documented.
    // Re-recorded for 2.0.0: version string again. The wire contracts themselves
    // did not change; what changed is DEFAULT_SYSTEM_PROMPT (the goal/act
    // contract), which is prepended to every wire, plus the compaction
    // checkpoint protocol, which is runtime behaviour rather than manual text.
    // Re-recorded for 2.1.0: version string only. The 2.1 change is a safety
    // false-positive fix (prose args no longer scanned for protected paths), so
    // no tool was added, renamed or re-documented.
    // Re-recorded for 2.2.0: version string only. The 2.2 work is infrastructure
    // (app-server, worktree, PTY, MCP registry, paging); no agent tool was added,
    // renamed or re-documented on the wire.
    // Re-recorded for 2.2.1: version string only; the 2.2.1 change is a Cargo
    // feature split (platform-native), not a change to any wire contract.
    //
    // Re-recorded for v3.0 (#14): one named content change, INLINE_CHART_PROMPT,
    // interpolated right after INLINE_FILE_LINKS_PROMPT in every wire's prompt —
    // an answer may now carry a fenced chart, and a fence the model was never
    // told about is a feature nobody can invoke. No tool was added, renamed or
    // re-documented, and the version string did not move. To confirm the drift is
    // exactly that block, delete the {INLINE_CHART_PROMPT} line and re-run: the
    // previous three values come back byte for byte.
    // Re-recorded for v3.0 P2/P5: TWO named content changes, both in every
    // wire's prompt:
    //  1. CONTEXT_SELF_PROMPT, interpolated after INLINE_CHART_PROMPT - the
    //     model is told it can measure its own window and open a fresh one;
    //  2. three new built-in tools (`context_budget`, `new_context_window`,
    //     `generate_image`) enter the injected tool index and the generated
    //     manual.
    // No tool was re-documented in the manual text (all three are described by
    // their own spec strings), and the version string did not move. To confirm
    // the drift is exactly these two, remove the {CONTEXT_SELF_PROMPT} line AND
    // the three tool names from BUILTIN_TOOL_NAMES, then re-run: the previous
    // three values come back byte for byte.
    // Re-recorded for v3.0.4: the ONLY change is the version string itself
    // (CORE_VERSION 3.0.3 -> 3.0.4), which the prompt carries in its header.
    // NO assertion was relaxed and no wording moved. To confirm: set
    // CORE_VERSION back to "3.0.3" and re-run - the previous three values
    // (0x60b404edde6c5f7e / 0x9cb5e3f0b9a8b570 / 0x62646f89983c29df) come
    // back byte for byte.
    // Re-recorded for v3.0.5: the ONLY change is the version string itself
    // (CORE_VERSION 3.0.4 -> 3.0.5), which the prompt carries in its header.
    // NO assertion was relaxed and no wording moved. To confirm: set
    // CORE_VERSION back to "3.0.4" and re-run - the previous three values
    // (0x4d4b3d889957f839 / 0x13d94826a3830567 / 0x6b5884b9f59d2308) come
    // back byte for byte.
    // v3.0.6: re-recorded. THREE edits land in the assembled prompt, and only
    // these three:
    //   1. the manual stopped teaching HIDDEN tool names (`smart_context` /
    //      `smart_grep` / `smart_read` / `screenshot` / `browser` /
    //      `show_image`) and started naming the exposed entry points the model
    //      can actually call;
    //   2. the loaded-schema promise now says it spans the whole conversation,
    //      which is true because the schema set is shared across the turns of a
    //      session (see `AgentConfig::loaded_tools`);
    //   3. the prose was tightened in the same edit so the assembled prompt stays
    //      under `prompt_budget`'s 16_100-char ceiling — the ceiling was NOT
    //      raised, the words were cut.
    // The search paragraph deliberately carries NO capability claim: which
    // engine `grep_files` uses is that tool's own contract, not the manual's.
    //
    // Re-recorded once more when M1 added `context_checkpoint`: the tool index
    // is rendered from the registry, so one new row is one new line in the
    // assembled prompt. That is the ONLY difference from the previous set.
    // Re-recorded for 3.0.6: the ONLY drift is the version string in the
    // prompt header. Verified the repo's usual way — setting CORE_VERSION back
    // to "3.0.5" reproduces the previous three values exactly (openai
    // 0x8915_3f47_1105_baf3 / anthropic 0x754c_fddf_3ef3_82d9 / local
    // 0x80f2_a1e5_e69f_6c1c) and the test passes against them, so the eight
    // fix branches did not move the prompt at all.
    // Re-recorded for 3.0.7: the ONLY change is the version string again
    // (CORE_VERSION 3.0.6 -> 3.0.7), which the prompt carries in its header.
    // Verified the same way, in an ISOLATED CARGO_TARGET_DIR: set CORE_VERSION
    // back to "3.0.6" and the previous three values (openai
    // 0xbcde_3cdc_61ac_12f6 / anthropic 0x1eb0_2254_e41c_9378 / local
    // 0xb836_44b6_089b_3fcd) come back byte for byte — the test passed against
    // them untouched. No assertion was relaxed and no wording moved.
    // Re-recorded for 3.0.8: the ONLY change is the version string again
    // (CORE_VERSION 3.0.7 -> 3.0.8), which the prompt carries in its header.
    // Verified the same way, in an ISOLATED CARGO_TARGET_DIR: set CORE_VERSION
    // back to "3.0.7" and the previous three values (openai
    // 0x56f9_087d_1200_56e9 / anthropic 0xca74_7f8e_7159_5463 / local
    // 0xed07_36fa_f54f_268a) come back byte for byte — the test passed against
    // them untouched. No assertion was relaxed and no wording moved.
    // Re-recorded for 3.0.9: the ONLY change is the version string again
    // (CORE_VERSION 3.0.8 -> 3.0.9), which the prompt carries in its header.
    // Verified the same way, in an ISOLATED CARGO_TARGET_DIR: set CORE_VERSION
    // back to "3.0.8" and the previous three values (openai
    // 0x78e8_1b51_cb98_4d2c / anthropic 0x6603_28e8_40ff_3b4a / local
    // 0x1427_4f73_e083_5da3) come back byte for byte. No assertion was relaxed
    // and no wording moved.
    // Re-recorded for 3.1.0: the ONLY change is the version string again
    // (CORE_VERSION 3.0.10 -> 3.1.0), which the prompt carries in its header.
    // Verified the same way, in an ISOLATED CARGO_TARGET_DIR: set CORE_VERSION
    // back to "3.0.10" and the previous three values (openai
    // 0xcc16_30c1_5fda_93b3 / anthropic 0xd42d_58be_2092_5f75 / local
    // 0xb20d_8ef8_f31d_eb0e) come back byte for byte — the test passed against
    // them untouched. No assertion was relaxed and no wording moved.
    // Re-recorded for 3.1.1: TWO named changes since the 3.1.0 set.
    //  1. ee13510 tightened TODO_DISCIPLINE_PROMPT ("every other item pending —
    //     never pre-mark a step completed"), which every wire's prompt carries;
    //     this is what turned the 3.1.0 snapshot red on main before the bump.
    //  2. the version string itself (CORE_VERSION 3.1.0 -> 3.1.1), carried in
    //     the prompt header.
    // NO assertion was relaxed and no wording moved. Verified the same way:
    // with CORE_VERSION set back to "3.1.0" (TODO_DISCIPLINE_PROMPT unchanged)
    // the three pre-bump values (openai 0x8507_c425_dcfd_a279 / anthropic
    // 0x9c33_f734_8a76_d29b / local 0x50cf_99bc_d077_93a6) come back byte for
    // byte — so the version bump moves nothing but the header string.
    // Re-recorded for v3.1.2 (automation parity): TWO named changes, no
    // assertion relaxed and no wording of the wire contracts moved.
    //  1. thirteen new built-in tools (schedule_create/list/view/edit,
    //     get_goal/create_goal/update_goal, team_task_create/list/get/update,
    //     workflow, ralph) enter the injected tool index and the generated
    //     manual — one row each, the same price every added tool pays;
    //  2. close-core/manual.md section 5 was tightened (same rules, shorter
    //     prose) so the assembled prompt stays under prompt_budget's 16100-char
    //     ceiling while those rows are added. Section 5 avoids naming a hidden
    //     tool in backticks (v306_tool_surface::the_manual_teaches_only_names_the_model_can_call).
    // The 3.1.1 values were 0x0e09_c035_8274_a462 / 0xaf72_e7e8_84b4_a2ac /
    // 0x2565_90a8_a1ee_e8dd; reverting BUILTIN_TOOL_NAMES and manual §5
    // reproduces them byte for byte.
    // Re-recorded for v4.0.0 (10-branch integration): THREE named changes, no
    // assertion relaxed and no wording of the wire contracts moved.
    //  1. the injected tool index now lists 83 registered tools instead of 60:
    //     automation's 13 (schedule_* / goal / team_task_* / workflow / ralph)
    //     plus tools-parity's 23 reference-parity families;
    //  2. close-core/manual.md was merged from both branches (tools-parity's
    //     shorter §5 and the automation wording);
    //  3. the version string itself (CORE_VERSION 3.1.1 -> 4.0.0).
    // The 3.1.2-automation values were 0xf208_079b_bed2_8094 /
    // 0x0209_3632_bede_0da2 / 0x317a_8221_000b_0a79.
    // Re-recorded for v4.0.1 (model-facing English): the three wire contracts
    // (close-core/prompts/*.md) were rewritten from Chinese into English with
    // the same seven sections and the same rules; the manual, the chart example
    // and a few shared discipline blocks were tightened so the assembled prompt
    // still fits every existing character ceiling (close-core < 19_000,
    // per-wire < 15_800, shared surface < 21_500). No version string moved
    // (version stays 4.0.0 on this branch); this is a deliberate content change
    // to what every model is told. The previous 4.0.0 values were
    // openai 0x42d0_ce20_29ad_0a47 / anthropic 0x803a_68cb_39ea_0119 /
    // local 0x5528_bc44_d3c7_ce38.
    // Re-recorded for v4.0.1 (version bump): ONE named change since the
    // model-facing English re-record — the version string itself carried in
    // the prompt header (CORE_VERSION 4.0.0 -> 4.0.1). No wording of the wire
    // contracts or tool descriptions moved. The 4.0.1-model-english values were
    // openai 0x10e3_dc68_07c3_2a1b / anthropic 0xa6c0_a70b_a483_46a9 /
    // local 0x0e68_2b30_5aab_682b; no assertion was relaxed.
    // Re-recorded for v4.0.4: the version string carried in the prompt header
    // moved (CORE_VERSION 4.0.3 -> 4.0.4). The 4.0.4 config-mapping fix does
    // not alter wire contracts or tool descriptions. The 4.0.3 values were
    // openai 0x57cd_4b96_773c_df72 / anthropic 0x498f_c301_f018_bda4 /
    // local 0x82db_216d_f645_f742; no assertion was relaxed or removed.
    // Re-recorded for v4.1.0 (smart skills + version bump): deliberate
    // model-visible changes, no assertion relaxed or removed:
    //  1. the skill catalog header/instructions now say "AVAILABLE SKILLS
    //     (use_skill)" and require use_skill FIRST on a match; the bundled
    //     office pack gained when_to_use/triggers lines;
    //  2. the version string moved (CORE_VERSION 4.0.4 -> 4.1.0);
    //  3. the shared prompt blocks were tightened (same English sentences and
    //     the same rules, shorter wording) so every wire stays under the
    //     15,800-char assembled-prompt ceiling without relaxing the budget.
    // Re-recorded for v4.2.0: only the version string in the prompt header moved
    // (CORE_VERSION 4.1.1 -> 4.2.0); no prompt wording, manual text or assertion
    // changed. Previous v4.1.1 values: openai 0xc860_8e28_d1bc_9fb6 /
    // anthropic 0x62cc_a773_0a38_3c90 / local 0xcb66_b10a_a56b_6f66.
    // Re-recorded for v4.2.1: only the version string in the prompt header moved
    // (CORE_VERSION 4.2.0 -> 4.2.1); setting CORE_VERSION back to "4.2.0"
    // reproduced the previous v4.2.0 values exactly, so no prompt wording, tool
    // description or assertion changed. Previous values: openai
    // 0x2b5f_09cd_4f04_1024 / anthropic 0x9d54_3d26_ac9b_f6ea / local
    // 0x765d_205a_4d02_c314.
    // Re-recorded for v4.2.2 in the isolated CLOSE_CODE_HOME/CLOSE_CODE_DATA_DIR
    // environment (no third-party skill packs installed): only the version string
    // in the prompt header moved (CORE_VERSION 4.2.1 -> 4.2.2); no prompt
    // wording, tool description or assertion changed. Previous values: openai
    // 0xb249_69d0_4157_265f / anthropic 0x3c1b_008c_0639_691d / local
    // 0xda47_5fff_16d2_4ccf.
    // Re-recorded for v4.3.0 in the same isolated environment: only the version
    // string in the prompt header moved (CORE_VERSION 4.2.2 -> 4.3.0); no prompt
    // wording, tool description or assertion changed. Previous values: openai
    // 0x8a42_6eb2_64de_a99a / anthropic 0x4e35_8717_e06b_cdb4 / local
    // 0x65bc_9ddd_7388_f1ca.
    // Re-recorded for v4.3.1 in the same isolated environment: only the version
    // string in the prompt header moved (CORE_VERSION 4.3.0 -> 4.3.1); no prompt
    // wording, tool description or assertion changed. Previous v4.3.0 values:
    // openai 0x92cf_7589_2782_c04b / anthropic 0xaa07_be43_08cb_7a99 / local
    // 0x5a99_c160_e3e3_f3bb.
    // Re-recorded for v4.4.0 in the same isolated environment. Four named
    // model-visible changes: (1) the three wire contracts in close-core/prompts
    // were slimmed; (2) the system-prompt head blocks and close-core/manual.md
    // were slimmed (assembled prompt 18909/18931/18716 -> 11237/11309/11205
    // chars, >=40% shorter); (3) the skill catalog header/office entry wording
    // was shortened; (4) CORE_VERSION moved 4.3.1 -> 4.4.0 in the prompt
    // header. No tool was added, renamed or re-documented, no assertion was
    // relaxed and no test was deleted; the same seven wire sections remain.
    // Previous v4.3.1 values: openai 0x7554_ca91_38fa_b610 / anthropic
    // 0x3671_04f1_9fb5_b436 / local 0x1560_b71f_2ca2_6fc0.
    // Re-recorded for v4.5.0 in the same isolated environment (no third-party
    // skill packs installed). Deliberate model-visible changes: (1) the three
    // wire contracts were shortened again (still >=1500 chars each, seven
    // sections in order) with neutral wire titles; (2) shared prompt blocks
    // and manual.md were shortened and no longer name hidden tools;
    // (3) exposed tool descriptions got crisp first sentences, shrinking the
    // injected index from 4382 to 3309 chars; (4) CORE_VERSION moved
    // 4.4.0 -> 4.5.0 in the prompt header. Measured assembled prompt:
    // 11237/11309/11205 -> 8899/8923/8903 chars (-20.8%/-21.1%/-20.5%).
    // No tool was added, renamed or removed, no assertion was relaxed and no
    // test was deleted. Previous v4.4.0 values: openai 0xa6b3_6bae_0f0d_c861 /
    // anthropic 0xc592_479e_6c7b_d56e / local 0x9b4e_424b_241d_8e14.
    // Re-recorded for v5.0.0 (event narration): TWO named model-visible changes:
    //  1. CORE_VERSION in the prompt header moved 4.5.0 -> 5.0.0 (version bump
    //     already in the tree; it alone moves all three hashes);
    //  2. every wire contract's §6 gained one bullet telling the model about the
    //     `[SAY]` line for unmapped events:
    //     "Unmapped event: if the user should know what you are doing, start
    //      one line with [SAY] and one plain sentence (<=140 chars, no markdown,
    //      file contents or secrets); else stay silent."
    // No tool was added, renamed or removed; no assertion was relaxed or removed.
    // Previous v4.5.0 values (pinned before both changes): openai
    // 0xb8e4_861b_9c1c_db67 / anthropic 0x79f3_4bcd_770e_0e7f / local
    // 0x6d76_4548_95a9_9b3b.
    // CORRECTED for v5.0.0: the first v5 recording (openai 0x2940_f245_9c2c_b5fd /
    // anthropic 0x41af_53ab_4866_e0a1 / local 0x29d3_ba3d_34df_b66d) was made
    // with the developer's installed user skill packs present in the assembled
    // prompt (the skill index is part of the prompt), not in the clean isolated
    // environment this test documents. In a clean environment
    // (CLOSE_CODE_HOME / CLOSE_CODE_DATA_DIR pointing at empty directories) the
    // same two named v5.0.0 changes (CORE_VERSION header + the [SAY] bullet in
    // each wire contract) yield: openai 0xa3f6_9e43_60d7_20e0 /
    // anthropic 0xeae1_6dd4_8bbc_052c / local 0x511c_a62f_5385_0530. No prompt
    // text, tool description or assertion changed in this correction.
    // Re-recorded for v5.1.0 (TUI/Atelier release): ONE named model-visible
    // change: CORE_VERSION in the prompt header moved 5.0.0 -> 5.1.0. No
    // prompt text, tool description or assertion changed. Previous v5.0.0
    // values: openai 0xa3f6_9e43_60d7_20e0 / anthropic 0xeae1_6dd4_8bbc_052c /
    // local 0x511c_a62f_5385_0530.
    const SNAPSHOTS: &[(&str, u64)] = &[
        ("openai", 0x7ee9_1752_10a1_52a3),
        ("anthropic", 0xe185_6108_10ee_b11f),
        ("local", 0xc11a_4c68_5096_c733),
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
