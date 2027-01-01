use super::*;

impl OpenAIProvider {
    pub fn new(config: OpenAIConfig) -> anyhow::Result<Self> {
        Self::new_with_options(config, None)
    }

    /// Like [`new`], but attaches provider-extra body fields (see
    /// `extra_options`). Used for local models with CPU/GPU + mmap settings.
    pub fn new_with_options(
        config: OpenAIConfig,
        extra_options: Option<Value>,
    ) -> anyhow::Result<Self> {
        // P30: keep the connection pool ON (default 100 idle sockets) so
        // consecutive model calls reuse the TCP/TLS connection instead of
        // re-handshaking every request (~100-300ms each).
        // v1.0.71: the blocking client is the FALLBACK path (and the path used
        // by `chat()` / summarize). Its total timeout used to be pinned to
        // `timeout_secs` (600s), which a max-effort reasoning turn exceeds —
        // so the fallback failed exactly where the stream had just been fixed.
        // Keep a socket-level connect timeout, and raise the total cap to a
        // value a deep-thinking answer can actually fit in.
        let total = std::env::var("CLOSE_REQUEST_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v >= 60)
            .unwrap_or_else(|| config.timeout_secs.max(1800));
        let client = crate::net::blocking_builder_for("provider:openai", &config.base_url)
            .connect_timeout(std::time::Duration::from_secs(30))
            .timeout(std::time::Duration::from_secs(total))
            .build()?;
        Ok(Self {
            config,
            client,
            extra_options,
            supports_tools: true,
            thinking_wire: String::new(),
            endpoint_url: None,
            auth_header_name: "Authorization".to_string(),
            auth_prefix: "Bearer ".to_string(),
            extra_headers: Vec::new(),
        })
    }

    /// v3.2: override the full chat-completions URL (custom gateway).
    pub fn with_endpoint(mut self, url: impl Into<String>) -> Self {
        self.endpoint_url = Some(url.into());
        self
    }

    /// v3.2: override how the API key is sent (a gateway-specific header and
    /// prefix). An empty prefix sends the raw key.
    pub fn with_auth_header(mut self, name: impl Into<String>, prefix: impl Into<String>) -> Self {
        self.auth_header_name = name.into();
        self.auth_prefix = prefix.into();
        self
    }

    /// v3.2: attach one extra header to every request (and its retries).
    pub fn with_extra_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }

    /// v3.2: the chat-completions URL this provider posts to.
    pub fn chat_url(&self) -> String {
        if let Some(url) = &self.endpoint_url {
            return url.clone();
        }
        format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        )
    }

    /// v3.1.2 + v3.2: every header this provider adds (auth + profile/gateway
    /// extras), deduplicated case-insensitively; the auth header always wins.
    pub fn request_headers(&self) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = Vec::new();
        if let Some(key) = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            headers.push((
                self.auth_header_name.clone(),
                format!("{}{key}", self.auth_prefix),
            ));
        }
        for (name, value) in self
            .config
            .extra_headers
            .iter()
            .chain(self.extra_headers.iter())
        {
            if !headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
                headers.push((name.clone(), value.clone()));
            }
        }
        headers
    }

    /// Declare whether this endpoint accepts tool specs. When false the `tools`
    /// array is omitted from every request (tool-less local models).
    pub fn with_supports_tools(mut self, supports: bool) -> Self {
        self.supports_tools = supports;
        self
    }

    /// Open the stream, but survive an endpoint that rejects our thinking
    /// parameters.
    ///
    /// v1.0.71: relays that do not forward unknown fields answer 400 with the
    /// offending field named ("Unknown field `reasoning_effort`"). The
    /// conversation was valid, so we drop the thinking directive and try once
    /// more instead of failing the turn. This is what makes an unfamiliar
    /// aggregator usable without hand-tuning the dialect first.
    pub(super) fn open_stream_with_recovery(
        &self,
        url: &str,
        req: &ChatRequest,
    ) -> Result<(ChannelReader, WireRequest), StreamOpenError> {
        // A previous turn already proved this endpoint refuses thinking
        // params: do not burn another request probing it.
        if thinking_marked_rejected(&self.config.base_url, &self.config.model) {
            let wire = self.wire_for_dialect(&Self::without_thinking(req), true, "none");
            return self.open_stream_reader_retrying(url, &wire).map(|r| (r, wire));
        }
        let wire = self.wire_for(req, true);
        match self.open_stream_reader_retrying(url, &wire) {
            // v1.1.6: the rejection matcher is protocol-layer first (error.code
            // 1210, JSON field names) and multilingual, and it now fires on ANY
            // 4xx — bigmodel's 400, FastAPI's 422 {"detail":[{"loc":["body",
            // "thinking"]...}]} and one-api's 40x bodies all carry the same
            // meaning. A 200-with-error-body cannot appear here (streaming
            // opens fail on status), it is handled in the non-stream path.
            Err(StreamOpenError::Http(status, body))
                if (400..500).contains(&status) && crate::thinking::is_thinking_rejected(&body) =>
            {
                tracing::warn!(
                    status,
                    "endpoint rejected the thinking parameters; retrying once with                      thinking suppressed (set thinking_wire on the profile to skip this probe)"
                );
                mark_thinking_rejected(&self.config.base_url, &self.config.model);
                let retry_req = Self::without_thinking(req);
                let retry_wire = self.wire_for_dialect(&retry_req, true, "none");
                self.open_stream_reader_retrying(url, &retry_wire)
                    .map(|r| (r, retry_wire))
            }
            Err(e) => Err(e),
            Ok(r) => Ok((r, wire)),
        }
    }

    /// v1.0.71: pin the thinking dialect instead of auto-detecting it.
    ///
    /// Needed for relay endpoints: a one-api / siliconflow style proxy answers
    /// on a host that identifies no vendor, and its model ids may be renamed.
    /// Setting the dialect here makes the intensity picker show the tiers the
    /// UPSTREAM actually accepts.
    pub fn with_thinking_wire(mut self, wire: impl Into<String>) -> Self {
        self.thinking_wire = wire.into();
        self
    }

    /// v1.0.104 (audit C-07): the behaviour of the vendor this endpoint
    /// speaks for — the model id decides first, the host second.
    pub fn vendor_wire(&self) -> &'static crate::vendors::VendorWire {
        crate::vendors::wire_for_model(&self.config.model, &self.config.base_url)
    }

    /// v1.0.104 (audit P-C): this endpoint's raw stop reason, normalised
    /// against the vendor's own vocabulary.
    ///
    /// The RAW string stays in `StreamChunk::finish_reason` (the chunk type
    /// belongs to the agent layer and must not change); this is the one place
    /// that turns it into a `StopReason`.
    pub fn normalized_finish_reason(&self, raw: Option<&str>) -> StopReason {
        normalize_stop_reason_with(self.vendor_wire(), raw)
    }

    /// Build the wire request and merge any provider-extra body fields (Ollama
    /// runtime `options`). Cloud providers have `extra_options == None`, so their
    /// payload is byte-for-byte unchanged.
    pub(super) fn wire_for(&self, req: &ChatRequest, stream: bool) -> WireRequest {
        self.wire_for_dialect(req, stream, &self.thinking_wire)
    }

    /// Build the wire request with an explicit dialect (used by the
    /// "endpoint rejected our thinking params" recovery pass).
    pub(super) fn wire_for_dialect(
        &self,
        req: &ChatRequest,
        stream: bool,
        dialect: &str,
    ) -> WireRequest {
        let (_, mut wire) = build_wire_request(req, &self.config.base_url, stream, dialect);
        if let Some(opts) = &self.extra_options {
            wire.options = Some(opts.clone());
        }
        if !self.supports_tools
            || tools_marked_unsupported(&self.config.base_url, &self.config.model)
        {
            // Omit tools so tool-incapable local models don't 400.
            wire.tools.clear();
        }
        wire
    }

    /// Endpoint URL for the OpenAI-compatible chat wire: the gateway endpoint
    /// when one was set, else the base URL plus /chat/completions.
    pub(super) fn endpoint_url(&self) -> String {
        self.chat_url()
    }

    pub(super) fn apply_headers(
        &self,
        mut builder: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        for (name, value) in self.request_headers() {
            builder = builder.header(name.as_str(), value.as_str());
        }
        builder
    }

    /// Open the streaming response for `wire` via the ABORTABLE async reader.
    /// Returns once the server accepted the request (2xx); otherwise an error
    /// classified for the degrade-to-chat logic.
    pub(super) fn open_stream_reader(
        &self,
        url: &str,
        wire: &WireRequest,
    ) -> Result<ChannelReader, StreamOpenError> {
        let body = match serde_json::to_value(wire) {
            Ok(v) => v,
            Err(e) => return Err(StreamOpenError::Transport(format!("serialize: {e}"))),
        };
        let (open_tx, open_rx) = std::sync::mpsc::channel();
        let rx = spawn_abortable_stream_with_headers(
            url.to_string(),
            body,
            self.request_headers(),
            self.config.timeout_secs,
            open_tx,
        );
        match open_rx.recv_timeout(std::time::Duration::from_secs(
            self.stream_open_timeout_secs(),
        )) {
            Ok(Ok(())) => Ok(ChannelReader::from_receiver(rx)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(StreamOpenError::Transport("stream open timed out".into())),
        }
    }

    /// How long one streaming open may wait. Starts from the provider's
    /// configured timeout (never below 30 s), and CLOSE_STREAM_OPEN_TIMEOUT_SECS
    /// lets a weak-network deployment raise it without editing config.toml.
    pub(super) fn stream_open_timeout_secs(&self) -> u64 {
        let base = self.config.timeout_secs.max(30);
        std::env::var("CLOSE_STREAM_OPEN_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v >= 5)
            .map(|v| v.max(base))
            .unwrap_or(base)
    }

    /// v5.3.1: open a stream, retrying ONCE on a transport timeout/connect
    /// failure with a short backoff before the caller degrades to chat().
    /// On a weak link a single 30 s TCP stall used to throw away streaming for
    /// the whole request; one retry recovers most of those without touching
    /// the caller's fallback contract.
    pub(super) fn open_stream_reader_retrying(
        &self,
        url: &str,
        wire: &WireRequest,
    ) -> Result<ChannelReader, StreamOpenError> {
        match self.open_stream_reader(url, wire) {
            Ok(r) => Ok(r),
            Err(StreamOpenError::Transport(msg))
                if is_retryable_stream_transport(&msg)
                    && !crate::process_registry::is_cancel_requested_here() =>
            {
                tracing::warn!(
                    reason = "stream_open_retry",
                    error = %msg,
                    backoff_ms = 400_u64,
                    "stream open failed; retrying once"
                );
                std::thread::sleep(std::time::Duration::from_millis(400));
                if crate::process_registry::is_cancel_requested_here() {
                    return Err(StreamOpenError::Transport("cancelled by user (Stop)".into()));
                }
                self.open_stream_reader(url, wire)
            }
            Err(e) => Err(e),
        }
    }

    /// P31: send a request with automatic retry on transient failures.
    ///
    /// Retries when the transport error is a timeout (or a connect failure)
    /// and when the server answers 429 / 5xx — the three cases that reliably
    /// succeed after a short backoff. Non-retryable errors (4xx auth, parse
    /// failures) fail immediately.
    pub(super) fn send_with_retry(
        &self,
        url: &str,
        builder: reqwest::blocking::RequestBuilder,
        first_attempt: u32,
    ) -> anyhow::Result<reqwest::blocking::Response> {
        let mut attempt = first_attempt;
        if attempt > 0 {
            // v3.0 R14-B (D-08): the caller already spent `attempt` sends on this
            // exact payload — the SSE open is why we are here. Space this attempt
            // the way a retry inside this loop would be spaced, using the same
            // policy, so "1ms and sent again" cannot happen on any path. QA
            // measured that 1ms gap; it was a retry that skipped its own backoff.
            std::thread::sleep(std::time::Duration::from_millis(backoff_with_jitter(
                attempt.saturating_sub(1),
            )));
        }
        loop {
            // v1.0.11 (Stop fix): never send or retry a request once the user
            // pressed Stop — abort instead of burning the request timeout.
            if crate::process_registry::is_cancel_requested_here() {
                anyhow::bail!("cancelled by user (Stop)");
            }
            let attempt_builder = builder
                .try_clone()
                .ok_or_else(|| anyhow::anyhow!("could not clone the request ({url})"))?;
            match attempt_builder.send() {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    // v3.0 R14-B: the shared decision, not a local guess.
                    // 401/403/400 surface immediately; the streaming path reads
                    // the same answer from the same function.
                    match classify_http_status(status.as_u16()) {
                        HttpRetry::Accept | HttpRetry::Fatal => return Ok(resp),
                        HttpRetry::Retry => {}
                    }
                    if crate::process_registry::is_cancel_requested_here() {
                        anyhow::bail!("cancelled by user (Stop)");
                    }
                    if attempt < self.config.max_retries {
                        let backoff_ms = backoff_with_jitter(attempt);
                        tracing::warn!(
                            status = %status,
                            attempt = attempt,
                            backoff_ms = backoff_ms,
                            "model request returned retryable HTTP status; retrying"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                        attempt += 1;
                        continue;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    let retryable = e.is_timeout() || e.is_connect();
                    if retryable && attempt < self.config.max_retries {
                        if crate::process_registry::is_cancel_requested_here() {
                            anyhow::bail!("cancelled by user (Stop)");
                        }
                        let backoff_ms = backoff_with_jitter(attempt);
                        tracing::warn!(
                            error = %e,
                            attempt = attempt,
                            backoff_ms = backoff_ms,
                            "model request network failure; retrying"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                        attempt += 1;
                        continue;
                    }
                    return Err(map_transport_err(url, e));
                }
            }
        }
    }
}

/// Is this stream-open transport error the kind a single retry can fix?
///
/// v5.3.1: this is a DENYLIST, not an allowlist. The only caller is the
/// send-phase of the stream open (`rb.send().await`), so every message that
/// reaches this point is a transport failure of one kind or another: timeout,
/// connect failure, reset, EOF before headers, a socket the server closed
/// without a response ("connection closed before message completed",
/// "incomplete message"), or a DNS hiccup. Trying to enumerate the vendor
/// phrasings of those failed in practice — the sandbox's exact failure (server
/// accepts, reads the request, closes with no response) surfaced under a
/// phrasing no allowlist entry matched, the retry never fired, and the caller
/// degraded to chat() on a link where one retry would have restored streaming.
/// So: retry by default, and refuse only the errors a retry cannot help.
fn is_retryable_stream_transport(msg: &str) -> bool {
    let m = msg.to_lowercase();
    if m.is_empty()
        || m.contains("cancelled")
        || m.contains("canceled")
        || m.contains("serialize")
        || m.contains("builder")
        || m.contains("invalid")
    {
        return false;
    }
    // A client/runtime construction failure ("runtime: ...", "client: ...") is
    // configuration, not the network; a retry would fail the same way.
    !(m.starts_with("runtime:") || m.starts_with("client:"))
}

impl ModelProvider for OpenAIProvider {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn model(&self) -> &str {
        &self.config.model
    }

    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.chat_from(req, 0)
    }

    fn chat_stream(&self, req: ChatRequest) -> anyhow::Result<Vec<crate::provider::StreamChunk>> {
        let url = self.chat_url();

        // ABORTABLE stream: Stop disconnects the request so a local server stops
        // generating immediately (see `spawn_abortable_stream`).
        let reader = match self.open_stream_with_recovery(&url, &req) {
            Ok(r) => r,
            Err(e) => {
                if crate::process_registry::is_cancel_requested_here() {
                    return Ok(Vec::new());
                }
                match e {
                    StreamOpenError::Transport(msg) => {
                        let m = msg.to_lowercase();
                        // The CJK word for "connection" is matching data against provider error text; it is
                        // written as an escape so the match still works.
                        if m.contains("timed out")
                            || m.contains("timeout")
                            || m.contains("\u{8fde}\u{63a5}")
                            || m.contains("connect")
                        {
                            tracing::warn!(reason = "network_error", error = %msg, "chat_stream: network failure; degrading to chat()");
                            // v3.0 R14-B: the SSE open spent attempt 0 on this payload.
                            return self.chat_stream_fallback(&req, 1);
                        }
                        return Err(anyhow::anyhow!("{msg}"));
                    }
                    StreamOpenError::Http(status, body) => {
                        // v3.0 R14-B (D-08): the SAME decision the non-streaming
                        // loop makes, from the same function. An auth refusal is
                        // final on both paths, so the payload is sent once; only
                        // a transient status degrades, with this attempt counted.
                        match classify_http_status(status) {
                            HttpRetry::Retry => {
                                tracing::warn!(
                                    reason = "non_2xx_transient",
                                    status,
                                    "chat_stream: transient non-2xx; degrading to chat()"
                                );
                                return self.chat_stream_fallback(&req, 1);
                            }
                            HttpRetry::Accept | HttpRetry::Fatal => {
                                capture_http_evidence("openai", &url, status, &body, &req);
                                let snippet: String = body.trim().chars().take(400).collect();
                                return Err(map_http_err_body(&url, status, &snippet));
                            }
                        }
                    }
                }
            }
        };

        let (chunks, saw_data) = match parse_sse_stream(reader.0) {
            Ok(r) => r,
            Err(f) => {
                // v1.0.11 (Stop fix): never degrade after cancel.
                if crate::process_registry::is_cancel_requested_here() {
                    return Ok(Vec::new());
                }
                // v1.0.71: only a stream that delivered NOTHING is worth
                // re-sending. Once text has arrived, a fresh request would
                // duplicate the answer AND re-bill the whole prompt — and with
                // a long reasoning stream it would most likely fail again the
                // same way. Keep what we have and mark it truncated.
                if f.has_partial() {
                    tracing::warn!(
                        reason = "sse_read_error_after_data",
                        delivered = f.delivered,
                        chunks = f.chunks.len(),
                        error = %f.message,
                        "chat_stream: stream broke after delivering content; keeping the partial answer"
                    );
                    let mut kept = f.chunks;
                    kept.push(crate::provider::StreamChunk::truncated(f.message));
                    return Ok(kept);
                }
                tracing::warn!(reason = "sse_read_error", error = %f.message, "chat_stream: SSE stream broke before any content; degrading to chat()");
                return self.chat_stream_fallback(&req, 0);
            }
        };
        if !saw_data {
            // v1.0.11 (Stop fix): a pre-first-token cancel lands here too —
            // never degrade to a fresh request after Stop.
            if crate::process_registry::is_cancel_requested_here() {
                return Ok(Vec::new());
            }
            // The body was not SSE at all (provider ignored stream=true and
            // returned a plain JSON body). Degrade once to a real non-stream call.
            tracing::warn!(
                reason = "not_sse",
                "chat_stream: body was not SSE; degrading to chat()"
            );
            return self.chat_stream_fallback(&req, 0);
        }
        // Note: an empty content (e.g. reasoning-only or empty answer) is a
        // legit stream result — we do NOT re-call the model here.
        if chunks.is_empty() {
            tracing::debug!(
                reason = "empty_stream",
                "chat_stream: SSE parsed but produced no text/tool chunks"
            );
        }
        Ok(chunks)
    }

    fn chat_stream_live(
        &self,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
    ) -> anyhow::Result<()> {
        let url = self.chat_url();

        // ABORTABLE stream (Stop disconnects → local server stops).
        let reader = match self.open_stream_with_recovery(&url, &req) {
            Ok(r) => r,
            Err(e) => {
                if crate::process_registry::is_cancel_requested_here() {
                    return Ok(());
                }
                match e {
                    StreamOpenError::Transport(msg) => {
                        let m = msg.to_lowercase();
                        if m.contains("timed out")
                            || m.contains("timeout")
                            || m.contains("\u{8fde}\u{63a5}")
                            || m.contains("connect")
                        {
                            tracing::warn!(reason = "network_error", error = %msg, "chat_stream_live: network failure; degrading to chat()");
                            let c = self.chat_from(req.clone(), 1)?;
                            // v3.0 R14-K: same rule as the not_sse branch — a
                            // fallback that carries tool_calls must deliver them,
                            // or the transport degradation loses the call too.
                            Self::emit_degraded_answer(c, on_chunk);
                            return Ok(());
                        }
                        return Err(anyhow::anyhow!("{msg}"));
                    }
                    StreamOpenError::Http(status, body) => {
                        // v3.0 R14-B (D-08): identical decision to the
                        // non-streaming loop and to chat_stream. This branch is
                        // where the second 401 came from: every non-2xx used to
                        // degrade, so an auth refusal was sent twice with the
                        // same payload one millisecond apart.
                        match classify_http_status(status) {
                            HttpRetry::Retry => {
                                tracing::warn!(
                                    reason = "non_2xx_transient",
                                    status,
                                    "chat_stream_live: transient non-2xx; degrading to chat()"
                                );
                                let c = self.chat_from(req.clone(), 1)?;
                                Self::emit_degraded_answer(c, on_chunk);
                                return Ok(());
                            }
                            HttpRetry::Accept | HttpRetry::Fatal => {
                                capture_http_evidence("openai", &url, status, &body, &req);
                                let snippet: String = body.trim().chars().take(400).collect();
                                return Err(map_http_err_body(&url, status, &snippet));
                            }
                        }
                    }
                }
            }
        };
        match parse_sse_stream_live(reader.0, on_chunk) {
            Ok(true) => Ok(()),
            Ok(false) => {
                // v1.0.11 (Stop fix): Ok(false) ALSO happens when Stop was
                // pressed before the first SSE token arrived (saw_data=false).
                // Degrading to chat() here re-asked the model with a blocking
                // non-stream request that ignored cancellation — the "Stop
                // does nothing" bug. If cancel is pending, end the turn now.
                if crate::process_registry::is_cancel_requested_here() {
                    return Ok(());
                }
                // Not SSE — provider ignored stream=true. Degrade once.
                tracing::warn!(
                    reason = "not_sse",
                    "chat_stream_live: body was not SSE; degrading to chat()"
                );
                let c = self.chat(req.clone())?;
                Self::emit_degraded_answer(c, on_chunk);
                Ok(())
            }
            Err(e) => {
                // v1.0.11 (Stop fix): same — a cancel during the stream must not
                // trigger a full non-stream retry.
                if crate::process_registry::is_cancel_requested_here() {
                    return Ok(());
                }
                // v1.0.71: if the user already saw part of this answer, a
                // re-request duplicates it on screen and re-bills the whole
                // prompt (and, on a long max-effort reasoning stream, is very
                // likely to break again). Only a stream that delivered nothing
                // is worth retrying as a whole.
                if e.has_partial() {
                    tracing::warn!(
                        reason = "sse_read_error_after_data",
                        delivered = e.delivered,
                        error = %e.message,
                        "chat_stream_live: stream broke after delivering content; keeping the partial answer"
                    );
                    on_chunk(&crate::provider::StreamChunk::truncated(e.message));
                    return Ok(());
                }
                // Truncated/erroring stream — degrade to a real non-stream call.
                // v1.0.2: the UI already shows partial tokens from the broken
                // SSE stream; reset the bubble before pushing the full answer.
                tracing::warn!(reason = "sse_read_error", error = %e.message, "chat_stream_live: SSE broke mid-response; degrading to chat()");
                let c = self.chat(req.clone())?;
                Self::emit_degraded_answer(c, on_chunk);
                Ok(())
            }
        }
    }
}

impl OpenAIProvider {
    /// v3.0 R14-B (D-08): the non-streaming request, told how many attempts of
    /// THIS payload the caller has already spent.
    ///
    /// `chat()` passes 0. The streaming path, which burns one attempt on the SSE
    /// open before it degrades here, passes 1 — so "max_retries + 1 requests per
    /// payload" holds end to end instead of turning into "1 + max_retries + 1".
    pub(super) fn chat_from(
        &self,
        req: ChatRequest,
        first_attempt: u32,
    ) -> anyhow::Result<ChatResponse> {
        // v1.0.11 (Stop fix): every degrade path funnels through chat(). Without
        // this guard, Stop pressed before the first SSE token triggered a full
        // NON-streaming retry that ignored cancellation entirely (blocking until
        // the request timeout and re-asking the model) — the "Stop does
        // nothing" bug. Surface the cancel as a normal error so the caller's
        // cancel handling treats the task as cancelled.
        if crate::process_registry::is_cancel_requested_here() {
            anyhow::bail!("cancelled by user (Stop)");
        }
        let url = self.chat_url();

        // Same verdict cache as the streaming path: once an endpoint has
        // refused the thinking parameters, stop sending them.
        let known_rejected = thinking_marked_rejected(&self.config.base_url, &self.config.model);
        let req = if known_rejected {
            Self::without_thinking(&req)
        } else {
            req
        };
        let wire = if known_rejected {
            self.wire_for_dialect(&req, false, "none")
        } else {
            self.wire_for(&req, false)
        };

        let builder = self.apply_headers(self.client.post(&url).json(&wire));

        let resp = self.send_with_retry(&url, builder, first_attempt)?;
        let status = resp.status();
        let resp = if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            capture_http_evidence("openai", &url, status.as_u16(), &body, &req);
            // Ollama rejects the `tools` parameter for tool-incapable models with
            // HTTP 400 ("model ... does not support tools"). Retry ONCE without
            // tools so the local model runs in plain-chat mode instead of failing
            // the whole task (the "local model 400" bug).
            if status.as_u16() == 400 && is_tools_unsupported(&body) {
                // Remember it so later turns skip tools entirely.
                mark_tools_unsupported(&self.config.base_url, &self.config.model);
                let mut req2 = req.clone();
                req2.tools.clear();
                let wire2 = self.wire_for(&req2, false);
                let b2 = self.apply_headers(self.client.post(&url).json(&wire2));
                match self.send_with_retry(&url, b2, 0) {
                    Ok(r2) if r2.status().is_success() => r2,
                    Ok(r2) => {
                        let s2 = r2.status();
                        let b = r2.text().unwrap_or_default();
                        capture_http_evidence("openai", &url, s2.as_u16(), &b, &req2);
                        let snippet: String = b.trim().chars().take(400).collect();
                        return Err(map_http_err_body(&url, s2.as_u16(), &snippet));
                    }
                    Err(e) => return Err(e),
                }
            } else if (400..500).contains(&status.as_u16())
                && crate::thinking::is_thinking_rejected(&body)
            {
                // v1.1.6: mirror the streaming path, widened to any 4xx
                // (bigmodel 400 code 1210, FastAPI 422 detail, relay 40x).
                // A relay that does not forward unknown fields rejects the
                // thinking parameter; the conversation is still valid, so
                // retry once with it removed.
                tracing::warn!(
                    status = status.as_u16(),
                    "endpoint rejected the thinking parameters; retrying once with thinking suppressed"
                );
                mark_thinking_rejected(&self.config.base_url, &self.config.model);
                let req2 = Self::without_thinking(&req);
                let wire2 = self.wire_for_dialect(&req2, false, "none");
                let b2 = self.apply_headers(self.client.post(&url).json(&wire2));
                match self.send_with_retry(&url, b2, 0) {
                    Ok(r2) if r2.status().is_success() => r2,
                    Ok(r2) => {
                        let s2 = r2.status();
                        let b = r2.text().unwrap_or_default();
                        capture_http_evidence("openai", &url, s2.as_u16(), &b, &req2);
                        let snippet: String = b.trim().chars().take(400).collect();
                        return Err(map_http_err_body(&url, s2.as_u16(), &snippet));
                    }
                    Err(e) => return Err(e),
                }
            } else {
                // Surface the server's error body (e.g. llama-server's
                // "exceeds the available context size") so upstream overflow
                // detection (looks_like_context_overflow) can recover by retrying
                // with a tighter window instead of failing the task outright.
                let snippet: String = body.trim().chars().take(400).collect();
                return Err(map_http_err_body(&url, status.as_u16(), &snippet));
            }
        } else {
            resp
        };
        let resp: WireResponse = resp
            .json()
            .map_err(|e| anyhow::anyhow!("Could not parse the response ({url}): {e}"))?;

        // v1.1.6: HTTP 200 with an error object inside (one-api style relay).
        // If the error is a thinking-params rejection, retry once with thinking
        // suppressed -- exactly like the 4xx path above -- instead of failing.
        if let Some(err) = &resp.error {
            if resp.choices.is_empty() {
                let err_text = err.to_string();
                if !crate::thinking::is_thinking_rejected(&err_text) {
                    // v1.1.6 (review #13): the gateway said exactly what went
                    // wrong; dying with "Empty chat response" throws that away.
                    // An unrelated 200-with-error is terminal (no retry).
                    let snippet: String = err_text.trim().chars().take(400).collect();
                    return Err(map_http_err_body(&url, 200, &snippet));
                }
                tracing::warn!(
                    status = 200,
                    "endpoint answered 200 with a thinking-rejection error; retrying once with thinking suppressed"
                );
                mark_thinking_rejected(&self.config.base_url, &self.config.model);
                let req2 = Self::without_thinking(&req);
                let wire2 = self.wire_for_dialect(&req2, false, "none");
                let b2 = self.apply_headers(self.client.post(&url).json(&wire2));
                match self.send_with_retry(&url, b2, 0) {
                    Ok(r2) if r2.status().is_success() => {
                        let resp2: WireResponse = r2.json().map_err(|e| {
                            anyhow::anyhow!("Could not parse the response ({url}): {e}")
                        })?;
                        if let Some(e2) = &resp2.error {
                            if resp2.choices.is_empty() {
                                let snippet: String = e2.to_string().chars().take(400).collect();
                                return Err(map_http_err_body(&url, 200, &snippet));
                            }
                        }
                        let choice2 = first_choice(resp2.choices)?;
                        let stop2 = choice2
                            .finish_reason
                            .as_deref()
                            .map(|raw| self.normalized_finish_reason(Some(raw)));
                        return finish_chat_from_choice(&url, choice2, resp2.usage, stop2);
                    }
                    Ok(r2) => {
                        let s2 = r2.status();
                        let b = r2.text().unwrap_or_default();
                        capture_http_evidence("openai", &url, s2.as_u16(), &b, &req2);
                        let snippet: String = b.trim().chars().take(400).collect();
                        return Err(map_http_err_body(&url, s2.as_u16(), &snippet));
                    }
                    Err(e) => return Err(e),
                }
            }
        };

        let choice = first_choice(resp.choices)?;
        // v3.0 R11-A: capture the stop reason before `choice` is taken apart.
        // Absent means "the provider reported nothing", which is `None` — not
        // an invented `Stop`.
        let stop_reason = choice
            .finish_reason
            .as_deref()
            .map(|raw| self.normalized_finish_reason(Some(raw)));

        // v1.0.61: some models emit a nameless/empty tool call alongside prose.
        // Executing it produces a bogus "Unknown tool ''" result; drop it before
        // it reaches the agent loop (the turn's text still streams normally).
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

        // Strip <think>...</think> tags from content (MiniMax/others).
        let content = choice.message.content.unwrap_or_default();
        let content = strip_think_tags(&content);

        Ok(ChatResponse {
            content,
            tool_calls,
            usage: resp.usage.map(|u| crate::provider::TokenUsage {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                // v1.1.22: real cache counters (see WireUsage::cache_read).
                cache_read_tokens: u.cache_read(),
                cache_creation_tokens: u.cache_creation(),
            }),
            stop_reason,
        })
    }
}

impl OpenAIProvider {
    /// A copy of `req` with every thinking-related field cleared.
    ///
    /// Used when an endpoint answers 400 and its body blames a thinking
    /// parameter (typically a relay that does not forward unknown fields). The
    /// conversation itself was fine — only the dialect was wrong — so retrying
    /// without it is far better than failing the turn.
    pub(super) fn without_thinking(req: &ChatRequest) -> ChatRequest {
        let mut r = req.clone();
        r.reasoning = false;
        r.reasoning_effort = None;
        r
    }

    /// v3.0 W2/K-03: hand a DEGRADED non-stream answer to the live consumer.
    ///
    /// A fallback `ChatResponse` can carry `tool_calls` as well as text — a local
    /// model that ignores `stream=true` answers a plain JSON body, and that body
    /// is a perfectly normal completion. Emitting only the text (the behaviour
    /// before K-03) silently DROPPED the call, so the turn spun with no tool ever
    /// executed. Reset first (the UI may already show partial tokens from the
    /// dead stream), then the text, then the call — the same order and shape
    /// `chat_stream_fallback` produces for the non-live path.
    pub(super) fn emit_degraded_answer(
        resp: ChatResponse,
        on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
    ) {
        let has_text = !resp.content.is_empty();
        let has_tools = !resp.tool_calls.is_empty();
        // v3.1.1 (P1-8): the non-streaming reply carries a normalized stop
        // reason (e.g. `length` when max_tokens cut it off). Dropping it made a
        // truncated degraded answer look like a normal finish, so the loop
        // never continued or flagged it.
        let stop_reason = resp.stop_reason.clone();
        if !has_text && !has_tools && stop_reason.is_none() {
            return;
        }
        if has_text || has_tools {
            on_chunk(&crate::provider::StreamChunk::reset());
        }
        if has_text {
            let mut chunk = crate::provider::StreamChunk::text(resp.content);
            chunk.usage = resp.usage;
            on_chunk(&chunk);
        }
        if has_tools {
            let mut chunk = crate::provider::StreamChunk::tool(resp.tool_calls);
            // Tool-only answer (the K-03 case): the usage must still travel.
            if !has_text {
                chunk.usage = resp.usage;
            }
            on_chunk(&chunk);
        }
        if let Some(reason) = stop_reason {
            on_chunk(&crate::provider::StreamChunk::finish(reason.as_wire()));
        }
    }

    /// Non-streaming fallback for chat_stream (returns one or two chunks).
    ///
    /// `first_attempt` is how many attempts of this payload were already sent
    /// (v3.0 R14-B): 1 when the SSE open is why we are here, 0 when the stream
    /// opened and misbehaved afterwards.
    pub(super) fn chat_stream_fallback(
        &self,
        req: &ChatRequest,
        first_attempt: u32,
    ) -> anyhow::Result<Vec<crate::provider::StreamChunk>> {
        let resp = self.chat_from(req.clone(), first_attempt)?;
        // v3.1.1 (P1-8): keep the normalized stop reason on the fallback path,
        // exactly like ModelProvider::chat_stream's default implementation
        // does. Without it a `finish_reason:"length"` reply looked finished.
        let stop_reason = resp.stop_reason.clone();
        let mut chunks = Vec::new();
        if !resp.content.is_empty() {
            let mut c = crate::provider::StreamChunk::text(resp.content);
            c.usage = resp.usage;
            chunks.push(c);
        }
        if !resp.tool_calls.is_empty() {
            chunks.push(crate::provider::StreamChunk::tool(resp.tool_calls));
        }
        if chunks.is_empty() {
            let mut c = crate::provider::StreamChunk::text("");
            c.usage = resp.usage;
            chunks.push(c);
        }
        if let Some(reason) = stop_reason {
            if let Some(last) = chunks.last_mut() {
                last.finish_reason = Some(reason.as_wire());
            }
        }
        Ok(chunks)
    }
}
