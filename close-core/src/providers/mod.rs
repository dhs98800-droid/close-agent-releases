//! v1.0.113 — native API-wire providers.
//!
//! Before this release every request was serialized as OpenAI
//! `/chat/completions`, even when the profile pointed at `api.anthropic.com`
//! or `generativelanguage.googleapis.com`. Those endpoints do not implement
//! the OpenAI wire, so "supporting" Anthropic/Gemini meant asking the user to
//! find a compatibility proxy. This module speaks the two native protocols
//! directly, with the same event contract the agent loop already consumes:
//! text deltas, reasoning deltas, tool calls, usage and finish reasons.
//!
//! Key rule: a provider is pure translation. It never changes the conversation
//! model, tool registry or termination grammar — that stays in `agent.rs`.

pub mod anthropic;
pub mod discovery;
pub mod gemini;

use crate::config::ModelProfile;
use crate::provider::ModelProvider;
use serde_json::Value;

/// Which HTTP API shape a profile speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiWire {
    /// `POST {base}/chat/completions` (OpenAI, DeepSeek, Ollama, every relay).
    OpenAi,
    /// `POST {root}/v1/messages` (Anthropic native).
    Anthropic,
    /// `POST {root}/v1beta/models/{model}:streamGenerateContent` (Gemini native).
    Gemini,
    /// v3.2: hand-declared OpenAI-compatible gateway (path/headers/auth env).
    Gateway,
}

impl ApiWire {
    /// Resolve the wire for a profile. An explicit `wire_api` always wins; an
    /// empty value auto-detects only for first-party hosts, so a relay named
    /// "anthropic" is never silently switched to a protocol it does not speak.
    pub fn from_profile(profile: &ModelProfile) -> Self {
        Self::from_parts(&profile.wire_api, &profile.base_url)
    }

    /// v1.3.0: like `from_parts`, but an explicit value this build does not
    /// recognise is an ERROR instead of a silent fall-through to OpenAI.
    pub fn from_parts_checked(explicit: &str, base_url: &str) -> Result<Self, String> {
        let e = explicit.trim();
        if !e.is_empty() {
            return Self::parse_strict(e).ok_or_else(|| {
                format!(
                    "unknown wire_api {e:?}; expected one of openai / anthropic / gemini \
                     (an unknown wire used to fall back to openai, which fails later as \
                     'the model cannot call tools')"
                )
            });
        }
        Ok(Self::from_parts("", base_url))
    }

    pub fn from_parts(explicit: &str, base_url: &str) -> Self {
        match explicit.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" | "messages" => return Self::Anthropic,
            "gemini" | "google" | "google-gemini" | "generatecontent" => return Self::Gemini,
            "openai" | "openai-compatible" | "compatible" => return Self::OpenAi,
            "gateway" | "custom-gateway" | "openai-gateway" => return Self::Gateway,
            _ => {}
        }
        let base = base_url.trim().to_ascii_lowercase();
        if base.contains("api.anthropic.com") || base.contains("anthropic.com/v1") {
            Self::Anthropic
        } else if base.contains("generativelanguage.googleapis.com") {
            Self::Gemini
        } else {
            Self::OpenAi
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ApiWire::OpenAi => "openai",
            ApiWire::Anthropic => "anthropic",
            ApiWire::Gemini => "gemini",
            ApiWire::Gateway => "gateway",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ApiWire::OpenAi => "OpenAI compatible",
            ApiWire::Anthropic => "Anthropic Messages",
            ApiWire::Gemini => "Google Gemini",
            ApiWire::Gateway => "Custom gateway",
        }
    }

    /// Normalise a user-supplied value for storage. Unknown values become
    /// "openai" (the historical default).
    /// The canonical spelling for a stored value. An UNKNOWN value is
    /// returned unchanged (trimmed, lowercased) instead of becoming "openai":
    /// v1.3.0 — the old fallback turned a typo like `wire_api = "anthorpic"`
    /// into a real OpenAI-wire request, which fails later as "the model cannot
    /// call tools" instead of at the setting. Callers that must not persist an
    /// unknown value use `parse_strict` and reject.
    pub fn normalize(value: &str) -> String {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "anthropic" | "claude" | "messages" => "anthropic".into(),
            "gemini" | "google" | "google-gemini" | "generatecontent" => "gemini".into(),
            "openai" | "openai-compatible" | "compatible" | "" => "openai".into(),
            "gateway" | "custom-gateway" | "openai-gateway" => "gateway".into(),
            other => other.to_string(),
        }
    }

    /// Strict parse: `None` for anything this build does not speak. Used by the
    /// settings/profile write paths so an unknown wire is a 400, not a silent
    /// protocol switch.
    pub fn parse_strict(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "anthropic" | "claude" | "messages" => Some(Self::Anthropic),
            "gemini" | "google" | "google-gemini" | "generatecontent" => Some(Self::Gemini),
            "openai" | "openai-compatible" | "compatible" | "" => Some(Self::OpenAi),
            "gateway" | "custom-gateway" | "openai-gateway" => Some(Self::Gateway),
            _ => None,
        }
    }

    pub fn all() -> [ApiWire; 4] {
        [
            ApiWire::OpenAi,
            ApiWire::Anthropic,
            ApiWire::Gemini,
            ApiWire::Gateway,
        ]
    }
}

