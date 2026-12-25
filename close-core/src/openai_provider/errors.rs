use super::*;

/// The single decision point both request paths share (v3.0 R14-B).
///
/// Anything unrecognised is treated as Fatal on purpose: "not retryable" costs
/// one failed turn, while "retryable" costs a request per backoff against a
/// provider that already said no.
pub fn classify_http_status(status: u16) -> HttpRetry {
    if (200..=299).contains(&status) {
        return HttpRetry::Accept;
    }
    // v3.0.6 (P2): ONE table. `providers::retryable_status` already answers this
    // for the Anthropic/Gemini paths (408/409/425/429/5xx/529) and this function
    // had its own narrower copy (429/5xx), so the SAME status was retried on one
    // vendor and not on another -- and the two tables sat 300 lines apart.
    if crate::providers::retryable_status(status) {
        HttpRetry::Retry
    } else {
        HttpRetry::Fatal
    }
}

/// v1.0.2: exponential backoff with jitter — `600ms * 2^attempt` plus a random
/// 0..300ms offset, so concurrent clients don't retry in lockstep.
pub(super) fn backoff_with_jitter(attempt: u32) -> u64 {
    let base = 600u64 * (1u64 << attempt.min(4));
    let jitter = {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(0);
        seed % 301
    };
    base + jitter
}

// --- error mapping (friendly transport/HTTP diagnostics, P23 fix) ---

/// True when a 400 body means the endpoint/model cannot accept tool specs.
/// Used to retry without tools.
///
/// v1.0.69: the old check only matched the literal substring "support tools",
/// which covers Ollama ("model ... does not support tools") and LM Studio.
/// Strict JSON servers reject the FIELD instead of the model and word it
/// differently ("unknown field `tools`", "invalid parameter: tools"), so the
/// request failed hard with a 400 and the user had to switch models — the
/// local endpoint never degraded gracefully. All of those wordings now land in
/// the same graceful degradation path.
pub(super) fn is_tools_unsupported(body: &str) -> bool {
    let b = body.to_lowercase();
    // Ollama / LM Studio / llama.cpp: "does not support tools".
    if b.contains("support tools")
        || b.contains("tools are not supported")
        || b.contains("tool use is not supported")
        || b.contains("tool calling is not supported")
        || b.contains("does not support function calling")
        || b.contains("function calling is not supported")
    {
        return true;
    }
    // Strict servers reject the parameter itself.
    if (b.contains("unknown field")
        || b.contains("unrecognized field")
        || b.contains("invalid parameter"))
        && b.contains("tool")
    {
        return true;
    }
    false
}

pub(super) fn map_transport_err(url: &str, e: reqwest::Error) -> anyhow::Error {
    if e.is_timeout() {
        anyhow::anyhow!("Request timed out: could not reach {url} in time. Check your network connection and try again.")
    } else if e.is_connect() {
        // v1.0.72 (audit P1-2): the remedy used to name api.deepseek.com even
        // for Anthropic, OpenAI or a local endpoint. Derive the host from the
        // URL that actually failed.
        let host = match split_host_port(url) {
            Some((h, Some(p))) => format!("{h}:{p}"),
            Some((h, None)) => h,
            None => url.to_string(),
        };
        anyhow::anyhow!("Could not connect to the server ({url}). Check your network connection, proxy or firewall settings and make sure {host} is reachable.")
    } else {
        anyhow::anyhow!("Network request failed ({url}): {e}")
    }
}

pub(super) fn vendor_hint(body: &str) -> Option<&'static str> {
    let low = body.to_lowercase();
    VENDOR_ERRORS
        .iter()
        .find(|(marker, _)| low.contains(marker))
        .map(|(_, advice)| *advice)
}

