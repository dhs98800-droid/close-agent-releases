//! MCP client: one session per server, over a pluggable transport.
//!
//! # Layers
//!
//! ```text
//! McpClient  -- handshake + tools/list + tools/call (this module)
//! McpSession -- request ids, pending map, per-request deadlines (crate::session)
//! Transport  -- stdio | SSE | streamable HTTP framing (crate::transport)
//! ```
//!
//! Nothing above the transport knows which wire is in use, which is why the three
//! transports share one trait and one code path for the handshake.
//!
//! # Transports
//!
//! * [`StdioTransport`] — spawn a child, newline-delimited JSON-RPC. Works on
//!   every protocol revision. A child that exits completes every pending request
//!   with its exit status and the tail of its stderr.
//! * [`SseTransport`] — the deprecated HTTP+SSE revision (`2024-11-05`): GET an
//!   event stream, take the `endpoint` event as the POST address, reconnect with
//!   bounded exponential backoff when the stream drops.
//! * [`StreamableHttpTransport`] — `2025-03-26` and later: one endpoint, one POST
//!   per message, a reply that may be plain JSON or an SSE stream, and an
//!   `Mcp-Session-Id` echo.
//!
//! # Timeouts
//!
//! Every network and child-process operation is bounded; see
//! [`ServerTimeouts`] for the per-server defaults (30 s handshake, 120 s request)
//! and `crate::transport` for the transport-level ones.
//!
//! # Known limits
//!
//! * A server that answers `initialize` with an **older** supported revision is
//!   accepted and the session continues on it (see `crate::protocol`); features
//!   introduced in the newer revision are then simply not used.
//! * Server-initiated requests (`sampling/createMessage`, `roots/list`) are
//!   ignored rather than answered, and `resources`, `prompts` and subscription
//!   notifications are not surfaced — the tool surface is the whole API here.
//! * A session is bound to one server; there is no multiplexing of two servers
//!   onto one transport.

use serde_json::{json, Value};

use crate::protocol::{self, Negotiation};
use crate::session::{McpSession, ServerTimeouts};

/// The revision this client offers. Re-exported for existing callers.
pub use crate::protocol::PROTOCOL_VERSION;
/// The transport implementations and the trait they share.
pub use crate::transport::{
    SseTransport, StdioTransport, StreamableHttpTransport, Transport, TransportError, RECV_TIMEOUT,
};

/// A tool advertised by an MCP server (one `tools/list` entry).
#[derive(Debug, Clone)]
pub struct McpToolDef {
    /// The name the server knows the tool by (un-namespaced).
    pub name: String,
    /// Human-readable description, empty when the server sent none.
    pub description: String,
    /// JSON Schema for the arguments; an empty object schema when the server
    /// sent none, so a caller always has something to show.
    pub input_schema: Value,
}

/// An MCP client bound to one server.
///
/// Construction never fails: a transport that cannot even be started still
/// yields a client whose calls report that reason, which keeps the failure
/// handling in one place instead of two.
pub struct McpClient {
    /// `Err` only when the dispatcher thread could not be created.
    session: Result<McpSession, String>,
    /// The configured server name, used in every error message and in the
    /// `mcp__<server>__<tool>` namespace.
    pub server_name: String,
    timeouts: ServerTimeouts,
    negotiated: Option<String>,
    /// The server's declared capabilities from `initialize`.
    capabilities: Value,
    /// Literal server instructions from `initialize` (blank = absent).
    instructions: Option<String>,
    /// The server's `serverInfo` object from `initialize`.
    server_info: Value,
}

impl McpClient {
    /// Wrap `transport` with the default [`ServerTimeouts`].
    pub fn new(transport: Box<dyn Transport>, server_name: impl Into<String>) -> Self {
        Self::with_timeouts(transport, server_name, ServerTimeouts::default())
    }

    /// Wrap `transport` with explicit per-server deadlines.
    pub fn with_timeouts(
        transport: Box<dyn Transport>,
        server_name: impl Into<String>,
        timeouts: ServerTimeouts,
    ) -> Self {
        let server_name = server_name.into();
        let session = McpSession::new(transport, &server_name, timeouts).map_err(|e| e.to_string());
        Self {
            session,
            server_name,
            timeouts,
            negotiated: None,
            capabilities: json!({}),
            instructions: None,
            server_info: json!({}),
        }
    }

