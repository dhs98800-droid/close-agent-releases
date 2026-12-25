//! User-owned vendor presets.
//!
//! Built-in vendors stay immutable in `vendors.rs`. A preset extends the catalog
//! without a code change and reuses an existing `ThinkingWire`; it never invents
//! a second request serializer. The optional `efforts` list can only narrow the
//! dialect's real tiers, which keeps the UI honest and the wire request valid.

use serde::{Deserialize, Serialize};

fn default_wire() -> String {
    "openai".to_string()
}
fn default_kind() -> String {
    "cloud".to_string()
}
fn default_window() -> u64 {
    128_000
}
fn default_effort() -> String {
    "high".to_string()
}

/// A user-defined vendor catalog entry stored as `[[vendors]]` in config.toml.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VendorPreset {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub hosts: Vec<String>,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default = "default_wire")]
    pub wire: String,
    #[serde(default = "default_window")]
    pub context_window: u64,
    #[serde(default)]
    pub vision: bool,
    /// Default tier applied to newly created profiles. Empty means no default.
    #[serde(default = "default_effort")]
    pub default_effort: String,
    /// Optional subset of the dialect's supported tiers. Empty = dialect default.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// v1.0.125 (P2-2): the HTTP API shape this preset speaks.
    ///
    /// `""`/`auto` lets detection decide (correct for first-party hosts);
    /// "openai" | "anthropic" | "gemini" pins it. This is a DIFFERENT axis from
    /// `wire` (the thinking dialect): a one-api relay usually speaks OpenAI on
    /// the HTTP side while proxying a vendor-specific thinking parameter.
    #[serde(default)]
    pub wire_api: String,
    /// v1.0.125 (P2-2): path prefix where the API lives, e.g. `/api/v1`,
    /// `/openai/v1`. Relays and self-hosted gateways rarely answer on `/v1`, and
    /// the old code could only append `/models` to whatever the user typed.
    #[serde(default)]
    pub path_prefix: String,
    /// v1.0.125 (P2-2): the user operates this endpoint (self-hosted relay,
    /// one-api/new-api instance, mirror). Only a UI hint + a default for `kind`;
    /// it never changes what is sent on the wire.
    #[serde(default)]
    pub self_managed: bool,
}

impl VendorPreset {
    /// Normalize and validate user/API input. Built-in ids and the generic
    /// `custom` bucket are reserved so a preset cannot shadow shipped behavior.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_lowercase();
        self.label = self.label.trim().to_string();
        self.kind = self.kind.trim().to_lowercase();
        self.wire = self.wire.trim().to_lowercase();
        self.default_effort = self.default_effort.trim().to_lowercase();

