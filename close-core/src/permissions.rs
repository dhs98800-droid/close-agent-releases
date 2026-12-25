//! Permission presets, per-session approval policy, and approval audit events
//! (reference packages/interaction/permission-presets + user-approval parity).
//!
//! A preset bundles the two independent enforcement knobs — sandbox mode and
//! approval policy — into one named choice a client offers:
//!
//!   read-only          = read-only + ask
//!   workspace-write    = workspace-write + ask   (default)
//!   danger-full-access = danger-full-access + never
//!
//! `custom` is derived-only: it labels knob combinations that match no
//! configured preset and is never a switch target. `auto` is reserved for a
//! future review integration and cannot name a configured preset.
//!
//! Every switch records the selection (permission/preset) and then writes each
//! changed knob through its own setter (sandbox/mode in sandbox_policy,
//! approval/policy here) so execution keeps reading its knob folds and the
//! audit log reconstructs user intent.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::project_trust::ProjectTrust;
use crate::sandbox::SandboxMode;

/// Returned when effective knob values match no available preset. Clients may
/// show it as the current value; it is never a switch target.
pub const CUSTOM_PRESET: &str = "custom";
/// Reserved identity for a per-call review preset; cannot be configured.
pub const AUTO_PRESET: &str = "auto";

/// A session's approval policy: what happens to an ask BEFORE any interactive
/// answerer sees it. `never` deterministically rejects every ask (headless /
/// unattended stance); `ask` delegates to the answerers (none composed →
/// fail-closed unavailable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalPolicy {
    #[default]
    Ask,
    Never,
}

impl ApprovalPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ask" | "" => Some(Self::Ask),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    /// The model-facing statement, mirroring reference user-approval/src/index.ts:75.
    pub fn narration(self) -> &'static str {
        match self {
            Self::Ask => {
                "Approval prompts are enabled in this session: operations that require approval may ask through the configured answerers; without an available answerer, the request fails closed."
            }
            Self::Never => {
                "Approval prompts are disabled in this session: actions that require approval are rejected automatically — do not request sandbox escalation (do not set sandbox_permissions)."
            }
        }
    }
}

/// One configured preset entry: name → knob bundle + optional presentation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetEntry {
    pub name: String,
    pub sandbox: SandboxMode,
    #[serde(default)]
    pub approval: ApprovalPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The shipped default table (workspace-write + danger-full-access from reference,
/// plus Close's read-only tier as its own explicit preset).
pub fn default_preset_table() -> Vec<PresetEntry> {
    vec![
        PresetEntry {
            name: "read-only".into(),
            sandbox: SandboxMode::ReadOnly,
            approval: ApprovalPolicy::Ask,
            label: Some("read-only".into()),
            description: Some(
                "No writes and no child processes; wider actions need approval.".into(),
            ),
        },
        PresetEntry {
            name: "workspace-write".into(),
            sandbox: SandboxMode::Workspace,
            approval: ApprovalPolicy::Ask,
            label: Some("workspace-write".into()),
            description: Some(
                "Write inside the workspace and permitted temporary directories; wider retries require approval."
                    .into(),
            ),
        },
        PresetEntry {
            name: "danger-full-access".into(),
            sandbox: SandboxMode::Danger,
            approval: ApprovalPolicy::Never,
            label: Some("danger-full-access".into()),
            description: Some("Full file access without approval prompts.".into()),
        },
    ]
}

/// Validate a configured preset table. Empty means "use the default table".
/// Misconfiguration fails at load: reserved names throw.
pub fn validate_preset_table(entries: &[PresetEntry]) -> Result<Vec<PresetEntry>, String> {
    if entries.is_empty() {
        return Ok(default_preset_table());
    }
    let mut seen = Vec::new();
    for entry in entries {
        let name = entry.name.trim();
        if name.is_empty() {
            return Err("permission: preset name must be non-empty".into());
        }
        if name == CUSTOM_PRESET {
            return Err(
                "permission: \"custom\" is reserved for the derived not-a-preset state and cannot name a table entry"
                    .into(),
            );
        }
        if name == AUTO_PRESET {
            return Err("permission: \"auto\" is reserved and cannot name a configured preset".into());
        }
        if name != entry.name {
            return Err(format!("permission: preset name \"{}\" has surrounding whitespace", entry.name));
        }
        if seen.contains(&entry.name) {
            return Err(format!("permission: duplicate preset name \"{}\"", entry.name));
        }
        seen.push(entry.name.clone());
    }
    Ok(entries.to_vec())
}

/// Resolve a preset name against a validated table.
pub fn find_entry<'a>(entries: &'a [PresetEntry], name: &str) -> Option<&'a PresetEntry> {
    entries.iter().find(|e| e.name == name)
}

