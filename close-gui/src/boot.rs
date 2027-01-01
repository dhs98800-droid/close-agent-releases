//! Server bootstrapping shared by the CLI (`main.rs`) and the Tauri desktop
//! shell (`close-app`). Starts the axum server on a background thread and
//! returns the bound port so a window shell can load `http://127.0.0.1:<port>`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::broadcast;

use crate::events::AgentEvent;
use crate::runtime::spawn_runtime;
use crate::state::{AgentCommand, ServerState};

/// Start the axum server on a background thread. Returns the actual bound port.
///
/// The server and its runtime worker run on a dedicated thread so the caller
/// (Tauri main thread or a CLI) is free to drive its own event loop.
pub fn start_server() -> anyhow::Result<(u16, String)> {
    start_server_on(default_port())
}

/// v3.2: options for the shared HTTP backend (desktop shell and close web).
#[derive(Clone, Debug, Default)]
pub struct BootOptions {
    /// Bind address (default CLOSE_GUI_HOST / 127.0.0.1).
    pub host: Option<String>,
    /// Listen port (default CLOSE_GUI_PORT / 8787; 0 lets the OS pick).
    pub port: Option<u16>,
    /// Bind exactly this port instead of walking to the next free one.
    pub exact_port: bool,
    /// Extra authorities accepted by the /api Host fence.
    pub trusted_hosts: Vec<String>,
    /// Advertised HTTP(S) root (display only).
    pub public_url: Option<String>,
    /// Fixed API token (else CLOSE_API_TOKEN or a fresh random token).
    pub token: Option<String>,
    /// PEM certificate chain for TLS (requires tls_key).
    pub tls_cert: Option<PathBuf>,
    /// PEM private key for TLS (requires tls_cert).
    pub tls_key: Option<PathBuf>,
}

/// Start the server preferring preferred_port, falling back to the next free
/// port if busy. Returns the actual bound port and the per-process API token.
pub fn start_server_on(preferred_port: u16) -> anyhow::Result<(u16, String)> {
    start_server_with(BootOptions {
        port: Some(preferred_port),
        ..Default::default()
    })
}

