use super::*;

fn p(mode: SandboxMode) -> Policy {
    Policy::new(mode, std::env::temp_dir().join("close_sandbox_test_ws"))
}

fn ws_policy() -> (tempfile::TempDir, Policy) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    (dir, policy)
}
/// v3.0.6 (P2): a function definition used to be skipped whole, so a body
/// written on the same line was never screened at all.
#[cfg(unix)]
#[test]
fn a_function_body_on_one_line_is_screened() {
    let (_dir, policy) = ws_policy();
    let err = screen_shell_script("f() { rm -rf /etc/close-escape; }", &policy)
        .expect_err("the body runs the same commands as a plain line");
    assert!(
        err.contains("outside the workspace") || err.contains("rm"),
        "{err}"
    );
    assert!(
        screen_shell_script("f() { echo hi; }", &policy).is_ok(),
        "a harmless body must still be allowed"
    );
    // A for-header still holds no command of its own.
    assert!(screen_shell_script("for f in a b; do echo $f; done", &policy).is_ok());
}

/// v3.0.6 (P1): only the FIRST redirection target used to be checked, and
/// the shell opens the LAST one for stdout -- so the file the policy never
/// looked at is exactly the one that gets written.
#[test]
fn every_redirection_target_is_screened_not_just_the_first() {
    let (_dir, policy) = ws_policy();
    let outside = if cfg!(windows) {
        "C:/Windows/Temp/close-escape.txt".to_string()
    } else {
        "/etc/close-escape.txt".to_string()
    };
    let script = format!("echo hi > ok.txt > {outside}");
    let err = screen_shell_script(&script, &policy)
        .expect_err("the second target is the one that gets written");
    assert!(err.contains("redirection"), "{err}");
    // A single in-workspace target is still fine.
    assert!(screen_shell_script("echo hi > ok.txt", &policy).is_ok());
}

#[test]
fn arithmetic_expansion_is_not_misread_as_a_nested_command() {
    let (_dir, policy) = ws_policy();
    // $((i+1)) is arithmetic, not a command substitution of "(i+1)".
    assert!(
        screen_shell_script(
            "i=0; while [ $i -lt 60000 ]; do echo 'line'; i=$((i+1)); done",
            &policy
        )
        .is_ok(),
        "arithmetic expansion must be screened as an expression"
    );
    // A real command substitution nested inside arithmetic still runs and
    // must still be screened.
    let err = screen_shell_script("echo $(( $(rm -rf /etc/close-escape) ))", &policy)
        .expect_err("nested command substitution must be screened");
    assert!(
        err.contains("outside the workspace") || err.contains("rm"),
        "{err}"
    );
}

#[test]
fn unknown_mode_falls_back_to_workspace_not_danger() {
    assert_eq!(SandboxMode::parse(""), SandboxMode::Workspace);
    assert_eq!(SandboxMode::parse("typo"), SandboxMode::Workspace);
    assert_eq!(SandboxMode::parse("DANGER"), SandboxMode::Danger);
    assert_eq!(SandboxMode::parse("read-only"), SandboxMode::ReadOnly);
}

#[test]
fn workspace_mode_refuses_outside_writes_but_allows_the_tree() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    assert!(policy.check_write(&ws.join("src/main.rs")).is_ok());
    assert!(policy.check_write(Path::new("/etc/hosts")).is_err());
    let base = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .unwrap()
        .to_path_buf();
    assert!(policy
        .check_write(&base.join(".ssh/authorized_keys"))
        .is_err());
}

#[test]
fn path_traversal_cannot_escape_the_workspace() {
    let base = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .unwrap()
        .to_path_buf();
    let ws = base.join(format!(".close_sandbox_ws_{}", std::process::id()));
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    let escaped = ws.join("../outside.txt");
    let denied = policy.check_write(&escaped);
    let _ = std::fs::remove_dir_all(&ws);
    assert!(
        denied.is_err(),
        "traversal escaped the workspace: {denied:?}"
    );
}

