use super::*;

impl SseFailure {
    /// Did the caller (or the user) already see part of this answer?
    pub(super) fn has_partial(&self) -> bool {
        self.delivered || !self.chunks.is_empty()
    }
}

/// Accumulator-level failures are always "nothing deliverable yet", so a bare
/// message converts straight into a non-partial SseFailure.
impl From<String> for SseFailure {
    fn from(message: String) -> Self {
        Self {
            chunks: Vec::new(),
            delivered: false,
            message,
        }
    }
}

/// Parse a blocking `reqwest::blocking::Response` body as an OpenAI SSE stream.
///
/// Accumulates tool-call pieces by index until complete; emits text deltas as
/// they arrive (reasoning_content is preserved as reflection). Returns chunks.
/// H1: a mid-stream read error is an Err (truncated streams must not be
/// treated as a clean, complete answer).
pub(super) fn parse_sse_stream(
    mut reader: ChannelReader,
) -> Result<(Vec<crate::provider::StreamChunk>, bool), SseFailure> {
    let mut acc = SseAccumulator::default();
    let mut utf8 = Utf8Accumulator::new();
    let mut line_buf = String::new();
    // v1.0.9: overall deadline guards against a server that never sends bytes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(overall_read_secs());
    loop {
        // P-fix (Stop): honor the global cancel flag between reads so Stop can
        // interrupt a long streaming generation promptly instead of waiting for
        // the stream to end (or the request timeout). Return the partial
        // chunks already accumulated so already-streamed text isn't lost.
        if crate::process_registry::is_cancel_requested_here() {
            let _ = utf8.finish();
            if !line_buf.is_empty() {
                let line = std::mem::take(&mut line_buf);
                let _ = acc.push_line(&line);
            }
            let saw_data = acc.saw_data;
            return acc.finish().map(|chunks| (chunks, saw_data));
        }
        let bytes = match reader.read_idle(std::time::Duration::from_millis(CANCEL_POLL_MS)) {
            // Data arrived.
            Ok(Some(bytes)) => bytes,
            // EOF — clean end of stream.
            Ok(None) => break,
            Err(ReadIdleError::Idle) => {
                // v1.0.68: the read is now a short POLL, not a 60s block, so
                // Stop is noticed within ~200ms even while the model is
                // thinking and the byte stream is completely silent. Before
                // this, `read_idle(60s)` parked here for a full minute and the
                // Stop button appeared to do nothing.
                // v1.0.9: idle timeout is "soft" — re-check Stop, and if the
                // user hasn't cancelled, keep waiting (up to the overall bound)
                // instead of failing a legitimately slow / thinking model.
                if crate::process_registry::is_cancel_requested_here() {
                    let _ = utf8.finish();
                    if !line_buf.is_empty() {
                        let line = std::mem::take(&mut line_buf);
                        let _ = acc.push_line(&line);
                    }
                    let saw_data = acc.saw_data;
                    return acc.finish().map(|chunks| (chunks, saw_data));
                }
                if std::time::Instant::now() >= deadline {
                    let chunks = acc.finish().unwrap_or_default();
                    return Err(SseFailure {
                        chunks,
                        delivered: false,
                        message: format!(
                            "the stream went silent for {overall}s — the provider stopped                              sending bytes without finishing the answer",
                            overall = overall_read_secs()
                        ),
                    });
                }
                continue;
            }
            Err(ReadIdleError::Io(e)) => {
                if crate::process_registry::is_cancel_requested_here() {
                    let _ = utf8.finish();
                    if !line_buf.is_empty() {
                        let line = std::mem::take(&mut line_buf);
                        let _ = acc.push_line(&line);
                    }
                    let saw_data = acc.saw_data;
                    return acc.finish().map(|chunks| (chunks, saw_data));
                }
                let chunks = acc.finish().unwrap_or_default();
                return Err(SseFailure {
                    chunks,
                    delivered: false,
                    message: format!("SSE stream read error mid-response: {e}"),
                });
            }
        };
        let text = utf8.push(&bytes);
        for ch in text.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut line_buf);
                if !acc.push_line(&line) {
                    let saw_data = acc.saw_data;
                    return acc.finish().map(|chunks| (chunks, saw_data));
                }
            } else if ch != '\r' {
                line_buf.push(ch);
            }
        }
    }
    // Flush the final line (no trailing newline).
    if !line_buf.is_empty() {
        let line = std::mem::take(&mut line_buf);
        let _ = acc.push_line(&line);
    }
    let _ = utf8.finish();
    let saw_data = acc.saw_data;
    acc.finish().map(|chunks| (chunks, saw_data))
}

