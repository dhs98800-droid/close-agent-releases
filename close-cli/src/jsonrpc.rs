//! Newline-delimited JSON-RPC 2.0 server over stdio (v3.2).
//!
//! Shared by `close sdk` (the reference sdk JSON-RPC runtime) and `close acp` (the
//! Agent Client Protocol bridge). One reader thread parses frames: requests are
//! dispatched to worker threads so a long `session/prompt` never blocks a
//! `session/cancel` notification or another session's request; notifications run
//! on the reader thread and must return quickly; responses resolve pending
//! server-to-client requests (ACP `session/request_permission`, SDK
//! `approval/request` and `user-question/ask`).
//!
//! Writing is serialized through one mutex and flushed per frame, so two worker
//! threads can never interleave half-lines.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

/// A JSON-RPC error object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self::new(-32700, message)
    }
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(-32600, message)
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(-32601, format!("method not found: {method}"))
    }
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(-32602, message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(-32603, message)
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "code": self.code, "message": self.message });
        if let Some(d) = &self.data {
            v["data"] = d.clone();
        }
        v
    }
}

impl From<anyhow::Error> for RpcError {
    fn from(e: anyhow::Error) -> Self {
        RpcError::internal(format!("{e:#}"))
    }
}

impl From<std::io::Error> for RpcError {
    fn from(e: std::io::Error) -> Self {
        RpcError::internal(format!("io error: {e}"))
    }
}

type Writer = Arc<std::sync::Mutex<Box<dyn Write + Send>>>;
type PendingMap = Arc<std::sync::Mutex<HashMap<String, mpsc::Sender<Result<Value, RpcError>>>>>;
/// Responses that arrived before their waiter was registered (a fast client
/// answering between two reader-loop frames).
type EarlyMap = Arc<std::sync::Mutex<HashMap<String, Result<Value, RpcError>>>>;

/// Peer surface handed to request handlers (notifications and server-initiated
/// requests back to the client).
#[derive(Clone)]
pub struct RpcContext {
    writer: Writer,
    pending: PendingMap,
    early: EarlyMap,
    next_id: Arc<AtomicU64>,
    exit_after_response: Arc<AtomicBool>,
}

impl RpcContext {
    fn write_frame(&self, frame: &Value) -> Result<(), RpcError> {
        let line = serde_json::to_string(frame)
            .map_err(|e| RpcError::internal(format!("serialize response: {e}")))?;
        let mut out = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        out.write_all(line.as_bytes())?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    }

    /// Send a notification (no id, no response expected).
    pub fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.write_frame(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
    }

    /// Send a request to the client and wait for its response.
    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        let seq = self.next_id.fetch_add(1, Ordering::SeqCst);
        let id = Value::String(format!("srv_{seq}"));
        let key = format!("\"srv_{seq}\"");
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), tx);
        if let Err(e) = self.write_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        })) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            return Err(e);
        }
        // A response could only race ahead of the waiter in pipelined input;
        // consume it if it did.
        let raced = self
            .early
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Some(result) = raced {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            return result;
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                Err(RpcError::internal(format!(
                    "client did not answer {method} within {}ms",
                    timeout.as_millis()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(RpcError::internal(format!("connection closed while waiting for {method}")))
            }
        }
    }

    /// Ask the server loop to exit after this request's response is written.
    pub fn exit_after_response(&self) {
        self.exit_after_response.store(true, Ordering::SeqCst);
    }
}

type RequestHandler = Arc<dyn Fn(&str, Value, &RpcContext) -> Result<Value, RpcError> + Send + Sync>;
type NotificationHandler = Arc<dyn Fn(&str, Value, &RpcContext) + Send + Sync>;

/// The JSON-RPC server loop.
pub struct RpcServer {
    reader: Box<dyn BufRead + Send>,
    ctx: RpcContext,
    on_request: RequestHandler,
    on_notification: NotificationHandler,
    on_eof: Arc<dyn Fn() + Send + Sync>,
    on_exit: Arc<dyn Fn() + Send + Sync>,
    active: Arc<AtomicUsize>,
    done: Arc<(std::sync::Mutex<usize>, std::sync::Condvar)>,
    eof_wait: Duration,
}

