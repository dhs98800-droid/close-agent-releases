//! `web_search` - web search + page fetch/download
//!
//! Supports configurable engines: DuckDuckGo lite (default, no key),
//! Google (needs a custom endpoint / scraping), Bing (scraping).
//! Engine is chosen via config or `engine` argument.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// Cross-platform browser User-Agent. The audit flagged a hard-coded Windows UA
/// being sent from the macOS build (and vice versa) — report the real platform.
pub fn user_agent() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Close-Code/0.1"
    }
    #[cfg(target_os = "macos")]
    {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) Close-Code/0.1"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "Mozilla/5.0 (X11; Linux x86_64) Close-Code/0.1"
    }
}

pub struct WebSearchTool;

impl Default for WebSearchTool {
    fn default() -> Self {
        Self
    }
}

impl WebSearchTool {
    /// Build from a configured engine name (kept for API compatibility;
    /// engine is also selectable per-call via the `engine` argument)
    pub fn with_engine(_name: &str) -> Self {
        Self
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SearchEngine {
    DuckDuckGo,
    Google,
    Bing,
    Baidu,
    Sogou,
    Wikipedia,
}

impl SearchEngine {
    fn from_name(name: &str) -> Self {
        match name.to_lowercase().as_str() {
            "google" => SearchEngine::Google,
            "duckduckgo" => SearchEngine::DuckDuckGo,
            "baidu" => SearchEngine::Baidu,
            "sogou" => SearchEngine::Sogou,
            "wikipedia" => SearchEngine::Wikipedia,
            // Bing (cn.bing.com) is the most reachable default behind the GFW.
            _ => SearchEngine::Bing,
        }
    }

    fn search_url(&self, query: &str) -> String {
        let q = urlencode(query);
        match self {
            SearchEngine::DuckDuckGo => format!("https://html.duckduckgo.com/html/?q={q}"),
            SearchEngine::Google => format!("https://www.google.com/search?q={q}"),
            SearchEngine::Bing => format!("https://cn.bing.com/search?q={q}"),
            SearchEngine::Baidu => format!("https://www.baidu.com/s?wd={q}"),
            SearchEngine::Sogou => format!("https://www.sogou.com/web?query={q}"),
            SearchEngine::Wikipedia => format!("https://zh.wikipedia.org/w/api.php?action=query&list=search&srsearch={q}&format=json&srlimit=10"),
        }
    }

    #[allow(dead_code)] // P16: URL-based dispatch (parse_for_url) superseded this
    fn parse_results(&self, html: &str, limit: usize) -> Vec<SearchResult> {
        match self {
            SearchEngine::DuckDuckGo => parse_duckduckgo(html, limit),
            SearchEngine::Google => parse_google(html, limit),
            SearchEngine::Bing => parse_bing(html, limit),
            SearchEngine::Baidu | SearchEngine::Sogou | SearchEngine::Wikipedia => parse_generic(html, limit),
        }
    }

    /// P17 task 2: pick a source by query language (Chinese→baidu, else bing).
    fn auto_for(query: &str) -> Self {
        let cjk = query.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
        if cjk { SearchEngine::Baidu } else { SearchEngine::Bing }
    }

    /// P17 task 2: display name for the tool card.
    fn name(&self) -> &'static str {
        match self {
            SearchEngine::DuckDuckGo => "duckduckgo",
            SearchEngine::Google => "google",
            SearchEngine::Bing => "bing",
            SearchEngine::Baidu => "baidu",
            SearchEngine::Sogou => "sogou",
            SearchEngine::Wikipedia => "wikipedia",
        }
    }
}

#[derive(Debug, Clone)]
struct SearchResult {
    title: String,
    url: String,
    snippet: String,
}

impl Tool for WebSearchTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_search".into(),
            description: "Search the web and/or fetch a webpage. \
                Returns ranked results with title/url/snippet. \
                Set 'source' to pick a source (hint: Chinese→baidu/sogou, English→bing/google/duckduckgo, encyclopedia→wikipedia). \
                Set 'download':true to save a page to a temp file. \
                Set 'url' to fetch a specific page directly."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["query"],
                serde_json::json!({
                    "query": { "type": "string", "description": "Search query or URL to fetch" },
                    "source": { "type": "string", "enum": ["auto", "bing", "google", "baidu", "sogou", "duckduckgo", "wikipedia", "searxng"], "description": "Search source (auto picks by query language)" },
                    "download": { "type": "boolean", "description": "If true, download the top result page to a temp file" },
                    "max_results": { "type": "integer", "description": "Max results to return (1-10, default 5)", "minimum": 1, "maximum": 10 }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
        if query.is_empty() {
            return Err(anyhow::anyhow!("web_search: missing 'query' argument"));
        }
        // P17 task 2: `source` param (default auto). `engine` kept for back-compat.
        let source = args.get("source").and_then(|v| v.as_str())
            .or_else(|| args.get("engine").and_then(|v| v.as_str()))
            .unwrap_or("auto");
        let engine = if source == "auto" {
            SearchEngine::auto_for(query)
        } else {
            SearchEngine::from_name(source)
        };
        let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(5).min(10) as usize;
        let download = args.get("download").and_then(|v| v.as_bool()).unwrap_or(false);

        web_search(&engine, query, max, download)
    }
}

fn web_search(
    engine: &SearchEngine,
    query: &str,
    max: usize,
    download: bool,
) -> anyhow::Result<ToolOutput> {
    // P22 task 4: per-request timeout sized to the rotation budget (12s total)
    // so a slow endpoint cannot stretch a single web_search call to minutes;
    // reqwest respects HTTP(S)_PROXY.
    let client = crate::net::blocking_builder_rotating("tool:web_search")
        .timeout(std::time::Duration::from_secs(12))
            .user_agent(user_agent())
        .build()?;

    if query.starts_with("http://") || query.starts_with("https://") {
        // v3.0 R13-A: one check per request, at the one place this pool sends.
        crate::net::check("tool:web_search", query)?;
        return fetch_page(&client, query);
    }

    // P14 task 1: optional stable API channel (brave/tavily/searxng) first.
    let cfg = crate::config::Config::load_auto();
    // T-P2-58: `search_api` answered `Option`, so every reason the configured
    // provider failed (a bad key, a 401, a net-policy refusal, an unparsable
    // body) was discarded — the final error said "all endpoints failed" and the
    // provider that was ACTUALLY configured was never mentioned. The reasons are
    // collected and printed below.
    let mut api_failures: Vec<String> = Vec::new();
    if !cfg.tools.search_provider.is_empty() {
        if let Some(results) = search_api(&client, &cfg, query, max, &mut api_failures) {
            // T-P1-23: a provider that answered with zero results is an empty
            // answer, not a silent fall-through to the rotation pool.
            if results.is_empty() {
                return Ok(format!(
                    "no results for '{query}' — the configured provider `{}` answered with an empty result set. This is not a network failure.",
                    cfg.tools.search_provider
                ));
            }
            return render_results(&client, results, download);
        }
        tracing::warn!(
            provider = %cfg.tools.search_provider,
            reasons = ?api_failures,
            "search API channel failed; falling back to rotation"
        );
    }

    // P16: health-ordered rotation with a 3-try / 12s budget.
    let candidates = search_candidates(engine, query);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
    let mut failures: Vec<String> = Vec::new();
    // T-P1-23: an endpoint that ANSWERED with zero parsable results is a
    // different event from one that failed. It used to be counted as a failure,
    // and two empty queries in a row opened the 300 s circuit for that endpoint —
    // a legitimate "no hits" answer could disable the search pool for five
    // minutes and make the NEXT search fail with "all endpoints failed".
    let mut answered_empty: Vec<String> = Vec::new();
    let mut tried = 0usize;
    for url in &candidates {
        if tried >= 3 || std::time::Instant::now() >= deadline {
            break;
        }
        if breaker_is_open(url) {
            failures.push(format!("{url}: (circuit open)"));
            continue;
        }
        tried += 1;
        let start = std::time::Instant::now();
        match search_once(&client, url, engine, max) {
            Ok(results) if results.is_empty() => {
                // Answered, parsed, zero hits: healthy endpoint, empty result.
                breaker_record_success(url);
                record_latency(url, start.elapsed());
                answered_empty.push(format!("{url}: answered with 0 results"));
            }
            Ok(results) => {
                breaker_record_success(url);
                let latency = start.elapsed();
                record_latency(url, latency);
                // P16: surface the endpoint + latency; P17: source + first title.
                let first_title = results.first().map(|r| r.title.clone()).unwrap_or_default();
                let mut out = render_results(&client, results, download)?;
                out = format!(
                    "[source: {} · endpoint: {} · {}ms · top: {}]\n{}",
                    engine.name(), url, latency.as_millis(), first_title, out
                );
                return Ok(out);
            }

            Err(e) => {
                failures.push(format!("{url}: {e}"));
                breaker_record_failure(url);
            }
        }
    }

    // T-P1-23: if every reachable endpoint answered and simply had no hits, the
    // honest answer is "no results", not an error. Only a run where nothing
    // answered at all is a failure.
    if !answered_empty.is_empty() && failures.is_empty() {
        let latency_note = if answered_empty.len() > 1 {
            format!(" ({} endpoints)", answered_empty.len())
        } else {
            String::new()
        };
        return Ok(format!(
            "no results for '{query}'{latency_note} — the endpoint answered and the page parsed to zero hits. This is not a network failure; try different words, or set 'source' to another engine.\n{}",
            answered_empty
                .iter()
                .map(|e| format!("  - {e}\n"))
                .collect::<String>()
        ));
    }

    // P14 task 1: never fail silently — report the root-cause table.
    let mut table = String::from("web_search endpoint diagnostics:\n");
    for why in &api_failures {
        table.push_str(&format!("  - configured provider: {why}\n"));
    }
    for f in &failures {
        table.push_str(&format!("  - {f}\n"));
    }
    Err(anyhow::anyhow!(
        "{table}All {} endpoints were tried and failed; retry later. Hint: check network reachability / proxy (HTTP_PROXY·HTTPS_PROXY) / whether login is required.",
        candidates.len()
    ))
}

/// P16: ordered candidate search URLs (≥10 pool + configured list).
fn search_candidates(engine: &SearchEngine, query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cfg = crate::config::Config::load_auto();
    // Editable list first (settings-appendable).
    for ep in &cfg.tools.search_endpoints {
        if !ep.trim().is_empty() {
            out.push(fill_endpoint(ep, query));
        }
    }
    if let Some(ep) = &cfg.tools.search_endpoint {
        if !ep.trim().is_empty() {
            out.push(fill_endpoint(ep, query));
        }
    }
    // The built-in pool (≥10) — the engine default is included first.
    let mut pool: Vec<String> = ENDPOINT_POOL
        .iter()
        .map(|t| t.replace("{q}", &urlencode(query)))
        .collect();
    if let Some(pos) = pool.iter().position(|u| *u == engine.search_url(query)) {
        // engine default already in pool; keep it first
        let first = pool.remove(pos);
        pool.insert(0, first);
    } else {
        pool.insert(0, engine.search_url(query));
    }
    out.extend(pool);
    out.dedup();
    // Order by last-known latency (health manager): fastest first, unknown last.
    order_by_health(out)
}

/// P16: built-in endpoint pool (≥10). `{q}` is replaced with the encoded query.
/// Ordered reachability-first: cn.bing / bing / sogou / baidu are reachable
/// behind the GFW; ddg / google / searxng / ecosia are blocked and kept last as
/// last-resort fallbacks.
const ENDPOINT_POOL: &[&str] = &[
    "https://cn.bing.com/search?q={q}",
    "https://www.bing.com/search?q={q}",
    "https://www.sogou.com/web?query={q}",
    "https://www.baidu.com/s?wd={q}",
    "https://cn.bing.com/search?q={q}&format=rss",
    "https://html.duckduckgo.com/html/?q={q}",
    "https://lite.duckduckgo.com/lite/?q={q}",
    "https://www.google.com/search?q={q}",
    "https://searx.be/search?q={q}&format=json",
    "https://paulgo.io/search?q={q}",
    "https://search.brave.com/search?q={q}",
    "https://www.ecosia.org/search?q={q}",
];

fn fill_endpoint(ep: &str, query: &str) -> String {
    let q = urlencode(query);
    if ep.contains("{query}") {
        ep.replace("{query}", &q)
    } else {
        let sep = if ep.contains('?') { "&q=" } else { "/?q=" };
        format!("{}{}{}", ep.trim_end_matches('/'), sep, q)
    }
}

/// P14 task 1: optional API channel (brave / tavily / searxng).
fn search_api(
    client: &reqwest::blocking::Client,
    cfg: &crate::config::Config,
    query: &str,
    max: usize,
    why: &mut Vec<String>,
) -> Option<Vec<SearchResult>> {
    let key = cfg.tools.search_key.trim();
    let url = cfg.tools.search_url.trim();
    let provider = cfg.tools.search_provider.as_str();
    match cfg.tools.search_provider.as_str() {
        "brave" => {
            let u = format!("https://api.search.brave.com/res/v1/web/search?q={}&count={}", urlencode(query), max);
            if let Err(e) = crate::net::check("tool:web_search", &u) {
                why.push(format!("{provider}: egress gate refused the request ({e})"));
                return None;
            }
            let resp = client.get(&u).header("X-Subscription-Token", key).send().map_err(|e| {
                why.push(format!("{provider}: request failed ({e})"));
            }).ok()?;
            if !resp.status().is_success() {
                why.push(format!("{provider}: HTTP {}", resp.status()));
                return None;
            }
            let v: serde_json::Value = resp.json().map_err(|e| {
                why.push(format!("{provider}: the answer is not JSON ({e})"));
            }).ok()?;
            json_api_results(&v, max, provider, why)
        }
        "tavily" => {
            let u = "https://api.tavily.com/search".to_string();
            if let Err(e) = crate::net::check("tool:web_search", &u) {
                why.push(format!("{provider}: egress gate refused the request ({e})"));
                return None;
            }
            let resp = client.post(&u).json(&serde_json::json!({
                "api_key": key, "query": query, "max_results": max
            })).send().map_err(|e| {
                why.push(format!("{provider}: request failed ({e})"));
            }).ok()?;
            if !resp.status().is_success() {
                why.push(format!("{provider}: HTTP {}", resp.status()));
                return None;
            }
            let v: serde_json::Value = resp.json().map_err(|e| {
                why.push(format!("{provider}: the answer is not JSON ({e})"));
            }).ok()?;
            json_api_results(&v, max, provider, why)
        }
        "searxng" => {
            let base = if url.is_empty() { "https://searx.be".to_string() } else { url.to_string() };
            let u = format!("{}/search?q={}&format=json", base.trim_end_matches('/'), urlencode(query));
            if let Err(e) = crate::net::check("tool:web_search", &u) {
                why.push(format!("{provider}: egress gate refused the request ({e})"));
                return None;
            }
            let resp = client.get(&u).send().map_err(|e| {
                why.push(format!("{provider}: request failed ({e})"));
            }).ok()?;
            if !resp.status().is_success() {
                why.push(format!("{provider}: HTTP {}", resp.status()));
                return None;
            }
            let v: serde_json::Value = resp.json().map_err(|e| {
                why.push(format!("{provider}: the answer is not JSON ({e})"));
            }).ok()?;
            json_api_results(&v, max, provider, why)
        }
        other => {
            why.push(format!(
                "{other}: unknown search provider (set [tools] search_provider to brave | tavily | searxng)"
            ));
            None
        }
    }
}

/// Turn a configured-provider JSON answer into results, recording WHY it was
/// rejected when the shape is unusable.
///
/// P1-24: `parse_json_results` used to fold a valid answer with zero hits into
/// `None`, the same value as a broken response, so `search_api` returned
/// `None` with no reason and the caller rotated to Bing/Baidu as if the
/// configured channel had failed. An empty, well-formed result set is now
/// `Some(vec![])` — the caller's "no results" branch answers it honestly —
/// and only a malformed shape returns `None`, with a reason pushed to `why`.
fn json_api_results(
    v: &serde_json::Value,
    max: usize,
    provider: &str,
    why: &mut Vec<String>,
) -> Option<Vec<SearchResult>> {
    match parse_json_results(v, max) {
        Some(r) => Some(r),
        None => {
            why.push(format!(
                "{provider}: the JSON answer has no usable results array (expected results[] or web.results[])"
            ));
            None
        }
    }
}

/// Parse provider JSON into SearchResult list (handles brave/tavily/searxng shapes).
///
/// `Some(vec![])` is a VALID empty answer (the provider found nothing);
/// `None` means the JSON did not have the expected results array at all.
fn parse_json_results(v: &serde_json::Value, max: usize) -> Option<Vec<SearchResult>> {
    let mut out = Vec::new();
    // brave: { web: { results: [{title, url, description}] } }
    // tavily: { results: [{title, url, content}] }
    // searxng: { results: [{title, url, content}] }
    let results = v.get("results").or_else(|| v.get("web").and_then(|w| w.get("results")))?;
    let arr = results.as_array()?;
    for r in arr.iter().take(max) {
        let title = r.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let url = r.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let snippet = r.get("content").or_else(|| r.get("description"))
            .and_then(|x| x.as_str()).unwrap_or("").to_string();
        if !url.is_empty() {
            out.push(SearchResult { title, url, snippet });
        }
    }
    Some(out)
}

// ===== P14 task 1: circuit breaker =====
struct Breaker {
    failures: u32,
    cooldown_until: Option<std::time::Instant>,
}

fn breakers() -> &'static std::sync::Mutex<std::collections::HashMap<String, Breaker>> {
    static B: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Breaker>>> =
        std::sync::OnceLock::new();
    B.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Whether the endpoint is currently open (in cooldown after ≥2 failures).
fn breaker_is_open(endpoint: &str) -> bool {
    let map = breakers().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(endpoint) {
        Some(b) => b.cooldown_until.map(|t| t > std::time::Instant::now()).unwrap_or(false),
        None => false,
    }
}

fn breaker_record_success(endpoint: &str) {
    breakers().lock().unwrap_or_else(|e| e.into_inner()).remove(endpoint);
}

/// Record a failure; opens the circuit (300s cooldown) after 2 consecutive fails.
fn breaker_record_failure(endpoint: &str) {
    let mut map = breakers().lock().unwrap_or_else(|e| e.into_inner());
    let b = map.entry(endpoint.to_string()).or_insert(Breaker { failures: 0, cooldown_until: None });
    b.failures += 1;
    if b.failures >= 2 {
        b.cooldown_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(300));
        b.failures = 0;
    }
}

