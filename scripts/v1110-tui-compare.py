#!/usr/bin/env python3
"""Render the same session through two renderers, side by side.

Both panes come from a real pty run of a real binary (see drive.py): the frames
are what the terminal actually received, parsed by vt.py. Nothing here is
hand-drawn.

  ./gen_compare.py before.json after.json out.html
"""
import json
import sys


def css_color(st):
    bold = st.endswith("+b")
    k = st[:-2] if bold else st
    weight = "700" if bold else "400"
    if k.startswith("rgb("):
        return f"color:{k};font-weight:{weight}"
    if k.startswith("256:"):
        return f"color:var(--c{k[4:]},#d8d8d8);font-weight:{weight}"
    return f"color:var(--c{k},#d8d8d8);font-weight:{weight}"


def load(path):
    d = json.load(open(path, encoding="utf-8"))
    frames = []
    for f in d["frames"]:
        rows = []
        for line in f.get("lines") or []:
            rows.append([[t, css_color(s)] for t, s in line])
        frames.append(rows)
    return d["cols"], d["rows"], frames


def main():
    before_path, after_path, out = sys.argv[1], sys.argv[2], sys.argv[3]
    cols, rows, before = load(before_path)
    _, _, after = load(after_path)

    html = """<!doctype html>
<meta charset="utf-8">
<title>Close TUI 1.1.10 — 词标、转盘与对齐</title>
<style>
  :root{
    --bg:#141416; --panel:#1b1b1f; --line:#2a2a30; --ink:#e8e8ed; --dim:#8e8e93;
    /* the 16-colour palette, for terminals that did not answer the probe */
    --cd:#d8d8d8; --c30:#3b3b3b; --c31:#e06c75; --c32:#98c379; --c33:#e5c07b;
    --c34:#61afef; --c35:#c678dd; --c36:#56b6c2; --c37:#dcdfe4;
    --c90:#6b7280; --c91:#ff7b86; --c92:#b5e890; --c93:#f5d08a;
    --c94:#7cc4ff; --c95:#d99cf0; --c96:#6fd3de; --c97:#ffffff;
    --c2:#8e8e93; --c7:#d8d8d8; --c12:#7cc4ff; --c10:#98c379; --c9:#e06c75;
  }
  *{box-sizing:border-box}
  body{margin:0;background:var(--bg);color:var(--ink);
       font:14px/1.5 -apple-system,BlinkMacSystemFont,"SF Pro Text","PingFang SC",sans-serif}
  header{padding:26px 30px 14px}
  h1{margin:0 0 6px;font-size:19px;font-weight:600;letter-spacing:-.01em}
  .sub{color:var(--dim);font-size:13px}
  .sub code{color:#b9b9c2;background:#22222a;padding:1px 5px;border-radius:4px}
  .grid{display:grid;grid-template-columns:1fr 1fr;gap:20px;padding:12px 30px 8px}
  .pane{background:var(--panel);border:1px solid var(--line);border-radius:12px;overflow:hidden}
  .pane h2{margin:0;padding:10px 14px;font-size:12.5px;font-weight:600;letter-spacing:.02em;
           color:var(--dim);border-bottom:1px solid var(--line);display:flex;gap:8px;align-items:center}
  .tag{font-size:11px;padding:1px 7px;border-radius:99px;font-weight:600}
  .tag.bad{background:#3a2226;color:#ff9aa2}
  .tag.good{background:#1e3326;color:#8fd6a3}
  /* 12px/18px 整数：小数行高在 Retina 上逐行累积成半像素，30 行就歪一列 */
  pre{margin:0;padding:14px 16px;
      font:12px/18px "SF Mono",ui-monospace,SFMono-Regular,Menlo,monospace;
      font-variant-ligatures:none;
      white-space:pre;overflow-x:auto;min-height:calc(30 * 18px)}
  .row{white-space:pre;height:18px}
  /* 回退字体里中日的字宽不等于 2 个 mono 字符宽，所以每个宽字符自己占 2ch 的格子 */
  .w{display:inline-block;width:2ch;text-align:center;overflow:hidden}
  .cw{display:inline-block;width:1ch}
  .ctrl{display:flex;gap:14px;align-items:center;padding:4px 30px 26px;color:var(--dim);font-size:12.5px}
  input[type=range]{width:360px;accent-color:#a5a0ff}
  .notes{padding:0 30px 28px;color:var(--dim);font-size:12.5px;max-width:1100px}
  .notes b{color:#c9c9d2;font-weight:600}
  .notes li{margin:5px 0}
</style>
<header>
  <h1>Close TUI：同一个回合，两种画法</h1>
  <div class="sub">左：1.1.10 原渲染器（框线 + <code>You:</code>/<code>AI:</code> 前缀）。
    右：本轮按 <code>openai/app-server</code> 的 <code>app-server-rs/tui</code> 重写。
    两边都是<b>真实二进制</b>在 pty 里跑出来的字节，不是手绘。</div>
</header>
<div class="grid">
  <div class="pane"><h2><span class="tag bad">before</span> 框线版</h2><pre id="a"></pre></div>
  <div class="pane"><h2><span class="tag good">after</span> App Server 风格</h2><pre id="b"></pre></div>
</div>
<div class="ctrl">
  <span>帧</span><input id="seek" type="range" min="0" value="0">
  <span id="lbl"></span>
</div>
<div class="notes">
  <b>看完左右两栏能直接读出的差别：</b>
  <ul>
    <li><b>框线不承重。</b>旧版每边各一道 border，正文只剩 58 列；中文每字占两格，
        里面的 <code>│</code> 直接被挤歪（左栏第 3、8、11 行就是被挤坏的框）。新版没有框线，
        靠 <code>▌</code> / <code>•</code> / <code>  └</code> 两列装订线区分角色。</li>
    <li><b>层级靠字重，不靠颜色。</b><code>You:</code>/<code>AI:</code> 是标签；
        App Server 用「符号 + 缩进」——<code>▌</code> 是用户，<code>•</code> 是助手与工具，
        <code>  └</code> 是工具的下挂细节。</li>
    <li><b>控制标记不出现。</b>左栏第 9 行的 <code>[DONE]</code> 是模型的控制标记，
        旧版把它当正文画了出来；新版在提交时剥掉。</li>
    <li><b>输入回显不留在屏幕上。</b>左栏第 29 行尾部残留了刚敲的那句话，
        因为终端自己回显的字符不在 ratatui 的缓冲里，下一帧不会覆盖；
        新版把光标先停到输入行，读完再整屏清一次。</li>
  </ul>
</div>
<script>
const A = __A__, B = __B__;
const seek = document.getElementById('seek');
seek.max = Math.max(A.length, B.length) - 1;
seek.value = seek.max;
function paint() {
  const i = +seek.value;
  const ra = A[Math.min(i, A.length - 1)] || [];
  const rb = B[Math.min(i, B.length - 1)] || [];
  document.getElementById('a').innerHTML = ra.map(render).join('');
  document.getElementById('b').innerHTML = rb.map(render).join('');
  document.getElementById('lbl').textContent = (i + 1) + ' / ' + (Math.max(A.length, B.length));
}
function esc(s){return s.replace(/&/g,'&amp;').replace(/</g,'&lt;');}
// East Asian Wide / Fullwidth. A CJK glyph in the fallback font is usually NOT
// exactly two monospace advances, so anything in here gets its own 2ch cell.
function isWide(ch){
  const c = ch.codePointAt(0);
  return (c >= 0x1100 && (
       c <= 0x115f || c === 0x2329 || c === 0x232a ||
      (c >= 0x2e80 && c <= 0xa4cf && c !== 0x303f) ||
      (c >= 0xac00 && c <= 0xd7a3) ||
      (c >= 0xf900 && c <= 0xfaff) ||
      (c >= 0xfe30 && c <= 0xfe6f) ||
      (c >= 0xff00 && c <= 0xff60) ||
      (c >= 0xffe0 && c <= 0xffe6) ||
      (c >= 0x1f300 && c <= 0x1f64f) ||
      (c >= 0x1f900 && c <= 0x1f9ff) ||
      (c >= 0x20000 && c <= 0x3fffd)));
}
function render(row){
  if (!row) return '<div class="row"> </div>';
  let out = '';
  for (const [t, st] of row) {
    if (!t) continue;
    let buf = '';
    for (const ch of t) {
      if (isWide(ch)) {
        if (buf) { out += '<span class="cw" style="' + st + '">' + esc(buf) + '</span>'; buf = ''; }
        out += '<span class="w" style="' + st + '">' + esc(ch) + '</span>';
      } else {
        buf += ch;
      }
    }
    if (buf) out += '<span class="cw" style="' + st + '">' + esc(buf) + '</span>';
  }
  return '<div class="row">' + (out || ' ') + '</div>';
}
seek.addEventListener('input', paint);
paint();
</script>
"""
    html = html.replace("__A__", json.dumps(before, ensure_ascii=False))
    html = html.replace("__B__", json.dumps(after, ensure_ascii=False))
    open(out, "w", encoding="utf-8").write(html)
    print(f"wrote {out} {len(html)} bytes · before {len(before)} frames · after {len(after)} frames")


if __name__ == "__main__":
    main()
