//! `list_dir` — list directory contents (files + subdirs) with sizes and types.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct ListDirTool;

impl Tool for ListDirTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "list_dir".into(),
            description: "List the entries of a directory, with directories first and file sizes. Use to inspect layout before searching or reading. Not for file contents (read_file) or content search (grep_files). Returns entry names, kinds, and sizes; read-only."
                .into(),
            parameters: crate::tool::object_schema(
                Vec::<&str>::new(),
                serde_json::json!({
                    "dir": { "type": "string", "description": "Directory path (default: current working directory)." }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or("");
        let resolved = crate::sandbox::resolve_tool_dir(dir);
        let path = resolved
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("list_dir: path not found: {}", resolved.display()))?;

        let mut entries: Vec<String> = Vec::new();
        let mut dirs: Vec<String> = Vec::new();
        // v3.0.10: the third case. An entry that is neither a directory nor a
        // regular file — a symlink whose target is gone, a fifo, a socket, a
        // device — used to fall through both branches and disappear: not
        // listed, not counted, not mentioned. The header then answered
        // "1 entry" for a directory holding three, the same silent hole T-P2-38
        // closed for ignored build directories.
        let mut others: Vec<String> = Vec::new();
        let mut timed_out = false;
        // T-P2-38: hard-ignored directories were dropped from the listing AND
        // from the count, so `list_dir` answered "3 entries" for a directory
        // that holds six — a hidden subtree the model had no way to know about.
        let mut hidden_dirs = 0usize;
        let start = std::time::Instant::now();

        if let Ok(rd) = std::fs::read_dir(&path) {
            for e in rd.flatten() {
                if start.elapsed() > std::time::Duration::from_secs(5) {
                    timed_out = true;
                    break;
                }
                let name = e.file_name().to_string_lossy().to_string();
                let p = e.path();
                if p.is_dir() {
                    if crate::tools::file_session::is_ignored_dir(&name) {
                        hidden_dirs += 1;
                        continue;
                    }
                    dirs.push(format!("  {name}/"));
                } else if p.is_file() {
                    let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    entries.push(format!("  {name}  ({})", fmt_size(size)));
                } else {
                    others.push(format!("  {name}  ({})", other_kind(&p)));
                }
            }
        } else {
            return Err(anyhow::anyhow!("list_dir: cannot read directory: {dir}"));
        }

        // Sort directories and files alphabetically (case-insensitive).
        dirs.sort_by_key(|a| a.to_lowercase());
        entries.sort_by_key(|a| a.to_lowercase());
        others.sort_by_key(|a| a.to_lowercase());

        let total = dirs.len() + entries.len() + others.len();
        let mut out = format!("{} in {}:\n", fmt_count(total), path.display());
        for d in &dirs {
            out.push_str(d);
            out.push('\n');
        }
        for f in &entries {
            out.push_str(f);
            out.push('\n');
        }
        for o in &others {
            out.push_str(o);
            out.push('\n');
        }
        if hidden_dirs > 0 {
            out.push_str(&format!(
                "[{hidden_dirs} build/VCS directory/directories hidden (node_modules, target, .git, ...); they are not counted above.]\n"
            ));
        }
        if timed_out {
            out.push_str("[Timeout: scanned >5s, listing may be partial]\n");
        }
        Ok(out)
    }
}

/// What an entry that is neither a file nor a directory actually is, for the
/// listing line. A name on its own would read as a file that failed to size;
/// the kind is the fact the caller needs.
fn other_kind(p: &std::path::Path) -> &'static str {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => "symlink whose target does not exist",
        Ok(m) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt;
                let ft = m.file_type();
                if ft.is_fifo() {
                    return "fifo";
                }
                if ft.is_socket() {
                    return "socket";
                }
                if ft.is_char_device() {
                    return "character device";
                }
                if ft.is_block_device() {
                    return "block device";
                }
            }
            let _ = m;
            "special file (not a regular file or directory)"
        }
        Err(_) => "entry whose type cannot be read",
    }
}

fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn fmt_count(n: usize) -> String {
    match n {
        0 => "empty directory".to_string(),
        1 => "1 entry".to_string(),
        _ => format!("{n} entries"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_files_and_dirs() {
        let dir = std::env::temp_dir()
            .join(format!("close_listdir_{}_{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        std::fs::write(dir.join("b.rs"), "fn main() {}").unwrap();

        let out = ListDirTool.run(serde_json::json!({"dir": dir})).unwrap();
        assert!(out.contains("a.txt"), "must show file: {out}");
        assert!(out.contains("b.rs"), "must show file: {out}");
        assert!(out.contains("sub/"), "must show subdir: {out}");
        // Dirs come before files.
        assert!(out.find("sub/").unwrap() < out.find("a.txt").unwrap(), "dirs before files");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// T-P2-38: a hidden build directory must not silently shrink the count.
    #[test]
    fn hidden_directories_are_reported_not_dropped_from_the_count() {
        let dir = std::env::temp_dir().join(format!("close_listdir_hidden_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let out = ListDirTool.run(serde_json::json!({"dir": dir.to_string_lossy()})).unwrap();
        assert!(out.contains("2 entries"), "src/ and a.txt are the visible entries: {out}");
        assert!(!out.contains("node_modules/"), "{out}");
        assert!(out.contains("1 build/VCS directory/directories hidden"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v3.0.10: the walk classified an entry as a directory or as a file and
    /// had no third case, so anything else — a symlink whose target is gone, a
    /// fifo, a socket — fell through BOTH branches and vanished: not listed, not
    /// counted, not mentioned. The header then said "1 entry" for a directory
    /// holding two, which is the same silent hole T-P2-38 closed for ignored
    /// build directories. Every entry is now listed and counted.
    #[test]
    fn an_entry_that_is_neither_a_file_nor_a_directory_is_listed_not_dropped() {
        let dir = std::env::temp_dir()
            .join(format!("close_listdir_other_{}_{}", std::process::id(), uuid::Uuid::new_v4()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "hello").unwrap();
        // A dangling symlink: neither `is_dir()` nor `is_file()`.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("gone-target"), dir.join("dangling")).unwrap();
            let status = std::process::Command::new("mkfifo")
                .arg(dir.join("a.fifo"))
                .status();
            assert!(matches!(status, Ok(s) if s.success()), "mkfifo must work on this platform");
        }

        let out = ListDirTool.run(serde_json::json!({ "dir": dir.to_string_lossy() })).unwrap();
        assert!(out.contains("a.txt"), "{out}");
        assert!(
            out.contains("dangling"),
            "a broken symlink must be listed, not dropped: {out}"
        );
        assert!(
            out.contains("a.fifo"),
            "a fifo must be listed, not dropped: {out}"
        );
        assert!(
            out.contains("3 entries"),
            "the count must cover every entry the directory holds: {out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_missing_dir() {
        let r = ListDirTool.run(serde_json::json!({"dir": "/nonexistent_path_xyz"}));
        assert!(r.is_err());
    }
}
