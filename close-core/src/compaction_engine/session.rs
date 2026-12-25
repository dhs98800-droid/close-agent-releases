use super::*;

pub fn compact_checkpoint_source(
    compaction_id: impl Into<String>,
    source_command_id: Option<String>,
) -> CompactionCheckpointSource {
    CompactionCheckpointSource {
        compaction_id: compaction_id.into(),
        source_command_id,
    }
}

/// Wrap raw summary text in the durable checkpoint framing.
pub fn frame_summary(summary: &str) -> String {
    format!("{CHECKPOINT_PREAMBLE}\n\n{SUMMARY_OPEN_TAG}\n{summary}\n{SUMMARY_CLOSE_TAG}")
}

/// Whether text is a compaction checkpoint produced by any backend.
pub fn is_compact_checkpoint_text(text: &str) -> bool {
    text.starts_with(CHECKPOINT_PREAMBLE)
        && text.contains(SUMMARY_OPEN_TAG)
        && text.contains(SUMMARY_CLOSE_TAG)
}

/// Extract the summary text inside a framed checkpoint, when present.
pub fn extract_checkpoint_summary(text: &str) -> Option<&str> {
    let start = text.find(SUMMARY_OPEN_TAG)? + SUMMARY_OPEN_TAG.len();
    let end = text[start..].find(SUMMARY_CLOSE_TAG)? + start;
    Some(text[start..end].trim())
}

impl SummaryResult {
    pub fn local(
        summary: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            summary: summary.into(),
            provider: provider.into(),
            model: model.into(),
            max_tokens: None,
            usage: None,
            raw_output: None,
            llm_stream_call: false,
        }
    }
}

impl<F> Summarizer for FnSummarizer<F>
where
    F: Fn(&SummarizationInput, &CancelToken) -> Result<SummaryResult, CompactionError>
        + Send
        + Sync,
{
    fn summarize(
        &self,
        input: &SummarizationInput,
        cancel: &CancelToken,
    ) -> Result<SummaryResult, CompactionError> {
        (self.0)(input, cancel)
    }
}

impl NodeKind {
    pub fn of_message(message: &ChatMessage) -> Self {
        match message.role {
            Role::System => NodeKind::System,
            Role::User => NodeKind::User,
            Role::Assistant => NodeKind::Assistant,
            Role::Tool => NodeKind::Tool,
        }
    }
}

impl SessionLogEvent {
    pub fn seq(&self) -> u64 {
        match self {
            SessionLogEvent::TurnStart { seq, .. }
            | SessionLogEvent::TurnEnd { seq, .. }
            | SessionLogEvent::SessionEndSeed { seq }
            | SessionLogEvent::Message { seq, .. }
            | SessionLogEvent::Replacement { seq, .. }
            | SessionLogEvent::RequestHeader { seq, .. }
            | SessionLogEvent::ImageOffload { seq, .. }
            | SessionLogEvent::CompactionStart { seq, .. }
            | SessionLogEvent::CompactionSummary { seq, .. }
            | SessionLogEvent::CompactionEnd { seq, .. }
            | SessionLogEvent::CompactionPrune { seq, .. } => *seq,
        }
    }
}

impl EntryState {
    /// Whether a compaction lock is currently active.
    pub fn lock_active(&self) -> bool {
        match (self.unmatched_compaction_start, self.latest_end_seed_seq) {
            (Some(start), Some(seed)) => seed <= start,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }
}

impl CompactionSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn seq(&self) -> u64 {
        self.log.len() as u64
    }

    pub fn surface(&self) -> &[SurfaceNode] {
        &self.surface
    }

    pub fn log(&self) -> &[SessionLogEvent] {
        &self.log
    }

    pub fn surface_generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn next_seq(&self) -> u64 {
        self.log.len() as u64
    }

    pub fn append_request_header(&mut self, header: RequestEnvelope) -> u64 {
        let seq = self.next_seq();
        self.log
            .push(SessionLogEvent::RequestHeader { seq, header });
        seq
    }

