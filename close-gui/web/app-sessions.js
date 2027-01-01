// ===== v1.7.0: chat folders =====
// Folders exist ONLY for ordinary conversations (`kind=chat`). The Close list
// stays flat: a dispatched worker is not a project. The server returns the
// folders already ordered (the built-in one first, then by sort/creation), so
// the UI never re-sorts them.

function folderLabel(folder) {
  // The built-in folder is named in the UI, so switching language renames it
  // without rewriting the database row.
  if (folder && folder.id === "default") return t("folder.default");
  return folder && folder.name ? String(folder.name) : "";
}

// v2.2.0: a folder's header counts conversations, not loaded rows.
function folderRowTotal(folderId, fallback) {
  var c = sessionPaging.cursors["folder:" + folderId];
  if (sessionPagedMode() && c && c.total >= 0) return c.total;
  return fallback;
}

function loadFolders() {
  return fetch(apiUrl("/api/folders"))
    .then(function (r) { return r.json(); })
    .then(function (d) {
      foldersCache = (d && d.ok && Array.isArray(d.folders)) ? d.folders : [];
      return foldersCache;
    })
    .catch(function (e) { softFail("loadFolders", e); return foldersCache; });
}

function saveCollapsedFolders() {
  try { localStorage.setItem("sidebar-folders-collapsed", JSON.stringify(collapsedFolders)); }
  catch (e) { /* private mode */ }
}

// ── v3.0 R14-C (D-13): windowed rows ────────────────────────────────────────
// Only the rows inside the viewport (plus a buffer) get DOM nodes; two spacers
// stand in for the rest, so the scrollbar still describes the whole list.
//
// Small folders take the classic path unchanged — under VLIST_MIN_ROWS the DOM
// is exactly what it was before this existed, which keeps every existing UI
// contract test honest and keeps the common case free of machinery.
var VLIST_MIN_ROWS = 60;
var VLIST_BUFFER = 8;
var VLIST_ROW_FALLBACK = 30;

function mountRowWindow(body, rows, keepTicks) {
  body.__vrows = rows;
  body.__vkeep = keepTicks;
  body.__vfirst = -1;
  body.__vlast = -1;
  if (rows.length <= VLIST_MIN_ROWS) {
    body.__voff = true;
    rows.forEach(function (s) { body.appendChild(buildSessionRow(s, keepTicks)); });
    return;
  }
  body.__voff = false;
  var top = document.createElement("div");
  top.className = "vlist-gap";
  var bottom = document.createElement("div");
  bottom.className = "vlist-gap";
  body.insertBefore(top, body.firstChild);
  body.appendChild(bottom);
  body.__vtop = top;
  body.__vbottom = bottom;
  installRowWindowScroll();
  paintRowWindow(body, true);
}

// One passive listener for the whole list, not one per folder. Coalesced into a
// frame so a fast flick repaints once per frame instead of once per event.
var rowWindowBound = false;
function installRowWindowScroll() {
  if (rowWindowBound || !sessionListEl) return;
  rowWindowBound = true;
  var pending = false;
  sessionListEl.addEventListener("scroll", function () {
    if (pending) return;
    pending = true;
    requestAnimationFrame(function () {
      pending = false;
      var bodies = sessionListEl.querySelectorAll("[data-folder-body]");
      for (var i = 0; i < bodies.length; i++) {
        if (bodies[i].__vrows && !bodies[i].__voff) paintRowWindow(bodies[i], false);
      }
    });
  }, { passive: true });
}

function paintRowWindow(body, force) {
  var rows = body.__vrows || [];
  if (!rows.length || !sessionListEl) return;
  var listRect = sessionListEl.getBoundingClientRect();
  var bodyRect = body.getBoundingClientRect();
  // Where the body starts in the list's own scroll coordinates.
  var bodyTop = bodyRect.top - listRect.top + sessionListEl.scrollTop;
  var viewH = sessionListEl.clientHeight || 600;
  var h = body.__vh || VLIST_ROW_FALLBACK;
  var first = Math.floor((sessionListEl.scrollTop - bodyTop) / h) - VLIST_BUFFER;
  if (first < 0) first = 0;
  var visible = Math.ceil(viewH / h) + VLIST_BUFFER * 2;
  var last = first + visible;
  if (last > rows.length) last = rows.length;
  if (!force && first === body.__vfirst && last === body.__vlast) return;
  body.__vfirst = first;
  body.__vlast = last;

  var keepTicks = body.__vkeep;
  var frag = document.createDocumentFragment();
  for (var i = first; i < last; i++) {
    frag.appendChild(buildSessionRow(rows[i], keepTicks));
  }
  // Replace only the rows: the footer sentinel (infinite scroll) and the
  // spacers must survive a repaint.
  var old = body.querySelectorAll(".row-item");
  for (var j = 0; j < old.length; j++) old[j].remove();
  body.__vtop.after(frag);
  body.__vtop.style.height = (first * h) + "px";
  body.__vbottom.style.height = ((rows.length - last) * h) + "px";

  // The first paint is the only chance to learn the real row height.
  if (force) {
    var probe = body.querySelector(".row-item");
    if (probe && probe.offsetHeight > 0) body.__vh = probe.offsetHeight;
  }
}

function renderFolderGroups(sessions, keepTicks) {
  var folders = foldersCache.slice();
  if (!folders.some(function (f) { return f.id === "default"; })) {
    folders.unshift({ id: "default", name: "Default", count: 0, sort: 0 });
  }
  var known = {};
  folders.forEach(function (f) { known[f.id] = true; });
  var byFolder = {};
  sessions.forEach(function (s) {
    var key = s.folder_id || "default";
    // A conversation whose folder was deleted (or an id this client does not
    // know) belongs to the default folder, exactly like the server decides.
    if (!known[key]) key = "default";
    if (!byFolder[key]) byFolder[key] = [];
    byFolder[key].push(s);
  });
  // v3.0.1: with a single (built-in) folder the header is a row that looks
  // empty and exists only to host rename/delete — the user reads it as a stray
  // blank line above the list. Hide it until a second folder exists.
  var onlyDefault = folders.length === 1 && folders[0].id === "default";
  folders.forEach(function (f) {
    var rows = byFolder[f.id] || [];
    // v2.2.0: the header counts what the folder HOLDS (the server's COUNT(*)),
    // not what happens to be paged in so far.
    if (!onlyDefault) {
      sessionListEl.appendChild(buildFolderHead(f, folderRowTotal(f.id, rows.length)));
    }
    var body = document.createElement("div");
    body.className = "folder-body";
    body.setAttribute("data-folder-body", f.id);
    if (!onlyDefault && collapsedFolders[f.id]) body.classList.add("collapsed");
    if (!rows.length) {
      // v2.0: the same quiet shape as the other empty states, kept inline so it
      // sits at the folder's own indent instead of centring inside the list.
      var empty = emptyStateNode("folder", t("folder.empty"));
      empty.classList.add("folder-empty", "empty-inline");
      body.appendChild(empty);
    } else {
      // v3.0 R14-C (D-13): a big folder renders a WINDOW of its rows, not all
      // of them. With 1,000+ rows in the DOM the list scrolled at 29-34 fps
      // with an 83-100 ms worst frame; the cost was the rows, not the scroll.
      mountRowWindow(body, rows, keepTicks);
    }
    // v2.2.0: each folder pages on its own cursor, so its "load more" sentinel
    // sits at the end of that folder and expanding/collapsing it changes which
    // folder is being paged — switching folders never resets another folder.
    var foot = sessionPageFooter("folder:" + f.id);
    if (foot) body.appendChild(foot);
    sessionListEl.appendChild(body);
  });
}

function folderActionButton(label, cls, fn) {
  var b = document.createElement("button");
  b.type = "button";
  b.className = "folder-act " + cls;
  b.textContent = label;
  b.title = label;
  b.addEventListener("click", fn);
  // The header is a role="button" of its own; a key pressed on an action must
  // not also toggle the folder.
  b.addEventListener("keydown", function (e) { e.stopPropagation(); });
  return b;
}

function buildFolderHead(folder, count) {
  var head = document.createElement("div");
  head.className = "folder-head";
  head.setAttribute("data-folder", folder.id);
  head.setAttribute("role", "button");
  head.tabIndex = 0;
  var open = !collapsedFolders[folder.id];
  head.setAttribute("aria-expanded", open ? "true" : "false");
  if (!open) head.classList.add("collapsed");
  var chev = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  chev.setAttribute("class", "ic sm chev");
  chev.innerHTML = '<use href="#i-chevron-down"/>';
  head.appendChild(chev);
  var name = document.createElement("span");
  name.className = "folder-name";
  name.textContent = folderLabel(folder);
  head.appendChild(name);
  var num = document.createElement("span");
  num.className = "folder-count";
  num.textContent = String(count);
  head.appendChild(num);
  var actions = document.createElement("span");
  actions.className = "folder-actions";
  actions.appendChild(folderActionButton(t("folder.rename"), "folder-rename", function (e) {
    e.stopPropagation();
    openFolderInput({ mode: "rename", folder: folder, anchor: head });
  }));
  // The built-in folder can be RENAMED but never DELETED.
  if (folder.id !== "default") {
    actions.appendChild(folderActionButton(t("folder.delete"), "folder-delete", function (e) {
      e.stopPropagation();
      deleteFolder(folder);
    }));
  }
  head.appendChild(actions);
  var toggle = function () {
    var body = head.nextElementSibling;
    var next = !collapsedFolders[folder.id];
    if (next) collapsedFolders[folder.id] = true; else delete collapsedFolders[folder.id];
    saveCollapsedFolders();
    head.setAttribute("aria-expanded", next ? "false" : "true");
    head.classList.toggle("collapsed", next);
    if (body && body.classList && body.classList.contains("folder-body")) {
      body.classList.toggle("collapsed", next);
      // v3.0.6 (I-67): while the body is collapsed it has no measurable rows, so
      // the row height was never learned and the virtual list sized its spacers
      // with the 30 px fallback. Repaint once the folder is actually visible.
      if (next === false) {
        try { paintRowWindow(body, true); } catch (e) { softFail("sidebar.unfold", e); }
      }
    }
  };
  head.addEventListener("click", toggle);
  head.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    if (e.key !== "Enter" && e.key !== " " && e.key !== "Spacebar") return;
    e.preventDefault();
    toggle();
  });
  return head;
}

function folderFail(err) {
  var code = String((err && err.message) || "");
  if (code.indexOf("duplicate_name") !== -1) showToast(t("folder.dup"), 2600);
  else if (code.indexOf("name_too_long") !== -1) showToast(t("folder.tooLong"), 2600);
  else if (code.indexOf("empty_name") !== -1) showToast(t("folder.empty.name"), 2600);
  else if (code.indexOf("default_folder") !== -1) showToast(t("folder.default.locked"), 2600);
  else { showToast(t("folder.fail"), 2600); softFail("folder", err); }
}

// One JSON call that turns a non-2xx answer into an Error carrying the server's
// error code, so the UI can show the right message.
function folderRequest(path, method, body) {
  var opts = { method: method, headers: { "Content-Type": "application/json" } };
  if (body !== undefined) opts.body = JSON.stringify(body);
  return fetch(apiUrl(path), opts).then(function (r) {
    return r.json().catch(function () { return {}; }).then(function (d) {
      // ApiError serialises as {ok:false, error:"<code>", message:"..."}, so the
      // machine-readable cause is `error`.
      if (!r.ok || !d || d.ok === false) throw new Error((d && (d.error || d.code)) || ("HTTP " + r.status));
      return d;
    });
  });
}

function createFolder(name) {
  return folderRequest("/api/folders", "POST", { name: name })
    .then(function (d) { return loadFolders().then(function () { return d; }); })
    .then(function () { return loadSessions(); })
    .then(function () { showToast(t("folder.created"), 2000); })
    .catch(function (err) { folderFail(err); });
}

function renameFolder(folder, name) {
  if (!folder) return Promise.resolve();
  return folderRequest("/api/folders/" + encodeURIComponent(folder.id), "PATCH", { name: name })
    .then(function () { return loadFolders(); })
    .then(function () { renderSessions(sessionsCache); })
    .catch(function (err) { folderFail(err); });
}

function deleteFolder(folder) {
  if (!folder || folder.id === "default") return;
  folderRequest("/api/folders/" + encodeURIComponent(folder.id), "DELETE")
    .then(function () {
      // The server moves the conversations in this folder back to the default
      // one; deleting a folder never deletes a conversation.
      return loadFolders().then(function () { return loadSessions(); });
    })
    .catch(function (err) { folderFail(err); });
}

function moveSessionToFolder(session, folderId) {
  if (!session) return;
  folderRequest("/api/sessions/" + encodeURIComponent(session.id) + "/folder", "POST",
    { folder_id: folderId || "" })
    .then(function () { return loadFolders().then(function () { return loadSessions(); }); })
    .catch(function (err) { folderFail(err); });
}

// The folder input popover (create + rename). NEVER window.prompt.
var folderPopState = null;

function placePopover(pop, anchor) {
  if (!pop) return;
  if (!anchor || !anchor.getBoundingClientRect) {
    pop.style.left = "50%"; pop.style.top = "120px";
    pop.style.transform = "translateX(-50%)";
    return;
  }
  pop.style.transform = "none";
  var r = anchor.getBoundingClientRect();
  var w = pop.offsetWidth || 220;
  var h = pop.offsetHeight || 110;
  var left = Math.min(Math.max(8, r.left), Math.max(8, window.innerWidth - w - 8));
  var top = r.bottom + 6;
  if (top + h > window.innerHeight - 8) top = Math.max(8, r.top - h - 6);
  pop.style.left = left + "px";
  pop.style.top = top + "px";
}

function openFolderInput(opts) {
  var pop = document.getElementById("folder-pop");
  var input = document.getElementById("folder-pop-input");
  var title = document.getElementById("folder-pop-title");
  if (!pop || !input) return;
  folderPopState = opts || { mode: "create" };
  if (title) {
    title.textContent = folderPopState.mode === "rename" ? t("folder.rename") : t("folder.new");
  }
  input.value = folderPopState.mode === "rename" && folderPopState.folder
    ? folderLabel(folderPopState.folder) : "";
  input.setAttribute("placeholder", t("folder.name.ph"));
  pop.classList.remove("hidden");
  placePopover(pop, folderPopState.anchor);
  requestAnimationFrame(function () { input.focus(); input.select(); });
}

function closeFolderInput() {
  var pop = document.getElementById("folder-pop");
  if (pop) pop.classList.add("hidden");
  folderPopState = null;
}

function submitFolderInput() {
  var input = document.getElementById("folder-pop-input");
  if (!input) return;
  var name = String(input.value || "").trim();
  var state = folderPopState;
  if (!name) { input.focus(); showToast(t("folder.empty.name"), 2000); return; }
  if (name.length > 40) { input.focus(); showToast(t("folder.tooLong"), 2000); return; }
  closeFolderInput();
  if (state && state.mode === "rename") renameFolder(state.folder, name);
  else createFolder(name);
}

function initFolders() {
  var btn = document.getElementById("new-folder-btn");
  if (btn) btn.addEventListener("click", function (e) {
    e.stopPropagation();
    openFolderInput({ mode: "create", anchor: btn });
  });
  var ok = document.getElementById("folder-pop-ok");
  if (ok) ok.addEventListener("click", function (e) { e.stopPropagation(); submitFolderInput(); });
  var cancel = document.getElementById("folder-pop-cancel");
  if (cancel) cancel.addEventListener("click", function (e) { e.stopPropagation(); closeFolderInput(); });
  var input = document.getElementById("folder-pop-input");
  if (input) input.addEventListener("keydown", function (e) {
    if (typeof isImeEvent === "function" && isImeEvent(e)) return;
    if (e.key === "Enter") { e.preventDefault(); submitFolderInput(); }
    if (e.key === "Escape") {
      e.preventDefault();
      var back = folderPopState && folderPopState.anchor;
      closeFolderInput();
      if (back && back.focus) back.focus();
    }
  });
  document.addEventListener("click", function (e) {
    var pop = document.getElementById("folder-pop");
    if (!pop || pop.classList.contains("hidden")) return;
    if (pop.contains(e.target)) return;
    if (btn && btn.contains(e.target)) return;
    closeFolderInput();
  });
}

// v1.7.0: the sidebar's Close entry opens the Close LIST. It never silently
// opens an existing conversation, and it only CREATES one when the list is
// empty (creating a Close conversation lives in "New task → Close").
function openCloseList() {
  // v5.1.1: the legacy Close mode list is retired in the GUI; the Atelier
  // workspace is its replacement entry and no Close conversation is created.
  if (window.CloseMissions && typeof window.CloseMissions.open === "function") {
    window.CloseMissions.open();
    return true;
  }
  if (window.SidebarIA && typeof window.SidebarIA.openAtelier === "function") {
    window.SidebarIA.openAtelier();
    return true;
  }
  return false;
}

// v1.0.96: pin / unpin from the sidebar. One PATCH, then a re-render — the
// backend sorts pinned first, so the list reorders itself.
function togglePinSession(s) {
  const body = { pinned: !s.pinned };
  fetch(apiUrl("/api/sessions/" + encodeURIComponent(s.id)), {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body)
  })
    .then(function (r) { return r.ok ? r.json() : Promise.reject(new Error("HTTP " + r.status)); })
    .then(function () { return loadSessions(); })
    .catch(function (e) { softFail("pin-session", e); });
}

// v1.0.59: rename a session (PATCH /api/sessions/:id) — wired to the previously
// unused backend route. v1.0.61: custom in-app dialog (no window.prompt).
function renameSession(s) {
  if (!renameModal || !renameInput) return;
  pendingRenameSession = s;
  renameInput.value = s.title || "";
  renameModal.classList.remove("hidden");
  requestAnimationFrame(function () {
    renameInput.focus();
    renameInput.select();
  });
}
function closeRenameModal() {
  if (renameModal) renameModal.classList.add("hidden");
  pendingRenameSession = null;
}
function saveRename() {
  const s = pendingRenameSession;
  if (!s || !renameInput) return;
  const title = (renameInput.value || "").trim();
  if (!title) {
    renameInput.focus();
    showToast(t("session.rename.empty"), 1600, true);
    return;
  }
  if (title === s.title) { closeRenameModal(); return; }
  fetch(apiUrl("/api/sessions/" + encodeURIComponent(s.id)), {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ title: title }),
  }).then(function (r) { return r.json(); }).then(function (data) {
    if (data && data.ok === false) {
      showError(data.message || data.error || t("session.renameFailed"));
      return;
    }
    s.title = title;
    if (sessionsCache) renderSessions(sessionsCache);
    closeRenameModal();
    showToast(t("session.renamed"), 1500);
  }).catch(function (e) {
    showError(t("session.renameFailed") + ": " + e.message);
  });
}

