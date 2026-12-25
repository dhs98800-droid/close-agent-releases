//! v1.0.117 (M5) — the syntax gate and the bounded repair loop, end to end.
//!
//! These run REAL `cargo test` invocations in throwaway crates: the loop's whole
//! contract is "only the test command decides", so a mocked test runner would
//! test nothing that matters.

use std::path::Path;
use std::sync::Once;

use close_core::tool::{Tool, ToolArgs};
use close_core::tools::smart_apply::SmartApplyTool;

const BROKEN: &str = r#"pub fn add(a: i32, b: i32) -> i32 {
    a - b
}

#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        assert_eq!(super::add(2, 3), 5);
    }
}
"#;

const FIXED: &str = r#"pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        assert_eq!(super::add(2, 3), 5);
    }
}
"#;

/// Keep cargo's own state inside a writable temp dir: the sandbox (M4) denies
/// writes outside the project, and `$HOME/.cargo` is outside every fixture.
fn cargo_env() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let base = std::env::temp_dir().join("close_repair_cargo");
        let _ = std::fs::create_dir_all(&base);
        std::env::set_var("CARGO_HOME", base.join("home"));
        // No CARGO_TARGET_DIR on purpose: each fixture then builds into its own
        // target/, so two tests cannot deadlock on one shared build lock.
        std::env::set_var("CARGO_NET_OFFLINE", "true");
    });
}

/// A dependency-free crate that compiles and fails exactly one test.
fn fixture(body: &str) -> tempfile::TempDir {
    cargo_env();
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("src");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"repair_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n",
    )
    .expect("manifest");
    std::fs::write(dir.path().join("src/lib.rs"), body).expect("lib");
    dir
}

/// Cargo invocations are heavyweight and share `CARGO_HOME`; running them one
/// at a time keeps this file deterministic under `cargo test`'s thread pool.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn fenced(path: &str, body: &str) -> String {
    format!("Here is the fix:\n\n```rust path={path}\n{body}```\n")
}

#[test]
fn a_syntax_broken_patch_is_rolled_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("broken.rs");
    let original = "pub fn ok() -> i32 { 1 }\n";
    std::fs::write(&file, original).expect("seed");

    // Delete a closing brace — the classic "almost right" edit.
    let out = SmartApplyTool
        .run(ToolArgs::from(serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "pub fn ok() -> i32 { 1 }",
            "new_text": "pub fn ok() -> i32 { if true { 1 }"
        })))
        .expect("tool returns Ok with a JSON body");

    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v["error"], "SYNTAX_INVALID", "{v}");
    assert_eq!(v["rolled_back"], true, "{v}");
    assert!(
        v["detail"].as_str().unwrap_or("").contains("syntax error"),
        "the reason must be readable: {v}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        original,
        "the file must be byte-identical to before the patch"
    );
}

#[cfg(unix)]

#[test]
fn the_loop_fixes_a_real_failing_test_in_one_round() {
    let _serial = serial();
    let dir = fixture(BROKEN);
    let mut cfg = close_core::repair::RepairConfig::new(dir.path(), "cargo test -q", "make add() correct");
    cfg.max_rounds = 3;
    cfg.timeout = std::time::Duration::from_secs(300);

    let mut calls = 0usize;
    let outcome = close_core::repair::run(&cfg, |_prompt| {
        calls += 1;
        Ok(fenced("src/lib.rs", FIXED))
    })
    .expect("loop");

    assert!(
        matches!(outcome, close_core::repair::RepairOutcome::Fixed { rounds: 1 }),
        "expected a one-round fix, got {outcome:?}"
    );
    assert_eq!(calls, 1, "exactly one model call");
    let now = std::fs::read_to_string(dir.path().join("src/lib.rs")).expect("read");
    assert!(now.contains("a + b"), "the file must carry the fix:\n{now}");
}

