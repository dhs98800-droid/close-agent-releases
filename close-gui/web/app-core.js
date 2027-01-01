// Close Agent — native Web GUI client (P10 RLQ single-dialog). Plain JS + EventSource.

window.onerror = function (msg, url, line, col, error) {
  try { console.error("Global Error:", msg, error); } catch (e) {}
  // v1.0.81: also feed the soft-failure channel so the link chip can react.
  try { softFail("window.onerror", error || msg); } catch (e3) {}
  try {
    var banner = document.getElementById("error-banner");
    if (!banner) {
      banner = document.createElement("div");
      banner.id = "error-banner";
      document.body.appendChild(banner);
    }
    banner.className = "error-banner";
    banner.textContent = "JS Error: " + (msg || "");
    clearTimeout(window._jsErrTimer);
    window._jsErrTimer = setTimeout(function () { banner.classList.add("hidden"); }, 6000);
  } catch (e2) {}
  return false;
};
window.addEventListener("unhandledrejection", function (e) {
  try { console.error("Unhandled promise rejection:", e.reason); } catch (e2) {}
  // v1.0.81: an unawaited promise that rejects is exactly the class of failure
  // that used to vanish. Record it.
  try { softFail("unhandled-rejection", e.reason); } catch (e3) {}
});

// v5.3.1: one built-in language - English. The English dictionary is the
// file web/lang/en.json (schema v1, docs/i18n.md); the server merges the active
// user dictionary over it and /api/i18n/bootstrap returns the effective
// strings for this page. Tests may preset UI_STRINGS.en before loading this
// slice; missing keys always fall back to the English value or the caller's
// default, and placeholders are substituted literally.
var UI_STRINGS = (typeof UI_STRINGS !== "undefined" && UI_STRINGS && UI_STRINGS.en) ? UI_STRINGS : { en: {} };
var UI_LANG_TAGS = { en: "en" };
function normalizeUiLang(_raw) { return "en"; }
function detectUiLang() { return "en"; }
var currentLang = "en";
function setUiLang(_code) { currentLang = "en"; applyLang(); return "en"; }
function applyI18nBootstrap(data) {
  // Accept either { strings: {...} } (the bootstrap API) or a raw dictionary
  // file { schema, locale, name, strings }. The strings map is already the
  // effective view: custom dictionary values with English fallback for keys
  // the custom dictionary does not define.
  if (data && data.strings && typeof data.strings === "object") {
    UI_STRINGS = { en: data.strings };
  }
  if (typeof document !== "undefined" && document.documentElement) {
    document.documentElement.setAttribute("lang", "en");
  }
}
function t(key, vars) {
  const dict = UI_STRINGS.en || {};
  let s;
  if (dict[key] !== undefined) s = dict[key];
  // workspace.js calls t("key", "Fallback") - a string second argument is a
  // DEFAULT, not interpolation vars. Without this, an untranslated key rendered
  // its raw name (e.g. "ws.retry") instead of the fallback.
  else if (typeof vars === "string") s = vars;
  else s = key;
  if (vars && typeof vars === "object") {
    Object.keys(vars).forEach(function (k) {
      // Split + join (not String.replace) so `$&`/`$1` in the value are literal.
      const parts = s.split(new RegExp("\\{" + k + "\\}", "g"));
      s = parts.join(String(vars[k]));
    });
  }
  return s;
}
function applyLang() {
  document.querySelectorAll("[data-i18n]").forEach(function (el) {
    const key = el.getAttribute("data-i18n");
    el.textContent = t(key);
  });
  document.querySelectorAll("[data-i18n-title]").forEach(function (el) {
    const key = el.getAttribute("data-i18n-title");
    el.setAttribute("title", t(key));
  });
  document.querySelectorAll("[data-i18n-placeholder]").forEach(function (el) {
    const key = el.getAttribute("data-i18n-placeholder");
    el.setAttribute("placeholder", t(key));
  });
  document.querySelectorAll("[data-i18n-aria-label]").forEach(function (el) {
    const key = el.getAttribute("data-i18n-aria-label");
    el.setAttribute("aria-label", t(key));
  });
  document.title = t("app.title");
  document.documentElement.setAttribute("lang", "en");
  refreshDynamicStrings();
  // v4.0.0 QA (F2): entries that build their own DOM at startup (the sidebar IA)
  // used to keep the old language after a switch. Rebuild them here and tell
  // every panel that injects static copy (close:langchange) to do the same.
  try {
    if (window.SidebarIA && typeof window.SidebarIA.render === "function") window.SidebarIA.render();
  } catch (e) {}
  try {
    var langEvt = null;
    if (typeof CustomEvent === "function") langEvt = new CustomEvent("close:langchange", { detail: { lang: currentLang } });
    else langEvt = { type: "close:langchange", detail: { lang: currentLang } };
    if (typeof document.dispatchEvent === "function") document.dispatchEvent(langEvt);
    else if (typeof document.dispatch === "function") document.dispatch("close:langchange", langEvt);
  } catch (e2) {}
  updateSendBtn();
}
window.CloseUiLang = {
  supported: ["en"],
  get: function () { return "en"; },
  set: setUiLang,
  detect: detectUiLang,
  normalize: normalizeUiLang,
  apply: applyLang,
  refresh: function () { return loadI18nDictionary(true); }
};
// --- DOM refs (P10 index.html) ---
const statusTextEl = document.getElementById("status-text");
const menuBtn = document.getElementById("menu-btn");
const chatTitleEl = document.getElementById("chat-title");
const subagentChip = document.getElementById("subagent-chip");
const subagentText = document.getElementById("subagent-text");
const changesChip = document.getElementById("changes-chip");
const settingsBtn = document.getElementById("settings-btn");
const sessionDrawer = document.getElementById("session-drawer");
const newSessionBtn = document.getElementById("new-session-btn");
const sessionListEl = document.getElementById("session-list");
const sessionEmptyEl = document.getElementById("session-empty");
const emptyStateA = document.getElementById("empty-state-a");
const dialogueEl = document.getElementById("dialogue");
// v1.1.21: the empty screen is `#stage.is-empty` — greeting, composer and the
// suggestion tail are one centred stack.
const stageEl = document.getElementById("stage");
const welcomeTail = document.getElementById("welcome-tail");
const planCardEl = document.getElementById("plan-card");
const messageListEl = document.getElementById("message-list");
const scrollBottomBtn = document.getElementById("scroll-bottom");
const composerEl = document.getElementById("composer");
const attachRow = document.getElementById("attach-row");
const attachBtn = document.getElementById("attach-btn");
const taskInput = document.getElementById("task-input");
const attachInput = document.getElementById("attach-input");
const sendBtn = document.getElementById("send-btn");
const changesDrawer = document.getElementById("changes-drawer");
const changesList = document.getElementById("changes-list");
const changesClose = document.getElementById("changes-close");
const reportDrawer = document.getElementById("report-drawer");
const reportBody = document.getElementById("report-body");
const reportTitle = document.getElementById("report-title");
const reportClose = document.getElementById("report-close");
const hangingChip = document.getElementById("hanging-chip");
const hangingText = document.getElementById("hanging-text");
const hangingKill = document.getElementById("hanging-kill");
const profileChip = document.getElementById("profile-chip");
const profileText = document.getElementById("profile-text");
const profilePopover = document.getElementById("profile-popover");
const profileList = document.getElementById("profile-list");
const profileManageList = document.getElementById("profile-manage-list");
const profileAdd = document.getElementById("profile-add");
// P28: chat-header reasoning chip (cycles Off -> Auto -> Low -> Medium -> High -> Max).
const reasoningChip = document.getElementById("reasoning-chip");
const reasoningText = document.getElementById("reasoning-text");
const confirmModal = document.getElementById("confirm-modal");
const modalTitle = document.getElementById("modal-title");
const modalBody = document.getElementById("modal-body");
const modalCancel = document.getElementById("modal-cancel");
const modalConfirm = document.getElementById("modal-confirm");
const renameModal = document.getElementById("rename-modal");
const renameInput = document.getElementById("rename-input");
const renameCancel = document.getElementById("rename-cancel");
const renameSave = document.getElementById("rename-save");
let pendingRenameSession = null;
const editBar = document.getElementById("edit-bar");
const editCancel = document.getElementById("edit-cancel");
// P17 task 4: last user message for retract-and-edit.
let lastUserMsgId = null;
let lastUserMsgText = "";
let editingMode = false;
// P25 task 4: the last user bubble created by the composer, so a steer_queued
// event can stamp its "queued" chip.
let lastUserBubbleEl = null;
const settingsDrawer = document.getElementById("settings-drawer");
const settingsClose = document.getElementById("settings-close");
const settingsSave = document.getElementById("settings-save");
const setWorkspace = document.getElementById("set-workspace");
const chooseWorkspace = document.getElementById("choose-workspace");
let currentWorkspace = "";
const setCapRemote = document.getElementById("set-cap-remote");
const setCapLocal = document.getElementById("set-cap-local");
const setPythonPath = document.getElementById("set-python-path");
// v3.0 R13-A: the outbound tier + allow list (Safety pane).
const setNetMode = document.getElementById("set-net-mode");
const setNetAllow = document.getElementById("set-net-allow");
const setNetLimits = document.getElementById("set-net-limits");
const netEgressLines = document.getElementById("net-egress-lines");
const setSandbox = document.getElementById("set-sandbox");
const setSandboxWarn = document.getElementById("set-sandbox-warn");
const setIntercept = document.getElementById("set-intercept");
const setInterceptEffective = document.getElementById("set-intercept-effective");
const setJudgeEnabled = document.getElementById("set-judge-enabled");
const setApprovalTimeout = document.getElementById("set-approval-timeout");
// v3.0.6: the judge deadline, in milliseconds.
const setJudgeTimeout = document.getElementById("set-judge-timeout");
const setMaxTurnMinutes = document.getElementById("set-max-turn-minutes");
const setMaxTurnHint = document.getElementById("set-max-turn-hint");
const riskClassesEl = document.getElementById("risk-classes");
const setMaxSteps = document.getElementById("set-max-steps");
const setSearchEndpoint = document.getElementById("set-search-endpoint");
const setSearchProvider = document.getElementById("set-search-provider");
const setSearchKey = document.getElementById("set-search-key");
const setSearchUrl = document.getElementById("set-search-url");
const setSearchEndpoints = document.getElementById("set-search-endpoints");
const setSounds = document.getElementById("set-sounds");
// v3.0.5 (B-14): the task-list FAB switch (Settings -> General).
const setTodoFab = document.getElementById("set-todo-fab");
// v3.0.6: the automatic-update switch, its cadence, its source and the trust
// anchor. Same four keys the CLI writes (close settings set auto-update ...).
const setAutoUpdate = document.getElementById("set-auto-update");
const setUpdateHours = document.getElementById("set-update-hours");
const setUpdateSource = document.getElementById("set-update-source");
const setUpdatePubkey = document.getElementById("set-update-pubkey");
const setUpdateKeyHint = document.getElementById("set-update-key-hint");
const rustHintRow = document.getElementById("rust-hint-row");
const allowlistList = document.getElementById("allowlist-list");
// v2.1.1: permission rules (settings → Safety). Two columns, one add row.
const permAllowList = document.getElementById("perm-allow-list");
const permDenyList = document.getElementById("perm-deny-list");
const permEmptyEl = document.getElementById("perm-empty");
const permEnvNote = document.getElementById("perm-env-note");
const permAddKind = document.getElementById("perm-add-kind");
const permAddInput = document.getElementById("perm-add-input");
const permAddBtn = document.getElementById("perm-add-btn");
const permStatusEl = document.getElementById("perm-status");
// Beautify v1: welcome suggestion chips → fill composer input.
document.querySelectorAll(".welcome-chip").forEach((chip) => {
  chip.addEventListener("click", () => {
    if (taskInput) {
      var suggest;
      if (chip.dataset.suggestKey) suggest = t(chip.dataset.suggestKey);
      else suggest = (currentLang === "en" && chip.dataset.suggestEn) ? chip.dataset.suggestEn : (chip.dataset.suggest || "");
      taskInput.value = suggest;
      taskInput.focus();
      autoGrowTextarea();
    }
  });
});
const setModelName = document.getElementById("set-model-name");
const setBaseUrl = document.getElementById("set-base-url");
const setApiKey = document.getElementById("set-api-key");
const setModel = document.getElementById("set-model");
const setVendor = document.getElementById("set-vendor");
const vendorIdInput = document.getElementById("vendor-id");
const vendorLabelInput = document.getElementById("vendor-label");
const vendorHostsInput = document.getElementById("vendor-hosts");
const vendorKindInput = document.getElementById("vendor-kind");
const vendorWireInput = document.getElementById("vendor-wire");
const vendorDefaultEffortInput = document.getElementById("vendor-default-effort");
const vendorEffortsInput = document.getElementById("vendor-efforts");
const vendorContextInput = document.getElementById("vendor-context");
const vendorVisionInput = document.getElementById("vendor-vision");
const vendorWireApiInput = document.getElementById("vendor-wire-api");
const vendorPathPrefixInput = document.getElementById("vendor-path-prefix");
const vendorSelfManagedInput = document.getElementById("vendor-self-managed");
const vendorSaveBtn = document.getElementById("vendor-save");
const vendorResetBtn = document.getElementById("vendor-reset");
const vendorPresetList = document.getElementById("vendor-preset-list");
const setContext = document.getElementById("set-context");
// v1.0.110: the output budget is a setting (reasoning shares it).
const setMaxTokens = document.getElementById("set-max-tokens");
const setContextEffective = document.getElementById("set-context-effective");
const setReasoning = document.getElementById("set-reasoning");
const setThinkingWire = document.getElementById("set-thinking-wire");
const setThinkingDetected = document.getElementById("set-thinking-detected");
const setVision = document.getElementById("set-vision");
const setVisionEffective = document.getElementById("set-vision-effective");
const setVideo = document.getElementById("set-video");
const setVideoEffective = document.getElementById("set-video-effective");
const setAudio = document.getElementById("set-audio");
const setAudioEffective = document.getElementById("set-audio-effective");
// v1.0.113 — model manager + add-model sheet
const setWireApi = document.getElementById("set-wire-api");
const modelModal = document.getElementById("model-modal");
const modelModalTitle = document.getElementById("model-modal-title");
const modelModalClose = document.getElementById("model-modal-close");
const modelModalCancel = document.getElementById("model-modal-cancel");
const modelAddBtn = document.getElementById("model-add-btn");
const modelPresetRow = document.getElementById("model-preset-row");
const modelDiscoverBtn = document.getElementById("model-discover-btn");
const modelDiscoverStatus = document.getElementById("model-discover-status");
const modelDiscoveredList = document.getElementById("model-discovered-list");
const modelDiscoverFilter = document.getElementById("model-discover-filter");
const modelActiveCard = document.getElementById("model-active-card");
const usageRefresh = document.getElementById("usage-refresh");
const usageChart = document.getElementById("usage-chart");
const usageModels = document.getElementById("usage-models");
const sidebarUsageBtn = document.getElementById("sidebar-usage");
const sidebarSettingsBtn = document.getElementById("sidebar-settings");
const usageToday = document.getElementById("usage-today");
const usageWeek = document.getElementById("usage-week");
const usageAll = document.getElementById("usage-all");
const usageTodaySub = document.getElementById("usage-today-sub");
const usageWeekSub = document.getElementById("usage-week-sub");
const usageAllSub = document.getElementById("usage-all-sub");
const quotaLabel = document.getElementById("quota-label");
const toolsList = document.getElementById("tools-list");
const askCard = document.getElementById("ask-card");
const askQuestion = document.getElementById("ask-question");
const askOptions = document.getElementById("ask-options");
const askInput = document.getElementById("ask-input");
const askSend = document.getElementById("ask-send");
const toastEl = document.getElementById("toast");
const toastMsgEl = document.getElementById("toast-msg");
const toastCloseEl = document.getElementById("toast-close");