// P17 task 3: confirm-delete modal for a session.
let pendingDeleteId = null;
let pendingConfirmAction = null;
// v1.0.63: one custom confirm dialog for EVERY destructive action (session,
// batch delete, tool delete). No native window.confirm anywhere.
function openConfirmModal(opts) {
  opts = opts || {};
  pendingConfirmAction = typeof opts.action === "function" ? opts.action : null;
  if (modalTitle) modalTitle.textContent = opts.title || "Confirm action";
  if (modalBody) modalBody.textContent = opts.body || "";
  if (modalConfirm) {
    modalConfirm.textContent = opts.confirmLabel || t("modal.delete");
    modalConfirm.className = "btn-secondary" + (opts.destructive === false ? "" : " destructive");
  }
  if (confirmModal) confirmModal.classList.remove("hidden");
}
function openDeleteModal(session) {
  pendingDeleteId = session.id;
  pendingConfirmAction = null;
  if (confirmModal) {
    if (modalTitle) modalTitle.textContent = t("session.delete");
    if (modalBody) modalBody.textContent = t("session.delete.confirm", { title: session.title });
    if (modalConfirm) {
      modalConfirm.textContent = t("modal.delete");
      modalConfirm.className = "btn-secondary destructive";
    }
    confirmModal.classList.remove("hidden");
  }
}
function closeDeleteModal() {
  if (confirmModal) confirmModal.classList.add("hidden");
  pendingDeleteId = null;
  pendingConfirmAction = null;
}
function runModalConfirm() {
  const action = pendingConfirmAction;
  if (action) {
    pendingConfirmAction = null;
    action();
    return;
  }
  confirmDeleteSession();
}
// P31: session multi-select (batch delete).
const sessionMultiBtn = document.getElementById("session-multi-btn");
const sessionDelSelectedBtn = document.getElementById("session-del-selected-btn");
const sessionMultiBar = document.getElementById("session-multi-bar");
const sessionSelectAll = document.getElementById("session-select-all");
const sessionSelectedCount = document.getElementById("session-selected-count");
const sessionMultiCancel = document.getElementById("session-multi-cancel");
let sessionMultiMode = false;

function selectedSessionIds() {
  const ids = [];
  const boxes = document.querySelectorAll(".session-check:checked");
  boxes.forEach(function (b) { ids.push(b.dataset.id); });
  return ids;
}
function updateSessionSelectedCount() {
  const n = selectedSessionIds().length;
  if (sessionSelectedCount) sessionSelectedCount.textContent = t("session.selectedCount", { n: n });
  if (sessionDelSelectedBtn) {
    sessionDelSelectedBtn.classList.toggle("hidden", n === 0);
    sessionDelSelectedBtn.disabled = n === 0;
  }
  syncSessionCheckAll();
}
function syncSessionCheckAll() {
  if (!sessionSelectAll) return;
  const boxes = document.querySelectorAll(".session-check");
  const all = Array.prototype.filter.call(boxes, function (b) { return !b.disabled; });
  if (all.length === 0) { sessionSelectAll.checked = false; sessionSelectAll.disabled = true; return; }
  const checked = Array.prototype.filter.call(all, function (b) { return b.checked; });
  sessionSelectAll.checked = all.length === checked.length;
  sessionSelectAll.disabled = false;
}
function setSessionMultiMode(on) {
  sessionMultiMode = on;
  document.body.classList.toggle("session-multi-mode", on);
  if (sessionMultiBar) sessionMultiBar.classList.toggle("hidden", !on);
  if (sessionMultiBtn) {
    sessionMultiBtn.classList.toggle("hidden", on);
    sessionMultiBtn.textContent = on ? t("modal.cancel") : t("session.batch");
  }
  if (on) {
    if (sessionSelectAll) sessionSelectAll.checked = false;
  } else {
    const boxes = document.querySelectorAll(".session-check:checked");
    boxes.forEach(function (b) { b.checked = false; });
  }
  updateSessionSelectedCount();
}
if (sessionMultiBtn) sessionMultiBtn.addEventListener("click", function () { setSessionMultiMode(!sessionMultiMode); });
if (sessionMultiCancel) sessionMultiCancel.addEventListener("click", function () { setSessionMultiMode(false); });
if (sessionSelectAll) sessionSelectAll.addEventListener("change", function () {
  const boxes = document.querySelectorAll(".session-check");
  boxes.forEach(function (b) { b.checked = sessionSelectAll.checked; });
  updateSessionSelectedCount();
});
function deleteSelectedSessions(ids) {
  closeDeleteModal();
  // v3.0.6 (I-68): the deleted conversations must not stay in the sub-agent
  // cache for the rest of the session.
  (ids || []).forEach(forgetSubAgentCache);
  Promise.all(ids.map(function (id) {
    return fetch(apiUrl("/api/sessions/" + encodeURIComponent(id)), { method: "DELETE" }).then(function (r) { return r.json(); }).catch(function () { return { ok: false }; });
  })).then(function (results) {
    const ok = results.filter(function (r) { return r.ok || r.deleted; }).length;
    if (ids.indexOf(currentSessionId) >= 0) {
      ++historyLoadToken;
      currentSessionId = null;
      messageListEl.innerHTML = "";
      currentAssistantBubble = null;
      // v3.0.6 (I-59): the paging state belongs to the conversation that is gone.
      historyHasMore = false;
      historyOldestSeq = null;
      renderedMsgIds = new Set();
      setHasMessages(false);
      // v3.0.6 (I-59): adopt the session the server just activated instead of
      // leaving null. With null the next message went to whatever session the
      // backend had auto-activated — a conversation the user was not looking at.
      fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
        if (state && state.active_session_id) {
          currentSessionId = state.active_session_id;
          const s = findSession(state.active_session_id);
          if (s) chatTitleEl.textContent = s.title;
          loadHistory(state.active_session_id);
        }
      }).catch(function () { softFail("adoptActiveSession", null); });
    }
    setSessionMultiMode(false);
    if (ok > 0) { showToast(t("session.deletedCount", { n: ok }), 3000); return loadSessions(); }
    showError(t("session.deleteFailed"));
  });
}
if (sessionDelSelectedBtn) sessionDelSelectedBtn.addEventListener("click", function () {
  const ids = selectedSessionIds();
  if (!ids.length) return;
  openConfirmModal({
    title: "Delete selected sessions",
    body: "Delete " + ids.length + " selected session(s)? This cannot be undone.",
    confirmLabel: t("modal.delete"),
    destructive: true,
    action: function () { deleteSelectedSessions(ids); },
  });
});

function confirmDeleteSession() {
  const id = pendingDeleteId;
  if (!id) return;
  fetch(apiUrl("/api/sessions/" + encodeURIComponent(id)), { method: "DELETE" })
    .then(function (r) { return r.json(); })
    .then(function (data) {
      closeDeleteModal();
      if (data.ok || data.deleted) {
        // v3.0.6 (I-68): release this conversation's cached sub-agent rows.
        forgetSubAgentCache(id);
        if (currentSessionId === id) {
          ++historyLoadToken;
          currentSessionId = null;
          messageListEl.innerHTML = "";
          historyHasMore = false;
          historyOldestSeq = null;
          renderedMsgIds = new Set();
          setHasMessages(false);
          // P27 fix: the backend auto-activates the most recent remaining
          // session; adopt it so the UI doesn't show a stale empty drawer.
          fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
            if (state.active_session_id) {
              currentSessionId = state.active_session_id;
              const s = findSession(state.active_session_id);
              if (s) chatTitleEl.textContent = s.title;
              loadHistory(state.active_session_id);
            }
          }).catch(function (e) { softFail("confirmDeleteSession", e); });
        }
        return loadSessions();
      }
      showError(data.message || data.error);
    })
    .catch(function (e) { closeDeleteModal();   showError("Delete failed: " + e.message); });
}

function newSession() {
  if (typeof window !== "undefined" && window.CloseMissions && typeof window.CloseMissions.leaveAtelierStage === "function") window.CloseMissions.leaveAtelierStage();
  fetch(apiUrl("/api/sessions"), { method: "POST" }).then(function (r) { return r.json(); }).then(function (data) {
    if (data.ok) {
      // Cancel every response belonging to the previous view before clearing it.
      ++historyLoadToken;
      currentSessionId = data.task_id || data.id || null;
      // v5.3.1: the Cruise control follows the conversation the view moved to.
      if (window.CruiseMode && typeof window.CruiseMode.setSession === "function") {
        try { window.CruiseMode.setSession(currentSessionId); } catch (e) {}
      }
      setKindFilter("chat", { silent: true });
      // A brand-new conversation has no list: the panel must disappear, not
      // keep the previous conversation's list.
      syncSessionPanels(currentSessionId || "");
      messageListEl.innerHTML = "";
      currentAssistantBubble = null;
      lastTaskId = null;
      lastSummary = "";
      // v1.0.91 (duplicate first message): the pagination window was left over
      // from the PREVIOUS conversation. `historyHasMore` stayed true and
      // `historyOldestSeq` kept an old seq, so scrolling to the top of a
      // one-message chat fired loadEarlierHistory() with a stale before_id and
      // PREPENDED the very message already on screen -> it rendered twice.
      historyHasMore = false;
      historyOldestSeq = null;
      historyLoading = false;
      renderedMsgIds = new Set();
      chatTitleEl.textContent = t("chat.title");
      setHasMessages(false);
      // v1.3.1: a brand-new conversation has no metrics; the strip disappears.
      applySessionMetrics(null, false);
      // v1.3.2: a new conversation is never the running one — Send, not Stop.
      syncComposerForSession(currentSessionId);
      setMode("do");
      refreshReasoningChip();
      return loadSessions();
    }
    showError(data.message || data.error);
  }).catch(function (err) {
    showError(t("session.create.fail", { err: err.message }));
  });
}

// v1.0.79: stale-response guard for session switching. Each call takes a ticket;
// only the newest ticket is allowed to touch the UI. Without this, clicking A
// then B quickly left the pane showing A (whose response arrived later) under
// B's highlighted row.
var sessionSwitchToken = 0;

function selectSession(sessionId, opts) {
  opts = opts || {};
  if (typeof window !== "undefined" && window.CloseMissions && typeof window.CloseMissions.leaveAtelierStage === "function") window.CloseMissions.leaveAtelierStage();
  closeSubagentDropdown();
  var myToken = ++sessionSwitchToken;
  // Invalidate old full/paginated responses immediately, not only after POST.
  ++historyLoadToken;
  fetch(apiUrl("/api/session/active"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: sessionId }),
  }).then(function (r) { return r.json(); }).then(function () {
    if (myToken !== sessionSwitchToken) return; // a newer click won
    currentSessionId = sessionId;
    // v5.3.1: a switch reads the new conversation's Cruise state at once
    // instead of waiting for the next session tick.
    if (window.CruiseMode && typeof window.CruiseMode.setSession === "function") {
      try { window.CruiseMode.setSession(sessionId); } catch (e) {}
    }
    // R23-A: the sub-agent list belongs to the conversation. Adopt this one's
    // list (or clear it) the moment the switch lands, then ask the server
    // again — the previous conversation's rows must not wait for the next 2s
    // poll to disappear.
    try {
      syncSubAgentSession();
      pollSubAgents(sessionId);
    } catch (e) { softFail("pollSubAgents", e); }
    // v1.5.0: the list follows the conversation you are looking at.
    const chosen = findSession(sessionId);
    if (chosen) {
      setKindFilter(chosen.kind === "close" || chosen.kind === "close_task" ? "close" : "chat", { silent: true });
    }
    // v1.4.0: restore THIS conversation's todo/plan panel (empty chats stay hidden).
    syncSessionPanels(sessionId);
    messageListEl.innerHTML = "";
    renderedMsgIds = new Set();
    currentAssistantBubble = null;
    setHasMessages(false);
    const s = findSession(sessionId);
    if (s) {
      chatTitleEl.textContent = s.title;
      // P19 task 2: restore the per-session mode segment.
      if (s.mode) setMode(s.mode);
    } else if (opts.title) {
      // An archived conversation can be reached from search; it is not in the
      // active sidebar cache, so use the title the search result carried.
      chatTitleEl.textContent = opts.title;
    }
    renderSessions(sessionsCache);
    return loadHistory(sessionId);
  }).catch(function (err) {
    if (myToken !== sessionSwitchToken) return;
    showError(t("switch.fail", { err: err.message }));
  }).then(function () {
    if (myToken !== sessionSwitchToken) return;
    refreshReasoningChip();
    closeDrawer(sessionDrawer);
    if (opts.focusMessageId != null) return revealSearchHit(opts.focusMessageId);
  });
}

// --- history ---
const HISTORY_PAGE = 60; // lazy-load page size for long conversations
let historyOldestSeq = null; // seq of the oldest entry currently rendered
let historyHasMore = false;  // whether older entries still exist on the server
let historyLoading = false;
let historyLoadMoreBtn = null;

// Render a batch of history entries. When `prepend` is true the batch is older
// and goes to the top (used by "load earlier"); otherwise it is the newest tail.
function renderHistoryEntries(entries, prepend) {
  if (!entries || !entries.length) return;
  const frag = document.createDocumentFragment();
  let totalTokens = 0;
  entries = entries.filter(function (e) {
    if (e.id == null) return true;
    const key = String(e.id);
    if (renderedMsgIds.has(key)) return false;
    renderedMsgIds.add(key);
    return true;
  });
  if (!entries.length) return;
  entries.forEach(function (entry) {
    // v1.0.106: EVERY entry is isolated. A single row that cannot be rendered
    // must degrade on its own; it must never take the whole transcript (and with
    // it markdown + thinking blocks) down to the plain-text fallback. That is
    // exactly what one bad chain-of-thought insert did on replay.
    try {
      renderOneHistoryEntry(entry, frag);
    } catch (entryErr) {
      console.warn("history entry failed; rendering a degraded row", entryErr);
      try {
        appendDegradedEntry(frag, entry);
      } catch (degradedErr) {
        console.warn("degraded row also failed; skipping it", degradedErr);
      }
    }
    if (entry.id != null) {
      const node = frag.lastChild;
      if (node && node.setAttribute) node.setAttribute("data-mid", String(entry.id));
    }
    // v3.0 R6-A: the persisted row carries its real timestamp, so a replayed
    // turn can show the same runtime receipt a live one does — without inventing
    // a duration the database never stored.
    const stamp = entry.ts || entry.created_at || entry.at || "";
    if (stamp && frag.lastChild && frag.lastChild.dataset) {
      frag.lastChild.dataset.ts = String(stamp);
    }
    totalTokens += estimateTokens(entry.content || "");
  });
  if (prepend) {
    // Older batch: prepend before the first child (which may be the load-more
    // button). Insert before the button so order stays oldest-first.
    const first = messageListEl.firstChild;
    messageListEl.insertBefore(frag, first);
    historyOldestSeq = entries[0].seq != null ? entries[0].seq : historyOldestSeq;
    // keep the button on top
    if (historyLoadMoreBtn && historyLoadMoreBtn.parentNode) {
      messageListEl.insertBefore(historyLoadMoreBtn, messageListEl.firstChild);
    }
  } else {
    messageListEl.appendChild(frag);
  }
  highlightBlocks(frag);
  enhanceMarkdown(frag);
  if (typeof attachHistoryTurnReceipts === "function") attachHistoryTurnReceipts(frag);
  return totalTokens;
}

/// v3.0 R6-A: one receipt per replayed turn.
///
/// A turn is the run of entries between two user messages. Its span is the real
/// distance between the user message and the last entry the turn wrote — the
/// timestamp the database already holds, not a guess. The rate is left blank:
/// the per-turn rate was never persisted, and a stale session number printed
/// here would be a number that did not come from this turn.
function attachHistoryTurnReceipts(frag) {
  if (!frag || !frag.children) return;
  const nodes = Array.prototype.slice.call(frag.children);
  const isUser = function (n) {
    return !!(n.classList && n.classList.contains("msg") && n.classList.contains("user"));
  };
  const ts = function (n) {
    const v = n && n.dataset ? n.dataset.ts : "";
    const ms = v ? Date.parse(v) : NaN;
    return isFinite(ms) ? ms : 0;
  };
  // A tool row persisted with its own timestamp still dates the turn even when
  // the entry around it carries none.
  const rowEnd = function (n) {
    if (!n || !n.querySelectorAll) return 0;
    const rows = n.dataset && n.dataset.endedAt ? [n] : [];
    Array.prototype.push.apply(rows, n.querySelectorAll("[data-ended-at]"));
    let last = 0;
    rows.forEach(function (r) {
      const v = Number(r.dataset ? r.dataset.endedAt : 0);
      if (v > last) last = v;
    });
    return last;
  };
  const rowStart = function (n) {
    if (!n || !n.querySelectorAll) return 0;
    const rows = n.dataset && n.dataset.startedAt ? [n] : [];
    Array.prototype.push.apply(rows, n.querySelectorAll("[data-started-at]"));
    let first = 0;
    rows.forEach(function (r) {
      const v = Number(r.dataset ? r.dataset.startedAt : 0);
      if (v && (!first || v < first)) first = v;
    });
    return first;
  };
  for (let i = 0; i < nodes.length; i += 1) {
    const open = nodes[i];
    if (!isUser(open)) continue;
    // Idempotent: a second pass over the same container must not stack receipts.
    const next = open.nextElementSibling;
    if (next && next.classList && next.classList.contains("turn-head")) {
      if (typeof CloseActivity !== "undefined" && CloseActivity.attachReplayTurn) CloseActivity.attachReplayTurn(open, next, "");
      continue;
    }
    let start = ts(open);
    let last = 0;
    let j = i + 1;
    while (j < nodes.length && !isUser(nodes[j])) {
      const t2 = ts(nodes[j]) || rowEnd(nodes[j]);
      if (t2 > last) last = t2;
      if (!start) start = rowStart(nodes[j]);
      j += 1;
    }
    let head = null;
    const durText = (start && last > start && typeof CloseToolCard !== "undefined" && CloseToolCard.turnReceiptText)
      ? CloseToolCard.turnReceiptText(last - start) : "";
    if (start && last > start && typeof buildTurnHead === "function") {
      head = buildTurnHead();
      head.classList.add("collapsed");
      const btn = head.querySelector(".turn-head-toggle");
      if (btn) {
        btn.classList.add("collapsed");
        btn.setAttribute("aria-expanded", "false");
      }
      head._label.textContent = durText;
      open.insertAdjacentElement("afterend", head);
    }
    // v5.0: upgrade the receipt into an activity block head. Replayed turns
    // open collapsed by default unless localStorage says the reader expanded
    // this turn (session-independent stable key).
    if (typeof CloseActivity !== "undefined" && CloseActivity.attachReplayTurn) {
      let hasBody = false;
      for (let k = i + 1; k < j; k += 1) {
        const n = nodes[k];
        if (!n) continue;
        if (n.classList && (n.classList.contains("tool-group-body") || n.classList.contains("tool-card"))) { hasBody = true; break; }
        if (n.querySelector && (n.querySelector(".tool-card") || n.querySelector(".ref-think"))) { hasBody = true; break; }
      }
      if (!head && hasBody && typeof buildTurnHead === "function") {
        head = buildTurnHead();
        open.insertAdjacentElement("afterend", head);
      }
      if (head) CloseActivity.attachReplayTurn(open, head, durText);
    }
    i = j - 1;
  }
}

