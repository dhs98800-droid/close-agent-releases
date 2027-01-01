use super::*;

/// v3.0 R14-K: references already read from the backend live in the secrets
/// layer, next to the store, so replacing the store invalidates them.
pub(super) fn cached_key(reference: &str) -> Option<String> {
    crate::secrets::cached_key(reference)
}

pub(super) fn cache_key(reference: &str, value: &str) {
    crate::secrets::cache_key(reference, value)
}

pub fn key_state() -> KeyState {
    match KEY_STATE.load(std::sync::atomic::Ordering::SeqCst) {
        0 => KeyState::Deferred,
        2 => KeyState::Unavailable,
        _ => KeyState::Ready,
    }
}

pub(super) fn set_key_state(state: KeyState) {
    let v = match state {
        KeyState::Deferred => 0,
        KeyState::Ready => 1,
        KeyState::Unavailable => 2,
    };
    KEY_STATE.store(v, std::sync::atomic::Ordering::SeqCst);
}

/// v3.0 R14-K: mark the process as "the keychain has not been read yet".
///
/// Called ONCE, first thing in the GUI/CLI startup path, before the first config
/// read. From here until prewarm_key_refs() returns, resolve_slot() records the
/// pending state and does not call the OS.
pub fn defer_key_resolution() {
    set_key_state(KeyState::Deferred);
    crate::secrets::clear_key_cache();
}

pub(super) fn set_prewarm_failures(list: Vec<(String, String)>) {
    match PREWARM_FAILURES.lock() {
        Ok(mut g) => *g = list,
        Err(poisoned) => *poisoned.into_inner() = list,
    }
}

/// The cause the last prewarm recorded for one slot, if it failed.
pub fn prewarm_cause(id: &str) -> Option<String> {
    match PREWARM_FAILURES.lock() {
        Ok(g) => g.iter().find(|(k, _)| k == id).map(|(_, v)| v.clone()),
        Err(poisoned) => poisoned
            .into_inner()
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| v.clone()),
    }
}

/// The references the user's config.toml holds, as (id, reference).
///
/// Parsed WITHOUT resolving: this is the list of reads the prewarm is about to
/// perform, so collecting it must itself be free of keychain calls.
pub(super) fn collect_user_refs(path: &Path) -> Result<Vec<(String, String)>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        // No file is a normal first run: nothing to read, nothing to fail.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
    };
    // A file that exists and does not parse must NOT look like "no references":
    // that would settle the state Ready with every key missing.
    let cfg: Config =
        toml::from_str(&raw).map_err(|e| format!("{} could not be parsed: {e}", path.display()))?;
    let mut out = Vec::new();
    if let Some(m) = &cfg.model {
        if let Some(r) = &m.api_key_ref {
            out.push((crate::secrets::ID_MODEL.to_string(), r.clone()));
        }
    }
    for prof in &cfg.profiles {
        if let Some(r) = &prof.api_key_ref {
            out.push((format!("profile:{}", prof.name), r.clone()));
        }
    }
    for prov in &cfg.providers {
        if let Some(r) = &prov.api_key_ref {
            out.push((format!("provider:{}", prov.id), r.clone()));
        }
    }
    if let Some(r) = &cfg.image.api_key_ref {
        out.push((crate::secrets::ID_IMAGE.to_string(), r.clone()));
    }
    Ok(out)
}

/// Read every referenced key once, with a deadline, into the process cache.
///
/// This is the ONLY place that decides Ready vs Unavailable, and it runs on a
/// background thread after the window is up. A reference that times out leaves
/// the state Unavailable and is never cached, so a late answer cannot make a
/// later load believe the key is present.
pub fn prewarm_key_refs() -> KeyPrewarm {
    prewarm_key_refs_with_timeout(crate::secrets::READ_TIMEOUT)
}

/// `timeout` is a TOTAL budget for the whole prewarm, not one deadline per
/// reference.
///
/// v3.0 R17-D: it used to be per reference, so a config with five keys could
/// hold the boot for five deadlines. The real machine showed the second half of
/// that bug: an explicit "Retry Keychain" click was given the same 1.5 s per key,
/// and a person cannot read and answer five OS authorization sheets in 1.5 s —
/// the reads timed out, the late grants were discarded, and the button could
/// never succeed on a freshly signed build (this app is ad-hoc signed, so every
/// rebuild is a new identity to the Keychain). The boot keeps the short bound
/// (it must never hang); the button passes a human window, and either way the
/// budget is one number the caller chose.
pub fn prewarm_key_refs_with_timeout(timeout: std::time::Duration) -> KeyPrewarm {
    prewarm_path_with_deadline(
        &Config::user_data_dir().join("config.toml"),
        std::time::Instant::now() + timeout,
    )
}