/// v3.2: start the shared HTTP backend with explicit web/bind options.
pub fn start_server_with(opts: BootOptions) -> anyhow::Result<(u16, String)> {
    let host = opts.host.clone().unwrap_or_else(default_host);
    let preferred_port = opts.port.unwrap_or_else(default_port);
    if opts.tls_cert.is_some() != opts.tls_key.is_some() {
        anyhow::bail!("--tls-cert and --tls-key must be supplied together");
    }
    let tls_config = match (&opts.tls_cert, &opts.tls_key) {
        (Some(cert), Some(key)) => Some(build_tls_config(cert, key)?),
        _ => None,
    };

    // v3.0 R14-K: the FIRST thing this process does is decide that it will not
    // read the keychain yet. After an ad-hoc re-sign the Keychain ACL no longer
    // matches the binary, and SecKeychainFindGenericPassword parks in a hidden
    // authorization prompt: the window never appeared and no port was bound.
    // Everything below therefore runs with keys unresolved ("reading keychain..."),
    // and the prewarm after the runtime starts fills them in.
    close_core::config::defer_key_resolution();

    // P18 task 1: synthesize the three notification sounds on first launch.
    let _ = close_core::sounds::ensure_sound_files();


    // v3.0 R14-K: the R13-B migration used to run HERE, before the first config
    // read. It writes to the keychain, so on a re-signed build it was the first
    // thing to hang — the startup freeze this release fixes. Migration is now an
    // explicit user action: Settings -> Security -> POST /api/settings/keyring/migrate.

    // P33: first-run setup — write ~/.close-code/config.toml with the default
    // DeepSeek provider if no config exists, so a clean install works out of
    // the box (no manual API-key / model configuration needed).
    if let Err(e) = close_core::config::Config::first_run_setup() {
        tracing::warn!(error = %e, "first-run config setup failed (continuing)");
    }

    // v1.0.96: measure what thinking controls each configured endpoint really
    // accepts (one-token requests, cached a week). Background thread; never
    // delays startup.
    //
    // v3.0.6 (I-44): it is started by the KEYCHAIN PREWARM thread once the key
    // resolution has settled, not here. This call used to fire the probe 2.5 s
    // after process start — while the prewarm still had to bind a port, run
    // first-run setup, prune the journal, migrate the database, start the
    // workspace server and scan for updates. When that took longer, the probe
    // reached the endpoint with an EMPTY api key, got a 401, and `remember()`
    // cached that unauthorised measurement for 1 h (capabilities) / 7 d
    // (reasoning): a wrong answer about a model, persisted.

    // Undo-store hygiene (v1.0.95, audit BUG-01). This used to call the
    // unconditional, global `prune_all_but_latest()`, which kept only the single
    // most-recently-modified directory across ALL conversations and walked the
    // two halves of the store in two independent passes — so a task in another
    // conversation could lose its one-click rollback, and the halves could end
    // up keeping different task ids, which breaks every undo.
    //
    // `prune_startup()` instead reloads the persisted task → conversation map,
    // keeps the newest task of each conversation, and never deletes a half.
    close_core::journal::prune_startup();

    // P-31: honor the configured workspace as the process working directory.
    // Tools (read_file, python_exec, glob_files, …) resolve paths against
    // `std::env::current_dir()`, so chdir here makes the General → Workspace directory
    // setting actually take effect instead of only feeding the GUI file browser.
    let cfg = close_core::config::Config::load_auto();
    if let Some(ws) = cfg.tools.allowed_dirs.first() {
        let ws_str = ws.to_string_lossy().to_string();
        if !ws_str.trim().is_empty() && std::path::Path::new(&ws_str).is_dir() {
            if let Err(e) = std::env::set_current_dir(&ws_str) {
                tracing::warn!(workspace = %ws_str, error = %e, "failed to chdir into configured workspace");
            } else {
                tracing::info!(workspace = %ws_str, "using configured workspace as working directory");
            }
        }
    }

    // Channels: broadcast for events, mpsc for commands.
    // P-fix: 2048 capacity + high drop threshold so dense delta streams (long
    // CJK answers, tool progress) don't get dropped when a subscriber is slow.
    let (event_tx, _) = broadcast::channel::<AgentEvent>(2048);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    // H1: per-process random API token. Generated here so the Tauri shell can
    // inject it into the WebView (window.__API_TOKEN__) alongside the port.
    // v1.0.96: allow a fixed token for headless runs and scripted verification.
    // The webview always gets the real value, so this changes nothing for the
    // desktop app — it just makes the HTTP surface testable.
    let api_token = opts
        .token
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            std::env::var("CLOSE_API_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or_else(crate::state::generate_api_token);
    let state = Arc::new(ServerState::new_with_token(event_tx, command_tx, api_token.clone())?);
    {
        let mut guard = state.web_guard.write();
        guard.trusted_hosts = opts.trusted_hosts.clone();
        guard.public_url = opts.public_url.clone();
        guard.tls = tls_config.is_some();
    }

    // v3.2: boot the global service tree (provider/tools/sandbox/storage/
    // approval + MCP/inventory plugins), then start the cross-platform config
    // watcher. A successful hot reload asks the runtime worker to rebuild the
    // provider registry from the freshly composed configuration.
    {
        let rt = close_core::services::ensure_global();
        close_plugins::services::ensure_services(rt);
        let reload_tx = state.command_tx.clone();
        close_core::profile::global_hmr().add_listener(move |ev| {
            if ev.ok {
                let _ = reload_tx.send(AgentCommand::ReloadProviders);
            }
        });
        close_core::profile::start_global_hmr();
    }

    // v1.0.107: the embedded workspace needs two things before any tool runs:
    // a content origin (separate port + token, so a generated page can never
    // reach the app's API) and the tool bridge that forwards
    // workspace_open/act/read to the window. Both are install-only; a failure
    // degrades the browser view and leaves chat untouched.
    let ws_port = crate::workspace::start_content_server(state.clone());
    if ws_port == 0 {
        tracing::warn!("embedded workspace content origin unavailable; browser view disabled");
    }
    crate::workspace::install_bridge(state.clone());

    // Spawn the runtime worker (dedicated thread + own tokio runtime).
    spawn_runtime(state.clone(), command_rx);
    // v3.1.2: restart recovery + the background due-scan worker for durable
    // scheduled tasks (delivers into sessions via the runtime command channel).
    crate::automation::startup_recover();
    crate::automation::spawn_schedule_worker(state.clone());

    // v3.0 R9-H3-4: the tool concurrency ceiling, configured ONCE from
    // [tools]. First call wins, so a later profile switch cannot move the
    // ceiling under a running turn.
    {
        let limits = close_core::tool_gate::GateLimits::new(
            cfg.tools.tool_concurrency,
            cfg.tools.tool_queue_limit,
            std::time::Duration::from_secs(cfg.tools.tool_queue_wait_secs),
        );
        if close_core::tool_gate::configure_global(limits) {
            tracing::info!(
                limit = cfg.tools.tool_concurrency,
                queue = cfg.tools.tool_queue_limit,
                wait_secs = cfg.tools.tool_queue_wait_secs,
                "tool concurrency ceiling configured"
            );
        }
    }

    // v3.0 R10-B: the per-CALL tool timeout. The turn wall clock is read
    // between steps, so one long command needs its own ceiling; this is the
    // number every command tool resolves through.
    {
        let limits = close_core::tool_timeout::Limits {
            default_secs: cfg.tools.default_tool_timeout_secs,
            ceiling_secs: cfg.tools.max_tool_timeout_secs,
        };
        if close_core::tool_timeout::configure_global(limits) {
            tracing::info!(
                default_secs = cfg.tools.default_tool_timeout_secs,
                ceiling_secs = cfg.tools.max_tool_timeout_secs,
                "per-tool timeout configured"
            );
        }
    }

    // v3.0 R9-H3-2: the data directory budget. Own thread, AFTER the logger
    // and the database exist (it counts the log, and must never touch the
    // database), and before a user can start a turn that fills the disk.
    {
        let state = state.clone();
        std::thread::spawn(move || {
            // v3.0.6 (I-47): the report is a BROADCAST, and at this moment
            // nobody is listening — the SSE client attaches when the window
            // opens. The module promise is that a cleanup is never silent; a
            // sentence shouted into an empty room does not keep it. Wait for the
            // first subscriber (bounded, so a headless run still sweeps).
            let started = std::time::Instant::now();
            while state.event_tx.receiver_count() == 0
                && started.elapsed() < std::time::Duration::from_secs(30)
            {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            crate::quota::sweep_and_report(&state);
        });
    }

    // v1.3.5: self-update housekeeping, then the scheduler (first check 10 s
    // after launch, then every [update] check_hours). Both are best-effort:
    // a broken update path must never stop the app from starting.
    {
        let paths = close_core::update::UpdatePaths::global();
        match close_core::update::write_boot_marker(close_core::CORE_VERSION) {
            Ok(p) => tracing::info!(marker = %p.display(), "boot marker written"),
            Err(e) => tracing::warn!(error = %e, "could not write the boot marker"),
        }
        let blocked = close_core::update::startup_scan(&paths, close_core::CORE_VERSION);
        for rec in blocked {
            tracing::warn!(
                version = %rec.version,
                failures = rec.count,
                reason = %rec.reason,
                "this version is blocked from auto-install after repeated failures"
            );
        }
        state.update.start_scheduler();
    }

    // v1.0.91: raise the descriptor ceiling before any thread or socket.
    close_core::util::raise_fd_limit();

    // Build the axum router.
    let app = crate::server::router(state.clone());

    // Bind BEFORE spawning the server thread so close web can report a real
    // bind error (and the actual port, including port 0) synchronously.
    let std_listener = bind_listener(&host, preferred_port, opts.exact_port)?;
    let actual = std_listener
        .local_addr()
        .map_err(|e| anyhow::anyhow!("bound listener has no local address: {e}"))?
        .port();
    let bind_host = host.clone();
    // Spawn the server on its own thread with its own tokio runtime.
    std::thread::spawn(move || {
        // v1.0.81: four worker threads keep blocking disk I/O in handlers from
        // freezing the SSE stream and static asset serving.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build();
        let rt = match rt {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(error = %e, "failed to build server runtime");
                return;
            }
        };
        let _ = rt.block_on(async move {
            if std_listener.set_nonblocking(true).is_err() {
                tracing::error!("could not put listener into nonblocking mode");
                return;
            }
            let listener = match tokio::net::TcpListener::from_std(std_listener) {
                Ok(l) => l,
                Err(e) => {
                    tracing::error!(error = %e, "could not adopt the bound listener");
                    return;
                }
            };
            tracing::info!("server started on {bind_host}:{actual}");
            if let Some(cfg) = tls_config {
                let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(cfg));
                let tls_listener = TlsListener { inner: listener, acceptor };
                let _ = axum::serve(tls_listener, app).await;
            } else {
                let _ = axum::serve(listener, app).await;
            }
        });
    });
    // v3.0 R14-K: read the keychain AFTER the server is listening and the window
    // can be shown. Bounded to 2 s per entry by secrets::bounded; a timeout
    // leaves the state Unavailable instead of blocking the process. On success
    // the provider registry is rebuilt so the first request already has the key.
    {
        let commands = state.command_tx.clone();
        std::thread::Builder::new()
            .name("keychain-prewarm".into())
            .spawn(move || {
                let report = close_core::config::prewarm_key_refs();
                if report.resolved > 0 {
                    let _ = commands.send(AgentCommand::ReloadProviders);
                }
                tracing::info!(
                    state = report.state.as_str(),
                    references = report.references,
                    resolved = report.resolved,
                    failures = report.failures.len(),
                    "keychain prewarm settled"
                );
                // v3.0.6 (I-44): NOW the endpoint may be measured. The keys are
                // resolved (or provably unavailable), so a 401 here is a real
                // answer about the credential instead of a race with startup.
                probe_endpoint_capabilities();
            })
            .ok();
    }

    // v1.3.0: publish this runtime so the CLI can ATTACH to it instead of
    // opening the same SQLite file behind the app's back. the reference implementation solves this
    // with a unix-socket daemon; a small handshake file is the same idea with
    // no new process model: port + token + pid, readable only by this user.
    write_runtime_handle(actual, &api_token);
    // v1.3.5: the update helper waits for `<data>/update/boot-ok-<version>`.
    // It is written above, once the server is serving — "the files moved" is
    // not health, and a build that cannot serve must be rolled back.
    Ok((actual, api_token))
}

