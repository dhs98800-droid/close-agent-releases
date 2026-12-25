//! Plugin manifests — one installable unit an outside author ships.
//!
//! Before 1.3.0 a "plugin" was a bare wasm module: it could add a tool and
//! nothing else. A skill pack could not ship WITH the tool, an MCP server could
//! not be declared next to it, and a hook had nowhere to live. the reference TUI's answer is
//! a manifest directory (the reference implementation manifest parser) that bundles all of it;
//! this is the same idea in TOML, which the rest of our config already speaks.
//!
//! Layout:
//!
//!   <install root>/<id>/plugin.toml
//!   <install root>/<id>/skills/<name>/SKILL.md
//!   <install root>/<id>/hooks.json          (optional, same schema as the user file)
//!
//! plugin.toml:
//!
//!   id = "aws-ops"
//!   name = "AWS Ops"
//!   version = "1.0.0"
//!   description = "Deploy helpers"
//!   skills = ["skills"]                  # dirs, relative to the plugin root
//!
//!   [[mcp]]
//!   id = "aws"
//!   command = "uvx"
//!   args = ["aws-mcp"]
//!
//!   [[hooks]]
//!   event = "pre_tool_use"
//!   matcher = "run_shell"
//!   command = "scripts/guard.sh"
//!
//! Everything here is DATA. Installing a plugin copies files; it never executes
//! anything. Hooks and MCP servers only run when a turn uses them, under the same
//! sandbox policy as every other child process.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One MCP server a plugin declares.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct PluginMcp {
    pub id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: String,
}

/// A validated plugin manifest.
#[derive(Debug, Clone, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// Skill directories, relative to the plugin root.
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub mcp: Vec<PluginMcp>,
    /// Hook definitions; the schema matches hooks.json.
    #[serde(default)]
    pub hooks: Vec<crate::hooks::HookDef>,
    /// Where this manifest was read from (not serialized).
    #[serde(skip)]
    pub dir: PathBuf,
}

impl PluginManifest {
    /// Absolute skill roots this plugin contributes.
    ///
    /// P2-70: a skill entry must resolve INSIDE the plugin directory. A
    /// symlink (or any path that canonicalises outside) is dropped with a
    /// warning instead of registering an arbitrary directory as a skill root.
    pub fn skill_roots(&self) -> Vec<PathBuf> {
        let root_real = self.dir.canonicalize().unwrap_or_else(|_| self.dir.clone());
        self.skills
            .iter()
            .filter_map(|s| {
                let candidate = self.dir.join(s.trim());
                if !candidate.is_dir() {
                    return None;
                }
                let real = candidate.canonicalize().ok()?;
                if real.starts_with(&root_real) {
                    Some(real)
                } else {
                    tracing::warn!(
                        plugin = %self.id,
                        path = %candidate.display(),
                        "plugin skill root resolves outside the plugin directory; ignored"
                    );
                    None
                }
            })
            .collect()
    }
}