// Render ONE persisted entry into `host`. Kept separate so a throw is scoped to
// that entry (see the per-entry try/catch in renderHistoryEntries).
// v1.6.1: a finished worker folds back into the Close conversation as a
// collapsed card. The persisted text is the source of truth (history replay and
// the CLI read the same row); expanding shows the result, the button opens the
// worker's own session.
function renderCloseFold(text) {
  const lines = String(text).split("\n");
  const head = lines[0].replace("[Close task finished]", "").trim() || t("close.tasks");
  let status = "done";
  let session = "";
  let body = "";
  for (let i = 1; i < lines.length; i += 1) {
    const line = lines[i];
    if (line === "---") { body = lines.slice(i + 1).join("\n"); break; }
    if (line.startsWith("status:")) status = line.slice(7).trim();
    else if (line.startsWith("session:")) session = line.slice(8).trim();
  }
  const d = document.createElement("details");
  d.className = "close-fold";
  const sm = document.createElement("summary");
  const title = document.createElement("span");
  title.className = "close-fold-title";
  title.textContent = head;
  sm.appendChild(title);
  const pill = document.createElement("span");
  pill.className = "close-pill";
  pill.setAttribute("data-status", status);
  pill.textContent = t("close.task." + status, status);
  sm.appendChild(pill);
  if (session) {
    const open = document.createElement("button");
    open.type = "button";
    open.className = "btn-ghost sm close-fold-open";
    open.textContent = t("close.open.session");
    open.addEventListener("click", function (e) {
      e.preventDefault();
      e.stopPropagation();
      if (typeof selectSession === "function") selectSession(session);
    });
    sm.appendChild(open);
  }
  d.appendChild(sm);
  const pre = document.createElement("pre");
  pre.className = "close-fold-body";
  pre.textContent = body.trim() || t("close.brief.empty");
  d.appendChild(pre);
  return d;
}

function renderOneHistoryEntry(entry, host) {
  const raw = String(entry.content || "");
  // v1.6.1: the runtime's completion notification is not a user message; and a
  // finished worker is a folded card, not a plain assistant bubble.
  // v3.0 R4-B: the verdict row the runtime writes at the end of every turn.
  // A renderer that predates the marker shows it as one line of text; this one
  // draws the same closing line the live event drew.
  // v5.0: model narration rows persist as role=system "[narration] <json>" and
  // replay through the same quiet note renderer as the live event.
  if (entry.role === "system" && raw.startsWith("[narration]")) {
    var narr = null;
    try { narr = JSON.parse(raw.slice("[narration]".length)); } catch (eN) { narr = { text: raw.slice("[narration]".length).trim() }; }
    if (narr && typeof CloseActivity !== "undefined" && CloseActivity.renderNarration) {
      CloseActivity.renderNarration(narr, host);
      return;
    }
  }
  if (entry.role === "system" && raw.startsWith("[turn-outcome]")) {
    try {
      const evt = JSON.parse(raw.slice("[turn-outcome]".length));
      if (typeof renderPersistedOutcome === "function" && renderPersistedOutcome(evt, host)) return;
    } catch (e) { /* fall through to the plain text */ }
  }
  if (entry.role === "user" && raw.startsWith("[Close system notice]")) {
    const note = document.createElement("div");
    note.className = "close-system-note";
    note.textContent = raw.replace("[Close system notice]", "").trim();
    host.appendChild(note);
    return;
  }
  if (entry.role === "assistant" && raw.startsWith("[Close task finished]")) {
    host.appendChild(renderCloseFold(raw));
    return;
  }
  if (entry.role === "user") {
    const b = createUserBubbleIn(entry.content || "");
    // v5.0: stable block key for persisted turn-fold state.
    const stampRaw = entry.ts || entry.created_at || entry.at || "";
    const stampMs = stampRaw ? Date.parse(String(stampRaw)) : NaN;
    b.dataset.turnKey = entry.seq != null ? "seq:" + entry.seq : (isFinite(stampMs) ? "ts:" + stampMs : "");
    // v1.0.59: re-show the attached files after a reload / session switch.
    appendAttachmentChips(b, entry.attachments);
    host.appendChild(b);
    return;
  }
  if (entry.role === "tool") {
    // v1.0.104: render straight into the fragment so consecutive replayed tool
    // cards group EXACTLY like the live stream did. The old temp-div shuffle
    // appended every card to an empty container, so `groupToolCard` never saw
    // a previous sibling: a reloaded run of N calls stayed N loose cards while
    // the live run had folded into one group header.
    let replayed = null;
    try {
      replayed = renderToolRef(entry, host);
    } catch (toolErr) {
      console.warn("tool replay row failed; rendering a minimal card", toolErr);
      replayed = appendMinimalToolCard(host, entry);
    }
    // v2.2: a reloaded todo_write / view_task row is the only record of what the
    // plan was, so the strip is rebuilt from it (a strip is never live-only).
    try {
      replayPlanStrip(replayed, entry, host);
    } catch (planErr) {
      console.warn("replayed plan strip failed", planErr);
    }
    return;
  }

  const msg = createAssistantBubbleIn();
  msg._raw = entry.content || "";
  const body = msg.querySelector(".md-body");
  body.innerHTML = renderMarkdown(msg._raw);
  // v1.0.102: a persisted chain-of-thought renders as the same expandable
  // thought block the live stream uses, so a reload keeps it visible.
  if (entry.reasoning && String(entry.reasoning).trim()) {
    const th = document.createElement("div");
    th.className = "ref-think collapsed";
    th.dataset.collapsed = "1";
    th.dataset.full = String(entry.reasoning);
    th.dataset.label = t("thought.saved");
    th.textContent = th.dataset.label;
    th.title = t("thought.expand");
    thinkToggle(th);
    // v1.0.106 BUGFIX: insert relative to the body's REAL parent (.bubble
    // assistant). The old code inserted into the outer `.msg` wrapper, which is
    // not the body's parent, so it threw NotFoundError and the whole transcript
    // reverted to plain text. Live worked only because createAssistantBubble()
    // returns the inner `.bubble` while createAssistantBubbleIn() returns `.msg`.
    const parent = body.parentNode || msg;
    parent.insertBefore(th, body);
  }
  host.appendChild(msg);
}

// Last-resort row: still render markdown and the thinking block where possible,
// so even a failure does not silently strip formatting the user expects.
function appendDegradedEntry(host, entry) {
  if (entry.role === "user") {
    const b = createUserBubbleIn(entry.content || "");
    try { appendAttachmentChips(b, entry.attachments); } catch (e) { /* best effort */ }
    host.appendChild(b);
    return;
  }
  if (entry.role === "tool") {
    appendMinimalToolCard(host, entry);
    return;
  }
  if (entry.role === "assistant" || entry.role == null) {
    const msg = createAssistantBubbleIn();
    const body = msg.querySelector(".md-body");
    const raw = entry.content || "";
    try {
      body.innerHTML = renderMarkdown(raw);
    } catch (e) {
      body.textContent = raw;
    }
    if (entry.reasoning && String(entry.reasoning).trim()) {
      const th = document.createElement("div");
      th.className = "ref-think collapsed";
      th.dataset.collapsed = "1";
      th.dataset.full = String(entry.reasoning);
      th.dataset.label = t("thought.saved");
      th.textContent = th.dataset.label;
      thinkToggle(th);
      (body.parentNode || msg).insertBefore(th, body);
    }
    host.appendChild(msg);
    return;
  }
  appendMinimalToolCard(host, entry);
}

// v1.0.123: a background-job wake-up is injected as a user-role message that
// starts with <system-reminder>. Rendering it as a user bubble would look like
// the user typed it, so it becomes ONE grey system line instead.
function isSystemReminderText(text) {
  const s = String(text || "").replace(/^\s+/, "");
  return s.indexOf("<system-reminder>") === 0 || s.indexOf("[Close system notice]") === 0;
}

function systemNoteLine(text) {
  return String(text || "")
    .replace(/^\s*<system-reminder>/, "")
    .replace(/<\/system-reminder>\s*$/, "")
    .replace(/\s+/g, " ")
    .trim();
}

function createSystemNoteIn(text) {
  const msg = document.createElement("div");
  msg.className = "msg system-note";
  const line = document.createElement("div");
  line.className = "system-note-line";
  line.textContent = systemNoteLine(text);
  msg.appendChild(line);
  return msg;
}

function createUserBubbleIn(text) {
  if (isSystemReminderText(text)) return createSystemNoteIn(text);
  const msg = document.createElement("div");
  msg.className = "msg user";
  const bubble = document.createElement("div");
  bubble.className = "bubble user";
  // v5.3.1 (T08/T09): history and live bubbles render the same way.
  if (window.CloseLocalUx && CloseLocalUx.fillUserText) CloseLocalUx.fillUserText(bubble, text);
  else bubble.textContent = text;
  msg.appendChild(bubble);
  if (typeof appendUserCopyButton === "function") appendUserCopyButton(msg, bubble);
  return msg;
}
function createAssistantBubbleIn() {
  const msg = document.createElement("div");
  msg.className = "msg assistant";
  const bubble = document.createElement("div");
  bubble.className = "bubble assistant";
  const body = document.createElement("div");
  body.className = "md-body";
  bubble.appendChild(body);
  msg.appendChild(bubble);
  return msg;
}

function renderLoadMoreButton() {
  if (historyLoadMoreBtn && historyLoadMoreBtn.parentNode) {
    historyLoadMoreBtn.parentNode.removeChild(historyLoadMoreBtn);
    historyLoadMoreBtn = null;
  }
  if (!historyHasMore) return;
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "btn-ghost sm history-load-more";
  btn.textContent = t("history.loadMore");
  btn.addEventListener("click", function () { loadEarlierHistory(); });
  messageListEl.insertBefore(btn, messageListEl.firstChild);
  historyLoadMoreBtn = btn;
}

function loadEarlierHistory() {
  if (historyLoading || historyOldestSeq == null) return;
  const myToken = historyLoadToken;
  const sessionId = currentSessionId;
  const beforeId = historyOldestSeq;
  historyLoading = true;
  if (historyLoadMoreBtn) historyLoadMoreBtn.textContent = t("history.loading");
  const qs = (sessionId ? "&session=" + encodeURIComponent(sessionId) : "")
    + "&limit=" + HISTORY_PAGE + "&before_id=" + beforeId;
  return fetch(apiUrl("/api/history?" + qs.slice(1)))
    .then(function (r) { return r.json(); })
    .then(function (batch) {
      // A pagination response belongs to both one view generation and one
      // conversation. It must never prepend old rows into a newer conversation.
      if (myToken !== historyLoadToken || sessionId !== currentSessionId) return;
      historyLoading = false;
      batch = batch || [];
      historyHasMore = batch.length >= HISTORY_PAGE;
      if (historyLoadMoreBtn) historyLoadMoreBtn.textContent = t("history.loadMore");
      const container = dialogueEl || messageListEl;
      const prevTop = container ? container.scrollTop : 0;
      const prevHeight = container ? container.scrollHeight : 0;
      if (batch.length) renderHistoryEntries(batch, true);
      renderLoadMoreButton();
      if (messageListEl.firstChild && historyLoadMoreBtn && historyLoadMoreBtn.parentNode) {
        messageListEl.insertBefore(historyLoadMoreBtn, messageListEl.firstChild);
      }
      if (container && container.scrollHeight > prevHeight) {
        container.scrollTop = prevTop + (container.scrollHeight - prevHeight);
      }
      updateScrollBottomBtn();
    })
    .catch(function () {
      if (myToken !== historyLoadToken || sessionId !== currentSessionId) return;
      historyLoading = false;
      if (historyLoadMoreBtn) historyLoadMoreBtn.textContent = t("history.loadMore");
    });
}

// Monotonic view generation plus per-request tool-event buffers. A history
// response is only a snapshot; lifecycle events that arrive while it is in
// flight are replayed after the snapshot, with idempotent card handlers.
let historyLoadToken = 0;
const historyToolBuffers = {};
const HISTORY_TOOL_EVENTS = ["tool_call_started", "tool_call_finished", "tool_file_changes", "approval_requested"];

function bufferHistoryToolEvent(event) {
  if (HISTORY_TOOL_EVENTS.indexOf(event.type) === -1) return;
  Object.keys(historyToolBuffers).forEach(function (key) {
    historyToolBuffers[key].push(event);
  });
}

// v4.0.2: coalesced, silent transcript repair. A burst of resync signals (a
// Close worker folding its card, a lag notice, a sequence hole) becomes ONE
// reload; the reload skips the fade/slide transition and keeps the reader's
// scroll position instead of yanking them to the bottom.
var historyResyncTimer = 0;
var historyResyncSession = "";
function scheduleHistoryResync(delayMs) {
  var sid = currentSessionId || "";
  var wait = (delayMs == null) ? 140 : Math.max(0, Number(delayMs) || 0);
  historyResyncSession = sid;
  if (historyResyncTimer) clearTimeout(historyResyncTimer);
  historyResyncTimer = setTimeout(function () {
    historyResyncTimer = 0;
    var want = historyResyncSession;
    if (!want || want !== (currentSessionId || "")) return;
    loadHistory(want, { silent: true });
  }, wait);
}

function loadHistory(sessionId, opts) {
  // v1.0.79: build the query string with URLSearchParams. The old code did
  // `"?session=" + id` or `""`, then appended "&limit=..." unconditionally, so
  // the no-session case produced "/api/history&limit=60" — a path, not a query,
  // and the server answered 404. Use one builder so the separator is always
  // correct.
  const silent = !!(opts && opts.silent);
  const myToken = ++historyLoadToken;
  const requestedSession = sessionId || "";
  historyToolBuffers[myToken] = [];
  historyLoading = false;
  var hp = new URLSearchParams();
  if (sessionId) hp.set("session", sessionId);
  hp.set("limit", String(HISTORY_PAGE));
  hideApprovalFloat();
  var scroller = (typeof dialogueEl !== "undefined" && dialogueEl) ? dialogueEl : messageListEl;
  var keepTop = scroller ? scroller.scrollTop : 0;
  var keepAuto = (typeof autoScroll === "undefined") ? true : autoScroll;
  if (!silent) messageListEl.classList.add("transitioning");
  return fetch(apiUrl("/api/history?" + hp.toString())).then(function (r) {
    if (!r.ok) throw new Error("HTTP " + r.status);
    return r.json();
  }).then(function (history) {
    if (myToken !== historyLoadToken || (requestedSession && requestedSession !== currentSessionId)) {
      delete historyToolBuffers[myToken];
      return; // a newer view or conversation already won
    }
    history = history || [];
    messageListEl.innerHTML = "";
    if (typeof CloseActivity !== "undefined" && CloseActivity.resetForHistory) CloseActivity.resetForHistory();
    renderedMsgIds = new Set();
    currentAssistantBubble = null;
    lastSummary = "";
    lastUserMsgId = null;
    lastUserMsgText = "";
    historyHasMore = history.length >= HISTORY_PAGE;
    historyOldestSeq = history.length ? history[0].seq : null;
    // v1.3.1: this conversation's own cached numbers (empty chat => hidden).
    applySessionMetrics(currentSessionId, history.length > 0);
    // v1.3.2: and its own send/stop state, not the previous chat's.
    syncComposerForSession(currentSessionId);
    try {
      // The load-more button lives at the top; the newest tail is appended below.
      renderLoadMoreButton();
      if (history.length) {
        renderHistoryEntries(history, false);
        // v5.0.0 (real GUI QA): reconcile the live:<task_id> fold key to the
        // stable turn key (seq:<n>/ts:<ms>) BEFORE attaching replay receipts.
        // The other order meant a block expanded live was looked up under its
        // stable key while only the live key existed, so reload lost the
        // expanded state (and then renamed the stale key afterwards).
        if (typeof CloseActivity !== "undefined" && CloseActivity.reconcileLiveKey) CloseActivity.reconcileLiveKey(typeof lastTaskId === "string" ? lastTaskId : "");
        // The receipt is drawn on the MOUNTED list: the fragment pass can run
        // before every row carries its timestamp, and the DOM is the truth.
        if (typeof attachHistoryTurnReceipts === "function") attachHistoryTurnReceipts(messageListEl);
        // Keep the button above the oldest rendered entry. Guard the self-insert
        // case: insertBefore(node, node) throws NotFoundError in Chromium.
        if (historyLoadMoreBtn && historyLoadMoreBtn.parentNode &&
            messageListEl.firstChild !== historyLoadMoreBtn) {
          messageListEl.insertBefore(historyLoadMoreBtn, messageListEl.firstChild);
        }
      }
      // Token/round stats are computed on the loaded tail only.
      const loaded = messageListEl.querySelectorAll(".msg.user").length;
      setHasMessages(loaded > 0 || history.length > 0);
      attachRetractButton();
      if (silent && !keepAuto && scroller) {
        // The reader had scrolled up: keep them exactly where they were.
        scroller.scrollTop = keepTop;
        if (typeof updateScrollBottomBtn === "function") updateScrollBottomBtn();
      } else {
        scrollToBottom();
      }
    } catch (renderErr) {
      // v1.0.103: a render exception used to escape to the outer catch, which
      // HID the whole pane (setHasMessages(false)) while the DB — and therefore
      // the model — still held the full context. This last-resort path keeps the
      // conversation visible. v1.0.106: it renders markdown and the persisted
      // thinking block per row (isolated), instead of stripping them to plain
      // text — losing formatting here is what made a replay look "broken".
      console.warn("history render failed; degraded row-by-row fallback", renderErr);
      messageListEl.innerHTML = "";
      history.forEach(function (e) {
        try {
          appendDegradedEntry(messageListEl, e);
        } catch (rowErr) {
          console.warn("degraded row failed; showing plain text", rowErr);
          const b = createAssistantBubbleIn();
          b.querySelector(".md-body").textContent = e.content || "";
          messageListEl.appendChild(b);
        }
      });
      setHasMessages(history.length > 0);
    }
    // Merge events that raced the snapshot. Handlers deduplicate by call id and
    // terminal marker, so an already-persisted start/finish is harmless.
    const racedTools = historyToolBuffers[myToken] || [];
    delete historyToolBuffers[myToken];
    racedTools.forEach(function (event) { handleAgentEvent(event, true); });
    messageListEl.classList.remove("transitioning");
    if (!silent) {
      messageListEl.classList.add("entering");
      setTimeout(function () { messageListEl.classList.remove("entering"); }, 300);
    }
  }).catch(function (err) {
    delete historyToolBuffers[myToken];
    if (myToken !== historyLoadToken || (requestedSession && requestedSession !== currentSessionId)) return;
    console.warn("history load failed", err);
    if (silent) {
      // A background repair that failed leaves the screen as it is; the next
      // event or the next resync will try again without a toast per attempt.
      messageListEl.classList.remove("transitioning");
      return;
    }
    messageListEl.classList.remove("transitioning");
    // v1.0.103: a failed reload must not wipe what is already on screen. Keep
    // the current list; only show the error note when there is nothing yet.
    if (messageListEl.querySelector(".msg")) {
      showError("Could not refresh this conversation (" +
        ((err && err.message) || "network error") + ").");
      return;
    }
    setHasMessages(false);
    var note = document.createElement("div");
    note.className = "empty-state history-error";
    note.textContent = t("history.loadFailed", { msg: (err && err.message) || t("history.networkError") });
    var again = document.createElement("button");
    again.type = "button";
    again.className = "btn-ghost sm";
    again.textContent = t("common.retry");
    again.addEventListener("click", function () {
      loadHistory(currentSessionId || sessionId || "");
    });
    note.appendChild(document.createElement("br"));
    note.appendChild(again);
    messageListEl.innerHTML = "";
    messageListEl.appendChild(note);
  });
}

