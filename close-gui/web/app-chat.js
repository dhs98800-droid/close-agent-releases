// --- messages ---
function createUserBubble(text, attachments) {
  const msg = document.createElement("div");
  msg.className = "msg user";
  const bubble = document.createElement("div");
  bubble.className = "bubble user";
  bubble.textContent = text;
  msg.appendChild(bubble);
  appendAttachmentChips(msg, attachments);
  messageListEl.appendChild(msg);
  // v1.2.0: the readout appears with the task, not at the end of it.
  try { turnMetricsShow(); } catch (e) { softFail("metricsShow", e); }
  lastUserBubbleEl = bubble;
  autoScroll = true; // a newly sent message always follows again
  // v1.1.3: glide, never snap. The composer collapses out of the draft height in
  // this same frame, so an instant write moved the transcript 148px in ONE frame
  // (measured) — the "it jumps up when I send" complaint.
  streamFollowKick();
  return bubble;
}

// v1.0.59: render a read-only row of attachment chips under a sent user bubble
// (used both live and when replaying history after a restart). `attachments`
// items may be File objects (.name/.type) or AttachmentRefs (.name/.mime/.kind).
function appendAttachmentChips(msgEl, attachments) {
  if (!attachments || !attachments.length) return;
  const row = document.createElement("div");
  row.className = "attach-row bubble-attach";
  attachments.forEach(function (a) {
    const chip = document.createElement("span");
    chip.className = "attach-chip";
    const isImg = ((a.mime || a.type || "").indexOf("image/") === 0) || a.kind === "image";
    const icon = document.createElement("svg");
    icon.className = "ic sm";
    icon.innerHTML = '<use href="#i-' + (isImg ? "image" : "paperclip") + '"/>';
    const label = document.createElement("span");
    label.textContent = a.name || (a.path || "").split(/[\\/]/).pop() || "file";
    chip.appendChild(icon);
    chip.appendChild(label);
    row.appendChild(chip);
  });
  msgEl.appendChild(row);
}

// P25 task 4: stamp the "queued" chip onto the last user bubble when the worker
// confirms the message was queued as a steer.
function markSteerQueued() {
  if (!lastUserBubbleEl) return;
  const chip = document.createElement("span");
  chip.className = "queued-chip";
  chip.textContent = t("chat.queued");
  lastUserBubbleEl.appendChild(chip);
}

function createAssistantBubble() {
  const msg = document.createElement("div");
  msg.className = "msg assistant";
  const bubble = document.createElement("div");
  bubble.className = "bubble assistant";
  const body = document.createElement("div");
  body.className = "md-body";
  bubble.appendChild(body);
  msg.appendChild(bubble);
  messageListEl.appendChild(msg);
  scrollToBottom();
  return bubble;
}

// ===== v1.0.133 — 200ms batched release, incremental render, smooth follow =
// The 132 typesetter batched correctly but still re-rendered the WHOLE stable
// prefix on every paragraph, moved the caret every batch, and pinned the
// viewport with scrollTop. That is what read as "stuttering". 133 keeps the
// cadence the owner asked for and removes the three jank sources:
//   * 200ms +/- 40ms tick (recomputed per tick); every delta since the last
//     tick leaves as ONE span, 150ms opacity-only fade, merged after 320ms;
//   * markdown is rendered only for the NEWLY stable block and inserted before
//     a zero-width anchor; earlier blocks are never touched; the unstable tail
//     is a span the caret sits after, so no node moves per batch;
//   * the viewport follows with a resident rAF easing toward the live bottom
//     (tau 90ms), retargeting every frame instead of restarting per tick.
var STREAM_TICK_MS = 200;
var STREAM_TICK_JITTER_MS = 40;
var STREAM_FADE_MS = 150;
var STREAM_MERGE_MS = 320;
var STREAM_FOLLOW_TAU_MS = 90;
var STREAM_FIRST_TICK_MS = 70;

function streamReducedMotion() {
  try {
    return !!(window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  } catch (e) {
    return false;
  }
}

// Fixed cadence +/- jitter, recomputed for every tick (setTimeout, not an
// interval: a long tick must not make the next one fire immediately).
function streamTickDelay() {
  var jitter = (Math.random() * 2 - 1) * STREAM_TICK_JITTER_MS;
  return Math.max(1, Math.round(STREAM_TICK_MS + jitter));
}

// End offset of the last STABLE markdown block in raw.
//
// A block is stable once a blank line closes it or its code fence closes.
// Everything after that boundary (the "tail") is still being written: a
// half-open fence, a half-written table row, a sentence without its period.
// Code fences are never stable while open — a partial pre would be parsed as
// prose and then re-parsed as code on the next frame.
function streamStablePrefix(raw) {
  var text = String(raw || "");
  if (!text) return 0;
  var offset = 0;
  var stable = 0;
  var fence = "";
  var lines = text.split("\n");
  for (var i = 0; i < lines.length; i++) {
    var line = lines[i];
    var lineEnd = offset + line.length;
    var next = Math.min(text.length, lineEnd + 1);
    var trim = line.replace(/^\s+/, "").replace(/\s+$/, "");
    // \x60 is a backtick: spelling the fence without a literal backtick keeps
    // the source inside plain-quoted code paths (tests extract functions).
    var tok = /^(\x60{3,}|~{3,})/.exec(trim);
    if (!fence) {
      if (tok) {
        fence = tok[1].slice(0, 3);
      } else if (trim === "") {
        stable = next;
      }
    } else if (tok && tok[1].slice(0, 3) === fence) {
      fence = "";
      stable = next;
    }
    offset = next;
  }
  return Math.min(stable, text.length);
}

// v1.1.6: streamScroller() retired with streamFollowStep — the scrub resolves
// the scroller itself (scrollScrollerOf).

var streamFollowRaf = 0;
var streamFollowLast = 0;

function streamFollowStop() {
  if (streamFollowRaf) { cancelAnimationFrame(streamFollowRaf); streamFollowRaf = 0; }
  // v1.1.6: the resident scrub owns the loop; stopping the follow intent must
  // also stop the scrub or the two desync.
  scrollScrubStop();
}

function streamFollowKick() {
  if (!autoScroll) { updateScrollBottomBtn(); return; }
  // v1.1.6 fix (review #9): this branch was dropped when the follower became an
  // intent. Reduced-motion users must get the instant pin they had in 1.1.5, not
  // a 90ms eased glide; scrollToBottom() falls through to the guarded pin.
  if (streamReducedMotion()) { scrollToBottom(); return; }
  // v1.1.6: the streaming follower IS the scrub now. This used to be a second
  // rAF loop writing scrollTop directly (2924: 62766 writes in one measured
  // turn, fighting springCollapseHeight and both scrollToBottom variants);
  // filing the intent keeps one writer and one easing law per frame.
  scrollScrubKick();
}

// v1.1.6: streamFollowStep has been retired. Its 0.6px "close enough" snap
// (2916) could not settle under scrollTop's 1/64px quantisation, so the loop
// never terminated; the scrub pins exactly within SCROLL_SCRUB_SETTLE_PX and
// stops. No caller references streamFollowStep any more.

// The reasoning block has its own scroll container. Follow it with the same
// easing while the user has not scrolled up inside it.
function streamFollowInner(el) {
  if (!el || el._stickBottom === false) return;
  if (!el.scrollHeight || el.scrollHeight <= el.clientHeight) return;
  if (el._streamInnerRaf) return;
  var last = 0;
  function step(now) {
    el._streamInnerRaf = 0;
    if (el._stickBottom === false) return;
    var target = el.scrollHeight - el.clientHeight;
    var gap = target - el.scrollTop;
    if (gap <= 0 || Math.abs(gap) < 0.5) { if (gap > 0) el.scrollTop = target; return; }
    var dt = last ? Math.min(64, now - last) : 16;
    last = now;
    el.scrollTop += gap * (1 - Math.exp(-dt / STREAM_FOLLOW_TAU_MS));
    el._streamInnerRaf = requestAnimationFrame(step);
  }
  el._streamInnerRaf = requestAnimationFrame(step);
}

// v1.0.133 fix: the follower belongs to the DOM MUTATION, not to the network
// event. A kick fired when a delta arrives runs before the ~200ms tick has put
// the text in the page, so it reads an unchanged scrollHeight, finds nothing to
// follow and stops — and a burst that lands entirely between two ticks never
// moved the viewport at all. Reasoning streams in exactly those bursts, which is
// why the chain of thought stopped following while the answer still did.
function streamTyperFollow(host, st) {
  if (st.kind === "reflection") streamFollowInner(host);
  streamFollowKick();
}

function streamBodyOf(host, st) {
  if (st.kind === "reflection") return host;
  return host.querySelector(".md-body") || host;
}

// The streaming DOM is three zones inside .md-body:
//   [stable markdown blocks][anchor][tail plain text][caret]
// New stable blocks are inserted BEFORE the anchor; batches append to the tail;
// the caret is already after the tail, so no per-batch node movement.
function streamEnsureDom(host, st) {
  if (st.kind === "reflection") {
    if (!st.dom) st.dom = { body: host, tail: host, anchor: null };
    return st.dom;
  }
  var body = host.querySelector(".md-body") || host;
  var tail = body.querySelector(".md-tail");
  var anchor = body.querySelector(".md-anchor");
  if (!tail || !anchor) {
    anchor = document.createElement("span");
    anchor.className = "md-anchor";
    tail = document.createElement("span");
    tail.className = "md-tail";
    body.appendChild(anchor);
    body.appendChild(tail);
    if (!host._caret) {
      var c = document.createElement("span");
      c.className = "stream-caret";
      c.setAttribute("aria-hidden", "true");
      host._caret = c;
    }
    if (host._caret) body.appendChild(host._caret);
    if (host._tokRate) body.appendChild(host._tokRate);
  }
  st.dom = { body: body, tail: tail, anchor: anchor };
  return st.dom;
}

function streamTyperState(host) {
  if (!host._typer) {
    host._typer = {
      raw: "",
      rendered: 0,   // chars of raw rendered as markdown (stable prefix)
      displayed: 0,  // chars of raw present in the DOM (stable + tail)
      timer: 0,
      kind: "assistant",
      done: false,
      dom: null,
    };
  }
  return host._typer;
}

function streamTyperAppend(host, text, kind) {
  if (!host || !text) return;
  var st = streamTyperState(host);
  if (kind) st.kind = kind;
  var first = st.raw.length === 0;
  st.raw += text;
  streamTyperSchedule(host, st, first);
}

function streamTyperSchedule(host, st, fast) {
  if (st.timer) return;
  var delay = fast ? STREAM_FIRST_TICK_MS : streamTickDelay();
  st.timer = setTimeout(function () {
    st.timer = 0;
    if (streamTyperTick(host)) streamTyperSchedule(host, st, false);
  }, delay);
}

// One refresh. Returns true when there is still undisplayed text (the caller
// re-arms); new deltas re-arm on their own, so an idle model stops the loop.
function streamTyperTick(host) {
  var st = host && host._typer;
  if (!st) return false;
  // The reasoning block collapses into a one-line "thought for Ns" label. A
  // batch queued before the collapse must not paste reasoning into that label.
  if (st.kind === "reflection" && host.dataset && host.dataset.collapsed === "1") {
    st.displayed = st.raw.length;
    return false;
  }
  var reduce = streamReducedMotion();
  // v4.2.3 (req 5): an expanded .ref-think renders its reasoning as markdown.
  // Whole-block re-render is throttled by this same tick cadence and reuses
  // the renderMarkdown sanitizer — raw model HTML is never injected. Guarded
  // by the class check so the generic typesetter contract stays untouched.
  if (st.kind === "reflection" && host.classList && host.classList.contains
      && host.classList.contains("ref-think")) {
    // v5.0: the incremental/fading thought streamer lives in activity.js; the
    // slice harnesses that do not load it fall back to the inline renderer.
    if (typeof streamThinkTick === "function") return streamThinkTick(host, st, "tick");
    var full = thinkFullText(host) || st.raw;
    st.raw = full;
    if (full.length !== st.rendered || full.length > st.displayed) {
      renderThinkMarkdown(host, full, true);
      st.rendered = full.length;
      st.displayed = full.length;
    }
    streamTyperFollow(host, st);
    return false;
  }
  if (st.kind !== "reflection") {
    var stable = Math.min(st.raw.length, streamStablePrefix(st.raw));
    if (stable > st.rendered) streamTyperRenderStable(host, st, stable, reduce);
  }
  if (st.raw.length > st.displayed) {
    streamTyperBatch(host, st, st.raw.slice(st.displayed), reduce);
  } else {
    streamTyperFollow(host, st);
  }
  return st.displayed < st.raw.length;
}

// Render ONLY the newly stable delta and insert it before the anchor. Earlier
// blocks are never re-created, so the page does not reflow above the tail.
function streamTyperRenderStable(host, st, stable, reduce) {
  var dom = streamEnsureDom(host, st);
  var delta = st.raw.slice(st.rendered, stable);
  st.rendered = stable;
  if (delta) {
    var tmp = document.createElement("div");
    try {
      tmp.innerHTML = renderMarkdown(delta);
      highlightBlocks(tmp);
      enhanceMarkdown(tmp);
      makeLongCodeCollapsible(tmp);
    } catch (e) {
      tmp.textContent = delta;
    }
    if (dom.anchor) {
      while (tmp.firstChild) dom.body.insertBefore(tmp.firstChild, dom.anchor);
    } else {
      while (tmp.firstChild) dom.body.appendChild(tmp.firstChild);
    }
  }
  if (st.displayed < stable) st.displayed = stable;
  dom.tail.textContent = st.raw.slice(stable, st.displayed);
}

function streamTyperBatch(host, st, text, reduce) {
  if (!text) return;
  var dom = streamEnsureDom(host, st);
  st.displayed += text.length;
  if (reduce) {
    dom.tail.appendChild(document.createTextNode(text));
  } else {
    var span = document.createElement("span");
    span.className = st.kind === "reflection" ? "stream-fade ref-fade" : "stream-fade";
    span.style.animationDuration = STREAM_FADE_MS + "ms";
    span.textContent = text;
    dom.tail.appendChild(span);
    // The guard keeps a stable render that replaced the tail from resurrecting
    // a merged batch into the new tail.
    setTimeout(function () {
      if (!span.parentNode) return;
      span.replaceWith(document.createTextNode(span.textContent || ""));
    }, STREAM_MERGE_MS);
  }
  streamTyperFollow(host, st);
}

// Show everything that already arrived, immediately and without animation.
// Used when a hidden window becomes visible again: a throttled timer must not
// dump the whole backlog through the fade at once.
function streamTyperDrainNow(host) {
  var st = host && host._typer;
  if (!st) return;
  if (st.timer) { clearTimeout(st.timer); st.timer = 0; }
  if (st.kind === "reflection" && host.dataset && host.dataset.collapsed === "1") {
    st.displayed = st.raw.length;
    return;
  }
  if (st.kind === "reflection" && host.classList && host.classList.contains
      && host.classList.contains("ref-think")) {
    if (typeof streamThinkTick === "function") { streamThinkTick(host, st, "drain"); return; }
    var full = thinkFullText(host) || st.raw;
    st.raw = full;
    if (full.length !== st.rendered || full.length > st.displayed) {
      renderThinkMarkdown(host, full);
    }
    st.rendered = full.length;
    st.displayed = full.length;
    streamTyperFollow(host, st);
    return;
  }
  if (st.kind !== "reflection") {
    var stable = Math.min(st.raw.length, streamStablePrefix(st.raw));
    if (stable > st.rendered) streamTyperRenderStable(host, st, stable, true);
  }
  if (st.raw.length > st.displayed) {
    streamTyperBatch(host, st, st.raw.slice(st.displayed), true);
  } else {
    streamTyperFollow(host, st);
  }
}

// Final render: assistant text becomes one complete markdown document;
// reasoning is rendered as markdown into its expanded block.
function streamTyperFlush(host, finalMarkdown) {
  var st = host && host._typer;
  if (!st) return;
  if (st.timer) { clearTimeout(st.timer); st.timer = 0; }
  if (st.kind === "reflection" && host.classList && host.classList.contains
      && host.classList.contains("ref-think")) {
    var full = thinkFullText(host) || st.raw;
    st.raw = full;
    if (!(host.dataset && host.dataset.collapsed === "1")) renderThinkMarkdown(host, full);
    st.rendered = full.length;
    st.displayed = full.length;
    st.done = true;
    return;
  }
  if (st.kind === "reflection" || !finalMarkdown) {
    if (st.raw.length > st.displayed) {
      var el = streamBodyOf(host, st);
      el.appendChild(document.createTextNode(st.raw.slice(st.displayed)));
      st.displayed = st.raw.length;
    }
    st.rendered = st.raw.length;
  } else {
    var body = host.querySelector(".md-body") || host;
    try {
      body.innerHTML = renderMarkdown(st.raw);
      highlightBlocks(body);
      enhanceMarkdown(body);
      makeLongCodeCollapsible(body);
    } catch (e) {
      body.textContent = st.raw;
    }
    st.rendered = st.raw.length;
    st.displayed = st.raw.length;
    st.dom = null;
    mountStreamCaret(host);
  }
  st.done = true;
}

// Used when the user expands a reasoning block mid-stream: the full text is
// already on screen, so the buffers must advance with it or the next tick
// would append the last batch a second time.
function streamTyperSyncDisplayed(host) {
  var st = host && host._typer;
  if (!st) return;
  if (st.timer) { clearTimeout(st.timer); st.timer = 0; }
  if (st.kind === "reflection") {
    // v4.2.3 (req 5): an expanded block renders from the full reasoning
    // buffer, so a block collapsed mid-stream skipped appends are restored.
    var full = host._fullText || (host.dataset && host.dataset.full) || "";
    if (String(full).length >= st.raw.length) st.raw = String(full);
  }
  st.rendered = st.raw.length;
  st.displayed = st.raw.length;
}

function appendAssistant(text) {
  if (!currentAssistantBubble) {
    currentAssistantBubble = createAssistantBubble();
    // v1.1.22: the answer starts — fold the trace that produced it. Wrapped:
    // a folding failure must never cost the user the message itself.
    try { foldTraceForSummary(); } catch (e) { softFail("foldTrace", e); }
  }
  const b = currentAssistantBubble;
  b._raw = (b._raw || "") + (text || "");
  // v1.0.133: buffered, not rendered here. The typesetter releases one batch
  // per ~200ms tick and appends only newly stable blocks.
  streamTyperAppend(b, text || "", "assistant");
  // P12 task 0: first real content collapses the thinking line to "thought for Ns".
  collapseThinkingLine();
  streamFollowKick();
}

// Final, clean render of the completed message (called on assistant_done) so a
// throttled intermediate frame can't be the last thing the user sees.
function appendAssistantFlush() {
  const b = currentAssistantBubble;
  if (!b) return;
  if (b._typer) {
    streamTyperFlush(b, true);
  } else {
    // Defensive path: a bubble that never went through the typesetter still
    // gets exactly one clean final render.
    const bd = b.querySelector(".md-body");
    if (bd) {
      try {
        bd.innerHTML = renderMarkdown(b._raw || "");
        highlightBlocks(bd);
        enhanceMarkdown(bd);
        makeLongCodeCollapsible(bd);
      } catch (e) {
        bd.textContent = b._raw || "";
      }
    }
    mountStreamCaret(b);
  }
  streamFollowKick();
  // v1.0.74: the re-render destroys every child of the body, including the
  // tok/s span. Re-attach and repaint it here, synchronously.
  if (typeof tokRateEnsureBubble === "function") {
    tokRateEnsureBubble(b);
    if (tokState && tokState.live) tokRatePaint();
  }
}
// ===== v1.0.68 — live stream caret =========================================
// A breathing ring that rides at the end of the streaming prose and morphs into
// a check mark when the message completes. It is appended INSIDE the last text
// block (not after the bubble), so it advances with the text instead of jumping
// to a new line. Markdown is re-rendered on every frame, which destroys it —
// hence mountStreamCaret() is called after every render, and reuses the same
// node so it never re-runs its entrance.
const INLINE_HOST_TAGS = /^(P|DIV|LI|UL|OL|BLOCKQUOTE|H[1-6]|TD|TH|DD|DT|SECTION|ARTICLE)$/;

// Deepest block element that can host the trailing caret.
function streamCaretHost(bd) {
  let host = bd;
  for (let guard = 0; guard < 64; guard++) {
    let last = null;
    for (let i = host.children.length - 1; i >= 0; i--) {
      const el = host.children[i];
      if (el.classList && el.classList.contains("stream-caret")) continue;
      last = el;
      break;
    }
    if (!last) return host;
    // Never inject inside a code block or table: the caret would be swallowed
    // by the <pre>/<table> layout. Fall back to the bubble body instead.
    if (!INLINE_HOST_TAGS.test(last.tagName)) return host;
    host = last;
  }
  return host;
}

function mountStreamCaret(bubble) {
  if (!bubble) return;
  const bd = bubble.querySelector(".md-body");
  if (!bd) return;
  let caret = bubble._caret;
  if (!caret) {
    caret = document.createElement("span");
    caret.className = "stream-caret";
    caret.setAttribute("aria-hidden", "true");
    bubble._caret = caret;
  }
  if (caret.dataset.settled === "1") return;
  const host = streamCaretHost(bd);
  if (caret.parentNode !== host) host.appendChild(caret);
}

// ===== v1.0.73: live token rate =========================================
// Providers only report exact usage at the END of a turn, so the live figure is
// estimated from the visible delta (CJK ~1 token/char, latin ~4 chars/token).
// `turn_stats` then overwrites the estimate with the real completion count, and
// v1.0.75: the figure is the MODEL'S OUTPUT SPEED for the whole turn.
//
// Two things made the old number useless on a tool-heavy turn:
//   * the numerator only counted VISIBLE text, ignoring chain-of-thought and
//     tool-call arguments, which are output tokens too;
//   * the denominator was wall-clock, so every second spent running a command
//     made the figure smaller without any token behind it — a turn that called
//     tools five times ended up reading "0.3 tok/s".
//
// Now the numerator counts every token the model emits (text + reasoning +
// tool arguments, using the provider's cumulative count once the turn
// settles), and the clock only advances while a model stream is in flight.
// Tool execution simply freezes the display at the model's real speed.
var TOK_RATE_TICK = 150;        // ms between DOM paints during streaming
var TOK_RATE_HIDE_AFTER = 6000; // ms the final figure stays readable
// v1.0.79: the window floor is no longer a cosmetic rounding. A tool-call
// payload arrives as ONE chunk carrying thousands of tokens; measured against
// a 250 ms floor that reads as ~20 000 tok/s, which is what users saw. Below
// this width the window simply cannot carry a rate, so we print nothing.
var TOK_RATE_MIN_WINDOW = 400;  // ms — below this the window is not a measurement
var TOK_RATE_MIN_TOKENS = 8;    // no figure until a few tokens have been seen
var TOK_RATE_CEIL = 800;        // tok/s — above this the WINDOW under-measures
var tokState = {
  taskId: "",     // v1.0.113: which task this figure belongs to — a model switch
                  // must never inherit the previous model's numerator/clock.
  tokens: 0,      // output tokens counted from the event stream (live estimate)
  exact: 0,       // provider-reported cumulative total for the turn (0 = none)
  genMs: 0,       // generation time of streams that have already finished
  genOpen: false, // is a model stream in flight right now?
  genT0: 0,       // when the in-flight stream started
  start: 0, last: 0, timer: 0, live: false
};
// Tool-call arguments are counted once per call id: `tool_call_started` can
// fire more than once for the same call after a retry.
var tokCountedCalls = {};
// Bubble-mounted mirrors of the figure (the one that follows the text). pruned
// on every paint so a re-rendered transcript cannot leak detached nodes.
var tokBubbleEls = [];
// v3.0.3 B-03: the ONE message bubble of this turn that may carry the live
// rate. It used to be attached to every assistant bubble, so a turn with eight
// thinking rows showed "37.4 tok/s" eight times. The figure belongs to the run,
// and the run's receipt is its top.
var tokReceiptOwner = null;

// ── v1.1.22: turn metrics + trace folding + advisor chip ─────────────────────
// The footer shows four numbers the provider actually reported. Nothing here
// estimates when an exact count exists; an absent number stays absent.
var SESSION_TOKENS_KEY = "close.session.tokens.v1";
var sessionTokenMap = {};
try { sessionTokenMap = JSON.parse(localStorage.getItem(SESSION_TOKENS_KEY) || "{}") || {}; } catch (e) { sessionTokenMap = {}; }

function fmtTokenCount(n) {
  n = Number(n) || 0;
  if (n >= 1e9) return (n / 1e9).toFixed(1).replace(/\.0$/, "") + "B";
  if (n >= 1e6) return (n / 1e6).toFixed(1).replace(/\.0$/, "") + "M";
  if (n >= 1e3) return (n / 1e3).toFixed(1).replace(/\.0$/, "") + "k";
  return String(Math.round(n));
}

function sessionTokensGet() {
  return sessionTokenMap[currentSessionId || "local"] || 0;
}

function sessionTokensAdd(n) {
  if (!(n > 0)) return;
  var key = currentSessionId || "local";
  sessionTokenMap[key] = (sessionTokenMap[key] || 0) + n;
  try { localStorage.setItem(SESSION_TOKENS_KEY, JSON.stringify(sessionTokenMap)); } catch (e) {}
}

function tmSet(id, text) {
  var el = document.getElementById(id);
  if (el) el.textContent = text || "";
}


// ── v1.2.0: advisor switcher (settings pane) ────────────────────────────────
function advisorStatusText(a) {
  if (a.warning === "same_as_worker") return t("adv.warn.same");
  if (a.warning === "same_model_as_worker") return t("adv.warn.sameModel");
  if (a.warning === "profile_missing") return t("adv.warn.missing", { p: a.profile });
  if (!a.enabled) return t("adv.status.off");
  if (!a.profile) return t("adv.status.none");
  return t("adv.status.ok", { model: a.chosen_model || a.profile, worker: a.worker_profile || "-" });
}

function loadAdvisor() {
  var sel = document.getElementById("adv-profile");
  if (!sel) return;
  fetch(apiUrl("/api/advisor")).then(function (r) { return r.json(); }).then(function (a) {
    sel.innerHTML = "";
    var none = document.createElement("option");
    none.value = "";
    none.textContent = t("adv.pick.none");
    sel.appendChild(none);
    (a.profiles || []).forEach(function (p) {
      var o = document.createElement("option");
      o.value = p.name;
      // The worker itself is listed but marked: choosing it is refused at load
      // time, so showing it as a normal choice would be a lie. v3.0.5 (B-16):
      // a DIFFERENT profile that carries the worker's MODEL is the same
      // self-review, so it is marked and disabled as well.
      var same = !!(p.is_worker || p.is_worker_model);
      o.textContent = p.name + " · " + (p.model || "-") + (same ? "  (" + t("adv.this.worker") + ")" : "");
      o.disabled = same;
      sel.appendChild(o);
    });
    sel.value = a.profile || "";
    var en = document.getElementById("adv-enabled");
    if (en) en.checked = !!a.enabled;
    var st = document.getElementById("adv-status");
    if (st) st.textContent = advisorStatusText(a);
  }).catch(function (e) { softFail("loadAdvisor", e); });
}

function saveAdvisor() {
  var sel = document.getElementById("adv-profile");
  // v1.2.1: the pane sets exactly two things — on/off and which model. The
  // review cadence is the advisor's own decision (see AdvisorPolicy); sending
  // mode/budget/interval from here would put the knob back that this release
  // removed, and the server would keep honouring a stale value from a pane that
  // no longer shows it.
  var body = {
    profile: sel ? sel.value : "",
    enabled: document.getElementById("adv-enabled").checked
  };
  var note = document.getElementById("adv-saved");
  fetch(apiUrl("/api/advisor"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body)
  }).then(function (r) { return r.json(); }).then(function (d) {
    if (!d.ok) { if (note) note.textContent = d.message || d.error || "failed"; return; }
    if (note) note.textContent = t("adv.saved");
    loadAdvisor();
  }).catch(function (e) { if (note) note.textContent = e.message; });
}