/// P14 task 1: reset all circuit breakers (health probe / tests).
pub fn reset_breakers() {
    breakers().lock().unwrap_or_else(|e| e.into_inner()).clear();
}

// ===== P16: health manager (latency cache + ordering) =====

fn latencies() -> &'static std::sync::Mutex<std::collections::HashMap<String, Option<std::time::Duration>>> {
    static L: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Option<std::time::Duration>>>> =
        std::sync::OnceLock::new();
    L.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Record the latency of a successful search (health manager).
pub fn record_latency(url: &str, d: std::time::Duration) {
    latencies().lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), Some(d));
}

/// Order candidates by last-known latency: fastest first, unknown (not yet
/// probed) last — stable for equal keys.
fn order_by_health(candidates: Vec<String>) -> Vec<String> {
    let lat = latencies().lock().unwrap_or_else(|e| e.into_inner());
    let mut known: Vec<(String, std::time::Duration)> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for c in candidates {
        match lat.get(&c) {
            Some(Some(d)) => known.push((c, *d)),
            _ => unknown.push(c),
        }
    }
    known.sort_by_key(|(_, d)| *d);
    let mut out: Vec<String> = known.into_iter().map(|(c, _)| c).collect();
    out.extend(unknown);
    out
}

/// P16: probe one endpoint for latency (bounded 2s) without consuming the call
/// budget. A `Some` duration means the endpoint responded.
pub fn probe_latency(client: &reqwest::blocking::Client, url: &str) -> Option<std::time::Duration> {
    let start = std::time::Instant::now();
    // v3.0 R13-A: a health probe is still egress; it goes through the gate too.
    if crate::net::check("tool:web_search", url).is_err() {
        return None;
    }
    let probe_client = crate::net::blocking_builder_for("tool:web_search", url)
        .timeout(std::time::Duration::from_secs(2))
        .user_agent("Mozilla/5.0 Close-Code/0.1")
        .build()
        .ok()?;
    // HEAD first, fall back to GET.
    let ok = probe_client
        .head(url)
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false)
        || probe_client
            .get(url)
            .send()
            .map(|r| r.status().is_success())
            .unwrap_or(false);
    let d = start.elapsed();
    let _ = client; // keep signature uniform
    if ok {
        latencies().lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), Some(d));
        Some(d)
    } else {
        latencies().lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_string(), None);
        None
    }
}

