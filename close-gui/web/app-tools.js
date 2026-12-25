// ===== v1.0.132 — tool-call skeleton cards ================================
// A model writing a large file streams the tool arguments for a long time (a
// Tetris HTML is tens of KB). The old UI showed NOTHING until the whole reply
// finished, because a tool call only arrived complete. tool_call_preparing is
// emitted the moment the NAME is known, so a skeleton card appears at once and
// is TAKEN OVER in place by tool_call_started: one card per call, no duplicate,
// no layout jump. Skeletons never touch the DB — they are not tool rows.
function formatArgBytes(bytes) {
  var n = Number(bytes) || 0;
  if (n < 1024) return n + " B";
  if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
  return (n / (1024 * 1024)).toFixed(1) + " MB";
}

function preparingSubLabel(bytes) {
  return t("tool.preparing", { size: formatArgBytes(bytes) });
}

function preparingSkeletons() {
  if (!messageListEl) return [];
  return Array.prototype.slice.call(
    messageListEl.querySelectorAll(".tool-card[data-prep]")
  );
}

function preparingSkeletonFor(index, name) {
  var all = preparingSkeletons();
  for (var i = 0; i < all.length; i++) {
    if (all[i].getAttribute("data-prep") === String(index) &&
        all[i].getAttribute("data-prep-name") === String(name || "")) {
      return all[i];
    }
  }
  return null;
}

function updatePreparingSkeleton(card, bytes) {
  if (!card) return card;
  var n = Number(bytes) || 0;
  card.setAttribute("data-prep-bytes", String(n));
  var sub = card.querySelector(".tool-sub");
  if (sub) sub.textContent = preparingSubLabel(n);
  return card;
}

function createPreparingSkeleton(index, name, bytes) {
  // Built by the SAME builder as the authoritative card, so taking it over is
  // just filling in fields — the head, toggle handler and detail pane already
  // exist and the element never has to be replaced.
  var card = buildToolCard({
    id: "",
    name: name,
    args: "",
    status: "running",
    ms: 0,
    labels: toolStatusLabels(),
    replay: false,
  });
  card.classList.add("tool-preparing");
  card.setAttribute("data-prep", String(index));
  card.setAttribute("data-prep-name", name);
  card.setAttribute("data-prep-bytes", String(Number(bytes) || 0));
  card.dataset.tool = name;
  card.dataset.toolState = "preparing";
  card.dataset.status = "preparing";
  var sub = card.querySelector(".tool-sub");
  if (sub) {
    sub.className = "tool-sub preparing";
    sub.textContent = preparingSubLabel(bytes);
  }
  if (typeof enterToolRow === "function") enterToolRow(card);
  messageListEl.appendChild(card);
  groupToolCard(card);
  scrollToBottom();
  return card;
}

function handleToolPreparing(evt) {
  if (!messageListEl || !evt) return null;
  var index = Number(evt.index || 0);
  var name = String(evt.name || "");
  if (!name) return null;
  var bytes = Number(evt.args_bytes || 0);
  var card = preparingSkeletonFor(index, name);
  if (card) {
    // Same call, later byte count: update in place, never add a second card.
    return updatePreparingSkeleton(card, bytes);
  }
  return createPreparingSkeleton(index, name, bytes);
}

// Hand the oldest unclaimed skeleton whose NAME matches the call that just
// became authoritative to that call. Returns null when there is no skeleton
// (a non-streaming provider, or a proxy that never sent a delta) — the caller
// then builds the card the old way.
function claimPreparingSkeleton(evt) {
  var name = String((evt && evt.name) || "");
  var all = preparingSkeletons();
  for (var i = 0; i < all.length; i++) {
    var card = all[i];
    if (card.getAttribute("data-prep-name") !== name) continue;
    card.classList.remove("tool-preparing");
    card.removeAttribute("data-prep");
    card.removeAttribute("data-prep-name");
    card.removeAttribute("data-prep-bytes");
    card.setAttribute("data-call", String((evt && evt.tool_call_id) || ""));
    card.dataset.toolState = "running";
    card.dataset.status = "running";
    card.dataset.tool = name || card.dataset.tool || "tool";
    var sub = card.querySelector(".tool-sub");
    if (sub) {
      sub.className = "tool-sub running";
      sub.textContent = t("tool.runningShort");
    }
    var preview = card.querySelector(".tool-args-preview");
    // v3.0.5 (B-15): a preview is a summary too. When there is nothing
    // usable to show it says so, in the UI language - it never prints raw
    // JSON, and it never leaves a blank line where a summary belongs.
    if (preview && evt.args) preview.textContent = summarizeArgs(evt.args) || t("tool.noparams");
    ensureToolCardRuntimeShape(card, evt);
    // R24-B: an empty argument object must not reach the pane as "{}".
    var argsText = toolArgsText(evt.args);
    var argsPre = card.querySelector(".tool-detail .tool-args");
    if (argsPre && !argsPre.textContent) argsPre.textContent = argsText;
    // v3.0.6 (I-56): the SSE event carries complete arguments and no args_complete
    // key, so the old `!== false` guard could never fire.
    rememberCardArgs(card, evt.args, argsCompleteOf(evt));
    // R24-A: the skeleton was built with NO arguments, so its row said
    // "已执行" with nothing after it and "已编辑 {}" at the end. The
    // authoritative call carries the real arguments; the row is rebuilt with
    // the SAME renderer the replayed card uses. There is no second row
    // builder in this file - this path only feeds data.
    if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.updateRow === "function") {
      CloseToolCard.updateRow(document, card, name, evt.args || {}, "running", null,
        { argsComplete: evt.args_complete !== false });
    }
    if (typeof renderPatchDiff === "function") renderPatchDiff(card, { name: name, args: evt.args });
    return card;
  }
  return null;
}

// A turn ended (done / error / cancelled): any skeleton that was never claimed
// is a call that never materialised. Remove it, and remove a tool group whose
// only cards were skeletons.
function clearPreparingSkeletons() {
  if (!messageListEl) return 0;
  var all = preparingSkeletons();
  for (var i = 0; i < all.length; i++) {
    if (all[i].parentNode) all[i].parentNode.removeChild(all[i]);
  }
  var bodies = messageListEl.querySelectorAll(".tool-group-body");
  for (var j = 0; j < bodies.length; j++) {
    var body = bodies[j];
    if (body.querySelector(".tool-card")) continue;
    var head = body.previousElementSibling;
    if (body.parentNode) body.parentNode.removeChild(body);
    if (head && head.classList && head.classList.contains("tool-group-head") && head.parentNode) {
      head.parentNode.removeChild(head);
    }
  }
  return all.length;
}

function renderToolCard(evt, allowClaim) {
  currentAssistantBubble = null;
  const callId = evt.tool_call_id || "";
  if (callId) {
    const existing = toolCardEl(callId);
    if (existing) {
      // A replayed start, a retry, or a start racing history is the SAME call.
      // Never manufacture a second card or regress a terminal card to running.
      ensureToolCardRuntimeShape(existing, evt);
      // R24-A: the row is rebuilt from the REAL arguments of the call, so a card
      // that was born as a skeleton says what the call really was. A card
      // that is already finished keeps its finished row.
      if (existing.dataset.finalized !== "1"
          && typeof CloseToolCard !== "undefined"
          && typeof CloseToolCard.updateRow === "function") {
        CloseToolCard.updateRow(document, existing,
          evt.name || existing.dataset.tool || "tool", evt.args || {}, "running", null,
          { argsComplete: argsCompleteOf(evt) });
        rememberCardArgs(existing, evt.args, argsCompleteOf(evt));
      }
      return existing;
    }
    if (allowClaim) {
      // v1.0.132: a skeleton was already on screen for this call. It becomes
      // the real card here — same element, same position, no duplicate.
      const claimed = claimPreparingSkeleton(evt);
      if (claimed) {
        scrollToBottom();
        return claimed;
      }
    }
  }
  const card = buildToolCard({
    id: callId,
    name: evt.name || "tool",
    // R24-B: "{}" is not an argument object; it is the absence of one.
    args: toolArgsText(evt.args),
    status: "running",
    ms: 0,
    labels: toolStatusLabels(),
    replay: false,
    // v3.0 R6-A: a sub-agent envelope is named after the real sub-session.
    // The boa contract harness evaluates single functions out of the shared
    // client scope, so an optional layer is called only when it is present.
    subagentName: (typeof subagentDisplayName === "function") ? subagentDisplayName(evt) : "",
  });
  card.dataset.toolState = "running";
  card.dataset.status = "running";
  rememberCardArgs(card, evt.args);
  // v1.7.0: the group header reports the wall-clock time of the run, so every
  // live card records when it started.
  card.dataset.startedAt = String(Date.now());
  if (typeof enterToolRow === "function") enterToolRow(card);
  messageListEl.appendChild(card);
  groupToolCard(card);
  // v3.0 R6-A: the whole turn gets ONE receipt line above its first call.
  if (typeof ensureTurnHead === "function") ensureTurnHead(card);
  scrollToBottom();
  return card;
}

/// The real name of the sub-agent a call spawned, or "" when this is not one.
///
/// There is no separate "name" field: the closest real identity is the task
/// title the model gave the call, and — once the call reports its child
/// session — the title of that session from the sidebar list. Both are data; a
/// placeholder like "Worker" would be invented, so it is never used.
function subagentDisplayName(evt) {
  var name = String((evt && evt.name) || "").toLowerCase();
  if (name !== "spawn_agent" && name !== "close_dispatch") return "";
  var a = (evt && evt.args) || {};
  if (a && typeof a === "object" && a.title) return String(a.title);
  var blob = String((evt && (evt.output || evt.result || evt.error)) || "");
  var m = /session[_\s:]+([0-9a-fA-F-]{6,})/.exec(blob);
  if (m) {
    var s = findSession(m[1].split("-").slice(0, 1)[0]) || findSession(m[1]);
    if (s && s.title) return String(s.title).replace(/^\[Close\]\s*/, "");
  }
  return "";
}

// --- v3.0 R6-A: one receipt per turn ---------------------------------------
//
// The group header counts the CALLS of a run; the turn receipt says how long
// the whole turn took and how fast the model ran. Two questions, two lines:
// before R6 both carried a duration, so the same number was printed twice.

/// The user message that opened the turn this node belongs to.
function turnScopeOf(node) {
  var cur = node;
  while (cur && cur.previousElementSibling) {
    cur = cur.previousElementSibling;
    if (cur.classList && cur.classList.contains("msg") && cur.classList.contains("user")) return cur;
  }
  return null;
}

/// Every tool card of the turn that `head` opens.
function turnCardsOf(head) {
  var out = [];
  var node = head.nextElementSibling;
  while (node) {
    if (node.classList && node.classList.contains("msg") && node.classList.contains("user")) break;
    if (node.classList) {
      if (node.classList.contains("tool-card")) out.push(node);
      else if (node.classList.contains("tool-group-body")) {
        Array.prototype.push.apply(out, node.querySelectorAll(".tool-card"));
      }
    }
    node = node.nextElementSibling;
  }
  return out;
}

function buildTurnHead() {
  var head = document.createElement("div");
  head.className = "turn-head";
  var btn = document.createElement("button");
  btn.type = "button";
  btn.className = "turn-head-toggle";
  btn.setAttribute("aria-expanded", "true");
  btn.innerHTML = '<svg class="ic chev"><use href="#i-chevron-down"/></svg>';
  var label = document.createElement("span");
  label.className = "turn-head-label";
  btn.appendChild(label);
  btn.addEventListener("click", function () { toggleTurn(head); });
  head.appendChild(btn);
  var rate = document.createElement("span");
  rate.className = "turn-head-rate";
  head.appendChild(rate);
  head._label = label;
  head._rate = rate;
  return head;
}

/// Put the turn's receipt right under the user message that opened it, once.
function ensureTurnHead(card) {
  if (!messageListEl || !card) return null;
  var scope = turnScopeOf(card);
  if (!scope) return null;
  var first = scope.nextElementSibling;
  if (first && first.classList && first.classList.contains("turn-head")) {
    updateTurnHead(first);
    return first;
  }
  var head = buildTurnHead();
  scope.insertAdjacentElement("afterend", head);
  updateTurnHead(head);
  return head;
}

/// 共执行 7 分 55 秒 — wall clock from the first call to the last one.
function updateTurnHead(head) {
  if (!head || !head._label) return;
  var cards = turnCardsOf(head);
  var start = 0;
  var end = 0;
  var running = false;
  for (var i = 0; i < cards.length; i += 1) {
    var s = Number(cards[i].dataset.startedAt || 0);
    if (!s) continue;
    if (!start || s < start) start = s;
    var e = Number(cards[i].dataset.endedAt || 0);
    if (e) { if (e > end) end = e; } else { running = true; }
  }
  if (start) {
    var span = ((running || !end) ? Date.now() : end) - start;
    var text = CloseToolCard.turnReceiptText(span);
    if (text) head._label.textContent = text;
  }
  if (head._rate) {
    var r = (typeof liveRate === "number" && liveRate > 0) ? Math.round(liveRate) : 0;
    head._rate.textContent = r > 0 ? CloseToolCard.rateText(r) : "";
  }
}

/// The active turn is the last one; the ticker and the metrics strip both
/// refresh through here.
function updateActiveTurnHead() {
  if (!messageListEl) return;
  var heads = messageListEl.querySelectorAll(".turn-head");
  if (heads.length) updateTurnHead(heads[heads.length - 1]);
}

/// Fold or unfold the WHOLE turn: every group and every detail under it.
function toggleTurn(head) {
  var collapsed = !head.classList.contains("collapsed");
  head.classList.toggle("collapsed", collapsed);
  var btn = head.querySelector(".turn-head-toggle");
  if (btn) {
    btn.classList.toggle("collapsed", collapsed);
    btn.setAttribute("aria-expanded", collapsed ? "false" : "true");
  }
  var node = head.nextElementSibling;
  while (node) {
    if (node.classList && node.classList.contains("msg") && node.classList.contains("user")) break;
    if (node.classList && node.classList.contains("tool-group-body")) {
      var gh = node.previousElementSibling;
      if (gh && gh.classList.contains("tool-group-head")) setGroupCollapsed(gh, node, collapsed);
      else if (collapsed) { node.classList.add("collapsed"); node.style.overflow = "hidden"; node.inert = true; }
      else { node.classList.remove("collapsed"); node.style.overflow = "visible"; node.inert = false; }
    }
    node = node.nextElementSibling;
  }
}

/// A finished sub-agent takes the REAL title of its child session on the row.
function refreshSubagentRow(card, evt, status) {
  if (!card || typeof CloseToolCard === "undefined" || typeof CloseToolCard.updateRow !== "function") return;
  var args = evt && evt.args ? evt.args : cardArgs(card);
  // v3.1.1: every error terminal (denied/timed_out/cancelled too) must keep the
  // failure row; only "error" was mapped before, so a denied/cancelled sub-agent
  // turned green with completion counts.
  var state = (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.isErrorStatus === "function"
    && CloseToolCard.isErrorStatus(status)) ? "error" : "ok";
  // R24-A: the same renderer, called again with the facts of the finished call.
  CloseToolCard.updateRow(document, card,
    card.dataset.tool,
    args || {},
    state,
    (evt && (evt.error || evt.output)) || null,
    { subagentName: (evt && evt._subagentName) || subagentDisplayName(evt) });
}


// Single-line args summary for the tool head preview.
// v1.0.104: the implementation lives in `tool_card.js` so the live card, the
// replayed card and the tool-result renderer cannot drift apart.
function summarizeArgs(args) {
  // The module is loaded before this file in the app; a sliced contract harness
  // may not have it, and a missing preview must never break a card.
  if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.summarizeArgs === "function") {
    return CloseToolCard.summarizeArgs(args);
  }
  return String(args == null ? "" : args);
}

// R24-B: the arguments of a call, as text.
//
// An EMPTY argument object is not "{}": it is nothing. The pane leaves it
// empty and the row says the parameters are unavailable, instead of printing
// a JSON shell that reads like a file name.
function toolArgsText(args) {
  if (args == null) return "";
  if (typeof args === "string") return args;
  if (typeof args === "object" && !Object.keys(args).length) return "";
  try {
    return JSON.stringify(args);
  } catch (e) {
    return String(args);
  }
}

// The arguments a card was built with. A live finish event does not carry the
// arguments (the protocol sends them once, at the start), so the card keeps
// its own copy and the row is rebuilt from it.
function cardArgs(card) {
  if (!card) return {};
  var raw = card.dataset ? card.dataset.toolArgs : "";
  if (raw) {
    try { return JSON.parse(raw); } catch (e) { /* fall through */ }
  }
  var pre = card.querySelector ? card.querySelector(".tool-detail .tool-args") : null;
  if (pre && pre.textContent) {
    try { return JSON.parse(pre.textContent); } catch (e) { /* not JSON */ }
  }
  return {};
}

// Remember the arguments on the card, so a later event can rebuild the row.
//
// `complete` says whether the arguments arrived WHOLE. A truncated payload has
// no counts to give: a row that says "+17 -0" after seeing half a patch would
// be a number nobody measured.
function rememberCardArgs(card, args, complete) {
  if (!card || !card.dataset) return;
  var text = toolArgsText(args);
  if (text) card.dataset.toolArgs = text;
  card.dataset.toolArgsComplete = complete === false ? "0" : "1";
}

/// Did this event carry the call's WHOLE argument object? (v3.0.6, I-56)
///
/// Only the protocol path can clip a preview; the legacy event is complete, so
/// an absent key means TRUE and only an explicit false means clipped.
function argsCompleteOf(evt) {
  return !(evt && evt.args_complete === false);
}

// Whether the arguments on the card are the complete ones.
function cardArgsComplete(card) {
  if (!card || !card.dataset) return true;
  return card.dataset.toolArgsComplete !== "0";
}

// P14 task 3: group consecutive same-turn tool calls into a collapsible group.
// v3.0 R12-B: the row that was just added grows in (80ms). The class is
// removed when the animation ends, so it never pins a max-height on a settled
// row — the "clipped content you cannot scroll to" bug that R7 fixed.
function enterToolRow(card) {
  if (!card || !card.classList || !card.classList.add) return card;
  card.classList.add("row-in");
  var done = function () {
    card.classList.remove("row-in");
    if (card.removeEventListener) card.removeEventListener("animationend", done);
  };
  if (card.addEventListener) card.addEventListener("animationend", done);
  setTimeout(done, 200);
  return card;
}

function groupToolCard(card) {
  const prev = card.previousElementSibling;
  // v1.1.22: this body was folded under a finished answer. A tool that runs
  // AFTER the answer starts is new work, so it gets a new group.
  if (prev && prev.classList.contains("tool-group-body") && prev.dataset.folded === "1") {
    const head = document.createElement("div");
    head.className = "tool-group-head";
    head.setAttribute("role", "button");
    head.tabIndex = 0;
    head.setAttribute("aria-expanded", "true");
    head.innerHTML = '<svg class="ic sm chev"><use href="#i-chevron-down"/></svg>';
    const label = document.createElement("span");
    label.className = "tool-group-label";
    head.appendChild(label);
    const body = document.createElement("div");
    body.className = "tool-group-body";
    prev.insertAdjacentElement("afterend", head);
    head.insertAdjacentElement("afterend", body);
    body.appendChild(card);
    updateGroupHead(body);
    // v1.7.0: a group replayed from history is a finished receipt, so it opens
    // collapsed; a live group stays open while the tools run.
    if (groupIsReplay(body)) collapseGroupNow(head, body); else ensureGroupTicker();
    head.addEventListener("click", function () {
      setGroupCollapsed(head, body, !head.classList.contains("collapsed"));
    });
    head.addEventListener("keydown", function (ev) {
      if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
      if (ev.key !== "Enter" && ev.key !== " " && ev.key !== "Spacebar") return;
      ev.preventDefault();
      setGroupCollapsed(head, body, !head.classList.contains("collapsed"));
    });
    return;
  }
  if (prev && prev.classList.contains("tool-group-body")) {
    prev.appendChild(card);
    updateGroupHead(prev);
    const head = prev.previousElementSibling;
    // v1.7.0: a running group stays OPEN. Folding it mid-run hid the work the
    // user is watching; the fold now happens once, when the answer starts.
    if (head && head.classList.contains("tool-group-head") &&
        !head.classList.contains("collapsed")) {
      reflowGroupBody(prev);
    }
    if (card.dataset.toolState === "running") ensureGroupTicker();
    return;
  }
  if (prev && prev.classList.contains("tool-card") && !prev.classList.contains("artifact-card")) {
    const head = document.createElement("div");
    head.className = "tool-group-head";
    // v1.0.89: the header used to be a click-only <div> -- not focusable, not
    // operable from the keyboard, and with no expanded state for assistive
    // tech. It now behaves like the button it looks like.
    head.setAttribute("role", "button");
    head.tabIndex = 0;
    head.setAttribute("aria-expanded", "true");
    head.innerHTML = '<svg class="ic sm chev"><use href="#i-chevron-down"/></svg>';
    const label = document.createElement("span");
    label.className = "tool-group-label";
    head.appendChild(label);
    const body = document.createElement("div");
    body.className = "tool-group-body";
    prev.replaceWith(head);
    head.insertAdjacentElement("afterend", body);
    body.appendChild(prev);
    body.appendChild(card);
    updateGroupHead(body);
    head.addEventListener("click", function () {
      setGroupCollapsed(head, body, !head.classList.contains("collapsed"));
    });
    head.addEventListener("keydown", function (ev) {
      if (typeof isImeEvent === "function" && isImeEvent(ev)) return;
      if (ev.key !== "Enter" && ev.key !== " " && ev.key !== "Spacebar") return;
      ev.preventDefault();
      setGroupCollapsed(head, body, !head.classList.contains("collapsed"));
    });
    // v1.7.0: no mid-run auto-fold. The whole group folds exactly once, when
    // the answer for this turn starts (see foldTraceForSummary), so N calls stay
    // visible while they run.
    if (groupIsReplay(body)) collapseGroupNow(head, body); else ensureGroupTicker();
  }
}

