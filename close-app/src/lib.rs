//! Close Agent desktop shell (library entry for Tauri).
//!
//! The frontend is loaded from INTERNAL resources (`WebviewUrl::App`), not an
//! external URL. The axum backend still runs on 127.0.0.1:<port>; its port is
//! exposed via a Tauri command and injected via initialization_script.

use std::sync::atomic::{AtomicU16, Ordering};

use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

/// The port the backend actually bound, published by `run()` after
/// `close_gui::boot::start_server` returns. The server moves off 8787 when
/// that port is busy, so the fallback command must report the real one.
static ACTUAL_API_PORT: AtomicU16 = AtomicU16::new(0);

/// v3.0 R13-C-3: is a turn running right now?
///
/// Asked of the local server the window already talks to, before the process
/// goes away — the point is that the user is TOLD ("a turn is still running")
/// instead of the shell vanishing, or staying alive with no window.
fn turn_running(port: u16, token: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut sock) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = sock.set_read_timeout(Some(std::time::Duration::from_millis(800)));
    let _ = sock.set_write_timeout(Some(std::time::Duration::from_millis(800)));
    let req = format!(
        "GET /api/sessions/running HTTP/1.1\r\nHost: 127.0.0.1\r\nX-API-Token: {token}\r\nConnection: close\r\n\r\n"
    );
    if sock.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = String::new();
    let _ = sock.read_to_string(&mut buf);
    let body = buf.split("\r\n\r\n").nth(1).unwrap_or("");
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(v) => v
            .get("running")
            .and_then(|r| r.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// v3.0 R13-C-3: closing the LAST window ends the process.
///
/// This is the one function both the title-bar X and the QA hook call, so what
/// a test proves is what a user gets. A running turn is named before the window
/// goes away; cancelling brings the window BACK rather than leaving a process
/// with no window (the hour-and-a-half-orphan bug).
fn on_last_window_closed(app: &tauri::AppHandle, port: u16, token: &str) {
    // Ask once: the prompt decision and the log line must agree, and a single
    // close action must not send two HTTP requests to the local server.
    let running = turn_running(port, token);
    if running {
        let choice = rfd::MessageDialog::new()
            .set_title("A task is still running")
            .set_description(
                "Closing the window ends the Close Agent process and interrupts any running task.\n\nQuit anyway?",
            )
            .set_buttons(rfd::MessageButtons::OkCancel)
            .show();
        if choice != rfd::MessageDialogResult::Ok {
            // Cancelling must not leave a windowless process behind.
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
            return;
        }
    }
    let line = format!(
        "[{}] last window closed; exiting (turn_running={})",
        close_gui::now_iso(),
        running
    );
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(close_gui::logging::log_file())
    {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
    eprintln!("{line}");
    app.exit(0);
}

pub fn run() {
    // v1.0.109: this shell installed no `tracing` subscriber, so every warning
    // from boot/server/workspace was discarded and a Finder launch also sends
    // stderr to /dev/null — a silent panel left no evidence on disk. Log to
    // `<data>/logs/close-app.log` before anything else can fail.
    let _log_path = close_gui::logging::init_file_logging();

    // v1.1.10: put `close` on PATH so the terminal can reach the CLI without
    // anyone remembering a path inside the bundle. Idempotent, and the only
    // thing it touches outside the app is one `~/.local/bin/close` script plus
    // a bracketed block in `~/.zprofile` (removable by hand or by uninstall).
    // CLOSE_NO_PATH_INSTALL=1 skips it, which is how a reviewer can prove the
    // rest of the app is unaffected.
    if std::env::var_os("CLOSE_NO_PATH_INSTALL").is_none() {
        let outcome = close_core::launcher::ensure_installed();
        let msg = match &outcome {
            Ok(Some(report)) => format!(
                "close launcher: shim={:?} path_block={:?} at {}",
                report.shim,
                report.path_block,
                report.shim_path.display()
            ),
            Ok(None) => "close launcher: not wired up on this platform yet".to_string(),
            Err(e) => format!("close launcher install failed: {e}"),
        };
        // No tracing subscriber is reachable from this crate, so the file log
        // and stderr are the record. A Finder launch sends stderr to /dev/null,
        // which is exactly why the file line exists.
        {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(close_gui::logging::log_file())
            {
                let _ = writeln!(f, "[{}] {msg}", close_gui::now_iso());
            }
        }
        eprintln!("{msg}");
    }

    // P12 task 5: first-launch offline pip bootstrap for the bundled Python.
    let _ = close_core::ast_scan::bootstrap_bundled_python();

    // Ensure the backend server starts before the window opens. If the server
    // panics inside its thread, we catch it so the app shows an error instead
    // of vanishing.
    let (port, api_token) = match std::panic::catch_unwind(close_gui::boot::start_server) {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            show_fatal("Failed to start the backend server.", &e.to_string());
            std::process::exit(1);
        }
        Err(_) => {
            show_fatal("Backend server crashed during startup.", "");
            std::process::exit(1);
        }
    };

    // Publish the real bound port before the window exists so the
    // `api_port` fallback command can never disagree with the server.
    ACTUAL_API_PORT.store(port, Ordering::SeqCst);

    let init_script = format!(
        "window.__API_PORT__ = {port}; window.__API_BASE__ = 'http://127.0.0.1:{port}'; window.__API_TOKEN__ = '{api_token}'; window.__CLOSE_NATIVE_DND__ = true;"
    );

    let exit_port = port;
    let exit_token = api_token.clone();
    // The setup closure is `move`, so the QA hook needs its own pair.
    let qa_port = port;
    let qa_token = api_token.clone();
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            api_port,
            pick_directory,
            // `build.rs` declares this command and `capabilities/default.json`
            // grants `allow-pick-gguf`, but it was never registered, so the ACL
            // entry pointed at a command that could not be invoked (APP-001).
            pick_gguf,
            open_cli_terminal,
            import_dropped_paths,
        ])
        .setup(move |app| {
            // Expose the native directory picker to the frontend so the settings
            // workspace "Choose…" button works in the desktop shell (previously it
            // silently did nothing — showDirectoryPicker isn't available in WebView2).
            let pick_script = format!(
                r#"window.__pickDirectory = function () {{
                    return window.__TAURI__.core.invoke("pick_directory");
                }};"#
            );
            let cli_script = format!(
                r#"window.__openCliTerminal = function () {{
                    return window.__TAURI__.core.invoke("open_cli_terminal");
                }};"#
            );
            // Built by close_core::platform so the shell and GET /api/platform
            // can never disagree about this platform. It keeps the old
            // behaviour exactly (class 'macos' on macOS only, at init and on DOM
            // ready) and adds html[data-platform], __PLATFORM__ and __CAPS__ so
            // the UI can gate an entry on a capability instead of guessing from
            // the OS name.
            let platform_script = close_core::platform::init_script();

            // Load the UI from the local backend server (same origin as the API).
            // On macOS / WKWebView, fetching `http://127.0.0.1:<port>` from a
            // `tauri://localhost` page is blocked by ATS/mixed-content, which
            // left the GUI stuck on its boot splash. Serving the page over the
            // same loopback HTTP origin (exactly what Tauri's dev mode does)
            // avoids that, and the API token is delivered via the URL fragment.
            let webview_url = match tauri::Url::parse(&format!(
                "http://127.0.0.1:{port}/#token={api_token}"
            )) {
                Ok(u) => WebviewUrl::External(u),
                Err(_) => WebviewUrl::App("index.html".into()),
            };

            let mut builder = WebviewWindowBuilder::new(app, "main", webview_url)
                // The title carries the version this crate was compiled as,
                // never a frozen preview label or a version left behind in a
                // comment from an older release.
                .title(window_title())
                .inner_size(1200.0, 800.0)
                .resizable(true)
                .devtools(false)
                // v4.2.2: Tauri's native drag-drop handler stays ENABLED (its
                // default; never call disable_drag_drop_handler here). On
                // Windows WebView2 this is what receives external file drops
                // while HTML5 dataTransfer is suppressed; app.run forwards the
                // paths to the frontend on every platform.
                // v1.0.133: light-only. The title bar and webview colour scheme
                // follow this, so a dark OS cannot repaint the shell.
                .theme(Some(tauri::Theme::Light))
                .background_color(tauri::utils::config::Color(255, 255, 255, 255))
                .initialization_script(&init_script)
                .initialization_script(&pick_script)
                .initialization_script(&cli_script)
                .initialization_script(&platform_script);

            // macOS: overlay title bar only. The old window vibrancy/transparency
            // let the system's dark material show behind a light UI; the product
            // is light-only now, so the window stays opaque paper.
            #[cfg(target_os = "macos")]
            {
                builder = builder
                    .title_bar_style(tauri::TitleBarStyle::Overlay)
                    .hidden_title(true);
            }
            let _ = builder.build()?;
            // v3.0 R13-C-3 QA hook: fire the SAME exit path as the title-bar X
            // without needing accessibility permission to click it.
            // Off by default; the value is a delay in milliseconds.
            if let Ok(ms) = std::env::var("CLOSE_QA_CLOSE_AFTER_MS") {
                if let Ok(ms) = ms.trim().parse::<u64>() {
                    let handle = app.handle().clone();
                    let token = qa_token.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        on_last_window_closed(&handle, qa_port, &token);
                    });
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Close Agent");

    app.run(move |app_handle, event| match &event {
        tauri::RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::DragDrop(dnd),
            ..
        } => {
            bridge_drag_drop(app_handle, label, dnd);
        }
        tauri::RunEvent::WindowEvent {
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } => {
            // Only the last window ends the process; a second window closes on
            // its own and the app stays up, which is what a multi-window app
            // should do.
            if app_handle.webview_windows().len() > 1 {
                return;
            }
            api.prevent_close();
            on_last_window_closed(app_handle, exit_port, &exit_token);
        }
        _ => {}
    });
}

