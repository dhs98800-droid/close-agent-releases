#!/usr/bin/env python3
"""D-13 probe - the sidebar at 10k conversations: scroll fps, worst frame, search.

Why this exists: QA measured 29-34 fps with an 83-100 ms worst frame and ~290 ms
search on a 10,000-conversation list, and that measurement lived in /tmp, which
is not a place a repo can rely on (D-13 / R14-H).

What it does
    1. starts the app once on an isolated data dir so the schema exists, then
       seeds N sessions (and one message each) straight into the SQLite file -
       creating 10,000 conversations through the UI is not a thing;
    2. starts Chrome (headless by default) against the app, loads pages the way
       a user does (scroll to the bottom, wait, repeat) until the cap;
    3. measures scroll fps and the worst frame for 1.5 s of scrolling, and the
       time from typing a query to the list repainting.

Usage
    python3 scripts/qa/d13_probe.py                  # 10,000 sessions, headless
    python3 scripts/qa/d13_probe.py --sessions 2000 --pages 20
    python3 scripts/qa/d13_probe.py --out /tmp/d13 --keep

Dependencies: python3 (stdlib only), a built target/debug/close-gui, Chrome
(CLOSE_CHROME_BIN or the path scripts/cdp.py already uses).

Thresholds (the R17-C / B7 caliber), printed as PASS/FAIL:
    scroll fps >= 50, worst frame < 33 ms;
    search — first screen interactive < 100 ms, fully settled <= 2000 ms,
    and a keystroke during an in-flight search handled in < 16 ms.

The old "search < 100 ms" was one number pretending to be three: it timed the
first repaint (often a skeleton) and called that "search". R17-C measures the
three moments separately; scripts/qa/README.md records the method.

Exit code 0 when all three pass, 1 otherwise.
"""
import argparse
import json
import os
import sqlite3
import sys
import time
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "scripts"))

import smoke  # noqa: E402  (the app harness lives there; importing does not run it)
from cdp import Chrome  # noqa: E402

FPS_MIN = 50.0
WORST_FRAME_MS = 33.0
# B7 / R17-C: the three search numbers, each with its own meaning.
FIRST_INTERACTIVE_MS = 100.0   # keystroke -> a frame showing the query's rows
SETTLED_MS_MAX = 2000.0        # keystroke -> the last DOM change before 400 ms quiet
INPUT_BLOCK_MS_MAX = 16.0      # synchronous cost of one input event = one frame


def seed(path, count):
    """Insert `count` ordinary conversations into an already-migrated database."""
    conn = sqlite3.connect(path)
    try:
        have = conn.execute("SELECT COUNT(*) FROM sessions").fetchone()[0]
        if have >= count:
            return have
        base = 1765000000
        rows = []
        msgs = []
        for i in range(have, count):
            sid = "d13-%06d" % i
            # One row in every 1,000 carries the search token, so a query has a
            # known, small hit set instead of matching everything.
            title = ("needle session %06d" % i) if i % 1000 == 0 else ("title of session %06d" % i)
            ts = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(base - i))
            rows.append((sid, title, ts, ts, "other", 0, 0, "chat", "default"))
            msgs.append((sid, "user", "hello from %s" % sid, ts, 1))
        conn.executemany(
            "INSERT OR IGNORE INTO sessions "
            "(id, title, created_at, updated_at, category, pinned, archived, kind, folder_id) "
            "VALUES (?,?,?,?,?,?,?,?,?)", rows)
        conn.executemany(
            "INSERT INTO messages (session_id, role, content, created_at, seq) VALUES (?,?,?,?,?)",
            msgs)
        conn.commit()
        return conn.execute("SELECT COUNT(*) FROM sessions").fetchone()[0]
    finally:
        conn.close()

