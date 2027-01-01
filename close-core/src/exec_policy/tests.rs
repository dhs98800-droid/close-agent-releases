use super::*;

/// Decide with the built-in rules; every test that expects a parse to
/// succeed goes through here.
fn segs(command: &str) -> Vec<Segment> {
    Policy::builtin()
        .decide(command)
        .expect("command should parse")
}

fn one(command: &str) -> Segment {
    let mut all = segs(command);
    assert_eq!(
        all.len(),
        1,
        "expected exactly one segment from {command:?}"
    );
    all.remove(0)
}

// ---- parsing: separators ------------------------------------------------

#[test]
fn empty_command_has_no_segments() {
    assert!(segs("").is_empty());
}

#[test]
fn whitespace_only_command_has_no_segments() {
    assert!(segs("   \t  ").is_empty());
    assert!(segs("\n\n").is_empty());
}

#[test]
fn lone_separator_has_no_segments() {
    assert!(segs(";").is_empty());
    assert!(segs(" ;; ").is_empty());
}

#[test]
fn simple_command_program_and_args() {
    let segment = one("ls -la /tmp");
    assert_eq!(segment.program, "ls");
    assert_eq!(segment.args, vec!["-la", "/tmp"]);
}

#[test]
fn and_separator_splits() {
    let all = segs("cargo test && cargo build");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].program, "cargo");
    assert_eq!(all[0].args, vec!["test"]);
    assert_eq!(all[1].args, vec!["build"]);
}

#[test]
fn or_separator_splits() {
    let all = segs("cargo test || cargo build");
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].args, vec!["build"]);
}

#[test]
fn semicolon_splits() {
    let all = segs("cargo test; cargo build");
    assert_eq!(all.len(), 2);
}

#[test]
fn pipe_splits() {
    let all = segs("cargo test | grep ok");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].program, "cargo");
    assert_eq!(all[1].program, "grep");
}

#[test]
fn mixed_separators_split_every_command() {
    let all = segs("cargo test && cargo build; ls | grep x || echo none");
    assert_eq!(all.len(), 5);
    let programs: Vec<&str> = all.iter().map(|s| s.program.as_str()).collect();
    assert_eq!(programs, vec!["cargo", "cargo", "ls", "grep", "echo"]);
}

#[test]
fn newline_separates_commands() {
    let all = segs("cargo test\ncargo build");
    assert_eq!(all.len(), 2);
}

#[test]
fn trailing_semicolon_does_not_add_a_segment() {
    assert_eq!(segs("cargo test;").len(), 1);
}

// ---- parsing: quoting ---------------------------------------------------

#[test]
fn separator_inside_double_quotes_is_not_a_separator() {
    let segment = one("echo \"a;b && c | d\"");
    assert_eq!(segment.args, vec!["a;b && c | d"]);
}

#[test]
fn separator_inside_single_quotes_is_not_a_separator() {
    let segment = one("echo 'a;b && c'");
    assert_eq!(segment.args, vec!["a;b && c"]);
}

#[test]
fn escaped_separator_is_not_a_separator() {
    let segment = one("echo a\\|b");
    assert_eq!(segment.args, vec!["a|b"]);
}

#[test]
fn escaped_space_stays_in_one_argument() {
    let segment = one("echo a\\ b");
    assert_eq!(segment.args, vec!["a b"]);
}

#[test]
fn empty_quoted_word_is_kept_as_an_argument() {
    let segment = one("cargo test \"\"");
    assert_eq!(segment.args, vec!["test", ""]);
}

#[test]
fn comment_tail_is_ignored() {
    let all = segs("cargo test # only the unit tests\ncargo build");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].args, vec!["test"]);
    assert_eq!(all[1].args, vec!["build"]);
}

// ---- parsing: env prefixes and wrappers --------------------------------

