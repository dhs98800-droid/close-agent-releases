//! Provider-neutral local media inspection helpers (video / audio).
//!
//! This module never opens a player, a preview window or any GUI surface. The
//! only child processes it may spawn are 'ffprobe' and 'ffmpeg', with stdin
//! closed, stdout/stderr captured, and a hidden console window on Windows.
//!
//! Both binaries are OPTIONAL. When they are missing the caller gets an explicit
//! degradation state (not a panic and not a silent empty list).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Media family a local file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Audio,
    Video,
}

impl MediaKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MediaKind::Audio => "audio",
            MediaKind::Video => "video",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "audio" => Some(MediaKind::Audio),
            "video" => Some(MediaKind::Video),
            _ => None,
        }
    }
}

/// A validated local media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFileInfo {
    pub kind: MediaKind,
    pub path: PathBuf,
    pub mime: String,
    /// Normalised container label ('mp4', 'mp3', 'wav', ...).
    pub format: String,
    /// Lower-case source extension.
    pub ext: String,
}

/// Metadata learned from 'ffprobe' (all fields optional — the probe is optional).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaProbe {
    pub duration_sec: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Optional local runtime discovered on PATH, or injected by a test.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaRuntime {
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
}

impl MediaRuntime {
    /// Locate 'ffmpeg' / 'ffprobe' on PATH. Missing tools stay None.
    pub fn discover() -> Self {
        Self {
            ffmpeg: find_program("ffmpeg"),
            ffprobe: find_program("ffprobe"),
        }
    }

    /// An explicit "no runtime installed" value (used by tests and fallbacks).
    pub fn none() -> Self {
        Self::default()
    }
}

/// Outcome of a video frame-extraction attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameExtraction {
    /// Extracted frame image paths, in presentation order.
    Frames(Vec<PathBuf>),
    /// The ffmpeg binary is not installed on PATH.
    MissingRuntime,
    /// ffmpeg ran (or could not start) and produced no usable frame.
    Failed(String),
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let c = dir.join(format!("{name}.{ext}"));
                if c.is_file() {
                    return Some(c);
                }
            }
        }
    }
    None
}

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Extension to (kind, mime, format). Unknown extensions are rejected: guessing
/// from a random extension is how a text file gets shipped as a video.
fn classify_extension(ext: &str) -> Option<(MediaKind, &'static str, &'static str)> {
    match ext {
        // Video containers.
        "mp4" => Some((MediaKind::Video, "video/mp4", "mp4")),
        "m4v" => Some((MediaKind::Video, "video/x-m4v", "m4v")),
        "mov" => Some((MediaKind::Video, "video/quicktime", "mov")),
        "webm" => Some((MediaKind::Video, "video/webm", "webm")),
        "mkv" => Some((MediaKind::Video, "video/x-matroska", "mkv")),
        "avi" => Some((MediaKind::Video, "video/x-msvideo", "avi")),
        "mpg" | "mpeg" => Some((MediaKind::Video, "video/mpeg", "mpeg")),
        "ts" | "m2ts" => Some((MediaKind::Video, "video/mp2t", "ts")),
        "3gp" => Some((MediaKind::Video, "video/3gpp", "3gp")),
        "flv" => Some((MediaKind::Video, "video/x-flv", "flv")),
        "wmv" => Some((MediaKind::Video, "video/x-ms-wmv", "wmv")),
        "ogv" => Some((MediaKind::Video, "video/ogg", "ogv")),
        // Audio containers.
        "mp3" => Some((MediaKind::Audio, "audio/mpeg", "mp3")),
        "wav" => Some((MediaKind::Audio, "audio/wav", "wav")),
        "m4a" => Some((MediaKind::Audio, "audio/mp4", "m4a")),
        "aac" => Some((MediaKind::Audio, "audio/aac", "aac")),
        "ogg" | "oga" => Some((MediaKind::Audio, "audio/ogg", "ogg")),
        "opus" => Some((MediaKind::Audio, "audio/opus", "opus")),
        "flac" => Some((MediaKind::Audio, "audio/flac", "flac")),
        "weba" => Some((MediaKind::Audio, "audio/webm", "weba")),
        "wma" => Some((MediaKind::Audio, "audio/x-ms-wma", "wma")),
        "amr" => Some((MediaKind::Audio, "audio/amr", "amr")),
        _ => None,
    }
}

