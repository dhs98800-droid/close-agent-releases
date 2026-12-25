//! Profile / bundle / patch layered configuration and hot reload (HMR).
//!
//! Mirrors reference's boot composition (`docs/architecture.md` "Profiles and
//! bundles", `packages/boot/app-boot/src/profile.ts`, `packages/boot/hmr`):
//!
//! * **Profile** — `<config root>/profiles/<name>/profile.toml` lists the
//!   ordered `bundles` it stacks and its own patch file(s). Shipped profile
//!   templates (`default`, `desktop`, `cli`, `minimal`) are used when no
//!   profile directory exists; `CLOSE_PROFILE` selects another profile.
//! * **Bundle** — a directory `<config root>/bundles/<id>/bundle.toml` (or a
//!   built-in bundle) declaring one or more patch files and optional
//!   `platforms`. A bundle that is missing, retired, platform-unsupported or
//!   unreadable is skipped and reported, never fatal.
//! * **Patch** — a TOML file with a top-level `patch = [ ... ]` array (or
//!   `[[patch]]` tables). Entries target rows by `id` (and optional `name`
//!   assertion): `config` replaces a row's whole value (reference semantics),
//!   `merge` deep-merges a table, `disabled` toggles a row, `create` adds a
//!   new row, `remove` deletes one, and `insert` appends rows.
//!
//! Layer precedence (lowest → highest):
//!   1. built-in defaults (`Config::default()`)
//!   2. bundle layers in `profile.bundles` order
//!   3. the user's `config.toml` (each top-level section replaces its row)
//!   4. the profile's own patch file(s)
//!   5. the home patch `<config root>/close.patch.toml`
//!   6. overlay patches (`CLOSE_PATCH`, path-list separated)
//!
//! # Hot reload
//!
//! `ConfigHmr` polls every watched layer file (content hashed with blake3, so
//! mtime granularity cannot hide an edit) on a plain thread with std-only
//! filesystem calls — no platform-specific crate or feature. A change
//! recomposes and validates the configuration; success bumps the generation,
//! invalidates the parsed-config cache and notifies listeners (and service
//! plugin reconciliation); failure records the error and **keeps the last good
//! configuration** so a malformed edit cannot take the running app down.

use crate::config::Config;

use close_microkernel::events::EventKey;

use serde::{Deserialize, Serialize};

use std::collections::HashMap;

use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;

use std::sync::{Arc, OnceLock};

use std::time::{SystemTime, UNIX_EPOCH};

pub const PROFILES_DIR: &str = "profiles";

pub const PROFILE_MANIFEST: &str = "profile.toml";

pub const PROFILE_PATCH: &str = "close.patch.toml";

pub const HOME_PATCH: &str = "close.patch.toml";

pub const BUNDLES_DIR: &str = "bundles";

pub const BUNDLE_MANIFEST: &str = "bundle.toml";

pub const ENV_PROFILE: &str = "CLOSE_PROFILE";

pub const ENV_PATCH: &str = "CLOSE_PATCH";

pub const ENV_HMR_INTERVAL_MS: &str = "CLOSE_HMR_INTERVAL_MS";

pub const DEFAULT_PROFILE_NAME: &str = "default";

pub const DEFAULT_HMR_INTERVAL_MS: u64 = 750;

/// A shipped profile template (mirrors reference `PROFILE_TEMPLATES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProfileTemplate {
    pub name: &'static str,
    pub description: &'static str,
    pub bundles: &'static [&'static str],
}

/// Shipped profile templates auto-applied when no profile directory exists.
pub const PROFILE_TEMPLATES: &[ProfileTemplate] = &[
    ProfileTemplate {
        name: "default",
        description: "Close base services and user configuration",
        bundles: &["@close/base"],
    },
    ProfileTemplate {
        name: "desktop",
        description: "Desktop application composition",
        bundles: &["@close/base", "@close/desktop"],
    },
    ProfileTemplate {
        name: "cli",
        description: "Headless CLI composition",
        bundles: &["@close/base", "@close/cli"],
    },
    ProfileTemplate {
        name: "minimal",
        description: "Base services only",
        bundles: &["@close/base"],
    },
];

