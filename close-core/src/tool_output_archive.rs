//! Local archive for oversized tool outputs.
//!
//! A tool that prints megabytes of text must not push that text into the
//! model's context window. Close therefore keeps the FULL text on disk, in
//! its own data directory, and leaves only a short summary plus the file's
//! path in the conversation. The agent can read the archived text back on
//! demand with `read_file` (offset / limit) or `grep_files`.
//!
//! Why this is not the existing truncation store: `journal::maybe_truncate_output`
//! keeps a head+tail PREVIEW in the conversation and the full text under
//! `<data>/truncations/`, but the agent can never read that file back -
//! every path under the data directory is refused by the safety classifier.
//! The archive below is the same idea with the read-back path opened:
//! `safety::paths::under_tool_outputs` lets READ-ONLY tools address
//! `<data>/tool-outputs/`, and nothing else. Writes and non-read tools stay
//! blocked there, exactly like every other part of the data directory.
//!
//! Integration points (both know the tool name and the call id):
//!
//! * the LIVE truncation path (`journal::maybe_truncate_output_for`): an
//!   oversized tool result is replaced by a head+tail preview and its full
//!   text is archived, so the preview names a file the agent can read back;
//! * the compaction pruner
//!   (`compaction_engine::CompactionEngine::prune_tool_results`): a pruned
//!   old result is archived and the archive reference is ADDED next to the
//!   prune marker, so the agent can recover the very text the marker
//!   replaced. The pruner keeps its contract (head plus marker plus tail,
//!   and an error when it cannot shrink the text).
//!
//! Naming: the file name is derived from (tool, call id, content digest), so
//! archiving the same output twice yields the SAME file (dedup) and the path
//! in the summary always names the bytes that are on disk.
//!
//! Everything here is LOCAL: the archive never leaves the machine and never
//! leaves the data directory.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Name of the archive directory, under the Close data root.
pub const ARCHIVE_DIR_NAME: &str = "tool-outputs";

/// Default size (in bytes) from which a tool output is worth archiving.
pub const DEFAULT_MIN_BYTES: u64 = 16_384;

/// Tools whose output must never be written to disk.
///
/// Empty by default: everything is persisted. The list exists so a deployment
/// that runs a tool with secret-bearing output can keep that output out of
/// the archive - the caller then keeps the original text inline.
static SENSITIVE_TOOLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Master switch. When false nothing is archived.
static ARCHIVE_ENABLED: AtomicBool = AtomicBool::new(true);

/// The smallest output (in bytes) that is archived.
static MIN_BYTES: AtomicU64 = AtomicU64::new(DEFAULT_MIN_BYTES);

/// A pointer to one archived tool output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveRef {
    /// Absolute path of the archived file.
    pub path: PathBuf,
    /// Hex SHA-256 of the archived content.
    pub sha256: String,
    /// Size of the archived content, in bytes.
    pub bytes: usize,
    /// Number of lines in the archived content.
    pub lines: usize,
    /// Name of the tool that produced the output.
    pub tool: String,
    /// Id of the tool call that produced the output.
    pub call_id: String,
}

/// The archive directory, under the Close data root.
///
/// The layout follows the existing convention of the journal store: the data
/// root is resolved in ONE place (`crate::paths`) and the concrete
/// directories hang off it.
pub fn archive_dir() -> PathBuf {
    crate::journal::data_root().join(ARCHIVE_DIR_NAME)
}

