//! v4.1.0 layout guard: the close-core mega-files stay split and the source
//! tree stays under the 10,000-line per-file red line.

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn line_count(path: &Path) -> usize {
    let bytes =
        std::fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    if bytes.is_empty() || bytes.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    }
}

#[test]
fn split_module_directories_keep_their_facade_and_children() {
    let core = root().join("close-core/src");
    for rel in [
        "agent",
        "openai_provider",
        "config",
        "compaction_engine",
        "journal",
        "document_kit",
        "sandbox",
        "update",
        "safety",
        "thinking",
        "plan_ledger",
        "profile",
        "exec_policy",
        "office",
        "intercept",
        "tools/spawn_agent",
    ] {
        let dir = core.join(rel);
        assert!(
            dir.is_dir(),
            "{rel} should be a module directory, not a single file"
        );
        let mod_rs = dir.join("mod.rs");
        assert!(
            mod_rs.is_file(),
            "{rel}/mod.rs must hold the re-export facade"
        );
        let mod_text = std::fs::read_to_string(&mod_rs).expect("read mod.rs");
        assert!(
            mod_text.contains("mod ") && mod_text.contains("use "),
            "{rel}/mod.rs must declare child modules and re-export their API"
        );
        assert!(
            !mod_text.contains("include!("),
            "{rel}/mod.rs must not splice sources with include!"
        );
        let children = std::fs::read_dir(&dir)
            .expect("read module dir")
            .flatten()
            .filter(|e| {
                let p = e.path();
                p.is_file()
                    && p.extension().and_then(|s| s.to_str()) == Some("rs")
                    && p.file_name().and_then(|s| s.to_str()) != Some("mod.rs")
            })
            .count();
        assert!(
            children >= 2,
            "{rel} should have at least two child modules, found {children}"
        );
    }
    let split_files = [
        "agent.rs",
        "openai_provider.rs",
        "config.rs",
        "compaction_engine.rs",
        "journal.rs",
        "document_kit.rs",
        "sandbox.rs",
        "update.rs",
        "safety.rs",
        "thinking.rs",
        "plan_ledger.rs",
        "profile.rs",
        "exec_policy.rs",
        "office.rs",
        "intercept.rs",
        "tools/spawn_agent.rs",
    ];
    for f in split_files {
        assert!(
            !core.join(f).exists(),
            "{f} must stay split (old single file came back)"
        );
    }
}

fn walk_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if p.is_dir() {
            if matches!(
                name,
                "target"
                    | "node_modules"
                    | "dist"
                    | "release"
                    | ".git"
                    | ".worktrees"
                    | "archive"
                    | "evidence"
                    // Staged runtime payloads (gitignored): third-party Python and
                    // compiled binaries, not authored source. Only tracked
                    // resources/README files belong to the source tree.
                    | "python"
                    | "cli"
            ) {
                continue;
            }
            walk_sources(&p, out);
        } else if p.is_file() {
            if name.contains(".min.") || name.ends_with(".lock") || name == "package-lock.json" {
                continue;
            }
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
            if matches!(
                ext,
                "rs" | "js" | "ts" | "tsx" | "py" | "css" | "html" | "md"
            ) {
                out.push(p);
            }
        }
    }
}

#[test]
fn no_authored_source_file_exceeds_the_ten_thousand_line_red_line() {
    let mut files = Vec::new();
    walk_sources(&root(), &mut files);
    let mut over: Vec<(usize, String)> = Vec::new();
    let mut biggest = (0usize, String::new());
    for f in &files {
        let n = line_count(f);
        let rel = f.strip_prefix(root()).unwrap_or(f).display().to_string();
        if n > biggest.0 {
            biggest = (n, rel.clone());
        }
        if n > 10_000 {
            over.push((n, rel));
        }
    }
    assert!(!files.is_empty(), "source walk found nothing");
    assert!(
        over.is_empty(),
        "these authored files exceed 10,000 lines: {over:?} (largest: {} {} lines)",
        biggest.1,
        biggest.0
    );
}
