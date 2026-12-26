use super::*;

/// MIME for a path we can hand to a vision model. SVG is deliberately absent:
/// raster-only endpoints reject it and it is not a screenshot.
pub(crate) fn vision_mime_for(path: &str) -> Option<&'static str> {
    let clean = path.split(['?', '#']).next().unwrap_or(path);
    let ext = clean.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

/// The paste-ready lines `show_image` returns: `image: ![alt](/abs/path#w=N)`.
///
/// The vision bridge replaces a whole tool result with a boilerplate note. For
/// `show_image` that would delete the only thing the tool exists to deliver, so
/// the agent loop re-appends these lines afterwards (one per figure, up to the
/// four candidates the bridge itself considers). A pure function so the rule is
/// unit-testable without driving the loop.
pub(super) fn paste_lines_from_result(result: &str) -> Vec<String> {
    result
        .lines()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("image: !["))
        .take(4)
        .map(|l| l.to_string())
        .collect()
}

/// v4.5.0: truthful image bridge message.
///
/// The old bridge replaced every image tool result with one boilerplate line
/// saying "the image has been attached ... you can SEE it directly. Do not call
/// read_file". That lied when vision was disabled or the file could not be read,
/// hid the tool\'s metadata (name/mime/size/dimensions), and left the model
/// doubting what was in its context. This function reports the real outcome per
/// image: the attachment ordinal plus citable metadata when bytes were queued,
/// or NOT attached with the concrete reason (vision disabled, per-turn cap,
/// unreadable) and a visible next step when they were not.
pub(super) fn bridge_image_result(
    tool: &str,
    result: &str,
    candidates: &[String],
    legacy_img: Option<ImageData>,
    paste_lines: Vec<String>,
    vision_enabled: bool,
    pending_vision: &mut Vec<crate::provider::VisionContent>,
) -> Option<String> {
    if candidates.is_empty() && legacy_img.is_none() {
        return None;
    }
    let mut attached: Vec<String> = Vec::new();
    let mut not_attached: Vec<String> = Vec::new();
    let dims_txt = |w: Option<u32>, h: Option<u32>| match (w, h) {
        (Some(w), Some(h)) => format!("{w}x{h}"),
        _ => "unknown".to_string(),
    };
    if let Some(img) = legacy_img {
        let meta = match img.path.as_deref() {
            Some(p) => {
                let d = describe_vision_image(p);
                format!(
                    "file: {}; path: {}; mime: {}; dimensions: {}; size: {} bytes",
                    d.file_name,
                    d.path,
                    d.mime,
                    dims_txt(d.width, d.height),
                    d.bytes
                )
            }
            None => format!("inline image payload; mime: {}", img.mime),
        };
        if !vision_enabled {
            not_attached.push(format!(
                "{tool}: {meta} was NOT attached: vision is disabled for this model (config: vision_enabled=false), so you cannot see it. Use `run_shell` (file, sips -g pixelWidth -g pixelHeight, local OCR if installed) to inspect it without vision, or ask the user to enable vision in model settings."
            ));
        } else if pending_vision.len() >= VISION_MAX_PER_TURN {
            not_attached.push(format!(
                "{tool}: {meta} was NOT attached: this turn already carries the maximum of {cap} media attachments. Continue in a follow-up turn.",
                cap = VISION_MAX_PER_TURN
            ));
        } else {
            pending_vision.push(crate::provider::VisionContent {
                mime: img.mime.clone(),
                base64: img.base64,
                offloaded: false,
            });
            let n = pending_vision.len();
            attached.push(format!("attachment #{n}: {meta}"));
        }
    }
    for cand in candidates {
        let info = describe_vision_image(cand);
        let meta = format!(
            "file: {}; path: {}; mime: {}; dimensions: {}; size: {} bytes",
            info.file_name,
            info.path,
            info.mime,
            dims_txt(info.width, info.height),
            info.bytes
        );
        if !vision_enabled {
            not_attached.push(format!(
                "{tool}: {meta} was NOT attached: vision is disabled for this model (config: vision_enabled=false), so you cannot see it. Use `run_shell` (file, sips -g pixelWidth -g pixelHeight, local OCR if installed) to inspect it without vision, or ask the user to enable vision in model settings."
            ));
            continue;
        }
        match load_vision_image(cand) {
            Ok(img) => {
                if pending_vision.len() >= VISION_MAX_PER_TURN {
                    not_attached.push(format!(
                        "{tool}: {meta} was NOT attached: this turn already carries the maximum of {cap} media attachments. Continue in a follow-up turn.",
                        cap = VISION_MAX_PER_TURN
                    ));
                    continue;
                }
                pending_vision.push(crate::provider::VisionContent {
                    mime: img.mime.clone(),
                    base64: img.base64,
                    offloaded: false,
                });
                let n = pending_vision.len();
                attached.push(format!("attachment #{n}: {meta}"));
            }
            Err(reason) => {
                not_attached.push(format!(
                    "{tool}: {meta} was NOT attached: {reason}. Do not retry this tool to see it; inspect the file with `run_shell` (file) or `read_file` with binary=true."
                ));
            }
        }
    }
    let mut out = String::new();
    if !attached.is_empty() {
        out.push_str(&format!(
            "[image attached] {tool}: {n} image(s) are included in this request as multimodal image content.\n{lines}\nThe image bytes themselves are attached alongside this conversation, not described in text; use the file name and metadata above when you refer to them (e.g. attachment #1). Do not call read_file or show_image again for the same image in this turn.",
            n = attached.len(),
            lines = attached.join("\n")
        ));
    }
    if !not_attached.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[image NOT attached] ");
        out.push_str(&not_attached.join("\n"));
    }
    // `show_image` returns paste-ready figure lines; the bridge above replaces
    // the whole result, so carry those lines over exactly once.
    if !paste_lines.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&paste_lines.join("\n"));
    }
    let _ = result;
    Some(out)
}

