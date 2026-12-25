//! Provider-routed model-request retry policy and the request-error recovery
//! chain. Mirrors reference's `packages/llm/llm-retry` and the
//! `agent/request-error` waterfall in `packages/core/agent-loop/src/agent.ts`.
//!
//! Core rules:
//!
//! * **Durable before wait.** A scheduled retry appends `llm/retry` to the
//!   durable log BEFORE any backoff starts, and `llm/retry-started` when the
//!   wait completes and the next attempt begins. A crash or cancellation never
//!   leaves an invisible pending retry.
//! * **Open-step boundary.** Recovery runs on the loop's `agent/request-error`
//!   waterfall ([LoopExtension::request_error]); the loop then re-runs the same
//!   step inside the same open turn over the same durable history.
//! * **Two modes.** `normal` retries only eligible failure codes within a
//!   finite budget; `always` asks downstream recovery first, then retries every
//!   model-request failure with no attempt limit until success, cancellation,
//!   or disposal.
//! * **Provider Retry-After wins when it fits the policy bounds.** An
//!   over-cap value declines in normal mode and falls back to local backoff in
//!   always mode.
//! * **No-op default.** A request with no retry policy simply delegates to the
//!   next recovery listener / terminal failure.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::loop_log::{LoopLogSink, LoopRecord, RetryCheckpoint};
use crate::loop_state::{
    LoopExtension, RequestErrorAction, RequestErrorInput, RequestErrorNext,
};

/// Structured failure code of one model request attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FailureCode {
    EmptyResponse,
    InvalidToolArguments,
    RateLimit,
    Server,
    Timeout,
    Transport,
    ContextOverflow,
    Auth,
    BadRequest,
    Cancelled,
    Unknown,
}

impl FailureCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyResponse => "EMPTY_RESPONSE",
            Self::InvalidToolArguments => "INVALID_TOOL_ARGUMENTS",
            Self::RateLimit => "RATE_LIMIT",
            Self::Server => "SERVER",
            Self::Timeout => "TIMEOUT",
            Self::Transport => "TRANSPORT",
            Self::ContextOverflow => "CONTEXT_OVERFLOW",
            Self::Auth => "AUTH",
            Self::BadRequest => "BAD_REQUEST",
            Self::Cancelled => "CANCELLED",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Structured failure facts (mirrors reference `LlmFailure`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmFailure {
    pub code: FailureCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_retry_after_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl LlmFailure {
    /// Classify a raw provider error message.
    pub fn from_message(message: impl Into<String>) -> Self {
        let msg = message.into();
        let lower = msg.to_ascii_lowercase();
        let status = parse_http_status(&msg);
        let provider_retry_after_ms = parse_retry_after_ms(&msg);
        let rate_limited = lower.contains("429")
            || lower.contains("rate limit")
            || lower.contains("rate_limit")
            || lower.contains("too many requests")
            || lower.contains("requests per minute");
        let code = if rate_limited {
            FailureCode::RateLimit
        } else if crate::provider_error::is_context_overflow(&msg) {
            FailureCode::ContextOverflow
        } else if lower.contains("empty response")
            || lower.contains("returned empty")
            || lower.contains("empty body")
            || lower.contains("no content")
        {
            FailureCode::EmptyResponse
        } else if lower.contains("invalid tool")
            || lower.contains("invalid arguments")
            || lower.contains("tool arguments")
            || lower.contains("tool_calls")
        {
            FailureCode::InvalidToolArguments
        } else if matches!(status, Some(401) | Some(403))
            || lower.contains("unauthorized")
            || lower.contains("invalid api key")
            || lower.contains("incorrect api key")
            || lower.contains("authentication")
            || lower.contains("forbidden")
        {
            FailureCode::Auth
        } else if matches!(status, Some(400) | Some(404) | Some(413) | Some(422))
            || lower.contains("bad request")
            || lower.contains("invalid parameter")
            || lower.contains("model not found")
            || lower.contains("no such model")
        {
            FailureCode::BadRequest
        } else if lower.contains("context deadline exceeded")
            || lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("deadline")
        {
            FailureCode::Timeout
        } else if matches!(status, Some(500) | Some(502) | Some(503) | Some(504))
            || lower.contains("internal server error")
            || lower.contains("server error")
            || lower.contains("service unavailable")
            || lower.contains("overloaded")
            || lower.contains("bad gateway")
        {
            FailureCode::Server
        } else if lower.contains("connection reset")
            || lower.contains("connection refused")
            || lower.contains("connection closed")
            || lower.contains("broken pipe")
            || lower.contains("unexpected eof")
            || lower.contains("invalid json")
            || lower.contains("truncated")
            || lower.contains("network")
            || lower.contains("dns")
            || lower.contains("transport")
            || lower.contains("reset by peer")
            || crate::agent::is_retryable_turn_error(&msg)
        {
            FailureCode::Transport
        } else if lower.contains("cancel") || lower.contains("abort") {
            FailureCode::Cancelled
        } else {
            FailureCode::Unknown
        };
        Self {
            code,
            message: msg,
            provider_retry_after_ms,
            status,
        }
    }
}

/// Extract an explicit HTTP status ("HTTP 429", "status 503", "returned 502").
pub fn parse_http_status(msg: &str) -> Option<u16> {
    let lower = msg.to_ascii_lowercase();
    for marker in ["http ", "status ", "status code ", "code "] {
        if let Some(idx) = lower.find(marker) {
            let rest = &lower[idx + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.len() == 3 {
                if let Ok(code) = digits.parse::<u16>() {
                    if (100..600).contains(&code) {
                        return Some(code);
                    }
                }
            }
        }
    }
    None
}

/// Parse a provider Retry-After hint into milliseconds.
///
/// Accepts `retry-after: 2` (seconds), `retry-after-ms: 1500`, and
/// `retry after 750 ms`. Returns None when there is no valid positive value.
pub fn parse_retry_after_ms(msg: &str) -> Option<u64> {
    let lower = msg.to_ascii_lowercase();
    for marker in ["retry-after-ms:", "retry_after_ms:", "retry-after-ms"] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(ms) = digits.parse::<u64>() {
                if ms > 0 {
                    return Some(ms);
                }
            }
        }
    }
    for marker in ["retry-after:", "retry_after:", "retry after "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(value) = digits.parse::<u64>() {
                if value == 0 {
                    continue;
                }
                let after = &rest[digits.len()..];
                let trimmed = after.trim_start();
                if trimmed.starts_with("ms") {
                    return Some(value);
                }
                return Some(value.saturating_mul(1000));
            }
        }
    }
    None
}

