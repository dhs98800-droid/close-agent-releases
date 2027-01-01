use super::*;

impl Gate {
    pub fn answer(result: impl Into<String>, status: &'static str) -> Self {
        Self::Answer {
            result: result.into(),
            status,
        }
    }

    pub fn is_answer(&self) -> bool {
        matches!(self, Self::Answer { .. })
    }
}

/// The refusal payload. `code` is a stable machine-readable reason; `message`
/// explains it to the model (and, through the tool card, to the user).
pub fn denied_json(tool: &str, code: &str, message: &str, class: Option<&str>) -> String {
    let body = serde_json::json!({
        "status": "denied",
        "tool": tool,
        "reason": code,
        "message": message,
        "risk_class": class,
        "executed": false,
    });
    body.to_string()
}

impl FallbackNote {
    /// "allow" | "high" — the wire spelling of the table's answer.
    pub fn decision(&self) -> &'static str {
        if self.verdict == crate::fallback::FallbackVerdict::Allow {
            "allow"
        } else {
            "high"
        }
    }
}

impl GateState {
    pub(super) fn denial_count(&self, key: &str) -> u32 {
        self.denials.get(key).copied().unwrap_or(0)
    }

    pub(super) fn note_denial(&mut self, key: String) {
        *self.denials.entry(key).or_insert(0) += 1;
    }

    pub(super) fn note_fallback(&mut self, note: FallbackNote) {
        self.fallback = Some(note);
    }

    /// Take the pending fallback note, if the last decision needed one.
    pub fn take_fallback(&mut self) -> Option<FallbackNote> {
        self.fallback.take()
    }

    #[doc(hidden)]
    pub fn seed_denials_for_tests(&mut self, key: String, n: u32) {
        self.denials.insert(key, n);
    }
}

/// Canonical fingerprint of a call's arguments. `serde_json::Map` is a BTreeMap
/// here (no `preserve_order`), so key order does not matter.
pub(crate) fn fingerprint(args: &Value) -> String {
    serde_json::to_string(args).unwrap_or_default()
}

/// Fold one command through both rule layers. See [`RuleOutcome`] for the
/// aggregation rules and the order they are applied in.
pub(super) fn rule_outcome(
    cmd: &str,
    rules: &crate::permission_rules::Rules,
    exec: &crate::exec_policy::Policy,
) -> RuleOutcome {
    use crate::permission_rules::Verdict;

    // (1) An explicit deny rule is the highest authority, as in v2.0.
    if rules.decide(cmd) == Verdict::Deny {
        return RuleOutcome::Deny(format!(
            "[deny rule] This command matched a deny rule and was not executed: {cmd}. Do not try to bypass it with different syntax."
        ));
    }

    // (2) The per-segment layer, but only when it is configured. An empty
    // policy MUST leave the old behaviour untouched: that is a contract, not a
    // convenience.
    let mut parse_failed = false;
    if !exec.is_empty() {
        match exec.decide(cmd) {
            Ok(segments) => {
                if !segments.is_empty() {
                    return aggregate(&segments);
                }
            }
            Err(_) => parse_failed = true,
        }
    }

    // (3) The old whole-command prefix allow, then the per-call card.
    // A per-segment parse failure is never a permission: when an exec policy is
    // configured and cannot model this command, the prefix table must not allow
    // it. The gate falls through to the card instead.
    //
    // v3.0.6 (P0-1): the prefix table matches a PREFIX OF THE TEXT, so a command
    // substitution hides a second command from it: `cargo test $(rm -rf x)`
    // starts with the allowed prefix and carries an `rm -rf` the table never
    // saw. With no per-segment policy configured there is nothing that can
    // speak for the inner command, so a prefix match on such a line is NOT
    // evidence about what will run -- the gate asks instead.
    if !parse_failed && rules.decide(cmd) == Verdict::Allow {
        if crate::exec_policy::has_command_substitution(cmd) {
            return RuleOutcome::FallThrough;
        }
        return RuleOutcome::Allow;
    }
    RuleOutcome::FallThrough
}

