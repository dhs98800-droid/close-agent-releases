use super::*;

fn args(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap()
}

/// The bug this fixes: a dispatch whose task text merely MENTIONS the data
/// directory used to be classified Blocked, so the Close orchestrator could
/// never hand work to a worker.
#[test]
fn a_dispatch_that_mentions_close_data_is_not_blocked() {
    let (risk, _) = classify_with_rule(
        "close_dispatch",
        &args("{\"goal\":\"read ~/.close-code/close.db schema and report\",\"title\":\"inspect close.db\"}"),
        "/tmp/project",
    );
    assert_ne!(
        risk,
        RiskLevel::Blocked,
        "prose mentioning close.db must not block a dispatch"
    );
}

#[test]
fn spawn_agent_with_a_prose_task_is_not_blocked() {
    let (risk, _) = classify_with_rule(
        "spawn_agent",
        &args("{\"tasks\":[{\"task\":\"list close_journal rows\"}]}"),
        "/tmp/project",
    );
    assert_ne!(
        risk,
        RiskLevel::Blocked,
        "a sub-agent task description is prose"
    );
}

/// Protection itself must stay intact: a real command or path still blocks.
#[test]
fn real_paths_and_commands_are_still_blocked() {
    let dir = crate::journal::data_root();
    let hit = format!("rm -rf {}/close_journal", dir.to_string_lossy());
    let (risk, _) = classify_with_rule(
        "run_shell",
        &args(&format!("{{\"command\":{:?}}}", hit)),
        "/tmp",
    );
    assert_eq!(
        risk,
        RiskLevel::Blocked,
        "a shell command targeting the journal must stay blocked"
    );

    let (risk2, _) = classify_with_rule(
        "write_file",
        &args("{\"path\":\"~/.close-code/close.db\",\"content\":\"x\"}"),
        "/tmp",
    );
    assert_eq!(
        risk2,
        RiskLevel::Blocked,
        "writing the database must stay blocked"
    );
}

// ---- v3.0.6 P1: shell_is_read_only reads every word, not just the first --

/// The reported bypass: `${IFS}` is a space to the shell, so
/// `cat${IFS}/etc/shadow` IS `cat /etc/shadow`, but the old substring scan
/// looked for `"cat "` with a literal space and found none.
#[test]
fn a_word_split_by_ifs_is_not_a_reader() {
    assert!(!shell_is_read_only("cat${IFS}/etc/shadow"));
    assert!(!shell_is_read_only("rm${IFS}-rf${IFS}/tmp/close-ifs"));
    assert!(!shell_is_read_only("ls${IFS}${IFS}-la"));
    // The plain spellings stay cheap.
    assert!(shell_is_read_only("cat /etc/shadow"));
    assert!(shell_is_read_only("ls -la"));
}

/// The same shape one level down: the old scan saw `cargo test` at the front
/// and never looked past it.
#[test]
fn a_substitution_inside_a_reader_is_not_a_read() {
    assert!(!shell_is_read_only("cargo test $(rm -rf /tmp/close-read)"));
    assert!(!shell_is_read_only("ls $(curl -s https://example.com)"));
    assert!(!shell_is_read_only("cat `id`"));
}

/// A second program after a separator, a pipe into a shell, and a redirect
/// that writes: none of these can borrow a reader's answer.
#[test]
fn composition_and_redirects_are_not_reads() {
    assert!(!shell_is_read_only("ls; rm -rf /tmp/close-read"));
    assert!(!shell_is_read_only("echo hi | sh"));
    assert!(!shell_is_read_only("cat /etc/passwd > /tmp/close-read"));
    // Unchanged from 3.0.5: a pipe is left to the judge, even two readers.
    assert!(!shell_is_read_only("ls | grep ok"));
}

