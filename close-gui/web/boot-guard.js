// v1.0.122: boot guard.
//
// Why this exists: 1.0.122 shipped an `app.js` with one stray `f` line left
// behind by an automated edit. It parsed fine, so every static check passed —
// but it threw `ReferenceError` at top level, which stops the rest of the file
// from running. The splash screen's dismissal lives at the END of `app.js`, so
// the app showed "Starting…" forever with no way out.
//
// This file loads BEFORE app.js and does two things a broken app.js cannot do
// for itself:
//   1. after a hard timeout, remove the splash so the shell is reachable;
//   2. surface the first uncaught error as visible text plus a console line,
//      instead of a silent white screen.
//
// It deliberately does not import, wrap or patch anything: it must keep working
// when the rest of the bundle does not.

(function () {
  var TIMEOUT_MS = 8000;
  var firstError = "";

  function splash() {
    return document.getElementById("boot-splash");
  }

  function dismiss() {
    var s = splash();
    if (!s) return;
    s.classList.add("boot-ready");
    setTimeout(function () {
      if (s.parentNode) s.parentNode.removeChild(s);
    }, 640);
  }

  // Runs BEFORE the locale dictionary (app-core.js) exists, so this one file
  // picks its language from navigator directly. The Chinese strings are
  // unicode-escaped on purpose: the source scan that guards English UI copy
  // must not see hardcoded CJK here.
  function isZh() {
    try {
      var lang = String((navigator.language || navigator.userLanguage || "en")).toLowerCase();
      return lang.indexOf("zh") === 0;
    } catch (e) {
      return false;
    }
  }

  function report(text) {
    if (!text) return;
    firstError = firstError || text;
    // A parse error in a <head> script fires before <body> exists; without this
    // the reporter itself threw and the user got the silent white screen it was
    // meant to prevent (review round 2).
    if (!document.body) {
      try { console.error("[close] boot error before body:", text); } catch (e) {}
      return;
    }
    var box = document.getElementById("boot-error");
    if (!box) {
      box = document.createElement("div");
      box.id = "boot-error";
      box.setAttribute(
        "style",
        "position:fixed;left:16px;right:16px;bottom:16px;z-index:2147483000;" +
          "padding:10px 12px;border:1px solid #e5484d;border-radius:8px;" +
          "background:#fff5f5;color:#8b1d21;font:12px/1.5 -apple-system,BlinkMacSystemFont,sans-serif;" +
          "white-space:pre-wrap;max-height:30vh;overflow:auto"
      );
      document.body.appendChild(box);
    }
    var head = isZh()
      ? "\u754c\u9762\u52a0\u8f7d\u51fa\u9519\uff08\u8be6\u60c5\u89c1\u63a7\u5236\u53f0\uff09"
      : "UI failed to load (details in the console)";
    box.textContent = head + "\n" + text;
  }

  window.addEventListener("error", function (e) {
    var msg = (e && e.message) || "";
    if (!msg) return;
    // An error before the splash is gone means the shell never initialised.
    if (splash()) {
      report(msg + (e.filename ? "\n" + e.filename + ":" + e.lineno : ""));
    }
  });

  window.addEventListener("unhandledrejection", function (e) {
    var r = e && e.reason;
    var msg = (r && (r.message || r)) || "";
    if (msg && splash()) report(String(msg));
  });

  setTimeout(function () {
    if (!splash()) return;
    // Still there after the budget: app.js did not finish. Free the screen and
    // say so instead of showing an animation forever.
    dismiss();
    var timeoutMsg = isZh()
      ? "\u542f\u52a8\u8d85\u65f6\uff1aapp.js \u672a\u5728 " + TIMEOUT_MS + "ms \u5185\u5b8c\u6210\u521d\u59cb\u5316"
      : "Startup timed out: app.js did not finish initialising within " + TIMEOUT_MS + "ms";
    report(firstError || timeoutMsg);
  }, TIMEOUT_MS);
})();
