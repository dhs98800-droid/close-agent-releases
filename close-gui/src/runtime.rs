//! Runtime worker — receives AgentCommands, drives the close-core Agent, and
//! broadcasts AgentEvents. Single active task at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;


use close_core::agent::{Agent, AgentConfig};
use close_core::config::Config;
use close_core::provider::{ChatMessage, MockProvider, ProviderRegistry, Role};
use close_core::tool::ToolRegistry;
use crate::dto::AgentMode;
use crate::state::{AgentCommand, ServerState};
use crate::events::AgentEvent;

/// v1.0.61: a run with no user-configured step budget is TRULY unlimited.
/// The old 10_000 ceiling silently contradicted the settings UI ("unlimited").
const MAX_STEPS: usize = usize::MAX;

/// P14 task 4: mark model/tool activity (feeds the stuck watchdog).
fn touch_activity(state: &ServerState) {
    *state.last_activity.lock() = std::time::Instant::now();
}

/// P13 task 7: resolve the model profile. Returns (provider_id, profile,
/// vision, reasoning, effort).
///
/// P28 fix: a session WITHOUT a bound profile no longer hard-codes
/// reasoning=false —the DEFAULT profile (active_profile, else the first
/// defined profile) still contributes its reasoning/effort so the chat-header
/// toggle has something real to show and the chain-of-thought actually appears
/// for whatever configuration the user saved.
///
/// v3.0.5 (B-16): the executor model is GLOBAL. The session-bound profile
/// used to win here, so switching conversations changed the model while the
/// advisor (which has always been global) stayed put - and in the worst case
/// the advisor ended up being the worker. The user's words were "set it once, and
/// every conversation is the same": one model for the whole app, and the advisor in the same
/// scope. The session binding is still in the table (a later, explicit
/// "this conversation only" action may use it), but it no longer decides
/// which model runs.
fn resolve_session_profile(
    providers: &Arc<ProviderRegistry>,
    _state: &Arc<ServerState>,
    _session: &str,
    default_pid: &str,
    default_vision: bool,
    default_video: bool,
    default_audio: bool,
) -> (
    String,
    String,
    bool,
    bool,
    bool,
    bool,
    close_core::config::ReasoningEffort,
) {
    let cfg = close_core::config::Config::load_auto();
    // Resolve the effective profile: the globally active profile, else the
    // first defined profile. The provider (base_url/api_key/model) MUST come
    // from this profile — profiles saved via Settings are auto-activated but
    // the legacy [model] section is NOT updated, so falling back to
    // `default_pid` here silently sent requests with an empty/stale base URL
    // and key (the "every API fails" bug).
    // v3.0.5 (B-16): the model is global; the session decides nothing.
    let active = cfg.model.as_ref().and_then(|m| m.active_profile.clone());
    let profile_name = active.filter(|n| cfg.profiles.iter().any(|p| &p.name == n));

    if let Some(profile_name) = profile_name {
        if let Some(profile) = cfg.profiles.iter().find(|p| p.name == profile_name) {
            let pid = format!("profile:{profile_name}");
            let timeout = cfg.tools.timeout_secs.max(60) as u64;
            // v1.0.113: the profile's wire_api decides HOW the request is
            // serialized (OpenAI / Anthropic / Gemini). The old code always
            // built an OpenAI provider, so a native Anthropic or Gemini key
            // could never work.
            let wire_api = close_core::providers::ApiWire::from_profile(profile);
            let model_name = if profile.model.is_empty() {
                close_core::providers::default_model(wire_api).to_string()
            } else {
                profile.model.clone()
            };
            // v1.0.97: context budgeting counts tokens with the vocabulary of
            // the model actually in use.
            close_core::tokenizer::set_active_model(&model_name);
            // Resolve once for both capability reporting and the actual provider;
            // otherwise the UI could advertise one dialect while requests use another.
            let thinking_wire = cfg.thinking_wire_for_profile(profile);
            // v1.0.122: a loopback endpoint is the user's OWN inference server.
            // Its context size and thinking budget live in that server's own
            // launch flags (ollama serve --ctx, vllm --max-model-len, mlx_lm
            // --max-tokens, LM Studio's sliders). We therefore never ask it to
            // think a particular amount: no reasoning flag, no effort tier, no
            // thinking budget on the wire. Cloud endpoints keep theirs.
            let is_loopback = is_loopback_endpoint(&profile.base_url);
            let reasoning = if is_loopback {
                false
            } else {
                resolve_reasoning_with(
                    &profile.reasoning,
                    &profile.model,
                    &profile.base_url,
                    &thinking_wire,
                )
            };
            // Honor the profile's explicit `vision` setting (OR the global
            // `[model].vision_enabled` toggle). We deliberately do NOT gate on a
            // model-name registry here: the user declared the model multimodal,
            // and if the endpoint actually rejects the image the provider strips
            // it and retries once (graceful degrade) instead of failing.
            let vision = profile.vision || default_vision;
            let video = profile.video || default_video;
            let audio = profile.audio || default_audio;
            // Always attempt tool calls; if the endpoint rejects `tools`
            // ("does not support tools") the provider retries without them and
            // remembers the model, so we never regress tool-capable models
            // (Ollama's `capabilities` field is not reliable for this).
            // v1.0.113: build the provider that speaks this profile's wire.
            // `dynamic_tool` stays OpenAI-only by design.
            match close_core::providers::build_provider_with(
                Some(&cfg),
                profile,
                pid.clone(),
                timeout,
                3,
                // v1.0.122: no per-endpoint tuning. Every endpoint is
                // just a base_url + wire + model.
                None,
                true,
                &thinking_wire,
            ) {
                Ok(p) => {
                    providers.register_boxed(p);
                    return (pid, profile_name.clone(), vision, video, audio, reasoning, profile.effort);
                }
                Err(e) => {
                    tracing::warn!(profile = %profile_name, error = %e, "failed to build provider for profile; falling back to [model]");
                }
            }
        }
    }

    // No usable profile: use the default [model] provider. Surface reasoning
    // derived from [model] so the chat-header chip has something real to show.
    let model_name = cfg
        .model
        .as_ref()
        .map(|m| m.model_name.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "custom-model".to_string());
    let base_url = cfg.model.as_ref().map(|m| m.base_url.clone()).unwrap_or_default();
    close_core::tokenizer::set_active_model(&model_name);
    let reasoning = close_core::openai_provider::native_thinking_capable(&model_name, &base_url);
    (
        default_pid.to_string(),
        String::new(),
        default_vision,
        default_video,
        default_audio,
        reasoning,
        close_core::config::ReasoningEffort::High,
    )
}

/// True when the effective endpoint is loopback (see above).
///
/// Resolves through the same path the request will use. v3.0.5 (B-16): the
/// model is global, so this no longer looks at a session binding.
fn profile_base_is_loopback(_state: &Arc<ServerState>, _session: &str) -> bool {
    let mut cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    // v3.0.5 (B-16): the model is global, so there is no binding to consult.
    let name = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .unwrap_or_default();
    if let Some(p) = cfg.profiles.iter().find(|p| p.name == name) {
        return is_loopback_endpoint(&p.base_url);
    }
    if let Some(m) = cfg.model.take() {
        return is_loopback_endpoint(&m.base_url);
    }
    false
}

/// True when `base_url` points at the machine this app runs on.
///
/// Only used to decide whether WE may impose thinking/context parameters: a
/// server the user started has its own, and overriding them from the client is
/// exactly the "local model adaptation" that was removed in v1.0.122.
fn is_loopback_endpoint(base_url: &str) -> bool {
    // One definition, in close-core, shared with the request builder.
    close_core::endpoint::is_user_operated(base_url)
}

/// P18 task 2: map a profile's reasoning mode to a bool.
/// Auto mode only enables reasoning for models with NATIVE thinking APIs
/// (DeepSeek, Qwen). Other models require explicit `reasoning: on`.
/// v1.0.71: Auto mode must ask the SAME capability engine the UI asks, and it
/// must honour the profile's dialect override.
///
/// The old version called `native_thinking_capable`, which only ever looked at
/// the URL. On a relay (generic host, vendor hidden in the model id) Auto
/// therefore decided "no native thinking" and silently left reasoning OFF —
/// the user saw an empty intensity list and a model that never thought, while
/// picking the dialect by hand made it work. Auto now matches manual.
fn resolve_reasoning_with(
    mode: &close_core::config::ReasoningMode,
    model: &str,
    base_url: &str,
    thinking_wire: &str,
) -> bool {
    match mode {
        close_core::config::ReasoningMode::On => true,
        close_core::config::ReasoningMode::Off => false,
        close_core::config::ReasoningMode::Auto => {
            close_core::thinking::is_native_thinking_capable_with(model, base_url, thinking_wire)
        }
    }
}

/// v5.3.1: provider-id -> Config::for_provider view. Runtime ids may carry the
/// `profile:` prefix (resolve_session_profile returns `profile:<name>`), while
/// Config::for_provider takes the bare profile name / `user-model` / provider id.
fn config_for_provider(
    cfg: &close_core::config::Config,
    provider_id: &str,
) -> close_core::config::Config {
    let id = provider_id.strip_prefix("profile:").unwrap_or(provider_id);
    cfg.for_provider(id)
}

/// v5.3.1: context window of the provider that actually serves the turn.
fn context_window_for_provider(
    cfg: &close_core::config::Config,
    provider_id: &str,
) -> u64 {
    config_for_provider(cfg, provider_id).context_window()
}

/// P14 task 2: read the configured context window (tokens), resolved through
/// Config::for_provider for the active profile (v5.3.1: the top-bar/snapshot
/// window must match the model actually in use, not only the legacy [model]).
fn context_window_from_config() -> u64 {
    let cfg = close_core::config::Config::load_auto();
    let pid = cfg
        .active_profile_ref()
        .map(|p| format!("profile:{}", p.name))
        .unwrap_or_else(|| "user-model".to_string());
    context_window_for_provider(&cfg, &pid)
}

/// P21 task 1: extract the plan path from a `[PLAN_COMPLETE: path]` marker.
fn extract_plan_complete(answer: &str) -> Option<String> {
    let s = answer.find("[PLAN_COMPLETE:")?;
    let after = &answer[s + "[PLAN_COMPLETE:".len()..];
    let e = after.find(']')?;
    let path = after[..e].trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// P-31: end-of-stream flush for the streaming text pipeline. The
/// `with_text_delta` closure holds back only a trailing prefix of the `[DONE]`
/// marker (the `done_tail`) so a marker split across two chunks reassembles and
/// is stripped; ordinary text streams through immediately. Any leftover tail,
/// plus residual marker prefixes still parked in `pending`, must be drained when
/// the stream ends or the final bytes of the answer are lost.
/// Take a lock and recover from poisoning instead of panicking.
///
/// v1.0.79 (hardening): the streaming state lives in plain `Mutex<String>`
/// values shared between the provider callback and the flush/finalise paths.
/// Each of those used `.lock().unwrap()`, so a single panic anywhere while the
/// lock was held turned every later access in the same turn into a second
/// panic — and because these mutexes are per-turn, that turn's answer was lost
/// with a JSON error rather than a partial reply. A poisoned `String` is still
/// a readable `String`, so recovering is strictly better than aborting.
fn lock_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn flush_stream_tail(
    st: &ServerState,
    session: &str,
    tid: &str,
    partial_text: &std::sync::Mutex<String>,
    done_tail: &std::sync::Mutex<String>,
    pending: &std::sync::Mutex<String>,
    say_stream: &std::sync::Mutex<close_core::narration::SayStream>,
    say_guard: &std::sync::Mutex<close_core::narration::SayGuard>,
) {
    // v5.0.0: close the [SAY] splitter first: a final unterminated [SAY] line
    // becomes a note, a held partial marker prefix becomes visible text.
    let (say_visible, say_raws) = lock_recover(&say_stream).finish();
    deliver_say_notes(st, session, tid, say_guard, say_raws);
    let tail_owned = lock_recover(&done_tail).clone();
    let buf = lock_recover(&pending).clone();
    if tail_owned.is_empty() && buf.is_empty() && say_visible.is_empty() {
        return;
    }
    let mut comb = String::new();
    comb.push_str(&tail_owned);
    comb.push_str(&buf);
    if !say_visible.is_empty() {
        comb.push_str(&say_visible);
    }
    comb = close_core::agent::strip_done_markers(comb);
    if comb.is_empty() {
        lock_recover(&done_tail).clear();
        lock_recover(&pending).clear();
        return;
    }
    // Only the held-back tail is missing from `partial_text`; the pending
    // residual was already pushed there by `with_text_delta`. Add just the tail
    // so replay (tail_text at line ~1167) includes the final bytes exactly once.
    if !tail_owned.is_empty() {
        lock_recover(&partial_text).push_str(&close_core::agent::strip_done_markers(tail_owned.clone()));
    }
    let mut pending_buf = lock_recover(&pending);
    pending_buf.clear();
    pending_buf.push_str(&comb);
    let mut output = String::new();
    let mut steps = Vec::new();
    extract_step_done(&mut pending_buf, &mut output, &mut steps);
    for step in steps {
        st.broadcast(AgentEvent::PlanStepDone {
            task_id: tid.to_string(),
            step,
        });
    }
    while let Some(reflect) = extract_reflect(&mut pending_buf) {
        st.broadcast(AgentEvent::Reflection {
            task_id: tid.to_string(),
            text: reflect,
        });
    }
    while let Some(decision) = extract_escalate(&mut pending_buf) {
        close_core::process_registry::apply_escalate(decision);
        st.broadcast(AgentEvent::ProcessResolved {
            task_id: tid.to_string(),
            decision: format!("{decision:?}").to_lowercase(),
        });
    }
    output.push_str(&strip_plan_complete(&mut pending_buf));
    output = close_core::agent::strip_done_markers(output);
    // Any residual marker prefixes at end-of-stream are just visible text.
    output.push_str(pending_buf.as_str());
    if !output.is_empty() {
        st.broadcast(AgentEvent::AssistantDelta {
            task_id: tid.to_string(),
            text: output,
        });
    }
    lock_recover(&done_tail).clear();
}

/// v5.0.0: deliver extracted `[SAY]` bodies as narration side notes.
///
/// Each note passes the per-turn `SayGuard` (sanitise, near-duplicate dedup,
/// max 3 per turn); an admitted note is persisted as a replay-only
/// `role="system"` row `[narration] {"text":...,"call_id":null,"at":...}`
/// and broadcast as `AgentEvent::Narration { task_id, call_id: None, text }`.
fn deliver_say_notes(
    st: &ServerState,
    session: &str,
    tid: &str,
    guard: &std::sync::Mutex<close_core::narration::SayGuard>,
    raws: Vec<String>,
) {
    for raw in raws {
        let Some(text) = lock_recover(guard).admit(&raw) else {
            continue;
        };
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let payload = serde_json::json!({
            "text": text,
            "call_id": serde_json::Value::Null,
            "at": at,
        })
        .to_string();
        if !session.is_empty() {
            st.push_history_to(session, "system", format!("[narration] {payload}"), None);
        }
        st.broadcast(AgentEvent::Narration {
            task_id: Some(tid.to_string()),
            call_id: None,
            text,
        });
    }
}

fn pending_unmapped_events(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<String>>> {
    static PENDING: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
    > = std::sync::OnceLock::new();
    PENDING.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// v5.0.0: remember one loop-event type that has no UI mapping (per session).
fn record_unmapped_loop_event(session: &str, json: &str) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return;
    };
    let Some(kind) = value.get("type").and_then(|t| t.as_str()) else {
        return;
    };
    if kind.is_empty() {
        return;
    }
    let key = if session.is_empty() { "_" } else { session };
    let mut map = lock_recover(pending_unmapped_events());
    let entry = map.entry(key.to_string()).or_default();
    if !entry.iter().any(|t| t == kind) {
        entry.push(kind.to_string());
    }
}

/// v5.0.0: invitations to inject before the NEXT model request for unmapped
/// loop-event types (user messages, never role=tool; one per type per session,
/// bounded by `narration::invite_allowed`).
fn take_unmapped_event_hints(session: &str) -> Vec<String> {
    let key = if session.is_empty() { "_" } else { session };
    let kinds = {
        let mut map = lock_recover(pending_unmapped_events());
        map.remove(key).unwrap_or_default()
    };
    let mut hints = Vec::new();
    let mut turn_invites = 0usize;
    for kind in kinds {
        if close_core::narration::invite_allowed(
            session,
            &format!("event:{kind}"),
            &mut turn_invites,
        ) {
            hints.push(close_core::narration::event_invitation(&kind));
        }
    }
    hints
}

/// P22 task 1: strip the plan-complete answer ("design doc generated: [PLAN_COMPLETE:
/// path]") from the stream, holding back any partial marker/prefix.
fn strip_plan_complete(buf: &mut String) -> String {
    const MARKER: &str = "[PLAN_COMPLETE:";
    // Chinese on purpose: this literal must match the exact prefix the model
    // emits before the marker, so it cannot be translated without changing behaviour.
    const PREFIX: &str = "\u{8bbe}\u{8ba1}\u{6587}\u{6863}\u{5df2}\u{751f}\u{6210}\u{ff1a}";
    if let Some(s) = buf.find(MARKER) {
        let after = &buf[s + MARKER.len()..];
        if let Some(e) = after.find(']') {
            let end = s + MARKER.len() + e + 1;
            let strip_start = if s >= PREFIX.len() && buf[..s].ends_with(PREFIX) {
                s - PREFIX.len()
            } else {
                s
            };
            let out = buf[..strip_start].to_string();
            buf.drain(..end);
            return out;
        }
        // Incomplete marker —hold everything from the marker onwards.
        let out = buf[..s].to_string();
        buf.drain(..s);
        return out;
    }
    // No marker yet —hold back any trailing prefix of MARKER / PREFIX, plus the
    // other marker prefixes so we don't drain partial [STEP_DONE:]/[REFLECT]/etc.
    let hold = longest_suffix_prefix(
        buf,
        &[MARKER, PREFIX, "[STEP_DONE:", "[REFLECT]", "[ESCALATE:", close_core::narration::SAY_MARKER],
    );
    let cut = buf.len() - hold;
    let out = buf[..cut].to_string();
    buf.drain(..cut);
    out
}

/// Length of the longest suffix of `s` that is a prefix of any pattern.
fn longest_suffix_prefix(s: &str, patterns: &[&str]) -> usize {
    let mut longest = 0usize;
    for &p in patterns {
        let chars = s.chars().count();
        let p_chars = p.chars().count();
        let start = chars.saturating_sub(p_chars - 1);
        let offsets: Vec<usize> = s
            .char_indices()
            .skip(start)
            .map(|(i, _)| i)
            .collect();
        for &i in &offsets {
            let suffix = &s[i..];
            if p.starts_with(suffix) {
                longest = longest.max(suffix.len());
            }
        }
    }
    longest
}

/// P21 task 1: read a plan's content. If it's a plans/*.md path, read the file;
/// otherwise return the raw string (legacy plan text).
fn read_plan_content(plan: &str) -> String {
    // P22 fix: resolve relative "plans/xxx.md" to the data dir's plans folder.
    let resolved = close_core::journal::resolve_plans_path(plan);
    let plans = close_core::journal::plans_dir();
    // v3.1.2 (audit P2 #14): a RAW string prefix let "/x/plans_evil/a.md"
    // count as inside "/x/plans". escapes_root compares resolved path
    // COMPONENTS (and follows symlinks), so only a real child qualifies.
    if plan_path_is_within(&resolved, &plans) {
        if let Ok(content) = std::fs::read_to_string(&resolved) {
            return content;
        }
    }
    plan.to_string()
}

/// Is `path` a markdown file under `plans`? Component-safe and symlink-aware:
/// `/x/plans_evil/a.md` is NOT under `/x/plans`.
fn plan_path_is_within(path: &std::path::Path, plans: &std::path::Path) -> bool {
    let is_md = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("md"))
        .unwrap_or(false);
    if !is_md {
        return false;
    }
    if close_core::path_policy::escapes_root(path, plans).is_some() {
        return false;
    }
    // escapes_root uses Path::starts_with, which does not fold a surviving
    // ".." when the file does not exist yet. normalize_for_match resolves dot
    // components lexically and keeps a trailing "/" so "plans_evil" can never
    // match the "plans/" segment prefix.
    let p = close_core::path_policy::normalize_for_match(&close_core::path_policy::resolve_real(path));
    let root = close_core::path_policy::normalize_for_match(&close_core::path_policy::resolve_real(plans));
    p.starts_with(&root)
}

/// v3.1.2 (audit P2 #13): does ANY other parallel tool still need the user
/// (a parked approval or a pending ask_user) for this session? When yes, a
/// finished sibling must not clear the task's needs_you status.
fn another_call_needs_user(
    pending_approvals: &std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    pending_asks: &parking_lot::Mutex<std::collections::HashMap<String, crate::state::PendingAsk>>,
    session: &str,
) -> bool {
    if !lock_recover(pending_approvals).is_empty() {
        return true;
    }
    pending_asks.lock().values().any(|a| a.session == session)
}

/// Max chars kept per assistant history content when building the model request.
const HISTORY_ASSISTANT_MAX_CHARS: usize = 1500;

/// v1.3.0: how much of the window is held back for the model's own output.
///
/// 5% of the window, capped by the model's max output. It used to be a flat
/// 20_000, which took 62% of a 32k window and left a 12k history — the reference implementation
/// reserves 5% and clamps the compaction threshold (`openai_models.rs:573-581`).
fn context_reserve(window: u64, max_output: u64) -> u64 {
    (window / 20).min(max_output.max(1))
}

/// Max chars kept per tool-summary line when building the model request.
const HISTORY_TOOL_SUMMARY_MAX_CHARS: usize = 300;

/// v1.1.22: write one task transition to the cross-conversation ledger.
///
/// Best-effort and synchronous (an append of one JSON line). A ledger failure
/// is logged and swallowed: the turn it describes must not fail because a
/// side-channel board could not be written.
fn ledger_write(
    task_id: &str,
    session: &str,
    title: &str,
    status: &str,
    cwd: &str,
    steps: usize,
    tools: usize,
    summary: &str,
    last_tool: &str,
) {
    let cfg = Config::load_auto();
    let model = cfg
        .model
        .as_ref()
        .map(|m| m.model_name.clone())
        .unwrap_or_default();
    let provider = cfg
        .model
        .as_ref()
        .map(|m| m.provider.clone())
        .unwrap_or_default();
    let ledger = close_core::task_ledger::TaskLedger::default_ledger();
    let now = close_core::task_ledger::now_ms();
    let started_at = ledger
        .get(task_id)
        .map(|r| r.started_at)
        .filter(|t| *t > 0)
        .unwrap_or(now);
    let rec = close_core::task_ledger::TaskRecord {
        id: task_id.to_string(),
        session_id: session.to_string(),
        title: title.lines().next().unwrap_or("").chars().take(90).collect(),
        status: status.to_string(),
        cwd: cwd.to_string(),
        model,
        provider,
        started_at,
        updated_at: now,
        steps,
        tool_calls: tools,
        summary: summary.chars().take(800).collect(),
        last_tool: last_tool.to_string(),
    };
    if let Err(e) = TaskLedgerForGui::record(&ledger, &rec) {
        tracing::warn!(error = %e, task = %task_id, "task ledger write failed");
    }
}

/// Tiny adapter so the call site reads as one verb.
struct TaskLedgerForGui;
impl TaskLedgerForGui {
    fn record(
        ledger: &close_core::task_ledger::TaskLedger,
        rec: &close_core::task_ledger::TaskRecord,
    ) -> std::io::Result<()> {
        ledger.record(rec)
    }
}

/// Default mock reply when no real provider is configured. Ends with the
/// `[DONE]` control marker so the mock turn settles under the [DONE]-only
/// termination contract (the marker is stripped from the visible stream).
const MOCK_REPLY: &str = "Close-Code agent is running in mock mode.\nConfigure a model provider (Ollama / API key) in ~/.close-code/config.toml to get real answers.\n[DONE]";

/// Build a provider registry from the auto-loaded config; registers a mock
/// fallback so the loop stays observable even without a real model.
pub fn build_providers() -> (Arc<ProviderRegistry>, String) {
    let reg = ProviderRegistry::new();
    let provider_id = reload_providers_into(&reg);
    (Arc::new(reg), provider_id)
}

/// v3.0: reload the provider registry from a place where dropping a runtime is
/// legal.
///
/// `reqwest::blocking` owns an internal tokio runtime and drops it when the
/// client is rebuilt. Dropping any runtime inside an async context panics, so the
/// rebuild must not run on the worker's own task. `spawn_blocking` is exactly
/// that boundary: it runs on the blocking pool, which has no entering runtime.
async fn reload_providers_off_async(providers: Arc<ProviderRegistry>) -> String {
    match tokio::task::spawn_blocking(move || reload_providers_into(&providers)).await {
        Ok(pid) => pid,
        Err(e) => {
            tracing::error!(error = %e, "provider reload task failed; keeping the previous registry");
            String::new()
        }
    }
}

/// P27: (re)build the default provider registrations from the current config
/// into an EXISTING registry. `register` overwrites same-id entries, so calling
/// this again after a settings/profile save hot-reloads the active provider.
fn reload_providers_into(reg: &ProviderRegistry) -> String {
    let cfg = Config::load_auto();
    // v1.0.117 (M4): the sandbox tier rides the same reload path as the
    // provider settings, so saving Settings takes effect on the next call.
    cfg.tools.apply_sandbox_runtime();

    // Test hook: force the mock provider (no real network calls).
    if std::env::var("CLOSE_CODE_FORCE_MOCK").map(|v| v == "1").unwrap_or(false) {
        let model = std::env::var("CLOSE_CODE_MOCK_MODEL").unwrap_or_else(|_| "mock-model".into());
        // v4.0.0: optional scripted reply for tests that need a model-shaped
        // answer (e.g. the /compact model-summary test) without a network.
        let reply = std::env::var("CLOSE_CODE_MOCK_REPLY").unwrap_or_else(|_| MOCK_REPLY.to_string());
        let mut mock = MockProvider::new("mock", &model, &reply);
        // v3.0 R8-F3: CLOSE_CODE_MOCK_CALLS is a JSON array of
        // {"name": "...", "arguments": {...}}. With it, a turn runs the REAL
        // tool path (write → journal → ledger) without a model on the wire,
        // which is how "a turn that produced two files" is produced and
        // measured instead of asserted from a fixture.
        if let Ok(raw) = std::env::var("CLOSE_CODE_MOCK_CALLS") {
            match serde_json::from_str::<Vec<serde_json::Value>>(&raw) {
                Ok(calls) => {
                    for c in calls {
                        let Some(name) = c.get("name").and_then(|n| n.as_str()) else { continue };
                        let arguments = c.get("arguments").cloned().unwrap_or(serde_json::json!({}));
                        mock = mock.with_call(name, arguments);
                    }
                }
                Err(e) => tracing::warn!(error = %e, "CLOSE_CODE_MOCK_CALLS is not valid JSON"),
            }
        }
        reg.register(mock);
        return "mock".to_string();
    }

    // M7: read provider timeout from config (ToolConfig.timeout_secs)
    let timeout = cfg.tools.timeout_secs.max(60) as u64; // floor 60s for API calls

    // 1. explicit [model] section. v1.0.113: honour its wire_api so the
    // legacy settings form supports Anthropic/Gemini too.
    let mut provider_id = String::new();
    if let Some(m) = &cfg.model {
        let synthetic = close_core::config::ModelProfile {
            name: "user-model".into(),
            vendor: m.provider.clone(),
            base_url: m.base_url.clone(),
            api_key: m.api_key.clone(),
            api_key_ref: m.api_key_ref.clone(),
            model: m.model_name.clone(),
            vision: m.vision_enabled,
            video: m.video_enabled,
            audio: m.audio_enabled,
            reasoning: close_core::config::ReasoningMode::Auto,
            effort: close_core::config::ReasoningEffort::High,
            context_window: m.context_window.unwrap_or(0),
            thinking_wire: String::new(),
            wire_api: m.wire_api.clone(),
            ..Default::default()
        };
        let thinking_wire = cfg.thinking_wire_for_legacy(&m.provider, &m.base_url, &m.model_name);
        if let Ok(p) = close_core::providers::build_provider_with(
            Some(&cfg),
            &synthetic,
            "user-model".to_string(),
            timeout,
            m.max_retries,
            None,
            true,
            &thinking_wire,
        ) {
            provider_id = "user-model".to_string();
            reg.register_boxed(p);
        }
    }

    // 2. providers list (legacy `[[providers]]`). v1.0.113: these entries
    // also carry wire_api now, so a native Anthropic/Gemini key works here too.
    if provider_id.is_empty() {
        for pc in &cfg.providers {
            let synthetic = close_core::config::ModelProfile {
                name: pc.id.clone(),
                vendor: pc.id.clone(),
                base_url: pc.base_url.clone(),
                api_key: pc.api_key.clone().unwrap_or_default(),
                api_key_ref: pc.api_key_ref.clone(),
                model: pc.model.clone(),
                vision: false,
                reasoning: close_core::config::ReasoningMode::Auto,
                effort: close_core::config::ReasoningEffort::High,
                context_window: 0,
                        thinking_wire: String::new(),
                wire_api: pc.wire_api.clone(),
                ..Default::default()
                };
            let thinking_wire = cfg.thinking_wire_for_profile(&synthetic);
            if let Ok(p) = close_core::providers::build_provider_with(
                Some(&cfg),
                &synthetic,
                pc.id.clone(),
                timeout,
                pc.max_retries,
                None,
                true,
                &thinking_wire,
            ) {
                provider_id = pc.id.clone();
                reg.register_boxed(p);
                break;
            }
        }
    }

    // 3. fallback mock so the loop is always testable
    if provider_id.is_empty() {
        let model = std::env::var("CLOSE_CODE_MOCK_MODEL").unwrap_or_else(|_| "mock-model".into());
        reg.register(MockProvider::new("mock", &model, MOCK_REPLY));
        provider_id = "mock".to_string();
    }
    provider_id
}

