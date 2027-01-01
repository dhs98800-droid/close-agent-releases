//! v3.0.6 (model route): capabilities are MEASURED, the strategy follows them,
//! a bad switch rolls back, and an over-window turn retries exactly once.
//!
//! Nothing here opens a socket. The probe takes an injected transport, the
//! switch takes an injected verifier, and the loop takes an injected provider -
//! so every assertion below is about OUR behaviour, not about the weather at
//! some vendor.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::capability::{
    self, Answer, Capabilities, EndpointVerifier, ProbeTransport, Verdict, WindowSource,
};
use close_core::config::{Config, ReasoningEffort, ReasoningMode};
use close_core::context_budget::Thresholds;
use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ProviderRegistry,
};
use close_core::tool::ToolRegistry;

// ===========================================================================
// A scripted endpoint. Every "request" is a line of a script.
// ===========================================================================

struct Scripted {
    get_answer: Mutex<Option<Result<Answer, String>>>,
    post_answers: Mutex<VecDeque<Result<Answer, String>>>,
    gets: AtomicUsize,
    posts: AtomicUsize,
}

impl Scripted {
    fn new(get: Result<Answer, String>, posts: Vec<Result<Answer, String>>) -> Self {
        Self {
            get_answer: Mutex::new(Some(get)),
            post_answers: Mutex::new(posts.into()),
            gets: AtomicUsize::new(0),
            posts: AtomicUsize::new(0),
        }
    }
}

impl ProbeTransport for Scripted {
    fn get(&self, _path: &str) -> Result<Answer, String> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.get_answer
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| Err("no more GET answers in the script".to_string()))
    }

    fn post_json(&self, _path: &str, _body: &serde_json::Value) -> Result<Answer, String> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        self.post_answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("no more POST answers in the script".to_string()))
    }
}

fn plain(status: u16, body: &str) -> Result<Answer, String> {
    Ok(Answer { status, body: body.to_string(), sse: false })
}

fn sse(status: u16, body: &str) -> Result<Answer, String> {
    Ok(Answer { status, body: body.to_string(), sse: true })
}

const MODELS: &str = r#"{"data":[{"id":"mock-large","context_length":128000}]}"#;
const TOOLS_OK: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;
const TWO_CALLS: &str = r#"{"choices":[{"message":{"content":"","tool_calls":[
  {"id":"a","type":"function","function":{"name":"probe_ping","arguments":"{}"}},
  {"id":"b","type":"function","function":{"name":"probe_pong","arguments":"{}"}}]}}]}"#;
const ONE_CALL: &str = r#"{"choices":[{"message":{"content":"","tool_calls":[
  {"id":"a","type":"function","function":{"name":"probe_ping","arguments":"{}"}}]}}]}"#;
const PROSE: &str = r#"{"choices":[{"message":{"content":"I would call both, but I cannot."}}]}"#;
const STREAM_OK: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n";

// ===========================================================================
// 1. The probe measures, and costs what we said it costs
// ===========================================================================

#[test]
fn a_capable_endpoint_is_measured_on_tools_parallel_streaming_and_window() {
    let t = Scripted::new(
        plain(200, MODELS),
        vec![plain(200, TOOLS_OK), plain(200, TWO_CALLS), sse(200, STREAM_OK)],
    );
    let caps = capability::probe_with(&t, "mock-large");

    assert_eq!(caps.tools, Verdict::Yes, "{}", caps.note);
    assert_eq!(caps.parallel_tools, Verdict::Yes, "{}", caps.note);
    assert_eq!(caps.streaming, Verdict::Yes, "{}", caps.note);
    assert_eq!(caps.window, Some(128_000), "the window comes from the endpoint");
    assert_eq!(caps.window_source, WindowSource::Endpoint);
    assert!(caps.probed);
    // The stated budget: one free GET and three tiny POSTs, never more.
    assert_eq!(t.gets.load(Ordering::SeqCst), 1);
    assert_eq!(t.posts.load(Ordering::SeqCst), 3);
}

