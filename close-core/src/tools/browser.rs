//! `browser` — drive a real headless browser (Edge/Chrome) via Chrome DevTools
//! Protocol (CDP). Gives the model actual rendered-page access: navigate, run
//! JS, click, scroll, and screenshot. A screenshot is written next to the other
//! screenshots in the app data directory and returned as a path; the renderer
//! loads it over `/api/asset` and the vision bridge attaches it to the model.

use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

pub struct BrowserTool;

impl Tool for BrowserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "browser".into(),
            description: "Drive a real headless browser; snapshot() returns refs (e12@s3) for \
                click/type, valid only for that snapshot; wait_for/console/network inspect the live \
                page. Actions: navigate(url), eval(js), click(selector|ref), type(ref,text), \
                scroll(dy), screenshot(), state(), snapshot(), wait_for (selector|text|url|\
                network_idle), console(), network(). A ref from an older snapshot is REFUSED with a \
                readable error, never silently re-pointed at another element; console/network \
                return captured page errors and request/response records (404s included)."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["action"],
                serde_json::json!({
                    "action": { "type": "string", "enum": ["navigate", "eval", "click", "type", "scroll", "screenshot", "state", "snapshot", "wait_for", "console", "network", "close"], "description": "Browser action" },
                    "url": { "type": "string", "description": "navigate URL, or wait_for url pattern" },
                    "expression": { "type": "string", "description": "JS expression for eval (returns JSON)" },
                    "selector": { "type": "string", "description": "CSS selector (click / wait_for)" },
                    "ref": { "type": "string", "description": "Snapshot ref for click/type (e.g. e12@s3)" },
                    "text": { "type": "string", "description": "Text to type, or text to wait for" },
                    "dy": { "type": "integer", "description": "Scroll delta pixels (negative = up)" },
                    // T-P2-60: the truncation hint told the caller to "raise limit"
                    // while the schema had no such parameter, so the instruction was
                    // impossible to follow.
                    "limit": { "type": "integer", "description": "Max rows for snapshot / console / network (1-300, default 300 for snapshot and the tool defaults elsewhere). 300 is the hard ceiling: past it the answer is capped no matter what you pass." },
                    "close": { "type": "boolean", "description": "Close the browser when done" }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        run_browser(&args)
    }
}

/// One browser kept alive across tool calls.
///
/// v1.0.100: every call used to launch its own browser and close it on return,
/// so `navigate` followed by `eval` ran against a blank page — the model could
/// never interact with a page it had just opened, which is the whole point of
/// this tool.  The session now persists until an explicit `close: true`, an
/// idle timeout, or process exit.
static SESSION: std::sync::OnceLock<std::sync::Mutex<Option<BrowserSession>>> =
    std::sync::OnceLock::new();

/// v3.0.6 tool audit (T-P1-26): ONE browser call at a time.
///
/// The session is a single browser with a single page. Two concurrent calls used
/// to race: the loser found the slot empty, LAUNCHED A SECOND browser, and its
/// `put_session` then closed the winner's session on the way out. A read-only
/// follow-up could therefore land on a fresh about:blank page (or on nothing at
/// all), and the answer described a page the model had never opened. Serialising
/// costs a wait; racing costs the page.
static CALL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Navigation / network primitives refused inside `eval` (T-P1-25).
///
/// This is a screen over the expression TEXT, not a JavaScript sandbox: a
/// deliberately obfuscated expression can still reach the network. What it does
/// guarantee is that the ordinary, obvious route (`eval: "location.href = ..."`
/// or `fetch(...)`) is refused with a pointer to the action that is screened —
/// a model cannot accidentally walk around the egress gate.
/// Matched against the expression with every whitespace removed, so
/// `location.href  =  "..."` is caught as well as the tight spelling. Reads are
/// deliberately NOT on this list: `location.href` is how the tool itself reports
/// the current page.
const EVAL_BLOCKED: &[(&str, &str)] = &[
    ("location.href=", "location.href = ..."),
    ("location=", "location = ..."),
    ("location.assign", "location.assign"),
    ("location.replace", "location.replace"),
    ("document.location", "document.location"),
    ("window.open", "window.open"),
    ("fetch(", "fetch()"),
    ("xmlhttprequest", "XMLHttpRequest"),
    ("websocket", "WebSocket"),
    ("eventsource", "EventSource"),
    ("sendbeacon", "navigator.sendBeacon"),
    ("import(", "import()"),
    ("document.cookie", "document.cookie"),
    ("newfunction", "new Function"),
    ("eval(", "eval()"),
    ("postmessage", "postMessage"),
];

/// The blocked primitive in `expr`, if it contains one.
fn eval_refusal(expr: &str) -> Option<&'static str> {
    let compact: String = expr
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    EVAL_BLOCKED
        .iter()
        .find(|(needle, _)| compact.contains(needle))
        .map(|(_, label)| *label)
}

/// Recycle an idle browser so a forgotten session cannot hold a Chrome process
/// (and its private profile) alive forever.
const IDLE_RECYCLE: std::time::Duration = std::time::Duration::from_secs(600);

/// Bounds that keep one tool result from swallowing the context window. They are
/// caps, not page-specific magic: every caller can lower them with `limit`.
const MAX_SNAPSHOT_NODES: usize = 300;
const MAX_CONSOLE_ENTRIES: usize = 500;
const MAX_NETWORK_ENTRIES: usize = 500;
const DEFAULT_CONSOLE_LIMIT: usize = 100;
const DEFAULT_NETWORK_LIMIT: usize = 60;
const DEFAULT_WAIT_MS: u64 = 10_000;
const MAX_WAIT_MS: u64 = 60_000;
const WAIT_POLL_MS: u64 = 100;

fn session_slot() -> &'static std::sync::Mutex<Option<BrowserSession>> {
    SESSION.get_or_init(|| std::sync::Mutex::new(None))
}

/// Take the live session, relaunching if it died or idled out.
fn take_session() -> anyhow::Result<BrowserSession> {
    let mut slot = session_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = slot.as_mut() {
        let idle = s.last_used.elapsed();
        if s.is_alive() && idle < IDLE_RECYCLE {
            if let Some(mut s) = slot.take() {
                s.touch();
                return Ok(s);
            }
        }
        // Dead or stale — drop it (close() is best-effort).
        if let Some(mut s) = slot.take() {
            s.close();
        }
    }
    let mut s = BrowserSession::launch()?;
    s.touch();
    Ok(s)
}

/// Put a still-open session back for the next call.
fn put_session(s: BrowserSession) {
    let mut slot = session_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut old) = slot.take() {
        old.close();
    }
    *slot = Some(s);
}

fn run_browser(args: &ToolArgs) -> anyhow::Result<ToolOutput> {
    // T-P1-26: held for the WHOLE call (session in, page driven, session out),
    // so a second call waits instead of launching a rival browser.
    let _serialised = CALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    if action.is_empty() {
        return Err(anyhow::anyhow!("browser: missing 'action'"));
    }
    // `close` may be given on any action; default is to KEEP the session.
    let close = args.get("close").and_then(|v| v.as_bool()).unwrap_or(false);
    if action == "close" || close && args.get("action").and_then(|v| v.as_str()) == Some("close") {
        if let Some(mut s) = session_slot().lock().unwrap_or_else(|e| e.into_inner()).take() {
            s.close();
        }
        return Ok("browser closed".to_string());
    }
    let mut session = take_session()?;
    let result = run_action(&mut session, action, args);
    // A bad argument must not reap the browser: the model can correct it on the
    // next call. Only an explicit close does (or a successful call with close).
    if close {
        session.close();
    } else {
        put_session(session);
    }
    Ok(result?.trim_end().to_string())
}