// ── v1.2.0: the metrics strip is a standing readout, not a toast ───────────
// It appears once the composer has sunk to the bottom and then stays for the
// rest of the session; numbers it does not have yet stay blank.
//
// v1.2.1: NOT while the empty screen is up. On a new conversation the composer
// sits in the middle of the window and the strip under it floated in mid-air —
// the user's complaint. The strip is a footer: it belongs to the settled
// layout, so it waits for the first send to move the composer down.
function turnMetricsShow() {
  var host = document.getElementById("turn-metrics");
  if (!host) return;
  var stage = stageEl || document.getElementById("stage");
  if (stage && stage.classList.contains("is-empty")) return;
  host.classList.remove("hidden");
}

// ── v1.3.1: the live rate ──────────────────────────────────────────────────
// The old readout only moved when a text batch arrived, so it stuttered and
// went blank while the model was writing tool-call arguments. This one is a
// standing 120 ms tick for as long as a turn is running, and the number is an
// EMA of "all output tokens / generation time" — visible text, reasoning AND
// tool-call arguments all count, because all three are model output the user
// waited for. While a tool EXECUTES the clock is closed but the last rate is
// kept, so the strip reads steady instead of flickering to empty.
var liveRate = 0;
var liveTimer = 0;

function metricsRateSample() {
  if (!tokState || !tokState.live) return;
  var ms = tokGenElapsedMs();
  var n = tokState.exact > 0 ? tokState.exact : tokState.tokens;
  if (ms < 300 || n < 4) return;
  var inst = n / (ms / 1000);
  if (!isFinite(inst) || inst <= 0 || inst > TOK_RATE_CEIL) return;
  liveRate = liveRate > 0 ? liveRate * 0.72 + inst * 0.28 : inst;
}

// v3.1.1: live paint hook restored (tokRatePaint called a removed definition).
function turnMetricsLive() {
  if (typeof updateActiveTurnHead === "function") updateActiveTurnHead();
  var host = document.getElementById("turn-metrics");
  if (!host || host.classList.contains("hidden")) return;
  if (liveRate > 0) tmSet("tm-rate", t("metrics.rate", { n: Math.round(liveRate) }));
  var base = sessionTokensGet();
  var live = tokState && tokState.live ? (tokState.exact > 0 ? 0 : tokState.tokens) : 0;
  if (base + live > 0) {
    tmSet("tm-total", t("metrics.tokens", { n: fmtTokenCount(base + live) }));
  }
}

function metricsTick() {
  metricsRateSample();
  // v3.0 R6-A: the turn receipt carries the same rate on its right edge.
  if (typeof updateActiveTurnHead === "function") updateActiveTurnHead();
  var host = document.getElementById("turn-metrics");
  if (!host || host.classList.contains("hidden")) return;
  if (liveRate > 0) tmSet("tm-rate", t("metrics.rate", { n: Math.round(liveRate) }));
  var base = sessionTokensGet();
  var live = tokState && tokState.live ? (tokState.exact > 0 ? 0 : tokState.tokens) : 0;
  if (base + live > 0) {
    tmSet("tm-total", t("metrics.tokens", { n: fmtTokenCount(base + live) }));
  }
  persistSessionMetrics();
}

function metricsTickStart() {
  if (liveTimer) return;
  liveRate = liveRate || 0;
  liveTimer = setInterval(function () {
    try { metricsTick(); } catch (e) { softFail("metricsTick", e); }
  }, 120);
}

function metricsTickStop() {
  if (liveTimer) { clearInterval(liveTimer); liveTimer = 0; }
  try { metricsTick(); } catch (e) {}
}

var SESSION_METRICS_KEY = "close.session.metrics.v1";
var sessionMetricMap = {};
try { sessionMetricMap = JSON.parse(localStorage.getItem(SESSION_METRICS_KEY) || "{}") || {}; } catch (e) { sessionMetricMap = {}; }

function persistSessionMetrics() {
  var id = currentSessionId || "";
  if (!id) return;
  var m = sessionMetricMap[id] || {};
  m.rate = Math.round(liveRate || 0);
  m.tokens = sessionTokensGet();
  if (m.tokens > 0 || m.rate > 0 || m.ttft > 0) {
    sessionMetricMap[id] = m;
    try { localStorage.setItem(SESSION_METRICS_KEY, JSON.stringify(sessionMetricMap)); } catch (e) {}
  }
}

function turnMetricsHide() {
  var host = document.getElementById("turn-metrics");
  if (host) host.classList.add("hidden");
}

// v1.3.1: one value PER CONVERSATION. An empty new chat has none, so the strip
// disappears; switching back restores that chat's last numbers.
function applySessionMetrics(id, hasMessages) {
  var host = document.getElementById("turn-metrics");
  if (!host) return;
  var m = id ? sessionMetricMap[id] : null;
  var empty = hasMessages === false || (!m && !(id && sessionTokensGet() > 0));
  if (empty) {
    tmSet("tm-ttft", ""); tmSet("tm-rate", ""); tmSet("tm-total", ""); tmSet("tm-cache", "");
    turnMetricsHide();
    return;
  }
  tmSet("tm-ttft", m && m.ttft > 0 ? t("metrics.ttft", { s: (m.ttft / 1000).toFixed(1) }) : "");
  tmSet("tm-rate", m && m.rate > 0 ? t("metrics.rate", { n: m.rate }) : "");
  var total = sessionTokensGet();
  tmSet("tm-total", total > 0 ? t("metrics.tokens", { n: fmtTokenCount(total) }) : "");
  if (m && m.prompt > 0) {
    tmSet("tm-cache", m.cache > 0 ? t("metrics.cache", { p: m.cache }) : t("metrics.cache.none"));
    var ce = document.getElementById("tm-cache");
    if (ce) ce.title = "cached " + (m.cached || 0) + " / prompt " + m.prompt;
  } else {
    tmSet("tm-cache", "");
  }
  turnMetricsShow();
}
// Paint the strip from a turn_stats event.
function turnMetricsSet(ev) {
  var host = document.getElementById("turn-metrics");
  if (!host) return;
  var prompt = Number(ev.prompt_tokens) || 0;
  var completion = Number(ev.completion_tokens) || 0;
  var gen = Number(ev.generation_ms) || 0;
  var ttft = Number(ev.ttft_ms) || 0;
  var cached = Number(ev.cache_read_tokens) || 0;
  if (prompt + completion > 0) sessionTokensAdd(prompt + completion);
  // v1.3.1: cache this conversation's numbers so switching back restores them.
  var _id = currentSessionId || "";
  if (_id) {
    var _m = sessionMetricMap[_id] || {};
    if (ttft > 0) _m.ttft = ttft;
    var _rate = gen > 0 ? completion / (gen / 1000) : 0;
    if (_rate > 0) { _m.rate = Math.round(_rate); liveRate = _rate; }
    _m.tokens = sessionTokensGet();
    if (prompt > 0) { _m.prompt = prompt; _m.cached = cached; _m.completion = completion; _m.cache = Math.min(100, Math.round((100 * cached) / prompt)); }
    sessionMetricMap[_id] = _m;
    try { localStorage.setItem(SESSION_METRICS_KEY, JSON.stringify(sessionMetricMap)); } catch (e) {}
  }
  metricsTickStop();
  tmSet("tm-ttft", ttft > 0 ? t("metrics.ttft", { s: (ttft / 1000).toFixed(1) }) : "");
  var rate = gen > 0 ? completion / (gen / 1000) : 0;
  tmSet("tm-rate", rate > 0 ? t("metrics.rate", { n: Math.round(rate) }) : "");
  tmSet("tm-total", sessionTokensGet() > 0 ? t("metrics.tokens", { n: fmtTokenCount(sessionTokensGet()) }) : "");
  if (prompt > 0 && cached > 0) {
    var pct = Math.min(100, Math.round((100 * cached) / prompt));
    tmSet("tm-cache", t("metrics.cache", { p: pct }));
  } else {
    tmSet("tm-cache", prompt > 0 ? t("metrics.cache.none") : "");
  }
  // v1.3.3: the percentage is auditable. Hovering shows the raw counters the
  // provider actually reported, so "98%" can be checked instead of trusted.
  var _ce = document.getElementById("tm-cache");
  if (_ce) _ce.title = prompt > 0 ? "cached " + cached + " / prompt " + prompt : "";
  var _te = document.getElementById("tm-total");
  if (_te) _te.title = "prompt " + prompt + " + completion " + completion;
  metricsTickStop();
  host.classList.remove("hidden");
}

// Fold everything the model did BEFORE a new answer bubble into compact rows.
// This is the reference product reading: the trace is evidence while work happens,
// and a folded receipt the moment the answer starts. It only collapses groups
// and details that are already open — it never deletes a card, so a reviewer can
// still open the exact tool call and its output.
function foldTraceForSummary() {
  if (!currentAssistantBubble) return 0;
  var msg = currentAssistantBubble.parentElement;
  if (!msg) return 0;
  // v5.0: a block the reader explicitly expanded owns its own fold state.
  var scope = typeof turnScopeOf === "function" ? turnScopeOf(msg) : null;
  var turnHead = scope && scope.nextElementSibling && scope.nextElementSibling.classList &&
    scope.nextElementSibling.classList.contains("turn-head") ? scope.nextElementSibling : null;
  if (turnHead && turnHead.dataset && (turnHead.dataset.userChoice === "open" || turnHead.dataset.fold === "expanded")) return 0;
  var node = msg.previousElementSibling;
  var folded = 0;
  while (node) {
    if (node.classList && node.classList.contains("msg") && node.classList.contains("user")) break;
    if (node.classList && node.classList.contains("tool-group-body")) {
      var head = node.previousElementSibling;
      // v1.7.0: fold ONCE per group. Once the answer has folded it, expanding
      // it again is a user decision and a later answer in the same turn must
      // not undo it.
      if (head && head.classList.contains("tool-group-head") && !head.classList.contains("collapsed") &&
          head.dataset.autoFolded !== "1") {
        setGroupCollapsed(head, node, true);
        // Mark the chapter closed: cards that arrive AFTER this point must not
        // land inside a collapsed body (they would be invisible until the user
        // expanded old history). groupToolCard opens a new group instead.
        node.dataset.folded = "1";
        head.dataset.autoFolded = "1";
        folded++;
      }
    } else if (node.classList && node.classList.contains("tool-card")) {
      var detail = node.querySelector(".tool-detail");
      var toggle = node.querySelector(".tool-toggle");
      if (detail && detail.classList.contains("open")) {
        detail.classList.remove("open");
        if (toggle) toggle.classList.remove("open");
        folded++;
      }
    }
    node = node.previousElementSibling;
  }
  return folded;
}

function tokRateNow() {
  return (window.performance && window.performance.now) ? window.performance.now() : Date.now();
}

// v1.0.101: hand-written estimator, a direct port of close-core's
// tokenizer::estimate (calibrated to ~6.5% mean error against real BPE
// counts). The old "CJK 1/char + latin chars/4" rule over-counted Chinese
// ~2x and under-counted English prose, so the live figure jumped wildly when
// the provider's exact count replaced it at turn end. Same model on both
// sides now means the live number and the final number agree.
function tokRateCount(text) {
  if (!text) return 0;
  var total = 0, i = 0, n = text.length;
  function isCjk(cp) {
    return (cp >= 0x2e80 && cp <= 0x9fff) || (cp >= 0xf900 && cp <= 0xfaff) ||
      (cp >= 0x20000 && cp <= 0x2fa1f) || (cp >= 0x3000 && cp <= 0x303f) ||
      (cp >= 0xff00 && cp <= 0xffef) || (cp >= 0xac00 && cp <= 0xd7af);
  }
  function isAlpha(c) { return (c >= 65 && c <= 90) || (c >= 97 && c <= 122); }
  function isDigit(c) { return c >= 48 && c <= 57; }
  function wordish(c) { return isAlpha(c) || isDigit(c) || c === 34; }
  while (i < n) {
    var c = text.charCodeAt(i);
    if (isAlpha(c)) {
      var len = 0, splits = 0, prevLower = (c >= 97 && c <= 122);
      while (i < n && isAlpha(text.charCodeAt(i))) {
        var cc = text.charCodeAt(i);
        var lower = (cc >= 97 && cc <= 122);
        if (prevLower && !lower) splits++;
        prevLower = lower; len++; i++;
      }
      total += 1 + Math.max(0, len - 12) * 0.12 + splits * 0.5;
      continue;
    }
    if (isDigit(c)) {
      var dlen = 0;
      while (i < n && isDigit(text.charCodeAt(i))) { dlen++; i++; }
      total += Math.ceil(dlen / 3);
      continue;
    }
    if (c === 32) {
      var slen = 0;
      while (i < n && text.charCodeAt(i) === 32) { slen++; i++; }
      total += Math.max(0, slen - 1) * 0.3;
      continue;
    }
    if (c === 10 || c === 13) { total += 0.5; i++; continue; }
    if (c === 9) { total += 0.4; i++; continue; }
    var cp = text.codePointAt(i);
    if (isCjk(cp)) { total += 0.5; i += cp > 0xffff ? 2 : 1; continue; }
    if (c < 128) {
      var prevWord = i > 0 && wordish(text.charCodeAt(i - 1));
      var nextWord = i + 1 < n && wordish(text.charCodeAt(i + 1));
      var mergeable = c === 46 || c === 44 || c === 58 || c === 59 || c === 34 || c === 39 || c === 96 || c === 95;
      total += (mergeable && (prevWord || nextWord)) ? 0.4 : 0.85;
      i++; continue;
    }
    total += cp >= 0x1f000 ? 1 : 0.5;
    i += cp > 0xffff ? 2 : 1;
  }
  return Math.max(1, Math.ceil(total));
}

// --- generation clock ---------------------------------------------------
// Open while the model is producing, closed while a tool runs. This is what
// keeps a long `cargo build` from dragging the figure towards zero.
function tokGenOpen() {
  if (tokState.genOpen) return;
  tokState.genOpen = true;
  tokState.genT0 = tokRateNow();
}

function tokGenClose() {
  if (!tokState.genOpen) return;
  tokState.genMs += tokRateNow() - tokState.genT0;
  tokState.genOpen = false;
}

function tokGenElapsedMs() {
  return tokState.genMs + (tokState.genOpen ? (tokRateNow() - tokState.genT0) : 0);
}

function tokRateTargets() {
  var out = [];
  tokBubbleEls = tokBubbleEls.filter(function (e) { return e && e.isConnected; });
  for (var i = 0; i < tokBubbleEls.length; i++) out.push(tokBubbleEls[i]);
  return out;
}

function tokRatePaint() {
  var targets = tokRateTargets();
  if (!targets.length) return;
  var ms = tokGenElapsedMs();
  var txt;
  if (tokState.exact > 0) {
    // The provider reported its own count: authoritative, so always paint.
    // The window is still a floor, but the number itself cannot be wrong.
    if (ms < TOK_RATE_MIN_WINDOW) ms = TOK_RATE_MIN_WINDOW;
    txt = (tokState.exact / (ms / 1000)).toFixed(1) + " tok/s";
  } else {
    // Live estimate from the text seen so far. Refuse to publish when the
    // window is too narrow or too few tokens have arrived: an unpainted
    // figure is honest, "20 000 tok/s" is not.
    if (tokState.tokens < TOK_RATE_MIN_TOKENS) return;
    if (ms < TOK_RATE_MIN_WINDOW) return;
    var rate = tokState.tokens / (ms / 1000);
    if (rate > TOK_RATE_CEIL) return;
    txt = rate.toFixed(1) + " tok/s";
  }
  for (var i = 0; i < targets.length; i++) targets[i].textContent = txt;
  try { turnMetricsLive(); } catch (e) { softFail("metricsLive", e); }
}

