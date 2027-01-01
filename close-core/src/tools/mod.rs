//! Built-in tools.
//!
//! 91 built-in tools registered by `register_builtins` (see BUILTIN_TOOL_NAMES).
//!
//! Only [`MODEL_EXPOSED_TOOLS`] (one entry point per capability, 68 of the 91)
//! is shown to the model; the rest stay registered and stay CALLABLE. A historic
//! name is re-routed through [`TOOL_ALIASES`] only when the exposed tool can
//! honour the whole call; every other hidden name runs its own implementation
//! (see [`ALIAS_RETIRED`]). `BUILTIN_TOOL_NAMES` and the registration order are
//! unchanged — nothing is deleted.
//! Tools evolve via P-version increments:
//! - P0: 6 core tools (read/write/edit/python/cargo/glob).
//! - P2: added `write_file`, `delete_file` (first-class undoable file ops;
//!   deletes go to trash, not hard-delete).
//! - P16+: added git_*, web_search, fetch_page, screenshot, spawn_agent, ask_user,
//!   todo_write, browser, run_shell, list_dir, find_symbol, find_references,
//!   categorize_session, directory_tree.
//! - P33: smart-* family (smart_apply / smart_read / smart_grep /
//!   smart_context / smart_patch / smart_test) for read-modify-verify,
//!   on-demand reading, semantic search, patch generation, test automation.
//! - v1.0.104: `multi_edit` — several exact-string edits on one file in a
//!   single call, all-or-nothing (one round trip instead of one per hunk).
//! - v1.1 (P0-2/B1): `apply_patch` — FREEFORM `*** Begin Patch` text instead of
//!   JSON parameters; multi-file, multi-hunk, atomic, and answers with a diff.
//! - Self-evolve (`self_evolve`) can also add new user-defined tools at runtime.
//! - Persisted tools are loaded via `load_persisted_tools` — callers
//!   (close-cli / close-gui) should invoke it during startup.
//! - v1.2.21: MCP tools enter the registry through `register_mcp_from_config`
//!   (after `register_builtins`), and [`searchable_meta`] is the metadata bridge
//!   that lets `tool_help` answer a capability-level query with candidates.

pub mod python_exec;
// v3.0.6 tool audit (T-P1-12/13): child-process plumbing shared by every tool
// that spawns a program (process-group leadership + non-blocking pipe reads).
pub mod child_proc;
pub mod calc;
pub mod json_query;
pub mod web_search;
pub mod fetch_page;
pub mod screenshot;
pub mod read_file;
pub mod read_media;
pub mod spawn_agent;
pub mod self_evolve;
pub mod write_file;
pub mod delete_file;
pub mod ask_user;
pub mod file_session;
pub mod edit_file;
pub mod multi_edit;
pub mod apply_patch;
pub mod glob_files;
pub mod grep_files;
pub mod cargo_exec;
pub mod todo_write;
pub mod browser;
pub mod git;
pub mod run_shell;
pub mod list_dir;
pub mod categorize_session;
pub mod directory_tree;
pub mod smart_apply;
pub mod smart_context;
pub mod smart_patch;
pub mod smart_test;
pub mod show_image;
pub mod tool_help;
pub mod workspace;
// v1.1.22: the advisor, third-party skills, and the cross-conversation board.
pub mod consult_advisor;
pub mod use_skill;
pub mod view_task;
pub mod mcp_disclosure;
pub mod mcp_invoke;
pub mod mcp_registry;
pub mod subagent_control;
pub mod worktree_tools;
// v3.0 P2: the model can measure its own context window and open a fresh one.
pub mod context_window;
// v3.0 P5: the model can make a picture, not only look at one.
pub mod generate_image;
// v3.1.2: durable automation tools (schedule / goal / team DAG / workflow / ralph).
pub mod automation_tools;
// v3.2: reference-parity tool families.
pub mod document;
pub mod job_tools;
pub mod present;
pub mod ptc;
pub mod session_query;
pub mod terminal;

pub use self_evolve::load_persisted_tools;
pub use grep_files::FindSymbolTool;
pub use grep_files::FindReferencesTool;

use crate::tool::{ToolRegistry, ToolSpec};

/// The fixed set of built-in tool names.
pub const BUILTIN_TOOL_NAMES: [&str; 91] = [
    "python_exec",
    "calc",
    "json_query",
    "web_search",
    "fetch_page",
    "screenshot",
    "show_image",
    "read_file",
    "spawn_agent",
    "self_evolve",
    "write_file",
    "delete_file",
    "ask_user",
    "edit_file",
    "multi_edit",
    "glob_files",
    "grep_files",
    "cargo_exec",
    "todo_write",
    "browser",
    "git_status",
    "git_diff",
    "git_restore",
    "run_shell",
    "find_symbol",
    "list_dir",
    "find_references",
    "categorize_session",
    "directory_tree",
    "smart_apply",
    "smart_read",
    "smart_grep",
    "smart_context",
    "smart_patch",
    "smart_test",
    "tool_help",
    "workspace_open",
    "workspace_act",
    "workspace_read",
    // v1.1 (P0-2/B1): appended at the tail on purpose — the tool index is the
    // prompt's tail, so an existing cached prefix is never invalidated.
    "apply_patch",
    // v1.1.22: appended at the tail for the same cache reason.
    "consult_advisor",
    "use_skill",
    "view_task",
    // v3.0 P2: context self-management, appended at the tail for the same
    // cache reason as the entries above.
    "context_budget",
    "new_context_window",
    // v3.0 P5: image generation.
    "generate_image",
    // v3.0.6 M1: the model folds its own transcript at a subtask boundary.
    "context_checkpoint",
    // v3.1.2: durable automation orchestration (appended at the tail for cache
    // stability, like every addition before it).
    "schedule_create",
    "schedule_list",
    "schedule_view",
    "schedule_edit",
    "get_goal",
    "create_goal",
    "update_goal",
    "team_task_create",
    "team_task_list",
    "team_task_get",
    "team_task_update",
    "workflow",
    "ralph",
    // v3.2: reference-parity families, appended at the tail for cache stability.
    "terminal_open",
    "terminal_send",
    "terminal_read",
    "terminal_signal",
    "terminal_close",
    "terminal_list",
    "run_code",
    "present",
    "document_read",
    "document_create",
    "document_convert",
    "document_render",
    "document_recalculate",
    "session_search",
    "session_event_search",
    "session_trace",
    "session_event_trace",
    "session_event_read",
    "list_session",
    "list_workspace",
    "job_list",
    "job_output",
    "job_kill",
    // v4.0.2: capability-gated local media reading (injected on the wire only
    // when the model declares video/audio input support).
    "read_media",
    // v5.3.1: the MCP escape hatch, the user-visible git worktree and the
    // four sub-agent control tools.
    "mcp_invoke",
    "enter_worktree",
    "exit_worktree",
    "list_agents",
    "send_message",
    "wait_agent",
    "interrupt_agent",
];

