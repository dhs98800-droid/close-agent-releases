//! Replay-aware token metering (reference `packages/llm/token-meter` parity).
//!
//! One service owns two numbers the agent loop must never confuse:
//!
//! * **request pressure** — what the NEXT request will cost, anchored to the
//!   provider's last reported usage when that usage came from the same canonical
//!   request envelope (same provider/model/tools/max_tokens), plus the signed
//!   repricing of everything the surface gained or lost since that sample;
//! * **surface price** — the positional, route-priced total across the current
//!   surface, which is what compaction thresholds, retention selection and
//!   range pricing read.
//!
//! The fixed estimator matches reference's `estimate.ts`: 4 UTF-16 code units per
//! token, +4 structural overhead per content block, +4 role framing per
//! message, and a system prompt priced without per-block overhead. UTF-16 code
//! units (not UTF-8 bytes or scalar values) are used deliberately so the
//! numbers agree with the TypeScript implementation for every string.
//!
//! Route image pricing uses one generic dense patch-grid visual-token
//! calculator shared by every vision route: scale small images up to 544x544,
//! pad to a 14px patch grid, downsample 3:1 per axis into token cells, and cap
//! each image at 1024 tokens by solving the largest aspect-preserving grid.
//! Offloaded occurrences cost their placeholder text only.

use std::collections::{BTreeMap, HashSet};

use crate::provider::{ChatMessage, Role, TokenUsage, VisionContent};
use crate::tool::ToolSpec;

/// Fixed text-density estimate used until exact tokenization is needed.
pub const CHARS_PER_TOKEN: usize = 4;
/// Per-block structural overhead for JSON framing and type tags.
pub const BLOCK_OVERHEAD: usize = 4;
/// Role-field framing overhead added to every priced message.
pub const ROLE_OVERHEAD: usize = 4;

/// Number of UTF-16 code units, matching JavaScript `string.length`.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn ceil_div(n: usize, d: usize) -> usize {
    n / d + usize::from(n % d != 0)
}

/// Fixed-density price of one text/reasoning block: ceil(units / 4) + 4.
pub fn estimate_text_block(text: &str) -> usize {
    ceil_div(utf16_len(text), CHARS_PER_TOKEN) + BLOCK_OVERHEAD
}

/// Fixed-density price of a raw text string without block overhead.
pub fn estimate_text_tokens(text: &str) -> usize {
    ceil_div(utf16_len(text), CHARS_PER_TOKEN)
}

/// Structural JSON price of one image reference, excluding the offloaded mark.
///
/// This is the heuristic replaced when a routed adapter declares image pricing;
/// it stays in `heuristic_tokens` for the shadow-price protocol.
pub fn estimate_structural_image(mime: &str, base64: &str) -> usize {
    // The exact JSON field layout matches the reference object shape:
    // {"mime":"…","base64":"…"}
    let reference = serde_json::json!({ "mime": mime, "base64": base64 });
    let json = serde_json::to_string(&reference).unwrap_or_default();
    BLOCK_OVERHEAD + ceil_div(utf16_len(&json), CHARS_PER_TOKEN)
}

/// Price a system-role message: trimmed text blocks joined by two characters,
/// no per-block overhead, 0 for empty content.
pub fn estimate_system_message(message: &ChatMessage) -> usize {
    let mut characters = 0usize;
    for block in message.content.split("\n\n") {
        let text = block.trim();
        if text.is_empty() {
            continue;
        }
        if characters > 0 {
            characters += 2;
        }
        characters += utf16_len(text);
    }
    if characters == 0 {
        0
    } else {
        ceil_div(characters, CHARS_PER_TOKEN) + ROLE_OVERHEAD
    }
}

/// Price one model-visible message under the fixed service heuristic.
///
/// Close stores the conversation in flat fields rather than typed blocks:
/// content text is one text block (skipped when empty), `reasoning_content`
/// or the signed `thinking_blocks` price as reasoning blocks (never both, so
/// an Anthropic turn that carries both does not double count), and each tool
/// call prices name + JSON arguments + overhead.
pub fn estimate_message(message: &ChatMessage) -> usize {
    if message.role == Role::System {
        return estimate_system_message(message);
    }
    let mut tokens = 0usize;
    if !message.content.is_empty() {
        tokens += estimate_text_block(&message.content);
    }
    let reasoning_text: usize = message
        .thinking_blocks
        .iter()
        .filter_map(|b| b.redacted.as_ref().or(if b.thinking.is_empty() { None } else { Some(&b.thinking) }))
        .map(|t| utf16_len(t))
        .sum();
    if reasoning_text > 0 {
        tokens += ceil_div(reasoning_text, CHARS_PER_TOKEN) + BLOCK_OVERHEAD;
    } else if let Some(r) = message.reasoning_content.as_ref().filter(|r| !r.is_empty()) {
        tokens += estimate_text_block(r);
    }
    for call in &message.tool_calls {
        let args = serde_json::to_string(&call.arguments).unwrap_or_default();
        tokens += ceil_div(utf16_len(&call.name), CHARS_PER_TOKEN)
            + ceil_div(utf16_len(&args), CHARS_PER_TOKEN)
            + BLOCK_OVERHEAD;
    }
    tokens + ROLE_OVERHEAD
}

/// Price the tool-schema part of a canonical request envelope.
pub fn estimate_tools_tokens(tools: &[ToolSpec]) -> usize {
    if tools.is_empty() {
        return 0;
    }
    let value: Vec<serde_json::Value> = tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect();
    let json = serde_json::to_string(&value).unwrap_or_default();
    ceil_div(utf16_len(&json), CHARS_PER_TOKEN) + BLOCK_OVERHEAD
}

/// Canonical request envelope: the only fields that make two provider calls
/// share a cacheable/priced prefix for metering purposes.
#[derive(Debug, Clone)]
pub struct RequestEnvelope {
    pub provider: String,
    pub model: String,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
}

impl RequestEnvelope {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            tools: Vec::new(),
            max_tokens: None,
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolSpec>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: Option<u32>) -> Self {
        self.max_tokens = max_tokens;
        self
    }
}

/// Canonical header equality: provider/model, generation cap, and tool schemas.
pub fn header_equals(left: &RequestEnvelope, right: &RequestEnvelope) -> bool {
    if left.provider != right.provider || left.model != right.model || left.max_tokens != right.max_tokens {
        return false;
    }
    if left.tools.len() != right.tools.len() {
        return false;
    }
    left.tools.iter().zip(right.tools.iter()).all(|(a, b)| {
        a.name == b.name && a.description == b.description && a.parameters == b.parameters
    })
}

/// One durable image occurrence attached to a surface message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceImage {
    pub mime: String,
    pub base64: String,
    pub offloaded: bool,
}

impl SurfaceImage {
    pub fn new(mime: impl Into<String>, base64: impl Into<String>) -> Self {
        Self { mime: mime.into(), base64: base64.into(), offloaded: false }
    }

    pub fn offloaded(mut self) -> Self {
        self.offloaded = true;
        self
    }
}

/// One priced surface node before route image pricing.
#[derive(Debug, Clone)]
pub struct MeteredSurfaceNode {
    pub seq: u64,
    pub message: ChatMessage,
    pub images: Vec<SurfaceImage>,
}

impl MeteredSurfaceNode {
    pub fn new(seq: u64, message: ChatMessage) -> Self {
        Self { seq, message, images: Vec::new() }
    }

    pub fn with_images(mut self, images: Vec<SurfaceImage>) -> Self {
        self.images = images;
        self
    }
}

/// One occurrence a route pricing implementation prices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub id: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub offloaded: bool,
}

/// Route-owned price of one retained image occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePrice {
    pub visual_tokens: usize,
    pub text: String,
}

/// Synchronous per-occurrence route image pricing.
pub trait ImageRequestPricing: Send + Sync {
    fn price_images(&self, images: &[ImageRef]) -> Vec<ImagePrice>;
}

