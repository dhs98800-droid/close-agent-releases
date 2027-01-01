use super::*;

impl AgentConfig {
    /// v4.0.4: map the user's `Config` onto this struct.
    ///
    /// One mapper for every front end (GUI, TUI, `close ask`/headless
    /// engines, automation, workflow workers): the same `config.toml` must
    /// produce the same agent everywhere. Callers apply their per-turn or
    /// per-invocation overrides (provider id, cwd, session, tool policy, CLI
    /// flags) AFTER this call.
    ///
    /// Fields owned by `[tools]` are always present with documented defaults;
    /// fields owned by `[model]`/`[[profiles]]` are applied when a model
    /// section exists (a fresh install runs on AgentConfig defaults).
    pub fn apply_config(&mut self, cfg: &crate::config::Config) -> &mut Self {
        // [tools] — always present with documented defaults.
        self.intercept = crate::intercept::InterceptMode::resolve(&cfg.tools.intercept);
        self.judge_enabled = cfg.tools.judge_enabled;
        self.approval_timeout_secs = cfg.tools.approval_timeout_secs;
        self.judge_timeout_ms = cfg.tools.judge_timeout_ms;
        self.context_thresholds = cfg.context_thresholds();
        self.max_turn_secs = cfg.tools.max_turn_secs;
        self.max_parallel_tool_calls = cfg.tools.max_parallel_tool_calls;
        // v4.1.0: [skills] routing (always present with defaults).
        self.skill_route = cfg.skills.clone();
        // Wire + window resolve through the active profile first.
        self.wire_api = cfg.effective_wire_api();
        self.context_window = cfg.context_window() as usize;
        // v5.3.1: the MCP disclosure threshold is a share of the window, so
        // the running model publishes its window to the disclosure policy.
        crate::tools::mcp_disclosure::set_context_window(self.context_window);
        // [model] / active profile — model request and approval posture.
        if let Some(m) = cfg.model.as_ref() {
            self.max_steps = m.max_steps.map(|s| s as usize).unwrap_or(usize::MAX);
            self.temperature = Some(m.temperature);
            self.max_tokens = m.request_max_tokens();
            self.autonomy_level = m.autonomy_level;
            self.trust_mode = m.trust_mode;
            self.paranoid_mode = m.paranoid_mode;
            self.confirm_timeout_secs = m.confirm_timeout_secs;
            self.retry_policy = m.retry_policy();
            let caps = cfg.effective_media_capabilities();
            self.vision_enabled = caps.vision;
            self.video_enabled = caps.video;
            self.audio_enabled = caps.audio;
            let (reasoning, effort) = cfg.effective_reasoning();
            self.reasoning = reasoning;
            self.reasoning_effort = effort;
        }
        self
    }

