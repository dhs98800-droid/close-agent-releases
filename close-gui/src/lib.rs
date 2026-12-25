//! Close-Code GUI library — shared helpers used by the binary and tests.

pub mod dto;
pub mod db;
/// v4.2.2: unified native drag-and-drop import (files and folders as paths).
pub mod drop_import;
/// v3.2: append-only session event log, format migration chain, projection,
/// write-ahead checkpoints and crash recovery.
pub mod session_log;
pub mod export;
pub mod events;
pub mod jobs;
pub mod runtime;
pub mod tool_surface;
pub mod session_provider;
pub mod server;
// v3.0 R3-B: the single exit a failed turn takes.
pub mod failure;
// v3.0 R4-B: the ending is written into the transcript.
pub mod outcome_history;
pub mod state;
pub mod items;
/// v3.0.6 (I-05): is the pid that owns a background job still running?
pub mod process_alive;
pub mod close_ops;
pub mod boot;
pub mod logging;
/// v3.0 R9-H3-2: the data directory budget and its cleanup.
pub mod quota;
pub mod workspace;
/// v3.1.2: automation runtime wiring (schedule worker, goal driver hook, workflow host, webhooks).
pub mod automation;
/// v3.2 ecosystem API: MCP manager, plugin market, IM/Webhooks.
pub mod eco_api;