/// Fold per-segment verdicts: Deny beats Ask beats Allow, because a compound
/// command is only as safe as its worst part.
pub(super) fn aggregate(segments: &[crate::exec_policy::Segment]) -> RuleOutcome {
    use crate::permission_rules::Verdict;

    let mut first_denied: Option<(usize, &crate::exec_policy::Segment)> = None;
    let mut denied = 0usize;
    for (index, segment) in segments.iter().enumerate() {
        if segment.verdict == Verdict::Deny {
            denied += 1;
            if first_denied.is_none() {
                first_denied = Some((index, segment));
            }
        }
    }
    if let Some((index, segment)) = first_denied {
        let extra = match denied {
            1 => String::new(),
            more => format!(" ({} more segment(s) denied the same way)", more - 1),
        };
        return RuleOutcome::Deny(format!(
            "[exec policy] Segment {} of the compound command `{}` matched deny rule `{}` (risk: {}){extra}; the whole command was not executed. Do not try to bypass it with different syntax.",
            index + 1,
            segment.display(),
            segment.rule.as_deref().unwrap_or("unknown"),
            segment.risk.as_str(),
        ));
    }
    if segments
        .iter()
        .all(|segment| segment.verdict == Verdict::Allow)
    {
        return RuleOutcome::Allow;
    }
    let needs: Vec<String> = segments
        .iter()
        .filter(|segment| segment.verdict == Verdict::Ask)
        .map(|segment| segment.display())
        .collect();
    if needs.is_empty() {
        // Unreachable with a three-valued verdict; falling through can only
        // make the gate ask more, never less.
        return RuleOutcome::FallThrough;
    }
    RuleOutcome::Ask(needs)
}

/// The one-line card summary that names the segments needing the user.
///
/// `ApprovalView::args_summary` is the only human-facing line the card carries
/// besides the preview, so the segment list goes there. Bounded to the same 160
/// characters the raw argument summary uses.
pub(super) fn needs_confirmation_note(needs: &[String]) -> String {
    const CAP: usize = 160;
    let mut note = format!("Needs per-segment confirmation for {} segment(s): ", needs.len());
    for (index, segment) in needs.iter().enumerate() {
        let piece = format!("{}{}", if index == 0 { "" } else { "; " }, segment);
        if note.chars().count() + piece.chars().count() > CAP {
            note.push_str("...");
            break;
        }
        note.push_str(&piece);
    }
    note
}

/// One readable line for the approval card and the audit log.
///
/// The raw argument JSON (`{"command":"mkdir -p nucleus/{crates..."}`) was
/// what the TUI card and audit log showed in the Linux sandbox; a shell
/// command is already the best one-line description of the call.
pub(super) fn approval_summary(tool: &str, args: &Value, args_json: &str) -> String {
    let raw = match tool {
        "run_shell" => args.get("command").and_then(|v| v.as_str()),
        "bg_start" => args
            .get("args")
            .and_then(|v| v.get("command"))
            .and_then(|v| v.as_str()),
        _ => None,
    };
    let text = match raw {
        Some(cmd) => cmd.replace(['\n', '\r', '\t'], " "),
        None => args_json.replace(['\n', '\r', '\t'], " "),
    };
    let trimmed = text.trim();
    if trimmed.chars().count() <= 160 {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(157).collect();
        out.push_str("...");
        out
    }
}

/// What a judge timeout means once the deterministic table has spoken.
///
/// The table's Allow is final. Its High is the conservative fallback for an
/// unclassified call — but when the user already removed the sandbox
/// (danger-full-access) an approval card for "the judge was slow" is pure
/// friction, so an unclassified timeout is allowed there and only there.
/// Explicit risk categories and the block tier still refuse/ask.
pub(super) fn timeout_fallback_allows(table_allows: bool, category: &str, sandbox_is_danger: bool) -> bool {
    table_allows || (sandbox_is_danger && category == "unclassified")
}

