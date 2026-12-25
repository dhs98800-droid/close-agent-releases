//! read_media — read a local video or audio file into multimodal content.
//!
//! The tool never launches a player or any foreground window: it validates the
//! file, probes metadata when ffprobe is available, and (for video) extracts
//! evenly spaced JPEG frames with ffmpeg when available. The agent loop's media
//! bridge attaches the resulting frames/audio/video to the next request only
//! when the active model declares the corresponding capability.
//!
//! A missing ffmpeg/ffprobe is never fatal here: the output records the explicit
//! degradation so the bridge can either fall back (raw video on the Gemini
//! wire) or report a clear English error to the model.

use crate::media::{
    audio_format_label, classify_media, extract_video_frames, probe_media, FrameExtraction,
    MediaKind, MediaRuntime,
};
use crate::tool::{Tool, ToolArgs, ToolOutput, ToolSpec};

/// Audio files above this size are refused before any context attachment.
pub const MAX_AUDIO_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Video files above this size are refused even before frame extraction.
pub const MAX_VIDEO_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_FRAMES: usize = 4;
pub const MAX_FRAMES_LIMIT: usize = 12;

pub struct ReadMediaTool;

impl ReadMediaTool {
    /// Run with an injected runtime so tests can assert the missing-ffmpeg path
    /// deterministically on machines that do have ffmpeg installed.
    pub fn run_with_runtime(
        &self,
        args: ToolArgs,
        runtime: &MediaRuntime,
    ) -> anyhow::Result<ToolOutput> {
        let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
        if raw_path.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "read_media: missing 'path' argument — pass an absolute path to a local video or audio file"
            ));
        }
        let full = crate::agent::expand_home(raw_path.trim());
        let canonical = crate::path_policy::resolve_real(&full);
        if let Some(r) = crate::path_policy::refusal(&canonical) {
            return Err(anyhow::anyhow!(
                "read_media: refusing to read {raw_path}: {}",
                r.reason()
            ));
        }
        let meta = std::fs::metadata(&canonical)
            .map_err(|e| anyhow::anyhow!("read_media: cannot read {raw_path}: {e}"))?;
        if !meta.is_file() {
            return Err(anyhow::anyhow!("read_media: not a regular file: {raw_path}"));
        }
        if meta.len() == 0 {
            return Err(anyhow::anyhow!("read_media: file is empty: {raw_path}"));
        }
        let info = classify_media(&canonical)
            .map_err(|e| anyhow::anyhow!("read_media: {raw_path}: {e}"))?;
        match info.kind {
            MediaKind::Audio if meta.len() > MAX_AUDIO_FILE_BYTES => {
                return Err(anyhow::anyhow!(
                    "read_media: audio file is {} bytes, over the {} byte limit: {raw_path}",
                    meta.len(),
                    MAX_AUDIO_FILE_BYTES
                ));
            }
            MediaKind::Video if meta.len() > MAX_VIDEO_FILE_BYTES => {
                return Err(anyhow::anyhow!(
                    "read_media: video file is {} bytes, over the {} byte limit: {raw_path}",
                    meta.len(),
                    MAX_VIDEO_FILE_BYTES
                ));
            }
            _ => {}
        }
        let probe = probe_media(&canonical, runtime);
        let mut out = String::new();
        out.push_str(&format!("media_kind: {}\n", info.kind.as_str()));
        out.push_str(&format!("media_path: {}\n", canonical.display()));
        out.push_str(&format!("media_mime: {}\n", info.mime));
        out.push_str(&format!("media_format: {}\n", info.format));
        out.push_str(&format!("bytes: {}\n", meta.len()));
        match probe.duration_sec {
            Some(d) => out.push_str(&format!("duration_sec: {d:.3}\n")),
            None => out.push_str("duration_sec: unknown\n"),
        }

        match info.kind {
            MediaKind::Audio => {
                out.push_str(&format!("audio_format: {}\n", audio_format_label(&info)));
                if runtime.ffprobe.is_none() {
                    out.push_str("probe_note: ffprobe was not found on PATH; duration is unknown but the audio file itself can still be attached.\n");
                }
            }
            MediaKind::Video => {
                if let Some(w) = probe.width {
                    out.push_str(&format!("width: {w}\n"));
                }
                if let Some(h) = probe.height {
                    out.push_str(&format!("height: {h}\n"));
                }
                let max_frames = match args.get("max_frames") {
                    Some(v) => {
                        let raw = v.as_u64().ok_or_else(|| {
                            anyhow::anyhow!("read_media: 'max_frames' must be a positive integer")
                        })?;
                        (raw as usize).clamp(1, MAX_FRAMES_LIMIT)
                    }
                    None => DEFAULT_MAX_FRAMES,
                };
                let start_sec = match args.get("start_sec") {
                    Some(v) => {
                        let n = v.as_f64().ok_or_else(|| {
                            anyhow::anyhow!("read_media: 'start_sec' must be a number")
                        })?;
                        if !n.is_finite() || n < 0.0 {
                            return Err(anyhow::anyhow!(
                                "read_media: 'start_sec' must be >= 0"
                            ));
                        }
                        Some(n)
                    }
                    None => None,
                };
                let duration_sec = match args.get("duration_sec") {
                    Some(v) => {
                        let n = v.as_f64().ok_or_else(|| {
                            anyhow::anyhow!("read_media: 'duration_sec' must be a number")
                        })?;
                        if !n.is_finite() || n <= 0.0 {
                            return Err(anyhow::anyhow!(
                                "read_media: 'duration_sec' must be > 0"
                            ));
                        }
                        Some(n)
                    }
                    None => None,
                };
                match extract_video_frames(
                    &canonical,
                    max_frames,
                    start_sec,
                    duration_sec,
                    runtime,
                ) {
                    FrameExtraction::Frames(frames) => {
                        out.push_str("frame_extraction: ok\n");
                        out.push_str(&format!("frames: {}\n", frames.len()));
                        for (i, frame) in frames.iter().enumerate() {
                            out.push_str(&format!("frame_path: {}\n", frame.display()));
                            out.push_str(&format!("frame_index: {}\n", i + 1));
                        }
                    }
                    FrameExtraction::MissingRuntime => {
                        out.push_str("frame_extraction: unavailable\n");
                        out.push_str("missing_runtime: ffmpeg\n");
                        out.push_str(
                            "runtime_hint: ffmpeg and ffprobe were not found on PATH, so no video frames were extracted. Raw video can only be attached inline on the Gemini wire. Install ffmpeg and ffprobe to inspect video on every wire.\n",
                        );
                    }
                    FrameExtraction::Failed(err) => {
                        let one_line: String = err
                            .chars()
                            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                            .take(400)
                            .collect();
                        out.push_str("frame_extraction: failed\n");
                        out.push_str(&format!("frame_error: {one_line}\n"));
                        out.push_str(
                            "runtime_hint: ffmpeg is installed but frame extraction failed; check that ffprobe/ffmpeg can read the file. Raw video can only be attached inline on the Gemini wire.\n",
                        );
                    }
                }
            }
        }
        Ok(out)
    }
}

