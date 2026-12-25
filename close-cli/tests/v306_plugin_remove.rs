//! CLI-001 - `close plugin remove <id>` must remove exactly that plugin.
//!
//! Two failures lived here: the scan matched `starts_with(id)`, so removing
//! `foo` also deleted `foobar`; and every `remove_file` error was dropped while
//! the count went up anyway, so a removal that removed nothing still printed
//! `removed N`. Both are process-level here: the test runs the real binary and
//! looks at the files, the exit status and the text.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Start the binary against a throwaway data home.
fn run_in(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", home)
        .env("CLOSE_CODE_HOME", home)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

/// A data home with a plugins dir holding `files`.
fn fixture(name: &str, files: &[&str]) -> (PathBuf, PathBuf) {
    let home = std::env::temp_dir().join(format!("close-plugin-remove-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let plugins = home.join("plugins");
    std::fs::create_dir_all(&plugins).expect("plugins dir");
    for f in files {
        std::fs::write(plugins.join(f), b"fixture").expect("fixture file");
    }
    (home, plugins)
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

/// The bug: a prefix match deleted a different plugin's files.
#[test]
fn removing_a_plugin_leaves_plugins_whose_id_starts_with_it() {
    let (home, plugins) = fixture(
        "prefix",
        &["foo_1.0.0.wasm", "foo.hash", "foo.sig", "foo.json", "foobar_1.0.0.wasm", "foo_extra_2.0.0.wasm"],
    );
    let o = run_in(&home, &["plugin", "remove", "foo"]);
    assert!(o.status.success(), "removal of an installed plugin must succeed: {}{}", stdout(&o), stderr(&o));

    assert!(!plugins.join("foo_1.0.0.wasm").exists(), "the module must go");
    assert!(!plugins.join("foo.hash").exists(), "the hash sidecar must go");
    assert!(!plugins.join("foo.sig").exists(), "the signature must go");
    assert!(!plugins.join("foo.json").exists(), "the metadata sidecar must go");
    assert!(plugins.join("foobar_1.0.0.wasm").exists(), "foobar is a different plugin and must survive");
    assert!(plugins.join("foo_extra_2.0.0.wasm").exists(), "foo_extra is a different plugin and must survive");
    assert!(stdout(&o).contains("removed 4 file(s)"), "the count must be the files actually removed: {}", stdout(&o));
    let _ = std::fs::remove_dir_all(&home);
}

/// The bug: an id nobody installed still printed `removed 0` and exited 0.
#[test]
fn removing_an_unknown_plugin_fails_and_does_not_claim_a_removal() {
    let (home, plugins) = fixture("unknown", &["foobar_1.0.0.wasm"]);
    let o = run_in(&home, &["plugin", "remove", "foo"]);
    assert!(!o.status.success(), "an unknown id must be an error, got: {}", stdout(&o));
    assert!(stderr(&o).contains("not installed"), "the reason must be stated: {}", stderr(&o));
    assert!(!stdout(&o).contains("removed"), "nothing was removed, so nothing may say so: {}", stdout(&o));
    assert!(plugins.join("foobar_1.0.0.wasm").exists(), "an unrelated plugin must not be touched");
    let _ = std::fs::remove_dir_all(&home);
}

/// The bug: a failed delete was counted anyway.
#[test]
fn a_failed_delete_is_an_error_not_a_count() {
    let (home, plugins) = fixture("failure", &[]);
    // A directory where a module should be: remove_file cannot delete it.
    std::fs::create_dir_all(plugins.join("bad_1.0.0.wasm")).expect("dir fixture");
    let o = run_in(&home, &["plugin", "remove", "bad"]);
    assert!(!o.status.success(), "a delete that failed must not exit 0: {}", stdout(&o));
    assert!(stderr(&o).contains("cannot remove"), "the failure must be named: {}", stderr(&o));
    assert!(!stdout(&o).contains("removed"), "no success line for a failed removal: {}", stdout(&o));
    assert!(plugins.join("bad_1.0.0.wasm").exists(), "the undeletable target is still there");
    let _ = std::fs::remove_dir_all(&home);
}
