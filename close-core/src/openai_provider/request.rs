use super::*;

/// Build the wire messages for a request. When `req.vision` is non-empty, the LAST
/// user message's content becomes a multimodal array so the image is sent as
/// [{text}, {image_url: data:...}].
///
/// Every `system` message is coalesced into a SINGLE leading one. Local chat
/// templates (Qwen3 and others) raise a Jinja exception
/// ("System message must be at the beginning") if any system message is not
/// first — and we legitimately inject system notes (current-task header,
/// attachment note, compaction reminder) beyond index 0. Merging them is also
/// harmless for cloud providers.
pub(super) fn build_wire_messages(req: &ChatRequest) -> Vec<WireMessage> {
    let mut system_text = String::new();
    for m in &req.messages {
        if m.role == Role::System {
            if !system_text.is_empty() {
                system_text.push_str("\n\n");
            }
            system_text.push_str(&m.content);
        }
    }

    let mut messages: Vec<WireMessage> = Vec::with_capacity(req.messages.len() + 1);
    if !system_text.is_empty() {
        messages.push(WireMessage {
            role: "system",
            content: serde_json::Value::String(system_text),
            tool_call_id: None,
            name: None,
            tool_calls: Vec::new(),
            reasoning_content: None,
        });
    }
    messages.extend(
        req.messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| WireMessage {
                role: m.role.wire(),
                content: serde_json::Value::String(m.content.clone()),
                tool_call_id: m.tool_call_id.clone(),
                name: m.name.clone(),
                tool_calls: m
                    .tool_calls
                    .iter()
                    .map(|tc| WireToolCallOut {
                        id: tc.id.clone(),
                        kind: "function",
                        function: WireToolCallFunctionOut {
                            name: tc.name.clone(),
                            arguments: tc.arguments.to_string(),
                        },
                    })
                    .collect(),
                // Echo assistant chain-of-thought (DeepSeek thinking mode + tools).
                reasoning_content: m.reasoning_content.clone(),
            }),
    );

    // Vision: attach the image whenever the caller asked for it. There is NO
    // model-name whitelist — vision is driven purely by the user's profile /
    // settings. If a model genuinely cannot accept images the provider returns
    // the endpoint's real error, which is surfaced instead of silently dropping
    // the user's image.
    if !req.vision.is_empty() {
        if let Some(last) = messages.iter_mut().rev().find(|m| m.role == "user") {
            let text = last.content.as_str().unwrap_or("").to_string();
            // One text part, then one image part per attached picture, in the
            // order the tools produced them - a multi-image turn must deliver
            // every picture, not just the last one.
            let mut parts = vec![serde_json::json!({ "type": "text", "text": text })];
            for (index, v) in req.vision.iter().enumerate() {
                if v.offloaded {
                    // v3.1.2 image offload: an omitted occurrence becomes
                    // deterministic placeholder text instead of media bytes.
                    let label = if crate::provider::mime_is_image(&v.mime) || v.mime.is_empty() {
                        format!("image #{} ({})", index + 1, v.mime)
                    } else {
                        format!("attachment #{} ({})", index + 1, v.mime)
                    };
                    parts.push(serde_json::json!({
                        "type": "text",
                        "text": crate::token_meter::offloaded_image_text(&label),
                    }));
                    continue;
                }
                if crate::provider::mime_is_audio(&v.mime) {
                    // v4.0.2: OpenAI-compatible audio input part.
                    parts.push(serde_json::json!({
                        "type": "input_audio",
                        "input_audio": {
                            "data": v.base64,
                            "format": crate::provider::audio_format_for_mime(&v.mime),
                        }
                    }));
                    continue;
                }
                if crate::provider::mime_is_video(&v.mime) {
                    // The OpenAI chat-completions wire has no standard video
                    // content part; video must arrive as extracted images.
                    parts.push(serde_json::json!({
                        "type": "text",
                        "text": format!(
                            "[video attachment omitted: {} cannot be represented as an OpenAI-compatible chat-completions content part; extract frames as images instead.]",
                            v.mime
                        ),
                    }));
                    continue;
                }
                parts.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}", v.mime, v.base64) }
                }));
            }
            last.content = serde_json::Value::Array(parts);
        }
    }
    messages
}

