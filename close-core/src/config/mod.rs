//! Configuration - layered loading with hot-reload support

use serde::{Deserialize, Serialize};

use std::path::{Path, PathBuf};

/// P30: per-process cache of the parsed user config, keyed by file mtime so
/// settings/profile edits take effect on the next load without re-parsing the
/// TOML on every single task run (a hot path in run_one_task_blocking).
static USER_CONFIG_CACHE: std::sync::Mutex<Option<(String, std::path::PathBuf, Config)>> =
    std::sync::Mutex::new(None);

/// v3.0 R13-C-1: why the last `load_auto` could not use the user's file.
static LAST_LOAD_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// v3.0 R14-K: where the keychain stands for THIS process.
///
/// Startup must not read the OS keychain: after an ad-hoc re-sign the ACL no
/// longer matches the binary and the read parks forever behind an authorization
/// prompt. So the process starts in Deferred, the window comes up, and a
/// background prewarm moves it to Ready or Unavailable. This is deliberately NOT
/// a second health subsystem: the reason a key is missing still travels in
/// Config::key_errors, the field the settings pane already renders, and the
/// state here only says which of the three situations the user is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    /// No keychain read has been attempted yet (startup, or a prewarm running).
    Deferred,
    /// Every reference was read; the cache is warm and later loads cost nothing.
    Ready,
    /// At least one reference could not be read. Later loads do NOT retry (a
    /// locked keychain would cost every request its timeout); the user unlocks
    /// and presses retry.
    Unavailable,
}

static KEY_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

/// What a prewarm found, for the log, the status endpoint and the tests.
#[derive(Debug, Clone)]
pub struct KeyPrewarm {
    pub state: KeyState,
    pub references: usize,
    pub resolved: usize,
    pub failures: Vec<String>,
    /// v3.0 R20: the same failures as (slot id, cause). The string form is
    /// for humans and the log; this pair is what the settings pane needs,
    /// because "the entry was deleted" and "the keychain did not answer"
    /// are different problems with different fixes.
    pub failure_causes: Vec<(String, String)>,
}

/// v3.0 R20: the last prewarm's per-slot causes.
///
/// The global key state says "the keychain did not answer"; the per-slot
/// cause says WHICH kind of failure this slot had. The settings pane needs
/// the difference, and it needs it per row — not as one global sentence.
static PREWARM_FAILURES: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// v3.0 R2-E: where pictures come from.
///
/// Empty `base_url` or `model` means "not configured": the tool must then tell
/// the user to fill this in and send ZERO requests. The key is stored the same
/// way every other provider key is stored in this file — plaintext TOML, no
/// encryption, and never echoed back through the API or the logs.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ImageConfig {
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    /// v3.0 R13-B: `keyring:<id>` when the key lives in the OS keychain. The two
    /// are never both set on disk — `save` seals a plaintext key into a
    /// reference before writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
    #[serde(default)]
    pub model: String,
    /// e.g. "1024x1024"; empty means the endpoint default.
    #[serde(default)]
    pub size: String,
}

/// v3.0 R20: one key slot, as the settings pane shows it.
///
/// The pane used to render the raw sentences `key_errors` carries, so six
/// broken keys meant six copies of the same red advice and the settings
/// page could not be used at all. This is the structured form: one row per
/// slot, a state a front end can branch on, and a REASON CODE — so the pane
/// can write the reason once instead of once per row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeySlotStatus {
    /// "model" | "profile:<name>" | "provider:<id>" | "image".
    pub id: String,
    /// The name the user recognises (profile name, model name). May be
    /// empty; the pane then falls back to its own wording.
    pub label: String,
    /// "ok" | "plaintext" | "none" | "pending" | "unauthorized" |
    /// "missing" | "unavailable".
    pub state: String,
    /// Where the key lives right now: "keychain" | "plaintext" | "none".
    pub storage: String,
    /// The reason code, or "" when there is nothing to say. One of
    /// "unauthorized" | "missing" | "unavailable".
    pub reason: String,
    /// v3.0 R20: true when the user CHOSE to keep this key in plaintext.
    /// A keychain that refused a write also leaves plaintext behind, and
    /// those two must not look the same: the first one is a state the user
    /// picked and can undo, the second is a leftover.
    pub plaintext_by_choice: bool,
}

/// v3.0 R20: the keyring choices the user made, kept in config.toml.
///
/// The one thing that has to survive a restart is the CHOICE. A key the
/// user deliberately left in plaintext has to STAY in plaintext: the
/// ordinary save seals every plaintext key it finds, so without this
/// list the next save would quietly move the key back into the keychain
/// and the pane would claim a state the user never picked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeyringPrefs {
    /// Slot ids (e.g. "profile:xxx") the user chose to keep in plaintext.
    #[serde(default)]
    pub plaintext: Vec<String>,
}

