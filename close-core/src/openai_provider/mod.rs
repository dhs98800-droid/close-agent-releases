//! OpenAI-compatible HTTP model provider
//!
//! Works with any OpenAI-compatible `/chat/completions` endpoint: DeepSeek,
//! Qwen/DashScope, Ollama (`/v1/chat/completions`), LM Studio, etc.
//!
//! Sends the REAL tool specs (description + JSON Schema) so the model knows
//! exactly what arguments each tool needs.

use serde::{Deserialize, Serialize};

use serde_json::Value;

use std::collections::HashMap;

use std::sync::{Mutex, OnceLock};

use std::time::{Duration, Instant};

use crate::provider::{ChatRequest, ChatResponse, ModelProvider, ModelToolCall, Role, StopReason};

use crate::tool::ToolSpec;

/// v1.0.68: how often the SSE reader wakes up to re-check the Stop flag.
///
/// The read used to be a single 60s blocking wait, so while a reasoning model
/// was "thinking" (no bytes on the wire) the Stop button had no effect for up
/// to a full minute. Polling at 200ms makes Stop take effect almost at once
/// while keeping the same overall 600s bound.
pub const CANCEL_POLL_MS: u64 = 200;

/// How long a "this endpoint rejects tool specs" verdict is trusted before the
/// provider probes it again.
///
/// v1.0.69: the verdict used to be cached for the whole process lifetime, so a
/// local model that was replaced under the same tag (`ollama pull qwen2.5:7b`
/// → a build with tool support) stayed crippled — the agent kept talking in
/// plain-chat mode with no way back except restarting the app. Expiring the
/// verdict lets the provider re-probe and recover on its own.
const TOOLS_UNSUPPORTED_TTL: Duration = Duration::from_secs(600);

/// A model family and the first version of it that reasons natively.
///
/// v1.0.85 — this replaces the old hard-coded version list
/// (`"glm-4.5" || "glm-4.7" || "glm-5" || "kimi-k2" || "kimi-k3" || "qwen3"`).
/// That list had to be edited for every release a vendor shipped: when Kimi
/// went K2 -> K3, or GLM 4.5 -> 4.6 -> 5, the new id silently fell off the
/// registry and the intensity picker disappeared. Storing the FAMILY plus a
/// minimum version means a model nobody has heard of yet (`glm-6`,
/// `kimi-k4`, `qwen4`) is classified correctly with no code change.
struct FamilyRule {
    needle: &'static str,
    min: (u32, u32),
}

const VERSIONED_FAMILIES: &[FamilyRule] = &[
    FamilyRule {
        needle: "glm",
        min: (4, 5),
    },
    FamilyRule {
        needle: "claude",
        min: (3, 5),
    },
    FamilyRule {
        needle: "gemini",
        min: (2, 5),
    },
    FamilyRule {
        needle: "kimi",
        min: (2, 0),
    },
    FamilyRule {
        needle: "qwen",
        min: (3, 0),
    },
    FamilyRule {
        needle: "qwq",
        min: (1, 0),
    },
    FamilyRule {
        needle: "step",
        min: (3, 0),
    },
    FamilyRule {
        needle: "ernie",
        min: (4, 5),
    },
    FamilyRule {
        needle: "grok",
        min: (3, 0),
    },
    FamilyRule {
        needle: "seed",
        min: (2, 0),
    },
    FamilyRule {
        needle: "nemotron",
        min: (3, 0),
    },
    FamilyRule {
        needle: "olmo",
        min: (3, 0),
    },
    FamilyRule {
        needle: "granite",
        min: (4, 0),
    },
    FamilyRule {
        needle: "minimax",
        min: (1, 0),
    },
    FamilyRule {
        needle: "mimo",
        min: (1, 0),
    },
    FamilyRule {
        needle: "magistral",
        min: (1, 0),
    },
];

/// Families whose every current model reasons — no version gate needed.
const ALWAYS_REASONING: &[&str] = &[
    "deepseek",
    "gpt-oss",
    "devstral",
    "smallthinker",
    "reasoner",
    "thinking",
];

