// v5.3.1 (frontend split): the approval prompt subsystem.
//
// One approval row for the transcript, the request handler, the floating
// prompt and the keyboard shortcuts (Enter allows, Esc refuses; IME-guarded)
// live in their own slice so app-chat.js stays inside the 4000-line P1
// budget. This is a classic script: it shares the one global scope with the
// other slices and is loaded before app-chat.js, which calls into it.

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
    // v5.3.1 (T07): the backend ships the one-sentence explanation with the
    // card (ApprovalView.risk_explanation); a row that predates the field
    // falls back to the local table below.
    riskExplanation: a.risk_explanation || riskExplanationFor(a.risk_class),
    rememberText: t("approval.remember"),
    disabled: !a.approval_id || Number(a.expires_at || 0) * 1000 < Date.now(),
  };
}

// v5.3.1 (T07): the local fallback for rows rendered before the backend
// started shipping risk_explanation. Keys match close-core's risk classes
// and gate labels.
function riskExplanationFor(cls) {
  const TABLE = {
    deletion: "Files or directories are removed; what is gone may not come back.",
    registry: "Registry changes persist system-wide and can affect every user of this machine.",
    batch_deletion: "Many paths are removed in one call; a wrong pattern can take files you wanted to keep.",
    system_dir: "The target is under an OS-managed directory; writes there can break the system for every user.",
    exfiltration: "The command sends local data to another host; whatever leaves this machine is in the receiver's hands.",
    destructive_shell: "The command can overwrite or wipe data in one step, with no way back.",
    git_destructive: "Force pushes, hard resets and branch deletes can drop commits that only existed here.",
    package_install: "Installing a package runs its install scripts with this user's privileges.",
    persistence: "The change survives a reboot and runs again later, even when nobody is watching.",
    injection: "The model received text that looks like an embedded instruction; the call may not do what you intended.",
    undecidable: "No rule cleared this call; read the arguments before you decide.",
    judged: "No rule cleared this call; read the arguments before you decide.",
    judge_timeout: "No rule cleared this call; read the arguments before you decide.",
    sandbox_escalation: "The call needs more than the current sandbox allows; approving runs it with wider access.",
    guard_ask: "A permission guard could not clear this call on its own; read the arguments before you decide.",
  };
  return TABLE[cls] || "";
}

function approvalRemaining(expiresAt) {
  const left = Number(expiresAt || 0) * 1000 - Date.now();
  if (!expiresAt || left <= 0) return t("approval.expired");
  const mins = Math.ceil(left / 60000);
  return t("approval.remaining", { m: mins });
}

function sendApproval(decision, approvalId, box, onDone, remember) {
  const card = box && box.parentElement;
  const finish = function (ok, label) { if (typeof onDone === "function") onDone(ok, label); };
  if (!approvalId) {
    if (card) CloseToolCard.approvalFailed(card, t("approval.invalid"));
    finish(false, t("approval.invalid"));
    return;
  }
  const payload = { approval_id: approvalId, decision: decision };
  // v5.3.1 (T07): the remember tick rides along when set; the server stores
  // the choice as a local rule and the gate answers the next identical call
  // without a card.
  if (remember) payload.remember = true;
  fetch(apiUrl("/api/approve"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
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
    onDecision: function (b, id, d, remember) {
      sendApproval(d, id, b, function (ok) {
        if (ok) { decidedApprovalIds.add(String(id)); hideApprovalFloat(id); }
      }, remember);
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
    // v5.3.1 (T07): the risk explanation and the remember box.
    risk: document.getElementById("approval-float-risk"),
    remember: document.getElementById("approval-float-remember"),
    rememberRow: document.getElementById("approval-float-remember-row"),
    rememberText: document.getElementById("approval-float-remember-text"),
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
/// composer was at 792, on top of the approval card's own Allow once button, so a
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
  if (els.risk) {
    els.risk.textContent = spec.riskExplanation || "";
    els.risk.classList.toggle("hidden", !spec.riskExplanation);
  }
  if (els.remember) els.remember.checked = false;
  if (els.rememberText) {
    els.rememberText.textContent = spec.rememberText || t("approval.remember");
  }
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

function decideApprovalFloat(decision, remember) {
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
  const wantRemember = remember === undefined
    ? !!(els.remember && els.remember.checked)
    : !!remember;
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
  if (els.approve) els.approve.addEventListener("click", function () {
    decideApprovalFloat("approve", !!(els.remember && els.remember.checked));
  });
  if (els.deny) els.deny.addEventListener("click", function () {
    decideApprovalFloat("deny", !!(els.remember && els.remember.checked));
  });
  // v3.0 R13-C-2: no resize or observer work is needed any more. The bar is laid
  // out inside #composer, so the browser keeps it above the input by itself —
  // there is no computed position left to go stale.
})();

// v5.3.1 (T07): Enter allows, Esc refuses, the way the terminal card answers.
// The keys act only when a prompt is actually pending and the user has not
// focused something else (a text field, a drawer input): the active element
// must be the page itself or part of the pending prompt. IME-guarded — during
// a composition Enter confirms a candidate and Esc cancels it, and neither is
// an answer. This is parity with app.rs Mode::Approval, not a shortcut
// system: the mouse path above stays the first-class interaction.
(function wireApprovalKeys() {
  function editable(target) {
    if (!target || !target.tagName) return false;
    if (target.isContentEditable) return true;
    const tag = String(target.tagName).toUpperCase();
    if (tag === "TEXTAREA" || tag === "SELECT") return true;
    if (tag === "INPUT") {
      const type = String(target.type || "text").toLowerCase();
      // A checkbox IS the remember tick; pressing keys on it must still
      // answer the card. Everything else is a text field.
      return type !== "checkbox" && type !== "button" && type !== "radio";
    }
    return false;
  }
  function ownAnswer(target) {
    const els = approvalFloatEls();
    if (els && els.box && els.box.contains(target)) return true;
    return target === document.body || target === document.documentElement || !target;
  }
  document.addEventListener("keydown", function (e) {
    // Shared IME guard (ime_guard.js): composition keys belong to the candidate window.
    if (typeof isImeEvent === "function" ? isImeEvent(e) : (e && (e.isComposing || e.keyCode === 229))) return;
    if (e.key !== "Enter" && e.key !== "Escape") return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (editable(e.target) || !ownAnswer(e.target)) return;

    const els = approvalFloatEls();
    const floatActive = els && els.box && !els.box.classList.contains("hidden")
      && els.box.dataset.busy !== "1";
    if (floatActive) {
      e.preventDefault();
      decideApprovalFloat(
        e.key === "Enter" ? "approve" : "deny",
        !!(els.remember && els.remember.checked),
      );
      return;
    }
    // No float: the newest active card in the transcript answers instead.
    const cards = document.querySelectorAll(".approval-card:not(.disabled)");
    for (let i = cards.length - 1; i >= 0; i--) {
      const box = cards[i];
      if (box.dataset.busy === "1" || typeof box.__closeDecide !== "function") continue;
      if (!(box.offsetWidth || box.offsetHeight || box.getClientRects().length)) continue;
      const cb = box.querySelector(".approval-remember-box");
      e.preventDefault();
      box.__closeDecide(e.key === "Enter" ? "approve" : "deny", !!(cb && cb.checked));
      return;
    }
  }, true);
})();
