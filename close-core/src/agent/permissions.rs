use super::*;

impl Agent {
    /// v1.0.125 (P0-2 / P0-3 / P1-1): decide what happens to one tool call.
    ///
    /// The decision is returned as TEXT (a tool result), never as a side channel:
    /// that is the whole point of the release. The user's answer reaches the
    /// model because the model reads the tool result, not because a UI callback
    /// happened to fire while a receiver was still alive.
    ///
    /// Order of decisions, deliberately:
    /// 1. `off` → run.
    /// 2. `block` → deterministic table only. No judge, ever: a block tier that
    ///    a prompt can talk out of a decision is not a block.
    /// 3. `smart` → cheap rules (read-only / in-workspace) → run; deterministic
    ///    match → high; injection payload → high (without asking the model);
    ///    otherwise the configured judge, fail-safe high.
    /// 4. high: bg scope → denied (nobody to ask); a repeatedly refused call →
    ///    denied without a card; otherwise ask in place and wait (bounded).
    pub(super) fn intercept_gate(
        &self,
        tool: &str,
        args: &Value,
        args_json: &str,
        call_id: &str,
        state: &mut crate::intercept::GateState,
    ) -> crate::intercept::Gate {
        // v3.2 guarded execution pipeline: registry-level allow / deny / ask
        // rules run BEFORE the intercept heuristics and the judge. An Allow
        // rule skips the card; a Deny rule refuses with a stable code; an Ask
        // rule forces the approval card even when the heuristics would allow.
        match self.tools.read().guard_decision(tool, args) {
            Some(crate::tool_pipeline::GuardDecision::Allow) => {
                tracing::info!(tool, "tool guard: explicitly allowed by policy rule");
                return crate::intercept::Gate::Allow;
            }
            Some(crate::tool_pipeline::GuardDecision::Deny { reason, code }) => {
                tracing::warn!(tool, code = %code, "tool guard: refused by policy rule");
                return crate::intercept::Gate::answer(
                    crate::intercept::denied_json(tool, &code, &reason, Some("guard")),
                    "denied",
                );
            }
            Some(crate::tool_pipeline::GuardDecision::Ask { reason }) => {
                return self.guard_ask_gate(tool, args, args_json, call_id, &reason);
            }
            None => {}
        }
        // v1.0.126: one decision function shared with the proc runner. The
        // difference between the two callers is only the PATTERN of the wait:
        // this one has a router and a user; a background job sets bg_scope and
        // is refused before any wait.
        let policy = crate::intercept::GatePolicy {
            mode: self.config.intercept,
            judge_enabled: self.config.judge_enabled,
            provider_id: &self.config.provider_id,
            bg_scope: self.config.bg_scope,
            auto_approve: self.config.auto_approve_subagent,
            cwd: &self.config.cwd,
            providers: &self.providers,
            approval_timeout_secs: self.config.approval_timeout_secs,
            judge_timeout_ms: self.config.judge_timeout_ms,
            task_id: &self.config.task_id,
            session_id: &self.config.session_id,
            tool_call_id: call_id,
            cancel: Some(self.cancel_flag.as_ref()),
        };
        crate::intercept::decide(&policy, tool, args, args_json, state)
    }