/// Presentation for an available preset or the derived custom value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetOption {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// False when the current project's trust level forbids this preset.
    pub available: bool,
}

/// Whether a preset can be selected under a trust level.
pub fn preset_available(trust: ProjectTrust, entry: &PresetEntry) -> bool {
    match trust {
        ProjectTrust::Trusted => true,
        ProjectTrust::Untrusted => {
            entry.sandbox != SandboxMode::Danger && entry.approval != ApprovalPolicy::Never
        }
    }
}

/// Option for one preset name (configured or derived custom).
pub fn option_of(
    entries: &[PresetEntry],
    name: &str,
    trust: ProjectTrust,
) -> Result<PresetOption, PermissionError> {
    if name == CUSTOM_PRESET {
        return Ok(PresetOption {
            value: CUSTOM_PRESET.into(),
            name: "Custom".into(),
            description: Some(
                "Current sandbox and approval settings do not match a preset.".into(),
            ),
            available: false,
        });
    }
    let entry = find_entry(entries, name).ok_or_else(|| PermissionError::UnknownPreset {
        name: name.to_string(),
        known: entries.iter().map(|e| e.name.clone()).collect(),
    })?;
    Ok(PresetOption {
        value: entry.name.clone(),
        name: entry.label.clone().unwrap_or_else(|| entry.name.clone()),
        description: entry.description.clone(),
        available: preset_available(trust, entry),
    })
}

/// Process-level preset catalog exposed to current-session UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionCatalog {
    pub options: Vec<PresetOption>,
    pub default_options: Vec<PresetOption>,
    pub default_preset: String,
    pub trust: String,
}

/// Build the catalog; the default preset falls back to the first configured
/// entry when the configured default is missing, and the trust level marks
/// unavailable options instead of hiding them (the UI explains why).
pub fn catalog(
    entries: &[PresetEntry],
    configured_default: Option<&str>,
    trust: ProjectTrust,
) -> PermissionCatalog {
    let options: Vec<PresetOption> = entries
        .iter()
        .map(|e| PresetOption {
            value: e.name.clone(),
            name: e.label.clone().unwrap_or_else(|| e.name.clone()),
            description: e.description.clone(),
            available: preset_available(trust, e),
        })
        .collect();
    let default_preset = configured_default
        .filter(|name| find_entry(entries, name).is_some())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let fallback = match trust {
                ProjectTrust::Trusted => "workspace-write",
                ProjectTrust::Untrusted => "read-only",
            };
            if find_entry(entries, fallback).is_some() {
                fallback.to_string()
            } else {
                entries.first().map(|e| e.name.clone()).unwrap_or_else(|| "custom".into())
            }
        });
    PermissionCatalog {
        options: options.clone(),
        default_options: options,
        default_preset,
        trust: trust.as_str().to_string(),
    }
}

/// A notice explaining why a requested preset was narrowed for this project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DowngradeNotice {
    pub from: String,
    pub to: String,
    pub reason: String,
    pub message: String,
}

/// The effective permission bundle for one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionResolution {
    /// What the caller asked for.
    pub requested: String,
    /// Effective preset name (matches the effective knob bundle, or "custom").
    pub preset: String,
    pub sandbox: SandboxMode,
    pub approval: ApprovalPolicy,
    pub trust: ProjectTrust,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downgrade: Option<DowngradeNotice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionError {
    UnknownPreset { name: String, known: Vec<String> },
    ReservedName(String),
}

impl PermissionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownPreset { .. } => "permission_unknown_preset",
            Self::ReservedName(_) => "permission_reserved_name",
        }
    }
}

impl std::fmt::Display for PermissionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownPreset { name, known } => {
                write!(f, "permission: unknown preset \"{name}\" (known: {})", known.join(", "))
            }
            Self::ReservedName(name) => write!(
                f,
                "permission: \"{name}\" is reserved and cannot be selected"
            ),
        }
    }
}

impl std::error::Error for PermissionError {}

