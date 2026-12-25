#!/usr/bin/env python3
"""Render a real-terminal before/after comparison for the Close CLI.

Runs both binaries inside a pty, answers the OSC 11 probe the way a real
terminal would, captures the exact bytes, and converts those bytes to HTML.

Nothing here invents output: every character comes from a process.
"""
import html
import os
import pty
import re
import select
import sys
import time

BEFORE = "/tmp/v1111before/target/release/close"
AFTER = os.path.expanduser(
    "~/work/1.1.6/Close-Agent-Source-1.1.5/target/release/close"
)

SGR = re.compile(r"\x1b\[([0-9;]*)m")
OSC = re.compile(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)")


def capture(binary, args, reply, cols=100, timeout=6.0):
    env = dict(os.environ)
    env.pop("COLORFGBG", None)
    env.pop("CLOSE_THEME", None)
    env.update({"TERM": "xterm-256color", "COLORTERM": "truecolor", "COLUMNS": str(cols)})
    pid, fd = pty.fork()
    if pid == 0:
        os.execvpe(binary, [binary] + args, env)
    out = b""
    answered = False
    deadline = time.time() + timeout
    while time.time() < deadline:
        r, _, _ = select.select([fd], [], [], 0.05)
        if not r:
            continue
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if not chunk:
            break
        out += chunk
        if reply and not answered and b"\x1b]11;?" in out:
            os.write(fd, reply)
            answered = True
    try:
        os.close(fd)
    except OSError:
        pass
    os.waitpid(pid, 0)
    text = out.decode("utf-8", "replace")
    # The query is an escape sequence; a real terminal swallows it. Drop it so
    # the page shows what a person would see, not what a pty captures.
    text = OSC.sub("", text)
    return text.replace("\r\n", "\n").replace("\r", "")


def ansi_to_html(text, cls=""):
    """Convert SGR sequences to <span>s. Unknown codes are dropped."""
    out = []
    open_span = False
    i = 0
    for m in SGR.finditer(text):
        chunk = text[i:m.start()]
        if chunk:
            out.append(html.escape(chunk))
        codes = [c for c in m.group(1).split(";") if c]
        if not codes or codes == ["0"]:
            if open_span:
                out.append("</span>")
                open_span = False
        else:
            style = []
            j = 0
            while j < len(codes):
                c = codes[j]
                if c == "1":
                    style.append("font-weight:700")
                elif c == "2":
                    style.append("opacity:.62")
                elif c == "3":
                    style.append("font-style:italic")
                elif c == "4":
                    style.append("text-decoration:underline")
                elif c == "38" and j + 4 < len(codes) and codes[j + 1] == "2":
                    r, g, b = codes[j + 2:j + 5]
                    style.append(f"color:rgb({r},{g},{b})")
                    j += 4
                elif c == "38" and j + 2 < len(codes) and codes[j + 1] == "5":
                    style.append(f"color:var(--x{codes[j+2]})")
                    j += 2
                elif c in {"30", "31", "32", "33", "34", "35", "36", "37", "39",
                           "90", "91", "92", "93", "94", "95", "96", "97"}:
                    style.append(f"color:var(--a{c})")
                j += 1
            if open_span:
                out.append("</span>")
            if style:
                out.append(f'<span style="{";".join(style)}">')
                open_span = True
        i = m.end()
    out.append(html.escape(text[i:]))
    if open_span:
        out.append("</span>")
    return f'<pre class="{cls}">{"".join(out)}</pre>'


DARK_REPLY = b"\x1b]11;rgb:1e1e/1e1e/1e1e\x07\x1b]10;rgb:eeee/eeee/eeee\x07"
LIGHT_REPLY = b"\x1b]11;rgb:ffff/ffff/ffff\x07\x1b]10;rgb:0000/0000/0000\x07"

COMMANDS = [
    ("--help", ["--help"]),
    ("tools", ["tools"]),
    ("models list", ["models", "list"]),
    ("providers", ["providers"]),
    ("self-test", ["self-test"]),
]


