//! Model provider abstraction
//!
//! Close-Code is provider-agnostic: no model is built in. Any OpenAI-compatible
//! endpoint, Ollama, LM Studio, etc. can be registered as a `ModelProvider`.

use std::sync::Arc;
use parking_lot::RwLock;

use crate::tool::ToolSpec;

/// Message role in a conversation
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// v1.0.117: one signed extended-thinking block.
///
/// Anthropic requires the ORIGINAL text plus its signature to be echoed on the
/// next request of a tool loop; a re-generated summary is rejected, because the
/// signature is the proof that the text was not altered. `redacted` carries the
/// opaque payload of a `redacted_thinking` block, which must be echoed as-is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThinkingBlock {
    pub thinking: String,
    pub signature: String,
    pub redacted: Option<String>,
}

/// One message in a conversation.
///
/// For `Role::Tool`, `content` holds the tool result, `tool_call_id` references
/// the tool call that produced it, and `name` is the tool name. For
/// `Role::Assistant`, `tool_calls` may carry the tool-call requests so the
/// following `Role::Tool` messages are valid (OpenAI protocol: a `tool` message
/// MUST follow an assistant message that echoed those tool_calls).
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    pub tool_call_id: Option<String>,
    pub name: Option<String>,
    /// Tool-call requests emitted by the assistant (OpenAI protocol echo).
    pub tool_calls: Vec<ModelToolCall>,
    /// DeepSeek thinking mode: the assistant's chain-of-thought for this turn.
    /// Per DeepSeek's docs, when a request carries `tools`, this MUST be echoed
    /// back on every later request or the API returns HTTP 400. `None` for
    /// non-assistant messages.
    pub reasoning_content: Option<String>,
    /// v1.0.117: Anthropic's SIGNED thinking blocks for this assistant turn.
    /// Must be replayed verbatim (text + signature, in order) or the tool loop
    /// dies with a 400 on the next request.
    pub thinking_blocks: Vec<ThinkingBlock>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self { role: Role::System, content: content.into(), tool_call_id: None, name: None, tool_calls: Vec::new(), reasoning_content: None, thinking_blocks: Vec::new() }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: Role::User, content: content.into(), tool_call_id: None, name: None, tool_calls: Vec::new(), reasoning_content: None, thinking_blocks: Vec::new() }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: Role::Assistant, content: content.into(), tool_call_id: None, name: None, tool_calls: Vec::new(), reasoning_content: None, thinking_blocks: Vec::new() }
    }
    /// Assistant message that also echoes the tool calls it made — required so
    /// the following `role=tool` messages are accepted by OpenAI-compatible
    /// providers (DeepSeek rejects a tool message without a preceding
    /// assistant.tool_calls echo).
    pub fn assistant_with_tools(content: impl Into<String>, tool_calls: Vec<ModelToolCall>) -> Self {
        Self { role: Role::Assistant, content: content.into(), tool_call_id: None, name: None, tool_calls, reasoning_content: None, thinking_blocks: Vec::new() }
    }
    /// Attach the turn's chain-of-thought (DeepSeek thinking-mode echo).
    pub fn with_reasoning(mut self, reasoning: Option<String>) -> Self {
        self.reasoning_content = reasoning.filter(|r| !r.trim().is_empty());
        self
    }
    /// Attach Anthropic's signed thinking blocks (Anthropic replay).
    pub fn with_thinking_blocks(mut self, blocks: Vec<ThinkingBlock>) -> Self {
        self.thinking_blocks = blocks;
        self
    }
    pub fn tool(tool_call_id: impl Into<String>, name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_call_id: Some(tool_call_id.into()),
            name: Some(name.into()),
            tool_calls: Vec::new(),
            reasoning_content: None,
            thinking_blocks: Vec::new(),
        }
    }
}