function tokRateEnsureBubble(bubble) {
  if (!bubble) return;
  // v3.0.3 B-03: exactly one rate node per turn. The first bubble of the turn
  // is the receipt; every later bubble — a thinking row, a tool narration — is
  // not a place for the same number again.
  if (!tokReceiptOwner) tokReceiptOwner = bubble;
  if (tokReceiptOwner !== bubble) {
    if (bubble._tokRate) {
      if (bubble._tokRate.parentNode) bubble._tokRate.parentNode.removeChild(bubble._tokRate);
      bubble._tokRate = null;
    }
    return;
  }
  if (!bubble._tokRate) {
    var el = document.createElement("span");
    el.className = "tok-rate tok-rate-msg live";
    el.setAttribute("aria-hidden", "true");
    bubble._tokRate = el;
    tokBubbleEls.push(el);
  }
  var caret = bubble._caret;
  var host = caret && caret.parentNode ? caret.parentNode : bubble.querySelector(".md-body");
  if (!host) return;
  if (bubble._tokRate.parentNode !== host) host.appendChild(bubble._tokRate);
  if (caret && caret.parentNode === host) {
    host.insertBefore(bubble._tokRate, caret.nextSibling);
  }
}

function tokRateStart(taskId) {
  tokRateTaskSwitch(taskId);
  if (tokState.live) return;
  if (tokState.timer) { clearTimeout(tokState.timer); tokState.timer = 0; }
  tokReceiptOwner = null;
  tokState = {
    taskId: taskId || "",
    tokens: 0, exact: 0, genMs: 0, genOpen: false, genT0: 0,
    start: tokRateNow(), last: 0, timer: 0, live: true
  };
  tokCountedCalls = {};
  liveRate = 0;
}

// v1.0.113: a new task id means a new model turn. Switching models mid-session
// used to keep the previous turn's `exact` counter and generation clock alive,
// so a 30 tok/s local model was displayed as "320 tok/s" until the first exact
// count arrived. Every entry point now resets on an id change.
function tokRateTaskSwitch(taskId) {
  if (!taskId) return;
  if (tokState.taskId && tokState.taskId !== taskId) tokRateReset();
  tokState.taskId = taskId;
}

// v1.0.79: the generation clock used to open on the FIRST counted chunk, so
// everything before it — prompt processing, time-to-first-token and the
// generation of that first lump — was invisible, and the lump was then divided
// by ~0 ms. Open the clock when the turn starts instead, so the first window
// is a real one. `tokRateStart()` is kept as the fallback for turns that never
// see a `running` status.
function tokRateTurnBegin(taskId) {
  tokRateTaskSwitch(taskId);
  if (tokState.live) return;
  if (tokState.timer) { clearTimeout(tokState.timer); tokState.timer = 0; }
  tokReceiptOwner = null;
  tokState = {
    taskId: taskId || tokState.taskId || "",
    tokens: 0, exact: 0, genMs: 0, genOpen: false, genT0: 0,
    start: tokRateNow(), last: 0, timer: 0, live: true
  };
  tokCountedCalls = {};
  tokGenOpen();
  var targets = tokRateTargets();
  for (var i = 0; i < targets.length; i++) targets[i].textContent = "";
}

// Every kind of model output funnels through here: visible text, reasoning
// deltas and tool-call payloads.
function tokRateAccount(text) {
  if (!text) return;
  if (!tokState.live) tokRateStart();
  tokGenOpen();
  var n = tokRateCount(text);
  if (n > 0) tokState.tokens += n;
  var now = tokRateNow();
  if (now - tokState.last >= TOK_RATE_TICK) {
    tokState.last = now;
    tokRatePaint();
  }
}

// A tool call is model output too: the name and the JSON arguments were
// generated token by token. Its arrival also means this request's stream has
// ended, so the clock stops here and stays stopped while the tool runs.
function tokRateAccountToolCall(id, name, args) {
  if (id) {
    if (tokCountedCalls[id]) { tokGenClose(); return; }
    tokCountedCalls[id] = true;
  }
  var payload = (name || "") + (args ? JSON.stringify(args) : "");
  tokRateAccount(payload);
  tokGenClose();
}

// Provider-reported cumulative figures for the turn. They replace the live
// estimate rather than being added to it.
function tokRateFinalize(tokens, generationMs, taskId) {
  // No live turn means this belongs to a task that already ended (or was
  // reset by a model switch). Do not repopulate a cleared counter.
  if (!tokState.live) return;
  if (taskId) {
    if (!tokState.taskId) tokState.taskId = taskId;
    else if (taskId !== tokState.taskId) return;
  }
  if (typeof tokens === "number" && isFinite(tokens) && tokens > 0) {
    tokState.exact = tokens;
  }
  if (typeof generationMs === "number" && isFinite(generationMs) && generationMs > 0) {
    tokGenClose();
    if (generationMs > tokState.genMs) tokState.genMs = generationMs;
  }
}

function tokRateFinish() {
  tokGenClose();
  if (!tokState.live) { tokRatePaint(); return; }
  tokState.live = false;
  if (tokState.timer) { clearTimeout(tokState.timer); tokState.timer = 0; }
  tokRatePaint();
  var targets = tokRateTargets();
  for (var i = 0; i < targets.length; i++) targets[i].classList.add("done");
  tokState.timer = setTimeout(function () {
    tokState.timer = 0;
    var live = tokRateTargets();
    for (var j = 0; j < live.length; j++) {
      live[j].textContent = "";
      live[j].classList.remove("done", "live");
    }
  }, TOK_RATE_HIDE_AFTER);
}

function tokRateReset() {
  // v3.0.3 B-03: a new turn gets a new receipt owner.
  tokReceiptOwner = null;
  tokState.taskId = "";
  tokState.live = false;
  tokState.tokens = 0;
  tokState.exact = 0;
  tokState.genMs = 0;
  tokState.genOpen = false;
  tokCountedCalls = {};
  if (tokState.timer) { clearTimeout(tokState.timer); tokState.timer = 0; }
  var targets = tokRateTargets();
  for (var i = 0; i < targets.length; i++) {
    targets[i].textContent = "";
    targets[i].classList.remove("live", "done");
  }
}

// Asset image hydration (assetLocalPath / assetSrcFor / startHydrateAsset /
// hydrateAssetImages + the <img data-asset-path> MutationObserver) lives in
// app-core.js (loaded first) to keep this slice inside the 4000-line budget.

// True when a tool result carries a picture, either as markdown image syntax or
// as a bare path with an image extension.
function hasImageReference(text) {
  if (!text) return false;
  var t = String(text);
  if (/!\[[^\]]*\]\([^)]*\)/.test(t)) return true;
  return /(?:~|\/)[^\s<>"'`]*?\.(?:png|jpe?g|gif|webp|bmp|avif|svg)/i.test(t);
}

function renderToolImages(host, images) {
  if (!host || !images || !images.length) return null;
  var prev = host.querySelector(".tool-shots");
  if (prev && prev.parentNode) prev.parentNode.removeChild(prev);
  var wrap = document.createElement("div");
  wrap.className = "tool-shots";
  images.forEach(function (im) {
    var src = assetSrcFor(im && im.path);
    if (!src) return;
    var fig = document.createElement("figure");
    fig.className = "tool-shot";
    var img = document.createElement("img");
    var local = assetLocalPath(im && im.path);
    if (local) {
      img.setAttribute("data-asset-path", local);
      img.__assetStarted = true;
      startHydrateAsset(img);
    } else {
      img.src = src;
    }
    img.alt = (im && im.caption) || "";
    img.loading = "lazy";
    if (im && im.width) img.style.maxWidth = "min(100%, " + im.width + "px)";
    // A path that no longer exists (temp file cleaned up) must not leave a
    // broken-image glyph in the transcript.
    img.addEventListener("error", function () {
      if (fig.parentNode) fig.parentNode.removeChild(fig);
      if (wrap.parentNode && !wrap.children.length) wrap.parentNode.removeChild(wrap);
    });
    fig.appendChild(img);
    if (im && im.caption) {
      var cap = document.createElement("figcaption");
      cap.textContent = im.caption;
      fig.appendChild(cap);
    }
    wrap.appendChild(fig);
  });
  if (!wrap.children.length) return null;
  host.appendChild(wrap);
  return wrap;
}

// v1.0.83 — an image must never fail silently.
//
// A broken <img> renders as a bare question-mark glyph with no explanation,
// which is indistinguishable from "the feature is broken". `error` does not
// bubble, but it DOES capture, so one delegated listener covers every image in
// the transcript — including ones created later while streaming.
document.addEventListener(
  "error",
  function (ev) {
    var img = ev.target;
    if (!img || img.tagName !== "IMG") return;
    var src = img.getAttribute("src") || "";
    if (src.indexOf("/api/asset") === -1) return;
    // One retry: P2-3 asset tokens are single-use and short-lived, so a
    // failure re-mints a fresh capability through the Authorization header.
    var srcPath = assetPathFromUrl(src);
    if (img.dataset.retried !== "1" && srcPath && API_TOKEN) {
      img.dataset.retried = "1";
      img.setAttribute("data-asset-path", srcPath);
      img.__assetStarted = true;
      startHydrateAsset(img);
      return;
    }
    var name = "";
    try {
      var m = /[?&]path=([^&]*)/.exec(src);
      name = decodeURIComponent(m ? m[1] : "").split("/").pop();
    } catch (e) {}
    var chip = document.createElement("span");
    chip.className = "img-missing";
    var baseLabel = "Image unavailable" + (name ? ": " + name : "");
    chip.textContent = baseLabel;
    // v1.0.93: say WHY it failed. "<img> failed" is the same event for a file
    // that was deleted, one blocked by the path policy, and one that is not a
    // decodable image — three very different problems that used to look
    // identical, which is why this class of bug kept coming back.
    try {
      fetch(src + (src.indexOf("?") === -1 ? "?" : "&") + "probe=" + Date.now())
        .then(function (r) {
          if (!chip.parentNode) return;
          var why = "";
          if (r.status === 404) {
            why = " (file not found - it may have been moved or deleted)";
          } else if (r.status === 403) {
            why = " (blocked by the path policy)";
          } else if (r.status === 401) {
            why = " (not authorised - reload the window)";
          } else if (r.status === 413) {
            why = " (file too large to display)";
          } else if (r.ok) {
            why = " (the file is not a readable image)";
          } else {
            why = " (HTTP " + r.status + ")";
          }
          if (why) chip.textContent = baseLabel + why;
        })
        .catch(function () {});
    } catch (e) {}
    // v1.0.84: the placeholder retries on click instead of being a dead end.
    // A picture that failed once (server not up yet, file still being written)
    // is usually fine a moment later.
    chip.title = t("img.loadFailed", { src: src });
    chip.setAttribute("role", "button");
    chip.setAttribute("tabindex", "0");
    var retry = function () {
      if (!chip.parentNode) return;
      var next = document.createElement("img");
      next.alt = (img.getAttribute("alt") || name || "image");
      if (srcPath) {
        next.setAttribute("data-asset-path", srcPath);
        next.__assetStarted = true;
        chip.parentNode.replaceChild(next, chip);
        startHydrateAsset(next);
      } else {
        next.src = src + (src.indexOf("?") === -1 ? "?" : "&") + "r=" + Date.now();
        chip.parentNode.replaceChild(next, chip);
      }
    };
    chip.addEventListener("click", retry);
    chip.addEventListener("keydown", function (e) {
      if (typeof isImeEvent === "function" && isImeEvent(e)) return;
      if (e.key === "Enter" || e.key === " ") { e.preventDefault(); retry(); }
    });
    if (img.parentNode) img.parentNode.replaceChild(chip, img);
    softFail("image.load", src);
  },
  true
);

function rewriteLocalImages(html) {
  if (!html || html.indexOf("<img") === -1) return html;
  // v1.0.76 rewrite. The previous version spliced `style="…"` *inside* the src
  // attribute and dropped it entirely for sources that were already URLs, so
  // `max_width` never took effect. Rewriting the src value in place and
  // appending the style attribute after the closing quote fixes both.
  // v1.0.87: accept single-quoted and unquoted src as well. marked always emits
  // double quotes, but model-authored raw HTML frequently uses `src='...'` and
  // those images were silently left pointing at a local path (broken glyph).
  var SRC_ATTR = /\bsrc\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/i;
  return html.replace(/<img\b([^>]*)>/gi, function (tag, attrs) {
    var m = SRC_ATTR.exec(attrs);
    if (!m) return tag;
    var raw = m[1] != null ? m[1] : m[2] != null ? m[2] : m[3];
    if (!raw) return tag;
    var cap = /[#&]w=(\d+)/.exec(raw);
    var url = cap ? raw.replace(/[#&]w=\d+/, "") : raw;
    var localPath = assetLocalPath(url);
    if (localPath) {
      // P2-3: local images carry data-asset-path and are hydrated with a
      // short-lived one-time asset token (no master token in any URL).
      var cleanLocal = localPath;
      try { cleanLocal = decodeURIComponent(cleanLocal); } catch (e) { /* literal % in name */ }
      var safeLocal = String(cleanLocal).replace(/"/g, "&quot;");
      var localStyle = cap ? ' style="max-width:min(100%,' + cap[1] + 'px)"' : "";
      return "<img" + attrs.replace(SRC_ATTR, 'data-asset-path="' + safeLocal + '"') + localStyle + ">";
    }
    // (Local paths returned above; remaining URLs are remote/data or an
    // already-built /api/asset URL, which never carries the master token.)
    // A quote inside a verbatim (data:/http:) URL would end the attribute early.
    var safe = String(url).replace(/"/g, "%22");
    var styleAttr = cap ? ' style="max-width:min(100%,' + cap[1] + 'px)"' : "";
    return "<img" + attrs.replace(SRC_ATTR, 'src="' + safe + '"' + styleAttr) + ">";
  });
}

// Morph the ring into a check mark, hold it long enough to be read, then let it
// dissolve. Idempotent: a second assistant_done must not restart the animation.
//
// v1.0.69 — the morph itself is pure CSS (see the .stream-caret block in
// style.css): the ring dissolves while the disc fills and the check springs
// in, so there is no snap anywhere in the sequence. The timings here only
// decide WHEN the phases start and how long the check stays readable.
function settleStreamCaret(bubble) {
  if (!bubble) return;
  const caret = bubble._caret;
  if (!caret || !caret.parentNode) return;
  if (caret.dataset.settled === "1") return;
  caret.dataset.settled = "1";
  caret.classList.add("done");
  // Hold the check long enough to actually read it, then dissolve it.
  setTimeout(function () {
    caret.classList.add("settled");
    setTimeout(function () {
      if (caret.parentNode) caret.parentNode.removeChild(caret);
    }, 340);
  }, 1100);
}

// ===== v1.0.69 — model chip status =========================================
// The model name in the composer carries the same indicator as the streaming
// text: a breathing ring while the model is generating, a check mark when the
// turn is finished. It uses the identical CSS component (.model-status), so
// the two read as one family.
// --- "the model is speaking" indicator -------------------------------------
// One CSS component (.model-status) renders two states: a breathing ring while
// the model generates, a green disc with a tick once the turn completes.
//
// Three rules are what make it read as finished rather than flickery:
//
//   1. MIN_LIVE. A turn can be shorter than the ring's own animation, so the
//      ring would appear for a few frames and morph immediately — which reads
//      as a glitch, not as feedback. The ring is therefore held for at least
//      one visible breath before the tick is allowed to start.
//   2. The breathe keyframes are restarted from 0% every turn (forced reflow
//      after the class is removed), so the ring never begins mid-cycle and
//      never visibly "jumps" to a new phase.
//   3. `.live` and `.done` each carry their own opacity/transform, so dropping
//      `.live` cannot make the tick invisible. 1.0.68 relied on `.live`
//      surviving, which coupled the two states by accident.
const MODEL_STATUS_MIN_LIVE = 620;   // ms — one visible breath
const MODEL_STATUS_HOLD_DONE = 1000; // ms the tick stays readable
const MODEL_STATUS_FADE = 300;       // ms the tick takes to dissolve

let modelStatusPhase = "idle"; // idle | live | done
let modelStatusLiveAt = 0;
let modelStatusTimers = [];
let modelStatusGen = 0; // bumps per turn; stale callbacks become no-ops

function modelStatusEl() {
  return document.getElementById("model-status");
}

function modelStatusNow() {
  return (window.performance && performance.now) ? performance.now() : Date.now();
}

function modelStatusClearTimers() {
  for (let i = 0; i < modelStatusTimers.length; i++) clearTimeout(modelStatusTimers[i]);
  modelStatusTimers = [];
}

// Run `fn` after `ms`, but only if no newer turn has started meanwhile.
function modelStatusAfter(ms, fn) {
  const gen = modelStatusGen;
  modelStatusTimers.push(setTimeout(function () {
    if (gen !== modelStatusGen) return;
    fn();
  }, ms));
}

// The model began generating (thinking or speaking): show the ring.
function modelStatusStart() {
  const el = modelStatusEl();
  if (!el) return;
  if (modelStatusPhase === "live") return;
  modelStatusGen++;
  modelStatusClearTimers();
  el.classList.remove("live", "done", "settled");
  void el.offsetWidth; // restart the breathe keyframes at 0%
  el.classList.add("live");
  modelStatusLiveAt = modelStatusNow();
  modelStatusPhase = "live";
}

// The model finished the turn: morph into the tick, hold it, then dissolve.
function modelStatusDone() {
  const el = modelStatusEl();
  if (!el) return;
  if (modelStatusPhase !== "live") return; // it never spoke — nothing to finish
  const shown = modelStatusNow() - modelStatusLiveAt;
  const wait = shown < MODEL_STATUS_MIN_LIVE ? MODEL_STATUS_MIN_LIVE - shown : 0;
  modelStatusPhase = "done";
  modelStatusAfter(wait, function () {
    el.classList.remove("live");
    el.classList.add("done");
    modelStatusAfter(MODEL_STATUS_HOLD_DONE, function () {
      el.classList.add("settled");
      modelStatusAfter(MODEL_STATUS_FADE, function () {
        el.classList.remove("live", "done", "settled");
        modelStatusPhase = "idle";
      });
    });
  });
}

// The turn ended abnormally (error / cancelled): fade the ring out instead of
// snapping it away — an abrupt removal mid-breath looks like a render bug.
function modelStatusReset() {
  const el = modelStatusEl();
  modelStatusGen++;
  modelStatusClearTimers();
  modelStatusPhase = "idle";
  if (!el) return;
  const visible = el.classList.contains("live") || el.classList.contains("done");
  el.classList.remove("live");
  if (!visible) {
    el.classList.remove("done", "settled");
    return;
  }
  el.classList.add("settled");
  const gen = modelStatusGen;
  setTimeout(function () {
    if (gen !== modelStatusGen) return;
    el.classList.remove("live", "done", "settled");
  }, MODEL_STATUS_FADE);
}

// Task estimation functions
function startTaskEstimation(input) {
  // Hide any existing estimation
  if (taskEstimationChip) taskEstimationChip.classList.add("hidden");
  if (taskEstimationTimer) {
    clearInterval(taskEstimationTimer);
    taskEstimationTimer = null;
  }
  taskEstimationSeconds = 0;
  taskEstimationActive = true;

  // Request estimation from backend
  fetch(apiUrl("/api/task/estimate"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ input: lastTaskInput || input })
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (data && data.estimated_seconds) {
      showTaskEstimation(data.estimated_seconds, data.difficulty || "medium");
    } else {
      // Fallback: estimate based on input length
      var estimated = estimateTaskTime(lastTaskInput || input);
      showTaskEstimation(estimated, "medium");
    }
  }).catch(function () {
    // Fallback on error
    var estimated = estimateTaskTime(lastTaskInput || input);
    showTaskEstimation(estimated, "medium");
  });
}

function estimateTaskTime(input) {
  // Simple heuristic based on input length and complexity keywords
  var len = input.length;
  var base = Math.max(30, Math.min(1800, len * 2)); // 30s to 30min based on input length
  // Complexity keywords
  var complex = ["\u91cd\u6784", "\u67b6\u6784", "\u67b6\u6784\u8bbe\u8ba1", "\u5168\u6808", "\u5168\u6808\u5f00\u53d1", "\u4ece\u96f6", "\u4ece\u5934", "\u5b8c\u6574", "\u5b8c\u6574\u9879\u76ee", "\u6d4b\u8bd5", "\u6d4b\u8bd5\u7528\u4f8b", "\u5355\u5143\u6d4b\u8bd5", "\u96c6\u6210\u6d4b\u8bd5", "e2e", "\u7aef\u5230\u7aef", "\u90e8\u7f72", "CI/CD", "Docker", "Kubernetes", "K8s", "\u5fae\u670d\u52a1", "\u5206\u5e03\u5f0f", "\u9ad8\u5e76\u53d1", "\u6027\u80fd\u4f18\u5316", "\u5b89\u5168\u5ba1\u8ba1", "\u4ee3\u7801\u5ba1\u67e5", "\u91cd\u6784", "\u8fc1\u79fb", "\u8fc1\u79fb\u6570\u636e", "\u6570\u636e\u8fc1\u79fb"];
  for (var i = 0; i < complex.length; i++) {
    if (input.indexOf(complex[i]) !== -1) {
      base *= 2;
      break;
    }
  }
  return Math.min(3600, Math.max(60, base)); // Cap at 1 hour, minimum 1 minute
}

function showTaskEstimation(seconds, difficulty) {
  if (!taskEstimationChip || !taskEstimationText || !taskCountdown) return;
  taskEstimationActive = true;
  taskEstimationSeconds = seconds;
  var difficultyText = "";
  if (difficulty === "easy") difficultyText = t("difficulty.easy");
  else if (difficulty === "hard") difficultyText = t("difficulty.hard");
  else difficultyText = t("difficulty.medium");
  taskEstimationText.textContent = t("task.estimation.line", { time: formatDuration(seconds), level: difficultyText });
  taskCountdown.textContent = formatCountdown(seconds);
  taskEstimationChip.classList.remove("hidden");

  if (taskEstimationTimer) clearInterval(taskEstimationTimer);
  taskEstimationTimer = setInterval(function () {
    if (!taskEstimationActive) {
      clearInterval(taskEstimationTimer);
      taskEstimationTimer = null;
      return;
    }
    taskEstimationSeconds = Math.max(0, taskEstimationSeconds - 1);
    if (taskCountdown) taskCountdown.textContent = formatCountdown(taskEstimationSeconds);
    if (taskEstimationSeconds <= 0) {
      clearInterval(taskEstimationTimer);
      taskEstimationTimer = null;
    }
  }, 1000);
}

function stopTaskEstimation() {
  taskEstimationActive = false;
  if (taskEstimationTimer) {
    clearInterval(taskEstimationTimer);
    taskEstimationTimer = null;
  }
  if (taskEstimationChip) taskEstimationChip.classList.add("hidden");
}

function formatDuration(seconds) {
  if (seconds < 60) return seconds + "s";
  var mins = Math.floor(seconds / 60);
  var secs = seconds % 60;
  if (mins < 60) return mins + "m" + (secs ? " " + secs + "s" : "");
  var hours = Math.floor(mins / 60);
  mins = mins % 60;
  return hours + "h" + (mins ? " " + mins + "m" : "");
}

function formatCountdown(seconds) {
  var s = Math.max(0, seconds);
  var mins = Math.floor(s / 60);
  var secs = s % 60;
  return String(mins).padStart(2, "0") + ":" + String(secs).padStart(2, "0");
}

function addSystemLine(text) {
  const line = document.createElement("div");
  line.className = "msg system";
  line.textContent = text;
  messageListEl.appendChild(line);
  scrollToBottom();
  return line;
}

// P13 task 7: centered italic profile-switch note.
function addProfileNote(text) {
  const line = document.createElement("div");
  line.className = "msg profile-note";
  line.textContent = text;
  messageListEl.appendChild(line);
  scrollToBottom();
  return line;
}

// P11 task 4: render a persisted tool event (from reloaded history) using the
// SAME v3 card as live rendering so restart layout is pixel-identical.
//
// v1.0.104 (the "tool UI disappears after switching back" bug): this function
// used to assume the persisted row was perfectly shaped. One unexpected value
// (a number where a string was expected, a missing tool_summary, a row written
// by an older build) threw, and because the throw escaped renderHistoryEntries
// it took EVERY remaining tool card with it — the whole run of tool UI vanished
// while the DB still held it. It now coerces everything through String(), never
// dereferences an absent summary, and reports a per-row failure instead of
// propagating it.
// v1.0.104 (audit **C-05a / F-05 / F-11 / ARCHITECTURE-IMPROVEMENTS §4**):
// ONE builder for BOTH the live card and the replayed card.
//
// The builder itself lives in `tool_card.js` (a UMD module, like
// `subagent_group.js`) so it can be unit-tested against a DOM shim with plain
// Node. This wrapper only supplies the host document and the group-reflow
// hook.
//
// 1.0.104 had two renderers that produced DIFFERENT DOM trees for the same
// conceptual object:
//
//   live   : .tool-card[data-call]  > .tool-head > … + .tool-detail (args+out)
//   replay : .tool-card[data-replay] > .tool-head > … + .tool-status-line
//
// The replayed card had no `data-call`, so no live event could ever bind to
// it, and it had no `.tool-detail`, so the transcript the user saw after
// switching back was NOT the transcript they saw before switching — no
// arguments, no output, no error text. That difference is what the user
// reported as "the tool UI disappeared".
//
// v3.0 R24: the replayed card's `.tool-status-line` block is GONE. The row is
// the record and the pane behind the chevron holds the rest, so a replayed
// call and a live call read the same.
//
// One builder, two data sources. Every card carries `data-call` when an id is
// known, so a late `tool_call_finished` binds to a replayed card just as it
// binds to a live one.
// v1.0.126: the approval card. Its data comes from the persisted tool row (or
// the live `approval_requested` event carrying the same fields). The buttons
// call POST /api/approve; NOTHING is shown as approved until the server says
// 200 — a 409 means the approval already expired and the model must ask again.
function toolStatusLabels() {
  return {
    running: t("tool.running"),
    awaiting_approval: t("approval.awaiting"),
    ok: t("tool.ok"),
    error: t("tool.error"),
    denied: t("approval.denied"),
    timed_out: t("approval.timedOut"),
    cancelled: t("approval.cancelled"),
    invalidated: t("approval.invalidated"),
  };
}

function fmtBytes(n) {
  n = Number(n) || 0;
  if (n >= 1048576) return (n / 1048576).toFixed(1) + " MB";
  if (n >= 1024) return Math.round(n / 1024) + " KB";
  return n + " B";
}

function approvalTitleFor(tool, n) {
  return CloseToolCard.approvalTitle(tool, n, t);
}

function approvalSpecFrom(a, toolName) {
  a = a || {};
  const tool = a.tool || toolName || "tool";
  const count = Number(a.preview && a.preview.affected_count) || 0;
  const bytes = Number(a.preview && a.preview.bytes) || 0;
  const targets = (a.preview && a.preview.targets) || [];
  const shown = targets.slice(0, 5).join("  ");
  const more = targets.length > 5 ? "  +" + (targets.length - 5) : "";
  // An empty directory reports dir_size = 0 entries / 0 bytes, but the path in
  // `targets` is still one affected entry. Never render "Delete ? items?" or
  // hide the preview block for that case.
  const affected = count || (targets.length ? 1 : 0);
  const kind = affected === 1 ? t("approval.one") : t("approval.many", { n: affected });
  return {
    id: a.approval_id || "",
    title: approvalTitleFor(tool, affected),
    subtitle: t("approval.subtitle", { tool: tool }),
    badge: t("approval.badge"),
    riskLabel: a.risk_class ? t("approval.risk", { cls: a.risk_class }) : "",
    previewText: affected || bytes || targets.length
      ? kind + (bytes ? " · " + fmtBytes(bytes) : "") + (shown ? " · " + shown + more : "")
      : "",
    remainingText: approvalRemaining(a.expires_at),
    expiresAt: a.expires_at || 0,
    approveText: t("approval.approve"),
    denyText: t("approval.deny"),
    submittingText: t("approval.submitting"),
    note: t("approval.note"),
    disabled: !a.approval_id || Number(a.expires_at || 0) * 1000 < Date.now(),
  };
}

function approvalRemaining(expiresAt) {
  const left = Number(expiresAt || 0) * 1000 - Date.now();
  if (!expiresAt || left <= 0) return t("approval.expired");
  const mins = Math.ceil(left / 60000);
  return t("approval.remaining", { m: mins });
}

function sendApproval(decision, approvalId, box, onDone) {
  const card = box && box.parentElement;
  const finish = function (ok, label) { if (typeof onDone === "function") onDone(ok, label); };
  if (!approvalId) {
    if (card) CloseToolCard.approvalFailed(card, t("approval.invalid"));
    finish(false, t("approval.invalid"));
    return;
  }
  fetch(apiUrl("/api/approve"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ approval_id: approvalId, decision: decision }),
  })
    .then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (j) {
        return { ok: r.ok, status: r.status, body: j };
      });
    })
    .then(function (res) {
      if (res.ok && res.body && res.body.ok) {
        if (card) {
          CloseToolCard.approvalResult(
            card,
            decision === "approve" ? t("approval.approvedRunning") : t("approval.deniedNow"),
            decision
          );
        }
        finish(true);
        return;
      }
      // I2: never show "approved" on a 409 or an error.
      if (card) CloseToolCard.approvalFailed(card, t("approval.invalid"));
      finish(false, t("approval.invalid"));
    })
    .catch(function () {
      if (card) CloseToolCard.approvalFailed(card, t("approval.network"));
      finish(false, t("approval.network"));
    });
}