#[test]
fn env_prefix_is_stripped_and_recorded() {
    let segment = one("FOO=1 BAR=2 cargo test");
    assert_eq!(segment.program, "cargo");
    assert_eq!(segment.args, vec!["test"]);
    assert_eq!(segment.env, vec!["FOO=1", "BAR=2"]);
    assert!(segment.wrappers.is_empty());
}

#[test]
fn env_wrapper_is_unwrapped() {
    let segment = one("env FOO=1 cargo test");
    assert_eq!(segment.program, "cargo");
    assert_eq!(segment.env, vec!["FOO=1"]);
    assert_eq!(segment.wrappers, vec!["env"]);
    assert_eq!(segment.verdict, Verdict::Allow);
}

#[test]
fn sudo_wrapper_is_unwrapped_with_its_options() {
    // "-u" takes a value, so "root" must be swallowed, not read as the
    // program.
    let segment = one("sudo -u root rm -rf /tmp/policy-demo");
    assert_eq!(segment.program, "rm");
    assert_eq!(segment.args, vec!["-rf", "/tmp/policy-demo"]);
    assert_eq!(segment.wrappers, vec!["sudo"]);
    assert_eq!(segment.verdict, Verdict::Deny);
}

#[test]
fn time_wrapper_is_unwrapped() {
    let segment = one("time cargo test");
    assert_eq!(segment.program, "cargo");
    assert_eq!(segment.wrappers, vec!["time"]);
    assert_eq!(segment.verdict, Verdict::Allow);
}

#[test]
fn nested_wrappers_unwrap_to_the_inner_program() {
    let segment = one("sudo env BAR=2 cargo test");
    assert_eq!(segment.program, "cargo");
    assert_eq!(segment.args, vec!["test"]);
    assert_eq!(segment.env, vec!["BAR=2"]);
    assert_eq!(segment.wrappers, vec!["sudo", "env"]);
}

#[test]
fn absolute_program_path_is_kept_verbatim() {
    let segment = one("/usr/local/bin/cargo test");
    assert_eq!(segment.program, "/usr/local/bin/cargo");
    assert_eq!(segment.verdict, Verdict::Allow);
}

// ---- parsing: redirections ---------------------------------------------

#[test]
fn redirect_target_is_recorded() {
    let segment = one("echo hi > /tmp/policy-out.txt");
    assert_eq!(segment.args, vec!["hi"]);
    assert_eq!(segment.redirects.len(), 1);
    assert_eq!(segment.redirects[0].target, "/tmp/policy-out.txt");
    assert!(!segment.redirects[0].append);
}

#[test]
fn append_redirect_is_marked() {
    let segment = one("cargo test >> /tmp/policy-log.txt");
    assert_eq!(segment.redirects[0].target, "/tmp/policy-log.txt");
    assert!(segment.redirects[0].append);
}

#[test]
fn fd_redirect_keeps_target_out_of_args() {
    let segment = one("cargo test 2> /tmp/policy-err.txt");
    assert_eq!(segment.args, vec!["test"]);
    assert_eq!(segment.redirects[0].target, "/tmp/policy-err.txt");
}

#[test]
fn fd_duplication_is_not_a_file_redirect() {
    // v3.1.2 (P2-22): this test used to pin the BUG (target "&1" recorded
    // as a second redirect). `2>&1` duplicates a descriptor; only the real
    // file redirect `> /tmp/policy-out.txt` remains.
    let segment = one("cargo test > /tmp/policy-out.txt 2>&1");
    assert_eq!(segment.args, vec!["test"]);
    assert_eq!(segment.redirects.len(), 1);
    assert_eq!(segment.redirects[0].target, "/tmp/policy-out.txt");
}

#[test]
fn redirect_target_may_be_quoted() {
    let segment = one("echo hi > \"/tmp/policy out.txt\"");
    assert_eq!(segment.redirects[0].target, "/tmp/policy out.txt");
}

#[test]
fn input_redirect_is_not_an_argument() {
    let segment = one("cat < /tmp/policy-in.txt");
    assert_eq!(segment.program, "cat");
    assert!(segment.args.is_empty());
    assert!(segment.redirects.is_empty());
}

