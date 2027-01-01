use super::*;

/// The wire fields the request builder reads (`agent.rs` `ChatRequest`
/// construction) must move when a client changes the depth at runtime.
#[test]
fn the_effort_knob_reaches_the_request_config() {
    let providers = Arc::new(crate::provider::ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(crate::tool::ToolRegistry::new()));
    let mut agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            reasoning: true,
            ..Default::default()
        },
    );
    assert!(agent.config.reasoning, "precondition");
    agent.set_reasoning_effort(crate::config::ReasoningEffort::Max);
    assert_eq!(
        agent.config.reasoning_effort,
        Some(crate::config::ReasoningEffort::Max)
    );
    agent.set_reasoning_effort(crate::config::ReasoningEffort::Low);
    assert_eq!(
        agent.config.reasoning_effort,
        Some(crate::config::ReasoningEffort::Low)
    );
}

// ---- v1.0.72 (audit P0-4): retry classification ------------------------

#[test]
fn retry_classifier_does_not_kill_context_deadline() {
    // The whole point of P0-4: "context" is a substring of a *timeout*
    // phrase, so matching the bare word turned a blip into a hard error.
    assert!(is_retryable_turn_error(
        "error sending request: context deadline exceeded"
    ));
    assert!(is_retryable_turn_error("context deadline exceeded"));
}

#[test]
fn retry_classifier_keeps_context_overflow_permanent() {
    // Overflow, on the other hand, can never succeed on retry.
    assert!(!is_retryable_turn_error(
        "This model's maximum context length is 8192 tokens"
    ));
    assert!(!is_retryable_turn_error(
        "context_length_exceeded: reduce the length of the messages"
    ));
    assert!(!is_retryable_turn_error("exceeded the context window"));
}

#[test]
fn retry_classifier_retries_truncated_body() {
    // A truncated SSE body surfaces as invalid JSON; retrying is correct.
    assert!(is_retryable_turn_error(
        "server returned an invalid json body: unexpected eof"
    ));
}

#[test]
fn retry_classifier_uses_http_status_first() {
    assert!(is_retryable_turn_error("provider error (HTTP 503, url)"));
    assert!(is_retryable_turn_error("provider error (HTTP 429, url)"));
    assert!(is_retryable_turn_error("provider error (HTTP 408, url)"));
    assert!(!is_retryable_turn_error("provider error (HTTP 401, url)"));
    assert!(!is_retryable_turn_error("provider error (HTTP 400, url)"));
    // A 400 whose body also says "timeout" must stay permanent: the status
    // is the provider's own verdict.
    assert!(!is_retryable_turn_error(
        "provider error (HTTP 400, url): timeout parameter is invalid"
    ));
}

#[test]
fn retry_classifier_keeps_auth_permanent() {
    assert!(!is_retryable_turn_error("401 Unauthorized: bad credential"));
    assert!(!is_retryable_turn_error("authentication failed"));
    assert!(!is_retryable_turn_error("model does not exist"));
    assert!(!is_retryable_turn_error("cancelled by user"));
}

#[test]
fn retry_classifier_retries_unknown_failures() {
    // No status, no recognisable phrase: prefer a retry over surfacing a
    // transient blip as a fatal error.
    assert!(is_retryable_turn_error("upstream hiccup"));
}

#[test]
fn plan_allowed_gates_mutating_tools() {
    let none = serde_json::json!({});
    assert!(plan_allowed("read_file", &none));
    assert!(plan_allowed("web_search", &none));
    assert!(plan_allowed("screenshot", &none));
    assert!(plan_allowed("ask_user", &none));
    assert!(plan_allowed("glob_files", &none));
    assert!(plan_allowed("grep_files", &none));
    assert!(plan_allowed("smart_read", &none));
    assert!(!plan_allowed("python_exec", &none));
    assert!(
        !plan_allowed("write_file", &none),
        "write_file to non-plans path is blocked"
    );
    assert!(!plan_allowed("delete_file", &none));
    // P-fix: spawn_agent is allowed in Plan mode because sub-agents inherit
    // the parent's read_only flag (Plan explore agents stay read-only).
    assert!(plan_allowed("spawn_agent", &none));
    assert!(!plan_allowed("self_evolve", &none));
    // The one exception: write_file into plans/*.md.
    let plans = crate::journal::plans_dir().join("design.md");
    let wf = serde_json::json!({"path": plans.to_string_lossy()});
    assert!(
        plan_allowed("write_file", &wf),
        "write_file into plans/*.md must be allowed"
    );
}

// ── v1.0.57 termination-semantics contract ──────────────────────────────
// The hardcoded intent word-list and the nudge cap are gone.
// A turn ends ONLY on the explicit [DONE] marker; everything else continues.