/// Build the tool registry through the shared surface used by every front end.
///
/// The list of registered tools (`bg_*`, `recall`, Close ops, bridges, MCP,
/// WASM plugins and the built-ins) lives in `tool_surface::register_shared_tools`
/// so the GUI, the CLI and the TUI cannot drift apart again.
fn build_tools(
    state: Arc<ServerState>,
    providers: Arc<ProviderRegistry>,
) -> Arc<parking_lot::RwLock<ToolRegistry>> {
    crate::tool_surface::build_shared_registry(state, providers)
}

/// The GUI's exact tool-registry path, exposed so the CLI/GUI parity guard can
/// compare the desktop surface with `close tools` without booting a server.
#[doc(hidden)]
pub fn build_tool_registry(
    state: Arc<ServerState>,
    providers: Arc<ProviderRegistry>,
) -> Arc<parking_lot::RwLock<ToolRegistry>> {
    build_tools(state, providers)
}

/// Which conversation a tool call reads archive from (v3.0.6, I-10).
///
/// A tool runs on its turn's thread, and that thread knows the conversation for
/// its whole life. The process-wide "active" session does NOT: it changes when
/// the user switches conversations, when the model opens a new context window,
/// and when the runtime auto-runs a queued steer in another conversation. Using
/// it as the recall scope fed ANOTHER conversation's archived text into this
/// turn's context as if it were its own history.
///
/// The turn's session wins whenever there is one; the active session is only a
/// fallback for a caller outside any turn.
pub(crate) fn recall_session(turn: String, active: impl Fn() -> String) -> String {
    if turn.is_empty() {
        active()
    } else {
        turn
    }
}

/// Spawn the runtime worker on a dedicated thread (owns its own tokio runtime
/// for the async command loop; agent tasks run on plain threads).
pub fn spawn_runtime(state: Arc<ServerState>, command_rx: mpsc::UnboundedReceiver<AgentCommand>) {
    std::thread::spawn(move || {
        let providers = build_providers();
        let tools = build_tools(state.clone(), providers.0.clone());
        spawn_runtime_thread(state, command_rx, providers, tools);
    });
}

/// Test hook: spawn the runtime with pre-built providers/tools so tests can
/// inject a provider that triggers confirm.
#[doc(hidden)]
pub fn spawn_runtime_with_providers(
    state: Arc<ServerState>,
    command_rx: mpsc::UnboundedReceiver<AgentCommand>,
    providers: (Arc<ProviderRegistry>, String),
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
) {
    std::thread::spawn(move || {
        spawn_runtime_thread(state, command_rx, providers, tools);
    });
}

/// P11 Task 1: Watchdog for stuck confirm/override states.
/// v1.0.128: the stuck verdict. A running tool (including a parked approval
/// wait) means the model is not the one being waited on, so a long `cargo test`
/// / `sleep 600` must never be reported as "model timeout". Sub-agents are
/// excluded for the same reason (they run synchronously inside spawn_agent).
fn stuck_verdict(running: bool, subagent_running: bool, active_tools: usize, idle_secs: u64) -> bool {
    running && !subagent_running && active_tools == 0 && idle_secs > 300
}

async fn run_watchdog(state: Arc<ServerState>) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
let announced_hanging = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<String>::new()));
        // v3.0.6 (I-09): one flag per TASK, not one for the process — two
        // conversations can be running at once and each needs its own alert.
        let announced_stuck = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<String>::new()));
        // P36: cooldown to prevent stuck alert spam (once per 60s per task)
        let last_stuck_alert = Arc::new(std::sync::Mutex::new(std::collections::HashMap::<String, std::time::Instant>::new()));
        loop {
            interval.tick().await;
        // P12 task 4: surface hanging processes (hanging chip) and reap any that
        // have been ignored for 30 minutes (backboard) with an audit record.
        let hanging = close_core::process_registry::list_hanging();
        let task_id = state.snapshot.lock().current_task_id.clone().unwrap_or_default();
        for hp in &hanging {
            if !lock_recover(&announced_hanging).contains(&hp.call_id) {
                lock_recover(&announced_hanging).insert(hp.call_id.clone());
                state.broadcast(AgentEvent::ProcessHanging {
                    task_id: task_id.clone(),
                    tool: hp.tool.clone(),
                    call_id: hp.call_id.clone(),
                    elapsed_s: hp.started_at.elapsed().as_secs(),
                });
            }
        }
        let reaped = close_core::process_registry::reap_hanging_older_than(std::time::Duration::from_secs(30 * 60));
        if reaped > 0 {
            tracing::warn!(count = reaped, "backboard: reaped hanging processes idle >30min");
            close_core::journal::append_audit(&format!("backboard reaped {reaped} hanging process(es) after 30min idle"));
        }

        // v1.0.123 (review P2): periodic reconciliation of background jobs.
        // A row can still say running after its runner thread died (panic,
        // OOM, thread loss). `Db::init` only covers the restart case, so the
        // 5s tick converges the live case: active status + no handle + older
        // than 2× its deadline (or 1h) → lost + one completion wake.
        let orphans = crate::jobs::reconcile_orphans(&state);
        if orphans > 0 {
            tracing::warn!(count = orphans, "watchdog: converged orphaned background job(s) to lost");
        }

        // P14 task 4: stuck watchdog —model/tool activity silent >300s while a
        // task is "running" —insert an error line + persistent toast. The task
        // is NOT auto-killed (user may retry or Stop).
        // P31: `announced_stuck` is reset whenever no task is running so every
        // new task gets a fresh, independent stuck judgement (previously it was
        // latched true forever —one false-positive disabled the alert for all
        // later tasks).
        // P36: increased threshold from 180s to 300s to accommodate long-running
        // tools (e.g., cargo test, large file ops). Added periodic activity ping
        // during long tool execution.
        // v1.0.8 fix (false "no response from model"): a sub-agent runs SYNCHRONOUSLY inside
        // the parent's spawn_agent tool, so the parent produces NO streamed
        // activity while the sub-agent works. A review sub-agent can easily run
        // >300s of real work — flagging the parent as "stuck" is a false
        // positive. When any sub-agent is running the parent is legitimately
        // busy, so we skip the stuck judgement.
        let subagent_running = close_core::tools::spawn_agent::running_subagents() > 0;
        // v3.0.6 (I-09): judge the conversations that ARE running. The old test
        // (`snapshot.status == "running"`) went false the moment a DIFFERENT
        // conversation finished, so a genuinely silent task stopped being
        // watched at all — the failure mode the watchdog exists to catch.
        let running_now: Vec<String> = state.running_turns.lock().values().cloned().collect();
        let idle = state.last_activity.lock().elapsed().as_secs();
        let mut stuck_tasks: Vec<String> = Vec::new();
        for task in &running_now {
            let active = state.active_tool_count(task);
            if stuck_verdict(true, subagent_running, active, idle) {
                stuck_tasks.push(task.clone());
            }
        }
        {
            // Forget the tasks that are no longer running, so the next turn
            // gets a fresh judgement (one alert per episode, per task).
            let mut announced = lock_recover(&announced_stuck);
            announced.retain(|t| running_now.iter().any(|r| r == t));
        }
        for task_id in stuck_tasks {
            let already = {
                let announced = lock_recover(&announced_stuck);
                announced.contains(&task_id)
            };
            if already {
                continue;
            }
            // P36: cooldown - only alert once per 60s per task
            let should_alert = {
                let last_alert = lock_recover(&last_stuck_alert);
                let now = std::time::Instant::now();
                if let Some(last) = last_alert.get(&task_id) {
                    now.duration_since(*last) > std::time::Duration::from_secs(60)
                } else {
                    true
                }
            };
            if should_alert {
                lock_recover(&last_stuck_alert).insert(task_id.clone(), std::time::Instant::now());
                lock_recover(&announced_stuck).insert(task_id.clone());
                tracing::warn!(task_id = %task_id, "watchdog: model silent >300s with no active tool; task marked stuck (not killed)");
                state.broadcast(AgentEvent::Stuck {
                    task_id,
                    message: "The model has not responded for a long time (>300s); the task is suspended. Retry or press Stop.".into(),
                });
            }
        }
    }
}

fn spawn_runtime_thread(
    state: Arc<ServerState>,
    command_rx: mpsc::UnboundedReceiver<AgentCommand>,
    providers: (Arc<ProviderRegistry>, String),
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
) {
    // v1.0.91: a 256-descriptor soft limit (the macOS default) makes the
    // runtime build fail with "TooManyOpenFiles" instead of anything readable.
    // Lift it towards the hard limit before asking tokio for threads.
    close_core::util::raise_fd_limit();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("failed to create runtime");
    rt.block_on(run_worker(state, command_rx, providers, tools));
}

async fn run_worker(
    state: Arc<ServerState>,
    mut command_rx: mpsc::UnboundedReceiver<AgentCommand>,
    providers: (Arc<ProviderRegistry>, String),
    tools: Arc<parking_lot::RwLock<ToolRegistry>>,
) {
    let (providers, provider_id) = providers;
    let kernel = Arc::new(close_core::session_kernel::SessionKernel::new());

    tracing::info!(provider = %provider_id, "runtime ready");

    // P11 Task 1: Watchdog for stuck confirm/override states
    let watchdog_state = state.clone();
    tokio::spawn(run_watchdog(watchdog_state));

    while let Some(cmd) = command_rx.recv().await {
        match cmd {
            AgentCommand::Chat {
                task_id,
                session_id,
                input,
                mode,
                attachments,
                already_persisted,
            } => {
                // v5.3.1: a synthetic Cruise continuation is marked by task id.
                // If Cruise was switched off while the command was queued, or
                // the conversation is busy again, drop it instead of starting
                // or steering a turn.
                let cruise_synthetic = state.take_cruise_pending(&task_id);
                if cruise_synthetic
                    && (!state.db.session_cruise(&session_id).unwrap_or(false)
                        || state.cruise_chain_paused(&session_id))
                {
                    tracing::info!(task_id = %task_id, session = %session_id, "cruise continuation dropped: Cruise is off or paused");
                    continue;
                }
                // T1-4: concurrency is per-SESSION. A different conversation
                // starts immediately; the same conversation steers (FIFO), as
                // before. This replaces the old global `busy` serialization.
                let scope = if session_id.is_empty() { task_id.clone() } else { session_id.clone() };
                let cancel_token = match kernel.begin(&scope) {
                    Some(t) => t,
                    None => {
                        if cruise_synthetic {
                            // Never leave a chain marked "running" with no
                            // round behind it: pause visibly so the user can
                            // resume once the busy turn has settled.
                            tracing::info!(task_id = %task_id, session = %session_id, "cruise continuation skipped: session busy");
                            state.cruise_pause(
                                &session_id,
                                "busy",
                                Some("Cruise paused: the conversation was busy. Resume to continue."),
                            );
                            continue;
                        }
                        // v3.0.6 (I-27): the queue key is the SCOPE the turn
                        // registered under (the session id, or the task id when
                        // the caller named no session). Deriving it from the
                        // global snapshot produced a key that
                        // `pop_steer(session)` could never match, so the
                        // message was queued and forgotten.
                        // v3.0.6 (I-27): key the queue by CONVERSATION. An empty
                        // key means "no conversation named" — the turn-end
                        // auto-run picks it up and opens a session for it, which
                        // is the legacy behaviour a caller without a session id
                        // already gets. A task id is never a session key: nothing
                        // polls with one, so a steer queued under it could never
                        // be injected.
                        let steer_session = session_id.clone();
                        tracing::info!(task_id = %task_id, session = %steer_session, "same session busy — queued as steer");
                        // v3.0.11 (audit C2): carry the attachments with the
                        // queued message and persist them on the user row. Before
                        // this only the text was queued and saved, so a busy-turn
                        // message with a file lost the file for both the
                        // transcript and the next model call.
                        let persisted = !session_id.is_empty();
                        if persisted {
                            let enriched = enrich_attachments(&attachments);
                            state.push_history_to_with_attachments(
                                &session_id,
                                "user",
                                input.clone(),
                                None,
                                &enriched,
                            );
                        }
                        state.queue_steer_message(
                            &steer_session,
                            input.clone(),
                            attachments.clone(),
                            persisted,
                        );
                        state.broadcast(AgentEvent::SteerQueued {
                            task_id: task_id.clone(),
                            text: input.clone(),
                        });
                        continue;
                    }
                };
                // T1-4/I2: scope the "commit previous turn" prune to THIS
                // conversation so a task running in another session is never
                // stripped of its rollback data (task id when no session exists).
                close_core::journal::set_task_session(&task_id, &scope);
                // v3.0.6 (I-09): this conversation now has a live turn. The
                // global snapshot cannot answer "is session B still running?"
                // while session A finishes, and that question is what Stop, the
                // delete guard and the stuck watchdog each need.
                state.begin_turn(&scope, &task_id);
                // The user chose to continue (not undo) the previous turn, so
                // that turn is now committed: drop the previous turn of THIS
                // conversation. This bounds the undo store to the current turn.
                {
                    let tid = task_id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        close_core::journal::commit_others(&tid);
                    })
                    .await;
                }
                // P31: reset the stuck-watchdog clock the instant a task
                // starts. Without this, `last_activity` stays at the previous
                // task's end (or process start), so a message sent after >180s
                // of idle time would be instantly misjudged as "model not
                // responding" before the model even gets the first token.
                touch_activity(&state);
                state.reset_active_tools(&task_id);
                tracing::info!(task_id = %task_id, mode = ?mode, "task started");
                {
                    let mut snap = state.snapshot.lock();
                    snap.status = "running".to_string();
                    snap.mode = Some(match mode {
                        AgentMode::Plan => "plan".to_string(),
                        AgentMode::Do => "do".to_string(),
                    });
                    snap.current_task_id = Some(task_id.clone());
                    snap.error = None;
                    snap.started_at = Some(crate::now_iso());
                    let hist = state.history_for(&session_id);
                    let rounds = hist.iter().filter(|e| e.role == "user").count();
                    let window = context_window_from_config();
                    // P14 task 2: token-based context meter.
                    let tokens: u64 = hist.iter().map(|e| estimate_tokens(&e.content) as u64).sum();
                    snap.retained_rounds = rounds as u32;
                    snap.context_pct = if window > 0 {
                        ((tokens as f64 / window as f64).min(1.0) * 100.0) as u32
                    } else {
                        0
                    };
                    snap.summary_text = if tokens as f64 > window as f64 * 0.85 {
                        Some(format!("active {tokens} tok / {window} (over 85%; early rounds archived and recallable)"))
                    } else {
                        None
                    };
                    // v5.3.1: at high context pressure NEVER clear the stored
                    // history. The old block deleted every non-system row and
                    // replaced it with an 800-char system summary, losing the
                    // real transcript. The token-budgeted compaction in
                    // build_history_messages_with_window summarizes the head on
                    // the next request and persists a compaction checkpoint; the
                    // append-only history/log keeps every original row.
                    if snap.context_pct >= 97 && window > 0 {
                        tracing::info!(
                            session = %session_id,
                            tokens = tokens,
                            window = window,
                            rows = hist.len(),
                            "context above 97%; history kept, next request uses token-budgeted compaction"
                        );
                        snap.summary_text = Some(format!(
                            "active {tokens} tok / {window} (over 97%; history retained, next request compacts older rounds)"
                        ));
                    }
                }
                state.broadcast(AgentEvent::StatusChanged {
                    status: "running".into(),
                    task_id: Some(task_id.clone()),
                });
                // v1.4.0 Close: if this session was dispatched from an item,
                // its row moves queued -> running here (no-op otherwise).
                let _ = crate::items::mark_task_running(&state.db, &session_id);

                let st = state.clone();
                let providers = providers.clone();
                let tools = tools.clone();
                let cancel_for_task = cancel_token.clone();
                let kernel_for_task = kernel.clone();
                let scope_for_task = scope.clone();
                let input = input.clone();
                let tid = task_id.clone();
                let pid = provider_id.clone();
                let sid = session_id.clone();
                let attachments = attachments.clone();

                std::thread::spawn(move || {
                    let already_persisted = already_persisted;
                    // P28: isolate panics so a buggy tool cannot wedge the worker
                    // forever (the session slot would otherwise stay taken).
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_one_task_blocking(&st, &providers, &tools, &cancel_for_task, &pid, &tid, &sid, &input, &attachments, mode, &kernel_for_task, &scope_for_task, already_persisted);
                    }));
                    if result.is_err() {
                        tracing::error!(task_id = %tid, "task thread panicked; resetting worker state");
                        kernel_for_task.end(&scope_for_task);
                        st.end_turn(&scope_for_task);
                        // v3.0.11 (audit C1 sibling): a panicked turn ended the
                        // same way an Err-under-cancel turn did — status reset,
                        // item task never settled. Settle it as failed so the
                        // row cannot stay "running" forever.
                        if let Ok(Some(item_id)) = crate::items::settle_task(
                            &st.db,
                            &sid,
                            "failed",
                            "Internal task error; the task was aborted safely.",
                        ) {
                            fold_close_task(
                                &st,
                                &item_id,
                                &sid,
                                "failed",
                                "Internal task error; the task was aborted safely.",
                            );
                        }
                        st.set_status("idle", Some(&tid));
                        st.broadcast(AgentEvent::StatusChanged {
                            status: "idle".into(),
                            task_id: Some(tid.clone()),
                        });
                        st.broadcast(AgentEvent::Error {
                            task_id: Some(tid),
                            message: "Internal task error; the task was aborted safely. Retry or check the environment.".into(),
                        });
                    }
                });
            }
            AgentCommand::CancelSession { session } => {
                // G3: cancel only this session; other running sessions are untouched.
                let ok = kernel.cancel(&session);
                // v4.3.0: a dispatched task that is still QUEUED lives only as a
                // steer message behind a busy turn — cancelling the kernel alone
                // left it to start later. Drop its queued work and settle the
                // row as stopped when no running turn owned it.
                let dropped_steers = state.drop_steers_for_session(&session);
                if dropped_steers > 0 {
                    tracing::info!(session = %session, dropped = dropped_steers, "cancel dropped queued work for session");
                }
                if !ok {
                    let note = "Stopped by the user before it started.";
                    if let Ok(Some(item_id)) =
                        crate::items::settle_task(&state.db, &session, "cancelled", note)
                    {
                        fold_close_task(&state, &item_id, &session, "cancelled", note);
                    }
                }
                // v1.0.126 (I4): every parked approval of THIS conversation is
                // resolved as cancelled, so the tool thread returns instead of
                // waiting for a card nobody will click.
                let parked = close_core::approval::resolve_all_for_session(
                    &session,
                    close_core::approval::Decision::Cancelled,
                );
                if parked > 0 {
                    tracing::info!(session = %session, parked, "cancel resolved parked approvals");
                }
                // v3.0.6 (I-02): and every parked ask_user of THIS conversation,
                // for the same reason: the tool thread is blocked in `rx.recv()`
                // with no timeout, and the frontend hides the ask card the moment
                // the turn is not busy, so nobody can answer it any more. Leaving
                // the sender alive left the turn running forever, which made the
                // session permanently busy (every later message was queued as a
                // steer that never executes).
                let asks = state.drain_asks_for_session(&session);
                if asks > 0 {
                    tracing::info!(session = %session, asks, "cancel resolved parked asks");
                }
                // v1.0.68: the kernel token IS the agent's cancel flag, which
                // the agent registered under its task id — so the model stream
                // and the running tools now see the Stop. Additionally kill the
                // child processes this session owns: without this a shell
                // command kept running in the background after "Stop".
                for task in close_core::journal::tasks_for_session(&session) {
                    // v1.0.90: ALSO set the per-task cancel token. Killing the
                    // child processes alone left the sub-agent's own loop
                    // running: its task id is a fresh UUID that
                    // `kernel.cancel(session)` never touched, so it burned its
                    // whole step budget (and tokens) after the user pressed
                    // "Stop this session only".
                    close_core::process_registry::request_cancel_task(&task);
                    close_core::process_registry::kill_processes_for_task(&task);
                }
                // v5.3.1: Stop pauses a live Cruise chain (resumable) instead
                // of switching the mode off. Done AFTER the cancel tokens are
                // set: the chain record is a database write, and a turn whose
                // cleanup holds the write lock must still see the cancel flag
                // the moment it reads it.
                state.cruise_pause_on_stop(&session);
                tracing::info!(session = %session, cancelled = ok, "per-session cancel requested");
                continue;
            }
            // v3.0 P2: the model opened a fresh context window. The session
            // was already created by the opener (the tool call had to answer
            // with its id); here the runtime just records where it came from
            // so the UI can switch to it.
            AgentCommand::NewContextWindow { handoff, from_session } => {
                tracing::info!(
                    session = %from_session,
                    handoff_bytes = handoff.len(),
                    "model opened a fresh context window"
                );
                continue;
            }
            AgentCommand::ReloadProviders => {
                // v3.0: building a provider constructs a reqwest::blocking::Client,
                // and that client creates (then drops) its own tokio runtime. A
                // runtime dropped from inside an async context panics — "Cannot
                // drop a runtime in a context where blocking is not allowed" —
                // which killed the worker thread. Every request after a model
                // switch then answered "worker_down" until the app restarted.
                // The rebuild therefore runs on the blocking pool, where there is
                // no runtime context to violate.
                let pid = reload_providers_off_async(providers.clone()).await;
                tracing::info!(provider = %pid, "providers reloaded from config");
                continue;
            }
            AgentCommand::Cancel => {
                tracing::info!("cancel requested");
                {
                    // P27 fix: drop every pending ask_user sender so a task
                    // blocked on `rx.recv()` unblocks (recv errors -> empty
                    // answer) instead of wedging the worker forever.
                    let n_asks = state.drain_all_asks();
                    if n_asks > 0 {
                        tracing::info!(asks = n_asks, "cancel resolved pending asks");
                    }
                }
                // v1.0.126 (I4): Stop is absolute, so it unblocks every parked
                // approval in this process before touching process flags.
                let parked = close_core::approval::resolve_all(
                    close_core::approval::Decision::Cancelled,
                );
                if parked > 0 {
                    tracing::info!(parked, "stop resolved parked approvals");
                    state.snapshot.lock().waiting_approval = None;
                }
                // T1-4: Stop is absolute — cancel every running session.
                let running = kernel.running_sessions();
                for s in &running {
                    kernel.cancel(s);
                    // v5.3.1: a Stop pauses every live Cruise chain; no
                    // automatic round starts while paused, and the user can
                    // resume the conversation they meant to finish.
                    state.cruise_pause_on_stop(s);
                }
                close_core::process_registry::request_cancel();
                // v1.0.123: Stop is for USER turns. Processes owned by a
                // background job (`bgjob:<id>`) are left alive on purpose —
                // only bg_stop ends a job.
                close_core::process_registry::kill_all_registered_for_stop();
                // P12 task 4: Stop is absolute —also kill hanging processes.
                close_core::process_registry::kill_all_hanging();
                let task_id = state.snapshot.lock().current_task_id.clone();
                state.set_status("cancelling", task_id.as_deref());
            }
        }
    }
}

/// Execute a single agent task (blocking; runs on a dedicated std::thread).
/// v1.0.113: which profile/model/wire a session is actually using, for the
/// usage ledger. Mirrors `resolve_session_profile`'s precedence.
fn usage_labels(_state: &Arc<ServerState>, _session: &str) -> (String, String, String) {
    let cfg = Config::load_auto();
    // v3.0.5 (B-16): the model is global; the ledger labels what really ran.
    let name = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| p.name == *n));
    if let Some(name) = name {
        if let Some(p) = cfg.profiles.iter().find(|p| p.name == name) {
            let wire = close_core::providers::ApiWire::from_profile(p);
            return (
                p.name.clone(),
                if p.model.is_empty() {
                    close_core::providers::default_model(wire).to_string()
                } else {
                    p.model.clone()
                },
                wire.as_str().to_string(),
            );
        }
    }
    let m = cfg.model.clone().unwrap_or_default();
    let wire = close_core::providers::ApiWire::from_parts(&m.wire_api, &m.base_url);
    (
        if m.active_profile.clone().unwrap_or_default().is_empty() {
            "default".to_string()
        } else {
            m.active_profile.clone().unwrap_or_default()
        },
        if m.model_name.is_empty() {
            close_core::providers::default_model(wire).to_string()
        } else {
            m.model_name.clone()
        },
        wire.as_str().to_string(),
    )
}


/// The persisted completion card for a finished Close worker (v4.0.1: extracted so
/// the model-visible text is one testable function). The text is English only.
pub fn close_task_card(title: &str, status: &str, child_session: &str, result: &str) -> String {
    let body = if result.trim().is_empty() {
        "(no output summary)"
    } else {
        result.trim()
    };
    format!(
        "[Close task finished] {title}\n\nstatus: {status}\nsession: {child_session}\n\n---\n\n{body}"
    )
}

/// First message of a fresh context window (v4.0.1: one testable, English-only
/// builder). The handoff note is written by the model, so its content is data.
pub fn handoff_message(handoff: &str) -> String {
    format!(
        "[Continue from previous window]\n\n{handoff}\n\n\
         (The previous window's context was full; work continues from this handoff.)"
    )
}

/// v4.0.2: tell the owning Close conversation that its item changed outside a
/// turn (needs_you, review state, brief). The rail lives off the item, so this
/// is what makes the needs-you block and the review verdict appear while the
/// app-server stream is live and the 3 s poll is intentionally off.
fn notify_close_state(state: &Arc<ServerState>, task_session: &str) {
    if let Ok(Some(owner)) = crate::items::owner_for_task(&state.db, task_session) {
        state.broadcast(AgentEvent::CloseStateChanged { session_id: owner });
    }
}

