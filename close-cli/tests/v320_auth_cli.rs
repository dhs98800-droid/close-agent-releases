//! v3.2 close auth: generic credential store command (auth set / auth status),
//! using the explicit file-backed credential store (isolated; never touches the
//! real OS keychain or ~/.close-code). No account-login surface exists.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("close-auth-v320-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn clean(cmd: &mut Command) {
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY",
        "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY", "CLOSE_CODE_KEYRING",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("NO_COLOR", "1");
}

struct Ctx {
    home: PathBuf,
    data: PathBuf,
    cwd: PathBuf,
    keyring: PathBuf,
}

impl Ctx {
    fn new(tag: &str) -> Self {
        Self {
            home: unique_dir(&format!("{tag}-home")),
            data: unique_dir(&format!("{tag}-data")),
            cwd: unique_dir(&format!("{tag}-cwd")),
            keyring: unique_dir(&format!("{tag}-keyring")),
        }
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        clean(&mut cmd);
        cmd.args(args)
            .current_dir(&self.cwd)
            .env("CLOSE_CODE_HOME", &self.home)
            .env("CLOSE_CODE_DATA_DIR", &self.data)
            .env("CLOSE_CODE_KEYRING", format!("file:{}", self.keyring.display()));
        cmd
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("run close")
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

#[test]
fn auth_set_stores_a_keyring_reference_and_provider_resolves_it() {
    let ctx = Ctx::new("set");
    let api_secret = "sk-api-key-from-file-store-77";
    let value_file = ctx.cwd.join("key.txt");
    std::fs::write(&value_file, api_secret).unwrap();
    let store = ctx.run(&["auth", "set", "model-key", "--value-file", value_file.to_str().unwrap()]);
    assert!(store.status.success(), "stdout={} stderr={}", stdout(&store), stderr(&store));
    let combined = format!("{}{}", stdout(&store), stderr(&store));
    assert!(combined.contains("keyring:model-key"), "{combined}");
    assert!(!combined.contains(api_secret), "secret leaked: {combined}");

    // A config that references keyring:model-key must resolve it in a NEW process
    // (the file store persists) and send it to the loopback provider as a Bearer key.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(1) {
            let Ok(mut s) = stream else { continue };
            s.set_read_timeout(Some(std::time::Duration::from_secs(15))).ok();
            let mut acc: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                acc.extend_from_slice(&tmp[..n]);
                if let Some(pos) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&acc[..pos]).to_string();
                    let clen = head.lines()
                        .find_map(|l| {
                            let l = l.to_ascii_lowercase();
                            l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if acc.len() >= pos + 4 + clen {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&acc).to_string());
            let payload = serde_json::json!({
                "id": "c", "object": "chat.completion", "created": 1, "model": "stub",
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": "secret ok\n[DONE]"}, "finish_reason": "stop"}]
            })
            .to_string();
            let chunk = format!("data: {payload}\n\n");
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(format!("{:x}\r\n{}\r\n", chunk.len(), chunk).as_bytes());
            let done = "data: [DONE]\n\n";
            let _ = s.write_all(format!("{:x}\r\n{}\r\n0\r\n\r\n", done.len(), done).as_bytes());
        }
    });
    let cache = unique_dir("auth-cache");
    let cfg = format!(
        r#"providers = []
[model]
provider = "custom"
base_url = "http://127.0.0.1:{port}/v1"
api_key_ref = "keyring:model-key"
model_name = "stub"
[kernel]
max_tasks = 10
mem_limit_mb = 64
[runtime]
log_level = "warn"
cache_dir = "{}"
workers = 2
[plugins]
builtin_paths = []
user_paths = []
auto_load = false
[tools]
intercept = "off"
judge_enabled = false
"#,
        cache.display()
    );
    std::fs::write(ctx.home.join("config.toml"), cfg).unwrap();
    let ask = ctx.run(&["ask", "--steps", "1", "use stored key"]);
    assert!(ask.status.success(), "stdout={} stderr={}", stdout(&ask), stderr(&ask));
    let req = rx.recv_timeout(Duration::from_secs(5)).expect("provider request");
    assert!(
        req.to_ascii_lowercase().contains(&format!("authorization: bearer {}", api_secret.to_ascii_lowercase())),
        "resolved keyring key must reach the provider: {req}"
    );
}

#[test]
fn auth_set_reads_stdin_and_refuses_empty_input() {
    let ctx = Ctx::new("stdin");
    let mut cmd = ctx.cmd(&["auth", "set", "stdin-key", "--value-stdin"]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"sk-stdin-secret\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert!(stdout(&out).contains("keyring:stdin-key"), "{}", stdout(&out));
    assert!(!stdout(&out).contains("sk-stdin-secret"));

    let empty = ctx.cmd(&["auth", "set", "empty-key", "--value-stdin"]).output().unwrap();
    assert!(!empty.status.success());
    assert!(stderr(&empty).contains("no value"), "stderr={}", stderr(&empty));
}

#[test]
fn status_reports_store_and_environment_presence_without_values() {
    let ctx = Ctx::new("env");
    let secret = "sk-env-secret-value-123";
    let mut cmd = ctx.cmd(&["auth", "status", "--json"]);
    cmd.env("OPENAI_API_KEY", secret);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(!text.contains(secret), "status leaked an env secret: {text}");
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["store_kind"], "file");
    assert_eq!(doc["environment"]["OPENAI_API_KEY"], true);
    assert_eq!(doc["environment"]["ANTHROPIC_API_KEY"], false);
    assert_eq!(doc["environment"]["CLOSE_GATEWAY_KEY"], false);
    assert!(doc.get("account").is_none(), "status must not model an account login");
}

#[test]
fn account_login_subcommand_is_removed() {
    let ctx = Ctx::new("nologin");
    let out = ctx.run(&["auth", "login"]);
    assert!(!out.status.success(), "auth login must not exist");
    let err = format!("{}{}", stdout(&out), stderr(&out));
    assert!(
        err.contains("unrecognized subcommand") || err.contains("unexpected argument"),
        "expected clap to reject auth login: {err}"
    );
    let help = ctx.run(&["auth", "--help"]);
    let text = format!("{}{}", stdout(&help), stderr(&help));
    assert!(text.contains("status") && text.contains("set"), "{text}");
    assert!(!text.contains("login") && !text.contains("logout"), "{text}");
}
