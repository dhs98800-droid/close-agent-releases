#!/usr/bin/env python3
"""R23 probe - the tool row, measured; and the panel, proven closed on a cold start.

Why this exists
    R23-C: the user says the tool row still does not look like App Server / MCode,
    but cannot point at a parameter. Two rounds of "make it look more like X"
    were reverted, so this round changes NO pixels. It photographs the row as
    shipped and prints its parameters one per line, so the next round starts
    from a number the user points at instead of an impression.

    R23-B: the panel must never restore itself open. The unit tests pin the
    persistence and the boot call graph; this probe proves it on the real app:
    open the panel, quit, relaunch on the same data directory, and the panel is
    closed - then it opens from the toolbar button, and from a real
    workspace_open tool call.

Usage
    python3 scripts/qa/r23_probe.py [--out docs/v3/r23] [--app PATH] [--keep]

Artifacts
    <out>/current-rows.png      1400x900, the rows as shipped
    <out>/rows-1180x720.png     1180x720, the same rows
    <out>/rows.json             every measured parameter + the panel evidence

Exit code 0 when every check passes, 1 otherwise.
"""
import argparse
import json
import os
import shutil
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "scripts"))

import smoke as sm  # noqa: E402
from cdp import Chrome  # noqa: E402

APP = os.path.join(REPO, "target", "debug", "close-gui")
SIZES = [(1400, 900), (1180, 720)]
TOOL_CALLS = 30

FAILURES = []


def check(ok, message):
    print(("OK   " if ok else "RED  ") + message)
    if not ok:
        FAILURES.append(message)
    return ok


# ---------------------------------------------------------------------------
# page-side measurements
#
# Every number is read from getComputedStyle / getBoundingClientRect, never from
# the stylesheet text: a rule that loses the cascade is not a parameter.
# ---------------------------------------------------------------------------
MEASURE = r"""
(function () {
  function cs(el) { return getComputedStyle(el); }
  var out = { viewport: { w: window.innerWidth, h: window.innerHeight, dpr: window.devicePixelRatio } };
  var cards = Array.prototype.slice.call(document.querySelectorAll(".tool-card"));
  out.cards = cards.length;
  if (!cards.length) { return out; }
  var c0 = cards[0];
  var head = c0.querySelector(".tool-head");
  var line = c0.querySelector(".tool-line");
  var lit = c0.querySelector(".tl-lit");
  var obj = c0.querySelector(".tl-obj");
  var icon = c0.querySelector(".tool-icon");
  var tog = c0.querySelector(".tool-toggle");
  var sub = c0.querySelector(".tool-sub");
  var group = c0.closest(".tool-group-body");
  var r = c0.getBoundingClientRect();
  var hr = head.getBoundingClientRect();
  out.card = {
    height: +r.height.toFixed(1), width: +r.width.toFixed(1),
    marginTop: cs(c0).marginTop, marginBottom: cs(c0).marginBottom,
    paddingTop: cs(c0).paddingTop, paddingBottom: cs(c0).paddingBottom,
    paddingLeft: cs(c0).paddingLeft, borderRadius: cs(c0).borderTopLeftRadius,
    background: cs(c0).backgroundColor, borderColor: cs(c0).borderTopColor
  };
  out.head = {
    height: +hr.height.toFixed(1), minHeight: cs(head).minHeight,
    gap: cs(head).columnGap, padding: cs(head).padding,
    alignItems: cs(head).alignItems
  };
  out.rowLine = {
    fontFamily: cs(line).fontFamily, fontSize: cs(line).fontSize,
    lineHeight: cs(line).lineHeight, display: cs(line).display,
    flex: cs(line).flex, overflow: cs(line).overflow
  };
  if (lit) out.verb = { text: lit.textContent, color: cs(lit).color,
                        fontSize: cs(lit).fontSize, fontWeight: cs(lit).fontWeight };
  if (obj) {
    var orc = obj.getBoundingClientRect();
    out.target = { color: cs(obj).color, fontSize: cs(obj).fontSize,
                   fontWeight: cs(obj).fontWeight, width: +orc.width.toFixed(1),
                   overflow: cs(obj).overflow, textOverflow: cs(obj).textOverflow,
                   whiteSpace: cs(obj).whiteSpace,
                   clipped: obj.scrollWidth > obj.clientWidth + 1 };
  }
  if (icon) out.icon = { width: cs(icon).width, height: cs(icon).height, color: cs(icon).color };
  if (tog) {
    var tr = tog.getBoundingClientRect();
    out.chevron = {
      width: cs(tog).width, height: cs(tog).height, opacity: cs(tog).opacity,
      transform: cs(tog).transform, rightInset: +(r.right - tr.right).toFixed(1),
      centerOffsetY: +((tr.top + tr.height / 2) - (r.top + r.height / 2)).toFixed(1)
    };
  } else { out.chevron = null; }
  if (sub) out.sub = { text: sub.textContent, fontSize: cs(sub).fontSize,
                       color: cs(sub).color, whiteSpace: cs(sub).whiteSpace };
  if (group) {
    var gr = group.getBoundingClientRect();
    out.group = { display: cs(group).display, gap: cs(group).rowGap,
                  padding: cs(group).padding, width: +gr.width.toFixed(1) };
  }
  function box(sel) {
    var el = c0.querySelector(sel);
    if (!el) { return null; }
    var b = el.getBoundingClientRect(), s = getComputedStyle(el);
    return { h: +b.height.toFixed(1), w: +b.width.toFixed(1), display: s.display,
             fontSize: s.fontSize, color: s.color, marginTop: s.marginTop };
  }
  out.blocks = {
    statusLine: box(".tool-status-line"),
    returnLine: box(".return-line"),
    effectRow: box(".effect-row"),
    copyBtn: box(".tool-copy"),
    detail: box(".tool-detail"),
    counts: { status: c0.querySelectorAll(".tool-status-line").length,
              ret: c0.querySelectorAll(".return-line").length,
              effects: c0.querySelectorAll(".effect-row").length,
              detail: c0.querySelectorAll(".tool-detail").length,
              toggle: c0.querySelectorAll(".tool-toggle").length }
  };
  if (cards.length > 1) {
    var t0 = cards[0].getBoundingClientRect();
    var t1 = cards[1].getBoundingClientRect();
    out.pitch = +(t1.top - t0.top).toFixed(1);
    out.pitchMinusHeight = +(t1.top - t0.bottom).toFixed(1);
  }
  var vh = window.innerHeight, fully = 0;
  cards.forEach(function (c) {
    var b = c.getBoundingClientRect();
    if (b.top >= 0 && b.bottom <= vh) fully += 1;
  });
  out.rowsFullyVisible = fully;
  // How many rows the transcript pane itself can hold at this pitch: the
  // viewport-independent number a "one screen" rule is judged on.
  var dlg = document.getElementById("dialogue");
  out.dialogue = dlg ? { clientHeight: dlg.clientHeight } : null;
  if (dlg && out.pitch) { out.fitInViewport = Math.floor(dlg.clientHeight / out.pitch); }
  return out;
})()
"""

