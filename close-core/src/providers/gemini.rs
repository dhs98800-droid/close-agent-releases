//! Google Gemini native provider (`generativelanguage.googleapis.com`).
//!
//! Gemini's native wire is `contents[]` + `parts[]`, not OpenAI `messages[]`.
//! Tool calls are `functionCall` parts and tool results are
//! `functionResponse` parts in a `user` turn — a shape no OpenAI-compatible
//! client can express. This provider translates both directions, including
//! `inlineData` images and `usageMetadata` accounting.

use std::time::Duration;

use anyhow::{anyhow, bail};
use serde_json::{json, Value};

use crate::openai_provider::{spawn_abortable_stream_with_headers, ChannelReader, ReadIdleError, StreamOpenError};
use crate::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, Role, StreamChunk, TokenUsage,
};

use super::{finish_reason, gemini_root, retryable_status, sanitize_schema, SseLines};

pub struct GeminiProvider {
    id: String,
    model: String,
    root: String,
    api_key: Option<String>,
    client: reqwest::blocking::Client,
    max_retries: u32,
    extra_headers: Vec<(String, String)>,
}

/// v4.4.0: native Gemini thinkingConfig for the requested effort.
///
/// Gemini 3 replaced the token budget with thinkingLevel (low|high); Gemini
/// 2.5 keeps thinkingBudget (1k/8k/24k ladder). Nothing is sent when reasoning
/// is off so models that default to thinking keep their default and other
/// callers see the same body as before.
pub fn gemini_thinking_config(model: &str, req: &ChatRequest) -> Option<Value> {
    if !req.reasoning {
        return None;
    }
    let m = model.to_lowercase();
    if m.contains("gemini-3") || m.contains("gemini3") {
        let level = match req.reasoning_effort {
            Some(crate::config::ReasoningEffort::Low) => "low",
            _ => "high",
        };
        return Some(json!({"thinkingLevel": level, "includeThoughts": true}));
    }
    let budget: u32 = match req.reasoning_effort {
        Some(crate::config::ReasoningEffort::Low) => 1_024,
        Some(crate::config::ReasoningEffort::Medium) | None => 8_192,
        Some(crate::config::ReasoningEffort::High) | Some(crate::config::ReasoningEffort::Max) => {
            24_576
        }
    };
    Some(json!({"thinkingBudget": budget, "includeThoughts": true}))
}