/// Whether the leading bytes look like a plausible container for ext/kind.
fn container_matches(kind: MediaKind, ext: &str, bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let ftyp = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
    let ebml = bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]);
    let riff = bytes.starts_with(b"RIFF");
    let avi = riff && bytes.len() >= 12 && &bytes[8..12] == b"AVI ";
    let wave = riff && bytes.len() >= 12 && &bytes[8..12] == b"WAVE";
    let ogg = bytes.starts_with(b"OggS");
    let flac = bytes.starts_with(b"fLaC");
    let id3 = bytes.starts_with(b"ID3");
    let mpeg_sync = bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0;
    let id3_or_mpeg = id3 || mpeg_sync;
    let wmv_magic = bytes.starts_with(&[0x30, 0x26, 0xB2, 0x75]);
    match kind {
        MediaKind::Video => match ext {
            "mp4" | "m4v" | "mov" | "3gp" => ftyp,
            "webm" | "mkv" => ebml || ogg,
            "avi" => avi || riff,
            "mpg" | "mpeg" => mpeg_sync || bytes.starts_with(&[0x00, 0x00, 0x01, 0xBA]),
            "ts" | "m2ts" => bytes[0] == 0x47 || bytes.starts_with(&[0x00, 0x00, 0x01, 0xBA]),
            "flv" => bytes.starts_with(b"FLV"),
            "wmv" => wmv_magic,
            "ogv" => ogg,
            _ => ftyp || ebml || riff || ogg || mpeg_sync,
        },
        MediaKind::Audio => match ext {
            "wav" => wave || riff,
            "mp3" => id3_or_mpeg,
            "m4a" | "aac" => ftyp || mpeg_sync || bytes.starts_with(&[0xFF, 0xF1]),
            "ogg" | "oga" | "opus" => ogg,
            "flac" => flac,
            "weba" => ebml,
            "wma" => wmv_magic,
            "amr" => bytes.starts_with(b"#!AMR"),
            _ => ftyp || riff || ogg || flac || id3_or_mpeg,
        },
    }
}

fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let printable = bytes
        .iter()
        .filter(|b| **b == b'\n' || **b == b'\r' || **b == b'\t' || (0x20..0x7f).contains(*b))
        .count();
    printable == bytes.len()
}

/// Validate a local media file from its extension AND its leading magic bytes.
pub fn classify_media(path: &Path) -> Result<MediaFileInfo, String> {
    let ext = extension_of(path);
    let (kind, mime, format) = classify_extension(&ext)
        .ok_or_else(|| format!("unsupported extension '.{ext}' (expected a video or audio container)"))?;
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("cannot open file: {e}"))?;
    let mut head = [0u8; 32];
    let n = file.read(&mut head).map_err(|e| format!("cannot read file: {e}"))?;
    let bytes = &head[..n];
    if looks_like_text(bytes) {
        return Err("file looks like plain text, not an audio/video container".to_string());
    }
    if !container_matches(kind, &ext, bytes) {
        return Err(format!(
            "file bytes do not match a recognised {kind} container for '.{ext}'",
            kind = kind.as_str()
        ));
    }
    Ok(MediaFileInfo {
        kind,
        path: path.to_path_buf(),
        mime: mime.to_string(),
        format: format.to_string(),
        ext,
    })
}

/// Format label used by OpenAI's input_audio.format field.
pub fn audio_format_label(info: &MediaFileInfo) -> String {
    match info.mime.as_str() {
        "audio/mpeg" => "mp3".to_string(),
        "audio/wav" => "wav".to_string(),
        "audio/mp4" => "m4a".to_string(),
        "audio/ogg" => "ogg".to_string(),
        "audio/flac" => "flac".to_string(),
        "audio/aac" => "aac".to_string(),
        "audio/opus" => "opus".to_string(),
        "audio/webm" => "webm".to_string(),
        _ => info.format.clone(),
    }
}

fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run a local tool with no shell, no stdin, captured output and a hard timeout.
fn run_capture(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<(bool, String, String), String> {
    let mut cmd = hidden_command(program);
    cmd.args(args);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.display()))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            let _ = std::io::Read::read_to_end(pipe, &mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = std::io::Read::read_to_end(pipe, &mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("waiting for {} failed: {e}", program.display())),
        }
    };
    let out = out_handle.join().unwrap_or_default();
    let err = err_handle.join().unwrap_or_default();
    let out = String::from_utf8_lossy(&out).to_string();
    let err = String::from_utf8_lossy(&err).to_string();
    match status {
        Some(st) => Ok((st.success(), out, err)),
        None => Err(format!(
            "{} timed out after {}s",
            program.display(),
            timeout.as_secs()
        )),
    }
}

