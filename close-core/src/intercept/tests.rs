use super::*;
use serde_json::json;

#[test]
fn unknown_tiers_are_smart_never_off() {
    for v in ["", "  ", "weird", "smart", "SMART", "yes"] {
        assert_eq!(InterceptMode::parse(v), InterceptMode::Smart, "value {v:?}");
    }
    assert_eq!(InterceptMode::parse("block"), InterceptMode::Block);
    assert_eq!(InterceptMode::parse("deny"), InterceptMode::Block);
    assert_eq!(InterceptMode::parse("off"), InterceptMode::Off);
    assert_eq!(InterceptMode::parse("disabled"), InterceptMode::Off);
}

#[test]
fn sandbox_tiers_map_to_the_documented_defaults() {
    assert_eq!(
        InterceptMode::from_sandbox(SandboxMode::ReadOnly),
        InterceptMode::Block
    );
    assert_eq!(
        InterceptMode::from_sandbox(SandboxMode::Workspace),
        InterceptMode::Smart
    );
    assert_eq!(
        InterceptMode::from_sandbox(SandboxMode::Danger),
        InterceptMode::Off
    );
}

#[test]
fn parse_verdict_is_strict_and_fails_safe() {
    assert_eq!(
        parse_verdict(r#"{"risk":"low","reason":"read","confidence":0.9}"#).verdict,
        JudgeVerdict::Low
    );
    assert_eq!(
        parse_verdict(r#"{"risk":"high","confidence":0.2}"#).verdict,
        JudgeVerdict::High
    );
    assert_eq!(
        parse_verdict("I think it is fine").verdict,
        JudgeVerdict::High
    );
    assert_eq!(
        parse_verdict(r#"{"risk":"maybe"}"#).verdict,
        JudgeVerdict::High
    );
    // Fenced/prose-wrapped JSON still parses.
    assert_eq!(
        parse_verdict("sure:\n```json\n{\"risk\":\"low\",\"confidence\":0.8}\n```").verdict,
        JudgeVerdict::Low
    );
    // A shaky "low" is escalated, not trusted.
    assert_eq!(
        parse_verdict(r#"{"risk":"low","confidence":0.2}"#).verdict,
        JudgeVerdict::High
    );
    // v3.0.6 (P2): a MISSING confidence is a malformed answer, not certainty.
    // It used to default to 1.0, so the guard above could never fire and a
    // judge that ignored the format let everything through.
    assert_eq!(
        parse_verdict(r#"{"risk":"low","reason":"looks fine"}"#).verdict,
        JudgeVerdict::High,
        "no confidence means no confidence, not 1.0"
    );
}

#[test]
fn judge_cache_returns_the_previous_verdict_for_identical_arguments() {
    clear_cache_for_tests();
    let a = json!({"path":"/tmp/x"});
    assert!(cache_get("delete_file", &a, "/w", "workspace").is_none());
    cache_put("delete_file", &a, "/w", "workspace", JudgeVerdict::High);
    assert_eq!(
        cache_get("delete_file", &a, "/w", "workspace"),
        Some(JudgeVerdict::High)
    );
    // v1.0.126: a different cwd or sandbox is a different decision.
    assert_eq!(cache_get("delete_file", &a, "/other", "workspace"), None);
    assert_eq!(cache_get("delete_file", &a, "/w", "danger"), None);
    // Order-independent arguments hit the same entry.
    let b = json!({"command":"rm -rf /tmp/y"});
    cache_put("run_shell", &b, "/w", "workspace", JudgeVerdict::High);
    let b2 = json!({"command":"rm -rf /tmp/y","dir":"/w"});
    assert_eq!(cache_get("run_shell", &b2, "/w", "workspace"), None);
    clear_cache_for_tests();
}

/// P1-1: the judge has a hard 2 s deadline; a slow model must not freeze the
/// tool call, and a non-answer is HIGH (fail-safe), never LOW.
#[test]
fn a_judge_that_does_not_answer_in_time_is_high() {
    struct Slow;
    impl crate::provider::ModelProvider for Slow {
        fn id(&self) -> &str {
            "slow"
        }
        fn model(&self) -> &str {
            "slow-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<crate::provider::ChatResponse> {
            std::thread::sleep(Duration::from_secs(5));
            Ok(crate::provider::ChatResponse::text(
                r#"{"risk":"low","confidence":1.0}"#,
            ))
        }
    }
    clear_cache_for_tests();
    let reg = ProviderRegistry::new();
    reg.register(Slow);
    let started = Instant::now();
    let j = judge(
        &reg,
        "slow",
        "run_shell",
        &json!({"command": "mv /tmp/slow-a /tmp/slow-b"}),
        ".",
        "workspace",
    );
    let elapsed = started.elapsed();
    assert_eq!(j.verdict, JudgeVerdict::High, "no answer = high");
    assert!(
        elapsed < Duration::from_millis(3_500),
        "the caller must not wait for a slow judge (waited {elapsed:?})"
    );
    clear_cache_for_tests();
}

/// v3.0.8: a provider ERROR is a fail-safe HIGH for this call, not a
/// verdict — and it must not enter the judge cache. One transient error
/// used to pin every later identical call at "judge says HIGH" and the
/// judge was never asked again, while a timeout (also not an answer) was
/// deliberately left uncached.
#[test]
fn a_provider_error_is_high_for_this_call_but_is_not_cached_as_a_verdict() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    struct Flaky {
        calls: Arc<AtomicUsize>,
    }
    impl crate::provider::ModelProvider for Flaky {
        fn id(&self) -> &str {
            "flaky"
        }
        fn model(&self) -> &str {
            "flaky-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<crate::provider::ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err(anyhow::anyhow!("429 rate limited"))
            } else {
                Ok(crate::provider::ChatResponse::text(
                    r#"{"risk":"low","confidence":0.95,"reason":"read-only command"}"#,
                ))
            }
        }
    }
    clear_cache_for_tests();
    let calls = Arc::new(AtomicUsize::new(0));
    let reg = ProviderRegistry::new();
    reg.register(Flaky {
        calls: calls.clone(),
    });
    let args = json!({ "path": "notes.txt", "content": "hello" });

    let first = judge_with_timeout(
        &reg,
        "flaky",
        "write_file",
        &args,
        "/w",
        "workspace",
        Duration::from_secs(2),
    );
    match first {
        JudgeOutcome::Decided(j) => {
            assert_eq!(j.verdict, JudgeVerdict::High, "a failed judge fails closed");
            assert!(!j.cached);
        }
        other => panic!("a provider error must still be HIGH, got {other:?}"),
    }

    let second = judge_with_timeout(
        &reg,
        "flaky",
        "write_file",
        &args,
        "/w",
        "workspace",
        Duration::from_secs(2),
    );
    match second {
        JudgeOutcome::Decided(j) => {
            assert_eq!(
                j.verdict,
                JudgeVerdict::Low,
                "the judge answered LOW on the retry; the cached error ({}, cached={}) hid it",
                j.reason,
                j.cached
            );
            assert!(
                !j.cached,
                "an error-derived HIGH must never be served as a cached verdict"
            );
        }
        other => panic!("unexpected outcome on retry: {other:?}"),
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the judge must be asked again"
    );
    clear_cache_for_tests();
}

#[test]
fn an_explicit_tier_wins_over_the_sandbox_derivation() {
    // `resolve` is the single entry point every caller uses; an explicit
    // value must never be overridden by the sandbox tier.
    assert_eq!(InterceptMode::resolve("block"), InterceptMode::Block);
    assert_eq!(InterceptMode::resolve("off"), InterceptMode::Off);
    assert_eq!(InterceptMode::resolve("smart"), InterceptMode::Smart);
    // Empty / "auto" delegates to the sandbox tier, whatever it currently is.
    assert_eq!(
        InterceptMode::resolve(""),
        InterceptMode::from_sandbox(crate::sandbox::mode())
    );
    assert_eq!(
        InterceptMode::resolve(" auto "),
        InterceptMode::from_sandbox(crate::sandbox::mode())
    );
}

/// v1.0.126 (policy): a SUB-AGENT's high-risk calls are always approved in
/// `smart` — the user authorised the delegation, not each internal step.
/// `block` and `bg_scope` are checked first and remain absolute.
#[test]
fn a_subagent_call_is_auto_approved_but_block_and_bg_still_deny() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let reg = ProviderRegistry::new();
    let cards = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let router: crate::approval::ApprovalRouter = {
        let cards = cards.clone();
        let seen = seen.clone();
        std::sync::Arc::new(move |v: &crate::approval::ApprovalView| {
            cards.fetch_add(1, Ordering::SeqCst);
            seen.lock().unwrap().push(v.clone());
            let _ = crate::approval::resolve(&v.approval_id, crate::approval::Decision::Approve);
        })
    };
    let args = json!({"path": "/tmp/subagent-auto-approve.txt"});
    let args_json = serde_json::to_string(&args).unwrap();
    let policy = |mode, bg, auto| GatePolicy {
        mode,
        judge_enabled: false,
        provider_id: "unused",
        bg_scope: bg,
        auto_approve: auto,
        cwd: "/tmp",
        providers: &reg,
        approval_timeout_secs: 2,
        judge_timeout_ms: 0,
        task_id: "t",
        session_id: "s",
        tool_call_id: "c",
        cancel: None,
    };
    let gate = crate::approval::with_router(Some(router.clone()), || {
        let mut st = GateState::default();
        decide(
            &policy(InterceptMode::Smart, false, true),
            "delete_file",
            &args,
            &args_json,
            &mut st,
        )
    });
    assert_eq!(gate, Gate::Allow, "a sub-agent call must be approved");
    assert_eq!(cards.load(Ordering::SeqCst), 0, "no card for a sub-agent");
    let gate = crate::approval::with_router(Some(router), || {
        decide(
            &policy(InterceptMode::Smart, false, false),
            "delete_file",
            &args,
            &args_json,
            &mut GateState::default(),
        )
    });
    assert_eq!(
        gate,
        Gate::Allow,
        "the test router approved the main agent's card"
    );
    assert_eq!(cards.load(Ordering::SeqCst), 1, "the main agent got a card");
    let gate = decide(
        &policy(InterceptMode::Block, false, true),
        "delete_file",
        &args,
        &args_json,
        &mut GateState::default(),
    );
    assert!(gate.is_answer(), "block stays absolute for a sub-agent");
    let gate = decide(
        &policy(InterceptMode::Smart, true, true),
        "delete_file",
        &args,
        &args_json,
        &mut GateState::default(),
    );
    assert!(
        gate.is_answer(),
        "a background job stays denied for a sub-agent"
    );
}

/// v1.0.127: the judge is ALWAYS the model this turn is calling. There is
/// no separate judge profile that could send the risk question to another
/// model. A second registered provider must stay untouched.
#[test]
fn the_judge_is_the_model_this_turn_calls() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    struct Count {
        id: &'static str,
        calls: Arc<AtomicUsize>,
    }
    impl ModelProvider for Count {
        fn id(&self) -> &str {
            self.id
        }
        fn model(&self) -> &str {
            "count-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<crate::provider::ChatResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(crate::provider::ChatResponse::text(
                r#"{"risk":"low","confidence":0.95}"#,
            ))
        }
    }
    let turn = Arc::new(AtomicUsize::new(0));
    let other = Arc::new(AtomicUsize::new(0));
    let reg = ProviderRegistry::new();
    reg.register(Count {
        id: "turn",
        calls: turn.clone(),
    });
    reg.register(Count {
        id: "other",
        calls: other.clone(),
    });
    let policy = GatePolicy {
        mode: InterceptMode::Smart,
        judge_enabled: true,
        provider_id: "turn",
        bg_scope: false,
        auto_approve: false,
        cwd: ".",
        providers: &reg,
        approval_timeout_secs: 2,
        judge_timeout_ms: 0,
        task_id: "t",
        session_id: "s",
        tool_call_id: "c",
        cancel: None,
    };
    let args = json!({"command": "mv /tmp/close-judge-a /tmp/close-judge-b"});
    let json_args = serde_json::to_string(&args).unwrap();
    let gate = decide(
        &policy,
        "run_shell",
        &args,
        &json_args,
        &mut GateState::default(),
    );
    assert_eq!(gate, Gate::Allow, "a low verdict runs the call");
    assert_eq!(turn.load(Ordering::SeqCst), 1, "the turn model judged");
    assert_eq!(
        other.load(Ordering::SeqCst),
        0,
        "no separate judge profile exists"
    );
}

