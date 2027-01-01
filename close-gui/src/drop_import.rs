//! v4.2.2: unified drag-and-drop import for native paths.
//!
//! The desktop shell receives dropped files and folders as OS paths from
//! Tauri's native drag-and-drop event (the only path that works the same on
//! Windows WebView2, macOS WKWebView and Linux WebKitGTK). This module turns
//! those paths into attachments under the attachments directory so the send
//! path is identical to the file picker and browser upload:
//!
//!   * files and folders (recursive, bounded, symlink-folder safe),
//!   * any Unicode / spaces / Windows drive or UNC paths (std::path),
//!   * per-file size and empty-file checks matching /api/upload,
//!   * partial success: good files attach, bad paths come back as errors.
//!
//! No platform-specific dependency: only std::fs / std::path, so the source
//! tree stays neutral and every platform shares the same code path.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::server::files::{sanitize_filename, sanitize_session_id};

/// One request may attach at most this many files (directories are expanded).
pub const MAX_DROPPED_FILES: usize = 200;
/// Guard against a pathological directory symlink cycle.
const MAX_DROPPED_DEPTH: usize = 16;
/// Bound the error list shown to the user.
const MAX_ERRORS: usize = 20;
/// Same per-file ceiling as the HTTP upload route.
const MAX_DROPPED_FILE_BYTES: u64 = crate::server::MAX_UPLOAD_FILE_BYTES;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportedAttachment {
    /// Stored attachment path (already inside the attachments directory).
    pub path: String,
    /// Original display name shown on the chip.
    pub name: String,
    pub mime: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DropImportResult {
    pub files: Vec<ImportedAttachment>,
    pub errors: Vec<String>,
}

struct Candidate {
    path: PathBuf,
    name: String,
}

/// Normalize one path string from a drop event: strip a matching pair of
/// surrounding quotes (some shells quote dropped paths) and reject empty/NUL.
pub fn normalize_dropped_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let mut s = raw;
    if s.len() >= 2 {
        let b = s.as_bytes();
        let quoted = (b[0] == b'"' && b[b.len() - 1] == b'"')
            || (b[0] == b'\'' && b[b.len() - 1] == b'\'');
        if quoted {
            s = &s[1..s.len() - 1];
        }
    }
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// True for Windows absolute paths: drive letter (`C:\...`, `C:/...`),
/// UNC (`\\server\share`), and extended-length (`\\?\C:\...`).
pub fn is_windows_absolute_path(path: &str) -> bool {
    if path.starts_with("\\\\") || path.starts_with("//") {
        return true;
    }
    let b = path.as_bytes();
    b.len() >= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && (b[2] == b'\\' || b[2] == b'/')
}

/// Basename across both separators, so error messages and names read the same
/// for `C:\Users\a\b.txt` on every OS.
pub fn display_name_cross_platform(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path.to_string();
    }
    match trimmed.rsplit(['/', '\\']).next() {
        Some(last) if !last.is_empty() => last.to_string(),
        _ => trimmed.to_string(),
    }
}

fn push_error(errors: &mut Vec<String>, msg: String) {
    if errors.len() < MAX_ERRORS {
        errors.push(msg);
    } else if errors.len() == MAX_ERRORS {
        errors.push("too many dropped-file errors; only the first ones are shown".to_string());
    }
}

fn add_candidate(
    path: &Path,
    out: &mut Vec<Candidate>,
    truncated: &mut bool,
    errors: &mut Vec<String>,
) {
    if *truncated {
        return;
    }
    if out.len() >= MAX_DROPPED_FILES {
        *truncated = true;
        push_error(
            errors,
            format!(
                "at most {MAX_DROPPED_FILES} files can be attached at once; extra files were ignored"
            ),
        );
        return;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| display_name_cross_platform(&path.to_string_lossy()));
    out.push(Candidate {
        path: path.to_path_buf(),
        name,
    });
}

fn walk_dir(
    dir: &Path,
    depth: usize,
    out: &mut Vec<Candidate>,
    errors: &mut Vec<String>,
    truncated: &mut bool,
) {
    if *truncated {
        return;
    }
    if depth > MAX_DROPPED_DEPTH {
        push_error(
            errors,
            format!(
                "folder nesting is too deep: {}",
                display_name_cross_platform(&dir.to_string_lossy())
            ),
        );
        return;
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            push_error(
                errors,
                format!(
                    "cannot read folder {}: {e}",
                    display_name_cross_platform(&dir.to_string_lossy())
                ),
            );
            return;
        }
    };
    let mut entries: Vec<PathBuf> = Vec::new();
    for entry in rd {
        match entry {
            Ok(en) => entries.push(en.path()),
            Err(e) => push_error(errors, format!("cannot read a folder entry: {e}")),
        }
    }
    entries.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    for path in entries {
        if *truncated {
            return;
        }
        let ft = match std::fs::symlink_metadata(&path) {
            Ok(m) => m.file_type(),
            Err(e) => {
                push_error(
                    errors,
                    format!(
                        "cannot read {}: {e}",
                        display_name_cross_platform(&path.to_string_lossy())
                    ),
                );
                continue;
            }
        };
        if ft.is_dir() {
            walk_dir(&path, depth + 1, out, errors, truncated);
        } else if ft.is_file() {
            add_candidate(&path, out, truncated, errors);
        } else if ft.is_symlink() {
            // Follow a symlink only when it points at a regular file. A folder
            // symlink could point back up the tree and loop forever.
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.is_file() {
                    add_candidate(&path, out, truncated, errors);
                }
            }
        }
    }
}