EXPAND_GROUP = r"""
(function () {
  var head = document.querySelector(".tool-group-head");
  if (!head) { return "no-group"; }
  var body = head.nextElementSibling;
  if (!body || !body.classList.contains("tool-group-body")) { return "no-body"; }
  if (!body.classList.contains("collapsed") && !head.classList.contains("collapsed")) { return "already-open"; }
  setGroupCollapsed(head, body, false);
  return "expanded";
})()
"""

PANEL = r"""
(function () {
  var p = document.getElementById("workspace");
  var b = document.getElementById("workspace-btn");
  if (!p) { return { exists: false }; }
  return {
    exists: true,
    hidden: p.classList.contains("hidden"),
    open: !p.classList.contains("hidden") && !p.classList.contains("leaving"),
    bodyClass: document.body.classList.contains("workbench-open"),
    btnOn: !!(b && b.classList.contains("on")),
    width: Math.round(p.getBoundingClientRect().width)
  };
})()
"""


def measure(page, label):
    data = page.eval(MEASURE)
    data["label"] = label
    return data


def scroll_group_to_top(page, tries=6):
    """Put the group's first row at the top of the transcript, and VERIFY it.

    A viewport resize reflows the column and the transcript's follow-the-bottom
    rule can pull it back, so one scrollIntoView is not enough: repeat until the
    head is really near the top, then hand back where it landed."""
    top = None
    for _ in range(tries):
        top = page.eval(
            """(function(){var d=document.getElementById("dialogue");
            var h=document.querySelector(".tool-group-head");
            if(!d||!h) return null;
            d.scrollTop += h.getBoundingClientRect().top - d.getBoundingClientRect().top;
            return Math.round(h.getBoundingClientRect().top - d.getBoundingClientRect().top);})()"""
        )
        if top is not None and abs(top) <= 24:
            return top
        time.sleep(0.25)
    return top