    pub fn start_turn(&mut self, turn: u32) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::TurnStart { seq, turn });
        seq
    }

    pub fn end_turn(&mut self, turn: u32) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::TurnEnd { seq, turn });
        seq
    }

    pub fn append_session_end_seed(&mut self) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::SessionEndSeed { seq });
        seq
    }

    /// Append one surface message node.
    pub fn append_message(
        &mut self,
        kind: NodeKind,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
    ) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::Message {
            seq,
            kind,
            message: message.clone(),
            images: images.clone(),
            usage: None,
            turn: None,
            step: None,
        });
        self.surface.push(SurfaceNode {
            seq,
            kind,
            message,
            images,
            checkpoint: None,
        });
        seq
    }

    pub fn append_user(&mut self, message: ChatMessage, images: Vec<SurfaceImage>) -> u64 {
        self.append_message(NodeKind::User, message, images)
    }

    pub fn append_tool(&mut self, message: ChatMessage, images: Vec<SurfaceImage>) -> u64 {
        self.append_message(NodeKind::Tool, message, images)
    }

    pub fn append_system(&mut self, message: ChatMessage) -> u64 {
        self.append_message(NodeKind::System, message, Vec::new())
    }

    /// Append an assistant message with its durable usage sample; the usage
    /// anchors the next measurement before the message joins the surface.
    pub fn append_assistant(
        &mut self,
        turn: u32,
        step: u32,
        message: ChatMessage,
        usage: Option<TokenUsage>,
    ) -> u64 {
        self.append_assistant_with_images(turn, step, message, Vec::new(), usage)
    }

    pub fn append_assistant_with_images(
        &mut self,
        turn: u32,
        step: u32,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        usage: Option<TokenUsage>,
    ) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::Message {
            seq,
            kind: NodeKind::Assistant,
            message: message.clone(),
            images: images.clone(),
            usage,
            turn: Some(turn),
            step: Some(step),
        });
        self.surface.push(SurfaceNode {
            seq,
            kind: NodeKind::Assistant,
            message,
            images,
            checkpoint: None,
        });
        seq
    }

    pub(super) fn append_replacement_event(
        &mut self,
        kind: NodeKind,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        start_seq: u64,
        end_seq: u64,
        cites: Vec<u64>,
        checkpoint: Option<CompactionCheckpointSource>,
    ) -> Result<u64, CompactionError> {
        let start_idx = self.surface.iter().position(|n| n.seq == start_seq);
        let end_idx = self.surface.iter().position(|n| n.seq == end_seq);
        let (Some(start_idx), Some(end_idx)) = (start_idx, end_idx) else {
            return Err(CompactionError::InvalidRegion(format!(
                "compaction: replacement range {start_seq}-{end_seq} is not on the surface"
            )));
        };
        if start_idx > end_idx {
            return Err(CompactionError::InvalidRegion(format!(
                "compaction: replacement start seq {start_seq} is after end seq {end_seq}"
            )));
        }
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::Replacement {
            seq,
            kind,
            message: message.clone(),
            images: images.clone(),
            start_seq,
            end_seq,
            cites,
            checkpoint: checkpoint.clone(),
        });
        self.surface.splice(
            start_idx..=end_idx,
            std::iter::once(SurfaceNode {
                seq,
                kind,
                message,
                images,
                checkpoint,
            }),
        );
        self.generation = self.generation.saturating_add(1);
        Ok(seq)
    }

    /// Append one image/offload decision and apply it to the surface.
    pub fn append_image_offload(
        &mut self,
        targets: Vec<ImageOffloadTarget>,
    ) -> Result<u64, CompactionError> {
        if targets.is_empty() {
            return Err(CompactionError::InvalidRegion(
                "image/offload: data must contain a nonempty targets array".into(),
            ));
        }
        let mut seen_seqs = HashSet::new();
        for target in &targets {
            if target.image_indexes.is_empty() {
                return Err(CompactionError::InvalidRegion(format!(
                    "image/offload: target seq {} must carry nonempty imageIndexes",
                    target.seq
                )));
            }
            if !seen_seqs.insert(target.seq) {
                return Err(CompactionError::InvalidRegion(format!(
                    "image/offload: duplicate target seq {}",
                    target.seq
                )));
            }
            let Some(node) = self.surface.iter().find(|n| n.seq == target.seq) else {
                return Err(CompactionError::InvalidRegion(format!(
                    "image/offload: target seq {} is not a current surface node",
                    target.seq
                )));
            };
            if node.kind != NodeKind::User && node.kind != NodeKind::Tool {
                return Err(CompactionError::InvalidRegion(format!(
                    "image/offload: target seq {} must be user or tool input",
                    target.seq
                )));
            }
            let mut previous: Option<usize> = None;
            for &index in &target.image_indexes {
                if let Some(prev) = previous {
                    if index <= prev {
                        return Err(CompactionError::InvalidRegion(
                            "image/offload: imageIndexes must be strictly increasing".into(),
                        ));
                    }
                }
                previous = Some(index);
                match node.images.get(index) {
                    None => {
                        return Err(CompactionError::InvalidRegion(format!(
                            "image/offload: image index {index} does not exist on seq {}",
                            target.seq
                        )))
                    }
                    Some(img) if img.offloaded => {
                        return Err(CompactionError::InvalidRegion(
                            "image/offload: image index is already offloaded".into(),
                        ))
                    }
                    Some(_) => {}
                }
            }
        }
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::ImageOffload {
            seq,
            targets: targets.clone(),
        });
        for target in &targets {
            if let Some(node) = self.surface.iter_mut().find(|n| n.seq == target.seq) {
                for &index in &target.image_indexes {
                    if let Some(img) = node.images.get_mut(index) {
                        img.offloaded = true;
                    }
                }
            }
        }
        Ok(seq)
    }

    pub fn append_compaction_start(&mut self, lifecycle: &CompactionLifecycle) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::CompactionStart {
            seq,
            lifecycle: lifecycle.clone(),
        });
        seq
    }

    pub fn append_compaction_summary(
        &mut self,
        lifecycle: &CompactionLifecycle,
        summary: &str,
        raw_output: Option<String>,
        llm_stream_call: bool,
        shadowed_range: (u64, u64),
        shadowed_seqs: &[u64],
        shadowed_token_count: usize,
        summary_result: &SummaryResult,
    ) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::CompactionSummary {
            seq,
            lifecycle: lifecycle.clone(),
            summary: summary.to_string(),
            raw_output,
            llm_stream_call,
            shadowed_range,
            shadowed_seqs: shadowed_seqs.to_vec(),
            shadowed_token_count,
            provider: summary_result.provider.clone(),
            model: summary_result.model.clone(),
            max_tokens: summary_result.max_tokens,
            usage: summary_result.usage,
        });
        seq
    }

    pub fn append_compaction_end(
        &mut self,
        lifecycle: &CompactionLifecycle,
        error: Option<String>,
    ) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::CompactionEnd {
            seq,
            lifecycle: lifecycle.clone(),
            error,
        });
        seq
    }

    pub fn append_compaction_prune(
        &mut self,
        shadowed_range: (u64, u64),
        shadowed_seqs: &[u64],
        shadowed_token_count: usize,
    ) -> u64 {
        let seq = self.next_seq();
        self.log.push(SessionLogEvent::CompactionPrune {
            seq,
            shadowed_range,
            shadowed_seqs: shadowed_seqs.to_vec(),
            shadowed_token_count,
        });
        seq
    }

    /// Inspect open-turn, unmatched compaction start, and latest end-seed.
    pub fn inspect_entry_state(&self) -> EntryState {
        let mut state = EntryState::default();
        let mut compaction_known = false;
        let mut turn_known = false;
        for event in self.log.iter().rev() {
            if state.latest_end_seed_seq.is_none() {
                if let SessionLogEvent::SessionEndSeed { seq } = event {
                    state.latest_end_seed_seq = Some(*seq);
                }
            }
            if !compaction_known {
                match event {
                    SessionLogEvent::CompactionStart { seq, .. } => {
                        state.unmatched_compaction_start = Some(*seq);
                        compaction_known = true;
                    }
                    SessionLogEvent::CompactionEnd { .. } => compaction_known = true,
                    _ => {}
                }
            }
            if !turn_known {
                match event {
                    SessionLogEvent::TurnStart { turn, .. } => {
                        state.open_turn = Some(*turn);
                        turn_known = true;
                    }
                    SessionLogEvent::TurnEnd { .. } => turn_known = true,
                    _ => {}
                }
            }
            if compaction_known && turn_known && state.latest_end_seed_seq.is_some() {
                break;
            }
        }
        state
    }

    /// Latest logged request envelope.
    pub fn latest_request_header(&self) -> Option<RequestEnvelope> {
        self.log.iter().rev().find_map(|e| match e {
            SessionLogEvent::RequestHeader { header, .. } => Some(header.clone()),
            _ => None,
        })
    }

    /// Route of the latest completed assistant message, falling back to the latest header.
    pub fn answered_route(&self) -> Option<RouteTarget> {
        let mut latest_assistant_seq: Option<u64> = None;
        for event in self.log.iter().rev() {
            if let SessionLogEvent::Message {
                seq,
                kind: NodeKind::Assistant,
                ..
            } = event
            {
                latest_assistant_seq = Some(*seq);
                break;
            }
        }
        let Some(target_seq) = latest_assistant_seq else {
            return None;
        };
        self.log
            .iter()
            .filter_map(|e| match e {
                SessionLogEvent::RequestHeader { seq, header } if *seq <= target_seq => Some(
                    RouteTarget::new(header.provider.clone(), header.model.clone()),
                ),
                _ => None,
            })
            .next_back()
    }

    /// Convert the durable log to replay-meter events.
    pub fn meter_events(&self) -> Vec<MeterEvent> {
        let mut out = Vec::new();
        for event in &self.log {
            match event {
                SessionLogEvent::RequestHeader { seq, header } => {
                    out.push(MeterEvent::RequestHeader {
                        seq: *seq,
                        header: header.clone(),
                    });
                }
                SessionLogEvent::Message {
                    seq,
                    kind,
                    message,
                    images,
                    usage,
                    turn,
                    step,
                } => {
                    if *kind == NodeKind::Assistant {
                        out.push(MeterEvent::AssistantMessage {
                            seq: *seq,
                            turn: turn.unwrap_or(0),
                            step: step.unwrap_or(0),
                            message: message.clone(),
                            images: images.clone(),
                            usage: *usage,
                        });
                    } else {
                        out.push(MeterEvent::SurfaceAppend {
                            seq: *seq,
                            message: message.clone(),
                            images: images.clone(),
                        });
                    }
                }
                SessionLogEvent::Replacement {
                    seq,
                    message,
                    images,
                    start_seq,
                    end_seq,
                    ..
                } => {
                    out.push(MeterEvent::SurfaceReplace {
                        seq: *seq,
                        message: message.clone(),
                        images: images.clone(),
                        start_seq: *start_seq,
                        end_seq: *end_seq,
                    });
                }
                SessionLogEvent::CompactionSummary {
                    seq,
                    shadowed_range,
                    shadowed_seqs,
                    shadowed_token_count,
                    ..
                } => {
                    out.push(MeterEvent::ShadowPrice {
                        seq: *seq,
                        shadowed_range: *shadowed_range,
                        shadowed_seqs: shadowed_seqs.clone(),
                        shadowed_token_count: *shadowed_token_count,
                    });
                }
                SessionLogEvent::CompactionPrune {
                    seq,
                    shadowed_range,
                    shadowed_seqs,
                    shadowed_token_count,
                } => {
                    out.push(MeterEvent::ShadowPrice {
                        seq: *seq,
                        shadowed_range: *shadowed_range,
                        shadowed_seqs: shadowed_seqs.clone(),
                        shadowed_token_count: *shadowed_token_count,
                    });
                }
                SessionLogEvent::ImageOffload { seq, targets } => {
                    out.push(MeterEvent::ImageOffload {
                        seq: *seq,
                        targets: targets.clone(),
                    });
                }
                SessionLogEvent::TurnStart { .. }
                | SessionLogEvent::TurnEnd { .. }
                | SessionLogEvent::SessionEndSeed { .. }
                | SessionLogEvent::CompactionStart { .. }
                | SessionLogEvent::CompactionEnd { .. } => {}
            }
        }
        out
    }

    /// Current surface as metered nodes for the replay meter / estimator.
    pub fn metered_nodes(&self) -> Vec<MeteredSurfaceNode> {
        self.surface
            .iter()
            .map(|n| MeteredSurfaceNode {
                seq: n.seq,
                message: n.message.clone(),
                images: n.images.clone(),
            })
            .collect()
    }

    /// The current surface as a plain message list (agent loop adapter).
    pub fn to_messages(&self) -> Vec<ChatMessage> {
        self.surface.iter().map(|n| n.message.clone()).collect()
    }

    /// Synchronise the durable surface with an authoritative message list.
    ///
    /// The common agent-loop paths are append-only (new messages at the tail)
    /// and a tail rewrite (a compaction round replaced older messages with a
    /// checkpoint). A changed prefix is recorded as a shadow-priced replacement
    /// so meter projections stay bounded and exact.
    pub fn sync_from_messages(&mut self, messages: &[ChatMessage], images: &[Vec<SurfaceImage>]) {
        let common = self
            .surface
            .iter()
            .zip(messages.iter())
            .take_while(|(n, m)| message_eq(&n.message, m))
            .count();
        if common == self.surface.len() && common == messages.len() {
            return;
        }
        if common < self.surface.len() {
            if messages.len() <= common {
                // Pure truncation has no replacement message to anchor a
                // surface op; start a fresh log over the new message list.
                self.log.clear();
                self.surface.clear();
                self.generation = self.generation.saturating_add(1);
                for (index, message) in messages.iter().enumerate() {
                    let kind = NodeKind::of_message(message);
                    let imgs = images.get(index).cloned().unwrap_or_default();
                    self.append_message(kind, message.clone(), imgs);
                }
                return;
            }
            let start_seq = self.surface[common].seq;
            let end_seq = self.surface[self.surface.len() - 1].seq;
            let shadowed_seqs: Vec<u64> = self.surface[common..].iter().map(|n| n.seq).collect();
            let shadow_tokens: usize = self.surface[common..]
                .iter()
                .map(|n| {
                    estimate_message(&n.message)
                        + n.images
                            .iter()
                            .map(|i| {
                                crate::token_meter::estimate_structural_image(&i.mime, &i.base64)
                            })
                            .sum::<usize>()
                })
                .sum();
            self.append_compaction_prune((start_seq, end_seq), &shadowed_seqs, shadow_tokens);
            let first = &messages[common];
            let kind = NodeKind::of_message(first);
            let imgs = images.get(common).cloned().unwrap_or_default();
            let _ = self.append_replacement_event(
                kind,
                first.clone(),
                imgs,
                start_seq,
                end_seq,
                shadowed_seqs,
                None,
            );
            for (index, message) in messages.iter().enumerate().skip(common + 1) {
                let kind = NodeKind::of_message(message);
                let imgs = images.get(index).cloned().unwrap_or_default();
                self.append_message(kind, message.clone(), imgs);
            }
            return;
        }
        // Prefix unchanged: append the new tail.
        for (index, message) in messages.iter().enumerate().skip(self.surface.len()) {
            let kind = NodeKind::of_message(message);
            let imgs = images.get(index).cloned().unwrap_or_default();
            self.append_message(kind, message.clone(), imgs);
        }
    }
}

