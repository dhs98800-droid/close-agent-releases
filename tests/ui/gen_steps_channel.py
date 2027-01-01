"""The panel's request channel, driven in the real WebKit page (v1.0.109-B).

`gen_steps.py` exercises what the panel can *do* (open, click, type, preview).
`gen_steps_chain.py` exercises the panel's executor by calling `handleRequest()`
directly — which is precisely the blind spot that let 1.0.108 ship a channel that
never delivered anything.

These steps close that gap from the only side a browser can: the page itself
talks to the real server, claims work, and proves the call is held open instead
of being answered by a timer.
"""
import os
import sys

root = os.getcwd()
out = sys.argv[1] if len(sys.argv) > 1 else "/tmp/steps-channel.json"

steps = [
    {
        "name": "boot-channel",
        "js": "return {wake: typeof CloseWorkspace.wake, pid: CloseWorkspace.panelId(), tab: CloseWorkspace.state().tab};",
        "wait": 250,
        "shot": "01-boot",
    },
    {
        "name": "hello",
        "js": ("var r = await fetch('/api/workspace/hello').then(function(x){return x.json();}); "
               "if (!r.ok) throw new Error('hello failed: '+JSON.stringify(r)); "
               "if (!r.port) throw new Error('no content port'); "
               "return {ok:r.ok, port:r.port};"),
        "wait": 80,
    },
    {
        "name": "claim-is-recorded",
        "js": ("var r = await fetch('/api/workspace/desired?claim=probe-1&wait_ms=0')"
               ".then(function(x){return x.json();}); "
               "if (!r.ok) throw new Error('desired failed: '+JSON.stringify(r).slice(0,160)); "
               "if (r.claimed_by !== 'probe-1') throw new Error('claim not recorded: '+JSON.stringify(r).slice(0,160)); "
               "if (!Array.isArray(r.pending)) throw new Error('no pending list'); "
               "return {ok:true, pending:r.pending.length, alive:r.panel_alive};"),
        "wait": 80,
    },
    {
        "name": "the-call-is-held-open",
        "js": ("var t0 = Date.now(); "
               "var r = await fetch('/api/workspace/desired?claim=probe-2&wait_ms=800')"
               ".then(function(x){return x.json();}); "
               "var dt = Date.now() - t0; "
               "if (!r.ok) throw new Error('held call failed'); "
               "if (dt < 600) throw new Error('the server answered immediately instead of holding: '+dt+'ms'); "
               "return {ms:dt, pending:r.pending.length};"),
        "wait": 100,
        "shot": "02-held",
    },
    {
        "name": "the-page-owns-its-own-claim",
        "js": ("var pid = CloseWorkspace.panelId(); "
               "var r = await fetch('/api/workspace/desired?claim='+encodeURIComponent(pid)+'&wait_ms=0')"
               ".then(function(x){return x.json();}); "
               "if (!r.ok) throw new Error('the page cannot claim'); "
               "if (r.claimed_by !== pid) throw new Error('claim id mismatch: '+JSON.stringify(r).slice(0,160)); "
               "return {ok:true, pid:pid};"),
        "wait": 100,
    },
    {
        "name": "protocol-handshake",
        "js": ("var r = await fetch('/api/workspace/hello').then(function(x){return x.json();}); "
               "if (r.protocol !== 2) throw new Error('protocol version is '+r.protocol); "
               "if (!Array.isArray(r.capabilities) || r.capabilities.indexOf('items') < 0) "
               "  throw new Error('items capability missing: '+JSON.stringify(r.capabilities)); "
               "return {protocol:r.protocol, caps:r.capabilities.join(',')};"),
        "wait": 80,
    },
    {
        "name": "stream-is-an-item-log",
        "js": ("var r = await fetch('/api/workspace/stream?since=0&wait_ms=0')"
               ".then(function(x){return x.json();}); "
               "if (!r.ok) throw new Error('stream failed: '+JSON.stringify(r).slice(0,160)); "
               "if (!Array.isArray(r.items)) throw new Error('no items array'); "
               "if (typeof r.cursor !== 'number') throw new Error('no cursor'); "
               "if (typeof r.truncated !== 'boolean') throw new Error('no truncated flag'); "
               "if (typeof r.desired_seq !== 'number') throw new Error('desired slot not on this channel'); "
               "return {items:r.items.length, cursor:r.cursor, truncated:r.truncated};"),
        "wait": 100,
    },
    {
        "name": "the-renderer-advances-its-cursor",
        "js": ("var before = CloseWorkspace.state(); "
               "var r = await fetch('/api/workspace/stream?since='+before.cursor+'&wait_ms=0')"
               ".then(function(x){return x.json();}); "
               "if (!r.ok) throw new Error('resume failed'); "
               "if (r.cursor < before.cursor) throw new Error('cursor went backwards'); "
               "if (before.protocol !== 2) throw new Error('page did not negotiate protocol 2: '+before.protocol); "
               "return {before:before.cursor, after:r.cursor, protocol:before.protocol, pid:before.panelId};"),
        "wait": 100,
        "shot": "04-cursor",
    },
    {
        # The desktop shell injects an absolute API base, and the panel used to
        # prefix it a second time (`http://h:p` + `http://h:p/api/...`), which
        # WebKit rejects outright — every workspace request died before leaving
        # the page. In a plain browser the base is empty, so the harness never
        # saw it. This step recreates the desktop condition on purpose.
        "name": "absolute-api-base-is-not-double-prefixed",
        "js": ("var saved = window.apiUrl; "
               "window.apiUrl = function (p) { return 'http://127.0.0.1:' + location.port + p; }; "
               "try { "
               "  var r = await CloseWorkspace.loadDir('.'); "
               "  if (!r || r.ok === false) throw new Error('request did not reach the server: ' + JSON.stringify(r).slice(0,160)); "
               "  return {ok:true, path:r.path}; "
               "} finally { window.apiUrl = saved; }"),
        "wait": 150,
        "shot": "05-api-base",
    },
    {
        # v1.0.109: an inline reference to a produced file must become a real
        # activator with NO href left behind (an unknown scheme in a live href
        # is a navigation attempt, and `javascript:` in the path would be one).
        "name": "inline-file-link-is-rewritten",
        "js": ("var html = sanitizeHtml('<a href=\"close://open?path=/tmp/demo.html\">demo</a>'); "
               "if (html.indexOf('data-close-path=\"/tmp/demo.html\"') < 0) throw new Error('not rewritten: '+html); "
               "if (html.indexOf('href=') >= 0) throw new Error('href survived: '+html); "
               "return {html: html.slice(0,120)};"),
        "wait": 60,
    },
    {
        "name": "hostile-links-are-refused",
        "js": ("var a = sanitizeHtml('<a href=\"javascript:alert(1)\">x</a>'); "
               "var b = sanitizeHtml('<a href=\"close://open?path=javascript:alert(1)\">y</a>'); "
               "var c = sanitizeHtml('<a href=\"close://open?path=/etc/../etc/passwd\">z</a>'); "
               "if (a.indexOf('href') >= 0) throw new Error('javascript href survived: '+a); "
               "if (b.indexOf('data-close-path') >= 0) throw new Error('scheme smuggled through the path: '+b); "
               "if (c.indexOf('data-close-path') >= 0) throw new Error('traversal accepted: '+c); "
               "return {ok:true};"),
        "wait": 60,
    },
    {
        # v1.0.109: reasoning is readable while it streams, then closes itself.
        # NOTE: the empty-session transcript is display:none, so a bubble's
        # offsetHeight is 0 here — this step checks state, and the NEXT step
        # checks the spring maths on a synthetic box.
        "name": "reasoning-opens-then-closes",
        "js": ("handleReflection({text: ('Reasoning passage test. ').repeat(40)}); "
               "var all = document.querySelectorAll('.ref-think'); "
               "var el = all.length ? all[all.length - 1] : null; "
               "if (!el) throw new Error('no reasoning block'); "
               "if (el.dataset.expanded !== '1') throw new Error('reasoning is not open by default'); "
               "collapseThinkingLine(); "
               "if (el.style.height === '') throw new Error('the collapse did not take ownership of height'); "
               "await new Promise(function(r){setTimeout(r, 450);}); "
               "if (el.dataset.collapsed !== '1') throw new Error('did not collapse'); "
               "if (!/Thought|Thinking/.test(el.textContent)) throw new Error('label missing: '+el.textContent.slice(0,24)); "
               "if (el.style.height !== '') throw new Error('inline height not cleaned up'); "
               "if (el.classList.contains('collapsing')) throw new Error('still collapsing'); "
               "return {label: el.textContent.slice(0, 22), cls: el.className};"),
        "wait": 200,
        "shot": "06-reasoning",
    },
    {
        # The spring itself: it must move through intermediate heights and settle
        # on the target, which is what the "rebound curve" means in practice.
        "name": "the-spring-animates-and-settles",
        "js": ("var d = document.createElement('div'); "
               "d.style.cssText = 'height:200px;overflow:hidden;position:absolute;left:-9999px;width:200px'; "
               "document.body.appendChild(d); "
               "var samples = []; "
               "springCollapseHeight(d, 200, 22, function () { samples.push('done'); }); "
               "await new Promise(function(r){setTimeout(r, 50);}); "
               "samples.push(parseFloat(d.style.height)); "
               "await new Promise(function(r){setTimeout(r, 450);}); "
               "samples.push(parseFloat(d.style.height)); "
               "d.remove(); "
               "var mid = samples[0], end = samples[1]; "
               "if (!(mid > 22 && mid < 200)) throw new Error('no intermediate frame: '+mid); "
               "if (Math.abs(end - 22) > 1.5) throw new Error('did not settle at the target: '+end); "
               "return {mid: mid, end: end};"),
        "wait": 120,
    },
    {
        # v1.0.111: the produced-files card used to grow without a ceiling — a
        # turn that wrote dozens of files ended in a wall of rows at the bottom
        # of the transcript. It must now cap and scroll.
        "name": "the-produced-files-card-is-capped",
        "js": ("for (var i = 0; i < 30; i++) CloseWorkspace.noteDelivered('/Users/me/out/file-' + i + '.md', 'created', 1024); "
               "CloseWorkspace.flushDeliverables(); "
               "var card = document.querySelector('.deliver-card'); "
               "if (!card) throw new Error('no produced-files card'); "
               "var rows = card.querySelectorAll('.deliver-item').length; "
               "if (rows !== 30) throw new Error('expected 30 rows, got ' + rows); "
               # The transcript is display:none in an empty session, so measure
               # the RULE on a visible copy instead of a 0-height hidden node.
               "var g = document.createElement('div'); g.className = 'deliver-grid'; "
               "for (var j = 0; j < 30; j++) { var d = document.createElement('div'); d.className = 'deliver-item'; d.textContent = 'file-' + j; g.appendChild(d); } "
               "document.body.appendChild(g); "
               "var h = g.clientHeight, sh = g.scrollHeight; "
               "g.remove(); "
               "if (h > 180) throw new Error('card grew past its ceiling: ' + h); "
               "if (sh <= h) throw new Error('card is not scrollable: ' + sh + ' vs ' + h); "
               "return {rows: rows, h: h, scroll: sh};"),
        "wait": 120,
        "shot": "07-deliver",
    },
    {
        # v1.0.111: closing used to flash because `.ws-inner` kept a 320px floor
        # while the panel sprang to 0. The leaving state must drop that floor.
        "name": "closing-drops-the-inner-width-floor",
        "js": ("var p = document.getElementById('workspace'); "
               "p.classList.add('leaving'); "
               "var mw = getComputedStyle(p.querySelector('.ws-inner')).minWidth; "
               "p.classList.remove('leaving'); "
               "if (mw !== '0px') throw new Error('inner still keeps a width floor while leaving: ' + mw); "
               "return {minWidth: mw};"),
        "wait": 60,
    },
    {
        # v1.0.112: code blocks get a language chip + copy button, GitHub-style
        # callouts are styled, GFM task lists are marked.
        "name": "markdown-gets-a-toolbar-and-callouts",
        "js": ("var d = document.createElement('div'); d.className = 'md-body'; "
               "d.innerHTML = renderMarkdown('```js\\nconst a = 1;\\n```\\n\\n> [!NOTE]\\n> hello\\n\\n- [ ] todo\\n- [x] done\\n'); "
               "document.body.appendChild(d); "
               "highlightBlocks(d); enhanceMarkdown(d); "
               "var lang = (d.querySelector('.code-block .code-lang') || {}).textContent; "
               "var copy = !!d.querySelector('.code-copy'); "
               "var callout = !!d.querySelector('blockquote.callout-note'); "
               "var label = (d.querySelector('.callout-label') || {}).textContent; "
               "var tasks = d.querySelectorAll('li.task-item').length; "
               "d.remove(); "
               "if (lang !== 'js') throw new Error('no language chip: ' + lang); "
               "if (!copy) throw new Error('no copy button'); "
               "if (!callout) throw new Error('callout not styled'); "
               "if (label !== 'NOTE') throw new Error('callout label: ' + label); "
               "if (tasks !== 2) throw new Error('task items: ' + tasks); "
               "return {lang: lang, copy: copy, callout: label, tasks: tasks};"),
        "wait": 150,
        "shot": "08-markdown",
    },
    {
        "name": "preview-still-works",
        "js": ("CloseWorkspace.setTab('preview'); "
               "await CloseWorkspace.previewFile('@@GAME@@'); "
               "await new Promise(function(r){setTimeout(r,300);}); "
               "var n = document.querySelectorAll('#ws-preview pre, #ws-preview .ws-preview-name').length; "
               "if (!n) throw new Error('preview rendered nothing'); "
               "return {nodes:n};"),
        "wait": 200,
        "shot": "03-preview",
    },
]

import json
# Same substitution `gen_steps.py` does: the archive must stay free of personal
# paths, so fixtures are referenced by placeholder and resolved at run time.
raw = json.dumps(steps, ensure_ascii=False, indent=1)
raw = raw.replace("@@GAME@@", root + "/tests/fixtures/game.html")
raw = raw.replace("@@ROOT@@", root)
open(out, "w").write(raw)
print("wrote", out)
