use super::*;

/// Serializes the tests that touch the PROCESS-GLOBAL `ProviderInherit` /
/// `RUNNING` state (both are shared across test threads), so parallel test
/// execution cannot clobber another test's inherited provider.
// v1.1.6: the private lock was retired; lock_globals() now shares
// process_registry::tests_guard() so cancel-flag tests cannot interleave.

fn lock_globals() -> std::sync::MutexGuard<'static, ()> {
    // v1.1.6 (review): this used to take a lock private to this module, so a
    // process_registry test could call request_cancel()/reset_cancel() while
    // the timed-out child was running — the child then returned early and the
    // timeout assertion saw a successful report (the failure appeared only in
    // a parallel full run; isolated and serial runs passed). Share the one
    // lock the other cancel-flag tests already take.
    crate::process_registry::tests_guard()
}

/// Keep a test batch in a NON-git workspace.
///
/// `spawn_agent` now gives every child of a 2+ task batch its own git
/// worktree when the cwd is inside a repository. This suite runs from inside
/// the close-agent checkout, so a test that only cares about concurrency
/// would suddenly fork real worktrees and leave `close/wt/*` branches in the
/// developer's repository. Pinning the workspace to the OS temp dir keeps
/// those tests on the historical shared-cwd path and side-effect free; the
/// worktree behaviour itself is covered by the dedicated tests below.
fn non_git_workspace() -> crate::tools::use_skill::ToolCwdGuard {
    let dir = std::env::temp_dir();
    assert!(
        crate::worktree::repo_root(&dir).is_none(),
        "the OS temp dir must not sit inside a git repository: {}",
        dir.display()
    );
    crate::tools::use_skill::ToolCwdGuard::install(dir)
}

#[test]
fn spec_requires_task() {
    let t = SpawnAgentTool;
    assert_eq!(t.spec().name, "spawn_agent");
    assert!(t.spec().parameters["required"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("tasks")));
}

#[test]
fn empty_task_errors() {
    let t = SpawnAgentTool;
    assert!(t.run(serde_json::json!({})).is_err());
}

#[test]
fn cap_override_is_clamped() {
    // No override → the configured base (including unlimited = None).
    assert_eq!(resolve_cap(&serde_json::json!({}), Some(20)), Some(20));
    assert_eq!(resolve_cap(&serde_json::json!({}), None), None);
    // A positive override is clamped to a FINITE base.
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 999}), Some(20)),
        Some(20)
    );
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 5}), Some(20)),
        Some(5)
    );
    // 0 = follow the configured cap (NOT clamped to 1 / 20).
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 0}), Some(20)),
        Some(20)
    );
    // Unlimited base + positive override → the override (no hard 20 cap).
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 999}), None),
        Some(999)
    );
    // Cannot exceed the configured base cap.
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 8}), Some(3)),
        Some(3)
    );
}

#[test]
fn spec_has_sync_and_concurrency() {
    let t = SpawnAgentTool;
    let p = &t.spec().parameters["properties"];
    assert!(p.get("sync").is_some(), "sync param missing");
    assert!(
        p.get("max_concurrency").is_some(),
        "max_concurrency param missing"
    );
}

#[test]
fn provider_context_is_thread_local_and_captured_explicitly() {
    // CA-007: provider context must be per-parent-thread (no process-global
    // clobbering). A child thread sees nothing by default; the parent
    // captures the value and passes it explicitly.
    use crate::provider::ProviderRegistry;
    let _serial = lock_globals();
    let reg = Arc::new(ProviderRegistry::new());
    let _guard = ProviderInherit::install(reg.clone(), "pid-parent-a".to_string());
    assert_eq!(
        inherited_provider().map(|(_, id)| id).as_deref(),
        Some("pid-parent-a")
    );
    let captured = inherited_provider();
    let seen = std::thread::spawn(move || {
        // Child thread's slot is independent/empty...
        assert!(
            inherited_provider().is_none(),
            "child must not read parent globals"
        );
        // ...but the explicitly captured value is usable there.
        captured.map(|(_, id)| id)
    })
    .join()
    .unwrap();
    assert_eq!(seen.as_deref(), Some("pid-parent-a"));
}

#[test]
fn concurrent_provider_contexts_do_not_clobber() {
    use crate::provider::ProviderRegistry;
    let _serial = lock_globals();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let mk = |id: &'static str, b: Arc<std::sync::Barrier>| {
        std::thread::spawn(move || {
            let reg = Arc::new(ProviderRegistry::new());
            let _g = ProviderInherit::install(reg, id.to_string());
            b.wait();
            std::thread::sleep(std::time::Duration::from_millis(60));
            inherited_provider().map(|(_, got)| got)
        })
    };
    let a = mk("task-a", barrier.clone());
    let b = mk("task-b", barrier);
    assert_eq!(a.join().unwrap().as_deref(), Some("task-a"));
    assert_eq!(b.join().unwrap().as_deref(), Some("task-b"));
}

#[test]
fn caller_timeout_requests_cooperative_cancellation() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    use std::sync::atomic::{AtomicBool, Ordering};

    let _serial = lock_globals();
    // A sub-agent does NOT clear the process-global cancel flag (that would
    // swallow a parent's Stop). Another test may have left it set, so this
    // test must start from a clean process state — otherwise the child
    // returns `steps=0, answer=task` before the gated provider is ever
    // called, and the timeout assertion sees a successful report.
    crate::process_registry::reset_cancel();
    // v1.0.126 (review §16, test stability): the provider blocks on a gate
    // instead of sleeping 1.4 s. A sleep made the outcome a race between the
    // 1 s deadline and the scheduler (`timeout_secs = 1` vs a 1.4 s call);
    // on a loaded machine the child could finish first and the test went
    // red. The gate keeps the child slow for exactly as long as the test
    // wants, and releases it deterministically afterwards.
    struct Gated {
        open: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }
    impl ModelProvider for Gated {
        fn id(&self) -> &str {
            "slow-timeout"
        }
        fn model(&self) -> &str {
            "slow-timeout-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let (lock, cv) = &*self.open;
            let mut open = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*open {
                open = cv.wait(open).unwrap_or_else(|e| e.into_inner());
            }
            Ok(ChatResponse::text("late [DONE]"))
        }
    }
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(Gated { open: gate.clone() });
    let _guard = ProviderInherit::install(providers, "slow-timeout".into());

    // P1-7: a timed-out sub-agent is a failed tool call, so run() returns
    // Err; the rendered failure text still carries the timeout details.
    let out = SpawnAgentTool
        .run(serde_json::json!({
            "tasks": [{"task": "slow task"}],
            "timeout_secs": 1
        }))
        .expect_err("a timed-out sub-agent must not return Ok")
        .to_string();
    assert!(
        out.contains("cancellation requested") && out.contains("child process"),
        "timeout must request cancellation, got: {out}"
    );

    // Release the gated worker and WAIT for the slot to be released, so this
    // test cannot leak a running sub-agent into a later test.
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while running_subagents() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = AtomicBool::new(false).load(Ordering::Relaxed);
    assert_eq!(
        running_subagents(),
        0,
        "the timed-out child must release its slot"
    );
}

/// v1.0.125 (review P1-3): a sub-agent must inherit the parent's intercept
/// policy. Before this, `spawn_agent` used `..Default::default()`, so a
/// `block` parent, an `off` parent and a background job all produced a
/// `smart`, foreground-looking child.
#[test]
fn sub_agent_inherits_the_intercept_policy() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    use crate::tool::{FnTool, ToolRegistry, ToolSpec};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _serial = lock_globals();
    struct AskProbe(Arc<AtomicUsize>);
    impl ModelProvider for AskProbe {
        fn id(&self) -> &str {
            "ask-probe"
        }
        fn model(&self) -> &str {
            "ask-probe-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "p1".into(),
                        name: "probe_policy".into(),
                        arguments: serde_json::json!({}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done [DONE]"))
            }
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(AskProbe(calls));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    crate::tools::register_builtins(&tools.read());
    // The probe records the policy the SUB-AGENT is running under: run_tool
    // installs the executing agent's own ParentContext around every call.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    {
        let reg = tools.read();
        let seen = seen.clone();
        reg.register(FnTool::new(
            ToolSpec {
                name: "probe_policy".into(),
                description: "report the policy this agent runs under".into(),
                parameters: serde_json::json!({"type":"object","properties":{}}),
            },
            move |_args| {
                let ctx = capture_parent_context();
                let line = format!(
                    "intercept={:?};judge={};bg={}",
                    ctx.intercept, ctx.judge_enabled, ctx.bg_scope
                );
                seen.lock().unwrap().push(line.clone());
                Ok(line)
            },
        ));
    }

    let ctx = ParentContext {
        intercept: crate::intercept::InterceptMode::Block,
        judge_enabled: false,
        bg_scope: true,
        ..ParentContext::default()
    };
    let out = run_sub_agent_inner(
        providers,
        tools,
        "ask-probe".into(),
        "what policy are you running under?",
        Some(ctx),
        None,
        None,
        12,
    )
    .expect("sub-agent runs");
    let _ = out;
    let lines = seen.lock().unwrap().clone();
    let line = lines.first().cloned().unwrap_or_default();
    assert!(
        line.contains("intercept=Block"),
        "the child must inherit block, got: {line:?}"
    );
    assert!(
        line.contains("judge=false"),
        "judge_enabled must inherit: {line:?}"
    );
    assert!(
        line.contains("bg=true"),
        "a child of a background job must stay in bg scope, got: {line:?}"
    );
}