/// v4.2.2: build the JS call that hands dropped paths to the frontend.
///
/// Paths are serialized with serde_json, so Windows backslashes, quotes and
/// non-ASCII names survive the script boundary as one JSON array.
fn drag_bridge_script(phase: &str, paths: Option<&[std::path::PathBuf]>) -> String {
    let phase_json = serde_json::to_string(phase).unwrap_or_else(|_| "\"drop\"".to_string());
    match paths {
        Some(paths) => {
            let list: Vec<String> = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let paths_json = serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string());
            format!(
                "window.__closeNativeDrag && window.__closeNativeDrag({phase_json}, {paths_json});"
            )
        }
        None => format!(
            "window.__closeNativeDrag && window.__closeNativeDrag({phase_json});"
        ),
    }
}

/// v4.2.2: forward a native Tauri drag-drop event to the main webview.
///
/// One handler for Windows/macOS/Linux: the desktop shell never relies on
/// HTML5 dataTransfer (which WebView2 suppresses while Tauri owns drag-drop),
/// and the frontend imports the paths through the same attachment pipeline.
fn bridge_drag_drop(app: &tauri::AppHandle, label: &str, dnd: &tauri::DragDropEvent) {
    if label != "main" {
        return;
    }
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let script = match dnd {
        tauri::DragDropEvent::Enter { .. } | tauri::DragDropEvent::Over { .. } => {
            drag_bridge_script("over", None)
        }
        tauri::DragDropEvent::Leave => drag_bridge_script("leave", None),
        tauri::DragDropEvent::Drop { paths, .. } => {
            drag_bridge_script("drop", Some(paths.as_slice()))
        }
        _ => return,
    };
    let _ = window.eval(&script);
}