/// The tools the MODEL is shown — one entry point per capability.
///
/// **Selection criterion: exactly one name per capability.** When several
/// built-ins do the same job, the exposed one is the *smallest correct
/// superset* of the others (it already covers their whole input space); the
/// rest stay registered so an old transcript that calls them by name still
/// works (see [`TOOL_ALIASES`]).
///
/// | capability | exposed | hidden, implementation kept |
/// |---|---|---|
/// | write / edit | `apply_patch`, `write_file`, `delete_file` | `edit_file`, `multi_edit`, `smart_apply`, `smart_patch` |
/// | read / explore | `read_file`, `grep_files`, `list_dir`, `find_symbol`, `find_references` | `glob_files`, `smart_read`, `smart_grep`, `smart_context`, `directory_tree`, `show_image` |
/// | run | `run_shell` | `python_exec`, `cargo_exec`, `git_status`, `git_diff`, `git_restore`, `calc`, `json_query`, `smart_test` |
/// | web | `web_search`, `fetch_page` | — |
/// | user | `ask_user`, `todo_write`, `view_task` | `categorize_session` |
/// | delegate / meta | `spawn_agent`, `tool_help`, `use_skill`, `consult_advisor` | `self_evolve` |
/// | context | `context_budget`, `new_context_window`, `context_checkpoint` | — |
/// | media | `generate_image` | `read_media` (capability-gated, injected on demand) |
/// | workspace | `workspace_open`, `workspace_act`, `workspace_read` | `browser`, `screenshot` |
/// | automation | `schedule_create`, `schedule_list`, `schedule_view`, `schedule_edit`, `get_goal`, `create_goal`, `update_goal`, `team_task_create`, `team_task_list`, `team_task_get`, `team_task_update`, `workflow`, `ralph` | — |
/// | terminal | `terminal_open`, `terminal_send`, `terminal_read`, `terminal_signal`, `terminal_close`, `terminal_list` | — |
/// | program | `run_code` | — |
/// | deliverable | `present` | — |
/// | document | `document_read`, `document_create`, `document_convert`, `document_render`, `document_recalculate` | — |
/// | session | `session_search`, `session_event_search`, `session_trace`, `session_event_trace`, `session_event_read`, `list_session`, `list_workspace` | — |
/// | jobs | `job_list`, `job_output`, `job_kill` | — |
/// | mcp | `mcp_invoke` | - |
/// | worktree | `enter_worktree`, `exit_worktree` | - |
/// | sub-agents | `list_agents`, `send_message`, `wait_agent`, `interrupt_agent` | - |
///
/// 61 exposed + 23 hidden = 84 registered. The table is checked against
/// `MODEL_EXPOSED_TOOLS` / `BUILTIN_TOOL_NAMES` by
/// `tests/tool_surface_audit.rs::the_capability_table_matches_the_registry`, so
/// it cannot drift the way it did before v3.0.6 (`delete_file`, `find_symbol`
/// and `find_references` were listed as hidden long after they were exposed).
///
/// Why these exact trades:
/// * `write_file` stays beside `apply_patch` because creating a brand-new file
///   needs no diff context; everything else (multi-hunk, multi-file, delete)
///   is `apply_patch`, which is atomic and answers with a diff.
/// * `fetch_page` stays beside `web_search`: searching and *reading* a page
///   are different capabilities, not synonyms.
/// * the three `workspace_*` tools are kept: they drive the embedded browser /
///   files / terminal, which `run_shell` cannot reach.
///
/// Everything NOT listed here is still registered, still callable through
/// [`TOOL_ALIASES`], and still audited by [`BUILTIN_TOOL_NAMES`] — the surface
/// the model must reason about shrinks, the implementation does not.
pub const MODEL_EXPOSED_TOOLS: &[&str] = &[
    // write
    "apply_patch",
    "write_file",
    // `delete_file` stays: deletion goes to the trash (undoable), which is a
    // different safety contract from patching a file away. Hiding it would
    // turn the only undoable delete into a raw patch.
    "delete_file",
    // read / explore
    "read_file",
    "grep_files",
    "list_dir",
    // `find_symbol` / `find_references` stay: they are LSP-first (rust-analyzer
    // or the live server) with a text fallback, and their own integration test
    // pins that ladder. Folding them into `grep_files` would silently downgrade
    // a project-aware lookup to a substring scan.
    "find_symbol",
    "find_references",
    // run
    "run_shell",
    // user
    "ask_user",
    "todo_write",
    "view_task",
    // web
    "web_search",
    "fetch_page",
    // delegate / meta
    "spawn_agent",
    "tool_help",
    "use_skill",
    "consult_advisor",
    // v3.0 P2: context self-management. context_budget is read-only;
    // new_context_window starts the next turn in a fresh window, which is not
    // a side effect on the user's files, so it is not side-effecting.
    "context_budget",
    "new_context_window",
    // v3.0.6 M1: a fold the model asks for, with the four sections it writes.
    "context_checkpoint",
    // v3.0 P5: image generation.
    "generate_image",
    // workspace
    "workspace_open",
    "workspace_act",
    "workspace_read",
    // v3.1.2: durable automation orchestration (schedule, goal, team DAG,
    // workflow, ralph). Appended at the tail so earlier cached prefixes stay.
    "schedule_create",
    "schedule_list",
    "schedule_view",
    "schedule_edit",
    "get_goal",
    "create_goal",
    "update_goal",
    "team_task_create",
    "team_task_list",
    "team_task_get",
    "team_task_update",
    "workflow",
    "ralph",
    // v3.2: reference-parity tool families (terminal, PTC, deliverables, documents,
    // session history, background jobs).
    "terminal_open",
    "terminal_send",
    "terminal_read",
    "terminal_signal",
    "terminal_close",
    "terminal_list",
    "run_code",
    "present",
    "document_read",
    "document_create",
    "document_convert",
    "document_render",
    "document_recalculate",
    "session_search",
    "session_event_search",
    "session_trace",
    "session_event_trace",
    "session_event_read",
    "list_session",
    "list_workspace",
    "job_list",
    "job_output",
    "job_kill",
    // v5.3.1: the MCP escape hatch (the MCP pool is disclosed by budget, and
    // a withheld tool is still reached through mcp_invoke), the user-visible
    // git worktree, and the sub-agent control tools.
    "mcp_invoke",
    "enter_worktree",
    "exit_worktree",
    "list_agents",
    "send_message",
    "wait_agent",
    "interrupt_agent",
];

/// v4.0.0 (P1-4): the additional tools the shared host surface
/// (`close_gui::tool_surface::register_shared_tools`) registers on top of the
/// 61 built-in exposed tools. v4.3.0 adds `close_stop` (Close unified pause),
/// so the model sees [`MODEL_VISIBLE_TOOLS_COUNT`] = 86 tools in the GUI and
/// the CLI (GUI-only visualization tools are gated off in the CLI surface);
/// this constant keeps the count one place so docs/gates cannot drift.
pub const HOST_SURFACE_TOOLS: [&str; 18] = [
    "lsp_bridge",
    "mcp_bridge",
    "recall",
    "memory_write",
    "memory_search",
    "memory_list",
    "memory_delete",
    "close_plan",
    "close_dispatch",
    "close_status",
    "close_stop",
    "bg_start",
    "bg_read",
    "bg_append",
    "bg_stop",
    "bg_list",
    "fork_agent",
    "delegate_external_agent",
];

/// Total fixed model-visible tool surface: built-in exposed (68) + shared host
/// tools (18) = 86.
pub const MODEL_VISIBLE_TOOLS_COUNT: usize =
    MODEL_EXPOSED_TOOLS.len() + HOST_SURFACE_TOOLS.len();

