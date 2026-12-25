//! v3.2 (agent loop parity) end-to-end tests over the real Agent loop.
//!
//! Covers the turn/step state machine (persistent records + live events),
//! lifecycle waterfalls and extension points, followup/steer/inject queues
//! including turn-end injection, the bounded rolling tool pool with exclusive
//! barriers and concurrency declarations, and the retry policy / recovery
//! chain. Every test uses an isolated data dir env (the runner sets
//! CLOSE_CODE_DATA_DIR/HOME) and explicit in-memory or tempfile sinks.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use close_core::agent::{Agent, AgentConfig};
use close_core::inbox::{AgentInbox, InboxMessage, InboxTarget};
use close_core::llm_retry::{FailureCode, RetryPolicy};
use close_core::loop_log::{
    CheckpointStore, JsonlLoopLog, LoopLogSink, LoopRecord, MemoryCheckpointStore, MemoryLoopLog,
    SharedCheckpointStore, SharedInbox, SharedLoopLog,
};
use close_core::loop_state::{
    LoopExtension, LoopExtensions, PreStepDecision, PreStepInput, PreStepNext, RequestControls,
    RequestErrorAction, RequestErrorInput, RequestErrorNext, RequestNext, TurnEndReason,
    TurnStoppingInput,
};
use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{FnTool, Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};
use close_core::tool_scheduler::{
    ConcurrencyClass, DEFAULT_MAX_PARALLEL_TOOL_CALLS,
};
use parking_lot::RwLock;
use serde_json::{json, Value};

/// A scripted provider: each call pops the next result; every request is saved.
struct ScriptedProvider {
    id: String,
    responses: Mutex<VecDeque<Result<String, String>>>,
    requests: Mutex<Vec<ChatRequest>>,
    calls: AtomicUsize,
}

