//! Outbound network policy and client construction (v3.0 R13-A).
//!
//! Two jobs, in one place.
//!
//! **1. Loopback-aware clients (v1.4.0).** reqwest reads the OPERATING SYSTEM
//! proxy settings (macOS system-configuration, Windows WinINET). A proxy
//! installed for the public internet — the common case on a development machine
//! in CN — then also receives requests addressed to 127.0.0.1:<port> and
//! answers 502 Bad Gateway. Every local model server (Ollama, LM Studio,
//! llama.cpp) and every local MCP server lives on loopback, so the whole product
//! fails while the proxy control panel says "the rules are correct". Loopback is
//! not routable: bypassing the proxy for it is always correct.
//!
//! **2. The egress policy (v3.0 R13-A).** Before this file grew a policy, any
//! tool could reach any address: fetch_page screened the URL, and the other six
//! callers screened nothing. Three modes now, under [net] mode:
//!
//! | mode | what it does |
//! |---|---|
//! | off | records nothing, blocks only the cloud metadata address |
//! | log (default) | blocks private ranges + metadata for TOOL egress, allows the rest, writes one line per request |
//! | strict | only the allow list: provider base_url hosts (automatic) + [net] allow |
//!
//! **Where the decision happens.** One function, decide. Every client is built
//! here, and every redirect hop goes back through the same function — a 302 to a
//! host that was never allowed is refused before the second connection, so
//! "allow it, then hop somewhere else" is not a bypass.
//!
//! **What this cannot do.** It governs requests made *in this process*. A
//! run_shell child, a hook script, an MCP server's own HTTP client and a
//! plugin's sockets do not pass through here. That boundary is stated in
//! docs/v3/HARDENING.md and in Settings -> Safety; see EGRESS_LIMITS below,
//! which the settings page renders verbatim so the two can never drift.

use std::collections::VecDeque;
use std::sync::RwLock;

/// Rendered by Settings -> Safety under the mode selector. Worded as the limit,
/// not as a promise: a user who reads only this line must not conclude that the
/// whole process tree is contained.
pub const EGRESS_LIMITS: &str = "This policy only governs requests sent from this process (model calls, \
fetch_page, web_search, the browser, image generation, auto-update, and MCP's HTTP/SSE transport). \
Child processes started by run_shell, hook scripts, an MCP subprocess's own network traffic, and \
plugin sockets do not go through here - they are not subject to these three tiers.";

/// The host part of an absolute URL, normalized the SAME way the HTTP client
/// (reqwest via the WHATWG `url` crate) parses it.
///
/// v3.1.1 (P0-5): the old hand-rolled parser disagreed with WHATWG/reqwest on
/// backslashes, scheme-without-`//`, integer/hex IPv4 and IPv4-mapped IPv6, so
/// a URL reqwest resolved to 169.254.169.254 could pass the metadata/private
/// checks as `example.com`. Parsing with the same URL implementation removes
/// that mismatch. IPv6 brackets are stripped (callers expect `::1`, not `[::1]`).
pub fn host_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let host = parsed.host_str()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_string(),
    )
}

/// The IPv4 address behind an IPv4-mapped IPv6 literal (`::ffff:a.b.c.d`).
fn mapped_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::Ipv6Addr>()
        .ok()
        .and_then(|v6| v6.to_ipv4())
}

/// The path of an absolute URL without the query string.
///
/// The query is what carries a key on a relay (?key=...), and a log line is not
/// the place for it. Truncated because a data-URL-ish path can be enormous.
fn path_of(url: &str) -> String {
    // Same parser as host_of/reqwest, and query/fragment are dropped by the URL
    // API itself.
    let path = reqwest::Url::parse(url.trim())
        .map(|u| {
            let p = u.path().to_string();
            if p.is_empty() { "/".to_string() } else { p }
        })
        .unwrap_or_else(|_| "/".to_string());
    if path.chars().count() > 160 {
        path.chars().take(160).collect::<String>() + "..."
    } else {
        path
    }
}