/// Probe duration/dimensions via ffprobe. Missing ffprobe yields all-None.
pub fn probe_media(path: &Path, runtime: &MediaRuntime) -> MediaProbe {
    let mut probe = MediaProbe::default();
    let Some(ffprobe) = runtime.ffprobe.as_ref() else {
        return probe;
    };
    let args = vec![
        "-v".to_string(),
        "error".to_string(),
        "-print_format".to_string(),
        "json".to_string(),
        "-show_format".to_string(),
        "-show_streams".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let Ok((true, out, _)) = run_capture(ffprobe, &args, Duration::from_secs(15)) else {
        return probe;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) else {
        return probe;
    };
    probe.duration_sec = v
        .pointer("/format/duration")
        .and_then(|d| d.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0);
    if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
        for s in streams {
            if s.get("codec_type").and_then(|c| c.as_str()) == Some("video") {
                if probe.width.is_none() {
                    probe.width = s.get("width").and_then(|w| w.as_u64()).map(|w| w as u32);
                }
                if probe.height.is_none() {
                    probe.height = s.get("height").and_then(|h| h.as_u64()).map(|h| h as u32);
                }
            }
        }
    }
    probe
}

/// Parse a 'Duration: 00:00:12.34' line from ffmpeg's banner output.
fn parse_ffmpeg_duration(stderr: &str) -> Option<f64> {
    let idx = stderr.find("Duration:")?;
    let rest = stderr[idx + "Duration:".len()..].trim_start();
    let token = rest.split(',').next()?.trim();
    let mut parts = token.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    let total = h * 3600.0 + m * 60.0 + s;
    total.is_finite().then_some(total)
}