/// Legacy / hidden built-in name → the exposed entry point that replaced it.
///
/// A historical session (or a model that saw an old tool index) may still emit
/// one of these names. Reporting "unknown tool" would be a lie — the capability
/// is right there — so `ToolRegistry::execute` resolves the name here, runs the
/// exposed tool, and records exactly one `warn` per call.
///
/// Rules this table must keep (asserted by the tests in this module):
/// * every source is a registered built-in that is NOT in
///   [`MODEL_EXPOSED_TOOLS`];
/// * every target IS in [`MODEL_EXPOSED_TOOLS`] (no chains, no hiding);
/// * the mapping is one hop and deterministic.
///
/// v3.0.6 tool audit (T-P0-7 / T-P1-8): a name may only be re-routed when the
/// TARGET can honour the whole call — same capability, and every parameter
/// either renamed by [`ALIAS_PARAM_MAP`] or already present. The table used to
/// list 21 names, and 15 of those targets did not accept a single parameter of
/// the source:
///
/// * `glob_files -> list_dir` dropped `pattern`, so "find the *.rs files under
///   src" came back as an ordinary directory listing and reported success;
/// * `screenshot -> workspace_read` ignored `path`/`url`, answering about a
///   different surface than the one that was asked for;
/// * `python_exec`, `cargo_exec`, `git_status`/`git_diff`/`git_restore`,
///   `calc`, `json_query` and `smart_test` all send structured arguments
///   (`code`, `args`, `expression`, `json`) that `run_shell` does not have, so
///   they degraded into a missing-`command` error that blamed the caller;
/// * `directory_tree -> list_dir` lost the recursion, `show_image -> read_file`
///   ran into read_file's own "binary file not supported" refusal, and
///   `smart_context`, `categorize_session`, `self_evolve`, `browser`,
///   `smart_apply` and `smart_patch` are different capabilities that merely
///   look adjacent.
///
/// An answer that is WRONG but not an error is the worst outcome available, so
/// those names are no longer re-routed. They stay registered and callable —
/// see [`ALIAS_RETIRED`], which records why each one stands on its own — so a
/// historical transcript that calls `glob_files` by name runs `glob_files` with
/// its own schema, which is exactly what that call was written against. The
/// implementation was never deleted; only the index the model reads hides it.
///
/// Four names survive, because their call shape really does translate:
/// `edit_file` / `multi_edit` (their old/new pairs are bridged into one patch
/// text by [`legacy_edit_as_patch`], keeping the all-or-nothing contract) and
/// `smart_read` / `smart_grep` (parameter renames, the 0-based offset/limit
/// arithmetic, and read_file's own keyword/pattern/context filter).
pub const TOOL_ALIASES: &[(&str, &str)] = &[
    // --- write: the JSON edit shapes become one patch, not a rename.
    ("edit_file", "apply_patch"),
    ("multi_edit", "apply_patch"),
    // --- read / explore: same capability, only the parameter names differ.
    ("smart_read", "read_file"),
    ("smart_grep", "grep_files"),
];

/// Hidden built-ins that are deliberately NOT re-routed, and why.
///
/// Every entry is still REGISTERED and still executable: [`alias_target`]
/// returns `None`, the registry then runs the tool of that name, and the call
/// gets the answer its own schema promised. The table exists so the decision is
/// written down and tested (`alias_table_is_one_hop_complete_and_never_targets_a_hidden_tool`)
/// instead of being inferred from a list that silently omits names.
pub const ALIAS_RETIRED: &[(&str, &str)] = &[
    (
        "glob_files",
        "list_dir has no pattern parameter: the glob was dropped and the caller got a directory listing instead of its hits (T-P0-7)",
    ),
    (
        "screenshot",
        "workspace_read takes no path/url: the screenshot was never taken and the reply described another surface (T-P0-7)",
    ),
    (
        "show_image",
        "read_file refuses binary payloads unless binary=true, so an image would come back as an error the caller never triggered",
    ),
    (
        "directory_tree",
        "list_dir is one level deep: the recursion was lost and a deep tree looked empty",
    ),
    (
        "python_exec",
        "run_shell takes command, not code; the re-route produced a missing-parameter error that blamed the caller",
    ),
    (
        "cargo_exec",
        "run_shell takes command, not args/env; same misleading missing-parameter error as python_exec",
    ),
    (
        "git_status",
        "run_shell takes command; this tool knows the repository and the exact output shape",
    ),
    (
        "git_diff",
        "run_shell takes command; a dropped path/staged argument would report the wrong diff",
    ),
    (
        "git_restore",
        "run_shell takes command; a dropped path argument would restore the wrong file",
    ),
    (
        "calc",
        "run_shell takes command, not an expression",
    ),
    (
        "json_query",
        "run_shell takes command; the json/document arguments have no shell equivalent",
    ),
    (
        "smart_test",
        "run_shell takes command; target selection and the coverage report would be lost",
    ),
    (
        "categorize_session",
        "todo_write is a task list, not a session label: nothing in common to map",
    ),
    (
        "self_evolve",
        "tool_help answers questions about tools; it cannot define one",
    ),
    (
        "browser",
        "workspace_open takes a url plus a mode, not the browser tool action set",
    ),
    (
        "smart_apply",
        "its read-edit-verify cycle (with verify_cmd) has no apply_patch equivalent, and dropping the verify command silently is the same class of bug",
    ),
    (
        "smart_patch",
        "its diff-generation parameters (context/max_changes) do not exist in apply_patch",
    ),
    (
        "smart_context",
        "its target may be a SYMBOL, not a path; read_file would report a missing file",
    ),
    (
        "read_media",
        "v4.0.2 capability-gated media reader: injected on the wire only when the model declares video/audio input; never re-routed",
    ),
];

/// How many hidden-name calls have been re-routed (observable warn evidence).
static ALIAS_HIT_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether `name` is part of the surface the model is shown.
pub fn is_model_exposed(name: &str) -> bool {
    MODEL_EXPOSED_TOOLS.contains(&name)
}

/// Resolve a hidden built-in name to the exposed tool that replaced it.
///
/// Returns `None` for a name that is already exposed (nothing to do) and for a
/// genuinely unknown name, so the caller keeps reporting "Tool not found" for
/// typos. A hit increments [`alias_hit_count`] and logs exactly one `warn`.
pub fn alias_target(name: &str) -> Option<&'static str> {
    if is_model_exposed(name) {
        return None;
    }
    let (_, target) = TOOL_ALIASES.iter().find(|(old, _)| *old == name)?;
    // Fail-safe: never trade "unknown tool" for "hidden tool". If the table
    // were ever mis-edited, the honest error is the better outcome.
    if !is_model_exposed(target) {
        return None;
    }
    ALIAS_HIT_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tracing::warn!(
        requested = name,
        resolved = target,
        "hidden tool name resolved to its exposed entry point"
    );
    Some(target)
}

/// v3.0.6 — WHAT A RENAMED NAME MUST ALSO RENAME.
///
/// Re-routing a name was only half of the compatibility promise. The tool index
/// used to teach `smart_context`, `smart_grep` and `smart_read`, so a historical
/// transcript (or a model that saw the old index) sends the OLD parameters:
/// `read_file` wants `path` and received `target`, `grep_files` wants `query` and
/// received `pattern`. The call failed with an error that named the WRONG
/// parameter, which is worse than a plain "unknown tool": it looks like the
/// model's own mistake.
///
/// Each entry maps an old name's parameter names onto the exposed tool's own.
/// A key that is not listed is left alone (an unknown extra key is ignored by
/// the receiving tool), and an existing target key always wins, so a caller
/// that already speaks the new dialect is never overwritten.
///
/// v3.0.6 tool audit (T-P1-9): every parameter a surviving alias can receive is
/// now either renamed here, translated arithmetically (`smart_read`'s 0-based
/// `offset`/`limit`), or accepted by the target under its own name
/// (`keyword` / `pattern` / `context_lines` / `include`). Nothing a caller sends
/// is dropped in silence: a dropped RESTRICTION widens the answer without saying
/// so, which is how "why did it return 400 lines" becomes unexplainable.
pub const ALIAS_PARAM_MAP: &[(&str, &[(&str, &str)])] = &[
    // smart_read took `target`; its line window was start/end, its filter
    // keyword/pattern/context_lines (read_file now carries the same names, so
    // they pass through and are HONOURED, not dropped — T-P1-9).
    (
        "smart_read",
        &[
            ("target", "path"),
            ("file", "path"),
            ("filename", "path"),
            ("start", "start_line"),
            ("end", "end_line"),
        ],
    ),
    // smart_grep took `pattern` (and sometimes `q`) and `path` for its root;
    // `context_lines` is grep_files's `context`. `include` needs no rename.
    (
        "smart_grep",
        &[
            ("pattern", "query"),
            ("q", "query"),
            ("needle", "query"),
            ("path", "dir"),
            ("root", "dir"),
            ("context_lines", "context"),
        ],
    ),
];