// v1.0.81 / v1.0.89: animate a tool group open/closed, and NEVER keep an inline
// `max-height` once settled — a pin that outlives the transition clips content
// that scrolling cannot reach (v3.0 R12-B: matches the 120ms transition).
var GROUP_ANIM_MS = 120;

function clearGroupPin(body) {
  if (body._grpTimer) { clearTimeout(body._grpTimer); body._grpTimer = null; }
  if (body._grpDone) {
    body.removeEventListener("transitionend", body._grpDone);
    body._grpDone = null;
  }
}

// Settle an open group: drop the pin and stop clipping.
function settleGroupOpen(body) {
  clearGroupPin(body);
  body.style.maxHeight = "";
  body.style.overflow = "visible";
}

// Called when content is appended to / grows inside an open group. If a pin is
// still in flight we extend it to the new height; if the group has already
// settled there is nothing to do (no pin, no clipping).
function reflowGroupBody(body) {
  if (!body || body.classList.contains("collapsed")) return;
  if (!body.style.maxHeight) return;
  const h = body.scrollHeight;
  if (h > parseFloat(body.style.maxHeight || "0")) body.style.maxHeight = h + "px";
}

function setGroupCollapsed(head, body, collapsed) {
  const reduce = window.matchMedia &&
    window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  clearGroupPin(body);
  head.classList.toggle("collapsed", collapsed);
  if (head.setAttribute) head.setAttribute("aria-expanded", collapsed ? "false" : "true");
  // `inert` never affects layout, so measuring scrollHeight below stays exact.
  // On expand we must clear it BEFORE measuring or focus is stuck outside.
  if (!collapsed) body.inert = false;

  if (reduce || !body.scrollHeight) {
    body.classList.toggle("collapsed", collapsed);
    body.style.maxHeight = "";
    body.style.overflow = collapsed ? "hidden" : "visible";
    if (collapsed) body.inert = true;
    return;
  }

  if (collapsed) {
    // Pin the current height first, otherwise the browser has nothing to
    // interpolate from (the class change alone would jump).
    body.style.maxHeight = body.scrollHeight + "px";
    body.style.overflow = "hidden";
    void body.offsetHeight; // force a style flush so the transition starts
    body.classList.add("collapsed");
    body.style.maxHeight = "0px";
    body._grpDone = function (ev) {
      if (ev.target !== body || ev.propertyName !== "max-height") return;
      // `.collapsed` already supplies max-height:0, so the inline pin is
      // redundant from here on and must not survive into a later expand.
      clearGroupPin(body);
      body.style.maxHeight = "";
      body.inert = true;
    };
    body.addEventListener("transitionend", body._grpDone);
    body._grpTimer = setTimeout(function () {
      clearGroupPin(body);
      body.style.maxHeight = "";
      body.inert = true;
    }, GROUP_ANIM_MS + 120);
    return;
  }

  body.classList.remove("collapsed");
  body.style.overflow = "hidden";
  body.style.maxHeight = body.scrollHeight + "px";
  body._grpDone = function (ev) {
    if (ev.target !== body || ev.propertyName !== "max-height") return;
    settleGroupOpen(body);
  };
  body.addEventListener("transitionend", body._grpDone);
  // Safety net: if transitionend is swallowed the pin would clip forever.
  body._grpTimer = setTimeout(function () { settleGroupOpen(body); }, GROUP_ANIM_MS + 120);
}

function updateGroupHead(body) {
  const head = body.previousElementSibling;
  if (!head || !head.classList.contains("tool-group-head")) return;
  const n = body.querySelectorAll(".tool-card").length;
  const label = head.querySelector(".tool-group-label");
  if (!label) return;
  // v1.7.0: the header is a receipt of the whole run — "共执行 12 秒 · 5 个工具".
  const span = groupSpanMs(body);
  const dur = span == null ? "" : formatGroupDuration(span);
  // v1.0.68: a run made ONLY of sub-agent spawns reads as one thing, so it gets
  // a dedicated label instead of the generic tool counter.
  if (groupIsSubAgents(body)) {
    const running = body.querySelectorAll('.tool-card[data-tool="spawn_agent"] .tool-sub.running').length;
    const base = running ? t("tool.subagentsGroupRunning", { n: n, r: running }) : t("tool.subagentsGroup", { n: n });
    setGroupHeadLabel(label, base, {});
    return;
  }
  // v3.0 R6-A: the header is a SENTENCE — 思考 2 次，执行 3 条命令 — in a fixed
  // order (thinking, running, reading, editing, searching, other), comma-joined,
  // and WITHOUT a duration. The duration belongs to the turn receipt above; it
  // read as duplication when both said it.
  //
  // The counts come from the cards in this body — the host is never handed a
  // number, so the header cannot claim work the transcript does not show. The
  // phrases come from the shared table, so the CLI says the same sentence.
  const counts = groupCategoryCounts(body);
  const parts = (typeof CloseToolCard !== "undefined" && CloseToolCard.summaryParts)
    ? CloseToolCard.summaryParts(counts)
    : [];
  if (!parts.length) {
    // Nothing countable (old cards without a class): keep the old receipt.
    setGroupHeadLabel(label, t("tool.group.count"), { n: n });
    return;
  }
  setGroupHeadParts(label, parts);
}

// v2.1: the fixed order of the header's classes and the key each one renders.
var GROUP_CAT_ORDER = ["think", "run", "read", "write", "search", "other"];
var GROUP_CAT_KEYS = {
  think: "tool.sum.think",
  run: "tool.sum.run",
  read: "tool.sum.read",
  write: "tool.sum.write",
  search: "tool.sum.search",
  other: "tool.sum.other",
};

// v3.0 R7-0: a thought is NOT a card — it belongs to the last group that starts
// before it (or to the turn's first group). Also tested as
// CloseToolCard.assignThinks.
var THINK_SELECTOR = ".ref-think, [data-reasoning], .reasoning-block";

// Count the group's own cards by class. A card built by an older path has no
// data-sum, so its tool name is classified on the spot instead of being dropped
// from the header.
function groupCategoryCounts(body) {
  const counts = { think: 0, run: 0, read: 0, write: 0, search: 0, other: 0 };
  const cards = body ? body.querySelectorAll(".tool-card") : [];
  for (let i = 0; i < cards.length; i += 1) {
    let cat = cards[i].dataset.sum;
    if (!cat && typeof CloseToolCard !== "undefined" && typeof CloseToolCard.summaryCat === "function") {
      cat = CloseToolCard.summaryCat(cards[i].dataset.tool);
    }
    if (Object.prototype.hasOwnProperty.call(counts, cat)) counts[cat] += 1;
    else counts.other += 1;
  }
  counts.think += groupThinkCount(body);
  return counts;
}

/// How many reasoning blocks of this turn belong to `body`.
///
/// Walked in document order inside the turn (from the user message that opened
/// it to the next one), because that order IS the attribution: a thought after
/// a group's first call belongs to that group even though the group body sits
/// earlier in the DOM.
function groupThinkCount(body) {
  if (!body || !messageListEl || typeof CloseToolCard === "undefined"
      || typeof CloseToolCard.assignThinks !== "function") return 0;
  const scope = turnScopeOf(topLevelOf(body));
  let node = scope ? scope.nextElementSibling : messageListEl.firstElementChild;
  const bodies = [];
  const thinks = [];
  let cursor = 0;
  while (node) {
    if (node.classList && node.classList.contains("msg") && node.classList.contains("user")) break;
    if (node.classList && node.classList.contains("tool-group-body")) {
      if (node === body) bodies.push({ at: cursor, mine: true });
      else bodies.push({ at: cursor, mine: false });
    }
    const found = (node.querySelectorAll ? node.querySelectorAll(THINK_SELECTOR) : []);
    if (node.matches && node.matches(THINK_SELECTOR)) thinks.push(cursor++);
    for (let i = 0; i < found.length; i += 1) thinks.push(cursor++);
    cursor += 1;
    node = node.nextElementSibling;
  }
  const counts = CloseToolCard.assignThinks(
    bodies.map(function (b) { return b.at; }),
    thinks
  );
  for (let i = 0; i < bodies.length; i += 1) {
    if (bodies[i].mine) return counts[i] || 0;
  }
  return 0;
}

/// The transcript-level ancestor of `node` (the .msg, group body or card that
/// is a direct child of the message list). Turn walking only makes sense there.
function topLevelOf(node) {
  let cur = node;
  while (cur && cur.parentElement && cur.parentElement !== messageListEl) cur = cur.parentElement;
  return cur || node;
}

/// Re-render every group header of the turn `node` belongs to.
///
/// A thought block is created (and collapsed) after the cards of its group have
/// already been counted, so the header has to be refreshed when one appears or
/// settles. Without this the count would only be right after the next tool call.
function refreshGroupHeadsInTurn(node) {
  if (!messageListEl || !node) return;
  if (typeof updateGroupHead !== "function") return;
  // `node` may be a reasoning block INSIDE an assistant bubble. Its siblings
  // are the bubble's children, so walking them finds no turn at all — the first
  // version of this silently refreshed nothing. Start from the bubble itself.
  const scope = turnScopeOf(topLevelOf(node));
  let cur = scope ? scope.nextElementSibling : messageListEl.firstElementChild;
  while (cur) {
    if (cur.classList && cur.classList.contains("msg") && cur.classList.contains("user")) break;
    if (cur.classList && cur.classList.contains("tool-group-body")) updateGroupHead(cur);
    cur = cur.nextElementSibling;
  }
}

// Fill a translated template into `label`, wrapping every placeholder value in
// a .tgh-num span (tabular figures, one step darker than the ghost verb).
function setGroupHeadLabel(label, template, values) {
  label.textContent = "";
  const s = String(template);
  let i = 0;
  while (i < s.length) {
    const open = s.indexOf("{", i);
    const close = open === -1 ? -1 : s.indexOf("}", open);
    if (open === -1 || close === -1) {
      label.appendChild(document.createTextNode(s.slice(i)));
      break;
    }
    if (open > i) label.appendChild(document.createTextNode(s.slice(i, open)));
    const key = s.slice(open + 1, close);
    if (Object.prototype.hasOwnProperty.call(values, key) && values[key] != null) {
      const num = document.createElement("span");
      num.className = "tgh-num";
      num.textContent = String(values[key]);
      label.appendChild(num);
    } else {
      label.appendChild(document.createTextNode(s.slice(open, close + 1)));
    }
    i = close + 1;
  }
}

// v3.0 R6-A: fill several phrases into one header, joined by the table's own
// separator (，). Each phrase keeps its template (word order is language
// specific) and its number still becomes a .tgh-num span, so it stays tabular.
function setGroupHeadParts(label, parts) {
  const values = {};
  const chunks = [];
  for (let i = 0; i < parts.length; i += 1) {
    const ph = "v" + i;
    values[ph] = parts[i].n;
    chunks.push(String(parts[i].tpl).split("{n}").join("{" + ph + "}"));
  }
  const sep = (typeof CloseToolCard !== "undefined" && CloseToolCard.summarySeparator)
    ? CloseToolCard.summarySeparator()
    : ", ";
  setGroupHeadLabel(label, chunks.join(sep), values);
}

// True when every card in the group was produced by `spawn_agent`.
function groupIsSubAgents(body) {
  const cards = body.querySelectorAll(".tool-card");
  if (!cards.length) return false;
  for (let i = 0; i < cards.length; i++) {
    if (cards[i].dataset.tool !== "spawn_agent") return false;
  }
  return true;
}

// v1.7.0: a group of N finished calls reads as ONE line: how long the whole
// run took and how many tools it used. The number is wall-clock (first tool
// start → last tool end), because that is what the user waited.
function formatGroupDuration(ms) {
  const total = Math.max(0, Number(ms) || 0);
  if (total < 995) return t("tool.dur.sub", { s: (total / 1000).toFixed(1) });
  const secs = Math.max(1, Math.round(total / 1000));
  if (secs < 60) return t("tool.dur.sec", { s: secs });
  return t("tool.dur.min", { m: Math.floor(secs / 60), s: secs % 60 });
}

// The group's own time window. Cards that never reported a timestamp (history
// replay) are skipped; a group with none returns null, and the header then
// shows the count only rather than inventing a duration.
function groupSpanMs(body) {
  const cards = body ? body.querySelectorAll(".tool-card") : [];
  let start = 0;
  let end = 0;
  let any = false;
  let running = false;
  for (let i = 0; i < cards.length; i += 1) {
    const s = Number(cards[i].dataset.startedAt || 0);
    if (!s) continue;
    any = true;
    if (!start || s < start) start = s;
    const e = Number(cards[i].dataset.endedAt || 0);
    if (e) { if (e > end) end = e; } else { running = true; }
  }
  if (!any || !start) return null;
  const finish = (running || !end) ? Date.now() : end;
  return finish > start ? finish - start : 0;
}

// A group whose cards came back from the database is finished history: it has
// no usable timestamps and it must not re-open on its own.
function groupIsReplay(body) {
  return !!body.querySelector('.tool-card[data-replay="1"]');
}

// Collapse without animating (history replay: nothing is moving on screen).
function collapseGroupNow(head, body) {
  clearGroupPin(body);
  head.classList.add("collapsed");
  head.setAttribute("aria-expanded", "false");
  body.classList.add("collapsed");
  body.style.maxHeight = "";
  body.style.overflow = "hidden";
  body.inert = true;
}

// While anything in a group is still running the header's elapsed time ticks.
// One shared interval, and it stops itself as soon as no group is running.
var groupTicker = null;
function ensureGroupTicker() {
  if (groupTicker) return;
  groupTicker = setInterval(function () {
    if (!messageListEl) { clearInterval(groupTicker); groupTicker = null; return; }
    const bodies = messageListEl.querySelectorAll(".tool-group-body");
    let running = 0;
    for (let i = 0; i < bodies.length; i += 1) {
      const live = bodies[i].querySelectorAll('.tool-card[data-tool-state="running"]');
      if (!live.length) continue;
      running += 1;
      // v2.1: the rows themselves say how long they have been running. The
      // stamp they already carry is the only input — no extra timer.
      for (let j = 0; j < live.length; j += 1) tickRunningCard(live[j]);
      updateGroupHead(bodies[i]);
      reflowGroupBody(bodies[i]);
    }
    updateActiveTurnHead();
    if (!running) { clearInterval(groupTicker); groupTicker = null; }
  }, 1000);
}

// v2.1: 运行 3s. Below one second the card keeps its plain "running" word, so
// the row never flashes "运行 0s" the instant a call starts.
function tickRunningCard(card) {
  const sub = card.querySelector(".tool-sub");
  if (!sub) return;
  const started = Number(card.dataset.startedAt || 0);
  if (!started) return;
  const secs = Math.max(0, Math.round((Date.now() - started) / 1000));
  if (secs < 1) return;
  const label = t("tool.sum.running", { s: secs });
  if (label && label !== "tool.sum.running") sub.textContent = label;
}

function toolCardEls(callId) {
  if (!callId) return [];
  return Array.prototype.slice.call(messageListEl.querySelectorAll(".tool-card")).filter(function (card) {
    return card.getAttribute("data-call") === String(callId);
  });
}

function toolCardEl(callId) {
  const cards = toolCardEls(callId);
  return cards.length ? cards[0] : null;
}

/// The section of a detail pane by kind, created (with its 11px head) when the
/// card predates R7-A. Titles come from the same dictionary the builder uses.
function toolDetailSection(detail, kind) {
  let sec = detail.querySelector('.tool-detail-sec[data-sec="' + kind + '"]');
  if (sec) return sec;
  sec = document.createElement("section");
  sec.className = "tool-detail-sec";
  sec.setAttribute("data-sec", kind);
  const h = document.createElement("div");
  h.className = "tool-detail-h";
  h.textContent = kind === "input" ? t("tool.detail.input") : t("tool.detail.output");
  sec.appendChild(h);
  detail.appendChild(sec);
  return sec;
}

// Normalize even last-resort/legacy cards before applying live lifecycle events.
function ensureToolCardRuntimeShape(card, evt) {
  if (!card) return { sub: null, out: null };
  let head = card.querySelector(".tool-head");
  if (!head) {
    head = document.createElement("div");
    head.className = "tool-head";
    card.insertBefore(head, card.firstChild);
  }
  let nameEl = card.querySelector(".tool-name");
  if (nameEl && evt && evt.name) nameEl.textContent = String(evt.name);
  let sub = card.querySelector(".tool-sub");
  if (!sub) {
    sub = document.createElement("div");
    sub.className = "tool-sub running";
    sub.textContent = t("tool.runningShort");
    head.appendChild(sub);
  }
  let detail = card.querySelector(".tool-detail");
  if (!detail) {
    detail = document.createElement("div");
    detail.className = "tool-detail";
    card.appendChild(detail);
  }
  // v3.0 R7-A: a card repaired at runtime must land in the SAME two sections
  // the builder uses, or an old card would grow a third, unlabelled block.
  let args = detail.querySelector(".tool-args");
  if (!args) {
    args = document.createElement("pre");
    args.className = "tool-args";
    toolDetailSection(detail, "input").appendChild(args);
  }
  let out = detail.querySelector(".tool-out");
  if (!out) {
    out = document.createElement("pre");
    out.className = "tool-out";
    toolDetailSection(detail, "output").appendChild(out);
  }
  return { sub: sub, out: out };
}

function handleToolProgress(evt) {
  let card = toolCardEl(evt.tool_call_id);
  if (!card && evt.tool_call_id) {
    card = renderToolCard({ tool_call_id: evt.tool_call_id, name: evt.name || "tool", args: {} });
  }
  if (!card && !evt.tool_call_id) {
    // Legacy events without an id may use the last matching running card.
    const cards = messageListEl.querySelectorAll(".tool-card");
    for (let i = cards.length - 1; i >= 0; i--) {
      const sub = cards[i].querySelector(".tool-sub");
      const nameEl = cards[i].querySelector(".tool-name");
      if (sub && sub.textContent.indexOf("running") !== -1 && nameEl && nameEl.textContent === evt.name) {
        card = cards[i];
        break;
      }
    }
  }
  if (!card || card.dataset.finalized === "1") return;
  const shape = ensureToolCardRuntimeShape(card, evt);
  shape.out.textContent += (evt.output_delta || evt.output || evt.text || "");
  const gb2 = card.parentElement;
  if (gb2 && gb2.classList && gb2.classList.contains("tool-group-body")) reflowGroupBody(gb2);
  scrollToBottom();
}