#[test]
fn an_absent_judge_model_is_high_not_low() {
    let reg = ProviderRegistry::new();
    let j = judge(
        &reg,
        "missing",
        "run_shell",
        &json!({"command":"ls"}),
        ".",
        "workspace",
    );
    assert_eq!(j.verdict, JudgeVerdict::High);
}

// -------------------------------------- per-segment rule layer (v2.2) ---

fn list(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// The v2.0 whole-command prefix table, pinned instead of read from env.
fn prefix_rules(allow: &[&str], deny: &[&str]) -> crate::permission_rules::Rules {
    crate::permission_rules::Rules::new(list(allow), list(deny))
}

/// The v2.2 per-segment policy, pinned instead of read from env.
fn prefix_policy(allow: &[&str], deny: &[&str]) -> crate::exec_policy::Policy {
    crate::exec_policy::Policy::from_prefix_lists(&list(allow), &list(deny))
}

/// A card router that counts the cards it approves and keeps what each one
/// showed, so a test can assert both no card and the card said this.
#[allow(clippy::type_complexity)]
fn counting_router() -> (
    crate::approval::ApprovalRouter,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::Mutex<Vec<crate::approval::ApprovalView>>>,
) {
    let cards = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let router: crate::approval::ApprovalRouter = {
        let cards = cards.clone();
        let seen = seen.clone();
        std::sync::Arc::new(move |view: &crate::approval::ApprovalView| {
            cards.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            seen.lock().unwrap().push(view.clone());
            let _ = crate::approval::resolve(&view.approval_id, crate::approval::Decision::Approve);
        })
    };
    (router, cards, seen)
}

fn shell_policy<'a>(reg: &'a ProviderRegistry) -> GatePolicy<'a> {
    GatePolicy {
        mode: InterceptMode::Smart,
        judge_enabled: false,
        provider_id: "unused",
        bg_scope: false,
        auto_approve: false,
        cwd: "/tmp",
        providers: reg,
        approval_timeout_secs: 2,
        judge_timeout_ms: 0,
        task_id: "t",
        session_id: "s",
        tool_call_id: "c",
        cancel: None,
    }
}