/// Rewrite `args` from an old name's parameter names to the target's.
///
/// Pure: returns the arguments unchanged when the name has no map. Never
/// removes a key and never overwrites one that is already present.
pub fn remap_alias_args(alias: &str, target: &str, args: serde_json::Value) -> serde_json::Value {
    let Some((_, pairs)) = ALIAS_PARAM_MAP.iter().find(|(name, _)| *name == alias) else {
        return args;
    };
    let serde_json::Value::Object(mut map) = args else {
        return args;
    };
    // v3.0.6 (T-P1-9): `smart_read` counted lines from 0 and took `offset` +
    // `limit`; `read_file` counts from 1 with an inclusive `end_line`. Renaming
    // the key alone would return a window shifted by one line — the classic
    // off-by-one that reads like a content difference. Translate the arithmetic,
    // and only when the caller did not already speak the new dialect.
    if alias == "smart_read" {
        // P1-27: old smart_read returned the window [offset, offset+limit) with
        // defaults offset=0 and limit=200. Only translating when `offset` was
        // present dropped `limit` alone, dropped the default 200 for a bare
        // call (returning the whole file / outline instead of 200 lines), and
        // an omitted limit meant "read to EOF". Translate every old-dialect
        // call, and leave a caller who already sent start_line/end_line (or the
        // old start/end aliases, renamed below) untouched.
        let speaks_new = map.contains_key("start_line") || map.contains_key("end_line");
        let speaks_start_end = map.contains_key("start") || map.contains_key("end");
        if !speaks_new && !speaks_start_end {
            let off = map.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
            let lim = map.get("limit").and_then(|v| v.as_u64()).unwrap_or(200);
            if !map.contains_key("start_line") {
                map.insert(
                    "start_line".to_string(),
                    serde_json::json!(off.saturating_add(1)),
                );
            }
            if lim > 0 && !map.contains_key("end_line") {
                map.insert(
                    "end_line".to_string(),
                    serde_json::json!(off.saturating_add(lim)),
                );
            }
        }
    }
    for (from, to) in *pairs {
        if from == to || map.contains_key(*to) {
            continue;
        }
        if let Some(value) = map.get(*from).cloned() {
            map.insert((*to).to_string(), value);
        }
    }
    // Keep the alias visible in the transcript for one more release: a debug
    // line, not an argument the target would misread.
    tracing::debug!(alias, target, "alias arguments remapped");
    serde_json::Value::Object(map)
}

/// v3.0.6 — a JSON edit call turned into the patch text `apply_patch` takes.
///
/// `edit_file` / `multi_edit` cannot be re-routed by renaming: their parameters
/// (old/new strings) are not `apply_patch`'s (one freeform patch). Dropping that
/// history would make every pre-3.0.6 edit call fail, so the shapes are bridged
/// here, in one place, with the same all-or-nothing semantics: a patch either
/// parses completely or nothing is written.
///
/// Returns `None` when the arguments are not the legacy shape, so the caller
/// keeps the target's own error message.
pub fn legacy_edit_as_patch(args: &serde_json::Value) -> Option<String> {
    let path = args.get("path").and_then(|v| v.as_str())?.trim();
    if path.is_empty() {
        return None;
    }
    // `edit_file` accepted an ABSOLUTE path; a patch path is workspace-relative.
    // Convert when the target is inside the workspace, and refuse (None) when it
    // is outside: the target tool would reject it anyway, and inventing a path
    // for it would be worse than the error.
    let base = crate::sandbox::Policy::current().workspace().to_path_buf();
    let path = if std::path::Path::new(path).is_absolute() {
        let base = base.canonicalize().unwrap_or_else(|_| base.clone());
        let abs = std::path::Path::new(path);
        let abs = abs.canonicalize().unwrap_or_else(|_| abs.to_path_buf());
        match abs.strip_prefix(&base) {
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => return None,
        }
    } else {
        path.to_string()
    };
    // P2-39: `replace_all` was thrown away. A legacy multi_edit edit (or
    // edit_file call) with replace_all=true became a single old/new hunk, which
    // apply_patch then refused as ambiguous when the text occurred twice — the
    // old dialect's "replace every occurrence" turned into a refusal. When any
    // edit asks for replace_all, rebuild the whole result against the file's
    // current text and emit one exact full-file hunk, so the patch says what
    // the legacy call really meant. Non-replace_all calls keep the narrow
    // hunks below.
    let legacy_edits: Vec<(String, String, bool)> =
        if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
            edits
                .iter()
                .filter_map(|edit| {
                    let old = edit.get("old").and_then(|v| v.as_str()).unwrap_or("");
                    let new = edit.get("new").and_then(|v| v.as_str()).unwrap_or("");
                    let all = edit
                        .get("replace_all")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    (!old.is_empty()).then(|| (old.to_string(), new.to_string(), all))
                })
                .collect()
        } else {
            let old = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
            let new = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
            if old.is_empty() {
                return None;
            }
            vec![(
                old.to_string(),
                new.to_string(),
                args.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false),
            )]
        };
    if legacy_edits.iter().any(|(_, _, all)| *all) {
        return replace_all_legacy_patch(&base, &path, &legacy_edits);
    }
    // (old, new) pairs, in order.
    let mut hunks: Vec<(String, String)> = Vec::new();
    if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
        for edit in edits {
            let old = edit.get("old").and_then(|v| v.as_str()).unwrap_or("");
            let new = edit.get("new").and_then(|v| v.as_str()).unwrap_or("");
            if !old.is_empty() {
                hunks.push((old.to_string(), new.to_string()));
            }
        }
    }
    if hunks.is_empty() {
        let old = args.get("old_text").and_then(|v| v.as_str()).unwrap_or("");
        let new = args.get("new_text").and_then(|v| v.as_str()).unwrap_or("");
        if old.is_empty() {
            return None;
        }
        hunks.push((old.to_string(), new.to_string()));
    }
    let mut patch = String::from("*** Begin Patch\n");
    patch.push_str(&format!("*** Update File: {path}\n"));
    for (old, new) in hunks {
        patch.push_str("@@\n");
        for line in old.lines() {
            patch.push('-');
            patch.push_str(line);
            patch.push('\n');
        }
        for line in new.lines() {
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
        }
    }
    patch.push_str("*** End Patch\n");
    Some(patch)
}

