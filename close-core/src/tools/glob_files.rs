//! `glob_files` — P20 task 1: wildcard file search (e.g. `**/*.rs`).

use std::path::PathBuf;
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct GlobFilesTool;

impl Tool for GlobFilesTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob_files".into(),
            description: "Find files by glob pattern (e.g. '**/*.rs', 'src/*.js'). Returns matching \
                file paths. Prefer this for multi-file lookups."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["pattern"],
                serde_json::json!({
                    "pattern": { "type": "string", "description": "Glob pattern, e.g. **/*.rs" },
                    "dir": { "type": "string", "description": "Optional root DIRECTORY (default cwd; never a file path)" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
        if pattern.is_empty() {
            return Err(anyhow::anyhow!("glob_files: missing 'pattern'"));
        }
        let dir = args.get("dir").and_then(|v| v.as_str()).unwrap_or(".");
        let root = crate::sandbox::resolve_tool_dir(dir);
        let base = root.canonicalize().unwrap_or(root);
        // P2-81: a `dir` naming a file made read_dir fail inside the walker,
        // which then answered "matched 0 file(s)" as if the tree were empty.
        if !base.is_dir() {
            return Err(anyhow::anyhow!(
                "glob_files: `dir` {:?} is not a directory (resolved to {})",
                dir,
                base.display()
            ));
        }

        // T-P1-20: a pattern that started with "./" or was ABSOLUTE matched no
        // directory component and returned "matched 0 file(s)" — a silent wrong
        // answer, indistinguishable from "the files are not there". The pattern
        // is normalised against the root we are about to walk; one that points
        // outside it is refused instead of quietly finding nothing.
        let pattern = normalize_pattern(pattern, &base)?;

        // P22 task 2: 5s hard timeout + ignored-dir blacklist.
        let start = std::time::Instant::now();
        let mut timed_out = false;
        let mut depth_cut = false;
        let mut results = walk_glob(&base, &pattern, 0, start, &mut timed_out, &mut depth_cut);
        // T-P2-33: `dir/**` collected the level AND recursed, so the same file
        // was pushed once per path that reached it — one file reported 528 times.
        // One entry per real path.
        results.sort();
        results.dedup();
        results.sort_by(|a, b| a.to_string_lossy().cmp(&b.to_string_lossy()));

        let mut out = format!("matched {} file(s) for `{}`:\n", results.len(), pattern);
        for (i, p) in results.iter().take(500).enumerate() {
            out.push_str(&format!("{}. {}\n", i + 1, p.display()));
        }
        if results.len() > 500 {
            out.push_str(&format!("... and {} more (truncated)\n", results.len() - 500));
        }
        let _ = &mut results;
        if timed_out {
            out.push_str("[Timeout: scan timed out (5s); returned partial results. Narrow the search scope or use grep for exact search.]\n");
        }
        // T-P2-34: a depth cut used to be indistinguishable from "nothing below",
        // so a deep tree answered "matched 3 file(s)" with confidence.
        if depth_cut {
            out.push_str(&format!(
                "[depth limit {MAX_WALK_DEPTH} reached: subtrees deeper than {MAX_WALK_DEPTH} levels were NOT searched.]\n"
            ));
        }
        Ok(out)
    }
}

/// Turn a caller-supplied glob into one that is RELATIVE to `root`.
///
/// Accepted and normalised: `./src/*.rs`, `src\\*.rs`, `<root>/src/*.rs`,
/// `**/*.rs`. Refused: a pattern that resolves outside `root` (walking `root`
/// could never match it, and answering "0 files" would hide the mistake).
fn normalize_pattern(raw: &str, root: &std::path::Path) -> anyhow::Result<String> {
    let unified = raw.trim().replace('\\', "/");
    if unified.is_empty() {
        return Err(anyhow::anyhow!("glob_files: missing 'pattern'"));
    }
    let mut out = unified.clone();
    // Drop any number of leading "./" segments: they name the same directory.
    while let Some(rest) = out.strip_prefix("./") {
        out = rest.to_string();
    }
    if out.starts_with('/') || (out.len() > 1 && out.as_bytes()[1] == b':') {
        let abs = std::path::Path::new(&out);
        let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        // Canonicalise the DIRECTORY prefix (the glob tail does not exist yet),
        // so `<root>/src/*.rs` becomes `src/*.rs`.
        let mut probe = abs.to_path_buf();
        let mut tail: Vec<String> = Vec::new();
        while !probe.exists() {
            match probe.file_name() {
                Some(name) => {
                    tail.push(name.to_string_lossy().to_string());
                    probe = match probe.parent() {
                        Some(p) => p.to_path_buf(),
                        None => break,
                    };
                }
                None => break,
            }
        }
        let real_probe = probe.canonicalize().unwrap_or(probe);
        match real_probe.strip_prefix(&real_root) {
            Ok(rel) => {
                let mut parts: Vec<String> = Vec::new();
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                if !rel_str.is_empty() {
                    parts.push(rel_str);
                }
                for seg in tail.iter().rev() {
                    parts.push(seg.clone());
                }
                out = parts.join("/");
            }
            Err(_) => {
                return Err(anyhow::anyhow!(
                    "glob_files: pattern {raw:?} points outside the search root {}. Pass a pattern relative to it (e.g. `**/*.rs`) or set `dir` to the directory the pattern starts in.",
                    root.display()
                ));
            }
        }
    }
    // v3.0.8: a relative pattern that CLIMBS (../*.rs, sub/../*.rs) used to
    // pass straight through. The walker matches names as read_dir yields them
    // and read_dir never yields "..", so such a pattern answered "matched 0
    // file(s)" with no hint — the same silent wrong answer T-P1-20 removed for
    // "./" and absolute patterns. An absolute pattern with ".." was already
    // collapsed above; what is left here is relative to the root and cannot be
    // resolved by this walker, so refuse it instead of answering zero.
    if out.split('/').any(|seg| seg == "..") {
        return Err(anyhow::anyhow!(
            "glob_files: pattern {raw:?} contains a '..' segment and would search outside the search root {}. Pass a pattern relative to it (e.g. `**/*.rs`) or set `dir` to the directory the pattern starts in.",
            root.display()
        ));
    }
    if out.is_empty() {
        out = "*".to_string();
    }
    Ok(out)
}

/// Recursively walk `base`, matching `pattern` (which may contain `**`), with a
/// 5s cooperative timeout and hard ignore list.
fn walk_glob(
    base: &PathBuf,
    pattern: &str,
    depth: usize,
    start: std::time::Instant,
    timed_out: &mut bool,
    depth_cut: &mut bool,
) -> Vec<PathBuf> {
    // T-P2-34: hitting the depth ceiling used to look exactly like "the tree
    // ends here". The caller counts it now and says so.
    if depth > MAX_WALK_DEPTH {
        *depth_cut = true;
        return Vec::new();
    }
    if *timed_out {
        return Vec::new();
    }
    if start.elapsed() > std::time::Duration::from_secs(5) {
        *timed_out = true;
        return Vec::new();
    }
    // Split pattern into head (up to first '/') and rest.
    let (head, rest) = match pattern.split_once('/') {
        Some((h, r)) => (h, Some(r)),
        None => (pattern, None),
    };
    let mut out = Vec::new();
    if head == "**" {
        // Match current level (rest) AND recurse into subdirs.
        if let Some(r) = rest {
            out.extend(walk_glob(base, r, depth + 1, start, timed_out, depth_cut));
        } else {
            out.extend(collect_all(base, depth, start, timed_out, depth_cut));
        }
        if let Ok(rd) = std::fs::read_dir(base) {
            for e in rd.flatten() {
                let p = e.path();
                if is_real_dir(&e) && !is_ignored(&p) {
                    out.extend(walk_glob(&p, pattern, depth + 1, start, timed_out, depth_cut));
                }
            }
        }
    } else if let Some(r) = rest {
        // head is a concrete dir name (or '*'), descend into matching dirs.
        if let Ok(rd) = std::fs::read_dir(base) {
            for e in rd.flatten() {
                let p = e.path();
                if is_real_dir(&e) && !is_ignored(&p) && (head == "*" || p.file_name().map(|n| n.to_string_lossy() == head).unwrap_or(false)) {
                    out.extend(walk_glob(&p, r, depth + 1, start, timed_out, depth_cut));
                }
            }
        }
    } else {
        // Terminal: match file names in this dir.
        if let Ok(rd) = std::fs::read_dir(base) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_file() && matches_name(p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), head) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// How deep the walk may go (T-P2-34). A symlinked loop or a mistyped root
/// would otherwise recurse until the clock runs out.
const MAX_WALK_DEPTH: usize = 32;

/// Whether this entry is a REAL directory.
///
/// T-P2-34: `Path::is_dir()` follows symlinks, so a link back to an ancestor
/// made the walk recurse into the same tree again — one file was reported 528
/// times. `DirEntry::file_type()` does not follow, so a symlinked directory is
/// skipped (a glob is a name search, not a graph traversal).
fn is_real_dir(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
}

fn is_ignored(p: &std::path::Path) -> bool {
    p.file_name()
        .map(|n| super::file_session::is_ignored_dir(&n.to_string_lossy()))
        .unwrap_or(false)
}

fn collect_all(
    base: &PathBuf,
    depth: usize,
    start: std::time::Instant,
    timed_out: &mut bool,
    depth_cut: &mut bool,
) -> Vec<PathBuf> {
    if depth > MAX_WALK_DEPTH {
        *depth_cut = true;
        return Vec::new();
    }
    if *timed_out || start.elapsed() > std::time::Duration::from_secs(5) {
        if start.elapsed() > std::time::Duration::from_secs(5) {
            *timed_out = true;
        }
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(base) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_file() {
                out.push(p);
            } else if is_real_dir(&e) && !is_ignored(&p) {
                out.extend(collect_all(&p, depth + 1, start, timed_out, depth_cut));
            }
        }
    }
    out
}

/// Match a single file name against a `*`/`?` glob segment (no `/`).
fn matches_name(name: String, pat: &str) -> bool {
    if pat == "*" {
        return true;
    }
    if !pat.contains('*') && !pat.contains('?') {
        return name == pat;
    }
    // Translate to a simple wildcard match.
    let mut it = pat.chars().peekable();
    let mut ni = name.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '*' => {
                // Collapse consecutive '*'.
                while it.peek() == Some(&'*') {
                    it.next();
                }
                if it.peek().is_none() {
                    return true;
                }
                // Greedy: try to match the rest after each position.
                let rest: String = it.clone().collect();
                for _ in 0..=name.chars().count() {
                    let tail: String = ni.clone().collect();
                    if matches_name(tail, &rest) {
                        return true;
                    }
                    if ni.next().is_none() {
                        break;
                    }
                }
                return false;
            }
            '?' => {
                if ni.next().is_none() {
                    return false;
                }
            }
            c => {
                if ni.next() != Some(c) {
                    return false;
                }
            }
        }
    }
    ni.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_name_basic() {
        assert!(matches_name("main.rs".into(), "*.rs"));
        assert!(matches_name("main.rs".into(), "main.rs"));
        assert!(!matches_name("main.py".into(), "*.rs"));
        assert!(matches_name("a".into(), "?"));
    }

    /// T-P2-33 / T-P2-34: `dir/**` collected the level AND recursed (so one
    /// file was reported once per path that reached it), and a symlinked
    /// directory made the walk revisit the same tree — one file was reported 528
    /// times. One entry per real path now, and links are not followed.
    #[test]
    fn the_walk_reports_each_file_once_and_does_not_follow_links() {
        let dir = std::env::temp_dir().join(format!("close_glob_dup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/x.rs"), "fn x() {}\n").unwrap();
        std::fs::write(dir.join("a/b/y.rs"), "fn y() {}\n").unwrap();
        let out = GlobFilesTool
            .run(serde_json::json!({ "pattern": "**/*.rs", "dir": dir.to_string_lossy() }))
            .unwrap();
        assert!(out.contains("matched 2 file(s)"), "each file exactly once: {out}");
        // A link back to the parent would make an ordinary walk revisit the tree.
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(&dir, dir.join("a/loop"));
            let out = GlobFilesTool
                .run(serde_json::json!({ "pattern": "**/*.rs", "dir": dir.to_string_lossy() }))
                .unwrap();
            assert!(out.contains("matched 2 file(s)"), "the loop must not multiply hits: {out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P2-34: the depth ceiling is reported, not silent.
    #[test]
    fn a_depth_cut_is_announced() {
        let dir = std::env::temp_dir().join(format!("close_glob_depth_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut deep = dir.clone();
        for i in 0..40 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep.rs"), "fn deep() {}\n").unwrap();
        let out = GlobFilesTool
            .run(serde_json::json!({ "pattern": "**/*.rs", "dir": dir.to_string_lossy() }))
            .unwrap();
        assert!(out.contains("depth limit"), "the cut must be named: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// T-P1-20: a pattern that started with "./" or was absolute matched
    /// nothing and answered "matched 0 file(s)" — a silent wrong answer.
    #[test]
    fn a_dot_slash_or_absolute_pattern_is_normalised_to_a_relative_one() {
        let dir = std::env::temp_dir().join(format!("close_glob_pat_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn a() {}\n").unwrap();
        let root = dir.canonicalize().unwrap();
        assert_eq!(normalize_pattern("./src/*.rs", &root).unwrap(), "src/*.rs");
        assert_eq!(normalize_pattern("././src/*.rs", &root).unwrap(), "src/*.rs");
        let abs = format!("{}/src/*.rs", root.display());
        assert_eq!(normalize_pattern(&abs, &root).unwrap(), "src/*.rs");
        let out = GlobFilesTool
            .run(serde_json::json!({ "pattern": "./src/*.rs", "dir": root.to_string_lossy() }))
            .unwrap();
        assert!(out.contains("a.rs"), "the ./ pattern must find the file: {out}");
        // A pattern outside the root is refused, not silently empty.
        let outside = normalize_pattern("/definitely/not/here/*.rs", &root).unwrap_err().to_string();
        assert!(outside.contains("points outside the search root"), "{outside}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v3.0.8: a pattern that climbs out of the search root (`../*.rs`) was
    /// passed through unchanged; the walker matches names from read_dir, which
    /// never yields "..", so it answered "matched 0 file(s) for ../*.rs" — the
    /// silent wrong answer T-P1-20 removed for "./" and absolute patterns.
    #[test]
    fn a_parent_directory_pattern_is_refused_not_answered_with_zero() {
        let dir = std::env::temp_dir().join(format!("close_glob_dotdot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("top.rs"), "fn top() {}\n").unwrap();
        let root = dir.join("sub").canonicalize().unwrap();
        let err = normalize_pattern("../*.rs", &root)
            .expect_err("a pattern that leaves the root must be refused")
            .to_string();
        assert!(err.contains("..") || err.contains("outside"), "{err}");
        assert!(
            normalize_pattern("sub/../*.rs", &dir.canonicalize().unwrap()).is_err(),
            "an inner .. cannot be resolved by this walker either"
        );
        let err = GlobFilesTool
            .run(serde_json::json!({ "pattern": "../*.rs", "dir": root.to_string_lossy() }))
            .expect_err("the tool must refuse it, not report zero files");
        assert!(!err.to_string().contains("matched 0"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-81: dir pointing at a regular file silently answered "matched 0".
    #[test]
    fn p2_81_dir_pointing_at_a_file_is_an_error_not_zero_matches() {
        let dir = std::env::temp_dir().join(format!("close_p2c_glob_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("not_a_dir.txt");
        std::fs::write(&file, "x").unwrap();
        let err = GlobFilesTool
            .run(serde_json::json!({"pattern": "*", "dir": file.to_string_lossy()}))
            .expect_err("a file is not a search directory")
            .to_string();
        assert!(err.contains("not a directory"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