/// R24-C: the evidence a 400 needs, captured where the body still is.
///
/// The error text carries the first 400 characters of the server's body, and
/// the request's SHAPE is nowhere in it. When a turn dies with "400", the
/// question is always the same - was the message shape wrong (a tool message
/// without its tool_call), was the request over the window, or was a call
/// malformed? - and the answer needs the REAL body plus the request's
/// numbers.
///
/// This writes the first 2KB of the real body - redacted, so no key and no
/// token ever reaches the log - next to the request's shape: how many
/// messages, how many tool calls, how long the longest message is.
pub fn http_evidence(
    provider: &str,
    url: &str,
    status: u16,
    body: &str,
    req: &ChatRequest,
) -> Option<String> {
    if status != 400 {
        return None;
    }
    let redacted = crate::journal::redact_secrets(body);
    let snippet: String = redacted.trim().chars().take(2048).collect();
    let messages = req.messages.len();
    let tool_calls: usize = req.messages.iter().map(|m| m.tool_calls.len()).sum();
    let longest = req
        .messages
        .iter()
        .map(|m| m.content.chars().count())
        .max()
        .unwrap_or(0);
    Some(format!(
        "provider={provider} status={status} url={url} messages={messages} tool_calls={tool_calls} \
         tools={} longest_message_chars={longest} body={snippet}",
        req.tools.len()
    ))
}

/// Write that evidence to the log. Only a 400 produces it.
pub(crate) fn capture_http_evidence(
    provider: &str,
    url: &str,
    status: u16,
    body: &str,
    req: &ChatRequest,
) {
    if let Some(evidence) = http_evidence(provider, url, status, body, req) {
        tracing::error!(
            provider = provider,
            status = status,
            url = %url,
            "provider rejected the request (400): {evidence}"
        );
    }
}

pub(super) fn map_http_err_body(url: &str, status: u16, body: &str) -> anyhow::Error {
    let low = body.to_lowercase();
    // Local-model context overflow is common and has a clear fix — spell it out
    // instead of the generic "request rejected" message.
    if status == 400
        && (low.contains("exceed_context_size")
            || (low.contains("exceed") && low.contains("context size"))
            || (low.contains("context length") && low.contains("exceed")))
    {
        return anyhow::anyhow!(
            "Local model context is too small: this request exceeds the context length (n_ctx) \
             currently available to the model. Open the Local Engine panel, raise Context Length \
             (32768 or more is recommended), click Enable as current model to re-apply, then retry. \
             (HTTP 400, {url}) server: {body}"
        );
    }
    let is_local = url.contains("127.0.0.1") || url.contains("localhost");
    let msg = match status {
        400 => "Request rejected (400). Usually the model name or the request parameters are incorrect.",
        401 => "API key is invalid or not configured (401). Check the API key in Settings.",
        403 => "Access denied (403). Check the permissions or quota of the API key.",
        404 if is_local => "Local model not found (404). Make sure the model exists in Ollama: open the Local Engine panel, select or import the model, then click Enable as current model.",
        404 => "Endpoint or model not found (404). Check the Base URL and the model name.",
        402 => "API quota exhausted (402). Check your account balance.",
        429 => "Too many requests (429). Please try again later.",
        5..=599 => "The model service is temporarily unavailable. Please try again later.",
        _ => "Request rejected.",
    };
    if body.is_empty() {
        anyhow::anyhow!("{msg} (HTTP {status}, {url})")
    } else {
        // v1.0.104 (audit M-1..M-5): the vendor's OWN numeric code is the most
        // specific diagnosis there is, and its wording now lives in the
        // vendor table — the provider only has to find the code.
        let hint = vendor_code_advice(url, body).or_else(|| vendor_hint(body));
        match hint {
            Some(hint) => anyhow::anyhow!("{hint} (HTTP {status}, {url}) server: {body}"),
            None => anyhow::anyhow!("{msg} (HTTP {status}, {url}) server: {body}"),
        }
    }
}

// --- vendor behaviour (v1.0.104 audit C-07 / M-1..M-5 / P-C) ---