impl ScriptedProvider {
    fn new(responses: Vec<Result<&str, &str>>) -> Arc<Self> {
        Arc::new(Self {
            id: "scripted".to_string(),
            responses: Mutex::new(
                responses
                    .into_iter()
                    .map(|r| r.map(str::to_string).map_err(str::to_string))
                    .collect(),
            ),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn with_script(script: Vec<ScriptStep>) -> Arc<Self> {
        Arc::new(Self {
            id: "scripted".to_string(),
            responses: Mutex::new(
                script
                    .into_iter()
                    .map(|s| match s {
                        ScriptStep::Text(t) => Ok(t.to_string()),
                        ScriptStep::Error(e) => Err(e.to_string()),
                        ScriptStep::ToolCalls(calls) => {
                            // Marker: the "tool-calls" prefix carries the
                            // provider's tool call list through chat().
                            let encoded = serde_json::to_string(
                                &calls
                                    .into_iter()
                                    .map(|(id, name, args)| json!({"id": id, "name": name, "args": args}))
                                    .collect::<Vec<_>>(),
                            )
                            .unwrap();
                            Ok(format!("\u{1}tool-calls:{encoded}"))
                        }
                    })
                    .collect(),
            ),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

enum ScriptStep {
    Text(&'static str),
    Error(&'static str),
    ToolCalls(Vec<(&'static str, &'static str, Value)>),
}

impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn model(&self) -> &str {
        "scripted-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(req);
        let next = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok("script exhausted\n[DONE]".to_string()));
        match next {
            Ok(text) => {
                if let Some(rest) = text.strip_prefix("\u{1}tool-calls:") {
                    let parsed: Vec<Value> = serde_json::from_str(rest).unwrap_or_default();
                    let tool_calls = parsed
                        .into_iter()
                        .map(|v| ModelToolCall {
                            id: v["id"].as_str().unwrap_or("c").to_string(),
                            name: v["name"].as_str().unwrap_or("").to_string(),
                            arguments: v["args"].clone(),
                            signature: None,
                        })
                        .collect();
                    Ok(ChatResponse {
                        content: String::new(),
                        tool_calls,
                        usage: None,
                        stop_reason: None,
                    })
                } else {
                    Ok(ChatResponse::text(text))
                }
            }
            Err(msg) => Err(anyhow::anyhow!(msg)),
        }
    }
}

/// Registration wrapper so tests can keep the shared scripted provider for
/// assertions while the registry owns a plain `ModelProvider` value.
#[derive(Clone)]
struct ProviderHandle(Arc<ScriptedProvider>);

impl ModelProvider for ProviderHandle {
    fn id(&self) -> &str {
        self.0.id()
    }
    fn model(&self) -> &str {
        self.0.model()
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.0.chat(req)
    }
}

fn mem_agent_config(
    provider: &str,
    log: &MemoryLoopLog,
    cps: &MemoryCheckpointStore,
) -> AgentConfig {
    AgentConfig {
        provider_id: provider.to_string(),
        max_steps: 8,
        session_id: "v32-test-session".to_string(),
        task_id: "v32-test-task".to_string(),
        journal_enabled: false,
        loop_log_sink: Some(SharedLoopLog(Arc::new(log.clone()) as Arc<dyn LoopLogSink>)),
        loop_checkpoint_store: Some(SharedCheckpointStore(
            Arc::new(cps.clone()) as Arc<dyn CheckpointStore>
        )),
        ..Default::default()
    }
}

fn setup(
    responses: Vec<Result<&str, &str>>,
) -> (Arc<ScriptedProvider>, Arc<RwLock<ToolRegistry>>, Arc<MemoryLoopLog>, Arc<MemoryCheckpointStore>) {
    let provider = ScriptedProvider::new(responses);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    (provider, tools, log, cps)
}

fn register_read_tool(tools: &RwLock<ToolRegistry>, name: &str, result: &'static str) {
    tools.write().register(FnTool::new(
        ToolSpec {
            name: name.to_string(),
            description: "test read".into(),
            parameters: json!({}),
        },
        move |_| Ok(result.to_string()),
    ));
}

fn scripted_agent(
    provider: &Arc<ScriptedProvider>,
    tools: &Arc<RwLock<ToolRegistry>>,
    log: &Arc<MemoryLoopLog>,
    cps: &Arc<MemoryCheckpointStore>,
    provider_id: &str,
) -> Agent {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    Agent::new(
        providers,
        tools.clone(),
        mem_agent_config(provider_id, log, cps),
    )
}

fn event_collector() -> (Arc<Mutex<Vec<Value>>>, impl Fn(&str) + Send + Sync + 'static) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    (events, move |json: &str| {
        if let Ok(v) = serde_json::from_str::<Value>(json) {
            sink.lock().unwrap().push(v);
        }
    })
}

fn kinds(log: &MemoryLoopLog) -> Vec<&'static str> {
    log.snapshot()
        .iter()
        .filter(|r| !matches!(r, LoopRecord::TurnPhase { .. }))
        .map(|r| r.kind())
        .collect()
}

#[test]
fn turn_step_tool_events_are_durable_and_live_loop_state_is_emitted() {
    // Round 1 calls read_file; round 2 finishes with [DONE].
    let script = vec![
        ScriptStep::ToolCalls(vec![("call-1", "read_file", json!({"path": "a.txt"}))]),
        ScriptStep::Text("done\n[DONE]"),
    ];
    let provider = ScriptedProvider::with_script(script);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    register_read_tool(&tools, "read_file", "file-content");
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let (events, sink) = event_collector();
    let agent = Agent::new(
        providers,
        tools,
        mem_agent_config("scripted", &log, &cps),
    )
    .with_event_sink(sink);
    let outcome = agent.run("read a.txt").expect("run succeeds");
    assert_eq!(outcome.steps, 2, "one tool step + one final step");
    assert_eq!(outcome.tool_calls, 1);
    assert_eq!(
        kinds(&log),
        vec![
            "turn/start",
            "step/start",
            "tool/call",
            "tool/result",
            "step/end",
            "step/start",
            "step/end",
            "turn/end"
        ]
    );
    let snap = log.snapshot();
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::ToolResult { name, ok: true, content, .. } if name == "read_file" && content == "file-content")));
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Completed, .. })));
    // Durable tool/call carries the model's arguments verbatim.
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::ToolCall { name, arguments, .. } if name == "read_file" && arguments.contains("a.txt"))));
    // Live events: loop_state moved through tool_batch and closed idle; the
    // existing turn_outcome event still arrives.
    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| e["type"] == "loop_state" && e["phase"] == "tool_batch"));
    assert!(evs.iter().any(|e| e["type"] == "loop_state" && e["phase"] == "idle"));
    assert!(evs.iter().any(|e| e["type"] == "turn_outcome"));
    // Checkpoint reflects the last turn/step and a clean idle phase.
    let cp = cps.load().expect("checkpoint saved");
    assert_eq!(cp.turn, 1);
    assert_eq!(cp.step, 2);
    assert_eq!(cp.phase, "idle");
}

struct RejectPreStep(&'static str);
impl LoopExtension for RejectPreStep {
    fn name(&self) -> &str {
        "reject-pre-step"
    }
    fn pre_step(&self, _input: PreStepInput, _next: PreStepNext<'_>) -> PreStepDecision {
        PreStepDecision::reject(self.0)
    }
}

#[test]
fn pre_step_rejection_closes_the_turn_without_a_step() {
    let provider = ScriptedProvider::new(vec![Ok("never called\n[DONE]")]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let exts = Arc::new(LoopExtensions::new().with(Arc::new(RejectPreStep("policy veto"))));
    let agent = Agent::new(
        providers,
        tools,
        mem_agent_config("scripted", &log, &cps),
    )
    .with_loop_extensions(exts);
    let _outcome = agent.run("do something").expect("reject is a clean ending");
    assert_eq!(provider.call_count(), 0, "a rejected pre-step sends no model request");
    let snap = log.snapshot();
    let filtered = kinds(&log);
    assert_eq!(filtered, vec!["turn/start", "turn/end"]);
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Blocked { reason }, .. } if reason == "policy veto")));
    let cp = cps.load().unwrap();
    assert_eq!(cp.phase, "idle");
}

