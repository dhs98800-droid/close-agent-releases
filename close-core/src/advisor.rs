//! Advisor — a SECOND model that reviews the worker before it gets stuck.
//!
//! The product shape (v1.1.22): the worker agent is one model, the advisor is
//! another one, and the advisor never touches the filesystem. It reads a compact
//! brief of what the worker has done and answers with a verdict. The worker
//! receives that verdict as an INTERNAL note — not as user speech, not as a tool
//! result — so it can change course without the note ever being persisted as
//! part of the conversation.
//!
//! Why a second model instead of a longer prompt: a verifier that shares the
//! worker's context also shares its blind spots. A separate model with a
//! different provider is the cheap, local version of an independent review.
//!
//! Failure contract: the advisor is ADVISORY. A timeout, a 400, a garbage reply
//! or a missing provider must never fail the worker's turn. Every failure is
//! counted and surfaced in the turn event; the worker continues unchanged.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::provider::{ChatMessage, ChatRequest, ModelProvider};

/// How the advisor participates in a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvisorMode {
    /// Never consult automatically (the tool still works).
    Off,
    /// Consult after the plan exists, when the worker is stuck, and every N steps.
    Auto,
    /// Auto, plus a checkpoint on every step boundary.
    Always,
    /// Only when the model calls consult_advisor.
    Manual,
}

impl Default for AdvisorMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Lenient on purpose: a hand-edited `mode = "Auto"` (or "on_demand") must
/// not fail the WHOLE config parse — that would drop every profile with it.
impl<'de> Deserialize<'de> for AdvisorMode {
    fn deserialize<D>(d: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(d)?;
        Ok(Self::parse(&raw))
    }
}

impl AdvisorMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "0" => Self::Off,
            "always" | "every" => Self::Always,
            "manual" | "tool" | "on_demand" | "on-demand" => Self::Manual,
            _ => Self::Auto,
        }
    }
}

/// Why the advisor was consulted. Serialized into the turn event so the UI can
/// say something more useful than "advice arrived".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvisorTrigger {
    /// The worker has produced its first tool batch — review the plan.
    PlanCheck,
    /// Consecutive failures or idle rounds — the worker is stuck.
    Unstick,
    /// A periodic checkpoint.
    Checkpoint,
    /// The model asked, through the consult_advisor tool.
    OnDemand,
}

impl AdvisorTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanCheck => "plan_check",
            Self::Unstick => "unstick",
            Self::Checkpoint => "checkpoint",
            Self::OnDemand => "on_demand",
        }
    }
}

/// The advisor's recommendation. Unknown is reserved for a reply that carried
/// no recognisable verdict line — it is still forwarded, because the prose is
/// usually useful even when the format is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdviceVerdict {
    Go,
    Caution,
    Stop,
    Unknown,
}

impl AdviceVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Caution => "caution",
            Self::Stop => "stop",
            Self::Unknown => "unknown",
        }
    }
}

/// Configuration, mirroring the [advisor] table of config.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvisorConfig {
    /// Master switch. false makes the advisor invisible to the loop.
    #[serde(default)]
    pub enabled: bool,
    /// Profile name of the advisor model (a [[profiles]] entry). It MUST
    /// differ from the worker's active profile; the loader enforces that.
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub mode: AdvisorMode,
    /// Hard per-turn budget. 0 means "use the default" (3).
    #[serde(default)]
    pub max_per_turn: usize,
    /// Checkpoint interval in worker steps. 0 means "use the default" (6).
    #[serde(default)]
    pub every_steps: usize,
}

impl Default for AdvisorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            profile: String::new(),
            mode: AdvisorMode::Auto,
            max_per_turn: 0,
            every_steps: 0,
        }
    }
}

impl AdvisorConfig {
    pub fn budget(&self) -> usize {
        if self.max_per_turn == 0 {
            3
        } else {
            self.max_per_turn.min(12)
        }
    }

    pub fn interval(&self) -> usize {
        if self.every_steps == 0 {
            6
        } else {
            self.every_steps.max(2)
        }
    }

    /// The documented default contract shown by close advisor status.
    pub fn is_usable(&self) -> bool {
        self.enabled && !self.profile.trim().is_empty()
    }
}