/// Generic HTML link extractor for pool endpoints without a dedicated parser
/// (baidu/sogou/ecosia/searxng HTML, etc.).
fn parse_generic(html: &str, limit: usize) -> Vec<SearchResult> {
    let mut results = Vec::new();
    let mut pos = 0;
    while results.len() < limit {
        let Some(idx) = html[pos..].find("<a ") else { break };
        let abs = pos + idx;
        let Some(href_start) = html[abs..].find("href=\"") else { break };
        let href_begin = abs + href_start + 6;
        let Some(href_end) = html[href_begin..].find('"') else { break };
        let url = html[href_begin..href_begin + href_end].to_string();
        let Some(gt) = html[href_begin + href_end..].find('>') else { break };
        let title_begin = href_begin + href_end + gt + 1;
        let Some(lt) = html[title_begin..].find('<') else { break };
        let title = html[title_begin..title_begin + lt].trim().to_string();
        if url.starts_with("http") && !title.is_empty() {
            results.push(SearchResult { title, url, snippet: String::new() });
        }
        pos = title_begin + lt;
    }
    results
}

/// Pick the parser for a URL: engine-specific for the 3 known engines, generic
/// otherwise.
fn parse_for_url(url: &str, engine: &SearchEngine, html: &str, limit: usize) -> Vec<SearchResult> {
    // P1-23: choose the parser from the HOST (and the path for Wikipedia's
    // api.php), never from the whole URL. The query string stays URL-encoded
    // except for '.', so a Bing query for "google.com" produced an URL that
    // contains "google." and was parsed with the Google parser — zero results
    // and a false "no results" answer.
    let l = url.to_lowercase();
    let after_scheme = l.split_once("://").map(|(_, rest)| rest).unwrap_or(&l);
    let (authority, path_and_rest) = match after_scheme.find('/') {
        Some(i) => (&after_scheme[..i], &after_scheme[i..]),
        None => (after_scheme, ""),
    };
    let host = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let path = path_and_rest.split(['?', '#']).next().unwrap_or("");
    if path.contains("w/api.php") || *engine == SearchEngine::Wikipedia {
        parse_wikipedia_json(html, limit)
    } else if host.contains("duckduckgo") {
        parse_duckduckgo(html, limit)
    } else if host.contains("google.") {
        parse_google(html, limit)
    } else if host.contains("bing.") {
        parse_bing(html, limit)
    } else if host.contains("searx") && l.contains("format=json") {
        parse_json_results(&serde_json::from_str(html).unwrap_or(serde_json::json!({})), limit)
            .unwrap_or_default()
    } else {
        let _ = engine;
        parse_generic(html, limit)
    }
}