/// A request to the model
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
    /// Deep-thinking (reasoning) toggle. How it is applied is provider-specific:
    /// DeepSeek swaps to a reasoner model, Qwen enables thinking, Ollama gets a
    /// step-by-step thinking prompt.
    pub reasoning: bool,
    /// Reasoning depth gradient (None = provider default high). Sent to
    /// providers that support reasoning_effort (DeepSeek V4 high|max).
    pub reasoning_effort: Option<crate::config::ReasoningEffort>,
    /// Vision content to attach to the last user message, in call order
    /// (OpenAI-compatible multimodal): the message becomes
    /// [{text}, {image_url}, {image_url}, ...]. Empty means "no images".
    ///
    /// v1.0.92: this was `Option<VisionContent>`, a single slot. One turn that
    /// attached three pictures (the normal case now that `screenshot` is
    /// attach-only) delivered only the LAST one, while every tool result still
    /// said "the image has been attached ... you can SEE it". That is a silent
    /// way to make the model answer about pictures it never saw.
    pub vision: Vec<VisionContent>,
}

/// Vision (image) content to attach to a request.
#[derive(Debug, Clone)]
pub struct VisionContent {
    pub mime: String,     // e.g. "image/png"
    pub base64: String,   // raw base64 payload (no data: prefix)
    /// v3.1.2: durable image offload mark. An offloaded occurrence is sent as
    /// a deterministic placeholder text instead of image bytes so a request
    /// can shrink without deleting the turn that carried the image.
    pub offloaded: bool,
}

impl VisionContent {
    pub fn new(mime: impl Into<String>, base64: impl Into<String>) -> Self {
        Self { mime: mime.into(), base64: base64.into(), offloaded: false }
    }

    /// v4.0.2: audio attachment carried in the same multimodal slot.
    pub fn audio(mime: impl Into<String>, base64: impl Into<String>) -> Self {
        Self { mime: mime.into(), base64: base64.into(), offloaded: false }
    }

    /// v4.0.2: raw video attachment carried in the same multimodal slot.
    pub fn video(mime: impl Into<String>, base64: impl Into<String>) -> Self {
        Self { mime: mime.into(), base64: base64.into(), offloaded: false }
    }
}

/// Lower-case MIME test for an attached image part.
pub fn mime_is_image(mime: &str) -> bool {
    mime.trim().to_ascii_lowercase().starts_with("image/")
}

/// Lower-case MIME test for an attached audio part.
pub fn mime_is_audio(mime: &str) -> bool {
    mime.trim().to_ascii_lowercase().starts_with("audio/")
}

/// Lower-case MIME test for an attached video part.
pub fn mime_is_video(mime: &str) -> bool {
    mime.trim().to_ascii_lowercase().starts_with("video/")
}

/// Format label for OpenAI's input_audio part.
pub fn audio_format_for_mime(mime: &str) -> String {
    let m = mime.trim().to_ascii_lowercase();
    match m.as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3".to_string(),
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav".to_string(),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a".to_string(),
        "audio/ogg" => "ogg".to_string(),
        "audio/flac" | "audio/x-flac" => "flac".to_string(),
        "audio/aac" => "aac".to_string(),
        "audio/opus" => "opus".to_string(),
        "audio/webm" => "webm".to_string(),
        other => other
            .rsplit('/')
            .next()
            .unwrap_or("wav")
            .split(';')
            .next()
            .unwrap_or("wav")
            .to_string(),
    }
}

/// A tool call the model wants to make
#[derive(Debug, Clone)]
pub struct ModelToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
    /// v1.0.113: an opaque provider signature that must be echoed with the
    /// call on a later turn. Gemini 3 attaches `thoughtSignature` to a
    /// `functionCall` part and rejects the next tool turn without it.
    /// OpenAI-compatible wires simply ignore this field.
    pub signature: Option<String>,
}