/// Build the provider that matches the profile's API wire.
///
/// `timeout_secs` is a socket/connect budget, not a generation cap: a long
/// thinking turn on a local model must not be killed halfway.
/// Resolve an API key for a profile through the unified credential seams.
///
/// Priority: an explicit literal `api_key`; then `api_key_ref` (env: /
/// keyring: / file: through `CredentialResolver`); then `api_key_env` (a POSIX
/// name resolved through the durable `CredentialStore`, where a stored value
/// outranks the launching environment); then any caller-supplied fallback env
/// names (gateway routes).
fn resolve_profile_key(
    resolver: &crate::credentials::CredentialResolver,
    literal: Option<&str>,
    reference: Option<&str>,
    api_key_env: Option<&str>,
    fallbacks: &[&str],
) -> anyhow::Result<Option<crate::credentials::ResolvedCredential>> {
    use crate::credentials::{CredentialKind, CredentialSource, ResolvedCredential};
    if let Some(v) = literal.map(str::trim).filter(|v| !v.is_empty()) {
        return Ok(Some(ResolvedCredential::new(CredentialKind::ApiKey, v, "config")));
    }
    if let Some(r) = reference.map(str::trim).filter(|r| !r.is_empty()) {
        return resolver.resolve_ref(r).map(Some);
    }
    if let Some(name) = api_key_env.map(str::trim).filter(|n| !n.is_empty()) {
        let name = crate::credentials::credential_ref(name)
            .map_err(|e| anyhow::anyhow!("credential reference {name:?}: {e}"))?;
        let store = crate::credentials::CredentialStore::global();
        if let Some(hit) = store
            .resolve_ref(&name)
            .map_err(|e| anyhow::anyhow!("credential reference {name}: {e}"))?
        {
            let value = crate::credentials::normalize_api_key(&hit.value, &name)
                .map_err(|e| anyhow::anyhow!("credential reference {name}: {e}"))?;
            let source = match hit.source {
                CredentialSource::Stored => "stored",
                CredentialSource::Environment => "env",
            };
            return Ok(Some(ResolvedCredential::new(
                CredentialKind::ApiKey,
                value,
                format!("{source}:{name}"),
            )));
        }
    }
    for name in fallbacks {
        if let Some((_, v)) = resolver.env_first(&[name]) {
            return Ok(Some(ResolvedCredential::new(
                CredentialKind::ApiKey,
                v,
                format!("env:{name}"),
            )));
        }
    }
    Ok(None)
}

