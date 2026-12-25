//! The process-sandbox provider seam (reference `sandbox` + `sandbox-local` parity).
//!
//! One place decides *which kernel backend confines a child process on this
//! host*, builds the wrapped argv, and reports the enforcement completeness
//! (`full` / `partial`) together with the stderr dialect that tells a real
//! denial apart from a runner that failed before the command ran.
//!
//! Platform chains mirror reference `packages/sandbox/sandbox-local/src/index.ts:179`:
//!
//!   * Linux   → `bwrap`, then `landlock`
//!   * macOS   → `seatbelt`
//!   * Windows → `windows-acl`
//!
//! Chain selection is BY PLATFORM first, probes second: a sole candidate is
//! selected without arbitration (its own refusal still fails closed at
//! execution time); a multi-rung chain is probed in preference order and the
//! first usable rung wins. No chain, or no usable rung → fail closed
//! (`SANDBOX_UNAVAILABLE`), never a silent unconfined passthrough.
//!
//! Tree neutrality: the OS-specific *mechanism* lives under cfg target
//! branches; the selection, argv-building and classification logic is portable
//! and unit-tested for every platform on every host, exactly like reference's
//! `internals.platform` test hook.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    /// The backend governs every file effect the mode promises.
    Full,
    /// An active backend or older kernel ABI governs only a subset; callers
    /// that require an absolute boundary must not treat it as full.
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
    /// The ONLY cfg that decides the host platform.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Self::Other
        }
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

/// Public description of the selected backend (no argv wrapped, no state
/// prepared, no probe started from `describe` itself when it is already known).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendDescription {
    pub runner: RunnerKind,
    pub enforcement: Enforcement,
}

/// Structured evidence that a runner failed before it executed the command.
///
/// reference `packages/sandbox/sandbox/src/index.ts:114`: a consumer applies
/// `allowed_exit_codes` when present, removes `informational_lines` by
/// case-insensitive exact line equality, then matches `fatal_signatures`
/// case-insensitively within each remaining stderr line.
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
                    "sandbox mode \"{}\" is requested but no sandbox backend is usable on this host;                      refusing to run the command unconfined. Install bubblewrap or run a Landlock-enforcing                      kernel (Linux), ensure sandbox-exec is usable (macOS), or ensure the ACL                      restricted-token runner can start (Windows) — otherwise switch the sandbox to                      \"danger\" explicitly.",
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

