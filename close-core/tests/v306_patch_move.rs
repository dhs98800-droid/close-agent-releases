//! v3.0.6 (item 5) — `*** Move to:` in the FREEFORM `apply_patch` tool.
//!
//! Until v3.0.5 a rename had to be two calls (delete + add): git recorded a
//! delete and an add, the undo history grew an extra entry, and the model spent
//! a second round trip. This suite is the acceptance surface for the single-call
//! move, and — just as important — for the assets that must NOT regress while
//! the commit path learns a new operation:
//!
//! * a pure move keeps the bytes byte-for-byte (CRLF + BOM included);
//! * a move plus hunks renames AND edits in the same atomic patch;
//! * the three-pass context match (exact -> trim-end -> trim) still locates a
//!   hunk inside a move section;
//! * a move onto an existing path is refused with a readable error and writes
//!   NOTHING (source and target stay byte-identical);
//! * the plan is still all-in-memory: a later failing section leaves the move
//!   unapplied;
//! * the source leaves through the trash, never a hard delete;
//! * one `journal::apply_undo` restores the pre-move path AND its bytes;
//! * in a real git repo the change is ONE rename (R), not delete + add.
//!
//! On the v3.0.5 implementation every test here fails at the parser:
//! `*** Move to:` is an "unknown directive".
//!
//! Every test mutates two process globals (the sandbox workspace and
//! `CLOSE_CODE_DATA_DIR`), so they hold `LOCK` and run inside `with_ws`,
//! which also keeps the trash/journal out of the real user data directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use close_core::journal;
use close_core::sandbox::Policy;
use close_core::tool::Tool;
use close_core::tools::apply_patch::ApplyPatchTool;

static LOCK: Mutex<()> = Mutex::new(());

fn patch(lines: &[&str]) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn read_bytes(dir: &Path, rel: &str) -> Vec<u8> {
    std::fs::read(dir.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn write(dir: &Path, rel: &str, body: &str) {
    write_bytes(dir, rel, body.as_bytes());
}

fn write_bytes(dir: &Path, rel: &str, body: &[u8]) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

/// Fresh workspace + private data dir (trash/journal), like `tests/v110_apply_patch.rs`.
fn with_ws<T>(tag: &str, f: impl FnOnce(&Path) -> T) -> T {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("close_v306_move_{}_{}", tag, std::process::id()));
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

/// Run git in `dir` and return stdout. Panics with both streams on failure.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=v306-move",
            "-c",
            "user.email=v306-move@example.test",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git must be installed for the rename test");
    assert!(
        out.status.success(),
        "git {args:?} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn find_by_name(root: &Path, needle: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_by_name(&path, needle) {
                return Some(found);
            }
        } else if path
            .file_name()
            .map(|n| n.to_string_lossy().contains(needle))
            == Some(true)
        {
            return Some(path);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Pure move
// ---------------------------------------------------------------------------

#[test]
fn a_pure_move_leaves_the_old_path_gone_and_the_bytes_identical() {
    with_ws("pure", |ws| {
        let original = "fn main() {\n    println!(\"hi\");\n}\n";
        write(ws, "src/old_name.rs", original);

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: src/old_name.rs",
            "*** Move to: src/new_name.rs",
            "*** End Patch",
        ]);
        let report = run_tool(&p).expect("a pure move must apply");

        assert!(!ws.join("src/old_name.rs").exists(), "the old path must be gone");
        assert_eq!(read(ws, "src/new_name.rs"), original, "a pure move must not touch a byte");
        // One summary row, labelled R, naming both sides — not A + D.
        assert!(
            report.contains("R src/old_name.rs -> src/new_name.rs"),
            "the report must show one rename row: {report}"
        );
        assert!(!report.contains("A src/new_name.rs"), "{report}");
        assert!(!report.contains("D src/old_name.rs"), "{report}");
    });
}