/// Families that are explicitly NOT reasoning models. Listing these is what
/// keeps the optimistic unknown-model rule below from lighting up the picker
/// on a plain chat model (`gpt-4o`, `llama-3`, `claude-2`).
const NEVER_REASONING: &[&str] = &[
    "gpt-4o",
    "gpt-4-turbo",
    "gpt-4-",
    "gpt-3.5",
    "gpt-35",
    "claude-2",
    "claude-instant",
    "llama-2",
    "llama-3-8b",
    "llama-3-70b",
    "llama3-8b",
    "mixtral",
    "codestral",
    "whisper",
    "embedding",
    "embed-",
    "rerank",
    "tts-",
    "dall-e",
    "-instruct",
    "guard",
];

/// Configuration for an OpenAI-compatible endpoint
#[derive(Debug, Clone)]
pub struct OpenAIConfig {
    /// Provider id used to look it up in the registry
    pub id: String,
    /// Base URL, e.g. "https://api.deepseek.com/v1"
    pub base_url: String,
    /// API key (Bearer). Leave empty for local endpoints like Ollama.
    pub api_key: Option<String>,
    /// Model name, e.g. "deepseek-chat" or "qwen-max"
    pub model: String,
    /// HTTP timeout
    pub timeout_secs: u64,
    /// P31: automatic retry count for transient failures (timeout/5xx/429).
    pub max_retries: u32,
    /// v3.1.2: extra gateway headers (non-secret, for local/custom gateways).
    pub extra_headers: Vec<(String, String)>,
}

/// An OpenAI-compatible provider backed by reqwest (blocking).
pub struct OpenAIProvider {
    config: OpenAIConfig,
    client: reqwest::blocking::Client,
    /// Extra top-level body fields merged into every request. Used for the
    /// Ollama-native runtime `options` (num_gpu / use_mmap / num_thread); left
    /// `None` for cloud providers so their wire format is unchanged.
    extra_options: Option<Value>,
    /// Whether the endpoint accepts the `tools` parameter. Set to false for
    /// local models whose chat template has no tool support — Ollama rejects
    /// those with HTTP 400 ("does not support tools").
    supports_tools: bool,
    /// v1.0.71: explicit thinking-dialect override from the model profile
    /// (`thinking_wire`). Empty means auto-detect from URL + model id.
    thinking_wire: String,
    /// v3.2: full endpoint URL override (custom gateway path). `None` keeps
    /// the historical `{base_url}/chat/completions`.
    endpoint_url: Option<String>,
    /// v3.2: auth header pair (name, prefix). Defaults to `Authorization` /
    /// `Bearer `; a custom gateway may choose another header and prefix.
    auth_header_name: String,
    auth_prefix: String,
    /// v3.2: extra request headers (gateway tenant/routing headers).
    extra_headers: Vec<(String, String)>,
}

/// v3.0 R14-B (D-08): what one HTTP status means for the retry budget.
///
/// This enum exists because the product had TWO answers to that question: the
/// non-streaming loop treated an auth refusal as final, while the streaming
/// path degraded every non-2xx to a fresh non-streaming request — so a 401 was
/// sent twice, one millisecond apart, with the same payload. QA measured both
/// behaviours and neither layer was wrong on its own, which is exactly why the
/// decision now lives in one function that both paths call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpRetry {
    /// 2xx — the request is answered.
    Accept,
    /// A refusal that will not change because we asked again: 401/403 (the key
    /// or the permission is wrong), and every other 4xx (the request itself is
    /// wrong). Never re-sent, on either path.
    Fatal,
    /// 429 and 5xx — worth another attempt after a backoff, and on the
    /// streaming path worth one non-streaming attempt.
    Retry,
}

