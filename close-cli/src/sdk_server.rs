//! `close sdk`: JSON-RPC 2.0 runtime for the TypeScript/Python SDKs (v3.2).
//!
//! Wire contract aligned with Agent Runtime `packages/sdk/protocol`:
//! `initialize`, `session/prompt`, `session/query`, `session/resume`,
//! `session/wait`, `session/working-directory/get`, `session/working-directory/set`,
//! `shutdown`; notifications `session.event`, `session.status`,
//! `session.query.completed`, `user-question.cancelled`; server-to-client
//! requests `approval/request` and `user-question/ask`.
//!
//! Every turn runs through [`crate::headless::run_turn`], so the SDK shares the
//! CLI's tool surface, SQLite transcript, provider adapters and structured
//! persistence. Prompts return a durable enqueue receipt immediately; turns on
//! one session execute in FIFO order on a per-session worker.

use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::headless::{self, ProviderOverrides, RunEvent, SessionTarget, TurnOptions};
use crate::jsonrpc::{RpcContext, RpcError, RpcServer};

const SERVER_NAME: &str = "close-agent-sdk-runtime";

#[derive(Clone, Debug)]
struct SdkConfig {
    cwd: String,
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
    /// v4.0.4: `initialize.params.maxTokens` was validated and then dropped;
    /// it now travels into every turn as the per-request output cap.
    max_tokens: Option<u32>,
    approval_requests: bool,
    user_questions: bool,
}