        let valid_id = !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_lowercase())
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !valid_id {
            return Err("id must start with a lowercase letter and contain only lowercase letters, digits, '-' or '_' (max 64)".into());
        }
        if self.id == "custom" || crate::vendors::find(&self.id).is_some() {
            return Err(format!(
                "vendor id '{}' is reserved by the built-in catalog",
                self.id
            ));
        }
        if self.label.is_empty() || self.label.chars().count() > 80 {
            return Err("label is required and must be at most 80 characters".into());
        }
        if !matches!(self.kind.as_str(), "cloud" | "relay" | "local") {
            return Err("kind must be cloud, relay or local".into());
        }
        if crate::thinking::wire_from_name(&self.wire).is_none() {
            return Err(format!(
                "unknown thinking wire '{}'; use one of {:?}",
                self.wire,
                crate::thinking::wire_names()
            ));
        }
        if !(2_048..=100_000_000).contains(&self.context_window) {
            return Err("context_window must be between 2048 and 100000000".into());
        }
        self.wire_api = self.wire_api.trim().to_lowercase();
        if self.wire_api == "auto" {
            self.wire_api.clear();
        }
        if !matches!(self.wire_api.as_str(), "" | "openai" | "anthropic" | "gemini") {
            return Err("wire_api must be openai, anthropic, gemini or empty (auto)".into());
        }
        self.path_prefix = self.path_prefix.trim().to_string();
        if !self.path_prefix.is_empty() {
            if !self.path_prefix.starts_with('/') {
                return Err("path_prefix must start with '/' (e.g. /api/v1)".into());
            }
            if self.path_prefix.len() > 120
                || self.path_prefix.chars().any(char::is_whitespace)
                || self.path_prefix.contains("..")
            {
                return Err("path_prefix must be a plain path without whitespace or '..' (max 120)".into());
            }
            self.path_prefix = self.path_prefix.trim_end_matches('/').to_string();
            if self.path_prefix.is_empty() {
                return Err("path_prefix must not be just '/'".into());
            }
        }

        self.hosts = self
            .hosts
            .into_iter()
            .map(|h| h.trim().to_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        if self
            .hosts
            .iter()
            .any(|h| h.len() > 512 || h.chars().any(char::is_whitespace))
        {
            return Err(
                "hosts must be non-empty URL needles without whitespace (max 512 chars)".into(),
            );
        }
        self.hosts.sort();
        self.hosts.dedup();

        let supported =
            crate::thinking::supported_efforts_with("preset-validation-model", "", &self.wire);
        self.efforts = self
            .efforts
            .into_iter()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        for effort in &self.efforts {
            if !supported.contains(effort) {
                return Err(format!(
                    "effort '{effort}' is not accepted by wire '{}'; supported: {}",
                    self.wire,
                    supported.join(", ")
                ));
            }
        }
        self.efforts.sort_by_key(|e| tier_rank(e));
        self.efforts.dedup();
        let effective = self.effective_efforts();
        if effective.is_empty() {
            // On/off-only and always-on dialects have no intensity selector.
            // The settings form submits its visual default (High), which is
            // meaningless here rather than an invalid user choice.
            self.default_effort.clear();
        } else {
            if self.default_effort.is_empty() {
                // An explicit empty default must not fall back to Medium when
                // the allowed subset excludes it. Use the strongest valid tier.
                self.default_effort = effective.last().cloned().unwrap_or_default();
            }
            if !effective.contains(&self.default_effort) {
                return Err(format!(
                    "default_effort '{}' is not in the effective tier list {}",
                    self.default_effort,
                    effective.join(", ")
                ));
            }
        }
        Ok(self)
    }

    /// Effective tiers after applying the optional safe subset.
    pub fn effective_efforts(&self) -> Vec<String> {
        let supported =
            crate::thinking::supported_efforts_with("preset-validation-model", "", &self.wire);
        if self.efforts.is_empty() {
            supported
        } else {
            supported
                .into_iter()
                .filter(|e| self.efforts.contains(e))
                .collect()
        }
    }

    /// Longest matching host needle, used to make auto-detection deterministic.
    pub fn longest_host_match(&self, base_url: &str) -> Option<usize> {
        let url = base_url.trim().to_lowercase();
        self.hosts
            .iter()
            .filter(|h| url.contains(h.as_str()))
            .map(|h| h.len())
            .max()
    }

    pub fn matches_id(&self, id: &str) -> bool {
        self.id.eq_ignore_ascii_case(id.trim())
    }

    /// v1.0.125 (P2-2): the base URL with this preset's path prefix applied.
    ///
    /// Only a host-only base is rewritten: a user who typed
    /// `https://relay.example.com/api/v1` (or any other path) already said where
    /// the API is, and appending a prefix there would produce a URL nobody
    /// configured.
    pub fn endpoint_base(&self, base_url: &str) -> String {
        let base = base_url.trim().trim_end_matches('/');
        if base.is_empty() || self.path_prefix.is_empty() {
            return base.to_string();
        }
        let after_scheme = base.split_once("://").map(|(_, rest)| rest).unwrap_or(base);
        let has_path = after_scheme.contains('/');
        if has_path {
            return base.to_string();
        }
        format!("{base}{}", self.path_prefix)
    }

    /// v1.0.125 (P2-2): path prefix for an arbitrary base URL, with the same
    /// "only rewrite a host-only base" rule.
    pub fn path_prefix_for(&self, base_url: &str) -> &str {
        let base = base_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return "";
        }
        let after_scheme = base.split_once("://").map(|(_, rest)| rest).unwrap_or(base);
        if after_scheme.contains('/') {
            ""
        } else {
            &self.path_prefix
        }
    }
}