impl GeminiProvider {
    pub fn new(
        id: String,
        base_url: String,
        api_key: Option<String>,
        model: String,
        timeout_secs: u64,
        max_retries: u32,
    ) -> anyhow::Result<Self> {
        let client = crate::net::blocking_builder_for("provider:gemini", &base_url)
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(timeout_secs.max(1800)))
            .build()?;
        // Accept both "models/gemini-2.5-pro" and the bare id.
        let model = model.trim().trim_start_matches("models/").to_string();
        Ok(Self {
            id,
            model,
            root: gemini_root(&base_url),
            api_key,
            client,
            max_retries,
            extra_headers: Vec::new(),
        })
    }

    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    fn endpoint(&self, stream: bool) -> String {
        let method = if stream { "streamGenerateContent" } else { "generateContent" };
        let suffix = if stream { "?alt=sse" } else { "" };
        format!("{}/models/{}:{}{}", self.root, encode_model(&self.model), method, suffix)
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut h = vec![("accept".to_string(), "text/event-stream".to_string())];
        if let Some(key) = &self.api_key {
            h.push(("x-goog-api-key".to_string(), key.clone()));
        }
        for (name, value) in &self.extra_headers {
            if !h.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                h.push((name.clone(), value.clone()));
            }
        }
        h
    }

    fn build_body(&self, req: &ChatRequest) -> Value {
        let system = req
            .messages
            .iter()
            .filter(|m| m.role == Role::System)
            .map(|m| m.content.clone())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        let last_user = req
            .messages
            .iter()
            .rposition(|m| m.role == Role::User)
            .unwrap_or(usize::MAX);

        let mut contents: Vec<Value> = Vec::new();
        for (idx, msg) in req.messages.iter().enumerate() {
            match msg.role {
                Role::System => {}
                Role::User => {
                    let mut parts: Vec<Value> = Vec::new();
                    if !msg.content.trim().is_empty() {
                        parts.push(json!({"text": msg.content}));
                    }
                    if idx == last_user {
                        for (image_index, img) in req.vision.iter().enumerate() {
                            if img.offloaded {
                                let label = if crate::provider::mime_is_image(&img.mime) || img.mime.is_empty() {
                                    format!("image #{} ({})", image_index + 1, img.mime)
                                } else {
                                    format!("attachment #{} ({})", image_index + 1, img.mime)
                                };
                                parts.push(json!({
                                    "text": crate::token_meter::offloaded_image_text(&label)
                                }));
                                continue;
                            }
                            // Gemini inlineData is provider-native for images,
                            // audio and video alike (v4.0.2).
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": if img.mime.is_empty() { "image/png" } else { img.mime.as_str() },
                                    "data": img.base64,
                                }
                            }));
                        }
                    }
                    if parts.is_empty() {
                        parts.push(json!({"text": "(empty)"}));
                    }
                    append_content(&mut contents, "user", parts, false);
                }
                Role::Assistant => {
                    let mut parts: Vec<Value> = Vec::new();
                    if !msg.content.trim().is_empty() {
                        parts.push(json!({"text": msg.content}));
                    }
                    for call in &msg.tool_calls {
                        let mut part = json!({
                            "functionCall": {
                                "name": call.name,
                                "args": call.arguments,
                            }
                        });
                        // Gemini 3 requires the opaque signature to travel with
                        // the functionCall on every later turn.
                        if let Some(sig) = &call.signature {
                            part["thoughtSignature"] = json!(sig);
                        }
                        parts.push(part);
                    }
                    if !parts.is_empty() {
                        contents.push(json!({"role": "model", "parts": parts}));
                    }
                }
                Role::Tool => {
                    // Gemini matches the response by NAME, not by call id.
                    let name = msg.name.clone().unwrap_or_default();
                    let part = json!({
                        "functionResponse": {
                            "name": name,
                            "response": { "result": msg.content },
                        }
                    });
                    append_content(&mut contents, "user", vec![part], true);
                }
            }
        }

        let mut body = json!({ "contents": contents });
        if !system.is_empty() {
            body["systemInstruction"] = json!({"parts": [{"text": system}]});
        }
        if !req.tools.is_empty() {
            let decls: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": crate::tool_docs::wire_summary(&t.name, &t.description),
                        "parameters": sanitize_schema(&crate::tool_docs::compact_schema(&t.parameters)),
                    })
                })
                .collect();
            body["tools"] = json!([{ "functionDeclarations": decls }]);
        }
        let mut gen = serde_json::Map::new();
        if let Some(t) = req.temperature {
            gen.insert("temperature".into(), json!(t.clamp(0.0, 2.0)));
        }
        if let Some(m) = req.max_tokens {
            gen.insert("maxOutputTokens".into(), json!(m));
        }
        if let Some(thinking) = gemini_thinking_config(&self.model, &req) {
            gen.insert("thinkingConfig".into(), thinking);
        }
        if !gen.is_empty() {
            body["generationConfig"] = Value::Object(gen);
        }
        body
    }

    fn send_once(&self, body: &Value, stream: bool) -> anyhow::Result<reqwest::blocking::Response> {
        let mut rb = self.client.post(self.endpoint(stream)).json(body);
        for (name, value) in self.headers() {
            rb = rb.header(name.as_str(), value.as_str());
        }
        rb.send().map_err(|e| anyhow!("cannot reach Gemini ({}): {e}", self.root))
    }

    fn chat_impl(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        if crate::process_registry::is_cancel_requested_here() {
            bail!("cancelled by user (Stop)");
        }
        let body = self.build_body(&req);
        let mut attempt = 0u32;
        loop {
            let resp = self.send_once(&body, false)?;
            let status = resp.status();
            let text = resp.text().unwrap_or_default();
            if status.is_success() {
                return parse_generate(&text);
            }
            if attempt < self.max_retries && retryable_status(status.as_u16()) {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(400 * attempt as u64));
                continue;
            }
            // R24-C: the same evidence the OpenAI-compatible line captures.
            crate::openai_provider::capture_http_evidence(
                "gemini",
                &self.root,
                status.as_u16(),
                &text,
                &req,
            );
            return Err(http_error(status.as_u16(), &text));
        }
    }
}

/// Replay a non-streaming generateContent answer as stream chunks, carrying
/// its stop reason as a finish chunk (P1-21: the degraded stream-open branches
/// dropped it, hiding MAX_TOKENS/SAFETY truncation from the agent loop).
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

