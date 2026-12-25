use super::is_read_only_tool;

/// v1.0.74: ordering is the whole point of `show_image`. If it ever goes
/// back into the concurrent set, figures can land in completion order
/// instead of call order and the model's layout silently breaks.
#[test]
fn show_image_is_never_run_concurrently() {
    assert!(!is_read_only_tool("show_image"));
}

#[test]
fn pure_read_tools_stay_concurrent() {
    for t in ["read_file", "grep_files", "glob_files", "screenshot"] {
        assert!(is_read_only_tool(t), "{t} should stay concurrent");
    }
}