struct RewritePreStep;
impl LoopExtension for RewritePreStep {
    fn name(&self) -> &str {
        "rewrite-pre-step"
    }
    fn pre_step(&self, mut input: PreStepInput, next: PreStepNext<'_>) -> PreStepDecision {
        input.messages.push("pre-step injected context".into());
        next(input)
    }
    fn request(&self, mut input: RequestControls, next: RequestNext<'_>) -> RequestControls {
        input.temperature = Some(0.42);
        next(input)
    }
}

struct ChangeModel;
impl LoopExtension for ChangeModel {
    fn name(&self) -> &str {
        "change-model"
    }
    fn request(&self, mut input: RequestControls, next: RequestNext<'_>) -> RequestControls {
        input.model = "another-model".into();
        next(input)
    }
}

#[test]
fn pre_step_and_request_waterfalls_rewrite_controls_and_reject_route_changes() {
    let provider = ScriptedProvider::new(vec![Ok("ok\n[DONE]")]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let exts = Arc::new(LoopExtensions::new().with(Arc::new(RewritePreStep)));
    let agent = Agent::new(
        providers.clone(),
        tools.clone(),
        mem_agent_config("scripted", &log, &cps),
    )
    .with_loop_extensions(exts);
    agent.run("task").expect("run succeeds");
    let reqs = provider.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].temperature, Some(0.42), "request waterfall adjusted sampling");
    assert!(
        reqs[0]
            .messages
            .iter()
            .any(|m| m.content.contains("pre-step injected context")),
        "pre-step rewrite reached the model: {:?}",
        reqs[0].messages.iter().map(|m| &m.content).collect::<Vec<_>>()
    );

    // provider/model/reasoning-effort are fixed at step preparation: a
    // listener proposing a different model is rejected before the request.
    let provider2 = ScriptedProvider::new(vec![Ok("unused\n[DONE]")]);
    let providers2 = Arc::new(ProviderRegistry::new());
    providers2.register(ProviderHandle(provider2.clone()));
    let log2 = Arc::new(MemoryLoopLog::new());
    let cps2 = Arc::new(MemoryCheckpointStore::new());
    let agent2 = Agent::new(
        providers2,
        tools,
        mem_agent_config("scripted", &log2, &cps2),
    )
    .with_loop_extensions(Arc::new(LoopExtensions::new().with(Arc::new(ChangeModel))));
    let err = agent2.run("task").expect_err("route change must be rejected");
    assert!(
        err.to_string().contains("agent/request proposed")
            && err.to_string().contains("another-model"),
        "unexpected error: {err:#}"
    );
    assert_eq!(provider2.call_count(), 0, "no request sent after a rejected route change");
    assert!(
        log2.snapshot().iter().any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Error { .. }, .. })),
        "the early error still closes the durable turn"
    );
}

#[test]
fn retry_policy_recovers_transient_failures_and_records_durable_events() {
    let provider = ScriptedProvider::new(vec![
        Err("HTTP 503 Service Unavailable"),
        Err("HTTP 503 Service Unavailable"),
        Ok("recovered\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let (events, sink) = event_collector();
    let retry_log = Arc::new(Mutex::new(Vec::new()));
    let retry_log2 = retry_log.clone();
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.retry_policy = RetryPolicy::normal(3).with_delays(1, 1, 0.0);
    let agent = Agent::new(providers, tools, cfg)
        .with_event_sink(sink)
        .with_model_retry(move |evt| retry_log2.lock().unwrap().push(evt));
    let outcome = agent.run("hello").expect("transient errors recover");
    assert!(outcome.answer.contains("recovered"));
    assert_eq!(provider.call_count(), 3, "two retries then success");

    let snap = log.snapshot();
    let retries: Vec<&LoopRecord> = snap
        .iter()
        .filter(|r| matches!(r, LoopRecord::LlmRetry { .. }))
        .collect();
    let started: Vec<&LoopRecord> = snap
        .iter()
        .filter(|r| matches!(r, LoopRecord::LlmRetryStarted { .. }))
        .collect();
    assert_eq!(retries.len(), 2);
    assert_eq!(started.len(), 2);
    // Ordering: each llm/retry is durable BEFORE its llm/retry-started.
    let pos = |kind: &str, nth: usize| -> usize {
        snap.iter()
            .enumerate()
            .filter(|(_, r)| r.kind() == kind)
            .map(|(i, _)| i)
            .nth(nth)
            .unwrap()
    };
    assert!(pos("llm/retry", 0) < pos("llm/retry-started", 0));
    assert!(pos("llm/retry-started", 0) < pos("llm/retry", 1));
    assert!(pos("llm/retry", 1) < pos("llm/retry-started", 1));
    assert!(snap.iter().any(|r| matches!(
        r,
        LoopRecord::LlmRetry { retry: 1, max_retries: Some(3), delay_ms: 1, mode, code, .. }
            if mode == "normal" && code == "SERVER"
    )));
    // Live events mirror the durable facts.
    let evs = events.lock().unwrap();
    assert_eq!(evs.iter().filter(|e| e["type"] == "retry_scheduled").count(), 2);
    assert_eq!(evs.iter().filter(|e| e["type"] == "retry_started").count(), 2);
    // Existing UI retry callback still reports each attempt then success.
    assert_eq!(
        *retry_log.lock().unwrap(),
        vec![Some((1, 3)), Some((2, 3)), None]
    );
}

#[test]
fn non_retryable_auth_failure_is_sent_once_and_closes_turn_with_error() {
    let provider = ScriptedProvider::new(vec![Err("HTTP 401 Unauthorized: bad key")]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.retry_policy = RetryPolicy::normal(3).with_delays(1, 1, 0.0);
    let agent = Agent::new(providers, tools, cfg);
    let err = agent.run("hello").expect_err("auth refusal is terminal");
    assert!(!err.to_string().is_empty());
    assert_eq!(provider.call_count(), 1, "401 must not be retried");
    let snap = log.snapshot();
    assert!(!snap.iter().any(|r| matches!(r, LoopRecord::LlmRetry { .. })));
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Error { .. }, .. })));
}