fn run_action(session: &mut BrowserSession, action: &str, args: &ToolArgs) -> anyhow::Result<String> {
    match action {
        "navigate" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if url.is_empty() {
                return Err(anyhow::anyhow!("browser: navigate requires 'url'"));
            }
            // v3.0 R13-A: the page the model asks this browser to open is egress
            // for the process even though Chrome performs the fetch: the URL is
            // screened here (http/https, no metadata, no private literal, allow
            // list in strict), so the model cannot reach the intranet by asking
            // the browser instead of fetch_page.
            crate::net::check("tool:browser", url)?;
            session.navigate(url)?;
            // Small settle so canvas/DOM paint.
            std::thread::sleep(std::time::Duration::from_millis(400));
            let mut s = session.eval_json("({title: document.title, url: location.href, text: document.body ? document.body.innerText.slice(0, 2000) : ''})")?;
            s = format!("navigated to {url}\n{s}");
            Ok(s)
        }
        "eval" => {
            let expr = args.get("expression").and_then(|v| v.as_str()).unwrap_or("");
            if expr.is_empty() {
                return Err(anyhow::anyhow!("browser: eval requires 'expression'"));
            }
            // v3.0.6 tool audit (T-P1-25): `navigate` screens its URL through
            // `net::check`, but `eval` could run `location.href = ...` or
            // `fetch(...)` in the page and reach the same address without the
            // gate ever running — the screen was one action deep. JavaScript
            // cannot be confined from here (this is a screen, not a sandbox), so
            // the navigation/network primitives are refused BY NAME with the
            // action that does go through the gate.
            if let Some(blocked) = eval_refusal(expr) {
                return Err(anyhow::anyhow!(
                    "browser: `{blocked}` is not allowed inside eval — it navigates or sends a request from the page, which would bypass the egress check that `navigate` applies. Use action=\"navigate\" (screened, same gate as fetch_page), action=\"click\" on a link, or eval a READ-only expression (document.body.innerText, querySelectorAll, getAttribute, ...)."
                ));
            }
            session.eval_json(expr)
        }
        "click" => {
            let ref_id = args.get("ref").and_then(|v| v.as_str()).unwrap_or("").trim();
            if !ref_id.is_empty() {
                return session.click_ref(ref_id);
            }
            let sel = args.get("selector").and_then(|v| v.as_str()).unwrap_or("");
            if sel.is_empty() {
                return Err(anyhow::anyhow!(
                    "browser: click requires 'ref' (from snapshot) or 'selector'"
                ));
            }
            let expr = format!(
                "(()=>{{const el=document.querySelector({sel:?}); if(!el) return {{ok:false,error:'selector not found'}}; el.scrollIntoView({{block:'center'}}); const r=el.getBoundingClientRect(); el.dispatchEvent(new MouseEvent('click',{{bubbles:true,cancelable:true,clientX:r.left+r.width/2,clientY:r.top+r.height/2}})); return {{ok:true,text:el.innerText?el.innerText.slice(0,200):''}};}})()",
                sel = sel
            );
            session.eval_json(&expr)
        }
        "type" => {
            let ref_id = args.get("ref").and_then(|v| v.as_str()).unwrap_or("").trim();
            if ref_id.is_empty() {
                return Err(anyhow::anyhow!("browser: type requires 'ref' (from snapshot)"));
            }
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            if text.is_empty() {
                return Err(anyhow::anyhow!("browser: type requires 'text'"));
            }
            session.type_ref(ref_id, text)
        }
        "scroll" => {
            let dy = args.get("dy").and_then(|v| v.as_i64()).unwrap_or(0);
            let expr = format!(
                "(()=>{{window.scrollBy(0,{dy}); return {{scrolled:true, y:window.scrollY}};}})()",
                dy = dy
            );
            session.eval_json(&expr)
        }
        "screenshot" => session.screenshot(),
        "state" => {
            let expr = "(()=>{const c=document.querySelector('canvas');let cv=null;if(c){try{cv={w:c.width,h:c.height};}catch(e){}}return {title:document.title,url:location.href,y:window.scrollY,canvas:cv,buttons:Array.from(document.querySelectorAll('button')).map(b=>b.innerText).slice(0,30),text:document.body?document.body.innerText.slice(0,1500):''};})()";
            let mut s = session.eval_json(expr)?;
            // Always attach a fresh screenshot so the user sees the real page.
            if let Ok(shot) = session.screenshot() {
                s = format!("{s}\n{shot}");
            }
            Ok(s)
        }
        "snapshot" => session.snapshot(args),
        "wait_for" => {
            let mode = args.get("mode").and_then(|v| v.as_str()).filter(|m| !m.is_empty());
            session.wait_for(mode, args)
        }
        "console" => session.console(args),
        "network" => session.network(args),
        other => Ok(format!("browser: unknown action '{other}'")),
    }
}

/// Build the command line for a headless Chrome bound to `port`.
///
/// v1.0.100: EVERY switch that takes a value is spelled `--switch=value`.
/// Chrome's early command-line pass (which runs before the full switch parser)
/// only understands that spelling.  With `--remote-debugging-port 9222` the port
/// parsed as a *URL target*, the DevTools endpoint never opened, and every
/// browser call failed with "headless browser did not start"; adding the
/// `about:blank` target made Chrome 158 exit outright with "Multiple targets are
/// not supported in headless mode".  There is deliberately no positional URL:
/// the session opens its tab through `/json/new` instead.
fn launch_args(port: u16, profile: &str) -> Vec<String> {
    vec![
        "--headless=new".to_string(),
        "--disable-gpu".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--remote-debugging-port={port}"),
        format!("--user-data-dir={profile}"),
    ]
}

/// A CDP session bound to one headless browser tab.
struct BrowserSession {
    ws: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    next_id: i64,
    child: Option<std::process::Child>,
    /// Per-session private user-data-dir, removed on `close()`.
    profile: String,
    /// When this session last served a call (drives idle recycling).
    last_used: std::time::Instant,
    /// v1.0.117: `Runtime`/`Log`/`Network` are enabled once, lazily, because a
    /// session that only navigates and screenshots should not pay for them.
    domains_ready: bool,
    /// Generation counter for refs. A ref embeds the generation that produced
    /// it so an old ref can never be re-pointed at whatever element now sits in
    /// the same slot.
    snapshot_id: u64,
    refs: std::collections::HashMap<String, RefEntry>,
    console_log: Vec<ConsoleEntry>,
    network_log: Vec<NetworkEntry>,
    /// requestId → (method, url), so a response can be reported with its verb.
    pending_requests: std::collections::HashMap<String, (String, String)>,
    /// v1.0.117 (post-review P1): set when a CDP read timed out. A timed-out
    /// read may have consumed half a frame, so the socket is not trustworthy;
    /// the next call relaunches instead of reading garbage.
    poisoned: bool,
}

/// One actionable accessibility node, addressable by `ref`.
struct RefEntry {
    backend_node_id: i64,
    role: String,
    name: String,
}

/// One page console entry (Runtime.consoleAPICalled or Log.entryAdded).
struct ConsoleEntry {
    level: String,
    text: String,
    source: String,
}

/// One network response (or a failed request), from CDP or resource timing.
struct NetworkEntry {
    method: String,
    url: String,
    status: u16,
    kind: String,
}

