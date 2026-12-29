//! v5.2.0 - Set B (Atelier) charter and role cards, plus prompt-mode routing.
//!
//! Every Atelier session receives `core.md` plus EXACTLY ONE role card in its
//! system prompt (never all four cards), and never receives the normal-loop
//! prompt, the 61-tool manual index or the repository map. Schema instructions
//! for structured roles (Planner / Inspector) are appended once by the caller
//! that owns `structured_instruction` (`headless`).

/// Set B shared core (injected once per Atelier session).
pub const ATELIER_CORE: &str = include_str!("../prompts/atelier/core.md");
/// Set B Planner role card (Planner sessions only).
pub const ATELIER_PLANNER: &str = include_str!("../prompts/atelier/planner.md");
/// Set B Artisan role card (Artisan sessions only).
pub const ATELIER_ARTISAN: &str = include_str!("../prompts/atelier/artisan.md");
/// Set B Inspector role card (Inspector sessions only).
pub const ATELIER_INSPECTOR: &str = include_str!("../prompts/atelier/inspector.md");
/// Set B Clerk role card (Clerk sessions only).
pub const ATELIER_CLERK: &str = include_str!("../prompts/atelier/clerk.md");

/// The four Atelier kernel roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtelierRole {
    Planner,
    Artisan,
    Inspector,
    Clerk,
}

impl AtelierRole {
    pub const ALL: [AtelierRole; 4] = [
        AtelierRole::Planner,
        AtelierRole::Artisan,
        AtelierRole::Inspector,
        AtelierRole::Clerk,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planner => "planner",
            Self::Artisan => "artisan",
            Self::Inspector => "inspector",
            Self::Clerk => "clerk",
        }
    }

    /// This role's own card (and no other card).
    pub fn card(self) -> &'static str {
        match self {
            Self::Planner => ATELIER_PLANNER,
            Self::Artisan => ATELIER_ARTISAN,
            Self::Inspector => ATELIER_INSPECTOR,
            Self::Clerk => ATELIER_CLERK,
        }
    }

    /// The ASCII frame tag carried on line 1 of the user task payload so
    /// existing loopback mocks and log queries route by substring.
    pub fn frame_tag(self) -> &'static str {
        match self {
            Self::Planner => "ATELIER FRAME",
            Self::Artisan => "ATELIER FORGE",
            Self::Inspector => "ATELIER PROVE",
            Self::Clerk => "ATELIER LAND",
        }
    }

    /// Hard character cap on the user task payload (`opts.task`), including
    /// the frame tag and all dynamic contract fields (FINAL-SPEC §0.2).
    pub fn task_cap_chars(self) -> usize {
        match self {
            Self::Planner => 5_800,
            Self::Artisan => 6_800,
            Self::Inspector => 8_500,
            Self::Clerk => 9_800,
        }
    }

    /// Resident wire tool schemas for this role (T0/T1 of FINAL-SPEC §5.5).
    pub fn base_wire_tools(self) -> &'static [&'static str] {
        match self {
            Self::Planner => &["read_file", "grep_files", "list_dir", "tool_help"],
            Self::Artisan => crate::agent::CORE_WIRE_TOOLS,
            Self::Inspector => &["read_file", "grep_files", "list_dir", "run_shell", "tool_help"],
            Self::Clerk => &[],
        }
    }
}

/// Which prompt family a run belongs to. Default is `Normal` (Set A).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    #[default]
    Normal,
    Atelier(AtelierRole),
}

/// The system-directory protection line shared by Set A and Set B.
pub fn system_directories_line() -> String {
    let root = crate::journal::data_root();
    let journal = root.join("close_journal").to_string_lossy().to_string();
    let trash = root.join("close_trash").to_string_lossy().to_string();
    format!("System directories (NEVER read, move, delete, or organize): {journal} and {trash}.")
}

/// Build the static Set B system prompt for `role`:
/// `core` + this role's single card + `HIGH_RISK_TABLE` + system directories line.
///
/// Never includes the normal-loop charter, manual tool index, other role cards,
/// or `repo_map`. Callers that validate structured output append their single
/// `structured_instruction(schema)` block to this text.
pub fn build_atelier_system_prompt(role: AtelierRole, _cwd: &str) -> String {
    [
        ATELIER_CORE.trim(),
        role.card().trim(),
        crate::safety::HIGH_RISK_TABLE.trim(),
        system_directories_line().as_str(),
    ]
    .join("\n\n")
        + "\n"
}

/// Enforce the role's hard task character cap, keeping the head (frame tag,
/// Goal / Contract header, deliverable and acceptance) and appending a visible
/// truncation note. Never cuts mid-character.
pub fn bound_role_task(role: AtelierRole, body: &str) -> String {
    let cap = role.task_cap_chars();
    if body.chars().count() <= cap {
        return body.to_string();
    }
    let marker = "\n[... task context truncated to fit role budget ...]\n";
    let keep = cap.saturating_sub(marker.chars().count());
    let mut out: String = body.chars().take(keep).collect();
    out.push_str(marker);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_gets_core_plus_only_its_own_card() {
        for role in AtelierRole::ALL {
            let p = build_atelier_system_prompt(role, "/tmp");
            assert!(p.contains(ATELIER_CORE.trim()));
            assert!(p.contains(role.card().trim()));
            for other in AtelierRole::ALL {
                let marker = other.card().lines().next().unwrap();
                if other == role {
                    assert!(p.contains(marker), "{} missing own card marker", role.as_str());
                } else {
                    assert!(!p.contains(marker), "{} leaked {} card", role.as_str(), other.as_str());
                }
            }
            assert!(!p.contains("# Close Agent (Normal Loop)"));
            assert!(!p.contains("BUILT-IN MANUAL"));
            assert!(!p.contains("Verification and Evidence"));
        }
    }

    #[test]
    fn task_caps_match_spec_and_bound_long_payloads() {
        let want = [(AtelierRole::Planner, 5_800), (AtelierRole::Artisan, 6_800), (AtelierRole::Inspector, 8_500), (AtelierRole::Clerk, 9_800)];
        for (role, cap) in want {
            assert_eq!(role.task_cap_chars(), cap);
            let long = format!("{}\nGoal: g\nContract c1: t\n{}", role.frame_tag(), "x".repeat(40_000));
            let bounded = bound_role_task(role, &long);
            assert_eq!(bounded.chars().count(), cap);
            assert!(bounded.starts_with(role.frame_tag()));
            assert!(bounded.contains("task context truncated"));
            let short = "short task";
            assert_eq!(bound_role_task(role, short), short);
        }
    }
}