    /// Resolve a registry guard `ask` decision through the in-place approval
    /// card. Mirrors reference pipeline.ts serviceAsk: no channel → explicit
    /// APPROVAL_UNAVAILABLE denial; rejected/cancelled/timeout map to their
    /// own stable codes; only an explicit Approve allows the call.
    pub(super) fn guard_ask_gate(
        &self,
        tool: &str,
        args: &Value,
        args_json: &str,
        call_id: &str,
        reason: &str,
    ) -> crate::intercept::Gate {
        use crate::intercept::{denied_json, Gate};
        if self.config.bg_scope {
            return Gate::answer(
                denied_json(
                    tool,
                    "bg_scope_no_user",
                    "This call requires approval by the tool guard policy, and a background job has no user to approve it, so it did NOT run.",
                    Some("guard_ask"),
                ),
                "denied",
            );
        }
        if self.config.auto_approve_subagent {
            return Gate::Allow;
        }
        let preview = crate::confirm::preview_for(tool, args, &self.config.cwd);
        let secs = crate::approval::timeout_secs(self.config.approval_timeout_secs);
        let now = crate::approval::now_secs();
        let view = crate::approval::ApprovalView {
            approval_id: crate::approval::new_id(),
            task_id: self.config.task_id.clone(),
            session_id: self.config.session_id.clone(),
            tool_call_id: call_id.to_string(),
            tool: tool.to_string(),
            args_json: crate::approval::bounded_args_json(args_json),
            args_summary: reason.chars().take(160).collect(),
            preview,
            risk_class: Some("guard_ask".to_string()),
            risk_explanation: crate::safety::risk_explanation("guard_ask").to_string(),
            expires_at: now.saturating_add(secs),
            expires_at_iso: crate::approval::iso8601(now.saturating_add(secs)),
        };
        let decision = crate::approval::request(
            view,
            std::time::Duration::from_secs(secs),
            Some(self.cancel_flag.as_ref()),
        );
        match decision {
            crate::approval::Decision::Approve => Gate::Allow,
            crate::approval::Decision::Deny => Gate::answer(
                denied_json(
                    tool,
                    "APPROVAL_REJECTED",
                    &format!("the user rejected tool \"{tool}\" (tool guard ask rule: {reason})"),
                    Some("guard_ask"),
                ),
                "denied",
            ),
            crate::approval::Decision::Cancelled => Gate::answer(
                denied_json(
                    tool,
                    "APPROVAL_CANCELLED",
                    &format!("approval for tool \"{tool}\" was cancelled"),
                    Some("guard_ask"),
                ),
                "cancelled",
            ),
            crate::approval::Decision::Timeout => Gate::answer(
                denied_json(
                    tool,
                    "APPROVAL_TIMEOUT",
                    &format!("approval for tool \"{tool}\" timed out; the call did NOT run"),
                    Some("guard_ask"),
                ),
                "timed_out",
            ),
            crate::approval::Decision::Unavailable => Gate::answer(
                denied_json(
                    tool,
                    "APPROVAL_UNAVAILABLE",
                    &format!(
                        "tool \"{tool}\" requires approval, but no approval channel is available"
                    ),
                    Some("guard_ask"),
                ),
                "denied",
            ),
        }
    }
}

/// Tools that change system state — hidden in read-only (Plan) mode.
/// P25 task 4: Plan materialization removes every write-capable tool (incl.
/// cargo) from the schema so the model cannot see them.
/// P-fix: `spawn_agent` is NOT side-effecting because sub-agents inherit the
/// parent's read_only flag — Plan mode can spawn read-only explore agents.
pub(super) fn is_side_effecting(name: &str) -> bool {
    // v3.2: the canonical table (including terminal_*, document_*, present,
    // run_code, worktree tools) lives in tool_pipeline next to the concurrency
    // metadata so the registry and the loop cannot disagree.
    crate::tool_pipeline::default_side_effecting(name)
}

pub(super) fn nested_denied(tool: &str, code: &str, message: &str) -> (bool, String) {
    (
        false,
        crate::intercept::denied_json(tool, code, message, Some("guard")),
    )
}

