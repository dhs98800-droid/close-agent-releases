//! API DTOs and shared enums for the Web GUI server.

use serde::{Deserialize, Serialize};

/// Agent execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum AgentMode {
    Plan,
    #[default]
    Do,
}

/// POST /api/chat body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub input: String,
    #[serde(default)]
    pub mode: AgentMode,
    /// Uploaded attachment metadata (P8 task 3): path/name/mime.
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
    /// Conversation captured when the user pressed Send. Optional only for
    /// backward compatibility with older clients; new clients always send it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// v4.0.0 QA (B1): client-generated task id. Stored BEFORE the request is
    /// sent so fast SSE frames are attributed correctly; older clients omit it
    /// and still get a server-generated id (fully backward compatible).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// One uploaded attachment referenced by a chat request (P8 task 3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachmentRef {
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
    /// v1.0.59: extracted document text (PDF/DOCX/XLSX/PPTX/RTF/text), capped.
    /// Persisted with the message so the model still sees the content after a
    /// restart, and so non-text formats are actually usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// v1.0.59: extraction kind ("text"|"pdf"|"docx"|...) for display/notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

impl AttachmentRef {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/") || matches!(self.kind.as_deref(), Some("image"))
    }
}

/// P16: POST /api/ask body — the user's answer to an ask_user question.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskAnswerRequest {
    pub ask_id: String,
    pub answer: String,
}

/// v1.0.126: the click on an approval card.
///
/// `decision` is "approve" or "deny"; anything else is rejected by the handler.
/// The id is the ONLY identity: it was issued for one exact tool call and is
/// single-use (I1). A second click or an unknown id is 409, never a silent
/// "success".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDecisionRequest {
    pub approval_id: String,
    pub decision: String,
    /// v5.3.1 (T07): tick the "remember my choice" box on the card. When
    /// true, the answered call's tool/command is stored as a local rule and
    /// the gate answers the next identical call without a card. Absent means
    /// false: a client that does not know the field keeps old behaviour.
    #[serde(default)]
    pub remember: Option<bool>,
}

/// A tool-call summary attached to an assistant history entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSummary {
    pub name: String,
    pub status: String, // "ok" | "error" | "cancelled"
    pub output_truncated: String,
    /// v1.0.104 (audit **C-04**): the tool call's unique identity.
    ///
    /// 1.0.104 had no id at all — the GUI derived one from
    /// `hash(name + args)`, so two identical calls collided and the second
    /// card never finished. The id is minted by the agent and persisted here,
    /// which is what lets a replayed card bind to a late live event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// v1.0.104 (audit **R-01**): the tool's arguments, as raw JSON text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// v1.0.104 (audit **R-01**): the tool's RESULT.
    ///
    /// 1.0.104 persisted the tool's *identity* but never its *output*, so a
    /// replayed transcript could not show what the tool returned — the
    /// "execution record" the user expects simply did not exist in the store.
    /// Truncated to a few KB by the writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// v1.0.104 (audit **R-01**): the tool's error text, when it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One conversation entry in the in-memory session history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: u64,
    pub role: String, // "user" | "assistant" | "tool"
    pub content: String,
    pub ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_summary: Option<Vec<ToolSummary>>,
    /// P11 task 4: monotonic event order within the session.
    #[serde(default)]
    pub seq: i64,
    /// v1.0.59: files attached to this (user) message; persisted so they survive
    /// a restart and stay visible to the model on later turns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentRef>,
    /// v1.0.102: the assistant's chain-of-thought for this turn. Persisted so a
    /// reload still shows the expandable thought block, and echoed back to the
    /// model so it can see its OWN previous reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
}

/// Agent state snapshot exposed by GET /api/state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStateSnapshot {
    /// idle | running | cancelling | completed | failed | cancelled
    ///
    /// v1.0.125: `waiting_confirm` / `waiting_override` are gone with the two
    /// channels they described. A high-risk call no longer parks the run — it
    /// answers `confirm_required` and the turn continues normally.
    pub status: String,
    pub mode: Option<String>,
    pub current_task_id: Option<String>,
    pub started_at: Option<String>,
    pub error: Option<String>,
    /// P10 task 7: context occupancy % (0-100) for the memory gauge.
    #[serde(default)]
    pub context_pct: u32,
    /// Rounds retained in the context window.
    #[serde(default)]
    pub retained_rounds: u32,
    /// Compressed summary of earlier turns (if compression happened).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_text: Option<String>,
    /// P27: active session id so the frontend can resync after reconnect/boot.
    #[serde(default)]
    pub active_session_id: String,
    /// v1.0.126: the approval currently waiting, if any. This is a HINT for the
    /// top bar only — it is not the decision carrier. The card is rebuilt from
    /// the persisted tool row, so losing this field cannot approve anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_approval: Option<String>,
}