/// Bundle list used by profiles without an explicit template.
pub const DEFAULT_PROFILE_BUNDLES: &[&str] = &["@close/base"];

/// Bundles shipped for a person to switch on.
pub const OPTIONAL_BUNDLES: &[&str] = &["@close/network-strict", "@close/sandbox-readonly"];

/// Bundles earlier releases shipped and are no longer carried.
pub const RETIRED_BUNDLES: &[&str] = &[];

/// Plugin rows the profile manager refuses to remove (management-required).
pub const PROTECTED_PLUGINS: &[&str] = &[
    "@close/provider",
    "@close/tools",
    "@close/sandbox",
    "@close/mcp",
    "@close/storage",
    "@close/approval",
];

/// Bundles hidden from default selection lists (the shipped base templates).
pub const HIDDEN_BUNDLES: &[&str] = &["@close/base", "@close/desktop", "@close/cli"];

/// Errors from composition. A malformed profile or user/overlay patch fails
/// boot; bundle failures are recorded in `skipped_bundles` instead.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("profile '{name}' not found under {dir}")]
    ProfileNotFound { name: String, dir: String },
    #[error("profile manifest {path} is invalid: {reason}")]
    ProfileManifest { path: String, reason: String },
    #[error("patch file {path} is invalid: {reason}")]
    PatchFile { path: String, reason: String },
    #[error("patch file {path} is empty; write `patch = []` to disable it")]
    EmptyPatchFile { path: String },
    #[error("overlay patch {path} does not exist or cannot be read: {reason}")]
    Overlay { path: String, reason: String },
    #[error("configuration failed validation: {0}")]
    Validation(String),
    #[error("configuration serialization failed: {0}")]
    Serialize(String),
}

/// A patch file's `patch = "file"` / `patch = ["a", "b"]` declaration.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum PatchDecl {
    One(String),
    Many(Vec<String>),
}

/// `profile.toml` root.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ProfileFile {
    #[serde(default)]
    pub profile: ProfileMeta,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ProfileMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub bundles: Vec<String>,
    #[serde(default)]
    pub patch: Option<PatchDecl>,
}

/// `bundle.toml` root.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BundleFile {
    #[serde(default)]
    pub bundle: BundleMeta,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct BundleMeta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub patch: Option<PatchDecl>,
    /// Allowed host platforms: `macos`, `windows`, `linux` (plus aliases
    /// `darwin`, `win32`). Omitted permits every platform.
    #[serde(default)]
    pub platforms: Vec<String>,
}

/// One patch entry.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PatchEntry {
    #[serde(default)]
    pub id: String,
    /// Optional module/name assertion (reference: name-qualified override).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `"plugin"` or `"config"`; inferred when absent (name ⇒ plugin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Replace the row's whole value (reference replace semantics).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<toml::Value>,
    /// Deep-merge a table into the row's existing table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<toml::Value>,
    /// Create the row when the id is not present yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub create: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
    /// Append new rows (each entry's own fields define the row).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insert: Vec<PatchEntry>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct PatchFileDoc {
    #[serde(default)]
    patch: Vec<PatchEntry>,
}

/// One composed row (config section or plugin declaration).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub id: String,
    pub name: Option<String>,
    /// `"config"` or `"plugin"`.
    pub kind: String,
    pub disabled: bool,
    pub config: toml::Value,
    /// Layer that defined the row.
    pub origin: String,
    /// Layers that patched the row, in application order.
    #[serde(default)]
    pub patched_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedBundle {
    pub bundle: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerInfo {
    /// `"builtin-defaults"` | `"bundle"` | `"user-config"` | `"profile-patch"` | `"home-patch"` | `"overlay"`.
    pub kind: String,
    pub label: String,
    pub path: Option<String>,
    pub patches: usize,
}

/// Serializable composition summary (status panels and `close profile show`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompositionReport {
    pub profile: String,
    pub profile_dir: Option<String>,
    pub bundles: Vec<String>,
    pub skipped_bundles: Vec<SkippedBundle>,
    pub layers: Vec<LayerInfo>,
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
    pub watched_paths: Vec<String>,
    pub fingerprint: String,
    pub user_config_present: bool,
}