/// The seam the tests use: a prewarm of ONE named file, so a test never has to
/// move CLOSE_CODE_HOME under the other tests running in the same process.
pub(super) fn prewarm_path_with_timeout(path: &Path, timeout: std::time::Duration) -> KeyPrewarm {
    prewarm_path_with_deadline(path, std::time::Instant::now() + timeout)
}

pub(super) fn prewarm_path_with_deadline(path: &Path, deadline: std::time::Instant) -> KeyPrewarm {
    // The previous cache belongs to a previous answer; never mix the two.
    crate::secrets::clear_key_cache();
    let refs = match collect_user_refs(path) {
        Ok(r) => r,
        Err(e) => {
            set_key_state(KeyState::Unavailable);
            Config::invalidate_cache();
            tracing::error!(target: "secrets", error = %e, "keychain prewarm could not read the config");
            return KeyPrewarm {
                state: KeyState::Unavailable,
                references: 0,
                resolved: 0,
                failures: vec![e],
                failure_causes: Vec::new(),
            };
        }
    };
    let mut failures = Vec::new();
    // v3.0 R20: the causes are kept per slot, so a row can say WHICH
    // problem it has instead of repeating the global sentence.
    let mut failure_causes: Vec<(String, String)> = Vec::new();
    let mut resolved = 0usize;
    // v3.0.7: an entry with less than this much budget left is NOT tried, and
    // says so. Handing the keychain a 0 ms deadline made every entry after the
    // first report "did not answer within 0ms" - a sentence about this loop,
    // not about the OS, and the one the user quoted back at us.
    const MIN_ATTEMPT: std::time::Duration = std::time::Duration::from_millis(250);
    for (id, reference) in &refs {
        // What is left of the ONE budget the caller chose.
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left < MIN_ATTEMPT {
            let why = crate::secrets::BUDGET_MARKER.to_string();
            failures.push(format!("{id} ({reference}): {why}"));
            failure_causes.push((id.clone(), why));
            continue;
        }
        match crate::secrets::bounded_resolve(reference, left) {
            Ok(value) => {
                cache_key(reference, &value);
                resolved += 1;
            }
            Err(e) => {
                failures.push(format!("'{id}' (api_key_ref = \"{reference}\"): {e}"));
                failure_causes.push((id.clone(), e.clone()));
            }
        }
    }
    set_prewarm_failures(failure_causes.clone());
    let state = if failures.is_empty() {
        KeyState::Ready
    } else {
        KeyState::Unavailable
    };
    set_key_state(state);
    // A cached parse from the deferred window saw empty keys; it must not
    // outlive the prewarm that just learned better.
    Config::invalidate_cache();
    if !failures.is_empty() {
        // v3.0.7: a keychain failure is NOT a config failure, and it no longer
        // borrows that banner.
        //
        // It used to be written into `last_load_error`, which the settings pane
        // renders as `#config-error`: ONE string joining every slot’s whole
        // English reason (five profiles = five paragraphs), drawn in the same
        // grid cell as the keychain list. That is the wall the user
        // photographed. The causes are already carried per slot
        // (failure_causes -> KeySlotStatus.reason) and the pane writes the
        // advice ONCE above the rows, so the banner that owns this fact is the
        // keychain list, not this one.
        tracing::error!(
            target: "secrets",
            failures = failures.len(),
            "keychain prewarm failed; the app stays usable but model calls have no key"
        );
    } else {
        tracing::info!(
            target: "secrets",
            references = refs.len(),
            resolved,
            "keychain prewarm finished"
        );
    }
    KeyPrewarm {
        state,
        references: refs.len(),
        resolved,
        failures,
        failure_causes,
    }
}

/// The one sentence the UI shows for the current state, or None when ready.
pub fn key_state_note() -> Option<String> {
    match key_state() {
        KeyState::Ready => None,
        KeyState::Deferred => Some("Reading the keychain...".to_string()),
        // v3.0.7: ONE line, and the only action it names is the button the
        // pane already shows. The old sentence spent two clauses explaining
        // where the key is NOT.
        KeyState::Unavailable => Some(
            "The key was not read from the keychain: click 'Retry' to authorize it once; no restart is needed and there is no need to change settings in the keychain."
                .to_string(),
        ),
    }
}