/// Build the provider that matches the profile's API wire.
///
/// `timeout_secs` is a socket/connect budget, not a generation cap: a long
/// thinking turn on a local model must not be killed halfway.
pub fn build_provider(
    profile: &ModelProfile,
    id: String,
    timeout_secs: u64,
    max_retries: u32,
    extra_options: Option<Value>,
    supports_tools: bool,
    thinking_wire: &str,
) -> anyhow::Result<Box<dyn ModelProvider>> {
    build_provider_with(
        None,
        profile,
        id,
        timeout_secs,
        max_retries,
        extra_options,
        supports_tools,
        thinking_wire,
    )
}

/// v3.2: like build_provider, but with the loaded config so a
/// wire_api = "gateway" profile can match its [[gateways]] declaration
/// (custom path, auth header, extra headers, API-key env).
pub fn build_provider_with(
    config: Option<&crate::config::Config>,
    profile: &ModelProfile,
    id: String,
    timeout_secs: u64,
    max_retries: u32,
    extra_options: Option<Value>,
    supports_tools: bool,
    thinking_wire: &str,
) -> anyhow::Result<Box<dyn ModelProvider>> {
    // v1.3.0: an unknown wire_api is an error, and an empty base_url is an
    // error. Both used to be silent: the first fell back to the OpenAI wire,
    // the second to DeepSeek's endpoint — which could send a key to a vendor
    // the user never chose.
    let wire = ApiWire::from_parts_checked(&profile.wire_api, &profile.base_url)
        .map_err(|e| anyhow::anyhow!("profile '{}': {e}", profile.name))?;
    let resolver = crate::credentials::CredentialResolver::system();
    let literal = Some(profile.api_key.as_str()).filter(|k| !k.trim().is_empty());
    let reference = profile.api_key_ref.as_deref();
    let api_key_env = profile.api_key_env.as_deref();

    if profile.base_url.trim().is_empty() && wire != ApiWire::Gateway {
        anyhow::bail!(
            "profile '{}' has no base_url; set the endpoint explicitly \
             (the wire no longer guesses one — it used to default to DeepSeek)",
            profile.name
        );
    }
    let base_url = profile.base_url.trim().to_string();
    if profile.model.trim().is_empty() {
        anyhow::bail!(
            "profile '{}' has no model id; set the model explicitly",
            profile.name
        );
    }
    let model = profile.model.trim().to_string();
    let extra_headers: Vec<(String, String)> = profile
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    match wire {
        ApiWire::OpenAi => {
            let key = resolve_profile_key(&resolver, literal, reference, api_key_env, &[])?
                .map(|c| c.value().to_string());
            let mut p = crate::openai_provider::OpenAIProvider::new_with_options(
                crate::openai_provider::OpenAIConfig {
                    id,
                    base_url,
                    api_key: key,
                    model,
                    timeout_secs,
                    max_retries,
                    extra_headers,
                },
                extra_options,
            )?;
            p = p.with_supports_tools(supports_tools);
            p = p.with_thinking_wire(thinking_wire.to_string());
            Ok(Box::new(p))
        }
        ApiWire::Anthropic => {
            let key = resolve_profile_key(&resolver, literal, reference, api_key_env, &[])?
                .map(|c| c.value().to_string());
            Ok(Box::new(
                anthropic::AnthropicProvider::new(
                    id,
                    base_url,
                    key,
                    model,
                    timeout_secs,
                    max_retries,
                )?
                .with_extra_headers(extra_headers),
            ))
        }
        ApiWire::Gemini => {
            let key = resolve_profile_key(&resolver, literal, reference, api_key_env, &[])?
                .map(|c| c.value().to_string());
            Ok(Box::new(
                gemini::GeminiProvider::new(
                    id,
                    base_url,
                    key,
                    model,
                    timeout_secs,
                    max_retries,
                )?
                .with_extra_headers(extra_headers),
            ))
        }
        ApiWire::Gateway => {
            let gw = config.and_then(|c| c.gateway_for(profile));
            let base = if !base_url.is_empty() {
                base_url.clone()
            } else if let Some(g) = gw.filter(|g| !g.base_url.trim().is_empty()) {
                g.base_url.trim().to_string()
            } else {
                resolver
                    .env_first(&["CLOSE_GATEWAY_BASE_URL"])
                    .map(|(_, v)| v)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "profile '{}': gateway needs base_url (profile, [[gateways]] entry, or CLOSE_GATEWAY_BASE_URL)",
                            profile.name
                        )
                    })?
            };
            let path = gw
                .map(|g| g.path.trim().to_string())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "/chat/completions".to_string());
            let endpoint = join_gateway_url(&base, &path);
            // Credential fallbacks: explicit gateway api_key_env, generic
            // CLOSE_GATEWAY_KEY, then <NAME>_API_KEY for the named route.
            let mut fallback_owned: Vec<String> = Vec::new();
            let mut explicit_key: Option<String> = None;
            if let Some(g) = gw {
                if !g.api_key_env.trim().is_empty() {
                    let r = g.api_key_env.trim();
                    if r.contains(':') || crate::credentials::is_env_name(r) {
                        if let Ok(cred) = resolver.resolve_ref(r) {
                            explicit_key = Some(cred.value().to_string());
                        } else if r.contains(':') {
                            return Err(anyhow::anyhow!(
                                "gateway '{}': credential reference '{}' could not be resolved",
                                g.name, r
                            ));
                        }
                    }
                    if explicit_key.is_none() && crate::credentials::is_env_name(r) {
                        fallback_owned.push(r.to_string());
                    }
                }
                if !g.name.trim().is_empty() {
                    fallback_owned.push(format!(
                        "{}_API_KEY",
                        g.name.trim().to_ascii_uppercase().replace('-', "_").replace('.', "_")
                    ));
                }
            }
            fallback_owned.push("CLOSE_GATEWAY_KEY".to_string());
            let fallback_refs: Vec<&str> = fallback_owned.iter().map(String::as_str).collect();
            let key = match explicit_key {
                Some(k) => Some(k),
                None => resolve_profile_key(&resolver, literal, reference, api_key_env, &fallback_refs)?
                    .map(|c| c.value().to_string()),
            };
            let auth_header = gw
                .map(|g| g.auth_header.trim())
                .filter(|h| !h.is_empty())
                .unwrap_or("Authorization");
            let auth_prefix = gw.map(|g| g.auth_prefix.as_str()).unwrap_or("Bearer ");
            let mut p = crate::openai_provider::OpenAIProvider::new_with_options(
                crate::openai_provider::OpenAIConfig {
                    id,
                    base_url: base,
                    api_key: key,
                    model,
                    timeout_secs,
                    max_retries,
                    extra_headers,
                },
                extra_options,
            )?
            .with_endpoint(endpoint)
            .with_auth_header(auth_header, auth_prefix);
            if let Some(g) = gw {
                for (n, v) in gateway_headers(&resolver, g)? {
                    p = p.with_extra_header(n, v);
                }
            }
            p = p.with_supports_tools(supports_tools);
            p = p.with_thinking_wire(thinking_wire.to_string());
            Ok(Box::new(p))
        }
    }
}