function attachApprovalToCard(card, approval) {
  if (!card || !approval || !approval.id) return;
  const box = CloseToolCard.buildApproval(document, approval, {
    onDecision: function (b, id, d) {
      sendApproval(d, id, b, function (ok) {
        if (ok) { decidedApprovalIds.add(String(id)); hideApprovalFloat(id); }
      });
    },
  });
  const old = card.querySelector(".approval-card");
  const detail = card.querySelector(".tool-detail");
  if (old) old.parentNode.replaceChild(box, old);
  else card.insertBefore(box, detail);
  card.dataset.toolState = "awaiting_approval";
  card.dataset.status = "awaiting_approval";
  const sub = card.querySelector(".tool-sub");
  if (sub) {
    sub.classList.remove("running");
    sub.classList.add("waiting");
    sub.textContent = t("approval.awaiting");
  }
  // History replay can restore a still-pending approval: surface it above the
  // composer too, so the decision never depends on scrolling to the card.
  showApprovalFloat(card.getAttribute("data-call") || "", approval);
}

function handleApprovalRequested(evt) {
  let card = toolCardEl(evt.tool_call_id);
  if (!card) {
    let args = {};
    try { args = evt.args_json ? JSON.parse(evt.args_json) : {}; } catch (e) { args = {}; }
    card = renderToolCard({ tool_call_id: evt.tool_call_id, name: evt.tool || "tool", args: args });
  }
  if (!card) return;
  attachApprovalToCard(card, approvalSpecFrom(evt));
  scrollToBottomSmooth();
}

// ---------------------------------------------------------------------------
// v1.0.129: the floating approval prompt.
//
// Why: the decision used to live only inside the tool card in the transcript.
// On a long turn that card is above the viewport, so the user had to scroll to
// reach "Allow". This prompt is pinned directly ABOVE the composer, so the
// decision is always one click away without scrolling.
//
// Invariants:
//   * ONE instance. A new request REPLACES the content; it never appends, so
//     prompts cannot stack or pile up (the old prompt used to stay clickable).
//   * A decision dismisses it on success. On 409/network the surface stays and
//     says the approval is no longer valid — it must never pretend the click
//     landed.
// The in-card approval remains the historical record; both surfaces call the
// same sendApproval(), and the server decides exactly once.
// ---------------------------------------------------------------------------
let approvalFloatState = null;
// Approvals this page already decided. A history refresh can still show the
// persisted row as awaiting_approval while the tool runs; without this guard
// the prompt would pop back after a successful click.
const decidedApprovalIds = new Set();

function approvalFloatEls() {
  return {
    box: document.getElementById("approval-float"),
    title: document.getElementById("approval-float-title"),
    sub: document.getElementById("approval-float-sub"),
    preview: document.getElementById("approval-float-preview"),
    remaining: document.getElementById("approval-float-remaining"),
    note: document.getElementById("approval-float-note"),
    approve: document.getElementById("approval-float-approve"),
    deny: document.getElementById("approval-float-deny"),
    state: document.getElementById("approval-float-state"),
  };
}

/// v3.0 R13-C-2: the bar lives in FLOW inside #composer, so there is no
/// position to compute and nothing that can drift when the layout changes.
///
/// This used to be a `position: fixed` calculation from the composer's rect,
/// plus a reservation of the bar's height at the end of the transcript. Both
/// were needed because fixed positioning painted the bar over the newest
/// message — measured: the bar sat at top=375 in a 900px window while the
/// composer was at 792, on top of the approval card's own 允许这次 button, so a
/// click there did nothing. In flow the composer grows instead: the card can
/// never be under the bar, and no measurement has to be repeated on resize.
function positionApprovalFloat() {}

function setApprovalFloatBusy(busy) {
  const els = approvalFloatEls();
  if (!els.box) return;
  els.box.dataset.busy = busy ? "1" : "0";
  if (els.approve) els.approve.disabled = !!busy;
  if (els.deny) els.deny.disabled = !!busy;
}

function hideApprovalFloat(approvalId) {
  const els = approvalFloatEls();
  if (!els.box) return;
  const current = els.box.getAttribute("data-approval") || "";
  if (approvalId && current && current !== String(approvalId)) return;
  if (approvalFloatState && approvalFloatState.timer) clearInterval(approvalFloatState.timer);
  if (approvalFloatState && approvalFloatState.raf) cancelAnimationFrame(approvalFloatState.raf);
  approvalFloatState = null;
  els.box.classList.add("hidden");
  els.box.classList.remove("deciding", "invalid");
  els.box.setAttribute("data-approval", "");
  els.box.dataset.busy = "0";
  // v4.0.1: the stylesheet lifts a toast clear of the approval area while a
  // prompt is open; drop the marker the moment the prompt goes away.
  if (document.body) document.body.classList.remove("has-approval");
  if (els.state) {
    els.state.textContent = "";
    els.state.classList.add("hidden");
  }
}

function hideApprovalFloatForCall(callId) {
  if (!approvalFloatState) return;
  if (callId && String(callId) !== String(approvalFloatState.callId || "")) return;
  hideApprovalFloat(approvalFloatState.id);
}

function tickApprovalFloat() {
  const st = approvalFloatState;
  const els = approvalFloatEls();
  if (!st || !els.box || els.box.classList.contains("hidden")) return;
  const expires = Number(st.spec.expiresAt || 0);
  if (!expires) return;
  const left = expires * 1000 - Date.now();
  if (els.remaining) {
    els.remaining.textContent = left > 0
      ? t("approval.remaining", { m: Math.ceil(left / 60000) })
      : t("approval.expired");
  }
  if (left <= 0) hideApprovalFloat(st.id);
}

function showApprovalFloat(callId, spec) {
  if (!spec || !spec.id || spec.disabled) return;
  if (decidedApprovalIds.has(String(spec.id))) return;
  if (decidedApprovalIds.size > 200) decidedApprovalIds.clear();
  const els = approvalFloatEls();
  if (!els.box) return;
  if (approvalFloatState && approvalFloatState.timer) clearInterval(approvalFloatState.timer);
  approvalFloatState = { callId: callId || "", id: String(spec.id), spec: spec, timer: null, raf: null, lastH: -1 };
  els.box.setAttribute("data-approval", String(spec.id));
  els.box.dataset.busy = "0";
  els.box.classList.remove("hidden", "deciding", "invalid");
  if (document.body) document.body.classList.add("has-approval");
  if (els.title) els.title.textContent = spec.title || "";
  if (els.sub) els.sub.textContent = spec.subtitle || "";
  if (els.preview) {
    els.preview.textContent = spec.previewText || "";
    els.preview.classList.toggle("hidden", !spec.previewText);
  }
  if (els.note) els.note.textContent = spec.note || "";
  if (els.state) { els.state.textContent = ""; els.state.classList.add("hidden"); }
  if (els.approve) {
    els.approve.textContent = spec.approveText || t("approval.approve");
    els.approve.disabled = false;
  }
  if (els.deny) {
    els.deny.textContent = spec.denyText || t("approval.deny");
    els.deny.disabled = false;
  }
  if (els.remaining) els.remaining.textContent = spec.remainingText || "";
  positionApprovalFloat();
  if (spec.expiresAt) approvalFloatState.timer = setInterval(tickApprovalFloat, 1000);
}

function decideApprovalFloat(decision) {
  const st = approvalFloatState;
  const els = approvalFloatEls();
  if (!st || !els.box || els.box.dataset.busy === "1") return;
  if (els.box.classList.contains("hidden")) return;
  setApprovalFloatBusy(true);
  els.box.classList.add("deciding");
  if (els.state) {
    els.state.textContent = t("approval.submitting");
    els.state.classList.remove("hidden");
  }
  const card = toolCardEl(st.callId);
  sendApproval(decision, st.id, { parentElement: card }, function (ok, label) {
    if (ok) {
      // A decision removes the prompt. Never leave it behind to be clicked
      // twice, and never stack a second one on top.
      decidedApprovalIds.add(String(st.id));
      hideApprovalFloat(st.id);
      return;
    }
    setApprovalFloatBusy(false);
    els.box.classList.remove("deciding");
    els.box.classList.add("invalid");
    if (els.approve) els.approve.disabled = true;
    if (els.deny) els.deny.disabled = true;
    if (els.state) {
      els.state.textContent = label || t("approval.invalid");
      els.state.classList.remove("hidden");
    }
  });
}

(function wireApprovalFloat() {
  const els = approvalFloatEls();
  if (!els.box) return;
  if (els.approve) els.approve.addEventListener("click", function () { decideApprovalFloat("approve"); });
  if (els.deny) els.deny.addEventListener("click", function () { decideApprovalFloat("deny"); });
  // v3.0 R13-C-2: no resize or observer work is needed any more. The bar is laid
  // out inside #composer, so the browser keeps it above the input by itself —
  // there is no computed position left to go stale.
})();

// ===== v1.1.0 (P0-2b): apply_patch renders as a reviewable diff card =====
// The freeform apply_patch tool carries its patch as plain text in its
// arguments, but the generic card could only print that JSON: a reviewer saw
// the tool name and nothing about the change. These helpers keep the SAME
// .tool-card skeleton (head, .tool-detail, .tool-toggle, data-call) and swap
// only the argument <pre> for per-file hunks. Nothing here is persisted — a
// file block's fold state lives in its DOM node, never in localStorage.
var DIFF_PATCH_KEYS = ["patch", "diff", "input", "text", "content"];
var DIFF_PREVIEW_LINES = 40;

// Does this text look like a patch at all? Used for tools that are not named
// apply_patch but still carry one in their arguments.
// v3.0.5 (B-13): the HEADER TOLERANCE must match the parser that actually
// applies the patch (close-core/src/tools/apply_patch.rs). That parser strips a
// BOM, strips CR, skips leading blank lines, compares the Begin/End markers
// after trim, and takes the file path after the colon with `.trim()`. The
// renderer used to require ONE space after `File:`, so a patch the core
// accepted (`*** Add File:foo.txt`) produced NO file block in the review card:
// the card said nothing about a change that was about to happen.
//
// One definition, used by both the detector and the splitter below.
var DIFF_FILE_HEADER = /^\s*\*\*\*[ \t]+(Add|Update|Delete)[ \t]+File:[ \t]*(.+?)\s*$/;
var DIFF_MOVE_HEADER = /^\s*\*\*\*[ \t]+Move[ \t]+to:[ \t]*(.+?)\s*$/;
var DIFF_MARKER = /^\s*\*\*\*[ \t]+(Begin|End)[ \t]+Patch\s*$/;

function diffLooksLikePatch(text) {
  var s = String(text == null ? "" : text);
  if (!s) return false;
  // A leading BOM is a real-world artefact and the core tolerates it.
  s = s.replace(/^\uFEFF/, "");
  if (DIFF_MARKER.test(s)) return true;
  if (/^\s*\*\*\*[ \t]+(Add|Update|Delete)[ \t]+File:/m.test(s)) return true;
  if (/^diff --git /m.test(s)) return true;
  return /^--- /m.test(s) && /^\+\+\+ /m.test(s);
}

// Recover the patch text from a tool spec. args reaches this function as
// parsed JSON on the live path, as JSON text on the replay path, and as the raw
// freeform string on providers that pass one — all three must work.
function diffPatchInput(spec) {
  var name = spec && spec.name ? String(spec.name) : "";
  var args = spec ? spec.args : null;
  var isPatchTool = /(^|[^A-Za-z0-9_])apply_patch([^A-Za-z0-9_]|$)/i.test(name);
  var keys = DIFF_PATCH_KEYS;
  var text = "";
  var explicit = false;

  function fromObject(obj) {
    for (var i = 0; i < keys.length; i++) {
      var k = keys[i];
      if (Object.prototype.hasOwnProperty.call(obj, k) && typeof obj[k] === "string") {
        text = obj[k];
        explicit = true;
        return true;
      }
    }
    return false;
  }

  if (typeof args === "string") {
    var parsed = null;
    try { parsed = JSON.parse(args); } catch (e) { parsed = null; }
    if (parsed && typeof parsed === "object") {
      if (!fromObject(parsed)) { text = args; explicit = args.length > 0; }
    } else {
      text = args;
      explicit = args.length > 0;
    }
  } else if (args && typeof args === "object") {
    if (!fromObject(args)) {
      try { text = JSON.stringify(args); } catch (e2) { text = ""; }
      explicit = text.length > 2;
    }
  }

  var looks = diffLooksLikePatch(text);
  if (!isPatchTool && !looks) return { isPatch: false, text: "", explicit: false };
  return { isPatch: true, text: text, explicit: explicit, looksLikePatch: looks };
}

function diffSplitLines(text) {
  return String(text == null ? "" : text).replace(/\r\n?/g, "\n").split("\n");
}