/// v1.0.125 (P2-2): pick the preset that owns `base_url`.
///
/// Longest host needle wins, so a mirror rule (`relay.example.com/proxy`) beats
/// the generic one (`relay.example.com`) it sits under. This is the same rule
/// `VendorPreset::longest_host_match` documents, applied across the catalog.
pub fn preset_for_base_url<'a>(
    presets: &'a [VendorPreset],
    base_url: &str,
) -> Option<&'a VendorPreset> {
    presets
        .iter()
        .filter_map(|p| p.longest_host_match(base_url).map(|len| (len, p)))
        .max_by_key(|(len, _)| *len)
        .map(|(_, p)| p)
}

fn tier_rank(tier: &str) -> usize {
    match tier {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        "max" => 3,
        _ => 99,
    }
}

/// Validate a whole user catalog, including duplicate custom ids.
pub fn validate_catalog(presets: &[VendorPreset]) -> Result<(), String> {
    let mut ids = std::collections::HashSet::new();
    for preset in presets {
        // P2-63: dedupe on the NORMALIZED id. Comparing the raw string missed
        // "Acme" / " acme " against "acme" even though normalization maps all
        // three to the same stored id.
        let normalized = preset.clone().normalized()?;
        if !ids.insert(normalized.id.to_lowercase()) {
            return Err(format!("duplicate custom vendor id '{}'", preset.id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset() -> VendorPreset {
        VendorPreset {
            id: "acme".into(),
            label: "Acme AI".into(),
            hosts: vec!["API.ACME.example/v1".into()],
            kind: "cloud".into(),
            wire: "openai".into(),
            context_window: 200_000,
            vision: true,
            default_effort: "high".into(),
            efforts: vec![],
            wire_api: String::new(),
            path_prefix: String::new(),
            self_managed: false,
        }
    }

    #[test]
    fn preset_normalizes_and_roundtrips_through_toml() {
        let p = preset().normalized().unwrap();
        assert_eq!(p.hosts, ["api.acme.example/v1"]);
        let raw = toml::to_string(&p).unwrap();
        let parsed: VendorPreset = toml::from_str(&raw).unwrap();
        assert_eq!(parsed, p);
        assert_eq!(parsed.effective_efforts(), ["low", "medium", "high"]);
    }

    #[test]
    fn tiers_can_narrow_but_never_expand_a_dialect() {
        let mut p = preset();
        p.efforts = vec!["high".into(), "low".into()];
        p.default_effort = "low".into();
        let p = p.normalized().unwrap();
        assert_eq!(p.effective_efforts(), ["low", "high"]);
        let mut invalid = preset();
        invalid.efforts = vec!["max".into()];
        assert!(invalid.normalized().unwrap_err().contains("not accepted"));
    }

    #[test]
    fn on_off_only_dialects_discard_the_meaningless_default_tier() {
        let mut p = preset();
        p.wire = "always-on".into();
        let p = p.normalized().unwrap();
        assert!(p.default_effort.is_empty());
        assert!(p.effective_efforts().is_empty());
    }

    #[test]
    fn an_empty_default_uses_the_highest_allowed_tier_not_medium() {
        let mut p = preset();
        p.efforts = vec!["low".into(), "high".into()];
        p.default_effort.clear();
        let p = p.normalized().unwrap();
        assert_eq!(p.default_effort, "high");
    }

    #[test]
    fn built_in_ids_and_malformed_ids_are_rejected() {
        let mut p = preset();
        p.id = "openai".into();
        assert!(p.normalized().is_err());
        let mut p = preset();
        p.id = "Bad ID".into();
        assert!(p.normalized().is_err());
    }

    #[test]
    fn duplicate_custom_ids_are_rejected() {
        let p = preset().normalized().unwrap();
        assert!(validate_catalog(&[p.clone(), p])
            .unwrap_err()
            .contains("duplicate"));
    }

    // ===== v1.0.125 (P2-2): relay-station fields ========================

    #[test]
    fn wire_api_and_path_prefix_are_validated() {
        let mut p = preset();
        p.wire_api = "OpenAI".into();
        p.path_prefix = "/api/v1/".into();
        let p = p.normalized().unwrap();
        assert_eq!(p.wire_api, "openai");
        assert_eq!(p.path_prefix, "/api/v1", "trailing slash normalised");

        let mut auto = preset();
        auto.wire_api = "auto".into();
        assert_eq!(auto.normalized().unwrap().wire_api, "");

        let mut bad = preset();
        bad.wire_api = "grpc".into();
        assert!(bad.normalized().unwrap_err().contains("wire_api"));

        let mut bad = preset();
        bad.path_prefix = "api/v1".into();
        assert!(bad.normalized().unwrap_err().contains("path_prefix"));
        let mut bad = preset();
        bad.path_prefix = "/api/../v1".into();
        assert!(bad.normalized().unwrap_err().contains("path_prefix"));
        let mut bad = preset();
        bad.path_prefix = "/".into();
        assert!(bad.normalized().unwrap_err().contains("path_prefix"));
    }

    #[test]
    fn a_path_prefix_applies_only_to_a_host_only_base() {
        let mut p = preset();
        p.path_prefix = "/api/v1".into();
        let p = p.normalized().unwrap();
        assert_eq!(
            p.endpoint_base("https://relay.example.com"),
            "https://relay.example.com/api/v1"
        );
        assert_eq!(
            p.endpoint_base("https://relay.example.com/"),
            "https://relay.example.com/api/v1"
        );
        // A base that already has a path is left alone.
        assert_eq!(
            p.endpoint_base("https://relay.example.com/openai/v1"),
            "https://relay.example.com/openai/v1"
        );
        assert_eq!(p.path_prefix_for("https://relay.example.com"), "/api/v1");
        assert_eq!(p.path_prefix_for("https://relay.example.com/v1"), "");
    }

    #[test]
    fn the_longest_host_match_selects_the_preset() {
        let mut generic = preset();
        generic.id = "relay".into();
        generic.label = "Relay".into();
        generic.hosts = vec!["relay.example.com".into()];
        let generic = generic.normalized().unwrap();
        let mut mirror = preset();
        mirror.id = "mirror".into();
        mirror.label = "Mirror".into();
        mirror.hosts = vec!["relay.example.com/proxy".into()];
        let mirror = mirror.normalized().unwrap();
        let catalog = vec![generic, mirror];
        let hit = preset_for_base_url(&catalog, "https://relay.example.com/proxy/v1").unwrap();
        assert_eq!(hit.id, "mirror");
        let hit = preset_for_base_url(&catalog, "https://relay.example.com/v1").unwrap();
        assert_eq!(hit.id, "relay");
        assert!(preset_for_base_url(&catalog, "https://other.example.com").is_none());
    }

    #[test]
    fn longest_host_match_wins() {
        let mut p = preset();
        p.hosts = vec!["acme".into(), "api.acme.example/v1".into()];
        assert_eq!(
            p.longest_host_match("https://api.acme.example/v1/chat"),
            Some(19)
        );
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    fn raw(id: &str) -> VendorPreset {
        VendorPreset {
            id: id.into(),
            label: "Acme AI".into(),
            hosts: vec!["api.acme.example/v1".into()],
            kind: "cloud".into(),
            wire: "openai".into(),
            context_window: 200_000,
            vision: true,
            default_effort: "high".into(),
            efforts: vec![],
            wire_api: String::new(),
            path_prefix: String::new(),
            self_managed: false,
        }
    }

    /// P2-63: dedupe used the raw id, so ids that normalize to the same value
    /// slipped through as "two different presets".
    #[test]
    fn p2_63_catalog_dedupe_uses_the_normalized_id() {
        let catalog = vec![raw("acme"), raw(" Acme ")];
        let err = validate_catalog(&catalog).expect_err("both normalize to 'acme'");
        assert!(err.contains("duplicate"), "{err}");
    }
}