#[test]
fn read_only_refuses_even_inside_the_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::ReadOnly, &ws);
    assert!(policy.check_write(&ws.join("a.txt")).is_err());
}

#[test]
fn the_close_data_dir_is_protected_in_every_mode_but_danger() {
    let root = crate::journal::data_root();
    let db = root.join("close.db");
    assert!(p(SandboxMode::Workspace).check_read(&db).is_err());
    assert!(p(SandboxMode::Workspace).check_write(&db).is_err());
    assert!(p(SandboxMode::Danger).check_read(&db).is_ok());
    assert!(p(SandboxMode::Workspace)
        .check_read(&root.join("attachments/notes.txt"))
        .is_ok());
}

#[test]
fn capability_matches_the_working_backend() {
    // v3.2: the default build wraps children with the host backend. On
    // macOS that must be the Seatbelt kernel profile; on every platform
    // the reported capability has to agree with the live probe.
    let described = provider_description();
    assert_eq!(
        capability() == Capability::Kernel,
        described.is_some(),
        "capability must be kernel iff a backend description exists"
    );
    assert_eq!(enforces(), capability().kernel_isolation());
    assert_eq!(
        capability().as_str(),
        if enforces() { "kernel" } else { "policy-only" }
    );
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            capability(),
            Capability::Kernel,
            "macOS default build is kernel-confined"
        );
        let d = described.expect("seatbelt description");
        assert_eq!(d.runner.as_str(), "seatbelt");
        assert_eq!(d.enforcement.as_str(), "full");
    }
}

#[test]
fn the_kernel_layer_stays_text_only() {
    // History: 1.1.4 deleted a macOS-only helper that spawned every child
    // under a profile, so the product meant two different things per
    // platform. The layer is back, but as PURE TEXT: this module asks for a
    // profile and validates it, and never starts the helper. The caller
    // decides whether a child runs under a profile (and can test the same
    // code on every platform), so the guard now pins the boundary at
    // "no spawn", not at "no profile".
    // Scan every file of the split module: a later edit must not sneak the
    // helper binary or argv building into any of the children either.
    let sources = [
        include_str!("mod.rs"),
        include_str!("policy.rs"),
        include_str!("shell_screen.rs"),
        include_str!("exec.rs"),
    ];
    // Built at runtime on purpose: a literal needle would also appear in
    // this test's own source, and include_str reads the file back.
    let helper_path = format!("/usr/bin/{}", concat!("sandbox", "-exec"));
    let argv_builder = concat!("command", "_argv(");
    for src in sources {
        assert!(
            !src.contains(&helper_path),
            "this module must not address the helper binary; the caller does that"
        );
        assert!(
            !src.contains(argv_builder),
            "argv building belongs to the caller, not to the policy module"
        );
    }
}

#[test]
fn workspace_mode_refuses_a_program_outside_the_allowlist() {
    let (_d, policy) = ws_policy();
    let err = command(&policy, "ffmpeg", &[])
        .err()
        .expect("a program outside the allowlist must be refused")
        .to_string();
    assert!(err.contains("not in the program allowlist"), "{err}");
    assert!(err.contains("danger"), "the opt-out must be named: {err}");
    let net = command(&policy, "curl", &[])
        .err()
        .expect("a network program must be refused")
        .to_string();
    assert!(net.contains("network program"), "{net}");
}

#[test]
fn read_only_mode_starts_no_child_process() {
    let (_d, policy) = ws_policy();
    let ro = Policy::new(SandboxMode::ReadOnly, policy.workspace());
    let err = command(&ro, "git", &["status".to_string()])
        .err()
        .expect("read-only must not spawn")
        .to_string();
    assert!(err.contains("does not start child processes"), "{err}");
}

#[test]
fn danger_mode_keeps_the_explicit_opt_out() {
    let (_d, policy) = ws_policy();
    let danger = Policy::new(SandboxMode::Danger, policy.workspace());
    assert!(command(&danger, "curl", &[]).is_ok());
}