impl Default for SdkConfig {
    fn default() -> Self {
        Self {
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string()),
            provider: "auto".to_string(),
            model: String::new(),
            reasoning_effort: None,
            max_tokens: None,
            approval_requests: false,
            user_questions: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum JobKind {
    Prompt,
    Query,
}

#[derive(Clone, Debug)]
struct QueuedJob {
    turn_id: String,
    message_id: String,
    prompt: String,
    kind: JobKind,
    schema: Option<Value>,
}

struct SessionInner {
    queue: VecDeque<QueuedJob>,
    running: bool,
    closed: bool,
    cancel: Option<Arc<AtomicBool>>,
    waiters: Vec<std::sync::mpsc::Sender<()>>,
    seq: u64,
}

struct SessionHandle {
    id: String,
    cwd: Mutex<String>,
    inner: Mutex<SessionInner>,
    cv: Condvar,
    worker_started: AtomicBool,
    model_override: Mutex<Option<String>>,
}

impl SessionHandle {
    fn new(id: String, cwd: String) -> Self {
        Self {
            id,
            cwd: Mutex::new(cwd),
            inner: Mutex::new(SessionInner {
                queue: VecDeque::new(),
                running: false,
                closed: false,
                cancel: None,
                waiters: Vec::new(),
                seq: 0,
            }),
            cv: Condvar::new(),
            worker_started: AtomicBool::new(false),
            model_override: Mutex::new(None),
        }
    }

    fn next_seq(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.seq += 1;
        inner.seq
    }

    fn is_active(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.running || !inner.queue.is_empty() || self.worker_started.load(Ordering::SeqCst)
    }

    fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        while inner.running || !inner.queue.is_empty() {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(inner, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
        true
    }

    fn cancel_current(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = &inner.cancel {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }
}

struct SdkState {
    cfg: Mutex<SdkConfig>,
    ctx: Mutex<Option<RpcContext>>,
    sessions: Mutex<HashMap<String, Arc<SessionHandle>>>,
    started: std::time::Instant,
    shutdown: AtomicBool,
}

impl SdkState {
    fn ctx(&self) -> Option<RpcContext> {
        self.ctx.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn set_ctx(&self, ctx: &RpcContext) {
        let mut g = self.ctx.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(ctx.clone());
        }
    }
    fn notify(&self, method: &str, params: Value) {
        if let Some(ctx) = self.ctx() {
            let _ = ctx.notify(method, params);
        }
    }
    fn session(&self, id: &str) -> Option<Arc<SessionHandle>> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
    fn ensure_session(&self, id: &str) -> Arc<SessionHandle> {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = map.get(id) {
            return h.clone();
        }
        let cwd = self.cfg.lock().unwrap_or_else(|e| e.into_inner()).cwd.clone();
        let handle = Arc::new(SessionHandle::new(id.to_string(), cwd));
        map.insert(id.to_string(), handle.clone());
        handle
    }
    fn emit_event(&self, handle: &SessionHandle, event_type: &str, mut fields: Value) {
        let seq = handle.next_seq();
        if let Some(obj) = fields.as_object_mut() {
            obj.insert("type".to_string(), json!(event_type));
            obj.insert("seq".to_string(), json!(seq));
            obj.insert("sessionId".to_string(), json!(handle.id));
        }
        self.notify(
            "session.event",
            json!({ "sessionId": handle.id, "event": fields }),
        );
    }
    fn emit_status(&self, handle: &SessionHandle, status: &str) {
        self.notify(
            "session.status",
            json!({ "sessionId": handle.id, "status": status }),
        );
    }
}

/// Entry point of `close sdk`.
pub fn run() -> anyhow::Result<()> {
    let state = Arc::new(SdkState {
        cfg: Mutex::new(SdkConfig::default()),
        ctx: Mutex::new(None),
        sessions: Mutex::new(HashMap::new()),
        started: std::time::Instant::now(),
        shutdown: AtomicBool::new(false),
    });
    let state_req = state.clone();
    let state_note = state.clone();

    let on_request: Arc<dyn Fn(&str, Value, &RpcContext) -> Result<Value, RpcError> + Send + Sync> =
        Arc::new(move |method, params, ctx| {
            state_req.set_ctx(ctx);
            dispatch(&state_req, method, params, ctx)
        });
    let on_notification: Arc<dyn Fn(&str, Value, &RpcContext) + Send + Sync> =
        Arc::new(move |_method, _params, ctx| {
            state_note.set_ctx(ctx);
        });
    let eof_state = state.clone();
    let exit_state = state.clone();
    let mut server = RpcServer::new(
        Box::new(BufReader::new(std::io::stdin())),
        Box::new(std::io::stdout()),
        on_request,
        on_notification,
    )
    .with_on_eof(move || {
        eof_state.shutdown.store(true, Ordering::SeqCst);
        cancel_all(&eof_state);
    })
    .with_on_exit(move || {
        cancel_all(&exit_state);
        let _ = std::io::stdout().flush();
        std::process::exit(0);
    })
    .with_eof_wait(Duration::from_secs(2));
    server.run();
    cancel_all(&state);
    Ok(())
}

fn cancel_all(state: &Arc<SdkState>) {
    let handles: Vec<Arc<SessionHandle>> = state
        .sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    for h in handles {
        h.cancel_current();
    }
}

fn parse_content_blocks(params: &Value) -> Result<String, RpcError> {
    let blocks = params
        .get("contentBlocks")
        .and_then(|b| b.as_array())
        .ok_or_else(|| RpcError::invalid_params("contentBlocks must be an array"))?;
    let mut text = String::new();
    for block in blocks {
        match block.get("type").and_then(|t| t.as_str()) {
            Some("text") => {
                let t = block
                    .get("text")
                    .and_then(|t| t.as_str())
                    .ok_or_else(|| RpcError::invalid_params("text block needs a string text"))?;
                text.push_str(t);
            }
            Some("resource_link") => {
                let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("resource");
                let uri = block.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                text.push_str(&format!("\n[resource_link name={name:?} uri={uri:?}]\n"));
            }
            Some(other) => {
                return Err(RpcError::invalid_params(format!(
                    "unsupported content block type '{other}' (close sdk supports text and resource_link)"
                )));
            }
            None => return Err(RpcError::invalid_params("content block needs a type")),
        }
    }
    if text.trim().is_empty() {
        return Err(RpcError::invalid_params("prompt content is empty"));
    }
    Ok(text)
}

fn session_id_param(params: &Value) -> Result<String, RpcError> {
    params
        .get("sessionId")
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RpcError::invalid_params("sessionId must be a non-empty string"))
}

fn dispatch(state: &Arc<SdkState>, method: &str, params: Value, ctx: &RpcContext) -> Result<Value, RpcError> {
    match method {
        "initialize" => initialize(state, params),
        "session/prompt" => session_prompt(state, params, ctx, false),
        "session/query" => session_query(state, params, ctx),
        "session/resume" => session_resume(state, params),
        "session/wait" => session_wait(state, params),
        "session/working-directory/get" => working_dir_get(state, params),
        "session/working-directory/set" => working_dir_set(state, params),
        "shutdown" => {
            state.shutdown.store(true, Ordering::SeqCst);
            cancel_all(state);
            let deadline = std::time::Instant::now() + Duration::from_millis(1500);
            loop {
                let handles: Vec<Arc<SessionHandle>> = state
                    .sessions
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .cloned()
                    .collect();
                let any_active = handles.iter().any(|h| h.is_active());
                if !any_active || std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            ctx.exit_after_response();
            Ok(json!({}))
        }
        other => Err(RpcError::method_not_found(other)),
    }
}

fn initialize(state: &Arc<SdkState>, params: Value) -> Result<Value, RpcError> {
    let obj = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("initialize params must be an object"))?;
    let cwd = obj
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        });
    let cwd_path = PathBuf::from(&cwd);
    let canonical = std::fs::canonicalize(&cwd_path)
        .map_err(|e| RpcError::invalid_params(format!("cwd is not an accessible directory: {e}")))?;
    if !canonical.is_dir() {
        return Err(RpcError::invalid_params("cwd must be a directory"));
    }
    let provider = obj
        .get("provider")
        .and_then(|v| v.as_str())
        .filter(|p| !p.trim().is_empty())
        .unwrap_or("auto")
        .to_string();
    let model = obj
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let effort = match obj.get("reasoningEffort").and_then(|v| v.as_str()) {
        None => None,
        Some(raw) => {
            let lower = raw.trim().to_ascii_lowercase();
            if lower == "off" || lower == "none" {
                Some("off".to_string())
            } else if close_core::config::ReasoningEffort::parse(&lower).is_some() {
                Some(lower)
            } else {
                return Err(RpcError::invalid_params(format!(
                    "unknown reasoningEffort '{raw}': expected off, low, medium, high or max"
                )));
            }
        }
    };
    let max_tokens = match obj.get("maxTokens") {
        None | Some(Value::Null) => None,
        Some(mt) => match mt.as_u64() {
            Some(v) if v > 0 && v <= u32::MAX as u64 => Some(v as u32),
            _ => {
                return Err(RpcError::invalid_params(
                    "maxTokens must be a positive integer that fits in 32 bits",
                ))
            }
        },
    };
    let approval_requests = obj.get("approvalRequests").and_then(|v| v.as_bool()).unwrap_or(false);
    let user_questions = obj
        .get("capabilities")
        .and_then(|c| c.get("userQuestions"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    {
        let mut cfg = state.cfg.lock().unwrap_or_else(|e| e.into_inner());
        *cfg = SdkConfig {
            cwd: canonical.to_string_lossy().to_string(),
            provider,
            model,
            reasoning_effort: effort,
            max_tokens,
            approval_requests,
            user_questions,
        };
    }
    Ok(json!({
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION"),
        }
    }))
}

fn spawn_worker_if_needed(state: &Arc<SdkState>, handle: &Arc<SessionHandle>) {
    if handle.worker_started.swap(true, Ordering::SeqCst) {
        return;
    }
    let state = state.clone();
    let handle = handle.clone();
    let name = format!("sdk-session-{}", &handle.id[..handle.id.len().min(8)]);
    let _ = std::thread::Builder::new().name(name).spawn(move || {
        worker_loop(state, handle);
    });
}

fn worker_loop(state: Arc<SdkState>, handle: Arc<SessionHandle>) {
    loop {
        let job = {
            let mut inner = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            while inner.queue.is_empty() && !inner.closed {
                inner = handle.cv.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
            if inner.closed {
                break;
            }
            let job = inner.queue.pop_front().unwrap();
            inner.running = true;
            inner.cancel = Some(Arc::new(AtomicBool::new(false)));
            job
        };
        let cancel = {
            let inner = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.cancel.clone().unwrap_or_else(|| Arc::new(AtomicBool::new(false)))
        };
        run_job(&state, &handle, &job, cancel);
        {
            let mut inner = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.running = false;
            inner.cancel = None;
            let waiters: Vec<_> = inner.waiters.drain(..).collect();
            drop(inner);
            for w in waiters {
                let _ = w.send(());
            }
            handle.cv.notify_all();
        }
        if state.shutdown.load(Ordering::SeqCst) {
            // Keep draining already queued jobs only if not cancelled; shutdown
            // cancels the running turn and lets the queue finish/cancel below.
        }
    }
}

fn run_job(state: &Arc<SdkState>, handle: &Arc<SessionHandle>, job: &QueuedJob, cancel: Arc<AtomicBool>) {
    let cfg = state.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let cwd = handle.cwd.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let model_override = handle.model_override.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let model = model_override.unwrap_or_else(|| cfg.model.clone());

    // v4.0.4: an explicit effort (including "off") overrides the user's
    // config; an absent effort leaves the profile/[model] setting in force.
    let (reasoning, effort, reasoning_explicit) = match cfg.reasoning_effort.as_deref() {
        None => (false, None, false),
        Some("off") | Some("none") => (false, None, true),
        Some(e) => (true, close_core::config::ReasoningEffort::parse(e), true),
    };

    state.emit_status(handle, "running");
    state.emit_event(
        handle,
        "turn/started",
        json!({ "turnId": job.turn_id, "cwd": cwd, "provider": cfg.provider, "model": model }),
    );
    if job.kind == JobKind::Prompt {
        state.emit_event(
            handle,
            "user/message",
            json!({
                "id": job.message_id,
                "turnId": job.turn_id,
                "content": [{"type": "text", "text": job.prompt}],
            }),
        );
    }

    // Approval router (one-shot request to the SDK client when enabled).
    let approval_router: Option<close_core::approval::ApprovalRouter> =
        if cfg.approval_requests {
            let state = state.clone();
            let session_id = handle.id.clone();
            let ctx_holder = state.ctx();
            Some(Arc::new(move |view: &close_core::approval::ApprovalView| {
                let Some(ctx) = ctx_holder.clone() else {
                    let _ = close_core::approval::resolve(
                        &view.approval_id,
                        close_core::approval::Decision::Unavailable,
                    );
                    return;
                };
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let wait_secs = view.expires_at.saturating_sub(now).clamp(5, 600);
                let params = json!({
                    "sessionId": session_id,
                    "toolName": view.tool,
                    "callId": view.tool_call_id,
                    "reason": format!("approval {} for {}", view.approval_id, view.tool),
                });
                let outcome = ctx
                    .request("approval/request", params, Duration::from_secs(wait_secs))
                    .ok()
                    .and_then(|v| v.get("outcome").and_then(|o| o.as_str()).map(str::to_string));
                let decision = match outcome.as_deref() {
                    Some("allowed-once") => close_core::approval::Decision::Approve,
                    Some("cancelled") => close_core::approval::Decision::Cancelled,
                    _ => close_core::approval::Decision::Deny,
                };
                let _ = close_core::approval::resolve(&view.approval_id, decision);
                let _ = state;
            }))
        } else {
            None
        };

    // ask_user router (server->client user-question/ask when advertised).
    let ask_router: Option<close_core::tools::ask_user::AskRouter> = if cfg.user_questions {
        let state = state.clone();
        let session_id = handle.id.clone();
        let request_seq = Arc::new(AtomicU64::new(1));
        Some(Arc::new(move |req: close_core::tools::ask_user::AskRequest| {
            let Some(ctx) = state.ctx() else {
                anyhow::bail!("no SDK client connection to ask the user");
            };
            let n = request_seq.fetch_add(1, Ordering::SeqCst);
            let request_id = format!("uq_{n}");
            let options: Vec<Value> = req
                .options
                .iter()
                .map(|o| json!({ "label": o }))
                .collect();
            let params = json!({
                "requestId": request_id,
                "sessionId": session_id,
                "questions": [{
                    "id": "question",
                    "question": req.question,
                    "options": options,
                }],
            });
            match ctx.request("user-question/ask", params, Duration::from_secs(600)) {
                Ok(v) => {
                    if v.get("cancelled").and_then(|c| c.as_bool()) == Some(true) {
                        let _ = ctx.notify(
                            "user-question.cancelled",
                            json!({ "requestId": request_id, "sessionId": session_id }),
                        );
                        anyhow::bail!("the user dismissed the question");
                    }
                    let answers = v.get("answers").and_then(|a| a.as_array());
                    if let Some(first) = answers.and_then(|a| a.first()) {
                        if let Some(custom) = first.get("custom").and_then(|c| c.as_str()) {
                            if !custom.trim().is_empty() {
                                return Ok(custom.to_string());
                            }
                        }
                        if let Some(sel) = first.get("selected").and_then(|s| s.as_array()) {
                            let joined = sel
                                .iter()
                                .filter_map(|v| v.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            if !joined.trim().is_empty() {
                                return Ok(joined);
                            }
                        }
                    }
                    if let Some(answer) = v.get("answer").and_then(|a| a.as_str()) {
                        return Ok(answer.to_string());
                    }
                    anyhow::bail!("user-question answer was empty")
                }
                Err(e) => {
                    let _ = ctx.notify(
                        "user-question.cancelled",
                        json!({ "requestId": request_id, "sessionId": session_id }),
                    );
                    anyhow::bail!("user question failed: {}", e.message);
                }
            }
        }))
    } else {
        None
    };

    let opts = TurnOptions {
        cwd: PathBuf::from(&cwd),
        task: job.prompt.clone(),
        session: SessionTarget::Ensure { id: handle.id.clone(), title: None },
        provider: cfg.provider.clone(),
        overrides: ProviderOverrides {
            wire: None,
            base_url: None,
            model: if model.is_empty() { None } else { Some(model.clone()) },
        },
        steps: 30,
        reasoning,
        reasoning_explicit,
        reasoning_effort: effort,
        max_tokens: cfg.max_tokens,
        trace: false,
        sandbox: None,
        intercept: None,
        add_dirs: Vec::new(),
        temperature: None,
        output_schema: job.schema.clone(),
        prompt_mode: close_core::atelier_prompts::PromptMode::Normal,
        turn_id: Some(job.turn_id.clone()),
        ask_router,
        approval_router,
        // v5.3.1: protocol front ends do not expose the worktree flag.
        worktree: None,
    };

    let state_emit = state.clone();
    let handle_emit = handle.clone();
    let turn_id = job.turn_id.clone();
    let job_kind = job.kind;
    let job_message_id = job.message_id.clone();
    let emit: Arc<dyn Fn(RunEvent) + Send + Sync> = Arc::new(move |ev| match ev {
        RunEvent::RunStarted { .. } => {}
        // v5.3.1: the worktree report goes out as its own event so an SDK
        // client can see where the turn's files live and what changed.
        RunEvent::WorktreeReport { path, branch, files, insertions, deletions, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "worktree/report",
                json!({
                    "turnId": turn_id,
                    "path": path,
                    "branch": branch,
                    "files": files,
                    "insertions": insertions,
                    "deletions": deletions,
                }),
            );
        }
        RunEvent::TextDelta { delta, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "assistant/delta",
                json!({ "turnId": turn_id, "text": delta }),
            );
        }
        RunEvent::ReasoningDelta { delta, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "reasoning/delta",
                json!({ "turnId": turn_id, "text": delta }),
            );
        }
        RunEvent::ToolStarted { call_id, name, args, .. } => {
            let parsed = serde_json::from_str::<Value>(&args).unwrap_or(Value::String(args.clone()));
            state_emit.emit_event(
                &handle_emit,
                "tool/call",
                json!({
                    "turnId": turn_id,
                    "callId": call_id,
                    "name": name,
                    "arguments": parsed,
                }),
            );
        }
        RunEvent::ToolFinished { call_id, name, status, ok, duration_ms, result, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "tool/result",
                json!({
                    "turnId": turn_id,
                    "callId": call_id,
                    "name": name,
                    "status": status,
                    "isError": !ok,
                    "durationMs": duration_ms,
                    "result": result,
                }),
            );
        }
        RunEvent::LoopEvent { event, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "loop/event",
                json!({ "turnId": turn_id, "event": event }),
            );
        }
        RunEvent::ModelRetry { attempt, max, .. } => {
            state_emit.emit_event(
                &handle_emit,
                "model/retry",
                json!({ "turnId": turn_id, "attempt": attempt, "max": max }),
            );
        }
        RunEvent::RunFinished {
            status,
            answer,
            error,
            structured,
            steps,
            model_calls,
            tool_calls,
            duration_ms,
            total_prompt_tokens,
            total_completion_tokens,
            cancelled,
            ..
        } => {
            if status == "error" {
                state_emit.emit_event(
                    &handle_emit,
                    "turn/error",
                    json!({
                        "turnId": turn_id,
                        "message": error.unwrap_or_default(),
                    }),
                );
            } else {
                let mut message = json!({
                    "turnId": turn_id,
                    "message": { "content": [{"type": "text", "text": answer}] },
                    "finishReason": status,
                    "steps": steps,
                    "modelCalls": model_calls,
                    "toolCalls": tool_calls,
                    "durationMs": duration_ms,
                    "usage": {
                        "promptTokens": total_prompt_tokens,
                        "completionTokens": total_completion_tokens,
                    },
                });
                if let Some(s) = &structured {
                    message["structured"] = s.clone();
                }
                state_emit.emit_event(&handle_emit, "assistant/message", message);
            }
            if job_kind == JobKind::Query {
                state_emit.notify(
                    "session.query.completed",
                    json!({
                        "sessionId": handle_emit.id,
                        "commandId": job_message_id,
                        "finalResponse": answer,
                        "finishReason": if cancelled { "cancelled" } else { status.as_str() },
                    }),
                );
            }
            state_emit.emit_event(
                &handle_emit,
                "turn/finished",
                json!({
                    "turnId": turn_id,
                    "status": status,
                    "cancelled": cancelled,
                }),
            );
        }
    });

    let outcome = headless::run_turn(&opts, emit, cancel);
    if let Err(e) = outcome {
        tracing::debug!(session = %handle.id, error = %e, "sdk turn failed");
    }
    state.emit_status(handle, "idle");
}