/// One piece of advice, already parsed.
#[derive(Debug, Clone, Serialize)]
pub struct Advice {
    pub verdict: AdviceVerdict,
    pub text: String,
    pub model: String,
    pub trigger: AdvisorTrigger,
    pub latency_ms: u64,
}

impl Advice {
    /// The note the worker actually reads. Delimited and marked internal so a
    /// model cannot mistake it for a user instruction, and so a reviewer can
    /// grep for it in a transcript dump.
    pub fn as_worker_note(&self) -> String {
        format!(
            "[ADVISOR REVIEW · {model} · {trigger} · internal, not the user]\n\
             The second model reviewed your work so far and returned the following. \
             Treat it as a senior reviewer's note: weigh it, keep your own judgement, \
             and do not reply to it as if it were a user message.\n\
             ---\n{body}\n---",
            model = self.model,
            trigger = self.trigger.as_str(),
            body = self.text.trim()
        )
    }
}

/// A live advisor: one provider, one model, one system prompt.
pub struct Advisor {
    provider: Arc<dyn ModelProvider>,
    model: String,
    cfg: AdvisorConfig,
    system: String,
    calls: AtomicUsize,
    failures: AtomicUsize,
    last_error: parking_lot::Mutex<Option<String>>,
}

impl Advisor {
    pub fn new(provider: Arc<dyn ModelProvider>, model: impl Into<String>, cfg: AdvisorConfig) -> Self {
        let model = model.into();
        Self {
            provider,
            model: model.clone(),
            cfg,
            system: system_prompt(),
            calls: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
            last_error: parking_lot::Mutex::new(None),
        }
    }