/// Keep the unknown keys of `previous` in `new` (v3.0.6, P1).
///
/// Rules, in order:
///
/// * both sides are tables -> recurse (a section can gain a key);
/// * the new document has the key -> the struct wins (it is authoritative);
/// * only the old document has it -> keep it, UNLESS this is the top level and
///   the key is known (see [`KNOWN_TOP_LEVEL_KEYS`]).
///
/// Arrays (providers, profiles, vendors) are replaced wholesale, so an unknown
/// key INSIDE one of their entries is still dropped: an array entry has no
/// stable identity to merge by.
pub(super) fn merge_unknown_keys(new: &mut toml::Table, previous: &toml::Table, top_level: bool) {
    for (key, value) in previous {
        match new.get_mut(key) {
            Some(toml::Value::Table(existing)) => {
                if let toml::Value::Table(prev) = value {
                    merge_unknown_keys(existing, prev, false);
                }
            }
            Some(_) => {}
            None => {
                if top_level && KNOWN_TOP_LEVEL_KEYS.contains(&key.as_str()) {
                    continue;
                }
                tracing::debug!(key = %key, "config save: keeping a key this build does not know");
                new.insert(key.clone(), value.clone());
            }
        }
    }
}

impl ModelConfig {
    /// v4.2.1: mirror a saved profile into the legacy `[model]` section.
    ///
    /// The credential is the profile's, never a stale `[model]` copy. When the
    /// profile carries an `api_key_ref` (the normal saved shape), `[model]`
    /// points at that SAME reference instead of keeping a second `keyring:model`
    /// slot that can drift; a seal then updates one slot and both views agree.
    /// With a plaintext profile key the plaintext is mirrored so a failed
    /// keychain write leaves both sides usable instead of a dangling reference.
    pub fn mirror_profile(&mut self, profile: &ModelProfile) {
        self.active_profile = Some(profile.name.clone());
        if !profile.base_url.trim().is_empty() {
            self.base_url = profile.base_url.clone();
        }
        if !profile.model.trim().is_empty() {
            self.model_name = profile.model.clone();
        }
        self.wire_api = crate::providers::ApiWire::normalize(&profile.wire_api);
        // v5.2.1: the active profile owns its context window, and [model] must
        // follow it. Leaving the previous value in the legacy slot meant every
        // profile that left the window unset fell through to the last edited
        // model's number, so one model's context leaked into all of them.
        self.context_window = if profile.context_window > 0 {
            Some(profile.context_window)
        } else {
            None
        };
        // Capability flags are deliberately NOT mirrored here: the runtime
        // treats profile.<flag> || [model].<flag>_enabled, and the settings
        // page reports which side asked for it. Copying them would erase the
        // "profile" / "user" / "both" distinction the pane shows.
        match profile.api_key_ref.as_deref() {
            Some(reference) => {
                self.api_key.clear();
                self.api_key_ref = Some(reference.to_string());
            }
            None => {
                self.api_key = profile.api_key.clone();
                self.api_key_ref = None;
            }
        }
    }
}

impl Config {
    /// v3.0 R13-B: one key slot, sealed into the keychain.
    ///
    /// A masked echo (`sk-****abcd`) is never stored: the settings pane sends
    /// masked values back on every save, and writing one to the keychain would
    /// destroy the real key and leave the user with a key that fails auth.
    pub(super) fn seal_slot(
        id: &str,
        key: &mut String,
        slot: &mut Option<String>,
        warnings: &mut Vec<String>,
    ) {
        let plain = key.trim().to_string();
        if plain.is_empty() || plain.contains('*') {
            return;
        }
        // v5.3.1: no keychain on this machine (headless Linux, no Secret
        // Service) -> keep the plaintext key silently. Probing once per
        // process avoids both the per-save ERROR spam and the 1.5 s timeout
        // the bounded write would otherwise pay on every save.
        if !crate::secrets::store_available() {
            *slot = None;
            tracing::debug!(target: "secrets", slot = id, "OS keychain unavailable; keeping the plaintext key");
            return;
        }
        // v3.0 R14-K: bounded. An unbounded put() is the same hang as an
        // unbounded get(): the save never answers and the pane spins.
        match crate::secrets::put_bounded(id, &plain, crate::secrets::WRITE_TIMEOUT) {
            Ok(reference) => {
                // The reference is logged; the value never is.
                tracing::info!(target: "secrets", slot = id, reference = %reference, "sealed config key into the keychain");
                *key = String::new();
                *slot = Some(reference);
            }
            Err(e) => {
                // v3.0 R14-K, level one of the two-level copy: the keychain
                // refused but the plaintext is still here, so nothing is lost.
                // v3.1.1 (P0-7 sibling): an OLD api_key_ref must be cleared here
                // — otherwise the save writes `api_key` and the stale
                // `api_key_ref` into the same TOML table (duplicate keys =
                // unparseable config on next load).
                *slot = None;
                // English ASCII only: this sentence reaches CLI/TUI/terminal
                // users and logs; platform capability text is not localized.
                warnings.push(format!(
                    "OS keychain unavailable; key for '{id}' stays in config.toml (mode 0600): {e}"
                ));
                tracing::warn!(target: "secrets", slot = id, error = %e, "keychain write failed; keeping the plaintext key");
            }
        }
    }