/// True for localhost, the whole 127.0.0.0/8 block, ::1 and the wildcard bind
/// address. Hostnames are compared case-insensitively.
pub fn is_loopback(url: &str) -> bool {
    let Some(host) = host_of(url) else { return false };
    let host = host.trim().to_ascii_lowercase();
    if host == "localhost" || host == "::1" || host == "0.0.0.0" || host == "[::1]" {
        return true;
    }
    // 127.0.0.0/8 — accept any dotted quad that starts with 127.
    if host
        .strip_prefix("127.")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
    {
        return true;
    }
    if let Some(v4) = mapped_ipv4(&host) {
        return v4.is_loopback() || v4.is_unspecified();
    }
    false
}

/// The instance-identity services. Reaching one turns "fetch this page" into
/// "hand over the machine's cloud credentials", so it is refused in every mode.
pub fn is_cloud_metadata(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h == "169.254.169.254"
        || h == "metadata.google.internal"
        || h == "metadata"
        || h.starts_with("169.254.")
        || h == "fd00:ec2::254"
        || h == "100.100.100.200"
    {
        return true;
    }
    // v3.1.1 (P0-5): `::ffff:169.254.169.254` (serialized by url as
    // `::ffff:a9fe:a9fe`) reaches the same metadata endpoint.
    if let Some(v4) = mapped_ipv4(&h) {
        let o = v4.octets();
        return (o[0] == 169 && o[1] == 254) || v4 == std::net::Ipv4Addr::new(100, 100, 100, 200);
    }
    false
}

fn v4_private(octets: [u8; 4]) -> bool {
    let [a, b, ..] = octets;
    // 10/8, 172.16/12, 192.168/16, 100.64/10 (carrier NAT), link-local.
    a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
}

/// RFC1918 / CGNAT / link-local / unique-local literal addresses.
///
/// Literal only: a hostname that RESOLVES to a private address is not caught
/// here (that needs a resolver in the path, which is what the embedded browser
/// does for its own navigation). Tool egress to a literal private address is
/// refused because "summarise this internal wiki page" is a plausible prompt
/// injection with nothing to click.
pub fn is_private_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        return v4_private(v4.octets());
    }
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        // v3.1.1 (P0-5): an IPv4-mapped address reaches the IPv4 host it names.
        if let Some(v4) = v6.to_ipv4() {
            return v4_private(v4.octets());
        }
        // fc00::/7 unique-local, fe80::/10 link-local.
        let head = v6.segments()[0];
        return (head & 0xfe00) == 0xfc00 || (head & 0xffc0) == 0xfe80;
    }
    false
}

/// v3.0 R8-H4: which URLs a page fetch may touch.
///
/// Localhost is deliberately ALLOWED — verifying a locally served page is a
/// product feature (the CRAFT loop fetches http://127.0.0.1:PORT). What is not
/// allowed is every scheme that is not HTTP, and the cloud metadata endpoint
/// that turns "fetch this URL" into "hand over the instance credentials".
pub fn check_fetch_url(url: &str) -> anyhow::Result<()> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let scheme = lower.split(':').next().unwrap_or("");
    if scheme != "http" && scheme != "https" {
        return Err(anyhow::anyhow!(
            "fetch_page only fetches http/https URLs; refused '{}'",
            if scheme.is_empty() { trimmed } else { scheme }
        ));
    }
    // v3.1.1 (regression from 036d3ba): host_of now parses with the same URL
    // implementation reqwest uses, so a malformed authority (e.g. the bracketed
    // IPv4 literal "http://[169.254.169.254]/") has NO host. Treating that as
    // the empty string let check_fetch_url accept it instead of refusing it —
    // NetPolicy::decide already denies an unparseable URL, and the direct
    // check must agree.
    let Some(host) = host_of(trimmed) else {
        return Err(anyhow::anyhow!(
            "fetch_page refuses an unparseable URL '{trimmed}'"
        ));
    };
    let host = host.trim().to_ascii_lowercase();
    let host_no_port = host.trim_start_matches('[').trim_end_matches(']');
    if is_cloud_metadata(host_no_port) {
        return Err(anyhow::anyhow!(
            "fetch_page refuses the cloud metadata address '{host_no_port}'"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// the policy
// ---------------------------------------------------------------------------

/// The three tiers. Log is the default and the safe middle: a new install is
/// usable, every request is on the record, and a private address is still out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetMode {
    Off,
    Log,
    Strict,
}

impl Default for NetMode {
    fn default() -> Self {
        NetMode::Log
    }
}

impl NetMode {
    /// An unknown string resolves to Log, never to Off: a typo must not
    /// silently disable the record.
    pub fn parse(s: &str) -> NetMode {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => NetMode::Off,
            "strict" => NetMode::Strict,
            _ => NetMode::Log,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            NetMode::Off => "off",
            NetMode::Log => "log",
            NetMode::Strict => "strict",
        }
    }
}

/// One installed policy. providers is filled from the config (every base_url the
/// app will actually dial) so the user never has to copy their own endpoints
/// into [net] allow; see Config::observe_net_policy.
#[derive(Debug, Clone)]
pub struct NetPolicy {
    pub mode: NetMode,
    /// [net] allow — host suffixes, case-insensitive.
    pub allow: Vec<String>,
    /// Provider base_url hosts, automatic. Same matching rules.
    pub providers: Vec<String>,
    /// Loopback stays reachable in every mode, including strict: it is not
    /// egress (nothing leaves the machine) and local page verification plus a
    /// local model server both depend on it.
    pub allow_local: bool,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            mode: NetMode::Log,
            allow: Vec::new(),
            providers: Vec::new(),
            allow_local: true,
        }
    }
}