    /// This client's deadlines.
    pub fn timeouts(&self) -> ServerTimeouts {
        self.timeouts
    }

    /// The revision the handshake settled on, once [`McpClient::initialize`] ran.
    pub fn negotiated_version(&self) -> Option<&str> {
        self.negotiated.as_deref()
    }

    /// The live session, or the reason it could not be created.
    fn session(&self) -> anyhow::Result<&McpSession> {
        self.session.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
    }

    /// Perform the MCP handshake: `initialize`, check the revision,
    /// `notifications/initialized`.
    ///
    /// The revision check is the point: a server that answers with a revision this
    /// client cannot drive is refused here, with both revisions named, instead of
    /// failing later on a method or field it does not recognise.
    pub fn initialize(&mut self) -> anyhow::Result<Value> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "clientInfo": { "name": "close-agent", "version": close_core::CORE_VERSION }
        });
        let response = self
            .session()?
            .request("initialize", Some(params), self.timeouts.handshake)?;

        let announced = response.get("protocolVersion").and_then(Value::as_str);
        let negotiation: Negotiation = protocol::negotiate(PROTOCOL_VERSION, announced)
            .map_err(|mismatch| anyhow::anyhow!("mcp({}): {mismatch}", self.server_name))?;
        if negotiation.is_downgrade() {
            tracing::warn!(
                server = %self.server_name,
                negotiated = negotiation.version(),
                offered = PROTOCOL_VERSION,
                "mcp: the server speaks an older protocol revision; continuing on its revision"
            );
        }
        let version = negotiation.version().to_string();
        {
            let session = self.session()?;
            // Queued before the notification, so every later request states the
            // revision the server actually agreed to.
            session.set_protocol_version(&version);
            session.notify("notifications/initialized", None)?;
        }
        self.negotiated = Some(version);
        if let Some(caps) = response.get("capabilities") {
            self.capabilities = caps.clone();
        }
        self.instructions = response
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.server_info = response.get("serverInfo").cloned().unwrap_or_else(|| json!({}));
        Ok(response)
    }

    /// The server's declared capabilities (empty object before initialize).
    pub fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    /// Literal server instructions published in `initialize`, if non-blank.
    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    /// The server's `serverInfo` object (empty before initialize).
    pub fn server_info(&self) -> &Value {
        &self.server_info
    }

    /// True when the server declared `capabilities.<name>` as an object.
    pub fn supports(&self, capability: &str) -> bool {
        self.capabilities
            .get(capability)
            .map(|v| !v.is_null())
            .unwrap_or(false)
    }

    /// True when the server declared MCP `resources` support.
    pub fn supports_resources(&self) -> bool {
        self.supports("resources")
    }

    /// `resources/list` with optional pagination cursor.
    ///
    /// A server that did not declare the `resources` capability answers an
    /// empty page WITHOUT contacting the server (the MCP SDK fallback in other
    /// clients writes a diagnostic to stdout, which would corrupt a stdio
    /// transport carrying JSON-RPC).
    pub fn list_resources(&mut self, cursor: Option<&str>) -> anyhow::Result<Value> {
        if !self.supports_resources() {
            return Ok(json!({ "resources": [] }));
        }
        let params = match cursor {
            Some(c) if !c.is_empty() => Some(json!({ "cursor": c })),
            _ => None,
        };
        let response = self.request_with_reinit("resources/list", params)?;
        if !response.is_object() {
            anyhow::bail!("mcp({}): resources/list returned no result object", self.server_name);
        }
        Ok(response)
    }

    /// `resources/templates/list` with optional pagination cursor.
    pub fn list_resource_templates(&mut self, cursor: Option<&str>) -> anyhow::Result<Value> {
        if !self.supports_resources() {
            return Ok(json!({ "resourceTemplates": [] }));
        }
        let params = match cursor {
            Some(c) if !c.is_empty() => Some(json!({ "cursor": c })),
            _ => None,
        };
        let response = self.request_with_reinit("resources/templates/list", params)?;
        if !response.is_object() {
            anyhow::bail!(
                "mcp({}): resources/templates/list returned no result object",
                self.server_name
            );
        }
        Ok(response)
    }

    /// `resources/read` for one URI.
    pub fn read_resource(&mut self, uri: &str) -> anyhow::Result<Value> {
        if !self.supports_resources() {
            anyhow::bail!(
                "mcp({}): the server does not advertise the resources capability",
                self.server_name
            );
        }
        if uri.trim().is_empty() {
            anyhow::bail!("mcp({}): read_resource needs a non-empty uri", self.server_name);
        }
        let response = self
            .request_with_reinit("resources/read", Some(json!({ "uri": uri.trim() })))?;
        if !response.is_object() {
            anyhow::bail!("mcp({}): resources/read returned no result object", self.server_name);
        }
        if let Some(err) = response.get("error") {
            anyhow::bail!("mcp({}): resources/read failed: {err}", self.server_name);
        }
        Ok(response)
    }

    /// Collect every page of one list method into `items`.
    ///
    /// `list_method` names the array field: `resources`, `resourceTemplates`
    /// or `tools`. `page_limit` caps the number of pages (default 64) so a
    /// broken server that echoes cursors forever cannot loop us.
    fn collect_pages(
        &mut self,
        method: &str,
        field: &str,
        mut cursor: Option<String>,
        page_limit: usize,
    ) -> anyhow::Result<Vec<Value>> {
        let mut items = Vec::new();
        for _ in 0..page_limit {
            let params = cursor.as_ref().filter(|c| !c.is_empty()).map(|c| json!({ "cursor": c }));
            let response = self.request_with_reinit(method, params)?;
            if let Some(arr) = response.get(field).and_then(Value::as_array) {
                items.extend(arr.iter().cloned());
            }
            let next = response
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_string);
            match next {
                Some(n) if Some(n.as_str()) != cursor.as_deref() => cursor = Some(n),
                _ => return Ok(items),
            }
        }
        Ok(items)
    }

    /// Every resource across all pages.
    pub fn list_all_resources(&mut self) -> anyhow::Result<Vec<Value>> {
        if !self.supports_resources() {
            return Ok(Vec::new());
        }
        self.collect_pages("resources/list", "resources", None, 64)
    }

    /// Every resource template across all pages.
    pub fn list_all_resource_templates(&mut self) -> anyhow::Result<Vec<Value>> {
        if !self.supports_resources() {
            return Ok(Vec::new());
        }
        self.collect_pages("resources/templates/list", "resourceTemplates", None, 64)
    }

    /// `tools/list` as model-facing definitions.
    ///
    /// Entries without a name are dropped: an unnamed tool cannot be registered
    /// or called, so surfacing it would only produce a tool that always fails.
    /// One request, re-establishing the MCP session once if the server says it
    /// has forgotten us.
    ///
    /// Streamable HTTP is the only transport that can answer this way: a
    /// `404`/`410` on a session-bearing request means the session is gone, and
    /// the transport has already cleared its id. Retrying without a fresh
    /// `initialize` would POST as an anonymous client forever, so without this
    /// the session stayed dead for the rest of the turn (MCP-005).
    fn request_with_reinit(&mut self, method: &str, params: Option<Value>) -> anyhow::Result<Value> {
        let timeout = self.timeouts.request;
        let first = self.session()?.request(method, params.clone(), timeout);
        match first {
            Err(e) if crate::transport::is_session_expired(&format!("{e:#}")) => {
                tracing::warn!(
                    server = %self.server_name,
                    method,
                    "mcp: the server forgot this session; re-initializing once"
                );
                self.initialize()?;
                if method == "tools/call" {
                    // Same rule as SSE (MCP-009): a 404/410 does not prove the
                    // handler never ran, and replaying a side-effecting call
                    // (write file, run command) could execute it twice. The
                    // fresh session is ready; the caller decides whether to
                    // retry.
                    anyhow::bail!(
                        "mcp({}): 'tools/call' was not replayed after the server forgot the session (MCP-009); the session was re-initialized — retry the call explicitly: {e:#}",
                        self.server_name
                    );
                }
                self.session()?.request(method, params, timeout)
            }
            other => other,
        }
    }

    pub fn list_tools(&mut self) -> anyhow::Result<Vec<McpToolDef>> {
        let response = self.request_with_reinit("tools/list", None)?;
        let tools = response
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(tools
            .into_iter()
            .filter_map(|tool| {
                let name = tool.get("name").and_then(Value::as_str)?.trim().to_string();
                if name.is_empty() {
                    tracing::warn!(server = %self.server_name, "mcp: ignoring a tool with no name");
                    return None;
                }
                let description = tool
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_schema = tool
                    .get("inputSchema")
                    .cloned()
                    .filter(|schema| schema.is_object())
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                Some(McpToolDef { name, description, input_schema })
            })
            .collect())
    }

    /// `tools/call`, flattened to text.
    ///
    /// A result with `isError: true` is returned as an error: the tool ran and
    /// failed, which the caller must not mistake for a successful empty answer.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> anyhow::Result<String> {
        // On an expired session the client re-initializes but NEVER replays
        // tools/call: a 404/410 does not prove the handler did not run, so the
        // error is returned to the caller to retry explicitly (MCP-009).
        let response = self.request_with_reinit(
            "tools/call",
            Some(json!({ "name": name, "arguments": arguments })),
        )?;
        // A tools/call answer is a CallToolResult object. Null (or any non-object)
        // means the server did not answer the question that was asked; reporting
        // it as an empty successful answer would hide a broken server (MCP-001).
        if !response.is_object() {
            anyhow::bail!(
                "mcp tool '{name}' returned no result object (got {response}) - the call did not succeed"
            );
        }
        let is_error = response.get("isError").and_then(Value::as_bool).unwrap_or(false);
        let text = flatten_content(response.get("content"));
        if is_error {
            anyhow::bail!("mcp tool '{name}' error: {text}");
        }
        Ok(text)
    }
}