/// v1.0.104 (audit **P-C / P2-2 / M-4**): a provider's stop reason, normalised.
///
/// Every vendor spells "the model ran out of output tokens" differently:
/// OpenAI says `length`, Anthropic says `max_tokens`, Gemini says
/// `MAX_TOKENS`, several Chinese gateways say `token_limit` or
/// `truncated`. 1.0.104 understood **only** `"length"`, so a truncated reply
/// reported as `max_tokens` was presented as a finished answer and the
/// auto-continue never fired.
///
/// The normalisation happens once, at the edge, so the agent loop never has to
/// know a vendor's vocabulary.
/// v3.0 R11-A: `Other` carries the vendor's own spelling, so an unknown stop
/// reason can be named in a log instead of being flattened into one anonymous
/// value. That is why this enum is `Clone` and not `Copy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished on its own.
    Stop,
    /// The model hit the output-token limit — the reply is INCOMPLETE.
    Length,
    /// The model stopped because it wants tools.
    ToolCalls,
    /// A safety policy cut the reply (Gemini `SAFETY`, Anthropic `refusal`).
    /// The answer is not "finished", it was refused.
    ContentFilter,
    /// Anything else — an unknown vendor spelling, kept verbatim so it can be
    /// reported instead of guessed at.
    Other(String),
}

impl StopReason {
    /// `true` when the reply was cut short by the output-token limit.
    pub fn is_truncated(&self) -> bool {
        matches!(self, StopReason::Length)
    }

    /// The provider-neutral spelling the agent loop already understands
    /// (`StreamChunk::finish_reason` vocabulary). A non-streaming response turns
    /// its stop reason into this so the two paths say the same thing.
    pub fn as_wire(&self) -> String {
        match self {
            StopReason::Stop => "stop".to_string(),
            StopReason::Length => "length".to_string(),
            StopReason::ToolCalls => "tool_calls".to_string(),
            StopReason::ContentFilter => "content_filter".to_string(),
            // Pass the raw vendor spelling through: `normalize_stop_reason` will
            // land on `Other` again, which is the honest answer.
            StopReason::Other(raw) => raw.clone(),
        }
    }
}

/// Every bare spelling of "the model ran out of output tokens".
///
/// Shared by the exact table and the qualifier-stripping check inside
/// [normalize_stop_reason], so a spelling can never be recognised in one place
/// and forgotten in the other.
pub const TRUNCATION_SPELLINGS: &[&str] = &[
    "length",
    "max_tokens",
    "max_output_tokens",
    "max_completion_tokens",
    "token_limit",
    "truncated",
    "output_limit",
    "max_new_tokens",
];

/// Normalise a provider's raw stop reason.
///
/// `None` (the provider does not report one) is a normal `Stop`.
pub fn normalize_stop_reason(raw: Option<&str>) -> StopReason {
    let Some(r) = raw else { return StopReason::Stop };
    let s = r.trim().to_ascii_lowercase();
    if s.is_empty() {
        return StopReason::Stop;
    }
    // v3.0.6 (P0): the table below only matched a BARE spelling, and almost no
    // provider sends one. Close's own StreamChunk::truncated writes
    // "truncated: <why>"; gateways write "length(4096)", "max_tokens reached",
    // "MAX_OUTPUT_TOKENS". Every qualified spelling fell through to Other(_), so
    // is_truncated() was false: the auto-continue never fired and a half answer
    // was stored in the transcript as a finished one.
    //
    // The qualifier is stripped and the HEAD is matched, so a vendor cannot
    // escape the classification by adding detail to it.
    let head = s
        .split(|c: char| {
            c == ':' || c == '(' || c == ')' || c == '=' || c == ',' || c == ' ' || c == '\t'
        })
        .next()
        .unwrap_or("");
    if TRUNCATION_SPELLINGS.contains(&head) {
        return StopReason::Length;
    }
    match s.as_str() {
        // Truncated by the output-token limit (bare spellings; qualified ones
        // were already answered by the check above).
        "token_limit" | "output_limit" => StopReason::Length,
        // The model wants tools.
        "tool_calls" | "function_call" | "tool_use" | "tool_use_required" => StopReason::ToolCalls,
        // A normal, complete answer.
        "stop" | "end_turn" | "stop_sequence" | "eos" | "complete" | "completed"
        | "finished" | "finished_reason" | "end" | "done" => StopReason::Stop,
        // v3.0 R11-A: a policy refusal is its own outcome, not a normal stop.
        // Before this arm existed, a safety-blocked reply was indistinguishable
        // from a finished one.
        "content_filter" | "safety" | "refusal" | "prohibited_content"
        | "recitation" | "blocklist" | "sensitive" | "content-policy" => StopReason::ContentFilter,
        _ => StopReason::Other(r.trim().to_string()),
    }
}