/// Join a gateway base URL and its configured chat path without duplicating a
/// path the user already pasted.
fn join_gateway_url(base: &str, path: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    let path = path.trim();
    let normalized = if path.is_empty() {
        "/chat/completions".to_string()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    if base.ends_with(&normalized) {
        return base.to_string();
    }
    format!("{base}{normalized}")
}

fn gateway_headers(
    resolver: &crate::credentials::CredentialResolver,
    gw: &crate::config::GatewayConfig,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (name, template) in &gw.headers {
        let value = crate::credentials::expand_env_template(resolver, template)?;
        out.push((name.clone(), value));
    }
    Ok(out)
}

/// The FIRST-PARTY root of a wire. A profile with an empty base_url is now
/// an error (see build_provider), so this is a UI hint and a test fixture —
/// never a fallback that decides where a key is sent.
/// The FIRST-PARTY root of a wire. A profile with an empty `base_url` is now
/// an error (see `build_provider`), so this is a UI hint and a test fixture —
/// never a fallback that decides where a key is sent.
///
/// v1.3.0: the OpenAI arm used to be `https://api.deepseek.com/v1`. A profile
/// that forgot `base_url` therefore dialed DeepSeek with whatever key it had —
/// a silent third-party disclosure, and a wrong endpoint for every OpenAI-wire
/// user who did not use DeepSeek. the reference implementation refuses an unknown provider instead
/// (`model-provider-info/src/lib.rs:135-140`).
pub fn default_base_url(wire: ApiWire) -> &'static str {
    match wire {
        ApiWire::OpenAi => "https://api.openai.com/v1",
        ApiWire::Anthropic => "https://api.anthropic.com",
        ApiWire::Gemini => "https://generativelanguage.googleapis.com/v1beta",
        ApiWire::Gateway => "",
    }
}