    /// v3.0 R20: resolve one slot and report, in one row, what the pane
    /// needs: where the key lives and whether it could be read.
    ///
    /// The old version returned nothing and pushed a PARAGRAPH per broken
    /// slot into `key_errors` — the paragraph repeated the same fix advice
    /// once per provider, which is what filled the settings page with red
    /// prose. Now the slot says what happened to IT (one state, one reason
    /// code) and the pane writes the advice once, on the row.
    pub(super) fn resolve_slot(
        id: &str,
        label: &str,
        key: &mut String,
        slot: &Option<String>,
        chosen_plaintext: bool,
        errors: &mut Vec<String>,
    ) -> KeySlotStatus {
        let Some(reference) = slot.as_ref() else {
            // No reference: the key is plaintext in config.toml, or there
            // is no key at all. Both are FINE — they are not in the error
            // list; the pane only shows the slots that cannot be used.
            let has_plain = !key.trim().is_empty();
            let mut status = KeySlotStatus::new(
                id,
                label,
                if has_plain { "plaintext" } else { "none" },
                if has_plain { "plaintext" } else { "none" },
                "",
            );
            status.plaintext_by_choice = chosen_plaintext && has_plain;
            return status;
        };
        if !key.trim().is_empty() {
            // A plaintext key and a ref are never both used; the plaintext
            // wins (the file is only ever allowed one of the two).
            let mut status = KeySlotStatus::new(id, label, "plaintext", "plaintext", "");
            status.plaintext_by_choice = chosen_plaintext;
            return status;
        }
        // v3.0 R14-K: a verified value first — no OS call at all.
        if let Some(value) = cached_key(reference) {
            *key = value;
            return KeySlotStatus::new(id, label, "ok", "keychain", "");
        }
        // v3.2: non-keyring references (env:NAME, account:provider, file:PATH,
        // bare env identifier) resolve through the unified credentials seam.
        if !reference.trim().starts_with(crate::secrets::REF_PREFIX) {
            let resolved = crate::credentials::CredentialResolver::system().resolve_ref(reference);
            match resolved {
                Ok(cred) => {
                    let value = cred.value().to_string();
                    cache_key(reference, &value);
                    *key = value;
                    return KeySlotStatus::new(id, label, "ok", &cred.source(), "");
                }
                Err(e) => {
                    errors.push(format!("'{id}': {e}"));
                    return KeySlotStatus::new(
                        id,
                        label,
                        "unavailable",
                        "credentials",
                        "unavailable",
                    );
                }
            }
        }
        match key_state() {
            // The window is up before the keychain is read. Reporting "no key"
            // here is exactly what made a locked keychain look like a fresh
            // install; the settings pane shows key_state_note() instead.
            KeyState::Deferred => {
                return KeySlotStatus::new(id, label, "pending", "keychain", "");
            }
            // Retrying would cost this read the whole timeout. The reason was
            // recorded when the prewarm failed, and every settings read still
            // has to carry it, so push the same sentence.
            KeyState::Unavailable => {
                // The global state says "the keychain did not answer"; the
                // PREWARM's own cause for THIS slot says more. An entry
                // that was deleted and a keychain that is locked need
                // different fixes, so the pane needs the difference.
                let cause = prewarm_cause(id)
                    .unwrap_or_else(|| "the keychain is currently unreadable (locked or unauthorized)".to_string());
                let kind = crate::secrets::classify_key_failure(&cause);
                errors.push(Self::unresolved_key_message(id, reference, kind));
                return KeySlotStatus::new(id, label, kind.as_str(), "keychain", kind.as_str());
            }
            KeyState::Ready => {}
        }
        match crate::secrets::bounded_resolve(reference, crate::secrets::READ_TIMEOUT) {
            Ok(value) => {
                cache_key(reference, &value);
                *key = value;
                KeySlotStatus::new(id, label, "ok", "keychain", "")
            }
            Err(e) => {
                tracing::error!(target: "secrets", slot = id, reference = %reference, error = %e, "the keychain entry for this profile could not be read");
                let kind = crate::secrets::classify_key_failure(&e);
                errors.push(Self::unresolved_key_message(id, reference, kind));
                KeySlotStatus::new(id, label, kind.as_str(), "keychain", kind.as_str())
            }
        }
    }