/// P26: token accounting returned by OpenAI-compatible providers (`usage`).
/// `prompt_tokens` is the real context size the provider charged for — the
/// ground truth Close uses to calibrate its heuristic context estimate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// v1.0.117: Anthropic prompt caching — input tokens served from the cache.
    /// Without this the agent could not tell a cache hit from a cold prompt, so
    /// "caching is on" was unverifiable from the outside.
    pub cache_read_tokens: u64,
    /// v1.0.117: Anthropic prompt caching — input tokens written INTO the cache
    /// by this request. Billed at 1.25x, which is why it is tracked separately.
    pub cache_creation_tokens: u64,
}

impl TokenUsage {
    /// True when the provider served part of the prompt from its cache.
    pub fn cache_hit(&self) -> bool {
        self.cache_read_tokens > 0
    }
}

/// Model output: either final text, or tool calls to execute
#[derive(Debug, Clone)]
#[derive(Default)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ModelToolCall>,
    /// P26: provider-reported token usage, when available.
    pub usage: Option<TokenUsage>,
    /// v3.0 R11-A: the provider's stop reason, normalised at the edge.
    ///
    /// Without this field a NON-streaming reply that hit `max_tokens` was
    /// byte-for-byte identical to a finished one (WIRE-MATRIX §2.1): the
    /// truncation was visible on the stream and invisible here. `None` means
    /// the provider reported nothing — a normal stop, never an error.
    pub stop_reason: Option<StopReason>,
}


impl ChatResponse {
    pub fn text(content: impl Into<String>) -> Self {
        Self { content: content.into(), tool_calls: Vec::new(), usage: None, stop_reason: None }
    }
    pub fn is_final(&self) -> bool {
        self.tool_calls.is_empty()
    }
}

/// v1.0.132: a tool call the model has BEGUN generating.
///
/// Providers stream a call's arguments as raw JSON fragments. A fragment is not
/// usable as arguments (it is half a document), but the NAME and the number of
/// bytes generated so far are known long before the call is complete. This is
/// exactly what `StreamChunk::preparing` carries — never a parsed argument
/// preview — so the UI can show a skeleton card while the model is still writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparingCall {
    /// Provider-relative index of the call inside this turn.
    pub index: usize,
    /// Provider call id, when the provider has already announced it.
    pub id: Option<String>,
    /// Tool name (always known: a nameless call is never announced).
    pub name: String,
    /// Raw argument bytes generated so far.
    pub args_bytes: usize,
}

/// v1.0.132: minimum spacing between two `preparing` updates of the SAME call.
pub const PREPARING_MIN_INTERVAL_MS: u64 = 150;
/// v1.0.132: argument growth that bypasses `PREPARING_MIN_INTERVAL_MS`.
pub const PREPARING_MIN_BYTES: usize = 4096;

/// v1.0.132: per-call `preparing` throttle shared by every streaming parser.
///
/// The FIRST update (name just known) always goes out; later ones are coalesced
/// to at most one per 150ms, unless 4KB of new arguments arrived in between.
#[derive(Debug, Default, Clone)]
pub struct PreparingThrottle {
    emitted: bool,
    last_at: Option<std::time::Instant>,
    last_bytes: usize,
}