pub fn default_model(wire: ApiWire) -> &'static str {
    match wire {
        // Neutral placeholder: vendor-agnostic model layer (the user names the
        // model their endpoint serves; no vendor id is assumed).
        ApiWire::OpenAi => "custom-model",
        ApiWire::Anthropic => "custom-model",
        ApiWire::Gemini => "custom-model",
        ApiWire::Gateway => "custom-model",
    }
}

/// Strip the transport prefix a user may have pasted. Anthropic's native root
/// is the origin; `/v1/messages` is appended by the provider.
pub(crate) fn anthropic_root(base: &str) -> String {
    let mut b = base.trim().trim_end_matches('/').to_string();
    if let Some(pos) = b.find("/v1/messages") {
        b.truncate(pos);
    } else if b.ends_with("/v1") {
        b.truncate(b.len() - 3);
    }
    b.trim_end_matches('/').to_string()
}

/// Gemini accepts both the native root and the OpenAI-compatible twin; both
/// normalise to the native `.../v1beta` root.
pub(crate) fn gemini_root(base: &str) -> String {
    let mut b = base.trim().trim_end_matches('/').to_string();
    if b.ends_with("/openai") {
        b.truncate(b.len() - 7);
    }
    b = b.trim_end_matches('/').to_string();
    if !(b.ends_with("/v1beta") || b.ends_with("/v1") || b.ends_with("/v1alpha")) {
        b.push_str("/v1beta");
    }
    b
}

/// A minimal, strict JSON-Schema for vendors that reject unknown keywords.
/// Anthropic and Gemini accept different subsets; both accept this core.
pub(crate) fn sanitize_schema(value: &Value) -> Value {
    let Some(obj) = value.as_object() else {
        return serde_json::json!({"type": "object", "properties": {}});
    };
    let mut out = serde_json::Map::new();
    for key in ["type", "description", "format", "pattern"] {
        if let Some(v) = obj.get(key) {
            if v.is_string() {
                out.insert(key.to_string(), v.clone());
            }
        }
    }
    if let Some(enum_values) = obj.get("enum").and_then(|v| v.as_array()) {
        let cleaned: Vec<Value> = enum_values
            .iter()
            .filter(|v| v.is_string() || v.is_number() || v.is_boolean())
            .cloned()
            .collect();
        if !cleaned.is_empty() {
            out.insert("enum".into(), Value::Array(cleaned));
        }
    }
    if let Some(props) = obj.get("properties").and_then(|v| v.as_object()) {
        let mut cleaned = serde_json::Map::new();
        for (name, schema) in props {
            cleaned.insert(name.clone(), sanitize_schema(schema));
        }
        out.insert("properties".into(), Value::Object(cleaned));
    }
    if let Some(required) = obj.get("required").and_then(|v| v.as_array()) {
        let names: Vec<Value> = required.iter().filter(|v| v.is_string()).cloned().collect();
        if !names.is_empty() {
            out.insert("required".into(), Value::Array(names));
        }
    }
    if let Some(items) = obj.get("items") {
        out.insert("items".into(), sanitize_schema(items));
    }
    for key in ["minimum", "maximum"] {
        if let Some(n) = obj.get(key).filter(|v| v.is_number()) {
            out.insert(key.to_string(), n.clone());
        }
    }
    for key in ["minItems", "maxItems"] {
        if let Some(n) = obj.get(key).filter(|v| v.is_u64()) {
            out.insert(key.to_string(), n.clone());
        }
    }
    if let Some(ap) = obj.get("additionalProperties").filter(|v| v.is_boolean()) {
        out.insert("additionalProperties".into(), ap.clone());
    }
    if out.get("type").is_none() {
        out.insert("type".into(), Value::String("object".into()));
    }
    if out["type"] == "object" && !out.contains_key("properties") {
        out.insert("properties".into(), Value::Object(serde_json::Map::new()));
    }
    Value::Object(out)
}