/// Top-level keys a config.toml may contain (v3.0.6, P1).
///
/// A save keeps every key the file has that this build does not know, because
/// the alternative is deleting another tool's settings. But "the file has a key
/// the new document lacks" is ambiguous: it can mean UNKNOWN (keep it) or KNOWN
/// AND DELIBERATELY REMOVED (a cleared `[model]`, a reset section -- honour the
/// removal). This list resolves that: a missing key inside it is known, so its
/// absence means removal.
///
/// A test asserts that every key `Config::default()` serializes is listed here,
/// so adding a field cannot silently make it "unknown".
const KNOWN_TOP_LEVEL_KEYS: &[&str] = &[
    "advisor",
    "skills",
    "endpoint_window_caps",
    "endpoint_window_models",
    "endpoint_windows",
    "gateways",
    "image",
    "kernel",
    "keyring",
    "model",
    "net",
    "plugins",
    "profiles",
    "providers",
    "runtime",
    "storage",
    "tools",
    "update",
    "vendors",
];

/// Root configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub kernel: KernelConfig,
    pub runtime: RuntimeConfig,
    pub plugins: PluginConfig,
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub model: Option<ModelConfig>,
    #[serde(default)]
    pub tools: ToolConfig,
    /// P13 task 7: named model profiles for quick switching.
    #[serde(default)]
    pub profiles: Vec<ModelProfile>,
    /// User-owned vendor presets (`[[vendors]]`). Built-ins remain immutable;
    /// old config files deserialize with an empty list and need no migration.
    #[serde(default)]
    pub vendors: Vec<crate::vendor_presets::VendorPreset>,
    /// v1.3.5: self-update source (GitHub releases). Disabled by default.
    #[serde(default)]
    pub update: crate::update::UpdateConfig,
    /// v3.0 R2-E: image generation is its OWN endpoint, independent of the chat
    /// provider. Most chat endpoints have no `/images/generations`, so reusing
    /// the chat key would only produce a confusing 404 at generate time.
    #[serde(default)]
    pub image: ImageConfig,
    /// v1.3.0: context windows the ENDPOINT reported, keyed by profile name
    /// (written by model discovery). Outranks the static name table — a local
    /// model's real window is rarely a substring guess — and is outranked by a
    /// value the user typed.
    #[serde(default)]
    pub endpoint_windows: std::collections::BTreeMap<String, u64>,
    /// v1.3.0: per-profile ceiling the endpoint declared. Every effective
    /// window is clamped to it, so a user who typed 1_000_000 for a 128k model
    /// gets 128k instead of an HTTP 400 on the first long turn.
    #[serde(default)]
    pub endpoint_window_caps: std::collections::BTreeMap<String, u64>,
    /// v3.1.2 (P2-18): the model id each profile's endpoint window was
    /// discovered for. A profile that later switches to another model must not
    /// keep the old model's window/ceiling. Missing entry (older config) is
    /// treated as "no record" and the window still applies.
    #[serde(default)]
    pub endpoint_window_models: std::collections::BTreeMap<String, String>,
    /// v1.1.22: the advisor (second model). Missing table = disabled, so an
    /// existing config.toml keeps working with zero edits.
    #[serde(default)]
    pub advisor: crate::advisor::AdvisorConfig,
    /// v3.0 R9-H3-2: how much disk the data directory may use, and how long
    /// the disposable parts of it are kept. A missing table keeps the
    /// documented defaults, so an existing config.toml needs no edit.
    #[serde(default)]
    pub storage: StorageConfig,
    /// v3.0 R13-A: the outbound network policy. A missing table means
    /// `mode = "log"`, so an older config.toml keeps working while every
    /// request starts being recorded.
    #[serde(default)]
    pub net: NetConfig,
    /// v3.0 R13-B: problems resolving `api_key_ref` on the last load. Not part
    /// of the file (`skip`): it exists so the settings pane and the startup log
    /// can say "the keychain entry is gone" instead of showing an empty key and
    /// letting the user conclude they were never configured.
    #[serde(skip)]
    pub key_errors: Vec<String>,
    /// v3.0 R20: the same facts, STRUCTURED. `key_errors` is one sentence
    /// per broken slot, which is what the old pane printed (six copies of
    /// the same advice). The settings pane renders this instead: one row per
    /// slot, a state a front end can branch on, and a reason code it writes
    /// ONCE for the whole list.
    #[serde(skip)]
    pub key_slots: Vec<KeySlotStatus>,
    /// v3.0 R20: the keyring choices the user made. Kept in the file so
    /// a later save cannot undo them.
    #[serde(default)]
    pub keyring: KeyringPrefs,
    /// v3.1.2: compaction policy (reference compaction-basic shape). Absent keeps
    /// the legacy percentage ladder with the default tool-result pruner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<serde_json::Value>,
    /// v3.2: custom OpenAI-compatible gateways (auth header, path, extra
    /// headers, API-key env). A profile with `wire_api = "gateway"` matches an
    /// entry by `vendor`, `name` or `base_url`.
    #[serde(default)]
    pub gateways: Vec<GatewayConfig>,
    /// v4.1.0: automatic skill routing ([skills] table). Every field defaults,
    /// so an older config.toml parses unchanged; default mode is "hint"
    /// (recommend the matching skill via use_skill) with routing enabled.
    #[serde(default)]
    pub skills: crate::skill_route::SkillRouteConfig,
}

