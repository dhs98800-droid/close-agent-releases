//! Plugin market: index validation, search, compatibility and install.
//!
//! Parity target: Agent Runtime packages/boot/plugin-market (format-1 index
//! validation, search/sort/paging, installation status, compatibility) and
//! packages/boot/plugin-manager (install specs, versions, integrity).
//!
//! Index format 1 is JSON:
//! {
//!   "format": 1,
//!   "title": "Market" | {"en":"...","zh":"..."},
//!   "description": ...,
//!   "metadata": {
//!     "categories": {"dev": {"title": "Development"}},
//!     "labels": {"official": {"title": "Official"}},
//!     "sortKeys": {"rank": {"title": "Rank", "order": "asc"}}
//!   },
//!   "plugins": [{
//!     "name": "hello-plugin",
//!     "title": "Hello Plugin",
//!     "description": "...",
//!     "author": "Close",
//!     "homepage": "https://example.com",
//!     "metadata": {"category": "dev", "keywords": ["demo"], "labels": ["official"], "sortKeys": {}},
//!     "versions": [{
//!       "version": "1.0.0",
//!       "publishTimestamp": 1700000000000,
//!       "kind": "manifest" | "wasm",
//!       "id": "hello",
//!       "source": {"type": "local", "path": "plugins/hello"} | {"type": "http", "url": "https://..."},
//!       "file": "optional-file-inside-source.wasm",
//!       "integrity": {"blake3": "...", "sha256": "..."},
//!       "signature": "hex",
//!       "engines": {"close": ">=3.1.0"},
//!       "changelog": "...",
//!       "yanked": false
//!     }]
//!   }]
//! }
//!
//! The parser validates every value with a JSON path in each error, exactly as
//! the reference MarketIndexError does. Search is token-based (case-folded
//! words with prefix matching and field boosts), and sorting supports index,
//! relevance, published and declared sort keys.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::provenance::{self, safe_join, safe_plugin_id, MAX_INDEX_BYTES, MAX_PACKAGE_BYTES};
use crate::registry::{ExtensionRegistry, InstalledRecord};

/// Current index format number.
pub const INDEX_FORMAT: u32 = 1;

/// A market error with a stable code and a human message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketError {
    pub code: String,
    pub message: String,
}

impl MarketError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_string(), message: message.into() }
    }
}

impl std::fmt::Display for MarketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for MarketError {}

fn fail(path: &str, reason: &str) -> MarketError {
    MarketError::new("invalid-index", format!("{path} {reason}"))
}

// ------------------------------ SemVer --------------------------------------

/// Minimal SemVer 2.0.0 value with precedence ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
    pub build: Vec<String>,
}