/// v1.6.1: fold a finished worker back into the Close conversation. The card is
/// persisted as an assistant row (so history replay and the CLI see it) and a
/// resync makes the visible Close chat pick it up immediately.
fn fold_close_task(
    state: &Arc<ServerState>,
    item_id: &str,
    child_session: &str,
    status: &str,
    result: &str,
) {
    let owner = match crate::items::owner_for_item(&state.db, item_id) {
        Ok(Some(o)) => o,
        _ => return,
    };
    let title = crate::items::task_title_for(&state.db, child_session)
        .unwrap_or_else(|| "task".to_string());
    let card = close_task_card(&title, status, child_session, result);
    state.push_history_to(&owner, "assistant", card, None);
    // v4.0.2: only the owning Close conversation gained a row. A global
    // ResyncNeeded made every open chat reload its transcript once per finished
    // worker (several times a second while parallel tasks settled), which is the
    // Close-mode twitch. Scope the reload to the one session that changed.
    state.broadcast(AgentEvent::SessionResyncNeeded {
        session_id: owner.clone(),
    });

}

fn run_one_task_blocking(
    state: &Arc<ServerState>,
    providers: &Arc<ProviderRegistry>,
    tools: &Arc<parking_lot::RwLock<ToolRegistry>>,
    cancel_flag: &Arc<AtomicBool>,
    provider_id: &str,
    task_id: &str,
    session_id: &str,
    input: &str,
    attachments: &[crate::dto::AttachmentRef],
    mode: AgentMode,
    kernel: &Arc<close_core::session_kernel::SessionKernel>,
    scope: &str,
    already_persisted: bool,
) {
    // P27 fix: the worker clears cancel_flag BEFORE spawning this thread (the
    // Chat arm does `busy.store(true); cancel_flag.store(false);`). Clearing it
    // again here would swallow a Stop that landed in the spawn window.
    if cancel_flag.load(Ordering::Relaxed) {
        tracing::warn!(task_id = %task_id, "cancel already pending — task aborting immediately");
    }
    // v3.1.2: opt this worker thread into the project-memory prompt digest.
    let _ = close_core::memory_store::activate_for_thread();

    let tid = task_id.to_string();
    let st = state.clone();

    // Vision mode comes from the user config ([model].vision_enabled).
    // v3.0.5 (B-16): the config is loaded once and kept, because the
    // advisor's self-review guard has to see the SAME config the worker runs
    // on. The advisor itself is resolved further down, after the worker's
    // profile is known.
    let cfg = Config::load_auto();
    let (
        vision_enabled,
        video_enabled,
        audio_enabled,
        autonomy_level,
        cwd,
        trust_mode,
        paranoid_mode,
        max_steps,
        confirm_timeout_secs,
        intercept_mode,
        judge_enabled,
        approval_timeout_secs,
        judge_timeout_ms,
        context_thresholds,
        wire_api,
        context_window,
        system_prompt,
    ) = {
        let m = cfg.model.clone().unwrap_or_default();
        // v1.1 (P0-1/P0-3a) / v4.0.4: the wire the provider is actually built
        // for. Resolved through the active profile first (Settings stores the
        // active model there, not in the legacy [model] section).
        let wire_api = cfg.effective_wire_api();
        let context_window = cfg.context_window() as usize;
        // v1.0.125 (P0-3): the intercept tier is resolved ONCE per run, from the
        // `[tools] intercept` value or — when it is empty/"auto" — from the
        // sandbox tier (read-only → block, workspace → smart, danger → off).
        let intercept_mode = close_core::intercept::InterceptMode::resolve(&cfg.tools.intercept);
        let judge_enabled = cfg.tools.judge_enabled;
        let approval_timeout_secs = cfg.tools.approval_timeout_secs;
        // v3.0.6: the judge deadline (0 = the documented default, 2 s).
        let judge_timeout_ms = cfg.tools.judge_timeout_ms;
        // P-31: honor the configured workspace as the agent's working directory.
        // The General → Workspace directory setting previously only fed the GUI file browser
        // (`allowed_dirs`); now it also sets the cwd the agent actually works in.
        let cwd = cfg
            .tools
            .allowed_dirs
            .first()
            .map(|p| {
                let path = std::path::PathBuf::from(p);
                // Resolve to absolute path, creating parent dirs if needed
                if path.is_relative() {
                    std::env::current_dir().unwrap_or_default().join(path)
                } else {
                    path
                }
            })
            .and_then(|p| {
                // Create the directory if it doesn't exist
                std::fs::create_dir_all(&p).ok()?;
                Some(p.to_string_lossy().to_string())
            })
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            });
        // v3.0.6 (model route): the strategy comes from the MEASURED capability
        // of this endpoint, not from a constant.
        //
        // * the ladder follows the window (a 32k model compacts earlier; see
        //   capability::thresholds_for_window for the evidence);
        // * the prompt loses the "they run concurrently" promise only when the
        //   endpoint PROVED it cannot emit two calls - shape_prompt returns the
        //   prompt byte for byte in every other case, so the prompt snapshots
        //   and every capable endpoint are untouched.
        // v4.0.4: probe the model that actually runs (active profile first;
        // the legacy [model] section may be stale after a profile switch).
        let active = cfg.active_profile_ref();
        let probe_base = active
            .map(|p| p.base_url.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| m.base_url.clone());
        let probe_model = active
            .map(|p| p.model.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| m.model_name.clone());
        let caps = close_core::capability::cached(&probe_base, &probe_model);
        let strategy = close_core::capability::strategy(
            caps.as_ref(),
            context_window as u64,
            cfg.tools.context_thresholds(),
        );
        let context_thresholds = strategy.thresholds;
        let base_prompt = close_core::agent::build_system_prompt_for_wire(
            m.autonomy_level,
            &cwd,
            &wire_api,
        );
        let system_prompt = close_core::capability::shape_prompt(&base_prompt, &strategy);
        (
            m.vision_enabled,
            m.video_enabled,
            m.audio_enabled,
            m.autonomy_level,
            cwd,
            m.trust_mode,
            m.paranoid_mode,
            m.max_steps.map(|s| s as usize).unwrap_or(MAX_STEPS),
            m.confirm_timeout_secs,
            intercept_mode,
            judge_enabled,
            approval_timeout_secs,
            judge_timeout_ms,
            context_thresholds,
            wire_api,
            context_window,
            system_prompt,
        )
    };

    // P26: project instruction files (AGENTS.md, else AGENTS.md) injected like
    // The project's own standing orders are
    // part of the system prompt. Read before `cwd` moves into AgentConfig.
    let project_instruction = project_instruction_reminder(&cwd);

    // Ensure there is a session to persist history into (fall back to active).
    let session = if session_id.is_empty() {
        if st.active_session_id().is_empty() {
            let sid = uuid::Uuid::new_v4().to_string();
            let ts = crate::now_iso();
            if st.db.create_session(&sid, "new", &ts).is_ok() {
                st.set_active_session(sid.clone());
            }
            sid
        } else {
            st.active_session_id()
        }
    } else {
        session_id.to_string()
    };
    // v1.5.0: tools must know which conversation called them even if the user
    // switches the visible session while this turn runs.
    crate::close_ops::set_turn_session(&session);
    close_core::automation::set_current_session(&session);

    // P13 task 7: resolve the session's model profile (per-session model).
    // Vision is driven purely by the profile/settings `vision` flag — there is
    // no model-name whitelist. The image is always sent when enabled; if a model
    // cannot accept it, the endpoint's real error is surfaced (never silently
    // stripped).
    let (
        provider_id,
        worker_profile,
        vision_enabled,
        video_enabled,
        audio_enabled,
        mut reasoning,
        reasoning_effort,
    ) = resolve_session_profile(
        providers,
        state,
        &session,
        provider_id,
        vision_enabled,
        video_enabled,
        audio_enabled,
    );
    // v5.3.1: budget, prompt contract and wire follow the provider that was
    // actually resolved for this turn (Config::for_provider), not the global
    // [model] snapshot. A profile switch between turns must move every number.
    let provider_cfg = config_for_provider(&cfg, &provider_id);
    let wire_api = provider_cfg.effective_wire_api();
    let context_window = provider_cfg.context_window() as usize;
    let provider_caps = {
        let active = provider_cfg.active_profile_ref();
        let probe_base = active
            .map(|p| p.base_url.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| provider_cfg.model.as_ref().map(|m| m.base_url.clone()).unwrap_or_default());
        let probe_model = active
            .map(|p| p.model.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| provider_cfg.model.as_ref().map(|m| m.model_name.clone()).unwrap_or_default());
        close_core::capability::cached(&probe_base, &probe_model)
    };
    let provider_strategy = close_core::capability::strategy(
        provider_caps.as_ref(),
        context_window as u64,
        provider_cfg.tools.context_thresholds(),
    );
    let context_thresholds = provider_strategy.thresholds;
    let system_prompt = {
        let m = provider_cfg.model.clone().unwrap_or_default();
        let base_prompt = close_core::agent::build_system_prompt_for_wire(
            m.autonomy_level,
            &cwd,
            &wire_api,
        );
        close_core::capability::shape_prompt(&base_prompt, &provider_strategy)
    };

    // v3.0.5 (B-16): the advisor is resolved AFTER the worker, so the
    // self-review guard compares the two models that really run. When the
    // advisor points at the worker's own model the turn says so out loud
    // ("advisor = executor, skipped") and skips it - a fake self-review running
    // behind the user's back is exactly what this defect was.
    let advisor = match close_core::advisor::resolve(&cfg, &worker_profile) {
        close_core::advisor::AdvisorStart::Ready(a) => Some(a),
        close_core::advisor::AdvisorStart::Skipped(skip) => {
            if skip.is_self_review() {
                st.broadcast(AgentEvent::AdvisorSkipped {
                    task_id: Some(tid.clone()),
                    reason: skip.code().to_string(),
                    worker_model: close_core::advisor::worker_model_id(&cfg, &worker_profile),
                    advisor_model: skip.advisor_model(),
                });
            }
            None
        }
    };
    // P28: per-session reasoning override from the chat-header toggle wins
    // over the profile resolution.
    // P33: fall back to the persisted DB override on restart (the in-memory map
    // is re-seeded from the DB when the server starts).
    let mem_override = st.session_reasoning.lock().get(&session).copied().flatten();
    let persisted_override = st.db.session_reasoning(&session).ok().flatten();
    if let Some(override_reasoning) = mem_override.or(persisted_override) {
        reasoning = override_reasoning;
    }
    // v1.0.122 (review P1-4): the per-session toggle must not resurrect
    // thinking for a loopback endpoint. The gate above runs before this
    // override, so without a second check a chat-header toggle silently put
    // `reasoning_effort` back on the wire to the user's own server.
    if profile_base_is_loopback(state, &session) {
        reasoning = false;
    }

    // P19 task 2: persist the session mode (plan/do).
    {
        let mode_str = match mode { AgentMode::Plan => "plan", AgentMode::Do => "do" };
        let _ = st.db.set_session_mode(&session, mode_str);
    }

    // v1.0.59: normalise attachments (infer MIME, extract document text) ONCE and
    // persist them WITH the user message so they survive a restart and stay
    // model-visible on later turns.
    let enriched_attachments = enrich_attachments(attachments);
    // v3.2: open the turn in the append-only session log before any message is
    // persisted. Crash recovery closes a still-open turn with interrupted
    // semantics and marks recorded-but-unfinished tool calls unknown.
    {
        let ts_turn = crate::now_iso();
        if let Err(e) = st.db.begin_turn(&session, &ts_turn) {
            tracing::warn!(session = %session, error = %e, "failed to open session turn event");
        }
    }
    // Push the user message to history BEFORE running, so cross-turn context is
    // available to later turns (scoped to this task's session).
    //
    // v3.0.6 (I-27): unless it is already there. A steer queued for another
    // conversation was persisted when the user sent it; writing it again here
    // showed the same message twice after a reload.
    if already_persisted {
        tracing::debug!(session = %session, "user message already persisted; not writing it twice");
    } else {
        st.push_history_to_with_attachments(
            &session,
            "user",
            input.to_string(),
            None,
            &enriched_attachments,
        );
    }

    // v1.0.104: tool-call-id → the `role='tool'` row persisted when that tool
    // STARTED, so the finish hook updates that exact row (and a slow tool still
    // has a card in the transcript while it runs).
    let tool_rows = Arc::new(std::sync::Mutex::new(Vec::<(String, i64)>::new()));
    // v3.1.2 (audit P2 #13): call ids currently parked on an approval in this
    // turn. A finished sibling must not clear needs_you while one is pending.
    let pending_approvals = Arc::new(std::sync::Mutex::new(std::collections::HashSet::<String>::new()));
    // Collect tool summaries for this turn (attached to the assistant entry).
    let summaries = Arc::new(std::sync::Mutex::new(Vec::<crate::dto::ToolSummary>::new()));
    // P14 task 4: accumulate streamed partial text so it survives an error.
    let partial_text = Arc::new(std::sync::Mutex::new(String::new()));
    // P19 task 1: byte offset into partial_text already persisted as assistant
    // entries (so streamed text interleaves with tool events on replay).
    let text_consumed = Arc::new(std::sync::Mutex::new(0usize));
    // v1.0.102: accumulate the model's chain-of-thought for the current turn so
    // it can be persisted alongside the assistant entry and echoed back on the
    // NEXT turn (the model could previously never see its own prior reasoning).
    // Capped so a marathon reasoning stream cannot grow unbounded.
    let turn_reasoning = Arc::new(std::sync::Mutex::new(String::new()));
    // P-31: hold-back buffer that reassembles a `[DONE]` marker split across two
    // deltas. Hoisted to function scope so the end-of-stream flush can drain it
    // (otherwise the last ~5 bytes of every answer are silently dropped).
    let pending = Arc::new(std::sync::Mutex::new(String::new()));
    let done_tail = Arc::new(std::sync::Mutex::new(String::new()));
    // v5.0.0: [SAY] narration extraction for this turn: a streaming splitter
    // (handles split markers / unfinished lines) plus the per-turn anti-spam
    // guard (<=3 notes, duplicate / near-duplicate rejection, drop counters).
    let say_stream = Arc::new(std::sync::Mutex::new(close_core::narration::SayStream::new()));
    let say_guard = Arc::new(std::sync::Mutex::new(close_core::narration::SayGuard::default()));

    // v1.1.22: a running task is visible to OTHER conversations from this
    // moment, not only after it finishes.
    ledger_write(task_id, &session, input, "running", &cwd, 0, 0, "", "");
    // `cwd` moves into AgentConfig below; the board row at the END of the turn
    // still needs it, so keep a copy here.
    let board_cwd = cwd.clone();
    // v3.0 R9-H3-3: the per-turn wall clock from [tools]. `load_auto` is
    // mtime-cached per process, so this is a field read on the hot path, not a
    // TOML parse per turn.
    let turn_cfg = close_core::config::Config::load_auto();
    let max_turn_secs = turn_cfg.tools.max_turn_secs;
    // v3.2 (agent loop parity): the rolling pool cap and the provider retry
    // policy come from the user's config, the same way the CLI reads them.
    let max_parallel_tool_calls = turn_cfg.tools.max_parallel_tool_calls;
    let retry_policy = turn_cfg
        .model
        .as_ref()
        .map(|m| m.retry_policy())
        .unwrap_or_default();

    // v3.2: the request envelope recorded by request/header checkpoints.
    let header_model = cfg
        .active_profile_ref()
        .map(|p| p.model.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| cfg.model.as_ref().map(|m| m.model_name.clone()))
        .unwrap_or_default();
    let request_header = serde_json::json!({
        "provider": provider_id,
        "profile": worker_profile,
        "model": header_model,
        "wire_api": wire_api,
        "context_window": context_window,
        "reasoning": reasoning,
    });
    // v4.0.4: shared Config→AgentConfig mapper (also fills max_tokens and
    // temperature, which the GUI used to leave at their defaults). Per-turn
    // resolution below overrides the fields this turn owns.
    let mut ac = AgentConfig::default();
    ac.apply_config_for_provider(
        &cfg,
        provider_id.strip_prefix("profile:").unwrap_or(&provider_id),
    );
    ac.max_steps = max_steps;
    ac.provider_id = provider_id.to_string();
    // v1.1 (P0-1/P0-3a): the profile's wire decides the prompt contract
    // and its window decides the budget — no more empty -> local.
    ac.wire_api = wire_api;
    ac.context_window = context_window;
    // v3.0.6: built above so the capability strategy can shape it. It is
    // exactly build_system_prompt_for_wire's output unless the endpoint
    // proved it cannot do parallel tool calls.
    ac.system_prompt = system_prompt;
    ac.read_only = mode == AgentMode::Plan;
    ac.vision_enabled = vision_enabled;
    ac.video_enabled = video_enabled;
    ac.audio_enabled = audio_enabled;
    ac.reasoning = reasoning;
    ac.reasoning_effort = Some(reasoning_effort);
    ac.autonomy_level = autonomy_level;
    ac.cwd = cwd;
    ac.task_id = task_id.to_string();
    ac.session_id = session.clone();
    ac.journal_enabled = true;
    ac.trust_mode = trust_mode;
    ac.paranoid_mode = paranoid_mode;
    ac.confirm_timeout_secs = confirm_timeout_secs;
    ac.intercept = intercept_mode;
    ac.judge_enabled = judge_enabled;
    ac.approval_timeout_secs = approval_timeout_secs;
    ac.judge_timeout_ms = judge_timeout_ms;
    ac.context_thresholds = context_thresholds;
    // v3.0.6: the schemas discovered on earlier turns of THIS session
    // stay on the wire. Without it the manual's promise ("a looked-up
    // schema stays loaded for the rest of the task") was true only
    // inside one turn, because the GUI builds a fresh Agent per turn.
    ac.loaded_tools = Some(st.loaded_tools_for(&session));
    ac.bg_scope = false;
    // v3.0 R9-H3-3: the per-turn wall clock from [tools].
    ac.max_turn_secs = max_turn_secs;
    // v3.2 (agent loop parity): bounded rolling pool + retry policy.
    ac.max_parallel_tool_calls = max_parallel_tool_calls;
    ac.retry_policy = retry_policy;
    let agent = Agent::new(providers.clone(), tools.clone(), ac)
    // v3.1.2: compaction engine from [compaction] (or the default pruner).
    .with_compaction_engine(std::sync::Arc::new(close_core::config::Config::load_auto().compaction_engine()))
    // v1.1.22: a second model reviews this worker when config asks for one.
    .with_advisor_opt(advisor)
    .with_cancel(cancel_flag.clone())
    // v1.0.132: the model has started writing a tool call's arguments — the UI
    // puts a skeleton card on screen immediately instead of waiting for the
    // whole reply to finish. Never persisted: a hint, not a tool row.
    .with_tool_preparing({
        let st = st.clone();
        let tid = tid.clone();
        move |index, name, args_bytes| {
            st.broadcast(AgentEvent::ToolCallPreparing {
                task_id: tid.clone(),
                index,
                name: name.to_string(),
                args_bytes,
            });
        }
    })
    // v1.1.0 (P0-3/P0-4): forward the loop's budget/compaction/outcome events.
    .with_event_sink({
        let st = st.clone();
        // v3.0.6 (I-11): the turn's own id travels with the loop event, so a
        // concurrent conversation's compaction/verdict line cannot be stamped
        // with this one's id (or dropped for having none).
        let tid = tid.clone();
        let session = session.clone();
        move |json: &str| {
            // v5.0.0: a loop event with no UI mapping is an unmapped event. Record
            // its type so the NEXT model request gets one [narration] invitation
            // (user message, never role=tool) and the model may choose to [SAY].
            if crate::events::AgentEvent::from_core_loop_json(json).is_none() {
                record_unmapped_loop_event(&session, json);
            }
            st.broadcast_loop_json_for(json, Some(&tid));
        }
    })

    .with_text_delta({
        let st = st.clone();
        let tid = tid.clone();
        let session = session.clone();
        let pending = pending.clone();
        let partial_text = partial_text.clone();
        let done_tail = done_tail.clone();
        let say_stream = say_stream.clone();
        let say_guard = say_guard.clone();
        // v1.3.4: runaway guard. A model that starts printing tool-call logs as
        // prose will keep going; stop the turn instead of burning the budget.
        let cancel_guard = cancel_flag.clone();
        // Fn closure: state must live in atomics, not captured mut variables.
        let log_lines = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tripped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let log_lines_c = log_lines.clone();
        let tripped_c = tripped.clone();
        move |text| {
            touch_activity(&st);
            // The model is told to close its final reply with a `[DONE]` control
            // marker. Never let it reach the live stream or persisted history.
            // M8: the marker may arrive SPLIT across two deltas ([DO + NE]).
            // Hold back ONLY a trailing fragment that could be the start of a
            // split `[DONE]` marker; all other bytes are emitted immediately so
            // a tool call mid-word never splits it (P-fix: garbled endings).
            let cleaned = {
                let mut tail_guard = lock_recover(&done_tail);
                let mut comb = String::new();
                comb.push_str(&tail_guard);
                comb.push_str(text);
                let stripped = close_core::agent::strip_done_markers(comb);
                let hold = partial_done_len(&stripped);
                let keep = stripped.len() - hold;
                *tail_guard = stripped[keep..].to_string();
                stripped[..keep].to_string()
            };
            // v5.0.0: pull complete [SAY] lines out of the stream (holding a
            // split marker / unfinished [SAY] line in say_stream for the next
            // delta). The line NEVER reaches partial_text, AssistantDelta or the
            // answer; it becomes a narration side note + a replay-only system row.
            let (cleaned, say_raws) = {
                let mut stream = lock_recover(&say_stream);
                stream.push(&cleaned)
            };
            deliver_say_notes(&st, &session, &tid, &say_guard, say_raws);
            lock_recover(&partial_text).push_str(&cleaned);
            // Count lines that look like a tool log in the visible answer. Three
            // is already a runaway: the model is narrating calls instead of
            // making them. The guard trips once per turn.
            if !tripped_c.load(Ordering::Relaxed) && cleaned.contains("[tool]") {
                let n = {
                    let pt = lock_recover(&partial_text);
                    pt.lines()
                        .rev()
                        .take(200)
                        .filter(|l| l.trim_start().starts_with("[tool] "))
                        .count()
                };
                log_lines_c.store(n, Ordering::Relaxed);
                if n >= 3 {
                    tripped_c.store(true, Ordering::Relaxed);
                    cancel_guard.store(true, Ordering::Relaxed);
                    st.broadcast(AgentEvent::Error {
                        task_id: Some(tid.clone()),
                        message: "The model started printing tool logs as prose (runaway output); this turn was aborted automatically".to_string(),
                    });
                }
            }
            let mut buf = lock_recover(&pending);
            buf.push_str(&cleaned);
            let mut output = String::new();
            let mut steps = Vec::new();
            extract_step_done(&mut buf, &mut output, &mut steps);
            for step in steps {
                st.broadcast(AgentEvent::PlanStepDone {
                    task_id: tid.clone(),
                    step,
                });
            }
            // P12 task 0: route [REFLECT] lines into the reflection channel.
            while let Some(reflect) = extract_reflect(&mut buf) {
                st.broadcast(AgentEvent::Reflection {
                    task_id: tid.clone(),
                    text: reflect,
                });
            }
            // P12 task 4: strip [ESCALATE:extend|kill|pivot] markers and apply
            // the decision to hanging processes.
            while let Some(decision) = extract_escalate(&mut buf) {
                close_core::process_registry::apply_escalate(decision);
                st.broadcast(AgentEvent::ProcessResolved {
                    task_id: tid.clone(),
                    decision: format!("{decision:?}").to_lowercase(),
                });
            }
            // P22 task 1: intercept the plan-complete answer so it never streams
            // into the chat (a design-document card is rendered instead).
            output.push_str(&strip_plan_complete(&mut buf));
            output = close_core::agent::strip_done_markers(output);
            if !output.is_empty() {
                st.broadcast(AgentEvent::AssistantDelta {
                    task_id: tid.clone(),
                    text: output,
                });
            }
        }
    })
    .with_reflection({
        let st = st.clone();
        let tid = tid.clone();
        let turn_reasoning = turn_reasoning.clone();
        move |text| {
            // M13: reasoning/thinking output is real activity —a model deep in
            // thought must never be misjudged as stuck by the watchdog.
            touch_activity(&st);
            // v1.0.102: keep the chain-of-thought for persistence + next-turn
            // echo. Cap at 24k chars so a long stream cannot grow unbounded.
            {
                let mut r = lock_recover(&turn_reasoning);
                if r.len() < 24_000 {
                    r.push_str(text);
                }
            }
            st.broadcast(AgentEvent::Reflection {
                task_id: tid.clone(),
                text: text.to_string(),
            });
        }
    })
    .with_blocked({
        let st = st.clone();
        let tid = tid.clone();
        move |tool, args_summary, reason| {
            st.broadcast(AgentEvent::Blocked {
                task_id: Some(tid.clone()),
                tool: tool.to_string(),
                args_summary: args_summary.to_string(),
                reason: reason.to_string(),
            });
        }
    })
    // v3.2: fail-closed durability checkpoints. Before each model request the
    // request envelope + checkpoint event is committed with synchronous=FULL;
    // before any tool body a checkpoint event is committed. A write failure
    // returns Err so the provider / tool body never runs.
    .with_before_request({
        let st = st.clone();
        let session = session.clone();
        let header = request_header.clone();
        move |step: u32| -> anyhow::Result<()> {
            let ts = crate::now_iso();
            st.db
                .checkpoint_before_request(&session, step as u64, Some(header.clone()), &ts)
                .map_err(|e| anyhow::anyhow!("session checkpoint failed: {e}"))
        }
    })
    .with_before_tool({
        let st = st.clone();
        let session = session.clone();
        move |call_id: &str, name: &str, args: &str| -> anyhow::Result<()> {
            let ts = crate::now_iso();
            st.db
                .checkpoint_before_tool(&session, call_id, name, args, &ts)
                .map_err(|e| anyhow::anyhow!("tool checkpoint failed: {e}"))
        }
    })
    .with_tool_start({
        let st = st.clone();
        let tid = tid.clone();
        let session = session.clone();
        let tool_rows = tool_rows.clone();
        let partial_text = partial_text.clone();
        let text_consumed = text_consumed.clone();
        let turn_reasoning = turn_reasoning.clone();
        move |call_id, name, args| {
            // v1.0.128: a long tool is not a dead model. The watchdog reads this
            // counter and stands down while any tool is executing.
            st.tool_started(&tid);
            // v1.0.104: persist the assistant text that streamed BEFORE this tool
            // at the moment the boundary really happens (it used to be written at
            // tool END, i.e. after the tool row — the replayed transcript showed
            // the paragraph below the card that interrupted it).
            {
                let text = lock_recover(&partial_text);
                let mut consumed = lock_recover(&text_consumed);
                let reasoning = {
                    let mut r = lock_recover(&turn_reasoning);
                    std::mem::take(&mut *r)
                };
                if *consumed < text.len() {
                    let chunk =
                        close_core::agent::strip_reflect_lines(text[*consumed..].to_string());
                    if !chunk.trim().is_empty() {
                        let id = st.push_history_to(&session, "assistant", chunk, None);
                        let _ = st.db.set_message_reasoning(id as i64, &reasoning);
                    }
                    *consumed = text.len();
                } else if !reasoning.trim().is_empty() {
                    // Thought-only segment (think → tool, no prose): keep the
                    // reasoning so it is still visible and model-readable.
                    let id = st.push_history_to(&session, "assistant", String::new(), None);
                    let _ = st.db.set_message_reasoning(id as i64, &reasoning);
                }
            }
            // v1.0.104: persist the tool row NOW (status "running"), not when it
            // finishes. The row id is remembered so the finish hook updates it.
            //
            // v1.0.104 (audit **C-04**): the id comes from the AGENT, not from
            // `hash(name + args)`. Two identical calls in one turn used to share
            // one id, so the frontend's `querySelector` found the FIRST card and
            // the second one spun forever.
            let cid = call_id.to_string();
            let row = st.push_history_tool_start(&session, name, args, &cid);
            lock_recover(&tool_rows).push((cid.clone(), row));
            st.broadcast_critical(AgentEvent::ToolCallStarted {
                task_id: tid.clone(),
                tool_call_id: cid,
                name: name.to_string(),
                args: parse_args(args),
            });
        }
    })
    .with_tool_progress({
        // P-fix: stream incremental tool output live. The command tools
        // (python_exec / cargo_exec) forward each output line; the UI's
        // ops-panel renders them in real time before the tool finishes.
        let st = st.clone();
        let tid = tid.clone();
        move |call_id, _name, _args, delta| {
            touch_activity(&st);
            st.broadcast(AgentEvent::ToolCallProgress {
                task_id: tid.clone(),
                tool_call_id: call_id.to_string(),
                output_delta: delta.to_string(),
            });
        }
    })
    .with_approval_router({
        let st = st.clone();
        let tid = tid.clone();
        let session = session.clone();
        let tool_rows = tool_rows.clone();
        let pending_approvals = pending_approvals.clone();
        let router: close_core::approval::ApprovalRouter =
            Arc::new(move |view: &close_core::approval::ApprovalView| {
                lock_recover(&pending_approvals).insert(view.tool_call_id.clone());
                // The row was persisted by `on_tool_start` before the gate
                // parked. Its id is what makes a reload rebuild the card.
                let row = {
                    let rows = lock_recover(&tool_rows);
                    rows.iter()
                        .find(|(c, _)| c == &view.tool_call_id)
                        .map(|(_, r)| *r)
                        .unwrap_or(0)
                };
                st.mark_tool_awaiting_approval(&session, row, view);
                // Close collects ONLY decisions in the "needs you" capsule.
                // v4.0.2: model-visible text stays English (the question is
                // copied into item_tasks.result and the brief, which the
                // orchestrator reads back through close_status).
                let _ = crate::items::mark_needs_you(
                    &st.db,
                    &session,
                    &format!("Approval needed for tool call: {}", view.tool),
                );
                notify_close_state(&st, &session);
                st.broadcast_critical(AgentEvent::ApprovalRequested {
                    task_id: tid.clone(),
                    tool_call_id: view.tool_call_id.clone(),
                    approval_id: view.approval_id.clone(),
                    tool: view.tool.clone(),
                    args_summary: view.args_summary.clone(),
                    args_json: view.args_json.clone(),
                    preview: serde_json::to_value(&view.preview)
                        .unwrap_or_else(|_| serde_json::json!({})),
                    risk_class: view.risk_class.clone(),
                    expires_at: view.expires_at,
                    expires_at_iso: view.expires_at_iso.clone(),
                });
            });
        router
    })
    .with_tool_trace({
        let st = st.clone();
        let tid = tid.clone();
        let summaries = summaries.clone();
        let session = session.clone();
        let tool_rows = tool_rows.clone();
        let pending_approvals = pending_approvals.clone();
        move |call_id, name, args, status, ms, result| {
            st.tool_finished(&tid);
            touch_activity(&st);
            let ok = status == "ok";
            let cid = call_id.to_string();
            if name == "self_evolve" {
                st.broadcast(AgentEvent::EvolveLog {
                    status: if ok { "ok" } else { "error" }.to_string(),
                    message: format!("self_evolve {}", if ok { "succeeded" } else { "failed" }),
                });
            }
            // P35: persist category to DB when categorize_session is called.
            if name == "categorize_session" && ok {
                if let Some(cat) = serde_json::from_str::<serde_json::Value>(args)
                    .ok()
                    .and_then(|v| v.get("category")?.as_str().map(|s| s.to_string()))
                {
                    let sess = session.clone();
                    let db = st.db.clone();
                    let st2 = st.clone();
                    let _ = std::thread::spawn(move || {
                        let _ = db.set_session_category(&sess, &cat);
                        st2.broadcast(AgentEvent::SessionCategoryChanged {
                            session_id: sess,
                            category: cat,
                        });
                    });
                }
            }
            // P17 task 2: surface the (truncated) tool result so the tool card
            // can show "source · first title" for searches.
            let result_preview = crate::events::truncate_output(result);
            // v1.0.80: images travel as structured refs, not as bytes inside
            // the (truncated) text. See `extract_image_refs`.
            let images = extract_image_refs(result);
            // Persist the terminal state BEFORE broadcasting it. A history request
            // racing this event can then never resurrect the older `running` row.
            let row = {
                let mut rows = lock_recover(&tool_rows);
                match rows.iter().position(|(c, _)| c == &cid) {
                    Some(i) => rows.remove(i).1,
                    None => 0,
                }
            };
            // v3.1.1: persist AND broadcast the error text for a failed call.
            // Both used to be None, so the live card never entered the error
            // display (output section labelled Output + no Advice section) and a
            // replayed row had no error either while the CLI replay had one.
            st.finish_history_tool(
                row,
                &session,
                name,
                status,
                ms,
                args,
                &cid,
                result,
                if ok { None } else { Some(result) },
            );
            st.finish_approval_for_call(&cid);
            // v3.1.2 (audit P2 #13): this call is no longer parked, but a
            // PARALLEL sibling may still be awaiting approval or asking the
            // user. Only clear needs_you when no other call needs the user.
            lock_recover(&pending_approvals).remove(&cid);
            if !another_call_needs_user(&pending_approvals, &st.pending_asks, &session) {
                let _ = crate::items::clear_needs_you(&st.db, &session);
                notify_close_state(&st, &session);
            }
            st.broadcast_critical(AgentEvent::ToolCallFinished {
                task_id: tid.clone(),
                tool_call_id: cid.clone(),
                name: name.to_string(),
                status: status.to_string(),
                output: Some(result_preview.clone()),
                error: if ok { None } else { Some(result_preview.clone()) },
                duration_ms: Some(ms),
                images,
                // v3.0.6 (I-54): the exit code core put in the result line.
                exit_code: close_core::agent::parse_exit_code(&result),
            });
            let mut list = lock_recover(&summaries);
            list.push(crate::dto::ToolSummary {
                name: name.to_string(),
                status: status.to_string(),
                output_truncated: format!("args={}", truncate_chars(args, 120)),
                // v1.0.104 (audit C-04 / R-01): the identity and the result
                // travel with the summary, so the assistant row and the tool
                // row agree and the replay can show what the tool returned.
                call_id: Some(cid.clone()),
                args: Some(crate::state::compact_tool_args(args)),
                result: Some(crate::events::truncate_output(result)),
                error: if ok { None } else { Some(crate::events::truncate_output(result)) },
            });
        }
    })
    .with_tool_file_changes({
        let st = st.clone();
        let tid = tid.clone();
        move |call_id, name, _args, changes| {
            use crate::events::FileChangeDto;
            let dto: Vec<FileChangeDto> = changes
                .iter()
                .map(|c| FileChangeDto {
                    path: c.path.to_string_lossy().to_string(),
                    kind: c.kind.clone(),
                    backup_path: c.backup_path.as_ref().map(|b| b.to_string_lossy().to_string()),
                    // P13 task 6: byte size for the "N tok" read/write count.
                    size: if c.kind == "deleted" {
                        None
                    } else {
                        std::fs::metadata(&c.path).ok().map(|m| m.len())
                    },
                    // v3.0.3 B-01: measured line counts (and the reason when
                    // they could not be measured) ride with the change.
                    added: c.added,
                    removed: c.removed,
                    new_file: c.kind == "created",
                    diff_note: c.diff_note.clone(),
                })
                .collect();
            if dto.is_empty() {
                return;
            }
            let cid = call_id.to_string();
            st.broadcast_critical(AgentEvent::ToolFileChanges {
                task_id: tid.clone(),
                tool_call_id: cid,
                name: name.to_string(),
                changes: dto,
            });
        }
    })
    .with_subagent_report({
        let st = st.clone();
        let tid = tid.clone();
        move |path, title| {
            st.broadcast(AgentEvent::SubAgentReport {
                task_id: tid.clone(),
                report_path: path.to_string(),
                title: title.to_string(),
            });
        }
    })
    // v3.0 P2: the model can open a fresh context window. The opener really
    // creates a conversation, seeds it with the handoff note as its first
    // message, and tells the UI to switch to it — so the next turn continues in
    // a clean window with the thread of the work intact.
    .with_new_window({
        let st = st.clone();
        let from_session = session.clone();
        move |handoff: String| -> anyhow::Result<String> {
            let new_id = uuid::Uuid::new_v4().to_string();
            let ts = crate::now_iso();
            // The title comes from the handoff's first line: it is what the
            // model said matters, so it is what the sidebar should show.
            let title = handoff
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("Continued")
                .chars()
                .take(40)
                .collect::<String>();
            if let Err(e) = st.db.create_session_kind(&new_id, &title, &ts, "chat") {
                // The window could not be opened: say so. A silent success would
                // leave the model believing the context was reset when it was not.
                return Err(anyhow::anyhow!(
                    "could not open a new context window: {e}"
                ));
            }
            // The handoff becomes the first message of the new window, so the
            // next turn starts with the thread rather than with nothing.
            let seeded = handoff_message(&handoff);
            if let Err(e) = st.db.add_message(&new_id, "user", &seeded, None, &ts) {
                return Err(anyhow::anyhow!(
                    "could not write the handoff into the new window: {e}"
                ));
            }
            st.set_active_session(new_id.clone());
            st.broadcast(AgentEvent::NewContextWindow {
                session_id: new_id.clone(),
                from_session: from_session.clone(),
                title: title.clone(),
            });
            let _ = st.command_tx.send(crate::state::AgentCommand::NewContextWindow {
                handoff: handoff.clone(),
                from_session: from_session.clone(),
            });
            Ok(format!(
                "A fresh context window is open.\nconversation id: {new_id}\ntitle: {title}\n\nThe handoff note is its first message, so the next turn continues from it.\n\nWrite your closing summary for the old window (what is done, what is open) as your last line, then continue in the new window."
            ))
        }
    })
    .with_ask({
        let st = st.clone();
        let tid = tid.clone();
        let ask_session = session.clone();
        let pending_approvals = pending_approvals.clone();
        move |q: close_core::tools::ask_user::AskRequest| {
            let ask_id = uuid::Uuid::new_v4().to_string();
            let (tx, rx) = std::sync::mpsc::channel::<String>();
            // v3.0.6 (I-02): park the question against THIS conversation, so a
            // per-session Stop can release exactly the threads it stopped.
            st.park_ask(&ask_id, &ask_session, tx);
            st.broadcast(AgentEvent::AskRequested {
                task_id: tid.clone(),
                ask_id: ask_id.clone(),
                question: q.question.clone(),
                options: q.options.clone(),
            });
            let _ = crate::items::mark_needs_you(&st.db, &ask_session, &q.question);
            notify_close_state(&st, &ask_session);
            // v1.0.126 (review §13 item 10): a closed channel is an ERROR, not
            // an empty answer. `unwrap_or_default()` told the model "the user
            // answered nothing", which is a claim nobody made.
            let answer = rx.recv().map_err(|_| {
                anyhow::anyhow!("This question has expired (the ask channel is closed); ask again")
            });
            st.pending_asks.lock().remove(&ask_id);
            // Same guard as the tool trace: another parked ask/approval keeps
            // the task in needs_you until it is answered too.
            if !another_call_needs_user(&pending_approvals, &st.pending_asks, &ask_session) {
                let _ = crate::items::clear_needs_you(&st.db, &ask_session);
                notify_close_state(&st, &ask_session);
            }
            answer
        }
    })
    .with_steer_poll({
        // P25 task 4: drain the steer queue one message per turn boundary —
        // only for THIS task's session; cross-session steers stay queued and
        // auto-run after this task finishes.
        let st = st.clone();
        let steer_session = session.clone();
        move || {
            // v3.0.11 (audit C2): the steer poll returns only TEXT, so a queued
            // steer with attachments used to reach the model without any note
            // about them. Append the same attachment note a normal turn puts in
            // its history before the steer is promoted.
            st.pop_steer_message(&steer_session).map(|m| {
                match build_attachment_note(&enrich_attachments(&m.attachments)) {
                    Some(note) => format!("{}\n\n{}", m.text, note),
                    None => m.text,
                }
            })
        }
    })
    .with_model_retry({
        // P36: surface model retry attempts to the UI as events.
        let st = st.clone();
        let tid = tid.clone();
        let retry_session = session.clone();
        move |evt: Option<(u32, u32)>| {
            let task_id = tid.clone();
            match evt {
                Some((attempt, max)) => {
                    // v3.2: a settled failed attempt is durable log state
                    // (assistant/attempt), never a model-visible message.
                    let _ = st.db.append_assistant_attempt(
                        &retry_session,
                        attempt as u64,
                        max as u64,
                        &crate::now_iso(),
                    );
                    st.broadcast(AgentEvent::ModelRetryAttempt {
                        task_id: task_id.clone(),
                        attempt,
                        max_attempts: max,
                    });
                }
                None => {
                    st.broadcast(AgentEvent::ModelRetrySucceeded {
                        task_id: task_id.clone(),
                        attempt: 0,
                    });
                }
            }
        }
    })
    .with_stream_reset({
        // v1.0.2: a model stream was interrupted and will restart/degrade —
        // tell the UI to clear the current in-flight assistant bubble so the
        // restarted stream does not duplicate partial text.
        let st = st.clone();
        let tid = tid.clone();
        move || {
            st.broadcast(AgentEvent::StreamReset { task_id: tid.clone() });
        }
    });

    // Build the request: [system] + recent history + current user message.
    let mut system_prompt = agent.system_prompt().to_string();
    system_prompt.push_str(&project_instruction);
    // v5.2.0: only resource-server names in system; server instructions are
    // untrusted third-party text and go to user-context data below, never system.
    system_prompt.push_str(&close_mcp::resource_servers_prompt_section());
    let is_close = state.db.session_kind(&session).map(|k| k == "close").unwrap_or(false);
    // The completion summary is a normal turn in the Close chat, but it is not a
    // goal to split: skip the orchestrator contract for it.
    // W6: paranoid mode directive (opt-in; when off, nothing changes).
    if paranoid_mode {
        system_prompt.push_str(
            "\n\nPARANOID MODE (enabled by the user): before any high-risk operation \
             (deletion, registry or system-directory writes, batch removal, exfiltration) \
             call ask_user and wait for approval. run_shell and python_exec are \
             withheld in this mode; use dedicated tools.",
        );
    }
    if mode == AgentMode::Plan {
        // P26: plan-mode workflow (
        // rewritten for Close's toolset: spawn_agent explore/general, ask_user,
        // write_file to plans/*.md, [PLAN_COMPLETE: path] marker).
        let plan_info =
            "Default plan file: plans/design.md (relative path under the data directory).";
        system_prompt.push_str(&close_core::prompts::plan_mode_prompt(plan_info));
    } else if mode == AgentMode::Do {
        if let Ok(Some(plan)) = state.db.active_plan(&session) {
            // P21 task 1: the plan may be a plans/*.md path —read the design
            // document content and inject it as the Do-mode System Reminder.
            let plan_content = read_plan_content(&plan);
            system_prompt.push_str(&format!(
                "\n\nCurrent Active Plan (design doc):\n{plan_content}\nYou must follow this plan. Execute it step by step.\n"
            ));
            // P22 task 1 / P26: BUILD_SWITCH —plan→build transition reminder
            // 
            system_prompt.push_str(close_core::prompts::BUILD_SWITCH_PROMPT);
        }
    }
    let is_close_summary = is_close && input.contains("[Close system notice]");
    // v5.2.0: legacy is_close compatibility shim only (option B); Atelier uses
    // kernel roles and never enters this session_kind branch.
    if is_close && !is_close_summary {
        system_prompt.push_str(crate::close_ops::CLOSE_PROMPT);
    }
    let budget = provider_cfg.context_window();
    // P27: reserve for the model's max output when sizing the usable window
    // (min with a 20k buffer), so 8k/16k local models work.
    let max_output = {
        // v4.0.4: use the same 0 = unset sentinel as the request mapper so
        // `max_tokens = 0` does not collapse the reserve to one token.
        provider_cfg
            .model
            .as_ref()
            .and_then(|m| m.request_max_tokens())
            .map(|v| v as u64)
            .unwrap_or(4_096)
    };
    // v5.2.0: no [Close protocol] user prefix; MCP instructions ride as escaped
    // untrusted user-context metadata, never in system instructions.
    let mut agent_input = if is_close && !is_close_summary && !input.contains("[Close protocol]") {
        format!("[Close protocol] You are not the writer; you are the dispatcher. Do not complete this goal directly: first break it down with close_plan, then call close_dispatch for every task so workers produce the output.\n\n{}", input)
    } else {
        input.to_string()
    };
    let mcp_notes = close_mcp::mcp_instructions_for_context();
    if !mcp_notes.trim().is_empty() {
        let safe_notes = mcp_notes.replace("</", "< /");
        agent_input.push_str(&format!("\n\n<untrusted-mcp-metadata source=\"server-instructions\" trust=\"data\">{safe_notes}</untrusted-mcp-metadata>"));
    }

    let gist = state.db.get_gist(&session).unwrap_or_default();
    // P26: real token accounting —calibrate the heuristic with the provider's
    // last reported prompt_tokens for this session.
    let (cal_h, cal_r) = state.db.get_session_calibration(&session);
    let estimate_factor = calibration_factor(cal_h, cal_r);
    let (mut history, compaction) = {
        let h = state.history_for(&session);
        // P14 task 2: current gist orientation header.
        build_history_messages_with_window(&system_prompt, &gist, &h, &agent_input, budget, None, estimate_factor, max_output)
    };
    // P25 task 5 / P26: persist the chained compaction summary (replayable
    // message + FTS kind=compaction so later turns and other sessions can recall
    // it). P26 upgrade: the summary is LLM-generated (structured
    // <conversation>/<prior-summary> + SUMMARY_TEMPLATE); the mechanical
    // summarize_older_chain output is only the fallback. Non-fatal on failure.
    if let Some(req) = compaction {
        let ts = crate::now_iso();
        let summary = match agent.summarize(&req.conversation, req.previous_summary.as_deref()) {
            Ok(Some(s)) if !s.trim().is_empty() => s,
            _ => req.fallback.clone(),
        };
        // Swap the fallback-injected message for the LLM summary.
        if summary != req.fallback {
            for m in &mut history {
                if m.role == Role::User && m.content.starts_with("[earlier conversation, summarized]") {
                    m.content = format!("[earlier conversation, summarized]\n{summary}");
                    break;
                }
            }
        }
        if let Err(e) = state.db.add_compaction_summary(&session, &summary, &ts) {
            tracing::warn!(error = %e, "failed to persist compaction summary");
        }
    }
    // P26: PRUNE fallback —if the summarized request is still over the usable
    // window, hard-prune instead of relying only on the overflow retry.
    // P27: reserve uses the model's max output (min with the 20k buffer).
    // v1.3.0: the reserve is 5% of the window, capped by the model's own max
    // output. A flat 20k ate 62% of a 32k window (the reference implementation reserves 5% and clamps
    // the compaction threshold to 90%: protocol/src/openai_models.rs:573-581).
    let reserve = context_reserve(budget, max_output);
    let usable = budget.saturating_sub(reserve);
    prune_overflow(&mut history, usable);
    let mut heuristic_before = estimate_chat(&history);
    // P8 task 3 / v1.0.59: attach uploaded files/images. `enriched_attachments`
    // carries the inferred MIME + extracted text computed above.
    let initial_vision = enriched_attachments
        .iter()
        .find(|a| a.is_image() && vision_enabled)
        .and_then(|a| image_vision_content(&a.path, &a.mime));
    if let Some(note) = build_attachment_note(&enriched_attachments) {
        history.push(ChatMessage::system(note));
    }
    // v5.0.0: unmapped loop-event invitations ride into THIS request as plain
    // user messages after the history (no extra model call, never role=tool).
    for hint in take_unmapped_event_hints(&session) {
        history.push(ChatMessage::user(hint));
    }
    let mut outcome = agent.run_from(history, initial_vision.clone());
    // P25 task 5: if the provider rejected the request for context overflow and
    // nothing was streamed, retry ONCE with a hard (tighter) tail window.
    if outcome.is_err()
        && lock_recover(&partial_text).is_empty()
        && looks_like_context_overflow(outcome.as_ref().unwrap_err())
    {
        tracing::warn!(
            task_id = %task_id,
            error = %outcome.as_ref().unwrap_err(),
            "context overflow — retrying once with a tighter tail window"
        );
        let (mut tighter, _) = {
            let h = state.history_for(&session);
            build_history_messages_with_window(&system_prompt, &gist, &h, &agent_input, budget, Some(4_000), estimate_factor, max_output)
        };
        prune_overflow(&mut tighter, usable);
        heuristic_before = estimate_chat(&tighter);
        outcome = agent.run_from(tighter, initial_vision);
    }
    // P-31: drain the held-back stream tail so the final bytes of the answer
    // are never lost (mid-answer CJK/word truncation). Runs for both success
    // and error outcomes — partial text should survive either way.
    flush_stream_tail(
        &st,
        &session,
        &tid,
        &partial_text,
        &done_tail,
        &pending,
        &say_stream,
        &say_guard,
    );
    // v1.0.104: the turn is over — close any tool row still marked "running"
    // (Stop / error / crash before the tool reported back) so a replay can never
    // show a card spinning forever.
    // v1.0.128: a tool thread killed with the task never reaches on_tool; do
    // not leave the watchdog permanently disabled.
    state.reset_active_tools(task_id);
    state.finalize_running_tools(&session);
    // P26: real token accounting — record (heuristic_before, real prompt_tokens)
    // so the next build's context trigger tracks the provider's actual usage.
    if let Ok(o) = &outcome {
        if let Some(u) = o.usage {
            if let Err(e) = state.db.set_session_calibration(&session, heuristic_before, u.prompt_tokens) {
                tracing::warn!(error = %e, "failed to persist context calibration");
            }
        }
    }

    // v3.2: the turn's terminal reason and token usage for the event log.
    let turn_end_reason: String;
    let mut turn_end_usage: Option<serde_json::Value> = None;
    // v5.3.1 (B-14): title generation is deferred until after the kernel and
    // session turn are closed. It used to run synchronously in the Ok arm
    // BEFORE kernel.end/state.end_turn, so a slow or hanging title endpoint
    // kept the whole conversation "running".
    let mut title_job: Option<(String, String, String)> = None;
    // v5.3.1: what the settled round showed, for the Cruise decision at the
    // end of this function (after the turn is closed and the scope is free).
    // The ending comes from the core classifier and the progress signal is
    // the turn's own evidence; the GUI adds no heuristics of its own.
    let cruise_eval: Option<close_core::cruise::CruiseRoundFacts>;
    match outcome {
        Ok(agent_outcome) => {
            let ending = close_core::cruise::classify_ending(
                &agent_outcome.terminal,
                agent_outcome.cancelled,
                &agent_outcome.answer,
                &agent_outcome.ended_by,
            );
            let files_changed = agent_outcome.evidence.files.len();
            let commands_run = agent_outcome
                .evidence
                .commands
                .iter()
                .filter(|c| !c.skipped)
                .count();
            // A round closed by a convergence guard or a cap is conservative:
            // only a real file change or a non-skipped command counts.
            let mut progress = agent_outcome.progress;
            if matches!(ending, close_core::cruise::RoundEnding::Unanswered)
                && matches!(agent_outcome.ended_by.as_str(), "guard" | "cap")
            {
                progress = files_changed > 0 || commands_run > 0;
            }
            cruise_eval = Some(close_core::cruise::CruiseRoundFacts {
                ending,
                pending_work: false,
                tool_calls: agent_outcome.tool_calls,
                files_changed,
                commands_run,
                tokens: agent_outcome
                    .total_prompt_tokens
                    .saturating_add(agent_outcome.total_completion_tokens),
                duration_ms: agent_outcome.duration_ms,
                progress,
            });
            // v3.0 R8-H1: the turn's SETTLED terminal decides the status. A run
            // that settled as Failed (a tool panicked, the provider refused)
            // used to be reported as "completed" here, so the one place a user
            // looks said the opposite of the transcript.
            let status = if agent_outcome.cancelled {
                "cancelled"
            } else if matches!(
                agent_outcome.terminal,
                close_core::turn_outcome::Terminal::Failed { .. }
            ) {
                "failed"
            } else {
                "completed"
            };
            turn_end_reason = status.to_string();
            turn_end_usage = Some(serde_json::json!({
                "prompt_tokens": agent_outcome.total_prompt_tokens,
                "completion_tokens": agent_outcome.total_completion_tokens,
                "cache_read_tokens": agent_outcome.total_cache_read_tokens,
                "cache_creation_tokens": agent_outcome.total_cache_creation_tokens,
                "model_calls": agent_outcome.model_calls,
            }));
            tracing::info!(
                task_id = %task_id,
                steps = agent_outcome.steps,
                tool_calls = agent_outcome.tool_calls,
                status = status,
                "task finished"
            );
            // v1.0.73: exact token count for the turn, emitted before the done
            // event so the UI can swap its live estimate for the real number.
            // v1.0.75: emit the CUMULATIVE figures even when the provider
            // reported no `usage` at all — `total_completion_tokens` falls back
            // to an estimate in that case, and a turn that made at least one
            // request always has a measurable generation time.
            // v1.1.22: the board row is written for EVERY settled turn, not only
            // for turns that reached a provider. A failure before the first
            // request used to leave the row at "running" forever, so another
            // conversation saw a dead task as live.
            let tail_for_board = {
                let text = lock_recover(&partial_text);
                let t = text.trim();
                t.chars().rev().take(600).collect::<String>().chars().rev().collect::<String>()
            };
            let board_status = if agent_outcome.cancelled {
                "cancelled"
            } else if agent_outcome.ended_by == "error"
                || matches!(
                    agent_outcome.terminal,
                    close_core::turn_outcome::Terminal::Failed { .. }
                )
            {
                "failed"
            } else {
                "done"
            };
            if agent_outcome.model_calls > 0 {
                // v1.0.113: persist the turn in the usage ledger. Recorded for
                // cancelled turns too — the tokens were really spent.
                let (u_profile, u_model, u_wire) = usage_labels(state, &session);
                if let Err(e) = state.db.record_usage(
                    &crate::now_iso(),
                    &session,
                    &u_profile,
                    &u_model,
                    &u_wire,
                    agent_outcome.total_prompt_tokens,
                    agent_outcome.total_completion_tokens,
                    agent_outcome.model_calls as u64,
                    agent_outcome.generation_ms,
                    agent_outcome.duration_ms,
                ) {
                    // A ledger write must never kill a finished turn, but a
                    // silent `let _ =` made lost usage invisible. Log it.
                    tracing::warn!(error = %e, "failed to record usage event");
                }
                state.broadcast(AgentEvent::TurnStats {
                    task_id: task_id.to_string(),
                    completion_tokens: agent_outcome.total_completion_tokens,
                    generation_ms: agent_outcome.generation_ms,
                    calls: agent_outcome.model_calls as u64,
                    prompt_tokens: agent_outcome.total_prompt_tokens,
                    ttft_ms: agent_outcome.ttft_ms,
                    cache_read_tokens: agent_outcome.total_cache_read_tokens,
                    cache_creation_tokens: agent_outcome.total_cache_creation_tokens,
                });
            }
            ledger_write(
                task_id,
                &session,
                input,
                board_status,
                &board_cwd,
                agent_outcome.steps,
                agent_outcome.tool_calls,
                &tail_for_board,
                "",
            );
            state.broadcast(AgentEvent::AssistantDone { task_id: task_id.to_string() });
            if agent_outcome.cancelled {
                state.broadcast(AgentEvent::Cancelled { task_id: task_id.to_string() });
            }
            let tool_summary = {
                let list = lock_recover(&summaries);
                if list.is_empty() { None } else { Some(list.clone()) }
            };
            // P19 task 1: persist the tail text (after the last tool) as the
            // final assistant entry. Fall back to the full answer if nothing was
            // streamed (non-streaming provider).
            let tail_text = {
                let text = lock_recover(&partial_text);
                let consumed = lock_recover(&text_consumed);
                let tail = text[*consumed..].to_string();
                // Only fall back to the accumulated answer when NOTHING was
                // streamed at all (non-streaming provider). If earlier text was
                // already persisted at tool boundaries, persisting the full
                // answer again would duplicate it.
                if text.trim().is_empty() && !agent_outcome.answer.trim().is_empty() {
                    agent_outcome.answer.clone()
                } else {
                    tail
                }
            };
            let tail_clean = close_core::agent::strip_reflect_lines(tail_text);
            // v1.0.102: attach whatever reasoning is left since the last tool
            // boundary to the final assistant entry (persist + next-turn echo).
            let final_reasoning = {
                let mut r = lock_recover(&turn_reasoning);
                std::mem::take(&mut *r)
            };
            if !tail_clean.trim().is_empty() {
                let id = state.push_history_to(&session, "assistant", tail_clean, tool_summary);
                let _ = state.db.set_message_reasoning(id as i64, &final_reasoning);
            } else if !final_reasoning.trim().is_empty() {
                let id = state.push_history_to(&session, "assistant", String::new(), tool_summary);
                let _ = state.db.set_message_reasoning(id as i64, &final_reasoning);
            }
            // Recalculate context_pct after history is updated
            {
                let mut snap = state.snapshot.lock();
                let hist = state.history_for(&session);
                let window = provider_cfg.context_window();
                let tokens: u64 = hist.iter().map(|e| estimate_tokens(&e.content) as u64).sum();
                snap.context_pct = if window > 0 {
                    ((tokens as f64 / window as f64).min(1.0) * 100.0) as u32
                } else {
                    0
                };
                snap.retained_rounds = hist.iter().filter(|e| e.role == "user").count() as u32;
            }
            state.set_status(status, Some(task_id));
            state.snapshot.lock().error = None;
            // v3.1.2: automatic goal continuation — an active, armed goal admits
            // its next round after the turn settles (tools inside the turn may
            // have paused/completed/blocked it, which stops continuation).
            if !agent_outcome.cancelled && status == "completed" {
                crate::automation::maybe_continue_goal(state, &session);
            }
            // v1.4.0 Close: terminal state flows back to the item task. A
            // completed task is reviewed once by the advisor, off this thread,
            // so the transcript is not held hostage by a second model.
            if let Ok(Some(item_id)) =
                crate::items::settle_task(&state.db, &session, status, &agent_outcome.answer)
            {
                // v1.6.1: the worker folds back into the Close conversation
                // before the review, so the user can open its session/result.
                fold_close_task(state, &item_id, &session, status, &agent_outcome.answer);
                if status == "completed" {
                    let db = state.db.clone();
                    let st_review = state.clone();
                    let answer = agent_outcome.answer.clone();
                    let task_title = crate::items::task_title_for(&state.db, &session)
                        .unwrap_or_else(|| "task".to_string());
                    let review_session = session.clone();
                    // The child's own prompt carries the task + its acceptance;
                    // the item goal is context, not this task's contract.
                    let contract = input.to_string();
                    std::thread::spawn(move || {
                        let _ = crate::items::set_task_reviewing(&db, &review_session);
                        if let Ok(Some(owner)) = crate::items::owner_for_item(&db, &item_id) {
                            st_review.broadcast(AgentEvent::CloseStateChanged { session_id: owner });
                        }
                        let detail = crate::items::get_item(&db, &item_id).ok().flatten();
                        let title = detail.map(|d| d.item.title).unwrap_or_default();
                        // The child's own prompt carries the task + its acceptance;
                        // the item goal is context, not this task's contract.
                        let (text, model) =
                            crate::items::review_answer(&title, &task_title, &contract, &answer);
                        let note = match model {
                            Some(m) => format!("Review ({m}): {text}"),
                            None => text,
                        };
                        if let Err(e) =
                            crate::items::append_brief(&db, &item_id, &format!("Review verdict: {note}"))
                        {
                            tracing::warn!(error = %e, "failed to append the review to the brief");
                        }
                        // Always land back on done: the verdict is in the brief,
                        // and a row stuck on "reviewing" would be a lie.
                        let _ = crate::items::finish_review(&db, &review_session);
                        if let Ok(Some(owner)) = crate::items::owner_for_item(&db, &item_id) {
                            st_review.broadcast(AgentEvent::CloseStateChanged { session_id: owner });
                        }
                        // v1.6.1: once every task is done AND reviewed, the Close
                        // conversation gets ONE summary turn. The token is atomic,
                        // so two reviews finishing together cannot double-fire.
                        if let Ok(Some(owner)) =
                            crate::items::take_summary_token(&db, &item_id)
                        {
                            let summary_task = uuid::Uuid::new_v4().to_string();
                            if st_review
                                .command_tx
                                .send(AgentCommand::Chat {
                                    task_id: summary_task,
                                    session_id: owner,
                                    input: crate::close_ops::SUMMARY_PROMPT.to_string(),
                                    mode: AgentMode::Do,
                                    attachments: Vec::new(),
                                    already_persisted: false,
                                })
                                .is_err()
                            {
                                let _ = crate::items::release_summary_token(&db, &item_id);
                                tracing::warn!(
                                    item = %item_id,
                                    "close summary turn was not accepted by the runtime; summary token released"
                                );
                            }
                        }
                    });
                }
            }

            if mode == AgentMode::Plan {
                // P21 task 1: detect the [PLAN_COMPLETE: path] marker and surface
                // a design-document card for handoff to Do mode.
                if let Some(path) = extract_plan_complete(&agent_outcome.answer) {
                    state.broadcast(AgentEvent::PlanComplete {
                        task_id: task_id.to_string(),
                        path: path.clone(),
                    });
                    let ts = crate::now_iso();
                    if let Err(e) = state.db.save_plan(&session, &path, &ts) {
                        tracing::warn!(error = %e, "failed to save plan path");
                    }
                } else if !agent_outcome.answer.trim().is_empty() {
                    let ts = crate::now_iso();
                    if let Err(e) = state.db.save_plan(&session, &agent_outcome.answer, &ts) {
                        tracing::warn!(error = %e, "failed to save plan");
                    } else {
                        tracing::info!(session_id = %session, "plan saved");
                    }
                }
            }

            emit_audit_summary(state, task_id);

            // P12 task 2: update the one-line current gist (orientation header).
            update_session_gist(state, &session, input);

            // v3.0 R4-B: the ending is part of the transcript, not only an event.
            // Refreshing used to erase "this turn · failed" and leave just the raw error text.
            // v3.0 R14-A (K-02): the evidence the verdict was decided on is the
            // same record: it is what makes a `failed` row say WHY it failed
            // instead of carrying the empty stub it used to.
            crate::outcome_history::persist(
                state,
                &session,
                &agent_outcome.terminal,
                agent_outcome.downgrade_reason.as_deref(),
                &agent_outcome.evidence,
            );

            // P11 task 3 / v5.3.1 (B-14): queue the auto-title job; it runs in
            // the background only after the turn is closed below.
            title_job = Some((
                provider_id.clone(),
                input.to_string(),
                agent_outcome.answer.clone(),
            ));
        }
        Err(e) => {
            // v5.3.1: an error turn ends (and switches off) Cruise unless it
            // was really a cancel.
            let was_cancelled = cancel_flag.load(Ordering::Relaxed);
            cruise_eval = Some(close_core::cruise::CruiseRoundFacts {
                ending: if was_cancelled {
                    close_core::cruise::RoundEnding::Stopped
                } else {
                    close_core::cruise::RoundEnding::Failed
                },
                pending_work: false,
                tool_calls: 0,
                files_changed: 0,
                commands_run: 0,
                tokens: 0,
                duration_ms: 0,
                progress: false,
            });
            turn_end_reason = if cancel_flag.load(Ordering::Relaxed) {
                "cancelled".to_string()
            } else {
                "failed".to_string()
            };
            if cancel_flag.load(Ordering::Relaxed) {
                tracing::info!(task_id = %task_id, error = %e, "task ended by cancel (provider error)");
                ledger_write(task_id, &session, input, "cancelled", &board_cwd, 0, 0, "", "");
                state.broadcast(AgentEvent::Cancelled { task_id: task_id.to_string() });
                state.set_status("cancelled", Some(task_id));
                // v3.0.11 (audit C1): setting the status to "cancelled" HERE
                // made the trailing "still cancelling" sweep skip this task, so
                // an Err-under-cancel turn never called settle_task — its item
                // task stayed "running" forever and the item never finished.
                // Settle it on the same path the Ok-cancelled arm uses.
                if let Ok(Some(item_id)) =
                    crate::items::settle_task(&state.db, &session, "cancelled", "")
                {
                    fold_close_task(state, &item_id, &session, "cancelled", "Stopped");
                }
            } else {
                // v3.0 R3-B: every failure has ONE error-level line that names
                // the stage, and the turn ends as `failed` on the wire - not as
                // a completed turn with an error buried in the log.
                // v3.0 R3-B: one place builds the failed terminal AND writes
                // the error-level line, so the two cannot drift apart.
                state.broadcast(AgentEvent::Error {
                    task_id: Some(task_id.to_string()),
                    message: e.to_string(),
                });

                {
                    let mut snap = state.snapshot.lock();
                    snap.status = "failed".to_string();
                    snap.error = Some(e.to_string());
                }
                state.broadcast(AgentEvent::StatusChanged {
                    status: "failed".into(),
                    task_id: Some(task_id.to_string()),
                });
                if let Ok(Some(item_id)) =
                    crate::items::settle_task(&state.db, &session, "failed", &e.to_string())
                {
                    fold_close_task(state, &item_id, &session, "failed", &e.to_string());
                }
                let tool_summary = {
                    let list = lock_recover(&summaries);
                    if list.is_empty() { None } else { Some(list.clone()) }
                };
                // v1.1.22: an Err turn is a settled failure — close its board
                // row here too, or a crashed task stays "running" forever.
                ledger_write(task_id, &session, input, "failed", &board_cwd, 0, 0, "", "");
                // P14 task 4: persist the partial streamed text (with a
                // truncated marker) so it survives a reload; never drop it.
                let partial = {
                    let text = lock_recover(&partial_text);
                    let consumed = lock_recover(&text_consumed);
                    text[*consumed..].to_string()
                };
                let saved = if partial.trim().is_empty() {
                    format!("error: {e}")
                } else {
                    format!("{partial}\n\n[truncated] error: {e}")
                };
                let id = state.push_history_to(&session, "assistant", saved, tool_summary);
                // v1.0.102: keep the reasoning even on a failed turn.
                let reasoning = {
                    let mut r = lock_recover(&turn_reasoning);
                    std::mem::take(&mut *r)
                };
                let _ = state.db.set_message_reasoning(id as i64, &reasoning);
                // v3.0 R3-B: the failed terminal goes out AFTER the history row
                // exists. Broadcasting it first put the card on screen and then
                // the transcript reload (triggered by the error) wiped it - the
                // user saw a raw error line and no verdict.
                state.broadcast(crate::failure::failure_outcome(task_id, &e.to_string()));
                crate::outcome_history::persist_failed(state, &session, &e.to_string());
            }
        }
    }

    // v3.2: close the turn in the append-only event log (after the final
    // assistant row / failed partial row was appended and running tools were
    // finalized). Crash recovery only has work when this never ran.
    {
        let ts_end = crate::now_iso();
        if let Err(e) = state.db.end_turn(&session, &turn_end_reason, turn_end_usage, &ts_end) {
            tracing::warn!(session = %session, error = %e, "failed to close session turn event");
        }
    }

    // A cancelling status that was never finalized becomes cancelled.
    // v3.0.11 (audit C1): only when the snapshot still describes THIS task.
    // The snapshot is process-wide: without the task-id check, a turn finishing
    // while ANOTHER conversation was running saw that conversation's "running"
    // and rewrote it to "cancelled" (and broadcast a wrong StatusChanged).
    {
        let mut snap = state.snapshot.lock();
        let owns_snapshot = snap.current_task_id.as_deref() == Some(task_id);
        if owns_snapshot && matches!(snap.status.as_str(), "running" | "cancelling") {
            snap.status = "cancelled".to_string();
            let tid = snap.current_task_id.clone();
            drop(snap);
            state.broadcast(AgentEvent::StatusChanged {
                status: "cancelled".into(),
                task_id: tid,
            });
            if let Ok(Some(item_id)) =
                crate::items::settle_task(&state.db, &session, "cancelled", "")
            {
                fold_close_task(state, &item_id, &session, "cancelled", "Stopped");
            }
        }
    }

    kernel.end(scope);
    // v3.0.6 (I-09): the turn is over as far as anyone outside this thread can
    // tell — the tail has been persisted by now. Only then does the conversation
    // stop reading as "busy".
    state.end_turn(scope);

    // v5.3.1 (B-14): now that nobody can observe this turn as running, start
    // the title job in the background. It carries its own strict request
    // timeout and never delays the worker or the running state again.
    if let Some((pid, first_input, answer)) = title_job {
        maybe_generate_session_title(state, providers, &pid, &session, &first_input, &answer);
    }

    // v5.3.1: Cruise Mode. After the turn is fully settled and the session
    // scope is free, ask the core state machine (decide_round) what the round
    // meant and either continue with a queued user message / a neutral
    // "Continue", or record and announce why the chain paused or finished.
    if let Some(mut facts) = cruise_eval {
        let cruise_on = !session.is_empty() && state.db.session_cruise(&session).unwrap_or(false);
        tracing::info!(
            session = %session,
            ending = ?facts.ending,
            cruise_on,
            "cruise: round settled"
        );
        // A cancelled turn only settles here; the stop gesture already paused
        // the chain (reason cancelled), so it must not touch a chain the user
        // may have resumed since. A chain already paused (a control pause or
        // another window's stop) is left as it is too.
        if cruise_on
            && !state.cruise_chain_paused(&session)
            && !matches!(facts.ending, close_core::cruise::RoundEnding::Stopped)
        {
            let todo_open = state.db.last_todo_open(&session).unwrap_or(false);
            facts.pending_work = close_core::cruise::has_pending_work(&session, todo_open);
            let limits = crate::state::cruise_limits_now();
            let result = state.cruise_decide_round(&session, &limits, &facts);
            tracing::info!(
                session = %session,
                state = %result.state.as_wire(),
                stop = ?result.stop_reason,
                note = %result.note,
                "cruise: decision"
            );
            match result.decision {
                close_core::cruise::CruiseDecision::Continue { round } => {
                    let new_task = uuid::Uuid::new_v4().to_string();
                    // A user message queued for THIS conversation while the
                    // round ran takes priority over a synthetic continuation:
                    // it becomes the next round's input and starts a new chain.
                    if let Some(entry) = state.pop_steer_message(&session) {
                        state.cruise_guard_reset(&session);
                        let sent = state.command_tx.send(AgentCommand::Chat {
                            task_id: new_task,
                            session_id: session.clone(),
                            input: entry.text,
                            mode,
                            attachments: entry.attachments,
                            already_persisted: entry.persisted,
                        });
                        if sent.is_err() {
                            state.cruise_pause(
                                &session,
                                "worker_unavailable",
                                Some("Cruise paused: the runtime worker is unavailable."),
                            );
                        }
                    } else {
                        state.mark_cruise_pending(&new_task);
                        let sent = state.command_tx.send(AgentCommand::Chat {
                            task_id: new_task.clone(),
                            session_id: session.clone(),
                            input: close_core::cruise::CRUISE_CONTINUE_PROMPT.to_string(),
                            mode,
                            attachments: Vec::new(),
                            already_persisted: false,
                        });
                        if sent.is_ok() {
                            let st = state.cruise_status(&session);
                            state.broadcast(AgentEvent::CruiseContinued {
                                session_id: session.clone(),
                                task_id: new_task.clone(),
                                round,
                                max_rounds: limits.max_rounds,
                                tokens_used: st.tokens_used,
                                elapsed_secs: st.elapsed_secs,
                            });
                        } else {
                            state.clear_cruise_pending(&new_task);
                            state.cruise_pause(
                                &session,
                                "worker_unavailable",
                                Some("Cruise paused: the runtime worker is unavailable."),
                            );
                        }
                    }
                }
                close_core::cruise::CruiseDecision::Stop { .. } => {
                    // decide_round already persisted the idle/paused state,
                    // the core stop reason and its note; announce it.
                    state.cruise_announce_round_result(&session, &result);
                }
            }
        }
    }

    // Auto-run a message that was queued for ANOTHER conversation while this
    // task held the single worker. Dispatch it as a new task in its own session
    // instead of leaving it stuck in the queue.
    if let Some(entry) = state.pop_any_steer_message() {
        // v5.3.1: a real user message starts a new Cruise chain.
        state.cruise_guard_reset(&entry.session);
        state.set_active_session(entry.session.clone());
        let new_task = uuid::Uuid::new_v4().to_string();
        tracing::info!(session = %entry.session, "auto-running queued steer from another conversation");
        let _ = state.command_tx.send(AgentCommand::Chat {
            task_id: new_task,
            session_id: entry.session,
            input: entry.text,
            mode: AgentMode::Do,
            // v3.0.11 (audit C2): the queued attachments travel with the text,
            // and already_persisted reflects whether the queueing path actually
            // wrote a user row (it could not when the session id was empty).
            attachments: entry.attachments,
            already_persisted: entry.persisted,
        });
    }
}