/// v3.2: one custom gateway declaration (reference llm-pi-ai hand-declared route).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GatewayConfig {
    /// Route name; a `[[profiles]]` entry matches it via `vendor` or `name`.
    pub name: String,
    /// Endpoint root, e.g. `https://gateway.example.com/v1`.
    #[serde(default)]
    pub base_url: String,
    /// Chat path appended to `base_url` (default `/chat/completions`).
    #[serde(default = "default_gateway_path")]
    pub path: String,
    /// Auth header name (default `Authorization`).
    #[serde(default = "default_gateway_auth_header")]
    pub auth_header: String,
    /// Auth header value prefix (default `Bearer `). Empty sends the raw key.
    #[serde(default = "default_gateway_auth_prefix")]
    pub auth_prefix: String,
    /// Credential reference / env variable for this gateway key.
    #[serde(default)]
    pub api_key_env: String,
    /// Extra request headers; values may use `${VAR}` expansion.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Models listing path (default `/models`).
    #[serde(default = "default_gateway_models_path")]
    pub models_path: String,
}

/// v3.0 R13-A: the three egress tiers (see `net::NetPolicy`).
///
/// Written as a table with defaults on every field so a config that predates it
/// (`[net]` absent entirely) parses to the documented behaviour rather than
/// failing, which would send the app to `Config::default()` and lose the user's
/// providers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetConfig {
    /// "off" | "log" | "strict". An unknown value parses as "log" (never "off").
    #[serde(default = "default_net_mode")]
    pub mode: String,
    /// Hosts (or suffixes) allowed when `mode = "strict"`. Provider base_url
    /// hosts are added automatically; this is for everything else.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Loopback stays reachable in strict mode (local model servers, local page
    /// verification). Set false to require it on the allow list too.
    #[serde(default = "default_true")]
    pub allow_local: bool,
}

/// v3.0 R9-H3-2: the data directory budget.
///
/// Before this, nothing bounded the data directory: every turn wrote a journal
/// snapshot, every attached picture stayed, and the only limit anywhere was the
/// log file rotating at 8 MB. On a laptop that is a slow disk-full, and the
/// failure mode when it lands is a database that cannot write.
///
/// The ceiling is a TOTAL (see `close_gui::quota`), not a per-directory one:
/// the question a user asks is "how much of my disk does Close use", and the
/// answer must be one number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageConfig {
    /// Total size allowed across journal, attachments, logs, the sub-agent
    /// history, the canvas documents and database backups. 0 = no ceiling.
    #[serde(default = "default_storage_limit_mb")]
    pub total_limit_mb: u64,
    /// How many days of undo journal to keep, even under the ceiling.
    #[serde(default = "default_journal_keep_days")]
    pub journal_keep_days: u64,
    /// How many days of attachments (pasted and generated pictures) to keep.
    #[serde(default = "default_attachments_keep_days")]
    pub attachments_keep_days: u64,
    /// How many database backups (`close.db.corrupt-*`) to keep.
    #[serde(default = "default_backups_keep")]
    pub backups_keep: usize,
}

/// P18 task 2: reasoning (chain-of-thought) mode for a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ReasoningMode {
    Off,
    On,
    #[default]
    Auto,
}

/// Reasoning depth gradient (min→max).
/// presets; the wire mapping follows the dialect's declared tier ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum ReasoningEffort {
    Low,
    #[default]
    Medium,
    High,
    Max,
}

/// P13 task 7: a named, switchable model profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    pub name: String,
    /// Model vendor/family for grouping (e.g. "glm", "deepseek", "ollama", "openai", "anthropic", "custom")
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    /// v3.0 R13-B: `keyring:<id>` instead of a plaintext `api_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub vision: bool,
    /// v4.0.2: model declares local video input support.
    #[serde(default)]
    pub video: bool,
    /// v4.0.2: model declares local audio input support.
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub reasoning: ReasoningMode,
    /// Reasoning depth when reasoning is On (P28: effort gradient low→max).
    #[serde(default)]
    pub effort: ReasoningEffort,
    /// P14 task 2: context window in tokens (deepseek-v4-pro = 1_000_000).
    ///
    /// v1.0.71 doc fix: this used to claim "unknown default 128_000". The real
    /// auto-detected default for an unrecognised model is 32_768 (see
    /// `known_context_window`); 128_000 is only the fallback used when a
    /// profile omits the field entirely.
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    /// v1.0.71: explicit thinking DIALECT override.
    ///
    /// Empty / "auto" means detect from the base URL and model id, which is
    /// correct for every first-party host. Set it when the endpoint is a relay
    /// that hides the vendor (a one-api proxy answers on a generic host, so the
    /// URL says nothing about the upstream). Accepted values are listed by
    /// `thinking::wire_names()`.
    #[serde(default)]
    pub thinking_wire: String,
    /// v1.0.113: HTTP API shape. Empty/"openai" = the historical
    /// `/chat/completions` wire (every OpenAI-compatible vendor, Ollama, relays).
    /// "anthropic" = native `/v1/messages`; "gemini" = native
    /// `/v1beta/models/{model}:streamGenerateContent`.
    #[serde(default)]
    pub wire_api: String,
    /// v3.1.2: credential reference (POSIX env name) resolved through the
    /// unified credentials seam; a stored value outranks the environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// v3.1.2: extra gateway headers (non-secret values only).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
}