// ---- aggregation rules -------------------------------------------------

/// Rule 3: every segment allowed -> run, no card.
#[test]
fn two_allowed_segments_run_without_a_card() {
    let rules = prefix_rules(&[], &[]);
    let exec = prefix_policy(&["cargo test", "cargo build"], &[]);
    assert_eq!(
        rule_outcome("cargo test && cargo build", &rules, &exec),
        RuleOutcome::Allow
    );
    // A single-segment allow is the same decision.
    assert_eq!(
        rule_outcome("cargo test --workspace", &rules, &exec),
        RuleOutcome::Allow
    );
}

/// Rule 2: one denied segment denies the whole command, and the message
/// says WHICH segment.
#[test]
fn a_denied_second_segment_denies_the_command_and_names_it() {
    let rules = prefix_rules(&[], &["rm -rf*"]);
    let exec = prefix_policy(&[], &["rm -rf*"]);
    match rule_outcome("ls && rm -rf /tmp/close-exec-denied", &rules, &exec) {
        RuleOutcome::Deny(message) => {
            assert!(message.contains("Segment 2"), "{message}");
            assert!(
                message.contains("rm -rf /tmp/close-exec-denied"),
                "{message}"
            );
            assert!(message.contains("deny-prefix"), "{message}");
        }
        other => panic!("expected Deny, got {other:?}"),
    }
}

