//! Portable sandbox-provider stub for targets that are neither Unix nor
//! Windows (for example wasm32-unknown-unknown or bare unknown-unknown).
//!
//! The real provider seam in `sandbox_provider.rs` selects OS confinement
//! runners (bubblewrap, Landlock, the macOS profile runner, Windows ACL).
//! Targets outside `any(unix, windows)` have none of those mechanisms, so this
//! module exposes the same public API and fails closed instead of breaking the
//! build: `host_kernel_available()` is false, `describe_backend()` is `None`,
//! and `confine_argv()` returns `SandboxError::Unavailable`. Portable helpers
//! (attribution, classification, root validation, argv profile text) keep
//! their normal behaviour so shared code compiles and reports an honest
//! "policy-only" capability.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::sandbox::{Policy, SandboxMode};

/// Every built-in confinement runner identity a provider can select.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RunnerKind {
    Bwrap,
    Landlock,
    Seatbelt,
    WindowsAcl,
    /// An operator-supplied runner (full enforcement asserted, no probe).
    Configured,
}

impl RunnerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bwrap => "bwrap",
            Self::Landlock => "landlock",
            Self::Seatbelt => "seatbelt",
            Self::WindowsAcl => "windows-acl",
            Self::Configured => "configured",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "bwrap" => Some(Self::Bwrap),
            "landlock" => Some(Self::Landlock),
            "seatbelt" => Some(Self::Seatbelt),
            "windows-acl" => Some(Self::WindowsAcl),
            _ => None,
        }
    }
}

/// How completely the selected backend enforces the policy's file effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforcement {
    Full,
    Partial,
}

impl Enforcement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Partial => "partial",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "partial" => Some(Self::Partial),
            _ => None,
        }
    }
}

/// The platform family whose runner chain applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostPlatform {
    Macos,
    Linux,
    Windows,
    Other,
}

impl HostPlatform {
    /// On this stub target the host is never one of the three shipped
    /// desktop families.
    pub const fn current() -> Self {
        Self::Other
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Other => "other",
        }
    }
}

/// A selected runner plus its enforcement completeness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectedRunner {
    pub runner: RunnerKind,
    pub enforcement: Enforcement,
}

/// Public description of the selected backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendDescription {
    pub runner: RunnerKind,
    pub enforcement: Enforcement,
}

/// Structured evidence that a runner failed before it executed the command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerFailureRule {
    pub allowed_exit_codes: Option<Vec<i32>>,
    pub fatal_signatures: Vec<String>,
    pub informational_lines: Vec<String>,
}

impl RunnerFailureRule {
    pub fn new(fatal_signatures: &[&str]) -> Self {
        Self {
            allowed_exit_codes: None,
            fatal_signatures: fatal_signatures.iter().map(|s| s.to_string()).collect(),
            informational_lines: Vec::new(),
        }
    }

    pub fn with_exit_codes(mut self, codes: &[i32]) -> Self {
        self.allowed_exit_codes = Some(codes.to_vec());
        self
    }

    pub fn with_informational(mut self, lines: &[&str]) -> Self {
        self.informational_lines = lines.iter().map(|s| s.to_string()).collect();
        self
    }
}

/// The first matching fatal runner stderr line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerFailureMatch {
    pub detail: String,
}

/// Fail-closed provider errors, carrying stable codes a caller can route on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxError {
    /// No backend is usable on this host for the requested confined mode.
    Unavailable {
        mode: SandboxMode,
        detail: Option<String>,
    },
    /// The provider could not prepare host state the confined process needs.
    PreparationFailed { detail: String },
    /// The host temp root lies inside the workspace (Windows ACL contract).
    InvalidTempRoot { detail: String },
    /// A workspace root or additional writable directory cannot be enforced.
    InvalidRoot { path: String, detail: String },
}

