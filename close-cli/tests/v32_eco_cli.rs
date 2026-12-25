//! v3.2 ecosystem CLI end-to-end: mcp add/list/probe/tool toggles/remove,
//! plugin market source/search/install/update/disable, office convert/render/
//! recalculate, hooks list, webhook + IM list/send, and the subagent catalog.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_close")
}

fn temp_root(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("close-v32-cli-{tag}-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Env {
    home: PathBuf,
    data: PathBuf,
    plugin_dir: PathBuf,
    user_home: PathBuf,
}

impl Env {
    fn new(root: &Path) -> Self {
        let env = Self {
            home: root.join("home"),
            data: root.join("data"),
            plugin_dir: root.join("manifest-plugins"),
            user_home: root.join("userhome"),
        };
        for d in [&env.home, &env.data, &env.plugin_dir, &env.user_home] {
            std::fs::create_dir_all(d).unwrap();
        }
        env
    }
    fn run(&self, args: &[&str]) -> Output {
        self.run_in(args, None)
    }
    fn run_in(&self, args: &[&str], cwd: Option<&Path>) -> Output {
        let mut cmd = Command::new(bin());
        cmd.args(args);
        cmd.env("CLOSE_CODE_HOME", &self.home)
            .env("CLOSE_PLUGIN_DIR", &self.plugin_dir)
            .env("CLOSE_CODE_DATA_DIR", &self.data)
            .env("HOME", &self.user_home)
            .env_remove("CLOSE_GITHUB_WEBHOOK_SECRET");
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.output().expect("spawn close")
    }
    fn write_config(&self, name: &str, body: &str) {
        std::fs::write(self.home.join(name), body).unwrap();
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}
fn assert_ok(o: &Output, what: &str) {
    assert!(o.status.success(), "{what} failed: status={:?}\nstdout={}\nstderr={}", o.status, stdout(o), stderr(o));
}

fn write_file(path: &Path, body: &str) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn manifest_pkg(root: &Path, dir: &str, id: &str, version: &str) -> PathBuf {
    let pkg = root.join(dir).join(id);
    write_file(
        &pkg.join("plugin.toml"),
        &format!(
            "id = \"{id}\"\nname = \"Hello Plugin\"\nversion = \"{version}\"\ndescription = \"demo\"\nskills = [\"skills\"]\n"
        ),
    );
    write_file(&pkg.join("skills").join("hello").join("SKILL.md"), "---\nname: hello\ndescription: demo\n---\n\nUse hello.\n");
    pkg
}

fn capture_server(tag: &str) -> (String, Arc<Mutex<Vec<String>>>) {
    let tag = tag.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut s) = stream else { break };
            s.set_read_timeout(Some(std::time::Duration::from_millis(400))).ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            loop {
                match s.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                            }
                        }
                        if let Some(pos) = header_end {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                                .unwrap_or(0);
                            if buf.len() >= pos + len {
                                break;
                            }
                        }
                    }
                }
            }
            seen_clone.lock().unwrap().push(String::from_utf8_lossy(&buf).to_string());
            let body = format!("{{\"ok\":true,\"tag\":\"{tag}\"}}");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
        }
    });
    (format!("http://{}", addr), seen)
}