/// What one confined execution is allowed to touch, built from the per-call
/// `Policy` plus the operator configuration.
#[derive(Debug, Clone)]
pub struct ProviderConfig {
    /// Override the runner argv (bwrap-compatible profile arguments are
    /// appended). Non-empty asserts full enforcement and skips built-in
    /// selection and probing.
    pub runner_command: Vec<String>,
    /// Required non-empty when `runner_command` is set.
    pub runner_failure_signatures: Vec<String>,
    /// Positive timeout for each functional probe.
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
    /// Validate the operator runner pairing, mirroring reference sandbox-local:304.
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

/// Test hooks: exercise any platform's chain from any host, exactly like reference
/// `SandboxInternals` (packages/sandbox/sandbox-local/src/index.ts:135).
#[derive(Debug, Clone, Default)]
pub struct TestHooks {
    pub platform: Option<HostPlatform>,
    pub chain: Option<Vec<RunnerKind>>,
    /// Functional probe verdicts. Absence of a key falls back to the real probe.
    pub probes: BTreeMap<RunnerKind, Option<Enforcement>>,
    pub configured_runner: Option<(Vec<String>, Vec<String>)>,
    pub windows_runner_args: Option<Vec<String>>,
    pub seatbelt_exec: Option<String>,
    pub landlock_abi: Option<i32>,
}

thread_local! {
    static TEST_HOOKS: std::cell::RefCell<Option<TestHooks>> = const { std::cell::RefCell::new(None) };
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

/// Test hook: a simulated Landlock ABI, when installed. An injected probe
/// verdict for the Landlock rung also implies a representative ABI (3 for
/// full, 2 for partial) so argv building follows the same simulated verdict.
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

/// The runner chain per platform. Selection is BY PLATFORM first, probes
/// second (reference sandbox-local:179).
pub fn platform_chain(platform: HostPlatform) -> &'static [RunnerKind] {
    match platform {
        HostPlatform::Linux => &[RunnerKind::Bwrap, RunnerKind::Landlock],
        HostPlatform::Macos => &[RunnerKind::Seatbelt],
        HostPlatform::Windows => &[RunnerKind::WindowsAcl],
        HostPlatform::Other => &[],
    }
}

/// Enforcement completeness a rung claims when selected without a probe (a
/// chain of one). windows-acl stays partial for its documented hard-link,
/// unconfined-read, and AppContainer-ACL boundaries.
pub fn static_enforcement(runner: RunnerKind) -> Enforcement {
    match runner {
        RunnerKind::Bwrap | RunnerKind::Landlock | RunnerKind::Seatbelt | RunnerKind::Configured => {
            Enforcement::Full
        }
        RunnerKind::WindowsAcl => Enforcement::Partial,
    }
}

/// The denial dialect each runner's kernel speaks (case-insensitive stderr
/// substrings a denied file effect produces under it). Mirrors reference
/// `DENIAL_SIGNATURES` (sandbox-local/src/index.ts:226).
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

/// Runner-owned fatal diagnostics. Mirrors reference `RUNNER_FAILURE_RULES`
/// (sandbox-local/src/index.ts:252).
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

/// Active provider configuration: compiled defaults, overridable by
/// environment for operator tests. `CLOSE_SANDBOX_RUNNER` (JSON argv) +
/// `CLOSE_SANDBOX_RUNNER_FAILURES` (comma list) supply an operator runner.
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

/// Validated operator configuration — returns the fail-closed error when the
/// pairing is malformed instead of silently ignoring the runner.
pub fn validated_runtime_config() -> Result<ProviderConfig, SandboxError> {
    let cfg = effective_config();
    cfg.validate().map_err(|detail| SandboxError::PreparationFailed { detail })?;
    Ok(cfg)
}

// --------------------------------------------------------------- selection ---

/// Walk a chain: a sole candidate is selected without a probe; several
/// candidates are probed in order and the first usable one wins; none usable
/// (or an empty chain) → `None` (fail closed upstream).
pub fn select_from_chain(
    chain: &[RunnerKind],
    mut probe: impl FnMut(RunnerKind) -> Option<Enforcement>,
) -> Option<SelectedRunner> {
    let first = *chain.first()?;
    if chain.len() == 1 {
        return Some(SelectedRunner {
            runner: first,
            enforcement: static_enforcement(first),
        });
    }
    for runner in chain {
        if let Some(enforcement) = probe(*runner) {
            return Some(SelectedRunner { runner: *runner, enforcement });
        }
    }
    None
}

/// The functional probe for one rung. Hooks override the real probe.
fn probe_runner(runner: RunnerKind, timeout: Duration) -> Option<Enforcement> {
    if let Some(hooks) = hooks_snapshot() {
        if let Some(verdict) = hooks.probes.get(&runner) {
            return *verdict;
        }
        if runner == RunnerKind::Landlock {
            if let Some(abi) = hooks.landlock_abi {
                return crate::sandbox_landlock::enforcement_for_abi(abi);
            }
        }
    }
    match runner {
        RunnerKind::Bwrap => {
            if probe_bwrap(timeout) {
                Some(Enforcement::Full)
            } else {
                None
            }
        }
        RunnerKind::Landlock => {
            let abi = crate::sandbox_landlock::host_abi();
            crate::sandbox_landlock::enforcement_for_abi(abi)
        }
        RunnerKind::Seatbelt => {
            let exec = seatbelt_exec();
            if probe_seatbelt(&exec, timeout) {
                Some(Enforcement::Full)
            } else {
                None
            }
        }
        RunnerKind::WindowsAcl => {
            // The win32 chain is a sole candidate so the product never probes
            // for selection; the probe exists for override chains and honest
            // capability reporting.
            if windows_acl_probe(timeout) {
                Some(Enforcement::Partial)
            } else {
                None
            }
        }
        RunnerKind::Configured => Some(Enforcement::Full),
    }
}

fn active_platform() -> HostPlatform {
    hooks_snapshot()
        .and_then(|h| h.platform)
        .unwrap_or_else(HostPlatform::current)
}

fn active_chain() -> Vec<RunnerKind> {
    if let Some(hooks) = hooks_snapshot() {
        if let Some(chain) = hooks.chain {
            return chain;
        }
    }
    platform_chain(active_platform()).to_vec()
}

/// Resolve the runner for an execution, consulting the operator runner first,
/// then the platform chain. Returns `None` when nothing is usable.
pub fn select_backend(cfg: &ProviderConfig) -> Option<SelectedRunner> {
    if !cfg.runner_command.is_empty() {
        return Some(SelectedRunner {
            runner: RunnerKind::Configured,
            enforcement: Enforcement::Full,
        });
    }
    let timeout = Duration::from_millis(cfg.probe_timeout_ms.max(1));
    let chain = active_chain();
    select_from_chain(&chain, |runner| probe_runner(runner, timeout))
}

/// The selected backend for the current host, cached for the process lifetime
/// (one probe per rung). Test hooks bypass the cache.
pub fn selected_backend() -> Option<SelectedRunner> {
    let cfg = match validated_runtime_config() {
        Ok(c) => c,
        Err(_) => return None,
    };
    if hooks_snapshot().is_some() {
        return select_backend(&cfg);
    }
    static CACHE: OnceLock<Mutex<Option<(String, Option<SelectedRunner>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let key = format!(
        "{:?}|{:?}|{:?}",
        active_platform(),
        platform_chain(active_platform()),
        cfg.runner_command
    );
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_key, verdict)) = guard.as_ref() {
        if *cached_key == key {
            return *verdict;
        }
    }
    let verdict = select_backend(&cfg);
    *guard = Some((key, verdict));
    verdict
}