#[test]
fn a_shell_string_with_a_forbidden_head_is_refused() {
    let (_d, policy) = ws_policy();
    let err = command(
        &policy,
        "sh",
        &["-c".to_string(), "sudo rm -rf /".to_string()],
    )
    .err()
    .expect("sudo must be refused")
    .to_string();
    assert!(err.contains("not allowed"), "{err}");
}

#[test]
fn a_substitution_is_screened_rather_than_waved_through() {
    let (_d, policy) = ws_policy();
    // The inner command is screened with the same rules as the outer one.
    for script in ["echo $(rm -rf /)", "echo `rm -rf /`"] {
        let err = command(&policy, "sh", &["-c".to_string(), script.to_string()])
            .err()
            .unwrap_or_else(|| panic!("{script} must be refused"))
            .to_string();
        assert!(
            err.contains("outside the workspace") || err.contains("may not touch"),
            "{script}: {err}"
        );
    }
    // Unbalanced substitution cannot be screened at all, so it is refused.
    let err = command(&policy, "sh", &["-c".to_string(), "echo $(id".to_string()])
        .err()
        .expect("an unbalanced substitution must be refused")
        .to_string();
    assert!(err.contains("unbalanced"), "{err}");
}

#[test]
fn an_absolute_redirect_is_refused() {
    let (_d, policy) = ws_policy();
    let err = command(
        &policy,
        "sh",
        &["-c".to_string(), "echo x > /etc/passwd".to_string()],
    )
    .err()
    .expect("absolute redirect must be refused")
    .to_string();
    assert!(err.contains("redirection to"), "{err}");
    assert!(err.contains("outside the workspace"), "{err}");
}

#[test]
fn a_plain_command_is_accepted_and_runs_in_the_workspace() {
    let (_d, policy) = ws_policy();
    // The platform's own shell: on Windows `sh` is Git's MSYS bash, which
    // cannot start under the restricted token.
    #[cfg(not(windows))]
    let mut c = command(&policy, "sh", &["-c".to_string(), "pwd".to_string()])
        .expect("a plain command must be allowed");
    #[cfg(windows)]
    let mut c = command(&policy, "cmd.exe", &["/C".to_string(), "cd".to_string()])
        .expect("a plain command must be allowed");
    c.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = c.output().expect("spawn");
    assert!(out.status.success(), "{out:?}");
    let printed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let got = Path::new(&printed)
        .canonicalize()
        .expect("canonicalize pwd");
    let want = policy.workspace().canonicalize().expect("canonicalize ws");
    assert_eq!(
        got, want,
        "a child must start in the workspace, not the app cwd"
    );
}

#[test]
fn the_child_environment_drops_secrets_and_keeps_the_toolchain() {
    let vars = vec![
        ("PATH".into(), "/bin".into()),
        ("CARGO_HOME".into(), "/cargo".into()),
        ("OPENAI_API_KEY".into(), "sk-live".into()),
        ("AWS_SECRET_ACCESS_KEY".into(), "x".into()),
        ("RANDOM_THING".into(), "y".into()),
    ];
    let out = filtered_env(vars.into_iter());
    let names: Vec<String> = out
        .iter()
        .map(|(k, _)| k.to_string_lossy().to_string())
        .collect();
    assert!(names.contains(&"PATH".to_string()), "{names:?}");
    assert!(names.contains(&"CARGO_HOME".to_string()), "{names:?}");
    assert!(!names.contains(&"OPENAI_API_KEY".to_string()), "{names:?}");
    assert!(
        !names.contains(&"AWS_SECRET_ACCESS_KEY".to_string()),
        "{names:?}"
    );
    assert!(!names.contains(&"RANDOM_THING".to_string()), "{names:?}");
}