/// Derive the current preset name from effective knob values. A still-matching
/// last selection wins shared-bundle ties; otherwise the first configured
/// match wins; otherwise custom (reference permission-presets derive()).
pub fn derive_preset(
    entries: &[PresetEntry],
    recorded: Option<&str>,
    sandbox: SandboxMode,
    approval: ApprovalPolicy,
) -> String {
    let matches = |e: &PresetEntry| e.sandbox == sandbox && e.approval == approval;
    if let Some(prev) = recorded {
        if let Some(entry) = find_entry(entries, prev) {
            if matches(entry) {
                return prev.to_string();
            }
        }
    }
    for entry in entries {
        if matches(entry) {
            return entry.name.clone();
        }
    }
    CUSTOM_PRESET.to_string()
}

/// Apply the project-trust matrix to a requested preset: returns the
/// effective bundle and an explicit downgrade notice when trust narrowed it.
pub fn resolve_effective(
    entries: &[PresetEntry],
    trust: ProjectTrust,
    requested: &str,
) -> Result<PermissionResolution, PermissionError> {
    if requested == CUSTOM_PRESET || requested == AUTO_PRESET {
        return Err(PermissionError::ReservedName(requested.to_string()));
    }
    let entry = find_entry(entries, requested).ok_or_else(|| PermissionError::UnknownPreset {
        name: requested.to_string(),
        known: entries.iter().map(|e| e.name.clone()).collect(),
    })?;
    let mut sandbox = entry.sandbox;
    let mut approval = entry.approval;
    let mut downgrade = None;
    if trust == ProjectTrust::Untrusted {
        if sandbox == SandboxMode::Danger {
            sandbox = SandboxMode::Workspace;
            approval = ApprovalPolicy::Ask;
            let to = derive_preset(entries, None, sandbox, approval);
            downgrade = Some(DowngradeNotice {
                from: requested.to_string(),
                to: to.clone(),
                reason: "danger_full_access_requires_trust".into(),
                message: format!(
                    "Project is untrusted: preset \"{requested}\" (full access without approvals) is unavailable; \
                     using \"{to}\" (workspace-write + approval prompts). Trust the project to enable it."
                ),
            });
        } else if approval == ApprovalPolicy::Never {
            approval = ApprovalPolicy::Ask;
            let to = derive_preset(entries, None, sandbox, approval);
            downgrade = Some(DowngradeNotice {
                from: requested.to_string(),
                to: to.clone(),
                reason: "approval_never_requires_trust".into(),
                message: format!(
                    "Project is untrusted: preset \"{requested}\" disables approval prompts, which requires \
                     project trust; using \"{to}\" (approval prompts enabled)."
                ),
            });
        }
    }
    let preset = match &downgrade {
        Some(notice) => notice.to.clone(),
        None => requested.to_string(),
    };
    Ok(PermissionResolution {
        requested: requested.to_string(),
        preset,
        sandbox,
        approval,
        trust,
        downgrade,
    })
}

// ------------------------------------------------------- session state ----

#[derive(Default, Clone)]
struct SessionPerm {
    preset: Option<String>,
    /// The last requested preset (before a trust downgrade), so a repeated
    /// downgraded request stays a single audit event.
    requested: Option<String>,
    approval: Option<ApprovalPolicy>,
}

fn perm_registry() -> &'static Mutex<HashMap<String, SessionPerm>> {
    static CELL: OnceLock<Mutex<HashMap<String, SessionPerm>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Recorded preset label for a session (may be custom).
pub fn session_preset(session_id: &str) -> Option<String> {
    perm_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .and_then(|s| s.preset.clone())
}

/// Read the session approval-policy override without applying the default.
pub fn approval_policy_override(session_id: &str) -> Option<ApprovalPolicy> {
    perm_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .and_then(|s| s.approval)
}

/// The session's effective approval policy: override, else the configured
/// default (which itself defaults to ask).
pub fn effective_approval_policy(session_id: &str, default_policy: ApprovalPolicy) -> ApprovalPolicy {
    approval_policy_override(session_id).unwrap_or(default_policy)
}

static DEFAULT_APPROVAL_POLICY: OnceLock<Mutex<ApprovalPolicy>> = OnceLock::new();

fn default_policy_cell() -> &'static Mutex<ApprovalPolicy> {
    DEFAULT_APPROVAL_POLICY.get_or_init(|| Mutex::new(ApprovalPolicy::Ask))
}