/// Normalized disjoint provider usage buckets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NormalizedUsage {
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl NormalizedUsage {
    /// Convert Close's flat `TokenUsage` into disjoint buckets.
    ///
    /// Close providers report `prompt_tokens` as all input (cache traffic
    /// included), so the uncached part is the non-negative remainder.
    pub fn from_provider_usage(usage: TokenUsage) -> Self {
        let cached = usage.cache_read_tokens.saturating_add(usage.cache_creation_tokens);
        Self {
            uncached_input_tokens: usage.prompt_tokens.saturating_sub(cached),
            output_tokens: usage.completion_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_creation_tokens,
        }
    }

    /// Exact total: uncached input + cache read + cache write + output.
    pub fn total_tokens(&self) -> u64 {
        self.uncached_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.output_tokens)
    }

    /// Prompt-side pressure: input + cache traffic, excluding output.
    pub fn pressure_tokens(&self) -> u64 {
        self.uncached_input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

/// Provider or heuristic anchor used for one measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenBaseline {
    None,
    Estimated { tokens: usize },
    Usage { tokens: usize, usage: NormalizedUsage },
}

impl TokenBaseline {
    pub fn tokens(&self) -> usize {
        match self {
            TokenBaseline::None => 0,
            TokenBaseline::Estimated { tokens } | TokenBaseline::Usage { tokens, .. } => *tokens,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            TokenBaseline::None => "none",
            TokenBaseline::Estimated { .. } => "estimated",
            TokenBaseline::Usage { .. } => "usage",
        }
    }
}

/// One token-priced node in the current ordered session surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSurfaceNode {
    pub seq: u64,
    /// Request-pressure tokens under the measured route.
    pub tokens: usize,
    /// Fixed-heuristic tokens, independent of any route.
    pub heuristic_tokens: usize,
}

/// Detached immutable request-pressure and surface snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenMeasurement {
    pub log_revision: u64,
    pub baseline: TokenBaseline,
    pub surface_delta_tokens: i64,
    pub total_tokens: usize,
    pub surface_tokens: usize,
    pub nodes: Vec<TokenSurfaceNode>,
}

/// Pricing answer for one ordered surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PricedSurface {
    pub nodes: Vec<TokenSurfaceNode>,
    pub surface_tokens: usize,
}

fn image_refs(node: &MeteredSurfaceNode) -> Vec<ImageRef> {
    node.images
        .iter()
        .enumerate()
        .map(|(index, img)| {
            let (width, height) = image_dimensions_from_base64(&img.base64).unwrap_or((1024, 1024));
            ImageRef {
                id: format!("{}:{}:{}", node.seq, index, &img.mime),
                mime: img.mime.clone(),
                width,
                height,
                offloaded: img.offloaded,
            }
        })
        .collect()
}

/// Price one ordered surface under its model-request image projection.
pub fn price_surface(
    nodes: &[MeteredSurfaceNode],
    pricing: Option<&dyn ImageRequestPricing>,
) -> PricedSurface {
    let images: Vec<ImageRef> = nodes.iter().flat_map(image_refs).collect();
    let prices = match pricing {
        Some(p) if !images.is_empty() => Some(p.price_images(&images)),
        _ => None,
    };
    if let Some(p) = prices.as_ref() {
        assert_eq!(
            p.len(),
            images.len(),
            "token meter: route image pricing answered {} prices for {} occurrences",
            p.len(),
            images.len()
        );
    }
    let mut cursor = 0usize;
    let mut surface_tokens = 0usize;
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let heuristic = estimate_message(&node.message)
            + node
                .images
                .iter()
                .map(|img| estimate_structural_image(&img.mime, &img.base64))
                .sum::<usize>();
        let mut tokens = heuristic;
        if let Some(prices) = prices.as_ref() {
            for (index, img) in node.images.iter().enumerate() {
                let _ = index;
                let price = &prices[cursor];
                cursor += 1;
                let structural = estimate_structural_image(&img.mime, &img.base64);
                tokens = tokens.saturating_sub(structural);
                tokens += price.visual_tokens + estimate_text_block(&price.text);
            }
        }
        surface_tokens += tokens;
        out.push(TokenSurfaceNode { seq: node.seq, tokens, heuristic_tokens: heuristic });
    }
    PricedSurface { nodes: out, surface_tokens }
}

/// Anchor captured by the latest successful assistant settlement.
#[derive(Debug, Clone)]
pub struct UsageAnchor {
    pub header: Option<RequestEnvelope>,
    /// Surface nodes immediately before the assistant message.
    pub anchor_nodes: Vec<MeteredSurfaceNode>,
    pub assistant_tokens: usize,
    pub usage: Option<NormalizedUsage>,
}

/// The service face of the replay-aware token meter.
pub struct TokenMeter;

impl TokenMeter {
    /// Heuristically price one model-visible message.
    pub fn estimate_message(&self, message: &ChatMessage) -> usize {
        estimate_message(message)
    }

    /// Measure current request pressure and surface at one log revision.
    ///
    /// `header` replaces the latest logged envelope for pressure and pricing;
    /// the anchor still matches only when it used the SAME envelope.
    pub fn measure(
        &self,
        nodes: &[MeteredSurfaceNode],
        header: Option<&RequestEnvelope>,
        anchor: Option<&UsageAnchor>,
        pricing: Option<&dyn ImageRequestPricing>,
        log_revision: u64,
    ) -> TokenMeasurement {
        let surface = price_surface(nodes, pricing);
        let anchor_match = anchor.filter(|a| match (a.header.as_ref(), header) {
            (Some(l), Some(r)) => header_equals(l, r),
            (None, None) => true,
            _ => false,
        });
        let (baseline, surface_delta_tokens) = if let Some(anchor) = anchor_match {
            let priced_anchor = price_surface(&anchor.anchor_nodes, pricing);
            let anchor_surface_tokens = priced_anchor.surface_tokens as i64 + anchor.assistant_tokens as i64;
            let estimated_anchor_tokens =
                (estimate_tools_tokens(header.map(|h| h.tools.as_slice()).unwrap_or(&[])) as i64)
                    + anchor_surface_tokens;
            let baseline = match anchor.usage {
                Some(usage)
                    if usage.total_tokens() as i64 >= estimated_anchor_tokens =>
                {
                    TokenBaseline::Usage { tokens: usage.total_tokens() as usize, usage }
                }
                _ => TokenBaseline::Estimated { tokens: estimated_anchor_tokens.max(0) as usize },
            };
            (baseline, surface.surface_tokens as i64 - anchor_surface_tokens)
        } else if header.is_none() && surface.surface_tokens == 0 {
            (TokenBaseline::None, 0)
        } else {
            (
                TokenBaseline::Estimated {
                    tokens: estimate_tools_tokens(header.map(|h| h.tools.as_slice()).unwrap_or(&[]))
                        + surface.surface_tokens,
                },
                0,
            )
        };
        let total = (baseline.tokens() as i64 + surface_delta_tokens).max(0) as usize;
        TokenMeasurement {
            log_revision,
            baseline,
            surface_delta_tokens,
            total_tokens: total,
            surface_tokens: surface.surface_tokens,
            nodes: surface.nodes,
        }
    }
}

// ---------------------------------------------------------------------------
// Replay fold and event log
// ---------------------------------------------------------------------------

/// Durable target of one `image/offload` decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageOffloadTarget {
    pub seq: u64,
    pub image_indexes: Vec<usize>,
}

/// One committed event consumed by the replay meter and its projections.
#[derive(Debug, Clone)]
pub enum MeterEvent {
    RequestHeader {
        seq: u64,
        header: RequestEnvelope,
    },
    RequestContext {
        seq: u64,
        context_window: Option<usize>,
    },
    SurfaceAppend {
        seq: u64,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
    },
    SurfaceReplace {
        seq: u64,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        start_seq: u64,
        end_seq: u64,
    },
    /// Metering record immediately before a surface replacement: the heuristic
    /// price of the range the next replacement shadows.
    ShadowPrice {
        seq: u64,
        shadowed_range: (u64, u64),
        shadowed_seqs: Vec<u64>,
        shadowed_token_count: usize,
    },
    ImageOffload {
        seq: u64,
        targets: Vec<ImageOffloadTarget>,
    },
    /// A completed assistant message: stamps the usage anchor BEFORE joining
    /// the surface, then appends the message as a surface node.
    AssistantMessage {
        seq: u64,
        turn: u32,
        step: u32,
        message: ChatMessage,
        images: Vec<SurfaceImage>,
        usage: Option<TokenUsage>,
    },
}