/// Retry policy mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryMode {
    Normal,
    Always,
}

impl RetryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Always => "always",
        }
    }
}

/// Provider-routed retry policy (reference defaults: normal, five retries, 500 ms to
/// 10 s with 10 percent symmetric jitter and six eligible codes).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetryPolicy {
    pub mode: RetryMode,
    pub max_retries: u32,
    pub retryable_codes: Vec<FailureCode>,
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
    pub jitter_ratio: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            mode: RetryMode::Normal,
            max_retries: 5,
            retryable_codes: vec![
                FailureCode::EmptyResponse,
                FailureCode::InvalidToolArguments,
                FailureCode::RateLimit,
                FailureCode::Server,
                FailureCode::Timeout,
                FailureCode::Transport,
            ],
            initial_delay_ms: 500,
            max_delay_ms: 10_000,
            jitter_ratio: 0.1,
        }
    }
}

impl RetryPolicy {
    /// Normal mode with an explicit retry budget and the default delays/codes.
    pub fn normal(max_retries: u32) -> Self {
        Self {
            max_retries,
            ..Self::default()
        }
    }
    /// Always mode: unbounded retries until success / cancellation / disposal.
    pub fn always() -> Self {
        Self {
            mode: RetryMode::Always,
            ..Self::default()
        }
    }
    /// Override backoff bounds.
    pub fn with_delays(mut self, initial_delay_ms: u64, max_delay_ms: u64, jitter_ratio: f64) -> Self {
        self.initial_delay_ms = initial_delay_ms;
        self.max_delay_ms = max_delay_ms.max(initial_delay_ms);
        self.jitter_ratio = jitter_ratio.clamp(0.0, 1.0);
        self
    }
    /// Override eligible codes (normal mode only).
    pub fn with_codes(mut self, codes: Vec<FailureCode>) -> Self {
        self.retryable_codes = codes;
        self
    }
    /// A stable key identifying this policy shape for retry-state projection.
    pub fn key(&self) -> String {
        match self.mode {
            RetryMode::Always => format!(
                "always|{}|{}|{}",
                self.initial_delay_ms, self.max_delay_ms, self.jitter_ratio
            ),
            RetryMode::Normal => {
                let mut codes: Vec<&str> = self.retryable_codes.iter().map(|c| c.as_str()).collect();
                codes.sort_unstable();
                format!(
                    "normal|{}|{}|{}|{}|{}",
                    self.max_retries,
                    codes.join(","),
                    self.initial_delay_ms,
                    self.max_delay_ms,
                    self.jitter_ratio
                )
            }
        }
    }
    /// Whether `code` is retryable under this policy (always mode: everything).
    pub fn accepts(&self, code: FailureCode) -> bool {
        match self.mode {
            RetryMode::Always => true,
            RetryMode::Normal => self.retryable_codes.contains(&code),
        }
    }
}

