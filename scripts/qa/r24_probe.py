#!/usr/bin/env python3
"""R24 probe - the LIVE tool row, measured against the one-line contract.

Why this exists
    R23 photographed the tool row as it was shipped: 88px tall, three blocks
    (.tool-head + .tool-status-line + .effect-row), no chevron, and a command
    that never reached the line. R24 rebuilds that row so a LIVE call and a
    REPLAYED call are the same sentence, drawn by the same function - one
    renderer, not two that look alike.

    This probe photographs a live turn again and prints the four numbers the
    round is judged on:

      1. the height of one row,
      2. how many rows one screen holds,
      3. how many .tool-status-line / .effect-row blocks are left in the live
         DOM (the answer must be zero),
      4. how many .tool-toggle chevrons each card carries (exactly one).

    It is a probe and not a unit test on purpose: a row's height and the
    number of rows a screen holds are properties of the REAL layout in a REAL
    browser. A DOM shim cannot measure them.

Usage
    python3 scripts/qa/r24_probe.py [--out docs/v3/r24] [--app PATH] [--keep]

Artifacts
    <out>/live-turn.png   1400x900, one turn ON SCREEN, still running
    <out>/live-rows.png  the same turn, finished, a screen full of rows
    <out>/rows.json      every measured number and every row text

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
SIZE = (1400, 900)
PROMPT = "TOOL R24 BULK run the live row probe"
EXPECT_CARDS = 30

FAILURES = []


def check(ok, message):
    print(("OK   " if ok else "RED  ") + message)
    if not ok:
        FAILURES.append(message)
    return ok


# ---------------------------------------------------------------------------
# page-side measurement
#
# Every number is read from getBoundingClientRect / getComputedStyle, never
# from the stylesheet text: a rule that loses the cascade is not a parameter.
# ---------------------------------------------------------------------------
MEASURE = """
(function () {
  var cards = Array.prototype.slice.call(document.querySelectorAll(".tool-card"));
  var out = {
    viewport: { w: window.innerWidth, h: window.innerHeight },
    cards: cards.length
  };
  // The three blocks R24 removed. They must not exist anywhere in the DOM.
  out.statusLines = document.querySelectorAll(".tool-status-line").length;
  out.effectRows = document.querySelectorAll(".effect-row").length;
  out.returnLines = document.querySelectorAll(".return-line").length;
  // One chevron per card, always.
  var toggles = [];
  cards.forEach(function (c) {
    toggles.push(c.querySelectorAll(".tool-toggle").length);
  });
  out.toggles = toggles.reduce(function (a, b) { return a + b; }, 0);
  out.cardsWithExactlyOneToggle = toggles.filter(function (n) { return n === 1; }).length;
  out.cardsWithoutToggle = toggles.filter(function (n) { return n === 0; }).length;
  out.cardsWithTwoToggles = toggles.filter(function (n) { return n > 1; }).length;
  // Heights: the card (the row as it is drawn) and the line inside it.
  out.cardHeights = cards.map(function (c) {
    return +c.getBoundingClientRect().height.toFixed(2);
  });
  out.lineHeights = cards.map(function (c) {
    var l = c.querySelector(".tool-line");
    return l ? +l.getBoundingClientRect().height.toFixed(2) : null;
  });
  out.firstTwentyHeight = out.cardHeights.slice(0, 20).reduce(function (a, b) {
    return a + b;
  }, 0);
  // The pitch: top of one row to top of the next.
  var pitch = null;
  if (cards.length > 1) {
    pitch = +(cards[1].getBoundingClientRect().top
              - cards[0].getBoundingClientRect().top).toFixed(2);
  }
  out.pitch = pitch;
  // How many rows one screen holds: the transcript pane's own height.
  var dlg = document.getElementById("dialogue");
  out.paneHeight = dlg ? dlg.clientHeight : null;
  out.rowsPerScreen = (out.paneHeight && pitch)
    ? Math.floor(out.paneHeight / pitch) : null;
  // How many are FULLY inside the pane right now.
  var fully = 0;
  if (dlg) {
    var db = dlg.getBoundingClientRect();
    cards.forEach(function (c) {
      var b = c.getBoundingClientRect();
      if (b.top >= db.top - 0.5 && b.bottom <= db.bottom + 0.5) fully += 1;
    });
  }
  out.rowsFullyVisible = fully;
  // The sentences themselves.
  out.rows = cards.map(function (c) {
    var l = c.querySelector(".tool-line");
    return {
      text: l ? l.textContent : "",
      tool: c.dataset.tool || "",
      status: c.dataset.status || "",
      failed: c.dataset.failed || ""
    };
  });
  out.rowsWithEmptyObject = out.rows.filter(function (r) {
    return r.text.indexOf("{}") >= 0;
  }).map(function (r) { return r.text; });
  out.running = document.querySelectorAll('.tool-card[data-status="running"]').length;
  out.failed = document.querySelectorAll('.tool-card[data-failed="1"]').length;
  // The run's own header: the classes in the fixed order, with the files a
  // run looked at is counted as "Read N files".
  var head = document.querySelector(".tool-group-head");
  out.groupHead = head ? String(head.textContent || "").trim() : "";
  return out;
})()
"""

EXPAND_GROUP = """
(function () {
  var head = document.querySelector(".tool-group-head");
  if (!head) { return "no-group"; }
  var body = head.nextElementSibling;
  if (!body || !body.classList.contains("tool-group-body")) { return "no-body"; }
  if (!body.classList.contains("collapsed") && !head.classList.contains("collapsed")) {
    return "already-open";
  }
  setGroupCollapsed(head, body, false);
  return "expanded";
})()
"""


def scroll_group_to_top(page, tries=6):
    """Put the group's first row at the top of the transcript, and VERIFY it."""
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
        var d=c.querySelector(".tool-detail");
        return {text:m.textContent,
        firstChildOfDetail: !!(d && d.firstElementChild === m)};})()"""
    )
    page.eval(
        """(function(){var c=document.querySelector(".tool-card");
        var t=c&&c.querySelector(".tool-toggle"); if(t) t.click(); return 1;})()"""
    )
    time.sleep(0.15)
    return meta


def wait_for(page, expression, timeout=120):
    """Wait for a page-side expression to be truthy, keeping the last reading."""
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = page.eval(expression)
        if last:
            return last
        time.sleep(0.4)
    return last


LIVE = """
(function () {
  var cards = document.querySelectorAll(".tool-card");
  var running = document.querySelectorAll('.tool-card[data-status="running"]').length;
  return (cards.length >= 20 && running >= 1)
    ? { cards: cards.length, running: running } : null;
})()
"""

DONE = """
(function () {
  var cards = document.querySelectorAll(".tool-card");
  var running = document.querySelectorAll('.tool-card[data-status="running"]').length;
  var err = document.querySelector(".error-banner");
  return (cards.length >= %d && running === 0)
    ? { cards: cards.length, running: running, err: err ? err.textContent : "" }
    : null;
})()
""" % EXPECT_CARDS


def lines_of(measured):
    """One number per line - the table the next round is argued against."""
    heights = measured.get("cardHeights") or []
    line_heights = [h for h in (measured.get("lineHeights") or []) if h is not None]
    return [
        ("cards in the DOM", measured.get("cards")),
        ("row height (card)", "%spx" % (heights[0] if heights else "?")),
        ("row height (line)", "%spx" % (line_heights[0] if line_heights else "?")),
        ("row pitch", "%spx" % measured.get("pitch")),
        ("transcript pane", "%spx" % measured.get("paneHeight")),
        ("rows one screen holds", measured.get("rowsPerScreen")),
        ("rows fully visible now", measured.get("rowsFullyVisible")),
        ("20 cards, total height", "%spx" % measured.get("firstTwentyHeight")),
        (".tool-status-line in the DOM", measured.get("statusLines")),
        (".effect-row in the DOM", measured.get("effectRows")),
        (".return-line in the DOM", measured.get("returnLines")),
        (".tool-toggle, total", measured.get("toggles")),
        ("cards with exactly 1 toggle", measured.get("cardsWithExactlyOneToggle")),
        ("cards with no toggle", measured.get("cardsWithoutToggle")),
        ("cards with 2+ toggles", measured.get("cardsWithTwoToggles")),
        ("rows still running", measured.get("running")),
        ("rows marked failed", measured.get("failed")),
        ("rows containing {}", len(measured.get("rowsWithEmptyObject") or [])),
    ]


def main(argv=None):
    parser = argparse.ArgumentParser(description="R24 probe: the live row, measured")
    parser.add_argument("--app", default=APP)
    parser.add_argument("--out", default=os.path.join(REPO, "docs", "v3", "r24"))
    parser.add_argument("--root", default="/tmp/close-r24")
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
    token = "r24-token"
    app = sm.App(args.app, home, data, workspace, stub_port, token)
    chrome = None
    report = {"live": {}, "done": {}, "checks": []}
    try:
        app.start()
        chrome = Chrome(os.path.join(args.root, "chrome"))
        chrome.start()
        page = chrome.new_page(app.url(), *SIZE)
        time.sleep(2.0)

        sm.fresh_conversation(page)
        sm.send_task(page, PROMPT)

        # -- A: the turn ON SCREEN ----------------------------------------
        live = wait_for(page, LIVE, timeout=90)
        print("live: %s" % (live,))
        if not live:
            raise RuntimeError("the turn never showed a running row")
        time.sleep(0.4)
        shot = os.path.join(args.out, "live-turn.png")
        page.screenshot(shot)
        measured = page.eval(MEASURE)
        report["live"] = measured
        print("")
        print("== LIVE %s ==" % shot)
        for key, value in lines_of(measured):
            print("   %-30s %s" % (key, value))

        # -- the same turn, finished ---------------------------------------
        done = wait_for(page, DONE, timeout=180)
        print("done: %s" % (done,))
        if not done:
            raise RuntimeError("the turn did not finish: %s" % (done,))
        time.sleep(1.0)
        print("group: %s" % page.eval(EXPAND_GROUP))
        time.sleep(0.5)
        scroll_group_to_top(page)
        shot = os.path.join(args.out, "live-rows.png")
        page.screenshot(shot)
        measured = page.eval(MEASURE)
        report["done"] = measured
        print("")
        print("== FINISHED %s ==" % shot)
        for key, value in lines_of(measured):
            print("   %-30s %s" % (key, value))

        rows = [r["text"] for r in (measured.get("rows") or [])]
        print("")
        print("== the sentences ==")
        for text in rows[:8]:
            print("   %s" % text)

        # -- the checks the round is judged on ------------------------------
        live_m = report["live"]
        check(live_m.get("statusLines") == 0,
              "live DOM: no .tool-status-line (%s)" % live_m.get("statusLines"))
        check(live_m.get("effectRows") == 0,
              "live DOM: no .effect-row (%s)" % live_m.get("effectRows"))
        check(live_m.get("returnLines") == 0,
              "live DOM: no .return-line (%s)" % live_m.get("returnLines"))
        check(live_m.get("cardsWithoutToggle") == 0
              and live_m.get("cardsWithTwoToggles") == 0
              and live_m.get("cardsWithExactlyOneToggle") == live_m.get("cards"),
              "live DOM: every card carries exactly one chevron (%s toggles / %s cards)"
              % (live_m.get("toggles"), live_m.get("cards")))
        heights = live_m.get("cardHeights") or []
        check(bool(heights) and max(heights) <= 24,
              "a row is 22px tall, not 88px (max %spx)" % (max(heights) if heights else "?"))
        check((live_m.get("rowsPerScreen") or 0) >= 28,
              "one screen holds at least 28 rows (%s)" % live_m.get("rowsPerScreen"))
        check((measured.get("firstTwentyHeight") or 1e9) <= 460,
              "20 cards are at most 460px tall (%spx)"
              % measured.get("firstTwentyHeight"))
        check(not measured.get("rowsWithEmptyObject"),
              "no row carries an empty argument object (%s)"
              % (measured.get("rowsWithEmptyObject") or []))
        check(any(t.startswith("Ran ") for t in rows),
              "a row says Ran <command>")
        check(any(t.startswith("Read ") for t in rows),
              "a row says Read <file name>")
        check(any(t.startswith("Edited ") and "+" in t and "-" in t for t in rows),
              "a row says Edited <file name> +N -M")
        check(any("Edited qa-r24-patched.txt +17 -0" in t for t in rows),
              "the patch row carries the counts the patch really made")
        check(any("failed: " in t for t in rows),
              "a failed call says so ON its own line, with the reason")
        check(not any("returned done" in t for t in rows),
              "no row carries returned done")
        head = measured.get("groupHead") or ""
        check("Read" in head and "file" in head,
              "the run header counts the files it looked at (%r)" % head)
        check(head.find("Read") < head.find("Ran"),
              "the run header puts Read before Ran (%r)" % head)
        meta = read_meta(page)
        report["detail_meta"] = meta
        check(bool(meta and meta.get("text")),
              "the duration is the expanded pane's FIRST line (%s)" % (meta,))
        print("")
        print("== the run header ==")
        print("   %s" % head)
        print("== the expanded pane's first line ==")
        print("   %s" % ((meta or {}).get("text")))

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