    /// v3.0 R20: ONE short sentence per broken slot.
    ///
    /// The old sentence was a paragraph, and it repeated the fix ("unlock the keychain,
    /// then go to Settings -> Security and click 'Retry Keychain'") once per provider - that repetition is
    /// what filled the settings page with red prose. The pane now offers the
    /// fix as a button ON the row, so this sentence only has to say what
    /// happened, and the KIND tells the pane which button to offer.
    pub(super) fn unresolved_key_message(
        id: &str,
        reference: &str,
        kind: crate::secrets::KeyFailureKind,
    ) -> String {
        let sentence = match kind {
            crate::secrets::KeyFailureKind::Unauthorized => "the keychain did not respond (locked or unauthorized)",
            crate::secrets::KeyFailureKind::Missing => "this key is no longer in the keychain (the entry was deleted)",
            crate::secrets::KeyFailureKind::Unavailable => "the keychain is temporarily unavailable",
        };
        format!(
            "'{id}': {sentence}; entry {service}/{id}, reference {reference}. There is no plaintext key in the config file.",
            service = crate::secrets::SERVICE
        )
    }

    /// v3.0 R13-B: fetch every referenced key ONCE, at load.
    ///
    /// Downstream code (providers, probe, discovery, image generation) keeps
    /// reading a plain `api_key`; nothing else in the tree has to know that a
    /// keychain exists. A reference that cannot be resolved leaves the slot empty
    /// AND records why, so `has_usable_provider` is false for a stated reason.
    pub fn resolve_key_refs(&mut self) {
        self.key_errors.clear();
        let mut errors: Vec<String> = Vec::new();
        // v3.0 R20: the slots are collected into a local and moved in at
        // the end, because `self.model` is borrowed mutably while the
        // slots are being built.
        let mut slots: Vec<KeySlotStatus> = Vec::new();
        // The user's own choices, read before the borrows below.
        let chosen = self.keyring.plaintext.clone();
        if let Some(m) = self.model.as_mut() {
            let label = m.model_name.clone();
            let id = crate::secrets::ID_MODEL;
            let picked = chosen.iter().any(|c| c == id);
            slots.push(Self::resolve_slot(
                id,
                &label,
                &mut m.api_key,
                &m.api_key_ref,
                picked,
                &mut errors,
            ));
        }
        for prof in self.profiles.iter_mut() {
            let id = format!("profile:{}", prof.name);
            let label = prof.name.clone();
            let picked = chosen.iter().any(|c| *c == id);
            slots.push(Self::resolve_slot(
                &id,
                &label,
                &mut prof.api_key,
                &prof.api_key_ref,
                picked,
                &mut errors,
            ));
        }
        for prov in self.providers.iter_mut() {
            let id = format!("provider:{}", prov.id);
            let label = if prov.model.trim().is_empty() {
                prov.id.clone()
            } else {
                prov.model.clone()
            };
            let picked = chosen.iter().any(|c| *c == id);
            let mut key = prov.api_key.clone().unwrap_or_default();
            let before = key.clone();
            slots.push(Self::resolve_slot(
                &id,
                &label,
                &mut key,
                &prov.api_key_ref,
                picked,
                &mut errors,
            ));
            if key != before {
                prov.api_key = Some(key);
            }
        }
        {
            let id = crate::secrets::ID_IMAGE;
            let label = self.image.model.clone();
            let picked = chosen.iter().any(|c| c == id);
            let mut key = self.image.api_key.clone();
            let before = key.clone();
            slots.push(Self::resolve_slot(
                id,
                &label,
                &mut key,
                &self.image.api_key_ref,
                picked,
                &mut errors,
            ));
            if key != before {
                self.image.api_key = key;
            }
        }
        self.key_errors = errors;
        self.key_slots = slots;
    }

