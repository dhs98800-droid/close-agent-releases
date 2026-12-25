use super::*;

impl PatchDecl {
    pub fn files(&self) -> Vec<&str> {
        match self {
            PatchDecl::One(s) => vec![s.as_str()],
            PatchDecl::Many(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

impl PatchEntry {
    pub(super) fn is_only_toggle(&self) -> bool {
        self.config.is_none()
            && self.merge.is_none()
            && !self.create
            && !self.remove
            && self.insert.is_empty()
            && self.kind.is_none()
    }
}

impl Composition {
    /// Render the composed document as TOML for `Config` parsing.
    pub fn to_toml_string(&self) -> Result<String, ProfileError> {
        toml::to_string_pretty(&toml::Value::Table(self.doc.clone()))
            .map_err(|e| ProfileError::Serialize(e.to_string()))
    }

    /// Parse the composed document into a `Config` WITHOUT resolving key
    /// references (safe on watcher threads).
    pub fn to_config_prefs(&self) -> Result<Config, ProfileError> {
        let raw = self.to_toml_string()?;
        toml::from_str::<Config>(&raw).map_err(|e| ProfileError::Validation(e.to_string()))
    }

    /// Whether the plugin row with this name/id is enabled by this composition.
    pub fn plugin_enabled(&self, id: &str, name: &str) -> bool {
        self.report
            .rows
            .iter()
            .filter(|r| r.kind == "plugin")
            .rfind(|r| r.id == id || r.name.as_deref() == Some(name))
            .map(|r| !r.disabled)
            .unwrap_or(false)
    }
}

pub(super) fn is_comments_only(raw: &str) -> bool {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .count()
        == 0
}

pub(super) fn parse_patch_list(
    path_label: &str,
    raw: &str,
) -> Result<Vec<PatchEntry>, ProfileError> {
    let doc: PatchFileDoc = toml::from_str(raw).map_err(|e| ProfileError::PatchFile {
        path: path_label.to_string(),
        reason: e.to_string(),
    })?;
    for (i, p) in doc.patch.iter().enumerate() {
        if p.id.trim().is_empty() && p.insert.is_empty() {
            return Err(ProfileError::PatchFile {
                path: path_label.to_string(),
                reason: format!("entry {} has neither id nor insert", i + 1),
            });
        }
    }
    Ok(doc.patch)
}

pub(super) fn read_user_patch(path: &Path, label: &str) -> Result<Vec<PatchEntry>, ProfileError> {
    let raw = std::fs::read_to_string(path).map_err(|e| ProfileError::PatchFile {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;
    if is_comments_only(&raw) {
        return Err(ProfileError::EmptyPatchFile {
            path: path.display().to_string(),
        });
    }
    let _ = label;
    parse_patch_list(&path.display().to_string(), &raw)
}

pub(super) fn infer_kind(entry: &PatchEntry) -> String {
    match entry.kind.as_deref() {
        Some(k) => k.trim().to_string(),
        None => {
            if entry.name.is_some() {
                "plugin".to_string()
            } else {
                "config".to_string()
            }
        }
    }
}

pub(super) fn deep_merge(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(a), toml::Value::Table(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (slot, b) => {
            *slot = b.clone();
        }
    }
}

pub(super) fn row_from_entry(entry: &PatchEntry, source: &str, disabled: bool) -> Row {
    let kind = infer_kind(entry);
    let config = entry
        .config
        .clone()
        .or_else(|| entry.merge.clone())
        .unwrap_or_else(|| toml::Value::Table(toml::Table::new()));
    Row {
        id: entry.id.clone(),
        name: entry.name.clone(),
        kind,
        disabled,
        config,
        origin: source.to_string(),
        patched_by: Vec::new(),
    }
}

pub(super) fn push_row(rows: &mut Vec<Row>, entry: &PatchEntry, source: &str) {
    if !entry.id.trim().is_empty() {
        if entry.remove {
            // An inserted row carrying remove=true deletes an existing row of
            // that id instead (patch-list shorthand used by the tests).
            rows.retain(|r| r.id != entry.id);
        } else {
            let row = row_from_entry(entry, source, entry.disabled.unwrap_or(false));
            rows.push(row);
        }
    }
    for nested in &entry.insert {
        push_row(rows, nested, source);
    }
}

pub(super) fn apply_patch_list(
    rows: &mut Vec<Row>,
    patches: &[PatchEntry],
    source: &str,
    warnings: &mut Vec<String>,
) {
    for p in patches {
        // Inserts append rows before the entry's own override (reference ordering).
        for ins in &p.insert {
            push_row(rows, ins, source);
        }
        if p.id.trim().is_empty() {
            continue;
        }
        let idx = rows.iter().rposition(|r| {
            r.id == p.id
                && match (&p.name, &r.name) {
                    (Some(want), Some(have)) => want == have,
                    (Some(_), None) => false,
                    (None, _) => true,
                }
        });
        match idx {
            Some(i) => {
                if p.remove {
                    rows.remove(i);
                    continue;
                }
                let row = &mut rows[i];
                if let Some(k) = &p.kind {
                    row.kind = k.trim().to_string();
                }
                if let Some(d) = p.disabled {
                    row.disabled = d;
                }
                if let Some(cfg) = &p.config {
                    row.config = cfg.clone();
                }
                if let Some(merge) = &p.merge {
                    deep_merge(&mut row.config, merge);
                }
                if !row.patched_by.iter().any(|s| s == source) {
                    row.patched_by.push(source.to_string());
                }
            }
            None => {
                if p.remove {
                    warnings.push(format!("{source}: remove targets unknown entry '{}'", p.id));
                    continue;
                }
                if p.create {
                    let kind = infer_kind(p);
                    let config = p
                        .config
                        .clone()
                        .or_else(|| p.merge.clone())
                        .unwrap_or_else(|| toml::Value::Table(toml::Table::new()));
                    rows.push(Row {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        kind,
                        disabled: p.disabled.unwrap_or(false),
                        config,
                        origin: source.to_string(),
                        patched_by: Vec::new(),
                    });
                } else {
                    warnings.push(format!(
                        "{source}: patch targets unknown entry '{}' (use create = true or insert)",
                        p.id
                    ));
                }
            }
        }
    }
}

pub(super) fn hash_bytes(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Hash every watched path (file contents or absence) into one fingerprint.
/// Missing files hash as `<absent>`, so creating or deleting a layer file
/// changes the fingerprint too.
pub fn fingerprint_paths(paths: &[PathBuf]) -> String {
    let mut hasher = blake3::Hasher::new();
    let mut sorted: Vec<&PathBuf> = paths.iter().collect();
    sorted.sort();
    sorted.dedup();
    for p in sorted {
        hasher.update(p.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        match std::fs::read(p) {
            Ok(bytes) => {
                hasher.update(b"file:");
                hasher.update(bytes.len().to_string().as_bytes());
                hasher.update(b":");
                hasher.update(hash_bytes(&bytes).as_bytes());
            }
            Err(_) => {
                hasher.update(b"absent");
            }
        }
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

/// Compose a profile from an explicit root. Pure with respect to the process
/// environment except for platform detection; callers supply the profile name,
/// overlays and base `config.toml` contents.
pub fn compose_with_root(
    root: &Path,
    profile_name: &str,
    overlays: &[PathBuf],
    base_config_raw: Option<&str>,
) -> Result<Composition, ProfileError> {
    compose_inner(root, profile_name, overlays, base_config_raw, None)
}

/// Internal composition with an optional in-memory replacement for the
/// profile's own patch file (used by `set_plugin_enabled_in` to evaluate
/// hypothetical patch edits without touching disk).
pub(super) fn compose_inner(
    root: &Path,
    profile_name: &str,
    overlays: &[PathBuf],
    base_config_raw: Option<&str>,
    override_profile_patches: Option<&[PatchEntry]>,
) -> Result<Composition, ProfileError> {
    let mut report = CompositionReport {
        profile: profile_name.to_string(),
        profile_dir: None,
        bundles: Vec::new(),
        skipped_bundles: Vec::new(),
        layers: Vec::new(),
        rows: Vec::new(),
        warnings: Vec::new(),
        watched_paths: Vec::new(),
        fingerprint: String::new(),
        user_config_present: base_config_raw.is_some(),
    };
    let mut watched: Vec<PathBuf> = Vec::new();
    let config_toml_path = root.join("config.toml");
    watched.push(config_toml_path.clone());
    let home_patch_path = root.join(HOME_PATCH);
    watched.push(home_patch_path.clone());

    // ---- 1. rows seeded from Config::default() -----------------------------
    let mut rows: Vec<Row> = Vec::new();
    match toml::Value::try_from(Config::default()) {
        Ok(toml::Value::Table(t)) => {
            for (key, value) in t {
                rows.push(Row {
                    id: key,
                    name: None,
                    kind: "config".to_string(),
                    disabled: false,
                    config: value,
                    origin: "builtin-defaults".to_string(),
                    patched_by: Vec::new(),
                });
            }
        }
        Ok(_) => {
            return Err(ProfileError::Validation(
                "Config::default() did not serialize to a TOML table".into(),
            ))
        }
        Err(e) => return Err(ProfileError::Validation(e.to_string())),
    }
    report.layers.push(LayerInfo {
        kind: "builtin-defaults".into(),
        label: "builtin defaults".into(),
        path: None,
        patches: 0,
    });

    // ---- 2. profile manifest ------------------------------------------------
    let pdir = profile_dir(root, profile_name);
    let manifest_path = pdir.join(PROFILE_MANIFEST);
    watched.push(manifest_path.clone());
    let (bundles, patch_decl, profile_dir_exists): (Vec<String>, Option<PatchDecl>, bool) =
        if manifest_path.exists() {
            let raw = std::fs::read_to_string(&manifest_path).map_err(|e| {
                ProfileError::ProfileManifest {
                    path: manifest_path.display().to_string(),
                    reason: e.to_string(),
                }
            })?;
            let file: ProfileFile =
                toml::from_str(&raw).map_err(|e| ProfileError::ProfileManifest {
                    path: manifest_path.display().to_string(),
                    reason: e.to_string(),
                })?;
            let mut bundles = file.profile.bundles.clone();
            if bundles.is_empty() {
                bundles = template_for(profile_name)
                    .map(|t| t.bundles.iter().map(|s| s.to_string()).collect())
                    .unwrap_or_else(|| {
                        DEFAULT_PROFILE_BUNDLES
                            .iter()
                            .map(|s| s.to_string())
                            .collect()
                    });
            }
            (bundles, file.profile.patch.clone(), true)
        } else if let Some(tpl) = template_for(profile_name) {
            (
                tpl.bundles.iter().map(|s| s.to_string()).collect(),
                None,
                pdir.exists(),
            )
        } else {
            return Err(ProfileError::ProfileNotFound {
                name: profile_name.to_string(),
                dir: pdir.display().to_string(),
            });
        };
    if profile_dir_exists {
        report.profile_dir = Some(pdir.display().to_string());
    }
    report.bundles = bundles.clone();

    let mut profile_patch_paths: Vec<PathBuf> = match &patch_decl {
        Some(decl) => decl.files().into_iter().map(|f| pdir.join(f)).collect(),
        None => {
            let default = pdir.join(PROFILE_PATCH);
            if default.exists() {
                vec![default]
            } else {
                Vec::new()
            }
        }
    };
    if override_profile_patches.is_some() && profile_patch_paths.is_empty() {
        profile_patch_paths.push(pdir.join(PROFILE_PATCH));
    }
    for p in &profile_patch_paths {
        watched.push(p.clone());
    }

    // ---- 3. bundle layers ---------------------------------------------------
    for bundle in &bundles {
        if is_retired_bundle(bundle) {
            report.skipped_bundles.push(SkippedBundle {
                bundle: bundle.clone(),
                reason: "retired bundle".to_string(),
            });
            continue;
        }
        let builtin = builtin_bundles().get(bundle.as_str()).cloned();
        if let Some((_label, patch_sources)) = builtin {
            let mut applied = 0usize;
            let mut skipped_reason: Option<String> = None;
            let mut all_patches: Vec<PatchEntry> = Vec::new();
            for src in &patch_sources {
                match parse_patch_list(&format!("builtin:{bundle}"), src) {
                    Ok(list) => {
                        applied += list.len();
                        all_patches.extend(list);
                    }
                    Err(e) => {
                        skipped_reason = Some(e.to_string());
                        break;
                    }
                }
            }
            if let Some(reason) = skipped_reason {
                report.skipped_bundles.push(SkippedBundle {
                    bundle: bundle.clone(),
                    reason,
                });
                continue;
            }
            apply_patch_list(
                &mut rows,
                &all_patches,
                &format!("bundle:{bundle}"),
                &mut report.warnings,
            );
            report.layers.push(LayerInfo {
                kind: "bundle".into(),
                label: bundle.clone(),
                path: None,
                patches: applied,
            });
            continue;
        }
        // External bundle directory.
        let bdir = bundle_dir(root, bundle);
        let bmanifest = bdir.join(BUNDLE_MANIFEST);
        watched.push(bmanifest.clone());
        if !bmanifest.exists() {
            report.skipped_bundles.push(SkippedBundle {
                bundle: bundle.clone(),
                reason: format!("bundle not found at {}", bdir.display()),
            });
            continue;
        }
        let meta: BundleMeta = match std::fs::read_to_string(&bmanifest)
            .map_err(|e| e.to_string())
            .and_then(|raw| toml::from_str::<BundleFile>(&raw).map_err(|e| e.to_string()))
        {
            Ok(file) => file.bundle,
            Err(e) => {
                report.skipped_bundles.push(SkippedBundle {
                    bundle: bundle.clone(),
                    reason: format!("invalid bundle manifest: {e}"),
                });
                continue;
            }
        };
        if !platform_allowed(&meta.platforms) {
            report.skipped_bundles.push(SkippedBundle {
                bundle: bundle.clone(),
                reason: format!(
                    "unsupported platform (needs one of {:?}, host is {})",
                    meta.platforms,
                    host_platform()
                ),
            });
            continue;
        }
        let patch_files: Vec<PathBuf> = match &meta.patch {
            Some(decl) => decl.files().into_iter().map(|f| bdir.join(f)).collect(),
            None => {
                let default = bdir.join(PROFILE_PATCH);
                if default.exists() {
                    vec![default]
                } else {
                    Vec::new()
                }
            }
        };
        let mut bundle_patches: Vec<PatchEntry> = Vec::new();
        let mut skip_reason: Option<String> = None;
        for pf in &patch_files {
            watched.push(pf.clone());
            let raw = match std::fs::read_to_string(pf) {
                Ok(r) => r,
                Err(e) => {
                    skip_reason = Some(format!("cannot read patch {}: {e}", pf.display()));
                    break;
                }
            };
            match parse_patch_list(&pf.display().to_string(), &raw) {
                Ok(list) => bundle_patches.extend(list),
                Err(e) => {
                    skip_reason = Some(e.to_string());
                    break;
                }
            }
        }
        if let Some(reason) = skip_reason {
            report.skipped_bundles.push(SkippedBundle {
                bundle: bundle.clone(),
                reason,
            });
            continue;
        }
        let count = bundle_patches.len();
        apply_patch_list(
            &mut rows,
            &bundle_patches,
            &format!("bundle:{bundle}"),
            &mut report.warnings,
        );
        report.layers.push(LayerInfo {
            kind: "bundle".into(),
            label: format!(
                "{} ({})",
                bundle,
                if meta.version.is_empty() {
                    "local"
                } else {
                    meta.version.as_str()
                }
            ),
            path: Some(bmanifest.display().to_string()),
            patches: count,
        });
    }

    // ---- 4. user config.toml rows -----------------------------------------
    if let Some(raw) = base_config_raw {
        let table: toml::Table =
            toml::from_str(raw).map_err(|e| ProfileError::Validation(e.to_string()))?;
        for (key, value) in table {
            match rows
                .iter_mut()
                .rev()
                .find(|r| r.id == key && r.kind == "config")
            {
                Some(row) => {
                    row.config = value;
                    row.disabled = false;
                    row.origin = "config.toml".into();
                    row.patched_by.push("config.toml".into());
                }
                None => rows.push(Row {
                    id: key,
                    name: None,
                    kind: "config".into(),
                    disabled: false,
                    config: value,
                    origin: "config.toml".into(),
                    patched_by: Vec::new(),
                }),
            }
        }
        report.layers.push(LayerInfo {
            kind: "user-config".into(),
            label: "config.toml".into(),
            path: Some(config_toml_path.display().to_string()),
            patches: 0,
        });
    }

    // ---- 5. profile patch layer --------------------------------------------
    for (layer_idx, pf) in profile_patch_paths.iter().enumerate() {
        let list = match (layer_idx == 0, override_profile_patches) {
            (true, Some(over)) => over.to_vec(),
            _ => read_user_patch(pf, "profile-patch")?,
        };
        let count = list.len();
        apply_patch_list(
            &mut rows,
            &list,
            &format!("profile-patch:{}", pf.display()),
            &mut report.warnings,
        );
        report.layers.push(LayerInfo {
            kind: "profile-patch".into(),
            label: "profile patch".into(),
            path: Some(pf.display().to_string()),
            patches: count,
        });
    }

    // ---- 6. home patch ------------------------------------------------------
    if home_patch_path.exists() {
        let list = read_user_patch(&home_patch_path, "home-patch")?;
        let count = list.len();
        apply_patch_list(
            &mut rows,
            &list,
            &format!("home-patch:{}", home_patch_path.display()),
            &mut report.warnings,
        );
        report.layers.push(LayerInfo {
            kind: "home-patch".into(),
            label: "home patch".into(),
            path: Some(home_patch_path.display().to_string()),
            patches: count,
        });
    }

    // ---- 7. overlay patches -------------------------------------------------
    for (i, op) in overlays.iter().enumerate() {
        watched.push(op.clone());
        let raw = std::fs::read_to_string(op).map_err(|e| ProfileError::Overlay {
            path: op.display().to_string(),
            reason: e.to_string(),
        })?;
        if is_comments_only(&raw) {
            return Err(ProfileError::EmptyPatchFile {
                path: op.display().to_string(),
            });
        }
        let list = parse_patch_list(&op.display().to_string(), &raw)?;
        let count = list.len();
        apply_patch_list(
            &mut rows,
            &list,
            &format!("overlay:{}", op.display()),
            &mut report.warnings,
        );
        report.layers.push(LayerInfo {
            kind: "overlay".into(),
            label: format!("overlay #{}", i + 1),
            path: Some(op.display().to_string()),
            patches: count,
        });
    }

    // ---- 8. build the composed document ------------------------------------
    let mut doc = toml::Table::new();
    for row in &rows {
        if row.kind == "config" && !row.disabled {
            doc.insert(row.id.clone(), row.config.clone());
        }
    }

    watched.sort();
    watched.dedup();
    let fingerprint = fingerprint_paths(&watched);
    report.rows = rows;
    report.watched_paths = watched.iter().map(|p| p.display().to_string()).collect();
    report.fingerprint = fingerprint.clone();

    Ok(Composition {
        doc,
        report,
        fingerprint,
        watched_paths: watched,
    })
}

pub(super) fn write_patch_file_atomic(
    path: &Path,
    entries: &[PatchEntry],
) -> Result<(), ProfileError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ProfileError::PatchFile {
            path: path.display().to_string(),
            reason: e.to_string(),
        })?;
    }
    let rendered = if entries.is_empty() {
        "patch = []\n".to_string()
    } else {
        let doc = PatchFileDoc {
            patch: entries.to_vec(),
        };
        toml::to_string_pretty(&doc).map_err(|e| ProfileError::Serialize(e.to_string()))?
    };
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, rendered).map_err(|e| ProfileError::PatchFile {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;
    std::fs::rename(&tmp, path).map_err(|e| ProfileError::PatchFile {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;
    Ok(())
}

/// Compose the active profile against the process configuration root, reading
/// `config.toml` if present. Used by status panels and tests.
pub fn compose_global() -> Result<Composition, ProfileError> {
    let root = crate::paths::config_root();
    compose_active_at(&root)
}

/// Paths watched even when the initial composition fails, so fixing a broken
/// patch recovers without a restart.
pub fn default_watch_paths_for(root: &Path) -> Vec<PathBuf> {
    let profile = active_profile_name();
    let mut paths = vec![
        root.join("config.toml"),
        root.join(HOME_PATCH),
        profile_dir(root, &profile).join(PROFILE_MANIFEST),
        profile_dir(root, &profile).join(PROFILE_PATCH),
    ];
    let bundles_dir = root.join(BUNDLES_DIR);
    if let Ok(entries) = std::fs::read_dir(&bundles_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                paths.push(p.join(BUNDLE_MANIFEST));
                paths.push(p.join(PROFILE_PATCH));
            } else {
                paths.push(p);
            }
        }
    }
    paths.extend(overlay_patch_paths());
    paths.sort();
    paths.dedup();
    paths
}

/// Compose the active profile at an explicit root (testing / tooling).
pub fn compose_active_at(root: &Path) -> Result<Composition, ProfileError> {
    let base_path = root.join("config.toml");
    let base_raw = match std::fs::read_to_string(&base_path) {
        Ok(raw) => Some(raw),
        Err(_) => None,
    };
    let overlays = overlay_patch_paths();
    compose_with_root(root, &active_profile_name(), &overlays, base_raw.as_deref())
}

/// Compose and render for the user config loader; used only when layer files
/// exist. Returns the composed TOML document.
pub fn compose_document_user(base_raw: &str) -> anyhow::Result<String> {
    let root = crate::paths::config_root();
    let overlays = overlay_patch_paths();
    let comp = compose_with_root(&root, &active_profile_name(), &overlays, Some(base_raw))
        .map_err(|e| anyhow::anyhow!(e))?;
    comp.to_toml_string().map_err(|e| anyhow::anyhow!(e))
}

pub(super) fn collect_dir_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_dir_files(&p, depth - 1, out);
        } else {
            out.push(p);
        }
    }
}

/// Fast fingerprint of the user config + every layer file, for cache keys.
pub fn user_config_fingerprint(config_path: &Path) -> String {
    let root = crate::paths::config_root();
    let profile = active_profile_name();
    let mut paths: Vec<PathBuf> = vec![
        config_path.to_path_buf(),
        root.join(HOME_PATCH),
        profile_dir(&root, &profile).join(PROFILE_MANIFEST),
        profile_dir(&root, &profile).join(PROFILE_PATCH),
    ];
    paths.extend(overlay_patch_paths());
    // Include bundle manifests/patches (including scoped nested bundle
    // directories) so any bundle edit invalidates the parsed-config cache.
    collect_dir_files(&root.join(BUNDLES_DIR), 4, &mut paths);
    fingerprint_paths(&paths)
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