/// Hex SHA-256 of `content`.
fn sha256_hex(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(content.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Make one path component safe to use in a file name.
///
/// Everything outside `[A-Za-z0-9_-]` becomes `_`, and the result is
/// capped, so a tool name or call id can never escape the archive directory
/// or produce an unusable file name.
fn sanitize_component(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push('x');
    }
    if out.len() > 64 {
        out.truncate(64);
    }
    out
}

/// The archive file name for one (tool, call id, content) triple.
///
/// Deterministic: the same content archived under the same tool and call id
/// always names the same file.
fn archive_file_name(tool: &str, call_id: &str, digest: &str) -> String {
    let short = &digest[..8.min(digest.len())];
    format!(
        "{}-{}-{}.txt",
        sanitize_component(tool),
        sanitize_component(call_id),
        short
    )
}

/// Write `content` into `dir` and describe the result.
///
/// This is the PURE half of the module: it touches no global state, so a
/// test can archive into its own temporary directory. The file name is
/// derived from the content digest, so the same content is written ONCE and
/// the second call returns the same path.
pub fn archive_into(dir: &Path, tool: &str, call_id: &str, content: &str) -> Option<ArchiveRef> {
    let digest = sha256_hex(content);
    let path = dir.join(archive_file_name(tool, call_id, &digest));
    if !path.exists() {
        if std::fs::create_dir_all(dir).is_err() {
            return None;
        }
        if std::fs::write(&path, content).is_err() {
            return None;
        }
    }
    Some(ArchiveRef {
        path,
        sha256: digest,
        bytes: content.len(),
        lines: content.lines().count(),
        tool: tool.to_string(),
        call_id: call_id.to_string(),
    })
}

/// Archive `content` into the archive directory of the current data root.
///
/// Returns `None` when the tool is sensitive (the output must not be
/// persisted - the caller keeps the original text inline) or when the write
/// failed (same answer: the caller keeps the original text inline, so a
/// failed archive never loses output).
pub fn archive(tool: &str, call_id: &str, content: &str) -> Option<ArchiveRef> {
    if is_sensitive_tool(tool) {
        return None;
    }
    archive_into(&archive_dir(), tool, call_id, content)
}

/// Archive `content` when the feature is on and the output is large enough.
///
/// This is the entry point for callers: it applies the master switch, the
/// size threshold and the sensitive-tool list in one place.
pub fn archive_large_output(tool: &str, call_id: &str, content: &str) -> Option<ArchiveRef> {
    if !archive_enabled() {
        return None;
    }
    if (content.len() as u64) < min_bytes() {
        return None;
    }
    archive(tool, call_id, content)
}

/// One short line describing an archived output.
///
/// It carries everything the model needs to fetch the text back: the size,
/// the line count, the tool, the path, and HOW to read it.
pub fn summary(reference: &ArchiveRef) -> String {
    format!(
        "[tool output archived] {tool} produced {bytes} bytes in {lines} lines; the full text is \
saved at {path}. Read it back with read_file (offset/limit) or grep_files instead of running \
the tool again.",
        tool = reference.tool,
        bytes = reference.bytes,
        lines = reference.lines,
        path = reference.path.display(),
    )
}

/// True when `path` points inside the archive directory.
///
/// The comparison is lexical and absolute-path based, and it resolves `..`
/// first, so a path cannot borrow the archive exemption by walking out of
/// the directory.
pub fn is_archive_path(path: &Path) -> bool {
    let dir = normalize_path(&archive_dir());
    if dir.is_empty() {
        return false;
    }
    let candidate = normalize_path(path);
    candidate == dir || candidate.starts_with(&format!("{dir}/"))
}

/// Normalize a path for comparison: forward slashes, no `.` / `..` segments.
fn normalize_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Read a slice of an archived file: `offset` lines are skipped, at most
/// `limit` lines are returned.
///
/// `offset` is a 0-based LINE index. A `limit` of 0 means "no limit" (read
/// to the end of the file).
pub fn read_lines(path: &Path, offset: usize, limit: usize) -> std::io::Result<String> {
    let text = std::fs::read_to_string(path)?;
    let lines: Vec<&str> = text.lines().collect();
    let start = offset.min(lines.len());
    let end = if limit == 0 {
        lines.len()
    } else {
        start.saturating_add(limit).min(lines.len())
    };
    Ok(lines[start..end].join("\n"))
}

/// Replace the sensitive-tool list.
///
/// The list is compared case-insensitively; empty entries are dropped.
pub fn set_sensitive_tools(list: &[String]) {
    let mut store = SENSITIVE_TOOLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.clear();
    for tool in list {
        let name = tool.trim().to_ascii_lowercase();
        if !name.is_empty() {
            store.push(name);
        }
    }
}

/// The current sensitive-tool list.
pub fn sensitive_tools() -> Vec<String> {
    let store = SENSITIVE_TOOLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.clone()
}

/// True when the output of `tool` must not be persisted.
pub fn is_sensitive_tool(tool: &str) -> bool {
    let name = tool.trim().to_ascii_lowercase();
    if name.is_empty() {
        return false;
    }
    let store = SENSITIVE_TOOLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    store.iter().any(|entry| entry == &name)
}

/// Turn the archive on or off for this process.
pub fn set_archive_enabled(enabled: bool) {
    ARCHIVE_ENABLED.store(enabled, Ordering::SeqCst);
}

/// Whether the archive is on for this process.
pub fn archive_enabled() -> bool {
    ARCHIVE_ENABLED.load(Ordering::SeqCst)
}

/// Set the smallest output (in bytes) that is archived.
pub fn set_min_bytes(bytes: u64) {
    MIN_BYTES.store(bytes, Ordering::SeqCst);
}

/// The smallest output (in bytes) that is archived.
pub fn min_bytes() -> u64 {
    MIN_BYTES.load(Ordering::SeqCst)
}

/// A compact reference to an archived output: just the path.
fn compact_reference(reference: &ArchiveRef) -> String {
    format!("[tool output archived: {}]", reference.path.display())
}

/// Add the archive reference to an already pruned text.
///
/// `pruned` is the text the compaction pruner produced (head plus marker
/// plus tail) and `marker` is the prune marker it contains. The archived
/// content is the text the pruner is about to drop, so the reference is
/// placed right next to the marker.
///
/// `budget` is the character budget the pruned text has to stay inside: a
/// reference that would break the budget is replaced by a shorter one, and
/// when even that does not fit the pruned text is returned unchanged (the
/// archived file still exists on disk).
///
/// Returns `None` when nothing was archived.
pub fn externalize(
    tool: &str,
    call_id: &str,
    original: &str,
    pruned: &str,
    marker: &str,
    budget: usize,
) -> Option<String> {
    let reference = archive_large_output(tool, call_id, original)?;
    for line in [summary(&reference), compact_reference(&reference)] {
        let candidate = match pruned.find(marker) {
            Some(position) => {
                let mut text = String::with_capacity(pruned.len() + line.len() + 1);
                text.push_str(&pruned[..position]);
                text.push_str(marker);
                text.push('\n');
                text.push_str(&line);
                text.push_str(&pruned[position + marker.len()..]);
                text
            }
            None => {
                let mut text = String::with_capacity(pruned.len() + line.len() + 1);
                text.push_str(pruned);
                text.push('\n');
                text.push_str(&line);
                text
            }
        };
        if candidate.chars().count() <= budget {
            return Some(candidate);
        }
    }
    Some(pruned.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tool name no other test uses, so the process-wide sensitive list
    /// cannot be disturbed by a parallel test.
    const SENSITIVE_TOOL: &str = "unit_test_sensitive_tool";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "close-archive-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_name_is_deterministic_for_tool_call_and_content() {
        let dir = temp_dir("name");
        let first = archive_into(&dir, "read_file", "call-1", "hello archive").unwrap();
        let second = archive_into(&dir, "read_file", "call-1", "hello archive").unwrap();
        assert_eq!(first.path, second.path);
        let name = first
            .path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(name.starts_with("read_file-call-1-"), "name was {name}");
        assert!(name.ends_with(".txt"), "name was {name}");
        assert_eq!(name.len(), "read_file-call-1-".len() + 8 + ".txt".len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_content_is_written_once() {
        let dir = temp_dir("dedup");
        let first = archive_into(&dir, "run_shell", "c9", "same bytes").unwrap();
        let second = archive_into(&dir, "run_shell", "c9", "same bytes").unwrap();
        assert_eq!(first.path, second.path);
        assert_eq!(first.sha256, second.sha256);
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(entries.len(), 1, "the archive must hold one file");
        assert_eq!(
            std::fs::read_to_string(&first.path).unwrap(),
            "same bytes".to_string()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn different_content_gets_different_files() {
        let dir = temp_dir("distinct");
        let first = archive_into(&dir, "run_shell", "c9", "one").unwrap();
        let second = archive_into(&dir, "run_shell", "c9", "two").unwrap();
        assert_ne!(first.path, second.path);
        assert_ne!(first.sha256, second.sha256);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sensitive_tool_is_refused() {
        set_sensitive_tools(&[SENSITIVE_TOOL.to_string()]);
        assert!(is_sensitive_tool(SENSITIVE_TOOL));
        assert!(is_sensitive_tool(&SENSITIVE_TOOL.to_ascii_uppercase()));
        // The refusal happens BEFORE any file system work, so a refused call
        // writes nothing at all.
        assert!(archive(SENSITIVE_TOOL, "call-x", "secret bytes").is_none());
        set_sensitive_tools(&[]);
        assert!(!is_sensitive_tool(SENSITIVE_TOOL));
    }

    #[test]
    fn summary_names_the_path_and_the_read_back() {
        let dir = temp_dir("summary");
        let reference = archive_into(
            &dir,
            "grep_files",
            "c3",
            "line one
line two
",
        )
        .unwrap();
        let text = summary(&reference);
        assert!(text.contains(&reference.path.display().to_string()));
        assert!(text.contains("grep_files"));
        assert!(text.contains("read_file"));
        assert!(text.contains("grep_files"));
        assert!(text.contains(&reference.bytes.to_string()));
        assert_eq!(text.lines().count(), 1, "the summary is one line");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_lines_honours_offset_and_limit() {
        let dir = temp_dir("read");
        let body = "l0
l1
l2
l3
l4";
        let reference = archive_into(&dir, "run_shell", "c1", body).unwrap();
        let slice = read_lines(&reference.path, 1, 2).unwrap();
        assert_eq!(slice, "l1\nl2");
        let tail = read_lines(&reference.path, 3, 0).unwrap();
        assert_eq!(tail, "l3\nl4");
        let past_end = read_lines(&reference.path, 99, 10).unwrap();
        assert_eq!(past_end, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_directory_is_created_on_demand() {
        let dir = temp_dir("created").join("nested").join("tool-outputs");
        assert!(!dir.exists());
        let reference = archive_into(&dir, "run_shell", "c1", "bytes").unwrap();
        assert!(dir.exists());
        assert!(reference.path.exists());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn the_switch_and_size_threshold_gate_the_archive() {
        // Only the paths that return None are exercised here, so nothing is
        // written to the real data root.
        let prev_enabled = archive_enabled();
        let prev_min = min_bytes();
        set_archive_enabled(false);
        set_min_bytes(1);
        assert!(
            archive_large_output("unit_test_switch_tool", "c1", "some long text").is_none(),
            "the master switch off must archive nothing"
        );
        set_archive_enabled(true);
        set_min_bytes(1_000);
        assert!(
            archive_large_output("unit_test_switch_tool", "c1", "short").is_none(),
            "an output below the threshold must not be archived"
        );
        set_archive_enabled(prev_enabled);
        set_min_bytes(prev_min);
    }

    #[test]
    fn archive_path_detection_is_lexical() {
        // is_archive_path compares against the archive directory of the
        // current data root. Pure lexical check: nothing is written.
        let dir = archive_dir();
        assert!(is_archive_path(&dir.join("run_shell-c1-0123abcd.txt")));
        assert!(is_archive_path(&dir));
        assert!(!is_archive_path(Path::new("/tmp/other/file.txt")));
        // `..` cannot borrow the exemption: resolving leaves the archive dir.
        assert!(!is_archive_path(&dir.join("..").join("outside.txt")));
    }
}