    pub fn config(&self) -> &AdvisorConfig {
        &self.cfg
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    pub fn failures(&self) -> usize {
        self.failures.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().clone()
    }

    /// Consult the advisor. None means "no advice this time" — never an error
    /// the caller has to handle. The reason is kept in last_error.
    pub fn consult(&self, brief: &str, question: &str, trigger: AdvisorTrigger) -> Option<Advice> {
        // The auto policy already enforces the budget; an ON-DEMAND call bypasses
        // that policy (the tool calls straight into consult), so the hard cap has
        // to live here or "max_per_turn" is only true for automatic consults.
        if trigger == AdvisorTrigger::OnDemand
            && self.calls.load(Ordering::Relaxed) >= self.cfg.budget()
        {
            *self.last_error.lock() = Some("advisor budget for this turn is spent".to_string());
            return None;
        }
        let started = Instant::now();
        self.calls.fetch_add(1, Ordering::Relaxed);
        let mut user = String::new();
        user.push_str("## Worker brief\n");
        user.push_str(brief.trim());
        if !question.trim().is_empty() {
            user.push_str("\n\n## The worker's question\n");
            user.push_str(question.trim());
        }
        user.push_str("\n\nAnswer with the contract in your system prompt.");
        let req = ChatRequest {
            model: self.model.clone(),
            messages: vec![ChatMessage::system(self.system.clone()), ChatMessage::user(user)],
            tools: Vec::new(),
            max_tokens: Some(700),
            temperature: Some(0.2),
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let resp = match self.provider.chat(req) {
            Ok(r) => r,
            Err(e) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                *self.last_error.lock() = Some(format!("{e}"));
                tracing::warn!(error = %e, "advisor consult failed; the worker continues");
                return None;
            }
        };
        let text = resp.content.trim().to_string();
        if text.is_empty() {
            self.failures.fetch_add(1, Ordering::Relaxed);
            *self.last_error.lock() = Some("advisor returned an empty reply".to_string());
            // v3.0.6 (P2): the transport failure is logged and this one was not,
            // so "the advisor said nothing" left no trace anywhere. `last_error`
            // is the machine-readable copy; this is the one a human finds.
            tracing::warn!(
                model = %self.model,
                "advisor returned an empty reply; the worker continues without advice"
            );
            return None;
        }
        Some(Advice {
            verdict: parse_verdict(&text),
            text,
            model: self.model.clone(),
            trigger,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}


/// v1.1.22: build the advisor declared by config.toml, if any.
///
/// Returns None — with a log line, never an error — when the advisor is off,
/// when the profile does not exist, when it is the SAME profile as the worker
/// (a second opinion must come from a second model), or when the provider
/// cannot be built. A broken advisor must never stop the app from starting a
/// turn.
pub fn from_config(
    cfg: &crate::config::Config,
    worker_profile: &str,
) -> Option<std::sync::Arc<Advisor>> {
    match resolve(cfg, worker_profile) {
        AdvisorStart::Ready(a) => Some(a),
        AdvisorStart::Skipped(skip) => {
            tracing::warn!(reason = %skip.code(), "advisor skipped");
            None
        }
    }
}

/// v3.0.5 (B-16): why the advisor did NOT take part in a turn.
///
/// Every reason here is a fact the user is entitled to see. The old code
/// turned all of them into a silent `None`, so a turn that was supposed to
/// be reviewed looked reviewed when it was not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvisorSkip {
    /// The advisor is off, or no profile is configured for it.
    NotConfigured,
    /// The advisor points at the worker's OWN profile.
    SameProfile {
        advisor_profile: String,
        worker_profile: String,
    },
    /// The advisor points at a DIFFERENT profile that carries the SAME model
    /// id as the worker - a self-review wearing a different name.
    SameModel {
        advisor_profile: String,
        worker_profile: String,
        model: String,
    },
    /// The advisor's profile does not exist (deleted, or renamed).
    ProfileMissing { advisor_profile: String },
    /// The advisor's provider could not be built (bad key, bad endpoint).
    ProviderFailed { advisor_profile: String, error: String },
}

impl AdvisorSkip {
    /// A stable code for the wire and the logs.
    pub fn code(&self) -> &'static str {
        match self {
            AdvisorSkip::NotConfigured => "not_configured",
            AdvisorSkip::SameProfile { .. } => "same_as_worker",
            AdvisorSkip::SameModel { .. } => "same_model_as_worker",
            AdvisorSkip::ProfileMissing { .. } => "profile_missing",
            AdvisorSkip::ProviderFailed { .. } => "provider_failed",
        }
    }

    /// True when the advisor was pointed at the worker's own model. This is
    /// the case the user must be told about: a second opinion that comes
    /// from the same model is not a second opinion.
    pub fn is_self_review(&self) -> bool {
        matches!(
            self,
            AdvisorSkip::SameProfile { .. } | AdvisorSkip::SameModel { .. }
        )
    }

    /// The model the advisor would have used ("" when there is none).
    pub fn advisor_model(&self) -> String {
        match self {
            AdvisorSkip::SameProfile { advisor_profile, .. } => advisor_profile.clone(),
            AdvisorSkip::SameModel { model, .. } => model.clone(),
            AdvisorSkip::ProfileMissing { advisor_profile } => advisor_profile.clone(),
            AdvisorSkip::ProviderFailed { advisor_profile, .. } => advisor_profile.clone(),
            AdvisorSkip::NotConfigured => String::new(),
        }
    }

    /// The model the worker runs.
    pub fn worker_model(&self) -> String {
        match self {
            AdvisorSkip::SameProfile { worker_profile, .. } => worker_profile.clone(),
            AdvisorSkip::SameModel { worker_profile, .. } => worker_profile.clone(),
            _ => String::new(),
        }
    }
}

/// What the advisor resolution produced.
pub enum AdvisorStart {
    /// The advisor is ready and may be consulted.
    Ready(std::sync::Arc<Advisor>),
    /// The advisor did not take part, and this is why.
    Skipped(AdvisorSkip),
}

/// The profile the worker really runs, by NAME.
///
/// v3.0.5 (B-16): the executor model is GLOBAL - one active profile for the
/// whole app - and the advisor's scope is the same. The worker argument may
/// be a profile name, a provider id (`profile:big`), or empty; all three
/// resolve to the same profile, so the self-review guard cannot be fooled by
/// the spelling.
pub fn worker_profile_name(cfg: &crate::config::Config, worker: &str) -> String {
    let w = worker.trim();
    if let Some(rest) = w.strip_prefix("profile:") {
        return rest.to_string();
    }
    if !w.is_empty() && w != "user-model" && w != "mock" {
        return w.to_string();
    }
    // The legacy [model] provider: the worker is not a named profile, but the
    // active profile still decides the model when one is configured.
    cfg.model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| &p.name == n))
        .or_else(|| cfg.profiles.first().map(|p| p.name.clone()))
        .unwrap_or_default()
}