    /// v3.0 R13-B: move every plaintext key in this value into the keychain.
    ///
    /// Called from `save` — the one boundary every write already crosses
    /// (settings pane, profile add, image pane, CLI). Doing it here means a key
    /// typed into the UI in 2026 never reaches the disk in plaintext either.
    pub fn seal_key_refs(&mut self) -> Vec<String> {
        let mut warnings: Vec<String> = Vec::new();
        // v3.0 R20: a slot the user CHOSE to keep in plaintext is not
        // sealed. The ordinary save would otherwise move it back into
        // the keychain one save after the choice was made — the user
        // would watch the pane flip a state they had just picked.
        let keep = self.keyring.plaintext.clone();
        let kept = |id: &str| keep.iter().any(|c| c == id);
        if let Some(m) = self.model.as_mut() {
            if !kept(crate::secrets::ID_MODEL) {
                Self::seal_slot(
                    crate::secrets::ID_MODEL,
                    &mut m.api_key,
                    &mut m.api_key_ref,
                    &mut warnings,
                );
            }
        }
        for prof in self.profiles.iter_mut() {
            let id = format!("profile:{}", prof.name);
            if kept(&id) {
                continue;
            }
            Self::seal_slot(&id, &mut prof.api_key, &mut prof.api_key_ref, &mut warnings);
        }
        for prov in self.providers.iter_mut() {
            let id = format!("provider:{}", prov.id);
            if kept(&id) {
                continue;
            }
            let mut key = prov.api_key.clone().unwrap_or_default();
            let mut slot = prov.api_key_ref.clone();
            Self::seal_slot(&id, &mut key, &mut slot, &mut warnings);
            prov.api_key = if key.is_empty() { None } else { Some(key) };
            prov.api_key_ref = slot;
        }
        {
            let id = crate::secrets::ID_IMAGE;
            if !kept(id) {
                let mut key = self.image.api_key.clone();
                let mut slot = self.image.api_key_ref.clone();
                Self::seal_slot(id, &mut key, &mut slot, &mut warnings);
                self.image.api_key = key;
                self.image.api_key_ref = slot;
            }
        }
        self.key_errors.extend(warnings.iter().cloned());
        warnings
    }

    /// v3.0 R20: the slots this config knows about, as (id, label).
    ///
    /// The id is the handle every keyring action uses: "model",
    /// "profile:<name>", "provider:<id>", "image".
    pub fn key_slot_ids(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        if let Some(m) = &self.model {
            out.push((crate::secrets::ID_MODEL.to_string(), m.model_name.clone()));
        }
        for prof in &self.profiles {
            out.push((format!("profile:{}", prof.name), prof.name.clone()));
        }
        for prov in &self.providers {
            let label = if prov.model.trim().is_empty() {
                prov.id.clone()
            } else {
                prov.model.clone()
            };
            out.push((format!("provider:{}", prov.id), label));
        }
        out.push((
            crate::secrets::ID_IMAGE.to_string(),
            self.image.model.clone(),
        ));
        out
    }

    /// The reference a slot holds, if any.
    pub fn slot_reference(&self, id: &str) -> Option<String> {
        if id == crate::secrets::ID_MODEL {
            return self.model.as_ref().and_then(|m| m.api_key_ref.clone());
        }
        if id == crate::secrets::ID_IMAGE {
            return self.image.api_key_ref.clone();
        }
        if let Some(name) = id.strip_prefix("profile:") {
            return self
                .profiles
                .iter()
                .find(|p| p.name == name)
                .and_then(|p| p.api_key_ref.clone());
        }
        if let Some(pid) = id.strip_prefix("provider:") {
            return self
                .providers
                .iter()
                .find(|p| p.id == pid)
                .and_then(|p| p.api_key_ref.clone());
        }
        None
    }

    /// The plaintext a slot holds, if any.
    pub fn slot_plaintext(&self, id: &str) -> Option<String> {
        if id == crate::secrets::ID_MODEL {
            return self
                .model
                .as_ref()
                .map(|m| m.api_key.clone())
                .filter(|k| !k.trim().is_empty());
        }
        if id == crate::secrets::ID_IMAGE {
            return Some(self.image.api_key.clone()).filter(|k| !k.trim().is_empty());
        }
        if let Some(name) = id.strip_prefix("profile:") {
            return self
                .profiles
                .iter()
                .find(|p| p.name == name)
                .map(|p| p.api_key.clone())
                .filter(|k| !k.trim().is_empty());
        }
        if let Some(pid) = id.strip_prefix("provider:") {
            return self
                .providers
                .iter()
                .find(|p| p.id == pid)
                .and_then(|p| p.api_key.clone())
                .filter(|k| !k.trim().is_empty());
        }
        None
    }