/// P17 task 2: parse Wikipedia search API JSON (title/url/snippet).
fn parse_wikipedia_json(json: &str, limit: usize) -> Vec<SearchResult> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let results = v
        .get("query")
        .and_then(|q| q.get("search"))
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    for r in results.iter().take(limit) {
        let title = r.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let snippet = r.get("snippet").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let url = format!(
            "https://zh.wikipedia.org/wiki/{}",
            urlencode(&title).replace("+", "_")
        );
        if !title.is_empty() {
            out.push(SearchResult {
                title,
                url,
                snippet: strip_html(&snippet),
            });
        }
    }
    out
}

/// One search attempt (10s timeout via client). No in-function retry — the
/// caller rotates immediately on failure (P14 task 1).
fn search_once(
    client: &reqwest::blocking::Client,
    url: &str,
    engine: &SearchEngine,
    max: usize,
) -> anyhow::Result<Vec<SearchResult>> {
    // v3.0 R13-A: the pool rotates many endpoints through one client, so the
    // decision is per REQUEST, not per client.
    crate::net::check("tool:web_search", url)?;
    match client.get(url).send() {
        Ok(r) if r.status().is_success() => {
            // P2-36 same family: a body read failure in the search path must
            // fail the attempt (so the caller rotates), not look like an empty
            // results page.
            let html = r.text().map_err(|e| {
                anyhow::anyhow!("could not read the search response body: {}", crate::net::explain(&e))
            })?;
            // T-P1-23: an empty parse is NOT `None` (which the caller counted as
            // a failure). The endpoint is healthy; the query simply has no hits.
            Ok(parse_for_url(url, engine, &html, max))
        }
        Ok(r) => Err(anyhow::anyhow!("HTTP {}", r.status())),
        Err(e) if e.is_timeout() => Err(anyhow::anyhow!("timeout")),
        Err(e) if e.is_connect() => Err(anyhow::anyhow!("connect/DNS error: {e}")),
        Err(e) => Err(anyhow::anyhow!("network error: {e}")),
    }
}

fn render_results(
    client: &reqwest::blocking::Client,
    results: Vec<SearchResult>,
    download: bool,
) -> anyhow::Result<ToolOutput> {
    let mut out = String::new();
    for (i, r) in results.iter().enumerate() {
        out.push_str(&format!("{}. {}\n   {}\n   {}\n", i + 1, r.title, r.url, r.snippet));
    }

    if download {
        if let Some(first) = results.first() {
            let dir = std::env::temp_dir().join("close_downloads");
            std::fs::create_dir_all(&dir).ok();
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = dir.join(format!("page_{}.html", ts));
            // T-P1-24: `net::check` is the single egress gate for every request
            // this tool makes — except this one, which went straight to the
            // client. A search result could therefore make the app fetch ANY
            // url (including a private address the gate refuses) and write it to
            // disk without the check ever running.
            crate::net::check("tool:web_search.download", &first.url)?;
            match client.get(&first.url).send() {
                Ok(r) if r.status().is_success() => {
                    // P2-36 same family: a body read failure is a failed
                    // download, not an empty page.
                    let body = match r.text() {
                        Ok(b) => b,
                        Err(e) => {
                            out.push_str(&format!(
                                "\n[download failed] {} -> could not read body: {}\n",
                                first.url,
                                crate::net::explain(&e)
                            ));
                            return Ok(out.trim_end().to_string());
                        }
                    };
                    if body.is_empty() {
                        out.push_str(&format!("\n[download failed] {} returned an empty body\n", first.url));
                    } else {
                        // P2-35: a failed write used to be discarded with .ok()
                        // while the reply still said [downloaded] <path>.
                        match std::fs::write(&path, &body) {
                            Ok(()) => out.push_str(&format!("\n[downloaded] {}\n", path.display())),
                            Err(e) => out.push_str(&format!(
                                "\n[download failed] {} -> could not write {}: {}\n",
                                first.url,
                                path.display(),
                                e
                            )),
                        }
                    }
                }
                Ok(r) => out.push_str(&format!("\n[download failed] {} -> HTTP {}\n", first.url, r.status())),
                Err(e) => out.push_str(&format!("\n[download failed] {} -> {}\n", first.url, crate::net::explain(&e))),
            }
        }
    }

    Ok(out.trim_end().to_string())
}

