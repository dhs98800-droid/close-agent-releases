//! v3.1.1 deep-hunt regressions (close-gui).
//!
//! compact_tool_args used to chop the serialized JSON at the 4000-char ceiling
//! when per-value clipping alone was not enough (several large values, e.g.
//! multi_edit's edits array), persisting an unparseable fragment that lost the
//! path/command fields. It must stay valid JSON within the ceiling.

use close_gui::state::{compact_tool_args, PERSISTED_TOOL_ARGS_MAX_CHARS};

#[test]
fn v313_compact_tool_args_keeps_valid_json_when_clipping_is_not_enough() {
    let big = "x".repeat(1500);
    let edits: Vec<serde_json::Value> = (0..3)
        .map(|i| {
            serde_json::json!({
                "path": format!("/tmp/file-{i}.rs"),
                "old_string": format!("old-{i}-{big}"),
                "new_string": format!("new-{i}-{big}"),
            })
        })
        .collect();
    let args = serde_json::json!({
        "path": "/tmp/project/main.rs",
        "edits": edits,
    })
    .to_string();
    assert!(args.chars().count() > PERSISTED_TOOL_ARGS_MAX_CHARS, "fixture must exceed the cap");

    let out = compact_tool_args(&args);
    assert!(
        out.chars().count() <= PERSISTED_TOOL_ARGS_MAX_CHARS,
        "compacted args exceed the ceiling: {} chars",
        out.chars().count()
    );
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("compacted args must stay valid JSON");
    assert_eq!(parsed["path"], "/tmp/project/main.rs", "the path field must survive: {out}");
    assert_eq!(parsed["edits"][0]["path"], "/tmp/file-0.rs", "edit paths must survive: {out}");
    let old = parsed["edits"][0]["old_string"].as_str().expect("old_string kept");
    assert!(old.contains("[truncated"), "oversized value must carry a marker: {old}");
}

#[test]
fn v313_compact_tool_args_degrades_a_pathological_object_to_a_valid_envelope() {
    // Thousands of tiny entries: per-string clipping cannot shrink them.
    let items: Vec<serde_json::Value> = (0..3000).map(|i| serde_json::json!({ "k": i })).collect();
    let args = serde_json::json!({ "items": items }).to_string();
    assert!(args.chars().count() > PERSISTED_TOOL_ARGS_MAX_CHARS);

    let out = compact_tool_args(&args);
    assert!(
        out.chars().count() <= PERSISTED_TOOL_ARGS_MAX_CHARS,
        "envelope exceeds the ceiling: {} chars",
        out.chars().count()
    );
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("bounded result must be valid JSON");
    assert_eq!(parsed["_truncated"], true, "the envelope must say it was truncated: {out}");
    assert!(parsed["original_chars"].as_u64().unwrap_or(0) > PERSISTED_TOOL_ARGS_MAX_CHARS as u64);
}

#[test]
fn v313_compact_tool_args_still_passes_small_args_and_clips_non_json() {
    let small = r#"{"path":"/a","n":1}"#;
    assert_eq!(compact_tool_args(small), small, "small args pass through untouched");
    let plain = "y".repeat(9000);
    let out = compact_tool_args(&plain);
    assert!(out.chars().count() <= PERSISTED_TOOL_ARGS_MAX_CHARS);
    assert!(out.ends_with("...[truncated]"), "{out}");
}
