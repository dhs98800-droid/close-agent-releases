// image-settings.js — the image-generation panel (v3.0 R2-E).
//
// Its own file on purpose: the panel talks to its own endpoint (/api/image),
// keeps its own save button, and must never touch the chat provider config. A
// separate module is the cheapest way to guarantee "independent" stays true.
//
// The key is write-only from the UI's point of view: the server reports
// `has_key` and never the value, so this file never stores or echoes one.
(function () {
  "use strict";

  function byId(id) { return document.getElementById(id); }

  function status(text, isErr) {
    var el = byId("image-status");
    if (!el) return;
    el.textContent = text || "";
    el.style.color = isErr ? "var(--err, #c0392b)" : "";
  }

  function load() {
    fetch(apiUrl("/api/image"), { cache: "no-store" })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        // v3.0.6 (I-37): a failed read used to return silently, so the panel
        // kept showing the previous values as if they were the saved ones.
        if (!d || !d.ok) { status(t("image.readFailed"), true); return; }
        if (byId("image-base-url")) byId("image-base-url").value = d.base_url || "";
        if (byId("image-model")) byId("image-model").value = d.model || "";
        if (byId("image-size")) byId("image-size").value = d.size || "";
        var key = byId("image-api-key");
        if (key) key.value = "";
        var state = byId("image-key-state");
        if (state) state.textContent = d.has_key ? t("image.keySaved") : t("image.keyMissing");
        status(d.configured ? t("image.configured") : t("image.notConfigured"), false);
      })
      .catch(function () { status(t("image.readFailed"), true); });
  }

  function save() {
    var body = {
      base_url: (byId("image-base-url") || {}).value || "",
      model: (byId("image-model") || {}).value || "",
      size: (byId("image-size") || {}).value || ""
    };
    var key = (byId("image-api-key") || {}).value || "";
    if (key.trim()) body.api_key = key.trim();
    fetch(apiUrl("/api/image"), {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body)
    })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        if (d && d.ok) {
          status(t("image.saved"), false);
          var k = byId("image-api-key");
          if (k) k.value = "";
          load();
        } else {
          status((d && d.message) || t("image.saveFailed"), true);
        }
      })
      .catch(function (e) { status(t("image.saveFailedDetail", { err: e.message }), true); });
  }

  function test() {
    status(t("image.testing"), false);
    fetch(apiUrl("/api/image/test"), { method: "POST" })
      .then(function (r) { return r.json(); })
      .then(function (d) {
        if (!d) return status(t("image.testFailed"), true);
        if (d.result) status(d.reason || t("image.testOk"), false);
        else status(d.reason || t("image.testBad"), true);
      })
      .catch(function (e) { status(t("image.testFailedDetail", { err: e.message }), true); });
  }

  function init() {
    var saveBtn = byId("image-save");
    if (saveBtn) saveBtn.addEventListener("click", save);
    var testBtn = byId("image-test");
    if (testBtn) testBtn.addEventListener("click", test);
    // The pane is inside the settings drawer: refresh when it is shown.
    Array.prototype.forEach.call(document.querySelectorAll('.settings-tab[data-tab="image"]'), function (b) {
      b.addEventListener("click", load);
    });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
