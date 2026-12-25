//! Hardware detection for local-model runtime tuning.
//!
//! Detects total/available RAM, CPU name/core count, and discrete-GPU VRAM so
//! the UI can recommend CPU-vs-GPU offload and whether memory-mapping a model
//! is safe. Detection is best-effort and NEVER panics or errors: unknown fields
//! are `0`/empty, because this only ever tunes performance — a detection
//! failure must never take the app down.
//!
//! Windows VRAM comes from the display-adapter registry key
//! (`HardwareInformation.qwMemorySize`); on other platforms (and as a Windows
//! fallback) we parse `nvidia-smi` when present. CPU/RAM come from `sysinfo`.

use serde::{Deserialize, Serialize};

use crate::platform::GpuProbe;

/// A single detected GPU.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuInfo {
    /// Adapter description, e.g. "NVIDIA GeForce RTX 4090".
    pub name: String,
    /// Dedicated VRAM in MiB (0 = unknown / integrated / shared).
    pub vram_mb: u64,
    /// Vendor bucket: "nvidia" | "amd" | "intel" | "unknown".
    pub kind: String,
}

/// Host hardware snapshot. All fields are best-effort.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub cpu: String,
    pub cpu_cores: usize,
    /// Total physical RAM in MiB.
    pub ram_total_mb: u64,
    /// Currently available RAM in MiB.
    pub ram_avail_mb: u64,
    pub gpus: Vec<GpuInfo>,
    /// Which probe produced `gpus` (v1.1.4). Named for the METHOD, so it stays
    /// honest when the probe runs and finds nothing: on Linux this is always
    /// `NvidiaSmi`, which is exactly why a Radeon box reports no GPU and the UI
    /// has to say so instead of implying the machine has none.
    #[serde(default)]
    pub gpu_probe: GpuProbe,
}

impl HardwareInfo {
    /// Largest single-GPU dedicated VRAM in MiB (0 when no discrete GPU known).
    pub fn max_vram_mb(&self) -> u64 {
        self.gpus.iter().map(|g| g.vram_mb).max().unwrap_or(0)
    }

    /// True when at least one GPU with a known dedicated VRAM was found.
    pub fn has_gpu(&self) -> bool {
        self.max_vram_mb() > 0
    }

    /// A human-readable GPU summary, e.g. "RTX 4090 (24 GB)" or "none".
    pub fn gpu_summary(&self) -> String {
        match self.gpus.iter().max_by_key(|g| g.vram_mb) {
            Some(g) if g.vram_mb > 0 => format!("{} ({} GB)", g.name, g.vram_mb / 1024),
            Some(g) => g.name.clone(),
            None => String::new(),
        }
    }
}

/// Detect host hardware. Never fails; returns whatever could be read.
///
/// CPU name / core count / GPU list are cached for the process (expensive:
/// sysinfo refresh + registry enumeration) and only RAM is refreshed each call
/// (it changes at runtime, and reading it is cheap). This matters because the
/// runtime calls `detect()` when building a local-model provider.
pub fn detect() -> HardwareInfo {
    let stat = static_parts();
    let mut hw = HardwareInfo {
        cpu: stat.cpu.clone(),
        cpu_cores: stat.cpu_cores,
        ram_total_mb: 0,
        ram_avail_mb: 0,
        gpus: stat.gpus.clone(),
        gpu_probe: stat.gpu_probe,
    };
    if let Some((total, avail)) = read_ram_mb() {
        hw.ram_total_mb = total;
        hw.ram_avail_mb = avail;
    }
    hw
}

/// Process-cached CPU/GPU parts that do not change during a run.
fn static_parts() -> &'static HardwareInfo {
    use std::sync::OnceLock;
    static S: OnceLock<HardwareInfo> = OnceLock::new();
    S.get_or_init(|| {
        let mut hw = HardwareInfo::default();
        {
            use sysinfo::System;
            let mut sys = System::new();
            let _ = sys.refresh_cpu_usage();
            hw.cpu_cores = sys.cpus().len();
            hw.cpu = sys
                .cpus()
                .first()
                .map(|c| c.brand().trim().to_string())
                .unwrap_or_default();
        }
        let (gpus, gpu_probe) = detect_gpus();
        hw.gpus = gpus;
        hw.gpu_probe = gpu_probe;
        hw
    })
}

/// Total + available RAM in MiB (cheap; refreshed every `detect()`).
fn read_ram_mb() -> Option<(u64, u64)> {
    use sysinfo::System;
    let mut sys = System::new();
    sys.refresh_memory();
    Some((sys.total_memory() / (1024 * 1024), sys.available_memory() / (1024 * 1024)))
}

/// Discover GPUs, and report which probe produced the answer.
///
/// Windows: display-adapter registry. macOS: system_profiler. Everything else,
/// and both of the above as a fallback: nvidia-smi. The returned probe is the
/// platform's declared primary method even when it found nothing, so the UI can
/// tell "this machine has no GPU" apart from "we cannot look here".
fn detect_gpus() -> (Vec<GpuInfo>, GpuProbe) {
    let declared = crate::platform::PlatformCaps::current().gpu_probe;
    #[cfg(target_os = "macos")]
    {
        if let Ok(v) = macos_gpus() {
            if !v.is_empty() {
                return (v, GpuProbe::SystemProfiler);
            }
        }
    }
    match nvidia_smi_gpus() {
        Some(v) => (v, GpuProbe::NvidiaSmi),
        None => (Vec::new(), declared),
    }
}