/// The same failure twice means "not converging": the loop must stop rather
/// than spend a third round on an idea that already failed.
#[cfg(unix)]
#[test]
fn a_repeated_failure_stops_the_loop_early() {
    let _serial = serial();
    let dir = fixture(BROKEN);
    let mut cfg = close_core::repair::RepairConfig::new(dir.path(), "cargo test -q", "make it pass");
    cfg.max_rounds = 3;
    cfg.timeout = std::time::Duration::from_secs(300);

    let wrong = BROKEN.replace("a - b", "a * b");
    let mut calls = 0usize;
    let outcome = close_core::repair::run(&cfg, |_prompt| {
        calls += 1;
        Ok(fenced("src/lib.rs", &wrong))
    })
    .expect("loop");

    // The first fix changes the failing VALUE (-1 → 6), which is a DIFFERENT
    // failure now (post-review P2: assertion values are kept). The repeat only
    // becomes visible on round 3, so the loop stops with 2 applied rounds.
    match outcome {
        close_core::repair::RepairOutcome::GaveUp { rounds, reason, .. } => {
            assert_eq!(rounds, 2, "two applied rounds, then the identical failure stops it");
            assert!(reason.contains("not converging"), "{reason}");
        }
        other => panic!("expected GaveUp, got {other:?}"),
    }
    assert_eq!(calls, 2);
}

/// A model that keeps producing NEW failures gets exactly three rounds, then a
/// report — never a fourth round, never an infinite loop.
#[cfg(unix)]
#[test]
fn the_hard_cap_is_three_rounds_and_then_it_reports() {
    let _serial = serial();
    let dir = fixture(BROKEN);
    let mut cfg = close_core::repair::RepairConfig::new(dir.path(), "cargo test -q", "make it pass");
    cfg.max_rounds = 3;
    cfg.timeout = std::time::Duration::from_secs(300);

    let names = ["attempt_one", "attempt_two", "attempt_three"];
    let mut calls = 0usize;
    let outcome = close_core::repair::run(&cfg, |_prompt| {
        let name = names[calls.min(2)];
        calls += 1;
        let body = format!(
            "pub fn add(a: i32, b: i32) -> i32 {{\n    a - b\n}}\n\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn {name}() {{\n        assert_eq!(super::add(2, 3), 5);\n    }}\n}}\n"
        );
        Ok(fenced("src/lib.rs", &body))
    })
    .expect("loop");

    match outcome {
        close_core::repair::RepairOutcome::GaveUp { rounds, reason, ref log } => {
            assert_eq!(rounds, 3, "hard cap");
            assert!(reason.contains("3 rounds"), "{reason}");
            assert_eq!(log.len(), 3);
        }
        other => panic!("expected GaveUp after 3, got {other:?}"),
    }
    assert_eq!(calls, 3, "never a fourth model call");
}

/// A failure that points at no source file must stop immediately: guessing
/// would spend rounds on nothing.
#[test]
fn a_failure_without_a_file_stops_immediately() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = close_core::repair::RepairConfig::new(
        dir.path(),
        "sh -c 'echo \"cannot link: missing libfoo\" >&2; exit 1'",
        "whatever",
    );
    cfg.max_rounds = 3;
    let mut calls = 0usize;
    let outcome = close_core::repair::run(&cfg, |_| {
        calls += 1;
        Ok(String::new())
    })
    .expect("loop");
    match outcome {
        close_core::repair::RepairOutcome::GaveUp { rounds, reason, .. } => {
            assert_eq!(rounds, 1);
            assert!(reason.contains("does not point at any source file"), "{reason}");
        }
        other => panic!("expected GaveUp, got {other:?}"),
    }
    assert_eq!(calls, 0, "no model call when there is nothing to fix");
}

/// post-review P0: `verify_cmd` is a model-supplied shell string. It used to
/// bypass the sandbox entirely — one tool call could reach the network.
#[test]
fn verify_cmd_runs_inside_the_sandbox() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("a.rs");
    std::fs::write(&file, "pub fn a() {}\n").expect("seed");
    let out = SmartApplyTool
        .run(ToolArgs::from(serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "pub fn a() {}",
            "new_text": "pub fn a() -> i32 { 1 }",
            "verify_cmd": "curl -s -m 3 https://example.com"
        })))
        .expect("tool");
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    let verify = v["verify_output"].as_str().unwrap_or("");
    assert!(
        !verify.contains("Example Domain"),
        "the verify command must run under the sandbox (no network): {verify}"
    );
}

#[test]
fn the_gate_accepts_a_corrected_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("ok.rs");
    std::fs::write(&file, BROKEN).expect("seed");
    let out = SmartApplyTool
        .run(ToolArgs::from(serde_json::json!({
            "path": file.to_string_lossy(),
            "old_text": "a - b",
            "new_text": "a + b"
        })))
        .expect("tool");
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(v["ok"], true, "{v}");
    assert!(std::fs::read_to_string(Path::new(&file)).unwrap().contains("a + b"));
}