/// Incremental UTF-8 line splitter for SSE bodies.
///
/// The raw channel delivers arbitrary byte boundaries; a multi-byte character
/// can be split across two chunks. Buffering bytes (never `String::from_utf8`
/// per chunk) is what keeps Chinese text from turning into replacement glyphs.
pub(crate) struct SseLines {
    buf: Vec<u8>,
}

impl SseLines {
    pub(crate) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Feed raw bytes; invoke `on_line` for every complete line.
    pub(crate) fn push(&mut self, bytes: &[u8], mut on_line: impl FnMut(&str)) {
        self.buf.extend_from_slice(bytes);
        loop {
            let Some(pos) = self.buf.iter().position(|b| *b == b'\n') else {
                break;
            };
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let text = String::from_utf8_lossy(&line);
            on_line(&text);
        }
    }

    pub(crate) fn flush(&mut self, mut on_line: impl FnMut(&str)) {
        if self.buf.is_empty() {
            return;
        }
        let line: Vec<u8> = std::mem::take(&mut self.buf);
        let text = String::from_utf8_lossy(&line);
        on_line(&text);
    }
}

/// v3.0 R11-C: the ONE wording for "the provider sent back nothing".
///
/// Gemini answered `{"candidates":[]}` with `Ok` and an empty content, so an
/// upstream failure was presented as the model saying nothing, while the
/// OpenAI-compatible wire answered the same payload with `Err`. Two vendors,
/// two behaviours, one lie. Both now use this, and it says which failure class
/// this is, because "empty" is neither a timeout nor an auth problem.
pub(crate) fn empty_response_error() -> anyhow::Error {
    anyhow::anyhow!(
        "Empty chat response: the provider returned no answer at all \
         (no candidates / no choices). This is an upstream empty reply, not a \
         timeout and not an authentication failure."
    )
}