/// allow entries are host suffixes: example.com covers example.com and
/// api.example.com, and *.example.com means subdomains only.
fn host_matches(entry: &str, host: &str) -> bool {
    let a = entry.trim().trim_end_matches('.').to_ascii_lowercase();
    if a.is_empty() {
        return false;
    }
    if let Some(suffix) = a.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        // v3.0.6 (P2): the doc says "*.example.com means subdomains only", and
        // the code accepted the apex as well -- so an allow entry written to
        // cover `api.example.com` also allowed `example.com` itself.
        return host.ends_with(&format!(".{suffix}"));
    }
    host == a || host.ends_with(&format!(".{a}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow { reason: String },
    Deny { reason: String },
}

impl Verdict {
    pub fn is_allow(&self) -> bool {
        matches!(self, Verdict::Allow { .. })
    }
    pub fn reason(&self) -> &str {
        match self {
            Verdict::Allow { reason } | Verdict::Deny { reason } => reason,
        }
    }
}

/// The readable refusal: which host, why, and the exact line that would allow it.
fn denied(host: &str, why: &str) -> Verdict {
    // The fix is on the FIRST line on purpose: the egress record keeps one line
    // per request, and that line must already say how to allow the host. The
    // expanded block below it is for the tool result, where there is room.
    Verdict::Deny {
        reason: format!(
            "[net] strict refused '{host}': {why}. Add it with [net] allow = [\"{host}\"] in config.toml\n(hosts of your model base_url are already allowed automatically, and loopback stays reachable)"
        ),
    }
}

impl NetPolicy {
    /// Pure decision — no I/O, no globals. Every caller and every redirect hop
    /// ends here, which is what makes "one place" true.
    pub fn decide(&self, origin: &str, url: &str) -> Verdict {
        let host = host_of(url).unwrap_or_default().trim().to_ascii_lowercase();
        if host.is_empty() {
            return Verdict::Deny {
                reason: format!("[net] refused an unparseable URL from {origin}"),
            };
        }
        let bare = host.trim_start_matches('[').trim_end_matches(']').to_string();
        if is_cloud_metadata(&bare) {
            return Verdict::Deny {
                reason: format!(
                    "[net] refused the cloud metadata address '{bare}' ({origin}): it hands out the machine's cloud credentials"
                ),
            };
        }
        // Tool egress: http(s) only, no literal private ranges. Provider and
        // update egress is exempt — a local model server on 10.x is the normal
        // case, and refusing it would break the product to protect nothing.
        let is_tool = origin.starts_with("tool:");
        if is_tool {
            if let Err(e) = check_fetch_url(url) {
                return Verdict::Deny { reason: format!("[net] {e}") };
            }
            if !is_loopback(url) && is_private_host(&bare) {
                return Verdict::Deny {
                    reason: format!(
                        "[net] refused the private address '{bare}' ({origin}): tool egress may not reach a private network in [net] mode = {}",
                        self.mode.as_str()
                    ),
                };
            }
        }
        if self.mode != NetMode::Strict {
            return Verdict::Allow { reason: "mode-allows".into() };
        }
        if is_loopback(url) {
            if self.allow_local {
                return Verdict::Allow { reason: "loopback".into() };
            }
            // v3.0 R14-F (D-04): with [net] allow_local = false the refusal
            // told the user to "add 127.0.0.1 to [net] allow" - and doing that
            // changed nothing, because this branch returned before the allow
            // list was ever consulted. An explicit entry is the documented way
            // out, so it is honoured HERE, on the path that refuses.
            if self.allow.iter().any(|e| host_matches(e, &bare))
                || self.providers.iter().any(|e| host_matches(e, &bare))
            {
                return Verdict::Allow { reason: "allow-list".into() };
            }
            return denied(
                &bare,
                "loopback is not on the allow list ([net] allow_local = false); add 127.0.0.1 to [net] allow",
            );
        }
        if self.allow.iter().any(|e| host_matches(e, &bare)) {
            return Verdict::Allow { reason: "allow-list".into() };
        }
        if self.providers.iter().any(|e| host_matches(e, &bare)) {
            return Verdict::Allow { reason: "provider".into() };
        }
        denied(&bare, "it is not on the allow list")
    }
}

static POLICY: RwLock<Option<NetPolicy>> = RwLock::new(None);
static RECENT: RwLock<VecDeque<String>> = RwLock::new(VecDeque::new());
const RECENT_CAP: usize = 400;

fn read_policy() -> NetPolicy {
    match POLICY.read() {
        Ok(g) => g.clone().unwrap_or_default(),
        Err(p) => p.into_inner().clone().unwrap_or_default(),
    }
}

/// Install the policy for this process. Startup calls it once (from the config
/// boot already read); tests call it to pin a tier.
pub fn install(policy: NetPolicy) {
    match POLICY.write() {
        Ok(mut g) => *g = Some(policy),
        Err(p) => *p.into_inner() = Some(policy),
    }
}

/// Keep the automatic provider-host half of the policy in step with the config.
///
/// Called from Config::load, i.e. from the ONE place every profile switch,
/// settings save and CLI start already passes through — so a newly added profile
/// is allow-listed before its first request instead of demanding a second
/// [net] allow edit.
pub fn observe_provider_hosts(hosts: Vec<String>) {
    let mut guard = match POLICY.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match guard.as_mut() {
        Some(p) => p.providers = hosts,
        None => {
            *guard = Some(NetPolicy { providers: hosts, ..NetPolicy::default() });
        }
    }
}

/// The policy in force (a copy — the caller cannot mutate it).
pub fn policy() -> NetPolicy {
    read_policy()
}

fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn record(origin: &str, url: &str, verdict: &Verdict, hop: bool) -> Verdict {
    let p = read_policy();
    if p.mode == NetMode::Off {
        return verdict.clone();
    }
    let host = host_of(url).unwrap_or_default();
    let decision = if verdict.is_allow() { "allow" } else { "deny" };
    let line = format!(
        "{} mode={} origin={} host={} path={} decision={} reason={}{}",
        now_stamp(),
        p.mode.as_str(),
        origin,
        if host.is_empty() { "-" } else { &host },
        path_of(url),
        decision,
        verdict.reason().lines().next().unwrap_or(""),
        if hop { " hop=redirect" } else { "" }
    );
    tracing::info!(
        target: "net_egress",
        mode = p.mode.as_str(),
        origin = origin,
        host = %host,
        path = %path_of(url),
        decision = decision,
        reason = verdict.reason(),
        hop = hop,
        "net egress"
    );
    match RECENT.write() {
        Ok(mut g) => {
            if g.len() >= RECENT_CAP {
                g.pop_front();
            }
            g.push_back(line);
        }
        Err(p) => {
            let mut g = p.into_inner();
            g.push_back(line);
        }
    }
    verdict.clone()
}

/// Decide for one request and record it. Callers that must not send use check.
pub fn decide_for(origin: &str, url: &str, hop: bool) -> Verdict {
    let verdict = read_policy().decide(origin, url);
    record(origin, url, &verdict, hop)
}

/// The gate every send site calls before building a request.
///
/// Returns the readable refusal as an error, so a ? in a tool turns into the
/// tool's own result string — the model sees why, and so does the user.
pub fn check(origin: &str, url: &str) -> anyhow::Result<()> {
    match decide_for(origin, url, false) {
        Verdict::Allow { .. } => Ok(()),
        Verdict::Deny { reason } => Err(anyhow::anyhow!(reason)),
    }
}

/// reqwest's own Display stops at "error following redirect for url (...)",
/// which is exactly where a refused hop puts the host and the fix. The reason
/// lives one level down in the source chain, so flatten it here rather than
/// letting every tool print a message that names no host.
pub fn explain(e: &reqwest::Error) -> String {
    let mut out = e.to_string();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(e);
    while let Some(source) = cur {
        let msg = source.to_string();
        if !msg.is_empty() && !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        cur = source.source();
    }
    out
}

/// The recorded egress lines, oldest first. Settings and tests read this; the
/// same lines are in the log file via tracing.
pub fn egress_log() -> Vec<String> {
    match RECENT.read() {
        Ok(g) => g.iter().cloned().collect(),
        Err(p) => p.into_inner().iter().cloned().collect(),
    }
}

/// Drop the ring (tests).
pub fn clear_egress_log() {
    match RECENT.write() {
        Ok(mut g) => g.clear(),
        Err(p) => p.into_inner().clear(),
    }
}

/// The error a refused redirect becomes. Its Display carries the host and the
/// fix, because reqwest wraps it and only the innermost message survives.
#[derive(Debug)]
struct EgressDenied(String);

impl std::fmt::Display for EgressDenied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for EgressDenied {}

/// Every hop re-decides. A 302 to a host that was never allowed is refused
/// before the second connection: "allow the first URL" is not a licence to hop.
fn redirect_policy(origin: &str) -> reqwest::redirect::Policy {
    let origin = origin.to_string();
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.stop();
        }
        match decide_for(&origin, attempt.url().as_str(), true) {
            Verdict::Allow { .. } => attempt.follow(),
            Verdict::Deny { reason } => attempt.error(EgressDenied(reason)),
        }
    })
}