impl SandboxError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => "SANDBOX_UNAVAILABLE",
            Self::PreparationFailed { .. } => "SANDBOX_PREPARATION_FAILED",
            Self::InvalidTempRoot { .. } => "SANDBOX_INVALID_TEMP_ROOT",
            Self::InvalidRoot { .. } => "SANDBOX_INVALID_ROOT",
        }
    }
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable { mode, detail } => {
                write!(
                    f,
                    "sandbox mode \"{}\" is requested but no kernel sandbox backend exists on this target; refusing to run the command unconfined. Switch the sandbox to \"danger\" explicitly to opt out.",
                    mode.as_str()
                )?;
                if let Some(d) = detail {
                    write!(f, " Runner failure: {d}")?;
                }
                Ok(())
            }
            Self::PreparationFailed { detail } => write!(f, "sandbox preparation failed: {detail}"),
            Self::InvalidTempRoot { detail } => write!(f, "invalid sandbox temp root: {detail}"),
            Self::InvalidRoot { path, detail } => {
                write!(f, "Invalid sandbox writable root \"{path}\": {detail}")
            }
        }
    }
}

impl std::error::Error for SandboxError {}

/// What one confined execution is allowed to touch.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub runner_command: Vec<String>,
    pub runner_failure_signatures: Vec<String>,
    pub probe_timeout_ms: u64,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            runner_command: Vec::new(),
            runner_failure_signatures: Vec::new(),
            probe_timeout_ms: 5_000,
        }
    }
}

impl ProviderConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.runner_command.is_empty() && !self.runner_failure_signatures.is_empty() {
            return Err("sandbox: runnerFailureSignatures requires runnerCommand".into());
        }
        if !self.runner_command.is_empty() && self.runner_failure_signatures.is_empty() {
            return Err(
                "sandbox: runnerCommand requires at least one runnerFailureSignatures entry".into(),
            );
        }
        if self
            .runner_failure_signatures
            .iter()
            .any(|s| s.trim().is_empty() || s.contains(['\r', '\n']))
        {
            return Err(
                "sandbox: runnerFailureSignatures entries must be non-empty single-line strings"
                    .into(),
            );
        }
        if self.probe_timeout_ms == 0 {
            return Err("sandbox: probeTimeoutMs must be a positive finite number".into());
        }
        Ok(())
    }
}

/// Test hooks kept API-compatible with the real provider seam.
#[derive(Debug, Clone, Default)]
pub struct TestHooks {
    pub platform: Option<HostPlatform>,
    pub chain: Option<Vec<RunnerKind>>,
    pub probes: BTreeMap<RunnerKind, Option<Enforcement>>,
    pub configured_runner: Option<(Vec<String>, Vec<String>)>,
    pub windows_runner_args: Option<Vec<String>>,
    pub seatbelt_exec: Option<String>,
    pub landlock_abi: Option<i32>,
}

thread_local! {
    static TEST_HOOKS: std::cell::RefCell<Option<TestHooks>> =
        const { std::cell::RefCell::new(None) };
}

/// Install test hooks for the duration of `f`, restoring the previous hooks.
pub fn with_test_hooks<T>(hooks: TestHooks, f: impl FnOnce() -> T) -> T {
    let previous = TEST_HOOKS.with(|slot| slot.borrow_mut().replace(hooks));
    struct Restore(Option<TestHooks>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_HOOKS.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(previous);
    f()
}

fn hooks_snapshot() -> Option<TestHooks> {
    TEST_HOOKS.with(|slot| slot.borrow().clone())
}

pub(crate) fn hooked_landlock_abi() -> Option<i32> {
    let hooks = hooks_snapshot()?;
    if let Some(abi) = hooks.landlock_abi {
        return Some(abi);
    }
    hooks.probes.get(&RunnerKind::Landlock).map(|verdict| match verdict {
        Some(Enforcement::Full) => 3,
        Some(Enforcement::Partial) => 2,
        None => 0,
    })
}

/// The runner chain per platform (portable metadata; never probed here).
pub fn platform_chain(platform: HostPlatform) -> &'static [RunnerKind] {
    match platform {
        HostPlatform::Linux => &[RunnerKind::Bwrap, RunnerKind::Landlock],
        HostPlatform::Macos => &[RunnerKind::Seatbelt],
        HostPlatform::Windows => &[RunnerKind::WindowsAcl],
        HostPlatform::Other => &[],
    }
}