#[test]
fn cli_ecosystem_end_to_end() {
    let root = temp_root("main");
    let env = Env::new(&root);

    // ---------------- MCP add/list/probe/toggle/disable/remove ----------------
    let add = env.run(&[
        "mcp",
        "add",
        "mock",
        "--command",
        bin(),
        "--arg",
        "mcp",
        "--arg",
        "serve",
        "--arg",
        "--stdio",
        "--env",
        "CLOSE_MCP_SERVER_INSTRUCTIONS=CLI mock instructions",
        "--timeout-ms",
        "8000",
    ]);
    assert_ok(&add, "mcp add");
    let cfg_text = std::fs::read_to_string(env.home.join("mcp.json")).expect("mcp.json written");
    assert!(cfg_text.contains("\"mock\"") && cfg_text.contains("serve"), "{cfg_text}");
    let list = env.run(&["mcp", "list", "--json"]);
    assert_ok(&list, "mcp list --json");
    let views: Value = serde_json::from_str(&stdout(&list)).expect("json views");
    let server = &views[0];
    assert_eq!(server["name"], "mock");
    assert_eq!(server["phase"], "connected", "{server}");
    assert!(server["tools"].as_array().unwrap().len() > 5, "{server}");
    // v4.0.0 (P2-5): close mcp serve no longer advertises or answers fake
    // resources (the old CLOSE_MCP_MOCK_RESOURCES production branch is gone).
    assert_eq!(server["resources"], 0, "{server}");
    assert_eq!(server["has_instructions"], true, "{server}");
    assert!(stdout(&list).to_lowercase().contains("mock"));
    assert!(!cfg_text.contains("CLOSE_MCP_MOCK_RESOURCES"), "{cfg_text}");

    let probe = env.run(&["mcp", "probe", "mock", "--json"]);
    assert_ok(&probe, "mcp probe");
    let pv: Value = serde_json::from_str(&stdout(&probe)).unwrap();
    assert_eq!(pv["ok"], true);
    assert_eq!(pv["resources"], 0);

    let tool_list = env.run(&["mcp", "tool", "list", "mock", "--json"]);
    assert_ok(&tool_list, "mcp tool list");
    let tools: Value = serde_json::from_str(&stdout(&tool_list)).unwrap();
    assert!(tools.as_array().unwrap().iter().any(|t| t["name"] == "read_file"));
    let disable_tool = env.run(&["mcp", "tool", "disable", "mock", "read_file"]);
    assert_ok(&disable_tool, "mcp tool disable");
    let cfg_after = std::fs::read_to_string(env.home.join("mcp.json")).unwrap();
    assert!(cfg_after.contains("disabled_tools"), "{cfg_after}");
    assert!(cfg_after.contains("read_file"), "{cfg_after}");
    let views2: Value = serde_json::from_str(&stdout(&env.run(&["mcp", "list", "--json"]))).unwrap();
    let read_file = views2[0]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "read_file").unwrap();
    assert_eq!(read_file["enabled"], false);

    let res = env.run(&["mcp", "resources", "mock", "--json"]);
    assert_ok(&res, "mcp resources");
    let rv: Value = serde_json::from_str(&stdout(&res)).unwrap();
    assert_eq!(rv["resources"].as_array().unwrap().len(), 0, "no fake resources in production");

    assert_ok(&env.run(&["mcp", "disable", "mock"]), "mcp disable");
    let off: Value = serde_json::from_str(&stdout(&env.run(&["mcp", "list", "--json"]))).unwrap();
    assert_eq!(off[0]["phase"], "disabled");
    assert_ok(&env.run(&["mcp", "enable", "mock"]), "mcp enable");
    assert_ok(&env.run(&["mcp", "remove", "mock"]), "mcp remove");
    let rm: Value = serde_json::from_str(&stdout(&env.run(&["mcp", "list", "--json"]))).unwrap();
    assert_eq!(rm.as_array().unwrap().len(), 0);
    assert!(!env.run(&["mcp", "remove", "mock"]).status.success(), "removing a missing server fails");

    // ---------------- Plugin market ------------------------------------------
    let market_root = root.join("market");
    manifest_pkg(&market_root, "v1", "hello-plugin", "1.0.0");
    manifest_pkg(&market_root, "v2", "hello-plugin", "1.1.0");
    let index_v1 = market_root.join("index.json");
    write_file(
        &index_v1,
        &serde_json::to_string_pretty(&json!({
            "format": 1,
            "title": {"en": "CLI Market"},
            "metadata": {"categories": {"demo": {"title": "Demo"}}},
            "plugins": [{
                "name": "hello-plugin",
                "title": "Hello Plugin",
                "description": "demo plugin",
                "metadata": {"category": "demo", "keywords": ["hello"]},
                "versions": [{"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "v1/hello-plugin"}}]
            }]
        }))
        .unwrap(),
    );
    assert_ok(&env.run(&["plugin", "source", "--add", index_v1.to_str().unwrap()]), "plugin source add");
    let src_list = env.run(&["plugin", "source"]);
    assert_ok(&src_list, "plugin source list");
    assert!(stdout(&src_list).contains("index.json"));

    let search = env.run(&["plugin", "search", "hello", "--index", index_v1.to_str().unwrap(), "--json"]);
    assert_ok(&search, "plugin search");
    let sv: Value = serde_json::from_str(&stdout(&search)).unwrap();
    assert_eq!(sv["total"], 1, "{sv}");
    assert_eq!(sv["entries"][0]["name"], "hello-plugin");
    assert_eq!(sv["entries"][0]["default_version"], "1.0.0");

    let detail = env.run(&["plugin", "detail", "hello-plugin", "--index", index_v1.to_str().unwrap(), "--json"]);
    assert_ok(&detail, "plugin detail");
    let dv: Value = serde_json::from_str(&stdout(&detail)).unwrap();
    assert_eq!(dv["versions"][0]["version"], "1.0.0");

    let install = env.run(&["plugin", "install", "hello-plugin@1.0.0", "--index", index_v1.to_str().unwrap()]);
    assert_ok(&install, "plugin install market");
    assert!(stdout(&install).contains("installed hello-plugin 1.0.0"), "{}", stdout(&install));
    let list_json: Value = serde_json::from_str(&stdout(&env.run(&["plugin", "list-json"]))).unwrap();
    assert_eq!(list_json[0]["id"], "hello-plugin");
    assert_eq!(list_json[0]["version"], "1.0.0");
    assert_eq!(list_json[0]["kind"], "manifest");
    assert!(env.plugin_dir.join("hello-plugin").join("plugin.toml").is_file());

    write_file(
        &index_v1,
        &serde_json::to_string_pretty(&json!({
            "format": 1,
            "title": {"en": "CLI Market"},
            "metadata": {"categories": {"demo": {"title": "Demo"}}},
            "plugins": [{
                "name": "hello-plugin",
                "title": "Hello Plugin",
                "description": "demo plugin",
                "metadata": {"category": "demo", "keywords": ["hello"]},
                "versions": [
                    {"version": "1.0.0", "kind": "manifest", "source": {"type": "local", "path": "v1/hello-plugin"}},
                    {"version": "1.1.0", "kind": "manifest", "source": {"type": "local", "path": "v2/hello-plugin"}},
                    {"version": "2.0.0", "kind": "manifest", "source": {"type": "local", "path": "v2/hello-plugin"}, "engines": {"close": ">=9.0.0"}}
                ]
            }]
        }))
        .unwrap(),
    );
    let update = env.run(&["plugin", "update", "--index", index_v1.to_str().unwrap()]);
    assert_ok(&update, "plugin update");
    assert!(stdout(&update).contains("upgraded hello-plugin -> 1.1.0"), "{}", stdout(&update));
    let list_json: Value = serde_json::from_str(&stdout(&env.run(&["plugin", "list-json"]))).unwrap();
    assert_eq!(list_json[0]["version"], "1.1.0");
    assert_ok(&env.run(&["plugin", "disable", "hello-plugin"]), "plugin disable");
    let disabled: Value = serde_json::from_str(&stdout(&env.run(&["plugin", "list-json"]))).unwrap();
    assert_eq!(disabled[0]["enabled"], false);
    assert_ok(&env.run(&["plugin", "enable", "hello-plugin"]), "plugin enable");
    assert_ok(&env.run(&["plugin", "remove", "hello-plugin"]), "plugin remove manifest");
    let after_remove: Value = serde_json::from_str(&stdout(&env.run(&["plugin", "list-json"]))).unwrap();
    assert!(after_remove.as_array().unwrap().is_empty());
    assert!(!env.plugin_dir.join("hello-plugin").exists());

    // ---------------- Office ---------------------------------------------------
    let csv = root.join("data.csv");
    write_file(&csv, "name,qty\napple,2\nbanana,5\n");
    let xlsx = root.join("data.xlsx");
    let conv = env.run(&["office", "convert", csv.to_str().unwrap(), "--format", "xlsx", "--output", xlsx.to_str().unwrap()]);
    assert_ok(&conv, "office convert");
    assert!(xlsx.is_file());
    let render = env.run(&["office", "render", xlsx.to_str().unwrap(), "--sheet", "Sheet1", "--json"]);
    assert_ok(&render, "office render");
    let render_v: Value = serde_json::from_str(&stdout(&render)).unwrap();
    assert_eq!(render_v["renderer"], "close-preview");
    assert!(render_v["pages"][0]["text"].as_str().unwrap().contains("banana,5"));
    let ods = root.join("data.ods");
    let recalc = env.run(&["office", "recalculate", xlsx.to_str().unwrap(), "--format", "ods", "--output", ods.to_str().unwrap()]);
    assert_ok(&recalc, "office recalculate");
    assert!(ods.is_file());
    let back_csv = root.join("back.csv");
    let back = env.run(&["office", "convert", ods.to_str().unwrap(), "--format", "csv", "--output", back_csv.to_str().unwrap()]);
    assert_ok(&back, "office convert csv back");
    let text = std::fs::read_to_string(&back_csv).unwrap();
    assert!(text.contains("banana,5"), "{text}");
    // Invalid arguments fail with a non-zero exit.
    let bad = env.run(&["office", "render", xlsx.to_str().unwrap(), "--page", "1"]);
    assert!(!bad.status.success(), "pages on a spreadsheet must be rejected");

    // ---------------- Hooks (settings-json compatible) ---------------------------
    let ws = root.join("workspace");
    write_file(
        &ws.join(".agent-config").join("settings.json"),
        &json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash|Write",
                    "hooks": [{"type": "command", "command": "exit 2", "timeout": 5}]
                }]
            }
        })
        .to_string(),
    );
    let hooks = env.run_in(&["hooks", "list"], Some(&ws));
    assert_ok(&hooks, "hooks list");
    let htext = stdout(&hooks);
    assert!(htext.contains("compatible hooks: 1"), "{htext}");
    assert!(htext.contains("settings-json PreToolUse Bash|Write exit 2"), "{htext}");

    // ---------------- Webhooks + IM ---------------------------------------------
    let (hook_url, hook_seen) = capture_server("webhook");
    env.write_config(
        "webhooks.json",
        &json!({"webhooks": [{"id": "local", "url": hook_url, "events": ["*"], "secret": "shh"}]}).to_string(),
    );
    let wh_list = env.run(&["webhook", "list"]);
    assert_ok(&wh_list, "webhook list");
    assert!(stdout(&wh_list).contains("local") && stdout(&wh_list).contains("signed=true"));
    let wh_test = env.run(&["webhook", "test", "--id", "local", "--event", "close.test", "--message", "ping"]);
    assert_ok(&wh_test, "webhook test");
    assert!(stdout(&wh_test).contains("ok"), "{}", stdout(&wh_test));
    let captured = hook_seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1, "webhook delivered once");
    let raw = &captured[0];
    assert!(raw.to_ascii_lowercase().contains("x-close-signature-256: sha256="), "{raw}");
    assert!(raw.contains("ping"), "{raw}");
    assert!(raw.to_ascii_lowercase().contains("x-close-event: close.test"), "{raw}");

    let (im_url, im_seen) = capture_server("im");
    env.write_config(
        "im.json",
        &json!({"channels": [{"id": "generic", "platform": "generic", "endpoint": im_url, "allow_users": ["u1"]}]}).to_string(),
    );
    let im_list = env.run(&["im", "list"]);
    assert_ok(&im_list, "im list");
    assert!(stdout(&im_list).contains("generic") && stdout(&im_list).contains("platform=generic"));
    let im_send = env.run(&["im", "send", "generic", "hello im"]);
    assert_ok(&im_send, "im send");
    let im_raw = im_seen.lock().unwrap()[0].clone();
    assert!(im_raw.contains("hello im"), "{im_raw}");

    // ---------------- Subagents catalog + bundled office skill ------------------
    let sub = env.run(&["subagents", "--json"]);
    assert_ok(&sub, "subagents");
    let sv: Value = serde_json::from_str(&stdout(&sub)).unwrap();
    let names: Vec<String> = sv.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap().to_string()).collect();
    for want in ["spawn", "fork", "stream-json", "app-server", "acp", "agent-sdk"] {
        assert!(names.contains(&want.to_string()), "missing provider {want}: {names:?}");
    }
    let skills = env.run_in(&["skill", "list"], Some(&ws));
    assert_ok(&skills, "skill list");
    assert!(stdout(&skills).contains("office"), "bundled office skill visible: {}", stdout(&skills));

    let _ = std::fs::remove_dir_all(&root);
}