    /// v5.3.0: like `apply_config`, but resolves model parameters for an
    /// explicit provider selection (profile name, `[[providers]]` id, or
    /// `user-model`) instead of only `[model].active_profile`.
    ///
    /// A front end that switches models inside a live session calls this so
    /// every model-visible parameter (context window and pressure ladder,
    /// reasoning flag and effort, wire API, media capabilities, sampling and
    /// output caps) follows the newly selected model, while the conversation
    /// transcript stays untouched.
    pub fn apply_config_for_provider(
        &mut self,
        cfg: &crate::config::Config,
        provider_id: &str,
    ) -> &mut Self {
        let view = cfg.for_provider(provider_id);
        // [tools] — always present with documented defaults.
        self.intercept = crate::intercept::InterceptMode::resolve(&view.tools.intercept);
        self.judge_enabled = view.tools.judge_enabled;
        self.approval_timeout_secs = view.tools.approval_timeout_secs;
        self.judge_timeout_ms = view.tools.judge_timeout_ms;
        self.context_thresholds = view.context_thresholds();
        self.max_turn_secs = view.tools.max_turn_secs;
        self.max_parallel_tool_calls = view.tools.max_parallel_tool_calls;
        self.skill_route = view.skills.clone();
        // Wire + window resolve through the selected provider/profile.
        self.wire_api = view.effective_wire_api();
        self.context_window = view.context_window() as usize;
        // [model] — global request/approval posture (applied only when the
        // user actually saved a [model] table; a profile-only config keeps
        // the documented AgentConfig defaults, exactly like apply_config).
        if let Some(m) = cfg.model.as_ref() {
            self.max_steps = m.max_steps.map(|s| s as usize).unwrap_or(usize::MAX);
            self.temperature = Some(m.temperature);
            self.max_tokens = m.request_max_tokens();
            self.autonomy_level = m.autonomy_level;
            self.trust_mode = m.trust_mode;
            self.paranoid_mode = m.paranoid_mode;
            self.confirm_timeout_secs = m.confirm_timeout_secs;
            self.retry_policy = m.retry_policy();
        }
        // Media + reasoning are per-profile (OR [model] for the legacy slot), so
        // they refresh for every selection, including a profile-only config.
        let caps = view.effective_media_capabilities();
        self.vision_enabled = caps.vision;
        self.video_enabled = caps.video;
        self.audio_enabled = caps.audio;
        let (reasoning, effort) = view.effective_reasoning();
        self.reasoning = reasoning;
        self.reasoning_effort = effort;
        self
    }
}

impl Agent {
    /// v5.3.0: switch the live session to `provider_id` and refresh every
    /// model/profile parameter from `cfg`.
    ///
    /// Conversation history belongs to the session, not to the model: this
    /// never touches the messages the caller passes to the next run, the
    /// system prompt, the tool registry, the working directory or the
    /// task/session identity.
    pub fn apply_provider_config(&mut self, cfg: &crate::config::Config, provider_id: &str) {
        self.config.provider_id = provider_id.to_string();
        self.config.apply_config_for_provider(cfg, provider_id);
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            // v1.0.104 (audit **C-09**): a real cap. 200 model turns is far
            // beyond any legitimate task, and it makes the graceful wrap-up
            // reachable.
            max_steps: 200,
            // v1.0.104 (audit **C-09**): six consecutive rounds without a
            // single tool call and the agent asks for a verdict.
            max_idle_rounds: 6,
            provider_id: "mock".to_string(),
            wire_api: String::new(),
            context_window: 0,
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
            read_only: false,
            temperature: None,
            max_tokens: None,
            skill_route: crate::skill_route::SkillRouteConfig::default(),
            reasoning: false,
            reasoning_effort: None,
            vision_enabled: false,
            video_enabled: false,
            audio_enabled: false,
            autonomy_level: crate::config::AutonomyLevel::Balanced,
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
            task_id: String::new(),
            session_id: String::new(),
            loop_state_dir: None,
            journal_enabled: true,
            trust_mode: false,
            paranoid_mode: false,
            prompt_mode: crate::atelier_prompts::PromptMode::Normal,
            confirm_timeout_secs: 99999,
            approval_timeout_secs: crate::approval::DEFAULT_TIMEOUT_SECS as u32,
            judge_timeout_ms: 0,
            context_thresholds: crate::context_budget::Thresholds::default(),
            loaded_tools: None,
            // v1.0.125: smart is the documented default. A caller that cannot
            // judge (tests, embedded uses) can opt out explicitly with `Off`.
            intercept: crate::intercept::InterceptMode::Smart,
            judge_enabled: true,
            bg_scope: false,
            auto_approve_subagent: false,
            // v3.0 R9-H3-3: 30 minutes. A turn that legitimately needs longer is
            // a task that should have been split, not a turn to keep running.
            max_turn_secs: 30 * 60,
            turn_heartbeat_secs: crate::turn_clock::DEFAULT_HEARTBEAT_SECS,
            // v3.0 R11-B1: eight rounds at one per 20 steps covers 160 steps,
            // so a 200-step turn compacts several times instead of grinding
            // against the window after the first round.
            max_compactions_per_turn: 8,
            // v3.0 R9-H3-4: the process-wide gate unless a caller brings its own.
            tool_gate: None,
            tool_gate_nested: false,
            // v3.2 (agent loop parity): reference defaults (maxParallelToolCalls=10,
            // llm-retry normal mode with five retries).
            max_parallel_tool_calls: crate::tool_scheduler::DEFAULT_MAX_PARALLEL_TOOL_CALLS,
            // 1 + 2 retries = 3 attempts, the loop's historical budget; callers
            // (GUI/CLI/config) can raise it to reference's five-retry default.
            retry_policy: crate::llm_retry::RetryPolicy::normal(2),
            loop_log_sink: None,
            loop_checkpoint_store: None,
            inbox: None,
        }
    }
}

