//! Minimal Language Server Protocol client for Close Agent.
//!
//! The tools `find_symbol` / `find_references` prefer LSP results (exact and
//! project-aware) and fall back to the existing text search when LSP is
//! unavailable, times out (5 s), or is disabled via `CLOSE_LSP=0`. With LSP
//! disabled the tool output is byte-identical to the pre-LSP behavior.
//!
//! Design: a lazily-spawned, cached client per process. Language is detected
//! from the workspace root (Cargo.toml ->rust-analyzer, go.mod ->gopls, ...).
//! An unreachable server is backed off for a short cooldown and then retried,
//! so a transient start-up failure does not disable LSP for the whole process;
//! a client that errors is dropped and can respawn after the cooldown.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// One located symbol/usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sym {
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// 0-based column from `range.start.character`. `None` when the server
    /// omitted it; reference queries treat a missing column as untrusted.
    pub character: Option<usize>,
    pub text: String,
}

/// LSP is disabled when `CLOSE_LSP=0` (also used by the regression test).
pub fn disabled() -> bool {
    std::env::var("CLOSE_LSP").map(|v| v == "0").unwrap_or(false)
}

/// How long one symbol/reference query may take.
///
/// v1.0.104: 500 ms was too tight to be honest. A real language server needs to
/// index the workspace before the first `workspace/symbol` answers, and on a
/// loaded machine (a full test suite, a build in the background) even the mock
/// server could miss the budget — the client then returned `None`, the tool
/// silently fell back to a text search, and the LSP e2e test failed only when
/// the whole workspace was running. A query that has not answered in five
/// seconds is genuinely dead, so that is the new bound.
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `Drop` waits for the server to answer `shutdown` before moving on.
/// Short on purpose: a shutdown handshake must never make `Drop` hang.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(400);

/// How long `Drop` lets the server exit on its own after `exit` before killing it.
const EXIT_GRACE: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// LSP framing
// ---------------------------------------------------------------------------

pub fn write_frame(w: &mut impl Write, json: &str) -> std::io::Result<()> {
    write!(w, "Content-Length: {}\r\n\r\n{}", json.len(), json)?;
    w.flush()
}

pub fn read_frame(r: &mut impl BufRead) -> std::io::Result<Option<String>> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let t = line.trim_end_matches(['\r', '\n']);
        if t.is_empty() {
            break;
        }
        if let Some(v) = t.strip_prefix("Content-Length:") {
            len = v.trim().parse().ok();
        }
    }
    let n = len.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "no Content-Length"))?;
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// Why the stdout reader thread stopped (shared with the request path).
type ReaderState = Arc<Mutex<Option<String>>>;

pub struct LspClient {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    /// `Some(reason)` once the reader thread is gone; queries then fail fast.
    reader: ReaderState,
    /// `textDocument/didOpen` / `didChange` bookkeeping, keyed by document uri.
    docs: DocSync,
    next_id: i64,
    root: PathBuf,
}

// ---------------------------------------------------------------------------
// Document sync
// ---------------------------------------------------------------------------

/// Per-document version bookkeeping for `textDocument/didOpen` / `didChange`.
///
/// A language server has to be told about a document once (`didOpen`, version 1)
/// and then only about updates (`didChange`, version n). Re-sending `didOpen`
/// on every query is a protocol violation: servers either reset what they know
/// about the file or keep duplicate entries for it.
#[derive(Default)]
struct DocSync {
    versions: std::collections::HashMap<String, i64>,
}

impl DocSync {
    /// The notification that brings the server in sync with `text` for `uri`.
    fn sync(&mut self, uri: &str, text: &str) -> (&'static str, Value) {
        let version = self.versions.entry(uri.to_string()).or_insert(0);
        *version += 1;
        let version = *version;
        if version == 1 {
            (
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": "",
                        "version": version,
                        "text": text
                    }
                }),
            )
        } else {
            (
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": version },
                    "contentChanges": [ { "text": text } ]
                }),
            )
        }
    }
}

