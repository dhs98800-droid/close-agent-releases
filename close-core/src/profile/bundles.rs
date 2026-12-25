use super::*;

pub fn template_for(name: &str) -> Option<&'static ProfileTemplate> {
    PROFILE_TEMPLATES.iter().find(|t| t.name == name)
}

pub fn is_retired_bundle(name: &str) -> bool {
    RETIRED_BUNDLES.contains(&name)
}

pub(super) fn builtin_bundles() -> &'static HashMap<&'static str, (&'static str, Vec<&'static str>)>
{
    static CELL: OnceLock<HashMap<&'static str, (&'static str, Vec<&'static str>)>> =
        OnceLock::new();
    CELL.get_or_init(|| {
        let mut m = HashMap::new();
        m.insert(
            "@close/base",
            (
                "Close base services",
                vec![
                    r#"
[[patch]]
id = "service-provider"
name = "@close/provider"
kind = "plugin"
create = true

[[patch]]
id = "service-tools"
name = "@close/tools"
kind = "plugin"
create = true

[[patch]]
id = "service-sandbox"
name = "@close/sandbox"
kind = "plugin"
create = true

[[patch]]
id = "service-mcp"
name = "@close/mcp"
kind = "plugin"
create = true

[[patch]]
id = "service-storage"
name = "@close/storage"
kind = "plugin"
create = true

[[patch]]
id = "service-approval"
name = "@close/approval"
kind = "plugin"
create = true

[[patch]]
id = "service-plugins"
name = "@close/plugins"
kind = "plugin"
create = true
"#,
                ],
            ),
        );
        m.insert(
            "@close/desktop",
            (
                "Desktop composition layer",
                vec![
                    r#"
[[patch]]
id = "service-plugins"
disabled = false
"#,
                ],
            ),
        );
        m.insert(
            "@close/cli",
            (
                "CLI composition layer",
                vec![
                    r#"
[[patch]]
id = "service-plugins"
disabled = false
"#,
                ],
            ),
        );
        m.insert(
            "@close/network-strict",
            (
                "Strict egress network mode",
                vec![
                    r#"
[[patch]]
id = "net"
merge = { mode = "strict" }
"#,
                ],
            ),
        );
        m.insert(
            "@close/sandbox-readonly",
            (
                "Read-only sandbox policy",
                vec![
                    r#"
[[patch]]
id = "tools"
merge = { sandbox = "read-only" }
"#,
                ],
            ),
        );
        m
    })
}

/// Current host platform name as bundle manifests spell it.
pub fn host_platform() -> String {
    match std::env::consts::OS {
        "macos" => "macos".to_string(),
        "windows" => "windows".to_string(),
        "linux" => "linux".to_string(),
        other => other.to_string(),
    }
}

pub(super) fn platform_allowed(declared: &[String]) -> bool {
    if declared.is_empty() {
        return true;
    }
    let host = host_platform();
    declared.iter().any(|p| {
        let lower = p.trim().to_ascii_lowercase();
        let norm = match lower.as_str() {
            "darwin" | "macos" | "mac" | "osx" => "macos",
            "win32" | "win" | "windows" => "windows",
            "linux" => "linux",
            other => other,
        };
        norm == host
    })
}

/// The active profile name: `CLOSE_PROFILE` when set, else `default`.
pub fn active_profile_name() -> String {
    match std::env::var(ENV_PROFILE) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => DEFAULT_PROFILE_NAME.to_string(),
    }
}

/// Overlay patch paths from `CLOSE_PATCH` (OS path-list separated).
pub fn overlay_patch_paths() -> Vec<PathBuf> {
    match std::env::var(ENV_PATCH) {
        Ok(v) if !v.trim().is_empty() => std::env::split_paths(&v)
            .filter(|p| !p.as_os_str().is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// True when any user layer file exists, i.e. `Config::load` must run the
/// layered composition instead of the legacy single-file load.
pub fn user_layers_present() -> bool {
    let root = crate::paths::config_root();
    let profile = active_profile_name();
    profile_dir(&root, &profile).exists()
        || root.join(HOME_PATCH).exists()
        || !overlay_patch_paths().is_empty()
        || std::env::var(ENV_PROFILE)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
}

pub fn profile_dir(root: &Path, name: &str) -> PathBuf {
    root.join(PROFILES_DIR).join(name)
}

pub fn default_bundle_patch_path(root: &Path, bundle: &str) -> PathBuf {
    root.join(BUNDLES_DIR).join(bundle).join(PROFILE_PATCH)
}

pub fn bundle_dir(root: &Path, bundle: &str) -> PathBuf {
    root.join(BUNDLES_DIR).join(bundle)
}