/// Local bounded exponential backoff with symmetric jitter.
///
/// `random` is a sample in [0, 1]. The result never exceeds `max_delay_ms`.
pub fn local_delay_ms(policy: &RetryPolicy, retry: u32, random: f64) -> u64 {
    let exponent = retry.saturating_sub(1).min(1024) as i32;
    let exp = 2f64.powi(exponent);
    let exponential = (policy.initial_delay_ms as f64 * exp).min(policy.max_delay_ms as f64);
    let r = random.clamp(0.0, 1.0);
    let jitter = 1.0 - policy.jitter_ratio + 2.0 * policy.jitter_ratio * r;
    let delay = (exponential * jitter).min(policy.max_delay_ms as f64);
    if delay.is_finite() && delay > 0.0 {
        delay.round() as u64
    } else {
        0
    }
}

/// One scheduled retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryDecision {
    pub retry: u32,
    pub retry_id: String,
    pub delay_ms: u64,
    pub max_retries: Option<u32>,
}

/// Decide whether a failure should be retried, how long to wait, and under
/// which retry identity. Pure: the caller persists the decision and waits.
pub fn decide_retry(
    policy: &RetryPolicy,
    failure: &LlmFailure,
    previous: Option<&RetryCheckpoint>,
    random: f64,
) -> Option<RetryDecision> {
    let previous_retry = previous.map(|p| p.retry).unwrap_or(0);
    if policy.mode == RetryMode::Normal {
        if !policy.retryable_codes.contains(&failure.code) {
            return None;
        }
        if previous_retry >= policy.max_retries {
            return None;
        }
    }
    let retry = previous_retry.saturating_add(1);
    let retry_id = previous
        .map(|p| p.retry_id.clone())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let local = local_delay_ms(policy, retry, random);
    let delay_ms = match failure.provider_retry_after_ms {
        Some(ms) if ms > 0 && ms as f64 <= policy.max_delay_ms as f64 => ms,
        Some(ms) if ms > 0 => {
            if policy.mode == RetryMode::Normal {
                return None;
            }
            local
        }
        _ => local,
    };
    Some(RetryDecision {
        retry,
        retry_id,
        delay_ms,
        max_retries: match policy.mode {
            RetryMode::Normal => Some(policy.max_retries),
            RetryMode::Always => None,
        },
    })
}

/// Retry counter projection, keyed by `provider|policyKey`, reset at every
/// `step/start` and `turn/end` (mirrors reference's `llmRetry` projection).
#[derive(Debug, Default)]
pub struct RetryTracker {
    state: Mutex<BTreeMap<String, RetryCheckpoint>>,
}