fn enqueue(
    state: &Arc<SdkState>,
    session_id: &str,
    prompt: String,
    kind: JobKind,
    schema: Option<Value>,
) -> (String, String) {
    let handle = state.ensure_session(session_id);
    spawn_worker_if_needed(state, &handle);
    let message_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
    let turn_id = format!("turn_{}", uuid::Uuid::new_v4().simple());
    let job = QueuedJob {
        turn_id: turn_id.clone(),
        message_id: message_id.clone(),
        prompt,
        kind,
        schema,
    };
    {
        let mut inner = handle.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.queue.push_back(job);
        handle.cv.notify_all();
    }
    (message_id, turn_id)
}

fn session_prompt(
    state: &Arc<SdkState>,
    params: Value,
    _ctx: &RpcContext,
    is_query: bool,
) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    let text = parse_content_blocks(&params)?;
    let schema = params.get("outputSchema").cloned().filter(|v| !v.is_null());
    let (message_id, _turn_id) = enqueue(
        state,
        &session_id,
        text,
        if is_query { JobKind::Query } else { JobKind::Prompt },
        schema,
    );
    if is_query {
        Ok(json!({ "kind": "prompt", "messageId": message_id }))
    } else {
        Ok(json!({ "messageId": message_id }))
    }
}

fn execute_command(state: &Arc<SdkState>, session_id: &str, line: &str) -> Value {
    let trimmed = line.trim();
    let (name, args) = match trimmed.char_indices().find(|(_, c)| c.is_whitespace()) {
        Some((i, _)) => (
            trimmed[..i].trim_start_matches('/').to_string(),
            trimmed[i + 1..].trim().to_string(),
        ),
        None => (trimmed.trim_start_matches('/').to_string(), String::new()),
    };
    let command_id = format!("cmd_{}", uuid::Uuid::new_v4().simple());
    let handle = state.ensure_session(session_id);
    state.emit_event(
        &handle,
        "command/run",
        json!({
            "commandId": command_id,
            "name": name,
            "args": args,
            "source": { "kind": "user" },
        }),
    );
    let (kind, text) = match name.as_str() {
        "help" => (
            "success",
            "Commands: /help, /status, /model [name], /cwd [path]. Everything else is sent to the model.".to_string(),
        ),
        "status" => {
            let cfg = state.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let cwd = handle.cwd.lock().unwrap_or_else(|e| e.into_inner()).clone();
            (
                "success",
                format!(
                    "session={} provider={} model={} cwd={} running={}",
                    session_id,
                    cfg.provider,
                    if cfg.model.is_empty() { "(default)" } else { &cfg.model },
                    cwd,
                    handle.is_active()
                ),
            )
        }
        "model" => {
            if args.is_empty() {
                let cfg = state.cfg.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let current = handle
                    .model_override
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or(cfg.model);
                (
                    "success",
                    format!(
                        "model={}",
                        if current.is_empty() { "(default)" } else { &current }
                    ),
                )
            } else {
                *handle.model_override.lock().unwrap_or_else(|e| e.into_inner()) = Some(args.clone());
                ("success", format!("model set to {args}"))
            }
        }
        "cwd" => {
            if args.is_empty() {
                let cwd = handle.cwd.lock().unwrap_or_else(|e| e.into_inner()).clone();
                ("success", format!("cwd={cwd}"))
            } else {
                match std::fs::canonicalize(&args) {
                    Ok(p) if p.is_dir() => {
                        *handle.cwd.lock().unwrap_or_else(|e| e.into_inner()) =
                            p.to_string_lossy().to_string();
                        ("success", format!("cwd set to {}", p.display()))
                    }
                    Ok(_) => ("error", format!("{args} is not a directory")),
                    Err(e) => ("error", format!("cannot enter {args}: {e}")),
                }
            }
        }
        other => ("error", format!("unknown command /{other} (try /help)")),
    };
    state.emit_event(
        &handle,
        "command/done",
        json!({
            "commandId": command_id,
            "kind": kind,
            "text": text,
        }),
    );
    let execution = json!({
        "commandId": command_id,
        "result": { "kind": kind, "text": text },
    });
    state.notify(
        "session.query.completed",
        json!({
            "sessionId": session_id,
            "commandId": command_id,
            "finalResponse": text,
            "finishReason": "completed",
        }),
    );
    execution
}