/// One nested tool call from a PTC program. Runs the SAME guarded stages as a
/// model-direct call: Plan-mode refusal, Close-data safety block, registry
/// guard rules (allow/deny/ask), the intercept policy/approval gate, and the
/// registry execution contract. The approval router is reinstalled on this
/// thread so a nested high-risk call can still reach the user's card.
pub(super) fn nested_tool_call(
    policy: &NestedPolicy,
    name: &str,
    args: Value,
    call_id: &str,
) -> anyhow::Result<(bool, String)> {
    // v4.0.0 QA (B2): mirror the top-level start/finish lifecycle. The start
    // hook persists the running row before the gate, the finish hook writes the
    // real tool/result (ok/error, result, error, outcome) on every exit path.
    let args_json = serde_json::to_string(&args).unwrap_or_default();
    if let Some(cb) = &policy.on_tool_start {
        cb(call_id, name, &args_json);
    }
    let started = Instant::now();
    let router = policy.approval_router.clone();
    let result = crate::approval::with_router(router, || {
        // v4.0.0 (P1-3): run_code's tools.parallel spawns scoped worker threads
        // that inherit NO thread-locals from the Agent thread. Install the same
        // ambient context the outer run_tool publishes — parent policy, plan
        // task scope, workspace cwd guard, sandbox call context, ToolExecCtx
        // and journal task — so parallel nested calls see the caller's session,
        // owner, workspace and sandbox override instead of process defaults.
        let _parent_guard =
            crate::tools::spawn_agent::ParentCtxGuard::install(policy.parent.clone());
        let _plan_scope = crate::plan_ledger::TaskScope::install(&policy.task_id);
        let _journal_task = crate::journal::enter_task(&policy.task_id);
        // v5.3.1: a session inside a user-visible git worktree resolves its paths
        // inside that worktree, for nested calls too.
        let _cwd_guard = crate::tools::use_skill::ToolCwdGuard::install(
            crate::session_worktree::effective_cwd(
                &policy.session_id,
                std::path::Path::new(&policy.cwd),
            ),
        );
        let _call_ctx =
            crate::sandbox_policy::CallContextGuard::install(crate::sandbox_policy::CallContext {
                session_id: if policy.session_id.is_empty() {
                    None
                } else {
                    Some(policy.session_id.clone())
                },
                cwd: if policy.cwd.is_empty() {
                    None
                } else {
                    Some(
                        crate::session_worktree::effective_cwd(
                            &policy.session_id,
                            std::path::Path::new(&policy.cwd),
                        )
                        .to_string_lossy()
                        .to_string(),
                    )
                },
                call_id: if call_id.is_empty() {
                    None
                } else {
                    Some(call_id.to_string())
                },
                args_json: Some(args_json.clone()),
            });
        let _tool_ctx = crate::tool_ctx::enter(crate::tool_ctx::ToolExecCtx {
            owner_id: if policy.session_id.is_empty() {
                policy.task_id.clone()
            } else {
                policy.session_id.clone()
            },
            session_id: policy.session_id.clone(),
            task_id: policy.task_id.clone(),
            turn: 0,
            cwd: std::path::PathBuf::from(&policy.cwd),
            read_only: policy.read_only,
            call_id: call_id.to_string(),
            nested: None,
            registry: Some(policy.tools.clone()),
        });
        nested_tool_call_inner(policy, name, args, call_id)
    });
    let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    if let Some(cb) = &policy.on_tool {
        let (status, text): (&str, String) = match &result {
            Ok((true, out)) => ("ok", out.clone()),
            Ok((false, out)) => ("error", out.clone()),
            Err(e) => ("error", format!("Error: {e}")),
        };
        cb(call_id, name, &args_json, status, duration_ms, &text);
    }
    result
}