impl LspClient {
    /// Spawn `cmd args` in `root` and perform the initialize handshake.
    pub fn spawn(cmd: &str, args: &[String], root: &Path) -> anyhow::Result<Self> {
        let mut c = Command::new(cmd);
        c.args(args)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::hide_console(&mut c);
        let mut child = c.spawn().map_err(|e| anyhow::anyhow!("lsp: spawn '{cmd}' failed: {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("lsp: no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow::anyhow!("lsp: no stdout"))?;
        let (tx, rx) = channel();
        let reader: ReaderState = Arc::new(Mutex::new(None));
        let reader_state = Arc::clone(&reader);
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            // Record why the reader ended: a later query must report the real
            // cause instead of looking like a plain timeout.
            let reason = loop {
                match read_frame(&mut r) {
                    Ok(Some(msg)) => {
                        if tx.send(msg).is_err() {
                            break "client dropped".to_string();
                        }
                    }
                    Ok(None) => break "server exited (stdout closed)".to_string(),
                    Err(e) => break format!("stdout read failed: {e}"),
                }
            };
            if let Ok(mut slot) = reader_state.lock() {
                *slot = Some(reason);
            }
        });
        let mut client = Self {
            child,
            stdin,
            rx,
            reader,
            docs: DocSync::default(),
            next_id: 1,
            root: root.to_path_buf(),
        };
        let root_uri = path_to_uri(root);
        client.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {}
            }),
            Duration::from_secs(20),
        )?;
        client.notify("initialized", json!({}))?;
        Ok(client)
    }

    fn notify(&mut self, method: &str, params: Value) -> anyhow::Result<()> {
        self.check_reader()?;
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        write_frame(&mut self.stdin, &msg.to_string())?;
        Ok(())
    }

    /// `Some(reason)` once the stdout reader thread has stopped.
    fn reader_stopped(&self) -> Option<String> {
        self.reader.lock().ok().and_then(|slot| slot.clone())
    }

    /// Report a dead server as a dead server.
    ///
    /// Without this every query after the reader thread dies waits out its full
    /// timeout (or gets a bare `Disconnected`) and the caller is told "timed out".
    fn check_reader(&self) -> anyhow::Result<()> {
        match self.reader_stopped() {
            Some(reason) => anyhow::bail!("lsp: reader stopped; server exited ({reason})"),
            None => Ok(()),
        }
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> anyhow::Result<Value> {
        self.check_reader()?;
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(e) = write_frame(&mut self.stdin, &msg.to_string()) {
            // A broken pipe means the server is gone, not that the request was bad.
            self.check_reader()?;
            anyhow::bail!("lsp: failed to send '{method}': {e}");
        }
        // One total budget: a chatty server cannot extend it by sending us
        // unrelated notifications. `Drop` relies on this to stay bounded.
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let raw = match self.rx.recv_timeout(left) {
                Ok(raw) => raw,
                Err(RecvTimeoutError::Timeout) => {
                    // The reader may have died while we waited: say so.
                    self.check_reader()?;
                    anyhow::bail!("lsp: '{method}' timed out");
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.check_reader()?;
                    anyhow::bail!("lsp: reader stopped; server exited");
                }
            };
            let v: Value = serde_json::from_str(&raw)?;
            if v.get("id").and_then(|x| x.as_i64()) == Some(id) {
                if let Some(err) = v.get("error") {
                    anyhow::bail!("lsp '{method}' error: {err}");
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            // otherwise: a notification or another response --ignore.
        }
    }

    /// `workspace/symbol` ->located definitions.
    pub fn workspace_symbol(&mut self, query: &str) -> anyhow::Result<Vec<Sym>> {
        let res = self.request("workspace/symbol", json!({ "query": query }), QUERY_TIMEOUT)?;
        Ok(parse_symbols(&res))
    }

    /// `textDocument/references` --resolve the symbol first, then query usages.
    pub fn references(&mut self, symbol: &str) -> anyhow::Result<Vec<Sym>> {
        // 1) locate a definition to get a position.
        let defs = self.workspace_symbol(symbol)?;
        let Some(def) = defs.first() else {
            return Ok(Vec::new());
        };
        let uri = path_to_uri(Path::new(&def.path));
        // 2) sync the document: didOpen the first time, didChange afterwards.
        let text = std::fs::read_to_string(&def.path).unwrap_or_default();
        let (method, params) = self.docs.sync(&uri, &text);
        self.notify(method, params)?;
        // 3) references at the definition position, using the column the server
        // reported. Querying at character 0 for an indented definition found
        // nothing and was then reported as "0 references" (v3.1 P1).
        let character = def.character.unwrap_or(0);
        let res = self.request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": uri },
                "position": { "line": def.line.saturating_sub(1), "character": character },
                "context": { "includeDeclaration": true }
            }),
            QUERY_TIMEOUT,
        )?;
        let refs = parse_symbols(&res);
        if refs.is_empty() {
            // An empty result from an untrusted position is not proof of zero
            // references: fall back to text search instead of answering "0".
            let line_text = text.lines().nth(def.line.saturating_sub(1)).unwrap_or("");
            let indented = line_text.len() != line_text.trim_start().len();
            if def.character.is_none() || (def.character == Some(0) && indented) {
                anyhow::bail!(
                    "lsp: references for '{symbol}' came back empty at an untrusted column (missing or 0 on an indented line); cannot answer from LSP"
                );
            }
        }
        Ok(refs)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        // Ask politely first: `shutdown` (bounded), then `exit`, then a short
        // grace period. Killing outright is the last resort, not the first move.
        // Every step is bounded so `Drop` can never hang.
        let _ = self.request("shutdown", json!(null), SHUTDOWN_TIMEOUT);
        let _ = self.notify("exit", json!(null));
        let deadline = Instant::now() + EXIT_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        tracing::debug!(root = %self.root.display(), "lsp: server did not exit gracefully; killed");
    }
}

