//! v1.1 (P0-2, slice B1) — the FREEFORM `apply_patch` tool.
//!
//! These tests are the acceptance surface for the new editing entry point:
//! multi-hunk / multi-file patches, add + delete, CRLF and indentation
//! tolerance, path confinement, the readable "context not found" error, and
//! above all ATOMICITY — a patch that fails on its last section must leave the
//! files of its first sections byte-identical.
//!
//! The whole file mutates TWO process globals (the sandbox workspace and
//! `CLOSE_CODE_DATA_DIR`), so every test holds `LOCK` and runs inside
//! `with_ws`. That also keeps the trash/journal of the delete tests out of the
//! real user data directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use close_core::sandbox::Policy;
use close_core::tool::Tool;
use close_core::tool::ToolRegistry;
use close_core::tools::apply_patch::{apply_plan, plan_patch, ApplyPatchTool};
use close_core::tools::{register_builtins, BUILTIN_TOOL_NAMES};

static LOCK: Mutex<()> = Mutex::new(());

/// Build a patch from lines, always ending with a newline.
fn patch(lines: &[&str]) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

/// Run a test with a fresh workspace + a private data dir (trash/journal).
fn with_ws<T>(tag: &str, f: impl FnOnce(&Path) -> T) -> T {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!(
        "close_apply_patch_{}_{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let prev = Policy::current().workspace().to_path_buf();
    std::env::set_var("CLOSE_CODE_DATA_DIR", dir.join(".data"));
    close_core::sandbox::set_workspace(dir.as_path());

    let out = f(dir.as_path());

    close_core::sandbox::set_workspace(prev);
    std::env::remove_var("CLOSE_CODE_DATA_DIR");
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn run_tool(patch_text: &str) -> anyhow::Result<String> {
    ApplyPatchTool.run(serde_json::json!({ "patch": patch_text }))
}

// ---------------------------------------------------------------------------
// Core behaviour
// ---------------------------------------------------------------------------

#[test]
fn one_patch_updates_several_hunks_in_one_file_and_a_second_file() {
    with_ws("multi", |ws| {
        write(ws, "a.txt", "one\ntwo\nthree\nfour\nfive\n");
        write(ws, "b.txt", "alpha\nbeta\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: a.txt",
            "@@",
            " one",
            "-two",
            "+TWO",
            " three",
            "@@",
            " four",
            "-five",
            "+FIVE",
            "*** Update File: b.txt",
            "@@",
            " alpha",
            "-beta",
            "+BETA",
            "*** End Patch",
        ]);
        let report = run_tool(&p).expect("patch must apply");
        assert!(report.starts_with("Success."), "{report}");
        assert_eq!(read(ws, "a.txt"), "one\nTWO\nthree\nfour\nFIVE\n");
        assert_eq!(read(ws, "b.txt"), "alpha\nBETA\n");
        // The reply is the diff — that is the point of a freeform patch.
        assert!(report.contains("--- a/a.txt"), "{report}");
        assert!(report.contains("-two\n+TWO\n"), "{report}");
        assert!(report.contains("@@ -"), "{report}");
    });
}

#[test]
fn adds_and_deletes_files_in_the_same_patch() {
    with_ws("adddel", |ws| {
        write(ws, "gone.txt", "bye\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Add File: nested/deep/new.txt",
            "+hello",
            "+world",
            "*** Add File: empty.txt",
            "*** Delete File: gone.txt",
            "*** End Patch",
        ]);
        let report = run_tool(&p).expect("add+delete must apply");
        assert_eq!(read(ws, "nested/deep/new.txt"), "hello\nworld\n");
        assert_eq!(std::fs::metadata(ws.join("empty.txt")).unwrap().len(), 0);
        assert!(!ws.join("gone.txt").exists(), "the file must be deleted");
        assert!(report.contains("A nested/deep/new.txt"), "{report}");
        assert!(report.contains("D gone.txt"), "{report}");
        // Standard unified-diff headers: the empty side of a create/delete.
        assert!(report.contains("--- /dev/null\n+++ b/nested/deep/new.txt"), "{report}");
        assert!(report.contains("--- a/gone.txt\n+++ /dev/null"), "{report}");
        // Deletes stay recoverable: the bytes are in the trash, not destroyed.
        let data = ws.join(".data");
        assert!(
            find_by_name(&data, "gone.txt").is_some(),
            "delete_file semantics: the deleted file must be in the trash under {}",
            data.display()
        );
    });
}

fn find_by_name(root: &Path, needle: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_by_name(&path, needle) {
                return Some(found);
            }
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.contains(needle))
            .unwrap_or(false)
        {
            return Some(path);
        }
    }
    None
}