/// Broadcast an audit summary for a finished task by loading its journal
/// manifest (if any). Non-fatal when no manifest exists.
fn emit_audit_summary(state: &Arc<ServerState>, task_id: &str) {
    let manifest = close_core::journal::load_manifest(task_id);
    let summary = match manifest {
        Ok(m) => {
            let created = m.changes.iter().filter(|c| c.kind == "created").count();
            let modified = m.changes.iter().filter(|c| c.kind == "modified").count();
            let trashed = m.trashed.len();
            let unprotected: Vec<String> = m.unprotected.iter().map(|p| p.to_string_lossy().to_string()).collect();
            let undo_available = !m.applied && (!m.changes.is_empty() || !m.trashed.is_empty());
            AgentEvent::AuditSummary {
                task_id: task_id.to_string(),
                created,
                modified,
                trashed,
                unprotected,
                undo_available,
            }
        }
        Err(_) => AgentEvent::AuditSummary {
            task_id: task_id.to_string(),
            created: 0,
            modified: 0,
            trashed: 0,
            unprotected: Vec::new(),
            undo_available: false,
        },
    };
    state.broadcast(summary);
}

/// P11 task 3: auto-generate a —2-char session title after the first assistant
/// turn. Uses a single non-streaming call (max 32 tokens); falls back to a
/// truncated first user message on any failure.
/// True when `title` still means "this session has never been named".
///
/// v1.0.79: the sentinel list used to be `"" | "new" | "\u{65b0}\u{5bf9}\u{8bdd}"`, but
/// every session created through the GUI is stored as `"New chat"`
/// (`server.rs` and the `sessions.title` schema default). `"New chat"` was not
/// in the list, so the guard below saw a "user-chosen" title and returned on
/// its first line — the auto-title pass never ran for anybody. `"new"` is kept
/// for sessions written by older builds.
fn is_untitled_title(title: &str) -> bool {
    /// Every spelling a "this session has no name yet" title can take.
    /// `"new chat"` is what the GUI writes; `"new"` is what older builds wrote.
    const UNTITLED: &[&str] = &["new", "new chat", "untitled"];
    let t = title.trim();
    t.is_empty()
        || UNTITLED.iter().any(|u| t.eq_ignore_ascii_case(u))
        || t == "\u{65b0}\u{5bf9}\u{8bdd}"
}

