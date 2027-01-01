use super::*;

impl CompactionEngine {
    pub fn new(config: ResolvedCompactionConfig) -> Self {
        Self {
            config,
            prune_config: Some(PruneConfig::default()),
            overflow_retries: Mutex::new(HashMap::new()),
            policy_configured: false,
        }
    }

    pub fn default_engine() -> Self {
        Self::new(default_resolved_config())
    }

    pub fn from_json(value: &Value) -> Result<Self, CompactionConfigError> {
        let config = parse_compaction_config_json(value)?;
        let mut engine = Self::new(config);
        engine.policy_configured = !value.is_null();
        Ok(engine)
    }

    pub fn with_config(mut self, config: ResolvedCompactionConfig) -> Self {
        self.config = config;
        self.policy_configured = true;
        self
    }

    pub fn with_policy_enabled(mut self, enabled: bool) -> Self {
        self.policy_configured = enabled;
        self
    }

    pub fn policy_configured(&self) -> bool {
        self.policy_configured
    }

    /// Resolve the concrete pressure/retention spec for one routed envelope.
    pub fn compact_spec_for(
        &self,
        header: &RequestEnvelope,
        context_window: usize,
        default_max_tokens: Option<usize>,
    ) -> Result<ResolvedCompactSpec, CompactionError> {
        let target = Self::route_of(header);
        let policy = resolve_target_policy(&self.config, &target);
        Ok(resolve_compact_spec(
            &policy,
            context_window,
            reserved_completion_tokens(header, default_max_tokens),
        )?)
    }

    /// The per-model overflow retry ceiling for one route.
    pub fn max_overflow_retries_for(&self, provider: &str, model: &str) -> usize {
        let target = RouteTarget::new(provider, model);
        resolve_target_policy(&self.config, &target)
            .fields
            .max_overflow_retries
    }

    /// Record one consumed overflow retry for an agent (idle reset clears it).
    pub fn note_overflow_retry(&self, agent_key: &str) {
        let mut guard = self.overflow_retries.lock();
        let entry = guard.entry(agent_key.to_string()).or_insert(0);
        *entry += 1;
    }

    pub fn with_tool_result_pruner(mut self, config: Option<PruneConfig>) -> Self {
        self.prune_config = config;
        self
    }

    pub fn config(&self) -> &ResolvedCompactionConfig {
        &self.config
    }

    pub fn prune_config(&self) -> Option<PruneConfig> {
        self.prune_config
    }

    /// Reset the overflow retry sequence for one agent (idle / new turn).
    pub fn reset_overflow(&self, agent_key: &str) {
        self.overflow_retries.lock().remove(agent_key);
    }

    /// A successful assistant message starts a fresh overflow-recovery sequence.
    pub fn record_assistant_success(&self, agent_key: &str) {
        self.overflow_retries.lock().remove(agent_key);
    }

    pub fn overflow_retries(&self, agent_key: &str) -> usize {
        self.overflow_retries
            .lock()
            .get(agent_key)
            .copied()
            .unwrap_or(0)
    }

    /// Measure the current session through the replay fold.
    pub fn measure_session(
        &self,
        session: &CompactionSession,
        header_override: Option<&RequestEnvelope>,
        pricing: Option<&dyn ImageRequestPricing>,
    ) -> Result<TokenMeasurement, CompactionError> {
        let events = session.meter_events();
        let meter = ReplayTokenMeter::replay(&events)?;
        let mut measurement = meter.measure(header_override, pricing);
        measurement.log_revision = session.seq();
        Ok(measurement)
    }