def tool_row_lines(m):
    """One number per line - the table the next round is argued against."""
    card = m.get("card", {})
    head = m.get("head", {})
    line = m.get("rowLine", {})
    verb = m.get("verb", {})
    target = m.get("target", {})
    icon = m.get("icon", {})
    chev = m.get("chevron") or {}
    sub = m.get("sub", {})
    group = m.get("group", {})
    blocks = m.get("blocks", {})
    return [
        ("viewport", "%dx%d (dpr %s)" % (m["viewport"]["w"], m["viewport"]["h"], m["viewport"]["dpr"])),
        ("rows on screen", m.get("cards")),
        ("rows fully visible", m.get("rowsFullyVisible")),
        ("transcript pane", (m.get("dialogue") or {}).get("clientHeight")),
        ("rows the pane holds", m.get("fitInViewport")),
        ("row pitch (top to top)", "%spx" % m.get("pitch")),
        ("row gap (bottom to next)", "%spx" % m.get("pitchMinusHeight")),
        ("row height", "%spx" % card.get("height")),
        ("row width", "%spx" % card.get("width")),
        ("row padding tb", "%s / %s" % (card.get("paddingTop"), card.get("paddingBottom"))),
        ("row padding left", card.get("paddingLeft")),
        ("row margin tb", "%s / %s" % (card.get("marginTop"), card.get("marginBottom"))),
        ("row radius", card.get("borderRadius")),
        ("row background", card.get("background")),
        ("row border", card.get("borderColor")),
        ("head height", "%spx" % head.get("height")),
        ("head min-height", head.get("minHeight")),
        ("head gap", head.get("gap")),
        ("head padding", head.get("padding")),
        ("head align-items", head.get("alignItems")),
        ("line font", line.get("fontFamily")),
        ("line font-size", line.get("fontSize")),
        ("line-height", line.get("lineHeight")),
        ("verb colour", "%s  (%s, %s)" % (verb.get("color"), verb.get("fontSize"), verb.get("fontWeight"))),
        ("object colour", "%s  (%s, %s)" % (target.get("color"), target.get("fontSize"), target.get("fontWeight"))),
        ("icon size", "%s x %s" % (icon.get("width"), icon.get("height"))),
        ("icon colour", icon.get("color")),
        ("chevron box", "%s x %s" % (chev.get("width"), chev.get("height"))),
        ("chevron right inset", "%spx from the card edge" % chev.get("rightInset")),
        ("chevron vertical", "%spx from the row centre" % chev.get("centerOffsetY")),
        ("chevron opacity", chev.get("opacity")),
        ("object overflow", "%s / %s / %s" % (target.get("overflow"), target.get("textOverflow"), target.get("whiteSpace"))),
        ("object clipped now", target.get("clipped")),
        ("status text", "%r (%s, %s)" % (sub.get("text"), sub.get("fontSize"), sub.get("color"))),
        ("group gap", group.get("gap")),
        ("group padding", group.get("padding")),
        ("blocks in the card", "status=%s return=%s effect=%s detail=%s toggle=%s" % (
            blocks.get("counts", {}).get("status"), blocks.get("counts", {}).get("ret"),
            blocks.get("counts", {}).get("effects"), blocks.get("counts", {}).get("detail"),
            blocks.get("counts", {}).get("toggle"))),
        ("status line", "%spx  %s  %s" % (
            (blocks.get("statusLine") or {}).get("h"),
            (blocks.get("statusLine") or {}).get("fontSize"),
            (blocks.get("statusLine") or {}).get("color"))),
        ("copy button", "%s x %s" % ((blocks.get("copyBtn") or {}).get("w"),
                                      (blocks.get("copyBtn") or {}).get("h"))),
        ("return line", "%spx  %s  %s" % (
            (blocks.get("returnLine") or {}).get("h"),
            (blocks.get("returnLine") or {}).get("fontSize"),
            (blocks.get("returnLine") or {}).get("color"))),
        ("effect row", "%spx  %s  %s" % (
            (blocks.get("effectRow") or {}).get("h"),
            (blocks.get("effectRow") or {}).get("fontSize"),
            (blocks.get("effectRow") or {}).get("color"))),
        ("detail block", "%s  display=%s" % (
            (blocks.get("detail") or {}).get("h"), (blocks.get("detail") or {}).get("display"))),
    ]