function handleToolFinished(evt) {
  hideApprovalFloatForCall(evt.tool_call_id);
  let card = toolCardEl(evt.tool_call_id);
  if (!card && evt.tool_call_id) {
    // A late finish may be the first event visible after a reload. It still
    // deserves a card, and subsequent duplicate finishes will reuse it.
    card = renderToolCard({ tool_call_id: evt.tool_call_id, name: evt.name || "tool", args: evt.args || {} });
  }
  if (!card && !evt.tool_call_id) {
    const cards = messageListEl.querySelectorAll(".tool-card");
    for (let i = cards.length - 1; i >= 0; i--) {
      const sub = cards[i].querySelector(".tool-sub");
      const nameEl = cards[i].querySelector(".tool-name");
      if (sub && sub.textContent.indexOf("running") !== -1 && nameEl && nameEl.textContent === evt.name) {
        card = cards[i];
        break;
      }
    }
  }
  if (!card || card.dataset.finalized === "1") return;
  // v1.7.0: close the time window of this card for the group header. The
  // reported duration re-anchors the start, which is more accurate than the
  // moment the start event happened to reach the browser.
  const finishedAt = Date.now();
  card.dataset.endedAt = String(finishedAt);
  const reportedMs = evt.duration_ms != null ? Number(evt.duration_ms) : NaN;
  if (isFinite(reportedMs) && reportedMs >= 0) {
    card.dataset.startedAt = String(Math.max(0, finishedAt - reportedMs));
  }
  const shape = ensureToolCardRuntimeShape(card, evt);
  const subEl = shape.sub;
  const msNum = Number(evt.duration_ms) || 0;
  const ok = evt.status === "ok";
  const labels = toolStatusLabels();
  if (typeof CloseToolCard.finishApproval === "function") {
    CloseToolCard.finishApproval(card, evt.status || "");
  }
  subEl.classList.remove("running", "waiting");
  // v2.1: a command reports its exit code ("✓ 0 · 4ms" / "✗ 退出码 1"); the
  // failure's FIRST error line becomes the row's tooltip. Both strings come
  // from the one builder in tool_card.js, so a live row and a replayed row of
  // the same call read identically.
  // v3.0 R6-A: the row already says what happened, so a finished call carries
  // no second status word. The exit code and the duration are the expanded
  // pane first line now (see detailMetaText).
  subEl.textContent = "";
  if ((card.dataset.tool === "spawn_agent" || card.dataset.tool === "close_dispatch")
      && typeof refreshSubagentRow === "function") {
    card.dataset.endedAt = String(finishedAt);
    refreshSubagentRow(card, evt, evt.status || (ok ? "ok" : "error"));
  }
  if (evt.error) {
    const firstLine = String(evt.error).split(/\r?\n/)[0].replace(/\s+/g, " ").trim();
    if (firstLine) subEl.title = firstLine;
  } else if (subEl.removeAttribute) {
    subEl.removeAttribute("title");
  }
  const grpBody = card.parentElement;
  if (grpBody && grpBody.classList && grpBody.classList.contains("tool-group-body")) {
    updateGroupHead(grpBody);
    reflowGroupBody(grpBody);
  }
  updateActiveTurnHead();
  const out = shape.out;
  // The terminal result is authoritative, not another copy to append. Replace
  // streaming/provisional text once; a repeated terminal event is a no-op.
  if (evt.error || evt.output || (evt.images && evt.images.length)) out.textContent = "";
  if (evt.error) {
    // v3.0 R7-A: 输出 must say what the call returned even when it failed — the
    // raw error is the OUTPUT of a failed call, and the 建议 section explains it.
    // Leaving it blank made a failed card look like a call with no result.
    out.textContent = t("tool.errorPrefix", { msg: evt.error });
    // v2.0: lead with what to do next; the raw runtime string folds into a
    // <details>. An unknown failure keeps the old single-line form verbatim.
    // v3.0 R7-A: the advice is its OWN section under the output, so a late
    // failure replaces that section and never rewrites the output block.
    const detailEl = (out.closest && out.closest(".tool-detail")) || out.parentNode;
    const stale = detailEl && detailEl.querySelector ? detailEl.querySelector('.tool-detail-sec[data-sec="advice"]') : null;
    if (stale && stale.parentNode) stale.parentNode.removeChild(stale);
    const errBox = (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.adviceSection === "function")
      ? CloseToolCard.adviceSection(document, evt.error, {})
      : null;
    if (errBox && detailEl) detailEl.appendChild(errBox);
    else out.textContent = t("tool.errorPrefix", { msg: evt.error });
  } else if (evt.images && evt.images.length) {
    renderToolImages(out, evt.images);
  } else if (evt.output) {
    if (hasImageReference(evt.output)) {
      const fig = document.createElement("div");
      fig.className = "tool-out-figs";
      fig.innerHTML = renderMarkdown(evt.output);
      out.appendChild(fig);
    } else {
      out.textContent = String(evt.output);
    }
  }
  // v1.0.119: a picture inside a FOLDED tool group is invisible, and
  // `show_image` exists precisely so the user SEES it. Never leave an
  // image-bearing result behind a collapsed group header.
  if ((evt.images && evt.images.length) || (evt.output && hasImageReference(evt.output))) {
    const gb = card.closest(".tool-group-body");
    if (gb) {
      const gh = gb.previousElementSibling;
      if (gh && gh.classList.contains("tool-group-head") && gh.classList.contains("collapsed")) {
        setGroupCollapsed(gh, gb, false);
      }
    }
  }
  // v2.2: the finished result is where an edit tool says WHAT it changed. The
  // preview goes into the card already on screen — never a second card.
  if (typeof renderResultDiff === "function") {
    renderResultDiff(card, { name: evt.name || card.dataset.tool, result: evt.output || "" });
  }
  // v2.2: the plan strip follows the finished list too, because view_task (and a
  // replayed todo_write) carries its items only in the result.
  if (typeof syncPlanStripFromTool === "function") {
    syncPlanStripFromTool(evt.name || card.dataset.tool, evt.args, evt.output);
  }
  card.dataset.toolState = evt.status || (ok ? "ok" : "error");
  // v3.0 R7-A: the row's own state in the spelling the stylesheet reads. The
  // shine is painted by `.tool-card[data-status="running"]` and by nothing
  // else, so a finished row cannot keep it.
  card.dataset.status = card.dataset.toolState;
  card.dataset.finalized = "1";
  // v3.0.11: keep the call's outcome text on the card. A later update (the
  // tool_file_changes event passes no result) rebuilds the row from the same
  // data, and a result-named row must not lose the object name it recovered.
  var outcomeText = evt.error || evt.output || "";
  if (outcomeText) card.dataset.toolResult = String(outcomeText);
  else if (card.removeAttribute) card.removeAttribute("data-tool-result");
  // R24-A: the finished row is rebuilt with the SAME renderer - the verb, the
  // object and, for a failure, the reason, all on ONE line. The old path
  // added a status block and a "返回 done" line UNDER the row; a live turn
  // showed three blocks per call and 88 pixels where the replayed row is 22.
  if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.updateRow === "function") {
    CloseToolCard.updateRow(document, card,
      evt.name || card.dataset.tool || "tool",
      evt.args || cardArgs(card),
      card.dataset.toolState,
      evt.error || evt.output || card.dataset.toolResult || null,
      { reason: failureReasonOf(evt), argsComplete: cardArgsComplete(card), edit: cardEditCounts(card) });
  }
  // The exit code and the duration live in the FIRST line of the expanded pane.
  if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.setDetailMeta === "function") {
    CloseToolCard.setDetailMeta(document, card,
      evt.name || card.dataset.tool || "tool",
      { error: evt.error || "", result: evt.output || "", exit_code: evt.exit_code },
      msNum, card.dataset.toolState);
  }
  scrollToBottomSmooth();
}

// The reason a failed call carries at the end of its row: the first line of
// the error, or the exit code when the provider gave one and no error text.
function failureReasonOf(evt) {
  if (!evt) return "";
  if (evt.error) {
    // v3.1.1: strip the "Error:" prefix exactly as failureReason() does, so a
    // live card and a replayed/CLI row of the same failed call read the same
    // sentence instead of "失败：Error: …". An exec exit line is localized
    // through the shared table too, never left as raw exit_code=7.
    var first = String(evt.error).split(/\r?\n/)[0].replace(/^error:\s*/i, "").trim();
    var ex = /^exit_code\s*=\s*(-?\d+)/i.exec(first);
    if (ex) {
      if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.fill === "function") {
        var said = CloseToolCard.fill("detail.exit.notime", { code: Number(ex[1]) });
        if (said) return said;
      }
      return "exit " + Number(ex[1]);
    }
    if (first) return first;
  }
  if (evt.exit_code != null && evt.exit_code !== "" && isFinite(Number(evt.exit_code))) {
    if (typeof CloseToolCard !== "undefined" && typeof CloseToolCard.fill === "function") {
      return CloseToolCard.fill("detail.exit.notime", { code: evt.exit_code });
    }
  }
  return "";
}

// R24-A: the "↳ ✓ {args} [copy]" block and the "∟ 返回 done" line are
// GONE. The row is the record: the verb, the object and - for a failure - the
// reason. The arguments, the output and the duration live behind the ONE
// chevron, which is what the replayed row does.

function copyText(text) {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text)
      .then(function () { showToast(t("tool.copied") || "Copied", 1500); })
      .catch(function () {
        // Fallback for environments without clipboard permission.
        var ta = document.createElement("textarea");
        ta.value = text;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        try { document.execCommand("copy"); } catch (e) {}
        document.body.removeChild(ta);
        showToast(t("tool.copied") || "Copied", 1500);
      });
  } else {
    showToast(t("tool.copied") || "Copied", 1500);
  }
}

function handleToolFileChanges(evt) {
  let card = toolCardEl(evt.tool_call_id);
  if (!card && evt.tool_call_id) {
    card = renderToolCard({ tool_call_id: evt.tool_call_id, name: evt.name || "tool", args: evt.args || {} });
  }
  if (!card && !evt.tool_call_id) {
    const cards = messageListEl.querySelectorAll(".tool-card");
    card = cards[cards.length - 1] || null;
  }
  if (!card) return;
  const isRead = evt.name === "read_file";
  // v3.0.3 B-01: remember the MEASURED +N/-M on the card, so the row built a
  // moment later (tool_call_finished) shows the real numbers instead of "?".
  // The first write change of the call is the one the row names.
  (evt.changes || []).forEach(function (c, i) {
    if (isRead || i > 0 || c.kind === "deleted" || c.kind === "trashed") return;
    if (c.new_file) card.dataset.editNewFile = "1";
    if (c.added != null) card.dataset.editAdded = String(c.added);
    if (c.removed != null) card.dataset.editRemoved = String(c.removed);
    if (c.diff_note) card.dataset.editNote = String(c.diff_note);
  });
  (evt.changes || []).forEach(function (c) {
    const effectKey = String(evt.tool_call_id || "") + "|" + String(c.kind || "") + "|" + String(c.path || "");
    const duplicate = Array.prototype.slice.call(card.querySelectorAll(".tool-file-row")).some(function (row) {
      return row.dataset.effectKey === effectKey;
    });
    if (duplicate) return;
    const row = document.createElement("div");
    // R24-A: the chip belongs to the EXPANDED pane. On the card body it was a
    // third block under the row - the reason a live turn was 88px tall and
    // showed three blocks per call.
    row.className = "tool-file-row";
    row.dataset.effectKey = effectKey;
    // Elbow line connector (structural line).
    const elbow = document.createElement("span");
    elbow.className = "effect-elbow";
    // Direction glyph (text-only, no color): ↓ write / ↑ read / ⌫ trashed.
    const glyph = document.createElement("span");
    glyph.className = "effect-glyph";
    if (c.kind === "deleted" || c.kind === "trashed") {
      glyph.textContent = "⌫";
    } else {
      glyph.textContent = isRead ? "↑" : "↓";
    }
    // File chip: file icon + relative path (r4 tag).
    const chip = document.createElement("button");
    chip.type = "button";
    chip.className = "cause-chip";
    const icon = document.createElement("svg");
    icon.className = "ic xs";
    icon.innerHTML = '<use href="#i-file"/>';
    chip.appendChild(icon);
    chip.appendChild(document.createTextNode(relativePath(c.path)));
    chip.addEventListener("click", function () {
      showChangePreview(c.kind, c.path, c.backup_path);
    });
    row.appendChild(elbow);
    row.appendChild(glyph);
    row.appendChild(chip);
    // v1.0.107: every written/created file gets a direct "open in workspace"
    // affordance. The chip keeps its existing diff preview — nothing moves.
    if (window.CloseWorkspace && !isRead && c.kind !== "deleted" && c.kind !== "trashed") {
      var openBtn = document.createElement("button");
      openBtn.type = "button";
      openBtn.className = "effect-open";
      openBtn.title = t("ws.deliver.open");
      openBtn.textContent = "⤢";
      openBtn.addEventListener("click", function (e) {
        e.stopPropagation();
        window.CloseWorkspace.openPath(c.path);
      });
      row.appendChild(openBtn);
      window.CloseWorkspace.noteDelivered(c.path, c.kind, c.size);
    }
    // "N tok" count with 0→N animation (≤400ms decel).
    if (c.size != null) {
      const tok = Math.max(1, Math.round(c.size / 3.5));
      const count = document.createElement("span");
      count.className = "effect-tok";
      count.textContent = "0 tok";
      animateTok(count, tok);
      row.appendChild(count);
    }
    // v3.0.3 B-01: no measurement = "?" in the row, and the REASON here. A
    // bare question mark with no explanation was the other half of the bug.
    if (c.diff_note) {
      const note = document.createElement("span");
      note.className = "tool-file-note";
      note.textContent = typeof t === "function" ? t("tool.diffNotCounted", { note: c.diff_note }) : "未计数：" + c.diff_note;
      row.appendChild(note);
    }
    toolDetailHost(card).appendChild(row);
  });
  // A file-changes event that lands after the finish (a retry, a late replay
  // frame) still fixes the row: the numbers exist, so the "?" must go.
  if (card.dataset.finalized === "1"
      && typeof CloseToolCard !== "undefined"
      && typeof CloseToolCard.updateRow === "function"
      && !isRead) {
    CloseToolCard.updateRow(document, card, card.dataset.tool || evt.name || "tool",
      cardArgs(card), card.dataset.toolState, card.dataset.toolResult || null,
      { argsComplete: cardArgsComplete(card), edit: cardEditCounts(card) });
  }
  scrollToBottom();
  refreshChanges();
}

// The expanded pane of a card - where the file chips live now.
// v3.0.3 B-01: the measured counts stored by handleToolFileChanges, as the row
// renderer wants them (see CloseToolCard.editMeasured).
function cardEditCounts(card) {
  if (!card || !card.dataset) return null;
  const d = card.dataset;
  const note = d.editNote || "";
  if (d.editNewFile === "1") return { newFile: true, added: 0, removed: 0, note: note };
  if (d.editAdded == null && d.editRemoved == null) {
    return note ? { note: note } : null;
  }
  return {
    newFile: false,
    added: d.editAdded == null ? null : Number(d.editAdded),
    removed: d.editRemoved == null ? null : Number(d.editRemoved),
    note: note,
  };
}

function toolDetailHost(card) {
  let detail = card.querySelector(".tool-detail");
  if (!detail) {
    detail = document.createElement("div");
    detail.className = "tool-detail";
    card.appendChild(detail);
  }
  return detail;
}

function relativePath(p) {
  if (!p) return "";
  const ws = currentWorkspace || "";
  if (ws && p.toLowerCase().startsWith(ws.toLowerCase())) {
    return p.slice(ws.length).replace(/^[\\/]+/, "");
  }
  return p;
}

function animateTok(el, target) {
  const start = performance.now();
  const dur = 400;
  function frame(now) {
    const t = Math.min(1, (now - start) / dur);
    const eased = 1 - Math.pow(1 - t, 3); // decelerate cubic-out
    const v = Math.round(eased * target);
    el.textContent = v + " tok";
    if (t < 1) requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
}

function stickReflectionToBottom(el) {
  if (el._stickBound) return;
  el._stickBound = true;
  // v1.0.133 fix: only a REAL user gesture may detach the block. The follower
  // writes scrollTop every frame, and for the first frames of an ease it is
  // still far from the bottom — the old handler read that gap as "the user
  // scrolled up", set _stickBottom = false, and streamFollowInner then refused
  // to run for the rest of the turn. The reasoning block froze at the first
  // frame of its own animation, which is what "the chain of thought no longer
  // follows" looked like.
  var markUser = function () { el._userScrollAt = Date.now(); };
  el.addEventListener("wheel", markUser, { passive: true });
  el.addEventListener("touchstart", markUser, { passive: true });
  el.addEventListener("touchmove", markUser, { passive: true });
  el.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    markUser();
  });
  el.addEventListener("scroll", function () {
    // No gesture within the last 400ms means the write came from the follower.
    if (!el._userScrollAt || Date.now() - el._userScrollAt > 400) return;
    var gap = el.scrollHeight - el.scrollTop - el.clientHeight;
    el._stickBottom = gap < 24;
  });
}

function handleReflection(evt) {
  // P-31: inline thinking — anchor the reasoning block to the CURRENT turn's
  // assistant bubble (created here, right where the model is thinking) instead
  // of reusing one conversation-wide element at the top.
  if (!thinkingStart) thinkingStart = Date.now();
  if (!currentAssistantBubble) {
    currentAssistantBubble = createAssistantBubble();
  }
  let el = currentAssistantBubble.querySelector(".ref-think");
  if (!el) {
    el = document.createElement("div");
    // v1.0.109: open by default so the whole reasoning is readable while it
    // streams (capped by CSS, scrolls internally). collapseThinkingLine() closes
    // it with a damped spring once the turn moves past the thinking phase.
    el.className = "ref-think expanded";
    el.dataset.expanded = "1";
    el.dataset.collapsed = "0";
    el.dataset.start = String(thinkingStart);
    el.title = t("thought.expand");
    stickReflectionToBottom(el);
    thinkToggle(el);
    const body = currentAssistantBubble.querySelector(".md-body");
    if (body && body.parentNode) {
      // Insert relative to the body's REAL parent. `currentAssistantBubble` is
      // the inner `.bubble` today, but depending on that is what broke replay
      // (see renderOneHistoryEntry); parentNode is correct either way.
      body.parentNode.insertBefore(el, body);
    } else {
      currentAssistantBubble.appendChild(el);
    }
    // v3.0 R7-0: this turn has one more thought, so the group header that
    // already counted its calls has to say so now — not after the next call.
    refreshGroupHeadsInTurn(el);
  }
  const text = evt.text ? String(evt.text) : "";
  // Accumulate the full reasoning text (excluded from title/summary/index).
  el._fullText = (el._fullText || "") + text;
  if (el.dataset.collapsed === "1") return;
  // v1.0.102: the user opened the block mid-thought — keep showing the live
  // reasoning instead of snapping back to the timer line.
  if (el.dataset.expanded === "1") {
    // v1.0.133: same typesetter as the answer — batched, faded, merged — but
    // without the rise and ending at the muted 0.7 opacity. The block's own
    // scroll is eased by streamFollowInner inside the batch insert.
    streamTyperAppend(el, text, "reflection");
    streamFollowKick();
    return;
  }
  const secs = Math.max(0, Math.round((Date.now() - thinkingStart) / 1000));
  el.textContent = t("thinking", { s: secs });
  scrollToBottom();
}

/// Undo one task, or ONE file of it (v3.0.6, I-58): the review row's button sits
/// on a single file, so passing only the task id rolled back all of them.
function undoTask(taskId, btn, path) {
  const id = taskId || lastTaskId;
  if (!id) {
    showError(t("undo.fail"));
    return;
  }
  if (btn) {
    btn.disabled = true;
    btn.textContent = t("undo.waiting");
  }
  fetch(apiUrl("/api/undo"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(path ? { task_id: id, path: path } : { task_id: id }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (data.ok) {
      if (btn) { btn.disabled = true; btn.textContent = t("undo.done"); }
      // P23 task 2: audit-card linkage — show the restore count.
      const summary = data.summary || "";
      // v3.0.6 (I-62): the summary reads "3 restored" — number first, word after.
      const restored = (summary.match(/(\d+)\s+restored/) || [])[1];
      addProfileNote(restored ? t("undo.count", { n: restored }) : t("undo.done"));
      showToast(t("undo.done"), 4000);
      refreshChanges();
      loadHistory(currentSessionId);
    } else {
      if (btn) { btn.disabled = false; btn.textContent = t("btn.undo"); }
      showError(data.message || data.error || t("undo.fail"));
    }
  }).catch(function (err) {
    if (btn) { btn.disabled = false; btn.textContent = t("btn.undo"); }
    showError(t("undo.fail") + ": " + err.message);
  });
}

function renderAudit(evt) {
  if (evt.task_id) lastTaskId = evt.task_id;
  const counts = {
    c: evt.created != null ? evt.created : 0,
    m: evt.modified != null ? evt.modified : 0,
    tt: evt.trashed != null ? evt.trashed : 0,
    u: (evt.unprotected || []).length,
  };
  addSystemLine(t("audit.summary", { c: counts.c, m: counts.m, t: counts.tt, u: counts.u }));
  const card = document.createElement("div");
  // R24-A: the audit summary is NOT a tool call - it has no row and no
  // chevron - so it does not wear the tool-card class. Every .tool-card in
  // the DOM is a call, and every call carries exactly one chevron.
  card.className = "audit-card";
  const head = document.createElement("div");
  head.className = "tool-head";
  const icon = document.createElement("svg");
  icon.className = "ic sm tool-icon";
  icon.innerHTML = '<use href="#i-undo"/>';
  const main = document.createElement("div");
  main.className = "tool-main";
  const name = document.createElement("div");
  name.className = "tool-name";
  name.textContent = t("audit.title");
  const kind = document.createElement("div");
  kind.className = "tool-kind";
  kind.textContent = t("tool.auditKind");
  main.appendChild(name);
  main.appendChild(kind);
  head.appendChild(icon);
  head.appendChild(main);
  const body = document.createElement("div");
  body.className = "tool-detail open";
  const pre = document.createElement("pre");
  let txt = "Created " + counts.c + " · Modified " + counts.m + " · Trashed " + counts.tt + " · Unprotected " + counts.u;
  if (evt.unprotected && evt.unprotected.length) {
    txt += "\nUnprotected files (cannot be undone):\n  " + evt.unprotected.join("\n  ");
  }
  pre.textContent = txt;
  body.appendChild(pre);
  if (evt.undo_available) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn-secondary";
    btn.textContent = t("btn.undo");
    btn.addEventListener("click", function () { undoTask(evt.task_id, btn); });
    body.appendChild(btn);
  }
  card.appendChild(head);
  card.appendChild(body);
  messageListEl.appendChild(card);
  scrollToBottom();
  refreshChanges();
}