/// Window title for this build, derived from the compiled crate version.
fn window_title() -> String {
    format!("Close Agent · {}", env!("CARGO_PKG_VERSION"))
}

/// Resolve the API port fallback: the port the backend actually bound wins;
/// the environment override and 8787 are only used before/without a server.
fn api_port_value(stored: u16, env_value: Option<&str>) -> u16 {
    if stored != 0 {
        return stored;
    }
    env_value
        .and_then(|p| p.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(8787)
}

/// Tauri command so the frontend can request the backend port dynamically
/// (fallback if the initialization_script injection didn't run).
#[tauri::command]
fn api_port() -> u16 {
    let stored = ACTUAL_API_PORT.load(Ordering::SeqCst);
    let env_value = std::env::var("CLOSE_GUI_PORT").ok();
    api_port_value(stored, env_value.as_deref())
}

/// Native directory picker for the settings "Workspace → Choose…" button. Returns
/// the chosen directory path, or None if the user cancelled.
#[tauri::command]
fn pick_directory() -> Option<String> {
    rfd::FileDialog::new().pick_folder().map(|p| p.to_string_lossy().to_string())
}

/// Native file picker for a local GGUF model. The model pane and the packaged
/// ACL both document this command; it existed in the manifest but had no
/// implementation, so choosing a local model file could only fail (APP-001).
/// Returns the chosen path, or None if the user cancelled.
#[tauri::command]
fn pick_gguf() -> Option<String> {
    rfd::FileDialog::new()
        .add_filter("GGUF model", &["gguf"])
        .pick_file()
        .map(|p| p.to_string_lossy().to_string())
}

/// v4.2.2: import files/folders dropped on the window from their native paths.
/// Shared by Windows, macOS and Linux; folders expand recursively and every
/// failure is returned per item so good files still attach.
#[tauri::command]
fn import_dropped_paths(
    paths: Vec<String>,
    session_id: Option<String>,
) -> Result<close_gui::drop_import::DropImportResult, String> {
    Ok(close_gui::drop_import::import_dropped_paths(
        &paths,
        session_id.as_deref(),
    ))
}

/// P-fix: open the real Close CLI in a separate native terminal window. The
/// user asked for a true CLI experience: clicking "CLI" in the theme picker
/// pops a command-line window beside the GUI, rather than reskinning the GUI.
/// Locates the `close` binary: next to this exe, or in the bundled resource
/// dir, or the dev target dir.
#[tauri::command]
fn open_cli_terminal() -> Result<String, String> {
    // v1.1.4: a platform that cannot host a terminal window says so by code,
    // instead of reporting "could not find the CLI" or, worse, opening nothing
    // and returning Ok.
    if !close_core::platform::PlatformCaps::current().cli_terminal {
        return Err(close_core::platform::Unsupported::new(
            close_core::platform::Capability::CliTerminal,
        )
        .to_string());
    }
    // v1.0.70 (audit B-07): one shared discovery path for the GUI HTTP route and
    // this Tauri command, so the two can never disagree about where the CLI is.
    let resolution = close_core::runtime_locator::close_cli();
    let Some(cli) = resolution.path.clone() else {
        return Err(format!(
            "Could not find the `{}` CLI binary. Build close-cli first, or place it in the \
             install directory. Searched: {}",
            close_core::runtime_locator::exe_name("close"),
            resolution.searched_summary()
        ));
    };
    // Windows: spawn in its OWN new console (CREATE_NEW_CONSOLE) so the TUI gets
    // a real TTY. macOS: open Terminal.app running the binary. Linux: best-effort
    // terminal emulator, else the inherited tty.
    #[cfg(windows)]
    let spawn = {
        let mut cmd = std::process::Command::new(&cli);
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000010); // CREATE_NEW_CONSOLE
        cmd.spawn()
    };
    #[cfg(target_os = "macos")]
    let spawn = std::process::Command::new("open")
        .arg("-a")
        .arg("Terminal")
        .arg(&cli)
        .spawn();
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let spawn = {
        // Terminal emulators disagree on the "run this command" flag: most
        // take -e (including tilix, per tilix(1): "-e --command ... must be
        // the last parameter"); gnome-terminal takes -- (its -e is
        // deprecated). v1.1.4: the old list had only x-terminal-emulator and
        // xterm, so a stock GNOME/KDE box fell through to spawning the CLI
        // with no TTY and the command reported success.
        const TERMINALS: &[(&str, &str)] = &[
            ("x-terminal-emulator", "-e"),
            ("gnome-terminal", "--"),
            ("konsole", "-e"),
            ("xfce4-terminal", "-e"),
            ("tilix", "-e"),
            ("foot", "-e"),
            ("alacritty", "-e"),
            ("kitty", "-e"),
            ("wezterm", "-e"),
            ("xterm", "-e"),
        ];
        let mut r: std::io::Result<std::process::Child> = Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no terminal emulator on PATH",
        ));
        for (prog, flag) in TERMINALS {
            let attempt = std::process::Command::new(prog).arg(*flag).arg(&cli).spawn();
            if attempt.is_ok() {
                r = attempt;
                break;
            }
        }
        // Last resort: inherit our stdio. That only produces a usable TTY when
        // we were launched from a shell; under the GUI there is none, which is
        // why the error below hands the user the exact command to run.
        if r.is_err() {
            r = std::process::Command::new(&cli).spawn();
        }
        r
    };
    match spawn {
        Ok(_) => Ok(format!("Opened Close CLI terminal: {}", cli.display())),
        Err(e) => Err(format!(
            "Failed to launch a CLI terminal ({e}). Run it yourself: {}",
            cli.display()
        )),
    }
}