    /// v3.0 R20: drop the RESOLVED keys, so the value can be written back
    /// the way the file had it.
    ///
    /// `load_for_write` resolves every reference, so the in-memory config
    /// holds the REAL key of every slot. Writing that config out would put
    /// every key on the disk in plaintext — the one thing the keychain
    /// exists to prevent. A save that must not seal therefore has to start
    /// from the file's own shape, and this is what restores it.
    pub fn strip_resolved_keys(&mut self) {
        if let Some(m) = self.model.as_mut() {
            if m.api_key_ref.is_some() {
                m.api_key = String::new();
            }
        }
        for p in self.profiles.iter_mut() {
            if p.api_key_ref.is_some() {
                p.api_key = String::new();
            }
        }
        for p in self.providers.iter_mut() {
            if p.api_key_ref.is_some() {
                p.api_key = None;
            }
        }
        if self.image.api_key_ref.is_some() {
            self.image.api_key = String::new();
        }
    }

    /// Write one slot's key.
    ///
    /// `reference` decides where the key lands: `Some` means the keychain
    /// (and the plaintext is cleared), `None` means config.toml. Returns
    /// false when the slot does not exist.
    pub fn set_slot_key(&mut self, id: &str, plain: &str, reference: Option<String>) -> bool {
        if id == crate::secrets::ID_MODEL {
            let Some(m) = self.model.as_mut() else {
                return false;
            };
            m.api_key = plain.to_string();
            m.api_key_ref = reference;
            return true;
        }
        if id == crate::secrets::ID_IMAGE {
            self.image.api_key = plain.to_string();
            self.image.api_key_ref = reference;
            return true;
        }
        if let Some(name) = id.strip_prefix("profile:") {
            let Some(p) = self.profiles.iter_mut().find(|p| p.name == name) else {
                return false;
            };
            p.api_key = plain.to_string();
            p.api_key_ref = reference;
            return true;
        }
        if let Some(pid) = id.strip_prefix("provider:") {
            let Some(p) = self.providers.iter_mut().find(|p| p.id == pid) else {
                return false;
            };
            p.api_key = if plain.trim().is_empty() {
                None
            } else {
                Some(plain.to_string())
            };
            p.api_key_ref = reference;
            return true;
        }
        false
    }

    /// True when the user chose to keep this slot in plaintext.
    pub fn keeps_plaintext(&self, id: &str) -> bool {
        self.keyring.plaintext.iter().any(|c| c == id)
    }

    /// Record (or forget) the user's choice to keep a slot in plaintext.
    pub fn set_plaintext_choice(&mut self, id: &str, on: bool) {
        self.keyring.plaintext.retain(|c| c != id);
        if on {
            self.keyring.plaintext.push(id.to_string());
        }
    }

    /// v3.0 R13-B: run the first-start migration on the user config.
    ///
    /// Separate from `load` on purpose: a read must not rewrite the user's file.
    /// Startup calls this once, before the first load, so every later read sees
    /// references instead of plaintext.
    pub fn migrate_keys_at_startup() -> Option<crate::secrets::MigrateReport> {
        let path = Self::user_data_dir().join("config.toml");
        match crate::secrets::migrate_config_file(&path) {
            Ok(report) => {
                for line in &report.lines {
                    tracing::info!(target: "secrets", "{}", line);
                }
                if !report.is_noop() {
                    Self::invalidate_cache();
                }
                Some(report)
            }
            Err(e) => {
                tracing::error!(
                    target: "secrets",
                    error = %e,
                    "config key migration failed; config.toml was left unchanged"
                );
                None
            }
        }
    }
}

/// H2: no bundled default key — the binary must not ship credentials that can
/// be extracted and abused. Fresh installs configure their key via the settings
/// UI or CLOSE_CODE_API_KEY env var. Kept as a function for API compatibility.
pub fn env_default_api_key() -> &'static str {
    ""
}