/// Set the deployment default approval policy (from [tools] approval_policy).
pub fn set_default_approval_policy(policy: ApprovalPolicy) {
    *default_policy_cell().lock().unwrap_or_else(|e| e.into_inner()) = policy;
}

/// The deployment default approval policy (ask unless configured).
pub fn default_approval_policy() -> ApprovalPolicy {
    *default_policy_cell().lock().unwrap_or_else(|e| e.into_inner())
}

/// The effective approval policy for a session under the deployment default.
pub fn approval_policy_for(session_id: &str) -> ApprovalPolicy {
    effective_approval_policy(session_id, default_approval_policy())
}

/// THE write path for a session's approval-policy override: records the policy
/// and appends one approval/policy audit event when it changes.
pub fn set_approval_policy(session_id: &str, policy: ApprovalPolicy) -> Option<ApprovalPolicy> {
    let mut reg = perm_registry().lock().unwrap_or_else(|e| e.into_inner());
    let slot = reg.entry(session_id.to_string()).or_default();
    let previous = slot.approval;
    slot.approval = Some(policy);
    drop(reg);
    if previous != Some(policy) {
        crate::audit::emit(
            "approval/policy",
            serde_json::json!({"session_id": session_id, "policy": policy.as_str()}),
        );
    }
    previous
}

/// The effective knob values + derived preset for one session.
pub fn current_for_session(
    session_id: &str,
    default_sandbox: SandboxMode,
    default_approval: ApprovalPolicy,
    entries: &[PresetEntry],
) -> (SandboxMode, ApprovalPolicy, String) {
    let sandbox = crate::sandbox_policy::session_mode_override(session_id).unwrap_or(default_sandbox);
    let approval = effective_approval_policy(session_id, default_approval);
    let recorded = session_preset(session_id);
    let name = derive_preset(entries, recorded.as_deref(), sandbox, approval);
    (sandbox, approval, name)
}

/// Switch one live session to a permission preset. Resolves the trust matrix
/// first, appends permission/preset when the effective selection changes, then
/// writes each changed knob through its canonical setter.
pub fn set_preset(
    session_id: &str,
    name: &str,
    entries: &[PresetEntry],
    trust: ProjectTrust,
) -> Result<PermissionResolution, PermissionError> {
    let resolution = resolve_effective(entries, trust, name)?;
    // A re-selection of the effective preset appends nothing: compare the
    // recorded identity and both live knob overrides before writing.
    let previous_requested = perm_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .and_then(|s| s.requested.clone());
    let already = session_preset(session_id).as_deref() == Some(resolution.preset.as_str())
        && crate::sandbox_policy::session_mode_override(session_id) == Some(resolution.sandbox)
        && approval_policy_override(session_id) == Some(resolution.approval);
    let downgrade_changed =
        resolution.downgrade.is_some() && previous_requested.as_deref() != Some(resolution.requested.as_str());
    if !already || downgrade_changed {
        crate::audit::emit(
            "permission/preset",
            serde_json::json!({
                "session_id": session_id,
                "preset": resolution.preset,
                "requested": resolution.requested,
                "downgraded": resolution.downgrade.is_some(),
                "trust": trust.as_str(),
            }),
        );
    }
    {
        let mut reg = perm_registry().lock().unwrap_or_else(|e| e.into_inner());
        let slot = reg.entry(session_id.to_string()).or_default();
        slot.preset = Some(resolution.preset.clone());
        slot.requested = Some(resolution.requested.clone());
    }
    // Knob writes happen only when the effective value changes (both setters
    // already skip their audit event when unchanged).
    crate::sandbox_policy::set_session_mode(session_id, resolution.sandbox);
    set_approval_policy(session_id, resolution.approval);
    Ok(resolution)
}

/// Clear a session's permission overrides (session end / tests).
pub fn clear_session_permissions(session_id: &str) {
    perm_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
}

/// Clear every session permission override (test isolation).
pub fn clear_all_session_permissions() {
    perm_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

// ---------------------------------------------------------- audit pair ----

/// Normalized closed approval outcome recorded in approval/decided.
pub fn outcome_name(decision: crate::approval::Decision) -> &'static str {
    match decision {
        crate::approval::Decision::Approve => "allowed-once",
        crate::approval::Decision::Deny => "rejected",
        crate::approval::Decision::Timeout => "unavailable",
        crate::approval::Decision::Cancelled => "cancelled",
        crate::approval::Decision::Unavailable => "unavailable",
    }
}