/// P-fix (first token): incremental SSE parse. Same parsing as `parse_sse_stream`, but
/// text/tool-chunk emissions are forwarded to `on_chunk` immediately as each
/// SSE line is decoded, so the UI shows the first token without waiting for the
/// whole stream to finish. Returns Err on a mid-stream read error (truncated
/// streams must not be treated as clean answers).
pub(super) fn parse_sse_stream_live(
    mut reader: ChannelReader,
    on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
) -> Result<bool, SseFailure> {
    let mut acc = SseAccumulator::default();
    let mut utf8 = Utf8Accumulator::new();
    let mut line_buf = String::new();
    // v1.0.9: overall deadline guards against a server that never sends bytes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(overall_read_secs());
    loop {
        if crate::process_registry::is_cancel_requested_here() {
            // Stop: forward whatever has been parsed so far, then end.
            for c in acc.drain_live() {
                on_chunk(&c);
            }
            return Ok(acc.saw_data);
        }
        let bytes = match reader.read_idle(std::time::Duration::from_millis(CANCEL_POLL_MS)) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => break,
            Err(ReadIdleError::Idle) => {
                // v1.0.68: short poll (200ms) instead of a 60s block, so Stop
                // is honoured promptly even while the model is silent.
                // v1.0.9: idle timeout is "soft" — re-check Stop and keep
                // waiting (up to the overall bound) for slow/thinking models.
                if crate::process_registry::is_cancel_requested_here() {
                    for c in acc.drain_live() {
                        on_chunk(&c);
                    }
                    return Ok(acc.saw_data);
                }
                if std::time::Instant::now() >= deadline {
                    for c in acc.drain_live() {
                        on_chunk(&c);
                    }
                    on_chunk(&crate::provider::StreamChunk::truncated(
                        "stream went silent before the answer finished",
                    ));
                    return Ok(acc.saw_data);
                }
                continue;
            }
            Err(ReadIdleError::Io(e)) => {
                if crate::process_registry::is_cancel_requested_here() {
                    for c in acc.drain_live() {
                        on_chunk(&c);
                    }
                    return Ok(acc.saw_data);
                }
                // v1.0.71: text already rendered must not be discarded and the
                // prompt must not be re-billed. Flush what is buffered, flag
                // the truncation, and return.
                for c in acc.drain_live() {
                    on_chunk(&c);
                }
                on_chunk(&crate::provider::StreamChunk::truncated(format!(
                    "stream read error mid-response: {e}"
                )));
                return Ok(acc.saw_data);
            }
        };
        let text = utf8.push(&bytes);
        for ch in text.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut line_buf);
                if !acc.push_line(&line) {
                    {
                        let chunks = acc.drain_live_final()?;
                        for c in chunks {
                            on_chunk(&c);
                        }
                    }
                    return Ok(acc.saw_data);
                }
                // Forward any newly parsed chunks immediately (true streaming).
                for c in acc.drain_live() {
                    on_chunk(&c);
                }
            } else if ch != '\r' {
                line_buf.push(ch);
            }
        }
    }
    if !line_buf.is_empty() {
        let line = std::mem::take(&mut line_buf);
        let _ = acc.push_line(&line);
    }
    let _ = utf8.finish();
    let saw_data = acc.saw_data;
    {
        let chunks = acc.drain_live_final()?;
        for c in chunks {
            on_chunk(&c);
        }
    }
    Ok(saw_data)
}

impl Utf8Accumulator {
    pub(super) fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Push a byte chunk; returns the complete UTF-8 text decoded so far. Any
    /// trailing incomplete multi-byte sequence is buffered for the next push.
    /// Genuinely invalid bytes are consumed as U+FFFD so they can never wedge
    /// the buffer (previously they were left in `pending` forever, which grew
    /// without bound AND stopped all further text from being emitted).
    pub(super) fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(s) => {
                    out.push_str(s);
                    self.pending.clear();
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.pending[..valid]));
                    match e.error_len() {
                        Some(bad) => {
                            // Consume the invalid bytes as a replacement char and
                            // keep decoding the remainder of this chunk.
                            out.push('\u{FFFD}');
                            self.pending.drain(..valid + bad);
                        }
                        None => {
                            // Incomplete trailing sequence — keep it buffered.
                            self.pending.drain(..valid);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    pub(super) fn finish(self) -> String {
        String::from_utf8_lossy(&self.pending).into_owned()
    }
}

impl std::fmt::Display for StreamOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamOpenError::Transport(m) => write!(f, "transport: {m}"),
            StreamOpenError::Http(s, b) => write!(f, "HTTP {s}: {b}"),
        }
    }
}

/// Open a streaming (SSE) response on a dedicated async runtime and forward raw
/// byte chunks over a channel.
///
/// This is the ONLY reliable way to CANCEL a streaming HTTP request with reqwest
/// 0.12: the worker polls the global Stop flag and, when set (or when the
/// receiver is dropped), drops the response — which closes the connection so a
/// local server aborts generation immediately. The previous blocking reader had
/// no per-read timeout, so it stayed parked in `read()` until the full 600s
/// timeout: Stop appeared to do nothing and the model kept burning CPU/RAM.
pub(super) fn spawn_abortable_stream(
    url: String,
    body: Value,
    api_key: Option<String>,
    timeout_secs: u64,
    open_tx: std::sync::mpsc::Sender<Result<(), StreamOpenError>>,
) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let headers = match api_key {
        Some(k) => vec![("Authorization".to_string(), format!("Bearer {k}"))],
        None => Vec::new(),
    };
    spawn_abortable_stream_with_headers(url, body, headers, timeout_secs, open_tx)
}

