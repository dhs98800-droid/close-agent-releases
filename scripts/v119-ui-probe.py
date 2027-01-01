#!/usr/bin/env python3
"""v1.1.9 outcome-card probe.

Builds two self-contained pages that render the SAME fixture through the SAME
`paintOutcomeEvidence` source — one from a git revision, one from the working
tree — so the before/after numbers in CHANGELOG-1.1.9.md can be re-derived
instead of trusted.

    python3 scripts/v119-ui-probe.py                 # before=HEAD, after=worktree
    python3 scripts/v119-ui-probe.py --base 1a95f3e  # compare against any commit
    python3 scripts/v119-ui-probe.py --out /tmp/probe

Then open <out>/before/index.html and <out>/after/index.html (file:// is enough;
no server, no network) and evaluate, in each page's console:

    JSON.stringify({A: __measureA(40), B: __measureB()})

`__measureA(n)` paints n commands + 12 files + 2 notes, records the geometry,
then clicks "Show all ..." and records it again -- the two halves are
`*_before` / `*_after` in its output. `__measureB()` reports the tap-target
geometry of the controls that the v1.1.9 block in style.css touches.
"""

import argparse
import io
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

FIXTURE = """
<div class="row-item" style="width:260px;margin:6px 0"><span class="row-text">A session row</span>
  <div class="row-actions">
    <button class="btn-ghost sm session-pin" type="button">Pin</button>
    <button class="btn-ghost sm session-rename" type="button">Rename</button>
    <button class="btn-ghost sm session-del" type="button">Delete</button>
  </div>
</div>
<button class="icon-btn" type="button">A</button>
<button class="icon-btn sm" type="button">B</button>
<span class="attach-chip">file.txt<button class="chip-x" type="button">x</button></span>
<button class="tool-copy" type="button">copy</button>
<div class="profile-manage-row" style="width:300px">
  <span>profile</span>
  <div class="pm-actions"><button class="icon-btn sm" type="button">e</button><button class="icon-btn sm" type="button">d</button></div>
</div>
<div class="turn-outcome tone-ok open" id="card">
  <button class="turn-outcome-head" type="button"><span class="turn-outcome-mark">✓</span><span class="turn-outcome-label">Done</span></button>
  <div class="turn-outcome-body" id="body"></div>
</div>
"""