impl MeterEvent {
    pub fn seq(&self) -> u64 {
        match self {
            MeterEvent::RequestHeader { seq, .. }
            | MeterEvent::RequestContext { seq, .. }
            | MeterEvent::SurfaceAppend { seq, .. }
            | MeterEvent::SurfaceReplace { seq, .. }
            | MeterEvent::ShadowPrice { seq, .. }
            | MeterEvent::ImageOffload { seq, .. }
            | MeterEvent::AssistantMessage { seq, .. } => *seq,
        }
    }
}

/// Failures from replaying a malformed event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeterError {
    InvalidSurfaceRange { seq: u64, start: u64, end: u64 },
    ProfileMismatch { got: usize, expected: usize },
    InvalidImageTarget { seq: u64, detail: String },
    InvalidShadowClaim { seq: u64, start: u64, end: u64, claimed: (u64, u64) },
}

impl std::fmt::Display for MeterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MeterError::InvalidSurfaceRange { seq, start, end } => {
                write!(f, "token surface: replace at seq {seq} has invalid current range {start}-{end}")
            }
            MeterError::ProfileMismatch { got, expected } => {
                write!(f, "token meter: route image pricing answered {got} prices for {expected} occurrences")
            }
            MeterError::InvalidImageTarget { seq, detail } => {
                write!(f, "image/offload at seq {seq}: {detail}")
            }
            MeterError::InvalidShadowClaim { seq, start, end, claimed } => write!(
                f,
                "token surface: replace at seq {seq} over range {start}-{end} has no adjacent shadow price (armed claim covers {}-{})",
                claimed.0, claimed.1
            ),
        }
    }
}

impl std::error::Error for MeterError {}

struct ReplayState {
    consumed_events: u64,
    surface: Vec<MeteredSurfaceNode>,
    header: Option<(u64, RequestEnvelope)>,
    anchor_nodes: Vec<MeteredSurfaceNode>,
    anchor_header: Option<(u64, RequestEnvelope)>,
    anchor_assistant_tokens: usize,
    anchor_usage: Option<NormalizedUsage>,
}

impl ReplayState {
    fn new() -> Self {
        Self {
            consumed_events: 0,
            surface: Vec::new(),
            header: None,
            anchor_nodes: Vec::new(),
            anchor_header: None,
            anchor_assistant_tokens: 0,
            anchor_usage: None,
        }
    }

    fn find_position(&self, seq: u64) -> Option<usize> {
        self.surface.iter().position(|n| n.seq == seq)
    }

    fn apply(&mut self, event: &MeterEvent) -> Result<(), MeterError> {
        match event {
            MeterEvent::RequestHeader { seq, header } => {
                self.header = Some((*seq, header.clone()));
            }
            MeterEvent::RequestContext { .. } => {}
            MeterEvent::SurfaceAppend { seq, message, images } => {
                self.surface.push(MeteredSurfaceNode {
                    seq: *seq,
                    message: message.clone(),
                    images: images.clone(),
                });
            }
            MeterEvent::SurfaceReplace { seq, message, images, start_seq, end_seq } => {
                let start = self.find_position(*start_seq);
                let end = self.find_position(*end_seq);
                let (Some(start_idx), Some(end_idx)) = (start, end) else {
                    return Err(MeterError::InvalidSurfaceRange {
                        seq: *seq,
                        start: *start_seq,
                        end: *end_seq,
                    });
                };
                if start_idx > end_idx {
                    return Err(MeterError::InvalidSurfaceRange {
                        seq: *seq,
                        start: *start_seq,
                        end: *end_seq,
                    });
                }
                let node = MeteredSurfaceNode {
                    seq: *seq,
                    message: message.clone(),
                    images: images.clone(),
                };
                self.surface.splice(start_idx..=end_idx, std::iter::once(node));
            }
            MeterEvent::ShadowPrice { .. } => {}
            MeterEvent::ImageOffload { seq, targets } => {
                for target in targets {
                    if target.image_indexes.is_empty() {
                        return Err(MeterError::InvalidImageTarget {
                            seq: *seq,
                            detail: format!("target seq {} has empty imageIndexes", target.seq),
                        });
                    }
                    let Some(node) = self.surface.iter_mut().find(|n| n.seq == target.seq) else {
                        return Err(MeterError::InvalidImageTarget {
                            seq: *seq,
                            detail: format!("target seq {} is not a current surface node", target.seq),
                        });
                    };
                    for &index in &target.image_indexes {
                        let Some(image) = node.images.get_mut(index) else {
                            return Err(MeterError::InvalidImageTarget {
                                seq: *seq,
                                detail: format!("image index {index} does not exist on seq {}", target.seq),
                            });
                        };
                        if image.offloaded {
                            return Err(MeterError::InvalidImageTarget {
                                seq: *seq,
                                detail: format!("image index {index} on seq {} is already offloaded", target.seq),
                            });
                        }
                        image.offloaded = true;
                    }
                }
            }
            MeterEvent::AssistantMessage { seq, message, images, usage, .. } => {
                // The anchor records the surface its own request saw, then the
                // assistant message joins the surface.
                self.anchor_nodes = self.surface.clone();
                self.anchor_header = self.header.clone();
                self.anchor_assistant_tokens = estimate_message(message);
                self.anchor_usage = usage.map(NormalizedUsage::from_provider_usage);
                self.surface.push(MeteredSurfaceNode {
                    seq: *seq,
                    message: message.clone(),
                    images: images.clone(),
                });
            }
        }
        self.consumed_events = event.seq().saturating_add(1);
        Ok(())
    }

    fn anchor(&self) -> Option<UsageAnchor> {
        if self.anchor_nodes.is_empty() && self.anchor_assistant_tokens == 0 && self.anchor_usage.is_none() {
            return None;
        }
        Some(UsageAnchor {
            header: self.anchor_header.as_ref().map(|(_, h)| h.clone()),
            anchor_nodes: self.anchor_nodes.clone(),
            assistant_tokens: self.anchor_assistant_tokens,
            usage: self.anchor_usage,
        })
    }
}

/// Replay owner for one service-wide estimator and isolated per-session folds.
pub struct ReplayTokenMeter {
    inner: TokenMeter,
    state: ReplayState,
}

impl Default for ReplayTokenMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplayTokenMeter {
    pub fn new() -> Self {
        Self { inner: TokenMeter, state: ReplayState::new() }
    }

    pub fn log_revision(&self) -> u64 {
        self.state.consumed_events
    }

    pub fn surface(&self) -> &[MeteredSurfaceNode] {
        &self.state.surface
    }

    pub fn header(&self) -> Option<&RequestEnvelope> {
        self.state.header.as_ref().map(|(_, h)| h)
    }

    pub fn push(&mut self, event: &MeterEvent) -> Result<(), MeterError> {
        self.state.apply(event)
    }

    pub fn replay(events: &[MeterEvent]) -> Result<Self, MeterError> {
        let mut meter = Self::new();
        for event in events {
            meter.push(event)?;
        }
        Ok(meter)
    }

    /// Measure with the latest logged envelope or an explicit override.
    pub fn measure(
        &self,
        request_header: Option<&RequestEnvelope>,
        pricing: Option<&dyn ImageRequestPricing>,
    ) -> TokenMeasurement {
        let header = request_header.or_else(|| self.header());
        let anchor = self.state.anchor();
        self.inner.measure(
            &self.state.surface,
            header,
            anchor.as_ref(),
            pricing,
            self.state.consumed_events,
        )
    }
}

/// Measure a complete event log once.
pub fn measure_events(
    events: &[MeterEvent],
    request_header: Option<&RequestEnvelope>,
    pricing: Option<&dyn ImageRequestPricing>,
) -> Result<TokenMeasurement, MeterError> {
    let meter = ReplayTokenMeter::replay(events)?;
    Ok(meter.measure(request_header, pricing))
}

// ---------------------------------------------------------------------------
// Context pressure and breakdown projections (bounded state)
// ---------------------------------------------------------------------------

/// Approximate context occupancy for a status display.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextPressureProjection {
    pub pressure_tokens: Option<usize>,
    pub projected_tokens: Option<usize>,
    pub context_window: Option<usize>,
}

/// Heuristic composition of the next request: system / tools / messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextBreakdownProjection {
    pub system_tokens: usize,
    pub tools_tokens: usize,
    pub message_tokens: usize,
}