pub(crate) fn fetch_page(client: &reqwest::blocking::Client, url: &str) -> anyhow::Result<ToolOutput> {
    // P17 task 2: 10s timeout + redirect follow (max 5 hops) + gzip (client).
    // v3.0 R13-A: a hop the policy refused keeps its reason here.
    let resp = client
        .get(url)
        .send()
        .map_err(|e| anyhow::anyhow!("{}", crate::net::explain(&e)))?;
    let status = resp.status();
    // T-P1-21: the charset in the HTTP HEADER is authoritative and arrives
    // BEFORE the body; it used to be ignored, so a page served as
    // `text/html; charset=gbk` (many Chinese sites do not repeat it in <meta>)
    // came back as mojibake with no error.
    let header_charset = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(charset_from_content_type);
    // P2-36: a body read failure (connection cut mid-body, truncated
    // Content-Length, decode error) used to become an empty page that was
    // returned as Ok — the model then answered "the page is empty". It is an
    // error and must be reported as one.
    let bytes = resp
        .bytes()
        .map_err(|e| anyhow::anyhow!("fetch_page: could not read the response body from {url}: {}", crate::net::explain(&e)))?;

    // Encoding: header charset → BOM → <meta charset> → UTF-8 fallback.
    let text = decode_html(&bytes, header_charset.as_deref());
    // Extract title + main text (strip script/style/nav/header/footer).
    let title = extract_title(&text);
    let body = strip_html_body(&text);
    // Cap at ~8k tokens (bytes/3.5 ≈ tokens).
    let body = truncate_body_marked(&body, 8_000 * 4);

    // T-P1-27: the GET path had the same hole as the JSON path — a 404/500 page
    // was handed over as the page's content, with the status merely mentioned.
    let mut out = format!("url: {url}\nstatus: {status}\ntitle: {title}\n");
    if let Some(banner) = crate::tools::fetch_page::status_note(status.as_u16()) {
        out.push_str(&banner);
        out.push('\n');
    }
    out.push_str("content:\n");
    out.push_str(&body);
    Ok(out)
}

/// Cap a page body at `max` characters, SAYING so when it cuts.
///
/// T-P1-22: the body used to be cut with `chars().take(max)` and nothing else.
/// The model then saw a page that simply ended and could not tell a short page
/// from one 60k characters long — so it answered from an incomplete document
/// believing it had all of it.
fn truncate_body_marked(body: &str, max: usize) -> String {
    let total = body.chars().count();
    if total <= max {
        return body.to_string();
    }
    let kept: String = body.chars().take(max).collect();
    format!(
        "{kept}\n\n[... truncated: the page has {total} characters, only the first {max} are shown. Fetch a section anchor or use a shell tool for the rest.]"
    )
}

/// The charset parameter of a `Content-Type:` header, lower-cased.
///
/// T-P1-21: only the `<meta charset>` declaration used to be read, so a page
/// that declared its encoding ONLY in the header (legal, and common on Chinese
/// sites) was decoded as UTF-8 and came back as mojibake with no error.
fn charset_from_content_type(value: &str) -> Option<String> {
    let lowered = value.to_ascii_lowercase();
    let idx = lowered.find("charset=")?;
    let rest = &lowered[idx + "charset=".len()..];
    // A quoted parameter (`charset="gb18030"`) is legal; the quote is part of
    // the syntax, not of the name.
    let rest = rest.trim_start_matches(['"', '\'']);
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let name = name.trim_matches(|c| c == '"' || c == '\'').to_string();
    if name.is_empty() { None } else { Some(name) }
}

/// Map a charset name onto the decoder we have (None = not recognised).
fn decoder_for(name: &str) -> Option<&'static encoding_rs::Encoding> {
    match name {
        // gb18030 is a strict superset of gbk/gb2312 and is what the WHATWG
        // encoding standard maps all three onto (T-P1-21: gb18030 was missing).
        "gbk" | "gb2312" | "gb18030" | "x-gbk" | "cp936" => Some(encoding_rs::GB18030),
        "big5" | "big5-hkscs" | "cp950" => Some(encoding_rs::BIG5),
        "utf-8" | "utf8" => Some(encoding_rs::UTF_8),
        "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" => Some(encoding_rs::WINDOWS_1252),
        "shift_jis" | "shift-jis" | "sjis" | "cp932" => Some(encoding_rs::SHIFT_JIS),
        "euc-kr" | "cp949" => Some(encoding_rs::EUC_KR),
        _ => None,
    }
}

/// P17 task 2: decode HTML bytes. Order: BOM, then the HTTP header charset (when
/// the caller has one), then `<meta charset>` in the first 4 KB, then UTF-8.
///
/// Each step is a DECLARATION by the server or the document itself; guessing
/// before reading them is what produces mojibake that looks like a parse bug.
fn decode_html(bytes: &[u8], header_charset: Option<&str>) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // A UTF-8 BOM outranks every declaration.
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).to_string();
    }
    // The HTTP header, when there is one.
    let declared = header_charset.and_then(decoder_for);
    // Then the document's own declaration.
    let enc = declared.or_else(|| {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_lowercase();
        let idx = head.find("charset=")?;
        let rest = &head[idx + "charset=".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .collect();
        decoder_for(name.trim_matches(|c| c == '"' || c == '\''))
    });
    match enc {
        Some(e) => {
            let (cow, _used, _errors) = e.decode(bytes);
            cow.into_owned()
        }
        None => String::from_utf8_lossy(bytes).to_string(),
    }
}

/// P17 task 2: extract <title>…</title> from raw HTML.
fn extract_title(html: &str) -> String {
    let l = html.to_ascii_lowercase();
    if let (Some(s), Some(e)) = (l.find("<title"), l.find("</title>")) {
        // A malformed/attacker page can put </title> before <title; guard the
        // ordering and the derived start so the slice can never panic.
        let start = html[s..].find('>').map(|i| s + i + 1).unwrap_or(s);
        if e > start {
            let title = html[start..e].trim().to_string();
            if !title.is_empty() {
                return title;
            }
        }
    }
    String::new()
}

/// P17 task 2: HTML → main text (drop script/style/nav/header/footer/iframe).
fn strip_html_body(html: &str) -> String {
    // Remove script/style/nav/header/footer/iframe/svg blocks first.
    let mut cleaned = html.to_string();
    for (open, close) in [
        ("<script", "</script>"),
        ("<style", "</style>"),
        ("<nav", "</nav>"),
        ("<header", "</header>"),
        ("<footer", "</footer>"),
        ("<iframe", "</iframe>"),
        ("<svg", "</svg>"),
    ] {
        let mut out = String::new();
        let mut rest = cleaned.as_str();
        while let Some(s) = rest.to_ascii_lowercase().find(open) {
            out.push_str(&rest[..s]);
            let after_open = &rest[s..];
            match after_open.to_ascii_lowercase().find(close) {
                Some(e) => rest = &after_open[e + close.len()..],
                None => {
                    // T-P2-56: an unclosed block tag (a truncated page, or a
                    // sloppy one) used to DROP everything after it, so a cut-off
                    // <nav> erased the whole article. Skip the tag itself and
                    // keep the text: losing one navigation block is acceptable,
                    // losing the page is not.
                    let after_tag = after_open.find('>').map(|p| p + 1).unwrap_or(after_open.len());
                    rest = &after_open[after_tag..];
                    break;
                }
            }
        }
        out.push_str(rest);
        cleaned = out;
    }
    strip_html(&cleaned)
}

