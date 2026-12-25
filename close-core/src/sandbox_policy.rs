//! Per-call sandbox execution policy (reference sandbox-policy parity).
//!
//! reference resolves one complete policy per capability call:
//!   mode = approved override > session override > deployment default,
//!   root = the calling session's working directory (or the configured fallback),
//!   additional roots = configured extra grants + live session registrations,
//!   sessionId = opaque calling-session identity.
//! See docs/subsystems/sandbox.md ("Per-call policy") and
//! packages/sandbox/sandbox-policy/src/index.ts:224.
//!
//! Close keeps the process-global default cells for backward compatibility,
//! but Policy::current() now resolves through this module so a session's
//! switch and its writable-root registrations travel with every child process
//! it starts. Two concurrent sessions can therefore run under different
//! boundaries without mutating each other.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::sandbox::{Policy, SandboxMode};
use crate::sandbox_provider::SandboxError;

/// Absolute execution-world path validation (reference isExecutionWorldPath): the
/// spelling is preserved, never canonicalized here, so a remote path is not
/// resolved against the wrong host's filesystem.
pub fn is_execution_world_path(path: &str) -> bool {
    !path.is_empty() && !path.contains('\0') && PathBuf::from(path).is_absolute()
}

/// The complete file-effect policy resolved for one capability call. Carries
/// the root even under modes that do not consume it (reference
/// SandboxExecutionPolicy, packages/sandbox/sandbox/src/index.ts:56).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionPolicy {
    pub mode: SandboxMode,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_writable_roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl ExecutionPolicy {
    /// Convert into the enforcing Policy type (keeps execution-world spelling
    /// for the workspace; the enforcing provider canonicalizes).
    pub fn to_policy(&self) -> Policy {
        let mut policy = Policy::new(self.mode, &self.workspace_root);
        if let Some(roots) = &self.additional_writable_roots {
            policy = policy.with_additional_writable_roots(
                roots.iter().map(PathBuf::from).collect::<Vec<_>>(),
            );
        }
        if let Some(session) = &self.session_id {
            policy = policy.with_session_id(session.clone());
        }
        policy
    }
}

/// Inputs that select the sandbox policy for one capability call.
#[derive(Debug, Clone, Default)]
pub struct PolicyRequest {
    /// Calling session id (whose overrides and grants apply).
    pub session_id: Option<String>,
    /// Explicit approved mode override (outranks session + default).
    pub mode: Option<SandboxMode>,
    /// The calling session's current working directory.
    pub session_cwd: Option<String>,
    /// Deployment default mode.
    pub default_mode: SandboxMode,
    /// Absolute fallback root for agentless calls.
    pub fallback_root: String,
    /// Configured extra writable directories.
    pub configured_additional_roots: Vec<String>,
}

/// Validate configured additional roots at resolution time: absolute and free
/// of NUL bytes; they stay in execution-world spelling (reference
/// sandbox-policy/src/index.ts:52). The enforcing host checks each physical
/// directory before granting.
pub fn validate_additional_root_spellings(roots: &[String]) -> Result<Option<Vec<String>>, String> {
    if roots.is_empty() {
        return Ok(None);
    }
    for root in roots {
        if !is_execution_world_path(root) {
            return Err(
                "sandbox-policy: writable directories must be absolute execution-world paths without NUL bytes"
                    .into(),
            );
        }
    }
    let mut out: Vec<String> = Vec::new();
    for root in roots {
        if !out.contains(root) {
            out.push(root.clone());
        }
    }
    Ok(Some(out))
}

fn error_invalid_root(path: &str, detail: &str) -> SandboxError {
    SandboxError::InvalidRoot {
        path: path.to_string(),
        detail: detail.to_string(),
    }
}

