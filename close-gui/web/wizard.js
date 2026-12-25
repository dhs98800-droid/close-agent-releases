// Close Agent — first-run wizard (v3.1.1, G04).
//
// Three steps, always skippable and navigable backwards:
//   1. choose a model source — detected local runtimes or a custom endpoint
//   2. connection + model (testable, retryable) and honest key-storage note
//   3. workspace folder + safe approval mode (balanced + smart by default)
//
// Every user-visible sentence comes from UI_STRINGS through t(); no raw
// network error is ever rendered verbatim. All requests go through the
// authenticated fetch wrapper in app-core.js and every promise catches.

(function () {
  // Vendor cards are EQUAL choices; none is preselected (blankState below is
  // vendor-neutral, so a fresh install must pick/enter its own endpoint).
  var PROVIDERS = [
    { id: "anthropic", label: "Anthropic", base: "https://api.anthropic.com", wire: "anthropic", model: "" },
    { id: "deepseek", label: "DeepSeek", base: "https://api.deepseek.com/v1", wire: "openai", model: "" },
    { id: "gemini", label: "Gemini", base: "https://generativelanguage.googleapis.com/v1beta", wire: "gemini", model: "" },
    { id: "glm", label: "GLM", base: "https://open.bigmodel.cn/api/paas/v4", wire: "openai", model: "" },
    { id: "minimax", label: "MiniMax", base: "https://api.minimaxi.com/v1", wire: "openai", model: "" },
    { id: "openai", label: "OpenAI", base: "https://api.openai.com/v1", wire: "openai", model: "" },
    { id: "qwen", label: "Qwen", base: "https://dashscope.aliyuncs.com/compatible-mode/v1", wire: "openai", model: "" }
  ];

  function blankState() {
    return {
      step: 1,
      mode: "custom",
      provider: "",
      wire: "openai",
      baseUrl: "",
      apiKey: "",
      model: "",
      local: [],
      localLoading: false,
      localLoaded: false,
      selectedLocal: null,
      discovered: [],
      modelChips: [],
      testing: false,
      testKind: "",
      testText: "",
      testingBase: "",
      discoverText: "",
      discoverKind: "",
      saving: false,
      saveText: "",
      saveKind: "",
      workspace: "",
      workspaceLoaded: false,
      workspaceLoading: false,
      safetyMode: "smart",
      folder: { open: false, path: "", parent: null, dirs: [], usable: false, loading: false, error: "" }
    };
  }

  var state = blankState();
  var bound = false;

  function $(id) { return document.getElementById(id); }

  function setStatus(el, text, kind) {
    if (!el) return;
    el.textContent = text || "";
    el.className = "wizard-status" + (kind ? " " + kind : "");
  }

  function jsonFetch(path, opts) {
    return fetch(apiUrl(path), opts).then(function (res) {
      return res.text().then(function (txt) {
        var data = {};
        try { data = txt ? JSON.parse(txt) : {}; } catch (e) { data = { ok: false, error: "bad_response" }; }
        return { status: res.status, data: data };
      });
    });
  }

  function testErrorText(code, status) {
    var s = status ? String(status) : "";
    switch (code) {
      case "invalid_base_url":
      case "missing_base_url": return t("wizard.err.invalidBase");
      case "unreachable": return t("wizard.err.unreachable");
      case "timeout": return t("wizard.err.timeout");
      case "auth_failed": return t("wizard.err.auth", { status: s || "401" });
      case "not_found": return t("wizard.err.notFound");
      case "model_not_found": return t("wizard.err.modelNotFound");
      case "bad_request": return t("wizard.err.badRequest", { status: s || "400" });
      case "rate_limited": return t("wizard.err.rateLimited");
      case "server_error": return t("wizard.err.server", { status: s || "500" });
      case "no_models": return t("wizard.err.noModels");
      case "bad_response": return t("wizard.err.badResponse");
      default: return t("wizard.err.generic");
    }
  }

  function statusFromMessage(msg) {
    var m = String(msg || "").match(/HTTP\s+(\d{3})/);
    return m ? parseInt(m[1], 10) : 0;
  }

  function buildFinishBody(st) {
    var autonomy = st.safetyMode === "cautious" ? "cautious" : "balanced";
    return {
      base_url: String(st.baseUrl || "").trim(),
      api_key: String(st.apiKey || "").trim(),
      model: String(st.model || "").trim(),
      wire_api: st.wire || "openai",
      autonomy_level: autonomy,
      trust_mode: false,
      sandbox: "workspace",
      intercept: "smart",
      workspace: String(st.workspace || "").trim()
    };
  }

  function validBase(url) {
    var u = String(url || "").trim().toLowerCase();
    return u.indexOf("http://") === 0 || u.indexOf("https://") === 0;
  }

  function providerById(id) {
    for (var i = 0; i < PROVIDERS.length; i += 1) {
      if (PROVIDERS[i].id === id) return PROVIDERS[i];
    }
    return PROVIDERS[0];
  }

  function onlineLocals() {
    return (state.local || []).filter(function (x) { return x && x.online; });
  }

  // ---- step 1: model source ------------------------------------------------
  function probeLocal() {
    state.localLoading = true;
    state.localLoaded = false;
    var statusEl = $("wizard-local-status");
    setStatus(statusEl, t("wizard.local.scanning"), "loading");
    var list = $("wizard-local-list");
    if (list) list.textContent = "";
    return jsonFetch("/api/setup/local").then(function (r) {
      var data = r.data || {};
      if (!data.ok) throw new Error(data.error || "probe_failed");
      state.local = Array.isArray(data.local) ? data.local : [];
      state.localLoaded = true;
      state.localLoading = false;
      renderStep1();
    }).catch(function (e) {
      state.localLoading = false;
      state.localLoaded = true;
      state.local = [];
      setStatus(statusEl, t("wizard.detectFailed"), "error");
      if (typeof softFail === "function") softFail("wizardProbeLocal", e);
    });
  }

  function selectLocal(rt, modelId) {
    if (!rt) return;
    state.mode = "local";
    state.selectedLocal = rt;
    state.provider = "";
    state.wire = "openai";
    state.baseUrl = rt.base_url;
    var models = Array.isArray(rt.models) ? rt.models : [];
    state.modelChips = models.slice();
    state.discovered = models.slice();
    if (modelId) state.model = modelId;
    else if (models.length) state.model = models[0];
    else if (!state.model) state.model = "";
    state.testKind = "";
    state.testText = "";
    state.discoverKind = "";
    state.discoverText = "";
    renderStep1();
  }

  function selectCustom() {
    state.mode = "custom";
    state.selectedLocal = null;
    var p = state.provider ? providerById(state.provider) : null;
    if (p) {
      state.provider = p.id;
      state.wire = p.wire;
      state.baseUrl = p.base;
      state.model = p.model;
    } else {
      state.provider = "";
      state.wire = "openai";
      state.baseUrl = "";
      state.model = "";
    }
    state.modelChips = [];
    state.discovered = [];
    state.testKind = "";
    state.testText = "";
    state.discoverKind = "";
    state.discoverText = "";
    renderStep1();
  }

  function renderStep1() {
    var statusEl = $("wizard-local-status");
    var list = $("wizard-local-list");
    var customCard = $("wizard-src-custom");
    if (customCard) {
      if (state.mode === "custom") customCard.classList.add("selected");
      else customCard.classList.remove("selected");
    }
    if (!list) return;
    list.textContent = "";
    if (state.localLoading) return;
    var online = onlineLocals();
    if (state.localLoaded) {
      if (online.length) {
        setStatus(statusEl, t("wizard.local.onlineCount", { n: online.length }), "ok");
      } else {
        setStatus(statusEl, t("wizard.noLocal"), "warn");
      }
    }
    online.forEach(function (rt) {
      var card = document.createElement("div");
      card.className = "wizard-local-card" + (state.mode === "local" && state.selectedLocal && state.selectedLocal.vendor === rt.vendor ? " selected" : "");
      card.setAttribute("data-vendor", rt.vendor);
      card.addEventListener("click", function (ev) {
        var target = ev && ev.target;
        if (target && target.getAttribute && target.getAttribute("data-model")) return;
        selectLocal(rt, "");
      });
      var head = document.createElement("div");
      head.className = "wizard-local-head";
      var name = document.createElement("span");
      name.className = "wizard-local-name";
      name.textContent = rt.label || rt.vendor || "";
      var url = document.createElement("span");
      url.className = "wizard-local-url";
      url.textContent = rt.base_url || "";
      var count = document.createElement("span");
      count.className = "wizard-local-count";
      var models = Array.isArray(rt.models) ? rt.models : [];
      count.textContent = models.length ? t("wizard.local.modelCount", { n: models.length }) : t("wizard.local.noModels");
      head.appendChild(name);
      head.appendChild(url);
      head.appendChild(count);
      card.appendChild(head);
      if (models.length) {
        var chips = document.createElement("div");
        chips.className = "wizard-chips";
        models.slice(0, 12).forEach(function (m) {
          var chip = document.createElement("button");
          chip.type = "button";
          chip.className = "wizard-chip" + (state.mode === "local" && state.model === m ? " active" : "");
          chip.setAttribute("data-model", m);
          chip.textContent = m;
          chip.addEventListener("click", function (ev) {
            if (ev && ev.stopPropagation) ev.stopPropagation();
            selectLocal(rt, m);
          });
          chips.appendChild(chip);
        });
        card.appendChild(chips);
      }
      list.appendChild(card);
    });
  }

  // ---- step 2: connection + model -----------------------------------------
  function renderModelChips() {
    var host = $("wizard-model-chips");
    var list = $("wiz-model-datalist");
    var ids = state.modelChips || [];
    if (list) list.textContent = "";
    if (host) {
      host.textContent = "";
      if (!ids.length) host.classList.add("hidden");
      else host.classList.remove("hidden");
    }
    ids.slice(0, 24).forEach(function (id) {
      if (list) {
        var opt = document.createElement("option");
        opt.value = id;
        list.appendChild(opt);
      }
      if (host) {
        var chip = document.createElement("button");
        chip.type = "button";
        chip.className = "wizard-chip" + (state.model === id ? " active" : "");
        chip.textContent = id;
        chip.addEventListener("click", function () {
          state.model = id;
          var input = $("wiz-model");
          if (input) input.value = id;
          state.testKind = "";
          state.testText = "";
          setStatus($("wizard-test-status"), "", "");
          renderModelChips();
        });
        host.appendChild(chip);
      }
    });
  }

  function renderProviderChips() {
    var host = $("wizard-provider-chips");
    if (!host) return;
    host.textContent = "";
    PROVIDERS.forEach(function (p) {
      var chip = document.createElement("button");
      chip.type = "button";
      chip.className = "wizard-chip" + (state.mode === "custom" && state.provider === p.id ? " active" : "");
      chip.textContent = p.label;
      chip.addEventListener("click", function () {
        state.mode = "custom";
        state.selectedLocal = null;
        state.provider = p.id;
        state.wire = p.wire;
        state.baseUrl = p.base;
        state.model = p.model;
        state.apiKey = "";
        state.discovered = [];
        state.modelChips = [];
        state.testKind = "";
        state.testText = "";
        state.discoverKind = "";
        state.discoverText = "";
        renderStep2(true);
      });
      host.appendChild(chip);
    });
  }

  function renderStep2(forceValues) {
    var baseInput = $("wiz-base-url");
    var keyInput = $("wiz-api-key");
    var modelInput = $("wiz-model");
    var hint = $("wizard-mode-hint");
    var summary = $("wizard-local-summary");
    var providerField = $("wizard-provider-field");
    var keyLabel = $("wiz-api-key-label");
    if (forceValues) {
      if (baseInput) baseInput.value = state.baseUrl || "";
      if (keyInput) keyInput.value = state.apiKey || "";
      if (modelInput) modelInput.value = state.model || "";
    }
    var localMode = state.mode === "local";
    if (providerField) providerField.classList.toggle("hidden", localMode);
    if (keyLabel) keyLabel.textContent = localMode ? t("wizard.field.apiKeyOptional") : t("wizard.field.apiKey");
    if (hint) {
      hint.textContent = localMode
        ? t("wizard.step2.localHint", { label: (state.selectedLocal && state.selectedLocal.label) || "", url: state.baseUrl || "" })
        : t("wizard.step2.customHint");
    }
    if (summary) {
      if (localMode && state.selectedLocal) {
        summary.classList.remove("hidden");
        summary.textContent = "";
        var strong = document.createElement("span");
        strong.className = "wizard-summary-title";
        strong.textContent = state.selectedLocal.label || "";
        var urlSpan = document.createElement("span");
        urlSpan.className = "wizard-local-url";
        urlSpan.textContent = state.selectedLocal.base_url || "";
        summary.appendChild(strong);
        summary.appendChild(urlSpan);
      } else {
        summary.classList.add("hidden");
        summary.textContent = "";
      }
    }
    renderProviderChips();
    renderModelChips();
    setStatus($("wizard-discover-status"), state.discoverText, state.discoverKind);
    setStatus($("wizard-test-status"), state.testText, state.testKind);
    var testBtn = $("wizard-test");
    if (testBtn) testBtn.disabled = !!state.testing;
  }

  function discoverModels() {
    var base = ($("wiz-base-url") && $("wiz-base-url").value || state.baseUrl || "").trim();
    if (!base) {
      state.discoverText = t("wizard.needBase");
      state.discoverKind = "error";
      renderStep2(false);
      return;
    }
    state.baseUrl = base;
    state.discoverText = t("wizard.discover.loading");
    state.discoverKind = "loading";
    renderStep2(false);
    var btn = $("wizard-refresh-models");
    if (btn) btn.disabled = true;
    var key = ($("wiz-api-key") && $("wiz-api-key").value || "").trim();
    var model = ($("wiz-model") && $("wiz-model").value || "").trim();
    state.apiKey = key;
    state.model = model;
    jsonFetch("/api/models/discover", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ base_url: base, api_key: key, wire_api: state.wire })
    }).then(function (r) {
      var data = r.data || {};
      if (!data.ok) {
        var http = statusFromMessage(data.message);
        if (http === 401 || http === 403) {
          state.discoverText = testErrorText("auth_failed", http);
        } else if (http === 404) {
          state.discoverText = testErrorText("not_found", 404);
        } else {
          state.discoverText = t("wizard.err.discoverFailed");
        }
        state.discoverKind = "error";
        return;
      }
      var models = Array.isArray(data.models) ? data.models : [];
      state.modelChips = models.map(function (m) { return m && m.id ? m.id : String(m); });
      state.discovered = state.modelChips.slice();
      if (data.fallback) {
        state.discoverText = t("wizard.discover.fallback");
        state.discoverKind = "warn";
      } else if (state.modelChips.length) {
        state.discoverText = t("wizard.discover.count", { n: state.modelChips.length });
        state.discoverKind = "ok";
      } else {
        state.discoverText = t("wizard.discover.empty");
        state.discoverKind = "warn";
      }
      if (!state.model && state.modelChips.length) {
        state.model = state.modelChips[0];
        var mi = $("wiz-model");
        if (mi) mi.value = state.model;
      }
    }).catch(function (e) {
      state.discoverText = t("wizard.err.network");
      state.discoverKind = "error";
      if (typeof softFail === "function") softFail("wizardDiscover", e);
    }).then(function () {
      if (btn) btn.disabled = false;
      renderStep2(false);
    });
  }

  function testConnection() {
    var base = ($("wiz-base-url") && $("wiz-base-url").value || state.baseUrl || "").trim();
    var key = ($("wiz-api-key") && $("wiz-api-key").value || "").trim();
    var model = ($("wiz-model") && $("wiz-model").value || "").trim();
    state.baseUrl = base;
    state.apiKey = key;
    state.model = model;
    if (!base) {
      state.testText = t("wizard.needBase");
      state.testKind = "error";
      renderStep2(false);
      return;
    }
    if (!validBase(base)) {
      state.testText = t("wizard.invalidBase");
      state.testKind = "error";
      renderStep2(false);
      return;
    }
    state.testing = true;
    state.testKind = "loading";
    state.testText = t("wizard.testing");
    renderStep2(false);
    jsonFetch("/api/setup/test", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ base_url: base, api_key: key, model: model, wire_api: state.wire })
    }).then(function (r) {
      var data = r.data || {};
      if (r.status >= 400 || data.ok !== true) {
        var code = data.error || data.code || "generic";
        state.testText = testErrorText(code, data.status);
        state.testKind = "error";
        return;
      }
      if (Array.isArray(data.models) && data.models.length) {
        state.modelChips = data.models.slice();
        state.discovered = data.models.slice();
      }
      if (data.success) {
        if (data.models && data.models.length && data.models.length > 1) {
          state.testText = t("wizard.test.okModels", { n: data.models.length });
        } else {
          state.testText = t("wizard.test.ok");
        }
        state.testKind = "ok";
        if (!state.model && data.models && data.models.length) {
          state.model = data.models[0];
          var mi = $("wiz-model");
          if (mi) mi.value = state.model;
        }
      } else {
        state.testText = testErrorText(data.code || "generic", data.status);
        state.testKind = "error";
      }
    }).catch(function (e) {
      state.testText = t("wizard.err.network");
      state.testKind = "error";
      if (typeof softFail === "function") softFail("wizardTestConnection", e);
    }).then(function () {
      state.testing = false;
      renderStep2(false);
    });
  }

  // ---- step 3: workspace + safety -----------------------------------------
  function renderFolderBrowser() {
    var box = $("wiz-folder-browser");
    if (!box) return;
    box.classList.toggle("hidden", !state.folder.open);
    if (!state.folder.open) return;
    var pathEl = $("wiz-folder-path");
    var listEl = $("wiz-folder-list");
    var upBtn = $("wiz-folder-up");
    var useBtn = $("wiz-folder-use");
    if (pathEl) pathEl.textContent = state.folder.path || "";
    if (upBtn) upBtn.disabled = !state.folder.parent || state.folder.loading;
    if (useBtn) {
      useBtn.disabled = !state.folder.usable || state.folder.loading;
      useBtn.title = state.folder.usable ? "" : t("wizard.folder.root");
    }
    if (!listEl) return;
    listEl.textContent = "";
    if (state.folder.loading) {
      var loading = document.createElement("div");
      loading.className = "wizard-folder-empty";
      loading.textContent = t("wizard.folder.loading");
      listEl.appendChild(loading);
      return;
    }
    if (state.folder.error) {
      var errEl = document.createElement("div");
      errEl.className = "wizard-folder-empty error";
      errEl.textContent = t("wizard.folder.error");
      listEl.appendChild(errEl);
      return;
    }
    if (!state.folder.dirs.length) {
      var empty = document.createElement("div");
      empty.className = "wizard-folder-empty";
      empty.textContent = t("wizard.folder.empty");
      listEl.appendChild(empty);
      return;
    }
    state.folder.dirs.forEach(function (d) {
      var row = document.createElement("button");
      row.type = "button";
      row.className = "wizard-folder-row";
      row.textContent = d.name;
      row.addEventListener("click", function () { loadFolders(d.path); });
      listEl.appendChild(row);
    });
  }

  function loadFolders(path) {
    state.folder.open = true;
    state.folder.loading = true;
    state.folder.error = "";
    renderFolderBrowser();
    var url = "/api/setup/folders" + (path ? "?path=" + encodeURIComponent(path) : "");
    return jsonFetch(url).then(function (r) {
      var data = r.data || {};
      state.folder.loading = false;
      if (!data.ok) {
        state.folder.error = data.error || "read_failed";
        renderFolderBrowser();
        return;
      }
      state.folder.path = data.path || "";
      state.folder.parent = data.parent || null;
      state.folder.usable = !!data.usable;
      state.folder.dirs = Array.isArray(data.dirs) ? data.dirs : [];
      renderFolderBrowser();
    }).catch(function (e) {
      state.folder.loading = false;
      state.folder.error = "network";
      renderFolderBrowser();
      if (typeof softFail === "function") softFail("wizardLoadFolders", e);
    });
  }

  function renderStep3() {
    var input = $("wiz-workspace");
    if (input && state.workspaceLoaded) input.value = state.workspace || "";
    setStatus($("wizard-save-status"), state.saveText, state.saveKind);
    var finish = $("wizard-finish");
    if (finish) finish.disabled = !!state.saving;
    var modes = document.querySelectorAll("#wizard-mode-list .wizard-mode");
    for (var i = 0; i < modes.length; i += 1) {
      var radio = modes[i].querySelector ? modes[i].querySelector("input[type=radio]") : null;
      var on = radio && radio.value === state.safetyMode;
      modes[i].classList.toggle("selected", !!on);
      if (radio && on && !radio.checked) radio.checked = true;
    }
    renderFolderBrowser();
  }

  function loadWorkspace() {
    if (state.workspaceLoading) return;
    state.workspaceLoading = true;
    return jsonFetch("/api/settings").then(function (r) {
      var s = r.data || {};
      var existing = typeof s.workspace === "string" ? s.workspace : "";
      return jsonFetch("/api/setup/folders" + (existing ? "?path=" + encodeURIComponent(existing) : "")).then(function (fr) {
        var data = fr.data || {};
        if (existing) state.workspace = existing;
        else if (data.ok) state.workspace = data.home || data.path || "";
      }).catch(function () {
        if (existing) state.workspace = existing;
      });
    }).catch(function (e) {
      if (typeof softFail === "function") softFail("wizardLoadWorkspace", e);
    }).then(function () {
      state.workspaceLoading = false;
      state.workspaceLoaded = true;
      renderStep3();
    });
  }

  // ---- navigation + finish -------------------------------------------------
  function go(step) {
    state.step = step;
    ["1", "2", "3"].forEach(function (n) {
      var el = $("wizard-step-" + n);
      if (el) el.classList.toggle("hidden", String(step) !== n);
    });
    var dots = document.querySelectorAll(".wizard-dot");
    for (var i = 0; i < dots.length; i += 1) {
      var n = parseInt(dots[i].getAttribute("data-step"), 10);
      dots[i].classList.toggle("active", n === step);
      dots[i].classList.toggle("done", n < step);
    }
    if (step === 1) renderStep1();
    if (step === 2) renderStep2(true);
    if (step === 3) {
      if (!state.workspaceLoaded) loadWorkspace();
      else renderStep3();
    }
  }

  function nextFrom1() {
    if (state.mode === "local") {
      if (!state.selectedLocal) {
        setStatus($("wizard-local-status"), t("wizard.needLocal"), "error");
        return;
      }
      state.baseUrl = (state.selectedLocal.base_url || state.baseUrl || "").trim();
      if (!state.model) {
        var models = Array.isArray(state.selectedLocal.models) ? state.selectedLocal.models : [];
        if (models.length) state.model = models[0];
      }
    }
    go(2);
  }

  function nextFrom2() {
    var base = ($("wiz-base-url") && $("wiz-base-url").value || "").trim();
    var key = ($("wiz-api-key") && $("wiz-api-key").value || "").trim();
    var model = ($("wiz-model") && $("wiz-model").value || "").trim();
    state.baseUrl = base;
    state.apiKey = key;
    state.model = model;
    if (!base) {
      state.testText = t("wizard.needBase");
      state.testKind = "error";
      renderStep2(false);
      return;
    }
    if (!validBase(base)) {
      state.testText = t("wizard.invalidBase");
      state.testKind = "error";
      renderStep2(false);
      return;
    }
    if (!model) {
      state.testText = t("wizard.needModel");
      state.testKind = "error";
      renderStep2(false);
      return;
    }
    go(3);
  }

  function doFinish() {
    var wsInput = $("wiz-workspace");
    if (wsInput) state.workspace = wsInput.value.trim();
    if (!state.workspace) {
      state.saveText = t("wizard.workspace.choose");
      state.saveKind = "error";
      renderStep3();
      return;
    }
    if (!state.baseUrl || !state.model) {
      state.saveText = t("wizard.err.saveFailed");
      state.saveKind = "error";
      renderStep3();
      return;
    }
    if (state.saving) return;
    state.saving = true;
    state.saveText = t("wizard.saving");
    state.saveKind = "loading";
    renderStep3();
    var body = buildFinishBody(state);
    jsonFetch("/api/settings", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    }).then(function (r) {
      var data = r.data || {};
      if (r.status >= 400 || data.ok !== true) {
        var code = data.error || "save_failed";
        if (code === "bad_workspace") state.saveText = t("wizard.err.badWorkspace");
        else if (code === "api_key_masked") state.saveText = t("wizard.err.maskedKey");
        else if (code === "config_parse_failed") state.saveText = t("wizard.err.configBroken");
        else state.saveText = t("wizard.err.saveFailed");
        state.saveKind = "error";
        return false;
      }
      state.saveText = "";
      state.saveKind = "";
      hideWizard();
      var warning = (data.warnings && data.warnings.length) ? data.warnings[0] : "";
      showToast(warning || t("wizard.saved"), warning ? 9000 : 4000);
      try { localStorage.removeItem("close-wizard-skipped"); } catch (e) {}
      return true;
    }).catch(function (e) {
      state.saveText = t("wizard.err.network");
      state.saveKind = "error";
      if (typeof softFail === "function") softFail("wizardFinish", e);
      return false;
    }).then(function () {
      state.saving = false;
      renderStep3();
    });
  }

  function openWizard() {
    state = blankState();
    var area = $("wizard-area");
    if (area) area.classList.remove("hidden");
    bind();
    go(1);
    probeLocal();
  }

  function hideWizard() {
    var area = $("wizard-area");
    if (area) area.classList.add("hidden");
  }

  function skipWizard() {
    try { localStorage.setItem("close-wizard-skipped", "1"); } catch (e) {}
    hideWizard();
    if (typeof showToast === "function") showToast(t("wizard.skipped"), 4000);
  }

  function maybeShowWizard() {
    var skipped = false;
    try { skipped = localStorage.getItem("close-wizard-skipped") === "1"; } catch (e) {}
    if (skipped) return;
    jsonFetch("/api/settings").then(function (r) {
      var s = r.data || {};
      if (s.needs_setup === true) openWizard();
    }).catch(function (e) {
      if (typeof softFail === "function") softFail("maybeShowWizard", e);
    });
  }

  function bind() {
    if (bound) return;
    bound = true;
    var skip = $("wizard-skip");
    if (skip) skip.addEventListener("click", skipWizard);
    var retry = $("wizard-local-retry");
    if (retry) retry.addEventListener("click", function () { probeLocal(); });
    var customCard = $("wizard-src-custom");
    if (customCard) customCard.addEventListener("click", selectCustom);
    var next1 = $("wizard-next-1");
    if (next1) next1.addEventListener("click", nextFrom1);
    var back2 = $("wizard-back-2");
    if (back2) back2.addEventListener("click", function () { go(1); });
    var next2 = $("wizard-next-2");
    if (next2) next2.addEventListener("click", nextFrom2);
    var back3 = $("wizard-back-3");
    if (back3) back3.addEventListener("click", function () { go(2); });
    var finish = $("wizard-finish");
    if (finish) finish.addEventListener("click", doFinish);
    var testBtn = $("wizard-test");
    if (testBtn) testBtn.addEventListener("click", testConnection);
    var discoverBtn = $("wizard-refresh-models");
    if (discoverBtn) discoverBtn.addEventListener("click", discoverModels);
    var baseInput = $("wiz-base-url");
    if (baseInput) baseInput.addEventListener("input", function () {
      state.baseUrl = baseInput.value;
      state.testText = "";
      state.testKind = "";
      setStatus($("wizard-test-status"), "", "");
    });
    var keyInput = $("wiz-api-key");
    if (keyInput) keyInput.addEventListener("input", function () {
      state.apiKey = keyInput.value;
      state.testText = "";
      state.testKind = "";
      setStatus($("wizard-test-status"), "", "");
    });
    var modelInput = $("wiz-model");
    if (modelInput) modelInput.addEventListener("input", function () {
      state.model = modelInput.value;
      state.testText = "";
      state.testKind = "";
      setStatus($("wizard-test-status"), "", "");
    });
    var wsInput = $("wiz-workspace");
    if (wsInput) wsInput.addEventListener("input", function () { state.workspace = wsInput.value; });
    var browse = $("wiz-workspace-browse");
    if (browse) browse.addEventListener("click", function () { loadFolders(state.workspace || ""); });
    var folderUp = $("wiz-folder-up");
    if (folderUp) folderUp.addEventListener("click", function () {
      if (state.folder.parent) loadFolders(state.folder.parent);
    });
    var folderUse = $("wiz-folder-use");
    if (folderUse) folderUse.addEventListener("click", function () {
      if (!state.folder.usable || !state.folder.path) return;
      state.workspace = state.folder.path;
      var input = $("wiz-workspace");
      if (input) input.value = state.workspace;
      state.folder.open = false;
      renderFolderBrowser();
    });
    var folderClose = $("wiz-folder-close");
    if (folderClose) folderClose.addEventListener("click", function () {
      state.folder.open = false;
      renderFolderBrowser();
    });
    var modes = document.querySelectorAll("#wizard-mode-list input[type=radio]");
    for (var i = 0; i < modes.length; i += 1) {
      modes[i].addEventListener("change", function (ev) {
        var el = ev && ev.target;
        if (el && el.value) state.safetyMode = el.value === "cautious" ? "cautious" : "smart";
        renderStep3();
      });
    }
  }

  window.CloseWizard = {
    open: openWizard,
    close: hideWizard,
    skip: skipWizard,
    maybeShow: maybeShowWizard,
    buildFinishBody: buildFinishBody,
    testErrorText: testErrorText,
    state: function () { return state; }
  };

  function init() {
    bind();
    maybeShowWizard();
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
