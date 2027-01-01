// v5.3.1: Settings > General language dictionary controls (schema v1, docs/i18n.md).
// English is built in; importing a dictionary stores it under the user config
// folder, enables it on the server, and reloads the page dictionary in place.
(function () {
  function $(id) { return document.getElementById(id); }
  function tr(key, vars, fallback) { return (typeof t === "function") ? t(key, vars) : (fallback || key); }
  function setStatus(text, isErr) {
    var el = $("i18n-status");
    if (!el) return;
    el.textContent = text || "";
    el.style.color = isErr ? "#c0392b" : "";
  }
  function render(st) {
    var cur = $("i18n-current");
    if (!cur) return;
    if (!st || !st.ok) { cur.textContent = ""; return; }
    if (st.active) cur.textContent = tr("i18n.current", { name: st.name, locale: st.locale, keys: st.keys }, st.name);
    else cur.textContent = tr("i18n.builtin", "English (built in)");
    if (st.error) setStatus(tr("i18n.failed", { error: st.error }), true);
    var resetBtn = $("i18n-reset-btn");
    if (resetBtn) resetBtn.disabled = !st.active;
    renderInstalled(st);
  }
  // The installed dictionaries are listed so the GUI can enable one, which is
  // what `close lang use <name>` and the TUI `/language use <name>` do. The
  // three front ends offer the same operations.
  function renderInstalled(st) {
    var box = $("i18n-installed");
    if (!box) {
      // The container is created here so the panel works even when the page
      // does not carry the element.
      var controls = document.querySelector(".i18n-controls");
      if (!controls) return;
      box = document.createElement("div");
      box.id = "i18n-installed";
      box.className = "i18n-installed";
      controls.appendChild(box);
    }
    box.textContent = "";
    var installed = (st && st.installed) || [];
    if (!installed.length) {
      var empty = document.createElement("div");
      empty.className = "i18n-installed-empty";
      empty.textContent = tr("i18n.none", "No dictionary installed yet.");
      box.appendChild(empty);
      return;
    }
    var head = document.createElement("div");
    head.className = "i18n-installed-head";
    head.textContent = tr("i18n.installed", "Installed dictionaries");
    box.appendChild(head);
    installed.forEach(function (item) {
      var row = document.createElement("div");
      row.className = "i18n-installed-row";
      var label = document.createElement("span");
      label.className = "i18n-installed-name";
      label.textContent = item.name + " (" + item.locale + ", " + item.keys + " keys)";
      row.appendChild(label);
      if (st.active && item.name === st.name) {
        var current = document.createElement("span");
        current.className = "i18n-installed-active";
        current.textContent = tr("i18n.current", { name: item.name, locale: item.locale, keys: item.keys }, item.name);
        row.appendChild(current);
      } else {
        var btn = document.createElement("button");
        btn.type = "button";
        btn.className = "btn-ghost sm";
        btn.textContent = tr("i18n.enable", "Enable");
        btn.setAttribute("data-i18n-dictionary", item.name);
        btn.addEventListener("click", function () { activate(item.name); });
        row.appendChild(btn);
      }
      box.appendChild(row);
    });
  }
  function activate(name) {
    if (typeof fetch !== "function") return;
    fetch(apiUrl("/api/i18n/activate"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ name: name })
    }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (body) { return { ok: r.ok, body: body }; });
    }).then(function (res) {
      if (!res.ok || !res.body || !res.body.ok) {
        var detail = (res.body && (res.body.message || res.body.error)) || "activate failed";
        setStatus(tr("i18n.activatedFailed", { name: name, error: detail }), true);
        return;
      }
      afterChange(tr("i18n.activated", { name: name }, "Dictionary enabled."));
    }).catch(function (e) {
      setStatus(tr("i18n.failed", { error: String((e && e.message) || e) }), true);
    });
  }
  function refreshStatus() {
    if (typeof fetch !== "function") return Promise.resolve(null);
    return fetch(apiUrl("/api/i18n/status")).then(function (r) { return r.ok ? r.json() : null; })
      .then(function (st) { render(st); return st; }).catch(function () { return null; });
  }
  function afterChange(message) {
    if (window.CloseUiLang && typeof window.CloseUiLang.refresh === "function") window.CloseUiLang.refresh();
    refreshStatus();
    if (message) setStatus(message, false);
  }
  function errorText(body, fallback) {
    if (!body) return fallback;
    if (typeof body.message === "string" && body.message) return body.message;
    if (body.error && typeof body.error === "string") return body.error;
    if (body.error && typeof body.error.message === "string") return body.error.message;
    return fallback;
  }
  function bindExport() {
    var btn = $("i18n-export-btn");
    if (!btn) return;
    btn.addEventListener("click", function () {
      fetch(apiUrl("/api/i18n/export")).then(function (r) {
        return r.ok ? r.blob() : Promise.reject(new Error("HTTP " + r.status));
      }).then(function (blob) {
        if (typeof URL === "undefined" || typeof URL.createObjectURL !== "function") return;
        var url = URL.createObjectURL(blob);
        var a = document.createElement("a");
        a.href = url;
        a.download = "close-agent-en.json";
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(function () { URL.revokeObjectURL(url); }, 1000);
      }).catch(function (e) {
        setStatus(tr("i18n.failed", { error: String((e && e.message) || e) }), true);
      });
    });
  }
  function bindImport() {
    var input = $("i18n-import-input");
    if (!input) return;
    input.addEventListener("change", function () {
      var file = input.files && input.files[0];
      if (!file) return;
      var name = String(file.name || "custom").replace(/\.json$/i, "").replace(/[^A-Za-z0-9._-]/g, "-");
      var reader = new FileReader();
      reader.onload = function () {
        var parsed;
        try { parsed = JSON.parse(String(reader.result || "")); }
        catch (e) { setStatus(tr("i18n.failed", { error: "not valid JSON" }), true); input.value = ""; return; }
        fetch(apiUrl("/api/i18n/import"), {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ name: name, activate: true, dictionary: parsed })
        }).then(function (r) {
          return r.json().catch(function () { return {}; }).then(function (body) { return { ok: r.ok, body: body }; });
        }).then(function (res) {
          if (!res.ok || !res.body || !res.body.ok) {
            setStatus(tr("i18n.failed", { error: errorText(res.body, "import failed") }), true);
            return;
          }
          afterChange(tr("i18n.imported", { name: res.body.name || name }, "Imported"));
        }).catch(function (e) {
          setStatus(tr("i18n.failed", { error: String((e && e.message) || e) }), true);
        });
        input.value = "";
      };
      reader.readAsText(file);
    });
  }
  function bindReset() {
    var btn = $("i18n-reset-btn");
    if (!btn) return;
    btn.addEventListener("click", function () {
      fetch(apiUrl("/api/i18n/reset"), { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" })
        .then(function (r) { return r.json().catch(function () { return {}; }); })
        .then(function () { afterChange(tr("i18n.resetDone", "Restored the built-in English dictionary.")); })
        .catch(function (e) {
          setStatus(tr("i18n.failed", { error: String((e && e.message) || e) }), true);
        });
    });
  }
  function bind() { bindExport(); bindImport(); bindReset(); refreshStatus(); }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", bind);
  else bind();
  window.CloseI18nPanel = { refresh: refreshStatus };
})();
