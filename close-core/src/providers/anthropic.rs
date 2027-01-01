//! Anthropic Messages API provider (native `/v1/messages`).
//!
//! Why this exists: Anthropic's first-party API does not implement OpenAI's
//! `/chat/completions`. Prior versions could only use Claude through a relay or
//! a compatibility shim. This provider translates the internal conversation
//! model to Anthropic's content-block protocol, including `tool_use` /
//! `tool_result`, image blocks and SSE event names.

use std::time::Duration;

use anyhow::{anyhow, bail};
use serde_json::{json, Value};

use crate::openai_provider::{spawn_abortable_stream_with_headers, ChannelReader, ReadIdleError, StreamOpenError};
use crate::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, Role, StreamChunk, ThinkingBlock,
    TokenUsage,
};

use super::{anthropic_root, finish_reason, retryable_status, sanitize_schema, SseLines};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 8_192;

/// v4.4.0: models that document the `output_config.effort` parameter.
/// claude 4.5+ (including Opus/Sonnet/Haiku 4.5 and 5.x ids) qualify; older
/// claude 3/4.0 models keep budget-only thinking.
pub fn claude_supports_effort(model: &str) -> bool {
    let m = model.to_lowercase();
    if !m.contains("claude") && !m.contains("opus") && !m.contains("sonnet") && !m.contains("haiku") {
        return false;
    }
    for needle in [
        "opus-4-5", "opus-4.5", "sonnet-4-5", "sonnet-4.5",
        "haiku-4-5", "haiku-4.5", "claude-4-5", "claude-4.5",
        "opus-4-6", "opus-4.6", "sonnet-4-6", "sonnet-4.6",
    ] {
        if m.contains(needle) {
            return true;
        }
    }
    // Any 5.x / 6.x family after the "claude" token.
    if let Some(at) = m.rfind("claude") {
        let rest = m[at + "claude".len()..].trim_start_matches('-');
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(v) = digits.parse::<u32>() {
            return v >= 5;
        }
    }
    false
}

pub struct AnthropicProvider {
    id: String,
    model: String,
    base_url: String,
    api_key: Option<String>,
    client: reqwest::blocking::Client,
    max_retries: u32,
    extra_headers: Vec<(String, String)>,
}