/// Enforcement completeness a rung claims when selected without a probe.
pub fn static_enforcement(runner: RunnerKind) -> Enforcement {
    match runner {
        RunnerKind::Bwrap | RunnerKind::Landlock | RunnerKind::Seatbelt | RunnerKind::Configured => {
            Enforcement::Full
        }
        RunnerKind::WindowsAcl => Enforcement::Partial,
    }
}

/// The denial dialect each runner's kernel speaks.
pub fn denial_signatures(runner: RunnerKind) -> Vec<String> {
    let list: &[&str] = match runner {
        RunnerKind::Bwrap => &["read-only file system"],
        RunnerKind::Landlock => &["permission denied"],
        RunnerKind::Seatbelt => &["operation not permitted"],
        RunnerKind::WindowsAcl => &[
            "access is denied",
            "access to the path",
            "permission denied",
            "operation not permitted",
        ],
        RunnerKind::Configured => &["read-only file system", "permission denied"],
    };
    list.iter().map(|s| s.to_string()).collect()
}

/// Runner-owned fatal diagnostics.
pub fn runner_failure_rules(runner: RunnerKind) -> Vec<RunnerFailureRule> {
    match runner {
        RunnerKind::Bwrap => vec![RunnerFailureRule::new(&["bwrap: "])],
        RunnerKind::Landlock => vec![RunnerFailureRule::new(&["landlock-run: "])
            .with_exit_codes(&[crate::sandbox_landlock::LAUNCHER_FAILURE_EXIT])
            .with_informational(&[crate::sandbox_landlock::PARTIAL_NOTICE])],
        RunnerKind::Seatbelt => vec![RunnerFailureRule::new(&["sandbox-exec: "])],
        RunnerKind::WindowsAcl => {
            vec![RunnerFailureRule::new(&["windows-acl-run: "])
                .with_exit_codes(&[crate::sandbox_windows::RUNNER_FAILURE_EXIT])]
        }
        RunnerKind::Configured => vec![RunnerFailureRule::new(&[])],
    }
}

