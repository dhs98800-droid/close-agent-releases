// --- settings ---
// Prefill the add/edit-model form (display name + context + reasoning +
// intensity) from the ACTIVE profile. Reused by openSettings AND switchProfile
// so the form always mirrors the model actually in effect — otherwise saving
// stale form data after a switch would overwrite the new profile's settings.
// v1.0.71: `#set-reasoning` only carries the tiers the ACTIVE endpoint
// accepts, so assigning a tier it does not have would silently leave the
// previous selection on screen (a <select> ignores unknown values). Pick the
// stored tier when present, the nearest supported one otherwise, and fall back
// to Auto.
function selectReasoningValue(val) {
  if (!setReasoning) return;
  var values = Array.prototype.map.call(setReasoning.options, function (o) { return o.value; });
  if (values.indexOf(val) >= 0) { setReasoning.value = val; return; }
  var order = { low: 0, medium: 1, high: 2, max: 3 };
  if (order[val] != null) {
    var rank = order[val];
    var best = null, bestDist = Infinity;
    values.forEach(function (v) {
      if (order[v] == null) return;
      var d = Math.abs(order[v] - rank);
      if (d < bestDist) { bestDist = d; best = v; }
    });
    if (best) { setReasoning.value = best; return; }
  }
  setReasoning.value = values.indexOf("auto") >= 0 ? "auto" : (values[0] || "auto");
}

function prefillModelFormFromActive() {
  if (!(setContext || setReasoning || setModelName)) return;
  fetch(apiUrl("/api/profiles")).then(function (r) { return r.json(); }).then(function (data) {
    const active = data.active || "";
    const prof = (data.profiles || []).find(function (p) { return p.name === active; });
    if (prof) {
      if (setModelName) setModelName.value = prof.name || "";
      if (setBaseUrl) setBaseUrl.value = prof.base_url || "";
      if (setModel) setModel.value = prof.model || "";
      if (setVision) setVision.checked = !!prof.vision;
      if (setVideo) setVideo.checked = !!prof.video;
      if (setAudio) setAudio.checked = !!prof.audio;
      if (setContext) setContext.value = (prof.context_window != null && prof.context_window > 0) ? prof.context_window : "";
      if (setReasoning) {
        const m = prof.reasoning; const ef = prof.effort;
        let val = "auto";
        if (m === "off") val = "off";
        else if (m === "on") val = (["low", "medium", "high", "max"].indexOf(ef) >= 0) ? ef : "high";
        selectReasoningValue(val);
      }
      if (setThinkingWire) setThinkingWire.value = prof.thinking_wire || "";
      if (setVendor) setVendor.value = prof.vendor || "";
        }
  }).catch(function (e) { softFail("prefillModelFormFromActive", e); });
}

// v1.0.126: explain the effective tier and its source. This is not decoration:
// `auto` + `danger` = `off`, and the user is entitled to see that the gate is
// disabled before saving.
function renderEffectiveIntercept(s) {
  if (!setInterceptEffective) return;
  const tier = s.intercept_effective || "smart";
  const source = s.intercept_source || "sandbox";
  let text;
  if (source === "sandbox") {
    text = t("set.intercept.effectiveSandbox", { sandbox: s.sandbox || "workspace", tier: tier });
  } else {
    text = t("set.intercept.effective", { tier: tier });
  }
  setInterceptEffective.textContent = text;
  const dangerous = tier === "off";
  setInterceptEffective.style.color = dangerous ? "var(--err)" : "";
  if (dangerous && source === "sandbox") {
    setInterceptEffective.textContent += " " + t("set.intercept.dangerWarn");
  }
}

function renderRiskClasses(items) {
  if (!riskClassesEl) return;
  riskClassesEl.innerHTML = "";
  items.forEach(function (c) {
    const chip = document.createElement("span");
    chip.className = "risk-chip";
    chip.setAttribute("data-risk-id", c.id || "");
    chip.textContent = c.label || c.id || "";
    riskClassesEl.appendChild(chip);
  });
}

// The local preview mirrors the server's derivation for instant feedback; the
// authoritative text comes back from GET /api/settings after a save.
function previewEffectiveIntercept() {
  if (!setInterceptEffective || !setIntercept) return;
  const tier = setIntercept.value;
  const sandbox = setSandbox ? setSandbox.value : "workspace";
  let effective = tier;
  if (tier === "auto") {
    effective = sandbox === "read-only" ? "block" : sandbox === "danger" ? "off" : "smart";
  }
  renderEffectiveIntercept({
    intercept_effective: effective,
    intercept_source: tier === "auto" ? "sandbox" : "explicit",
    sandbox: sandbox,
  });
}

// v3.0 R20: the keychain problems as a LIST.
//
// The old renderer printed the raw sentences — one paragraph per broken
// model — into a red box. Six broken models meant six copies of the same
// advice, the panel filled up, and the settings page could not be used at
// all (the user reported the right side cropped and no control
// reachable). The rows now come from the backend as structured slots
// (key_slots); this function turns them into words and wires the ways out.
const KEYRING_STATUS_TEXT = {
  unauthorized: "set.keyring.status.unauthorized",
  missing: "set.keyring.status.missing",
  unavailable: "set.keyring.status.unavailable",
  ok: "set.keyring.status.ok",
};
const KEYRING_REASON_TEXT = {
  unauthorized: "set.keyring.reason.unauthorized",
  missing: "set.keyring.reason.missing",
  unavailable: "set.keyring.reason.unavailable",
};
// The list keeps ONE state: the slots of the last read, and whether the
// user has opened it. Rendering again replaces the list — history never
// stacks up.
const KEYRING_LIST = { expanded: false, slots: [] };

// v3.0.6 (I-20): config.toml could not be parsed. Same banner shape as the
// keychain problem, because both mean "what you see is NOT what is on disk".
// v3.0.7: ONE line, one Details toggle, and the raw reason folded away.
//
// It used to be `box.textContent = t("set.configError", {detail: raw})`: the
// whole English sentence was interpolated into the heading, so the banner was a
// paragraph and the pane had no control on it. The raw text is still here — in
// a monospace block behind Details — because it is evidence when a config really
// fails to parse; it is just no longer the headline.
function renderConfigError(text) {
  const box = document.getElementById("config-error");
  if (!box) return;
  box.textContent = "";
  if (!text) {
    box.classList.add("hidden");
    return;
  }
  box.classList.remove("hidden");
  box.classList.add("errlist", "errlist-collapsed");
  const raw = String(text);
  const head = document.createElement("div");
  head.className = "errlist-summary";
  const line = document.createElement("span");
  line.className = "errlist-summary-text";
  // The conclusion, and only the conclusion.
  line.textContent = t("set.configError.line");
  head.appendChild(line);
  const btn = document.createElement("button");
  btn.className = "errlist-toggle";
  btn.type = "button";
  btn.textContent = t("set.configError.show");
  btn.setAttribute("aria-expanded", "false");
  head.appendChild(btn);
  box.appendChild(head);
  const detail = document.createElement("div");
  detail.className = "errlist-detail hidden";
  const pre = document.createElement("pre");
  pre.textContent = raw;
  detail.appendChild(pre);
  box.appendChild(detail);
  btn.addEventListener("click", function (ev) {
    if (ev && ev.preventDefault) ev.preventDefault();
    const opened = !detail.classList.toggle("hidden");
    btn.textContent = opened ? t("set.configError.hide") : t("set.configError.show");
    btn.setAttribute("aria-expanded", opened ? "true" : "false");
  });
}

// Only the slots that cannot be used. A slot that works is not an error,
// and a slot the user chose to keep in plaintext is not one either.
function keyringBrokenSlots(slots) {
  return (slots || []).filter(function (s) {
    return s && (s.state === "unauthorized" || s.state === "missing" || s.state === "unavailable");
  });
}

function renderKeyringSlots(slots) {
  KEYRING_LIST.slots = slots || [];
  const broken = keyringBrokenSlots(KEYRING_LIST.slots);
  const box = document.getElementById("keyring-error");
  const mod = window.CloseErrorList;
  if (box && mod) {
    const reasons = {};
    Object.keys(KEYRING_REASON_TEXT).forEach(function (code) {
      reasons[code] = t(KEYRING_REASON_TEXT[code]);
    });
    const items = broken.map(function (s) {
      return {
        id: s.id,
        label: s.label || s.id,
        status: t(KEYRING_STATUS_TEXT[s.state] || KEYRING_STATUS_TEXT.unavailable),
        reason: s.reason,
        actions: [
          { id: "retry", label: t("set.keyring.action.retry") },
          { id: "refill", label: t("set.keyring.action.refill") },
        ],
      };
    });
    mod.render(box, {
      summary: t("set.keyring.summary", { n: items.length }),
      reasons: reasons,
      items: items,
      expanded: KEYRING_LIST.expanded,
      toggle: { collapsed: t("set.keyring.toggle.show"), expanded: t("set.keyring.toggle.hide") },
      // v3.0 R20-B: the one-click recovery for the WHOLE list, on the
      // summary line. It is the only action that needs no input.
      summaryAction: { id: "retry-all", label: t("set.keyring.retryAll") },
    }, {
      doc: document,
      onToggle: function (next) {
        KEYRING_LIST.expanded = next;
        renderKeyringSlots(KEYRING_LIST.slots);
      },
      onAction: function (actionId, item) {
        keyringAction(actionId, item.id);
      },
      onSummaryAction: function (actionId) {
        if (actionId === "retry-all") keyringRetryAll();
      },
    });
  }
  renderKeyringPlaintext(KEYRING_LIST.slots);
}

// v3.0 R20-B: a key the user CHOSE to keep in config.toml.
//
// It says so HERE, on every visit to the settings page: a secret on the
// disk must never be something only a log knows about, and it must be
// one click away from being moved back into the keychain.
function renderKeyringPlaintext(slots) {
  const box = document.getElementById("keyring-plaintext");
  if (!box) return;
  const chosen = (slots || []).filter(function (s) { return s && s.plaintext_by_choice; });
  box.textContent = "";
  if (!chosen.length) {
    box.classList.add("hidden");
    return;
  }
  box.classList.remove("hidden");
  const names = chosen.map(function (s) { return s.label || s.id; });
  const text = document.createElement("span");
  text.className = "keyring-plaintext-text";
  text.textContent = t("set.keyring.plaintext.state") + " · " + names.join(", ");
  box.appendChild(text);
  chosen.forEach(function (s) {
    const btn = document.createElement("button");
    btn.className = "keyring-plaintext-btn";
    btn.type = "button";
    btn.textContent = t("set.keyring.plaintext.backFor", { name: s.label || s.id });
    btn.addEventListener("click", function () { keyringReseal(s.id); });
    box.appendChild(btn);
  });
}

// v3.0 R20-B: the ways out of a broken key, in the order of what they cost.
//
//   retry     — free, and what the user usually wants;
//   refill    — the key typed again, written into the keychain;
//   plaintext — the key typed again, kept in config.toml ON PURPOSE.
//
// The third one puts a secret on the disk, so it is never the default: the
// user has to ask for it AND confirm it.
// v3.0 R20-B: the one-click recovery for the WHOLE list.
//
// This is the existing keychain retry (every reference, one budget), and
// it needs no input — which is why it is the only action on the summary
// line. The rows keep their own, single-slot retry.
function keyringRetryAll() {
  keyringPost("/api/settings/keyring/retry", {}, function (d, ok) {
    refreshKeyringSlots();
    if (!ok) {
      showError((d && (d.note || d.message)) || t("set.keyring.failed", { err: "" }));
    }
  });
}

function keyringAction(actionId, slot) {
  if (actionId === "retry") keyringRetrySlot(slot);
  else if (actionId === "refill") keyringRefill(slot);
}

function keyringPost(path, body, done) {
  fetch(apiUrl(path), {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  })
    .then(function (r) { return r.json().then(function (d) { return { ok: r.ok, d: d }; }); })
    .then(function (res) { done(res.d || {}, res.ok); })
    .catch(function (e) { showError(t("set.keyring.failed", { err: String((e && e.message) || e) })); });
}

// v3.0 R20-B-1: retry ONE slot. The answer updates that row in place — no
// page reload, no re-read of the whole pane, and the rows that did not
// change stay exactly where they were.
function keyringRetrySlot(slot) {
  keyringPost("/api/settings/keyring/retry", { slot: slot }, function (d, ok) {
    applyKeyringResult(slot, d, ok);
  });
}

// The row's new state, written into the row itself.
function applyKeyringResult(slot, data, httpOk) {
  const box = document.getElementById("keyring-error");
  const ok = !!(data && data.ok);
  const state = (data && data.state) || (ok ? "ok" : "unavailable");
  if (box) {
    const row = box.querySelector('.errlist-row[data-slot="' + slot + '"]');
    if (row) {
      const status = row.querySelector(".errlist-row-status");
      if (status) {
        status.textContent = t(KEYRING_STATUS_TEXT[state] || KEYRING_STATUS_TEXT.unavailable);
        status.classList.remove("ok");
        if (ok) status.classList.add("ok");
      }
      if (ok) {
        // The slot works now: the actions have nothing left to do.
        const acts = row.querySelector(".errlist-row-actions");
        if (acts && acts.parentNode) acts.parentNode.removeChild(acts);
      } else if (data.message) {
        const parent = row.parentNode;
        let note = parent.querySelector('.errlist-note[data-slot="' + slot + '"]');
        if (!note) {
          note = document.createElement("div");
          note.className = "errlist-note";
          note.setAttribute("data-slot", slot);
          parent.insertBefore(note, row.nextSibling);
        }
        note.textContent = data.message;
      }
    }
    // The summary follows the rows: a fixed model is no longer counted.
    const head = box.querySelector(".errlist-summary-text");
    if (head) {
      const left = box.querySelectorAll(".errlist-row").length - (ok ? 1 : 0);
      head.textContent = t("set.keyring.summary", { n: left });
    }
  }
  if (ok) {
    const s = KEYRING_LIST.slots.filter(function (x) { return x && x.id === slot; })[0];
    if (s) { s.state = "ok"; s.reason = ""; }
  } else if (data.message) {
    showError(data.message);
  }
}

// v3.0 R20-B-2: the key typed again, written into the keychain.
function keyringWrite(slot, key) {
  keyringPost("/api/settings/keyring/put", { slot: slot, key: key }, function (d, ok) {
    applyKeyringResult(slot, d, ok);
    if (ok) closeKeyringForm(slot);
  });
}

// v3.0 R20-B-3: the key typed again, kept in config.toml IN PLAINTEXT.
//
// The warning is shown BEFORE the second click, and the second click is
// what writes the secret to the disk. This path is never one click.
function keyringPlaintext(slot, key) {
  keyringPost("/api/settings/keyring/plaintext", { slot: slot, key: key }, function (d, ok) {
    if (ok) {
      closeKeyringForm(slot);
      refreshKeyringSlots();
    } else {
      applyKeyringResult(slot, d, false);
    }
  });
}

// The undo for the plaintext path: move the key BACK into the keychain.
function keyringReseal(slot) {
  keyringPost("/api/settings/keyring/reseal", { slot: slot }, function (d, ok) {
    if (ok) refreshKeyringSlots();
    else showError((d && d.message) || t("set.keyring.failed", { err: "" }));
  });
}

// Refill: the form appears UNDER the row, so the list stays where it was.
function keyringRefill(slot) {
  const box = document.getElementById("keyring-error");
  if (!box) return;
  const row = box.querySelector('.errlist-row[data-slot="' + slot + '"]');
  if (!row) return;
  const parent = row.parentNode;
  const existing = parent.querySelector(".errlist-form");
  if (existing) {
    parent.removeChild(existing);
    return;
  }
  const form = document.createElement("div");
  form.className = "errlist-form";
  const input = document.createElement("input");
  input.type = "password";
  input.className = "errlist-input";
  input.placeholder = t("set.keyring.keyPlaceholder");
  form.appendChild(input);
  const write = document.createElement("button");
  write.className = "errlist-row-btn";
  write.type = "button";
  write.textContent = t("set.keyring.write");
  write.addEventListener("click", function () { keyringWrite(slot, input.value); });
  form.appendChild(write);
  const plain = document.createElement("button");
  plain.className = "errlist-row-btn";
  plain.type = "button";
  plain.textContent = t("set.keyring.keepPlain");
  const warn = document.createElement("div");
  warn.className = "errlist-warn";
  warn.textContent = t("set.keyring.plaintext.hint");
  form.appendChild(warn);
  plain.addEventListener("click", function () {
    if (plain.getAttribute("data-confirm") === "1") {
      keyringPlaintext(slot, input.value);
      return;
    }
    // The warning appears FIRST. The secret reaches the disk only when
    // the user clicks the confirming button.
    plain.setAttribute("data-confirm", "1");
    plain.textContent = t("set.keyring.confirmPlain");
    warn.classList.add("visible");
  });
  form.appendChild(plain);
  const cancel = document.createElement("button");
  cancel.className = "errlist-row-btn";
  cancel.type = "button";
  cancel.textContent = t("set.keyring.cancel");
  cancel.addEventListener("click", function () { parent.removeChild(form); });
  form.appendChild(cancel);
  parent.insertBefore(form, row.nextSibling);
  if (input.focus) input.focus();
}

function closeKeyringForm(slot) {
  const box = document.getElementById("keyring-error");
  if (!box) return;
  const form = box.querySelector(".errlist-form");
  if (form && form.parentNode) form.parentNode.removeChild(form);
}

// Re-read the slots. The page is NOT reloaded: only the list is redrawn,
// which is what a change of state (a key written, a key moved back) needs.
function refreshKeyringSlots() {
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); })
    .then(function (s) { renderKeyringSlots(s.key_slots || []); })
    .catch(function () {});
}

// v3.0 R14-K: the keychain state, for Settings → Safety.
//
// "reading" is a REAL state — the window is up before the keys are back. Calling
// that "no key" (what the app did while the read still blocked startup) sent
// users to re-enter a key that was never missing.
function renderKeyringStatus(s) {
  const state = document.getElementById("keyring-state");
  const store = document.getElementById("keyring-store");
  const migrate = document.getElementById("keyring-migrate");
  const retry = document.getElementById("keyring-retry");
  if (!state) return;
  const st = (s && s.state) || "unavailable";
  const unavailable = !!(s && s.available === false);
  state.classList.remove("ok", "warn");
  if (unavailable) {
    // v5.3.1: no OS keychain on this machine — plaintext fallback is the
    // supported path, not an error. ASCII-only capability text.
    state.textContent = "OS keychain unavailable - keys stay in config.toml (mode 0600)";
    state.classList.add("warn");
  } else if (st === "ready") {
    state.textContent = t("set.keyring.ready");
    state.classList.add("ok");
  } else {
    state.textContent = (s && s.note) || t("set.keyring.reading");
    if (st === "unavailable") state.classList.add("warn");
  }
  if (store) {
    store.textContent = t("set.keyring.store", {
      kind: (s && s.store) || "?",
      persistence: s && s.persistent ? t("set.keyring.persistent") : t("set.keyring.ephemeral"),
    });
  }
  // A temporary store refuses migration server-side; say so before the click.
  // No keychain at all: disable migration and retry (nothing to move into).
  if (migrate) migrate.disabled = !(s && s.persistent) || unavailable;
  if (retry) retry.disabled = unavailable;
}

function loadKeyringStatus() {
  fetch(apiUrl("/api/settings/keyring"))
    .then(function (r) { return r.json(); })
    .then(renderKeyringStatus)
    .catch(function () {});
}