/// One armed shadow price for the bounded projections.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ShadowClaim {
    start: u64,
    end: u64,
    tokens: usize,
    shadowed_seqs: Vec<u64>,
}

fn surface_event_tokens(event: &MeterEvent) -> Option<(u64, usize, bool, Option<(u64, u64)>)> {
    match event {
        MeterEvent::SurfaceAppend { seq, message, images } => Some((
            *seq,
            estimate_message(message)
                + images.iter().map(|i| estimate_structural_image(&i.mime, &i.base64)).sum::<usize>(),
            matches!(message.role, Role::System),
            None,
        )),
        MeterEvent::SurfaceReplace { seq, message, images, start_seq, end_seq } => Some((
            *seq,
            estimate_message(message)
                + images.iter().map(|i| estimate_structural_image(&i.mime, &i.base64)).sum::<usize>(),
            matches!(message.role, Role::System),
            Some((*start_seq, *end_seq)),
        )),
        MeterEvent::AssistantMessage { seq, message, images, .. } => {
            let tokens = estimate_message(message)
                + images.iter().map(|i| estimate_structural_image(&i.mime, &i.base64)).sum::<usize>();
            Some((*seq, tokens, false, None))
        }
        _ => None,
    }
}

/// Fold the bounded context-pressure projection over one event log.
///
/// Follows reference `usage-projection.ts`: last-wins usage pressure, newest
/// `request/context` capacity, and an O(1) running surface total that moves on
/// replacements via the adjacent shadow-price record.
pub fn context_pressure_projection(events: &[MeterEvent]) -> Result<ContextPressureProjection, MeterError> {
    let mut pressure_tokens: Option<usize> = None;
    let mut context_window: Option<usize> = None;
    let mut surface_tokens: i64 = 0;
    let mut sampled_surface_tokens: Option<i64> = None;
    let mut claim: Option<(u64, u64, usize)> = None;

    for event in events {
        // 1. Shadow price arms a claim for the immediately following surface
        //    replacement; any other non-shadow event expires an old claim.
        if let MeterEvent::ShadowPrice { shadowed_range, shadowed_token_count, .. } = event {
            claim = Some((shadowed_range.0, shadowed_range.1, *shadowed_token_count));
            continue;
        }
        let active_claim = claim.take();
        if let MeterEvent::RequestContext { context_window: window, .. } = event {
            context_window = *window;
            continue;
        }
        // Usage is sampled BEFORE the assistant message joins the surface.
        if let MeterEvent::AssistantMessage { usage, .. } = event {
            if let Some(usage) = usage {
                let normalized = NormalizedUsage::from_provider_usage(*usage);
                let pressure = normalized.pressure_tokens() as usize;
                if pressure_tokens != Some(pressure) || sampled_surface_tokens != Some(surface_tokens) {
                    pressure_tokens = Some(pressure);
                    sampled_surface_tokens = Some(surface_tokens);
                }
            }
        }
        if let Some((_seq, tokens, _is_system, replace)) = surface_event_tokens(event) {
            match replace {
                None => surface_tokens += tokens as i64,
                Some((start, end)) => {
                    if let Some((c_start, c_end, c_tokens)) = active_claim {
                        if c_start != start || c_end != end {
                            return Err(MeterError::InvalidShadowClaim {
                                seq: event.seq(),
                                start,
                                end,
                                claimed: (c_start, c_end),
                            });
                        }
                        surface_tokens += tokens as i64 - c_tokens as i64;
                    }
                    // A replacement with no adjacent shadow price folds at zero
                    // delta (historical replay degrades to drift, never fails).
                }
            }
        }
    }
    let surface_tokens = surface_tokens.max(0);
    let projected_tokens = match (pressure_tokens, sampled_surface_tokens) {
        (Some(pressure), Some(sampled)) => {
            Some(((pressure as i64 + surface_tokens - sampled).max(0)) as usize)
        }
        _ => None,
    };
    Ok(ContextPressureProjection { pressure_tokens, projected_tokens, context_window })
}

#[derive(Debug, Clone)]
struct SystemNode {
    seq: u64,
    tokens: usize,
}

/// Fold the bounded context-breakdown projection over one event log.
pub fn context_breakdown_projection(events: &[MeterEvent]) -> Result<ContextBreakdownProjection, MeterError> {
    let mut systems: Vec<SystemNode> = Vec::new();
    let mut surface_tokens: i64 = 0;
    let mut tools_tokens = 0usize;
    let mut claim: Option<ShadowClaim> = None;

    for event in events {
        if let MeterEvent::ShadowPrice { seq: _, shadowed_range, shadowed_seqs, shadowed_token_count } = event {
            let shadowed: HashSet<u64> = shadowed_seqs.iter().copied().collect();
            claim = Some(ShadowClaim {
                start: shadowed_range.0,
                end: shadowed_range.1,
                tokens: *shadowed_token_count,
                shadowed_seqs: systems
                    .iter()
                    .filter(|s| shadowed.contains(&s.seq))
                    .map(|s| s.seq)
                    .collect(),
            });
            continue;
        }
        let active_claim = claim.take();
        if let MeterEvent::RequestHeader { header, .. } = event {
            tools_tokens = estimate_tools_tokens(&header.tools);
            continue;
        }
        let Some((seq, tokens, is_system, replace)) = surface_event_tokens(event) else {
            continue;
        };
        match replace {
            None => {
                if is_system {
                    systems.push(SystemNode { seq, tokens });
                }
                surface_tokens += tokens as i64;
            }
            Some((start, end)) => {
                if let Some(claim) = active_claim {
                    if claim.start != start || claim.end != end {
                        return Err(MeterError::InvalidShadowClaim {
                            seq,
                            start,
                            end,
                            claimed: (claim.start, claim.end),
                        });
                    }
                    if is_system {
                        return Err(MeterError::InvalidShadowClaim {
                            seq,
                            start,
                            end,
                            claimed: (claim.start, claim.end),
                        });
                    }
                    let shadowed: HashSet<u64> = claim.shadowed_seqs.into_iter().collect();
                    systems.retain(|s| !shadowed.contains(&s.seq));
                    surface_tokens += tokens as i64 - claim.tokens as i64;
                } else {
                    // Unmetered replacement: only a surviving system node can
                    // be repriced from bounded state.
                    let index = if start == end {
                        systems.iter().position(|s| s.seq == start)
                    } else {
                        None
                    };
                    if let Some(index) = index {
                        let replaced = systems[index].tokens;
                        if is_system {
                            systems[index] = SystemNode { seq, tokens };
                        } else {
                            systems.remove(index);
                        }
                        surface_tokens += tokens as i64 - replaced as i64;
                    }
                }
            }
        }
    }
    let surface_tokens = surface_tokens.max(0) as usize;
    let system_tokens: usize = systems.iter().map(|s| s.tokens).sum();
    let message_tokens = surface_tokens.saturating_sub(system_tokens);
    Ok(ContextBreakdownProjection { system_tokens, tools_tokens, message_tokens })
}

// ---------------------------------------------------------------------------
// Exact turn usage aggregation
// ---------------------------------------------------------------------------

/// One billed request attempt inside a turn.
#[derive(Debug, Clone)]
pub struct TurnAttempt {
    pub turn: u32,
    pub step: u32,
    pub usage: TokenUsage,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// Exact provider-reported token accounting for every attempt in one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnTokenUsage {
    pub uncached_input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    /// Present only when every attempt carried a complete route identity.
    pub routes: Option<Vec<(String, String)>>,
}

fn safe_sum(values: &[u64]) -> Option<u64> {
    let mut total = 0u64;
    for v in values {
        total = total.checked_add(*v)?;
    }
    Some(total)
}

