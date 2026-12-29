//! Self-update: release manifest -> verified download -> detached swap -> health.
//!
//! The unit of update is the WHOLE application directory, never a lone binary:
//!
//! | platform | unit |
//! |---|---|
//! | macOS   | `Close Agent.app` (a bundle directory) |
//! | Windows | the portable directory (`Close Agent.exe` + `close-cli\` + `python\`) |
//! | Linux   | the AppImage file |
//!
//! Contract, identical on every platform (only the generated helper differs):
//!
//! 1. read the `latest.json` ASSET of the newest release. A release without that
//!    asset is ignored — picking a binary by file date is exactly the bug this
//!    avoids (re-uploads change mtimes);
//! 2. compare semver; a build that is not strictly older is left alone;
//! 3. download the asset for THIS platform and verify size + sha256;
//! 4. extract it into a staging directory **on the same volume as the install**
//!    (a cross-volume `rename` is a copy, i.e. not atomic and half-written on
//!    failure), refusing absolute paths, `..`, symlinks and special files;
//! 5. hand the swap to a DETACHED helper that waits for this process to exit,
//!    probes writability, renames the old tree to `*.backup-<oldver>`, moves the
//!    new one in, fixes permissions/quarantine and relaunches;
//! 6. the new build writes `<data>/update/boot-ok-<version>`; the helper waits
//!    for it and, on timeout, restores the backup and relaunches the old build;
//! 7. a version that failed [`MAX_FAILURES`] times is blocked. The marker is
//!    `<data>/update/failed-<version>`, appended once per failure.
//!
//! User data is NEVER part of this: the config/keys live in
//! [`crate::paths::config_root`], the sessions/ledger/`runtime.json` in
//! [`crate::paths::data_root`]. Only the install directory is replaced.
//!
//! Everything network-shaped goes through [`Transport`], so tests never touch
//! the real network.

use std::collections::BTreeMap;

use std::io::Read;

use std::path::{Path, PathBuf};

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The asset name every release must carry.
pub const MANIFEST_ASSET: &str = "latest.json";

/// The authoritative release repository (owner/name). Mirrors
/// docs/release-format.toml [repo] and the release workflow; `close settings
/// set update-source` accepts this value directly.
pub const DEFAULT_UPDATE_REPO: &str = "dhs98800-droid/close-agent-releases";

/// The direct manifest URL of the authoritative release repository.
pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json";

/// How many failed installs block a version for good.
pub const MAX_FAILURES: u32 = 2;

/// After a rollback the same version is not retried before this window.
pub const RETRY_COOLDOWN_SECS: u64 = 6 * 3600;

/// How long the helper waits for the new build's boot marker.
pub const BOOT_MARKER_TIMEOUT_SECS: u64 = 30;

/// An `install.lock` older than this is left over from a crash, not a live
/// install (the real install takes seconds once the download is done).
pub const INSTALL_LOCK_STALE_SECS: u64 = 600;

/// Default check interval, in hours.
pub const DEFAULT_CHECK_HOURS: u64 = 6;

/// First check after launch.
pub const FIRST_CHECK_DELAY_SECS: u64 = 10;

/// Zip entry limits. A "release" that expands past this is not a release.
pub const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;

pub const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub const MAX_ENTRIES: usize = 80_000;

// ---------------------------------------------------------------------------
// errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("automatic updates are not configured (set [update] repo or url)")]
    NotConfigured,
    #[error("manifest is invalid: {0}")]
    Manifest(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("sha256 mismatch: manifest says {expected}, the download is {got}")]
    Sha256 { expected: String, got: String },
    #[error("size mismatch: manifest says {expected} bytes, the download is {got}")]
    Size { expected: u64, got: u64 },
    #[error("signature check failed: {0}")]
    Signature(String),
    #[error("unsafe archive: {0}")]
    Zip(String),
    #[error("version {0} is blocked after {1} failed installs")]
    Blacklisted(String, u32),
    #[error("the install location is not writable: {0}")]
    NotWritable(String),
    #[error("staging must live on the same volume as the install directory")]
    CrossVolume,
    #[error("this platform has no update asset ({0})")]
    Unsupported(String),
    #[error("{0}")]
    NotAnInstallTree(String),
    #[error("no verified package is staged yet")]
    NotStaged,
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, UpdateError>;