function handleBlocked(evt) {
  if (evt.reason === "doom_loop") {
    currentAssistantBubble = null;
    const line = document.createElement("div");
    line.className = "msg stuck-note";
    line.textContent = t("doom.detected");
    messageListEl.appendChild(line);
    scrollToBottom();
    showToast(t("doom.detected"), 4000, true);
    return;
  }
  // v1.0.125: there is no override channel any more — a refusal is final and
  // its reason also exists as the tool result in the transcript. The toast is
  // the whole UI contract here.
  showToast(t("blocked.toast", { reason: summarize(evt.reason || "", 80) }), 4000);
  // Keep follow-mode after a blocked operation (the card/toast may reflow the
  // viewport). Only scrolls when the user has not detached.
  scrollToBottom();
}


// ===== v1.1.0 (I): turn UX events — pressure, compaction, outcome ==========
// TURN-level, not work-level. Each renderer returns null on a payload it cannot
// read (this runs inside the one SSE switch, so a throw would kill the stream).
// Pressure gets a strip above the composer; compaction and the outcome are rows
// and badges inside the message flow.

// The strip node. Kept across hints so "compacting…" can replace "filling up"
// in place instead of stacking a second line.
var ctxPressureEl = null;
// A hint of each kind appears at most once per turn, so a model that reports
// pressure on every step cannot paper the screen with the same sentence.
var ctxPressureSeen = {};

// 12000 -> "12,000": token counts are read at a glance, not parsed.
function ctxPressureNum(n) {
  var v = Math.round(Number(n));
  if (!isFinite(v)) return "?";
  var s = String(Math.abs(v));
  var out = "";
  while (s.length > 3) {
    out = "," + s.slice(s.length - 3) + out;
    s = s.slice(0, s.length - 3);
  }
  return (v < 0 ? "-" : "") + s + out;
}

// Only a real used/window pair yields a percentage; anything else is null and
// the hint falls back to words instead of "NaN%".
function ctxPressurePercent(used, total) {
  if (typeof used !== "number" || !isFinite(used) || used < 0) return null;
  if (typeof total !== "number" || !isFinite(total) || total <= 0) return null;
  var pct = Math.round((used / total) * 100);
  if (pct < 0) pct = 0;
  if (pct > 999) pct = 999;
  return pct;
}

function ctxPressureText(evt) {
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  if (evt.pressure === "compact") return tr("ctx.pressure.compact", null, "正在压缩上下文…");
  if (evt.pressure === "reset") return tr("ctx.pressure.reset", null, "上下文已换新窗口");
  var pct = ctxPressurePercent(evt.used, evt.window);
  if (pct == null) return tr("ctx.pressure.near", null, "上下文接近上限");
  var used = ctxPressureNum(evt.used);
  var win = ctxPressureNum(evt.window);
  return tr("ctx.pressure.used", { used: used, window: win, pct: pct }, "上下文已用 " + used + " / " + win + "（" + pct + "%）");
}

function ensureCtxPressureEl() {
  if (ctxPressureEl && ctxPressureEl.parentNode) return ctxPressureEl;
  if (!composerEl || !composerEl.parentNode) return null;
  var box = document.createElement("div");
  box.className = "ctx-pressure";
  box.setAttribute("role", "status");
  var text = document.createElement("span");
  text.className = "ctx-pressure-text";
  box.appendChild(text);
  var close = document.createElement("button");
  close.type = "button";
  close.className = "ctx-pressure-close";
  close.setAttribute("aria-label", typeof t === "function" ? t("title.close") : "关闭");
  close.textContent = "×";
  close.addEventListener("click", function () { ctxPressureHide(box); });
  box.appendChild(close);
  composerEl.parentNode.insertBefore(box, composerEl);
  ctxPressureEl = box;
  return box;
}

function ctxPressureHide(box) {
  var node = box || ctxPressureEl;
  if (node && node.parentNode) node.parentNode.removeChild(node);
  if (!node || ctxPressureEl === node) ctxPressureEl = null;
}

function ctxPressureResetTurn() {
  ctxPressureSeen = {};
}

function renderContextPressure(evt) {
  if (!evt || typeof evt !== "object") return null;
  var pressure = evt.pressure;
  if (pressure !== "warn" && pressure !== "compact" && pressure !== "reset") return null;
  // Closed once by the user in this turn: it stays closed. One hint per kind
  // per turn is the whole anti-spam rule.
  if (ctxPressureSeen[pressure] && !ctxPressureEl) return null;
  var box = ensureCtxPressureEl();
  if (!box) return null;
  var label = ctxPressureText(evt);
  var textEl = box.querySelector(".ctx-pressure-text");
  if (textEl) textEl.textContent = label;
  box.dataset.pressure = pressure;
  box.setAttribute("data-pressure", pressure);
  // Only "warn" is dismissible: it is the one that can nag for a whole turn.
  var close = box.querySelector(".ctx-pressure-close");
  if (close) {
    if (pressure === "warn") close.classList.remove("hidden");
    else close.classList.add("hidden");
  }
  ctxPressureSeen[pressure] = true;
  return box;
}

// Counts arrive as numbers; anything else is 0 rather than NaN in the sentence.
function ctxCompactCount(v) {
  if (typeof v !== "number" || !isFinite(v) || v <= 0) return 0;
  return Math.floor(v);
}

function ctxCompactTokens(n) {
  // v3.0 R11-B3: a round that reclaims 24k tokens and one that reclaims 300
  // are different events; the row has to say which it was.
  var v = Number(n);
  if (!isFinite(v) || v <= 0) return "";
  if (v >= 1000) return (Math.round(v / 100) / 10) + "k tokens";
  return v + " tokens";
}

function paintCtxCompacted(row) {
  if (!row || !row.dataset) return;
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  var kept = ctxCompactCount(Number(row.dataset.kept));
  var summarized = ctxCompactCount(Number(row.dataset.summarized));
  var dropped = ctxCompactCount(Number(row.dataset.dropped));
  var step = Number(row.dataset.step) || 0;
  var reclaimed = ctxCompactTokens(Number(row.dataset.reclaimed) || 0);
  var line = row.querySelector(".ctx-compacted-line");
  if (line) {
    if (step > 0 || reclaimed) {
      // "第 N 步" leads when the core reported one. A compaction in a 200-step
      // turn is only checkable if the row says WHERE it happened and how much
      // it took out.
      var where = step > 0 ? tr("ctx.compact.stepLead", { step: step }, "第 " + step + " 步 · ") : "";
      var howMuch = reclaimed ? tr("ctx.compact.reclaimed", { tokens: reclaimed }, "已压缩 " + reclaimed + "，") : "";
      line.textContent = tr("ctx.compact.line.step", { where: where, how: howMuch, kept: kept, dropped: dropped }, where + howMuch + "保留 " + kept + " 条，丢弃 " + dropped + " 条");
    } else {
      // An event from a core that predates R11-B3: unchanged wording.
      line.textContent = tr("ctx.compact.line.plain", { summarized: summarized, kept: kept, dropped: dropped }, "已压缩 " + summarized + " 条历史（保留 " + kept + " 条，丢弃 " + dropped + " 条）");
    }
  }
  var more = row.querySelector(".ctx-compacted-more");
  if (!more) return;
  while (more.firstChild) more.removeChild(more.firstChild);
  function addRow(label, value) {
    var r = document.createElement("div");
    r.className = "ctx-compacted-row";
    var a = document.createElement("span");
    a.className = "ctx-compacted-k";
    a.textContent = label;
    var b = document.createElement("span");
    b.className = "ctx-compacted-v";
    b.textContent = value;
    r.appendChild(a);
    r.appendChild(b);
    more.appendChild(r);
  }
  if (step > 0) {
    addRow(tr("ctx.compact.row.step", null, "第几步"),
      tr("ctx.compact.step", { step: step }, "第 " + step + " 步"));
  }
  if (reclaimed) {
    addRow(tr("ctx.compact.row.reclaimed", null, "压缩掉"), reclaimed);
    var keptTokens = ctxCompactTokens(row.dataset.tokensAfter);
    addRow(tr("ctx.compact.row.kept", null, "保留"), tr("ctx.compact.keptTokens", { tokens: keptTokens, kept: kept }, keptTokens + " / " + kept + " 条"));
  } else {
    addRow(tr("ctx.compact.row.kept", null, "保留"),
      tr("ctx.compact.keptCount", { kept: kept }, kept + " 条"));
  }
  addRow(tr("ctx.compact.row.summarized", null, "已摘要"),
    tr("ctx.compact.count", { n: summarized }, summarized + " 条"));
  addRow(tr("ctx.compact.row.dropped", null, "丢弃"),
    tr("ctx.compact.count", { n: dropped }, dropped + " 条"));
  addRow(tr("ctx.compact.row.mode", null, "方式"),
    row.dataset.reason === "manual"
      ? tr("ctx.compact.mode.manual", null, "手动")
      : tr("ctx.compact.mode.auto", null, "自动"));
}

function renderContextCompacted(evt) {
  if (!evt || typeof evt !== "object") return null;
  var kept = ctxCompactCount(evt.kept);
  var summarized = ctxCompactCount(evt.summarized);
  var dropped = ctxCompactCount(evt.dropped);
  if (!kept && !summarized && !dropped) return null;
  if (!messageListEl) return null;
  var reason = evt.reason === "manual" ? "manual" : "auto";
  // v3.0 R11-B3: the record a reader can check afterwards.
  var step = Number(evt.step) || 0;
  var before = Number(evt.tokens_before) || 0;
  var after = Number(evt.tokens_after) || 0;
  var reclaimed = before > after ? before - after : 0;

  // Adjacent compactions are ONE row: a long turn can compact three times, and
  // three "已压缩 4 条" lines say less than one "已压缩 12 条".
  var last = null;
  if (messageListEl.childNodes && messageListEl.childNodes.length) {
    last = messageListEl.childNodes[messageListEl.childNodes.length - 1];
  }
  var row = (last && last.classList && last.classList.contains("ctx-compacted")) ? last : null;
  if (row) {
    row.dataset.kept = String(ctxCompactCount(Number(row.dataset.kept)) + kept);
    row.dataset.summarized = String(ctxCompactCount(Number(row.dataset.summarized)) + summarized);
    row.dataset.dropped = String(ctxCompactCount(Number(row.dataset.dropped)) + dropped);
    // A merged row keeps the LAST step it reached and the total reclaimed, so
    // one row still answers "where and how much" for every round in it.
    row.dataset.step = String(Math.max(Number(row.dataset.step) || 0, step));
    row.dataset.reclaimed = String((Number(row.dataset.reclaimed) || 0) + reclaimed);
    if (after > 0) row.dataset.tokensAfter = String(after);
  } else {
    row = document.createElement("div");
    row.className = "msg ctx-compacted";
    row.dataset.kept = String(kept);
    row.dataset.summarized = String(summarized);
    row.dataset.dropped = String(dropped);
    row.dataset.step = String(step);
    row.dataset.reclaimed = String(reclaimed);
    row.dataset.tokensAfter = String(after);
    var line = document.createElement("button");
    line.type = "button";
    line.className = "ctx-compacted-line";
    line.setAttribute("aria-expanded", "false");
    var more = document.createElement("div");
    more.className = "ctx-compacted-more hidden";
    line.addEventListener("click", function () {
      if (more.classList.contains("hidden")) {
        more.classList.remove("hidden");
        line.setAttribute("aria-expanded", "true");
      } else {
        more.classList.add("hidden");
        line.setAttribute("aria-expanded", "false");
      }
    });
    row.appendChild(line);
    row.appendChild(more);
    messageListEl.appendChild(row);
    if (typeof scrollToBottom === "function") scrollToBottom();
  }
  row.dataset.reason = reason;
  paintCtxCompacted(row);
  // The compaction is over; the "compacting…" strip above the composer is done.
  ctxPressureHide();
  return row;
}

// The four terminal states and how each one looks. "open" is the fold default:
// a clean finish must not push the prose up, while a turn that needs the user
// (or is stuck) shows its reason without a click.

// One sentence of "what to do next" for the stage a failure died in. The raw
// cause stays above it: an actionable hint is not a replacement for evidence.
// v3.0.3 F3 (B-12): the hint is chosen by TERMINAL STATE, not by one shared
// fallback. "Retry or switch models" was the advice for every abort, including
// a wall-clock timeout — the one case where neither would help. The four
// branches the backlog asks for:
//
//   timeout   -> the limit that was hit, in its own unit, and the two real fixes
//   cancelled -> the user's own Stop; there is nothing to fix
//   failed    -> the reason, and a retry
//   other     -> the original sentence, unchanged
function failureLimitText(secs) {
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  var n = Number(secs);
  if (!isFinite(n) || n <= 0) return "";
  if (n >= 60 && n % 60 === 0) {
    return tr("failure.limit.minutes", { n: n / 60 }, (n / 60) + " 分钟");
  }
  if (n >= 60) {
    return tr("failure.limit.minSec", { m: Math.floor(n / 60), s: n % 60 }, Math.floor(n / 60) + " 分 " + (n % 60) + " 秒");
  }
  return tr("failure.limit.seconds", { n: n }, n + " 秒");
}

function failureSuggestion(stage, terminal, limitSecs) {
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  var term = String(terminal || "");
  if (term === "cancelled") return tr("failure.cancelled", null, "已停止。");
  if (term === "failed") {
    if (stage === "timeout") {
      var limit = failureLimitText(limitSecs);
      var where = tr("failure.timeout.where", null, "或在 设置 → 安全 里把「回合时长上限」调大");
      return limit
        ? tr("failure.timeout.limit", { limit: limit, where: where }, "已到回合时长上限（" + limit + "），发「继续」接着做，" + where + "。")
        : tr("failure.timeout.nolimit", null, "已到回合时长上限，发「继续」接着做，" + where + "。");
    }
    var why = stage === "provider" ? tr("failure.why.provider", null, "模型端点拒绝了这次请求")
      : stage === "window" ? tr("failure.why.window", null, "上下文窗口装不下这一次请求")
      : stage === "tool" ? tr("failure.why.tool", null, "某个工具在运行中崩溃了")
      : stage === "write" ? tr("failure.why.write", null, "写文件被系统拒绝了")
      : stage === "loop" ? tr("failure.why.loop", null, "这一轮以未识别的状态收尾")
      : tr("failure.why.unknown", null, "这一轮异常中止");
    return tr("failure.failed", { why: why }, "失败：" + why + "。看详情里的原文，修好后再试一次。");
  }
  if (stage === "provider") return tr("failure.stage.provider", null, "模型端点拒绝了这次请求：检查设置里的 key、模型名与余额，或换一个模型重试。");
  if (stage === "window") return tr("failure.stage.window", null, "上下文窗口装不下这一次请求：换一个窗口更大的模型，或在设置里减少工具面。");
  if (stage === "tool") return tr("failure.stage.tool", null, "某个工具在运行中崩溃了：看详情里的原文，换一种做法或跳过这一步。");
  if (stage === "write") return tr("failure.stage.write", null, "写文件被系统拒绝了：目标目录可能只读或没有权限，换一个路径再试。");
  if (stage === "loop") return tr("failure.stage.loop", null, "这一轮以未识别的状态收尾：看详情里的原始值，这本身是个待修的 bug。");
  return tr("failure.stage.unknown", null, "这一轮异常中止：看详情里的原文，重试一次或换模型。");
}

function outcomeAction(label, onClick) {
  var b = document.createElement("button");
  b.type = "button";
  b.className = "btn-ghost sm turn-outcome-action";
  b.textContent = label;
  b.addEventListener("click", function (ev) {
    if (ev && ev.stopPropagation) ev.stopPropagation();
    onClick();
  });
  return b;
}

// v3.0 R4-B: the persisted ending.
//
// The live event draws a full card; after a reload that card is gone because it
// was never part of the transcript. This renders the SAME verdict from the row
// the runtime now writes, as one compact line, so 本轮 · 失败 survives a refresh
// and a restart.
function renderPersistedOutcome(evt, host) {
  if (!evt || !host) return null;
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  var spec = outcomeSpec(evt.terminal);
  if (!spec) return null;
  var line = document.createElement("div");
  line.className = "turn-outcome-line tone-" + spec.tone;
  line.setAttribute("data-terminal", String(evt.terminal));
  var cause = typeof evt.cause === "string" ? evt.cause.trim() : "";
  var reason = typeof evt.downgrade_reason === "string" ? evt.downgrade_reason.trim() : "";
  var text = tr("outcome.roundPrefix", null, "本轮 · ") + String(spec.label).replace(/^\u672c\u8f6e · /, "");
  if (cause || reason) text += " · " + (cause || reason);
  line.textContent = text;
  if (evt.stage || evt.suggestion) {
    line.title = [evt.stage, evt.suggestion].filter(Boolean).join(" · ");
  }
  host.appendChild(line);
  return line;
}

function outcomeSpec(terminal) {
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  if (terminal === "done") return { label: tr("outcome.done", null, "完成"), mark: "✓", tone: "ok", open: false };
  if (terminal === "needs_input") return { label: tr("outcome.needs_input", null, "需要你确认"), mark: "?", tone: "warn", open: true };
  if (terminal === "blocked") return { label: tr("outcome.blocked", null, "卡住了"), mark: "!", tone: "err", open: true };
  if (terminal === "cancelled") return { label: tr("outcome.cancelled", null, "已取消"), mark: "–", tone: "muted", open: false };
  // v3.0 R3-B: a broken turn gets its own line. Before this the enum had no
  // failure state, so a 401 or a tool panic reached the transcript as 完成.
  if (terminal === "failed") return { label: tr("outcome.failed", null, "本轮 · 失败"), mark: "✗", tone: "err", open: true };
  return null;
}

function turnOutcomeOpen(card, open) {
  if (!card) return;
  var head = card.querySelector(".turn-outcome-head");
  var body = card.querySelector(".turn-outcome-body");
  if (open) {
    card.classList.remove("collapsed");
    card.classList.add("open");
    if (body) body.classList.remove("hidden");
  } else {
    card.classList.add("collapsed");
    card.classList.remove("open");
    if (body) body.classList.add("hidden");
  }
  if (head) head.setAttribute("aria-expanded", open ? "true" : "false");
}