/// The model id the worker really sends.
pub fn worker_model_id(cfg: &crate::config::Config, worker: &str) -> String {
    let name = worker_profile_name(cfg, worker);
    if let Some(p) = cfg.profiles.iter().find(|p| p.name == name) {
        if !p.model.trim().is_empty() {
            return p.model.trim().to_string();
        }
    }
    cfg.model
        .as_ref()
        .map(|m| m.model_name.trim().to_string())
        .unwrap_or_default()
}

/// Resolve the advisor for one turn, and say why it did not take part.
///
/// The guard has two halves, and both matter:
///   * the SAME PROFILE as the worker - the obvious self-review;
///   * a DIFFERENT profile that carries the SAME MODEL id - the same model
///     under another name, which is the same self-review.
///
/// The old guard compared a profile NAME with a provider id, so it never
/// fired in the GUI: the advisor ran a review of the worker WITH the worker's
/// own model, and the user never learned about it.
pub fn resolve(cfg: &crate::config::Config, worker_profile: &str) -> AdvisorStart {
    let a = &cfg.advisor;
    if !a.is_usable() {
        return AdvisorStart::Skipped(AdvisorSkip::NotConfigured);
    }
    let effective_worker = worker_profile_name(cfg, worker_profile);
    if !effective_worker.is_empty() && a.profile == effective_worker {
        tracing::warn!(
            profile = %a.profile,
            "advisor profile is the worker profile; refusing a self-review"
        );
        return AdvisorStart::Skipped(AdvisorSkip::SameProfile {
            advisor_profile: a.profile.clone(),
            worker_profile: effective_worker,
        });
    }
    let p = match cfg.profiles.iter().find(|p| p.name == a.profile) {
        Some(p) => p,
        None => {
            tracing::warn!(profile = %a.profile, "advisor profile not found; advisor disabled");
            return AdvisorStart::Skipped(AdvisorSkip::ProfileMissing {
                advisor_profile: a.profile.clone(),
            });
        }
    };
    // The same model under a different profile name is still a self-review.
    let worker_model = worker_model_id(cfg, worker_profile);
    let advisor_model = p.model.trim();
    if !worker_model.is_empty()
        && !advisor_model.is_empty()
        && worker_model.eq_ignore_ascii_case(advisor_model)
    {
        tracing::warn!(
            profile = %a.profile,
            model = %advisor_model,
            "advisor model is the worker model; refusing a self-review"
        );
        return AdvisorStart::Skipped(AdvisorSkip::SameModel {
            advisor_profile: a.profile.clone(),
            worker_profile: effective_worker,
            model: advisor_model.to_string(),
        });
    }
    // An advisor is a short review, not a build: cap its transport timeout so a
    // hung endpoint cannot make Stop look dead for the full tool timeout.
    let timeout = cfg.tools.timeout_secs.clamp(20, 60) as u64;
    match crate::providers::build_provider_with(Some(cfg), p, a.profile.clone(), timeout, 2, None, false, "") {
        Ok(provider) => AdvisorStart::Ready(std::sync::Arc::new(Advisor::new(
            std::sync::Arc::from(provider),
            p.model.clone(),
            a.clone(),
        ))),
        Err(e) => {
            tracing::warn!(error = %e, profile = %a.profile, "could not build the advisor provider");
            AdvisorStart::Skipped(AdvisorSkip::ProviderFailed {
                advisor_profile: a.profile.clone(),
                error: format!("{e}"),
            })
        }
    }
}

/// Signals the policy needs. Kept as a struct so the loop passes one value and
/// the rule stays unit-testable without an Agent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Signals {
    pub tool_calls: usize,
    pub consecutive_failures: usize,
    pub idle_rounds: usize,
}

/// Per-turn budget + trigger rules.
pub struct AdvisorPolicy {
    cfg: AdvisorConfig,
    consulted: usize,
    last_step: usize,
    plan_checked: bool,
}

