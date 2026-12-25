//! v1.0.126 — what a high-risk call would touch.
//!
//! 1.0.125 used this module for BOTH the preview and a two-phase confirmation
//! token. The token is gone: approval now happens in place, inside the tool
//! call (`crate::approval`), and the model never sees a token or sends a second
//! call. What survives is the part that made the question answerable: a
//! quantified preview — how many entries, how many bytes, which paths.
//!
//! `preview_for` is best effort and bounded. A preview that cannot be computed
//! degrades to zero; it never fails the call and never scans the whole disk.

use serde::Serialize;
use serde_json::Value;

/// A quantified preview of what the call would do. "About to delete some
/// files" is not actionable; "delete 3 files, 1.2 MB, /a /b /c" is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConfirmPreview {
    /// How many filesystem entries the call would affect (0 = unknown/none).
    pub affected_count: u64,
    /// Total bytes that would be affected (0 = unknown).
    pub bytes: u64,
    /// The concrete targets, longest-first, capped so one call cannot flood the
    /// transcript.
    pub targets: Vec<String>,
}

impl ConfirmPreview {
    fn push_target(&mut self, path: String) {
        if self.targets.len() < MAX_PREVIEW_TARGETS && !self.targets.iter().any(|t| t == &path) {
            self.targets.push(path);
        }
    }
}

const MAX_PREVIEW_TARGETS: usize = 12;
/// Bound on the directory walk used to quantify a recursive delete. A preview
/// must never turn into a full filesystem scan.
const MAX_SCAN_ENTRIES: u64 = 5_000;

/// Quantify what the call would touch. Best effort, bounded, never panics: a
/// preview that cannot be computed is `0`/empty, never an error (the call still
/// needs approval, just with less detail).
pub fn preview_for(tool: &str, args: &Value, cwd: &str) -> ConfirmPreview {
    let mut p = ConfirmPreview::default();
    match tool {
        "delete_file" => {
            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                add_path(&mut p, cwd, path);
            }
        }
        "write_file" => {
            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                p.affected_count = 1;
                p.bytes = args
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(|s| s.len() as u64)
                    .unwrap_or(0);
                p.push_target(path.to_string());
            }
        }
        "edit_file" | "multi_edit" | "smart_apply" | "smart_patch" => {
            if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
                p.affected_count = 1;
                p.push_target(path.to_string());
                // The new text is the best available size estimate.
                for key in ["new", "new_string", "content", "replacement"] {
                    if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
                        p.bytes = p.bytes.max(s.len() as u64);
                    }
                }
            }
        }
        "run_shell" | "python_exec" | "cargo_exec" | "git_restore" => {
            // Extract anything that looks like a filesystem path and stat it.
            let text = args
                .get("command")
                .or_else(|| args.get("code"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            for cand in path_candidates(text) {
                add_path(&mut p, cwd, &cand);
            }
        }
        _ => {}
    }
    // Resolve relative targets against the workspace so the user sees a path
    // they can check, not a bare fragment.
    for t in &mut p.targets {
        if !t.starts_with('/') && !t.starts_with('~') && !t.contains(':') {
            *t = format!("{}/{}", cwd.trim_end_matches('/'), t);
        }
    }
    p
}

fn add_path(p: &mut ConfirmPreview, cwd: &str, path: &str) {
    let path = path.trim();
    if path.is_empty() {
        return;
    }
    // v3.0.6 (P2): a relative target was stat'ed as written, so its size and
    // entry count came from the PROCESS working directory -- usually a
    // different tree than the workspace the card is asking about, and the user
    // was shown the numbers of a file they had not selected. It is resolved
    // against the workspace now, which is also what the display line claims.
    let resolved = if path.starts_with('/') || path.starts_with('~') || path.contains(':') {
        std::path::PathBuf::from(path)
    } else {
        std::path::Path::new(cwd).join(path)
    };
    let meta = std::fs::symlink_metadata(&resolved);
    match meta {
        Ok(m) if m.is_dir() => {
            let (count, bytes) = dir_size(&resolved.to_string_lossy());
            p.affected_count += count;
            p.bytes += bytes;
            p.push_target(resolved.to_string_lossy().to_string());
        }
        Ok(m) => {
            p.affected_count += 1;
            p.bytes += m.len();
            p.push_target(resolved.to_string_lossy().to_string());
        }
        // A path that does not exist yet (a write target) still counts as one
        // affected entry: the user is approving the creation.
        Err(_) => {
            p.affected_count += 1;
            p.push_target(resolved.to_string_lossy().to_string());
        }
    }
}