// Evidence is written with textContent only: paths, commands and notes are
// model output and may be full of < > & — they must read as text, never as
// nodes.
//
// v1.1.9: every list here is bounded. The command section previews the first
// six rows behind "显示全部 N 条" and the section itself is a fixed-height
// scroller (240px, style.css), so opening the card — or expanding the list —
// never makes the page taller than it was.
function paintOutcomeEvidence(body, evidence, terminal) {
  if (!body || !evidence || typeof evidence !== "object") return;
  // Inside the function on purpose: the outcome tests extract this function
  // alone and run it in a bare JS engine, so a module-level constant would be
  // undefined there while working in the app.
  var OUTCOME_PREVIEW_CMDS = 6;
  var OUTCOME_SCROLL_FILES = 8;
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  var files = Array.isArray(evidence.files) ? evidence.files : [];
  var commands = Array.isArray(evidence.commands) ? evidence.commands : [];
  var notes = Array.isArray(evidence.notes) ? evidence.notes : [];

  // Count what will actually be rendered: the title promises a number, and a
  // malformed entry renders nothing.
  var fileRows = [];
  for (var fi = 0; fi < files.length; fi++) {
    if (files[fi] && typeof files[fi] === "object") fileRows.push(files[fi]);
  }
  var cmdRows = [];
  for (var ci = 0; ci < commands.length; ci++) {
    if (commands[ci] && typeof commands[ci] === "object") cmdRows.push(commands[ci]);
  }

  function section(label, scroll, flow) {
    var sec = document.createElement("div");
    sec.className = "turn-outcome-sec" + (flow ? " is-flow" : "");
    var t = document.createElement("div");
    t.className = "turn-outcome-sec-title";
    t.textContent = label;
    sec.appendChild(t);
    // A scroller nobody can focus is a scroller nobody can use from the
    // keyboard: tabindex gives it PageUp/PageDown for free. No wheel handler
    // is installed, so the wheel keeps scrolling the page until the list runs
    // out (overscroll-behavior: contain stops it chaining further).
    if (scroll) {
      sec.tabIndex = 0;
      sec.setAttribute("role", "region");
      sec.setAttribute("aria-label", label);
    }
    body.appendChild(sec);
    return sec;
  }

  function setSectionTitle(sec, label) {
    var t = sec.querySelector(".turn-outcome-sec-title");
    if (t) t.textContent = label;
    // getAttribute(k) !== null rather than hasAttribute(k): the outcome suites
    // run this file in a small DOM shim whose Element has getAttribute but no
    // hasAttribute, and the two are equivalent for this check.
    if (sec.getAttribute("aria-label") !== null) sec.setAttribute("aria-label", label);
  }

  if (fileRows.length) {
    var fsec = section("", fileRows.length > OUTCOME_SCROLL_FILES);
    for (var fr = 0; fr < fileRows.length; fr++) {
      var f = fileRows[fr];
      var frow = document.createElement("div");
      frow.className = "turn-outcome-row";
      var pathText = String(f.path == null ? "" : f.path);
      var pathEl = document.createElement("span");
      pathEl.className = "turn-outcome-path";
      pathEl.textContent = pathText;
      // One line + ellipsis is only honest when the full text stays reachable.
      pathEl.title = pathText;
      frow.appendChild(pathEl);
      var addEl = document.createElement("span");
      addEl.className = "diff-add-n";
      addEl.textContent = "+" + ctxCompactCount(f.added);
      frow.appendChild(addEl);
      var delEl = document.createElement("span");
      delEl.className = "diff-del-n";
      delEl.textContent = "−" + ctxCompactCount(f.removed);
      frow.appendChild(delEl);
      fsec.appendChild(frow);
    }
    if (fileRows.length > OUTCOME_SCROLL_FILES) fsec.classList.add("is-capped");
    setSectionTitle(fsec, tr("outcome.files", { n: fileRows.length }, "改动的文件 (" + fileRows.length + ")"));
  }

  if (cmdRows.length) {
    var csec = section("", true);
    for (var cr = 0; cr < cmdRows.length; cr++) {
      var c = cmdRows[cr];
      var hasExit = typeof c.exit_code === "number" && isFinite(c.exit_code);
      // A non-zero exit is a failure the user must see, so it is the one thing
      // that colours a row here.
      var failed = hasExit && c.exit_code !== 0;
      var crow = document.createElement("div");
      crow.className = "turn-outcome-row" + (failed ? " is-fail" : "") +
        (cr >= OUTCOME_PREVIEW_CMDS ? " is-extra" : "");
      var cmdText = String(c.command == null ? "" : c.command);
      var cmdEl = document.createElement("span");
      cmdEl.className = "turn-outcome-cmd";
      cmdEl.textContent = cmdText;
      cmdEl.title = cmdText;
      crow.appendChild(cmdEl);
      var codeEl = document.createElement("span");
      codeEl.className = "turn-outcome-exit" + (failed ? " turn-outcome-exit-fail" : "");
      codeEl.textContent = (hasExit ? "exit " + Math.round(c.exit_code) : "exit ?") +
        (c.skipped === true ? tr("outcome.skippedSuffix", null, " · 跳过") : "");
      crow.appendChild(codeEl);
      csec.appendChild(crow);
    }
    if (cmdRows.length > OUTCOME_PREVIEW_CMDS) {
      // Fixed height from the first paint: see .turn-outcome-sec.is-capped.
      csec.classList.add("is-capped");
      var more = document.createElement("button");
      more.type = "button";
      more.className = "turn-outcome-more";
      more.setAttribute("aria-expanded", "false");
      more.textContent = tr("outcome.showAll", { n: cmdRows.length }, "显示全部 " + cmdRows.length + " 条");
      more.addEventListener("click", function () {
        var open = !csec.classList.contains("expanded");
        csec.classList.toggle("expanded", open);
        more.setAttribute("aria-expanded", open ? "true" : "false");
        more.textContent = open
          ? tr("outcome.collapse", null, "收起")
          : tr("outcome.showAll", { n: cmdRows.length }, "显示全部 " + cmdRows.length + " 条");
      });
      csec.appendChild(more);
    }
    setSectionTitle(csec, tr("outcome.commands", { n: cmdRows.length }, "运行过的命令 (" + cmdRows.length + ")"));
  }

  if (notes.length) {
    var nsec = section("", false, true);
    for (var ni = 0; ni < notes.length; ni++) {
      if (typeof notes[ni] !== "string") continue;
      var noteEl = document.createElement("div");
      noteEl.className = "turn-outcome-note";
      noteEl.textContent = notes[ni];
      nsec.appendChild(noteEl);
    }
    setSectionTitle(nsec, terminal === "blocked"
      ? tr("outcome.stopPoint", null, "卡点")
      : tr("outcome.notes", null, "备注"));
  }
}

// The badge hangs under the LAST assistant message of the turn — the place the
// eye already is when the turn stops.
function turnOutcomeHost() {
  if (!messageListEl) return null;
  var nodes = messageListEl.querySelectorAll(".msg.assistant");
  if (nodes && nodes.length) return nodes[nodes.length - 1];
  // A turn that ended before any text existed still gets its badge, in the flow.
  return messageListEl;
}

function renderTurnOutcome(evt) {
  if (!evt || typeof evt !== "object") return null;
  var spec = outcomeSpec(evt.terminal);
  if (!spec) return null;
  // The contract always carries evidence; an event without it is malformed and
  // is dropped instead of shown as an empty badge.
  var evidence = evt.evidence;
  if (!evidence || typeof evidence !== "object" || Array.isArray(evidence)) return null;
  var host = turnOutcomeHost();
  if (!host) return null;

  // One badge per message: a repeated outcome replaces the previous badge.
  if (host.childNodes) {
    for (var i = host.childNodes.length - 1; i >= 0; i--) {
      var child = host.childNodes[i];
      if (child && child.classList && child.classList.contains("turn-outcome")) {
        host.removeChild(child);
      }
    }
  }

  var card = document.createElement("div");
  card.className = "turn-outcome tone-" + spec.tone;
  card.dataset.terminal = String(evt.terminal);
  card.setAttribute("data-terminal", String(evt.terminal));
  card.setAttribute("data-tone", spec.tone);

  var head = document.createElement("button");
  head.type = "button";
  head.className = "turn-outcome-head";
  var mark = document.createElement("span");
  mark.className = "turn-outcome-mark";
  mark.textContent = spec.mark;
  var label = document.createElement("span");
  label.className = "turn-outcome-label";
  label.textContent = spec.label;
  var chev = document.createElement("span");
  chev.className = "turn-outcome-chev";
  chev.textContent = "›";
  head.appendChild(mark);
  head.appendChild(label);
  head.appendChild(chev);
  card.appendChild(head);

  var body = document.createElement("div");
  body.className = "turn-outcome-body";
  card.appendChild(body);

  // needs_input: the reason the model is waiting on is not optional reading.
  // A failure carries its own cause (and the stage it died in).
  var reason = typeof evt.downgrade_reason === "string" ? evt.downgrade_reason.trim() : "";
  var cause = typeof evt.cause === "string" ? evt.cause.trim() : "";
  var stage = typeof evt.stage === "string" ? evt.stage.trim() : "";
  if (!reason) reason = cause;
  if (reason) {
    var reasonEl = document.createElement("div");
    reasonEl.className = "turn-outcome-reason";
    reasonEl.textContent = reason;
    body.appendChild(reasonEl);
  }
  if (String(evt.terminal) === "failed") {
    var hint = document.createElement("div");
    hint.className = "turn-outcome-hint";
    hint.textContent = failureSuggestion(stage, String(evt.terminal), evt.limit_secs);
    body.appendChild(hint);
    var actions = document.createElement("div");
    actions.className = "turn-outcome-actions";
    actions.appendChild(outcomeAction((typeof t === "function" ? t("outcome.action.retry") : "重试"), function () {
      if (typeof startEdit === "function") startEdit();
    }));
    actions.appendChild(outcomeAction((typeof t === "function" ? t("outcome.action.switchModel") : "换模型"), function () {
      var chip = document.getElementById("profile-chip");
      if (chip) chip.click();
    }));
    actions.appendChild(outcomeAction((typeof t === "function" ? t("outcome.action.details") : "看详情"), function () {
      card.classList.toggle("open");
      card.classList.toggle("collapsed");
    }));
    body.appendChild(actions);
  }
  paintOutcomeEvidence(body, evidence, evt.terminal);

  turnOutcomeOpen(card, spec.open);
  head.addEventListener("click", function () {
    turnOutcomeOpen(card, !card.classList.contains("open"));
  });
  host.appendChild(card);
  // The turn is closed: the composer strip has done its job, and the next turn
  // is allowed one hint of each kind again.
  ctxPressureHide();
  ctxPressureResetTurn();
  if (typeof scrollToBottom === "function") scrollToBottom();
  return card;
}

// The single entry point the SSE switch calls. It never throws: a renderer
// fault is swallowed so the transcript keeps streaming.
function handleTurnUxEvent(evt) {
  if (!evt || typeof evt !== "object") return false;
  try {
    if (evt.type === "context_pressure") {
      renderContextPressure(evt);
      return true;
    }
    if (evt.type === "context_compacted") {
      renderContextCompacted(evt);
      return true;
    }
    if (evt.type === "turn_outcome") {
      renderTurnOutcome(evt);
      return true;
    }
  } catch (e) {
    // Silent by design (spec §5): a malformed event must not break the stream.
  }
  return false;
}

// --- P16 ask_user card ---
let currentAskId = null;

function showAskCard(evt) {
  if (!askCard || !askQuestion) return;
  currentAskId = evt.ask_id;
  askQuestion.textContent = evt.question || "";
  askOptions.innerHTML = "";
  (evt.options || []).forEach(function (opt) {
    const row = document.createElement("div");
    row.className = "ask-option";
    row.textContent = opt;
    row.addEventListener("click", function () {
      sendAskAnswer(opt);
    });
    askOptions.appendChild(row);
  });
  askInput.value = "";
  askCard.classList.remove("hidden");
}

function hideAsk() {
  if (askCard) askCard.classList.add("hidden");
  currentAskId = null;
}

function sendAskAnswer(answer) {
  if (!currentAskId) return;
  const id = currentAskId;
  const text = (answer || "").trim();
  if (!text) return;
  fetch(apiUrl("/api/ask"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ask_id: id, answer: text }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) {
      showError(data.message || data.error);
      // v3.0.6 (I-60): the card STAYS — hiding it cleared currentAskId while the
      // model kept blocking, so one 401/410 wedged the conversation.
      return;
    }
    hideAsk();
  }).catch(function (err) {
    showError("Answer failed: " + err.message);
    // Network failure: keep the card so the user can retry.
  });
}

// --- attachments ---
function addAttachmentFile(file) {
  pendingAttachments.push(file);
  renderAttachmentChips();
}

function removeAttachmentAt(index) {
  pendingAttachments.splice(index, 1);
  renderAttachmentChips();
}

function renderAttachmentChips() {
  attachRow.innerHTML = "";
  if (!pendingAttachments.length) {
    attachRow.classList.add("hidden");
    return;
  }
  attachRow.classList.remove("hidden");
  pendingAttachments.forEach(function (file, idx) {
    const chip = document.createElement("span");
    chip.className = "attach-chip";
    const icon = document.createElement("svg");
    icon.className = "ic sm";
    icon.innerHTML = '<use href="#i-' + (file.type && file.type.startsWith("image/") ? "image" : "paperclip") + '"/>';
    const label = document.createElement("span");
    label.textContent = file.name;
    const x = document.createElement("button");
    x.type = "button";
    x.className = "chip-x";
    x.title = t("attach.remove");
    x.setAttribute("aria-label", t("attach.remove"));
    x.innerHTML = '<svg class="ic sm"><use href="#i-x"/></svg>';
    x.addEventListener("click", function () { removeAttachmentAt(idx); });
    chip.appendChild(icon);
    chip.appendChild(label);
    chip.appendChild(x);
    attachRow.appendChild(chip);
  });
}

function clearAttachments() {
  pendingAttachments.length = 0;
  renderAttachmentChips();
}

// Uploads each pending file to /api/upload and returns
// { ok: [attachmentMeta...], failed: [File...] } so the caller can keep the
// failed files pending for a retry instead of losing them.
function uploadAttachments(files) {
  const results = [];
  const failed = [];
  const queue = files.slice();
  const sid = currentSessionId || "";
  function next() {
    if (!queue.length) return Promise.resolve({ ok: results, failed: failed });
    const file = queue.shift();
    if (file && file.__preuploaded) { results.push({ path: file.path, name: file.name, mime: file.mime || file.type || "application/octet-stream", size: file.size || 0 }); return next(); }
    if (file.size > 512 * 1024 * 1024) {
      failed.push(file);
      showError(t("upload.fail", { err: file.name + " exceeds the 512MB limit" }));
      return next();
    }
    const fd = new FormData();
    fd.append("file", file);
    const url = apiUrl("/api/upload") + (sid ? ("?session_id=" + encodeURIComponent(sid)) : "");
    return fetch(url, { method: "POST", body: fd }).then(function (resp) {
      if (!resp.ok) {
        return resp.text().then(function (bodyText) {
          var msg = "HTTP " + resp.status;
          try { var j = JSON.parse(bodyText); msg = j.message || j.error || msg; } catch (e) {}
          throw new Error(msg + " (" + file.name + ")");
        });
      }
      return resp.json();
    }).then(function (data) {
      if (!data.ok) {
        throw new Error((data.message || data.error || "upload failed") + " (" + file.name + ")");
      }
      var f = data.files && data.files[0];
      if (f) {
        results.push({ path: f.path, name: f.name, mime: f.mime, size: f.size });
      }
      return next();
    }).catch(function (err) {
      failed.push(file);
      showError(t("upload.fail", { err: err.message }));
      return next();
    });
  }
  return next();
}

// --- plan card ---
function parsePlanSteps(planText) {
  if (!planText) return [];
  const steps = [];
  let inList = false;
  planText.split("\n").forEach(function (line) {
    const m = line.trim().match(/^(?:\d+[.)]|\d+[\u3001]|[-*]|Step\s*\d+\s*[:\uff1a])\s*(.+)$/i);
    if (m) {
      steps.push(m[1]);
      inList = true;
    } else if (inList && line.trim()) {
      steps[steps.length - 1] += " " + line.trim();
    }
  });
  return steps.filter(function (s) { return s.trim().length > 0; });
}

function showPlanCard(mode) {
  fetch(apiUrl("/api/plan")).then(function (r) { return r.json(); }).then(function (data) {
    let planText = data && data.plan ? data.plan : "";
    if (!planText && typeof data === "string") planText = data;
    if (!planText) {
      if (planCardEl) planCardEl.classList.add("hidden");
      return;
    }
    lastPlanText = planText;
    renderPlanCard(planText, mode);
  }).catch(function () {
    if (planCardEl) planCardEl.classList.add("hidden");
  });
}

function renderPlanCard(planText, mode) {
  if (!planCardEl) return;
  const steps = parsePlanSteps(planText);
  planCardEl.innerHTML = "";
  planCardEl.classList.remove("hidden");

  const header = document.createElement("div");
  header.className = "plan-card-header";
  const headIcon = document.createElement("svg");
  headIcon.className = "ic sm";
  headIcon.innerHTML = '<use href="#i-list"/>';
  const title = document.createElement("span");
  title.className = "plan-card-title";
  title.textContent = t("plan.title");
  header.appendChild(headIcon);
  header.appendChild(title);

  const toggle = document.createElement("button");
  toggle.type = "button";
  toggle.className = "plan-toggle";
  toggle.innerHTML = '<svg class="ic sm"><use href="#i-chevron-down"/></svg>';
  toggle.addEventListener("click", function () {
    const body = planCardEl.querySelector(".plan-card-body");
    const collapsed = body.classList.toggle("hidden");
    toggle.classList.toggle("collapsed", collapsed);
  });
  header.appendChild(toggle);

  if (mode === "plan") {
    const approve = document.createElement("button");
    approve.type = "button";
    approve.className = "plan-approve-btn btn-secondary";
    approve.innerHTML = '<svg class="ic sm"><use href="#i-check"/></svg><span>' + t("plan.approve") + '</span>';
    approve.addEventListener("click", function () {
      planCardEl.classList.add("hidden");
      sendPlanned(lastTaskInput || "Execute the current plan");
    });
    header.appendChild(approve);
    const body = document.createElement("div");
    body.className = "plan-card-body";
    const pre = document.createElement("pre");
    pre.className = "plan-card-text";
    pre.textContent = planText;
    body.appendChild(pre);
    planCardEl.appendChild(header);
    planCardEl.appendChild(body);
    return;
  }

  const body = document.createElement("div");
  body.className = "plan-card-body";
  steps.forEach(function (stepText, idx) {
    const row = document.createElement("div");
    row.className = "plan-step";
    row.dataset.step = idx + 1;
    const light = document.createElement("span");
    light.className = "plan-light paused";
    light.setAttribute("data-state", "paused");
    const label = document.createElement("span");
    label.className = "plan-step-text";
    label.textContent = (idx + 1) + ". " + stepText;
    row.appendChild(light);
    row.appendChild(label);
    body.appendChild(row);
  });
  planCardEl.appendChild(header);
  planCardEl.appendChild(body);
  const first = planCardEl.querySelector('.plan-step[data-step="1"] .plan-light');
  if (first) setPlanLight(first, "running");
  // Mirror the plan steps into the floating panel so it shows progress even in
  // Do mode before/without any todo_write (guarded: todos win when present).
  if (window.TodoPanel) window.TodoPanel.setPlanSteps(currentSessionId, planText);
  scrollToBottom();
}

function setPlanLight(light, state) {
  light.className = "plan-light " + state;
  light.setAttribute("data-state", state);
}

function markPlanStepDone(step) {
  if (!planCardEl || planCardEl.classList.contains("hidden")) return;
  const row = planCardEl.querySelector('.plan-step[data-step="' + step + '"]');
  if (row) {
    const light = row.querySelector(".plan-light");
    if (light) setPlanLight(light, "done");
  }
  const steps = planCardEl.querySelectorAll(".plan-step");
  const nextStep = Number(step) + 1;
  steps.forEach(function (r) {
    const light = r.querySelector(".plan-light");
    if (!light || light.classList.contains("done")) return;
    const n = parseInt(r.dataset.step, 10);
    setPlanLight(light, n === nextStep ? "running" : "paused");
  });
}

function collapsePlanCard() {
  if (!planCardEl || planCardEl.classList.contains("hidden")) return;
  const doneCount = planCardEl.querySelectorAll(".plan-light.done").length;
  const total = planCardEl.querySelectorAll(".plan-step").length;
  const body = planCardEl.querySelector(".plan-card-body");
  const title = planCardEl.querySelector(".plan-card-title");
  if (title && total > 0) {
    // Only claim "finished" when every step is actually done; otherwise this is
    // still in progress (previously it always said "finished 0/N").
    title.textContent = (doneCount >= total)
      ? t("plan.done.summary", { done: doneCount, total: total })
      : t("plan.progress.summary", { done: doneCount, total: total });
  }
  if (body) body.classList.add("hidden");
  const toggle = planCardEl.querySelector(".plan-toggle");
  if (toggle) toggle.classList.add("collapsed");
}

// Drive the in-message plan-card step lights from the model's todo_write items.
// The old [STEP_DONE:n] marker path is never emitted by current prompts, so
// without this the plan card lights would never advance. Mapping is by index
// (plan step N ↔ todo item N), which is the closest stable correspondence.
function syncPlanLightsFromTodos(items) {
  if (!planCardEl || planCardEl.classList.contains("hidden") || !Array.isArray(items)) return;
  const steps = planCardEl.querySelectorAll(".plan-step");
  if (!steps.length) return;
  items.forEach(function (it, idx) {
    const row = steps[idx];
    if (!row) return;
    const light = row.querySelector(".plan-light");
    if (!light) return;
    const st = (it && it.status) ? String(it.status) : "pending";
    if (st === "completed" || st === "done") setPlanLight(light, "done");
    else if (st === "in_progress" || st === "running") setPlanLight(light, "running");
    else setPlanLight(light, "paused");
  });
}

// ===== v2.0: the plan strip =====
// A todo_write can carry a seven-item plan; printing it as a card pushes the
// answer off screen. One line says how far the plan got ("计划 · 3/7 完成") and
// the list is one click away. The strip is rewritten in place on every update
// of the same turn, so a turn can never grow a second one.
var planStripEl = null;
var planStripKey = "";
// One plan strip per turn. The key changes when the turn ends, so a repeated
// todo_write rewrites the SAME node while a new turn builds its own instead of
// stacking a second strip next to the previous answer's.
var planStripSeq = 0;