/// The install root: <data root>/plugins/ (the same directory wasm plugins use).
pub fn install_root() -> PathBuf {
    // A test (or an embedder) may point the root elsewhere. This also keeps the
    // unit tests from installing into the real ~/.local/share/close/plugins and
    // silently changing the system prompt of every later run.
    if let Ok(dir) = std::env::var("CLOSE_PLUGIN_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    crate::paths::plugin_dir()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Load one plugin directory. It must contain plugin.toml.
pub fn load(dir: &Path) -> Result<PluginManifest, String> {
    let file = dir.join("plugin.toml");
    let raw = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut m: PluginManifest =
        toml::from_str(&raw).map_err(|e| format!("{}: {e}", file.display()))?;
    m.id = m.id.trim().to_string();
    if !valid_id(&m.id) {
        return Err(format!(
            "invalid plugin id {:?} (letters, digits, '-', '_', '.'; 1-64; no path separators)",
            m.id
        ));
    }
    // The directory name IS the id: two plugins must not fight over one name,
    // and the loader must be able to find a plugin by id again.
    if let Some(dir_name) = dir.file_name().map(|s| s.to_string_lossy().to_string()) {
        if !dir_name.is_empty() && dir_name != m.id {
            return Err(format!(
                "plugin id {:?} does not match its directory {:?}",
                m.id, dir_name
            ));
        }
    }
    for h in &m.hooks {
        if crate::hooks::HookEvent::parse(&h.event).is_none() {
            return Err(format!("unknown hook event {:?}", h.event));
        }
        if h.command.trim().is_empty() {
            return Err("a plugin hook has an empty command".to_string());
        }
    }
    for s in &m.skills {
        if s.contains("..") {
            return Err(format!("skill path {s:?} may not contain .."));
        }
        // P2-70: empty and absolute entries used to slide through (empty joined
        // the plugin root itself; absolute replaced it), breaking the
        // "relative to the plugin root" contract.
        let trimmed = s.trim();
        let unified = trimmed.replace('\\', "/");
        if trimmed.is_empty()
            || unified.starts_with('/')
            || (unified.len() >= 2 && unified.as_bytes()[1] == b':')
        {
            return Err(format!(
                "skill path {s:?} must be a non-empty path relative to the plugin root"
            ));
        }
    }
    m.dir = dir.to_path_buf();
    Ok(m)
}

/// Every installed manifest plugin, sorted by id. A broken manifest is skipped
/// with a warning — one bad plugin must not take the loader down.
/// Ids disabled through the extension registry sidecar.
pub fn disabled_ids() -> Vec<String> {
    let path = install_root().join("disabled.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .unwrap_or_default()
}

pub fn installed() -> Vec<PluginManifest> {
    let root = install_root();
    let disabled = disabled_ids();
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return out;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("plugin.toml").is_file())
        .collect();
    dirs.sort();
    for d in dirs {
        match load(&d) {
            Ok(m) => {
                if !disabled.iter().any(|id| id == &m.id) {
                    out.push(m);
                }
            }
            Err(e) => tracing::warn!(dir = %d.display(), error = %e, "ignoring invalid plugin"),
        }
    }
    out
}

/// Install a plugin directory by COPYING it into the install root.
///
/// Data only: nothing is executed. An existing install with the same id is
/// replaced (the caller is expected to confirm — the CLI prints what it does).
pub fn install(src: &Path) -> Result<PluginManifest, String> {
    let manifest = load(src)?;
    let root = install_root();
    std::fs::create_dir_all(&root).map_err(|e| format!("{}: {e}", root.display()))?;
    let dest = root.join(&manifest.id);
    // v3.0.6 (P1): the old install used to be DELETED first, then copied. A copy
    // that failed midway (disk full, an unreadable source file, a permission
    // error) left the user with no plugin at all and a half-written new one --
    // and "install" is the operation that must never lose the working version.
    //
    // The copy now lands in a staging directory that is validated as a plugin
    // (its own parent is named after the id, so the same checks apply), and only
    // then swapped in with renames. The swap keeps the old directory until the
    // new one is in place and puts it back if that fails.
    let token = format!("{}-{}", std::process::id(), crate::task_ledger::now_ms());
    let stage_root = root.join(format!(".staging-{token}"));
    let staged = stage_root.join(&manifest.id);
    let _ = std::fs::remove_dir_all(&stage_root);
    if let Err(e) = copy_tree(src, &staged) {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(format!(
            "could not copy the plugin; the installed version was left alone: {e}"
        ));
    }
    // A truncated copy is worse than no upgrade: it would replace a working
    // plugin with one that cannot load.
    if let Err(e) = load(&staged) {
        let _ = std::fs::remove_dir_all(&stage_root);
        return Err(format!(
            "the copied plugin does not load; the installed version was left alone: {e}"
        ));
    }
    if !dest.exists() {
        std::fs::rename(&staged, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        let _ = std::fs::remove_dir_all(&stage_root);
        return load(&dest);
    }
    let backup = root.join(format!(".replaced-{token}"));
    std::fs::rename(&dest, &backup).map_err(|e| format!("{}: {e}", dest.display()))?;
    match std::fs::rename(&staged, &dest) {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(&backup);
            let _ = std::fs::remove_dir_all(&stage_root);
            load(&dest)
        }
        Err(e) => {
            // Put the old install back: a failed upgrade must not uninstall.
            let _ = std::fs::remove_dir_all(&stage_root);
            // P2-71: never swallow a failed restore. If the backup cannot be
            // renamed back, the old plugin is still sitting in the hidden
            // backup directory — name that path so it is recoverable and the
            // failure is not reported as a plain "could not install".
            match std::fs::rename(&backup, &dest) {
                Ok(()) => Err(rollback_outcome(&dest, &backup, &e.to_string(), None)),
                Err(re) => Err(rollback_outcome(&dest, &backup, &e.to_string(), Some(&re.to_string()))),
            }
        }
    }
}

/// P2-71: the error text for a failed install swap, including the backup's real
/// location when restoring the previous version also failed.
fn rollback_outcome(dest: &Path, backup: &Path, install_err: &str, restore_err: Option<&str>) -> String {
    match restore_err {
        None => format!(
            "could not install into {}: {install_err}; the previous version was restored",
            dest.display()
        ),
        Some(re) => format!(
            "could not install into {}: {install_err}; restoring the previous version ALSO failed ({re}). The previous version is kept at {} — rename it back manually.",
            dest.display(),
            backup.display()
        ),
    }
}

fn copy_tree(src: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    let entries = std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))?;
    for entry in entries.filter_map(|e| e.ok()) {
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else if from.is_file() {
            std::fs::copy(&from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "close_plugin_{tag}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(root: &Path, id: &str, body: &str) -> PathBuf {
        let d = root.join(id);
        std::fs::create_dir_all(d.join("skills/review")).unwrap();
        std::fs::write(
            d.join("skills/review/SKILL.md"),
            "---\nname: review\ndescription: d\n---\nbody",
        )
        .unwrap();
        std::fs::write(d.join("plugin.toml"), body).unwrap();
        d
    }

    #[test]
    fn a_manifest_bundles_skills_mcp_and_hooks() {
        let root = tmp("ok");
        let d = write(
            &root,
            "aws-ops",
            "id = \"aws-ops\"\nname = \"AWS Ops\"\nversion = \"1.0.0\"\ndescription = \"Deploy\"\nskills = [\"skills\"]\n\n[[mcp]]\nid = \"aws\"\ncommand = \"uvx\"\nargs = [\"aws-mcp\"]\n\n[[hooks]]\nevent = \"pre_tool_use\"\nmatcher = \"run_shell\"\ncommand = \"scripts/guard.sh\"\n",
        );
        let m = load(&d).unwrap();
        assert_eq!(m.id, "aws-ops");
        assert_eq!(m.mcp[0].id, "aws");
        assert_eq!(m.hooks[0].command, "scripts/guard.sh");
        let roots = m.skill_roots();
        assert_eq!(roots.len(), 1);
        assert!(roots[0].join("review/SKILL.md").is_file());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn id_must_match_its_directory_and_reject_paths() {
        let root = tmp("bad");
        let d = write(&root, "other-dir", "id = \"aws-ops\"\nname = \"x\"\n");
        assert!(load(&d).unwrap_err().contains("does not match"));
        let d2 = write(&root, "evil", "id = \"evil\"\nskills = [\"../..\"]\n");
        assert!(load(&d2).unwrap_err().contains("may not contain .."));
        std::fs::remove_dir_all(&root).ok();
    }


    /// v3.0.6 (P1): a copy that fails midway must leave the installed plugin
    /// alone. Before the fix the old directory was deleted first, so the user
    /// lost the working version and got a half-written replacement.
    #[test]
    fn a_failed_copy_leaves_the_installed_version_intact() {
        let _g = plugin_env_guard();
        let root = tmp("atomic");
        let prev = std::env::var("CLOSE_PLUGIN_DIR").ok();
        std::env::set_var("CLOSE_PLUGIN_DIR", root.join("installed"));

        let v1 = write(
            &root,
            "atomic",
            "id = \"atomic\"\nname = \"Atomic\"\nversion = \"1.0.0\"\nskills = [\"skills\"]\n",
        );
        install(&v1).expect("install 1.0.0");

        // A newer source that cannot be fully read: one unreadable file.
        std::fs::write(
            v1.join("plugin.toml"),
            "id = \"atomic\"\nname = \"Atomic\"\nversion = \"2.0.0\"\nskills = [\"skills\"]\n",
        )
        .unwrap();
        let unreadable = v1.join("skills/review/secret.md");
        std::fs::write(&unreadable, "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let err = install(&v1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(err.is_err(), "an unreadable source file must fail the install");
            // The installed version is still 1.0.0 and still loads.
            let installed = load(&install_root().join("atomic")).expect("old plugin still installs");
            assert_eq!(installed.version, "1.0.0", "the working version must survive");
            assert!(install_root().join("atomic/plugin.toml").is_file());
            assert!(
                !std::fs::read_dir(install_root())
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with(".staging-")),
                "no staging directory may be left behind"
            );
        }
        #[cfg(not(unix))]
        {
            let _ = err;
        }

        match prev {
            Some(v) => std::env::set_var("CLOSE_PLUGIN_DIR", v),
            None => std::env::remove_var("CLOSE_PLUGIN_DIR"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// A successful upgrade still replaces the old copy, and leaves no staging
    /// or backup directories behind.
    #[test]
    fn a_successful_upgrade_replaces_the_plugin_cleanly() {
        let _g = plugin_env_guard();
        let root = tmp("upgrade");
        let prev = std::env::var("CLOSE_PLUGIN_DIR").ok();
        std::env::set_var("CLOSE_PLUGIN_DIR", root.join("installed"));
        let d = write(
            &root,
            "up",
            "id = \"up\"\nname = \"Up\"\nversion = \"1.0.0\"\nskills = [\"skills\"]\n",
        );
        install(&d).expect("install 1");
        std::fs::write(
            d.join("plugin.toml"),
            "id = \"up\"\nname = \"Up\"\nversion = \"2.0.0\"\nskills = [\"skills\"]\n",
        )
        .unwrap();
        let m = install(&d).expect("install 2");
        assert_eq!(m.version, "2.0.0");
        assert_eq!(load(&install_root().join("up")).unwrap().version, "2.0.0");
        assert!(
            !std::fs::read_dir(install_root())
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with('.')),
            "no staging/backup leftovers"
        );
        match prev {
            Some(v) => std::env::set_var("CLOSE_PLUGIN_DIR", v),
            None => std::env::remove_var("CLOSE_PLUGIN_DIR"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    fn plugin_env_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        crate::util::lock_recover(LOCK.get_or_init(|| std::sync::Mutex::new(())))
    }
    #[test]
    fn install_copies_and_bad_hooks_are_rejected() {
        // v3.0.6: CLOSE_PLUGIN_DIR is process-global, so every test that sets it
        // takes the same lock. Without it two tests racing on the variable sent
        // one install to the other's root (the assertions did not change).
        let _g = plugin_env_guard();
        let root = tmp("inst");
        let d = write(&root, "good", "id = \"good\"\nname = \"Good\"\nskills = [\"skills\"]\n");
        let prev = std::env::var("CLOSE_PLUGIN_DIR").ok();
        std::env::set_var("CLOSE_PLUGIN_DIR", root.join("installed"));
        let m = install(&d).unwrap();
        assert_eq!(m.id, "good");
        assert!(install_root().join("good/plugin.toml").is_file());
        match prev {
            Some(v) => std::env::set_var("CLOSE_PLUGIN_DIR", v),
            None => std::env::remove_var("CLOSE_PLUGIN_DIR"),
        }

        let bad = write(
            &root,
            "bad",
            "id = \"bad\"\n[[hooks]]\nevent = \"nope\"\ncommand = \"x\"\n",
        );
        assert!(load(&bad).unwrap_err().contains("unknown hook event"));
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod v312_p2c_tests {
    use super::*;

    /// P2-70: absolute / empty / symlinked skill entries broke the "relative to
    /// the plugin root" contract.
    #[test]
    fn p2_70_skill_paths_stay_inside_the_plugin_directory() {
        let root = std::env::temp_dir().join(format!("close_p2c_plugin_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let d = root.join("p1");
        std::fs::create_dir_all(d.join("skills")).unwrap();
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();

        let write_manifest = |skills: &str| {
            std::fs::write(
                d.join("plugin.toml"),
                format!("id = \"p1\"\nname = \"P1\"\nskills = [{skills}]\n"),
            )
            .unwrap();
        };

        write_manifest("\"\"");
        let err = load(&d).expect_err("empty skill path must be rejected");
        assert!(err.contains("relative"), "{err}");

        write_manifest(&format!(
            "\"{}\"",
            outside.display().to_string().replace('\\', "\\\\")
        ));
        let err = load(&d).expect_err("absolute skill path must be rejected");
        assert!(err.contains("relative"), "{err}");

        write_manifest("\"C:\\\\outside\"");
        assert!(load(&d).is_err(), "drive-prefixed path must be rejected");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, d.join("link")).unwrap();
            write_manifest("\"link\"");
            let m = load(&d).expect("a relative path loads");
            assert!(
                m.skill_roots().is_empty(),
                "a symlink escaping the plugin dir must not become a skill root"
            );
        }

        write_manifest("\"skills\"");
        let m = load(&d).unwrap();
        let roots = m.skill_roots();
        assert_eq!(roots.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// P2-71: a failed rollback used to be swallowed; the error must name the
    /// backup directory where the old plugin is actually sitting.
    #[test]
    fn p2_71_restore_failure_names_the_backup_directory() {
        let dest = std::path::Path::new("/plugins/atomic");
        let backup = std::path::Path::new("/plugins/.replaced-1-2");
        let msg = rollback_outcome(dest, backup, "copy failed", Some("permission denied"));
        assert!(msg.contains("ALSO failed"), "{msg}");
        assert!(msg.contains(&backup.display().to_string()), "{msg}");
        let restored = rollback_outcome(dest, backup, "copy failed", None);
        assert!(restored.contains("previous version was restored"), "{restored}");
    }
}
