//! Platform capability registry — ONE place that answers "can this platform
//! do X?" for every caller that used to answer it with a bare cfg.
//!
//! Why this exists (v1.1.4): a cfg(target_os = "macos") without a
//! not(macos) branch is only half a port. The other half is either a real
//! implementation or an *observable* degradation. Silence is the one outcome
//! that is not allowed: a user on a platform that cannot open a URL, launch a
//! terminal or enumerate a GPU must see that in the UI, and a tool must return
//! a machine-readable unsupported_platform instead of a generic "it did not
//! work".
//!
//! Two hard rules:
//!
//! 1. caps_for(os) is a PURE function. cfg appears exactly once, in
//!    [Os::current]. That is what makes the four-target matrix testable on
//!    one host, with no cross-compilation.
//! 2. A capability that is false always carries an i18n_key and a
//!    non-empty reason. report() is the only producer of those, so the
//!    UI cannot render a dead entry with no explanation.
//!
//! What this module deliberately does NOT do: it does not claim that a native
//! title bar is a degraded macOS overlay. Windows and Linux use the system
//! frame, which is the platform's correct behaviour — that is reported as
//! WindowChrome::Native, not as a missing feature.

use serde::{Deserialize, Serialize};

/// The stable error code every unsupported capability reports.
pub const UNSUPPORTED_CODE: &str = "unsupported_platform";

/// The platform families this product reasons about explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Macos,
    Windows,
    Linux,
    /// HarmonyOS NEXT. Its Rust triple is aarch64-unknown-linux-ohos, i.e.
    /// target_os = "linux" with target_env = "ohos". No Tauri backend exists
    /// for it, so the desktop shell itself is out of scope; the capabilities
    /// below describe the runtime, not the shell.
    HarmonyOsNext,
    /// Any other unix (BSD, illumos, ...): best effort, never silently claimed.
    Other,
}

impl Os {
    /// Every target the capability matrix is pinned for.
    pub const ALL: [Os; 5] = [Os::Macos, Os::Windows, Os::Linux, Os::HarmonyOsNext, Os::Other];

    /// The ONLY cfg in this module.
    pub const fn current() -> Os {
        #[cfg(target_os = "macos")]
        {
            Os::Macos
        }
        #[cfg(target_os = "windows")]
        {
            Os::Windows
        }
        // HarmonyOS NEXT is a LINUX-OS target with env = "ohos"; Rust's triple
        // is aarch64-unknown-linux-ohos and rustc rejects target_os = "ohos"
        // (it lists "ohos" as a target_env value). Writing target_os = "ohos"
        // would not fail loudly — it would just never match, so the platform
        // would be classified as Linux and claim every capability. This arm is
        // therefore checked BEFORE the plain-Linux one and excludes nothing.
        #[cfg(all(target_os = "linux", target_env = "ohos"))]
        {
            Os::HarmonyOsNext
        }
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            Os::Linux
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            Os::Other
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Os::Macos => "macos",
            Os::Windows => "windows",
            Os::Linux => "linux",
            Os::HarmonyOsNext => "ohos",
            Os::Other => "other",
        }
    }

    pub const fn is_macos(self) -> bool {
        matches!(self, Os::Macos)
    }
}

impl std::fmt::Display for Os {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How the window frame is obtained.
///
/// Overlay is macOS-only (the traffic lights float over our own top bar).
/// Native means the OS draws the frame and handles dragging — this is correct
/// behaviour, not a degraded overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowChrome {
    Overlay,
    Native,
    /// No window system reachable at all (no shell on this target).
    None,
}

/// Which probe produced the GPU inventory. Named for the *method*, so it stays
/// true when the method runs and finds nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuProbe {
    /// Windows display-adapter registry key.
    Registry,
    /// macOS system_profiler SPDisplaysDataType.
    SystemProfiler,
    /// nvidia-smi — the only GPU source on Linux, so non-NVIDIA cards are
    /// invisible there.
    NvidiaSmi,
    Unavailable,
}

impl Default for GpuProbe {
    fn default() -> Self {
        GpuProbe::Unavailable
    }
}

/// How far the process may reach into the filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileScope {
    /// Ordinary desktop paths; the path policy still refuses OS/credential trees.
    Full,
    /// App sandbox only; arbitrary paths need an explicit user grant.
    Sandboxed,
}

/// A capability a caller may need and a platform may lack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Hand a URL to the OS/browser.
    ExternalOpen,
    /// Open the close CLI in a native terminal window.
    CliTerminal,
    /// Launch a Chromium-family browser and drive it over CDP.
    EmbeddedBrowser,
    /// Produce a GPU inventory (name + dedicated VRAM).
    GpuInventory,
}