function runKeyringAction(btn, path) {
  if (!btn || btn.disabled) return;
  const label = btn.textContent;
  btn.disabled = true;
  // The OS prompt can sit for as long as the user takes; the button is the only
  // place that says the app is waiting on a human, so it must say it.
  btn.textContent = t("set.keyring.waiting");
  fetch(apiUrl(path), { method: "POST", headers: { "content-type": "application/json" }, body: "{}" })
    .then(function (r) { return r.json().then(function (d) { return { ok: r.ok, d: d }; }); })
    .then(function (res) {
      btn.textContent = label;
      btn.disabled = false;
      if (!res.ok) {
        // v3.0 R20: the list belongs to the list. A failure of a WHOLE-keychain
        // action is a sentence in a toast, not red prose in the banner.
        showError((res.d && res.d.message) || t("set.keyring.failed", { err: "" }));
        return;
      }
      loadKeyringStatus();
      // The slots changed, so the rows are re-read and redrawn. The page is
      // NOT reloaded and the drawer stays open.
      refreshKeyringSlots();
    })
    .catch(function () {
      btn.textContent = label;
      btn.disabled = false;
    });
}

document.getElementById("keyring-migrate")?.addEventListener("click", function () {
  runKeyringAction(this, "/api/settings/keyring/migrate");
});
document.getElementById("keyring-retry")?.addEventListener("click", function () {
  runKeyringAction(this, "/api/settings/keyring/retry");
});

// v3.0 R13-A: the recorded egress lines. Refreshed on open and on demand, so a
// user can see that "log" really does record instead of taking it on faith.
function loadNetEgress() {
  if (!netEgressLines) return;
  fetch(apiUrl("/api/net/egress")).then(function (r) { return r.json(); }).then(function (d) {
    const lines = d.lines || [];
    netEgressLines.textContent = lines.length ? lines.slice(-40).join("\n") : t("set.net.recent.empty");
  }).catch(function () { netEgressLines.textContent = t("settings.read.fail", { err: "net/egress" }); });
}

document.getElementById("net-egress-refresh")?.addEventListener("click", loadNetEgress);

// v4.0.0 QA (R-F2): the settings hint lines are injected by JS with t(), not
// data-i18n nodes. Cache the last server snapshot and refresh every injected
// static line on close:langchange so a language switch never leaves mixed copy.
let lastSettings = null;
// v5.3.1 (B-04): #set-sandbox mirrors the configured tier. Only an explicit
// user change sets this flag; saveSettings sends the tier only while dirty, so
// a downgrade notice or a pre-filled value cannot rewrite config.toml silently.
let sandboxDirty = false;

// Apply the persisted sandbox tier to the form and clear the dirty flag.
function applySandboxField(s) {
  if (setSandbox) setSandbox.value = s.sandbox || "workspace";
  if (setSandboxWarn) setSandboxWarn.textContent = s.sandbox === "danger" ? t("set.sandbox.warn") : "";
  sandboxDirty = false;
}

// User picked a sandbox tier in the selector: mark it for the next Save.
function markSandboxEdited() {
  sandboxDirty = true;
  if (setSandboxWarn) {
    setSandboxWarn.textContent = setSandbox.value === "danger" ? t("set.sandbox.warn") : "";
  }
  previewEffectiveIntercept();
}
function updateUpdateKeyHint(s) {
  if (!setUpdateKeyHint) return;
  const src = s || lastSettings || {};
  setUpdateKeyHint.textContent = src.update_trusted_keys
    ? t("set.updateKey.some", { prefix: src.update_key_prefix || "", n: src.update_trusted_keys })
    : t("set.updateKey.none");
}
function refreshSettingsDynamicCopy() {
  updateUpdateKeyHint(lastSettings);
  updateTurnCapHint();
  if (lastSettings) {
    if (setSandboxWarn) setSandboxWarn.textContent = lastSettings.sandbox === "danger" ? t("set.sandbox.warn") : "";
    if (setVisionEffective) {
      setVisionEffective.textContent = mediaEffectiveText(lastSettings.vision_enabled, lastSettings.vision_source);
    }
    if (setVideoEffective) {
      setVideoEffective.textContent = mediaEffectiveText(lastSettings.video_enabled, lastSettings.video_source);
    }
    if (setAudioEffective) {
      setAudioEffective.textContent = mediaEffectiveText(lastSettings.audio_enabled, lastSettings.audio_source);
    }
    if (setContextEffective) {
      const src = lastSettings.context_window_source;
      const srcLabel = src === "user" ? t("set.source.user")
        : src === "profile" ? t("set.source.profile")
        : src === "auto" ? t("set.source.auto")
        : t("set.source.default");
      setContextEffective.textContent = t("set.effective.source", {
        v: (lastSettings.context_window || 0) + " tokens", src: srcLabel });
    }
    if (setSearchKey) {
      setSearchKey.placeholder = lastSettings.search_key ? "current: " + lastSettings.search_key + " (leave blank to keep)" : "no key";
    }
    renderRiskClasses(lastSettings.risk_classes || []);
    renderEffectiveIntercept(lastSettings);
    renderAllowlist(lastSettings.allowlist || []);
    if (lastSettings.key_slots) renderKeyringSlots(lastSettings.key_slots);
    if (lastSettings.config_error) renderConfigError(lastSettings.config_error);
  } else if (setSearchKey) {
    setSearchKey.placeholder = "no key";
  }
  try { previewEffectiveIntercept(); } catch (e) {}
}
document.addEventListener("close:langchange", refreshSettingsDynamicCopy);

// v4.0.2: shared effective-capability text for vision/video/audio.
function mediaEffectiveText(enabled, source) {
  const srcLabel = source === "both" ? t("set.source.both")
    : source === "profile" ? t("set.source.profile")
    : source === "user" ? t("set.source.user")
    : t("set.source.off");
  return t("set.effective.source", {
    v: enabled ? t("common.on") : t("common.off"), src: srcLabel });
}

function openSettings() {
  closeDrawer(changesDrawer);
  closeDrawer(sessionDrawer);
  openDrawer(settingsDrawer);
  loadAdvisor();
  loadToolsList();
  // v2.1.1: the command rule table. Loaded with the drawer, because the pane
  // is one click away and the list is small.
  loadPermissionRules();
  renderProfileManage();
  loadUsage();
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
    lastSettings = s;
    CURRENT_THEME = normalizeTheme(s.theme || "auto");
    var themeSelectEl = document.getElementById("set-theme");
    if (themeSelectEl) themeSelectEl.value = CURRENT_THEME;
    setBaseUrl.value = s.base_url || "";
    setApiKey.value = "";
    setApiKey.placeholder = s.api_key_masked ? "current: " + s.api_key_masked + " (leave blank to keep)" : "no key (leave blank)";
    setModel.value = s.model || "";
    setVision.checked = !!s.vision_enabled;
    if (setVideo) setVideo.checked = !!s.video_enabled;
    if (setAudio) setAudio.checked = !!s.audio_enabled;
    // v1.0.60 (Bug-1): show the EFFECTIVE vision/video/audio values + sources
    // (the runtime uses profile.<flag> || [model].<flag>_enabled).
    if (setVisionEffective) {
      setVisionEffective.textContent = mediaEffectiveText(s.vision_enabled, s.vision_source);
    }
    if (setVideoEffective) {
      setVideoEffective.textContent = mediaEffectiveText(s.video_enabled, s.video_source);
    }
    if (setAudioEffective) {
      setAudioEffective.textContent = mediaEffectiveText(s.audio_enabled, s.audio_source);
    }
    // v1.0.131: the autonomy radios were removed. They were hidden, and the
    // save path sent a hard-coded "balanced" every time, which would silently
    // overwrite the real level; the field is no longer sent at all.
    setWorkspace.value = s.workspace || "";
    currentWorkspace = s.workspace || "";
    // v1.0.57: 0 = unlimited (∞) → show blank; a positive value is the cap.
    setCapRemote.value = (s.cap_cloud != null && s.cap_cloud > 0) ? s.cap_cloud : "";
    setCapLocal.value = (s.cap_local != null && s.cap_local > 0) ? s.cap_local : "";
    // v1.0.58 (C): show the EFFECTIVE context window + where it came from, so
    // the user can see that their setting (not the model table) is in effect.
    if (setContextEffective) {
      const src = s.context_window_source;
      const srcLabel = src === "user" ? t("set.source.user")
        : src === "profile" ? t("set.source.profile")
        : src === "auto" ? t("set.source.auto")
        : t("set.source.default");
      setContextEffective.textContent = t("set.effective.source", {
        v: (s.context_window || 0) + " tokens", src: srcLabel });
    }
    // v3.0.6 (model route): what the endpoint probe measured. The sentence is
    // written by the server (capability.summary), so its words - including
    // "Not probed" - are pinned in Rust; this only places it under the window line.
    if (setContextEffective && s.capability && s.capability.summary) {
      let capEl = document.getElementById("set-capability-state");
      if (!capEl) {
        capEl = document.createElement("div");
        capEl.id = "set-capability-state";
        capEl.className = "set-desc";
        setContextEffective.insertAdjacentElement("afterend", capEl);
      }
      capEl.textContent = s.capability.summary;
    }
    if (setMaxTokens) setMaxTokens.value = (s.max_tokens != null && s.max_tokens > 0) ? s.max_tokens : "";
    setPythonPath.value = s.python_path || "";
    // v3.0 R13-A: the outbound tier, its allow list and the boundary sentence
    // the backend sends (net::EGRESS_LIMITS). Rendered, never re-typed in JS.
    if (setNetMode) setNetMode.value = s.net_mode || "log";
    if (setNetAllow) setNetAllow.value = (s.net_allow || []).join("\n");
    if (setNetLimits) setNetLimits.textContent = s.egress_limits || "";
    // v3.0 R20: the list is rendered from the STRUCTURED slots, not from the
    // per-slot sentences — one summary line, the rows behind "View".
    renderKeyringSlots(s.key_slots || []);
    // v3.0.6 (I-20): the backend records why a config file that EXISTS could not
    // be used. Without this banner the pane showed defaults as if they were the
    // user's configuration, and there was no way to tell that the file on disk
    // was being ignored.
    renderConfigError(s.config_error || "");
    loadNetEgress();
    loadKeyringStatus();
    applySandboxField(s);
    // v1.0.126: the approval tier shows BOTH the configured value and the
    // effective one. `auto` under `danger` is `off`, and the user must see it.
    if (setIntercept) setIntercept.value = s.intercept || "auto";
    if (setJudgeEnabled) setJudgeEnabled.checked = s.judge_enabled !== false;
    if (setApprovalTimeout) setApprovalTimeout.value = s.approval_timeout_secs != null ? s.approval_timeout_secs : 600;
    if (setJudgeTimeout) setJudgeTimeout.value = s.judge_timeout_ms != null ? s.judge_timeout_ms : 2000;
    // v3.0.3 F1: the API speaks seconds, the pane speaks minutes. A value that
    // is not a whole minute (set from the CLI) is shown with one decimal
    // instead of being rounded into a different ceiling.
    if (setMaxTurnMinutes) {
      const secs = s.max_turn_secs != null ? Number(s.max_turn_secs) : 1800;
      // 1800 -> "30"; a CLI-set 90 -> "1.5" (one decimal, not a different
      // ceiling rounded into the field).
      setMaxTurnMinutes.value = String(secs / 60);
    }
    updateTurnCapHint();
    renderRiskClasses(s.risk_classes || []);
    renderEffectiveIntercept(s);
    // v1.0.10: max steps defaults to UNLIMITED. The field shows empty (= unlimited)
    // unless the user set a custom value; legacy stored defaults (500 / 10000)
    // are normalised back to empty so the default really is unlimited.
    if (setMaxSteps) {
      // v1.0.61: 0 / unset = unlimited; only legacy pseudo-defaults are hidden.
      const ms = s.max_steps;
      setMaxSteps.value = (ms != null && ms !== 500 && ms !== 10000) ? ms : "";
    }
    setSearchEndpoint.value = s.search_endpoint || "";
    setSearchProvider.value = s.search_provider || "";
    setSearchKey.value = "";
    setSearchKey.placeholder = s.search_key ? "current: " + s.search_key + " (leave blank to keep)" : "no key";
    setSearchUrl.value = s.search_url || "";
    setSearchEndpoints.value = (s.search_endpoints || []).join("\n");
    setSounds.checked = s.sounds_enabled !== false;
    soundsEnabled = s.sounds_enabled !== false;
    // v3.0.5 (B-14): the task-list FAB switch. The panel is resident, so
    // this is the only thing that hides it.
    if (setTodoFab) setTodoFab.checked = s.todo_fab_enabled !== false;
    // v3.0.6: automatic updates. The box mirrors the stored switch (ON unless
    // it was turned off), the field mirrors the cadence, and the hint says how
    // many keys are in force without ever echoing a key.
    if (setAutoUpdate) setAutoUpdate.checked = s.update_enabled !== false;
    if (setUpdateHours) setUpdateHours.value = s.update_check_hours ? String(s.update_check_hours) : "";
    if (setUpdateSource) setUpdateSource.value = s.update_source || "";
    if (setUpdatePubkey) setUpdatePubkey.value = "";
    updateUpdateKeyHint(s);
    if (rustHintRow) rustHintRow.hidden = true;

    renderAllowlist(s.allowlist || []);
    // The ACTIVE PROFILE is what the runtime actually uses, so it must win over
    // the legacy [model] section for the edit form (otherwise the form showed a
    // stale base_url/model while requests went to the profile).
    prefillModelFormFromActive();
    }).catch(function (err) {
    showError(t("settings.read.fail", { err: err.message }));
  });
}

on(setIntercept, "change", previewEffectiveIntercept);

// v3.0.3 F1: the no-limit hint is permanent while the field reads 0. It is not
// a toast: the cost of an unlimited turn is invisible until something says it.
function updateTurnCapHint() {
  if (!setMaxTurnMinutes || !setMaxTurnHint) return;
  const raw = String(setMaxTurnMinutes.value).trim();
  const n = raw === "" ? NaN : Number(raw);
  const unlimited = raw !== "" && isFinite(n) && n === 0;
  setMaxTurnHint.hidden = !unlimited;
  setMaxTurnHint.textContent = unlimited ? t("set.turnCap.hint") : "";
}
if (setMaxTurnMinutes) {
  on(setMaxTurnMinutes, "input", updateTurnCapHint);
  on(setMaxTurnMinutes, "change", updateTurnCapHint);
}
function closeSettings() {
  closeDrawer(settingsDrawer);
}

function renderAllowlist(rules) {
  if (!allowlistList) return;
  allowlistList.innerHTML = "";
  if (!rules.length) {
    const empty = document.createElement("div");
    empty.className = "allowlist-empty";
    empty.textContent = t("set.allowlist.empty");
    allowlistList.appendChild(empty);
    return;
  }
  rules.forEach(function (rule) {
    const item = document.createElement("div");
    item.className = "allowlist-item";
    const label = document.createElement("span");
    label.textContent = rule;
    const del = document.createElement("button");
    del.type = "button";
    del.className = "icon-btn sm";
    del.title = t("common.delete");
    del.setAttribute("aria-label", t("common.delete"));
    del.innerHTML = '<svg class="ic sm"><use href="#i-trash"/></svg>';
    del.addEventListener("click", guardRepeat(function () {
      openConfirmModal({
        title: t("common.delete"),
        body: t("common.confirmDelete", { name: rule }),
        action: function () { deleteAllowlistRule(rule); },
      });
    }));
    item.appendChild(label);
    item.appendChild(del);
    allowlistList.appendChild(item);
  });
}

function deleteAllowlistRule(rule) {
  fetch(apiUrl("/api/allowlist"), {
    method: "DELETE",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ rule: rule }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (data.ok) openSettings();
  }).catch(function (err) {
    showError("Remove allowlist failed: " + err.message);
  });
}


// ── v2.1.1: permission rules (settings → Safety) ────────────────────────────
// The gate reads CLOSE_PERMISSION_ALLOW / _DENY once per process, so what this
// pane shows is what the RUNNING app will use. Every edit is one whole-table
// PUT followed by a fresh GET: the re-read is the confirmation, never a local
// guess about what the server kept.
let permRules = { allow: [], deny: [] };
let permFromEnv = { allow: false, deny: false };

function setPermStatus(message, isErr) {
  if (!permStatusEl) return;
  permStatusEl.textContent = message || "";
  permStatusEl.classList.toggle("err", !!isErr);
}

function permFindDuplicate(list, rule) {
  const needle = rule.toLowerCase();
  return list.some(function (item) { return item.toLowerCase() === needle; });
}

function renderPermEnvNote() {
  if (!permEnvNote) return;
  let key = "";
  if (permFromEnv.allow && permFromEnv.deny) key = "perm.env.both";
  else if (permFromEnv.allow) key = "perm.env.allow";
  else if (permFromEnv.deny) key = "perm.env.deny";
  permEnvNote.textContent = key ? t(key) : "";
  permEnvNote.classList.toggle("hidden", !key);
}

function renderPermColumn(host, kind, rules, showEmpty) {
  if (!host) return;
  host.innerHTML = "";
  if (!rules.length) {
    // When BOTH columns are empty the global empty state speaks for both, so
    // the per-column placeholder would just repeat it.
    if (!showEmpty) return;
    const empty = document.createElement("div");
    empty.className = "perm-item-empty";
    empty.textContent = t("perm.none");
    host.appendChild(empty);
    return;
  }
  rules.forEach(function (rule) {
    const row = document.createElement("div");
    row.className = "perm-item";
    row.setAttribute("data-perm-kind", kind);
    row.setAttribute("data-perm-rule", rule);
    const label = document.createElement("span");
    label.className = "perm-rule";
    label.textContent = rule;
    const del = document.createElement("button");
    del.type = "button";
    del.className = "icon-btn sm";
    del.title = t("common.delete");
    del.setAttribute("aria-label", t("common.delete"));
    del.innerHTML = '<svg class="ic sm"><use href="#i-trash"/></svg>';
    del.addEventListener("click", guardRepeat(function () {
      const next = { allow: permRules.allow.slice(), deny: permRules.deny.slice() };
      next[kind] = next[kind].filter(function (item) { return item !== rule; });
      savePermissionRules(next, null);
    }));
    row.appendChild(label);
    row.appendChild(del);
    host.appendChild(row);
  });
}

function renderPermissionRules() {
  const bothEmpty = permRules.allow.length === 0 && permRules.deny.length === 0;
  renderPermColumn(permAllowList, "allow", permRules.allow, !bothEmpty);
  renderPermColumn(permDenyList, "deny", permRules.deny, !bothEmpty);
  if (permEmptyEl) permEmptyEl.classList.toggle("hidden", !bothEmpty);
}

function loadPermissionRules() {
  if (!permAllowList || !permDenyList) return;
  setPermStatus("");
  fetch(apiUrl("/api/permission/rules")).then(function (r) { return r.json(); }).then(function (data) {
    if (!data || data.ok === false) {
      setPermStatus(t("perm.fail", { err: (data && (data.message || data.error)) || "" }), true);
      return;
    }
    permRules = {
      allow: Array.isArray(data.allow) ? data.allow.slice() : [],
      deny: Array.isArray(data.deny) ? data.deny.slice() : [],
    };
    permFromEnv = { allow: !!data.allow_from_env, deny: !!data.deny_from_env };
    renderPermissionRules();
    renderPermEnvNote();
  }).catch(function (err) {
    setPermStatus(t("perm.fail", { err: err.message }), true);
  });
}

function savePermissionRules(next, onSaved) {
  setPermStatus(t("perm.saving"), false);
  fetch(apiUrl("/api/permission/rules"), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ allow: next.allow, deny: next.deny }),
  }).then(function (r) {
    return r.json().then(function (data) { return { status: r.status, data: data }; });
  }).then(function (res) {
    const data = res.data || {};
    if (!res.status || res.status >= 400 || data.ok === false) {
      const why = data.message || data.error || ("HTTP " + res.status);
      setPermStatus(t("perm.fail", { err: why }), true);
      return;
    }
    loadPermissionRules();
    showToast(t("perm.saved"), 3500);
    if (onSaved) onSaved();
  }).catch(function (err) {
    setPermStatus(t("perm.fail", { err: err.message }), true);
  });
}

