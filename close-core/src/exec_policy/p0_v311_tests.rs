use super::*;

#[test]
fn process_substitution_is_decided_like_command_substitution() {
    let allow = Policy::from_prefix_lists(&["cargo test".to_string()], &[]);
    for command in [
        "cargo test >(rm -rf /tmp/close-p0-2)",
        "cargo test <(rm -rf /tmp/close-p0-2)",
        "cargo test =(rm -rf /tmp/close-p0-2)",
    ] {
        let all = allow.decide(command).expect("parse");
        assert_eq!(all.len(), 2, "{command}: {all:?}");
        assert_eq!(all[0].program, "rm", "{command}: hidden command runs first");
        assert_eq!(
            all[0].args,
            vec!["-rf".to_string(), "/tmp/close-p0-2".to_string()]
        );
        assert_eq!(
            worst_verdict(&all),
            Verdict::Ask,
            "an allow prefix must not cover the hidden command: {command}"
        );
    }
    let all = Policy::builtin()
        .decide("cargo test >(rm -rf /tmp/close-p0-2)")
        .expect("parse");
    assert_eq!(all[0].program, "rm");
    assert_eq!(all[0].verdict, Verdict::Deny);
    assert_eq!(worst_verdict(&all), Verdict::Deny);

    // The whole-line prefix layer uses this detector to refuse a prefix match.
    assert!(has_command_substitution("cargo test >(rm -rf /tmp/x)"));
    assert!(has_command_substitution("cargo test <(rm -rf /tmp/x)"));
    assert!(has_command_substitution("cargo test =(rm -rf /tmp/x)"));

    // An unclosed process substitution is a parse error, never a silent Allow.
    assert!(matches!(
        Policy::builtin().decide("cargo test >(rm -rf /tmp/x"),
        Err(PolicyError::UnclosedSubstitution { .. })
    ));

    // Ordinary redirections keep working.
    let segs = Policy::builtin()
        .decide("echo hi > /tmp/policy-out.txt")
        .expect("parse");
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0].redirects[0].target, "/tmp/policy-out.txt");
}

#[test]
fn sed_with_a_clustered_in_place_flag_is_mutating() {
    let risk_of = |cmd: &str| {
        let segs = Policy::builtin().decide(cmd).expect("parse");
        assert_eq!(segs.len(), 1, "{cmd}");
        segs[0].risk
    };
    assert_eq!(risk_of("sed -ni 's/a/b/' /tmp/f"), Risk::Mutating);
    assert_eq!(risk_of("sed -Ei 's/a/b/' /tmp/f"), Risk::Mutating);
    assert_eq!(
        risk_of("sed --in-place=.bak 's/a/b/' /tmp/f"),
        Risk::Mutating
    );
    assert_eq!(risk_of("sed -n 's/a/b/' /tmp/f"), Risk::ReadOnly);
}