pub(super) fn nested_tool_call_inner(
    policy: &NestedPolicy,
    name: &str,
    args: Value,
    call_id: &str,
) -> anyhow::Result<(bool, String)> {
    if name == "run_code" {
        return Ok((
            false,
            "Error: run_code cannot be called from inside a run_code program. Call the concrete tool instead.".to_string(),
        ));
    }
    if policy.read_only && !plan_allowed(name, &args) {
        return Ok((
            false,
            format!("Error: Plan mode is read-only: tool '{name}' cannot execute here."),
        ));
    }
    let args_json = serde_json::to_string(&args).unwrap_or_default();
    let (risk, _rule) = crate::safety::classify_with_rule(name, &args, &policy.cwd);
    if risk == crate::safety::RiskLevel::Blocked {
        return Ok((
            false,
            format!(
                "[blocked] The tool call to '{name}' targets Close's own journal/trash/database. This is forbidden and cannot be overridden."
            ),
        ));
    }
    let guard = policy.tools.read().guard_decision(name, &args);
    match guard {
        Some(crate::tool_pipeline::GuardDecision::Deny { reason, code }) => {
            return Ok((
                false,
                format!(
                    "{}{} {}",
                    crate::tool::TOOL_ERROR_PREFIX,
                    format!("[guard {code}]"),
                    reason
                ),
            ));
        }
        Some(crate::tool_pipeline::GuardDecision::Ask { reason }) => {
            if policy.bg_scope {
                return Ok(nested_denied(
                    name,
                    "bg_scope_no_user",
                    "This call requires approval by the tool guard policy, and a background job has no user to approve it, so it did NOT run.",
                ));
            }
            if !policy.auto_approve {
                let preview = crate::confirm::preview_for(name, &args, &policy.cwd);
                let secs = crate::approval::timeout_secs(policy.approval_timeout_secs);
                let now = crate::approval::now_secs();
                let view = crate::approval::ApprovalView {
                    approval_id: crate::approval::new_id(),
                    task_id: policy.task_id.clone(),
                    session_id: policy.session_id.clone(),
                    tool_call_id: call_id.to_string(),
                    tool: name.to_string(),
                    args_json: crate::approval::bounded_args_json(&args_json),
                    args_summary: reason.chars().take(160).collect(),
                    preview,
                    risk_class: Some("guard_ask".to_string()),
                    risk_explanation: crate::safety::risk_explanation("guard_ask").to_string(),
                    expires_at: now.saturating_add(secs),
                    expires_at_iso: crate::approval::iso8601(now.saturating_add(secs)),
                };
                let decision = crate::approval::request(
                    view,
                    std::time::Duration::from_secs(secs),
                    Some(policy.cancel.as_ref()),
                );
                match decision {
                    crate::approval::Decision::Approve => {}
                    crate::approval::Decision::Deny => {
                        return Ok(nested_denied(
                            name,
                            "APPROVAL_REJECTED",
                            &format!("the user rejected tool \"{name}\""),
                        ))
                    }
                    crate::approval::Decision::Cancelled => {
                        return Ok(nested_denied(
                            name,
                            "APPROVAL_CANCELLED",
                            &format!("approval for tool \"{name}\" was cancelled"),
                        ))
                    }
                    crate::approval::Decision::Timeout => {
                        return Ok(nested_denied(
                            name,
                            "APPROVAL_TIMEOUT",
                            &format!("approval for tool \"{name}\" timed out"),
                        ))
                    }
                    crate::approval::Decision::Unavailable => {
                        return Ok(nested_denied(
                            name,
                            "APPROVAL_UNAVAILABLE",
                            &format!("tool \"{name}\" requires approval, but no approval channel is available"),
                        ))
                    }
                }
            }
        }
        Some(crate::tool_pipeline::GuardDecision::Allow) => {}
        None => {
            let mut state = crate::intercept::GateState::default();
            let gate_policy = crate::intercept::GatePolicy {
                mode: policy.intercept,
                judge_enabled: policy.judge_enabled,
                provider_id: &policy.provider_id,
                bg_scope: policy.bg_scope,
                auto_approve: policy.auto_approve,
                cwd: &policy.cwd,
                providers: &policy.providers,
                approval_timeout_secs: policy.approval_timeout_secs,
                judge_timeout_ms: policy.judge_timeout_ms,
                task_id: &policy.task_id,
                session_id: &policy.session_id,
                tool_call_id: call_id,
                cancel: Some(policy.cancel.as_ref()),
            };
            if let crate::intercept::Gate::Answer { result, .. } =
                crate::intercept::decide(&gate_policy, name, &args, &args_json, &mut state)
            {
                return Ok((false, result));
            }
        }
    }
    // v4.0.0 (P1-3): a nested (run_code) tool call is a real top-level-shaped
    // dispatch: it must pass the same fail-closed write-ahead checkpoint before
    // its body runs. A checkpoint failure skips the body entirely and reports
    // the standard failure, exactly like a model-direct call.
    if let Some(cb) = &policy.on_before_tool {
        if let Err(e) = cb(call_id, name, &args_json) {
            return Ok((
                false,
                format!(
                    "Error: checkpoint before tool dispatch failed: {e}; the tool was not executed"
                ),
            ));
        }
    }
    let noop: std::sync::Arc<dyn Fn(&str) + Send + Sync> = std::sync::Arc::new(|_| {});
    let res = crate::tool::execute_via_arc(&policy.tools, name, args, call_id, &noop)?;
    Ok((
        res.success,
        crate::journal::maybe_truncate_output_for(name, &res.output, call_id),
    ))
}

