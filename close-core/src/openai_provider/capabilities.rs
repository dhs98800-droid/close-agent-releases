use super::*;

// v1.0.9: per-read idle timeout so a blocked SSE read yields control and lets
// the loop observe Stop (a server that accepts but never sends bytes used to
// hold the read until the full request timeout — effectively making Stop
// useless on a hung model call).
/// Hard ceiling on how long a single streamed read phase may sit completely
/// silent before we give up.
///
/// v1.0.71: this used to be 600s AND the reqwest client carried a matching
/// total `.timeout()`. A DeepSeek turn with `reasoning_effort: max` legitimately
/// runs past ten minutes, so the client aborted the connection mid-stream, the
/// provider classified it as a network failure and re-sent the whole prompt —
/// which is what "max thinking breaks the network" actually was. The bound is
/// now an IDLE bound (bytes must keep flowing) and the total wall clock is no
/// longer capped; override with `CLOSE_STREAM_IDLE_SECS`.
pub(super) fn overall_read_secs() -> u64 {
    std::env::var("CLOSE_STREAM_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 30)
        .unwrap_or(6 * 3600)
}

/// How long the streaming HTTP client tolerates a single SOCKET read with no
/// bytes. This is deliberately long: a provider may buffer its first token for
/// a while, and the outer loop already polls Stop every {@link CANCEL_POLL_MS}.
pub(super) fn stream_read_timeout_secs() -> u64 {
    std::env::var("CLOSE_STREAM_READ_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 30)
        .unwrap_or(900)
}

/// Process-wide memory of (base_url, model) pairs whose endpoint rejected the
/// `tools` parameter ("does not support tools"), with the time the verdict was
/// recorded. Once recorded, tools are omitted for that model so we don't pay a
/// failed round-trip every turn.
pub(super) fn tools_unsupported_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static C: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn tools_key(base_url: &str, model: &str) -> String {
    // v1.0.69: the same Ollama server can be addressed with or without the
    // `/v1` suffix (the discovery route reports `.../v1`, a hand-written
    // profile often omits it). Normalising the suffix keeps ONE verdict per
    // server+model instead of two, so the UI badge and the provider always
    // agree.
    let b = base_url.trim_end_matches('/').to_lowercase();
    let b = b.strip_suffix("/v1").unwrap_or(&b);
    format!("{}|{}", b, model.to_lowercase())
}

/// Cache of "this endpoint rejects our thinking parameters".
///
/// v1.0.71: probing the dialect costs one wasted request, so remember the
/// verdict instead of re-probing every turn. Keyed like the tools verdict and
/// expiring on the same schedule, because a relay can be upgraded behind the
/// same URL.
pub(super) fn thinking_rejected_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn mark_thinking_rejected(base_url: &str, model: &str) {
    if let Ok(mut g) = thinking_rejected_cache().lock() {
        g.insert(tools_key(base_url, model), Instant::now());
    }
}

pub(super) fn thinking_marked_rejected(base_url: &str, model: &str) -> bool {
    let key = tools_key(base_url, model);
    let mut guard = match thinking_rejected_cache().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    match guard.get(&key).copied() {
        Some(recorded) if recorded.elapsed() < TOOLS_UNSUPPORTED_TTL => true,
        Some(_) => {
            guard.remove(&key);
            false
        }
        None => false,
    }
}

/// Forget the "thinking rejected" verdict (dialect or endpoint changed).
pub fn clear_thinking_rejected(base_url: &str, model: &str) {
    if let Ok(mut g) = thinking_rejected_cache().lock() {
        g.remove(&tools_key(base_url, model));
    }
}

pub(super) fn tools_marked_unsupported(base_url: &str, model: &str) -> bool {
    let key = tools_key(base_url, model);
    let mut guard = match tools_unsupported_cache().lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    match guard.get(&key).copied() {
        Some(recorded) if recorded.elapsed() < TOOLS_UNSUPPORTED_TTL => true,
        // The verdict expired: drop it so the next turn probes the endpoint
        // again (the model may have been upgraded in place).
        Some(_) => {
            guard.remove(&key);
            false
        }
        None => false,
    }
}

pub(super) fn mark_tools_unsupported(base_url: &str, model: &str) {
    if let Ok(mut c) = tools_unsupported_cache().lock() {
        c.insert(tools_key(base_url, model), Instant::now());
    }
}

/// Forget a cached "tools unsupported" verdict for an endpoint so the next turn
/// probes it again. Returns true when a verdict was actually cleared.
pub fn clear_tools_unsupported(base_url: &str, model: &str) -> bool {
    tools_unsupported_cache()
        .lock()
        .map(|mut c| c.remove(&tools_key(base_url, model)).is_some())
        .unwrap_or(false)
}

/// Live verdict: has this endpoint/model actually rejected tool specs?
///
/// v1.0.69: the UI used to derive the "tools on/off" badge purely from Ollama's
/// advertised `capabilities` array, which the provider itself documents as
/// unreliable. The badge therefore claimed a model was tool-capable (or not)
/// before anything was ever tried. The provider always TRIES tools first, so
/// the live verdict is the only honest answer: it flips to "off" exactly when
/// the endpoint rejected the request.
pub fn tools_are_disabled(base_url: &str, model: &str) -> bool {
    tools_marked_unsupported(base_url, model)
}

/// Parse the first version number that follows `needle`, accepting the three
/// spellings vendors actually use: `glm-4.6`, `claude-3-7-sonnet`, `kimi-k2`.
/// Returns `None` when no number follows within a few characters (so
/// `qwen-max` is version-less rather than parsing the "m" as a version).
pub(super) fn version_after(hay: &str, needle: &str) -> Option<(u32, u32)> {
    let at = hay.find(needle)? + needle.len();
    let rest: Vec<char> = hay[at..].chars().collect();

    // The first digit must appear promptly, otherwise this is a word like
    // "max" or "plus", not a version.
    let mut i = 0;
    while i < rest.len() && i <= 4 && !rest[i].is_ascii_digit() {
        i += 1;
    }
    if i >= rest.len() || !rest[i].is_ascii_digit() {
        return None;
    }

    let mut major = String::new();
    while i < rest.len() && rest[i].is_ascii_digit() {
        major.push(rest[i]);
        i += 1;
    }

    let mut minor = String::new();
    // `.` (3.7) or `-`/`_` (claude-3-7-sonnet)
    if i + 1 < rest.len() && matches!(rest[i], '.' | '-' | '_') && rest[i + 1].is_ascii_digit() {
        i += 1;
        while i < rest.len() && rest[i].is_ascii_digit() {
            minor.push(rest[i]);
            i += 1;
        }
    }

    let ma: u32 = major.parse().ok()?;
    let mi: u32 = if minor.is_empty() {
        0
    } else {
        minor.parse().ok()?
    };
    Some((ma, mi))
}

/// P28: reasoning (chain-of-thought) capability detection.
///
/// Resolution order, and why it is ordered this way:
///   1. explicit "never" families — a plain chat model must never show tiers;
///   2. always-on families — every DeepSeek / gpt-oss id reasons;
///   3. `o1|o3|o4|gpt-5` prefixes — OpenAI's own naming;
///   4. versioned families — the auto-adapt path for NEW vendor releases;
///   5. unknown id — assume it reasons. This is safe because a wrong guess is
///      self-correcting: the provider retries the turn without thinking
///      parameters and caches that verdict per endpoint (see
///      `is_thinking_rejected`), so the next turn stops sending them.
pub fn reasoning_capable(model: &str) -> bool {
    let m = model.to_lowercase();

    if NEVER_REASONING.iter().any(|n| m.contains(n)) {
        return false;
    }
    if ALWAYS_REASONING.iter().any(|n| m.contains(n)) {
        return true;
    }

    // OpenAI o-series / GPT-5 / GPT-6+. Checked with boundaries so "gpt-4o"
    // is not read as an o-series model. v1.0.103: the list stopped at gpt-5,
    // leaving gpt-6 / chatgpt-6 to the optimistic fallback; name them so the
    // classification is explicit, not accidental.
    let o_series = m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("-o1")
        || m.contains("-o3")
        || m.contains("-o4")
        || m.contains("gpt-5")
        || m.contains("gpt5")
        || m.contains("gpt-6")
        || m.contains("gpt6");
    if o_series {
        return true;
    }
    // `muse-spark` / `muse-glimmer` stay explicit: "muse" alone is a chat model.
    if m.contains("muse-spark") || m.contains("muse-glimmer") {
        return true;
    }

    for rule in VERSIONED_FAMILIES {
        if let Some(pos) = m.find(rule.needle) {
            // A version-less id for a listed family (e.g. `qwen-max`,
            // `mimo`) is treated as reasoning: those families are
            // thinking-first products.
            match version_after(&m[pos..], rule.needle) {
                Some(v) => return v >= rule.min,
                None => return true,
            }
        }
    }

    // Unknown family. Assume it reasons and let the retry+cache path correct
    // us — that is what makes a brand-new vendor work without a code change.
    true
}

/// Check if a model has NATIVE thinking API support (DeepSeek thinking param,
/// Qwen enable_thinking). Used by Auto mode: only these models get reasoning
/// enabled automatically. Other models require explicit `reasoning: on` to
/// trigger the prompt-injection fallback.
/// Delegates to the standalone thinking-control engine's capability registry.
pub fn native_thinking_capable(model: &str, base_url: &str) -> bool {
    crate::thinking::is_native_thinking_capable(model, base_url)
}

/// P31: true when the base URL points at a local Ollama endpoint. Ollama's
/// OpenAI-compatible layer speaks a slightly different dialect (top-level
/// `thinking: true` instead of `enable_thinking`), so the wire builder needs
/// to know which backend it's talking to.
/// Minimal URL splitter for the pieces this module needs: `(host, port)`.
///
/// v1.0.72 (audit P1-3): the crate has no `url` dependency, and pulling one in
/// for two call sites is not worth it. Handles `scheme://[userinfo@]host[:port]`
/// plus bracketed IPv6 literals; returns `None` when there is no host at all.
pub(super) fn split_host_port(raw: &str) -> Option<(String, Option<u16>)> {
    let after_scheme = match raw.split_once("://") {
        Some((_, rest)) => rest,
        None => raw,
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    };
    if authority.is_empty() {
        return None;
    }
    // Bracketed IPv6 literal, optionally followed by ":port".
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        return Some((host.to_ascii_lowercase(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            Some((host.to_ascii_lowercase(), port.parse::<u16>().ok()))
        }
        _ => Some((authority.to_ascii_lowercase(), None)),
    }
}

pub fn is_ollama(base_url: &str) -> bool {
    // v1.0.72 (audit P1-3): `contains("11434")` matched any path/query that
    // happened to embed those digits, and `contains("ollama")` matched a proxy
    // host such as `ollama-proxy.corp.example` that speaks plain OpenAI. Match
    // the PORT and the HOST LABEL exactly instead.
    let Some((host, port)) = split_host_port(base_url) else {
        return false;
    };
    if port == Some(11434) || port == Some(11435) {
        return true;
    }
    host == "ollama"
        || host == "localhost"
        || host.ends_with(".localhost")
        || host
            .split('.')
            .next()
            .map(|label| label.eq_ignore_ascii_case("ollama"))
            .unwrap_or(false)
}

impl OpenAIConfig {
    /// Build config from a `ProviderConfig` (close.toml [[providers]])
    pub fn from_provider_config(pc: &crate::config::ProviderConfig) -> Self {
        Self {
            id: pc.id.clone(),
            base_url: pc.base_url.clone(),
            api_key: pc.api_key.clone(),
            model: pc.model.clone(),
            timeout_secs: 600,
            max_retries: pc.max_retries,
            extra_headers: Vec::new(),
        }
    }

    /// Build config from environment variables:
    ///   CLOSE_OPENAI_BASE_URL, CLOSE_OPENAI_API_KEY, CLOSE_OPENAI_MODEL
    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("CLOSE_OPENAI_BASE_URL").ok()?;
        let model = std::env::var("CLOSE_OPENAI_MODEL").unwrap_or_else(|_| "custom-model".into());
        Some(Self {
            id: std::env::var("CLOSE_OPENAI_ID").unwrap_or_else(|_| "openai".into()),
            base_url,
            api_key: std::env::var("CLOSE_OPENAI_API_KEY")
                .ok()
                .filter(|k| !k.is_empty()),
            model,
            timeout_secs: 600,
            max_retries: std::env::var("CLOSE_OPENAI_MAX_RETRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3),
            extra_headers: Vec::new(),
        })
    }
}