/// Bounded recursive size of a directory: `(entries, bytes)`.
fn dir_size(path: &str) -> (u64, u64) {
    fn walk(dir: &std::path::Path, entries: &mut u64, bytes: &mut u64, depth: usize) {
        if depth > 8 || *entries >= MAX_SCAN_ENTRIES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            if *entries >= MAX_SCAN_ENTRIES {
                return;
            }
            let p = e.path();
            let Ok(m) = e.metadata() else { continue };
            *entries += 1;
            if m.is_dir() {
                walk(&p, entries, bytes, depth + 1);
            } else {
                *bytes += m.len();
            }
        }
    }
    let mut entries = 0u64;
    let mut bytes = 0u64;
    walk(std::path::Path::new(path), &mut entries, &mut bytes, 0);
    (entries, bytes)
}

/// Path-shaped tokens in a command or source snippet. Quotes are honoured so a
/// path with spaces survives; at most 12 candidates are returned.
fn path_candidates(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let push = |raw: &str, out: &mut Vec<String>| {
        let t = raw.trim().trim_matches(|c| c == ',' || c == ';' || c == ')' || c == '(');
        if t.len() < 2 || out.len() >= MAX_PREVIEW_TARGETS {
            return;
        }
        let looks_like_path = (t.starts_with('/') && t.len() > 1)
            || t.starts_with("./")
            || t.starts_with("../")
            || t.starts_with("~/")
            || (t.len() > 2 && t.as_bytes().get(1) == Some(&b':'))
            || t.contains('/');
        if looks_like_path && !t.contains("://") && !t.starts_with("--") {
            out.push(t.to_string());
        }
    };
    for ch in text.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                    push(&cur, &mut out);
                    cur.clear();
                } else {
                    cur.push(ch);
                }
            }
            None => {
                if ch == '"' || ch == '\'' || ch == '`' {
                    quote = Some(ch);
                    cur.clear();
                } else if ch.is_whitespace() || ch == ';' || ch == '|' || ch == '&' || ch == ',' {
                    push(&cur, &mut out);
                    cur.clear();
                } else {
                    cur.push(ch);
                }
            }
        }
    }
    push(&cur, &mut out);
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(path: &str) -> Value {
        json!({ "path": path })
    }


    /// v3.0.6 (P2): a RELATIVE target is stat'ed against the workspace, not
    /// against the process working directory.
    #[test]
    fn a_relative_target_is_measured_in_the_workspace() {
        let ws = std::env::temp_dir().join(format!("close_confirm_ws_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("seed.txt"), b"0123456789").unwrap();
        let p = preview_for(
            "delete_file",
            &args("seed.txt"),
            &ws.to_string_lossy(),
        );
        assert_eq!(
            p.bytes, 10,
            "the size must come from the workspace file, got {p:?}"
        );
        assert_eq!(p.affected_count, 1);
        // The target is joined with the host separator; compare the spelling
        // with `/` on both sides instead of pinning the separator.
        let got: Vec<String> = p.targets.iter().map(|t| t.replace('\\', "/")).collect();
        assert_eq!(
            got,
            vec![format!("{}/seed.txt", ws.to_string_lossy().replace('\\', "/"))]
        );
        let _ = std::fs::remove_dir_all(&ws);
    }
    #[test]
    fn preview_quantifies_a_real_file() {
        let dir = std::env::temp_dir().join(format!("close_confirm_prev_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"hello").unwrap();
        let p = preview_for("delete_file", &args(&f.to_string_lossy()), ".");
        assert_eq!(p.affected_count, 1);
        assert_eq!(p.bytes, 5);
        assert_eq!(p.targets.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_counts_a_directory_tree() {
        let dir = std::env::temp_dir().join(format!("close_confirm_tree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), b"12345").unwrap();
        let a = json!({ "command": format!("rm -rf {}", dir.to_string_lossy()) });
        let p = preview_for("run_shell", &a, ".");
        assert!(p.targets.iter().any(|t| t == &dir.to_string_lossy().to_string()));
        assert!(p.affected_count >= 1, "tree entries counted: {p:?}");
        assert!(p.bytes >= 5, "bytes counted: {p:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_targets_are_shown_against_the_workspace() {
        let p = preview_for("write_file", &json!({"path":"src/new.rs","content":"hi"}), "/w/proj");
        assert_eq!(p.targets, vec!["/w/proj/src/new.rs".to_string()]);
        assert_eq!(p.bytes, 2);
    }

    #[test]
    fn a_quote_with_spaces_survives_command_parsing() {
        let p = preview_for(
            "run_shell",
            &json!({"command": "rm -rf \"/tmp/a b/c\""}),
            "/w",
        );
        assert!(
            p.targets.iter().any(|t| t == "/tmp/a b/c"),
            "got {:?}",
            p.targets
        );
    }
}