/// v1.0.104 (audit M-1..M-5): the wording a vendor gives for the error codes
/// in `body`, if the vendor owns one of them.
///
/// The endpoint's own vendor wins; if the URL identifies nobody (a relay, a
/// self-hosted gateway) any vendor that declares the code is used, so a
/// MiniMax body that travelled through an aggregator still reads like a
/// MiniMax body.
pub(super) fn vendor_code_advice(url: &str, body: &str) -> Option<&'static str> {
    let mut codes = extract_status_codes(body);
    if codes.is_empty() {
        // A body that carries the number as a bare value (`{"error":1002}`).
        codes = standalone_numbers(body);
    }
    if codes.is_empty() {
        return None;
    }
    if let Some(vendor) = crate::vendors::by_base_url(url) {
        for code in &codes {
            if let Some(msg) = crate::vendors::status_advice_for(vendor.id, *code) {
                return Some(msg);
            }
        }
    }
    for (vendor_id, _) in crate::vendors::VENDOR_STATUS_ADVICE {
        for code in &codes {
            if let Some(msg) = crate::vendors::status_advice_for(vendor_id, *code) {
                return Some(msg);
            }
        }
    }
    None
}

/// v1.0.104 (audit M-2): `true` when this error body means "retry with
/// backoff" for THIS vendor.
///
/// The retry classifier used to look at the HTTP status alone, so MiniMax's
/// "1002 = rate limited" (which arrives as a 400) was treated as a permanent
/// failure and the turn died instead of waiting a second. The codes live in
/// the vendor table now; this helper is the one place that reads them.
pub fn is_vendor_retryable(vendor_id: &str, body: &str) -> bool {
    let wire = crate::vendors::wire_for(vendor_id);
    if wire.retryable_status_codes.is_empty() && wire.permanent_status_codes.is_empty() {
        return false;
    }
    let mut codes = extract_status_codes(body);
    if codes.is_empty() {
        // A body that carries the number as a bare value still classifies —
        // but only a number THIS vendor actually uses counts, so a token
        // count in the body cannot turn a permanent failure into a retry.
        codes = standalone_numbers(body)
            .into_iter()
            .filter(|n| {
                wire.retryable_status_codes.contains(n) || wire.permanent_status_codes.contains(n)
            })
            .collect();
    }
    // An explicit "permanent" code outranks a retryable one: the vendor told
    // us the request will never succeed.
    if codes
        .iter()
        .any(|c| wire.permanent_status_codes.contains(c))
    {
        return false;
    }
    codes
        .iter()
        .any(|c| wire.retryable_status_codes.contains(c))
}

/// Pull the numeric error codes out of a vendor error body.
///
/// v1.0.104 (audit M-2): MiniMax answers
/// `{"base_resp":{"status_code":1002,…}}`, other gateways use `{"code":1002}`
/// and some relays answer with the bare number — all three shapes have to
/// resolve to the same classification.
pub(super) fn extract_status_codes(body: &str) -> Vec<u32> {
    let mut codes = Vec::new();
    if let Ok(json) = serde_json::from_str::<Value>(body) {
        collect_code_values(&json, &mut codes);
    }
    if codes.is_empty() {
        // Not JSON (or no code-ish key): read the code out of the free text.
        scan_text_codes(body, &mut codes);
    }
    codes
}

/// Walk a JSON body and collect every numeric value that sits under a
/// code-ish key (`code`, `status_code`, `error_code`, …).
pub(super) fn collect_code_values(value: &Value, out: &mut Vec<u32>) {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                if is_code_key(key) {
                    if let Some(n) = value_as_u32(val) {
                        out.push(n);
                    }
                }
                collect_code_values(val, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_code_values(item, out);
            }
        }
        _ => {}
    }
}

/// Is this object key a vendor error code?
pub(super) fn is_code_key(key: &str) -> bool {
    let k = key.trim().to_ascii_lowercase().replace('-', "_");
    matches!(
        k.as_str(),
        "code" | "status_code" | "error_code" | "err_code" | "statuscode" | "errorcode" | "code_id"
    )
}