/// v3.0: the sentinel for a session that has never been named, per kind.
///
/// A Close conversation is created with the literal title `"Close"` — the
/// product name the rail and the header show before the goal is known. That is
/// the same kind of placeholder as `"New chat"`, but it was left out of the
/// untitled list, so the naming pass returned on its first line and every Close
/// conversation stayed called "Close" forever. The check is scoped to the close
/// kind on purpose: a chat the user deliberately renamed to "Close" is a name,
/// not a sentinel.
fn is_untitled_for_kind(kind: &str, title: &str) -> bool {
    if is_untitled_title(title) {
        return true;
    }
    kind == "close" && title.trim().eq_ignore_ascii_case("close")
}

/// v5.3.1 (B-14): strict deadline for the non-streaming title request.
/// `provider.chat` has no timeout of its own; a hung endpoint must fall back
/// to the first-user-message title instead of pinning a background thread.
const TITLE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// v5.3.1 (B-14): run the title request on a helper thread and wait at most
/// `timeout`. Returns the trimmed title (12 chars max), or None on error/timeout.
fn request_title_with_timeout(
    provider: Arc<dyn close_core::provider::ModelProvider>,
    chat_req: close_core::provider::ChatRequest,
    timeout: std::time::Duration,
) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("close-title-req".into())
        .spawn(move || {
            let _ = tx.send(provider.chat(chat_req));
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not spawn session title request; using fallback");
        return None;
    }
    match rx.recv_timeout(timeout) {
        Ok(Ok(resp)) => {
            let t = resp.content.trim().to_string();
            if t.is_empty() {
                None
            } else {
                Some(t.chars().take(12).collect())
            }
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "session title request failed; using fallback");
            None
        }
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis() as u64,
                "session title request timed out; using fallback"
            );
            None
        }
    }
}

