//! Journal / trash / undo — track file changes made by the agent and allow
//! undoing them.
//!
//! Storage lives in the application data dir (NOT the user's workspace) so that
//! "clean the desktop" style tasks never treat it as a target. The concrete
//! directories are resolved by [`crate::paths`] — see that module for the
//! authoritative layout. This file only reads them through
//! [`crate::paths::journal_dir`] / [`crate::paths::trash_dir`].
//!
//! A journal records the files that existed before a mutating operation and
//! what changed; undo restores them in reverse order.
//!
//! The PRE-IMAGE contract (invariant I2): a backup of the original bytes must be
//! on disk BEFORE the write that changes them. Tools that perform their own
//! `std::fs::write` must call [`pre_image`] first — see its documentation.

use std::collections::BTreeMap;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Default size cap for files copied into the undo store (2 MiB).
///
/// This is a DEFAULTS-ONLY guard against unbounded disk use; it is overridable
/// through `CLOSE_UNDO_MAX_FILE_BYTES` so a user who needs to undo edits to
/// large files can raise it. Files above the cap are never silently treated as
/// recoverable: they are reported as `too_large` in the protection report and
/// recorded in `UndoManifest::unprotected`.
pub const MAX_JOURNAL_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Max number of files snapshotted per operation (1000), overridable through
/// `CLOSE_UNDO_MAX_SNAPSHOT_FILES`.
pub const MAX_SNAPSHOT_FILES: usize = 1000;

/// Field names whose value is a credential. Matched case-insensitively.
const SECRET_KEYS: &[&str] = &[
    "api_key",
    "apikey",
    "api-key",
    "x-api-key",
    "access_token",
    "access-token",
    "refresh_token",
    "secret",
    "secret_key",
    "client_secret",
    "password",
    "passwd",
    "authorization",
    "proxy-authorization",
    "token",
    "private_key",
    "apiKey",
];

// Thread-local current task id, set by the agent before running a tool so file
// tools can register undo/trash entries without threading task_id through every
// tool call signature.
thread_local! {
    static CURRENT_TASK: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// RAII scope for a temporary current task id (workflow runs, nested steps).
/// Restores the previous id on drop so a workflow step cannot leak its journal
/// task into the calling agent turn.
pub struct TaskIdGuard {
    previous: String,
}

/// task id -> session (conversation) id. Used to scope "commit the previous turn"
/// to the SAME conversation, so a concurrent task in another conversation never
/// has its rollback data deleted (invariant I2 under concurrency).
static TASK_SESSIONS: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(None);

/// Metadata for one file in a snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub path: PathBuf,
    pub size: u64,
    pub mtime_ms: i64,
}

/// A snapshot of a directory's immediate files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DirSnapshot {
    pub files: BTreeMap<PathBuf, FileMeta>,
    /// True when `MAX_SNAPSHOT_FILES` was hit and entries were skipped.
    #[serde(default)]
    pub truncated: bool,
}

/// A detected change between two snapshots.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileChange {
    pub path: PathBuf,
    /// "created" | "modified" | "deleted"
    pub kind: String,
    /// Where the original was copied (for restore), if any.
    pub backup_path: Option<PathBuf>,
    /// Why this change is (or is not) recoverable: `backed_up`, `new_file`,
    /// `too_large`, `excluded`, `copy_failed`, `metadata_failed`,
    /// `not_a_file`, or `backup_missing`.
    #[serde(default)]
    pub backup_status: String,
    /// v3.0.3 B-01: lines the change ADDED, measured from the before-backup and
    /// the file on disk after the call. `None` when the pair could not be read;
    /// `diff_note` then says why, and the UI shows "?" instead of a number it
    /// did not measure. Old manifests deserialize as `None`.
    #[serde(default)]
    pub added: Option<usize>,
    /// v3.0.3 B-01: lines the change REMOVED. For a new file this is `Some(0)`
    /// — a real zero, not "unknown".
    #[serde(default)]
    pub removed: Option<usize>,
    /// v3.0.3 B-01: the sentence the expanded pane shows when `added`/`removed`
    /// are absent. Empty when the counts are present.
    #[serde(default)]
    pub diff_note: String,
    /// v3.0.6 (D-02): WHO says this file was created, which decides whether
    /// undo may delete it.
    ///
    /// * `declared` — a writing tool named the path while it did not exist and
    ///   then wrote it (`pre_image`, `record_created`). Undo deletes it.
    /// * `observed` — the path appeared inside a window this module watched and
    ///   the entry is ATTESTED (see [`ObservedChange::attested`]). Undo deletes
    ///   it only after re-checking the recorded content hash.
    /// * `observed_unattested` — the path appeared, but the baseline it was
    ///   compared against was incomplete (walk capped, a directory unreadable,
    ///   or the file's own content older than the baseline). Absence from such a
    ///   baseline proves nothing, so undo reports it and deletes NOTHING.
    ///
    /// An empty value is the pre-3.0.6 shape: those manifests only ever came
    /// from a declared writer or the legacy single-directory diff, so it keeps
    /// the historical meaning (see [`FileChange::origin`]).
    #[serde(default)]
    pub origin: String,
    /// blake3 of the file's bytes at the moment the journal saw it complete.
    /// Undo re-hashes before deleting, so a file the user edited after the agent
    /// created it is never destroyed. Absent for legacy manifests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