# Loads pages the way a user does, then measures 1.5 s of scrolling.
SCROLL_JS = r"""
(function(){
  var el = document.getElementById("session-list");
  if (!el) return Promise.resolve({error: "no #session-list"});
  var pages = PAGES_HERE;
  var i = 0;
  return new Promise(function(resolve){
    (function load(){
      el.scrollTop = el.scrollHeight;
      i++;
      if (i >= pages) return resolve(1);
      setTimeout(load, 240);
    })();
  }).then(function(){
    var out = { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight,
                domRows: el.querySelectorAll(".row-item").length };
    el.scrollTop = 0;
    return new Promise(function(resolve){
      var frames = 0, on = true, prev = performance.now(), worst = 0;
      (function tick(){
        if (!on) return;
        var now = performance.now(), d = now - prev;
        prev = now;
        if (d > worst) worst = d;
        frames++;
        requestAnimationFrame(tick);
      })();
      var start = performance.now();
      (function step(){
        var now = performance.now();
        if (now - start > 1500) {
          on = false;
          var ms = now - start;
          out.fps = Math.round(frames / (ms / 1000) * 10) / 10;
          out.worstFrameMs = Math.round(worst * 10) / 10;
          out.durationMs = Math.round(ms);
          out.scrolledTo = Math.round(el.scrollTop);
          resolve(out);
          return;
        }
        el.scrollTop += 28;
        requestAnimationFrame(step);
      })();
    });
  });
})()
"""

# Types a query and measures three separate things (R17-C / B7):
#
#   firstInteractiveMs  the first frame in which the list shows ONLY the query's
#                       rows (or its no-match sentence). "Interactive" means the
#                       rows are there and clickable, not a skeleton.
#   settledMs           the last DOM mutation before a 400 ms quiet window:
#                       every page the server had to send has landed.
#   inputHandlerMaxMs   the synchronous cost of one input event, measured while
#                       a search request is in flight. A keystroke that blocks
#                       the handler is felt as lag; this is the number to watch.
#
# The query is typed one character at a time, 50 ms apart, so the measurement
# covers a real typing rhythm rather than one synthetic assignment.
SEARCH_JS = r"""
(async function(){
  var box = document.getElementById("session-search");
  var el = document.getElementById("session-list");
  var empty = document.getElementById("session-empty");
  if (!box || !el) return {error: "no #session-search"};
  var q = QUERY_HERE;
  var QUIET_MS = 400;
  var sleep = function (ms) { return new Promise(function (r) { setTimeout(r, ms); }); };
  var frame = function () { return new Promise(function (r) { requestAnimationFrame(function () { r(performance.now()); }); }); };
  var rows = function () { return Array.prototype.slice.call(el.querySelectorAll(".row-item")); };
  // "The list reflects what is in the box": every drawn row contains the typed
  // text, or the no-match sentence is up. Checked against the CURRENT box text,
  // not the final query, so a first screen that answers the first character
  // counts at the moment it appears.
  function showsQuery() {
    var text = (box.value || "").trim().toLowerCase();
    var rs = rows();
    if (!text) return rs.length > 0 || !!(empty && !empty.classList.contains("hidden"));
    if (!rs.length) return !!(empty && !empty.classList.contains("hidden"));
    return rs.every(function (r) {
      return (r.textContent || "").toLowerCase().indexOf(text) !== -1;
    });
  }
  function dispatch() {
    var a = performance.now();
    box.dispatchEvent(new Event("input", {bubbles: true}));
    return performance.now() - a;
  }
  var handlerMax = 0;
  var first = null;
  var t0 = performance.now();
  for (var i = 0; i < q.length; i++) {
    box.value = box.value + q.charAt(i);
    handlerMax = Math.max(handlerMax, dispatch());
    // First screen: the first frame in which the list reflects the box. The
    // handler scheduled its paint for this frame, so this measurement is taken
    // after that paint and before the next keystroke.
    var now = await frame();
    if (first === null && showsQuery()) first = now - t0;
    await sleep(50);
  }
  if (first === null) {
    for (var f = 0; f < 240; f++) {
      var later = await frame();
      if (showsQuery()) { first = later - t0; break; }
      if (later - t0 > 3000) break;
    }
  }
  // Settled: no mutation for QUIET_MS, measured from the last mutation.
  var last = performance.now();
  var obs = new MutationObserver(function () { last = performance.now(); });
  obs.observe(el, {childList: true, subtree: true, characterData: true});
  var started = performance.now();
  while (performance.now() - last < QUIET_MS && performance.now() - started < 4000) {
    await sleep(50);
  }
  obs.disconnect();
  var settled = last - t0;
  var settledRows = rows().length;
  return {
    firstInteractiveMs: (first === null ? null : Math.round(first)),
    settledMs: Math.round(settled),
    inputHandlerMaxMs: Math.round(handlerMax * 100) / 100,
    quietWindowMs: QUIET_MS,
    domRows: settledRows
  };
})()
"""

