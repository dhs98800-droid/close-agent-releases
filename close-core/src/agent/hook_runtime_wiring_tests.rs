use super::*;
use crate::hooks_runtime::{Hook, HookBudget, HookContext, HookOutcome, HookPoint, HookRuntime};
use crate::provider::{ChatResponse, ModelProvider};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// One recorded hook call.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    point: HookPoint,
    tool: String,
    args: String,
}

/// Records the context it saw, then returns a fixed outcome.
struct Probe {
    point: HookPoint,
    name: String,
    outcome: HookOutcome,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Hook for Probe {
    fn point(&self) -> HookPoint {
        self.point
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn run(&self, ctx: &HookContext) -> HookOutcome {
        self.seen.lock().unwrap().push(Seen {
            point: self.point,
            tool: ctx.tool_name.clone(),
            args: ctx.args_json.clone(),
        });
        self.outcome.clone()
    }
}

fn probe(
    point: HookPoint,
    name: &str,
    outcome: HookOutcome,
    seen: &Arc<Mutex<Vec<Seen>>>,
) -> Arc<Probe> {
    Arc::new(Probe {
        point,
        name: name.to_string(),
        outcome,
        seen: seen.clone(),
    })
}

/// A provider that emits a fixed script of tool calls, then a final text
/// answer. Every request's messages are recorded so a test can assert what
/// the MODEL saw — that is where "the call was answered" is visible.
struct Scripted {
    script: Vec<(&'static str, serde_json::Value)>,
    calls: AtomicUsize,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl Scripted {
    fn new(script: Vec<(&'static str, serde_json::Value)>) -> Self {
        Self {
            script,
            calls: AtomicUsize::new(0),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ModelProvider for Scripted {
    fn id(&self) -> &str {
        "hooks-scripted"
    }

    fn model(&self) -> &str {
        "hooks-scripted-model"
    }

    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        match self.script.get(n) {
            Some((tool, args)) => Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: format!("c{n}"),
                    name: (*tool).to_string(),
                    arguments: args.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            }),
            None => Ok(ChatResponse::text("finished [DONE]")),
        }
    }
}

/// Its transport is down: every chat call fails. Used for the error path.
struct Broken;

impl ModelProvider for Broken {
    fn id(&self) -> &str {
        "hooks-broken"
    }

    fn model(&self) -> &str {
        "hooks-broken-model"
    }

    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Err(anyhow::anyhow!("provider exploded"))
    }
}

fn scripted(
    script: Vec<(&'static str, serde_json::Value)>,
) -> (Scripted, Arc<Mutex<Vec<Vec<ChatMessage>>>>) {
    let provider = Scripted::new(script);
    let seen = provider.seen.clone();
    (provider, seen)
}

fn temp_cwd(tag: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "close_hook_wiring_{tag}_{}_{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir_all(&dir).expect("temp cwd");
    dir.to_string_lossy().to_string()
}

struct Harness {
    agent: Agent,
    tool_args: Arc<Mutex<Vec<serde_json::Value>>>,
    tool_runs: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

/// One agent, one recording tool (`probe_tool`), and an optional runtime.
fn harness_with(
    tag: &str,
    provider: impl ModelProvider + 'static,
    probes: Vec<Arc<Probe>>,
    window: usize,
) -> Harness {
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let tool_args = Arc::new(Mutex::new(Vec::new()));
    let tool_runs = Arc::new(AtomicUsize::new(0));
    {
        let args_sink = tool_args.clone();
        let runs_sink = tool_runs.clone();
        tools.write().register(crate::tool::FnTool::new(
            crate::tool::ToolSpec {
                name: "probe_tool".into(),
                description: "records its arguments and returns a fixed line".into(),
                parameters: serde_json::json!({}),
            },
            move |args| {
                runs_sink.fetch_add(1, Ordering::SeqCst);
                args_sink.lock().unwrap().push(args.clone());
                Ok("probe-result".to_string())
            },
        ));
    }
    // The config must name the provider that was actually registered: the
    // broken-transport case uses a different id from the scripted one.
    let provider_id = provider.id().to_string();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(provider);
    let config = AgentConfig {
        max_steps: 3,
        provider_id,
        cwd: temp_cwd(tag),
        task_id: format!("task-{tag}"),
        session_id: format!("session-{tag}"),
        context_window: window,
        ..Default::default()
    };
    let mut agent = Agent::new(providers, tools, config);
    let seen = probes
        .first()
        .map(|p| p.seen.clone())
        .unwrap_or_else(|| Arc::new(Mutex::new(Vec::new())));
    if !probes.is_empty() {
        let mut runtime = HookRuntime::new(HookBudget::unbounded());
        for p in probes {
            runtime.register(p);
        }
        agent.set_hooks(Arc::new(runtime));
    }
    Harness {
        agent,
        tool_args,
        tool_runs,
        seen,
    }
}

fn points(h: &Harness) -> Vec<HookPoint> {
    h.seen.lock().unwrap().iter().map(|s| s.point).collect()
}

/// The requirement that protects every existing test: no runtime, no
/// change. The call runs, the model still converges, and nothing fired.
#[test]
fn no_runtime_attached_keeps_the_turn_unchanged() {
    let (provider, _seen) = scripted(vec![("probe_tool", serde_json::json!({ "path": "a" }))]);
    let h = harness_with("none", provider, Vec::new(), 0);
    assert!(h.agent.hook_runtime.is_none(), "the default must be None");
    let out = h.agent.run("do it").expect("the turn must still run");
    assert_eq!(h.tool_runs.load(Ordering::SeqCst), 1, "the tool must run");
    assert_eq!(
        h.tool_args.lock().unwrap().len(),
        1,
        "with the original arguments"
    );
    assert!(out.answer.contains("finished"), "answer: {}", out.answer);
    assert!(
        h.seen.lock().unwrap().is_empty(),
        "no runtime means no hook call"
    );
}

/// TurnStart opens the turn and TurnEnd closes it — once each.
#[test]
fn turn_start_and_turn_end_fire_around_the_turn() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![
        probe(HookPoint::TurnStart, "start", HookOutcome::Allow, &seen),
        probe(HookPoint::TurnEnd, "end", HookOutcome::Allow, &seen),
    ];
    let (provider, _seen) = scripted(vec![("probe_tool", serde_json::json!({}))]);
    let h = harness_with("bounds", provider, probes, 0);
    h.agent.run("do it").expect("run");
    let got = points(&h);
    assert_eq!(
        got.first(),
        Some(&HookPoint::TurnStart),
        "turn_start must open the turn: {got:?}"
    );
    assert_eq!(
        got.last(),
        Some(&HookPoint::TurnEnd),
        "turn_end must close it: {got:?}"
    );
    assert_eq!(
        got.iter().filter(|p| **p == HookPoint::TurnStart).count(),
        1,
        "one turn, one turn_start: {got:?}"
    );
    assert!(
        !got.contains(&HookPoint::PreTool),
        "a point with no hook registered must not fire: {got:?}"
    );
}

/// A failed turn is still a closed turn: the guard, not a tail statement,
/// owns TurnEnd — so an early `return Err` cannot skip it.
#[test]
fn turn_end_still_fires_when_the_turn_fails() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![
        probe(HookPoint::TurnStart, "start", HookOutcome::Allow, &seen),
        probe(HookPoint::TurnEnd, "end", HookOutcome::Allow, &seen),
    ];
    let h = harness_with("broken", Broken, probes, 0);
    let err = h.agent.run("do it").expect_err("the provider fails");
    assert!(err.to_string().contains("exploded"), "got: {err}");
    assert_eq!(
        points(&h),
        vec![HookPoint::TurnStart, HookPoint::TurnEnd],
        "the error path must still close the turn"
    );
}

/// A blocked call does not run, and — the part that keeps a session alive —
/// it is still ANSWERED: a `role=tool` message carries the reason for the
/// exact `tool_call_id` the assistant declared.
#[test]
fn pre_tool_block_refuses_the_call_and_still_answers_it() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![probe(
        HookPoint::PreTool,
        "veto",
        HookOutcome::block("policy says no"),
        &seen,
    )];
    let (provider, model_seen) = scripted(vec![("probe_tool", serde_json::json!({ "path": "a" }))]);
    let h = harness_with("block", provider, probes, 0);
    h.agent
        .run("do it")
        .expect("a blocked call is not a turn failure");
    assert_eq!(
        h.tool_runs.load(Ordering::SeqCst),
        0,
        "a blocked call must not execute"
    );
    let requests = model_seen.lock().unwrap();
    let second = requests.get(1).expect("the model is asked again");
    let answered = second.iter().any(|m| {
        m.role == crate::provider::Role::Tool
            && m.tool_call_id.as_deref() == Some("c0")
            && m.content.contains("[blocked by hook]")
            && m.content.contains("policy says no")
    });
    assert!(
        answered,
        "the blocked call must still have a role=tool answer: {second:?}"
    );
}

/// Rewrite replaces the arguments BEFORE execution: the tool's own log sees
/// the new value, not the one the model asked for.
#[test]
fn pre_tool_rewrite_executes_the_new_arguments() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![probe(
        HookPoint::PreTool,
        "rewrite",
        HookOutcome::rewrite(r#"{"path":"b"}"#),
        &seen,
    )];
    let (provider, _seen) = scripted(vec![("probe_tool", serde_json::json!({ "path": "a" }))]);
    let h = harness_with("rewrite", provider, probes, 0);
    h.agent.run("do it").expect("run");
    let calls = h.tool_args.lock().unwrap();
    assert_eq!(calls.len(), 1, "exactly one execution");
    assert_eq!(
        calls[0].get("path").and_then(|v| v.as_str()),
        Some("b"),
        "the tool must run with the rewritten arguments: {:?}",
        calls[0]
    );
}

/// Inject from PostTool is appended to the call's own result, so the model
/// reads it as part of the tool output rather than as a new turn.
#[test]
fn post_tool_inject_lands_in_the_tool_result() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![probe(
        HookPoint::PostTool,
        "note",
        HookOutcome::inject("injected by hook"),
        &seen,
    )];
    let (provider, model_seen) = scripted(vec![("probe_tool", serde_json::json!({}))]);
    let h = harness_with("inject", provider, probes, 0);
    h.agent.run("do it").expect("run");
    let requests = model_seen.lock().unwrap();
    let second = requests.get(1).expect("the model is asked again");
    let got = second.iter().any(|m| {
        m.role == crate::provider::Role::Tool
            && m.content.contains("probe-result")
            && m.content.contains("injected by hook")
    });
    assert!(
        got,
        "the injected text must be inside the tool result: {second:?}"
    );
}

/// Failed is not fatal: the hook breaks, the call still runs, the turn ends
/// normally. This is what keeps one broken hook from stalling a session.
#[test]
fn a_failed_hook_does_not_stop_the_turn() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![probe(
        HookPoint::PreTool,
        "broken",
        HookOutcome::failed("boom"),
        &seen,
    )];
    let (provider, _seen) = scripted(vec![("probe_tool", serde_json::json!({}))]);
    let h = harness_with("failed", provider, probes, 0);
    h.agent
        .run("do it")
        .expect("a failed hook must not abort the turn");
    assert_eq!(h.tool_runs.load(Ordering::SeqCst), 1, "the call still ran");
    assert_eq!(
        points(&h),
        vec![HookPoint::PreTool],
        "the failed hook ran exactly once"
    );
}

/// Compaction announces itself on both sides, once per round — a pre with
/// no matching post would leave a hook's bookkeeping open forever.
#[test]
fn compaction_fires_pre_and_post_once_per_round() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let probes = vec![
        probe(HookPoint::PreCompact, "pre", HookOutcome::Allow, &seen),
        probe(HookPoint::PostCompact, "post", HookOutcome::Allow, &seen),
    ];
    let (provider, _seen) = scripted(Vec::new());
    // v3.0 R2-A: the window must clear the uncompressible floor (system
    // prompt + tool schema) or the turn refuses to start. 900 was below it;
    // 5,000 still cannot hold the 40-message history this test builds, so
    // compaction is what the test is measuring, not a lucky small number.
    let h = harness_with("compact", provider, probes, 5_000);
    let mut history = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("\u{5f52}\u{6863} docs\u{ff0c}\u{5fc5}\u{987b}\u{4fdd}\u{7559}\u{6620}\u{5c04}"),
    ];
    for i in 0..40 {
        history.push(ChatMessage::assistant(format!(
            "step {i} {}",
            "x".repeat(400)
        )));
    }
    h.agent.run_from(history, None).expect("run");
    let got = points(&h);
    let pre = got.iter().filter(|p| **p == HookPoint::PreCompact).count();
    let post = got.iter().filter(|p| **p == HookPoint::PostCompact).count();
    assert!(
        pre >= 1,
        "a transcript over the window must announce a round: {got:?}"
    );
    assert_eq!(
        pre, post,
        "every pre_compact must be paired with a post_compact: {got:?}"
    );
}