impl BrowserSession {
    fn launch() -> anyhow::Result<Self> {
        let browser = find_browser()?;
        let port = free_port()?;
        let profile = temp_profile(port);
        // Hardening (T3, zero user interaction):
        //  - always bind CDP to loopback explicitly;
        //  - keep the Chromium sandbox ON except on Linux-root (where Chrome
        //    refuses to start), so macOS/Windows never run with --no-sandbox;
        //  - use a unique private user-data-dir per session (cleaned on close).
        // `mut` is only exercised by the Linux-root branch below; on macOS and
        // Windows the lint would otherwise fire on every build.
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut args: Vec<String> = launch_args(port, &profile);
        #[cfg(target_os = "linux")]
        {
            let is_root = std::process::Command::new("id")
                .arg("-u")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
                .unwrap_or(false);
            if is_root {
                args.insert(1, "--no-sandbox".into());
            }
        }
        let mut cmd = std::process::Command::new(&browser);
        cmd.args(&args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        crate::util::hide_console(&mut cmd);
        // v1.0.100: put the browser in its own process group.  Chrome forks
        // renderer/GPU/crashpad helpers; killing only the main pid left those
        // helpers (and a re-parented browser) running forever, so repeated
        // tool calls accumulated dozens of orphan processes.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn()?;

        // Drain stderr on a side thread so a verbose browser can never block on
        // a full pipe, while still keeping the last lines for diagnostics.
        let seen_lines: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        if let Some(err) = child.stderr.take() {
            let sink = seen_lines.clone();
            std::thread::spawn(move || {
                use std::io::BufRead;
                let reader = std::io::BufReader::new(err);
                for line in reader.lines().map_while(Result::ok) {
                    let t = line.trim();
                    // Chrome is chatty about GPU/display probing on macOS; only
                    // keep lines that explain a failure.
                    if t.is_empty() || t.contains("cv_display_link_mac") || t.contains("allocator multiple times") {
                        continue;
                    }
                    if !(t.contains("ERROR") || t.contains("FATAL") || t.contains("Multiple targets")) {
                        continue;
                    }
                    if let Ok(mut v) = sink.lock() {
                        v.push(t.chars().take(200).collect::<String>());
                        if v.len() > 4 {
                            v.remove(0);
                        }
                    }
                }
            });
        }

        // Wait for the debugging endpoint to come up.
        let base = format!("http://127.0.0.1:{port}");
        let client = crate::net::blocking_builder_for("tool:browser", &base)
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        let mut up = false;
        for _ in 0..30 {
            if client.get(format!("{base}/json/version")).send().is_ok() {
                up = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        if !up {
            // Read the exit status BEFORE killing: querying it afterwards would
            // always report the SIGKILL we ourselves just sent.
            let status = child.try_wait().ok().flatten().map(|s| s.to_string());
            let _ = child.kill();
            let _ = std::fs::remove_dir_all(&profile);
            // v1.0.100: this used to blame a missing browser even when Chrome
            // exited with a real error.  Report what Chrome actually said, and
            // keep the two causes distinguishable: a non-zero exit means the
            // process died (bad flags / version mismatch); no exit means it
            // started but never opened the debug port (busy or crashing).
            let stderr = seen_lines
                .lock()
                .map(|v| v.join(" | "))
                .unwrap_or_default();
            let why = match (&status, stderr.is_empty()) {
                (Some(st), false) => format!("browser process exited ({st}): {stderr}"),
                (Some(st), true) => format!("browser process exited ({st}) with no output"),
                (None, false) => format!("browser started but never opened the debug port: {stderr}"),
                (None, true) => "browser started but never opened the debug port".to_string(),
            };
            return Err(anyhow::anyhow!("browser: headless browser did not start ({why})"));
        }

        // Open a fresh tab.
        let tab: serde_json::Value = client
            .put(format!("{base}/json/new"))
            .header("content-type", "application/json")
            .body(r#"{"url":"about:blank"}"#)
            .send()?
            .json()?;
        let ws_url = tab.get("webSocketDebuggerUrl").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if ws_url.is_empty() {
            let _ = child.kill();
            let _ = std::fs::remove_dir_all(&profile);
            return Err(anyhow::anyhow!("browser: no websocket debugger url"));
        }
        // Refuse a CDP endpoint that is not loopback-bound — the debug port must
        // never be reachable from another host.
        if !ws_url.starts_with("ws://127.0.0.1:") && !ws_url.starts_with("ws://localhost:") {
            let _ = child.kill();
            let _ = std::fs::remove_dir_all(&profile);
            return Err(anyhow::anyhow!("browser: refusing non-loopback CDP endpoint: {ws_url}"));
        }
        let (ws, _) = tungstenite::connect(ws_url)
            .map_err(|e| anyhow::anyhow!("browser: websocket connect failed: {e}"))?;
        // v1.0.117 (post-review P1): a page stuck in a JS loop never answers a
        // CDP command. Without a deadline the blocking read hung forever and
        // Stop could not interrupt it.
        if let tungstenite::stream::MaybeTlsStream::Plain(tcp) = ws.get_ref() {
            let _ = tcp.set_read_timeout(Some(std::time::Duration::from_secs(30)));
        }
        Ok(Self {
            ws,
            next_id: 1,
            child: Some(child),
            profile,
            last_used: std::time::Instant::now(),
            domains_ready: false,
            snapshot_id: 0,
            refs: std::collections::HashMap::new(),
            console_log: Vec::new(),
            network_log: Vec::new(),
            pending_requests: std::collections::HashMap::new(),
            poisoned: false,
        })
    }

    /// Send a CDP command and wait for its response. `method` like
    /// "Page.navigate"; params is the JSON object.
    fn call(&mut self, method: &str, params: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = serde_json::json!({
            "id": id,
            "method": method,
            "params": params,
        });
        // P2-32: a transport failure means the socket's framing is no longer
        // trustworthy (a partial frame may have been consumed), so poison the
        // session for EVERY send/read error — not only the read-timeout arm.
        // The old code poisoned on WouldBlock/TimedOut alone; a closed socket or
        // an IO error returned Err and put the dead session back in the slot,
        // where it was reused for up to ten minutes of failing calls.
        if let Err(e) = self.ws.send(tungstenite::Message::Text(msg.to_string())) {
            self.poisoned = true;
            return Err(e.into());
        }
        // Read until we find our response id.
        loop {
            let incoming = match self.ws.read() {
                Ok(m) => m,
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    self.poisoned = true;
                    return Err(anyhow::anyhow!(
                        "browser: the page did not respond within 30s (a JS loop or a blocking \
                         dialog may be holding it); the session will be relaunched"
                    ));
                }
                Err(e) => {
                    self.poisoned = true;
                    return Err(e.into());
                }
            };
            if let tungstenite::Message::Text(t) = incoming {
                let v: serde_json::Value = serde_json::from_str(&t)?;
                if v.get("id").and_then(|i| i.as_i64()) == Some(id) {
                    if let Some(err) = v.get("error") {
                        return Err(anyhow::anyhow!("browser CDP error: {err}"));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(serde_json::json!({})));
                }
                // v1.0.117: an event, not our response. Everything the session
                // needs (console, network, failures) is recorded HERE — with no
                // socket read timeout, so a large CDP frame can never be torn
                // apart by a polling deadline.
                self.record_event(&v);
            } else if let tungstenite::Message::Close(_) = incoming {
                self.poisoned = true;
                return Err(anyhow::anyhow!("browser: CDP connection closed"));
            }
        }
    }

    fn navigate(&mut self, url: &str) -> anyhow::Result<()> {
        // Enable the event domains BEFORE the navigation so a 404 on the main
        // document and any early console error are still recorded.
        self.ensure_domains()?;
        let res = self.call("Page.navigate", serde_json::json!({ "url": url }))?;
        if let Some(error_text) = res
            .get("errorText")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            anyhow::bail!("browser: navigation to {url} failed: {error_text}");
        }
        // Any ref from a previous page is meaningless now; dropping the table
        // makes an old ref fail with "call snapshot" instead of clicking a
        // coincidence.
        self.snapshot_id += 1;
        self.refs.clear();
        Ok(())
    }

    /// Evaluate a JS expression that returns JSON-serializable data.
    fn eval_json(&mut self, expression: &str) -> anyhow::Result<String> {
        let res = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )?;
        if let Some(exc) = res.get("exceptionDetails").filter(|v| !v.is_null()) {
            let what = exc
                .pointer("/exception/description")
                .and_then(|v| v.as_str())
                .or_else(|| exc.get("text").and_then(|v| v.as_str()))
                .unwrap_or("JavaScript exception");
            let loc = match (
                exc.get("lineNumber").and_then(|v| v.as_u64()),
                exc.get("columnNumber").and_then(|v| v.as_u64()),
            ) {
                (Some(line), Some(col)) => format!(" (line {}, column {})", line + 1, col + 1),
                _ => String::new(),
            };
            anyhow::bail!("browser: eval threw: {what}{loc}");
        }
        let value = res.get("result").and_then(|v| v.get("value")).cloned().unwrap_or(serde_json::json!(null));
        let text = serde_json::to_string_pretty(&value)?;
        Ok(format!("eval result:\n{text}"))
    }

    /// v1.0.117: turn on the CDP domains the new actions need, once per session.
    fn ensure_domains(&mut self) -> anyhow::Result<()> {
        if self.domains_ready {
            return Ok(());
        }
        // Runtime → consoleAPICalled; Log → browser-level entries (CSP, network
        // errors); Network → request/response pairs (a 404 included); DOM →
        // resolveNode for ref-based click/type; Page → frameNavigated, so a
        // click that navigates invalidates its refs too.
        for domain in ["Runtime.enable", "Log.enable", "Network.enable", "DOM.enable", "Page.enable"] {
            self.call(domain, serde_json::json!({}))?;
        }
        self.domains_ready = true;
        Ok(())
    }

    /// Fold one CDP event into the session's logs.
    ///
    /// Called from `call()` for every message that is not the response we are
    /// waiting for, which is why no extra event loop is needed.
    fn record_event(&mut self, v: &serde_json::Value) {
        let Some(method) = v.get("method").and_then(|m| m.as_str()) else { return };
        let params = v.get("params").unwrap_or(&serde_json::Value::Null);
        match method {
            "Runtime.consoleAPICalled" => {
                let level = params.get("type").and_then(|t| t.as_str()).unwrap_or("log").to_string();
                let text = params
                    .get("args")
                    .and_then(|a| a.as_array())
                    .map(|args| {
                        args.iter()
                            .map(|a| {
                                a.get("value")
                                    .map(|x| match x {
                                        serde_json::Value::String(s) => s.clone(),
                                        other => other.to_string(),
                                    })
                                    .or_else(|| a.get("description").and_then(|d| d.as_str()).map(String::from))
                                    .or_else(|| a.get("type").and_then(|d| d.as_str()).map(|t| format!("<{t}>")))
                                    .unwrap_or_default()
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                self.console_log.push(ConsoleEntry { level, text, source: String::new() });
            }
            "Log.entryAdded" => {
                let e = params.get("entry").cloned().unwrap_or(serde_json::Value::Null);
                let level = e.get("level").and_then(|l| l.as_str()).unwrap_or("info").to_string();
                let text = e.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string();
                let url = e.get("url").and_then(|u| u.as_str()).unwrap_or("");
                let line = e.get("lineNumber").and_then(|l| l.as_u64());
                let source = match (url.is_empty(), line) {
                    (false, Some(n)) => format!("{url}:{n}"),
                    (false, None) => url.to_string(),
                    _ => String::new(),
                };
                self.console_log.push(ConsoleEntry { level, text, source });
            }
            "Network.requestWillBeSent" => {
                let Some(id) = params.get("requestId").and_then(|i| i.as_str()) else { return };
                let method = params
                    .pointer("/request/method")
                    .and_then(|m| m.as_str())
                    .unwrap_or("GET")
                    .to_string();
                let url = params
                    .pointer("/request/url")
                    .and_then(|u| u.as_str())
                    .unwrap_or("")
                    .to_string();
                self.pending_requests.insert(id.to_string(), (method, url));
            }
            "Network.responseReceived" => {
                let id = params.get("requestId").and_then(|i| i.as_str()).unwrap_or("");
                let (method, url) = self
                    .pending_requests
                    .remove(id)
                    .unwrap_or_else(|| ("GET".to_string(), String::new()));
                let resp = params.get("response").cloned().unwrap_or(serde_json::Value::Null);
                let url = resp.get("url").and_then(|u| u.as_str()).map(String::from).unwrap_or(url);
                let status = resp.get("status").and_then(|s| s.as_u64()).unwrap_or(0) as u16;
                let kind = resp.get("mimeType").and_then(|m| m.as_str()).unwrap_or("").to_string();
                self.network_log.push(NetworkEntry { method, url, status, kind });
            }
            "Network.loadingFailed" => {
                let id = params.get("requestId").and_then(|i| i.as_str()).unwrap_or("");
                if let Some((method, url)) = self.pending_requests.remove(id) {
                    let err = params.get("errorText").and_then(|e| e.as_str()).unwrap_or("failed");
                    self.network_log.push(NetworkEntry { method, url, status: 0, kind: err.to_string() });
                }
            }
            "Page.frameNavigated" => {
                // A real navigation (including one caused by clicking a link)
                // kills every backend node id. Bumping the generation makes a
                // later use of an old ref fail with the readable "belongs to
                // snapshot N" error instead of a puzzling CDP resolve failure.
                // Sub-frames do not invalidate the top document's refs.
                if params.pointer("/frame/parentId").is_none() {
                    self.snapshot_id += 1;
                    self.refs.clear();
                }
            }
            _ => {}
        }
        if self.console_log.len() > MAX_CONSOLE_ENTRIES {
            let drop = self.console_log.len() - MAX_CONSOLE_ENTRIES;
            self.console_log.drain(..drop);
        }
        if self.network_log.len() > MAX_NETWORK_ENTRIES {
            let drop = self.network_log.len() - MAX_NETWORK_ENTRIES;
            self.network_log.drain(..drop);
        }
    }

    /// Build an accessibility tree with stable refs.
    ///
    /// Refs are `e<index>@<snapshot generation>`. Embedding the generation is
    /// the whole safety property: after a new snapshot the old string simply
    /// does not parse against the current generation, so a stale ref is a
    /// readable error instead of a click on an unrelated element.
    fn snapshot(&mut self, args: &ToolArgs) -> anyhow::Result<String> {
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(MAX_SNAPSHOT_NODES)
            .clamp(1, MAX_SNAPSHOT_NODES);

        self.call("Accessibility.enable", serde_json::json!({}))?;
        self.ensure_domains()?;
        let res = self.call("Accessibility.getFullAXTree", serde_json::json!({}))?;
        let nodes = res
            .get("nodes")
            .and_then(|n| n.as_array())
            .cloned()
            .unwrap_or_default();
        if nodes.is_empty() {
            // Some builds return the tree only after a frame; retry once after
            // a short settle rather than reporting an empty page as fact.
            std::thread::sleep(std::time::Duration::from_millis(250));
            let again = self.call("Accessibility.getFullAXTree", serde_json::json!({}))?;
            if let Some(list) = again.get("nodes").and_then(|n| n.as_array()) {
                return self.render_snapshot(list, limit);
            }
        }
        self.render_snapshot(&nodes, limit)
    }

    fn render_snapshot(&mut self, nodes: &[serde_json::Value], limit: usize) -> anyhow::Result<String> {
        #[derive(Clone)]
        struct Ax {
            role: String,
            name: String,
            backend: Option<i64>,
            ignored: bool,
            children: Vec<String>,
        }
        let mut by_id: std::collections::HashMap<String, Ax> = std::collections::HashMap::new();
        let mut insertion: Vec<String> = Vec::new();
        for n in nodes {
            let id = n.get("nodeId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if id.is_empty() {
                continue;
            }
            let role = n.pointer("/role/value").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = n.pointer("/name/value").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let backend = n.get("backendDOMNodeId").and_then(|v| v.as_i64());
            let ignored = n.get("ignored").and_then(|v| v.as_bool()).unwrap_or(false);
            let children = n
                .get("childIds")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect())
                .unwrap_or_default();
            insertion.push(id.clone());
            by_id.insert(id, Ax { role, name, backend, ignored, children });
        }
        let child_set: std::collections::HashSet<String> =
            by_id.values().flat_map(|a| a.children.iter().cloned()).collect();
        let roots: Vec<String> = insertion.iter().filter(|id| !child_set.contains(*id)).cloned().collect();

        // Pre-order DFS. The indent counts EMITTED ancestors, not raw AX depth:
        // the raw tree is full of generic containers that get no ref, and using
        // their depth made a textbox look like a child of the heading above it.
        let mut stack: Vec<(String, usize)> = roots.iter().rev().map(|r| (r.clone(), 0)).collect();
        let mut ordered: Vec<(usize, Ax)> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some((id, visible)) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(ax) = by_id.get(&id) else { continue };
            let emitted = !ax.ignored
                && ax.backend.is_some()
                && (!ax.name.trim().is_empty() || is_interactive_role(&ax.role));
            let child_visible = if emitted { visible + 1 } else { visible };
            for c in ax.children.iter().rev() {
                stack.push((c.clone(), child_visible));
            }
            if emitted {
                ordered.push((visible, ax.clone()));
            }
        }

        self.snapshot_id += 1;
        let sid = self.snapshot_id;
        self.refs.clear();
        let mut lines: Vec<String> = Vec::new();
        let mut emitted = 0usize;
        for (depth, ax) in &ordered {
            if ax.ignored {
                continue;
            }
            let Some(backend) = ax.backend else { continue };
            let name = ax.name.trim();
            if name.is_empty() && !is_interactive_role(&ax.role) {
                continue;
            }
            if emitted >= limit {
                // T-P2-60: the hint said "raise 'limit'" even when `limit` was
                // already the hard ceiling and raising it does nothing.
                let hint = if limit >= MAX_SNAPSHOT_NODES {
                    format!("... truncated at {limit} nodes, which is the hard ceiling ({MAX_SNAPSHOT_NODES}). Raising 'limit' cannot show more — narrow the page instead (scroll, or read one subtree).")
                } else {
                    format!("... truncated at {limit} nodes (raise 'limit' up to {MAX_SNAPSHOT_NODES} to see more)")
                };
                lines.push(hint);
                break;
            }
            emitted += 1;
            let ref_id = format!("e{emitted}@{sid}");
            self.refs.insert(
                ref_id.clone(),
                RefEntry { backend_node_id: backend, role: ax.role.clone(), name: name.to_string() },
            );
            lines.push(format!(
                "{}- {} \"{}\" [ref={}]",
                "  ".repeat((*depth).min(8)),
                ax.role,
                name,
                ref_id
            ));
        }

        let page = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": "({title: document.title, url: location.href})",
                "returnByValue": true,
            }),
        )?;
        let title = page.pointer("/result/value/title").and_then(|v| v.as_str()).unwrap_or("");
        let url = page.pointer("/result/value/url").and_then(|v| v.as_str()).unwrap_or("");
        Ok(format!(
            "snapshot s{sid}: {emitted} actionable node(s) — \"{title}\" {url}\n{}\n\
             (refs are valid only for snapshot s{sid})",
            lines.join("\n")
        ))
    }