/// P2-39: honour a legacy `replace_all` edit (multi_edit edits[].replace_all or
/// edit_file's top-level replace_all) by simulating the ordered edits on the
/// file's current text and returning one exact full-file replacement hunk.
///
/// Returns None when the file cannot be read, is a credential file, has mixed
/// line endings, or an edit's old text is absent — the caller then lets the
/// target tool produce its own error, exactly as for any other unusable legacy
/// call.
fn replace_all_legacy_patch(
    base: &std::path::Path,
    rel: &str,
    edits: &[(String, String, bool)],
) -> Option<String> {
    let abs = base.join(rel);
    if crate::path_policy::refusal(&abs).is_some() {
        return None;
    }
    let bytes = std::fs::read(&abs).ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let crlf = raw.matches("\r\n").count();
    let lf = raw.matches('\n').count().saturating_sub(crlf);
    if crlf > 0 && lf > 0 {
        return None;
    }
    let original = raw.replace("\r\n", "\n");
    let mut work = original.clone();
    for (old, new, all) in edits {
        let old = old.replace("\r\n", "\n");
        let new = new.replace("\r\n", "\n");
        if old.is_empty() || !work.contains(&old) {
            return None;
        }
        work = if *all {
            work.replace(&old, &new)
        } else {
            work.replacen(&old, &new, 1)
        };
    }
    fn patch_lines(text: &str) -> Vec<&str> {
        if text.is_empty() {
            return Vec::new();
        }
        text.strip_suffix('\n').unwrap_or(text).split('\n').collect()
    }
    let old_lines = patch_lines(&original);
    let new_lines = patch_lines(&work);
    let mut patch = String::from("*** Begin Patch\n");
    patch.push_str(&format!("*** Update File: {rel}\n@@\n"));
    for line in &old_lines {
        patch.push('-');
        patch.push_str(line);
        patch.push('\n');
    }
    for line in &new_lines {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch.push_str("*** End Patch\n");
    Some(patch)
}

/// v3.0.6 tool audit (T-P0-5 / T-P0-6): the one refusal every FILE-WRITING
/// tool answers when the path is a credential file.
///
/// The judgment itself is [`crate::path_policy::refusal`] — one list, one
/// symlink resolution, shared with `read_file`, `grep_files` and
/// `smart_context`. What lives here is only the sentence: `edit_file`,
/// `multi_edit` and `apply_patch` used to check the write gate (workspace
/// confinement) and nothing else, so they were the tools that could still
/// rewrite `.env`, `id_rsa` or a `*.pem` — and, worse, they answered with a
/// diff that echoed the removed lines, which put the secret into the context
/// the read side works so hard to keep it out of.
///
/// The refusal happens BEFORE the file is read, so no byte of the file can
/// reach the reply.
pub fn credential_refusal(path: &std::path::Path) -> Option<String> {
    crate::path_policy::refusal(path).map(|kind| {
        format!(
            "[Edit Refused] {} is a {} — its contents must never enter the model context, so no \
             tool writes it. Nothing was written. If the change really needs a value from it, \
             ask the user for the key name instead.",
            path.display(),
            kind.reason()
        )
    })
}

/// Number of hidden-name calls re-routed by [`alias_target`]. Monotonic; it is
/// the observable "a warn was recorded" signal used by tests and diagnostics.
pub fn alias_hit_count() -> usize {
    ALIAS_HIT_COUNT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Register the built-in tools into the registry.
/// Also loads any persisted self-evolved tools from the user's tools directory.
pub fn register_builtins(registry: &ToolRegistry) {
    registry.register(python_exec::PythonExecTool);
    registry.register(calc::CalcTool);
    registry.register(json_query::JsonQueryTool);
    registry.register(web_search::WebSearchTool);
    registry.register(fetch_page::FetchPageTool);
    registry.register(screenshot::ScreenshotTool);
    registry.register(show_image::ShowImageTool);
    registry.register(read_file::ReadFileTool);
    registry.register(read_media::ReadMediaTool);
    registry.register(spawn_agent::SpawnAgentTool);
    registry.register(self_evolve::SelfEvolveTool);
    registry.register(write_file::WriteFileTool);
    registry.register(delete_file::DeleteFileTool);
    registry.register(ask_user::AskUserTool);
    registry.register(edit_file::EditFileTool);
    registry.register(multi_edit::MultiEditTool);
    registry.register(apply_patch::ApplyPatchTool);
    registry.register(consult_advisor::ConsultAdvisorTool);
    registry.register(use_skill::UseSkillTool);
    registry.register(view_task::ViewTaskTool);
    registry.register(glob_files::GlobFilesTool);
    registry.register(grep_files::GrepFilesTool);
    registry.register(cargo_exec::CargoExecTool);
    registry.register(todo_write::TodoWriteTool);
    registry.register(browser::BrowserTool);
    registry.register(git::GitStatusTool);
    registry.register(git::GitDiffTool);
    registry.register(git::GitRestoreTool);
    registry.register(run_shell::RunShellTool);
    registry.register(FindSymbolTool);
    registry.register(list_dir::ListDirTool);
    registry.register(FindReferencesTool);
    registry.register(categorize_session::CategorizeSessionTool);
    registry.register(directory_tree::DirectoryTreeTool);
    registry.register(smart_apply::SmartApplyTool);
    registry.register(smart_apply::SmartReadTool);
    registry.register(smart_apply::SmartGrepTool);
    registry.register(smart_context::SmartContextTool);
    registry.register(smart_patch::SmartPatchTool);
    registry.register(smart_test::SmartTestTool);
    registry.register(tool_help::ToolHelpTool);
    // v3.0 P2: context self-management. Both are read-only; the model asks how
    // much room is left before it needs it, and opens a fresh window with a
    // handoff note when the old transcript no longer helps.
    registry.register(context_window::ContextBudgetTool);
    registry.register(context_window::NewContextWindowTool);
    // v3.0.6 M1: the model-written checkpoint that folds the transcript.
    registry.register(context_window::ContextCheckpointTool);
    registry.register(generate_image::GenerateImageTool);
    // v1.0.107: the embedded workspace (browser / files / terminal / preview).
    registry.register(workspace::WorkspaceOpenTool);
    registry.register(workspace::WorkspaceActTool);
    registry.register(workspace::WorkspaceReadTool);
    // v3.1.2: durable automation tools.
    registry.register(automation_tools::ScheduleCreateTool);
    registry.register(automation_tools::ScheduleListTool);
    registry.register(automation_tools::ScheduleViewTool);
    registry.register(automation_tools::ScheduleEditTool);
    registry.register(automation_tools::GetGoalTool);
    registry.register(automation_tools::CreateGoalTool);
    registry.register(automation_tools::UpdateGoalTool);
    registry.register(automation_tools::TeamTaskCreateTool);
    registry.register(automation_tools::TeamTaskListTool);
    registry.register(automation_tools::TeamTaskGetTool);
    registry.register(automation_tools::TeamTaskUpdateTool);
    registry.register(automation_tools::WorkflowTool);
    registry.register(automation_tools::RalphTool);
    // v3.2: reference-parity tool families.
    registry.register(terminal::TerminalOpenTool);
    registry.register(terminal::TerminalSendTool);
    registry.register(terminal::TerminalReadTool);
    registry.register(terminal::TerminalSignalTool);
    registry.register(terminal::TerminalCloseTool);
    registry.register(terminal::TerminalListTool);
    registry.register(ptc::RunCodeTool);
    registry.register(present::PresentTool);
    registry.register(document::DocumentReadTool);
    registry.register(document::DocumentCreateTool);
    registry.register(document::DocumentConvertTool);
    registry.register(document::DocumentRenderTool);
    registry.register(document::DocumentRecalculateTool);
    registry.register(session_query::SessionSearchTool);
    registry.register(session_query::SessionEventSearchTool);
    registry.register(session_query::SessionTraceTool);
    registry.register(session_query::SessionEventTraceTool);
    registry.register(session_query::SessionEventReadTool);
    registry.register(session_query::ListSessionTool);
    registry.register(session_query::ListWorkspaceTool);
    registry.register(job_tools::JobListTool);
    registry.register(job_tools::JobOutputTool);
    registry.register(job_tools::JobKillTool);
    // v5.3.1: the MCP escape hatch (the pool is disclosed by budget, and
    // mcp_invoke is how a withheld tool is still reached), the user-visible
    // git worktree, and the four sub-agent control tools.
    registry.register(mcp_invoke::McpInvokeTool);
    registry.register(worktree_tools::EnterWorktreeTool);
    registry.register(worktree_tools::ExitWorktreeTool);
    registry.register(subagent_control::ListAgentsTool);
    registry.register(subagent_control::SendMessageTool);
    registry.register(subagent_control::WaitAgentTool);
    registry.register(subagent_control::InterruptAgentTool);
    // v3.2 guarded pipeline defaults: environment tool allow/deny/ask lists
    // and the permission_rules command table are installed into the registry.
    registry.set_guards(crate::tool_pipeline::ToolGuards::from_env());
    // Remember which names came from THIS function. Only a built-in can be
    // hidden from the model: a plugin / MCP / persisted tool that happens to be
    // named like one keeps its own surface, so hiding never leaks into code
    // that merely reuses a name (the agent's own tests do exactly that).
    for name in BUILTIN_TOOL_NAMES {
        registry.mark_builtin(name);
    }
    // Render the tool table + TOOL_REFERENCE from the LIVE registry so the docs
    // injected into the system prompt (and served by read_file) can never drift
    // from the real schemas again.
    crate::tool_docs::set_from_registry(registry);
    // P-FIX: load persisted self-evolved tools so they survive GUI restarts.
    // Failures are logged but never crash startup — a corrupted skill file
    // should not block the agent from launching.
    match self_evolve::load_persisted_tools(registry) {
        Ok(n) if n > 0 => tracing::info!("Loaded {n} persisted self-evolved tool(s)"),
        Ok(_) => {}
        Err(e) => tracing::warn!("Failed to load persisted self-evolved tools: {e}"),
    }
    tracing::info!("Registered {} built-in tools", BUILTIN_TOOL_NAMES.len());
}

// ===== v1.2.21: MCP tools on the startup path, and retrieval metadata =====
//
// `mcp_registry` and `tool_search` used to be islands: a registered MCP tool
// reached `specs_all` and nothing else, and the retrieval scorer was never
// called by the tool system. This section is the seam — one startup entry that
// turns "what every configured server advertised" into registry entries, plus
// the metadata bridge `tool_help` uses for its candidate mode.

/// One MCP server's `tools/list` answer, ready for registration.
///
/// **`close-core` does not read `~/.close-code/mcp.json`.** The file format,
/// transports and handshake live in the `close-mcp` crate
/// (`close_mcp::config::McpConfig` + `close_mcp::register_from_config`, driven
/// from `close-gui` / `close-cli` startup). Whoever owns the connection loads
/// that file, calls `tools/list`, binds the transport with
/// [`mcp_registry::bind_mcp_executor`] under the SAME server name, and hands the
/// resulting metadata here. Keeping the parser in one crate means this entry
/// point cannot drift from what `close-mcp` actually connects to, and it stays
/// pure metadata: no paths, no IO, no second config format.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpServerTools {
    /// The server name as configured — the namespace component of every tool.
    pub server: String,
    /// The tools the server advertised, in `tools/list` order.
    pub tools: Vec<mcp_registry::McpToolMeta>,
}

impl McpServerTools {
    /// Build one server's entry from the tools it advertised.
    pub fn new(server: impl Into<String>, tools: Vec<mcp_registry::McpToolMeta>) -> Self {
        Self { server: server.into(), tools }
    }
}

/// One server that could not be registered, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerFailure {
    /// The configured server name.
    pub server: String,
    /// The registration error, verbatim (namespace/duplicate/empty name).
    pub error: String,
}

