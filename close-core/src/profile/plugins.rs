use super::*;

/// Enable or disable one plugin row by editing the profile's own patch file
/// (reference plugin-manager semantics): the last matching override is updated, or
/// appended when none matches; a toggle-only override that matches what the
/// bundles already give is removed so the profile records only departures.
pub fn set_plugin_enabled_in(
    root: &Path,
    profile_name: &str,
    id: &str,
    name: Option<&str>,
    enabled: bool,
) -> Result<bool, ProfileError> {
    if id.trim().is_empty() {
        return Err(ProfileError::PatchFile {
            path: "<request>".into(),
            reason: "plugin row id must not be empty".into(),
        });
    }
    let pdir = profile_dir(root, profile_name);
    let manifest_path = pdir.join(PROFILE_MANIFEST);
    // Materialize the shipped-template profile so the override has a home.
    if !manifest_path.exists() {
        let bundles: Vec<String> = template_for(profile_name)
            .map(|t| t.bundles.iter().map(|s| s.to_string()).collect())
            .unwrap_or_else(|| {
                DEFAULT_PROFILE_BUNDLES
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            });
        std::fs::create_dir_all(&pdir).map_err(|e| ProfileError::ProfileManifest {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
        let profile_file = ProfileFile {
            profile: ProfileMeta {
                name: profile_name.to_string(),
                description: String::new(),
                bundles,
                patch: None,
            },
        };
        let rendered = toml::to_string_pretty(&profile_file)
            .map_err(|e| ProfileError::Serialize(e.to_string()))?;
        std::fs::write(&manifest_path, rendered).map_err(|e| ProfileError::ProfileManifest {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
    }
    let raw_manifest =
        std::fs::read_to_string(&manifest_path).map_err(|e| ProfileError::ProfileManifest {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
    let manifest: ProfileFile =
        toml::from_str(&raw_manifest).map_err(|e| ProfileError::ProfileManifest {
            path: manifest_path.display().to_string(),
            reason: e.to_string(),
        })?;
    let patch_path = match &manifest.profile.patch {
        Some(decl) => decl
            .files()
            .into_iter()
            .next()
            .map(|f| pdir.join(f))
            .unwrap_or_else(|| pdir.join(PROFILE_PATCH)),
        None => pdir.join(PROFILE_PATCH),
    };
    let entries: Vec<PatchEntry> = if patch_path.exists() {
        let raw = std::fs::read_to_string(&patch_path).map_err(|e| ProfileError::PatchFile {
            path: patch_path.display().to_string(),
            reason: e.to_string(),
        })?;
        if is_comments_only(&raw) {
            Vec::new()
        } else {
            parse_patch_list(&patch_path.display().to_string(), &raw)?
        }
    } else {
        Vec::new()
    };
    let base_raw = std::fs::read_to_string(root.join("config.toml")).ok();
    let overlays = overlay_patch_paths();
    let matches_row = |r: &&Row| {
        r.kind == "plugin"
            && (r.id == id || name.map(|n| r.name.as_deref() == Some(n)).unwrap_or(false))
    };
    let eval = |list: &[PatchEntry]| -> Result<bool, ProfileError> {
        let comp = compose_inner(
            root,
            profile_name,
            &overlays,
            base_raw.as_deref(),
            Some(list),
        )?;
        let row = comp
            .report
            .rows
            .iter()
            .filter(|r| r.kind == "plugin")
            .rfind(matches_row);
        Ok(row.map(|r| !r.disabled).unwrap_or(false))
    };
    let row_exists = compose_inner(root, profile_name, &overlays, base_raw.as_deref(), None)?
        .report
        .rows
        .iter()
        .any(|r| {
            r.kind == "plugin"
                && (r.id == id || name.map(|n| r.name.as_deref() == Some(n)).unwrap_or(false))
        });
    if !row_exists {
        return Err(ProfileError::PatchFile {
            path: patch_path.display().to_string(),
            reason: format!("plugin row '{id}' is not declared by any active bundle"),
        });
    }
    let current = eval(&entries)?;
    if current == enabled {
        return Ok(false);
    }
    let target = entries.iter().rposition(|p| {
        !p.id.trim().is_empty()
            && p.id == id
            && p.insert.is_empty()
            && match (name, &p.name) {
                (Some(want), Some(have)) => want == have,
                (Some(_), None) => true,
                (None, _) => true,
            }
    });
    let next: Vec<PatchEntry> = match target {
        Some(i) => {
            let mut without = entries.clone();
            let removed = without.remove(i);
            if removed.is_only_toggle() && eval(&without)? == enabled {
                without
            } else {
                let mut updated = entries.clone();
                updated[i].disabled = Some(!enabled);
                updated
            }
        }
        None => {
            let mut appended = entries.clone();
            appended.push(PatchEntry {
                id: id.to_string(),
                name: name.map(str::to_string),
                kind: None,
                disabled: Some(!enabled),
                config: None,
                merge: None,
                create: false,
                remove: false,
                insert: Vec::new(),
            });
            appended
        }
    };
    let got = eval(&next)?;
    if got != enabled {
        return Err(ProfileError::PatchFile {
            path: patch_path.display().to_string(),
            reason: format!("toggle did not converge (wanted enabled={enabled}, got {got})"),
        });
    }
    write_patch_file_atomic(&patch_path, &next)?;
    Ok(true)
}

/// Toggle a plugin row in the active profile and reload immediately.
pub fn toggle_plugin_row(
    id: &str,
    name: Option<&str>,
    enabled: bool,
) -> Result<ToggleOutcome, String> {
    let root = crate::paths::config_root();
    let profile = active_profile_name();
    let changed =
        set_plugin_enabled_in(&root, &profile, id, name, enabled).map_err(|e| e.to_string())?;
    let reload = if changed {
        Some(global_hmr().reload_now().map_err(|e| e.to_string())?)
    } else {
        None
    };
    Ok(ToggleOutcome {
        changed,
        enabled,
        reload,
    })
}