    /// Resolve a ref to a live backend node id, refusing anything stale.
    fn resolve_ref(&self, ref_id: &str) -> anyhow::Result<(i64, String)> {
        let Some((_, sid_part)) = ref_id.rsplit_once('@') else {
            return Err(anyhow::anyhow!(
                "browser: '{ref_id}' is not a snapshot ref; refs look like e12@s3 — call snapshot first"
            ));
        };
        let sid: u64 = sid_part.parse().map_err(|_| {
            anyhow::anyhow!("browser: '{ref_id}' has a malformed snapshot id; call snapshot again")
        })?;
        if sid != self.snapshot_id {
            return Err(anyhow::anyhow!(
                "browser: ref {ref_id} belongs to snapshot {sid}, but the current snapshot is {}. \
                 The page changed; call snapshot again instead of clicking an element you never saw.",
                self.snapshot_id
            ));
        }
        let entry = self.refs.get(ref_id).ok_or_else(|| {
            anyhow::anyhow!("browser: unknown ref {ref_id} for snapshot {sid}; call snapshot again")
        })?;
        Ok((entry.backend_node_id, format!("{} \"{}\"", entry.role, entry.name)))
    }

    fn call_function_on(&mut self, backend_node_id: i64, js: &str) -> anyhow::Result<String> {
        let obj = self.call(
            "DOM.resolveNode",
            serde_json::json!({"backendNodeId": backend_node_id}),
        )?;
        let object_id = obj
            .pointer("/object/objectId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if object_id.is_empty() {
            return Err(anyhow::anyhow!(
                "browser: the element behind this ref no longer exists (the page changed); call snapshot again"
            ));
        }
        self.call(
            "Runtime.callFunctionOn",
            serde_json::json!({
                "objectId": object_id,
                "functionDeclaration": js,
                "returnByValue": true,
            }),
        )?;
        Ok(object_id)
    }