function addPermRule() {
  if (!permAddInput) return;
  const kind = permAddKind ? permAddKind.value : "allow";
  const rule = permAddInput.value.split(/\s+/)
    .filter(function (part) { return part.length > 0; })
    .join(" ");
  if (!rule) return;
  if (rule.indexOf(";") >= 0) {
    setPermStatus(t("perm.invalid.semicolon"), true);
    return;
  }
  if (rule.length > 200) {
    setPermStatus(t("perm.invalid.long"), true);
    return;
  }
  const current = kind === "deny" ? permRules.deny : permRules.allow;
  if (permFindDuplicate(current, rule)) {
    setPermStatus(t("perm.invalid.dupe", { rule: rule }), true);
    return;
  }
  const next = { allow: permRules.allow.slice(), deny: permRules.deny.slice() };
  next[kind].push(rule);
  savePermissionRules(next, function () {
    permAddInput.value = "";
    permAddInput.focus();
  });
}

on(permAddBtn, "click", guardRepeat(addPermRule));
on(permAddInput, "keydown", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  if (e.key === "Enter") {
    e.preventDefault();
    addPermRule();
  }
});

// v3.0.3 F1: the field is minutes; the backend stores seconds.
//   ""      -> undefined (leave the stored value alone)
//   "0"     -> 0 (no limit)
//   "2.5"   -> refused: a fractional minute is not a number this switch has
//              ever meant, and rounding it would change the ceiling silently.
function turnCapSecsFromField() {
  if (!setMaxTurnMinutes) return undefined;
  const raw = String(setMaxTurnMinutes.value).trim();
  if (raw === "") return undefined;
  const n = Number(raw);
  if (!isFinite(n) || n < 0 || Math.floor(n) !== n) return null;
  return Math.round(n * 60);
}

function saveSettings() {
  // v3.0.3 F1: refuse a fractional / negative minute BEFORE the request. The
  // server would answer 400 too; failing here keeps the message next to the
  // field the user is looking at.
  const turnSecs = turnCapSecsFromField();
  if (turnSecs === null) {
    showError(t("set.turnCap.bad"));
    return;
  }
  const body = {
    // v1.0.113: model connection fields live in the Add-model sheet. Saving
    // General/Appearance must never overwrite the active model with whatever
    // hidden form values happen to be present.
    // v1.0.116: the Appearance row is gone; only send a theme when the control
    // actually exists, otherwise every save would reset the theme to "auto".
    workspace: setWorkspace.value.trim(),
    // v1.0.57: blank = unlimited → send 0 (the backend stores Some(0) = ∞).
    cap_cloud: setCapRemote.value.trim() === "" ? 0 : parseInt(setCapRemote.value, 10),
    cap_local: setCapLocal.value.trim() === "" ? 0 : parseInt(setCapLocal.value, 10),
    python_path: setPythonPath.value.trim(),
    // v5.3.1 (B-04): omit unless the user edited the selector; the server keeps
    // the stored tier when the field is absent.
    sandbox: (setSandbox && sandboxDirty) ? setSandbox.value : undefined,
    // v3.0 R13-A: the outbound tier and its allow list. Sent only when the
    // controls exist, so a slimmed-down UI never resets them.
    net_mode: setNetMode ? setNetMode.value : undefined,
    net_allow: setNetAllow
      ? setNetAllow.value.split("\n").map(function (h) { return h.trim(); })
          .filter(function (h) { return h.length > 0; })
      : undefined,
    // v1.0.126: the four-value approval tier + judge + wait ceiling. The next
    // conversation picks them up (AgentConfig reads Config::load_auto per run).
    intercept: setIntercept ? setIntercept.value : undefined,
    judge_enabled: setJudgeEnabled ? setJudgeEnabled.checked : undefined,
    approval_timeout_secs: setApprovalTimeout && setApprovalTimeout.value !== ""
      ? parseInt(setApprovalTimeout.value, 10) : 600,
    // v3.0.6: sent as a NUMBER so the server's validation (0 | 1..60000) sees
    // the same shape it documents; an empty field means "the default".
    judge_timeout_ms: setJudgeTimeout && setJudgeTimeout.value !== ""
      ? parseInt(setJudgeTimeout.value, 10) : 2000,
    // v3.0.3 F1: minutes in the field, SECONDS on the wire. Blank means
    // "unchanged" (undefined) so a slimmed-down pane cannot reset a value it
    // never showed. A non-integer is refused here with the same rule the
    // server applies — never silently rounded.
    max_turn_secs: turnSecs,
    // v1.0.61: blank must actively CLEAR the stored budget (0 = unlimited).
    // Sending null meant "no change", so a legacy 10_000 could never be removed.
    max_steps: setMaxSteps.value ? parseInt(setMaxSteps.value, 10) : 0,
    search_endpoint: setSearchEndpoint.value.trim(),
    search_provider: setSearchProvider.value,
    search_key: setSearchKey.value.trim(),
    search_url: setSearchUrl.value.trim(),
    search_endpoints: setSearchEndpoints.value.split("\n").map(function (s) { return s.trim(); }).filter(function (s) { return s.length > 0; }),
    sounds_enabled: setSounds.checked,
    // v3.0.5 (B-14): undefined means "leave it alone" — a slimmed-down pane
    // must not switch the FAB off by accident.
    todo_fab_enabled: setTodoFab ? setTodoFab.checked : undefined,
    // v3.0.6: the update switch and its inputs. A blank interval is an explicit
    // "back to the 6 h default" (0), not "leave it alone"; a blank key means
    // "keep the trust anchors I already have".
    update_enabled: setAutoUpdate ? setAutoUpdate.checked : undefined,
    update_check_hours: setUpdateHours
      ? (setUpdateHours.value ? parseInt(setUpdateHours.value, 10) : 0)
      : undefined,
    update_source: setUpdateSource ? setUpdateSource.value.trim() : undefined,
    update_pubkey: setUpdatePubkey ? setUpdatePubkey.value.trim() : undefined,
    // v1.0.110: blank omits the key, so the server keeps the current value
    // (sending 0 would be clamped up to the 1024 floor).
    max_tokens: (setMaxTokens && setMaxTokens.value) ? parseInt(setMaxTokens.value, 10) : undefined,
  };
  // v1.0.125: the old `#set-theme` <select> is gone (the theme cards replaced
  // it), so the live theme state is the only source of truth here.
  body.theme = CURRENT_THEME;
  fetch(apiUrl("/api/settings"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) {
      showError(data.message || data.error);
      return;
    }
    applyThemeValue(CURRENT_THEME);
    sandboxDirty = false;
    // v3.0.5 (B-14): the switch takes effect NOW, not at the next reload —
    // "switch it off and it never appears again" has to be true at once.
    if (window.TodoPanel && setTodoFab) window.TodoPanel.setEnabled(setTodoFab.checked);
    // v3.0.6: switching updates OFF takes the chip away now, not at the next
    // tick: /api/update/check with the switch off clears the offer silently.
    if (setAutoUpdate && !setAutoUpdate.checked) {
      fetch(apiUrl("/api/update/check"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      }).catch(function () { /* the poll will catch up */ });
    }
    if (CURRENT_THEME === "cli") {
      setTimeout(function () { openCliTerminal(); }, 400);
    }
    closeSettings();
    // v3.0 R17-B: when the keychain did not answer, the key is still in
    // config.toml as plaintext. The server sends the sentence; saying "saved"
    // without it is how a refused keychain looked like a sealed one.
    var sealWarn = (data.warnings && data.warnings.length) ? data.warnings[0] : "";
    showToast(sealWarn || t("set.saved"), sealWarn ? 9000 : 4000);
  }).catch(function (err) {
    if (serverOffline) {
      showError(t("settings.offline"));
    } else {
      showError(t("settings.read.fail", { err: err.message }));
    }
  });
}

// --- tools pane ---
function appendEvolveLog(status, message) {
  const log = document.getElementById("evolve-log");
  if (!log) return;
  const entry = document.createElement("div");
  entry.className = "evolve-entry " + (status === "ok" ? "ok" : "err");
  entry.textContent = message || (status === "ok" ? "self_evolve succeeded" : "self_evolve failed");
  log.appendChild(entry);
  while (log.childNodes.length > 5) log.removeChild(log.firstChild);
}

function loadToolsList() {
  if (!toolsList) return;
  toolsList.textContent = t("common.loading");
  fetch(apiUrl("/api/tools")).then(function (r) { return r.json(); }).then(function (data) {
    toolsList.innerHTML = "";
    const count = data.count != null ? data.count : (data.tools || []).length;
    const quota = data.quota != null ? data.quota : 125;
    if (quotaLabel) quotaLabel.textContent = t("tools.quota", { n: count, quota: quota });
    (data.tools || []).forEach(function (tool) {
      const row = document.createElement("div");
      row.className = "toolbox-item";
      const head = document.createElement("div");
      head.className = "toolbox-head";
      const headIcon = document.createElement("svg");
      headIcon.className = "ic sm";
      headIcon.innerHTML = '<use href="#i-wrench"/>';
      const headLabel = document.createElement("span");
      headLabel.className = "tool-name-el";
      headLabel.textContent = tool.name || tool.path;
      head.appendChild(headIcon);
      head.appendChild(headLabel);
      if (tool.status === "trial") {
        const badge = document.createElement("span");
        badge.className = "toolbox-trial-badge";
        badge.textContent = t("common.try");
        head.appendChild(badge);
      }
      const meta = document.createElement("div");
      meta.className = "toolbox-meta";
      meta.textContent = summarize(tool.description || "", 40);
      const actions = document.createElement("div");
      actions.className = "toolbox-actions";
      const view = document.createElement("button");
      view.type = "button";
      view.className = "btn-ghost sm";
      view.textContent = t("common.view");
      view.addEventListener("click", function () { showChangePreview("created", tool.path, null); });
      const del = document.createElement("button");
      del.type = "button";
      del.className = "btn-ghost sm";
      del.textContent = t("common.delete");
      del.addEventListener("click", function () { deleteTool(tool.path); });
      actions.appendChild(view);
      actions.appendChild(del);
      row.appendChild(head);
      row.appendChild(meta);
      row.appendChild(actions);
      toolsList.appendChild(row);
    });
    if (!data.tools || !data.tools.length) {
      toolsList.textContent = t("tools.empty");
    }
  }).catch(function (err) {
    toolsList.textContent = t("common.loadFailed", { msg: err.message });
  });
}

function deleteTool(path) {
  openConfirmModal({
    title: "Delete tool",
    body: "Delete this tool? This removes the saved self-evolved tool.",
    confirmLabel: t("modal.delete"),
    destructive: true,
    action: function () {
      closeDeleteModal();
      fetch(apiUrl("/api/tools"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ path: path }),
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (data.ok) loadToolsList();
        else showError(data.message || "Delete failed");
      }).catch(function (err) {
        showError("Delete failed: " + err.message);
      });
    },
  });
}

// --- drawers ---
var _drawerOutsideHandlers = {};

function openDrawer(el) {
  if (!el) return;
  el.classList.remove("hidden");
  el.classList.remove("exiting");
  // v1.0.101: let drawer content re-measure itself now that it has layout
  // (the settings tab glider reads offsetWidth, which is 0 while hidden).
  el.dispatchEvent(new CustomEvent("drawer:opened"));
  // Click outside to close
  var drawerId = el.id;
  if (!_drawerOutsideHandlers[drawerId]) {
    _drawerOutsideHandlers[drawerId] = function (e) {
      if (el.classList.contains("hidden")) return;
      if (el.contains(e.target)) return;
      // Clicks on transient overlays must NOT dismiss the drawer. E.g. clicking
      // the "saved" toast (which lives outside the drawer) used to close the
      // Settings page at the same time.
      var t = e.target;
      if (t && t.closest && t.closest("#toast, .popover, #confirm-modal, #ask-card, #content-viewer, #wizard-area, #model-modal")) {
        return;
      }
      closeDrawer(el);
    };
    // Use setTimeout to avoid the current click event from immediately closing
    setTimeout(function () {
      document.addEventListener("mousedown", _drawerOutsideHandlers[drawerId], true);
    }, 0);
  }
}

function closeDrawer(el) {
  if (!el) return;
  // v1.0.113: the session list is part of the desktop shell now; other panels
  // (settings, changes) must not make it disappear.
  if (el === sessionDrawer && document.body.classList.contains("has-sidebar")) return;
  if (el.classList.contains("hidden")) return;
  el.classList.add("exiting");
  var drawerId = el.id;
  setTimeout(function () {
    if (!el.classList.contains("exiting")) return;
    el.classList.add("hidden");
    el.classList.remove("exiting");
  }, 160);
  // Remove outside click handler
  if (_drawerOutsideHandlers[drawerId]) {
    document.removeEventListener("mousedown", _drawerOutsideHandlers[drawerId], true);
    delete _drawerOutsideHandlers[drawerId];
  }
}

// --- App Server client (close-app-server wire protocol) ---
//
// Transport: fetch + ReadableStream over GET SSE, NOT EventSource. Reason: the
// HTTP status has to be readable, because 404/405/501 mean "this build has no
// protocol surface" and must degrade AT ONCE instead of being retried forever,
// while 5xx and network errors are worth an exponential retry. EventSource
// hides the status and silently reconnects on its own.
//
// v3.0: the path and the handshake were wrong in ways that compounded. The
// reader aimed at a route no build ever served, with a POST body the route does
// not accept, and it only recognised a `hello_ack` reply while the transport
// opens with `hello`. Each mistake alone was enough to keep the stream dead;
// the three together made it invisible.
//
// The client is never load-bearing. Everything it renders is also delivered by
// the legacy `/events` SSE or the REST polls, so the moment the stream cannot be
// established the GUI degrades to exactly that path — announced by one quiet
// line, never a dialog.
// v3.0: GET /api/events, SSE. This is the route close-gui actually serves; it
// answers with `text/event-stream`, one `data:` frame per `ServerMessage`, plus
// `:` keep-alive comments every 15 s.
const APP_SERVER_PATH = "/api/events";
// Must match close_app_server::PROTOCOL_VERSION. Only the MAJOR has to agree: a
// minor mismatch negotiates down to the lower minor on the server side.
const APP_SERVER_PROTOCOL = "1.0";
const APP_SERVER_MAX_ATTEMPTS = 6;
// v3.0: how long a connection may stay silent before the UI stops trusting it.
// 5 s is the handshake window the product contract names; 20 s is past the
// server's 15 s keep-alive interval, i.e. genuinely dead rather than idle.
const APP_SERVER_HELLO_TIMEOUT_MS = 5000;
const APP_SERVER_SILENCE_TIMEOUT_MS = 20000;
// A degraded client keeps probing: a server that gains the route, or one that
// was merely busy, must come back WITHOUT a page reload.
const APP_SERVER_RECOVERY_MS = 30000;
// Legacy `/events` tags that duplicate a protocol event once the app-server
// stream is live. Suppressing the legacy copy is what stops a character from
// being appended twice; the legacy stream still carries everything the protocol
// does not model (approvals, asks, sub-agents, workspace requests, progress).
const APP_SERVER_OWNED_LEGACY = ["status_changed", "assistant_delta", "assistant_done",
  "tool_call_started", "tool_call_finished", "context_compacted", "error", "cancelled"];
// v3.0.6 (I-17): plan_generated / plan_step_done used to be in the list above,
// but close-app-server has no equivalent frame (its ServerMessage only carries
// plan_updated, which feeds the strip, not the card). Suppressing them meant the
// in-message plan card stayed on the PREVIOUS turn's plan and markPlanStepDone
// never ran, so the closing summary counted "0/N steps done" for a finished
// plan. Nothing duplicates these two on the protocol path - they are removed,
// not replaced.

const appServer = {
  state: "idle",      // idle | connecting | live | degraded
  attempts: 0,
  retryTimer: null,
  abort: null,
  lastEventId: "",
  seq: {},            // turn_id -> highest seq already rendered
  resumed: false,
  callNames: {},      // call_id -> tool name (tool_call_finished carries none)
  // v3.1.1: bounded per-turn / per-call bookkeeping. Both maps used to keep
  // one entry per turn and per tool call for the life of the window; a
  // long-running app accumulated them forever.
  watchdog: null,     // handshake / silence timer; one at a time
  notice: "",         // "" | "quiet" | "err"
  noticeKey: "",      // kept so a language switch can re-render the line
  noticeVars: null
};

// v1.7.1: the right-hand rails are fed by this client, not by the 3s poll. They
// receive every protocol frame plus the stream's own health, and they stop
// polling while it is live. `const appServer` is not a window property, so this
// object is the one read-only bridge a rail may use.
const appServerRailListeners = [];
function appServerSubscribe(fn) {
  if (typeof fn === "function" && appServerRailListeners.indexOf(fn) === -1) {
    appServerRailListeners.push(fn);
  }
  return fn;
}
function appServerEmit(msg) {
  for (let i = 0; i < appServerRailListeners.length; i += 1) {
    try {
      appServerRailListeners[i](msg);
    } catch (e) {
      softFail("appServerEmit", e);
    }
  }
}
window.AppServer = {
  state: function () { return appServer.state; },
  subscribe: appServerSubscribe
};

function appServerSupported() {
  return !!(window.fetch && window.TextDecoder && window.AbortController && window.ReadableStream);
}

// ONE quiet line above the composer. kind === "" clears it.
function appServerNotice(kind, key, vars) {
  const el = document.getElementById("evt-notice");
  appServer.notice = kind || "";
  appServer.noticeKey = kind ? key : "";
  appServer.noticeVars = kind ? (vars || null) : null;
  if (!el) return;
  if (!kind) {
    el.textContent = "";
    el.classList.add("hidden");
    el.classList.remove("err");
    return;
  }
  el.textContent = t(key, vars);
  if (kind === "err") el.classList.add("err");
  else el.classList.remove("err");
  el.classList.remove("hidden");
}

// applyLang() calls this so a visible line follows the UI language.
function appServerRelang() {
  if (!appServer.notice || !appServer.noticeKey) return;
  appServerNotice(appServer.notice, appServer.noticeKey, appServer.noticeVars);
}

function appServerFatal(reason) {
  const err = new Error("app-server: " + reason);
  err.appServerFatal = reason;
  return err;
}

function appServerClose() {
  if (appServer.retryTimer) {
    clearTimeout(appServer.retryTimer);
    appServer.retryTimer = null;
  }
  appServerWatchdogStop();
  if (appServer.abort) {
    const a = appServer.abort;
    appServer.abort = null;
    try { a.abort(); } catch (e) {}
  }
}

// The persisted transcript is always complete, so one refresh repairs whatever
// the stream dropped. Used on resume and once when the stream gives up.
function appServerFullRefresh() {
  fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
    if (!state || typeof state !== "object") return;
    setStatus(state.status || "idle");
    updateContext(state.context_pct, state.retained_rounds, state.summary_text);
    // v4.0.0 QA (B1): if this page has no visible session yet, adopt the
    // server's active one so history/state resync can repair a missing turn.
    if (!currentSessionId && state.active_session_id) {
      currentSessionId = state.active_session_id;
      syncSessionPanels(currentSessionId);
      loadSessions();
      loadHistory(currentSessionId);
    }
  }).catch(function (e) { softFail("appServerRefresh", e); });
  // v4.0.2: a repair reload must not fade/slide the whole transcript, and
  // several frames asking for the same repair become ONE silent reload.
  if (currentSessionId) {
    if (typeof scheduleHistoryResync === "function") scheduleHistoryResync(120);
    else loadHistory(currentSessionId);
  }
}

function appServerDegrade(kind, key, vars) {
  if (appServer.state === "degraded") return;
  // A repeated probe that fails again must not re-fetch the transcript: that is
  // a visible flash every 30 s for a build that has no protocol stream at all.
  const wasLive = appServer.state === "live";
  appServer.state = "degraded";
  appServerEmit({ type: "stream_status", state: "degraded" });
  appServerClose();
  appServerNotice(kind, key, vars);
  if (wasLive) appServerFullRefresh();
  // The legacy path was never stopped, so it only needs re-arming if it is not
  // running (e.g. it gave up earlier).
  if (!sseSource && !sseReconnectTimer) connectEvents();
  // v3.0: degradation is a MODE, not a verdict. One cheap probe every 30 s is
  // the only way "the stream came back" is ever noticed without a reload.
  if (!appServer.retryTimer) {
    appServer.retryTimer = setTimeout(function () {
      appServer.retryTimer = null;
      if (appServer.state !== "live") appServerConnect();
    }, APP_SERVER_RECOVERY_MS);
  }
}