#[test]
fn text_only_first_turn_without_keywords_does_not_settle() {
    // A multi-step task whose wording contains NO common "execution"
    // keyword must NOT settle on the first text-only reply.
    struct SilentPlan(AtomicUsize);
    impl ModelProvider for SilentPlan {
        fn id(&self) -> &str {
            "silent-plan"
        }
        fn model(&self) -> &str {
            "silent-plan-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                // Chinese replies below are model-reply fixtures — intentionally kept in Chinese.
                // Chinese replies below are model-reply fixtures — intentionally kept in Chinese.
                Ok(ChatResponse::text(
                    "\u{597d}\u{7684}\u{ff0c}\u{8fd9}\u{4ef6}\u{4e8b}\u{5206}\u{4e09}\u{6b65}\u{3002}",
                ))
            } else {
                Ok(ChatResponse::text(
                    "\u{5168}\u{90e8}\u{505a}\u{597d}\n[DONE]",
                ))
            }
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(SilentPlan(AtomicUsize::new(0)));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "silent-plan".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Deliberately no execution/check/organize/look-at keyword — the old word-list
    // would have settled this on turn 1.
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent
        .run("\u{628a}\u{8d2d}\u{7269}\u{6e05}\u{5355}\u{6392}\u{6210}\u{4e00}\u{5f20}\u{8868}")
        .unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert!(
        outcome.steps >= 2,
        "text-only first turn must NOT settle (steps={})",
        outcome.steps
    );
}

#[test]
fn short_answer_without_done_settles_after_one_nudge_without_false_no_output_note() {
    struct ShortAnswer(Arc<AtomicUsize>);
    impl ModelProvider for ShortAnswer {
        fn id(&self) -> &str {
            "short-answer"
        }
        fn model(&self) -> &str {
            "short-answer-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.0
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(ChatResponse::text("OK"))
        }
    }
    let requests = Arc::new(AtomicUsize::new(0));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ShortAnswer(requests.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "short-answer".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    let outcome = agent.run("say OK").unwrap();
    assert_eq!(
        outcome.outcome,
        TurnOutcome::Settled,
        "a short visible answer without [DONE] must settle as answered"
    );
    assert_eq!(outcome.phase, AgentPhase::Settled);
    assert_eq!(outcome.terminal, crate::turn_outcome::Terminal::Done);
    assert!(
        requests.load(std::sync::atomic::Ordering::Relaxed) <= 2,
        "the short answer must be requested at most twice (one nudge), got {}",
        requests.load(std::sync::atomic::Ordering::Relaxed)
    );
    assert!(outcome.steps <= 2, "steps={}", outcome.steps);
    assert!(
        outcome.answer.contains("OK"),
        "the answer must contain the model's visible reply: {:?}",
        outcome.answer
    );
    assert!(
        !outcome.answer.contains("no visible output")
            && !outcome.answer.contains("neither tool calls"),
        "no false no-output note may be appended: {:?}",
        outcome.answer
    );
}

#[test]
fn reasoning_only_turn_continues_and_does_not_settle() {
    // A turn whose only payload is chain-of-thought (empty visible text) is
    // NOT finished — the loop must continue.
    struct ReasoningOnly(AtomicUsize);
    impl ModelProvider for ReasoningOnly {
        fn id(&self) -> &str {
            "reason"
        }
        fn model(&self) -> &str {
            "reason-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!("chat_stream_live is overridden")
        }
        fn chat_stream_live(
            &self,
            _req: ChatRequest,
            on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
        ) -> anyhow::Result<()> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                on_chunk(&crate::provider::StreamChunk::reflection(
                    "internal deliberation only",
                ));
            } else {
                on_chunk(&crate::provider::StreamChunk::text(
                    "visible answer\n[DONE]",
                ));
            }
            Ok(())
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ReasoningOnly(AtomicUsize::new(0)));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "reason".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent.run("\u{8bf4}\u{660e}\u{4e00}\u{4e0b}").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert!(
        outcome.steps >= 2,
        "reasoning-only turn must continue, not settle (steps={})",
        outcome.steps
    );
}

#[test]
fn length_truncated_turn_auto_continues() {
    // `finish_reason == "length"` means the reply was truncated: the loop
    // must auto-continue instead of treating it as a finished answer.
    struct Truncating(AtomicUsize);
    impl ModelProvider for Truncating {
        fn id(&self) -> &str {
            "trunc"
        }
        fn model(&self) -> &str {
            "trunc-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            unreachable!("chat_stream_live is overridden")
        }
        fn chat_stream_live(
            &self,
            _req: ChatRequest,
            on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
        ) -> anyhow::Result<()> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                on_chunk(&crate::provider::StreamChunk::text(
                    "A very long answer that gets cut o",
                ));
                on_chunk(&crate::provider::StreamChunk::finish("length"));
            } else {
                on_chunk(&crate::provider::StreamChunk::text(
                    "off... and finishes\n[DONE]",
                ));
            }
            Ok(())
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(Truncating(AtomicUsize::new(0)));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "trunc".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent
        .run("\u{5199}\u{4e00}\u{7bc7}\u{957f}\u{6587}")
        .unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert!(
        outcome.steps >= 2,
        "a length-truncated turn must auto-continue (steps={})",
        outcome.steps
    );
    assert!(
        outcome.answer.contains("finishes"),
        "continuation text must be appended: {:?}",
        outcome.answer
    );
}

#[test]
fn never_done_runs_to_max_steps_with_visible_wrapup() {
    // A model that NEVER emits [DONE] is bounded only by max_steps, and the
    // ending must be VISIBLE (graceful wrap-up), not a silent stop.
    struct NoDone;
    impl ModelProvider for NoDone {
        fn id(&self) -> &str {
            "nodone"
        }
        fn model(&self) -> &str {
            "nodone-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            // v5.3.1 (B-05): a SHORT no-[DONE] reply now legitimately settles
            // as the model's answer after one nudge. This fixture exercises
            // the long-text contract (keep going until max_steps), so it emits
            // a reply above the short-answer threshold on every round.
            Ok(ChatResponse::text(
                "still working, no marker; the planned checks are not finished yet, so I will keep reporting the remaining steps in detail.",
            ))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(NoDone);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "nodone".into(),
            max_steps: 3,
            ..Default::default()
        },
    );
    let outcome = agent.run("do the thing").unwrap();
    assert_eq!(
        outcome.outcome,
        TurnOutcome::MaxSteps,
        "must end via the visible max_steps wrap-up"
    );
    assert_eq!(outcome.steps, 3);
    assert!(
        !outcome.answer.trim().is_empty(),
        "ending must be visible, not empty"
    );
}

#[test]
fn is_build_task_detects_build_requests() {
    // Chinese inputs below are user-input fixtures — intentionally kept in Chinese.
    assert!(is_build_task(
        "\u{642d}\u{5efa}\u{4e00}\u{4e2a}\u{6781}\u{5149}\u{7279}\u{6548}\u{7f51}\u{9875}"
    ));
    assert!(is_build_task(
        "\u{751f}\u{6210}\u{4e09}\u{9875}\u{9759}\u{6001}\u{7f51}\u{7ad9}"
    ));
    assert!(is_build_task(
        "\u{590d}\u{523b}\u{4e00}\u{4e2a}\u{767b}\u{5f55}\u{9875}\u{9762}"
    ));
    assert!(is_build_task("make a landing page"));
    assert!(!is_build_task(
        "\u{6574}\u{7406}\u{4e0b}\u{8f7d}\u{6587}\u{4ef6}\u{5939}"
    ));
    assert!(!is_build_task(
        "\u{770b}\u{770b}\u{7535}\u{8111}\u{6709}\u{4ec0}\u{4e48}\u{597d}\u{73a9}\u{7684}"
    ));
}

#[test]
fn agent_returns_final_answer() {
    let agent = make_agent(4);
    let outcome = agent.run("hello").unwrap();
    assert_eq!(outcome.answer.trim(), "final answer here");
    assert_eq!(outcome.steps, 1);
    assert_eq!(outcome.tool_calls, 0);
}

#[test]
fn done_marker_settles_immediately_for_test_task() {
    // v1.0.23 contract: [DONE] is the ONLY stop signal and settles the turn
    // immediately (any pending tool calls are discarded; the verification /
    // test gates are bypassed). This documents that behavior for a task that
    // asked for tests.
    struct ReadThenDone(AtomicUsize);
    impl ModelProvider for ReadThenDone {
        fn id(&self) -> &str {
            "read-done"
        }
        fn model(&self) -> &str {
            "read-done-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let call = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if call == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "c1".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({"path": "calc.py"}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done\n[DONE]"))
            }
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ReadThenDone(AtomicUsize::new(0)));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("file content".to_string()),
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "read-done".into(),
            max_steps: 12,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent.run("\u{5199}\u{4e00}\u{4e2a}\u{51fd}\u{6570}\u{ff0c}\u{5e76}\u{5199} test_verify.py \u{6d4b}\u{8bd5}\u{5b83}").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    // [DONE] settles immediately: step 1 runs read_file, step 2's [DONE]
    // ends the turn. The test-writing gate does NOT extend the run.
    assert_eq!(
        outcome.steps, 2,
        "one tool turn + immediate [DONE] settle (steps={})",
        outcome.steps
    );
    assert_eq!(outcome.tool_calls, 1, "only the read_file call executes");
}

#[test]
fn agent_max_steps_graceful_wrapup() {
    // P25 task 4: on the final step all tools are removed from the schema
    // and a wrap-up prompt is injected, so the run ends gracefully with
    // TurnOutcome::MaxSteps instead of being cut off mid-task.
    let seen_tools = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
    struct WrapProvider(Arc<std::sync::Mutex<Vec<Vec<String>>>>);
    impl ModelProvider for WrapProvider {
        fn id(&self) -> &str {
            "wrap"
        }
        fn model(&self) -> &str {
            "wrap-model"
        }
        fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let tools: Vec<String> = req.tools.iter().map(|t| t.name.clone()).collect();
            let mut seen = self.0.lock().unwrap();
            let n = seen.len();
            seen.push(tools);
            drop(seen);
            // first two turns call the tool; the third (final) turn wraps up.
            if n < 2 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: format!("c{n}"),
                        name: "add".into(),
                        arguments: serde_json::json!({"n": n}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("wrap up summary"))
            }
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(WrapProvider(seen_tools.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "write_file".into(),
            description: "write".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("1".to_string()),
    ));
    // Register base tools to observe the resident wire policy.
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "tool_help".into(),
            description: "help".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("".to_string()),
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "wrap".into(),
            max_steps: 3,
            ..Default::default()
        },
    );
    let result = agent.run("loop").unwrap();
    assert_eq!(result.outcome, TurnOutcome::MaxSteps);
    assert_eq!(result.steps, 3);
    assert_eq!(
        result.tool_calls, 2,
        "only the two pre-wrap tool turns execute"
    );
    assert!(
        result.answer.contains("wrap up"),
        "answer should be the graceful wrap-up text"
    );
    let seen = seen_tools.lock().unwrap();
    assert_eq!(seen.len(), 3, "three requests made");
    assert_eq!(
        seen[0],
        vec!["tool_help".to_string(), "write_file".to_string()],
        "resident base schemas on the wire"
    );
    assert!(
        seen[2].is_empty(),
        "last step must hide all tools: {:?}",
        seen[2]
    );
}

#[test]
fn pure_text_settles_single_turn() {
    let agent = make_agent(4);
    let outcome = agent.run("hello").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(outcome.steps, 1);
}

#[test]
fn tool_turn_continues_then_done_settles() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "done\n[DONE]").with_tool("add"));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("4".to_string()),
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 4,
            ..Default::default()
        },
    );
    let outcome = agent.run("compute").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(outcome.tool_calls, 1);
    assert!(outcome.steps >= 2);
}