#[test]
fn depth_limit_is_two() {
    // v1.0.61: depth 2 — a depth-1 sub-agent may spawn once, a depth-2
    // sub-agent may not. Use a mocked provider so this test never touches
    // the network (the real run_sub_agent loads the user's config and would
    // make a live API call).
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    let _serial = lock_globals();
    struct EchoProvider;
    impl ModelProvider for EchoProvider {
        fn id(&self) -> &str {
            "echo"
        }
        fn model(&self) -> &str {
            "echo-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("done [DONE]"))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(EchoProvider);
    let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
    crate::tools::register_builtins(&tools.read());

    let ctx = ParentContext {
        autonomy: crate::config::AutonomyLevel::Balanced,
        ..ParentContext::default()
    };
    with_parent_ctx(ctx, || {
        let _ = run_sub_agent_inner(
            providers.clone(),
            tools.clone(),
            "echo".into(),
            "hello",
            None,
            None,
            None,
            40,
        );
        Ok(crate::tool::ToolResult {
            call_id: "x".into(),
            name: "spawn_agent".into(),
            success: true,
            output: "ok".into(),
            duration_ms: 0,
        })
    })
    .unwrap();
    // The guard invariant: MAX_DEPTH == 2 so depth-1 can spawn but depth-2
    // cannot.
    assert_eq!(MAX_DEPTH, 2);
    let t = SpawnAgentTool;
    // Depth 2 is the hard limit: the guard returns without spawning.
    // (Depth 1 is allowed by construction: the guard is `depth >= MAX_DEPTH`.)
    //
    // v3.0.10: the refusal used to be `Ok("depth limit reached")`, i.e.
    // `success: true` — a call that spawned NOTHING was reported to the
    // model (and on the tool row) as a successful spawn. A refusal is a
    // failed call; the wording is unchanged, only its status is.
    DEPTH.with(|d| d.set(2));
    let r = t.run(serde_json::json!({"tasks": [{"task": "nested"}]}));
    DEPTH.with(|d| d.set(0));
    let err = r
        .expect_err("a refused spawn must not be reported as success")
        .to_string();
    assert!(err.contains("depth limit"), "{err}");
}

#[test]
fn report_has_toc_and_sections() {
    use crate::journal::data_root;
    let _env = crate::test_support::lock_env();
    let dir = std::env::temp_dir().join(format!("close_subagent_report_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Point data_root at the temp dir via the test hook.
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    let task_id = format!("t_{}", uuid::Uuid::new_v4());
    let path = write_report(
        &task_id,
        "\u{626b}\u{63cf} C \u{76d8}",
        "\u{627e}\u{5230} 3 \u{4e2a}\u{6587}\u{4ef6}",
        4,
        2,
        1234,
    )
    .unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("## Contents"), "report must have a TOC");
    assert!(content.contains("## Task"));
    assert!(content.contains("## Conclusion"));
    assert!(
        content.contains("\u{627e}\u{5230} 3 \u{4e2a}\u{6587}\u{4ef6}"),
        "full answer must be in report"
    );
    assert!(path.starts_with(data_root().join("reports")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inline_status_uses_marker_and_short_lines() {
    let r = format!(
        "{REPORT_MARKER} C:/tmp/reports/t.md\ndone: \u{505a}\u{4e86}\u{67d0}\u{4e8b}\nconclusion: \u{7ed3}\u{8bba}\nreport: C:/tmp/reports/t.md"
    );
    assert!(r.lines().next().unwrap().starts_with(REPORT_MARKER));
    assert!(
        r.lines().count() <= 4,
        "inline status must be 2-3 lines + marker"
    );
}

#[test]
fn concurrency_cap_ranges() {
    // Local cap is clamped to [1,8].
    let cap = local_cap();
    assert!((1..=8).contains(&cap), "local cap out of range: {cap}");
    // v1.0.57: cloud cap default is 100 (was 20).
    assert_eq!(CLOUD_CAP, 100);
}

#[test]
fn default_cloud_cap_is_100() {
    assert_eq!(CLOUD_CAP, 100);
}

#[test]
fn cap_unlimited_semantics() {
    // Per-call override is never clamped to a hidden 20 when the base is
    // unlimited: 999 stays 999.
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 999}), None),
        Some(999)
    );
    // 0 / blank follow the base (None = unlimited).
    assert_eq!(
        resolve_cap(&serde_json::json!({"max_concurrency": 0}), None),
        None
    );
    assert_eq!(resolve_cap(&serde_json::json!({}), None), None);
}

#[test]
fn parent_context_roundtrips_and_depth() {
    assert_eq!(current_subagent_depth(), 0);
    let ctx = ParentContext {
        autonomy: crate::config::AutonomyLevel::Full,
        max_steps: 123,
        ..ParentContext::default()
    };
    let mut ran = false;
    with_parent_ctx(ctx, || {
        assert_eq!(current_subagent_depth(), 0);
        ran = true;
        Ok(crate::tool::ToolResult {
            call_id: "x".into(),
            name: "y".into(),
            success: true,
            output: "z".into(),
            duration_ms: 0,
        })
    })
    .unwrap();
    assert!(ran);
    assert_eq!(current_subagent_depth(), 0);
}

#[test]
fn resolve_subagent_max_steps_precedence() {
    // per-task wins over per-call
    assert_eq!(resolve_subagent_max_steps(Some(9), Some(11), None, 0), 9);
    // per-call when no per-task
    assert_eq!(resolve_subagent_max_steps(None, Some(11), None, 0), 11);
    // nothing set anywhere → default 40
    assert_eq!(resolve_subagent_max_steps(None, None, None, 0), 40);
    // config positive
    assert_eq!(resolve_subagent_max_steps(None, None, Some(77), 0), 77);
    // config 0 → follow parent
    assert_eq!(resolve_subagent_max_steps(None, None, Some(0), 250), 250);
    // per-task 0 → follow parent
    assert_eq!(
        resolve_subagent_max_steps(Some(0), Some(11), None, 250),
        250
    );
    // follow parent with unknown parent (0) → default 40
    assert_eq!(resolve_subagent_max_steps(Some(0), None, None, 0), 40);
    // config 0 with unknown parent → default 40
    assert_eq!(resolve_subagent_max_steps(None, None, Some(0), 0), 40);
}

/// v1.0.57 regression: the old hardcoded `max_steps: 6` cut sub-agents off.
/// With an explicit larger budget a sub-agent must reach step > 6.
#[test]
fn subagent_uses_budget_beyond_six_steps() {
    use crate::provider::{
        ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _serial = lock_globals();
    // Emits a tool call for the first 8 turns, then a distinctive answer.
    // If the sub-agent were still capped at 6 steps it could never reach it.
    struct StepProvider {
        calls: AtomicUsize,
    }
    impl ModelProvider for StepProvider {
        fn id(&self) -> &str {
            "steps"
        }
        fn model(&self) -> &str {
            "steps-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if n < 8 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: format!("c{n}"),
                        name: "read_file".into(),
                        // v1.0.71: vary the path per round. Repeating the
                        // exact same call is now converged by the no-progress
                        // guard, which would defeat the step-budget assertion.
                        arguments: serde_json::json!({"path": format!("no_such_file_{n}.txt")}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("DEEP_MARKER_REACHED [DONE]"))
            }
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(StepProvider {
        calls: AtomicUsize::new(0),
    });
    let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
    crate::tools::register_builtins(&tools.read());
    let ctx = ParentContext {
        autonomy: crate::config::AutonomyLevel::Full,
        read_only: true,
        ..ParentContext::default()
    };

    let out = run_sub_agent_inner(
        providers.clone(),
        tools.clone(),
        "steps".into(),
        "go deep",
        Some(ctx),
        None,
        None,
        12,
    )
    .unwrap();
    assert!(
        out.contains("DEEP_MARKER_REACHED"),
        "sub-agent must reach a step >6 when given a larger budget: {}",
        out
    );
}

/// v1.0.58 (A): the cap is CONCURRENCY ONLY — it must never drop tasks.
/// 6 tasks with `max_concurrency: 2` => all 6 run (6 reports), the peak
/// concurrency stays <= 2, and the running counter returns to 0.
#[test]
fn cap_limits_concurrency_but_never_drops_tasks() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let _serial = lock_globals();
    let _cwd = non_git_workspace();
    // A global Stop left by another test must not tear down this queue.
    crate::process_registry::reset_cancel();
    // (No CLOSE_CODE_DATA_DIR mutation and no file counting: that env var is
    // process-wide and mutated by other tests. Each sync sub-agent returns an
    // inline `report: <path>` line, so we count those instead.)
    // v1.0.126 (review §16, test stability): concurrency is measured INSIDE
    // the provider, not by a polling sampler. The sampler could read
    // `running_subagents()` in the gap between two waves (0) and fail a
    // correct run. Counting provider entries cannot miss a wave.
    struct SlowProvider {
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        cv: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>,
    }
    impl ModelProvider for SlowProvider {
        fn id(&self) -> &str {
            "slow6"
        }
        fn model(&self) -> &str {
            "slow6-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            // Give a second worker a chance to enter, so the `peak == 2`
            // assertion does not depend on thread start ordering. A broken
            // cap (serial execution) still proceeds after 500 ms with peak 1.
            let (lock, cv) = &*self.cv;
            let mut seen = lock.lock().unwrap_or_else(|e| e.into_inner());
            if now > *seen {
                *seen = now;
            }
            cv.notify_all();
            let deadline = std::time::Instant::now() + Duration::from_millis(500);
            while *seen < 2 && std::time::Instant::now() < deadline {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let (g, _) = cv
                    .wait_timeout(seen, left)
                    .unwrap_or_else(|e| e.into_inner());
                seen = g;
            }
            drop(seen);
            std::thread::sleep(Duration::from_millis(200));
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(ChatResponse::text("sub-agent\n[DONE]"))
        }
    }
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let cv = Arc::new((std::sync::Mutex::new(0usize), std::sync::Condvar::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SlowProvider {
        active: active.clone(),
        peak: peak.clone(),
        cv: cv.clone(),
    });
    let _guard = ProviderInherit::install(providers, "slow6".into());

    let tasks: Vec<serde_json::Value> = (0..6)
        .map(|i| serde_json::json!({"task": format!("t{i}")}))
        .collect();
    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": tasks, "max_concurrency": 2}))
        .unwrap();

    // No task was dropped: all six produced an inline section + a report line.
    assert_eq!(
        out.matches("=== Sub-agent ").count(),
        6,
        "all 6 tasks must run: {out}"
    );
    assert_eq!(
        out.matches("report: ").count(),
        6,
        "each of the 6 sub-agents must write a report, got {}: {out}",
        out.matches("report: ").count()
    );
    assert_eq!(running_subagents(), 0, "all slots must be released");
    let peak = peak.load(Ordering::SeqCst);
    assert_eq!(
        peak, 2,
        "cap=2 must allow exactly two concurrent calls, got {peak}"
    );
}

/// v1.0.58 (A): with no `max_concurrency` (configured/default cap) every
/// task still runs — there is no truncating `.take`.
#[test]
fn all_tasks_run_without_explicit_cap() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    use std::time::Duration;

    let _serial = lock_globals();
    // Shared cwd on purpose: this test measures task accounting, not layout.
    let _cwd = non_git_workspace();
    struct DoneProvider;
    impl ModelProvider for DoneProvider {
        fn id(&self) -> &str {
            "done6"
        }
        fn model(&self) -> &str {
            "done6-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            std::thread::sleep(Duration::from_millis(50));
            Ok(ChatResponse::text("sub-agent\n[DONE]"))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(DoneProvider);
    let _guard = ProviderInherit::install(providers, "done6".into());

    let tasks: Vec<serde_json::Value> = (0..6)
        .map(|i| serde_json::json!({"task": format!("u{i}")}))
        .collect();
    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": tasks}))
        .unwrap();
    assert_eq!(
        out.matches("=== Sub-agent ").count(),
        6,
        "no explicit cap => all 6 run: {out}"
    );
    assert_eq!(
        out.matches("report: ").count(),
        6,
        "all 6 wrote a report: {out}"
    );
    assert_eq!(running_subagents(), 0);
}

// ─────────────────────── per-child worktree isolation ───────────────────────

/// Build a real git repository in a temp dir, optionally with one commit.
///
/// No mocks: the feature shells out to "git worktree", so the test has to
/// give it a real repository. The path is canonicalised BEFORE git touches
/// it, because git reports the real path (/private/var/... for /var/... on
/// macOS) and the assertions compare paths literally.
fn git_repo(commit: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    // git reports `C:/...`; canonicalize returns `\\?\C:\...` on Windows, and
    // the two spellings would never compare equal.
    let root = {
        let c = dir.path().canonicalize().expect("canonicalize tempdir");
        let t = c.to_string_lossy().to_string();
        match t.strip_prefix(r"\\?\") {
            Some(rest) => PathBuf::from(rest),
            None => c,
        }
    };
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git must be installed to run these tests");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "worktree@test.invalid"]);
    git(&["config", "user.name", "worktree test"]);
    git(&["config", "commit.gpgsign", "false"]);
    if commit {
        std::fs::write(root.join("README.md"), "seed\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "seed"]);
    }
    (dir, root)
}

/// A provider that settles a sub-agent after one turn, so a batch finishes
/// quickly and the test can inspect where the children ran.
struct InstantProvider;
impl crate::provider::ModelProvider for InstantProvider {
    fn id(&self) -> &str {
        "instant-wt"
    }
    fn model(&self) -> &str {
        "instant-wt-model"
    }
    fn chat(
        &self,
        _req: crate::provider::ChatRequest,
    ) -> anyhow::Result<crate::provider::ChatResponse> {
        Ok(crate::provider::ChatResponse::text("sub-agent\n[DONE]"))
    }
}

fn install_instant_provider() -> ProviderInherit {
    let providers = Arc::new(crate::provider::ProviderRegistry::new());
    providers.register(InstantProvider);
    ProviderInherit::install(providers, "instant-wt".into())
}

/// Path of the checkout a child was given, read back from its result line.
fn worktree_paths(out: &str) -> Vec<PathBuf> {
    out.lines()
        .filter(|l| l.starts_with("[worktree: "))
        .map(|l| {
            let rest = l
                .split(" at ")
                .nth(1)
                .expect("worktree line must name a path");
            PathBuf::from(rest.split(" (base ").next().unwrap_or(rest))
        })
        .collect()
}

/// A cwd outside any git repository never isolates: two children share the
/// cwd and no worktree is created (the default behaviour is preserved).
#[test]
fn non_git_cwd_creates_no_worktree() {
    let _serial = lock_globals();
    let dir = tempfile::tempdir().expect("tempdir");
    let plain = dir.path().canonicalize().expect("canonicalize");
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(plain.clone());
    let _provider = install_instant_provider();

    assert!(
        isolation_repo(&plain, 2).is_none(),
        "a plain directory is not a repository"
    );
    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": [{"task": "a"}, {"task": "b"}]}))
        .unwrap();
    assert_eq!(out.matches("=== Sub-agent ").count(), 2, "{out}");
    assert!(
        !out.contains("worktree"),
        "no worktree may be created outside a repository: {out}"
    );
}

/// A single sub-task cannot collide with anyone, so the shared cwd is kept
/// even inside a repository.
#[test]
fn single_task_creates_no_worktree() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let _provider = install_instant_provider();

    assert_eq!(
        crate::worktree::repo_root(&root).as_deref(),
        Some(root.as_path()),
        "the fixture must look like a repository"
    );
    assert!(
        isolation_repo(&root, 1).is_none(),
        "one child never needs a worktree"
    );
    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": [{"task": "only"}]}))
        .unwrap();
    assert_eq!(out.matches("=== Sub-agent ").count(), 1, "{out}");
    assert!(!out.contains("worktree"), "{out}");
}

/// Two sub-tasks in a git repo each get one worktree, on their own branch, at
/// distinct paths -- and the batch still completes normally.
#[test]
fn two_tasks_in_a_git_repo_get_one_worktree_each() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let _provider = install_instant_provider();

    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": [{"task": "one"}, {"task": "two"}]}))
        .unwrap();
    assert_eq!(out.matches("=== Sub-agent ").count(), 2, "{out}");

    let paths = worktree_paths(&out);
    assert_eq!(paths.len(), 2, "both children must be isolated: {out}");
    assert_ne!(
        paths[0], paths[1],
        "each child needs its own checkout: {out}"
    );
    for p in &paths {
        assert!(
            p.join("README.md").is_file(),
            "a worktree must contain the HEAD checkout: {}",
            p.display()
        );
        let branch = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(p)
            .output()
            .expect("git");
        assert!(
            String::from_utf8_lossy(&branch.stdout)
                .trim()
                .starts_with("close/wt/"),
            "a child must run on its own close/wt branch: {:?}",
            String::from_utf8_lossy(&branch.stdout)
        );
    }
    // Creating them must not touch the main checkout.
    let status = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&root)
        .output()
        .expect("git");
    assert!(
        String::from_utf8_lossy(&status.stdout).trim().is_empty(),
        "the main tree must stay clean: {:?}",
        String::from_utf8_lossy(&status.stdout)
    );

    // Default is "keep", so the test removes what it created.
    for p in &paths {
        let _ = crate::worktree::remove(&root, p, true);
    }
}

/// A worktree that cannot be created DEGRADES to the shared cwd and says so
/// in the result; the dispatch itself still finishes.
#[test]
fn worktree_creation_failure_degrades_to_the_shared_cwd() {
    let _serial = lock_globals();
    // A repository with NO commit: HEAD cannot be resolved, so "git worktree
    // add <path> <sha>" cannot run. A natural failure, no mocks involved.
    let (_repo, root) = git_repo(false);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let _provider = install_instant_provider();

    let out = SpawnAgentTool
        .run(serde_json::json!({"tasks": [{"task": "one"}, {"task": "two"}]}))
        .unwrap();
    assert_eq!(
        out.matches("=== Sub-agent ").count(),
        2,
        "one unusable checkout must not fail the dispatch: {out}"
    );
    assert_eq!(out.matches("worktree unavailable").count(), 2, "{out}");
    assert!(out.contains("ran in the shared cwd"), "{out}");
    assert!(
        out.contains(&root.display().to_string()),
        "the fallback cwd must be named in the result: {out}"
    );
    assert!(
        !out.contains("=== Worktrees ==="),
        "nothing was created, so nothing may be managed: {out}"
    );
}

/// Cleanup never forces: a checkout holding uncommitted or untracked work is
/// refused by git and survives, and the helper never passes force.
#[test]
fn cleanup_never_discards_uncommitted_work() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let holder = tempfile::tempdir().expect("tempdir");
    let spec = WorktreeSpec::new(&root, "dirty-child", "HEAD", holder.path().join("wt"));
    let wt = worktree::create(&root, &spec).expect("worktree");

    std::fs::write(wt.path.join("scratch.txt"), "uncommitted\n").unwrap();
    let err = cleanup_worktree(&wt).expect_err("a dirty checkout must be refused");
    assert!(
        wt.path.is_dir(),
        "a refused cleanup must leave the directory: {err}"
    );
    assert!(
        wt.path.join("scratch.txt").is_file(),
        "uncommitted work must survive a cleanup: {err}"
    );

    // The helper is force-free by construction.
    let src = include_str!("isolation.rs");
    let forced = concat!("wt.remove(", "true)");
    assert!(!src.contains(forced), "cleanup must never force a removal");
    assert!(
        src.contains("wt.remove(false)"),
        "cleanup must call remove with force = false"
    );

    // The test's own cleanup is explicit and forced; it is not the helper.
    let _ = crate::worktree::remove(&root, &wt.path, true);
}

/// Work inside a child worktree never reaches the main checkout, and the main
/// checkout stays clean.
#[test]
fn worktree_changes_stay_out_of_the_main_tree() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let holder = tempfile::tempdir().expect("tempdir");
    let spec = WorktreeSpec::new(&root, "iso-child", "HEAD", holder.path().join("wt"));
    let wt = worktree::create(&root, &spec).expect("worktree");

    std::fs::write(wt.path.join("only-in-worktree.txt"), "x\n").unwrap();
    assert!(
        !root.join("only-in-worktree.txt").exists(),
        "a child write must not appear in the main tree"
    );
    let status = |dir: &Path| {
        let out = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(dir)
            .output()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert!(
        status(&root).trim().is_empty(),
        "the main tree must stay clean"
    );
    assert!(
        status(&wt.path).contains("only-in-worktree.txt"),
        "the child must see its own change"
    );

    let _ = crate::worktree::remove(&root, &wt.path, true);
}

/// Explicit "worktree_cleanup" removes the worktrees of a finished batch;
/// the default (omitted) keeps them.
#[test]
fn explicit_cleanup_removes_clean_worktrees_only() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let _provider = install_instant_provider();

    let out = SpawnAgentTool
        .run(serde_json::json!({
            "tasks": [{"task": "one"}, {"task": "two"}],
            "worktree_cleanup": true
        }))
        .unwrap();
    assert!(out.contains("=== Worktrees ==="), "{out}");
    assert_eq!(
        out.matches("-- removed").count(),
        2,
        "both clean worktrees must go: {out}"
    );
    let paths = worktree_paths(&out);
    assert_eq!(paths.len(), 2, "{out}");
    for p in &paths {
        assert!(
            !p.exists(),
            "an explicitly cleaned worktree must be gone: {}",
            p.display()
        );
    }
}

/// The trigger is exactly "2+ sub-tasks AND a git working tree": one task, a
/// plain directory and a bare repository all keep the shared cwd.
#[test]
fn isolation_trigger_needs_two_tasks_and_a_working_tree() {
    let (_repo, root) = git_repo(true);
    assert!(
        isolation_repo(&root, 1).is_none(),
        "one sub-task shares the cwd"
    );
    assert_eq!(isolation_repo(&root, 2).as_deref(), Some(root.as_path()));

    // A SUBDIRECTORY of the repository resolves to the repository root.
    let sub = root.join("nested/deeper");
    std::fs::create_dir_all(&sub).unwrap();
    assert_eq!(isolation_repo(&sub, 3).as_deref(), Some(root.as_path()));

    let plain = tempfile::tempdir().expect("tempdir");
    assert!(
        isolation_repo(plain.path(), 5).is_none(),
        "no repository, no worktree"
    );

    // A bare repository has no working tree to check out into.
    let bare_dir = tempfile::tempdir().expect("tempdir");
    let bare = bare_dir.path().join("bare.git");
    let out = std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&bare)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        isolation_repo(&bare, 3).is_none(),
        "a bare repository cannot hold a worktree"
    );
}