function appServerStart() {
  if (!appServerSupported()) {
    appServerDegrade("quiet", "evt.degraded");
    return;
  }
  appServerConnect();
}

function appServerConnect() {
  if (appServer.state === "live") return;
  appServerClose();
  appServer.state = "connecting";
  appServerEmit({ type: "stream_status", state: appServer.state });
  const resumeFrom = appServer.lastEventId;
  appServer.resumed = !!resumeFrom;
  appServer.abort = new AbortController();
  // SSE over GET. EventSource is not an option: this client needs the HTTP
  // status (404/405/501 = "this build has no protocol stream") and a real
  // abort, and the token has to ride in the query because the server
  // authenticates stream paths from `?token=`, never from a header.
  const qs = "?protocol_version=" + encodeURIComponent(APP_SERVER_PROTOCOL) +
    (API_TOKEN ? "&token=" + encodeURIComponent(API_TOKEN) : "");
  appServerWatchdogStart(APP_SERVER_HELLO_TIMEOUT_MS);
  fetch(apiUrl(APP_SERVER_PATH) + qs, {
    method: "GET",
    headers: { "Accept": "text/event-stream" },
    cache: "no-store",
    signal: appServer.abort.signal
  }).then(function (res) {
    if (res.status === 404 || res.status === 405 || res.status === 501) throw appServerFatal("unsupported");
    if (res.status === 401 || res.status === 403) throw appServerFatal("unauthorized");
    if (!res.ok) throw new Error("HTTP " + res.status);
    if (!res.body || typeof res.body.getReader !== "function") throw appServerFatal("unsupported");
    return appServerPump(res.body.getReader());
  }).catch(function (e) {
    appServerFailed(e);
  });
}

// A frame boundary is a blank line; a frame's payload is its `data:` lines
// joined with "\n". A `:`-prefixed line is a keep-alive comment: no message,
// but real proof of life, so it resets the silence watchdog like a frame does.
function appServerPump(reader) {
  const decoder = new TextDecoder("utf-8");
  let buffer = "";
  let payload = "";
  function step() {
    return reader.read().then(function (chunk) {
      if (!chunk || chunk.done) throw new Error("event stream closed");
      appServerWatchdogStart(APP_SERVER_SILENCE_TIMEOUT_MS);
      buffer += decoder.decode(chunk.value, { stream: true });
      let cut;
      while ((cut = buffer.indexOf("\n")) >= 0) {
        let line = buffer.slice(0, cut);
        buffer = buffer.slice(cut + 1);
        if (line.charAt(line.length - 1) === "\r") line = line.slice(0, -1);
        if (line === "") {
          if (payload) {
            const frame = payload;
            payload = "";
            appServerLine(frame);
          }
          continue;
        }
        if (line.charAt(0) === ":") continue;
        if (line.indexOf("data:") === 0) {
          const rest = line.slice(5);
          payload += (payload ? "\n" : "") + (rest.charAt(0) === " " ? rest.slice(1) : rest);
        }
      }
      return step();
    });
  }
  return step();
}

// One timer at a time, whichever phase we are in: waiting for `hello`, or
// waiting for the next byte of a live stream. Firing is never a silent no-op —
// it takes the same failure path as an HTTP error, so a half-open connection
// cannot leave the UI believing it is live.
function appServerWatchdogStop() {
  if (appServer.watchdog) {
    clearTimeout(appServer.watchdog);
    appServer.watchdog = null;
  }
}

function appServerWatchdogStart(ms) {
  appServerWatchdogStop();
  appServer.watchdog = setTimeout(function () {
    appServer.watchdog = null;
    appServerFailed(appServerFatal("stream-timeout"));
  }, ms);
}

function appServerLine(line) {
  let msg = null;
  try { msg = JSON.parse(line); } catch (e) { softFail("appServerLine", e); return; }
  try {
    appServerDispatch(msg);
  } catch (e2) {
    // One malformed event must never take the whole stream down.
    softFail("appServerDispatch", e2);
  }
}

function appServerFailed(err) {
  if (appServer.state === "degraded") return;
  const fatal = err && err.appServerFatal;
  appServerClose();
  if (fatal) {
    // Retrying a route/major/auth refusal could never succeed.
    appServerDegrade("quiet", "evt.degraded");
    return;
  }
  appServer.attempts += 1;
  if (appServer.attempts > APP_SERVER_MAX_ATTEMPTS) {
    // Bounded retries: past this the polling path IS the product, and the line
    // says so instead of a silent forever-loop.
    appServerDegrade("quiet", "evt.degraded");
    return;
  }
  appServer.state = "connecting";
  appServerEmit({ type: "stream_status", state: appServer.state });
  appServerNotice("quiet", "evt.reconnecting", { n: appServer.attempts });
  const delay = Math.min(30000, 1000 * Math.pow(2, appServer.attempts - 1));
  appServer.retryTimer = setTimeout(function () {
    appServer.retryTimer = null;
    appServerConnect();
  }, delay);
}

function appServerHandshake(msg) {
  const server = String(msg.protocol_version || "");
  const clientMajor = APP_SERVER_PROTOCOL.split(".")[0];
  const serverMajor = server.split(".")[0];
  if (!serverMajor || serverMajor !== clientMajor) {
    // An explicit, permanent error — and the polling path stays usable.
    appServerDegrade("err", "evt.versionMismatch", { client: APP_SERVER_PROTOCOL, detail: server || "?" });
    return;
  }
  appServer.state = "live";
  appServer.attempts = 0;
  // The handshake is proof of life; from here on the keep-alive comments are.
  appServerWatchdogStart(APP_SERVER_SILENCE_TIMEOUT_MS);
  appServerEmit({ type: "stream_status", state: "live" });
  appServerNotice("");
  // A resumed connection may have missed frames while it was down.
  if (appServer.resumed) {
    appServer.resumed = false;
    appServerFullRefresh();
  }
}

// The mapping table: each protocol event calls the renderer the legacy stream
// already used, with the legacy shape. Nothing is re-implemented here.
//
//   turn_started       -> handleAgentEvent({type:"status_changed", ...})   (ring, metrics, send/stop)
//   message_delta      -> handleAgentEvent({type:"assistant_delta"})       (appendAssistant + tok/s)
//   tool_call_started  -> handleAgentEvent({type:"tool_call_started"})     (renderToolCard/group row)
//   tool_call_finished -> handleAgentEvent({type:"tool_call_finished"})    (handleToolFinished + return line)
//   plan_updated       -> renderPlanStrip(items)                          (plan strip)
//   context_compacted  -> renderContextCompacted / addSystemLine           (compaction row)
//   error              -> handleAgentEvent({type:"error"})                 (system line + toast)
//   turn_finished      -> assistant_done + status_changed                  (flush + terminal state)
// The arguments of a call whose preview was cut: the head of the command
// (or the path) that really is in there. A truncated preview is no reason to
// print "{}" - or nothing at all - on the row.
function salvageToolArgs(preview) {
  const text = String(preview || "");
  const out = {};
  const unescape = (s) => s.replace(/\\\\/g, "\\").replace(/\\"/g, '"');
  const grab = (key) => {
    const re = new RegExp('"' + key + '"\\s*:\\s*"((?:[^"\\\\]|\\\\.)*)');
    const m = re.exec(text);
    return m ? unescape(m[1]) : "";
  };
  const command = grab("command");
  if (command) out.command = command;
  const cmd = grab("cmd");
  if (cmd && !out.command) out.command = cmd;
  const path = grab("path") || grab("file_path");
  if (path) out.path = path;
  const pattern = grab("pattern");
  if (pattern) out.pattern = pattern;
  if (!Object.keys(out).length) out.preview = text;
  return out;
}

const APP_SERVER_TRACKED_TURNS = 512;
const APP_SERVER_TRACKED_CALLS = 1024;
// v4.0.1: map the protocol's turn_finished reason to the status vocabulary
// GET /api/state uses. A broken turn's wire reason is "error", and the topbar
// pill must read failed — not cancelled as the old bridge mapping made it.
function appServerTurnStatus(reason) {
  const r = String(reason || "completed");
  if (r === "completed") return "completed";
  if (r === "cancelled" || r === "canceled") return "cancelled";
  return "failed";
}
// Drop the oldest keys of a plain map until it holds at most `max` entries.
// `keepKey` is never evicted (the entry this frame just wrote).
function appServerPruneMap(map, max, keepKey) {
  const keys = Object.keys(map);
  if (keys.length <= max) return;
  let drop = keys.length - max;
  for (let i = 0; i < keys.length && drop > 0; i += 1) {
    if (keys[i] === keepKey) continue;
    delete map[keys[i]];
    drop -= 1;
  }
}

// v4.0.0 QA (B1): a protocol frame can arrive before /api/chat's HTTP reply
// binds its task_id to the visible conversation (fast local models finish in a
// few ms). Instead of dropping those frames, buffer them per turn and replay
// once the mapping is known; also ask history + state to resync once so the UI
// can never be stuck on a missed turn.
const APP_SERVER_UNKNOWN_MAX_TURNS = 32;
const APP_SERVER_UNKNOWN_MAX_FRAMES = 256;
const APP_SERVER_ATTRIBUTABLE = ["turn_started", "message_delta", "tool_call_started",
  "tool_call_finished", "plan_updated", "context_compacted", "judge_fallback", "error", "turn_finished"];
const appServerUnknownFrames = {};
let appServerUnknownResyncTimer = null;
let appServerUnknownCleanupTimer = null;
let appServerUnknownLastResync = 0;
function appServerRememberUnknownFrame(turnId, msg) {
  let bucket = appServerUnknownFrames[turnId];
  if (!bucket) {
    const keys = Object.keys(appServerUnknownFrames);
    if (keys.length >= APP_SERVER_UNKNOWN_MAX_TURNS) {
      delete appServerUnknownFrames[keys[0]];
    }
    bucket = appServerUnknownFrames[turnId] = { at: Date.now(), frames: [] };
  }
  if (bucket.frames.length < APP_SERVER_UNKNOWN_MAX_FRAMES) bucket.frames.push(msg);
  if (!appServerUnknownResyncTimer && typeof setTimeout === "function" &&
      Date.now() - appServerUnknownLastResync > 1000) {
    appServerUnknownResyncTimer = setTimeout(function () {
      appServerUnknownResyncTimer = null;
      appServerUnknownLastResync = Date.now();
      try { appServerFullRefresh(); } catch (e) { softFail("appServerResync", e); }
      if (!appServerUnknownCleanupTimer && typeof setTimeout === "function") {
        appServerUnknownCleanupTimer = setTimeout(function () {
          appServerUnknownCleanupTimer = null;
          const now = Date.now();
          Object.keys(appServerUnknownFrames).forEach(function (tid) {
            if (taskSessionMap[tid] === undefined && now - appServerUnknownFrames[tid].at >= 4000) {
              delete appServerUnknownFrames[tid];
            }
          });
        }, 4000);
      }
    }, 0);
  }
}
function appServerReplayUnknownTurn(turnId) {
  if (!turnId) return;
  const bucket = appServerUnknownFrames[turnId];
  if (!bucket) return;
  delete appServerUnknownFrames[turnId];
  const owner = taskSessionMap[turnId];
  if (owner === undefined) return;
  if (owner !== (currentSessionId || "")) return; // belongs to another conversation
  for (let i = 0; i < bucket.frames.length; i += 1) {
    try { appServerDispatch(bucket.frames[i], true); }
    catch (e) { softFail("appServerReplayUnknownTurn", e); }
  }
}

function appServerDispatch(msg, replaying) {
  if (!msg || typeof msg !== "object") return;
  const type = String(msg.type || "");
  const turnId = String(msg.turn_id || "");
  const frameSession = msg.session_id ? String(msg.session_id) : "";
  const currentSession = currentSessionId || "";
  // v4.0.2: the stream is process-wide but every turn-scoped frame now names
  // the conversation that owns its turn. A Close worker's turn is NOT an
  // "unknown turn" of the visible chat: treating it as one used to buffer its
  // frames and force a full history reload every second (the Close twitch
  // while several dispatched tasks ran in parallel). Foreign frames are handed
  // to the rail listeners (they carry the live worker dots) and never touch the
  // visible transcript or its resync state.
  if (turnId && frameSession && frameSession !== currentSession) {
    if (appServerUnknownFrames[turnId]) delete appServerUnknownFrames[turnId];
    appServerEmit(msg);
    return;
  }
  // The frame names THIS conversation: bind the turn so it renders normally
  // instead of waiting to be recognised as an unknown turn.
  if (turnId && frameSession && frameSession === currentSession &&
      taskSessionMap[turnId] === undefined) {
    taskSessionMap[turnId] = frameSession;
    if (!replaying && appServerUnknownFrames[turnId]) appServerReplayUnknownTurn(turnId);
  }
  // The stream is process-wide, the transcript is per conversation. A frame
  // whose turn is already known to belong elsewhere must not paint here. An
  // unknown turn (a server that predates session-stamped frames) is buffered +
  // resynced below instead of silently dropped.
  if (turnId && !replaying && APP_SERVER_ATTRIBUTABLE.indexOf(type) !== -1 &&
      taskSessionMap[turnId] === undefined) {
    appServerRememberUnknownFrame(turnId, msg);
    return;
  }
  if (turnId && taskSessionMap[turnId] !== undefined &&
      taskSessionMap[turnId] !== currentSession) {
    appServerEmit(msg);
    return;
  }
  if (turnId && typeof msg.seq === "number" && msg.seq > 0) {
    const seen = appServer.seq[turnId] || 0;
    if (msg.seq <= seen) return; // already rendered: a resumed/replayed frame
    // v3.0.6 (I-15): a hole is repaired whenever it appears. v4.0.0 QA (B1):
    // also when the FIRST frame of a turn arrives out of order (seen === 0).
    if (msg.seq > seen + 1) {
      appServer.resumed = false;
      appServerFullRefresh();
    }
    appServer.seq[turnId] = msg.seq;
    appServer.lastEventId = turnId + ":" + msg.seq;
    appServerPruneMap(appServer.seq, APP_SERVER_TRACKED_TURNS, turnId);
  }
  // v1.7.1: rails see the protocol frame itself (before the legacy mapping), so
  // a replayed frame they already consumed never reaches them twice.
  appServerEmit(msg);
  switch (type) {
    // The transport names its handshake frame `hello`; `hello_ack` is the
    // in-process vocabulary. Accept both: rejecting one of them is exactly how
    // this client could connect and still never go live.
    case "hello":
    case "hello_ack":
      appServerHandshake(msg);
      break;
    // v3.0.6 (I-15): the transport tells us when a subscriber fell behind. The
    // frame was unknown here (no case, no default log), so the client kept
    // rendering a stream with a hole in it and never resynced. One history
    // reload is the authoritative repair, and it is what this frame asks for.
    case "lag":
      appServerFullRefresh();
      break;
    case "turn_started":
      // v3.0.6 (I-16): the synthesised legacy events now carry the turn id, so
      // the ownership guard can place them. Before this they arrived with no
      // task_id, the guard skipped them by design, and a turn this page never
      // started (another window's task, or one that began before a refresh)
      // painted its deltas and tool cards into whatever conversation was open.
      // The turn id travels with the event so taskSessionFor() can answer
      // honestly: a turn this page did not start has no mapping, and the guard
      // drops it instead of painting it here.
      handleAgentEvent({ type: "status_changed", status: "running", task_id: turnId || undefined });
      break;
    case "message_delta":
      handleAgentEvent({ type: "assistant_delta", text: String(msg.text || ""), task_id: turnId || undefined });
      break;
    case "tool_call_started": {
      const full = msg.args && msg.args.full ? String(msg.args.full) : "";
      const preview = msg.args && msg.args.preview ? String(msg.args.preview) : "";
      let args = {};
      // Whether the arguments arrived WHOLE. A row that counts a diff counts
      // the payload it really has: a truncated one has no counts to give.
      let argsComplete = false;
      if (full) {
        // The kernel sent the COMPLETE arguments (they fit in the protocol's
        // budget). The row is built from the same object the replayed row is
        // built from, so a live call and a replayed call read the same.
        try {
          args = JSON.parse(full);
          argsComplete = true;
        } catch (e) {
          args = salvageToolArgs(full);
        }
      } else if (preview) {
        // The protocol sends a bounded PREVIEW of the arguments (200 chars),
        // so a big call arrives as a truncated JSON prefix. When it cannot be
        // parsed, the command is still in there - salvaging it is the
        // difference between a row that says "Ran cargo test" and one that
        // says "Ran" with nothing after it.
        try {
          args = JSON.parse(preview);
          argsComplete = !msg.args.truncated;
        } catch (e) {
          args = salvageToolArgs(preview);
        }
      }
      if (msg.call_id) {
        appServer.callNames[msg.call_id] = String(msg.name || "tool");
        appServerPruneMap(appServer.callNames, APP_SERVER_TRACKED_CALLS, msg.call_id);
      }
      handleAgentEvent({
        type: "tool_call_started",
        tool_call_id: msg.call_id,
        name: msg.name || "tool",
        args: args,
        args_complete: argsComplete,
        task_id: turnId || undefined
      });
      break;
    }
    case "tool_call_finished":
      handleAgentEvent({
        type: "tool_call_finished",
        tool_call_id: msg.call_id,
        name: appServer.callNames[msg.call_id] || "",
        status: msg.ok ? "ok" : "error",
        duration_ms: msg.duration_ms || 0,
        exit_code: msg.exit_code,
        // The outcome text: the error message when the call failed, otherwise
        // what it produced. The row shows the reason on its OWN line, so the
        // text has to travel with the outcome.
        output: msg.result != null ? String(msg.result) : "",
        error: msg.ok ? null : (msg.result != null ? String(msg.result) : null),
        task_id: turnId || undefined
      });
      break;
    case "plan_updated":
      // PlanItem's {title, status} is exactly what the strip reads, so the
      // snapshot goes straight in — no translation layer.
      renderPlanStrip(msg.items || []);
      break;
    case "context_compacted":
      if (msg.kept != null || msg.summarized != null || msg.dropped != null) {
        handleTurnUxEvent({
          type: "context_compacted",
          kept: msg.kept,
          summarized: msg.summarized,
          dropped: msg.dropped,
          reason: msg.reason
        });
      } else {
        // The protocol carries token counts, not per-message counts: the row
        // renderer would refuse an event with neither, so the counts become one
        // quiet system line instead of a silent drop.
        if (typeof ctxPressureHide === "function") ctxPressureHide();
        addSystemLine(t("evt.compacted", {
          before: msg.tokens_before || 0,
          after: msg.tokens_after || 0,
          level: String(msg.level || "")
        }));
      }
      break;
    // v3.0.6: the judge model missed its deadline and the deterministic table
    // decided. One quiet line, so a fallback never looks like a model
    // judgement — the whole point of the change is that the two are
    // distinguishable in the UI.
    case "judge_fallback":
      addSystemLine("· " + t("evt.judgeFallback", {
        ms: msg.timeout_ms != null ? msg.timeout_ms : 0,
        decision: String(msg.decision || ""),
        category: String(msg.category || "")
      }));
      break;
    case "error":
      if (msg.code === "incompatible_protocol_version") {
        appServerDegrade("err", "evt.versionMismatch", { client: APP_SERVER_PROTOCOL, detail: msg.message || "?" });
        break;
      }
      handleAgentEvent({ type: "error", message: msg.message || "agent error", task_id: turnId || undefined });
      break;
    case "turn_finished": {
      // assistant_done is what flushes the last markdown frame and folds the
      // thinking line; the protocol has no such event, so the turn end plays it.
      handleAgentEvent({ type: "assistant_done", task_id: turnId || undefined });
      handleAgentEvent({
        type: "status_changed",
        status: appServerTurnStatus(msg.reason),
        task_id: turnId || undefined
      });
      break;
    }
    case "narration":
      // v5.0: AgentEvent::Narration arrives as {type, task_id, call_id, text}.
      handleAgentEvent({
        type: "narration",
        task_id: msg.task_id || turnId || undefined,
        call_id: msg.call_id != null ? String(msg.call_id) : "",
        text: String(msg.text || "")
      });
      break;
    default:
      if (typeof CloseActivity !== "undefined" && CloseActivity.onUnmappedFrame) CloseActivity.onUnmappedFrame(msg);
      break;
  }
}

// --- SSE ---
let sseRetryMs = 1000; // exponential backoff: 1s -> 2s -> 4s -> 8s -> cap 30s
let sseRetryCount = 0;
let sseToastShown = false;
// v1.0.60: track the single live EventSource + the pending reconnect timer so a
// repeated onerror / double connect can never leave two streams running.
let sseSource = null;
let sseReconnectTimer = null;
// v4.0.0 QA (F4): tear the stream down cleanly when the page unloads, instead
// of letting the browser abort it and firing a reconnect warning mid-navigation.
window.addEventListener("pagehide", function () {
  __closeUnloading = true;
  if (sseReconnectTimer) { clearTimeout(sseReconnectTimer); sseReconnectTimer = null; }
  if (sseSource) { try { sseSource.close(); } catch (e) {} sseSource = null; }
});
function connectEvents() {
  if (sseReconnectTimer) {
    clearTimeout(sseReconnectTimer);
    sseReconnectTimer = null;
  }
  // At most one live EventSource: close any previous one before opening a new.
  if (sseSource) {
    try { sseSource.close(); } catch (e) {}
    sseSource = null;
  }
  const es = apiEventSource("/events");
  sseSource = es;
  es.onopen = function () {
    // v1.0.81: the event stream is the canonical "backend is alive" signal,
    // so a recovered connection clears the link chip immediately instead of
    // waiting out its 20 s timer.
    noteLinkOk();
    serverOffline = false;
    sseRetryMs = 1000;
    sseRetryCount = 0;
    sseToastShown = false;
    updateSendBtn();
    // v5.3.1: a reconnect may have missed Cruise events; re-read the mode.
    if (window.CruiseMode && typeof window.CruiseMode.refresh === "function") {
      try { window.CruiseMode.refresh(); } catch (e) {}
    }
    // Clear any stale "reconnecting" error toast the moment we are back.
    if (toastEl && toastEl.classList.contains("err")) {
      toastEl.classList.add("hidden");
    }
    // P27 fix: a reconnect may have missed events; resync status + active
    // session so the UI and backend can't drift apart.
    fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
      setStatus(state.status || "idle");
      updateContext(state.context_pct, state.retained_rounds, state.summary_text);
      if (!currentSessionId && state.active_session_id) {
        currentSessionId = state.active_session_id;
        syncSessionPanels(currentSessionId);
        if (window.CruiseMode && typeof window.CruiseMode.setSession === "function") {
          try { window.CruiseMode.setSession(currentSessionId); } catch (e) {}
        }
        loadSessions();
        loadHistory(currentSessionId);
      } else if (currentSessionId && (state.status === "completed" || state.status === "failed" || state.status === "error" || state.status === "cancelled" || state.status === "idle")) {
        // P-fix (dropped characters): SSE events can be dropped when the broadcast
        // channel is near capacity (slow renderer / reconnect window). The
        // persisted history in SQLite is always complete — reload it so any
        // missing deltas are restored instead of leaving holes in the bubble.
        loadHistory(currentSessionId);
      }
    }).catch(function (e) { softFail("connectEvents", e); });
  };
  es.onerror = function () {
    // v4.0.0 QA (F4): a reload/navigation closes the stream just before the
    // page goes away; that is not a disconnect worth warning about or retrying.
    if (typeof __closeUnloading !== "undefined" && __closeUnloading) {
      try { es.close(); } catch (e) {}
      if (sseSource === es) sseSource = null;
      return;
    }
    // Routine reconnect attempts are diagnostics, not warnings: the user-facing
    // signal is the link chip + toast below, and a real failure stays visible
    // there and in /api/client-log. debug keeps the console clean during normal
    // sleep/wake and tab switches without hiding the event.
    if (window.console && console.debug) console.debug("SSE disconnected, retrying in " + sseRetryMs + "ms...");
    serverOffline = true;
    // The ONLY thing that may paint the connection chip.
    noteLinkTrouble();
    sseRetryCount++;
    // Stop EventSource's built-in auto-retry and close this source exactly once.
    try { es.close(); } catch (e) {}
    if (sseSource === es) sseSource = null;
    // Show a lightweight, auto-dismissing notice once (not a permanent error).
    if (!sseToastShown) {
      sseToastShown = true;
      showToast(t("sse.reconnecting"), 6000, true);
    }
    // Exponential backoff with a cap — schedule exactly ONE reconnect.
    if (!sseReconnectTimer) {
      const delay = sseRetryMs;
      sseReconnectTimer = setTimeout(function () {
        sseReconnectTimer = null;
        connectEvents();
      }, delay);
    }
    sseRetryMs = Math.min(30000, sseRetryMs * 2);
  };
  es.onmessage = function (event) {
    let data;
    try { data = JSON.parse(event.data); } catch (e) { return; }
    // While the app-server stream owns the turn, the legacy copy of the same
    // event must not render twice (a doubled delta would repeat every
    // character). Everything the protocol does NOT model still flows through.
    if (appServer.state === "live" && data && APP_SERVER_OWNED_LEGACY.indexOf(data.type) !== -1) return;
    handleAgentEvent(data);
  };
}