/// Describe the selected backend without wrapping argv or preparing host
/// state. Returns `None` for an operator-supplied runner or an unavailable
/// chain, matching reference `LocalSandboxProvider.describe` (sandbox-local:373).
pub fn describe_backend() -> Option<BackendDescription> {
    let cfg = validated_runtime_config().ok()?;
    if !cfg.runner_command.is_empty() {
        return None;
    }
    let selected = selected_backend()?;
    Some(BackendDescription {
        runner: selected.runner,
        enforcement: selected.enforcement,
    })
}

/// Honest availability check used by `capability()`: true only when a real
/// chain probe succeeds on this host.
pub fn host_kernel_available() -> bool {
    if hooks_snapshot().is_some() {
        return selected_backend().is_some();
    }
    let cfg = match validated_runtime_config() {
        Ok(c) => c,
        Err(_) => return false,
    };
    if !cfg.runner_command.is_empty() {
        return true;
    }
    let timeout = Duration::from_millis(cfg.probe_timeout_ms.max(1));
    let chain = platform_chain(HostPlatform::current());
    match chain {
        [] => false,
        [only] => probe_runner(*only, timeout).is_some(),
        many => many.iter().any(|r| probe_runner(*r, timeout).is_some()),
    }
}

// ------------------------------------------------------------------ probes ---

fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
}

fn run_probe(mut cmd: std::process::Command, timeout: Duration) -> bool {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => matches!(wait_with_timeout(&mut child, timeout), Some(s) if s.success()),
        Err(_) => false,
    }
}

fn probe_bwrap(timeout: Duration) -> bool {
    let mut cmd = std::process::Command::new("bwrap");
    cmd.args(bwrap_profile_args(&Policy::new(SandboxMode::ReadOnly, "/")));
    cmd.arg("--").arg("true");
    run_probe(cmd, timeout)
}

fn probe_seatbelt(exec: &str, timeout: Duration) -> bool {
    #[cfg(target_os = "macos")]
    {
        const PROBE_PROFILE: &str =
            "(version 1)\n(deny default)\n(allow process-exec)\n(allow file-read*)\n";
        if crate::sandbox_seatbelt::validate_profile(PROBE_PROFILE).is_err() {
            return false;
        }
        let mut cmd = std::process::Command::new(exec);
        cmd.arg("-p").arg(PROBE_PROFILE).arg("--").arg("/usr/bin/true");
        run_probe(cmd, timeout)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (exec, timeout);
        false
    }
}

fn windows_acl_probe(timeout: Duration) -> bool {
    let Some(args) = windows_acl_runner_invocation() else {
        return false;
    };
    let program = &args[0];
    let temp = std::env::temp_dir();
    let mut cmd = std::process::Command::new(program);
    cmd.args(&args[1..])
        .arg("--workspace")
        .arg(&temp)
        .arg("--temp")
        .arg(&temp)
        .arg("--mode")
        .arg("read-only")
        .arg("--");
    if cfg!(windows) {
        cmd.args(["cmd", "/c", "exit", "0"]);
    } else {
        cmd.args(["true"]);
    }
    run_probe(cmd, timeout)
}

fn seatbelt_exec() -> String {
    if let Some(hooks) = hooks_snapshot() {
        if let Some(exec) = hooks.seatbelt_exec {
            return exec;
        }
    }
    if let Ok(exec) = std::env::var("CLOSE_SANDBOX_SEATBELT_EXEC") {
        if !exec.trim().is_empty() {
            return exec;
        }
    }
    crate::sandbox_seatbelt::SANDBOX_EXEC.to_string()
}

fn windows_acl_runner_invocation() -> Option<Vec<String>> {
    if let Some(hooks) = hooks_snapshot() {
        if let Some(args) = hooks.windows_runner_args {
            return Some(args);
        }
    }
    crate::sandbox_windows::resolve_runner_invocation()
}

// ------------------------------------------------------------- confinement ---

/// The wrapped argv a consumer spawns plus every fact needed to attribute the
/// result (reference `ConfinedArgv`, packages/sandbox/sandbox/src/index.ts:128).
#[derive(Debug, Clone)]
pub struct ConfinedArgv {
    /// With the runner, profile and separator, then the caller's argv.
    pub argv: Vec<String>,
    pub runner: RunnerKind,
    pub enforcement: Enforcement,
    pub denial_signatures: Vec<String>,
    pub runner_failure_rules: Vec<RunnerFailureRule>,
    /// In-process Landlock plan (Linux): the child applies the ruleset in
    /// `pre_exec` before execve; `argv` stays the caller's own argv.
    pub landlock: Option<crate::sandbox_landlock::LandlockPlan>,
}