/// Single active model selection (high priority over providers)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider: String, // e.g. "deepseek", "ollama"
    #[serde(default)]
    pub api_key: String,
    /// v3.0 R13-B: `keyring:<id>`. When set, the key is fetched from the OS
    /// keychain at load and `api_key` above stays empty in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
    #[serde(default)]
    pub base_url: String,
    pub model_name: String,
    #[serde(default = "default_temp")]
    pub temperature: f64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// If true, screenshot results are attached to the model request as a
    /// multimodal image (requires a vision-capable model).
    #[serde(default)]
    pub vision_enabled: bool,
    /// v4.0.2: if true, the model accepts local video input (read_media).
    #[serde(default)]
    pub video_enabled: bool,
    /// v4.0.2: if true, the model accepts local audio input (read_media).
    #[serde(default)]
    pub audio_enabled: bool,
    /// Autonomy level for tool-confirmation policy.
    #[serde(default)]
    pub autonomy_level: AutonomyLevel,
    /// Developer/trust mode: downgrades Blocked operations to High so they can
    /// run (with confirmation in balanced, auto+journal in full). Default off.
    #[serde(default)]
    pub trust_mode: bool,
    /// W6 (opt-in): "paranoid mode". When true, the agent drops the broad
    /// arbitrary-execution tools (`run_shell`, `python_exec`) from the toolset
    /// and is instructed to `ask_user` before any high-risk operation. Default
    /// false ⇒ behaviour is byte-identical to before.
    #[serde(default)]
    pub paranoid_mode: bool,
    /// Safety allowlist rule ids the user has permanently allowed (P8 task 2).
    /// These auto-run + journal. The close-data rule can never appear here.
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// UI theme: "light" | "cli" (P8 task 5; P-32 dropped dark/glass).
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Sub-agent concurrency cap overrides (P8 task 1).
    #[serde(default)]
    pub cap_cloud: Option<u32>,
    #[serde(default)]
    pub cap_local: Option<u32>,
    /// P12 task 5: explicit Python interpreter path override. When set, python
    /// tools use this before the bundled embeddable / system Python.
    #[serde(default)]
    pub python_path: Option<String>,
    /// P13 task 2: confirmation countdown seconds (default 30).
    #[serde(default = "default_confirm_timeout")]
    pub confirm_timeout_secs: u32,
    /// P13 task 5: max tool-call steps per run (default 30).
    #[serde(default)]
    pub max_steps: Option<u32>,
    /// v1.0.57: default max ReAct steps for a sub-agent (`spawn_agent`) when the
    /// caller does not pass `max_steps`. Resolution:
    /// `None` → 40; `Some(0)` → follow the parent agent's `max_steps`;
    /// `Some(n)` → n. See `docs/adr/0005-subagent-max-steps.md`.
    #[serde(default)]
    pub subagent_max_steps: Option<u32>,
    /// P13 task 7: last active model profile name.
    #[serde(default)]
    pub active_profile: Option<String>,
    /// P31: automatic retry count for transient model request failures
    /// (timeout / 5xx / 429). Default 3 (best-effort, 0 disables).
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// v3.2 (agent loop parity): provider retry mode — `normal` (finite
    /// budget, eligible failure codes only) or `always` (unbounded until
    /// success/cancellation; delegates to downstream recovery first).
    #[serde(default = "default_retry_mode")]
    pub retry_mode: String,
    /// v3.2: initial exponential backoff delay in milliseconds (default 500).
    #[serde(default = "default_retry_initial_delay_ms")]
    pub retry_initial_delay_ms: u64,
    /// v3.2: maximum backoff delay in milliseconds (default 10000).
    #[serde(default = "default_retry_max_delay_ms")]
    pub retry_max_delay_ms: u64,
    /// v3.2: symmetric jitter ratio in [0, 1] (default 0.1 = ±10%).
    #[serde(default = "default_retry_jitter_ratio")]
    pub retry_jitter_ratio: f64,
    /// P14 task 2: context window in tokens (None = default 128k).
    #[serde(default)]
    pub context_window: Option<u64>,
    /// v1.0.113: HTTP API shape for the legacy `[model]` section
    /// (empty = "openai", the historical default).
    #[serde(default)]
    pub wire_api: String,
}

