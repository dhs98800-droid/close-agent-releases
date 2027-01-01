//! v5.3.1 - the user-visible git worktrees, from the shell.
//!
//! `close worktree` lists, creates, inspects and removes the Close worktree
//! pool; `close session new --worktree` starts a conversation with its durable
//! workspace inside a worktree; `close ask --worktree` runs ONE turn inside
//! one and reports what changed. Every test drives the real close binary
//! against an isolated home + data root and a throwaway git repository, so
//! the user's real `~/.close-code` is never touched.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "close-v531-worktree-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn close_cmd(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
    ] {
        cmd.env_remove(key);
    }
    cmd.args(args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .env("HOME", home)
        .env("CLOSE_CODE_KEYRING", "memory");
    cmd
}

fn run(home: &Path, data: &Path, cwd: &Path, args: &[&str]) -> Output {
    close_cmd(home, data, cwd, args).output().expect("run close")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// A throwaway git repository with one commit on main.
fn git_repo(tag: &str) -> PathBuf {
    let dir = unique_dir(tag);
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.invalid"][..],
        &["config", "user.name", "Worktree Test"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git must be available");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    }
    std::fs::write(dir.join("README.md"), "worktree test\n").unwrap();
    for args in [
        &["add", "."][..],
        &["commit", "-m", "initial"][..],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("git must be available");
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    }
    dir
}

#[test]
fn worktree_new_list_status_remove_round_trip() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let repo = git_repo("repo");

    // Create.
    let out = run(&home, &data, &repo, &["worktree", "new", "--name", "wt-a"]);
    assert!(out.status.success(), "new failed: {}{}", stdout(&out), stderr(&out));
    let out_text = stdout(&out);
    assert!(out_text.contains("created worktree"), "output was: {out_text}");
    assert!(out_text.contains("branch: close/wt/wt-a"), "output was: {out_text}");

    // List: the pool worktree is visible and marked.
    let out = run(&home, &data, &repo, &["worktree", "list"]);
    assert!(out.status.success(), "list failed: {}{}", stdout(&out), stderr(&out));
    let listing = stdout(&out);
    assert!(listing.contains("wt-a"), "the pool worktree must be listed: {listing}");
    assert!(listing.contains("[close pool]"), "the pool entry must be marked: {listing}");

    // Status: a fresh worktree has no changes against its fork point.
    let out = run(&home, &data, &repo, &["worktree", "status", "--name", "wt-a"]);
    assert!(out.status.success(), "status failed: {}{}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("changed: 0 files"), "output was: {}", stdout(&out));

    // Remove: the worktree is gone, the main checkout is untouched.
    let out = run(&home, &data, &repo, &["worktree", "remove", "--name", "wt-a"]);
    assert!(out.status.success(), "remove failed: {}{}", stdout(&out), stderr(&out));
    let out = run(&home, &data, &repo, &["worktree", "list"]);
    assert!(!stdout(&out).contains("wt-a"), "the removed worktree must be gone: {}", stdout(&out));

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn session_new_with_worktree_records_the_worktree_cwd() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let repo = git_repo("repo");

    let out = run(&home, &data, &repo, &["session", "new", "--worktree", "wt-session"]);
    assert!(out.status.success(), "session new failed: {}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("worktree:"), "the worktree must be reported: {text}");
    // The session id is printed as `id: <uuid>`.
    let id = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("id: "))
        .expect("the session id must be printed")
        .trim()
        .to_string();

    // The recorded cwd of the session IS the pool worktree, so every later
    // run of this conversation resolves inside the worktree.
    let db = close_gui::db::Db::open_at(&data.join("close.db")).unwrap();
    let cwd = db.session_cwd(&id).unwrap().expect("the session cwd must be recorded");
    // data_root() reads the env only in the SUBPROCESS; the pool of THIS test
    // run is under the data dir that was passed to it. macOS temp dirs come
    // in two spellings (/var and /private/var are one directory), so the
    // comparison is on the canonical form of both sides.
    let expected = repo.join(".agents").join("worktrees").join("wt-session").canonicalize().unwrap();
    let recorded = Path::new(&cwd).canonicalize().unwrap();
    assert_eq!(
        recorded, expected,
        "the recorded cwd must be the pool worktree (recorded {cwd})"
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn ask_worktree_runs_inside_and_reports() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let repo = git_repo("repo");

    let out = run(
        &home,
        &data,
        &repo,
        &["ask", "--provider", "mock", "--steps", "1", "--worktree", "wt-ask", "hello"],
    );
    assert!(out.status.success(), "ask failed: {}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("worktree:"),
        "the turn must report the worktree: {text}"
    );
    assert!(
        text.contains("nothing was merged"),
        "the report must say nothing was merged: {text}"
    );
    let expected = repo.join(".agents").join("worktrees").join("wt-ask").canonicalize().unwrap();
    assert!(expected.exists(), "the worktree must stay on disk after the turn");
    // The report wraps its lines on a narrow terminal, so the match runs on
    // the whitespace-collapsed text and on the directory name that does not
    // depend on how macOS spells the temp dir today.
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        collapsed.contains("worktrees/wt-ask"),
        "the report must name the worktree path: {text}"
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn ask_worktree_json_emits_the_report_event_and_the_worktree_cwd() {
    let home = unique_dir("home");
    let data = unique_dir("data");
    let repo = git_repo("repo");

    let out = run(
        &home,
        &data,
        &repo,
        &[
            "ask", "--provider", "mock", "--steps", "1", "--json", "--worktree", "wt-json", "hello",
        ],
    );
    assert!(out.status.success(), "ask failed: {}{}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    let report = text
        .lines()
        .find(|l| l.contains("\"worktree_report\""))
        .expect("a worktree_report event must be emitted");
    assert!(report.contains("wt-json"), "the event must name the worktree: {report}");
    // RunStarted carries the cwd the turn actually worked in.
    let started = text
        .lines()
        .find(|l| l.contains("\"run_started\""))
        .expect("a run_started event must be emitted");
    assert!(
        started.contains("worktrees/wt-json"),
        "run_started.cwd must be the pool worktree: {started}"
    );

    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&repo);
}