fn ffmpeg_duration_hint(ffmpeg: &Path, path: &Path) -> Option<f64> {
    let args = vec![
        "-hide_banner".to_string(),
        "-i".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let (_, _, err) = run_capture(ffmpeg, &args, Duration::from_secs(15)).ok()?;
    parse_ffmpeg_duration(&err)
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("close-media-{prefix}-{}-{n}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Extract evenly spaced JPEG frames from a video using ffmpeg.
///
/// The frames are written to a fresh temp directory (no GUI, no shell). The
/// caller is responsible for reading them before they are no longer needed.
pub fn extract_video_frames(
    path: &Path,
    max_frames: usize,
    start_sec: Option<f64>,
    duration_sec: Option<f64>,
    runtime: &MediaRuntime,
) -> FrameExtraction {
    let Some(ffmpeg) = runtime.ffmpeg.as_ref() else {
        return FrameExtraction::MissingRuntime;
    };
    let n = max_frames.clamp(1, 12);
    let start = start_sec.unwrap_or(0.0).max(0.0);
    let probe = probe_media(path, runtime);
    let total_duration = duration_sec
        .or(probe.duration_sec)
        .or_else(|| ffmpeg_duration_hint(ffmpeg, path));
    let out_dir = unique_temp_dir("frames");
    let mut frames: Vec<PathBuf> = Vec::new();
    let mut last_error = String::new();

    let mut extract_at = |t: f64, idx: usize| -> bool {
        let out = out_dir.join(format!("frame_{:02}.jpg", idx + 1));
        let args = vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
            "-nostdin".to_string(),
            "-y".to_string(),
            "-ss".to_string(),
            format!("{t:.3}"),
            "-i".to_string(),
            path.to_string_lossy().to_string(),
            "-frames:v".to_string(),
            "1".to_string(),
            "-vf".to_string(),
            "scale=1280:-2:force_original_aspect_ratio=decrease".to_string(),
            "-q:v".to_string(),
            "3".to_string(),
            out.to_string_lossy().to_string(),
        ];
        match run_capture(ffmpeg, &args, Duration::from_secs(30)) {
            Ok((true, _, err)) => {
                let ok = out.is_file() && std::fs::metadata(&out).map(|m| m.len() > 0).unwrap_or(false);
                if ok {
                    frames.push(out);
                } else if last_error.is_empty() {
                    last_error = format!("ffmpeg produced no frame at {t:.2}s: {}", err.trim());
                }
                ok
            }
            Ok((false, _, err)) => {
                if last_error.is_empty() {
                    last_error = format!("ffmpeg failed at {t:.2}s: {}", err.trim());
                }
                false
            }
            Err(e) => {
                if last_error.is_empty() {
                    last_error = e;
                }
                false
            }
        }
    };

    match total_duration {
        Some(d) if d > 0.0 => {
            let available = (d - start).max(0.0);
            let window = duration_sec
                .map(|w| w.min(available))
                .unwrap_or(available)
                .max(0.05);
            for i in 0..n {
                let frac = (i as f64 + 0.5) / n as f64;
                let mut t = start + window * frac;
                if t >= d {
                    t = (d - 0.01).max(0.0);
                }
                extract_at(t, i);
            }
        }
        _ => {
            // Duration unknown: sample one frame per second for at most n frames.
            for i in 0..n {
                extract_at(start + i as f64, i);
            }
        }
    }

    if frames.is_empty() {
        let _ = std::fs::remove_dir_all(&out_dir);
        FrameExtraction::Failed(if last_error.is_empty() {
            "ffmpeg extracted no frames".to_string()
        } else {
            last_error.chars().take(400).collect()
        })
    } else {
        FrameExtraction::Frames(frames)
    }
}

/// Transcode an unsupported audio container into 16 kHz mono WAV via ffmpeg.
pub fn transcode_audio_to_wav(path: &Path, runtime: &MediaRuntime) -> Result<PathBuf, String> {
    let Some(ffmpeg) = runtime.ffmpeg.as_ref() else {
        return Err("ffmpeg is not installed on PATH".to_string());
    };
    let out_dir = unique_temp_dir("audio");
    let out = out_dir.join("audio.wav");
    let args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
        "-y".to_string(),
        "-i".to_string(),
        path.to_string_lossy().to_string(),
        "-ac".to_string(),
        "1".to_string(),
        "-ar".to_string(),
        "16000".to_string(),
        "-c:a".to_string(),
        "pcm_s16le".to_string(),
        out.to_string_lossy().to_string(),
    ];
    match run_capture(ffmpeg, &args, Duration::from_secs(60)) {
        Ok((true, _, _))
            if out.is_file() && std::fs::metadata(&out).map(|m| m.len() > 0).unwrap_or(false) =>
        {
            Ok(out)
        }
        Ok((_, _, err)) => Err(format!("ffmpeg could not transcode the audio: {}", err.trim())),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_file() -> PathBuf {
        let dir = unique_temp_dir("unit-wav");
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
        std::fs::write(&f, bytes).unwrap();
        f
    }

    #[test]
    fn classifies_wav_and_rejects_text_renamed_to_mp4() {
        let wav = wav_file();
        let info = classify_media(&wav).unwrap();
        assert_eq!(info.kind, MediaKind::Audio);
        assert_eq!(info.mime, "audio/wav");
        assert_eq!(audio_format_label(&info), "wav");
        let _ = std::fs::remove_dir_all(wav.parent().unwrap());

        let dir = unique_temp_dir("unit-fake");
        let fake = dir.join("fake.mp4");
        std::fs::write(&fake, b"this is plain text pretending to be a video").unwrap();
        let err = classify_media(&fake).unwrap_err();
        assert!(err.contains("text") || err.contains("container"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_runtime_is_an_explicit_degradation() {
        let dir = unique_temp_dir("unit-video");
        let v = dir.join("clip.mp4");
        let mut bytes = vec![0u8; 24];
        bytes[4..8].copy_from_slice(b"ftyp");
        bytes[8..12].copy_from_slice(b"isom");
        std::fs::write(&v, bytes).unwrap();
        let info = classify_media(&v).unwrap();
        assert_eq!(info.kind, MediaKind::Video);
        let out = extract_video_frames(&v, 4, None, None, &MediaRuntime::none());
        assert_eq!(out, FrameExtraction::MissingRuntime);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_ffmpeg_duration_banner() {
        let sample = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'x.mp4':\n  Duration: 00:01:02.50, start: 0.0, bitrate: 10 kb/s";
        assert_eq!(parse_ffmpeg_duration(sample), Some(62.5));
        assert_eq!(parse_ffmpeg_duration("no duration here"), None);
    }
}