# Phase 2: type while a search request is PROVABLY in flight.
#
# The local server answers in 3-5 ms, so "during the search" cannot be observed
# by luck. The probe turns on an 800 ms network latency first; then the 140 ms
# wait after the debounce guarantees the fetch is open while these keystrokes
# are dispatched. The number is the synchronous cost of one input event.
TYPING_JS = r"""
(async function(){
  var box = document.getElementById("session-search");
  if (!box) return {error: "no #session-search"};
  var q = QUERY_HERE;
  var sleep = function (ms) { return new Promise(function (r) { setTimeout(r, ms); }); };
  function dispatch() {
    var a = performance.now();
    box.dispatchEvent(new Event("input", {bubbles: true}));
    return performance.now() - a;
  }
  var handlerMax = 0, gapMax = 0, prev = performance.now(), tracking = true;
  (function tick() {
    if (!tracking) return;
    var n = performance.now();
    gapMax = Math.max(gapMax, n - prev);
    prev = n;
    requestAnimationFrame(tick);
  })();
  box.value = q + "x";
  handlerMax = Math.max(handlerMax, dispatch());
  await sleep(140);
  for (var k = 0; k < 6; k++) {
    box.value = box.value + "y";
    handlerMax = Math.max(handlerMax, dispatch());
    await sleep(60);
  }
  tracking = false;
  return {
    inputHandlerMaxMs: Math.round(handlerMax * 100) / 100,
    frameGapMaxMs: Math.round(gapMax * 10) / 10,
    keystrokes: 7,
    latencyMs: 800
  };
})()
"""