// ---- decisions ----------------------------------------------------------

#[test]
fn cargo_test_is_allowed() {
    let segment = one("cargo test --lib");
    assert_eq!(segment.verdict, Verdict::Allow);
    assert_eq!(segment.rule.as_deref(), Some("allow-cargo-test"));
}

#[test]
fn cargo_publish_asks() {
    let segment = one("cargo publish --dry-run");
    assert_eq!(segment.verdict, Verdict::Ask);
    assert_eq!(segment.rule.as_deref(), Some("ask-cargo-publish"));
}

#[test]
fn rm_rf_is_denied() {
    let segment = one("rm -rf /tmp/policy-demo");
    assert_eq!(segment.verdict, Verdict::Deny);
    assert_eq!(segment.rule.as_deref(), Some("deny-rm-recursive"));
    assert_eq!(segment.risk, Risk::Destructive);
}

#[test]
fn harmless_rm_asks() {
    let segment = one("rm /tmp/policy-demo.txt");
    assert_eq!(segment.verdict, Verdict::Ask);
    assert!(segment.rule.is_none());
    // Destructive risk even though no deny rule matched: the approval tier
    // is independent of the rule set.
    assert_eq!(segment.risk, Risk::Destructive);
}

#[test]
fn git_push_force_is_denied() {
    let segment = one("git push --force origin main");
    assert_eq!(segment.verdict, Verdict::Deny);
    assert_eq!(segment.rule.as_deref(), Some("deny-git-push-force"));
}

#[test]
fn git_push_without_force_asks() {
    let segment = one("git push origin main");
    assert_eq!(segment.verdict, Verdict::Ask);
    assert_eq!(segment.risk, Risk::NetworkOrExec);
}

#[test]
fn curl_is_denied() {
    let segment = one("curl https://example.com/x");
    assert_eq!(segment.verdict, Verdict::Deny);
    assert_eq!(segment.rule.as_deref(), Some("deny-curl"));
}

#[test]
fn one_dangerous_part_taints_the_whole_command() {
    let all = segs("cargo test && cargo build; rm -rf /tmp/policy-demo");
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].verdict, Verdict::Allow);
    assert_eq!(worst_verdict(&all), Verdict::Deny);
}

#[test]
fn unknown_program_asks_and_is_network_or_exec() {
    let segment = one("./some-new-binary --go");
    assert_eq!(segment.verdict, Verdict::Ask);
    assert!(segment.rule.is_none());
    assert_eq!(segment.risk, Risk::NetworkOrExec);
}

#[test]
fn wrappers_do_not_hide_the_rule_subject() {
    // The rule names the program that runs, so sudo must not defeat it.
    let segment = one("sudo -n curl https://example.com/x");
    assert_eq!(segment.program, "curl");
    assert_eq!(segment.verdict, Verdict::Deny);
}

// ---- risk classification ------------------------------------------------

#[test]
fn reader_is_classified_read_only() {
    assert_eq!(one("ls /tmp").risk, Risk::ReadOnly);
    assert_eq!(one("git status").risk, Risk::ReadOnly);
    assert_eq!(one("grep -r foo /tmp").risk, Risk::ReadOnly);
}

#[test]
fn mutator_is_classified_mutating() {
    assert_eq!(one("mkdir /tmp/policy-dir").risk, Risk::Mutating);
    assert_eq!(one("cp /tmp/a /tmp/b").risk, Risk::Mutating);
    assert_eq!(one("cargo build").risk, Risk::Mutating);
}

#[test]
fn destructive_program_is_classified_destructive() {
    assert_eq!(
        one("dd if=/dev/zero of=/tmp/x bs=1").risk,
        Risk::Destructive
    );
    assert_eq!(one("git clean -fdx").risk, Risk::Destructive);
    assert_eq!(one("git reset --hard HEAD").risk, Risk::Destructive);
}

#[test]
fn find_delete_is_destructive() {
    assert_eq!(one("find /tmp -name x -delete").risk, Risk::Destructive);
    assert_eq!(one("find /tmp -name x").risk, Risk::ReadOnly);
}