/// <data root>/runtime.json — how close attach finds the running app.
fn runtime_handle_path() -> std::path::PathBuf {
    close_core::paths::data_root().join("runtime.json")
}

/// Write `bytes` to `path` with owner-only permissions, atomically.
///
/// The permissions are set AT CREATION (0600) on unix, so no window exists in
/// which the file is readable by another user. On Windows the ACL of the data
/// directory is the protection; the file is created with the normal user
/// profile ACL, which is why this branch is a plain write.
fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        use std::io::Write;
        file.write_all(bytes)?;
        file.flush()?;
    }
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The rename keeps 0600 on unix, so this is a verification, not a fix —
        // and if it ever fails, say so: a token file anyone can read is a fact
        // the operator must know.
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                tracing::error!(
                    path = %path.display(),
                    mode = format!("{mode:o}"),
                    "runtime.json is readable by other users; the API token is exposed"
                );
            }
        }
    }
    Ok(())
}

fn write_runtime_handle(port: u16, token: &str) {
    let path = runtime_handle_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::json!({
        "port": port,
        "token": token,
        "pid": std::process::id(),
        "version": close_core::CORE_VERSION,
        "started_at": crate::now_iso(),
    });
    match serde_json::to_string_pretty(&body) {
        Ok(s) => {
            // v3.0.6 (I-50): `fs::write` creates the file with 0666 & ~umask —
            // usually 0644 — so between the create and the chmod another local
            // user could read the API token. And a failed chmod was silent, which
            // made the exposure permanent while main.rs treats "the token never
            // leaks" as a security premise. Write into a 0600 file and rename it
            // into place: the token is never readable by anyone else, and a
            // renamed file carries the permissions it was created with.
            if let Err(e) = write_private_file(&path, s.as_bytes()) {
                tracing::warn!(error = %e, "could not publish runtime.json; the CLI cannot attach");
            }
        }
        Err(e) => tracing::warn!(error = %e, "could not serialize runtime handle"),
    }
}