// P17 task 4: attach an [Undo edit] button to the last user bubble.
function attachRetractButton() {
  const userMsgs = messageListEl.querySelectorAll(".msg.user");
  if (!userMsgs.length) return;
  const last = userMsgs[userMsgs.length - 1];
  if (last.querySelector(".retract-btn")) return;
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "btn-ghost sm retract-btn";
  btn.textContent = t("edit.retract");
  // v1.1.9: undo is one of the four actions a double click must not repeat.
  btn.addEventListener("click", guardRepeat(function () { startEdit(); }));
  last.appendChild(btn);
}

// --- memory / subagent / context chips ---
// P13 task 8: real context accounting (bytes/3.5 ≈ tokens, CJK-friendly).
function estimateTokens(text) {
  if (!text) return 0;
  let bytes;
  try { bytes = new TextEncoder().encode(text).length; } catch (e) { bytes = text.length * 2; }
  return Math.max(1, Math.round(bytes / 3.5));
}
// P18 task 1: notification sounds.
let soundsEnabled = true;

function playSound(name) {
  if (!soundsEnabled) return;
  try {
    const a = new Audio(apiUrl("/api/sound/" + name));
    a.volume = 0.5;
    a.play().catch(function () {});
  } catch (e) { /* silent degrade */ }
}

function formatK(n) {
  if (n >= 1000000) return (n / 1000000).toFixed(n % 1000000 === 0 ? 0 : 1) + "M";
  if (n >= 1000) return (n / 1000).toFixed(n % 1000 === 0 ? 0 : 1) + "k";
  return String(n);
}

// v3.0.1: "0/∞" told the user nothing. Unlimited cap is the default, so it must
// not appear as a number; a real cap still has to be visible.
function subagentLabelText(n, cap) {
  var unlimited = (cap == null || cap === "" || cap === 0 || cap === "0" || cap === "∞");
  return unlimited
    ? t("subagent.label", { n: n })
    : t("subagent.label.cap", { n: n, cap: cap });
}

// v3.0.3 R27: with nothing running the chip must still be clickable when
// unknown-session records exist — it is the only way into that row.
function subagentChipText() {
  var n = subAgentRunning === undefined ? 0 : subAgentRunning;
  var cap = subAgentCap === undefined ? 0 : subAgentCap;
  if (subAgentUnknownCount > 0 && !n) {
    return t("subagent.label.unknown", { n: subAgentUnknownCount });
  }
  return subagentLabelText(n, cap);
}

function refreshDynamicStrings() {
  // v1.0.129: always localise the chips, even before the first poll — the
  // static HTML carried hardcoded English ("Sub-agents 0/0", "Jobs (0)").
  if (subagentChip && subagentText) {
    subagentText.textContent = subagentChipText();
  }
  if (jobsText) jobsText.textContent = t("jobs.label", { n: (jobsCache || []).length });
  try { if (typeof loadProfiles === "function") loadProfiles(); } catch (e) {}
  try { if (typeof refreshReasoningChip === "function") refreshReasoningChip(); } catch (e) {}
  try { if (typeof renderSessions === "function" && sessionsCache) renderSessions(sessionsCache); } catch (e) {}
  try { if (typeof updateSendBtn === "function") updateSendBtn(); } catch (e) {}
  try { if (typeof appServerRelang === "function") appServerRelang(); } catch (e2) {}
  try { if (window.CloseRail && typeof window.CloseRail.relang === "function") window.CloseRail.relang(); } catch (e4) {}
}

// v4.0.2: stop ONE Close task through the item-scoped endpoint. It validates
// that the row is still stoppable and reports a real failure instead of
// pretending a finished or planned task was cancelled.
function cancelItemTask(itemId, sessionId) {
  if (!sessionId) return Promise.resolve({ ok: false, error: "task_missing" });
  var url = itemId
    ? apiUrl("/api/items/" + encodeURIComponent(itemId) + "/tasks/" + encodeURIComponent(sessionId) + "/cancel")
    : apiUrl("/api/sessions/" + encodeURIComponent(sessionId) + "/cancel");
  return fetch(url, { method: "POST" }).then(function (r) {
    return r.json().catch(function () { return {}; });
  });
}

// v4.3.0: unified Close pause — one atomic stop for every dispatched task of
// an item (queued, running, needs_you). The rail's stop-all control uses this
// instead of racing N independent cancels.
function stopAllItemTasks(itemId) {
  if (!itemId) return Promise.resolve({ ok: false, error: "item_missing" });
  var url = apiUrl("/api/items/" + encodeURIComponent(itemId) + "/stop-all");
  return fetch(url, { method: "POST" }).then(function (r) {
    return r.json().catch(function () { return {}; });
  });
}

// v4.0.2: patch running flags in place when every id is already cached.
// Rebuilding the whole sidebar (innerHTML = "") on every flag flip restarted
// each row's animation and jittered the list; only a brand-new session id
// (a freshly dispatched close_task) needs a reload.
function applyRunningSessionRows(next) {
  if (!sessionListEl) return false;
  var rows = sessionListEl.querySelectorAll(".row-item");
  if (!rows.length) return false;
  var set = {};
  for (var n = 0; n < next.length; n += 1) {
    set[next[n]] = true;
    if (!findSession(next[n])) return false;
  }
  for (var i = 0; i < rows.length; i += 1) {
    var row = rows[i];
    var cb = row.querySelector ? row.querySelector(".session-check") : null;
    var on = !!(cb && cb.dataset && set[cb.dataset.id]);
    row.classList.toggle("running", on);
    var txt = row.querySelector ? row.querySelector(".row-text") : null;
    if (!txt) continue;
    var dot = txt.querySelector ? txt.querySelector(".session-running-dot") : null;
    if (on && !dot) {
      dot = document.createElement("span");
      dot.className = "session-running-dot";
      dot.title = t("session.running");
      txt.appendChild(dot);
    } else if (!on && dot && dot.parentNode) {
      dot.parentNode.removeChild(dot);
    }
  }
  return true;
}

// R23-A: a sub-agent belongs to the conversation that dispatched it.
//
// The server's store is process-wide (a sub-agent runs on its own thread), and
// this module used to keep ONE list for the whole window — so two sub-agents
// dispatched in conversation A were still on screen in a brand-new chat B.
// The list is now kept per conversation and the visible one is always the
// current conversation's.
let subAgentLiveItems = [];
/** session id → that conversation's last known items. */
let subAgentCache = {};
/// Recently visited conversations only (v3.0.6, I-68).
const SUBAGENT_CACHE_KEEP = 8;
const subAgentCacheKeys = [];
function trimSubAgentCache(newest) {
  var at = subAgentCacheKeys.indexOf(newest);
  if (at >= 0) subAgentCacheKeys.splice(at, 1);
  subAgentCacheKeys.push(newest);
  while (subAgentCacheKeys.length > SUBAGENT_CACHE_KEEP) {
    var old = subAgentCacheKeys.shift();
    if (old !== subAgentCacheSession) delete subAgentCache[old];
  }
}
/// A deleted conversation must not keep its entries alive (v3.0.6, I-68).
function forgetSubAgentCache(sessionId) {
  if (!sessionId) return;
  delete subAgentCache[sessionId];
  var at = subAgentCacheKeys.indexOf(sessionId);
  if (at >= 0) subAgentCacheKeys.splice(at, 1);
}
/** Which conversation subAgentLiveItems currently holds. Between a switch and
 *  the first answer this is the conversation being adopted, not the old one. */
let subAgentCacheSession = "";
let subAgentViewId = null;

// v3.0.3 R27: records written before the `session` field existed name NO
// conversation. They are never part of a conversation's list (R26 poured them
// into every list); the popover offers them behind one unknown session row instead.
let subAgentUnknownCount = 0;
let subAgentUnknownItems = [];
let subAgentUnknownOpen = false;
let subAgentUnknownLoading = false;

// The one place the URL is built, so the tests can pin it and no caller can
// forget the session.
function subAgentsUrl(session) {
  return apiUrl("/api/subagents") + "?session=" + encodeURIComponent(session || "");
}

// The unknown-session records are asked for separately, only on demand.
function subAgentsUnknownUrl() {
  return apiUrl("/api/subagents/unknown");
}

function subAgentsUnknownClearUrl() {
  return apiUrl("/api/subagents/unknown/clear");
}

// Paint one conversation's list. The visible list, the chip and every surface
// that reads subAgentLiveItems come from THIS call, so they cannot disagree.
// cap is process policy, not per conversation: omit it to keep the last value.
function applySubAgentItems(session, running, cap, unknownCount) {
  subAgentCacheSession = session || "";
  subAgentLiveItems = session ? (subAgentCache[session] || []) : [];
  subAgentRunning = running || 0;
  if (cap !== undefined) {
    // v1.0.57: cap null = unlimited → the chip shows n/∞.
    subAgentCap = (cap == null) ? "∞" : cap;
  }
  // v3.0.3 R27: omitting the argument keeps the last known count — the unknown
  // records belong to no conversation, so a session switch does not reset them.
  if (unknownCount !== undefined) subAgentUnknownCount = unknownCount || 0;
  var anyRunning = subAgentRunning > 0 || subAgentLiveItems.some(function (i) { return i.status === "running"; });
  var visible = anyRunning || subAgentLiveItems.length > 0 || subAgentUnknownCount > 0;
  if (subagentChip) subagentChip.classList.toggle("hidden", !visible);
  if (subagentText) subagentText.textContent = subagentChipText();
  // v1.0.57: keep the aggregated chat-stream group card in sync (update only;
  // it is created by a report event so a stale session cannot resurrect it).
  renderSubAgentGroupCard(false);
  // Live-update the open sub-agent viewer every poll tick.
  if (subAgentViewId) renderSubAgentView();
}

// Adopt one poll answer. The answer is cached for its own conversation even
// when the user has already left it, but it is only PAINTED while it still
// belongs to the conversation on screen — a slow answer for A must never land
// on B.
function adoptSubAgentPoll(session, data) {
  if (!session) return false;
  subAgentCache[session] = (data && data.items) || [];
  // v3.0.6 (I-68): this map kept one copy of every conversation's sub-agent
  // items (with their logs) for the life of the page, and deleting a
  // conversation never released it. Keep the most recent few.
  trimSubAgentCache(session);
  if ((currentSessionId || "") !== session) return false;
  applySubAgentItems(
    session,
    data ? data.running : 0,
    data ? data.cap : null,
    data && data.unknown_session_count != null ? data.unknown_session_count : 0
  );
  return true;
}

// Keep the visible list in step with currentSessionId even before the network
// answers: the conversation's cached list, or nothing. Switching therefore
// clears at once and the poll that follows fills in.
function syncSubAgentSession() {
  var session = currentSessionId || "";
  if (session === subAgentCacheSession) return;
  if (subAgentViewId) {
    // The open viewer belongs to the conversation we just left; leaving it up
    // would show A's sub-agent under B.
    subAgentViewId = null;
    try {
      if (reportDrawer && !reportDrawer.classList.contains("hidden")) closeDrawer(reportDrawer);
    } catch (e) {}
  }
  var cached = session ? (subAgentCache[session] || []) : [];
  var running = cached.filter(function (i) { return i.status === "running"; }).length;
  applySubAgentItems(session, running);
}

function pollSubAgents(sessionOpt) {
  if (!subagentChip) return;
  var session = (sessionOpt != null && sessionOpt !== "") ? sessionOpt : (currentSessionId || "");
  // No conversation yet: nothing can belong to it (and the server says so).
  if (!session) {
    syncSubAgentSession();
    return;
  }
  syncSubAgentSession();
  fetch(subAgentsUrl(session)).then(function (r) { return r.json(); }).then(function (data) {
    if (!data || data.ok === false) return;
    adoptSubAgentPoll(session, data);
  }).catch(function (e) { softFail("pollSubAgents", e); });
}

// ---------------------------------------------------------------------------
// v1.0.123: background jobs chip + popover.
//
// Read-only by design: the model stops a job with bg_stop, the user just sees
// what is running. Polling is metadata only — a 200 KB build log never rides
// this path (bg_read is the model's channel).
// ---------------------------------------------------------------------------
let jobsCache = [];
let jobsActive = 0;

function jobStatusLabel(status) {
  var key = "jobs.status." + status;
  var label = t(key);
  return label === key ? status : label;
}

function pollJobs() {
  if (!jobsChip) return;
  var session = currentSessionId || "";
  var url = apiUrl("/api/jobs") + (session ? ("?session=" + encodeURIComponent(session)) : "");
  // v4.0.0 QA (F4-R): expected/transient poll failures (download, hidden tab,
  // short abort) stay quiet; a persistent visible failure still reports.
  fetch(url, { quiet: true }).then(function (r) { return r.json(); }).then(function (data) {
    if (typeof pollFetchOk === "function") pollFetchOk("pollJobs");
    if (!data || data.ok === false) return;
    jobsCache = data.jobs || [];
    jobsActive = data.active_jobs || 0;
    if (jobsText) jobsText.textContent = t("jobs.label", { n: jobsCache.length });
    jobsChip.classList.toggle("hidden", jobsCache.length === 0);
    jobsChip.classList.toggle("active", jobsActive > 0);
    if (jobsPopover && !jobsPopover.classList.contains("hidden")) renderJobsList();
  }).catch(function (e) {
    if (typeof pollFetchFailed === "function") pollFetchFailed("pollJobs", e);
    else softFail("pollJobs", e);
  });
}

function renderJobsList() {
  if (!jobsList) return;
  if (!jobsCache.length) {
    jobsList.innerHTML = '<div class="popover-empty">' + escapeHtml(t("jobs.empty")) + "</div>";
    return;
  }
  var h = "";
  jobsCache.forEach(function (job) {
    var st = job.status || "queued";
    var tool = job.tool || job.kind || "";
    var meta = t("jobs.row", {
      status: jobStatusLabel(st),
      tool: escapeHtml(tool),
      elapsed: fmtElapsed(job.elapsed_ms),
    });
    h += '<div class="job-item">';
    h += '<div class="job-item-head"><span class="job-item-status ' + escapeHtml(st) + '"></span>';
    h += '<span class="job-id">' + escapeHtml(job.id || "") + "</span></div>";
    h += '<div class="job-item-meta">' + meta + "</div>";
    if (job.summary) h += '<div class="job-item-meta">' + escapeHtml(String(job.summary)) + "</div>";
    h += "</div>";
  });
  jobsList.innerHTML = h;
}

function toggleJobsDropdown() {
  if (!jobsPopover) return;
  if (jobsPopover.classList.contains("hidden")) {
    renderJobsList();
    jobsPopover.classList.remove("hidden");
  } else {
    jobsPopover.classList.add("hidden");
  }
}

// ---------------------------------------------------------------------------
// v1.3.5: self-update chip + panel.
//
// The WebView never talks to the internet (the CSP's connect-src allows only
// this origin). It polls /api/update/status, which is served by the Rust side
// after it has done the HTTP work; downloading is a POST that returns at once
// and progress comes back through the same status endpoint.
// ---------------------------------------------------------------------------
var updateChipEl = document.getElementById("update-chip");
var updateTextEl = document.getElementById("update-text");
var updatePopoverEl = document.getElementById("update-popover");
var updateListEl = document.getElementById("update-list");
var updateTitleEl = document.getElementById("update-title");
var updateSubEl = document.getElementById("update-sub");
var updateProgressEl = document.getElementById("update-progress");
var updateBarFillEl = document.getElementById("update-bar-fill");
var updateProgressTextEl = document.getElementById("update-progress-text");
var updateCancelEl = document.getElementById("update-cancel");
var updateGoEl = document.getElementById("update-go");
var updateNotesEl = document.getElementById("update-notes");
var updateFailEl = document.getElementById("update-fail");
var updateFailBodyEl = document.getElementById("update-fail-body");
var updateFailManualEl = document.getElementById("update-fail-manual");
var updateFailKeepEl = document.getElementById("update-fail-keep");

var updateState = null;         // last status payload
var updateBtnWanted = false;    // the user pressed "download & restart"
var updateInstallSent = false;  // the install POST is in flight
var updateFailShownFor = "";    // one dialog per failed version
var updateSnoozedVersion = "";  // "keep using the old version" for this run
var updatePollTimer = null;