/// A provider-neutral finish reason string the agent already understands.
pub(crate) fn finish_reason(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// HTTP statuses worth retrying (rate limit / transient gateway errors).
pub(crate) fn retryable_status(status: u16) -> bool {
    // Pre-existing main failure (r14b_auth_sent_once): classify_http_status(599)
    // must be Retry; the old list named 500/502/503/504/529 and missed 599.
    // Every 5xx is a transient server-side failure (the comment above and the
    // agent's own table use 500..=599).
    matches!(status, 408 | 409 | 425 | 429 | 500..=599)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_detection_respects_explicit_choice_and_first_party_hosts() {
        assert_eq!(ApiWire::from_parts("", "https://api.anthropic.com"), ApiWire::Anthropic);
        assert_eq!(ApiWire::from_parts("", "https://generativelanguage.googleapis.com/v1beta"), ApiWire::Gemini);
        assert_eq!(ApiWire::from_parts("", "https://api.deepseek.com/v1"), ApiWire::OpenAi);
        // A relay that merely contains the word must not be re-protocolised.
        assert_eq!(ApiWire::from_parts("", "https://my-relay.example.com/anthropic"), ApiWire::OpenAi);
        assert_eq!(ApiWire::from_parts("gemini", "https://proxy.example.com"), ApiWire::Gemini);
    }

    #[test]
    fn roots_normalize_pasted_endpoints() {
        assert_eq!(anthropic_root("https://api.anthropic.com/v1/messages"), "https://api.anthropic.com");
        assert_eq!(anthropic_root("https://api.anthropic.com/v1"), "https://api.anthropic.com");
        assert_eq!(gemini_root("https://generativelanguage.googleapis.com/v1beta/openai"), "https://generativelanguage.googleapis.com/v1beta");
        assert_eq!(gemini_root("https://generativelanguage.googleapis.com"), "https://generativelanguage.googleapis.com/v1beta");
    }

    #[test]
    fn schema_sanitizer_drops_vendor_specific_keywords() {
        let src = serde_json::json!({
            "type": "object",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "additionalProperties": false,
            "properties": {
                "path": {"type": "string", "description": "file path", "minLength": 1},
                "mode": {"type": "string", "enum": ["read", "write"]}
            },
            "required": ["path"]
        });
        let out = sanitize_schema(&src);
        assert!(out.get("$schema").is_none());
        assert!(out["properties"]["path"].get("minLength").is_none());
        assert_eq!(out["required"][0], "path");
        assert_eq!(out["type"], "object");
    }

    #[test]
    fn sse_line_splitter_survives_split_utf8_and_crlf() {
        let mut s = SseLines::new();
        let mut lines = Vec::new();
        let text = "data: \u{4f60}\u{597d}\r\ndata: world\n";
        let bytes = text.as_bytes();
        // Split in the middle of the first Chinese character.
        let cut = 8;
        s.push(&bytes[..cut], |l| lines.push(l.to_string()));
        s.push(&bytes[cut..], |l| lines.push(l.to_string()));
        assert_eq!(lines, vec!["data: \u{4f60}\u{597d}".to_string(), "data: world".to_string()]);
    }
}

#[cfg(test)]
mod v130_model_hygiene {
    use super::*;

    fn profile(wire: &str, base: &str) -> crate::config::ModelProfile {
        crate::config::ModelProfile {
            name: "p".into(),
            vendor: "custom".into(),
            base_url: base.into(),
            api_key: "k".into(),
            api_key_ref: None,
            model: "m".into(),
            vision: false,
            reasoning: crate::config::ReasoningMode::Off,
            effort: crate::config::ReasoningEffort::High,
            context_window: 0,
            thinking_wire: String::new(),
            wire_api: wire.into(), ..Default::default() }
    }

    #[test]
    fn an_unknown_wire_api_is_an_error_not_a_silent_openai() {
        let err = ApiWire::from_parts_checked("anthorpic", "https://x/v1").unwrap_err();
        assert!(err.contains("unknown wire_api"), "{err}");
        // The lenient path still exists for display, but it must not LIE:
        // normalize keeps the unknown spelling instead of rewriting it.
        assert_eq!(ApiWire::normalize("anthorpic"), "anthorpic");
        assert_eq!(ApiWire::parse_strict("anthorpic"), None);
        assert_eq!(ApiWire::parse_strict("Anthropic"), Some(ApiWire::Anthropic));
    }

    #[test]
    fn build_provider_refuses_an_empty_endpoint_and_an_unknown_wire() {
        let e = build_provider(&profile("", ""), "p".into(), 30, 1, None, true, "")
            .err()
            .expect("empty base_url must fail");
        assert!(e.to_string().contains("no base_url"), "{e}");

        let e = build_provider(&profile("nope", "https://x/v1"), "p".into(), 30, 1, None, true, "")
            .err()
            .expect("unknown wire must fail");
        assert!(e.to_string().contains("unknown wire_api"), "{e}");
    }

    #[test]
    fn the_openai_default_endpoint_is_not_a_third_party() {
        // 1.2.0 sent a key to DeepSeek when base_url was blank.
        assert_eq!(default_base_url(ApiWire::OpenAi), "https://api.openai.com/v1");
    }
}