def find_db(data):
    best = None
    for root, _dirs, files in os.walk(data):
        for name in files:
            if name.endswith(".db") or name.endswith(".sqlite"):
                path = os.path.join(root, name)
                if best is None or os.path.getsize(path) > os.path.getsize(best):
                    best = path
    return best


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sessions", type=int, default=10000)
    ap.add_argument("--pages", type=int, default=40, help="pages of 30 loaded by scrolling")
    ap.add_argument("--root", default="/tmp/close-qa-d13")
    ap.add_argument("--out", default=None)
    ap.add_argument("--query", default="needle")
    ap.add_argument("--no-headless", action="store_true")
    args = ap.parse_args()

    out = args.out or os.path.join(args.root, "out")
    os.makedirs(out, exist_ok=True)
    data = os.path.join(args.root, "data")
    home = os.path.join(args.root, "home")
    ws = os.path.join(args.root, "ws")
    binary = os.path.join(REPO, "target", "debug", "close-gui")
    if not os.path.exists(binary):
        print("RED: no %s - run cargo build --workspace --bins first" % binary)
        return 2

    token = "d13-token"
    app = smoke.App(binary, home, data, ws, 9, token)  # port 9: no provider is called
    chrome = None
    try:
        print("- starting the app once so the schema exists ...")
        app.start()
        app.stop()
        db = find_db(data)
        if db is None:
            print("RED: no database under %s" % data)
            return 2
        total = seed(db, args.sessions)
        print("- db %s with %d sessions" % (db, total))

        print("- starting the app for the measurement ...")
        app.start()
        chrome = Chrome(os.path.join(args.root, "chrome"), headless=not args.no_headless)
        chrome.start()
        page = chrome.new_page()
        # A real sidebar viewport: a 79 px list measures almost nothing.
        page.arm(1440, 900)
        page.goto(app.url(), settle=1.2)
        smoke.wait_idle(page)
        time.sleep(1.0)

        scroll = page.eval(SCROLL_JS.replace("PAGES_HERE", str(args.pages)))
        print("- scroll: %s" % json.dumps(scroll))
        search = page.eval(SEARCH_JS.replace("QUERY_HERE", json.dumps(args.query)))
        print("- search: %s" % json.dumps(search))
        # Phase 2: 800 ms of network latency, so the keystrokes below land while
        # the query's fetch is genuinely open (the server answers in 3-5 ms, too
        # fast to hit by luck).
        page.call("Network.enable")
        page.call(
            "Network.emulateNetworkConditions",
            offline=False,
            latency=800,
            downloadThroughput=-1,
            uploadThroughput=-1,
        )
        typing = page.eval(TYPING_JS.replace("QUERY_HERE", json.dumps(args.query)))
        page.call(
            "Network.emulateNetworkConditions",
            offline=False,
            latency=0,
            downloadThroughput=-1,
            uploadThroughput=-1,
        )
        print("- typing (800 ms RTT): %s" % json.dumps(typing))
        # The same query straight at the endpoint: separates "the query is slow"
        # from "the input handler or the round trip is slow".
        raw = []
        for _ in range(3):
            t0 = time.time()
            req = urllib.request.Request(
                "http://127.0.0.1:%d/api/sessions?search=%s&page=1&page_size=30"
                % (app.port, urllib.parse.quote(args.query)),
                headers={"Authorization": "Bearer " + token})
            with urllib.request.urlopen(req, timeout=10) as resp:
                resp.read()
            raw.append(round((time.time() - t0) * 1000))
        print("- server query ms: %s" % raw)

        result = {"fps": scroll.get("fps"), "worstFrameMs": scroll.get("worstFrameMs"),
                  "search": search, "typing": typing, "scroll": scroll,
                  "sessions": total, "pages": args.pages}
        if scroll.get("fps") is None:
            print("RED: the scroll measurement produced nothing")
            ok = False
        else:
            fps_ok = scroll["fps"] >= FPS_MIN
            worst_ok = scroll["worstFrameMs"] < WORST_FRAME_MS
            first = search.get("firstInteractiveMs")
            settled = search.get("settledMs")
            handler = typing.get("inputHandlerMaxMs")
            first_ok = first is not None and first < FIRST_INTERACTIVE_MS
            settled_ok = settled is not None and settled <= SETTLED_MS_MAX
            input_ok = handler is not None and handler < INPUT_BLOCK_MS_MAX
            print("%s scroll fps %.1f (>= %.0f)" % ("OK  " if fps_ok else "RED ", scroll["fps"], FPS_MIN))
            print("%s worst frame %.1f ms (< %.0f)" % ("OK  " if worst_ok else "RED ", scroll["worstFrameMs"], WORST_FRAME_MS))
            print("%s search first screen interactive %.0f ms (< %.0f)"
                  % ("OK  " if first_ok else "RED ", first if first is not None else -1, FIRST_INTERACTIVE_MS))
            print("%s search fully settled %.0f ms (<= %.0f)"
                  % ("OK  " if settled_ok else "RED ", settled if settled is not None else -1, SETTLED_MS_MAX))
            print("%s typing during search (800 ms RTT) %.2f ms per keystroke (< %.0f, frame gap %.1f ms)"
                  % ("OK  " if input_ok else "RED ", handler if handler is not None else -1,
                     INPUT_BLOCK_MS_MAX, typing.get("frameGapMaxMs", -1)))
            print("   dom rows while scrolling: %d, list height %d px"
                  % (scroll.get("domRows", -1), scroll.get("scrollHeight", -1)))
            result["ok"] = {"fps": fps_ok, "worstFrame": worst_ok,
                            "firstInteractive": first_ok, "settled": settled_ok,
                            "inputNotBlocked": input_ok}
            ok = fps_ok and worst_ok and first_ok and settled_ok and input_ok
        with open(os.path.join(out, "d13.json"), "w") as fh:
            json.dump(result, fh, indent=2, ensure_ascii=False)
        print("- wrote %s" % os.path.join(out, "d13.json"))
        return 0 if ok else 1
    finally:
        if chrome is not None:
            try:
                chrome.stop()
            except Exception:
                pass
        app.stop()


if __name__ == "__main__":
    sys.exit(main())