/// Decide what happens to one tool call.
///
/// In `smart`, a high-risk call PARKS here (inside the tool call) until the
/// user clicks the card. There is no token, no `confirm_required` and no second
/// call from the model: the answer is the tool result this function returns.
///
/// Order of decisions, deliberately:
/// 1. `off` → run.
/// 2. `block` → deterministic table only. No judge, ever.
/// 3. `smart` → cheap rules → run; deterministic match → high; injection
///    payload → high (without asking the model); otherwise the configured
///    judge, fail-safe high.
/// 4. high: bg scope → denied (nobody to ask); repeated refusal → denied;
///    otherwise ask the user and wait (bounded).
pub fn decide(
    policy: &GatePolicy<'_>,
    tool: &str,
    args: &Value,
    args_json: &str,
    state: &mut GateState,
) -> Gate {
    // v2.2: the two rule layers are read once, here, and handed in. Keeping
    // them as parameters makes one approval decision reproducible from
    // (call, rules, policy) alone, and lets a test pin the per-segment
    // behaviour without touching the process environment.
    decide_with_layers(
        policy,
        tool,
        args,
        args_json,
        state,
        &crate::permission_rules::Rules::from_env(),
        &crate::exec_policy::Policy::from_env(),
    )
}

/// [`decide`], with the whole-command prefix table and the per-segment policy
/// supplied by the caller.
pub(super) fn decide_with_layers(
    policy: &GatePolicy<'_>,
    tool: &str,
    args: &Value,
    args_json: &str,
    state: &mut GateState,
    rules: &crate::permission_rules::Rules,
    exec: &crate::exec_policy::Policy,
) -> Gate {
    if policy.mode == InterceptMode::Off {
        return Gate::Allow;
    }

    // v3.0.6 (P0-1, P1): both rule layers answer BEFORE any risk judgement.
    //
    // A DENY rule is an explicit instruction from the user, and it must not be
    // short-circuited by "the table calls this low-risk": the `!high` return
    // below used to run first, so a deny rule that named a low-risk command
    // (`ls`, `echo`, `cargo test`) was listed, reported by `rules()`, and
    // silently inert. It is refused here, in every tier, before the table, the
    // judge and the card get a say.
    //
    // An ALLOW rule still waits: it replaces the CARD, and the card needs to
    // know whether this call was high-risk at all.
    let rule_view: Option<(String, RuleOutcome)> =
        crate::permission_rules::command_of(tool, args_json)
            .map(|cmd| (cmd.clone(), rule_outcome(&cmd, rules, exec)));
    if let Some((cmd, RuleOutcome::Deny(message))) = &rule_view {
        tracing::warn!(
            tool,
            command = %cmd,
            "intercept: a deny rule refused this command before any risk judgement"
        );
        return Gate::answer(message.clone(), "denied");
    }

    let class = crate::safety::risk_class(tool, args, policy.cwd);

    if policy.mode == InterceptMode::Block {
        let Some(c) = class else {
            // `block` is the STRICTEST tier, so it must not be looser than
            // `smart`. `smart` asks about a call the table cannot place; `block`
            // has no judge by design, so the only consistent answer for an
            // unprovable call is "no".
            if crate::safety::cheap_low_risk(tool, args, policy.cwd) {
                return Gate::Allow;
            }
            return Gate::answer(
                denied_json(
                    tool,
                    "blocked_undecidable",
                    "[tools] intercept = \"block\": this call is not provably safe (no risk category matched, but it carries an execution surface). block mode never asks the user and never consults a judge, so it refuses. A human can run it, or switch to intercept = \"smart\" to be asked.",
                    None,
                ),
                "denied",
            );
        };
        return Gate::answer(
            denied_json(
                tool,
                c.id,
                &format!(
                    "[tools] intercept = \"block\": {} is a high-risk category, so this call was refused and did NOT run. Ask the user to do it themselves, or choose a non-destructive approach.",
                    c.label
                ),
                Some(c.id),
            ),
            "denied",
        );
    }

    // ---- smart ----
    let mut class_id: Option<&'static str> = class.map(|c| c.id);
    let high = match class {
        Some(_) => true,
        None => {
            if crate::safety::cheap_low_risk(tool, args, policy.cwd) {
                false
            } else if crate::safety::injection_suspected(args_json) {
                // Arguments are data. A payload that tries to steer the
                // classifier is itself the reason to stop and ask.
                class_id = Some("injection");
                true
            } else if !policy.judge_enabled {
                // No judge configured: an undecidable call is treated as
                // high. Fail-safe, never fail-open.
                class_id = Some("undecidable");
                true
            } else if let Some(category) = crate::fallback::table_allows(tool, args, policy.cwd) {
                // v3.0.6 fast path, widened in v5.3.1: the deterministic TABLE
                // decides the call, not a model call. The project's own
                // tests/build/git-read-only commands were decided this way
                // already; v5.3.1 adds the in-workspace local mutations
                // (`mkdir`, `cp`, `mv`, `git commit`, ...) that the table
                // already allows on a judge timeout.
                //
                // Why this matters: the judge IS the model this turn is
                // calling, so on a slow or remote endpoint every ordinary
                // command paid the full `judge_timeout_ms` deadline (2 s by
                // default) before the table produced the same answer. In the
                // Linux sandbox that was two seconds per command on top of the
                // command itself.
                //
                // What this does NOT widen: the table returns `None` for a
                // dangerous verb, an outside path, a redirection, an injection
                // payload or an unknown command, so those still reach the
                // judge and then the user's approval card. The sandbox and the
                // approval policy remain the enforcement.
                tracing::debug!(tool, category, "intercept: deterministic table decided, no judge");
                false
            } else {
                // v1.0.127: the judge IS the model this turn is calling. No
                // separate profile can make the gate ask a different model.
                let timeout = judge_timeout(policy.judge_timeout_ms);
                let sandbox_tier = crate::sandbox::mode().as_str();
                // v5.3.1: a call whose judge ALREADY missed the deadline is not
                // asked again. The endpoint did not answer within the deadline
                // once; it will not answer within it the next time either, and
                // the table's answer for that call is already known. This is
                // the cache half of "no 2 s per command": the first miss is
                // remembered, the repeats are free.
                if let Some(known) = judge::timeout_fallback_get(tool, args, policy.cwd, sandbox_tier) {
                    let allows = timeout_fallback_allows(
                        known.verdict == crate::fallback::FallbackVerdict::Allow,
                        known.category,
                        crate::sandbox::mode() == SandboxMode::Danger,
                    );
                    tracing::debug!(
                        tool,
                        decision = if known.verdict == crate::fallback::FallbackVerdict::Allow { "allow" } else { "high" },
                        category = known.category,
                        allowed_in_danger = allows,
                        "intercept: remembered judge-timeout fallback, no judge call"
                    );
                    state.note_fallback(FallbackNote {
                        tool: tool.to_string(),
                        verdict: known.verdict,
                        category: known.category,
                        timeout_ms: timeout.as_millis() as u64,
                    });
                    if allows {
                        false
                    } else {
                        class_id = Some("judge_timeout");
                        true
                    }
                } else {
                match judge_with_timeout(
                    policy.providers,
                    policy.provider_id,
                    tool,
                    args,
                    policy.cwd,
                    sandbox_tier,
                    timeout,
                ) {
                    JudgeOutcome::Decided(j) => {
                        tracing::info!(
                            tool,
                            verdict = ?j.verdict,
                            cached = j.cached,
                            reason = %j.reason,
                            "intercept: judge verdict"
                        );
                        if j.verdict == JudgeVerdict::High {
                            class_id = Some("judged");
                            true
                        } else {
                            false
                        }
                    }
                    JudgeOutcome::TimedOut => {
                        // v3.0.6: a missed deadline is NOT a verdict. The
                        // deterministic table answers, and the answer is
                        // reported so the user can see it was a fallback.
                        let decision = crate::fallback::fallback_decide(tool, args, policy.cwd);
                        let note = FallbackNote {
                            tool: tool.to_string(),
                            verdict: decision.verdict,
                            category: decision.category,
                            timeout_ms: timeout.as_millis() as u64,
                        };
                        let allows = timeout_fallback_allows(
                            note.verdict == crate::fallback::FallbackVerdict::Allow,
                            note.category,
                            crate::sandbox::mode() == SandboxMode::Danger,
                        );
                        // v5.3.1: a judge miss is routine on a slow/remote
                        // model (2 s deadline). It is diagnostic, not a
                        // user-visible warning; logging it at WARN flooded
                        // tui.log and the terminal on every command.
                        tracing::debug!(
                            tool,
                            decision = note.decision(),
                            category = note.category,
                            timeout_ms = note.timeout_ms,
                            allowed_in_danger = allows,
                            "intercept: judge timed out, deterministic table decided"
                        );
                        state.note_fallback(note);
                        judge::timeout_fallback_put(
                            tool,
                            args,
                            policy.cwd,
                            sandbox_tier,
                            decision.verdict,
                            decision.category,
                        );
                        if allows {
                            false
                        } else {
                            class_id = Some("judge_timeout");
                            true
                        }
                    }
                }
                }
            }
        }
    };
    if !high {
        return Gate::Allow;
    }

    // v3.2 (reference approval.ts policy 'never'): enforced BEFORE any answerer so
    // nothing registered later can bypass it. Every ask resolves deterministically
    // rejected, and the log-only audit pair records asked + decided.
    let approval_policy = crate::permissions::approval_policy_for(policy.session_id);
    if approval_policy == crate::permissions::ApprovalPolicy::Never {
        let audit_id = format!("never-{}", crate::approval::new_id());
        crate::permissions::audit_approval_asked(
            &audit_id,
            policy.session_id,
            policy.task_id,
            tool,
            policy.tool_call_id,
            "approval policy is never: rejected without prompting",
            approval_policy,
        );
        crate::permissions::audit_approval_decided(&audit_id, crate::approval::Decision::Deny);
        return Gate::answer(
            denied_json(
                tool,
                "approval_never",
                "Approval prompts are disabled in this session (approval policy = never): actions that require approval are rejected automatically and did NOT run. Do not request sandbox escalation; choose a non-destructive approach or stop.",
                class_id,
            ),
            "denied",
        );
    }

    // I6: a background job has no user. Never park a job on a card.
    if policy.bg_scope {
        return Gate::answer(
            denied_json(
                tool,
                "bg_scope_no_user",
                "This operation is high-risk and a background job has no user to approve it, so it did NOT run. Do something safer here, or ask the user to run it in the main conversation.",
                class_id,
            ),
            "denied",
        );
    }

    // v1.0.126 (policy): a SUB-AGENT is work delegated by the main agent. The
    // user authorised the delegation, not each internal step, so `smart` lets
    // the call continue without a card. Ordering matters: `block` returned
    // above, and `bg_scope` returned immediately before this — neither can be
    // bypassed by the flag. The sandbox and Close's data guard are outside this
    // function and are unaffected.
    if policy.auto_approve {
        tracing::info!(
            tool,
            risk = class_id.unwrap_or("judged"),
            "intercept: sub-agent high-risk call auto-approved by the parent policy"
        );
        return Gate::Allow;
    }

    let key = format!("{tool}\u{1}{}", fingerprint(args));
    if state.denial_count(&key) >= MAX_DENIALS_PER_OPERATION {
        tracing::warn!(
            tool,
            "intercept: refusing a repeatedly rejected call without a card"
        );
        return Gate::answer(
            denied_json(
                tool,
                "too_many_denials",
                &format!(
                    "The user has already refused this exact call {MAX_DENIALS_PER_OPERATION} times. Do NOT ask again: change approach, use a safer alternative, or stop and let the user decide. This call did NOT run."
                ),
                class_id,
            ),
            "denied",
        );
    }

    // v2.0: a rule table decides a whole CLASS of command once, so a task that
    // runs the same build eight times asks the user once instead of eight times.
    // v2.2: a whole-command prefix cannot speak about `a && b | c` -- that is
    // several programs. `rule_outcome` checks the explicit deny rule first and
    // then lets exec_policy decide each segment; see its doc comment for the
    // aggregation order.
    let mut confirmation_note: Option<String> = None;
    // The command is captured BEFORE the rule table consumes it: a remembered
    // decision is matched against the same normalised command.
    let remembered_command = rule_view.as_ref().map(|(cmd, _)| cmd.clone());
    if let Some((cmd, outcome)) = rule_view {
        match outcome {
            RuleOutcome::Allow => {
                tracing::info!(tool, command = %cmd, "intercept: every segment is allowed, running without a card");
                return Gate::Allow;
            }
            RuleOutcome::Deny(message) => {
                tracing::warn!(tool, command = %cmd, "intercept: a deny rule refused this command");
                return Gate::answer(message, "denied");
            }
            RuleOutcome::Ask(needs) => {
                tracing::info!(
                    tool,
                    command = %cmd,
                    segments = needs.len(),
                    "intercept: some segments need the user, asking with them named"
                );
                confirmation_note = Some(needs_confirmation_note(&needs));
            }
            RuleOutcome::FallThrough => {}
        }
    }

    // v5.3.1: a remembered decision ("always allow this command / tool") is
    // consulted AFTER the explicit rule table (a deny rule the user wrote by
    // hand must always win) and BEFORE the card is built. It replaces the
    // PROMPT only: the sandbox, the path policy and the risk classification
    // above already ran, and a remembered decision never reaches them.
    if let Some(choice) = crate::approval_memory::lookup(
        &crate::approval_memory::store_path(),
        tool,
        remembered_command.as_deref(),
    ) {
        match choice {
            crate::approval_memory::Choice::Allow => {
                tracing::info!(
                    tool,
                    "intercept: a remembered decision allows this call, running without a card"
                );
                return Gate::Allow;
            }
            crate::approval_memory::Choice::Deny => {
                tracing::warn!(
                    tool,
                    "intercept: a remembered decision refuses this call"
                );
                return Gate::answer(
                    denied_json(
                        tool,
                        "approval_remembered_deny",
                        "The user previously chose to always refuse this call, so it was not executed. Do not request it again: change the approach, or ask the user what they want.",
                        class_id,
                    ),
                    "denied",
                );
            }
        }
    }

    let preview = crate::confirm::preview_for(tool, args, policy.cwd);
    let secs = crate::approval::timeout_secs(policy.approval_timeout_secs);
    let now = crate::approval::now_secs();
    let view = crate::approval::ApprovalView {
        approval_id: crate::approval::new_id(),
        task_id: policy.task_id.to_string(),
        session_id: policy.session_id.to_string(),
        tool_call_id: policy.tool_call_id.to_string(),
        tool: tool.to_string(),
        args_json: crate::approval::bounded_args_json(args_json),
        // v2.2: when the segment layer asked, the card says WHICH parts of a
        // compound command need the user, not just the whole command line.
        // v5.3.1: otherwise the card shows the human command, not raw JSON.
        args_summary: match confirmation_note.take() {
            Some(note) => note,
            None => approval_summary(tool, args, args_json),
        },
        preview,
        risk_class: class_id.map(|s| s.to_string()),
        risk_explanation: crate::safety::risk_explanation(class_id.unwrap_or("generic")).to_string(),
        expires_at: now.saturating_add(secs),
        expires_at_iso: crate::approval::iso8601(now.saturating_add(secs)),
    };
    tracing::info!(
        tool,
        approval_id = %view.approval_id,
        affected = view.preview.affected_count,
        bytes = view.preview.bytes,
        "intercept: waiting for the user's decision"
    );
    // v3.2: log-only audit pair (approval/asked + approval/decided), paired by
    // the approval id; never part of the model transcript.
    let audit_approval_id = view.approval_id.clone();
    crate::permissions::audit_approval_asked(
        &audit_approval_id,
        policy.session_id,
        policy.task_id,
        tool,
        policy.tool_call_id,
        view.args_summary.as_str(),
        approval_policy,
    );
    let decision =
        crate::approval::request(view, std::time::Duration::from_secs(secs), policy.cancel);
    crate::permissions::audit_approval_decided(&audit_approval_id, decision);
    match decision {
        crate::approval::Decision::Approve => Gate::Allow,
        crate::approval::Decision::Deny => {
            state.note_denial(key);
            Gate::answer(
                format!(
                    "[user denied] The user denied {tool}; it was not executed. Do not request the same operation again; change the approach, or ask the user what they want."
                ),
                "denied",
            )
        }
        crate::approval::Decision::Timeout => {
            state.note_denial(key);
            let minutes = secs.div_ceil(60);
            Gate::answer(
                format!(
                    "[approval timed out] The user did not respond within {minutes} minute(s); not executed. Do not retry in place; explain the situation and wait for the user's instruction."
                ),
                "timed_out",
            )
        }
        crate::approval::Decision::Cancelled => Gate::answer(
            "[cancelled] The task was stopped while waiting for approval; not executed.".to_string(),
            "cancelled",
        ),
        crate::approval::Decision::Unavailable => Gate::answer(
            "[no approval UI] No approval interface is available in this environment, so the high-risk call was not executed. Do not retry; ask the user to run it manually, or adjust the approval level in settings.".to_string(),
            "denied",
        ),
    }
}