#[test]
fn a_pure_move_preserves_crlf_and_a_bom_byte_for_byte() {
    with_ws("bytes", |ws| {
        let original: Vec<u8> = b"\xEF\xBB\xBFone\r\ntwo\r\n".to_vec();
        write_bytes(ws, "keep/win.txt", &original);

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: keep/win.txt",
            "*** Move to: keep/win2.txt",
            "*** End Patch",
        ]);
        run_tool(&p).expect("a pure move must apply");

        assert_eq!(
            read_bytes(ws, "keep/win2.txt"),
            original,
            "CRLF and the UTF-8 BOM must survive a move untouched"
        );
    });
}

#[test]
fn a_move_creates_missing_parent_directories() {
    with_ws("mkdir", |ws| {
        write(ws, "flat.txt", "body\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: flat.txt",
            "*** Move to: nested/deep/flat.txt",
            "*** End Patch",
        ]);
        run_tool(&p).expect("a move into a new folder must apply");
        assert_eq!(read(ws, "nested/deep/flat.txt"), "body\n");
        assert!(!ws.join("flat.txt").exists());
    });
}

// ---------------------------------------------------------------------------
// Move + hunk
// ---------------------------------------------------------------------------

#[test]
fn a_move_with_a_hunk_renames_and_edits_in_the_same_call() {
    with_ws("move_edit", |ws| {
        write(ws, "docs/guide.md", "# Guide\nold line\nfooter\n");

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: docs/guide.md",
            "*** Move to: docs/handbook.md",
            "@@",
            " # Guide",
            "-old line",
            "+new line",
            " footer",
            "*** End Patch",
        ]);
        let report = run_tool(&p).expect("move + hunk must apply");

        assert!(!ws.join("docs/guide.md").exists());
        assert_eq!(read(ws, "docs/handbook.md"), "# Guide\nnew line\nfooter\n");
        assert!(
            report.contains("R docs/guide.md -> docs/handbook.md (+1 -1)"),
            "the row must count the edit: {report}"
        );
        // The diff keeps the rename visible: old path on the left, new on the right.
        assert!(
            report.contains("--- a/docs/guide.md\n+++ b/docs/handbook.md"),
            "{report}"
        );
    });
}

#[test]
fn the_three_pass_context_match_still_locates_a_hunk_inside_a_move() {
    with_ws("tolerance", |ws| {
        // The file has a TAB and trailing blanks; the hunk carries neither, so
        // the exact and trim-end passes both miss and the trim pass must land.
        write(ws, "tabs.txt", "start\n\tvalue = 1   \nend\n");

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: tabs.txt",
            "*** Move to: moved/tabs.txt",
            "@@",
            " start",
            "-value = 1",
            "+VALUE = 1",
            " end",
            "*** End Patch",
        ]);
        run_tool(&p).expect("indentation drift must still match inside a move");

        assert_eq!(
            read(ws, "moved/tabs.txt"),
            "start\nVALUE = 1\nend\n",
            "context lines keep the file's bytes; only +/- lines change"
        );
    });
}

// ---------------------------------------------------------------------------
// Refusals: readable, and nothing written
// ---------------------------------------------------------------------------

#[test]
fn moving_onto_an_existing_file_is_refused_and_nothing_moves() {
    with_ws("exists", |ws| {
        write(ws, "source.txt", "source body\n");
        write(ws, "target.txt", "occupied body\n");

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: source.txt",
            "*** Move to: target.txt",
            "@@",
            "-source body",
            "+source body edited",
            "*** End Patch",
        ]);
        let err = run_tool(&p).expect_err("a move must never overwrite").to_string();

        assert!(err.contains("already exists"), "the error must say the target exists: {err}");
        assert!(
            err.contains("never overwrites"),
            "the error must state the rule, not just the fact: {err}"
        );
        assert!(
            err.contains("Nothing was written"),
            "the error must say nothing was written: {err}"
        );
        assert_eq!(read(ws, "source.txt"), "source body\n", "the source is untouched");
        assert_eq!(read(ws, "target.txt"), "occupied body\n", "the target is untouched");
    });
}