#[test]
fn context_overflow_recovery_chain_still_compacts_and_retries_once() {
    let provider = ScriptedProvider::new(vec![
        Err("HTTP 400 context_length_exceeded: maximum context length exceeded"),
        Ok("compacted reply\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.retry_policy = RetryPolicy::normal(3).with_delays(1, 1, 0.0);
    let agent = Agent::new(providers, tools, cfg);
    let outcome = agent.run("hello").expect("overflow recovery");
    assert!(outcome.answer.contains("compacted reply"));
    assert_eq!(provider.call_count(), 2, "overflow is not retried by the retry policy; the loop compacts and re-sends once");
    assert!(!log.snapshot().iter().any(|r| matches!(r, LoopRecord::LlmRetry { .. })));
}

struct RetryAuthOnce {
    used: AtomicBool,
    handled: AtomicUsize,
}
impl LoopExtension for RetryAuthOnce {
    fn name(&self) -> &str {
        "retry-auth-once"
    }
    fn request_error(
        &self,
        input: &RequestErrorInput,
        next: RequestErrorNext<'_>,
    ) -> RequestErrorAction {
        if input.failure.code == FailureCode::Auth
            && !self.used.swap(true, Ordering::SeqCst)
        {
            self.handled.fetch_add(1, Ordering::SeqCst);
            return RequestErrorAction::Retry;
        }
        next(input)
    }
}

#[test]
fn request_error_waterfall_delegates_ineligible_failures_to_downstream_recovery() {
    let provider = ScriptedProvider::new(vec![
        Err("HTTP 401 unauthorized"),
        Ok("handled downstream\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.retry_policy = RetryPolicy::normal(3).with_delays(1, 1, 0.0);
    let ext = Arc::new(RetryAuthOnce {
        used: AtomicBool::new(false),
        handled: AtomicUsize::new(0),
    });
    let exts = Arc::new(LoopExtensions::new().with(ext.clone()));
    let agent = Agent::new(providers, tools, cfg).with_loop_extensions(exts);
    let outcome = agent.run("hello").expect("downstream recovery handled it");
    assert!(outcome.answer.contains("handled downstream"));
    assert_eq!(ext.handled.load(Ordering::SeqCst), 1);
    assert_eq!(provider.call_count(), 2);
    assert!(
        !log.snapshot().iter().any(|r| matches!(r, LoopRecord::LlmRetry { .. })),
        "the retry policy delegated; it did not schedule its own retry"
    );
}

struct InjectAtTurnStop {
    injected: AtomicUsize,
}
impl LoopExtension for InjectAtTurnStop {
    fn name(&self) -> &str {
        "inject-at-turn-stop"
    }
    fn turn_stopping(&self, input: &TurnStoppingInput) {
        if self.injected.fetch_add(1, Ordering::SeqCst) == 0 {
            assert!(input.inject("late guidance for the next step"));
        }
    }
}

#[test]
fn turn_stopping_injection_keeps_the_turn_open_for_another_step() {
    let provider = ScriptedProvider::with_script(vec![
        ScriptStep::Text("first answer\n[DONE]"),
        ScriptStep::Text("second answer\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let ext = Arc::new(InjectAtTurnStop {
        injected: AtomicUsize::new(0),
    });
    let agent = Agent::new(
        providers,
        tools,
        mem_agent_config("scripted", &log, &cps),
    )
    .with_loop_extensions(Arc::new(LoopExtensions::new().with(ext.clone())));
    let _outcome = agent.run("hello").expect("run succeeds");
    assert_eq!(provider.call_count(), 2, "injected input opens another step in the SAME turn");
    let reqs = provider.requests();
    assert!(reqs[1]
        .messages
        .iter()
        .any(|m| m.content.contains("late guidance for the next step")));
    let snap = log.snapshot();
    let turn_starts = snap.iter().filter(|r| matches!(r, LoopRecord::TurnStart { .. })).count();
    let turn_ends = snap.iter().filter(|r| matches!(r, LoopRecord::TurnEnd { .. })).count();
    let step_starts = snap.iter().filter(|r| matches!(r, LoopRecord::StepStart { .. })).count();
    assert_eq!(turn_starts, 1, "turn-end injection stays inside the open turn");
    assert_eq!(turn_ends, 1);
    assert_eq!(step_starts, 2);
}

#[test]
fn inbox_inject_and_followup_are_delivered_at_step_and_turn_boundaries() {
    let provider = ScriptedProvider::with_script(vec![
        ScriptStep::ToolCalls(vec![("c1", "read_file", json!({"path": "a"}))]),
        ScriptStep::Text("first turn done\n[DONE]"),
        ScriptStep::Text("second turn done\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let log_arc: Arc<dyn LoopLogSink> = log.clone();
    let inbox = Arc::new(AgentInbox::new(log_arc));
    let inbox_for_tool = inbox.clone();
    let seen = Arc::new(AtomicUsize::new(0));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "test read".into(),
            parameters: json!({}),
        },
        move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                inbox_for_tool.inject("injected note");
                inbox_for_tool.followup("second prompt");
            }
            Ok("content".to_string())
        },
    ));
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.inbox = Some(SharedInbox(inbox.clone()));
    let agent = Agent::new(providers, tools, cfg);
    let outcome = agent.run("first task").expect("run succeeds");
    assert!(outcome.answer.contains("first turn done"));
    assert!(outcome.answer.contains("second turn done"));
    let reqs = provider.requests();
    assert_eq!(reqs.len(), 3, "tool call, injected step, followup turn");
    assert!(reqs[1]
        .messages
        .iter()
        .any(|m| m.content.contains("injected note")));
    assert!(reqs[2]
        .messages
        .iter()
        .any(|m| m.content.contains("second prompt")));
    let snap = log.snapshot();
    let turn_starts = snap.iter().filter(|r| matches!(r, LoopRecord::TurnStart { .. })).count();
    let turn_ends = snap.iter().filter(|r| matches!(r, LoopRecord::TurnEnd { .. })).count();
    assert_eq!(turn_starts, 2, "followup opened a second durable turn");
    assert_eq!(turn_ends, 2);
    assert!(inbox.next_turn().is_empty());
    assert!(inbox.next_step().is_empty());
}

#[test]
fn cancel_clears_pending_inbox_unless_keep_inbox_is_set() {
    let provider = ScriptedProvider::new(vec![Ok("never\n[DONE]")]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let log_arc: Arc<dyn LoopLogSink> = log.clone();
    let inbox = Arc::new(AgentInbox::new(log_arc));
    let mut cfg = mem_agent_config("scripted", &log, &cps);
    cfg.inbox = Some(SharedInbox(inbox.clone()));
    let agent = Agent::new(providers.clone(), tools.clone(), cfg.clone());
    agent.followup("later");
    agent.steer("now");
    agent.cancel(false);
    assert!(!inbox.has_pending(), "cancel clears followup and steer queues by default");
    let outcome = agent.run("hello").expect("cancelled run settles cleanly");
    let _ = outcome;
    assert_eq!(provider.call_count(), 0, "cancelled run sends no model request");
    let snap = log.snapshot();
    assert!(snap.iter().any(|r| matches!(r, LoopRecord::TurnEnd { reason: TurnEndReason::Aborted { .. }, .. })));

    // keep_inbox leaves queued work intact.
    let inbox2_log: Arc<dyn LoopLogSink> = Arc::new(MemoryLoopLog::new());
    let inbox2 = Arc::new(AgentInbox::new(inbox2_log));
    let mut cfg2 = mem_agent_config("scripted", &log, &cps);
    cfg2.inbox = Some(SharedInbox(inbox2.clone()));
    let agent2 = Agent::new(providers, tools, cfg2);
    agent2.followup("keep me");
    agent2.cancel(true);
    assert_eq!(inbox2.next_turn().len(), 1, "keep_inbox preserves pending work");
    assert!(!inbox2.next_turn()[0].text.is_empty());
    let _ = InboxTarget::NextTurn;
    let _ = InboxMessage::new("x", "s");
}

struct DeclaredTool {
    name: String,
    class: ConcurrencyClass,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    result: String,
}

impl Tool for DeclaredTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: "declared concurrency test tool".into(),
            parameters: json!({}),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(40));
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(self.result.clone())
    }
    fn concurrency_class(&self, _args: &ToolArgs) -> ConcurrencyClass {
        self.class
    }
}

#[test]
fn tool_registry_declares_concurrency_classes_fail_closed() {
    let reg = ToolRegistry::new();
    reg.register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "r".into(),
            parameters: json!({}),
        },
        |_| Ok(String::new()),
    ));
    reg.register(FnTool::new(
        ToolSpec {
            name: "write_file".into(),
            description: "w".into(),
            parameters: json!({}),
        },
        |_| Ok(String::new()),
    ));
    reg.register(FnTool::new(
        ToolSpec {
            name: "browser".into(),
            description: "b".into(),
            parameters: json!({}),
        },
        |_| Ok(String::new()),
    ));
    reg.register(DeclaredTool {
        name: "custom_safe".into(),
        class: ConcurrencyClass::Parallel,
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::new(AtomicUsize::new(0)),
        result: "ok".into(),
    });
    assert_eq!(reg.concurrency_class("read_file", &json!({})), ConcurrencyClass::Parallel);
    assert_eq!(reg.concurrency_class("write_file", &json!({})), ConcurrencyClass::Exclusive);
    assert_eq!(reg.concurrency_class("custom_safe", &json!({})), ConcurrencyClass::Parallel);
    assert_eq!(reg.concurrency_class("unknown_tool", &json!({})), ConcurrencyClass::Exclusive);
    // browser is argument-dependent: read-only actions are parallel, click/type are not.
    assert_eq!(
        reg.concurrency_class("browser", &json!({"action": "snapshot"})),
        ConcurrencyClass::Parallel
    );
    assert_eq!(
        reg.concurrency_class("browser", &json!({"action": "click"})),
        ConcurrencyClass::Exclusive
    );
}