/// Bind a listener, falling back to the next free port unless exact is set.
fn bind_listener(host: &str, preferred: u16, exact: bool) -> anyhow::Result<std::net::TcpListener> {
    let attempts = if exact || preferred == 0 { 1 } else { 20 };
    let mut last_err: Option<std::io::Error> = None;
    for i in 0..attempts {
        let port = preferred.saturating_add(i);
        match std::net::TcpListener::bind((host, port)) {
            Ok(l) => return Ok(l),
            Err(e) => {
                tracing::warn!(port, error = %e, "port busy, trying next");
                last_err = Some(e);
            }
        }
    }
    anyhow::bail!(
        "could not bind {host}:{preferred}{}: {}",
        if exact { "" } else { " (tried 20 ports)" },
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )
}

/// axum Listener that terminates TLS with tokio-rustls.
struct TlsListener {
    inner: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => match self.acceptor.accept(stream).await {
                    Ok(tls) => return (tls, addr),
                    Err(e) => {
                        tracing::debug!(error = %e, "TLS handshake failed");
                        continue;
                    }
                },
                Err(e) => {
                    tracing::debug!(error = %e, "accept failed");
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// Decode every PEM block with the given label from a file's text.
fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    use base64::Engine;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(&begin) {
        let after = &rest[start + begin.len()..];
        let Some(finish) = after.find(&end) else { break };
        let body: String = after[..finish]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(body) {
            out.push(bytes);
        }
        rest = &after[finish + end.len()..];
    }
    out
}

fn build_tls_config(cert: &Path, key: &Path) -> anyhow::Result<tokio_rustls::rustls::ServerConfig> {
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer};
    let cert_text = std::fs::read_to_string(cert)
        .map_err(|e| anyhow::anyhow!("--tls-cert {}: {e}", cert.display()))?;
    let key_text = std::fs::read_to_string(key)
        .map_err(|e| anyhow::anyhow!("--tls-key {}: {e}", key.display()))?;
    let certs: Vec<CertificateDer<'static>> = pem_blocks(&cert_text, "CERTIFICATE")
        .into_iter()
        .map(CertificateDer::from)
        .collect();
    if certs.is_empty() {
        anyhow::bail!("--tls-cert {} contains no CERTIFICATE block", cert.display());
    }
    let key_der: PrivateKeyDer<'static> = if let Some(der) = pem_blocks(&key_text, "PRIVATE KEY").into_iter().next() {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der))
    } else if let Some(der) = pem_blocks(&key_text, "RSA PRIVATE KEY").into_iter().next() {
        PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der))
    } else if let Some(der) = pem_blocks(&key_text, "EC PRIVATE KEY").into_iter().next() {
        PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(der))
    } else {
        anyhow::bail!("--tls-key {} contains no supported private key block (PKCS8/RSA/EC)", key.display());
    };
    let mut cfg = tokio_rustls::rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key_der)
        .map_err(|e| anyhow::anyhow!("invalid TLS certificate/key pair: {e}"))?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