impl PreparingThrottle {
    /// Record an update that was already announced (e.g. the name arrived in
    /// an event that carried no argument bytes yet).
    pub fn mark_emitted(&mut self, bytes: usize, now: std::time::Instant) {
        self.emitted = true;
        self.last_at = Some(now);
        self.last_bytes = bytes;
    }

    /// True when `bytes` should be announced now. Mutates the throttle.
    pub fn should_emit(&mut self, bytes: usize, now: std::time::Instant) -> bool {
        if !self.emitted {
            self.mark_emitted(bytes, now);
            return true;
        }
        if bytes <= self.last_bytes {
            return false;
        }
        let elapsed = self
            .last_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64)
            .unwrap_or(u64::MAX);
        let grew = bytes - self.last_bytes >= PREPARING_MIN_BYTES;
        if grew || elapsed >= PREPARING_MIN_INTERVAL_MS {
            self.last_at = Some(now);
            self.last_bytes = bytes;
            true
        } else {
            false
        }
    }

    /// The throttle for one call inside a parser's per-call map.
    pub fn for_call(
        map: &mut std::collections::HashMap<usize, PreparingThrottle>,
        index: usize,
    ) -> &mut PreparingThrottle {
        map.entry(index).or_default()
    }
}

/// One streaming chunk from a provider.
///
/// `text` holds the incremental text delta (may be empty when only tool calls
/// arrive). `tool_calls` is a COMPLETE tool call list: streaming providers emit
/// tool-call pieces across several chunks; providers accumulate them and only
/// emit a chunk with a non-empty `tool_calls` once a full tool call is known.
/// `preparing` is the EARLY signal for the same calls: name + argument bytes,
/// emitted while the arguments are still being generated.
#[derive(Debug, Clone)]
pub struct StreamChunk {
    pub text: String,
    pub tool_calls: Vec<ModelToolCall>,
    /// Chain-of-thought / reasoning text (DeepSeek V4 Pro reasoning_content).
    /// P10 task 7: preserved and broadcast as a `reflection` event, not dropped.
    pub reflection: Option<String>,
    /// P26: provider-reported token usage (OpenAI-compatible final chunk).
    pub usage: Option<TokenUsage>,
    /// v1.0.2: when true, the UI must CLEAR the current in-flight assistant
    /// bubble before appending the next text chunk. Used when a stream was
    /// interrupted and the provider degrades to a full non-stream reply — the
    /// UI already shows partial tokens, so without a reset the full answer is
    /// appended on top and duplicates text.
    pub reset: bool,
    /// Provider-reported stop reason for this turn (OpenAI `finish_reason`,
    /// e.g. "stop" / "length" / "tool_calls"). `Some("length")` means the model
    /// hit the output token limit and its reply was truncated — the agent loop
    /// auto-continues such a turn instead of treating it as a finished answer.
    /// `None` when the provider does not report one (non-streaming paths).
    pub finish_reason: Option<String>,
    /// v1.0.117: a COMPLETE signed thinking block, emitted once its
    /// `signature_delta` has arrived. The agent stores it on the assistant
    /// message so the next request of the tool loop can replay it verbatim.
    pub thinking: Option<ThinkingBlock>,
    /// v1.0.132: calls whose arguments are STILL being generated. Empty on a
    /// complete call (that arrives in `tool_calls`), so an old consumer that
    /// only reads `tool_calls` sees exactly the behaviour it had before.
    pub preparing: Vec<PreparingCall>,
}