function fmtBytes(n) {
  if (!n || n <= 0) return "";
  if (n >= 1024 * 1024 * 1024) return (n / (1024 * 1024 * 1024)).toFixed(1) + " GB";
  if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(0) + " MB";
  if (n >= 1024) return (n / 1024).toFixed(0) + " KB";
  return n + " B";
}

function updateIsBusy(st) {
  return st === "checking" || st === "downloading" || st === "verifying" ||
    st === "staging" || st === "installing" || st === "relaunching";
}

function updateChipLabel(st) {
  var v = (updateState && updateState.version) || "";
  switch (st.state) {
    case "available": return t("update.chip.available", { version: v });
    case "downloading":
    case "verifying":
    case "staging": {
      var total = (st.progress && st.progress.total) || 0;
      var done = (st.progress && st.progress.done) || 0;
      var pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : null;
      return pct === null ? t("update.chip.working") : t("update.chip.progress", { pct: pct });
    }
    case "installing":
    case "relaunching": return t("update.chip.installing");
    case "rolled-back": return t("update.chip.failed");
    default: return t("update.chip.available", { version: v });
  }
}

function renderUpdate(st) {
  if (!updateChipEl) return;
  var state = st.state || "idle";
  var hasOffer = !!st.version;
  var snoozed = hasOffer && updateSnoozedVersion === st.version && state === "available";
  // A check in flight is not news: the chip must not flash on every 6-hour poll.
  var show = (hasOffer && !snoozed) || state === "rolled-back" ||
    (updateIsBusy(state) && state !== "checking");
  updateChipEl.classList.toggle("hidden", !show);
  updateChipEl.classList.toggle("busy", updateIsBusy(state) && state !== "checking");
  updateChipEl.classList.toggle("failed", state === "rolled-back");
  if (updateTextEl) updateTextEl.textContent = updateChipLabel(st);

  // The panel follows the same data; render it only when it is open.
  if (updatePopoverEl && !updatePopoverEl.classList.contains("hidden")) renderUpdatePanel(st);

  // Progress bar state (kept outside the panel so reopening mid-download works).
  if (updateProgressEl) {
    var busy = state === "downloading" || state === "verifying" || state === "staging";
    updateProgressEl.classList.toggle("hidden", !busy);
    if (busy) {
      var total = (st.progress && st.progress.total) || 0;
      var done = (st.progress && st.progress.done) || 0;
      var pct = total > 0 ? Math.min(100, Math.round((done / total) * 100)) : 0;
      if (updateBarFillEl) updateBarFillEl.style.width = pct + "%";
      if (updateProgressTextEl) {
        updateProgressTextEl.textContent = total > 0
          ? t("update.progress", { done: fmtBytes(done), total: fmtBytes(total), pct: pct })
          : t("update.progressUnknown");
      }
    }
  }

  // The user asked for it: hand the staged tree to the helper once it is ready.
  if (updateBtnWanted && state === "installing" && st.staged && !updateInstallSent) {
    sendUpdateInstall();
  }

  if (state === "rolled-back") showUpdateFailure(st);
}

function renderUpdatePanel(st) {
  if (!updateListEl) return;
  var v = st.version || st.current || "";
  if (updateTitleEl) updateTitleEl.textContent = t("app.title") + (v ? " " + v : "");
  if (updateSubEl) {
    var parts = [t("update.current", { version: st.current || "" }), st.platform_label || st.platform || ""];
    if (st.blocked) parts.push(t("update.blocked"));
    updateSubEl.textContent = parts.join(" · ");
  }
  var rows = st.platforms || [];
  if (!rows.length) {
    updateListEl.innerHTML = '<div class="popover-empty">' + escapeHtml(t("update.empty")) + "</div>";
  } else {
    var h = "";
    rows.forEach(function (row) {
      h += '<div class="update-row' + (row.current ? " current" : "") + '">';
      h += '<span class="uplat">' + escapeHtml(row.label || row.key) + "</span>";
      if (row.current) h += '<span class="ubadge">' + escapeHtml(t("update.thisMachine")) + "</span>";
      h += '<span class="usize">' + escapeHtml(fmtBytes(row.size)) + "</span>";
      h += '<span class="umeta">' + escapeHtml(String(row.sha256_prefix || "")) + "</span>";
      h += "</div>";
    });
    updateListEl.innerHTML = h;
  }
  if (updateGoEl) {
    var state = st.state || "idle";
    var broken = state === "rolled-back";
    updateGoEl.classList.toggle("hidden", broken || !st.version);
    updateGoEl.disabled = !st.version || (updateIsBusy(state) && state !== "available") || !!st.blocked;
    updateGoEl.textContent = state === "installing" ? t("update.installNow") : t("update.install");
  }
  if (updateNotesEl) {
    updateNotesEl.classList.toggle("hidden", !(st.notes_url || st.manual_url));
  }
}

function toggleUpdateDropdown() {
  if (!updatePopoverEl) return;
  if (updatePopoverEl.classList.contains("hidden")) {
    if (updateState) renderUpdatePanel(updateState);
    updatePopoverEl.classList.remove("hidden");
  } else {
    updatePopoverEl.classList.add("hidden");
  }
}

function pollUpdate() {
  if (!updateChipEl) return;
  fetch(apiUrl("/api/update/status")).then(function (r) { return r.json(); }).then(function (st) {
    if (!st || st.ok === false) return;
    updateState = st;
    renderUpdate(st);
  }).catch(function (e) { softFail("pollUpdate", e); });
}

function sendUpdateDownload() {
  var key = (updateState && updateState.platform) || "";
  updateBtnWanted = true;
  fetch(apiUrl("/api/update/download"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ platform: key })
  }).then(function (r) { return r.json().then(function (body) { return { ok: r.ok, body: body }; }); })
    .then(function (res) {
      if (!res.ok) {
        updateBtnWanted = false;
        showToast((res.body && (res.body.error || res.body.message)) || t("update.failedBody"));
      }
      pollUpdate();
    })
    .catch(function (e) { updateBtnWanted = false; softFail("updateDownload", e); });
}

function sendUpdateInstall() {
  updateInstallSent = true;
  fetch(apiUrl("/api/update/install"), { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" })
    .then(function (r) { return r.json().then(function (body) { return { ok: r.ok, body: body }; }); })
    .then(function (res) {
      if (!res.ok) {
        updateInstallSent = false;
        updateBtnWanted = false;
        showUpdateFailure(Object.assign({}, updateState || {}, {
          error: (res.body && (res.body.error || res.body.message)) || "",
          manual_url: (res.body && res.body.manual_url) || (updateState && updateState.manual_url) || ""
        }));
      }
    })
    .catch(function (e) { updateInstallSent = false; softFail("updateInstall", e); });
}

function cancelUpdateDownload() {
  updateBtnWanted = false;
  fetch(apiUrl("/api/update/cancel"), { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" })
    .then(function () { pollUpdate(); })
    .catch(function (e) { softFail("updateCancel", e); });
}

function showUpdateFailure(st) {
  if (!updateFailEl) return;
  var key = (st && st.version) || "unknown";
  if (updateFailShownFor === key) return;
  updateFailShownFor = key;
  if (updateFailBodyEl) {
    var msg = t("update.failedBody");
    if (st && st.error) msg += "\n" + String(st.error);
    updateFailBodyEl.textContent = msg;
  }
  updateFailEl.classList.remove("hidden");
}

function closeUpdateFailure() {
  if (updateFailEl) updateFailEl.classList.add("hidden");
}

function openUpdateManual() {
  var url = (updateState && (updateState.manual_url || updateState.notes_url)) || "";
  if (!url) return;
  var w = window.open(url, "_blank");
  if (!w) showToast(t("toast.openLink", { url: url }));
}

if (updateChipEl) updateChipEl.addEventListener("click", toggleUpdateDropdown);
if (updateGoEl) updateGoEl.addEventListener("click", function () {
  if (updateState && updateState.state === "installing") { sendUpdateInstall(); return; }
  sendUpdateDownload();
});
if (updateNotesEl) updateNotesEl.addEventListener("click", openUpdateManual);
if (updateCancelEl) updateCancelEl.addEventListener("click", cancelUpdateDownload);
if (updateFailKeepEl) updateFailKeepEl.addEventListener("click", function () {
  if (updateState && updateState.version) updateSnoozedVersion = updateState.version;
  updateBtnWanted = false;
  closeUpdateFailure();
  pollUpdate();
});
if (updateFailManualEl) updateFailManualEl.addEventListener("click", openUpdateManual);
if (updateFailEl) updateFailEl.addEventListener("click", function (e) {
  if (e.target === updateFailEl) closeUpdateFailure();
});
document.addEventListener("click", function (e) {
  if (!updatePopoverEl || updatePopoverEl.classList.contains("hidden")) return;
  if (updatePopoverEl.contains(e.target)) return;
  if (updateChipEl && updateChipEl.contains(e.target)) return;
  updatePopoverEl.classList.add("hidden");
});

// First poll immediately (the scheduler's first check lands at +10 s) and then
// every 3 s. A stopped app stops polling; there is no hidden background loop.
pollUpdate();
updatePollTimer = setInterval(pollUpdate, 3000);

function trackSubAgentStart(toolCallId, args) {
  subAgentMap[toolCallId] = {
    task: (args && args.task) ? args.task : "Sub-agent task",
    status: "running",
    reportPath: null,
    startedAt: Date.now()
  };
}

function trackSubAgentFinish(toolCallId) {
  if (subAgentMap[toolCallId]) subAgentMap[toolCallId].status = "done";
}

function trackSubAgentReport(reportPath, title) {
  var keys = Object.keys(subAgentMap);
  for (var i = keys.length - 1; i >= 0; i--) {
    var sa = subAgentMap[keys[i]];
    if (sa && sa.status === "done" && !sa.reportPath) {
      sa.reportPath = reportPath;
      sa.title = title || "Sub-agent report";
      break;
    }
  }
}

function fmtElapsed(ms) {
  if (!ms && ms !== 0) return "";
  var s = Math.floor(ms / 1000);
  if (s < 60) return s + "s";
  var m = Math.floor(s / 60);
  s = s % 60;
  if (m < 60) return m + "m" + s + "s";
  var h = Math.floor(m / 60);
  return h + "h" + (m % 60) + "m";
}

function lastLiveLine(item) {
  var log = item.log || [];
  for (var i = log.length - 1; i >= 0; i--) {
    var line = log[i].trim();
    if (line && line.indexOf("[thinking]") === -1) return line;
  }
  return log.length ? log[log.length - 1] : "";
}

function saStatusLabel(status) {
  if (status === "running") return "Running";
  if (status === "cancelled") return "Stopped";
  return "Done";
}

// v1.0.68 (smart fold): with many sub-agents the popover used to be one long
// scroll of near-identical rows. Cap the visible list, keep running work on top,
// and let the user expand the rest on demand.
var subAgentListExpanded = false;
var SUBAGENT_POPOVER_CAP = 6;

function subAgentSortedItems() {
  return (subAgentLiveItems || []).slice().sort(function (a, b) {
    var ar = a.status === "running" ? 0 : 1;
    var br = b.status === "running" ? 0 : 1;
    if (ar !== br) return ar - br;
    return (b.elapsed_ms || 0) - (a.elapsed_ms || 0);
  });
}

// v3.0.3 R27: one row at the bottom of the popover, for the finished records
// that name no conversation. Closed by default: nothing is fetched or shown
// until the user opens it, and clearing is the only thing that deletes.
function saAttr(s) {
  return escapeHtml(String(s == null ? "" : s))
    .split('"').join("&quot;")
    .split("'").join("&#39;");
}

function subAgentUnknownSectionHtml(count, items, open, loading) {
  if (!count) return "";
  var h = '<div class="sa-unknown">';
  h += '<button type="button" class="sa-unknown-toggle" id="sa-unknown-toggle" aria-expanded="' +
    (open ? "true" : "false") + '">' + (open ? "▾ " : "▸ ") +
    escapeHtml(t("subagent.unknown.row", { n: count })) + "</button>";
  if (open) {
    h += '<div class="sa-unknown-list">';
    if (loading) {
      h += '<div class="sa-unknown-item">' + escapeHtml(t("common.loading")) + "</div>";
    } else if (!items || !items.length) {
      h += '<div class="sa-unknown-item">' + escapeHtml(t("subagent.unknown.empty")) + "</div>";
    } else {
      items.forEach(function (it) {
        var st = it.status || (it.report_path ? "done" : "running");
        var cls = st === "running" ? "running" : (st === "cancelled" ? "cancelled" : "done");
        h += '<div class="sa-unknown-item" title="' + saAttr(it.task || "") + '">' +
          '<span class="sa-item-status ' + cls + '"></span> ' +
          escapeHtml((it.task || "").substring(0, 90)) + "</div>";
      });
    }
    h += "</div>";
    // Nothing to clear while the list is still loading.
    if (!loading) {
      h += '<button type="button" class="btn-ghost sm sa-unknown-clear" id="sa-unknown-clear">' +
        escapeHtml(t("subagent.unknown.clear")) + "</button>";
    }
  }
  h += "</div>";
  return h;
}

function fetchUnknownSubAgents() {
  subAgentUnknownLoading = true;
  renderSubAgentDropdown();
  fetch(subAgentsUnknownUrl())
    .then(function (r) { return r.json(); })
    .then(function (d) {
      subAgentUnknownLoading = false;
      if (!d || d.ok === false) { renderSubAgentDropdown(); return; }
      subAgentUnknownItems = d.items || [];
      subAgentUnknownCount = (d.unknown_session_count == null)
        ? subAgentUnknownItems.length
        : d.unknown_session_count;
      renderSubAgentDropdown();
      applySubAgentItems(currentSessionId || "", subAgentRunning);
    })
    .catch(function (e) {
      subAgentUnknownLoading = false;
      softFail("fetchUnknownSubAgents", e);
      renderSubAgentDropdown();
    });
}

function toggleUnknownSubAgents() {
  subAgentUnknownOpen = !subAgentUnknownOpen;
  if (!subAgentUnknownOpen || subAgentUnknownItems.length) {
    renderSubAgentDropdown();
    return;
  }
  fetchUnknownSubAgents();
}

function clearUnknownSubAgents() {
  if (subAgentUnknownLoading) return;
  var btn = document.getElementById("sa-unknown-clear");
  if (btn) btn.disabled = true;
  fetch(subAgentsUnknownClearUrl(), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: "{}",
  })
    .then(function (r) { return r.json(); })
    .then(function (d) {
      if (!d || d.ok === false) { renderSubAgentDropdown(); return; }
      subAgentUnknownItems = [];
      subAgentUnknownOpen = false;
      subAgentUnknownCount = d.unknown_session_count || 0;
      applySubAgentItems(currentSessionId || "", subAgentRunning);
      if (!subAgentUnknownCount && !subAgentLiveItems.length && !subAgentRunning) {
        closeSubagentDropdown();
      } else {
        renderSubAgentDropdown();
      }
    })
    .catch(function (e) {
      softFail("clearUnknownSubAgents", e);
      renderSubAgentDropdown();
    });
}

// v5.3.1: POST to a local sub-agent control endpoint. Kept at module scope
// so the dropdown render itself never contains a fetch (the unknown-session
// records load only when the user opens their row).
function subAgentControlPost(path, body) {
  return fetch(apiUrl(path), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body || {}),
  })
    .then(function (r) {
      return r.json().catch(function () {
        return {};
      });
    });
}

function renderSubAgentDropdown() {
  if (!subagentList) return;
  var html = "";
  var all = subAgentSortedItems();
  if (!all.length) {
    html += '<div class="popover-empty">' + "No sub-agents" + '</div>';
  } else {
    var folded = all.length > SUBAGENT_POPOVER_CAP && !subAgentListExpanded;
    var shown = folded ? all.slice(0, SUBAGENT_POPOVER_CAP - 1) : all;
    shown.forEach(function (item) {
      var running = item.status === "running";
      var statusClass = running ? "running" : (item.status === "cancelled" ? "cancelled" : "done");
      var statusLabel = saStatusLabel(item.status);
      var taskEsc = escapeHtml((item.task || "").substring(0, 70));
      var liveEsc = escapeHtml((lastLiveLine(item) || "").substring(0, 70));
      html += '<div class="sa-item" data-id="' + escapeHtml(item.task_id) + '" data-status="' + statusClass + '">';
      html += '<div class="sa-item-head">';
      html += '<span class="sa-item-status ' + statusClass + '"></span><span>' + statusLabel + ' · ' + fmtElapsed(item.elapsed_ms) + '</span>';
      html += '</div>';
      html += '<div class="sa-item-task" title="' + escapeHtml(item.task || "") + '">' + taskEsc + '</div>';
      if (liveEsc) html += '<div class="sa-item-live">' + liveEsc + '</div>';
      // v5.3.1: a RUNNING child can be steered and stopped from this list -
      // the same two verbs the model has as list_agents / send_message /
      // interrupt_agent, over the same local registry (POST /api/agents/*).
      if (running) {
        html += '<div class="sa-item-actions">';
        html += '<button type="button" class="btn-ghost sm sa-message" data-id="' + escapeHtml(item.task_id) + '">Message</button>';
        html += '<button type="button" class="btn-ghost sm sa-interrupt" data-id="' + escapeHtml(item.task_id) + '">Stop</button>';
        html += '</div>';
      }
      html += '</div>';
    });
    if (all.length > SUBAGENT_POPOVER_CAP) {
      var hidden = all.length - shown.length;
      html += '<button type="button" class="btn-ghost sm sa-more" id="sa-more">' +
        (folded ? "Show all " + all.length + " (" + hidden + " more)" : "Show fewer") +
        '</button>';
    }
  }
  // v3.0.3 R27: the unknown-session records are listed here, closed, and are
  // never mixed into the rows above (the rows above belong to THIS chat).
  html += subAgentUnknownSectionHtml(
    subAgentUnknownCount,
    subAgentUnknownItems,
    subAgentUnknownOpen,
    subAgentUnknownLoading
  );
  subagentList.innerHTML = html;
  var moreBtn = document.getElementById("sa-more");
  if (moreBtn) moreBtn.addEventListener("click", function () {
    subAgentListExpanded = !subAgentListExpanded;
    renderSubAgentDropdown();
  });
  subagentList.querySelectorAll(".sa-item").forEach(function (item) {
    item.addEventListener("click", function () {
      var id = item.getAttribute("data-id");
      var match = null;
      subAgentLiveItems.forEach(function (s) { if (s.task_id === id) match = s; });
      if (match) {
        // Done sub-agents: open the full report directly if we have it.
        if (match.status !== "running" && match.report_path) {
          openReport(match.report_path, "Sub-agent report");
        } else {
          openSubAgentView(id);
        }
        closeSubagentDropdown();
      }
    });
  });
  // v5.3.1: message + stop buttons for the running children. Both POST to the
  // local registry endpoints; a sent message is picked up at the child's next
  // step, a stop is cooperative (the child winds down on its own).
  subagentList.querySelectorAll(".sa-message").forEach(function (btn) {
    btn.addEventListener("click", function (e) {
      e.stopPropagation();
      var id = btn.getAttribute("data-id");
      var text = window.prompt("Message for this sub-agent. It is picked up at its next step.");
      if (!text || !text.trim()) return;
      subAgentControlPost("/api/agents/send", { agent: id, message: text.trim() }).then(function (d) {
        showToast(d && d.ok ? "Message delivered" : "Could not deliver the message", 3000);
      });
    });
  });
  subagentList.querySelectorAll(".sa-interrupt").forEach(function (btn) {
    btn.addEventListener("click", function (e) {
      e.stopPropagation();
      var id = btn.getAttribute("data-id");
      if (!window.confirm("Ask this sub-agent to stop? The stop is cooperative: it winds down on its own.")) return;
      subAgentControlPost("/api/agents/interrupt", { agent: id }).then(function (d) {
        showToast(d && d.ok ? "Stop requested" : "Could not stop the sub-agent", 3000);
      });
    });
  });
  var unknownToggle = document.getElementById("sa-unknown-toggle");
  if (unknownToggle) unknownToggle.addEventListener("click", function (e) {
    e.stopPropagation();
    toggleUnknownSubAgents();
  });
  var unknownClear = document.getElementById("sa-unknown-clear");
  if (unknownClear) unknownClear.addEventListener("click", function (e) {
    e.stopPropagation();
    clearUnknownSubAgents();
  });
}

function openSubAgentView(id) {
  if (!id) return;
  subAgentViewId = id;
  if (reportTitle) reportTitle.textContent = t("subagent.status");
  openDrawer(reportDrawer);
  renderSubAgentView();
}

function renderSubAgentView() {
  if (!subAgentViewId || !reportBody) return;
  var item = null;
  subAgentLiveItems.forEach(function (s) { if (s.task_id === subAgentViewId) item = s; });
  if (!item) {
    reportBody.innerHTML = '<div class="report-loading">' + (t("report.loading") || "Loading…") + "</div>";
    return;
  }
  var running = item.status === "running";
  var statusLabel = saStatusLabel(item.status);
  var statusClass = running ? "running" : (item.status === "cancelled" ? "cancelled" : "done");
  var h = '<div class="sa-view">';
  h += '<div class="sa-view-title">' + escapeHtml(item.task || "") + "</div>";
  h += '<div class="sa-view-meta"><span class="sa-item-status ' + statusClass + '"></span> ' + statusLabel + " · " + fmtElapsed(item.elapsed_ms) + " · " + (item.step || 0) + " steps · " + (item.tool_calls || 0) + " tool calls" + "</div>";
  var lines = (item.log || []).map(escapeHtml).join("\n");
  h += '<pre class="sa-view-log">' + (lines || "(no output yet)") + "</pre>";
  h += '<div class="sa-view-actions">';
  if (!running && item.report_path) {
    h += '<button type="button" class="btn-secondary sm" id="sa-view-open">' + "Open full report" + "</button>";
  }
  if (running) {
    // v3.0.6 (I-61): the button cannot stop ONE sub-agent. A sub-agent runs
    // synchronously inside its parent's spawn_agent call and shares the parent's
    // cancellation token, so the only thing this can do is stop the whole turn.
    // The old label ("Stop sub-agent") hid that: the other sub-agents and the
    // running steps died with it. Say what it does.
    h += '<button type="button" class="btn-ghost sm" id="sa-view-cancel" title="' +
      escapeHtml(t("sa.stopTurn.title", "Sub-agents share the parent's cancellation token, so this stops the whole turn")) + '">' +
      escapeHtml(t("sa.stopTurn", "Stop this turn")) + '</button>';
  }
  h += '</div>';
  h += "</div>";
  reportBody.innerHTML = h;
  var openBtn = document.getElementById("sa-view-open");
  if (openBtn) openBtn.addEventListener("click", function () {
    openReport(item.report_path, "Sub-agent report");
  });
  var cancelBtn = document.getElementById("sa-view-cancel");
  if (cancelBtn) cancelBtn.addEventListener("click", function () {
    cancelSubAgent(item.task_id);
  });
  if (reportBody.scrollTop != null) reportBody.scrollTop = reportBody.scrollHeight;
}

function toggleSubagentDropdown() {
  if (!subagentPopover) return;
  if (subagentPopover.classList.contains("hidden")) {
    renderSubAgentDropdown();
    subagentPopover.classList.remove("hidden");
  } else {
    subagentPopover.classList.add("hidden");
  }
}

function closeSubagentDropdown() {
  if (subagentPopover) subagentPopover.classList.add("hidden");
}

function pollContext() {
  if (!busy) return;
  fetch(apiUrl("/api/state")).then(function (r) { return r.json(); }).then(function (state) {
    updateContext(state.context_pct, state.retained_rounds, state.summary_text);
  }).catch(function (e) { softFail("pollContext", e); });
}

function updateContext(pct, retainedRounds, summaryText) {
  var chip = document.getElementById('memory-chip');
  var text = document.getElementById('memory-text');
  if (!chip || !text) return;
  if (pct === undefined || pct === null || Number(pct) <= 0) { chip.classList.add('hidden'); return; }
  chip.classList.remove('hidden');
  text.textContent = pct + '%';
  chip.style.setProperty('--mem-pct', pct + '%');
  chip.classList.remove('high', 'critical');
  if (pct >= 85) chip.classList.add('critical');
  else if (pct >= 60) chip.classList.add('high');
  // v3.0.6 (I-66): `summary_text` stays set long after the compaction, and this
  // runs every 5 s while a turn is live, so the SAME sentence was re-shown for
  // the whole turn and the toast never went away. Announce a summary once.
  if (summaryText) {
    if (lastSummaryText !== summaryText) {
      lastSummaryText = summaryText;
      showToast(summaryText, 5000);
    }
  } else {
    lastSummaryText = "";
  }
}
/// The last summary sentence already announced (v3.0.6, I-66).
let lastSummaryText = "";

// --- changes drawer ---
function openChangesDrawer() {
  closeDrawer(settingsDrawer);
  closeDrawer(sessionDrawer);
  openDrawer(changesDrawer);
  loadChanges(true);
}

function loadChanges(renderNow) {
  // v3.0 P5: same source as the chip — the per-session deliverables index.
  if (!currentSessionId) { updateChangesChip(0); return; }
  fetch(apiUrl("/api/deliverables?session=" + encodeURIComponent(currentSessionId)))
    .then(function (r) { return r.json(); })
    .then(function (d) {
      const items = (d && d.items) || [];
      updateChangesChip(items.length);
      if (renderNow || !changesDrawer.classList.contains("hidden")) {
        renderChanges(items);
      }
    })
    .catch(function (e) {
      // v3.0.6 (I-65): zeroing the chip on a failed read said "this conversation
      // delivered nothing", which is a claim nobody made. Keep the last known
      // count and report the failure like every other path in this file.
      softFail("refreshChanges", e);
    });
}

function refreshChanges() {
  // v3.0 P5: the chip counts THIS conversation's deliverables, not "the last six
  // task manifests, whoever they belonged to". A conversation with no session
  // yet has nothing to index, so the chip stays hidden instead of counting
  // other people's work.
  if (!currentSessionId) { updateChangesChip(0); return; }
  fetch(apiUrl("/api/deliverables?session=" + encodeURIComponent(currentSessionId)))
    .then(function (r) { return r.json(); })
    .then(function (d) {
      const items = (d && d.items) || [];
      updateChangesChip(items.length);
      if (!changesDrawer.classList.contains("hidden")) {
        renderChanges(items);
      }
    })
    .catch(function (e) { softFail("refreshChanges", e); });
}

function updateChangesChip(count) {
  if (!changesChip) return;
  if (count > 0) {
    changesChip.textContent = t("changes.count", { n: count });
    changesChip.classList.remove("hidden");
  } else {
    changesChip.classList.add("hidden");
  }
}

function renderChanges(items) {
  changesList.innerHTML = "";
  if (!items.length) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    const span = document.createElement("span");
    span.textContent = t("changes.empty");
    empty.appendChild(span);
    changesList.appendChild(empty);
    return;
  }
  items.forEach(function (it) {
    const item = document.createElement("div");
    item.className = "row-item";
    const icon = document.createElement("svg");
    icon.className = "ic sm row-icon";
    icon.innerHTML = '<use href="#i-' + (it.kind === "created" ? "plus" : "folder") + '"/>';
    const txt = document.createElement("div");
    txt.className = "row-text";
    txt.textContent = it.path;
    const sub = document.createElement("div");
    sub.className = "row-sub";
    let subTxt = changeKindLabel(it.kind);
    if (it.size) subTxt += " · " + formatSize(it.size);
    // v3.0 P5: say which turn produced it, so a list of paths is an index.
    if (it.task_title) subTxt += " · " + it.task_title;
    if (it.time) subTxt += " · " + new Date(it.time).toLocaleTimeString();
    sub.textContent = subTxt;
    const actions = document.createElement("div");
    actions.className = "toolbox-actions";
    const diffBtn = document.createElement("button");
    diffBtn.type = "button";
    diffBtn.className = "btn-ghost sm";
    diffBtn.textContent = t("common.diff");
    diffBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      showChangePreview(it.kind, it.path, it.backup_path, it.task_id);
    });
    const undoBtn = document.createElement("button");
    undoBtn.type = "button";
    undoBtn.className = "btn-ghost sm";
    undoBtn.textContent = t("btn.undo");
    undoBtn.addEventListener("click", function (e) {
      e.stopPropagation();
      // v3.0.6 (I-58): this button sits on ONE file row, so it undoes that file.
      undoTask(it.task_id || lastTaskId, undoBtn, it.path);
    });
    actions.appendChild(diffBtn);
    actions.appendChild(undoBtn);
    item.appendChild(icon);
    item.appendChild(txt);
    item.appendChild(sub);
    item.appendChild(actions);
    item.addEventListener("click", function () { showChangePreview(it.kind, it.path, it.backup_path, it.task_id); });
    changesList.appendChild(item);
  });
}