/// Autonomy level controlling when the agent asks for confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum AutonomyLevel {
    /// Ask for confirmation on medium-risk and higher operations.
    Cautious,
    /// Low auto; medium auto+journal; high asks confirmation.
    #[default]
    Balanced,
    /// Everything auto except blocked (which asks once); post-hoc audit.
    Full,
}

/// Effective multimodal input capabilities for the active model.
///
/// v4.0.2: the GUI, CLI, TUI and provider runtime all use this ONE resolver:
/// the active profile's declared flags OR the legacy [model] *_enabled toggles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaCapabilities {
    pub vision: bool,
    pub video: bool,
    pub audio: bool,
}

/// Tool-related settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolConfig {
    #[serde(default = "default_timeout")]
    pub timeout_secs: u32,
    #[serde(default = "default_search_engine")]
    pub search_engine: String,
    /// P13 task 9: custom search endpoint (falls back to default candidates).
    #[serde(default)]
    pub search_endpoint: Option<String>,
    /// P14 task 1: editable list of search endpoints (rotated in order).
    #[serde(default)]
    pub search_endpoints: Vec<String>,
    /// P14 task 1: optional stable API channel ("brave" | "tavily" | "searxng");
    /// empty = rotation-only.
    #[serde(default)]
    pub search_provider: String,
    /// P14 task 1: API key for the search provider channel.
    #[serde(default)]
    pub search_key: String,
    /// P14 task 1: API base URL (for searxng/custom provider).
    #[serde(default)]
    pub search_url: String,
    /// P18 task 1: notification sounds (ask/done/error). Default on.
    #[serde(default = "default_true")]
    pub sounds_enabled: bool,
    /// v3.0.5 (B-14): the task-list floating button (the TODO FAB).
    ///
    /// Default ON, and it is RESIDENT: a finished turn does not take it
    /// away, only this switch does. A user who wants it gone switches it off
    /// once here and it never comes back.
    #[serde(default = "default_true")]
    pub todo_fab_enabled: bool,
    #[serde(default)]
    pub allowed_dirs: Vec<PathBuf>,
    /// v1.0.117 (M4): capability tier for every child process the tools start.
    ///
    /// "read-only" (no writes, no network) | "workspace" (writes only under the
    /// working dir + temp, no network) | "danger" (no sandbox, explicit opt-out).
    /// An unknown value parses as "workspace": a typo must never disable the
    /// sandbox silently.
    #[serde(default = "default_sandbox_mode")]
    pub sandbox: String,
    /// v1.0.125 (P0-3): what to do with a HIGH-RISK call.
    ///
    /// * `block` — refuse it with a reason (deterministic table only);
    /// * `smart` — ask through the conversation with a two-phase token;
    /// * `off`   — run everything (1.0.124 behaviour).
    ///
    /// Empty / `auto` follows the sandbox tier (read-only → block, workspace →
    /// smart, danger → off). An unknown value resolves to `smart`: a typo must
    /// never disable the gate. This is a DIFFERENT setting from `sandbox` on
    /// purpose — one decides "can this process", the other "should we ask".
    #[serde(default)]
    pub intercept: String,
    /// v1.0.125 (P1-1): may `smart` consult a judge model for calls the cheap
    /// rules cannot decide? When false those calls are treated as high-risk
    /// (fail-safe), so turning the judge off can only make the gate stricter.
    #[serde(default = "default_true")]
    pub judge_enabled: bool,
    /// v1.0.126: how long a tool call may wait for the user's approval before
    /// it returns "approval timed out". 0 = the documented default (600 s).
    /// A wait without a ceiling is the frozen-card bug the release removes.
    #[serde(default = "default_approval_timeout")]
    pub approval_timeout_secs: u32,
    /// v3.0.6: how long the approval gate waits for the JUDGE model, in
    /// milliseconds. `0` = the documented default (2000).
    ///
    /// Different from `approval_timeout_secs` on purpose: that one is how long
    /// the USER has to answer a card, this one is how long the model has to
    /// classify a call. On a local model raising it buys accuracy (fewer table
    /// fallbacks); lowering it buys silence (more table decisions). Neither
    /// changes what is refused: a missed deadline falls back to the
    /// deterministic table, and a high-risk category is never in it.
    #[serde(default = "default_judge_timeout_ms")]
    pub judge_timeout_ms: u64,
    /// v3.0.6: the context-pressure ladder, in percent of the window.
    ///
    /// 70/85/95 is the shipped default and stays the default here. A run may
    /// move them, which is the only way to trade "compact early" against
    /// "keep the original wording longer" without recompiling: a 32k local model
    /// wants the earlier end, a 200k cloud model the later one.
    ///
    /// Validated as a SET (`context_budget::Thresholds::valid`): 1..=100 and
    /// strictly increasing, else the defaults are used — a typo must never mean
    /// "never compact".
    #[serde(default = "default_context_warn_pct")]
    pub context_warn_pct: usize,
    #[serde(default = "default_context_compact_pct")]
    pub context_compact_pct: usize,
    #[serde(default = "default_context_reset_pct")]
    pub context_reset_pct: usize,
    /// v3.0 R9-H3-4: how many tools may RUN at once. `0` disables the ceiling;
    /// the default is 8, which is above any legitimate parallel read a model
    /// asks for in one round and far below the twenty-plus a runaway turn
    /// used to start. Exposed in `config.toml` because the right number
    /// depends on the machine.
    #[serde(default = "default_tool_concurrency")]
    pub tool_concurrency: usize,
    /// v3.2 (agent loop parity): how many concurrency-safe tool calls may run
    /// at once in one step's rolling pool (default 10; 1 = fully serial).
    /// Exclusive calls form barriers regardless of this value.
    #[serde(default = "default_max_parallel_tool_calls")]
    pub max_parallel_tool_calls: usize,
    /// v3.0 R9-H3-4: how many calls may WAIT for a permit before the gate
    /// refuses new ones instead of queueing them.
    #[serde(default = "default_tool_queue_limit")]
    pub tool_queue_limit: usize,
    /// v3.0 R9-H3-4: how long one call may wait for a permit, in seconds.
    #[serde(default = "default_tool_queue_wait")]
    pub tool_queue_wait_secs: u64,
    /// v3.0 R9-H3-3: the WALL-CLOCK ceiling on one turn, in seconds. `0`
    /// disables it. `max_steps` counts rounds; this counts time, and a tool
    /// that never returns is bounded by time, not by rounds.
    /// v5.3.1: no upper bound - any whole number of seconds is accepted.
    #[serde(default = "default_max_turn_secs")]
    pub max_turn_secs: u64,
    /// v5.3.1 Cruise Mode: maximum automatic continuation rounds in one chain.
    /// 0 = unlimited. Default 200: a runaway protection, not a target.
    #[serde(default = "default_cruise_max_rounds")]
    pub cruise_max_rounds: u32,
    /// v5.3.1 Cruise Mode: consecutive relay rounds without observable
    /// activity before the chain pauses. 0 = unlimited. Default 3.
    #[serde(default = "default_cruise_max_stalls")]
    pub cruise_max_stalls: u32,
    /// v5.3.1 Cruise Mode: prompt + completion token budget for one chain.
    /// 0 = unlimited. Default 5,000,000.
    #[serde(default = "default_cruise_token_budget")]
    pub cruise_token_budget: u64,
    /// v3.0 R10-B: how long ONE tool call may run when the call names no
    /// timeout, in seconds. The turn wall clock is only read between steps, so
    /// a single long command needs a ceiling of its own. `0` = each tool's own
    /// documented default.
    #[serde(default = "default_tool_timeout_secs")]
    pub default_tool_timeout_secs: u64,
    /// v3.0 R10-B: the longest timeout a call may ASK for, in seconds.
    /// `0` = no ceiling.
    #[serde(default = "default_max_tool_timeout_secs")]
    pub max_tool_timeout_secs: u64,
    /// v3.0.6 — the SEARCH surface's ceilings (grep_files / repo_map).
    ///
    /// These were constants inside the scanners: 2000 hits, 10 s, 10 000 files.
    /// A constant is wrong in both directions — a 20-file project wants more
    /// matches than a monorepo, and a monorepo wants a bigger file map — so
    /// they are settings now. `0` means "the documented default" for each.
    ///
    /// `grep_max_results` is what one grep_files call SHOWS when the call names
    /// no `max_results`; `grep_max_matches` is how far the scan COUNTS before
    /// it reports "at least N more".
    #[serde(default = "default_grep_max_results")]
    pub grep_max_results: usize,
    #[serde(default = "default_grep_max_matches")]
    pub grep_max_matches: usize,
    #[serde(default = "default_grep_timeout_secs")]
    pub grep_timeout_secs: u64,
    /// The file ceiling for the repo map. Past it the map stops mapping and
    /// says how many files it left out.
    #[serde(default = "default_repo_map_max_files")]
    pub repo_map_max_files: usize,
    /// v3.2 guarded tool pipeline: tool-name patterns explicitly allowed
    /// without an approval card (trailing * = prefix match).
    #[serde(default)]
    pub allow_tools: Vec<String>,
    /// v3.2 guarded tool pipeline: tool-name patterns refused outright.
    #[serde(default)]
    pub deny_tools: Vec<String>,
    /// v3.2 guarded tool pipeline: tool-name patterns forced through the
    /// approval card even when the heuristics would allow them.
    #[serde(default)]
    pub ask_tools: Vec<String>,
    /// v3.2: deployment default approval policy ("ask" | "never"). An unknown
    /// value parses as "ask" — a typo must never disable approval prompts.
    #[serde(default = "default_approval_policy_str")]
    pub approval_policy: String,
    /// v3.2: configured permission preset table (empty = shipped defaults:
    /// read-only, workspace-write, danger-full-access). The names "custom"
    /// and "auto" are reserved and rejected at load.
    #[serde(default)]
    pub permission_presets: Vec<crate::permissions::PresetEntry>,
    /// v3.2: default preset for new sessions (absent = derived from the
    /// sandbox/approval defaults and the project trust level).
    #[serde(default)]
    pub default_preset: Option<String>,
    /// v3.2: extra absolute directories workspace-write may write under
    /// (reference additionalWritableRoots). Each is validated per call; missing,
    /// non-directory or symlinked entries are rejected.
    #[serde(default)]
    pub sandbox_writable_roots: Vec<PathBuf>,
    /// v4.3.0: whether GUI-only visualization / drawing / panel tools are shown
    /// to the model. `"auto"` (default) follows the run surface (visible in the
    /// GUI, hidden in the CLI/TUI/headless runs); `"show"` keeps them visible
    /// everywhere; `"hide"` hides them everywhere. An unknown value resolves to
    /// `auto`.
    #[serde(default = "default_cli_gui_tools")]
    pub cli_gui_tools: String,
    /// v5.3.1: how the MCP tool pool is disclosed to the model.
    ///
    /// * "auto" (default) - inline the whole pool while it fits the
    ///   threshold, withhold it once it does not;
    /// * "inline" - always inline every MCP tool;
    /// * "defer" - always withhold every MCP tool that is not pinned.
    ///
    /// An unknown value resolves to "auto": a typo must never change how many
    /// tools the model can see.
    #[serde(default)]
    pub mcp_disclosure: String,
    /// v5.3.1: absolute ceiling for the inlined MCP pool, in tokens.
    /// 0 or absent = the shipped default (10 000).
    #[serde(default)]
    pub mcp_disclosure_budget_tokens: Option<u64>,
    /// v5.3.1: share of the context window the inlined MCP pool may occupy
    /// (0.15 = 15%). 0 or absent = the shipped default.
    #[serde(default)]
    pub mcp_disclosure_threshold_pct: Option<f64>,
    /// v5.3.1: MCP tools that are always inlined, whatever the pool size.
    ///
    /// A name matches the registered name ("mcp__server__tool") or the tool
    /// component alone ("tool").
    #[serde(default)]
    pub mcp_disclosure_inline: Vec<String>,
    /// v5.3.1: archive oversized tool outputs to a LOCAL file instead of
    /// keeping the whole text in the conversation.
    ///
    /// When on, a tool result at or above `tool_output_archive_min_bytes` is
    /// written under the data directory and the conversation keeps only a
    /// summary plus the path, so the agent can read the text back on demand.
    /// Turning this off restores the plain in-context behaviour.
    #[serde(default = "default_true")]
    pub tool_output_archive: bool,
    /// v5.3.1: the smallest tool output (in bytes) that is archived.
    /// 0 or absent = the shipped default (16 KiB).
    #[serde(default = "default_tool_output_archive_min_bytes")]
    pub tool_output_archive_min_bytes: u64,
    /// v5.3.1: tools whose output must never be written to disk.
    ///
    /// The output of such a tool stays inline in the conversation. Empty by
    /// default: everything is persisted.
    #[serde(default)]
    pub tool_output_sensitive_tools: Vec<String>,
}

