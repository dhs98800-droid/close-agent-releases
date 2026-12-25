// v3.2 — Services & plugins status panel (Settings -> Services).
// Reads GET /api/services and renders the service registry, service-plugin
// lifecycle states, profile/bundle/patch layers and config HMR status.
// Reload now posts /api/profile/reload. Uses the shared i18n + escaping
// helpers from app-core.js (loaded before this file).
(function () {
  var rootEl = null;
  var bound = false;

  function panelT(key) {
    return typeof t === "function" ? t(key) : key;
  }
  function panelEsc(value) {
    if (typeof escapeHtml === "function") return escapeHtml(String(value == null ? "" : value));
    return String(value == null ? "" : value).replace(/[&<>"']/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
    });
  }
  function panelUrl(path) {
    return typeof apiUrl === "function" ? apiUrl(path) : path;
  }

  function detailText(svc) {
    var d = svc && svc.detail;
    if (!d) return "";
    if (Array.isArray(d.provider_ids)) {
      return panelT("services.colProvider") + ": " + d.provider_ids.join(", ");
    }
    if (typeof d.tool_count === "number") {
      var parts = [String(d.tool_count) + " " + panelT("services.services")];
      if (typeof d.exposed_count === "number") parts.push(panelT("services.exposed") + " " + d.exposed_count);
      if (Array.isArray(d.servers)) parts.push(panelT("services.servers") + " " + d.servers.length);
      return parts.join(", ");
    }
    if (typeof d.mode === "string") {
      return d.mode + " @ " + (d.workspace || "");
    }
    if (typeof d.backend === "string") {
      return d.backend + (Array.isArray(d.keys) ? " (" + d.keys.length + " " + panelT("services.keysCount") + ")" : "");
    }
    if (typeof d.pending_count === "number") {
      return d.pending_count + " " + panelT("services.pending");
    }
    if (Array.isArray(d.entries)) {
      return d.entries.length + " " + panelT("services.installedCount");
    }
    return "";
  }

  function tableHtml(headers, rows) {
    var html = '<table style="width:100%;border-collapse:collapse;font-size:12px;margin-top:6px">';
    html += "<thead><tr>";
    for (var i = 0; i < headers.length; i++) {
      html += '<th style="text-align:left;padding:4px 6px;border-bottom:1px solid var(--line);font-weight:600">' + panelEsc(headers[i]) + "</th>";
    }
    html += "</tr></thead><tbody>";
    for (var r = 0; r < rows.length; r++) {
      html += "<tr>";
      for (var c = 0; c < rows[r].length; c++) {
        html += '<td style="padding:4px 6px;border-bottom:1px solid var(--edge);vertical-align:top">' + rows[r][c] + "</td>";
      }
      html += "</tr>";
    }
    html += "</tbody></table>";
    return html;
  }

  // v4.1.0: installed skill packs + their routing metadata (/api/skills).
  function skillsCard(skillsData) {
    if (!skillsData || skillsData.ok === false) return "";
    var skills = skillsData.skills || [];
    var route = skillsData.route || {};
    var sourceKey = { bundled: "skills.sourceBundled", project: "skills.sourceProject", installed: "skills.sourceInstalled" };
    var html = '<div class="settings-card">';
    html += '<div class="settings-sec-label">' + panelEsc(panelT("skills.title")) + " (" + skills.length + ")</div>";
    var routeMode = route.enabled === false ? panelT("common.off") : (route.mode || "hint");
    var routeLine = panelT("skills.route") + ": " + routeMode
      + (route.threshold != null ? " · threshold " + route.threshold : "");
    html += '<div class="set-desc">' + panelEsc(routeLine) + "</div>";
    if (skills.length === 0) {
      html += '<div class="set-desc">' + panelEsc(panelT("skills.none")) + "</div>";
    } else {
      html += tableHtml(
        [panelT("skills.colName"), panelT("skills.colDescription"), panelT("skills.colTriggers"), panelT("skills.colWhen")],
        skills.map(function (s) {
          var src = sourceKey[s.source] ? panelT(sourceKey[s.source]) : (s.source || "");
          var trig = Array.isArray(s.triggers) && s.triggers.length ? s.triggers.join(", ") : "-";
          return [
            "<strong>" + panelEsc(s.name || "") + '</strong><br><span style="opacity:.65">' + panelEsc(src) + "</span>",
            panelEsc(s.description || ""),
            panelEsc(trig),
            panelEsc(s.when_to_use || "-"),
          ];
        })
      );
    }
    html += "</div>";
    return html;
  }

  function render(data, skillsData) {
    var el = document.getElementById("services-root");
    if (!el) return;
    var services = data.services || [];
    var plugins = data.plugins || [];
    var profile = data.profile || {};
    var hmr = data.hmr || {};
    var installed = [];
    for (var s = 0; s < services.length; s++) {
      if (services[s].name === "plugins" && services[s].detail && Array.isArray(services[s].detail.entries)) {
        installed = services[s].detail.entries;
      }
    }

    var html = "";
    html += '<div class="settings-card">';
    html += '<div class="settings-sec-label">' + panelEsc(panelT("services.hmr")) + "</div>";
    html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.hmrRunning")) + "</div><div>"
      + panelEsc(hmr.running ? panelT("common.on") : panelT("common.off")) + "</div></div>";
    html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.reloadCount")) + "</div><div>"
      + panelEsc(hmr.reloads == null ? 0 : hmr.reloads) + " / " + panelEsc(hmr.failures == null ? 0 : hmr.failures)
      + " (" + panelEsc(panelT("services.failureCount")) + ")</div></div>";
    if (hmr.last_error) {
      html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.lastError")) + '</div><div style="color:var(--err);word-break:break-word">' + panelEsc(hmr.last_error) + "</div></div>";
    }
    if (Array.isArray(hmr.watched_paths)) {
      html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.watched")) + "</div><div>"
        + panelEsc(hmr.watched_paths.length) + "</div></div>";
    }
    html += '<div class="set-row">'
      + '<button id="services-refresh-btn" type="button" class="btn-ghost">' + panelEsc(panelT("services.refresh")) + "</button> "
      + '<button id="services-reload-btn" type="button" class="btn-primary">' + panelEsc(panelT("services.reload")) + "</button>"
      + "</div></div>";

    html += '<div class="settings-card">';
    html += '<div class="settings-sec-label">' + panelEsc(panelT("services.services")) + " (" + services.length + ")</div>";
    if (services.length === 0) {
      html += '<div class="set-desc">' + panelEsc(panelT("services.none")) + "</div>";
    } else {
      html += tableHtml(
        [panelT("services.colName"), panelT("services.colProvider"), panelT("services.colDetail")],
        services.map(function (svc) {
          return [
            "<strong>" + panelEsc(svc.name) + "</strong>",
            panelEsc(svc.provider || "") + '<br><span style="opacity:.65">' + panelEsc(panelT("services.gen")) + " " + panelEsc(svc.generation == null ? 0 : svc.generation) + "</span>",
            panelEsc(detailText(svc)),
          ];
        })
      );
    }
    html += "</div>";

    html += '<div class="settings-card">';
    html += '<div class="settings-sec-label">' + panelEsc(panelT("services.plugins")) + " (" + plugins.length + ")</div>";
    if (plugins.length === 0) {
      html += '<div class="set-desc">' + panelEsc(panelT("services.none")) + "</div>";
    } else {
      html += tableHtml(
        [panelT("services.colName"), panelT("services.colState"), panelT("services.colRequires")],
        plugins.map(function (p) {
          var state = panelEsc(p.state || "");
          if (p.error) state += '<br><span style="color:var(--err)">' + panelEsc(p.error) + "</span>";
          var req = Array.isArray(p.requires) && p.requires.length ? p.requires.join(", ") : "-";
          return [
            "<strong>" + panelEsc(p.id) + '</strong><br><span style="opacity:.65">' + panelEsc(p.name || "") + "</span>",
            state,
            panelEsc(req),
          ];
        })
      );
    }
    html += "</div>";

    html += '<div class="settings-card">';
    html += '<div class="settings-sec-label">' + panelEsc(panelT("services.profile")) + " (" + panelEsc(profile.profile || "-") + ")</div>";
    if (profile.ok === false && profile.error) {
      html += '<div class="set-desc" style="color:var(--err)">' + panelEsc(profile.error) + "</div>";
    }
    if (Array.isArray(profile.bundles)) {
      html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.bundles")) + "</div><div>" + panelEsc(profile.bundles.join(", ") || "-") + "</div></div>";
    }
    if (Array.isArray(profile.layers)) {
      var layerRows = profile.layers.map(function (l) {
        return [
          panelEsc(l.kind || ""),
          panelEsc(l.label || ""),
          panelEsc(l.patches == null ? 0 : l.patches),
          panelEsc(l.path || ""),
        ];
      });
      html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.layers")) + "</div><div>"
        + tableHtml([panelT("services.colName"), panelT("services.colOrigin"), panelT("services.patches"), panelT("services.path")], layerRows) + "</div></div>";
    }
    if (Array.isArray(profile.rows)) {
      var pluginRows = profile.rows.filter(function (r) { return r.kind === "plugin"; });
      if (pluginRows.length) {
        html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.colEnabled")) + "</div><div>"
          + tableHtml(
            [panelT("services.colName"), panelT("services.colOrigin"), panelT("services.colEnabled")],
            pluginRows.map(function (r) {
              var checked = r.disabled ? "" : " checked";
              var toggle = '<input type="checkbox" class="svc-row-toggle" data-svc-id="'
                + panelEsc(r.id || "") + '" data-svc-name="' + panelEsc(r.name || "") + '"'
                + checked + ' title="' + panelEsc(panelT("services.colEnabled")) + '">';
              return [
                panelEsc(r.id || ""),
                panelEsc(r.name || ""),
                toggle + " " + panelEsc(r.disabled ? panelT("services.disabled") : panelT("common.on")),
              ];
            })
          ) + "</div></div>";
      }
    }
    if (Array.isArray(profile.skipped_bundles) && profile.skipped_bundles.length) {
      html += '<div class="set-row"><div class="set-name">' + panelEsc(panelT("services.skipped")) + "</div><div>";
      html += profile.skipped_bundles.map(function (sk) {
        return panelEsc((sk.bundle || "") + ": " + (sk.reason || ""));
      }).join("<br>");
      html += "</div></div>";
    }
    html += "</div>";

    if (installed.length) {
      html += '<div class="settings-card">';
      html += '<div class="settings-sec-label">' + panelEsc(panelT("services.installed")) + " (" + installed.length + ")</div>";
      html += tableHtml(
        [panelT("services.colName"), panelT("services.colState"), panelT("services.colProvider")],
        installed.map(function (e) {
          return [panelEsc(e.id || ""), panelEsc(e.status || ""), panelEsc((e.kind || "") + " " + (e.version || ""))];
        })
      );
      html += "</div>";
    }

    html += skillsCard(skillsData);

    el.innerHTML = html;
  }

  function loadServicesPanel() {
    var el = document.getElementById("services-root");
    if (!el) return;
    if (!el.innerHTML) {
      el.innerHTML = '<div class="set-desc">' + panelEsc(panelT("services.title")) + "...</div>";
    }
    Promise.all([
      fetch(panelUrl("/api/services")).then(function (r) { return r.json(); }),
      fetch(panelUrl("/api/skills"))
        .then(function (r) { return r.ok ? r.json() : null; })
        .catch(function () { return null; }),
    ])
      .then(function (res) {
        try { render(res[0], res[1]); } catch (e) {
          el.innerHTML = '<div class="set-desc" style="color:var(--err)">' + panelEsc(panelT("services.loadErr")) + ": " + panelEsc(e.message || e) + "</div>";
        }
      })
      .catch(function (e) {
        el.innerHTML = '<div class="set-desc" style="color:var(--err)">' + panelEsc(panelT("services.loadErr")) + ": " + panelEsc(e && e.message ? e.message : e) + "</div>";
      });
  }

  function bindPanel() {
    if (bound) return;
    rootEl = document.getElementById("services-root");
    if (!rootEl) return;
    bound = true;
    rootEl.addEventListener("click", function (ev) {
      var target = ev.target;
      if (!target || !target.closest) return;
      if (target.closest("#services-refresh-btn")) {
        loadServicesPanel();
        return;
      }
      if (target.closest("#services-reload-btn")) {
        fetch(panelUrl("/api/profile/reload"), { method: "POST" })
          .then(function (r) { return r.json(); })
          .then(function (data) {
            if (data && data.ok) {
              if (typeof showToast === "function") showToast(panelT("services.reloadOk"));
            } else {
              var msg = data && data.error ? data.error : panelT("services.reloadErr");
              if (typeof showToast === "function") showToast(panelT("services.reloadErr") + ": " + msg, 4000, true);
            }
            loadServicesPanel();
          })
          .catch(function (e) {
            if (typeof showToast === "function") showToast(panelT("services.reloadErr") + ": " + (e && e.message ? e.message : e), 4000, true);
          });
      }
    });
    rootEl.addEventListener("change", function (ev) {
      var target = ev.target;
      if (!target || !target.classList || !target.classList.contains("svc-row-toggle")) return;
      var id = target.getAttribute("data-svc-id") || "";
      var name = target.getAttribute("data-svc-name") || "";
      var enabled = !!target.checked;
      fetch(panelUrl("/api/services/plugin/toggle"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: id, name: name || null, enabled: enabled }),
      })
        .then(function (r) { return r.json(); })
        .then(function (data) {
          if (!data || !data.ok) {
            var msg = data && data.error ? data.error : panelT("services.reloadErr");
            if (typeof showToast === "function") showToast(panelT("services.reloadErr") + ": " + msg, 4000, true);
          }
          loadServicesPanel();
        })
        .catch(function (e) {
          if (typeof showToast === "function") showToast(panelT("services.reloadErr") + ": " + (e && e.message ? e.message : e), 4000, true);
          loadServicesPanel();
        });
    });
  }

  function initServicesPanel() {
    bindPanel();
    var tabs = document.querySelectorAll(".settings-tab");
    for (var i = 0; i < tabs.length; i++) {
      (function (tab) {
        if (tab.dataset && tab.dataset.tab === "services") {
          tab.addEventListener("click", function () {
            bindPanel();
            loadServicesPanel();
          });
        }
      })(tabs[i]);
    }
  }

  window.loadServicesPanel = loadServicesPanel;
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initServicesPanel);
  } else {
    initServicesPanel();
  }
})();