    fn click_ref(&mut self, ref_id: &str) -> anyhow::Result<String> {
        let (backend, label) = self.resolve_ref(ref_id)?;
        self.call_function_on(
            backend,
            "function(){ this.scrollIntoView({block:'center'}); this.click(); return this.tagName; }",
        )?;
        Ok(format!("clicked {label} (ref={ref_id})"))
    }

    fn type_ref(&mut self, ref_id: &str, text: &str) -> anyhow::Result<String> {
        let (backend, label) = self.resolve_ref(ref_id)?;
        self.call("DOM.focus", serde_json::json!({"backendNodeId": backend}))?;
        // Replace, don't append: a login field with a placeholder value must not
        // become "userada".
        if let Ok(object_id) = self.call_function_on(
            backend,
            "function(){ if (this.select) { this.select(); } else if (this.setSelectionRange) { this.setSelectionRange(0, (this.value||'').length); } return true; }",
        ) {
            let _ = object_id;
        }
        self.call("Input.insertText", serde_json::json!({ "text": text }))?;
        let value = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": "(()=>{const el=document.activeElement;return el?{tag:el.tagName,value:el.value??null}:null})()",
                "returnByValue": true,
            }),
        )?;
        let v = value.pointer("/result/value").cloned().unwrap_or(serde_json::Value::Null);
        Ok(format!(
            "typed {} char(s) into {label} (ref={ref_id}); focused field now {v}",
            text.chars().count()
        ))
    }

    /// Block until a condition holds. Every poll is a CDP round trip, which also
    /// drains pending console/network events.
    fn wait_for(&mut self, mode: Option<&str>, args: &ToolArgs) -> anyhow::Result<String> {
        let selector = args.get("selector").and_then(|v| v.as_str()).unwrap_or("");
        let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
        let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
        let mode = match mode {
            Some(m) => m.to_string(),
            None if !selector.is_empty() => "selector".to_string(),
            None if !text.is_empty() => "text".to_string(),
            None if !url.is_empty() => "url".to_string(),
            None => "network_idle".to_string(),
        };
        let timeout = args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_WAIT_MS)
            .min(MAX_WAIT_MS);
        let started = std::time::Instant::now();
        loop {
            let expr = match mode.as_str() {
                "selector" => {
                    if selector.is_empty() {
                        return Err(anyhow::anyhow!("browser: wait_for mode=selector requires 'selector'"));
                    }
                    format!(
                        "(()=>{{const el=document.querySelector({selector:?});return el?{{ok:true,text:(el.innerText||'').slice(0,200)}}:{{ok:false}};}})()"
                    )
                }
                "text" => {
                    if text.is_empty() {
                        return Err(anyhow::anyhow!("browser: wait_for mode=text requires 'text'"));
                    }
                    format!("(()=>({{ok: !!(document.body && document.body.innerText.includes({text:?}))}}))()")
                }
                "url" => {
                    if url.is_empty() {
                        return Err(anyhow::anyhow!("browser: wait_for mode=url requires 'url'"));
                    }
                    format!("(()=>({{ok: location.href.includes({url:?}), href: location.href}}))()")
                }
                "network_idle" => {
                    // Resource timing instead of Network events: it already
                    // covers XHR/fetch and needs no event timing to be correct.
                    "(()=>{const now=performance.now();const rs=performance.getEntriesByType('resource');\
                     const recent=rs.filter(r=>now-(r.responseEnd||0)<500).length;\
                     return {ok: document.readyState==='complete' && recent===0, ready:document.readyState, recent:recent};})()"
                        .to_string()
                }
                other => {
                    return Err(anyhow::anyhow!(
                        "browser: wait_for mode '{other}' is not supported (selector|text|url|network_idle)"
                    ))
                }
            };
            let raw = self.call(
                "Runtime.evaluate",
                serde_json::json!({"expression": expr, "returnByValue": true, "awaitPromise": true}),
            )?;
            let value = raw.pointer("/result/value").cloned().unwrap_or(serde_json::Value::Null);
            if value.get("ok").and_then(|b| b.as_bool()).unwrap_or(false) {
                return Ok(format!(
                    "wait_for {mode} matched after {}ms\n{value}",
                    started.elapsed().as_millis()
                ));
            }
            if started.elapsed().as_millis() as u64 >= timeout {
                return Err(anyhow::anyhow!(
                    "browser: wait_for {mode} timed out after {timeout}ms; last state: {value}"
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(WAIT_POLL_MS));
        }
    }

    fn console(&mut self, args: &ToolArgs) -> anyhow::Result<String> {
        self.ensure_domains()?;
        // Force one round trip: events emitted since the last command are only
        // read from the socket while a response is being awaited.
        let _ = self.call(
            "Runtime.evaluate",
            serde_json::json!({"expression": "1", "returnByValue": true}),
        )?;
        let level = args.get("level").and_then(|v| v.as_str()).unwrap_or("");
        let filter = args.get("filter").and_then(|v| v.as_str()).unwrap_or("");
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_CONSOLE_LIMIT)
            .max(1);
        let min_rank = level_rank(level);
        let mut rows: Vec<String> = self
            .console_log
            .iter()
            .filter(|e| level_rank(&e.level) >= min_rank)
            .filter(|e| filter.is_empty() || e.text.contains(filter) || e.source.contains(filter))
            .map(|e| {
                if e.source.is_empty() {
                    format!("[{}] {}", e.level, e.text)
                } else {
                    format!("[{}] {} ({})", e.level, e.text, e.source)
                }
            })
            .collect();
        let total = rows.len();
        if total > limit {
            rows.drain(..total - limit);
        }
        Ok(format!("console: {total} entr(ies)\n{}", rows.join("\n")))
    }

    fn network(&mut self, args: &ToolArgs) -> anyhow::Result<String> {
        self.ensure_domains()?;
        // Resource timing is the backstop: it still lists a request whose CDP
        // event arrived before Network.enable (e.g. the page load itself).
        let perf = self.call(
            "Runtime.evaluate",
            serde_json::json!({
                "expression": "(()=>performance.getEntriesByType('resource').map(e=>({url:e.name,status:e.responseStatus||0,kind:e.initiatorType,duration:Math.round(e.duration)})))()",
                "returnByValue": true,
            }),
        )?;
        let perf_entries = perf
            .pointer("/result/value")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let filter = args.get("filter").and_then(|v| v.as_str()).unwrap_or("");
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_NETWORK_LIMIT)
            .max(1);

        let mut rows: Vec<String> = Vec::new();
        let mut seen: std::collections::HashSet<(String, u16)> = std::collections::HashSet::new();
        for e in &self.network_log {
            if !filter.is_empty() && !e.url.contains(filter) {
                continue;
            }
            if !seen.insert((e.url.clone(), e.status)) {
                continue;
            }
            let status = if e.status == 0 { "FAILED".to_string() } else { e.status.to_string() };
            rows.push(format!("{} {} -> {} ({})", e.method, e.url, status, e.kind));
        }
        for p in &perf_entries {
            let url = p.get("url").and_then(|u| u.as_str()).unwrap_or("");
            if filter.is_empty() || url.contains(filter) {
                let status = p.get("status").and_then(|s| s.as_u64()).unwrap_or(0) as u16;
                if !seen.insert((url.to_string(), status)) {
                    continue;
                }
                let kind = p.get("kind").and_then(|k| k.as_str()).unwrap_or("");
                let ms = p.get("duration").and_then(|d| d.as_u64()).unwrap_or(0);
                rows.push(format!("GET {url} -> {status} ({kind}, {ms}ms)"));
            }
        }
        let total = rows.len();
        if total > limit {
            rows.drain(..total - limit);
        }
        Ok(format!("network: {total} entr(ies)\n{}", rows.join("\n")))
    }

    /// Capture a full-page PNG screenshot, save it, and return text that points
    /// at the file: the renderer loads it over `/api/asset` and the vision
    /// bridge attaches it to the model's next request.
    fn screenshot(&mut self) -> anyhow::Result<String> {
        let res = self.call(
            "Page.captureScreenshot",
            serde_json::json!({ "format": "png", "captureBeyondViewport": true }),
        )?;
        let b64 = res.get("data").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if b64.is_empty() {
            return Err(anyhow::anyhow!("browser: screenshot returned no data"));
        }
        // T-P2-59: a decode failure became an EMPTY image, and the write result
        // was dropped with `.ok()` — the reply still said "saved" with a byte
        // count and a markdown image pointing at a file that does not exist.
        let bytes = base64_decode(&b64).ok_or_else(|| {
            anyhow::anyhow!("browser: the screenshot payload is not valid base64; nothing was saved")
        })?;
        let path = browser_shot_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                anyhow::anyhow!("browser: cannot create the screenshot directory {}: {e}", dir.display())
            })?;
        }
        std::fs::write(&path, &bytes).map_err(|e| {
            anyhow::anyhow!(
                "browser: the screenshot was captured ({} bytes) but could not be written to {}: {e}. Nothing was saved.",
                bytes.len(),
                path.display()
            )
        })?;
        // v1.0.80: the tool result must NOT carry the payload. It used to embed
        // ~54k characters of it, which the model was billed for on every later
        // request and which `truncate_output` (2000 chars) clipped anyway, so
        // the closing marker never survived and the UI could never render the
        // image. The renderer now gets `images` on `tool_call_finished` and
        // loads the file over `/api/asset`; this markdown line is what the
        // model copies into its prose to place the figure.
        Ok(format!(
            "browser screenshot saved: {}\nsaved_path:{}\nsize_bytes: {}\nimage: ![]({})",
            path.display(),
            path.display(),
            bytes.len(),
            crate::util::markdown_image_dest(&path.display().to_string())
        ))
    }

    fn touch(&mut self) {
        self.last_used = std::time::Instant::now();
    }

    /// True when the session can still serve a call.
    fn is_alive(&mut self) -> bool {
        if self.poisoned {
            return false;
        }
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn close(&mut self) {
        let _ = self.ws.close(None);
        if let Some(mut c) = self.child.take() {
            let pid = c.id();
            // v1.1.4: one shared tree-kill for both platforms. Unix already
            // killed the process group here, but Windows only ever killed the
            // main pid, so renderer/GPU/crashpad children survived every tool
            // call and accumulated. process_registry owns the platform split
            // (kill -9 -pid vs taskkill /F /T), so this call site has no cfg.
            crate::process_registry::kill_process_tree(pid);
            let _ = c.kill();
            let _ = c.wait();
        }
        // Remove the per-session private profile so no browsing state persists.
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

impl Drop for BrowserSession {
    fn drop(&mut self) {
        // Any early return, error path or panic still reaps the browser.
        if self.child.is_some() {
            self.close();
        }
    }
}

/// AX roles that are worth a ref even when the node has no accessible name
/// (an unlabeled input is exactly the node a caller must still be able to see).
fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "textbox"
            | "searchbox"
            | "button"
            | "link"
            | "checkbox"
            | "radio"
            | "combobox"
            | "listbox"
            | "option"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "tab"
            | "switch"
            | "slider"
            | "spinbutton"
    )
}

