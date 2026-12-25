//! One honest status snapshot for CLI, GUI and status endpoints.
//!
//! Every surface (close sandbox show --json, GET /api/sandbox/status,
//! SettingsView) reads the SAME struct so the capability label, backend,
//! enforcement completeness (full/partial), project trust and permission
//! preset matrix can never disagree between the three faces.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::ToolConfig;
use crate::permissions::{
    self, ApprovalPolicy, DowngradeNotice, PermissionCatalog, PresetEntry, PresetOption,
    PermissionResolution,
};
use crate::project_trust::{self, ProjectTrust};
use crate::sandbox::{self, Capability};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxStatus {
    /// "kernel" | "policy-only" (the same string close sandbox show prints).
    pub capability: String,
    /// true iff capability == kernel.
    pub kernel: bool,
    /// Selected backend runner identity, when one is usable.
    pub runner: Option<String>,
    /// "full" | "partial", when a backend is usable.
    pub enforcement: Option<String>,
    /// Human sentence: what confines children and any downgrade/fallback note.
    pub detail: String,
    /// Configured mode short spelling ("workspace" | "read-only" | "danger").
    pub mode: String,
    /// Canonical reference mode name ("workspace-write" | ...).
    pub canonical_mode: String,
    /// Deployment default approval policy ("ask" | "never").
    pub approval_policy: String,
    /// Canonical workspace root the status was taken for.
    pub workspace: String,
    /// Project trust level ("untrusted" | "trusted").
    pub trust: String,
    /// Selectable preset catalog (availability is trust-aware).
    pub catalog: PermissionCatalog,
    /// Preset matching the configured mode + approval policy ("custom" when none).
    pub current_preset: String,
    /// Effective resolution of the configured default preset under this trust.
    pub default_resolution: PermissionResolution,
    /// Downgrade notice for the configured mode under project trust, if any
    /// (e.g. danger configured in an untrusted project).
    pub downgrade: Option<DowngradeNotice>,
}

/// Build the status snapshot from the effective configuration and a workspace.
pub fn status_for(tools: &ToolConfig, workspace: &Path) -> SandboxStatus {
    let capability = sandbox::capability();
    let described = sandbox::provider_description();
    let canonical_workspace = std::fs::canonicalize(workspace)
        .unwrap_or_else(|_| workspace.to_path_buf());
    let trust = project_trust::trust_for(&canonical_workspace);
    let table: Vec<PresetEntry> = tools.preset_table().unwrap_or_else(|_| permissions::default_preset_table());
    let default_approval = tools.approval_policy_value();
    let mode = sandbox::SandboxMode::parse(&tools.sandbox);
    let current_preset = permissions::derive_preset(&table, None, mode, default_approval);
    // The configured default preset: explicit default_preset, else the preset
    // matching the configured knobs (custom falls back to the trust default).
    let requested_default = tools
        .default_preset
        .clone()
        .filter(|name| permissions::find_entry(&table, name).is_some())
        .unwrap_or_else(|| match trust {
            // Untrusted projects default to read-only unless the user pinned a
            // preset explicitly; trusted projects follow the configured knobs.
            ProjectTrust::Untrusted => {
                if permissions::find_entry(&table, "read-only").is_some() {
                    "read-only".to_string()
                } else {
                    current_preset.clone()
                }
            }
            ProjectTrust::Trusted => {
                if current_preset == permissions::CUSTOM_PRESET {
                    if permissions::find_entry(&table, "workspace-write").is_some() {
                        "workspace-write".to_string()
                    } else {
                        table.first().map(|e| e.name.clone()).unwrap_or_else(|| "custom".into())
                    }
                } else {
                    current_preset.clone()
                }
            }
        });
    let default_resolution = permissions::resolve_effective(&table, trust, &requested_default)
        .unwrap_or_else(|_| PermissionResolution {
            requested: requested_default.clone(),
            preset: current_preset.clone(),
            sandbox: mode,
            approval: default_approval,
            trust,
            downgrade: None,
        });
    let catalog = permissions::catalog(&table, tools.default_preset.as_deref(), trust);
    let downgrade = if trust == ProjectTrust::Untrusted && mode == sandbox::SandboxMode::Danger {
        let to = permissions::derive_preset(&table, None, sandbox::SandboxMode::Workspace, ApprovalPolicy::Ask);
        Some(DowngradeNotice {
            from: "danger-full-access".into(),
            to: to.clone(),
            reason: "danger_full_access_requires_trust".into(),
            message: format!(
                "Project is untrusted: configured danger sandbox is not a selectable preset here; select \"{to}\" or trust the project (close trust set <path> trusted).",
            ),
        })
    } else {
        default_resolution.downgrade.clone()
    };
    let detail = match (capability, described) {
        (Capability::Kernel, Some(d)) => format!(
            "Kernel sandbox active: runner {} enforces the {} policy with {} enforcement ({}).",
            d.runner.as_str(),
            crate::sandbox::canonical_mode_name(mode),
            d.enforcement.as_str(),
            if d.enforcement == crate::sandbox_provider::Enforcement::Partial {
                "partial: older kernel ABI or ACL boundary limits coverage; callers needing an absolute boundary must not treat it as full"
            } else {
                "every promised file effect is governed"
            }
        ),
        (Capability::Kernel, None) => {
            "Kernel sandbox active (operator-configured runner asserts full enforcement).".to_string()
        }
        _ => "No kernel sandbox backend is usable on this host (policy-only): confined tool calls fail closed instead of running unconfined; fix the backend or explicitly opt into danger.".to_string(),
    };
    SandboxStatus {
        capability: capability.as_str().to_string(),
        kernel: capability == Capability::Kernel,
        runner: described.map(|d| d.runner.as_str().to_string()),
        enforcement: described.map(|d| d.enforcement.as_str().to_string()),
        detail,
        mode: mode.as_str().to_string(),
        canonical_mode: crate::sandbox::canonical_mode_name(mode).to_string(),
        approval_policy: default_approval.as_str().to_string(),
        workspace: canonical_workspace.to_string_lossy().to_string(),
        trust: trust.as_str().to_string(),
        catalog,
        current_preset,
        default_resolution,
        downgrade,
    }
}