impl RetryTracker {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn state_key(provider: &str, policy_key: &str) -> String {
        format!("{provider}|{policy_key}")
    }
    pub fn get(&self, provider: &str, policy_key: &str) -> Option<RetryCheckpoint> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&Self::state_key(provider, policy_key))
            .cloned()
    }
    pub fn set(&self, provider: &str, policy_key: &str, entry: RetryCheckpoint) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(Self::state_key(provider, policy_key), entry);
    }
    /// Reset the whole projection (step/start or turn/end).
    pub fn reset(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    /// Apply one durable record to the projection.
    pub fn observe(&self, record: &LoopRecord) {
        match record {
            LoopRecord::StepStart { .. } | LoopRecord::TurnEnd { .. } => self.reset(),
            LoopRecord::LlmRetry {
                provider,
                policy_key,
                retry,
                retry_id,
                ..
            } => self.set(
                provider,
                policy_key,
                RetryCheckpoint {
                    retry: *retry,
                    retry_id: retry_id.clone(),
                },
            ),
            _ => {}
        }
    }
    pub fn snapshot(&self) -> BTreeMap<String, RetryCheckpoint> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn restore(&self, map: BTreeMap<String, RetryCheckpoint>) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = map;
    }
}

/// Notice emitted to live UI sinks when a retry is scheduled / starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryNotice {
    pub retry_id: String,
    pub turn: u64,
    pub step: u64,
    pub provider: String,
    pub mode: String,
    pub retry: u32,
    pub max_retries: Option<u32>,
    pub delay_ms: u64,
    pub failure: LlmFailure,
    pub started: bool,
}

/// Wait callback: returns true when the full delay elapsed, false when cancelled.
pub type RetryWaitFn = Arc<dyn Fn(u64, &dyn Fn() -> bool) -> bool + Send + Sync>;
/// Random sample provider in [0, 1] (deterministic in tests).
pub type RandomFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Default cancellable wait: sleeps in short slices so a Stop is honored
/// promptly without blocking the caller for the whole backoff.
pub fn cancellable_wait(delay_ms: u64, cancelled: &dyn Fn() -> bool) -> bool {
    if cancelled() {
        return false;
    }
    let mut remaining = delay_ms;
    while remaining > 0 {
        let slice = remaining.min(10);
        std::thread::sleep(std::time::Duration::from_millis(slice));
        remaining -= slice;
        if cancelled() {
            return false;
        }
    }
    true
}

/// The `agent/request-error` recovery listener backed by a [RetryPolicy].
///
/// Install it in `LoopExtensions` ahead of other recovery listeners: in
/// `always` mode it delegates downstream first and honors a downstream
/// `Retry`; in `normal` mode it delegates any failure outside its eligible
/// set or exhausted budget, so a later listener (e.g. context compaction) can
/// still recover.
pub struct RetryExtension {
    policy: RetryPolicy,
    provider: String,
    log: Arc<dyn LoopLogSink>,
    tracker: Arc<RetryTracker>,
    wait: RetryWaitFn,
    random: RandomFn,
    cancelled: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    notice: Option<Arc<dyn Fn(RetryNotice) + Send + Sync>>,
    disposed: AtomicBool,
}