// v3.0: the chips and the rails used to change only on their own 2 s tick,
// which is what "half a beat late" looked like on screen. An event that
// changes them now schedules one refresh 250 ms later; the tick stays as the
// safety net for anything the stream does not model.
// v3.0.6 (I-14): the wire name is `sub_agent_report` — serde's rename_all
// inserts an underscore at every word boundary, so "SubAgentReport" serializes
// to sub_agent_report. The frontend used to listen for "subagent_report", which
// no backend ever sends: the report card, the rail refresh and the workbench
// subscription were all dead code that failed silently.
const RAIL_REFRESH_EVENTS = ["tool_call_started", "tool_call_finished", "sub_agent_report",
  "status_changed", "turn_outcome", "plan_generated", "bg_job_finished", "cancelled", "error"];
let railRefreshTimer = 0;

function railRefreshSoon() {
  if (railRefreshTimer) return;
  railRefreshTimer = setTimeout(function () {
    railRefreshTimer = 0;
    try { pollSubAgents(); } catch (e) { softFail("railRefresh", e); }
    try { pollJobs(); } catch (e) { softFail("railRefresh", e); }
    try { pollRunningSessions(); } catch (e) { softFail("railRefresh", e); }
  }, 250);
}

function handleAgentEvent(event, fromHistoryReplay) {
  // v1.7.1: the Close rail's running dot reads the same call frames. When the
  // app-server stream owns the turn these legacy copies are already suppressed
  // above, so a call is never counted twice; a replay must not light a dot.
  // v4.0.2: it runs BEFORE the transcript ownership guard because a dispatched
  // worker's call frames carry their own session id, and the rail uses them to
  // attribute the dot to the right task row even in polling mode.
  if (!fromHistoryReplay && window.CloseRail && typeof window.CloseRail.onStreamEvent === "function") {
    try { window.CloseRail.onStreamEvent(event); } catch (e) {}
  }
  // v5.3.1: Cruise Mode. The backend owns the mode (it is stored on the
  // conversation and decided at every round boundary), so the button beside
  // Send only mirrors what the backend reports.
  if (window.CruiseMode && typeof window.CruiseMode.onEvent === "function") {
    try { window.CruiseMode.onEvent(event); } catch (e) {}
  }
  // P27: streamed content from a task that belongs to another session must not
  // render into the currently visible timeline. Status/cancel/global events are
  // always applied.
  const sessionScoped = [
    "assistant_delta", "assistant_done", "turn_stats", "plan_generated", "plan_step_done",
    "tool_call_started", "tool_call_preparing", "tool_call_progress", "tool_call_finished", "tool_file_changes",
    "reflection", "ask_requested", "sub_agent_report", "plan_complete",
    "blocked", "audit_summary", "status_changed", "cancelled", "error", "stream_reset",
    "stuck", "model_retry_attempt", "model_retry_succeeded", "steer_queued", "self_evolve_hint",
    "process_hanging", "process_resolved", "resync_needed",
    // v1.1.0 (I): the turn-UX events are about the visible transcript, so a
    // task_id (when one is present) must match this view like any other.
    "context_pressure", "context_compacted", "turn_outcome", "judge_fallback",
    // v1.1.22: the advisor chip belongs to the turn that was reviewed.
    "advisor_consulted",
    // v3.0.6 (I-37): and so does its SKIPPED sibling, which was leaking the
    // another conversation: "advisor did not take part" leaking in here.
    "advisor_skipped",
  ].indexOf(event.type) !== -1;
  if (sessionScoped && event.task_id) {
    const owner = taskSessionFor(event);
    // Unknown ownership is not evidence that the event belongs to this view.
    // Drop it; the next history resync remains the authoritative recovery path.
    if (!owner || owner !== currentSessionId) return;
  }
  // v3.0: refresh the rails off the event, not off their own timer.
  // v4.0.2: only for events that belong to this view — a child Close worker's
  // tool frames used to schedule three polls every 250 ms while it ran.
  if (!fromHistoryReplay && RAIL_REFRESH_EVENTS.indexOf(event.type) !== -1) railRefreshSoon();
  if (!fromHistoryReplay) bufferHistoryToolEvent(event);
  // v3.2 (agent loop parity): live loop phase / queue / retry chip (own file).
  if (!fromHistoryReplay && window.LoopStatus && typeof window.LoopStatus.onStreamEvent === "function") {
    try { window.LoopStatus.onStreamEvent(event); } catch (e) {}
  }
  // v5.0: activity block live state, auto-fold and narration (activity.js).
  if (!fromHistoryReplay && typeof CloseActivity !== "undefined" && CloseActivity.onEvent) {
    try { CloseActivity.onEvent(event); } catch (eAct) { softFail("CloseActivity", eAct); }
  }
  switch (event.type) {
    case "resync_needed":
      // P-fix: missed SSE deltas — reload persisted history to recover any
      // dropped text instead of leaving holes in the bubbles.
      // v4.0.2: scoped when the event names a session, coalesced and silent so
      // a burst of background events never flashes the transcript.
      if (event.session_id && event.session_id !== (currentSessionId || "")) break;
      if (currentSessionId) {
        if (typeof scheduleHistoryResync === "function") scheduleHistoryResync();
        else loadHistory(currentSessionId);
      }
      if (window.CloseRail && typeof window.CloseRail.refreshSoon === "function") window.CloseRail.refreshSoon();
      break;
    case "session_resync_needed":
      // v4.0.2: one conversation gained a history row out of band (a finished
      // Close worker folded a card into its orchestrator). Only that
      // conversation reloads; every other open chat stays untouched.
      if (!event.session_id || event.session_id !== (currentSessionId || "")) break;
      if (typeof scheduleHistoryResync === "function") scheduleHistoryResync();
      else if (currentSessionId) loadHistory(currentSessionId);
      if (window.CloseRail && typeof window.CloseRail.refreshSoon === "function") {
        try { window.CloseRail.refreshSoon(); } catch (e) {}
      }
      break;
    case "close_state_changed":
      // v4.0.2: the Close item changed outside a turn (a worker needs you, a
      // review started/finished, the brief grew). Refresh the rail for the
      // owning conversation only; no transcript reload is needed.
      if (window.CloseRail && typeof window.CloseRail.refreshSoon === "function" &&
          (!event.session_id || event.session_id === (currentSessionId || ""))) {
        try { window.CloseRail.refreshSoon(); } catch (e) {}
      }
      break;
    case "status_changed":
      // v4.0.0 QA (B1): remember the turn's terminal state so a late /api/chat
      // response cannot overwrite a fast-completed turn back to "running".
      if (event.task_id && typeof noteTaskTerminalState === "function") {
        noteTaskTerminalState(event.task_id, event.status);
      }
      // v1.3.2: status belongs to ONE turn. A turn in another conversation must
      // not flip THIS conversation's send/stop button — that is why switching
      // to a new chat while another one ran left the button stuck on Stop.
      const _stOwner = taskSessionFor(event);
      if (_stOwner && _stOwner !== currentSessionId) break;
      if (event.status === "running") metricsMarkTurnStart();
      setStatus(event.status);
      if (event.status === "running") {
        // v1.1.0 (I): a fresh turn re-arms the once-per-turn pressure hint, so
        // a stale warn from the previous turn cannot silence this one.
        ctxPressureResetTurn();
        // Only the task belonging to the visible session may open the window:
        // side events (`status_changed` is not session-scoped) must not reset
        // the figure the user is reading.
        const owner = taskSessionFor(event);
        if (!owner || owner === currentSessionId) tokRateTurnBegin(event.task_id || "");
        if (!owner || owner === currentSessionId) metricsMarkTurnStart();
        // v1.3.1: the live tick starts with the TURN, not with the first text
        // delta — a turn that begins with reasoning or a tool call must still
        // show a moving number instead of a blank strip.
        metricsTickStart();
      }
      if (event.status === "completed" || event.status === "failed" || event.status === "error" || event.status === "cancelled") {
        if (event.status === "completed") playSound("done");
        // v1.0.73: an aborted turn has no completion_tokens — drop the figure.
        if (event.status !== "completed") tokRateReset();
        // v1.0.132: no skeleton may survive the turn that owned it.
        clearPreparingSkeletons();
        // v1.0.107: surface what the turn produced, with an open entry point.
        if (window.CloseWorkspace) window.CloseWorkspace.flushDeliverables();
        // TodoPanel: the turn ended. v3.0.5 (B-14): this STOPS the automatic
        // update of ITS conversation's list — it does NOT hide the panel. The
        // FAB is resident and only the user's switch (Settings -> General)
        // takes it away; the badge keeps the number of open items.
        const todoOwner = todoSessionFor(event);
        if (window.TodoPanel && todoOwner) window.TodoPanel.endTask(todoOwner);
        if (event.status === "completed") {
          fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
            updateContext(state.context_pct, state.retained_rounds, state.summary_text);
          }).catch(function (e) { softFail("handleAgentEvent", e); });
        }
      }
      break;
    case "assistant_delta":
      // v1.0.69: the model is speaking — the model chip shows its ring.
      modelStatusStart();
      metricsTickStart();
      metricsFirstToken();
      const _prevBubble = currentAssistantBubble;
      appendAssistant(event.text);
      // v1.0.73: live tokens/second next to the ring and the model name.
      tokRateStart(event.task_id || "");
      tokRateEnsureBubble(currentAssistantBubble);
      tokRateAccount(event.text);
      break;
    case "turn_stats":
      // v1.0.73: provider-reported completion_tokens for the turn; replaces
      // the live estimate with an exact count (the measured window is kept,
      // so the rate stays a true generation speed).
      tokRateFinalize(event.completion_tokens, event.generation_ms, event.task_id || "");
      turnMetricsSet(event);
      break;
    case "advisor_consulted":
      // v1.1.22: the second model reviewed this turn. Rendered on the same
      // event channel as everything else, so a dropped frame cannot invent one.
      renderAdvisorChip(event);
      break;
    case "advisor_skipped":
      // v3.0.5 (B-16): the advisor pointed at the worker's own model, so the
      // review was skipped. The user is told, in the transcript, where it
      // happened - never a silent fake self-review.
      renderAdvisorSkipped(event);
      break;
    case "assistant_done":
      // v1.0.132: a skeleton that was never claimed is a call that never
      // materialised — it must not outlive the turn.
      clearPreparingSkeletons();
      // v1.1.6 fix (review BLOCK, finalGap): decide "did the reader scroll away"
      // from the state BEFORE the final render. appendAssistantFlush() re-renders
      // the whole bubble and only SCHEDULES the follower (one rAF), so a
      // nearBottom() measured right after it compares the NEW geometry with the
      // OLD scrollTop. A flush that releases the last pending batch (or simply a
      // large final delta) therefore looked exactly like a reader who had
      // scrolled up, and the view detached permanently — measured: a 2520-char
      // final batch left the transcript 1067px off the bottom with
      // autoScroll=false, and 4/10 real turns ended 272-294px off.
      // A reader who really scrolled away already has autoScroll=false (the
      // upward gesture sets it), so that case is still handled below.
      var wasFollowing = autoScroll;
      appendAssistantFlush();
      if (!wasFollowing && !nearBottom()) {
        autoScroll = false;
        streamFollowStop();
      }
      settleStreamCaret(currentAssistantBubble);
      tokRateFinish();
      // v1.0.102: a reasoning-only turn (no visible text) must still collapse
      // its thinking line into the expandable "thought for Ns" form.
      collapseThinkingLine();
      currentAssistantBubble = null;
      thinkingStart = 0;
      collapsePlanCard();
      // v2.0: this turn's plan strip is finished history; the next turn builds
      // its own instead of rewriting this one. v2.2: the key and the sequence
      // move with it, so a strip replayed from history is never overwritten by
      // the next live plan.
      planStripEl = null;
      planStripKey = "";
      planStripSeq += 1;
      stopTaskEstimation();
      // v1.0.69: the model finished speaking — the ring becomes a check mark.
      metricsTickStop();
      modelStatusDone();
      break;
    case "plan_generated": {
      const planOwner = todoSessionFor(event);
      // The in-message plan card belongs to the visible transcript: another
      // conversation's plan must not open it. Its steps are still recorded in
      // that conversation's todo store, ready for when the user switches back.
      if (lastTaskInput && planOwner === currentSessionId) showPlanCard(currentMode());
      // TodoPanel: when there is no todo_write, show the plan steps as todos.
      if (window.TodoPanel && planOwner && lastPlanText) window.TodoPanel.setPlanSteps(planOwner, lastPlanText);
      break;
    }
    case "plan_step_done":
      markPlanStepDone(event.step);
      // The floating panel's plan-mode items advance with the plan (the old
      // back-to-back markRunning+markDone made the running animation invisible).
      const stepOwner = todoSessionFor(event);
      if (window.TodoPanel && stepOwner) window.TodoPanel.markDone(stepOwner, event.step);
      break;
    case "tool_call_started":
      // v1.0.2: the model can interrupt its own prose with a tool call. The
      // current bubble may hold a HALF-RENDERED markdown frame (e.g. trailing
      // blank line / open fence) that, if frozen, looks like a "text pillar".
      // Flush it with the full accumulated text so the final render is clean.
      appendAssistantFlush();
      settleStreamCaret(currentAssistantBubble);
      // v1.0.102: think → tool with no prose in between used to leave the
      // thinking line un-collapsed and un-clickable forever.
      collapseThinkingLine();
      currentAssistantBubble = null;
      thinkingStart = 0;
      // v1.0.75: name + arguments are generated tokens; this also closes the
      // generation window so tool execution never dilutes the figure.
      tokRateAccountToolCall(event.tool_call_id, event.name, event.args);
      renderToolCard(event, true);
      if (window.CloseWorkspace) window.CloseWorkspace.mirrorTool(event, "start");
      if (event.name === "spawn_agent") {
        trackSubAgentStart(event.tool_call_id, event.args);
      }
        // TodoPanel: when the model creates/updates the list via todo_write, push the todos to the panel.
      const todoListOwner = todoSessionFor(event);
      if (event.name === "todo_write" && event.args && Array.isArray(event.args.items)) {
        // v2.0: the transcript gets one quiet line saying how far the plan got.
        // It does NOT depend on the TodoPanel being present.
        if (todoListOwner === currentSessionId) {
          // Anchored at the TOP of this tool run: the strip reads before the
          // cards it summarises, and it cannot split the group in two.
          renderPlanStrip(event.args.items, { anchor: planAnchorForCard(toolCardEl(event.tool_call_id), messageListEl) });
        }
        if (window.TodoPanel && todoListOwner) {
          window.TodoPanel.setTodos(todoListOwner, event.args.items);
          // Keep the in-message plan card's step lights in sync — but only when
          // this event belongs to the conversation on screen.
          if (todoListOwner === currentSessionId) syncPlanLightsFromTodos(event.args.items);
        }
      }
      break;
    case "tool_call_preparing":
      handleToolPreparing(event);
      break;
    case "tool_call_progress":
      handleToolProgress(event);
      break;
    case "approval_requested":
      handleApprovalRequested(event);
      break;
    case "tool_call_finished":
      handleToolFinished(event);
      if (window.CloseWorkspace) window.CloseWorkspace.mirrorTool(event, "finish");
      if (event.name === "spawn_agent") {
        trackSubAgentFinish(event.tool_call_id, event.output);
      }
      // v3.0.6 (plan ledger): the finished call carries the plan the ledger
      // ACCEPTED, so it corrects the list the start event put on screen.
      if (typeof syncTodoPanelFromTool === "function") syncTodoPanelFromTool(event);
      break;
    case "tool_file_changes":
      handleToolFileChanges(event);
      break;
    case "workspace_request":
      // v1.0.109: the agent is driving the embedded workspace. Since 1.0.109-B
      // this event is only a WAKE-UP: the request is parked server-side and the
      // panel claims it on its own channel (claim + ack), so a dropped frame —
      // or two windows — can never execute the same action twice.
      if (window.CloseWorkspace) window.CloseWorkspace.wake();
      break;
    case "narration":
      // v5.0: model's own note for an otherwise unmapped action. Idempotent by
      // call_id/text; CloseActivity.onEvent already rendered it above.
      if (typeof CloseActivity !== "undefined" && CloseActivity.renderNarration) CloseActivity.renderNarration(event);
      break;
    case "reflection":
      // v1.3.3: reasoning is model output; the first reasoning token is TTFT.
      metricsFirstToken();
      // Reasoning deltas are the model generating too — the ring must be lit
      // while it thinks, otherwise a long chain-of-thought looks like a hang.
      modelStatusStart();
      // v1.0.75: thinking is model output — it belongs in the numerator.
      tokRateAccount(event.text);
      handleReflection(event);
      break;
    case "ask_requested":
      showAskCard(event);
      playSound("ask");
      break;
    case "sub_agent_report":
      renderSubAgentReport(event);
      trackSubAgentReport(event.report_path, event.title);
      break;
    case "process_hanging":
      showHangingChip(event);
      break;
    case "process_resolved":
      hideHangingChip();
      break;
    case "plan_complete":
      renderPlanComplete(event);
      break;
    case "stuck":
      showStuck(event);
      break;
    case "model_retry_attempt":
      showModelRetry(event);
      break;
    case "model_retry_succeeded":
      hideModelRetry();
      break;
    case "stream_reset":
      // v1.0.2: a model stream was interrupted and will restart/degrade —
      // clear the current in-flight assistant bubble so no partial/duplicate
      // text lingers before the restarted reply streams in.
      resetAssistantBubble();
      // v1.0.132: a discarded attempt also discards its skeletons.
      clearPreparingSkeletons();
      break;
    case "audit_summary":
      renderAudit(event);
      break;
    case "blocked":
      handleBlocked(event);
      break;
    case "allowlist_changed":
      if (!settingsDrawer.classList.contains("hidden")) {
        fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
          renderAllowlist(s.allowlist || []);
        }).catch(function (e) { softFail("handleAgentEvent#2", e); });
      }
      break;
    case "session_title_changed":
      loadSessions();
      break;
    // v3.0 P2: the model opened a fresh context window. The new conversation
    // already exists and carries the handoff as its first message; switch to it
    // so the user watches the work continue in the clean window.
    case "new_context_window":
      loadSessions();
      if (event.session_id) {
        selectSession(event.session_id);
        showToast(t("context.switched", { title: event.title || "" }));
      }
      break;
    case "session_category_changed":
      loadSessions();
      break;
    // v3.2: present tool declared final deliverables — rendered by the
    // dedicated tool-parity.js module (keeps this file under 4000 lines).
    case "deliverables_presented":
      if (window.CloseParity && window.CloseParity.onEvent) {
        window.CloseParity.onEvent(event);
      }
      break;
    case "evolve_log":
      appendEvolveLog(event.status, event.message);
      break;
    // v3.0 R9-H3-2: the app cleaned its own data directory and says what it
    // removed. A silent cleanup looks exactly like data loss, so it gets a
    // line in the transcript (and the same sentence in the log).
    case "maintenance":
      addSystemLine("· " + (event.message || ""));
      break;
    case "self_evolve_hint":
      // P-31: no longer used — the model autonomously persists reusable tools
      // via self_evolve(persist=true); no user prompt with a dead button.
      break;
    case "cancelled":
      clearPreparingSkeletons();
      // v1.0.133: a stopped turn still gets ONE final markdown pass, so the last
      // half-open block does not stay as raw text until a reload.
      appendAssistantFlush();
      collapseThinkingLine();
      addSystemLine("[cancelled]");
      stopTaskEstimation();
      break;
    case "error":
      // P14 task 4: streamed text stays; append error as a separate line.
      clearPreparingSkeletons();
      appendAssistantFlush();
      collapseThinkingLine();
      currentAssistantBubble = null;
      addSystemLine("✗ " + (event.message || "agent error"));
      showError(event.message || "agent error");
      playSound("error");
      // v3.0.6: "agent_busy" means a turn IS running — forcing the composer to
      // "idle" here turned the Stop button into Send during a live turn, which
      // is how a user ends up unable to stop at all. Ask the server instead of
      // asserting the opposite of what it just said.
      if (event.message === "agent_busy") {
        probeLiveTurn().then(function (status) { setStatus(status || "idle"); });
      }
      stopTaskEstimation();
      // v1.0.69: the turn ended in failure — drop the model indicator
      // instead of letting it sit spinning forever.
      modelStatusReset();
      break;
    case "steer_queued":
      // P25 task 4: the message was queued as a steer while the agent ran.
      markSteerQueued();
      break;
    // v1.1.0 (I): the three turn-UX events. One entry point, because each one
    // renders outside the transcript flow (a strip above the composer, a sys-
    // tem row, a badge) and none of them may interrupt a streaming message.
    case "context_pressure":
    case "context_compacted":
    case "turn_outcome":
      handleTurnUxEvent(event);
      // v3.0 P5: a finished turn is when the deliverables index changes. Without
      // this the chip only refreshed on undo or an audit summary, so a turn that
      // wrote files left the top bar showing the previous count.
      refreshChanges();
      break;
    default:
      // v5.0: unknown event types are logged once per type, never silently lost
      // and never painted into the transcript.
      if (typeof CloseActivity !== "undefined" && CloseActivity.onUnmappedFrame) CloseActivity.onUnmappedFrame(event);
      break;
  }
}

