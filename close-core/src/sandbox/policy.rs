use super::*;

impl Default for SandboxMode {
    fn default() -> Self {
        Self::Workspace
    }
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Workspace => "workspace",
            Self::Danger => "danger",
        }
    }

    /// Parse a config value. Unknown values fall back to the SAFE default, not
    /// to danger: a typo must never silently disable the policy.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "read-only" | "readonly" | "ro" => Self::ReadOnly,
            "workspace" | "workspace-write" => Self::Workspace,
            "danger" | "danger-full-access" | "off" | "none" | "unsafe" => Self::Danger,
            _ => Self::Workspace,
        }
    }
}

/// The reference-compatible canonical name of a mode ("read-only" |
/// "workspace-write" | "danger-full-access"). The historical short spelling
/// ("workspace" / "danger") stays in [SandboxMode::as_str] for config files
/// and the existing UI vocabulary.
pub fn canonical_mode_name(mode: SandboxMode) -> &'static str {
    match mode {
        SandboxMode::ReadOnly => "read-only",
        SandboxMode::Workspace => "workspace-write",
        SandboxMode::Danger => "danger-full-access",
    }
}

impl serde::Serialize for SandboxMode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(canonical_mode_name(*self))
    }
}

impl<'de> serde::Deserialize<'de> for SandboxMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        let known = matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "read-only"
                | "readonly"
                | "ro"
                | "workspace"
                | "workspace-write"
                | "danger"
                | "danger-full-access"
                | "off"
                | "none"
                | "unsafe"
        );
        if !known {
            return Err(serde::de::Error::custom(format!(
                "unknown sandbox mode: {raw}"
            )));
        }
        Ok(Self::parse(&raw))
    }
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kernel => "kernel",
            Self::PolicyOnly => "policy-only",
        }
    }

    pub fn kernel_isolation(self) -> bool {
        matches!(self, Self::Kernel)
    }
}

#[cfg(any(unix, windows))]
pub(super) fn provider_host_available() -> bool {
    crate::sandbox_provider::host_kernel_available()
}

#[cfg(not(any(unix, windows)))]
pub(super) fn provider_host_available() -> bool {
    false
}

/// The capability the running build actually has. Honest: Kernel only when
/// the host's backend probe succeeds (see [crate::sandbox_provider]), never a
/// static claim.
pub fn capability() -> Capability {
    if provider_host_available() {
        Capability::Kernel
    } else {
        Capability::PolicyOnly
    }
}

/// True when children are confined by the KERNEL on this host.
pub fn enforces() -> bool {
    capability().kernel_isolation()
}

/// True when the policy tier is anything but the explicit opt-out.
pub fn policy_enforced() -> bool {
    mode() != SandboxMode::Danger
}

/// True when a kernel-level confinement backend is usable on this host: the
/// same runtime probe that backs [capability]. The default build compiles the
/// macOS Seatbelt, Linux bwrap/Landlock and Windows ACL chains in on their own
/// targets (no default-off platform feature).
pub fn kernel_backend_available() -> bool {
    provider_host_available()
}

/// The selected backend identity and enforcement completeness, or None when
/// the host has no usable chain (or an operator-supplied runner is configured).
#[cfg(any(unix, windows))]
pub fn provider_description() -> Option<crate::sandbox_provider::BackendDescription> {
    crate::sandbox_provider::describe_backend()
}

#[cfg(not(any(unix, windows)))]
pub fn provider_description() -> Option<crate::sandbox_provider::BackendDescription> {
    None
}

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "sandbox: {} to {} denied ({})",
            self.operation, self.target, self.reason
        )
    }
}

impl std::error::Error for Denied {}

impl Policy {
    pub fn new(mode: SandboxMode, workspace: impl Into<PathBuf>) -> Self {
        let workspace = workspace.into();
        Self {
            mode,
            workspace: resolve(&workspace),
            additional_writable_roots: Vec::new(),
            session_id: None,
        }
    }