/// Tools that should trigger a safety-confirmation prompt before execution.
/// P12 task 3: extract the report path from a sub-agent tool result. The first
/// line carries `[subagent_report] <path>`; everything else is inline status.
pub(super) fn extract_report_path(result: &str) -> Option<String> {
    let line = result.lines().next()?;
    let marker = crate::tools::spawn_agent::REPORT_MARKER;
    let rest = line.strip_prefix(marker)?;
    let path = rest.trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// P17 task 1: normalize a search query (lowercase + drop stopwords) for
/// similarity comparison.
pub(super) fn normalize_query(q: &str) -> String {
    // The Chinese entries are input-matching data (they strip stopwords from Chinese queries) and are intentionally kept in Chinese.
    let stopwords = [
        "\u{7684}", "\u{4e86}", "\u{662f}", "\u{5728}", "\u{548c}", "\u{4e0e}", "the", "a", "an",
        "and", "of", "to", "in", "for", "is", "are",
    ];
    q.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && !c.is_alphabetic())
        .filter(|w| !w.is_empty() && !stopwords.contains(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// P17 task 1: Jaccard similarity between two normalized queries (0.0..=1.0).
/// Chinese user input is tokenized on whitespace after stopword stripping, so
/// `normalize_query` below keeps the Chinese stopword list as input-matching data.
pub(super) fn jaccard_similar(a: &str, b: &str) -> f64 {
    let set_a: std::collections::HashSet<&str> = a.split_whitespace().collect();
    let set_b: std::collections::HashSet<&str> = b.split_whitespace().collect();
    if set_a.is_empty() && set_b.is_empty() {
        return 0.0;
    }
    let inter = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    inter as f64 / union as f64
}

/// Extract the HTTP status code from a provider error string like
/// "...(HTTP 400, url)...". Used to classify errors as retryable.
pub(super) fn parse_http_status(msg: &str) -> Option<u16> {
    let idx = msg.find("HTTP ")?;
    let digits: String = msg[idx + 5..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Should this failed model turn be retried?
///
/// v1.0.72 (audit P0-4). The old classifier lived inline in the retry loop and
/// used bare substrings, which misfired in both directions:
///
/// * `msg.contains("context")` matched **`context deadline exceeded`** — a
///   perfectly retryable timeout — and killed the turn on the first hiccup.
/// * `msg.contains("invalid")` matched `invalid_request_error`, and also
///   `... returned an invalid JSON body`, which is usually a truncated
///   response where retrying is exactly the right move.
///
/// The rule now is: an explicit *transient* signal always wins, because broad
/// words like "invalid" appear in both classes. Only when nothing transient is
/// present do we consult the permanent signals, and "context" is matched as a
/// phrase (`context length`, `context window`, …) rather than a bare word.
pub(crate) fn is_retryable_turn_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();

    // 1. A provider-supplied status code is the most trustworthy signal.
    //    4xx means "your request is wrong" (retrying cannot help) except the
    //    handful that explicitly mean "try again later".
    //    NOTE: parse from `msg`, not `lower` — `parse_http_status` looks for the
    //    literal "HTTP " and the lowercased copy no longer contains it.
    if let Some(status) = parse_http_status(msg) {
        return match status {
            408 | 409 | 425 | 429 => true,
            500..=599 => true,
            s if (400..500).contains(&s) => false,
            _ => true,
        };
    }

    // 2. Explicit transient phrases, checked BEFORE the permanent list so that
    //    "invalid response: connection reset" resolves to retryable.
    const TRANSIENT: &[&str] = &[
        "deadline exceeded",
        "timed out",
        "timeout",
        "connection reset",
        "connection closed",
        "connection aborted",
        "broken pipe",
        "unexpected eof",
        "incomplete message",
        "temporarily",
        "try again",
        "overloaded",
        "rate limit",
        "too many requests",
        "service unavailable",
        "bad gateway",
        "gateway timeout",
        "invalid json",
        "could not parse",
        "malformed response",
    ];
    if TRANSIENT.iter().any(|p| lower.contains(p)) {
        return true;
    }

    // 3a. v3.0.6 (P2): the overflow wording lives in ONE place now.
    //
    // This table and provider_error::OVERFLOW_PHRASES had drifted, so a reply such
    // as "prompt is too long" was classified as overflow by the error path and
    // retried as a transient fault by this one — the streaming path then re-sent
    // a prompt that could never fit.
    if crate::provider_error::is_context_overflow(msg) {
        return false;
    }

    // 3. Permanent phrases. `context` only counts as a phrase: "context length",
    //    "context window", "maximum context" all mean overflow (retrying the
    //    same prompt cannot succeed), but the bare word shows up in timeouts.
    const PERMANENT: &[&str] = &[
        "authorization",
        "authentication",
        "unauthorized",
        "forbidden",
        "api key",
        "cancelled by user",
        "canceled by user",
        "context length",
        "context_length",
        "context window",
        "context size",
        "maximum context",
        "max context",
        "too many tokens",
        "token limit",
        "does not exist",
        "not found",
        "invalid",
        // v3.1.2: a provider image-limit rejection is a durable offload
        // repair, not a transient fault; retrying the identical bytes can
        // never succeed and would spend the transport retry budget.
        "image_offload_required",
        "offload_images",
    ];
    if PERMANENT.iter().any(|p| lower.contains(p)) {
        return false;
    }
    // Chinese provider messages (input-matching data, kept verbatim).
    const PERMANENT_CJK: &[&str] = &[
        "API \u{5bc6}\u{94a5}",
        "\u{4e0a}\u{4e0b}\u{6587}",
        "\u{5de5}\u{5177}\u{53c2}\u{6570}\u{89e3}\u{6790}\u{5931}\u{8d25}",
        "\u{65e0}\u{6cd5}\u{89e3}\u{6790}",
        "\u{6a21}\u{578b}\u{4e0d}\u{5b58}\u{5728}",
    ];
    if PERMANENT_CJK.iter().any(|p| msg.contains(p)) {
        return false;
    }

    // 4. Unknown failures are retried: the alternative is surfacing a transient
    //    network blip as a hard error.
    true
}

/// Locate a completion-marker token **anywhere** in the text, tolerating the
/// BPE-padding defect where a model inserts spaces inside it ("[D O N E]",
/// "[ DONE ]") and case/full-width bracket variants. Returns the byte range in
/// the original text so callers can both detect AND strip it.
///
/// v1.0.104 audit **C-02**: this scanner is now used for **stripping only**.
/// It is deliberately loose, which is exactly why it must never decide whether
/// a turn is finished — `"the task is [done]"` matches it. Termination is
/// decided by [`crate::verdict::completion_verdict`], which anchors the
/// verdict to the last non-empty line.
pub fn find_marker_span(text: &str) -> Option<(usize, usize)> {
    const TARGET: [char; 6] = ['[', 'd', 'o', 'n', 'e', ']'];
    // Collect non-whitespace chars with (byte_start, normalized, byte_len).
    let mut items: Vec<(usize, char, usize)> = Vec::new();
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        let norm = match c {
            '\u{FF3B}' | '\u{3010}' => '[', // full-width [ or CJK bracket
            '\u{FF3D}' | '\u{3011}' => ']', // full-width ] or CJK bracket
            _ => c.to_ascii_lowercase(),
        };
        items.push((i, norm, c.len_utf8()));
    }
    if items.len() < TARGET.len() {
        return None;
    }
    let mut k = 0usize;
    let mut start = 0usize;
    for idx in 0..items.len() {
        let c = items[idx].1;
        if c == TARGET[k] {
            if k == 0 {
                start = idx;
            }
            k += 1;
            if k == TARGET.len() {
                let s = items[start].0;
                let last = items[idx];
                return Some((s, last.0 + last.2));
            }
        } else {
            // Restart (TARGET has no self-overlap except the leading '[').
            k = if c == TARGET[0] { 1 } else { 0 };
            start = idx;
        }
    }
    None
}

/// Remove every `[DONE]` marker (whitespace/case tolerant) from visible text.
pub fn strip_done_markers(mut s: String) -> String {
    // v1.0.72 (audit P1-5): this used to end with a blanket
    // `s.replace("  ", " ")` over the WHOLE accumulated answer (it is called
    // from `strip_reflect_lines`, which runs on the full reply). That collapsed
    // every double space in the text — including the indentation inside fenced
    // code blocks, so replayed snippets lost their alignment. Only the space a
    // removal actually created is collapsed now.
    let mut removed_marker = false;
    while let Some((a, b)) = find_marker_span(&s) {
        removed_marker = true;
        s.replace_range(a..b, "");
        let bytes = s.as_bytes();
        let before_space = a > 0 && bytes.get(a - 1) == Some(&b' ');
        let after_space = bytes.get(a) == Some(&b' ');
        if before_space && after_space {
            s.replace_range(a..a + 1, "");
        }
    }
    // Trailing whitespace is pure noise in a persisted answer (and it broke the
    // "no per-chunk newlines" contract when the marker arrived as its own
    // streamed token), so the tail is trimmed. Interior newlines are untouched —
    // Markdown depends on them.
    //
    // Split-token safety: `strip_done_markers` also runs on a single stream
    // delta, so a whitespace-only input with NO marker must survive verbatim.
    // Only a string a removal actually touched is trimmed.
    if removed_marker {
        while s.ends_with('\n') || s.ends_with('\r') || s.ends_with(' ') {
            s.pop();
        }
    }
    s
}

/// Check if the text carries the explicit terminal marker.
///
/// v1.0.104 audit **C-02**: this used to be `find_done_marker(text).is_some()`
/// — a substring scan that matched the marker ANYWHERE in the reply, so
/// `"the task is [done]"` and `"I will now output [DONE] as instructed."`
/// both settled the turn. Termination is now decided by the **line-anchored**
/// grammar in [`crate::verdict`]: the marker must be the last non-empty line.
pub fn has_completion_claim(text: &str) -> bool {
    crate::verdict::completion_verdict(text) == crate::verdict::CompletionVerdict::Done
}

/// These can change system state (run code, write files, spawn agents).
pub fn is_high_risk(name: &str) -> bool {
    matches!(name, "python_exec" | "self_evolve" | "spawn_agent")
}

/// P12 task 0: remove `[REFLECT]` self-talk lines from visible answer text so
/// strategic deliberation never leaks into persisted history, titles or
/// summaries. Each `[REFLECT]` line is dropped in full; remaining lines are
/// kept and re-joined. Also strips the `[DONE]` control marker.
pub fn strip_reflect_lines(text: String) -> String {
    // v3.1.1: keep each surviving line's ORIGINAL bytes — including its line
    // terminator. The old `lines().map(...).join("\n")` path rewrote every
    // CRLF file to LF, dropped the trailing newline, and dropped a final blank
    // line whenever a [REFLECT] line was removed. `split_inclusive('\n')`
    // hands back the exact slice (line + "\n" or "\r\n"), so a file with mixed
    // or Windows endings reaches history byte-for-byte unchanged.
    let mut kept = String::with_capacity(text.len());
    let mut dropped = false;
    for line in text.split_inclusive('\n') {
        if line.trim().starts_with("[REFLECT]") {
            dropped = true;
            continue;
        }
        kept.push_str(line);
    }
    let joined = if dropped { kept } else { text };
    // P17 task 1: strip the [DONE] control marker (whitespace/case tolerant so
    // a BPE-padded marker like "[D O N E]" never leaks into the visible answer).
    strip_done_markers(joined)
}

/// P-bench task 1: some weaker models (qwen 3b/7b via Ollama) emit a valid
/// tool call as a JSON object inside their reply text — bare `{...}` or inside
/// a ```json fence — instead of the native structured `tool_calls` field. Recover
/// those calls so the loop executes them like real tool calls. Returns the parsed
/// calls plus the reply text with the embedded JSON (and its fence) stripped.
pub(super) fn extract_embedded_tool_calls(
    text: &str,
    known: &[crate::tool::ToolId],
) -> (Vec<ModelToolCall>, String) {
    // Byte spans of balanced top-level `{...}` objects.
    fn brace_spans(text: &str) -> Vec<(usize, usize)> {
        let bytes = text.as_bytes();
        let mut spans = Vec::new();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'{' {
                let mut depth = 0usize;
                let mut in_str = false;
                let mut esc = false;
                let mut j = i;
                while j < bytes.len() {
                    let b = bytes[j];
                    if in_str {
                        if esc {
                            esc = false;
                        } else if b == b'\\' {
                            esc = true;
                        } else if b == b'"' {
                            in_str = false;
                        }
                    } else {
                        match b {
                            b'"' => in_str = true,
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    spans.push((i, j + 1));
                                    i = j;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                }
            }
            i += 1;
        }
        spans
    }

    let mut calls: Vec<ModelToolCall> = Vec::new();
    let mut removals: Vec<(usize, usize)> = Vec::new();
    for (start, end) in brace_spans(text) {
        let slice = &text[start..end];
        if let Ok(v) = serde_json::from_str::<Value>(slice) {
            let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if name.is_empty() || !known.iter().any(|k| k == name) {
                continue;
            }
            let args = match v.get("arguments") {
                Some(Value::Object(_)) => v.get("arguments").cloned(),
                Some(Value::String(s)) => serde_json::from_str::<Value>(s)
                    .ok()
                    .or_else(|| Some(Value::String(s.clone()))),
                _ => None,
            };
            let Some(args) = args else { continue };
            let id = v
                .get("id")
                .and_then(|i| i.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("embedded_{}", calls.len()));
            calls.push(ModelToolCall {
                id,
                name: name.to_string(),
                arguments: args,
                signature: None,
            });
            removals.push((start, end));
        }
    }
    if calls.is_empty() {
        return (calls, text.to_string());
    }
    // Expand removals to swallow a wrapping ```json ... ``` fence.
    let mut clean = text.to_string();
    let mut fixed: Vec<(usize, usize)> = Vec::new();
    for (start, end) in &removals {
        let mut s = *start;
        let mut e = *end;
        if s >= 3 && text[..s].ends_with("```") {
            // walk back to the line start of the opening fence line
            while s > 0 && text.as_bytes()[s - 1] != b'\n' {
                s -= 1;
            }
            let after = &text[e..];
            if let Some(p) = after.find("```") {
                e += p + 3;
            }
        }
        fixed.push((s, e));
    }
    // Apply removals from the back so earlier byte offsets stay valid.
    fixed.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (s, e) in fixed {
        clean.replace_range(s..e, "");
    }
    // v3.1.2 (P2-5): remove only the call itself. Collapsing every whitespace
    // run flattened the remaining visible answer (newlines, indentation, code
    // blocks) into one line.
    let cleaned = clean.trim().to_string();
    (calls, cleaned)
}

/// P19 task 4: identify build-like tasks (verb + product) so the craft loop
/// applies.
pub fn is_build_task(task: &str) -> bool {
    // The Chinese entries are input-matching data (they match Chinese task text) and are intentionally kept in Chinese.
    let verbs = [
        "\u{505a}",
        "\u{5efa}",
        "\u{751f}\u{6210}",
        "\u{590d}\u{523b}",
        "\u{642d}\u{5efa}",
        "\u{5236}\u{4f5c}",
        "\u{5f00}\u{53d1}",
        "\u{5199}",
        "\u{521b}\u{5efa}",
        "\u{4fee}\u{590d}",
        "\u{4fee}\u{6539}",
        "\u{6539}\u{6b63}",
        "refactor",
        "fix",
        "build",
        "make",
        "generate",
        "create",
    ];
    let products = [
        "\u{7f51}\u{9875}",
        "\u{7f51}\u{7ad9}",
        "\u{9875}\u{9762}",
        "html",
        "app",
        "\u{5e94}\u{7528}",
        "\u{6e38}\u{620f}",
        "\u{811a}\u{672c}",
        "\u{9875}\u{9762}",
        "page",
        "site",
        "bug",
        "\u{6d4b}\u{8bd5}",
        "\u{4ee3}\u{7801}",
        "code",
        "file",
        "\u{6587}\u{4ef6}",
    ];
    let t = task.to_lowercase();
    let has_verb = verbs.iter().any(|v| t.contains(&v.to_lowercase()));
    let has_product = products.iter().any(|p| t.contains(&p.to_lowercase()));
    has_verb && has_product
}

/// P-32: a superset of `is_build_task` that also flags implementation-flavored
/// requests (refactor, implement, optimize, debug, write code for …) even when
/// they lack the exact build verb+product pairing. Used to block a pure-text
/// first turn from settling a task that expects real work.
pub fn looks_like_implementation(task: &str) -> bool {
    if is_build_task(task) {
        return true;
    }
    let t = task.to_lowercase();
    // The Chinese entries are input-matching data (they match Chinese task text) and are intentionally kept in Chinese.
    const EXTRA: &[&str] = &[
        "\u{91cd}\u{6784}",
        "\u{5b9e}\u{73b0}",
        "\u{4f18}\u{5316}",
        "\u{6539}\u{5584}",
        "\u{6539}\u{8fdb}",
        "\u{8c03}\u{8bd5}",
        "\u{6392}\u{9519}",
        "\u{9664}bug",
        "\u{67e5}\u{4e00}\u{4e0b}",
        "\u{770b}\u{770b}\u{4e3a}\u{4ec0}\u{4e48}",
        "\u{770b}\u{770b}",
        "\u{770b}\u{770b}\u{6709}\u{6ca1}\u{6709}",
        "\u{68c0}\u{67e5}",
        "\u{68c0}\u{67e5}\u{4e00}\u{4e0b}",
        "\u{9a8c}\u{8bc1}",
        "\u{9a8c}\u{8bc1}\u{4e00}\u{4e0b}",
        "\u{5206}\u{6790}",
        "\u{5206}\u{6790}\u{4e00}\u{4e0b}",
        "\u{6392}\u{67e5}",
        "\u{6d4b}\u{8bd5}\u{4e00}\u{4e0b}",
        "\u{8c03}\u{67e5}",
        "\u{67e5}\u{770b}\u{4e00}\u{4e0b}",
        "\u{5ba1}\u{67e5}",
        "refactor",
        "implement",
        "optimize",
        "optimise",
        "improve",
        "debug",
        "trace",
        "find the bug",
    ];
    EXTRA.iter().any(|k| t.contains(&k.to_lowercase()))
}