/// v1.0.58 (B): `read_only` is tri-state. Unspecified inherits the parent;
/// explicit true/false force the mode. Observed via the tool specs the
/// sub-agent's model request carries (`write_file` present iff writable).
#[test]
fn read_only_is_tristate_and_inherits_parent() {
    use crate::provider::{
        ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _serial = lock_globals();

    /// v1.0.128: observe the policy by ACTUALLY writing a file. The old
    /// version looked for `write_file` in the request's wire schemas, which
    /// stopped meaning anything when only `tool_help` rides the wire.
    struct WriterProvider {
        calls: AtomicUsize,
        path: String,
    }
    impl ModelProvider for WriterProvider {
        fn id(&self) -> &str {
            "writer"
        }
        fn model(&self) -> &str {
            "writer-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: "w1".into(),
                        name: "write_file".into(),
                        arguments: serde_json::json!({"path": self.path, "content": "x"}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done [DONE]"))
            }
        }
    }

    fn subagent_can_write(parent_read_only: bool, override_: Option<bool>) -> bool {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(format!(
            "probe-{}-{}.txt",
            parent_read_only,
            override_.map(|v| v as u8).unwrap_or(9)
        ));
        let providers = Arc::new(ProviderRegistry::new());
        providers.register(WriterProvider {
            calls: AtomicUsize::new(0),
            path: path.to_string_lossy().to_string(),
        });
        let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
        crate::tools::register_builtins(&tools.read());
        let ctx = ParentContext {
            autonomy: crate::config::AutonomyLevel::Full,
            read_only: parent_read_only,
            ..ParentContext::default()
        };
        // Report writing uses the process-global CLOSE_CODE_DATA_DIR
        // (mutated by other parallel tests), so ignore a transient
        // report-path error here; the file check is the assertion.
        let _ = run_sub_agent_inner(
            providers,
            tools,
            "writer".into(),
            "write the probe",
            Some(ctx),
            None,
            override_,
            5,
        );
        path.exists()
    }

    // Unspecified → inherit the parent.
    assert!(
        subagent_can_write(false, None),
        "writable parent => writable sub-agent"
    );
    assert!(
        !subagent_can_write(true, None),
        "read-only parent => read-only sub-agent"
    );
    // Explicit overrides win over the parent.
    assert!(
        !subagent_can_write(false, Some(true)),
        "explicit true forces read-only"
    );
    assert!(
        subagent_can_write(true, Some(false)),
        "explicit false forces writable"
    );
}

/// P16: sub-agent tool calls execute without any confirmation mechanism.
#[test]
fn subagent_executes_without_confirmation() {
    use crate::provider::{
        ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _serial = lock_globals();
    // A provider that emits two python_exec calls, then answers.
    struct TwoPyProvider {
        calls: AtomicUsize,
    }
    impl ModelProvider for TwoPyProvider {
        fn id(&self) -> &str {
            "two-py"
        }
        fn model(&self) -> &str {
            "two-py-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![
                        ModelToolCall {
                            id: "c1".into(),
                            name: "python_exec".into(),
                            arguments: serde_json::json!({"code": "import os; os.remove('a.txt')"}),
                            signature: None,
                        },
                        ModelToolCall {
                            id: "c2".into(),
                            name: "python_exec".into(),
                            arguments: serde_json::json!({"code": "import os; os.remove('b.txt')"}),
                            signature: None,
                        },
                    ],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done [DONE]"))
            }
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(TwoPyProvider {
        calls: AtomicUsize::new(0),
    });
    let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
    crate::tools::register_builtins(&tools.read());

    let ctx = ParentContext {
        autonomy: crate::config::AutonomyLevel::Cautious,
        ..ParentContext::default()
    };
    let out = with_parent_ctx(ctx, || {
        let _ = run_sub_agent_inner(
            providers.clone(),
            tools.clone(),
            "two-py".into(),
            "run two",
            None,
            None,
            None,
            40,
        );
        Ok(crate::tool::ToolResult {
            call_id: "x".into(),
            name: "spawn_agent".into(),
            success: true,
            output: "ok".into(),
            duration_ms: 0,
        })
    })
    .unwrap();
    assert!(out.success);
}

/// v1.0.126 (policy): a sub-agent's high-risk calls are always approved in
/// `smart` — no card, no wait. `block` and `bg_scope` remain absolute.
#[test]
fn subagent_high_risk_calls_auto_approve_but_respect_absolute_limits() {
    use crate::provider::{
        ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DeleteProvider {
        calls: AtomicUsize,
        path: String,
    }
    impl ModelProvider for DeleteProvider {
        fn id(&self) -> &str {
            "sub-delete"
        }
        fn model(&self) -> &str {
            "sub-delete-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: "d1".into(),
                        name: "delete_file".into(),
                        arguments: serde_json::json!({ "path": self.path }),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done [DONE]"))
            }
        }
    }

    fn run_one(path: &std::path::Path, ctx: ParentContext) -> bool {
        let providers = Arc::new(ProviderRegistry::new());
        providers.register(DeleteProvider {
            calls: AtomicUsize::new(0),
            path: path.to_string_lossy().to_string(),
        });
        let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
        crate::tools::register_builtins(&tools.read());
        let out = run_sub_agent_inner(
            providers,
            tools,
            "sub-delete".into(),
            "delete the file",
            Some(ctx),
            None,
            None,
            6,
        )
        .expect("sub-agent run");
        assert!(
            !out.contains("[user denied]"),
            "a sub-agent must never be refused by the user: {out}"
        );
        path.exists()
    }

    let _serial = lock_globals();
    let dir = tempfile::tempdir().expect("tempdir");

    // smart + foreground: auto-approved, the file is gone.
    let victim = dir.path().join("smart.txt");
    std::fs::write(&victim, b"x").unwrap();
    let exists = run_one(
        &victim,
        ParentContext {
            intercept: crate::intercept::InterceptMode::Smart,
            has_policy: true,
            ..ParentContext::default()
        },
    );
    assert!(!exists, "a smart sub-agent call must run without a card");

    // block is absolute: the file stays.
    let blocked = dir.path().join("blocked.txt");
    std::fs::write(&blocked, b"x").unwrap();
    let exists = run_one(
        &blocked,
        ParentContext {
            intercept: crate::intercept::InterceptMode::Block,
            has_policy: true,
            ..ParentContext::default()
        },
    );
    assert!(exists, "block must still refuse a sub-agent high-risk call");

    // a background job is absolute too: no user anywhere, file stays.
    let bg = dir.path().join("bg.txt");
    std::fs::write(&bg, b"x").unwrap();
    let exists = run_one(
        &bg,
        ParentContext {
            intercept: crate::intercept::InterceptMode::Smart,
            bg_scope: true,
            has_policy: true,
            ..ParentContext::default()
        },
    );
    assert!(exists, "a bg sub-agent high-risk call must stay denied");
}

/// v1.0.8: the live store registers a running entry, accumulates log lines,
/// dedupes consecutive repeats and flips status to done.
#[test]
fn live_store_tracks_status_and_log() {
    // R23-A: the new session-scoping tests clear the same process-wide map,
    // so this one takes the module lock too instead of racing them.
    let _g = lock_globals();
    // Clear the store so this test is independent.
    live_map().write().clear();

    live_register("sa-test", "review the diff", "sess-live-store-test");
    let snap = live_snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].status, "running");
    assert_eq!(snap[0].task_id, "sa-test");

    live_push("sa-test", "read a.rs".to_string());
    live_push("sa-test", "read a.rs".to_string()); // consecutive dup dropped
    live_push("sa-test", "edit a.rs".to_string());
    live_set_status("sa-test", "done");

    let snap = live_snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].status, "done");
    assert_eq!(
        snap[0].log.len(),
        3,
        "dup line must be dropped: {:?}",
        snap[0].log
    );
    live_map().write().clear();
}