/// v1.0.72 (audit G5 / P1-11): per-vendor error-code table.
///
/// Every Chinese vendor buries the real cause in a numeric `code` (Zhipu 1211 =
/// model not found, 1113 = quota exhausted; DashScope `InvalidParameter`; Moonshot
/// `invalid_api_key`…). Reporting "Request rejected (400)" forced users to
/// paste the raw JSON into a search engine. `(marker, advice)` pairs are
/// matched case-insensitively against the body.
///
/// v1.0.104 (audit M-1..M-5): the rows that belong to a VENDOR's own numeric
/// codes (MiniMax 1002/1004/1008) moved to the vendor table
/// (`vendors::VENDOR_STATUS_ADVICE`) — the number and its wording now travel
/// together, so a new vendor brings its own codes instead of adding another
/// magic string here.
const VENDOR_ERRORS: &[(&str, &str)] = &[
    // Zhipu / GLM
    ("\"code\":\"1211\"", "The model name does not exist for this Zhipu account. Pick a model the account actually has (e.g. glm-4.6), or check the spelling."),
    ("\"code\":1211", "The model name does not exist for this Zhipu account. Pick a model the account actually has (e.g. glm-4.6), or check the spelling."),
    ("\"code\":\"1113\"", "Zhipu reports the account balance is exhausted. Top up or switch provider."),
    ("\"code\":1113", "Zhipu reports the account balance is exhausted. Top up or switch provider."),
    ("\"code\":\"1302\"", "Zhipu rejected the request because concurrent requests exceed the plan limit. Wait and retry."),
    // DashScope / Qwen
    ("invalid_parameter", "DashScope rejected one request parameter. If you enabled thinking, try a lower thinking tier or turn it off."),
    ("invalidparameter", "DashScope rejected one request parameter. If you enabled thinking, try a lower thinking tier or turn it off."),
    ("model_not_found", "The model id is not available on this endpoint. Check the exact model string in the provider console."),
    // Moonshot / Kimi
    ("invalid_api_key", "The API key is not accepted by this provider. Re-copy it in Settings (watch for trailing whitespace)."),
    ("exceeded_current_quota", "The account quota for this model is used up."),
    // OpenAI
    ("insufficient_quota", "The OpenAI account has no quota left for this key. Add credit or switch provider."),
    ("model_not_found", "The model id is not available to this key."),
    ("context_length_exceeded", "The conversation exceeds the model's context window. Compact the session or raise the context window in Settings."),
    // Anthropic
    ("credit balance is too low", "The Anthropic account balance is too low. Top up or switch provider."),
    ("overloaded_error", "Anthropic is overloaded. Retry in a few seconds."),
    // Gemini
    ("resource_exhausted", "The Gemini quota for this project is exhausted. Wait or switch provider."),
    ("api_key_invalid", "The Gemini API key is invalid. Re-copy it in Settings."),
    // Generic relay wording
    ("\"insufficient_balance\"", "The provider account balance is exhausted. Top up or switch provider."),
    ("insufficient balance", "The provider account balance is exhausted. Top up or switch provider."),
];

// --- wire format ---

#[derive(Serialize)]
struct WireRequest {
    model: String,
    messages: Vec<WireMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool>,
    /// v4.0.4: sampling temperature from `[model].temperature`. The field
    /// existed on ChatRequest and was mapped into AgentConfig, but the OpenAI
    /// wire never serialized it (Anthropic/Gemini already did).
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    // Qwen/DashScope thinking control
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
    // P19 task 3: DeepSeek official thinking parameter.
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    // P28: DeepSeek V4 reasoning depth gradient (high|max).
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
    // MiniMax: split thinking from content in response.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_split: Option<bool>,
    // v1.0.71: OpenRouter's unified reasoning object (the only portable way to
    // ask an aggregator for a specific effort).
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning: Option<Value>,
    // v1.0.71: DashScope / Qwen3 per-request thinking budget (tokens).
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_budget: Option<u32>,
    // v1.0.71: Gemini OpenAI-compat nested thinking config.
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_config: Option<Value>,
    /// Output token cap.
    ///
    /// v1.0.71: this field did not exist, so `ChatRequest::max_tokens` was
    /// silently dropped and every request ran on the server's default cap.
    /// For a reasoning model that default is shared with the reasoning tokens,
    /// so a deep-thinking turn could spend the whole budget thinking and
    /// return a truncated (or empty) answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    /// v1.0.72 (audit G4): OpenAI's reasoning models reject `max_tokens`
    /// ("Unsupported parameter") and require `max_completion_tokens`. Sent
    /// instead of `max_tokens`, never alongside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
    // P26: request usage in stream mode so the final chunk carries the real
    // token counts (OpenAI/DeepSeek; Ollama ignores this).
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<WireStreamOptions>,
    // Local-model runtime options (Ollama-native: num_gpu / use_mmap /
    // num_thread). Cloud providers and OpenAI-compat servers ignore this.
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Value>,
}