/// A JSON value that carries a vendor error code (a number or a numeric
/// string — vendors use both).
pub(super) fn value_as_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        _ => None,
    }
}

/// Read `code`-ish keys out of a body that is not valid JSON.
pub(super) fn scan_text_codes(body: &str, out: &mut Vec<u32>) {
    let lower = body.to_ascii_lowercase();
    for key in [
        "status_code",
        "statuscode",
        "error_code",
        "errorcode",
        "err_code",
        "code",
    ] {
        let mut from = 0usize;
        while let Some(pos) = lower[from..].find(key) {
            let at = from + pos;
            from = at + key.len();
            let rest = body[at + key.len()..].trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(n) = digits.parse::<u32>() {
                out.push(n);
            }
        }
    }
}

/// Every number that stands alone in a free-text body, minus the ones that
/// are obviously DATA (a token count, a request id) rather than an error code.
pub(super) fn standalone_numbers(body: &str) -> Vec<u32> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        // The key this number belongs to (if any): the text between the
        // previous `:` / `,` / `{` / `[` and the number.
        let head = &body[..start];
        let key = head
            .rfind(|c| c == ':' || c == ',' || c == '{' || c == '[')
            .map(|p| head[p + 1..].trim())
            .unwrap_or("");
        let key = key.trim_matches('"').trim().to_ascii_lowercase();
        if is_data_key(&key) {
            continue;
        }
        if let Ok(n) = body[start..i].parse::<u32>() {
            out.push(n);
        }
    }
    out
}

/// Keys whose numbers are payload, not an error code.
pub(super) fn is_data_key(key: &str) -> bool {
    matches!(
        key,
        "tokens"
            | "token"
            | "prompt_tokens"
            | "completion_tokens"
            | "total_tokens"
            | "count"
            | "id"
            | "request_id"
            | "created"
            | "time"
            | "ms"
            | "seconds"
    )
}

/// v1.0.104 (audit P-C / P2-2 / M-4): normalise a provider's raw stop reason
/// against ONE vendor's own vocabulary.
///
/// The vendor table knows how this endpoint spells "the model ran out of
/// output tokens"; the shared normaliser in `provider` knows the OpenAI-ish
/// spellings. The vendor's alias list is consulted FIRST — it is the more
/// specific source — and the shared normaliser is the fallback.
pub fn normalized_finish_reason_for(vendor_id: &str, raw: Option<&str>) -> StopReason {
    normalize_stop_reason_with(crate::vendors::wire_for(vendor_id), raw)
}

/// v1.0.104 (audit P-C): the same normalisation for a vendor we only know
/// through its behaviour row.
pub(super) fn normalize_stop_reason_with(
    wire: &crate::vendors::VendorWire,
    raw: Option<&str>,
) -> StopReason {
    let Some(r) = raw else {
        return StopReason::Stop;
    };
    let s = r.trim().to_ascii_lowercase();
    if s.is_empty() {
        return StopReason::Stop;
    }
    if wire.stop_reason_aliases.iter().any(|alias| *alias == s) {
        return StopReason::Length;
    }
    crate::provider::normalize_stop_reason(Some(&s))
}

/// v1.0.104 (audit P-C): normalise a raw stop reason with the generic vendor
/// behaviour (the shared alias list plus the shared normaliser).
///
/// The vendor-aware variant is [`normalized_finish_reason_for`] (or
/// [`OpenAIProvider::normalized_finish_reason`], which knows the endpoint).
pub fn normalized_finish_reason(raw: Option<&str>) -> StopReason {
    normalized_finish_reason_for("", raw)
}

/// v1.1.6: shared tail of the non-streaming chat path. Used by the direct
/// response and by the "200-with-error-body" retry in `chat`.
/// v3.0 R11-C: the ONE place a non-streaming body with no choice becomes an
/// error. Both call sites in `chat` go through it, so the empty-reply wording
/// cannot drift between the retry path and the main path (and the Gemini wire
/// uses the same message).
pub(super) fn first_choice(choices: Vec<WireChoice>) -> anyhow::Result<WireChoice> {
    choices
        .into_iter()
        .next()
        .ok_or_else(crate::providers::empty_response_error)
}