/// Structural message equality (ChatMessage has no PartialEq).
pub fn message_eq(a: &ChatMessage, b: &ChatMessage) -> bool {
    a.role == b.role
        && a.content == b.content
        && a.tool_call_id == b.tool_call_id
        && a.name == b.name
        && a.reasoning_content == b.reasoning_content
        && a.thinking_blocks == b.thinking_blocks
        && a.tool_calls.len() == b.tool_calls.len()
        && a.tool_calls.iter().zip(b.tool_calls.iter()).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.arguments == y.arguments
                && x.signature == y.signature
        })
}

// ===========================================================================
// Tool-call / tool-result pairing boundaries
// ===========================================================================

pub(super) fn prefix_balanced(nodes: &[SurfaceNode]) -> Result<bool, PairingError> {
    let mut pending: HashSet<String> = HashSet::new();
    for node in nodes {
        match node.kind {
            NodeKind::Assistant => {
                if !pending.is_empty() {
                    return Ok(false);
                }
                for call in &node.message.tool_calls {
                    if !pending.insert(call.id.clone()) {
                        return Err(PairingError::DuplicateCall(call.id.clone()));
                    }
                }
            }
            NodeKind::Tool => {
                let call_id = node.message.tool_call_id.clone().unwrap_or_default();
                if !pending.remove(&call_id) {
                    return Err(PairingError::OrphanResult {
                        seq: node.seq,
                        call_id,
                    });
                }
            }
            NodeKind::User | NodeKind::System => {
                if !pending.is_empty() {
                    return Ok(false);
                }
            }
        }
    }
    Ok(pending.is_empty())
}