/// Candidate local image paths a tool result points at, in priority order.
pub(super) fn vision_candidate_paths(
    tool: &str,
    args: &serde_json::Value,
    result: &str,
) -> Vec<String> {
    // v1.0.93: what a tool is allowed to contribute.
    //
    // The scan below used to run on EVERY tool's result text. Any tool whose
    // output merely *mentioned* an image -- an `edit_file` diff, a `grep` hit, a
    // `read_file` of a README containing `![logo](logo.png)`, a `cat` of one --
    // produced candidates, and the caller then replaced that tool's entire
    // result with "the image has been attached...". The model lost the real
    // answer (the edit confirmation, the grep hits) and got boilerplate instead.
    //
    // `saved_path:` is an explicit machine-readable marker: any tool may use it,
    // including plugins. Markdown `![..](..)` is just text, so it is only
    // trusted from the tools that actually emit it as a rendering instruction.
    let emits_markdown = matches!(tool, "screenshot" | "browser" | "show_image");
    let mut out: Vec<String> = Vec::new();
    let mut declared: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let p = raw.trim().trim_matches('"').to_string();
        if p.is_empty() || out.len() >= 4 {
            return;
        }
        if !out.iter().any(|q| q == &p) {
            out.push(p);
        }
    };

    for line in result.lines() {
        let t = line.trim();
        if tool == "read_file" {
            if let Some(rest) = t.strip_prefix("media_path:") {
                declared.push(rest.trim().to_string());
                push(rest);
            }
        }
        if let Some(rest) = t.strip_prefix("saved_path:") {
            push(rest);
        }
        if !emits_markdown {
            continue;
        }
        if let Some(i) = t.find("![") {
            if let Some(j) = t[i..].find("](") {
                let body = i + j + 2;
                if let Some(k) = t[body..].find(')') {
                    let raw = &t[body..body + k];
                    let path = raw.rsplit_once("#w=").map(|(p, _)| p).unwrap_or(raw);
                    push(path);
                }
            }
        }
    }

    // `read_file` on a picture is a legitimate way to look at one. When the
    // image result declared its canonical `media_path:` that path is the one
    // used; otherwise fall back to the requested path (older transcripts and
    // image tools that emit `saved_path:`).
    if tool == "read_file" && declared.is_empty() {
        if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            push(p);
        }
    }

    out.retain(|p| {
        !p.starts_with("http://") && !p.starts_with("https://") && !p.starts_with("/api/")
    });
    out.retain(|p| vision_mime_for(p).is_some() || declared.iter().any(|d| d == p));
    out
}