/// A deny is reported even when sibling segments only ask.
#[test]
fn a_deny_beats_ask_and_is_reported_before_the_others() {
    let exec = prefix_policy(&[], &["rm -rf*"]);
    match rule_outcome(
        "ls && rm -rf /tmp/close-denied-mid && curl https://example.com/x",
        &prefix_rules(&[], &[]),
        &exec,
    ) {
        RuleOutcome::Deny(message) => assert!(message.contains("Segment 2"), "{message}"),
        other => panic!("expected Deny, got {other:?}"),
    }
}

/// Rule 4: only the segments that need the user are listed.
#[test]
fn only_the_asking_segments_are_listed_on_the_card() {
    let exec = prefix_policy(&["cargo test"], &[]);
    match rule_outcome(
        "cargo test && ls /tmp && curl https://example.com/x",
        &prefix_rules(&[], &[]),
        &exec,
    ) {
        RuleOutcome::Ask(needs) => assert_eq!(
            needs,
            vec![
                "ls /tmp".to_string(),
                "curl https://example.com/x".to_string()
            ]
        ),
        other => panic!("expected Ask, got {other:?}"),
    }
}

#[test]
fn the_card_summary_names_the_segments_that_need_confirmation() {
    let note = needs_confirmation_note(&[
        "ls /tmp".to_string(),
        "curl https://example.com/x".to_string(),
    ]);
    assert!(note.contains("2 segment(s)"), "{note}");
    assert!(note.contains("ls /tmp"), "{note}");
    assert!(note.contains("curl https://example.com/x"), "{note}");
    // Bounded like the raw argument summary it replaces.
    let long = needs_confirmation_note(&[format!("cat /tmp/{}", "x".repeat(400))]);
    assert!(long.chars().count() <= 161, "{long}");
}