    /// Deterministic, model-free tool-result pruning over the current surface.
    pub fn prune_tool_results(
        &self,
        session: &mut CompactionSession,
    ) -> Result<PruneResult, CompactionError> {
        let Some(config) = self.prune_config else {
            return Ok(PruneResult::default());
        };
        let candidates: Vec<(u64, ChatMessage, Vec<SurfaceImage>)> = session
            .surface
            .iter()
            .filter(|n| n.kind == NodeKind::Tool)
            .map(|n| (n.seq, n.message.clone(), n.images.clone()))
            .collect();
        let mut result = PruneResult::default();
        for (seq, original, images) in candidates {
            let Some(pruned_text) = prune_text(&original.content, &config)? else {
                continue;
            };
            let call_id = original.tool_call_id.clone().unwrap_or_default();
            let tool_name = original.name.clone().unwrap_or_default();
            // v5.3.1: the text the pruner is about to drop is archived on
            // disk and the transcript gets the archive reference next to the
            // prune marker, so the agent can read that text back instead of
            // losing it. The prune contract itself is unchanged: the text is
            // still shrunk, and a prune that cannot shrink it still errors.
            let replacement_text = crate::tool_output_archive::externalize(
                &tool_name,
                &call_id,
                &original.content,
                &pruned_text,
                PRUNE_MARKER,
                config.threshold_chars,
            )
            .unwrap_or_else(|| pruned_text.clone());
            let chars_before = code_point_length(&original.content);
            let chars_after = code_point_length(&replacement_text);
            let mut message = original.clone();
            message.content = replacement_text;
            let shadow_tokens = estimate_message(&original);
            session.append_compaction_prune((seq, seq), &[seq], shadow_tokens);
            let replacement_seq = session.append_replacement_event(
                NodeKind::Tool,
                message,
                images,
                seq,
                seq,
                vec![seq],
                None,
            )?;
            result.pruned.push(PrunedEntry {
                original_seq: seq,
                replacement_seq,
                call_id,
                chars_before,
                chars_after,
            });
            result.chars_removed += chars_before.saturating_sub(chars_after);
        }
        Ok(result)
    }

    pub(super) fn assert_no_active_lock(
        &self,
        session: &CompactionSession,
        manual: bool,
        stage: &str,
    ) -> Result<(), CompactionError> {
        let state = session.inspect_entry_state();
        if !state.lock_active() {
            return Ok(());
        }
        let message = format!("{stage}: compaction already in progress; the session compaction lock is already active");
        if manual {
            Err(CompactionError::Manual(ManualCompactionError::new(
                ManualCompactionErrorCode::Busy,
                message,
            )))
        } else {
            Err(CompactionError::Busy(message))
        }
    }

    /// Compact for one explicit reason: normal pressure or provider-confirmed
    /// context overflow. Overflow bypasses normal threshold and retention and
    /// forces one useful balanced reduction after a model-free prune pass.
    pub fn compact_if_needed(
        &self,
        session: &mut CompactionSession,
        trigger: CompactionTrigger,
        call: &CompactionCall<'_>,
    ) -> Result<Option<CompactionResult>, CompactionError> {
        match trigger {
            CompactionTrigger::Pressure => {
                let Some(header) = self.effective_header(session, call) else {
                    return Ok(None);
                };
                self.compact_pressure(session, &header, call, false)
            }
            CompactionTrigger::ContextOverflow => {
                if self.prune_config.is_some() {
                    self.prune_tool_results(session)?;
                }
                let measurement = self.measure_session(session, call.header, call.pricing)?;
                let Some((start, end)) = select_compactable_range(session, &measurement, 0)? else {
                    return Ok(None);
                };
                let options = RegionOptions {
                    owner: RegionOwner::CurrentTurn,
                    stability: StabilityMode::WholeSurface,
                    source_command_id: None,
                    flush: call.flush,
                };
                Ok(Some(self.compact_region_with_options(
                    session, start, end, call, &options,
                )?))
            }
        }
    }

    /// Model-switch pressure compaction: the previous route summarizes the
    /// history and the destination must end below its threshold.
    pub fn compact_for_model_switch(
        &self,
        session: &mut CompactionSession,
        switched_header: &RequestEnvelope,
        call: &CompactionCall<'_>,
    ) -> Result<Option<CompactionResult>, CompactionError> {
        self.compact_pressure(session, switched_header, call, true)
    }

    pub(super) fn effective_header(
        &self,
        session: &CompactionSession,
        call: &CompactionCall<'_>,
    ) -> Option<RequestEnvelope> {
        call.header
            .cloned()
            .or_else(|| session.latest_request_header())
    }

    pub(super) fn route_of(header: &RequestEnvelope) -> RouteTarget {
        RouteTarget::new(header.provider.clone(), header.model.clone())
    }

