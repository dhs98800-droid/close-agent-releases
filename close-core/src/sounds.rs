//! P18 task 1: synthesized notification sounds.
//!
//! Three low-volume pure-sine WAV files are synthesized into the data directory
//! on first launch (ask / done / error). Playback failure degrades silently.

use std::path::{Path, PathBuf};

/// (frequency_hz, duration_ms) — a sound is one or more sine segments.
type Segment = (f32, f32);

struct SoundSpec {
    name: &'static str,
    segments: &'static [Segment],
}

const SOUNDS: &[SoundSpec] = &[
    SoundSpec { name: "ask", segments: &[(660.0, 150.0), (880.0, 150.0)] },
    SoundSpec { name: "done", segments: &[(523.0, 150.0), (784.0, 150.0)] },
    SoundSpec { name: "error", segments: &[(196.0, 300.0)] },
];

/// Directory holding the synthesized sound files.
pub fn sounds_dir() -> PathBuf {
    crate::journal::data_root().join("sounds")
}

/// Ensure the three WAV files exist (synthesized on first launch). Returns
/// `(name, path)` pairs. Never fails the caller.
pub fn ensure_sound_files() -> Vec<(String, PathBuf)> {
    let dir = sounds_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for s in SOUNDS {
        let path = dir.join(format!("{}.wav", s.name));
        if !path.exists()
            && synth_wav(&path, s.segments).is_ok() {
                tracing::info!(sound = s.name, "synthesized notification sound");
            }
        out.push((s.name.to_string(), path));
    }
    out
}

/// Write a mono 16-bit PCM WAV at 44.1 kHz from sine segments (≤300ms, low vol).
fn synth_wav(path: &Path, segments: &[Segment]) -> anyhow::Result<()> {
    const SAMPLE_RATE: u32 = 44100;
    const AMP: f32 = 0.18;
    let mut samples: Vec<i16> = Vec::new();
    for &(freq, dur_ms) in segments {
        let n = (SAMPLE_RATE as f32 * dur_ms / 1000.0).max(1.0) as usize;
        for i in 0..n {
            let t = i as f32 / SAMPLE_RATE as f32;
            let v = (t * freq * 2.0 * std::f32::consts::PI).sin() * AMP;
            samples.push((v * i16::MAX as f32) as i16);
        }
    }

    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + samples.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVE");
    b.extend_from_slice(b"fmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    b.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    b.extend_from_slice(&2u16.to_le_bytes()); // block align
    b.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synth_wav_writes_valid_riff() {
        let dir = std::env::temp_dir().join(format!("close_snd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.wav");
        synth_wav(&p, &[(660.0, 100.0)]).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(&bytes[36..40], b"data");
        // 100ms @ 44100 → 4410 samples * 2 bytes.
        assert_eq!(bytes.len(), 44 + 4410 * 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