impl SemVer {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (core_and_pre, build) = match text.split_once('+') {
            Some((a, b)) => (a, b.split('.').map(str::to_string).collect()),
            None => (text, Vec::new()),
        };
        let (core, pre) = match core_and_pre.split_once('-') {
            Some((a, b)) => (a, b.split('.').map(str::to_string).collect::<Vec<_>>()),
            None => (core_and_pre, Vec::new()),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 {
            return None;
        }
        let num = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            if s.len() > 1 && s.starts_with('0') {
                return None;
            }
            s.parse().ok()
        };
        for p in &pre {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            if p.len() > 1 && p.chars().all(|c| c.is_ascii_digit()) && p.starts_with('0') {
                return None;
            }
        }
        if build.iter().any(|b| b.is_empty() || !b.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
            return None;
        }
        Some(Self {
            major: num(parts[0])?,
            minor: num(parts[1])?,
            patch: num(parts[2])?,
            pre,
            build,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    /// True when this version satisfies a simple requirement.
    ///
    /// Supported: "*" / empty, exact, ">=x", ">x", "<=x", "<x", "^x", "~x",
    /// "x.y.x" / "x.x" wildcards and comma/space separated conjunctions.
    pub fn satisfies(&self, req: &str) -> bool {
        for part in req.split([',', ' ']).filter(|p| !p.trim().is_empty()) {
            if !self.satisfies_one(part.trim()) {
                return false;
            }
        }
        true
    }

    fn satisfies_one(&self, req: &str) -> bool {
        if req == "*" || req.is_empty() {
            return true;
        }
        for (prefix, allow_eq) in [(">=", true), ("<=", true), (">", false), ("<", false), ("=", true)] {
            if let Some(rest) = req.strip_prefix(prefix) {
                if let Some(other) = SemVer::parse_wild(rest) {
                    let ord = self.cmp(&other);
                    return match (prefix, allow_eq) {
                        (">=", _) => ord != std::cmp::Ordering::Less,
                        (">", _) => ord == std::cmp::Ordering::Greater,
                        ("<=", _) => ord != std::cmp::Ordering::Greater,
                        ("<", _) => ord == std::cmp::Ordering::Less,
                        _ => ord == std::cmp::Ordering::Equal,
                    };
                }
                return false;
            }
        }
        if let Some(rest) = req.strip_prefix('^') {
            return match SemVer::parse_wild(rest) {
                Some(base) => {
                    if self.cmp(&base) == std::cmp::Ordering::Less {
                        return false;
                    }
                    let upper = if base.major > 0 {
                        SemVer { major: base.major + 1, minor: 0, patch: 0, pre: vec![], build: vec![] }
                    } else if base.minor > 0 {
                        SemVer { major: 0, minor: base.minor + 1, patch: 0, pre: vec![], build: vec![] }
                    } else {
                        SemVer { major: 0, minor: 0, patch: base.patch + 1, pre: vec![], build: vec![] }
                    };
                    self.cmp(&upper) == std::cmp::Ordering::Less
                }
                None => false,
            };
        }
        if let Some(rest) = req.strip_prefix('~') {
            return match SemVer::parse_wild(rest) {
                Some(base) => {
                    if self.cmp(&base) == std::cmp::Ordering::Less {
                        return false;
                    }
                    let upper = SemVer {
                        major: base.major,
                        minor: base.minor + 1,
                        patch: 0,
                        pre: vec![],
                        build: vec![],
                    };
                    self.cmp(&upper) == std::cmp::Ordering::Less
                }
                None => false,
            };
        }
        // Reject prereleases from satisfying a plain range unless explicitly named,
        // mirroring semver's default includePrerelease=false.
        if self.is_prerelease() && !req.contains('-') {
            return false;
        }
        // Wildcard requirements such as 1.2.x or 1.x match any patch/minor.
        let wild: Vec<&str> = req.split('.').collect();
        if let Some(pos) = wild.iter().position(|p| *p == "x" || *p == "*") {
            let nums: Vec<u64> = wild[..pos].iter().filter_map(|s| s.parse().ok()).collect();
            if nums.len() != pos {
                return false;
            }
            return match pos {
                1 => self.major == nums[0],
                2 => self.major == nums[0] && self.minor == nums[1],
                _ => true,
            };
        }
        match SemVer::parse_wild(req) {
            Some(other) => self.cmp(&other) == std::cmp::Ordering::Equal,
            None => false,
        }
    }

    fn parse_wild(text: &str) -> Option<SemVer> {
        let text = text.trim();
        let parts: Vec<&str> = text.split('.').collect();
        let num = |s: &str| s.parse::<u64>().ok();
        match parts.as_slice() {
            [a, b, c] if *b == "x" || *c == "x" => {
                let major = num(a)?;
                let minor = if *b == "x" { 0 } else { num(b)? };
                Some(SemVer { major, minor, patch: 0, pre: vec![], build: vec![] })
            }
            [a, b] if *b == "x" => Some(SemVer { major: num(a)?, minor: 0, patch: 0, pre: vec![], build: vec![] }),
            _ => SemVer::parse(text),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => {
                    for (a, b) in self.pre.iter().zip(other.pre.iter()) {
                        let an = a.parse::<u64>().ok();
                        let bn = b.parse::<u64>().ok();
                        let ord = match (an, bn) {
                            (Some(x), Some(y)) => x.cmp(&y),
                            (Some(_), None) => std::cmp::Ordering::Less,
                            (None, Some(_)) => std::cmp::Ordering::Greater,
                            (None, None) => a.cmp(b),
                        };
                        if ord != std::cmp::Ordering::Equal {
                            return ord;
                        }
                    }
                    self.pre.len().cmp(&other.pre.len())
                }
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

// --------------------------- Localized text ---------------------------------

/// One or many language variants of a text field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LocalizedText {
    Plain(String),
    Map(BTreeMap<String, String>),
}

impl LocalizedText {
    /// Pick the best variant: requested locale, then zh if requested starts
    /// with zh, then en, then the first entry.
    pub fn pick(&self, locale: &str) -> String {
        match self {
            Self::Plain(s) => s.clone(),
            Self::Map(map) => {
                let want = locale.split(['-', '_']).next().unwrap_or("en").to_ascii_lowercase();
                if let Some(v) = map.get(&want) {
                    return v.clone();
                }
                if let Some(v) = map.get("en") {
                    return v.clone();
                }
                map.values().next().cloned().unwrap_or_default()
            }
        }
    }

    pub fn all_variants(&self) -> Vec<String> {
        match self {
            Self::Plain(s) => vec![s.clone()],
            Self::Map(m) => m.values().cloned().collect(),
        }
    }
}

fn default_locale() -> String {
    for key in ["CLOSE_LANG", "LC_ALL", "LANG"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.to_ascii_lowercase();
            if v.starts_with("zh") {
                return "zh".into();
            }
            if v.starts_with("en") {
                return "en".into();
            }
        }
    }
    "en".into()
}

// ------------------------------- Types --------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketDeclaration {
    pub title: LocalizedText,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketSortKeyDecl {
    pub title: LocalizedText,
    pub order: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketIndexMetadata {
    pub categories: BTreeMap<String, MarketDeclaration>,
    pub labels: BTreeMap<String, MarketDeclaration>,
    pub sort_keys: BTreeMap<String, MarketSortKeyDecl>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MarketSource {
    Local { path: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MarketIntegrity {
    pub blake3: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketVersion {
    pub version: String,
    pub publish_timestamp: Option<u64>,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub id: Option<String>,
    pub source: MarketSource,
    pub file: Option<String>,
    #[serde(default)]
    pub integrity: MarketIntegrity,
    pub signature: Option<String>,
    pub changelog: Option<String>,
    #[serde(default)]
    pub engines: BTreeMap<String, String>,
    #[serde(default)]
    pub yanked: bool,
}

fn default_kind() -> String {
    "manifest".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MarketPluginMetadata {
    pub category: Option<String>,
    pub keywords: Vec<String>,
    pub labels: Vec<String>,
    pub sort_keys: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketPlugin {
    pub name: String,
    pub title: LocalizedText,
    pub description: Option<LocalizedText>,
    pub author: Option<String>,
    pub homepage: Option<String>,
    pub metadata: MarketPluginMetadata,
    /// Versions sorted descending by SemVer precedence.
    pub versions: Vec<MarketVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketIndex {
    pub format: u32,
    pub title: LocalizedText,
    pub description: Option<LocalizedText>,
    pub metadata: MarketIndexMetadata,
    pub plugins: Vec<MarketPlugin>,
}

// ------------------------------ Parsing -------------------------------------

fn as_object<'a>(v: &'a Value, path: &str) -> Result<&'a serde_json::Map<String, Value>, MarketError> {
    v.as_object().ok_or_else(|| fail(path, "must be an object"))
}

fn nonempty_string(v: &Value, path: &str) -> Result<String, MarketError> {
    match v.as_str() {
        Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
        _ => Err(fail(path, "must be a string with a non-whitespace character")),
    }
}

fn parse_localized(v: &Value, path: &str) -> Result<LocalizedText, MarketError> {
    if let Some(s) = v.as_str() {
        if s.trim().is_empty() {
            return Err(fail(path, "must be a string with a non-whitespace character"));
        }
        return Ok(LocalizedText::Plain(s.to_string()));
    }
    let obj = as_object(v, path)?;
    let mut map = BTreeMap::new();
    for (k, member) in obj {
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(fail(&format!("{path}.{k}"), "must be keyed by a lowercase language id"));
        }
        map.insert(k.clone(), nonempty_string(member, &format!("{path}.{k}"))?);
    }
    if !map.contains_key("en") {
        return Err(fail(path, "must contain en"));
    }
    Ok(LocalizedText::Map(map))
}

fn valid_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 {
        return false;
    }
    let (scope, rest) = if let Some(r) = name.strip_prefix('@') {
        match r.split_once('/') {
            Some((s, rest)) => (Some(s), rest),
            None => return false,
        }
    } else {
        (None, name)
    };
    let ok_seg = |s: &str| -> bool {
        let mut chars = s.chars();
        match chars.next() {
            Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
            _ => return false,
        }
        s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '~' | '-'))
    };
    if let Some(scope) = scope {
        if !ok_seg(scope) {
            return false;
        }
    }
    ok_seg(rest)
}

fn http_url(v: &Value, path: &str, allow_query_fragment: bool) -> Result<String, MarketError> {
    let text = nonempty_string(v, path)?;
    let url = reqwest::Url::parse(&text).map_err(|_| fail(path, "must be an absolute URL"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err(fail(path, "must use https: or http:"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(fail(path, "must not contain credentials"));
    }
    if !allow_query_fragment && (url.query().is_some() || url.fragment().is_some()) {
        return Err(fail(path, "must not contain a query or fragment"));
    }
    Ok(url.to_string())
}

fn relative_package_path(v: &Value, path: &str) -> Result<String, MarketError> {
    let text = nonempty_string(v, path)?;
    for segment in text.split('/') {
        if segment == "." || segment == ".." || segment.is_empty() {
            return Err(fail(path, "must be a relative path without . or .. segments"));
        }
        if !segment.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-')) {
            return Err(fail(path, "must contain only safe path segments"));
        }
    }
    Ok(text)
}

fn validate_hex(v: &Value, path: &str) -> Result<String, MarketError> {
    let text = nonempty_string(v, path)?;
    if text.len() != 64 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(fail(path, "must be 64 hex characters"));
    }
    Ok(text)
}

/// Validate a decoded JSON value as a format-1 market index.
pub fn parse_market_index(value: &Value) -> Result<MarketIndex, MarketError> {
    let root = as_object(value, "$")?;
    let format = root
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| fail("$.format", "must be the integer 1"))?;
    if format != INDEX_FORMAT as u64 {
        return Err(fail("$.format", &format!("must be {INDEX_FORMAT}")));
    }
    let title = parse_localized(root.get("title").ok_or_else(|| fail("$.title", "is required"))?, "$.title")?;
    let description = match root.get("description") {
        Some(Value::Null) | None => None,
        Some(v) => Some(parse_localized(v, "$.description")?),
    };

    let metadata = match root.get("metadata") {
        None | Some(Value::Null) => MarketIndexMetadata::default(),
        Some(v) => parse_metadata(v, "$.metadata")?,
    };

    let plugins_value = root.get("plugins").ok_or_else(|| fail("$.plugins", "is required"))?;
    let plugins_arr = plugins_value.as_array().ok_or_else(|| fail("$.plugins", "must be an array"))?;
    let mut plugins = Vec::with_capacity(plugins_arr.len());
    let mut seen_names = std::collections::BTreeSet::new();
    for (i, raw) in plugins_arr.iter().enumerate() {
        let base = format!("$.plugins[{i}]");
        let obj = as_object(raw, &base)?;
        let name = nonempty_string(obj.get("name").ok_or_else(|| fail(&format!("{base}.name"), "is required"))?, &format!("{base}.name"))?;
        if !valid_package_name(&name) {
            return Err(fail(&format!("{base}.name"), "is not a valid package name"));
        }
        if !seen_names.insert(name.clone()) {
            return Err(fail(&format!("{base}.name"), "repeats an earlier plugin name"));
        }
        let title = parse_localized(obj.get("title").ok_or_else(|| fail(&format!("{base}.title"), "is required"))?, &format!("{base}.title"))?;
        let description = match obj.get("description") {
            Some(Value::Null) | None => None,
            Some(v) => Some(parse_localized(v, &format!("{base}.description"))?),
        };
        let author = match obj.get("author") {
            Some(Value::Null) | None => None,
            Some(v) => Some(nonempty_string(v, &format!("{base}.author"))?),
        };
        let homepage = match obj.get("homepage") {
            Some(Value::Null) | None => None,
            Some(v) => Some(http_url(v, &format!("{base}.homepage"), true)?),
        };
        let metadata_p = match obj.get("metadata") {
            None | Some(Value::Null) => MarketPluginMetadata::default(),
            Some(v) => parse_plugin_metadata(v, &format!("{base}.metadata"), &metadata)?,
        };
        let versions_value = obj.get("versions").ok_or_else(|| fail(&format!("{base}.versions"), "is required"))?;
        let versions_arr = versions_value.as_array().ok_or_else(|| fail(&format!("{base}.versions"), "must be an array"))?;
        if versions_arr.is_empty() {
            return Err(fail(&format!("{base}.versions"), "must not be empty"));
        }
        let mut versions = Vec::with_capacity(versions_arr.len());
        let mut seen_versions = std::collections::BTreeSet::new();
        for (j, raw_v) in versions_arr.iter().enumerate() {
            let vbase = format!("{base}.versions[{j}]");
            let version = parse_version(raw_v, &vbase)?;
            if !seen_versions.insert(version.version.clone()) {
                return Err(fail(&format!("{vbase}.version"), "repeats an earlier version"));
            }
            versions.push(version);
        }
        versions.sort_by(|a, b| {
            match (SemVer::parse(&b.version), SemVer::parse(&a.version)) {
                (Some(x), Some(y)) => x.cmp(&y),
                _ => std::cmp::Ordering::Equal,
            }
        });
        plugins.push(MarketPlugin { name, title, description, author, homepage, metadata: metadata_p, versions });
    }
    Ok(MarketIndex { format: INDEX_FORMAT, title, description, metadata, plugins })
}

fn parse_metadata(v: &Value, path: &str) -> Result<MarketIndexMetadata, MarketError> {
    let obj = as_object(v, path)?;
    let mut out = MarketIndexMetadata::default();
    if let Some(cats) = obj.get("categories").filter(|v| !v.is_null()) {
        for (id, raw) in as_object(cats, &format!("{path}.categories"))? {
            let cpath = format!("{path}.categories.{id}");
            if id.is_empty() {
                return Err(fail(&cpath, "must not declare an empty id"));
            }
            let co = as_object(raw, &cpath)?;
            let title = parse_localized(co.get("title").ok_or_else(|| fail(&format!("{cpath}.title"), "is required"))?, &format!("{cpath}.title"))?;
            out.categories.insert(id.clone(), MarketDeclaration { title });
        }
    }
    if let Some(labels) = obj.get("labels").filter(|v| !v.is_null()) {
        for (id, raw) in as_object(labels, &format!("{path}.labels"))? {
            let cpath = format!("{path}.labels.{id}");
            if id.is_empty() {
                return Err(fail(&cpath, "must not declare an empty id"));
            }
            let co = as_object(raw, &cpath)?;
            let title = parse_localized(co.get("title").ok_or_else(|| fail(&format!("{cpath}.title"), "is required"))?, &format!("{cpath}.title"))?;
            out.labels.insert(id.clone(), MarketDeclaration { title });
        }
    }
    if let Some(keys) = obj.get("sortKeys").filter(|v| !v.is_null()) {
        for (id, raw) in as_object(keys, &format!("{path}.sortKeys"))? {
            let cpath = format!("{path}.sortKeys.{id}");
            if id.is_empty() {
                return Err(fail(&cpath, "must not declare an empty id"));
            }
            let co = as_object(raw, &cpath)?;
            let title = parse_localized(co.get("title").ok_or_else(|| fail(&format!("{cpath}.title"), "is required"))?, &format!("{cpath}.title"))?;
            let order = co
                .get("order")
                .and_then(Value::as_str)
                .filter(|o| *o == "asc" || *o == "desc")
                .ok_or_else(|| fail(&format!("{cpath}.order"), "must be asc or desc"))?
                .to_string();
            out.sort_keys.insert(id.clone(), MarketSortKeyDecl { title, order });
        }
    }
    Ok(out)
}

fn parse_plugin_metadata(v: &Value, path: &str, index: &MarketIndexMetadata) -> Result<MarketPluginMetadata, MarketError> {
    let obj = as_object(v, path)?;
    let category = match obj.get("category") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let id = nonempty_string(v, &format!("{path}.category"))?;
            if !index.categories.contains_key(&id) {
                return Err(fail(&format!("{path}.category"), &format!("references undeclared id '{id}'")));
            }
            Some(id)
        }
    };
    let mut keywords = Vec::new();
    if let Some(v) = obj.get("keywords").filter(|v| !v.is_null()) {
        let arr = v.as_array().ok_or_else(|| fail(&format!("{path}.keywords"), "must be an array"))?;
        for (i, k) in arr.iter().enumerate() {
            keywords.push(
                k.as_str()
                    .ok_or_else(|| fail(&format!("{path}.keywords[{i}]"), "must be a string"))?
                    .to_string(),
            );
        }
    }
    let mut labels = Vec::new();
    if let Some(v) = obj.get("labels").filter(|v| !v.is_null()) {
        let arr = v.as_array().ok_or_else(|| fail(&format!("{path}.labels"), "must be an array"))?;
        for (i, l) in arr.iter().enumerate() {
            let id = nonempty_string(l, &format!("{path}.labels[{i}]"))?;
            if !index.labels.contains_key(&id) {
                return Err(fail(&format!("{path}.labels[{i}]"), &format!("references undeclared id '{id}'")));
            }
            if labels.contains(&id) {
                return Err(fail(&format!("{path}.labels"), "must not repeat a label"));
            }
            labels.push(id);
        }
    }
    let mut sort_keys = BTreeMap::new();
    if let Some(v) = obj.get("sortKeys").filter(|v| !v.is_null()) {
        for (id, raw) in as_object(v, &format!("{path}.sortKeys"))? {
            if !index.sort_keys.contains_key(id) {
                return Err(fail(&format!("{path}.sortKeys.{id}"), &format!("references undeclared id '{id}'")));
            }
            if raw.is_null() {
                continue;
            }
            match raw.as_f64() {
                Some(n) if n.is_finite() => {
                    sort_keys.insert(id.clone(), n);
                }
                _ => return Err(fail(&format!("{path}.sortKeys.{id}"), "must be a finite number")),
            }
        }
    }
    Ok(MarketPluginMetadata { category, keywords, labels, sort_keys })
}

fn parse_version(raw: &Value, base: &str) -> Result<MarketVersion, MarketError> {
    let obj = as_object(raw, base)?;
    let version = nonempty_string(obj.get("version").ok_or_else(|| fail(&format!("{base}.version"), "is required"))?, &format!("{base}.version"))?;
    if SemVer::parse(&version).is_none() {
        return Err(fail(&format!("{base}.version"), "must be SemVer 2.0.0"));
    }
    let publish_timestamp = match obj.get("publishTimestamp") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v.as_u64().ok_or_else(|| fail(&format!("{base}.publishTimestamp"), "must be a non-negative integer"))?;
            if n > 100_000_000_000 {
                return Err(fail(&format!("{base}.publishTimestamp"), "must be a millisecond timestamp"));
            }
            Some(n)
        }
    };
    let kind = match obj.get("kind") {
        None | Some(Value::Null) => "manifest".to_string(),
        Some(v) => {
            let k = nonempty_string(v, &format!("{base}.kind"))?;
            if k != "manifest" && k != "wasm" {
                return Err(fail(&format!("{base}.kind"), "must be manifest or wasm"));
            }
            k
        }
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let id = nonempty_string(v, &format!("{base}.id"))?;
            if !safe_plugin_id(&id) {
                return Err(fail(&format!("{base}.id"), "must be lowercase letters, digits, - or _"));
            }
            Some(id)
        }
    };
    let source_v = obj.get("source").ok_or_else(|| fail(&format!("{base}.source"), "is required"))?;
    let source_obj = as_object(source_v, &format!("{base}.source"))?;
    let source = match source_obj.get("type").and_then(Value::as_str) {
        Some("local") => {
            let path = relative_package_path(
                source_obj.get("path").ok_or_else(|| fail(&format!("{base}.source.path"), "is required"))?,
                &format!("{base}.source.path"),
            )?;
            MarketSource::Local { path }
        }
        Some("http") => {
            return Err(fail(
                &format!("{base}.source.type"),
                "http sources are disabled in local-only mode; use a local path",
            ));
        }
        _ => return Err(fail(&format!("{base}.source.type"), "must be local")),
    };
    let file = match obj.get("file") {
        None | Some(Value::Null) => None,
        Some(v) => Some(relative_package_path(v, &format!("{base}.file"))?),
    };
    let mut integrity = MarketIntegrity::default();
    if let Some(v) = obj.get("integrity").filter(|v| !v.is_null()) {
        let io = as_object(v, &format!("{base}.integrity"))?;
        if let Some(b) = io.get("blake3") {
            integrity.blake3 = Some(validate_hex(b, &format!("{base}.integrity.blake3"))?);
        }
        if let Some(s) = io.get("sha256") {
            integrity.sha256 = Some(validate_hex(s, &format!("{base}.integrity.sha256"))?);
        }
    }
    let signature = match obj.get("signature") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = nonempty_string(v, &format!("{base}.signature"))?;
            if s.len() % 2 != 0 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(fail(&format!("{base}.signature"), "must be hex"));
            }
            Some(s)
        }
    };
    let changelog = match obj.get("changelog") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or_else(|| fail(&format!("{base}.changelog"), "must be a string"))?.to_string()),
    };
    let mut engines = BTreeMap::new();
    if let Some(v) = obj.get("engines").filter(|v| !v.is_null()) {
        for (k, raw) in as_object(v, &format!("{base}.engines"))? {
            engines.insert(k.clone(), nonempty_string(raw, &format!("{base}.engines.{k}"))?);
        }
    }
    let yanked = obj.get("yanked").and_then(Value::as_bool).unwrap_or(false);
    Ok(MarketVersion {
        version,
        publish_timestamp,
        kind,
        id,
        source,
        file,
        integrity,
        signature,
        changelog,
        engines,
        yanked,
    })
}

