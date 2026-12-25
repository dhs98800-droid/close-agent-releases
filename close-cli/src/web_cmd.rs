//! close web: serve the browser Web UI on the shared desktop backend (v3.2).
//!
//! Same axum backend, embedded frontend, SQLite store and runtime worker as the
//! desktop shell; this module adds the reference web profile flags: --host, --port,
//! --no-open, --public-url, --trusted-host, --tls-cert/--tls-key.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use close_gui::boot::{open_browser, start_server_with, BootOptions};

pub struct WebConfig {
    pub host: String,
    pub port: u16,
    pub no_open: bool,
    pub public_url: Option<String>,
    pub trusted_hosts: Vec<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
}

fn validate_host(raw: &str) -> anyhow::Result<IpAddr> {
    let host = raw.trim();
    if host.is_empty() {
        anyhow::bail!("--host needs a concrete IPv4 or IPv6 literal");
    }
    if host == "*" || host == "0.0.0.0" || host == "::" || host == "[::]" {
        anyhow::bail!("--host rejects wildcard addresses; pass one concrete local IP literal");
    }
    let ip: IpAddr = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse()
        .map_err(|_| {
            anyhow::anyhow!("--host '{host}' must be a concrete IPv4 or IPv6 literal (e.g. 127.0.0.1)")
        })?;
    if ip.is_unspecified() {
        anyhow::bail!("--host rejects unspecified addresses; pass one concrete local IP literal");
    }
    Ok(ip)
}

fn validate_trusted(hosts: &[String]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for raw in hosts {
        let h = raw.trim();
        if h.is_empty() {
            continue;
        }
        if h.contains("://") || h.contains('/') || h.chars().any(|c| c.is_whitespace()) {
            anyhow::bail!("--trusted-host '{raw}' must be a bare host or host:port authority");
        }
        out.push(h.to_string());
    }
    Ok(out)
}

fn validate_public_url(raw: &str) -> anyhow::Result<String> {
    let u = raw.trim();
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        anyhow::bail!("--public-url must start with http:// or https://");
    }
    let after_scheme = u.splitn(2, "://").nth(1).unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        anyhow::bail!("--public-url needs an authority after the scheme");
    }
    if after_scheme.contains('@') {
        anyhow::bail!("--public-url must not carry credentials");
    }
    Ok(u.to_string())
}

pub fn run(cfg: WebConfig) -> anyhow::Result<()> {
    let ip = validate_host(&cfg.host)?;
    let trusted_hosts = validate_trusted(&cfg.trusted_hosts)?;
    let public_url = match &cfg.public_url {
        Some(raw) => Some(validate_public_url(raw)?),
        None => None,
    };
    if cfg.tls_cert.is_some() != cfg.tls_key.is_some() {
        anyhow::bail!("--tls-cert and --tls-key must be supplied together");
    }
    let tls = cfg.tls_cert.is_some();
    let bind_host = ip.to_string();
    let (actual_port, token) = start_server_with(BootOptions {
        host: Some(bind_host.clone()),
        port: Some(cfg.port),
        exact_port: true,
        trusted_hosts,
        public_url: public_url.clone(),
        token: None,
        tls_cert: cfg.tls_cert.clone(),
        tls_key: cfg.tls_key.clone(),
    })?;
    let url_host = match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    let scheme = if tls { "https" } else { "http" };
    let base = public_url.unwrap_or_else(|| format!("{scheme}://{url_host}:{actual_port}"));
    let base = base.trim_end_matches('/').to_string();
    let url = format!("{base}/#token={token}");
    println!("Close Agent Web UI running at {url}");
    println!("Close Agent Web UI health: {base}/healthz");
    use std::io::Write;
    let _ = std::io::stdout().flush();

    if !cfg.no_open && std::env::var("CLOSE_NO_BROWSER").ok().as_deref() != Some("1") {
        if !open_browser(&url) {
            println!("No URL opener on this platform. Open this link yourself: {url}");
        }
    }

    // Keep the process alive, but not blind: if the server thread dies the port
    // stops accepting connections and we exit 70 so a supervisor can restart.
    let mut refusals = 0u32;
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let addr = format!("{url_host}:{actual_port}");
        match std::net::TcpStream::connect_timeout(
            &addr
                .parse::<std::net::SocketAddr>()
                .unwrap_or_else(|_| std::net::SocketAddr::new(ip, actual_port)),
            Duration::from_millis(500),
        ) {
            Ok(_) => refusals = 0,
            Err(_) => {
                refusals += 1;
                if refusals >= 3 {
                    eprintln!(
                        "close web: the HTTP server on port {actual_port} is no longer accepting connections; exiting"
                    );
                    std::process::exit(70);
                }
            }
        }
    }
}