/// Very small HTML -> text extraction (good enough for previews)
/// Decode the entities a READER sees (T-P2-57).
///
/// `&amp;` used to reach the model verbatim, so an article about `a && b` came
/// back as `a &amp;&amp; b`. `&amp;` is decoded LAST so `&amp;lt;` becomes `&lt;`
/// (the entity the page actually meant) and not `<`.
fn decode_basic_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn strip_html(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    // T-P2-57: every tag boundary used to become one space and the whole result
    // was re-joined with `split_whitespace()`, so a table collapsed into a word
    // soup, a <pre> block lost its line breaks, and entities were left encoded.
    let mut pre = false;
    let lower = html.to_ascii_lowercase();
    // Single byte cursor over the ORIGINAL string. ASCII case-folding keeps
    // `lower` byte-for-byte aligned with `html`, so indices are safe to reuse.
    let mut idx = 0usize;
    while idx < html.len() {
        let c = html[idx..].chars().next().unwrap();
        if c == '<' {
            if lower[idx..].starts_with("<script") {
                if let Some(end) = lower[idx..].find("</script>") {
                    idx += end + "</script>".len();
                    continue;
                }
            }
            if lower[idx..].starts_with("<style") {
                if let Some(end) = lower[idx..].find("</style>") {
                    idx += end + "</style>".len();
                    continue;
                }
            }
            // Block and cell boundaries: keep them as line/column breaks.
            if lower[idx..].starts_with("<pre") {
                pre = true;
            } else if lower[idx..].starts_with("</pre") {
                pre = false;
                out.push('\n');
            } else if lower[idx..].starts_with("<td") || lower[idx..].starts_with("<th") {
                out.push_str(" | ");
            } else if lower[idx..].starts_with("<tr")
                || lower[idx..].starts_with("<br")
                || lower[idx..].starts_with("<p")
                || lower[idx..].starts_with("</p")
                || lower[idx..].starts_with("<li")
                || lower[idx..].starts_with("<div")
                || lower[idx..].starts_with("</div")
                || lower[idx..].starts_with("<h1")
                || lower[idx..].starts_with("<h2")
                || lower[idx..].starts_with("<h3")
            {
                out.push('\n');
            }
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
            if !pre {
                out.push(' ');
            }
        } else if !in_tag {
            out.push(c);
        }
        idx += c.len_utf8();
    }
    // Collapse runs of SPACES but never newlines, so the structure above
    // survives, then decode the entities.
    let mut normalized = String::with_capacity(out.len());
    let mut last_space = false;
    for ch in out.chars() {
        match ch {
            '\n' => {
                normalized.push('\n');
                last_space = false;
            }
            ' ' | '\t' | '\r' => {
                if !last_space {
                    normalized.push(' ');
                    last_space = true;
                }
            }
            _ => {
                normalized.push(ch);
                last_space = false;
            }
        }
    }
    decode_basic_entities(normalized.trim())
}