fn collect_files(inputs: &[String]) -> (Vec<Candidate>, Vec<String>) {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut truncated = false;
    for raw in inputs {
        if truncated {
            break;
        }
        let Some(norm) = normalize_dropped_path(raw) else {
            push_error(&mut errors, "empty or invalid path skipped".to_string());
            continue;
        };
        if !seen.insert(norm.clone()) {
            continue;
        }
        let p = PathBuf::from(&norm);
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(m) => m,
            Err(e) => {
                push_error(
                    &mut errors,
                    format!(
                        "cannot read {}: {e}",
                        display_name_cross_platform(&norm)
                    ),
                );
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_dir() {
            walk_dir(&p, 0, &mut out, &mut errors, &mut truncated);
        } else if ft.is_file() {
            add_candidate(&p, &mut out, &mut truncated, &mut errors);
        } else if ft.is_symlink() {
            match std::fs::metadata(&p) {
                Ok(m) if m.is_file() => add_candidate(&p, &mut out, &mut truncated, &mut errors),
                Ok(m) if m.is_dir() => push_error(
                    &mut errors,
                    format!(
                        "skipped folder link {}",
                        display_name_cross_platform(&norm)
                    ),
                ),
                _ => push_error(
                    &mut errors,
                    format!(
                        "not a regular file or folder: {}",
                        display_name_cross_platform(&norm)
                    ),
                ),
            }
        } else {
            push_error(
                &mut errors,
                format!(
                    "not a regular file or folder: {}",
                    display_name_cross_platform(&norm)
                ),
            );
        }
    }
    (out, errors)
}

/// Import dropped filesystem paths into the attachments directory.
///
/// Errors are collected per path so one bad item never discards the rest.
pub fn import_dropped_paths(paths: &[String], session_id: Option<&str>) -> DropImportResult {
    let mut result = DropImportResult::default();
    if paths.is_empty() {
        result.errors.push("no dropped paths".to_string());
        return result;
    }
    let (candidates, errors) = collect_files(paths);
    for e in errors {
        push_error(&mut result.errors, e);
    }
    let session = sanitize_session_id(session_id.unwrap_or("default"));
    let dir = close_core::journal::attachments_dir().join(&session);
    for cand in candidates {
        let meta = match std::fs::metadata(&cand.path) {
            Ok(m) => m,
            Err(e) => {
                push_error(&mut result.errors, format!("cannot read {}: {e}", cand.name));
                continue;
            }
        };
        let size = meta.len();
        if size == 0 {
            push_error(
                &mut result.errors,
                format!(
                    "empty file: {} has 0 bytes; upload a non-empty file",
                    cand.name
                ),
            );
            continue;
        }
        if size > MAX_DROPPED_FILE_BYTES {
            push_error(
                &mut result.errors,
                format!(
                    "{} exceeds the {} MB limit",
                    cand.name,
                    MAX_DROPPED_FILE_BYTES / (1024 * 1024)
                ),
            );
            continue;
        }
        let mut head = [0u8; 512];
        let n = match std::fs::File::open(&cand.path)
            .and_then(|mut f| f.read(&mut head))
        {
            Ok(n) => n,
            Err(e) => {
                push_error(&mut result.errors, format!("cannot read {}: {e}", cand.name));
                continue;
            }
        };
        let mime = close_core::document::mime_for(&cand.name, &head[..n])
            .unwrap_or_else(|| "application/octet-stream".to_string());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            push_error(
                &mut result.errors,
                format!("cannot prepare the attachments folder: {e}"),
            );
            break;
        }
        let unique = format!("{}_{}", uuid::Uuid::new_v4(), sanitize_filename(&cand.name));
        let dest = dir.join(&unique);
        match std::fs::copy(&cand.path, &dest) {
            Ok(_) => result.files.push(ImportedAttachment {
                path: dest.to_string_lossy().into_owned(),
                name: cand.name,
                mime,
                size,
            }),
            Err(e) => push_error(
                &mut result.errors,
                format!("cannot attach {}: {e}", cand.name),
            ),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_and_unix_paths_share_one_name_rule() {
        assert_eq!(
            display_name_cross_platform("C:\\Users\\\u{6f0d}\u{9ece}\\\u{62a5}\u{544a} 2026.txt"),
            "\u{62a5}\u{544a} 2026.txt"
        );
        assert_eq!(display_name_cross_platform(r"C:\Users\a\b\"), "b");
        assert_eq!(
            display_name_cross_platform("/tmp/a/\u{6587}\u{4ef6}.md"),
            "\u{6587}\u{4ef6}.md"
        );
        assert_eq!(display_name_cross_platform(r"\\server\share\x.png"), "x.png");
        assert!(is_windows_absolute_path(r"C:\Users\a.txt"));
        assert!(is_windows_absolute_path("D:/work/a.txt"));
        assert!(is_windows_absolute_path(r"\\server\share\a.txt"));
        assert!(is_windows_absolute_path(r"\\?\C:\a.txt"));
        assert!(!is_windows_absolute_path("/tmp/a.txt"));
        assert!(!is_windows_absolute_path("relative.txt"));
    }

    #[test]
    fn quoted_paths_are_unwrapped_and_empty_rejected() {
        assert_eq!(
            normalize_dropped_path(r#""C:\a b\c.txt""#),
            Some(r"C:\a b\c.txt".to_string())
        );
        assert_eq!(normalize_dropped_path(""), None);
        assert_eq!(normalize_dropped_path("\"\""), None);
        assert_eq!(normalize_dropped_path("a\0b"), None);
    }
}