    pub(super) fn compact_pressure(
        &self,
        session: &mut CompactionSession,
        header: &RequestEnvelope,
        call: &CompactionCall<'_>,
        require_below_threshold: bool,
    ) -> Result<Option<CompactionResult>, CompactionError> {
        let target = Self::route_of(header);
        let policy = resolve_target_policy(&self.config, &target);
        let mut measurement = self.measure_session(session, Some(header), call.pricing)?;
        let target_key = target.key();
        let Some(context_window) = call.model_info.context_window else {
            return Err(CompactionError::Config(CompactionConfigError::TargetPressure {
                target_key: target_key.clone(),
                message: format!(
                    "compaction-basic: no context capacity for {target_key}; configure contextWindow on that adapter model"
                ),
            }));
        };
        let spec = resolve_compact_spec(
            &policy,
            context_window,
            reserved_completion_tokens(header, call.model_info.default_max_tokens),
        )?;
        if measurement.total_tokens < spec.threshold_tokens {
            return Ok(None);
        }
        if self.prune_config.is_some() {
            self.prune_tool_results(session)?;
            measurement = self.measure_session(session, Some(header), call.pricing)?;
        }
        if measurement.total_tokens < spec.threshold_tokens {
            return Ok(None);
        }
        let mut result: Option<CompactionResult> = None;
        for _attempt in 0..=spec.compaction_retries {
            let range = select_compactable_range(session, &measurement, spec.retain_tokens)?;
            let Some((start, end)) = range else {
                if result.is_none() && !require_below_threshold {
                    return Ok(None);
                }
                return Err(CompactionError::NoSafeRange(format!(
                    "no safe compaction range can reduce context below threshold ({} estimated tokens >= threshold {})",
                    measurement.total_tokens, spec.threshold_tokens
                )));
            };
            let options = RegionOptions {
                owner: RegionOwner::CurrentTurn,
                stability: StabilityMode::WholeSurface,
                source_command_id: None,
                flush: None,
            };
            result = Some(self.compact_region_with_options(session, start, end, call, &options)?);
            measurement = self.measure_session(session, Some(header), call.pricing)?;
            if measurement.total_tokens < spec.threshold_tokens {
                return Ok(result);
            }
        }
        Err(CompactionError::StillAboveThreshold(format!(
            "compaction still above threshold after {} compaction attempts ({} estimated tokens >= threshold {})",
            spec.compaction_retries + 1,
            measurement.total_tokens,
            spec.threshold_tokens
        )))
    }

    /// Compact one inclusive positional range (automatic current-turn bracket).
    pub fn compact_region(
        &self,
        session: &mut CompactionSession,
        start: u64,
        end: u64,
        call: &CompactionCall<'_>,
    ) -> Result<CompactionResult, CompactionError> {
        let options = RegionOptions {
            owner: RegionOwner::CurrentTurn,
            stability: StabilityMode::WholeSurface,
            source_command_id: None,
            flush: None,
        };
        self.compact_region_with_options(session, start, end, call, &options)
    }