/// Build the wire request (messages + tools + reasoning model swap) with the
/// given `stream` flag. Returns (effective_model, wire_request).
pub(super) fn build_wire_request(
    req: &ChatRequest,
    base_url: &str,
    stream: bool,
    thinking_wire: &str,
) -> (String, WireRequest) {
    let mut messages = build_wire_messages(req);

    let tools: Vec<WireTool> = req
        .tools
        .iter()
        .map(|t: &ToolSpec| WireTool {
            kind: "function",
            function: WireFunction {
                name: t.name.clone(),
                // v1.0.97: one-sentence summary on the wire; the full text is
                // served by `tool_help` on demand (see tool_docs::wire_summary).
                description: crate::tool_docs::wire_summary(&t.name, &t.description),
                // v1.0.97: prose trimmed, names/types/required/enum intact.
                parameters: crate::tool_docs::compact_schema(&t.parameters),
            },
        })
        .collect();

    // Deep-thinking (reasoning) handling — delegated to the standalone
    // thinking-control engine (close-core::thinking). It owns capability
    // discovery (vendor registry + heuristics), targeted per-model decision,
    // and the wire mapping. The user's explicit intensity from the GUI is
    // honored verbatim; it is only clamped when the vendor API lacks that tier.
    let effective_model = req.model.clone();
    let directive = crate::thinking::resolve_with(
        &req.model,
        base_url,
        thinking_wire,
        req.reasoning,
        req.reasoning_effort,
    );
    // v1.0.72 (audit P0-3): `budget_tokens` must stay strictly below
    // `max_tokens`. Reconcile the two before they reach the wire; `wt` is
    // updated in place and the returned cap is what we must send.
    // v1.0.122 (review P2-1): even with `enabled = false`, `apply()` still emits
    // `thinking:{type:"disabled"}`, `enable_thinking:false`, `thinking_budget:0`
    // and a Gemini `thinking_config`. Those are our knobs, not the user's — a
    // loopback endpoint must receive NONE of them, so it keeps its own defaults.
    let user_owned_endpoint = crate::endpoint::is_user_operated(base_url);
    let mut wt = if user_owned_endpoint {
        crate::thinking::WireThinking::default()
    } else {
        crate::thinking::apply(&directive)
    };
    let max_tokens_cap = crate::thinking::clamp_budgets(&mut wt, req.max_tokens);
    // v1.0.72 (audit G4): o-series / gpt-5 want `max_completion_tokens`.
    let reasoning_cap_wire = matches!(
        directive.wire,
        crate::thinking::ThinkingWire::OpenAIReasoning
            | crate::thinking::ThinkingWire::OpenAIFlexible
            | crate::thinking::ThinkingWire::OpenAIXHigh
    );
    let (max_tokens, max_completion_tokens) = if reasoning_cap_wire {
        (None, max_tokens_cap)
    } else {
        (max_tokens_cap, None)
    };
    if wt.prompt_inject {
        if let Some(last) = messages.last_mut() {
            if last.role == "user" {
                // v3.1.1 (P0-3): a user message carrying images is a Value::Array
                // of text + image_url parts. `as_str()` returned None for it and
                // the old code replaced the whole message with the prompt alone,
                // silently dropping the user's words AND every image. Prepend the
                // prompt into the text part and keep the other parts intact.
                const THINK_PROMPT: &str =
                    "Please think step by step and show your reasoning before the final answer.";
                match &mut last.content {
                    serde_json::Value::String(base) => {
                        *base = format!("{THINK_PROMPT}\n{base}");
                    }
                    serde_json::Value::Array(parts) => {
                        let mut added = false;
                        for part in parts.iter_mut() {
                            if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                                let base = part
                                    .get("text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                part["text"] =
                                    serde_json::Value::String(format!("{THINK_PROMPT}\n{base}"));
                                added = true;
                                break;
                            }
                        }
                        if !added {
                            parts.insert(
                                0,
                                serde_json::json!({ "type": "text", "text": THINK_PROMPT }),
                            );
                        }
                    }
                    other => {
                        // Unknown shape: keep whatever text is there rather than
                        // discarding the message.
                        let base = other.as_str().unwrap_or("").to_string();
                        *other = serde_json::Value::String(format!("{THINK_PROMPT}\n{base}"));
                    }
                }
            }
        }
    }
    let enable_thinking = wt.enable_thinking;
    let thinking = wt.thinking;
    let reasoning_effort = wt.reasoning_effort;
    let reasoning_split = wt.reasoning_split;
    let reasoning = wt.reasoning.clone();
    let thinking_budget = wt.thinking_budget;
    let thinking_config = wt.thinking_config.clone();

    // v4.0.4: reasoning-only OpenAI endpoints (o-series / gpt-5+) reject a
    // non-default sampling temperature; keep it off there and send it
    // everywhere else so [model].temperature is real.
    let temperature = if reasoning_cap_wire {
        None
    } else {
        req.temperature
    };
    let wire = WireRequest {
        model: effective_model.clone(),
        messages,
        tools,
        temperature,
        enable_thinking,
        thinking,
        reasoning_effort,
        reasoning_split,
        reasoning,
        thinking_budget,
        thinking_config,
        max_tokens,
        max_completion_tokens,
        stream,
        stream_options: if stream {
            Some(WireStreamOptions {
                include_usage: true,
            })
        } else {
            None
        },
        options: None,
    };
    // Opt-in diagnostic (env CLOSE_DEBUG_WIRE=1): record the EXACT outbound
    // request so reasoning/thinking problems can be root-caused against the
    // provider. Zero overhead when the env var is unset.
    if std::env::var("CLOSE_DEBUG_WIRE")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        if let Ok(json) = serde_json::to_string(&wire) {
            wire_debug_append(&format!("[REQUEST stream={stream}] {json}"));
        }
    }
    (effective_model, wire)
}