fn parse_symbols(v: &Value) -> Vec<Sym> {
    let arr = match v {
        Value::Array(a) => a.clone(),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for item in arr {
        // workspace/symbol ->SymbolInformation{ name, location }; references ->        // Location{ uri, range } (no name).
        let (name, loc) = if let Some(loc) = item.get("location") {
            (item.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string(), loc.clone())
        } else {
            (String::new(), item.clone())
        };
        let uri = loc.get("uri").and_then(|x| x.as_str()).unwrap_or("");
        if uri.is_empty() {
            continue;
        }
        // A location with no range cannot be jumped to. Reporting it at line 1
        // moved every such symbol to the top of the file, and any references
        // query then asked the server about a position the symbol is not at
        // (MCP-008). It is dropped with its uri named, not silently placed.
        let Some(line) = loc
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|l| l.as_u64())
        else {
            tracing::debug!(uri, "lsp: dropping a location that carries no range (nothing to jump to)");
            continue;
        };
        let line = line as usize + 1;
        let character = loc
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("character"))
            .and_then(|c| c.as_u64())
            .map(|c| c as usize);
        out.push(Sym { path: uri_to_path(uri), line, character, text: name });
    }
    out
}

// ---------------------------------------------------------------------------
// URI helpers
// ---------------------------------------------------------------------------

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    // Decode over bytes. The previous version sliced the input as `&str`
    // (`&s[i + 1..i + 3]`), which panics as soon as a `%` is followed by a
    // multi-byte UTF-8 character -- and a URI may contain exactly that.
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(hi), Some(lo)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn uri_to_path(uri: &str) -> String {
    let p = percent_decode(uri.strip_prefix("file://").unwrap_or(uri));
    // Windows: "/C:/x" ->"C:/x".
    let p = if p.len() > 2 && p.as_bytes()[0] == b'/' && p.as_bytes()[2] == b':' {
        p[1..].to_string()
    } else {
        p
    };
    p.replace('/', std::path::MAIN_SEPARATOR_STR)
}

pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

// ---------------------------------------------------------------------------
// Process-global manager
// ---------------------------------------------------------------------------

/// How long to wait after a failed spawn before trying again. Long enough
/// that a workspace without a language server does not fork a failing command
/// on every query, short enough that installing/starting one recovers.
const SPAWN_RETRY_AFTER: Duration = Duration::from_secs(2);

struct ClientSlot {
    client: Option<LspClient>,
    /// When the last spawn/query failed; used to back off before retrying.
    last_failure: Option<Instant>,
}

static CLIENT: OnceLock<Mutex<Option<ClientSlot>>> = OnceLock::new();

