import json, os, sys
root = os.getcwd()
GAME = "@@GAME@@"
steps = [
 {"name":"boot","js":"return {booted: !!window.__wsBooted, ws: !!window.CloseWorkspace};","wait":100,"shot":"01-boot"},
 {"name":"open-panel","js":"await CloseWorkspace.open(); await new Promise(r=>setTimeout(r,900)); return {open: CloseWorkspace.state().open, panelW: document.getElementById('workspace').getBoundingClientRect().width, stageW: document.getElementById('stage').getBoundingClientRect().width, composerW: document.getElementById('composer').getBoundingClientRect().width};","wait":250,"shot":"02-panel-open"},
 {"name":"open-game","js":"await CloseWorkspace.openPath('@@GAME@@'); await new Promise(r=>setTimeout(r,800)); return CloseWorkspace.state().browser;","wait":400,"shot":"03-game"},
 {"name":"read-state","js":"var r = await CloseWorkspace.read({what:'state'}); return {ok:r.ok, title:r.page.title, refs:r.page.elements.length, text:r.page.text.slice(0,120)};","wait":150,"shot":"04-read"},
 {"name":"click-selector","js":"var r = await CloseWorkspace.act({action:'click', selector:'#hit', note:'click hit'}); return {ok:r.ok, label:r.target && r.target.label, text:r.page.text.slice(0,80)};","wait":500,"shot":"05-click"},
 {"name":"click-by-ref","js":"var s = await CloseWorkspace.read({what:'elements'}); var btn = s.page.elements.filter(function(e){return e.label.indexOf('#hit')>=0;})[0]; var r = await CloseWorkspace.act({action:'click', ref: btn.ref, note:'ref click'}); return {ref:btn.ref, ok:r.ok, text:r.page.text.slice(0,80)};","wait":500,"shot":"06-click-ref"},
 {"name":"type-name","js":"var r = await CloseWorkspace.act({action:'type', selector:'#name', text:'Close Agent', note:'type'}); return {ok:r.ok, focused:r.page.focused, text:r.page.text.slice(0,80)};","wait":400,"shot":"07-type"},
 {"name":"scroll","js":"var r = await CloseWorkspace.act({action:'scroll', dy:600, note:'scroll down'}); return {ok:r.ok, scroll:r.page.scroll};","wait":400,"shot":"08-scroll"},
 {"name":"drag-ball","js":"var r = await CloseWorkspace.act({action:'drag', selector:'#ball', dx:120, dy:40, note:'drag ball'}); return {ok:r.ok, did:r.did};","wait":500,"shot":"09-drag"},
 {"name":"zoom-in","js":"var r = await CloseWorkspace.act({action:'zoom', zoom:1.25}); return {ok:r.ok, zoom:r.zoom, state:CloseWorkspace.state().zoom};","wait":300,"shot":"10-zoom"},
 {"name":"zoom-reset","js":"await CloseWorkspace.act({action:'zoom', zoom:1}); return CloseWorkspace.state().zoom;"},
 {"name":"nav-back","js":"var r = await CloseWorkspace.act({action:'back'}); return {ok:r.ok, url:(r.url||'').split('/').pop()};"},
 {"name":"nav-forward","js":"var r = await CloseWorkspace.act({action:'forward'}); return {ok:r.ok};","wait":400},
 {"name":"reload","js":"var r = await CloseWorkspace.act({action:'reload'}); return {ok:r.ok, title:r.page && r.page.title};","wait":500,"shot":"11-reload"},
 {"name":"tab-files","js":"CloseWorkspace.setTab('files'); await new Promise(r=>setTimeout(r,700)); return {rows: document.querySelectorAll('#ws-files-list .ws-file-row').length, dir: CloseWorkspace.state().filesDir};","wait":250,"shot":"12-files"},
 {"name":"files-drill","js":"var row = document.querySelector('#ws-files-list .ws-file-row.dir[data-path=\"@@ROOT@@/tests\"]'); if(!row){ throw new Error('files-drill: no .ws-file-row.dir for @@ROOT@@/tests -- the files panel never listed that directory, so this step measured nothing'); } row.click(); await new Promise(r=>setTimeout(r,500)); return {rows: document.querySelectorAll('#ws-files-list .ws-file-row').length, dir: CloseWorkspace.state().filesDir};","wait":300,"shot":"13-files-drill"},
 {"name":"tab-terminal","js":"CloseWorkspace.setTab('terminal'); await CloseWorkspace.runCommand('echo hello from close && ls -1 | head -3'); return {lines: CloseWorkspace.state().terminalLines};","wait":700,"shot":"14-terminal"},
 {"name":"terminal-error","js":"await CloseWorkspace.runCommand('ls /nope/does/not/exist'); return {lines: CloseWorkspace.state().terminalLines};","wait":600,"shot":"15-terminal-err"},
 {"name":"tab-preview","js":"CloseWorkspace.setTab('preview'); await CloseWorkspace.previewFile('@@GAME@@'); await new Promise(r=>setTimeout(r,500)); return {pres: document.querySelectorAll('#ws-preview pre').length, name: (document.querySelector('#ws-preview .ws-preview-name')||{}).textContent};","wait":300,"shot":"16-preview"},
 {"name":"preview-missing","js":"await CloseWorkspace.previewFile('@@ROOT@@/nope.html'); return {empty: document.querySelectorAll('#ws-preview .ws-empty').length};","wait":300,"shot":"17-preview-missing"},
 {"name":"reopen-browser","js":"CloseWorkspace.setTab('browser'); await new Promise(r=>setTimeout(r,400)); return {tab: CloseWorkspace.state().tab, ready: CloseWorkspace.state().browser.ready};","wait":250,"shot":"18-browser-back"},
 {"name":"close-panel","js":"CloseWorkspace.close(); await new Promise(r=>setTimeout(r,900)); return {open: CloseWorkspace.state().open, hidden: document.getElementById('workspace').classList.contains('hidden'), panelW: document.getElementById('workspace').getBoundingClientRect().width, msgW: document.getElementById('message-list').getBoundingClientRect().width};","wait":250,"shot":"19-closed"},
 {"name":"reopen-restored","js":"await CloseWorkspace.open(); await new Promise(r=>setTimeout(r,800)); return {open: CloseWorkspace.state().open, url: (CloseWorkspace.state().browser.url||'').split('/').pop(), ready: CloseWorkspace.state().browser.ready};","wait":300,"shot":"20-reopened"}
]
out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(root, "tests/ui/steps_workspace.json")
os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
text = (
    json.dumps(steps, indent=1)
    .replace("@@GAME@@", root + "/tests/fixtures/game.html")
    .replace("@@ROOT@@", root)
)
open(out, "w").write(text)
print("wrote", out)
print("wrote steps:", len(steps))