/// A complete composition: composed document plus its report.
#[derive(Debug, Clone)]
pub struct Composition {
    pub doc: toml::Table,
    pub report: CompositionReport,
    pub fingerprint: String,
    pub watched_paths: Vec<PathBuf>,
}

/// Result of toggling one profile plugin row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToggleOutcome {
    pub changed: bool,
    pub enabled: bool,
    pub reload: Option<ReloadEvent>,
}

// ===========================================================================
// Hot reload (HMR)
// ===========================================================================

/// Emitted on the profile event bus after every reload attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadEvent {
    pub ok: bool,
    pub generation: u64,
    pub reloads: u64,
    pub failures: u64,
    pub at_ms: u64,
    pub profile: String,
    pub bundles: Vec<String>,
    pub layer_count: usize,
    pub plugin_rows: usize,
    pub skipped_bundles: Vec<SkippedBundle>,
    pub error: Option<String>,
}

pub static CONFIG_RELOADED_EVENT: EventKey<ReloadEvent> = EventKey::new("config/reloaded");

pub static CONFIG_RELOAD_FAILED_EVENT: EventKey<ReloadEvent> =
    EventKey::new("config/reload-failed");

/// Status snapshot for CLI/GUI panels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HmrStatus {
    pub running: bool,
    pub generation: u64,
    pub reloads: u64,
    pub failures: u64,
    pub last_reload_ms: u64,
    pub last_error: Option<String>,
    pub watched_paths: Vec<String>,
    pub interval_ms: u64,
    pub profile: String,
    pub bundles: Vec<String>,
}

type ReloadListener = Arc<dyn Fn(&ReloadEvent) + Send + Sync>;

struct HmrInner {
    running: bool,
    generation: u64,
    reloads: u64,
    failures: u64,
    last_reload_ms: u64,
    last_error: Option<String>,
    watched: Vec<PathBuf>,
    interval_ms: u64,
    fingerprint: String,
    last_ok: Option<Composition>,
    listeners: HashMap<u64, ReloadListener>,
    next_listener: u64,
}

/// Polling configuration watcher and reload coordinator.
pub struct ConfigHmr {
    /// Test/tooling override for the configuration root; `None` uses
    /// `paths::config_root()`.
    root: Option<PathBuf>,
    inner: Mutex<HmrInner>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

mod bundles;
mod compose;
mod hmr;
mod plugins;

pub use bundles::active_profile_name;
use bundles::builtin_bundles;
pub use bundles::bundle_dir;
pub use bundles::default_bundle_patch_path;
pub use bundles::host_platform;
pub use bundles::is_retired_bundle;
pub use bundles::overlay_patch_paths;
use bundles::platform_allowed;
pub use bundles::profile_dir;
pub use bundles::template_for;
pub use bundles::user_layers_present;
use compose::apply_patch_list;
use compose::collect_dir_files;
pub use compose::compose_active_at;
pub use compose::compose_document_user;
pub use compose::compose_global;
use compose::compose_inner;
pub use compose::compose_with_root;
use compose::deep_merge;
pub use compose::default_watch_paths_for;
pub use compose::fingerprint_paths;
use compose::hash_bytes;
use compose::infer_kind;
use compose::is_comments_only;
use compose::now_ms;
use compose::parse_patch_list;
use compose::push_row;
use compose::read_user_patch;
use compose::row_from_entry;
pub use compose::user_config_fingerprint;
use compose::write_patch_file_atomic;
pub use hmr::event_bus;
pub use hmr::global_hmr;
pub use hmr::start_global_hmr;
pub use plugins::set_plugin_enabled_in;
pub use plugins::toggle_plugin_row;

#[cfg(test)]
mod tests;
