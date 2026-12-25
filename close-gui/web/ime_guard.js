// v3.1.2: one IME composition guard for every keyboard handler.
//
// Chinese/Japanese/Korean input methods compose inside a text field before the
// text is committed. During that window the browser sends keydown events the
// user means for the candidate window: Enter confirms a candidate, Space picks
// one, digits choose an item, Esc cancels the composition. A shortcut handler
// that does not look sees those keys as commands: Enter submits half-written
// Chinese, Esc closes the drawer behind the candidate window, a single letter
// quits or toggles a panel.
//
// `e.isComposing` is not enough on every WebKit build: the confirming keydown
// can arrive with `isComposing === false` and `keyCode === 229`, and some
// builds dispatch the final keydown AFTER `compositionend` in the same task.
// So the guard combines:
//   * e.isComposing / keyCode 229 / which 229 / key "Process";
//   * a compositionstart .. compositionend tracker on `document` (capture);
//   * a one-tick release after compositionend, so the confirming key is still
//     treated as IME input, and a blur reset so a lost compositionend cannot
//     leave the guard stuck.
(function (root) {
  "use strict";
  var composing = false;
  var releaseTimer = 0;

  function clearRelease() {
    if (releaseTimer && typeof clearTimeout === "function") {
      clearTimeout(releaseTimer);
    }
    releaseTimer = 0;
  }

  function start() {
    composing = true;
    clearRelease();
  }

  function end() {
    clearRelease();
    if (typeof setTimeout !== "function") {
      composing = false;
      return;
    }
    releaseTimer = setTimeout(function () {
      composing = false;
      releaseTimer = 0;
    }, 0);
  }

  function reset() {
    composing = false;
    clearRelease();
  }

  function isImeEvent(e) {
    if (!e) return composing;
    if (e.isComposing === true) return true;
    if (e.keyCode === 229 || e.which === 229) return true;
    if (e.key === "Process" || e.key === "Unidentified") return true;
    return composing;
  }

  function bind(doc) {
    if (!doc || typeof doc.addEventListener !== "function" || doc.__closeImeBound) return;
    doc.__closeImeBound = true;
    doc.addEventListener("compositionstart", start, true);
    doc.addEventListener("compositionupdate", start, true);
    doc.addEventListener("compositionend", end, true);
  }

  if (typeof document !== "undefined") bind(document);
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("blur", reset);
  }

  var api = {
    isComposing: function (e) { return isImeEvent(e); },
    isActive: function () { return composing; },
    reset: reset,
    bind: bind,
    // composition event hooks (used by the DOM listeners above and by tests)
    start: start,
    end: end
  };
  root.CloseIme = api;
  root.isImeEvent = isImeEvent;
})(typeof window !== "undefined" ? window : this);