// "a/x", "b/x", quoted paths and "path<TAB>timestamp" all collapse to x.
function diffCleanPath(raw) {
  var p = String(raw == null ? "" : raw).trim();
  p = p.replace(/\t.*$/, "");
  p = p.replace(/^"(.*)"$/, "$1");
  p = p.replace(/^[ab]\//, "");
  if (p === "/dev/null") return "";
  return p;
}

// Parse unified diffs and reference-style "*** Begin Patch" freeform in one pass.
// Counts are taken ONLY from body lines: "+++ b/x" / "--- a/x" are headers and
// must never land in the +/− totals.
function diffParsePatch(text) {
  var raw = String(text == null ? "" : text);
  var lines = diffSplitLines(raw);
  var files = [];
  var cur = null;
  var adds = 0;
  var dels = 0;
  var oldPath = "";
  var inHunk = false;
  // v3.0.5 (B-13): the same tolerance the core parser has (see
  // DIFF_FILE_HEADER above). A patch the core APPLIES must be a patch the
  // card SHOWS, otherwise the review card is silent about a real change.
  raw = raw.replace(/^\uFEFF/, "");
  var isReferencePatchStyle =
    /^\s*\*\*\*[ \t]+(Begin|End)[ \t]+Patch\s*$/m.test(raw) ||
    /^\s*\*\*\*[ \t]+(Add|Update|Delete)[ \t]+File:/m.test(raw);

  function addFile(p) {
    var f = { path: p || "(unknown)", lines: [], adds: 0, dels: 0 };
    files.push(f);
    return f;
  }
  function push(kind, line) {
    if (!cur) return;
    cur.lines.push({ kind: kind, text: line });
    if (kind === "add") { cur.adds += 1; adds += 1; }
    else if (kind === "del") { cur.dels += 1; dels += 1; }
  }

  for (var i = 0; i < lines.length; i++) {
    var line = lines[i];
    if (isReferencePatchStyle) {
      var fileMark = line.match(DIFF_FILE_HEADER);
      if (fileMark) { cur = addFile(diffCleanPath(fileMark[2])); inHunk = false; continue; }
      var moveMark = line.match(DIFF_MOVE_HEADER);
      if (moveMark) { if (cur) cur.path = diffCleanPath(moveMark[1]) || cur.path; continue; }
      if (DIFF_MARKER.test(line)) {
        inHunk = false;
        continue;
      }
      if (/^@@/.test(line)) { push("meta", line); inHunk = true; continue; }
      if (line.charAt(0) === "+") { push("add", line); inHunk = true; continue; }
      if (line.charAt(0) === "-") { push("del", line); inHunk = true; continue; }
      if (line.charAt(0) === " ") { push("ctx", line); inHunk = true; continue; }
      if (line === "") { push("ctx", " "); continue; }
      push("ctx", line);
      continue;
    }

    if (/^diff --git /.test(line)) { cur = null; inHunk = false; oldPath = ""; continue; }
    var next = i + 1 < lines.length ? lines[i + 1] : "";
    // A ---/+++ PAIR is a file header. The lookahead keeps a deleted line
    // that happens to begin with "--" from being mistaken for one on its own.
    if (line.indexOf("--- ") === 0 && next.indexOf("+++ ") === 0) {
      oldPath = diffCleanPath(line.slice(4));
      var newPath = diffCleanPath(next.slice(4));
      cur = addFile(newPath || oldPath);
      inHunk = false;
      i += 1;
      continue;
    }
    if (/^@@/.test(line)) { inHunk = true; push("meta", line); continue; }
    if (line.indexOf("\\ No newline") === 0) { push("meta", line); continue; }
    var c = line.charAt(0);
    if (c === "+") { push("add", line); inHunk = true; continue; }
    if (c === "-") { push("del", line); inHunk = true; continue; }
    if (c === " " || line === "") {
      if (inHunk) push("ctx", line === "" ? " " : line);
      continue;
    }
    // index abc..def, new file mode 100644, similarity index … and the
    // rest of the preamble stay out of the diff body.
    if (inHunk) push("ctx", line);
  }

  var kept = [];
  for (var j = 0; j < files.length; j++) {
    if (files[j].lines.length > 0) kept.push(files[j]);
  }
  var ok = kept.length > 0;
  return { ok: ok, files: kept, adds: adds, dels: dels, error: ok ? "" : (typeof t === "function" ? t("diff.unparseable") : "无法解析补丁") };
}

// Decorate an already-built tool card when the call is apply_patch (or carries
// a patch). Idempotent: a card is decorated once, so a late history refresh
// cannot stack a second diff on it.
function renderPatchDiff(card, spec) {
  function tr(k, v, fb) { return typeof t === "function" ? t(k, v) : fb; }
  if (!card || !card.dataset || card.dataset.patch === "1") return false;
  var input = diffPatchInput(spec);
  if (!input.isPatch) return false;
  // A preparing skeleton has no arguments yet: wait for the real ones instead
  // of painting "unparseable" over a call that has only just started.
  if (!input.explicit && !String(input.text || "").trim()) return false;

  var parsed = diffParsePatch(input.text);
  card.dataset.patch = "1";
  card.classList.add("tool-card-diff");

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = String(text);
    return node;
  }
  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  // Head: keep the tool name, replace the raw-args preview with the change
  // summary. Every number comes from the patch, never from prose.
  var mainEl = card.querySelector(".tool-main");
  var preview = card.querySelector(".tool-args-preview");
  if (preview && preview.parentNode) preview.parentNode.removeChild(preview);
  var sum = el("div", "tool-diff-sum");
  if (!parsed.ok) {
    sum.appendChild(el("span", "tool-diff-bad", tr("diff.bad", null, "无法解析")));
  } else {
    sum.appendChild(el("span", "tool-diff-files", tr("diff.files", { n: parsed.files.length }, parsed.files.length + " 个文件")));
    sum.appendChild(el("span", "diff-add-n", "+" + parsed.adds));
    sum.appendChild(el("span", "diff-del-n", "−" + parsed.dels));
  }
  // R24-A: the summary does NOT go under the row. The row itself says
  // "已编辑 qa-r24-patched.txt +17 -0"; a second line under it would make the
  // call two lines tall, and the details belong behind the chevron.
  var detail = card.querySelector(".tool-detail");
  if (detail) detail.appendChild(sum);
  else if (mainEl) mainEl.appendChild(sum);
  else card.appendChild(sum);
  if (!detail) return true;
  // The raw argument <pre> would only repeat the patch as escaped JSON. Hide
  // it instead of removing it: the runtime-shape helpers recreate a missing
  // .tool-args, and that would leave an empty block behind.
  var rawArgs = detail.querySelector(".tool-args");
  if (rawArgs) {
    rawArgs.textContent = "";
    rawArgs.classList.add("tool-args-hidden");
  }

  var diff = el("div", "tool-diff");

  function rowNode(row) {
    var kind = row.kind === "add" ? "add" : (row.kind === "del" ? "del" : (row.kind === "meta" ? "meta" : "ctx"));
    // textContent, ALWAYS: a patch can contain markup, and it must render as
    // text, never as nodes.
    return el("div", "tool-diff-line diff-" + kind, row.text === "" ? " " : row.text);
  }

  function fileNode(file) {
    var block = el("div", "tool-diff-file");
    var fileHead = el("button", "tool-diff-file-head");
    fileHead.type = "button";
    fileHead.setAttribute("aria-expanded", "true");
    fileHead.appendChild(el("span", "tool-diff-path", file.path));
    var stat = el("span", "tool-diff-stat");
    stat.appendChild(el("span", "diff-add-n", "+" + file.adds));
    stat.appendChild(el("span", "diff-del-n", "−" + file.dels));
    fileHead.appendChild(stat);
    var body = el("div", "tool-diff-body");
    block.appendChild(fileHead);
    block.appendChild(body);

    var all = file.lines.length <= DIFF_PREVIEW_LINES;
    function paint() {
      clear(body);
      var limit = all ? file.lines.length : DIFF_PREVIEW_LINES;
      for (var k = 0; k < limit; k++) body.appendChild(rowNode(file.lines[k]));
      if (file.lines.length > DIFF_PREVIEW_LINES) {
        var more = el("button", "tool-diff-more",
          all ? tr("diff.collapse", null, "收起")
            : tr("diff.showAll", { n: file.lines.length }, "展开全部 " + file.lines.length + " 行"));
        more.type = "button";
        more.addEventListener("click", function () { all = !all; paint(); });
        body.appendChild(more);
      }
    }
    fileHead.addEventListener("click", function () {
      var collapsed = block.classList.toggle("collapsed");
      fileHead.setAttribute("aria-expanded", collapsed ? "false" : "true");
    });
    paint();
    return block;
  }

  if (!parsed.ok) {
    diff.appendChild(el("div", "tool-diff-error", tr("diff.unparseable", null, "无法解析补丁")));
  } else {
    for (var f = 0; f < parsed.files.length; f++) diff.appendChild(fileNode(parsed.files[f]));
  }

  var out = detail.querySelector(".tool-out");
  if (out && out.parentNode === detail) detail.insertBefore(diff, out);
  else detail.appendChild(diff);

  // R24-A: a call is ONE line. The patch is NOT opened on arrival - it is
  // content of the pane, and the chevron opens it. Each file block keeps its
  // own 40-line fold, and none of that state is persisted.
  return true;
}

// ===== v2.2: the diff that lives in the tool RESULT =====
// apply_patch / edit_file / multi_edit answer with the change they just made.
// This preview only classifies a line by its FIRST character — "+", "-", or
// context — so no patch header, hunk count or provider format is parsed. A JSON
// result is unwrapped one level to reach the diff text inside it; nothing else
// is interpreted.
var DIFF_RESULT_TOOL_RE = /^(apply_patch|edit_file|multi_edit|smart_patch|smart_apply)$/;
var RESULT_DIFF_PREVIEW_LINES = 80;

function diffLiteText(raw) {
  var s = String(raw == null ? "" : raw);
  var trimmed = s.trim();
  if (!trimmed || (trimmed.charAt(0) !== "{" && trimmed.charAt(0) !== "[")) return s;
  var parsed = null;
  try { parsed = JSON.parse(trimmed); } catch (e) { return s; }
  if (typeof parsed === "string") return parsed;
  if (!parsed || typeof parsed !== "object") return s;
  var keys = ["diff", "patch", "output", "text", "content", "result"];
  for (var i = 0; i < keys.length; i++) {
    if (typeof parsed[keys[i]] === "string" && parsed[keys[i]]) return parsed[keys[i]];
  }
  return s;
}

// Returns null when the text carries no +/- line at all — a plain "replaced 3"
// result must not grow an empty preview.
function diffLiteLines(raw) {
  var lines = diffSplitLines(diffLiteText(raw));
  var added = 0;
  var removed = 0;
  for (var i = 0; i < lines.length; i++) {
    var c = lines[i].charAt(0);
    if (c === "+") added += 1;
    else if (c === "-") removed += 1;
  }
  if (!added && !removed) return null;
  return { lines: lines, added: added, removed: removed };
}

// Render into an already-built card. Idempotent: a late terminal event replaces
// the body instead of stacking a second preview under the first.
function renderResultDiff(card, spec) {
  if (!card || !card.dataset || !spec) return false;
  var name = String(spec.name || card.dataset.tool || "").toLowerCase();
  if (!DIFF_RESULT_TOOL_RE.test(name)) return false;
  // apply_patch already renders its ARGUMENT patch as a full diff card; a second
  // preview of the same change would only repeat it.
  if (card.dataset.patch === "1" || (card.classList && card.classList.contains("tool-card-diff"))) return false;
  var found = diffLiteLines(spec.result);
  if (!found) return false;
  var detail = card.querySelector(".tool-detail");
  if (!detail) return false;

  var stale = detail.querySelector(".tool-diff-lite");
  if (stale && stale.parentNode) stale.parentNode.removeChild(stale);

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = String(text);
    return node;
  }

  var box = el("div", "tool-diff-lite");
  var head = el("div", "tool-diff-lite-head", t("diff.lite.label"));
  head.appendChild(el("span", "diff-add-n", "+" + found.added));
  head.appendChild(el("span", "diff-del-n", "−" + found.removed));
  box.appendChild(head);
  var body = el("div", "tool-diff-lite-body");
  box.appendChild(body);

  var expanded = false;
  function paint() {
    while (body.firstChild) body.removeChild(body.firstChild);
    var limit = expanded ? found.lines.length : Math.min(found.lines.length, RESULT_DIFF_PREVIEW_LINES);
    for (var k = 0; k < limit; k++) {
      var line = found.lines[k];
      var c = line.charAt(0);
      var kind = c === "+" ? "diff-add" : (c === "-" ? "diff-del" : "diff-ctx");
      // textContent, always: a diff can contain markup and it must stay text.
      body.appendChild(el("div", "tool-diff-line " + kind, line === "" ? " " : line));
    }
    if (found.lines.length > RESULT_DIFF_PREVIEW_LINES) {
      var more = el("button", "tool-diff-more",
        expanded ? t("diff.lite.less") : t("diff.lite.more", { n: found.lines.length }));
      more.type = "button";
      more.setAttribute("aria-expanded", expanded ? "true" : "false");
      more.addEventListener("click", function () { expanded = !expanded; paint(); });
      body.appendChild(more);
    }
  }
  paint();

  var out = detail.querySelector(".tool-out");
  if (out && out.parentNode === detail) detail.insertBefore(box, out);
  else detail.appendChild(box);
  card.dataset.liteDiff = "1";
  return true;
}

function buildToolCard(spec) {
  const card = CloseToolCard.buildToolCard(document, spec, {
    onDecision: function (box, approvalId, decision) {
      sendApproval(decision, approvalId, box, function (ok) {
        if (ok) { decidedApprovalIds.add(String(approvalId)); hideApprovalFloat(approvalId); }
      });
    },
    onToggle: function (card) {
      // v1.0.89: expanding args/results changes the card's height. If this card
      // lives in a tool group whose open-animation is still pinned, the pin has
      // to follow, otherwise the freshly revealed detail is clipped.
      const gb = card.parentElement;
      if (gb && gb.classList && gb.classList.contains("tool-group-body")) reflowGroupBody(gb);
    },
  });
  // v1.1.0 (P0-2b): an apply_patch call keeps this card and gains a diff body.
  if (typeof renderPatchDiff === "function") renderPatchDiff(card, spec);
  // v2.2: a call whose RESULT is a diff (edit_file / multi_edit, and a replayed
  // apply_patch without its arguments) gains the light line preview instead.
  if (typeof renderResultDiff === "function") renderResultDiff(card, spec);
  if (spec.approval && spec.status === "awaiting_approval") {
    showApprovalFloat(spec.id || "", spec.approval);
  }
  return card;
}

// v1.0.104: the replay renderer is now a thin adapter over `buildToolCard`.
function renderToolRef(entry, container) {
  currentAssistantBubble = null;
  const host = container || messageListEl;
  const summary = Array.isArray(entry.tool_summary) ? entry.tool_summary : [];
  const meta = (summary.length && summary[0] && typeof summary[0] === "object") ? summary[0] : {};
  const name = meta.name ? String(meta.name) : String(entry.content || "tool");
  const status = meta.status ? String(meta.status) : "";
  const info = meta.output_truncated != null ? String(meta.output_truncated) : "";
  const msMatch = info.match(/(\d+)ms$/);
  const ms = msMatch ? parseInt(msMatch[1], 10) || 0 : 0;
  // v1.0.104 (audit R-01): the persisted row now carries the real arguments
  // and the real result. Older rows only have the `args=… | Nms` summary, so
  // fall back to it.
  let argsText = meta.args != null ? String(meta.args) : "";
  if (!argsText) argsText = info.replace(/\s*\|\s*\d+ms$/, "").replace(/^args=/, "");
  const callId = meta.call_id != null ? String(meta.call_id) : "";
  if (callId) {
    const existing = toolCardEl(callId);
    if (existing) {
      // A terminal snapshot may advance a live running card, but a stale running
      // snapshot must never pull an already-finished card backwards.
      if (status && status !== "running" && status !== "awaiting_approval" && existing.dataset.finalized !== "1") {
        let parsedArgs = meta.args || {};
        try { parsedArgs = meta.args ? JSON.parse(String(meta.args)) : {}; } catch (e) {}
        handleToolFinished({
          tool_call_id: callId, name: name, status: status,
          output: meta.result != null ? String(meta.result) : "",
          error: meta.error != null ? String(meta.error) : "",
          duration_ms: ms, args: parsedArgs,
        });
      } else if (status === "awaiting_approval" && meta.approval && !existing.querySelector(".approval-card")) {
        // A history refresh can race the live approval event. Rebuild the card
        // from the persisted row so a lost event cannot hide the decision.
        attachApprovalToCard(existing, approvalSpecFrom(meta.approval, name));
      }
      return existing;
    }
  }
  const card = buildToolCard({
    id: callId,
    name: name,
    args: argsText,
    status: status,
    ms: ms,
    result: meta.result != null ? String(meta.result) : "",
    error: meta.error != null ? String(meta.error) : "",
    approval: meta.approval ? approvalSpecFrom(meta.approval, name) : null,
    labels: toolStatusLabels(),
    replay: true,
  });
  card.dataset.toolState = status || "running";
  card.dataset.status = status || "running";
  if (status && status !== "running" && status !== "awaiting_approval") card.dataset.finalized = "1";
  // v3.0 R6-A: a replayed row keeps the timestamp it was persisted with, so the
  // turn receipt can be computed from the rows themselves when the entry does
  // not carry its own ts.
  const rowTs = meta.ts != null ? String(meta.ts) : (meta.created_at != null ? String(meta.created_at) : "");
  const rowEnd = rowTs ? Date.parse(rowTs) : NaN;
  if (isFinite(rowEnd)) {
    card.dataset.endedAt = String(rowEnd);
    card.dataset.startedAt = String(Math.max(0, rowEnd - ms));
  }
  host.appendChild(card);
  groupToolCard(card);
  scrollToBottomSmooth();
  return card;
}

// v1.0.104: last-resort renderer for a persisted tool row that could not be
// built into a normal card. It must still SHOW something: a silent omission is
// what made the whole tool history look like it had been deleted.
function appendMinimalToolCard(host, entry) {
  const card = document.createElement("div");
  card.className = "tool-card";
  card.setAttribute("data-replay", "1");
  const meta = (entry && entry.tool_summary && entry.tool_summary[0] &&
    typeof entry.tool_summary[0] === "object") ? entry.tool_summary[0] : {};
  const name = meta.name ? String(meta.name) : "tool";
  const status = meta.status ? String(meta.status) : "running";
  card.dataset.tool = name;
  card.dataset.toolState = status;
  card.dataset.status = status;
  if (status !== "running") card.dataset.finalized = "1";
  if (meta.call_id) card.setAttribute("data-call", String(meta.call_id));
  const head = document.createElement("div");
  head.className = "tool-head";
  const main = document.createElement("div");
  main.className = "tool-main";
  const nameEl = document.createElement("div");
  nameEl.className = "tool-name";
  nameEl.textContent = name;
  const preview = document.createElement("div");
  preview.className = "tool-args-preview";
  preview.textContent = String((entry && entry.content) || "");
  main.appendChild(nameEl);
  main.appendChild(preview);
  const sub = document.createElement("div");
  sub.className = "tool-sub" + (status === "running" ? " running" : "");
  sub.textContent = status === "running" ? "⏳ running" : status;
  head.appendChild(main);
  head.appendChild(sub);
  card.appendChild(head);
  // Keep the runtime contract even in this last-resort renderer: progress and
  // finish handlers always have .tool-sub/.tool-detail/.tool-out available.
  const detail = document.createElement("div");
  detail.className = "tool-detail";
  const args = document.createElement("pre");
  args.className = "tool-args";
  args.textContent = meta.args != null ? String(meta.args) : "";
  const out = document.createElement("pre");
  out.className = "tool-out";
  out.textContent = meta.error != null ? String(meta.error) : (meta.result != null ? String(meta.result) : "");
  detail.appendChild(args);
  detail.appendChild(out);
  card.appendChild(detail);
  host.appendChild(card);
  return card;
}

// P12 task 4: show the topbar "hanging" chip when a process timed out but was
// not killed, with a [Kill] ghost button.
function showHangingChip(evt) {
  if (!hangingChip) return;
  hangingChip.classList.remove("hidden");
  if (hangingText) {
    hangingText.textContent = t("top.hangingLabel", { tool: evt.tool || t("tool.processName"), n: evt.elapsed_s || 0 });
  }
}

function hideHangingChip() {
  if (hangingChip) hangingChip.classList.add("hidden");
}

// P21 task 1: render a "design doc" card with [Preview] + [Approve and run].
function renderPlanComplete(evt) {
  currentAssistantBubble = null;
  // P22 task 1: insert the minimal system message "design doc generated, awaiting approval."
  addProfileNote(t("plan.doc.ready"));
  const card = document.createElement("div");
  card.className = "tool-card artifact-card";
  const head = document.createElement("div");
  head.className = "tool-head";
  const icon = document.createElement("svg");
  icon.className = "ic tool-icon";
  icon.innerHTML = '<use href="#i-file"/>';
  const main = document.createElement("div");
  main.className = "tool-main";
  const name = document.createElement("div");
  name.className = "tool-name";
  name.textContent = t("plan.doc.title");
  const sub = document.createElement("div");
  sub.className = "tool-sub";
  sub.textContent = evt.path || "";
  main.appendChild(name);
  main.appendChild(sub);
  head.appendChild(icon);
  head.appendChild(main);
  const previewBtn = document.createElement("button");
  previewBtn.type = "button";
  previewBtn.className = "btn-ghost sm";
  previewBtn.textContent = t("plan.doc.preview");
  previewBtn.addEventListener("click", function () { openReport(evt.path, t("plan.doc.title")); });
  const approveBtn = document.createElement("button");
  approveBtn.type = "button";
  approveBtn.className = "btn-secondary sm";
  approveBtn.textContent = t("plan.approve");
  approveBtn.addEventListener("click", function () { sendPlanned(lastTaskInput || "Execute the approved design document"); });
  head.appendChild(previewBtn);
  head.appendChild(approveBtn);
  card.appendChild(head);
  messageListEl.appendChild(card);
  scrollToBottom();
}

// P14 task 4: stuck watchdog — centered italic error line + persistent toast.
function showStuck(evt) {
  const line = document.createElement("div");
  line.className = "msg stuck-note";
  line.textContent = evt.message || t("stuck.default");
  messageListEl.appendChild(line);
  scrollToBottom();
  showToast(evt.message || t("stuck.default"), 0, true);
}

// P36: model retry UI — show retry attempt or success
function showModelRetry(evt) {
  // Hide the stuck chip if present
  hideHangingChip();
  // Update or create retry indicator
  let retryEl = document.getElementById("model-retry-indicator");
  if (!retryEl) {
    retryEl = document.createElement("div");
    retryEl.id = "model-retry-indicator";
    retryEl.className = "msg retry-indicator";
    messageListEl.appendChild(retryEl);
  }
  const attempt = evt.attempt || 1;
  const max = evt.max_attempts || 3;
  retryEl.textContent = t("retry.in_progress", { current: attempt, total: max });
  scrollToBottom();
}

function hideModelRetry() {
  const retryEl = document.getElementById("model-retry-indicator");
  if (retryEl) {
    retryEl.textContent = t("retry.succeeded");
    // Remove after a short delay
    setTimeout(function () {
      if (retryEl.parentNode) retryEl.remove();
    }, 3000);
  }
}

// v1.0.2: clear the current in-flight assistant bubble (partial tokens from an
// interrupted stream) so a restarted/degraded reply does not duplicate text.
function resetAssistantBubble() {
  if (!currentAssistantBubble) return;
  const b = currentAssistantBubble;
  b._raw = "";
  const bd = b.querySelector(".md-body");
  if (bd) bd.innerHTML = "";
  if (b._mdTimer) { clearTimeout(b._mdTimer); b._mdTimer = null; }
  // v1.0.132: the interrupted tokens are gone — the typesetter's buffers must
  // go with them, or the degraded full reply would be compared against text
  // that is no longer on screen.
  if (b._typer) {
    if (b._typer.timer) clearTimeout(b._typer.timer);
    b._typer = null;
  }
}

// P13 task 7: model profile switching.
//
// v5.3.0: the top-bar model popover is rendered from two independent caches
// (saved profiles + detected endpoint models) through ONE renderer. The old
// code appended detected models straight into the list while loadProfiles()
// wiped the same node; whichever request finished first decided which half
// survived, so profiles or detected models randomly vanished and a second
// open could duplicate the detection rows.
var PROFILE_POPOVER_CACHE = { profiles: null, active: "", activeModel: "" };
var MODEL_DETECTION_SOURCES = null;
var PROFILE_POPOVER_PROFILES_SEQ = 0;
var MODEL_DETECTION_SEQ = 0;