// ---------------------------------------------------------------------------
// config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    /// v3.0.6: ON by default. An installed build looks for a newer release by
    /// itself; a source still has to be named (`repo` or `url`), and until it
    /// is, `is_usable()` is false and the check is a no-op — no network, no
    /// error, nothing to notice.
    ///
    /// `serde(default = "default_true")`, not `serde(default)`: a `[update]`
    /// table that names a source but omits `enabled` must inherit the ON
    /// default, otherwise the field default (bool::default() == false) would
    /// silently turn the feature off for everyone who upgraded with an
    /// existing `[update]` block.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `owner/name` of the GitHub repository whose releases carry `latest.json`.
    #[serde(default)]
    pub repo: String,
    /// Direct URL of a `latest.json` (wins over `repo`: a mirror, an intranet).
    #[serde(default)]
    pub url: String,
    /// Check interval in hours; 0 means the default.
    #[serde(default)]
    pub check_hours: u64,
}

/// Where `latest.json` comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestSource {
    /// The GitHub API endpoint for the newest release (an asset is then picked).
    GitHub(String),
    /// The manifest itself.
    Direct(String),
}

// ---------------------------------------------------------------------------
// semver
// ---------------------------------------------------------------------------

/// A parsed `MAJOR.MINOR.PATCH[-pre]` version. Build metadata is ignored, as
/// the spec says it carries no precedence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<String>,
}

// ---------------------------------------------------------------------------
// manifest
// ---------------------------------------------------------------------------

/// One downloadable asset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub url: String,
    /// Required. Lower-case or upper-case hex, 64 chars.
    #[serde(default)]
    pub sha256: String,
    /// Bytes. 0 means "not stated"; the download is then only hash-checked.
    #[serde(default)]
    pub size: u64,
    /// `app-bundle-zip` | `portable-zip` | `appimage` | `executable`.
    #[serde(default)]
    pub kind: String,
}

/// What the manifest is allowed to contain, per kind.
///
/// v5.0.0: `executable` is a single self-contained CLI executable (the Linux
/// and Windows command-line builds). Platform keys are no longer restricted to
/// a fixed list: an OS-family key (`linux`, `windows`, `macos`) or a generic
/// key (`generic`, `portable`, `any`, `all`) lets an uncommon platform update
/// from the same manifest.
pub const KINDS: [&str; 4] = ["app-bundle-zip", "portable-zip", "appimage", "executable"];

/// The release manifest (`latest.json`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub notes_url: String,
    #[serde(default)]
    pub platforms: BTreeMap<String, Asset>,
    /// Optional detached-style ed25519 signature (hex) over the canonical form
    /// of this document without this field. See [`Manifest::canonical`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

// ---------------------------------------------------------------------------
// settings (one implementation, three surfaces)
// ---------------------------------------------------------------------------

/// The settings keys this module owns. One list, so `close settings set`, the
/// GUI pane and `POST /api/settings` cannot drift apart about spelling.
pub const SETTING_KEYS: [&str; 4] = [
    "auto-update",
    "update-check-hours",
    "update-source",
    "update-pubkey",
];

/// What an update package looks like on this platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackageKind {
    AppBundleZip,
    PortableZip,
    AppImage,
    /// v5.0.0: one self-contained CLI executable (Linux / Windows command-line build).
    Executable,
}

// ---------------------------------------------------------------------------
// paths
// ---------------------------------------------------------------------------

/// `<data>/update` — every file this module writes, except the staged tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePaths {
    pub root: PathBuf,
}

// ---------------------------------------------------------------------------
// failure ledger (blacklist)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailureRecord {
    pub version: String,
    /// How many times an install of this version failed.
    pub count: u32,
    /// Unix seconds of the last failure; 0 means "the helper could not read a
    /// clock", which is treated as *recent* on purpose.
    pub at: u64,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// state machine (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateState {
    Idle,
    Checking,
    Available,
    Downloading,
    Verifying,
    Staging,
    Installing,
    Relaunching,
    Healthy,
    RolledBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateEvent {
    StartCheck,
    NoUpdate,
    Found,
    StartDownload,
    DownloadOk,
    DownloadFailed,
    VerifyOk,
    VerifyFailed,
    Staged,
    StageFailed,
    StartInstall,
    HelperStarted,
    InstallFailed,
    BootOk,
    BootTimeout,
    Dismiss,
}

/// What the helper must do once the new build's health is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Keep,
    RestoreBackup,
    RestoreBackupAndBlock,
}

// ---------------------------------------------------------------------------
// writability + volume
// ---------------------------------------------------------------------------

/// A live marker that one install is in flight. Two windows (or the CLI and the
/// window) must not swap the same tree twice.
#[derive(Debug)]
pub struct InstallLock {
    path: PathBuf,
}

// ---------------------------------------------------------------------------
// zip (strict reader, no third-party crate)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ZipEntry {
    name: String,
    method: u16,
    comp_size: u64,
    uncomp_size: u64,
    local_off: u64,
    mode: u32,
}

#[derive(Debug, Default)]
pub struct Extracted {
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
}