function planStripCounts(items) {
  var done = 0;
  for (var i = 0; i < items.length; i += 1) {
    var st = planItemStatus(items[i]);
    if (st === "completed" || st === "done") done += 1;
  }
  return { done: done, total: items.length };
}

// One normalised plan item: a title plus a status. Every source (live
// todo_write arguments, a view_task result, a replayed persisted row) lands
// here first, so no renderer has to know which shape it came from.
function planItemStatus(it) {
  if (!it || typeof it !== "object") return "pending";
  if (it.done === true) return "completed";
  var st = it.status != null ? String(it.status) : "";
  return st || "pending";
}

function planItemText(it) {
  if (it == null) return "";
  if (typeof it === "string") return it;
  return String(it.text || it.title || it.content || it.task || it.label || it.step || it.name || "");
}

function planItemsFromArgs(args) {
  var a = args;
  if (typeof a === "string") {
    try { a = JSON.parse(a); } catch (e) { return []; }
  }
  if (!a || typeof a !== "object") return [];
  var list = Array.isArray(a) ? a : (Array.isArray(a.items) ? a.items : (Array.isArray(a.tasks) ? a.tasks : null));
  if (!list) return [];
  var out = [];
  for (var i = 0; i < list.length; i += 1) {
    var text = planItemText(list[i]);
    if (!text) continue;
    out.push({ text: text, status: planItemStatus(list[i]) });
  }
  return out;
}

// A view_task (or a replayed todo_write whose arguments were not persisted)
// carries the list only in its RESULT. JSON is the one structured form read
// here; anything else falls back to the checkbox lines the model writes, and a
// row that matches neither is simply not a plan item.
function planItemsFromResult(output) {
  var s = String(output == null ? "" : output).trim();
  if (!s) return [];
  var parsed = null;
  try { parsed = JSON.parse(s); } catch (e) { parsed = null; }
  if (parsed != null) {
    var fromJson = planItemsFromArgs(parsed);
    if (fromJson.length) return fromJson;
    if (typeof parsed === "string") return planItemsFromResult(parsed);
  }
  var rows = [];
  var lines = s.replace(/\r\n?/g, "\n").split("\n");
  for (var i = 0; i < lines.length && rows.length < 32; i += 1) {
    var m = lines[i].match(/^\s*(?:[-*+]|\d+[.)])\s*\[( |x|X|~|>|-)\]\s+(.+)$/);
    if (!m) continue;
    var mark = m[1].toLowerCase();
    // v3.0.6 (plan ledger): "[>]" (in progress) belongs to this class too.
    var status = mark === "x" ? "completed"
      : (mark === "~" || mark === ">") ? "in_progress"
      : (mark === "-") ? "cancelled" : "pending";
    rows.push({ text: m[2].trim(), status: status });
  }
  return rows;
}

function buildPlanStrip() {
  var strip = document.createElement("div");
  strip.className = "plan-strip";
  strip.setAttribute("data-plan-strip", "1");
  // Focusable as a whole so Esc can be caught from anywhere inside the strip;
  // the head is a real <button>, so Tab + Enter already open it.
  strip.tabIndex = -1;
  var head = document.createElement("button");
  head.type = "button";
  head.className = "plan-strip-head";
  head.setAttribute("aria-expanded", "false");
  head.title = t("plan.strip.expand");
  var icon = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  icon.setAttribute("class", "ic sm plan-strip-icon");
  icon.setAttribute("viewBox", "0 0 24 24");
  icon.setAttribute("aria-hidden", "true");
  icon.innerHTML = '<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>';
  var title = document.createElement("span");
  title.className = "plan-strip-title";
  var chev = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  chev.setAttribute("class", "ic sm chev plan-strip-chev");
  chev.setAttribute("viewBox", "0 0 24 24");
  chev.setAttribute("aria-hidden", "true");
  chev.innerHTML = '<path d="m6 9 6 6 6-6" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>';
  var body = document.createElement("div");
  body.className = "plan-strip-body collapsed";
  head.appendChild(icon);
  head.appendChild(title);
  head.appendChild(chev);
  function setPlanStripOpen(open) {
    body.classList.toggle("collapsed", !open);
    head.setAttribute("aria-expanded", open ? "true" : "false");
    strip.classList.toggle("open", open);
    head.title = open ? t("plan.strip.collapse") : t("plan.strip.expand");
  }
  head.addEventListener("click", function () {
    setPlanStripOpen(body.classList.contains("collapsed"));
  });
  // Esc collapses the list; Enter/Space on the head stays the native button
  // behaviour, and the head keeps its focus ring (see .plan-strip-head:focus-visible).
  strip.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    if (!e || e.key !== "Escape") return;
    if (body.classList.contains("collapsed")) return;
    setPlanStripOpen(false);
    if (e.stopPropagation) e.stopPropagation();
    if (head.focus) head.focus();
  });
  strip.appendChild(head);
  strip.appendChild(body);
  return strip;
}

var PLAN_STRIP_MAX = 8;

// Keep ONE plan strip per turn, at the place in the flow where the plan first
// appeared. opts.anchor / opts.host are for history replay, which renders into
// a fragment; the live path appends to the transcript.
function renderPlanStrip(items, opts) {
  if (!messageListEl || !Array.isArray(items) || !items.length) return null;
  opts = opts || {};
  var key = opts.key || ("t" + planStripSeq);
  var host = opts.host || messageListEl;
  var anchor = opts.anchor || null;
  var counts = planStripCounts(items);
  // A detached strip (session switch) or a strip from an earlier turn is never
  // reused: the next turn builds its own instead of writing into stale DOM.
  if (!planStripEl || planStripEl.parentNode !== host || planStripKey !== key) {
    planStripEl = buildPlanStrip();
    planStripKey = key;
    if (anchor && anchor.parentNode === host) host.insertBefore(planStripEl, anchor);
    else host.appendChild(planStripEl);
  }
  var title = planStripEl.querySelector(".plan-strip-title");
  if (title) title.textContent = t("plan.strip.title", { done: counts.done, total: counts.total });
  var body = planStripEl.querySelector(".plan-strip-body");
  if (!body) return planStripEl;
  body.innerHTML = "";
  // At most eight rows, then one quiet "more" line: this is a status line, not
  // the plan document. The body itself is clamped to three rows by CSS.
  items.slice(0, PLAN_STRIP_MAX).forEach(function (it) {
    var st = planItemStatus(it);
    var row = document.createElement("div");
    row.className = "plan-strip-row";
    row.dataset.status = st;
    var dot = document.createElement("span");
    dot.className = "plan-strip-dot";
    var txt = document.createElement("span");
    txt.className = "plan-strip-text";
    txt.textContent = planItemText(it);
    row.appendChild(dot);
    row.appendChild(txt);
    body.appendChild(row);
  });
  if (items.length > PLAN_STRIP_MAX) {
    var more = document.createElement("div");
    more.className = "plan-strip-row plan-strip-more";
    more.textContent = t("plan.strip.more", { n: items.length - PLAN_STRIP_MAX });
    body.appendChild(more);
  }
  return planStripEl;
}

// Live: a todo_write / view_task FINISH carries the authoritative list (its
// result may differ from the arguments, e.g. view_task returns the stored one).
function syncPlanStripFromTool(name, args, result) {
  if (!/^(todo_write|view_task)$/.test(String(name || ""))) return;
  // v3.0.6 (plan ledger): RESULT first — arguments are the claim, the result is
  // what the ledger accepted after checking it against a real action.
  var items = planItemsFromResult(result);
  if (!items.length) items = planItemsFromArgs(args);
  if (items.length) renderPlanStrip(items);
}

// v3.0.6 (plan ledger): the finished call rewrites the panel with the ACCEPTED
// list, so a claimed-but-refused step cannot stay green while the plan block
// (computed progress) disagrees.
function syncTodoPanelFromTool(evt) {
  if (!evt || String(evt.name || "") !== "todo_write") return;
  if (evt.status && evt.status !== "ok") return;
  var rows = planItemsFromResult(evt.output);
  if (!rows.length) return;
  var owner = todoSessionFor(evt);
  if (!owner) return;
  var panelRows = rows.map(function (r) {
    return { content: r.text, status: r.status };
  });
  if (window.TodoPanel) window.TodoPanel.setTodos(owner, panelRows);
  // The in-message plan card's lights are the same truth, and only the visible
  // conversation has one.
  if (owner === currentSessionId) syncPlanLightsFromTodos(panelRows);
}

// Where a NEW strip is inserted: the top of the tool run that carries the plan
// (a group head, not its body), so the line reads before the cards it describes
// and can never split a group into two.
function planAnchorForCard(card, host) {
  var container = host || messageListEl;
  if (!card || !container) return null;
  var top = card;
  while (top.parentNode && top.parentNode !== container) top = top.parentNode;
  if (top.parentNode !== container) return null;
  if (top.classList && top.classList.contains("tool-group-body")) {
    var head = top.previousSibling;
    if (head && head.classList && head.classList.contains("tool-group-head")) return head;
  }
  return top;
}

// Replay: a persisted todo_write / view_task row is the only record of what the
// plan was, so its strip is rebuilt from that row at its place in the flow. The
// key is the turn's own user message, so a second update in the same replayed
// turn rewrites this node instead of stacking another strip.
function planStripReplayKey(top) {
  var node = top ? top.previousSibling : null;
  while (node) {
    if (node.classList && node.classList.contains("msg") &&
        node.classList.contains("user") && node.dataset && node.dataset.mid) {
      return "h:" + node.dataset.mid;
    }
    node = node.previousSibling;
  }
  return "h:head";
}

function replayPlanStrip(card, entry, host) {
  if (!card || !host) return null;
  var summary = (entry && entry.tool_summary) ? entry.tool_summary : [];
  var meta = (summary.length && summary[0] && typeof summary[0] === "object") ? summary[0] : {};
  var name = meta.name ? String(meta.name) : String((entry && entry.content) || "");
  if (!/^(todo_write|view_task)$/.test(name)) return null;
  // v3.0.6: same order as the live path — RESULT (accepted) before arguments.
  var items = planItemsFromResult(meta.result != null ? String(meta.result) : "");
  if (!items.length) items = planItemsFromArgs(meta.args);
  if (!items.length) return null;
  var anchor = planAnchorForCard(card, host);
  return renderPlanStrip(items, { host: host, anchor: anchor, key: planStripReplayKey(anchor || card) });
}

// --- send / chat ---
// v3.1.1 P1: rapid repeated sends (Ctrl+Enter held down / double click) used to
// issue one /api/chat per keypress before the first response came back, so a
// single turn produced several duplicate user rows. One send in flight at a
// time; released when the request settles or the turn is stopped.
var sendInFlight = false;
function sendTask() {
  if (sendInFlight) return;
  const input = taskInput.value.trim();
  if (!input) return;
  sendInFlight = true;
  // P25 task 4: sending while the agent is running is allowed — the message is
  // queued as a steer and injected into the next turn (queued chip).
  const mode = currentMode();
  lastTaskInput = input;
  // v1.1.5: clear the draft before the bubble is appended. It used to be cleared
  // a few lines later through cancelEdit(), in the same task, so this changes no
  // measured timing - it just keeps the send path to one layout pass and makes
  // the order explicit. The scroll fix in this release is the composer mirror,
  // not this.
  const sentAttachments = pendingAttachments.slice();
  taskInput.value = "";
  autoGrowTextarea();
  const sentBubble = createUserBubble(input, sentAttachments.slice());
  // v1.0.10: attach the retract button to the live bubble immediately (it used
  // to only appear after a full restart, because only loadHistory called it).
  lastUserMsgText = input;
  attachRetractButton();
  revealDialogue();
  showPlanCard(mode);
  // P17 task 4: clear any pending edit mode on a fresh send.
  cancelEdit();
  // Start task estimation
  startTaskEstimation(input);
  performChat(input, mode, undefined, sentBubble, sentAttachments);
}

function sendPlanned(input) {
  // P25 task 4 (alignment): approving a plan while the agent is running is now
  // allowed — the execution instruction is queued as a steer (identical to
  // sendTask), so the experience is consistent instead of silently dropping.
  setMode("do");
  revealDialogue();
  // Same ordering rule as sendTask: settle the composer before the bubble.
  const plannedAttachments = pendingAttachments.slice();
  taskInput.value = "";
  autoGrowTextarea();
  const plannedBubble = createUserBubble(input, plannedAttachments.slice());
  // v1.0.10: the retract button previously only appeared after a full reload
  // (attachRetractButton was only called from loadHistory). Attach it to the
  // live bubble immediately.
  lastUserMsgText = input;
  attachRetractButton();
  showPlanCard("do");
  // L10 fix: carry over any attachments the user had pending so approving a
  // plan doesn't silently drop them. NOTE: pass nothing here so performChat
  // UPLOADS the raw File objects first — passing `pendingAttachments.slice()`
  // as "pre-attachments" sent bare File objects to /api/chat, which JSON-
  // serialized to `{}` and broke the request.
  performChat(input, "do", undefined, plannedBubble, plannedAttachments);
}

// v1.4.0: the floating todo panel belongs to ONE conversation. Ownership here
// must be authoritative — unlike `taskSessionFor`, an event with no session id
// and no task mapping does NOT inherit the visible conversation. Guessing is
// exactly how a finished turn in B used to hide A's list.
function todoSessionFor(evt) {
  if (evt.session_id) return String(evt.session_id);
  if (evt.task_id && taskSessionMap[evt.task_id] !== undefined) return taskSessionMap[evt.task_id];
  return "";
}

// v1.5.0: both per-conversation side surfaces follow the visible session.
function syncSessionPanels(sid) {
  var id = sid == null ? "" : String(sid);
  if (window.TodoPanel) window.TodoPanel.setSession(id);
  if (window.CloseRail) window.CloseRail.setSession(id);
}

function taskSessionFor(evt) {
  // Transport-owned session id is authoritative after reloads and for tasks
  // started by another window. The local map is only a fast supplementary path.
  if (evt.session_id) return String(evt.session_id);
  if (evt.task_id && taskSessionMap[evt.task_id] !== undefined) return taskSessionMap[evt.task_id];
  // Never guess that an unknown task belongs to whichever conversation is visible.
  if (evt.task_id) return "";
  return currentSessionId;
}

function performChat(input, mode, preAttachments, sentBubble, sentAttachments) {
  // P27: remember which session this task belongs to so streamed events from a
  // different session (user switched mid-run) are not rendered into the wrong
  // timeline. Tasks are tracked by task_id, not a single slot (multiple tasks
  // can run across sessions).
  const ownerSession = currentSessionId;
  // v4.0.0 QA (B1): pre-bind a client task id before POST so fast SSE frames
  // are attributed instead of dropped. The server echoes this id.
  const pendingTaskId = (typeof newClientTaskId === "function") ? newClientTaskId() : ("ct-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 10));
  if (ownerSession) { if (typeof bindTaskSession === "function") bindTaskSession(pendingTaskId, ownerSession); else taskSessionMap[pendingTaskId] = ownerSession; }
  let sendFailedDone = false;
  // v1.1.5: one failure path for every way a send can fail. The draft was
  // cleared optimistically in sendTask, and the bubble was appended at the same
  // time; restoring one without removing the other shows the same message twice.
  function sendFailed(message) {
    if (sendFailedDone) return;
    sendFailedDone = true;
    // Only THIS send's bubble may be withdrawn. Another send can append its own
    // bubble while this one is still in flight, and the global lastUserBubbleEl
    // then points at the wrong one (review N1: a slow upload failure removed the
    // NEXT message).
    const typedSince = !!taskInput.value.trim();
    const host = sentBubble && sentBubble.parentNode;
    if (!typedSince && host && host.parentNode && host.classList && host.classList.contains("msg")) {
      host.parentNode.removeChild(host);
    }
    if (!typedSince) {
      // Nothing new was typed, so the failed text belongs back in the composer
      // together with its attachments (review N2/N3).
      taskInput.value = input;
      autoGrowTextarea();
      // Review N1: restoring the old list wholesale wiped an attachment the user
      // picked during the round-trip. Only restore when nothing new is pending,
      // and never discard what is already there.
      if (sentAttachments && sentAttachments.length && !pendingAttachments.length) {
        sentAttachments.forEach(function (f) { pendingAttachments.push(f); });
        renderAttachmentChips();
      }
    }
    // When something WAS typed, the bubble stays: that is the one copy of the
    // failed text, and the new draft is left alone.
    if (message) showError(message);
    // v4.0.0 QA (B1): a failed send must never leave the composer stuck busy.
    if ((!ownerSession || currentSessionId === ownerSession) && typeof setStatus === "function") setStatus("idle");
  }
  const doUpload = preAttachments
    ? Promise.resolve({ ok: preAttachments, failed: [] })
    : uploadAttachments(pendingAttachments.slice());
  doUpload.then(function (res) {
    const attachments = res.ok || [];
    const failed = res.failed || [];
    if (failed.length) {
      // Keep only the files that failed so the user can retry them.
      pendingAttachments.length = 0;
      failed.forEach(function (f) { pendingAttachments.push(f); });
      renderAttachmentChips();
      if (!attachments.length) {
        throw new Error("attachment upload failed; please retry");
      }
    } else {
      clearAttachments();
    }
    return fetch(apiUrl("/api/chat"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ input: input, mode: mode, attachments: attachments, session_id: ownerSession || null, task_id: pendingTaskId }),
    }).then(function (r) { return r.json(); });
  }).then(function (data) {
    sendInFlight = false;
    if (!data || !data.ok) {
      if (typeof clearTaskBinding === "function") clearTaskBinding(pendingTaskId);
      sendFailed((data && (data.message || data.error)) || "chat failed");
      return;
    }
    const serverTaskId = data.task_id || pendingTaskId;
    if (!data.task_id) data.task_id = serverTaskId;
    else if (serverTaskId !== pendingTaskId && typeof clearTaskBinding === "function") clearTaskBinding(pendingTaskId);
    if (!currentSessionId && data.session_id) {
      currentSessionId = data.session_id;
      syncSessionPanels(currentSessionId);
    }
    const boundSession = data.session_id || ownerSession || "";
    if (typeof bindTaskSession === "function") bindTaskSession(serverTaskId, boundSession);
    else taskSessionMap[serverTaskId] = boundSession;
    // v3.1.1: the response belongs to the conversation that SENT it; never flip
    // another visible conversation's composer. B1: a fast turn already finished
    // over SSE must not be overwritten back to "running".
    if (!ownerSession || currentSessionId === ownerSession) {
      const terminal = (typeof taskTerminalState === "object" && taskTerminalState) ? (taskTerminalState[serverTaskId] || taskTerminalState[pendingTaskId]) : "";
      if (terminal) setStatus(terminal);
      else setStatus("running");
      scrollToBottom();
    }
  }).catch(function (err) {
    sendInFlight = false;
    if (typeof clearTaskBinding === "function") clearTaskBinding(pendingTaskId);
    sendFailed(t("send.fail", { err: err.message }));
  });
}

function cancelTask() {
  // v3.0.6: a Stop is never gated on the local `busy` flag. That flag is the
  // thing that was wrong (a dropped event, or an agent_busy rejection that used
  // to force idle), and refusing to cancel because of it is what left the user
  // with no way out but quitting the app. The server answers "no_active_task"
  // if nothing is running.
  if (stopping) return;
  stopping = true;
  busy = true;
  updateSendBtn();
  fetch(apiUrl("/api/cancel"), { method: "POST" }).then(function (r) { return r.json(); }).then(function (data) {
    if (data && data.ok === false) {
      // 409 "no active task" etc. — still re-sync below instead of lying.
      showError(data.message || data.error || "Cancel failed");
    }
    // Poll until the task ACTUALLY reaches a terminal state, so the button
    // does not flip back to "Send" while the model is still winding down.
    var tries = 0;
    (function poll() {
      tries++;
      fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
        var st = state.status || "idle";
        var terminal = (st === "idle" || st === "completed" || st === "failed" || st === "cancelled");
        if (terminal) {
          // merge note: HEAD kept polling forever after 40 tries; the done
          // branch bounds it and keeps Stop enabled. Bounded wins, and both
          // sides share the invariant: the button never flips back to Send
          // while the turn may still be running.
          // v3.0.6: the turn is over — hand the composer back immediately.
          setStatus(st);
          busy = false;
          stopping = false;
          sendInFlight = false;
          updateSendBtn();
          return;
        }
        if (tries >= 40) {
          // v3.0.6: the cancel was issued but the turn is STILL live. Do not
          // flip the button to Send — that is the same lie that took the Stop
          // away in the first place. Keep Stop (the user can click it again)
          // and say what actually happened.
          busy = true;
          stopping = false;
          updateSendBtn();
          showError(t("cancel.unconfirmed"));
          return;
        }
        setTimeout(poll, 400);
      }).catch(function () {
        // A failed poll is not evidence that the turn stopped either.
        if (tries >= 40) {
          busy = true;
          stopping = false;
          updateSendBtn();
          showError(t("cancel.unconfirmed"));
        } else {
          setTimeout(poll, 400);
        }
      });
    })();
  }).catch(function (err) {
    showError("Cancel failed: " + err.message);
    busy = false;
    stopping = false;
    updateSendBtn();
  });
}