/// v1.0.113: the streaming transport is protocol-agnostic. Anthropic needs
/// `x-api-key` + `anthropic-version`, Gemini needs `x-goog-api-key`; both reuse
/// the same abortable reader so Stop still cancels a live generation.
pub(crate) fn spawn_abortable_stream_with_headers(
    url: String,
    body: Value,
    headers: Vec<(String, String)>,
    timeout_secs: u64,
    open_tx: std::sync::mpsc::Sender<Result<(), StreamOpenError>>,
) -> std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("sse-async-reader".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = open_tx.send(Err(StreamOpenError::Transport(format!("runtime: {e}"))));
                    return;
                }
            };
            rt.block_on(async move {
                // v1.0.71: a TOTAL timeout on a streaming response kills
                // long-but-healthy generations. Use a connect timeout plus a
                // per-read timeout instead: a max-effort reasoning stream is
                // alive as long as deltas keep arriving, no matter how long it
                // runs in total.
                let _ = timeout_secs; // retained for signature compatibility
                let client = match crate::net::async_builder_for("provider:openai", &url)
                    .connect_timeout(std::time::Duration::from_secs(30))
                    .read_timeout(std::time::Duration::from_secs(stream_read_timeout_secs()))
                    .pool_idle_timeout(std::time::Duration::from_secs(90))
                    .build()
                {
                    Ok(c) => c,
                    Err(e) => {
                        let _ =
                            open_tx.send(Err(StreamOpenError::Transport(format!("client: {e}"))));
                        return;
                    }
                };
                let mut rb = client.post(&url).json(&body);
                for (name, value) in &headers {
                    rb = rb.header(name.as_str(), value.as_str());
                }
                let mut resp = match rb.send().await {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = open_tx.send(Err(StreamOpenError::Transport(e.to_string())));
                        return;
                    }
                };
                let status = resp.status();
                if !status.is_success() {
                    let b = resp.text().await.unwrap_or_default();
                    let _ = open_tx.send(Err(StreamOpenError::Http(status.as_u16(), b)));
                    return;
                }
                let _ = open_tx.send(Ok(()));
                drop(open_tx);
                // v1.0.117 (post-review P2): the consumer used to own the idle
                // deadline, but the liveness probe below means it never sees an
                // Idle tick any more. The deadline is enforced HERE, where the
                // bytes actually arrive (or do not).
                let idle_bound = std::time::Duration::from_secs(overall_read_secs());
                let mut last_data = std::time::Instant::now();
                loop {
                    // Stop pressed → break, dropping `resp` closes the connection.
                    if crate::process_registry::is_cancel_requested_here() {
                        break;
                    }
                    match tokio::time::timeout(std::time::Duration::from_millis(200), resp.chunk())
                        .await
                    {
                        Err(_) => {
                            // v1.0.117: liveness probe, in addition to Stop.
                            //
                            // The caller resets the global cancel flag as soon
                            // as the stream returns, and this thread only wakes
                            // every 200 ms — so a flag check alone leaves the
                            // upstream request running after Stop (a local
                            // model kept generating for the rest of its turn).
                            // A send that FAILS proves the consumer is gone,
                            // which cannot race. An empty chunk is a no-op for
                            // every SSE consumer (the line splitter ignores it).
                            if tx.send(Ok(Vec::new())).is_err() {
                                break;
                            }
                            if last_data.elapsed() > idle_bound {
                                let _ = tx.send(Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    format!(
                                        "no bytes from the provider for {}s (idle limit)",
                                        idle_bound.as_secs()
                                    ),
                                )));
                                break;
                            }
                            continue; // no chunk yet (model evaluating) — re-check Stop
                        }
                        Ok(Ok(Some(bytes))) => {
                            last_data = std::time::Instant::now();
                            if tx.send(Ok(bytes.to_vec())).is_err() {
                                break; // receiver dropped → abort
                            }
                        }
                        Ok(Ok(None)) => break,
                        Ok(Err(e)) => {
                            let _ = tx.send(Err(std::io::Error::other(e.to_string())));
                            break;
                        }
                    }
                }
            });
        });
    rx
}

impl ChannelReader {
    /// Wrap a byte-chunk receiver (produced by `spawn_abortable_stream`).
    pub(crate) fn from_receiver(rx: std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>) -> Self {
        Self { rx, done: false }
    }

    /// Wait up to `idle` for the next byte chunk.
    /// - `Ok(Some(bytes))` — data arrived
    /// - `Ok(None)` — end of stream
    /// - `Err(ReadIdleError::Idle)` — nothing arrived within the window
    /// - `Err(ReadIdleError::Io(e))` — the socket errored
    pub(crate) fn read_idle(
        &mut self,
        idle: std::time::Duration,
    ) -> Result<Option<Vec<u8>>, ReadIdleError> {
        if self.done {
            return Ok(None);
        }
        match self.rx.recv_timeout(idle) {
            Ok(Ok(bytes)) => Ok(Some(bytes)),
            Ok(Err(e)) => {
                self.done = true;
                Err(ReadIdleError::Io(e))
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(ReadIdleError::Idle),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                self.done = true;
                Ok(None)
            }
        }
    }
}