impl StreamChunk {
    pub fn text(t: impl Into<String>) -> Self {
        Self { text: t.into(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: None, usage: None, reset: false, finish_reason: None, thinking: None }
    }
    pub fn tool(tool_calls: Vec<ModelToolCall>) -> Self {
        Self { text: String::new(), tool_calls, preparing: Vec::new(), reflection: None, usage: None, reset: false, finish_reason: None, thinking: None }
    }
    /// v1.0.132: one incremental "arguments are still being generated" update.
    pub fn preparing_calls(calls: Vec<PreparingCall>) -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: calls, reflection: None, usage: None, reset: false, finish_reason: None, thinking: None }
    }
    pub fn reflection(r: impl Into<String>) -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: Some(r.into()), usage: None, reset: false, finish_reason: None, thinking: None }
    }
    pub fn usage(u: Option<TokenUsage>) -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: None, usage: u, reset: false, finish_reason: None, thinking: None }
    }
    /// v1.0.117: one finished thinking block (no visible text).
    pub fn thinking_block(b: ThinkingBlock) -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: None, usage: None, reset: false, finish_reason: None, thinking: Some(b) }
    }
    /// v1.0.71: a zero-width marker saying "the stream was cut mid-answer".
    ///
    /// The agent loop already understands `finish_reason`; anything other than
    /// `"length"` ends the turn. Emitting this keeps the text that DID arrive
    /// (instead of throwing it away and re-billing the identical prompt) while
    /// still telling the UI the answer is not complete.
    pub fn truncated(reason: impl Into<String>) -> Self {
        Self {
            text: String::new(),
            tool_calls: Vec::new(),
            preparing: Vec::new(),
            reflection: None,
            usage: None,
            reset: false,
            finish_reason: Some(format!("truncated: {}", reason.into())),
            thinking: None,
        }
    }
    /// A chunk that only signals "reset the current bubble" (no text).
    pub fn reset() -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: None, usage: None, reset: true, finish_reason: None, thinking: None }
    }
    /// A chunk that only carries the turn's `finish_reason` (no text/tools).
    pub fn finish(reason: impl Into<String>) -> Self {
        Self { text: String::new(), tool_calls: Vec::new(), preparing: Vec::new(), reflection: None, usage: None, reset: false, finish_reason: Some(reason.into()), thinking: None }
    }
}

/// A model provider: anything that can complete a chat.
pub trait ModelProvider: Send + Sync + 'static {
    /// Stable identifier, e.g. "openai-compatible:deepseek-chat"
    fn id(&self) -> &str;
    /// Name of the underlying model
    fn model(&self) -> &str;
    /// v4.0.2: native wire shape (openai / anthropic / gemini), used by the
    /// media bridge to choose how audio/video attachments reach the model.
    fn wire_name(&self) -> &'static str {
        "openai"
    }
    /// Send a chat request and get a response (non-streaming)
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse>;
    /// Send a chat request and get a stream of chunks (synchronous; the caller
    /// drives the ReAct loop in a blocking thread).
    ///
    /// The default implementation falls back to the non-streaming `chat()`,
    /// producing a single chunk. Streaming providers override this to emit
    /// token-level deltas.
    fn chat_stream(&self, req: ChatRequest) -> anyhow::Result<Vec<StreamChunk>> {
        let resp = self.chat(req)?;
        // v3.0 R11-A: read the stop reason BEFORE `resp` is taken apart below.
        // A non-streaming reply has no chunks of its own, so this fallback is
        // the only place the loop can learn it was truncated.
        let stop_reason = resp.stop_reason.clone();
        let mut chunks = Vec::new();
        if !resp.content.is_empty() {
            chunks.push(StreamChunk::text(resp.content));
        }
        if !resp.tool_calls.is_empty() {
            chunks.push(StreamChunk::tool(resp.tool_calls));
        }
        if chunks.is_empty() {
            chunks.push(StreamChunk::text(String::new()));
        }
        // v1.0.75: usage belongs to the LAST chunk of the response. It used to
        // be attached to the text chunk only, so a tool-call-only turn — empty
        // content plus tool calls, which is the normal shape of a tool turn and
        // most of the turns a long task makes — dropped the provider's usage
        // completely: context calibration kept a stale prompt_tokens and the
        // token accounting never saw the completion tokens.
        if let Some(last) = chunks.last_mut() {
            last.usage = resp.usage;
            // v3.0 R11-A: the same `finish_reason` vocabulary a real stream
            // uses, so the loop's truncation handling covers both paths. Before
            // this, a one-shot provider that said `length` looked finished.
            if let Some(reason) = stop_reason {
                last.finish_reason = Some(reason.as_wire());
            }
        }
        Ok(chunks)
    }

    /// True streaming variant: invoke `on_chunk` for each chunk AS IT ARRIVES
    /// instead of buffering the whole stream first. The default implementation
    /// buffers via `chat_stream` then replays — identical output, but the caller
    /// gets no first-token latency win. Streaming providers override this to
    /// emit chunks incrementally so the UI shows the first token promptly.
    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&StreamChunk),
    ) -> anyhow::Result<()> {
        let chunks = self.chat_stream(req)?;
        for c in &chunks {
            on_chunk(c);
        }
        Ok(())
    }
}