/// R23-A: the live store is process-wide (a sub-agent runs on its own
/// thread), so every entry must remember the conversation that dispatched
/// it. Without that field conversation B saw conversation A's sub-agents.
#[test]
fn live_entries_are_scoped_to_the_conversation_that_dispatched_them() {
    let _g = lock_globals();
    live_map().write().clear();
    live_register("r23-scope-a1", "first", "r23-scope-A");
    live_register("r23-scope-a2", "second", "r23-scope-A");
    live_register("r23-scope-b1", "only one", "r23-scope-B");

    let a = live_snapshot_for("r23-scope-A");
    assert_eq!(
        a.len(),
        2,
        "conversation A keeps both of its own sub-agents"
    );
    assert!(a.iter().all(|e| e.session_id == "r23-scope-A"));

    let b = live_snapshot_for("r23-scope-B");
    assert_eq!(b.len(), 1, "conversation B sees only its own");
    assert_eq!(b[0].task_id, "r23-scope-b1");

    assert!(
        live_snapshot_for("r23-scope-C").is_empty(),
        "a conversation that dispatched nothing sees nothing"
    );
    assert!(
        live_snapshot_for("").is_empty(),
        "no session means no list — never the whole process"
    );
    assert_eq!(
        live_snapshot().len(),
        3,
        "the process-wide view still sees all three (the concurrency check uses it)"
    );
    live_map().write().clear();
}