/// What [`register_mcp_from_config`] did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct McpStartupReport {
    /// Names that were registered, in config order.
    pub registered: Vec<String>,
    /// Servers that were skipped, with their error. Never fatal.
    pub failed: Vec<McpServerFailure>,
}

impl McpStartupReport {
    /// Whether the config produced no registration at all (empty or all failed).
    pub fn is_empty(&self) -> bool {
        self.registered.is_empty() && self.failed.is_empty()
    }

    /// How many tools were registered.
    pub fn registered_count(&self) -> usize {
        self.registered.len()
    }
}

/// Register every configured MCP server's tools. Call after [`register_builtins`].
///
/// This is the startup seam for MCP. The caller is whoever loaded
/// `~/.close-code/mcp.json` — in this workspace that is `close-mcp`
/// (`close_mcp::register_from_config`, invoked by `close-gui` / `close-cli`),
/// because `close-core` has no config parser and must not grow a second one.
/// A caller that already has `tools/list` answers (a test, an embedding host,
/// a plugin bridge) can build [`McpServerTools`] directly and call this without
/// touching the file at all.
///
/// Semantics, all of them deliberate:
///
/// * **Isolation.** Each server is registered independently, so one bad server
///   (unreachable, duplicate name, unusable namespace) is recorded in
///   [`McpStartupReport::failed`] and skipped; it never blocks startup and never
///   disturbs the servers already registered.
/// * **Exposure unchanged.** MCP tools are registered but withheld from the
///   model surface (`register_mcp_tools` marks them built-in, so `specs()`
///   filters them). They stay reachable by exact name through `tool_help` and
///   become searchable through [`searchable_tools`] / `tool_search`.
/// * **Docs refreshed.** When at least one tool was registered, the
///   process-wide docs cache is re-rendered so `tool_help` resolves the new
///   names. An empty or entirely failed config touches nothing, which makes
///   startup on a machine with no `mcp.json` a byte-for-byte no-op.
pub fn register_mcp_from_config(
    registry: &ToolRegistry,
    config: &[McpServerTools],
) -> McpStartupReport {
    let mut report = McpStartupReport::default();
    for server in config {
        match mcp_registry::register_mcp_tools(registry, &server.server, &server.tools) {
            Ok(registration) => {
                tracing::info!(
                    server = %server.server,
                    tools = registration.names.len(),
                    "mcp server registered"
                );
                report.registered.extend(registration.names);
            }
            Err(error) => {
                // Degrade, don't die: a misconfigured server must not stop the
                // agent from starting, and the reason stays observable.
                tracing::warn!(
                    server = %server.server,
                    error = %error,
                    "mcp server registration failed; server skipped"
                );
                report.failed.push(McpServerFailure {
                    server: server.server.clone(),
                    error: error.to_string(),
                });
            }
        }
    }
    if !report.registered.is_empty() {
        crate::tool_docs::set_from_registry(registry);
    }
    report
}

/// Build the [`crate::tool_search`] corpus from two spec slices.
///
/// `exposed` is what the model is shown; everything in `hidden` is searchable
/// but callable only by name. Tags are derived from the name's own segments
/// (`mcp__demo__echo` → `mcp`, `demo`, `echo`), so a server or tool word can
/// outrank a description-only match without a hand-maintained tag table that
/// would rot as tools come and go.
pub fn searchable_meta(exposed: &[ToolSpec], hidden: &[ToolSpec]) -> Vec<crate::tool_search::ToolMeta> {
    let mut corpus = Vec::with_capacity(exposed.len() + hidden.len());
    for (specs, is_exposed) in [(exposed, true), (hidden, false)] {
        for spec in specs {
            corpus.push(crate::tool_search::ToolMeta {
                name: spec.name.clone(),
                description: spec.description.clone(),
                tags: search_tags(&spec.name),
                exposed: is_exposed,
            });
        }
    }
    corpus
}