impl ConfinedArgv {
    /// The executable that establishes confinement (argv[0]).
    pub fn runner_program(&self) -> &str {
        self.argv.first().map(String::as_str).unwrap_or("")
    }
}

/// Validate a workspace root or additional grant the same way
/// `workspaceWritableRoots` does (reference sandbox/src/roots.ts:36): must exist, be
/// a directory, and not be a symlinked spelling.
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

/// Canonical path of a root, the same conservative rule as reference `canonicalPath`:
/// resolve symlinks when possible, keep the spelling when the path is missing.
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

/// Writable roots for backends that add their temp areas. Under
/// workspace-write: workspace-owned roots, `/tmp`, and the host temp dir.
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

/// bwrap profile arguments for one policy (reference util/bwrap/src/index.ts:37).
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
        // v4.4.0: the same writable set the landlock backend grants — the
        // workspace, the additional roots and the host temp dir. Binding only
        // the workspace left TMPDIR read-only inside the sandbox (the root is
        // --ro-bind'ed), so a `cargo test` child died with EROFS creating its
        // temporary directory. /tmp is the tmpfs above.
        let tmp_root = canonical_path(Path::new("/tmp"));
        if let Ok(roots) = writable_roots(policy) {
            for root in roots {
                if root == tmp_root {
                    continue;
                }
                let s = root.to_string_lossy().to_string();
                args.push("--bind".to_string());
                args.push(s.clone());
                args.push(s);
            }
        }
    }
    args
}

/// Build the wrapped argv for one execution under the selected backend, or a
/// fail-closed error when nothing can enforce the policy.
pub fn confine_argv(argv: &[String], policy: &Policy) -> Result<ConfinedArgv, SandboxError> {
    if argv.is_empty() || argv[0].is_empty() {
        return Err(SandboxError::PreparationFailed {
            detail: "confine_argv needs a non-empty argv".into(),
        });
    }
    let cfg = validated_runtime_config()?;
    if !cfg.runner_command.is_empty() {
        let mut wrapped = cfg.runner_command.clone();
        wrapped.extend(bwrap_profile_args(policy));
        wrapped.push("--".into());
        wrapped.extend(argv.iter().cloned());
        return Ok(ConfinedArgv {
            argv: wrapped,
            runner: RunnerKind::Configured,
            enforcement: Enforcement::Full,
            denial_signatures: denial_signatures(RunnerKind::Configured),
            runner_failure_rules: vec![RunnerFailureRule::new(
                &cfg.runner_failure_signatures
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
            )],
            landlock: None,
        });
    }
    let selected = select_backend(&cfg).ok_or_else(|| SandboxError::Unavailable {
        mode: policy.mode(),
        detail: None,
    })?;
    let wrapped = runner_argv(selected.runner, argv, policy)?;
    Ok(ConfinedArgv {
        argv: wrapped.argv,
        runner: selected.runner,
        enforcement: selected.enforcement,
        denial_signatures: denial_signatures(selected.runner),
        runner_failure_rules: runner_failure_rules(selected.runner),
        landlock: wrapped.landlock,
    })
}

struct RunnerArgv {
    argv: Vec<String>,
    landlock: Option<crate::sandbox_landlock::LandlockPlan>,
}

fn runner_argv(
    runner: RunnerKind,
    argv: &[String],
    policy: &Policy,
) -> Result<RunnerArgv, SandboxError> {
    match runner {
        RunnerKind::Bwrap => {
            let mut wrapped = vec!["bwrap".to_string()];
            wrapped.extend(bwrap_profile_args(policy));
            wrapped.push("--".into());
            wrapped.extend(argv.iter().cloned());
            Ok(RunnerArgv { argv: wrapped, landlock: None })
        }
        RunnerKind::Landlock => {
            let plan = crate::sandbox_landlock::plan_for(policy)?;
            Ok(RunnerArgv { argv: argv.to_vec(), landlock: Some(plan) })
        }
        RunnerKind::Seatbelt => {
            let wrapped = seatbelt_argv(argv, policy)?;
            Ok(RunnerArgv { argv: wrapped, landlock: None })
        }
        RunnerKind::WindowsAcl => {
            let mut wrapped = windows_acl_runner_invocation().ok_or_else(|| {
                SandboxError::PreparationFailed {
                    detail: "windows-acl runner is not available: install close-sandbox-runner.exe                              next to close, put it on PATH, or set CLOSE_SANDBOX_WINDOWS_RUNNER"
                        .into(),
                }
            })?;
            let temp = std::env::temp_dir();
            let temp_s = temp.to_string_lossy().to_string();
            let mode = match policy.mode() {
                SandboxMode::ReadOnly => "read-only",
                _ => "workspace-write",
            };
            if mode == "workspace-write" {
                if let Err(e) =
                    crate::sandbox_windows::assert_temp_root_outside_workspace(policy.workspace(), &temp)
                {
                    return Err(SandboxError::InvalidTempRoot { detail: e });
                }
            }
            wrapped.extend([
                "--workspace".to_string(),
                policy.workspace().to_string_lossy().to_string(),
                "--temp".to_string(),
                temp_s,
                "--mode".to_string(),
                mode.to_string(),
                "--".to_string(),
            ]);
            wrapped.extend(argv.iter().cloned());
            Ok(RunnerArgv { argv: wrapped, landlock: None })
        }
        RunnerKind::Configured => unreachable!("configured runner handled before selection"),
    }
}