#[test]
fn no_done_marker_never_settles_runs_to_max_steps() {
    // v1.0.57: the nudge cap is gone — a no-progress text loop can NO LONGER
    // settle on its own. It is bounded only by max_steps, and every turn
    // without [DONE] keeps continuing (it never silently "nudge-exhausts").
    struct IntentProvider(Arc<AtomicUsize>);
    impl ModelProvider for IntentProvider {
        fn id(&self) -> &str {
            "intent"
        }
        fn model(&self) -> &str {
            "intent-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            // v1.0.71: this fixture used to return the SAME 7-character reply
            // every round, which the new no-progress guard correctly treats as
            // a stall. Each round now emits distinct, non-trivial text so the
            // test keeps exercising the "no [DONE] => keep going" contract.
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(ChatResponse::text(format!(
                "Round {n}: I still need to inspect the file before I can answer, so let me \
                 keep reading the relevant sections first and gather evidence."
            )))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(IntentProvider(Arc::new(AtomicUsize::new(0))));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "intent".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    let outcome = agent.run("work").unwrap();
    assert_eq!(
        outcome.outcome,
        TurnOutcome::MaxSteps,
        "no [DONE] must run to the visible max_steps wrap-up"
    );
    assert_eq!(outcome.steps, 10, "every turn continues until max_steps");
}

#[test]
fn long_plan_without_tools_is_nudged_not_settled() {
    // P-fix: a long "here's what I'll check" essay that never calls a tool
    // must NOT settle as a finished pure-text answer — the model is planning,
    // not answering. It should be nudged to actually run tools.
    struct PlanProvider;
    impl ModelProvider for PlanProvider {
        fn id(&self) -> &str {
            "plan"
        }
        fn model(&self) -> &str {
            "plan-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text(
                // Chinese reply is a model-reply fixture (execution-intent text) — intentionally kept in Chinese.
                "\u{6211}\u{6765}\u{5b9e}\u{9645}\u{52a8}\u{624b}\u{68c0}\u{67e5}\u{4e00}\u{4e0b}\u{8fd9}\u{4e2a}\u{73af}\u{5883}\u{6709}\u{6ca1}\u{6709} bug\u{3002}\u{5148}\u{5efa}\u{4e2a}\u{6e05}\u{5355}\u{ff0c}\u{7136}\u{540e}\u{9010}\u{9879}\u{9a8c}\u{8bc1}\u{ff1a}1. \u{68c0}\u{67e5} Python \u{73af}\u{5883} 2. \u{6d4b}\u{8bd5}\u{6587}\u{4ef6}\u{8bfb}\u{5199} 3. \u{68c0}\u{67e5} cargo 4. \u{9a8c}\u{8bc1}\u{8054}\u{7f51}\u{3002}\u{6211}\u{5e94}\u{8be5}\u{7528} todo_write \u{521b}\u{5efa}\u{6e05}\u{5355}\u{ff0c}\u{7136}\u{540e}\u{8c03}\u{7528} python_exec \u{68c0}\u{67e5}\u{73af}\u{5883}\u{3002}",
            ))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(PlanProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "plan".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent
        .run("\u{770b}\u{770b}\u{6709}\u{6ca1}\u{6709}bug")
        .unwrap();
    // Must NOT settle on turn 1: without [DONE] the plan essay just keeps
    // the loop running until the visible max_steps wrap-up.
    assert_eq!(outcome.outcome, TurnOutcome::MaxSteps);
    assert!(
        outcome.steps > 1,
        "long plan without tools must not settle on turn 1 (steps={})",
        outcome.steps
    );
}

#[test]
fn lazy_reply_to_investigation_request_is_nudged_not_settled() {
    // P-fix: user asks "check whether there is a bug" (an investigation
    // request); the model replies with a one-sentence "no problem" and calls
    // NO tools. This must NOT
    // settle on step 1 — the user's input carries execution intent, so the
    // agent must actually inspect the codebase before answering.
    struct LazyProvider(Arc<AtomicUsize>);
    impl ModelProvider for LazyProvider {
        fn id(&self) -> &str {
            "lazy"
        }
        fn model(&self) -> &str {
            "lazy-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            // v1.0.71: distinct, non-trivial text per round — an identical
            // short reply is now converged by the no-progress guard.
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(ChatResponse::text(format!(
                "Pass {n}: I have only skimmed the surface so far, so I will keep digging into the implementation before making any claim about correctness."
            )))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(LazyProvider(Arc::new(AtomicUsize::new(0))));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "lazy".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    let outcome = agent
        .run("\u{770b}\u{770b}\u{6709}\u{6ca1}\u{6709}bug")
        .unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::MaxSteps);
    assert!(
        outcome.steps > 1,
        "lazy one-sentence reply must not settle on turn 1 (steps={})",
        outcome.steps
    );
}

#[test]
fn done_marker_settles_trivial_qa_single_turn() {
    // v1.0.57: a one-shot answer with [DONE] settles immediately — the
    // [DONE]-only contract keeps trivial Q&A fast.
    struct QaProvider;
    impl ModelProvider for QaProvider {
        fn id(&self) -> &str {
            "qa"
        }
        fn model(&self) -> &str {
            "qa-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("4\n[DONE]"))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(QaProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "qa".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    let outcome = agent.run("1+1=?").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(
        outcome.steps, 1,
        "an answer with [DONE] must settle in one step"
    );
}

#[test]
fn done_marker_is_tolerant_of_padding_case_and_fullwidth() {
    // BPE-padding / case / full-width variants must ALL settle the task,
    // otherwise the model says "done" (padded) and the loop keeps burning.
    assert!(has_completion_claim("[done]"));
    assert!(has_completion_claim("[D O N E]"));
    assert!(has_completion_claim("[ DONE ]"));
    assert!(has_completion_claim("\u{ff3b}DONE\u{ff3d}")); // full-width brackets (test fixture)
    assert!(has_completion_claim("\u{3010}DONE\u{3011}")); // CJK brackets (test fixture)
    assert!(!has_completion_claim("d o n e")); // bare padded word, no brackets
                                               // v1.0.104 (audit C-02): a marker split across LINES is not a marker.
    assert!(!has_completion_claim("done: [D\nO\nN\nE]"));
    assert_eq!(
        strip_done_markers("all good [D O N E]".to_string()).trim(),
        "all good"
    );
    assert_eq!(strip_done_markers("x [DONE] y".to_string()), "x y");
    // Whitespace-only input must survive (it is a normal stream delta).
    assert_eq!(strip_done_markers(" ".to_string()), " ");
    assert_eq!(strip_done_markers("\n".to_string()), "\n");
}

#[test]
fn done_marker_settles_immediately() {
    // v1.0.23: [DONE] is the ONLY stop signal. When model outputs [DONE],
    // it settles immediately regardless of tool calls.
    struct DoneMarker;
    impl ModelProvider for DoneMarker {
        fn id(&self) -> &str {
            "done"
        }
        fn model(&self) -> &str {
            "done-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            // Chinese reply below is a model-reply fixture — intentionally kept in Chinese.
            Ok(ChatResponse::text("\u{5df2}\u{4fee}\u{590d}\u{4e86} calc.py \u{7684} bug\u{ff0c}\u{6d4b}\u{8bd5}\u{5168}\u{90e8}\u{901a}\u{8fc7}\n[DONE]"))
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(DoneMarker);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "done".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent.run("\u{4fee}\u{590d} calc.py \u{7684} bug").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(
        outcome.steps, 1,
        "[DONE] marker must settle immediately on first turn"
    );
    assert_eq!(outcome.tool_calls, 0);
}

#[test]
fn build_task_done_marker_settles_immediately() {
    // v1.0.23: [DONE] is the ONLY stop signal, even for build tasks.
    // When model outputs [DONE], it settles immediately regardless of
    // whether it actually wrote anything. The responsibility is on the
    // model to only output [DONE] when truly done.
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "glob_files".into(),
            description: "g".into(),
            parameters: serde_json::json!({}),
        },
        move |_| Ok("buggy.py".to_string()),
    ));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "write_file".into(),
            description: "w".into(),
            parameters: serde_json::json!({}),
        },
        move |_| Ok("wrote".to_string()),
    ));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "python_exec".into(),
            description: "p".into(),
            parameters: serde_json::json!({}),
        },
        move |_| Ok("exit_code=0\nstdout:\nOK".to_string()),
    ));
    let counter = Arc::new(AtomicUsize::new(0));
    struct DoneOnStep2(Arc<AtomicUsize>);
    impl ModelProvider for DoneOnStep2 {
        fn id(&self) -> &str {
            "done2"
        }
        fn model(&self) -> &str {
            "done2-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                // Round 1: glob only (read-only), no text.
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "g1".into(),
                        name: "glob_files".into(),
                        arguments: serde_json::json!({}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                // Round 2: outputs [DONE] immediately — should settle!
                // Chinese reply below is a model-reply fixture — intentionally kept in Chinese.
                Ok(ChatResponse::text(
                    "\u{5df2}\u{4fee}\u{590d}\u{5168}\u{90e8} bug\n[DONE]",
                ))
            }
        }
    }
    providers.register(DoneOnStep2(counter));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "done2".into(),
            max_steps: 10,
            ..Default::default()
        },
    );
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent.run("\u{4fee}\u{590d} buggy.py \u{7684} bug").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(
        outcome.steps, 2,
        "[DONE] must settle immediately on step 2, even for build tasks"
    );
    // Tool calls: only glob_files (step 1), no write/verify because [DONE] settled
    assert_eq!(
        outcome.tool_calls, 1,
        "only glob_files called before [DONE] settled"
    );
}