impl ModelProvider for GeminiProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn wire_name(&self) -> &'static str {
        "gemini"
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
        let body = self.build_body(&req);
        let (open_tx, open_rx) = std::sync::mpsc::channel();
        let rx = spawn_abortable_stream_with_headers(
            self.endpoint(true),
            body,
            self.headers(),
            600,
            open_tx,
        );
        match open_rx.recv_timeout(Duration::from_secs(60)) {
            Ok(Ok(())) => {}
            Ok(Err(StreamOpenError::Transport(msg))) => {
                tracing::warn!(error = %msg, "Gemini stream open failed; falling back to generateContent");
                let resp = self.chat_impl(req)?;
                emit_degraded_response(resp, on_chunk);
                return Ok(());
            }
            Ok(Err(StreamOpenError::Http(status, body))) => {
                // v3.0.6 (P2): same rule as the Anthropic path -- a transient
                // status on the stream OPEN goes through chat(), which retries.
                if crate::providers::retryable_status(status) {
                    tracing::warn!(status, "Gemini stream open: transient status; degrading to chat()");
                    let resp = self.chat_impl(req)?;
                    emit_degraded_response(resp, on_chunk);
                    return Ok(());
                }
                return Err(http_error(status, &body));
            }
            Err(_) => return Err(anyhow!("Gemini stream open timed out")),
        }

        let mut reader = ChannelReader::from_receiver(rx);
        let mut lines = SseLines::new();
        let mut acc = GeminiStream::default();
        loop {
            match reader.read_idle(Duration::from_millis(250)) {
                Ok(Some(bytes)) => {
                    lines.push(&bytes, |line| {
                        for chunk in acc.push_line(line) {
                            on_chunk(&chunk);
                        }
                    });
                    if let Some(e) = acc.error.take() {
                        return Err(anyhow!("Gemini stream error: {e}"));
                    }
                }
                Ok(None) => break,
                Err(ReadIdleError::Idle) => {
                    if crate::process_registry::is_cancel_requested_here() {
                        break;
                    }
                }
                Err(ReadIdleError::Io(e)) => return Err(anyhow!("Gemini stream error: {e}")),
            }
        }
        lines.flush(|line| {
            for chunk in acc.push_line(line) {
                on_chunk(&chunk);
            }
        });
        if let Some(e) = acc.error.take() {
            return Err(anyhow!("Gemini stream error: {e}"));
        }
        for chunk in acc.finish() {
            on_chunk(&chunk);
        }
        Ok(())
    }
}

/// Two adjacent turns with the same role are folded into one `contents` entry.
/// `merge_tool_results` additionally allows many functionResponse parts to share
/// a user turn — Gemini rejects a functionResponse without its call otherwise.
fn append_content(contents: &mut Vec<Value>, role: &str, parts: Vec<Value>, merge_tool_results: bool) {
    if let Some(last) = contents.last_mut() {
        let same_role = last.get("role").and_then(|r| r.as_str()) == Some(role);
        let is_tool_turn = last
            .get("parts")
            .and_then(|p| p.as_array())
            .map(|arr| arr.iter().any(|x| x.get("functionResponse").is_some()))
            .unwrap_or(false);
        if same_role && (merge_tool_results || is_tool_turn) {
            if let Some(arr) = last.get_mut("parts").and_then(|p| p.as_array_mut()) {
                arr.extend(parts);
                return;
            }
        }
    }
    contents.push(json!({"role": role, "parts": parts}));
}

