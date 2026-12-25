use super::resolve_preview_path_in;
use std::path::{Path, PathBuf};

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "close-prev-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&d).expect("scratch dir");
    d
}

fn touch(p: &Path) {
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).expect("parent");
    }
    std::fs::write(p, "x").expect("write");
}

/// The reported bug: Plan mode hands the UI a relative `plans/xxx.md`, and
/// the preview used to 404 because the path was checked against the CWD.
#[test]
fn relative_plan_path_resolves_into_the_plan_store() {
    let root = scratch("plan");
    let plans = root.join("plans");
    let file = plans.join("design.md");
    touch(&file);

    let got = resolve_preview_path_in("plans/design.md", None, &plans, None);
    assert_eq!(got, file);
    assert!(got.exists(), "resolved path must exist");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn dot_slash_and_backslash_spellings_resolve_too() {
    let root = scratch("spell");
    let plans = root.join("plans");
    let file = plans.join("sub").join("a.md");
    touch(&file);

    for raw in ["./plans/sub/a.md", "plans\\sub\\a.md", "  plans/sub/a.md  "] {
        let got = resolve_preview_path_in(raw, None, &plans, None);
        assert_eq!(got, file, "raw={raw:?}");
    }
    std::fs::remove_dir_all(&root).ok();
}

/// A traversal attempt must never hand back a path outside the plan store.
#[test]
fn traversal_cannot_escape_the_plan_store() {
    let root = scratch("trav");
    let plans = root.join("plans");
    std::fs::create_dir_all(&plans).expect("plans");
    let secret = root.join("secret.txt");
    touch(&secret);

    let got = resolve_preview_path_in("plans/../secret.txt", None, &plans, None);
    assert_ne!(got, secret, "must not escape the plan store");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn existing_absolute_path_wins_untouched() {
    let root = scratch("abs");
    let file = root.join("keep.md");
    touch(&file);
    let plans = root.join("plans");
    std::fs::create_dir_all(&plans).expect("plans");

    let raw = file.to_string_lossy().to_string();
    let got = resolve_preview_path_in(&raw, None, &plans, None);
    assert_eq!(got, file);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn tilde_expands_against_the_given_home() {
    let root = scratch("home");
    let home = root.join("home");
    let file = home.join("notes").join("n.md");
    touch(&file);
    let plans = root.join("plans");
    std::fs::create_dir_all(&plans).expect("plans");

    let got = resolve_preview_path_in("~/notes/n.md", Some(&home), &plans, None);
    assert_eq!(got, file);
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn workspace_relative_path_resolves_against_the_workspace_root() {
    let root = scratch("ws");
    let ws = root.join("project");
    // A name that cannot accidentally exist in the test CWD; a relative
    // path that DOES exist in the CWD legitimately resolves there first.
    let file = ws.join("only-in-workspace").join("deep.md");
    touch(&file);
    let plans = root.join("plans");
    std::fs::create_dir_all(&plans).expect("plans");

    let got = resolve_preview_path_in("only-in-workspace/deep.md", None, &plans, Some(&ws));
    assert_eq!(got, file);
    std::fs::remove_dir_all(&root).ok();
}

/// Unknown paths must come back unchanged so the route still answers 404
/// rather than silently previewing some unrelated file.
#[test]
fn unknown_path_is_returned_unchanged() {
    let root = scratch("miss");
    let plans = root.join("plans");
    std::fs::create_dir_all(&plans).expect("plans");

    let got = resolve_preview_path_in("nope/never.md", None, &plans, None);
    assert_eq!(got, PathBuf::from("nope/never.md"));
    assert!(!got.exists());
    std::fs::remove_dir_all(&root).ok();
}