/// Append the approval/asked audit event (pairs with approval/decided by id).
pub fn audit_approval_asked(
    id: &str,
    session_id: &str,
    task_id: &str,
    tool: &str,
    call_id: &str,
    reason: &str,
    approval_policy: ApprovalPolicy,
) {
    crate::audit::emit(
        "approval/asked",
        serde_json::json!({
            "id": id,
            "session_id": session_id,
            "task_id": task_id,
            "tool": tool,
            "call_id": call_id,
            "reason": reason,
            "policy": approval_policy.as_str(),
        }),
    );
}

/// Append the matching approval/decided audit event.
pub fn audit_approval_decided(id: &str, decision: crate::approval::Decision) {
    crate::audit::emit(
        "approval/decided",
        serde_json::json!({
            "id": id,
            "decision": decision.as_str(),
            "outcome": outcome_name(decision),
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audit_scope<T>(tag: &str, f: impl FnOnce(&std::path::Path) -> T) -> T {
        let dir = std::env::temp_dir().join(format!(
            "close-perm-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out = crate::audit::with_test_root(&dir, || f(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn default_table_matches_reference_plus_close_read_only() {
        let table = default_preset_table();
        let names: Vec<&str> = table.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["read-only", "workspace-write", "danger-full-access"]);
        let ws = find_entry(&table, "workspace-write").unwrap();
        assert_eq!(ws.sandbox, SandboxMode::Workspace);
        assert_eq!(ws.approval, ApprovalPolicy::Ask);
        let danger = find_entry(&table, "danger-full-access").unwrap();
        assert_eq!(danger.sandbox, SandboxMode::Danger);
        assert_eq!(danger.approval, ApprovalPolicy::Never);
        assert!(validate_preset_table(&[]).unwrap().len() == 3);
    }

    #[test]
    fn reserved_and_duplicate_names_fail_at_load() {
        let custom = PresetEntry {
            name: "custom".into(),
            sandbox: SandboxMode::Workspace,
            approval: ApprovalPolicy::Ask,
            label: None,
            description: None,
        };
        assert!(validate_preset_table(&[custom]).unwrap_err().contains("reserved"));
        let auto = PresetEntry {
            name: "auto".into(),
            sandbox: SandboxMode::Workspace,
            approval: ApprovalPolicy::Ask,
            label: None,
            description: None,
        };
        assert!(validate_preset_table(&[auto]).unwrap_err().contains("reserved"));
        let mut dup = default_preset_table();
        dup.push(dup[0].clone());
        assert!(validate_preset_table(&dup).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn untrusted_trust_matrix_downgrades_danger_with_notice() {
        let table = default_preset_table();
        let res = resolve_effective(&table, ProjectTrust::Untrusted, "danger-full-access").unwrap();
        assert_eq!(res.requested, "danger-full-access");
        assert_eq!(res.preset, "workspace-write");
        assert_eq!(res.sandbox, SandboxMode::Workspace);
        assert_eq!(res.approval, ApprovalPolicy::Ask);
        let notice = res.downgrade.expect("downgrade notice");
        assert_eq!(notice.reason, "danger_full_access_requires_trust");
        assert_eq!(notice.from, "danger-full-access");
        assert_eq!(notice.to, "workspace-write");
        assert!(notice.message.contains("untrusted"), "{}", notice.message);
        // trusted keeps the requested preset
        let trusted = resolve_effective(&table, ProjectTrust::Trusted, "danger-full-access").unwrap();
        assert_eq!(trusted.preset, "danger-full-access");
        assert_eq!(trusted.sandbox, SandboxMode::Danger);
        assert_eq!(trusted.approval, ApprovalPolicy::Never);
        assert!(trusted.downgrade.is_none());
    }

    #[test]
    fn untrusted_forces_ask_for_any_custom_never_preset() {
        let table = vec![PresetEntry {
            name: "yolo-quiet".into(),
            sandbox: SandboxMode::Workspace,
            approval: ApprovalPolicy::Never,
            label: None,
            description: None,
        }];
        let res = resolve_effective(&table, ProjectTrust::Untrusted, "yolo-quiet").unwrap();
        assert_eq!(res.approval, ApprovalPolicy::Ask);
        assert_eq!(res.preset, "custom", "no configured entry matches workspace-write+ask");
        let notice = res.downgrade.unwrap();
        assert_eq!(notice.reason, "approval_never_requires_trust");
    }

    #[test]
    fn unknown_and_reserved_requests_are_rejected() {
        let table = default_preset_table();
        let e = resolve_effective(&table, ProjectTrust::Trusted, "nope").unwrap_err();
        assert_eq!(e.code(), "permission_unknown_preset");
        assert!(e.to_string().contains("known: read-only, workspace-write, danger-full-access"));
        assert_eq!(
            resolve_effective(&table, ProjectTrust::Trusted, "custom").unwrap_err().code(),
            "permission_reserved_name"
        );
        assert_eq!(
            resolve_effective(&table, ProjectTrust::Trusted, "auto").unwrap_err().code(),
            "permission_reserved_name"
        );
    }

    #[test]
    fn catalog_marks_availability_by_trust_and_defaults() {
        let table = default_preset_table();
        let untrusted = catalog(&table, None, ProjectTrust::Untrusted);
        assert_eq!(untrusted.default_preset, "read-only");
        let danger = untrusted.options.iter().find(|o| o.value == "danger-full-access").unwrap();
        assert!(!danger.available);
        assert!(untrusted.options.iter().find(|o| o.value == "workspace-write").unwrap().available);
        let trusted = catalog(&table, Some("workspace-write"), ProjectTrust::Trusted);
        assert_eq!(trusted.default_preset, "workspace-write");
        assert!(trusted.options.iter().all(|o| o.available));
        assert_eq!(trusted.trust, "trusted");
        let option = option_of(&table, "custom", ProjectTrust::Trusted).unwrap();
        assert_eq!(option.value, "custom");
        assert!(!option.available);
        assert!(option_of(&table, "missing", ProjectTrust::Trusted).is_err());
    }

    #[test]
    fn derive_prefers_matching_recorded_selection_then_first_match_then_custom() {
        let table = vec![
            PresetEntry {
                name: "a".into(),
                sandbox: SandboxMode::Workspace,
                approval: ApprovalPolicy::Ask,
                label: None,
                description: None,
            },
            PresetEntry {
                name: "b".into(),
                sandbox: SandboxMode::Workspace,
                approval: ApprovalPolicy::Ask,
                label: None,
                description: None,
            },
        ];
        assert_eq!(
            derive_preset(&table, Some("b"), SandboxMode::Workspace, ApprovalPolicy::Ask),
            "b"
        );
        assert_eq!(
            derive_preset(&table, Some("b"), SandboxMode::ReadOnly, ApprovalPolicy::Ask),
            "custom",
            "no configured entry matches read-only + ask"
        );
        assert_eq!(
            derive_preset(&table, None, SandboxMode::Danger, ApprovalPolicy::Never),
            "custom"
        );
    }

    #[test]
    fn set_preset_writes_knobs_audit_and_never_widens_untrusted_projects() {
        clear_all_session_permissions();
        crate::sandbox_policy::clear_all_sessions();
        audit_scope("set-preset", |root| {
            let table = default_preset_table();
            let res = set_preset("s1", "workspace-write", &table, ProjectTrust::Untrusted).unwrap();
            assert_eq!(res.preset, "workspace-write");
            assert_eq!(crate::sandbox_policy::session_mode_override("s1"), Some(SandboxMode::Workspace));
            assert_eq!(approval_policy_override("s1"), Some(ApprovalPolicy::Ask));
            assert_eq!(session_preset("s1").as_deref(), Some("workspace-write"));
            // downgraded danger request for untrusted project
            let downgraded = set_preset("s1", "danger-full-access", &table, ProjectTrust::Untrusted).unwrap();
            assert_eq!(downgraded.preset, "workspace-write");
            assert!(downgraded.downgrade.is_some());
            assert_eq!(crate::sandbox_policy::session_mode_override("s1"), Some(SandboxMode::Workspace));
            assert_eq!(approval_policy_override("s1"), Some(ApprovalPolicy::Ask));
            // trusted project may switch to danger + never
            let danger = set_preset("s2", "danger-full-access", &table, ProjectTrust::Trusted).unwrap();
            assert_eq!(danger.preset, "danger-full-access");
            assert_eq!(crate::sandbox_policy::session_mode_override("s2"), Some(SandboxMode::Danger));
            assert_eq!(approval_policy_override("s2"), Some(ApprovalPolicy::Never));
            // audit trail: preset selections + both knob events + approval policy
            let presets = crate::audit::events_of(root, "permission/preset");
            assert!(presets.iter().any(|e| e["preset"] == "workspace-write" && e["session_id"] == "s1"));
            assert!(presets.iter().any(|e| e["downgraded"] == true));
            assert!(presets.iter().any(|e| e["preset"] == "danger-full-access" && e["session_id"] == "s2"));
            let modes = crate::audit::events_of(root, "sandbox/mode");
            assert!(modes.iter().any(|e| e["mode"] == "workspace-write" && e["session_id"] == "s1"));
            assert!(modes.iter().any(|e| e["mode"] == "danger-full-access" && e["session_id"] == "s2"));
            let approvals = crate::audit::events_of(root, "approval/policy");
            assert!(approvals.iter().any(|e| e["policy"] == "never" && e["session_id"] == "s2"));
        });
        clear_all_session_permissions();
        crate::sandbox_policy::clear_all_sessions();
    }

    #[test]
    fn reselecting_the_effective_preset_appends_no_duplicate_audit() {
        clear_all_session_permissions();
        crate::sandbox_policy::clear_all_sessions();
        audit_scope("reselect", |root| {
            let table = default_preset_table();
            set_preset("r1", "workspace-write", &table, ProjectTrust::Trusted).unwrap();
            set_preset("r1", "workspace-write", &table, ProjectTrust::Trusted).unwrap();
            assert_eq!(crate::audit::events_of(root, "permission/preset").len(), 1);
            assert_eq!(crate::audit::events_of(root, "sandbox/mode").len(), 1);
            assert_eq!(crate::audit::events_of(root, "approval/policy").len(), 1);
        });
        clear_all_session_permissions();
        crate::sandbox_policy::clear_all_sessions();
    }

    #[test]
    fn approval_never_is_a_deterministic_per_session_policy() {
        clear_all_session_permissions();
        assert_eq!(approval_policy_override("np"), None);
        assert_eq!(effective_approval_policy("np", ApprovalPolicy::Ask), ApprovalPolicy::Ask);
        set_approval_policy("np", ApprovalPolicy::Never);
        assert_eq!(approval_policy_override("np"), Some(ApprovalPolicy::Never));
        assert_eq!(effective_approval_policy("np", ApprovalPolicy::Ask), ApprovalPolicy::Never);
        // other sessions are unaffected
        assert_eq!(effective_approval_policy("other", ApprovalPolicy::Ask), ApprovalPolicy::Ask);
        assert!(ApprovalPolicy::Never.narration().contains("rejected automatically"));
        assert!(ApprovalPolicy::Ask.narration().contains("fails closed"));
        assert_eq!(ApprovalPolicy::parse("NEVER"), Some(ApprovalPolicy::Never));
        assert_eq!(ApprovalPolicy::parse("weird"), None);
        clear_all_session_permissions();
    }

    #[test]
    fn approval_audit_pair_uses_closed_outcomes() {
        use crate::approval::Decision;
        audit_scope("audit-pair", |root| {
            audit_approval_asked("id-1", "s", "t", "run_shell", "call-1", "high risk", ApprovalPolicy::Ask);
            audit_approval_decided("id-1", Decision::Approve);
            let asked = crate::audit::events_of(root, "approval/asked");
            assert_eq!(asked.len(), 1);
            assert_eq!(asked[0]["id"], "id-1");
            assert_eq!(asked[0]["tool"], "run_shell");
            let decided = crate::audit::events_of(root, "approval/decided");
            assert_eq!(decided[0]["id"], "id-1");
            assert_eq!(decided[0]["outcome"], "allowed-once");
            assert_eq!(outcome_name(Decision::Deny), "rejected");
            assert_eq!(outcome_name(Decision::Timeout), "unavailable");
            assert_eq!(outcome_name(Decision::Cancelled), "cancelled");
            assert_eq!(outcome_name(Decision::Unavailable), "unavailable");
            audit_approval_decided("id-1", Decision::Deny);
            let decided = crate::audit::events_of(root, "approval/decided");
            assert_eq!(decided[1]["outcome"], "rejected");
        });
    }
}
