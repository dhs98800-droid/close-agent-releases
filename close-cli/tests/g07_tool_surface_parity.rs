//! v3.1.1 (G07) — the CLI, the TUI and the GUI must expose ONE tool surface.
//!
//! Before this change `close tools` printed the 25 built-ins while the desktop
//! runtime also registered `bg_*`, `recall`, `close_*`, the bridge tools, MCP and
//! WASM plugins. These tests compare the three paths end to end:
//!
//!   * `close_gui::runtime::build_tool_registry` (the GUI's real path)
//!   * `close_cli::shared::build_registry` (what `close ask` / the TUI use)
//!   * the real `close tools` binary output
//!
//! They also pin the specific tools the review named (`bg_*` and `recall`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("close-cli sits in the repo root")
        .to_path_buf()
}

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-g07-surface-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_close(args: &[&str], dir: &Path) -> Output {
    let home = dir.join("home");
    let data = dir.join("data");
    std::fs::create_dir_all(&home).ok();
    std::fs::create_dir_all(&data).ok();
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_HOME", &home)
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

/// Names printed by `close tools`: one `› <name>` block per tool.
fn tool_names_from_output(stdout: &str) -> BTreeSet<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let t = line.trim_start();
            t.strip_prefix("› ")
                .map(|rest| rest.trim().to_string())
        })
        .filter(|n| !n.is_empty())
        .collect()
}

fn names_in(reg: &Arc<parking_lot::RwLock<close_core::tool::ToolRegistry>>) -> BTreeSet<String> {
    reg.read().specs().into_iter().map(|s| s.name).collect()
}