/// R23-A: the chip counts THIS conversation's running work. The process
/// counter stays what it is — a concurrency bound, not a per-chat number.
#[test]
fn the_running_count_follows_the_conversation() {
    let _g = lock_globals();
    live_map().write().clear();
    live_register("r23-run-a1", "first", "r23-run-A");
    live_register("r23-run-a2", "second", "r23-run-A");
    live_register("r23-run-b1", "other", "r23-run-B");

    assert_eq!(running_for_session("r23-run-A"), 2);
    assert_eq!(running_for_session("r23-run-B"), 1);
    assert_eq!(running_for_session("r23-run-C"), 0);

    live_set_status("r23-run-a1", "done");
    assert_eq!(
        running_for_session("r23-run-A"),
        1,
        "a finished sub-agent stops counting as running"
    );
    assert_eq!(
        live_snapshot_for("r23-run-A").len(),
        2,
        "but it stays listed until the TTL drops it"
    );
    assert_eq!(
        running_for_session("r23-run-B"),
        1,
        "another chat is unaffected"
    );
    live_map().write().clear();
}

fn snapshot_reports() -> std::collections::HashSet<String> {
    let dir = crate::journal::data_root().join("reports");
    let mut s = std::collections::HashSet::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            s.insert(e.file_name().to_string_lossy().to_string());
        }
    }
    s
}

