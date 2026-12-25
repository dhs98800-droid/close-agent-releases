use super::*;

// ---------------------------------------------------------------------------
// SSE event stream
// ---------------------------------------------------------------------------

pub(super) async fn events(
    State(state): State<Arc<ServerState>>,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let rx = state.event_tx.subscribe();
    let stream = BroadcastStream::new(rx).map(|item| {
        let evt = match item {
            Ok(evt) => evt,
            Err(tokio_stream::wrappers::errors::BroadcastStreamRecvError::Lagged(n)) => {
                tracing::warn!(
                    lagged = n,
                    "SSE subscriber lagged, requesting history resync"
                );
                // P-fix: tell the frontend to reload persisted history (the DB
                // copy is complete) rather than sending a misleading "idle".
                AgentEvent::ResyncNeeded { task_id: None }
            }
        };
        Ok::<_, std::convert::Infallible>(
            Event::default().data(evt.to_sse_data_with_session(close_core::journal::task_session)),
        )
    });
    Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
}

/// The `lag` notice a subscriber that fell behind receives.
///
/// Deliberately NOT a `ServerMessage`: the app-server vocabulary has no tag for
/// "frames were dropped", and inventing one inside the protocol would change a
/// wire contract this crate does not own. A client that sees it must resync from
/// REST (`/api/history`).
pub fn lag_frame(missed: u64) -> String {
    serde_json::json!({
        "type": "lag",
        "missed": missed,
        "protocol_version": PROTOCOL_VERSION.to_string(),
    })
    .to_string()
}

/// The handshake frame: always the first thing an `/api/events` stream sends.
pub fn hello_frame(version: ProtocolVersion) -> String {
    serde_json::json!({
        "type": "hello",
        "protocol_version": version.to_string(),
        "server_version": env!("CARGO_PKG_VERSION"),
    })
    .to_string()
}

/// A protocol-level error frame (no turn, `seq` 0). The shape mirrors
/// `ServerMessage::Error` field for field; it is written by hand only so that a
/// serializer failure cannot leave the client with an empty stream.
pub(super) fn protocol_error_frame(code: &str, message: &str) -> String {
    serde_json::json!({
        "type": "error",
        "seq": 0,
        "code": code,
        "message": message,
        "retryable": false,
    })
    .to_string()
}

/// Build a `plan_updated` snapshot from the session's stored plan text.
///
/// The GUI's own stream only reports `[STEP_DONE:n]` markers; the wire wants the
/// whole list. Titles come from the plan the session persisted, list markers are
/// stripped, and each row's status follows the step the model just reported
/// (`<= step` finished, `step + 1` in progress, the rest pending).
pub fn plan_items_from_text(plan: &str, step: u32) -> Vec<PlanItem> {
    let mut items = Vec::new();
    for line in plan.lines() {
        let title = strip_plan_marker(line);
        if title.is_empty() {
            continue;
        }
        let position = items.len() as u32 + 1;
        let status = if position <= step {
            PlanStatus::Completed
        } else if position == step + 1 {
            PlanStatus::InProgress
        } else {
            PlanStatus::Pending
        };
        items.push(PlanItem {
            id: position.to_string(),
            title,
            status,
        });
    }
    items
}

/// One plan line without its bullet / numbering.
pub(super) fn strip_plan_marker(line: &str) -> String {
    let mut text = line.trim();
    for prefix in ["- [ ] ", "- [x] ", "* [ ] ", "* [x] ", "- ", "* "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
            break;
        }
    }
    let digits: String = text.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        let rest = &text[digits.len()..];
        if let Some(rest) = rest
            .strip_prefix('.')
            .or_else(|| rest.strip_prefix(')'))
            .or_else(|| rest.strip_prefix(':'))
        {
            text = rest.trim();
        }
    }
    text.to_string()
}

/// The session's plan text for a running turn, when one is recorded.
pub(super) fn active_plan_text(state: &ServerState, turn_id: &str) -> Option<String> {
    let session = close_core::journal::task_session(turn_id)?;
    state.db.active_plan(&session).ok().flatten()
}