/// Streaming SSE accumulator: feeds lines into this struct and finishes to get
/// chunks. Kept as a pure data structure so it can be unit-tested without a
/// network response.
/// Extract `<think>...</think>` tags from streaming content.
/// Returns (thinking_text, answer_text). Handles partial tags across chunks.
pub(super) fn extract_think_tags(state: &mut ThinkState, input: &str) -> (String, String) {
    let mut thinking = String::new();
    let mut answer = String::new();
    // v3.0.6 (P1): a tag split across two deltas ("<thi" then "nk>") used to LEAK
    // into the visible answer. The first half matched no complete tag, so it was
    // emitted as answer text; the second half then arrived inside a tag the
    // parser had never opened, so the whole chain of thought followed it out.
    // Hold back the longest suffix that could still become a tag, and prepend it
    // to the next delta.
    let mut buf = std::mem::take(&mut state.pending);
    buf.push_str(input);
    let hold = partial_tag_suffix(&buf);
    let split_at = buf.len() - hold;
    state.pending = buf[split_at..].to_string();
    let mut remaining: &str = &buf[..split_at];

    // If we were outside a think tag, look for opening tag
    if !state.in_think {
        if let Some(pos) = remaining.find("<think>") {
            // Text before the tag is answer
            answer.push_str(&remaining[..pos]);
            remaining = &remaining[pos + 7..]; // len("<think>") = 7
            state.in_think = true;
        } else {
            // No tag found — all answer
            answer.push_str(remaining);
            return (thinking, answer);
        }
    }

    // Inside think tag — look for closing tag
    loop {
        if let Some(pos) = remaining.find("</think>") {
            thinking.push_str(&remaining[..pos]);
            remaining = &remaining[pos + 8..]; // len("</think>") = 8
            state.in_think = false;
            // After closing tag, check for more answer text or another opening tag
            if let Some(pos2) = remaining.find("<think>") {
                answer.push_str(&remaining[..pos2]);
                remaining = &remaining[pos2 + 7..];
                state.in_think = true;
            } else {
                answer.push_str(remaining);
                break;
            }
        } else {
            // No closing tag yet — all remaining is partial thinking
            thinking.push_str(remaining);
            break;
        }
    }

    (thinking, answer)
}

/// Length of the longest suffix of `s` that is a proper prefix of an opening or
/// closing think tag.
///
/// Only a suffix that starts like a tag can match, so ordinary trailing text is
/// never held back.
pub(super) fn partial_tag_suffix(s: &str) -> usize {
    const TAGS: [&str; 2] = ["<think>", "</think>"];
    let bytes = s.as_bytes();
    let mut best = 0usize;
    for tag in TAGS {
        let max = tag.len().min(bytes.len());
        for len in 1..max {
            if bytes[bytes.len() - len..] == tag.as_bytes()[..len] {
                best = best.max(len);
            }
        }
    }
    best
}

/// Strip all `<think>...</think>` tags from a complete response string (non-streaming).
pub(super) fn strip_think_tags(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut remaining = s;
    while let Some(start) = remaining.find("<think>") {
        result.push_str(&remaining[..start]);
        remaining = &remaining[start + 7..];
        match remaining.find("</think>") {
            Some(end) => remaining = &remaining[end + 8..],
            None => {
                // v3.0.6 (P1): an unterminated thought is still a thought. The
                // old code fell through to the tail append, so a model that
                // closed the stream mid-reasoning had its chain of thought
                // presented as the final answer.
                remaining = "";
                break;
            }
        }
    }
    result.push_str(remaining);
    result
}

/// Does this payload look like the BEGINNING of a JSON document?
///
/// v1.0.104 (audit P-E): used to tell a split payload (which must be held
/// until its second half arrives) from a keep-alive line (which is skipped).
/// A JSON payload always starts with `{` or `[`.
pub(super) fn looks_like_json(payload: &str) -> bool {
    let p = payload.trim_start();
    p.starts_with('{') || p.starts_with('[')
}