/// The retrieval corpus of a live registry.
///
/// `specs()` is the exposed surface; anything registered but filtered from it is
/// hidden. That is the same exposure rule `tool_docs` renders, so a tool can
/// never be advertised by one and withheld by the other.
pub fn searchable_tools(registry: &ToolRegistry) -> Vec<crate::tool_search::ToolMeta> {
    let exposed = registry.specs();
    let hidden: Vec<ToolSpec> = registry
        .specs_all()
        .into_iter()
        .filter(|spec| !exposed.iter().any(|e| e.name == spec.name))
        .filter(|spec| !crate::tool_surface::hidden_now(&spec.name))
        .collect();
    searchable_meta(&exposed, &hidden)
}

/// Name segments as retrieval tags: `read_file` → `read`, `file`.
///
/// One-character segments are dropped (they would tag-match almost any query),
/// and duplicates are removed so a repeated word cannot double-score.
fn search_tags(name: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for part in name.split(|c: char| !c.is_alphanumeric()) {
        if part.chars().count() < 2 {
            continue;
        }
        let tag = part.to_lowercase();
        if !tags.iter().any(|seen| *seen == tag) {
            tags.push(tag);
        }
    }
    tags
}

/// P20 task 2: detect whether the Rust toolchain (cargo/rustc) is installed.
/// Cached in a `OnceLock` so the cargo probe runs at most once per process —
/// otherwise every settings-open (GET /api/settings → rust_toolchain) spawns a
/// cargo child. The child is hidden with `CREATE_NO_WINDOW` so no console
/// flashes on a GUI-subsystem parent.
pub fn rust_toolchain_available() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        // Fixed `cargo --version` probe, no model input and no side effects;
        // it is a startup capability check, not a tool-launched command.
        let mut cmd = std::process::Command::new("cargo");
        cmd.arg("--version");
        crate::util::hide_console(&mut cmd);
        cmd.output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolRegistry;

    fn registry() -> ToolRegistry {
        let reg = ToolRegistry::new();
        register_builtins(&reg);
        reg
    }

    fn exposed_spec_names(reg: &ToolRegistry) -> Vec<String> {
        reg.specs().into_iter().map(|s| s.name).collect()
    }

    #[test]
    fn every_exposed_tool_is_registered_and_is_a_builtin() {
        let reg = registry();
        // Registration is untouched: every built-in is still there (>= because
        // register_builtins also loads persisted self-evolved tools).
        assert!(
            reg.len() >= BUILTIN_TOOL_NAMES.len(),
            "registration shrank: {} registered, {} declared",
            reg.len(),
            BUILTIN_TOOL_NAMES.len()
        );
        for name in MODEL_EXPOSED_TOOLS {
            assert!(reg.has(name), "exposed tool {name} is not registered");
            assert!(reg.is_builtin(name), "exposed tool {name} is not a built-in");
            assert!(
                BUILTIN_TOOL_NAMES.contains(name),
                "exposed tool {name} is not declared in BUILTIN_TOOL_NAMES"
            );
        }
    }

    #[test]
    fn the_exposed_surface_is_one_entry_per_capability() {
        let mut names: Vec<&str> = MODEL_EXPOSED_TOOLS.to_vec();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len(), "MODEL_EXPOSED_TOOLS has a duplicate entry");
        // ~18 planned. The extras are capabilities, not synonyms, and each
        // is pinned by its own existing test: `delete_file` (trash, undoable),
        // `find_symbol` / `find_references` (LSP-first) and `fetch_page`
        // (reading a URL, which `web_search` cannot do).
        // v3.0 P2 adds two more: `context_budget` (the model can ask how much
        // room is left) and `new_context_window` (it can start a fresh window
        // with a handoff). They are capabilities, not synonyms of anything else.
        // v3.0.6 M1 adds one: `context_checkpoint` — the fold the MODEL asks for
        // at a subtask boundary (AgentFold arXiv:2510.24699 §3.3; HiAgent
        // arXiv:2408.09559 §3.2). It is not a synonym of `context_budget`: that
        // one reports pressure, this one writes the four sections and folds. No
        // existing tool can do it, which is why the range moved by exactly one.
        // v3.2: 23 reference-parity tools joined the surface (terminal_*, run_code,
        // present, document_*, session_*, list_session/workspace, job_*).
        // v4.0.0: the 10-branch merge combines BOTH tool branches — 61 exposed
        // (3.1.1's 25 + automation's 13 + tools-parity's 23) out of 83
        // registered. Exact count (stricter than the old 18..=25 range) so a
        // future addition must update this pin and the capability table together.
        assert_eq!(
            before, 68,
            "exposed surface is {before} tools, expected 68"
        );
        assert!(
            before < BUILTIN_TOOL_NAMES.len(),
            "the exposed surface must be a strict subset of the built-ins"
        );
        // One entry point per capability the convergence is about.
        for name in [
            "apply_patch",
            "write_file",
            "read_file",
            "grep_files",
            "list_dir",
            "run_shell",
            "ask_user",
            "todo_write",
            "view_task",
            "web_search",
            "spawn_agent",
            "tool_help",
            "use_skill",
            "consult_advisor",
        ] {
            assert!(MODEL_EXPOSED_TOOLS.contains(&name), "missing entry point: {name}");
        }
    }

    #[test]
    fn hidden_builtins_keep_their_implementation_but_leave_the_surface() {
        let reg = registry();
        let exposed = exposed_spec_names(&reg);
        for name in [
            "edit_file",
            "multi_edit",
            "smart_patch",
            "smart_apply",
            "smart_context",
            "directory_tree",
            "git_diff",
            "python_exec",
        ] {
            assert!(reg.has(name), "{name} must stay registered");
            assert!(reg.tool(name).is_some(), "{name} must stay executable");
            assert!(
                !exposed.iter().any(|e| e == name),
                "{name} must not be in the model's spec list"
            );
        }
        let all: Vec<String> = reg.specs_all().into_iter().map(|s| s.name).collect();
        for name in BUILTIN_TOOL_NAMES {
            assert!(all.iter().any(|a| a == name), "{name} vanished from specs_all");
        }
    }

    #[test]
    fn non_builtin_tools_are_never_hidden() {
        let reg = registry();
        reg.register(crate::tool::FnTool::new(
            crate::tool::ToolSpec {
                name: "mcp__demo__echo".into(),
                description: "Echo.".into(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            },
            |_| Ok("ok".to_string()),
        ));
        assert!(
            reg.specs().iter().any(|s| s.name == "mcp__demo__echo"),
            "a non-built-in tool must stay on the surface"
        );
        assert!(!reg.is_builtin("mcp__demo__echo"));
    }

    #[test]
    fn alias_maps_a_hidden_name_and_records_a_warn() {
        assert_eq!(alias_target("edit_file"), Some("apply_patch"));
        assert_eq!(alias_target("multi_edit"), Some("apply_patch"));
        assert_eq!(alias_target("smart_read"), Some("read_file"));
        assert_eq!(alias_target("smart_grep"), Some("grep_files"));
        // v3.0.6 (T-P0-7): a name whose parameters the target does not accept is
        // NOT re-routed — it runs its own body instead of answering a question
        // nobody asked. This is the assertion that keeps `glob_files` from being
        // turned back into a `list_dir` call that drops its pattern.
        for retired in ["glob_files", "screenshot", "directory_tree", "smart_context"] {
            assert_eq!(alias_target(retired), None, "{retired} must not be re-routed");
        }
        // The counter is the observable trace of the warn; it is process-wide,
        // so assert growth rather than an exact total.
        assert!(alias_hit_count() >= 4, "warn counter did not move");
    }

    #[test]
    fn alias_ignores_exposed_and_unknown_names() {
        for name in ["apply_patch", "write_file", "read_file", "tool_help"] {
            assert_eq!(alias_target(name), None, "{name} is already exposed");
        }
        assert_eq!(alias_target("definitely_not_a_tool"), None, "typos must stay unknown");
    }

    #[test]
    fn alias_table_is_one_hop_complete_and_never_targets_a_hidden_tool() {
        let reg = registry();
        let mut sources: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (old, new) in TOOL_ALIASES {
            assert!(sources.insert(*old), "duplicate alias source {old}");
            assert!(reg.has(old), "alias source {old} is not registered");
            assert!(BUILTIN_TOOL_NAMES.contains(old), "alias source {old} is not a built-in");
            assert!(!is_model_exposed(old), "alias source {old} is already exposed");
            assert!(is_model_exposed(new), "alias target {new} is not exposed (no chains)");
            assert!(reg.has(new), "alias target {new} is not registered");
        }
        // Every hidden built-in must be REACHABLE — either re-routed here or
        // listed as deliberately retired. The old form of this assertion demanded
        // an alias for every hidden name, which is exactly what pushed 15
        // incapable targets into the table (T-P0-7).
        for name in BUILTIN_TOOL_NAMES {
            if is_model_exposed(name) {
                continue;
            }
            assert!(
                sources.contains(name) || ALIAS_RETIRED.iter().any(|(r, _)| *r == name),
                "hidden built-in {name} is neither re-routed nor retired: it would answer \"Tool not found\" for a capability that exists"
            );
            assert!(reg.has(name), "hidden built-in {name} must stay registered");
        }
        // The two tiers are disjoint and every retirement carries a reason.
        for (name, why) in ALIAS_RETIRED {
            assert!(
                !sources.contains(name),
                "{name} is both re-routed and retired — the choice must be one"
            );
            assert!(why.len() > 20, "{name} is retired without a real reason");
            assert!(reg.has(name), "retired name {name} must stay executable");
            assert!(BUILTIN_TOOL_NAMES.contains(name), "{name} is not a built-in");
            assert!(!is_model_exposed(name), "{name} is exposed, so retiring it is moot");
        }
    }

    #[test]
    fn executing_a_hidden_name_runs_the_exposed_tool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "alias-sentinel\n").expect("write fixture");
        let reg = registry();
        let before = alias_hit_count();
        let res = reg
            .execute("smart_read", serde_json::json!({ "path": file }), "c1")
            .expect("an aliased call must not be a missing-tool error");
        assert!(res.success, "aliased read failed: {}", res.output);
        assert!(
            res.output.contains("alias-sentinel"),
            "the exposed read_file did not run: {}",
            res.output
        );
        assert_eq!(res.name, "smart_read", "the caller's own name must survive");
        assert!(alias_hit_count() > before, "the re-route must leave a warn trace");
    }

    /// T-P0-7: `glob_files` was re-routed to `list_dir`, which has no pattern
    /// parameter, so the glob was dropped and the caller got a directory listing
    /// (a success, with the wrong answer). The name now runs its own body.
    #[test]
    fn a_retired_name_runs_its_own_body_with_its_own_parameters() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("hit.rs"), "fn a() {}\n").expect("write");
        std::fs::write(dir.path().join("miss.txt"), "nothing\n").expect("write");
        let reg = registry();
        let out = reg
            .execute(
                "glob_files",
                serde_json::json!({ "pattern": "*.rs", "dir": dir.path() }),
                "c-glob",
            )
            .expect("glob_files must still be callable");
        assert!(out.success, "glob_files failed: {}", out.output);
        assert!(out.output.contains("hit.rs"), "the pattern must be honoured: {}", out.output);
        assert!(!out.output.contains("miss.txt"), "the pattern must filter: {}", out.output);
    }

    /// T-P2-63 / T-P2-64: the two documents in this directory state the tool
    /// count, and both were wrong (46 and 36 against a 47-entry table). A count
    /// in prose is the first thing to rot, so it is pinned to the table itself.
    #[test]
    fn the_directory_docs_state_the_real_tool_count() {
        let expected = BUILTIN_TOOL_NAMES.len().to_string();
        for (file, marker, body) in [
            ("README.md", "registered tools", include_str!("README.md")),
            ("HANDOFF.md", "built-in tools", include_str!("HANDOFF.md")),
        ] {
            let first_line = body.lines().next().unwrap_or("");
            assert!(
                first_line.contains(&expected) && first_line.contains(marker),
                "{file} must state {expected} {marker} in its first line, got: {first_line}"
            );
        }
    }

    #[test]
    fn unknown_tool_still_reports_not_found() {
        let reg = registry();
        let err = reg
            .execute("definitely_not_a_tool", serde_json::json!({}), "c1")
            .expect_err("an unknown tool must stay an error");
        let msg = err.to_string();
        assert!(msg.contains("Tool not found"), "unexpected error: {msg}");
        assert!(msg.contains("definitely_not_a_tool"), "unexpected error: {msg}");
    }

    #[test]
    fn the_tool_index_lists_the_exposed_surface_and_nothing_hidden() {
        let reg = registry();
        crate::tool_docs::set_from_registry(&reg);
        let index = crate::tool_docs::tool_index_or_default();
        for name in MODEL_EXPOSED_TOOLS {
            assert!(
                index.contains(&format!("- `{name}`")),
                "exposed tool {name} has no row in the manual index"
            );
        }
        for name in [
            "edit_file",
            "multi_edit",
            "smart_context",
            "directory_tree",
            "glob_files",
            "python_exec",
        ] {
            assert!(
                !index.contains(&format!("- `{name}`")),
                "hidden tool {name} is still listed in the manual index"
            );
        }
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;
    use crate::tool::ToolRegistry;

    fn reg() -> ToolRegistry {
        let r = ToolRegistry::new();
        register_builtins(&r);
        r
    }

    /// P2-39: multi_edit edits[].replace_all was dropped by the legacy bridge,
    /// turning "replace every occurrence" into a single hunk that apply_patch
    /// refused as ambiguous.
    #[test]
    fn p2_39_legacy_multi_edit_replace_all_still_replaces_every_occurrence() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::write(dir.path().join("f.txt"), "x\nx\na\n").expect("write");
        let prev = crate::sandbox::Policy::current().workspace().to_path_buf();
        crate::sandbox::set_workspace(dir.path());
        let res = reg().execute(
            "multi_edit",
            serde_json::json!({
                "path": "f.txt",
                "edits": [{ "old": "x", "new": "y", "replace_all": true }]
            }),
            "c-p2-39-a",
        );
        crate::sandbox::set_workspace(prev);
        let res = res.expect("execute returns a result");
        assert!(res.success, "multi_edit replace_all must succeed: {}", res.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).expect("read"),
            "y\ny\na\n",
            "every occurrence must be replaced"
        );
    }

    /// P2-39, second shape: edit_file's top-level replace_all goes through the
    /// same legacy bridge.
    #[test]
    fn p2_39_legacy_edit_file_replace_all_still_replaces_every_occurrence() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::write(dir.path().join("g.txt"), "old\nkeep\nold\n").expect("write");
        let prev = crate::sandbox::Policy::current().workspace().to_path_buf();
        crate::sandbox::set_workspace(dir.path());
        let res = reg().execute(
            "edit_file",
            serde_json::json!({
                "path": "g.txt",
                "old_text": "old",
                "new_text": "new",
                "replace_all": true
            }),
            "c-p2-39-b",
        );
        crate::sandbox::set_workspace(prev);
        let res = res.expect("execute returns a result");
        assert!(res.success, "edit_file replace_all must succeed: {}", res.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("g.txt")).expect("read"),
            "new\nkeep\nnew\n",
            "every occurrence must be replaced"
        );
    }
}
