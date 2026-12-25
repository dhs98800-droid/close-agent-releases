//! Close-Code local Web GUI (CLI mode) — starts the axum server and opens the
//! default browser. The Tauri desktop shell lives in `close-app`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use close_gui::boot::{open_browser, start_server};

fn main() -> anyhow::Result<()> {
    close_core::tool_surface::set_run_surface(close_core::tool_surface::RunSurface::Gui);
    tracing_subscriber::fmt()
        .with_env_filter(
            // v3.0.7: same as logging.rs — a keychain line that proves a write
            // or a retry worked must survive the default filter.
            std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "warn,close_gui=info,secrets=info".to_string()),
        )
        .init();

    let (port, api_token) = start_server()?;
    // The token is delivered via the URL FRAGMENT (#token=...). Fragments are
    // never sent to the server and are invisible to cross-origin pages, so a
    // malicious local page cannot read it; only the app's own document can.
    let url = format!("http://127.0.0.1:{port}/#token={api_token}");
    println!("Close Agent Web UI running at {url}");
    // Headless test runners can suppress the default-browser side effect while
    // keeping the exact production server and embedded frontend.
    if std::env::var("CLOSE_NO_BROWSER").ok().as_deref() != Some("1") {
        // v1.1.4: a platform with no external opener must not look like it
        // worked. Print the link so the user can finish the job by hand.
        if !open_browser(&url) {
            println!("No URL opener on this platform. Open this link yourself: {url}");
        }
    }

    // Keep the CLI process alive — but NOT blind.
    //
    // v3.0.6 (I-52): the server runs on a background thread and this process used
    // to sleep forever without ever asking whether that thread was still alive. A
    // panicking `axum::serve` (an accept error, a poisoned lock) then left a
    // living process behind a dead port, with runtime.json still advertising it:
    // `close attach` connected to nothing and the page spun forever.
    //
    // The listener lives inside that thread, so "can I still connect to my own
    // port?" is the direct question. Three refusals in a row mean the server is
    // gone; say so and exit non-zero so a supervisor can restart it.
    let mut refusals = 0u32;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let addr = format!("127.0.0.1:{port}");
        match std::net::TcpStream::connect_timeout(
            &addr.parse::<std::net::SocketAddr>().unwrap_or_else(|_| {
                std::net::SocketAddr::from(([127, 0, 0, 1], port))
            }),
            std::time::Duration::from_millis(500),
        ) {
            Ok(_) => refusals = 0,
            Err(_) => {
                refusals += 1;
                if refusals >= 3 {
                    eprintln!(
                        "close-gui: the HTTP server on port {port} is no longer accepting connections; exiting"
                    );
                    tracing::error!(port, "server thread appears to have stopped");
                    std::process::exit(70);
                }
            }
        }
    }
}