impl Capability {
    pub const ALL: [Capability; 4] = [
        Capability::ExternalOpen,
        Capability::CliTerminal,
        Capability::EmbeddedBrowser,
        Capability::GpuInventory,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Capability::ExternalOpen => "external_open",
            Capability::CliTerminal => "cli_terminal",
            Capability::EmbeddedBrowser => "embedded_browser",
            Capability::GpuInventory => "gpu_inventory",
        }
    }

    /// The i18n key the UI must render next to a disabled entry.
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Capability::ExternalOpen => "platform.externalOpen.unavailable",
            Capability::CliTerminal => "platform.cliTerminal.unavailable",
            Capability::EmbeddedBrowser => "platform.embeddedBrowser.unavailable",
            Capability::GpuInventory => "platform.gpuInventory.nvidiaOnly",
        }
    }
}

/// The full runtime contract for one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformCaps {
    pub os: Os,
    pub window_chrome: WindowChrome,
    pub gpu_probe: GpuProbe,
    pub file_scope: FileScope,
    pub external_open: bool,
    pub cli_terminal: bool,
    pub embedded_browser: bool,
}

impl PlatformCaps {
    /// The capability contract for os. Pure: no env, no fs, no probe.
    pub fn caps_for(os: Os) -> PlatformCaps {
        match os {
            Os::Macos => PlatformCaps {
                os,
                window_chrome: WindowChrome::Overlay,
                gpu_probe: GpuProbe::SystemProfiler,
                file_scope: FileScope::Full,
                external_open: true,
                cli_terminal: true,
                embedded_browser: true,
            },
            Os::Windows => PlatformCaps {
                os,
                window_chrome: WindowChrome::Native,
                gpu_probe: GpuProbe::Registry,
                file_scope: FileScope::Full,
                external_open: true,
                cli_terminal: true,
                embedded_browser: true,
            },
            Os::Linux => PlatformCaps {
                os,
                window_chrome: WindowChrome::Native,
                gpu_probe: GpuProbe::NvidiaSmi,
                file_scope: FileScope::Full,
                external_open: true,
                cli_terminal: true,
                embedded_browser: true,
            },
            Os::HarmonyOsNext => PlatformCaps {
                os,
                window_chrome: WindowChrome::None,
                gpu_probe: GpuProbe::Unavailable,
                file_scope: FileScope::Sandboxed,
                external_open: false,
                cli_terminal: false,
                embedded_browser: false,
            },
            // v3.0.6 (P2): an unknown target used to claim EVERY capability. The
            // report's own contract is "never claim what was not verified", and a
            // capability advertised to the UI that then fails at the call site is
            // worse than one that is absent: the caller plans around a promise
            // nobody checked. Unknown means "we did not verify it here".
            Os::Other => PlatformCaps {
                os,
                // "Let the OS draw the frame" is not a capability claim: it is
                // the do-nothing default, and it is what the unknown-platform
                // contract test pins.
                window_chrome: WindowChrome::Native,
                // Everything below IS a claim that a capability exists, and none
                // of them can be verified on an unknown target -- advertising
                // one makes the caller plan around a promise nobody checked.
                gpu_probe: GpuProbe::Unavailable,
                file_scope: FileScope::Sandboxed,
                external_open: false,
                cli_terminal: false,
                embedded_browser: false,
            },
        }
    }

    /// The contract for the platform this binary was built for.
    pub fn current() -> PlatformCaps {
        PlatformCaps::caps_for(Os::current())
    }

    /// Whether cap can be used here.
    pub fn available(&self, cap: Capability) -> bool {
        match cap {
            Capability::ExternalOpen => self.external_open,
            Capability::CliTerminal => self.cli_terminal,
            Capability::EmbeddedBrowser => self.embedded_browser,
            Capability::GpuInventory => self.gpu_probe != GpuProbe::Unavailable,
        }
    }