impl SseAccumulator {
    /// Process one SSE line. Returns `false` when the stream ended ([DONE]).
    pub(super) fn push_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            // v1.0.104 (audit P-E): a blank line dispatches the event, so a
            // half-collected payload gets its last chance to parse.
            self.flush_pending_data();
            return true;
        }
        // Only `data:` lines carry payload; comment lines (`:`) are ignored.
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return true;
        };
        let payload = payload.trim();
        self.saw_data = true;
        if payload == "[DONE]" {
            self.saw_done = true;
            self.flush_pending_data();
            return false;
        }
        // Opt-in diagnostic: record any chunk that carries reasoning/thinking so
        // the log shows whether the provider actually streams chain-of-thought.
        if (payload.contains("reasoning") || payload.contains("thinking"))
            && std::env::var("CLOSE_DEBUG_WIRE")
                .map(|v| v == "1")
                .unwrap_or(false)
        {
            wire_debug_append(&format!("[RESPONSE] {payload}"));
        }
        if self.pending_data.is_empty() {
            if self.handle_payload(payload) {
                return true;
            }
            // Not JSON on its own. It may be the FIRST HALF of a payload the
            // provider split across two `data:` lines — hold on to it until the
            // next line completes it. A keep-alive (`data: ping`) does not
            // look like JSON and is skipped, exactly as before.
            if looks_like_json(payload) {
                self.pending_data.push_str(payload);
            }
            return true;
        }
        // v1.0.104 (audit P-E): a continuation line. The SSE spec joins the
        // halves with a newline; a provider that split in the middle of a
        // token needs them glued without one. Both are tried.
        let mut joined = String::with_capacity(self.pending_data.len() + payload.len() + 1);
        joined.push_str(&self.pending_data);
        joined.push('\n');
        joined.push_str(payload);
        if self.handle_payload(&joined) {
            self.pending_data.clear();
            return true;
        }
        let mut glued = String::with_capacity(self.pending_data.len() + payload.len());
        glued.push_str(&self.pending_data);
        glued.push_str(payload);
        if self.handle_payload(&glued) {
            self.pending_data.clear();
            return true;
        }
        // The continuation is not JSON either. If the new line stands alone as
        // JSON it is a NEW event and the pending half is malformed — keep the
        // stream alive instead of losing the good event.
        if self.handle_payload(payload) {
            self.pending_data.clear();
            return true;
        }
        self.pending_data = joined;
        true
    }

    /// Parse one `data:` payload and fold it into the accumulator.
    ///
    /// Returns `false` only when the payload is not JSON at all (a keep-alive
    /// or a half event); a JSON payload we do not understand is skipped
    /// without degrading the stream.
    pub(super) fn handle_payload(&mut self, payload: &str) -> bool {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(payload) else {
            // keep-alive / ping / partial line — skip, never degrade the stream.
            return false;
        };
        // v3.0.6 (P1): a provider can report a mid-stream failure as a JSON frame
        // (`{"error":{...}}`, or `{"type":"error","message":"..."}`) instead of a
        // transport error. Such a frame has no choices, so it used to deserialise
        // into an EMPTY response and be skipped: a failed stream looked like a
        // successful turn that produced nothing.
        let frame_error = json
            .get("error")
            .filter(|e| !e.is_null())
            .map(|e| e.to_string())
            .or_else(|| {
                let kind = json.get("type").and_then(|t| t.as_str()).unwrap_or("");
                let msg = json.get("message").and_then(|m| m.as_str()).unwrap_or("");
                (kind == "error" && !msg.is_empty()).then(|| msg.to_string())
            });
        let Ok(sse) = serde_json::from_value::<SseResponse>(json) else {
            // v3.1.2 (P2-16): a string-shaped error frame ({"error":"..."})
            // fails SseResponse deserialisation (its error field is an object).
            // That used to return early BEFORE frame_error was recorded, so the
            // failure was skipped and the following [DONE] made a truncated or
            // empty response look like Ok. Record it first, then skip.
            if let Some(e) = frame_error {
                self.stream_error = Some(e.chars().take(240).collect());
            }
            return true;
        };
        // Two shapes of "the provider says this request failed", both kept:
        // a raw frame (json.error / {type:error,message}) and a typed SseResponse
        // field. Either one must fail the stream instead of reading as an empty
        // successful chunk.
        if let Some(e) = frame_error {
            self.stream_error = Some(e.chars().take(240).collect());
        }
        // v3.0.6 (P0-2): an in-stream error event is a FAILED request, not an
        // empty chunk. Before this it fell through the empty-choices path and
        // vanished, so the text printed so far was returned as a whole answer.
        if let Some(error) = sse.error {
            let message = error.describe();
            tracing::warn!(error = %message, "SSE stream reported an error event");
            if self.stream_error.is_none() {
                self.stream_error = Some(message);
            }
            return true;
        }
        // P26: the final chunk's `usage` wins (providers emit it only once).
        if let Some(u) = sse.usage {
            self.usage = Some(crate::provider::TokenUsage {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                cache_read_tokens: u.cache_read(),
                cache_creation_tokens: u.cache_creation(),
            });
        }
        for choice in sse.choices {
            // Capture the terminal `finish_reason` (e.g. "length") before the
            // delta is moved out of the choice.
            if let Some(fr) = choice.finish_reason {
                if !fr.is_empty() {
                    // v1.0.104 (audit P-C): the RAW reason stays in the chunk
                    // (the chunk type belongs to the agent layer); the
                    // normalised value is kept next to it.
                    self.stop_reason = Some(crate::provider::normalize_stop_reason(Some(&fr)));
                    self.finish_reason = Some(fr);
                }
            }
            let delta = choice.delta;
            // Text content delta — flush immediately for true token streaming.
            if let Some(t) = delta.content {
                if !t.is_empty() {
                    // MiniMax/others: extract <think>...</think> tags from content.
                    // Thinking goes to reflect_buf, answer goes to text_buf.
                    let (thinking, answer) = extract_think_tags(&mut self.think_state, &t);
                    if !thinking.is_empty() {
                        self.reflect_buf.push_str(&thinking);
                        if self.reflect_buf.len() >= 8 {
                            self.flush_reflection();
                        }
                    }
                    if !answer.is_empty() {
                        self.text_buf.push_str(&answer);
                        self.flush_text();
                    }
                }
            }
            // P10 task 7: preserve chain-of-thought as reflection chunks
            // instead of discarding it (DeepSeek V4 chain-of-thought). We accept
            // reasoning_content / reasoning / thinking so an endpoint using a
            // different field name still surfaces its thinking.
            let mut refl = String::new();
            if let Some(r) = delta.reasoning_content.as_deref() {
                refl.push_str(r);
            }
            if let Some(r) = delta.reasoning.as_ref() {
                refl.push_str(&reasoning_text(r));
            }
            if let Some(r) = delta.thinking.as_ref() {
                refl.push_str(&reasoning_text(r));
            }
            if !refl.is_empty() {
                self.reflect_buf.push_str(&refl);
                if self.reflect_buf.len() >= 8 {
                    self.flush_reflection();
                }
            }
            // Tool call pieces: accumulate by index.
            for piece in delta.tool_calls {
                let index = self.tool_index_for(&piece);
                {
                    let entry = self.tool_acc.entry(index).or_default();
                    if !piece.id.is_empty() {
                        entry.id = piece.id;
                    }
                    if let Some(f) = piece.function {
                        if !f.name.is_empty() {
                            // v1.0.104 (audit P-B): a name that arrives in a LATER
                            // delta attaches to the entry that already holds the
                            // id and the arguments — the call is emitted when the
                            // name is there, not dropped as "nameless".
                            entry
                                .function
                                .get_or_insert_with(SseToolCallFunction::default)
                                .name
                                .push_str(&f.name);
                        }
                        if !f.arguments.is_empty() {
                            entry
                                .function
                                .get_or_insert_with(SseToolCallFunction::default)
                                .arguments
                                .push_str(&f.arguments);
                        }
                    }
                }
                // v1.0.132: the moment the NAME is known the UI can show a
                // skeleton card. Announce name + generated argument BYTES only
                // — never a parsed preview of a half-written JSON document.
                let (name_now, id_now, bytes_now) = match self.tool_acc.get(&index) {
                    Some(entry) => (
                        entry
                            .function
                            .as_ref()
                            .map(|f| f.name.clone())
                            .unwrap_or_default(),
                        if entry.id.is_empty() {
                            None
                        } else {
                            Some(entry.id.clone())
                        },
                        entry
                            .function
                            .as_ref()
                            .map(|f| f.arguments.len())
                            .unwrap_or(0),
                    ),
                    None => (String::new(), None, 0),
                };
                if !name_now.is_empty() {
                    let now = std::time::Instant::now();
                    let throttle =
                        crate::provider::PreparingThrottle::for_call(&mut self.prep, index);
                    if throttle.should_emit(bytes_now, now) {
                        self.chunks
                            .push(crate::provider::StreamChunk::preparing_calls(vec![
                                crate::provider::PreparingCall {
                                    index,
                                    id: id_now,
                                    name: name_now,
                                    args_bytes: bytes_now,
                                },
                            ]));
                    }
                }
            }
        }
        true
    }

    /// v1.0.104 (audit P-A): which tool call does a streaming piece belong to?
    ///
    /// The OpenAI protocol numbers the calls (`index`), but several vendors
    /// omit it. Every omitted index used to land on 0, so two calls of one
    /// turn merged into a single one: the names concatenated, the arguments
    /// glued into invalid JSON and the tool finally ran with `{}`.
    ///
    /// A piece WITHOUT a usable index therefore starts a NEW call when it
    /// contradicts the current one — a different id, or a second name that
    /// arrives together with arguments — and continues it otherwise. That is
    /// also what lets a name that arrives in a later delta attach to the entry
    /// that already holds the id and the arguments (audit P-B): a piece that
    /// carries nothing but a name continues the current call's name.
    pub(super) fn tool_index_for(&mut self, piece: &SseToolCallPiece) -> usize {
        if let Some(index) = piece.index {
            // An explicit index is authoritative — keep the allocator ahead
            // of it so a later fresh index can never collide.
            if index >= self.next_tool_index {
                self.next_tool_index = index + 1;
            }
            self.current_tool_index = Some(index);
            return index;
        }
        let contradicts = match self.current_tool_index {
            Some(idx) => {
                let entry = self.tool_acc.get(&idx);
                let entry_id = entry.map(|e| e.id.as_str()).unwrap_or("");
                let entry_name = entry
                    .and_then(|e| e.function.as_ref())
                    .map(|f| f.name.as_str())
                    .unwrap_or("");
                let piece_name = piece
                    .function
                    .as_ref()
                    .map(|f| f.name.as_str())
                    .unwrap_or("");
                let piece_args = piece
                    .function
                    .as_ref()
                    .map(|f| !f.arguments.is_empty())
                    .unwrap_or(false);
                // A different id is a different call, full stop.
                let id_differs =
                    !piece.id.is_empty() && !entry_id.is_empty() && piece.id != entry_id;
                // A second NAME that also carries arguments (or an id) is the
                // start of another call. A name on its own continues the
                // current call's name (the provider split it in two).
                let name_repeats = !piece_name.is_empty()
                    && !entry_name.is_empty()
                    && (piece_args || !piece.id.is_empty());
                id_differs || name_repeats
            }
            None => false,
        };
        let index = if contradicts {
            let fresh = self.next_tool_index;
            self.next_tool_index += 1;
            fresh
        } else {
            match self.current_tool_index {
                Some(idx) => idx,
                None => {
                    let fresh = self.next_tool_index;
                    self.next_tool_index += 1;
                    fresh
                }
            }
        };
        self.current_tool_index = Some(index);
        index
    }

    /// v1.0.104 (audit P-E): try to parse the half-collected payload one last
    /// time. If it still is not JSON it is skipped — never a panic.
    pub(super) fn flush_pending_data(&mut self) {
        if self.pending_data.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_data);
        if !self.handle_payload(&pending) {
            tracing::debug!("skipping a non-JSON SSE data payload");
        }
    }

    pub(super) fn flush_text(&mut self) {
        if !self.text_buf.is_empty() {
            self.chunks
                .push(crate::provider::StreamChunk::text(std::mem::take(
                    &mut self.text_buf,
                )));
        }
    }

    pub(super) fn flush_reflection(&mut self) {
        if !self.reflect_buf.is_empty() {
            self.chunks
                .push(crate::provider::StreamChunk::reflection(std::mem::take(
                    &mut self.reflect_buf,
                )));
        }
    }

    /// Emit the terminal `finish_reason` (if any) as its own chunk so the agent
    /// loop can detect a length-truncated turn. At most once per stream.
    pub(super) fn flush_finish(&mut self) {
        if let Some(reason) = self.finish_reason.take() {
            // v1.0.104 (audit P-C): the RAW reason travels in the chunk; the
            // normalised one is what the agent loop will consult.
            if let Some(normalized) = self.stop_reason.take() {
                tracing::debug!(raw = %reason, normalized = ?normalized, "stream finished");
            }
            self.chunks
                .push(crate::provider::StreamChunk::finish(reason));
        }
    }

    /// P-fix (first token): take the chunks emitted so far and clear them, so the live
    /// parser can forward them to the UI as soon as they arrive instead of
    /// waiting for the whole stream.
    pub(super) fn drain_live(&mut self) -> Vec<crate::provider::StreamChunk> {
        self.flush_text();
        self.flush_reflection();
        let out = std::mem::take(&mut self.chunks);
        if !out.is_empty() {
            self.live_emitted = true;
        }
        out
    }

    /// P-fix (critical): at stream END the live parser must also emit the
    /// fully-accumulated tool calls — `drain_live` deliberately ignores them
    /// mid-stream (a call may still be arriving), but if we never flush them at
    /// the end they are LOST and the agent sees an empty tool_calls even though
    /// the model requested tools. This was the root cause of "agent says one
    /// sentence and stops": DeepSeek called read_file/glob_files, the streaming
    /// parser dropped the call, and the agent settled on text-only.
    pub(super) fn drain_live_final(
        &mut self,
    ) -> Result<Vec<crate::provider::StreamChunk>, SseFailure> {
        // v1.0.104 (audit P-E): a payload whose second half never arrived is
        // parsed one last time here (and skipped if it is still not JSON).
        self.flush_pending_data();
        // v3.0.10 (core hunt III): the live path must end like finish() does.
        // extract_think_tags holds back a possible half-tag ("1 <" keeps "<"),
        // and the non-live finish() flushes it when no more content can arrive.
        // drain_live_final skipped this, so the last characters of a live
        // answer disappeared at stream end.
        if !self.think_state.pending.is_empty() {
            let rest = std::mem::take(&mut self.think_state.pending);
            if self.think_state.in_think {
                self.reflect_buf.push_str(&rest);
            } else {
                self.text_buf.push_str(&rest);
            }
        }
        self.flush_text();
        self.flush_reflection();
        if let Err(message) = self.flush_tool_calls() {
            return Err(SseFailure {
                chunks: std::mem::take(&mut self.chunks),
                delivered: self.live_emitted,
                message,
            });
        }
        // v3.0.6 (P0-2, P1): the same completeness rule as `finish`, reported
        // with `delivered = true` because this path already handed the text to
        // the caller.
        if let Some(message) = self.incomplete_reason() {
            return Err(SseFailure {
                chunks: std::mem::take(&mut self.chunks),
                delivered: self.live_emitted,
                message,
            });
        }
        if let Some(u) = self.usage.take() {
            if let Some(last) = self.chunks.last_mut() {
                last.usage = Some(u);
            } else {
                self.chunks
                    .push(crate::provider::StreamChunk::usage(Some(u)));
            }
        }
        self.flush_finish();
        Ok(std::mem::take(&mut self.chunks))
    }

    /// Emit the accumulated tool-call pieces as complete `StreamChunk::tool`
    /// entries. Shared by `finish` and the live stream-end path.
    pub(super) fn flush_tool_calls(&mut self) -> Result<(), String> {
        if self.tool_acc.is_empty() {
            return Ok(());
        }
        let mut calls = Vec::new();
        let mut indices: Vec<usize> = self.tool_acc.keys().cloned().collect();
        indices.sort_unstable();
        for idx in indices {
            if let Some(piece) = self.tool_acc.get(&idx) {
                let f = piece.function.clone().unwrap_or_default();
                // v1.0.61: never execute a nameless streaming tool call (some
                // providers emit one with an empty `function.name`).
                if f.name.trim().is_empty() {
                    tracing::warn!(index = idx, "dropped empty/nameless streaming tool call");
                    continue;
                }
                // v3.0.6 (P1): never downgrade a broken argument payload to
                // `{}` -- that runs the tool with arguments the model never
                // sent. The error carries the raw text for the operator.
                let args: Value = robust_json_parse(&f.arguments).map_err(|e| {
                    tracing::warn!(
                        tool = %f.name,
                        raw = %f.arguments.chars().take(300).collect::<String>(),
                        "streaming tool call carried malformed arguments JSON"
                    );
                    format!(
                        "streaming tool '{}' carried unparsable arguments ({e}); the call was NOT executed",
                        f.name
                    )
                })?;
                let id = if piece.id.is_empty() {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    piece.id.clone()
                };
                calls.push(ModelToolCall {
                    id,
                    name: f.name,
                    arguments: args,
                    signature: None,
                });
            }
        }
        if !calls.is_empty() {
            self.chunks.push(crate::provider::StreamChunk::tool(calls));
        }
        Ok(())
    }

    /// Consume the accumulator and return the final chunk list.
    /// H1: malformed tool-call arguments surface as an Err instead of executing
    /// a tool with empty (or garbage) arguments.
    pub(super) fn finish(mut self) -> Result<Vec<crate::provider::StreamChunk>, SseFailure> {
        // v1.0.104 (audit P-E): a payload whose second half never arrived is
        // parsed one last time here (and skipped if it is still not JSON).
        self.flush_pending_data();
        // v3.0.6 (P1): the tag filter holds back a possible half-tag; at [DONE]
        // nothing more is coming, so that text is real and must be emitted.
        if !self.think_state.pending.is_empty() {
            let rest = std::mem::take(&mut self.think_state.pending);
            if self.think_state.in_think {
                self.reflect_buf.push_str(&rest);
            } else {
                self.text_buf.push_str(&rest);
            }
        }
        self.flush_text();
        self.flush_reflection();
        // v3.0.6 (P1): a stream the provider reported as failed is an error, not
        // an empty successful turn. This check runs AFTER the flush on purpose:
        // the text that DID arrive belongs in the failure (chunks / delivered),
        // so the caller can show it flagged instead of losing it — which is what
        // an Err built from a bare string used to do.
        if let Some(e) = self.stream_error.take() {
            return Err(SseFailure {
                chunks: std::mem::take(&mut self.chunks),
                delivered: self.live_emitted,
                message: format!("provider reported a stream error: {e}"),
            });
        }
        if let Err(message) = self.flush_tool_calls() {
            return Err(SseFailure {
                chunks: std::mem::take(&mut self.chunks),
                delivered: false,
                message,
            });
        }
        // v3.0.6 (P0-2, P1): an answer the provider did not finish is not an
        // answer. The text that DID arrive is kept in the error, so the caller
        // can show it flagged as truncated instead of re-billing the prompt.
        if let Some(message) = self.incomplete_reason() {
            return Err(SseFailure {
                chunks: std::mem::take(&mut self.chunks),
                delivered: false,
                message,
            });
        }
        if let Some(u) = self.usage.take() {
            if let Some(last) = self.chunks.last_mut() {
                last.usage = Some(u);
            } else {
                self.chunks
                    .push(crate::provider::StreamChunk::usage(Some(u)));
            }
        }
        self.flush_finish();
        Ok(self.chunks)
    }

    /// Why this stream is NOT a complete answer, when it is not.
    ///
    /// v3.0.6 (P0-2, P1). Two shapes, both of which used to be handed over as a
    /// finished reply:
    ///
    /// * the provider sent `data: {"error": …}` in the middle of the stream;
    /// * the body ended cleanly but never announced its end ([DONE] or a
    ///   `finish_reason`), which is what a proxy or a crashed upstream looks
    ///   like.
    ///
    /// None of this fires for a stream that produced nothing: an empty answer is
    /// a legitimate result, and failing it here would re-request (and re-bill) a
    /// request that simply had no content.
    pub(super) fn incomplete_reason(&self) -> Option<String> {
        if let Some(error) = &self.stream_error {
            return Some(error.clone());
        }
        if self.saw_data
            && !self.saw_done
            && self.stop_reason.is_none()
            && (!self.chunks.is_empty() || self.live_emitted)
        {
            return Some(
                "the stream ended without [DONE] or a finish_reason: the provider hung up mid-answer, so the text above is a fragment, not a finished answer"
                    .to_string(),
            );
        }
        None
    }
}