#[derive(Serialize)]
struct WireStreamOptions {
    include_usage: bool,
}

#[derive(Serialize, Debug)]
struct WireMessage {
    role: &'static str,
    content: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    // OpenAI protocol: an assistant message may carry the tool_calls it made so
    // the following role=tool messages are accepted (DeepSeek requires this).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCallOut>,
    // DeepSeek thinking mode: assistant chain-of-thought that MUST be echoed on
    // later tool-bearing requests or the API returns HTTP 400.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
}

#[derive(Serialize, Debug, Clone)]
struct WireToolCallOut {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireToolCallFunctionOut,
}

#[derive(Serialize, Debug, Clone)]
struct WireToolCallFunctionOut {
    name: String,
    arguments: String,
}

#[derive(Serialize)]
struct WireTool {
    #[serde(rename = "type")]
    kind: &'static str,
    function: WireFunction,
}

#[derive(Serialize)]
struct WireFunction {
    name: String,
    description: String,
    parameters: Value,
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(default)]
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<WireUsage>,
    /// v1.1.6: some gateways answer HTTP 200 with `{"error": {...}}` and no
    /// choices (observed on one-api relays). Without this field the body
    /// parses as an empty response and dies as "Empty chat response".
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: WireChoiceMessage,
    /// v3.0 R11-A: OpenAI's `finish_reason` ("stop" / "length" / "tool_calls" …).
    /// The streaming path already read it (SseChoice); the one-shot path did
    /// not even deserialize it, so a truncated reply arrived looking finished.
    #[serde(default)]
    finish_reason: Option<String>,
}

/// P26: OpenAI-compatible `usage` block (real token accounting).
#[derive(Default, Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    /// OpenAI: prompt_tokens_details.cached_tokens.
    #[serde(default)]
    prompt_tokens_details: Option<WirePromptDetails>,
    /// DeepSeek / MiniMax-compatible relays: prompt_cache_hit_tokens.
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    /// Some gateways hoist the flat counters.
    #[serde(default)]
    cached_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_tokens: Option<u64>,
}

#[derive(Deserialize, Default)]
struct WirePromptDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[derive(Deserialize)]
struct WireChoiceMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireToolCall>,
}

#[derive(Deserialize)]
struct WireToolCall {
    #[serde(default)]
    id: String,
    function: WireToolCallFunction,
}

#[derive(Deserialize)]
struct WireToolCallFunction {
    name: String,
    arguments: String,
}

// --- SSE streaming response ---
// Lines look like:
//   data: {"choices":[{"delta":{"content":"..."}}]}
//   data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"..","function":{"name":"..","arguments":".."}}]}}]}
//   data: [DONE]

#[derive(Deserialize)]
struct SseResponse {
    #[serde(default)]
    choices: Vec<SseChoice>,
    // P26: the final stream chunk carries `usage` when stream_options
    // include_usage is honoured by the provider.
    #[serde(default)]
    usage: Option<WireUsage>,
    // v3.0.6 (P0-2): a provider can report a failure INSIDE the stream as
    // `data: {"error":{...}}` instead of an HTTP status. It parsed as "a chunk
    // with no choices" and was dropped, so the half answer already printed was
    // handed to the user as a finished one.
    #[serde(default)]
    error: Option<WireStreamError>,
}

/// The error object a stream can carry in a `data:` event.
///
/// Field names differ per vendor (OpenAI: `type`, Anthropic-style: `type`,
/// gateways: `code`), so all three are optional and only the message is
/// required by the report.
#[derive(Deserialize)]
struct WireStreamError {
    #[serde(default)]
    message: Option<String>,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    code: Option<Value>,
}

