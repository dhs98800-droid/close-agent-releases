//! `close doctor` — report the launcher / app / CLI wiring in one screen.
//!
//! Follows the P1 item in `docs/CLI-LAUNCH-PLAN.md` §7: whether the `close`
//! launcher is installed and on PATH, which app bundle resolution picks, and
//! whether the CLI version matches the bundle metadata. Every finding names a
//! copyable next step.

use anyhow::Result;
use serde_json::json;

use crate::style::{Color, Style, SYM_ERR, SYM_OK, SYM_WARN};

fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from)
}

fn config_dir(home: &std::path::Path) -> std::path::PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return std::path::PathBuf::from(xdg).join("close");
        }
    }
    home.join(".config").join("close")
}

fn tilde(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    if let Some(home) = home {
        if let Ok(rest) = path.strip_prefix(home) {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

fn executable(path: &std::path::Path) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn path_has_dir(dir: &std::path::Path) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|p| {
        if p == dir {
            return true;
        }
        match (std::fs::canonicalize(&p), std::fs::canonicalize(dir)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    })
}

fn read_pointer(config: &std::path::Path) -> Option<std::path::PathBuf> {
    let text = std::fs::read_to_string(config.join("launcher.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let app = v.get("app")?.as_str()?;
    if app.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(app))
    }
}

fn app_version(app: &std::path::Path) -> Option<String> {
    let candidates = [
        app.join("Contents").join("Resources").join("close-cli").join("install.json"),
        app.join("Contents").join("Resources").join("install.json"),
    ];
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        if let Some(version) = v.get("version").and_then(|s| s.as_str()) {
            if !version.trim().is_empty() {
                return Some(version.trim().to_string());
            }
        }
    }
    None
}

pub fn run(json_out: bool) -> Result<()> {
    let cli_version = env!("CARGO_PKG_VERSION").to_string();
    let cli_path = std::env::current_exe().ok();
    let home = home_dir();
    let home_ref = home.as_deref();
    let bin_dir = home_ref.map(|h| h.join(".local").join("bin"));
    let shim_path = bin_dir.as_ref().map(|d| d.join("close"));
    let shim_installed = shim_path.as_deref().is_some_and(executable);
    let on_path = bin_dir.as_deref().is_some_and(path_has_dir);
    let profile_path = home_ref.map(|h| h.join(".zprofile"));
    let profile_block = profile_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|t| {
            t.lines().any(|line| line.trim_end() == close_core::launcher::MARKER_BEGIN)
        });
    let config = home_ref.map(config_dir);
    let pointer = config.as_deref().and_then(read_pointer);
    let pointer_ok = pointer.as_deref().is_some_and(|p| p.is_dir());
    let app = crate::resolve_app_bundle();
    let app_from_pointer = app.as_deref().is_some_and(|a| pointer.as_deref() == Some(a));
    let version = app.as_deref().and_then(app_version);
    let version_match = match version.as_deref() {
        Some(v) => v == cli_version,
        None => false,
    };
    let version_known = version.is_some();

    let mut hints: Vec<String> = Vec::new();
    if app.is_none() {
        hints.push("install Close Agent.app to /Applications, or set CLOSE_APP_PATH=<path to .app>".into());
    }
    if pointer.is_some() && !pointer_ok {
        hints.push("open -a \"Close Agent\" once to refresh ~/.config/close/launcher.json".into());
    }
    if !shim_installed {
        hints.push("open -a \"Close Agent\" once to install ~/.local/bin/close".into());
    }
    if !on_path {
        hints.push("export PATH=\"$HOME/.local/bin:$PATH\" (or open a new terminal)".into());
    }
    if home_ref.is_some() && !profile_block {
        hints.push("open -a \"Close Agent\" once, or add ~/.local/bin to ~/.zprofile".into());
    }
    if version_known && !version_match {
        hints.push("reinstall the app bundle so close and the app report the same version".into());
    }
    if hints.is_empty() {
        hints.push("close --help".into());
    }

    if json_out {
        let payload = json!({
            "ok": app.is_some() && shim_installed && on_path && profile_block && (!version_known || version_match),
            "cli": {
                "version": cli_version,
                "path": cli_path.as_ref().map(|p| p.display().to_string()),
            },
            "app": {
                "path": app.as_ref().map(|p| p.display().to_string()),
                "version": version,
                "version_matches": if version_known { Some(version_match) } else { None },
                "pointer": pointer.as_ref().map(|p| p.display().to_string()),
                "pointer_ok": pointer_ok,
                "resolved_through_pointer": app_from_pointer,
            },
            "launcher": {
                "shim": shim_path.as_ref().map(|p| p.display().to_string()),
                "installed": shim_installed,
                "bin_dir_on_path": on_path,
                "profile": profile_path.as_ref().map(|p| p.display().to_string()),
                "profile_block": profile_block,
            },
            "hints": hints,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    let st = Style::detect();
    println!("{}", st.head("doctor", &format!("close v{cli_version}")));
    let mark = |ok: bool| -> String {
        if ok {
            st.paint(Color::Ok, SYM_OK)
        } else {
            st.paint(Color::Warn, SYM_WARN)
        }
    };
    let cli_loc = cli_path.as_ref().map(|p| tilde(p, home_ref)).unwrap_or_else(|| "?".into());
    println!("{} {}", mark(true), format!("cli       v{cli_version} ({cli_loc})"));
    match &app {
        Some(path) => {
            let loc = tilde(path, home_ref);
            let detail = match &version {
                Some(v) if v == &cli_version => format!("v{v} (matches cli)"),
                Some(v) => format!("v{v} (differs from cli v{cli_version})"),
                None => "version metadata absent".to_string(),
            };
            println!("{} {}", mark(version_known && version_match), format!("app       {loc} · {detail}"));
        }
        None => {
            println!("{} {}", st.paint(Color::Err, SYM_ERR), "app       not found");
        }
    }
    match &pointer {
        Some(path) if pointer_ok => {
            println!("{} {}", mark(app_from_pointer), format!("pointer   {} (valid)", tilde(path, home_ref)));
        }
        Some(path) => {
            println!("{} {}", mark(false), format!("pointer   {} (missing)", tilde(path, home_ref)));
        }
        None => {
            println!("{} {}", st.paint(Color::Dim, "-"), "pointer   no launcher.json yet");
        }
    }
    let shim_loc = shim_path.as_ref().map(|p| tilde(p, home_ref)).unwrap_or_else(|| "~/.local/bin/close".into());
    println!("{} {}", mark(shim_installed), format!("launcher  {shim_loc} {}", if shim_installed { "installed" } else { "missing" }));
    println!("{} {}", mark(on_path), format!("path      ~/.local/bin {}", if on_path { "is on PATH" } else { "is NOT on PATH" }));
    let profile_loc = profile_path.as_ref().map(|p| tilde(p, home_ref)).unwrap_or_else(|| "~/.zprofile".into());
    println!("{} {}", mark(profile_block), format!("profile   {profile_loc} {}", if profile_block { "has the close PATH block" } else { "has no close PATH block" }));
    println!();
    for hint in &hints {
        print!("{}", st.note(&format!("hint: {hint}")));
    }
    Ok(())
}