// Task estimation UI refs
const taskEstimationChip = document.getElementById("task-estimation-chip");
const taskEstimationText = document.getElementById("task-estimation-text");
const taskCountdown = document.getElementById("task-countdown");
// --- state ---
let busy = false;
let stopping = false;
let serverOffline = false;
let hasMessages = false;
let currentAssistantBubble = null;
let taskSessionMap = {};
// v4.0.0 QA (B1): terminal status observed over the event stream per task, so
// a late /api/chat response can never flip a fast-completed turn back to running.
let taskTerminalState = {};
// Bind a task to its owning conversation and replay any protocol frames that
// arrived before the mapping existed (the fast local-model race in B1).
function bindTaskSession(taskId, sessionId) {
  if (!taskId) return;
  taskSessionMap[taskId] = sessionId || "";
  if (typeof appServerReplayUnknownTurn === "function") {
    try { appServerReplayUnknownTurn(taskId); } catch (e) {}
  }
}
function newClientTaskId() {
  try {
    if (typeof crypto !== "undefined" && crypto && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
  } catch (e) {}
  return "ct-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 10);
}
function clearTaskBinding(taskId) {
  if (typeof taskSessionMap === "object" && taskSessionMap && taskSessionMap[taskId] !== undefined) {
    delete taskSessionMap[taskId];
  }
}
function noteTaskTerminalState(taskId, status) {
  if (!taskId) return;
  if (status === "running") {
    delete taskTerminalState[taskId];
  } else if (status === "completed" || status === "failed" || status === "error" || status === "cancelled") {
    taskTerminalState[taskId] = status === "error" ? "failed" : status;
  }
}
let lastTaskId = null;
let lastTaskInput = "";
let lastPlanText = "";
let lastSummary = "";
let subAgentRunning = 0;
let subAgentCap = 0;
const subAgentMap = {};
const subagentPopover = document.getElementById("subagent-popover");
const subagentList = document.getElementById("subagent-list");
// v1.0.123: background jobs panel.
const jobsChip = document.getElementById("jobs-chip");
const jobsText = document.getElementById("jobs-text");
const jobsPopover = document.getElementById("jobs-popover");
const jobsList = document.getElementById("jobs-list");
let currentSessionId = null;
let sessionsCache = [];
// v1.7.0: chat folders (GET /api/folders). The sidebar groups ordinary
// conversations under them; the Close list has no folders at all.
let foldersCache = [];
// Folders the user collapsed, keyed by folder id and kept across reloads.
let collapsedFolders = {};
try {
  collapsedFolders = JSON.parse(localStorage.getItem("sidebar-folders-collapsed") || "{}") || {};
} catch (e) { collapsedFolders = {}; }
// G3: session ids currently running concurrently (for the isolation view).
let runningSessions = [];
const pendingAttachments = [];
let thinkingStart = 0;

// Task estimation state
let taskEstimationTimer = null;
let taskEstimationSeconds = 0;
let taskEstimationActive = false;
// --- API base ---
let API_PORT = "";
try { API_PORT = window.__API_PORT__ || ""; } catch (e) {}
const API_BASE = API_PORT ? "http://127.0.0.1:" + API_PORT : "";
// H1: per-process token injected by the Tauri shell; all API calls must present
// it so local web pages / processes cannot drive the agent API. Browser mode
// (non-Tauri) delivers it via the URL fragment (#token=...), invisible to other
// origins.
let API_TOKEN = "";
try { API_TOKEN = window.__API_TOKEN__ || ""; } catch (e) {}
if (!API_TOKEN && window.location && window.location.hash) {
  try {
    const m = window.location.hash.match(/token=([^&]+)/);
    if (m) API_TOKEN = decodeURIComponent(m[1]);
  } catch (e2) {}
}
function apiUrl(path) {
  return API_BASE + path;
}
// v5.3.1: load the effective dictionary (English + active user dictionary)
// before later slices evaluate. Synchronous on purpose: the whole UI renders
// its data-i18n bindings at script load, so the dictionary must be in hand
// first. Tests run without XMLHttpRequest and preset UI_STRINGS.en instead.
function loadI18nDictionary(asyncMode) {
  if (typeof XMLHttpRequest === "undefined") {
    if (asyncMode && typeof fetch === "function") {
      return fetch(apiUrl("/api/i18n/bootstrap")).then(function (r) {
        return r.ok ? r.json() : null;
      }).then(function (d) {
        if (d) { applyI18nBootstrap(d); applyLang(); }
        return d;
      }).catch(function () { return null; });
    }
    return false;
  }
  try {
    var xhr = new XMLHttpRequest();
    xhr.open(asyncMode ? "GET" : "GET", apiUrl("/api/i18n/bootstrap"), asyncMode ? true : false);
    if (API_TOKEN) xhr.setRequestHeader("Authorization", "Bearer " + API_TOKEN);
    if (asyncMode) {
      xhr.onload = function () {
        try {
          if (xhr.status >= 200 && xhr.status < 300 && xhr.responseText) {
            applyI18nBootstrap(JSON.parse(xhr.responseText));
            applyLang();
          }
        } catch (e) {}
      };
      xhr.send(null);
      return true;
    }
    xhr.send(null);
    if (xhr.status >= 200 && xhr.status < 300 && xhr.responseText) {
      applyI18nBootstrap(JSON.parse(xhr.responseText));
      return true;
    }
  } catch (e) {}
  return false;
}
loadI18nDictionary(false);
// v4.0.0 QA (F4): a fetch/SSE torn down because the page is unloading (reload,
// navigation, tab close) or hidden is not a product failure. Track the unload
// edge once so the fetch wrapper and the SSE reconnect loop agree on it.
var __closeUnloading = false;
function isPageUnloadingOrHidden() {
  try {
    if (__closeUnloading) return true;
    if (typeof document !== "undefined" && document && (document.visibilityState === "hidden" || document.hidden === true)) return true;
  } catch (e) {}
  return false;
}
// v4.0.0 QA (F4-R): the helper polls (pollRunningSessions / pollJobs) may see a
// transient fetch reject during a download, a hidden tab or a quick abort. The
// poll fetches are marked quiet and their failures only surface once they are
// persistent while the page is visible; a download marks a short grace window.
var __pollQuietUntil = 0;
var __pollFailStreak = {};
function quietTransientPollWindow(ms) {
  __pollQuietUntil = Math.max(__pollQuietUntil || 0, Date.now() + (ms || 2000));
}
function pollContextIsQuiet(err) {
  if (isPageUnloadingOrHidden()) return true;
  if (Date.now() < (__pollQuietUntil || 0)) return true;
  var name = (err && err.name) || "";
  var msg = String((err && err.message) || err || "");
  return name === "AbortError" || /aborted|abort|Failed to fetch|NetworkError|Load failed/i.test(msg);
}
function pollFetchOk(where) {
  __pollFailStreak[where] = 0;
}
function pollFetchFailed(where, err) {
  if (isPageUnloadingOrHidden()) return;
  if (Date.now() < (__pollQuietUntil || 0)) return;
  var streak = (__pollFailStreak[where] || 0) + 1;
  __pollFailStreak[where] = streak;
  if (pollContextIsQuiet(err) && streak <= 2) return;
  softFail(where, err);
}
try {
  window.addEventListener("pagehide", function () { __closeUnloading = true; });
  window.addEventListener("beforeunload", function () { __closeUnloading = true; });
  window.addEventListener("pageshow", function () { __closeUnloading = false; });
} catch (e) {}
// Wrap fetch so every call to the local API carries Authorization: Bearer <token>.
// External fetches (if any) are left untouched.
const __origFetch = window.fetch;
window.fetch = function (input, opts) {
  opts = opts || {};
  // Callers whose request is a polling long-poll (workspace/stream) mark it
  // quiet: a failed poll is retried locally with backoff, not a client crash.
  const quiet = !!opts.quiet;
  if (quiet) delete opts.quiet;
  let url = input;
  if (url && typeof url === "object" && url.url) url = url.url;
  url = String(url);
  if (API_TOKEN && (url.indexOf("http://127.0.0.1:") === 0 || url.indexOf(API_BASE) === 0 || url.charAt(0) === "/")) {
    opts.headers = Object.assign({}, opts.headers, { "Authorization": "Bearer " + API_TOKEN });
  }
  // v1.0.109-C: a rejected fetch carries no context once it reaches a catch.
  // Report the URL that failed (once per 30 s per URL) before rethrowing, so the
  // server log answers "which request, exactly?".
  // v4.0.0 QA (F4): skip that report for an expected poll failure or for the
  // unload/hidden teardown described above — real visible failures still report.
  return __origFetch.call(this, input, opts).catch(function (e) {
    if (!quiet && !isPageUnloadingOrHidden()) {
      reportClientFailure("fetch", String(url).slice(0, 300), (e && e.message) || String(e), e && e.stack);
    }
    throw e;
  });
};
// SSE: EventSource cannot set headers, so append the token as a query param.
function apiEventSource(path) {
  return new EventSource(API_BASE + path + (API_TOKEN ? (path.indexOf("?") >= 0 ? "&" : "?") + "token=" + encodeURIComponent(API_TOKEN) : ""));
}
document.addEventListener("contextmenu", function (e) { e.preventDefault(); });
// --- helpers ---
function summarize(s, n) {
  if (!s) return "";
  const flat = String(s).replace(/\s+/g, " ").trim();
  return flat.length > n ? flat.slice(0, n) + "..." : flat;
}
function truncate(s, n) {
  if (!s) return "";
  s = String(s);
  return s.length > n ? s.slice(0, n) + "…" : s;
}
// v3.0.6 (I-24): quotes are escaped too. This is the site-wide escaping
// primitive and it is used in ATTRIBUTE position (e.g. title="…"), where an
// unescaped double quote ends the value early: the rest is then parsed as new
// attributes. With style-src 'unsafe-inline' that is enough to lay a control
// over the UI, so "text nodes only" was the wrong assumption for this helper.
function escapeHtml(s) {
  return String(s)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}
// P27 security fix: strip scripts/event handlers/javascript: URLs from any HTML
// that came from the LLM, history, or workspace files before it touches the DOM.
// v1.0.60: hardened HTML sanitiser. Removes active/embed/form content, strips
// dangerous URL schemes on every URL-bearing attribute (including SVG
// `xlink:href`), removes event handlers and all inline styles. Strengthens the
// previous behaviour without allowing anything it used to block.
// v1.0.109: inline references to produced files.
//
// Two shapes are accepted and nothing else:
//   close://open?path=/abs/file   (explicit; what the prompt asks for)
//   file:///abs/file              (what a model sometimes writes anyway)
// The href is REMOVED before the element reaches the DOM: an unknown scheme in a
// live href is a navigation attempt, and `javascript:` inside the path would be
// one too. Only absolute paths without `..` survive; the server still enforces
// its roots + token on the actual open.
function internalPath(value) {
  var v = String(value || "").trim();
  var m = /^close:\/\/open\?path=(.+)$/i.exec(v);
  if (m) { try { return decodeURIComponent(m[1]); } catch (e) { return m[1]; } }
  var f = /^file:\/\/(\/.*)$/i.exec(v);
  if (f) { try { return decodeURIComponent(f[1]); } catch (e) { return f[1]; } }
  return "";
}
function isInternalTarget(value) {
  var p = internalPath(value);
  if (!p || p.charAt(0) !== "/") return false;
  if (p.indexOf("..") >= 0) return false;
  return true;
}
// One delegated activator for every inline reference (and keyboard activation).
function openInlineTarget(el) {
  var p = el && el.getAttribute ? el.getAttribute("data-close-path") : "";
  if (p && window.CloseWorkspace) window.CloseWorkspace.openPath(p);
}
document.addEventListener("click", function (ev) {
  var el = ev.target && ev.target.closest ? ev.target.closest("[data-close-path]") : null;
  if (!el) return;
  ev.preventDefault();
  openInlineTarget(el);
});
document.addEventListener("keydown", function (ev) {
  if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
  if (ev.key !== "Enter" && ev.key !== " ") return;
  var el = ev.target && ev.target.closest ? ev.target.closest("[data-close-path]") : null;
  if (!el) return;
  ev.preventDefault();
  openInlineTarget(el);
});
function sanitizeHtml(html) {
  try {
    var doc = new DOMParser().parseFromString(html, "text/html");
  } catch (e) {
    return escapeHtml(html);
  }
  // Tags that can execute, embed, navigate, or submit (a <form> can navigate the
  // app on Enter). Static markup like <input>/<button> is left in place because
  // it is inert once event handlers and action/formaction are stripped.
  var DANGEROUS = {
    script: 1, iframe: 1, object: 1, embed: 1, link: 1, meta: 1, base: 1, style: 1,
    form: 1, frame: 1, frameset: 1, applet: 1
  };
  // Attributes whose value is a URL (checked for javascript:/vbscript:/data:).
  var URL_ATTR = {
    href: 1, src: 1, "xlink:href": 1, action: 1, formaction: 1, poster: 1,
    background: 1, dynsrc: 1, lowsrc: 1, srcdoc: 1
  };
  var walker = doc.createTreeWalker(doc.body, NodeFilter.SHOW_ELEMENT, null, false);
  var nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  nodes.forEach(function (el) {
    var tag = el.tagName.toLowerCase();
    if (DANGEROUS[tag]) {
      el.remove();
      return;
    }
    Array.prototype.slice.call(el.attributes).forEach(function (a) {
      var name = a.name.toLowerCase();
      var local = (a.localName || "").toLowerCase();
      var value = a.value || "";
      var isUrlAttr = URL_ATTR[name] || local === "href" || local === "src";
      if (isUrlAttr) {
        // Normalise BEFORE the scheme check: entities are already decoded by the
        // parser, and browsers ignore control/whitespace chars inside a scheme
        // ("java\tscript:", "java&#10;script:"), so strip them for the test only.
        var norm = value.replace(/[\u0000-\u0020\u007f-\u009f]+/g, "").toLowerCase();
        if (/^(javascript|vbscript|data):/.test(norm)) {
          el.removeAttribute(a.name);
        } else if (name === "href" && isInternalTarget(value)) {
          // v1.0.109: an inline reference to a produced file opens the workspace
          // panel instead of navigating anywhere.
          el.removeAttribute(a.name);
          el.setAttribute("data-close-path", internalPath(value));
          el.setAttribute("role", "button");
          el.setAttribute("tabindex", "0");
          el.classList.add("inline-file");
        } else if (name === "href" && /^https?:/i.test(value.trim())) {
          // external links open outside the app window
          el.setAttribute("target", "_blank");
          el.setAttribute("rel", "noopener noreferrer");
        }
      } else if (name.indexOf("on") === 0) {
        el.removeAttribute(a.name);
      } else if (name === "style") {
        // Strip ALL inline styles. Model-authored HTML occasionally carries
        // style="width:..px" / display / etc. which can collapse a bubble to a
        // few characters wide (vertical "text pillar"). The app's own CSS
        // defines every style we need, so no inline style is ever required.
        // (Security: also removes url()/expression()/behavior attacks.)
        el.removeAttribute(a.name);
      }
    });
  });
  return doc.body.innerHTML;
}
// v1.0.76 — image collage + visible captions.
//
// Model screenshots arrive as plain markdown images. Two real defects are fixed
// here:
//
//  1. A run of images rendered as `<p><img><img></p>`. The old CSS only clamped
//     `p > img:only-child`, so any run of 2+ escaped the width limit entirely
//     and rendered at intrinsic size (measured: 1960px wide in a 678px column).
//     Every image is now clamped by `.md-body img`, and a run of 2+ is re-laid
//     out as a collage grid.
//  2. `show_image` advertised a `caption`, but the alt text was never rendered,
//     so the caption was invisible. Captioned images now get a <figure> with a
//     real <figcaption>.
//
// Runs of image-only paragraphs are detected from the DOM rather than by regex
// so nested/mixed markup cannot confuse the grouping.
function imageOnlyUnits(node) {
  if (!node) return null;
  // v1.0.76: a captioned image is promoted to <figure class="md-fig"> before
  // the grid pass runs. It must still count as a unit, otherwise giving an
  // image a caption switched the collage off and every shot stacked full width.
  if (node.tagName === "FIGURE" && node.querySelector("img")) return [node];
  if (node.tagName !== "P") return null;
  var units = [];
  for (var c = node.firstChild; c; c = c.nextSibling) {
    if (c.nodeType === 3) {
      if (c.nodeValue.trim()) return null;
      continue;
    }
    if (c.nodeType !== 1) return null;
    if (c.tagName === "IMG") { units.push(c); continue; }
    if (c.tagName === "FIGURE" && c.querySelector("img")) { units.push(c); continue; }
    return null;
  }
  return units.length ? units : null;
}
function groupImages(html) {
  if (!html || html.indexOf("<img") === -1) return html;
  try {
    var d = document.createElement("div");
    d.innerHTML = html;
    // 1. visible captions: alt text becomes a <figcaption>.
    Array.prototype.slice.call(d.querySelectorAll("img")).forEach(function (img) {
      var cap = (img.getAttribute("alt") || "").trim();
      if (!cap) return;
      var parent = img.parentNode;
      if (parent && parent.classList && parent.classList.contains("md-fig")) return;
      var fig = document.createElement("figure");
      fig.className = "md-fig";
      var fc = document.createElement("figcaption");
      fc.textContent = cap;
      // v1.0.76: only promote to <figure> when the image stands alone.
      // A <figure> nested directly inside a <p> is invalid: re-parsing the
      // html closes the <p> early and leaves empty paragraphs behind, which
      // showed up as stray vertical gaps between images.
      var solo = parent && parent.tagName === "P" && imageOnlyUnits(parent)
        && imageOnlyUnits(parent).length === 1;
      if (solo) {
        parent.parentNode.insertBefore(fig, parent);
        parent.parentNode.removeChild(parent);
      } else if (parent && parent.classList && parent.classList.contains("md-fig")) {
        return;
      } else {
        // Inline with prose: keep the flow, surface the caption as a tooltip.
        img.setAttribute("title", cap);
        return;
      }
      fig.appendChild(img);
      fig.appendChild(fc);
    });
    // 2. collapse runs of image-only paragraphs into one collage grid.
    var kids = Array.prototype.slice.call(d.children);
    var i = 0;
    while (i < kids.length) {
      var units = imageOnlyUnits(kids[i]);
      if (!units) { i++; continue; }
      var run = [];
      while (i < kids.length) {
        var u = imageOnlyUnits(kids[i]);
        if (!u) break;
        run = run.concat(u);
        i++;
      }
      if (run.length < 2) continue;
      var g = document.createElement("div");
      g.className = "img-grid";
      g.setAttribute("data-n", run.length > 4 ? "many" : String(run.length));
      d.insertBefore(g, run[0].closest("p") || run[0]);
      run.forEach(function (node) {
        var par = node.closest("p");
        g.appendChild(node);
        if (par && !par.querySelector("img") && par.parentNode) par.parentNode.removeChild(par);
      });
    }
    return d.innerHTML;
  } catch (e) { return html; }
}
// v1.0.84 - a picture must be a picture.
//
// Models very often state where a screenshot WAS SAVED instead of emitting
// markdown: "saved to /some/dir/shot_1.png". That rendered as literal text and
// looked like the image feature was broken. This walks the already-sanitised
// HTML and turns a bare image path sitting in prose into a real <img>, so the
// transcript shows the picture.
//
// Deliberately conservative: skips pre/code/a (a path inside code is
// documentation, not a picture) and never touches an existing <img>.
/* v1.0.94 — bare image paths in prose.
   Two defects lived here:
   1. The pattern had no leading-boundary requirement, so on
      `/Users/me/My Documents/x.png` (a space in the directory — the normal
      shape on macOS) it failed to match the real path and then matched the
      tail `/x.png` instead, replacing a fragment of the sentence with a
      picture that could never load. That is one source of "the picture came
      through as text/broken".
   2. Paths that really do contain a space were not recognised at all.
   "Space inside a path" and "space inside a sentence" cannot be told apart
   from text alone, so the space case is converted ONLY when the text node is
   nothing but the path — which is how a model writes a figure on its own line.
   Everything else stays text; the tool card still shows the picture.
   The no-space case is converted anywhere, and the boundary requirement in
   `INLINE_IMG_RE` is what stops the truncation. */
var INLINE_IMG_RE = /(?:^|[\s(\[{"'>])((?:~|\/)[^\s<>"'`]*?\.(?:png|jpe?g|gif|webp|bmp|avif|svg))(?![\w])/gi;
var INLINE_IMG_WHOLE_RE = /^\s*(?:file:\/\/)?((?:~|\/)[^\n<>"'`]{2,300}?\.(?:png|jpe?g|gif|webp|bmp|avif|svg))[\s.,;:!?)\]]*$/i;
/* A whole-node path must not contain a SECOND path start, or "saved to
   /a/x.png and /b/y.png" would collapse into one bogus image. `~ /x` is a
   legitimate tilde-root spelling, so normalise it before looking. */
function inlinePathWholeOk(body) {
  if (!body || body.length < 5) return false;
  var b = body.replace(/^~\s+/, "~/");
  return !/\s+(?:~|\/)/.test(b);
}
function inlineImagePaths(html) {
  if (!html || html.indexOf("<") === -1) return html;
  if (!/\.(?:png|jpe?g|gif|webp|bmp|avif|svg)/i.test(html)) return html;
  var host;
  try {
    host = document.createElement("div");
    host.innerHTML = html;
  } catch (e) {
    return html;
  }
  var walker = document.createTreeWalker(host, NodeFilter.SHOW_TEXT, null, false);
  var targets = [];
  var n;
  while ((n = walker.nextNode())) {
    var p = n.parentElement;
    if (!p) continue;
    var tag = p.tagName.toLowerCase();
    if (tag === "pre" || tag === "code" || tag === "a" || tag === "script" || tag === "style") continue;
    if (p.closest && p.closest("pre, code, a")) continue;
    var v = n.nodeValue || "";
    if (v.indexOf(".") === -1) continue;
    INLINE_IMG_RE.lastIndex = 0;
    if (INLINE_IMG_RE.test(v)) { targets.push(n); continue; }
    if (v.indexOf(" ") !== -1) {
      var wv = v.match(INLINE_IMG_WHOLE_RE);
      if (wv && inlinePathWholeOk(wv[1])) targets.push(n);
    }
  }
  if (!targets.length) return html;
  targets.forEach(function (node) {
    var text = node.nodeValue || "";
    var whole = text.match(INLINE_IMG_WHOLE_RE);
    if (whole && inlinePathWholeOk(whole[1])) {
      var wimg = document.createElement("img");
      wimg.src = whole[1];
      wimg.className = "shot-inline";
      wimg.alt = "";
      wimg.title = whole[1].split(/[\\/]/).pop() || "image";
      if (node.parentNode) node.parentNode.replaceChild(wimg, node);
      return;
    }
    INLINE_IMG_RE.lastIndex = 0;
    var frag = document.createDocumentFragment();
    var last = 0;
    var m;
    while ((m = INLINE_IMG_RE.exec(text)) !== null) {
      var path = m[1];
      var at = m.index + m[0].indexOf(m[1]);
      if (path.length < 5) continue;
      if (at > last) {
        var lead = text.slice(last, at);
        if (frag.childNodes.length === 0) lead = lead.replace(/[ \t]+$/, "");
        if (lead) frag.appendChild(document.createTextNode(lead));
      }
      var img = document.createElement("img");
      img.src = path;
      img.className = "shot-inline";
      // v1.0.87: an alt here became a <figcaption> under every bare path in
      // prose (groupImages promotes any image with non-empty alt), which read
      // as a stray filename caption. Keep the name as a tooltip instead.
      img.alt = "";
      img.title = path.split(/[\\/]/).pop() || "image";
      frag.appendChild(img);
      last = at + path.length;
    }
    if (!last) return;
    if (last < text.length) frag.appendChild(document.createTextNode(text.slice(last)));
    if (node.parentNode) node.parentNode.replaceChild(frag, node);
  });
  return host.innerHTML;
}
// v1.6.1: a finished worker folds back into the Close conversation as one
// collapsed card. The link opens its own session without leaving the chat.
function closeFoldHtml(text) {
  const lines = String(text).split("\n");
  const head = (lines[0] || "").replace("[Close task finished]", "").replace("[Close \u4efb\u52a1\u5b8c\u6210]", "").trim() || t("close.task.done");
  let session = "";
  let bodyStart = -1;
  for (let i = 1; i < lines.length; i += 1) {
    const m = /^session:\s*(\S+)/.exec(lines[i]);
    if (m) session = m[1];
    if (lines[i].trim() === "---") { bodyStart = i + 1; break; }
  }
  const body = bodyStart >= 0 ? lines.slice(bodyStart).join("\n").trim() : "";
  const esc = function (s) {
    return String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  };
  const open = session
    ? '<a class="close-fold-open" href="close-session://' + encodeURIComponent(session) + '">' + esc(t("close.open.session")) + "</a>"
    : "";
  return '<details class="close-fold"><summary><span class="close-fold-title">' + esc(head) + "</span>" +
    open + '</summary><pre class="close-fold-body">' + esc(body) + "</pre></details>";
}
function renderMarkdown(text) {
  if (!text) return "";
  const foldHead = String(text).trimStart();
  if (foldHead.indexOf("[Close task finished]") === 0 || foldHead.indexOf("[Close \u4efb\u52a1\u5b8c\u6210]") === 0) return closeFoldHtml(text);
  // v3.0 (#14): pull ```chart fences out before markdown parsing and put them
  // back after sanitising. The chart markup is generated locally (chart-block.js),
  // so it must not go through the sanitizer that strips <style> and inline style.
  var chartBlocks = [];
  if (window.CloseCharts) {
    var chartSplit = window.CloseCharts.extract(String(text));
    text = chartSplit.text;
    chartBlocks = chartSplit.blocks;
  }
  let html;
  if (typeof marked !== "undefined" && marked.parse) {
    try {
      // Deterministic GFM parsing (tables/task-lists on; no <br> mangling of
      // single newlines). Guarded: older marked builds expose a different API.
      try {
        if (marked.setOptions) marked.setOptions({ gfm: true, breaks: false, mangle: false, headerIds: false });
      } catch (e0) {}
      // v1.0.2: clean model output BEFORE markdown parsing — strip CJK-padding
      // spaces and collapse the stray blank lines GLM sometimes emits between
      // Chinese chunks (which marked would turn into many tiny <p> blocks that
      // render as a vertical text pillar). Code fences/lists/quotes/tables are
      // left untouched.
      const cleaned = preprocessModelText(String(text));
      const parsed = marked.parse(cleaned);
      html = sanitizeHtml(typeof parsed === "string" ? parsed : String(parsed));
      // Re-join any remaining consecutive short Chinese-only paragraphs (safety
      // net in case preprocessing missed an edge case).
      html = mergeShortParagraphs(html);
      // Wide tables must scroll, not squeeze/break the bubble layout.
      html = wrapTables(html);
    } catch (e) { html = escapeHtml(text); }
  } else {
    html = escapeHtml(text).replace(/\n/g, "<br>");
  }
  // v1.0.73: local image paths become backend-served asset URLs so an
  // inline `![alt](/path/shot.png)` actually renders (file:// is blocked
  // by the webview origin and by the CSP).
  // v1.0.84: a bare screenshot path in prose becomes a real picture.
  html = inlineImagePaths(html);
  html = groupImages(html);
  html = rewriteLocalImages(html);
  // v3.0 (#14): the chart slot tokens survived sanitising as plain text; this is
  // where each becomes an SVG (or, for a malformed spec, its own source).
  if (chartBlocks.length && window.CloseCharts) html = window.CloseCharts.inject(html, chartBlocks);
  return html;
}

/// Wrap every top-level <table> in a horizontally scrollable container so a
/// wide table never collapses the message layout ("misalignment").
function wrapTables(html) {
  if (html.indexOf("<table") === -1) return html;
  try {
    var d = document.createElement("div");
    d.innerHTML = html;
    var tables = d.querySelectorAll("table");
    Array.prototype.forEach.call(tables, function (t) {
      var p = t.parentElement;
      if (p && p.classList && p.classList.contains("tbl-wrap")) return;
      var w = document.createElement("div");
      w.className = "tbl-wrap";
      t.parentNode.insertBefore(w, t);
      w.appendChild(t);
    });
    return d.innerHTML;
  } catch (e) {
    return html;
  }
}

// Clean raw model markdown before parsing:
// 1. strip spaces the model inserted between CJK chars / path tokens (whole
//    CJK lines are re-spaced via normalizeCjkSpacing);
// 2. collapse blank lines that sit between two plain Chinese text lines, so
//    marked keeps them as one paragraph instead of splitting into many short
//    <p> blocks (the vertical "text pillar"). Blank lines BEFORE block-level
//    markdown (headings, lists, quotes, tables, fences) are preserved.
// v1.0.2 (redesigned): normalize raw model markdown BEFORE parsing so a broken
// stream can never render as a vertical "text pillar".
//
// The model's stream occasionally splits prose into many tiny pieces:
//   - every CJK char / path token padded with spaces
//   - every token on its OWN line
//   - stray blank lines between short Chinese chunks
//
// Marked turns a blank line into a paragraph boundary, so those tiny pieces
// render as a column of 2-char lines. We flatten PROSE (anything that is NOT a
// code fence / heading / list / quote / table) into single lines — blank lines
// and single newlines inside prose are treated as spaces. Block-level markdown
// structure is preserved line-for-line.
function enhanceMarkdown(root) {
  if (!root || !root.querySelectorAll) return;

  root.querySelectorAll("pre").forEach(function (pre) {
    if (pre.dataset.enh === "1") return;
    var code = pre.querySelector("code");
    if (!code) return;
    pre.dataset.enh = "1";
    var m = /(?:^|\s)language-([\w+#.-]+)/.exec(code.className || "");
    var wrap = document.createElement("div");
    wrap.className = "code-block";
    pre.parentNode.insertBefore(wrap, pre);
    wrap.appendChild(pre);
    var head = document.createElement("div");
    head.className = "code-head";
    var tag = document.createElement("span");
    tag.className = "code-lang";
    tag.textContent = m ? m[1] : "text";
    var btn = document.createElement("button");
    btn.type = "button";
    btn.className = "code-copy";
    btn.textContent = t("common.copy");
    btn.addEventListener("click", function () {
      var text = code.innerText || code.textContent || "";
      var ok = function () {
        btn.textContent = t("common.copied");
        setTimeout(function () { btn.textContent = t("common.copy"); }, 1200);
      };
      var fallback = function () {
        try {
          var ta = document.createElement("textarea");
          ta.value = text;
          ta.style.cssText = "position:fixed;opacity:0;left:-9999px";
          document.body.appendChild(ta);
          ta.select();
          document.execCommand("copy");
          ta.remove();
          ok();
        } catch (e) {}
      };
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(ok, fallback);
        } else fallback();
      } catch (e) { fallback(); }
    });
    head.appendChild(tag);
    head.appendChild(btn);
    wrap.insertBefore(head, pre);
  });

  root.querySelectorAll("blockquote").forEach(function (bq) {
    if (bq.dataset.enh === "1") return;
    var first = bq.querySelector("p");
    if (!first) return;
    var mm = /^\s*\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*/i.exec(first.textContent || "");
    if (!mm) return;
    bq.dataset.enh = "1";
    var kind = mm[1].toLowerCase();
    bq.classList.add("callout", "callout-" + kind);
    first.textContent = (first.textContent || "").replace(
      /^\s*\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*/i, ""
    );
    var label = document.createElement("div");
    label.className = "callout-label";
    label.textContent = mm[1].toUpperCase();
    bq.insertBefore(label, first);
  });

  root.querySelectorAll("li > input[type=checkbox]").forEach(function (cb) {
    var li = cb.parentElement;
    if (!li) return;
    li.classList.add("task-item");
    if (cb.checked) li.classList.add("task-done");
    var list = li.closest("ul,ol");
    if (list) list.classList.add("task-list");
  });

  // v1.0.133: TeX last, so it never sees code blocks or the raw markdown tail.
  renderMath(root);
}

function highlightBlocks(root) {
  if (typeof hljs === "undefined" || !hljs.highlightElement) return;
  const codes = root.querySelectorAll("pre code");
  codes.forEach(function (el) {
    try { hljs.highlightElement(el); } catch (e) {}
  });
}

// T4: collapse very long code blocks (default >24 lines) into a scrollable box
// with a toggle, mirroring the existing "View changes" chip interaction. Purely
// presentational; content is unchanged and always reachable.
function makeLongCodeCollapsible(root) {
  if (!root || !root.querySelectorAll) return;
  root.querySelectorAll("pre").forEach(function (pre) {
    if (pre.dataset.collap === "1") return;
    const lines = (pre.textContent || "").split("\n").length;
    if (lines <= 24) return;
    pre.dataset.collap = "1";
    pre.classList.add("code-collapsible", "collapsed");
    const label = function (collapsed) {
      return collapsed
        ? "Show all " + lines + " lines"
        : "Collapse";
    };
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "code-toggle";
    btn.textContent = label(true);
    btn.addEventListener("click", function () {
      const collapsed = pre.classList.toggle("collapsed");
      btn.textContent = label(collapsed);
    });
    if (pre.parentNode) pre.parentNode.insertBefore(btn, pre);
  });
}

function formatSize(bytes) {
  if (!bytes && bytes !== 0) return "";
  if (bytes < 1024) return bytes + " B";
  if (bytes < 1048576) return (bytes / 1024).toFixed(1).replace(/\.0$/, "") + " KB";
  return (bytes / 1048576).toFixed(1).replace(/\.0$/, "") + " MB";
}

function changeKindLabel(kind) {
  if (kind === "created") return t("kind.created");
  if (kind === "modified") return t("kind.modified");
  if (kind === "deleted" || kind === "trashed") return t("kind.deleted");
  return kind || "";
}

// v1.0.59: "stick to bottom" — auto-scroll only while the user is near the
// bottom; otherwise show a jump-to-latest button so streaming never yanks the
// viewport away from what they are reading.
// v1.0.91: ids of history entries currently in the DOM, so a stale or
// overlapping history batch can never be rendered twice.
let renderedMsgIds = new Set();
let autoScroll = true;

// ===== v1.1.6 — scrollScrub: the ONE scrollTop writer =========================
//
// v1.1.5 shipped five writers fighting for dialogueEl.scrollTop in the SAME
// streaming turn (measured on a real glm-5.3 reply, 65583 frames):
//   streamFollowStep eased (2924) 62766 writes
//   springCollapseHeight pin (3932) 456
//   streamFollowStep snap (2916) 16
//   scrollToBottom pin (2529) 15
//   scrollToBottomSmooth eased (2565) 162
// and 112 non-monotonic scrollTop drops ("pulls up, then glides down"), plus a
// follower that never settles because a sub-pixel gap survives scrollTop's 1/64
// rounding and keeps the rAF loop alive forever.
//
// v1.1.6 replaces ALL of them with one resident scrub loop. Every other call
// site now files an INTENT (kick / pin-now / glide-to-tool-card); only the scrub
// writes scrollTop. One writer per frame, one easing law, one settle rule:
// within 1px of the target it pins exactly and STOPS (no rounding limbo).
var SCROLL_SCRUB_TAU_MS = 90;
var SCROLL_SCRUB_SETTLE_PX = 1;
var scrollScrubRaf = 0;
var scrollScrubLast = 0;
var scrollScrubHold = 0; // settle deadline; the pin survives layout noise

function scrollScrollerOf() {
  return dialogueEl || messageListEl || null;
}

// An intent to be at the bottom as soon as possible. Streaming deltas, composer
// resizes and reasoning-block collapses all file this; the scrub re-reads the
// target every frame, so a mid-glide content growth only retargets.
function scrollScrubKick() {
  scrollScrubHold = 0;
  if (scrollScrubRaf) return;
  scrollScrubLast = 0;
  scrollScrubRaf = requestAnimationFrame(scrollScrubStep);
}

// An intent to be at the bottom THIS frame (an explicit pin: conversation
// switch, restored transcript). Still funneled through the scrub so no other
// code path writes scrollTop.
//
// v1.1.6 fix (review BLOCK #8): the pin MUST honour autoScroll, exactly like
// 1.1.5's `if (autoScroll) { c.scrollTop = c.scrollHeight; }`. Without this
// guard every non-streaming scrollToBottom() caller (tool output, stuck hint,
// model retry, plan card, changes, history restore — 22 sites) yanked a reader
// who had scrolled up back to the bottom in ONE frame (measured: +862px in the
// reviewer's tool turn). autoScroll=false is the user's "I am reading" signal;
// a pin that ignores it is the very 1.1.3 regression this release must not
// reintroduce.
function scrollScrubPin() {
  if (typeof autoScroll !== "undefined" && !autoScroll) {
    updateScrollBottomBtn();
    return;
  }
  var c = scrollScrollerOf();
  if (!c) return;
  var prev = c.style.scrollBehavior;
  c.style.scrollBehavior = "auto";
  c.scrollTop = c.scrollHeight;
  c.style.scrollBehavior = prev;
  scrollScrubStop();
  updateScrollBottomBtn();
}

function scrollScrubStop() {
  if (scrollScrubRaf) { cancelAnimationFrame(scrollScrubRaf); scrollScrubRaf = 0; }
}

function scrollScrubStep(now) {
  scrollScrubRaf = 0;
  if (!autoScroll) { updateScrollBottomBtn(); return; }
  var c = scrollScrollerOf();
  if (!c) return;
  var target = c.scrollHeight - c.clientHeight;
  var cur = c.scrollTop;
  var gap = target - cur;
  if (gap <= 0) {
    // v1.1.6: content SHRANK above the viewport (reasoning collapse, markdown
    // re-flow, a card finalising). Easing toward a LOWER target reads as the
    // viewport gliding up — the user-visible "pull up then slide". A pinned view
    // must stay pinned: move down to the new bottom in ONE write, then hold the
    // settle window so a burst of shrinking frames does not stop the loop.
    var prev = c.style.scrollBehavior;
    c.style.scrollBehavior = "auto";
    c.scrollTop = target;
    c.style.scrollBehavior = prev;
    if (!scrollScrubHold) scrollScrubHold = now + 350;
    if (now >= scrollScrubHold) { updateScrollBottomBtn(); return; }
    scrollScrubRaf = requestAnimationFrame(scrollScrubStep);
    return;
  }
  scrollScrubHold = 0;
  if (gap <= SCROLL_SCRUB_SETTLE_PX) {
    // Pin exactly and stop: a 0.4px gap can never be reached by easing because
    // scrollTop quantises to 1/64px — the 1.1.5 follower looped forever here.
    var prev = c.style.scrollBehavior;
    c.style.scrollBehavior = "auto";
    c.scrollTop = target;
    c.style.scrollBehavior = prev;
    updateScrollBottomBtn();
    return;
  }
  var dt = scrollScrubLast ? Math.min(64, now - scrollScrubLast) : 16;
  scrollScrubLast = now;
  var k = 1 - Math.exp(-dt / SCROLL_SCRUB_TAU_MS);
  c.style.scrollBehavior = "auto";
  c.scrollTop = cur + gap * k;
  updateScrollBottomBtn();
  scrollScrubRaf = requestAnimationFrame(scrollScrubStep);
}
// v1.0.61: scrolling is only "detached" by a REAL user gesture. Programmatic
// scrollTop writes (streaming, smooth-scroll animation, collapsible cards
// shrinking above the viewport) used to fire `scroll` and set autoScroll=false,
// so a blocked tool call froze follow-mode until the user clicked/scrolled.
let lastUserScrollAt = 0;
// v1.1.3: two distances, two jobs. `nearBottom` drives the jump-to-latest
// affordance. Re-engaging follow mode must be stricter than that: a merely
// "near" viewport that re-arms the follower gets dragged the rest of the way to
// the bottom, which is exactly the "I scroll up and it pulls me back" report.
function nearBottom() {
  if (!dialogueEl) return true;
  return dialogueEl.scrollHeight - dialogueEl.scrollTop - dialogueEl.clientHeight < 80;
}
function atBottom() {
  if (!dialogueEl) return true;
  return dialogueEl.scrollHeight - dialogueEl.scrollTop - dialogueEl.clientHeight <= 4;
}
function scrollGestureIsUpward(e) {
  if (!e) return false;
  if (e.type === "wheel") return (e.deltaY || 0) < 0;
  if (e.type === "keydown") return e.key === "ArrowUp" || e.key === "PageUp" || e.key === "Home";
  return false;
}
// v1.1.3: an upward gesture unpins IMMEDIATELY, however short it is. The old
// rule (detach only once the gesture had left us 80px from the bottom) let the
// streaming follower overwrite the reader's position: a 40px scroll-up produced
// 275 scrollTop writes in 2.2s and ended back at the bottom (measured).
function detachScroll() {
  autoScroll = false;
  streamFollowStop();
  // v1.1.6: the scrub reads autoScroll on every frame, so a single stop here
  // makes every upward gesture release the one writer immediately.
  scrollScrubStop();
  updateScrollBottomBtn();
}
function markUserScroll(e) {
  lastUserScrollAt = Date.now();
  // v1.1.6: same as detachScroll — the scrub is the only writer now.
  scrollScrubStop();
  // v1.0.133: the streaming follower must let go immediately too.
  streamFollowStop();
  if (scrollGestureIsUpward(e)) detachScroll();
}
function updateScrollBottomBtn() {
  if (!scrollBottomBtn) return;
  const show = !!dialogueEl && dialogueEl.scrollHeight > dialogueEl.clientHeight + 40 && !nearBottom();
  scrollBottomBtn.classList.toggle("hidden", !show);
}
function scrollToBottom() {
  const scroller = dialogueEl || messageListEl;
  if (autoScroll && scroller) {
    const gap = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop;
    // v1.1.3: a small correction is a MOVEMENT of the viewport, not a re-layout.
    // Snapping it shifts the transcript 60-150px in a single frame, which is what
    // the eye reads as "the page jumps up when I send". Glide anything within a
    // viewport and a half; a conversation switch or a restored transcript is a
    // genuinely different scene and still snaps.
    if (gap > 0 && gap <= scroller.clientHeight * 1.5 && !streamReducedMotion()) {
      // v1.1.6: file the intent; the scrub is the only scrollTop writer.
      scrollScrubKick();
      updateScrollBottomBtn();
      return;
    }
  }
  // An explicit pin wins over an in-flight streaming glide.
  // v1.1.6: still a single writer — the pin goes through the scrub.
  scrollScrubPin();
}

// v1.0.130: glide to the newest tool card instead of snapping.
//
// v1.1.6: this used to run its OWN 260ms cubic easing loop writing scrollTop —
// a second writer that fought the streaming follower mid-turn (162 writes per
// measured turn). The scrub already provides the same eased-follow law with a
// re-read target every frame, so the tool-card glide is now just an intent; a
// discrete tool event keeps its distinct feel through the scrub's shorter tau
// while a stream keeps its resident follow. Reduced motion still pins.
function scrollToBottomSmooth() {
  if (!autoScroll) { updateScrollBottomBtn(); return; }
  const c = dialogueEl || messageListEl;
  if (!c) return;
  const reduce = window.matchMedia &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (reduce || c.scrollHeight - c.clientHeight - c.scrollTop < 2) {
    scrollToBottom();
    return;
  }
  // A tool-card glide supersedes the streaming follower for this gesture.
  streamFollowStop();
  scrollScrubKick();
  updateScrollBottomBtn();
}

// The composer MOVES between the middle of the empty screen and the bottom of a
// conversation. Swapping a flex rule would teleport it, so measure the shift and
// animate the delta away (a FLIP): transform-only, so no layout runs mid-flight.
function slideComposer(mutate) {
  const el = composerEl || document.getElementById("composer");
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (!el || reduce) { mutate(); return; }
  // v1.1.22 fix (1.1.21 §6, the unguarded path): the first-frame composer-sink
  // animation owns `transform` for 320 ms, and a CSS animation beats an inline
  // transform. A session restored at startup therefore flipped the layout
  // INSIDE that window, the FLIP dy was applied to an element the animation
  // still controlled, and the composer jumped instead of gliding. Dropping the
  // animation here makes the measurement and the interpolation both real. It
  // only ever fires in that startup window; a normal send never has the class.
  if (el.classList.contains("composer-sink")) {
    el.classList.remove("composer-sink");
    void el.offsetHeight;
  }
  const before = el.getBoundingClientRect().top;
  mutate();
  const dy = before - el.getBoundingClientRect().top;
  if (!dy) return;
  el.style.transition = "none";
  el.style.transform = "translateY(" + dy + "px)";
  void el.offsetHeight;               // record the start position
  el.style.transition = "transform var(--t-page) var(--e-decelerate)";
  el.style.transform = "";
  const done = function () {
    el.style.transition = "";
    el.style.transform = "";
    el.removeEventListener("transitionend", done);
  };
  el.addEventListener("transitionend", done);
  // A dropped transitionend would leave the inline styles behind forever.
  setTimeout(done, 600);
}

function setHasMessages(v) {
  hasMessages = v;
  if (!emptyStateA || !dialogueEl) return;
  slideComposer(function () {
    // The whole stage carries the state, because the composer's position is part
    // of the layout and not a property of the greeting.
    if (stageEl) stageEl.classList.toggle("is-empty", !v);
    if (v) {
      emptyStateA.classList.add("hidden");
      dialogueEl.classList.remove("hidden");
    } else {
      emptyStateA.classList.remove("hidden");
      dialogueEl.classList.add("hidden");
    }
    if (welcomeTail) welcomeTail.classList.toggle("hidden", v);
  });
  // v1.2.1: the readout belongs to the settled layout, so it appears with the
  // composer's move — not before it (see turnMetricsShow).
  if (v) { try { turnMetricsShow(); } catch (e) { softFail("metricsShow", e); } }
}

// --- status ---
// v1.3.2: the composer's send/stop state follows the VISIBLE conversation.
//
// The runtime supports concurrent sessions (session_kernel); the UI did not:
// busy was one global flag, so a turn in conversation A disabled the send
// button in conversation B, and switching to an idle chat could not start work.
// Rebuild the state from the server's list of running sessions on every switch.
// v1.3.3: TTFT is the FIRST token of the turn, measured on the client the
// moment it arrives — not a provider number that only shows up when the turn
// ends. The turn clock starts with "running"; the first text, reasoning or
// tool-call event stamps it, and the end-of-turn provider value overrides it.
var metricsTurnStart = 0;
var metricsTtftDone = false;

function metricsMarkTurnStart() {
  metricsTurnStart = tokRateNow();
  metricsTtftDone = false;
}

function metricsFirstToken() {
  if (metricsTtftDone || !metricsTurnStart) return;
  metricsTtftDone = true;
  var ms = Math.max(1, Math.round(tokRateNow() - metricsTurnStart));
  var txt = t("metrics.ttft", { s: (ms / 1000).toFixed(1) });
  tmSet("tm-ttft", txt);
  var id = currentSessionId || "";
  if (id) {
    var m = sessionMetricMap[id] || {};
    m.ttft = ms;
    sessionMetricMap[id] = m;
    try { localStorage.setItem(SESSION_METRICS_KEY, JSON.stringify(sessionMetricMap)); } catch (e) {}
  }
}

// v3.1.1: one ticket per composer sync. Switching conversations quickly left
// an older `/api/sessions/running` answer in flight; when it landed it fed
// the PREVIOUS conversation's running state into setStatus, so an idle chat
// showed Stop. Only the newest request may write the status now.
var composerSyncToken = 0;
function syncComposerForSession(sessionId) {
  var myToken = ++composerSyncToken;
  return fetch(apiUrl("/api/sessions/running")).then(function (r) { return r.json(); }).then(function (d) {
    if (myToken !== composerSyncToken) return;
    var list = Array.isArray(d.running) ? d.running : [];
    var mine = !!sessionId && list.indexOf(sessionId) !== -1;
    setStatus(mine ? "running" : "idle");
  }).catch(function (e) {
    if (myToken !== composerSyncToken) return;
    // Offline / old server: fall back to "this view is idle", never to a stuck
    // Stop button.
    setStatus("idle");
    softFail("syncComposer", e);
  });
}

// v4.0.1: the pill text follows the UI language, while the canonical status
// (and data-status) stays the server's wire value. "failed" is what
// GET /api/state reports for a broken turn; legacy/duplicate "error" is shown
// with the same failed label and data-status so the two surfaces agree.
function statusLabel(status) {
  const key = "status." + status;
  if (typeof t === "function") {
    const label = t(key);
    if (label && label !== key) return label;
  }
  return status;
}
function canonicalStatus(status) {
  const s = status || "idle";
  return s === "error" ? "failed" : s;
}
function setStatus(status) {
  const s = status || "idle";
  const canonical = canonicalStatus(s);
  if (statusTextEl) {
    statusTextEl.setAttribute("data-status", canonical);
    statusTextEl.textContent = statusLabel(canonical);
    // Calm chrome: idle/completed are not worth a pill; the model ring already
    // says whether the agent is working. Running/cancelling/failed still show.
    statusTextEl.classList.toggle("hidden", canonical === "idle" || canonical === "completed");
  }
  busy = s === "running" || s === "cancelling";
  // A fresh run or a terminal state clears any lingering "stopping" state.
  if (s === "running" || !busy) stopping = false;
  updateSendBtn();
  // UI fix: when the agent returns to idle/completed/error/cancelled, any
  // floating card left over (the ask_user card) must be dismissed so it cannot
  // block the composer / conversation buttons.
  if (!busy) {
    if (askCard) askCard.classList.add("hidden");
    if (confirmModal) confirmModal.classList.add("hidden");
  }
}

// v3.0.6: the label is decided by `CloseComposer.modeFor` — the same function
// the click path uses — so "what the button says" and "what the button does"
// cannot drift apart. (They could: a local `busy` that went false while the
// turn ran showed Send, and the click then sent another message.)
function updateSendBtn() {
  if (!sendBtn) return;
  var mode = (window.CloseComposer && window.CloseComposer.modeFor
    ? window.CloseComposer.modeFor
    : function (status, isStopping) {
        if (isStopping) return "stopping";
        return status === "running" || status === "cancelling" ? "stop" : "send";
      })(busy ? "running" : "idle", stopping);
  if (mode === "stopping") {
    sendBtn.innerHTML = '<svg class="ic"><use href="#i-stop"/></svg><span>' + t("btn.stopping") + '</span>';
    sendBtn.title = t("btn.stopping");
    sendBtn.classList.add("stopping");
    return;
  }
  sendBtn.classList.remove("stopping");
  if (mode === "stop") {
    sendBtn.innerHTML = '<svg class="ic"><use href="#i-stop"/></svg><span>' + t("btn.stop") + '</span>';
    sendBtn.title = t("btn.stop");
  } else {
    sendBtn.innerHTML = '<svg class="ic"><use href="#i-send"/></svg><span>' + t("btn.send") + '</span>';
    sendBtn.title = t("btn.send");
  }
}

// v3.0.6: ask the server whether a turn is live for THIS view. Used by the
// click path, so a click on a button that still says "Send" because a status
// event was dropped cancels the turn instead of queuing another message.
// Returns "running", or "" when this view owns no live turn.
//
// The data source is `/api/sessions/running` — the PER-SESSION list. An earlier
// draft read `/api/state` and compared `active_session_id`, which is wrong twice
// over: `status` is process-wide (any conversation running sets it), and
// `active_session_id` is the conversation being VIEWED, not the one running.
// With A running and B on screen, that probe claimed B was live, so a Send
// click cancelled A and B's message was never sent. The decision itself lives in
// composer_state.js so the behavioural test can drive it.
function probeLiveTurn() {
  if (!window.CloseComposer || !window.CloseComposer.probeLiveTurn) {
    return Promise.resolve("");
  }
  return window.CloseComposer.probeLiveTurn({
    currentSessionId: currentSessionId,
    fetchJson: function (url) {
      return fetch(apiUrl(url)).then(function (r) { return r.json(); });
    },
  }) || Promise.resolve("");
}

function setMode(mode) {
  const m = mode || "do";
  document.querySelectorAll(".mode-seg-btn").forEach(function (b) {
    b.classList.toggle("active", b.dataset.mode === m);
  });
}

function currentMode() {
  const active = document.querySelector(".mode-seg-btn.active");
  return active && active.dataset.mode ? active.dataset.mode : "do";
}

// --- toast ---
let toastTimer = null;
// v4.0.1: errors used to be sticky forever (showError -> showToast(msg, 0, true))
// and the fixed bottom-right toast covered the approval card's buttons. They
// now time out, can be dismissed with the visible close control, and the
// stylesheet lifts the toast clear of an open approval card.
const ERROR_TOAST_MS = 6000;
function hideToast() {
  clearTimeout(toastTimer);
  toastTimer = null;
  if (toastEl) toastEl.classList.add("hidden");
}
function showToast(message, ms, isErr) {
  if (!toastEl) return;
  clearTimeout(toastTimer);
  // v1.0.81: the old heuristic matched the Chinese error prefixes only, so
  // every English failure message rendered in the neutral (non-error) style.
  // The UI is English-only now; match the words it actually produces.
  const err = !!isErr || /\b(error|failed|failure|cannot|could not|unable|refused|denied|invalid|missing|timed out|timeout)\b/i.test(String(message));
  toastEl.classList.remove("hidden");
  toastEl.classList.toggle("err", !!err);
  if (toastMsgEl) toastMsgEl.textContent = message;
  else toastEl.textContent = message;
  // v3.0.6 (I-37): an error toast used to return BEFORE arming the timer, so the
  // duration the caller asked for was ignored and the message stayed on screen
  // forever (the "reconnecting" bar never went away while the stream was live).
  // `err && !ms` means "sticky on purpose" for the few deliberately pinned
  // notices; every ordinary showError now passes a real deadline.
  if (err && !ms) {
    return;
  }
  toastTimer = setTimeout(function () { toastEl.classList.add("hidden"); }, ms || 4000);
}
function showError(msg) {
  showToast(msg, ERROR_TOAST_MS, true);
}
if (toastCloseEl) {
  toastCloseEl.addEventListener("click", function (e) {
    if (e && e.stopPropagation) e.stopPropagation();
    hideToast();
  });
}

// ── v1.0.81: background failures must leave a trace ────────────────────────
// The UI had 30 `.catch(function (e) { softFail("showError", e); })` sites. Every one of them turned a
// failed request into "nothing happened": a stale model label, an empty list
// that looks like "no data", a poll loop that never resumes. The fixes below
// keep the app quiet while things work, but make a persistent failure visible
// (and diagnosable) instead of frozen.
var SOFT_FAILS = [];
var softFailSeen = {};
var linkTrouble = 0;
var linkChipTimer = null;

// v1.0.109-C: the desktop shell runs with devtools disabled, so a page-side
// exception used to die in the console nobody can open. Mirror it into the
// server log (once per 30 s per message) so "the panel is silent" is diagnosable.
var __clientLogSent = {};
function reportClientFailure(kind, where, message, stack) {
  try {
    if (!API_TOKEN) return;
    var k = kind + "|" + where + "|" + message;
    var now = Date.now();
    if (__clientLogSent[k] && now - __clientLogSent[k] < 30000) return;
    __clientLogSent[k] = now;
    var url = apiUrl("/api/client-log");
    __origFetch.call(window, url, {
      method: "POST",
      headers: { "Content-Type": "application/json", "Authorization": "Bearer " + API_TOKEN },
      body: JSON.stringify({
        kind: kind,
        where: String(where || ""),
        message: String(message || ""),
        stack: String(stack || ""),
      }),
    }).catch(function () {});
  } catch (e) {}
}
window.addEventListener("error", function (ev) {
  reportClientFailure(
    "error",
    (ev && ev.filename ? ev.filename : "") + ":" + (ev && ev.lineno ? ev.lineno : "0"),
    (ev && ev.message) || "script error"
  );
});
window.addEventListener("unhandledrejection", function (ev) {
  var r = ev && ev.reason;
  reportClientFailure("rejection", "promise", (r && (r.message || r)) || "unhandled", r && r.stack);
});

function softFail(where, err) {
  var msg = (err && err.message) || String(err || "unknown error");
  reportClientFailure("soft", where, msg, err && err.stack);
  SOFT_FAILS.push({ at: Date.now(), where: where, msg: msg });
  if (SOFT_FAILS.length > 100) SOFT_FAILS.shift();
  // One console line per (where, msg) every 30 s. A 2 s poll that has been
  // failing for a minute produces two lines, not thirty.
  var k = where + "|" + msg;
  var now = Date.now();
  if (!softFailSeen[k] || now - softFailSeen[k] > 30000) {
    softFailSeen[k] = now;
    if (window.console && console.warn) console.warn("[close] " + where + ": " + msg);
  }
  // v1.3.3: a failed AUXILIARY request is not a lost connection. This used to
  // call noteLinkTrouble(), so one poll returning 4xx painted the top bar as
  // "Reconnecting" forever (the 20 s timer was re-armed by the next poll).
  // The chip is now owned by the SSE lifecycle alone (onerror / onopen).
}

function noteLinkTrouble() {
  linkTrouble += 1;
  if (linkTrouble < 3) return; // transient blips stay invisible
  var chip = document.getElementById("link-chip");
  if (!chip) return;
  chip.classList.remove("hidden");
  clearTimeout(linkChipTimer);
  // Self-healing: no further failures for 20 s and the chip goes away.
  linkChipTimer = setTimeout(function () {
    chip.classList.add("hidden");
    linkTrouble = 0;
  }, 20000);
}

function noteLinkOk() {
  if (linkTrouble === 0) return;
  linkTrouble = 0;
  var chip = document.getElementById("link-chip");
  if (chip) chip.classList.add("hidden");
  clearTimeout(linkChipTimer);
}


// --- two-state layout ---
function revealDialogue() {
  setHasMessages(true);
}


// Point markdown image sources at the backend so local screenshots render.
//
// v1.0.76: `show_image`'s `max_width` used to be dead — it was written into the
// tool output as a hint string and never applied to anything. A `#w=<px>`
// fragment now travels with the markdown path and is turned into a real
// `max-width` here. `min(100%, Npx)` keeps the column clamp authoritative, so
// an over-large request can never re-introduce the overflow.
// v1.0.80 — images a tool produced.
//
// The renderer used to recover screenshots by regex-matching a base64 blob in
// the tool output. That could never work: `truncate_output` clips at 2000
// chars, so the closing marker was always cut off and no screenshot was ever
// displayed. Tools now send `images: [{path, caption, width}]` and the file is
// fetched through `/api/asset`.
// P2-3: the master API token is NO LONGER placed in an <img> URL. A local
// path is loaded through a short-lived, single-use token minted with the
// Authorization header (see startHydrateAsset); the URL itself only carries
// that one-time capability.
function assetLocalPath(path) {
  if (!path) return "";
  if (/^(https?:|data:|blob:|\/api\/)/i.test(String(path))) return "";
  return String(path).replace(/^file:\/\//, "");
}

function assetSrcFor(path) {
  if (!path) return "";
  if (/^(https?:|blob:|data:|\/api\/)/i.test(path)) return path;
  var clean = String(path).replace(/^file:\/\//, "");
  // v1.0.83: absolute, not relative. A relative "/api/asset…" only resolves
  // correctly when the document origin IS the loopback server. WebView falls
  // back to `tauri://localhost` if the external URL cannot be built, and there
  // the relative form resolves against the Tauri asset protocol and 404s —
  // which is exactly what a broken-image glyph looks like.
  return API_BASE + "/api/asset?path=" + encodeURIComponent(clean);
}

// Mint a one-time asset token for `clean` and point the <img> at the resulting
// URL. `img.__assetSeq` cancels a stale mint if the element was retried again.
function startHydrateAsset(img) {
  if (!img || !img.getAttribute) return;
  var clean = img.getAttribute("data-asset-path");
  if (!clean) return;
  var seq = (img.__assetSeq || 0) + 1;
  img.__assetSeq = seq;
  var headers = {};
  if (API_TOKEN) headers["Authorization"] = "Bearer " + API_TOKEN;
  fetch(API_BASE + "/api/asset/token?path=" + encodeURIComponent(clean), { headers: headers })
    .then(function (r) { return r.ok ? r.json() : Promise.reject(new Error("token HTTP " + r.status)); })
    .then(function (d) {
      if (img.__assetSeq !== seq) return;
      if (!d || !d.ok || !d.token) throw new Error("no asset token");
      img.src = API_BASE + "/api/asset?path=" + encodeURIComponent(clean) + "&asset_token=" + encodeURIComponent(d.token);
    })
    .catch(function () {
      if (img.__assetSeq !== seq) return;
      img.setAttribute("src", "");
      try { img.dispatchEvent(new Event("error")); } catch (e) {}
    });
}

function assetPathFromUrl(src) {
  var m = /[?&]path=([^&]*)/.exec(String(src || ""));
  if (!m) return "";
  try { return decodeURIComponent(m[1]); } catch (e) { return m[1]; }
}

// Hydrate <img data-asset-path> nodes as soon as they enter the DOM (rendered
// markdown, tool screenshots, replayed transcripts).
function hydrateAssetImages(root) {
  if (!root) return;
  var nodes = [];
  if (root.matches && root.matches("img")) nodes.push(root);
  if (root.querySelectorAll) nodes = nodes.concat(Array.prototype.slice.call(root.querySelectorAll("img")));
  for (var i = 0; i < nodes.length; i++) {
    var img = nodes[i];
    if (img.__assetStarted) continue;
    if (!img.getAttribute("data-asset-path")) {
      var rawSrc = img.getAttribute("src") || "";
      // A legacy/replayed /api/asset?path=… URL without an asset_token is
      // upgraded to the one-time-token path instead of requesting and 401ing.
      if (rawSrc.indexOf("/api/asset?") !== -1 && rawSrc.indexOf("asset_token=") === -1) {
        var p = assetPathFromUrl(rawSrc);
        if (p) img.setAttribute("data-asset-path", p);
      }
    }
    if (img.getAttribute("data-asset-path")) {
      img.__assetStarted = true;
      startHydrateAsset(img);
    }
  }
}

if (typeof document !== "undefined" && typeof MutationObserver !== "undefined" && document.documentElement) {
  try {
    new MutationObserver(function (muts) {
      for (var i = 0; i < muts.length; i++) {
        var added = muts[i].addedNodes || [];
        for (var j = 0; j < added.length; j++) {
          if (added[j] && added[j].nodeType === 1) hydrateAssetImages(added[j]);
        }
      }
    }).observe(document.documentElement, { childList: true, subtree: true });
  } catch (e) {}
}