def read_meta(page):
    """Where the duration went: expand one row and read its detail head."""
    page.eval(
        """(function(){var c=document.querySelector(".tool-card");
        var t=c&&c.querySelector(".tool-toggle"); if(t) t.click(); return 1;})()"""
    )
    time.sleep(0.25)
    meta = page.eval(
        """(function(){var c=document.querySelector(".tool-card");
        var m=c&&c.querySelector(".tool-meta"); if(!m) return null;
        var d=c.querySelector(".tool-detail"); var cs=getComputedStyle(m);
        var r=m.getBoundingClientRect(), cr=c.getBoundingClientRect();
        return {text:m.textContent, fontSize:cs.fontSize, color:cs.color,
        firstChildOfDetail: !!(d && d.firstElementChild === m),
        offsetFromRowTop: +(r.top - cr.top).toFixed(1),
        insideRow: r.top >= cr.top && r.bottom <= cr.bottom};})()"""
    )
    page.eval(
        """(function(){var c=document.querySelector(".tool-card");
        var t=c&&c.querySelector(".tool-toggle"); if(t) t.click(); return 1;})()"""
    )
    time.sleep(0.15)
    return meta


def wait_for_rows(page, n, timeout=150):
    """Wait until n rows exist and none is running, keeping the last reading so a
    failure reports what the page actually showed instead of a bare timeout."""
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = page.eval(
            """(function(){var cards=document.querySelectorAll('.tool-card');
            var user=document.querySelector('.msg.user');
            return {cards:cards.length,
            running:document.querySelectorAll('.tool-card[data-status="running"]').length,
            user:(user&&user.textContent||'').slice(0,80),
            turn:(document.body.getAttribute('data-turn')||''),
            err:(document.querySelector('.error-banner')||{}).textContent||''};})()"""
        )
        if last and last.get("cards", 0) >= n and last.get("running", 0) == 0:
            return last
        time.sleep(0.5)
    return last


def panel_evidence(page):
    cold = page.eval(PANEL)
    check(cold.get("hidden") is True and cold.get("open") is False,
          "cold start: the panel is closed (%s)" % (cold,))
    check(cold.get("btnOn") is False, "cold start: the toolbar button is not lit")
    check(cold.get("bodyClass") is False,
          "cold start: the transcript is not narrowed for a panel that is not there")
    return cold