/// Text shown in the fatal-error dialog and written to crash.log.
fn fatal_dialog_text(msg: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        msg.to_string()
    } else {
        format!("{msg}\n\n{detail}")
    }
}

/// Write a fatal-error marker and show a native dialog so a backend startup
/// failure is visible to the user instead of the app vanishing silently.
/// The dialog is best effort: the crash.log marker is always written first.
fn show_fatal(msg: &str, detail: &str) {
    let dir = close_core::journal::data_root();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("crash.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = writeln!(
            f,
            "[{}] FATAL: {msg} {detail}\n---",
            close_gui::now_iso()
        );
    }
    let text = fatal_dialog_text(msg, detail);
    let _ = rfd::MessageDialog::new()
        .set_title("Close Agent failed to start")
        .set_description(text.as_str())
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

#[cfg(test)]
mod close_window {
    //! v3.0 R14-G: the decision that gates "close the last window".
    //!
    //! `on_last_window_closed` cannot be driven from a test (it takes a Tauri
    //! AppHandle and shows a native rfd dialog), but the thing it ASKS before
    //! deciding — "is a turn running right now?" — is a plain HTTP question, and
    //! that is where the orphan-window bug lived: a wrong answer here either
    //! kills a running turn without a word or leaves a process with no window.
    use super::turn_running;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Answers /api/sessions/running with `body`, on a real socket.
    fn serving(body: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept() else { break };
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            }
        });
        port
    }

    #[test]
    fn a_running_turn_is_seen() {
        let port = serving(r#"{"ok":true,"running":["s1"]}"#);
        assert!(turn_running(port, "t"), "a running turn must gate the exit");
    }

    #[test]
    fn an_idle_server_does_not_gate_the_exit() {
        let port = serving(r#"{"ok":true,"running":[]}"#);
        assert!(!turn_running(port, "t"), "nothing is running, so the exit is silent");
    }

    #[test]
    fn an_unreachable_server_does_not_block_the_exit() {
        // A closed port: the shell must still be able to leave. Refusing to exit
        // because the backend vanished is the orphan-process bug in reverse.
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").expect("bind");
            l.local_addr().expect("addr").port()
        };
        assert!(!turn_running(port, "t"));
    }

    #[test]
    fn a_garbage_answer_does_not_block_the_exit() {
        let port = serving("<html>not json</html>");
        assert!(!turn_running(port, "t"));
    }

    #[test]
    fn window_title_uses_the_compiled_crate_version() {
        assert_eq!(
            super::window_title(),
            format!("Close Agent · {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(!super::window_title().contains("\u{9884}\u{89c8}"));
    }

    #[test]
    fn api_port_prefers_the_actual_bound_port() {
        use super::api_port_value;
        assert_eq!(api_port_value(19345, Some("8787")), 19345);
        assert_eq!(api_port_value(0, Some("9001")), 9001);
        assert_eq!(api_port_value(0, None), 8787);
        assert_eq!(api_port_value(0, Some("not-a-port")), 8787);
    }

    #[test]
    fn fatal_dialog_text_includes_detail_when_present() {
        use super::fatal_dialog_text;
        assert_eq!(fatal_dialog_text("boom", ""), "boom");
        assert_eq!(fatal_dialog_text("boom", "  "), "boom");
        assert_eq!(fatal_dialog_text("boom", "why"), "boom\n\nwhy");
    }

    #[test]
    fn drag_bridge_script_keeps_windows_and_unicode_paths_intact() {
        let paths = vec![
            std::path::PathBuf::from("C:\\Users\\\u{6f8d}\u{9ece}\\a \"quoted\".txt"),
            std::path::PathBuf::from("/tmp/\u{4e2d}\u{6587}/\u{7b14}\u{8bb0}.md"),
        ];
        let js = super::drag_bridge_script("drop", Some(&paths));
        assert!(js.contains("\"drop\""), "phase must be a quoted JS string: {js}");
        let start = js.find(", ").expect("phase separator") + 2;
        let end = js.rfind(");").expect("call terminator");
        let decoded: Vec<String> =
            serde_json::from_str(&js[start..end]).expect("paths must be one valid JSON array");
        assert_eq!(
            decoded,
            vec![
                paths[0].to_string_lossy().to_string(),
                paths[1].to_string_lossy().to_string()
            ],
            "Windows backslashes and Unicode must survive unchanged"
        );
        assert!(super::drag_bridge_script("over", None).contains("\"over\""));
        assert!(super::drag_bridge_script("leave", None).contains("\"leave\""));
    }
}