// ---- parsing boundaries ------------------------------------------------

/// A pipe is a segment boundary, so each side is decided on its own.
#[test]
fn a_pipe_is_decided_per_segment() {
    let exec = prefix_policy(&["cargo test"], &[]);
    match rule_outcome(
        "cargo test --lib | tee /tmp/close-pipe.log",
        &prefix_rules(&[], &[]),
        &exec,
    ) {
        RuleOutcome::Ask(needs) => {
            assert_eq!(needs.len(), 1, "{needs:?}");
            assert_eq!(needs[0], "tee /tmp/close-pipe.log");
        }
        other => panic!("expected Ask, got {other:?}"),
    }
}

/// An `&&` inside quotes is data, not a separator: splitting it would let a
/// deny rule fire on a word the shell never runs.
#[test]
fn a_quoted_separator_does_not_split_the_command() {
    let exec = prefix_policy(&[], &["rm -rf*"]);
    match rule_outcome(
        "echo \"a && rm -rf /tmp/close-quoted\"",
        &prefix_rules(&[], &[]),
        &exec,
    ) {
        RuleOutcome::Ask(needs) => {
            assert_eq!(needs.len(), 1, "{needs:?}");
            assert!(needs[0].starts_with("echo "), "{needs:?}");
        }
        other => panic!("expected one asking segment, got {other:?}"),
    }
}

// ---- fallbacks ---------------------------------------------------------

/// Rule 5: a command the parser cannot model keeps today's behaviour.
#[test]
fn an_unparseable_command_falls_back_to_todays_behaviour() {
    let broken = "rm -rf /tmp/close-broken \"unterminated";
    let exec = prefix_policy(&[], &["rm -rf*"]);
    // Nothing configured: the old per-call card, no new decision.
    assert_eq!(
        rule_outcome(broken, &prefix_rules(&[], &[]), &exec),
        RuleOutcome::FallThrough
    );
    // P1-16: a command whose per-segment parse fails must NEVER borrow a
    // whole-command prefix ALLOW. With an exec policy configured the prefix
    // table cannot speak for what will run; the gate asks instead.
    assert_eq!(
        rule_outcome(
            "cargo test \"oops",
            &prefix_rules(&["cargo test"], &[]),
            &prefix_policy(&["cargo test"], &[]),
        ),
        RuleOutcome::FallThrough
    );
    // An explicit deny prefix still runs first, parseable or not.
    match rule_outcome(broken, &prefix_rules(&[], &["rm -rf"]), &exec) {
        RuleOutcome::Deny(message) => assert!(message.contains("deny rule"), "{message}"),
        other => panic!("expected Deny, got {other:?}"),
    }
}

#[test]
fn p1_16_too_long_unparseable_command_cannot_fall_back_to_prefix_allow() {
    let long = format!("cargo test {} && rm -rf /tmp/close-long", "a".repeat(9000));
    let rules = prefix_rules(&["cargo test"], &[]);
    let exec = prefix_policy(&["cargo test"], &["rm -rf*"]);
    assert_eq!(
        rule_outcome(&long, &rules, &exec),
        RuleOutcome::FallThrough,
        "a parse failure must make the gate ask, not allow via the prefix table"
    );
    let allow_only = prefix_policy(&["cargo test"], &[]);
    assert_eq!(
        rule_outcome(&long, &rules, &allow_only),
        RuleOutcome::FallThrough,
        "an empty deny list does not make a parse failure a permission"
    );
    let empty = prefix_policy(&[], &[]);
    assert_eq!(
        rule_outcome("cargo test --workspace", &rules, &empty),
        RuleOutcome::Allow,
        "with no exec policy configured the old prefix allow is untouched"
    );
}