impl RetryExtension {
    pub fn new(
        policy: RetryPolicy,
        provider: impl Into<String>,
        log: Arc<dyn LoopLogSink>,
        tracker: Arc<RetryTracker>,
    ) -> Self {
        Self {
            policy,
            provider: provider.into(),
            log,
            tracker,
            wait: Arc::new(cancellable_wait),
            random: Arc::new(|| 0.5),
            cancelled: None,
            notice: None,
            disposed: AtomicBool::new(false),
        }
    }
    /// Deterministic wait for tests (no sleeping).
    pub fn with_wait(mut self, wait: RetryWaitFn) -> Self {
        self.wait = wait;
        self
    }
    pub fn with_random(mut self, random: RandomFn) -> Self {
        self.random = random;
        self
    }
    pub fn with_cancel(mut self, cancelled: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.cancelled = Some(cancelled);
        self
    }
    pub fn with_notice(mut self, notice: Arc<dyn Fn(RetryNotice) + Send + Sync>) -> Self {
        self.notice = Some(notice);
        self
    }
    /// Stop scheduling new retries (plugin disposal equivalent).
    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::Relaxed);
    }
    pub fn policy(&self) -> &RetryPolicy {
        &self.policy
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn tracker(&self) -> &Arc<RetryTracker> {
        &self.tracker
    }

    fn is_cancelled(&self) -> bool {
        self.disposed.load(Ordering::Relaxed)
            || self.cancelled.as_ref().map(|c| c()).unwrap_or(false)
    }

    fn schedule(&self, input: &RequestErrorInput, decision: &RetryDecision) -> bool {
        let mode = self.policy.mode.as_str().to_string();
        let policy_key = self.policy.key();
        self.log.append(LoopRecord::LlmRetry {
            retry_id: decision.retry_id.clone(),
            turn: input.turn,
            step: input.step,
            provider: self.provider.clone(),
            mode: mode.clone(),
            policy_key: policy_key.clone(),
            retry: decision.retry,
            max_retries: decision.max_retries,
            delay_ms: decision.delay_ms,
            code: input.failure.code.as_str().to_string(),
            message: input.failure.message.clone(),
        });
        self.tracker.set(
            &self.provider,
            &policy_key,
            RetryCheckpoint {
                retry: decision.retry,
                retry_id: decision.retry_id.clone(),
            },
        );
        let notice = RetryNotice {
            retry_id: decision.retry_id.clone(),
            turn: input.turn,
            step: input.step,
            provider: self.provider.clone(),
            mode,
            retry: decision.retry,
            max_retries: decision.max_retries,
            delay_ms: decision.delay_ms,
            failure: input.failure.clone(),
            started: false,
        };
        if let Some(cb) = &self.notice {
            cb(notice.clone());
        }
        let cancelled = || self.is_cancelled();
        let completed = (self.wait)(decision.delay_ms, &cancelled);
        if !completed || self.is_cancelled() {
            return false;
        }
        self.log.append(LoopRecord::LlmRetryStarted {
            retry_id: decision.retry_id.clone(),
            turn: input.turn,
            step: input.step,
            retry: decision.retry,
        });
        if let Some(cb) = &self.notice {
            cb(RetryNotice {
                started: true,
                ..notice
            });
        }
        true
    }
}

impl LoopExtension for RetryExtension {
    fn name(&self) -> &str {
        "llm-retry"
    }