#[test]
fn agent_tool_batch_uses_rolling_pool_cap_and_exclusive_barriers() {
    // ── 1) exclusive call forms a barrier between parallel reads ──
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        let events = events.clone();
        tools.write().register(FnTool::new(
            ToolSpec {
                name: "read_file".into(),
                description: "read".into(),
                parameters: json!({}),
            },
            move |args| {
                let id = args["id"].as_str().unwrap_or("?").to_string();
                events.lock().unwrap().push(format!("start:{id}"));
                let ms = args["sleep_ms"].as_u64().unwrap_or(20);
                std::thread::sleep(Duration::from_millis(ms));
                events.lock().unwrap().push(format!("end:{id}"));
                Ok(format!("result-{id}"))
            },
        ));
    }
    {
        let events = events.clone();
        tools.write().register(FnTool::new(
            ToolSpec {
                name: "write_file".into(),
                description: "write".into(),
                parameters: json!({}),
            },
            move |args| {
                let id = args["id"].as_str().unwrap_or("?").to_string();
                events.lock().unwrap().push(format!("start:{id}"));
                let ms = args["sleep_ms"].as_u64().unwrap_or(20);
                std::thread::sleep(Duration::from_millis(ms));
                events.lock().unwrap().push(format!("end:{id}"));
                Ok(format!("result-{id}"))
            },
        ));
    }
    let provider = ScriptedProvider::with_script(vec![
        ScriptStep::ToolCalls(vec![
            ("c1", "read_file", json!({"id": "r1", "sleep_ms": 90})),
            ("c2", "write_file", json!({"id": "w1", "sleep_ms": 25})),
            ("c3", "read_file", json!({"id": "r2", "sleep_ms": 25})),
        ]),
        ScriptStep::Text("done\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let agent = Agent::new(providers, tools.clone(), mem_agent_config("scripted", &log, &cps));
    let outcome = agent.run("mixed batch").expect("run succeeds");
    assert_eq!(outcome.tool_calls, 3);
    let evs = events.lock().unwrap().clone();
    let pos = |s: &str| evs.iter().position(|e| e == s).unwrap_or(usize::MAX);
    assert!(pos("start:r1") < pos("end:r1"));
    assert!(pos("end:r1") < pos("start:w1"), "exclusive call waits for the parallel pool to drain: {evs:?}");
    assert!(pos("end:w1") < pos("start:r2"), "calls after the barrier wait for the exclusive call: {evs:?}");
    // Results stay in model order.
    let reqs = provider.requests();
    let tool_msgs: Vec<String> = reqs[1]
        .messages
        .iter()
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(tool_msgs, vec!["result-r1", "result-w1", "result-r2"]);

    // ── 2) rolling pool cap: max_parallel_tool_calls = 2 with 6 reads ──
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let tools2 = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        let active = active.clone();
        let peak = peak.clone();
        tools2.write().register(FnTool::new(
            ToolSpec {
                name: "read_file".into(),
                description: "read".into(),
                parameters: json!({}),
            },
            move |args| {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(30));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(format!("r{}", args["i"].as_u64().unwrap_or(0)))
            },
        ));
    }
    let calls: Vec<(&'static str, &'static str, Value)> = vec![
        ("c0", "read_file", json!({"i": 0})),
        ("c1", "read_file", json!({"i": 1})),
        ("c2", "read_file", json!({"i": 2})),
        ("c3", "read_file", json!({"i": 3})),
        ("c4", "read_file", json!({"i": 4})),
        ("c5", "read_file", json!({"i": 5})),
    ];
    let provider2 = ScriptedProvider::with_script(vec![
        ScriptStep::ToolCalls(calls),
        ScriptStep::Text("done\n[DONE]"),
    ]);
    let providers2 = Arc::new(ProviderRegistry::new());
    providers2.register(ProviderHandle(provider2.clone()));
    let log2 = Arc::new(MemoryLoopLog::new());
    let cps2 = Arc::new(MemoryCheckpointStore::new());
    let mut cfg2 = mem_agent_config("scripted", &log2, &cps2);
    cfg2.max_parallel_tool_calls = 2;
    let agent2 = Agent::new(providers2, tools2, cfg2);
    let outcome = agent2.run("six reads").expect("run succeeds");
    assert_eq!(outcome.tool_calls, 6);
    let p = peak.load(Ordering::SeqCst);
    assert!(p <= 2, "observed peak {p} exceeded the configured cap of 2");
    assert_eq!(p, 2, "the pool should actually use both slots");
    let tool_msgs: Vec<String> = provider2.requests()[1]
        .messages
        .iter()
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .collect();
    assert_eq!(tool_msgs, (0..6).map(|i| format!("r{i}")).collect::<Vec<_>>());
    // Default cap matches reference (10).
    assert_eq!(DEFAULT_MAX_PARALLEL_TOOL_CALLS, 10);
    assert_eq!(AgentConfig::default().max_parallel_tool_calls, 10);
}

