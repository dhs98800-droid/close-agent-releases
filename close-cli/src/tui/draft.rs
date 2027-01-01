//! v5.3.1 (T12): the TUI draft survives a crash.
//!
//! WHY
//!
//! The composer keeps its text in the PROCESS. A long prompt that took the
//! user five minutes to type is gone when the terminal is closed, when the
//! machine reboots, or when the agent crashes. The draft is the one piece of
//! work in a TUI session that the user cannot reproduce from a transcript.
//!
//! THE FIVE INVARIANTS
//!
//! I1  One file per session, under the LOCAL data root. The draft belongs to
//!     the conversation it was written in, not to a global scratch space.
//! I2  The file is small. A draft above [MAX_DRAFT_BYTES] is truncated: a
//!     draft is a prompt, not a document.
//! I3  The write is atomic (temp file + rename), so a crash in the middle of
//!     a write leaves the PREVIOUS draft, never half a file.
//! I4  An error is never fatal. The TUI keeps working when the disk is full
//!     or the directory cannot be created; the caller logs and continues.
//! I5  A restored draft is still the user's: it comes back into the
//!     composer, editable and deletable, and it is not sent until the user
//!     sends it.
//!
//! Every path-taking function has a "in this directory" twin, so a test can
//! work in a throwaway directory and never touch the user's real data root.

use std::path::{Path, PathBuf};

/// Subdirectory of the data root that holds the drafts.
pub const DRAFTS_DIR_NAME: &str = "tui_drafts";

/// Ceiling on one draft file.
pub const MAX_DRAFT_BYTES: usize = 256 * 1024;

/// The key of a draft that was written before a session existed.
pub const UNASSIGNED: &str = "unassigned";

/// The directory the drafts live in.
pub fn drafts_dir() -> PathBuf {
    close_core::paths::data_root().join(DRAFTS_DIR_NAME)
}

/// A file name that is safe on every platform and still unique.
///
/// A session id is a uuid, so the common case is already safe. A name that
/// carries anything else is rewritten and gets a short digest of the original
/// appended, so two different ids never share a file.
pub fn file_stem(session_id: &str) -> String {
    let safe: bool = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if safe {
        return session_id.to_string();
    }
    let cleaned: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let short = blake3::hash(session_id.as_bytes())
        .to_hex()
        .chars()
        .take(8)
        .collect::<String>();
    format!("{cleaned}-{short}")
}

/// The path of one session's draft inside a directory.
pub fn path_in(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{}.json", file_stem(session_id)))
}

/// The path of one session's draft.
pub fn draft_path(session_id: &str) -> PathBuf {
    path_in(&drafts_dir(), session_id)
}