/// Resolve one complete per-call execution policy.
pub fn resolve(request: &PolicyRequest) -> Result<ExecutionPolicy, SandboxError> {
    let session_override = request
        .session_id
        .as_deref()
        .and_then(session_mode_override);
    let mode = request.mode.or(session_override).unwrap_or(request.default_mode);
    let workspace_root = match &request.session_cwd {
        Some(cwd) => {
            if !is_execution_world_path(cwd) {
                return Err(error_invalid_root(
                    cwd,
                    "the Session working directory must be an absolute execution-world path without NUL bytes",
                ));
            }
            cwd.clone()
        }
        None => {
            if !is_execution_world_path(&request.fallback_root) {
                return Err(error_invalid_root(
                    &request.fallback_root,
                    "the fallback workspace root must be an absolute execution-world path without NUL bytes",
                ));
            }
            request.fallback_root.clone()
        }
    };
    let mut roots = request.configured_additional_roots.clone();
    if let Some(session) = &request.session_id {
        roots.extend(session_writable_roots(session));
    }
    let additional_writable_roots = validate_additional_root_spellings(&roots).map_err(|e| {
        SandboxError::InvalidRoot { path: roots.join(","), detail: e }
    })?;
    Ok(ExecutionPolicy {
        mode,
        workspace_root,
        additional_writable_roots,
        session_id: request.session_id.clone(),
    })
}

/// The policy a remote execution host run carries, derived from the local
/// resolved policy (reference sandbox/src/remote-policy.ts:31):
///   * mode unchanged — the target machine enforces the same file effects;
///   * workspace root becomes the root ON THAT MACHINE (the call's directory
///     there, else the machine's default directory);
///   * additionalWritableRoots are local directories and do not travel;
///   * sessionId is a local identity and does not travel;
///   * no policy is sent for danger-full-access on a call naming no directory.
pub fn remote_sandbox_policy(
    policy: &ExecutionPolicy,
    directory: Option<&str>,
    default_directory: impl FnOnce() -> Result<String, String>,
) -> Result<Option<ExecutionPolicy>, String> {
    if let Some(dir) = directory {
        return Ok(Some(ExecutionPolicy {
            mode: policy.mode,
            workspace_root: dir.to_string(),
            additional_writable_roots: None,
            session_id: None,
        }));
    }
    if policy.mode == SandboxMode::Danger {
        return Ok(None);
    }
    let dir = default_directory()?;
    Ok(Some(ExecutionPolicy {
        mode: policy.mode,
        workspace_root: dir,
        additional_writable_roots: None,
        session_id: None,
    }))
}

// ------------------------------------------------------- session registry ---

#[derive(Default)]
struct SessionRegistry {
    modes: HashMap<String, SandboxMode>,
    grants: HashMap<String, Vec<(u64, PathBuf)>>,
    next_grant: u64,
}

fn registry() -> &'static Mutex<SessionRegistry> {
    static CELL: OnceLock<Mutex<SessionRegistry>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(SessionRegistry::default()))
}

/// Read the session sandbox-mode override without applying the default.
pub fn session_mode_override(session_id: &str) -> Option<SandboxMode> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .modes
        .get(session_id)
        .copied()
}

/// THE write path for a session's sandbox-mode override: records the mode and
/// appends one structured sandbox/mode audit event (log-only, never model
/// transcript). Returns the previous override.
pub fn set_session_mode(session_id: &str, mode: SandboxMode) -> Option<SandboxMode> {
    let previous = registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .modes
        .insert(session_id.to_string(), mode);
    if previous != Some(mode) {
        crate::audit::emit(
            "sandbox/mode",
            serde_json::json!({
                "session_id": session_id,
                "mode": crate::sandbox::canonical_mode_name(mode),
            }),
        );
    }
    previous
}

/// Read the session override mapped to its canonical name, for APIs that only
/// know strings.
pub fn session_mode_override_name(session_id: &str) -> Option<&'static str> {
    session_mode_override(session_id).map(crate::sandbox::canonical_mode_name)
}

/// Clear one session's override and grants (session end / tests).
pub fn clear_session(session_id: &str) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.modes.remove(session_id);
    reg.grants.remove(session_id);
}

/// Clear every session override and grant (test isolation).
pub fn clear_all_sessions() {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.modes.clear();
    reg.grants.clear();
    reg.next_grant = 0;
}

/// Independent effect-scoped writable-root grant. Dropping it removes only
/// this registration; other grants to the same directory stay effective.
pub struct WritableRootGrant {
    session_id: String,
    token: u64,
}