/// The wire's end reason from the core loop's terminal string.
/// Map a loop's ending onto the terminal the UI shows.
///
/// v3.0 R3-B: the last arm used to be `_ => Terminal::Done`, so ANY ending this
/// function did not recognise was recorded as a finished turn. That is how a
/// turn that died on a provider error, a tool panic or an over-window request
/// came out looking completed. Only the literal "done" is Done now; anything
/// else is a failure that names the value it could not read.
pub fn terminal_from_loop(terminal: &str) -> Terminal {
    let raw = terminal.trim();
    match raw.to_ascii_lowercase().as_str() {
        "done" => Terminal::Done,
        "cancelled" | "canceled" => Terminal::Cancelled,
        "needs_input" | "needs-input" => Terminal::NeedsInput,
        "blocked" => Terminal::Blocked,
        "failed" => Terminal::Failed {
            stage: "loop".to_string(),
            cause: "the turn ended in a failure the loop did not classify".to_string(),
        },
        other => Terminal::Failed {
            stage: "loop".to_string(),
            cause: format!("unrecognised turn ending {other:?}"),
        },
    }
}

impl Default for ProtocolBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl ProtocolBridge {
    pub fn new() -> Self {
        Self::with_capacity(PROTOCOL_EVENTS_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let (tx, _keepalive) = broadcast::channel(capacity.max(1));
        Self {
            tx,
            turns: parking_lot::Mutex::new(TurnBookkeeping {
                seq: HashMap::new(),
                finished: std::collections::HashSet::new(),
                finished_order: std::collections::VecDeque::new(),
            }),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<str>> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Whether anybody is on the protocol stream.
    ///
    /// The tap checks this FIRST, so a process whose front end never opened
    /// `/api/events` pays one atomic read per event and nothing else: no
    /// translation, no serialization, no send.
    pub fn has_subscribers(&self) -> bool {
        self.tx.receiver_count() > 0
    }

    /// Publish one protocol message. Returns false when nobody is listening.
    ///
    /// v4.0.2: every turn-scoped frame is stamped with the conversation that
    /// owns the turn (the same task_id -> session lookup the legacy SSE stream
    /// has always used). The protocol stream is process-wide, so without this
    /// the client could not tell a Close worker's turn from the conversation on
    /// screen: every frame of every dispatched task read as an unknown turn and
    /// forced a full transcript reload, which is the Close-mode twitch.
    pub fn publish_message(&self, message: &ServerMessage) -> bool {
        if !self.has_subscribers() {
            return false;
        }
        match serde_json::to_value(message) {
            Ok(mut value) => {
                Self::attach_session_id(&mut value);
                match serde_json::to_string(&value) {
                    Ok(json) => self.publish_json(json),
                    Err(error) => {
                        tracing::warn!(%error, "protocol message failed to serialize");
                        false
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "protocol message failed to serialize");
                false
            }
        }
    }

    /// Add the owning conversation to a frame when it names a turn and does
    /// not already carry a session id. Additive optional field: a peer that
    /// does not know it ignores it, exactly like the legacy SSE envelope.
    pub(super) fn attach_session_id(value: &mut serde_json::Value) {
        let Some(object) = value.as_object_mut() else {
            return;
        };
        if object
            .get("session_id")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
        {
            return;
        }
        let Some(turn_id) = object
            .get("turn_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if let Some(session_id) = close_core::journal::task_session(turn_id) {
            if !session_id.trim().is_empty() {
                object.insert(
                    "session_id".to_string(),
                    serde_json::Value::String(session_id),
                );
            }
        }
    }

    /// Publish one already-serialized frame (the `lag` notice uses this).
    ///
    /// `broadcast::send` is non-blocking: a full ring is the slow subscriber's
    /// problem, never the publisher's.
    pub fn publish_json(&self, json: String) -> bool {
        if !self.has_subscribers() {
            return false;
        }
        self.tx.send(Arc::from(json)).is_ok()
    }

    pub fn publish_lag(&self, missed: u64) -> bool {
        self.publish_json(lag_frame(missed))
    }

    /// Every turn id this process has ever published is kept in `seq` and
    /// `finished`, and nothing evicted them: a long-running window grew both
    /// maps by one entry per turn, forever (v3.0.6, I-30). The turn ids are
    /// mined only while a turn is live plus the duplicate-ending window right
    /// after it, so a coarse ceiling is enough — and evicting FINISHED turns is
    /// safe because the client's history reload, not this map, is the authority
    /// for old turns. Live turns are never evicted: clearing the whole map used
    /// to reset a concurrent running turn's seq back to 1 (v3.0.11, audit P2-5).
    pub(super) const MAX_TRACKED_TURNS: usize = 4096;

    pub(super) fn next_seq(&self, turn_id: &str) -> u64 {
        let mut turns = self.turns.lock();
        if turns.seq.len() >= Self::MAX_TRACKED_TURNS && !turns.seq.contains_key(turn_id) {
            Self::evict_finished(&mut turns);
        }
        let next = turns.seq.entry(turn_id.to_string()).or_insert(0);
        *next = next.saturating_add(1);
        *next
    }

    /// Make room by dropping the OLDEST FINISHED turns only.
    ///
    /// A finished turn is no longer emitting events, so forgetting it is safe
    /// (the client's history reload is the authority for old turns). A live
    /// turn must keep its seq: evicting it would restart its stream at seq 1
    /// and break ordering for the subscriber. If every tracked turn is live we
    /// let the map grow past the ceiling rather than corrupt a running stream.
    pub(super) fn evict_finished(turns: &mut TurnBookkeeping) {
        while turns.seq.len() >= Self::MAX_TRACKED_TURNS {
            let Some(old) = turns.finished_order.pop_front() else {
                break;
            };
            turns.finished.remove(&old);
            turns.seq.remove(&old);
        }
        if turns.seq.len() >= Self::MAX_TRACKED_TURNS {
            tracing::debug!(
                turns = turns.seq.len(),
                "protocol bridge: every tracked turn is live; keeping their seq"
            );
        }
    }

    pub(super) fn reset_turn(&self, turn_id: &str) {
        let mut turns = self.turns.lock();
        turns.seq.remove(turn_id);
        turns.finished.remove(turn_id);
        turns.finished_order.retain(|id| id != turn_id);
    }

    /// True the first time this turn's ending is seen.
    pub(super) fn mark_finished(&self, turn_id: &str) -> bool {
        let mut turns = self.turns.lock();
        if !turns.finished.insert(turn_id.to_string()) {
            return false;
        }
        turns.finished_order.push_back(turn_id.to_string());
        true
    }

    /// Translate one event and publish it.
    pub(super) fn forward(&self, event: CoreEvent) -> Option<ServerMessage> {
        let message = close_core::app_server_bridge::map_event(&event)?;
        self.publish_message(&message);
        Some(message)
    }

    /// Dispatch one GUI event to the emission point that owns it.
    ///
    /// The five points the transport was asked for are all here:
    /// turn start/finish, tool start/finish, plan update and compaction. Text
    /// deltas ride along so the stream is a real transcript rather than a
    /// skeleton of lifecycle rows.
    pub(super) fn on_agent_event(&self, state: &ServerState, event: AgentEvent) {
        if !self.has_subscribers() {
            return;
        }
        match event {
            AgentEvent::StatusChanged {
                status,
                task_id: Some(turn_id),
            } if status == "running" => self.on_turn_started(state, &turn_id),
            AgentEvent::AssistantDelta { task_id, text } => self.on_text_delta(&task_id, &text),
            AgentEvent::ToolCallStarted {
                task_id,
                tool_call_id,
                name,
                args,
            } => self.on_tool_started(&task_id, &tool_call_id, &name, args),
            AgentEvent::ToolCallFinished {
                task_id,
                tool_call_id,
                name,
                status,
                output,
                error,
                duration_ms,
                ..
            } => self.on_tool_finished(
                &task_id,
                &tool_call_id,
                &name,
                &status,
                output.or(error),
                duration_ms,
            ),
            AgentEvent::PlanStepDone { task_id, step } => self.on_plan_step(state, &task_id, step),
            AgentEvent::ContextCompacted {
                task_id,
                step: _,
                tokens_before,
                tokens_after,
                kept,
                summarized,
                dropped,
                reason,
            } => {
                // v3.0.6 (I-11): the event says which turn compacted; the global
                // snapshot only knows the newest one.
                let turn_id = task_id.unwrap_or_default();
                if !turn_id.is_empty() {
                    self.on_context_compacted(
                        &turn_id,
                        tokens_before,
                        tokens_after,
                        kept,
                        summarized,
                        dropped,
                        &reason,
                    );
                }
            }
            AgentEvent::TurnOutcome {
                task_id, terminal, ..
            } => {
                let turn_id = task_id.unwrap_or_default();
                if !turn_id.is_empty() {
                    self.on_turn_finished(&turn_id, terminal_from_loop(&terminal));
                }
            }
            AgentEvent::AssistantDone { task_id } => {
                self.on_turn_finished(&task_id, Terminal::Done)
            }
            AgentEvent::Cancelled { task_id } => {
                self.on_turn_finished(&task_id, Terminal::Cancelled)
            }
            AgentEvent::Error { task_id, message } => self.on_error(task_id.as_deref(), &message),
            _ => {}
        }
    }

    /// Emission point: a turn began (the runtime's `status = running`).
    pub(super) fn on_turn_started(&self, state: &ServerState, turn_id: &str) {
        let mode = match state.snapshot.lock().mode.as_deref() {
            Some("plan") => WireMode::Plan,
            _ => WireMode::Do,
        };
        // A fresh turn owns seq 1 and a clean finished-set.
        self.reset_turn(turn_id);
        let seq = self.next_seq(turn_id);
        self.forward(CoreEvent::TurnStarted {
            turn_id: turn_id.to_string(),
            seq,
            mode,
        });
    }

    /// Emission point: assistant text (the runtime's streamed delta).
    pub(super) fn on_text_delta(&self, turn_id: &str, text: &str) {
        let seq = self.next_seq(turn_id);
        self.forward(CoreEvent::TextDelta {
            turn_id: turn_id.to_string(),
            seq,
            text: text.to_string(),
        });
    }

    /// Emission point: a tool call started (`with_tool_call_handler`).
    pub(super) fn on_tool_started(
        &self,
        turn_id: &str,
        call_id: &str,
        name: &str,
        arguments: serde_json::Value,
    ) {
        let seq = self.next_seq(turn_id);
        let call = close_core::tool::ToolCall {
            id: call_id.to_string(),
            name: name.to_string(),
            arguments,
        };
        self.forward(CoreEvent::ToolCallStarted {
            turn_id: turn_id.to_string(),
            seq,
            call,
        });
    }

    /// Emission point: a tool call finished (`with_tool_trace`).
    pub(super) fn on_tool_finished(
        &self,
        turn_id: &str,
        call_id: &str,
        name: &str,
        status: &str,
        output: Option<String>,
        duration_ms: Option<u64>,
    ) {
        let seq = self.next_seq(turn_id);
        let result = close_core::tool::ToolResult {
            call_id: call_id.to_string(),
            name: name.to_string(),
            success: status == "ok",
            output: output.unwrap_or_default(),
            duration_ms: duration_ms.unwrap_or(0),
        };
        self.forward(CoreEvent::ToolCallFinished {
            turn_id: turn_id.to_string(),
            seq,
            result,
            // The registry already timed the body; the loop's dispatch timing is
            // not on this event, so the registry's number is what ships.
            elapsed: None,
        });
    }

    /// Emission point: a plan step was reported done (`[STEP_DONE:n]`).
    pub(super) fn on_plan_step(&self, state: &ServerState, turn_id: &str, step: u32) {
        let Some(plan) = active_plan_text(state, turn_id) else {
            return;
        };
        let items = plan_items_from_text(&plan, step);
        if items.is_empty() {
            return;
        }
        let seq = self.next_seq(turn_id);
        self.forward(CoreEvent::PlanUpdated {
            turn_id: turn_id.to_string(),
            seq,
            items,
        });
    }

    /// Emission point: history was compacted (the loop's `context_compacted`).
    ///
    /// The GUI event counts MESSAGES (kept / summarized / dropped); the wire asks
    /// for token counts. What ships is the message totals, so the before/after
    /// ratio is at least truthful about what happened, and the rung is reported
    /// as the deletion that actually ran.
    /// The step number is on the GUI event (the row renders it); the wire
    /// protocol has no field for it, so it is not a parameter here.
    pub(super) fn on_context_compacted(
        &self,
        turn_id: &str,
        tokens_before: u64,
        tokens_after: u64,
        kept: u64,
        summarized: u64,
        dropped: u64,
        reason: &str,
    ) {
        let seq = self.next_seq(turn_id);
        let level = if dropped > 0 {
            Level::MiddleDeletion
        } else {
            Level::ProtectedSkeleton
        };
        // v3.0 R11-B3: the wire now carries the REAL token counts the loop
        // measured. It used to send message counts dressed up as tokens, which
        // made the before/after ratio a fiction.
        self.forward(CoreEvent::ContextCompacted {
            turn_id: turn_id.to_string(),
            seq,
            tokens_before: if tokens_before > 0 {
                tokens_before
            } else {
                // An older core reports no tokens; keep the old estimate then.
                kept.saturating_add(summarized).saturating_add(dropped)
            },
            tokens_after: if tokens_after > 0 { tokens_after } else { kept },
            level,
            reason: if reason.eq_ignore_ascii_case("manual") {
                CompactReason::Manual
            } else {
                CompactReason::Auto
            },
        });
    }

    /// Emission point: the turn ended (loop outcome, `assistant_done` or a cancel).
    pub(super) fn on_turn_finished(&self, turn_id: &str, terminal: Terminal) {
        if turn_id.trim().is_empty() {
            return;
        }
        if !self.mark_finished(turn_id) {
            return;
        }
        let seq = self.next_seq(turn_id);
        self.forward(CoreEvent::TurnFinished {
            turn_id: turn_id.to_string(),
            seq,
            terminal,
        });
    }

    /// Emission point: the runtime reported an error for a turn.
    pub(super) fn on_error(&self, turn_id: Option<&str>, message: &str) {
        let turn_id = turn_id.filter(|id| !id.trim().is_empty());
        let seq = turn_id.map(|id| self.next_seq(id)).unwrap_or(0);
        self.forward(CoreEvent::Error {
            turn_id: turn_id.map(str::to_string),
            seq,
            code: "agent_error".to_string(),
            message: message.to_string(),
            retryable: false,
        });
    }
}

/// Start the tap that feeds `bridge` from the GUI's own event stream.
///
/// A plain thread, not `tokio::spawn`: `router()` is also built by tests and by
/// shells that own their runtime, and the tap has no reason to borrow one. The
/// state is held weakly so a dropped server can never be kept alive (with its
/// SQLite handle) by the tap that was watching it.
pub fn spawn_protocol_bridge(state: &Arc<ServerState>) -> Arc<ProtocolBridge> {
    let bridge = Arc::new(ProtocolBridge::new());
    let mut events = state.event_tx.subscribe();
    let weak = Arc::downgrade(state);
    let tap = bridge.clone();
    let spawned = std::thread::Builder::new()
        .name("close-gui-protocol-bridge".to_string())
        .spawn(move || loop {
            match events.blocking_recv() {
                Ok(event) => {
                    let Some(state) = weak.upgrade() else { break };
                    tap.on_agent_event(&state, event);
                }
                // The tap itself fell behind the GUI's own ring: say so instead
                // of letting the protocol stream look continuous.
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tap.publish_lag(missed);
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "protocol bridge tap could not start; /api/events stays silent");
    }
    bridge
}
