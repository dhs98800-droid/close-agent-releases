//! v4.3.0 — GUI-only visualization tools are hidden from the CLI surface.
//!
//! The shared registry keeps them registered (historical transcripts still
//! execute), but in a CLI run they must not appear in the wire specs, the
//! system-prompt tool index, `tool_help`'s index/search, or the hidden corpus.
//! General file/shell/terminal tools stay visible. The config override wins:
//! `[tools] cli_gui_tools = "show"` keeps them visible in the CLI, `"hide"`
//! hides them in the GUI too, `"auto"` follows the surface.

use close_core::tool::ToolRegistry;
use close_core::tool_docs;
use close_core::tool_surface::{
    set_config_override, set_run_surface, RunSurface, CLI_HIDDEN_TOOLS,
};

const GUI_ONLY: &[&str] = &[
    "present",
    "generate_image",
    "workspace_open",
    "workspace_act",
    "workspace_read",
];
const GENERAL: &[&str] = &[
    "read_file",
    "write_file",
    "apply_patch",
    "run_shell",
    "grep_files",
    "list_dir",
    "find_symbol",
    "ask_user",
    "todo_write",
    "terminal_open",
    "web_search",
];

fn registry() -> ToolRegistry {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    tool_docs::set_from_registry(&reg);
    reg
}

fn spec_names(reg: &ToolRegistry) -> Vec<String> {
    reg.specs().into_iter().map(|s| s.name).collect()
}

#[test]
fn cli_surface_hides_gui_visualization_tools_but_keeps_general_tools() {
    set_run_surface(RunSurface::Gui);
    set_config_override("auto");
    let reg = registry();
    let gui_names = spec_names(&reg);
    for name in GUI_ONLY {
        assert!(gui_names.contains(&name.to_string()), "GUI surface keeps {name}");
        assert!(CLI_HIDDEN_TOOLS.contains(name), "gate list names {name}");
    }

    set_run_surface(RunSurface::Cli);
    let reg = registry();
    let cli_names = spec_names(&reg);
    for name in GUI_ONLY {
        assert!(
            !cli_names.contains(&name.to_string()),
            "CLI surface must hide {name}: {cli_names:?}"
        );
    }
    for name in GENERAL {
        assert!(
            cli_names.contains(&name.to_string()),
            "CLI surface must keep general tool {name}"
        );
    }
    // Prompt-facing surfaces derive from the same exposed specs.
    let docs = tool_docs::current().expect("docs rendered");
    let index = tool_docs::tool_index_or_default();
    let help = tool_docs::help_index();
    for name in GUI_ONLY {
        let needle = format!("`{name}`");
        assert!(!index.contains(&needle), "prompt index still lists {name}");
        assert!(!help.contains(&needle), "tool_help index still lists {name}");
        assert!(
            !docs.specs.iter().any(|s| s.name == *name),
            "docs specs still carry {name}"
        );
        assert!(
            !docs.hidden.iter().any(|s| s.name == *name),
            "withheld GUI tool {name} must not be advertised in the hidden corpus"
        );
    }
    // The tool stays registered and executable by name (historical transcript).
    assert!(reg.specs_all().iter().any(|s| s.name == "present"));

    // Config override: show wins in the CLI.
    set_config_override("show");
    let reg = registry();
    let shown = spec_names(&reg);
    for name in GUI_ONLY {
        assert!(shown.contains(&name.to_string()), "override=show must expose {name} in CLI");
    }
    assert!(tool_docs::tool_index_or_default().contains("`present`"));

    // Config override: hide wins in the GUI.
    set_run_surface(RunSurface::Gui);
    set_config_override("hide");
    let reg = registry();
    let hidden_gui = spec_names(&reg);
    for name in GUI_ONLY {
        assert!(!hidden_gui.contains(&name.to_string()), "override=hide must hide {name} in GUI");
    }
    assert!(!tool_docs::tool_index_or_default().contains("`present`"));

    // Unknown override falls back to auto; GUI shows again.
    set_config_override("nonsense");
    let reg = registry();
    let restored = spec_names(&reg);
    for name in GUI_ONLY {
        assert!(restored.contains(&name.to_string()), "auto+GUI must show {name}");
    }
    set_config_override("auto");
}
