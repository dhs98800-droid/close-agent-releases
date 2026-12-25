use super::*;

/// Count Unicode code points without splitting surrogate pairs.
pub fn code_point_length(text: &str) -> usize {
    text.chars().count()
}

/// Measure text content in Unicode code points; non-text blocks cost zero.
pub fn measure_prune_blocks(blocks: &[PruneBlock]) -> usize {
    blocks
        .iter()
        .filter_map(|b| match b {
            PruneBlock::Text(t) => Some(code_point_length(t)),
            PruneBlock::Rich(_) => None,
        })
        .sum()
}

/// Replace an over-budget text middle while retaining rich-block order.
pub fn prune_blocks(
    blocks: &[PruneBlock],
    config: &PruneConfig,
) -> Result<Option<Vec<PruneBlock>>, CompactionError> {
    let total_chars = measure_prune_blocks(blocks);
    if total_chars <= config.threshold_chars {
        return Ok(None);
    }
    let removed_start = config.head_chars;
    let removed_end = total_chars - config.tail_chars;
    let mut pruned = Vec::with_capacity(blocks.len());
    let mut consumed = 0usize;
    let mut marker_inserted = false;
    for block in blocks {
        match block {
            PruneBlock::Rich(value) => pruned.push(PruneBlock::Rich(value.clone())),
            PruneBlock::Text(text) => {
                let points: Vec<char> = text.chars().collect();
                let block_start = consumed;
                let block_end = block_start + points.len();
                let head_end = points.len().min(removed_start.saturating_sub(block_start));
                let tail_start = points.len().min(removed_end.saturating_sub(block_start));
                let intersects = block_start < removed_end && block_end > removed_start;
                let marker = if intersects && !marker_inserted {
                    marker_inserted = true;
                    PRUNE_MARKER
                } else {
                    ""
                };
                let mut out: String = points[..head_end].iter().collect();
                out.push_str(marker);
                out.extend(points[tail_start.min(points.len())..].iter());
                if !out.is_empty() {
                    pruned.push(PruneBlock::Text(out));
                }
                consumed = block_end;
            }
        }
    }
    if !marker_inserted {
        return Err(CompactionError::Summary(
            "tool-result prune: failed to locate the removed text span".into(),
        ));
    }
    let chars_after = measure_prune_blocks(&pruned);
    if chars_after > config.threshold_chars || chars_after >= total_chars {
        return Err(CompactionError::Summary(
            "tool-result prune: replacement must be smaller and within threshold".into(),
        ));
    }
    Ok(Some(pruned))
}

/// Prune one plain text tool result, or None when it is within budget.
pub fn prune_text(text: &str, config: &PruneConfig) -> Result<Option<String>, CompactionError> {
    let blocks = vec![PruneBlock::Text(text.to_string())];
    Ok(prune_blocks(&blocks, config)?.map(|out| {
        out.into_iter()
            .filter_map(|b| match b {
                PruneBlock::Text(t) => Some(t),
                PruneBlock::Rich(_) => None,
            })
            .collect::<String>()
    }))
}

// ===========================================================================
// Image offload
// ===========================================================================

/// Apply recorded image occurrences to one immutable surface-image list.
pub fn offload_message_images(
    images: &[SurfaceImage],
    indexes: &[usize],
) -> Result<Vec<SurfaceImage>, CompactionError> {
    if indexes.is_empty() {
        return Err(CompactionError::InvalidRegion(
            "image/offload: indexes must be nonempty".into(),
        ));
    }
    let mut out = images.to_vec();
    let mut previous: Option<usize> = None;
    for &index in indexes {
        if let Some(prev) = previous {
            if index <= prev {
                return Err(CompactionError::InvalidRegion(
                    "image/offload: indexes must be strictly increasing".into(),
                ));
            }
        }
        previous = Some(index);
        let Some(img) = out.get_mut(index) else {
            return Err(CompactionError::InvalidRegion(format!(
                "image/offload: image index {index} does not exist"
            )));
        };
        if img.offloaded {
            return Err(CompactionError::InvalidRegion(format!(
                "image/offload: image index {index} is already offloaded"
            )));
        }
        img.offloaded = true;
    }
    Ok(out)
}

/// Record one decision omitting the oldest retained input-image occurrences.
///
/// Assistant nodes carry model output and are excluded. Image indexes count
/// every occurrence, including previously offloaded ones, within each message.
pub fn offload_oldest_images(
    session: &mut CompactionSession,
    source_event_seqs: &[u64],
    mut count: usize,
) -> Result<bool, CompactionError> {
    if count == 0 {
        return Ok(false);
    }
    let mut targets: Vec<ImageOffloadTarget> = Vec::new();
    for seq in source_event_seqs {
        if count == 0 {
            break;
        }
        let Some(node) = session.surface.iter().find(|n| n.seq == *seq) else {
            continue;
        };
        if node.kind != NodeKind::User && node.kind != NodeKind::Tool {
            continue;
        }
        let mut image_indexes = Vec::new();
        for (index, image) in node.images.iter().enumerate() {
            if count == 0 {
                break;
            }
            if !image.offloaded {
                image_indexes.push(index);
                count -= 1;
            }
        }
        if !image_indexes.is_empty() {
            targets.push(ImageOffloadTarget {
                seq: *seq,
                image_indexes,
            });
        }
    }
    if targets.is_empty() {
        return Ok(false);
    }
    session.append_image_offload(targets)?;
    Ok(true)
}

/// Decoded raw byte length of a base64 payload without allocating.
pub fn base64_decoded_len(payload: &str) -> usize {
    let clean = payload.trim().trim_end_matches('=');
    let len = clean.len();
    (len * 3) / 4
}

/// How many retained image occurrences a request must omit to fit its limits.
///
/// Mirrors reference requestImageBudgetFailure: byte and count overages each round up
/// to whole removal quanta; an image-free request returns None.
pub fn image_offload_required_count(
    images: &[SurfaceImage],
    max_bytes: usize,
    max_images: usize,
    byte_quantum: usize,
    count_quantum: usize,
) -> Option<usize> {
    let retained: Vec<&SurfaceImage> = images.iter().filter(|i| !i.offloaded).collect();
    if retained.is_empty() {
        return None;
    }
    let total_bytes: usize = retained.iter().map(|i| base64_decoded_len(&i.base64)).sum();
    let mut needed = 0usize;
    if total_bytes > max_bytes {
        let excess = total_bytes - max_bytes;
        needed = needed.max((excess + byte_quantum.max(1) - 1) / byte_quantum.max(1));
    }
    if retained.len() > max_images {
        let excess = retained.len() - max_images;
        needed = needed.max((excess + count_quantum.max(1) - 1) / count_quantum.max(1));
    }
    if needed == 0 {
        None
    } else {
        Some(needed.min(retained.len()).max(1))
    }
}