function renderProfilePopover() {
  if (!profileList) return;
  profileList.innerHTML = "";
  const profiles = PROFILE_POPOVER_CACHE.profiles;
  const active = PROFILE_POPOVER_CACHE.active || "";
  const sources = Array.isArray(MODEL_DETECTION_SOURCES) ? MODEL_DETECTION_SOURCES : [];
  if (Array.isArray(profiles) && profiles.length) {
    // Group profiles by vendor
    const groups = {};
    profiles.forEach(function (p) {
      const v = effectiveVendor(p);
      if (!groups[v]) groups[v] = [];
      groups[v].push(p);
    });
    orderedVendorKeys(groups).forEach(function (v) {
      if (!groups[v] || groups[v].length === 0) return;
      const header = document.createElement("div");
      header.className = "popover-vendor-header";
      header.textContent = vendorLabel(v);
      profileList.appendChild(header);
      groups[v].forEach(function (p) {
        const row = document.createElement("button");
        row.type = "button";
        row.className = "popover-row";
        if (p.name === active) row.classList.add("active");
        row.textContent = p.name + (p.model ? " · " + p.model : "");
        row.addEventListener("click", function () { switchProfile(p.name); });
        profileList.appendChild(row);
      });
    });
  }
  // P16: detected models across configured profiles/providers. v1.0.10:
  // the "offline - " prefix was removed — it confused users.
  sources.forEach(function (s) {
    const header = document.createElement("div");
    header.className = "popover-empty popover-detect-header";
    header.textContent = s.name;
    profileList.appendChild(header);
    (s.models || []).forEach(function (m) {
      const row = document.createElement("button");
      row.type = "button";
      row.className = "popover-row popover-detect-row";
      row.textContent = m;
      row.addEventListener("click", function () { switchModel(m, s.base_url); });
      profileList.appendChild(row);
    });
  });
  const noProfiles = !Array.isArray(profiles) || profiles.length === 0;
  if (noProfiles && sources.length === 0) {
    const empty = document.createElement("div");
    empty.className = "popover-empty";
    empty.textContent = t("profile.empty");
    profileList.appendChild(empty);
  }
}

function loadProfiles() {
  const seq = ++PROFILE_POPOVER_PROFILES_SEQ;
  fetch(apiUrl("/api/profiles")).then(function (r) { return r.json(); }).then(function (data) {
    if (seq !== PROFILE_POPOVER_PROFILES_SEQ) return; // a newer refresh already won
    const profiles = (data && Array.isArray(data.profiles)) ? data.profiles : [];
    const active = (data && data.active) || "";
    const activeModel = (data && data.active_model) || "";
    // P31: show the CONCRETE model name in the top bar / composer chip. When
    // an active profile exists, show "profile · model"; otherwise the bare
    // model name.
    let label;
    if (active && activeModel) label = active === activeModel ? activeModel : active + " · " + activeModel;
    else if (activeModel) label = activeModel;
    else label = active || t("profile.default");
    if (profileText) {
      profileText.textContent = label;
      profileText.title = active && activeModel && active !== activeModel ? active + " · " + activeModel : label;
    }
    PROFILE_POPOVER_CACHE = { profiles: profiles, active: active, activeModel: activeModel };
    renderProfilePopover();
  }).catch(function (e) { softFail("loadProfiles", e); });
}

function toggleProfilePopover() {
  if (!profilePopover) return;
  if (profilePopover.classList.contains("hidden")) {
    loadProfiles();
    loadModelDetection();
    profilePopover.classList.remove("hidden");
  } else {
    profilePopover.classList.add("hidden");
  }
}

function loadModelDetection() {
  const seq = ++MODEL_DETECTION_SEQ;
  fetch(apiUrl("/api/models")).then(function (r) { return r.json(); }).then(function (data) {
    if (seq !== MODEL_DETECTION_SEQ) return;
    MODEL_DETECTION_SOURCES = (data && Array.isArray(data.sources)) ? data.sources : [];
    renderProfilePopover();
  }).catch(function (e) { softFail("loadModelDetection", e); });
}

function switchModel(name, baseUrl) {
  // v1.0.113: the previous model's tok/s must not leak into the new model.
  try { tokRateReset(); } catch (e) {}
  fetch(apiUrl("/api/model"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name: name, base_url: baseUrl || "" }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) { showError(data.message || data.error); return; }
    if (profilePopover) profilePopover.classList.add("hidden");
    loadProfiles();
    loadContextWindow();
    addProfileNote(t("profile.switched", { name: name }));
  }).catch(function (e) { showError("Switch failed: " + e.message); });
}

function switchProfile(name) {
  // v1.0.113: reset the live rate figure — a new profile is a new model.
  try { tokRateReset(); } catch (e) {}
  fetch(apiUrl("/api/profile/active"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name: name }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) { showError(data.message || data.error); return; }
    if (profilePopover) profilePopover.classList.add("hidden");
    closeModelModal();
    loadProfiles();
    renderProfileManage();
    loadContextWindow();
    // Key-memory fix: re-prefill the model form from the newly-active profile
    // so a later Save writes the profile the user SEES, not stale fields from
    // the previous model (which previously made switching look like data loss).
    prefillModelFormFromActive();
    addProfileNote(t("profile.switched", { name: name }));
    // v3.0.6 (I-19): SwitchOutcome::CommittedUnverified means "written, but the
    // endpoint did not answer". The backend puts that sentence in `warning` and
    // the pane used to drop it, so the user was told the switch succeeded and
    // only found out on the next turn. Show it next to the confirmation.
    if (data.warning) addProfileNote(String(data.warning));
    refreshReasoningChip();
  }).catch(function (e) { showError("Switch failed: " + e.message); });
}

// P28: chat-header reasoning chip — shows current state and cycles on click.
// Click the text toggles on/off; the dropdown adjusts intensity (persisted to
// the active profile; the backend preserves its stored API key on the update).
function refreshReasoningChip() {
  if (!reasoningChip || !reasoningText) return;
  var sid = currentSessionId || "";
  fetch(apiUrl("/api/reasoning?session_id=" + encodeURIComponent(sid)))
    .then(function (r) { return r.json(); }).then(function (data) {
      if (!data.ok) return;
      var native = data.native !== false; // default to true when absent
      var efforts = Array.isArray(data.efforts) ? data.efforts : [];

      // v1.0.71: the Settings pane must learn the real capability even when the
      // chat chip is hidden, otherwise it keeps offering tiers that this
      // endpoint will silently clamp or reject.
      applyThinkingCapability(data);

      // No thinking support on this model → hide the whole control.
      if (!native) {
        reasoningChip.classList.add("hidden");
        return;
      }
      reasoningChip.classList.remove("hidden");

      var ov = data.override; // null = follow profile, true/false = forced
      var enabled = data.enabled;
      var label;
      if (ov === true)        label = t("reasoning.on");
      else if (ov === false)  label = t("reasoning.off");
      else if (enabled)       label = t("reasoning.auto");
      else                    label = t("reasoning.off");
      reasoningText.textContent = label;

      // Intensity dropdown is shown ONLY when the model exposes tiers; the
      // option list contains ONLY the tiers it actually accepts.
      var sel = document.getElementById("reasoning-effort-select");
      if (!sel) return;
      if (efforts.length === 0) {
        sel.classList.add("hidden");
        return;
      }
      var want = efforts.join(",");
      if (sel.dataset.efforts !== want) {
        sel.innerHTML = "";
        efforts.forEach(function (e) {
          var o = document.createElement("option");
          o.value = e;
          // t() returns the KEY when a tier has no translation (the "|| e"
          // could never fire because a key string is truthy). Show the raw
          // tier name instead of "effort.minimal".
          var tierLabel = t("effort." + e);
          o.textContent = tierLabel === "effort." + e ? e : tierLabel;
          sel.appendChild(o);
        });
        sel.dataset.efforts = want;
      }
      sel.classList.remove("hidden");
      var eff = data.effort || efforts[efforts.length - 1];
      if (efforts.indexOf(eff) === -1) {
        // Pick the nearest supported tier (e.g. medium -> high on DeepSeek,
        // max -> high on OpenAI) so the control shows a value the model accepts.
        var order = { low: 0, medium: 1, high: 2, max: 3 };
        var rank = order[eff] != null ? order[eff] : 2;
        eff = efforts.reduce(function (a, b) {
          return Math.abs((order[a] != null ? order[a] : 2) - rank) <=
                 Math.abs((order[b] != null ? order[b] : 2) - rank) ? a : b;
        });
      }
      sel.value = eff;
    }).catch(function (e) { softFail("refreshReasoningChip", e); });
}
// v1.0.71: the Settings intensity dropdown and the dialect picker are derived
// from what the ACTIVE endpoint really accepts, not from a hardcoded list.
//
// Before this, `#set-reasoning` always offered low/medium/high/max. Choosing
// "Max" on a model that only knows low|high was silently clamped on the wire,
// so the UI showed a tier the request never used — the user had no way to tell
// which tiers were real.
//
// `data` is the payload of GET /api/reasoning.
function applyThinkingCapability(data) {
  if (!data || !data.ok) return;
  var efforts = Array.isArray(data.efforts) ? data.efforts : [];
  var canDisable = data.can_disable !== false;
  var native = data.native !== false;

  // ---- intensity tiers ----
  if (setReasoning) {
    var sig = efforts.join(",") + "|" + (canDisable ? "1" : "0");
    if (setReasoning.dataset.tierSig !== sig) {
      var prev = setReasoning.value;
      setReasoning.innerHTML = "";
      var autoOpt = document.createElement("option");
      autoOpt.value = "auto";
      autoOpt.textContent = t("set.reasoning.auto");
      setReasoning.appendChild(autoOpt);
      if (canDisable) {
        var offOpt = document.createElement("option");
        offOpt.value = "off";
        offOpt.textContent = t("set.reasoning.off");
        setReasoning.appendChild(offOpt);
      }
      efforts.forEach(function (e) {
        var o = document.createElement("option");
        o.value = e;
        o.textContent = t("reasoning.tierOn", { tier: t("effort." + e) || e });
        setReasoning.appendChild(o);
      });
      setReasoning.dataset.tierSig = sig;
      // Keep what the user had when it still exists.
      var stillThere = Array.prototype.some.call(setReasoning.options, function (o) {
        return o.value === prev;
      });
      setReasoning.value = stillThere ? prev : "auto";
    }
  }

  // ---- dialect picker ----
  if (setThinkingWire) {
    var opts = Array.isArray(data.wire_options) ? data.wire_options : [];
    if (setThinkingWire.dataset.wireSig !== opts.join(",")) {
      var keep = setThinkingWire.value;
      setThinkingWire.innerHTML = "";
      var auto = document.createElement("option");
      auto.value = "";
      auto.textContent = t("set.wire.auto");
      setThinkingWire.appendChild(auto);
      opts.forEach(function (w) {
        if (w === "auto" || w === "none") return; // "none" is rendered below
        var o = document.createElement("option");
        o.value = w;
        o.textContent = t("wire." + w) || w;
        setThinkingWire.appendChild(o);
      });
      var noneOpt = document.createElement("option");
      noneOpt.value = "none";
      noneOpt.textContent = t("wire.promptinject");
      setThinkingWire.appendChild(noneOpt);
      setThinkingWire.dataset.wireSig = opts.join(",");
      setThinkingWire.value = keep;
    }
    if (data.thinking_wire !== undefined) setThinkingWire.value = data.thinking_wire || "";
  }

  // ---- detected summary ----
  if (setThinkingDetected) {
    var detected = data.detected_wire || "";
    var tiers = !native
      ? t("set.wire.none")
      : (efforts.length ? efforts.map(function (e) {
          return t("effort." + e) || e;
        }).join(" · ") : t("set.wire.noTiers"));
    setThinkingDetected.textContent = t("set.wire.detected", {
      wire: detected ? (t("wire." + detected) || detected) : "—",
      tiers: tiers,
    });
  }
}

function toggleReasoning() {
  if (!reasoningChip || !reasoningText) return;
  var sid = currentSessionId || "";
  fetch(apiUrl("/api/reasoning?session_id=" + encodeURIComponent(sid)))
    .then(function (r) { return r.json(); }).then(function (data) {
      var ov = data.override; // null / bool
      var next = (ov === false) ? true : false;
      if (ov === null && !data.enabled) next = true;
      return fetch(apiUrl("/api/reasoning"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ session_id: sid, on: next }),
      });
    }).then(function () {
      refreshReasoningChip();
    }).catch(function (e) { softFail("toggleReasoning", e); });
}
// Intensity change -> persist to the ACTIVE profile. The backend's
// api_profiles_post now inherits omitted fields (api_key/base_url/model/…)
// from the stored profile, so this update can never wipe the key.
function changeReasoningEffort(effort) {
  fetch(apiUrl("/api/profiles")).then(function (r) { return r.json(); }).then(function (data) {
    var active = data.active || "";
    if (!active) {
      var profiles = data.profiles || [];
      if (profiles.length > 0) active = profiles[0].name;
      else return;
    }
    return fetch(apiUrl("/api/profiles"), {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ action: "add", profile: { name: active, effort: effort } }),
    });
  }).then(function (r) { return r && r.json(); }).then(function () {
    refreshReasoningChip();
  }).catch(function (e) { softFail("changeReasoningEffort", e); });
}
if (reasoningChip) {
  reasoningChip.addEventListener("click", function (e) {
    // Clicks on the intensity dropdown toggle nothing — only the label toggles.
    if (e.target && e.target.id === "reasoning-effort-select") return;
    toggleReasoning();
  });
  // Keyboard activation (the chip is a role=button span, not a <button>).
  reasoningChip.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      toggleReasoning();
    }
  });
}
var reasoningEffortSelect = document.getElementById("reasoning-effort-select");
if (reasoningEffortSelect) {
  reasoningEffortSelect.addEventListener("change", function () {
    changeReasoningEffort(reasoningEffortSelect.value);
  });
}

// v5.2.1: model rows are keyed by profile name and patched in place. The list
// used to wipe profileManageList.innerHTML on every /api/profiles response; the
// row under the pointer was destroyed and re-created, which replayed its
// hover/active transition and made the selection highlight twitch. An unchanged
// list now only updates text and classes on the nodes already on screen.
var PROFILE_MANAGE_NODES = { rows: {}, headers: {} };
var MODEL_ACTIVE_NODE = null;
var MODEL_ACTIVE_KIND = ""; // "active" | "empty" — which DOM shape is mounted
var PROFILE_MANAGE_SEQ = 0;

function profileSubText(p) {
  const bits = [];
  if (p.model) bits.push(p.model);
  const w = effectiveWire(p);
  bits.push(w === "anthropic" ? "Anthropic" : w === "gemini" ? "Gemini" : "OpenAI");
  if (p.context_window) bits.push(Math.round(p.context_window / 1000) + "K ctx");
  return bits.join(" · ");
}

function makeProfileRow() {
  const row = document.createElement("div");
  row.className = "profile-manage-row";
  const main = document.createElement("div");
  main.className = "pm-main";
  const name = document.createElement("div");
  name.className = "pm-name";
  const sub = document.createElement("div");
  sub.className = "pm-sub";
  main.appendChild(name);
  main.appendChild(sub);
  const badge = document.createElement("span");
  badge.className = "pm-badge";
  const actions = document.createElement("div");
  actions.className = "pm-actions";
  const edit = document.createElement("button");
  edit.type = "button";
  edit.className = "icon-btn sm";
  edit.title = t("profile.settings.title");
  edit.setAttribute("aria-label", t("profile.settings.title"));
  edit.innerHTML = '<svg class="ic sm"><use href="#i-gear"/></svg>';
  edit.addEventListener("click", function (e) {
    e.stopPropagation();
    openModelModal(row._profile || null);
  });
  const del = document.createElement("button");
  del.type = "button";
  del.className = "icon-btn sm";
  del.title = t("common.delete");
  del.setAttribute("aria-label", t("common.delete"));
  del.innerHTML = '<svg class="ic sm"><use href="#i-trash"/></svg>';
  // v1.1.9: a model card is one mis-click away from a profile the user
  // cannot get back — ask first, like every other destructive action.
  const askDeleteProfile = guardRepeat(function () {
    const cur = row._profile;
    if (!cur) return;
    openConfirmModal({
      title: t("common.delete"),
      body: t("common.confirmDelete", { name: cur.name }),
      action: function () { deleteProfile(cur.name); },
    });
  });
  del.addEventListener("click", function (e) { e.stopPropagation(); askDeleteProfile(); });
  actions.appendChild(edit);
  actions.appendChild(del);
  row.appendChild(main);
  row.appendChild(badge);
  row.appendChild(actions);
  // Card click activates the model; the gear edits it. The handler reads the
  // row's current profile so a reused node always acts on fresh data.
  row.addEventListener("click", function (e) {
    if (e.target && e.target.closest && e.target.closest("button")) return;
    const cur = row._profile;
    if (!cur) return;
    if (row.classList.contains("active")) return;
    switchProfile(cur.name);
  });
  return row;
}

function updateProfileRow(row, p, active) {
  const isActive = p.name === active;
  row._profile = p;
  row.dataset.profileName = p.name;
  row.className = "profile-manage-row" + (isActive ? " active" : "");
  const nameEl = row.querySelector(".pm-name");
  if (nameEl) nameEl.textContent = p.name;
  const subEl = row.querySelector(".pm-sub");
  if (subEl) subEl.textContent = profileSubText(p);
  const badge = row.querySelector(".pm-badge");
  if (badge) {
    badge.textContent = isActive ? t("models.active") : "";
    badge.style.display = isActive ? "" : "none";
  }
  const edit = row.querySelector(".icon-btn");
  if (edit) {
    edit.title = t("profile.settings.title");
    edit.setAttribute("aria-label", t("profile.settings.title"));
  }
}

function applyProfilesToManageList(data) {
  if (!profileManageList) return;
  const profiles = (data && data.profiles) || [];
  const active = (data && data.active) || "";
  renderModelActiveCard(profiles, active);
  const kids = function () {
    return Array.prototype.slice.call(profileManageList.children || []);
  };
  if (profiles.length === 0) {
    let empty = null;
    kids().forEach(function (k) {
      if (k.classList && k.classList.contains("model-manager-empty") && !empty) { empty = k; return; }
      if (k.parentElement) k.parentElement.removeChild(k);
    });
    if (!empty) {
      empty = document.createElement("div");
      empty.className = "model-manager-empty";
      const title = document.createElement("div");
      title.className = "pm-empty-title";
      const sub = document.createElement("div");
      sub.className = "pm-empty-sub";
      const add = document.createElement("button");
      add.className = "btn-primary sm";
      add.addEventListener("click", function () { openModelModal(null); });
      empty.appendChild(title);
      empty.appendChild(sub);
      empty.appendChild(add);
      profileManageList.appendChild(empty);
    }
    const emptyTitle = empty.querySelector(".pm-empty-title");
    if (emptyTitle) emptyTitle.textContent = t("models.empty.title");
    const emptySub = empty.querySelector(".pm-empty-sub");
    if (emptySub) emptySub.textContent = t("models.empty.sub");
    const emptyAdd = empty.querySelector(".btn-primary");
    if (emptyAdd) emptyAdd.textContent = t("models.add");
    PROFILE_MANAGE_NODES = { rows: {}, headers: {} };
    return;
  }
  kids().forEach(function (k) {
    if (k.classList && k.classList.contains("model-manager-empty") && k.parentElement) {
      k.parentElement.removeChild(k);
    }
  });
  // Group profiles by vendor. Unknown vendors are appended by
  // `orderedVendorKeys`, so a newly added provider can never be invisible.
  const groups = {};
  profiles.forEach(function (p) {
    const v = effectiveVendor(p);
    if (!groups[v]) groups[v] = [];
    groups[v].push(p);
  });
  const desired = [];
  const rows = {};
  const headers = {};
  orderedVendorKeys(groups).forEach(function (v) {
    if (!groups[v] || groups[v].length === 0) return;
    let head = PROFILE_MANAGE_NODES.headers[v];
    if (!head) {
      head = document.createElement("div");
      head.className = "profile-vendor-header";
    }
    head.textContent = vendorLabel(v);
    headers[v] = head;
    desired.push(head);
    groups[v].forEach(function (p) {
      let row = PROFILE_MANAGE_NODES.rows[p.name];
      if (!row) row = makeProfileRow();
      updateProfileRow(row, p, active);
      rows[p.name] = row;
      desired.push(row);
    });
  });
  kids().forEach(function (k) {
    if (desired.indexOf(k) === -1 && k.parentElement) k.parentElement.removeChild(k);
  });
  const current = kids();
  for (let i = 0; i < desired.length; i++) {
    if (current[i] === desired[i]) continue;
    profileManageList.insertBefore(desired[i], current[i] || null);
  }
  PROFILE_MANAGE_NODES = { rows: rows, headers: headers };
}

function renderProfileManage() {
  if (!profileManageList) return;
  // v5.3.0: only the newest /api/profiles response may paint. Switch, rename
  // and delete can overlap; a late stale reply used to bring the old active
  // row (or a deleted profile) back until the next refresh.
  const seq = ++PROFILE_MANAGE_SEQ;
  fetch(apiUrl("/api/profiles")).then(function (r) { return r.json(); }).then(function (data) {
    if (seq !== PROFILE_MANAGE_SEQ) return;
    applyProfilesToManageList(data);
  }).catch(function (e) { softFail("renderProfileManage", e); });
}

// Which HTTP wire a saved profile really uses. Mirrors the backend resolver so
// the badge can never disagree with the request that will be sent.
function effectiveWire(p) {
  const explicit = ((p && p.wire_api) || "").toLowerCase();
  if (explicit === "anthropic" || explicit === "gemini" || explicit === "openai") return explicit;
  const b = ((p && p.base_url) || "").toLowerCase();
  if (b.indexOf("api.anthropic.com") !== -1) return "anthropic";
  if (b.indexOf("generativelanguage.googleapis.com") !== -1) return "gemini";
  return "openai";
}

