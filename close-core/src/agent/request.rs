use super::*;

impl Agent {
    /// P35: run `provider.chat_stream_live` with turn-level retry on transient
    /// failures, forwarding each chunk to `on_chunk` as it arrives (true
    /// streaming — the UI sees the first token promptly). Returns `Ok(true)` on
    /// success, `Ok(false)` after all retries exhausted, and `Err` for
    /// non-retryable errors (auth, overflow).
    /// P36: `on_retry` is invoked with (attempt, max_attempts) before each
    /// retry and (None) when a retry finally succeeded, so the UI can show
    /// a "retrying (X/Y)" label instead of a stuck "hanging" one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn chat_stream_with_retry(
        &self,
        provider: &Arc<dyn crate::provider::ModelProvider>,
        req: ChatRequest,
        on_chunk: &mut dyn FnMut(&crate::provider::StreamChunk),
        on_retry: &mut dyn FnMut(Option<(u32, u32)>),
        on_attempt_reset: &mut dyn FnMut(),
        extensions: &crate::loop_state::LoopExtensions,
        retry_policy: &crate::llm_retry::RetryPolicy,
        provider_id: &str,
        turn: u64,
        step: u64,
        notices: &Arc<std::sync::Mutex<Vec<crate::llm_retry::RetryNotice>>>,
    ) -> anyhow::Result<bool> {
        // Any Stop must abort the turn promptly. The runtime sets BOTH the
        // per-agent flag and the global process-registry flag on Stop, so honor
        // BOTH here (previously the top-level agent ignored the global flag, and
        // a cancelled stream was even reported as a SUCCESS → "Stop does
        // nothing").
        // Top-level agents are cancelled through their own flag only. The
        // process-global registry exists so a parent's Stop reaches SUB-agents;
        // honouring it for top-level agents would let one session's Stop abort
        // every other session in the process (and, in tests, let one test
        // cancel another).
        let is_sub_agent = crate::tools::spawn_agent::current_subagent_depth() > 0;
        let cancel_requested = |agent: &Self| {
            agent.cancel_flag.load(std::sync::atomic::Ordering::Relaxed)
                || (is_sub_agent && crate::process_registry::is_cancel_requested_here())
        };
        // v3.2 (agent loop parity): retries run on the `agent/request-error`
        // waterfall. The durable llm-retry policy listener decides eligibility,
        // backoff (provider Retry-After when valid and within bounds), logs
        // llm/retry BEFORE its wait and llm/retry-started after it, and returns
        // Retry; the loop then re-runs the SAME step inside the same open turn
        // over the same durable history. Non-eligible failures fall through to
        // Terminal here (the outer loop still applies overflow compaction).
        let mut retries_used: u32 = 0;
        loop {
            if cancel_requested(self) {
                return Ok(false);
            }
            // v1.0.104 (audit **C-01**): every attempt starts from an EMPTY
            // turn buffer. The previous attempt's partial text and tool calls
            // are discarded — they were never committed.
            on_attempt_reset();
            match provider.chat_stream_live(req.clone(), on_chunk) {
                Ok(()) => {
                    // A stream that ended because of Stop is NOT a completed turn.
                    if cancel_requested(self) {
                        return Ok(false);
                    }
                    // P36: notify retry success if we had retries
                    if retries_used > 0 {
                        on_retry(None);
                    }
                    return Ok(true);
                }
                Err(e) => {
                    if cancel_requested(self) {
                        return Ok(false);
                    }
                    let msg = e.to_string();
                    let failure = crate::llm_retry::LlmFailure::from_message(&msg);
                    let input = crate::loop_state::RequestErrorInput {
                        turn,
                        step,
                        provider: provider_id.to_string(),
                        policy_key: retry_policy.key(),
                        policy: retry_policy.clone(),
                        failure,
                        retry: retries_used,
                        retry_id: String::new(),
                    };
                    let mut fallback = |_i: &crate::loop_state::RequestErrorInput| {
                        crate::loop_state::RequestErrorAction::Terminal
                    };
                    let action = extensions.run_request_error(&input, &mut fallback);
                    // Drain live notices produced by the retry listener.
                    let drained: Vec<crate::llm_retry::RetryNotice> = {
                        let mut guard = notices.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *guard)
                    };
                    for notice in drained {
                        if notice.started {
                            self.emit(&LoopEvent::RetryStarted {
                                retry_id: notice.retry_id.clone(),
                                turn: notice.turn,
                                step: notice.step,
                                retry: notice.retry,
                            });
                        } else {
                            self.emit(&LoopEvent::RetryScheduled {
                                retry_id: notice.retry_id.clone(),
                                turn: notice.turn,
                                step: notice.step,
                                provider: notice.provider.clone(),
                                mode: notice.mode.clone(),
                                retry: notice.retry,
                                max_retries: notice.max_retries,
                                delay_ms: notice.delay_ms,
                                code: notice.failure.code.as_str().to_string(),
                                message: notice.failure.message.clone(),
                            });
                            on_retry(Some((notice.retry, notice.max_retries.unwrap_or(0))));
                        }
                    }
                    match action {
                        crate::loop_state::RequestErrorAction::Retry => {
                            retries_used = retries_used.saturating_add(1);
                            tracing::warn!(
                                attempt = retries_used,
                                error = %e,
                                retrying = true,
                                "model turn transient failure"
                            );
                            if let Some(cb) = &self.on_stream_reset {
                                cb();
                            }
                            continue;
                        }
                        crate::loop_state::RequestErrorAction::Terminal => {
                            tracing::warn!(
                                attempt = retries_used + 1,
                                error = %e,
                                retrying = false,
                                "model turn transient failure"
                            );
                            // Retries exhausted or non-retryable — surface the
                            // REAL error, not a generic message.
                            return Err(e);
                        }
                    }
                }
            }
        }
    }
}