#[derive(Deserialize)]
struct SseChoice {
    #[serde(default)]
    delta: SseDelta,
    // Some providers put the full message on non-streaming `message` field.
    #[allow(dead_code)]
    #[serde(default)]
    message: Option<WireChoiceMessage>,
    // OpenAI `finish_reason` ("stop" / "length" / "tool_calls" / …). Arrives on
    // the terminal choice so the agent loop can detect a length-truncated turn.
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
    // DeepSeek reasoning chunks — preserved as reflection (never mixed into text).
    #[serde(default)]
    reasoning_content: Option<String>,
    // Tolerance: some endpoints stream reasoning under `reasoning` or `thinking`
    // instead of `reasoning_content`. Accept all three (as JSON values so a
    // non-string shape can never fail the whole chunk deserialization).
    #[serde(default)]
    reasoning: Option<Value>,
    #[serde(default)]
    thinking: Option<Value>,
    #[serde(default)]
    tool_calls: Vec<SseToolCallPiece>,
}

#[derive(Default, Deserialize)]
struct SseToolCallPiece {
    /// The call's number in the tool-call list.
    ///
    /// v1.0.104 (audit P-A): `Option` because several vendors OMIT the index
    /// entirely. `#[serde(default)]` on a plain `usize` cannot tell "index 0"
    /// from "no index at all", and every omitted index used to land on 0 —
    /// merging every call of a turn into one.
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: String,
    #[serde(default)]
    function: Option<SseToolCallFunction>,
}

#[derive(Default, Clone, Deserialize)]
struct SseToolCallFunction {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: String,
}

/// A stream that failed mid-flight, carrying whatever had already arrived.
///
/// v1.0.71: the old error type was a bare `String`, so the caller could not
/// tell "nothing was delivered, a re-request is free" from "half the answer is
/// already on screen, re-requesting duplicates it and re-bills the prompt".
/// Max-effort reasoning streams are long enough that the difference matters.
#[derive(Debug)]
struct SseFailure {
    /// Chunks parsed but not yet handed to the caller (non-live path).
    chunks: Vec<crate::provider::StreamChunk>,
    /// True when the consumer already rendered text (live path).
    delivered: bool,
    message: String,
}

/// P18 task 5: buffers incomplete UTF-8 sequences across byte chunks so a
/// multi-byte char split at a chunk boundary is never decoded as U+FFFD.
struct Utf8Accumulator {
    pending: Vec<u8>,
}

/// Why opening a streaming response failed (for the degrade-to-chat logic).
#[derive(Debug)]
pub(crate) enum StreamOpenError {
    Transport(String),
    Http(u16, String),
}

/// Read error classification for `ChannelReader::read_idle`.
pub(crate) enum ReadIdleError {
    /// The socket produced a real I/O error.
    Io(std::io::Error),
    /// No bytes arrived within the idle window (server slow / thinking).
    /// The caller should poll the cancel flag and either keep waiting or stop.
    Idle,
}

/// v1.0.9: reads a blocking `Response` on a dedicated thread and forwards byte
/// chunks over a channel, so the SSE loops can poll Stop while the socket is
/// idle (reqwest 0.12's blocking client has no per-read timeout). Without this
/// a server that accepts a request but sends no bytes held the read until the
/// full request timeout — making Stop effectively useless on a hung model call.
///
/// On early return (cancel) the reader thread stays parked in `read()` until
/// the client's overall timeout fires, then observes the dropped channel and
/// exits — bounded, never leaks indefinitely.
pub(crate) struct ChannelReader {
    rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>,
    /// Set once the reader thread has finished (EOF or error) so we stop
    /// waiting on the channel.
    done: bool,
}