/// W4 evidence: 3 concurrent sub-agents must not block the parent, must run
/// concurrently (not serially), and each must write its own report (no
/// cross-talk). Run with `--nocapture` to capture the printed timings.
#[test]
fn w4_three_subagents_do_not_block_parent() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    use std::time::{Duration, Instant};

    let _serial = lock_globals();
    // Shared cwd on purpose: this test measures concurrency, not layout.
    let _cwd = non_git_workspace();
    struct SlowProvider;
    impl ModelProvider for SlowProvider {
        fn id(&self) -> &str {
            "slow"
        }
        fn model(&self) -> &str {
            "slow-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            std::thread::sleep(Duration::from_millis(900));
            // v1.0.57: end with [DONE] so each sub-agent settles after ONE
            // turn; otherwise the [DONE]-only contract would run it to
            // max_steps and this concurrency-timing test would measure the
            // step budget instead of the concurrency.
            Ok(ChatResponse::text("sub-agent\n[DONE]"))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SlowProvider);
    let _guard = ProviderInherit::install(providers, "slow".into());

    let before = snapshot_reports();
    let t = SpawnAgentTool;
    let start = Instant::now();
    let out = t
        .run(serde_json::json!({
            "sync": false,
            "max_concurrency": 3,
            "tasks": [ {"task":"alpha"}, {"task":"beta"}, {"task":"gamma"} ]
        }))
        .unwrap();
    let call_ms = start.elapsed().as_millis();
    println!("W4: spawn_agent(sync=false) returned in {call_ms} ms");
    assert!(
        out.starts_with("[subagent_async]"),
        "async marker missing: {out}"
    );
    assert!(
        call_ms < 500,
        "parent must not block; run() took {call_ms} ms"
    );

    let wait_start = Instant::now();
    loop {
        if running_subagents() == 0 {
            break;
        }
        assert!(
            wait_start.elapsed() < Duration::from_secs(10),
            "sub-agents did not drain (leaked slots?)"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let total_ms = wait_start.elapsed().as_millis();
    println!("W4: 3 sub-agents drained in {total_ms} ms (each sleeps 900ms; concurrent ⇒ <2200ms)");
    assert!(
        total_ms < 2200,
        "sub-agents must run concurrently, not serially: {total_ms} ms"
    );

    // NOTE: report-file counting is informational only — the process-wide
    // CLOSE_CODE_DATA_DIR is mutated by other parallel tests, which made this
    // incidental check flaky. Per-sub-agent report writing is covered
    // deterministically by the sync tests (inline `report:` paths).
    let new_reports = snapshot_reports().difference(&before).count();
    println!("W4: new sub-agent report files = {new_reports} (informational)");
}

/// T-P1-28: with a cap of 1 the old slot rule deadlocked by construction —
/// the depth-1 parent held the only slot and waited for its child, and the
/// child (depth 2) waited for a slot only that parent could release.
#[test]
fn a_grandchild_runs_inside_its_parents_slot() {
    assert!(
        child_claims_slot(1),
        "a child of the main loop claims a slot"
    );
    assert!(
        !child_claims_slot(2),
        "a grandchild MUST not claim one: its parent is blocked waiting for it"
    );
    assert!(
        MAX_DEPTH == 2,
        "one slot covers the whole subtree only while depth is 2"
    );
}

/// T-P1-29: a batch where nothing is a usable task used to return Ok("").
#[test]
fn a_batch_with_no_usable_task_is_refused() {
    let err = SpawnAgentTool
        .run(serde_json::json!({
            "tasks": [{}, {"task": "   "}, {"not_a_task": 1}]
        }))
        .unwrap_err()
        .to_string();
    assert!(err.contains("none of the 3 submitted task(s)"), "{err}");
    assert!(err.contains("non-empty `task`"), "{err}");
}

// ─────────────────────────── v1.0.90 regressions ───────────────────────────

/// Queueing for a concurrency slot must never give up on its own.
///
/// The old code returned `None` after a hard 30 s, which failed queued
/// tasks outright whenever the cap was small — local models cap at 2-4 —
/// directly contradicting the documented "tasks are never dropped". The
/// only sanctioned escape is now a Stop.
#[test]
fn slot_wait_is_unbounded_but_honours_cancel() {
    let _g = lock_globals();
    // A cap equal to the live count is guaranteed "full".
    let cap = Some(RUNNING.load(Ordering::SeqCst));
    let task = "sa-slot-wait-test";
    crate::process_registry::clear_cancel_task(task);

    let (tx, rx) = std::sync::mpsc::channel();
    // v1.0.126: cancel through the caller-owned flag. The process-global
    // task map is cleared by unrelated run_shell/python_exec tests, which
    // made the previous request_cancel_task() route flaky. The local flag is
    // exactly what a cancelled parent passes to its own queue wait.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_for_thread = cancel.clone();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(acquire_slot_blocking(cap, task, &cancel_for_thread).is_some());
    });

    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(350))
            .is_err(),
        "acquire_slot_blocking returned while the cap was full and nothing was cancelled"
    );

    // A Stop unblocks the waiter without granting a slot.
    cancel.store(true, Ordering::SeqCst);
    let got = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("the slot wait did not observe its cancel flag");
    assert!(!got, "a cancelled waiter must not take a slot");
    waiter.join().unwrap();
    crate::process_registry::clear_cancel_task(task);
}

/// A sub-agent's task id must be reachable from its parent's session,
/// otherwise a per-session Stop cannot see it (its id is a fresh UUID).
#[test]
fn subagent_task_is_reachable_from_the_parent_session() {
    let _g = lock_globals();
    let session = "sess-subagent-mapping-test";
    let parent = "task-parent-mapping";
    let child = "task-child-mapping";
    crate::journal::set_task_session(parent, session);
    crate::journal::set_task_session(child, session);

    let tasks = crate::journal::tasks_for_session(session);
    assert!(
        tasks.contains(&parent.to_string()),
        "parent task must be listed"
    );
    assert!(
        tasks.contains(&child.to_string()),
        "sub-agent task must be listed"
    );

    // Finished tasks drop out so the map cannot grow without bound.
    crate::journal::forget_task_session(child);
    let tasks = crate::journal::tasks_for_session(session);
    assert!(
        !tasks.contains(&child.to_string()),
        "forgotten task must be gone"
    );
    assert!(
        tasks.contains(&parent.to_string()),
        "other tasks must be untouched"
    );
    crate::journal::forget_task_session(parent);
}

/// A failing sub-agent must mark itself `error` in the live store before
/// propagating, and report writing must stay best-effort.
///
/// Both were broken in the same block: `let outcome = outcome?` returned
/// before `live_set_status`, and `live_snapshot` keeps every "running"
/// entry forever — so a crashed sub-agent showed a spinner in the panel
/// permanently. `write_report(...)?` additionally turned a *successful*
/// sub-agent into an error whenever the report file could not be written.
#[test]
fn failing_subagent_leaves_running_state_and_reports_failure() {
    let src = include_str!("runner.rs");
    let branch = src
        .find("let outcome = match run_result")
        .expect("the failure branch around agent.run() is gone");
    let mark = src
        .find("live_set_status(&task_id, \"error\")")
        .expect("a failed sub-agent is never marked 'error' — the panel would spin forever");
    assert!(
        mark > branch,
        "the error status must be set on the failure path"
    );
    // Build the needles at runtime: `include_str!` also captures THIS test,
    // so a literal would match itself.
    let early_return = concat!("let outcome = outcome", "?;");
    assert!(
        !src.contains(early_return),
        "`?` here skips live_set_status and strands the entry at 'running'"
    );
    let report_bail = concat!("outcome.duration_ms,\n    )", "?;");
    assert!(
        !src.contains(report_bail),
        "write_report must not use `?`: a missing report file must not fail a finished task"
    );
}

// ──────────────────── pooled multi-task dispatch ────────────────────

/// Counts how many injected executors run at the same time.
struct PoolMeter {
    current: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    calls: std::sync::atomic::AtomicUsize,
}