#[test]
fn a_refused_key_degrades_to_unprobed_and_spends_no_tokens() {
    let t = Scripted::new(plain(401, r#"{"error":{"message":"bad key"}}"#), vec![]);
    let caps = capability::probe_with(&t, "mock-large");

    assert!(!caps.probed, "an auth refusal measures nothing");
    assert_eq!(caps.tools, Verdict::Unknown);
    assert_eq!(caps.parallel_tools, Verdict::Unknown);
    assert_eq!(t.posts.load(Ordering::SeqCst), 0, "a refused key must not cost a token");
    assert!(caps.summary().contains("unprobed"), "{}", caps.summary());
    assert!(caps.summary().contains("refused the key"), "{}", caps.summary());
}

#[test]
fn an_endpoint_without_tools_is_recorded_as_no_and_parallel_stays_unknown() {
    let t = Scripted::new(
        plain(404, "not found"),
        vec![
            // v3.0.6 (P1): a 400/422 that mentions tools is asked a SECOND time
            // with the smallest tool body; only a second refusal is "No tools".
            plain(400, r#"{"error":{"message":"model does not support tools"}}"#),
            plain(400, r#"{"error":{"message":"model does not support tools"}}"#),
            sse(200, STREAM_OK),
        ],
    );
    let caps = capability::probe_with(&t, "mock-large");

    assert_eq!(caps.tools, Verdict::No);
    // Two tools were never offered, so the parallel question was never asked.
    assert_eq!(caps.parallel_tools, Verdict::Unknown);
    assert_eq!(caps.streaming, Verdict::Yes);
    assert!(caps.probed, "the tools question WAS answered");
    // tools probe + its confirmation retry + stream: the parallel probe is
    // skipped when tools are off.
    assert_eq!(t.posts.load(Ordering::SeqCst), 3);
}

#[test]
fn one_call_where_two_were_asked_for_is_evidence_of_absence() {
    let t = Scripted::new(
        plain(200, MODELS),
        vec![plain(200, TOOLS_OK), plain(200, ONE_CALL), sse(200, STREAM_OK)],
    );
    let caps = capability::probe_with(&t, "mock-large");
    assert_eq!(caps.parallel_tools, Verdict::No, "{}", caps.note);
}

#[test]
fn prose_instead_of_a_call_is_not_evidence_of_anything() {
    let t = Scripted::new(
        plain(200, MODELS),
        vec![plain(200, TOOLS_OK), plain(200, PROSE), sse(200, STREAM_OK)],
    );
    let caps = capability::probe_with(&t, "mock-large");
    assert_eq!(
        caps.parallel_tools,
        Verdict::Unknown,
        "a refusal to call proves nothing about the protocol"
    );
}

// ===========================================================================
// 2. The cache is what makes the probe affordable
// ===========================================================================

static ENV: Mutex<()> = Mutex::new(());

fn with_temp_home<R>(f: impl FnOnce() -> R) -> R {
    let _guard = ENV.lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let prev = std::env::var("CLOSE_CODE_HOME").ok();
    std::env::set_var("CLOSE_CODE_HOME", tmp.path());
    capability::clear();
    let out = f();
    capability::clear();
    match prev {
        Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
        None => std::env::remove_var("CLOSE_CODE_HOME"),
    }
    out
}

#[test]
fn a_measurement_is_cached_under_the_endpoint_and_the_model() {
    with_temp_home(|| {
        let caps = Capabilities {
            tools: Verdict::Yes,
            parallel_tools: Verdict::Yes,
            streaming: Verdict::Yes,
            reasoning: Verdict::Unknown,
            window: Some(128_000),
            window_source: WindowSource::Endpoint,
            probed: true,
            note: "measured".into(),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };
        capability::remember("https://api.example.com/v1", "m1", &caps);

        let back = capability::cached("https://api.example.com/v1", "m1").expect("cache hit");
        assert_eq!(back.parallel_tools, Verdict::Yes);
        assert_eq!(back.window, Some(128_000));

        // The cache key ignores the path and the key, so a rotated credential
        // or a trailing slash does not cost another probe.
        assert!(capability::cached("https://api.example.com/v1/", "M1").is_some());
        // A DIFFERENT model or host is a different question.
        assert!(capability::cached("https://api.example.com/v1", "m2").is_none());
        assert!(capability::cached("https://other.example.com/v1", "m1").is_none());

        // It reached the disk, not only memory: a restart must not re-probe.
        let disk = std::fs::read_to_string(
            close_core::paths::config_root().join("endpoint_capabilities.json"),
        )
        .expect("the cache file must exist");
        assert!(disk.contains("api.example.com|m1"), "{}", disk);

        capability::forget("https://api.example.com/v1", "m1");
        assert!(capability::cached("https://api.example.com/v1", "m1").is_none());
    });
}

#[test]
fn a_week_old_measurement_and_an_hour_old_failure_both_expire() {
    with_temp_home(|| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let stale = Capabilities {
            tools: Verdict::Yes,
            probed: true,
            at: now - capability::PROBE_TTL_SECS - 5,
            ..Default::default()
        };
        capability::remember("https://stale.example.com", "m", &stale);
        assert!(
            capability::cached("https://stale.example.com", "m").is_none(),
            "a measurement older than the TTL must be re-taken"
        );

        let failed = Capabilities {
            probed: false,
            at: now - capability::FAILED_TTL_SECS - 5,
            note: "busy".into(),
            ..Default::default()
        };
        capability::remember("https://flap.example.com", "m", &failed);
        assert!(
            capability::cached("https://flap.example.com", "m").is_none(),
            "a failure is retried after an hour, not after a week"
        );
    });
}

// ===========================================================================
// 3. Strategy: the measurement, not a constant, picks the policy
// ===========================================================================

#[test]
fn a_small_window_compacts_earlier_and_a_big_one_keeps_the_shipped_ladder() {
    let base = Thresholds::default();
    assert_eq!(
        capability::thresholds_for_window(32_768, base),
        Thresholds { warn: 60, compact: 78, reset: 92 }
    );
    assert_eq!(capability::thresholds_for_window(128_000, base), base);
    assert_eq!(capability::thresholds_for_window(1_000_000, base), base);
}

#[test]
fn the_proven_absence_of_parallel_calls_removes_only_the_concurrency_promise() {
    let prompt = "TOOL FLOW:\n- BATCH independent read-only calls in ONE message (they run concurrently). Sequence only when a call consumes the previous output.\n- READ BEFORE WRITE: read first.";
    let able = Capabilities { parallel_tools: Verdict::Yes, probed: true, ..Default::default() };
    let capable = capability::strategy(Some(&able), 128_000, Thresholds::default());
    assert_eq!(
        capability::shape_prompt(prompt, &capable),
        prompt,
        "a capable endpoint must get the prompt byte for byte"
    );

    let unable = Capabilities { parallel_tools: Verdict::No, probed: true, ..Default::default() };
    let limited = capability::strategy(Some(&unable), 128_000, Thresholds::default());
    let shaped = capability::shape_prompt(prompt, &limited);
    assert!(!shaped.contains("run concurrently"), "{}", shaped);
    assert!(shaped.contains("READ BEFORE WRITE"), "{}", shaped);

    // Unprobed is not "incapable": the prompt must not depend on whether a
    // background probe has finished.
    let unknown = capability::strategy(None, 128_000, Thresholds::default());
    assert_eq!(capability::shape_prompt(prompt, &unknown), prompt);
}

// ===========================================================================
// 4. Switching endpoints: plan, apply, verify, and undo
// ===========================================================================

fn profile(name: &str, base_url: &str, model: &str, key: &str, window: u64) -> close_core::config::ModelProfile {
    close_core::config::ModelProfile {
        name: name.into(),
        vendor: String::new(),
        base_url: base_url.into(),
        api_key: key.into(),
        api_key_ref: None,
        model: model.into(),
        vision: false,
        reasoning: ReasoningMode::Off,
        effort: ReasoningEffort::Low,
        context_window: window,
        thinking_wire: String::new(),
        wire_api: String::new(), ..Default::default() }
}

fn config_with_two_profiles() -> Config {
    let mut cfg = Config::default();
    cfg.profiles = vec![
        profile("alpha", "https://alpha.example.com/v1", "alpha-large", "sk-alpha", 128_000),
        profile("beta", "https://beta.example.com/v1", "beta-large", "sk-beta", 32_000),
    ];
    let mut m = close_core::config::ModelConfig::default();
    m.active_profile = Some("alpha".into());
    m.base_url = "https://alpha.example.com/v1".into();
    m.model_name = "alpha-large".into();
    m.api_key = "sk-alpha".into();
    cfg.model = Some(m);
    cfg
}

struct Fixed(close_core::capability::Verify);

impl EndpointVerifier for Fixed {
    fn verify(&self, _base_url: &str, _api_key: &str) -> close_core::capability::Verify {
        self.0.clone()
    }
}

#[test]
fn a_switch_to_a_profile_that_does_not_exist_changes_nothing() {
    let cfg = config_with_two_profiles();
    let before = cfg.model.clone().unwrap();
    let err = capability::plan_switch(&cfg, "ghost").expect_err("ghost must be refused");
    assert!(err.to_string().contains("ghost"), "{}", err);
    assert!(err.to_string().contains("config unchanged"), "{}", err);
    let after = cfg.model.clone().unwrap();
    assert_eq!(after.active_profile, before.active_profile);
    assert_eq!(after.base_url, before.base_url);
    assert_eq!(after.api_key, before.api_key);
}

#[test]
fn a_rejected_endpoint_rolls_back_to_the_previous_profile_and_says_why() {
    let mut cfg = config_with_two_profiles();
    let plan = capability::plan_switch(&cfg, "beta").expect("beta exists");
    let denied = Fixed(close_core::capability::Verify::Rejected(
        "HTTP 401 Unauthorized".into(),
    ));
    let err = capability::apply_and_verify(&mut cfg, &plan, &denied)
        .expect_err("a refused endpoint must not become the active one");

    assert!(err.contains("rejected"), "{}", err);
    assert!(err.contains("rolled back to 'alpha'"), "{}", err);
    assert!(err.contains("session context untouched"), "{}", err);
    let m = cfg.model.as_ref().expect("a model section always exists");
    assert_eq!(m.active_profile.as_deref(), Some("alpha"), "the switch must be undone");
    assert_eq!(m.base_url, "https://alpha.example.com/v1");
    assert_eq!(m.api_key, "sk-alpha");
}

#[test]
fn an_unreachable_endpoint_commits_with_a_warning_instead_of_rolling_back() {
    // A connect failure proves nothing about the endpoint: the machine may be
    // offline or on a VPN that is not up yet. Refusing the switch would make a
    // model impossible to CONFIGURE offline; committing silently would be the
    // other defect. The contract is: commit, and say so.
    let mut cfg = config_with_two_profiles();
    let plan = capability::plan_switch(&cfg, "beta").expect("beta exists");
    let down = Fixed(close_core::capability::Verify::Unreachable(
        "connection refused".into(),
    ));
    let outcome = capability::apply_and_verify(&mut cfg, &plan, &down)
        .expect("an unreachable host is not a failed switch");
    match outcome {
        close_core::capability::SwitchOutcome::CommittedUnverified(why) => {
            assert!(why.contains("temporarily unreachable"), "{}", why);
            assert!(why.contains("context is untouched"), "{}", why);
        }
        other => panic!("expected a warning, got {other:?}"),
    }
    assert_eq!(
        cfg.model.as_ref().unwrap().active_profile.as_deref(),
        Some("beta"),
        "the user's choice must be kept"
    );
}

#[test]
fn a_verified_switch_commits_the_whole_model_section() {
    let mut cfg = config_with_two_profiles();
    let plan = capability::plan_switch(&cfg, "beta").expect("beta exists");
    let up = Fixed(close_core::capability::Verify::Reachable);
    let outcome = capability::apply_and_verify(&mut cfg, &plan, &up)
        .expect("a reachable endpoint commits");
    assert_eq!(outcome, close_core::capability::SwitchOutcome::Committed);
    let m = cfg.model.as_ref().unwrap();
    assert_eq!(m.active_profile.as_deref(), Some("beta"));
    assert_eq!(m.base_url, "https://beta.example.com/v1");
    assert_eq!(m.model_name, "beta-large");
    assert_eq!(m.api_key, "sk-beta");
}

#[test]
fn a_rollback_never_clobbers_a_newer_switch() {
    let mut cfg = config_with_two_profiles();
    let first = capability::plan_switch(&cfg, "beta").expect("beta exists");
    let second = capability::plan_switch(&cfg, "alpha").expect("alpha exists");
    capability::apply_switch(&mut cfg, &first);
    // Someone else switched back while we were verifying.
    capability::apply_switch(&mut cfg, &second);
    assert!(
        !capability::rollback_switch(&mut cfg, &first),
        "rolling back over a newer choice would lose it"
    );
    assert_eq!(
        cfg.model.as_ref().unwrap().active_profile.as_deref(),
        Some("alpha")
    );
}

// ===========================================================================
// 5. The loop: an over-window refusal compacts, retries ONCE, then stops
// ===========================================================================

struct OverflowThen {
    calls: AtomicUsize,
    /// One entry per request: (total chars, did it still carry the task?).
    sizes: Arc<Mutex<Vec<(usize, bool)>>>,
    always: bool,
}

impl ModelProvider for OverflowThen {
    fn id(&self) -> &str {
        "overflow-provider"
    }

    fn model(&self) -> &str {
        "overflow-model"
    }

    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let chars: usize = req.messages.iter().map(|m| m.content.chars().count()).sum();
        let carries_task = req.messages.iter().any(|m| m.content.contains("do the thing"));
        self.sizes.lock().unwrap().push((chars, carries_task));
        if self.always || n == 1 {
            anyhow::bail!(
                "provider error (HTTP 400, https://mock/v1/chat/completions): \
                 {{\"error\":{{\"code\":\"context_length_exceeded\",\"message\":\"This model's maximum context length is 8192 tokens\"}}}}"
            );
        }
        Ok(ChatResponse {
            content: "done".into(),
            tool_calls: Vec::new(),
            usage: None,
            stop_reason: None,
        })
    }
}

fn drive(always: bool) -> (usize, Vec<(usize, bool)>, anyhow::Result<close_core::agent::AgentOutcome>, Vec<String>) {
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(OverflowThen {
        calls: AtomicUsize::new(0),
        sizes: sizes.clone(),
        always,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let sink = events.clone();
    let agent = close_core::agent::Agent::new(
        providers,
        tools,
        close_core::agent::AgentConfig {
            provider_id: "overflow-provider".into(),
            max_steps: 2,
            system_prompt: "be brief".into(),
            context_window: 8_192,
            cwd: std::env::temp_dir().to_string_lossy().to_string(),
            journal_enabled: false,
            trust_mode: true,
            task_id: format!("v306-overflow-{}", always),
            ..Default::default()
        },
    )
    .with_event_sink(move |json| {
        if json.contains("\"type\":\"context_compacted\"") {
            sink.lock().unwrap().push(json.to_string());
        }
    });
    let outcome = agent.run("do the thing");
    let calls = {
        // The provider is registered once per call to drive, so read the count
        // from the recorded sizes (one entry per request).
        sizes.lock().unwrap().len()
    };
    let sizes = sizes.lock().unwrap().clone();
    let events = events.lock().unwrap().clone();
    (calls, sizes, outcome, events)
}

#[test]
fn an_overflow_refusal_compacts_and_retries_exactly_once() {
    let (calls, seen, outcome, events) = drive(false);
    assert_eq!(calls, 2, "one refusal, one retry: {:?}", seen);
    assert!(outcome.is_ok(), "the retry must be allowed to succeed: {:?}", outcome.err());
    assert_eq!(events.len(), 1, "exactly one compaction round: {:?}", events);
    // The retry is the SAME step: it still carries the task, not a new turn.
    assert!(seen[0].1, "the first request must carry the task: {:?}", seen);
    assert!(
        seen[1].1,
        "the retried request must still carry the task (a compaction, not a reset): {:?}",
        seen
    );
}

#[test]
fn a_repeat_overflow_stops_after_one_retry_instead_of_looping() {
    let (calls, _sizes, outcome, events) = drive(true);
    assert_eq!(calls, 2, "a second refusal must end the turn, not arm a third try");
    let err = outcome.expect_err("the turn must fail").to_string();
    assert!(err.contains("context_length_exceeded"), "the cause must survive: {}", err);
    assert!(err.contains("Next step"), "the error must name the next step: {}", err);
    assert!(err.contains("context"), "{}", err);
    assert_eq!(events.len(), 1, "one round, then stop: {:?}", events);
}

// ===========================================================================
// 6. The three classes, through the public door
// ===========================================================================

#[test]
fn each_error_class_names_the_action_that_can_help() {
    use close_core::provider_error::{classify, Class, Next};
    let cases = [
        ("provider error (HTTP 503, https://x)", Class::Retryable, Next::Retry),
        ("HTTP 401 Unauthorized: invalid api key", Class::NonRetryable, Next::SwitchProfile),
        ("context_length_exceeded", Class::ContextOverflow, Next::CompactAndRetryOnce),
    ];
    for (msg, class, next) in cases {
        let t = classify(msg);
        assert_eq!(t.class, class, "{}", msg);
        assert_eq!(t.next, next, "{}", msg);
        assert!(t.advice.contains("Next step"), "{}", msg);
    }
}