// --- content viewer (diff / file preview) ---
function openContentViewer(title, html) {
  closeContentViewer();
  const overlay = document.createElement("div");
  overlay.id = "content-viewer";
  const box = document.createElement("div");
  box.className = "content-viewer-box";
  const head = document.createElement("div");
  head.className = "content-viewer-head";
  const hTitle = document.createElement("span");
  hTitle.textContent = title;
  const close = document.createElement("button");
  close.type = "button";
  close.className = "content-viewer-close";
  close.setAttribute("aria-label", (typeof t === "function" ? t("title.close") : "Close"));
  close.innerHTML = '<svg class="ic sm"><use href="#i-x"/></svg>';
  close.addEventListener("click", closeContentViewer);
  head.appendChild(hTitle);
  head.appendChild(close);
  const body = document.createElement("div");
  body.className = "content-viewer-body diff-block";
  body.innerHTML = html;
  box.appendChild(head);
  box.appendChild(body);
  overlay.appendChild(box);
  overlay.addEventListener("click", function (e) { if (e.target === overlay) closeContentViewer(); });
  document.body.appendChild(overlay);
}

function closeContentViewer() {
  const el = document.getElementById("content-viewer");
  if (el) el.remove();
}

/// v3.0.6 (I-01): `/api/files/content` no longer serves the agent's private
/// state, and the pre-image of a changed file lives in the journal. The server
/// resolves the pair (task, original path) through that task's manifest and
/// answers with the backup, so the diff keeps its "before" side without the
/// preview route ever taking an arbitrary path into the journal.
function readBackupContent(taskId, path) {
  const scope = taskId
    ? "task=" + encodeURIComponent(taskId)
    : "session=" + encodeURIComponent(currentSessionId || "");
  return fetch(apiUrl("/api/preimage?" + scope + "&path=" + encodeURIComponent(path)))
    .then(function (r) { return r.json(); })
    .then(function (data) { return data && data.ok && typeof data.content === "string" ? data.content : null; })
    .catch(function () { return null; });
}

/// Read a file for the diff viewer.
///
/// v3.0.6 (I-37): an IMAGE deliverable used to come back as an empty string, so
/// the viewer always said "Cannot read file" for the files that cannot be
/// text-diffed. The server sends a data URI for images; hand that back and let
/// the viewer show it.
function readFileContent(path) {
  return fetch(apiUrl("/api/files/content?path=" + encodeURIComponent(path)))
    .then(function (r) { return r.json(); })
    .then(function (data) {
      if (!data) return "";
      if (typeof data.image === "string" && data.image) return data.image;
      if (data.ok) return data.content || "";
      return "";
    })
    .catch(function () { return ""; });
}

function computeUnifiedDiff(before, after) {
  const a = before.split("\n");
  const b = after.split("\n");
  const lines = ["--- original", "+++ current"];
  let i = 0, j = 0;
  while (i < a.length || j < b.length) {
    if (i < a.length && j < b.length && a[i] === b[j]) {
      lines.push(" " + a[i]);
      i++; j++;
    } else if (j < b.length && (i >= a.length || b.indexOf(a[i], j) === -1)) {
      lines.push("+" + b[j]);
      j++;
    } else if (i < a.length) {
      lines.push("-" + a[i]);
      i++;
    } else {
      break;
    }
  }
  return lines;
}

function renderDiffLines(lines) {
  const out = [];
  lines.forEach(function (line) {
    if (line.charAt(0) === "+") {
      out.push('<div class="diff-line-add">' + escapeHtml(line) + "</div>");
    } else if (line.charAt(0) === "-") {
      out.push('<div class="diff-line-del">' + escapeHtml(line) + "</div>");
    } else {
      out.push('<div>' + escapeHtml(line) + "</div>");
    }
  });
  return out.join("");
}

function showChangePreview(kind, path, backupPath, taskId) {
  if (!path) return;
  const name = path.split(/[\\/]/).pop() || path;
  const label = changeKindLabel(kind) + " — " + name;
  if (kind === "modified" && backupPath) {
    Promise.all([readBackupContent(taskId || lastTaskId, path), readFileContent(path)]).then(function (parts) {
      if (parts[0] == null) {
        // v3.0.6 (I-64): "the original could not be read" is NOT "the whole file
        // was added". Say which one happened instead of painting it green.
        openContentViewer(label, '<div class="diff-empty">' + escapeHtml(t("changes.no_baseline", "The original version is unavailable, so no diff can be shown")) + '</div>');
        return;
      }
      const diff = computeUnifiedDiff(parts[0], parts[1]);
      openContentViewer(label, diff.length ? renderDiffLines(diff) : '<div class="diff-empty">' + "No differences" + '</div>');
    });
  } else {
    readFileContent(path).then(function (content) {
      openContentViewer(label, content
        ? '<div class="diff-line-add">' + escapeHtml(content).replace(/\n/g, "</div>\n<div class=\"diff-line-add\">") + "</div>"
        : '<div class="diff-empty">' + "Cannot read file" + '</div>');
    });
  }
}

// ===== v3.1.2 (G08): full-text search panel ================================
// The sidebar search box now searches message content as well as titles. The
// server groups hits by conversation and returns snippets with UTF-16 highlight
// ranges plus message_id/seq, so a click opens the conversation and scrolls to
// the exact message. Everything is rendered with textContent/<mark> nodes.
var sessionContentSearch = {
  timer: null,
  seq: 0,
  query: "",
  archived: false,
  limit: 20,
  nextOffset: 0,
  totalHits: 0,
  totalSessions: 0,
  titleMatches: [],
  groups: [],
  hasMore: false,
  loading: false,
  error: "",
  status: ""
};

function splitHighlightSegments(text, highlights) {
  var s = String(text == null ? "" : text);
  if (!highlights || !highlights.length) return s.length ? [{ text: s, hit: false }] : [];
  var ranges = [];
  highlights.forEach(function (h) {
    var a = Math.max(0, Number(h.start) || 0);
    var b = Math.max(a, Number(h.end) || 0);
    if (b > s.length) b = s.length;
    if (b > a) ranges.push([a, b]);
  });
  ranges.sort(function (x, y) { return x[0] - y[0] || x[1] - y[1]; });
  var merged = [];
  ranges.forEach(function (range) {
    var last = merged[merged.length - 1];
    if (last && range[0] <= last[1]) {
      if (range[1] > last[1]) last[1] = range[1];
    } else {
      merged.push([range[0], range[1]]);
    }
  });
  var out = [];
  var cur = 0;
  merged.forEach(function (range) {
    if (range[0] > cur) out.push({ text: s.slice(cur, range[0]), hit: false });
    out.push({ text: s.slice(range[0], range[1]), hit: true });
    cur = range[1];
  });
  if (cur < s.length) out.push({ text: s.slice(cur), hit: false });
  return out;
}

function computeHighlightRanges(text, query) {
  var s = String(text == null ? "" : text);
  var q = String(query == null ? "" : query).trim();
  if (!q) return [];
  var lower = s.toLowerCase();
  var terms = q.split(/\s+/).filter(function (x) { return x.length > 0; });
  var ranges = [];
  terms.forEach(function (term) {
    var needle = term.toLowerCase();
    if (!needle) return;
    var from = 0;
    while (from <= lower.length - needle.length) {
      var at = lower.indexOf(needle, from);
      if (at < 0) break;
      ranges.push({ start: at, end: at + needle.length });
      from = at + Math.max(1, needle.length);
    }
  });
  return ranges;
}

function renderHighlightedText(el, text, highlights) {
  var segs = splitHighlightSegments(text, highlights);
  segs.forEach(function (seg) {
    if (seg.hit) {
      var mark = document.createElement("mark");
      mark.textContent = seg.text;
      el.appendChild(mark);
    } else {
      el.appendChild(document.createTextNode(seg.text));
    }
  });
  return el;
}

