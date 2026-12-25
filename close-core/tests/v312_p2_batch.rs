//! v3.1.2 (P2 batch) — regression tests for audited P2 findings P2-1..25.
//!
//! Each test fails on the 8867bb9 main baseline for the stated reason and
//! passes on the fix. No test here relaxes an assertion.

use std::path::{Path, PathBuf};

use close_core::agent::{same_file, TurnEvidence};
use close_core::exec_policy::{has_command_substitution, Policy};
use close_core::journal::FileChange as JournalChange;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("close_v312_p2_{}_{}", std::process::id(), tag));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ── P2-1: same_file compared only the shorter trailing tail ────────────────
#[test]
fn p2_1_same_file_does_not_equate_a_nested_file_with_a_root_file_of_the_same_name() {
    assert!(!same_file("src/a.py", "a.py"), "src/a.py and a.py are two different files");
    assert!(!same_file("/w/src/a.py", "a.py"), "the relative a.py is <root>/a.py, not <root>/src/a.py");
    // The spellings that DO name the same file still match.
    assert!(same_file("src/a.py", "./src/a.py"));
    assert!(same_file("/w/src/a.py", "src/a.py"));
    assert!(same_file("C:\\work\\a.rs", "work/a.rs"));
    assert!(same_file("/w/src/a.py", "/w/src/a.py"));
    assert!(!same_file("/w/src/a.py", "/w/src/b.py"));
}

#[test]
fn p2_1_reading_another_file_with_the_same_name_does_not_satisfy_read_back() {
    let mut e = TurnEvidence::new();
    e.record_journal(
        "write_file",
        &[JournalChange {
            path: PathBuf::from("/w/src/a.py"),
            kind: "created".to_string(),
            backup_path: None,
            backup_status: "new_file".to_string(),
            ..Default::default()
        }],
    );
    // The model reads <cwd>/a.py, a different file from the one it wrote.
    e.record_read_back("a.py");
    assert!(
        e.as_evidence().verified_reads.is_empty(),
        "a read of a different same-named file was accepted as read-back evidence: {:?}",
        e.as_evidence().verified_reads
    );
    assert!(!e.has_verification());
}

// ── P2-9: redact_secrets byte short-circuit skipped upper-case SK/keys ─────
#[test]
fn p2_9_uppercase_sk_key_with_digits_is_redacted() {
    let out = close_core::journal::redact_secrets("key SK-123456789012345678 end");
    assert!(
        !out.contains("123456789012345678"),
        "the SK- key was returned verbatim: {out}"
    );
    assert!(out.contains("REDACTED"), "{out}");
    let xoxb = close_core::journal::redact_secrets("xoxb-1234567890123456789012");
    assert!(!xoxb.contains("1234567890123456789012"), "xoxb token leaked: {xoxb}");
}

// ── P2-13: Windows helper interpolated paths raw ───────────────────────────
#[test]
fn p2_13_windows_helper_escapes_percent_and_bang_in_paths() {
    use close_core::update::{script_cmd, InstallPlan, PackageKind};
    let dir = tmp("p2_13");
    let install = dir.join("50%TEMP%!x").join("Close Agent");
    let plan = InstallPlan {
        kind: PackageKind::PortableZip,
        install_root: install.clone(),
        staged: dir.join("stage").join("50%!staged"),
        version: "3.1.2".into(),
        old_version: "3.1.1".into(),
        pid: 4242,
        log: dir.join("50%!log").join("install.log"),
        boot_marker: dir.join("boot-ok-3.1.2"),
        failed_marker: dir.join("failed-3.1.2"),
        boot_timeout: 60,
    };
    let s = script_cmd(&plan);
    assert!(s.contains("50%%TEMP%%"), "a % in the install path was left raw for cmd to expand:\n{s}");
    assert!(s.contains("50%%!staged") || s.contains("50%%^!staged"), "staged path not escaped:\n{s}");
    assert!(!s.contains("enabledelayedexpansion"), "delayed expansion eats ! in paths:\n{s}");
    assert!(!s.contains("50%TEMP%"), "raw %TEMP% survived:\n{s}");
}