    pub(super) fn compact_region_with_options(
        &self,
        session: &mut CompactionSession,
        start: u64,
        end: u64,
        call: &CompactionCall<'_>,
        options: &RegionOptions<'_>,
    ) -> Result<CompactionResult, CompactionError> {
        let manual = options.owner == RegionOwner::Standalone;
        let cancel_error = |manual: bool| -> CompactionError {
            if manual {
                CompactionError::Manual(ManualCompactionError::new(
                    ManualCompactionErrorCode::Cancelled,
                    "manual compaction was cancelled",
                ))
            } else {
                CompactionError::Cancelled
            }
        };
        if call.cancel.is_cancelled() {
            return Err(cancel_error(manual));
        }
        let selection = validate_surface_region(session, start, end)?;
        let entry_state = session.inspect_entry_state();
        self.assert_no_active_lock(session, manual, "compaction")?;
        let owner_turn = match options.owner {
            RegionOwner::Standalone => {
                if entry_state.open_turn.is_some() {
                    return Err(CompactionError::Manual(ManualCompactionError::new(
                        ManualCompactionErrorCode::Busy,
                        "manual compaction: the session already has an open turn",
                    )));
                }
                None
            }
            RegionOwner::CurrentTurn => {
                let Some(turn) = entry_state.open_turn else {
                    return Err(CompactionError::InvalidRegion(
                        "compactRegion: no open turn — automatic compaction events must be enclosed in a turn".into(),
                    ));
                };
                Some(turn)
            }
        };
        let compaction_id = uuid::Uuid::new_v4().to_string();
        let lifecycle = CompactionLifecycle {
            compaction_id: compaction_id.clone(),
            source_command_id: options.source_command_id.clone(),
            turn: owner_turn,
        };
        let start_event_seq = session.append_compaction_start(&lifecycle);

        let mut closing = false;
        let mut stage = Stage::Summary;
        let body = (|| -> Result<CompactionResult, CompactionError> {
            let mut prepared = self.prepare(session, &selection, call)?;
            loop {
                if call.cancel.is_cancelled() {
                    return Err(cancel_error(manual));
                }
                let result = call.summarizer.summarize(&prepared.input, call.cancel);
                match result {
                    Ok(summary_result) => {
                        if summary_result.summary.trim().is_empty() {
                            return Err(CompactionError::Summary(
                                "summarization produced no text summary content".into(),
                            ));
                        }
                        let checkpoint_text = frame_summary(summary_result.summary.trim());
                        let framed = ChatMessage::user(checkpoint_text.clone());
                        let framed_tokens = estimate_message(&framed);
                        if framed_tokens >= prepared.shadowed_route_token_count {
                            return Err(CompactionError::Summary(format!(
                                "summary is not smaller than the shadowed content ({framed_tokens} estimated framed tokens >= {})",
                                prepared.shadowed_route_token_count
                            )));
                        }
                        if call.cancel.is_cancelled() {
                            return Err(cancel_error(manual));
                        }
                        self.assert_stable(session, &prepared, options.stability, call)?;
                        stage = Stage::Commit;
                        let pending = self.commit_body(
                            session,
                            &lifecycle,
                            start_event_seq,
                            &prepared,
                            summary_result,
                            checkpoint_text,
                        )?;
                        closing = true;
                        let end_seq = session.append_compaction_end(&lifecycle, None);
                        return Ok(CompactionResult {
                            compaction_id: lifecycle.compaction_id.clone(),
                            source_command_id: lifecycle.source_command_id.clone(),
                            start_seq: start_event_seq,
                            summary_seq: pending.summary_seq,
                            end_seq,
                            summary: pending.summary,
                            shadowed_range: pending.shadowed_range,
                            shadowed_seqs: pending.shadowed_seqs,
                            shadowed_token_count: pending.shadowed_token_count,
                        });
                    }
                    Err(CompactionError::ImageOffloadRequired { count }) => {
                        if call.cancel.is_cancelled() {
                            return Err(cancel_error(manual));
                        }
                        self.assert_stable(session, &prepared, options.stability, call)?;
                        if !offload_oldest_images(
                            session,
                            &prepared.selection.shadowed_seqs,
                            count,
                        )? {
                            return Err(CompactionError::ImageOffloadRequired { count });
                        }
                        let requery = validate_surface_region(
                            session,
                            prepared.selection.start,
                            prepared.selection.end,
                        )?;
                        prepared = self.prepare(session, &requery, call)?;
                        continue;
                    }
                    Err(err) => {
                        if call.cancel.is_cancelled() {
                            return Err(cancel_error(manual));
                        }
                        return Err(err);
                    }
                }
            }
        })();

        let closed_result = match body {
            Ok(result) => Ok(result),
            Err(err) => {
                if !closing {
                    let text = err.to_string();
                    let _end_seq = session.append_compaction_end(&lifecycle, Some(text));
                    Err((err, stage))
                } else {
                    Err((err, Stage::Commit))
                }
            }
        };
        let closed = matches!(closed_result, Ok(_))
            || session
                .inspect_entry_state()
                .unmatched_compaction_start
                .is_none();

        let mut flush_failure: Option<String> = None;
        if closed {
            if let Some(flush) = options.flush {
                if let Err(e) = flush() {
                    flush_failure = Some(e);
                }
            }
        }
        if manual && call.cancel.is_cancelled() {
            return Err(cancel_error(manual));
        }
        match closed_result {
            Ok(result) => {
                if let Some(failure) = flush_failure {
                    if manual {
                        return Err(CompactionError::Manual(
                            ManualCompactionError::new(
                                ManualCompactionErrorCode::Persistence,
                                "manual compaction durability checkpoint failed",
                            )
                            .with_cause(failure),
                        ));
                    }
                    return Err(CompactionError::Persistence(format!(
                        "compaction durability checkpoint failed: {failure}"
                    )));
                }
                Ok(result)
            }
            Err((err, stage)) => {
                if manual {
                    if err.manual_code().is_some() {
                        return Err(err);
                    }
                    return Err(match stage {
                        Stage::Commit => CompactionError::Manual(
                            ManualCompactionError::new(
                                ManualCompactionErrorCode::Commit,
                                "manual compaction did not commit cleanly",
                            )
                            .with_cause(err.to_string()),
                        ),
                        Stage::Summary => match err {
                            CompactionError::SurfaceChanged(msg) => CompactionError::Manual(
                                ManualCompactionError::new(ManualCompactionErrorCode::Changed, msg),
                            ),
                            other => CompactionError::Manual(
                                ManualCompactionError::new(
                                    ManualCompactionErrorCode::Summary,
                                    "manual compaction could not produce a smaller summary",
                                )
                                .with_cause(other.to_string()),
                            ),
                        },
                    });
                }
                Err(err)
            }
        }
    }