#[test]
fn escaping_to_exec_is_classified_network_or_exec() {
    assert_eq!(one("ssh host uptime").risk, Risk::NetworkOrExec);
    assert_eq!(one("bash -c true").risk, Risk::NetworkOrExec);
    assert_eq!(one("pip install requests").risk, Risk::NetworkOrExec);
}

#[test]
fn redirect_promotes_a_reader_to_mutating() {
    assert_eq!(one("cat /tmp/a").risk, Risk::ReadOnly);
    assert_eq!(one("cat /tmp/a > /tmp/b").risk, Risk::Mutating);
}

#[test]
fn risk_levels_order_by_approval_tier() {
    assert!(Risk::ReadOnly < Risk::Mutating);
    assert!(Risk::Mutating < Risk::NetworkOrExec);
    assert!(Risk::NetworkOrExec < Risk::Destructive);
}

// ---- rule semantics -----------------------------------------------------

#[test]
fn deny_beats_allow_for_the_same_segment() {
    let policy = Policy::new(vec![
        Rule::new("allow-git", Verdict::Allow, "git"),
        Rule::new("deny-force", Verdict::Deny, "git").with_args_any(&["--force*"]),
    ]);
    let segment = policy.decide("git push --force").expect("parse");
    assert_eq!(segment[0].verdict, Verdict::Deny);
    assert_eq!(segment[0].rule.as_deref(), Some("deny-force"));
}

#[test]
fn more_specific_allow_rule_wins() {
    let policy = Policy::new(vec![
        Rule::new("allow-git", Verdict::Allow, "git"),
        Rule::new("allow-git-push", Verdict::Allow, "git").with_args_prefix(&["push"]),
    ]);
    let segment = policy.decide("git push origin main").expect("parse");
    assert_eq!(segment[0].rule.as_deref(), Some("allow-git-push"));
}

#[test]
fn ask_rule_narrows_a_broader_allow() {
    let policy = Policy::new(vec![
        Rule::new("allow-cargo", Verdict::Allow, "cargo"),
        Rule::new("ask-publish", Verdict::Ask, "cargo").with_args_prefix(&["publish"]),
    ]);
    let publish = policy.decide("cargo publish").expect("parse");
    assert_eq!(publish[0].verdict, Verdict::Ask);
    assert_eq!(publish[0].rule.as_deref(), Some("ask-publish"));
    let test = policy.decide("cargo test").expect("parse");
    assert_eq!(test[0].verdict, Verdict::Allow);
}

#[test]
fn args_prefix_matches_position_not_anywhere() {
    let policy = Policy::new(vec![
        Rule::new("allow-push", Verdict::Allow, "git").with_args_prefix(&["push"])
    ]);
    // "push" must be the FIRST argument, not merely present.
    let segment = policy.decide("git fetch push").expect("parse");
    assert_eq!(segment[0].verdict, Verdict::Ask);
}

#[test]
fn rule_globs_match_flag_bundles() {
    let rule = Rule::new("deny-recursive", Verdict::Deny, "rm").with_args_any(&["-r*"]);
    assert!(rule.matches("rm", &["-rf".to_string(), "/tmp/x".to_string()]));
    assert!(rule.matches("rm", &["-r".to_string()]));
    assert!(!rule.matches("rm", &["-f".to_string()]));
    assert!(!rule.matches("rm", &[]));
}

#[test]
fn rule_program_matches_on_basename_only() {
    let rule = Rule::new("deny-curl", Verdict::Deny, "curl");
    assert!(rule.matches("/usr/bin/curl", &[]));
    assert!(!rule.matches("/usr/bin/curlx", &[]));
}

#[test]
fn rule_never_matches_a_redirect_only_segment() {
    let policy = Policy::new(vec![Rule::new("any", Verdict::Allow, "*")]);
    // A wildcard rule must not turn "> /tmp/x" into an allow.
    let segment = policy.decide("> /tmp/policy-only-redirect").expect("parse");
    assert_eq!(segment[0].program, "");
    assert_eq!(segment[0].verdict, Verdict::Ask);
}