impl Default for AgentStateSnapshot {
    fn default() -> Self {
        Self {
            status: "idle".into(),
            mode: None,
            current_task_id: None,
            started_at: None,
            error: None,
            context_pct: 0,
            retained_rounds: 0,
            summary_text: None,
            active_session_id: String::new(),
            waiting_approval: None,
        }
    }
}

/// v3.0.6: what the capability probe measured for the ACTIVE endpoint.
///
/// The sentence is written in close-core (capability::Capabilities::summary) so
/// the words "not probed" and every value are tested there; this view only carries
/// them to the pane, which renders `summary` verbatim.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityView {
    /// "probed" | "unprobed".
    pub state: String,
    pub probed: bool,
    pub tools: String,
    pub parallel_tools: String,
    pub streaming: String,
    pub reasoning: String,
    pub window: Option<u64>,
    pub window_source: String,
    pub at: u64,
    /// The user-facing sentence, including the not-probed case.
    pub summary: String,
}

impl Default for CapabilityView {
    /// An empty view still says "not probed": a pane that renders the default must not
    /// look like a measured endpoint.
    fn default() -> Self {
        Self::from_caps(None)
    }
}

impl CapabilityView {
    pub fn from_caps(caps: Option<&close_core::capability::Capabilities>) -> Self {
        match caps {
            Some(c) => Self {
                state: if c.probed { "probed" } else { "unprobed" }.to_string(),
                probed: c.probed,
                tools: c.tools.as_str().to_string(),
                parallel_tools: c.parallel_tools.as_str().to_string(),
                streaming: c.streaming.as_str().to_string(),
                reasoning: c.reasoning.as_str().to_string(),
                window: c.window,
                window_source: c.window_source.as_str().to_string(),
                at: c.at,
                summary: c.summary(),
            },
            // Spelled out, NOT Default::default() on the tail: Default delegates
            // here, so constructing the tail recursively would overflow the stack.
            None => Self {
                state: "unprobed".to_string(),
                probed: false,
                tools: "unknown".to_string(),
                parallel_tools: "unknown".to_string(),
                streaming: "unknown".to_string(),
                reasoning: "unknown".to_string(),
                window: None,
                window_source: "assumed".to_string(),
                at: 0,
                summary: close_core::capability::Capabilities::default().summary(),
            },
        }
    }
}