    pub(super) fn prepare(
        &self,
        session: &CompactionSession,
        selection: &SurfaceSelection,
        call: &CompactionCall<'_>,
    ) -> Result<PreparedCompaction, CompactionError> {
        let measurement = self.measure_session(session, call.header, call.pricing)?;
        if measurement.nodes.len() < selection.end_idx + 1 {
            return Err(CompactionError::SurfaceChanged(
                "compaction: selected surface changed before summarization began".into(),
            ));
        }
        let selected_nodes: Vec<TokenSurfaceNode> =
            measurement.nodes[selection.start_idx..=selection.end_idx].to_vec();
        if selected_nodes.len() != selection.shadowed_seqs.len()
            || selected_nodes
                .iter()
                .zip(selection.shadowed_seqs.iter())
                .any(|(node, seq)| node.seq != *seq)
        {
            return Err(CompactionError::SurfaceChanged(
                "compaction: selected surface changed before summarization began".into(),
            ));
        }
        let shadowed_token_count = selected_nodes.iter().map(|n| n.heuristic_tokens).sum();
        let shadowed_route_token_count = selected_nodes.iter().map(|n| n.tokens).sum();
        let input = build_summarization_input(session, &selection.shadowed_seqs, call.tools);
        Ok(PreparedCompaction {
            selection: selection.clone(),
            measurement,
            selected_nodes,
            shadowed_token_count,
            shadowed_route_token_count,
            input,
        })
    }

    pub(super) fn assert_stable(
        &self,
        session: &CompactionSession,
        prepared: &PreparedCompaction,
        mode: StabilityMode,
        call: &CompactionCall<'_>,
    ) -> Result<(), CompactionError> {
        match mode {
            StabilityMode::WholeSurface => {
                let current = self.measure_session(session, call.header, call.pricing)?;
                if current.nodes != prepared.measurement.nodes {
                    return Err(CompactionError::SurfaceChanged(
                        "compaction: session surface changed during summarization".into(),
                    ));
                }
                Ok(())
            }
            StabilityMode::SelectedSpan => {
                let current = validate_surface_region(
                    session,
                    prepared.selection.start,
                    prepared.selection.end,
                )
                .map_err(|_| {
                    CompactionError::SurfaceChanged(
                        "compaction: the selected span is no longer a valid replacement target"
                            .into(),
                    )
                })?;
                if current.shadowed_seqs != prepared.selection.shadowed_seqs {
                    return Err(CompactionError::SurfaceChanged(
                        "compaction: the selected span changed during summarization".into(),
                    ));
                }
                let measurement = self.measure_session(session, call.header, call.pricing)?;
                let measured = &measurement.nodes[current.start_idx..=current.end_idx];
                if measured != prepared.selected_nodes.as_slice() {
                    return Err(CompactionError::SurfaceChanged(
                        "compaction: the selected span was rewritten during summarization".into(),
                    ));
                }
                Ok(())
            }
        }
    }

    pub(super) fn commit_body(
        &self,
        session: &mut CompactionSession,
        lifecycle: &CompactionLifecycle,
        start_event_seq: u64,
        prepared: &PreparedCompaction,
        summary_result: SummaryResult,
        checkpoint_text: String,
    ) -> Result<PendingResult, CompactionError> {
        let selection = &prepared.selection;
        let summary_seq = session.append_compaction_summary(
            lifecycle,
            &summary_result.summary,
            summary_result.raw_output.clone(),
            summary_result.llm_stream_call,
            (selection.start, selection.end),
            &selection.shadowed_seqs,
            prepared.shadowed_token_count,
            &summary_result,
        );
        let mut cites = vec![start_event_seq, summary_seq];
        cites.extend_from_slice(&selection.shadowed_seqs);
        let checkpoint = compact_checkpoint_source(
            lifecycle.compaction_id.clone(),
            lifecycle.source_command_id.clone(),
        );
        let replacement_seq = session
            .append_replacement_event(
                NodeKind::User,
                ChatMessage::user(checkpoint_text),
                Vec::new(),
                selection.start,
                selection.end,
                cites,
                Some(checkpoint),
            )
            .map_err(|e| CompactionError::Commit(e.to_string()))?;
        Ok(PendingResult {
            summary_seq,
            replacement_seq,
            summary: summary_result.summary,
            shadowed_range: (selection.start, selection.end),
            shadowed_seqs: selection.shadowed_seqs.clone(),
            shadowed_token_count: prepared.shadowed_token_count,
        })
    }