#[test]
fn the_allowlist_covers_the_toolchain_and_excludes_shell_weapons() {
    for name in [
        "sh", "git", "cargo", "python3", "patch", "npm", "ls", "cat", "rm", "find",
    ] {
        assert!(
            ALLOWED_PROGRAMS.contains(&name),
            "{name} must be allowlisted"
        );
    }
    for name in ["sudo", "shutdown", "dd", "pkexec"] {
        assert!(
            !ALLOWED_PROGRAMS.contains(&name),
            "{name} must not be allowlisted"
        );
        assert!(
            FORBIDDEN_PROGRAMS.contains(&name),
            "{name} must be forbidden"
        );
    }
    for name in ["curl", "wget", "nc", "ssh"] {
        assert!(
            NETWORK_PROGRAMS.contains(&name),
            "{name} must be a network program"
        );
        assert!(
            !ALLOWED_PROGRAMS.contains(&name),
            "{name} must not be allowlisted"
        );
    }
}

#[test]
fn a_two_level_nested_shell_is_screened_or_refused_for_the_right_reason() {
    let (_d, policy) = ws_policy();
    assert!(
        command(
            &policy,
            "sh",
            &["-c".to_string(), "sh -c 'ls -la'".to_string()]
        )
        .is_ok(),
        "a two-level nested script with an allowlisted command must run"
    );
    let err = command(
        &policy,
        "sh",
        &["-c".to_string(), "sh -c 'rm -rf /'".to_string()],
    )
    .err()
    .expect("the inner dangerous command must be refused")
    .to_string();
    assert!(
        err.contains("outside the workspace") || err.contains("may not touch"),
        "the refusal must name the path, not the program: {err}"
    );
    let deep = "sh -c \"sh -c 'sh -c \\\"ls -la\\\"'\"";
    match command(&policy, "sh", &["-c".to_string(), deep.to_string()]) {
        Ok(_) => {}
        Err(e) => {
            let msg = e.to_string();
            assert!(
                msg.contains("deeper than this screen"),
                "a deep nest must say why it is refused, not blame a program: {msg}"
            );
        }
    }
}

#[test]
fn a_stderr_redirect_inside_a_nested_shell_is_allowed() {
    let (_d, policy) = ws_policy();
    let script = "sh -c 'echo \"cannot link: missing libfoo\" >&2; exit 1'";
    let got = command(&policy, "sh", &["-c".to_string(), script.to_string()]);
    assert!(
        got.is_ok(),
        "a stderr redirect must be allowed, got: {:?}",
        got.err().map(|e| e.to_string())
    );
}

#[test]
fn a_truncated_pre_image_says_what_it_missed() {
    let guard = SpawnGuard {
        files_seen: 2,
        protected: 2,
        unprotected: Vec::new(),
        truncated: true,
        skipped: false,
    };
    let note = guard
        .note()
        .expect("a truncated snapshot must explain itself");
    assert!(note.contains("NOT traversed"), "{note}");
    assert!(note.contains("NOT restorable"), "{note}");
    let clean = SpawnGuard {
        files_seen: 2,
        protected: 2,
        unprotected: Vec::new(),
        truncated: false,
        skipped: false,
    };
    assert!(clean.note().is_none(), "a complete snapshot needs no note");
    let skipped = SpawnGuard {
        skipped: true,
        ..Default::default()
    };
    assert!(skipped.note().is_none(), "a skipped snapshot says nothing");
}

#[test]
fn a_quoted_redirect_cannot_smuggle_a_second_command() {
    let (_d, policy) = ws_policy();
    // Review finding: the redirect stripper used to eat the closing quote,
    // so the separator after it stopped splitting and everything past it
    // went unscreened.
    for script in [
        "echo \"x > out.txt\" ; rm -rf /",
        "echo \"x > out.txt\" && touch /etc/pwn",
    ] {
        let err = command(&policy, "sh", &["-c".to_string(), script.to_string()])
            .err()
            .unwrap_or_else(|| panic!("{script} must be refused"))
            .to_string();
        assert!(
            err.contains("outside the workspace") || err.contains("may not touch"),
            "{script}: {err}"
        );
    }
}