PAGE = """<!doctype html><meta charset="utf-8">
<style>%(css)s</style>
<!-- The app's own #stage is a flex column, and reusing the id here would let
     flex shrink every control (a 28px button measured 17px that way). The card
     does not live in that context, so neutralise it and measure the card. -->
<style>#stage { display: block; flex: none; height: auto; min-height: 0; }</style>
<div id="stage" style="width:760px;padding:20px">%(fixture)s</div>
<script>
var ctxCompactCount = function (n) { return String(n == null ? 0 : n); };
var paintOutcomeEvidence = (function () {
%(fn)s
return paintOutcomeEvidence;
})();
window.__paint = paintOutcomeEvidence;
</script>
<script>
window.__measureA = function (n) {
  var body = document.getElementById("body");
  body.innerHTML = "";
  var cmds = [];
  for (var i = 1; i <= n; i++) {
    cmds.push({ command: "cargo test --test v119_case_" + i + " -- --nocapture --exact some_long_name_" + i,
                exit_code: i % 7 === 0 ? 1 : 0 });
  }
  var files = [];
  for (var f = 1; f <= 12; f++) files.push({ path: "close-gui/src/deep/path/file_" + f + ".rs", added: f, removed: 1 });
  window.__paint(body, { commands: cmds, files: files, notes: ["a note", "another note"] }, "done");
  var card = document.getElementById("card");
  var secs = [].slice.call(card.querySelectorAll(".turn-outcome-sec"));
  var cmdSec = secs.filter(function (s) { return s.textContent.indexOf("Commands run") === 0; })[0];
  var fileSec = secs.filter(function (s) { return s.textContent.indexOf("Changed files") === 0; })[0];
  var noteSec = secs.filter(function (s) { return s.textContent.indexOf("Notes") === 0; })[0];
  var more = cmdSec.querySelector(".turn-outcome-more");
  var out = {
    bodyH_before: document.body.scrollHeight,
    cardH_before: Math.round(card.getBoundingClientRect().height),
    cmdSecH: Math.round(cmdSec.getBoundingClientRect().height),
    cmdSecMaxH: getComputedStyle(cmdSec).maxHeight,
    cmdSecOverflow: getComputedStyle(cmdSec).overflowY,
    cmdSecGutter: getComputedStyle(cmdSec).scrollbarGutter,
    cmdSecOverscroll: getComputedStyle(cmdSec).overscrollBehaviorY,
    cmdTitle: cmdSec.querySelector(".turn-outcome-sec-title").textContent,
    titleSticky: getComputedStyle(cmdSec.querySelector(".turn-outcome-sec-title")).position,
    titleTop: getComputedStyle(cmdSec.querySelector(".turn-outcome-sec-title")).top,
    rowPitch: (function () {
      // Exact pitch from consecutive row tops: offsetHeight rounds (18) and a
      // guessed "+1" made the old number read 20.4 against a real 19.39.
      var rows = [].slice.call(cmdSec.querySelectorAll(".turn-outcome-row"));
      if (rows.length < 2) return null;
      return Math.round((rows[1].getBoundingClientRect().top -
                         rows[0].getBoundingClientRect().top) * 100) / 100;
    })(),
    rowsTotal: cmdSec.querySelectorAll(".turn-outcome-row").length,
    rowsVisible: [].slice.call(cmdSec.querySelectorAll(".turn-outcome-row")).filter(function (r) {
      return getComputedStyle(r).display !== "none"; }).length,
    scrollable: cmdSec.scrollHeight > cmdSec.clientHeight,
    moreText: more ? more.textContent : null,
    fileSecScrolls: getComputedStyle(fileSec).maxHeight,
    fileSecTab: fileSec.getAttribute("tabindex"),
    noteMaxH: getComputedStyle(noteSec).maxHeight,
    cmdEllipsis: getComputedStyle(cmdSec.querySelector(".turn-outcome-cmd")).textOverflow,
    cmdTitleAttr: (cmdSec.querySelector(".turn-outcome-cmd").title || "").slice(0, 20),
    failRowRed: getComputedStyle(cmdSec.querySelector(".is-fail .turn-outcome-cmd")).color,
    tabIndex: cmdSec.getAttribute("tabindex"),
  };
  if (more) more.click();
  out.bodyH_after = document.body.scrollHeight;
  out.cardH_after = Math.round(card.getBoundingClientRect().height);
  out.cmdSecH_after = Math.round(cmdSec.getBoundingClientRect().height);
  out.rowsVisible_after = [].slice.call(cmdSec.querySelectorAll(".turn-outcome-row")).filter(function (r) {
    return getComputedStyle(r).display !== "none"; }).length;
  out.moreText_after = more ? more.textContent : null;
  out.stickyAfterScroll = null;
  return out;
};
window.__measureB = function () {
  function hit(el) {
    var r = el.getBoundingClientRect();
    var a = getComputedStyle(el, "::after");
    var ext = 0;
    if (a && a.content && a.content !== "none") {
      var t = Math.abs(parseFloat(a.top) || 0), l = Math.abs(parseFloat(a.left) || 0);
      var b = Math.abs(parseFloat(a.bottom) || 0), rr = Math.abs(parseFloat(a.right) || 0);
      ext = Math.max(t + b, l + rr);
    }
    return { w: Math.round(r.width), h: Math.round(r.height), hit: Math.round(Math.min(r.width, r.height) + ext) };
  }
  function gap(a, b) {
    var ra = a.getBoundingClientRect(), rb = b.getBoundingClientRect();
    return Math.round(rb.left - ra.right);
  }
  var out = {};
  var icon = document.querySelector(".icon-btn.sm");
  out.icon_btn_sm = hit(icon);
  out.icon_btn_sm_box = { w: getComputedStyle(icon).width, h: getComputedStyle(icon).height };
  out.icon_btn_sm_label = { aria: icon.getAttribute("aria-label"), title: icon.getAttribute("title") };
  out.chip_x = hit(document.querySelector(".chip-x"));
  out.tool_copy = hit(document.querySelector(".tool-copy"));
  // :hover cannot be forced from script, so reproduce what hover does to the
  // box tree. NOTE: this leaves an inline display:flex on the element, which is
  // why `row_actions_display` below can never read "none" — the reachability of
  // a hover-only control is a SOURCE fact, not a measurement (see CHANGELOG).
  var ra0 = document.querySelector(".row-item .row-actions");
  if (getComputedStyle(ra0).display === "none") ra0.style.display = "flex";
  var acts = document.querySelectorAll(".row-actions .btn-ghost.sm");
  out.row_action_pin = hit(acts[0]);
  out.gap_pin_rename = gap(acts[0], acts[1]);
  out.gap_rename_del = gap(acts[1], acts[2]);
  out.del_color = getComputedStyle(document.querySelector(".session-del")).color;
  var pm = document.querySelectorAll(".pm-actions .icon-btn.sm");
  out.gap_pm = gap(pm[0], pm[1]);
  var row = document.querySelector(".row-item");
  var ra = row.querySelector(".row-actions");
  out.row_actions_display = getComputedStyle(ra).display;
  out.row_actions_opacity = getComputedStyle(ra).opacity;
  return out;
};
</script>
"""