/// Settings as exposed by GET /api/settings. The API key is masked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsView {
    pub base_url: String,
    pub api_key_masked: String,
    pub model: String,
    pub vision_enabled: bool,
    /// v1.0.60: where the EFFECTIVE vision value comes from:
    /// "user" | "profile" | "both" | "off". The runtime uses
    /// `profile.vision || [model].vision_enabled`, so the settings page must
    /// echo that OR-ed value and say which source made it active.
    #[serde(default)]
    pub vision_source: String,
    /// v4.0.2: effective video input capability + source ("user"|"profile"|"both"|"off").
    #[serde(default)]
    pub video_enabled: bool,
    #[serde(default)]
    pub video_source: String,
    /// v4.0.2: effective audio input capability + source.
    #[serde(default)]
    pub audio_enabled: bool,
    #[serde(default)]
    pub audio_source: String,
    pub autonomy_level: String,
    pub trust_mode: bool,
    /// P8 task 5: theme + general/safety settings.
    #[serde(default)]
    pub theme: String,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub cap_cloud: Option<u32>,
    #[serde(default)]
    pub cap_local: Option<u32>,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub data_dir: String,
    /// P12 task 5: explicit Python interpreter path (empty = auto-detect).
    #[serde(default)]
    pub python_path: String,
    /// P13 task 2: confirmation countdown seconds.
    #[serde(default)]
    pub confirm_timeout_secs: u32,
    /// v1.0.119: capability tier for child processes (read-only / workspace /
    /// danger). Echoed so the Safety pane shows the value actually in force.
    #[serde(default)]
    pub sandbox: String,
    /// v1.0.110: current output budget (tokens).
    #[serde(default)]
    pub max_tokens: u32,
    /// P13 task 5: max tool-call steps per run.
    #[serde(default)]
    pub max_steps: u32,
    /// P13 task 9: custom search endpoint.
    #[serde(default)]
    pub search_endpoint: String,
    /// P14 task 1: search provider + endpoints list.
    #[serde(default)]
    pub search_provider: String,
    #[serde(default)]
    pub search_key: String,
    #[serde(default)]
    pub search_url: String,
    #[serde(default)]
    pub search_endpoints: Vec<String>,
    /// P14 task 2: effective context window (tokens).
    #[serde(default)]
    pub context_window: u64,
    /// v1.0.58 (C): where the effective context window came from:
    /// "profile" | "user" | "probed" | "endpoint" | "auto" | "default".
    #[serde(default)]
    pub context_window_source: String,
    /// v3.0.6: the measured capabilities of the active endpoint (or not probed).
    #[serde(default)]
    pub capability: CapabilityView,
    /// P18 task 1: notification sounds enabled.
    #[serde(default)]
    pub sounds_enabled: bool,
    /// v3.0.5 (B-14): the task-list floating button. Default on (resident).
    #[serde(default)]
    pub todo_fab_enabled: bool,
    /// v3.0.6: automatic updates. ON out of the box; the pane is the one place
    /// that can switch it off.
    #[serde(default)]
    pub update_enabled: bool,
    /// v3.0.6: how often the app looks for a release, in hours (1..=168).
    #[serde(default)]
    pub update_check_hours: u64,
    /// v3.0.6: the release source — an `https://…/latest.json` URL or a GitHub
    /// `owner/name`. Empty means nothing is checked (the default install).
    #[serde(default)]
    pub update_source: String,
    /// v3.0.6: how many trusted update keys are in force. The key itself is
    /// public, but the pane only needs the count and a short prefix.
    #[serde(default)]
    pub update_trusted_keys: usize,
    #[serde(default)]
    pub update_key_prefix: String,
    /// P20 task 2: Rust toolchain (cargo/rustc) available.
    #[serde(default)]
    pub rust_toolchain: bool,
    /// v1.0.113: effective HTTP API shape ("openai" | "anthropic" | "gemini").
    #[serde(default)]
    pub wire_api: String,
    /// v1.0.126: `[tools].intercept` as CONFIGURED ("auto" when the file leaves
    /// it empty). The GUI needs the configured value and the effective one:
    /// `auto` under `sandbox = "danger"` means "off", and the user must see that.
    #[serde(default)]
    pub intercept: String,
    /// The tier actually in force after the sandbox derivation.
    #[serde(default)]
    pub intercept_effective: String,
    /// Where `intercept_effective` came from: "explicit" | "sandbox".
    #[serde(default)]
    pub intercept_source: String,
    #[serde(default)]
    pub judge_enabled: bool,
    /// v1.0.126: the nine risk categories, read from `safety::RISK_CLASSES`
    /// (single source of truth — never re-typed in JS).
    #[serde(default)]
    pub risk_classes: Vec<RiskClassView>,
    /// v1.0.126 `[tools] approval_timeout_secs` (0 = default 600).
    #[serde(default)]
    pub approval_timeout_secs: u32,
    /// v3.0.6 `[tools] judge_timeout_ms` (0 = default 2000). How long the
    /// approval gate waits for the judge model before falling back to the
    /// deterministic table.
    #[serde(default)]
    pub judge_timeout_ms: u64,
    /// v3.0.3 F1: `[tools] max_turn_secs`, the per-turn wall clock, in SECONDS.
    /// The settings pane edits minutes and converts; 0 = no limit.
    #[serde(default)]
    pub max_turn_secs: u64,
    /// v3.2: honest sandbox capability ("kernel" | "policy-only").
    #[serde(default)]
    pub sandbox_capability: String,
    /// v3.2: selected kernel runner identity, empty when none.
    #[serde(default)]
    pub sandbox_runner: String,
    /// v3.2: enforcement completeness ("full" | "partial"), empty when none.
    #[serde(default)]
    pub sandbox_enforcement: String,
    /// v3.2: one sentence on the active backend / fail-closed fallback.
    #[serde(default)]
    pub sandbox_detail: String,
    /// v3.2: project trust level ("untrusted" | "trusted").
    #[serde(default)]
    pub sandbox_trust: String,
    /// v3.2: trust-aware preset catalog.
    #[serde(default)]
    pub permission_presets: Vec<close_core::permissions::PresetOption>,
    /// v3.2: default preset name in the catalog.
    #[serde(default)]
    pub default_preset: String,
    /// v3.2: preset matching the configured knobs.
    #[serde(default)]
    pub current_preset: String,
    /// v3.2: deployment approval policy ("ask" | "never").
    #[serde(default)]
    pub approval_policy: String,
    /// v3.2: downgrade notice message when project trust narrowed the config.
    #[serde(default)]
    pub sandbox_downgrade: String,
    /// v3.2: canonical workspace the sandbox status was taken for.
    #[serde(default)]
    pub sandbox_workspace: String,
    /// v3.0 R13-A: the outbound tier in force ("off" | "log" | "strict").
    #[serde(default)]
    pub net_mode: String,
    /// v3.0 R13-A: the [net] allow list, as configured.
    #[serde(default)]
    pub net_allow: Vec<String>,
    /// v3.0 R13-A: the exact boundary sentence the settings pane renders, so the
    /// UI cannot come to describe a stronger guarantee than the code gives.
    #[serde(default)]
    pub egress_limits: String,
    /// v3.0 R13-B: keys the keychain could not hand back. Shown in red next to
    /// the key field — never as "no key configured".
    ///
    /// v3.0 R20: the pane renders `key_slots` instead. This list stays as
    /// the one-sentence-per-slot channel for the log and for anything else
    /// that wants the raw text.
    #[serde(default)]
    pub key_errors: Vec<String>,
    /// v3.0 R20: the key slots, STRUCTURED. One row per model, with the
    /// state a front end branches on and a reason code it can write once
    /// for the whole list.
    #[serde(default)]
    pub key_slots: Vec<KeySlotView>,
    /// v3.0 R13-B: "os-keychain" | "memory".
    #[serde(default)]
    pub keyring_store: String,
    /// v3.0 R13-C-1: config.toml exists but could not be parsed. Rendered in the
    /// same banner as a keychain error, because both mean "what you see is not
    /// what the app is using".
    #[serde(default)]
    pub config_error: String,
    /// v3.1.1 (G04): true when no usable model provider is configured yet
    /// (fresh install or key removed). The first-run wizard opens only then;
    /// an existing saved key or local endpoint never re-runs it.
    #[serde(default)]
    pub needs_setup: bool,
}