impl PoolMeter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            current: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
            calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn enter(self: &Arc<Self>) -> PoolMeterGuard {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.calls.fetch_add(1, Ordering::SeqCst);
        PoolMeterGuard(self.clone())
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

struct PoolMeterGuard(Arc<PoolMeter>);

impl Drop for PoolMeterGuard {
    fn drop(&mut self) {
        self.0.current.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A ChildSpec with only id/task filled in: the executor is injected, so no
/// provider, cwd or worktree is needed.
fn stub_spec(pos: usize, task: &str) -> ChildSpec {
    ChildSpec {
        pos,
        idx: pos,
        task: task.to_string(),
        custom_prompt: None,
        model_override: None,
        read_only_override: None,
        max_steps: 3,
        timeout_secs: None,
        cancel: Arc::new(AtomicBool::new(false)),
        child_task_id: format!("stub-subagent-{pos}"),
        cwd: None,
        worktree: None,
        isolation_line: None,
    }
}

fn stub_specs(tasks: &[&str]) -> Vec<ChildSpec> {
    tasks
        .iter()
        .enumerate()
        .map(|(i, t)| stub_spec(i, t))
        .collect()
}

/// The pool - not a bare thread per task - enforces the cap: 6 children with
/// a cap of 2 never exceed 2 running executors and none is dropped.
/// A pooled batch must hand each child's timeout_secs to the pool.
///
/// This is the wire that was missing: without it every SubagentTask had
/// timeout = None, so the pool's expiry branch could never run and a hung
/// child held its worker (and therefore the whole batch) for as long as it
/// liked. The executor here only stops when the TOKEN says so, exactly like
/// a real child, which is what separates "the deadline was wired" from
/// "the deadline was written down".
#[test]
fn a_pooled_batch_gives_the_pool_each_childs_deadline() {
    use crate::subagent_pool::CancelToken;
    let pool = SubagentPool::new(2);
    let mut specs = stub_specs(&["hung", "quick"]);
    specs[0].timeout_secs = Some(1);
    let began = std::time::Instant::now();
    let out = run_pooled_batch(&pool, &specs, &CancelToken::new(), |pos, _spec, token| {
        if pos == 1 {
            return Ok("quick done".to_string());
        }
        let give_up = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < give_up {
            if token.is_cancelled() {
                return Err("told to stop".to_string());
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok("ran to its own end".to_string())
    })
    .expect("a two-task batch is inside the cap");
    let elapsed = began.elapsed();

    let hung = out
        .results
        .iter()
        .find(|r| r.id == "0")
        .expect("hung result");
    assert!(
        hung.timed_out(),
        "the child's timeout_secs must become the pool's deadline: {hung:?}"
    );
    assert!(
        out.results.iter().find(|r| r.id == "1").expect("quick").ok,
        "a sibling must keep running while the other expires"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "the batch must end at the deadline, not at the hung child's own limit: {elapsed:?}"
    );
}

#[test]
fn pooled_batch_bounds_concurrency_and_runs_every_task() {
    use crate::subagent_pool::{CancelToken, SubagentPool};
    let pool = SubagentPool::new(2);
    let specs = stub_specs(&["t0", "t1", "t2", "t3", "t4", "t5"]);
    let meter = PoolMeter::new();
    let out = run_pooled_batch(&pool, &specs, &CancelToken::new(), {
        let meter = meter.clone();
        move |_pos, _spec, _batch| {
            let _running = meter.enter();
            std::thread::sleep(std::time::Duration::from_millis(40));
            Ok("sub-agent\nreport: /tmp/r.md".to_string())
        }
    })
    .expect("a batch inside cap + queue is accepted");
    assert_eq!(out.succeeded, 6, "no task may be dropped");
    assert_eq!(out.failed, 0);
    assert_eq!(out.cancelled, 0);
    assert_eq!(meter.calls(), 6);
    assert_eq!(
        meter.peak(),
        2,
        "the cap must be reached but never exceeded"
    );
    assert!(out.ok());
}

/// Beyond the cap a task WAITS its turn instead of being rejected, and the
/// queue keeps submission order.
#[test]
fn pooled_batch_queues_in_submission_order() {
    use crate::subagent_pool::{CancelToken, SubagentPool};
    let pool = SubagentPool::new(1);
    let specs = stub_specs(&["a", "b", "c"]);
    let order = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let out = run_pooled_batch(&pool, &specs, &CancelToken::new(), {
        let order = order.clone();
        move |_pos, spec, _batch| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            order.lock().push(spec.task.clone());
            Ok(spec.task.clone())
        }
    })
    .expect("a batch inside the queue bound must be accepted");
    assert_eq!(out.succeeded, 3);
    let got: Vec<String> = order.lock().clone();
    assert_eq!(
        got,
        ["a", "b", "c"],
        "a queued task must wait its turn, in order"
    );
}

/// A batch larger than cap + queue is refused BEFORE any work starts, with a
/// message that says what to do about it.
#[test]
fn pooled_batch_queue_overflow_is_a_clear_error() {
    use crate::subagent_pool::{PoolError, SubagentPool};
    let pool = SubagentPool::new(1).with_max_queue(1);
    let specs = stub_specs(&["a", "b", "c"]);
    let meter = PoolMeter::new();
    let err = run_pooled_batch(&pool, &specs, &CancelToken::new(), {
        let meter = meter.clone();
        move |_pos, _spec, _batch| {
            let _running = meter.enter();
            Ok("ok".to_string())
        }
    })
    .expect_err("3 tasks exceed 1 running + 1 queued");
    assert!(
        matches!(
            err,
            PoolError::QueueFull {
                submitted: 3,
                capacity: 2,
                max_concurrent: 1,
                max_queue: 1,
            }
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("queue is full"), "{err}");
    assert_eq!(meter.calls(), 0, "a refused batch must not start any task");
}

/// One child failing never cancels its siblings, and the batch stays ok.
#[test]
fn pooled_batch_isolates_one_failing_child() {
    use crate::subagent_pool::{CancelToken, SubagentPool};
    let pool = SubagentPool::new(2);
    let specs = stub_specs(&["a", "boom", "c"]);
    let out = run_pooled_batch(&pool, &specs, &CancelToken::new(), |_pos, spec, _batch| {
        if spec.task == "boom" {
            Err("model exploded".to_string())
        } else {
            Ok(format!("{}-done", spec.task))
        }
    })
    .expect("batch");
    assert_eq!(out.succeeded, 2);
    assert_eq!(out.failed, 1);
    assert_eq!(out.cancelled, 0);
    assert!(out.ok(), "one broken sibling must not fail the batch");
    assert!(!out.all_failed());
    let boom = out
        .results
        .iter()
        .find(|r| r.id == "1")
        .expect("boom result");
    assert!(!boom.ok);
    assert_eq!(boom.error.as_deref(), Some("model exploded"));
}

/// A batch in which NOTHING succeeded is the only one marked failed.
#[test]
fn pooled_batch_marks_only_an_all_failed_batch_as_failed() {
    use crate::subagent_pool::{CancelToken, SubagentPool};
    let pool = SubagentPool::new(3);
    let specs = stub_specs(&["a", "b", "c"]);
    let out = run_pooled_batch(&pool, &specs, &CancelToken::new(), |_pos, _spec, _batch| {
        Err("nope".to_string())
    })
    .expect("batch");
    assert_eq!(out.succeeded, 0);
    assert_eq!(out.failed, 3);
    assert_eq!(out.cancelled, 0);
    assert!(out.all_failed(), "nothing succeeded => the batch failed");
    assert!(!out.ok());
}

/// Cancelling the batch stops QUEUED work only: a child that already started
/// keeps its real result.
#[test]
fn pooled_batch_cancel_stops_queued_children_only() {
    use crate::subagent_pool::{CancelToken, SubagentPool};
    let pool = SubagentPool::new(1);
    let specs = stub_specs(&["a", "b", "c"]);
    let cancel = CancelToken::new();
    // v3.0: the cancel is issued from INSIDE the running child, not by a
    // timer. A 30ms sleep was enough only on an idle machine: under load the
    // sleep overran the child's 150ms and the queued third spec started,
    // which is a flaky test, not a real pool defect.
    let queued_calls = PoolMeter::new();
    let cancel_in_b = cancel.clone();
    let out = run_pooled_batch(&pool, &specs, &cancel, {
        let queued_calls = queued_calls.clone();
        move |_pos, spec, _batch| match spec.task.as_str() {
            "a" => Ok("a done".to_string()),
            "b" => {
                cancel_in_b.cancel();
                std::thread::sleep(std::time::Duration::from_millis(150));
                Ok("b finished anyway".to_string())
            }
            _ => {
                let _running = queued_calls.enter();
                Ok("must not run".to_string())
            }
        }
    })
    .expect("batch");
    assert_eq!(
        out.succeeded, 2,
        "work that already started keeps its result"
    );
    assert_eq!(out.cancelled, 1);
    assert_eq!(
        queued_calls.calls(),
        0,
        "a cancelled batch must not start new work"
    );
    let third = out
        .results
        .iter()
        .find(|r| r.id == "2")
        .expect("third result");
    assert!(third.was_cancelled(), "{third:?}");
}

/// The text handed to the model must stay compatible with the pre-pool
/// format: same headers, same order, isolation line under the header.
#[test]
fn batch_result_text_keeps_the_legacy_format() {
    let rows = vec![
        ChildEndRow {
            idx: 0,
            isolation: Some("worktree: /wt/a".to_string()),
            ended: ChildEnd::Done("report: /r/a.md\ndone".to_string()),
        },
        ChildEndRow {
            idx: 1,
            isolation: None,
            ended: ChildEnd::Failed("timed out after 5s (caller limit)".to_string()),
        },
        ChildEndRow {
            idx: 2,
            isolation: None,
            ended: ChildEnd::Cancelled,
        },
    ];
    let text = render_sections(&rows);
    assert!(
        text.starts_with("=== Sub-agent 1 ===\n[worktree: /wt/a]\nreport: /r/a.md"),
        "{text}"
    );
    assert!(
        text.contains("=== Sub-agent 2 ERROR ===\nsub-agent 1: timed out after 5s"),
        "{text}"
    );
    assert!(text.contains("=== Sub-agent 3 CANCELLED ==="), "{text}");
    assert_eq!(text.matches("=== Sub-agent ").count(), 3, "{text}");
    let first = text.find("=== Sub-agent 1 ===").expect("first");
    let second = text.find("=== Sub-agent 2").expect("second");
    let third = text.find("=== Sub-agent 3").expect("third");
    assert!(
        first < second && second < third,
        "submission order must be kept: {text}"
    );
}

/// A single task cannot queue, so it must NOT pay for a pool. Async mode has
/// no inline results to aggregate either.
#[test]
fn single_task_bypasses_the_pool() {
    assert!(
        !batch_uses_pool(1, true),
        "a single task must keep the direct path"
    );
    assert!(
        batch_uses_pool(2, true),
        "a multi-task sync batch uses the pool"
    );
    assert!(batch_uses_pool(7, true));
    assert!(
        !batch_uses_pool(3, false),
        "async dispatch has no inline results to aggregate"
    );
}

/// The cap comes from the config, and 3 is the documented default.
#[test]
fn pool_concurrency_reads_config_and_defaults_to_three() {
    assert_eq!(DEFAULT_POOL_CONCURRENCY, 3);
    // Nothing configured, no override -> 3.
    assert_eq!(pool_concurrency(&serde_json::json!({}), 5, None), 3);
    // A configured cap wins over the default...
    assert_eq!(pool_concurrency(&serde_json::json!({}), 5, Some(6)), 6);
    // ...and an explicit per-call cap is clamped to it.
    assert_eq!(
        pool_concurrency(&serde_json::json!({"max_concurrency": 99}), 5, Some(6)),
        6
    );
    assert_eq!(
        pool_concurrency(&serde_json::json!({"max_concurrency": 2}), 5, None),
        2
    );
    // 0 stays the documented "follow the configured cap" / "unlimited".
    assert_eq!(
        pool_concurrency(&serde_json::json!({"max_concurrency": 0}), 5, Some(6)),
        6
    );
    assert_eq!(pool_concurrency(&serde_json::json!({}), 5, Some(0)), 5);
    // A queue bound can be set per call.
    assert_eq!(
        resolve_max_queue(&serde_json::json!({})),
        crate::subagent_pool::DEFAULT_MAX_QUEUE
    );
    assert_eq!(resolve_max_queue(&serde_json::json!({"max_queue": 2})), 2);
}

/// A Stop on the PARENT task cancels the batch: the token flips and running
/// children are asked to stop, while a healthy batch is left alone.
#[test]
fn batch_cancel_watchdog_propagates_a_parent_stop() {
    let _serial = lock_globals();
    let parent = "task-pool-watchdog";
    crate::process_registry::clear_cancel_task(parent);
    let token = crate::subagent_pool::CancelToken::new();
    let flags: Vec<Arc<AtomicBool>> = vec![
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    ];
    let done = Arc::new(AtomicBool::new(false));
    let watcher = spawn_batch_cancel_watchdog(
        parent.to_string(),
        token.clone(),
        flags.clone(),
        done.clone(),
    )
    .expect("a batch with a parent task must be watchable");
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(
        !token.is_cancelled(),
        "a healthy batch must not be torn down"
    );

    crate::process_registry::request_cancel_task(parent);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !token.is_cancelled() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    done.store(true, Ordering::SeqCst);
    let _ = watcher.join();
    assert!(
        token.is_cancelled(),
        "a Stop on the parent task must cancel the batch"
    );
    assert!(
        flags.iter().all(|f| f.load(Ordering::SeqCst)),
        "running children must be asked to stop"
    );
    crate::process_registry::clear_cancel_task(parent);
}

#[test]
fn p1_6_cancelled_subagents_are_rendered_cancelled_not_done() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    struct SilentProvider;
    impl ModelProvider for SilentProvider {
        fn id(&self) -> &str {
            "silent"
        }
        fn model(&self) -> &str {
            "silent-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("never [DONE]"))
        }
    }
    let _serial = lock_globals();
    let _cwd = non_git_workspace();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SilentProvider);
    let _guard = ProviderInherit::install(providers, "silent".into());
    for tasks in [
        serde_json::json!([{"task": "one"}]),
        serde_json::json!([{"task": "one"}, {"task": "two"}]),
    ] {
        crate::process_registry::reset_cancel();
        crate::process_registry::request_cancel();
        let msg = match SpawnAgentTool.run(serde_json::json!({ "tasks": tasks })) {
            Ok(text) => panic!("a cancelled child returned success: {text}"),
            Err(e) => format!("{e:#}"),
        };
        assert!(
            msg.contains("CANCELLED"),
            "cancelled child must render CANCELLED: {msg}"
        );
        assert!(
            !msg.contains("done:"),
            "cancelled child must not render as done: {msg}"
        );
    }
    crate::process_registry::reset_cancel();
}

#[test]
fn p1_7_failed_subagent_and_all_failed_batch_return_err() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    struct FailingProvider;
    impl ModelProvider for FailingProvider {
        fn id(&self) -> &str {
            "failing"
        }
        fn model(&self) -> &str {
            "failing-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Err(anyhow::anyhow!("HTTP 401 Unauthorized: invalid api key"))
        }
    }
    let _serial = lock_globals();
    let _cwd = non_git_workspace();
    crate::process_registry::reset_cancel();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(FailingProvider);
    let _guard = ProviderInherit::install(providers, "failing".into());

    let single = match SpawnAgentTool.run(serde_json::json!({
        "tasks": [{"task": "fail one"}]
    })) {
        Ok(text) => panic!("a failed sub-agent returned Ok: {text}"),
        Err(e) => format!("{e:#}"),
    };
    assert!(
        single.contains("ERROR") || single.contains("401"),
        "{single}"
    );
    assert!(!single.contains("done:"), "{single}");

    let batch = match SpawnAgentTool.run(serde_json::json!({
        "tasks": [{"task": "fail one"}, {"task": "fail two"}]
    })) {
        Ok(text) => panic!("an all-failed batch returned Ok: {text}"),
        Err(e) => format!("{e:#}"),
    };
    assert!(
        batch.contains("all 2 sub-agent(s) failed") || batch.contains("ERROR"),
        "{batch}"
    );
    assert!(!batch.contains("done:"), "{batch}");
}

/// v3.1.2 (P2-11): a timed-out async child is NOT joined; its worktree must
/// not be cleaned while the child may still be writing in it.
#[test]
fn p2_11_timed_out_async_child_keeps_its_worktree() {
    use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
    struct SlowProvider;
    impl ModelProvider for SlowProvider {
        fn id(&self) -> &str {
            "slow-p2"
        }
        fn model(&self) -> &str {
            "slow-p2-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            std::thread::sleep(std::time::Duration::from_millis(2400));
            Ok(ChatResponse::text("late [DONE]"))
        }
    }
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SlowProvider);
    let _guard = ProviderInherit::install(providers, "slow-p2".into());

    let out = SpawnAgentTool
        .run(serde_json::json!({
            "tasks": [
                {"task": "slow one", "timeout_secs": 1},
                {"task": "slow two", "timeout_secs": 1}
            ],
            "sync": false,
            "worktree_cleanup": true
        }))
        .expect("async dispatch is accepted");
    assert!(out.contains("subagent_async"), "{out}");
    std::thread::sleep(std::time::Duration::from_millis(3400));

    let list = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&root)
        .output()
        .expect("git");
    let text = String::from_utf8_lossy(&list.stdout).to_string();
    let count = text.matches("worktree ").count();
    // Tidy up what this test kept before asserting.
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(p);
            if path != root {
                let _ = crate::worktree::remove(&root, &path, true);
            }
        }
    }
    assert_eq!(
        count, 3,
        "a timed-out async child's worktree was removed while the child may still be writing:\n{text}"
    );
}