/// Whether the current surface prefix strictly before seq is balanced.
pub fn tool_pairing_balanced_before(
    session: &CompactionSession,
    seq: u64,
) -> Result<bool, PairingError> {
    let Some(idx) = session.surface.iter().position(|n| n.seq == seq) else {
        return Err(PairingError::MissingSeq(seq));
    };
    prefix_balanced(&session.surface[..idx])
}

/// Whether the current surface prefix including seq is balanced.
pub fn tool_pairing_balanced_after(
    session: &CompactionSession,
    seq: u64,
) -> Result<bool, PairingError> {
    let Some(idx) = session.surface.iter().position(|n| n.seq == seq) else {
        return Err(PairingError::MissingSeq(seq));
    };
    prefix_balanced(&session.surface[..=idx])
}

pub(super) fn validate_surface_region(
    session: &CompactionSession,
    start: u64,
    end: u64,
) -> Result<SurfaceSelection, CompactionError> {
    let nodes = &session.surface;
    let start_idx = nodes.iter().position(|n| n.seq == start);
    let end_idx = nodes.iter().position(|n| n.seq == end);
    let (Some(start_idx), Some(end_idx)) = (start_idx, end_idx) else {
        return Err(CompactionError::InvalidRegion(format!(
            "compactRegion: {} not found in surface",
            if start_idx.is_none() {
                format!("start seq {start}")
            } else {
                format!("end seq {end}")
            }
        )));
    };
    if start_idx > end_idx {
        return Err(CompactionError::InvalidRegion(format!(
            "compactRegion: start seq {start} (position {start_idx}) is after end seq {end} (position {end_idx}) on the surface"
        )));
    }
    if start_idx == 0 && nodes[0].kind == NodeKind::System {
        return Err(CompactionError::InvalidRegion(
            "compactRegion: the selected range includes the protected initial system message"
                .into(),
        ));
    }
    if !tool_pairing_balanced_before(session, nodes[start_idx].seq)? {
        return Err(CompactionError::InvalidRegion(format!(
            "compactRegion: start seq {start} is not a balanced boundary (would split a step's tool-call/result pair)"
        )));
    }
    if !tool_pairing_balanced_after(session, nodes[end_idx].seq)? {
        return Err(CompactionError::InvalidRegion(format!(
            "compactRegion: end seq {end} is not a balanced boundary (would split a step, or the step is still open)"
        )));
    }
    Ok(SurfaceSelection {
        start,
        end,
        start_idx,
        end_idx,
        shadowed_seqs: nodes[start_idx..=end_idx].iter().map(|n| n.seq).collect(),
    })
}

