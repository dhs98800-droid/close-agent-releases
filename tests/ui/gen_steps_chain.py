"""Tool → panel → tool chain: every request must be answered inside its budget.

This is the regression that shipped in the first 1.0.107 build: the panel could
stay silent, so `workspace_open/act/read` burned their whole budget and then
failed with a bare timeout. The page now guarantees one terminal answer per
request, so each step below asserts an answer *arrived* — not merely that the
underlying action succeeded.
"""
import json, os, sys

root = os.getcwd()
gen = os.path.join(root, "tests", "fixtures", "generated")
os.makedirs(gen, exist_ok=True)

# A page that blocks its own main thread for ~2.5 s: the bridge cannot report
# ready before that, so a request with a smaller budget must still answer.
slow = os.path.join(gen, "slow.html")
if not os.path.exists(slow):
    open(slow, "w").write(
        "<!doctype html><meta charset=utf-8><title>slow</title><h1 id=slow>slow</h1>\n"
        "<script>var t=Date.now(); while(Date.now()-t<2500){} "
        "document.title='slow-done';</script>\n"
    )

SLEEP = "function(n){return new Promise(function(r){setTimeout(r,n);});}"

steps = [
 {"name": "boot",
  "js": "return {ws: !!window.CloseWorkspace, handle: typeof CloseWorkspace.handleRequest};",
  "wait": 150, "shot": "01-boot"},

 {"name": "spy-on-answers",
  "js": ("window.__ans = {}; window.__of = window.fetch; window.fetch = function(u,o){"
         "var s=String(u); if (s.indexOf('/api/workspace/result')>=0 && o && o.body){"
         "try{var b=JSON.parse(o.body); window.__ans[b.request_id]={at:Date.now(), r:b.result};}catch(e){}"
         "} return window.__of.apply(this, arguments); }; return {spy: true};"),
  "wait": 80},

 {"name": "read-with-nothing-open",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c1', request:{kind:'read', payload:{}, timeout_ms:4000}}); "
         "var s=" + SLEEP + "; for (var i=0;i<40 && !window.__ans['c1']; i++) await s(100); "
         "var a=window.__ans['c1']; if(!a) throw new Error('a read with nothing open was never answered'); "
         "if (a.at-t0>3000) throw new Error('answer took '+(a.at-t0)+'ms, over the 3s guard'); "
         "return {ms:a.at-t0, stage:a.r.stage, error:String(a.r.error).slice(0,60)};"),
  "wait": 120},

 {"name": "act-with-nothing-open",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c2', request:{kind:'act', payload:{action:'click', ref:1}, timeout_ms:4000}}); "
         "var s=" + SLEEP + "; for (var i=0;i<40 && !window.__ans['c2']; i++) await s(100); "
         "var a=window.__ans['c2']; if(!a) throw new Error('a click with nothing open was never answered'); "
         "return {ms:a.at-t0, ok:a.r.ok, stage:a.r.stage, hint:a.r.hint};"),
  "wait": 120},

 {"name": "open-missing-file",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c3', request:{kind:'open', payload:{path:'@@ROOT@@/definitely-not-here.html'}, timeout_ms:6000}}); "
         "var s=" + SLEEP + "; for (var i=0;i<60 && !window.__ans['c3']; i++) await s(100); "
         "var a=window.__ans['c3']; if(!a) throw new Error('opening a missing file was never answered'); "
         "if (a.r.ok) throw new Error('a missing file must not report success'); "
         "return {ms:a.at-t0, ok:a.r.ok, error:String(a.r.error).slice(0,60)};"),
  "wait": 120},

 {"name": "open-the-game",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c4', request:{kind:'open', payload:{path:'@@GAME@@'}, timeout_ms:12000}}); "
         "var s=" + SLEEP + "; for (var i=0;i<90 && !window.__ans['c4']; i++) await s(150); "
         "var a=window.__ans['c4']; if(!a) throw new Error('opening the game was never answered'); "
         "if (!a.r.ok) throw new Error('open failed: '+JSON.stringify(a.r).slice(0,180)); "
         "return {ms:a.at-t0, view:a.r.view, title:a.r.title};"),
  "wait": 400, "shot": "02-game-open"},

 {"name": "read-through-the-tool-path",
  "js": ("CloseWorkspace.handleRequest({request_id:'c5', request:{kind:'read', payload:{what:'elements'}, timeout_ms:12000}}); "
         "var s=" + SLEEP + "; for (var i=0;i<90 && !window.__ans['c5']; i++) await s(150); "
         "var a=window.__ans['c5']; if(!a) throw new Error('read was never answered'); "
         "if (!a.r.ok) throw new Error('read failed: '+JSON.stringify(a.r).slice(0,180)); "
         "var n=(a.r.page && a.r.page.elements || []).length; if(!n) throw new Error('read returned no elements'); "
         "return {elements:n, title:a.r.page.title};"),
  "wait": 250, "shot": "03-read"},

 {"name": "slow-page-still-answers-in-budget",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c6', request:{kind:'act', payload:{action:'navigate', url:'@@SLOW@@'}, timeout_ms:1600}}); "
         "var s=" + SLEEP + "; for (var i=0;i<50 && !window.__ans['c6']; i++) await s(100); "
         "var a=window.__ans['c6']; if(!a) throw new Error('a slow page left the request unanswered'); "
         "if (a.at-t0>4000) throw new Error('answer took '+(a.at-t0)+'ms for a 1.6s budget'); "
         "return {ms:a.at-t0, ok:a.r.ok, stage:a.r.stage};"),
  "wait": 300, "shot": "04-slow"},

 {"name": "two-requests-must-not-eat-each-other-budget",
  "js": ("var t0=Date.now(); "
         "CloseWorkspace.handleRequest({request_id:'c7', request:{kind:'open', payload:{path:'@@GAME@@'}, timeout_ms:9000}}); "
         "CloseWorkspace.handleRequest({request_id:'c8', request:{kind:'read', payload:{what:'state'}, timeout_ms:9000}}); "
         "var s=" + SLEEP + "; "
         "for (var i=0;i<100 && !(window.__ans['c7'] && window.__ans['c8']); i++) await s(100); "
         "var a7=window.__ans['c7'], a8=window.__ans['c8']; "
         "if(!a7) throw new Error('the first of two overlapping requests was never answered'); "
         "if(!a8) throw new Error('the second of two overlapping requests was never answered'); "
         "var both=[a7,a8]; for (var k=0;k<2;k++){ if(both[k].r && String(both[k].r.error||'').indexOf('out of time')>=0) "
         "  throw new Error('overlapping requests still share a budget: '+JSON.stringify(both[k].r).slice(0,140)); } "
         "if(!a7.r.ok) throw new Error('the open half of the pair failed: '+JSON.stringify(a7.r).slice(0,160)); "
         "if(!a8.r.ok) throw new Error('the read half of the pair failed: '+JSON.stringify(a8.r).slice(0,160)); "
         "return {open_ms:a7.at-t0, read_ms:a8.at-t0};"),
  "wait": 300, "shot": "05-overlap"},

 {"name": "every-request-was-answered",
  "js": ("var ids=['c1','c2','c3','c4','c5','c6','c7','c8']; var miss=[]; "
         "for (var i=0;i<ids.length;i++) if(!window.__ans[ids[i]]) miss.push(ids[i]); "
         "if (miss.length) throw new Error('unanswered requests: '+miss.join(',')); "
         "window.fetch = window.__of; return {answered: ids.length};"),
  "wait": 100},
]

out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(root, "tests/ui/steps_chain.json")
os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
text = (
    json.dumps(steps, indent=1)
    .replace("@@GAME@@", root + "/tests/fixtures/game.html")
    .replace("@@SLOW@@", slow)
    .replace("@@ROOT@@", root)
)
open(out, "w").write(text)
print("wrote", out)
print("wrote steps:", len(steps))
