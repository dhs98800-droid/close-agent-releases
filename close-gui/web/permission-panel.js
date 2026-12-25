// permission-panel.js — v3.2 sandbox capability + permission-preset + project
// trust panel (reference sandbox/approval/permission-presets parity on the UI face).
//
// Its own file on purpose: app-core/app-chat are at the 4000-line ceiling, and
// this panel owns its own endpoint calls (/api/sandbox/status,
// /api/permissions/preset, /api/permissions/approval, /api/project/trust).
// Labels live in this file's own dictionary merge so adding a locale string
// never touches the giant client slices.
(function () {
  "use strict";

  // English fallback only (used by the offline JS contract harness when
  // app-core's translator is not loaded). The SHIPPED translations live in
  // app-core.js UI_STRINGS under the same pp.* keys, so there is one locale
  // dictionary and no hardcoded CJK outside it.
  var EN_FALLBACK = {
    "pp.title": "Permission preset (sandbox + approval)",
    "pp.desc": "One named bundle of the kernel sandbox mode and the approval policy. Switching writes the preset and each changed knob, and records audit events.",
    "pp.approval": "Approval policy",
    "pp.approval.desc": "ask: risky calls may ask on the approval card (no answerer fails closed). never: every ask is rejected deterministically without prompting.",
    "pp.approval.ask": "ask — prompt for risky calls",
    "pp.approval.never": "never — reject every ask silently",
    "pp.trust": "Project trust",
    "pp.trust.desc": "Untrusted projects (the default) allow read-only and workspace-write only and force approval prompts. Trusting the project unlocks danger-full-access and approval=never presets.",
    "pp.trust.untrusted": "untrusted — confined presets only",
    "pp.trust.trusted": "trusted — all presets available",
    "pp.capability": "Sandbox capability: {capability} · runner {runner} · enforcement {enforcement}",
    "pp.capability.none": "Sandbox capability: {capability} (no kernel backend usable)",
    "pp.unavailable": " (requires project trust)",
    "pp.saved": "Permission preset updated.",
    "pp.failed": "Could not update permission settings.",
    "pp.readFailed": "Could not read sandbox status."
  };

  function tr(key, vars) {
    if (typeof t === "function") return t(key, vars);
    var s = EN_FALLBACK[key] !== undefined ? EN_FALLBACK[key] : key;
    if (vars && typeof vars === "object") {
      Object.keys(vars).forEach(function (k) { s = s.split("{" + k + "}").join(String(vars[k])); });
    }
    return s;
  }

  function byId(id) { return document.getElementById(id); }

  function setText(id, text) {
    var el = byId(id);
    if (el) el.textContent = text || "";
  }

  function capabilityLine(status) {
    if (!status || !status.kernel) {
      return tr("pp.capability.none", { capability: (status && status.capability) || "policy-only" });
    }
    return tr("pp.capability", {
      capability: status.capability,
      runner: status.runner || "none",
      enforcement: status.enforcement || "unknown"
    });
  }

  // Pure: build the option label for one catalog entry.
  function optionLabel(opt) {
    var label = opt.name || opt.value;
    if (opt.available === false) label += tr("pp.unavailable");
    return label;
  }

  function fillSelect(select, options, current) {
    if (!select) return;
    select.innerHTML = "";
    (options || []).forEach(function (opt) {
      var o = document.createElement("option");
      o.value = opt.value;
      o.textContent = optionLabel(opt);
      if (opt.available === false) o.disabled = true;
      if (opt.value === current) o.selected = true;
      select.appendChild(o);
    });
    if (current) select.value = current;
  }

  function renderPanel(status) {
    if (!status) return;
    setText("sb-capability-line", capabilityLine(status));
    setText("pp-preset-desc", tr("pp.desc"));
    setText("pp-approval-desc", tr("pp.approval.desc"));
    setText("pp-trust-desc", tr("pp.trust.desc"));
    setText("pp-title", tr("pp.title"));
    setText("pp-approval-label", tr("pp.approval"));
    setText("pp-trust-label", tr("pp.trust"));
    var presets = (status.catalog && status.catalog.options) || [];
    fillSelect(byId("set-permission-preset"), presets, (status.catalog && status.catalog.default_preset) || status.current_preset);
    var approval = byId("set-approval-policy");
    if (approval) {
      if (approval.options.length === 0) {
        [["ask", tr("pp.approval.ask")], ["never", tr("pp.approval.never")]].forEach(function (pair) {
          var o = document.createElement("option");
          o.value = pair[0];
          o.textContent = pair[1];
          approval.appendChild(o);
        });
      }
      if (status.approval_policy) approval.value = status.approval_policy;
    }
    var trust = byId("set-project-trust");
    if (trust) {
      if (trust.options.length === 0) {
        [["untrusted", tr("pp.trust.untrusted")], ["trusted", tr("pp.trust.trusted")]].forEach(function (pair) {
          var o = document.createElement("option");
          o.value = pair[0];
          o.textContent = pair[1];
          trust.appendChild(o);
        });
      }
      trust.value = status.trust || "untrusted";
    }
    var downgrade = status.downgrade;
    var note = byId("pp-downgrade");
    if (note) {
      if (downgrade && downgrade.message) {
        note.textContent = downgrade.message;
        note.style.display = "";
      } else {
        note.textContent = "";
        note.style.display = "none";
      }
      if (downgrade && downgrade.message) {
        // Reflect the resolved knob in the sandbox selector so the user sees
        // what the untrusted downgrade actually selected.
        var sandbox = byId("set-sandbox");
        if (sandbox && status.default_resolution && status.default_resolution.sandbox) {
          sandbox.value = status.default_resolution.sandbox;
        }
      }
    }
  }

  function statusNote(text, isErr) {
    var el = byId("pp-note");
    if (!el) return;
    el.textContent = text || "";
    el.style.color = isErr ? "var(--err)" : "";
  }

  function load() {
    if (!byId("set-permission-panel")) return;
    fetch(apiUrl("/api/sandbox/status"), { cache: "no-store" })
      .then(function (r) { return r.json(); })
      .then(function (status) {
        if (!status || !status.capability) { statusNote(tr("pp.readFailed"), true); return; }
        renderPanel(status);
      })
      .catch(function () { statusNote(tr("pp.readFailed"), true); });
  }

  function postJson(path, body, done) {
    fetch(apiUrl(path), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        if (d && (d.status || d.resolution)) {
          if (d.status) renderPanel(d.status);
          statusNote(tr("pp.saved"), false);
          if (d.resolution && d.resolution.downgrade && d.resolution.downgrade.message) {
            var note = byId("pp-downgrade");
            if (note) { note.textContent = d.resolution.downgrade.message; note.style.display = ""; }
          }
        } else {
          statusNote((d && (d.message || d.error)) || tr("pp.failed"), true);
        }
        if (done) done(d);
      })
      .catch(function () { statusNote(tr("pp.failed"), true); });
  }

  function applyPreset(preset) {
    if (!preset) return;
    postJson("/api/permissions/preset", { preset: preset }, load);
  }

  function applyApproval(value) {
    postJson("/api/permissions/approval", { approval_policy: value }, load);
  }

  function applyTrust(value) {
    postJson("/api/project/trust", { trust: value }, load);
  }

  function init() {
    var preset = byId("set-permission-preset");
    if (preset) preset.addEventListener("change", function () { applyPreset(preset.value); });
    var approval = byId("set-approval-policy");
    if (approval) approval.addEventListener("change", function () { applyApproval(approval.value); });
    var trust = byId("set-project-trust");
    if (trust) trust.addEventListener("change", function () { applyTrust(trust.value); });
    // Refresh whenever the settings drawer opens (the button opens /api/settings).
    var settingsBtn = byId("settings-btn");
    if (settingsBtn) settingsBtn.addEventListener("click", function () { setTimeout(load, 60); });
    var sideBtn = byId("sidebar-settings-btn");
    if (sideBtn) sideBtn.addEventListener("click", function () { setTimeout(load, 60); });
    load();
  }

  // Expose pure helpers for the JS contract suite.
  window.ClosePermissionPanel = {
    tr: tr,
    capabilityLine: capabilityLine,
    optionLabel: optionLabel,
    render: renderPanel,
    load: load
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