// ---- serde --------------------------------------------------------------

#[test]
fn rules_round_trip_through_json() {
    let rule = Rule::new("deny-rm", Verdict::Deny, "rm")
        .with_args_prefix(&["-r"])
        .with_args_any(&["--force*", "-f"]);
    let json = serde_json::to_string(&rule).expect("rule should serialize");
    assert!(
        json.contains("\"action\":\"deny\""),
        "action must serialize as a lowercase word, got {json}"
    );
    let back: Rule = serde_json::from_str(&json).expect("rule should deserialize");
    assert_eq!(back, rule);
}

#[test]
fn rule_serde_defaults_missing_optional_fields() {
    let json = r#"{"id":"x","action":"allow","program":"ls"}"#;
    let rule: Rule = serde_json::from_str(json).expect("defaults should fill in");
    assert!(rule.args_prefix.is_empty());
    assert!(rule.args_any.is_empty());
    assert_eq!(rule.action, Verdict::Allow);
}

#[test]
fn unknown_rule_action_is_rejected() {
    let json = r#"{"id":"x","action":"maybe","program":"ls"}"#;
    assert!(serde_json::from_str::<Rule>(json).is_err());
}

// ---- errors -------------------------------------------------------------

#[test]
fn overlong_command_is_rejected() {
    let command = "a".repeat(MAX_COMMAND_LEN + 1);
    assert!(matches!(
        Policy::builtin().decide(&command),
        Err(PolicyError::TooLong { .. })
    ));
}

#[test]
fn command_at_the_limit_is_accepted() {
    let command = "a".repeat(MAX_COMMAND_LEN);
    let segments = Policy::builtin().decide(&command).expect("at the limit");
    assert_eq!(segments.len(), 1);
}

#[test]
fn unterminated_double_quote_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("echo \"abc"),
        Err(PolicyError::UnterminatedQuote { quote: '"' })
    );
}

#[test]
fn unterminated_single_quote_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("echo 'abc"),
        Err(PolicyError::UnterminatedQuote { quote: '\'' })
    );
}

#[test]
fn dangling_redirect_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("echo hi >"),
        Err(PolicyError::DanglingRedirect)
    );
}

#[test]
fn dangling_pipe_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("cargo test |"),
        Err(PolicyError::DanglingOperator { sep: "|" })
    );
}

#[test]
fn leading_separator_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("; cargo test"),
        Err(PolicyError::EmptySegment)
    );
    assert_eq!(
        Policy::builtin().decide("cargo test && && cargo build"),
        Err(PolicyError::EmptySegment)
    );
}

#[test]
fn error_messages_name_the_problem() {
    let error = Policy::builtin()
        .decide("echo \"abc")
        .expect_err("should fail");
    assert!(error.to_string().contains("unterminated"));
}

// ---- unicode ------------------------------------------------------------

#[test]
fn unicode_path_is_preserved() {
    let segment = one("echo /tmp/\u{6570}\u{636e}/\u{6587}\u{4ef6}.txt");
    assert_eq!(segment.args, vec!["/tmp/\u{6570}\u{636e}/\u{6587}\u{4ef6}.txt"]);
}

#[test]
fn unicode_quoted_argument_is_preserved() {
    let segment = one("cat \"/tmp/\u{6587}\u{4ef6} \u{540d}.txt\"");
    assert_eq!(segment.program, "cat");
    assert_eq!(segment.args, vec!["/tmp/\u{6587}\u{4ef6} \u{540d}.txt"]);
}

#[test]
fn unicode_program_is_not_mistaken_for_a_wrapper() {
    let segment = one("\u{955c} test");
    assert_eq!(segment.program, "\u{955c}");
    assert!(segment.wrappers.is_empty());
}

// ---- aggregation --------------------------------------------------------

