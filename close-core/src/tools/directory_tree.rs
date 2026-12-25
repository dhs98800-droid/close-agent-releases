//! `directory_tree` — generate a tree view of a directory structure.
//!
//! Given a root directory, recursively builds a compact tree showing
//! subdirectories and files with sizes. Used by the model to quickly
//! understand project layout and locate files.

use std::path::PathBuf;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct DirectoryTreeTool;

impl Tool for DirectoryTreeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "directory_tree".into(),
            description: "Generate a tree view of a directory structure. Shows subdirectories \
                and files with sizes in a compact format. Useful for understanding project \
                layout and locating files at a glance."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path"],
                serde_json::json!({
                    "path": { "type": "string", "description": "Root directory path (default: current working directory)" },
                    "max_depth": { "type": "integer", "description": "Maximum recursion depth (default: 4)" },
                    "max_files": { "type": "integer", "description": "Max files per directory before truncation (default: 50)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let root = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
        let max_depth = args.get("max_depth").and_then(|v| v.as_u64()).unwrap_or(4) as usize;
        let max_files = args.get("max_files").and_then(|v| v.as_u64()).unwrap_or(50) as usize;

        let root_path = crate::sandbox::resolve_tool_dir(root).canonicalize()
            .map_err(|e| anyhow::anyhow!("directory_tree: cannot resolve '{root}': {e}"))?;

        if !root_path.is_dir() {
            return Err(anyhow::anyhow!("directory_tree: not a directory: {root}"));
        }

        let mut lines: Vec<String> = Vec::new();
        let root_name = root_path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| root.to_string());
        lines.push(format!("{root_name}/"));

        let mut timed_out = false;
        let mut ignored = 0usize;
        let start = std::time::Instant::now();
        let timeout = std::time::Duration::from_secs(5);

        build_tree(&root_path, &mut lines, "", 0, max_depth, max_files, &start, &timeout, &mut timed_out, &mut ignored);

        if timed_out {
            lines.push("[Timeout: tree generation >5s, results may be partial]".into());
        }
        // P2-87: ignored directories were skipped with no trace, so the tree
        // looked complete while whole subtrees (node_modules, target, .git)
        // were missing. Say how many were omitted.
        if ignored > 0 {
            lines.push(format!(
                "[ignored: {ignored} director(y/ies) not shown (node_modules/.git/target/...) — the tree is NOT complete]"
            ));
        }

        Ok(lines.join("\n"))
    }
}

fn build_tree(
    dir: &PathBuf,
    lines: &mut Vec<String>,
    prefix: &str,
    depth: usize,
    max_depth: usize,
    max_files: usize,
    start: &std::time::Instant,
    timeout: &std::time::Duration,
    timed_out: &mut bool,
    ignored: &mut usize,
) {
    if depth >= max_depth || start.elapsed() > *timeout {
        if depth >= max_depth {
            lines.push(format!("{prefix}... (max depth {max_depth})"));
        } else {
            *timed_out = true;
        }
        return;
    }

    let mut entries: Vec<(String, bool, u64)> = Vec::new(); // (name, is_dir, size)

    // T-P2-39: an unreadable subtree (permission denied, a vanished directory)
    // used to render as an EMPTY directory — the model saw a plausible tree that
    // was missing an entire branch, with no sign it had been skipped.
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            lines.push(format!("{prefix}... (not readable: {})", e.kind()));
            return;
        }
    };
    {
        for e in rd.flatten() {
            if start.elapsed() > *timeout {
                *timed_out = true;
                return;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            if p.is_dir() {
                if super::file_session::is_ignored_dir(&name) {
                    *ignored += 1;
                    continue;
                }
                entries.push((name, true, 0));
            } else if p.is_file() {
                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                entries.push((name, false, size));
            }
        }
    }

    // Sort: dirs first, then alphabetically
    entries.sort_by(|a, b| {
        b.1.cmp(&a.1) // dirs first
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });

    let total = entries.len();
    let truncated = total > max_files;

    for (i, (name, is_dir, size)) in entries.iter().take(max_files).enumerate() {
        let is_last = i == total.min(max_files) - 1 && !truncated;
        let connector = if is_last { "└── " } else { "├── " };
        let child_prefix = if is_last { "    " } else { "│   " };

        if *is_dir {
            lines.push(format!("{prefix}{connector}{name}/"));
            let sub = dir.join(name);
            build_tree(&sub, lines, &format!("{prefix}{child_prefix}"), depth + 1, max_depth, max_files, start, timeout, timed_out, ignored);
        } else {
            lines.push(format!("{prefix}{connector}{name}  ({})", fmt_size(*size)));
        }

        if *timed_out { return; }
    }

    if truncated {
        lines.push(format!("{prefix}└── ... ({total} total, showing {max_files})"));
    }
}

fn fmt_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1}GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tree() {
        let dir = std::env::temp_dir()
            .join(format!("close_dirtree_{}_{}", std::process::id(), uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]").unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn foo() {}").unwrap();

        let out = DirectoryTreeTool.run(serde_json::json!({"path": dir, "max_depth": 3})).unwrap();
        assert!(out.contains("Cargo.toml"), "must show file: {out}");
        assert!(out.contains("src/"), "must show dir: {out}");
        assert!(out.contains("main.rs"), "must show nested file: {out}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn rejects_missing_dir() {
        let r = DirectoryTreeTool.run(serde_json::json!({"path": "/nonexistent_path_xyz"}));
        assert!(r.is_err());
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-87: ignored directories vanished from the tree with no count/notice.
    #[test]
    fn p2_87_ignored_directories_are_reported_not_silently_skipped() {
        let dir = std::env::temp_dir().join(format!("close_p2c_tree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("node_modules/pkg/a.js"), "x").unwrap();
        std::fs::write(dir.join("src/b.rs"), "fn b() {}").unwrap();
        let out = DirectoryTreeTool
            .run(serde_json::json!({"path": dir.to_string_lossy(), "max_depth": 4}))
            .unwrap();
        assert!(out.contains("ignored"), "the omission must be stated: {out}");
        assert!(out.contains("1 director"), "{out}");
        assert!(!out.contains("a.js"), "{out}");
        assert!(out.contains("b.rs"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