#[test]
fn steer_promotes_queued_message() {
    // P25 task 4: a queued steer is promoted into the next user turn and
    // reaches the model before it answers.
    let providers = Arc::new(ProviderRegistry::new());
    let (recorder, seen) = RecordingProvider::new();
    providers.register(recorder);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let steer = Arc::new(std::sync::Mutex::new(vec![
        "steer: continue with plan".to_string()
    ]));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "rec".into(),
            max_steps: 5,
            ..Default::default()
        },
    )
    .with_steer_poll({
        let steer = steer.clone();
        move || steer.lock().unwrap().pop()
    });
    let outcome = agent.run("go").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    // The steer is promoted as its own step (M2: steers consume a step), so
    // the model answers on step 2 and settles there.
    assert_eq!(outcome.steps, 2);
    assert!(outcome.answer.contains("understood"));
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    let any_msg_has_steer = seen
        .iter()
        .flat_map(|(msgs, _)| msgs.iter())
        .any(|m| m.contains("steer: continue with plan"));
    assert!(
        any_msg_has_steer,
        "steer text must reach the model: {seen:?}"
    );
}

/// A call that waits out its budget is REFUSED with the reason, and the
/// reason reaches the transcript — waiting is not failing, but waiting
/// forever is not allowed either.
#[test]
fn a_call_that_waits_too_long_says_so_in_its_result() {
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        tools.write().register(FnTool::new(
            ToolSpec {
                name: "read_file".into(),
                description: "read".into(),
                parameters: serde_json::json!({}),
            },
            move |_| {
                std::thread::sleep(std::time::Duration::from_millis(250));
                Ok("slow read".to_string())
            },
        ));
    }
    struct SixCalls(Arc<AtomicUsize>);
    impl ModelProvider for SixCalls {
        fn id(&self) -> &str {
            "six"
        }
        fn model(&self) -> &str {
            "six-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                let calls = (0..6)
                    .map(|i| crate::provider::ModelToolCall {
                        id: format!("s{i}"),
                        name: "read_file".into(),
                        arguments: serde_json::json!({ "path": format!("/tmp/s{i}") }),
                        signature: None,
                    })
                    .collect();
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: calls,
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("done\n[DONE]"))
            }
        }
    }
    let counter = Arc::new(AtomicUsize::new(0));
    providers.register(SixCalls(counter));
    let gate = Arc::new(crate::tool_gate::ToolGate::new(
        crate::tool_gate::GateLimits::new(1, 64, std::time::Duration::from_millis(40)),
    ));
    let results: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = results.clone();
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "six".into(),
            max_steps: 4,
            tool_gate: Some(gate.clone()),
            ..Default::default()
        },
    )
    .with_tool_trace(move |_c, _n, _a, _ok, _ms, r| {
        seen.lock().unwrap().push(r.to_string());
    });
    let _ = agent.run("read six files");
    let results = results.lock().unwrap();
    let refusals = results
        .iter()
        .filter(|r| r.contains("[queue timeout]"))
        .count();
    println!(
        "[R9-H3-4] 6 calls, ceiling 1, wait 40ms: {} ran, {} refused with [queue timeout]",
        results.len() - refusals,
        refusals
    );
    assert_eq!(
        results.len(),
        6,
        "every call must report something: {results:?}"
    );
    assert!(
        refusals >= 1,
        "at least one call must be refused with a queue timeout, results were {results:?}"
    );
    assert!(
        refusals < 6,
        "the first call must still run; all six timed out: {results:?}"
    );
}

// === v3.0 R9-H3-3: the per-turn wall clock ==============================

/// A tool that takes longer than the whole turn budget.
///
/// v3.0.3 F2: the ceiling is now enforced by a watchdog thread, so the
/// turn no longer waits for control to come back — the clock cancels this
/// task and kills its children at the deadline. This test keeps its original
/// shape (an in-process tool, nothing to kill) to pin the SETTLEMENT: the
/// terminal is failed/timeout, the second request is never made, and the
/// finished step stays counted. The kill itself is pinned by
/// `the_deadline_kills_an_in_flight_shell_and_leaves_no_process` below.
#[test]
fn a_turn_that_outlives_its_wall_clock_ends_failed_timeout() {
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        tools.write().register(FnTool::new(
            ToolSpec {
                name: "read_file".into(),
                description: "read".into(),
                parameters: serde_json::json!({}),
            },
            move |_| {
                std::thread::sleep(std::time::Duration::from_millis(1_200));
                Ok("slow read finished".to_string())
            },
        ));
    }
    struct TwoRounds(Arc<AtomicUsize>);
    impl ModelProvider for TwoRounds {
        fn id(&self) -> &str {
            "slow"
        }
        fn model(&self) -> &str {
            "slow-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "s1".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({ "path": "/tmp/slow" }),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("should never be reached\n[DONE]"))
            }
        }
    }
    let counter = Arc::new(AtomicUsize::new(0));
    providers.register(TwoRounds(counter.clone()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "slow".into(),
            max_steps: 10,
            // One second: the tool alone takes 1.2 s.
            max_turn_secs: 1,
            ..Default::default()
        },
    );
    let outcome = agent.run("read the slow file").unwrap();
    match &outcome.terminal {
        Terminal::Failed { stage, cause } => {
            assert_eq!(
                stage, "timeout",
                "stage must say timeout, cause was {cause}"
            );
            assert!(
                cause.contains("wall-clock"),
                "cause must name the ceiling: {cause}"
            );
        }
        other => panic!("expected failed/timeout, got {other:?}"),
    }
    assert_eq!(outcome.ended_by, "timeout");
    assert_eq!(
        outcome.tool_calls, 1,
        "the finished step must still be counted"
    );
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the second request must not be made after the ceiling is gone"
    );
}

/// v3.0.3 F2, the acceptance record at ITS number: a 5-second ceiling on
/// `sleep 600` must end the turn around 5 s and leave no process behind.
///
/// Kept next to the 1 s test on purpose: the 1 s case proves the mechanism
/// (and runs fast), this one proves the value the requirement names.
#[cfg(unix)]
#[test]
fn five_second_ceiling_ends_the_turn_and_leaves_no_process() {
    use crate::tool::{FnTool, ToolSpec};
    let _serial = crate::process_registry::tests_guard();
    crate::process_registry::reset_cancel();
    const MARKER: &str = "602.7713";
    let alive = |m: &str| {
        std::process::Command::new("pgrep")
            .args(["-f", m])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    assert!(!alive(MARKER), "premise: no rival sleep with this marker");

    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    crate::tools::register_builtins(&tools.read());
    struct Shell(Arc<AtomicUsize>, String);
    impl ModelProvider for Shell {
        fn id(&self) -> &str {
            "shell5"
        }
        fn model(&self) -> &str {
            "shell5-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "sh5".into(),
                        name: "run_shell".into(),
                        arguments: serde_json::json!({
                            "command": format!("sleep {}", self.1),
                            "timeout": 900
                        }),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("continued\n[DONE]"))
            }
        }
    }
    providers.register(Shell(Arc::new(AtomicUsize::new(0)), MARKER.to_string()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "shell5".into(),
            max_steps: 10,
            max_turn_secs: 5,
            task_id: "wall-clock-5s".into(),
            intercept: crate::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );
    let limits = crate::tool_timeout::Limits {
        default_secs: 900,
        ceiling_secs: 900,
    };
    crate::process_registry::enter_bg_scope();
    let started = std::time::Instant::now();
    let outcome = crate::tool_timeout::with_limits(limits, || agent.run("sleep for a minute"));
    crate::process_registry::exit_bg_scope();
    let elapsed = started.elapsed();
    let outcome = outcome.unwrap();
    // The measured record, kept in the test log for the round's evidence.
    println!(
        "[F2] max_turn_secs=5 run_shell sleep {MARKER}: elapsed={elapsed:?}, terminal={:?}",
        outcome.terminal
    );

    assert!(
        matches!(&outcome.terminal, Terminal::Failed { stage, .. } if stage == "timeout"),
        "expected failed/timeout, got {:?}",
        outcome.terminal
    );
    assert!(
        elapsed >= std::time::Duration::from_secs(4),
        "it must actually WAIT for the 5 s ceiling, took {elapsed:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(9),
        "the ceiling must end the turn around 5 s, took {elapsed:?}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while alive(MARKER) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        !alive(MARKER),
        "pgrep -f {MARKER} must find nothing after 5 s"
    );
    assert_eq!(crate::process_registry::registered_count(), 0, "no residue");
    crate::process_registry::reset_cancel();
}