#[test]
fn crlf_file_keeps_crlf_and_a_crlf_patch_is_accepted() {
    with_ws("crlf", |ws| {
        std::fs::write(ws.join("w.txt"), "a\r\nb\r\nc\r\n").unwrap();
        // The patch text itself arrives with CRLF line endings (a Windows model
        // or a JSON string that kept them).
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: w.txt",
            "@@",
            " a",
            "-b",
            "+B",
            " c",
            "*** End Patch",
        ])
        .replace('\n', "\r\n");
        run_tool(&p).expect("a CRLF patch must apply");
        let bytes = std::fs::read(ws.join("w.txt")).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "a\r\nB\r\nc\r\n");
    });
}

#[test]
fn indentation_drift_matches_and_context_indentation_is_not_rewritten() {
    with_ws("indent", |ws| {
        // The file is indented 8 spaces; the patch carries the same lines with 4.
        write(ws, "i.rs", "fn f() {\n        let x = 1;\n        let y = 2;\n}\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: i.rs",
            "@@",
            "     let x = 1;",
            "-    let y = 2;",
            "+    let z = 3;",
            "*** End Patch",
        ]);
        run_tool(&p).expect("indentation drift must still match");
        assert_eq!(
            read(ws, "i.rs"),
            "fn f() {\n        let x = 1;\n    let z = 3;\n}\n",
            "the + line is written as given; the context line keeps the file's bytes"
        );
    });
}

#[test]
fn locator_header_selects_the_right_identical_block() {
    with_ws("locator", |ws| {
        write(ws, "d.txt", "block\nsame\n-----\nblock\nsame\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: d.txt",
            "@@ -----",
            " block",
            "-same",
            "+SAME",
            "*** End Patch",
        ]);
        run_tool(&p).expect("locator must apply");
        assert_eq!(read(ws, "d.txt"), "block\nsame\n-----\nblock\nSAME\n");
    });
}

// ---------------------------------------------------------------------------
// Errors: readable, and never a partial write
// ---------------------------------------------------------------------------

#[test]
fn missing_context_names_the_file_hunk_and_closest_line_and_writes_nothing() {
    with_ws("nocontext", |ws| {
        let original = "line1\nline2\nline3 unique_one\nline4\nline5\n";
        write(ws, "u.txt", original);
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: u.txt",
            "@@",
            "-unique_typo",
            "+whatever",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains("u.txt"), "must name the file: {err}");
        assert!(err.contains("hunk 1 of 1"), "must name the hunk: {err}");
        assert!(
            err.contains("expected first context line") && err.contains("unique_typo"),
            "must show the expected context: {err}"
        );
        assert!(
            err.contains("closest line in the file: 3"),
            "must point at the closest line number: {err}"
        );
        assert!(err.contains("Nothing was written"), "{err}");
        assert_eq!(read(ws, "u.txt"), original, "the file must be untouched");
    });
}

#[test]
fn a_late_bad_hunk_leaves_every_earlier_file_untouched() {
    with_ws("atomic", |ws| {
        write(ws, "first.txt", "alpha\nbeta\n");
        write(ws, "second.txt", "one\ntwo\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: first.txt",
            "@@",
            "-alpha",
            "+ALPHA",
            "*** Add File: brand_new.txt",
            "+created",
            "*** Update File: second.txt",
            "@@",
            "-does_not_exist",
            "+x",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains("second.txt"), "{err}");
        assert_eq!(
            read(ws, "first.txt"),
            "alpha\nbeta\n",
            "ALL-OR-NOTHING: the first file must not be written"
        );
        assert!(
            !ws.join("brand_new.txt").exists(),
            "ALL-OR-NOTHING: the added file must not exist"
        );
        assert_eq!(read(ws, "second.txt"), "one\ntwo\n");
    });
}