/// macOS GPU discovery via `system_profiler SPDisplaysDataType -json`.
///
/// On Apple Silicon the GPU shares unified memory; when the profiler reports no
/// dedicated VRAM we report a conservative fraction of total RAM (Apple lets the
/// GPU use up to ~75% of unified memory) so the UI's GPU/auto logic works.
#[cfg(target_os = "macos")]
fn macos_gpus() -> std::io::Result<Vec<GpuInfo>> {
    let out = std::process::Command::new("system_profiler")
        .args(["SPDisplaysDataType", "-json"])
        .output()?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null);
    let mut gpus = Vec::new();
    if let Some(arr) = v.get("SPDisplaysDataType").and_then(|x| x.as_array()) {
        for item in arr {
            let name = item
                .get("sppci_model")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                continue;
            }
            let mut vram_mb = 0u64;
            for key in ["spdisplays_vram", "spdisplays_vram_shared"] {
                if let Some(s) = item.get(key).and_then(|x| x.as_str()) {
                    vram_mb = vram_mb.max(parse_vram_mb(s));
                }
            }
            if vram_mb == 0 {
                // Unified memory (Apple Silicon): ~75% of physical RAM.
                vram_mb = unified_ram_mb().saturating_mul(3) / 4;
            }
            gpus.push(GpuInfo {
                kind: if name.to_lowercase().contains("apple") { "apple".to_string() } else { classify_gpu(&name) },
                name,
                vram_mb,
            });
        }
    }
    Ok(gpus)
}

/// Parse a "8 GB" / "5461 MB" style string into MiB.
#[cfg(target_os = "macos")]
fn parse_vram_mb(s: &str) -> u64 {
    let t = s.trim().to_lowercase();
    let num: f64 = t.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0.0);
    if t.contains("gb") {
        (num * 1024.0) as u64
    } else {
        num as u64
    }
}

/// Physical RAM in MiB via `sysctl -n hw.memsize`.
#[cfg(target_os = "macos")]
fn unified_ram_mb() -> u64 {
    let out = std::process::Command::new("sysctl").args(["-n", "hw.memsize"]).output();
    if let Ok(o) = out {
        if let Ok(s) = String::from_utf8(o.stdout) {
            if let Ok(bytes) = s.trim().parse::<u64>() {
                return bytes / (1024 * 1024);
            }
        }
    }
    0
}

/// Classify a GPU description into a coarse vendor bucket.
pub fn classify_gpu(name: &str) -> String {
    let n = name.to_lowercase();
    if n.contains("nvidia") || n.contains("geforce") || n.contains("rtx") || n.contains("quadro") || n.contains("tesla") {
        "nvidia".to_string()
    } else if n.contains("amd") || n.contains("radeon") || n.contains("firepro") {
        "amd".to_string()
    } else if n.contains("intel") || n.contains("arc ") || n.contains("iris") || n.contains("uhd graphics") {
        "intel".to_string()
    } else {
        "unknown".to_string()
    }
}



fn nvidia_smi_gpus() -> Option<Vec<GpuInfo>> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args(["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"]);
    crate::util::hide_console(&mut cmd);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut v = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(',');
        let name = parts.next().unwrap_or("").trim().to_string();
        let vram_mb = parts.next().unwrap_or("0").trim().parse::<u64>().unwrap_or(0);
        if name.is_empty() {
            continue;
        }
        v.push(GpuInfo { kind: "nvidia".to_string(), name, vram_mb });
    }
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_never_panics_and_reports_ram() {
        let hw = detect();
        // Any machine running the tests has SOME ram and at least one logical
        // core; we only assert non-degenerate values, never exact numbers.
        assert!(hw.ram_total_mb > 0, "total ram should be detected");
        assert!(hw.cpu_cores >= 1, "at least one logical core");
    }

    #[test]
    fn classify_gpu_buckets() {
        assert_eq!(classify_gpu("NVIDIA GeForce RTX 4090"), "nvidia");
        assert_eq!(classify_gpu("AMD Radeon RX 7900 XTX"), "amd");
        assert_eq!(classify_gpu("Intel(R) UHD Graphics 630"), "intel");
        assert_eq!(classify_gpu("Some Virtual Adapter"), "unknown");
    }

    #[test]
    fn gpu_probe_reports_the_method_not_a_guess() {
        let hw = detect();
        let declared = crate::platform::PlatformCaps::current().gpu_probe;
        if hw.gpus.is_empty() {
            // Nothing found: the method is still reported, so the UI can explain
            // the gap instead of implying the machine has no GPU.
            assert_eq!(hw.gpu_probe, declared);
        }
        if declared == GpuProbe::Unavailable {
            assert!(hw.gpus.is_empty(), "a platform with no probe cannot report a GPU");
            assert_eq!(hw.gpu_probe, GpuProbe::Unavailable);
        }
    }

    #[test]
    fn hardware_json_without_gpu_probe_still_deserializes() {
        // The field is additive: an older payload (or an older client) must not
        // break, and the default states "we did not look".
        let json = r#"{"cpu":"x","cpu_cores":2,"ram_total_mb":1,"ram_avail_mb":1,"gpus":[]}"#;
        let hw: HardwareInfo = serde_json::from_str(json).unwrap();
        assert_eq!(hw.gpu_probe, GpuProbe::Unavailable);
        assert!(!hw.has_gpu());
    }

    #[test]
    fn gpu_summary_is_safe_when_empty() {
        let hw = HardwareInfo::default();
        assert!(!hw.has_gpu());
        assert_eq!(hw.max_vram_mb(), 0);
        assert_eq!(hw.gpu_summary(), "");
    }
}