/// v3.0.3 F2 — the acceptance case: a turn whose only step is
/// `run_shell sleep 60` must end at the ceiling (~1 s here), and the child
/// must be GONE. Before this, the loop only asked "may I start the next
/// step?", so the sleep outlived the turn by a minute.
///
/// A second turn then runs normally: the cancellation the clock delivered
/// must not leak into the next turn.
#[test]
fn the_deadline_kills_an_in_flight_shell_and_leaves_no_process() {
    let _serial = crate::process_registry::tests_guard();
    crate::process_registry::reset_cancel();
    /// v3.0.3 F2: the child is a real process, so the check is the one a
    /// human runs: pgrep. Unix only (no pgrep on Windows); the registry
    /// assertion below covers every platform.
    #[cfg(unix)]
    fn marker_alive(marker: &str) -> bool {
        std::process::Command::new("pgrep")
            .args(["-f", marker])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    const MARKER: &str = "600.9917";
    #[cfg(unix)]
    assert!(
        !marker_alive(MARKER),
        "premise: no rival sleep with this marker"
    );
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    // The REAL run_shell: the point of the test is that its child dies.
    crate::tools::register_builtins(&tools.read());
    struct ShellThenAnswer(Arc<AtomicUsize>);
    impl ModelProvider for ShellThenAnswer {
        fn id(&self) -> &str {
            "shell"
        }
        fn model(&self) -> &str {
            "shell-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "sh1".into(),
                        name: "run_shell".into(),
                        // A marker unique to this test: the post-condition
                        // is checked with pgrep(1), i.e. the same view ps
                        // gives a human.
                        arguments: serde_json::json!({
                            "command": "sleep 600.9917",
                            "timeout": 900
                        }),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("continued\n[DONE]"))
            }
        }
    }
    let counter = Arc::new(AtomicUsize::new(0));
    providers.register(ShellThenAnswer(counter.clone()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "shell".into(),
            max_steps: 10,
            max_turn_secs: 1,
            task_id: "wall-clock-shell".into(),
            // The subject here is the clock, not the approval gate: a parked
            // approval would end the turn with a denial before the deadline.
            intercept: crate::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );
    // The per-call ceiling is process-global and FIRST configuration wins
    // (`tool_timeout::configure_global`), so another test in the same
    // binary can leave it at a second. Pin this thread's limits: the subject
    // here is the TURN clock, not the per-call one.
    let limits = crate::tool_timeout::Limits {
        default_secs: 900,
        ceiling_secs: 900,
    };
    // The process-global Stop flag is shared by every test in this binary,
    // and a parallel Stop test would make run_shell return "cancelled" on
    // its first poll. A bg scope ignores the GLOBAL flag and honours only
    // this task's own token — which is exactly what the turn clock sets.
    crate::process_registry::enter_bg_scope();
    let started = std::time::Instant::now();
    let outcome = crate::tool_timeout::with_limits(limits, || agent.run("sleep for a minute"));
    crate::process_registry::exit_bg_scope();
    let outcome = outcome.unwrap();
    let elapsed = started.elapsed();
    match &outcome.terminal {
        Terminal::Failed { stage, cause } => {
            assert_eq!(
                stage, "timeout",
                "stage must say timeout, cause was {cause}"
            );
            assert!(
                cause.contains("wall-clock"),
                "cause must name the ceiling: {cause}"
            );
            assert!(
                cause.contains("1 s"),
                "the cause must name the limit it hit: {cause}"
            );
        }
        other => panic!("expected failed/timeout, got {other:?}"),
    }
    assert_eq!(outcome.ended_by, "timeout");
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "the in-flight tool must be cancelled at the deadline, took {elapsed:?}"
    );
    assert_eq!(outcome.tool_calls, 1, "the started step is still counted");
    // No residue: the registry drains as the killed call returns.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while crate::process_registry::registered_count() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        crate::process_registry::registered_count(),
        0,
        "the killed child must be unregistered (no residue)"
    );
    // The stronger claim: the PROCESS is gone, not just its bookkeeping.
    #[cfg(unix)]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while marker_alive(MARKER) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            !marker_alive(MARKER),
            "pgrep -f {MARKER} must find nothing after the turn ends"
        );
    }
    // continue: a fresh turn is not poisoned by the timeout's cancellation.
    crate::process_registry::reset_cancel();
    let second = Agent::new(
        Arc::new(ProviderRegistry::new()),
        Arc::new(RwLock::new(ToolRegistry::new())),
        AgentConfig {
            provider_id: "shell-2".into(),
            max_steps: 3,
            max_turn_secs: 30,
            task_id: "wall-clock-shell-2".into(),
            ..Default::default()
        },
    );
    // No provider named "shell-2" is required to prove the loop starts; the
    // run fails at provider lookup, which is BEFORE any cancellation check.
    let _ = second.run("continue");
    assert!(
        !crate::process_registry::is_cancel_requested(),
        "the timeout must not leave the process-global flag set"
    );
    crate::process_registry::reset_cancel();
}

#[test]
fn read_only_tools_run_in_parallel() {
    // P25 task 4: four read-only tools sleep 300ms each; serial would take
    // ~1200ms, parallel must finish well under that. The 750ms bound keeps
    // a 2x gap from serial while tolerating load on a busy test machine.
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    // Measure ACTUAL overlap instead of wall time: a busy test machine can
    // stretch a parallel run past a tight timing threshold, while a serial
    // run can never reach peak >= 2.
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    for name in ["read_file", "grep_files", "glob_files", "web_search"] {
        let active = active.clone();
        let peak = peak.clone();
        tools.write().register(FnTool::new(
            ToolSpec {
                name: name.into(),
                description: name.into(),
                parameters: serde_json::json!({}),
            },
            {
                let name = name.to_string();
                move |_| {
                    let now = active.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    peak.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    active.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(format!("{name} result"))
                }
            },
        ));
    }
    let counter = Arc::new(AtomicUsize::new(0));
    struct ManyToolProvider(Arc<AtomicUsize>);
    impl ModelProvider for ManyToolProvider {
        fn id(&self) -> &str {
            "many"
        }
        fn model(&self) -> &str {
            "many-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![
                        crate::provider::ModelToolCall {
                            id: "r1".into(),
                            name: "read_file".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                        crate::provider::ModelToolCall {
                            id: "g1".into(),
                            name: "grep_files".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                        crate::provider::ModelToolCall {
                            id: "gb1".into(),
                            name: "glob_files".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                        crate::provider::ModelToolCall {
                            id: "w1".into(),
                            name: "web_search".into(),
                            arguments: serde_json::json!({}),
                            signature: None,
                        },
                    ],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("all done\n[DONE]"))
            }
        }
    }
    providers.register(ManyToolProvider(counter));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "many".into(),
            max_steps: 3,
            ..Default::default()
        },
    );
    let start = std::time::Instant::now();
    let outcome = agent.run("go").unwrap();
    let elapsed = start.elapsed().as_millis();
    assert!(
        peak.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "read-only tools should overlap (peak={}, {elapsed}ms)",
        peak.load(std::sync::atomic::Ordering::SeqCst)
    );
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.tool_calls, 4);
}