impl AdvisorPolicy {
    pub fn new(cfg: AdvisorConfig) -> Self {
        Self {
            cfg,
            consulted: 0,
            last_step: 0,
            plan_checked: false,
        }
    }

    pub fn consulted(&self) -> usize {
        self.consulted
    }

    /// Decide whether THIS step boundary should consult. Pure with respect to
    /// the clock and the network; only the counters advance.
    pub fn consider(
        &mut self,
        step: usize,
        since_last: usize,
        signals: Signals,
    ) -> Option<AdvisorTrigger> {
        if !self.cfg.is_usable() || self.cfg.mode == AdvisorMode::Off {
            return None;
        }
        if self.cfg.mode == AdvisorMode::Manual {
            return None;
        }
        if self.consulted >= self.cfg.budget() {
            return None;
        }
        // One consultation per step boundary, and never before the worker has
        // actually done something (step 0/1 is the plan itself).
        if since_last == 0 && self.consulted > 0 {
            return None;
        }
        let trigger = if !self.plan_checked && step >= 2 && signals.tool_calls > 0 {
            Some(AdvisorTrigger::PlanCheck)
        } else if signals.consecutive_failures >= 2 || signals.idle_rounds >= 2 {
            Some(AdvisorTrigger::Unstick)
        } else if self.cfg.mode == AdvisorMode::Always
            || step.saturating_sub(self.last_step) >= self.cfg.interval()
        {
            Some(AdvisorTrigger::Checkpoint)
        } else {
            None
        };
        if let Some(t) = trigger {
            self.consulted += 1;
            self.last_step = step;
            if t == AdvisorTrigger::PlanCheck {
                self.plan_checked = true;
            }
        }
        trigger
    }
}

/// Parse a VERDICT line (or a Chinese "conclusion: go" line) out of the first few lines.
pub fn parse_verdict(text: &str) -> AdviceVerdict {
    // P2-45: read the verdict TOKEN that follows the keyword instead of
    // substring-matching the whole line. "VERDICT: GO — do not STOP here" is a
    // Go; the old `up.contains(" STOP")` read the reassurance as a verdict.
    for line in text.lines().take(6) {
        let up = line.to_ascii_uppercase();
        if let Some(pos) = up.find("VERDICT") {
            let rest = up[pos + "VERDICT".len()..]
                .trim_start_matches(|c: char| c == ':' || c == '\u{ff1a}' || c == '-' || c == '*' || c == '[' || c == ']' || c.is_whitespace());
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            match token.as_str() {
                "STOP" => return AdviceVerdict::Stop,
                "CAUTION" | "WARN" | "WARNING" => return AdviceVerdict::Caution,
                "GO" | "CONTINUE" | "OK" | "PROCEED" => return AdviceVerdict::Go,
                _ => {}
            }
        }
        for key in ["\u{7ed3}\u{8bba}", "\u{5224}\u{5b9a}"] {
            if let Some(pos) = line.find(key) {
                let rest = line[pos + key.len()..]
                    .trim_start_matches(|c: char| c == ':' || c == '\u{ff1a}' || c == '-' || c == '*' || c == '[' || c == ']' || c == '\u{3010}' || c == '\u{3011}' || c.is_whitespace());
                if rest.starts_with("\u{505c}\u{6b62}") || rest.starts_with("\u{5426}\u{51b3}") {
                    return AdviceVerdict::Stop;
                }
                if rest.starts_with("\u{6ce8}\u{610f}") || rest.starts_with("\u{8c28}\u{614e}") {
                    return AdviceVerdict::Caution;
                }
                if rest.starts_with("\u{901a}\u{8fc7}") || rest.starts_with("\u{7ee7}\u{7eed}") {
                    return AdviceVerdict::Go;
                }
            }
        }
    }
    AdviceVerdict::Unknown
}

const MAX_BRIEF_CHARS: usize = 6_000;