// --- state init ---
/// Show the context window that is actually in effect.
///
/// v3.0.6 (I-37): the body was EMPTY — it fetched /api/settings and discarded
/// the answer, so the "effective context window" line never changed and every
/// call was a wasted round trip. The capability sentence (when the server sent
/// one) is the same sentence the settings pane shows.
function loadContextWindow() {
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
    var line = document.getElementById("set-context-effective");
    if (!line || !s) return;
    var window = s.context_window && s.context_window > 0 ? s.context_window : 0;
    var text = window
      ? t("set.contextWindow.effectiveValue", { n: window })
      : t("set.contextWindow.unknown", "Effective: — (not measured)");
    if (s.capability && s.capability.summary) text += " · " + s.capability.summary;
    line.textContent = text;
  }).catch(function (e) { softFail("loadContextWindow", e); });
}

function initState() {
  fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
    setStatus(state.status || "idle");
    if (state.mode) setMode(state.mode);
    if (state.current_task_id) lastTaskId = state.current_task_id;
    if (state.error) showError(state.error);
    updateContext(state.context_pct, state.retained_rounds, state.summary_text);
    // P27 fix: adopt the backend's active session so the drawer highlight and
    // history match reality right after boot / reconnect.
    if (!currentSessionId && state.active_session_id) {
      currentSessionId = state.active_session_id;
      syncSessionPanels(currentSessionId);
      const s = findSession(currentSessionId);
      if (s) chatTitleEl.textContent = s.title;
      loadHistory(currentSessionId);
    }
  }).catch(function (err) {
    console.warn("state init failed", err);
  });
}

// --- wizard ---
// v3.1.1 (G04): the first-run wizard lives in wizard.js (three steps,
// local discovery, connection test, workspace + safe defaults).
// ===== v1.0.113 — usage dashboard ========================================
function fmtTokens(n) {
  n = Number(n) || 0;
  if (n >= 1e9) return (n / 1e9).toFixed(2) + "B";
  if (n >= 1e6) return (n / 1e6).toFixed(2) + "M";
  if (n >= 1e3) return (n / 1e3).toFixed(1) + "K";
  return String(Math.round(n));
}
function fmtCount(n) {
  n = Number(n) || 0;
  return n >= 1000 ? (n / 1000).toFixed(1) + "K" : String(n);
}
function usageBucket(el, sub, b) {
  if (el) el.textContent = fmtTokens(b && b.total_tokens);
  if (sub) sub.textContent = t("usage.bucketSub", {
    p: fmtTokens(b && b.prompt_tokens),
    c: fmtTokens(b && b.completion_tokens),
    n: fmtCount(b && b.turns),
  });
}
function loadUsage() {
  // v1.5.0: the chart is a ROLLING 7-day window. Older bars are not shown at
  // all; the today / last-7-days / all-time cards keep their own totals.
  fetch(apiUrl("/api/usage?days=7")).then(function (r) { return r.json(); }).then(function (d) {
    if (!d || d.ok !== true) return;
    usageBucket(usageToday, usageTodaySub, d.today);
    usageBucket(usageWeek, usageWeekSub, d.week);
    usageBucket(usageAll, usageAllSub, d.all);
    if (usageChart) {
      usageChart.innerHTML = "";
      const byDate = {};
      (d.daily || []).forEach(function (x) { byDate[x.date] = x; });
      const slots = [];
      const now = new Date();
      for (let i = 6; i >= 0; i -= 1) {
        const dt = new Date(now.getFullYear(), now.getMonth(), now.getDate() - i);
        const key = dt.getFullYear() + "-" + String(dt.getMonth() + 1).padStart(2, "0") + "-" + String(dt.getDate()).padStart(2, "0");
        slots.push(byDate[key] || { date: key, total_tokens: 0, turns: 0 });
      }
      const max = slots.reduce(function (m, x) { return Math.max(m, x.total_tokens || 0); }, 1);
      slots.forEach(function (day) {
        const bar = document.createElement("div");
        bar.className = "usage-bar";
        const h = Math.max(3, Math.round(((day.total_tokens || 0) / max) * 92));
        bar.style.height = h + "px";
        bar.title = day.date + " · " + fmtTokens(day.total_tokens) + " tokens (in+out) · " + fmtCount(day.turns) + " turns";
        usageChart.appendChild(bar);
      });
    }
    if (usageModels) {
      usageModels.innerHTML = "";
      const models = d.models || [];
      const max = models.reduce(function (m, x) { return Math.max(m, x.total_tokens || 0); }, 1);
      if (!models.length) {
        const empty = document.createElement("div");
        empty.className = "popover-empty";
        empty.textContent = t("usage.empty");
        usageModels.appendChild(empty);
      }
      models.forEach(function (m) {
        const row = document.createElement("div");
        row.className = "usage-model-row";
        const name = document.createElement("div");
        name.className = "um-name";
        name.textContent = m.model || "(unknown)";
        name.title = (m.wire_api || "") + " · " + fmtCount(m.turns) + " turns";
        const bar = document.createElement("div");
        bar.className = "um-bar";
        const fill = document.createElement("span");
        fill.style.width = Math.max(2, Math.round(((m.total_tokens || 0) / max) * 100)) + "%";
        bar.appendChild(fill);
        const num = document.createElement("div");
        num.className = "um-num";
        num.textContent = fmtTokens(m.total_tokens);
        row.appendChild(name);
        row.appendChild(bar);
        row.appendChild(num);
        usageModels.appendChild(row);
      });
    }
  }).catch(function (e) { softFail("loadUsage", e); });
}

document.addEventListener("DOMContentLoaded", function () {
  var b = document.getElementById("adv-save");
  if (b) b.addEventListener("click", saveAdvisor);
});

function openSettingsPane(pane) {
  openSettings();
  const tab = document.querySelector('.settings-tab[data-tab="' + pane + '"]');
  if (tab) tab.click();
}

// ===== v1.0.113 — persistent sidebar (reference-style) =======================
function sidebarIsWide() {
  return !!(window.matchMedia && window.matchMedia("(min-width: 880px)").matches);
}
function syncSidebar() {
  if (!sessionDrawer) return;
  const wide = sidebarIsWide();
  document.body.classList.toggle("has-sidebar", wide);
  if (!wide) {
    document.body.classList.remove("sidebar-collapsed");
    // v4.0.1: crossing below the sidebar breakpoint turns the persistent
    // column into a closed overlay drawer. Leaving the old persistent drawer
    // visible made it sit on top of the composer / approval card at narrow
    // widths until the user happened to press the menu button.
    sessionDrawer.classList.add("hidden");
    sessionDrawer.classList.remove("exiting");
    return;
  }
  // On desktop the sidebar is part of the shell: never leave it hidden.
  sessionDrawer.classList.remove("hidden");
  sessionDrawer.classList.remove("exiting");
}
window.addEventListener("resize", syncSidebar);

// --- wire up ---
// Safe listener helper: attaching to a missing element must never break the
// rest of the boot wiring (a null here would previously halt ALL listeners).
function on(el, evt, fn) {
  if (el) el.addEventListener(evt, fn);
}
on(menuBtn, "click", function () {
  if (document.body.classList.contains("has-sidebar")) {
    document.body.classList.toggle("sidebar-collapsed");
    return;
  }
  if (sessionDrawer.classList.contains("hidden")) {
    openDrawer(sessionDrawer);
  } else {
    closeDrawer(sessionDrawer);
  }
});
on(settingsBtn, "click", openSettings);
on(modelAddBtn, "click", function () { openModelModal(null); });
on(modelModalClose, "click", closeModelModal);
on(modelModalCancel, "click", closeModelModal);
on(modelDiscoverBtn, "click", discoverModels);
// v3.1.2: filtering while the IME is still composing ran on pinyin preedit
// and rebuilt the chip list mid-composition. Filter only on committed text,
// and refresh once when composition finishes.
on(modelDiscoverFilter, "input", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  renderDiscoveredModels();
});
on(modelDiscoverFilter, "compositionend", function () { renderDiscoveredModels(); });
on(usageRefresh, "click", loadUsage);
on(sidebarSettingsBtn, "click", openSettings);
// v1.0.119: the danger tier turns the policy off; say so the moment it is
// picked, not only after saving.
on(setSandbox, "change", markSandboxEdited);
on(sidebarUsageBtn, "click", function () { openSettingsPane("usage"); });
on(setWireApi, "change", updateModelPresetActive);
if (modelPresetRow) {
  modelPresetRow.addEventListener("click", function (e) {
    var btn = e.target.closest ? e.target.closest(".model-preset") : null;
    if (btn) applyModelPreset(btn);
  });
}
if (modelModal) {
  modelModal.addEventListener("mousedown", function (e) {
    if (e.target === modelModal) closeModelModal();
  });
}
document.addEventListener("keydown", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  if (e.key === "Escape" && modelModal && !modelModal.classList.contains("hidden")) {
    if (typeof paletteOverlayOpen === "function") {
      if (paletteOverlayOpen()) return;
    }
    closeModelModal();
  }
});

// v3.1.1: the palette and the help layer own Escape while they are open.
// Their listener closes the top overlay; the drawers behind it stay as they are.
function paletteOverlayOpen() {
  return !!(window.__closePalette && (window.__closePalette.isOpen() || window.__closePalette.isHelpOpen()));
}
// v1.0.132: a hidden window throttles timers, so a long turn can come back to a
// whole paragraph of queued batches. Show what already arrived in ONE plain
// batch the moment the page becomes visible again instead of letting the backlog
// burst through the fade.
document.addEventListener("visibilitychange", function () {
  if (document.visibilityState !== "visible") return;
  var b = currentAssistantBubble;
  if (!b) return;
  streamTyperDrainNow(b);
  var think = b.querySelector ? b.querySelector(".ref-think") : null;
  if (think) streamTyperDrainNow(think);
});
// v1.5.0: the new-task control opens a two-option menu (Close Agent /
// Close); the menu owns the click, so this old direct binding is gone.
on(changesClose, "click", function () { closeDrawer(changesDrawer); });
on(reportClose, "click", function () { closeDrawer(reportDrawer); subAgentViewId = null; });
on(hangingKill, "click", function () {
  fetch(apiUrl("/api/hanging/kill"), { method: "POST" })
    .then(function (r) { return r.json(); })
    .catch(function (e) { softFail("on", e); })
    .then(function () { hideHangingChip(); });
});
on(profileChip, "click", function () {
  // v1.1.21: the composer's model chip is gone, so this is the only entry point.
  // v5.3.0: toggleProfilePopover refreshes both saved profiles and detected
  // endpoint models through one combined renderer.
  toggleProfilePopover();
});
if (profileAdd) profileAdd.addEventListener("click", addProfile);
if (setVendor) setVendor.addEventListener("change", applySelectedVendorPreset);
if (vendorSaveBtn) vendorSaveBtn.addEventListener("click", saveVendorPreset);
if (vendorResetBtn) vendorResetBtn.addEventListener("click", resetVendorPresetForm);
if (modalCancel) modalCancel.addEventListener("click", closeDeleteModal);
if (modalConfirm) modalConfirm.addEventListener("click", runModalConfirm);
if (renameCancel) renameCancel.addEventListener("click", closeRenameModal);
if (renameSave) renameSave.addEventListener("click", saveRename);
if (renameInput) renameInput.addEventListener("keydown", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  if (e.key === "Enter") { e.preventDefault(); saveRename(); }
  else if (e.key === "Escape") { e.preventDefault(); closeRenameModal(); }
});
if (renameModal) renameModal.addEventListener("click", function (e) {
  if (e.target === renameModal) closeRenameModal();
});
if (editCancel) editCancel.addEventListener("click", cancelEdit);
document.addEventListener("click", function (e) {
  // P27: never let the WebView navigate away to an external site; open it in a
  // new window instead.
  var a = e.target && e.target.closest ? e.target.closest("a[href]") : null;
  if (a) {
    var rawHref = a.getAttribute("href") || "";
    if (rawHref.indexOf("close-session://") === 0) {
      e.preventDefault();
      var childId = decodeURIComponent(rawHref.slice("close-session://".length));
      if (childId && typeof selectSession === "function") selectSession(childId);
      return;
    }
  }
  if (a && a.href && /^https?:/i.test(a.href)) {
    var url = a.href;
    if (a.target === "_blank") {
      e.preventDefault();
      var w = window.open(url, "_blank");
      if (!w) { showToast(t("toast.openLink", { url: url })); }
    }
  }
  if (profilePopover && !profilePopover.classList.contains("hidden") &&
      !profilePopover.contains(e.target) && !profileChip.contains(e.target)) {
    profilePopover.classList.add("hidden");
  }
});
on(settingsClose, "click", closeSettings);
on(settingsSave, "click", saveSettings);
// v4.0.0 QA (F3): changing the theme applies at once and persists through
// /api/settings (theme=light|dark|auto); the Save button still sends it too.
(function bindThemeSelect() {
  const sel = document.getElementById("set-theme");
  if (!sel) return;
  sel.addEventListener("change", function () { persistThemePreference(sel.value); });
})();
on(changesChip, "click", openChangesDrawer);