/// Join the `content` blocks of a `tools/call` result into one string.
///
/// Non-text blocks (images, resources) are rendered as their JSON so their
/// presence is visible instead of silently dropped.
fn flatten_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str).unwrap_or("").to_string()
                } else {
                    serde_json::to_string(item).unwrap_or_default()
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Transport;
    use serde_json::Value as Json;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// A transport whose server side is a closure running on its own thread.
    struct Fake {
        inbound: Receiver<String>,
        outbound: Sender<String>,
        frames: Arc<Mutex<Vec<Json>>>,
        versions: Arc<Mutex<Vec<String>>>,
        /// (1-based send number, reason) for one write that must fail.
        fail_at: Option<(usize, String)>,
        sends: usize,
    }

    impl Transport for Fake {
        fn send_line(&mut self, line: &str) -> anyhow::Result<()> {
            self.sends += 1;
            if let Some((at, reason)) = &self.fail_at {
                if self.sends == *at {
                    return Err(anyhow::anyhow!("{reason}"));
                }
            }
            if let Ok(value) = serde_json::from_str::<Json>(line) {
                self.frames.lock().unwrap().push(value);
            }
            self.outbound
                .send(line.to_string())
                .map_err(|_| anyhow::anyhow!("the fake server stopped"))
        }
        fn recv_line(&mut self) -> anyhow::Result<Option<String>> {
            self.recv_line_timeout(Duration::from_secs(5))
        }
        fn recv_line_timeout(&mut self, timeout: Duration) -> anyhow::Result<Option<String>> {
            match self.inbound.recv_timeout(timeout) {
                Ok(line) => Ok(Some(line)),
                Err(RecvTimeoutError::Timeout) => {
                    Err(crate::transport::TransportError::timeout(timeout).into())
                }
                Err(RecvTimeoutError::Disconnected) => Ok(None),
            }
        }
        fn set_protocol_version(&mut self, version: &str) {
            self.versions.lock().unwrap().push(version.to_string());
        }
    }

    struct Harness {
        client: McpClient,
        frames: Arc<Mutex<Vec<Json>>>,
        versions: Arc<Mutex<Vec<String>>>,
    }

    /// Start a fake server that answers each request with `answer`, echoing the
    /// request id. `None` means "no reply" (a notification, or a mute server).
    fn harness(answer: impl Fn(&Json) -> Option<Json> + Send + 'static) -> Harness {
        harness_with(None, answer)
    }

    /// Same fake server, but the `fail_at`-th outbound frame is rejected with
    /// `reason` instead of reaching the server.
    fn harness_with(
        fail_at: Option<(usize, String)>,
        answer: impl Fn(&Json) -> Option<Json> + Send + 'static,
    ) -> Harness {
        let (in_tx, in_rx) = channel::<String>();
        let (out_tx, out_rx) = channel::<String>();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let versions = Arc::new(Mutex::new(Vec::new()));
        std::thread::spawn(move || {
            while let Ok(line) = out_rx.recv() {
                let request: Json = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let Some(mut reply) = answer(&request) else { continue };
                reply["jsonrpc"] = json!("2.0");
                if let Some(id) = request.get("id") {
                    reply["id"] = id.clone();
                }
                if in_tx.send(reply.to_string()).is_err() {
                    return;
                }
            }
        });
        let transport = Fake {
            inbound: in_rx,
            outbound: out_tx,
            frames: Arc::clone(&frames),
            versions: Arc::clone(&versions),
            fail_at,
            sends: 0,
        };
        let timeouts = ServerTimeouts {
            handshake: Duration::from_secs(5),
            request: Duration::from_secs(5),
        };
        Harness {
            client: McpClient::with_timeouts(Box::new(transport), "fake", timeouts),
            frames,
            versions,
        }
    }

    fn method(request: &Json) -> &str {
        request.get("method").and_then(Json::as_str).unwrap_or("")
    }

    #[test]
    fn initialize_then_list_tools_send_the_documented_sequence() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "notifications/initialized" => None,
            "tools/list" => Some(json!({
                "result": { "tools": [ { "name": "read", "description": "d", "inputSchema": { "type": "object" } } ] }
            })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let tools = client.list_tools().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
        assert_eq!(client.negotiated_version(), Some(PROTOCOL_VERSION));

        let sent = h.frames.lock().unwrap();
        let methods: Vec<String> = sent
            .iter()
            .map(|f| f.get("method").and_then(Json::as_str).unwrap_or("").to_string())
            .collect();
        assert_eq!(methods, ["initialize", "notifications/initialized", "tools/list"]);
        assert!(sent[0].get("id").is_some(), "the handshake is a request");
        assert!(sent[1].get("id").is_none(), "the confirmation is a notification");
        assert_eq!(
            h.versions.lock().unwrap().as_slice(),
            [PROTOCOL_VERSION.to_string()],
            "the negotiated revision is applied to the transport"
        );
    }

    #[test]
    fn an_older_revision_is_accepted_and_recorded() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": "2024-11-05" } })),
            "tools/list" => Some(json!({ "result": { "tools": [] } })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().expect("an older supported revision is usable");
        assert_eq!(client.negotiated_version(), Some("2024-11-05"));
        assert_eq!(
            client.list_tools().unwrap().len(),
            0,
            "the session keeps working after a downgrade"
        );
        assert_eq!(h.versions.lock().unwrap().as_slice(), ["2024-11-05".to_string()]);
    }

    #[test]
    fn an_unknown_revision_is_refused_before_anything_else_is_sent() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": "1999-01-01" } })),
            _ => Some(json!({ "result": {} })),
        });
        let mut client = h.client;
        let err = client.initialize().unwrap_err().to_string();
        assert!(err.contains("1999-01-01"), "{err}");
        assert!(err.contains(PROTOCOL_VERSION), "{err}");
        let sent = h.frames.lock().unwrap();
        assert_eq!(sent.len(), 1, "nothing past initialize may be sent: {sent:?}");
        assert_eq!(client.negotiated_version(), None);
    }

    #[test]
    fn a_server_that_reports_no_revision_is_refused() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "capabilities": {} } })),
            _ => Some(json!({ "result": {} })),
        });
        let mut client = h.client;
        let err = client.initialize().unwrap_err().to_string();
        assert!(err.contains("no protocolVersion"), "{err}");
    }

    #[test]
    fn a_tool_that_reports_an_error_is_an_error_for_the_caller() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/call" => Some(json!({
                "result": { "content": [ { "type": "text", "text": "disk full" } ], "isError": true }
            })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let err = client.call_tool("write", json!({})).unwrap_err().to_string();
        assert!(err.contains("disk full"), "{err}");
    }

    /// MCP-009 (parity with SSE): an expired streamable-HTTP session is
    /// re-established once, but `tools/call` is NEVER replayed — the error goes
    /// back to the caller, because a side-effecting call may already have run.
    #[test]
    fn an_expired_session_is_reinitialized_without_replaying_tools_call() {
        let expired = format!(
            "mcp: the streamable HTTP {} (HTTP 404), so the client must initialize again",
            crate::transport::SESSION_EXPIRED_MARKER
        );
        // Sends: 1 initialize, 2 notifications/initialized, 3 the tools/call.
        let h = harness_with(Some((3, expired)), |request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/call" => Some(json!({ "result": { "content": [], "isError": false } })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let err = client
            .call_tool("read", json!({}))
            .expect_err("tools/call must not be replayed automatically")
            .to_string();
        assert!(err.contains("not replayed"), "{err}");
        assert!(err.contains("retry"), "the caller is told to retry: {err}");

        // notifications/initialized is queued on the outbox, so wait for the
        // dispatcher to flush the four frames before inspecting them.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let methods: Vec<String> = loop {
            let sent = h.frames.lock().unwrap();
            let methods: Vec<String> = sent
                .iter()
                .map(|f| f.get("method").and_then(Json::as_str).unwrap_or("").to_string())
                .collect();
            if methods.len() >= 4 || std::time::Instant::now() >= deadline {
                break methods;
            }
            drop(sent);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                "initialize",
                "notifications/initialized",
            ],
            "the session is re-established, then nothing is replayed: {methods:?}"
        );
        assert_eq!(client.negotiated_version(), Some(PROTOCOL_VERSION), "the re-handshake settles the revision again");
    }

    /// A session that is not expired is never re-initialized.
    #[test]
    fn an_ordinary_failure_is_not_retried() {
        let h = harness_with(Some((3, "mcp: the pipe broke".to_string())), |request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let err = client.call_tool("read", json!({})).unwrap_err().to_string();
        assert!(err.contains("pipe broke"), "{err}");
        let sent = h.frames.lock().unwrap();
        assert_eq!(sent.len(), 2, "only the handshake was delivered, nothing was retried: {sent:?}");
    }

    /// MCP-001: a reply with neither result nor error must never look like a
    /// successful empty answer - the caller has to be able to tell the call
    /// failed.
    #[test]
    fn a_reply_without_result_is_not_a_successful_call() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/call" => Some(json!({})),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let err = client.call_tool("read", json!({})).unwrap_err().to_string();
        assert!(err.contains("neither result nor error"), "{err}");
        assert!(err.contains("tools/call"), "the method must be named: {err}");
    }

    /// A CallToolResult is an object. A scalar means the server answered
    /// something that is not a call result, and it did not run the tool.
    #[test]
    fn a_scalar_call_result_is_an_error_not_an_empty_answer() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/call" => Some(json!({ "result": "done" })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let err = client.call_tool("read", json!({})).unwrap_err().to_string();
        assert!(err.contains("no result object"), "{err}");
        assert!(err.contains("did not succeed"), "{err}");
    }

    #[test]
    fn text_content_is_joined_and_structured_content_is_kept_visible() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/call" => Some(json!({
                "result": {
                    "content": [
                        { "type": "text", "text": "line one" },
                        { "type": "text", "text": "line two" },
                        { "type": "image", "mimeType": "image/png", "data": "AAA" }
                    ],
                    "isError": false
                }
            })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let out = client.call_tool("render", json!({})).unwrap();
        assert!(out.starts_with("line one\nline two\n"), "{out}");
        assert!(out.contains("image/png"), "structured blocks must not vanish: {out}");
    }

    #[test]
    fn a_tool_listed_without_a_name_is_skipped() {
        let h = harness(|request| match method(request) {
            "initialize" => Some(json!({ "result": { "protocolVersion": PROTOCOL_VERSION } })),
            "tools/list" => Some(json!({
                "result": { "tools": [ { "description": "noname" }, { "name": "ok" } ] }
            })),
            _ => None,
        });
        let mut client = h.client;
        client.initialize().unwrap();
        let tools = client.list_tools().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "ok");
        assert_eq!(
            tools[0].input_schema,
            json!({ "type": "object", "properties": {} }),
            "a missing schema falls back to an empty object schema"
        );
    }
}