#[test]
fn worst_verdict_prefers_deny_then_ask() {
    let allowed = one("cargo test");
    assert_eq!(worst_verdict(&[allowed.clone()]), Verdict::Allow);
    assert_eq!(worst_verdict(&[]), Verdict::Allow);
    let denied = one("rm -rf /tmp/policy-demo");
    assert_eq!(worst_verdict(&[allowed, denied]), Verdict::Deny);
    let asked = one("./unknown-binary");
    assert_eq!(worst_verdict(&[one("cargo test"), asked]), Verdict::Ask);
}

#[test]
fn empty_policy_asks_about_everything() {
    let policy = Policy::default();
    let segments = policy.decide("cargo test").expect("parse");
    assert_eq!(segments[0].verdict, Verdict::Ask);
    assert!(policy.rules().is_empty());
}

// ---- prefix lists (v2.2 approval wiring) ------------------------------

#[test]
fn an_empty_prefix_list_is_an_empty_policy() {
    let policy = Policy::from_prefix_lists(&[], &[]);
    assert!(policy.is_empty(), "no configuration must stay inert");
    // Nothing configured means no opinion, never an implicit allow.
    assert_eq!(
        policy.decide("cargo test").expect("parse")[0].verdict,
        Verdict::Ask
    );
}

#[test]
fn a_prefix_list_becomes_one_rule_per_entry() {
    let policy = Policy::from_prefix_lists(
        &["cargo test".to_string(), "git status".to_string()],
        &["rm -rf*".to_string()],
    );
    assert!(!policy.is_empty());
    assert_eq!(policy.rules().len(), 3);
    let allow = policy.decide("cargo test --workspace").expect("parse");
    assert_eq!(allow[0].verdict, Verdict::Allow);
    // A prefix is a PREFIX: it must not allow a longer program name.
    assert_eq!(
        policy.decide("cargo tester").expect("parse")[0].verdict,
        Verdict::Ask
    );
    let deny = policy.decide("rm -rf /tmp/policy-prefix").expect("parse");
    assert_eq!(deny[0].verdict, Verdict::Deny);
    assert_eq!(deny[0].rule.as_deref(), Some("deny-prefix-0:rm -rf*"));
}

#[test]
fn a_segment_renders_back_to_a_command_line() {
    let segment = one("sudo -u root cat /tmp/a > /tmp/b");
    assert_eq!(segment.display(), "sudo cat /tmp/a > /tmp/b");
    // A redirect-only segment still says what it writes.
    assert_eq!(
        one("> /tmp/policy-only-redirect").display(),
        "> /tmp/policy-only-redirect"
    );
    assert_eq!(one("cargo test").risk.as_str(), "mutating");
}

// ---- command substitution (v3.0.6 P0-1) -------------------------------

/// The policy from the bug report: this user allowed `cargo test`.
fn allow_cargo_test() -> Policy {
    Policy::from_prefix_lists(&["cargo test".to_string()], &[])
}

/// The inner command runs BEFORE the outer one, and the outer verdict is
/// unchanged: two segments, the inner first.
#[test]
fn a_substitution_is_a_segment_of_its_own() {
    let all = allow_cargo_test()
        .decide("cargo test $(rm -rf /tmp/close-p0-1)")
        .expect("parse");
    assert_eq!(all.len(), 2, "the substitution adds a segment: {all:?}");
    assert_eq!(all[0].program, "rm", "the inner command runs first");
    assert_eq!(
        all[0].args,
        vec!["-rf".to_string(), "/tmp/close-p0-1".to_string()]
    );
    assert_eq!(all[1].program, "cargo");
    assert_eq!(
        all[1].verdict,
        Verdict::Allow,
        "the outer rule still applies"
    );
}