// v5.3.0: the active-model card has two DOM shapes (active profile vs empty).
// The old empty branch only patched text when ".model-active-main" existed, so
// deleting the last profile left the stale "Edit" button wired to the deleted
// profile and no Add button at all. Rebuild whenever the shape kind changes.
function buildModelActiveCard(kind) {
  if (!modelActiveCard) return;
  MODEL_ACTIVE_KIND = kind;
  MODEL_ACTIVE_NODE = modelActiveCard;
  modelActiveCard.innerHTML = "";
  const main = document.createElement("div");
  main.className = "model-active-main";
  const name = document.createElement("div");
  name.className = "model-active-name";
  const meta = document.createElement("div");
  meta.className = "model-active-meta";
  main.appendChild(name);
  main.appendChild(meta);
  modelActiveCard.appendChild(main);
  if (kind === "active") {
    const actions = document.createElement("div");
    actions.className = "model-active-actions";
    const edit = document.createElement("button");
    edit.className = "btn-ghost sm model-active-edit";
    edit.addEventListener("click", function () {
      openModelModal(renderModelActiveCard._profile || null);
    });
    actions.appendChild(edit);
    modelActiveCard.appendChild(actions);
  } else {
    const add = document.createElement("button");
    add.className = "btn-primary sm model-active-add";
    add.addEventListener("click", function () { openModelModal(null); });
    modelActiveCard.appendChild(add);
  }
}

function renderModelActiveCard(profiles, active) {
  if (!modelActiveCard) return;
  const p = (profiles || []).find(function (x) { return x.name === active; });
  const kind = p ? "active" : "empty";
  if (!MODEL_ACTIVE_NODE || MODEL_ACTIVE_NODE !== modelActiveCard || MODEL_ACTIVE_KIND !== kind ||
      !modelActiveCard.querySelector(".model-active-main")) {
    buildModelActiveCard(kind);
  }
  renderModelActiveCard._profile = p || null;
  modelActiveCard.className = "model-active-card" + (p ? "" : " empty");
  const nameEl = modelActiveCard.querySelector(".model-active-name");
  const metaEl = modelActiveCard.querySelector(".model-active-meta");
  if (!p) {
    if (nameEl) nameEl.textContent = t("models.none");
    if (metaEl) metaEl.textContent = t("models.none.sub");
    const addBtn = modelActiveCard.querySelector(".model-active-add");
    if (addBtn) addBtn.textContent = t("models.add");
    return;
  }
  if (nameEl) nameEl.textContent = p.name;
  if (metaEl) {
    const parts = [];
    if (p.model) parts.push(p.model);
    const w = effectiveWire(p);
    parts.push(w === "anthropic" ? "Anthropic Messages" : w === "gemini" ? "Google Gemini" : "OpenAI compatible");
    if (p.context_window) parts.push(Math.round(p.context_window / 1000) + "K context");
    metaEl.textContent = parts.join("  ·  ");
  }
  const editBtn = modelActiveCard.querySelector(".model-active-edit");
  if (editBtn) editBtn.textContent = t("models.edit");
}

// ===== v1.0.113 — Add / edit model sheet =================================
// The old flow was a flat form inside Settings: the user had to know the
// model id, the base URL and the right API dialect before anything worked.
// This surface asks for one thing at a time and lets the endpoint answer the
// "which models can I call?" question with the key itself.
var MODEL_EDIT_NAME = "";
var DISCOVERED = {};          // id -> { id, display_name, context_window, vision }
var DISCOVERED_SELECTED = {}; // id -> true

function resetModelForm() {
  if (setModelName) setModelName.value = "";
  if (setBaseUrl) setBaseUrl.value = "";
  if (setApiKey) {
    setApiKey.value = "";
    setApiKey.placeholder = t("set.apiKey.placeholder");
  }
  if (setModel) setModel.value = "";
  if (setWireApi) setWireApi.value = "openai";
  if (setVendor) setVendor.value = "";
  if (setContext) setContext.value = "";
  if (setReasoning) setReasoning.value = "auto";
  if (setVision) setVision.checked = false;
  if (setVideo) setVideo.checked = false;
  if (setAudio) setAudio.checked = false;
  if (setThinkingWire) setThinkingWire.value = "";
  DISCOVERED = {};
  DISCOVERED_SELECTED = {};
  if (modelDiscoveredList) modelDiscoveredList.innerHTML = "";
  if (modelDiscoverFilter) {
    modelDiscoverFilter.value = "";
    modelDiscoverFilter.classList.add("hidden");
  }
  if (modelDiscoverStatus) {
    modelDiscoverStatus.textContent = "";
    modelDiscoverStatus.classList.remove("error");
  }
  updateModelPresetActive();
}

function openModelModal(profile) {
  if (!modelModal) return;
  if (profile) {
    MODEL_EDIT_NAME = profile.name || "";
    editProfileToForm(profile);
    if (modelModalTitle) modelModalTitle.textContent = t("models.editTitle");
    // Discovery starts from the stored endpoint, not from whatever the form
    // happened to contain before.
    DISCOVERED = {};
    DISCOVERED_SELECTED = {};
    if (modelDiscoveredList) modelDiscoveredList.innerHTML = "";
    if (modelDiscoverStatus) {
      modelDiscoverStatus.textContent = "";
      modelDiscoverStatus.classList.remove("error");
    }
  } else {
    MODEL_EDIT_NAME = "";
    resetModelForm();
    if (modelModalTitle) modelModalTitle.textContent = t("models.addTitle");
  }
  updateModelPresetActive();
  modelModal.classList.remove("hidden");
  setTimeout(function () {
    if (setApiKey) setApiKey.focus();
    else if (setBaseUrl) setBaseUrl.focus();
  }, 30);
}

function closeModelModal() {
  if (modelModal) modelModal.classList.add("hidden");
}

function updateModelPresetActive() {
  if (!modelPresetRow) return;
  var wire = (setWireApi && setWireApi.value) || "openai";
  var base = ((setBaseUrl && setBaseUrl.value) || "").replace(/\/+$/, "").toLowerCase();
  var buttons = modelPresetRow.querySelectorAll(".model-preset");
  for (var i = 0; i < buttons.length; i++) {
    var b = buttons[i];
    var bBase = (b.getAttribute("data-base") || "").replace(/\/+$/, "").toLowerCase();
    var match = b.getAttribute("data-wire") === wire && bBase && base.indexOf(bBase.replace(/\/v1$/, "")) === 0;
    b.classList.toggle("active", !!match);
  }
}

function applyModelPreset(btn) {
  if (!btn) return;
  var wire = btn.getAttribute("data-wire") || "openai";
  var base = btn.getAttribute("data-base") || "";
  if (setWireApi) setWireApi.value = wire;
  if (setBaseUrl) setBaseUrl.value = base;
  if (setModel) setModel.value = "";
  if (setModelName) setModelName.value = "";
  if (setApiKey) {
    setApiKey.value = "";
    setApiKey.placeholder = wire === "openai" && base.indexOf("127.0.0.1") !== -1
      ? "ollama"
      : t("set.apiKey.placeholder");
  }
  DISCOVERED = {};
  DISCOVERED_SELECTED = {};
  if (modelDiscoveredList) modelDiscoveredList.innerHTML = "";
  if (modelDiscoverStatus) {
    modelDiscoverStatus.textContent = "";
    modelDiscoverStatus.classList.remove("error");
  }
  updateModelPresetActive();
}

function discoverModels() {
  var base = (setBaseUrl ? setBaseUrl.value : "").trim();
  var key = (setApiKey ? setApiKey.value : "").trim();
  var wire = (setWireApi ? setWireApi.value : "openai");
  if (!base) { showError(t("discover.needBase")); return; }
  if (modelDiscoverStatus) {
    modelDiscoverStatus.textContent = t("discover.loading");
    modelDiscoverStatus.classList.remove("error");
  }
  if (modelDiscoverBtn) modelDiscoverBtn.disabled = true;
  fetch(apiUrl("/api/models/discover"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ base_url: base, api_key: key, wire_api: wire }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data || data.ok !== true) {
      if (modelDiscoverStatus) {
        modelDiscoverStatus.textContent = (data && (data.message || data.error)) || t("discover.failed");
        modelDiscoverStatus.classList.add("error");
      }
      return;
    }
    DISCOVERED = {};
    DISCOVERED_SELECTED = {};
    (data.models || []).forEach(function (m) { DISCOVERED[m.id] = m; });
    if (modelDiscoverStatus) {
      var n = (data.models || []).length;
      modelDiscoverStatus.textContent = data.fallback
        ? (data.message || t("discover.fallback"))
        : t("discover.count", { n: n });
      modelDiscoverStatus.classList.remove("error");
    }
    if (modelDiscoverFilter) {
      modelDiscoverFilter.value = "";
      modelDiscoverFilter.classList.toggle("hidden", (data.models || []).length < 8);
    }
    renderDiscoveredModels();
  }).catch(function (e) {
    if (modelDiscoverStatus) {
      modelDiscoverStatus.textContent = e.message || t("discover.failed");
      modelDiscoverStatus.classList.add("error");
    }
  }).then(function () {
    if (modelDiscoverBtn) modelDiscoverBtn.disabled = false;
  });
}

// v5.2.1: discovered-model chips are keyed by model id and selected in place.
// Clicking a chip used to re-render the entire list, replacing the clicked
// button mid-gesture so its highlight flashed. Selection now flips the class
// on the existing node; the list only syncs when discovery returns new ids or
// the filter changes.
var DISCOVERED_CHIP_NODES = {};

function syncDiscoveredChipSelection() {
  Object.keys(DISCOVERED_CHIP_NODES).forEach(function (id) {
    const chip = DISCOVERED_CHIP_NODES[id];
    if (chip && chip.classList) chip.classList.toggle("selected", !!DISCOVERED_SELECTED[id]);
  });
}

function makeDiscoveredChip(id) {
  const m = DISCOVERED[id] || {};
  const chip = document.createElement("button");
  chip.type = "button";
  chip.className = "model-chip-pick";
  chip.dataset.modelId = id;
  const label = document.createElement("span");
  label.textContent = id;
  chip.appendChild(label);
  if (m.context_window) {
    const ctx = document.createElement("span");
    ctx.className = "ctx";
    const source = m.window_source || "guessed";
    ctx.textContent = (source === "endpoint" ? "" : "≈") + Math.round(m.context_window / 1000) + "K";
    ctx.title = t("discover.window." + source);
    chip.appendChild(ctx);
  }
  chip.addEventListener("click", function () {
    if (DISCOVERED_SELECTED[id]) delete DISCOVERED_SELECTED[id];
    else DISCOVERED_SELECTED[id] = true;
    if (setModel) setModel.value = id;
    if (setModelName && !setModelName.value.trim()) setModelName.value = id;
    syncDiscoveredChipSelection();
  });
  return chip;
}

function renderDiscoveredModels() {
  if (!modelDiscoveredList) return;
  var filter = (modelDiscoverFilter && modelDiscoverFilter.value || "").trim().toLowerCase();
  var ids = Object.keys(DISCOVERED).sort();
  Object.keys(DISCOVERED_CHIP_NODES).forEach(function (id) {
    if (DISCOVERED[id]) return;
    const old = DISCOVERED_CHIP_NODES[id];
    if (old && old.parentElement) old.parentElement.removeChild(old);
    delete DISCOVERED_CHIP_NODES[id];
  });
  const wanted = ids.filter(function (id) { return !filter || id.toLowerCase().indexOf(filter) !== -1; });
  const desired = wanted.map(function (id) {
    let chip = DISCOVERED_CHIP_NODES[id];
    if (!chip) chip = makeDiscoveredChip(id);
    DISCOVERED_CHIP_NODES[id] = chip;
    return chip;
  });
  const kids = Array.prototype.slice.call(modelDiscoveredList.children || []);
  kids.forEach(function (k) {
    if (desired.indexOf(k) === -1 && k.parentElement) k.parentElement.removeChild(k);
  });
  const current = Array.prototype.slice.call(modelDiscoveredList.children || []);
  for (let i = 0; i < desired.length; i++) {
    if (current[i] === desired[i]) continue;
    modelDiscoveredList.insertBefore(desired[i], current[i] || null);
  }
  if (!ids.length) {
    if (!modelDiscoveredList.querySelector(".popover-empty")) {
      const empty = document.createElement("div");
      empty.className = "popover-empty";
      empty.textContent = t("discover.empty");
      modelDiscoveredList.appendChild(empty);
    }
  }
  syncDiscoveredChipSelection();
}

function vendorLabel(v) {
  const key = "vendor." + v;
  const val = t(key);
  if (val && val !== key) return val;
  // v1.0.104: the backend registry is authoritative for names too.
  if (vendorCatalogLabels && vendorCatalogLabels[v]) return vendorCatalogLabels[v];
  return v;
}

// v1.0.104: the vendor list is no longer duplicated in the client.
// `GET /api/vendors` (close-core::vendors) is the single source of truth: it
// carries the display order, the labels, the dialect each vendor speaks and the
// flagship context window. The hard-coded array below is only the offline
// fallback so a disconnected UI still renders something sane.
const VENDOR_ORDER_FALLBACK = ["deepseek", "qwen", "glm", "kimi", "doubao", "hunyuan", "ernie",
  "spark", "baichuan", "yi", "stepfun", "minimax", "mimo", "sensetime", "internlm", "modelbest",
  "ai360", "openai", "anthropic", "gemini", "xai", "mistral", "cohere", "perplexity", "ai21",
  "writer", "upstage", "reka", "alephalpha", "yandex", "gigachat", "naver", "ibm", "nvidia",
  "databricks", "snowflake", "openrouter", "siliconflow", "groq", "together",
  "fireworks", "deepinfra", "novita", "nebius", "hyperbolic", "cerebras", "sambanova", "lambda",
  "baseten", "vercel", "requesty", "huggingface", "ollama",
  "lmstudio", "llamacpp", "vllm", "sglang", "localai", "mlx", "jan", "custom"];
let vendorCatalogOrder = null;
let vendorCatalogLabels = null;
let vendorCatalogHosts = null;
let vendorCatalogById = {};
let editingVendorId = null;

function renderVendorPresetList(list) {
  if (!vendorPresetList) return;
  vendorPresetList.innerHTML = "";
  const custom = (list || []).filter(function (v) { return v.custom === true; });
  if (!custom.length) {
    const empty = document.createElement("div");
    empty.className = "profile-manage-empty";
    empty.textContent = t("vendor.empty");
    vendorPresetList.appendChild(empty);
    return;
  }
  custom.forEach(function (preset) {
    const row = document.createElement("div");
    row.className = "profile-manage-row";
    const text = document.createElement("span");
    text.textContent = preset.label + " · " + preset.id + " · " + preset.wire +
      (preset.default_effort ? " · " + preset.default_effort : "");
    const edit = document.createElement("button");
    edit.type = "button";
    edit.className = "btn-ghost sm";
    edit.textContent = t("vendor.edit");
    edit.addEventListener("click", function () { editVendorPreset(preset.id); });
    const del = document.createElement("button");
    del.type = "button";
    del.className = "btn-ghost sm danger";
    del.textContent = t("vendor.delete");
    del.addEventListener("click", guardRepeat(function () {
      openConfirmModal({
        title: t("vendor.delete"),
        body: t("common.confirmDelete", { name: preset.label || preset.id }),
        action: function () { deleteVendorPreset(preset.id); },
      });
    }));
    row.appendChild(text);
    row.appendChild(edit);
    row.appendChild(del);
    vendorPresetList.appendChild(row);
  });
}

function loadVendorCatalog() {
  if (vendorCatalogOrder) return Promise.resolve();
  return fetch(apiUrl("/api/vendors")).then(function (r) {
    if (!r.ok) throw new Error("HTTP " + r.status);
    return r.json();
  }).then(function (data) {
    const list = (data && data.vendors) || [];
    vendorCatalogOrder = list.map(function (v) { return v.id; });
    vendorCatalogLabels = {};
    vendorCatalogHosts = [];
    vendorCatalogById = {};
    list.forEach(function (v) {
      vendorCatalogById[v.id] = v;
      vendorCatalogLabels[v.id] = v.label;
      (v.hosts || []).forEach(function (h) {
        vendorCatalogHosts.push({ id: v.id, host: String(h).toLowerCase() });
      });
    });
    vendorCatalogHosts.sort(function (a, b) { return b.host.length - a.host.length; });

    if (setVendor) {
      const keep = setVendor.value;
      setVendor.innerHTML = "";
      const auto = document.createElement("option");
      auto.value = "";
      auto.textContent = t("set.vendor.auto");
      setVendor.appendChild(auto);
      list.forEach(function (v) {
        const option = document.createElement("option");
        option.value = v.id;
        option.textContent = v.label + (v.custom ? " · custom" : "");
        setVendor.appendChild(option);
      });
      setVendor.value = keep;
    }
    if (vendorWireInput) {
      const keepWire = vendorWireInput.value || "openai";
      vendorWireInput.innerHTML = "";
      ((data && data.wire_options) || ["openai"]).forEach(function (wire) {
        if (wire === "auto") return;
        const option = document.createElement("option");
        option.value = wire;
        option.textContent = t("wireApi." + wire) || wire;
        vendorWireInput.appendChild(option);
      });
      vendorWireInput.value = keepWire;
    }
    renderVendorPresetList(list);
  }).catch(function (e) { softFail("loadVendorCatalog", e); });
}

function resetVendorPresetForm() {
  editingVendorId = null;
  if (vendorIdInput) { vendorIdInput.value = ""; vendorIdInput.disabled = false; }
  if (vendorLabelInput) vendorLabelInput.value = "";
  if (vendorHostsInput) vendorHostsInput.value = "";
  if (vendorKindInput) vendorKindInput.value = "remote";
  if (vendorWireInput) vendorWireInput.value = "openai";
  if (vendorDefaultEffortInput) vendorDefaultEffortInput.value = "high";
  if (vendorEffortsInput) vendorEffortsInput.value = "";
  if (vendorContextInput) vendorContextInput.value = "128000";
  if (vendorVisionInput) vendorVisionInput.checked = false;
  if (vendorWireApiInput) vendorWireApiInput.value = "";
  if (vendorPathPrefixInput) vendorPathPrefixInput.value = "";
  if (vendorSelfManagedInput) vendorSelfManagedInput.checked = false;
}

function editVendorPreset(id) {
  const preset = vendorCatalogById[id];
  if (!preset || !preset.custom) return;
  editingVendorId = id;
  vendorIdInput.value = id;
  vendorIdInput.disabled = true; // Stable ids keep existing profile references intact.
  vendorLabelInput.value = preset.label || "";
  vendorHostsInput.value = (preset.hosts || []).join(", ");
  vendorKindInput.value = preset.kind === "cloud" ? "remote" : (preset.kind || "remote");
  vendorWireInput.value = preset.wire || "openai";
  vendorDefaultEffortInput.value = preset.default_effort || "high";
  vendorEffortsInput.value = (preset.efforts || []).join(", ");
  vendorContextInput.value = preset.context_window || 128000;
  vendorVisionInput.checked = !!preset.vision;
  if (vendorWireApiInput) vendorWireApiInput.value = preset.wire_api || "";
  if (vendorPathPrefixInput) vendorPathPrefixInput.value = preset.path_prefix || "";
  if (vendorSelfManagedInput) vendorSelfManagedInput.checked = !!preset.self_managed;
}

function saveVendorPreset() {
  const id = (vendorIdInput.value || "").trim();
  const label = (vendorLabelInput.value || "").trim();
  if (!id || !label) {
    showError(t("vendor.saveFailed", { err: "stable ID and display name are required" }));
    return;
  }
  const payload = {
    id: id,
    label: label,
    hosts: (vendorHostsInput.value || "").split(",").map(function (s) { return s.trim(); }).filter(Boolean),
    kind: vendorKindInput.value === "remote" ? "cloud" : (vendorKindInput.value || "cloud"),
    wire: vendorWireInput.value || "openai",
    context_window: parseInt(vendorContextInput.value, 10) || 128000,
    vision: !!vendorVisionInput.checked,
    default_effort: vendorDefaultEffortInput.value || "high",
    efforts: (vendorEffortsInput.value || "").split(",").map(function (s) { return s.trim(); }).filter(Boolean),
    wire_api: vendorWireApiInput ? (vendorWireApiInput.value || "") : "",
    path_prefix: vendorPathPrefixInput ? (vendorPathPrefixInput.value || "").trim() : "",
    self_managed: !!(vendorSelfManagedInput && vendorSelfManagedInput.checked),
  };
  fetch(apiUrl("/api/vendors"), {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: editingVendorId ? "update" : "add", vendor: payload }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) throw new Error(data.message || data.error || "save failed");
    vendorCatalogOrder = null;
    resetVendorPresetForm();
    renderProfileManage();
    showToast(t("vendor.saved", { name: label }), 3000);
    return loadVendorCatalog();
  }).catch(function (e) { showError(t("vendor.saveFailed", { err: e.message })); });
}

function deleteVendorPreset(id) {
  fetch(apiUrl("/api/vendors"), {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: "delete", vendor: { id: id } }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) throw new Error(data.message || data.error || "delete failed");
    vendorCatalogOrder = null;
    if (editingVendorId === id) resetVendorPresetForm();
    renderProfileManage();
    showToast(t("vendor.deleted", { n: data.detached_profiles || 0 }), 3500);
    return loadVendorCatalog();
  }).catch(function (e) { showError(t("vendor.saveFailed", { err: e.message })); });
}