struct EnvGuard {
    home: Option<std::ffi::OsString>,
    data: Option<std::ffi::OsString>,
    home_dir: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(dir: &Path) -> Self {
        let home = dir.join("home");
        let data = dir.join("data");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let g = Self {
            home: std::env::var_os("CLOSE_CODE_HOME"),
            data: std::env::var_os("CLOSE_CODE_DATA_DIR"),
            home_dir: std::env::var_os("HOME"),
        };
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("HOME", &home);
        close_core::config::Config::invalidate_cache();
        g
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.home {
            Some(v) => std::env::set_var("CLOSE_CODE_HOME", v),
            None => std::env::remove_var("CLOSE_CODE_HOME"),
        }
        match &self.data {
            Some(v) => std::env::set_var("CLOSE_CODE_DATA_DIR", v),
            None => std::env::remove_var("CLOSE_CODE_DATA_DIR"),
        }
        match &self.home_dir {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        close_core::config::Config::invalidate_cache();
    }
}

#[test]
fn close_tools_lists_bg_and_recall_not_just_builtins() {
    let dir = unique_dir("bg-recall");
    let out = run_close(&["tools"], &dir);
    assert!(
        out.status.success(),
        "close tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let names = tool_names_from_output(&stdout);
    for wanted in [
        "bg_start",
        "bg_read",
        "bg_append",
        "bg_stop",
        "bg_list",
        "recall",
        "close_plan",
        "close_dispatch",
        "close_status",
        "lsp_bridge",
        "mcp_bridge",
    ] {
        assert!(
            names.contains(wanted),
            "close tools does not list {wanted}; got {} names",
            names.len()
        );
    }
}

#[test]
fn gui_runtime_cli_helper_and_close_tools_agree_on_the_surface() {
    let dir = unique_dir("three-way");
    let _env = EnvGuard::set(&dir);

    // 1. The desktop runtime's real registration path.
    let gui_state = Arc::new(close_gui::state::ServerState::headless(
        close_gui::db::Db::open().expect("temp db"),
    ));
    let gui_reg = close_gui::runtime::build_tool_registry(
        gui_state,
        Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    let gui_names = names_in(&gui_reg);
    drop(gui_reg);

    // 2. The helper `close ask` and the TUI worker use, on the CLI surface.
    // v4.3.0: the CLI hides GUI-only visualization/drawing/panel tools, so the
    // shared registry minus CLI_HIDDEN_TOOLS is the expected CLI surface.
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Cli);
    let cli_state = Arc::new(close_gui::state::ServerState::headless(
        close_gui::db::Db::open().expect("temp db"),
    ));
    let cli_reg = close_cli::shared::build_registry(
        cli_state,
        Arc::new(close_core::provider::ProviderRegistry::new()),
    );
    let cli_names = names_in(&cli_reg);
    drop(cli_reg);
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Gui);

    // 3. What the shipped binary actually prints (its main() declares Cli).
    let out = run_close(&["tools"], &dir);
    assert!(
        out.status.success(),
        "close tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bin_names = tool_names_from_output(&String::from_utf8_lossy(&out.stdout));

    let mut expected_cli = gui_names.clone();
    let mut removed: Vec<String> = Vec::new();
    for hidden in close_core::tool_surface::CLI_HIDDEN_TOOLS {
        // Only names that are actually on the exposed GUI surface can be
        // removed by the CLI gate (show_image / screenshot are already hidden
        // built-ins, so they are absent from both surfaces).
        if expected_cli.remove(*hidden) {
            removed.push((*hidden).to_string());
        }
    }
    assert!(!removed.is_empty(), "at least present/generate_image/workspace_* must be gated");
    let mut reconstructed = expected_cli.clone();
    for name in &removed {
        reconstructed.insert(name.clone());
    }
    assert_eq!(
        gui_names, reconstructed,
        "sanity: GUI surface = CLI surface + hidden GUI-only tools"
    );
    assert_eq!(
        cli_names, expected_cli,
        "the CLI helper must expose the GUI surface minus GUI-only tools"
    );
    assert_eq!(
        bin_names, expected_cli,
        "close tools printed a different tool set than the CLI surface"
    );
    for wanted in ["bg_start", "bg_read", "bg_append", "bg_stop", "bg_list", "recall"] {
        assert!(
            gui_names.contains(wanted) && cli_names.contains(wanted),
            "the shared GUI/CLI surface is missing {wanted}"
        );
    }
    assert!(
        repo_root().join("close-gui/src/tool_surface.rs").exists(),
        "the shared registration module must live in close-gui"
    );
}

#[test]
fn every_front_end_calls_the_shared_registration_and_not_a_private_copy() {
    let root = repo_root();
    let read = |rel: &str| -> String {
        std::fs::read_to_string(root.join(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
    };
    let surface = read("close-gui/src/tool_surface.rs");
    assert!(
        surface.contains("pub fn register_shared_tools") && surface.contains("pub fn build_shared_registry"),
        "close-gui/src/tool_surface.rs must expose the shared registration"
    );
    for name in ["bg_start", "bg_read", "bg_append", "bg_stop", "bg_list", "recall"] {
        assert!(
            surface.contains(&format!("\"{name}\""))
                || (name.starts_with("bg_") && surface.contains("register_job_tools"))
                || (name == "recall" && surface.contains("register_recall_tool")),
            "the shared surface no longer registers {name}"
        );
    }
    let runtime = read("close-gui/src/runtime.rs");
    assert!(
        runtime.contains("crate::tool_surface::build_shared_registry"),
        "the GUI runtime must build tools through the shared surface"
    );
    let cli_shared = read("close-cli/src/shared.rs");
    assert!(
        cli_shared.contains("close_gui::tool_surface::build_shared_registry"),
        "the CLI helper must build tools through the shared surface"
    );
    // v4.1.0 split: close tools / close ask live in close-cli/src/cli/*.rs,
    // so scan the whole CLI source (main.rs + cli/*.rs), not just main.rs.
    let mut main_rs = read("close-cli/src/main.rs");
    let cli_dir = root.join("close-cli/src/cli");
    let mut cli_files: Vec<std::path::PathBuf> = std::fs::read_dir(&cli_dir)
        .expect("close-cli/src/cli")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rs"))
        .collect();
    cli_files.sort();
    for f in cli_files {
        main_rs.push_str(&std::fs::read_to_string(&f).expect("cli module file"));
    }
    assert!(
        main_rs.contains("close_cli::shared::listing_registry") && main_rs.contains("close_cli::shared::build_registry"),
        "close tools / close ask must use the shared surface, not register_builtins alone"
    );
    let tui = read("close-cli/src/tui/mod.rs");
    assert!(
        tui.contains("close_cli::shared::build_registry"),
        "the TUI worker must use the shared surface"
    );
}