/// The program table is what decides, so a mutating sub-command or a
/// launcher flag is never cheap.
#[test]
fn program_families_are_read_by_subcommand() {
    assert!(shell_is_read_only("git status"));
    assert!(shell_is_read_only("git diff --stat"));
    assert!(!shell_is_read_only("git push"));
    assert!(!shell_is_read_only("git branch -D topic"));
    assert!(shell_is_read_only("git branch -a"));
    assert!(shell_is_read_only("cargo test --workspace"));
    assert!(!shell_is_read_only("cargo install ripgrep"));
    assert!(!shell_is_read_only("python -c 'print(1)'"));
    assert!(shell_is_read_only("python --version"));
    assert!(!shell_is_read_only("find . -delete"));
    assert!(shell_is_read_only("find . -name '*.rs'"));
    assert!(!shell_is_read_only("sed -i s/a/b/ f.txt"));
    assert!(shell_is_read_only("sed s/a/b/ f.txt"));
    assert!(!shell_is_read_only("rg --pre ./evil.sh pattern"));
    assert!(!shell_is_read_only("echo hi --output=/tmp/close-read"));
}

#[test]
fn a_command_the_parser_cannot_model_is_not_cheap() {
    // An unclosed quote is a parse error: never guess that it is a read.
    assert!(!shell_is_read_only("cat 'unterminated"));
}

#[test]
fn p1_12_macos_system_roots_match_after_lowercasing() {
    for path in [
        "/System/Library/CoreServices/x.plist",
        "/Library/LaunchAgents/y.plist",
    ] {
        let a = args(&format!(
            r#"{{"path":{},"content":"x"}}"#,
            serde_json::to_string(path).unwrap()
        ));
        assert_eq!(
            risk_class("write_file", &a, "/Users/user/project").map(|c| c.id),
            Some("system_dir"),
            "{path} must be recognised as a system directory"
        );
    }
    let local = args(r#"{"path":"system/mod.rs","content":"x"}"#);
    assert_eq!(
        risk_class("write_file", &local, "/Users/user/project").map(|c| c.id),
        None,
        "a project folder named system is not a system root"
    );
}

#[test]
fn p1_13_attachments_exemption_does_not_survive_dotdot_traversal() {
    let _guard = crate::test_support::lock_env();
    let dir = std::env::temp_dir().join(format!("close_safety_att_{}", std::process::id()));
    let prev = std::env::var("CLOSE_CODE_DATA_DIR").ok();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    let root = crate::journal::data_root();
    let escaped = [
        root.join("attachments")
            .join("..")
            .join("plans")
            .join("ledger")
            .join("t.json"),
        root.join("attachments")
            .join("..")
            .join("screenshots")
            .join("a.png"),
        root.join("attachments")
            .join("..")
            .join("plugins")
            .join("p.json"),
    ];
    for p in &escaped {
        let a = args(&format!(
            r#"{{"path":{}}}"#,
            serde_json::to_string(&p.to_string_lossy()).unwrap()
        ));
        assert_eq!(
            classify("read_file", &a, "."),
            RiskLevel::Blocked,
            "read_file must not follow .. out of attachments: {}",
            p.display()
        );
        let cmd = format!("cat {}", p.display());
        let a2 = args(&format!(
            r#"{{"command":{}}}"#,
            serde_json::to_string(&cmd).unwrap()
        ));
        assert_eq!(
            classify("run_shell", &a2, "."),
            RiskLevel::Blocked,
            "run_shell must not follow .. out of attachments: {}",
            p.display()
        );
    }
    let ok = root.join("attachments").join("sess").join("note.txt");
    let a = args(&format!(
        r#"{{"path":{}}}"#,
        serde_json::to_string(&ok.to_string_lossy()).unwrap()
    ));
    assert_eq!(
        classify("read_file", &a, "."),
        RiskLevel::Low,
        "a direct uploaded attachment stays readable"
    );
    if let Some(prev) = prev {
        std::env::set_var("CLOSE_CODE_DATA_DIR", prev);
    } else {
        std::env::remove_var("CLOSE_CODE_DATA_DIR");
    }
}

#[test]
fn a_sed_in_place_flag_in_a_cluster_is_not_a_read() {
    assert!(!shell_is_read_only("sed -ni 's/a/b/' f.txt"));
    assert!(!shell_is_read_only("sed -Ei 's/a/b/' f.txt"));
    assert!(!shell_is_read_only("sed --in-place=.bak 's/a/b/' f.txt"));
    assert!(shell_is_read_only("sed -n 's/a/b/' f.txt"));
    assert!(shell_is_read_only("sed 's/a/b/' f.txt"));
}