function cancelSubAgent(taskId) {
  // v3.0.6 (I-61): sub-agents share the parent's cancellation token, so this
  // stops the WHOLE turn — the label says so and the log records the scope.
  if (taskId) {
    try { console.info("[close] cancelSubAgent(" + taskId + ") stops the WHOLE turn: sub-agents share the parent's token"); } catch (e) {}
  }
  cancelTask();
}

// P17 task 4: retract the last user message into the composer for editing.
// v1.0.10 fix: lastUserMsgId was NEVER assigned anywhere (only reset to null),
// so startEdit always bailed at the guard and the retract button did nothing.
// We now resolve the last user entry (id + content) from the server on click —
// the DB is the source of truth, and this also covers live-sent messages
// without waiting for a reload.
function startEdit() {
  const doTruncate = function (msgId, msgText) {
    fetch(apiUrl("/api/session/truncate"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ session_id: currentSessionId, message_id: msgId }),
    }).then(function (r) { return r.json(); }).then(function (data) {
      if (!data.ok) { showError(data.message || data.error); return; }
      editingMode = true;
      if (editBar) editBar.classList.remove("hidden");
      taskInput.value = msgText;
      autoGrowTextarea();
      loadHistory(currentSessionId);
    }).catch(function (e) { showError("Revert failed: " + e.message); });
  };
  const resolveAndTruncate = function () {
    fetch(apiUrl("/api/history?session=" + encodeURIComponent(currentSessionId) + "&limit=500"))
      .then(function (r) { return r.json(); })
      .then(function (entries) {
        var lastUser = null;
        (entries || []).forEach(function (e) { if (e.role === "user") lastUser = e; });
        if (!lastUser || !lastUser.id) { showError("No message to revert"); return; }
        lastUserMsgId = lastUser.id;
        lastUserMsgText = lastUser.content || "";
        doTruncate(lastUser.id, lastUser.content || "");
      })
      .catch(function (e) { showError("Revert failed: " + e.message); });
  };
  // v1.0.103: the server-side truncate now cancels AND waits for the worker to
  // settle before deleting, so the old client-side "cancel, guess 600ms, then
  // truncate" race is gone. One direct path for both idle and busy states.
  resolveAndTruncate();
}

function cancelEdit() {
  editingMode = false;
  if (editBar) editBar.classList.add("hidden");
  taskInput.value = "";
  autoGrowTextarea();
}

// v1.1.5: measure on a mirror, never on the real box. Writing `height:auto`
// first forces an extra collapsed layout (measured 1.1.4/Chromium: 2068→2027 vs
// 2068→2025); the mirror removes that layout, not an oscillation — both writes
// are synchronous in one handler.
var composerMirror = null;
var COMPOSER_MIRROR_PROPS = [
  "fontFamily", "fontSize", "fontWeight", "fontStyle", "fontVariant", "lineHeight",
  "letterSpacing", "wordSpacing", "textIndent", "textTransform",
  "paddingTop", "paddingRight", "paddingBottom", "paddingLeft",
  "borderTopWidth", "borderRightWidth", "borderBottomWidth", "borderLeftWidth",
  "whiteSpace", "wordBreak", "overflowWrap", "tabSize"
];

function composerMirrorEl() {
  if (composerMirror && composerMirror.isConnected) return composerMirror;
  var m = document.createElement("textarea");
  m.setAttribute("aria-hidden", "true");
  m.tabIndex = -1;
  m.style.position = "absolute";
  m.style.left = "-10000px";
  m.style.top = "0";
  m.style.height = "0";
  m.style.overflow = "hidden";
  m.style.visibility = "hidden";
  m.style.pointerEvents = "none";
  m.style.resize = "none";
  document.body.appendChild(m);
  composerMirror = m;
  return m;
}

function autoGrowTextarea() {
  if (!taskInput) return;
  var MAX = 176;
  var w = taskInput.offsetWidth || taskInput.clientWidth;
  if (!w) return; // the composer is not laid out yet; the next input call measures it
  var cs = window.getComputedStyle(taskInput);
  var m = composerMirrorEl();
  for (var i = 0; i < COMPOSER_MIRROR_PROPS.length; i++) {
    var p = COMPOSER_MIRROR_PROPS[i];
    if (cs[p]) m.style[p] = cs[p];
  }
  m.style.boxSizing = "border-box";
  m.style.width = w + "px";
  m.style.height = "0px";
  // No trailing newline: a textarea always has a final (possibly empty) line,
  // and adding one measured every draft one line too tall (empty = 68px instead
  // of the CSS 44px minimum). The mirror must see exactly what the real box has.
  m.value = taskInput.value;
  // scrollHeight already includes padding; the border is NOT added, so the box
  // matches what 1.1.4 produced (empty 44, two lines 66) and offsetHeight equals
  // scrollHeight for every tier.
  var h = Math.min(Math.max(44, m.scrollHeight), MAX);
  var cssH = h + "px";
  if (taskInput.style.height !== cssH) taskInput.style.height = cssH;
  var ov = h >= MAX ? "auto" : "hidden";
  if (taskInput.style.overflowY !== ov) taskInput.style.overflowY = ov;
}

// --- sessions ---
// v2.2.0: the sidebar PAGES the list instead of pulling every conversation.
// A request that carries paging parameters gets { ok, sessions, total, page,
// page_size } from GET /api/sessions; a pre-2.2 server ignores them and answers
// the old bare array holding EVERY row. The first answer decides the mode for
// the rest of the session:
//   "paged"  -> per-folder cursors, 30 a page, infinite scroll, server search;
//   "legacy" -> the whole array is already in hand, so render exactly as 1.7.0
//               did (one-shot list, client-side name filter).
// v1.0.10: session name search (filters the drawer list by title substring).
// v3.1.1 P0: declared here (before app-tools.js and app-shell.js share the
// global lexical scope) so app-shell.js never hits a TDZ on startup and the
// local-first-screen query lives next to its server query partner.
let sessionSearchQuery = "";
// v3.0 R17-B7: the text in the box while its server answer is still in flight.
// `renderSessions` narrows the rows ALREADY loaded by it, so the first screen
// answers a keystroke in the next frame instead of after a round trip. Cleared
// when the server's answer for the same text lands.
let sessionLocalQuery = "";
var SESSION_PAGE_SIZE = 30;
// The server refuses to serialise more than this in one answer; keeping the
// refresh request inside the cap is what keeps "page 1 of N loaded rows" honest.
var SESSION_PAGE_SIZE_MAX = 200;
var SESSION_FLAT_KEY = "__flat__";
var sessionPaging = {
  mode: "unknown",   // "unknown" | "paged" | "legacy"
  token: 0,          // stale-answer guard, bumped by every view switch
  view: "",          // kind + search + folder set these cursors belong to
  cursors: {}        // "folder:<id>" | "__flat__" -> cursor
};

// What the cursors describe. A change to ANY part restarts paging at page 1,
// which is how switching folder (or kind, or query) resets the paging.
function sessionViewKey() {
  var folders = kindFilter === "close"
    ? ""
    : foldersCache.map(function (f) { return f.id; }).join(",");
  return kindFilter + "|" + (sessionSearchQuery || "") + "|" + folders;
}

function sessionPagedMode() { return sessionPaging.mode !== "legacy"; }

function resetSessionPaging() {
  sessionPaging.cursors = {};
  sessionPaging.view = "";
  sessionPaging.token++;
  // The rows on screen belong to the view that just went away; dropping them
  // lets loadSessions paint the skeleton instead of flashing the old kind.
  sessionsCache = [];
}

function sessionCursor(key, folderId) {
  var c = sessionPaging.cursors[key];
  if (!c) {
    c = {
      key: key, folderId: folderId || "",
      pages: 0, rows: [], total: -1,
      done: false, loading: false, error: false
    };
    sessionPaging.cursors[key] = c;
  }
  return c;
}

// Folders page INDEPENDENTLY: each one owns its cursor, so scrolling folder A
// never consumes folder B and switching folders resumes that folder's own page
// instead of inheriting another folder's offset. The Close list is one flat
// stream because folders are an ordinary-conversation concept only.
function sessionPageTargets() {
  if (kindFilter === "close") return [{ key: SESSION_FLAT_KEY, folderId: "" }];
  var targets = foldersCache.map(function (f) {
    return { key: "folder:" + f.id, folderId: f.id };
  });
  if (!targets.length) targets.push({ key: "folder:default", folderId: "default" });
  return targets;
}

function sessionPageUrl(folderId, page, pageSize) {
  var q = "/api/sessions?page=" + page + "&page_size=" + pageSize + "&sort=pinned";
  q += "&kind=" + (kindFilter === "close" ? "close" : "chat");
  if (folderId) q += "&folder_id=" + encodeURIComponent(folderId);
  // Server-side search: the query runs in SQLite, never over a full client table.
  if (sessionSearchQuery) q += "&search=" + encodeURIComponent(sessionSearchQuery);
  return apiUrl(q);
}

// One answer, normalised. `legacy` is the whole point of the fallback: an older
// server answers an ARRAY, and an array already contains everything.
function fetchSessionPage(folderId, page, pageSize) {
  return fetch(sessionPageUrl(folderId, page, pageSize))
    .then(function (r) { return r.json(); })
    .then(function (d) {
      if (Array.isArray(d)) return { legacy: true, rows: d, total: d.length };
      if (d && Array.isArray(d.sessions)) {
        return {
          legacy: false,
          rows: d.sessions,
          total: (typeof d.total === "number" && d.total >= 0) ? d.total : d.sessions.length
        };
      }
      throw new Error((d && (d.error || d.message)) || "bad sessions response");
    });
}

// Append, never duplicate: a page boundary can shift between two requests (a
// conversation got a new message), and a row may also be re-fetched as the tail
// of a refresh. Merging by id makes both harmless.
function mergeSessionRows(target, rows) {
  var known = {};
  target.forEach(function (s) { if (s && s.id) known[s.id] = true; });
  var added = 0;
  (rows || []).forEach(function (s) {
    if (!s || !s.id || known[s.id]) return;
    known[s.id] = true;
    target.push(s);
    added++;
  });
  return added;
}

function rebuildSessionsCache() {
  var out = [];
  // Cursor insertion order IS folder order, so pinned-first (the server order)
  // survives the merge and a pinned conversation stays at the top of its folder.
  Object.keys(sessionPaging.cursors).forEach(function (k) {
    var c = sessionPaging.cursors[k];
    if (c && c.rows) mergeSessionRows(out, c.rows);
  });
  sessionsCache = out;
}

// v4.0.0: sessionLocalQuery is declared once, next to sessionSearchQuery above
// (a second top-level `let` in this classic script is a SyntaxError).
function afterSessionLoad() {
  // v3.0 R17-B7: the settled rows belong to sessionSearchQuery. Drop the local
  // first-screen filter only when the box has not moved on; if the user typed
  // more while this answer was in flight, keep narrowing the (superset) rows.
  if (sessionLocalQuery === sessionSearchQuery) sessionLocalQuery = "";
  var cur = currentSessionId ? findSession(currentSessionId) : null;
  if (cur) {
    var want = (cur.kind === "close" || cur.kind === "close_task") ? "close" : "chat";
    if (want !== kindFilter) {
      // The open conversation lives under the other tab; load that tab instead
      // of leaving the list showing a kind this client did not ask the server for.
      setKindFilter(want);
      return;
    }
    chatTitleEl.textContent = cur.title;
  }
  renderSessions(sessionsCache);
}

// Reload the pages already on screen: page 1 of `pages * 30` rows, so a refresh
// (a pin, a rename, a running-state poll) never collapses the list back to 30.
function refreshSessionCursor(key, folderId, token) {
  var c = sessionCursor(key, folderId);
  var size = c.pages > 0
    ? Math.min(SESSION_PAGE_SIZE_MAX, c.pages * SESSION_PAGE_SIZE)
    : SESSION_PAGE_SIZE;
  c.loading = true;
  c.error = false;
  return fetchSessionPage(folderId, 1, size).then(function (res) {
    c.loading = false;
    if (sessionPaging.mode === "unknown") {
      sessionPaging.mode = res.legacy ? "legacy" : "paged";
    }
    if (res.legacy || token !== sessionPaging.token) return res;
    c.rows = res.rows;
    // Pages are whole 30-row windows. floor() may leave a short tail that the
    // next request re-reads; mergeSessionRows drops the overlap.
    c.pages = Math.max(1, Math.floor(res.rows.length / SESSION_PAGE_SIZE));
    c.total = res.total;
    c.done = res.total >= 0 ? (res.rows.length >= res.total) : (res.rows.length < size);
    return res;
  }).catch(function (err) {
    c.loading = false;
    c.error = true;
    softFail("loadSessions.page", err);
    return null;
  });
}
function loadSessionsLegacy(token) {
  return fetch(apiUrl("/api/sessions"))
    .then(function (r) { return r.json(); })
    .then(function (d) {
      if (token !== sessionPaging.token) return;
      sessionsCache = Array.isArray(d) ? d : ((d && d.sessions) || []);
      afterSessionLoad();
    })
    .catch(function (err) { softFail("loadSessions.legacy", err); });
}
function loadSessions(opts) {
  opts = opts || {};
  var token = ++sessionPaging.token;
  if (sessionPaging.mode === "legacy") return loadSessionsLegacy(token);
  if (!sessionsCache.length) showSessionSkeleton();
  var ready = (kindFilter === "close" || foldersCache.length)
    ? Promise.resolve()
    : loadFolders().catch(function (e) { softFail("loadSessions.folders", e); });
  return ready.then(function () {
    if (token !== sessionPaging.token) return null;
    // The folder set is part of the view key, so it is read AFTER the folders
    // arrive — otherwise the first load would immediately invalidate itself.
    var view = sessionViewKey();
    if (opts.reset || view !== sessionPaging.view) {
      sessionPaging.cursors = {};
      sessionPaging.view = view;
    }
    var targets = sessionPageTargets();
    return Promise.all(targets.map(function (t) {
      return refreshSessionCursor(t.key, t.folderId, token);
    }));
  }).then(function (results) {
    if (!results || token !== sessionPaging.token) return;
    var legacy = results.filter(function (r) { return r && r.legacy; });
    if (legacy.length) {
      // One pre-2.2 answer IS the whole list — never concatenate it per folder.
      sessionPaging.mode = "legacy";
      sessionsCache = legacy[0].rows || [];
      afterSessionLoad();
      return;
    }
    rebuildSessionsCache();
    afterSessionLoad();
  }).catch(function (err) {
    // v3.0.6 (I-63): a failed first load left the skeleton on screen forever,
    // indistinguishable from "still loading" and with no retry.
    softFail("loadSessions", err);
    showSessionLoadFailed(err);
  });
}
/// Replace the skeleton with an honest empty state that can be retried.
function showSessionLoadFailed(err) {
  if (!sessionListEl) return;
  sessionPaging.mode = "unknown";
  sessionListEl.innerHTML = "";
  var box = document.createElement("div");
  box.className = "empty-state";
  var text = document.createElement("span");
  text.textContent = t("session.loadFailed", "Could not load the conversation list");
  var retry = document.createElement("button");
  retry.type = "button";
  retry.className = "btn-ghost sm";
  retry.textContent = t("common.retry", "Retry");
  retry.addEventListener("click", function () {
    retry.disabled = true;
    loadSessions({ reset: true });
  });
  box.appendChild(text);
  box.appendChild(retry);
  sessionListEl.appendChild(box);
  if (err) softFail("loadSessions.shown", err);
}
// The next page for ONE folder (or for the flat Close list).
function loadMoreSessions(key) {
  if (sessionPaging.mode !== "paged") return;
  var c = sessionPaging.cursors[key];
  if (!c || c.loading || c.done) return;
  var token = sessionPaging.token;
  var page = c.pages + 1;
  c.loading = true;
  c.error = false;
  // The quiet line at the bottom while the page flies; no layout jump, because
  // the row is replaced by the rows it fetched.
  renderSessions(sessionsCache);
  fetchSessionPage(c.folderId, page, SESSION_PAGE_SIZE).then(function (res) {
    c.loading = false;
    if (token !== sessionPaging.token) return;
    if (res.legacy) {
      // The server under us changed shape; fall back for good.
      sessionPaging.mode = "legacy";
      loadSessions({ reset: true });
      return;
    }
    mergeSessionRows(c.rows, res.rows);
    c.pages = page;
    c.total = res.total;
    c.done = (res.rows.length === 0) || (c.total >= 0 && c.rows.length >= c.total);
    rebuildSessionsCache();
    renderSessions(sessionsCache);
  }).catch(function (err) {
    c.loading = false;
    c.error = true;
    softFail("loadSessions.more", err);
    renderSessions(sessionsCache);
  });
}
// First paint: a few quiet row placeholders instead of a flash of "no
// conversations" while the first page is in flight.
function showSessionSkeleton() {
  if (!sessionListEl) return;
  sessionListEl.innerHTML = "";
  for (var i = 0; i < 5; i++) {
    var row = document.createElement("div");
    row.className = "row-skeleton";
    row.setAttribute("aria-hidden", "true");
    var dot = document.createElement("span");
    dot.className = "sk-dot";
    var bar = document.createElement("span");
    bar.className = "sk-bar";
    row.appendChild(dot);
    row.appendChild(bar);
    sessionListEl.appendChild(row);
  }
  if (sessionEmptyEl) sessionEmptyEl.classList.add("hidden");
}
function pageHintNode(text, cls) {
  var el = document.createElement("div");
  el.className = "page-hint" + (cls ? " " + cls : "");
  el.textContent = text || "";
  return el;
}
function pageRetryNode(key) {
  var wrap = pageHintNode("", "page-fail");
  var text = document.createElement("span");
  text.textContent = t("page.error");
  wrap.appendChild(text);
  var btn = document.createElement("button");
  btn.type = "button";
  btn.className = "btn-ghost sm page-retry";
  btn.textContent = t("page.retry");
  btn.addEventListener("click", function () { loadMoreSessions(key); });
  wrap.appendChild(btn);
  return wrap;
}
function pageSentinelNode(key) {
  var el = document.createElement("div");
  el.className = "page-sentinel";
  el.setAttribute("data-page-key", key);
  el.setAttribute("aria-hidden", "true");
  return el;
}
// What sits under one folder's (or the flat list's) last row: a sentinel to
// scroll into, the loading line, a retry after a failure, or nothing at all once
// that stream is exhausted.
function sessionPageFooter(key) {
  if (!sessionPagedMode()) return null;
  var c = sessionPaging.cursors[key];
  if (!c) return null;
  if (c.error) return pageRetryNode(key);
  if (c.loading) return pageHintNode(t("page.loading"), "page-loading");
  if (c.done) return null;
  return pageSentinelNode(key);
}
function allSessionCursorsDone() {
  var keys = Object.keys(sessionPaging.cursors);
  if (!keys.length) return false;
  for (var i = 0; i < keys.length; i++) {
    if (!sessionPaging.cursors[keys[i]].done) return false;
  }
  return true;
}
var sessionPageObserver = null;
function observeSessionSentinels() {
  if (sessionPageObserver) sessionPageObserver.disconnect();
  if (typeof IntersectionObserver !== "function" || !sessionListEl) return;
  var nodes = sessionListEl.querySelectorAll("[data-page-key]");
  if (!nodes.length) return;
  if (!sessionPageObserver) {
    sessionPageObserver = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (!entry.isIntersecting) return;
        var key = entry.target.getAttribute("data-page-key");
        if (key) loadMoreSessions(key);
      });
    }, { root: sessionListEl, rootMargin: "180px 0px" });
  }
  Array.prototype.forEach.call(nodes, function (n) { sessionPageObserver.observe(n); });
}
// A webview without IntersectionObserver keeps infinite scroll: the same rule at
// the bottom edge. Both paths are no-ops while a page is already in flight.
(function () {
  if (!sessionListEl || !sessionListEl.addEventListener) return;
  sessionListEl.addEventListener("scroll", function () {
    if (sessionPaging.mode !== "paged") return;
    if (sessionListEl.scrollTop + sessionListEl.clientHeight < sessionListEl.scrollHeight - 200) return;
    Object.keys(sessionPaging.cursors).forEach(function (k) {
      var c = sessionPaging.cursors[k];
      if (c && !c.done && !c.loading && !c.error) loadMoreSessions(k);
    });
  }, { passive: true });
})();
function findSession(id) {
  let found = null;
  sessionsCache.forEach(function (s) { if (s.id === id) found = s; });
  return found;
}
// G3: poll running sessions; existing rows patch in place (app-sessions.js).
function pollRunningSessions() {
  // F4-R: transient poll failures stay quiet; persistent visible ones report.
  return fetch(apiUrl("/api/sessions/running"), { quiet: true }).then(function (r) { return r.json(); }).then(function (d) {
    if (typeof pollFetchOk === "function") pollFetchOk("pollRunningSessions");
    const next = (d && d.running) ? d.running : [];
    if (next.join(",") !== runningSessions.join(",")) {
      runningSessions = next;
      if (!applyRunningSessionRows(next)) {
        loadSessions().catch(function (e) { softFail("pollRunningSessions", e); });
      }
    }
  }).catch(function (e) { if (typeof pollFetchFailed === "function") pollFetchFailed("pollRunningSessions", e); else softFail("pollRunningSessions", e); });
}
// v3.0 R14-F (D-07): the one-call archive the CLI already had.
function archiveSession(session) {
  if (!session || !session.id) return;
  return fetch(apiUrl("/api/sessions/" + encodeURIComponent(session.id) + "/archive"), { method: "POST" })
    .then(function (r) { return r.json().catch(function () { return {}; }); })
    .then(function (d) {
      if (d && d.ok === false) { softFail("archiveSession", d); return; }
      if (session.id === currentSessionId && typeof newSession === "function") newSession();
      loadSessions({ reset: true }).catch(function (e) { softFail("archiveSession.reload", e); });
    })
    .catch(function (e) { softFail("archiveSession", e); });
}
function cancelSession(id) {
  return fetch(apiUrl("/api/sessions/" + encodeURIComponent(id) + "/cancel"), { method: "POST" })
    .catch(function (e) { softFail("cancelSession", e); });
}