    /// Force one useful idle-session compaction below the pressure threshold.
    ///
    /// Expected failures carry a closed ManualCompactionErrorCode.
    pub fn compact_now(
        &self,
        session: &mut CompactionSession,
        call: &CompactionCall<'_>,
        source_command_id: Option<String>,
    ) -> Result<Option<CompactionResult>, CompactionError> {
        if call.cancel.is_cancelled() {
            return Err(CompactionError::Manual(ManualCompactionError::new(
                ManualCompactionErrorCode::Cancelled,
                "manual compaction was cancelled",
            )));
        }
        let state = session.inspect_entry_state();
        if state.lock_active() {
            return Err(CompactionError::Manual(ManualCompactionError::new(
                ManualCompactionErrorCode::Busy,
                "compaction: compaction already in progress; the session compaction lock is already active",
            )));
        }
        if state.open_turn.is_some() {
            return Err(CompactionError::Manual(ManualCompactionError::new(
                ManualCompactionErrorCode::Busy,
                "manual compaction: the session already has an open turn",
            )));
        }
        let measurement = self.measure_session(session, call.header, call.pricing)?;
        let range = match select_compactable_range(session, &measurement, 0) {
            Ok(r) => r,
            Err(e) => {
                return Err(CompactionError::Manual(ManualCompactionError::new(
                    ManualCompactionErrorCode::Summary,
                    e.to_string(),
                )))
            }
        };
        let Some((start, end)) = range else {
            return Ok(None);
        };
        let options = RegionOptions {
            owner: RegionOwner::Standalone,
            stability: StabilityMode::SelectedSpan,
            source_command_id,
            flush: call.flush,
        };
        match self.compact_region_with_options(session, start, end, call, &options) {
            Ok(result) => Ok(Some(result)),
            Err(CompactionError::Busy(msg)) => Err(CompactionError::Manual(
                ManualCompactionError::new(ManualCompactionErrorCode::Busy, msg),
            )),
            Err(e) => Err(e),
        }
    }

    /// Handle one provider request error: compact and retry only when the
    /// replacement-surface generation actually advanced.
    ///
    /// Returns true when the caller should retry the same step.
    pub fn on_request_error(
        &self,
        session: &mut CompactionSession,
        agent_key: &str,
        failure: &RequestFailure,
        call: &CompactionCall<'_>,
    ) -> Result<OverflowAction, CompactionError> {
        match failure {
            RequestFailure::ImageOffloadRequired { count } => {
                if call.cancel.is_cancelled() {
                    return Ok(OverflowAction::Next);
                }
                let nodes: Vec<u64> = session.surface.iter().map(|n| n.seq).collect();
                if offload_oldest_images(session, &nodes, *count)? {
                    Ok(OverflowAction::Retry)
                } else {
                    Ok(OverflowAction::Next)
                }
            }
            RequestFailure::Other => Ok(OverflowAction::Next),
            RequestFailure::ContextOverflow => {
                if call.cancel.is_cancelled() {
                    return Ok(OverflowAction::Next);
                }
                let Some(header) = self.effective_header(session, call) else {
                    return Ok(OverflowAction::Next);
                };
                let target = Self::route_of(&header);
                let policy = resolve_target_policy(&self.config, &target);
                let retries = self.overflow_retries(agent_key);
                if retries >= policy.fields.max_overflow_retries {
                    return Ok(OverflowAction::Next);
                }
                let generation = session.surface_generation();
                let result =
                    self.compact_if_needed(session, CompactionTrigger::ContextOverflow, call);
                match result {
                    Ok(_) => {
                        if call.cancel.is_cancelled() || session.surface_generation() <= generation
                        {
                            Ok(OverflowAction::Next)
                        } else {
                            self.overflow_retries
                                .lock()
                                .insert(agent_key.to_string(), retries + 1);
                            Ok(OverflowAction::Retry)
                        }
                    }
                    Err(err) => {
                        if !call.cancel.is_cancelled() && session.surface_generation() > generation
                        {
                            self.overflow_retries
                                .lock()
                                .insert(agent_key.to_string(), retries + 1);
                            Ok(OverflowAction::Retry)
                        } else {
                            let _ = err;
                            Ok(OverflowAction::Next)
                        }
                    }
                }
            }
        }
    }
}