/// v3.0 R20: one key slot, as the settings pane shows it.
///
/// `state` is "ok" | "plaintext" | "none" | "pending" |
/// "unauthorized" | "missing" | "unavailable"; `storage` is "keychain" |
/// "plaintext" | "none"; `reason` is the reason code ("unauthorized" |
/// "missing" | "unavailable") or empty.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeySlotView {
    pub id: String,
    pub label: String,
    pub state: String,
    pub storage: String,
    pub reason: String,
    /// True when the user CHOSE to keep this key in plaintext.
    pub plaintext_by_choice: bool,
}

/// One high-risk category as the Safety pane displays it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskClassView {
    pub id: String,
    pub label: String,
}

/// Payload for POST /api/settings. An empty `api_key` means "keep the old one".
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsUpdate {
    /// v3.2: deployment default approval policy ("ask" | "never"); absent = unchanged.
    #[serde(default)]
    pub approval_policy: Option<String>,
    /// v3.0 R13-A: "off" | "log" | "strict"; absent = unchanged.
    #[serde(default)]
    pub net_mode: Option<String>,
    /// v3.0 R13-A: replaces the [net] allow list when present.
    #[serde(default)]
    pub net_allow: Option<Vec<String>>,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub vision_enabled: Option<bool>,
    /// v4.0.2: per-model video/audio input toggles.
    #[serde(default)]
    pub video_enabled: Option<bool>,
    #[serde(default)]
    pub audio_enabled: Option<bool>,
    #[serde(default)]
    pub autonomy_level: Option<String>,
    #[serde(default)]
    pub trust_mode: Option<bool>,
    /// P8 task 5.
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub cap_cloud: Option<u32>,
    #[serde(default)]
    pub cap_local: Option<u32>,
    #[serde(default)]
    pub workspace: Option<String>,
    /// P12 task 5: explicit Python interpreter path override.
    #[serde(default)]
    pub python_path: Option<String>,
    /// P13 task 2: confirmation countdown seconds override.
    #[serde(default)]
    pub confirm_timeout_secs: Option<u32>,
    /// v1.0.119: change the sandbox tier from Settings.
    #[serde(default)]
    pub sandbox: Option<String>,
    /// v1.0.126: intercept tier. Empty / "auto" follows the sandbox; unknown
    /// values are normalised to "smart" before they are stored.
    #[serde(default)]
    pub intercept: Option<String>,
    #[serde(default)]
    pub judge_enabled: Option<bool>,
    /// v1.0.126: approval wait ceiling. 0 = default (600 s).
    #[serde(default)]
    pub approval_timeout_secs: Option<u32>,
    /// v3.0.6: the judge deadline in MILLISECONDS. 0 = default (2000).
    ///
    /// `Value` for the same reason `max_turn_secs` is: a negative, a word or a
    /// value above the ceiling must come back as a readable 400, never as
    /// serde's 422 with a JSON path.
    #[serde(default)]
    pub judge_timeout_ms: Option<serde_json::Value>,
    /// v3.0.3 F1: the per-turn wall clock in SECONDS (0 = no limit).
    ///
    /// Deliberately `Value`, not `u64`: `-5` and `"abc"` must come back as a
    /// READABLE 400 ("max_turn_secs needs a whole number of seconds"), not as
    /// serde's 422 with a JSON path. The handler validates the range and never
    /// clamps. Absent / null = unchanged.
    #[serde(default)]
    pub max_turn_secs: Option<serde_json::Value>,
    /// P13 task 5: max tool-call steps override.
    #[serde(default)]
    pub max_steps: Option<u32>,
    /// v1.0.110: the output budget is user-facing. Reasoning tokens count
    /// against it, so a small value silently truncates thinking.
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// P13 task 9: custom search endpoint override.
    #[serde(default)]
    pub search_endpoint: Option<String>,
    /// P14 task 1: search provider / key / url / endpoints.
    #[serde(default)]
    pub search_provider: Option<String>,
    #[serde(default)]
    pub search_key: Option<String>,
    #[serde(default)]
    pub search_url: Option<String>,
    #[serde(default)]
    pub search_endpoints: Option<Vec<String>>,
    /// P18 task 1: notification sounds toggle.
    #[serde(default)]
    pub sounds_enabled: Option<bool>,
    /// v3.0.5 (B-14): the task-list floating button toggle (default on).
    #[serde(default)]
    pub todo_fab_enabled: Option<bool>,
    /// v3.0.6: the automatic-update switch. Absent = unchanged.
    #[serde(default)]
    pub update_enabled: Option<bool>,
    /// v3.0.6: check interval in hours. `Value` for the same reason
    /// `max_turn_secs` is: `-1` or `"daily"` must be a readable 400, not
    /// serde's 422 with a JSON path. 0 = the 6 h default; over 168 is refused.
    #[serde(default)]
    pub update_check_hours: Option<serde_json::Value>,
    /// v3.0.6: `https://…/latest.json` or GitHub `owner/name`; empty clears it.
    #[serde(default)]
    pub update_source: Option<String>,
    /// v3.0.6: add a trusted ed25519 public key (64 hex). Empty = leave the
    /// anchors alone; the pane never echoes the key back.
    #[serde(default)]
    pub update_pubkey: Option<String>,
    /// v1.0.113: HTTP API shape for the legacy [model] form.
    #[serde(default)]
    pub wire_api: Option<String>,
}