/// Registry of providers (e.g. one per role: planner/fixer/reviewer, or several)
#[derive(Default)]
pub struct ProviderRegistry {
    providers: RwLock<std::collections::HashMap<String, Arc<dyn ModelProvider>>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a provider under its id
    pub fn register(&self, provider: impl ModelProvider) {
        let id = provider.id().to_string();
        tracing::info!(provider = %id, "Provider registered");
        self.providers.write().insert(id, Arc::new(provider));
    }

    /// v1.0.113: register an already-boxed provider. Needed because
    /// `providers::build_provider` returns `Box<dyn ModelProvider>` so one call
    /// site can construct an OpenAI, Anthropic or Gemini transport.
    pub fn register_boxed(&self, provider: Box<dyn ModelProvider>) {
        let id = provider.id().to_string();
        tracing::info!(provider = %id, "Provider registered");
        self.providers.write().insert(id, Arc::from(provider));
    }

    /// Get a provider by id
    pub fn get(&self, id: &str) -> Option<Arc<dyn ModelProvider>> {
        self.providers.read().get(id).cloned()
    }

    /// Unregister a provider
    pub fn unregister(&self, id: &str) -> bool {
        self.providers.write().remove(id).is_some()
    }

    /// All registered provider ids (sorted for determinism).
    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.providers.read().keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Number of registered providers
    pub fn len(&self) -> usize {
        self.providers.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.providers.read().is_empty()
    }
}

/// Mock provider for tests / offline development.
/// Returns a fixed reply, optionally emitting a tool call only on the first turn.
pub struct MockProvider {
    id: String,
    model: String,
    /// Tool names this provider is "allowed" to emit
    tools: Vec<String>,
    /// If true, the first turn emits a tool call to the first tool
    emit_tool_first: bool,
    /// Calls so far (for one-shot tool emission)
    calls: std::sync::atomic::AtomicUsize,
    reply: String,
    /// v3.0 R8-F3: a scripted turn. Each entry is one tool call emitted in
    /// order before the final text — the smallest way to make a REAL turn
    /// produce real files without a model on the wire.
    scripted: Vec<(String, serde_json::Value)>,
}

impl MockProvider {
    pub fn new(id: &str, model: &str, reply: &str) -> Self {
        Self {
            id: id.to_string(),
            model: model.to_string(),
            tools: Vec::new(),
            emit_tool_first: false,
            calls: std::sync::atomic::AtomicUsize::new(0),
            reply: reply.to_string(),
            scripted: Vec::new(),
        }
    }

    /// Emit this tool call with these arguments on the next turn. Calls are
    /// emitted in the order they are added; the text reply comes after.
    pub fn with_call(mut self, tool: &str, arguments: serde_json::Value) -> Self {
        self.scripted.push((tool.to_string(), arguments));
        self
    }