/// Active provider configuration from the environment.
pub fn runtime_config() -> ProviderConfig {
    let mut cfg = ProviderConfig::default();
    if let Ok(runner) = std::env::var("CLOSE_SANDBOX_RUNNER") {
        let parts: Vec<String> = runner
            .split('\u{1f}')
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !parts.is_empty() {
            cfg.runner_command = parts;
            cfg.runner_failure_signatures = std::env::var("CLOSE_SANDBOX_RUNNER_FAILURES")
                .unwrap_or_default()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    if let Ok(ms) = std::env::var("CLOSE_SANDBOX_PROBE_TIMEOUT_MS") {
        if let Ok(v) = ms.trim().parse::<u64>() {
            cfg.probe_timeout_ms = v;
        }
    }
    cfg
}

fn effective_config() -> ProviderConfig {
    let mut cfg = runtime_config();
    if let Some(hooks) = hooks_snapshot() {
        if let Some((cmd, sigs)) = hooks.configured_runner {
            cfg.runner_command = cmd;
            cfg.runner_failure_signatures = sigs;
        }
    }
    cfg
}

pub fn validated_runtime_config() -> Result<ProviderConfig, SandboxError> {
    let cfg = effective_config();
    cfg.validate().map_err(|detail| SandboxError::PreparationFailed { detail })?;
    Ok(cfg)
}

/// No chain is usable on a non-Unix, non-Windows target.
pub fn select_from_chain(
    _chain: &[RunnerKind],
    _probe: impl FnMut(RunnerKind) -> Option<Enforcement>,
) -> Option<SelectedRunner> {
    None
}

pub fn select_backend(_cfg: &ProviderConfig) -> Option<SelectedRunner> {
    None
}

pub fn selected_backend() -> Option<SelectedRunner> {
    None
}

pub fn describe_backend() -> Option<BackendDescription> {
    None
}

pub fn host_kernel_available() -> bool {
    false
}

/// The wrapped argv a consumer spawns plus every fact needed to attribute
/// the result.
#[derive(Debug, Clone)]
pub struct ConfinedArgv {
    pub argv: Vec<String>,
    pub runner: RunnerKind,
    pub enforcement: Enforcement,
    pub denial_signatures: Vec<String>,
    pub runner_failure_rules: Vec<RunnerFailureRule>,
    pub landlock: Option<crate::sandbox_landlock::LandlockPlan>,
}

impl ConfinedArgv {
    pub fn runner_program(&self) -> &str {
        self.argv.first().map(String::as_str).unwrap_or("")
    }
}

/// Validate a workspace root or additional grant (portable logic).
pub fn validate_additional_root(path: &Path) -> Result<PathBuf, SandboxError> {
    let shown = path.display().to_string();
    if !path.is_absolute() {
        return Err(SandboxError::InvalidRoot {
            path: shown,
            detail: "expected an absolute path".into(),
        });
    }
    if path.to_string_lossy().contains('\0') {
        return Err(SandboxError::InvalidRoot {
            path: shown,
            detail: "path contains a NUL byte".into(),
        });
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| SandboxError::InvalidRoot {
        path: shown.clone(),
        detail: format!("cannot read the directory: {e}"),
    })?;
    if meta.file_type().is_symlink() {
        return Err(SandboxError::InvalidRoot {
            path: shown.clone(),
            detail: "symlinked grants are not supported; use the physical directory path".into(),
        });
    }
    if !meta.is_dir() {
        return Err(SandboxError::InvalidRoot {
            path: shown,
            detail: "expected an existing directory".into(),
        });
    }
    Ok(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// Canonical path of a root, keeping the spelling when the path is missing.
pub fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The workspace-owned writable roots: workspace plus explicit extra
/// directories, canonical and deduplicated. Empty under read-only.
pub fn workspace_writable_roots(policy: &Policy) -> Result<Vec<PathBuf>, SandboxError> {
    if policy.mode() != SandboxMode::Workspace {
        return Ok(Vec::new());
    }
    let mut roots = vec![canonical_path(policy.workspace())];
    for extra in policy.additional_writable_roots() {
        roots.push(validate_additional_root(extra)?);
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Writable roots for backends that add their temp areas.
pub fn writable_roots(policy: &Policy) -> Result<Vec<PathBuf>, SandboxError> {
    if policy.mode() != SandboxMode::Workspace {
        return Ok(Vec::new());
    }
    let mut roots = workspace_writable_roots(policy)?;
    roots.push(canonical_path(Path::new("/tmp")));
    roots.push(canonical_path(&std::env::temp_dir()));
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// bwrap profile arguments for one policy (portable text helper).
pub fn bwrap_profile_args(policy: &Policy) -> Vec<String> {
    let mut args = vec![
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--unshare-pid".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--die-with-parent".to_string(),
    ];
    if policy.mode() == SandboxMode::Workspace {
        args.push("--tmpfs".to_string());
        args.push("/tmp".to_string());
        if let Ok(roots) = workspace_writable_roots(policy) {
            for root in roots {
                let s = root.to_string_lossy().to_string();
                args.push("--bind".to_string());
                args.push(s.clone());
                args.push(s);
            }
        }
    }
    args
}

/// Fail closed: this target has no kernel confinement backend.
pub fn confine_argv(_argv: &[String], policy: &Policy) -> Result<ConfinedArgv, SandboxError> {
    Err(SandboxError::Unavailable {
        mode: policy.mode(),
        detail: Some("no kernel sandbox provider exists on this target".into()),
    })
}

/// Classify one settled process against structured runner-failure rules.
pub fn classify_runner_failure(
    exit_code: Option<i32>,
    stderr: &str,
    rules: &[RunnerFailureRule],
) -> Option<RunnerFailureMatch> {
    let code = exit_code?;
    if code == 0 {
        return None;
    }
    let lines: Vec<&str> = stderr.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    for rule in rules {
        if let Some(allowed) = &rule.allowed_exit_codes {
            if !allowed.contains(&code) {
                continue;
            }
        }
        let informational: Vec<String> = rule
            .informational_lines
            .iter()
            .map(|l| l.to_lowercase())
            .collect();
        let fatal: Vec<String> = rule
            .fatal_signatures
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_lowercase())
            .collect();
        for line in &lines {
            let lowered = line.to_lowercase();
            if informational.iter().any(|i| *i == lowered) {
                continue;
            }
            if fatal.iter().any(|sig| lowered.contains(sig)) {
                return Some(RunnerFailureMatch { detail: line.to_string() });
            }
        }
    }
    None
}

/// Match a non-zero exit against case-insensitive stderr signatures.
pub fn matches_denial_signature(
    exit_code: Option<i32>,
    stderr: &str,
    signatures: &[String],
) -> bool {
    let Some(code) = exit_code else { return false };
    if code == 0 {
        return false;
    }
    let lowered = stderr.to_lowercase();
    signatures
        .iter()
        .any(|sig| !sig.trim().is_empty() && lowered.contains(&sig.to_lowercase()))
}

/// A runner spawn failure: ENOENT/EACCES identifying argv[0] while the workdir
/// is usable.
pub fn is_runner_spawn_failure(error: &std::io::Error, runner_program: &str, workdir: &Path) -> bool {
    if runner_program.is_empty() {
        return false;
    }
    let usable = std::fs::metadata(workdir).map(|m| m.is_dir()).unwrap_or(false);
    if !usable {
        return false;
    }
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
    )
}

/// The refusal-attribution vocabulary surfaced to tools and the CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAttribution {
    Success,
    Denied { signature: String, detail: String },
    RunnerFailure { detail: String },
    CommandFailed { exit_code: i32 },
}

impl RunAttribution {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Denied { .. } => "denied",
            Self::RunnerFailure { .. } => "runner-failure",
            Self::CommandFailed { .. } => "command-failed",
        }
    }
}

/// Attribute one completed confined run.
pub fn attribute_run(
    exit_code: Option<i32>,
    stderr: &str,
    confined: &ConfinedArgv,
) -> RunAttribution {
    if let Some(code) = exit_code {
        if code == 0 {
            return RunAttribution::Success;
        }
    }
    if let Some(matched) =
        classify_runner_failure(exit_code, stderr, &confined.runner_failure_rules)
    {
        return RunAttribution::RunnerFailure { detail: matched.detail };
    }
    if let Some(code) = exit_code {
        let lowered = stderr.to_lowercase();
        if let Some(sig) = confined
            .denial_signatures
            .iter()
            .find(|s| !s.trim().is_empty() && lowered.contains(&s.to_lowercase()))
        {
            return RunAttribution::Denied {
                signature: sig.clone(),
                detail: format!("stderr matched the {} denial signature", confined.runner.as_str()),
            };
        }
        return RunAttribution::CommandFailed { exit_code: code };
    }
    RunAttribution::CommandFailed { exit_code: -1 }
}

/// One-line execution report.
pub fn format_report(confined: &ConfinedArgv, policy: &Policy) -> String {
    format!(
        "[sandbox] runner={} enforcement={} mode={} workspace={}",
        confined.runner.as_str(),
        confined.enforcement.as_str(),
        policy.mode().as_str(),
        policy.workspace().display()
    )
}