fn seatbelt_argv(argv: &[String], policy: &Policy) -> Result<Vec<String>, SandboxError> {
    #[cfg(target_os = "macos")]
    {
        let exec = seatbelt_exec();
        let tier = match policy.mode() {
            SandboxMode::ReadOnly => crate::sandbox_seatbelt::Tier::ReadOnly,
            SandboxMode::Workspace => crate::sandbox_seatbelt::Tier::WorkspaceWrite,
            SandboxMode::Danger => {
                return Err(SandboxError::PreparationFailed {
                    detail: "danger-full-access has no confined argv".into(),
                })
            }
        };
        let data_dir = crate::journal::data_root();
        if data_dir.as_os_str().is_empty() {
            return Err(SandboxError::PreparationFailed {
                detail: "Close's data directory is unset; refusing to build a profile that cannot deny it"
                    .into(),
            });
        }
        let mut spec = crate::sandbox_seatbelt::ProfileSpec::new(tier, canonical_path(policy.workspace()), canonical_path(&data_dir));
        let extras: Vec<PathBuf> = workspace_writable_roots(policy)?
            .into_iter()
            .filter(|p| *p != canonical_path(policy.workspace()))
            .collect();
        if !extras.is_empty() {
            spec = spec.with_extra_writable(extras);
        }
        if tier == crate::sandbox_seatbelt::Tier::WorkspaceWrite {
            // reference's sandbox vocabulary is filesystem-only: network stays
            // outside the sandbox, so the default profile keeps the previous
            // product behaviour (an allowlisted toolchain may reach the net).
            spec = spec.with_network_unrestricted(true);
        }
        let profile = match crate::sandbox_seatbelt::generate_profile(&spec) {
            Ok(crate::sandbox_seatbelt::SandboxProfile::Seatbelt(text)) => text,
            Ok(crate::sandbox_seatbelt::SandboxProfile::Unconfined) => {
                return Err(SandboxError::PreparationFailed {
                    detail: "profile generation returned unconfined for a confined tier".into(),
                })
            }
            Err(e) => {
                return Err(SandboxError::PreparationFailed {
                    detail: format!("refusing to hand out an unvalidated kernel profile: {e}"),
                })
            }
        };
        if let Err(e) = crate::sandbox_seatbelt::validate_profile(&profile) {
            return Err(SandboxError::PreparationFailed {
                detail: format!("generated kernel profile failed validation: {e}"),
            });
        }
        let mut wrapped = vec![exec, "-p".to_string(), profile, "--".to_string()];
        wrapped.extend(argv.iter().cloned());
        Ok(wrapped)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (argv, policy);
        Err(SandboxError::Unavailable {
            mode: policy.mode(),
            detail: Some("seatbelt is a macOS-only backend".into()),
        })
    }
}

// ------------------------------------------------------------- attribution ---

/// Classify one settled process against the selected backend's structured
/// runner-failure rules (reference diagnostics.ts:65). Requires a nonzero exit, the
/// optional exit-code gate, and a fatal signature on one stderr line after
/// exact informational lines are excluded.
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

/// Match a non-zero exit against case-insensitive stderr signatures — the
/// selected backend's denial dialect (reference diagnostics.ts:96).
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
/// is usable (reference diagnostics.ts:33). Rust's `ErrorKind` is the portable
/// counterpart of Node's errno codes.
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
    /// A file effect was denied by the active backend's kernel dialect.
    Denied { signature: String, detail: String },
    /// The runner refused/failed before executing the wrapped command.
    RunnerFailure { detail: String },
    /// The command ran and failed on its own.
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

/// Attribute one completed confined run: runner failure is checked first
/// (the command never ran), then the backend's denial dialect (confinement
/// worked and blocked it), then an ordinary failure.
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