/// v1.0.117 (M1b): a SIGNED thinking block produced on turn 1 must ride on
/// the assistant message the NEXT request carries. Losing it is exactly
/// what makes Anthropic's tool loop answer HTTP 400 on the second call.
#[test]
fn signed_thinking_blocks_reach_the_next_request() {
    use crate::provider::{StreamChunk, ThinkingBlock};

    struct ThinkProvider {
        calls: AtomicUsize,
        seen: Arc<std::sync::Mutex<Vec<Vec<ChatMessage>>>>,
    }
    impl ModelProvider for ThinkProvider {
        fn id(&self) -> &str {
            "think"
        }
        fn model(&self) -> &str {
            "claude-sonnet-5"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("done\n[DONE]"))
        }
        fn chat_stream_live(
            &self,
            req: ChatRequest,
            on_chunk: &mut dyn FnMut(&StreamChunk),
        ) -> anyhow::Result<()> {
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.seen.lock().unwrap().push(req.messages.clone());
            if n == 0 {
                on_chunk(&StreamChunk::thinking_block(ThinkingBlock {
                    thinking: "read the file first".into(),
                    signature: "sig-xyz".into(),
                    redacted: None,
                }));
                on_chunk(&StreamChunk::tool(vec![crate::provider::ModelToolCall {
                    id: "t1".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path": "a.txt"}),
                    signature: None,
                }]));
            } else {
                on_chunk(&StreamChunk::text("done\n[DONE]"));
            }
            Ok(())
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    providers.register(ThinkProvider {
        calls: AtomicUsize::new(0),
        seen: seen.clone(),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: serde_json::json!({"type":"object","properties":{"path":{"type":"string"}}}),
        },
        |_args| Ok("file body".to_string()),
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "think".into(),
            max_steps: 4,
            ..Default::default()
        },
    );
    let outcome = agent.run("go").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);

    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "two requests expected, got {}", seen.len());
    let assistant = seen[1]
        .iter()
        .find(|m| m.role == crate::provider::Role::Assistant && !m.tool_calls.is_empty())
        .expect("assistant tool turn");
    assert_eq!(
        assistant.thinking_blocks.len(),
        1,
        "block must survive into request 2"
    );
    assert_eq!(assistant.thinking_blocks[0].signature, "sig-xyz");
    assert_eq!(assistant.thinking_blocks[0].thinking, "read the file first");
}

#[test]
fn cross_turn_context_is_retained() {
    let providers = Arc::new(ProviderRegistry::new());
    let (recorder, seen) = RecordingProvider::new();
    providers.register(recorder);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "rec".into(),
            max_steps: 2,
            ..Default::default()
        },
    );

    // Turn 1
    let _ = agent
        .run_continued(vec![ChatMessage::system("sys")], "call me Alice")
        .unwrap();
    // Turn 2 should see turn 1's user + assistant messages
    let _ = agent
        .run_continued(
            vec![
                ChatMessage::system("sys"),
                ChatMessage::user("call me Alice"),
                ChatMessage::assistant("understood"),
            ],
            "what is my name",
        )
        .unwrap();

    let seen = seen.lock().unwrap().last().cloned().unwrap_or_default();
    let seen_msgs = &seen.0;
    // history should include: system, turn1 user, turn1 assistant, turn2 user
    assert!(
        seen_msgs.iter().any(|m| m.contains("call me Alice")),
        "turn1 user missing: {seen:?}"
    );
    assert!(
        seen_msgs.iter().any(|m| m.contains("understood")),
        "turn1 assistant missing: {seen:?}"
    );
    assert!(
        seen_msgs.iter().any(|m| m.contains("what is my name")),
        "turn2 user missing: {seen:?}"
    );
}

#[test]
fn summarize_returns_provider_text() {
    // P26: LLM-driven compaction — summarize() is a one-shot tool-free call
    // that returns the provider's text, and None when the reply is empty.
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new(
        "mock",
        "mock-model",
        "## Objective\nLLM summary here",
    ));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "mock".into(),
            ..Default::default()
        },
    );
    let s = agent.summarize("conversation text", None).unwrap();
    assert_eq!(s.as_deref(), Some("## Objective\nLLM summary here"));
    let s2 = agent
        .summarize("conversation text", Some("prior summary"))
        .unwrap();
    assert_eq!(s2.as_deref(), Some("## Objective\nLLM summary here"));
}

#[test]
fn summarize_returns_none_on_empty_reply() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("empty", "mock-model", ""));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "empty".into(),
            ..Default::default()
        },
    );
    assert!(agent.summarize("c", None).unwrap().is_none());
}

#[test]
fn summarize_errors_when_provider_missing() {
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "nope".into(),
            ..Default::default()
        },
    );
    assert!(agent.summarize("c", None).is_err());
}

#[test]
fn agent_outcome_carries_provider_usage() {
    // P26: real token accounting — the provider's `usage` must surface on
    // AgentOutcome so the runtime can calibrate the next context trigger.
    struct UsageProvider;
    impl ModelProvider for UsageProvider {
        fn id(&self) -> &str {
            "usage"
        }
        fn model(&self) -> &str {
            "usage-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse {
                content: "done\n[DONE]".into(),
                tool_calls: Vec::new(),
                usage: Some(crate::provider::TokenUsage {
                    prompt_tokens: 5_000,
                    completion_tokens: 120,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                }),
                stop_reason: None,
            })
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(UsageProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "usage".into(),
            ..Default::default()
        },
    );
    let out = agent.run("hi").unwrap();
    assert_eq!(
        out.usage.map(|u| u.prompt_tokens),
        Some(5_000),
        "real prompt tokens surfaced"
    );
    assert_eq!(out.usage.map(|u| u.completion_tokens), Some(120));
}

#[test]
fn turn_totals_accumulate_across_every_request() {
    // v1.0.75: tokens/second divides CUMULATIVE output tokens by the time
    // spent inside model requests. A turn that makes several requests must
    // sum both. Reporting the LAST request's completion_tokens against the
    // WHOLE turn's duration is what made the figure read 0.x tok/s.
    use std::sync::Mutex;

    struct CountingProvider {
        calls: Mutex<usize>,
    }
    impl ModelProvider for CountingProvider {
        fn id(&self) -> &str {
            "counting"
        }
        fn model(&self) -> &str {
            "counting-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let mut n = self.calls.lock().unwrap();
            *n += 1;
            Ok(if *n <= 2 {
                ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: format!("call{n}"),
                        name: "read_file".into(),
                        // Different paths, so the repeat-call guard sees two
                        // distinct calls and lets the turn continue.
                        arguments: serde_json::json!({ "path": format!("/nonexistent/{n}") }),
                        signature: None,
                    }],
                    usage: Some(TokenUsage {
                        prompt_tokens: 100,
                        completion_tokens: 10,
                        cache_read_tokens: 0,
                        cache_creation_tokens: 0,
                    }),
                    stop_reason: None,
                }
            } else {
                ChatResponse {
                    content: "done\n[DONE]".into(),
                    tool_calls: Vec::new(),
                    usage: Some(TokenUsage {
                        prompt_tokens: 300,
                        completion_tokens: 25,
                        cache_read_tokens: 0,
                        cache_creation_tokens: 0,
                    }),
                    stop_reason: None,
                }
            })
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(CountingProvider {
        calls: std::sync::Mutex::new(0),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "counting".into(),
            ..Default::default()
        },
    );

    let out = agent.run("hi").unwrap();
    assert_eq!(
        out.model_calls, 3,
        "three model requests: two tool turns + the answer"
    );
    assert_eq!(
        out.total_completion_tokens, 45,
        "10 + 10 + 25 tokens, not the last 25"
    );
    // `usage` keeps its own meaning: the LAST request, for context calibration.
    assert_eq!(out.usage.map(|u| u.completion_tokens), Some(25));
    assert_eq!(out.usage.map(|u| u.prompt_tokens), Some(300));
    // Generation time can never exceed the turn it happened inside.
    assert!(
        out.generation_ms <= out.duration_ms + 5,
        "generation_ms {} must not exceed duration_ms {}",
        out.generation_ms,
        out.duration_ms
    );
}

#[test]
fn panicking_tool_is_reported_not_propagated() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(PanicCallProvider {
        step: std::sync::atomic::AtomicUsize::new(0),
    });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.read().register(PanickingTool);

    // Capture what the model was told about the failure.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_cb = seen.clone();

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "panic".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_tool_trace(move |_c, name, _args, ok, _ms, result| {
        seen_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{name}|{ok}|{result}"));
    });

    let outcome = agent.run("trigger the crash");
    assert!(
        outcome.is_ok(),
        "a panicking tool must not fail the turn: {outcome:?}"
    );
    let seen = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(!seen.is_empty(), "the tool trace should have fired");
    let row = &seen[0];
    assert!(row.starts_with("panic_tool|error|"), "got {row:?}");
    assert!(
        row.contains("crashed") && row.contains("boom from a tool"),
        "the model must be told what happened: {row:?}"
    );
}

