// Close Agent — UI language switcher binding (v3.2).
// The selector lives in Settings -> General; the runtime lives in app-core.js
// (window.CloseUiLang). The choice is persisted by setUiLang and applyLang()
// re-renders every data-i18n* node, including this <select>'s option labels.
(function () {
  function syncSelector() {
    var sel = document.getElementById("set-ui-lang");
    if (sel && window.CloseUiLang) sel.value = window.CloseUiLang.get();
  }
  function bind() {
    var sel = document.getElementById("set-ui-lang");
    if (!sel) return;
    syncSelector();
    sel.addEventListener("change", function () {
      if (window.CloseUiLang) window.CloseUiLang.set(sel.value);
    });
    var settingsBtn = document.getElementById("settings-btn");
    if (settingsBtn) settingsBtn.addEventListener("click", function () {
      setTimeout(syncSelector, 0);
    });
  }
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", bind);
  } else {
    bind();
  }
  window.CloseUiLangSwitch = { sync: syncSelector };
})();