def main(argv=None):
    parser = argparse.ArgumentParser(description="R23 probe: rows measured, panel cold start")
    parser.add_argument("--app", default=APP)
    parser.add_argument("--out", default=os.path.join(REPO, "docs", "v3", "r23"))
    parser.add_argument("--root", default="/tmp/close-r23")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args(argv)

    if not os.path.exists(args.app):
        print("no app at %s (cargo build -p close-gui)" % args.app)
        return 2
    if os.path.isdir(args.root) and not args.keep:
        shutil.rmtree(args.root, ignore_errors=True)
    for sub in ("home", "data", "workspace"):
        path = os.path.join(args.root, sub)
        if not os.path.isdir(path):
            os.makedirs(path)
    workspace = os.path.join(args.root, "workspace")
    with open(os.path.join(workspace, "qa-read.txt"), "w") as fh:
        fh.write("read me\n")
    os.makedirs(args.out, exist_ok=True)

    server, stub = sm.start_stub(workspace)
    stub_port = server.server_address[1]
    home = os.path.join(args.root, "home")
    data = os.path.join(args.root, "data")
    token = "r23-token"
    app = sm.App(args.app, home, data, workspace, stub_port, token)
    chrome = None
    report = {"live": {}, "replay": {}, "panel": {}}
    try:
        app.start()
        chrome = Chrome(os.path.join(args.root, "chrome"))
        chrome.start()
        page = chrome.new_page(app.url(), *SIZES[0])
        time.sleep(2.0)

        # -- C: a screen of rows -------------------------------------------
        # A conversation has to exist before a turn can run in it: the panel's
        # session-scoped endpoints are the reason this round was opened.
        sm.fresh_conversation(page)
        # The stub only calls tools for a prompt carrying TOOL; BULK is what
        # makes it ask for thirty rows (ten per round) instead of two.
        sm.send_task(page, "TOOL BULK please run thirty checks")
        seen = wait_for_rows(page, TOOL_CALLS)
        print("after the turn: %s" % (seen,))
        if not seen or seen.get("cards", 0) < TOOL_CALLS:
            raise RuntimeError("the turn did not produce %d rows: %s" % (TOOL_CALLS, seen))
        time.sleep(1.0)
        print("group: %s" % page.eval(EXPAND_GROUP))
        time.sleep(0.5)
        scroll_group_to_top(page)

        for width, height in SIZES:
            page.arm(width, height)
            time.sleep(0.5)
            scroll_group_to_top(page)
            name = "current-rows" if (width, height) == SIZES[0] else "rows-%dx%d" % (width, height)
            shot = os.path.join(args.out, name + ".png")
            page.screenshot(shot)
            measured = measure(page, name)
            report["live"][name] = measured
            print("")
            print("== LIVE %s (%s) ==" % (name, shot))
            for key, value in tool_row_lines(measured):
                print("   %-28s %s" % (key, value))

        # The SAME calls after a reload: the transcript is rebuilt from the
        # persisted history by a different renderer, so the row has a second
        # shape. Both are "the current implementation"; both are measured.
        page.arm(*SIZES[0])
        # A real reload: Page.navigate on the same URL can keep the old document,
        # so a marker proves the new one is in place before measuring.
        page.eval("window.__r23_reload_marker = 1; 1")
        page.call("Page.reload", ignoreCache=True)
        page.wait("typeof window.__r23_reload_marker === 'undefined'", timeout=30)
        page.wait("document.querySelectorAll('.tool-card').length >= 1", timeout=30)
        time.sleep(1.2)
        print("replay group: %s" % page.eval(EXPAND_GROUP))
        time.sleep(0.5)
        scroll_group_to_top(page)
        shot = os.path.join(args.out, "replay-rows.png")
        page.screenshot(shot)
        replay = measure(page, "replay-rows")
        report["replay"] = replay
        print("")
        print("== REPLAYED %s ==" % shot)
        for key, value in tool_row_lines(replay):
            print("   %-28s %s" % (key, value))

        meta = read_meta(page)
        report["detail_meta"] = meta
        print("")
        print("== where the duration lives (first row, detail opened) ==")
        print("   %-28s %s" % ("detail meta text", (meta or {}).get("text")))
        print("   %-28s %s" % ("font-size / colour", "%s / %s" % ((meta or {}).get("fontSize"), (meta or {}).get("color"))))
        print("   %-28s %s" % ("first thing in the detail", (meta or {}).get("firstChildOfDetail")))
        print("   %-28s %s" % ("offset from the row top", (meta or {}).get("offsetFromRowTop")))

        # -- B: the panel is closed on a cold start ------------------------
        page.arm(*SIZES[0])
        time.sleep(0.3)
        report["panel"]["first_boot"] = panel_evidence(page)

        page.click("document.getElementById('workspace-btn')")
        time.sleep(0.8)
        opened = page.eval(PANEL)
        report["panel"]["by_button"] = opened
        check(opened.get("open") is True and opened.get("btnOn") is True,
              "the toolbar button opens the panel (%s)" % (opened,))
        page.screenshot(os.path.join(args.out, "panel-open-before-quit.png"))

        # Quit the app the way a user does, then relaunch on the same data.
        app.stop()
        time.sleep(0.6)
        app = sm.App(args.app, home, data, workspace, stub_port, token)
        app.start()
        page2 = chrome.new_page(app.url(), *SIZES[0])
        time.sleep(2.5)
        report["panel"]["after_restart"] = panel_evidence(page2)
        page2.screenshot(os.path.join(args.out, "panel-after-restart.png"))

        page2.click("document.getElementById('workspace-btn')")
        time.sleep(0.8)
        by_btn = page2.eval(PANEL)
        report["panel"]["by_button_after_restart"] = by_btn
        check(by_btn.get("open") is True, "the button opens it after a restart (%s)" % (by_btn,))

        page2.click("document.getElementById('ws-close')")
        time.sleep(0.6)
        closed = page2.eval(PANEL)
        check(closed.get("open") is False, "the close button closes it (%s)" % (closed,))

        original_plan = sm.tool_plan

        def r23_plan(text):
            if "OPENWS" in text.upper():
                return [{"name": "workspace_open",
                         "arguments": {"path": os.path.join(workspace, "qa-read.txt")}}]
            return original_plan(text)

        sm.tool_plan = r23_plan
        try:
            # TOOL is what makes the stub call a tool; OPENWS is what makes it
            # call workspace_open.
            sm.send_task(page2, "TOOL OPENWS please show me the workspace file")
            deadline = time.time() + 45
            by_tool = None
            while time.time() < deadline:
                by_tool = page2.eval(PANEL)
                if by_tool.get("open"):
                    break
                time.sleep(0.4)
        finally:
            sm.tool_plan = original_plan
        report["panel"]["by_tool"] = by_tool
        check(bool(by_tool and by_tool.get("open")),
              "a workspace_open tool call opens the panel (%s)" % (by_tool,))
        page2.screenshot(os.path.join(args.out, "panel-by-tool.png"))

        with open(os.path.join(args.out, "rows.json"), "w") as fh:
            json.dump(report, fh, indent=2, ensure_ascii=False)
        print("")
        print("wrote %s" % os.path.join(args.out, "rows.json"))
        return 0 if not FAILURES else 1
    finally:
        if chrome is not None:
            try:
                chrome.stop()
            except Exception:
                pass
        try:
            app.stop()
        except Exception:
            pass
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
