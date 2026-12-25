#!/usr/bin/env python3
"""A real Chrome, driven over the DevTools Protocol — stdlib only.

Why this file exists
--------------------
R11 shipped green because every UI test ran the shipped JavaScript under a DOM
shim. A shim has no layout engine, no cascade, no nesting: it cannot see that
#ws-empty lives INSIDE #ws-body (so clearing one deletes the other), it has no
getComputedStyle that resolves a transition, and it has no frames to drop. The
three bugs a user found on the installed build were all invisible there.

So the QA layer moves one level down the stack: launch the real binary, open
the real page in a real browser, click, and assert against the real DOM.

This module is deliberately dependency-free (no pip, no node, no chromedriver):
urllib finds the tab, and ~150 lines of RFC 6455 do the rest. Nothing here is
specific to Close-Code; scripts/smoke.py adds the scenarios.

    from cdp import Chrome
    chrome = Chrome("/tmp/qa-chrome")
    chrome.start()
    page = chrome.new_page("http://127.0.0.1:8799/#token=abc")
    print(page.eval("document.title"))
    page.screenshot("/tmp/shot.png")
    chrome.stop()
"""

import base64
import json
import os
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

CHROME_BIN = os.environ.get(
    "CLOSE_CHROME_BIN",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
)


class WsError(IOError):
    pass


class WebSocket(object):
    """RFC 6455 client: text frames out, one assembled message in."""

    def __init__(self, url, timeout=30.0):
        if not url.startswith("ws://"):
            raise ValueError("only ws:// is supported, got %r" % (url,))
        hostport, _, path = url[5:].partition("/")
        host, _, port = hostport.rpartition(":")
        self.sock = socket.create_connection((host, int(port)), timeout=timeout)
        self.sock.settimeout(timeout)
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        request = (
            "GET /%s HTTP/1.1\r\n"
            "Host: %s\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            "Sec-WebSocket-Key: %s\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        ) % (path, hostport, key)
        self.sock.sendall(request.encode("ascii"))
        raw = b""
        while b"\r\n\r\n" not in raw:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise WsError("connection closed during the handshake")
            raw += chunk
        head, _, self._buf = raw.partition(b"\r\n\r\n")
        status = head.split(b"\r\n", 1)[0]
        if b" 101" not in status:
            raise WsError("handshake rejected: %r" % (status[:200],))

    # -- framing ----------------------------------------------------------
    def _fill(self, n):
        while len(self._buf) < n:
            chunk = self.sock.recv(1 << 16)
            if not chunk:
                raise WsError("socket closed")
            self._buf += chunk
        out, self._buf = self._buf[:n], self._buf[n:]
        return out

    def _frame(self, opcode, payload):
        mask = os.urandom(4)
        n = len(payload)
        header = bytearray([0x80 | opcode])
        if n < 126:
            header.append(0x80 | n)
        elif n < (1 << 16):
            header.append(0x80 | 126)
            header += struct.pack(">H", n)
        else:
            header.append(0x80 | 127)
            header += struct.pack(">Q", n)
        header += mask
        masked = bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def send(self, text):
        self._frame(0x1, text.encode("utf-8"))

    def recv(self):
        parts = []
        while True:
            b0, b1 = self._fill(2)
            fin = bool(b0 & 0x80)
            opcode = b0 & 0x0F
            masked = bool(b1 & 0x80)
            n = b1 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._fill(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._fill(8))[0]
            mask = self._fill(4) if masked else b""
            data = self._fill(n) if n else b""
            if masked:
                data = bytes(byte ^ mask[i % 4] for i, byte in enumerate(data))
            if opcode == 0x9:  # ping
                self._frame(0xA, data)
                continue
            if opcode == 0x8:
                raise WsError("closed by peer")
            parts.append(data)
            if fin:
                return b"".join(parts).decode("utf-8", "replace")

    def close(self):
        try:
            self._frame(0x8, b"")
        except Exception:
            pass
        try:
            self.sock.close()
        except Exception:
            pass