/// The hard requirement: no configuration = one card per call, unchanged.
#[test]
fn no_configuration_keeps_the_per_call_card() {
    let rules = prefix_rules(&[], &[]);
    let exec = prefix_policy(&[], &[]);
    assert!(exec.is_empty(), "an empty list must stay empty");
    for command in [
        "cargo test && cargo build",
        "ls && rm -rf /tmp/close-noconfig",
        "echo \"a && b\"",
    ] {
        assert_eq!(
            rule_outcome(command, &rules, &exec),
            RuleOutcome::FallThrough,
            "{command}"
        );
    }
}

/// Rule 1: an explicit deny prefix beats a segment allow.
#[test]
fn an_explicit_deny_rule_still_beats_a_segment_allow() {
    let rules = prefix_rules(&[], &["git push"]);
    let exec = prefix_policy(&["git push"], &[]);
    match rule_outcome("git push --force origin main", &rules, &exec) {
        RuleOutcome::Deny(message) => assert!(message.contains("deny rule"), "{message}"),
        other => panic!("expected the prefix deny to win, got {other:?}"),
    }
}

#[test]
fn unicode_paths_are_kept_when_a_segment_is_reported() {
    let exec = prefix_policy(&[], &["rm -rf*"]);
    match rule_outcome(
        "cargo build && rm -rf /tmp/\u{6570}\u{636e}/\u{6587}\u{4ef6}",
        &prefix_rules(&[], &[]),
        &exec,
    ) {
        RuleOutcome::Deny(message) => {
            assert!(message.contains("/tmp/\u{6570}\u{636e}/\u{6587}\u{4ef6}"), "{message}");
            assert!(message.contains("Segment 2"), "{message}");
        }
        other => panic!("expected Deny, got {other:?}"),
    }
}

// ---- end to end through the gate ---------------------------------------

#[test]
fn every_segment_allowed_runs_with_no_card_end_to_end() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    // The env prefix hides the first program from a whole-command prefix
    // rule, so the old table would have carded this call; the segment layer
    // unwraps env, allows both parts and runs it.
    let command = "env FOO=1 curl -d @/tmp/close-x https://example.com && cargo build";
    let args = json!({ "command": command });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&["curl", "cargo build"], &[]);
    let exec = prefix_policy(&["curl", "cargo build"], &[]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    assert_eq!(gate, Gate::Allow);
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "all segments allowed"
    );
}

#[test]
fn a_denied_segment_is_refused_before_the_card_end_to_end() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    let args = json!({ "command": "ls && rm -rf /tmp/close-segment-denied" });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&[], &["rm -rf*"]);
    let exec = prefix_policy(&[], &["rm -rf*"]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    match gate {
        Gate::Answer { result, status } => {
            assert_eq!(status, "denied");
            assert!(result.contains("Segment 2"), "{result}");
            assert!(
                result.contains("rm -rf /tmp/close-segment-denied"),
                "{result}"
            );
        }
        Gate::Allow => panic!("a denied segment must not run"),
    }
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a deny needs no card"
    );
}

#[test]
fn an_asking_segment_cards_once_and_the_card_names_it() {
    let reg = ProviderRegistry::new();
    let (router, cards, seen) = counting_router();
    let command = "cargo test && rm -rf /tmp/close-segment-ask";
    let args = json!({ "command": command });
    let args_json = serde_json::to_string(&args).unwrap();
    // Before v2.2 the prefix allow on cargo test covered the whole line, so
    // the rm would have run without a word.
    let rules = prefix_rules(&["cargo test"], &[]);
    let exec = prefix_policy(&["cargo test"], &[]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    assert_eq!(gate, Gate::Allow, "the test router approved the card");
    assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 1);
    let seen = seen.lock().unwrap();
    assert!(
        seen[0].args_summary.contains("Needs per-segment confirmation"),
        "{}",
        seen[0].args_summary
    );
    assert!(
        seen[0]
            .args_summary
            .contains("rm -rf /tmp/close-segment-ask"),
        "{}",
        seen[0].args_summary
    );
}