function searchRoleLabel(role) {
  if (role === "user") return t("search.role.user");
  if (role === "assistant") return t("search.role.assistant");
  if (role === "compaction" || role === "summary") return t("search.role.compaction");
  return t("search.role.other");
}

function searchElements() {
  return {
    drawer: document.getElementById("session-drawer"),
    panel: document.getElementById("session-search-panel"),
    summary: document.getElementById("search-summary"),
    status: document.getElementById("search-status"),
    results: document.getElementById("search-results"),
    more: document.getElementById("search-more"),
    archived: document.getElementById("search-include-archived")
  };
}

function scheduleSessionContentSearch(query) {
  var q = String(query == null ? "" : query).trim();
  var el = searchElements();
  if (sessionContentSearch.timer) {
    clearTimeout(sessionContentSearch.timer);
    sessionContentSearch.timer = null;
  }
  if (!q) {
    sessionContentSearch.seq += 1;
    sessionContentSearch.query = "";
    sessionContentSearch.titleMatches = [];
    sessionContentSearch.groups = [];
    sessionContentSearch.hasMore = false;
    sessionContentSearch.error = "";
    sessionContentSearch.status = "";
    sessionContentSearch.loading = false;
    if (el.panel) el.panel.classList.add("hidden");
    if (el.drawer) el.drawer.classList.remove("searching");
    return;
  }
  if (el.panel) el.panel.classList.remove("hidden");
  if (el.drawer) el.drawer.classList.add("searching");
  if (q !== sessionContentSearch.query) {
    sessionContentSearch.query = q;
    sessionContentSearch.error = "";
    sessionContentSearch.status = "";
    sessionContentSearch.nextOffset = 0;
    sessionContentSearch.totalHits = 0;
    sessionContentSearch.totalSessions = 0;
    sessionContentSearch.titleMatches = [];
    sessionContentSearch.groups = [];
    sessionContentSearch.hasMore = false;
  }
  sessionContentSearch.timer = setTimeout(function () {
    sessionContentSearch.timer = null;
    runSessionContentSearch(false);
  }, 120);
}

function runSessionContentSearch(append) {
  var el = searchElements();
  var typed = sessionSearchEl ? (sessionSearchEl.value || "") : sessionContentSearch.query;
  var q = String(typed || "").trim();
  if (!q) return Promise.resolve();
  if (append && sessionContentSearch.loading) return Promise.resolve();
  var mySeq = ++sessionContentSearch.seq;
  var offset = append ? sessionContentSearch.nextOffset : 0;
  var archived = !!(el.archived && el.archived.checked);
  sessionContentSearch.query = q;
  sessionContentSearch.archived = archived;
  sessionContentSearch.loading = true;
  sessionContentSearch.error = "";
  if (!append) {
    sessionContentSearch.titleMatches = [];
    sessionContentSearch.groups = [];
    sessionContentSearch.totalHits = 0;
    sessionContentSearch.totalSessions = 0;
    sessionContentSearch.hasMore = false;
  }
  renderSessionSearch();
  var params = new URLSearchParams();
  params.set("q", q);
  params.set("scope", "all");
  params.set("limit", String(sessionContentSearch.limit));
  params.set("offset", String(offset));
  if (archived) params.set("archived", "1");
  return fetch(apiUrl("/api/sessions/search?" + params.toString()))
    .then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (data) {
        if (!r.ok || !data || data.ok === false) {
          throw new Error((data && (data.message || data.error)) || ("HTTP " + r.status));
        }
        return data;
      });
    })
    .then(function (data) {
      if (mySeq !== sessionContentSearch.seq) return;
      sessionContentSearch.loading = false;
      sessionContentSearch.totalHits = Number(data.total_hits) || 0;
      sessionContentSearch.totalSessions = Number(data.total_sessions) || 0;
      sessionContentSearch.hasMore = !!data.has_more;
      sessionContentSearch.status = data.index_status || "ok";
      var incomingTitles = Array.isArray(data.title_matches) ? data.title_matches : [];
      var incomingGroups = Array.isArray(data.content_groups) ? data.content_groups : [];
      var pageHits = 0;
      incomingGroups.forEach(function (g) {
        pageHits += (g && Array.isArray(g.hits)) ? g.hits.length : 0;
      });
      sessionContentSearch.nextOffset = offset + pageHits;
      if (append) {
        var seenTitles = {};
        sessionContentSearch.titleMatches.forEach(function (s) { seenTitles[s.id] = true; });
        incomingTitles.forEach(function (s) {
          if (seenTitles[s.id]) return;
          seenTitles[s.id] = true;
          sessionContentSearch.titleMatches.push(s);
        });
        var bySession = {};
        sessionContentSearch.groups.forEach(function (g) { bySession[g.session.id] = g; });
        incomingGroups.forEach(function (g) {
          var existing = bySession[g.session.id];
          if (!existing) {
            sessionContentSearch.groups.push(g);
            bySession[g.session.id] = g;
            return;
          }
          var seen = {};
          existing.hits.forEach(function (h) { seen[String(h.message_id)] = true; });
          (g.hits || []).forEach(function (h) {
            var key = String(h.message_id);
            if (seen[key]) return;
            seen[key] = true;
            existing.hits.push(h);
          });
          existing.hit_count = existing.hits.length;
        });
      } else {
        sessionContentSearch.titleMatches = incomingTitles;
        sessionContentSearch.groups = incomingGroups;
      }
      renderSessionSearch();
    })
    .catch(function (err) {
      if (mySeq !== sessionContentSearch.seq) return;
      sessionContentSearch.loading = false;
      sessionContentSearch.error = (err && err.message) ? err.message : String(err);
      renderSessionSearch();
    });
}

function appendSearchSessionMeta(row, session, query) {
  var meta = document.createElement("span");
  meta.className = "search-row-meta";
  if (session && session.archived) {
    var tag = document.createElement("span");
    tag.className = "search-archived-tag";
    tag.textContent = t("search.archivedTag");
    meta.appendChild(tag);
  }
  var when = (session && typeof sessionRelTime === "function") ? sessionRelTime(session.updated_at) : "";
  if (when) {
    var tm = document.createElement("span");
    tm.className = "search-row-time";
    tm.textContent = when;
    meta.appendChild(tm);
  }
  if (meta.childNodes.length) row.appendChild(meta);
}

function renderSessionSearch() {
  var el = searchElements();
  if (!el.results || !el.panel) return;
  el.results.innerHTML = "";
  var st = sessionContentSearch;
  if (el.summary) {
    var summary = "";
    if (st.totalHits > 0) summary = t("search.summary", { hits: st.totalHits, sessions: st.totalSessions });
    else if (st.titleMatches.length > 0) summary = t("search.titleOnlySummary", { n: st.titleMatches.length });
    el.summary.textContent = summary;
  }
  if (el.more) {
    el.more.classList.toggle("hidden", !st.hasMore);
    el.more.disabled = st.loading;
    el.more.textContent = st.loading ? t("search.loadingMore") : t("search.more");
  }
  if (el.status) {
    var statusText = "";
    var isError = false;
    if (st.loading && !st.groups.length && !st.titleMatches.length) {
      statusText = t("search.searching");
    } else if (st.error) {
      statusText = t("search.failed") + ": " + st.error;
      isError = true;
    } else if (st.status === "rebuilt") {
      statusText = t("search.indexRebuilt");
    } else if (st.status === "degraded") {
      statusText = t("search.degraded");
    } else if (!st.groups.length && !st.titleMatches.length) {
      statusText = t("search.noResults");
    }
    el.status.textContent = statusText;
    el.status.classList.toggle("hidden", !statusText);
    el.status.classList.toggle("search-status-error", isError);
    if (st.error) {
      var retry = document.createElement("button");
      retry.type = "button";
      retry.className = "btn-ghost sm";
      retry.textContent = t("search.retry");
      retry.addEventListener("click", function () { runSessionContentSearch(false); });
      el.status.appendChild(retry);
    }
  }
  if (st.titleMatches.length) {
    var titleHead = document.createElement("div");
    titleHead.className = "search-section-title";
    titleHead.textContent = t("search.titles");
    el.results.appendChild(titleHead);
    st.titleMatches.forEach(function (s) {
      var row = document.createElement("button");
      row.type = "button";
      row.className = "search-row search-title-row";
      if (s.id === currentSessionId) row.classList.add("active");
      var label = document.createElement("span");
      label.className = "search-row-title";
      renderHighlightedText(label, s.title || "", computeHighlightRanges(s.title || "", st.query));
      row.appendChild(label);
      appendSearchSessionMeta(row, s, st.query);
      row.addEventListener("click", function () { openSearchSession(s); });
      el.results.appendChild(row);
    });
  }
  if (st.groups.length) {
    var msgHead = document.createElement("div");
    msgHead.className = "search-section-title";
    msgHead.textContent = t("search.messages");
    el.results.appendChild(msgHead);
    st.groups.forEach(function (g) {
      var group = document.createElement("div");
      group.className = "search-group";
      var head = document.createElement("button");
      head.type = "button";
      head.className = "search-group-head";
      var gTitle = document.createElement("span");
      gTitle.className = "search-row-title";
      renderHighlightedText(gTitle, g.session.title || "", computeHighlightRanges(g.session.title || "", st.query));
      head.appendChild(gTitle);
      appendSearchSessionMeta(head, g.session, st.query);
      head.addEventListener("click", function () { openSearchSession(g.session); });
      group.appendChild(head);
      (g.hits || []).forEach(function (hit) {
        var btn = document.createElement("button");
        btn.type = "button";
        btn.className = "search-hit";
        var meta = document.createElement("span");
        meta.className = "search-hit-meta";
        meta.textContent = "#" + hit.message_id + " · " + searchRoleLabel(hit.role) + (hit.ts ? " · " + String(hit.ts).slice(0, 19) : "");
        btn.appendChild(meta);
        var snip = document.createElement("span");
        snip.className = "search-snippet";
        renderHighlightedText(snip, hit.snippet || "", hit.highlights || []);
        btn.appendChild(snip);
        btn.addEventListener("click", function () { jumpToSearchHit(g.session, hit); });
        group.appendChild(btn);
      });
      el.results.appendChild(group);
    });
  }
}

function openSearchSession(session) {
  if (!session || !session.id) return;
  if (typeof selectSession === "function") selectSession(session.id, { title: session.title });
}

function flashSearchTargetNode(node) {
  if (!node) return;
  try {
    node.scrollIntoView({ block: "center" });
  } catch (e) {
    try { node.scrollIntoView(); } catch (e2) {}
  }
  node.classList.add("search-jump-target");
  if (node._searchJumpTimer) clearTimeout(node._searchJumpTimer);
  node._searchJumpTimer = setTimeout(function () {
    node._searchJumpTimer = null;
    node.classList.remove("search-jump-target");
  }, 6000);
}

function revealSearchHit(messageId) {
  var token = historyLoadToken;
  var sessionId = currentSessionId;
  var tries = 0;
  function attempt() {
    if (token !== historyLoadToken || sessionId !== currentSessionId) return;
    var node = null;
    try {
      node = messageListEl.querySelector('[data-mid="' + String(messageId) + '"]');
    } catch (e) {}
    if (node) {
      flashSearchTargetNode(node);
      return;
    }
    if (!historyHasMore || historyLoading || tries >= 200) {
      showToast(t("search.hitGone"), 2600, true);
      return;
    }
    tries += 1;
    return loadEarlierHistory().then(attempt);
  }
  return attempt();
}

function jumpToSearchHit(session, hit) {
  if (!session || !session.id || !hit) return;
  try {
    if (typeof selectSession === "function") {
      selectSession(session.id, { title: session.title, focusMessageId: hit.message_id });
    }
  } catch (e) {
    softFail("jumpToSearchHit", e);
  }
}

(function () {
  var el = searchElements();
  if (el.archived) {
    el.archived.addEventListener("change", function () {
      sessionContentSearch.archived = !!el.archived.checked;
      var q = sessionSearchEl ? (sessionSearchEl.value || "").trim() : sessionContentSearch.query;
      if (q) runSessionContentSearch(false);
    });
  }
  if (el.more) {
    el.more.addEventListener("click", function () {
      if (sessionContentSearch.loading || !sessionContentSearch.hasMore) return;
      runSessionContentSearch(true);
    });
  }
})();