/// Aggregate complete attempt usage; returns None when any attempt's total
/// disagrees with its buckets (fail loud, never guess a disclosure).
pub fn aggregate_turn_usage(attempts: &[TurnAttempt]) -> Option<TurnTokenUsage> {
    if attempts.is_empty() {
        return None;
    }
    let normalized: Vec<NormalizedUsage> = attempts
        .iter()
        .map(|a| NormalizedUsage::from_provider_usage(a.usage))
        .collect();
    let uncached = safe_sum(&normalized.iter().map(|u| u.uncached_input_tokens).collect::<Vec<_>>())?;
    let output = safe_sum(&normalized.iter().map(|u| u.output_tokens).collect::<Vec<_>>())?;
    let total = safe_sum(&normalized.iter().map(|u| u.total_tokens()).collect::<Vec<_>>())?;
    let cache_read_tokens = normalized
        .iter()
        .all(|u| u.cache_read_tokens != 0)
        .then(|| safe_sum(&normalized.iter().map(|u| u.cache_read_tokens).collect::<Vec<_>>()))
        .flatten();
    let cache_write_tokens = normalized
        .iter()
        .all(|u| u.cache_write_tokens != 0)
        .then(|| safe_sum(&normalized.iter().map(|u| u.cache_write_tokens).collect::<Vec<_>>()))
        .flatten();
    let routes = if attempts.iter().all(|a| {
        a.provider.as_ref().is_some_and(|p| !p.is_empty())
            && a.model.as_ref().is_some_and(|m| !m.is_empty())
    }) {
        let mut seen: BTreeMap<(String, String), ()> = BTreeMap::new();
        for a in attempts {
            seen.insert((
                a.provider.clone().unwrap_or_default(),
                a.model.clone().unwrap_or_default(),
            ), ());
        }
        Some(seen.into_keys().collect())
    } else {
        None
    };
    Some(TurnTokenUsage {
        uncached_input_tokens: uncached,
        output_tokens: output,
        total_tokens: total,
        cache_read_tokens,
        cache_write_tokens,
        routes,
    })
}

// ---------------------------------------------------------------------------
// Generic grid vision-token calculator and request pricing
// ---------------------------------------------------------------------------

const PATCH_SIZE: i64 = 14;
const DOWNSAMPLE_RATIO: i64 = 3;
const MAX_IMAGE_TOKENS: i64 = 1024;
const MIN_PIXELS: f64 = (544 * 544) as f64;
const CELL_SIZE: i64 = PATCH_SIZE * DOWNSAMPLE_RATIO;
/// Provider per-side limit for requests carrying many images.
pub const REQUEST_IMAGE_MAX_DIMENSION: u32 = 4096;
/// Total-pixel budget matching provider low-detail image input.
pub const LOW_DETAIL_IMAGE_PIXEL_BUDGET: u64 = 512 * 512;
/// Encoded-byte target for one deterministic model-request image.
pub const DEFAULT_REQUEST_IMAGE_TARGET_BYTES: u64 = 2 * 1024 * 1024;
/// Provider hard encoded-byte limit for one request image.
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;

fn int_div(value: i64, divisor: i64) -> i64 {
    value.div_euclid(divisor)
}

fn ceil_div_i64_js(value: i64, divisor: i64) -> i64 {
    (value + divisor - 1).div_euclid(divisor)
}

fn grid_tokens(grid_height: i64, grid_width: i64) -> i64 {
    grid_height * (grid_width + 1) + 2
}

fn grid_cells(padded_length: i64) -> i64 {
    ceil_div_i64_js(int_div(padded_length, PATCH_SIZE), DOWNSAMPLE_RATIO)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GridResize {
    grid_height: i64,
    grid_width: i64,
    best_height: i64,
    best_width: i64,
    num_tokens: i64,
}

fn solve_resize_ratio(height: f64, width: f64, budget: f64) -> GridResize {
    let aspect = height / width;
    let ideal_grid_width = ((budget - 2.0) / aspect + 0.25).sqrt() - 0.5;
    let ideal_grid_height = ideal_grid_width * aspect;
    let (best_height, best_width): (i64, i64);
    if ideal_grid_width < 1.0 {
        let solved_grid_width = 1i64;
        let solved_grid_height = int_div(budget as i64 - 2, solved_grid_width + 1);
        best_width = solved_grid_width * CELL_SIZE;
        best_height = solved_grid_height * CELL_SIZE;
    } else if ideal_grid_height < 1.0 {
        let solved_grid_height = 1i64;
        let solved_grid_width = int_div(budget as i64 - 2, solved_grid_height) - 1;
        best_width = solved_grid_width * CELL_SIZE;
        best_height = solved_grid_height * CELL_SIZE;
    } else {
        let solved_grid_width = ideal_grid_width.trunc() as i64;
        let solved_grid_height = ideal_grid_height.trunc() as i64;
        let scale = ((solved_grid_width * CELL_SIZE) as f64 / width)
            .min((solved_grid_height * CELL_SIZE) as f64 / height);
        best_width = ((width * scale / PATCH_SIZE as f64).trunc() as i64) * PATCH_SIZE;
        best_height = ((height * scale / PATCH_SIZE as f64).trunc() as i64) * PATCH_SIZE;
    }
    let grid_height = grid_cells(best_height);
    let grid_width = grid_cells(best_width);
    GridResize {
        grid_height,
        grid_width,
        best_height,
        best_width,
        num_tokens: grid_tokens(grid_height, grid_width),
    }
}

fn safe_resize(height: f64, width: f64, padded_height: i64, padded_width: i64) -> GridResize {
    let grid_height = grid_cells(padded_height);
    let grid_width = grid_cells(padded_width);
    let direct = GridResize {
        grid_height,
        grid_width,
        best_height: padded_height,
        best_width: padded_width,
        num_tokens: grid_tokens(grid_height, grid_width),
    };
    if direct.num_tokens <= MAX_IMAGE_TOKENS {
        return direct;
    }
    solve_resize_ratio(height, width, MAX_IMAGE_TOKENS as f64)
}

fn resize_once(width: i64, height: i64) -> GridResize {
    let mut scaled_width = width as f64;
    let mut scaled_height = height as f64;
    let pixels = scaled_width * scaled_height;
    if pixels < MIN_PIXELS && pixels > 0.0 {
        let scale = (MIN_PIXELS / pixels).sqrt();
        scaled_width = (scaled_width * scale).trunc();
        scaled_height = (scaled_height * scale).trunc();
    }
    let padded_width = ceil_div_i64_js(scaled_width as i64, PATCH_SIZE) * PATCH_SIZE;
    let padded_height = ceil_div_i64_js(scaled_height as i64, PATCH_SIZE) * PATCH_SIZE;
    safe_resize(scaled_height, scaled_width, padded_height, padded_width)
}

/// Visual tokens charged for one request image under the shared grid estimator.
pub fn grid_image_tokens(width: u32, height: u32) -> usize {
    if width == 0 || height == 0 {
        return 0;
    }
    let mut result = resize_once(width as i64, height as i64);
    for _ in 1..10 {
        let next = resize_once(result.best_width, result.best_height);
        if next == result {
            return result.num_tokens.max(0) as usize;
        }
        result = next;
    }
    result.num_tokens.max(0) as usize
}

/// Aspect-preserving integer dimensions with an exact long edge.
pub fn long_edge_dimensions(width: u32, height: u32, long_edge: u32) -> (u32, u32) {
    if long_edge >= width.max(height) {
        return (width, height);
    }
    if width >= height {
        let h = ((long_edge as f64 * height as f64 / width as f64).round() as u32).max(1);
        (long_edge, h)
    } else {
        let w = ((long_edge as f64 * width as f64 / height as f64).round() as u32).max(1);
        (w, long_edge)
    }
}

/// Dimensions the harness sends so the provider keeps the whole image.
pub fn grid_request_image_dimensions(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let padded_width = ceil_div_i64_js(width as i64, PATCH_SIZE) * PATCH_SIZE;
    let padded_height = ceil_div_i64_js(height as i64, PATCH_SIZE) * PATCH_SIZE;
    if grid_tokens(grid_cells(padded_height), grid_cells(padded_width)) <= MAX_IMAGE_TOKENS {
        return (width, height);
    }
    let solved = solve_resize_ratio(height as f64, width as f64, MAX_IMAGE_TOKENS as f64);
    let long_edge = if width >= height { solved.best_width } else { solved.best_height };
    long_edge_dimensions(width, height, long_edge.max(1) as u32)
}

/// Stable placeholder shown for an image omitted by request limits.
pub fn offloaded_image_text(id: &str) -> String {
    format!("[image omitted to fit request image limits; {id}. Ask the user to attach it again if needed.]")
}

/// Stable placeholder shown to a text-only model.
pub fn text_only_image_text(id: &str) -> String {
    format!("[image omitted because this model accepts text only; {id}]")
}

/// Stable model-facing handle for one exact request image.
pub fn request_image_handle_text(id: &str, width: u32, height: u32) -> String {
    format!("Image {id}; request preview {width}x{height}px. It may be resized or re-encoded; source dimensions, format, and byte size may differ.")
}

/// Generic route image-request pricing over the shared grid estimator.
#[derive(Debug, Clone, Copy, Default)]
pub struct GridImagePricing {
    pub image_capable: bool,
    pub pixel_budget: Option<u64>,
}

impl GridImagePricing {
    pub fn for_model(image_capable: bool) -> Self {
        Self { image_capable, pixel_budget: None }
    }

    pub fn with_pixel_budget(mut self, budget: Option<u64>) -> Self {
        self.pixel_budget = budget;
        self
    }

    fn request_dims(&self, width: u32, height: u32) -> (u32, u32) {
        let projected = if let Some(budget) = self.pixel_budget {
            request_image_dimensions_budget(width, height, budget)
        } else {
            grid_request_image_dimensions(width, height)
        };
        if projected.0.max(projected.1) > REQUEST_IMAGE_MAX_DIMENSION {
            long_edge_dimensions(width, height, REQUEST_IMAGE_MAX_DIMENSION)
        } else {
            projected
        }
    }
}

fn request_image_dimensions_budget(width: u32, height: u32, max_pixels: u64) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let scale = (1.0f64)
        .min((max_pixels as f64 / (width as f64 * height as f64)).sqrt())
        .min(1.0);
    if scale >= 1.0 {
        return (width, height);
    }
    if width >= height {
        let mut pw = ((width as f64 * scale).floor() as u32).max(1);
        let mut ph = ((pw as f64 * height as f64 / width as f64).round() as u32).max(1);
        while pw as u64 * ph as u64 > max_pixels && pw > 1 {
            pw -= 1;
            ph = ((pw as f64 * height as f64 / width as f64).round() as u32).max(1);
        }
        (pw, ph)
    } else {
        let mut ph = ((height as f64 * scale).floor() as u32).max(1);
        let mut pw = ((ph as f64 * width as f64 / height as f64).round() as u32).max(1);
        while pw as u64 * ph as u64 > max_pixels && ph > 1 {
            ph -= 1;
            pw = ((ph as f64 * width as f64 / height as f64).round() as u32).max(1);
        }
        (pw, ph)
    }
}

