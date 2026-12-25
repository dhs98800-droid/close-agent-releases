//! v3.0 R14-G: closing the LAST window ends the process — automated.
//!
//! QA was right that R13-3 had no case in the repo: the evidence was a `ps`
//! transcript. The shell already ships the hook this needs
//! (`CLOSE_QA_CLOSE_AFTER_MS`), and it calls the SAME function as the title-bar
//! X (`on_last_window_closed`), so what this proves is what a user gets.
//!
//! It opens a real window, which is why it is `#[ignore]` by default: the
//! default suite must not take over the screen or require a desktop session.
//! That is a documented design tradeoff, not a skipped test: run it explicitly
//! with the wrapper script (or the two commands it runs):
//!
//!     bash scripts/verify-close-window.sh
//!     # equivalent:
//!     cargo build --workspace --bins
//!     cargo test -p close-app --test v3_close_window -- --ignored --nocapture
//!
//! The turn-in-flight half of the same contract ("prompt first, and cancelling
//! brings the window back") is covered where it can be: the decision function
//! `turn_running` is unit-tested in src/lib.rs (running / idle / unreachable /
//! garbage), and the native rfd dialog itself is not scriptable without
//! accessibility permissions — that part stays a manual check and is stated as
//! such in the delivery note.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    let sock = TcpListener::bind("127.0.0.1:0").expect("bind");
    sock.local_addr().expect("addr").port()
}

fn write(path: &Path, body: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::write(path, body).expect("write");
}

/// Every file under `dir`, so the log can be found without assuming its name.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files_under(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn app_answered(port: u16) -> bool {
    let Ok(mut sock) = TcpStream::connect(("127.0.0.1", port)) else { return false };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
    if sock
        .write_all(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 64];
    matches!(sock.read(&mut buf), Ok(n) if n > 0)
}

#[test]
#[ignore = "opens a real window; run with --ignored (see the module docs)"]
fn closing_the_last_window_ends_the_process() {
    let binary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("debug")
        .join("close-app");
    if !binary.exists() {
        panic!(
            "no {} — run `cargo build --workspace --bins` first",
            binary.display()
        );
    }
    let root = std::env::temp_dir().join(format!("close-qa-close-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let data = root.join("data");
    let ws = root.join("ws");
    for dir in [&home, &data, &ws] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    write(
        &home.join("config.toml"),
        &format!(
            "providers = []\n\n[kernel]\nmax_tasks = 2\nmem_limit_mb = 256\n\n[runtime]\n\
             log_level = \"warn\"\ncache_dir = \"{cache}\"\nworkers = 1\n\n[plugins]\n\
             builtin_paths = []\nuser_paths = []\nauto_load = false\n\n[model]\n\
             provider = \"openai\"\nbase_url = \"http://127.0.0.1:9/v1\"\napi_key = \"\"\n\
             model_name = \"never-called\"\nvision_enabled = false\n\
             autonomy_level = \"full\"\ntrust_mode = true\n\n[tools]\nallowed_dirs = [\"{ws}\"]\n",
            cache = data.join("cache").display(),
            ws = ws.display()
        ),
    );
    let port = free_port();
    let mut child = Command::new(&binary)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_WORKSPACE", &ws)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("CLOSE_GUI_PORT", port.to_string())
        .env("CLOSE_API_TOKEN", "close-window-token")
        .env("CLOSE_NO_BROWSER", "1")
        // The hook: the same exit path as the title-bar X, 1.5 s after boot.
        .env("CLOSE_QA_CLOSE_AFTER_MS", "1500")
        .env("RUST_LOG", "warn")
        .current_dir(&ws)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn close-app");

    // 1) it came up (a process that never boots would pass an exit check too).
    let boot_deadline = Instant::now() + Duration::from_secs(45);
    let mut up = false;
    while Instant::now() < boot_deadline {
        if app_answered(port) {
            up = true;
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            panic!("the app exited during boot ({status})");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(up, "the app never answered on {port}");

    // 2) the last window closes, and the PROCESS goes with it.
    let exit_deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if Instant::now() > exit_deadline {
            let _ = child.kill();
            panic!("the process was still alive 60 s after the last window closed");
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(status.success(), "the exit must be clean, got {status}");

    // 3) it left the line that says the path ran, not just that the process died.
    let mut found = false;
    for file in files_under(&data) {
        if let Ok(text) = std::fs::read_to_string(&file) {
            if text.contains("last window closed; exiting") {
                found = true;
                break;
            }
        }
    }
    assert!(
        found,
        "no \"last window closed; exiting\" line under {}: the process died for some other reason",
        data.display()
    );

    // 4) and the port it owned is free again, so a restart can bind it.
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "the HTTP port {port} is still held after the process exited"
    );
    let _ = std::fs::remove_dir_all(&root);
}