/// Mask an API key for display.
///
/// v3.0.11 (audit P2-28): the old rule always kept `first 3 + last 4`, so a
/// 9-character key (`sk-123456`) came back as `sk-****3456` — 7 of 9
/// characters visible. Visible characters are now capped at ~40% of the key:
///   * len <= 8            -> `****`               (nothing revealed)
///   * 9..=11              -> `****` + last 2       (2 chars)
///   * 12..=14             -> first 2 + `****` + last 2
///   * 15..=17             -> first 3 + `****` + last 3
///   * >= 18               -> first 3 + `****` + last 4
/// The middle is ALWAYS replaced, so a secret segment can never leak.
pub fn mask_api_key(key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = key.chars().collect();
    let len = chars.len();
    let (prefix_n, suffix_n) = match len {
        0..=8 => return "****".to_string(),
        9..=11 => (0, 2),
        12..=14 => (2, 2),
        15..=17 => (3, 3),
        _ => (3, 4),
    };
    let prefix: String = chars.iter().take(prefix_n).collect();
    let suffix: String = chars.iter().skip(len - suffix_n).collect();
    format!("{prefix}****{suffix}")
}

/// Body for POST /api/undo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoRequest {
    pub task_id: String,
    /// Optional: undo a single file change within the task (P10 task 7).
    #[serde(default)]
    pub path: Option<String>,
}