/// Build a compact, bounded brief from the transcript. Every message is cut, and
/// the whole thing is capped: the advisor must never become the reason a turn
/// overflows the context window.
pub fn build_brief(task: &str, transcript: &[ChatMessage], keep: usize) -> String {
    let mut out = String::new();
    out.push_str("TASK: ");
    out.push_str(&one_line(task, 500));
    out.push_str("\n\nRECENT TURNS (oldest first):\n");
    let start = transcript.len().saturating_sub(keep.max(1));
    for m in &transcript[start..] {
        // Never show the advisor its own earlier note as "USER": the note is a
        // user-role message, and feeding it back makes the second review sound
        // like a reply to the first instead of a check of the worker.
        if m.content.contains("[ADVISOR REVIEW") {
            continue;
        }
        let role = match m.role {
            crate::provider::Role::System => continue,
            crate::provider::Role::User => "USER",
            crate::provider::Role::Assistant => "WORKER",
            crate::provider::Role::Tool => "TOOL",
        };
        if m.content.trim().is_empty() && m.tool_calls.is_empty() {
            continue;
        }
        out.push_str(&format!("- {role}: "));
        if !m.content.trim().is_empty() {
            out.push_str(&one_line(&m.content, 300));
        }
        for c in &m.tool_calls {
            out.push_str(&format!(
                "\n  → {}({})",
                c.name,
                one_line(&c.arguments.to_string(), 220)
            ));
        }
        out.push('\n');
        if out.chars().count() > MAX_BRIEF_CHARS {
            out = out.chars().take(MAX_BRIEF_CHARS).collect();
            out.push_str("\n[brief truncated]\n");
            break;
        }
    }
    out
}

fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// The advisor's own contract. Short on purpose: a long prompt makes a second
/// model repeat the worker's plan instead of judging it.
pub fn system_prompt() -> String {
    r#"You are the ADVISOR inside Close Agent, a local-first coding agent.

A second model (the WORKER) is doing the task and has asked you to review its
state. You have no tools and no filesystem: judge only from the brief.

Rules
- Be specific. Name the file, the command, or the assumption you doubt.
- Prefer "what the worker has not checked yet" over restating what it did.
- If the worker is on track, say so in one line and give the single highest-value
  next check. Do not invent work.
- If the worker is looping, stop it: name the loop and the different approach.
- Never write code the worker should paste; describe the move instead.
- Reply in the task's language.

Output (exactly these four lines, then at most 120 words):
VERDICT: GO | CAUTION | STOP
FINDINGS: one line
RISKS: one line
NEXT: one line"#
        .to_string()
}

// ── Active advisor (thread-local) ───────────────────────────────────────────
//
// Tools run on the worker's thread (or on a scoped thread it spawns). The
// consult_advisor tool needs the advisor that belongs to THIS run, not a
// process-global one: two conversations may have different advisors.

thread_local! {
    static ACTIVE: RefCell<Option<ActiveAdvisor>> = const { RefCell::new(None) };
}

struct ActiveAdvisor {
    advisor: Arc<Advisor>,
    brief: String,
    task: String,
}

/// Install the advisor for the current thread; the guard restores the previous
/// value on drop (mirrors spawn_agent::ParentCtxGuard).
pub struct ActiveAdvisorGuard {
    old: Option<ActiveAdvisor>,
}

impl ActiveAdvisorGuard {
    pub fn install(advisor: Arc<Advisor>, task: impl Into<String>, brief: impl Into<String>) -> Self {
        let old = ACTIVE.with(|slot| {
            slot.replace(Some(ActiveAdvisor {
                advisor,
                brief: brief.into(),
                task: task.into(),
            }))
        });
        Self { old }
    }
}

impl Drop for ActiveAdvisorGuard {
    fn drop(&mut self) {
        ACTIVE.with(|slot| {
            *slot.borrow_mut() = self.old.take();
        });
    }
}

/// Keep the brief current so an on-demand consult sees the latest tool result.
pub fn update_active_brief(brief: impl Into<String>) {
    ACTIVE.with(|slot| {
        if let Some(a) = slot.borrow_mut().as_mut() {
            a.brief = brief.into();
        }
    });
}

pub fn has_active() -> bool {
    ACTIVE.with(|slot| slot.borrow().is_some())
}