/// Expand a leading `~` so a model-written path resolves like a shell path.
pub(crate) fn expand_home(path: &str) -> std::path::PathBuf {
    if path == "~" || path.starts_with("~/") || path.starts_with("~\\") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let rest = path.trim_start_matches('~').trim_start_matches(['/', '\\']);
            return std::path::PathBuf::from(home).join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

/// Read an image for the next request. Returns `(mime, payload)`.
///
/// v1.0.87: this is a SECOND read path next to `read_file`, so it must apply the
/// same policy gate. Without it a refused `read_file` still leaked the bytes:
/// `vision_candidate_paths` pushes the *requested* path regardless of whether the
/// tool succeeded, so a denied `read_file` on a picture was then read here anyway.
///
/// The magic-byte check is the second half: the MIME is chosen from the file
/// NAME and the bytes go straight to the provider, so a renamed non-image must
/// not be shipped as an image.
/// Single gate for "may this file be handed to the vision model?".
///
/// v1.0.88: this used to live inline in `read_image_for_vision`, and the
/// `screenshot` tool's attach mode grew its own copy. Two implementations of a
/// security check always drift, so the check lives here and both callers use
/// it: whatever one refuses, the other refuses too. Returns the resolved path
/// and its MIME type; the caller does the encoding.
pub(crate) fn validate_vision_image(
    path: &str,
) -> Result<(std::path::PathBuf, &'static str), String> {
    let full = expand_home(path);
    let canonical = crate::path_policy::resolve_real(&full);
    if let Some(r) = crate::path_policy::refusal(&canonical) {
        return Err(format!("refusing to read {path}: {}", r.reason()));
    }
    let meta = std::fs::metadata(&canonical).map_err(|e| format!("cannot read {path}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {path}"));
    }
    if meta.len() == 0 {
        return Err(format!("file is empty: {path}"));
    }
    if meta.len() > MAX_VISION_BYTES {
        return Err(format!(
            "file is {} bytes, over the {MAX_VISION_BYTES} byte vision limit: {path}",
            meta.len()
        ));
    }
    // v4.5.0: the magic bytes are authoritative for BOTH acceptance and MIME:
    // an extension can lie, and a JPEG named `.png` (or an image with no
    // extension) must still be classified by what the bytes actually are.
    let bytes = std::fs::read(&canonical).map_err(|e| format!("cannot read {path}: {e}"))?;
    let mime = raster_mime_for_bytes(&bytes).ok_or_else(|| {
        format!("not a recognised raster image (magic bytes did not match): {path}")
    })?;
    Ok((canonical, mime))
}