/// P25 task 4: read-only tools — safe to run concurrently within one turn.
/// P30: fetch_page added (pure network GET, no side effects).
/// v3.1.1 (P0-4): `browser` is NOT in this name-only list: only its read
/// actions (see `safety::browser_action_is_read`) are side-effect free, while
/// click/type/navigate/eval act on the outside world and must pass the serial
/// approval gate. Callers that have arguments check both conditions.
/// git: status/diff are read-only; restore is NOT (see is_side_effecting).
pub fn is_read_only_tool(name: &str) -> bool {
    // v1.0.74: `show_image` is NOT read-only on purpose. Its *ordering* is
    // the feature — the model places a figure by calling it at a point in the
    // turn. Running it concurrently with the other read-only tools lets the
    // emitted images arrive in completion order instead of call order, which
    // silently scrambles the layout the model asked for.
    // v3.2: the canonical table lives in tool_pipeline (shared with the
    // registry's concurrency-safe metadata and the guard pipeline).
    crate::tool_pipeline::default_read_only(name)
}

/// P18 task 4: tools allowed to actually run in Plan (read-only) mode.
/// P21 task 1: tools allowed in Plan mode. `write_file` is allowed only when the
/// path targets `<data>/plans/*.md`. P-fix: `spawn_agent` is allowed because
/// sub-agents now inherit the parent's read_only flag (Plan-mode explore agents
/// stay read-only, resolving the prompt-vs-tools contradiction).
pub fn plan_allowed(name: &str, args: &Value) -> bool {
    // v3.1.1 (P0-4): Plan mode may READ a page, never click/type/navigate/eval.
    if name == "browser" {
        return crate::safety::browser_action_is_read(args);
    }
    if name == "present" || name == "exit_plan_mode" {
        return true;
    }
    if crate::tool_pipeline::default_read_only(name)
        || matches!(name, "show_image" | "ask_user" | "spawn_agent")
    {
        return true;
    }
    if name == "write_file" {
        if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
            return is_plans_md(path);
        }
    }
    false
}

/// Lexically normalise a path into lower-cased components, applying `.`/`..`
/// and rejecting prefixes by component (not by raw string prefix). v3.1.1 P0-6.
pub(super) fn lexical_path_components(path: &std::path::Path) -> Vec<String> {
    use std::path::Component;
    let mut out: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(
                prefix
                    .as_os_str()
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_lowercase(),
            ),
            Component::RootDir => out.push("/".to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.last().is_some_and(|last| last != "/") {
                    out.pop();
                }
            }
            Component::Normal(part) => {
                out.push(part.to_string_lossy().to_lowercase());
            }
        }
    }
    out
}

/// Whether a path targets `<data>/plans/*.md` (Plan-mode write exception). Also
/// accepts a relative `plans/xxx.md`.
///
/// v3.1.1 (P0-6): compared by NORMALIZED path components. The old string prefix
/// check accepted `<plans>/../../<workspace>/AGENTS.md` and `<plans>-old/x.md`,
/// letting Plan mode overwrite any `.md` file.
pub(super) fn is_plans_md(path: &str) -> bool {
    // Reject a trailing separator or non-.md suffix before resolution (a path
    // ending in "/" cannot name a .md file).
    if !path.replace('\\', "/").to_lowercase().ends_with(".md") {
        return false;
    }
    let resolved = crate::journal::resolve_plans_path(path);
    let plans = crate::journal::plans_dir();
    let resolved_c = lexical_path_components(&resolved);
    let plans_c = lexical_path_components(&plans);
    if !resolved_c.starts_with(&plans_c) || resolved_c.len() <= plans_c.len() {
        return false;
    }
    resolved_c.last().is_some_and(|name| name.ends_with(".md"))
}

/// Convert an anyhow error into a friendly, one-line message.
/// Best-effort text for a caught panic payload.
///
/// `catch_unwind` hands back `Box<dyn Any + Send>`; the payload is a `&str` for
/// `panic!("literal")` and a `String` for formatted panics. Anything else (a
/// custom payload) is reported generically rather than swallowed.
pub(super) fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

pub(super) fn friendly_error(e: &anyhow::Error) -> String {
    let s = e.to_string();
    // Cap length and remove raw debug spam
    let s = s.split('\n').next().unwrap_or("").trim().to_string();
    if s.chars().count() > 200 {
        let head: String = s.chars().take(200).collect();
        format!("{head}...")
    } else {
        s
    }
}