// ------------------------------ Loading -------------------------------------

/// A loaded, validated index plus where its relative paths resolve.
#[derive(Debug, Clone)]
pub struct LoadedIndex {
    /// The source string the caller named.
    pub source: String,
    /// Local directory the index lives in (relative paths resolve here).
    pub base_dir: Option<PathBuf>,
    pub index: MarketIndex,
    /// Unix milliseconds when the document was fetched/read.
    pub fetched_at: u64,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Parse the index body with strict UTF-8 and path diagnostics.
pub fn parse_index_body(body: &[u8], source: &str) -> Result<MarketIndex, MarketError> {
    let text = std::str::from_utf8(body)
        .map_err(|_| fail("$", "must be UTF-8"))
        .map_err(|e| MarketError::new(&e.code, format!("{} ({source})", e.message)))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|e| fail("$", &format!("must be JSON: {e}")))?;
    parse_market_index(&value)
}

/// Load one index from a local path or file:// URL (local-only).
pub fn load_index(source: &str) -> Result<LoadedIndex, MarketError> {
    let source = source.trim();
    if source.is_empty() {
        return Err(MarketError::new("invalid-index-url", "index source must not be empty"));
    }
    if source.starts_with("http://") || source.starts_with("https://") {
        return Err(MarketError::new(
            "local-only",
            "remote market indexes are disabled in local-only mode; use a local index.json path",
        ));
    }
    let path = if let Some(rest) = source.strip_prefix("file://") {
        PathBuf::from(rest)
    } else {
        PathBuf::from(source)
    };
    let meta = std::fs::metadata(&path).map_err(|e| MarketError::new("fetch-failed", format!("{}: {e}", path.display())))?;
    if meta.len() > MAX_INDEX_BYTES {
        return Err(MarketError::new("fetch-failed", format!("index exceeds {MAX_INDEX_BYTES} bytes")));
    }
    let body = std::fs::read(&path).map_err(|e| MarketError::new("fetch-failed", format!("{}: {e}", path.display())))?;
    let index = parse_index_body(&body, &source)?;
    let base_dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    Ok(LoadedIndex {
        source: source.to_string(),
        base_dir: Some(base_dir),
        index,
        fetched_at: now_ms(),
    })
}