fn session_query(
    state: &Arc<SdkState>,
    params: Value,
    ctx: &RpcContext,
) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    let text = parse_content_blocks(&params)?;
    let trimmed = text.trim();
    if trimmed.starts_with('/') && !trimmed.contains('\n') {
        let execution = execute_command(state, &session_id, trimmed);
        return Ok(json!({ "kind": "command", "execution": execution }));
    }
    let value = session_prompt(state, params, ctx, true)?;
    Ok(value)
}

fn session_resume(state: &Arc<SdkState>, params: Value) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    if let Some(permission) = params.get("permissionMode").and_then(|v| v.as_str()) {
        if !["read-only", "workspace-write", "danger-full-access"].contains(&permission) {
            return Err(RpcError::invalid_params(format!(
                "unknown permissionMode '{permission}'"
            )));
        }
    }
    {
        let map = state.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(&session_id).is_some_and(|h| h.is_active()) {
            return Err(RpcError::invalid_params(format!(
                "session is already active: {session_id}"
            )));
        }
    }
    let db = close_gui::db::Db::open().map_err(RpcError::from)?;
    let exists = db.session_exists(&session_id).map_err(RpcError::from)?;
    if !exists {
        return Err(RpcError::invalid_params(format!(
            "session is not resumable: {session_id}"
        )));
    }
    let handle = state.ensure_session(&session_id);
    spawn_worker_if_needed(state, &handle);
    Ok(json!({}))
}