/// v3.0.3 B-01: the largest pair this module will diff line by line.
///
/// Above it the count would be an estimate dressed as a measurement, which is
/// exactly what the "?" was protecting against. The caller records the reason.
pub const DIFF_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Manifest of undoable operations for a task.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UndoManifest {
    pub task_id: String,
    pub changes: Vec<FileChange>,
    /// Files too large / too many to back up (cannot be restored).
    pub unprotected: Vec<PathBuf>,
    /// Files moved to trash (restore = move back).
    pub trashed: Vec<TrashEntry>,
    /// A snapshot hit `MAX_SNAPSHOT_FILES`; some changes may not be recorded.
    #[serde(default)]
    pub snapshot_truncated: bool,
    pub applied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashEntry {
    pub original_path: PathBuf,
    pub trash_path: PathBuf,
}

/// Detailed protection report: backups plus a reason for every target that
/// could NOT be backed up. The reason is persisted on the `FileChange`
/// (`backup_status`) and surfaced in the undo summary, so "recorded" never
/// silently means "guaranteed recoverable".
pub struct ProtectionReport {
    pub backups: Vec<(PathBuf, PathBuf)>,
    pub unprotected: Vec<(PathBuf, String)>,
}

/// Outcome of a write-ahead backup for ONE tool call (v1.0.70, audit B-01/B-02).
///
/// `unprotected` is the honest half of the contract: every target that could
/// NOT be backed up is listed with a reason, so no caller can claim an
/// operation was recoverable when it was not. Nothing here ever injects a
/// confirmation prompt (invariant I1) — the caller either proceeds with a
/// truthful warning or refuses on its own.
#[derive(Debug, Default, Clone)]
pub struct PreImage {
    /// (original path, backup path) for every target that now has a pre-image.
    pub backups: Vec<(PathBuf, PathBuf)>,
    /// Targets that did not exist yet; undo removes them.
    pub created: Vec<PathBuf>,
    /// Targets that exist but could not be protected, with a reason.
    pub unprotected: Vec<(PathBuf, String)>,
    /// Task id the entries were written under ("" when no scope was active).
    pub task_id: String,
}

/// Retention caps for the undo store, overridable through
/// `CLOSE_UNDO_MAX_TASKS` / `CLOSE_UNDO_MAX_BYTES`.
pub const MAX_RETAINED_TASKS: usize = 64;

pub const MAX_RETAINED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

// ---------------------------------------------------------------------------
// v3.0.6 (D-01 / D-02) - the write scope of ONE tool call
// ---------------------------------------------------------------------------
//
// The 3.0.5 ledger derived its scope from the tool argument NAMES: the parent
// directories of the "path" / "paths" arguments, snapshotted one level deep
// (recursive = false). Two real calls have neither argument:
//
//   * apply_patch - its only argument is the patch text;
//   * run_shell   - its arguments are a command line (plus an optional "dir").
//
// So the ledger watched the workspace root, one level deep. A patch or a shell
// command that changed src/foo.rs changed nothing the ledger could see: the turn
// recorded no file change (and was then downgraded to NeedsInput with
// "no file changes"), the tool card drew no +N/-M, and undo answered "no undoable
// change found". Worse, a file that merely APPEARED at the root during the call
// window - created by anything else - was recorded as created and then DELETED
// by undo: a file the agent never made.
//
// The fix is to stop inferring the scope from argument names and take it from
// what actually happened, in two channels:
//
//   1. DECLARED - every tool that writes through this module (pre_image,
//      record_created, record_trash) says exactly which paths it is about to
//      write and whether they existed. That is a fact reported by the writer,
//      not a guess from an argument name.
//   2. OBSERVED - for a tool that cannot declare (a shell command runs an
//      arbitrary program), the journal indexes the tree under the directory the
//      command runs in, before and after, and keeps the DELTA. The index is
//      metadata only (path, size, mtime): no file content is copied, which is
//      what made the old bulk snapshot unaffordable.
//
// Both channels are bounded, and undo deletes nothing it cannot attest.

/// One path a tool declared it was writing, recorded while the call runs.
#[derive(Debug, Clone)]
pub struct DeclaredWrite {
    pub path: PathBuf,
    /// The state of the file BEFORE the write: false means the tool created it.
    pub existed: bool,
    /// A copy of the original bytes (journal pre-image or trash entry).
    pub backup: Option<PathBuf>,
    /// Which hook reported it: pre_image / record_created / record_trash.
    pub by: &'static str,
}

/// v3.0.6: the recorder is GLOBAL and keyed by task id, NOT thread-local.
///
/// A tool body does not always run on the thread that started the call:
/// `ToolRegistry::execute_with_progress` hands it to `util::off_runtime`, which
/// moves it to its own thread whenever the caller is inside a Tokio runtime (the
/// GUI turn runner is). A thread-local recorder was therefore empty in the real
/// product and only ever worked in an in-process test - which is how the first
/// version of this fix passed its own suite and recorded nothing in the app.
static CALL_WRITES: std::sync::Mutex<Vec<(String, DeclaredWrite)>> =
    std::sync::Mutex::new(Vec::new());

/// How many entries one recursive index may hold (20000), overridable through
/// CLOSE_JOURNAL_MAX_INDEX_ENTRIES.
///
/// This is NOT the pre-image copy cap (MAX_SNAPSHOT_FILES): an index only stats
/// entries, so it can afford many more of them than a copy can. Hitting it marks
/// the index incomplete, and an incomplete index attests nothing - a bounded
/// walk must never turn into a bounded lie.
pub const MAX_INDEX_ENTRIES: usize = 20_000;

/// How many directories one recursive index may visit (4000), overridable
/// through CLOSE_JOURNAL_MAX_INDEX_DIRS.
pub const MAX_INDEX_DIRS: usize = 4_000;

/// A recursive, metadata-only picture of the files under some roots.
///
/// "complete" is the load-bearing field: it is true only when the walk visited
/// every directory it was allowed to and stopped because there was nothing left
/// to visit. When it is false the index is a partial picture, and "not in the
/// index" must never be read as "did not exist".
#[derive(Debug, Clone, Default)]
pub struct TreeIndex {
    pub files: BTreeMap<PathBuf, FileMeta>,
    /// Bytes read from small files by the walk, kept only when the caller asked
    /// for pre-images (`index_tree_with_pre_images`).
    ///
    /// This is the ONLY way the observed channel can be undoable. A declared
    /// write names its target before it runs, so the journal can copy it; a
    /// shell command does not, so the path is known only from the AFTER index,
    /// by which time the old bytes are gone. Capturing them during the before
    /// walk is what turns "we noticed src/lib.rs changed" into "we can put it
    /// back". Bounded by [`PRE_IMAGE_TOTAL_BYTES`] / [`PRE_IMAGE_FILE_BYTES`].
    pub pre_images: BTreeMap<PathBuf, Vec<u8>>,
    /// Every directory the walk actually enumerated.
    pub dirs: std::collections::BTreeSet<PathBuf>,
    pub complete: bool,
    pub truncated: bool,
    pub entries_seen: usize,
    pub dirs_seen: usize,
    /// Directories whose contents could not be listed at all.
    pub unreadable: usize,
    /// Wall-clock start of the walk (ms since the Unix epoch): a file whose
    /// content is OLDER than this cannot have been produced inside the window
    /// that follows, so it is not attested as created there.
    pub started_ms: i64,
    pub elapsed_ms: u128,
}

/// How many bytes one before-index may hold as pre-images (16 MiB).
///
/// Past this the walk keeps indexing (metadata is cheap and unbounded-ish) but
/// stops capturing content, so the change is still REPORTED and simply not
/// undoable — which is what the manifest says, in words, instead of pretending.
pub const PRE_IMAGE_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Files larger than this (1 MiB) are indexed but never captured as pre-images.
pub const PRE_IMAGE_FILE_BYTES: u64 = 1024 * 1024;

/// The `.gitignore` rules that apply to one index walk.
///
/// A file the project itself declares generated is not part of the user's
/// change set: `cargo test` creating `Cargo.lock` used to be recorded as a file
/// the AGENT created, so `undo` offered to delete a regenerable artefact while
/// the source edit that mattered was missing from the ledger entirely. The
/// repository already states which files those are, so the walk asks it — the
/// same rule the search tools in this crate already honour.
#[derive(Default)]
struct IgnoreRules {
    matchers: Vec<ignore::gitignore::Gitignore>,
}

/// One file the observed channel saw change, with the reason it may or may not
/// be attributed to the call that produced it.
#[derive(Debug, Clone)]
pub struct ObservedChange {
    pub path: PathBuf,
    /// "created" | "modified" | "deleted".
    pub kind: String,
    /// True when the journal can vouch that this change happened INSIDE the
    /// window and was produced by the watched work:
    ///
    /// * the baseline enumerated the file parent directory (so "absent" means
    ///   "we looked there and it was not there") and was complete;
    /// * for a creation, the file content is younger than the baseline start.
    ///
    /// An unattested change is still REPORTED (the user should see it), but undo
    /// will not delete it.
    pub attested: bool,
    /// Why "attested" is what it is, in words, for the manifest and the UI.
    pub why: String,
}

mod index;
mod session;
mod snapshot;
mod undo;

pub use index::begin_call_writes;
pub use index::change_is_undoable;
pub use index::content_hash;
use index::copy_tree;
use index::copy_tree_depth;
pub use index::diff_index;
pub use index::diff_snapshots;
pub use index::exec_scope_dirs;
pub use index::existing_pre_image;
pub use index::index_tree;
use index::index_tree_inner;
pub use index::index_tree_with_pre_images;
pub use index::list_recent_manifests;
pub use index::load_manifest;
pub use index::load_manifest_in;
use index::load_manifest_or_new;
use index::load_manifest_or_new_in;
pub use index::max_index_dirs;
pub use index::max_index_entries;
use index::move_path;
use index::mtime_of;
pub use index::note_write;
use index::now_ms;
pub use index::record_created;
pub use index::record_trash;
pub use index::save_manifest;
pub use index::save_manifest_in;
pub use index::take_call_writes;
pub use index::trash_path;
use index::with_calls;
pub use session::append_audit;
pub use session::append_audit_at;
pub use session::attachments_dir;
pub use session::current_task;
pub use session::data_root;
pub use session::enter_task;
use session::env_u64;
use session::env_usize;
pub use session::forget_task_session;
pub use session::journal_dir;
pub use session::load_task_sessions_from;
use session::mask_keep;
use session::mask_pattern;
use session::mask_quoted;
pub use session::max_journal_file_bytes;
pub use session::max_snapshot_files;
pub use session::maybe_truncate_output;
/// v5.3.1: truncate an oversized tool output AND archive its full text in the
/// readable local archive.
pub use session::maybe_truncate_output_for;
pub use session::persist_task_sessions_to;
pub use session::plans_dir;
pub use session::redact_secrets;
use session::redact_secrets_preserving_payloads;
use session::remove_task_session_local;
pub use session::resolve_plans_path;
pub use session::session_store_path;
pub use session::set_current_task;
pub use session::set_task_session;
pub use session::task_session;
pub use session::tasks_for_session;
pub use session::trash_dir;
pub use session::truncations_dir;
use session::with_task_sessions;
pub use snapshot::arg_parent_dirs;
pub use snapshot::arg_target_files;
use snapshot::backup_file_once;
use snapshot::backup_name_for;
pub use snapshot::backup_paths;
pub use snapshot::backup_paths_report;
pub use snapshot::backup_paths_report_detailed;
pub use snapshot::commit_others;
pub use snapshot::commit_session_others;
pub use snapshot::commit_session_others_at;
use snapshot::delete_pair_at;
use snapshot::dir_mtime;
pub use snapshot::fill_line_counts;
use snapshot::is_excluded_ext;
use snapshot::is_excluded_path;
use snapshot::lcs_len;
pub use snapshot::line_counts;
pub use snapshot::max_retained_bytes;
pub use snapshot::max_retained_tasks;
use snapshot::pair_bytes;
pub use snapshot::pre_image;
pub use snapshot::pre_image_at;
pub use snapshot::pre_image_for_task;
use snapshot::prune_root_scoped;
pub use snapshot::prune_startup;
pub use snapshot::prune_startup_at;
pub use snapshot::prune_startup_at_with_limits;
pub use snapshot::snapshot_dir;
pub use snapshot::snapshot_dirs;
pub use snapshot::store_pre_image_bytes;
pub use snapshot::store_root_at;
pub use snapshot::trash_root_at;
use snapshot::tree_bytes;
use snapshot::upsert_change;
pub use undo::apply_undo;
pub use undo::apply_undo_file;

#[cfg(test)]
mod line_count_tests;
#[cfg(test)]
mod pre_image_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod startup_prune_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2_journal_tests;