#[derive(Default)]
struct SseAccumulator {
    chunks: Vec<crate::provider::StreamChunk>,
    text_buf: String,
    reflect_buf: String,
    tool_acc: std::collections::HashMap<usize, SseToolCallPiece>,
    /// Whether any `data:` line was seen (SSE vs. a plain JSON fallback body).
    saw_data: bool,
    /// P26: provider-reported token usage from the final stream chunk.
    usage: Option<crate::provider::TokenUsage>,
    /// Last non-empty `finish_reason` seen on the stream (OpenAI `length` means
    /// the reply was truncated). Surfaced as a `StreamChunk::finish` chunk.
    finish_reason: Option<String>,
    /// v1.0.104 (audit P-C): the SAME stop reason, normalised against the
    /// vendor's vocabulary. The raw string stays in the chunk; this is the
    /// value the agent loop needs.
    stop_reason: Option<StopReason>,
    /// State for extracting `<think>` tags from content (MiniMax/others).
    think_state: ThinkState,
    /// v3.0.6 (P1 + P0-2): a failure the provider reported INSIDE an SSE
    /// frame — either a raw frame (json.error / {type:error,message}) or a
    /// typed error event. Held here so finish() can turn it into an Err
    /// instead of returning an empty "successful" turn; its presence means the
    /// answer is NOT complete, whatever text came before it. Both branches of
    /// the merge added this field; ONE field carries both shapes.
    stream_error: Option<String>,
    /// v1.0.104 (audit P-E): a `data:` payload that is not valid JSON on its
    /// own may be the first half of a split payload. The halves are collected
    /// here until they parse.
    pending_data: String,
    /// v1.0.104 (audit P-A): the tool call the most recent piece belonged to.
    /// A provider that omits `index` continues the current call.
    current_tool_index: Option<usize>,
    /// v1.0.104 (audit P-A): the next free tool-call index.
    next_tool_index: usize,
    /// v1.0.132: per-call throttle for the EARLY `preparing` chunks. Arguments
    /// are announced as name + bytes, never as a half-parsed JSON preview.
    prep: std::collections::HashMap<usize, crate::provider::PreparingThrottle>,
    /// v3.0.6 (P1): did the stream actually announce its end with `[DONE]`?
    /// A clean EOF without it is a cut stream, not a finished answer.
    saw_done: bool,
    /// v3.0.6 (P0-2): the live path hands chunks to the caller as they arrive,
    /// so `chunks` is empty by the time it finishes. This records that the
    /// consumer already saw part of the answer.
    live_emitted: bool,
}

#[derive(Default)]
struct ThinkState {
    in_think: bool,
    /// Text held back because it may be the first half of a tag that arrives in
    /// the next delta. See extract_think_tags.
    pending: String,
}

mod capabilities;
mod errors;
mod provider;
mod request;
mod stream;

pub use capabilities::clear_thinking_rejected;
pub use capabilities::clear_tools_unsupported;
pub use capabilities::is_ollama;
use capabilities::mark_thinking_rejected;
use capabilities::mark_tools_unsupported;
pub use capabilities::native_thinking_capable;
use capabilities::overall_read_secs;
pub use capabilities::reasoning_capable;
use capabilities::split_host_port;
use capabilities::stream_read_timeout_secs;
use capabilities::thinking_marked_rejected;
use capabilities::thinking_rejected_cache;
pub use capabilities::tools_are_disabled;
use capabilities::tools_key;
use capabilities::tools_marked_unsupported;
use capabilities::tools_unsupported_cache;
use capabilities::version_after;
use errors::backoff_with_jitter;
pub(crate) use errors::capture_http_evidence;
pub use errors::classify_http_status;
use errors::collect_code_values;
use errors::extract_status_codes;
use errors::finish_chat_from_choice;
use errors::first_choice;
pub use errors::http_evidence;
use errors::is_code_key;
use errors::is_data_key;
use errors::is_tools_unsupported;
pub use errors::is_vendor_retryable;
use errors::map_http_err_body;
use errors::map_transport_err;
use errors::normalize_stop_reason_with;
pub use errors::normalized_finish_reason;
pub use errors::normalized_finish_reason_for;
use errors::reasoning_text;
use errors::scan_text_codes;
use errors::standalone_numbers;
use errors::value_as_u32;
use errors::vendor_code_advice;
use errors::vendor_hint;
use request::build_wire_messages;
use request::build_wire_request;
use request::parse_tool_call;
use request::robust_json_parse;
pub(crate) use request::wire_debug_append;
use stream::extract_think_tags;
use stream::looks_like_json;
use stream::parse_sse_stream;
use stream::parse_sse_stream_live;
use stream::partial_tag_suffix;
use stream::spawn_abortable_stream;
pub(crate) use stream::spawn_abortable_stream_with_headers;
use stream::strip_think_tags;

#[cfg(test)]
mod capability_tests;
#[cfg(test)]
mod p0_v311_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod v312_p2_error_frame_tests;
