#!/usr/bin/env python3
"""R20 probe - the keychain error list: measured, photographed, and walked.

Why this exists
    The keychain error was one PARAGRAPH per provider, printed into a red box at
    the top of the settings drawer. Six broken models filled the page, the right
    side was cropped and no control was reachable - the user could not use the
    settings page at all.

What it does
    1. starts an ISOLATED app (its own CLOSE_CODE_HOME and data dir) with SIX
       profiles whose keys live in the keychain and cannot be read. The store is
       the QA in-memory one, so this never touches - or prompts - the login
       keychain;
    2. opens the settings drawer in a real browser and MEASURES the error block:
       collapsed (must be <= 44 px) and expanded with six rows (must be
       <= 220 px), at 1400x900 and at 1180x720, and proves the page is still
       USABLE (the tabs and the Save button stay hittable);
    3. photographs both states at both sizes;
    4. walks the three ways out and PROVES each one:
         retry     - one row is retried, in place, and says why it still fails;
         refill    - the key typed again goes into the keychain, row turns green;
         plaintext - the key typed again stays in config.toml, the model really
                     WORKS with it, and then it is moved back to the keychain.

Usage
    python3 scripts/qa/r20_probe.py [--out DIR] [--root DIR] [--keep]

Exit code 0 when every check passes, 1 otherwise.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(REPO, "scripts"))

import smoke  # noqa: E402
from cdp import Chrome  # noqa: E402

APP = os.path.join(REPO, "target", "debug", "close-gui")

PROFILES = ["DeepSeek Z", "GLM 4.6", "Kimi K2", "Qwen3 Max", "OpenAI o4", "Local Ollama"]
PLAIN_SLOT = PROFILES[2]   # active profile: the plaintext round trip uses this one
REFILL_SLOT = PROFILES[1]
RETRY_SLOT = PROFILES[0]

COLLAPSED_MAX = 44.0
EXPANDED_MAX = 220.0
SIZES = [(1400, 900), (1180, 720)]
KEY = "sk-r20-qa-0000000000000000"

FAILURES = []


def check(cond, msg):
    if cond:
        print("PASS  " + msg)
    else:
        FAILURES.append(msg)
        print("FAIL  " + msg)
    return bool(cond)


def sel(expr):
    return "document.querySelector(%s)" % json.dumps(expr)


class Probe(object):
    def __init__(self, root, stub_port, token="r20-qa-token"):
        self.root = root
        self.home = os.path.join(root, "home")
        self.data = os.path.join(root, "data")
        self.workspace = os.path.join(root, "workspace")
        self.stub_port = stub_port
        self.token = token
        self.port = smoke.free_port()
        self.proc = None
        self.log = None

    def write_config(self):
        for directory in (self.home, self.data, self.workspace):
            if not os.path.isdir(directory):
                os.makedirs(directory)
        base = "http://127.0.0.1:%d/v1" % self.stub_port
        lines = [
            "providers = []",
            "",
            "[kernel]",
            "max_tasks = 8",
            "mem_limit_mb = 512",
            "",
            "[runtime]",
            'log_level = "warn"',
            'cache_dir = "%s"' % os.path.join(self.data, "cache"),
            "workers = 4",
            "",
            "[plugins]",
            "builtin_paths = []",
            "user_paths = []",
            "auto_load = false",
            "",
            "[model]",
            'provider = "openai"',
            'base_url = "%s"' % base,
            'api_key = ""',
            'model_name = "qa-stub"',
            'active_profile = "%s"' % PLAIN_SLOT,
            "vision_enabled = false",
            'autonomy_level = "full"',
            "trust_mode = true",
            "",
            "[tools]",
            'allowed_dirs = ["%s"]' % self.workspace,
            "",
        ]
        for name in PROFILES:
            lines += [
                "[[profiles]]",
                'name = "%s"' % name,
                'base_url = "%s"' % base,
                'model = "qa-stub"',
                'api_key_ref = "keyring:profile:%s"' % name,
                "",
            ]
        with open(os.path.join(self.home, "config.toml"), "w") as fh:
            fh.write("\n".join(lines))

    def start(self):
        self.write_config()
        env = dict(os.environ)
        env.update({
            "CLOSE_CODE_HOME": self.home,
            "CLOSE_CODE_DATA_DIR": self.data,
            "CLOSE_CODE_WORKSPACE": self.workspace,
            "CLOSE_GUI_PORT": str(self.port),
            "CLOSE_API_TOKEN": self.token,
            "CLOSE_NO_BROWSER": "1",
            "CLOSE_CODE_KEYRING": "qa-memory",
            "RUST_LOG": "warn",
        })
        self.log = open(os.path.join(self.data, "app.log"), "wb")
        self.proc = subprocess.Popen([APP], env=env, cwd=self.workspace,
                                     stdout=self.log, stderr=subprocess.STDOUT,
                                     start_new_session=True)
        deadline = time.time() + 45
        while time.time() < deadline:
            try:
                urllib.request.urlopen("http://127.0.0.1:%d/" % self.port, timeout=1).read()
                return self
            except Exception:
                if self.proc.poll() is not None:
                    raise RuntimeError("the app exited: see %s/app.log" % self.data)
                time.sleep(0.2)
        raise RuntimeError("the app never answered on %d" % self.port)

    def url(self):
        return "http://127.0.0.1:%d/#token=%s" % (self.port, self.token)

    def api(self, path, body=None):
        url = "http://127.0.0.1:%d%s" % (self.port, path)
        data = None
        headers = {"Authorization": "Bearer " + self.token}
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        req = urllib.request.Request(url, data=data, headers=headers,
                                     method="POST" if body is not None else "GET")
        with urllib.request.urlopen(req, timeout=60) as resp:
            return json.loads(resp.read().decode("utf-8"))

    def config_text(self):
        with open(os.path.join(self.home, "config.toml"), "r") as fh:
            return fh.read()

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except Exception:
                self.proc.kill()


def start_stub(workspace):
    state = smoke.StubState()
    state.workspace = workspace
    state.stub_port = None
    state.auth_headers = []
    smoke.StubHandler.state = state
    original = smoke.StubHandler.do_POST

    def do_POST(self):
        with smoke.StubHandler.state.lock:
            smoke.StubHandler.state.auth_headers.append(self.headers.get("Authorization"))
        return original(self)

    smoke.StubHandler.do_POST = do_POST
    server = smoke.ThreadingHTTPServer(("127.0.0.1", 0), smoke.StubHandler)
    state.stub_port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, state


def measure(page):
    return page.eval(
        "(function(){var b=document.querySelector('#keyring-error');"
        "if(!b) return null;var r=b.getBoundingClientRect();"
        "var d=document.querySelector('#settings-drawer');"
        "var dr=d?d.getBoundingClientRect():null;"
        "return {h:Math.round(r.height*100)/100,w:Math.round(r.width*100)/100,"
        "bottom:Math.round(r.bottom),right:Math.round(r.right),"
        "vh:window.innerHeight,vw:window.innerWidth,"
        "drawerRight:dr?Math.round(dr.right):null,"
        "rows:b.querySelectorAll('.errlist-row').length,"
        "reasons:b.querySelectorAll('.errlist-reason').length,"
        "summary:(b.querySelector('.errlist-summary-text')||{}).textContent||'',"
        "scrollH:b.scrollHeight,clientH:b.clientHeight};})()"
    )


def hittable(page, selector):
    return page.eval(
        "(function(){var el=document.querySelector(%s);"
        "if(!el) return null;el.scrollIntoView({block:'center'});"
        "var r=el.getBoundingClientRect();"
        "var x=Math.round(r.left+r.width/2),y=Math.round(r.top+r.height/2);"
        "var top=document.elementFromPoint(x,y);"
        "return {inView:r.top>=0&&r.bottom<=window.innerHeight,"
        "hit:!!(top&&(el===top||el.contains(top)))};})()" % json.dumps(selector)
    )


def open_settings(page):
    page.click(sel("#settings-btn"), settle=0.9)
    page.wait("document.querySelector('#settings-drawer') && "
              "!document.querySelector('#settings-drawer').classList.contains('hidden')", timeout=20)


def toggle(page):
    page.click(sel(".errlist-toggle"), settle=0.5)


def ensure_rows(page, want):
    """Idempotent: the harness must never depend on the previous toggle."""
    have = page.eval("document.querySelectorAll('.errlist-row').length")
    if want and have == 0:
        toggle(page)
    elif not want and have:
        toggle(page)


def shot(page, path):
    page.screenshot(path)
    print("      shot: " + path)


def row_state(page, slot):
    return page.eval(
        "(function(){var rows=document.querySelectorAll('.errlist-row');"
        "for(var i=0;i<rows.length;i++){"
        "if(rows[i].getAttribute('data-slot')===%s){"
        "var st=rows[i].querySelector('.errlist-row-status');"
        "return {status:st?st.textContent:'',ok:st?st.classList.contains('ok'):false,"
        "buttons:rows[i].querySelectorAll('.errlist-row-btn').length};}}"
        "return null;})()" % json.dumps(slot)
    )


def wait_for_key(stub, before):
    deadline = time.time() + 30
    while time.time() < deadline:
        with stub.lock:
            seen = list(stub.auth_headers)
        if len(seen) > before:
            return seen[before:]
        time.sleep(0.3)
    return []


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default=os.path.join(REPO, "docs", "v3", "r20"))
    parser.add_argument("--root", default="/tmp/close-r20-qa")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    os.makedirs(args.out, exist_ok=True)
    if os.path.isdir(args.root):
        shutil.rmtree(args.root)
    os.makedirs(args.root)

    workspace = os.path.join(args.root, "stub-workspace")
    os.makedirs(workspace, exist_ok=True)
    server, stub = start_stub(workspace)
    app = Probe(args.root, stub.stub_port)
    chrome = None
    try:
        app.start()
        chrome = Chrome(os.path.join(args.root, "chrome"))
        chrome.start()
        page = chrome.new_page(app.url(), width=1400, height=900)
        time.sleep(2.0)

        # ---- 1. the list: measured, and the page still usable -------------
        open_settings(page)
        page.wait("!!document.querySelector('.errlist-summary-text')", timeout=25)
        time.sleep(0.4)

        for width, height in SIZES:
            page.arm(width, height)
            time.sleep(0.5)
            collapsed = measure(page)
            check(collapsed is not None, "%dx%d: the error block exists" % (width, height))
            check(collapsed["rows"] == 0,
                  "%dx%d: the list starts collapsed (%d rows)" % (width, height, collapsed["rows"]))
            check(0 < collapsed["h"] <= COLLAPSED_MAX,
                  "%dx%d: collapsed height %.1fpx <= %.0fpx"
                  % (width, height, collapsed["h"], COLLAPSED_MAX))
            check(collapsed["right"] <= collapsed["vw"],
                  "%dx%d: the block is not cut off on the right" % (width, height))
            shot(page, os.path.join(args.out, "keyring-collapsed-%dx%d.png" % (width, height)))

            toggle(page)
            page.wait("document.querySelectorAll('.errlist-row').length === 6", timeout=15)
            time.sleep(0.4)
            expanded = measure(page)
            check(expanded["rows"] == 6, "%dx%d: six rows are shown" % (width, height))
            check(expanded["h"] <= EXPANDED_MAX,
                  "%dx%d: expanded height %.1fpx <= %.0fpx"
                  % (width, height, expanded["h"], EXPANDED_MAX))
            check(expanded["right"] <= expanded["vw"],
                  "%dx%d: the expanded block is not cut off" % (width, height))
            check(expanded["reasons"] == 1,
                  "%dx%d: one reason line for six rows with one cause (%d)"
                  % (width, height, expanded["reasons"]))
            check(expanded["summary"].startswith("6 "),
                  "%dx%d: the summary counts the broken models (%r)"
                  % (width, height, expanded["summary"]))

            tabs = hittable(page, ".settings-tabs")
            check(tabs is not None and tabs["hit"],
                  "%dx%d: the settings tabs are still clickable" % (width, height))
            save = hittable(page, "#settings-save")
            check(save is not None and save["hit"],
                  "%dx%d: the Save button is still clickable" % (width, height))
            shot(page, os.path.join(args.out, "keyring-expanded-%dx%d.png" % (width, height)))

            if width != SIZES[-1][0]:
                toggle(page)
                page.wait("document.querySelectorAll('.errlist-row').length === 0", timeout=10)

        # ---- 2. the three ways out ---------------------------------------
        page.arm(1400, 900)
        time.sleep(0.4)
        ensure_rows(page, True)
        page.wait("document.querySelectorAll('.errlist-row').length === 6", timeout=15)

        # (a) retry ONE slot: the row answers, in place.
        page.click(sel(".errlist-summary-btn"), settle=0.6)
        page.click(sel(".errlist-row[data-slot='profile:%s'] .errlist-row-btn" % RETRY_SLOT), settle=1.5)
        after = row_state(page, "profile:" + RETRY_SLOT)
        note = page.eval("(function(){var n=document.querySelector('.errlist-note');"
                         "return n?n.textContent:'';})()")
        check(after is not None, "retry: the row is still there")
        check(note != "", "retry: the row says WHY it still fails (%r)" % note[:50])
        check(page.eval("document.querySelectorAll('.errlist-row').length") == 6,
              "retry: the other rows did not move")

        # (b) write the key back into the keychain: the row turns green.
        page.click(sel(".errlist-row[data-slot='profile:%s'] .errlist-row-btn:nth-of-type(2)" % REFILL_SLOT), settle=0.8)
        check(page.eval("!!document.querySelector('.errlist-input')"),
              "refill: the form appears under the row")
        page.click(sel(".errlist-input"), settle=0.2)
        page.type_text(KEY)
        typed = page.eval("(document.querySelector('.errlist-input')||{}).value||''")
        check(typed == KEY, "refill: the key was typed into the field")
        page.click(sel(".errlist-form .errlist-row-btn"), settle=2.0)
        green = row_state(page, "profile:" + REFILL_SLOT)
        check(green is not None and green["ok"],
              "refill: the row turned green (%r)" % (green,))
        check(green is not None and green["buttons"] == 0,
              "refill: the fixed row no longer offers a fix")
        summary = page.eval("(document.querySelector('.errlist-summary-text')||{}).textContent||''")
        check(summary.startswith("5 "), "refill: the summary counts 5 now (%r)" % summary)
        shot(page, os.path.join(args.out, "keyring-refilled-1400x900.png"))

        # (c) plaintext: the key stays in config.toml, ON PURPOSE.
        page.click(sel(".errlist-row[data-slot='profile:%s'] .errlist-row-btn:nth-of-type(2)" % PLAIN_SLOT), settle=0.8)
        check(page.eval("!!document.querySelector('.errlist-input')"), "plaintext: the form appears")
        page.click(sel(".errlist-input"), settle=0.2)
        page.type_text(KEY)
        buttons = page.eval("Array.prototype.map.call("
                            "document.querySelectorAll('.errlist-form .errlist-row-btn'),"
                            "function(b){return b.textContent;})")
        check(len(buttons) == 3, "plaintext: the form offers three buttons (%r)" % (buttons,))
        page.click(sel(".errlist-form .errlist-row-btn:nth-of-type(2)"), settle=0.8)
        warned = page.eval("(function(){var w=document.querySelector('.errlist-warn');"
                           "return w?w.textContent:'';})()")
        check(warned != "", "plaintext: the warning is shown BEFORE the write (%r)" % warned[:50])
        check(KEY not in app.config_text(), "plaintext: the secret is NOT on the disk yet")
        shot(page, os.path.join(args.out, "keyring-plaintext-warning-1400x900.png"))
        page.click(sel(".errlist-form .errlist-row-btn:nth-of-type(2)"), settle=2.5)
        disk = app.config_text()
        check(KEY in disk, "plaintext: the key is now in config.toml, in the clear")
        plain_line = page.eval("(function(){var b=document.querySelector('#keyring-plaintext');"
                               "return b&&!b.classList.contains('hidden')?b.textContent:'';})()")
        check("plaintext" in plain_line.lower() or "in the clear" in plain_line.lower(),
              "plaintext: the page says so, out loud (%r)" % plain_line[:50])
        shot(page, os.path.join(args.out, "keyring-plaintext-1400x900.png"))

        # (d) the model REALLY works with that plaintext key.
        before = len(stub.auth_headers)
        try:
            app.api("/api/chat", {"input": "R20 plaintext round trip", "mode": "do"})
        except Exception as e:
            print("      chat returned early: %s" % e)
        sent = wait_for_key(stub, before)
        check(len(sent) > 0, "the model was called")
        check(any(a and KEY in a for a in sent),
              "the request carried the plaintext key (%r)" % (sent[:1],))

        # (e) and BACK into the keychain.
        page.click(sel(".keyring-plaintext-btn"), settle=2.5)
        disk = app.config_text()
        check(KEY not in disk, "back to keychain: config.toml holds no plaintext")
        check("api_key_ref" in disk, "back to keychain: the file holds a reference")
        gone = page.eval("(function(){var b=document.querySelector('#keyring-plaintext');"
                         "return !b||b.classList.contains('hidden');})()")
        check(gone, "back to keychain: the plaintext line is gone")
        before = len(stub.auth_headers)
        try:
            app.api("/api/chat", {"input": "R20 keychain round trip", "mode": "do"})
        except Exception as e:
            print("      chat returned early: %s" % e)
        sent = wait_for_key(stub, before)
        check(any(a and KEY in a for a in sent),
              "the model still works after moving the key back (%r)" % (sent[:1],))
        shot(page, os.path.join(args.out, "keyring-back-to-keychain-1400x900.png"))

    finally:
        if chrome is not None:
            try:
                chrome.stop()
            except Exception:
                pass
        app.stop()
        server.shutdown()
        if not args.keep:
            shutil.rmtree(args.root, ignore_errors=True)

    print("")
    if FAILURES:
        print("FAILED %d check(s):" % len(FAILURES))
        for f in FAILURES:
            print("  - " + f)
        return 1
    print("ALL PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