#[test]
fn custom_concurrency_declaration_controls_overlap_in_the_agent() {
    let active_par = Arc::new(AtomicUsize::new(0));
    let peak_par = Arc::new(AtomicUsize::new(0));
    let active_exc = Arc::new(AtomicUsize::new(0));
    let peak_exc = Arc::new(AtomicUsize::new(0));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(DeclaredTool {
        name: "custom_safe".into(),
        class: ConcurrencyClass::Parallel,
        active: active_par.clone(),
        peak: peak_par.clone(),
        result: "safe".into(),
    });
    tools.write().register(DeclaredTool {
        name: "custom_serial".into(),
        class: ConcurrencyClass::Exclusive,
        active: active_exc.clone(),
        peak: peak_exc.clone(),
        result: "serial".into(),
    });
    // Two declared-parallel calls overlap.
    let provider = ScriptedProvider::with_script(vec![
        ScriptStep::ToolCalls(vec![
            ("p1", "custom_safe", json!({})),
            ("p2", "custom_safe", json!({})),
        ]),
        ScriptStep::Text("done\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());
    let agent = Agent::new(providers, tools.clone(), mem_agent_config("scripted", &log, &cps));
    agent.run("parallel declared").expect("run succeeds");
    assert_eq!(peak_par.load(Ordering::SeqCst), 2, "declared-parallel tools must overlap");

    // Two declared-exclusive calls never overlap (barrier).
    let provider2 = ScriptedProvider::with_script(vec![
        ScriptStep::ToolCalls(vec![
            ("e1", "custom_serial", json!({})),
            ("e2", "custom_serial", json!({})),
        ]),
        ScriptStep::Text("done\n[DONE]"),
    ]);
    let providers2 = Arc::new(ProviderRegistry::new());
    providers2.register(ProviderHandle(provider2));
    let log2 = Arc::new(MemoryLoopLog::new());
    let cps2 = Arc::new(MemoryCheckpointStore::new());
    let agent2 = Agent::new(providers2, tools, mem_agent_config("scripted", &log2, &cps2));
    agent2.run("exclusive declared").expect("run succeeds");
    assert_eq!(peak_exc.load(Ordering::SeqCst), 1, "declared-exclusive tools must not overlap");
}

#[test]
fn durable_jsonl_log_and_checkpoint_resume_turns_across_agent_instances() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("loop.jsonl");
    let cp_path = dir.path().join("checkpoint.json");

    let provider = ScriptedProvider::new(vec![Ok("one\n[DONE]"), Ok("two\n[DONE]")]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));

    for _ in 0..2 {
        let log = Arc::new(JsonlLoopLog::new(&log_path)) as Arc<dyn LoopLogSink>;
        let cps = Arc::new(close_core::loop_log::FileCheckpointStore::new(&cp_path))
            as Arc<dyn CheckpointStore>;
        let cfg = AgentConfig {
            provider_id: "scripted".into(),
            max_steps: 4,
            session_id: "durable-session".into(),
            task_id: "durable-task".into(),
            journal_enabled: false,
            loop_log_sink: Some(SharedLoopLog(log)),
            loop_checkpoint_store: Some(SharedCheckpointStore(cps)),
            ..Default::default()
        };
        let agent = Agent::new(providers.clone(), tools.clone(), cfg);
        agent.run("hello").expect("run succeeds");
    }

    // The JSONL file is readable back as durable records with turns 1 and 2.
    let reader = JsonlLoopLog::new(&log_path);
    let records = reader.read_all();
    let turns: Vec<u64> = records
        .iter()
        .filter_map(|r| match r {
            LoopRecord::TurnStart { turn } => Some(*turn),
            _ => None,
        })
        .collect();
    assert_eq!(turns, vec![1, 2], "turn counter resumed from the checkpoint");
    assert_eq!(
        records.iter().filter(|r| matches!(r, LoopRecord::TurnEnd { .. })).count(),
        2
    );
    let store = close_core::loop_log::FileCheckpointStore::new(&cp_path);
    let cp = store.load().expect("checkpoint file exists");
    assert_eq!(cp.session_id, "durable-session");
    assert_eq!(cp.turn, 2);
    assert_eq!(cp.phase, "idle");
    assert!(cp.updated_at_ms > 0);
    // No leftover temp file from the atomic write.
    assert!(!dir.path().join("checkpoint.json.tmp").exists());
}

// v4.0.0 (P2-6): the durable inbox is no longer dead code — a queued followup
// is persisted with its text before any run and is delivered by a fresh Agent
// after a simulated crash/restart.
#[test]
fn queued_followup_survives_restart_and_is_delivered() {
    let provider = ScriptedProvider::new(vec![
        Ok("first answer\n[DONE]"),
        Ok("followup answer\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ProviderHandle(provider.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let log = Arc::new(MemoryLoopLog::new());
    let cps = Arc::new(MemoryCheckpointStore::new());

    // First process: queue a followup, then "crash" before it can run.
    let agent1 = Agent::new(
        providers.clone(),
        tools.clone(),
        mem_agent_config("scripted", &log, &cps),
    );
    let queued = agent1.followup("queued followup after crash");
    drop(agent1);

    let cp = cps.load().expect("followup must persist the checkpoint");
    assert!(cp.next_turn.contains(&queued.id), "queued id in checkpoint: {cp:?}");
    assert!(
        cp.inbox_snapshot
            .next_turn
            .iter()
            .any(|m| m.id == queued.id && m.text == "queued followup after crash"),
        "checkpoint must keep the message text, not only its id: {cp:?}"
    );

    // New process: resume from the same stores; the queued followup opens turn 2
    // in the same run.
    let agent2 = Agent::new(
        providers.clone(),
        tools.clone(),
        mem_agent_config("scripted", &log, &cps),
    );
    let outcome = agent2.run("initial prompt").expect("run succeeds");
    assert!(
        outcome.answer.contains("first answer") && outcome.answer.contains("followup answer"),
        "both turns must run with the restored queued prompt: {:?}",
        outcome.answer
    );
    let records = log.snapshot();
    let starts: Vec<u64> = records
        .iter()
        .filter_map(|r| match r {
            LoopRecord::TurnStart { turn } => Some(*turn),
            _ => None,
        })
        .collect();
    assert_eq!(starts, vec![1, 2], "queued followup must open turn 2: {records:?}");
    let cp2 = cps.load().expect("final checkpoint");
    assert!(cp2.next_turn.is_empty(), "delivered followup must leave the queue: {cp2:?}");
    assert!(cp2.inbox_snapshot.next_turn.is_empty());
}

#[test]
fn interrupted_claim_returns_to_next_turn_on_resume() {
    use close_core::inbox::{AgentInbox, InboxTarget};
    use close_core::loop_log::LoopCheckpoint;
    use close_core::loop_state::TurnMachine;

    let cps = Arc::new(MemoryCheckpointStore::new());
    let inbox1 = Arc::new(AgentInbox::new(Arc::new(MemoryLoopLog::new())));
    let msg = inbox1.steer("steer me through the crash");
    let claimed = inbox1.claim(InboxTarget::NextStep, 1);
    assert_eq!(claimed.len(), 1);
    assert_eq!(inbox1.pending_claims().len(), 1);
    let cp = LoopCheckpoint {
        session_id: "crash-session".into(),
        ..Default::default()
    };
    inbox1.persist_into(cps.as_ref(), "crash-session", cp);
    let stored = cps.load().unwrap();
    assert_eq!(stored.pending_claims, vec![msg.id.clone()]);
    assert_eq!(stored.inbox_snapshot.pending_claims[0].text, "steer me through the crash");

    let inbox2 = Arc::new(AgentInbox::new(Arc::new(MemoryLoopLog::new())));
    let _machine = TurnMachine::resume_with_inbox(
        "crash-session",
        Arc::new(MemoryLoopLog::new()),
        cps.clone(),
        inbox2.clone(),
    );
    let next = inbox2.next_turn();
    assert!(
        next.iter().any(|m| m.id == msg.id && m.text == "steer me through the crash"),
        "interrupted claim must return to next-turn: {next:?}"
    );
    assert!(inbox2.pending_claims().is_empty());
}

#[test]
fn default_agent_config_matches_reference_retry_defaults_family() {
    // The config-level default (used by config.toml / RetryPolicy::default) is
    // reference's normal mode: five retries, 500..10000 ms, 10% jitter, six codes.
    let p = RetryPolicy::default();
    assert_eq!(p.max_retries, 5);
    assert_eq!(p.initial_delay_ms, 500);
    assert_eq!(p.max_delay_ms, 10_000);
    assert!((p.jitter_ratio - 0.1).abs() < 1e-9);
    for code in [
        FailureCode::EmptyResponse,
        FailureCode::InvalidToolArguments,
        FailureCode::RateLimit,
        FailureCode::Server,
        FailureCode::Timeout,
        FailureCode::Transport,
    ] {
        assert!(p.accepts(code), "{code:?} must be retryable");
    }
    assert!(!p.accepts(FailureCode::Auth));
    // The AgentConfig default keeps the loop's historical 3 attempts budget.
    let ac = AgentConfig::default();
    assert_eq!(ac.retry_policy.mode, close_core::llm_retry::RetryMode::Normal);
    assert_eq!(ac.retry_policy.max_retries, 2);
}