impl AnthropicProvider {
    pub fn new(
        id: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        timeout_secs: u64,
        max_retries: u32,
    ) -> anyhow::Result<Self> {
        let client = crate::net::blocking_builder_for("provider:anthropic", &base_url)
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(timeout_secs.max(1800)))
            .build()?;
        Ok(Self {
            id,
            model,
            base_url: anthropic_root(&base_url),
            api_key,
            client,
            max_retries,
            extra_headers: Vec::new(),
        })
    }

    /// v3.1.2: extra gateway headers applied to every request.
    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/v1/messages", self.base_url.trim_end_matches('/'))
    }

    /// How many tokens the model may spend thinking, or `None` to keep it off.
    ///
    /// Anthropic's rules: `budget_tokens >= 1024`, and `max_tokens` must stay
    /// strictly larger so an answer can still be produced. A model that reports
    /// `max_tokens <= 2048` therefore gets no thinking instead of a 400.
    fn thinking_budget(&self, req: &ChatRequest) -> Option<u32> {
        if !req.reasoning {
            return None;
        }
        const DEFAULT_BUDGET: u32 = 4_096;
        const MIN_BUDGET: u32 = 1_024;
        let max = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let wanted = match req.reasoning_effort {
            None => DEFAULT_BUDGET,
            Some(crate::config::ReasoningEffort::Low) => 1_024,
            Some(crate::config::ReasoningEffort::Medium) => DEFAULT_BUDGET,
            Some(crate::config::ReasoningEffort::High) => 16_384,
            Some(crate::config::ReasoningEffort::Max) => 31_984,
        };
        let budget = wanted.min(max.saturating_sub(MIN_BUDGET));
        (budget >= MIN_BUDGET).then_some(budget)
    }

    /// v4.4.0: claude 4.5+ accepts `output_config: {"effort": ...}` alongside
    /// the thinking budget (low|medium|high). Older models reject unknown
    /// output_config fields, so the effort object is only sent for families
    /// that document it; the budget ladder still applies to every claude model.
    fn effort_parameter(&self, req: &ChatRequest) -> Option<&'static str> {
        if !req.reasoning || !claude_supports_effort(&self.model) {
            return None;
        }
        let effort = req.reasoning_effort?;
        Some(match effort {
            crate::config::ReasoningEffort::Low => "low",
            crate::config::ReasoningEffort::Medium => "medium",
            crate::config::ReasoningEffort::High | crate::config::ReasoningEffort::Max => "high",
        })
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut h = vec![
            ("anthropic-version".to_string(), ANTHROPIC_VERSION.to_string()),
            ("accept".to_string(), "text/event-stream".to_string()),
        ];
        if let Some(key) = &self.api_key {
            h.push(("x-api-key".to_string(), key.clone()));
        }
        for (name, value) in &self.extra_headers {
            if !h.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                h.push((name.clone(), value.clone()));
            }
        }
        h
    }

    /// One internal message list → Anthropic `messages` + a top-level `system`.
    fn build_body(&self, req: &ChatRequest, stream: bool) -> Value {
        self.build_body_opts(req, stream, true)
    }

    /// `allow_thinking = false` is used by the non-streaming path, which cannot
    /// carry the signed blocks into the next request (there is no stream to
    /// capture the signature from). Running that turn WITHOUT thinking is legal
    /// and keeps a fallback from poisoning the conversation with unsigned turns.
    fn build_body_opts(&self, req: &ChatRequest, stream: bool, allow_thinking: bool) -> Value {
        let thinking_budget = if allow_thinking {
            self.thinking_budget(req)
        } else {
            None
        };
        let system = req
            .messages
            .iter()
            .filter(|m| m.role == Role::System)
            .map(|m| m.content.clone())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        // `req.vision` belongs to the last user message only.
        let last_user = req
            .messages
            .iter()
            .rposition(|m| m.role == Role::User)
            .unwrap_or(usize::MAX);

        // Only the two most recent assistant turns replay their thinking
        // blocks. The API needs the block of the turn being continued; older
        // ones would be re-billed as input on every request for no benefit.
        let replay_thinking_from = {
            let idxs: Vec<usize> = req
                .messages
                .iter()
                .enumerate()
                .filter(|(_, m)| m.role == Role::Assistant && !m.thinking_blocks.is_empty())
                .map(|(i, _)| i)
                .collect();
            if idxs.len() > 2 {
                idxs[idxs.len() - 2]
            } else {
                0
            }
        };

        let mut out: Vec<Value> = Vec::new();
        let mut replayed_thinking = 0usize;
        for (idx, msg) in req.messages.iter().enumerate() {
            match msg.role {
                Role::System => {}
                Role::User => {
                    let mut blocks: Vec<Value> = Vec::new();
                    if !msg.content.trim().is_empty() {
                        blocks.push(json!({"type": "text", "text": msg.content}));
                    }
                    if idx == last_user && !req.vision.is_empty() {
                        for (image_index, img) in req.vision.iter().enumerate() {
                            if img.offloaded {
                                let label = if crate::provider::mime_is_image(&img.mime) || img.mime.is_empty() {
                                    format!("image #{} ({})", image_index + 1, img.mime)
                                } else {
                                    format!("attachment #{} ({})", image_index + 1, img.mime)
                                };
                                blocks.push(json!({
                                    "type": "text",
                                    "text": crate::token_meter::offloaded_image_text(&label),
                                }));
                                continue;
                            }
                            if crate::provider::mime_is_audio(&img.mime)
                                || crate::provider::mime_is_video(&img.mime)
                            {
                                let kind = if crate::provider::mime_is_audio(&img.mime) {
                                    "audio"
                                } else {
                                    "video"
                                };
                                blocks.push(json!({
                                    "type": "text",
                                    "text": format!(
                                        "[{kind} attachment omitted: the Anthropic Messages wire cannot carry {kind} content ({}).]",
                                        img.mime
                                    ),
                                }));
                                continue;
                            }
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": if img.mime.is_empty() { "image/png" } else { img.mime.as_str() },
                                    "data": img.base64,
                                }
                            }));
                        }
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({"type": "text", "text": "(empty)"}));
                    }
                    push_or_merge(&mut out, "user", blocks, merge_user_text);
                }
                Role::Assistant => {
                    let mut blocks: Vec<Value> = Vec::new();
                    // v1.0.117: replay the SIGNED thinking blocks first, in
                    // their original order. The API rejects a tool loop whose
                    // preceding assistant turn lost its signature, so these are
                    // echoed verbatim — never re-derived from `reflection`.
                    if idx >= replay_thinking_from {
                        for tb in &msg.thinking_blocks {
                            blocks.push(match &tb.redacted {
                                Some(data) => json!({"type": "redacted_thinking", "data": data}),
                                None => json!({"type": "thinking", "thinking": tb.thinking, "signature": tb.signature}),
                            });
                            replayed_thinking += 1;
                        }
                    }
                    if !msg.content.trim().is_empty() {
                        blocks.push(json!({"type": "text", "text": msg.content}));
                    }
                    for call in &msg.tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": call.arguments.clone(),
                        }));
                    }
                    if !blocks.is_empty() {
                        out.push(json!({"role": "assistant", "content": blocks}));
                    }
                }
                Role::Tool => {
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
                        "content": msg.content,
                    });
                    // Consecutive tool results must share ONE user turn.
                    if let Some(last) = out.last_mut() {
                        if last["role"] == "user" && is_tool_result_turn(last) {
                            if let Some(arr) = last.get_mut("content").and_then(|c| c.as_array_mut()) {
                                arr.push(block);
                                continue;
                            }
                        }
                    }
                    out.push(json!({"role": "user", "content": [block]}));
                }
            }
        }

        // v1.0.117: two tail breakpoints. Marking only the very last block
        // would lose them the moment a tool result is appended; the pair keeps
        // "end of last turn" cached while "end of this turn" is new.
        mark_tail_breakpoints(&mut out);
        let mut body = json!({
            "model": self.model,
            "max_tokens": req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            "messages": out,
            "stream": stream,
        });
        if !system.is_empty() {
            // v1.0.117: prompt caching. Anthropic reuses the longest identical
            // PREFIX that ends at a `cache_control` marker (max 4 per request),
            // so the markers sit on the stable head AND on the moving tail:
            //   tools (last entry) + system + the last two message blocks.
            // The previous turn's tail marker is exactly what the next turn
            // replays, which is the agent's growing conversation.
            body["system"] = json!([{
                "type": "text",
                "text": system,
                "cache_control": {"type": "ephemeral"}
            }]);
        }
        if let Some(budget) = thinking_budget {
            // Extended thinking. `temperature` must be omitted while thinking is
            // on (the API fixes it), which is why the branch below is exclusive.
            body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
            if let Some(effort) = self.effort_parameter(req) {
                body["output_config"] = json!({"effort": effort});
            }
        } else if let Some(t) = req.temperature {
            // Anthropic accepts 0.0..=1.0; a higher value is a 400, not a clamp.
            body["temperature"] = json!(t.clamp(0.0, 1.0));
        }
        if !req.tools.is_empty() {
            let mut tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": crate::tool_docs::wire_summary(&t.name, &t.description),
                        "input_schema": sanitize_schema(&crate::tool_docs::compact_schema(&t.parameters)),
                    })
                })
                .collect();
            // A breakpoint on the LAST tool caches the whole tool block: the
            // tool schemas are the largest byte-identical prefix of every turn.
            if let Some(last) = tools.last_mut() {
                last["cache_control"] = json!({"type": "ephemeral"});
            }
            body["tools"] = Value::Array(tools);
        }
        // v1.0.117: extended thinking IS requested when `req.reasoning` is on
        // and the token budget leaves room (see `thinking_budget`). The old
        // "intentionally not requested" stance existed because the agent could
        // not replay signed blocks; `ChatMessage::thinking_blocks` now does.
        // v1.0.117: extended thinking is invisible in the reply, so log what
        // actually went out. This is the line an acceptance run greps.
        tracing::info!(
            thinking_budget = ?thinking_budget,
            replayed_thinking_blocks = replayed_thinking,
            stream,
            "anthropic request"
        );
        body
    }

    fn send_once(&self, body: &Value) -> anyhow::Result<reqwest::blocking::Response> {
        let mut rb = self.client.post(self.endpoint()).json(body);
        for (name, value) in self.headers() {
            rb = rb.header(name.as_str(), value.as_str());
        }
        rb.send().map_err(|e| anyhow!("cannot reach Anthropic ({}): {e}", self.base_url))
    }

    fn chat_impl(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        if crate::process_registry::is_cancel_requested_here() {
            bail!("cancelled by user (Stop)");
        }
        // Non-streaming cannot capture the signature, so it never asks for
        // thinking; `chat_impl` is a fallback, not the primary path.
        let body = self.build_body_opts(&req, false, false);
        let mut attempt = 0u32;
        loop {
            let resp = self.send_once(&body)?;
            let status = resp.status();
            let text = resp.text().unwrap_or_default();
            if status.is_success() {
                return parse_message(&text);
            }
            if attempt < self.max_retries && retryable_status(status.as_u16()) {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(400 * attempt as u64));
                continue;
            }
            // R24-C: the same evidence the OpenAI-compatible line captures.
            crate::openai_provider::capture_http_evidence(
                "anthropic",
                self.base_url.as_str(),
                status.as_u16(),
                &text,
                &req,
            );
            return Err(http_error(self.base_url.as_str(), status.as_u16(), &text));
        }
    }
}

/// Replay a non-streaming answer as stream chunks.
///
/// P1-20: both degraded-open branches used to drop `resp.stop_reason`, so a
/// `max_tokens` cut (or a refusal) looked like a clean end to the agent loop
/// and the half answer was committed as complete. The finish chunk is the one
/// signal the loop reads for truncation, so it must be emitted here exactly as
/// the live stream does.
fn emit_degraded_response(
    resp: crate::provider::ChatResponse,
    on_chunk: &mut dyn FnMut(&StreamChunk),
) {
    if !resp.content.is_empty() {
        on_chunk(&StreamChunk::text(resp.content));
    }
    if !resp.tool_calls.is_empty() {
        on_chunk(&StreamChunk::tool(resp.tool_calls));
    }
    if let Some(u) = resp.usage {
        on_chunk(&StreamChunk::usage(Some(u)));
    }
    if let Some(stop) = resp.stop_reason {
        on_chunk(&StreamChunk::finish(stop.as_wire()));
    }
}