fn encode_model(model: &str) -> String {
    let mut out = String::with_capacity(model.len());
    for ch in model.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(ch),
            other => {
                let mut buf = [0u8; 4];
                for byte in other.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    out
}

fn stop_reason(raw: Option<&str>) -> Option<String> {
    finish_reason(match raw {
        Some("STOP") => Some("stop"),
        Some("MAX_TOKENS") => Some("max_tokens"),
        Some("SAFETY") | Some("RECITATION") | Some("BLOCKLIST") | Some("PROHIBITED_CONTENT") => {
            Some("content_filter")
        }
        Some(other) => Some(other),
        None => None,
    })
}

fn parse_usage(v: &Value) -> Option<TokenUsage> {
    let u = v.get("usageMetadata")?;
    Some(TokenUsage {
        prompt_tokens: u.get("promptTokenCount").and_then(|x| x.as_u64()).unwrap_or(0),
        completion_tokens: u.get("candidatesTokenCount").and_then(|x| x.as_u64()).unwrap_or(0),
        // v1.1.22: Gemini's IMPLICIT cache reports the cached slice as
        // cachedContentTokenCount on every response (2.5+). Leaving it 0 made a
        // 98%-cached turn look like a cold prompt, and the footer had no hit
        // rate to show. Explicit caches (cachedContents) use the same field.
        cache_read_tokens: u
            .get("cachedContentTokenCount")
            .or_else(|| u.get("cached_content_token_count"))
            .and_then(|x| x.as_u64())
            .unwrap_or(0),
        cache_creation_tokens: 0,
    })
}

fn parse_generate(text: &str) -> anyhow::Result<ChatResponse> {
    let v: Value = serde_json::from_str(text)
        .map_err(|e| anyhow!("could not parse Gemini response: {e}"))?;
    if let Some(err) = v.get("error") {
        bail!(
            "Gemini error: {}",
            err.get("message").and_then(|m| m.as_str()).unwrap_or("unknown")
        );
    }
    // v3.0 R11-C: `{"candidates":[]}` used to return `Ok` with empty content, so
    // an upstream failure was presented to the user as the model saying
    // nothing. OpenAI-compatible wires answer the same payload with
    // `Err("Empty chat response")`; the two must agree, and the message must
    // say WHICH failure this is (not a timeout, not auth).
    let candidates = v.get("candidates").and_then(|c| c.as_array());
    match candidates {
        Some(c) if !c.is_empty() => {}
        // Same wording the OpenAI-compatible wire uses, so one error string
        // describes one failure class across vendors.
        Some(_) | None => return Err(super::empty_response_error()),
    }
    let mut content = String::new();
    let mut calls = Vec::new();
    let parts = v
        .pointer("/candidates/0/content/parts")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    for part in parts {
        if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
            content.push_str(t);
        }
        if let Some(fc) = part.get("functionCall") {
            let name = fc.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
            if !name.trim().is_empty() {
                let signature = part
                    .get("thoughtSignature")
                    .or_else(|| fc.get("thoughtSignature"))
                    .and_then(|s| s.as_str())
                    .map(|s| s.to_string());
                calls.push(ModelToolCall {
                    id: format!("gemini_call_{}", calls.len()),
                    name,
                    arguments: fc.get("args").cloned().unwrap_or(json!({})),
                    signature,
                });
            }
        }
    }
    // v3.0 R11-A: `finishReason` was read on the stream and thrown away here.
    // MAX_TOKENS now reaches the turn as `StopReason::Length`.
    let stop_reason = v
        .pointer("/candidates/0/finishReason")
        .and_then(|r| r.as_str())
        .map(|raw| {
            crate::provider::normalize_stop_reason(stop_reason(Some(raw)).as_deref())
        });
    Ok(ChatResponse {
        content,
        tool_calls: calls,
        usage: parse_usage(&v),
        stop_reason,
    })
}

#[derive(Default)]
struct GeminiStream {
    tool_index: usize,
    usage: Option<TokenUsage>,
    stop: Option<String>,
    finish_emitted: bool,
    pending: String,
    /// A stream-level error event. Must surface as an error, not as a
    /// `truncated:` finish reason the agent treats as a normal stop.
    error: Option<String>,
    /// v1.0.132: per-call throttle for the EARLY `preparing` chunks. Google
    /// sends a `functionCall` part whole, so the skeleton is announced right
    /// before the complete call and is taken over by it on the next tick.
    prep: std::collections::BTreeMap<usize, crate::provider::PreparingThrottle>,
}

impl GeminiStream {
    fn push_line(&mut self, line: &str) -> Vec<StreamChunk> {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with("data:") {
            return Vec::new();
        }
        let payload = trimmed.trim_start_matches("data:").trim();
        if payload.is_empty() || payload == "[DONE]" {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            self.pending.push_str(payload);
            if let Ok(joined) = serde_json::from_str::<Value>(&self.pending) {
                self.pending.clear();
                return self.handle(&joined);
            }
            return Vec::new();
        };
        self.handle(&v)
    }