#[test]
fn path_traversal_is_refused_and_never_reaches_the_disk() {
    with_ws("traversal", |ws| {
        // A previous (deliberately broken) run may have left the escape target
        // behind; the assertion below must measure THIS run.
        let outside = ws.parent().unwrap().join("escaped.txt");
        let _ = std::fs::remove_file(&outside);
        let p = patch(&[
            "*** Begin Patch",
            "*** Add File: ../escaped.txt",
            "+pwned",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains(".."), "must explain the traversal: {err}");
        assert!(err.contains("Patch Rejected"), "{err}");
        // The parent of the workspace is writable temp — only the path rule
        // stops this file from existing.
        assert!(
            !ws.parent().unwrap().join("escaped.txt").exists(),
            "traversal created a file outside the workspace"
        );
    });
}

#[test]
fn absolute_paths_are_refused() {
    with_ws("absolute", |ws| {
        let abs = ws.join("abs.txt");
        let p = patch(&[
            "*** Begin Patch",
            &format!("*** Add File: {}", abs.display()),
            "+pwned",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains("absolute") && err.contains("path"), "{err}");
        assert!(!abs.exists(), "an absolute path must never be written");
    });
}

#[test]
fn a_directory_target_is_refused() {
    with_ws("isdir", |ws| {
        std::fs::create_dir_all(ws.join("adir")).unwrap();
        let p = patch(&[
            "*** Begin Patch",
            "*** Delete File: adir/",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains("directory"), "{err}");
        assert!(ws.join("adir").exists());

        // Without the trailing slash the path passes validation and is then
        // found to be a directory on disk.
        let p2 = patch(&["*** Begin Patch", "*** Delete File: adir", "*** End Patch"]);
        let err2 = run_tool(&p2).unwrap_err().to_string();
        assert!(err2.contains("is a directory"), "{err2}");
        assert!(ws.join("adir").exists());
    });
}

#[test]
fn a_blank_line_after_a_section_header_is_tolerated() {
    with_ws("blank", |ws| {
        write(ws, "b.txt", "one\ntwo\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: b.txt",
            "",
            "@@",
            "-two",
            "+TWO",
            "*** Add File: c.txt",
            "",
            "+new",
            "*** End Patch",
        ]);
        run_tool(&p).expect("a cosmetic blank line after a header must not break the patch");
        assert_eq!(read(ws, "b.txt"), "one\nTWO\n");
        assert_eq!(read(ws, "c.txt"), "new\n");
    });
}

#[test]
fn add_on_an_existing_file_and_delete_of_a_missing_file_are_refused() {
    with_ws("exists", |ws| {
        write(ws, "here.txt", "x\n");
        let add = patch(&[
            "*** Begin Patch",
            "*** Add File: here.txt",
            "+y",
            "*** End Patch",
        ]);
        let err = run_tool(&add).unwrap_err().to_string();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(read(ws, "here.txt"), "x\n");

        let del = patch(&[
            "*** Begin Patch",
            "*** Delete File: missing.txt",
            "*** End Patch",
        ]);
        let err = run_tool(&del).unwrap_err().to_string();
        assert!(err.contains("does not exist"), "{err}");
    });
}

#[test]
fn a_hunk_without_additions_or_removals_is_refused() {
    with_ws("noop", |ws| {
        write(ws, "n.txt", "a\nb\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: n.txt",
            "@@",
            " a",
            " b",
            "*** End Patch",
        ]);
        let err = run_tool(&p).unwrap_err().to_string();
        assert!(err.contains("would change nothing"), "{err}");
    });
}

#[test]
fn a_json_shaped_patch_gets_a_targeted_hint() {
    with_ws("json", |_ws| {
        let p = r#"{"patch":"*** Begin Patch\n*** End Patch\n"}"#;
        let err = run_tool(p).unwrap_err().to_string();
        assert!(err.contains("FREEFORM"), "{err}");
        assert!(err.contains("not a JSON object"), "{err}");
    });
}

// ---------------------------------------------------------------------------
// Registration / discoverability
// ---------------------------------------------------------------------------

#[test]
fn tool_is_registered_and_its_description_says_freeform() {
    let reg = ToolRegistry::new();
    register_builtins(&reg);

    assert!(
        BUILTIN_TOOL_NAMES.contains(&"apply_patch"),
        "apply_patch must be declared in BUILTIN_TOOL_NAMES"
    );
    let tool = reg.tool("apply_patch").expect("apply_patch must be registered");
    let spec = tool.spec();
    assert_eq!(spec.name, "apply_patch");
    let desc = spec.description.to_uppercase();
    assert!(desc.contains("FREEFORM"), "description: {}", spec.description);
    assert!(desc.contains("NOT JSON"), "description: {}", spec.description);
    let required: Vec<&str> = spec.parameters["required"]
        .as_array()
        .expect("required")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(required, vec!["patch"], "one freeform string parameter");
    assert_eq!(spec.parameters["properties"]["patch"]["type"], "string");

    // The model discovers tools through the manual index, not the wire.
    let index = close_core::tool_docs::tool_index_or_default();
    assert!(
        index.contains("apply_patch"),
        "the tool index must list apply_patch so it is discoverable"
    );
}

#[test]
fn empty_arguments_are_rejected_actionably() {
    // tool_surface_audit asserts this for every builtin; pin it here too.
    let err = ApplyPatchTool.run(serde_json::json!({})).unwrap_err().to_string();
    assert!(err.contains("patch"), "the error must name the missing param: {err}");
    assert!(err.contains("FREEFORM"), "{err}");
}

// ---------------------------------------------------------------------------
// Planner seam (used by the next slice's diff preview)
// ---------------------------------------------------------------------------

#[test]
fn planning_writes_nothing_and_reports_the_target_paths() {
    with_ws("plan", |ws| {
        write(ws, "p.txt", "x\ny\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: p.txt",
            "@@",
            "-y",
            "+Y",
            "*** Add File: q.txt",
            "+new",
            "*** End Patch",
        ]);
        let plan = plan_patch(ws, &p).expect("plan");
        let targets = plan.target_paths();
        assert_eq!(targets.len(), 2);
        assert!(!plan.is_empty());
        assert_eq!(read(ws, "p.txt"), "x\ny\n", "planning must not write");
        assert!(!ws.join("q.txt").exists());

        apply_plan(plan).expect("commit");
        assert_eq!(read(ws, "p.txt"), "x\nY\n");
        assert_eq!(read(ws, "q.txt"), "new\n");
    });
}