/// Data row for a structural window rule: a model id containing `family` and
/// the version token `version` (on a token boundary, followed by one of
/// `variants`) gets `window`. Vendors are data rows here, never code branches.
struct VariantWindowRule {
    family: &'static str,
    version: &'static str,
    variants: &'static [&'static str],
    window: u64,
}

/// Table-driven structural window rules (generic mechanism; add a row per
/// family instead of writing a function per vendor).
const VARIANT_WINDOW_RULES: &[VariantWindowRule] = &[
    // A bare v4 stays 128K; only the flash/pro variants advertise 1M.
    VariantWindowRule {
        family: "deepseek",
        version: "v4",
        variants: &["flash", "pro"],
        window: 1_000_000,
    },
];

/// Plain family-substring → window rows. All vendors are equal rows here (the
/// structural `VARIANT_WINDOW_RULES` above takes precedence).
const FAMILY_CONTEXT_WINDOWS: &[(&str, u64)] = &[
    ("deepseek-chat", 128_000),
    ("deepseek-reasoner", 128_000),
    ("deepseek", 128_000),
    ("kimi", 262_144),
    ("moonshot", 262_144),
    ("glm", 200_000),
    ("chatglm", 200_000),
    ("qwen4", 262_144),
    ("qwen-4", 262_144),
];