/// One-line execution report: who confined the run, how completely, and the
/// policy boundary it enforced.
pub fn format_report(confined: &ConfinedArgv, policy: &Policy) -> String {
    format!(
        "[sandbox] runner={} enforcement={} mode={} workspace={}",
        confined.runner.as_str(),
        confined.enforcement.as_str(),
        policy.mode().as_str(),
        policy.workspace().display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> (tempfile::TempDir, Policy) {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let policy = Policy::new(SandboxMode::Workspace, &ws);
        (dir, policy)
    }

    #[test]
    fn platform_chains_match_reference() {
        assert_eq!(
            platform_chain(HostPlatform::Linux),
            &[RunnerKind::Bwrap, RunnerKind::Landlock]
        );
        assert_eq!(platform_chain(HostPlatform::Macos), &[RunnerKind::Seatbelt]);
        assert_eq!(platform_chain(HostPlatform::Windows), &[RunnerKind::WindowsAcl]);
        assert_eq!(platform_chain(HostPlatform::Other), &[]);
    }

    #[test]
    fn static_enforcement_marks_windows_acl_partial_only() {
        assert_eq!(static_enforcement(RunnerKind::Bwrap), Enforcement::Full);
        assert_eq!(static_enforcement(RunnerKind::Landlock), Enforcement::Full);
        assert_eq!(static_enforcement(RunnerKind::Seatbelt), Enforcement::Full);
        assert_eq!(static_enforcement(RunnerKind::WindowsAcl), Enforcement::Partial);
    }

    #[test]
    fn a_sole_candidate_is_selected_without_probing() {
        let mut probed = false;
        let selected = select_from_chain(&[RunnerKind::Seatbelt], |_| {
            probed = true;
            None
        });
        assert_eq!(
            selected,
            Some(SelectedRunner {
                runner: RunnerKind::Seatbelt,
                enforcement: Enforcement::Full
            })
        );
        assert!(!probed, "sole candidate needs no arbitration");
    }

    #[test]
    fn multi_rung_chain_probes_in_preference_order() {
        let mut order = Vec::new();
        let selected = select_from_chain(&[RunnerKind::Bwrap, RunnerKind::Landlock], |r| {
            order.push(r);
            match r {
                RunnerKind::Bwrap => None,
                RunnerKind::Landlock => Some(Enforcement::Partial),
                _ => None,
            }
        });
        assert_eq!(
            selected,
            Some(SelectedRunner {
                runner: RunnerKind::Landlock,
                enforcement: Enforcement::Partial
            })
        );
        assert_eq!(order, vec![RunnerKind::Bwrap, RunnerKind::Landlock]);
    }

    #[test]
    fn a_multi_rung_chain_prefers_the_first_usable_rung() {
        let mut order = Vec::new();
        let selected = select_from_chain(&[RunnerKind::Bwrap, RunnerKind::Landlock], |r| {
            order.push(r);
            Some(Enforcement::Full)
        });
        assert_eq!(selected.unwrap().runner, RunnerKind::Bwrap);
        assert_eq!(order, vec![RunnerKind::Bwrap], "later rungs must not be probed");
    }

    #[test]
    fn no_usable_rung_or_empty_chain_fails_closed() {
        assert_eq!(select_from_chain(&[RunnerKind::Bwrap, RunnerKind::Landlock], |_| None), None);
        assert_eq!(select_from_chain(&[], |_| Some(Enforcement::Full)), None);
    }

    #[test]
    fn simulated_linux_chain_uses_bwrap_first() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            platform: Some(HostPlatform::Linux),
            probes: BTreeMap::from([(RunnerKind::Bwrap, Some(Enforcement::Full))]),
            ..Default::default()
        };
        let argv = with_test_hooks(hooks, || {
            confine_argv(&["sh".into(), "-c".into(), "echo hi".into()], &policy)
        })
        .expect("linux bwrap chain");
        assert_eq!(argv.runner, RunnerKind::Bwrap);
        assert_eq!(argv.enforcement, Enforcement::Full);
        assert_eq!(argv.argv[0], "bwrap");
        assert!(argv.argv.contains(&"--ro-bind".to_string()));
        assert!(argv.argv.contains(&"--die-with-parent".to_string()));
        assert_eq!(argv.denial_signatures, vec!["read-only file system".to_string()]);
        assert_eq!(argv.runner_failure_rules[0].fatal_signatures, vec!["bwrap: ".to_string()]);
    }

    #[test]
    fn simulated_linux_chain_falls_back_to_landlock_with_abi_enforcement() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            platform: Some(HostPlatform::Linux),
            probes: BTreeMap::from([
                (RunnerKind::Bwrap, None),
                (RunnerKind::Landlock, Some(Enforcement::Partial)),
            ]),
            ..Default::default()
        };
        let confined = with_test_hooks(hooks, || {
            confine_argv(&["sh".into(), "-c".into(), "echo hi".into()], &policy)
        })
        .expect("landlock fallback");
        assert_eq!(confined.runner, RunnerKind::Landlock);
        assert_eq!(confined.enforcement, Enforcement::Partial);
        // Landlock applies in-process: argv stays the caller's own argv and a
        // plan is attached for pre_exec.
        assert_eq!(confined.argv[0], "sh");
        let plan = confined.landlock.expect("landlock plan");
        assert!(plan.read_write.iter().any(|p| p == &policy.workspace().canonicalize().unwrap()));
        assert_eq!(confined.denial_signatures, vec!["permission denied".to_string()]);
    }

    #[test]
    fn simulated_linux_chain_fails_closed_when_both_rungs_are_unusable() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            platform: Some(HostPlatform::Linux),
            probes: BTreeMap::from([(RunnerKind::Bwrap, None), (RunnerKind::Landlock, None)]),
            ..Default::default()
        };
        let err = with_test_hooks(hooks, || {
            confine_argv(&["sh".into(), "-c".into(), "true".into()], &policy)
        })
        .expect_err("no rung usable must fail closed");
        assert_eq!(err.code(), "SANDBOX_UNAVAILABLE");
        assert!(err.to_string().contains("refusing to run the command unconfined"), "{err}");
    }

    #[test]
    fn simulated_other_platform_has_no_chain_and_fails_closed() {
        let (_d, policy) = ws();
        let hooks = TestHooks { platform: Some(HostPlatform::Other), ..Default::default() };
        let err = with_test_hooks(hooks, || confine_argv(&["true".into()], &policy))
            .expect_err("unknown platform");
        assert_eq!(err.code(), "SANDBOX_UNAVAILABLE");
    }

    #[test]
    fn simulated_windows_chain_reports_partial_and_builds_runner_contract() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            platform: Some(HostPlatform::Windows),
            windows_runner_args: Some(vec!["close-sandbox-runner".into()]),
            ..Default::default()
        };
        let confined = with_test_hooks(hooks, || {
            confine_argv(&["cmd.exe".into(), "/c".into(), "echo hi".into()], &policy)
        })
        .expect("windows runner argv");
        assert_eq!(confined.runner, RunnerKind::WindowsAcl);
        assert_eq!(confined.enforcement, Enforcement::Partial);
        assert_eq!(confined.argv[0], "close-sandbox-runner");
        assert!(confined.argv.windows(2).any(|w| w == ["--mode", "workspace-write"]));
        assert!(confined.argv.contains(&"--workspace".to_string()));
        assert_eq!(confined.argv.last().unwrap(), "echo hi");
        assert!(confined.denial_signatures.iter().any(|s| s == "access is denied"));
        assert_eq!(confined.runner_failure_rules[0].allowed_exit_codes, Some(vec![127]));
        assert_eq!(confined.runner_failure_rules[0].fatal_signatures, vec!["windows-acl-run: ".to_string()]);
    }

    #[test]
    fn windows_chain_without_runner_is_a_preparation_failure_not_unconfined() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            platform: Some(HostPlatform::Windows),
            windows_runner_args: None,
            probes: BTreeMap::from([(RunnerKind::WindowsAcl, None)]),
            ..Default::default()
        };
        // With the real resolver finding nothing on macOS the call fails; on a
        // Windows CI runner the real runner may exist, so only assert that a
        // failure is fail-closed (never an unwrapped argv).
        let got = with_test_hooks(hooks, || confine_argv(&["cmd.exe".into()], &policy));
        match got {
            Err(e) => assert!(
                matches!(e.code(), "SANDBOX_PREPARATION_FAILED" | "SANDBOX_UNAVAILABLE"),
                "{e}"
            ),
            Ok(confined) => assert!(confined.argv.len() > 1, "must be wrapped"),
        }
    }

    #[test]
    fn configured_runner_is_validated_and_appended_after_bwrap_profile() {
        let cfg = ProviderConfig {
            runner_command: vec!["my-runner".into()],
            runner_failure_signatures: vec!["my-runner: ".into()],
            probe_timeout_ms: 1000,
        };
        cfg.validate().expect("valid pairing");
        assert!(ProviderConfig { runner_command: vec!["x".into()], ..Default::default() }
            .validate()
            .unwrap_err()
            .contains("requires at least one"));
        assert!(ProviderConfig {
            runner_failure_signatures: vec!["x".into()],
            ..Default::default()
        }
        .validate()
        .unwrap_err()
        .contains("requires runnerCommand"));
        assert!(ProviderConfig {
            runner_command: vec!["x".into()],
            runner_failure_signatures: vec!["bad\nsig".into()],
            probe_timeout_ms: 1
        }
        .validate()
        .unwrap_err()
        .contains("single-line"));
        assert!(ProviderConfig { probe_timeout_ms: 0, ..Default::default() }
            .validate()
            .unwrap_err()
            .contains("positive"));
    }

    #[test]
    fn configured_runner_asserts_full_enforcement_and_own_signatures() {
        let (_d, policy) = ws();
        let hooks = TestHooks {
            configured_runner: Some((vec!["my-runner".into()], vec!["my-runner: ".into()])),
            ..Default::default()
        };
        let confined = with_test_hooks(hooks, || confine_argv(&["echo".into(), "hi".into()], &policy))
            .expect("configured runner");
        assert_eq!(confined.runner, RunnerKind::Configured);
        assert_eq!(confined.enforcement, Enforcement::Full);
        assert_eq!(confined.argv[0], "my-runner");
        assert!(confined.argv.contains(&"--".to_string()));
        assert_eq!(confined.runner_failure_rules[0].fatal_signatures, vec!["my-runner: ".to_string()]);
    }

    #[test]
    fn runner_failure_classification_is_exit_gated_and_line_exact() {
        let rules = vec![RunnerFailureRule::new(&["Landlock-run: "])
            .with_exit_codes(&[125])
            .with_informational(&["landlock-run: partial enforcement (older Landlock ABI)"])];
        // informational line excluded by exact full-line case-insensitive match
        let stderr = "landlock-run: partial enforcement (older Landlock ABI)\ncommand output\n";
        assert_eq!(classify_runner_failure(Some(125), stderr, &rules), None);
        // fatal line matches case-insensitively
        let matched = classify_runner_failure(Some(125), "LANDLOCK-RUN: setup failed\n", &rules)
            .expect("fatal line");
        assert_eq!(matched.detail, "LANDLOCK-RUN: setup failed");
        // exit gate: 126 never matches this rule
        assert_eq!(
            classify_runner_failure(Some(126), "landlock-run: setup failed\n", &rules),
            None
        );
        // success exit never matches even when the text is printed
        assert_eq!(
            classify_runner_failure(Some(0), "landlock-run: setup failed\n", &rules),
            None
        );
        // whitespace signatures are ignored
        let blank = vec![RunnerFailureRule::new(&["  "])];
        assert_eq!(classify_runner_failure(Some(1), "anything\n", &blank), None);
    }

    #[test]
    fn denial_matching_requires_nonzero_exit() {
        let sigs = vec!["Operation not permitted".to_string()];
        assert!(matches_denial_signature(Some(1), "touch: Operation Not Permitted", &sigs));
        assert!(!matches_denial_signature(Some(0), "Operation not permitted", &sigs));
        assert!(!matches_denial_signature(None, "Operation not permitted", &sigs));
        assert!(!matches_denial_signature(Some(1), "nothing here", &sigs));
    }

    #[test]
    fn attribution_prefers_runner_failure_over_denial() {
        let confined = ConfinedArgv {
            argv: vec!["x".into()],
            runner: RunnerKind::Seatbelt,
            enforcement: Enforcement::Full,
            denial_signatures: denial_signatures(RunnerKind::Seatbelt),
            runner_failure_rules: runner_failure_rules(RunnerKind::Seatbelt),
            landlock: None,
        };
        let both = "sandbox-exec: profile rejected\nOperation not permitted\n";
        let verdict = attribute_run(Some(1), both, &confined);
        assert!(matches!(verdict, RunAttribution::RunnerFailure { .. }), "{verdict:?}");
        let denied = attribute_run(Some(1), "touch: Operation not permitted", &confined);
        assert!(matches!(denied, RunAttribution::Denied { .. }), "{denied:?}");
        let failed = attribute_run(Some(2), "other failure", &confined);
        assert_eq!(failed, RunAttribution::CommandFailed { exit_code: 2 });
        assert_eq!(attribute_run(Some(0), "", &confined), RunAttribution::Success);
    }

    #[test]
    fn additional_writable_roots_are_validated_and_reach_bwrap_profile() {
        let (_d, policy) = ws();
        let extra_dir = tempfile::tempdir().unwrap();
        let policy = policy.with_additional_writable_roots(vec![extra_dir.path().to_path_buf()]);
        let hooks = TestHooks {
            platform: Some(HostPlatform::Linux),
            probes: BTreeMap::from([(RunnerKind::Bwrap, Some(Enforcement::Full))]),
            ..Default::default()
        };
        let confined = with_test_hooks(hooks, || confine_argv(&["true".into()], &policy))
            .expect("bwrap with extra root");
        let extra = extra_dir.path().canonicalize().unwrap().to_string_lossy().to_string();
        let positions: Vec<usize> = confined
            .argv
            .iter()
            .enumerate()
            .filter(|(_, a)| **a == extra)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(positions.len(), 2, "extra root must be bound: {:?}", confined.argv);
        assert_eq!(confined.argv[positions[0] - 1], "--bind");
    }

    #[test]
    fn missing_nondirectory_and_symlink_extra_roots_are_rejected() {
        let missing = PathBuf::from("/definitely/not/here/close-v32");
        assert_eq!(
            validate_additional_root(&missing).unwrap_err().code(),
            "SANDBOX_INVALID_ROOT"
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            validate_additional_root(file.path()).unwrap_err().code(),
            "SANDBOX_INVALID_ROOT"
        );
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real");
            std::fs::create_dir_all(&real).unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let err = validate_additional_root(&link).unwrap_err();
            assert!(err.to_string().contains("symlinked"), "{err}");
        }
    }

    #[test]
    fn read_only_policy_grants_no_writable_roots() {
        let (_d, policy) = ws();
        let ro = Policy::new(SandboxMode::ReadOnly, policy.workspace());
        assert!(workspace_writable_roots(&ro).unwrap().is_empty());
        assert!(writable_roots(&ro).unwrap().is_empty());
        let args = bwrap_profile_args(&ro);
        assert!(!args.iter().any(|a| a == "--tmpfs" || a == "--bind"), "{args:?}");
    }
}