// ---------------------------------------------------------------------------
// transport
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Fetched {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

/// Everything that talks to the network. Tests implement this, so no test ever
/// opens a socket.
pub trait Transport: Send + Sync {
    fn fetch(&self, url: &str, etag: Option<&str>) -> Result<Fetched>;
    /// Stream a body to `sink`; the sink returns `false` to abort the download.
    fn stream(&self, url: &str, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<()>;
}

/// Real HTTP (reqwest, blocking). Inside the app this always runs on a worker
/// thread — the webview never talks to the internet (its CSP forbids it).
pub struct HttpTransport {
    timeout: std::time::Duration,
}

// ---------------------------------------------------------------------------
// check / download
// ---------------------------------------------------------------------------

/// What the UI needs to offer.
#[derive(Debug, Clone, Serialize)]
pub struct Available {
    pub version: String,
    pub current: String,
    pub notes_url: String,
    pub manifests: BTreeMap<String, Asset>,
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    NotConfigured,
    UpToDate,
    /// The release has no `latest.json` (ignored on purpose) or no asset for
    /// this platform.
    NoManifest,
    Available,
}

pub struct UpdateClient {
    cfg: UpdateConfig,
    current: String,
    transport: Arc<dyn Transport>,
    keys: Vec<String>,
}

// ---------------------------------------------------------------------------
// install plan + helper scripts
// ---------------------------------------------------------------------------

/// Everything the detached helper needs. Absolute paths only.
#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub kind: PackageKind,
    /// Directory (bundle / portable dir) or file (AppImage) being replaced.
    pub install_root: PathBuf,
    /// The fully prepared new tree inside the staging directory.
    pub staged: PathBuf,
    pub version: String,
    pub old_version: String,
    pub pid: u32,
    pub log: PathBuf,
    pub boot_marker: PathBuf,
    pub failed_marker: PathBuf,
    /// Seconds the helper waits for the boot marker.
    pub boot_timeout: u64,
}

// ---------------------------------------------------------------------------
// service (the object the HTTP layer drives)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: UpdateState,
    pub current: String,
    pub available: Option<Available>,
    pub progress: Progress,
    pub error: Option<String>,
    pub checked_at: u64,
    /// The last check failed (logged only — the UI must not pop a dialog for
    /// a check failure; offline laptops are normal).
    pub check_error: Option<String>,
    pub staged: Option<PathBuf>,
    pub staged_version: Option<String>,
}

/// Drives check/download/install and exposes one snapshot for the UI. All the
/// policy lives in the pure functions above; this type only sequences them.
pub struct Service {
    inner: parking_lot::Mutex<Status>,
    paths: UpdatePaths,
    make_client: Box<dyn Fn() -> UpdateClient + Send + Sync>,
    /// Override for the install location. `None` = ask the OS where this
    /// executable lives. Tests set it so a staged tree lands in a tempdir.
    install_root: parking_lot::Mutex<Option<PathBuf>>,
    /// Set by `cancel_download`; the download sink stops on the next chunk.
    cancelled: std::sync::atomic::AtomicBool,
    /// Held from "plan the install" until the helper is spawned.
    lock: parking_lot::Mutex<Option<InstallLock>>,
}

mod install;
mod manifest;
mod service;
mod state;

pub use install::acquire_install_lock;
use install::apply_mode;
pub use install::cmd_quote;
pub use install::ensure_staging;
pub use install::extract_zip;
pub use install::helper_script;
use install::inflate;
pub use install::locate_staged;
pub use install::native_helper_is_cmd;
pub use install::now_secs;
use install::posix_launch;
use install::probe_name;
pub use install::probe_writable;
use install::rd16;
use install::rd32;
pub use install::safe_entry_path;
pub use install::same_volume;
pub use install::script_cmd;
pub use install::script_sh;
pub use install::sh_quote;
pub use install::spawn_helper;
pub use install::staging_root;
pub use install::startup_scan;
use install::volume_id;
pub use install::write_boot_marker;
use install::zip_entries;
use manifest::default_true;
use manifest::from_hex;
pub use manifest::is_newer;
pub use manifest::native_kind;
use manifest::numeric;
pub use manifest::to_hex;
pub use manifest::trusted_key_summary;
pub use manifest::trusted_keys;
pub use manifest::trusted_keys_path;
pub use manifest::verify_ed25519;
pub use service::apply_setting;
pub use service::is_setting_key;
pub use state::app_bundle_ancestor;
pub use state::clear_failure;
pub use state::current_install_root;
pub use state::install_root_for;
pub use state::is_blacklisted;
pub use state::parse_failure_log;
pub use state::{platform_key, resolve_platform_key};
pub use state::platform_label;
pub use state::read_failure;
pub use state::record_failure;
pub use state::recovery_after_health;
pub use state::should_auto_install;
pub use state::transition;

#[cfg(test)]
mod tests;