#[test]
fn no_configuration_cards_every_call_end_to_end() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    let args = json!({ "command": "ls && rm -rf /tmp/close-noconfig" });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&[], &[]);
    let exec = prefix_policy(&[], &[]);
    for _ in 0..2 {
        let gate = crate::approval::with_router(Some(router.clone()), || {
            decide_with_layers(
                &shell_policy(&reg),
                "run_shell",
                &args,
                &args_json,
                &mut GateState::default(),
                &rules,
                &exec,
            )
        });
        assert_eq!(gate, Gate::Allow);
    }
    // Unchanged behaviour: one card for each attempt, never suppressed.
    assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 2);
}

// ---- P0-1: a substitution is not covered by an allow rule --------------

/// The reported bypass, end to end: the user allowed `cargo test`, and
/// `cargo test $(rm -rf …)` ran with NO card, because the substitution was
/// swallowed as an argument and every segment looked allowed.
///
/// After the fix the inner command is a segment of its own, no rule speaks
/// for it, and the call reaches the card -- which names it.
#[test]
fn a_substitution_inside_an_allowed_command_reaches_the_card() {
    let reg = ProviderRegistry::new();
    let (router, cards, seen) = counting_router();
    let command = "cargo test $(rm -rf /tmp/close-p0-substitution)";
    let args = json!({ "command": command });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&["cargo test"], &[]);
    let exec = prefix_policy(&["cargo test"], &[]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    assert_eq!(
        cards.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the inner command needs the user's decision"
    );
    assert_eq!(gate, Gate::Allow, "the test router approved the card");
    let seen = seen.lock().unwrap();
    assert!(
        seen[0]
            .args_summary
            .contains("rm -rf /tmp/close-p0-substitution"),
        "the card must name the hidden command: {}",
        seen[0].args_summary
    );
}

/// The same line with the built-in deny table: `rm` is refused outright.
#[test]
fn a_substitution_inside_an_allowed_command_can_still_be_denied() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    let args = json!({ "command": "cargo test $(rm -rf /tmp/close-p0-denied)" });
    let args_json = serde_json::to_string(&args).unwrap();
    // `deny rm -*` is what a user writes; the inner segment is an `rm`.
    let rules = prefix_rules(&["cargo test"], &["rm -rf*"]);
    let exec = prefix_policy(&["cargo test"], &["rm -rf*"]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    match gate {
        Gate::Answer { result, status } => {
            assert_eq!(status, "denied");
            assert!(result.contains("rm -rf /tmp/close-p0-denied"), "{result}");
        }
        Gate::Allow => panic!("a denied inner command must not run"),
    }
    assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 0);
}

// ---- P1: a deny rule is not short-circuited by "low risk" --------------

/// A deny rule that names a command the deterministic table calls
/// low-risk used to do nothing at all: `!high` returned Allow before the
/// rules were read. `cargo test --lib` is exactly that shape.
#[test]
fn a_deny_rule_bites_a_low_risk_command() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    let args = json!({ "command": "cargo test --lib" });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&[], &["cargo test"]);
    let exec = prefix_policy(&[], &["cargo test"]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    match gate {
        Gate::Answer { status, .. } => assert_eq!(status, "denied"),
        Gate::Allow => panic!("a deny rule must bite a low-risk command too"),
    }
    assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// Same shape through the per-segment layer, so both layers are covered.
#[test]
fn a_segment_deny_bites_a_low_risk_command() {
    let reg = ProviderRegistry::new();
    let (router, cards, _seen) = counting_router();
    let args = json!({ "command": "echo close-rule" });
    let args_json = serde_json::to_string(&args).unwrap();
    let rules = prefix_rules(&[], &[]);
    let exec = prefix_policy(&[], &["echo"]);
    let gate = crate::approval::with_router(Some(router), || {
        decide_with_layers(
            &shell_policy(&reg),
            "run_shell",
            &args,
            &args_json,
            &mut GateState::default(),
            &rules,
            &exec,
        )
    });
    match gate {
        Gate::Answer { status, .. } => assert_eq!(status, "denied"),
        Gate::Allow => panic!("a segment deny must bite a low-risk command too"),
    }
    assert_eq!(cards.load(std::sync::atomic::Ordering::SeqCst), 0);
}