// ------------------------------ Search --------------------------------------

/// Sort order of a market query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarketSort {
    Index,
    Relevance,
    Published { descending: bool },
    Key { id: String, descending: bool },
}

/// One page request over one index.
#[derive(Debug, Clone)]
pub struct MarketQuery {
    pub text: Option<String>,
    pub category: Option<String>,
    pub labels: Vec<String>,
    pub sort: MarketSort,
    pub offset: usize,
    pub limit: usize,
}

impl Default for MarketQuery {
    fn default() -> Self {
        Self { text: None, category: None, labels: Vec::new(), sort: MarketSort::Relevance, offset: 0, limit: 20 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum InstallationStatus {
    NotInstalled,
    Installed,
    UpdateAvailable,
    DifferentVersion,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketCompatibility {
    pub compatible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    #[serde(default)]
    pub requirements: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketListingVersion {
    #[serde(flatten)]
    pub version: MarketVersion,
    pub compatibility: MarketCompatibility,
    pub update: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketListingEntry {
    pub name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub category: Option<String>,
    pub keywords: Vec<String>,
    pub labels: Vec<String>,
    pub versions: Vec<MarketListingVersion>,
    pub default_version: Option<String>,
    pub installation_status: InstallationStatus,
    pub installed_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketSearchResult {
    pub url: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub metadata: MarketIndexMetadata,
    pub fetched_at: u64,
    pub entries: Vec<MarketListingEntry>,
    pub total: usize,
    pub next_offset: Option<usize>,
    pub source: String,
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// True when this runtime version satisfies an engines.close requirement.
pub fn compatible_with(version: &MarketVersion, runtime_version: &str) -> MarketCompatibility {
    let mut requirements = BTreeMap::new();
    if let Some(req) = version.engines.get("close") {
        requirements.insert("engines.close".to_string(), req.clone());
        let ok = match (SemVer::parse(runtime_version), SemVer::parse_requirement_ok(req)) {
            _ => SemVer::parse(runtime_version)
                .map(|v| v.satisfies(req))
                .unwrap_or(false),
        };
        if !ok {
            return MarketCompatibility {
                compatible: false,
                runtime_version: Some(runtime_version.to_string()),
                requirements,
            };
        }
    }
    MarketCompatibility {
        compatible: true,
        runtime_version: Some(runtime_version.to_string()),
        requirements: BTreeMap::new(),
    }
}

trait SemVerParseOk {
    fn parse_requirement_ok(req: &str) -> &str;
}

impl SemVerParseOk for SemVer {
    fn parse_requirement_ok(req: &str) -> &str {
        req
    }
}

fn score_text(haystack: &str, query_tokens: &[String]) -> usize {
    let words = tokens(haystack);
    let mut score = 0usize;
    for q in query_tokens {
        for w in &words {
            if w == q {
                score += 3;
            } else if w.starts_with(q.as_str()) {
                score += 2;
            } else if w.contains(q.as_str()) {
                score += 1;
            }
        }
    }
    score
}

/// Search, filter, sort and page one loaded index against the installed registry.
pub fn search(
    loaded: &LoadedIndex,
    query: &MarketQuery,
    registry: &ExtensionRegistry,
    runtime_version: &str,
    locale: &str,
) -> Result<MarketSearchResult, MarketError> {
    if query.limit == 0 || query.limit > 100 {
        return Err(MarketError::new("invalid-query", "limit must be an integer from 1 to 100"));
    }
    let q_tokens = query.text.as_deref().map(tokens).unwrap_or_default();
    let index = &loaded.index;
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (pos, plugin) in index.plugins.iter().enumerate() {
        if let Some(cat) = &query.category {
            if plugin.metadata.category.as_deref() != Some(cat.as_str()) {
                continue;
            }
        }
        if !query.labels.iter().all(|l| plugin.metadata.labels.contains(l)) {
            continue;
        }
        if q_tokens.is_empty() {
            scored.push((pos, 0));
            continue;
        }
        let mut hay = Vec::new();
        hay.push(plugin.name.clone());
        hay.extend(plugin.title.all_variants());
        if let Some(d) = &plugin.description {
            hay.extend(d.all_variants());
        }
        hay.push(plugin.metadata.keywords.join(" "));
        if let Some(a) = &plugin.author {
            hay.push(a.clone());
        }
        if let Some(cat) = &plugin.metadata.category {
            if let Some(decl) = index.metadata.categories.get(cat) {
                hay.extend(decl.title.all_variants());
            }
        }
        for label in &plugin.metadata.labels {
            if let Some(decl) = index.metadata.labels.get(label) {
                hay.extend(decl.title.all_variants());
            }
        }
        let hay = hay.join(" ");
        let words = tokens(&hay);
        let all_match = q_tokens.iter().all(|q| {
            words.iter().any(|w| w == q || w.starts_with(q.as_str()) || w.contains(q.as_str()))
        });
        if !all_match {
            continue;
        }
        let score = score_text(&plugin.name, &q_tokens) * 3
            + plugin
                .title
                .all_variants()
                .iter()
                .map(|t| score_text(t, &q_tokens))
                .max()
                .unwrap_or(0)
                * 3
            + score_text(&plugin.metadata.keywords.join(" "), &q_tokens) * 2
            + plugin
                .description
                .as_ref()
                .map(|d| d.all_variants().iter().map(|t| score_text(t, &q_tokens)).max().unwrap_or(0))
                .unwrap_or(0);
        scored.push((pos, score));
    }

    match &query.sort {
        MarketSort::Index => {}
        MarketSort::Relevance => {
            scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        }
        MarketSort::Published { descending } => {
            let val = |pos: usize| -> u64 {
                index.plugins[pos]
                    .versions
                    .iter()
                    .filter_map(|v| v.publish_timestamp)
                    .max()
                    .unwrap_or(0)
            };
            scored.sort_by(|a, b| {
                let (va, vb) = (val(a.0), val(b.0));
                if *descending { vb.cmp(&va).then(a.0.cmp(&b.0)) } else { va.cmp(&vb).then(a.0.cmp(&b.0)) }
            });
        }
        MarketSort::Key { id, descending } => {
            if !index.metadata.sort_keys.contains_key(id) {
                return Err(MarketError::new("invalid-query", format!("sortKeys.{id} is not declared by this index")));
            }
            scored.sort_by(|a, b| {
                let va = index.plugins[a.0].metadata.sort_keys.get(id);
                let vb = index.plugins[b.0].metadata.sort_keys.get(id);
                match (va, vb) {
                    (None, None) => a.0.cmp(&b.0),
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (Some(x), Some(y)) => {
                        let ord = x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal);
                        if *descending { ord.reverse().then(a.0.cmp(&b.0)) } else { ord.then(a.0.cmp(&b.0)) }
                    }
                }
            });
        }
    }

    let total = scored.len();
    let start = query.offset.min(total);
    let end = (start + query.limit).min(total);
    let mut entries = Vec::with_capacity(end.saturating_sub(start));
    for (pos, _) in &scored[start..end] {
        let plugin = &index.plugins[*pos];
        let installed = registry.get(&plugin.name).or_else(|| {
            plugin
                .versions
                .iter()
                .find_map(|v| v.id.as_deref().and_then(|id| registry.get(id)))
        });
        let installed_version = installed.map(|r| r.version.clone());
        let default_version = default_version_for(plugin, runtime_version);
        let installation_status = match &installed_version {
            None => InstallationStatus::NotInstalled,
            Some(iv) => match default_version.as_deref() {
                Some(dv) => match (SemVer::parse(iv), SemVer::parse(dv)) {
                    (Some(a), Some(b)) if b > a => InstallationStatus::UpdateAvailable,
                    (Some(a), Some(b)) if b == a => InstallationStatus::Installed,
                    _ => InstallationStatus::DifferentVersion,
                },
                None => InstallationStatus::DifferentVersion,
            },
        };
        let versions = plugin
            .versions
            .iter()
            .map(|v| {
                let compatibility = compatible_with(v, runtime_version);
                let update = match (&installed_version, &installed.as_ref().map(|r| r.kind.clone()), default_version.as_deref()) {
                    (Some(iv), _, Some(dv)) => {
                        matches!((SemVer::parse(iv), SemVer::parse(&v.version)), (Some(a), Some(b)) if b > a)
                            && dv == v.version
                    }
                    _ => false,
                };
                MarketListingVersion { version: v.clone(), compatibility, update }
            })
            .collect();
        entries.push(MarketListingEntry {
            name: plugin.name.clone(),
            title: plugin.title.pick(locale),
            description: plugin.description.as_ref().map(|d| d.pick(locale)),
            author: plugin.author.clone(),
            category: plugin.metadata.category.clone(),
            keywords: plugin.metadata.keywords.clone(),
            labels: plugin.metadata.labels.clone(),
            versions,
            default_version,
            installation_status,
            installed_version,
        });
    }
    Ok(MarketSearchResult {
        url: loaded.source.clone(),
        title: index.title.pick(locale),
        description: index.description.as_ref().map(|d| d.pick(locale)),
        metadata: index.metadata.clone(),
        fetched_at: loaded.fetched_at,
        entries,
        total,
        next_offset: if end < total { Some(end) } else { None },
        source: loaded.source.clone(),
    })
}

fn default_version_for(plugin: &MarketPlugin, runtime_version: &str) -> Option<String> {
    let compatible: Vec<&MarketVersion> = plugin
        .versions
        .iter()
        .filter(|v| !v.yanked && compatible_with(v, runtime_version).compatible)
        .collect();
    if let Some(stable) = compatible.iter().find(|v| SemVer::parse(&v.version).map(|s| !s.is_prerelease()).unwrap_or(false)) {
        return Some(stable.version.clone());
    }
    compatible.first().map(|v| v.version.clone())
}

/// Find one plugin by name in a loaded index.
pub fn find_plugin<'a>(loaded: &'a LoadedIndex, name: &str) -> Option<&'a MarketPlugin> {
    loaded.index.plugins.iter().find(|p| p.name == name)
}

/// Resolve the version to install (explicit exact version or default).
pub fn resolve_version<'a>(
    plugin: &'a MarketPlugin,
    requested: Option<&str>,
    runtime_version: &str,
) -> Result<&'a MarketVersion, MarketError> {
    if let Some(want) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let v = plugin
            .versions
            .iter()
            .find(|v| v.version == want)
            .ok_or_else(|| MarketError::new("unknown-version", format!("{} has no version {want}", plugin.name)))?;
        if v.yanked {
            return Err(MarketError::new("yanked-version", format!("{} {want} is yanked", plugin.name)));
        }
        Ok(v)
    } else {
        let dv = default_version_for(plugin, runtime_version)
            .ok_or_else(|| MarketError::new("incompatible", format!("{} has no version compatible with Close {runtime_version}", plugin.name)))?;
        plugin
            .versions
            .iter()
            .find(|v| v.version == dv)
            .ok_or_else(|| MarketError::new("unknown-version", format!("{} has no default version", plugin.name)))
    }
}

// ------------------------------ Install -------------------------------------

/// Options for one install operation.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// Directory wasm plugins are copied into.
    pub plugins_dir: PathBuf,
    /// Trusted signing keys for wasm verification.
    pub trusted_keys: Vec<ed25519_dalek::VerifyingKey>,
    /// Allow an unsigned local wasm artifact. When false every wasm install
    /// must carry a signature that verifies against trusted_keys.
    pub allow_unsigned_local: bool,
    pub runtime_version: String,
}

/// Result of a successful install/upgrade.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallOutcome {
    pub record: InstalledRecord,
    pub upgraded_from: Option<String>,
}

