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
<title>Close TUI 1.1.10 - tokens, spinner and alignment</title>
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
  /* 12px/18px whole pixels: fractional line heights accumulate half pixels on Retina and skew a 30-row block */
  pre{margin:0;padding:14px 16px;
      font:12px/18px "SF Mono",ui-monospace,SFMono-Regular,Menlo,monospace;
      font-variant-ligatures:none;
      white-space:pre;overflow-x:auto;min-height:calc(30 * 18px)}
  .row{white-space:pre;height:18px}
  /* In fallback fonts a CJK glyph is not exactly 2 mono cells wide, so each wide character gets its own 2ch cell */
  .w{display:inline-block;width:2ch;text-align:center;overflow:hidden}
  .cw{display:inline-block;width:1ch}
  .ctrl{display:flex;gap:14px;align-items:center;padding:4px 30px 26px;color:var(--dim);font-size:12.5px}
  input[type=range]{width:360px;accent-color:#a5a0ff}
  .notes{padding:0 30px 28px;color:var(--dim);font-size:12.5px;max-width:1100px}
  .notes b{color:#c9c9d2;font-weight:600}
  .notes li{margin:5px 0}
</style>
<header>
  <h1>Close TUI: one turn, two renderings</h1>
  <div class="sub">Left: the 1.1.10 renderer (borders + <code>You:</code>/<code>AI:</code> prefixes).
    Right: rewritten this round after <code>openai/app-server</code> <code>app-server-rs/tui</code>.
    Both sides are bytes from the <b>real binary</b> running in a pty, not hand-drawn.</div>
</header>
<div class="grid">
  <div class="pane"><h2><span class="tag bad">before</span> bordered version</h2><pre id="a"></pre></div>
  <div class="pane"><h2><span class="tag good">after</span> App Server style</h2><pre id="b"></pre></div>
</div>
<div class="ctrl">
  <span>frame</span><input id="seek" type="range" min="0" value="0">
  <span id="lbl"></span>
</div>
<div class="notes">
  <b>Differences you can read directly from the two columns:</b>
  <ul>
    <li><b>Borders carry no weight.</b> The old version drew a border on each side, leaving only 58 columns for text; CJK glyphs take two cells each,
        so the inner <code>│</code> gets pushed out of alignment (rows 3, 8 and 11 in the left column are the broken box). The new version has no borders and
        uses <code>▌</code> / <code>•</code> / <code>  └</code> as a two-column gutter to tell roles apart.</li>
    <li><b>Hierarchy comes from glyph weight, not color.</b> <code>You:</code>/<code>AI:</code> are labels;
        App Server uses "symbol + indent" -- <code>▌</code> is the user, <code>•</code> is the assistant and tools,
        <code>  └</code> is a tool's detail line.</li>
    <li><b>Control markers never appear.</b> The <code>[DONE]</code> on row 9 of the left column is a model control marker that the
        old version drew as text; the new version strips it on commit.</li>
    <li><b>Typed input echo does not stay on screen.</b> Row 29 of the left column keeps the tail of the sentence just typed,
        because characters echoed by the terminal itself are not in the ratatui buffer and the next frame does not overwrite them;
        the new version parks the cursor on the input line, reads, then clears the whole screen once.</li>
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