// v5.3.1: the old 24-hour ceiling on `max_turn_secs` is gone. Every writer
// (CLI, HTTP settings endpoint, settings pane) now accepts any whole number of
// seconds and stores it as written; `0` still means no limit.

/// Kernel settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelConfig {
    pub max_tasks: usize,
    pub mem_limit_mb: usize,
}

/// Runtime settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub log_level: String,
    pub cache_dir: PathBuf,
    pub workers: usize,
}

/// Plugin settings
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PluginConfig {
    pub builtin_paths: Vec<PathBuf>,
    pub user_paths: Vec<PathBuf>,
    pub auto_load: bool,
}

/// Provider configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<String>,
    /// v3.0 R13-B: `keyring:<id>` instead of a plaintext `api_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_ref: Option<String>,
    pub model: String,
    pub model_auto_select: bool,
    /// P31: automatic retry count for transient model failures (default 3).
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// v1.0.113: native wire for this legacy `[[providers]]` entry.
    #[serde(default)]
    pub wire_api: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    #[serde(rename = "openai_compatible")]
    OpenaiCompatible,
    #[serde(rename = "local")]
    Local,
}

/// v1.0.58 (C): where the effective context window came from. Shown in the
/// settings UI so the user can see whether their value or auto-detect is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextWindowSource {
    /// Explicit value on the active model profile.
    Profile,
    /// Explicit `[model].context_window` (any value, including < 32k).
    User,
    /// v1.3.0: reported by the endpoint itself (model discovery).
    Endpoint,
    /// v3.0.6: measured by the capability probe on this exact (host, model).
    ///
    /// Distinct from Endpoint on purpose: discovery reads a catalog and may
    /// have been cached long ago, while this number came from the probe that
    /// also measured tools/streaming for the same endpoint.
    Probed,
    /// Auto-detected from a known model name (the user did not set one).
    Auto,
    /// Nothing matched — the 8000 fallback.
    Default,
}