/// Response for POST /api/undo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoResult {
    pub ok: bool,
    pub summary: String,
}

/// A session in the session list (GET /api/sessions).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionDto {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    /// P19 task 2: per-session mode ("plan" | "do").
    #[serde(default)]
    pub mode: String,
    /// P35: conversation category for sidebar filtering.
    #[serde(default)]
    pub category: String,
    /// v1.0.96: pinned conversations sort first in the sidebar.
    #[serde(default)]
    pub pinned: bool,
    /// v1.5.0: 'chat' | 'close' | 'close_task'. The sidebar splits its list by
    /// this, so it must survive the DTO conversion.
    #[serde(default = "default_session_kind")]
    pub kind: String,
    /// v1.7.0: which folder this ordinary conversation is filed under.
    #[serde(default)]
    pub folder_id: String,
}

fn default_session_kind() -> String {
    "chat".to_string()
}

/// v1.7.0: one chat folder in the sidebar, with how many conversations it holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderDto {
    pub id: String,
    pub name: String,
    pub created_at: String,
    #[serde(default)]
    pub sort: i64,
    #[serde(default)]
    pub count: i64,
}

/// Body for POST /api/folders and PATCH /api/folders/{id}.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderNameRequest {
    #[serde(default)]
    pub name: String,
}

/// Body for POST /api/sessions/{id}/folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveSessionFolderRequest {
    /// Empty means "back to the default folder".
    #[serde(default)]
    pub folder_id: String,
}

/// Body for PATCH /api/sessions/:id (rename).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameSessionRequest {
    /// New title. Omitted when the client only toggles `pinned`.
    #[serde(default)]
    pub title: Option<String>,
    /// v1.0.96: pin / unpin. `Some(true)` pins, `Some(false)` unpins.
    #[serde(default)]
    pub pinned: Option<bool>,
}

/// Body for POST /api/session/active.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSessionRequest {
    pub session_id: String,
}