/// One image ready to attach, with the metadata the model message cites.
pub(crate) struct VisionImage {
    pub canonical: std::path::PathBuf,
    pub mime: String,
    pub base64: String,
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Read and prepare one image for the next request, keeping its metadata.
pub(crate) fn load_vision_image(path: &str) -> Result<VisionImage, String> {
    let (canonical, mime) = validate_vision_image(path)?;
    let raw = std::fs::read(&canonical).map_err(|e| format!("cannot read {path}: {e}"))?;
    let dims = image_dimensions_for(&canonical, &raw);
    let bytes = raw.len() as u64;
    let mime_s = mime.to_string();
    let (mime_out, bytes_out) =
        shrink_for_vision(&raw, &mime_s).unwrap_or((mime_s.clone(), raw));
    Ok(VisionImage {
        canonical,
        mime: mime_out,
        base64: crate::tools::read_file::base64_encode(&bytes_out),
        bytes,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
    })
}

/// Metadata-only description used when the image cannot be attached (vision
/// disabled or unreadable): never claims the model can see it.
pub(crate) struct VisionImageInfo {
    pub path: String,
    pub file_name: String,
    pub mime: String,
    pub bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub(crate) fn describe_vision_image(path: &str) -> VisionImageInfo {
    let full = expand_home(path);
    let canonical = crate::path_policy::resolve_real(&full);
    let file_name = canonical
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    let meta = std::fs::metadata(&canonical).ok();
    let bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let raw = std::fs::read(&canonical).ok();
    let mime = raw
        .as_deref()
        .and_then(raster_mime_for_bytes)
        .or_else(|| vision_mime_for(path))
        .unwrap_or("application/octet-stream")
        .to_string();
    let dims = raw
        .as_deref()
        .and_then(|b| image_dimensions_for(&canonical, b));
    VisionImageInfo {
        path: canonical.display().to_string(),
        file_name,
        mime,
        bytes,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
    }
}

pub(super) fn read_image_for_vision(path: &str) -> Option<(String, String)> {
    load_vision_image(path).ok().map(|img| (img.mime, img.base64))
}

pub(super) fn parse_read_media_result(result: &str) -> Option<ReadMediaToolResult> {
    let mut kind = None;
    let mut path = String::new();
    let mut mime = String::new();
    let mut meta_lines = Vec::new();
    let mut frames = Vec::new();
    let mut frame_extraction = String::new();
    let mut frame_error = String::new();
    for line in result.lines() {
        let t = line.trim_end();
        if let Some(v) = t.strip_prefix("media_kind:") {
            kind = crate::media::MediaKind::parse(v);
        } else if let Some(v) = t.strip_prefix("media_path:") {
            path = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("media_mime:") {
            mime = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("frame_path:") {
            let p = v.trim();
            if !p.is_empty() {
                frames.push(p.to_string());
            }
        } else if t.starts_with("frame_index:") || t.starts_with("frames:") {
            continue;
        } else {
            if let Some(v) = t.strip_prefix("frame_extraction:") {
                frame_extraction = v.trim().to_string();
            }
            if let Some(v) = t.strip_prefix("frame_error:") {
                frame_error = v.trim().to_string();
            }
            if !t.trim().is_empty() {
                meta_lines.push(t.to_string());
            }
        }
    }
    if path.is_empty() {
        return None;
    }
    Some(ReadMediaToolResult {
        kind: kind?,
        path,
        mime,
        meta_lines,
        frames,
        frame_extraction,
        frame_error,
    })
}

pub(super) fn media_supported_unsupported(
    video_enabled: bool,
    audio_enabled: bool,
) -> (String, String) {
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();
    if video_enabled {
        supported.push("video");
    } else {
        unsupported.push("video");
    }
    if audio_enabled {
        supported.push("audio");
    } else {
        unsupported.push("audio");
    }
    let sup = if supported.is_empty() {
        "none".to_string()
    } else {
        supported.join(", ")
    };
    let unsup = if unsupported.is_empty() {
        "none".to_string()
    } else {
        unsupported.join(", ")
    };
    (sup, unsup)
}

pub(super) fn unsupported_media_message(
    tool: &str,
    kind: crate::media::MediaKind,
    path: &str,
    video_enabled: bool,
    audio_enabled: bool,
) -> String {
    let (supported, unsupported) = media_supported_unsupported(video_enabled, audio_enabled);
    let setting = match kind {
        crate::media::MediaKind::Video => "Enable video input (video_enabled)",
        crate::media::MediaKind::Audio => "Enable audio input (audio_enabled)",
    };
    format!(
        "[tool result] {tool} read a {kind} file at {path}, but it was NOT attached and you cannot inspect it: this model does not declare {kind} support. Unsupported modalities for the current model: {unsupported}. Supported modalities for the current model: {supported}. Enable \"{setting}\" in the model settings to use {kind} input.",
        kind = kind.as_str()
    )
}

pub(super) fn read_media_attachment_bytes(
    path: &std::path::Path,
    mime: &str,
    cap: u64,
    label: &str,
) -> Result<(String, String), String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: {}", path.display()));
    }
    if meta.len() == 0 {
        return Err(format!("file is empty: {}", path.display()));
    }
    if meta.len() > cap {
        return Err(format!(
            "the {label} file is {} bytes, over the {} byte inline attachment limit; convert or split it first",
            meta.len(),
            cap
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok((
        mime.to_string(),
        crate::tools::read_file::base64_encode(&bytes),
    ))
}

/// v4.0.2: wire the result of read_media into the next model request.
///
/// Returns None when the result is not a read_media payload. The capability
/// gate lives HERE as well as in the wire-spec filter, so a stale transcript or
/// direct call still gets a clear English message listing unsupported modalities.
pub(super) fn bridge_read_media_result(
    tool: &str,
    result: &str,
    config: &AgentConfig,
    wire: &str,
    pending_vision: &mut Vec<crate::provider::VisionContent>,
) -> Option<String> {
    let parsed = parse_read_media_result(result)?;
    let meta = parsed.meta_lines.join("\n");
    let meta_prefix = if meta.trim().is_empty() {
        String::new()
    } else {
        format!("{meta}\n")
    };
    let path = parsed.path.clone();
    match parsed.kind {
        crate::media::MediaKind::Audio => {
            if !config.audio_enabled {
                return Some(unsupported_media_message(
                    tool,
                    parsed.kind,
                    &path,
                    config.video_enabled,
                    config.audio_enabled,
                ));
            }
            let resolved = crate::path_policy::resolve_real(&expand_home(&path));
            if let Some(r) = crate::path_policy::refusal(&resolved) {
                return Some(format!(
                    "{meta_prefix}[tool result] {tool} refused to attach the audio at {path}: {}",
                    r.reason()
                ));
            }
            let original_mime = if parsed.mime.is_empty() {
                "audio/wav".to_string()
            } else {
                parsed.mime.clone()
            };
            let wire_l = wire.trim().to_ascii_lowercase();
            match wire_l.as_str() {
                "anthropic" => Some(format!(
                    "{meta_prefix}[tool result] {tool} could not attach the audio at {path}: the Anthropic Messages wire has no audio content part, so the audio was NOT attached. Audio support is declared for this model, but this wire cannot express it; use an OpenAI-compatible wire (input_audio) or the Gemini wire (inlineData)."
                )),
                "gemini" => {
                    match read_media_attachment_bytes(
                        &resolved,
                        &original_mime,
                        MAX_AUDIO_ATTACH_BYTES,
                        "audio",
                    ) {
                        Ok((mime, base64)) => {
                            if pending_vision.len() >= VISION_MAX_PER_TURN {
                                return Some(format!(
                                    "{meta_prefix}[tool result] {tool} read the audio at {path} but it was NOT attached: this turn already carries the maximum of {cap} media attachments. Continue in a follow-up turn.",
                                    cap = VISION_MAX_PER_TURN
                                ));
                            }
                            pending_vision.push(crate::provider::VisionContent::audio(mime.clone(), base64));
                            Some(format!(
                                "{meta_prefix}[media result] The audio at {path} ({mime}) has been attached to this message as multimodal content (inlineData on the Gemini wire); inspect it from the attached content. Do not call {tool} again for the same audio in this turn."
                            ))
                        }
                        Err(e) => Some(format!(
                            "{meta_prefix}[tool result] {tool} could not attach the audio at {path}: {e}. The audio was NOT attached."
                        )),
                    }
                }
                "openai" | "" => {
                    let direct = matches!(
                        original_mime.as_str(),
                        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/mpeg" | "audio/mp3"
                    );
                    let (source_path, mime) = if direct {
                        (resolved.clone(), original_mime.clone())
                    } else {
                        let rt = crate::media::MediaRuntime::discover();
                        match crate::media::transcode_audio_to_wav(&resolved, &rt) {
                            Ok(wav) => (wav, "audio/wav".to_string()),
                            Err(e) => {
                                return Some(format!(
                                    "{meta_prefix}[tool result] {tool} could not attach the audio at {path}: container format '{original_mime}' cannot be sent as input_audio on the OpenAI-compatible wire (only wav and mp3 are accepted directly), and it could not be transcoded ({e}). The audio was NOT attached. Install ffmpeg on PATH or convert the file to wav/mp3."
                                ));
                            }
                        }
                    };
                    match read_media_attachment_bytes(&source_path, &mime, MAX_AUDIO_ATTACH_BYTES, "audio") {
                        Ok((mime, base64)) => {
                            if pending_vision.len() >= VISION_MAX_PER_TURN {
                                return Some(format!(
                                    "{meta_prefix}[tool result] {tool} read the audio at {path} but it was NOT attached: this turn already carries the maximum of {cap} media attachments. Continue in a follow-up turn.",
                                    cap = VISION_MAX_PER_TURN
                                ));
                            }
                            pending_vision.push(crate::provider::VisionContent::audio(mime.clone(), base64));
                            Some(format!(
                                "{meta_prefix}[media result] The audio at {path} ({mime}) has been attached to this message as multimodal content (input_audio on the OpenAI-compatible wire); inspect it from the attached content. Do not call {tool} again for the same audio in this turn."
                            ))
                        }
                        Err(e) => Some(format!(
                            "{meta_prefix}[tool result] {tool} could not attach the audio at {path}: {e}. The audio was NOT attached."
                        )),
                    }
                }
                other => Some(format!(
                    "{meta_prefix}[tool result] {tool} could not attach the audio at {path}: the current wire '{other}' has no audio content part; use an OpenAI-compatible or Gemini wire."
                )),
            }
        }
        crate::media::MediaKind::Video => {
            if !config.video_enabled {
                return Some(unsupported_media_message(
                    tool,
                    parsed.kind,
                    &path,
                    config.video_enabled,
                    config.audio_enabled,
                ));
            }
            if !parsed.frames.is_empty() {
                let mut attached = 0usize;
                let mut skipped = 0usize;
                for frame in &parsed.frames {
                    if pending_vision.len() >= VISION_MAX_PER_TURN {
                        skipped += 1;
                        continue;
                    }
                    let full = expand_home(frame);
                    match read_image_for_vision(&full.to_string_lossy()) {
                        Some((mime, base64)) => {
                            pending_vision.push(crate::provider::VisionContent {
                                mime,
                                base64,
                                offloaded: false,
                            });
                            attached += 1;
                        }
                        None => skipped += 1,
                    }
                }
                if attached == 0 {
                    return Some(format!(
                        "{meta_prefix}[tool result] {tool} read the video at {path} but none of its {} extracted frame(s) could be attached (unreadable or invalid image data). The video was NOT attached.",
                        parsed.frames.len()
                    ));
                }
                let limit_note = if skipped > 0 {
                    format!(
                        " {skipped} frame(s) were skipped (per-turn attachment cap of {cap} or unreadable).",
                        cap = VISION_MAX_PER_TURN
                    )
                } else {
                    String::new()
                };
                return Some(format!(
                    "{meta_prefix}[media result] {attached} frame(s) from the video at {path} were attached to this message as image content, in presentation order (earliest to latest); inspect them from the attached frames. The metadata above describes the source video.{limit_note} Do not call {tool} again for the same video in this turn."
                ));
            }
            let wire_l = wire.trim().to_ascii_lowercase();
            if wire_l == "gemini" {
                let resolved = crate::path_policy::resolve_real(&expand_home(&path));
                if let Some(r) = crate::path_policy::refusal(&resolved) {
                    return Some(format!(
                        "{meta_prefix}[tool result] {tool} refused to attach the video at {path}: {}",
                        r.reason()
                    ));
                }
                let mime = if parsed.mime.is_empty() {
                    "video/mp4".to_string()
                } else {
                    parsed.mime.clone()
                };
                match read_media_attachment_bytes(&resolved, &mime, MAX_VIDEO_ATTACH_BYTES, "video") {
                    Ok((mime, base64)) => {
                        if pending_vision.len() >= VISION_MAX_PER_TURN {
                            return Some(format!(
                                "{meta_prefix}[tool result] {tool} read the video at {path} but it was NOT attached: this turn already carries the maximum of {cap} media attachments. Continue in a follow-up turn.",
                                cap = VISION_MAX_PER_TURN
                            ));
                        }
                        pending_vision.push(crate::provider::VisionContent::video(mime.clone(), base64));
                        Some(format!(
                            "{meta_prefix}[media result] The raw video at {path} ({mime}) has been attached to this message as inlineData on the Gemini wire (video support is declared and no frames were extracted). You can inspect it directly. Do not call {tool} again for the same video in this turn."
                        ))
                    }
                    Err(e) => Some(format!(
                        "{meta_prefix}[tool result] {tool} could not attach the video at {path}: {e}. The video was NOT attached; install ffmpeg and ffprobe on PATH so frames can be extracted as images, or provide a smaller video."
                    )),
                }
            } else {
                let reason = if parsed.frame_extraction == "unavailable" {
                    "ffmpeg and ffprobe were not found on PATH, so no video frames were extracted, and the current wire cannot carry raw video content."
                } else if parsed.frame_extraction == "failed" {
                    "video frame extraction failed, and the current wire cannot carry raw video content."
                } else {
                    "no video frames were extracted, and the current wire cannot carry raw video content."
                };
                let detail = if parsed.frame_error.is_empty() {
                    String::new()
                } else {
                    format!(" Last frame error: {}", parsed.frame_error)
                };
                Some(format!(
                    "{meta_prefix}[tool result] {tool} could not attach the video at {path}: {reason}{detail} The video was NOT attached. Install ffmpeg and ffprobe on PATH so frames can be extracted and attached as images (works on every wire), or use the Gemini wire which accepts inline video."
                ))
            }
        }
    }
}

/// Downscale an image for transmission. Returns `None` to mean "send as-is".
///
/// Deliberately conservative: any decode or encode failure returns `None` so
/// the caller falls back to the original bytes. A picture that is merely large
/// must never become a picture that is lost.
pub(super) fn shrink_for_vision(bytes: &[u8], mime: &str) -> Option<(String, Vec<u8>)> {
    use image::ImageEncoder;
    // Animated GIFs would lose their animation to a re-encode, and vision models
    // only ever see the first frame, so leave them alone entirely.
    if mime == "image/gif" {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    let long_edge = w.max(h);
    let small_enough = long_edge <= MAX_VISION_EDGE && bytes.len() <= VISION_PASSTHROUGH_BYTES;
    if small_enough {
        return None;
    }

    // `resize` fits the image inside the box and preserves the aspect ratio.
    let scaled = if long_edge > MAX_VISION_EDGE {
        img.resize(
            MAX_VISION_EDGE,
            MAX_VISION_EDGE,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    };

    let mut out: Vec<u8> = Vec::new();
    if scaled.color().has_alpha() {
        // Keep transparency (UI captures, diagrams with transparent padding).
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        encoder
            .write_image(
                scaled.to_rgba8().as_raw(),
                scaled.width(),
                scaled.height(),
                image::ExtendedColorType::Rgba8,
            )
            .ok()?;
        if out.len() >= bytes.len() {
            return None; // re-encode made it bigger; keep the original
        }
        Some(("image/png".to_string(), out))
    } else {
        let rgb = scaled.to_rgb8();
        let encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, VISION_JPEG_QUALITY);
        encoder
            .write_image(
                rgb.as_raw(),
                scaled.width(),
                scaled.height(),
                image::ExtendedColorType::Rgb8,
            )
            .ok()?;
        if out.len() >= bytes.len() {
            return None;
        }
        Some(("image/jpeg".to_string(), out))
    }
}

/// Leading signatures of the raster formats `vision_mime_for` accepts.
pub(crate) fn looks_like_image(b: &[u8]) -> bool {
    raster_mime_for_bytes(b).is_some()
}

/// Authoritative raster MIME from the file\'s magic bytes (v4.5.0).
/// An extension can lie; the bytes decide whether a file is a raster image.
pub(crate) fn raster_mime_for_bytes(b: &[u8]) -> Option<&'static str> {
    if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        let brand = &b[8..12];
        if matches!(
            brand,
            b"avif" | b"avis" | b"mif1" | b"msf1" | b"heic" | b"heif"
        ) {
            return Some("image/avif");
        }
    }
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("image/png");
    }
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if b.starts_with(&[0x42, 0x4d]) {
        return Some("image/bmp");
    }
    None
}

/// Dimensions from the header when the decoder can read them.
pub(crate) fn image_dimensions_for(
    path: &std::path::Path,
    bytes: &[u8],
) -> Option<(u32, u32)> {
    if let Ok((w, h)) = image::image_dimensions(path) {
        return Some((w, h));
    }
    // Minimal PNG header fallback (tests may use a signature + IHDR only).
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    None
}

pub(super) fn parse_image_data(result: &str) -> Option<ImageData> {
    const START: &str = "[IMAGE_DATA]";
    const END: &str = "[/IMAGE_DATA]";
    let s = result.find(START)?;
    let rest = &result[s + START.len()..];
    let e = rest.find(END)?;
    let data_url = &rest[..e];

    // Format: data:<mime>;base64,<payload>
    let (mime, base64) = data_url.strip_prefix("data:").and_then(|d| {
        let semi = d.find(';')?;
        let comma = d.find(',')?;
        let mime = &d[..semi];
        let payload = &d[comma + 1..];
        Some((mime.to_string(), payload.to_string()))
    })?;

    // Optional saved_path from a line like "saved_path:C:\..."
    let path = result
        .lines()
        .find(|l| l.starts_with("saved_path:"))
        .map(|l| l.trim_start_matches("saved_path:").to_string());

    Some(ImageData { mime, base64, path })
}

/// T3: extract key diagnostic lines from a failed test-run output.
/// Returns a compact 30-line summary covering the most actionable signals:
/// failed test names, error messages, assertion details, and stack head/tail.
pub(super) fn extract_test_key_lines(output: &str) -> Option<String> {
    let markers = [
        "FAILED",
        "ERROR",
        "error:",
        "Error:",
        "panic",
        "Panic",
        "AssertionError",
        "AssertionError",
        "assert",
        "Assert",
        "Expected",
        "expected",
        "Received",
        "received",
        "test result:",
        "failures:",
        "Traceback",
        "FAILED",
        "test_",
        "_test",
        "exit status",
    ];
    let mut picked: Vec<String> = Vec::new();
    let mut last_added = String::new();
    for line in output.lines() {
        let l = line.trim();
        if l.is_empty() || l == last_added {
            continue;
        }
        if markers.iter().any(|m| l.contains(m)) {
            picked.push(l.to_string());
            last_added = l.to_string();
        }
        if picked.len() >= 30 {
            break;
        }
    }
    if picked.is_empty() {
        None
    } else {
        Some(picked.join("\n"))
    }
}