    /// Add explicit extra writable roots (used under workspace-write only).
    pub fn with_additional_writable_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.additional_writable_roots = roots;
        self
    }

    /// Attach the calling session identity (used by providers that key
    /// per-session state off it, and forwarded to SSH sandbox requests).
    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Same boundary with a different mode — an approved one-shot escalation
    /// retry carries the widened policy for that call only.
    pub fn with_mode(&self, mode: SandboxMode) -> Self {
        Self {
            mode,
            workspace: self.workspace.clone(),
            additional_writable_roots: self.additional_writable_roots.clone(),
            session_id: self.session_id.clone(),
        }
    }

    /// Resolved extra writable roots, in declaration order.
    pub fn additional_writable_roots(&self) -> &[PathBuf] {
        &self.additional_writable_roots
    }

    /// The calling session identity, when the policy was resolved for one.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The policy for the current capability call: resolves through
    /// [crate::sandbox_policy] so a session's mode override, current working
    /// directory and writable-root registrations travel with the call
    /// (mode = approved override > session override > deployment default).
    pub fn current() -> Self {
        let mode = *mode_cell().read().unwrap_or_else(|e| e.into_inner());
        let ws = workspace_cell()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let roots = configured_writable_roots();
        match crate::sandbox_policy::resolve_current(mode, ws.clone(), roots) {
            Ok(policy) => policy,
            Err(_) => Self::new(mode, ws),
        }
    }

    /// Build a policy from a resolved per-call execution policy.
    pub fn from_execution(exec: &crate::sandbox_policy::ExecutionPolicy) -> Self {
        exec.to_policy()
    }

    pub fn mode(&self) -> SandboxMode {
        self.mode
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// In-process write gate — the only write gate there is.
    pub fn check_write(&self, path: &Path) -> Result<(), Denied> {
        if self.mode == SandboxMode::Danger {
            return Ok(());
        }
        let target = resolve(path);
        let shown = target.display().to_string();
        if is_dev_null(&target) {
            return Ok(());
        }
        if self.is_protected(&target) {
            return Err(Denied {
                operation: "write".into(),
                target: shown,
                reason: "Close's own data directory is untouchable".into(),
            });
        }
        if self.mode == SandboxMode::ReadOnly {
            return Err(Denied {
                operation: "write".into(),
                target: shown,
                reason: "policy is read-only".into(),
            });
        }
        if self.is_writable(&target) {
            return Ok(());
        }
        Err(Denied {
            operation: "write".into(),
            target: shown,
            reason: format!(
                "workspace mode writes only under {} and the temp dir",
                self.workspace.display()
            ),
        })
    }

    /// In-process read gate for the agent's own data directory.
    pub fn check_read(&self, path: &Path) -> Result<(), Denied> {
        if self.mode == SandboxMode::Danger {
            return Ok(());
        }
        let target = resolve(path);
        if self.is_protected(&target) && !under_attachments(&target) && !under_tool_outputs(&target)
        {
            return Err(Denied {
                operation: "read".into(),
                target: target.display().to_string(),
                reason: "Close's own data directory is not readable by tools".into(),
            });
        }
        Ok(())
    }

    pub(super) fn is_writable(&self, target: &Path) -> bool {
        target.starts_with(&self.workspace)
            || self
                .additional_writable_roots
                .iter()
                .any(|root| target.starts_with(resolve(root)))
            || std::env::temp_dir()
                .canonicalize()
                .map(|t| target.starts_with(t))
                .unwrap_or(false)
            || under_temp(target)
    }

    /// journal / trash / the SQLite database (and its WAL sidecars).
    pub(super) fn is_protected(&self, target: &Path) -> bool {
        let root = resolve(&crate::journal::data_root());
        if !root.as_os_str().is_empty() && target.starts_with(&root) {
            // attachments/ holds files the USER uploaded and the runtime tells
            // the model to read; it is not bookkeeping.
            return !under_attachments(target);
        }
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name == "close.db" || name.starts_with("close.db-")
    }

    /// A human-readable one-liner for logs and the CLI's sandbox check.
    pub fn describe(&self) -> String {
        let cap = capability().as_str();
        let backend = match provider_description() {
            Some(d) => format!(
                ", backend {} ({})",
                d.runner.as_str(),
                d.enforcement.as_str()
            ),
            None => String::new(),
        };
        match self.mode {
            SandboxMode::Danger => {
                format!("danger: policy off, no journal pre-imaging (capability {cap})")
            }
            SandboxMode::ReadOnly => format!(
                "read-only: no writes ({}) and no child processes (capability {cap}{backend})",
                self.workspace.display()
            ),
            SandboxMode::Workspace => format!(
                "workspace: writes under {} + temp, allowlisted programs only, \
                 shell strings screened, kernel-confined children, journal pre-imaged \
                 (capability {cap}{backend})",
                self.workspace.display()
            ),
        }
    }

    /// The macOS Seatbelt tier this policy maps to, or None for the explicit
    /// opt-out. Paired platform arms: macOS resolves the real profile tier,
    /// other targets return None (profile_for already gates on the host OS).
    #[cfg(target_os = "macos")]
    pub(super) fn tier(&self) -> Option<crate::sandbox_seatbelt::Tier> {
        match self.mode {
            SandboxMode::ReadOnly => Some(crate::sandbox_seatbelt::Tier::ReadOnly),
            SandboxMode::Workspace => Some(crate::sandbox_seatbelt::Tier::WorkspaceWrite),
            SandboxMode::Danger => None,
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn tier(&self) -> Option<crate::sandbox_seatbelt::Tier> {
        let _ = self.mode;
        None
    }

    /// Kernel profile text that would confine a child of this policy, or None.
    ///
    /// None means "keep using the path whitelist", and it is returned in four
    /// cases, each of them deliberate:
    ///
    /// * not macOS — there is no kernel backend, so there is no profile to
    ///   write; the in-process policy stays the whole confinement,
    /// * the danger tier — the explicit opt-out,
    /// * an empty workspace — an unset path is a configuration bug, and a
    ///   profile rendered from it would confine the wrong tree,
    /// * the text did not pass the self-check ([`crate::sandbox_seatbelt::validate_profile`],
    ///   the data-dir denial check, and "no write allow" for read-only). A
    ///   profile that only LOOKS like a policy is worse than none: the caller
    ///   would trust it.
    ///
    /// Pure: no file is written and no process is started here. The caller
    /// writes the text and builds the argv through [crate::sandbox_seatbelt].
    /// Kernel profile text (SBPL, macOS) that confines a child of this policy,
    /// or None. Default macOS builds compile the generator in; other platforms
    /// return None (their kernel confinement is expressed as wrapped argv /
    /// Landlock at command construction, not as a profile string).
    pub fn profile_for(&self, workspace: &Path) -> Option<String> {
        // Runtime platform check (no cfg arm here): SBPL is the macOS profile
        // dialect; other targets express confinement as wrapped argv at
        // command construction and get None here.
        if !crate::platform::Os::current().is_macos() {
            return None;
        }
        if workspace.as_os_str().is_empty() {
            return None;
        }
        let tier = self.tier()?;
        profile_text(tier, workspace)
    }
}

/// Render and self-check the profile for a tier (macOS). The non-macOS sibling
/// returns None: their kernel confinement is wrapped argv / Landlock / ACL at
/// command construction, never SBPL text.
#[cfg(target_os = "macos")]
pub(super) fn profile_text(tier: crate::sandbox_seatbelt::Tier, workspace: &Path) -> Option<String> {
    use crate::sandbox_seatbelt::{self, ProfileSpec, SandboxProfile};

    let data_dir = crate::journal::data_root();
    if data_dir.as_os_str().is_empty() {
        eprintln!(
            "[sandbox] no kernel profile: Close's data directory is unset, so the profile \
             could not deny it"
        );
        return None;
    }
    // Resolve both roots the same way the in-process gate does, so the profile
    // and check_write agree about what "the workspace" and "the data dir" are.
    let workspace = resolve(workspace);
    let data_dir = resolve(&data_dir);
    let policy = Policy::current();
    let extras: Vec<PathBuf> = policy
        .additional_writable_roots()
        .iter()
        .map(|p| resolve(p))
        .collect();

    let mut spec = ProfileSpec::new(tier, workspace.as_path(), data_dir.as_path());
    if !extras.is_empty() {
        spec = spec.with_extra_writable(extras);
    }
    if tier == crate::sandbox_seatbelt::Tier::WorkspaceWrite {
        spec = spec.with_network_unrestricted(true);
    }
    let text = match sandbox_seatbelt::generate_profile(&spec) {
        Ok(SandboxProfile::Seatbelt(text)) => text,
        Ok(SandboxProfile::Unconfined) => {
            eprintln!(
                "[sandbox] no kernel profile: tier '{}' deliberately runs unconfined",
                tier.as_str()
            );
            return None;
        }
        Err(e) => {
            eprintln!("[sandbox] refusing to hand out an unvalidated kernel profile: {e}");
            return None;
        }
    };

    if let Err(e) = sandbox_seatbelt::validate_profile(&text) {
        eprintln!("[sandbox] generated kernel profile failed validation: {e}");
        return None;
    }
    let protected = [
        data_dir.clone(),
        data_dir.join("journal"),
        data_dir.join("trash"),
        data_dir.join("close.db"),
    ];
    let refs: Vec<&Path> = protected.iter().map(|p| p.as_path()).collect();
    if let Err(e) = sandbox_seatbelt::validate_denials(&text, &refs) {
        eprintln!("[sandbox] generated kernel profile does not protect Close's data: {e}");
        return None;
    }
    if tier == crate::sandbox_seatbelt::Tier::ReadOnly
        && sandbox_seatbelt::allows_write(&text, &workspace.join(".close-probe")).ok()
            != Some(false)
    {
        eprintln!("[sandbox] generated read-only profile allows a write; refusing it");
        return None;
    }
    Some(text)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn profile_text(tier: crate::sandbox_seatbelt::Tier, workspace: &Path) -> Option<String> {
    let _ = (tier, workspace);
    None
}

pub(super) fn is_dev_null(p: &Path) -> bool {
    p == Path::new("/dev/null")
        || p == Path::new("/dev/stdout")
        || p == Path::new("/dev/stderr")
        || p == Path::new("/dev/tty")
}

pub(super) fn under_temp(p: &Path) -> bool {
    std::env::temp_dir()
        .canonicalize()
        .map(|t| p.starts_with(t))
        .unwrap_or_else(|_| p.starts_with(std::env::temp_dir()))
}

pub(super) fn under_attachments(p: &Path) -> bool {
    let att = crate::journal::data_root().join("attachments");
    let att = resolve(&att);
    p.starts_with(&att)
}

/// v5.3.1: the LOCAL archive of oversized tool outputs.
///
/// A read-only tool may read an archived output back - that is what the
/// archive is for. Writes stay blocked: the archive is Close's own
/// bookkeeping, not a workspace.
pub(super) fn under_tool_outputs(p: &Path) -> bool {
    let dir = crate::tool_output_archive::archive_dir();
    let dir = resolve(&dir);
    p.starts_with(&dir)
}

/// Resolve a path for comparison: canonicalize when possible, otherwise
/// canonicalize the deepest existing ancestor and append the rest.
///
/// Why not starts_with(workspace) on the raw path: ws/../etc/passwd and a
/// symlinked directory both pass a naive prefix test while pointing elsewhere.
pub(super) fn resolve(p: &Path) -> PathBuf {
    let absolute = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    if let Ok(c) = absolute.canonicalize() {
        return c;
    }
    let mut existing = absolute.clone();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(c) = existing.canonicalize() {
            let mut out = c;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (
            existing.file_name().map(|n| n.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return normalize_lexically(&absolute),
        }
    }
}

pub(super) fn normalize_lexically(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(super) fn workspace_cell() -> &'static RwLock<PathBuf> {
    WORKSPACE
        .get_or_init(|| RwLock::new(std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))))
}

pub(super) fn mode_cell() -> &'static RwLock<SandboxMode> {
    MODE.get_or_init(|| RwLock::new(SandboxMode::Workspace))
}

/// Set the directory the current session treats as its workspace.
pub fn set_workspace(dir: impl Into<PathBuf>) {
    let dir = dir.into();
    if dir.as_os_str().is_empty() {
        return;
    }
    *workspace_cell().write().unwrap_or_else(|e| e.into_inner()) = dir;
}

/// Resolve a tool's dir argument against the agent's workspace.
///
/// v1.0.130: process-spawning tools used to hand the raw string straight to
/// Command::current_dir, so the default "." resolved against the APP process cwd
/// (on a Finder launch that is /) instead of the configured Workspace directory.
pub fn resolve_tool_dir(dir: &str) -> PathBuf {
    // v4.0.0 (P2-9): prefer the per-call CallContext cwd (installed around every
    // tool execution by the Agent) over the process-global workspace cell, so
    // concurrent headless sessions with different workspaces resolve relative
    // tool paths without racing on process state.
    let ws = crate::sandbox_policy::current_call_context()
        .and_then(|c| c.cwd)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| {
            workspace_cell()
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
    resolve_dir_in(&ws, dir)
}

/// Pure form, so the mapping is testable without the process-global cell.
pub fn resolve_dir_in(workspace: &Path, dir: &str) -> PathBuf {
    let d = dir.trim();
    if d.is_empty() || d == "." || d == "./" {
        return workspace.to_path_buf();
    }
    let p = Path::new(d);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    }
}

pub(super) fn extra_roots_cell() -> &'static RwLock<Vec<PathBuf>> {
    EXTRA_ROOTS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Host-environment implicit writable roots that keep the developer toolchain
/// working under workspace-write: a redirected `CARGO_TARGET_DIR` is trusted
/// host configuration (tools cannot mutate the parent environment), and a
/// confined `cargo` child needs to write its target dir. Explicit config
/// roots ([ToolConfig::sandbox_writable_roots]) and live grants are added on
/// top of this.
pub fn implicit_extra_writable_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let trimmed = target.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if crate::sandbox_policy::is_execution_world_path(trimmed) {
                roots.push(path);
            }
        }
    }
    roots
}

/// Set the deployment's configured extra writable roots for workspace-write
/// calls (from [tools] config). Kept in execution-world spelling; the
/// enforcing provider validates each physical directory per call.
pub fn set_writable_roots(roots: Vec<PathBuf>) {
    *extra_roots_cell()
        .write()
        .unwrap_or_else(|e| e.into_inner()) = roots;
}

/// The configured extra writable roots in force.
pub fn configured_writable_roots() -> Vec<PathBuf> {
    extra_roots_cell()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Set the tier from a config string ("read-only" | "workspace" | "danger").
pub fn set_mode(value: &str) {
    *mode_cell().write().unwrap_or_else(|e| e.into_inner()) = SandboxMode::parse(value);
}

pub fn mode() -> SandboxMode {
    *mode_cell().read().unwrap_or_else(|e| e.into_inner())
}