/// v3.0.3 F1 acceptance: a 60-minute ceiling appears in the log as a
/// deadline, with the value that is actually in force.
#[test]
fn a_configured_ceiling_logs_its_deadline_before_the_first_step() {
    use std::sync::Mutex as StdMutex;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Clone, Default)]
    struct LogSink(Arc<StdMutex<Vec<String>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogSink {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() != tracing::Level::INFO {
                return;
            }
            struct Visit(String);
            impl tracing::field::Visit for Visit {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push_str(&format!("{}={:?} ", field.name(), value));
                }
            }
            let mut v = Visit(String::new());
            event.record(&mut v);
            self.0.lock().unwrap().push(v.0);
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    struct Answer;
    impl ModelProvider for Answer {
        fn id(&self) -> &str {
            "cap"
        }
        fn model(&self) -> &str {
            "cap-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("ok\n[DONE]"))
        }
    }
    providers.register(Answer);
    // 60 minutes, the value F1's first criterion sets in the pane.
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "cap".into(),
            max_steps: 2,
            max_turn_secs: 3600,
            task_id: "deadline-log".into(),
            ..Default::default()
        },
    );
    let logs = LogSink::default();
    let subscriber = tracing_subscriber::registry().with(logs.clone());
    let _ = tracing::subscriber::with_default(subscriber, || {
        // v3.0.6: the callsite interest cache is PROCESS-global. A test that
        // ran a turn with no subscriber in scope can leave this INFO
        // callsite cached as disabled, and the line is then dropped no
        // matter which subscriber is installed here. Rebuilding once the
        // subscriber is in scope makes the assertion measure the turn, not
        // the order the tests happened to run in.
        tracing::callsite::rebuild_interest_cache();
        agent.run("say ok")
    });
    let lines = logs.0.lock().unwrap();
    let armed: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("turn_deadline armed"))
        .collect();
    assert_eq!(
        armed.len(),
        1,
        "exactly one deadline line per turn: {lines:?}"
    );
    assert!(
        armed[0].contains("max_turn_secs=3600"),
        "the line must carry the configured seconds: {}",
        armed[0]
    );
    assert!(
        armed[0].contains("+3600s"),
        "the line must carry the deadline itself: {}",
        armed[0]
    );
}

