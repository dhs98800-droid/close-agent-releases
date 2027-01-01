// v5.3.1: the session's user-visible git worktree (close_core::session_worktree).
//
// The chip shows the worktree the CURRENT conversation is working inside.
// Clicking it offers to leave that worktree (the worktree and its branch stay
// on disk; nothing is ever merged), and a conversation that is not in one can
// enter one by name - the worktree is created in the Close pool, or reused
// when it already exists.
(function () {
  var chip = document.getElementById("worktree-chip");
  var text = document.getElementById("worktree-text");
  if (!chip || !text) return;

  var inWorktree = false;
  var branch = "";
  var lastPolled = -1;

  function currentSession() {
    try {
      return (typeof currentSessionId !== "undefined" && currentSessionId) || "";
    } catch (e) {
      return "";
    }
  }

  function apply(state) {
    inWorktree = !!(state && state.in_worktree);
    branch = (state && state.branch) || "";
    chip.classList.toggle("hidden", !inWorktree);
    text.textContent = inWorktree ? "wt:" + branch : "";
  }

  function postJson(url, body) {
    return fetch(url, {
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

  function refresh() {
    var sid = currentSession();
    if (!sid) {
      apply(null);
      return;
    }
    fetch(apiUrl("/api/worktree") + "?session=" + encodeURIComponent(sid))
      .then(function (r) {
        return r.json();
      })
      .then(function (d) {
        if (sid === currentSession()) apply(d);
      })
      .catch(function () {});
  }

  chip.addEventListener("click", function (e) {
    e.stopPropagation();
    var sid = currentSession();
    if (!sid) return;
    if (inWorktree) {
      var leaving =
        "Leave the worktree" + (branch ? " (" + branch + ")" : "") + "?\n\n" +
        "The worktree and its branch stay on disk with every change in them; nothing is merged.";
      if (!window.confirm(leaving)) return;
      postJson(apiUrl("/api/worktree/exit"), { session: sid }).then(refresh);
    } else {
      var name = window.prompt(
        "Enter a worktree name. It becomes the directory name in the local worktree pool and the branch suffix (close/wt/<name>); an existing worktree of the same name is reused, never recreated."
      );
      if (!name || !name.trim()) return;
      postJson(apiUrl("/api/worktree/enter"), { session: sid, name: name.trim() })
        .then(function (d) {
          refresh();
          if (d && d.error) showToast(String(d.error), 4000);
        })
        .catch(function (e2) {
          showToast("Entering the worktree failed: " + e2, 4000);
        });
    }
  });

  // The state only changes when a worktree action runs (here, the model's
  // tools, or a session create), so a quiet 3 s poll of one local read is
  // plenty, and it also follows a conversation switch within one tick.
  setInterval(function () {
    var sid = currentSession();
    if (sid !== lastPolled) {
      lastPolled = sid;
      refresh();
    }
  }, 3000);
  refresh();

  window.CloseWorktree = { refresh: refresh };
})();