/// The bug: `allow cargo test` covered `cargo test $(rm -rf …)` entirely,
/// so the whole line ran without a card. The inner command has no rule, so
/// the aggregate is Ask -- the gate can no longer run it unasked.
#[test]
fn an_allow_rule_does_not_cover_the_command_inside_the_substitution() {
    let all = allow_cargo_test()
        .decide("cargo test $(rm -rf /tmp/close-p0-1)")
        .expect("parse");
    assert_eq!(
        worst_verdict(&all),
        Verdict::Ask,
        "a command the rules never saw must not inherit the outer allow"
    );
}

/// With the built-in table the same line is a Deny, because the inner
/// command is `rm -rf`.
#[test]
fn a_denied_inner_command_denies_the_whole_line() {
    let all = Policy::builtin()
        .decide("cargo test $(rm -rf /tmp/close-p0-1)")
        .expect("parse");
    assert_eq!(all[0].program, "rm");
    assert_eq!(all[0].verdict, Verdict::Deny);
    assert_eq!(worst_verdict(&all), Verdict::Deny);
}

#[test]
fn a_backtick_substitution_is_a_segment_too() {
    let all = Policy::builtin()
        .decide("cargo test `rm -rf /tmp/close-p0-1`")
        .expect("parse");
    assert_eq!(all[0].program, "rm");
    assert_eq!(worst_verdict(&all), Verdict::Deny);
}

/// The shell expands a substitution inside double quotes, so the gate must
/// read it there as well.
#[test]
fn a_substitution_inside_double_quotes_is_read() {
    let all = Policy::builtin()
        .decide("cargo test \"$(rm -rf /tmp/close-p0-1)\"")
        .expect("parse");
    assert_eq!(all[0].program, "rm");
    assert_eq!(worst_verdict(&all), Verdict::Deny);
    // The text stays in the outer argument (quotes resolved), so a log
    // still reads back what the user typed.
    assert_eq!(all[1].args[1], "$(rm -rf /tmp/close-p0-1)");
}

/// Single quotes suppress expansion in a POSIX shell: there is no command.
#[test]
fn a_substitution_inside_single_quotes_is_text() {
    let segment = one("echo '$(rm -rf /tmp/close-p0-1)'");
    assert_eq!(segment.args, vec!["$(rm -rf /tmp/close-p0-1)".to_string()]);
}

/// `$(( … ))` is arithmetic and expands to a number, not to a command.
#[test]
fn arithmetic_expansion_is_not_a_command() {
    let segment = one("echo $((1 + 2))");
    assert_eq!(segment.args, vec!["$((1 + 2))".to_string()]);
}

/// An unclosed substitution is a parse error, so the caller asks. It must
/// never be silently swallowed as a word.
#[test]
fn an_unclosed_substitution_is_an_error() {
    assert_eq!(
        Policy::builtin().decide("cargo test $(rm -rf /tmp/x"),
        Err(PolicyError::UnclosedSubstitution { what: "$(" })
    );
    assert_eq!(
        Policy::builtin().decide("cargo test `rm -rf /tmp/x"),
        Err(PolicyError::UnclosedSubstitution { what: "\u{60}" })
    );
}

/// Recursion is bounded: past the ceiling the command does not parse, which
/// is an Ask, not an Allow.
#[test]
fn nested_substitutions_are_bounded() {
    let mut command = String::from("echo leaf");
    for _ in 0..MAX_SUBSTITUTION_DEPTH + 2 {
        command = format!("echo $({command})");
    }
    assert_eq!(
        Policy::builtin().decide(&command),
        Err(PolicyError::TooDeepNesting {
            max: MAX_SUBSTITUTION_DEPTH
        })
    );
}

#[test]
fn substitution_detection_sees_the_shapes_a_prefix_rule_cannot() {
    assert!(has_command_substitution("cargo test $(rm -rf x)"));
    assert!(has_command_substitution("echo \"$(id)\""));
    assert!(has_command_substitution("echo `id`"));
    assert!(has_command_substitution("echo $((1+2))"));
    assert!(!has_command_substitution("echo '$(id)'"));
    assert!(!has_command_substitution("cargo test --workspace"));
    assert!(!has_command_substitution("echo \\$(escaped)"));
}