// v1.5.0: the list is split by conversation KIND, not by runtime:
//   chat      -> "Close Agent" (ordinary conversations)
//   close     -> the persistent Close orchestrator
//   close_task-> one worker dispatched from Close (shown under Close, indented)
// The old scope split was removed; this is a real, working filter.
let kindFilter = "chat";
try {
  if (localStorage.getItem("sidebar-kind") === "close") kindFilter = "close";
} catch (e) {}
function setKindFilter(kind, opts) {
  var nextKind = kind === "close" ? "close" : "chat";
  var changed = nextKind !== kindFilter;
  kindFilter = nextKind;
  document.querySelectorAll(".kind-tab").forEach(function (b) {
    const on = b.dataset.kind === kindFilter;
    b.classList.toggle("active", on);
    b.setAttribute("aria-selected", on ? "true" : "false");
  });
  // v1.7.0: folders belong to ordinary conversations only, so the "new folder"
  // action is not offered while the Close list is showing.
  const folderBtn = document.getElementById("new-folder-btn");
  if (folderBtn) folderBtn.classList.toggle("hidden", kindFilter === "close");
  try { localStorage.setItem("sidebar-kind", kindFilter); } catch (e2) {}
  if (opts && opts.silent) return;
  // v2.2.0: the server filters by kind, so a real tab switch starts a new paged
  // view at page 1; re-rendering the old cache would show the wrong kind.
  if (sessionPaging.mode === "legacy") { renderSessions(sessionsCache); return; }
  if (changed) { resetSessionPaging(); loadSessions({ reset: true }); return; }
  renderSessions(sessionsCache);
}
// Category filter state (canonical keys; labels are language-dependent).
document.addEventListener("click", function () {
  document.querySelectorAll("#session-list .row-item.menu-open").forEach(function (r) {
    r.classList.remove("menu-open");
  });
});
document.querySelectorAll(".kind-tab").forEach(function (b) {
  b.addEventListener("click", function () { setKindFilter(b.dataset.kind); });
});
let currentCategoryFilter = "all";
// Map a stored category label (Chinese from the backend, or English) to a
// stable key so language switching never breaks filtering.
function closeRowMenu() {
  const menu = document.getElementById("row-menu");
  if (!menu) return;
  if (rowMenuTrigger && rowMenuTrigger.setAttribute) {
    rowMenuTrigger.setAttribute("aria-expanded", "false");
  }
  rowMenuTrigger = null;
  menu.classList.add("hidden");
  menu.innerHTML = "";
}
// One listener on the shared menu (its items are rebuilt on every open):
// Arrow keys move, Tab cycles inside the panel instead of escaping to the
// page behind it, Esc closes and returns focus to the trigger.
function wireRowMenuKeys(menu) {
  if (!menu || menu.dataset.keysWired === "1") return;
  menu.dataset.keysWired = "1";
  menu.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    const items = Array.prototype.slice.call(menu.querySelectorAll(".row-menu-item"));
    if (!items.length) return;
    let idx = items.indexOf(document.activeElement);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      const step = e.key === "ArrowDown" ? 1 : -1;
      const from = idx < 0 ? (step > 0 ? -1 : 0) : idx;
      items[(from + step + items.length) % items.length].focus();
      return;
    }
    if (e.key === "Tab") {
      e.preventDefault();
      const from = idx < 0 ? 0 : idx + (e.shiftKey ? -1 : 1);
      items[(from + items.length) % items.length].focus();
      return;
    }
    if (e.key === "Escape" || e.key === "Esc") {
      e.preventDefault();
      const back = rowMenuTrigger;
      closeRowMenu();
      if (back && back.focus) back.focus();
    }
  });
}
function focusFirstMenuItem(menu) {
  const first = menu.querySelector(".row-menu-item");
  if (first && first.focus) first.focus();
}
function openRowMenu(anchor, session, isRunning) {
  const menu = document.getElementById("row-menu");
  if (!menu) return;
  menu.innerHTML = "";
  // v1.6.1: plain divs, not <button>s. In WKWebView a <button> restyled to
  // display:block with a fixed height painted an empty white box: the three
  // items were in the DOM at full size but none of their labels was drawn.
  // A role="menuitem" div has no native button rendering path to fight with.
  const add = function (label, cls, fn, title) {
    const b = document.createElement("div");
    b.className = "row-menu-item " + cls;
    b.setAttribute("role", "menuitem");
    b.tabIndex = 0;
    b.textContent = label;
    if (title) b.title = title;
    const run = function (e) {
      e.stopPropagation();
      closeRowMenu();
      fn();
    };
    b.addEventListener("click", run);
    b.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      if (e.key === "Enter" || e.key === " " || e.key === "Spacebar") {
        e.preventDefault();
        run(e);
      }
    });
    menu.appendChild(b);
  };
  // v1.6.1: the items must not reuse .session-pin / .session-rename /
  // .session-del. Those are the row's hover-only actions and carry a global
  // `opacity: 0` that is only lifted by `.row-item:hover`. The menu lives on
  // <body>, so it never matches that selector: the panel painted and every
  // label stayed fully transparent. That was the blank white board.
  if (isRunning) add(t("btn.stop"), "rm-stop", function () { cancelSession(session.id); }, t("session.stopOnly"));
  add(session.pinned ? t("session.unpin") : t("session.pin"), "rm-pin", function () { togglePinSession(session); });
  add(t("session.rename"), "rm-rename", function () { renameSession(session); });
  // v1.7.0: folders only apply to ordinary conversations.
  if (!session.kind || session.kind === "chat") {
    add(t("folder.move"), "rm-move", function () { openFolderPicker(anchor, session); });
  }
  // v3.0 R14-F (D-07): archive existed in the backend and the CLI but had no
  // GUI entry, so the parity table described a menu item that was not there.
  add(t("session.archive"), "rm-archive", function () { archiveSession(session); }, t("session.archive.title"));
  // v4.0.0 QA (F5): export this conversation (same payload as `close export`).
  add(t("session.export.json"), "rm-export-json", function () { exportSession(session.id, "json"); }, t("session.export.title"));
  add(t("session.export.md"), "rm-export-md", function () { exportSession(session.id, "md"); }, t("session.export.title"));
  add(t("session.delete"), "rm-del", function () { openDeleteModal(session); });
  menu.classList.remove("hidden");
  rowMenuTrigger = anchor;
  if (anchor && anchor.setAttribute) anchor.setAttribute("aria-expanded", "true");
  wireRowMenuKeys(menu);
  placeRowMenu(menu, anchor);
  focusFirstMenuItem(menu);
}
// v1.6.1 geometry: the trigger sits at the sidebar's right edge, so a
// left-aligned menu would put its text under the drawer.
function placeRowMenu(menu, anchor) {
  const r = anchor.getBoundingClientRect();
  const w = menu.offsetWidth;
  const h = menu.offsetHeight;
  let left = r.right + 6;
  if (left + w > window.innerWidth - 8) left = Math.max(8, r.right - w);
  let top = r.bottom + 4;
  if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 4);
  menu.style.left = left + "px";
  menu.style.top = top + "px";
}
// v1.7.0: "move to folder". The menu is REPLACED by the folder list in place,
// and the folder the conversation is already in carries a check.
function openFolderPicker(anchor, session) {
  const menu = document.getElementById("row-menu");
  if (!menu) return;
  const current = (session && session.folder_id) || "default";
  const list = foldersCache.length ? foldersCache : [{ id: "default", name: "Default" }];
  menu.innerHTML = "";
  list.forEach(function (f) {
    const item = document.createElement("div");
    item.className = "row-menu-item rm-folder" + (f.id === current ? " is-current" : "");
    item.setAttribute("role", "menuitemradio");
    item.setAttribute("aria-checked", f.id === current ? "true" : "false");
    item.tabIndex = 0;
    item.textContent = (f.id === current ? "\u2713 " : "") + folderLabel(f);
    const pick = function (e) {
      e.stopPropagation();
      closeRowMenu();
      if (f.id !== current) moveSessionToFolder(session, f.id);
    };
    item.addEventListener("click", pick);
    item.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      if (e.key === "Enter" || e.key === " " || e.key === "Spacebar") {
        e.preventDefault();
        pick(e);
      }
    });
    menu.appendChild(item);
  });
  menu.classList.remove("hidden");
  // The picker replaces the menu in place, so it inherits the same trigger:
  // Esc hands focus back to the ⋯ button the user opened.
  rowMenuTrigger = anchor;
  if (anchor && anchor.setAttribute) anchor.setAttribute("aria-expanded", "true");
  wireRowMenuKeys(menu);
  placeRowMenu(menu, anchor);
  focusFirstMenuItem(menu);
}
document.addEventListener("click", function (e) {
  const menu = document.getElementById("row-menu");
  if (!menu || menu.classList.contains("hidden")) return;
  if (!menu.contains(e.target)) closeRowMenu();
});
window.addEventListener("resize", closeRowMenu);
document.addEventListener("scroll", closeRowMenu, true);
// v1.6.1: Esc closes the row menu like any other popover.
document.addEventListener("keydown", function (e) {
  if (typeof isImeEvent === "function" && isImeEvent(e)) return;
  if (e.key === "Escape" || e.key === "Esc") closeRowMenu();
});
// v2.0: one quiet shape for every "nothing here yet" moment — a small glyph
// from the existing .ic set, one sentence, and (only where it helps) one
// action. No new image asset is involved.
var EMPTY_GLYPH = {
  chat: '<path d="M21 11.5a8.4 8.4 0 0 1-9 8.4 9.9 9.9 0 0 1-4-.9L3 21l1.9-4.9A8.4 8.4 0 0 1 12 3.1a8.4 8.4 0 0 1 9 8.4Z"/>',
  folder: '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2Z"/>',
  list: '<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>'
};
function emptyStateNode(kind, text, actionLabel, action) {
  const box = document.createElement("div");
  box.className = "empty-state";
  const glyph = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  glyph.setAttribute("class", "ic empty-ic");
  glyph.setAttribute("viewBox", "0 0 24 24");
  glyph.setAttribute("aria-hidden", "true");
  glyph.innerHTML = EMPTY_GLYPH[kind] || EMPTY_GLYPH.list;
  box.appendChild(glyph);
  if (text) {
    const line = document.createElement("span");
    line.className = "empty-text";
    line.textContent = text;
    box.appendChild(line);
  }
  if (actionLabel && typeof action === "function") {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn-ghost sm empty-action";
    btn.textContent = actionLabel;
    btn.addEventListener("click", action);
    box.appendChild(btn);
  }
  return box;
}
function renderSessions(sessions) {
  closeRowMenu();
  // v1.0.79: the list is rebuilt wholesale, so carry the two pieces of state
  // that live in the DOM across the rebuild: which rows were ticked, and where
  // the list was scrolled to.
  var keepTicks = {};
  try {
    sessionListEl.querySelectorAll(".session-check:checked").forEach(function (b) {
      if (b.dataset && b.dataset.id) keepTicks[b.dataset.id] = true;
    });
  } catch (e) { /* first render */ }
  var keepScroll = sessionListEl.scrollTop;
  sessionListEl.innerHTML = "";
  // Filter by conversation kind first, then category, then name.
  var filtered = sessions.filter(function (s) {
    const isClose = s.kind === "close" || s.kind === "close_task";
    // v3.0.6 (I-57): a dispatched close_task IS a Close conversation; leaving it
    // out of both lists made every dispatched task invisible in the sidebar.
    if (kindFilter === "close") return isClose;
    return !isClose;
  });
  if (currentCategoryFilter !== "all") {
    filtered = filtered.filter(function (s) {
      return catKeyOf(s.category) === currentCategoryFilter;
    });
  }
  // v2.2.0: in paged mode the server already matched ?search=, so filtering the
  // settled page again in JS would only re-do the work. The one-shot legacy list
  // keeps the original client-side filter.
  //
  // v3.0 R17-B7: while the typed text has no server answer yet, the loaded rows
  // are narrowed HERE. That is what makes the first screen interactive inside
  // 100 ms without waiting for the round trip; it only ever touches rows already
  // in memory (a page or a few), never the whole 10k table.
  if (sessionLocalQuery) {
    const local = sessionLocalQuery.toLowerCase();
    filtered = filtered.filter(function (s) {
      return (s.title || "").toLowerCase().indexOf(local) !== -1;
    });
  } else if (sessionSearchQuery && !sessionPagedMode()) {
    const q = sessionSearchQuery.toLowerCase();
    filtered = filtered.filter(function (s) {
      return (s.title || "").toLowerCase().indexOf(q) !== -1;
    });
  }
  if (sessionEmptyEl) sessionEmptyEl.classList.toggle("hidden", filtered.length > 0);
  // v1.7.0: with folders, an empty chat list is explained by each folder's own
  // "no conversations" placeholder — a second empty state above them would say
  // the same thing twice. The Close list (and a no-match search) still needs it.
  // v2.2.0: a server-side search that matched nothing comes back as an EMPTY
  // page, so the hint can no longer require a non-empty cache.
  var searching = !!(sessionSearchQuery || sessionLocalQuery);
  var hintWanted = filtered.length === 0 && (kindFilter === "close" || searching);
  if (hintWanted && (sessions.length > 0 || (searching && sessionPagedMode()))) {
    // v2.0: icon + one sentence, and an action only where it actually helps —
    // an empty Close list is one click away from being useful.
    var hintText = searching
      ? t("session.noMatch")
      : (kindFilter === "close" ? t("side.close.empty") : t("session.empty"));
    var hintAction = (kindFilter === "close" && !searching) ? t("side.close.new") : "";
    // v3.1.2: an empty Close list creates a CLOSE conversation, not an ordinary chat.
    var hintRun = kindFilter === "close"
      ? function () { if (window.SidebarIA && SidebarIA.openClose) SidebarIA.openClose(true); }
      : function () { newSession(); };
    sessionListEl.appendChild(emptyStateNode(kindFilter === "close" ? "list" : "chat", hintText, hintAction, hintRun));
  }
  // v1.5.0: the list renders every conversation; no per-row shortcut hints
  // (they were a macOS-only affordance and are gone).
  renderRows(filtered, keepTicks);
  if (sessionPagedMode()) {
    // "Loaded everything" is ONE quiet line at the very bottom of the list, never
    // repeated under every folder; the per-folder sentinels live inside their
    // own group instead.
    if (sessions.length && allSessionCursorsDone()) {
      sessionListEl.appendChild(pageHintNode(t("page.allLoaded"), "page-end"));
    }
    observeSessionSentinels();
  }
  syncSessionCheckAll();
  // v1.0.79: restore what the rebuild destroyed (see the head of this function).
  if (keepScroll) sessionListEl.scrollTop = keepScroll;
  updateSessionSelectedCount();
}
// v1.7.0: rows are placed either flat (the Close list) or grouped by folder
// (ordinary conversations, which are the only kind folders apply to).
function renderRows(filtered, keepTicks) {
  if (kindFilter === "close") {
    filtered.forEach(function (s) { sessionListEl.appendChild(buildSessionRow(s, keepTicks)); });
    // The Close list is one stream, so its paging footer closes the list.
    var flatFoot = sessionPageFooter(SESSION_FLAT_KEY);
    if (flatFoot) sessionListEl.appendChild(flatFoot);
    return;
  }
  renderFolderGroups(filtered, keepTicks);
}
function buildSessionRow(s, keepTicks) {
    const item = document.createElement("div");
    item.className = "row-item";
    if (s.kind === "close_task") item.classList.add("is-close-task");
    if (s.id === currentSessionId) item.classList.add("active");
    const isRunning = runningSessions.indexOf(s.id) !== -1;
    if (isRunning) item.classList.add("running");
    const cb = document.createElement("input");
    cb.type = "checkbox";
    cb.className = "session-check";
    cb.dataset.id = s.id;
    if (keepTicks[s.id]) cb.checked = true;
    cb.addEventListener("change", updateSessionSelectedCount);
    const icon = document.createElement("svg");
    icon.className = "ic sm row-icon";
    icon.innerHTML = '<use href="#i-list"/>';
    const txt = document.createElement("div");
    txt.className = "row-text";
    // A dispatched worker's title carries the "[Close] " prefix for the model's
    // benefit; the list shows just the task name, indented under Close.
    const displayTitle = s.kind === "close_task" ? s.title.replace(/^\[Close\]\s*/, "") : s.title;
    txt.textContent = displayTitle;
    // v1.5.0: a Close conversation is visibly a different kind of chat.
    if (s.kind === "close") {
      const kindTag = document.createElement("span");
      kindTag.className = "row-kind";
      kindTag.textContent = t("close.beta");
      txt.appendChild(kindTag);
    }
    if (s.pinned) {
      const pinMark = document.createElement("span");
      pinMark.className = "session-pin-mark";
      pinMark.textContent = "\u25B2";
      pinMark.title = t("session.pinned");
      txt.appendChild(pinMark);
    }
    if (isRunning) {
      const dot = document.createElement("span");
      dot.className = "session-running-dot";
      dot.title = t("session.running");
      txt.appendChild(dot);
    }
    // P17 task 3: trailing ghost [Delete] (hover-visible).
    const del = document.createElement("button");
    del.type = "button";
    del.className = "btn-ghost sm session-del";
    del.textContent = t("session.delete");
    del.addEventListener("click", guardRepeat(function (e) {
      e.stopPropagation();
      openDeleteModal(s);
    }));
    item.appendChild(cb);
    item.appendChild(icon);
    item.appendChild(txt);
    // v1.0.115: actions live in an absolutely-positioned overlay so hovering a
    // row never reflows (and never truncates) its title.
    // v1.5.0: a compact "..." menu instead of three text buttons. The old
    // overlay covered the title, so a plain click on a row hit "Unpin" or
    // "Delete" instead of selecting the conversation — the worst bug in the
    // list. Only the 22px trigger and the Stop affordance sit on the row.
    const rowActions = document.createElement("div");
    rowActions.className = "row-actions";
    txt.title = displayTitle;
    // v1.6.2: no double-click shortcut on the title. A couple of extra clicks
    // while selecting a conversation popped the rename dialog and left the title
    // text selected (the purple highlight the user saw). Rename lives in the ⋯
    // menu, where it cannot fire by accident.
    const more = document.createElement("button");
    more.type = "button";
    more.className = "btn-ghost sm session-more";
    more.textContent = "⋯";
    more.title = t("session.more");
    more.setAttribute("aria-haspopup", "menu");
    more.setAttribute("aria-expanded", "false");
    more.addEventListener("click", function (e) {
      e.stopPropagation();
      openRowMenu(more, s, isRunning);
    });
    rowActions.appendChild(more);
    const when = sessionRelTime(s.updated_at);
    if (when) {
      const timeEl = document.createElement("span");
      timeEl.className = "row-time";
      timeEl.textContent = when;
      item.appendChild(timeEl);
    }
    item.appendChild(rowActions);
    item.addEventListener("click", function (e) {
      if (e.target && e.target.closest && e.target.closest(".row-actions")) return;
      if (e.target && e.target.classList && e.target.classList.contains("session-check")) return;
      selectSession(s.id);
    });
    return item;
}
