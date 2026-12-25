use super::*;

/// v3.1.2 (P2-20): Windows backslash spellings of a parent walk and of an
/// absolute path must reach the same outside-policy check as "/" spellings.
#[test]
fn p2_20_backslash_parent_walk_and_windows_absolute_paths_are_judged() {
    let policy = Policy::new(SandboxMode::Workspace, std::env::temp_dir());
    let cwd = Path::new("/ws/proj");
    assert_eq!(
        resolve_arg(&policy, cwd, r"..\..\secret.txt"),
        Some(cwd.join(r"..\..\secret.txt")),
        "a backslash parent walk was not judged"
    );
    assert_eq!(
        resolve_arg(&policy, cwd, r"src\..\..\x"),
        Some(cwd.join(r"src\..\..\x"))
    );
    assert!(resolve_arg(&policy, cwd, "src/main.rs").is_none());
    assert!(
        absolute_word(r"D:\data\x.txt").is_some(),
        "drive path with backslashes"
    );
    assert!(
        absolute_word(r"\\server\share\secret.txt").is_some(),
        "UNC path"
    );
    assert!(absolute_word("C:/x").is_some());
}