#[test]
fn a_move_onto_its_own_path_is_refused() {
    with_ws("same", |ws| {
        write(ws, "a.txt", "x\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: a.txt",
            "*** Move to: a.txt",
            "*** End Patch",
        ]);
        let err = run_tool(&p).expect_err("a move onto itself is a no-op").to_string();
        assert!(err.contains("names the file it is moving"), "{err}");
        assert!(err.contains("case-only"), "{err}");
        assert_eq!(read(ws, "a.txt"), "x\n");
    });
}

#[test]
fn a_failing_later_section_leaves_the_move_unapplied() {
    with_ws("atomic", |ws| {
        write(ws, "first.txt", "first body\n");

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: first.txt",
            "*** Move to: first_moved.txt",
            "*** Update File: missing.txt",
            "@@",
            "-nothing here",
            "+nothing there",
            "*** End Patch",
        ]);
        let err = run_tool(&p).expect_err("the second section cannot resolve").to_string();

        assert!(err.contains("missing.txt"), "{err}");
        assert!(err.contains("Nothing was written"), "{err}");
        assert!(ws.join("first.txt").exists(), "the move must not have happened");
        assert!(
            !ws.join("first_moved.txt").exists(),
            "no destination may be left behind when a later section fails"
        );
        assert_eq!(read(ws, "first.txt"), "first body\n");
    });
}

/// The plan phase is in-memory, but the WRITE phase can still fail half-way
/// (here: a section that must create `blocked/` while `blocked` is a regular
/// file). The already-written move must be rolled back, not left behind.
#[test]
fn a_write_failure_rolls_the_move_back() {
    with_ws("rollback", |ws| {
        write(ws, "a.txt", "a body\n");
        write(ws, "blocked", "i am a file, not a directory\n");

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: a.txt",
            "*** Move to: b.txt",
            "*** Add File: blocked/x.txt",
            "+never lands",
            "*** End Patch",
        ]);
        let err = run_tool(&p).expect_err("the add cannot create its parent").to_string();

        assert!(err.contains("Rolled back"), "the reply must say it rolled back: {err}");
        assert_eq!(read(ws, "a.txt"), "a body\n", "the source must be back");
        assert!(!ws.join("b.txt").exists(), "the move's destination must be gone");
        assert_eq!(read(ws, "blocked"), "i am a file, not a directory\n");
    });
}

#[test]
fn only_one_move_directive_per_section_and_it_needs_a_path() {
    with_ws("parse", |ws| {
        write(ws, "one.txt", "x\n");
        let twice = patch(&[
            "*** Begin Patch",
            "*** Update File: one.txt",
            "*** Move to: two.txt",
            "*** Move to: three.txt",
            "*** End Patch",
        ]);
        let err = run_tool(&twice).expect_err("two targets are ambiguous").to_string();
        assert!(err.contains("a second"), "{err}");

        let empty = patch(&[
            "*** Begin Patch",
            "*** Update File: one.txt",
            "*** Move to:",
            "*** End Patch",
        ]);
        let err = run_tool(&empty).expect_err("an empty target is not a path").to_string();
        assert!(err.contains("no target path"), "{err}");

        assert_eq!(read(ws, "one.txt"), "x\n");
    });
}

// ---------------------------------------------------------------------------
// Non-degradation: trash, undo, and git
// ---------------------------------------------------------------------------

#[test]
fn the_moved_source_goes_to_the_trash_instead_of_being_destroyed() {
    with_ws("trash", |ws| {
        write(ws, "victim.txt", "recoverable\n");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: victim.txt",
            "*** Move to: moved.txt",
            "*** End Patch",
        ]);
        run_tool(&p).expect("the move must apply");

        let data = ws.join(".data");
        let trashed = find_by_name(&data, "victim.txt")
            .unwrap_or_else(|| panic!("the source must be in the trash under {}", data.display()));
        assert_eq!(
            std::fs::read_to_string(&trashed).unwrap(),
            "recoverable\n",
            "the trashed copy is the real content"
        );
    });
}

