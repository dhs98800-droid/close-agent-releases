//! v4.4.0 — release repository / update source / changelog gate consistency.
//!
//! The update source has one authoritative value: the repo in
//! docs/release-format.toml. The Rust constants the CLI and settings expose,
//! and the release workflow's --repo argument, must all name that repository.
use close_core::update::{DEFAULT_MANIFEST_URL, DEFAULT_UPDATE_REPO};
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("workspace root").to_path_buf()
}

#[test]
fn update_constants_match_the_release_format() {
    let root = repo_root();
    let toml = std::fs::read_to_string(root.join("docs/release-format.toml"))
        .expect("docs/release-format.toml readable");
    let owner = toml
        .lines()
        .find_map(|l| l.strip_prefix("owner = ").map(|v| v.trim().trim_matches('"')))
        .expect("owner in [repo]");
    let name = toml
        .lines()
        .find_map(|l| l.strip_prefix("name = ").map(|v| v.trim().trim_matches('"')))
        .expect("name in [repo]");
    let manifest_url = toml
        .lines()
        .find_map(|l| l.strip_prefix("manifest_url = ").map(|v| v.trim().trim_matches('"')))
        .expect("manifest_url in [repo]");
    assert_eq!(DEFAULT_UPDATE_REPO, format!("{owner}/{name}"));
    assert_eq!(DEFAULT_MANIFEST_URL, manifest_url);
    assert_eq!(
        manifest_url,
        format!("https://github.com/{owner}/{name}/releases/latest/download/latest.json")
    );
}

#[test]
fn release_workflow_uses_the_same_repository_and_docs_changelog() {
    let root = repo_root();
    let wf = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("release workflow readable");
    assert!(wf.contains(&format!("--repo {DEFAULT_UPDATE_REPO}")), "release.yml --repo drifted");
    assert!(!wf.contains("close-agent/close-agent"), "stale repository pointer in release.yml");
    assert!(
        wf.contains("docs/CHANGELOG-$V.md"),
        "the changelog gate must check the 4.x location docs/CHANGELOG-$V.md"
    );
}

#[test]
fn no_stale_repository_pointer_in_live_docs_or_config() {
    let root = repo_root();
    for rel in [
        "README.md",
        "docs/USER_MANUAL.md",
        "docs/RELEASE-FORMAT.md",
        "docs/v3/UPDATE-SETUP.md",
        "config.example.toml",
        "docs/release-format.toml",
        ".github/workflows/release.yml",
        "close-core/src/update/mod.rs",
        "close-cli/src/cli/commands_session.rs",
        "close-gui/web/index.html",
    ] {
        let text = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
        assert!(!text.contains("close-agent/close-agent"), "{rel}: stale repository pointer");
    }
    for rel in ["docs/RELEASE-FORMAT.md", "docs/v3/UPDATE-SETUP.md", "README.md", "docs/USER_MANUAL.md"] {
        let text = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
        assert!(text.contains(DEFAULT_UPDATE_REPO), "{rel}: does not name {DEFAULT_UPDATE_REPO}");
    }
}