/// Execute one argument-free manual compaction request (reference command-compact).
pub fn execute_compact_command(
    engine: &CompactionEngine,
    session: &mut CompactionSession,
    call: &CompactionCall<'_>,
    raw_input: &str,
    source_command_id: Option<String>,
) -> CompactCommandOutcome {
    if !raw_input.trim().is_empty() {
        return CompactCommandOutcome {
            ok: false,
            text: "Usage: /compact (no arguments)".into(),
            error_code: None,
            source_event_seq: None,
            result: None,
        };
    }
    if call.cancel.is_cancelled() {
        return CompactCommandOutcome {
            ok: false,
            text: ManualCompactionErrorCode::Cancelled.user_message().into(),
            error_code: Some(ManualCompactionErrorCode::Cancelled),
            source_event_seq: None,
            result: None,
        };
    }
    match engine.compact_now(session, call, source_command_id) {
        Ok(None) => CompactCommandOutcome {
            ok: true,
            text: "No compactable history yet.".into(),
            error_code: None,
            source_event_seq: None,
            result: None,
        },
        Ok(Some(result)) => CompactCommandOutcome {
            ok: true,
            text: format!(
                "Compacted {} history items (~{} tokens).",
                result.shadowed_seqs.len(),
                result.shadowed_token_count
            ),
            error_code: None,
            source_event_seq: Some(result.summary_seq),
            result: Some(result),
        },
        Err(err) => {
            if let Some(code) = err.manual_code() {
                CompactCommandOutcome {
                    ok: false,
                    text: code.user_message().into(),
                    error_code: Some(code),
                    source_event_seq: None,
                    result: None,
                }
            } else {
                CompactCommandOutcome {
                    ok: false,
                    text: err.to_string(),
                    error_code: None,
                    source_event_seq: None,
                    result: None,
                }
            }
        }
    }
}

/// Classify a provider error message for the engine automatic recovery.
pub fn classify_request_failure(message: &str) -> RequestFailure {
    let lower = message.to_ascii_lowercase();
    if lower.contains("image_offload_required") || lower.contains("image offload required") {
        let count = message
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<usize>().ok())
            .next()
            .unwrap_or(1)
            .max(1);
        return RequestFailure::ImageOffloadRequired { count };
    }
    if crate::provider_error::is_context_overflow(message) {
        return RequestFailure::ContextOverflow;
    }
    RequestFailure::Other
}

pub(super) fn build_summarization_input(
    session: &CompactionSession,
    shadowed_seqs: &[u64],
    call_tools: &[ToolSpec],
) -> SummarizationInput {
    let header = session.latest_request_header();
    let head = session
        .surface
        .first()
        .filter(|n| n.kind == NodeKind::System);
    let mut messages = Vec::new();
    if let Some(system) = head {
        messages.push(system.message.clone());
    }
    for seq in shadowed_seqs {
        if let Some(node) = session.surface.iter().find(|n| n.seq == *seq) {
            messages.push(node.message.clone());
        }
    }
    let tools = header
        .as_ref()
        .filter(|h| !h.tools.is_empty())
        .map(|h| h.tools.clone())
        .or_else(|| (!call_tools.is_empty()).then(|| call_tools.to_vec()));
    SummarizationInput { tools, messages }
}

impl Summarizer for DeterministicSummarizer {
    fn summarize(
        &self,
        input: &SummarizationInput,
        cancel: &CancelToken,
    ) -> Result<SummaryResult, CompactionError> {
        if cancel.is_cancelled() {
            return Err(CompactionError::Cancelled);
        }
        let user_count = input
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        let assistant_count = input
            .messages
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .count();
        let tool_count = input
            .messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .count();
        let mut summary = format!(
            "Compacted checkpoint: {user_count} user, {assistant_count} assistant, {tool_count} tool messages condensed. Key facts:\n"
        );
        for (index, message) in input.messages.iter().enumerate() {
            let first = message
                .content
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .chars()
                .take(120)
                .collect::<String>();
            if !first.is_empty() {
                summary.push_str(&format!("- [{index}] {first}\n"));
            }
            if summary.chars().count() > 900 {
                break;
            }
        }
        Ok(SummaryResult::local(summary, "local", "deterministic"))
    }
}

// ===========================================================================
// Model-backed summarizer (v4.0.0 P1-1) with explicit deterministic fallback
// ===========================================================================