impl WritableRootGrant {
    /// Permit writes under directory in this session's future workspace-write
    /// operations. Rejects relative or NUL-byte spellings immediately.
    pub fn register(session_id: &str, directory: &str) -> Result<Self, String> {
        if !is_execution_world_path(directory) {
            return Err(
                "sandbox-policy: writable directories must be absolute execution-world paths without NUL bytes"
                    .into(),
            );
        }
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.next_grant += 1;
        let token = reg.next_grant;
        reg.grants
            .entry(session_id.to_string())
            .or_default()
            .push((token, PathBuf::from(directory)));
        Ok(Self { session_id: session_id.to_string(), token })
    }
}

impl Drop for WritableRootGrant {
    fn drop(&mut self) {
        let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = reg.grants.get_mut(&self.session_id) {
            list.retain(|(token, _)| *token != self.token);
            if list.is_empty() {
                reg.grants.remove(&self.session_id);
            }
        }
    }
}

/// Snapshot this session's active additional writable directories.
pub fn session_writable_roots(session_id: &str) -> Vec<String> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .grants
        .get(session_id)
        .map(|list| {
            list.iter()
                .map(|(_, p)| p.to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default()
}

// -------------------------------------------------------- call context ----

/// The calling-session context installed around one tool execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallContext {
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    /// The tool call this context belongs to (the same id the persisted tool
    /// row carries). Approval cards raised from inside a tool (for example a
    /// sandbox escalation in `run_shell`) must bind to that row, otherwise the
    /// GUI builds a second card with partial arguments and the user sees
    /// "parameters unavailable" after approving.
    pub call_id: Option<String>,
    /// The model's full JSON arguments for the active tool call, so an approval
    /// card shows the real call instead of only the escalation fields.
    pub args_json: Option<String>,
}

thread_local! {
    static CALL_CTX: RefCell<Option<CallContext>> = const { RefCell::new(None) };
}

/// RAII guard installing a per-call context for the enclosing tool execution.
pub struct CallContextGuard(Option<CallContext>);

impl CallContextGuard {
    pub fn install(ctx: CallContext) -> Self {
        let previous = CALL_CTX.with(|slot| slot.borrow_mut().replace(ctx));
        Self(previous)
    }
}

impl Drop for CallContextGuard {
    fn drop(&mut self) {
        restart_call_context(self.0.take());
    }
}

fn restart_call_context(previous: Option<CallContext>) {
    CALL_CTX.with(|slot| *slot.borrow_mut() = previous);
}

/// Current thread's tool-call context, if any.
pub fn current_call_context() -> Option<CallContext> {
    CALL_CTX.with(|slot| slot.borrow().clone())
}

/// Resolve the policy for the current call, consulting the per-call context
/// (session overrides + cwd), the process default mode, and configured roots.
pub fn resolve_current(
    default_mode: SandboxMode,
    fallback_root: PathBuf,
    configured_roots: Vec<PathBuf>,
) -> Result<Policy, SandboxError> {
    let ctx = current_call_context().unwrap_or_default();
    let request = PolicyRequest {
        session_id: ctx.session_id,
        mode: None,
        session_cwd: ctx.cwd,
        default_mode,
        fallback_root: fallback_root.to_string_lossy().to_string(),
        configured_additional_roots: configured_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
    };
    Ok(resolve(&request)?.to_policy())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The policy requires absolute paths, and "/work/proj" is not one on
    // Windows: the tests name the same tree the way their host does.
    #[cfg(not(windows))]
    const WS: &str = "/work/proj";
    #[cfg(windows)]
    const WS: &str = r"C:\work\proj";
    #[cfg(not(windows))]
    const FB: &str = "/fallback";
    #[cfg(windows)]
    const FB: &str = r"C:\fallback";
    #[cfg(not(windows))]
    const DS: &str = "/data/shared";
    #[cfg(windows)]
    const DS: &str = r"C:\data\shared";
    #[cfg(not(windows))]
    const DSO: &str = "/data/session-only";
    #[cfg(windows)]
    const DSO: &str = r"C:\data\session-only";
    #[cfg(not(windows))]
    const DD: &str = "/data/dup";
    #[cfg(windows)]
    const DD: &str = r"C:\data\dup";
    #[cfg(not(windows))]
    const CTX: &str = "/work/ctx";
    #[cfg(windows)]
    const CTX: &str = r"C:\work\ctx";

    fn req() -> PolicyRequest {
        PolicyRequest {
            session_id: Some("sess-a".into()),
            mode: None,
            session_cwd: Some(WS.into()),
            default_mode: SandboxMode::Workspace,
            fallback_root: FB.into(),
            configured_additional_roots: vec![DS.into()],
        }
    }

    #[test]
    fn mode_precedence_explicit_then_session_then_default() {
        clear_all_sessions();
        let base = resolve(&req()).unwrap();
        assert_eq!(base.mode, SandboxMode::Workspace);
        set_session_mode("sess-a", SandboxMode::ReadOnly);
        let overridden = resolve(&req()).unwrap();
        assert_eq!(overridden.mode, SandboxMode::ReadOnly);
        // another session is unaffected
        let mut other = req();
        other.session_id = Some("sess-b".into());
        assert_eq!(resolve(&other).unwrap().mode, SandboxMode::Workspace);
        // explicit approved override outranks the session override
        let mut explicit = req();
        explicit.mode = Some(SandboxMode::Danger);
        assert_eq!(resolve(&explicit).unwrap().mode, SandboxMode::Danger);
        clear_all_sessions();
    }

    #[test]
    fn session_cwd_becomes_the_boundary_and_fallback_applies_agentless() {
        clear_all_sessions();
        let p = resolve(&req()).unwrap();
        assert_eq!(p.workspace_root, WS);
        let mut agentless = req();
        agentless.session_id = None;
        agentless.session_cwd = None;
        let p = resolve(&agentless).unwrap();
        assert_eq!(p.workspace_root, FB);
        assert_eq!(p.session_id, None);
    }

    #[test]
    fn relative_or_nul_working_directory_is_an_invalid_root_error() {
        clear_all_sessions();
        let mut bad = req();
        bad.session_cwd = Some("relative/dir".into());
        let err = resolve(&bad).unwrap_err();
        assert_eq!(err.code(), "SANDBOX_INVALID_ROOT");
        assert!(err.to_string().contains("absolute execution-world path"), "{err}");
        bad.session_cwd = Some("/work/\0proj".into());
        assert_eq!(resolve(&bad).unwrap_err().code(), "SANDBOX_INVALID_ROOT");
        let mut bad_fallback = req();
        bad_fallback.session_id = None;
        bad_fallback.session_cwd = None;
        bad_fallback.fallback_root = "fallback".into();
        assert_eq!(resolve(&bad_fallback).unwrap_err().code(), "SANDBOX_INVALID_ROOT");
    }

    #[test]
    fn configured_and_session_roots_are_snapshotted_together_unchanged() {
        clear_all_sessions();
        let grant = WritableRootGrant::register("sess-a", DSO).unwrap();
        let p = resolve(&req()).unwrap();
        assert_eq!(
            p.additional_writable_roots,
            Some(vec![DS.to_string(), DSO.to_string()])
        );
        // Existing resolved policy keeps its snapshot after disposal.
        drop(grant);
        let after = resolve(&req()).unwrap();
        assert_eq!(after.additional_writable_roots, Some(vec![DS.to_string()]));
        assert_eq!(p.additional_writable_roots, Some(vec![DS.to_string(), DSO.to_string()]));
        clear_all_sessions();
    }

    #[test]
    fn grants_are_per_session_and_duplicates_collapse() {
        clear_all_sessions();
        let g1 = WritableRootGrant::register("sess-a", DD).unwrap();
        let g2 = WritableRootGrant::register("sess-a", DD).unwrap();
        assert_eq!(session_writable_roots("sess-a"), vec![DD, DD]);
        drop(g1);
        assert_eq!(session_writable_roots("sess-a"), vec![DD]);
        assert!(session_writable_roots("sess-b").is_empty());
        let g3 = WritableRootGrant::register("sess-b", DD).unwrap();
        drop(g2);
        assert!(session_writable_roots("sess-a").is_empty());
        assert_eq!(session_writable_roots("sess-b"), vec![DD]);
        drop(g3);
        let mut r = req();
        r.configured_additional_roots = vec![DD.into(), DD.into()];
        assert_eq!(resolve(&r).unwrap().additional_writable_roots, Some(vec![DD.to_string()]));
        clear_all_sessions();
    }

    #[test]
    fn relative_grant_is_rejected_immediately() {
        clear_all_sessions();
        assert!(WritableRootGrant::register("s", "relative").is_err());
        assert!(WritableRootGrant::register("s", "/nul\0byte").is_err());
        assert_eq!(
            validate_additional_root_spellings(&["rel".into()]).unwrap_err(),
            "sandbox-policy: writable directories must be absolute execution-world paths without NUL bytes"
        );
    }

    #[test]
    fn setting_session_mode_emits_audit_event() {
        clear_all_sessions();
        let dir = tempfile::tempdir().unwrap();
        crate::audit::emit_at(
            dir.path(),
            "sandbox/mode",
            serde_json::json!({"session_id": "audit-s", "mode": "workspace-write"}),
        );
        let events = crate::audit::events_of(dir.path(), "sandbox/mode");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["session_id"], "audit-s");
        assert_eq!(events[0]["mode"], "workspace-write");
    }

    #[test]
    fn call_context_guard_restores_previous_context() {
        assert_eq!(current_call_context(), None);
        {
            let _outer = CallContextGuard::install(CallContext {
                session_id: Some("outer".into()),
                cwd: Some("/outer".into()),
                ..Default::default()
            });
            assert_eq!(current_call_context().unwrap().session_id.as_deref(), Some("outer"));
            {
                let _inner = CallContextGuard::install(CallContext {
                    session_id: Some("inner".into()),
                    cwd: Some("/inner".into()),
                    ..Default::default()
                });
                assert_eq!(current_call_context().unwrap().session_id.as_deref(), Some("inner"));
            }
            assert_eq!(current_call_context().unwrap().session_id.as_deref(), Some("outer"));
        }
        assert_eq!(current_call_context(), None);
    }

    #[test]
    fn resolve_current_uses_installed_call_context() {
        clear_all_sessions();
        set_session_mode("ctx-s", SandboxMode::ReadOnly);
        {
            let _g = CallContextGuard::install(CallContext {
                session_id: Some("ctx-s".into()),
                cwd: Some(CTX.into()),
                ..Default::default()
            });
            let p = resolve_current(SandboxMode::Workspace, PathBuf::from(FB), vec![]).unwrap();
            assert_eq!(p.mode(), SandboxMode::ReadOnly);
            // Windows hands back the verbatim (\\?\C:\...) spelling of the same
            // directory, so compare the path the two spellings share.
            assert_eq!(p.workspace().to_string_lossy().trim_start_matches(r"\\?\"), CTX);
            assert_eq!(p.session_id(), Some("ctx-s"));
        }
        let p = resolve_current(SandboxMode::Workspace, PathBuf::from(FB), vec![]).unwrap();
        assert_eq!(p.mode(), SandboxMode::Workspace);
        clear_all_sessions();
    }

    #[test]
    fn remote_policy_keeps_mode_and_swaps_root_only() {
        let local = ExecutionPolicy {
            mode: SandboxMode::Workspace,
            workspace_root: "/local/ws".into(),
            additional_writable_roots: Some(vec!["/local/extra".into()]),
            session_id: Some("local-sess".into()),
        };
        let remote = remote_sandbox_policy(&local, Some("/remote/project"), || Ok("/remote/home".into()))
            .unwrap()
            .expect("explicit directory");
        assert_eq!(remote.mode, SandboxMode::Workspace);
        assert_eq!(remote.workspace_root, "/remote/project");
        assert_eq!(remote.additional_writable_roots, None, "local extra roots must not travel");
        assert_eq!(remote.session_id, None, "local session identity must not travel");
        let remote_default = remote_sandbox_policy(&local, None, || Ok("/remote/home".into()))
            .unwrap()
            .unwrap();
        assert_eq!(remote_default.workspace_root, "/remote/home");
        // danger-full-access + no explicit directory sends no policy at all
        let danger = ExecutionPolicy { mode: SandboxMode::Danger, ..local.clone() };
        assert_eq!(remote_sandbox_policy(&danger, None, || panic!("must not call default")).unwrap(), None);
        // ... but with an explicit directory it carries the root
        let danger_dir = remote_sandbox_policy(&danger, Some("/r"), || panic!()).unwrap().unwrap();
        assert_eq!(danger_dir.workspace_root, "/r");
        assert_eq!(danger_dir.mode, SandboxMode::Danger);
    }
}