/// Uniform success response body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiOk {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// Uniform error response body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub ok: bool,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl ApiError {
    pub fn new(error: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: error.into(),
            message: Some(message.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_request_parses_mode_default() {
        let r: ChatRequest = serde_json::from_str(r#"{"input":"hi"}"#).unwrap();
        assert_eq!(r.mode, AgentMode::Do);
        let r: ChatRequest = serde_json::from_str(r#"{"input":"hi","mode":"plan"}"#).unwrap();
        assert_eq!(r.mode, AgentMode::Plan);
    }

    /// v1.0.125: the confirm/override channel is deleted, so the snapshot must
    /// not keep advertising a "waiting for the user" slot that nothing fills.
    /// The old `confirm_decision_serde` test asserted the shape of the removed
    /// enum; this asserts the removal itself, which is the new contract.
    #[test]
    fn snapshot_has_no_confirmation_slots() {
        let s = AgentStateSnapshot::default();
        let json = serde_json::to_value(&s).unwrap();
        assert!(json.get("waiting_confirm").is_none(), "waiting_confirm must be gone");
        assert!(json.get("waiting_override").is_none(), "waiting_override must be gone");
        assert_eq!(s.status, "idle");
    }

    #[test]
    fn snapshot_defaults_to_idle() {
        let s = AgentStateSnapshot::default();
        assert_eq!(s.status, "idle");
    }

    #[test]
    fn mask_api_key_masks_middle() {
        assert_eq!(mask_api_key(""), "");
        assert_eq!(mask_api_key("sk-1234"), "****");
        let masked = mask_api_key("sk-abcdef1234567890");
        assert_eq!(masked, "sk-****7890");
        assert!(!masked.contains("abcdef"), "secret middle must not leak");
    }

    /// v3.0.11 (audit P2-28): short keys used to reveal 7 of 9 characters.
    #[test]
    fn mask_api_key_short_keys_keep_no_more_than_reason() {
        // 9 chars: previously "sk-****3456"; now only the last 2 survive.
        assert_eq!(mask_api_key("sk-123456"), "****56");
        assert_eq!(mask_api_key("123456789"), "****89");
        assert_eq!(mask_api_key("12345678"), "****");
        assert_eq!(mask_api_key("12345678901"), "****01");
        assert_eq!(mask_api_key("123456789012"), "12****12");
        assert_eq!(mask_api_key("12345678901234"), "12****34");
        assert_eq!(mask_api_key("123456789012345"), "123****345");
        assert_eq!(mask_api_key("12345678901234567"), "123****567");
        assert_eq!(mask_api_key("123456789012345678"), "123****5678");
        // Every length: visible chars (non-*) never exceed 40% of the key,
        // and the middle is hidden.
        for len in 1..=64usize {
            let key: String = (0..len)
                .map(|i| std::char::from_u32(0x21 + (i % 90) as u32).unwrap())
                .collect();
            let masked = mask_api_key(&key);
            if len <= 8 {
                assert_eq!(masked, "****", "len={len}");
                continue;
            }
            let visible = masked.chars().filter(|c| *c != '*').count();
            assert!(
                visible * 5 <= len * 2,
                "len={len}: masked={masked} reveals {visible} chars (> 40%)"
            );
            assert!(masked.contains("****"), "len={len}: {masked}");
        }
        // Multi-byte characters are counted as chars, never split mid-byte.
        assert_eq!(
            mask_api_key(&"\u{5bc6}\u{94a5}".repeat(5)),
            "****\u{5bc6}\u{94a5}"
        );
    }

    #[test]
    fn settings_view_masks_key() {
        let v = SettingsView {
            base_url: "http://x".into(),
            api_key_masked: mask_api_key("sk-0123456789abcdef"),
            model: "m".into(),
            vision_enabled: false,
            vision_source: "off".into(),
            video_enabled: false,
            video_source: "off".into(),
            audio_enabled: false,
            audio_source: "off".into(),
            autonomy_level: "balanced".into(),
            trust_mode: false,
            theme: "cli".into(),
            allowlist: vec!["exfiltration".into()],
            cap_cloud: None,
            cap_local: Some(4),
            workspace: String::new(),
            data_dir: "/tmp/close".into(),
            python_path: String::new(),
            sandbox: "workspace".into(),
            max_tokens: 16_384,
            confirm_timeout_secs: 30,
            max_steps: 0,
            intercept: "auto".into(),
            intercept_effective: "smart".into(),
            intercept_source: "sandbox".into(),
            judge_enabled: true,
            risk_classes: vec![],
            approval_timeout_secs: 600,
            judge_timeout_ms: 2_000,
            max_turn_secs: 1800,
            sandbox_capability: String::new(),
            sandbox_runner: String::new(),
            sandbox_enforcement: String::new(),
            sandbox_detail: String::new(),
            sandbox_trust: String::new(),
            permission_presets: Vec::new(),
            default_preset: String::new(),
            current_preset: String::new(),
            approval_policy: String::new(),
            sandbox_downgrade: String::new(),
            sandbox_workspace: String::new(),
            search_endpoint: String::new(),
            search_provider: String::new(),
            search_key: String::new(),
            search_url: String::new(),
            search_endpoints: Vec::new(),
            context_window: 128_000,
            context_window_source: "default".to_string(),
            capability: CapabilityView::default(),
            sounds_enabled: true,
            todo_fab_enabled: true,
            update_enabled: true,
            update_check_hours: 6,
            update_source: String::new(),
            update_trusted_keys: 0,
            update_key_prefix: String::new(),
            rust_toolchain: false,
            wire_api: "openai".into(),
            net_mode: "log".into(),
            net_allow: Vec::new(),
            egress_limits: close_core::net::EGRESS_LIMITS.to_string(),
            key_errors: Vec::new(),
            key_slots: Vec::new(),
            keyring_store: "memory".into(),
            config_error: String::new(),
            needs_setup: false,
        };
        let json = serde_json::to_value(&v).unwrap();
        assert!(json["api_key_masked"].as_str().unwrap().contains("****"));
        assert!(json["api_key_masked"].as_str().unwrap().contains("cdef"));
        assert_eq!(json["theme"], "cli");
        assert_eq!(json["allowlist"][0], "exfiltration");
    }
}