    /// Why cap is absent or partial. Never empty for an unavailable
    /// capability, and for the partial GPU case it explains the gap even though
    /// the capability is technically available.
    pub fn reason(&self, cap: Capability) -> &'static str {
        match (cap, self.os) {
            (Capability::GpuInventory, Os::Linux) => {
                "only NVIDIA GPUs are reported here (nvidia-smi); AMD/Intel VRAM is unknown"
            }
            (Capability::GpuInventory, Os::Other) => {
                // v3.0.6 (P2): the report contract is "empty only when fully
                // available", so an unknown platform must say something here too.
                "not verified on this platform: no capability probe exists for it"
            }
            (Capability::ExternalOpen, Os::Other) => {
                "not verified on this platform: no opener probe exists for it"
            }
            (Capability::CliTerminal, Os::Other) => {
                "not verified on this platform: no terminal probe exists for it"
            }
            (Capability::EmbeddedBrowser, Os::Other) => {
                "not verified on this platform: no browser probe exists for it"
            }
            (Capability::ExternalOpen, Os::HarmonyOsNext) => {
                "no URL opener: open/xdg-open/start do not exist in the sandbox"
            }
            (Capability::CliTerminal, Os::HarmonyOsNext) => {
                "no terminal emulator and no inherited TTY inside the app sandbox"
            }
            (Capability::EmbeddedBrowser, Os::HarmonyOsNext) => {
                "no Chromium-family browser is installed or launchable"
            }
            (Capability::GpuInventory, Os::HarmonyOsNext) => {
                "no system_profiler, registry or nvidia-smi to read"
            }
            _ => "",
        }
    }
}

/// One capability as the UI receives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapReport {
    pub id: &'static str,
    pub available: bool,
    /// Always set to a stable key; the UI resolves it to localized text.
    pub i18n_key: &'static str,
    /// Empty only when the capability is fully available.
    pub reason: &'static str,
}

impl PlatformCaps {
    /// Every capability with its availability, i18n key and reason, in a fixed
    /// order. GET /api/platform serves exactly this list.
    pub fn report(&self) -> Vec<CapReport> {
        Capability::ALL
            .iter()
            .map(|cap| CapReport {
                id: cap.id(),
                available: self.available(*cap),
                i18n_key: cap.i18n_key(),
                reason: self.reason(*cap),
            })
            .collect()
    }
}

/// The uniform error for "this platform cannot do that".
///
/// Its Display starts with [UNSUPPORTED_CODE] so a log line or a tool result is
/// greppable, and it names the capability and the platform. Raise it instead of
/// returning a bare Err("failed") or — worse — a silent no-op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    pub capability: Capability,
    pub os: Os,
    pub i18n_key: &'static str,
    pub hint: &'static str,
}

impl Unsupported {
    /// Build from the current platform's contract.
    pub fn new(capability: Capability) -> Unsupported {
        let caps = PlatformCaps::current();
        Unsupported {
            capability,
            os: caps.os,
            i18n_key: capability.i18n_key(),
            hint: caps.reason(capability),
        }
    }
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} is not available on {} - {}. The UI should show {}. ",
            UNSUPPORTED_CODE,
            self.capability.id(),
            self.os,
            self.hint,
            self.i18n_key
        )
    }
}

impl std::error::Error for Unsupported {}