/// Blocking client builder for a specific endpoint.
pub fn blocking_builder_for(origin: &str, url: &str) -> reqwest::blocking::ClientBuilder {
    let builder = reqwest::blocking::Client::builder().redirect(redirect_policy(origin));
    if is_loopback(url) {
        builder.no_proxy()
    } else {
        builder
    }
}

/// Builder for a client whose request URLs are decided later.
///
/// `web_search` rotates a pool of endpoints through ONE client, so the
/// loopback/no-proxy decision cannot be made here; the proxy behaviour stays
/// exactly what it was (system proxy) and the policy is enforced per request via
/// `check`. Redirects still come back through the policy.
pub fn blocking_builder_rotating(origin: &str) -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder().redirect(redirect_policy(origin))
}

/// Async client builder for a specific endpoint.
pub fn async_builder_for(origin: &str, url: &str) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder().redirect(redirect_policy(origin));
    if is_loopback(url) {
        builder.no_proxy()
    } else {
        builder
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v3.0.6 (P2): the doc says "*.example.com means subdomains only"; the code
    /// accepted the apex too, so an allow entry written for `api.example.com`
    /// also allowed `example.com` itself.
    #[test]
    fn a_wildcard_entry_does_not_cover_the_apex() {
        assert!(host_matches("*.example.com", "api.example.com"));
        assert!(host_matches("*.example.com", "a.b.example.com"));
        assert!(
            !host_matches("*.example.com", "example.com"),
            "*.example.com is subdomains only"
        );
        // A bare entry still covers itself and its subdomains.
        assert!(host_matches("example.com", "example.com"));
        assert!(host_matches("example.com", "api.example.com"));
    }

    #[test]
    fn loopback_shapes_are_recognised() {
        for url in [
            "http://127.0.0.1:11434/v1",
            "http://127.0.0.1",
            "http://127.12.34.56:8080/chat/completions",
            "https://localhost:1234/v1",
            "http://LOCALHOST/v1",
            "http://[::1]:8080/sse",
            "http://0.0.0.0:3000",
            "http://user:pass@127.0.0.1:9000/v1",
        ] {
            assert!(is_loopback(url), "{url} must be treated as loopback");
        }
    }

    #[test]
    fn public_and_lookalike_hosts_are_not_loopback() {
        for url in [
            "https://api.deepseek.com/v1",
            "http://127.0.0.1.example.com/v1",
            "http://localhost.example.com/v1",
            "http://10.0.0.5:8080/v1",
            "http://192.168.1.10:8080",
            "not a url",
        ] {
            assert!(!is_loopback(url), "{url} must NOT be treated as loopback");
        }
    }

    #[test]
    fn host_parsing_is_total() {
        assert_eq!(host_of("http://127.0.0.1:11434/v1").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_of("https://host/v1?x=1").as_deref(), Some("host"));
        assert_eq!(host_of("http://[::1]:80").as_deref(), Some("::1"));
        assert_eq!(host_of("http://u:p@host:1/x").as_deref(), Some("host"));
    }

    #[test]
    fn a_query_string_never_reaches_the_log_line() {
        assert_eq!(path_of("https://relay.example/v1/chat?key=sk-secret"), "/v1/chat");
        assert_eq!(path_of("https://relay.example"), "/");
        assert!(!path_of("https://relay.example/x?api_key=sk-live").contains("sk-live"));
    }

    fn strict(allow: &[&str], providers: &[&str]) -> NetPolicy {
        NetPolicy {
            mode: NetMode::Strict,
            allow: allow.iter().map(|s| s.to_string()).collect(),
            providers: providers.iter().map(|s| s.to_string()).collect(),
            allow_local: true,
        }
    }

    #[test]
    fn strict_refuses_an_unlisted_host_and_names_the_line_that_would_allow_it() {
        let p = strict(&[], &["api.deepseek.com"]);
        let v = p.decide("tool:fetch_page", "https://example.com/page");
        let reason = v.reason();
        assert!(!v.is_allow(), "example.com must be refused in strict mode");
        assert!(reason.contains("example.com"), "the host must be named: {reason}");
        assert!(
            reason.contains("allow = [\"example.com\"]"),
            "the refusal must carry the exact config line: {reason}"
        );
        assert!(reason.contains("[net]"), "and the section it lives in: {reason}");
    }

    #[test]
    fn a_provider_host_and_an_allow_entry_both_pass_strict() {
        let p = strict(&["docs.example.org"], &["api.deepseek.com"]);
        assert!(p.decide("provider:chat", "https://api.deepseek.com/v1/chat").is_allow());
        assert!(p.decide("tool:web_search", "https://docs.example.org/x").is_allow());
        // A suffix entry covers its subdomains, and only as a real suffix.
        assert!(p.decide("tool:fetch_page", "https://a.docs.example.org/x").is_allow());
        assert!(!p.decide("tool:fetch_page", "https://docs.example.org.evil.test/x").is_allow());
    }

    #[test]
    fn loopback_is_reachable_in_strict_unless_local_access_is_switched_off() {
        let mut p = strict(&[], &[]);
        assert!(p.decide("tool:fetch_page", "http://127.0.0.1:8000/index.html").is_allow());
        p.allow_local = false;
        assert!(!p.decide("tool:fetch_page", "http://127.0.0.1:8000/index.html").is_allow());
    }

    /// v3.0 R14-F (D-04): the refusal above tells the user to add 127.0.0.1 to
    /// [net] allow. Doing exactly that has to work - before this, the loopback
    /// branch returned before the allow list was consulted, so the promise in
    /// the message (and in config.example.toml) was false.
    #[test]
    fn an_allowed_loopback_host_works_even_with_local_access_off() {
        let mut p = strict(&["127.0.0.1"], &[]);
        p.allow_local = false;
        let v = p.decide("tool:fetch_page", "http://127.0.0.1:8000/index.html");
        assert!(
            v.is_allow(),
            "an explicitly allowed loopback host must pass: {}",
            v.reason()
        );
        // ...and the entry is a host match, not a blanket unlock.
        assert!(!p.decide("tool:fetch_page", "http://127.0.0.2:8000/").is_allow());
        assert!(!p.decide("tool:fetch_page", "https://example.com/").is_allow());
    }

    /// The refusal still names the way out.
    #[test]
    fn a_refused_loopback_still_says_how_to_allow_it() {
        let mut p = strict(&[], &[]);
        p.allow_local = false;
        let v = p.decide("tool:fetch_page", "http://127.0.0.1:8000/index.html");
        assert!(!v.is_allow());
        assert!(
            v.reason().contains("allow = [\"127.0.0.1\"]"),
            "the refusal must carry the exact line: {}",
            v.reason()
        );
    }

    #[test]
    fn tool_egress_may_not_reach_a_private_network_in_any_mode() {
        for mode in [NetMode::Off, NetMode::Log, NetMode::Strict] {
            // In strict mode a provider host has to be on the list — that is the
            // tier's whole meaning — so the local-runtime case is expressed as
            // "listed", which is also what Config::provider_hosts produces.
            let providers = if mode == NetMode::Strict {
                vec!["10.1.2.3".to_string()]
            } else {
                Vec::new()
            };
            let p = NetPolicy { mode, allow_local: true, providers, ..NetPolicy::default() };
            for url in ["http://10.1.2.3/wiki", "http://192.168.1.9:8080/", "http://100.64.0.9/"] {
                let v = p.decide("tool:fetch_page", url);
                assert!(!v.is_allow(), "{mode:?} must refuse {url}");
                assert!(v.reason().contains("private"), "reason names the class: {}", v.reason());
            }
            // …but a provider on 10.x is the normal local-runtime case.
            assert!(p.decide("provider:chat", "http://10.1.2.3:8080/v1").is_allow());
        }
    }

    #[test]
    fn the_metadata_address_is_refused_even_in_off_mode() {
        let p = NetPolicy { mode: NetMode::Off, ..NetPolicy::default() };
        let v = p.decide("tool:fetch_page", "http://169.254.169.254/latest/meta-data/");
        assert!(!v.is_allow());
        assert!(v.reason().contains("credentials"));
    }

    #[test]
    fn an_unknown_mode_string_is_log_not_off() {
        assert_eq!(NetMode::parse("STRICT"), NetMode::Strict);
        assert_eq!(NetMode::parse("off"), NetMode::Off);
        assert_eq!(NetMode::parse("stric"), NetMode::Log);
        assert_eq!(NetMode::parse(""), NetMode::Log);
    }
}

#[cfg(test)]
mod p0_v311_tests {
    use super::*;

    #[test]
    fn metadata_and_private_hosts_cannot_be_smuggled_past_url_normalization() {
        let p = NetPolicy::default();
        for url in [
            "http://169.254.169.254\\@example.com/latest/meta-data/",
            "http:169.254.169.254/latest/meta-data/",
            "http://2852039166/latest/meta-data/",
            "http://0xA9FEA9FE/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
        ] {
            let v = p.decide("tool:fetch_page", url);
            assert!(!v.is_allow(), "{url} must be refused: {}", v.reason());
        }
        for url in [
            "http://[::ffff:10.0.0.1]/",
            "http://167772161/",
            "http://192.168.1.1\\@example.com/",
        ] {
            let v = p.decide("tool:fetch_page", url);
            assert!(!v.is_allow(), "{url} must be refused: {}", v.reason());
        }
        // Plain public and loopback URLs keep their existing behavior.
        assert!(p.decide("tool:fetch_page", "https://example.com/").is_allow());
        assert!(p.decide("tool:fetch_page", "http://[::ffff:127.0.0.1]:8080/").is_allow());
        assert!(p.decide("tool:fetch_page", "http://127.0.0.1:8080/").is_allow());
    }
}