def read(rel, rev=None):
    if rev:
        return subprocess.check_output(["git", "-C", ROOT, "show", "%s:%s" % (rev, rel)]).decode("utf-8")
    return io.open(os.path.join(ROOT, rel), encoding="utf-8").read()


def slice_fn(js):
    a = js.index("// Evidence is written with textContent only")
    b = js.index("// The badge hangs under the LAST assistant message")
    return js[a:b].rstrip()


def build(dst, css, js, label):
    os.makedirs(dst, exist_ok=True)
    try:
        fn = slice_fn(js)
    except ValueError:
        fn = ""
        print("warning: paintOutcomeEvidence markers not found in %s" % label, file=sys.stderr)
    html = (PAGE.replace("%(css)s", css)
                .replace("%(fixture)s", FIXTURE)
                .replace("%(fn)s", fn))
    out = os.path.join(dst, "index.html")
    io.open(out, "w", encoding="utf-8").write(html)
    print("built %-6s -> %s (%d bytes)" % (label, out, len(html)))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", default="HEAD", help="git revision to measure as 'before' (default HEAD)")
    ap.add_argument("--out", default=os.path.join(os.environ.get("TMPDIR", "/tmp"), "v119-probe"))
    args = ap.parse_args()

    css_before = read("close-gui/web/style.css", args.base)
    js_before = read("close-gui/web/app.js", args.base)
    css_after = read("close-gui/web/style.css")
    js_after = read("close-gui/web/app.js")

    build(os.path.join(args.out, "before"), css_before, js_before, "before")
    build(os.path.join(args.out, "after"), css_after, js_after, "after")
    if css_before == css_after and js_before == js_after:
        # Fails loudly instead of handing back two identical pages: with the
        # default --base HEAD and a committed tree, "before" IS "after", and a
        # reader would conclude the change does nothing.
        print("WARNING: before == after (%s). Pass --base <commit> for a real "
              "comparison, e.g. --base <the previous release tag>." % args.base)

    print("")
    print("Open both pages (file:// is enough) and run in the console:")
    print('  JSON.stringify({A: __measureA(40), B: __measureB()})')


if __name__ == "__main__":
    main()