// ── P2-17: config temp file created 0644 and renamed over a 0600 file ──────
#[cfg(unix)]
#[test]
fn p2_17_config_save_keeps_owner_only_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("p2_17");
    let path = dir.join("config.toml");
    let mut cfg = close_core::config::Config::default();
    cfg.save_plaintext(&path).expect("first save");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    cfg.save_plaintext(&path).expect("second save");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "saving the config widened its permissions to {mode:o}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ── P2-18: endpoint window stayed valid after the profile changed models ───
#[test]
fn p2_18_endpoint_window_is_not_applied_to_a_different_model() {
    use close_core::config::{
        Config, ContextWindowSource, ModelConfig, ModelProfile, ReasoningEffort, ReasoningMode,
    };
    use close_core::providers::discovery::ModelEntry;
    let mk = || {
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig {
            active_profile: Some("local".into()),
            ..Default::default()
        });
        cfg.profiles.push(ModelProfile {
            name: "local".into(),
            vendor: "custom".into(),
            base_url: "http://127.0.0.1:8084/v1".into(),
            api_key: String::new(),
            api_key_ref: None,
            model: "model-a".into(),
            vision: false,
            reasoning: ReasoningMode::Auto,
            effort: ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: "openai".into(), ..Default::default() });
        cfg
    };
    let entry = |id: &str| ModelEntry {
        id: id.into(),
        display_name: String::new(),
        context_window: 40_960,
        vision: false,
        source: "endpoint".into(),
        window_source: "endpoint".into(),
    };

    let mut cfg = mk();
    assert_eq!(cfg.apply_discovered_windows("http://127.0.0.1:8084/v1", &[entry("model-a")]), 1);
    assert_eq!(
        cfg.context_window_with_source(),
        (40_960, ContextWindowSource::Endpoint),
        "the discovered window applies to the model it was discovered for"
    );
    // Same profile, now pointed at a different model.
    cfg.profiles[0].model = "model-b".into();
    let (window, source) = cfg.context_window_with_source();
    assert_ne!(source, ContextWindowSource::Endpoint, "the old model's endpoint window leaked to model-b");
    assert_eq!(window, 32_768, "model-b must fall through to the name table / default");
    cfg.profiles[0].context_window = 1_000_000;
    assert_eq!(
        cfg.context_window_with_source().0,
        1_000_000,
        "the old model's endpoint ceiling clamps the new model's user value"
    );
    // Back to model-a: the recorded discovery applies again.
    cfg.profiles[0].model = "model-a".into();
    cfg.profiles[0].context_window = 0;
    assert_eq!(cfg.context_window_with_source(), (40_960, ContextWindowSource::Endpoint));
}

// ── P2-21: backslash inside single quotes swallowed the closing quote ──────
#[test]
fn p2_21_command_substitution_after_a_single_quoted_backslash_is_detected() {
    assert!(
        has_command_substitution(r"echo 'a\'$(rm -rf /)"),
        "a backslash inside single quotes is literal; the $() is a real substitution"
    );
    assert!(has_command_substitution(r"echo 'a'$(rm -rf /)"));
    assert!(!has_command_substitution(r"echo 'a$(rm -rf /)'"), "a single-quoted $() does not run");
    assert!(!has_command_substitution(r"echo a\$(x)"), "an escaped $ does not run");
}

// ── P2-22: 2>&1 recorded as file redirect target "&1" ──────────────────────
#[test]
fn p2_22_fd_duplication_is_not_a_file_redirect_and_ls_stays_read_only() {
    let segs = Policy::default().decide("ls 2>&1").expect("parse");
    assert_eq!(segs.len(), 1);
    assert!(
        segs[0].redirects.is_empty(),
        "2>&1 is a descriptor duplication, not a file redirect: {:?}",
        segs[0].redirects
    );
    assert!(segs[0].args.is_empty(), "the &1 target must not become an argument: {:?}", segs[0].args);
    assert!(
        close_core::safety::shell_is_read_only("ls 2>&1"),
        "ls 2>&1 writes no file; it must stay a read-only command"
    );
    let real = Policy::default().decide("ls > /tmp/out.txt 2>&1").expect("parse");
    assert_eq!(real[0].redirects.len(), 1, "a real file redirect is still recorded");
    assert_eq!(real[0].redirects[0].target, "/tmp/out.txt");
}

#[allow(dead_code)]
fn _uses_path(_p: &Path) {}