function applySelectedVendorPreset() {
  const preset = vendorCatalogById[setVendor ? setVendor.value : ""];
  if (!preset || !preset.custom) {
    refreshReasoningChip();
    return;
  }
  if (setThinkingWire) setThinkingWire.value = preset.wire || "";
  if (setContext) setContext.value = preset.context_window || "";
  if (setVision) setVision.checked = !!preset.vision;
  if (setVideo) setVideo.checked = !!preset.video;
  if (setAudio) setAudio.checked = !!preset.audio;
  // v1.0.125 (P2-2): the preset also pins the HTTP wire, and a relay mounted on
  // a non-/v1 prefix needs that prefix ON the base URL — otherwise the stored
  // profile calls an endpoint the probe never tested. Only a host-only base is
  // rewritten, so a URL the user typed in full is never second-guessed.
  if (setWireApi) setWireApi.value = preset.wire_api || "";
  if (setBaseUrl && preset.path_prefix) {
    const raw = (setBaseUrl.value || "").trim().replace(/\/+$/, "");
    const afterScheme = raw.indexOf("://") !== -1 ? raw.split("://")[1] : raw;
    if (raw && afterScheme.indexOf("/") === -1) {
      setBaseUrl.value = raw + preset.path_prefix;
    }
  }
  if (setReasoning) {
    // The previous profile may expose a different tier set (for example only
    // high/max). Rebuild options before assigning the preset default or the
    // browser silently rejects the assignment.
    setReasoning.innerHTML = "";
    const add = function (value, label) {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      setReasoning.appendChild(option);
    };
    add("auto", t("set.reasoning.auto"));
    if (preset.can_disable !== false) add("off", t("set.reasoning.off"));
    (preset.efforts || []).forEach(function (effort) {
      add(effort, t("reasoning.tierOn", { tier: t("effort." + effort) || effort }));
    });
    const supported = (preset.efforts || []).concat(["auto", "off"]);
    setReasoning.value = supported.indexOf(preset.default_effort) !== -1 ? preset.default_effort : "auto";
  }
}
function vendorOrderList() {
  return vendorCatalogOrder || VENDOR_ORDER_FALLBACK;
}

// v1.0.113: the old renderer iterated ONLY the built-in vendor order, so a
// profile whose vendor was not in that array (a new [[vendors]] preset, a
// relay, an unrecognised host) was fetched but never appended to the DOM —
// exactly the "I added a model and it does not appear" report. Known vendors
// keep their curated order; everything else is appended alphabetically.
function orderedVendorKeys(groups) {
  const order = vendorOrderList() || [];
  const known = order.filter(function (v) { return groups[v] && groups[v].length; });
  const extra = Object.keys(groups).filter(function (v) { return known.indexOf(v) === -1; }).sort();
  return known.concat(extra);
}

// The stored profile.vendor can be stale (older builds mis-bucketed Qwen as
// GLM). Re-derive it from the base URL when possible so existing profiles are
// grouped correctly without needing to be re-saved.
function effectiveVendor(p) {
  const g = guessVendor((p && p.base_url) || "");
  if (g && g !== "custom") return g;
  return (p && p.vendor) || "custom";
}

function updateProfileReasoning(p, mode) {
  fetch(apiUrl("/api/profiles"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: "add", profile: { name: p.name, reasoning: mode } }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (!data.ok) showError(data.message || data.error);
    else renderProfileManage();
  }).catch(function (e) { showError("Update failed: " + e.message); });
}

function deleteProfile(name) {
  fetch(apiUrl("/api/profiles"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ action: "delete", profile: { name: name } }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (data.ok) { renderProfileManage(); loadProfiles(); }
    else showError(data.message || data.error);
  }).catch(function (e) {   showError("Delete failed: " + e.message); });
}

// Load a saved profile into the "add/edit model" form (top of the pane) so the
// user can adjust it - e.g. context length - then press "save as new model" to update
// it in place (same name = update).
function editProfileToForm(p) {
  if (!p) return;
  if (setModelName) setModelName.value = p.name || "";
  if (setBaseUrl) setBaseUrl.value = p.base_url || "";
  if (setApiKey) {
    setApiKey.value = "";
    setApiKey.placeholder = p.api_key ? "blank = keep current key" : "no key";
  }
  if (setModel) setModel.value = p.model || "";
  if (setVendor) setVendor.value = p.vendor || "";
  if (setThinkingWire) setThinkingWire.value = p.thinking_wire || "";
  if (setContext) setContext.value = (p.context_window != null && p.context_window > 0) ? p.context_window : "";
  if (setReasoning) {
    const m = p.reasoning, ef = p.effort;
    let val = "auto";
    if (m === "off") val = "off";
    else if (m === "on") val = (["low", "medium", "high", "max"].indexOf(ef) >= 0) ? ef : "high";
    setReasoning.value = val;
  }
  if (setVision) setVision.checked = !!p.vision;
  if (setVideo) setVideo.checked = !!p.video;
  if (setAudio) setAudio.checked = !!p.audio;
  // v1.0.113: the API dialect and local residency are profile fields now.
  if (setWireApi) setWireApi.value = effectiveWire(p);
  // v5.2.2: opening the edit sheet must not flash the Model name field. The
  // sheet already opens with that field at the top, and the legacy highlight
  // (form-flash class + 1.3s removal timer, meant for the old flat settings
  // form) read as the model name suddenly lighting up and then fading out.
  addProfileNote(t("profile.loadedForEdit", { name: p.name }));
}

function guessVendor(base) {
  const b = (base || "").toLowerCase();
  // The backend catalog (including user presets) is authoritative. Legacy
  // needle checks below are only an offline fallback, never an override.
  if (vendorCatalogHosts) {
    for (let i = 0; i < vendorCatalogHosts.length; i++) {
      if (b.indexOf(vendorCatalogHosts[i].host) !== -1) return vendorCatalogHosts[i].id;
    }
  }
  // Order: most specific hosts first, generic last.
  if (b.indexOf("deepseek") !== -1) return "deepseek";
  if (b.indexOf("dashscope") !== -1 || b.indexOf("aliyuncs") !== -1) return "qwen";
  if (b.indexOf("bigmodel") !== -1 || b.indexOf("zhipu") !== -1 || b.indexOf("glm") !== -1 || b.indexOf("z.ai") !== -1) return "glm";
  if (b.indexOf("moonshot") !== -1 || b.indexOf("kimi") !== -1) return "kimi";
  if (b.indexOf("volces") !== -1 || b.indexOf("ark.cn-beijing") !== -1 || b.indexOf("doubao") !== -1) return "doubao";
  if (b.indexOf("hunyuan") !== -1 || b.indexOf("tencentcloudapi") !== -1 || b.indexOf("tencent") !== -1) return "hunyuan";
  if (b.indexOf("baidubce") !== -1 || b.indexOf("qianfan") !== -1 || b.indexOf("wenxin") !== -1) return "qianfan";
  if (b.indexOf("xfyun") !== -1 || b.indexOf("xinghuo") !== -1 || b.indexOf("spark") !== -1) return "spark";
  if (b.indexOf("baichuan") !== -1) return "baichuan";
  if (b.indexOf("lingyiwanwu") !== -1 || b.indexOf("01.ai") !== -1 || b.indexOf("/yi-") !== -1) return "yi";
  if (b.indexOf("stepfun") !== -1 || b.indexOf("step.ai") !== -1) return "stepfun";
  if (b.indexOf("minimaxi") !== -1 || b.indexOf("minimax") !== -1) return "minimax";
  if (b.indexOf("anthropic") !== -1 || b.indexOf("claude") !== -1) return "anthropic";
  if (b.indexOf("generativelanguage") !== -1 || b.indexOf("googleapis") !== -1 || b.indexOf("gemini") !== -1) return "gemini";
  if (b.indexOf("x.ai") !== -1 || b.indexOf("/grok") !== -1 || b.indexOf("grok") !== -1) return "xai";
  if (b.indexOf("mistral") !== -1) return "mistral";
  if (b.indexOf("groq") !== -1) return "groq";
  if (b.indexOf("together") !== -1) return "together";
  if (b.indexOf("perplexity") !== -1) return "perplexity";
  if (b.indexOf("openrouter") !== -1) return "openrouter";
  if (b.indexOf("siliconflow") !== -1) return "siliconflow";
  // v1.0.61: additional (including niche) OpenAI-compatible vendors.
  if (b.indexOf("cerebras") !== -1) return "cerebras";
  if (b.indexOf("sambanova") !== -1) return "sambanova";
  if (b.indexOf("deepinfra") !== -1) return "deepinfra";
  if (b.indexOf("fireworks") !== -1) return "fireworks";
  if (b.indexOf("nebius") !== -1) return "nebius";
  if (b.indexOf("novita") !== -1) return "novita";
  if (b.indexOf("lambda") !== -1) return "lambda";
  if (b.indexOf("baseten") !== -1) return "baseten";
  if (b.indexOf("hyperbolic") !== -1) return "hyperbolic";
  if (b.indexOf("inference.net") !== -1) return "inference";
  if (b.indexOf("nvidia") !== -1 || b.indexOf("integrate.api.nvidia") !== -1) return "nvidia";
  if (b.indexOf("ai21") !== -1) return "ai21";
  if (b.indexOf("cohere") !== -1) return "cohere";
  if (b.indexOf("upstage") !== -1) return "upstage";
  if (b.indexOf("reka") !== -1) return "reka";
  if (b.indexOf("modelbest") !== -1) return "modelbest";
  if (b.indexOf("internlm") !== -1 || b.indexOf("intern-ai") !== -1) return "internlm";
  if (b.indexOf("ai360") !== -1 || b.indexOf("360.cn") !== -1) return "ai360";
  if (b.indexOf("sensetime") !== -1 || b.indexOf("sensecore") !== -1) return "sensetime";
  if (b.indexOf("aleph-alpha") !== -1) return "alephalpha";
  if (b.indexOf("yandex") !== -1) return "yandex";
  if (b.indexOf("gigachat") !== -1 || b.indexOf("sber") !== -1) return "gigachat";
  if (b.indexOf("naver") !== -1 || b.indexOf("hyperclova") !== -1) return "naver";
  if (b.indexOf("kakao") !== -1) return "kakao";
  if (b.indexOf("clova") !== -1) return "naver";
  // v1.0.63: remaining requested vendors.
  if (b.indexOf("sakana") !== -1) return "sakana";
  if (b.indexOf("liquid.ai") !== -1 || b.indexOf("/lfm") !== -1) return "liquid";
  if (b.indexOf("reflection.ai") !== -1 || b.indexOf("reflection") !== -1) return "reflection";
  if (b.indexOf("watsonx") !== -1 || b.indexOf("ibm.com") !== -1 || b.indexOf("/granite") !== -1) return "ibm";
  if (b.indexOf("tii.ae") !== -1 || b.indexOf("/falcon") !== -1) return "tii";
  if (b.indexOf("allenai") !== -1 || b.indexOf("allen.ai") !== -1 || b.indexOf("olmo") !== -1) return "allenai";
  if (b.indexOf("databricks") !== -1 || b.indexOf("dbrx") !== -1) return "databricks";
  if (b.indexOf("snowflakecomputing") !== -1 || b.indexOf("snowflake") !== -1 || b.indexOf("arctic") !== -1) return "snowflake";
  if (b.indexOf("api.writer.com") !== -1 || b.indexOf("palmyra") !== -1) return "writer";
  if (b.indexOf("inflection") !== -1 || b.indexOf("/pi-") !== -1) return "inflection";
  if (b.indexOf("bytedance") !== -1 || b.indexOf("/seed-") !== -1) return "bytedance";
  if (b.indexOf("xiaomi") !== -1 || b.indexOf("mimo") !== -1) return "xiaomi";
  if (b.indexOf("antgroup") !== -1 || b.indexOf("antgroup.com") !== -1 || b.indexOf("/ling-") !== -1) return "ant";
  if (b.indexOf("minicpm") !== -1 || b.indexOf("openbmb") !== -1) return "minicpm";
  if (b.indexOf("ollama") !== -1 || b.indexOf("11434") !== -1) return "ollama";
  if (b.indexOf("lmstudio") !== -1 || b.indexOf(":1234") !== -1) return "lmstudio";
  if (b.indexOf("vllm") !== -1 || b.indexOf("llama.cpp") !== -1 || b.indexOf(":8080") !== -1 || b.indexOf(":8081") !== -1) return "local";
  if (b.indexOf("openai") !== -1) return "openai";
  return "custom";
}

// v5.2.1: display-name validation shared by add and edit. Returns an empty
// string when the name is usable, otherwise the user-facing reason.
function modelNameProblem(raw) {
  const name = String(raw == null ? "" : raw).trim();
  if (!name) return t("models.nameRequired");
  if (name.length > 120) return t("models.nameTooLong");
  if (/[\u0000-\u001f\u007f]/.test(name)) return t("models.nameInvalid");
  return "";
}

// Save the connection form as one or more named model profiles, then activate
// the last saved one. v1.0.113: supports multi-select from discovery and writes
// the native API wire + local residency.
function addProfile() {
  const base = (setBaseUrl ? setBaseUrl.value : "").trim();
  const key = (setApiKey ? setApiKey.value : "").trim();
  const wire = (setWireApi ? setWireApi.value : "openai") || "openai";
  const typedModel = (setModel ? setModel.value : "").trim();
  const typedName = (setModelName ? setModelName.value : "").trim();
  const picked = Object.keys(DISCOVERED_SELECTED);
  const targets = picked.length ? picked.slice() : (typedModel ? [typedModel] : []);
  if (!targets.length) {
    showError(t("models.needModel"));
    return;
  }
  // v5.2.1: validate the display name before any write. An invalid name is a
  // visible error, never a silent "saved" on the old name.
  if (MODEL_EDIT_NAME || typedName) {
    const problem = modelNameProblem(typedName);
    if (problem) {
      showError(problem);
      return;
    }
  }
  if (!base) {
    showError(t("models.needBase"));
    return;
  }
  const vendor = (setVendor && setVendor.value) || guessVendor(base) || "custom";
  const raw = setReasoning ? setReasoning.value : "auto";
  // P28: low/medium/high/max are effort tiers on top of reasoning=on.
  const effort = ["low", "medium", "high", "max"].indexOf(raw) >= 0 ? raw : "high";
  const reasoning = ["low", "medium", "high", "max"].indexOf(raw) >= 0 ? "on" : raw;
  const vision = !!(setVision && setVision.checked);
  const video = !!(setVideo && setVideo.checked);
  const audio = !!(setAudio && setAudio.checked);
  const ctxRaw = (setContext && setContext.value) ? parseInt(setContext.value, 10) : NaN;
  const single = targets.length === 1 && MODEL_EDIT_NAME;
  // v3.0 R17-B: every save that could not reach the keychain leaves its key in
  // plaintext and says why; the sentence is shown after the batch, not dropped.
  var sealWarnings = [];

  const jobs = targets.map(function (id, idx) {
    const meta = DISCOVERED[id] || {};
    let name;
    if (single) name = typedName;
    else if (targets.length === 1) name = typedName || id;
    else name = (typedName ? typedName + " · " : vendorLabel(vendor) + " · ") + id;
    const payload = {
      name: name, vendor: vendor, base_url: base, api_key: key, model: id,
      reasoning: reasoning, effort: effort, vision: !!meta.vision || vision,
      video: video, audio: audio,
      thinking_wire: (setThinkingWire ? setThinkingWire.value : ""),
      wire_api: wire,
    };
    // v5.2.1: editing under a new display name is a rename. The old code always
    // submitted MODEL_EDIT_NAME, so the name the user typed was discarded.
    if (single && name !== MODEL_EDIT_NAME) payload.rename_from = MODEL_EDIT_NAME;
    const ctx = (!isNaN(ctxRaw) && ctxRaw > 0) ? ctxRaw : (meta.context_window || 0);
    if (ctx > 0) payload.context_window = ctx;
    // Return a THUNK: requests must run one after another (each POST rewrites
    // config.toml and reloads providers; parallel writes can drop a profile).
    return function () {
      return fetch(apiUrl("/api/profiles"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action: "add", profile: payload }),
      }).then(function (r) { return r.json(); }).then(function (data) {
        if (!data || !data.ok) throw new Error((data && (data.message || data.error)) || "save failed");
        if (data.warnings && data.warnings.length) sealWarnings.push(data.warnings[0]);
        return name;
      });
    };
  });

  // Sequential writes: one config save at a time.
  var saved = [];
  var chain = Promise.resolve();
  jobs.forEach(function (job) {
    chain = chain.then(job).then(function (name) { saved.push(name); });
  });
  chain.then(function () {
    if (setApiKey) setApiKey.value = "";
    closeModelModal();
    renderProfileManage();
    loadProfiles();
    var last = saved[saved.length - 1];
    return Promise.resolve(last && switchProfile(last)).then(function () {
      var savedText = t("models.saved", { n: saved.length, name: last });
      showToast(sealWarnings.length ? sealWarnings[0] : savedText, sealWarnings.length ? 9000 : 3000);
    });
  }).catch(function (e) {
    // Partial batch: never pretend nothing happened. Report what is already
    // saved and move the active model to the last successful one.
    if (saved.length) {
      renderProfileManage();
      loadProfiles();
      const last = saved[saved.length - 1];
      try { switchProfile(last); } catch (e2) {}
      showError(t("models.partial", { n: saved.length, err: e.message || String(e) }));
    } else {
      showError(e.message || String(e));
    }
  });
}

// v1.0.57: sub-agent reports are aggregated into ONE collapsible group card in
// the chat stream (previously one artifact card PER sub-agent — N sub-agents
// flooded the chat). Per-sub-agent task / status / duration / report stay
// reachable by expanding the group (or via the header popover + sub-agent
// viewer). The pure model/render logic lives in `subagent_group.js` (tested).
let subAgentGroupEl = null;
let subAgentGroupExpanded = false;

function subAgentGroupLabels() {
  return {
    title: "Sub-agents",
    running: "running",
    done: "done",
    cancelled: "stopped",
    // v3.0.3 R27: records that name no conversation are NOT part of this card
    // (they live in the popover 未知会话 row), so there is no unknown section.
    open: t("report.open") || "Open",
    empty: "No sub-agents",
  };
}

// Render / update the single group card from the live sub-agent items.
// `create` = true allows creating it (on a report event); false only updates an
// existing card (poll ticks must not resurrect a stale session's card).
function renderSubAgentGroupCard(create) {
  if (typeof SubAgentGroup === "undefined" || !messageListEl) return;
  const model = SubAgentGroup.buildModel(subAgentLiveItems);
  if (!model.total) return;
  if (!subAgentGroupEl && create === false) return;
  const html = SubAgentGroup.renderGroupBody(model, {
    collapsed: !subAgentGroupExpanded,
    labels: subAgentGroupLabels(),
  });
  const tmp = document.createElement("div");
  tmp.innerHTML = html;
  const fresh = tmp.firstElementChild;
  if (!fresh) return;
  if (subAgentGroupEl && subAgentGroupEl.parentNode) {
    subAgentGroupEl.parentNode.replaceChild(fresh, subAgentGroupEl);
  } else {
    messageListEl.appendChild(fresh);
  }
  subAgentGroupEl = fresh;
  const head = fresh.querySelector(".sa-group-head");
  if (head) head.addEventListener("click", function () {
    subAgentGroupExpanded = !subAgentGroupExpanded;
    renderSubAgentGroupCard(true);
  });
  fresh.querySelectorAll(".sa-group-open").forEach(function (btn) {
    btn.addEventListener("click", function (e) {
      e.stopPropagation();
      const id = btn.getAttribute("data-id");
      let match = null;
      subAgentLiveItems.forEach(function (s) { if (s.task_id === id) match = s; });
      if (match && match.report_path) {
        openReport(match.report_path, "Sub-agent report");
      }
    });
  });
  scrollToBottom();
}

// P12 task 3 (v1.0.57): a finished sub-agent report now updates the aggregated
// group card instead of appending its own artifact card. The report path is
// already attached to the live item server-side, so a refresh is enough.
function renderSubAgentReport(evt) {
  currentAssistantBubble = null;
  renderSubAgentGroupCard(true);
}

function openReport(path, title) {
  if (!path) return;
  if (reportTitle) reportTitle.textContent = title || "Report";
  openDrawer(reportDrawer);
  if (reportBody) reportBody.innerHTML = '<div class="report-loading">' + (t("report.loading") || "Loading…") + "</div>";
  fetch(apiUrl("/api/files/content?path=" + encodeURIComponent(path)))
    .then(function (r) { return r.json(); })
    .then(function (data) {
      if (data.ok && reportBody) {
        reportBody.innerHTML = renderMarkdown(data.content || "");
      } else if (reportBody) {
        // v1.0.77: `error` is the machine code ("not_found"), `message` is the
        // human sentence. Showing the code first made every failed preview read
        // as a bare "not_found" with no clue what went wrong.
        reportBody.textContent = (data.message || data.error) || "Could not open this file";
      }
    })
    .catch(function (e) {
      if (reportBody) reportBody.textContent = t("common.loadFailed", { msg: e.message });
    });
}

function collapseThinkingLine() {
  if (!currentAssistantBubble) return;
  const el = currentAssistantBubble.querySelector(".ref-think");
  if (!el || el.dataset.collapsed === "1") return;
  const start = Number(el.dataset.start || 0) || thinkingStart;
  const secs = start ? Math.max(0, Math.round((Date.now() - start) / 1000)) : 0;
  const label = secs > 0 ? t("thought", { s: secs }) : t("thought.saved");
  el.dataset.collapsed = "1";
  el.dataset.expanded = "0";
  el.dataset.full = el._fullText || el.dataset.full || "";
  el.dataset.label = label;
  // v3.0 R6-A: the row no longer ticks, so the seconds are in the tooltip.
  el.title = secs > 0 ? t("thought.expand") + " · " + secs + "s" : t("thought.expand");
  // v3.0 R7-0: the thought is now a settled block of this turn, so the group
  // header below it counts it (a header that ignored thinking said
  // "执行 3 条命令" for a turn that thought twice).
  if (typeof refreshGroupHeadsInTurn === "function") refreshGroupHeadsInTurn(el);
  el.classList.add("collapsing");
  const fromH = el.offsetHeight || 0;
  const toH = 22; // one line of the collapsed label
  el.style.height = fromH + "px";
  el.style.overflow = "hidden";
  el.style.willChange = "height";
  // Keep the wrapped text visible while the shutter closes, then swap to the
  // one-line label — swapping first would collapse a paragraph into a single
  // clipped nowrap line and kill the effect.
  springCollapseHeight(el, fromH, toH, function () {
    if (el._streamInnerRaf) { cancelAnimationFrame(el._streamInnerRaf); el._streamInnerRaf = 0; }
    el.textContent = label;
    el.classList.remove("expanded", "collapsing");
    el.classList.add("collapsed");
    el.style.height = "";
    el.style.overflow = "";
    el.style.willChange = "";
  });
  thinkToggle(el);
  thinkingStart = 0;
}