fn default_port() -> u16 {
    std::env::var("CLOSE_GUI_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8787)
}

fn default_host() -> String {
    std::env::var("CLOSE_GUI_HOST").unwrap_or_else(|_| "127.0.0.1".to_string())
}

/// v1.0.96 — ask every configured endpoint what thinking controls it accepts.
///
/// Runs on a plain thread after the window is up, so it can never delay
/// startup. Results are cached for a week per (host, model), so a relaunch
/// costs nothing. This is what makes a model released after this build still
/// get a correct intensity dropdown: the app measures the endpoint instead of
/// relying on a hard-coded table.
pub fn probe_endpoint_capabilities() {
    std::thread::spawn(|| {
        // Let the UI settle first; probing is not urgent.
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let cfg = close_core::config::Config::load_auto();
        let mut seen: Vec<String> = Vec::new();
        for p in cfg.profiles.iter() {
            if p.base_url.trim().is_empty() || p.model.trim().is_empty() {
                continue;
            }
            let key = format!(
                "{}|{}",
                p.base_url.trim().to_lowercase(),
                p.model.trim().to_lowercase()
            );
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            // v3.0.6 (I-51): the core's probe_async does not consult its own
            // cache (the comment above claimed a relaunch costs nothing, and
            // every launch paid for a full probe of every endpoint). Skip what
            // has been measured within the week it is cached for; the second
            // call is what actually probes.
            if close_core::probe::cached(&p.base_url, &p.model, 7 * 24 * 3600).is_none() {
                close_core::probe::probe_async(
                    p.base_url.clone(),
                    p.api_key.clone(),
                    p.model.clone(),
                );
            } else {
                tracing::debug!(model = %p.model, "endpoint strengths already measured; not probing again");
            }
            // v3.0.6: and what this endpoint can actually DO - tool calling,
            // parallel calls, streaming, and the window it really advertises.
            // probe_async skips an endpoint that is already measured, so a
            // relaunch costs nothing and a config change is the only re-probe.
            //
            // v3.1.1 (F-G3-05): a local endpoint (127.0.0.1 / localhost /
            // Ollama) is NOT background-probed at startup: the strength probe
            // already skips them (probe::skip_for), and the capability probe's
            // POSTs used to land in the endpoint's request stream as if the
            // app had sent an extra user turn (d08_probe measured them). An
            // explicit model switch/edit still calls probe_async itself.
            if !close_core::probe::skip_for(&p.base_url) {
                close_core::capability::probe_async(
                    p.base_url.clone(),
                    p.api_key.clone(),
                    p.model.clone(),
                );
            }
        }
        if let Some(m) = &cfg.model {
            if !m.base_url.trim().is_empty() && !m.model_name.trim().is_empty() {
                close_core::probe::probe_async(
                    m.base_url.clone(),
                    m.api_key.clone(),
                    m.model_name.clone(),
                );
                // v3.0.6: the legacy [model] endpoint gets the same measurement.
                // v3.1.1 (F-G3-05): not for a local endpoint — see the profile
                // branch above; explicit switch/edit probes still run.
                if !close_core::probe::skip_for(&m.base_url) {
                    close_core::capability::probe_async(
                        m.base_url.clone(),
                        m.api_key.clone(),
                        m.model_name.clone(),
                    );
                }
            }
        }
    });
}

/// v1.0.120: the app no longer ships or starts a local engine, so there is no
/// engine status to cache or restart. Local models are user-run servers reached
/// over their OpenAI-compatible endpoint; `close_core::endpoint` probes them.

/// Quick TCP reachability probe (does not wait for a full HTTP round trip).
#[allow(dead_code)]
fn port_open(host: &str, port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let Ok(addr) = format!("{host}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(800)).is_ok()
}

/// Open the given URL in the default browser.
///
/// Returns whether this platform HAS an external opener. That check is
/// synchronous and cheap; the launch itself stays on a detached thread so a
/// hanging browser can never block startup, which is also why a spawn failure
/// there is logged rather than returned.
///
/// v1.1.4: the return value exists so a caller can show the link instead of
/// leaving the user with "I started it and nothing happened". Ignoring it is a
/// silent no-op — the exact defect this changed for.
/// Only used by the CLI mode; Tauri loads the page in its WebView instead.
pub fn open_browser(url: &str) -> bool {
    if !close_core::platform::PlatformCaps::current().external_open {
        tracing::warn!(
            url = %url,
            code = close_core::platform::UNSUPPORTED_CODE,
            "this platform has no URL opener; the caller must show the link"
        );
        return false;
    }
    let url = url.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        #[cfg(windows)]
        let spawned = {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "start", "", &url]);
            close_core::util::hide_console(&mut c);
            c.spawn().is_ok()
        };
        #[cfg(target_os = "macos")]
        let spawned = std::process::Command::new("open").arg(&url).spawn().is_ok();
        #[cfg(all(not(windows), not(target_os = "macos")))]
        let spawned = std::process::Command::new("xdg-open").arg(&url).spawn().is_ok();
        if !spawned {
            tracing::warn!(
                url = %url,
                "could not launch a URL opener; the link must be shown to the user"
            );
        }
    });
    true
}