fn session_wait(state: &Arc<SdkState>, params: Value) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    let handle = state.session(&session_id).ok_or_else(|| {
        RpcError::invalid_params(format!("unknown session: {session_id}"))
    })?;
    handle.wait_idle(Duration::from_secs(30 * 60));
    if handle.inner.lock().unwrap_or_else(|e| e.into_inner()).running {
        return Err(RpcError::internal("session did not settle within 30 minutes"));
    }
    Ok(json!({}))
}

fn working_dir_get(state: &Arc<SdkState>, params: Value) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    let handle = state.ensure_session(&session_id);
    let mut cwd = handle.cwd.lock().unwrap_or_else(|e| e.into_inner());
    if !PathBuf::from(cwd.as_str()).is_dir() {
        *cwd = state.cfg.lock().unwrap_or_else(|e| e.into_inner()).cwd.clone();
    }
    Ok(json!({ "cwd": cwd.clone() }))
}

fn working_dir_set(state: &Arc<SdkState>, params: Value) -> Result<Value, RpcError> {
    let session_id = session_id_param(&params)?;
    let path = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError::invalid_params("path must be a string"))?;
    let handle = state.ensure_session(&session_id);
    let current = handle.cwd.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let candidate = if PathBuf::from(path).is_absolute() {
        PathBuf::from(path)
    } else {
        PathBuf::from(&current).join(path)
    };
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|e| RpcError::invalid_params(format!("directory does not exist: {e}")))?;
    if !canonical.is_dir() {
        return Err(RpcError::invalid_params("path must be a directory"));
    }
    let shown = canonical.to_string_lossy().to_string();
    *handle.cwd.lock().unwrap_or_else(|e| e.into_inner()) = shown.clone();
    Ok(json!({ "cwd": shown }))
}