/// The initialization script injected into the webview.
///
/// __IS_MACOS__ is kept as a compatibility alias: the existing stylesheet and
/// frontend read it, and html.macos must keep meaning exactly what it meant
/// before. __PLATFORM__, __CAPS__ and html[data-platform] are additive, so the
/// UI can gate an entry on the capability list instead of on a platform guess.
pub fn init_script() -> String {
    let caps = PlatformCaps::current();
    let os = caps.os.as_str();
    let is_macos = if caps.os.is_macos() { "true" } else { "false" };
    let json = serde_json::to_string(&caps).unwrap_or_else(|_| "{}".to_string());
    // macOS alone gets the class: it is the traffic-light clearance contract.
    let class = if caps.os.is_macos() {
        "d.classList.add('macos');"
    } else {
        ""
    };

    let mut s = String::with_capacity(512);
    s.push_str("window.__IS_MACOS__ = ");
    s.push_str(is_macos);
    s.push_str(";window.__PLATFORM__ = '");
    s.push_str(os);
    s.push_str("';window.__CAPS__ = ");
    s.push_str(&json);
    s.push_str(";(function(){var a=function(){var d=document.documentElement;if(!d){return;}");
    s.push_str("d.setAttribute('data-platform','");
    s.push_str(os);
    s.push_str("');");
    s.push_str(class);
    s.push_str("};if(document.documentElement){a();}");
    s.push_str("document.addEventListener('DOMContentLoaded',a);})();");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> Vec<PlatformCaps> {
        Os::ALL.iter().map(|o| PlatformCaps::caps_for(*o)).collect()
    }

    /// v3.0.6 (P2): an unknown OS used to claim every capability, and its
    /// reason was empty -- a promise nobody verified, with no explanation.
    #[test]
    fn an_unknown_platform_claims_nothing_and_says_why() {
        let c = PlatformCaps::caps_for(Os::Other);
        for cap in Capability::ALL {
            assert!(
                !c.available(cap),
                "{} must not be claimed on an unknown platform",
                cap.id()
            );
            assert!(
                !c.reason(cap).is_empty(),
                "{} is unavailable and must say why",
                cap.id()
            );
        }
    }

    #[test]
    fn every_platform_declares_every_capability() {
        for c in caps() {
            let report = c.report();
            assert_eq!(
                report.len(),
                Capability::ALL.len(),
                "{} must report every capability",
                c.os
            );
            for (i, cap) in Capability::ALL.iter().enumerate() {
                assert_eq!(report[i].id, cap.id(), "report order must be fixed");
                assert_eq!(report[i].available, c.available(*cap));
            }
        }
    }

    #[test]
    fn overlay_chrome_is_macos_only() {
        for c in caps() {
            if c.window_chrome == WindowChrome::Overlay {
                assert_eq!(c.os, Os::Macos, "overlay is a macOS traffic-light contract");
            }
        }
        assert_eq!(
            PlatformCaps::caps_for(Os::Macos).window_chrome,
            WindowChrome::Overlay
        );
    }

    #[test]
    fn windows_and_linux_use_the_native_frame_not_a_degraded_overlay() {
        // A system frame is the correct behaviour on these platforms. Pinning it
        // stops a later "parity" edit from replacing it with a fake overlay.
        for os in [Os::Windows, Os::Linux, Os::Other] {
            assert_eq!(
                PlatformCaps::caps_for(os).window_chrome,
                WindowChrome::Native,
                "{os} must keep the OS-drawn frame"
            );
        }
    }

    #[test]
    fn harmony_os_next_has_no_shell_capabilities() {
        let c = PlatformCaps::caps_for(Os::HarmonyOsNext);
        assert!(!c.external_open);
        assert!(!c.cli_terminal);
        assert!(!c.embedded_browser);
        assert_eq!(c.gpu_probe, GpuProbe::Unavailable);
        assert_eq!(c.window_chrome, WindowChrome::None);
        assert_eq!(c.file_scope, FileScope::Sandboxed);
        for cap in Capability::ALL {
            assert!(!c.available(cap), "{} must be unavailable on ohos", cap.id());
        }
    }

    #[test]
    fn desktop_targets_keep_every_capability() {
        for os in [Os::Macos, Os::Windows, Os::Linux] {
            let c = PlatformCaps::caps_for(os);
            for cap in Capability::ALL {
                assert!(c.available(cap), "{} must be available on {os}", cap.id());
            }
        }
    }

    #[test]
    fn an_unavailable_capability_always_explains_itself() {
        // The no-silent-no-op gate: a disabled entry with no key or no reason is
        // exactly the bug this module exists to prevent.
        for c in caps() {
            for r in c.report() {
                if !r.available {
                    assert!(!r.i18n_key.is_empty(), "{} on {} has no i18n key", r.id, c.os);
                    assert!(
                        !r.reason.is_empty(),
                        "{} on {} is unavailable with no reason",
                        r.id,
                        c.os
                    );
                }
            }
            // A partial probe (Linux/Other GPU) is available but must still warn.
            if c.available(Capability::GpuInventory) && c.gpu_probe == GpuProbe::NvidiaSmi {
                assert!(!c.reason(Capability::GpuInventory).is_empty());
            }
        }
    }

    #[test]
    fn unsupported_error_is_greppable_and_specific() {
        let e = Unsupported::new(Capability::EmbeddedBrowser);
        let msg = e.to_string();
        assert!(msg.starts_with(UNSUPPORTED_CODE), "got: {msg}");
        assert!(msg.contains("embedded_browser"));
        assert!(msg.contains(e.os.as_str()));
        assert_eq!(e.i18n_key, Capability::EmbeddedBrowser.i18n_key());
        // It is a real error, so ? works through anyhow and boxed errors.
        let boxed: Box<dyn std::error::Error> = Box::new(e);
        assert!(boxed.to_string().contains(UNSUPPORTED_CODE));
    }

    #[test]
    fn caps_serialize_roundtrip() {
        for c in caps() {
            let json = serde_json::to_string(&c).unwrap();
            let back: PlatformCaps = serde_json::from_str(&json).unwrap();
            assert_eq!(c, back);
        }
    }

    #[test]
    fn init_script_sets_the_platform_attribute_on_every_target() {
        let s = init_script();
        assert!(s.contains("data-platform"));
        assert!(s.contains("window.__IS_MACOS__"));
        // The compatibility alias must keep its exact old meaning.
        assert_eq!(
            s.contains("__IS_MACOS__ = true"),
            Os::current().is_macos(),
            "the macos alias must mirror the build target"
        );
        assert_eq!(
            s.contains("classList.add('macos')"),
            Os::current().is_macos(),
            "html.macos must only exist on macOS"
        );
        assert!(s.contains(&format!("'{}'", Os::current().as_str())));
    }
}