/// The draft of one session, if there is one.
///
/// A malformed file is an ERROR (never a silent empty draft: the user must be
/// able to tell that something went wrong), and a missing file is simply
/// "no draft".
pub fn load_in(dir: &Path, session_id: &str) -> Result<Option<String>, String> {
    let path = path_in(dir, session_id);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read the draft {}: {e}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    let text = value
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

/// The draft of one session, if there is one.
pub fn load(session_id: &str) -> Result<Option<String>, String> {
    load_in(&drafts_dir(), session_id)
}

/// Write the draft of one session.
///
/// An empty draft is a DELETE: there is nothing to restore, and a stale file
/// would put an old prompt back into the composer.
pub fn save_in(dir: &Path, session_id: &str, text: &str) -> Result<(), String> {
    if text.is_empty() {
        return clear_in(dir, session_id);
    }
    let mut stored = text.to_string();
    let mut truncated = false;
    if stored.len() > MAX_DRAFT_BYTES {
        // Cut on a character boundary so the file stays valid UTF-8.
        let mut cut = MAX_DRAFT_BYTES;
        while cut > 0 && !stored.is_char_boundary(cut) {
            cut -= 1;
        }
        stored.truncate(cut);
        truncated = true;
    }
    let path = path_in(dir, session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create the draft directory: {e}"))?;
    }
    let payload = serde_json::json!({
        "session_id": session_id,
        "text": stored,
        "truncated": truncated,
        "updated_at": close_core::approval::now_secs(),
    });
    let encoded =
        serde_json::to_string(&payload).map_err(|e| format!("cannot encode the draft: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, encoded.as_bytes())
        .map_err(|e| format!("could not write the draft: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not replace the draft: {e}")
    })
}

/// Write the draft of one session.
pub fn save(session_id: &str, text: &str) -> Result<(), String> {
    save_in(&drafts_dir(), session_id, text)
}

/// Remove the draft of one session.
pub fn clear_in(dir: &Path, session_id: &str) -> Result<(), String> {
    let path = path_in(dir, session_id);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot remove the draft {}: {e}", path.display())),
    }
}

/// Remove the draft of one session.
pub fn clear(session_id: &str) -> Result<(), String> {
    clear_in(&drafts_dir(), session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temp dir");
        let _ = tag;
        dir
    }

    #[test]
    fn a_draft_is_restored_after_a_restart() {
        let dir = temp_dir("restore");
        save_in(dir.path(), "s1", "the prompt the user was typing").unwrap();
        // A new process would read the same file.
        let restored = load_in(dir.path(), "s1").unwrap();
        assert_eq!(
            restored.as_deref(),
            Some("the prompt the user was typing")
        );
    }

    #[test]
    fn the_drafts_of_two_sessions_do_not_mix() {
        let dir = temp_dir("separate");
        save_in(dir.path(), "s1", "first").unwrap();
        save_in(dir.path(), "s2", "second").unwrap();
        assert_eq!(load_in(dir.path(), "s1").unwrap().as_deref(), Some("first"));
        assert_eq!(load_in(dir.path(), "s2").unwrap().as_deref(), Some("second"));
    }

    #[test]
    fn an_empty_draft_removes_the_file() {
        let dir = temp_dir("empty");
        save_in(dir.path(), "s1", "something").unwrap();
        assert!(path_in(dir.path(), "s1").exists());
        save_in(dir.path(), "s1", "").unwrap();
        assert!(!path_in(dir.path(), "s1").exists());
        assert_eq!(load_in(dir.path(), "s1").unwrap(), None);
    }

    #[test]
    fn a_huge_draft_is_truncated_to_the_limit() {
        let dir = temp_dir("huge");
        let huge = "x".repeat(MAX_DRAFT_BYTES + 1000);
        save_in(dir.path(), "s1", &huge).unwrap();
        let restored = load_in(dir.path(), "s1").unwrap().unwrap_or_default();
        assert!(
            restored.len() <= MAX_DRAFT_BYTES,
            "the draft must stay inside the limit: {}",
            restored.len()
        );
        assert!(restored.starts_with('x'));
    }

    #[test]
    fn a_multibyte_draft_is_cut_on_a_character_boundary() {
        let dir = temp_dir("utf8");
        let huge = "\u{20ac}".repeat(MAX_DRAFT_BYTES);
        save_in(dir.path(), "s1", &huge).unwrap();
        let restored = load_in(dir.path(), "s1").unwrap().unwrap_or_default();
        assert!(restored.len() <= MAX_DRAFT_BYTES);
        assert!(std::str::from_utf8(restored.as_bytes()).is_ok());
    }

    #[test]
    fn a_malformed_draft_is_an_error_not_an_empty_draft() {
        let dir = temp_dir("broken");
        let path = path_in(dir.path(), "s1");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(load_in(dir.path(), "s1").is_err());
    }

    #[test]
    fn an_unsafe_session_id_still_gets_its_own_file_inside_the_directory() {
        let dir = temp_dir("unsafe");
        save_in(dir.path(), "../../escape", "text").unwrap();
        let path = path_in(dir.path(), "../../escape");
        assert_eq!(
            path.parent(),
            Some(dir.path()),
            "the draft must stay inside the drafts directory: {path:?}"
        );
        assert_eq!(load_in(dir.path(), "../../escape").unwrap().as_deref(), Some("text"));
    }

    #[test]
    fn two_different_ids_never_share_a_file() {
        assert_ne!(file_stem("a/b"), file_stem("a_b"));
        assert_ne!(file_stem("../x"), file_stem("../y"));
    }
}