pub(super) fn finish_chat_from_choice(
    url: &str,
    choice: WireChoice,
    usage: Option<WireUsage>,
    // v3.0 R11-A: normalised by the caller, which knows the vendor's aliases
    // (a MiniMax gateway says `token_limit`, not `length`).
    stop_reason: Option<crate::provider::StopReason>,
) -> anyhow::Result<ChatResponse> {
    // v1.0.61: some models emit a nameless/empty tool call alongside prose.
    let raw_calls = choice.message.tool_calls;
    let empty_names = raw_calls
        .iter()
        .filter(|tc| tc.function.name.trim().is_empty())
        .count();
    if empty_names > 0 {
        tracing::warn!(dropped = empty_names, "dropped empty/nameless tool call(s)");
    }
    let tool_calls = raw_calls
        .into_iter()
        .filter(|tc| !tc.function.name.trim().is_empty())
        .map(parse_tool_call)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| anyhow::anyhow!("Could not parse the tool arguments ({url}): {e}"))?;

    let content = choice.message.content.unwrap_or_default();
    let content = strip_think_tags(&content);

    Ok(ChatResponse {
        content,
        tool_calls,
        usage: usage.map(|u| crate::provider::TokenUsage {
            prompt_tokens: u.prompt_tokens,
            completion_tokens: u.completion_tokens,
            cache_read_tokens: u.cache_read(),
            cache_creation_tokens: u.cache_creation(),
        }),
        stop_reason,
    })
}

impl WireUsage {
    /// Input tokens served from the provider's prompt cache. DeepSeek reports
    /// prompt_cache_hit_tokens, OpenAI nests cached_tokens, and a few relays
    /// send a flat cache_read_tokens; all three mean the same thing. Before
    /// v1.1.22 every one of these was dropped, so a fully cached turn showed
    /// 0% and "caching is on" was unverifiable.
    pub(super) fn cache_read(&self) -> u64 {
        let nested = self
            .prompt_tokens_details
            .as_ref()
            .map(|d| d.cached_tokens)
            .unwrap_or(0);
        self.prompt_cache_hit_tokens
            .unwrap_or(0)
            .max(self.cached_tokens.unwrap_or(0))
            .max(self.cache_read_tokens.unwrap_or(0))
            .max(nested)
    }

    pub(super) fn cache_creation(&self) -> u64 {
        self.cache_creation_tokens.unwrap_or(0)
    }
}

impl WireStreamError {
    /// One line for the operator: the vendor's own words, never invented.
    pub(super) fn describe(&self) -> String {
        let message = self
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .unwrap_or("the provider reported an error inside the stream");
        let mut out = format!("provider error mid-stream: {message}");
        if let Some(kind) = self.kind.as_deref().filter(|k| !k.is_empty()) {
            out.push_str(&format!(" (type={kind})"));
        }
        if let Some(code) = &self.code {
            let text = code
                .as_str()
                .map(|s| s.to_string())
                .unwrap_or_else(|| code.to_string());
            if !text.is_empty() && text != "null" {
                out.push_str(&format!(" (code={text})"));
            }
        }
        out
    }
}

/// Extract text from a reasoning delta that may be a string, an array of
/// strings, or an object (`{"type":"...","text":"..."}`).
pub(super) fn reasoning_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(reasoning_text).collect::<Vec<_>>().concat(),
        Value::Object(o) => {
            let mut out = String::new();
            for key in ["text", "content", "delta", "summary"] {
                if let Some(x) = o.get(key) {
                    out.push_str(&reasoning_text(x));
                }
            }
            out
        }
        _ => String::new(),
    }
}

impl Role {
    pub(super) fn wire(&self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}