if (askSend) askSend.addEventListener("click", function () {
  sendAskAnswer(askInput ? askInput.value : "");
});
if (askInput) askInput.addEventListener("keydown", function (e) {
  // Enter while an IME candidate window is open confirms the candidate, not
  // the answer. Compositionstart/end tracking also covers the confirming key
  // after compositionend on WebKit.
  if ((typeof isImeEvent === "function" && isImeEvent(e)) || e.isComposing || e.keyCode === 229) return;
  if (e.key === "Enter") sendAskAnswer(askInput.value);
});
// UI fix: the ✕ button dismisses the ask card. If the agent is still waiting
// for an answer, send a rejection so it does not hang until timeout.
const askDismiss = document.getElementById("ask-dismiss");
if (askDismiss) askDismiss.addEventListener("click", function () {
  if (currentAskId) {
    fetch(apiUrl("/api/ask"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ ask_id: currentAskId, answer: "" }),
    }).catch(function (e) { softFail("on#2", e); });
  }
  hideAsk();
});

// v1.1.9: 300ms repeat guard. Send and stop share ONE button, so a double
// click used to send and then cancel the task it had just started; the same
// double click on a delete opened two confirm dialogs.
var REPEAT_GUARD_MS = 300;
function guardRepeat(fn) {
  var last = 0;
  return function () {
    var now = (window.performance && performance.now) ? performance.now() : Date.now();
    if (last && now - last < REPEAT_GUARD_MS) return undefined;
    last = now;
    return fn.apply(this, arguments);
  };
}

// P27 fix: while a task is running the send button shows a "stop" affordance —
// it must cancel the running task, not queue another message.
//
// v3.0.6: "while a task is running" is now decided by the SERVER as well as by
// the local flag. The local flag alone was the bug: one dropped/rewritten
// status event left it false, the button said Send, and the click sent a
// message — after which there was no way to stop the turn at all.
// v3.0.6: guarded on purpose. This file binds a dozen other top-level handlers
// (Ctrl+Enter, attachments, drag-and-drop) — a missing module must not throw a
// ReferenceError here and take every binding after it down with it. The fallback
// is the previous contract: the local flag decides.
if (window.CloseComposer && window.CloseComposer.bindClick) {
  CloseComposer.bindClick({
    button: sendBtn,
    guard: guardRepeat,
    isBusy: function () { return busy; },
    probeLive: probeLiveTurn,
    onLive: function (status) { setStatus(status || "running"); },
    onSend: sendTask,
    onCancel: cancelTask,
  });
} else {
  on(sendBtn, "click", guardRepeat(function () {
    if (busy) {
      cancelTask();
      return;
    }
    sendTask();
  }));
}
on(taskInput, "keydown", function (e) {
  // v3.1.1: the composer still ADVERTISES the Windows name Ctrl+Enter on every
  // platform, but on macOS the key under the user's thumb is the command key
  // held with Enter, so both modifiers must send. Enter without a modifier
  // keeps inserting a newline (Shift+Enter too, by the textarea's own default).
  // An IME composition owns Enter while it is open — committing Chinese text
  // must never submit the message.
  if ((typeof isImeEvent === "function" && isImeEvent(e)) || e.isComposing || e.keyCode === 229) return;
  if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    sendTask();
  }
});
on(taskInput, "input", autoGrowTextarea);
autoGrowTextarea();

document.querySelectorAll(".mode-seg-btn").forEach(function (b) {
  b.addEventListener("click", function () {
    if (b.dataset.mode) setMode(b.dataset.mode);
  });
});

on(attachBtn, "click", function () { attachInput.click(); });
on(attachInput, "change", function () {
  Array.prototype.forEach.call(attachInput.files, function (f) { addAttachmentFile(f); });
  attachInput.value = "";
});
function setDropActive(active) {
  if (composerEl) composerEl.classList[active ? "add" : "remove"]("dragging");
}
window.addEventListener("dragover", function (e) {
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
});
window.addEventListener("drop", function (e) {
  e.preventDefault();
  dragDepth = 0;
  setDropActive(false);
  // Desktop: the native Tauri drag-drop event (Rust -> __closeNativeDrag)
  // already owns the drop on every platform; importing here too would attach
  // each file twice. Browsers have no bridge and use the HTML5 path below.
  if (window.__CLOSE_NATIVE_DND__) return;
  if (!e.dataTransfer) return;
  if (window.CloseDrop && typeof CloseDrop.collectDroppedFiles === "function") {
    CloseDrop.collectDroppedFiles(e.dataTransfer).then(function (files) {
      files.forEach(function (f) { addAttachmentFile(f); });
    }).catch(function (err) {
      showError(t("upload.fail", { err: (err && err.message) ? err.message : String(err) }));
    });
    return;
  }
  if (!e.dataTransfer.files) return;
  Array.prototype.forEach.call(e.dataTransfer.files, function (f) { addAttachmentFile(f); });
});
// v1.0.59: visual drop target while files are dragged over the window.
var dragDepth = 0;
window.addEventListener("dragenter", function (e) {
  if (!e.dataTransfer) return;
  var types = e.dataTransfer.types || [];
  if (Array.prototype.indexOf.call(types, "Files") === -1) return;
  dragDepth++;
  setDropActive(true);
});
window.addEventListener("dragleave", function () {
  dragDepth = Math.max(0, dragDepth - 1);
  if (dragDepth === 0) setDropActive(false);
});
// v1.0.59: jump-to-latest button + stick-to-bottom tracking.
on(scrollBottomBtn, "click", function () {
  autoScroll = true;
  // v1.0.91: follow mode is instant (see scrollToBottom), so the explicit
  // "jump to latest" click animates on its own.
  const c = dialogueEl || messageListEl;
  if (c && c.scrollTo) c.scrollTo({ top: c.scrollHeight, behavior: "smooth" });
  else scrollToBottom();
  updateScrollBottomBtn();
});
if (dialogueEl) {
  // Capture user intent from actual input, not from layout-driven scroll events.
  dialogueEl.addEventListener("wheel", markUserScroll, { passive: true });
  dialogueEl.addEventListener("touchmove", markUserScroll, { passive: true });
  dialogueEl.addEventListener("pointerdown", markUserScroll, { passive: true });
  dialogueEl.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    if (["ArrowUp", "PageUp", "Home", "ArrowDown", "PageDown", "End"].indexOf(e.key) !== -1) {
      markUserScroll();
    }
  });
  dialogueEl.addEventListener("scroll", function () {
    // v1.1.3: re-engaging follow requires actually reaching the bottom. The old
    // tolerance test re-armed the follower while the reader was still 79px up,
    // and the follower then closed the remaining distance for them.
    if (atBottom()) autoScroll = true;
    updateScrollBottomBtn();
    // v1.0.61: reaching the top loads the previous page automatically.
    if (dialogueEl.scrollTop < 120 && historyHasMore && !historyLoading &&
        dialogueEl.scrollHeight > dialogueEl.clientHeight + 80) {
      loadEarlierHistory();
    }
  });
}

// v1.1.3: the transcript is a flex sibling of the composer, so ANY change in the
// composer's height moves the bottom of the scroll area. Clearing a multi-line
// draft, the attach row appearing/disappearing and the model chip re-flowing all
// do it — and the reader ends up a composer-height above the newest text until
// something scrolls again. Pinning on every composer resize removes the whole
// class, instead of patching the one path that cleared the draft.
if (composerEl && window.ResizeObserver && typeof streamFollowKick === "function") {
  var composerResizeObs = new ResizeObserver(function () {
    // Eased, not pinned: a draft growing to five lines shrank the transcript by
    // 87px, and pinning it back in one write is the same jump the send path had.
    if (autoScroll) streamFollowKick();
  });
  composerResizeObs.observe(composerEl);
}


document.querySelectorAll(".settings-tab").forEach(function (tab) {
  tab.addEventListener("click", function () {
    document.querySelectorAll(".settings-tab").forEach(function (x) {
      x.classList.toggle("active", x === tab);
    });
    const pane = tab.dataset.tab;
    document.querySelectorAll(".settings-pane").forEach(function (p) {
      p.classList.toggle("hidden", p.dataset.pane !== pane);
    });
    if (pane === "tools") loadToolsList();
    if (pane === "usage") loadUsage();
    if (pane === "model") renderProfileManage();
    settingsGliderMove();
  });
  // v1.0.101: arrow keys walk the tab strip (a11y), matching the WAI-ARIA
  // tabs pattern: Left/Right activates the neighbour, Home/End jump.
  tab.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    var tabs = Array.prototype.slice.call(document.querySelectorAll(".settings-tab"));
    var i = tabs.indexOf(tab);
    var j = -1;
    if (e.key === "ArrowRight") j = (i + 1) % tabs.length;
    else if (e.key === "ArrowLeft") j = (i - 1 + tabs.length) % tabs.length;
    else if (e.key === "Home") j = 0;
    else if (e.key === "End") j = tabs.length - 1;
    if (j >= 0) { e.preventDefault(); tabs[j].focus(); tabs[j].click(); }
  });
});

// v1.0.101: the sliding underline. One bar, moved with a transform so the
// animation is compositor-only. Re-measured on tab change, drawer open and
// window resize (offsetWidth is 0 while the drawer is display:none).
var settingsGlider = null;
function settingsGliderMove() {
  var strip = document.querySelector(".settings-tabs");
  if (!strip) return;
  if (!settingsGlider) {
    settingsGlider = document.createElement("span");
    settingsGlider.className = "tab-glider";
    settingsGlider.setAttribute("aria-hidden", "true");
    strip.appendChild(settingsGlider);
  }
  var active = strip.querySelector(".settings-tab.active");
  if (!active || !active.offsetWidth) return;
  settingsGlider.style.width = active.offsetWidth + "px";
  settingsGlider.style.transform = "translateX(" + active.offsetLeft + "px)";
}
if (settingsDrawer) {
  settingsDrawer.addEventListener("drawer:opened", function () {
    requestAnimationFrame(settingsGliderMove);
  });
}
window.addEventListener("resize", settingsGliderMove);

if (chooseWorkspace) {
  chooseWorkspace.addEventListener("click", function () {
    if (window.__pickDirectory) {
      window.__pickDirectory().then(function (p) { if (p) setWorkspace.value = p; }).catch(function () {});
    } else if (window.showDirectoryPicker) {
      window.showDirectoryPicker().then(function (handle) {
        setWorkspace.value = handle.name || "";
      }).catch(function (e) { softFail("on#3", e); });
    }
  });
}

if (toastEl) {
  toastEl.addEventListener("click", function () {
    if (typeof hideToast === "function") hideToast();
    else { toastEl.classList.add("hidden"); clearTimeout(toastTimer); }
  });
}

document.addEventListener("keydown", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  if (e.key === "Escape") {
    if (typeof paletteOverlayOpen === "function") {
      if (paletteOverlayOpen()) return;
    }
    // v1.0.113 review N3: the add-model sheet is a modal ON TOP of Settings.
    // Its own Escape handler closes the sheet; without this guard the same
    // keypress also closed the Settings drawer behind it.
    if (modelModal && !modelModal.classList.contains("hidden")) return;
    closeContentViewer();
    closeDrawer(changesDrawer);
    closeDrawer(sessionDrawer);
    closeDrawer(settingsDrawer);
    // v1.0.82: the report drawer (plan previews, sub-agent reports) and the
    // sub-agent dropdown were the only overlays Esc could not close.
    if (typeof reportDrawer !== "undefined" && reportDrawer) closeDrawer(reportDrawer);
    if (typeof closeSubagentDropdown === "function") closeSubagentDropdown();
  }
});


// --- boot ---
// v1.0.68: the UI ships English-only; there is no language switcher.
(function loadLang() {
  // v1.0.126: the dictionary used to follow the OS/browser language; it is
  // hardcoded to "en" now because the project ships one built-in dictionary
  // (an imported dictionary of the same schema is merged over it).
  applyLang();
})();

// v4.0.0 QA (F3): real appearance control (light / dark / system).
//
// The stored preference is light | dark | auto (the legacy value "cli" means
// light + opening the terminal and is still honoured by applySavedTheme).
// "auto" resolves through the OS media query (prefers-color-scheme: dark) and
// re-resolves live when the OS flips. Every surface is themed by CSS variables
// under html[data-theme="dark"] at the end of style.css.
var CURRENT_THEME = "light";
function normalizeTheme(raw) {
  var v = String(raw == null ? "" : raw).trim().toLowerCase();
  if (v === "dark") return "dark";
  if (v === "auto" || v === "system") return "auto";
  return "light";
}
function prefersDarkScheme() {
  try {
    return !!(window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches);
  } catch (e) {
    return false;
  }
}
function resolveTheme(pref) {
  var p = normalizeTheme(pref == null ? CURRENT_THEME : pref);
  if (p === "auto") return prefersDarkScheme() ? "dark" : "light";
  return p;
}
function applyThemeValue(pref) {
  CURRENT_THEME = normalizeTheme(pref == null ? CURRENT_THEME : pref);
  var resolved = resolveTheme(CURRENT_THEME);
  document.documentElement.setAttribute("data-theme", resolved);
  document.documentElement.style.colorScheme = resolved;
  if (document.body) document.body.classList.toggle("theme-dark", resolved === "dark");
  var sel = (typeof document.getElementById === "function") ? document.getElementById("set-theme") : null;
  if (sel) sel.value = CURRENT_THEME;
  return resolved;
}
function persistThemePreference(pref) {
  var next = normalizeTheme(pref);
  CURRENT_THEME = next;
  applyThemeValue(next);
  try { localStorage.setItem("close.theme", next); } catch (e) {}
  fetch(apiUrl("/api/settings"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ theme: next })
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data || !data.ok) {
      showToast((data && (data.message || data.error)) || t("set.theme.saveFailed"), 4000, true);
    }
  }).catch(function (e) { softFail("persistTheme", e); });
  return next;
}
function applySavedTheme() {
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
    var raw = s && s.theme ? String(s.theme) : "light";
    CURRENT_THEME = normalizeTheme(raw);
    applyThemeValue(CURRENT_THEME);
    try { localStorage.setItem("close.theme", CURRENT_THEME); } catch (e) {}
    // "cli" historically meant "light + open a terminal"; keep the terminal half.
    if (raw === "cli") {
      setTimeout(function () { openCliTerminal(); }, 800);
    }
  }).catch(function (e) { softFail("applySavedTheme", e); });
}
function applyThemeNow() { applyThemeValue(CURRENT_THEME); }
var themeMediaQuery = null;
try {
  themeMediaQuery = window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null;
  if (themeMediaQuery) {
    var _onThemeMedia = function () { if (CURRENT_THEME === "auto") applyThemeValue("auto"); };
    if (themeMediaQuery.addEventListener) themeMediaQuery.addEventListener("change", _onThemeMedia);
    else if (themeMediaQuery.addListener) themeMediaQuery.addListener(_onThemeMedia);
  }
} catch (e) {}
try {
  var _cachedTheme = localStorage.getItem("close.theme");
  if (_cachedTheme) CURRENT_THEME = normalizeTheme(_cachedTheme);
} catch (e) {}
applyThemeValue(CURRENT_THEME);

// v3.0.5 (B-14): the task-list FAB reads the server's switch at BOOT, so a
// reload brings the button back exactly as the user left it — present by
// default, absent only when the user switched it off. The panel script is
// loaded after this one, so the call is deferred to the next tick.
function applyTodoFabSetting() {
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
    if (window.TodoPanel) window.TodoPanel.setEnabled(s.todo_fab_enabled !== false);
  }).catch(function (e) { softFail("applyTodoFabSetting", e); });
}
if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", function () {
    setTimeout(applyTodoFabSetting, 0);
  });
} else {
  setTimeout(applyTodoFabSetting, 0);
}

// P-fix: open the real Close CLI terminal beside the GUI. Primary path is the
// backend /api/cli/open (reliable, works regardless of Tauri injection timing);
// Tauri command is a fallback for the desktop shell.
function openCliTerminal() {
  fetch(apiUrl("/api/cli/open"), { method: "POST" }).then(function (r) { return r.json(); }).then(function (data) {
    if (data && data.ok) {
      showToast(t("toast.cliOpened"), 2500);
    } else {
      showToast((data && (data.message || data.error)) || t("toast.cliStartFailed"), 5000);
    }
  }).catch(function (err) {
    if (window.__openCliTerminal) {
      window.__openCliTerminal().catch(function (e2) { showToast(String(e2), 5000); });
    } else {
      showToast(t("toast.cliFailed", { msg: (err && err.message ? err.message : String(err)) }), 5000);
    }
  });
}

syncSidebar();
initState();
loadContextWindow();
// v1.7.0: folders must be known before the first list paint, otherwise the
// sidebar would render one ungrouped frame and immediately regroup.
initFolders();
loadFolders().then(loadSessions, loadSessions);
loadVendorCatalog();
loadHistory();
loadProfiles();
refreshReasoningChip();
applySavedTheme();
// The app-server stream is tried first; when it cannot be established the
// legacy SSE below plus the REST polls are the product, exactly as before.
appServerStart();
connectEvents();
// v1.3.3: timers are throttled while the app is in the background (same on
// macOS and Windows). The COUNTS never stop — they are accumulated in the SSE
// event handlers — but the readout must catch up the moment the window is back
// instead of waiting for the next 120 ms tick that the OS may have frozen.
document.addEventListener("visibilitychange", function () {
  if (document.visibilityState === "visible") {
    metricsTickStart();
    try { metricsTick(); } catch (e) { softFail("metricsVisible", e); }
  }
});

setInterval(pollSubAgents, 2000);
setInterval(pollJobs, 2000);
setInterval(pollContext, 5000);
setInterval(pollRunningSessions, 2000);
pollRunningSessions();
// v3.1.1: wizard.js owns maybeShowWizard now (loaded right after this slice).

// Memory chip: click to toggle visibility of percentage text
(function () {
  var memChip = document.getElementById("memory-chip");
  if (memChip) {
    memChip.addEventListener("click", function () {
      memChip.classList.toggle("active");
    });
  }
})();

// Sub-agent chip: click to toggle dropdown
(function () {
  var saChip = document.getElementById("subagent-chip");
  if (saChip) {
    saChip.addEventListener("click", function (e) {
      e.stopPropagation();
      toggleSubagentDropdown();
    });
  }
  document.addEventListener("click", function (e) {
    var pop = document.getElementById("subagent-popover");
    var chip = document.getElementById("subagent-chip");
    if (pop && !pop.classList.contains("hidden") && chip && !chip.contains(e.target) && !pop.contains(e.target)) {
      pop.classList.add("hidden");
    }
  });
})();

// v1.0.123: background-jobs chip — same open/close contract as sub-agents.
(function () {
  var jChip = document.getElementById("jobs-chip");
  if (jChip) {
    jChip.addEventListener("click", function (e) {
      e.stopPropagation();
      toggleJobsDropdown();
    });
  }
  document.addEventListener("click", function (e) {
    var pop = document.getElementById("jobs-popover");
    var chip = document.getElementById("jobs-chip");
    if (pop && !pop.classList.contains("hidden") && chip && !chip.contains(e.target) && !pop.contains(e.target)) {
      pop.classList.add("hidden");
    }
  });
})();

// Session category filter chips
(function () {
  var categoryBar = document.getElementById("session-category-bar");
  if (!categoryBar) return;
  var chips = categoryBar.querySelectorAll(".cat-chip");
  chips.forEach(function (chip) {
    chip.addEventListener("click", function () {
      chips.forEach(function (c) { c.classList.remove("active"); });
      chip.classList.add("active");
      currentCategoryFilter = chip.dataset.cat || "all";
      renderSessions(sessionsCache);
    });
  });
})();