fn root_dir() -> PathBuf {
    std::env::var("CLOSE_LSP_ROOT")
        .map(PathBuf::from)
        .ok()
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn which(name: &str) -> bool {
    let mut c = if cfg!(windows) { Command::new("where") } else { Command::new("sh") };
    if cfg!(windows) {
        c.arg(name);
    } else {
        c.args(["-c", &format!("command -v {name}")]);
    }
    c.stdout(Stdio::null()).stderr(Stdio::null());
    hide_console(&mut c);
    c.status().map(|s| s.success()).unwrap_or(false)
}

/// Pick an LSP server for the workspace root, or an explicit override.
fn detect_server(root: &Path) -> Option<(String, Vec<String>)> {
    if let Ok(cmd) = std::env::var("CLOSE_LSP_CMD") {
        if !cmd.trim().is_empty() {
            let args: Vec<String> = std::env::var("CLOSE_LSP_ARGS")
                .map(|s| s.split_whitespace().map(String::from).collect())
                .unwrap_or_default();
            return Some((cmd, args));
        }
    }
    let exists = |f: &str| root.join(f).exists();
    if exists("Cargo.toml") && which("rust-analyzer") {
        return Some(("rust-analyzer".into(), vec![]));
    }
    if exists("go.mod") && which("gopls") {
        return Some(("gopls".into(), vec![]));
    }
    if exists("compile_commands.json") && which("clangd") {
        return Some(("clangd".into(), vec![]));
    }
    if (exists("tsconfig.json") || exists("package.json")) && which("typescript-language-server") {
        return Some(("typescript-language-server".into(), vec!["--stdio".into()]));
    }
    if (exists("pyproject.toml") || exists("setup.py")) && which("pyright-langserver") {
        return Some(("pyright-langserver".into(), vec!["--stdio".into()]));
    }
    None
}

fn spawn_default() -> Option<LspClient> {
    let root = root_dir();
    let (cmd, args) = detect_server(&root)?;
    match LspClient::spawn(&cmd, &args, &root) {
        Ok(c) => {
            tracing::info!(server = %cmd, root = %root.display(), "lsp: connected");
            Some(c)
        }
        Err(e) => {
            tracing::warn!(server = %cmd, error = %e, "lsp: unavailable; using text search");
            None
        }
    }
}

fn with_client<T>(f: impl FnOnce(&mut LspClient) -> anyhow::Result<T>) -> Option<T> {
    if disabled() {
        return None;
    }
    let cell = CLIENT.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().ok()?;
    let need_spawn = match guard.as_ref() {
        None => true,
        Some(slot) => {
            slot.client.is_none()
                && slot
                    .last_failure
                    .map(|at| at.elapsed() >= SPAWN_RETRY_AFTER)
                    .unwrap_or(true)
        }
    };
    if need_spawn {
        match spawn_default() {
            Some(client) => {
                *guard = Some(ClientSlot { client: Some(client), last_failure: None });
            }
            None => {
                // Remember the failure, but only until the cooldown expires:
                // a OnceLock that cached None forever meant one failed spawn
                // (e.g. the server was still starting) disabled LSP for the
                // rest of the process (v3.1 P1).
                *guard = Some(ClientSlot { client: None, last_failure: Some(Instant::now()) });
                return None;
            }
        }
    }
    let slot = guard.as_mut()?;
    let client = slot.client.as_mut()?;
    match f(client) {
        Ok(v) => Some(v),
        Err(e) => {
            // Drop the client so a later call can respawn it (after cooldown).
            tracing::warn!(error = %e, "lsp query failed; falling back");
            slot.client = None;
            slot.last_failure = Some(Instant::now());
            None
        }
    }
}

/// LSP-backed symbol definitions, or `None` to fall back to text search.
pub fn find_symbol(query: &str) -> Option<Vec<Sym>> {
    with_client(|c| c.workspace_symbol(query))
}

/// LSP-backed references, or `None` to fall back to text search.
pub fn find_references(symbol: &str) -> Option<Vec<Sym>> {
    with_client(|c| c.references(symbol))
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn hide_console(_cmd: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let mut buf: Vec<u8> = Vec::new();
        write_frame(&mut buf, r#"{"a":1}"#).unwrap();
        let mut r = BufReader::new(buf.as_slice());
        let msg = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(msg, r#"{"a":1}"#);
    }

    #[test]
    fn uri_path_roundtrip_windows() {
        let uri = "file:///C:/Users/x/a.rs";
        let p = uri_to_path(uri);
        assert!(p.contains("C:") && p.contains("a.rs"), "{p}");
        let back = path_to_uri(Path::new(&p));
        assert!(back.starts_with("file:///"), "{back}");
    }

    /// MCP-008: a location with no range is dropped, never placed at line 1.
    #[test]
    fn a_location_without_a_range_is_not_reported_at_line_one() {
        let v = json!([
            { "name": "noRange", "location": { "uri": "file:///x/a.rs" } },
            { "name": "badLine", "location": { "uri": "file:///x/b.rs", "range": { "start": {} } } },
            { "name": "ok", "location": { "uri": "file:///x/c.rs", "range": { "start": { "line": 41 } } } }
        ]);
        let syms = parse_symbols(&v);
        assert_eq!(syms.len(), 1, "only the positioned symbol survives: {syms:?}");
        assert_eq!(syms[0].text, "ok");
        assert_eq!(syms[0].line, 42, "1-based line of the real range");
        assert!(
            syms.iter().all(|s| s.text != "noRange" && s.line != 1),
            "nothing may be invented at line 1: {syms:?}"
        );
    }

    #[test]
    fn parses_symbol_array() {
        let v = json!([
            { "name": "foo", "location": { "uri": "file:///x/a.rs", "range": { "start": { "line": 4 } } } }
        ]);
        let syms = parse_symbols(&v);
        assert_eq!(syms.len(), 1);
        assert_eq!(syms[0].line, 5);
        assert_eq!(syms[0].text, "foo");
    }

    #[test]
    fn percent_decode_survives_multibyte_utf8() {
        // A '%' followed by a multi-byte character used to slice `&str`
        // mid-character and panic.
        assert_eq!(
            percent_decode("/tmp/%\u{4e2d}\u{6587}/x.rs"),
            "/tmp/%\u{4e2d}\u{6587}/x.rs"
        );
        assert_eq!(
            percent_decode("/tmp/\u{1f600}%\u{1f600}/x.rs"),
            "/tmp/\u{1f600}%\u{1f600}/x.rs"
        );
        // The real entry point keeps working too (it also strips `file://`).
        let p = uri_to_path("file:///tmp/%\u{4e2d}\u{6587}/\u{1f600}.rs").replace('\\', "/");
        assert_eq!(p, "/tmp/%\u{4e2d}\u{6587}/\u{1f600}.rs");
    }

    #[test]
    fn percent_decode_decodes_encoded_multibyte_utf8() {
        assert_eq!(percent_decode("%E4%B8%AD%20a"), "\u{4e2d} a");
        let p = uri_to_path("file:///tmp/%E4%B8%AD/\u{1f600}.rs").replace('\\', "/");
        assert_eq!(p, "/tmp/\u{4e2d}/\u{1f600}.rs");
    }

    #[test]
    fn doc_sync_opens_once_then_bumps_versions() {
        let mut docs = DocSync::default();
        let uri = "file:///x/a.rs";

        let (method, params) = docs.sync(uri, "fn a() {}");
        assert_eq!(method, "textDocument/didOpen");
        assert_eq!(params["textDocument"]["version"], 1);
        assert_eq!(params["textDocument"]["text"], "fn a() {}");

        let (method, params) = docs.sync(uri, "fn a() { 1 }");
        assert_eq!(method, "textDocument/didChange");
        assert_eq!(params["textDocument"]["version"], 2);
        assert_eq!(params["contentChanges"][0]["text"], "fn a() { 1 }");

        let (method, params) = docs.sync(uri, "fn a() { 2 }");
        assert_eq!(method, "textDocument/didChange");
        assert_eq!(params["textDocument"]["version"], 3);

        // A different document starts its own version sequence.
        let (method, params) = docs.sync("file:///x/b.rs", "b");
        assert_eq!(method, "textDocument/didOpen");
        assert_eq!(params["textDocument"]["version"], 1);
    }
}