/// Console severity ordering used by the `level` filter.
fn level_rank(level: &str) -> u8 {
    match level.trim().to_ascii_lowercase().as_str() {
        "error" => 3,
        "warning" | "warn" => 2,
        "info" => 1,
        "" => 0,
        _ => 0,
    }
}

/// Find an installed Chromium-family browser.
///
/// v1.1.4: a platform that declares no browser capability now fails with
/// [crate::platform::Unsupported] instead of the generic "install Chrome"
/// message. The two cases are different on purpose: "you have not installed a
/// browser" is a user-configurable state, "this platform cannot launch one" is
/// not, and the model must not be told to retry the second.
fn find_browser() -> anyhow::Result<String> {
    if !crate::platform::PlatformCaps::current().embedded_browser {
        return Err(anyhow::Error::new(crate::platform::Unsupported::new(
            crate::platform::Capability::EmbeddedBrowser,
        )));
    }
    #[cfg(windows)]
    let candidates: &[&str] = &[
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let candidates: &[&str] = &[
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
    ];
    for c in candidates {
        if std::path::Path::new(c).exists() {
            return Ok(c.to_string());
        }
    }
    // fall back to PATH lookup
    for name in ["msedge", "chrome", "chromium", "google-chrome"] {
        if which(name) {
            return Ok(name.to_string());
        }
    }
    Err(anyhow::anyhow!(
        "browser: no Chromium-family browser found. Install Google Chrome, Chromium, or Microsoft Edge."
    ))
}

#[cfg(test)]
mod platform_capability_tests {
    use super::*;

    /// The two failure modes must stay distinguishable: a platform without the
    /// capability returns unsupported_platform, a platform with the capability
    /// but no browser installed returns an actionable install hint.
    #[test]
    fn browser_discovery_error_is_classified_by_platform_capability() {
        let caps = crate::platform::PlatformCaps::current();
        match find_browser() {
            Ok(_) => assert!(
                caps.embedded_browser,
                "found a browser on a platform that declares none"
            ),
            Err(e) => {
                let msg = e.to_string();
                if caps.embedded_browser {
                    assert!(
                        !msg.contains(crate::platform::UNSUPPORTED_CODE),
                        "an installed-browser problem must not be reported as unsupported: {msg}"
                    );
                } else {
                    assert!(
                        msg.contains(crate::platform::UNSUPPORTED_CODE),
                        "a platform without the capability must say so by code: {msg}"
                    );
                }
            }
        }
    }
}

fn which(name: &str) -> bool {
    #[cfg(windows)]
    let finder = "where";
    #[cfg(not(windows))]
    let finder = "which";
    if let Ok(output) = std::process::Command::new(finder).arg(name).output() {
        return output.status.success();
    }
    false
}

/// Grab a free TCP port for the debugging endpoint.
fn free_port() -> anyhow::Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")?;
    Ok(l.local_addr()?.port())
}