/// Expand environment variables in a string (${VAR} or $VAR)
pub(super) fn expand_env(s: &str) -> Option<String> {
    // v3.1.2 (P2-19): an UNSET variable used to be deleted silently, and an
    // unclosed `${...` swallowed the rest of the string — so a key or URL
    // containing `$` was truncated and sent (a mysterious 401). Rules now:
    //   * `${VAR}` with VAR set       -> its value
    //   * `${VAR}` unset or unclosed  -> kept literally
    //   * `$VAR`  with VAR set        -> its value
    //   * `$VAR`  unset, or any other `$` -> kept literally
    let chars: Vec<char> = s.chars().collect();
    let mut result = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '$' {
            result.push(chars[i]);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'{') {
            let mut j = i + 2;
            let mut var = String::new();
            let mut closed = false;
            while j < chars.len() {
                if chars[j] == '}' {
                    closed = true;
                    break;
                }
                var.push(chars[j]);
                j += 1;
            }
            if !closed || var.is_empty() {
                result.push('$');
                i += 1;
                continue;
            }
            match std::env::var(&var) {
                Ok(val) => result.push_str(&val),
                Err(_) => {
                    result.push_str("${");
                    result.push_str(&var);
                    result.push('}');
                }
            }
            i = j + 1;
            continue;
        }
        let mut j = i + 1;
        let mut var = String::new();
        while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
            var.push(chars[j]);
            j += 1;
        }
        if var.is_empty() {
            result.push('$');
            i += 1;
            continue;
        }
        match std::env::var(&var) {
            Ok(val) => {
                result.push_str(&val);
                i = j;
            }
            Err(_) => {
                result.push('$');
                i += 1;
            }
        }
    }
    Some(result)
}

/// Expand `~` in a path
pub(super) fn expand_home(path: PathBuf) -> PathBuf {
    if let Ok(stripped) = path.strip_prefix("~") {
        home_dir().unwrap_or_default().join(stripped)
    } else {
        path
    }
}

/// Merge `base` with `overrides` (overrides win per-field)
pub fn merge(base: Config, overrides: Config) -> Config {
    Config {
        kernel: KernelConfig {
            max_tasks: overrides.kernel.max_tasks,
            mem_limit_mb: overrides.kernel.mem_limit_mb,
        },
        image: if overrides.image.is_configured() {
            overrides.image
        } else {
            base.image
        },
        runtime: RuntimeConfig {
            log_level: if overrides.runtime.log_level.is_empty() {
                base.runtime.log_level
            } else {
                overrides.runtime.log_level
            },
            cache_dir: overrides.runtime.cache_dir,
            workers: overrides.runtime.workers,
        },
        plugins: overrides.plugins,
        providers: overrides.providers,
        gateways: if overrides.gateways.is_empty() {
            base.gateways
        } else {
            overrides.gateways
        },
        model: overrides.model,
        tools: overrides.tools,
        profiles: overrides.profiles,
        vendors: overrides.vendors,
        // v1.1.22: a file with no [advisor] table must not erase the base one;
        // an empty profile is the "not configured" marker.
        update: if overrides.update.repo.trim().is_empty() {
            base.update
        } else {
            overrides.update
        },
        endpoint_windows: if overrides.endpoint_windows.is_empty() {
            base.endpoint_windows
        } else {
            overrides.endpoint_windows
        },
        endpoint_window_caps: if overrides.endpoint_window_caps.is_empty() {
            base.endpoint_window_caps
        } else {
            overrides.endpoint_window_caps
        },
        endpoint_window_models: if overrides.endpoint_window_models.is_empty() {
            base.endpoint_window_models
        } else {
            overrides.endpoint_window_models
        },
        advisor: if overrides.advisor.profile.trim().is_empty() {
            base.advisor
        } else {
            overrides.advisor
        },
        // v3.0 R9-H3-2: a file with no [storage] table deserializes to the
        // defaults, which must not erase a base value.
        storage: if overrides.storage == StorageConfig::default() {
            base.storage
        } else {
            overrides.storage
        },
        // v3.0 R13-A: a layer without [net] must not switch the effective mode
        // back to the default — otherwise pointing Close at one more config file
        // would quietly widen the policy.
        net: if overrides.net.mode == default_net_mode() && overrides.net.allow.is_empty() {
            base.net
        } else {
            overrides.net
        },
        key_errors: Vec::new(),
        key_slots: Vec::new(),
        // v3.0 R20: the keyring choices belong to the base layer: a layer
        // that does not know about them must not erase them.
        keyring: if overrides.keyring.plaintext.is_empty() {
            base.keyring
        } else {
            overrides.keyring
        },
        // v4.1.0: a layer with the default [skills] must not wipe a base value.
        skills: if overrides.skills == crate::skill_route::SkillRouteConfig::default() {
            base.skills
        } else {
            overrides.skills
        },
        compaction: overrides.compaction.or(base.compaction),
    }
}