impl Tool for ReadMediaTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read_media".into(),
            description: "Read a local video or audio file as multimodal content you can inspect. \
                This tool never opens a player, a preview window or any foreground window. \
                Pass paths to local video files (.mp4, .mov, .webm, .mkv, .avi, ...) or audio \
                files (.mp3, .wav, .m4a, .ogg, .flac, ...). Video is sampled into evenly spaced \
                JPEG frames when ffmpeg/ffprobe are installed, and those frames are attached to \
                your next request as image content; on the Gemini wire raw video can be attached \
                inline when ffmpeg is missing. Audio is attached as an input_audio content part \
                on the OpenAI-compatible wire (wav and mp3 directly; other containers require \
                ffmpeg to transcode) or as inlineData on the Gemini wire. The Anthropic Messages \
                wire cannot carry audio or video. If a required local runtime is missing, the \
                result says what could not be attached and why. This tool is available only when \
                the active model declares video or audio support."
                .into(),
            parameters: crate::tool::object_schema(
                vec!["path"],
                serde_json::json!({
                    "path": {
                        "type": "string",
                        "description": "Absolute or ~-prefixed path to a local video or audio file to read (for example /Users/me/clip.mp4 or ./notes.mp3)."
                    },
                    "max_frames": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 12,
                        "description": "For video: number of evenly spaced frames to extract and attach as images (default 4, max 12). Requires ffmpeg/ffprobe."
                    },
                    "start_sec": {
                        "type": "number",
                        "minimum": 0,
                        "description": "For video: start offset in seconds for frame sampling (default 0)."
                    },
                    "duration_sec": {
                        "type": "number",
                        "exclusiveMinimum": 0,
                        "description": "For video: length in seconds of the sampling window (default: to the end of the file)."
                    }
                }),
            ),
        }
    }

    fn run(&self, args: ToolArgs) -> anyhow::Result<ToolOutput> {
        let runtime = MediaRuntime::discover();
        self.run_with_runtime(args, &runtime)
    }

    fn read_only(&self) -> bool {
        true
    }
}