#[test]
fn tool_start_fires_before_tool_trace() {
    use crate::tools::register_builtins;
    use std::sync::Mutex;

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(PythonCallProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        register_builtins(&reg);
    }

    // Record order of on_tool_start and on_tool invocations.
    let order = Arc::new(Mutex::new(Vec::new()));
    let order_start = order.clone();
    let order_end = order.clone();

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "py".into(),
            max_steps: 2,
            ..Default::default()
        },
    )
    .with_tool_start(move |_c, _n, _a| {
        order_start.lock().unwrap().push("start".to_string());
    })
    .with_tool_trace(move |_c, _n, _a, _ok, _ms, _r| {
        order_end.lock().unwrap().push("end".to_string());
    });

    let _ = agent.run("hi");
    let order = order.lock().unwrap().clone();
    assert!(!order.is_empty(), "callbacks should have fired: {order:?}");
    // The first observed event must be "start" before any "end".
    assert_eq!(
        order[0], "start",
        "on_tool_start must fire before on_tool: {order:?}"
    );
    // A "start" must be followed by an "end".
    assert!(
        order.contains(&"end".to_string()),
        "on_tool should also fire: {order:?}"
    );
}

#[test]
fn undecodable_bytes_fall_back_to_the_original() {
    // Never lose an image because the resizer failed.
    let junk = b"not an image at all".to_vec();
    assert!(shrink_for_vision(&junk, "image/png").is_none());
}

#[test]
fn loop_detection_injects_convergence_hint() {
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    providers.register(RepeatingProvider { seen: seen.clone() });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("1".to_string()),
    ));

    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "repeat".into(),
            max_steps: 6,
            ..Default::default()
        },
    );
    let _ = agent.run("loop");

    // At least one later request must contain the "Doom loop detected" hint,
    // proving the breaker rejected an identical repeat call.
    let seen = seen.lock().unwrap();
    assert!(
        seen.len() >= 2,
        "expected multiple model calls: {}",
        seen.len()
    );
    let any_hint = seen
        .iter()
        .any(|msgs| msgs.iter().any(|m| m.contains("Doom loop detected")));
    assert!(any_hint, "doom-loop breaker should fire: {seen:?}");
}

#[test]
fn build_task_written_then_done_settles_right_away() {
    // v1.0.23: [DONE] is the only stop signal. A build task that writes a
    // product and then emits [DONE] settles right away (the runtime build
    // verification loop is intentionally not forced).
    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "write_file".into(),
            description: "w".into(),
            parameters: serde_json::json!({}),
        },
        move |_| Ok("wrote 5 bytes to f.txt".to_string()),
    ));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "python_exec".into(),
            description: "p".into(),
            parameters: serde_json::json!({}),
        },
        move |_| Ok("exit_code=0\nstdout:\nOK".to_string()),
    ));
    let counter = Arc::new(AtomicUsize::new(0));
    struct BuildProvider(Arc<AtomicUsize>);
    impl ModelProvider for BuildProvider {
        fn id(&self) -> &str {
            "build"
        }
        fn model(&self) -> &str {
            "build-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n == 0 {
                // Round 1: write the product — no verify yet.
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "w1".into(),
                        name: "write_file".into(),
                        arguments: serde_json::json!({}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else if n == 1 {
                // Round 2: claims [DONE] WITHOUT running anything — the P29
                // gate MUST nudge (wrote_once && verified_count < 2).
                // Chinese reply below is a model-reply fixture — intentionally kept in Chinese.
                Ok(ChatResponse::text("\u{5b8c}\u{6210}\u{4e86}\n[DONE]"))
            } else if n == 2 {
                // Round 3: verifies once (python_exec) — count=1, still < 2.
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "p1".into(),
                        name: "python_exec".into(),
                        arguments: serde_json::json!({}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else if n == 3 {
                // Round 4: claims [DONE] with only ONE verify — gate nudges again.
                Ok(ChatResponse::text("done\n[DONE]"))
            } else if n == 4 {
                // Round 5: second verify (runtime smoke) — count=2.
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "p2".into(),
                        name: "python_exec".into(),
                        arguments: serde_json::json!({}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                // Round 6: verified ×2 → settle.
                Ok(ChatResponse::text("done\n[DONE]"))
            }
        }
    }
    providers.register(BuildProvider(counter));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "build".into(),
            max_steps: 12,
            ..Default::default()
        },
    );
    // v1.0.23 contract: the [DONE] marker settles immediately, so the build
    // task ends right after the write turn (no forced re-verification loop).
    // Chinese task text below is a user-input fixture — intentionally kept in Chinese.
    let outcome = agent
        .run("\u{521b}\u{5efa}\u{4e00}\u{4e2a}\u{6e38}\u{620f}")
        .unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled, "must settle");
    assert_eq!(
        outcome.tool_calls, 1,
        "write turn only; [DONE] settles immediately, got {}",
        outcome.tool_calls
    );
}

#[test]
fn simple_build_task_requires_one_verification() {
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Vec<ChatMessage>>::new()));
    struct WriteThenDone { calls: AtomicUsize, seen: Arc<std::sync::Mutex<Vec<Vec<ChatMessage>>>> }
    impl ModelProvider for WriteThenDone {
        fn id(&self) -> &str { "write_then_done" }
        fn model(&self) -> &str { "write-then-done-model" }
        fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.seen.lock().unwrap().push(req.messages.clone());
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall { id: "w1".into(), name: "write_file".into(), arguments: serde_json::json!({"path": "a.txt", "content": "hi"}), signature: None }],
                    usage: None, stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("wrote it\n[DONE]"))
            }
        }
    }
    providers.register(WriteThenDone { calls: AtomicUsize::new(0), seen: seen.clone() });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec { name: "write_file".into(), description: "w".into(), parameters: serde_json::json!({"type": "object"}) },
        move |_| Ok("wrote a.txt".to_string()),
    ));
    let agent = Agent::new(providers, tools, AgentConfig { provider_id: "write_then_done".into(), max_steps: 10, ..Default::default() });
    let outcome = agent.run("write a python script").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.tool_calls, 1, "no verification command was run");
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    for msgs in seen.iter() {
        for m in msgs {
            for banned in ["has not been verified at runtime", "Write the tests", "You wrote tests but have not run", "Done means verify", "<plan-ledger"] {
                assert!(!m.content.contains(banned), "model request contained forced-verification text {banned:?}: {}", m.content);
            }
        }
    }
}

#[test]
fn non_build_task_write_requires_verification() {
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Vec<ChatMessage>>::new()));
    struct WriteThenDone { calls: AtomicUsize, seen: Arc<std::sync::Mutex<Vec<Vec<ChatMessage>>>> }
    impl ModelProvider for WriteThenDone {
        fn id(&self) -> &str { "write_then_done" }
        fn model(&self) -> &str { "write-then-done-model" }
        fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.seen.lock().unwrap().push(req.messages.clone());
            if self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall { id: "w1".into(), name: "write_file".into(), arguments: serde_json::json!({"path": "a.txt", "content": "hi"}), signature: None }],
                    usage: None, stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("wrote it\n[DONE]"))
            }
        }
    }
    providers.register(WriteThenDone { calls: AtomicUsize::new(0), seen: seen.clone() });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec { name: "write_file".into(), description: "w".into(), parameters: serde_json::json!({"type": "object"}) },
        move |_| Ok("wrote a.txt".to_string()),
    ));
    let agent = Agent::new(providers, tools, AgentConfig { provider_id: "write_then_done".into(), max_steps: 10, ..Default::default() });
    let outcome = agent.run("write pytest unit test file").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(outcome.steps, 2);
    assert_eq!(outcome.tool_calls, 1, "no verification command was run");
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    for msgs in seen.iter() {
        for m in msgs {
            for banned in ["has not been verified at runtime", "Write the tests", "You wrote tests but have not run", "Done means verify", "<plan-ledger"] {
                assert!(!m.content.contains(banned), "model request contained forced-verification text {banned:?}: {}", m.content);
            }
        }
    }
}