impl ModelProvider for AnthropicProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn wire_name(&self) -> &'static str {
        "anthropic"
    }

    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.chat_impl(req)
    }

    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&StreamChunk),
    ) -> anyhow::Result<()> {
        if crate::process_registry::is_cancel_requested_here() {
            return Ok(());
        }
        let body = self.build_body(&req, true);
        let (open_tx, open_rx) = std::sync::mpsc::channel();
        let rx = spawn_abortable_stream_with_headers(
            self.endpoint(),
            body,
            self.headers(),
            600,
            open_tx,
        );
        match open_rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(())) => {}
            Ok(Err(StreamOpenError::Transport(msg))) => {
                // A dropped local relay / flaky network: one non-streaming
                // retry keeps the turn alive without duplicating text.
                tracing::warn!(error = %msg, "Anthropic stream open failed; falling back to chat()");
                let resp = self.chat_impl(req)?;
                emit_degraded_response(resp, on_chunk);
                return Ok(());
            }
            Ok(Err(StreamOpenError::Http(status, body))) => {
                // v3.0.6 (P2): a 429/5xx on the stream OPEN was returned as a
                // failure, while the non-streaming path retried it -- the same
                // request, two answers. A retryable status degrades to chat(),
                // which owns the retry budget and the backoff.
                if crate::providers::retryable_status(status) {
                    tracing::warn!(
                        status,
                        "Anthropic stream open: transient status; degrading to chat()"
                    );
                    let resp = self.chat_impl(req)?;
                    emit_degraded_response(resp, on_chunk);
                    return Ok(());
                }
                return Err(http_error(self.base_url.as_str(), status, &body));
            }
            Err(_) => return Err(anyhow!("Anthropic stream open timed out")),
        }

        let mut reader = ChannelReader::from_receiver(rx);
        let mut lines = SseLines::new();
        let mut acc = AnthropicStream::default();
        loop {
            match reader.read_idle(Duration::from_millis(250)) {
                Ok(Some(bytes)) => {
                    lines.push(&bytes, |line| {
                        for chunk in acc.push_line(line) {
                            on_chunk(&chunk);
                        }
                    });
                    if let Some(e) = acc.error.take() {
                        return Err(anyhow!("Anthropic stream error: {e}"));
                    }
                }
                Ok(None) => break,
                Err(ReadIdleError::Idle) => {
                    if crate::process_registry::is_cancel_requested_here() {
                        break;
                    }
                }
                Err(ReadIdleError::Io(e)) => return Err(anyhow!("Anthropic stream error: {e}")),
            }
        }
        lines.flush(|line| {
            for chunk in acc.push_line(line) {
                on_chunk(&chunk);
            }
        });
        if let Some(e) = acc.error.take() {
            return Err(anyhow!("Anthropic stream error: {e}"));
        }
        for chunk in acc.finish() {
            on_chunk(&chunk);
        }
        // finish() may discover a broken tool payload among the leftovers flushed
        // without content_block_stop; that failure must surface here too.
        if let Some(e) = acc.error.take() {
            return Err(anyhow!("Anthropic stream error: {e}"));
        }
        Ok(())
    }
}

/// Mark up to two trailing content blocks as cache breakpoints.
///
/// Anthropic caps a request at four `cache_control` markers; tools and system
/// already consume two, so the conversation gets the remaining two.
fn mark_tail_breakpoints(messages: &mut [Value]) {
    let mut marked = 0usize;
    for msg in messages.iter_mut().rev() {
        if marked == 2 {
            break;
        }
        if mark_last_cacheable(msg) {
            marked += 1;
        }
    }
}

/// Put a breakpoint on the LAST block of one message that can carry one.
///
/// Returns false when the message has no cacheable block (a thinking-only
/// assistant turn), so the caller can fall back to the message before it.
fn mark_last_cacheable(msg: &mut Value) -> bool {
    let Some(arr) = msg.get_mut("content").and_then(|c| c.as_array_mut()) else {
        return false;
    };
    for block in arr.iter_mut().rev() {
        let ty = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        // A marker on a thinking block is rejected by the API; skip it rather
        // than turning a cache optimisation into a 400.
        if ty == "thinking" || ty == "redacted_thinking" {
            continue;
        }
        if block.get("cache_control").is_none() {
            block["cache_control"] = json!({"type": "ephemeral"});
        }
        return true;
    }
    false
}

fn push_or_merge(
    out: &mut Vec<Value>,
    role: &str,
    blocks: Vec<Value>,
    _merge: fn(&mut Value, Vec<Value>),
) {
    // Messages are kept alternating where possible; two consecutive user text
    // turns are legal for Anthropic but merging keeps the transcript shorter.
    if let Some(last) = out.last_mut() {
        if last["role"] == role && !is_tool_result_turn(last) && role == "user" {
            if let Some(arr) = last.get_mut("content").and_then(|c| c.as_array_mut()) {
                arr.extend(blocks);
                return;
            }
        }
    }
    out.push(json!({"role": role, "content": blocks}));
}

fn merge_user_text(_last: &mut Value, _blocks: Vec<Value>) {}

fn is_tool_result_turn(msg: &Value) -> bool {
    msg.get("content")
        .and_then(|c| c.as_array())
        .map(|arr| arr.iter().any(|b| b.get("type") == Some(&Value::String("tool_result".into()))))
        .unwrap_or(false)
}