#[test]
fn a_nested_shell_cannot_hide_behind_the_outer_one() {
    let (_d, policy) = ws_policy();
    let script = "bash -c 'rm -rf /'";
    let err = command(&policy, "sh", &["-c".to_string(), script.to_string()])
        .err()
        .expect("a nested shell must be screened too")
        .to_string();
    assert!(
        err.contains("outside the workspace") || err.contains("may not touch"),
        "{err}"
    );
}

#[test]
fn a_relative_path_that_walks_up_is_outside_the_workspace() {
    // The workspace must live OUTSIDE the temp dir, or ../.. would still be
    // inside a policy root and "outside" would be untestable.
    let base = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .unwrap()
        .to_path_buf();
    let ws = base.join(format!(".close_walkup_ws_{}", std::process::id()));
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    for script in [
        "rm -rf ../..",
        "echo x >> ../victim.txt",
        "chmod 777 ../victim",
    ] {
        let err = command(&policy, "sh", &["-c".to_string(), script.to_string()])
            .err()
            .unwrap_or_else(|| panic!("{script} must be refused"))
            .to_string();
        assert!(
            err.contains("outside the workspace") || err.contains("redirection to"),
            "{script}: {err}"
        );
    }
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn a_quoted_target_with_spaces_cannot_smuggle_a_second_command() {
    let (_d, policy) = ws_policy();
    // Review N1: only the no-space form was closed. A quoted path with a
    // space inside ("my file.txt", "Application Support") reopened the same
    // hole because the target scan stopped at the first space.
    for script in [
        "echo x > \"my file.txt\" ; rm -rf /",
        "echo x > \"my file.txt\" && touch /etc/pwn",
        "echo x > 'my file.txt' ; rm -rf /",
        "echo x > \"my file.txt\" | rm -rf /",
    ] {
        let err = command(&policy, "sh", &["-c".to_string(), script.to_string()])
            .err()
            .unwrap_or_else(|| panic!("{script} must be refused"))
            .to_string();
        assert!(
            err.contains("outside the workspace") || err.contains("may not touch"),
            "{script}: {err}"
        );
    }
    // And the same shape with a target INSIDE the workspace must pass.
    let ok = command(
        &policy,
        "sh",
        &["-c".to_string(), "echo x > \"a b.txt\"".to_string()],
    );
    assert!(ok.is_ok(), "a quoted in-workspace target must be allowed");
}

#[test]
fn cd_inside_the_workspace_keeps_relative_paths_allowed() {
    // Review N2: `cd sub && rm -rf ../build` stays inside the workspace, but
    // resolving against the root only made it a false rejection.
    let base = std::env::current_exe()
        .expect("current_exe")
        .parent()
        .unwrap()
        .to_path_buf();
    let ws = base.join(format!(".close_cd_ws_{}", std::process::id()));
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    std::fs::create_dir_all(ws.join("build")).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    assert!(
        command(
            &policy,
            "sh",
            &["-c".to_string(), "cd sub && rm -rf ../build".to_string()]
        )
        .is_ok(),
        "a path that stays inside the workspace must be allowed"
    );
    let err = command(
        &policy,
        "sh",
        &["-c".to_string(), "cd sub && rm -rf ../../etc".to_string()],
    )
    .err()
    .expect("walking out of the workspace must be refused")
    .to_string();
    assert!(err.contains("outside the workspace"), "{err}");
    let err = command(&policy, "sh", &["-c".to_string(), "cd ..".to_string()])
        .err()
        .expect("cd out of the workspace must be refused")
        .to_string();
    assert!(err.contains("leaves the workspace"), "{err}");
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn dev_null_is_not_a_write_target() {
    // Review N3: check_write exempts /dev/null, the redirect screen did not.
    let (_d, policy) = ws_policy();
    assert!(
        command(
            &policy,
            "sh",
            &["-c".to_string(), "echo hi > /dev/null".to_string()]
        )
        .is_ok(),
        "redirecting to /dev/null must be allowed"
    );
    assert!(
        command(
            &policy,
            "sh",
            &["-c".to_string(), "cargo test 2>/dev/null".to_string()]
        )
        .is_ok(),
        "2>/dev/null must be allowed"
    );
}

#[test]
fn command_substitution_inside_single_quotes_is_not_expanded() {
    // Review N6: the shell does not expand inside single quotes, so a literal
    // $(usd) must not be screened as a command.
    let (_d, policy) = ws_policy();
    assert!(
        command(
            &policy,
            "sh",
            &["-c".to_string(), "echo 'price $(usd) is 5'".to_string()]
        )
        .is_ok(),
        "a single-quoted substitution is literal text"
    );
}

#[test]
fn a_heredoc_is_refused_with_a_clear_reason() {
    // Review N4: the body used to be parsed as commands and refused with
    // "'hello' is not in the program allowlist". Say what is wrong instead.
    let (_d, policy) = ws_policy();
    let err = command(
        &policy,
        "sh",
        &["-c".to_string(), "cat <<EOF\nhello\nEOF".to_string()],
    )
    .err()
    .expect("a heredoc must be refused")
    .to_string();
    assert!(err.contains("heredoc"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_mutating_command_cannot_be_aimed_outside_the_workspace() {
    let (_d, policy) = ws_policy();
    let err = command(
        &policy,
        "sh",
        &[
            "-c".to_string(),
            "rm -rf $HOME/.close_sandbox_probe".to_string(),
        ],
    )
    .err()
    .expect("a mutating command outside the workspace must be refused")
    .to_string();
    assert!(err.contains("outside the workspace"), "{err}");
}

#[test]
fn a_command_cannot_reach_close_own_data_dir() {
    let (_d, policy) = ws_policy();
    let err = command(
        &policy,
        "sh",
        &[
            "-c".to_string(),
            "cat $HOME/.local/share/close/close.db".to_string(),
        ],
    )
    .err()
    .expect("the data dir must be off-limits to commands")
    .to_string();
    assert!(err.contains("off-limits"), "{err}");
}

#[test]
fn a_program_is_judged_by_its_basename_on_every_separator() {
    assert_eq!(program_basename("/usr/bin/git"), "git");
    assert_eq!(program_basename(r"C:\Windows\System32\cmd.exe"), "cmd.exe");
    assert_eq!(program_basename("python3"), "python3");
}

#[test]
fn the_snapshot_skips_build_and_vcs_trees() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("target")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("target/junk.bin"), "x").unwrap();
    std::fs::write(root.join("node_modules/pkg/i.js"), "x").unwrap();
    let (files, truncated) = collect_workspace_files(root, 1000);
    // Windows spells the separator "\\": compare one spelling on every host.
    let names: Vec<String> = files
        .iter()
        .map(|f| {
            f.strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert!(names.contains(&"src/main.rs".to_string()), "{names:?}");
    assert!(!names.iter().any(|n| n.starts_with("target")), "{names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with("node_modules")),
        "{names:?}"
    );
    assert!(!truncated);
}

// ------------------------------------------------- kernel profile layer ---

#[test]
fn the_kernel_backend_is_available_exactly_when_its_probe_succeeds() {
    // v3.2: no feature flag decides this any more. The kernel backend is
    // compiled per target and available iff the runtime probe succeeds.
    assert_eq!(kernel_backend_available(), provider_host_available());
    assert_eq!(kernel_backend_available(), provider_description().is_some());
    #[cfg(target_os = "macos")]
    {
        assert!(
            kernel_backend_available(),
            "macOS default build carries the seatbelt backend"
        );
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn non_macos_hosts_have_no_sbpl_profile_and_keep_the_in_process_gate() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    for mode in [SandboxMode::ReadOnly, SandboxMode::Workspace] {
        let policy = Policy::new(mode, &ws);
        // SBPL is the macOS profile dialect; other platforms express their
        // kernel confinement as wrapped argv / Landlock at command build.
        assert!(
            policy.profile_for(&ws).is_none(),
            "{mode:?}: SBPL text is macOS-only"
        );
        // ... and the in-process gate stays active in every mode.
        assert_eq!(
            policy.check_write(&ws.join("src/main.rs")).is_ok(),
            mode == SandboxMode::Workspace,
            "{mode:?}: the in-process gate must still decide writes"
        );
        assert!(policy.check_write(Path::new("/etc/hosts")).is_err());
    }
}

/// v3.2: the default macOS build carries a real kernel profile for both
/// confined tiers (no platform-native feature required); dangerous stays
/// unconfined by explicit opt-out.
#[cfg(target_os = "macos")]
#[test]
fn the_default_macos_build_has_a_kernel_profile() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    assert!(
        kernel_backend_available(),
        "default build must include seatbelt"
    );
    for mode in [SandboxMode::ReadOnly, SandboxMode::Workspace] {
        let policy = Policy::new(mode, &ws);
        let text = policy
            .profile_for(&ws)
            .unwrap_or_else(|| panic!("{mode:?}: default build must offer a kernel profile"));
        crate::sandbox_seatbelt::validate_profile(&text).expect("validated profile");
        assert_eq!(
            policy.check_write(&ws.join("src/main.rs")).is_ok(),
            mode == SandboxMode::Workspace,
            "{mode:?}: the path gate must keep deciding writes"
        );
    }
}

#[test]
fn an_empty_workspace_yields_no_profile() {
    let policy = Policy::new(SandboxMode::Workspace, std::env::temp_dir());
    assert!(
        policy.profile_for(Path::new("")).is_none(),
        "an unset workspace is a configuration bug, not a profile"
    );
    let ro = Policy::new(SandboxMode::ReadOnly, std::env::temp_dir());
    assert!(ro.profile_for(Path::new("")).is_none());
}

#[test]
fn the_danger_tier_yields_no_profile() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Danger, &ws);
    assert!(
        policy.profile_for(&ws).is_none(),
        "danger is the explicit opt-out and must stay unconfined"
    );
    assert!(policy.check_write(Path::new("/etc/hosts")).is_ok());
}

#[cfg(target_os = "macos")]
fn macos_workspace() -> (tempfile::TempDir, Policy) {
    // /tmp on purpose: the task forbids personal paths in tests, and the
    // default scratch roots already contain it, so a write allow for the
    // workspace has to be asserted structurally, not by side effect.
    let dir = tempfile::tempdir_in("/tmp").expect("tempdir in /tmp");
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::Workspace, &ws);
    (dir, policy)
}

#[cfg(target_os = "macos")]
#[test]
fn workspace_write_yields_a_profile_that_validates() {
    let (_d, policy) = macos_workspace();
    let ws = policy.workspace().to_path_buf();
    let text = policy
        .profile_for(&ws)
        .expect("macOS must offer a workspace-write profile");
    crate::sandbox_seatbelt::validate_profile(&text).expect("the handed-out profile must validate");
    assert!(text.contains("(deny default)"), "{text}");
    assert!(text.contains("(allow process-exec)"), "{text}");
    assert!(
        text.contains(&format!("(subpath \"{}\")", ws.display())),
        "the workspace must be a writable root in the profile:\n{text}"
    );
    assert!(
        crate::sandbox_seatbelt::allows_write(&text, &ws.join("src/main.rs")).unwrap(),
        "a workspace write must be allowed:\n{text}"
    );
    assert!(
        !crate::sandbox_seatbelt::allows_write(&text, Path::new("/etc/hosts")).unwrap(),
        "a write outside the workspace and scratch must be refused:\n{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn read_only_profile_contains_no_file_write_allow() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy::new(SandboxMode::ReadOnly, &ws);
    let text = policy
        .profile_for(&ws)
        .expect("read-only still needs a profile, or a child would run unconfined");
    crate::sandbox_seatbelt::validate_profile(&text).unwrap();
    for line in text.lines() {
        assert!(
            !(line.contains("(allow") && line.contains("file-write")),
            "a read-only profile must not contain a write allow: {line}"
        );
    }
    assert!(
        !crate::sandbox_seatbelt::allows_write(&text, &ws.join("x")).unwrap(),
        "{text}"
    );
    assert!(
        !crate::sandbox_seatbelt::allows_write(&text, Path::new("/tmp/x")).unwrap(),
        "even the scratch roots must not be writable in read-only:\n{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn every_macos_profile_denies_closes_own_data_directory() {
    let (_d, ws_policy) = macos_workspace();
    let ws = ws_policy.workspace().to_path_buf();
    let data = resolve(&crate::journal::data_root());
    assert!(!data.as_os_str().is_empty(), "the data dir must resolve");
    for mode in [SandboxMode::ReadOnly, SandboxMode::Workspace] {
        let policy = Policy::new(mode, &ws);
        let text = policy
            .profile_for(&ws)
            .unwrap_or_else(|| panic!("{mode:?} must have a profile"));
        let db = data.join("close.db");
        assert!(
            !crate::sandbox_seatbelt::allows_read(&text, &db).unwrap(),
            "{mode:?}: reading close.db must be denied by an explicit rule:\n{text}"
        );
        assert!(
            !crate::sandbox_seatbelt::allows_write(&text, &db).unwrap(),
            "{mode:?}: writing close.db must be denied by an explicit rule:\n{text}"
        );
        assert!(
            !crate::sandbox_seatbelt::allows_write(&text, &data.join("journal/t/x")).unwrap(),
            "{mode:?}: the undo journal must be denied:\n{text}"
        );
        assert!(
            !crate::sandbox_seatbelt::allows_write(&text, &data.join("trash/t/x")).unwrap(),
            "{mode:?}: the trash must be denied:\n{text}"
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_profile_never_weakens_the_in_process_data_dir_gate() {
    let (_d, policy) = macos_workspace();
    let root = crate::journal::data_root();
    assert!(
        policy.profile_for(policy.workspace()).is_some(),
        "the profile must exist for this test to mean anything"
    );
    assert!(policy.check_write(&root.join("close.db")).is_err());
    assert!(policy.check_read(&root.join("journal/t/backup")).is_err());
    // The existing guarantee, restated with a profile in play.
    assert!(policy
        .check_read(&root.join("attachments/notes.txt"))
        .is_ok());
}

#[test]
fn p1_11_combined_short_shell_flags_are_screened() {
    let (_d, policy) = ws_policy();
    for (prog, flag) in [
        ("bash", "-lc"),
        ("sh", "-ec"),
        ("zsh", "-ic"),
        ("bash", "-xc"),
    ] {
        let err = command(
            &policy,
            prog,
            &[
                flag.to_string(),
                "touch /etc/close_combined_probe".to_string(),
            ],
        )
        .err()
        .unwrap_or_else(|| panic!("{prog} {flag} must screen its script"))
        .to_string();
        assert!(
            err.contains("outside the workspace") || err.contains("may not touch"),
            "{prog} {flag}: {err}"
        );
    }
    assert!(
        command(&policy, "bash", &["-lc".to_string(), "pwd".to_string()]).is_ok(),
        "a benign -lc script must still run"
    );
    let nested = "bash -lc 'touch /etc/close_combined_probe'";
    let err = command(&policy, "sh", &["-c".to_string(), nested.to_string()])
        .err()
        .expect("a nested combined flag must be screened")
        .to_string();
    assert!(
        err.contains("outside the workspace") || err.contains("may not touch"),
        "{err}"
    );
}