fn urlencode(s: &str) -> String {
    // Minimal percent-encoding for query strings
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

// --- HTML parsing (best-effort, per engine) ---

fn parse_duckduckgo(html: &str, limit: usize) -> Vec<SearchResult> {
    // lite.duckduckgo.com output: links in <a rel="nofollow" href="...">title</a>
    let mut results = Vec::new();
    let mut pos = 0;
    while results.len() < limit {
        let Some(link_start) = html[pos..].find("<a ") else { break };
        let abs = pos + link_start;
        let Some(href_start) = html[abs..].find("href=\"") else { break };
        let href_begin = abs + href_start + 6;
        let Some(href_end) = html[href_begin..].find('"') else { break };
        let url = html[href_begin..href_begin + href_end].to_string();
        let Some(gt) = html[href_begin + href_end..].find('>') else { break };
        let title_begin = href_begin + href_end + gt + 1;
        let Some(lt) = html[title_begin..].find('<') else { break };
        let title = html[title_begin..title_begin + lt].trim().to_string();
        if !url.is_empty() && !url.starts_with("//") {
            results.push(SearchResult { title, url, snippet: String::new() });
        }
        pos = title_begin + lt;
    }
    results
}

fn parse_google(html: &str, limit: usize) -> Vec<SearchResult> {
    // Google: <a href="/url?q=REAL_URL&amp;...">Title</a> with snippet in <div>
    let mut results = Vec::new();
    let mut pos = 0;
    while results.len() < limit {
        let Some(idx) = html[pos..].find("href=\"/url?q=") else { break };
        let abs = pos + idx;
        let url_start = abs + 13;
        let url_end = html[url_start..].find('&').unwrap_or(0);
        let url = html[url_start..url_start + url_end].to_string();
        let Some(after) = html[url_start..].find(">") else { break };
        let title_start = url_start + after + 1;
        let title_end = html[title_start..].find('<').unwrap_or(0);
        let title = html[title_start..title_start + title_end].trim().to_string();
        if !url.is_empty() {
            results.push(SearchResult { title, url, snippet: String::new() });
        }
        pos = title_start + title_end;
    }
    results
}

fn parse_bing(html: &str, limit: usize) -> Vec<SearchResult> {
    // Bing: <h2 ...><a ... href="URL">Title</a></h2> ... <p>snippet</p>.
    // Attributes may appear between `<a` and `href`, so match loosely.
    let mut results = Vec::new();
    let mut pos = 0;
    while results.len() < limit {
        let Some(h2_idx) = html[pos..].find("<h2") else { break };
        let h2_abs = pos + h2_idx;
        let Some(a_idx) = html[h2_abs..].find("<a ") else { break };
        let a_abs = h2_abs + a_idx;
        let Some(href_idx) = html[a_abs..].find("href=\"") else { break };
        let href_begin = a_abs + href_idx + 6;
        let Some(href_end) = html[href_begin..].find('"') else { break };
        let url = html[href_begin..href_begin + href_end].to_string();
        let Some(gt) = html[href_begin + href_end..].find('>') else { break };
        let title_begin = href_begin + href_end + gt + 1;
        let Some(lt) = html[title_begin..].find("</a>") else { break };
        let title = strip_tags(&html[title_begin..title_begin + lt]);
        if url.starts_with("http") && !title.is_empty() {
            results.push(SearchResult { title, url, snippet: String::new() });
        }
        pos = title_begin + lt + 4;
    }
    results
}

/// Strip inline tags (e.g. `<strong>`) from a title snippet.
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-P1-21: the charset declared in the HTTP HEADER used to be ignored, so a
    /// page served as `text/html; charset=gbk` with no <meta> came back as
    /// mojibake and nothing said so.
    #[test]
    fn the_header_charset_is_honoured_and_gb18030_is_known() {
        assert_eq!(charset_from_content_type("text/html; charset=GBK"), Some("gbk".to_string()));
        assert_eq!(
            charset_from_content_type("text/html; charset=\"gb18030\""),
            Some("gb18030".to_string())
        );
        assert_eq!(charset_from_content_type("text/html"), None);
        // The bytes of "中文" in GBK: D6 D0 CE C4.
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        assert_eq!(decode_html(&gbk, Some("gbk")), "中文");
        // gb2312 and gb18030 are the same family; gb18030 must be recognised
        // on its own (it was missing entirely).
        assert_eq!(decode_html(&gbk, Some("gb18030")), "中文");
        // A <meta> declaration still works when no header is available.
        let mut page = b"<meta charset=gbk>".to_vec();
        page.extend_from_slice(&gbk);
        assert!(decode_html(&page, None).contains("中文"));
    }

    /// T-P1-22: a cut body must say it was cut.
    #[test]
    fn a_truncated_page_says_so() {
        let short = "hello";
        assert_eq!(truncate_body_marked(short, 100), "hello");
        let long = "x".repeat(200);
        let out = truncate_body_marked(&long, 50);
        assert!(out.starts_with(&"x".repeat(50)));
        assert!(out.contains("truncated"), "{out}");
        assert!(out.contains("200 characters"), "the real length must be stated: {out}");
    }

    #[test]
    fn engine_urls() {
        assert!(SearchEngine::DuckDuckGo.search_url("rust").contains("duckduckgo.com"));
        assert!(SearchEngine::Google.search_url("rust").contains("google.com"));
        assert!(SearchEngine::Bing.search_url("rust").contains("cn.bing.com"));
    }

    #[test]
    fn engine_from_name() {
        assert_eq!(SearchEngine::from_name("Google"), SearchEngine::Google);
        assert_eq!(SearchEngine::from_name("bing"), SearchEngine::Bing);
        assert_eq!(SearchEngine::from_name("duckduckgo"), SearchEngine::DuckDuckGo);
        assert_eq!(SearchEngine::from_name("unknown"), SearchEngine::Bing);
    }

    #[test]
    fn strip_html_removes_tags() {
        let s = strip_html("<html><body><p>Hello <b>world</b></p></body></html>");
        assert!(s.contains("Hello world"));
    }

    #[test]
    fn strip_html_handles_script_and_multibyte() {
        // Regression: the old byte-cursor double-count could panic on any page
        // containing <script> followed by more tags. CJK + İ (to_lowercase
        // changes byte length) also used to corrupt indices.
        let html = concat!(
            "<html><head><title>t</title></head><body>",
            "<script>var a=1;</script>",
            "<p>İstanbul \u{4f0a}\u{65af}\u{5766}\u{5e03}\u{5c14} \u{6211}\u{6765}\u{5e2e}\u{4f60}</p>",
            "<style>body{color:red}</style>",
            "<footer>done</footer></body></html>"
        );
        let s = strip_html(html);
        assert!(s.contains("İstanbul"));
        assert!(s.contains("\u{4f0a}\u{65af}\u{5766}\u{5e03}\u{5c14}"));
        assert!(s.contains("\u{6211}\u{6765}\u{5e2e}\u{4f60}"));
        assert!(s.contains("done"));
        assert!(!s.contains("script"));
    }

    #[test]
    fn strip_html_body_drops_nav_script_after_multibyte() {
        // Regression for strip_html_body: to_lowercase indices used to be
        // applied to the original string, panicking after length-changing chars.
        let html = "İstanbul <nav>menu</nav> \u{4f0a}\u{65af}\u{5766}\u{5e03}\u{5c14} <script>x()</script> body";
        let s = strip_html_body(html);
        assert!(s.contains("İstanbul"));
        assert!(s.contains("body"));
        assert!(!s.contains("menu"));
        assert!(!s.contains("script"));
    }

    #[test]
    fn extract_title_after_upper_unicode() {
        let html = "ẞBẞ<html><head><title>İlk</title></head></html>";
        assert_eq!(extract_title(html), "İlk");
    }

    #[test]
    fn spec_requires_query() {
        let t = WebSearchTool;
        let spec = t.spec();
        assert!(spec.parameters["required"].as_array().unwrap().contains(&serde_json::json!("query")));
    }

    #[test]
    fn search_candidates_always_have_fallback() {
        let c = search_candidates(&SearchEngine::DuckDuckGo, "rust");
        assert!(c.len() >= 10, "must have >=10 pool candidates, got {}", c.len());
        assert!(c.iter().any(|u| u.contains("duckduckgo")), "engine default present");
        assert!(c.iter().any(|u| u.contains("bing")), "fallback candidate present");
        assert!(c.iter().any(|u| u.contains("baidu")), "baidu present");
        assert!(c.iter().any(|u| u.contains("sogou")), "sogou present");
    }

    #[test]
    fn endpoint_pool_has_ten_plus() {
        assert!(ENDPOINT_POOL.len() >= 10, "pool must be >=10, got {}", ENDPOINT_POOL.len());
    }

    #[test]
    fn order_by_health_puts_fastest_first() {
        reset_breakers();
        {
            let mut l = latencies().lock().unwrap_or_else(|e| e.into_inner());
            l.clear();
            l.insert("slow".into(), Some(std::time::Duration::from_millis(900)));
            l.insert("fast".into(), Some(std::time::Duration::from_millis(10)));
        }
        let ordered = order_by_health(vec![
            "unknown".into(),
            "slow".into(),
            "fast".into(),
        ]);
        assert_eq!(ordered[0], "fast", "fastest must be first: {ordered:?}");
        assert_eq!(ordered[1], "slow", "slow second: {ordered:?}");
        assert_eq!(ordered[2], "unknown", "unknown last: {ordered:?}");
        reset_breakers();
    }

    #[test]
    fn parse_bing_extracts_cn_bing_results() {
        // Real cn.bing.com structure: <h2 class=""><a target="_blank" href="URL">Title</a></h2>.
        let html = r#"<li class="b_algo"><h2 class=""><a target="_blank" href="https://example.com/a">Example <strong>Title</strong></a></h2><div class="b_caption"><p>snippet</p></div></li>"#;
        let r = parse_bing(html, 5);
        assert_eq!(r.len(), 1, "must extract one result: {r:?}");
        assert_eq!(r[0].url, "https://example.com/a");
        assert!(r[0].title.contains("Example Title"), "title should strip tags: {}", r[0].title);
    }

    #[test]
    fn circuit_breaker_opens_after_two_failures() {
        reset_breakers();
        let ep = "http://example.invalid/search";
        assert!(!breaker_is_open(ep));
        breaker_record_failure(ep);
        assert!(!breaker_is_open(ep), "one failure does not open");
        breaker_record_failure(ep);
        assert!(breaker_is_open(ep), "two failures open the circuit");
        breaker_record_success(ep);
        assert!(!breaker_is_open(ep), "success resets the breaker");
        reset_breakers();
    }

    #[test]
    fn fill_endpoint_handles_placeholder() {
        assert_eq!(
            fill_endpoint("https://x.com/search?q={query}", "a b"),
            "https://x.com/search?q=a+b"
        );
        assert!(fill_endpoint("https://x.com", "rust").contains("rust"));
    }

    #[test]
    fn auto_for_picks_by_language() {
        assert_eq!(SearchEngine::auto_for("\u{6781}\u{5149} \u{7279}\u{6548}"), SearchEngine::Baidu);
        assert_eq!(SearchEngine::auto_for("some effect"), SearchEngine::Bing);
    }

    #[test]
    fn decode_html_handles_utf8_and_gbk() {
        let utf8 = decode_html("\u{4e2d}\u{6587}\u{5185}\u{5bb9}".as_bytes(), None);
        assert!(utf8.contains("\u{4e2d}\u{6587}\u{5185}\u{5bb9}"));
        let gbk_html = b"<meta charset=gbk>\xb0\xa2";
        let gbk = decode_html(gbk_html, None);
        assert!(gbk.contains("\u{963f}"), "GBK should decode: {gbk}");
    }

    /// T-P2-56: an UNCLOSED block tag used to delete the rest of the document.
    #[test]
    fn an_unclosed_block_tag_does_not_erase_the_page() {
        let html = "<html><body><nav><p>the article starts here</p><p>and continues</p></body></html>";
        let body = strip_html_body(html);
        assert!(body.contains("the article starts here"), "the text after <nav> must survive: {body}");
        assert!(body.contains("and continues"), "{body}");
    }

    /// T-P2-57: table cells, <pre> line breaks and entities all survived as
    /// word soup or literal entities before.
    #[test]
    fn structure_and_entities_survive_extraction() {
        let html = "<table><tr><th>name</th><th>value</th></tr><tr><td>a</td><td>1 &amp;&amp; 2</td></tr></table>";
        let body = strip_html_body(html);
        assert!(body.contains("name | value"), "cells must stay separated: {body}");
        assert!(body.contains("a | 1 && 2"), "the entity must be decoded: {body}");
        let pre = strip_html_body("<pre>line one\nline two</pre>");
        assert!(pre.contains("line one\nline two"), "a pre block keeps its lines: {pre:?}");
        assert_eq!(decode_basic_entities("&amp;lt;"), "&lt;", "amp is decoded last");
    }

    #[test]
    fn strip_html_body_drops_nav_script() {
        let html = "<html><head><title>T</title><script>var x=1;</script></head><body><nav>menu</nav><p>\u{6b63}\u{6587}</p></body></html>";
        let body = strip_html_body(html);
        assert!(body.contains("\u{6b63}\u{6587}"));
        assert!(!body.contains("var x=1"));
        assert!(!body.contains("menu"));
    }

    #[test]
    fn parse_wikipedia_json_extracts_results() {
        let json = "{\"query\":{\"search\":[{\"title\":\"Aurora\",\"snippet\":\"An aurora is a natural light display\"}]}}";
        let r = parse_wikipedia_json(json, 5);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].title, "Aurora");
        assert!(r[0].url.contains("wikipedia.org"));
        assert!(r[0].snippet.contains("natural light"));
    }
}