/// Consult the advisor installed for this thread. None when there is no
/// advisor (CLI without one, sub-agent that did not inherit it) or when the
/// provider failed.
pub fn consult_active(question: &str, extra: &str) -> Option<Advice> {
    ACTIVE.with(|slot| {
        let a = slot.borrow();
        let a = a.as_ref()?;
        let mut brief = a.brief.clone();
        if !extra.trim().is_empty() {
            brief.push_str("\n\n## The worker adds\n");
            brief.push_str(extra.trim());
        }
        let _ = &a.task;
        a.advisor
            .consult(&brief, question, AdvisorTrigger::OnDemand)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ChatResponse;
    use std::sync::atomic::AtomicUsize;

    struct Fake {
        reply: String,
        calls: Arc<AtomicUsize>,
        fail: bool,
    }

    impl ModelProvider for Fake {
        fn id(&self) -> &str {
            "fake-advisor"
        }
        fn model(&self) -> &str {
            "advisor-test-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                anyhow::bail!("advisor endpoint returned 500");
            }
            Ok(ChatResponse::text(self.reply.clone()))
        }
    }

    fn cfg() -> AdvisorConfig {
        AdvisorConfig {
            enabled: true,
            profile: "advisor".into(),
            mode: AdvisorMode::Auto,
            max_per_turn: 0,
            every_steps: 0,
        }
    }

    #[test]
    fn budget_defaults_and_interval_are_bounded() {
        let mut c = cfg();
        assert_eq!(c.budget(), 3);
        assert_eq!(c.interval(), 6);
        c.max_per_turn = 99;
        c.every_steps = 1;
        assert_eq!(c.budget(), 12);
        assert_eq!(c.interval(), 2);
    }

    #[test]
    fn disabled_or_profileless_is_not_usable() {
        let mut c = cfg();
        c.enabled = false;
        assert!(!c.is_usable());
        let mut c = cfg();
        c.profile = "  ".into();
        assert!(!c.is_usable());
    }

    #[test]
    fn policy_waits_for_the_first_tool_batch_then_budgets() {
        let mut p = AdvisorPolicy::new(cfg());
        let sig = Signals { tool_calls: 2, ..Default::default() };
        assert_eq!(p.consider(1, 1, sig), None, "step 1 is the plan itself");
        assert_eq!(p.consider(2, 1, sig), Some(AdvisorTrigger::PlanCheck));
        assert_eq!(p.consider(3, 1, sig), None, "interval not reached");
        assert_eq!(p.consider(8, 6, sig), Some(AdvisorTrigger::Checkpoint));
        assert_eq!(p.consider(14, 6, sig), Some(AdvisorTrigger::Checkpoint));
        assert_eq!(p.consulted(), 3);
        assert_eq!(p.consider(20, 6, sig), None, "budget spent");
    }

    #[test]
    fn stuck_signal_beats_the_interval() {
        let mut p = AdvisorPolicy::new(cfg());
        let sig = Signals { tool_calls: 1, ..Default::default() };
        assert_eq!(p.consider(2, 1, sig), Some(AdvisorTrigger::PlanCheck));
        let stuck = Signals { tool_calls: 1, consecutive_failures: 2, idle_rounds: 0 };
        assert_eq!(p.consider(3, 1, stuck), Some(AdvisorTrigger::Unstick));
    }

    #[test]
    fn manual_and_off_never_consult_automatically() {
        let mut c = cfg();
        c.mode = AdvisorMode::Manual;
        let mut p = AdvisorPolicy::new(c);
        assert_eq!(p.consider(9, 9, Signals { tool_calls: 3, ..Default::default() }), None);
        let mut c = cfg();
        c.mode = AdvisorMode::Off;
        let mut p = AdvisorPolicy::new(c);
        assert_eq!(p.consider(9, 9, Signals { tool_calls: 3, ..Default::default() }), None);
    }

    #[test]
    fn verdict_parsing_is_anchored_and_bilingual() {
        assert_eq!(parse_verdict("VERDICT: GO\nFINDINGS: ok"), AdviceVerdict::Go);
        assert_eq!(parse_verdict("verdict: caution\nx"), AdviceVerdict::Caution);
        assert_eq!(parse_verdict("VERDICT: STOP\nlooping"), AdviceVerdict::Stop);
        assert_eq!(parse_verdict("\u{7ed3}\u{8bba}\u{ff1a}\u{901a}\u{8fc7}\n\u{7ee7}\u{7eed}"), AdviceVerdict::Go);
        assert_eq!(parse_verdict("\u{7ed3}\u{8bba}\u{ff1a}\u{505c}\u{6b62}\n\u{522b}\u{518d}\u{8bd5}"), AdviceVerdict::Stop);
        assert_eq!(parse_verdict("looks fine to me"), AdviceVerdict::Unknown);
    }

    #[test]
    fn consult_counts_calls_and_returns_parsed_advice() {
        let calls = Arc::new(AtomicUsize::new(0));
        let a = Advisor::new(
            Arc::new(Fake { reply: "VERDICT: CAUTION\nFINDINGS: tests not run".into(), calls: calls.clone(), fail: false }),
            "advisor-test-model",
            cfg(),
        );
        let adv = a.consult("TASK: x", "", AdvisorTrigger::PlanCheck).unwrap();
        assert_eq!(adv.verdict, AdviceVerdict::Caution);
        assert_eq!(adv.model, "advisor-test-model");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(adv.as_worker_note().contains("internal, not the user"));
        assert_eq!(a.failures(), 0);
    }

    #[test]
    fn provider_failure_is_not_fatal_and_is_counted() {
        let calls = Arc::new(AtomicUsize::new(0));
        let a = Advisor::new(
            Arc::new(Fake { reply: String::new(), calls, fail: true }),
            "m",
            cfg(),
        );
        assert!(a.consult("brief", "q", AdvisorTrigger::Unstick).is_none());
        assert_eq!(a.failures(), 1);
        assert!(a.last_error().unwrap().contains("500"));
    }

    #[test]
    fn empty_reply_is_a_failure_not_advice() {
        let calls = Arc::new(AtomicUsize::new(0));
        let a = Advisor::new(Arc::new(Fake { reply: "   ".into(), calls, fail: false }), "m", cfg());
        assert!(a.consult("brief", "", AdvisorTrigger::Checkpoint).is_none());
        assert_eq!(a.failures(), 1);
    }

    #[test]
    fn brief_is_bounded_and_skips_system_messages() {
        let mut t = vec![ChatMessage::system("SECRET SYSTEM PROMPT")];
        for i in 0..40 {
            t.push(ChatMessage::assistant(format!("message {i} {}", "x".repeat(500))));
        }
        let b = build_brief("do the thing", &t, 40);
        assert!(!b.contains("SECRET SYSTEM PROMPT"));
        assert!(b.chars().count() <= MAX_BRIEF_CHARS + 40);
        assert!(b.starts_with("TASK: do the thing"));
    }

    #[test]
    fn brief_keeps_newest_turns() {
        let t = vec![
            ChatMessage::user("DROP_ME_AAAA"),
            ChatMessage::assistant("KEEP_ME_BBBB"),
            ChatMessage::user("KEEP_ME_CCCC"),
        ];
        let b = build_brief("t", &t, 2);
        assert!(!b.contains("DROP_ME_AAAA"), "the dropped turn must not appear");
        assert!(b.contains("KEEP_ME_CCCC"));
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-45: parse_verdict matched STOP / the Chinese caution keyword anywhere on the VERDICT line, so
    /// "VERDICT: GO - do not STOP here" was read as Stop.
    #[test]
    fn p2_45_verdict_reads_the_token_not_a_later_word() {
        assert_eq!(
            parse_verdict("VERDICT: GO \u{2014} do not STOP here"),
            AdviceVerdict::Go,
            "a reassurance containing STOP is still a GO"
        );
        assert_eq!(parse_verdict("VERDICT: STOP\nlooping"), AdviceVerdict::Stop);
        assert_eq!(parse_verdict("\u{7ed3}\u{8bba}\u{ff1a}\u{901a}\u{8fc7}\u{ff08}\u{4e0d}\u{662f}\u{505c}\u{6b62}\u{ff09}"), AdviceVerdict::Go);
        assert_eq!(parse_verdict("\u{7ed3}\u{8bba}\u{ff1a}\u{505c}\u{6b62}\n\u{522b}\u{518d}\u{8bd5}"), AdviceVerdict::Stop);
    }
}