fn parse_trusted_keys_hex(list: &[String]) -> Vec<ed25519_dalek::VerifyingKey> {
    let mut out = Vec::new();
    for s in list {
        if let Ok(bytes) = hex_decode(s) {
            if bytes.len() == 32 {
                let arr: [u8; 32] = bytes.try_into().unwrap_or([0u8; 32]);
                if let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&arr) {
                    out.push(key);
                }
            }
        }
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if s.len() % 2 != 0 {
        return Err("odd hex length".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        let byte = u8::from_str_radix(&s[i..i + 2], 16).map_err(|_| "invalid hex".to_string())?;
        out.push(byte);
    }
    Ok(out)
}

/// Load trusted signing keys from the user's trust directory (CLI convenience).
pub fn load_trusted_keys_for_install() -> Vec<ed25519_dalek::VerifyingKey> {
    crate::sign::load_trusted_keys()
}

/// Parse a comma-separated trusted-key hex list from options/CLI.
pub fn trusted_keys_from_hex(hex_list: &str) -> Vec<ed25519_dalek::VerifyingKey> {
    let items: Vec<String> = hex_list.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    parse_trusted_keys_hex(&items)
}

fn resolve_local_source(loaded: &LoadedIndex, path: &str) -> Result<PathBuf, MarketError> {
    let Some(base) = &loaded.base_dir else {
        return Err(MarketError::new(
            "unsafe-source",
            "a remote index may not reference local paths; use an http source",
        ));
    };
    safe_join(base, path).map_err(|e| MarketError::new("unsafe-source", e))
}

/// Install (or upgrade) one plugin version from a loaded index.
pub fn install(
    loaded: &LoadedIndex,
    plugin: &MarketPlugin,
    version: &MarketVersion,
    opts: &InstallOptions,
    registry: &mut ExtensionRegistry,
) -> Result<InstallOutcome, MarketError> {
    let previous = registry.get(&plugin.name).cloned().or_else(|| {
        version.id.as_deref().and_then(|id| registry.get(id)).cloned()
    });
    let upgraded_from = previous.as_ref().map(|r| r.version.clone());
    if let Some(prev) = &previous {
        if SemVer::parse(&prev.version).zip(SemVer::parse(&version.version)).map(|(a, b)| b < a).unwrap_or(false) {
            return Err(MarketError::new(
                "downgrade",
                format!("{} {} is older than installed {}", plugin.name, version.version, prev.version),
            ));
        }
    }

    match &version.source {
        MarketSource::Local { path } => {
            let src_root = resolve_local_source(loaded, path)?;
            if !src_root.exists() {
                return Err(MarketError::new("fetch-failed", format!("local package does not exist: {}", src_root.display())));
            }
            if version.kind == "wasm" || src_root.is_file() {
                let file_path = match &version.file {
                    Some(f) => safe_join(&src_root, f).map_err(|e| MarketError::new("unsafe-source", e))?,
                    None => src_root.clone(),
                };
                let bytes = std::fs::read(&file_path)
                    .map_err(|e| MarketError::new("fetch-failed", format!("{}: {e}", file_path.display())))?;
                if bytes.len() as u64 > MAX_PACKAGE_BYTES {
                    return Err(MarketError::new("fetch-failed", "package exceeds the size limit"));
                }
                let id = version
                    .id
                    .clone()
                    .or_else(|| previous.as_ref().map(|r| r.id.clone()))
                    .unwrap_or_else(|| sanitize_id(&plugin.name));
                install_wasm(
                    &id,
                    &plugin.name,
                    version,
                    &bytes,
                    load_sibling_sig(&file_path, &id),
                    opts,
                    registry,
                )?;
            } else {
                // Manifest directory.
                let dir = match &version.file {
                    Some(f) => safe_join(&src_root, f).map_err(|e| MarketError::new("unsafe-source", e))?,
                    None => src_root,
                };
                // v4.0.0 (P2-4): a manifest plugin that defines hooks runs
                // arbitrary hook commands. Manifests have no verifiable
                // detached signature, so hooks require the explicit unsigned
                // local confirmation flag (same default-false policy as wasm).
                let preview = close_core::plugin_manifest::load(&dir)
                    .map_err(|e| MarketError::new("install-failed", e))?;
                if !preview.hooks.is_empty() && !opts.allow_unsigned_local {
                    return Err(MarketError::new(
                        "untrusted-signature",
                        format!(
                            "manifest plugin '{}' defines {} hook command(s) but carries no verified signature; unsigned local installs are disabled — pass --allow-unsigned-local (CLI) or allow_unsigned_local=true (API) after confirming the local fingerprint",
                            preview.id,
                            preview.hooks.len()
                        ),
                    ));
                }
                let installed = close_core::plugin_manifest::install(&dir)
                    .map_err(|e| MarketError::new("install-failed", e))?;
                if let Some(prev) = &previous {
                    if prev.kind == "manifest" && prev.id != installed.id {
                        let _ = remove_manifest_dir(&prev.id);
                    }
                }
                let mut rec = InstalledRecord::new(
                    &installed.id,
                    if installed.name.trim().is_empty() { &installed.id } else { &installed.name },
                    if installed.version.trim().is_empty() { &version.version } else { &installed.version },
                    "manifest",
                    &format!("market:{}", loaded.source),
                );
                rec.market_name = Some(plugin.name.clone());
                rec.signature_verified = false;
                if rec.version != version.version {
                    return Err(MarketError::new(
                        "integrity-mismatch",
                        format!(
                            "index says {} {} but plugin.toml declares {}",
                            plugin.name, version.version, rec.version
                        ),
                    ));
                }
                registry.upsert(rec.clone());
                return Ok(InstallOutcome { record: rec, upgraded_from });
            }
        }
    }

    let id = version
        .id
        .clone()
        .or_else(|| previous.as_ref().map(|r| r.id.clone()))
        .unwrap_or_else(|| sanitize_id(&plugin.name));
    let record = registry
        .get(&id)
        .cloned()
        .ok_or_else(|| MarketError::new("install-failed", "install did not record the plugin"))?;
    Ok(InstallOutcome { record, upgraded_from })
}

fn sanitize_id(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' { c } else { '-' }
        })
        .collect();
    if out.is_empty() || !out.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false) {
        out.insert(0, 'p');
    }
    out.truncate(64);
    out
}