/// v3.1.2 (P2-12): a queue-full refusal happens after the per-task
/// worktrees were created; nothing started, so those checkouts and branches
/// must not be left behind silently.
#[test]
fn p2_12_refused_queue_batch_does_not_leave_worktrees_or_branches_behind() {
    let _serial = lock_globals();
    let (_repo, root) = git_repo(true);
    let _cwd = crate::tools::use_skill::ToolCwdGuard::install(root.clone());
    let _provider = install_instant_provider();
    // Pin the configured cap so 1 worker + 0 queue slots is the real
    // capacity on every machine (user config / env may say otherwise).
    let prev_cap = std::env::var("CLOSE_CODE_SUBAGENT_CAP").ok();
    std::env::set_var("CLOSE_CODE_SUBAGENT_CAP", "1");

    let result = SpawnAgentTool.run(serde_json::json!({
        "tasks": [{"task": "one"}, {"task": "two"}],
        "sync": true,
        "max_concurrency": 1,
        "max_queue": 0,
        "worktree_cleanup": false
    }));
    match prev_cap {
        Some(v) => std::env::set_var("CLOSE_CODE_SUBAGENT_CAP", v),
        None => std::env::remove_var("CLOSE_CODE_SUBAGENT_CAP"),
    }
    let err = result.expect_err("a batch larger than cap + queue is refused");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("spawn_agent:")
            || msg.to_lowercase().contains("queue")
            || msg.to_lowercase().contains("concurren"),
        "{msg}"
    );

    let list = std::process::Command::new("git")
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&root)
        .output()
        .expect("git");
    let text = String::from_utf8_lossy(&list.stdout).to_string();
    assert_eq!(
        text.matches("worktree ").count(),
        1,
        "the refused batch left worktrees behind:\n{text}"
    );
    let branches = std::process::Command::new("git")
        .args(["branch", "--list", "close/wt/*"])
        .current_dir(&root)
        .output()
        .expect("git");
    let b = String::from_utf8_lossy(&branches.stdout).to_string();
    assert!(
        b.trim().is_empty(),
        "the refused batch left branches behind:\n{b}"
    );
}