/// Where a browser screenshot is written.
///
/// v1.0.92: this used `$TMPDIR/close_screens`. The OS purges temp files, and a
/// purged file turns an already-written message into a broken image - the exact
/// defect 1.0.83 fixed for the `screenshot` tool, which this second copy of the
/// logic had kept. Both now share `paths::screenshots_dir()`, which is also one
/// of the roots `/api/asset` is allowed to serve.
fn browser_shot_path() -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    crate::paths::screenshots_dir().join(format!("browser_{nanos}.png"))
}

fn temp_profile(port: u16) -> String {
    // Unique per session (pid + nanos) under the system temp dir, so concurrent
    // sessions never share state and each is deleted on close.  v1.0.100: the
    // old layout was `<tmp>/close_browser/<pid>_<nanos>/<port>` and close()
    // removed only the leaf, so an empty directory tree accumulated once per
    // browser launch.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir()
        .join("close_browser")
        .join(format!("{}_{}_{}", std::process::id(), nanos, port))
        .to_string_lossy()
        .to_string()
}

/// Minimal base64 decoder (mirrors screenshot.rs's encoder; avoids a new dep).
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for c in s.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            '=' | '\r' | '\n' | ' ' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T-P1-25: `navigate` screens its URL; `eval` could drive the page to the
    /// same address without the gate ever running.
    #[test]
    fn eval_refuses_navigation_and_network_primitives() {
        for blocked in [
            "location.href = 'http://127.0.0.1:8080/admin'",
            "fetch('/api/secrets').then(r => r.text())",
            "new XMLHttpRequest().open('GET', '/x')",
            "window.open('http://example.com')",
            "document.cookie",
            "navigator.sendBeacon('/log')",
        ] {
            assert!(eval_refusal(blocked).is_some(), "must refuse: {blocked}");
        }
        // Reading the DOM is the whole point of the action and must stay legal.
        for allowed in [
            "document.body.innerText.slice(0, 500)",
            "Array.from(document.querySelectorAll('a')).map(a => a.href)",
            "document.querySelector('#q').getAttribute('value')",
            "({title: document.title, url: location.href})",
        ] {
            assert!(eval_refusal(allowed).is_none(), "must stay legal: {allowed}");
        }
    }

    /// T-P1-26: the single-call lock exists and is shared by the whole module,
    /// so two calls cannot each drive (and then reap) a different browser.
    #[test]
    fn one_browser_call_at_a_time() {
        // Blocking on purpose: another browser test may be holding the lock.
        let held = CALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let got = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = got.clone();
        std::thread::spawn(move || {
            let _g = CALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !got.load(std::sync::atomic::Ordering::SeqCst),
            "a second call must wait while the first holds the session"
        );
        drop(held);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            got.load(std::sync::atomic::Ordering::SeqCst),
            "the waiter proceeds once the call is done"
        );
    }

    /// The wire summary is the FIRST SENTENCE, capped at 200 chars. If the ref
    /// contract does not fit there, the model never learns that refs exist —
    /// the schema alone would look like an optional string.
    #[test]
    fn wire_summary_advertises_the_ref_contract() {
        let reg = crate::tool::ToolRegistry::new();
        crate::tools::register_builtins(&reg);
        let spec = reg.tool("browser").expect("browser registered").spec();
        let summary = crate::tool_docs::wire_summary(&spec.name, &spec.description);
        assert!(summary.contains("@s3"), "ref example missing: {summary}");
        assert!(summary.contains("snapshot"), "snapshot missing: {summary}");
        assert!(
            summary.to_ascii_lowercase().contains("valid only"),
            "the snapshot-scope rule must be in the first sentence: {summary}"
        );
        assert!(summary.chars().count() <= 200, "summary exceeds the wire cap: {summary}");
    }

    #[test]
    fn base64_roundtrip() {
        let data = b"hello browser \x00\xff\x80 png bytes";
        // encode with a tiny inline encoder (mirror of screenshot.rs)
        fn enc(data: &[u8]) -> String {
            const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in data.chunks(3) {
                let b0 = chunk[0] as u32;
                let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
                let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(CHARS[(n >> 18) as usize & 63] as char);
                out.push(CHARS[(n >> 12) as usize & 63] as char);
                out.push(if chunk.len() > 1 { CHARS[(n >> 6) as usize & 63] as char } else { '=' });
                out.push(if chunk.len() > 2 { CHARS[n as usize & 63] as char } else { '=' });
            }
            out
        }
        let e = enc(data);
        let d = base64_decode(&e).expect("decode");
        assert_eq!(d, data);
    }

    /// A browser screenshot must land where the OS will not purge it and where
    /// `/api/asset` is allowed to serve it.
    #[test]
    fn browser_screenshots_land_in_the_app_data_dir() {
        let p = browser_shot_path();
        assert!(
            p.starts_with(crate::paths::screenshots_dir()),
            "must live under the screenshots dir, got {}",
            p.display()
        );
        // A temp-dir path is the defect this replaced: the OS purges it and an
        // already-written message turns into a broken image.
        assert!(
            !p.starts_with(std::env::temp_dir().join("close_screens")),
            "must not go back to the purged temp dir: {}",
            p.display()
        );
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        assert!(name.starts_with("browser_"), "unexpected name: {name}");
    }

    /// Real end-to-end smoke test: launch headless Edge/Chrome, navigate to a
    /// data: URL (no network), read DOM state and take a screenshot. Skips
    /// gracefully when no browser is installed.
    #[test]
    fn browser_navigates_and_screenshots_data_url() {
        let tool = BrowserTool;
        let nav = tool.run(ToolArgs::from(serde_json::json!({
            "action": "navigate",
            "url": "data:text/html,<h1 id='t'>Hello Browser</h1><button>Click me</button>"
        })));
        let out = match nav {
            Ok(o) => o,
            Err(e) => {
                eprintln!("browser unavailable, skipping: {e}");
                return;
            }
        };
        assert!(out.contains("Hello Browser"), "DOM text should be present: {out}");
        let state = tool.run(ToolArgs::from(serde_json::json!({"action": "state"}))).unwrap();
        assert!(state.contains("Hello Browser"), "state should include DOM text: {state}");
        let shot = tool.run(ToolArgs::from(serde_json::json!({"action": "screenshot"}))).unwrap();
        // v1.0.92: the payload must NOT be embedded. This assertion still
        // checked the pre-1.0.80 format, and passed only because the test skips
        // when no browser is installed - on a machine with Chrome it would fail.
        assert!(
            shot.contains("saved_path:"),
            "screenshot must expose the file for the vision bridge: {shot}"
        );
        assert!(
            !shot.contains("base64"),
            "screenshot must not embed the payload: {shot}"
        );
    }

    /// v1.0.100 — regression guard for "headless browser did not start".
    ///
    /// Chrome's early command-line pass only understands `--switch=value`.
    /// Spelling a value-taking switch as two argv entries makes Chrome treat the
    /// value as a URL target: the DevTools port then never opens, and a second
    /// target makes Chrome 158 abort with "Multiple targets are not supported in
    /// headless mode".  This test fails on the pre-1.0.100 argv.
    #[test]
    fn launch_args_use_equals_form_and_no_positional_target() {
        let args = launch_args(9222, "/tmp/prof");
        for a in &args {
            assert!(a.starts_with("--"), "unexpected non-switch argv entry: {a:?}");
        }
        assert!(
            args.iter().any(|a| a == "--remote-debugging-port=9222"),
            "port must be attached with '=': {args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--user-data-dir=/tmp/prof"),
            "user-data-dir must be attached with '=': {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "9222" || a == "/tmp/prof"),
            "a value must never stand alone as a positional target: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("about:")),
            "a positional URL is a second target in headless mode: {args:?}"
        );
        assert!(
            args.iter().any(|a| a == "--headless=new"),
            "headless mode must be requested: {args:?}"
        );
    }

    #[test]
    fn launch_args_are_unique_per_port_and_profile() {
        let a = launch_args(1, "/tmp/a");
        let b = launch_args(2, "/tmp/b");
        assert_ne!(a, b);
    }

    fn fake_cdp_session(reply: serde_json::Value) -> BrowserSession {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake cdp");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept fake cdp");
            let mut ws = tungstenite::accept(stream).expect("ws accept");
            loop {
                match ws.read() {
                    Ok(tungstenite::Message::Text(text)) => {
                        let req: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let id = req.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                        let result = if method == "Page.navigate" || method == "Runtime.evaluate" {
                            reply.clone()
                        } else {
                            serde_json::json!({})
                        };
                        let resp = serde_json::json!({"id": id, "result": result});
                        if ws.send(tungstenite::Message::Text(resp.to_string())).is_err() {
                            break;
                        }
                    }
                    Ok(tungstenite::Message::Close(_)) | Err(_) => break,
                    _ => {}
                }
            }
        });
        let (ws, _) = tungstenite::connect(format!("ws://{addr}")).expect("connect fake cdp");
        BrowserSession {
            ws,
            next_id: 1,
            child: None,
            profile: String::new(),
            last_used: std::time::Instant::now(),
            domains_ready: true,
            snapshot_id: 0,
            refs: std::collections::HashMap::new(),
            console_log: Vec::new(),
            network_log: Vec::new(),
            pending_requests: std::collections::HashMap::new(),
            poisoned: false,
        }
    }

    #[test]
    fn p1_18_navigate_failure_error_text_is_not_reported_as_success() {
        let mut session = fake_cdp_session(serde_json::json!({
            "frameId": "F1",
            "errorText": "net::ERR_NAME_NOT_RESOLVED"
        }));
        let err = session
            .navigate("https://nonexistent.invalid/")
            .expect_err("a failed navigation must be an error, not 'navigated to'");
        let msg = err.to_string();
        assert!(
            msg.contains("ERR_NAME_NOT_RESOLVED"),
            "the CDP errorText must survive: {msg}"
        );
    }

    #[test]
    fn p1_19_eval_json_surfaces_javascript_exceptions_instead_of_null() {
        let mut session = fake_cdp_session(serde_json::json!({
            "result": {
                "type": "object",
                "subtype": "error",
                "className": "TypeError",
                "description": "TypeError: Cannot read properties of null (reading 'textContent')"
            },
            "exceptionDetails": {
                "exceptionId": 1,
                "text": "Uncaught",
                "lineNumber": 0,
                "columnNumber": 0,
                "exception": {
                    "type": "object",
                    "subtype": "error",
                    "className": "TypeError",
                    "description": "TypeError: Cannot read properties of null (reading 'textContent')"
                }
            }
        }));
        let err = session
            .eval_json("document.querySelector('#nope').textContent")
            .expect_err("a JS exception must not be rendered as null");
        let msg = err.to_string();
        assert!(
            msg.contains("TypeError") && msg.contains("Cannot read properties"),
            "the exception must be surfaced: {msg}"
        );
        assert!(!msg.contains("eval result:\nnull"), "{msg}");
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-32: only a read timeout poisoned the session. A closed socket or IO
    /// error returned Err without poisoning, so the dead session went back in
    /// the slot and was reused for up to ten minutes of failing calls.
    #[test]
    fn p2_32_a_closed_cdp_socket_poisons_the_session() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                if let Ok(mut ws) = tungstenite::accept(stream) {
                    let _ = ws.read();
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    std::thread::sleep(std::time::Duration::from_millis(300));
                }
            }
        });
        let (ws, _) = tungstenite::connect(format!("ws://{addr}")).expect("connect fake cdp");
        let mut session = BrowserSession {
            ws,
            next_id: 1,
            child: None,
            profile: String::new(),
            last_used: std::time::Instant::now(),
            domains_ready: false,
            snapshot_id: 0,
            refs: std::collections::HashMap::new(),
            console_log: Vec::new(),
            network_log: Vec::new(),
            pending_requests: std::collections::HashMap::new(),
            poisoned: false,
        };
        let err = session
            .call("Page.navigate", serde_json::json!({}))
            .expect_err("a closed CDP socket must fail");
        let poisoned = session.poisoned;
        let _ = server.join();
        assert!(
            poisoned,
            "a transport error/close must poison the session so the next call relaunches: {err}"
        );
    }
}