/// Render the replayed surface into the text the summary prompt consumes.
/// Tool output is bounded so one huge tool result cannot crowd out the rest of
/// the conversation the model is asked to summarize.
pub fn render_summarization_conversation(messages: &[ChatMessage]) -> String {
    const TOOL_OUTPUT_MAX_CHARS: usize = 2_000;
    let mut out = String::new();
    for message in messages {
        let role = match message.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        };
        let mut content = message.content.clone();
        if message.role == Role::Tool && content.chars().count() > TOOL_OUTPUT_MAX_CHARS {
            content = format!(
                "{}\n[... tool output truncated to {} characters]",
                content
                    .chars()
                    .take(TOOL_OUTPUT_MAX_CHARS)
                    .collect::<String>(),
                TOOL_OUTPUT_MAX_CHARS
            );
        }
        if !message.tool_calls.is_empty() {
            let names: Vec<&str> = message.tool_calls.iter().map(|c| c.name.as_str()).collect();
            if !content.is_empty() {
                content.push('\n');
            }
            content.push_str(&format!("[tool calls: {}]", names.join(", ")));
        }
        out.push_str(&format!("[{role}]\n{content}\n\n"));
    }
    out
}

impl ProviderSummarizer {
    pub fn new(
        providers: std::sync::Arc<crate::provider::ProviderRegistry>,
        provider_id: impl Into<String>,
    ) -> Self {
        Self {
            providers,
            provider_id: provider_id.into(),
        }
    }
}

impl Summarizer for ProviderSummarizer {
    fn summarize(
        &self,
        input: &SummarizationInput,
        cancel: &CancelToken,
    ) -> Result<SummaryResult, CompactionError> {
        if cancel.is_cancelled() {
            return Err(CompactionError::Cancelled);
        }
        let provider = self.providers.get(&self.provider_id).ok_or_else(|| {
            CompactionError::Summary(format!("provider '{}' is not registered", self.provider_id))
        })?;
        let conversation = render_summarization_conversation(&input.messages);
        let prompt = crate::prompts::build_summary_prompt(&conversation, None);
        let req = crate::provider::ChatRequest {
            model: provider.model().to_string(),
            messages: vec![ChatMessage::user(prompt)],
            tools: Vec::new(),
            max_tokens: Some(crate::prompts::SUMMARY_OUTPUT_TOKENS),
            temperature: None,
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        let resp = provider
            .chat(req)
            .map_err(|e| CompactionError::Summary(e.to_string()))?;
        let text = resp.content.trim();
        if text.is_empty() {
            return Err(CompactionError::Summary(
                "model summarizer returned an empty summary".into(),
            ));
        }
        Ok(SummaryResult {
            summary: text.to_string(),
            provider: provider.id().to_string(),
            model: provider.model().to_string(),
            max_tokens: Some(crate::prompts::SUMMARY_OUTPUT_TOKENS as usize),
            usage: resp.usage,
            raw_output: Some(resp.content.clone()),
            llm_stream_call: false,
        })
    }
}

impl SummaryModeState {
    pub fn used_model(&self) -> bool {
        self.used_model.load(Ordering::SeqCst)
    }

    pub fn fallback_reason(&self) -> Option<String> {
        self.fallback_reason.lock().clone()
    }

    pub(super) fn record_fallback(&self, reason: impl Into<String>) {
        let mut slot = self.fallback_reason.lock();
        if slot.is_none() {
            *slot = Some(reason.into());
        }
    }
}

impl<'a> ResilientSummarizer<'a> {
    pub fn model(primary: &'a dyn Summarizer, state: &'a SummaryModeState) -> Self {
        Self {
            primary: Some(primary),
            initial_reason: None,
            state,
            fallback: DeterministicSummarizer,
        }
    }

    pub fn unavailable(reason: impl Into<String>, state: &'a SummaryModeState) -> Self {
        Self {
            primary: None,
            initial_reason: Some(reason.into()),
            state,
            fallback: DeterministicSummarizer,
        }
    }
}

impl Summarizer for ResilientSummarizer<'_> {
    fn summarize(
        &self,
        input: &SummarizationInput,
        cancel: &CancelToken,
    ) -> Result<SummaryResult, CompactionError> {
        if cancel.is_cancelled() {
            return Err(CompactionError::Cancelled);
        }
        if let Some(primary) = self.primary {
            match primary.summarize(input, cancel) {
                Ok(res) if !res.summary.trim().is_empty() => {
                    self.state.used_model.store(true, Ordering::SeqCst);
                    return Ok(res);
                }
                Ok(_) => self
                    .state
                    .record_fallback("model summarizer returned an empty summary"),
                Err(CompactionError::Cancelled) => return Err(CompactionError::Cancelled),
                Err(e) => self
                    .state
                    .record_fallback(format!("model summarizer failed: {e}")),
            }
        } else if let Some(reason) = &self.initial_reason {
            self.state.record_fallback(reason.clone());
        }
        self.fallback.summarize(input, cancel)
    }
}