#[cfg(test)]
fn write_wav(dir: &std::path::Path) -> std::path::PathBuf {
    let f = dir.join("tone.wav");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&36u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&[1, 0, 1, 0, 0x80, 0x3e, 0, 0, 0, 0x7d, 0, 0, 2, 0, 16, 0]);
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    std::fs::write(&f, bytes).expect("write wav");
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_is_english_and_requires_path() {
        let t = ReadMediaTool;
        let spec = t.spec();
        assert_eq!(spec.name, "read_media");
        assert!(!spec.description.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
        let req = spec.parameters["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "path"));
        let first = crate::tool_docs::first_sentence(&spec.description);
        assert!(first.chars().count() <= 96, "first sentence too long: {first}");
        assert!(first.ends_with('.'), "{first}");
    }

    #[test]
    fn missing_path_error_names_path() {
        let r = ReadMediaTool.run_with_runtime(serde_json::json!({}), &MediaRuntime::none());
        let e = r.err().unwrap().to_string();
        assert!(e.contains("path"), "{e}");
    }

    #[test]
    fn rejects_plain_text_renamed_as_audio() {
        let dir = std::env::temp_dir().join(format!("close_read_media_txt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("note.mp3");
        std::fs::write(&f, b"hello, this is not audio").unwrap();
        let r = ReadMediaTool.run_with_runtime(
            serde_json::json!({"path": f.to_string_lossy()}),
            &MediaRuntime::none(),
        );
        let e = r.err().unwrap().to_string();
        assert!(e.contains("text") || e.contains("container"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_wav_and_emits_machine_markers() {
        let dir = std::env::temp_dir().join(format!("close_read_media_wav_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = write_wav(&dir);
        let out = ReadMediaTool
            .run_with_runtime(
                serde_json::json!({"path": f.to_string_lossy()}),
                &MediaRuntime::none(),
            )
            .unwrap();
        assert!(out.contains("media_kind: audio"), "{out}");
        assert!(out.contains("media_mime: audio/wav"), "{out}");
        assert!(out.contains("audio_format: wav"), "{out}");
        assert!(out.contains("media_path:"), "{out}");
        assert!(out.contains("probe_note: ffprobe was not found"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn video_without_runtime_reports_explicit_degradation() {
        let dir = std::env::temp_dir().join(format!("close_read_media_mp4_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("clip.mp4");
        let mut bytes = vec![0u8; 24];
        bytes[4..8].copy_from_slice(b"ftyp");
        bytes[8..12].copy_from_slice(b"isom");
        std::fs::write(&f, bytes).unwrap();
        let out = ReadMediaTool
            .run_with_runtime(
                serde_json::json!({"path": f.to_string_lossy(), "max_frames": 3}),
                &MediaRuntime::none(),
            )
            .unwrap();
        assert!(out.contains("media_kind: video"), "{out}");
        assert!(out.contains("frame_extraction: unavailable"), "{out}");
        assert!(out.contains("missing_runtime: ffmpeg"), "{out}");
        assert!(out.contains("Gemini wire"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