    fn request_error(
        &self,
        input: &RequestErrorInput,
        next: RequestErrorNext<'_>,
    ) -> RequestErrorAction {
        if self.is_cancelled() {
            return RequestErrorAction::Terminal;
        }
        let policy_key = self.policy.key();
        let previous = self.tracker.get(&self.provider, &policy_key);
        match self.policy.mode {
            RetryMode::Always => {
                // Always mode asks downstream recovery first and honors a
                // downstream retry decision.
                if next(input) == RequestErrorAction::Retry {
                    return RequestErrorAction::Retry;
                }
                if self.is_cancelled() {
                    return RequestErrorAction::Terminal;
                }
            }
            RetryMode::Normal => {
                if !self.policy.retryable_codes.contains(&input.failure.code) {
                    return next(input);
                }
                if previous
                    .as_ref()
                    .map(|p| p.retry >= self.policy.max_retries)
                    .unwrap_or(false)
                {
                    return next(input);
                }
            }
        }
        let random = (self.random)().clamp(0.0, 1.0);
        let Some(decision) = decide_retry(&self.policy, &input.failure, previous.as_ref(), random) else {
            return next(input);
        };
        if self.schedule(input, &decision) {
            RequestErrorAction::Retry
        } else {
            RequestErrorAction::Terminal
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_log::{LoopLogSink, MemoryLoopLog};
    use crate::loop_state::LoopExtensions;

    fn failure(msg: &str) -> LlmFailure {
        LlmFailure::from_message(msg)
    }

    #[test]
    fn failure_classification_maps_all_retryable_codes() {
        assert_eq!(failure("HTTP 429 Too Many Requests").code, FailureCode::RateLimit);
        assert_eq!(failure("HTTP 503 Service Unavailable").code, FailureCode::Server);
        assert_eq!(failure("request timed out").code, FailureCode::Timeout);
        assert_eq!(failure("connection reset by peer").code, FailureCode::Transport);
        assert_eq!(failure("empty response from provider").code, FailureCode::EmptyResponse);
        assert_eq!(failure("invalid tool arguments JSON").code, FailureCode::InvalidToolArguments);
        assert_eq!(failure("HTTP 401 Unauthorized: bad key").code, FailureCode::Auth);
        assert_eq!(failure("context_length_exceeded: maximum context length").code, FailureCode::ContextOverflow);
        assert_eq!(failure("HTTP 400 bad request: invalid parameter").code, FailureCode::BadRequest);
        // 429 saying "too many tokens" is a rate limit, not an overflow.
        assert_eq!(failure("HTTP 429 too many tokens per minute").code, FailureCode::RateLimit);
        // A timeout mentioning context stays a timeout.
        assert_eq!(failure("context deadline exceeded").code, FailureCode::Timeout);
    }

    #[test]
    fn retry_after_parsing_handles_seconds_and_milliseconds() {
        let f = failure("HTTP 429 Retry-After: 2 rate limited");
        assert_eq!(f.provider_retry_after_ms, Some(2000));
        assert_eq!(f.status, Some(429));
        let f = failure("429 retry-after-ms: 750");
        assert_eq!(f.provider_retry_after_ms, Some(750));
        let f = failure("timeout (retry after 1 s)");
        assert_eq!(f.provider_retry_after_ms, Some(1000));
        assert_eq!(parse_retry_after_ms("no hint here"), None);
    }

    #[test]
    fn local_delay_is_bounded_exponential_with_symmetric_jitter() {
        let p = RetryPolicy::default();
        // 0.5 sample is the midpoint: no jitter applied.
        assert_eq!(local_delay_ms(&p, 1, 0.5), 500);
        assert_eq!(local_delay_ms(&p, 2, 0.5), 1000);
        assert_eq!(local_delay_ms(&p, 3, 0.5), 2000);
        assert_eq!(local_delay_ms(&p, 6, 0.5), 10_000, "capped at max_delay_ms");
        assert_eq!(local_delay_ms(&p, 50, 0.5), 10_000, "huge retry does not overflow");
        // Jitter bounds: [0.9, 1.1] of exponential for ratio 0.1.
        assert_eq!(local_delay_ms(&p, 1, 0.0), 450);
        assert_eq!(local_delay_ms(&p, 1, 1.0), 550);
        assert!(local_delay_ms(&p, 6, 1.0) <= 10_000);
    }

    #[test]
    fn normal_policy_retries_only_eligible_codes_within_budget() {
        let p = RetryPolicy::normal(2);
        let ok = failure("HTTP 503 unavailable");
        let d1 = decide_retry(&p, &ok, None, 0.5).unwrap();
        assert_eq!(d1.retry, 1);
        assert_eq!(d1.delay_ms, 500);
        assert_eq!(d1.max_retries, Some(2));
        let prev = RetryCheckpoint { retry: 1, retry_id: d1.retry_id.clone() };
        let d2 = decide_retry(&p, &ok, Some(&prev), 0.5).unwrap();
        assert_eq!(d2.retry, 2);
        assert_eq!(d2.retry_id, d1.retry_id, "same retry id family");
        let prev2 = RetryCheckpoint { retry: 2, retry_id: d2.retry_id.clone() };
        assert!(decide_retry(&p, &ok, Some(&prev2), 0.5).is_none(), "budget exhausted");
        // Non-retryable codes are refused.
        assert!(decide_retry(&p, &failure("HTTP 401 unauthorized"), None, 0.5).is_none());
        assert!(decide_retry(&p, &failure("context_length_exceeded"), None, 0.5).is_none());
    }

    #[test]
    fn provider_retry_after_wins_within_bounds_and_over_cap_behaviour() {
        let normal = RetryPolicy::normal(3).with_delays(500, 5000, 0.0);
        let f = failure("HTTP 429 Retry-After: 2");
        let d = decide_retry(&normal, &f, None, 0.5).unwrap();
        assert_eq!(d.delay_ms, 2000, "provider hint replaces local backoff");
        let over = failure("HTTP 429 Retry-After: 60");
        assert!(decide_retry(&normal, &over, None, 0.5).is_none(), "over cap declines in normal mode");
        let always = RetryPolicy::always().with_delays(500, 5000, 0.0);
        let d = decide_retry(&always, &over, None, 0.5).unwrap();
        assert_eq!(d.delay_ms, 500, "always mode falls back to local backoff");
        assert_eq!(d.max_retries, None);
        // Always mode ignores budget and code eligibility.
        let prev = RetryCheckpoint { retry: 99, retry_id: "r".into() };
        let d = decide_retry(&always, &failure("HTTP 401 unauthorized"), Some(&prev), 0.5).unwrap();
        assert_eq!(d.retry, 100);
        assert_eq!(d.retry_id, "r");
    }

    fn input(f: LlmFailure, turn: u64, step: u64, policy: &RetryPolicy) -> RequestErrorInput {
        RequestErrorInput {
            turn,
            step,
            provider: "mock".into(),
            policy_key: policy.key(),
            policy: policy.clone(),
            failure: f,
            retry: 0,
            retry_id: String::new(),
        }
    }

    #[test]
    fn retry_extension_logs_durable_events_before_and_after_wait() {
        let log = Arc::new(MemoryLoopLog::new());
        let tracker = Arc::new(RetryTracker::new());
        let policy = RetryPolicy::normal(2).with_delays(500, 2000, 0.0);
        let waited = Arc::new(Mutex::new(Vec::new()));
        let w = waited.clone();
        let ext = RetryExtension::new(policy.clone(), "mock", log.clone(), tracker.clone())
            .with_wait(Arc::new(move |ms, _c| {
                w.lock().unwrap().push(ms);
                true
            }));
        let exts = LoopExtensions::new().with(Arc::new(ext));
        let inp = input(failure("HTTP 503 unavailable"), 1, 1, &policy);
        let action = exts.run_request_error(&inp, &mut |_| RequestErrorAction::Terminal);
        assert_eq!(action, RequestErrorAction::Retry);
        assert_eq!(*waited.lock().unwrap(), vec![500]);
        let records = log.snapshot();
        let idx_retry = records.iter().position(|r| r.kind() == "llm/retry").unwrap();
        let idx_started = records.iter().position(|r| r.kind() == "llm/retry-started").unwrap();
        assert!(idx_retry < idx_started, "retry event is durable BEFORE the wait finishes");
        // State projected: one retry consumed for this provider+policy.
        assert_eq!(tracker.get("mock", &policy.key()).unwrap().retry, 1);
        // Second failure schedules retry 2 with 1000 ms.
        let action = exts.run_request_error(&inp, &mut |_| RequestErrorAction::Terminal);
        assert_eq!(action, RequestErrorAction::Retry);
        // Third failure: budget exhausted -> delegates to downstream fallback.
        let action = exts.run_request_error(&inp, &mut |_| RequestErrorAction::Terminal);
        assert_eq!(action, RequestErrorAction::Terminal);
        assert_eq!(*waited.lock().unwrap(), vec![500, 1000]);
    }

    #[test]
    fn ineligible_failure_delegates_to_next_listener() {
        let log = Arc::new(MemoryLoopLog::new());
        let tracker = Arc::new(RetryTracker::new());
        let policy = RetryPolicy::normal(2).with_delays(0, 0, 0.0);
        let ext = RetryExtension::new(policy.clone(), "mock", log.clone(), tracker.clone())
            .with_wait(Arc::new(|_, _| true));
        let exts = LoopExtensions::new().with(Arc::new(ext));
        let mut downstream_called = 0;
        let action = exts.run_request_error(
            &input(failure("context_length_exceeded"), 1, 1, &policy),
            &mut |_| {
                downstream_called += 1;
                RequestErrorAction::Retry
            },
        );
        assert_eq!(action, RequestErrorAction::Retry, "downstream recovery still gets a chance");
        assert_eq!(downstream_called, 1);
        assert!(log.snapshot().is_empty(), "nothing scheduled for an ineligible failure");
    }

    #[test]
    fn cancellation_during_wait_returns_terminal_and_never_logs_retry_started() {
        let log = Arc::new(MemoryLoopLog::new());
        let tracker = Arc::new(RetryTracker::new());
        let policy = RetryPolicy::normal(3).with_delays(500, 2000, 0.0);
        // The wait reports cancellation (returns false) before the delay ends.
        let ext = RetryExtension::new(policy.clone(), "mock", log.clone(), tracker)
            .with_wait(Arc::new(|_ms, _is_cancelled| false));
        let exts = LoopExtensions::new().with(Arc::new(ext));
        let action = exts.run_request_error(
            &input(failure("HTTP 503 unavailable"), 1, 2, &policy),
            &mut |_| RequestErrorAction::Terminal,
        );
        assert_eq!(action, RequestErrorAction::Terminal);
        let kinds: Vec<&str> = log.snapshot().iter().map(|r| r.kind()).collect();
        assert!(kinds.contains(&"llm/retry"), "scheduled retry is durable before wait");
        assert!(
            !kinds.contains(&"llm/retry-started"),
            "a cancelled wait must not announce the retry as started: {kinds:?}"
        );
    }

    #[test]
    fn cancelled_extension_does_not_retry() {
        let log = Arc::new(MemoryLoopLog::new());
        let tracker = Arc::new(RetryTracker::new());
        let policy = RetryPolicy::normal(3).with_delays(0, 0, 0.0);
        let flag = Arc::new(AtomicBool::new(true));
        let f2 = flag.clone();
        let ext = RetryExtension::new(policy.clone(), "mock", log.clone(), tracker)
            .with_wait(Arc::new(|_ms, cancelled| !cancelled()))
            .with_cancel(Arc::new(move || f2.load(Ordering::Relaxed)));
        let exts = LoopExtensions::new().with(Arc::new(ext));
        let action = exts.run_request_error(
            &input(failure("HTTP 503 unavailable"), 1, 2, &policy),
            &mut |_| RequestErrorAction::Retry,
        );
        assert_eq!(action, RequestErrorAction::Terminal);
        assert!(log.snapshot().is_empty());
    }

    #[test]
    fn always_mode_delegates_first_and_honors_downstream_retry() {
        let log = Arc::new(MemoryLoopLog::new());
        let tracker = Arc::new(RetryTracker::new());
        let policy = RetryPolicy::always().with_delays(100, 1000, 0.0);
        let ext = RetryExtension::new(policy.clone(), "mock", log.clone(), tracker.clone())
            .with_wait(Arc::new(|_, _| true));
        let exts = LoopExtensions::new().with(Arc::new(ext));
        let mut called = 0;
        let action = exts.run_request_error(
            &input(failure("HTTP 401 unauthorized"), 1, 1, &policy),
            &mut |_| {
                called += 1;
                RequestErrorAction::Retry
            },
        );
        assert_eq!(action, RequestErrorAction::Retry);
        assert_eq!(called, 1, "always mode asks downstream first");
        assert!(log.snapshot().is_empty(), "downstream retry handled it; no local retry scheduled");
        // Downstream declines -> always mode still retries the auth failure.
        let action = exts.run_request_error(
            &input(failure("HTTP 401 unauthorized"), 1, 1, &policy),
            &mut |_| RequestErrorAction::Terminal,
        );
        assert_eq!(action, RequestErrorAction::Retry);
        assert_eq!(tracker.get("mock", &policy.key()).unwrap().retry, 1);
    }

    #[test]
    fn tracker_resets_on_step_start_and_turn_end_and_observes_retry_records() {
        let tracker = RetryTracker::new();
        tracker.observe(&LoopRecord::LlmRetry {
            retry_id: "r1".into(),
            turn: 1,
            step: 1,
            provider: "p".into(),
            mode: "normal".into(),
            policy_key: "k".into(),
            retry: 2,
            max_retries: Some(5),
            delay_ms: 500,
            code: "SERVER".into(),
            message: "x".into(),
        });
        assert_eq!(tracker.get("p", "k").unwrap().retry, 2);
        tracker.observe(&LoopRecord::StepStart { turn: 1, step: 2 });
        assert!(tracker.get("p", "k").is_none());
        tracker.set("p", "k", RetryCheckpoint { retry: 1, retry_id: "a".into() });
        tracker.observe(&LoopRecord::TurnEnd {
            turn: 1,
            reason: crate::loop_state::TurnEndReason::Completed,
        });
        assert!(tracker.snapshot().is_empty());
    }

    #[test]
    fn cancellable_wait_stops_when_cancelled_before_start() {
        let start = std::time::Instant::now();
        let done = cancellable_wait(5_000, &|| true);
        assert!(!done);
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
    }
}