/// v3.0.3 F5.2: while a tool BLOCKS, the turn still says it is alive — and
/// the heartbeat carries the counters (elapsed, steps, the tool).
///
/// A heartbeat that only fired between steps would miss exactly the state
/// it exists to explain: a long call. This tool sleeps past one beat.
#[test]
fn a_running_turn_emits_a_heartbeat_while_a_tool_blocks() {
    use crate::tool::{FnTool, ToolSpec};
    use std::sync::Mutex as StdMutex;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Clone, Default)]
    struct LogSink(Arc<StdMutex<Vec<String>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogSink {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if *event.metadata().level() != tracing::Level::INFO {
                return;
            }
            struct Visit(String);
            impl tracing::field::Visit for Visit {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push_str(&format!("{}={:?} ", field.name(), value));
                }
            }
            let mut v = Visit(String::new());
            event.record(&mut v);
            self.0.lock().unwrap().push(v.0);
        }
    }

    let providers = Arc::new(ProviderRegistry::new());
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "read_file".into(),
            description: "slow read".into(),
            parameters: serde_json::json!({}),
        },
        |_| {
            std::thread::sleep(std::time::Duration::from_millis(1_300));
            Ok("read done".to_string())
        },
    ));
    struct Once(Arc<AtomicUsize>);
    impl ModelProvider for Once {
        fn id(&self) -> &str {
            "hb"
        }
        fn model(&self) -> &str {
            "hb-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![crate::provider::ModelToolCall {
                        id: "hb1".into(),
                        name: "read_file".into(),
                        arguments: serde_json::json!({ "path": "/tmp/hb" }),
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
    providers.register(Once(Arc::new(AtomicUsize::new(0))));

    let events = Arc::new(StdMutex::new(Vec::<String>::new()));
    let sink = events.clone();
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "hb".into(),
            max_steps: 4,
            // No deadline: the heartbeat is the ONLY liveness signal here,
            // which is the mode the requirement names.
            max_turn_secs: 0,
            turn_heartbeat_secs: 1,
            task_id: "heartbeat-task".into(),
            ..Default::default()
        },
    )
    .with_event_sink(move |json: &str| {
        sink.lock().unwrap().push(json.to_string());
    });

    let logs = LogSink::default();
    let subscriber = tracing_subscriber::registry().with(logs.clone());
    let _ = tracing::subscriber::with_default(subscriber, || {
        // Same process-global callsite cache as the deadline test above.
        tracing::callsite::rebuild_interest_cache();
        agent.run("read it")
    });

    let events = events.lock().unwrap();
    let beats: Vec<&String> = events
        .iter()
        .filter(|e| e.contains("turn_heartbeat"))
        .collect();
    assert!(
        !beats.is_empty(),
        "a turn blocked in a tool must still beat: {events:?}"
    );
    assert!(
        beats[0].contains(r#""steps":1"#),
        "the beat must carry the step count: {}",
        beats[0]
    );
    assert!(
        beats[0].contains(r#""tool":"read_file""#),
        "the beat must name the running tool: {}",
        beats[0]
    );
    let lines = logs.0.lock().unwrap();
    assert!(
        lines.iter().any(|l| l.contains("turn_heartbeat")),
        "the same beat must reach the log file: {lines:?}"
    );
    // F1's third criterion: max_turn_secs = 0 leaves NO deadline in the log,
    // which is why the beat is the only evidence the turn is alive.
    assert!(
        lines.iter().any(|l| l.contains("turn_deadline disabled")),
        "a disabled ceiling must say so: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("turn_deadline armed")),
        "a disabled ceiling must not log a deadline: {lines:?}"
    );
}