fn parse_message(text: &str) -> anyhow::Result<ChatResponse> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| anyhow!("could not parse Anthropic response: {e}"))?;
    if let Some(err) = v.get("error") {
        bail!("Anthropic error: {}", err.get("message").and_then(|m| m.as_str()).unwrap_or("unknown"));
    }
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    for block in v.get("content").and_then(|c| c.as_array()).cloned().unwrap_or_default() {
        match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "text" => {
                if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                    content.push_str(t);
                }
            }
            "thinking" => {
                if let Some(t) = block.get("thinking").and_then(|t| t.as_str()) {
                    reasoning.push_str(t);
                }
            }
            "tool_use" => {
                let id = block.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if !name.trim().is_empty() {
                    tool_calls.push(ModelToolCall {
                        id,
                        name,
                        arguments: block.get("input").cloned().unwrap_or(json!({})),
                    signature: None});
                }
            }
            _ => {}
        }
    }
    let usage = v.get("usage").map(|u| {
        let cached = u.get("cache_read_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0)
            + u.get("cache_creation_input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
        TokenUsage {
        // v1.0.117 (post-review P1): `input_tokens` is only the UNCACHED part.
        // Reporting it alone made the context calibration see ~1/8 of the real
        // prompt and compress far too late.
        prompt_tokens: u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0) + cached,
        completion_tokens: u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        // v1.0.117: prompt-cache telemetry. Absent on non-caching gateways, so
        // a missing field means "no cache", never an error.
        cache_read_tokens: u
            .get("cache_read_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        cache_creation_tokens: u
            .get("cache_creation_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    }
    });
    // v3.0 R11-A: the non-streaming path used to drop `stop_reason` on the
    // floor, so an answer cut by `max_tokens` was indistinguishable from a
    // finished one (WIRE-MATRIX §2.1).
    let stop_reason = v
        .get("stop_reason")
        .and_then(|s| s.as_str())
        .map(|raw| crate::provider::normalize_stop_reason(Some(raw)));
    Ok(ChatResponse {
        content,
        tool_calls,
        usage,
        stop_reason,
    })
}

#[derive(Default)]
struct ToolAcc {
    id: String,
    name: String,
    json: String,
}

#[derive(Default)]
struct AnthropicStream {
    tool_acc: std::collections::BTreeMap<usize, ToolAcc>,
    /// v1.0.117: thinking blocks under construction, keyed by content-block
    /// index. The signature arrives in its own delta stream and must be joined
    /// to the text before the block can be replayed.
    thinking_acc: std::collections::BTreeMap<usize, ThinkingBlock>,
    saw_data: bool,
    input_tokens: u64,
    output_tokens: u64,
    /// v1.0.117: prompt-cache counters. `message_start` reports the cache
    /// state of THIS request, `message_delta` may revise it at the end.
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    stop: Option<String>,
    finished: bool,
    pending_json: String,
    /// A provider-sent `error` event. Surfaced as a real error, NOT as a
    /// `truncated:` finish reason the agent would treat as a normal stop.
    error: Option<String>,
    /// v1.0.132: per-block throttle for the EARLY `preparing` chunks. A
    /// `tool_use` block announces its id + name at `content_block_start`, then
    /// only the generated argument BYTES as `input_json_delta`s arrive.
    prep: std::collections::BTreeMap<usize, crate::provider::PreparingThrottle>,
}

/// Parse the JSON arguments accumulated for one streamed Anthropic tool_use.
///
/// v3.0.10 (core hunt III): a broken/truncated payload used to become `{}` and
/// the tool ran with arguments the model never sent (the same defect openai's
/// streaming and non-streaming paths were fixed for in v3.0.6 P1). An empty
/// payload is a legitimate no-argument call; anything else that does not parse
/// is an error that must fail the stream instead of running the tool.
fn parse_streamed_tool_input(name: &str, json: &str) -> Result<Value, String> {
    if json.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str::<Value>(json).map_err(|e| {
        tracing::warn!(
            tool = %name,
            raw = %json.chars().take(300).collect::<String>(),
            "streaming tool call carried malformed arguments JSON"
        );
        format!(
            "streaming tool '{}' carried unparsable arguments ({e}); the call was NOT executed",
            name
        )
    })
}

impl AnthropicStream {
    fn push_line(&mut self, line: &str) -> Vec<StreamChunk> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return Vec::new();
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            // A payload split across data: lines — hold and join.
            self.pending_json.push_str(payload);
            if let Ok(joined) = serde_json::from_str::<Value>(&self.pending_json) {
                self.pending_json.clear();
                return self.handle_event(&joined);
            }
            return Vec::new();
        };
        self.saw_data = true;
        self.handle_event(&v)
    }

    fn handle_event(&mut self, v: &Value) -> Vec<StreamChunk> {
        let mut chunks = Vec::new();
        let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    self.input_tokens = u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    self.output_tokens = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    self.cache_read_tokens =
                        u.get("cache_read_input_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
                    self.cache_creation_tokens = u
                        .get("cache_creation_input_tokens")
                        .and_then(|x| x.as_u64())
                        .unwrap_or(0);
                }
            }
            "content_block_start" => {
                let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                if let Some(block) = v.get("content_block") {
                    match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                        "tool_use" => {
                            let mut acc = ToolAcc::default();
                            acc.id = block.get("id").and_then(|s| s.as_str()).unwrap_or("").to_string();
                            acc.name = block.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string();
                            let known_name = acc.name.trim().to_string();
                            let known_id = if acc.id.is_empty() { None } else { Some(acc.id.clone()) };
                            self.tool_acc.insert(idx, acc);
                            // v1.0.132: name is known BEFORE the arguments are
                            // written — announce the call now so the UI can put
                            // a skeleton card on screen.
                            if !known_name.is_empty() {
                                let now = std::time::Instant::now();
                                self.prep.entry(idx).or_default().mark_emitted(0, now);
                                chunks.push(StreamChunk::preparing_calls(vec![
                                    crate::provider::PreparingCall {
                                        index: idx,
                                        id: known_id,
                                        name: known_name,
                                        args_bytes: 0,
                                    },
                                ]));
                            }
                        }
                        "thinking" => {
                            self.thinking_acc.insert(idx, ThinkingBlock::default());
                        }
                        "redacted_thinking" => {
                            // An opaque safety-redacted block: echo it back as-is.
                            let data = block
                                .get("data")
                                .and_then(|d| d.as_str())
                                .unwrap_or("")
                                .to_string();
                            self.thinking_acc.insert(
                                idx,
                                ThinkingBlock { redacted: Some(data), ..Default::default() },
                            );
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                let delta = v.get("delta").cloned().unwrap_or(Value::Null);
                match delta.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(|t| t.as_str()) {
                            if !t.is_empty() {
                                chunks.push(StreamChunk::text(t));
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(|t| t.as_str()) {
                            if !t.is_empty() {
                                // Accumulate the SIGNED copy separately from the
                                // UI stream: the block must keep the exact text
                                // the signature was issued for.
                                if let Some(tb) = self.thinking_acc.get_mut(&idx) {
                                    tb.thinking.push_str(t);
                                }
                                chunks.push(StreamChunk::reflection(t));
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let Some(t) = delta.get("partial_json").and_then(|t| t.as_str()) {
                            let mut bytes = 0usize;
                            let mut name_now = String::new();
                            let mut id_now = None;
                            if let Some(acc) = self.tool_acc.get_mut(&idx) {
                                acc.json.push_str(t);
                                bytes = acc.json.len();
                                name_now = acc.name.clone();
                                id_now = if acc.id.is_empty() { None } else { Some(acc.id.clone()) };
                            }
                            // v1.0.132: argument bytes only — the half-written
                            // JSON is never parsed for a preview.
                            if !name_now.is_empty() {
                                let now = std::time::Instant::now();
                                let throttle = self.prep.entry(idx).or_default();
                                if throttle.should_emit(bytes, now) {
                                    chunks.push(StreamChunk::preparing_calls(vec![
                                        crate::provider::PreparingCall {
                                            index: idx,
                                            id: id_now,
                                            name: name_now,
                                            args_bytes: bytes,
                                        },
                                    ]));
                                }
                            }
                        }
                    }
                    "signature_delta" => {
                        // The signature is split across deltas just like text;
                        // a block replayed without its full signature is a 400.
                        if let Some(s) = delta.get("signature").and_then(|s| s.as_str()) {
                            if let Some(tb) = self.thinking_acc.get_mut(&idx) {
                                tb.signature.push_str(s);
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = v.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
                // v1.0.117: a finished thinking block is emitted BEFORE the tool
                // call it may justify, which is the order the API replays.
                if let Some(tb) = self.thinking_acc.remove(&idx) {
                    if tb.redacted.is_some() || !tb.signature.is_empty() {
                        chunks.push(StreamChunk::thinking_block(tb));
                    }
                }
                if let Some(acc) = self.tool_acc.remove(&idx) {
                    if !acc.name.trim().is_empty() {
                        match parse_streamed_tool_input(&acc.name, &acc.json) {
                            Ok(args) => chunks.push(StreamChunk::tool(vec![ModelToolCall {
                                id: if acc.id.is_empty() { format!("anthropic_call_{idx}") } else { acc.id },
                                name: acc.name,
                                arguments: args,
                            signature: None}])),
                            Err(message) => self.error = Some(message),
                        }
                    }
                }
            }
            "message_delta" => {
                if let Some(stop) = v.pointer("/delta/stop_reason").and_then(|s| s.as_str()) {
                    self.stop = finish_reason(Some(stop));
                }
                if let Some(u) = v.get("usage") {
                    self.output_tokens = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(self.output_tokens);
                    if let Some(input) = u.get("input_tokens").and_then(|x| x.as_u64()) {
                        self.input_tokens = input;
                    }
                    if let Some(read) = u.get("cache_read_input_tokens").and_then(|x| x.as_u64()) {
                        self.cache_read_tokens = read;
                    }
                    if let Some(w) = u.get("cache_creation_input_tokens").and_then(|x| x.as_u64()) {
                        self.cache_creation_tokens = w;
                    }
                }
            }
            "message_stop" => {
                self.finished = true;
            }
            "error" => {
                let msg = v
                    .pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error");
                self.error = Some(msg.to_string());
            }
            _ => {}
        }
        chunks
    }

    fn finish(&mut self) -> Vec<StreamChunk> {
        let mut chunks = Vec::new();
        // A stream cut before content_block_stop still has a complete-enough
        // tool payload; flush it instead of losing the call.
        let leftovers: Vec<(usize, ToolAcc)> = std::mem::take(&mut self.tool_acc).into_iter().collect();
        for (idx, acc) in leftovers {
            if acc.name.trim().is_empty() {
                continue;
            }
            match parse_streamed_tool_input(&acc.name, &acc.json) {
                Ok(args) => chunks.push(StreamChunk::tool(vec![ModelToolCall {
                    id: if acc.id.is_empty() { format!("anthropic_call_{idx}") } else { acc.id },
                    name: acc.name,
                    arguments: args,
                signature: None}])),
                Err(message) => {
                    if self.error.is_none() {
                        self.error = Some(message);
                    }
                }
            }
        }
        if self.input_tokens > 0 || self.output_tokens > 0 {
            chunks.push(StreamChunk::usage(Some(TokenUsage {
                // Same rule as the non-streaming path: all input, cached part
                // included, because that is what the context budget pays for.
                prompt_tokens: self.input_tokens + self.cache_read_tokens + self.cache_creation_tokens,
                completion_tokens: self.output_tokens,
                cache_read_tokens: self.cache_read_tokens,
                cache_creation_tokens: self.cache_creation_tokens,
            })));
        }
        if self.cache_read_tokens > 0 {
            // One line per cached turn: the only external proof that prompt
            // caching is actually being served, not just requested.
            tracing::debug!(
                cache_read = self.cache_read_tokens,
                cache_creation = self.cache_creation_tokens,
                input = self.input_tokens,
                "anthropic prompt cache"
            );
        }
        if let Some(stop) = self.stop.take() {
            chunks.push(StreamChunk::finish(stop));
        }
        chunks
    }
}

fn http_error(base: &str, status: u16, body: &str) -> anyhow::Error {
    let snippet: String = body.trim().chars().take(500).collect();
    let hint = match status {
        401 | 403 => " (check the API key; Anthropic expects x-api-key, not a Bearer token)",
        404 => " (check the base URL: the native endpoint is https://api.anthropic.com)",
        429 => " (rate limited / quota exhausted; retry later)",
        529 => " (Anthropic is overloaded; retry later)",
        _ => "",
    };
    anyhow!("Anthropic HTTP {status}{hint} from {base}: {snippet}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ChatMessage;
    use crate::tool::ToolSpec;

    fn provider() -> AnthropicProvider {
        AnthropicProvider::new(
            "p".into(),
            "https://api.anthropic.com/v1".into(),
            Some("sk-test".into()),
            "claude-sonnet-4-20250514".into(),
            60,
            0,
        )
        .unwrap()
    }

    #[test]
    fn endpoint_accepts_a_pasted_messages_url() {
        assert_eq!(provider().endpoint(), "https://api.anthropic.com/v1/messages");
    }

    #[test]
    fn media_wire_degrades_audio_and_video_with_explicit_text() {
        let p = provider();
        let req = ChatRequest {
            model: "claude".into(),
            messages: vec![ChatMessage::user("listen and watch")],
            tools: vec![],
            max_tokens: Some(128),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: vec![
                crate::provider::VisionContent::audio("audio/wav", "UklGRg=="),
                crate::provider::VisionContent::video("video/mp4", "AAAA"),
                crate::provider::VisionContent::new("image/png", "QUJD"),
            ],
        };
        let body = p.build_body(&req, true);
        let blocks = body["messages"][0]["content"].as_array().expect("blocks");
        let texts: Vec<String> = blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()).map(String::from))
            .collect();
        let joined = texts.join("
");
        assert!(joined.contains("audio attachment omitted"), "{joined}");
        assert!(joined.contains("video attachment omitted"), "{joined}");
        assert!(blocks.iter().any(|b| b["type"] == "image"), "image still attached: {blocks:?}");
    }

    #[test]
    fn body_maps_tools_vision_and_tool_results() {
        let p = provider();
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        };
        let mut req = ChatRequest {
            model: "claude".into(),
            messages: vec![
                ChatMessage::system("be terse"),
                ChatMessage::user("look"),
                ChatMessage::assistant_with_tools("", vec![ModelToolCall {
                    id: "toolu_1".into(),
                    name: "read_file".into(),
                    arguments: json!({"path":"a.txt"}),
                signature: None}]),
                ChatMessage::tool("toolu_1", "read_file", "hello"),
                ChatMessage::user("thanks"),
            ],
            tools: vec![tool],
            max_tokens: Some(2048),
            temperature: Some(0.2),
            reasoning: false,
            reasoning_effort: None,
            vision: vec![crate::provider::VisionContent { mime: "image/png".into(), base64: "AAA".into(), offloaded: false }],
        };
        let body = p.build_body(&req, true);
        // v1.0.117: `system` became a cache-marked block array so the fixed
        // head (system + tools) is stored once and re-read at 10% cost.
        assert_eq!(body["system"][0]["text"], "be terse");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["max_tokens"], 2048);
        assert_eq!(body["stream"], true);
        // The last user turn carries the image; earlier user turns do not.
        let msgs = body["messages"].as_array().unwrap();
        let first_user = &msgs[0];
        assert!(first_user["content"].as_array().unwrap().iter().all(|b| b["type"] == "text"));
        let assistant = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
        // Empty assistant prose is omitted, so the tool block is index 0.
        assert_eq!(assistant["content"][0]["type"], "tool_use");
        let tool_turn = msgs.iter().find(|m| is_tool_result_turn(m)).unwrap();
        assert_eq!(tool_turn["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        // Two trailing user turns are merged into one (Anthropic is stricter
        // about alternation than OpenAI).
        let last = msgs.last().unwrap();
        assert_eq!(last["content"][0]["type"], "text");
        assert!(last["content"].as_array().unwrap().iter().any(|b| b["type"] == "image"));
        req.max_tokens = None;
        assert_eq!(p.build_body(&req, false)["max_tokens"], DEFAULT_MAX_TOKENS);
    }

    /// v3.0.10 (core hunt III): a broken argument payload must not run the
    /// tool with `{}`. The stream holds the error for chat_stream_live to fail.
    #[test]
    fn a_streaming_tool_call_with_broken_arguments_is_an_error() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        for line in [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_bad","name":"write_file"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
        ] {
            out.extend(acc.push_line(line));
        }
        assert!(
            out.iter().all(|c| c.tool_calls.is_empty()),
            "a broken payload must not be emitted as a tool call: {out:?}"
        );
        let err = acc.error.expect("the failure must be surfaced");
        assert!(err.contains("write_file"), "{err}");
        assert!(err.contains("NOT executed"), "{err}");
    }

    /// A stream cut before content_block_stop flushes its leftovers in finish();
    /// a broken payload there is an error too, not `{}`.
    #[test]
    fn a_cut_stream_tool_call_with_broken_arguments_is_an_error() {
        let mut acc = AnthropicStream::default();
        for line in [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_bad","name":"write_file"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}"#,
        ] {
            let _ = acc.push_line(line);
        }
        let out = acc.finish();
        assert!(
            out.iter().all(|c| c.tool_calls.is_empty()),
            "a cut call with broken args must not be emitted: {out:?}"
        );
        assert!(
            acc.error.as_deref().is_some_and(|e| e.contains("write_file") && e.contains("NOT executed")),
            "the failure must be surfaced: {:?}",
            acc.error
        );
    }

    /// No-argument tool calls (empty input) still work: this is the one shape
    /// that legitimately has no JSON to parse.
    #[test]
    fn a_no_argument_tool_call_is_still_emitted() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        for line in [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_empty","name":"list_dir"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
        ] {
            out.extend(acc.push_line(line));
        }
        assert!(acc.error.is_none(), "{:?}", acc.error);
        let call = out.iter().find(|c| !c.tool_calls.is_empty()).expect("tool call emitted");
        assert_eq!(call.tool_calls[0].arguments, json!({}));
    }

    #[test]
    fn sse_events_produce_text_tool_usage_and_stop() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        let lines = [
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":12,"output_tokens":0}}}"#,
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_9","name":"read_file"}}"#,
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a\"}"}}"#,
            r#"data: {"type":"content_block_stop","index":1}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}"#,
            r#"data: {"type":"message_stop"}"#,
        ];
        for line in lines {
            out.extend(acc.push_line(line));
        }
        out.extend(acc.finish());
        let text: String = out.iter().map(|c| c.text.clone()).collect();
        assert_eq!(text, "hello");
        let call = out.iter().find(|c| !c.tool_calls.is_empty()).unwrap();
        assert_eq!(call.tool_calls[0].name, "read_file");
        assert_eq!(call.tool_calls[0].arguments["path"], "a");
        assert_eq!(
            out.iter().find_map(|c| c.usage),
            Some(TokenUsage { prompt_tokens: 12, completion_tokens: 7, cache_read_tokens: 0, cache_creation_tokens: 0 })
        );
        assert!(out.iter().any(|c| c.finish_reason.as_deref() == Some("tool_use")));
    }

    /// v3.0 R10-C1 (wire matrix, Anthropic / empty response and truncation): a response cut off
    /// by `max_tokens` still carries its stop_reason on the STREAM. The raw
    /// value must reach the agent, which is what turns "truncated" into a
    /// recognisable stop instead of a silent short answer.
    #[test]
    fn a_max_tokens_stop_reaches_the_stream_as_truncation() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        for line in [
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":5,"output_tokens":0}}}"#,
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"half an ans"}}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":3}}"#,
            r#"data: {"type":"message_stop"}"#,
        ] {
            out.extend(acc.push_line(line));
        }
        out.extend(acc.finish());
        assert!(
            out.iter().any(|c| c.finish_reason.as_deref() == Some("max_tokens")),
            "the truncation signal must survive the stream: {out:?}"
        );
    }

    /// v3.0 R10-C1 (wire matrix, Anthropic / empty response): an empty content array is a
    /// legal answer (e.g. a refusal with no blocks). It must parse as an empty
    /// answer, not as a crash or a fabricated one.
    #[test]
    fn an_empty_content_array_parses_as_an_empty_answer() {
        let r = parse_message(r#"{"content":[],"usage":{"input_tokens":3,"output_tokens":0}}"#)
            .expect("an empty answer is still an answer");
        assert!(r.content.is_empty(), "nothing may be invented: {r:?}");
        assert!(r.tool_calls.is_empty());
    }

    /// v3.0 R11-A (WIRE-MATRIX §2.1): Anthropic's NON-streaming `stop_reason`
    /// was parsed and dropped, so `max_tokens` looked like `end_turn`. It must
    /// reach `ChatResponse::stop_reason`, and a truncated claim is never `Done`.
    #[test]
    fn a_max_tokens_stop_reaches_the_one_shot_response_as_truncation() {
        let r = parse_message(
            r#"{"content":[{"type":"text","text":"half"}],"stop_reason":"max_tokens","usage":{"input_tokens":7,"output_tokens":2}}"#,
        )
        .expect("parses");
        assert_eq!(
            r.stop_reason,
            Some(crate::provider::StopReason::Length),
            "max_tokens is truncation, not end_turn"
        );
        assert_eq!(
            crate::turn_outcome::truncation_downgrades(
                crate::turn_outcome::Terminal::Done,
                r.stop_reason.as_ref().is_some_and(|s| s.is_truncated()),
            ),
            crate::turn_outcome::Terminal::NeedsInput,
            "a truncated reply is never Done"
        );
        // And a normal end_turn still is a normal stop.
        let done = parse_message(r#"{"content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"}"#)
            .expect("parses");
        assert_eq!(done.stop_reason, Some(crate::provider::StopReason::Stop));
    }

    #[test]
    fn http_errors_name_the_real_cause() {
        let e = http_error("https://api.anthropic.com", 401, "{\"error\":\"bad key\"}").to_string();
        assert!(e.contains("401"));
        assert!(e.contains("x-api-key"));
    }

    fn count_cache_markers(v: &Value) -> usize {
        match v {
            Value::Object(o) => {
                let here = usize::from(o.contains_key("cache_control"));
                here + o.values().map(count_cache_markers).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(count_cache_markers).sum(),
            _ => 0,
        }
    }

    /// The API rejects a fifth marker with HTTP 400, so the budget is a hard
    /// contract: tools + system + two tail messages == 4, never more.
    #[test]
    fn cache_breakpoints_cover_head_and_tail_within_the_limit() {
        let p = provider();
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        };
        let req = ChatRequest {
            model: "claude".into(),
            messages: vec![
                ChatMessage::system("rules"),
                ChatMessage::user("one"),
                ChatMessage::assistant("two"),
                ChatMessage::user("three"),
                ChatMessage::assistant("four"),
                ChatMessage::user("five"),
            ],
            tools: vec![tool],
            max_tokens: Some(1024),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = p.build_body(&req, true);
        assert_eq!(count_cache_markers(&body), 4, "exactly four breakpoints: {body}");
        assert_eq!(body["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"], "ephemeral");
        let msgs = body["messages"].as_array().unwrap();
        // The tail two — not the head — carry the conversation breakpoints.
        assert!(msgs[msgs.len() - 1]["content"][0]["cache_control"].is_object());
        assert!(msgs[msgs.len() - 2]["content"][0]["cache_control"].is_object());
        assert!(msgs[0]["content"][0]["cache_control"].is_null());
    }

    /// Thinking blocks cannot carry `cache_control`; the tail marker must skip
    /// them instead of producing a request the API rejects.
    #[test]
    fn cache_breakpoint_never_lands_on_a_thinking_block() {
        let mut msgs = vec![json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "sig"},
                {"type": "text", "text": "done"}
            ]
        })];
        mark_tail_breakpoints(&mut msgs);
        assert!(msgs[0]["content"][0].get("cache_control").is_none());
        assert_eq!(msgs[0]["content"][1]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn usage_parses_prompt_cache_counters() {
        let resp = parse_message(
            r#"{"content":[{"type":"text","text":"ok"}],
                "usage":{"input_tokens":12,"output_tokens":3,
                         "cache_read_input_tokens":900,
                         "cache_creation_input_tokens":40}}"#,
        )
        .unwrap();
        let u = resp.usage.unwrap();
        assert_eq!(u.cache_read_tokens, 900);
        assert_eq!(u.cache_creation_tokens, 40);
        assert!(u.cache_hit());
        // The TOTAL input is what the context budget must see: 12 uncached +
        // 900 read + 40 written.
        assert_eq!(u.prompt_tokens, 952, "cached tokens must be counted as input");
    }

    #[test]
    fn stream_usage_carries_prompt_cache_counters() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        for line in [
            r#"data: {"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0,"cache_read_input_tokens":800,"cache_creation_input_tokens":0}}}"#,
            r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
            r#"data: {"type":"message_stop"}"#,
        ] {
            out.extend(acc.push_line(line));
        }
        out.extend(acc.finish());
        let u = out.iter().find_map(|c| c.usage).expect("usage chunk");
        assert_eq!(u.cache_read_tokens, 800);
        assert_eq!(u.cache_creation_tokens, 0);
    }

    fn reasoning_request(max_tokens: u32) -> ChatRequest {
        ChatRequest {
            model: "claude".into(),
            messages: vec![ChatMessage::system("rules"), ChatMessage::user("think")],
            tools: Vec::new(),
            max_tokens: Some(max_tokens),
            temperature: Some(0.3),
            reasoning: true,
            reasoning_effort: None,
            vision: Vec::new(),
        }
    }

    /// Budget arithmetic is a hard API contract: `max_tokens` must stay larger
    /// than `budget_tokens`, and the budget floor is 1024.
    #[test]
    fn thinking_is_requested_only_when_the_budget_fits() {
        let p = provider();
        let mut req = reasoning_request(8_192);
        let body = p.build_body(&req, true);
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 4_096);
        assert!(
            body.get("temperature").is_none(),
            "temperature must be omitted while thinking is on, got {body}"
        );

        req.max_tokens = Some(1_024);
        let body = p.build_body(&req, true);
        assert!(body.get("thinking").is_none(), "no room for a 1024-token budget: {body}");

        req.max_tokens = Some(8_192);
        req.reasoning = false;
        let body = p.build_body(&req, true);
        assert!(body.get("thinking").is_none());
        assert_eq!(body["temperature"], json!(0.3), "temperature returns when thinking is off");
    }

    /// v4.4.0: effort selects the budget bucket and, on Claude 4.5+, the
    /// output_config.effort parameter; older Claude models only get the budget.
    #[test]
    fn effort_reaches_budget_and_supported_output_config() {
        let new_model = || {
            AnthropicProvider::new(
                "p".into(),
                "https://api.anthropic.com/v1".into(),
                Some("sk-test".into()),
                "claude-opus-4-5-20251101".into(),
                60,
                0,
            )
            .unwrap()
        };
        let p = new_model();
        let mut req = reasoning_request(65_536);
        req.reasoning_effort = Some(crate::config::ReasoningEffort::High);
        let body = p.build_body(&req, true);
        assert_eq!(body["thinking"]["budget_tokens"], 16_384);
        assert_eq!(body["output_config"]["effort"], "high");
        req.reasoning_effort = Some(crate::config::ReasoningEffort::Max);
        let body = p.build_body(&req, true);
        assert_eq!(body["thinking"]["budget_tokens"], 31_984);
        assert_eq!(body["output_config"]["effort"], "high");
        req.reasoning_effort = Some(crate::config::ReasoningEffort::Low);
        let body = p.build_body(&req, true);
        assert_eq!(body["thinking"]["budget_tokens"], 1_024);
        assert_eq!(body["output_config"]["effort"], "low");
        // Older Claude: the budget follows effort, no output_config object.
        let old = provider();
        let mut old_req = reasoning_request(65_536);
        old_req.reasoning_effort = Some(crate::config::ReasoningEffort::High);
        let body = old.build_body(&old_req, true);
        assert_eq!(body["thinking"]["budget_tokens"], 16_384);
        assert!(body.get("output_config").is_none(), "old models reject output_config: {body}");
    }

    /// The non-streaming fallback cannot capture a signature, so it must never
    /// ask for thinking — a thinking turn whose blocks are dropped poisons the
    /// next request of the tool loop.
    #[test]
    fn non_streaming_never_requests_thinking() {
        let p = provider();
        let body = p.build_body_opts(&reasoning_request(8_192), false, false);
        assert!(body.get("thinking").is_none(), "got {body}");
    }

    fn assistant_with_thinking(content: &str, calls: Vec<ModelToolCall>, blocks: Vec<ThinkingBlock>) -> ChatMessage {
        ChatMessage::assistant_with_tools(content, calls).with_thinking_blocks(blocks)
    }

    #[test]
    fn assistant_thinking_blocks_are_replayed_before_text_and_tools() {
        let p = provider();
        let block = ThinkingBlock { thinking: "step 1".into(), signature: "sig-1".into(), redacted: None };
        let req = ChatRequest {
            model: "claude".into(),
            messages: vec![
                ChatMessage::system("rules"),
                ChatMessage::user("go"),
                assistant_with_thinking(
                    "working",
                    vec![ModelToolCall { id: "t1".into(), name: "read_file".into(), arguments: json!({"path":"a"}), signature: None }],
                    vec![block],
                ),
                ChatMessage::tool("t1", "read_file", "ok"),
            ],
            tools: Vec::new(),
            max_tokens: Some(4_096),
            temperature: None,
            reasoning: true,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = p.build_body(&req, true);
        let msgs = body["messages"].as_array().unwrap();
        let assistant = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
        assert_eq!(assistant["content"][0]["type"], "thinking");
        assert_eq!(assistant["content"][0]["thinking"], "step 1");
        assert_eq!(assistant["content"][0]["signature"], "sig-1");
        assert_eq!(assistant["content"][1]["type"], "text");
        assert_eq!(assistant["content"][2]["type"], "tool_use");
    }

    #[test]
    fn redacted_thinking_round_trips_as_an_opaque_block() {
        let p = provider();
        let block = ThinkingBlock { redacted: Some("opaque-payload".into()), ..Default::default() };
        let req = ChatRequest {
            model: "claude".into(),
            messages: vec![
                ChatMessage::user("go"),
                assistant_with_thinking("", vec![], vec![block]),
                ChatMessage::user("next"),
            ],
            tools: Vec::new(),
            max_tokens: Some(4_096),
            temperature: None,
            reasoning: true,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = p.build_body(&req, true);
        let msgs = body["messages"].as_array().unwrap();
        let assistant = msgs.iter().find(|m| m["role"] == "assistant").unwrap();
        assert_eq!(assistant["content"][0]["type"], "redacted_thinking");
        assert_eq!(assistant["content"][0]["data"], "opaque-payload");
    }

    /// Old signed blocks are context weight, not correctness: the API only
    /// needs the turn being continued. Keeping every block would re-bill large
    /// thinking traces on every request.
    #[test]
    fn only_the_last_two_assistant_turns_replay_their_blocks() {
        let p = provider();
        let mk = |sig: &str| ThinkingBlock { thinking: format!("t-{sig}"), signature: sig.into(), redacted: None };
        let req = ChatRequest {
            model: "claude".into(),
            messages: vec![
                ChatMessage::user("q1"),
                assistant_with_thinking("a1", vec![], vec![mk("s1")]),
                ChatMessage::user("q2"),
                assistant_with_thinking("a2", vec![], vec![mk("s2")]),
                ChatMessage::user("q3"),
                assistant_with_thinking("a3", vec![], vec![mk("s3")]),
                ChatMessage::user("q4"),
            ],
            tools: Vec::new(),
            max_tokens: Some(4_096),
            temperature: None,
            reasoning: true,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = p.build_body(&req, true);
        let assistants: Vec<&Value> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "assistant")
            .collect();
        assert!(!assistants[0]["content"].as_array().unwrap().iter().any(|b| b["type"] == "thinking"));
        assert!(assistants[1]["content"][0]["type"] == "thinking");
        assert!(assistants[2]["content"][0]["type"] == "thinking");
    }

    /// The signature arrives as its own delta stream; a block is only legal
    /// once both halves have been joined.
    #[test]
    fn stream_joins_thinking_deltas_with_their_signature() {
        let mut acc = AnthropicStream::default();
        let mut out = Vec::new();
        for line in [
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"first "}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"second"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-a"}}"#,
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig-b"}}"#,
            r#"data: {"type":"content_block_stop","index":0}"#,
        ] {
            out.extend(acc.push_line(line));
        }
        let block = out
            .iter()
            .find_map(|c| c.thinking.clone())
            .expect("a thinking block must be emitted");
        assert_eq!(block.thinking, "first second");
        assert_eq!(block.signature, "sig-asig-b");
        // The visible reasoning stream is still emitted for the UI.
        assert!(out.iter().any(|c| c.reflection.as_deref() == Some("first ")));
    }

    // ----- v1.0.132: early "arguments are being generated" signal ------------

    #[test]
    fn preparing_announces_tool_use_then_growing_input_bytes() {
        let mut s = AnthropicStream::default();
        // The tool_use block start carries id + name and NO arguments yet.
        let first = s.push_line(
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_9","name":"write_file"}}"#,
        );
        let prep: Vec<_> = first.iter().flat_map(|c| c.preparing.clone()).collect();
        assert_eq!(prep.len(), 1, "tool_use start must announce the call: {first:?}");
        assert_eq!(prep[0].name, "write_file");
        assert_eq!(prep[0].id.as_deref(), Some("toolu_9"));
        assert_eq!(prep[0].args_bytes, 0);

        // 5KB of input_json_delta crosses the 4KB threshold.
        // v3.0.10 (core hunt III): the three fragments below used to be
        // "y" * 5000 + "}", which is not JSON at all — the fixture only passed
        // because a broken payload was silently replaced by {}. The assertions
        // are unchanged; only the bytes the provider would really send are used
        // (same fixture repair as the openai preparing test in v3.0.6).
        let big = "y".repeat(5000);
        let line = format!(
            r#"data: {{"type":"content_block_delta","index":1,"delta":{{"type":"input_json_delta","partial_json":"{{\"content\":\"{big}"}}}}"#
        );
        let second = s.push_line(&line);
        let prep2: Vec<_> = second.iter().flat_map(|c| c.preparing.clone()).collect();
        assert_eq!(prep2.len(), 1, "4KB of arguments must emit an update: {second:?}");
        assert!(prep2[0].args_bytes >= 5000, "byte count must grow: {prep2:?}");

        // A tiny delta immediately after is coalesced and closes the JSON.
        let third = s.push_line(
            r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"}"}}"#,
        );
        assert!(
            third.iter().all(|c| c.preparing.is_empty()),
            "small increments must be throttled: {third:?}"
        );

        // The complete call still arrives once, at content_block_stop.
        let stop = s.push_line(
            r#"data: {"type":"content_block_stop","index":1}"#,
        );
        assert_eq!(
            stop.iter().filter(|c| !c.tool_calls.is_empty()).count(),
            1,
            "the preparing signal must not duplicate the complete call: {stop:?}"
        );
    }

    #[test]
    fn text_only_anthropic_stream_never_announces_a_preparing_call() {
        let mut s = AnthropicStream::default();
        let out = s.push_line(
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}"#,
        );
        assert!(
            out.iter().all(|c| c.preparing.is_empty()),
            "no tool_use block, no skeleton: {out:?}"
        );
    }


    #[test]
    fn wire_tools_serialize_four_element_description_and_compact_schema() {
        let reg = crate::tool::ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        let tools: Vec<ToolSpec> = crate::agent::CORE_WIRE_TOOLS
            .iter()
            .map(|n| reg.spec(n).unwrap())
            .collect();
        let req = ChatRequest {
            model: "model-test".into(),
            messages: vec![ChatMessage::user("hi")],
            tools,
            max_tokens: None,
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = provider().build_body(&req, true);
        let arr = body["tools"].as_array().expect("tools array");
        assert_eq!(arr.len(), crate::agent::CORE_WIRE_TOOLS.len());
        for item in arr {
            let name = item["name"].as_str().unwrap();
            let spec = reg.spec(name).unwrap();
            assert_eq!(item["description"].as_str().unwrap(), crate::tool_docs::wire_summary(name, &spec.description));
            assert_eq!(item["description"].as_str().unwrap(), spec.description.trim(), "full four-element text on wire");
            assert_eq!(item["input_schema"], crate::providers::sanitize_schema(&crate::tool_docs::compact_schema(&spec.parameters)));
        }
    }
}