function preprocessModelText(text) {
  if (!text) return text;
  // 0) Normalize full-width structural punctuation that Chinese IMEs emit, so
  //    headings/tables/quotes are still recognized by the parser. A non-breaking
  //    space is treated as a normal space too.
  const normalized = String(text)
    .replace(/\u00A0/g, " ")
    .replace(/\uFF5C/g, "|")   // fullwidth vertical bar
    .replace(/\uFF0D/g, "-")   // fullwidth hyphen-minus
    .replace(/\uFF03/g, "#")   // fullwidth number sign
    .replace(/\uFF0A/g, "*");  // fullwidth asterisk

  const BLOCK_START = /^\s*(#{1,6}\s|>\s?|[-*+]\s|\d+[.)]\s|\|.*\||```|~~~|<\/?[a-z]|----+)/;
  // A line containing a pipe is a GFM table row. Models frequently emit tables
  // WITHOUT outer pipes ("Name | Age"), which BLOCK_START's `\|.*\|` misses.
  const isTableRow = function (s) { return s.indexOf("|") !== -1; };
  const isBlock = function (s) { return BLOCK_START.test(s) || isTableRow(s); };
  const lines = normalized.split("\n");
  const out = [];
  let inFence = false;
  let prose = [];
  let prevNonBlank = "";
  // Keep tables as standalone blocks: GFM requires a blank line around a table
  // so it can start/end at a block boundary.
  const pushBlock = function (s) {
    const last = out.length ? out[out.length - 1] : "";
    if (isTableRow(s) && last.trim() !== "" && !isTableRow(last)) out.push("");
    if (!isTableRow(s) && s.trim() !== "" && isTableRow(last)) out.push("");
    out.push(s);
  };
  const flushProse = function () {
    if (prose.length === 0) return;
    let joined = prose.join(" ");
    joined = joined.replace(/\s+/g, " ").trim();
    joined = normalizeCjkSpacing(joined);
    if (joined) pushBlock(joined);
    prose = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trim();
    if (/^\s*(```|~~~)/.test(trimmed)) {
      flushProse();
      inFence = !inFence;
      out.push(line);
      prevNonBlank = line;
      continue;
    }
    if (inFence) {
      out.push(line);
      prevNonBlank = line;
      continue;
    }
    if (trimmed === "") {
      const next = (lines[i + 1] || "").trim();
      // Drop a blank line that sits INSIDE a table (between two table rows): a
      // single blank line terminates a GFM table and it renders as loose text.
      if (isTableRow(prevNonBlank) && isTableRow(next)) continue;
      // Otherwise a blank line before a block-level element is a structural
      // separator (headings/lists/tables need it); keep it. A blank line inside
      // broken streamed prose is merged.
      if (next && isBlock(lines[i + 1] || "")) {
        flushProse();
        out.push("");
      }
      continue;
    }
    if (isBlock(line)) {
      flushProse();
      pushBlock(line);
      prevNonBlank = line;
      continue;
    }
    prose.push(line);
    prevNonBlank = line;
  }
  flushProse();
  return out.join("\n").replace(/\n{3,}/g, "\n\n");
}

// v1.0.2: normalize model output for CJK layout. Two defects happen together:
// 1) the model inserts blank lines between short Chinese chunks -> marked makes
//    many 2-char <p> blocks (vertical "text pillar");
// 2) the model pads every CJK char / path token with spaces.
// Re-join consecutive short Chinese paragraphs AND strip CJK-internal spaces.
// Code blocks / lists / quotes / tables / URLs / English words are untouched.
function mergeShortParagraphs(html) {
  if (!html) return html;
  let doc;
  try {
    doc = new DOMParser().parseFromString(html, "text/html");
  } catch (e) {
    return html;
  }
  const body = doc.body;
  if (!body) return html;
  const MAX_LEN = 30; // chars (post-normalization); paragraphs shorter than this are candidates
  let i = 0;
  const kids = Array.prototype.slice.call(body.childNodes).filter(function (n) { return n.nodeType === 1; });
  while (i < kids.length) {
    if (isShortCnParagraph(kids[i])) {
      // Collect a run of consecutive short CN <p> siblings.
      let j = i;
      const group = [];
      while (j < kids.length && isShortCnParagraph(kids[j])) {
        group.push(kids[j]);
        j++;
      }
      if (group.length >= 2) {
        const merged = doc.createElement("p");
        let text = "";
        group.forEach(function (p) {
          if (p.textContent) text += p.textContent;
          p.remove();
        });
        merged.textContent = normalizeCjkSpacing(text);
        // Insert before the next remaining node.
        const ref = kids[j];
        if (ref && ref.parentNode === body) {
          body.insertBefore(merged, ref);
        } else {
          body.appendChild(merged);
        }
        // Re-scan from the merged node (it may join with more).
        kids.splice(i, group.length, merged);
        i += 0;
        continue;
      }
    }
    i++;
  }
  // Also normalize spacing inside ANY remaining block text elements (p / h1-h6
  // / li / td / th) — they may carry the same CJK-padding defect without being
  // split into short paragraphs. Code blocks are left untouched.
  const textEls = body.querySelectorAll("p, h1, h2, h3, h4, h5, h6, li, td, th");
  textEls.forEach(function (el) {
    // Never rewrite an element that carries inline markup — replacing
    // textContent would silently drop <strong>/<em>/links inside cells/cells.
    if (el.querySelector("pre, code, img, table, ul, ol, blockquote, a, br, strong, em, b, i, span")) return;
    const t = el.textContent;
    if (t && /[\u4E00-\u9FFF]/.test(t) && /\s/.test(t)) {
      const n = normalizeCjkSpacing(t);
      if (n !== t) el.textContent = n;
    }
  });
  return body.innerHTML;
}

// Language-agnostic, script-aware spacing normalizer.
//
// Instead of hard-coding "English" or "Chinese", we classify characters by
// Unicode SCRIPT (property escapes, supported by the Chromium WebView):
//  - "space-less" scripts (Han, Hiragana, Katakana, Hangul, Bopomofo, Thai,
//    Lao, Khmer, Myanmar, Tibetan + CJK punctuation) are written without
//    inter-word spaces -> a space BETWEEN two such chars is a BPE-padding
//    artifact and is removed;
//  - every space-separated script (Latin, Cyrillic, Greek, Arabic, Hebrew,
//    Devanagari, Tamil, Georgian, ...) keeps its word spaces, so English,
//    French, German, Russian, Hindi, ... all render correctly;
//  - over-padded single-letter runs from ANY script ("d o n e", a spaced word
//    in any alphabet) are rejoined — detected as 4+ consecutive 1-char tokens;
//  - path/version artifacts are repaired ("C :\ Users", "4 . 1 . 13").
const NOSPACE_SCRIPT =
  "\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Hangul}" +
  "\\p{Script=Bopomofo}\\p{Script=Thai}\\p{Script=Lao}\\p{Script=Khmer}" +
  "\\p{Script=Myanmar}\\p{Script=Tibetan}\\u3000-\\u303F\\uFF00-\\uFFEF";
const CJK_ADJ_RE = new RegExp("([" + NOSPACE_SCRIPT + "])\\s+(?=[" + NOSPACE_SCRIPT + "])", "gu");
// 4+ consecutive single-letter tokens separated by single spaces (any script).
const PADDED_RUN_RE = /(?<![\p{L}])([\p{L}](?: [\p{L}]){3,})(?![\p{L}])/gu;

function normalizeCjkSpacing(s) {
  if (!s) return s;
  let out = s.replace(/[ \t]+/g, " ");

  // Path/version artifacts (language-agnostic).
  out = out.replace(/([A-Za-z])\s*:\s*\\/g, "$1:\\").replace(/([A-Za-z])\s*:\s*\//g, "$1:/");
  out = out.replace(/(\d)\s*\.\s*(?=\d)/g, "$1.");
  out = out.replace(/\s*\\\s*/g, "\\");

  // Remove spaces strictly between two space-less-script characters.
  out = out.replace(CJK_ADJ_RE, "$1");

  // Rejoin over-padded single-character runs ("d o n e" -> "done").
  try {
    out = out.replace(PADDED_RUN_RE, function (run) { return run.replace(/ /g, ""); });
  } catch (e) {}

  return out;
}

function isShortCnParagraph(node) {
  if (!node || node.nodeType !== 1) return false;
  if (node.tagName.toLowerCase() !== "p") return false;
  if (node.querySelector("pre, code, img, table, ul, ol, blockquote, a, br, strong, em, b, i, span")) return false;
  const t = normalizeCjkSpacing((node.textContent || "").trim());
  if (t.length === 0 || t.length > 30) return false;
  // Mostly CJK? Allow CJK + common punctuation/spaces.
  let cn = 0;
  for (let k = 0; k < t.length; k++) {
    const c = t.charCodeAt(k);
    if ((c >= 0x4E00 && c <= 0x9FFF) || (c >= 0x3000 && c <= 0x303F) || c >= 0xFF00) cn++;
  }
  return cn >= Math.ceil(t.length * 0.5);
}

// v1.0.112: a richer reading surface for model output.
//
// Adds, idempotently (streaming updates call it repeatedly):
//   * a language chip + Copy button above every code block,
//   * GitHub-style callouts — `> [!NOTE]` / [!TIP] / [!WARNING] … —
//   * task-list styling for GFM checkboxes.
// ===== v1.0.133 — TeX formulas in markdown ================================
// KaTeX runs entirely offline: katex.min.js is served from the local asset
// table and every font is a data URL inside katex.min.css. Nothing is fetched
// from a CDN and the CSP needs no relaxation.
//
// Rendering is intentionally post-markdown: code fences are already protected
// by .code-block/pre, and only text nodes outside pre/code/.katex are scanned.
// A half-written formula in the unstable tail stays raw until its block becomes
// stable or the message is flushed.
function splitMathSegments(text) {
  var s = String(text || "");
  var out = [];
  if (!s || (s.indexOf("$") === -1 && s.indexOf("\\(") === -1 && s.indexOf("\\[") === -1)) {
    return out;
  }
  // (?<!\\) keeps an escaped dollar literal; $$ and \[...\] are display math.
  var re = /(?<!\\)\$\$([\s\S]+?)\$\$|\\\[([\s\S]+?)\\\]|\\\(([\s\S]+?)\\\)|(?<!\\)\$([^$\n]+?)\$/g;
  var m;
  while ((m = re.exec(s))) {
    var tex;
    var display = false;
    if (m[1] !== undefined) { tex = m[1]; display = true; }
    else if (m[2] !== undefined) { tex = m[2]; display = true; }
    else if (m[3] !== undefined) { tex = m[3]; }
    else { tex = m[4]; }
    if (!tex || !tex.trim()) continue;
    if (!display) {
      // "$5", "$1,200" are currency, not TeX; "$5 and $10" has a trailing
      // space before the closing dollar and is rejected here as well.
      if (/^\s|\s$/.test(tex)) continue;
      if (/^\d[\d,.]*$/.test(tex.trim())) continue;
      if (/^\d[\d,.]*\s+[A-Za-z]/.test(tex.trim())) continue;
    }
    out.push({
      start: m.index,
      end: m.index + m[0].length,
      tex: tex.trim(),
      display: display
    });
  }
  return out;
}

function replaceMathNode(node) {
  if (!node || !node.parentNode) return;
  var text = node.nodeValue || "";
  var segs = splitMathSegments(text);
  if (!segs.length) return;
  var frag = document.createDocumentFragment();
  var pos = 0;
  for (var i = 0; i < segs.length; i++) {
    var seg = segs[i];
    if (seg.start > pos) frag.appendChild(document.createTextNode(text.slice(pos, seg.start)));
    var host = document.createElement("span");
    host.className = seg.display ? "math-display" : "math-inline";
    try {
      window.katex.render(seg.tex, host, {
        displayMode: seg.display,
        throwOnError: false,
        strict: "ignore",
        trust: false,
        output: "htmlAndMathml"
      });
    } catch (e) {
      host.textContent = text.slice(seg.start, seg.end);
    }
    frag.appendChild(host);
    pos = seg.end;
  }
  if (pos < text.length) frag.appendChild(document.createTextNode(text.slice(pos)));
  node.parentNode.replaceChild(frag, node);
}

function renderMath(root) {
  if (!root || !window.katex || !window.katex.render) return;
  if (!document.createTreeWalker) return;
  var walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: function (node) {
      var p = node.parentNode;
      if (!p || p.nodeType !== 1) return NodeFilter.FILTER_REJECT;
      var tag = p.nodeName;
      if (tag === "CODE" || tag === "PRE" || tag === "SCRIPT" || tag === "STYLE" || tag === "TEXTAREA") {
        return NodeFilter.FILTER_REJECT;
      }
      if (p.closest && p.closest("pre, code, .katex, .katex-display, .code-block")) {
        return NodeFilter.FILTER_REJECT;
      }
      var v = node.nodeValue || "";
      if (v.indexOf("$") === -1 && v.indexOf("\\(") === -1 && v.indexOf("\\[") === -1) {
        return NodeFilter.FILTER_REJECT;
      }
      return NodeFilter.FILTER_ACCEPT;
    }
  });
  var nodes = [];
  while (walker.nextNode()) nodes.push(walker.currentNode);
  for (var i = 0; i < nodes.length; i++) replaceMathNode(nodes[i]);
}

// v4.3.0: thinking-block markdown rendering + collapse toggle. These live in
// this slice (same program, loaded after app-chat) so every client slice stays
// under the 4000-line authoring budget.
// v4.2.3 (req 5): reasoning text is markdown and must go through the SAME
// sanitize/render pipeline as the answer. The block keeps its content inside
// an inner .ref-think-body so the collapsed state can still show the one-line
// "thought for Ns" label while the expanded state lays out real blocks.
function thinkFullText(el) {
  if (!el) return "";
  if (el._fullText != null && String(el._fullText).length) return String(el._fullText);
  if (el.dataset && el.dataset.full != null) return String(el.dataset.full);
  return "";
}

// v5.0: signature of one rendered block, used to keep the unchanged prefix
// alive across streaming re-renders. Only top-level blocks are compared, so
// the DOM stays untouched above the growing tail (no reflow, no re-fade).
function thinkBlockSig(node) {
  if (!node) return "";
  var tag = node.tagName || node.nodeName || "";
  // The fade classes are transient decoration, not block identity.
  var cls = String(node.className || "").replace(/\bstream-fade\b|\bref-fade\b/g, "").replace(/\s+/g, " ").trim();
  var txt = node.textContent || "";
  return tag + "|" + cls + "|" + txt;
}

function thinkReducedMotion() {
  try {
    if (typeof streamReducedMotion === "function") return !!streamReducedMotion();
    if (typeof window !== "undefined" && window.matchMedia) {
      return !!window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    }
  } catch (e) { /* motion preference is best-effort */ }
  return false;
}

// Streaming thought DOM sync (v5.2.0 no-flash fix):
// Earlier versions compared whole top-level block textContent signatures and
// removed/re-appended every block from the first mismatch. A single growing
// paragraph or list therefore got detached and re-created on EVERY reasoning
// delta, replaying .stream-fade (opacity 0 -> .7) across the entire visible text
// several times per second. Now matching nodes stay mounted in place and only
// their text children are updated; fade is applied ONLY to genuinely new
// top-level blocks, and flush renders one clean static document.
function thinkIsTextNode(n) {
  if (!n) return false;
  if (n.nodeType === 3 || n.nodeType === 8) return true;
  var t = n.tagName || n.nodeName || "";
  return String(t).toLowerCase() === "#text";
}

function thinkNodesSameKind(a, b) {
  if (!a || !b) return false;
  if (thinkIsTextNode(a) || thinkIsTextNode(b)) return thinkIsTextNode(a) && thinkIsTextNode(b);
  var ta = String(a.tagName || a.nodeName || "").toUpperCase();
  var tb = String(b.tagName || b.nodeName || "").toUpperCase();
  return ta === tb;
}

function thinkChildNodes(n) {
  if (!n) return [];
  if (n.childNodes) return Array.prototype.slice.call(n.childNodes);
  return Array.prototype.slice.call(n.children || []);
}

function thinkMarkNewBlockFade(node) {
  if (thinkIsTextNode(node) || !node.classList || !node.classList.add) return;
  node.classList.add("stream-fade");
  node.classList.add("ref-fade");
  if (node.style && typeof STREAM_FADE_MS !== "undefined") {
    node.style.animationDuration = STREAM_FADE_MS + "ms";
  }
}

// Recursively sync existing element children in place. Existing elements are
// never detached, never have their class attribute rewritten, and never gain
// fade classes, so their computed opacity stays constant (no animation replay
// and no height/max-height transition). Only child nodes with no counterpart
// are inserted, and surplus child nodes are removed.
function thinkSyncExistingChildren(target, source) {
  if (thinkIsTextNode(target)) {
    if ((target.textContent || "") !== (source.textContent || "")) target.textContent = source.textContent || "";
    return;
  }
  var oldKids = thinkChildNodes(target);
  var newKids = thinkChildNodes(source);
  var common = Math.min(oldKids.length, newKids.length);
  for (var i = 0; i < common; i += 1) {
    var o = oldKids[i];
    var n = newKids[i];
    if (!thinkNodesSameKind(o, n)) {
      if (target.insertBefore) target.insertBefore(n, o);
      target.removeChild(o);
    } else if (thinkIsTextNode(o)) {
      if ((o.textContent || "") !== (n.textContent || "")) o.textContent = n.textContent || "";
    } else if (thinkBlockSig(o) !== thinkBlockSig(n)) {
      thinkSyncExistingChildren(o, n);
    }
  }
  for (var k = oldKids.length - 1; k >= common; k -= 1) {
    target.removeChild(oldKids[k]);
  }
  for (var m = common; m < newKids.length; m += 1) {
    target.appendChild(newKids[m]);
  }
}

function thinkApplyStaged(body, staged, fade) {
  var oldKids = thinkChildNodes(body);
  var newKids = thinkChildNodes(staged);
  if (!fade) {
    // Flush / reduced motion: one clean, unanimated static render.
    for (var r = oldKids.length - 1; r >= 0; r -= 1) body.removeChild(oldKids[r]);
    for (var s = 0; s < newKids.length; s += 1) body.appendChild(newKids[s]);
    return;
  }
  var common = Math.min(oldKids.length, newKids.length);
  for (var i = 0; i < common; i += 1) {
    var o = oldKids[i];
    var n = newKids[i];
    if (thinkNodesSameKind(o, n)) {
      // Reuse the mounted top-level node as-is: its opacity never resets.
      thinkSyncExistingChildren(o, n);
    } else {
      body.insertBefore(n, o);
      body.removeChild(o);
      thinkMarkNewBlockFade(n);
    }
  }
  for (var k = oldKids.length - 1; k >= common; k -= 1) {
    body.removeChild(oldKids[k]);
  }
  for (var m = common; m < newKids.length; m += 1) {
    var node = newKids[m];
    body.appendChild(node);
    thinkMarkNewBlockFade(node);
  }
}

function renderThinkMarkdown(el, text, fade) {
  if (!el) return null;
  var raw = String(text == null ? "" : text);
  var keepTop = el._stickBottom === false && (el.scrollTop || 0) > 0;
  var prevTop = el.scrollTop || 0;
  // Deliberately NOT .md-body: the bubble's assistant body is queried as
  // .md-body, and put inside the thought block it would shadow the answer.
  var body = el.querySelector ? el.querySelector(".ref-think-body") : null;
  if (!body) {
    body = document.createElement("div");
    body.className = "ref-think-body";
    while (el.firstChild || (el.children && el.children.length)) {
      if (el.firstChild) { el.removeChild(el.firstChild); break; }
      break;
    }
    el.textContent = "";
    el.appendChild(body);
  } else if (body.parentNode !== el) {
    el.appendChild(body);
  }
  // Render into a detached stage first so sanitization stays identical and
  // the live body is only touched once the new tree is ready.
  var staged = document.createElement("div");
  try {
    staged.innerHTML = renderMarkdown(raw);
    highlightBlocks(staged);
    enhanceMarkdown(staged);
    makeLongCodeCollapsible(staged);
  } catch (e) {
    staged.textContent = raw;
  }
  var animate = !!fade && !thinkReducedMotion();
  thinkApplyStaged(body, staged, animate);
  if (keepTop) { try { el.scrollTop = prevTop; } catch (e2) {} }
  return body;
}

// P12 task 0: collapse the streaming "thinking ... Ns" line into an expandable
// "thought for Ns" once real content arrives. The full reasoning text is retained
// inside the block for on-demand expansion.
//
// v1.0.102: this used to require `thinkingStart` to be non-zero and was only
// called from appendAssistant(). A turn that thought and then called a tool
// (or finished with no visible text) reset thinkingStart first, so the line
// stayed "thinking… Ns" forever with NO click handler — the "some thoughts
// cannot be expanded" bug. Now the toggle is attached at creation, the
// duration is read from the element itself, and every turn-end path collapses.
function thinkToggle(el) {
  if (el._thinkToggle) return;
  el._thinkToggle = true;
  el.addEventListener("click", function (ev) {
    // v4.2.3 (req 5): clicks on markdown links/copy buttons/toggles inside the
    // rendered reasoning must act on that element, not fold the block.
    var tgt = ev && ev.target;
    while (tgt && tgt !== el) {
      var tag = tgt.tagName ? String(tgt.tagName).toUpperCase() : "";
      if (tag === "A" || tag === "BUTTON" || tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || tag === "SUMMARY") return;
      tgt = tgt.parentElement || tgt.parentNode;
    }
    if (el.dataset.collapsed === "1") {
      var full = thinkFullText(el) || el.dataset.full || "";
      el.dataset.full = full;
      el.dataset.collapsed = "0";
      el.dataset.expanded = "1";
      el.classList.remove("collapsed");
      el.classList.add("expanded");
      // v4.2.3 (req 5): expand renders sanitized markdown, same pipeline as
      // the answer; the collapsed label is plain text on the block itself.
      renderThinkMarkdown(el, full);
      // v1.0.133: the full text is on screen now; advance the typesetter past
      // it so a pending tick cannot append the last batch a second time.
      streamTyperSyncDisplayed(el);
    } else {
      el.dataset.collapsed = "1";
      el.dataset.expanded = "0";
      if (el._fullText) el.dataset.full = el._fullText;
      else if (el.dataset.full == null) el.dataset.full = "";
      el.classList.add("collapsed");
      el.classList.remove("expanded");
      el.textContent = el.dataset.label || t("thought.saved");
    }
  });
}

// v1.0.109: damped-spring height close.
//
// k/c/m chosen for zeta ~= 0.58: one visible overshoot and settle inside ~280 ms.
// Anything softer reads as lag; anything stiffer loses the "bounce" the owner
// asked for. Reduced-motion users get the plain jump.
function springCollapseHeight(el, fromH, toH, done) {
  var reduce = false;
  try {
    reduce = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch (e) {}
  // v1.0.135: this block sits ABOVE the viewport, so every pixel it loses makes
  // the browser clamp scrollTop: a transcript pinned to the bottom jumps up to
  // older content, and the streaming follower then glides back down. That is the
  // "flash up, then glide down" on every single turn, because the reasoning
  // block collapses from up to 360px to one line the moment the answer starts.
  // v1.1.6: pin() used to write scrollTop DIRECTLY on every spring frame — the
  // measured 456 competing writes in one real turn, fighting the eased write of
  // the streaming follower in the same frame, and producing the 1-3px oscillation
  // users saw. Filing the intent instead keeps a single writer: the scrub
  // re-reads the (shrinking) bottom each frame and eases through the collapse,
  // and only while the view was actually following (a user who scrolled up to
  // read keeps their place).
  var scroller = typeof dialogueEl !== "undefined" ? dialogueEl : null;
  var pinned = !!scroller && typeof autoScroll !== "undefined" && !!autoScroll;
  function pin() {
    if (pinned) scrollScrubKick();
  }
  function finish() {
    pin();
    if (done) done();
    // done() swaps the block to its one-line label; that last shrink must be
    // compensated in the same frame or the flash survives at the very end.
    pin();
  }
  if (reduce) {
    el.style.height = toH + "px";
    finish();
    return;
  }
  var x = fromH, v = 0, last = 0;
  var K = 240, C = 18, M = 1;
  function step(now) {
    if (!last) last = now;
    var dt = Math.min(0.048, (now - last) / 1000);
    last = now;
    var a = (-K * (x - toH) - C * v) / M;
    v += a * dt;
    x += v * dt;
    if (Math.abs(x - toH) < 0.7 && Math.abs(v) < 8) {
      el.style.height = toH + "px";
      finish();
      return;
    }
    el.style.height = Math.max(0, x).toFixed(1) + "px";
    pin();
    requestAnimationFrame(step);
  }
  requestAnimationFrame(step);
}