class Page(object):
    """One tab. call() is synchronous; events are drained and dropped."""

    def __init__(self, ws, target_id):
        self.ws = ws
        self.target_id = target_id
        self._id = 0

    def call(self, method, **params):
        self._id += 1
        mid = self._id
        self.ws.send(json.dumps({"id": mid, "method": method, "params": params}))
        deadline = time.time() + 90
        while True:
            if time.time() > deadline:
                raise WsError("timed out waiting for %s" % (method,))
            msg = json.loads(self.ws.recv())
            if msg.get("id") != mid:
                continue  # an event, or an answer to a call we already gave up on
            if "error" in msg:
                raise RuntimeError("%s failed: %s" % (method, json.dumps(msg["error"])))
            return msg.get("result", {})

    # -- page basics ------------------------------------------------------
    def arm(self, width=1440, height=900):
        self.call("Page.enable")
        self.call("Runtime.enable")
        self.call("Emulation.setDeviceMetricsOverride", width=width, height=height,
                  deviceScaleFactor=1, mobile=False)
        self.call("Emulation.setEmulatedMedia", features=[])

    def goto(self, url, settle=0.6):
        self.call("Page.navigate", url=url)
        self.wait("document.readyState === 'complete'", timeout=25)
        time.sleep(settle)

    def wait(self, expression, timeout=15.0, interval=0.05):
        deadline = time.time() + timeout
        last = None
        while time.time() < deadline:
            try:
                last = self.eval(expression)
            except RuntimeError:
                last = None
            if last:
                return last
            time.sleep(interval)
        raise RuntimeError("timed out waiting for: %s" % (expression,))

    def eval(self, expression, await_promise=True):
        result = self.call(
            "Runtime.evaluate",
            expression=expression,
            returnByValue=True,
            awaitPromise=await_promise,
            userGesture=True,
        )
        if result.get("exceptionDetails"):
            detail = result["exceptionDetails"]
            text = detail.get("exception", {}).get("description") or detail.get("text")
            raise RuntimeError("JS threw: %s" % (text or json.dumps(detail)[:400],))
        return result.get("result", {}).get("value")

    def screenshot(self, path):
        data = self.call("Page.captureScreenshot", format="png")["data"]
        directory = os.path.dirname(os.path.abspath(path))
        if directory and not os.path.isdir(directory):
            os.makedirs(directory)
        with open(path, "wb") as fh:
            fh.write(base64.b64decode(data))
        return path

    # -- input ------------------------------------------------------------
    def box(self, script):
        """Viewport box of the first node matched by a JS snippet."""
        return self.eval(
            "(function(){var el=%s; if(!el) return null;"
            "var r=el.getBoundingClientRect();"
            "if(r.width===0||r.height===0) return null;"
            "return {x:r.left+r.width/2,y:r.top+r.height/2,"
            "l:r.left,t:r.top,r:r.right,b:r.bottom,w:r.width,h:r.height};})()" % (script,)
        )

    def mouse(self, kind, x, y, button="left", clicks=1):
        self.call(
            "Input.dispatchMouseEvent",
            type=kind,
            x=x,
            y=y,
            button=button,
            buttons=1 if kind in ("mousePressed", "mouseMoved") and button == "left" else 0,
            clickCount=clicks,
        )

    def click_xy(self, x, y):
        self.mouse("mouseMoved", x, y)
        self.mouse("mousePressed", x, y)
        self.mouse("mouseReleased", x, y)
        time.sleep(0.05)

    def click(self, script, settle=0.12):
        """Real mouse click at the centre of the node the snippet returns."""
        box = self.box(script)
        if not box:
            raise RuntimeError("nothing to click for: %s" % (script,))
        self.click_xy(box["x"], box["y"])
        if settle:
            time.sleep(settle)
        return box

    def drag(self, script, to_x, steps=12):
        box = self.box(script)
        if not box:
            raise RuntimeError("nothing to drag for: %s" % (script,))
        start_x = box["l"] + 2
        self.mouse("mousePressed", start_x, box["y"])
        for i in range(1, steps + 1):
            x = start_x + (to_x - start_x) * i / float(steps)
            self.call("Input.dispatchMouseEvent", type="mouseMoved", x=x,
                      y=box["y"], button="left", buttons=1)
            time.sleep(0.012)
        self.mouse("mouseReleased", to_x, box["y"])
        time.sleep(0.25)

    def type_text(self, text):
        for ch in text:
            self.call("Input.dispatchKeyEvent", type="char", text=ch)

    def close(self):
        self.ws.close()


class Chrome(object):
    def __init__(self, user_data_dir=None, port=None, headless=True,
                 window=(1440, 900), binary=None):
        self.binary = binary or CHROME_BIN
        self.user_data_dir = user_data_dir or tempfile.mkdtemp(prefix="close-cdp-")
        self._owns_dir = user_data_dir is None
        self.port = port or _free_port()
        self.headless = headless
        self.window = window
        self.proc = None

    def start(self):
        if not os.path.exists(self.binary):
            raise RuntimeError("no Chrome at %s (set CLOSE_CHROME_BIN)" % (self.binary,))
        args = [
            self.binary,
            "--remote-debugging-port=%d" % self.port,
            "--user-data-dir=%s" % self.user_data_dir,
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-extensions",
            "--disable-features=Translate,MediaRouter,OptimizationHints",
            "--window-size=%d,%d" % self.window,
            "about:blank",
        ]
        if self.headless:
            args.insert(1, "--headless=new")
        self.proc = subprocess.Popen(
            args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                with urllib.request.urlopen(
                    "http://127.0.0.1:%d/json/version" % self.port, timeout=1
                ) as resp:
                    json.loads(resp.read().decode("utf-8"))
                    return self
            except (urllib.error.URLError, OSError, ValueError):
                time.sleep(0.1)
        raise RuntimeError("Chrome did not open a DevTools port on %d" % (self.port,))

    def new_page(self, url=None, width=1440, height=900):
        try:
            with urllib.request.urlopen(
                "http://127.0.0.1:%d/json/new?about:blank" % self.port, timeout=5
            ) as resp:
                target = json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError:
            # Newer Chrome only accepts PUT on /json/new.
            req = urllib.request.Request(
                "http://127.0.0.1:%d/json/new?about:blank" % self.port, method="PUT"
            )
            with urllib.request.urlopen(req, timeout=5) as resp:
                target = json.loads(resp.read().decode("utf-8"))
        page = Page(WebSocket(target["webSocketDebuggerUrl"]), target["id"])
        page.arm(width=width, height=height)
        if url:
            page.goto(url)
        return page

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                self.proc.terminate()
                self.proc.wait(timeout=10)
            except Exception:
                try:
                    self.proc.kill()
                except Exception:
                    pass
        if self._owns_dir:
            shutil.rmtree(self.user_data_dir, ignore_errors=True)


def _free_port():
    sock = socket.socket()
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


if __name__ == "__main__":
    chrome = Chrome("/tmp/close-cdp-selftest")
    chrome.start()
    try:
        page = chrome.new_page("data:text/html,<title>ok</title><b>hi</b>")
        print("title:", page.eval("document.title"))
        print("body:", page.eval("JSON.stringify(document.body.getBoundingClientRect())"))
        print("shot:", page.screenshot("/tmp/close-cdp-selftest.png"))
    finally:
        chrome.stop()