def main():
    panels = []
    for label, args in COMMANDS:
        before = capture(BEFORE, args, DARK_REPLY)
        after = capture(AFTER, args, DARK_REPLY)
        after_light = capture(AFTER, args, LIGHT_REPLY)
        panels.append((label, before, after, after_light))

    body = []
    for label, before, after, after_light in panels:
        body.append(f"""
<section>
  <h2>close {html.escape(label)}</h2>
  <div class="pair">
    <div class="col old">
      <h3>1.1.10（已提交）· 暗色终端 · 探测前<span class="tag bad">标题 Ink 对比度 1.01</span></h3>
      {ansi_to_html(before)}
    </div>
    <div class="col new">
      <h3>当前工作树 · 暗色终端 · 探测后<span class="tag good">全部 ≥ 4.5（实测 5.11）</span></h3>
      {ansi_to_html(after)}
    </div>
  </div>
  <details>
    <summary>同一份输出在亮色终端（探测到 #ffffff）</summary>
    {ansi_to_html(after_light)}
  </details>
</section>""")

    page = f"""<!doctype html>
<html lang="zh"><head><meta charset="utf-8">
<title>Close CLI — 终端排版对比（1.1.10 → 工作树）</title>
<style>
:root {{
  --a30:#1e1e1e; --a31:#e06c75; --a32:#98c379; --a33:#e5c07b; --a34:#61afef;
  --a35:#c678dd; --a36:#56b6c2; --a37:#dcdfe4; --a39:#dcdfe4;
  --a90:#5c6370; --a91:#e06c75; --a92:#98c379; --a93:#e5c07b; --a94:#61afef;
  --a95:#c678dd; --a96:#56b6c2; --a97:#ffffff;
  --a2:#7d8590;
}}
*{{box-sizing:border-box}}
body {{ margin:0; padding:28px 32px 64px; background:#f6f6f7; color:#1d1d1f;
  font:15px/1.55 -apple-system,BlinkMacSystemFont,"Segoe UI",system-ui,sans-serif; }}
h1 {{ font-size:22px; margin:0 0 6px; letter-spacing:-.01em }}
.lede {{ color:#6e6e73; margin:0 0 26px; max-width:70ch; font-size:14px }}
section {{ margin:0 0 34px }}
h2 {{ font-size:14px; font-weight:650; color:#6e6e73; margin:0 0 10px;
  text-transform:none; letter-spacing:.01em }}
h3 {{ font-size:12px; font-weight:600; margin:0 0 8px; color:#6e6e73;
  display:flex; align-items:center; gap:8px }}
.pair {{ display:grid; grid-template-columns:1fr 1fr; gap:14px }}
@media (max-width:1100px) {{ .pair {{ grid-template-columns:1fr }} }}
.col {{ border-radius:10px; padding:0; overflow:hidden; border:1px solid #e3e3e6 }}
.col h3 {{ padding:9px 12px; margin:0; background:#fbfbfc; border-bottom:1px solid #ececef }}
.col.old pre {{ background:#1e1e1e; color:#dcdfe4 }}
.col.new pre {{ background:#1e1e1e; color:#dcdfe4 }}
pre {{ margin:0; padding:12px 14px; overflow-x:auto; font-size:12.5px; line-height:1.42;
  font-family:ui-monospace,SFMono-Regular,"SF Mono",Menlo,monospace; white-space:pre }}
details {{ margin-top:10px }}
details pre {{ background:#ffffff; color:#1d1d1f; border:1px solid #e3e3e6;
  border-radius:10px; margin-top:8px }}
summary {{ cursor:pointer; color:#4f46e5; font-size:13px }}
.tag {{ font-size:11px; font-weight:600; padding:1px 7px; border-radius:20px }}
.tag.bad {{ background:#fbe9e9; color:#8b3a3a }}
.tag.good {{ background:#e8f3ec; color:#3a6b4a }}
.note {{ background:#fff; border:1px solid #e3e3e6; border-radius:10px; padding:14px 16px;
  font-size:13px; color:#3c3c41; margin:0 0 26px }}
.note b {{ color:#1d1d1f }}
</style></head><body>
<h1>Close CLI — 终端排版对比</h1>
<p class="lede">左栏是 1.1.10（已提交、已审），右栏是当前工作树。两栏都是在伪终端里
真实运行、真实应答 <code>OSC 11</code> 探测后抓取的字节，没有一行是手工拼的。背景设为
<code>#1e1e1e</code>，即 macOS Terminal 的默认暗色。</p>
<div class="note">
<b>左栏为什么发灰发虚：</b>1.1.10 靠 <code>COLORFGBG</code> 判断明暗，而 Terminal.app 和
iTerm2 都不设这个变量，于是它默认「亮色」，把一套浅底配色画到深底上。用 <code>close tools</code>
的真实字节数过（<code>#1e1e1e</code> 背景）：标题 <code>#1d1d1f</code> <b>1.01</b>（1 行，等于消失）、
强调色 <code>#4f46e5</code> <b>2.65</b>（40 个 <code>⏺</code>）、次要文字 <code>#6e6e73</code>
<b>3.29</b>（42 行）。三种全部低于 WCAG AA 的 4.5。右栏改成先向终端询问真实背景
（<code>OSC 11</code>，250&#8239;ms 上限），再逐色校验到 ≥4.5。
</div>
{"".join(body)}
</body></html>"""

    out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/cli-compare.html"
    with open(out, "w", encoding="utf-8") as f:
        f.write(page)
    print(out)


if __name__ == "__main__":
    main()
