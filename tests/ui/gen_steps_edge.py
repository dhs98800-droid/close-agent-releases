import json, os, sys
root = os.getcwd()
out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(root, "tests/ui/steps_edge.json")
GAME = root + "/tests/fixtures/game.html"
# A large page is generated at run time so the repo carries no personal path and
# no binary fixture: ~500 KB of nested markup with one button at the very end.
# Generated INSIDE the project tree: the workspace only serves files that live
# under its allowed roots, and $TMPDIR is not one of them.
GEN_DIR = os.path.join(root, "tests", "fixtures", "generated")
os.makedirs(GEN_DIR, exist_ok=True)
BIG = os.path.join(GEN_DIR, "big-page.html")
if not os.path.exists(BIG):
    rows = "".join('<div class="r"><span>row %d</span><button onclick="this.textContent=\'ok\'">b%d</button></div>' % (i, i) for i in range(4000))
    with open(BIG, "w") as f:
        f.write("<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Large Page</title></head><body>" + rows + "</body></html>")
    print("generated large fixture:", BIG, os.path.getsize(BIG), "bytes")
steps = [
 {"name":"boot","js":"return {booted: !!window.__wsBooted};","wait":100},

 # --- A. spring frame pacing while the panel opens -------------------------
 {"name":"spring-fps","js":"""
   function fin(x) { return (typeof x === 'number' && isFinite(x)) ? Math.round(x*10)/10 : null; }
   var frames = [];
   var raf = requestAnimationFrame(function loop(t){ frames.push(t); raf = requestAnimationFrame(loop); });
   await CloseWorkspace.open();
   await new Promise(function(r){ setTimeout(r, 750); });
   cancelAnimationFrame(raf);
   var gaps = [];
   for (var i=1;i<frames.length;i++) gaps.push(frames[i]-frames[i-1]);
   var sum = gaps.reduce(function(a,b){return a+b;},0);
   var avg = gaps.length ? sum/gaps.length : 0;
   var worst = gaps.length ? Math.max.apply(null, gaps) : 0;
   // wkcheck writes the report with JSONSerialization, which ABORTS on NaN or
   // Infinity (an uncaught ObjC exception, not a catchable error): one infinite
   // number and the whole report is never written. Every number that reaches
   // the report goes through fin().
   return {frames: frames.length, avg_ms: fin(avg), max_ms: fin(worst),
           fps: avg > 0 ? fin(1000/avg) : 0, width: fin(CloseWorkspace.state().width)};
 ""","wait":200,"shot":"a1-spring"},
 {"name":"spring-props","js":"return {panelW: document.getElementById('workspace').getBoundingClientRect().width, animating: document.getElementById('workspace').classList.contains('animating')};"},

 # --- B. open a real game, then a large 638 KB page -------------------------
 {"name":"open-game","js":"await CloseWorkspace.openPath('@@GAME@@'); await new Promise(function(r){setTimeout(r,700);}); return CloseWorkspace.state().browser;","wait":250,"shot":"b1-game"},
 {"name":"open-large","js":"await CloseWorkspace.openPath('@@BIG@@'); await new Promise(function(r){setTimeout(r,2500);}); return CloseWorkspace.state().browser;","wait":600,"shot":"b2-large"},
 {"name":"large-interactive","js":"var r = await CloseWorkspace.read({what:'state'}); return {ok:r.ok, title:r.page.title, refs:r.page.elements.length, errors:r.page.errors.length};"},

 # --- C. no duplicate iframe initialisation --------------------------------
 {"name":"frame-identity","js":"""
   window.__frames = window.__frames || [];
   var f = document.getElementById('ws-frame');
   return {same_node: window.__f0 ? (window.__f0 === f) : true, src: (f.getAttribute('src')||'').slice(-24), loads: window.__loads || 0};
 """},
 {"name":"count-loads","js":"window.__loads = 0; document.getElementById('ws-frame').addEventListener('load', function(){ window.__loads++; }); window.__f0 = document.getElementById('ws-frame'); CloseWorkspace.setTab('files'); CloseWorkspace.setTab('browser'); CloseWorkspace.setTab('preview'); CloseWorkspace.setTab('browser'); await new Promise(function(r){setTimeout(r,500);}); return {loads_after_tab_switching: window.__loads, same_node: window.__f0 === document.getElementById('ws-frame')};","wait":200},

 # --- D. back / forward through two pages ----------------------------------
 {"name":"two-pages","js":"await CloseWorkspace.openPath('@@GAME@@'); await new Promise(function(r){setTimeout(r,500);}); await CloseWorkspace.openPath('@@GAME@@?x=2'); await new Promise(function(r){setTimeout(r,500);}); return {history: CloseWorkspace.state().browser.history, hi: CloseWorkspace.state().browser.hi};","wait":300},
 {"name":"back-ok","js":"var r = await CloseWorkspace.act({action:'back'}); await new Promise(function(r2){setTimeout(r2,400);}); return {ok:r.ok, url:(CloseWorkspace.state().browser.url||'').slice(-8)};","wait":300,"shot":"d1-back"},
 {"name":"forward-ok","js":"var r = await CloseWorkspace.act({action:'forward'}); await new Promise(function(r2){setTimeout(r2,400);}); return {ok:r.ok, url:(CloseWorkspace.state().browser.url||'').slice(-8)};","wait":300},

 # --- E. chat keeps working while the panel is open ------------------------
 {"name":"chat-while-open","js":"""
   var ta = document.getElementById('task-input');
   ta.focus(); ta.value = 'half typed message';
   ta.dispatchEvent(new Event('input', {bubbles:true}));
   document.getElementById('send-btn').focus();
   await CloseWorkspace.open();
   await new Promise(function(r){setTimeout(r,400);});
   return {value: document.getElementById('task-input').value,
           panelOpen: CloseWorkspace.state().open,
           focused: (document.activeElement && document.activeElement.id) || '',
           caretStolen: document.activeElement && document.activeElement.className.indexOf('ws-tab') >= 0};
 ""","wait":200,"shot":"e1-chat-open"},
 {"name":"chat-cleanup","js":"document.getElementById('task-input').value=''; return true;"},

 # --- F. rapid toggle ------------------------------------------------------
 {"name":"rapid-toggle","js":"""
   for (var i=0;i<8;i++) { if (i%2===0) CloseWorkspace.close(); else CloseWorkspace.open(); }
   await new Promise(function(r){setTimeout(r,1200);});
   var p = document.getElementById('workspace');
   return {open: CloseWorkspace.state().open, width: Math.round(p.getBoundingClientRect().width),
           animating: p.classList.contains('animating'), hidden: p.classList.contains('hidden'),
           spring: CloseWorkspace.state().springRunning};
 ""","wait":400,"shot":"f1-rapid"},
 {"name":"rapid-settle","js":"await CloseWorkspace.open(); await new Promise(function(r){setTimeout(r,900);}); return {open: CloseWorkspace.state().open, width: Math.round(document.getElementById('workspace').getBoundingClientRect().width), animating: document.getElementById('workspace').classList.contains('animating')};","wait":200,"shot":"f2-settled"},

 # --- G. drag the divider ------------------------------------------------
 {"name":"resize-grip","js":"""
   var g = document.getElementById('ws-grip');
   var r = g.getBoundingClientRect();
   function pd(type, x) { g.dispatchEvent(new PointerEvent(type, {bubbles:true, clientX:x, clientY:r.top+40, pointerId:1, isPrimary:true, buttons: type==='pointerup'?0:1})); }
   pd('pointerdown', r.left+3);
   window.dispatchEvent(new PointerEvent('pointermove', {bubbles:true, clientX: r.left-180, clientY:r.top+40, pointerId:1, isPrimary:true}));
   window.dispatchEvent(new PointerEvent('pointerup', {bubbles:true, clientX: r.left-180, clientY:r.top+40, pointerId:1, isPrimary:true}));
   await new Promise(function(res){setTimeout(res,700);});
   return {width: Math.round(document.getElementById('workspace').getBoundingClientRect().width), saved: CloseWorkspace.state().width};
 ""","wait":300,"shot":"g1-resized"},

 # --- G2. remote page through the proxy (real network) --------------------
 {"name":"remote-example","js":"var r = await CloseWorkspace.openUrl('https://example.com/'); await new Promise(function(x){setTimeout(x,2500);}); var st = await CloseWorkspace.read({what:'state'}).catch(function(e){return {ok:false,error:e.message};}); return {nav: r && r.ok, ready: CloseWorkspace.state().browser.ready, ok: st.ok, title: st.page && st.page.title, text: (st.page && st.page.text || '').slice(0,60), error: st.error||''};","wait":800,"shot":"h2-remote"},
 {"name":"remote-link","js":"var st = await CloseWorkspace.read({what:'elements'}); var a = (st.page.elements||[]).filter(function(e){return e.tag==='a';})[0]; if (!a) return {no_link:true}; var r = await CloseWorkspace.act({action:'click', ref:a.ref, note:'follow link'}); await new Promise(function(x){setTimeout(x,1500);}); return {ok:r.ok, navigated_to: r.navigated_to||'', now: (CloseWorkspace.state().browser.url||'').slice(0,40)};","wait":600,"shot":"h3-remote-link"},

 # --- H. address bar ------------------------------------------------------
 {"name":"addr-remote-fail","js":"await CloseWorkspace.openUrl('https://127.0.0.1:1/'); await new Promise(function(r){setTimeout(r,1200);}); return {ready: CloseWorkspace.state().browser.ready, url: (CloseWorkspace.state().browser.url||'').slice(0,30)};","wait":400,"shot":"h1-remote-fail"},

 # --- I. terminal stop -----------------------------------------------------
 {"name":"terminal-long","js":"CloseWorkspace.setTab('terminal'); var p = CloseWorkspace.runCommand('sleep 5; echo never'); await new Promise(function(r){setTimeout(r,600);}); return {stopping: !document.getElementById('ws-term-stop').classList.contains('hidden')};","wait":300,"shot":"i1-term-running"},
 {"name":"terminal-bad-cwd","js":"var old = CloseWorkspace.state().filesDir; await CloseWorkspace.runCommand('echo x'); await new Promise(function(r){setTimeout(r,400);}); await CloseWorkspace.openPath('/tmp'); CloseWorkspace.setTab('terminal'); var r = await CloseWorkspace.runCommand('pwd'); return {text: document.getElementById('ws-term').innerText.slice(-120)};","wait":400,"shot":"i3-term-badcwd"},
 {"name":"terminal-kill","js":"document.getElementById('ws-term-stop').click(); await new Promise(function(r){setTimeout(r,900);}); return {text: document.getElementById('ws-term').innerText.slice(-120)};","wait":300,"shot":"i2-term-killed"},

 # --- J. AI request path (frontend half) ---------------------------------
 {"name":"ai-open-request","js":"""
   window.__captured = [];
   var of = window.fetch;
   window.fetch = function(u, o) {
     var s = String(u);
     if (s.indexOf('/api/workspace/result') >= 0 && o && o.body) window.__captured.push(o.body);
     return of.apply(this, arguments);
   };
   await CloseWorkspace.handleRequest({request_id:'unit-open', request:{kind:'open', payload:{path:'@@GAME@@'}}});
   await CloseWorkspace.handleRequest({request_id:'unit-act', request:{kind:'act', payload:{action:'click', selector:'#hit', note:'ai click'}}});
   await CloseWorkspace.handleRequest({request_id:'unit-read', request:{kind:'read', payload:{what:'state'}}});
   await CloseWorkspace.handleRequest({request_id:'unit-bad', request:{kind:'act', payload:{action:'click', selector:'#nope'}}});
   await new Promise(function(r){setTimeout(r,300);});
   var parsed = window.__captured.map(function(b){ try { return JSON.parse(b); } catch(e) { return {err:String(e)}; } });
   return parsed.map(function(p){ return {id:p.request_id, ok:p.result && p.result.ok, error:(p.result&&p.result.error||'').slice(0,60)}; });
 ""","wait":600,"shot":"j1-ai-act"},

 # --- K. restart restore (page reload) ------------------------------------
 {"name":"persist-then-reload","js":"await CloseWorkspace.openPath('@@GAME@@'); await new Promise(function(r){setTimeout(r,600);}); localStorage.getItem('close.workspace.v1').slice(0,60); location.reload(); return 'reloading';","wait":3500,"shot":"k1-after-reload"},
 {"name":"after-reload","js":"var s = CloseWorkspace.state(); return {open: s.open, tab: s.tab, url: (s.browser.url||'').split('/').pop(), ready: s.browser.ready, width: Math.round(document.getElementById('workspace').getBoundingClientRect().width)};","wait":400,"shot":"k2-restored"}
]
# Public-network steps are opt-in: the acceptance run has to be reproducible on a
# machine with no internet. Without CLOSE_EDGE_ALLOW_NET=1 they still appear in
# the report, as an explicit skip row that says why -- never as a silent pass.
ALLOW_NET = os.environ.get("CLOSE_EDGE_ALLOW_NET", "") == "1"
NET_OFF_REASON = "public network steps are off: set CLOSE_EDGE_ALLOW_NET=1 to run them"
NET_STEPS = {"remote-example", "remote-link"}
if not ALLOW_NET:
    gated = []
    for _s in steps:
        if _s["name"] in NET_STEPS:
            print("skipping %s: %s" % (_s["name"], NET_OFF_REASON), file=sys.stderr)
            gated.append({"name": _s["name"],
                          "js": "return {skipped: true, reason: %s};" % json.dumps(NET_OFF_REASON),
                          "wait": 0})
        else:
            gated.append(_s)
    steps = gated

os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
text = json.dumps(steps, indent=1).replace("@@GAME@@", GAME).replace("@@BIG@@", BIG)
open(out, "w").write(text)
print("wrote", out)
print("edge steps", len(steps))