#[test]
fn self_evolved_tool_is_callable_in_later_turn_of_same_session() {
    // P-self-evolve fix (end-to-end through the REAL agent loop): a tool
    // created via self_evolve on turn 1 must be registered into the ACTIVE
    // session registry so the model can call it on turn 2 — not only after
    // a restart.
    // Serialise against the other test that points CLOSE_CODE_TOOLS_DIR at
    // its own temp dir; the env var is process-global and the harness runs
    // tests in parallel threads.
    let _env_guard = crate::test_support::lock_env();
    let _ = tracing_subscriber::fmt()
        .with_env_filter("close_core::agent=info")
        .with_test_writer()
        .try_init();
    let iso = std::env::temp_dir().join(format!("close_agent_selfevolve_{}", std::process::id()));
    std::env::set_var("CLOSE_CODE_TOOLS_DIR", &iso);

    // Mock provider: turn 1 → self_evolve to create add_two; turn 2 → call
    // add_two(3,4); turn 3 → final answer with [DONE].
    struct EvolveProvider(Arc<AtomicUsize>);
    impl ModelProvider for EvolveProvider {
        fn id(&self) -> &str {
            "evolve"
        }
        fn model(&self) -> &str {
            "evolve-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let call = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let body = r#"let a = arg(&args, "a");
let b = arg(&args, "b");
format!("{}", a.parse::<i64>().unwrap() + b.parse::<i64>().unwrap())"#;
            let call_for = |name: &str, args: serde_json::Value| crate::provider::ModelToolCall {
                id: format!("c{call}"),
                name: name.into(),
                arguments: args,
                signature: None,
            };
            match call {
                0 => Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![call_for(
                        "self_evolve",
                        serde_json::json!({
                            "name": "add_two",
                            "description": "sum two numbers",
                            "schema": {"type":"object","properties":{"a":{"type":"number"},"b":{"type":"number"}}},
                            "body": body,
                            "persist": false,
                        }),
                    )],
                    usage: None,
                    stop_reason: None,
                }),
                1 => Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![call_for("add_two", serde_json::json!({"a": 3, "b": 4}))],
                    usage: None,
                    stop_reason: None,
                }),
                _ => Ok(ChatResponse::text("result computed\n[DONE]")),
            }
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    let provider_calls = Arc::new(AtomicUsize::new(0));
    providers.register(EvolveProvider(provider_calls.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools
        .write()
        .register(crate::tools::self_evolve::SelfEvolveTool);

    // Capture the add_two tool output to prove it actually RAN (3+4=7).
    let add_two_out = Arc::new(std::sync::Mutex::new(String::new()));
    let add_two_out2 = add_two_out.clone();
    // Also capture the self_evolve result so a failure explains WHY the
    // evolved tool was not callable (e.g. a compilation error).
    let evolve_out = Arc::new(std::sync::Mutex::new(String::new()));
    let evolve_out2 = evolve_out.clone();
    let mut agent = Agent::new(
        providers,
        tools.clone(),
        AgentConfig {
            provider_id: "evolve".into(),
            max_steps: 4,
            trust_mode: true,
            // v1.0.126: `self_evolve`'s `body` is now an execution surface, so
            // smart mode asks before compiling it (review §16 item 2). This test
            // is about tool registration across turns, not about the gate, so it
            // runs with the gate off — the gating behaviour itself is pinned by
            // `safety::self_evolve_body_is_an_execution_surface` and the agent
            // gate tests.
            intercept: crate::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );
    agent.on_tool = Some(Arc::new(move |_c, name, _args, _ok, _ms, output| {
        if name == "add_two" {
            *add_two_out2.lock().unwrap() = output.to_string();
        } else if name == "self_evolve" {
            *evolve_out2.lock().unwrap() = output.to_string();
        }
    }));
    let outcome = agent.run("create and use a tool").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    let present = tools.read().tool("add_two").is_some();
    assert_eq!(
            outcome.tool_calls,
            2,
            "self_evolve + add_two must both execute, got {}. add_two_in_registry={}. provider_calls={}. steps={}. self_evolve said: {:?}",
            outcome.tool_calls,
            present,
            provider_calls.load(std::sync::atomic::Ordering::Relaxed),
            outcome.steps,
            evolve_out.lock().unwrap()
        );
    // The add_two tool must have run with JSON args and returned 3 + 4 = 7.
    assert!(
        add_two_out.lock().unwrap().contains("7"),
        "add_two should compute 7 from JSON args, got: {:?}",
        add_two_out.lock().unwrap()
    );
}

#[test]
fn streamed_answer_has_no_per_chunk_newlines() {
    // Regression: the accumulator inserted a '\n' before EVERY streamed
    // chunk (intended only between turns), so a token-by-token stream became
    // "H\ne\nl\nl\no" — mangling the persisted answer, splitting the [DONE]
    // marker, and breaking Markdown. The answer must be the plain
    // concatenation with no spurious newlines.
    struct ChunkedProvider;
    impl crate::provider::ModelProvider for ChunkedProvider {
        fn id(&self) -> &str {
            "chunked"
        }
        fn model(&self) -> &str {
            "chunked-model"
        }
        fn chat(
            &self,
            _req: crate::provider::ChatRequest,
        ) -> anyhow::Result<crate::provider::ChatResponse> {
            Ok(crate::provider::ChatResponse::text("Hello world\n[DONE]"))
        }
        fn chat_stream(
            &self,
            _req: crate::provider::ChatRequest,
        ) -> anyhow::Result<Vec<crate::provider::StreamChunk>> {
            let toks = ["Hel", "lo ", "**wor", "ld**", "\n", "[DO", "NE]"];
            Ok(toks
                .iter()
                .map(|t| crate::provider::StreamChunk::text(*t))
                .collect())
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ChunkedProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "chunked".into(),
            max_steps: 4,
            ..Default::default()
        },
    );
    let outcome = agent.run("say hi").unwrap();
    assert!(
        !outcome.answer.contains('\n'),
        "answer must not contain per-chunk newlines: {:?}",
        outcome.answer
    );
    assert!(
        outcome.answer.starts_with("Hello"),
        "tokens concatenated: {:?}",
        outcome.answer
    );
    assert!(
        outcome.answer.contains("**world**"),
        "streamed markdown intact: {:?}",
        outcome.answer
    );
}

#[test]
fn streamed_newlines_survive_agent_accumulation() {
    struct NlProvider;
    impl crate::provider::ModelProvider for NlProvider {
        fn id(&self) -> &str {
            "nl"
        }
        fn model(&self) -> &str {
            "nl-model"
        }
        fn chat(
            &self,
            _req: crate::provider::ChatRequest,
        ) -> anyhow::Result<crate::provider::ChatResponse> {
            Ok(crate::provider::ChatResponse::text("x"))
        }
        fn chat_stream(
            &self,
            _req: crate::provider::ChatRequest,
        ) -> anyhow::Result<Vec<crate::provider::StreamChunk>> {
            Ok(vec![
                crate::provider::StreamChunk::text("## H\n"),
                crate::provider::StreamChunk::text("\n- a\n"),
                crate::provider::StreamChunk::text("- b\n[DONE]"),
            ])
        }
    }
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(NlProvider);
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "nl".into(),
            max_steps: 4,
            ..Default::default()
        },
    );
    let outcome = agent.run("hi").unwrap();
    assert!(
        outcome.answer.contains('\n'),
        "newlines must survive: {:?}",
        outcome.answer
    );
    assert!(
        outcome.answer.contains("## H"),
        "answer={:?}",
        outcome.answer
    );
}

/// I4: Stop unblocks the wait immediately and the call reports cancelled.
#[test]
fn a_stop_during_the_wait_returns_cancelled() {
    let _g = crate::approval::test_guard();
    let file = temp_file("cancel");
    let agent = Arc::new(agent_with(
        JudgeProvider {
            answer: "unused".into(),
            calls: Arc::new(AtomicUsize::new(0)),
        },
        AgentConfig {
            max_steps: 2,
            approval_timeout_secs: 30,
            ..Default::default()
        },
    ));
    let flag = agent.cancel_flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        flag.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let gate = crate::approval::with_router(
        Some(Arc::new(|_v: &crate::approval::ApprovalView| {})),
        || {
            let mut state = crate::intercept::GateState::default();
            agent.intercept_gate(
                "delete_file",
                &serde_json::json!({"path": file.to_string_lossy()}),
                "{}",
                "call-cancel",
                &mut state,
            )
        },
    );
    match gate {
        crate::intercept::Gate::Answer { result, status } => {
            assert_eq!(status, "cancelled");
            assert!(result.starts_with("[cancelled]"), "got: {result}");
        }
        crate::intercept::Gate::Allow => panic!("a stopped wait must not run"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "Stop must not wait for the 30 s ceiling (took {:?})",
        started.elapsed()
    );
}

/// P0-3: `off` restores 1.0.124 behaviour (no gate at all).
#[test]
fn off_runs_the_same_call_without_asking() {
    let file = temp_file("off");
    let path = file.to_string_lossy().to_string();
    let mut agent = agent_with(
        ScriptedProvider::new(vec![("delete_file", serde_json::json!({"path": path}))]),
        AgentConfig {
            max_steps: 3,
            intercept: crate::intercept::InterceptMode::Off,
            ..Default::default()
        },
    );
    let answers = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = answers.clone();
    agent.on_tool = Some(Arc::new(move |_id, _name, _args, _status, _ms, result| {
        sink.lock().unwrap().push(result.to_string());
    }));
    agent.run("delete it").expect("run");
    let all = answers.lock().unwrap().join("\n");
    assert!(
        all.contains("deleted"),
        "off means the call runs; got: {all}"
    );
}