// Profile chip: click outside to close profile dropdown (the open handler is in the main wiring)
(function () {
  var profilePopover = document.getElementById("profile-popover");
  if (profilePopover) {
    document.addEventListener("click", function (e) {
      var profileChip = document.getElementById("profile-chip");
      if (!profilePopover.classList.contains("hidden") && profileChip && !profileChip.contains(e.target) && !profilePopover.contains(e.target)) {
        profilePopover.classList.add("hidden");
      }
    });
  }
})();

// Changes chip: click to open changes drawer
(function () {
  var changesChip = document.getElementById("changes-chip");
  if (changesChip) {
    changesChip.addEventListener("click", function () {
      var changesDrawer = document.getElementById("changes-drawer");
      if (changesDrawer) {
        changesDrawer.classList.remove("hidden");
        loadChanges(true);
      }
    });
  }
})();

// v1.0.10: session name search.
// v2.2.0: the query now runs on the SERVER (?search=), debounced — one request
// per pause instead of one per keystroke, and no full table in the renderer. A
// legacy (one-shot) list keeps filtering locally as it always did.
// v3.0 R14-C (D-13): 250 ms, not 80 ms. The server answers this query in 3-5 ms
// (measured over 10,000 conversations by scripts/qa/d13_probe.py), so the
// debounce was the whole latency: 255 ms from keystroke to repaint. 80 ms still
// coalesces human typing (12 keystrokes/s) and puts the result in front of the
// user in ~90 ms.
var SEARCH_DEBOUNCE_MS = 80;
var sessionSearchTimer = null;
var sessionSearchFrame = 0;
const sessionSearchEl = document.getElementById("session-search");
// v3.0 R17-B7: two clocks, two jobs.
//
//   * the NEXT FRAME repaints the rows already loaded, narrowed by the text in
//     the box. That is the first screen, and it never waits for the server, so
//     it lands well inside 100 ms and stays interactive while a request runs.
//   * the debounce fires ONE server query per pause (80 ms). Its answer is the
//     settled list: all pages, SQL-side matching, quiet thereafter (<= 2 s).
//
// The input handler itself does O(1) work — a cancel, a schedule, a timer — so
// a keystroke is never blocked by the size of the list or by a query in flight.
// It also no longer calls resetSessionPaging(): that cleared sessionsCache and
// painted a skeleton, which is why the list used to blank between keystrokes.
(function () {
  if (!sessionSearchEl) return;
  // v3.1.2: do not search on IME preedit (pinyin appears as a Latin filter and
  // the list jumps mid-composition). Search committed text only; compositionend
  // runs the filter once with the final characters.
  sessionSearchEl.addEventListener("input", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    applySessionSearch();
  });
  sessionSearchEl.addEventListener("compositionend", function () { applySessionSearch(); });
  function applySessionSearch() {
    var next = (sessionSearchEl.value || "").trim();
    sessionLocalQuery = next;
    if (typeof scheduleSessionContentSearch === "function") {
      scheduleSessionContentSearch(next);
    }
    if (sessionSearchFrame && typeof cancelAnimationFrame === "function") {
      cancelAnimationFrame(sessionSearchFrame);
    }
    if (typeof requestAnimationFrame === "function") {
      sessionSearchFrame = requestAnimationFrame(function () {
        sessionSearchFrame = 0;
        renderSessions(sessionsCache);
      });
    } else {
      renderSessions(sessionsCache);
    }
    if (sessionSearchTimer) clearTimeout(sessionSearchTimer);
    sessionSearchTimer = setTimeout(function () {
      sessionSearchTimer = null;
      if (next === sessionSearchQuery) return;
      sessionSearchQuery = next;
      if (sessionPaging.mode === "legacy") { renderSessions(sessionsCache); return; }
      loadSessions({ reset: true });
    }, SEARCH_DEBOUNCE_MS);
  }
})();

// v1.0.28: dismiss the cold-start splash once the shell is ready. We hold the
// splash for a short minimum so the boot animation reads as intentional rather
// than a flicker, then fade it out. A hard safety timeout guarantees it never
// traps the user.
(function () {
  var splash = document.getElementById("boot-splash");
  if (!splash) return;
  var MIN_MS = 1500;
  var started = Date.now();
  var done = false;
  function dismiss() {
    if (done) return;
    done = true;
    var wait = Math.max(0, MIN_MS - (Date.now() - started));
    setTimeout(function () {
      splash.classList.add("boot-ready");
      setTimeout(function () { if (splash.parentNode) splash.parentNode.removeChild(splash); }, 640);
    }, wait);
  }
  if (document.readyState === "complete") dismiss();
  else window.addEventListener("load", dismiss);
  setTimeout(dismiss, 4200);
})();


// v1.0.131: one watchdog tick, named so the contract test can execute it.
// Returns true when it restarted a stalled panel.
function workspaceWatchdogTick() {
  try {
    if (window.CloseWorkspace && window.CloseWorkspace.stalled &&
        window.CloseWorkspace.stalled()) {
      window.CloseWorkspace.restart();
      return true;
    }
  } catch (e) {}
  return false;
}

// v1.0.107: bootstrap the embedded workspace panel. It ships as its own script
// (workspace.js) so the chat shell stays readable; it only needs the DOM, which
// already exists at this point.
(function () {
  function start() {
    if (!window.CloseWorkspace || window.__wsBooted) return;
    try {
      window.__wsBooted = window.CloseWorkspace.init();
      // Only a FAILED boot is worth a log line; a successful one is the norm.
      if (!window.__wsBooted) reportClientFailure("warn", "workspace.init", "init() returned false");
      // v1.0.131: the panel's poll loop can wedge (occluded window, a rejected
      // job). Heal it from the parent instead of requiring an app restart.
      if (!window.__wsWatchdog) {
        window.__wsWatchdog = setInterval(workspaceWatchdogTick, 6000);
      }
    } catch (e) {
      try { softFail("workspace.init", e); } catch (e2) {}
    }
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", start);
  } else {
    start();
  }
})();

// ── v1.1.22 / v3.0.5 (B-16): the advisor renderers ──────────────────────────
// They live in the SHELL, next to the event dispatch that calls them.
// app-chat.js owns the token/stream machinery and its slice budget is tight;
// a renderer for one event belongs with the switch that handles it.
//
// v1.1.22: the advisor badge. One per consultation, above the answer; the body
// is the advisor's own text, so the user can audit what the second model said
// without opening a log.
function renderAdvisorChip(evt) {
  var verdictKey = "advisor." + (evt.verdict || "unknown");
  var label = t(verdictKey);
  var row = document.createElement("div");
  row.className = "advisor-chip";
  var head = document.createElement("button");
  head.type = "button";
  head.className = "advisor-chip-head";
  head.setAttribute("aria-expanded", "false");
  head.textContent = t("advisor.chip", { model: evt.model || "advisor" }) + " · " + label;
  var chev = document.createElement("svg");
  chev.setAttribute("class", "ic sm chev");
  chev.innerHTML = '<use href="#i-chevron-down"/>';
  head.appendChild(chev);
  var body = document.createElement("div");
  body.className = "advisor-chip-body";
  body.textContent = String(evt.advice || "");
  head.addEventListener("click", function () {
    var open = body.classList.toggle("open");
    head.setAttribute("aria-expanded", open ? "true" : "false");
  });
  row.appendChild(head);
  row.appendChild(body);
  messageListEl.appendChild(row);
  scrollToBottom();
}

// v3.0.5 (B-16): the advisor did NOT take part in this turn, and the user must
// be able to SEE that. A turn that looks reviewed but is not is a lie, and the
// old code turned every skip reason into silence.
function renderAdvisorSkipped(evt) {
  evt = evt || {};
  var row = document.createElement("div");
  row.className = "advisor-chip advisor-chip-skipped";
  var head = document.createElement("div");
  head.className = "advisor-chip-head";
  head.textContent = t("advisor.skipped");
  var body = document.createElement("div");
  body.className = "advisor-chip-body open";
  // v3.0.6 (I-18): the backend sends a stable reason code, and four of the five
  // codes are NOT "the advisor is the worker". Rendering all of them as
  // "advisor = executor, skipped" told the user their review was configured as a
  // self-review when in fact the advisor had failed to start.
  var REASONS = {
    same_as_worker: "advisor.skipped.same_worker",
    same_model_as_worker: "advisor.skipped.same_worker",
    profile_missing: "advisor.skipped.profile_missing",
    provider_failed: "advisor.skipped.provider_failed",
    not_configured: "advisor.skipped.not_configured"
  };
  var key = REASONS[String(evt.reason || "")] || "advisor.skipped.detail";
  var detail = t(key);
  var who = [String(evt.worker_model || ""), String(evt.advisor_model || "")]
    .filter(function (v) { return v; });
  if (who.length === 2 && who[0] !== who[1]) {
    detail += t("advisor.skipped.who", { worker: who[0], advisor: who[1] });
  }
  body.textContent = detail;
  row.appendChild(head);
  row.appendChild(body);
  messageListEl.appendChild(row);
  scrollToBottom();
}


// ===== v3.1.1: command palette + help / shortcuts ==========================
// The palette's entries are built from capabilities that already exist in
// this window. No entry is a placeholder: every run() calls the same function
// a click on the original control calls. Theme is light-only and the UI has
// no language switcher, so neither is offered as a fake toggle here.
var paletteProfiles = [];

// v4.0.0 QA (F5): download a session through /api/sessions/:id/export (the same
// payload `close export` prints). The fetch wrapper adds the API token, so the
// download works in the Tauri shell and in plain-browser #token mode alike.
function downloadTextFile(filename, text, mime) {
  try {
    // v4.0.0 QA (F4-R): a download can briefly abort/hide background poll
    // fetches; keep those transient poll failures quiet for a short window.
    if (typeof quietTransientPollWindow === "function") quietTransientPollWindow(3000);
    var blob = new Blob([text], { type: (mime || "text/plain") + ";charset=utf-8" });
    var url = URL.createObjectURL(blob);
    var a = document.createElement("a");
    a.href = url;
    a.download = filename;
    a.style.display = "none";
    document.body.appendChild(a);
    a.click();
    if (a.parentNode) a.parentNode.removeChild(a);
    setTimeout(function () { try { URL.revokeObjectURL(url); } catch (e) {} }, 1000);
    return true;
  } catch (e) {
    return false;
  }
}

function exportSession(sessionId, format) {
  var sid = sessionId || (typeof currentSessionId !== "undefined" ? currentSessionId : "");
  var fmt = format === "md" ? "md" : "json";
  if (!sid) {
    showToast(t("export.noSession"), 4000, true);
    return;
  }
  fetch(apiUrl("/api/sessions/" + encodeURIComponent(sid) + "/export?format=" + fmt))
    .then(function (r) {
      if (!r.ok) {
        return r.json().catch(function () { return {}; }).then(function (j) {
          throw new Error((j && (j.message || j.error)) || ("HTTP " + r.status));
        });
      }
      return r.text();
    })
    .then(function (text) {
      var safe = String(sid).replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 64) || "session";
      var ok = downloadTextFile("close-session-" + safe + "." + fmt, text, fmt === "md" ? "text/markdown" : "application/json");
      if (ok) showToast(t("export.done"), 2500);
      else showToast(t("export.failed", { err: "download unavailable" }), 4000, true);
    })
    .catch(function (e) {
      showToast(t("export.failed", { err: (e && e.message) || String(e) }), 5000, true);
    });
}

function loadPaletteProfiles(palette) {
  fetch(apiUrl("/api/profiles")).then(function (r) { return r.json(); }).then(function (data) {
    paletteProfiles = Array.isArray(data && data.profiles) ? data.profiles : [];
    if (palette && palette.isOpen()) palette.refresh();
  }).catch(function (e) { softFail("loadPaletteProfiles", e); });
}

function paletteKeywords(key) {
  var tables = (typeof UI_STRINGS !== "undefined" && UI_STRINGS) || {};
  var raw = [];
  if (tables.en && tables.en[key]) raw.push(tables.en[key]);
  return String(raw.join(" ")).split(/\s+/).filter(Boolean);
}

function buildPaletteActions(palette) {
  var out = [];
  function add(id, groupKey, label, hint, keywords, run) {
    out.push({
      id: id,
      group: t(groupKey),
      label: label,
      hint: hint || "",
      keywords: keywords || [],
      run: run
    });
  }

  add("new-session", "palette.group.session", t("session.new.title"), t("side.new.chat.sub"),
    paletteKeywords("palette.kw.new"),
    function () { newSession(); });

  var sessions = (typeof sessionsCache !== "undefined" && Array.isArray(sessionsCache)) ? sessionsCache : [];
  sessions.slice(0, 40).forEach(function (s) {
    if (!s || !s.id) return;
    var title = String(s.title || "") || t("palette.session.untitled");
    add("session:" + s.id, "palette.group.session", title, t("palette.desc.session"),
      [title].concat(paletteKeywords("palette.kw.session")),
      function () { selectSession(s.id); });
  });

  add("settings", "palette.group.settings", t("palette.action.settings"), t("palette.desc.settings"),
    paletteKeywords("palette.kw.settings"),
    function () { openSettings(); });
  add("usage", "palette.group.settings", t("usage.short"), t("palette.desc.usage"),
    paletteKeywords("palette.kw.usage"),
    function () { openSettingsPane("usage"); });
  add("compact", "palette.group.session", t("palette.action.compact"), t("palette.desc.compact"),
    paletteKeywords("palette.kw.compact"),
    function () {
      fetch(apiUrl("/api/compact"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}"
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (data && data.ok) {
          showToast(t("compact.done") + (data.text ? ": " + data.text : ""), 4500, false);
        } else {
          showToast((data && data.text) || t("compact.failed"), 5000, true);
        }
      }).catch(function () { showToast(t("compact.failed"), 5000, true); });
    });

  add("export-json", "palette.group.session", t("palette.action.exportJson"), t("palette.desc.exportJson"),
    paletteKeywords("palette.kw.export"),
    function () { exportSession(currentSessionId, "json"); });
  add("export-md", "palette.group.session", t("palette.action.exportMd"), t("palette.desc.exportMd"),
    paletteKeywords("palette.kw.export"),
    function () { exportSession(currentSessionId, "md"); });

  add("switch-model", "palette.group.models", t("title.switchModel"), t("palette.desc.modelSettings"),
    paletteKeywords("palette.kw.model"),
    function () {
      var chip = document.getElementById("profile-chip");
      if (chip) chip.click();
      else openSettingsPane("model");
    });
  paletteProfiles.slice(0, 30).forEach(function (p) {
    if (!p || !p.name) return;
    var label = p.name + (p.model ? " · " + p.model : "");
    add("profile:" + p.name, "palette.group.models", label, t("palette.desc.profile"),
      [label, p.name, p.model || "", p.vendor || ""].concat(paletteKeywords("palette.kw.model")),
      function () { switchProfile(p.name); });
  });
  add("model-settings", "palette.group.models", t("palette.action.modelSettings"), t("palette.desc.modelSettings"),
    paletteKeywords("palette.kw.modelSettings"),
    function () { openSettingsPane("model"); });

  add("workspace", "palette.group.workspace", t("palette.action.workspace"), t("palette.desc.workspace"),
    paletteKeywords("palette.kw.workspace"),
    function () {
      if (window.CloseWorkspace && typeof CloseWorkspace.open === "function") CloseWorkspace.open();
      else { var btn = document.getElementById("workspace-btn"); if (btn) btn.click(); }
    });
  add("workspace-files", "palette.group.workspace", t("palette.action.workspaceFiles"), t("palette.desc.workspaceFiles"),
    paletteKeywords("palette.kw.workspaceFiles"),
    function () {
      if (window.CloseWorkspace) {
        if (typeof CloseWorkspace.open === "function") CloseWorkspace.open();
        if (typeof CloseWorkspace.setTab === "function") CloseWorkspace.setTab("files");
      } else { var btn = document.getElementById("workspace-btn"); if (btn) btn.click(); }
    });
  add("workspace-settings", "palette.group.workspace", t("palette.action.workspaceSettings"), t("palette.desc.workspaceSettings"),
    paletteKeywords("palette.kw.workspaceSettings"),
    function () { openSettingsPane("general"); });

  add("changes", "palette.group.changes", t("title.changes"), t("palette.desc.changes"),
    paletteKeywords("palette.kw.changes"),
    function () { openChangesDrawer(); });
  if (lastTaskId) {
    add("undo", "palette.group.changes", t("btn.undo"), t("palette.desc.undo"),
      paletteKeywords("palette.kw.undo"),
      function () { undoTask(lastTaskId); });
  }

  add("session-log", "palette.group.session", t("sessionLog.paletteTitle"), t("sessionLog.paletteDesc"),
    [t("sessionLog.kwLog"), "log", "events", "checkpoint", "checkpoints", "telemetry", t("sessionLog.kwTelemetry"), t("sessionLog.kwRecover"), "replay"],
    function () {
      if (window.CloseSessionLog) window.CloseSessionLog.open();
    });

  add("help", "palette.group.help", t("help.title"), t("palette.desc.help"),
    paletteKeywords("palette.kw.help"),
    function () { if (window.__closePalette) window.__closePalette.openHelp(); });
  add("terminal", "palette.group.help", t("title.terminal"), t("palette.desc.terminal"),
    paletteKeywords("palette.kw.terminal"),
    function () { openCliTerminal(); });
  return out;
}

function loadPaletteHelpInfo(done) {
  var info = { version: "", platform: "", workspace: "", dataDir: "" };
  var pending = 2;
  function step() {
    pending -= 1;
    if (pending <= 0) done(info);
  }
  fetch(apiUrl("/api/update/status")).then(function (r) { return r.json(); }).then(function (st) {
    info.version = (st && (st.current || st.version)) || "";
    info.platform = (st && (st.platform_label || st.platform)) || "";
  }).catch(function (e) { softFail("paletteHelpStatus", e); }).then(step);
  fetch(apiUrl("/api/settings")).then(function (r) { return r.json(); }).then(function (s) {
    info.workspace = (s && s.workspace) || "";
    info.dataDir = (s && s.data_dir) || "";
  }).catch(function (e) { softFail("paletteHelpSettings", e); }).then(step);
}

if (window.ClosePalette && typeof window.ClosePalette.boot === "function") {
  window.__closePalette = window.ClosePalette.boot({
    document: document,
    t: t,
    getActions: function (palette) { return buildPaletteActions(palette); },
    onOpen: function (palette) { loadPaletteProfiles(palette); },
    loadHelpInfo: loadPaletteHelpInfo,
    helpLinks: [
      { labelKey: "help.link.general", run: function () { openSettingsPane("general"); } },
      { labelKey: "help.link.tools", run: function () { openSettingsPane("tools"); } },
      { labelKey: "help.link.cli", run: function () { openCliTerminal(); } }
    ],
    onError: function (e) { softFail("paletteAction", e); }
  });
}

function catKeyOf(label) {
  var l = String(label || "").toLowerCase();
  if (l === "code") return "code";
  if (l === "doc" || l === "document") return "doc";
  if (l === "debug") return "debug";
  if (l === "design") return "design";
  if (l === "data") return "data";
  return "other";
}
// v1.5.0: a compact relative time so the list is scannable without opening
// every conversation. No locale-specific dates in the row itself.
function sessionRelTime(iso) {
  var ts = Date.parse(iso || "");
  if (!ts) return "";
  var diff = (Date.now() - ts) / 1000;
  if (diff < 60) return t("side.now");
  if (diff < 3600) return Math.max(1, Math.floor(diff / 60)) + "m";
  if (diff < 86400) return Math.floor(diff / 3600) + "h";
  if (diff < 86400 * 7) return Math.floor(diff / 86400) + "d";
  var d = new Date(ts);
  return (d.getMonth() + 1) + "/" + d.getDate();
}
// v1.6.1: one fixed row menu, positioned against the trigger. A menu nested
// in the scrolling list was clipped at the list edges, which is the "bleeding through"
// the user saw in Close/other conversations.
// v2.0: the trigger of the open menu, so Esc can hand focus back and the
// trigger's aria-expanded can follow the menu's real state.
var rowMenuTrigger = null;