/// Resolve the next range starting at the first non-system surface node while
/// retaining a priced recent tail and never splitting a tool-call/result pair.
pub fn select_compactable_range(
    session: &CompactionSession,
    measurement: &TokenMeasurement,
    retain_tokens: usize,
) -> Result<Option<(u64, u64)>, CompactionError> {
    let priced_nodes = &measurement.nodes;
    if priced_nodes.is_empty() {
        return Ok(None);
    }
    let surface_nodes = &session.surface;
    if surface_nodes.len() != priced_nodes.len()
        || surface_nodes
            .iter()
            .zip(priced_nodes.iter())
            .any(|(n, p)| n.seq != p.seq)
    {
        return Err(CompactionError::SurfaceChanged(
            "compaction: token-meter surface does not match the current session surface".into(),
        ));
    }
    let first_idx = if surface_nodes[0].kind == NodeKind::System {
        1
    } else {
        0
    };
    if first_idx >= priced_nodes.len() {
        return Ok(None);
    }
    let mut accumulated = 0usize;
    let mut keep_from_idx = priced_nodes.len();
    for index in (0..priced_nodes.len()).rev() {
        accumulated = accumulated.saturating_add(priced_nodes[index].tokens);
        keep_from_idx = index;
        if accumulated >= retain_tokens {
            break;
        }
    }
    if keep_from_idx <= first_idx {
        return Ok(None);
    }
    while keep_from_idx > first_idx {
        if tool_pairing_balanced_before(session, surface_nodes[keep_from_idx].seq)? {
            break;
        }
        keep_from_idx -= 1;
    }
    if keep_from_idx <= first_idx {
        return Ok(None);
    }
    let first = surface_nodes[first_idx].seq;
    let cutoff = surface_nodes[keep_from_idx - 1].seq;
    Ok(Some((first, cutoff)))
}

impl<'a> CompactionCall<'a> {
    pub fn new(
        summarizer: &'a dyn Summarizer,
        cancel: &'a CancelToken,
        tools: &'a [ToolSpec],
    ) -> Self {
        Self {
            header: None,
            conversation_route: None,
            model_info: ModelInfo::default(),
            tools,
            summarizer,
            cancel,
            pricing: None,
            flush: None,
        }
    }

    pub fn with_header(mut self, header: &'a RequestEnvelope) -> Self {
        self.header = Some(header);
        self
    }

    pub fn with_model_info(mut self, info: ModelInfo) -> Self {
        self.model_info = info;
        self
    }
}