impl RpcServer {
    pub fn new(
        reader: Box<dyn BufRead + Send>,
        writer: Box<dyn Write + Send>,
        on_request: RequestHandler,
        on_notification: NotificationHandler,
    ) -> Self {
        Self {
            reader,
            ctx: RpcContext {
                writer: Arc::new(std::sync::Mutex::new(writer)),
                pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
                early: Arc::new(std::sync::Mutex::new(HashMap::new())),
                next_id: Arc::new(AtomicU64::new(1)),
                exit_after_response: Arc::new(AtomicBool::new(false)),
            },
            on_request,
            on_notification,
            on_eof: Arc::new(|| {}),
            on_exit: Arc::new(|| {}),
            active: Arc::new(AtomicUsize::new(0)),
            done: Arc::new((std::sync::Mutex::new(0), std::sync::Condvar::new())),
            eof_wait: Duration::from_secs(3),
        }
    }

    pub fn with_on_eof(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_eof = Arc::new(f);
        self
    }

    /// Called after the response to a request that invoked
    /// [RpcContext::exit_after_response] has been flushed.
    pub fn with_on_exit(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_exit = Arc::new(f);
        self
    }

    pub fn with_eof_wait(mut self, wait: Duration) -> Self {
        self.eof_wait = wait;
        self
    }