    /// Configure the provider to emit one tool call on the first turn only
    pub fn with_tool(mut self, tool: &str) -> Self {
        self.tools.push(tool.to_string());
        self.emit_tool_first = true;
        self
    }
}

impl ModelProvider for MockProvider {
    fn id(&self) -> &str {
        &self.id
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some((name, arguments)) = self.scripted.get(call) {
            return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            });
        }
        if self.emit_tool_first && call == 0 {
            let tool = self.tools.first().cloned().unwrap_or_default();
return Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: tool,
                    arguments: serde_json::json!({}),
                signature: None}],
                usage: None,
                stop_reason: None,
            });
        }
        Ok(ChatResponse::text(&self.reply))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_get_unregister() {
        let reg = ProviderRegistry::new();
        assert!(reg.is_empty());
        reg.register(MockProvider::new("mock", "mock-model", "hi"));
        assert_eq!(reg.len(), 1);
        assert!(reg.get("mock").is_some());
        assert!(reg.get("nope").is_none());
        assert!(reg.unregister("mock"));
        assert!(reg.is_empty());
    }

    #[test]
    fn mock_provider_returns_text() {
        let reg = ProviderRegistry::new();
        reg.register(MockProvider::new("mock", "mock-model", "Hello!"));
        let provider = reg.get("mock").unwrap();
        let resp = provider.chat(ChatRequest {
            model: "mock-model".into(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
            max_tokens: None,
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        }).unwrap();
        assert!(resp.is_final());
        assert_eq!(resp.content, "Hello!");
    }

    #[test]
    fn mock_provider_can_emit_tool_call() {
        let reg = ProviderRegistry::new();
        reg.register(MockProvider::new("mock-tool", "m", "x").with_tool("echo"));
        let provider = reg.get("mock-tool").unwrap();
        let resp = provider.chat(ChatRequest {
            model: "m".into(),
            messages: vec![ChatMessage::user("go")],
            tools: vec![],
            max_tokens: None,
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        }).unwrap();
        assert!(!resp.is_final());
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "echo");
        assert!(!resp.tool_calls[0].id.is_empty());
    }

    /// v3.0.6 (P0): the stream path spells "the answer was cut here" as
    /// "truncated: <why>" (see StreamChunk::truncated). Exact matching on the
    /// bare word made every such reason Other(_), so is_truncated() was false
    /// and a half answer was stored as a finished one.
    #[test]
    fn close_own_truncation_prefix_is_recognised() {
        let chunk = StreamChunk::truncated("idle timeout after 90s");
        let raw = chunk.finish_reason.clone().expect("a truncated chunk carries a reason");
        assert!(raw.starts_with("truncated:"), "{raw}");
        let stop = normalize_stop_reason(Some(&raw));
        assert!(stop.is_truncated(), "got {stop:?}");
        assert_eq!(stop.as_wire(), "length", "the loop keys on length");
    }

    /// Every vendor spelling of "ran out of output tokens", bare or qualified.
    /// A qualified spelling is what real gateways send ("length(4096)",
    /// "max_tokens reached"), and each one used to fall through to Other(_).
    #[test]
    fn every_truncation_spelling_survives_a_qualifier() {
        for raw in [
            "length",
            "length: 4096",
            "length(4096)",
            "max_tokens",
            "max_tokens reached",
            "MAX_OUTPUT_TOKENS",
            "token_limit: 8192",
            "truncated",
            "truncated: connection reset",
            "output_limit",
            "max_new_tokens=128",
        ] {
            let stop = normalize_stop_reason(Some(raw));
            assert!(stop.is_truncated(), "{raw:?} -> {stop:?}");
        }
        // A qualifier must not turn a real answer into a truncation.
        for raw in ["stop", "stop: end", "end_turn", "tool_calls", "content_filter"] {
            let stop = normalize_stop_reason(Some(raw));
            assert!(!stop.is_truncated(), "{raw:?} -> {stop:?}");
        }
    }
}