#[cfg(test)]
mod v311_p1_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn p1_23_parser_is_chosen_by_host_not_by_the_query_string() {
        let html = r#"<li class="b_algo"><h2 class=""><a target="_blank" href="https://example.com/g">Google</a></h2></li>"#;
        // A Bing URL whose QUERY contains "google." must still use the Bing parser.
        let url = "https://cn.bing.com/search?q=google.com";
        let r = parse_for_url(url, &SearchEngine::Bing, html, 5);
        assert_eq!(r.len(), 1, "Bing result must be parsed by the Bing parser: {r:?}");
        assert_eq!(r[0].url, "https://example.com/g");
        // Likewise a Google URL whose query mentions bing/duckduckgo.
        let ghtml = r#"<a href="/url?q=https://example.com/x&amp;sa=U">X</a>"#;
        let gr = parse_for_url(
            "https://www.google.com/search?q=bing.com+duckduckgo",
            &SearchEngine::Bing,
            ghtml,
            5,
        );
        assert_eq!(gr.len(), 1, "Google result must use the Google parser: {gr:?}");
        assert_eq!(gr[0].url, "https://example.com/x");
    }

    #[test]
    fn p1_24_valid_json_with_zero_results_is_an_empty_answer_not_a_failure() {
        let v = json!({"results": []});
        let parsed = parse_json_results(&v, 5);
        assert!(
            matches!(parsed, Some(ref r) if r.is_empty()),
            "a well-formed empty answer must be Some(empty), got {parsed:?}"
        );
        // A malformed answer (no results array) is still None.
        let bad = parse_json_results(&json!({"error": "oops"}), 5);
        assert!(bad.is_none(), "unusable provider JSON must still be None");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;
    use std::time::Duration;

    /// Serve one canned HTTP response on loopback, then close the connection.
    fn serve_once(bytes: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(&bytes);
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), handle)
    }

    /// P2-35: a failed download write was swallowed with .ok() while the reply
    /// still said [downloaded] <path>.
    #[test]
    fn p2_35_failed_download_write_is_reported_not_claimed() {
        let (base, handle) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec(),
        );
        let url = format!("{base}/page");
        let tmp = tempfile::tempdir().expect("tmpdir");
        // A FILE where the download directory should be makes create_dir_all
        // and the file write fail on every platform (no chmod needed).
        std::fs::write(tmp.path().join("close_downloads"), b"blocker").expect("blocker");
        let prev = std::env::var_os("TMPDIR");
        // std::env::temp_dir() reads TMP, then TEMP, on Windows.
        let prev_tmp = std::env::var_os("TMP");
        std::env::set_var("TMPDIR", tmp.path());
        std::env::set_var("TMP", tmp.path());
        let client = crate::net::blocking_builder_for("tool:web_search.download", &url)
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client");
        let outcome = render_results(
            &client,
            vec![SearchResult { title: "t".into(), url: url.clone(), snippet: "s".into() }],
            true,
        );
        match prev {
            Some(v) => std::env::set_var("TMPDIR", v),
            None => std::env::remove_var("TMPDIR"),
        }
        match prev_tmp {
            Some(v) => std::env::set_var("TMP", v),
            None => std::env::remove_var("TMP"),
        }
        let _ = handle.join();
        let out = outcome.expect("render_results returns Ok with a failure line");
        assert!(
            out.contains("[download failed]"),
            "a failed save must be reported as a failed download: {out}"
        );
        assert!(!out.contains("[downloaded]"), "nothing was downloaded: {out}");
    }

    /// P2-36: resp.bytes() failure was replaced by an empty Vec, turning a body
    /// cut off mid-transfer into Ok with an empty page.
    #[test]
    fn p2_36_body_read_error_is_not_an_empty_page() {
        let (base, handle) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 500\r\nConnection: close\r\n\r\n<html><body>partial".to_vec(),
        );
        let url = format!("{base}/page");
        let client = crate::net::blocking_builder_for("tool:fetch_page", &url)
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client");
        let res = fetch_page(&client, &url);
        let _ = handle.join();
        assert!(
            res.is_err(),
            "a response body cut off before Content-Length must be an error, got: {res:?}"
        );
    }
}