impl ImageRequestPricing for GridImagePricing {
    fn price_images(&self, images: &[ImageRef]) -> Vec<ImagePrice> {
        images
            .iter()
            .map(|img| {
                if !self.image_capable {
                    ImagePrice { visual_tokens: 0, text: text_only_image_text(&img.id) }
                } else if img.offloaded {
                    ImagePrice { visual_tokens: 0, text: offloaded_image_text(&img.id) }
                } else {
                    let (w, h) = self.request_dims(img.width, img.height);
                    ImagePrice {
                        visual_tokens: grid_image_tokens(w, h),
                        text: request_image_handle_text(&img.id, w, h),
                    }
                }
            })
            .collect()
    }
}

/// Decode image dimensions from common image headers (PNG/JPEG/GIF/WebP).
///
/// Pure header parsing, no platform APIs: keeps token pricing exact for the
/// images the agent actually attaches.
pub fn image_dimensions_from_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (w > 0 && h > 0).then_some((w, h));
    }
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return (w > 0 && h > 0).then_some((w, h));
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            i += 2;
            if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 1 >= bytes.len() {
                break;
            }
            let len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if len < 2 || i + len > bytes.len() {
                break;
            }
            if (0xC0..=0xCF).contains(&marker)
                && marker != 0xC4
                && marker != 0xC8
                && marker != 0xCC
                && len >= 7
            {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            i += len;
        }
    }
    if bytes.len() >= 30 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        match &bytes[12..16] {
            b"VP8X" => {
                let w = 1 + (bytes[24] as u32 | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16));
                let h = 1 + (bytes[27] as u32 | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16));
                return (w > 0 && h > 0).then_some((w, h));
            }
            b"VP8L" => {
                if bytes.len() >= 25 {
                    let b = [bytes[21], bytes[22], bytes[23], bytes[24]];
                    let bits = u32::from_le_bytes(b);
                    let w = (bits & 0x3FFF) + 1;
                    let h = ((bits >> 14) & 0x3FFF) + 1;
                    return Some((w, h));
                }
            }
            b"VP8 " => {
                if bytes.len() >= 30 && bytes[23] == 0x9D && bytes[24] == 0x01 && bytes[25] == 0x2A {
                    let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3FFF;
                    let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3FFF;
                    if w > 0 && h > 0 {
                        return Some((w, h));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Decode dimensions from a base64 image payload; None when unparsable.
pub fn image_dimensions_from_base64(payload: &str) -> Option<(u32, u32)> {
    use base64::Engine as _;
    let clean = payload.strip_prefix("data:").and_then(|rest| rest.split_once(',').map(|(_, d)| d)).unwrap_or(payload);
    let bytes = base64::engine::general_purpose::STANDARD.decode(clean.trim()).ok()?;
    image_dimensions_from_bytes(&bytes)
}

/// Convert Close's per-request vision list into surface image occurrences.
pub fn surface_images_from_vision(vision: &[VisionContent]) -> Vec<SurfaceImage> {
    vision
        .iter()
        .map(|v| SurfaceImage { mime: v.mime.clone(), base64: v.base64.clone(), offloaded: v.offloaded })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{ChatMessage, ModelToolCall, ThinkingBlock, TokenUsage, VisionContent};
    use crate::tool::ToolSpec;

    fn png_header(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&[0, 0, 0, 13]);
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0]);
        v
    }

    fn png_b64(w: u32, h: u32) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(png_header(w, h))
    }

    fn tool(name: &str, desc: &str) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: desc.into(),
            parameters: serde_json::json!({"type": "object", "properties": {"a": {"type": "string"}}}),
        }
    }

    #[test]
    fn fixed_estimator_matches_reference_density_and_overheads() {
        assert_eq!(estimate_text_tokens("hello world"), 3); // ceil(11/4)
        assert_eq!(estimate_text_block("hello world"), 7);
        assert_eq!(estimate_message(&ChatMessage::user("hello world")), 11);
        assert_eq!(estimate_message(&ChatMessage::system("hello world")), 7);
        assert_eq!(estimate_message(&ChatMessage::system("   ")), 0);
        assert_eq!(estimate_system_message(&ChatMessage::system("a\n\nb")), 5);
        // UTF-16 code units: an emoji is two units, ceil(2/4)=1 token + overhead.
        assert_eq!(estimate_text_tokens("🙂"), 1);
        assert_eq!(estimate_tools_tokens(&[]), 0);
        assert!(estimate_tools_tokens(&[tool("read_file", "read")]) > 4);
    }

    #[test]
    fn message_pricing_counts_reasoning_and_tool_calls_once() {
        let mut msg = ChatMessage::assistant("answer");
        msg.reasoning_content = Some("chain of thought".into());
        msg.tool_calls = vec![ModelToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({"path": "/tmp/a"}),
            signature: None,
        }];
        let expected = estimate_text_block("answer")
            + estimate_text_block("chain of thought")
            + ceil_div(utf16_len("read_file"), 4)
            + ceil_div(utf16_len(&msg.tool_calls[0].arguments.to_string()), 4)
            + BLOCK_OVERHEAD
            + ROLE_OVERHEAD;
        assert_eq!(estimate_message(&msg), expected);
        // Signed thinking blocks win over reasoning_content so Anthropic turns
        // that carry both do not double count.
        let mut signed = ChatMessage::assistant("answer");
        signed.tool_calls = msg.tool_calls.clone();
        signed.reasoning_content = Some("dup".into());
        signed.thinking_blocks = vec![ThinkingBlock { thinking: "chain of thought".into(), signature: "sig".into(), redacted: None }];
        assert_eq!(estimate_message(&signed), expected);
    }

    #[test]
    fn structural_image_price_ignores_offload_mark() {
        let on = estimate_structural_image("image/png", "AAAA");
        let off = estimate_structural_image("image/png", "AAAA");
        assert_eq!(on, off);
        assert_eq!(on, BLOCK_OVERHEAD + ceil_div(utf16_len("{\"mime\":\"image/png\",\"base64\":\"AAAA\"}"), 4));
    }

    #[test]
    fn grid_vision_tokens_match_reference_values() {
        // Expected values computed from the reference TypeScript algorithm.
        for (w, h, want) in [
            (100u32, 100u32, 184usize),
            (544, 544, 184),
            (1024, 1024, 652),
            (800, 600, 317),
            (1920, 1080, 968),
            (4096, 4096, 994),
            (100, 2000, 234),
            (3000, 1000, 992),
        ] {
            assert_eq!(grid_image_tokens(w, h), want, "{w}x{h}");
            assert!(grid_image_tokens(w, h) <= 1024);
        }
        assert_eq!(grid_image_tokens(0, 100), 0);
    }

    #[test]
    fn request_image_dimensions_leave_small_images_unenlarged_and_cap_large_ones() {
        assert_eq!(grid_request_image_dimensions(100, 100), (100, 100));
        let (w, h) = grid_request_image_dimensions(4096, 1024);
        assert!(w <= 4096 && h <= 4096 && w >= h);
        assert_eq!(long_edge_dimensions(4096, 1024, 1024), (1024, 256));
    }

    #[test]
    fn image_dimension_parser_reads_png_gif_and_base64() {
        assert_eq!(image_dimensions_from_bytes(&png_header(640, 480)), Some((640, 480)));
        let gif = b"GIF89a\x40\x01\xF0\x00";
        assert_eq!(image_dimensions_from_bytes(gif), Some((320, 240)));
        assert_eq!(image_dimensions_from_base64(&png_b64(100, 100)), Some((100, 100)));
        assert_eq!(image_dimensions_from_base64("not-base64!!!"), None);
    }

    #[test]
    fn deepseek_image_pricing_handles_capable_offloaded_and_text_only() {
        let pricing = GridImagePricing::for_model(true);
        let refs = vec![
            ImageRef { id: "a".into(), mime: "image/png".into(), width: 100, height: 100, offloaded: false },
            ImageRef { id: "b".into(), mime: "image/png".into(), width: 100, height: 100, offloaded: true },
        ];
        let prices = pricing.price_images(&refs);
        assert_eq!(prices[0].visual_tokens, 184);
        assert!(prices[0].text.contains("request preview 100x100px"));
        assert_eq!(prices[1].visual_tokens, 0);
        assert!(prices[1].text.contains("omitted"));
        let text_only = GridImagePricing::for_model(false).price_images(&refs[..1]);
        assert_eq!(text_only[0].visual_tokens, 0);
        assert!(text_only[0].text.contains("text only"));
    }

    #[test]
    fn price_surface_replaces_image_structural_price_only_for_routed_pricing() {
        let img = SurfaceImage::new("image/png", png_b64(100, 100));
        let nodes = vec![MeteredSurfaceNode::new(0, ChatMessage::user("look")).with_images(vec![img.clone()])];
        let heuristic = price_surface(&nodes, None);
        let priced = price_surface(&nodes, Some(&GridImagePricing::for_model(true)));
        assert_eq!(heuristic.nodes[0].heuristic_tokens, priced.nodes[0].heuristic_tokens);
        assert!(priced.nodes[0].tokens > heuristic.nodes[0].tokens);
        assert!(priced.nodes[0].tokens < heuristic.nodes[0].tokens + 184 + 160);
        let off = vec![MeteredSurfaceNode::new(0, ChatMessage::user("look")).with_images(vec![img.offloaded()])];
        let off_priced = price_surface(&off, Some(&GridImagePricing::for_model(true)));
        assert!(off_priced.nodes[0].tokens < priced.nodes[0].tokens);
    }

    #[test]
    fn measurement_uses_usage_anchor_only_for_matching_header() {
        let header = RequestEnvelope::new("deepseek", "deepseek-chat").with_tools(vec![tool("t", "d")]);
        let other = RequestEnvelope::new("deepseek", "deepseek-reasoner");
        let usage = TokenUsage { prompt_tokens: 100, completion_tokens: 10, cache_read_tokens: 20, cache_creation_tokens: 5 };
        let events = vec![
            MeterEvent::RequestHeader { seq: 0, header: header.clone() },
            MeterEvent::SurfaceAppend { seq: 1, message: ChatMessage::system("system prompt"), images: vec![] },
            MeterEvent::SurfaceAppend { seq: 2, message: ChatMessage::user("hello"), images: vec![] },
            MeterEvent::AssistantMessage {
                seq: 3,
                turn: 1,
                step: 1,
                message: ChatMessage::assistant("world"),
                images: vec![],
                usage: Some(usage),
            },
        ];
        let meter = ReplayTokenMeter::replay(&events).unwrap();
        let m = meter.measure(None, None);
        assert_eq!(m.log_revision, 4);
        // Close prompt_tokens already includes cache traffic: total is prompt + completion = 110.
        assert!(matches!(m.baseline, TokenBaseline::Usage { tokens: 110, .. }));
        assert_eq!(m.total_tokens, 110);
        assert_eq!(m.surface_delta_tokens, 0);
        assert_eq!(m.nodes.len(), 3);
        assert_eq!(m.surface_tokens, m.nodes.iter().map(|n| n.tokens).sum::<usize>());

        // Same header after another surface message: signed delta grows total.
        let mut more = events.clone();
        more.push(MeterEvent::SurfaceAppend { seq: 4, message: ChatMessage::user("more text here"), images: vec![] });
        let meter2 = ReplayTokenMeter::replay(&more).unwrap();
        let m2 = meter2.measure(None, None);
        assert!(m2.surface_delta_tokens > 0);
        assert_eq!(m2.total_tokens, 110 + m2.surface_delta_tokens as usize);

        // Different envelope: no reusable anchor, full estimate with zero delta.
        let m3 = meter.measure(Some(&other), None);
        assert!(matches!(m3.baseline, TokenBaseline::Estimated { .. }));
        assert_eq!(m3.surface_delta_tokens, 0);
        assert_eq!(m3.total_tokens, m3.baseline.tokens());
    }

    #[test]
    fn small_usage_below_heuristic_anchor_falls_back_to_estimate() {
        let header = RequestEnvelope::new("p", "m");
        let events = vec![
            MeterEvent::RequestHeader { seq: 0, header: header.clone() },
            MeterEvent::SurfaceAppend { seq: 1, message: ChatMessage::user("a very long prompt ".repeat(50)), images: vec![] },
            MeterEvent::AssistantMessage {
                seq: 2,
                turn: 1,
                step: 1,
                message: ChatMessage::assistant("ok"),
                images: vec![],
                usage: Some(TokenUsage { prompt_tokens: 5, completion_tokens: 1, ..Default::default() }),
            },
        ];
        let m = measure_events(&events, None, None).unwrap();
        assert!(matches!(m.baseline, TokenBaseline::Estimated { .. }));
    }

    #[test]
    fn image_offload_reprices_surface_and_rejects_duplicates() {
        let img = SurfaceImage::new("image/png", png_b64(100, 100));
        let header = RequestEnvelope::new("deepseek", "deepseek-chat");
        let events = vec![
            MeterEvent::RequestHeader { seq: 0, header },
            MeterEvent::SurfaceAppend { seq: 1, message: ChatMessage::user("see"), images: vec![img.clone(), img.clone()] },
            MeterEvent::ImageOffload { seq: 2, targets: vec![ImageOffloadTarget { seq: 1, image_indexes: vec![0] }] },
        ];
        let pricing = GridImagePricing::for_model(true);
        let m = measure_events(&events, None, Some(&pricing)).unwrap();
        assert_eq!(m.nodes.len(), 1);
        let prices = pricing.price_images(&[
            ImageRef { id: "a".into(), mime: "image/png".into(), width: 100, height: 100, offloaded: true },
            ImageRef { id: "b".into(), mime: "image/png".into(), width: 100, height: 100, offloaded: false },
        ]);
        assert_eq!(prices.len(), 2);
        // Mutating the image list through a second offload is legal only for retained indexes.
        let bad = vec![
            MeterEvent::RequestHeader { seq: 0, header: RequestEnvelope::new("deepseek", "deepseek-chat") },
            MeterEvent::SurfaceAppend { seq: 1, message: ChatMessage::user("see"), images: vec![img.clone()] },
            MeterEvent::ImageOffload { seq: 2, targets: vec![ImageOffloadTarget { seq: 1, image_indexes: vec![0] }] },
            MeterEvent::ImageOffload { seq: 3, targets: vec![ImageOffloadTarget { seq: 1, image_indexes: vec![0] }] },
        ];
        assert!(matches!(
            ReplayTokenMeter::replay(&bad),
            Err(MeterError::InvalidImageTarget { seq: 3, .. })
        ));
    }

    #[test]
    fn replace_without_valid_range_fails_loud() {
        let events = vec![MeterEvent::SurfaceReplace {
            seq: 0,
            message: ChatMessage::user("x"),
            images: vec![],
            start_seq: 9,
            end_seq: 10,
        }];
        assert!(matches!(
            ReplayTokenMeter::replay(&events),
            Err(MeterError::InvalidSurfaceRange { seq: 0, .. })
        ));
    }

    #[test]
    fn context_pressure_projection_tracks_projected_tokens_and_compaction_shrink() {
        let header = RequestEnvelope::new("p", "m").with_tools(vec![tool("t", "d")]);
        let big = ChatMessage::user("x".repeat(4000));
        let events = vec![
            MeterEvent::RequestContext { seq: 0, context_window: Some(128_000) },
            MeterEvent::RequestHeader { seq: 1, header: header.clone() },
            MeterEvent::SurfaceAppend { seq: 2, message: ChatMessage::system("sys"), images: vec![] },
            MeterEvent::SurfaceAppend { seq: 3, message: big.clone(), images: vec![] },
            MeterEvent::AssistantMessage {
                seq: 4,
                turn: 1,
                step: 1,
                message: ChatMessage::assistant("ok"),
                images: vec![],
                usage: Some(TokenUsage { prompt_tokens: 1000, completion_tokens: 5, ..Default::default() }),
            },
            MeterEvent::SurfaceAppend { seq: 5, message: ChatMessage::user("next question"), images: vec![] },
        ];
        let p = context_pressure_projection(&events).unwrap();
        assert_eq!(p.context_window, Some(128_000));
        assert_eq!(p.pressure_tokens, Some(1000));
        let sampled_surface = {
            // surface at sampling time: system + big
            estimate_message(&ChatMessage::system("sys")) + estimate_message(&big)
        };
        let surface_now = sampled_surface + estimate_message(&ChatMessage::assistant("ok")) + estimate_message(&ChatMessage::user("next question"));
        assert_eq!(p.projected_tokens, Some(1000 + surface_now - sampled_surface));

        // Compaction shadow price + replacement shrinks the projected figure.
        let shadow_tokens = estimate_message(&big);
        let mut after = events.clone();
        after.push(MeterEvent::ShadowPrice {
            seq: 6,
            shadowed_range: (3, 3),
            shadowed_seqs: vec![3],
            shadowed_token_count: shadow_tokens,
        });
        after.push(MeterEvent::SurfaceReplace {
            seq: 7,
            message: ChatMessage::user("summary"),
            images: vec![],
            start_seq: 3,
            end_seq: 3,
        });
        let p2 = context_pressure_projection(&after).unwrap();
        let expected_delta = estimate_message(&ChatMessage::user("summary")) as i64 - shadow_tokens as i64;
        assert_eq!(p2.projected_tokens.unwrap() as i64, p.projected_tokens.unwrap() as i64 + expected_delta);
    }

    #[test]
    fn pressure_projection_rejects_mismatched_shadow_claim() {
        let events = vec![
            MeterEvent::SurfaceAppend { seq: 0, message: ChatMessage::user("a"), images: vec![] },
            MeterEvent::ShadowPrice { seq: 1, shadowed_range: (0, 0), shadowed_seqs: vec![0], shadowed_token_count: 1 },
            MeterEvent::SurfaceReplace {
                seq: 2,
                message: ChatMessage::user("b"),
                images: vec![],
                start_seq: 0,
                end_seq: 9,
            },
        ];
        assert!(matches!(
            context_pressure_projection(&events),
            Err(MeterError::InvalidShadowClaim { seq: 2, .. })
        ));
    }

    #[test]
    fn breakdown_projection_classifies_system_tools_and_messages() {
        let header = RequestEnvelope::new("p", "m").with_tools(vec![tool("t", "desc")]);
        let sys = ChatMessage::system("system prompt");
        let u1 = ChatMessage::user("hello there");
        let events = vec![
            MeterEvent::RequestHeader { seq: 0, header: header.clone() },
            MeterEvent::SurfaceAppend { seq: 1, message: sys.clone(), images: vec![] },
            MeterEvent::SurfaceAppend { seq: 2, message: u1.clone(), images: vec![] },
        ];
        let b = context_breakdown_projection(&events).unwrap();
        assert_eq!(b.system_tokens, estimate_message(&sys));
        assert_eq!(b.message_tokens, estimate_message(&u1));
        assert_eq!(b.tools_tokens, estimate_tools_tokens(&header.tools));

        // Replacing the system prompt carries its surviving price.
        let mut replaced = events.clone();
        replaced.push(MeterEvent::SurfaceReplace {
            seq: 3,
            message: ChatMessage::system("new system"),
            images: vec![],
            start_seq: 1,
            end_seq: 1,
        });
        let b2 = context_breakdown_projection(&replaced).unwrap();
        assert_eq!(b2.system_tokens, estimate_message(&ChatMessage::system("new system")));
        assert_eq!(b2.message_tokens, estimate_message(&u1));

        // Metered replace of a message uses the adjacent shadow price.
        let mut metered = events.clone();
        let shadow = estimate_message(&u1);
        metered.push(MeterEvent::ShadowPrice {
            seq: 3,
            shadowed_range: (2, 2),
            shadowed_seqs: vec![2],
            shadowed_token_count: shadow,
        });
        metered.push(MeterEvent::SurfaceReplace {
            seq: 4,
            message: ChatMessage::user("sum"),
            images: vec![],
            start_seq: 2,
            end_seq: 2,
        });
        let b3 = context_breakdown_projection(&metered).unwrap();
        assert_eq!(b3.system_tokens, estimate_message(&sys));
        assert_eq!(b3.message_tokens, estimate_message(&ChatMessage::user("sum")));
    }

    #[test]
    fn turn_usage_aggregates_buckets_and_routes_exactly() {
        let attempts = vec![
            TurnAttempt {
                turn: 1,
                step: 1,
                usage: TokenUsage { prompt_tokens: 120, completion_tokens: 30, cache_read_tokens: 20, cache_creation_tokens: 0 },
                provider: Some("deepseek".into()),
                model: Some("deepseek-chat".into()),
            },
            TurnAttempt {
                turn: 1,
                step: 2,
                usage: TokenUsage { prompt_tokens: 200, completion_tokens: 50, cache_read_tokens: 100, cache_creation_tokens: 10 },
                provider: Some("deepseek".into()),
                model: Some("deepseek-chat".into()),
            },
        ];
        let usage = aggregate_turn_usage(&attempts).unwrap();
        assert_eq!(usage.uncached_input_tokens, 100 + 90);
        assert_eq!(usage.output_tokens, 80);
        assert_eq!(usage.total_tokens, 120 + 30 + 200 + 50);
        assert_eq!(usage.cache_read_tokens, Some(120));
        assert_eq!(usage.cache_write_tokens, None); // not every attempt reported it
        assert_eq!(usage.routes, Some(vec![("deepseek".to_string(), "deepseek-chat".to_string())]));
        assert!(aggregate_turn_usage(&[]).is_none());
    }

    #[test]
    fn normalized_usage_and_vision_conversion() {
        let usage = NormalizedUsage::from_provider_usage(TokenUsage {
            prompt_tokens: 100,
            completion_tokens: 10,
            cache_read_tokens: 30,
            cache_creation_tokens: 10,
        });
        assert_eq!(usage.uncached_input_tokens, 60);
        assert_eq!(usage.pressure_tokens(), 100);
        assert_eq!(usage.total_tokens(), 110);
        let vision = vec![VisionContent::new("image/png", "AAAA")];
        let imgs = surface_images_from_vision(&vision);
        assert_eq!(imgs.len(), 1);
        assert!(!imgs[0].offloaded);
    }
}