    fn handle(&mut self, v: &Value) -> Vec<StreamChunk> {
        let mut chunks = Vec::new();
        if let Some(err) = v.get("error") {
            self.error = Some(
                err.get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error")
                    .to_string(),
            );
            return chunks;
        }
        if let Some(u) = parse_usage(v) {
            self.usage = Some(u);
        }
        if let Some(reason) = v.pointer("/candidates/0/finishReason").and_then(|r| r.as_str()) {
            self.stop = stop_reason(Some(reason));
        }
        let parts = v
            .pointer("/candidates/0/content/parts")
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default();
        for part in parts {
            if part.get("thought").and_then(|t| t.as_bool()).unwrap_or(false) {
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    if !t.is_empty() {
                        chunks.push(StreamChunk::reflection(t));
                    }
                }
                continue;
            }
            if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                if !t.is_empty() {
                    chunks.push(StreamChunk::text(t));
                }
            }
            if let Some(fc) = part.get("functionCall") {
                let name = fc.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                if !name.trim().is_empty() {
                    let signature = part
                        .get("thoughtSignature")
                        .or_else(|| fc.get("thoughtSignature"))
                        .and_then(|s| s.as_str())
                        .map(|s| s.to_string());
                    let args_value = fc.get("args").cloned().unwrap_or(json!({}));
                    let index = self.tool_index;
                    // v1.0.132: announce name + generated argument bytes BEFORE
                    // the complete call, so the UI can show the skeleton card
                    // even when the call itself is all that ever arrives.
                    let args_bytes = args_value.to_string().len();
                    let now = std::time::Instant::now();
                    let throttle = self.prep.entry(index).or_default();
                    if throttle.should_emit(args_bytes, now) {
                        chunks.push(StreamChunk::preparing_calls(vec![
                            crate::provider::PreparingCall {
                                index,
                                id: Some(format!("gemini_call_{index}")),
                                name: name.clone(),
                                args_bytes,
                            },
                        ]));
                    }
                    chunks.push(StreamChunk::tool(vec![ModelToolCall {
                        id: format!("gemini_call_{}", index),
                        name,
                        arguments: args_value,
                        signature,
                    }]));
                    self.tool_index += 1;
                }
            }
        }
        chunks
    }

    fn finish(&mut self) -> Vec<StreamChunk> {
        let mut chunks = Vec::new();
        if let Some(u) = self.usage.take() {
            chunks.push(StreamChunk::usage(Some(u)));
        }
        if !self.finish_emitted {
            self.finish_emitted = true;
            if let Some(stop) = self.stop.take() {
                chunks.push(StreamChunk::finish(stop));
            }
        }
        chunks
    }
}

