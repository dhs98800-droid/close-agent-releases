//! Run-surface tool gating (v4.3.0).
//!
//! Some built-in tools only make sense in the desktop GUI: they draw into a
//! visualization/drawing/panel surface that a terminal session does not have
//! (`present`, `generate_image`, the embedded `workspace_*` panel tools, and
//! the hidden image/screenshot helpers). In CLI runs (TUI, headless `close ask`,
//! `serve`, SDK/ACP) those tools are removed from the model-visible surface:
//! no schema on the wire, no prompt index row, no `tool_help` entry, no search
//! hit. They stay registered and executable so a historical transcript that
//! names one still works.
//!
//! The mode is process-wide and explicit: the CLI entry points declare
//! [`RunSurface::Cli`] before the registry is built; the GUI keeps the default
//! [`RunSurface::Gui`]. A config value (`[tools] cli_gui_tools`) overrides the
//! default in either direction: `"show"` keeps the GUI tools visible, `"hide"`
//! hides them everywhere, `"auto"` (the default) follows the run surface.

use std::sync::atomic::{AtomicU8, Ordering};

/// Which product surface is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunSurface {
    /// Desktop GUI: visualization / drawing / panel tools are visible.
    Gui,
    /// Terminal / headless CLI: GUI-only visualization tools are withheld.
    Cli,
}

/// Config override for the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiToolsOverride {
    /// Follow the run surface (default).
    Auto,
    /// Keep the GUI-only tools visible (explicit opt-in from config).
    Show,
    /// Hide the GUI-only tools everywhere (explicit opt-out from config).
    Hide,
}

/// Tools that only serve the GUI's visualization / drawing / panel surfaces.
///
/// Deliberately narrow: general file, search, shell, git, web, document,
/// terminal, memory and automation tools stay visible in every mode.
pub const CLI_HIDDEN_TOOLS: &[&str] = &[
    // Deliverables panel / inline image rendering.
    "present",
    "generate_image",
    "show_image",
    // Embedded workspace panel (page / files / terminal surface in the GUI).
    "workspace_open",
    "workspace_act",
    "workspace_read",
    // Screen capture helper (hidden built-in; GUI-only surface).
    "screenshot",
];

static SURFACE: AtomicU8 = AtomicU8::new(0); // 0 = Gui, 1 = Cli
static OVERRIDE: AtomicU8 = AtomicU8::new(0); // 0 = Auto, 1 = Show, 2 = Hide

/// Declare which surface this process is running.
pub fn set_run_surface(surface: RunSurface) {
    SURFACE.store(match surface { RunSurface::Gui => 0, RunSurface::Cli => 1 }, Ordering::SeqCst);
}

/// Current run surface (defaults to Gui so library tests see the full surface).
pub fn run_surface() -> RunSurface {
    if SURFACE.load(Ordering::SeqCst) == 1 { RunSurface::Cli } else { RunSurface::Gui }
}

/// Parse config text into an override. Unknown values fall back to Auto — a
/// typo must not silently hide or expose capabilities.
pub fn parse_override(raw: &str) -> GuiToolsOverride {
    match raw.trim().to_ascii_lowercase().as_str() {
        "show" | "on" | "keep" | "visible" | "true" | "1" => GuiToolsOverride::Show,
        "hide" | "off" | "hidden" | "false" | "0" => GuiToolsOverride::Hide,
        _ => GuiToolsOverride::Auto,
    }
}

/// Push the `[tools] cli_gui_tools` value into the process-wide gate.
pub fn set_config_override(raw: &str) {
    let v = match parse_override(raw) {
        GuiToolsOverride::Auto => 0,
        GuiToolsOverride::Show => 1,
        GuiToolsOverride::Hide => 2,
    };
    OVERRIDE.store(v, Ordering::SeqCst);
}

/// Current config override.
pub fn config_override() -> GuiToolsOverride {
    match OVERRIDE.load(Ordering::SeqCst) {
        1 => GuiToolsOverride::Show,
        2 => GuiToolsOverride::Hide,
        _ => GuiToolsOverride::Auto,
    }
}

/// Whether GUI-only tools are visible right now (pure function for tests).
pub fn gui_tools_visible(surface: RunSurface, over: GuiToolsOverride) -> bool {
    match over {
        GuiToolsOverride::Show => true,
        GuiToolsOverride::Hide => false,
        GuiToolsOverride::Auto => surface == RunSurface::Gui,
    }
}

/// Whether `name` must be withheld from the model-visible surface right now.
pub fn hidden_now(name: &str) -> bool {
    CLI_HIDDEN_TOOLS.contains(&name) && !gui_tools_visible(run_surface(), config_override())
}

/// The GUI-only tool names hidden on the current surface (sorted, stable).
pub fn hidden_names_now() -> Vec<&'static str> {
    if gui_tools_visible(run_surface(), config_override()) {
        return Vec::new();
    }
    let mut names: Vec<&'static str> = CLI_HIDDEN_TOOLS.to_vec();
    names.sort_unstable();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_follows_the_surface_and_override_wins() {
        assert!(gui_tools_visible(RunSurface::Gui, GuiToolsOverride::Auto));
        assert!(!gui_tools_visible(RunSurface::Cli, GuiToolsOverride::Auto));
        assert!(gui_tools_visible(RunSurface::Cli, GuiToolsOverride::Show));
        assert!(!gui_tools_visible(RunSurface::Gui, GuiToolsOverride::Hide));
    }

    #[test]
    fn only_gui_visualization_tools_are_listed() {
        for name in ["present", "generate_image", "workspace_open", "workspace_act", "workspace_read"] {
            assert!(CLI_HIDDEN_TOOLS.contains(&name), "{name} must be gated");
        }
        for name in ["read_file", "write_file", "apply_patch", "run_shell", "grep_files", "list_dir", "terminal_open", "ask_user"] {
            assert!(!CLI_HIDDEN_TOOLS.contains(&name), "general tool {name} must stay visible");
        }
    }

    #[test]
    fn config_parse_is_fail_safe() {
        assert_eq!(parse_override("show"), GuiToolsOverride::Show);
        assert_eq!(parse_override(" HIDE "), GuiToolsOverride::Hide);
        assert_eq!(parse_override("auto"), GuiToolsOverride::Auto);
        assert_eq!(parse_override("nonsense"), GuiToolsOverride::Auto);
    }
}