    /// Handle one parsed frame. Exposed for unit tests.
    pub fn handle_frame(&self, line: &str) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            // Malformed JSON: JSON-RPC parse error with null id.
            let _ = self.write_error(Value::Null, RpcError::parse_error("invalid JSON"));
            return;
        };
        let Some(obj) = message.as_object() else {
            let _ = self.write_error(Value::Null, RpcError::invalid_request("frame must be an object"));
            return;
        };
        let id = obj.get("id").cloned();
        let method = obj.get("method").and_then(|m| m.as_str()).map(str::to_string);
        let params = obj.get("params").cloned().unwrap_or(Value::Null);

        match (id, method) {
            (Some(id), Some(method)) => {
                // Incoming request. Dispatch on a worker thread.
                let ctx = self.ctx.clone();
                let handler = self.on_request.clone();
                let active = self.active.clone();
                let done = self.done.clone();
                active.fetch_add(1, Ordering::SeqCst);
                *done.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
                let exit_flag = ctx.exit_after_response.clone();
                let on_exit = self.on_exit.clone();
                let writer_ctx = ctx.clone();
                let id_worker = id.clone();
                let method_worker = method.clone();
                let active_worker = active.clone();
                let done_worker = done.clone();
                let spawned = std::thread::Builder::new()
                    .name(format!("rpc-{method}"))
                    .spawn(move || {
                        let result = handler(&method_worker, params, &ctx);
                        match result {
                            Ok(value) => {
                                let _ = writer_ctx.write_frame(&json!({
                                    "jsonrpc": "2.0",
                                    "id": id_worker,
                                    "result": value,
                                }));
                            }
                            Err(err) => {
                                let _ = writer_ctx.write_frame(&json!({
                                    "jsonrpc": "2.0",
                                    "id": id_worker,
                                    "error": err.to_json(),
                                }));
                            }
                        }
                        active_worker.fetch_sub(1, Ordering::SeqCst);
                        {
                            let mut n = done_worker.0.lock().unwrap_or_else(|e| e.into_inner());
                            *n = n.saturating_sub(1);
                            done_worker.1.notify_all();
                        }
                        if exit_flag.swap(false, Ordering::SeqCst) {
                            on_exit();
                        }
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let mut n = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
                    *n = n.saturating_sub(1);
                    let _ = self.write_error(id, RpcError::internal("could not spawn request worker"));
                }
            }
            (Some(id), None) => {
                // Response to a server->client request.
                if obj.get("error").is_some() {
                    let err_obj = obj.get("error").cloned().unwrap_or(Value::Null);
                    let code = err_obj.get("code").and_then(|c| c.as_i64()).unwrap_or(-32603);
                    let message = err_obj
                        .get("message")
                        .and_then(|m| m.as_str())
                        .unwrap_or("client error")
                        .to_string();
                    let data = err_obj.get("data").cloned();
                    let mut e = RpcError::new(code, message);
                    e.data = data;
                    self.resolve_pending(&id, Err(e));
                } else {
                    self.resolve_pending(&id, Ok(obj.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
            (None, Some(method)) => {
                let ctx = self.ctx.clone();
                (self.on_notification)(&method, params, &ctx);
            }
            (None, None) => {
                let _ = self.write_error(Value::Null, RpcError::invalid_request("frame has neither method nor id"));
            }
        }
    }

    fn resolve_pending(&self, id: &Value, value: Result<Value, RpcError>) {
        let key = serde_json::to_string(id).unwrap_or_else(|_| id.to_string());
        let tx = self
            .ctx
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Some(tx) = tx {
            let _ = tx.send(value);
        } else {
            self.ctx
                .early
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, value);
        }
    }

    fn write_error(&self, id: Value, err: RpcError) -> Result<(), RpcError> {
        self.ctx.write_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": err.to_json(),
        }))
    }

    /// Run until stdin closes, then call the EOF hook and wait (bounded) for
    /// in-flight request workers to settle.
    pub fn run(&mut self) {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    self.handle_frame(trimmed);
                }
                Err(_) => break,
            }
        }
        (self.on_eof)();
        // Wait for in-flight requests up to eof_wait.
        let deadline = std::time::Instant::now() + self.eof_wait;
        let mut n = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
        while *n > 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, timeout) = self
                .done
                .1
                .wait_timeout(n, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            n = guard;
            if timeout.timed_out() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn server_with(input: &str) -> (RpcServer, Arc<std::sync::Mutex<Vec<u8>>>) {
        let out = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer: Box<dyn Write + Send> = Box::new(SharedBuf(out.clone()));
        let mut s = RpcServer::new(
            Box::new(Cursor::new(input.as_bytes().to_vec())),
            writer,
            Arc::new(|method, params, _ctx| match method {
                "echo" => Ok(params),
                "fail" => Err(RpcError::invalid_params("bad params")),
                _ => Err(RpcError::method_not_found(method)),
            }),
            Arc::new(|_method, _params, _ctx| {}),
        );
        s = s.with_eof_wait(Duration::from_millis(500));
        (s, out)
    }

    fn lines(out: &Arc<std::sync::Mutex<Vec<u8>>>) -> Vec<Value> {
        String::from_utf8(out.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("valid json frame"))
            .collect()
    }

    #[test]
    fn dispatches_requests_errors_and_notifications() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"echo\",\"params\":{\"hi\":\"there\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"two\",\"method\":\"fail\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"missing\"}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"note\",\"params\":{}}\n",
        );
        let (mut s, out) = server_with(input);
        s.run();
        let frames = lines(&out);
        assert_eq!(frames.len(), 3, "{frames:?}");
        let by_id = |id: &Value| frames.iter().find(|f| &f["id"] == id).cloned().unwrap();
        assert_eq!(by_id(&json!(1))["result"]["hi"], "there");
        assert_eq!(by_id(&json!("two"))["error"]["code"], -32602);
        assert_eq!(by_id(&json!(3))["error"]["code"], -32601);
    }

    #[test]
    fn malformed_json_gets_parse_error_and_bad_frame_invalid_request() {
        let input = "not json\n[1,2]\n";
        let (mut s, out) = server_with(input);
        s.run();
        let frames = lines(&out);
        assert_eq!(frames[0]["error"]["code"], -32700);
        assert_eq!(frames[1]["error"]["code"], -32600);
        assert_eq!(frames[0]["jsonrpc"], "2.0");
    }

    #[test]
    fn notification_handler_runs_and_no_response_is_written() {
        let out = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen2 = seen.clone();
        let mut s = RpcServer::new(
            Box::new(Cursor::new(b"{\"jsonrpc\":\"2.0\",\"method\":\"cancelled\",\"params\":{\"id\":\"s1\"}}\n".to_vec())),
            Box::new(SharedBuf(out.clone())),
            Arc::new(|_m, _p, _c| Ok(Value::Null)),
            Arc::new(move |method, params, _c| {
                seen2
                    .lock()
                    .unwrap()
                    .push(format!("{method}:{}", params["id"].as_str().unwrap_or("")));
            }),
        );
        s.run();
        assert_eq!(seen.lock().unwrap().as_slice(), ["cancelled:s1"]);
        assert!(lines(&out).is_empty());
    }

    #[test]
    fn server_initiated_request_gets_client_response() {
        let out = Arc::new(std::sync::Mutex::new(Vec::new()));
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"outer\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"srv_1\",\"result\":{\"ok\":true}}\n",
        );
        let mut s = RpcServer::new(
            Box::new(Cursor::new(input.as_bytes().to_vec())),
            Box::new(SharedBuf(out.clone())),
            Arc::new(move |_m, _p, ctx| {
                let answer = ctx.request("client/ask", json!({"q": 1}), Duration::from_millis(1000))?;
                Ok(json!({"got": answer}))
            }),
            Arc::new(|_m, _p, _c| {}),
        );
        s = s.with_eof_wait(Duration::from_millis(1500));
        s.run();
        let frames = lines(&out);
        assert!(
            frames.iter().any(|f| f.get("method") == Some(&json!("client/ask")) && f["id"] == json!("srv_1")),
            "server request frame missing: {frames:?}"
        );
        let reply = frames.iter().find(|f| f["id"] == json!(1)).expect("outer reply");
        assert_eq!(reply["result"]["got"]["ok"], true, "{reply}");
    }
}