/// v5.3.1 (B-14): schedule the auto-title work on its own thread and return
/// immediately. Safe to call after the turn is closed; failures only log.
fn maybe_generate_session_title(
    state: &Arc<ServerState>,
    providers: &Arc<ProviderRegistry>,
    provider_id: &str,
    session: &str,
    first_user_input: &str,
    assistant_answer: &str,
) {
    let state = state.clone();
    let providers = providers.clone();
    let provider_id = provider_id.to_string();
    let session = session.to_string();
    let first_user_input = first_user_input.to_string();
    let assistant_answer = assistant_answer.to_string();
    let spawned = std::thread::Builder::new()
        .name("close-session-title".into())
        .spawn(move || {
            generate_session_title_blocking(
                &state,
                &providers,
                &provider_id,
                &session,
                &first_user_input,
                &assistant_answer,
            );
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not spawn session title job; title left unchanged");
    }
}

fn generate_session_title_blocking(
    state: &Arc<ServerState>,
    providers: &Arc<ProviderRegistry>,
    provider_id: &str,
    session: &str,
    first_user_input: &str,
    assistant_answer: &str,
) {
    // Only title once: skip if the user (or a previous run) already named it.
    // v3.0: a Close conversation starts as "Close" (product name), which is a
    // placeholder rather than a name, so it has to reach the naming pass too.
    let kind = state.db.session_kind(session).unwrap_or_else(|_| "chat".to_string());
    if let Ok(title) = state.db.session_title(session) {
        if !is_untitled_for_kind(&kind, &title) {
            return;
        }
    }

    let mut title = String::new();

    // Try a tiny non-streaming call (unless mock / no provider).
    if let Some(provider) = providers.get(provider_id) {
        let prompt = format!(
            "Summarize the topic of this conversation in at most 12 characters; output only the title itself, with no prefix or punctuation:\nUser: {}\nAssistant: {}",
            truncate_chars(first_user_input, 200),
            truncate_chars(assistant_answer, 200),
        );
        let req = ChatMessage::user(prompt);
        let chat_req = close_core::provider::ChatRequest {
            model: provider.model().to_string(),
            messages: vec![req],
            tools: vec![],
            max_tokens: Some(32),
            temperature: Some(0.3),
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        if let Some(t) = request_title_with_timeout(provider, chat_req, TITLE_REQUEST_TIMEOUT) {
            title = t;
        }
    }

    // Fallback: first user message truncated to 12 chars.
    if title.trim().is_empty() {
        title = first_user_input.chars().take(12).collect();
    }
    if title.trim().is_empty() {
        return;
    }

    let ts = crate::now_iso();
    if let Err(e) = state.db.rename_session(session, title.trim(), &ts) {
        tracing::warn!(error = %e, "failed to rename session");
    } else {
        state.broadcast(AgentEvent::SessionTitleChanged {
            session_id: session.to_string(),
            title: title.trim().to_string(),
        });
    }
    // P35: auto-categorize based on title + content keywords.
    let cat_obj = close_core::categorize::categorize_session(
        title.trim(),
        Some(&format!("{first_user_input}\n{assistant_answer}")),
    );
    let cat = cat_obj.label().to_string();
    close_core::tools::categorize_session::set_category(session, &cat);
    let _ = state.db.set_session_category(session, &cat);
    state.broadcast(AgentEvent::SessionCategoryChanged {
        session_id: session.to_string(),
        category: cat,
    });
}

/// P12 task 2: update the one-line "current gist" (—0 chars) at task end.
/// It is a deterministic orientation header —the current user topic —not a
/// substitute for history. Older rounds remain intact in SQLite.
fn update_session_gist(state: &Arc<ServerState>, session: &str, input: &str) {
    let gist = truncate_chars(input.trim(), 40);
    if gist.is_empty() {
        return;
    }
    if let Err(e) = state.db.set_gist(session, &gist) {
        tracing::warn!(error = %e, "failed to update session gist");
    }
}

/// Truncate a string to `max_chars` chars (not bytes), appending "..." if cut.
/// Pull `![caption](path#w=N)` references out of a tool result (v1.0.80).
///
/// The UI used to recover images by regex-matching a base64 blob inside the
/// tool output — but `truncate_output` clips that at 2000 chars, so the closing
/// marker never survived for any real screenshot and no image was ever shown.
/// Tools now return a plain markdown line, and this turns it into a structured
/// reference the renderer can hand straight to `/api/asset`.
///
/// Scans the RAW result (before truncation). Capped so a runaway output cannot
/// flood the event stream.
fn extract_image_refs(s: &str) -> Vec<crate::events::ImageRef> {
    const MAX_REFS: usize = 24;
    let mut out: Vec<crate::events::ImageRef> = Vec::new();
    let mut i = 0usize;
    while out.len() < MAX_REFS {
        let Some(rel) = s[i..].find("![") else { break };
        let start = i + rel;
        // caption runs to the first ']'
        let Some(cap_rel) = s[start + 2..].find(']') else { break };
        let cap_end = start + 2 + cap_rel;
        if s.as_bytes().get(cap_end + 1) != Some(&b'(') {
            i = cap_end + 1;
            continue;
        }
        let body_start = cap_end + 2;
        let Some(close_rel) = s[body_start..].find(')') else { break };
        let close = body_start + close_rel;
        let caption = s[start + 2..cap_end].trim().to_string();
        let raw = s[body_start..close].trim();

        // `#w=480` is the display-width hint the tools append.
        let (path, width) = match raw.rsplit_once("#w=") {
            Some((p, w)) if !p.is_empty() && w.chars().all(|c| c.is_ascii_digit()) => {
                (p.trim(), w.parse::<u32>().ok().filter(|v| *v > 0))
            }
            _ => (raw, None),
        };

        let looks_remote = path.starts_with("http://")
            || path.starts_with("https://")
            || path.starts_with("/api/");
        let ext_ok = path
            .rsplit_once('.')
            .map(|(_, e)| {
                let e = e.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
                matches!(e.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" | "svg")
            })
            .unwrap_or(false);

        if !path.is_empty() && (looks_remote || ext_ok) {
            let candidate = crate::events::ImageRef {
                path: path.to_string(),
                caption,
                width,
            };
            // A tool that repeats the same path must not stack duplicates.
            if !out.iter().any(|r| r.path == candidate.path && r.caption == candidate.caption) {
                out.push(candidate);
            }
        }
        i = close + 1;
        if i >= s.len() {
            break;
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}...")
    }
}

/// Parse args JSON; fall back to empty object on garbage.
fn parse_args(args: &str) -> serde_json::Value {
    serde_json::from_str(args).unwrap_or_else(|_| serde_json::json!({}))
}

/// Build the model request message list: [system] + gist header + active window
/// + current user.
///
/// P14 task 2: the active window is TOKEN-budgeted (85% of context_window).
/// Full history stays in SQLite (retrievable via `recall`); older rounds are
/// never deleted or rewritten —they simply stay off the desk once the token
/// budget is exceeded.
/// P26: a compaction decision surfaced to the runtime caller. The mechanical
/// fallback is injected into the request at build time; the caller may replace
/// it with an LLM-generated summary before sending.
pub struct CompactionRequest {
    /// Serialized evicted head in `[User]`/`[Assistant]`/`[Tool result]`
    /// format (compaction conversation). Fed to the LLM summarizer.
    pub conversation: String,
    /// Prior chained summary from an earlier compaction, if any.
    pub previous_summary: Option<String>,
    /// Mechanical summary (summarize_older_chain). Used when the LLM summarizer
    /// is unavailable or fails —compaction is never fatal.
    pub fallback: String,
}

fn build_history_messages_with_window(
    system_prompt: &str,
    gist: &str,
    history: &[crate::dto::HistoryEntry],
    current_user: &str,
    context_window: u64,
    force_keep_tokens: Option<u64>,
    estimate_factor: f64,
    max_output_tokens: u64,
) -> (Vec<ChatMessage>, Option<CompactionRequest>) {
    let mut messages = vec![ChatMessage::system(system_prompt)];

    // One-line orientation header (current gist). It is a header, NOT a
    // substitute for history.
    if !gist.trim().is_empty() {
        messages.push(ChatMessage::system(format!("[current gist] {}", gist.trim())));
    }

    // The caller pushes the current user message into history before building
    // this list; drop the trailing duplicate so we don't send it twice.
    let effective: Vec<&crate::dto::HistoryEntry> = {
        let mut v: Vec<&crate::dto::HistoryEntry> = history.iter().collect();
        if let Some(last) = v.last() {
            if last.role == "user" && last.content == current_user {
                v.pop();
            }
        }
        v
    };

    // P21 task 5 / P25 task 5 / P26: Auto-Compact. When the calibrated total
    // token estimate reaches (context_window - 20_000) (reserve buffer), keep
    // the most recent tail with a DYNAMIC budget — the
    // `preserve_recent = min(15000, max(2000, floor(usable * 0.25)))` where
    // `usable = context - reserved` —and summarize the earlier conversation.
    // `estimate_factor` calibrates the heuristic against provider-reported
    // prompt_tokens (real token accounting). `force_keep_tokens` forces the
    // compaction branch with a tighter budget (overflow retry). P27: the
    // reserved output budget scales with the model's max_tokens (
    // overflow.ts: `reserved = min(20_000, maxOutput)`), so small-context local
    // models still get a positive usable window.
    // v1.3.0: proportional (5% of the window), still capped by max output.
    let reserved = context_reserve(context_window, max_output_tokens);
    let usable = context_window.saturating_sub(reserved);
    // P27.2: the system prompt + gist header + current input also occupy the
    // window. Budget them so compaction sizes the REQUEST (not just the history)
    // against `usable`; otherwise a fat system prompt silently steals the whole
    // budget and the recent tail gets wasted by prune_overflow instead of used.
    let mut system_cost = estimate_tokens(system_prompt) as u64 + 1;
    if !gist.trim().is_empty() {
        system_cost += estimate_tokens(gist.trim()) as u64 + 1;
    }
    system_cost += estimate_tokens(current_user) as u64 + 1;
    let factor = estimate_factor.clamp(0.8, 3.0);
    let scaled_system = (system_cost as f64 * factor).round() as u64;
    let hist_budget = usable.saturating_sub(scaled_system);
    let keep = force_keep_tokens.unwrap_or_else(|| (hist_budget / 3).clamp(3_000, 25_000));
    let compact_threshold = hist_budget;
    let total: u64 = (effective.iter().map(|e| estimate_tokens(&e.content) as u64 + 1).sum::<u64>() as f64 * factor) as u64;
    let prior = extract_prior_compaction_summary(&effective);
    let need_compact = total > compact_threshold || force_keep_tokens.is_some();
    // v1.0.102: only the two most recent assistant turns echo their reasoning.
    let echo_ids = reasoning_echo_ids(&effective);

    if !need_compact {
        for entry in &effective {
            push_history_entry(&mut messages, entry, echo_ids.contains(&entry.id));
        }
        // P25 task 5: keep the chain alive —carry the last summary forward even
        // when nothing new needed compaction (it is a system row and would
        // otherwise be dropped).
        if let Some(p) = prior {
            messages.push(ChatMessage::user(format!("[prior conversation summary]\n{p}")));
        }
        messages.push(ChatMessage::user(current_user.to_string()));
        return (messages, None);
    }

    // Walk from newest, keeping whole rounds up to `keep` tokens.
    let mut recent: Vec<&crate::dto::HistoryEntry> = Vec::new();
    let mut used = 0u64;
    for entry in effective.iter().rev() {
        let cost = estimate_tokens(&entry.content) as u64 + 1;
        if used + cost > keep && !recent.is_empty() {
            break;
        }
        used += cost;
        recent.push(*entry);
    }
    let older_count = effective.len() - recent.len();
    if older_count == 0 {
        // Single huge round fits nothing else: no head to summarize, keep all.
        messages.push(ChatMessage::user(current_user.to_string()));
        return (messages, None);
    }
    let fallback = summarize_older_chain(&effective[..older_count], prior.as_deref(), gist);
    if !fallback.is_empty() {
        messages.push(ChatMessage::user(format!("[earlier conversation, summarized]\n{fallback}")));
    }
    recent.reverse();
    for entry in &recent {
        push_history_entry(&mut messages, entry, echo_ids.contains(&entry.id));
    }

    messages.push(ChatMessage::user(current_user.to_string()));
    let req = CompactionRequest {
        conversation: serialize_history_for_compaction(&effective[..older_count]),
        previous_summary: prior,
        fallback,
    };
    (messages, Some(req))
}

/// P25 task 5: find the most recent chained compaction summary (stored as a
/// role="system" message, the only system rows in the DB).
fn extract_prior_compaction_summary(history: &[&crate::dto::HistoryEntry]) -> Option<String> {
    history
        .iter()
        .rev()
        .find(|e| {
            e.role == "system"
                && !e.content.trim().is_empty()
                // v5.0.0: [narration] rows are side notes, never a compaction summary.
                && !e.content.starts_with("[narration]")
                // v5.3.1 (B-06): persisted turn-outcome rows are UI/audit
                // records, never conversation context for the next turn.
                && !e.content.starts_with(crate::outcome_history::MARKER)
        })
        .map(|e| e.content.clone())
}

/// P25 task 5: chained compaction summary. Carries the previous summary forward
/// (prior-summary), appends freshly-extracted facts, and stamps
/// UPDATE_INSTRUCTIONS so the next compaction refreshes it instead of
/// recomputing from scratch. Bounded to ~1200 chars (deterministic, mechanical).
fn summarize_older_chain(older: &[&crate::dto::HistoryEntry], prior: Option<&str>, gist: &str) -> String {
    const FACTS_BUDGET: usize = 700;
    let mut facts = String::new();
    for e in older {
        if e.role == "system" {
            continue; // already carried in prior-summary
        }
        let line = match e.role.as_str() {
            "tool" => "[Old tool result cleared]".to_string(),
            "user" => first_content_line("user", &e.content),
            "assistant" => first_content_line("assistant", &e.content),
            _ => continue,
        };
        if facts.chars().count() + line.chars().count() + 4 > FACTS_BUDGET {
            break;
        }
        facts.push_str(&format!("- {line}\n"));
    }
    let mut out = String::new();
    out.push_str("# Historical conversation compaction summary (chained)\n");
    out.push_str("## prior-summary\n");
    out.push_str(&match prior {
        Some(p) => truncate_chars(p, 500),
        None => "(no prior summary)".to_string(),
    });
    out.push('\n');
    out.push_str("\n## Important Details (new in this round)\n");
    if facts.is_empty() {
        out.push_str("(no new retainable facts)\n");
    } else {
        out.push_str(&facts);
    }
    out.push_str("\n## UPDATE_INSTRUCTIONS\n");
    out.push_str("On the next compaction: treat this summary as the prior-summary, drop old facts in \"new in this round\" that later text already supersedes, keep only the latest state; add facts that happened after this summary; keep the whole text under 200 characters.\n");
    if !gist.trim().is_empty() {
        out.push_str(&format!("(current gist: {})", gist.trim()));
    }
    truncate_chars(&out, 1200)
}

/// P26: project instruction file injection (
/// file pattern). Reads `AGENTS.md` (or
/// `AGENTS.md` if absent) from the working directory and wraps it in a system
/// reminder. Reads only a bounded prefix (4096 chars). Returns "" when neither
/// file exists or the read fails.
fn project_instruction_reminder(cwd: &str) -> String {
    let dir = std::path::Path::new(cwd);
    let candidate = if dir.join("AGENTS.md").is_file() {
        Some((dir.join("AGENTS.md"), "AGENTS.md"))
    } else if dir.join("AGENTS.md").is_file() {
        Some((dir.join("AGENTS.md"), "AGENTS.md"))
    } else {
        None
    };
    match candidate {
        None => String::new(),
        Some((path, name)) => {
            let content = match std::fs::read_to_string(&path) {
                Ok(c) => c,
                Err(_) => return String::new(),
            };
            let content = truncate_chars(&content, 4096);
            if content.trim().is_empty() {
                return String::new();
            }
            format!(
                "\n\n<system-reminder>\nProject instruction file {name}:\n{content}\nThese project-level instructions supplement — and never contradict — the Close Agent contract above.\n</system-reminder>"
            )
        }
    }
}

/// First meaningful content line of a user/assistant message for a summary.
fn first_content_line(prefix: &str, content: &str) -> String {
    let first = content.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        "[empty]".to_string()
    } else {
        format!("{prefix}: {}", truncate_chars(first, 80))
    }
}

/// P26: serialize evicted history into the compaction conversation
/// format ([User]/[Assistant]/[Tool result], tool output truncated to
/// SUMMARY_TOOL_OUTPUT_MAX_CHARS). System (compaction marker) rows are excluded
/// —their content is carried in <prior-summary>.
fn serialize_history_for_compaction(entries: &[&crate::dto::HistoryEntry]) -> String {
    const TOOL_MAX: usize = close_core::prompts::SUMMARY_TOOL_OUTPUT_MAX_CHARS;
    // P27.2: an ultra-long session can hold megabytes of raw text per entry;
    // the summarizer has its own window, so cap every text entry or the
    // compaction request itself overflows before the model can summarise.
    const TEXT_MAX: usize = 4_000;
    entries
        .iter()
        .filter(|e| e.role != "system")
        .filter_map(|e| match e.role.as_str() {
            "user" => {
                let t = e.content.trim();
                if t.is_empty() { None } else { Some(format!("[User]: {}", clip_text(t, TEXT_MAX))) }
            }
            "assistant" => {
                let t = e.content.trim();
                if t.is_empty() { None } else { Some(format!("[Assistant]: {}", clip_text(t, TEXT_MAX))) }
            }
            "tool" => {
                let out = if e.content.chars().count() > TOOL_MAX {
                    let clipped: String = e.content.chars().take(TOOL_MAX).collect();
                    format!("{clipped}\n[truncated]")
                } else {
                    e.content.clone()
                };
                Some(format!("[Tool result]: {out}"))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// P27.2: clip `text` to at most `max` chars, appending a marker when cut.
fn clip_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let clipped: String = text.chars().take(max).collect();
        format!("{clipped}\n[truncated]")
    }
}

/// P21 task 5 (kept for tests): summarize older conversation —first line of
/// each user/assistant message; old tool outputs become "[Old tool result
/// cleared]".
#[cfg(test)]
fn summarize_older(older: &[&crate::dto::HistoryEntry]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for e in older {
        match e.role.as_str() {
            "tool" => {
                lines.push("[Old tool result cleared]".to_string());
            }
            "user" => {
                lines.push(first_content_line("user", &e.content));
            }
            "assistant" => {
                lines.push(first_content_line("assistant", &e.content));
            }
            _ => {}
        }
    }
    lines.join("\n")
}

/// P14 task 2: approximate token count (bytes / 3.5, CJK-friendly).
fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    // v1.1.0 (review B2): the percentage shown in the UI must use the SAME
    // ruler the loop uses to decide pressure, otherwise the meter and the
    // compaction threshold disagree (BPE when a vocabulary is installed, the
    // loop's calibrated estimate otherwise). One ruler, one number.
    close_core::context_budget::estimate_tokens(text)
}

/// P26: heuristic estimate of a whole request (+1 token per message overhead).
fn estimate_chat(messages: &[ChatMessage]) -> u64 {
    messages.iter().map(|m| estimate_tokens(&m.content) as u64 + 1).sum()
}

/// P26: hard-prune fallback.
/// When the request is still over `usable` after summarization, first clear old
/// tool results, then drop oldest non-system messages down to `usable` (system
/// rows are never dropped and the newest rounds are preserved because we only
/// drop from the front). P27.2: drops until `est <= usable` with no fixed floor
/// so large windows stop exactly at `usable` instead of being over-pruned to
/// 20k, while the trailing current-user message is protected from deletion.
/// Returns true when anything was pruned.
fn prune_overflow(messages: &mut Vec<ChatMessage>, usable: u64) -> bool {
    if estimate_chat(messages) <= usable {
        return false;
    }
    let mut pruned = false;
    // 1. Clear old tool results (cheap; keeps message structure). Cost is
    //    updated incrementally to avoid re-summing while mutating.
    let mut est = estimate_chat(messages);
    for i in 0..messages.len() {
        if est <= usable {
            break;
        }
        if messages[i].role == Role::Tool && messages[i].content != "[Old tool result content cleared]" {
            let cost = estimate_tokens(&messages[i].content) as u64 + 1;
            let new_cost = estimate_tokens("[Old tool result content cleared]") as u64 + 1;
            messages[i].content = "[Old tool result content cleared]".to_string();
            est = est.saturating_sub(cost.saturating_sub(new_cost));
            pruned = true;
        }
    }
    // 2. Drop oldest non-system messages while over `usable`. System rows are
    //    never dropped, wherever they sit; the trailing current-user message is
    //    the live input and is protected too; newest rounds survive because we
    //    only drop from the front.
    let mut est = estimate_chat(messages);
    let mut drop_front = 0usize;
    let len = messages.len();
    for (idx, m) in messages.iter().enumerate() {
        if est <= usable {
            break;
        }
        let is_trailing_user = idx == len - 1 && m.role == Role::User;
        if m.role != Role::System && !is_trailing_user {
            est = est.saturating_sub(estimate_tokens(&m.content) as u64 + 1);
            drop_front += 1;
            pruned = true;
        }
    }
    if drop_front > 0 {
        let mut kept: Vec<ChatMessage> = Vec::with_capacity(messages.len());
        let mut skipped = 0usize;
        for m in messages.iter() {
            if skipped < drop_front && m.role != Role::System {
                skipped += 1;
                continue;
            }
            kept.push(m.clone());
        }
        *messages = kept;
    }
    pruned
}

/// P26: calibration factor from a stored (heuristic, real) pair —real token
/// accounting without a tokenizer. Clamped so a single outlier can't skew the
/// context trigger.
fn calibration_factor(heuristic: u64, real: u64) -> f64 {
    if heuristic > 0 && real > 0 {
        (real as f64 / heuristic as f64).clamp(0.5, 3.0)
    } else {
        1.0
    }
}

/// P25 task 5: best-effort detection of a provider context-overflow error (used
/// to decide whether a tight-window retry is worthwhile).
fn looks_like_context_overflow(e: &anyhow::Error) -> bool {
    let s = e.to_string().to_lowercase();
    ["context", "token", "maximum", "exceed", "too long", "longer than", "max_length"]
        .iter()
        .any(|k| s.contains(k))
}

/// v1.0.102: how much of a past turn's chain-of-thought is echoed back to the
/// model. Kept small and limited to the two most recent assistant turns so the
/// model can build on its own prior reasoning without re-inflating every request.
const REASONING_ECHO_MAX_CHARS: usize = 1600;
const REASONING_ECHO_TURNS: usize = 2;

/// The ids of the most recent assistant entries that carry reasoning — the only
/// ones whose chain-of-thought is echoed back (older thinking is stale and would
/// just cost tokens).
fn reasoning_echo_ids(history: &[&crate::dto::HistoryEntry]) -> std::collections::HashSet<u64> {
    let mut ids = std::collections::HashSet::new();
    for e in history.iter().rev() {
        if e.role == "assistant" && e.reasoning.as_deref().map(|r| !r.trim().is_empty()).unwrap_or(false) {
            ids.insert(e.id);
            if ids.len() >= REASONING_ECHO_TURNS {
                break;
            }
        }
    }
    ids
}

fn push_history_entry(messages: &mut Vec<ChatMessage>, entry: &crate::dto::HistoryEntry, echo_reasoning: bool) {
    match entry.role.as_str() {
        "user" => {
            let mut content = truncate_chars(&entry.content, HISTORY_ASSISTANT_MAX_CHARS);
            // v1.0.59: re-attach the file note for past turns so an uploaded
            // document stays model-visible after the turn ends / across restarts.
            if let Some(note) = build_attachment_note(&entry.attachments) {
                content.push_str("\n\n");
                content.push_str(&note);
            }
            messages.push(ChatMessage::user(content));
        }
        "assistant" => {
            let mut content = truncate_chars(&entry.content, HISTORY_ASSISTANT_MAX_CHARS);
            // v1.3.4 fix (runaway echo): tool summaries used to be appended to
            // the ASSISTANT message as lines like `[tool] run_shell ok …`.
            // A model reading its own history then imitated that shape in its
            // visible answer, and kept writing tool-log prose until the turn
            // burned out (the "runaway" transcript). Tool results already live
            // in the same turn's tool messages and in the DB; history does not
            // need a model-readable copy of the log.
            let _ = &entry.tool_summary;
            // v1.0.102: give the model its OWN prior chain-of-thought back. It is
            // embedded as a clearly-marked private note in the assistant content
            // (vendor-neutral — no reasoning_content field that strict endpoints
            // reject), so the model can continue its earlier line of thought
            // instead of re-deriving everything from bare tool results.
            if echo_reasoning {
                if let Some(r) = &entry.reasoning {
                    if !r.trim().is_empty() {
                        content.push_str("\n\n[private reasoning from this turn — not shown to the user]\n");
                        content.push_str(&truncate_chars(r, REASONING_ECHO_MAX_CHARS));
                    }
                }
            }
            messages.push(ChatMessage::assistant(content));
        }
        _ => {}
    }
}

/// Scan `buf` for complete `[STEP_DONE:n]` markers. Complete markers are removed
/// from `buf`, pushed into `steps`, and the cleaned surrounding text is appended
/// to `output`.
fn extract_step_done(buf: &mut String, output: &mut String, steps: &mut Vec<u32>) {
    loop {
        match buf.find("[STEP_DONE:") {
            Some(s) => {
                let after = &buf[s + "[STEP_DONE:".len()..];
                match after.find(']') {
                    Some(e) => {
                        let step_str = &after[..e];
                        if let Ok(step) = step_str.trim().parse::<u32>() {
                            output.push_str(&buf[..s]);
                            steps.push(step);
                            buf.drain(..s + "[STEP_DONE:".len() + e + 1);
                        } else {
                            output.push_str(&buf[..s + 1]);
                            buf.drain(..s + 1);
                        }
                    }
                    None => break,
                }
            }
            None => {
                let hold = partial_marker_prefix(buf);
                let cut = buf.len() - hold;
                output.push_str(&buf[..cut]);
                buf.drain(..cut);
                break;
            }
        }
    }
}

/// Length of the trailing suffix of `buf` that is a strict prefix of
/// `[STEP_DONE:` (so we don't forward it prematurely).
fn partial_marker_prefix(buf: &str) -> usize {
    const PREFIX: &str = "[STEP_DONE:";
    let mut longest = 0usize;
    let char_count = buf.chars().count();
    let start_chars = char_count.saturating_sub(PREFIX.chars().count() - 1);
    let mut byte_offsets: Vec<usize> = buf
        .char_indices()
        .skip(start_chars)
        .map(|(byte_idx, _)| byte_idx)
        .collect();
    byte_offsets.push(buf.len());
    for &i in &byte_offsets {
        let suffix = &buf[i..];
        if PREFIX.starts_with(suffix) {
            longest = longest.max(suffix.len());
        }
    }
    longest
}

/// P-fix: length of the longest trailing suffix of `s` that is a strict prefix
/// of the `[DONE]` control marker (e.g. `[D`, `[DO`, `[DON`, `[DONE`). Used to
/// hold back only those bytes across deltas so a `[DONE]` split at a chunk
/// boundary reassembles and is stripped, while ordinary text (including CJK,
/// where a fixed 5-byte tail can split a word at a tool boundary) streams
/// through immediately and intact.
fn partial_done_len(s: &str) -> usize {
    const MARKER: &str = "[DONE]";
    let mut longest = 0usize;
    let char_count = s.chars().count();
    let start_chars = char_count.saturating_sub(MARKER.chars().count() - 1);
    let mut byte_offsets: Vec<usize> = s
        .char_indices()
        .skip(start_chars)
        .map(|(byte_idx, _)| byte_idx)
        .collect();
    byte_offsets.push(s.len());
    for &i in &byte_offsets {
        let suffix = &s[i..];
        if suffix.len() < MARKER.len() && MARKER.starts_with(suffix) {
            longest = longest.max(suffix.len());
        }
    }
    longest
}

/// P12 task 0: strip a leading `[REFLECT] ...` line from the visible text and
/// route it into the reflection channel. The model's strategic self-talk must
/// never appear in the visible answer. Returns the reflect text (if any) and
/// leaves `buf` holding only the remaining visible text.
fn extract_reflect(buf: &mut String) -> Option<String> {
    let trimmed = buf.trim_start();
    if !trimmed.starts_with("[REFLECT]") {
        return None;
    }
    // Take the whole [REFLECT] line up to the first newline.
    let relative = buf.find("[REFLECT]")?;
    let after = &buf[relative + "[REFLECT]".len()..];
    let line_end = after.find('\n').map(|i| relative + "[REFLECT]".len() + i).unwrap_or(buf.len());
    let reflect = buf[relative..line_end].to_string();
    // Remove the [REFLECT] line (and its newline if present).
    let consume = if line_end < buf.len() { line_end + 1 } else { line_end };
    buf.drain(..consume);
    Some(reflect)
}

/// P12 task 4: strip a leading `[ESCALATE:extend|kill|pivot]` marker from the
/// visible text and return the parsed decision. The runtime applies the decision
/// to hanging processes; the marker never reaches the visible answer.
fn extract_escalate(buf: &mut String) -> Option<close_core::process_registry::EscalateDecision> {
    let trimmed = buf.trim_start();
    if !trimmed.starts_with("[ESCALATE:") {
        return None;
    }
    let relative = buf.find("[ESCALATE:")?;
    let after = &buf[relative + "[ESCALATE:".len()..];
    let end = after.find(']').map(|i| relative + "[ESCALATE:".len() + i).unwrap_or(buf.len());
    let word = buf[relative + "[ESCALATE:".len()..end].trim().to_lowercase();
    let decision = match word.as_str() {
        "extend" => close_core::process_registry::EscalateDecision::Extend,
        "kill" => close_core::process_registry::EscalateDecision::Kill,
        "pivot" => close_core::process_registry::EscalateDecision::Pivot,
        _ => {
            // Unknown: drop the marker prefix only, keep the rest visible.
            buf.drain(..relative + 1);
            return None;
        }
    };
    let consume = if end < buf.len() { end + 1 } else { end };
    buf.drain(..consume);
    Some(decision)
}

/// Read an uploaded image file and return base64 vision content.
fn image_vision_content(path: &str, mime: &str) -> Option<close_core::provider::VisionContent> {
    let data = std::fs::read(path).ok()?;
    use base64::Engine;
    let base64 = base64::engine::general_purpose::STANDARD.encode(data);
    Some(close_core::provider::VisionContent {
        mime: mime.to_string(),
        base64,
        offloaded: false,
    })
}

/// v1.0.59: infer a MIME type from the file name. A wrong/missing client type
/// (application/octet-stream) must not hide an image or document from the model.
fn infer_mime(name: &str) -> Option<String> {
    close_core::document::mime_from_ext(&close_core::document::ext_of(name))
}

/// v1.0.59: normalise attachments — fill in a missing MIME from the extension and
/// extract document text so non-image files are actually model-visible (and the
/// extraction is persisted with the message so it survives a restart).
fn enrich_attachments(attachments: &[crate::dto::AttachmentRef]) -> Vec<crate::dto::AttachmentRef> {
    const MAX_NOTE_TEXT: usize = 30_000;
    attachments
        .iter()
        .map(|a| {
            let mut a = a.clone();
            if a.mime.is_empty() || a.mime == "application/octet-stream" {
                if let Some(m) = infer_mime(&a.name) {
                    a.mime = m;
                }
            }
            if a.is_image() {
                a.kind = Some("image".to_string());
            } else if let Some(doc) = close_core::document::extract(std::path::Path::new(&a.path)) {
                a.kind = Some(doc.kind.to_string());
                let mut t = doc.text;
                if t.chars().count() > MAX_NOTE_TEXT {
                    t = t.chars().take(MAX_NOTE_TEXT).collect::<String>() + "\n...[truncated]";
                }
                a.text = Some(t);
            }
            a
        })
        .collect()
}

/// Build a system note describing attachments and embedding extracted text for
/// non-image files, so the model sees their content without extra tool calls.
fn build_attachment_note(attachments: &[crate::dto::AttachmentRef]) -> Option<String> {
    if attachments.is_empty() {
        return None;
    }
    let mut lines: Vec<String> = vec![
        "USER ATTACHED FILES (documents include their extracted content below; images are attached as vision when the model supports it):".to_string(),
    ];
    for a in attachments {
        if a.is_image() {
            lines.push(format!("- [image] {} ({}, {} bytes)", a.name, a.mime, a.size));
        } else if let Some(t) = &a.text {
            lines.push(format!(
                "- {} ({}, {} bytes, {}) content:\n<<<\n{}\n>>>",
                a.name,
                a.mime,
                a.size,
                a.kind.as_deref().unwrap_or("file"),
                t
            ));
        } else {
            lines.push(format!(
                "- {} ({}, {} bytes{}): read it with read_file: {}",
                a.name,
                a.mime,
                a.size,
                a.kind.as_deref().map(|k| format!(", {k}")).unwrap_or_default(),
                a.path
            ));
        }
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    /// I-10: a tool reads its OWN turn's conversation, never the one the user
    /// happens to be looking at.
    #[test]
    fn a_tool_reads_its_turns_conversation_not_the_active_one() {
        use super::recall_session;
        assert_eq!(
            recall_session("turn-session".into(), || "active-session".into()),
            "turn-session",
            "the turn's conversation must win over the process-wide active session"
        );
        // Outside a turn there is nothing better than the active session.
        assert_eq!(
            recall_session(String::new(), || "active-session".into()),
            "active-session"
        );
    }


    // ---- v1.0.80: image references -------------------------------------
    //
    // The bug these lock down: the renderer used to recover screenshots by
    // regex-matching a base64 blob inside the tool output, but
    // `truncate_output` clips at 2000 chars, so the closing marker was always
    // gone and no image ever appeared. Tools now emit a markdown image line and
    // the reference is extracted from the RAW result.

    /// v1.0.90 regression: a per-session Stop must ALSO set the per-task
    /// cancel token of every task in that session (sub-agents included), not
    /// merely kill their child processes. Without it the sub-agent's own loop
    /// kept running to the end of its step budget after the user pressed Stop.
    #[test]
    fn session_cancel_also_sets_task_tokens() {
        let src = include_str!("runtime.rs");
        let arm = src
            .find("AgentCommand::CancelSession { session }")
            .expect("CancelSession arm is gone");
        let tail = &src[arm..];
        let end = tail
            .find("AgentCommand::ReloadProviders")
            .expect("CancelSession arm boundary moved");
        let body = &tail[..end];
        assert!(
            body.contains("request_cancel_task"),
            "per-session Stop must request cancellation for its tasks, otherwise sub-agents keep running"
        );
        assert!(
            body.contains("kill_processes_for_task"),
            "per-session Stop must still kill the session's child processes"
        );
    }

    #[test]
    fn screenshot_output_yields_one_image_ref() {
        let r = "screenshot saved: /tmp/close_screens/s1.png\n\
                 saved_path:/tmp/close_screens/s1.png\n\
                 size_bytes: 41123\nwidth: 1200\nheight: 800\nsource: window\n\
                 image: ![shot](/tmp/close_screens/s1.png)";
        let refs = extract_image_refs(r);
        assert_eq!(refs.len(), 1, "one screenshot -> one ref: {refs:?}");
        assert_eq!(refs[0].path, "/tmp/close_screens/s1.png");
        assert_eq!(refs[0].caption, "shot");
        assert_eq!(refs[0].width, None);
    }

    #[test]
    fn image_ref_carries_the_width_hint() {
        let refs = extract_image_refs("![fig](/a/b.png#w=480)");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].path, "/a/b.png", "the #w= fragment is a hint, not part of the path");
        assert_eq!(refs[0].width, Some(480));
    }

    #[test]
    fn image_refs_skip_non_images_and_dedupe() {
        let refs = extract_image_refs("![doc](/notes.md) ![a](/p.png) ![a](/p.png)");
        assert_eq!(refs.len(), 1, "markdown links are not images, repeats collapse: {refs:?}");
        assert_eq!(refs[0].path, "/p.png");
    }

    #[test]
    fn image_refs_allow_remote_and_api_urls() {
        let refs = extract_image_refs("![r](https://x.test/a) ![l](/api/asset?path=y)");
        assert_eq!(refs.len(), 2, "{refs:?}");
    }

    #[test]
    fn image_refs_are_capped() {
        let s = (0..40)
            .map(|i| format!("![{i}](/i{i}.png)"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(extract_image_refs(&s).len() <= 24, "a runaway output must not flood the stream");
    }

    #[test]
    fn image_refs_survive_a_truncated_result() {
        // Even when `truncate_output` keeps only the head, the ref must exist:
        // this is exactly what broke before (the marker sat past the cut).
        let raw = format!(
            "{}image: ![s](/tmp/close_screens/x.png)\n",
            "padding ".repeat(2000)
        );
        let preview = crate::events::truncate_output(&raw);
        assert!(!preview.contains("![s]"), "preview alone would have lost the image");
        assert_eq!(extract_image_refs(&raw).len(), 1, "extraction uses the raw result");
    }

    use super::*;

    #[test]
    fn step_done_marker_is_stripped() {
        let mut buf = "Step 1 done.[STEP_DONE:1] Now step 2.".to_string();
        let mut output = String::new();
        let mut steps = Vec::new();
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert_eq!(steps, vec![1]);
        assert!(!output.contains("[STEP_DONE:"));
        assert!(output.contains("Step 1 done."));
        assert!(output.contains("Now step 2."));
        assert!(buf.is_empty());
    }

    #[test]
    fn step_done_marker_split_across_chunks() {
        let mut buf = "before[STEP_DONE:".to_string();
        let mut output = String::new();
        let mut steps = Vec::new();
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert!(steps.is_empty());
        assert!(output.is_empty());
        assert!(!buf.is_empty());
        buf.push_str("3] after");
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert_eq!(steps, vec![3]);
        assert_eq!(output, "before after");
    }

    #[test]
    fn project_instruction_reminder_reads_agents_md() {
        let dir = std::env::temp_dir().join(format!("close-inst-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Always run tests before committing.").unwrap();
        let s = project_instruction_reminder(dir.to_str().unwrap());
        assert!(s.contains("AGENTS.md"), "file name in reminder: {s}");
        assert!(s.contains("Always run tests before committing."), "content injected: {s}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_instruction_reminder_prefers_agents_over_the_legacy_file() {
        let dir = std::env::temp_dir().join(format!("close-inst-test2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "agents rules").unwrap();
        std::fs::write(dir.join("LEGACY.md"), "legacy rules").unwrap();
        let s = project_instruction_reminder(dir.to_str().unwrap());
        assert!(s.contains("agents rules"));
        assert!(!s.contains("legacy rules"), "AGENTS.md must win: {s}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_instruction_reminder_empty_when_absent() {
        let dir = std::env::temp_dir().join(format!("close-inst-test3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(project_instruction_reminder(dir.to_str().unwrap()).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_overflow_clears_tool_results_until_fit() {
        let mut msgs = vec![
            ChatMessage::system("SYS"),
            ChatMessage::tool("t1", "python_exec", filler(12_000)),
            ChatMessage::tool("t2", "web_search", filler(12_000)),
            ChatMessage::user("current user q"),
        ];
        let pruned = prune_overflow(&mut msgs, 20_000);
        assert!(pruned, "oversized tool results must be pruned");
        assert!(estimate_chat(&msgs) <= 20_000, "fits after pruning: {}", estimate_chat(&msgs));
        assert!(msgs.iter().any(|m| m.role == Role::Tool && m.content == "[Old tool result content cleared]"));
        assert!(msgs[0].role == Role::System && msgs[0].content == "SYS", "system prompt intact");
    }

    #[test]
    fn prune_overflow_drops_oldest_but_preserves_tail_and_system() {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("SYS")];
        for i in 0..12 {
            msgs.push(ChatMessage::user(format!("round {i} user ") + &"x".repeat(20_000)));
            msgs.push(ChatMessage::assistant(format!("round {i} asst ") + &"y".repeat(20_000)));
        }
        let before = msgs.len();
        let est_before = estimate_chat(&msgs);
        assert!(est_before > 40_000, "fixture must be huge (got {est_before})");
        let pruned = prune_overflow(&mut msgs, 20_000);
        assert!(pruned, "overflow must prune");
        assert!(msgs.len() < before, "oldest rounds dropped");
        assert!(msgs[0].role == Role::System && msgs[0].content == "SYS", "system prompt never dropped");
        // P27: pruning must get the request into the usable window (not stop at
        // a fixed 40k floor), and the newest rounds are preserved.
        assert!(estimate_chat(&msgs) <= 20_000, "fits usable: {}", estimate_chat(&msgs));
        assert_eq!(msgs.last().map(|m| m.role.clone()), Some(Role::Assistant), "newest tail preserved");
        assert!(estimate_chat(&msgs) < est_before, "still smaller than before");
    }

    #[test]
    fn prune_overflow_noop_when_fits() {
        let msgs = vec![ChatMessage::system("SYS"), ChatMessage::user("hi")];
        let mut m = msgs.clone();
        assert!(!prune_overflow(&mut m, 20_000));
        assert_eq!(m.len(), msgs.len());
    }

    #[test]
    fn prune_overflow_small_window_fits_usable() {
        // P27 fix (H9): with a small usable budget (4k local model), pruning
        // must be able to go below `usable` instead of stopping at the fixed
        // 20k floor and overflowing forever.
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("SYS")];
        for i in 0..60 {
            msgs.push(ChatMessage::user(format!("round {i} ") + &"x".repeat(1_200)));
            msgs.push(ChatMessage::assistant(format!("round {i} ") + &"y".repeat(1_200)));
        }
        assert!(estimate_chat(&msgs) > 4_000, "fixture huge (got {})", estimate_chat(&msgs));
        let pruned = prune_overflow(&mut msgs, 4_000);
        assert!(pruned, "small usable must still prune");
        assert!(estimate_chat(&msgs) <= 4_000, "fits the 4k window: {}", estimate_chat(&msgs));
        assert_eq!(msgs[0].role, Role::System, "system prompt preserved");
        assert_eq!(msgs.last().map(|m| m.role.clone()), Some(Role::Assistant), "newest tail preserved");
    }

    #[test]
    fn calibration_factor_scales_and_clamps() {
        assert_eq!(calibration_factor(0, 0), 1.0);
        assert_eq!(calibration_factor(1_000, 0), 1.0);
        assert!((calibration_factor(1_000, 2_000) - 2.0).abs() < 1e-9);
        assert!((calibration_factor(1_000, 500) - 0.5).abs() < 1e-9);
        assert!((calibration_factor(1_000, 10_000) - 3.0).abs() < 1e-9, "clamped to max 3");
        assert!((calibration_factor(1_000, 100) - 0.5).abs() < 1e-9, "clamped to min 0.5");
    }

    #[test]
    fn serialize_history_for_compaction_formats_open_code_style() {
        use crate::dto::HistoryEntry;
        let big_tool = "tool output line".repeat(300); // ~4500 chars > 2000
        let entries = [HistoryEntry { id: 1, role: "system".into(), content: "## prior-summary\nold summary".into(), ts: "t1".into(), tool_summary: None, seq: 1, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 2, role: "user".into(), content: "first question".into(), ts: "t2".into(), tool_summary: None, seq: 2, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 3, role: "tool".into(), content: big_tool.clone(), ts: "t3".into(), tool_summary: None, seq: 3, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 4, role: "assistant".into(), content: "answer content".into(), ts: "t4".into(), tool_summary: None, seq: 4, attachments: Vec::new(), reasoning: None }];
        let s = serialize_history_for_compaction(&entries.iter().collect::<Vec<_>>());
        assert!(s.contains("[User]: first question"), "user serialized");
        assert!(s.contains("[Assistant]: answer content"), "assistant serialized");
        assert!(s.contains("[Tool result]: tool output line"), "tool serialized");
        assert!(s.contains("[truncated]"), "oversized tool output truncated");
        assert!(!s.contains("## prior-summary"), "system marker row excluded (carried in <prior-summary>)");
        assert!(s.chars().count() < big_tool.chars().count(), "truncated output stays small");
    }

    #[test]
    fn invalid_step_done_marker_stays_visible() {
        let mut buf = "oops [STEP_DONE:xyz] tail".to_string();
        let mut output = String::new();
        let mut steps = Vec::new();
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert!(steps.is_empty());
        assert!(output.contains("[STEP_DONE:xyz]"));
    }

    #[test]
    fn trailing_bracket_is_held() {
        let mut buf = "abc[".to_string();
        let mut output = String::new();
        let mut steps = Vec::new();
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert_eq!(output, "abc");
        assert_eq!(buf, "[");
        buf.push_str("zz");
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert_eq!(output, "abc[zz");
        assert!(buf.is_empty());
    }

    #[test]
    fn partial_marker_prefix_handles_multibyte_tail() {
        // Non-ASCII fixture on purpose: the test needs real multi-byte (CJK) tail
        // bytes to verify that partial-marker stripping never splits a char.
        let mut buf = "I'll help you".to_string();
        let mut output = String::new();
        let mut steps = Vec::new();
        extract_step_done(&mut buf, &mut output, &mut steps);
        assert_eq!(output, "I'll help you");
        assert!(buf.is_empty());
        let mut buf2 = "helping[ST".to_string();
        let mut out2 = String::new();
        let mut steps2 = Vec::new();
        extract_step_done(&mut buf2, &mut out2, &mut steps2);
        assert_eq!(out2, "helping");
        assert_eq!(buf2, "[ST");
        buf2.push_str("EP_DONE:5] done");
        extract_step_done(&mut buf2, &mut out2, &mut steps2);
        assert_eq!(steps2, vec![5]);
        assert_eq!(out2, "helping done");
        assert!(buf2.is_empty());
    }

    #[test]
    fn partial_done_len_holds_only_marker_prefix() {
        // These verify that a trailing non-ASCII (CJK) word is not mistaken for a
        // partial "[DONE]" marker prefix.
        // A trailing word must NOT be held back (it caused mid-word splitting at
        // tool boundaries).
        assert_eq!(partial_done_len("workspace self_evolve persistence"), 0);
        // Genuine split-marker prefixes are held back.
        assert_eq!(partial_done_len("text[D"), 2);
        assert_eq!(partial_done_len("text[DO"), 3);
        assert_eq!(partial_done_len("text[DONE"), 5);
        // The full marker is not a *strict* prefix.
        assert_eq!(partial_done_len("text[DONE]"), 0);
        // No marker at all.
        assert_eq!(partial_done_len(""), 0);
        assert_eq!(partial_done_len("whole dashboard"), 0);
    }

    #[test]
    fn done_marker_split_across_chunks_reassembles() {
        // M8: "[DO" + "NE]" split across two deltas must reassemble and strip.
        // Non-ASCII fixture on purpose: real multi-byte output text around the marker.
        let mut done_tail = String::new();
        let emit = |tail: &mut String, text: &str, out: &mut String| {
            let mut comb = String::new();
            comb.push_str(tail);
            comb.push_str(text);
            let stripped = comb.replace("[DONE]", "");
            let hold = partial_done_len(&stripped);
            let keep = stripped.len() - hold;
            *tail = stripped[keep..].to_string();
            out.push_str(&stripped[..keep]);
        };
        let mut out = String::new();
        emit(&mut done_tail, "this is the end of the full answer[D", &mut out);
        assert_eq!(done_tail, "[D");
        emit(&mut done_tail, "ONE]", &mut out);
        assert_eq!(out, "this is the end of the full answer");
        assert!(done_tail.is_empty());
        assert!(!out.contains("[DONE]"));
    }

    #[test]
    fn tool_boundary_does_not_split_cjk_word() {
        // Simulate a word spanning a tool call: the tail must not hold back
        // real content across the boundary, so partial_text stays complete.
        let mut done_tail = String::new();
        // Non-ASCII fixture on purpose: a CJK word must survive the tool boundary.
        let mut partial = String::new();
        let feed = |tail: &mut String, text: &str, partial: &mut String| {
            let mut comb = String::new();
            comb.push_str(tail);
            comb.push_str(text);
            let stripped = comb.replace("[DONE]", "");
            let hold = partial_done_len(&stripped);
            let keep = stripped.len() - hold;
            *tail = stripped[keep..].to_string();
            partial.push_str(&stripped[..keep]);
        };
        // Segment 1, then a tool boundary (no text delta), then segment 2.
        feed(&mut done_tail, "tools include self_evolve, persist", &mut partial);
        assert!(done_tail.is_empty(), "no [DONE] prefix -> nothing held back");
        feed(&mut done_tail, ", tetris.html and the dashboard", &mut partial);
        feed(&mut done_tail, "[DONE]", &mut partial);
        let expected = "tools include self_evolve, persist, tetris.html and the dashboard";
        assert_eq!(partial, expected);
        assert!(done_tail.is_empty());
    }

    #[test]
    fn allowlist_rule_roundtrips_in_config() {
        let rule = format!("test_rule_{}", uuid::Uuid::new_v4());
        let mut cfg = close_core::config::Config::default();
        let mut m = cfg.model.clone().unwrap_or_default();
        m.allowlist.push(rule.clone());
        cfg.model = Some(m);
        let raw = serde_json::to_string(&cfg).unwrap();
        let parsed: close_core::config::Config = serde_json::from_str(&raw).unwrap();
        assert!(parsed.model.unwrap().allowlist.contains(&rule));
    }

    #[test]
    fn attachment_note_lists_all_files_and_embeds_text() {
        use crate::dto::AttachmentRef;
        let atts = vec![
            AttachmentRef { path: "C:/tmp/a.png".into(), name: "a.png".into(), mime: "image/png".into(), size: 10, text: None, kind: Some("image".into()) },
            AttachmentRef { path: "C:/tmp/report.pdf".into(), name: "report.pdf".into(), mime: "application/pdf".into(), size: 100, text: Some("EXTRACTED PDF BODY".into()), kind: Some("pdf".into()) },
        ];
        let note = build_attachment_note(&atts).unwrap();
        assert!(note.contains("report.pdf"), "{note}");
        assert!(note.contains("EXTRACTED PDF BODY"), "extracted text must be embedded: {note}");
        assert!(note.contains("a.png"), "images are listed too: {note}");
        // An empty list produces no note.
        assert!(build_attachment_note(&[]).is_none());
    }

    #[test]
    fn enrich_infers_mime_and_extracts_text() {
        use crate::dto::AttachmentRef;
        // Missing/generic MIME + uppercase extension → inferred image MIME.
        let img = AttachmentRef { path: "x".into(), name: "Photo.PNG".into(), mime: "application/octet-stream".into(), size: 1, text: None, kind: None };
        let e = enrich_attachments(&[img]);
        assert_eq!(e[0].mime, "image/png");
        assert_eq!(e[0].kind.as_deref(), Some("image"));

        // A real text file gets extracted into `text`.
        let dir = std::env::temp_dir().join(format!("close_enrich_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("notes.csv");
        std::fs::write(&f, "a,b\n1,2\n").unwrap();
        let csv = AttachmentRef { path: f.to_string_lossy().to_string(), name: "notes.csv".into(), mime: "application/octet-stream".into(), size: 8, text: None, kind: None };
        let e2 = enrich_attachments(&[csv]);
        assert!(e2[0].text.as_deref().unwrap_or("").contains("1,2"), "{:?}", e2[0].text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vision_content_reads_uploaded_image() {
        let png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
        let dir = std::env::temp_dir().join(format!("close_vision_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.png");
        std::fs::write(&path, &png).unwrap();
        let v = image_vision_content(path.to_string_lossy().as_ref(), "image/png").unwrap();
        assert!(v.mime == "image/png");
        assert!(!v.base64.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_window_keeps_recent_rounds_plus_gist_header() {        use crate::dto::HistoryEntry;
        // 15 rounds: user/assistant pairs. Round 1 is the oldest.
        let mut history: Vec<HistoryEntry> = Vec::new();
        for i in 1..=15i64 {
            history.push(HistoryEntry {
                id: (i * 2 - 1) as u64,
                role: "user".into(),
                content: format!("round {} user question", i),
                ts: format!("t{}", i),
                tool_summary: None,
                seq: i * 2 - 1,
                attachments: Vec::new(),
                reasoning: None,
            });
            history.push(HistoryEntry {
                id: (i * 2) as u64,
                role: "assistant".into(),
                content: format!("round {} assistant answer", i),
                ts: format!("t{}", i),
                tool_summary: None,
                seq: i * 2,
                attachments: Vec::new(),
                reasoning: None,
            });
        }
        let current_user = "round 16 new question";

        // P21 task 5: under the Auto-Compact threshold, ALL rounds stay on the
        // desk (no summary). 128k context window, ~400 tokens total.
        let (messages, compaction) = build_history_messages_with_window("SYS", "organize downloads folder", &history, current_user, 128_000, None, 1.0, 4_096);
        assert!(compaction.is_none(), "under threshold — no compaction summary");

        // Gist header present right after system.
        assert!(messages.iter().any(|m| matches!(m.role, close_core::provider::Role::System) && m.content.contains("[current gist] organize downloads folder")), "gist header missing: {messages:?}");

        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 15 user question"), "recent round present");
        assert!(text.contains("round 1 user question"), "no compact — old round also present");

        // Current user appended exactly once (no duplicate).
        let current_count = messages.iter().filter(|m| m.content == current_user).count();
        assert_eq!(current_count, 1, "current user must appear exactly once");
    }

    #[test]
    fn summarize_older_clears_tool_outputs() {
        use crate::dto::HistoryEntry;
        let u = HistoryEntry { id: 1, role: "user".into(), content: "earlier user question".into(), ts: "t1".into(), tool_summary: None, seq: 1, attachments: Vec::new(), reasoning: None };
        let a = HistoryEntry { id: 2, role: "assistant".into(), content: "earlier assistant answer".into(), ts: "t2".into(), tool_summary: None, seq: 2, attachments: Vec::new(), reasoning: None };
        let t = HistoryEntry { id: 3, role: "tool".into(), content: "python_exec ok".into(), ts: "t3".into(), tool_summary: None, seq: 3, attachments: Vec::new(), reasoning: None };
        let older = vec![&u, &a, &t];
        let summary = summarize_older(&older);
        assert!(summary.contains("earlier user question"));
        assert!(summary.contains("earlier assistant answer"));
        assert!(summary.contains("[Old tool result cleared]"), "tool outputs must be cleared: {summary}");
        assert!(!summary.contains("python_exec ok"), "raw tool output must not leak: {summary}");
    }

    #[test]
    fn chained_compaction_evicts_tail_keeps_summary_and_tool_cleared() {
        use crate::dto::HistoryEntry;
        // Many rounds with chunky content, tiny context window — Auto-Compact
        // MUST fire AND exceed the 8k tail budget (so something is evicted).
        let mut history: Vec<HistoryEntry> = Vec::new();
        // A very long OLD tool result that must never leak into the summary.
        history.push(HistoryEntry { id: 1, role: "tool".into(), content: "python_exec output with secret=abc123 long trace".repeat(60), ts: "t0".into(), tool_summary: None, seq: 1, attachments: Vec::new(), reasoning: None });
        for i in 1..=60i64 {
            let c = format!("round {i} user question (covers important requirement detail number {i})").repeat(40);
            history.push(HistoryEntry { id: (i * 2 + 1) as u64, role: "user".into(), content: c.clone(), ts: format!("t{i}"), tool_summary: None, seq: i * 2 + 1, attachments: Vec::new(), reasoning: None });
            history.push(HistoryEntry { id: (i * 2 + 2) as u64, role: "assistant".into(), content: format!("round {i} assistant answer (performed the relevant actions)").repeat(40), ts: format!("t{i}"), tool_summary: None, seq: i * 2 + 2, attachments: Vec::new(), reasoning: None });
        }
        let current_user = "round 61 new question";

        let (messages, compaction) = build_history_messages_with_window("SYS", "organize downloads folder", &history, current_user, 4_000, None, 1.0, 4_096);
        assert!(compaction.is_some(), "over threshold — compaction request returned");
        let req = compaction.unwrap();
        assert!(req.fallback.contains("## UPDATE_INSTRUCTIONS"), "chained instructions stamped: {}", req.fallback);
        assert!(req.fallback.contains("round 1 user question"), "old rounds folded into facts");
        assert!(req.fallback.contains("[Old tool result cleared]"), "tool output cleared");
        assert!(!req.fallback.contains("secret=abc123"), "raw tool output must not leak: {}", req.fallback);

        // P26: the serialized head feeds the LLM summarizer.
        assert!(req.conversation.contains("[User]: round 1 user question"), "user entry serialized");
        assert!(req.conversation.contains("[Assistant]: round 1 assistant answer"), "assistant entry serialized");
        assert!(req.conversation.contains("[Tool result]: python_exec output with secret=abc123"), "tool result serialized (truncated)");
        assert!(req.conversation.contains("[truncated]"), "oversized tool output truncated");
        assert!(!req.conversation.contains("[User]: round 60 user question"), "recent tail not serialized");
        assert!(req.previous_summary.is_none(), "first compaction has no prior summary");

        // Recent tail present in the request; oldest FULL content evicted
        // (only its 80-char summary line survives).
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 60 user question"), "tail kept in request");
        assert!(text.contains("earlier conversation, summarized"), "summary injected");
        assert!(!text.contains(&history[1].content), "oldest round's full content evicted from request");
        assert!(!text.contains("secret=abc123"), "tool output absent from request");

        // Current user appended exactly once.
        assert_eq!(messages.iter().filter(|m| m.content == current_user).count(), 1);
    }

    #[test]
    fn prior_summary_carried_forward_when_no_new_compaction() {
        use crate::dto::HistoryEntry;
        // A prior chained summary (role=system) + a few recent rounds, small
        // enough to stay under the threshold. The system row must be dropped by
        // push_history_entry and re-injected exactly once via the chain.
        let history = vec![
            HistoryEntry { id: 1, role: "system".into(), content: "## prior-summary\nold work archived".into(), ts: "t1".into(), tool_summary: None, seq: 1, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 2, role: "user".into(), content: "small question".into(), ts: "t2".into(), tool_summary: None, seq: 2, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 3, role: "assistant".into(), content: "resolved".into(), ts: "t3".into(), tool_summary: None, seq: 3, attachments: Vec::new(), reasoning: None },
        ];
        let (messages, compaction) = build_history_messages_with_window("SYS", "current gist", &history, "new question", 128_000, None, 1.0, 4_096);
        assert!(compaction.is_none(), "no new summary under threshold");
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("[prior conversation summary]"), "chain kept alive: {text}");
        assert_eq!(text.matches("old work archived").count(), 1, "prior injected exactly once (raw system row dropped)");
        assert_eq!(messages.iter().filter(|m| m.content == "new question").count(), 1);
    }

    #[test]
    fn turn_outcome_rows_are_not_injected_as_prior_summary() {
        use crate::dto::HistoryEntry;
        // v5.3.1 (B-06): every settled GUI turn appends a role=system
        // [turn-outcome] JSON row. It must never be promoted to
        // [prior conversation summary] in the next request.
        let history = vec![
            HistoryEntry { id: 1, role: "user".into(), content: "remember ORANGE".into(), ts: "t1".into(), tool_summary: None, seq: 1, attachments: Vec::new(), reasoning: None },
            HistoryEntry { id: 2, role: "assistant".into(), content: "noted".into(), ts: "t2".into(), tool_summary: None, seq: 2, attachments: Vec::new(), reasoning: None },
            HistoryEntry {
                id: 3,
                role: "system".into(),
                content: r#"[turn-outcome]{"type":"turn_outcome","terminal":"done","evidence":{"files":[],"commands":[],"notes":[]}}"#.into(),
                ts: "t3".into(),
                tool_summary: None,
                seq: 3,
                attachments: Vec::new(),
                reasoning: None,
            },
        ];
        let (messages, compaction) = build_history_messages_with_window(
            "SYS", "", &history, "second question", 128_000, None, 1.0, 4_096,
        );
        assert!(compaction.is_none(), "tiny history needs no compaction");
        let text = messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text.contains("[prior conversation summary]"),
            "turn-outcome row must not be injected as prior summary: {text}"
        );
        assert!(
            !text.contains("[turn-outcome]") && !text.contains("turn_outcome"),
            "internal outcome JSON must not reach the model: {text}"
        );
        assert!(text.contains("remember ORANGE"), "real prior turn preserved: {text}");
        assert_eq!(messages.iter().filter(|m| m.content == "second question").count(), 1);
    }

    #[test]
    fn context_window_resolves_through_for_provider_for_profile_ids() {
        use close_core::config::{Config, ModelConfig, ModelProfile};
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig {
            active_profile: Some("alpha".into()),
            context_window: Some(64_000),
            ..Default::default()
        });
        cfg.profiles.push(ModelProfile {
            name: "alpha".into(),
            context_window: 100_000,
            ..Default::default()
        });
        cfg.profiles.push(ModelProfile {
            name: "beta".into(),
            context_window: 250_000,
            ..Default::default()
        });
        // Runtime provider ids carry the profile: prefix; for_provider takes the
        // bare name. Both spellings must resolve to the provider's own window.
        assert_eq!(context_window_for_provider(&cfg, "profile:beta"), 250_000);
        assert_eq!(context_window_for_provider(&cfg, "beta"), 250_000);
        assert_eq!(context_window_for_provider(&cfg, "profile:alpha"), 100_000);
        assert_eq!(context_window_for_provider(&cfg, "user-model"), 64_000);
    }

    #[test]
    fn session_title_generation_is_backgrounded_and_timeout_bounded() {
        use close_core::provider::{ChatRequest, ChatResponse, ModelProvider};
        struct SlowTitle;
        impl ModelProvider for SlowTitle {
            fn id(&self) -> &str {
                "slow-title"
            }
            fn model(&self) -> &str {
                "slow-title-model"
            }
            fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
                std::thread::sleep(std::time::Duration::from_millis(500));
                Ok(ChatResponse::text("slow title"))
            }
        }
        let dir = std::env::temp_dir().join(format!("close_title_bg_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::Db::open_at(&dir.join("t.db")).unwrap();
        let state = Arc::new(crate::state::ServerState::headless(db));
        state.db.create_session("s-title", "New chat", "t0").unwrap();
        let providers = Arc::new(ProviderRegistry::new());
        providers.register(SlowTitle);

        let chat_req = ChatRequest {
            model: "slow-title-model".into(),
            messages: vec![ChatMessage::user("title")],
            tools: vec![],
            max_tokens: Some(32),
            temperature: Some(0.3),
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        // The strict deadline must return None quickly, well before the slow
        // provider answers.
        let started = std::time::Instant::now();
        let got = request_title_with_timeout(
            providers.get("slow-title").expect("provider"),
            chat_req,
            std::time::Duration::from_millis(80),
        );
        let elapsed = started.elapsed();
        assert!(got.is_none(), "timed-out title request must return no title: {got:?}");
        assert!(
            elapsed < std::time::Duration::from_millis(300),
            "title timeout must fire promptly, took {elapsed:?}"
        );

        // Scheduling the title job must not block the caller (the turn thread
        // used to await provider.chat here before kernel.end/state.end_turn).
        let started = std::time::Instant::now();
        maybe_generate_session_title(&state, &providers, "slow-title", "s-title", "hello", "world");
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "maybe_generate_session_title must return immediately, took {elapsed:?}"
        );

        let mut title = String::new();
        for _ in 0..80 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if let Ok(t) = state.db.session_title("s-title") {
                title = t;
            }
            if title == "slow title" {
                break;
            }
        }
        assert_eq!(title, "slow title", "background title job completes and renames the session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overflow_retry_uses_tighter_window() {
        // force_keep_tokens compacts even when the total is tiny, and uses the
        // tighter budget —proof the overflow-retry path can produce a smaller
        // request.
        use crate::dto::HistoryEntry;
        let history: Vec<HistoryEntry> = (1..=8i64)
            .map(|i| HistoryEntry { id: i as u64, role: "user".into(), content: format!("round {i} ") + &filler(1_500), ts: format!("t{i}"), tool_summary: None, seq: i, attachments: Vec::new(), reasoning: None })
            .collect();
        let (_, normal) = build_history_messages_with_window("SYS", "", &history, "current", 128_000, None, 1.0, 4_096);
        assert!(normal.is_none(), "small history fits, no compaction");

        // Forced compaction on the same history produces a summary (older>0).
        let (msgs, forced) = build_history_messages_with_window("SYS", "", &history, "current", 128_000, Some(4_000), 1.0, 4_096);
        assert!(forced.is_some(), "forced compaction fires");
        assert!(msgs.iter().any(|m| m.content.contains("earlier conversation, summarized")));
    }

    #[test]
    fn extract_escalate_parses_decisions() {
        use close_core::process_registry::EscalateDecision;
        let mut buf = "[ESCALATE:kill] rest of text".to_string();
        assert_eq!(extract_escalate(&mut buf), Some(EscalateDecision::Kill));
        assert_eq!(buf, " rest of text");

        let mut buf = "[ESCALATE:extend]".to_string();
        assert_eq!(extract_escalate(&mut buf), Some(EscalateDecision::Extend));
        assert!(buf.is_empty());

        let mut buf = "[ESCALATE:pivot] x".to_string();
        assert_eq!(extract_escalate(&mut buf), Some(EscalateDecision::Pivot));

        let mut buf = "no marker here".to_string();
        assert_eq!(extract_escalate(&mut buf), None);
        assert_eq!(buf, "no marker here");
    }

    fn he(id: u64, role: &str, content: &str, seq: i64) -> crate::dto::HistoryEntry {
        crate::dto::HistoryEntry { id, role: role.into(), content: content.into(), ts: format!("t{seq}"), tool_summary: None, seq, attachments: Vec::new(), reasoning: None }
    }

    fn he_reasoning(id: u64, role: &str, content: &str, seq: i64, reasoning: &str) -> crate::dto::HistoryEntry {
        let mut e = he(id, role, content, seq);
        e.reasoning = Some(reasoning.into());
        e
    }

    #[test]
    fn v102_reasoning_echo_only_for_two_most_recent_assistant_turns() {
        let h = [
            he_reasoning(1, "assistant", "old answer", 1, "old thinking"),
            he(2, "user", "q2", 2),
            he_reasoning(3, "assistant", "mid answer", 3, "mid thinking"),
            he(4, "user", "q3", 4),
            he_reasoning(5, "assistant", "new answer", 5, "new thinking"),
        ];
        let refs: Vec<&crate::dto::HistoryEntry> = h.iter().collect();
        let ids = reasoning_echo_ids(&refs);
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&3) && ids.contains(&5));
        assert!(!ids.contains(&1), "oldest thinking is stale, not echoed");

        let mut msgs = Vec::new();
        for e in &refs {
            push_history_entry(&mut msgs, e, ids.contains(&e.id));
        }
        let assistant: Vec<&ChatMessage> = msgs.iter().filter(|m| matches!(m.role, close_core::provider::Role::Assistant)).collect();
        assert!(assistant[0].content.contains("old answer") && !assistant[0].content.contains("old thinking"));
        assert!(assistant[1].content.contains("mid thinking"));
        assert!(assistant[2].content.contains("new thinking"));
        assert!(assistant[2].content.contains("[private reasoning from this turn"));
    }

    #[test]
    fn v102_reasoning_echo_is_capped() {
        let long = "x".repeat(5000);
        let e = he_reasoning(1, "assistant", "answer", 1, &long);
        let mut msgs = Vec::new();
        push_history_entry(&mut msgs, &e, true);
        let echoed = msgs[0].content.len();
        assert!(echoed < 2000, "echo must be capped, got {echoed}");
        assert!(msgs[0].content.contains("[private reasoning"));
    }

    #[test]
    fn v102_no_reasoning_no_echo_marker() {
        let e = he(1, "assistant", "plain answer", 1);
        let mut msgs = Vec::new();
        push_history_entry(&mut msgs, &e, true);
        assert!(!msgs[0].content.contains("[private reasoning"));
        assert_eq!(msgs[0].content, "plain answer");
    }

    /// v1.0.101: size fixtures in TOKENS, not bytes. Repeated single characters
    /// merge into very few real BPE tokens, so byte-sized fixtures silently
    /// change meaning whenever the estimator improves. This helper guarantees
    /// at least `target_tokens` under whichever counter is active.
    fn filler(target_tokens: usize) -> String {
        let unit = "the quick brown fox jumps over the lazy dog ";
        let per = estimate_tokens(unit).max(1);
        unit.repeat(target_tokens.div_ceil(per))
    }

    fn ultra_rounds(n: i64, per_entry_bytes: usize) -> Vec<crate::dto::HistoryEntry> {
        let mut out = Vec::with_capacity((n * 2) as usize);
        for i in 1..=n {
            out.push(he((i * 2 - 1) as u64, "user", &(format!("round {i} user ") + &"x".repeat(per_entry_bytes)), i * 2 - 1));
            out.push(he((i * 2) as u64, "assistant", &(format!("round {i} asst ") + &"y".repeat(per_entry_bytes)), i * 2));
        }
        out
    }

    #[test]
    fn ultra_long_history_fits_after_compact_large_window() {
        let history = ultra_rounds(300, 3_008);
        let total: u64 = history.iter().map(|e| estimate_tokens(&e.content) as u64 + 1).sum();
        assert!(total > 200_000, "fixture must be huge (got {total})");
        let current_user = "round 301 ultra long task input";

        let (mut messages, compaction) = build_history_messages_with_window("SYS", "ultra long task", &history, current_user, 128_000, None, 1.0, 4_096);
        assert!(compaction.is_some(), "over threshold — compaction must fire");
        let usable = 128_000u64 - 4_096;
        let pruned = prune_overflow(&mut messages, usable);
        let est = estimate_chat(&messages);
        assert!(est <= usable, "final request must fit usable {usable}: {est}");
        assert!(messages[0].role == Role::System, "system prompt preserved");
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 300 user"), "newest round kept");
        assert!(text.contains("earlier conversation, summarized"), "old rounds summarized");
        assert!(!text.contains(&history[0].content), "oldest full content evicted from request");
        assert_eq!(messages.iter().filter(|m| m.content == current_user).count(), 1, "current user exactly once");
        assert!(!pruned, "build output already fits usable (no hard-prune needed)");
    }

    #[test]
    fn mega_history_million_window_fits() {
        let history = ultra_rounds(3000, 3_008);
        let current_user = "million-window long task";
        let (mut messages, compaction) = build_history_messages_with_window("SYS", "mega", &history, current_user, 1_000_000, None, 1.0, 8_192);
        assert!(compaction.is_some(), "1.7M tokens must compact");
        let usable = 1_000_000u64 - 8_192;
        prune_overflow(&mut messages, usable);
        let est = estimate_chat(&messages);
        assert!(est <= usable, "request fits 1M window: {est}");
        assert!(messages[0].role == Role::System, "system prompt preserved");
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 3000 user"), "newest round kept");
        assert!(text.contains("earlier conversation, summarized"), "summarized");
        assert!(!text.contains(&history[0].content), "oldest full content evicted");
        assert_eq!(messages.iter().filter(|m| m.content == current_user).count(), 1);
    }

    #[test]
    fn small_window_8k_ultra_long_fits() {
        let history = ultra_rounds(120, 3_008);
        let current_user = "ultra long task on an 8k window";
        let (mut messages, compaction) = build_history_messages_with_window("SYS", "", &history, current_user, 8_192, None, 1.0, 2_048);
        assert!(compaction.is_some(), "120k tokens on 8k window must compact");
        let usable = 8_192u64 - 2_048;
        prune_overflow(&mut messages, usable);
        let est = estimate_chat(&messages);
        assert!(est <= usable, "request must fit the 8k usable window {usable}: {est}");
        assert!(messages[0].role == Role::System, "system prompt preserved");
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 120 user"), "newest round kept");
        assert!(text.contains("earlier conversation, summarized"), "old rounds summarized");
        assert!(!text.contains(&history[0].content), "oldest full content evicted");
        assert_eq!(messages.iter().filter(|m| m.content == current_user).count(), 1);
    }

    #[test]
    fn tiny_window_system_over_budget_preserves_system_and_input() {
        let system_prompt = "SYS-long-task-rules ".repeat(1500);
        let history = ultra_rounds(20, 3_008);
        let current_user = "current user input";
        let (mut messages, compaction) = build_history_messages_with_window(&system_prompt, "", &history, current_user, 4_096, None, 1.0, 2_048);
        assert!(compaction.is_some(), "huge system + history must compact");
        let usable = 4_096u64 - 2_048;
        prune_overflow(&mut messages, usable);
        assert!(messages[0].role == Role::System && messages[0].content == system_prompt, "system prompt fully preserved");
        assert_eq!(messages.last().map(|m| m.content.clone()), Some(current_user.to_string()), "current input never dropped");
        assert_eq!(messages.len(), 2, "everything non-system except the live input is pruned when the system prompt alone exceeds usable");
    }

    #[test]
    fn prune_stops_at_usable_not_overpruned_floor() {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("SYS")];
        for i in 0..200 {
            msgs.push(ChatMessage::user(format!("round {i} user ") + &filler(3_008)));
            msgs.push(ChatMessage::assistant(format!("round {i} asst ") + &filler(3_008)));
        }
        msgs.push(ChatMessage::user("live input"));
        assert!(estimate_chat(&msgs) > 300_000, "fixture huge: {}", estimate_chat(&msgs));
        let usable = 128_000u64 - 4_096;
        let pruned = prune_overflow(&mut msgs, usable);
        assert!(pruned, "must prune");
        let est = estimate_chat(&msgs);
        assert!(est <= usable, "fits usable {usable}: {est}");
        assert!(est > 20_000, "large windows must stop at usable, NOT over-prune to the 20k floor: {est}");
        assert!(msgs[0].role == Role::System && msgs[0].content == "SYS", "system prompt preserved");
        assert_eq!(msgs.last().map(|m| m.content.clone()), Some("live input".to_string()), "live input preserved");
    }

    #[test]
    fn prune_never_drops_current_user_input() {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("SYS")];
        for i in 0..100 {
            msgs.push(ChatMessage::user(format!("round {i} ") + &"x".repeat(3_008)));
            msgs.push(ChatMessage::assistant(format!("round {i} ") + &"y".repeat(3_008)));
        }
        msgs.push(ChatMessage::user("current input"));
        let pruned = prune_overflow(&mut msgs, 2);
        assert!(pruned, "must prune");
        assert_eq!(msgs[0].role, Role::System, "system preserved");
        assert_eq!(msgs.last().map(|m| m.content.clone()), Some("current input".to_string()), "current input survives even an impossible budget");
        assert_eq!(msgs.len(), 2, "only system + current input remain");
    }

    #[test]
    fn serialize_bounds_ultra_long_text_entries() {
        let u = he(1, "user", &"u".repeat(200_000), 1);
        let a = he(2, "assistant", &"a".repeat(100_000), 2);
        let t = he(3, "tool", &"t".repeat(50_000), 3);
        let entries = vec![&u, &a, &t];
        let conversation = serialize_history_for_compaction(&entries);
        assert!(conversation.contains("[truncated]"), "oversized entries must be clipped: {}", conversation.len());
        assert!(conversation.contains("[User]:") && conversation.contains("[Assistant]:") && conversation.contains("[Tool result]:"), "roles serialized");
        assert!(conversation.len() < 15_000, "compaction conversation must be bounded, got {} chars", conversation.len());
    }

    #[test]
    fn compact_then_prune_absorbs_huge_summary() {
        let mut msgs: Vec<ChatMessage> = vec![
            ChatMessage::system("SYS"),
            ChatMessage::assistant(filler(200_000)),
            ChatMessage::user("current input"),
        ];
        let usable = 128_000u64 - 4_096;
        assert!(estimate_chat(&msgs) > usable, "fixture overflow: {}", estimate_chat(&msgs));
        let pruned = prune_overflow(&mut msgs, usable);
        assert!(pruned, "huge summary must be pruned");
        assert!(estimate_chat(&msgs) <= usable, "fits after pruning: {}", estimate_chat(&msgs));
        assert!(msgs[0].role == Role::System, "system preserved");
        assert_eq!(msgs.last().map(|m| m.content.clone()), Some("current input".to_string()), "current input preserved");
    }

    #[test]
    fn calibration_factor_changes_compaction_trigger() {
        let history = ultra_rounds(60, 3_008);
        let (_, none) = build_history_messages_with_window("SYS", "", &history, "q", 128_000, None, 1.0, 4_096);
        assert!(none.is_none(), "factor 1.0 fits — no compaction");
        let (msgs, some) = build_history_messages_with_window("SYS", "", &history, "q", 128_000, None, 3.0, 4_096);
        assert!(some.is_some(), "factor 3.0 inflates total — compaction fires");
        assert!(msgs.iter().any(|m| m.content.contains("earlier conversation, summarized")), "summary injected");
    }

    #[test]
    fn prune_preserves_newest_order_suffix() {
        let mut msgs: Vec<ChatMessage> = vec![ChatMessage::system("SYS")];
        for i in 0..100 {
            msgs.push(ChatMessage::user(format!("round {i} ") + &"x".repeat(3_008)));
            msgs.push(ChatMessage::assistant(format!("round {i} ") + &"y".repeat(3_008)));
        }
        msgs.push(ChatMessage::user("q"));
        let pruned = prune_overflow(&mut msgs, 3_000);
        assert!(pruned, "must prune");
        assert!(estimate_chat(&msgs) <= 3_000, "fits: {}", estimate_chat(&msgs));
        assert!(msgs[0].role == Role::System, "system first");
        assert_eq!(msgs.last().map(|m| m.content.clone()), Some("q".to_string()), "live input last");
        let text = msgs.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 99 "), "newest round kept");
        assert!(!text.contains("round 0 "), "oldest round dropped");
        let mut seen_oldest_gap = false;
        let mut last_idx = -1i64;
        for m in msgs.iter().skip(1) {
            if let Some(rest) = m.content.strip_prefix("round ") {
                if let Some(n) = rest.split(' ').next().and_then(|s| s.parse::<i64>().ok()) {
                    assert!(n >= last_idx, "survivors keep ascending order: {n} after {last_idx}");
                    seen_oldest_gap = n > 50;
                    last_idx = n;
                }
            }
        }
        assert!(seen_oldest_gap, "middle rounds dropped (suffix survival)");
    }

    #[test]
    fn ultra_long_repeated_build_never_panics_tiny_window() {
        let history = ultra_rounds(5000, 300);
        let current_user = "q";
        let (mut messages, compaction) = build_history_messages_with_window("SYS", "", &history, current_user, 512, None, 1.0, 128);
        assert!(compaction.is_some(), "tiny window must compact");
        let usable = 512u64 - 128;
        prune_overflow(&mut messages, usable);
        assert!(estimate_chat(&messages) <= usable, "fits the tiny feasible window: {}", estimate_chat(&messages));
        assert!(messages[0].role == Role::System, "system preserved");
        assert_eq!(messages.last().map(|m| m.content.clone()), Some("q".to_string()), "input preserved");
    }

    #[test]
    fn compact_threshold_budgets_system_prompt() {
        let system_prompt = "work rules and long-term goals ".repeat(3000);
        let current_user = "next long-term task input";
        let system_cost = estimate_tokens(&system_prompt) as u64 + 1 + estimate_tokens(current_user) as u64 + 1;
        let usable = 128_000u64 - 4_096;
        // v1.0.101: size the history in tokens so the fixture straddles the
        // system-budgeted threshold under ANY estimator.
        let per_entry = (((usable - system_cost / 2) / 120) as usize).max(1);
        let mut history = Vec::new();
        for i in 1..=60i64 {
            history.push(he((i * 2 - 1) as u64, "user", &(format!("round {i} user ") + &filler(per_entry)), i * 2 - 1));
            history.push(he((i * 2) as u64, "assistant", &(format!("round {i} asst ") + &filler(per_entry)), i * 2));
        }
        let total: u64 = history.iter().map(|e| estimate_tokens(&e.content) as u64 + 1).sum();
        assert!(total <= usable, "history alone fits the raw window ({total} <= {usable})");
        assert!(total > usable - system_cost, "but history + system prompt exceeds it ({total} > {})", usable - system_cost);

        let (mut messages, compaction) = build_history_messages_with_window(&system_prompt, "", &history, current_user, 128_000, None, 1.0, 4_096);
        assert!(compaction.is_some(), "system prompt must be budgeted — compaction fires");
        prune_overflow(&mut messages, usable);
        let est = estimate_chat(&messages);
        assert!(est <= usable, "request fits after system-budgeted compaction: {est}");
        assert!(messages[0].role == Role::System && messages[0].content == system_prompt, "system prompt preserved");
        let text = messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("round 60 user"), "newest round kept");
        assert!(text.contains("earlier conversation, summarized"), "older rounds summarized instead of cold-dropped");
        assert_eq!(messages.iter().filter(|m| m.content == current_user).count(), 1);
    }

    #[test]
    fn strip_plan_complete_prefix_exact() {
        // Chinese fixture on purpose: it must match the exact PREFIX literal the
        // model emits (see strip_plan_complete), so it cannot be translated.
        // Regression: `buf[s - PREFIX.len()..s]` used to panic when the bytes
        // before [PLAN_COMPLETE: were not aligned to the CJK PREFIX boundary.
        let prefix = ["\u{8bbe}", "\u{8ba1}", "\u{6587}", "\u{6863}", "\u{5df2}", "\u{751f}", "\u{6210}", "\u{ff1a}"].concat();
        let mut buf = format!("{prefix}[PLAN_COMPLETE: docs/plan.md] tail");
        let out = strip_plan_complete(&mut buf);
        assert_eq!(out, "");
        assert_eq!(buf.trim(), "tail");
        assert!(!buf.contains("[PLAN_COMPLETE:"));
    }

    #[test]
    fn strip_plan_complete_variant_prefix_no_panic() {
        // ! (fullwidth) instead of : (colon) — old slicing could land mid-char.
        // Chinese fixture on purpose: exercises that fullwidth punctuation path.
        let prefix = ["\u{8bbe}", "\u{8ba1}", "\u{6587}", "\u{6863}", "\u{5df2}", "\u{751f}", "\u{6210}", "\u{ff01}"].concat();
        let mut buf = format!("{prefix}[PLAN_COMPLETE: a.md]");
        let out = strip_plan_complete(&mut buf);
        assert!(out.contains(&prefix), "the fullwidth-punctuation prefix stays visible");
        assert!(!buf.contains("[PLAN_COMPLETE:"));
    }

    #[test]
    fn strip_plan_complete_cjk_before_marker_no_panic() {
        // Chinese text immediately before the marker, non-PREFIX.
        // Chinese on purpose: the fixture must be real CJK bytes to test slicing.
        let mut buf = "let us start, [PLAN_COMPLETE: b.md]".to_string();
        let out = strip_plan_complete(&mut buf);
        assert!(out.contains("let us start"));
        assert!(buf.is_empty() || !buf.contains("[PLAN_COMPLETE:"));
    }
}

#[cfg(test)]
mod title_sentinel_tests {
    use super::is_untitled_title;

    #[test]
    fn default_titles_count_as_untitled() {
        // "New chat" is what `server.rs` and the schema default actually write,
        // so it MUST be in the list or the auto-title pass never runs.
        for t in ["", "   ", "new", "New", "New chat", "new chat", "UNTITLED", "\u{65b0}\u{5bf9}\u{8bdd}"] {
            assert!(is_untitled_title(t), "{t:?} must count as untitled");
        }
    }

    #[test]
    fn user_titles_are_respected() {
        for t in ["Refactor the parser", "New chat about rust", "New Chatbot", "plan the release"] {
            assert!(!is_untitled_title(t), "{t:?} must NOT be regenerated");
        }
    }
}

#[cfg(test)]
mod v103_retract_regression_tests {
    // Source-level pins, same pattern as session_cancel_also_sets_task_tokens:
    // the retract bug was a cross-file race, so the invariant is pinned where
    // each half lives.

    #[test]
    fn truncate_waits_for_the_worker_before_deleting() {
        let src = include_str!("server/sessions.rs");
        let arm = src.find("async fn api_session_truncate").expect("truncate handler gone");
        let tail = &src[arm..];
        let end = tail.find("async fn api_reasoning_get").expect("handler boundary moved");
        let body = &tail[..end];
        let wait = body.find("tokio::time::sleep").expect("settle-wait loop is gone");
        let delete = body.find("truncate_messages_from").expect("truncate call is gone");
        assert!(wait < delete, "the DELETE must run only AFTER the worker settles");
        assert!(body.contains("refresh_gist_after_truncate"),
            "the gist header must be re-derived or it leaks the retracted question");
        assert!(body.contains("ResyncNeeded"), "other windows must be told to reload");
    }

    #[test]
    fn frontend_history_reload_cannot_go_invisible() {
        let src = crate::server::app_js_source();
        let at = src.find("function loadHistory(").expect("loadHistory gone");
        let tail = &src[at..];
        let end = tail.find("function attachRetractButton(").expect("boundary moved");
        let body = &tail[..end];
        assert!(body.contains("myToken !== historyLoadToken"),
            "stale-response guard is gone: a slow reload can wipe a newer render");
        assert!(body.contains("history render failed"),
            "render-exception fallback is gone: the pane can hide while the model still reads the DB");
        // v1.0.106: the fallback must keep rendering rows through the degraded
        // path (markdown + persisted thinking), never strip the pane to plain
        // text — that is what made a replay look "broken" to the user.
        assert!(body.contains("appendDegradedEntry"),
            "the fallback must render rows via appendDegradedEntry so markdown and thinking survive");
        // Each row is isolated inside the fallback: a row that still fails may
        // drop to plain text, but it must not take the other rows with it.
        assert!(body.contains("degraded row failed"),
            "the fallback must isolate rows, not degrade the whole transcript");
        let edit = src.find("function startEdit(").expect("startEdit gone");
        let edit_tail = &src[edit..];
        let edit_end = edit_tail.find("function cancelEdit(").expect("boundary moved");
        assert!(!edit_tail[..edit_end].contains("setTimeout(resolveAndTruncate"),
            "the client-side 600ms cancel race must stay removed");
    }

    /// v1.0.106 regression: replaying an assistant row with `reasoning` used to
    /// insert the thinking block into the outer `.msg` wrapper, which is not the
    /// `.md-body`'s parent. Chromium threw NotFoundError, the whole transcript
    /// fell back to plain text (markdown unrendered, thinking gone, tool cards
    /// minimal) — the user-visible "switch away and back breaks everything".
    #[test]
    fn replayed_thinking_block_uses_the_md_body_real_parent() {
        let src = crate::server::app_js_source();
        let at = src.find("function renderOneHistoryEntry(")
            .expect("replay renderer gone");
        let tail = &src[at..];
        let end = tail.find("function appendDegradedEntry(").expect("boundary moved");
        let body = &tail[..end];
        assert!(body.contains("body.parentNode"),
            "the thinking block must be inserted relative to the .md-body's real parent");
        assert!(!body.contains("msg.insertBefore(th"),
            "inserting into the outer .msg wrapper throws NotFoundError");
        // Every entry must be isolated so one bad row cannot strip the rest.
        assert!(src.contains("renderOneHistoryEntry(entry, frag)"),
            "history replay must go through the per-entry isolated renderer");
    }
    /// v1.0.128: a running tool means the model is not the one being waited on.
    /// The bug: `sleep 600` / a long `cargo test` produced no stream events, so
    /// the 300s watchdog announced "the model has not responded" mid-tool.
    #[test]
    fn a_long_tool_is_not_a_model_timeout() {
        assert!(!super::stuck_verdict(true, false, 1, 600), "active tool must suppress the alert");
        assert!(!super::stuck_verdict(true, true, 0, 600), "a synchronous sub-agent must suppress it");
        assert!(!super::stuck_verdict(true, false, 0, 120), "below the 300s ceiling");
        assert!(super::stuck_verdict(true, false, 0, 600), "a silent model with no tool is stuck");
        assert!(!super::stuck_verdict(false, false, 0, 600), "an idle task is not stuck");
    }

    /// v3.0 (#5): a Close conversation is created with the literal title
    /// "Close". While that counted as a name, the naming pass returned on its
    /// first line and every Close conversation stayed "Close" forever — the same
    /// sentinel class as the "New chat" miss in v1.0.79.
    #[test]
    fn a_close_conversation_named_close_is_still_untitled() {
        assert!(super::is_untitled_for_kind("close", "Close"));
        assert!(super::is_untitled_for_kind("close", "close"));
        assert!(super::is_untitled_for_kind("close", "  CLOSE  "));
        // A real name stops the pass, for either kind.
        assert!(!super::is_untitled_for_kind("close", "\u{91cd}\u{6784}\u{4e8b}\u{4ef6}\u{6d41}"));
        // A chat the user deliberately renamed to "Close" is a name, not a
        // sentinel: the kind scope is what keeps the two apart.
        assert!(!super::is_untitled_for_kind("chat", "Close"));
        // Everything that was already untitled stays untitled.
        assert!(super::is_untitled_for_kind("chat", "New chat"));
        assert!(super::is_untitled_for_kind("chat", ""));
    }

}

#[cfg(test)]
mod v312_p2_runtime_tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn plan_containment_uses_components_not_a_raw_string_prefix() {
        let plans = std::path::Path::new("/x/plans");
        assert!(plan_path_is_within(std::path::Path::new("/x/plans/one.md"), plans));
        // The audited bypass: "/x/plans_evil" shares the string prefix.
        assert!(!plan_path_is_within(std::path::Path::new("/x/plans_evil/one.md"), plans));
        // Dot-climbing out of plans is not inside either.
        assert!(!plan_path_is_within(
            std::path::Path::new("/x/plans/../plans_evil/one.md"),
            plans
        ));
        // Only markdown files are plan content.
        assert!(!plan_path_is_within(std::path::Path::new("/x/plans/one.txt"), plans));
    }

    #[test]
    fn needs_you_stays_while_another_parallel_call_is_pending() {
        let approvals = std::sync::Arc::new(std::sync::Mutex::new(HashSet::<String>::new()));
        let asks: parking_lot::Mutex<HashMap<String, crate::state::PendingAsk>> =
            parking_lot::Mutex::new(HashMap::new());
        assert!(!another_call_needs_user(&approvals, &asks, "s1"));

        // A sibling still awaiting approval keeps the task in needs_you.
        lock_recover(&approvals).insert("call-other".to_string());
        assert!(another_call_needs_user(&approvals, &asks, "s1"));
        lock_recover(&approvals).clear();

        // So does a parked ask_user for this session (but not another one).
        let (tx, _rx) = std::sync::mpsc::channel::<String>();
        asks.lock().insert(
            "ask-1".to_string(),
            crate::state::PendingAsk { session: "s1".to_string(), tx },
        );
        assert!(another_call_needs_user(&approvals, &asks, "s1"));
        assert!(!another_call_needs_user(&approvals, &asks, "s2"));
    }
}