#[test]
fn one_undo_restores_the_pre_move_path_and_its_bytes() {
    with_ws("undo", |ws| {
        let original = "alpha\nbeta   \n";
        write(ws, "keep/src.txt", original);
        let before = read_bytes(ws, "keep/src.txt");

        journal::set_current_task("v306-move-undo");
        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: keep/src.txt",
            "*** Move to: keep/dst.txt",
            "@@",
            " alpha",
            "-beta   ",
            "+BETA",
            "*** End Patch",
        ]);
        let report = run_tool(&p).expect("move + hunk must apply");
        assert!(report.starts_with("Success."), "{report}");
        assert!(!ws.join("keep/src.txt").exists());
        assert_eq!(read(ws, "keep/dst.txt"), "alpha\nBETA\n");

        let undo = journal::apply_undo("v306-move-undo").expect("one undo must cover the move");
        assert!(
            ws.join("keep/src.txt").exists(),
            "undo must bring the file back under its PRE-MOVE path: {undo}"
        );
        assert_eq!(
            read_bytes(ws, "keep/src.txt"),
            before,
            "undo must restore the pre-move bytes, not the edited ones: {undo}"
        );
        assert!(
            !ws.join("keep/dst.txt").exists(),
            "undo must remove the file the move created: {undo}"
        );
        journal::set_current_task("");
    });
}

#[test]
fn git_records_one_rename_not_a_delete_plus_add() {
    with_ws("git", |ws| {
        let repo = ws.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "."]);
        write(&repo, "docs/guide.md", "one\ntwo\nthree\nfour\nfive\n");
        git(&repo, &["add", "docs/guide.md"]);
        git(&repo, &["commit", "-qm", "seed"]);
        close_core::sandbox::set_workspace(&repo);

        let p = patch(&[
            "*** Begin Patch",
            "*** Update File: docs/guide.md",
            "*** Move to: docs/handbook.md",
            "*** End Patch",
        ]);
        run_tool(&p).expect("the move must apply");
        assert!(!repo.join("docs/guide.md").exists());
        assert_eq!(read(&repo, "docs/handbook.md"), "one\ntwo\nthree\nfour\nfive\n");

        // git pairs a rename only when BOTH sides exist in the diff it is
        // looking at. An unstaged move is a deletion plus an untracked file, and
        // an untracked file has no content on the index side, so `git status`
        // cannot pair them yet — that is git's rule, not this tool's. Staging the
        // change gives git both sides; identical bytes are what make it R100.
        git(&repo, &["add", "-A"]);
        let status = git(&repo, &["status", "--porcelain"]);
        assert!(
            status.contains("R  docs/guide.md -> docs/handbook.md"),
            "git must see ONE rename, not delete + add: {status:?}"
        );
        assert!(
            !status.contains("D  docs/guide.md"),
            "no separate delete may appear: {status:?}"
        );
        assert!(
            !status.contains("A  docs/handbook.md"),
            "no separate add may appear: {status:?}"
        );
        let names = git(&repo, &["diff", "--cached", "-M", "--name-status"]);
        assert_eq!(
            names.trim(),
            "R100\tdocs/guide.md\tdocs/handbook.md",
            "a pure move is a 100% similarity rename"
        );
    });
}

// ---------------------------------------------------------------------------
// The tool surface must teach the new call
// ---------------------------------------------------------------------------

#[test]
fn the_tool_description_teaches_move_instead_of_delete_plus_add() {
    let spec = ApplyPatchTool.spec();
    let schema_doc = spec.parameters["properties"]["patch"]["description"]
        .as_str()
        .expect("the only argument has a description");
    assert!(
        schema_doc.contains("*** Move to: <new path>"),
        "the argument doc must name the directive: {schema_doc}"
    );
    assert!(
        schema_doc.contains("never overwrites"),
        "the argument doc must state the no-overwrite rule: {schema_doc}"
    );
    assert!(
        !spec.description.contains("rename with delete + add"),
        "the old delete + add instruction must be gone: {}",
        spec.description
    );
    assert!(
        spec.description.contains("MOVES"),
        "the summary must advertise moving: {}",
        spec.description
    );
}