/// Presentation for one preset option under a trust level (shared by GUI DTO).
pub fn option_view(option: &PresetOption) -> Option<&'static str> {
    let _ = option;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_honest_capability_and_backend() {
        let dir = tempfile::tempdir().unwrap();
        let tools = ToolConfig::default();
        let status = status_for(&tools, dir.path());
        assert_eq!(status.capability, sandbox::capability().as_str());
        assert_eq!(status.kernel, sandbox::capability() == Capability::Kernel);
        assert_eq!(status.runner.is_some(), status.kernel);
        if status.kernel {
            assert!(matches!(status.enforcement.as_deref(), Some("full") | Some("partial")));
            assert!(status.detail.contains("Kernel sandbox active"), "{}", status.detail);
        } else {
            assert!(status.detail.contains("fail closed"), "{}", status.detail);
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(status.capability, "kernel");
            assert_eq!(status.runner.as_deref(), Some("seatbelt"));
            assert_eq!(status.enforcement.as_deref(), Some("full"));
        }
    }

    #[test]
    fn status_exposes_trust_matrix_and_preset_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let tools = ToolConfig::default();
        let status = status_for(&tools, dir.path());
        assert_eq!(status.trust, "untrusted");
        let danger = status.catalog.options.iter().find(|o| o.value == "danger-full-access").unwrap();
        assert!(!danger.available, "untrusted projects cannot select danger-full-access");
        assert!(status.catalog.options.iter().find(|o| o.value == "workspace-write").unwrap().available);
        assert_eq!(status.approval_policy, "ask");
        // Configuring danger in an untrusted project surfaces a downgrade notice.
        let mut danger_tools = tools.clone();
        danger_tools.sandbox = "danger".into();
        danger_tools.approval_policy = "never".into();
        let status = status_for(&danger_tools, dir.path());
        let d = status.downgrade.expect("untrusted danger notice");
        assert_eq!(d.reason, "danger_full_access_requires_trust");
        assert!(d.message.contains("untrusted"), "{}", d.message);
    }
}