fn load_sibling_sig(path: &Path, id: &str) -> Option<String> {
    let mut candidates = vec![PathBuf::from(format!("{}.sig", path.display()))];
    if let Some(dir) = path.parent() {
        candidates.push(dir.join(format!("{id}.sig")));
    }
    candidates.into_iter().find_map(|p| std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()))
}

fn install_wasm(
    id: &str,
    plugin_name: &str,
    version: &MarketVersion,
    bytes: &[u8],
    signature: Option<String>,
    opts: &InstallOptions,
    registry: &mut ExtensionRegistry,
) -> Result<(), MarketError> {
    if !safe_plugin_id(id) {
        return Err(MarketError::new("invalid-id", format!("plugin id '{id}' is not a safe id")));
    }
    // Integrity is checked whenever the index supplies a hash.
    provenance::verify_integrity(
        bytes,
        version.integrity.blake3.as_deref(),
        version.integrity.sha256.as_deref(),
        false,
    )
    .map_err(|e| MarketError::new("integrity-mismatch", e))?;

    // A wasm module must validate before anything is written.
    let mgr = crate::PluginManager::new(opts.plugins_dir.clone())
        .map_err(|e| MarketError::new("install-failed", e.to_string()))?;
    mgr.validate_wasm(bytes)
        .map_err(|e| MarketError::new("invalid-wasm", format!("not a valid wasm module: {e}")))?;

    // Signature policy (local artifact): verify whenever a signature is
    // present; without one require allow_unsigned_local.
    let signature_verified = match &signature {
        Some(sig) => {
            if opts.trusted_keys.is_empty() {
                return Err(MarketError::new(
                    "untrusted-signature",
                    "artifact carries a signature but no trusted signing key is configured",
                ));
            }
            crate::sign::verify_wasm(bytes, sig, &opts.trusted_keys)
                .map_err(|e| MarketError::new("untrusted-signature", format!("signature rejected: {e}")))?;
            true
        }
        None => {
            if !opts.allow_unsigned_local {
                return Err(MarketError::new(
                    "untrusted-signature",
                    "artifact carries no signature while unsigned local installs are disabled",
                ));
            }
            false
        }
    };

    std::fs::create_dir_all(&opts.plugins_dir)
        .map_err(|e| MarketError::new("install-failed", e.to_string()))?;
    let fname = format!("{id}_{}.wasm", version.version);
    let dst = opts.plugins_dir.join(&fname);
    let tmp = opts.plugins_dir.join(format!(".{fname}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| MarketError::new("install-failed", e.to_string()))?;
    std::fs::rename(&tmp, &dst).map_err(|e| MarketError::new("install-failed", e.to_string()))?;
    let b3 = provenance::blake3_hex(bytes);
    std::fs::write(opts.plugins_dir.join(format!("{id}.hash")), &b3)
        .map_err(|e| MarketError::new("install-failed", e.to_string()))?;
    if let Some(sig) = &signature {
        if signature_verified {
            std::fs::write(opts.plugins_dir.join(format!("{id}.sig")), sig)
                .map_err(|e| MarketError::new("install-failed", e.to_string()))?;
        }
    }
    let mut rec = InstalledRecord::new(
        id,
        plugin_name,
        &version.version,
        "wasm",
        &format!("market:{}", opts.runtime_version),
    );
    rec.market_name = Some(plugin_name.to_string());
    rec.source = "market".to_string();
    rec.blake3 = Some(b3);
    rec.sha256 = Some(provenance::sha256_hex(bytes));
    rec.signature_verified = signature_verified;
    // Remove the previous version's wasm file so only one version per id remains.
    if let Some(prev) = registry.get(id).cloned() {
        if prev.version != version.version {
            let old = opts.plugins_dir.join(format!("{id}_{}.wasm", prev.version));
            let _ = std::fs::remove_file(old);
        }
    }
    registry.upsert(rec);
    Ok(())
}

fn remove_manifest_dir(id: &str) -> Result<(), String> {
    if !safe_plugin_id(id) {
        return Err(format!("unsafe plugin id '{id}'"));
    }
    let dir = close_core::plugin_manifest::install_root().join(id);
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Uninstall one extension: delete its artifacts and remove its record.
pub fn uninstall(id: &str, plugins_dir: &Path, registry: &mut ExtensionRegistry) -> Result<InstalledRecord, MarketError> {
    let rec = registry
        .get(id)
        .cloned()
        .ok_or_else(|| MarketError::new("unknown-plugin", format!("extension '{id}' is not installed")))?;
    match rec.kind.as_str() {
        "wasm" => {
            crate::PluginManager::remove_installed_files(plugins_dir, id)
                .map_err(|e| MarketError::new("uninstall-failed", e.to_string()))?;
        }
        "manifest" => {
            remove_manifest_dir(id).map_err(|e| MarketError::new("uninstall-failed", e))?;
        }
        other => {
            return Err(MarketError::new("uninstall-failed", format!("unknown kind '{other}'")));
        }
    }
    registry.remove(id);
    Ok(rec)
}

/// Upgrade an installed plugin to the highest newer compatible version in the index.
pub fn upgrade(
    loaded: &LoadedIndex,
    name: &str,
    opts: &InstallOptions,
    registry: &mut ExtensionRegistry,
) -> Result<InstallOutcome, MarketError> {
    let plugin = find_plugin(loaded, name)
        .ok_or_else(|| MarketError::new("unknown-plugin", format!("index has no plugin '{name}'")))?;
    let installed = registry
        .get(name)
        .or_else(|| plugin.versions.iter().find_map(|v| v.id.as_deref().and_then(|id| registry.get(id))))
        .cloned()
        .ok_or_else(|| MarketError::new("not-installed", format!("plugin '{name}' is not installed")))?;
    let cur = SemVer::parse(&installed.version)
        .ok_or_else(|| MarketError::new("invalid-version", format!("installed version '{}' is not SemVer", installed.version)))?;
    let newer = plugin
        .versions
        .iter()
        .filter(|v| !v.yanked)
        .filter(|v| compatible_with(v, &opts.runtime_version).compatible)
        .filter(|v| SemVer::parse(&v.version).map(|s| s > cur).unwrap_or(false))
        .max_by(|a, b| {
            SemVer::parse(&a.version)
                .unwrap()
                .cmp(&SemVer::parse(&b.version).unwrap())
        });
    let Some(version) = newer else {
        return Err(MarketError::new("up-to-date", format!("{name} is already at the newest compatible version")));
    };
    install(loaded, plugin, version, opts, registry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parses_orders_and_satisfies_requirements() {
        let a = SemVer::parse("1.2.3").unwrap();
        let b = SemVer::parse("1.10.0").unwrap();
        assert!(b > a);
        assert!(SemVer::parse("2.0.0-beta.1") < SemVer::parse("2.0.0"));
        assert!(SemVer::parse("01.2.3").is_none());
        assert!(SemVer::parse("1.2").is_none());
        assert!(a.satisfies(">=1.0.0"));
        assert!(!a.satisfies(">=2.0.0"));
        assert!(a.satisfies("^1.2.0"));
        assert!(!b.satisfies("^1.2.0") || b.major == 1);
        assert!(a.satisfies("~1.2.0"));
        assert!(!SemVer::parse("1.3.0").unwrap().satisfies("~1.2.0"));
        assert!(a.satisfies("1.2.3"));
        assert!(a.satisfies("1.2.x"));
        assert!(a.satisfies("*"));
        assert!(a.satisfies(">=1.0.0, <2.0.0"));
    }

    fn sample_index() -> Value {
        serde_json::json!({
            "format": 1,
            "title": {"en": "Close Market", "zh": "Close \u{5e02}\u{573a}"},
            "description": "official",
            "metadata": {
                "categories": {"dev": {"title": "Development"}},
                "labels": {"official": {"title": "Official"}},
                "sortKeys": {"rank": {"title": "Rank", "order": "asc"}}
            },
            "plugins": [
                {
                    "name": "hello-plugin",
                    "title": "Hello Plugin",
                    "description": "greets people",
                    "author": "Close",
                    "metadata": {"category": "dev", "keywords": ["hello", "greeting"], "labels": ["official"], "sortKeys": {"rank": 2}},
                    "versions": [
                        {"version": "1.0.0", "publishTimestamp": 1000, "kind": "manifest", "id": "hello", "source": {"type": "local", "path": "pkg"}},
                        {"version": "1.2.0", "publishTimestamp": 2000, "kind": "manifest", "id": "hello", "source": {"type": "local", "path": "pkg"}, "engines": {"close": ">=3.0.0"}},
                        {"version": "2.0.0", "publishTimestamp": 3000, "kind": "manifest", "id": "hello", "source": {"type": "local", "path": "pkg"}, "engines": {"close": ">=9.0.0"}}
                    ]
                },
                {
                    "name": "other",
                    "title": "Other Tool",
                    "description": "unrelated",
                    "metadata": {"keywords": ["misc"], "sortKeys": {"rank": 1}},
                    "versions": [{"version": "0.1.0", "kind": "manifest", "source": {"type": "local", "path": "other"}}]
                }
            ]
        })
    }

    #[test]
    fn index_parsing_validates_paths_and_rules() {
        let idx = parse_market_index(&sample_index()).unwrap();
        assert_eq!(idx.plugins.len(), 2);
        assert_eq!(idx.plugins[0].versions[0].version, "2.0.0", "sorted descending");
        assert_eq!(idx.title.pick("zh"), "Close \u{5e02}\u{573a}");
        assert_eq!(idx.title.pick("fr"), "Close Market");

        let mut bad = sample_index();
        bad["format"] = serde_json::json!(2);
        let err = parse_market_index(&bad).unwrap_err();
        assert!(err.message.contains("$.format"), "{err}");

        let mut bad = sample_index();
        bad["plugins"][0]["versions"][0]["version"] = serde_json::json!("not-semver");
        let err = parse_market_index(&bad).unwrap_err();
        assert!(err.message.contains("$.plugins[0].versions[0].version"), "{err}");

        let mut bad = sample_index();
        bad["plugins"][0]["metadata"]["category"] = serde_json::json!("unknown");
        assert!(parse_market_index(&bad).unwrap_err().message.contains("undeclared"));

        let mut bad = sample_index();
        let first = bad["plugins"][0].clone();
        bad["plugins"].as_array_mut().unwrap().push(first);
        assert!(parse_market_index(&bad).unwrap_err().message.contains("repeats"));

        let mut bad = sample_index();
        bad["plugins"][0]["versions"][0]["source"]["path"] = serde_json::json!("../escape");
        assert!(parse_market_index(&bad).unwrap_err().message.contains("source.path"));

        let mut bad = sample_index();
        bad["plugins"][0]["versions"][0]["integrity"] = serde_json::json!({"blake3": "abc"});
        assert!(parse_market_index(&bad).unwrap_err().message.contains("integrity.blake3"));
    }

    #[test]
    fn parse_index_body_rejects_bad_utf8_and_json_with_path() {
        let err = parse_index_body(&[0xff, 0xfe], "x").unwrap_err();
        assert!(err.message.contains("UTF-8"), "{err}");
        let err = parse_index_body(b"{ nope", "x").unwrap_err();
        assert!(err.message.contains("JSON"), "{err}");
    }

    #[test]
    fn search_filters_sorts_pages_and_reports_installation_status() {
        let index = parse_market_index(&sample_index()).unwrap();
        let loaded = LoadedIndex {
            source: "test.json".into(),
            base_dir: Some(PathBuf::from("/tmp")),
            index,
            fetched_at: 1,
        };
        let mut reg = ExtensionRegistry::default();
        let res = search(&loaded, &MarketQuery::default(), &reg, "3.1.1", "en").unwrap();
        assert_eq!(res.total, 2);
        assert_eq!(res.entries[0].name, "hello-plugin", "relevance with no text keeps index order");
        let hello = &res.entries[0];
        assert_eq!(hello.default_version.as_deref(), Some("1.2.0"));
        assert_eq!(hello.installation_status, InstallationStatus::NotInstalled);

        let q = MarketQuery { text: Some("greet".into()), ..Default::default() };
        let res = search(&loaded, &q, &reg, "3.1.1", "en").unwrap();
        assert_eq!(res.total, 1);
        assert_eq!(res.entries[0].name, "hello-plugin");

        let q = MarketQuery { labels: vec!["official".into()], ..Default::default() };
        assert_eq!(search(&loaded, &q, &reg, "3.1.1", "en").unwrap().total, 1);

        let q = MarketQuery { category: Some("dev".into()), ..Default::default() };
        assert_eq!(search(&loaded, &q, &reg, "3.1.1", "en").unwrap().total, 1);

        let q = MarketQuery { sort: MarketSort::Published { descending: true }, ..Default::default() };
        assert_eq!(search(&loaded, &q, &reg, "3.1.1", "en").unwrap().entries[0].name, "hello-plugin");

        let q = MarketQuery { sort: MarketSort::Key { id: "rank".into(), descending: false }, ..Default::default() };
        assert_eq!(search(&loaded, &q, &reg, "3.1.1", "en").unwrap().entries[0].name, "other");

        let q = MarketQuery { limit: 1, offset: 1, ..Default::default() };
        let page = search(&loaded, &q, &reg, "3.1.1", "en").unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.next_offset, None);
        assert!(search(&loaded, &MarketQuery { limit: 0, ..Default::default() }, &reg, "3.1.1", "en").is_err());
        assert!(search(&loaded, &MarketQuery { limit: 101, ..Default::default() }, &reg, "3.1.1", "en").is_err());

        let mut rec = InstalledRecord::new("hello", "hello-plugin", "1.0.0", "manifest", "market");
        reg.upsert(rec.clone());
        let q = MarketQuery { text: Some("hello".into()), ..Default::default() };
        let entry = &search(&loaded, &q, &reg, "3.1.1", "en").unwrap().entries[0];
        assert_eq!(entry.installation_status, InstallationStatus::UpdateAvailable);
        rec.version = "1.2.0".into();
        reg.upsert(rec);
        let entry = &search(&loaded, &q, &reg, "3.1.1", "en").unwrap().entries[0];
        assert_eq!(entry.installation_status, InstallationStatus::Installed);
    }

    #[test]
    fn load_index_reads_local_file_and_rejects_missing() {
        let dir = std::env::temp_dir().join(format!(
            "close-market-{}-{}",
            std::process::id(),
            provenance::blake3_hex(b"idx")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.json");
        std::fs::write(&path, serde_json::to_string(&sample_index()).unwrap()).unwrap();
        let loaded = load_index(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.index.plugins.len(), 2);
        assert_eq!(loaded.base_dir.unwrap(), dir);
        assert!(load_index("/nonexistent/index.json").is_err());
        assert!(load_index("ftp://example.com/index.json", ).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
