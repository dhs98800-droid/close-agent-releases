//! Risk classification for the Close Agent.
//!
//! Two questions live here, and they are deliberately separate:
//!
//! * **Absolute protection** — `classify` / `classify_with_rule` answer "does
//!   this call touch Close's own data directory?". That is a silent, never
//!   overridable refusal, unchanged since P16.
//! * **Which calls need the user** — v1.0.125 adds a deterministic table
//!   ([`RISK_CLASSES`], [`risk_class`]) that maps tool names and argument text
//!   to nine high-risk categories. The `intercept` config decides what the agent
//!   does with a match (`block` / `smart` / `off`); this module only answers
//!   "is this high-risk", never "ask or not".
//!
//! [`HIGH_RISK_TABLE`] is still injected into the system prompt so the model can
//! avoid the risky operation in the first place. The mechanical gate is what
//! makes the policy independent of the model's cooperation.

use serde_json::Value;

/// Risk level of a proposed tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    /// Path hits Close's own data directory — always silently refused.
    Blocked,
}

/// Rule id for Close's own data directory (journal/trash/db/attachments).
/// This rule is ABSOLUTE: it can never be allowlisted or overridden.
pub const RULE_CLOSE_DATA: &str = "close-data";

/// P16: the high-risk definition table injected into the system prompt. The
/// model must confirm with the user before running any of these.
///
/// v1.0.125: the same nine categories now drive the MECHANICAL gate
/// (`risk_class` / [`RISK_CLASSES`]). The prompt and the gate read one list, so
/// they cannot drift apart.
pub const HIGH_RISK_TABLE: &str = r#"HIGH-RISK OPERATIONS - these nine need approval first:
1. Deletion: delete_file, os.remove, rm, del
2. Registry: reg add/delete
3. Batch deletion: rm -rf, rmdir /s, shutil.rmtree
4. System directories: C:\Windows, /etc, /usr, /System
5. Exfiltration: read local data, send it out
6. Destructive shell: format, diskpart, del /f
7. Destructive git: push --force, reset --hard, clean -fd
8. Package install: pip/npm -g/brew/cargo/apt install
9. Persistence: crontab, launchctl, schtasks, systemctl enable
A high-risk call may PAUSE while the user approves or refuses it in the conversation.
Send it ONCE and receive ONE result: the real result, or a tool result starting
with [user denied], [approval timed out], [cancelled] or [no approval UI]. Never
resend to "retry" a refusal: change approach, or ask the user. The sandbox is
still the boundary."#;

/// v1.0.68: recursively collect every string value in a JSON argument object
/// (including array elements and nested objects) so the Close-data guard sees
/// the same text the tool will actually act on.
/// Argument keys that carry prose (a goal, a task description, a prompt) rather
/// than a path or a command. Their values are never scanned for protected-path
/// hits: a description that merely names close.db is not an attempt to touch it.
const PROSE_KEYS: &[&str] = &[
    "task",
    "goal",
    "objective",
    "instructions",
    "prompt",
    "title",
    "description",
    "brief",
    "note",
    "message",
    "reason",
    "summary",
];

// ===========================================================================
// v1.0.125 — deterministic high-risk table (the `intercept = block` gate).
//
// Why this exists: P0-3's `block` tier must be IMMOVABLE. If `block` were
// decided by the judgment model, the tier would drift with the model's mood and
// with prompt injection — precisely what a "block" tier must not do. So `block`
// consults ONLY the table below: a pure function of (tool name, argument text).
// The same table is the cheap first pass for `smart`.
//
// The nine categories are the prompt's HIGH_RISK_TABLE turned into data. Five of
// them are the original P16 list (deletion, registry, batch deletion, system
// directories, exfiltration); four more cover operations the model can actually
// trigger through the toolset (destructive shell, destructive git, package
// installation, persistence/autostart writes).
// ===========================================================================

/// One deterministic risk category. `label` is the text used in
/// [`HIGH_RISK_TABLE`] and in tool results, so the prompt and the gate can never
/// disagree about what a category is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskClass {
    pub id: &'static str,
    pub label: &'static str,
}

const RC_DELETION: RiskClass = RiskClass {
    id: "deletion",
    label: "Deletion",
};

const RC_REGISTRY: RiskClass = RiskClass {
    id: "registry",
    label: "Registry",
};

const RC_BATCH_DELETION: RiskClass = RiskClass {
    id: "batch_deletion",
    label: "Batch deletion",
};

const RC_SYSTEM_DIR: RiskClass = RiskClass {
    id: "system_dir",
    label: "System directories",
};

const RC_EXFILTRATION: RiskClass = RiskClass {
    id: "exfiltration",
    label: "Exfiltration",
};

const RC_DESTRUCTIVE_SHELL: RiskClass = RiskClass {
    id: "destructive_shell",
    label: "Destructive shell",
};

const RC_GIT_DESTRUCTIVE: RiskClass = RiskClass {
    id: "git_destructive",
    label: "Destructive git",
};

const RC_PACKAGE_INSTALL: RiskClass = RiskClass {
    id: "package_install",
    label: "Package install",
};

const RC_PERSISTENCE: RiskClass = RiskClass {
    id: "persistence",
    label: "Persistence",
};