fn http_error(status: u16, body: &str) -> anyhow::Error {
    let snippet: String = body.trim().chars().take(500).collect();
    let hint = match status {
        // Google returns 400 (not 401) for an invalid API key. The old hint
        // blamed the model id/schema and sent users down the wrong path.
        400 => " (Gemini uses 400 for an invalid key, an unknown model id and a bad tool schema; check all three)",
        401 | 403 => " (check the API key; Gemini expects x-goog-api-key)",
        404 => " (check the base URL and model id)",
        429 => " (rate limited / quota exhausted; retry later)",
        _ => "",
    };
    anyhow!("Gemini HTTP {status}{hint}: {snippet}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::ChatMessage;
    use crate::tool::ToolSpec;

    fn provider() -> GeminiProvider {
        GeminiProvider::new(
            "g".into(),
            "https://generativelanguage.googleapis.com/v1beta".into(),
            Some("key".into()),
            "models/gemini-2.5-pro".into(),
            60,
            0,
        )
        .unwrap()
    }

    #[test]
    fn model_prefix_is_stripped_and_endpoint_is_native() {
        let p = provider();
        assert_eq!(p.model, "gemini-2.5-pro");
        assert_eq!(
            p.endpoint(true),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
    }

    #[test]
    fn body_maps_tools_tool_results_and_system_instruction() {
        let p = provider();
        let tool = ToolSpec {
            name: "read_file".into(),
            description: "read".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
        };
        let req = ChatRequest {
            model: "gemini".into(),
            messages: vec![
                ChatMessage::system("be terse"),
                ChatMessage::user("look"),
                ChatMessage::assistant_with_tools("", vec![ModelToolCall {
                    id: "gemini_call_0".into(),
                    name: "read_file".into(),
                    arguments: json!({"path":"a.txt"}),
                    signature: None,
                }]),
                ChatMessage::tool("gemini_call_0", "read_file", "hello"),
            ],
            tools: vec![tool],
            max_tokens: Some(1024),
            temperature: Some(0.4),
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let body = p.build_body(&req);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "be terse");
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][0]["functionCall"]["name"], "read_file");
        assert_eq!(contents[2]["parts"][0]["functionResponse"]["name"], "read_file");
        assert_eq!(body["tools"][0]["functionDeclarations"][0]["name"], "read_file");
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 1024);
    }

    /// v4.4.0: reasoning effort reaches the native Gemini wire — thinkingLevel
    /// on Gemini 3, thinkingBudget on Gemini 2.5 — and reasoning off sends no
    /// thinkingConfig at all.
    #[test]
    fn reasoning_effort_maps_to_native_thinking_config() {
        let req_for = |reasoning: bool, effort: Option<crate::config::ReasoningEffort>| ChatRequest {
            model: "m".into(),
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
            max_tokens: Some(1024),
            temperature: None,
            reasoning,
            reasoning_effort: effort,
            vision: vec![],
        };
        let g3 = GeminiProvider::new(
            "g".into(),
            "https://generativelanguage.googleapis.com/v1beta".into(),
            Some("key".into()),
            "models/gemini-3-pro".into(),
            60,
            0,
        )
        .unwrap();
        let body = g3.build_body(&req_for(true, Some(crate::config::ReasoningEffort::High)));
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingLevel"], "high");
        let body = g3.build_body(&req_for(true, Some(crate::config::ReasoningEffort::Low)));
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingLevel"], "low");
        assert!(body["generationConfig"]["thinkingConfig"].get("thinkingBudget").is_none());
        let g25 = provider();
        let body = g25.build_body(&req_for(true, Some(crate::config::ReasoningEffort::High)));
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 24_576);
        let body = g25.build_body(&req_for(true, Some(crate::config::ReasoningEffort::Low)));
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 1_024);
        let body = g25.build_body(&req_for(false, Some(crate::config::ReasoningEffort::High)));
        assert!(body["generationConfig"].get("thinkingConfig").is_none());
    }

    /// v3.0 R10-C1 (wire matrix, Gemini / error code mapping): Google answers 400 — not
    /// 401 — for a bad key, so the hint has to name all three causes rather
    /// than sending the user after the model id.
    /// v3.0 R10-C1 (wire matrix, Gemini / thinking field): Gemini 3 requires the opaque
    /// `thoughtSignature` to travel back with the functionCall on later turns.
    /// Dropping it makes the API reject the replay.
    #[test]
    fn a_tool_calls_thought_signature_is_replayed() {
        let mut call = ModelToolCall {
            id: "gemini_call_0".into(),
            name: "read_file".into(),
            arguments: json!({"path": "a"}),
            signature: Some("SIG-OPAQUE".into()),
        };
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![ChatMessage::user("go"), ChatMessage::assistant_with_tools("", vec![call.clone()])],
            tools: vec![],
            max_tokens: None,
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: vec![],
        };
        let body = provider().build_body(&req);
        let parts: Vec<serde_json::Value> = body["contents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flatten()
            .cloned()
            .collect();
        assert!(
            parts.iter().any(|p| p.get("thoughtSignature").and_then(|s| s.as_str()) == Some("SIG-OPAQUE")),
            "the signature must ride along with the call: {body}"
        );
        // Without a signature the field is simply absent (older models).
        call.signature = None;
        let req2 = ChatRequest {
            messages: vec![ChatMessage::user("go"), ChatMessage::assistant_with_tools("", vec![call])],
            ..req
        };
        let body2 = provider().build_body(&req2);
        assert!(
            !body2.to_string().contains("thoughtSignature"),
            "no signature means no field: {body2}"
        );
    }

    /// v3.0 R10-C1 (wire matrix, Gemini / multimodal content parts): an attached
    /// image must reach the wire as `inlineData` on the LAST user turn only —
    /// Gemini has no image_url, and a picture attached twice is billed twice.
    #[test]
    fn audio_and_video_reach_inline_data_with_their_mimes() {
        let req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![ChatMessage::user("listen and watch")],
            tools: vec![],
            max_tokens: Some(64),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: vec![
                crate::provider::VisionContent::audio("audio/wav", "UklGRg=="),
                crate::provider::VisionContent::video("video/mp4", "AAAA"),
            ],
        };
        let body = provider().build_body(&req);
        let inline: Vec<&serde_json::Value> = body["contents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flatten()
            .filter(|p| p.get("inlineData").is_some())
            .collect();
        assert_eq!(inline.len(), 2, "{body}");
        assert_eq!(inline[0]["inlineData"]["mimeType"], "audio/wav");
        assert_eq!(inline[0]["inlineData"]["data"], "UklGRg==");
        assert_eq!(inline[1]["inlineData"]["mimeType"], "video/mp4");
        assert_eq!(inline[1]["inlineData"]["data"], "AAAA");
    }

    #[test]
    fn vision_reaches_the_wire_as_inline_data_on_the_last_user_turn() {
        let mut req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![ChatMessage::user("what is this?"), ChatMessage::assistant("a picture"), ChatMessage::user("and this?")],
            tools: vec![],
            max_tokens: Some(64),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: vec![crate::provider::VisionContent {
                mime: "image/jpeg".into(),
                base64: "QUJD".into(),
                offloaded: false,
            }],
        };
        let body = provider().build_body(&req);
        let contents = body["contents"].as_array().expect("contents");
        let inline: Vec<&serde_json::Value> = contents
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flatten()
            .filter(|p| p.get("inlineData").is_some())
            .collect();
        assert_eq!(inline.len(), 1, "exactly one image part: {body}");
        assert_eq!(inline[0]["inlineData"]["mimeType"], "image/jpeg");
        assert_eq!(inline[0]["inlineData"]["data"], "QUJD");
        let last = contents.last().expect("a last turn");
        assert!(
            last["parts"].as_array().unwrap().iter().any(|p| p.get("inlineData").is_some()),
            "the image belongs to the LAST user turn: {body}"
        );
        // And the earlier turn stays text-only.
        assert!(contents[0]["parts"].as_array().unwrap().iter().all(|p| p.get("inlineData").is_none()));

        // A second image must not be dropped: both travel, in order.
        req.vision.push(crate::provider::VisionContent { mime: "image/png".into(), base64: "REVG".into(), offloaded: false });
        let body2 = provider().build_body(&req);
        let n = body2["contents"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["parts"].as_array())
            .flatten()
            .filter(|p| p.get("inlineData").is_some())
            .count();
        assert_eq!(n, 2, "every attached image reaches the wire: {body2}");
    }

    /// v3.0 R10-C1 (wire matrix, Gemini / thinking field): a `thought: true` part is
    /// reasoning, not answer text. It must come back as a reflection chunk so it
    /// is shown as thinking and never appended to the final answer.
    #[test]
    fn a_thought_part_is_reasoning_not_answer_text() {
        let mut acc = GeminiStream::default();
        let chunks = acc.push_line(
            r#"data: {"candidates":[{"content":{"parts":[{"text":"let me think","thought":true},{"text":"the answer"}]},"finishReason":"STOP"}]}"#,
        );
        let reflections: String = chunks.iter().filter_map(|c| c.reflection.clone()).collect();
        let text: String = chunks.iter().map(|c| c.text.clone()).collect();
        assert!(reflections.contains("let me think"), "thought text is reasoning: {chunks:?}");
        assert!(!text.contains("let me think"), "and not the answer: {chunks:?}");
        assert!(text.contains("the answer"), "{chunks:?}");
    }

    #[test]
    fn http_errors_name_the_real_cause() {
        let bad_key = http_error(400, "API key not valid").to_string();
        assert!(bad_key.contains("400"));
        assert!(
            bad_key.contains("invalid key"),
            "400 is the bad-key status on Gemini; the hint must say so: {bad_key}"
        );
        let limited = http_error(429, "quota").to_string();
        assert!(limited.contains("rate limited"), "{limited}");
        let missing = http_error(404, "").to_string();
        assert!(missing.contains("model id"), "{missing}");
    }

    /// v3.0 R10-C1 (wire matrix, Gemini / empty response and truncation): an error INSIDE the
    /// stream must become an error, never a `truncated:` stop the agent would
    /// treat as a normal finish.
    #[test]
    fn a_stream_error_event_is_an_error_not_a_truncated_stop() {
        let mut acc = GeminiStream::default();
        acc.push_line(r#"data: {"error":{"code":429,"message":"Resource has been exhausted"}}"#);
        assert!(
            acc.error.as_deref().unwrap_or("").contains("exhausted"),
            "the stream-level error must be captured: {:?}",
            acc.error
        );
    }

    #[test]
    fn sse_parses_text_function_call_usage_and_stop() {
        let mut acc = GeminiStream::default();
        let mut out = Vec::new();
        let lines = [
            r#"data: {"candidates":[{"content":{"parts":[{"text":"hi"}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"a"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":4}}"#,
        ];
        for line in lines {
            out.extend(acc.push_line(line));
        }
        out.extend(acc.finish());
        assert!(out.iter().any(|c| c.text == "hi"));
        let call = out.iter().find(|c| !c.tool_calls.is_empty()).unwrap();
        assert_eq!(call.tool_calls[0].name, "read_file");
        assert_eq!(call.tool_calls[0].arguments["path"], "a");
        assert_eq!(
            out.iter().find_map(|c| c.usage),
            Some(TokenUsage { prompt_tokens: 9, completion_tokens: 4, cache_read_tokens: 0, cache_creation_tokens: 0 })
        );
        assert!(out.iter().any(|c| c.finish_reason.as_deref() == Some("stop")));
    }

    /// v3.0 R11-A (WIRE-MATRIX §2.1): the NON-streaming `finishReason` was read
    /// on the stream and ignored here, so MAX_TOKENS looked like STOP.
    #[test]
    fn a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation() {
        let r = parse_generate(
            r#"{"candidates":[{"content":{"parts":[{"text":"half"}]},"finishReason":"MAX_TOKENS"}]}"#,
        )
        .expect("parses");
        assert_eq!(
            r.stop_reason,
            Some(crate::provider::StopReason::Length),
            "MAX_TOKENS is truncation, not a normal stop"
        );
        assert_eq!(
            crate::turn_outcome::truncation_downgrades(
                crate::turn_outcome::Terminal::Done,
                r.stop_reason.as_ref().is_some_and(|s| s.is_truncated()),
            ),
            crate::turn_outcome::Terminal::NeedsInput,
            "a truncated reply is never Done"
        );

        // A safety block is its own stop reason, not a normal finish.
        let blocked = parse_generate(
            r#"{"candidates":[{"content":{"parts":[]},"finishReason":"SAFETY"}]}"#,
        )
        .expect("parses");
        assert_eq!(
            blocked.stop_reason,
            Some(crate::provider::StopReason::ContentFilter),
            "SAFETY must not read like STOP"
        );
    }

    /// v3.0 R11-C: an empty candidates array is the OpenAI-compatible wire's
    /// "Empty chat response" case. It used to return `Ok` with empty content,
    /// which presented an upstream failure as the model saying nothing.
    #[test]
    fn an_empty_candidates_array_is_an_error_not_an_empty_answer() {
        let err = parse_generate(r#"{"candidates":[]}"#)
            .expect_err("an empty candidates array is not an answer")
            .to_string();
        let low = err.to_lowercase();
        assert!(low.contains("empty"), "{err}");
        assert!(err.contains("Empty chat response"), "{err}");
        // It must say WHICH failure class this is: neither a timeout nor auth.
        assert!(low.contains("not a timeout"), "{err}");
        assert!(low.contains("not an authentication failure"), "{err}");
    }

    #[test]
    fn finish_reasons_are_normalised_to_the_agent_vocabulary() {
        assert_eq!(stop_reason(Some("MAX_TOKENS")).as_deref(), Some("max_tokens"));
        assert_eq!(stop_reason(Some("STOP")).as_deref(), Some("stop"));
        assert_eq!(stop_reason(Some("SAFETY")).as_deref(), Some("content_filter"));
    }

    // ----- v1.0.132: early "arguments are being generated" signal ------------

    #[test]
    fn preparing_precedes_the_complete_function_call() {
        let mut s = GeminiStream::default();
        let chunks = s.push_line(
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"write_file","args":{"path":"a.html","body":"<html></html>"}}}]}}]}"#,
        );
        let prep: Vec<_> = chunks.iter().flat_map(|c| c.preparing.clone()).collect();
        assert_eq!(prep.len(), 1, "functionCall must announce the call: {chunks:?}");
        assert_eq!(prep[0].name, "write_file");
        assert!(prep[0].args_bytes > 0, "the generated argument bytes are known");
        let at_prep = chunks.iter().position(|c| !c.preparing.is_empty()).unwrap();
        let at_tool = chunks.iter().position(|c| !c.tool_calls.is_empty()).unwrap();
        assert!(at_prep < at_tool, "skeleton must be announced BEFORE the complete call");
        assert_eq!(chunks[at_tool].tool_calls[0].name, "write_file");
        assert_eq!(chunks[at_tool].tool_calls[0].arguments["path"], "a.html");
    }

    #[test]
    fn text_only_gemini_stream_never_announces_a_preparing_call() {
        let mut s = GeminiStream::default();
        let out = s.push_line(
            r#"data: {"candidates":[{"content":{"parts":[{"text":"just prose"}]}}]}"#,
        );
        assert!(
            out.iter().all(|c| c.preparing.is_empty()),
            "no functionCall, no skeleton: {out:?}"
        );
    }
}