/// Config source abstraction for future remote/env layering
pub trait ConfigSource: Send + Sync {
    fn load(&self) -> anyhow::Result<Config>;
}

/// Environment-variable override source (CLOSE_CODE_*)
pub struct EnvSource;

mod defaults;
mod keys;
mod loading;
mod schema;
mod windows;

use defaults::default_approval_policy_str;
use defaults::default_cli_gui_tools;
use defaults::default_approval_timeout;
use defaults::default_attachments_keep_days;
use defaults::default_backups_keep;
use defaults::default_cache_dir;
use defaults::default_confirm_timeout;
use defaults::default_context_compact_pct;
use defaults::default_context_reset_pct;
use defaults::default_context_warn_pct;
use defaults::default_context_window;
use defaults::default_cruise_max_rounds;
use defaults::default_cruise_max_stalls;
use defaults::default_cruise_token_budget;
use defaults::default_gateway_auth_header;
use defaults::default_gateway_auth_prefix;
use defaults::default_gateway_models_path;
use defaults::default_gateway_path;
use defaults::default_grep_max_matches;
use defaults::default_grep_max_results;
use defaults::default_grep_timeout_secs;
use defaults::default_journal_keep_days;
use defaults::default_judge_timeout_ms;
use defaults::default_max_parallel_tool_calls;
use defaults::default_max_retries;
use defaults::default_max_tokens;
use defaults::default_max_tool_timeout_secs;
use defaults::default_max_turn_secs;
use defaults::default_net_mode;
use defaults::default_repo_map_max_files;
use defaults::default_retry_initial_delay_ms;
use defaults::default_retry_jitter_ratio;
use defaults::default_retry_max_delay_ms;
use defaults::default_retry_mode;
use defaults::default_sandbox_mode;
use defaults::default_search_engine;
use defaults::default_storage_limit_mb;
use defaults::default_temp;
use defaults::default_theme;
use defaults::default_timeout;
use defaults::default_tool_concurrency;
use defaults::default_tool_queue_limit;
use defaults::default_tool_queue_wait;
use defaults::default_tool_output_archive_min_bytes;
use defaults::default_tool_timeout_secs;
use defaults::default_true;
use defaults::home_dir;
use defaults::num_cpus;
use keys::cache_key;
use keys::cached_key;
use keys::collect_user_refs;
pub use keys::defer_key_resolution;
pub use keys::env_default_api_key;
use keys::expand_env;
use keys::expand_home;
pub use keys::key_state;
pub use keys::key_state_note;
pub use keys::merge;
use keys::merge_unknown_keys;
pub use keys::prewarm_cause;
pub use keys::prewarm_key_refs;
pub use keys::prewarm_key_refs_with_timeout;
use keys::prewarm_path_with_deadline;
use keys::prewarm_path_with_timeout;
use keys::set_key_state;
use keys::set_prewarm_failures;
use windows::duplicate_table_header;
pub use windows::known_context_window;
pub use windows::known_context_window_opt;
pub use windows::same_endpoint;
use windows::table_context_window;
use windows::variant_window_matches;

#[cfg(test)]
mod duplicate_model_tests;
#[cfg(test)]
mod keychain_state_tests;
#[cfg(test)]
mod legacy_config_compat_tests;
#[cfg(test)]
mod p0_v311_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v130_window_tests;
#[cfg(test)]
mod v521_profile_window_tests;
#[cfg(test)]
mod v312_p2_expand_env_tests;