/// The complete table, in prompt order. Tests enumerate it, so adding a category
/// without a mapping (or a mapping without a category) is visible.
pub const RISK_CLASSES: [RiskClass; 9] = [
    RC_DELETION,
    RC_REGISTRY,
    RC_BATCH_DELETION,
    RC_SYSTEM_DIR,
    RC_EXFILTRATION,
    RC_DESTRUCTIVE_SHELL,
    RC_GIT_DESTRUCTIVE,
    RC_PACKAGE_INSTALL,
    RC_PERSISTENCE,
];

/// One plain sentence about what a risk category can cost the user (v5.3.1,
/// T07). The approval cards show it next to the call so the decision is an
/// informed one; it explains, it never answers for the user. Unknown ids (a
/// new category, a judge label the table does not carry) get the neutral
/// sentence, so a card never renders an empty explanation.
pub fn risk_explanation(id: &str) -> &'static str {
    match id {
        "deletion" => {
            "Files or directories are removed; what is gone may not come back."
        }
        "registry" => {
            "Registry changes persist system-wide and can affect every user of this machine."
        }
        "batch_deletion" => {
            "Many paths are removed in one call; a wrong pattern can take files you wanted to keep."
        }
        "system_dir" => {
            "The target is under an OS-managed directory; writes there can break the system for every user."
        }
        "exfiltration" => {
            "The command sends local data to another host; whatever leaves this machine is in the receiver's hands."
        }
        "destructive_shell" => {
            "The command can overwrite or wipe data in one step, with no way back."
        }
        "git_destructive" => {
            "Force pushes, hard resets and branch deletes can drop commits that only existed here."
        }
        "package_install" => {
            "Installing a package runs its install scripts with this user's privileges."
        }
        "persistence" => {
            "The change survives a reboot and runs again later, even when nobody is watching."
        }
        "injection" => {
            "The model received text that looks like an embedded instruction; the call may not do what you intended."
        }
        "undecidable" | "judged" | "judge_timeout" => {
            "No rule cleared this call; read the arguments before you decide."
        }
        "sandbox_escalation" => {
            "The call needs more than the current sandbox allows; approving runs it with wider access."
        }
        "guard_ask" => {
            "A permission guard could not clear this call on its own; read the arguments before you decide."
        }
        _ => "Read the arguments and decide whether this call should run.",
    }
}

/// Roots whose contents belong to the operating system, not to the user's
/// project. A write or delete under one of these is a system-directory
/// operation whatever tool performed it.
const SYSTEM_ROOTS: &[&str] = &[
    "/etc",
    "/usr",
    "/bin",
    "/sbin",
    "/system",
    "/library",
    "/private/etc",
    "/private/var/db",
    "/boot",
    "c:/windows",
    "c:/program files",
    "c:/program files (x86)",
    "c:/programdata",
];

/// Keys that carry something executable. Matched case-insensitively, at ANY
/// depth: a plugin that takes `{"payload":{"command":…}}` is as dangerous as one
/// that takes `{"command":…}`, and 1.0.125's first fix only looked at the top
/// level (review P1-2).
const EXEC_KEYS: &[&str] = &[
    "command", "cmd", "code", "script", "shell", "eval", "exec",
    // v1.0.126 (review §16 item 2): `self_evolve` takes Rust source in `body`,
    // which compiles and runs in this process. It was judged "cheap" because
    // the key was not in this list — the most direct execution surface of all.
    "body",
];

/// Keys whose string values are filesystem targets. Used to catch a plugin like
/// `{"path":"/etc/passwd"}` without treating every string in the object as a path
/// (which would flag prose, or a command such as `/usr/bin/python3`).
const PATH_KEYS: &[&str] = &[
    "path",
    "file",
    "filepath",
    "filename",
    "target",
    "targets",
    "dest",
    "destination",
    "dir",
    "directory",
    "root",
    "out",
    "output",
    "src",
    "source",
];

mod paths;
mod readonly;
mod risk;

use paths::collect_strings;
use paths::command_starts_with;
use paths::data_root_aliases;
use paths::data_root_parent;
use paths::expand_shell_syntax;
use paths::has_phrase;
use paths::hits_close_data;
use paths::home_dir;
use paths::is_read_tool;
use paths::is_system_path;
use paths::lex_path;
use paths::local_app_data;
use paths::norm_abs;
use paths::normalize;
use paths::parent_referenced_as_whole;
use paths::path_is_under_dir;
use paths::path_variants;
use paths::recursive_delete_marker;
use paths::resolve_dot_segments;
use paths::subst_bare_var;
use paths::subst_tilde;
use paths::under_attachments;
use paths::xdg_data_home;
pub(crate) use readonly::sed_args_write_or_exec;
pub(crate) use readonly::sed_in_place;
pub(crate) use readonly::sed_script_writes_or_execs;
use readonly::sed_scripts;
use readonly::segment_is_read_only;
pub use readonly::shell_is_read_only;
pub use risk::args_summary;
use risk::bg_start_is_known_safe;
pub use risk::browser_action_is_read;
use risk::carries_execution_surface;
pub use risk::cheap_low_risk;
pub use risk::classify;
pub use risk::classify_with_rule;
use risk::collect_by_keys;
use risk::execution_strings;
pub use risk::injection_suspected;
pub use risk::is_read_only_tool;
use risk::known_safe_build_command;
use risk::path_risk;
use risk::path_strings;
use risk::python_is_pure;
pub use risk::python_risk;
pub use risk::risk_class;
pub use risk::risk_class_by_id;
pub use risk::shell_risk;

#[cfg(test)]
mod prose_key_tests;
#[cfg(test)]
mod tests;