/// Current UTC time as an ISO 8601 string (used for timestamps in events).
pub fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    // Format as UTC ISO 8601 (seconds precision).
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Julian day number → civil date (Howard Hinnant's algorithm).
    let (y, mo, d) = civil_from_days(days as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Convert days since epoch to (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// A parsed model selection: everything the worker needs to build a provider.
#[derive(Debug, Clone)]
pub struct ModelChoice {
    pub provider: String,     // stable id (e.g. "deepseek", "ollama", "lm-studio")
    pub label: String,        // human display
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

/// Encode a model choice as a single string (for the UI model list).
/// H8: the API key is NOT included in the wire format — a local page reading
/// this value must not obtain credentials. Only provider|base_url|model|label.
pub fn encode_choice(c: &ModelChoice) -> String {
    format!(
        "{}|{}|{}|{}",
        c.provider, c.base_url, c.model, c.label
    )
}

/// Decode a model choice from its encoded string.
pub fn decode_choice(s: &str) -> Option<ModelChoice> {
    let mut parts = s.splitn(4, '|');
    Some(ModelChoice {
        provider: parts.next()?.to_string(),
        base_url: parts.next()?.to_string(),
        model: parts.next()?.to_string(),
        api_key: String::new(),
        label: parts.next().unwrap_or("").to_string(),
    })
}

/// Provider id used to look up the provider in the registry.
pub fn provider_id_for(model_name: &str) -> String {
    // Prefer the decoded structured choice; fall back to splitting on '/'.
    if let Some(c) = decode_choice(model_name) {
        c.provider
    } else if let Some((prov, _)) = model_name.split_once('/') {
        prov.to_string()
    } else {
        // Neutral fallback: no vendor is assumed for an unparseable id.
        "custom".to_string()
    }
}

/// Discover available models from the configured providers.
///
/// v1.0.122: the local-server scan is gone. Any endpoint that speaks the
/// OpenAI / Anthropic / Gemini wire is a "provider" here — cloud or on your own
/// machine, the app makes no distinction.
///
/// Returns (provider_labels, model_labels, model_keys, active_index) where
/// `model_labels` are friendly names for the ComboBox and `model_keys` hold the
/// encoded choice (provider|base_url|model|key) parallel by index.
pub fn discover_models(
    config: &close_core::config::Config,
    provider_configs: &[close_core::config::ProviderConfig],
    current_model_name: &str,
) -> (Vec<String>, Vec<String>, Vec<String>, usize) {
    let mut provider_list = Vec::new();
    let mut model_labels = Vec::new();
    let mut model_keys = Vec::new();
    

    // Cloud providers from config
    for pc in provider_configs {
        let prov_label = pc.id.clone();
        if !provider_list.contains(&prov_label) {
            provider_list.push(prov_label.clone());
        }
        let choice = ModelChoice {
            provider: pc.id.clone(),
            label: format!("☁ {} / {}", pc.id, pc.model),
            base_url: pc.base_url.clone(),
            model: pc.model.clone(),
            api_key: pc.api_key.clone().unwrap_or_default(),
        };
        push_model(&choice, &mut model_labels, &mut model_keys);
    }

    // Explicit [model] section override
    if let Some(m) = &config.model {
        let choice = ModelChoice {
            provider: m.provider.clone(),
            label: format!("☁ {} / {}", m.provider, m.model_name),
            base_url: m.base_url.clone(),
            model: m.model_name.clone(),
            api_key: m.api_key.clone(),
        };
        push_model(&choice, &mut model_labels, &mut model_keys);
        if !provider_list.contains(&m.provider) {
            provider_list.push(m.provider.clone());
        }
    }

    // Fallback if nothing found
    if model_keys.is_empty() {
        model_labels.push("No model found".to_string());
        model_keys.push(String::new());
    }

    // Find active index (match key's "provider/model" against current_model_name)
    let active = model_keys
        .iter()
        .position(|k| {
            decode_choice(k).map(|c| format!("{}/{}", c.provider, c.model)) == Some(current_model_name.to_string())
        })
        .unwrap_or(0);

    (provider_list, model_labels, model_keys, active)
}

/// Push a model choice into the parallel label/key lists (dedup by key).
fn push_model(choice: &ModelChoice, model_labels: &mut Vec<String>, model_keys: &mut Vec<String>) {
    let key = encode_choice(choice);
    if !model_keys.contains(&key) {
        model_keys.push(key);
        model_labels.push(choice.label.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let c = ModelChoice {
            provider: "ollama".into(),
            label: "◉ Ollama · http://127.0.0.1:11434 · llama3".into(),
            base_url: "http://127.0.0.1:11434".into(),
            model: "llama3".into(),
            api_key: String::new(),
        };
        let enc = encode_choice(&c);
        let dec = decode_choice(&enc).unwrap();
        assert_eq!(dec.provider, "ollama");
        assert_eq!(dec.base_url, "http://127.0.0.1:11434");
        assert_eq!(dec.model, "llama3");
        assert_eq!(dec.label, c.label);
    }

    #[test]
    fn decode_with_special_chars_in_label() {
        // labels may contain '|' ? No — we reserved '|' as separator; the label must not.
        // base_url/model cannot contain '|' either. Ensure decode is still correct.
        let c = ModelChoice {
            provider: "deepseek".into(),
            label: "☁ deepseek / deepseek-chat".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-chat".into(),
            api_key: "sk-test".into(),
        };
        let enc = encode_choice(&c);
        let dec = decode_choice(&enc).unwrap();
        assert_eq!(dec.provider, "deepseek");
        assert_eq!(dec.model, "deepseek-chat");
        // H8: the wire format must NOT carry the API key.
        assert!(!enc.contains("sk-test"), "encoded choice must not contain the API key: {enc}");
        assert_eq!(dec.api_key, "", "decoded choice must have empty api_key");
    }

    #[test]
    fn provider_id_resolution() {
        assert_eq!(provider_id_for("ollama|http://127.0.0.1:11434|llama3|label"), "ollama");
        assert_eq!(provider_id_for("deepseek/deepseek-chat"), "deepseek");
        assert_eq!(provider_id_for("unknown"), "custom");
    }

    #[test]
    fn decode_none_on_garbage() {
        assert!(decode_choice("no-separator-here").is_none());
    }

    #[test]
    fn discover_models_returns_cloud_and_local() {
        let cfg = close_core::config::Config::default();
        let provider = close_core::config::ProviderConfig {
            id: "deepseek".into(),
            kind: close_core::config::ProviderKind::OpenaiCompatible,
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: Some("sk-x".into()),
            api_key_ref: None,
            model: "deepseek-chat".into(),
            model_auto_select: false,
            max_retries: 3,
            wire_api: String::new(),
        };
        let (providers, labels, keys, active) = discover_models(&cfg, &[provider], "");
        assert!(providers.contains(&"deepseek".to_string()), "cloud provider missing");
        assert!(labels.iter().any(|l| l.contains("deepseek-chat")), "cloud model missing: {labels:?}");
        assert_eq!(labels.len(), keys.len(), "labels and keys must be parallel");
        assert_eq!(active, 0);
    }

    #[test]
    fn discover_models_labels_are_friendly_not_encoded() {
        // The critical regression test: the ComboBox must show friendly labels,
        // never raw encoded strings with '|' separators.
        let cfg = close_core::config::Config::default();
        let provider = close_core::config::ProviderConfig {
            id: "deepseek".into(),
            kind: close_core::config::ProviderKind::OpenaiCompatible,
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: Some("sk-x".into()),
            api_key_ref: None,
            model: "deepseek-chat".into(),
            model_auto_select: false,
            max_retries: 3,
            wire_api: String::new(),
        };
        let (_, labels, _, _) = discover_models(&cfg, &[provider], "");
        assert!(!labels.is_empty());
        for l in &labels {
            assert!(!l.contains('|'), "label must not contain encoded separator: {l:?}");
        }
    }
}