/// Append one line to `<data>/logs/wire.log` (used only when CLOSE_DEBUG_WIRE=1).
pub(crate) fn wire_debug_append(line: &str) {
    use std::io::Write;
    let dir = crate::journal::data_root().join("logs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("wire.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Parse a single (non-streaming) tool call wire entry.
/// H1: a broken arguments payload must surface as an error, never silently
/// degrade to an empty object that would execute a tool with no arguments.
pub(super) fn parse_tool_call(tc: WireToolCall) -> Result<ModelToolCall, String> {
    // v3.0.6 (P1): the doc comment above said a broken argument payload is an
    // error, and the code replaced it with `{}` and called the tool anyway --
    // `delete_file` with no path, `run_shell` with no command, or a tool whose
    // arguments were cut off mid-stream run as if the model had asked for
    // "nothing" instead of failing where the caller can retry.
    let arguments: Value = robust_json_parse(&tc.function.arguments).map_err(|e| {
        tracing::warn!(
            tool = %tc.function.name,
            raw = %tc.function.arguments.chars().take(300).collect::<String>(),
            "tool call carried malformed arguments JSON"
        );
        format!(
            "tool '{}' carried unparsable arguments ({e}); the call was NOT executed",
            tc.function.name
        )
    })?;
    let id = if tc.id.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        tc.id
    };
    Ok(ModelToolCall {
        id,
        name: tc.function.name,
        arguments,
        signature: None,
    })
}

/// Robust JSON parsing that attempts to extract valid JSON from potentially malformed strings
pub(super) fn robust_json_parse(s: &str) -> Result<Value, String> {
    // First try direct parsing
    if let Ok(v) = serde_json::from_str::<Value>(s) {
        return Ok(v);
    }

    // Try to extract JSON from the string (e.g., if wrapped in markdown code fences)
    let s = s.trim();

    // Try to find JSON object in the string
    if let Some(start) = s.find('{') {
        if let Some(end) = s.rfind('}') {
            if end > start {
                let candidate = &s[start..=end];
                if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                    return Ok(v);
                }
            }
        }
    }

    // Try to find JSON array in the string
    if let Some(start) = s.find('[') {
        if let Some(end) = s.rfind(']') {
            if end > start {
                let candidate = &s[start..=end];
                if let Ok(v) = serde_json::from_str::<Value>(candidate) {
                    return Ok(v);
                }
            }
        }
    }

    Err(format!(
        "Failed to parse JSON from: {}",
        s.chars().take(200).collect::<String>()
    ))
}
