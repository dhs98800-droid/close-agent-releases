//! v3.2 — CLI surface for kernel sandbox status/check, permission presets,
//! project trust, approval policy and the SSH sandbox provider.
//!
//! Every test runs the real `close` binary against throwaway config/data roots
//! and a throwaway workspace, so nothing touches the user's real data.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn unique_base(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("close-cli-v32-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp base");
    dir
}

struct Env {
    base: PathBuf,
    home: PathBuf,
    data: PathBuf,
    workspace: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let base = unique_base(tag);
        let home = base.join("home");
        let data = base.join("data");
        let workspace = base.join("workspace");
        for d in [&home, &data, &workspace] {
            std::fs::create_dir_all(d).unwrap();
        }
        Self { base, home, data, workspace }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
        cmd.args(args)
            .current_dir(&self.workspace)
            .env("CLOSE_CODE_HOME", &self.home)
            .env("CLOSE_CODE_DATA_DIR", &self.data)
            .env("CLOSE_CODE_KEYRING", "memory")
            .env("NO_COLOR", "1")
            .env_remove("CLOSE_APP_SERVER")
            .env_remove("CLOSE_CODE_API_KEY");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().expect("close binary runs")
    }

    fn run_stdin(&self, args: &[&str], stdin_text: &str) -> Output {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn close");
        child.stdin.as_mut().unwrap().write_all(stdin_text.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn json_stdout(o: &Output) -> serde_json::Value {
    let text = stdout(o);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("stdout is not JSON: {e}\nstdout: {text}\nstderr: {}", stderr(o)))
}

#[test]
fn sandbox_show_reports_honest_capability_backend_and_enforcement() {
    let env = Env::new("show");
    let out = env.run(&["sandbox", "show", "--json"]);
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let v = json_stdout(&out);
    assert!(v["capability"].is_string());
    assert_eq!(v["kernel"].as_bool().unwrap(), v["capability"] == "kernel");
    assert_eq!(v["trust"], "untrusted");
    assert_eq!(v["canonical_mode"], "workspace-write");
    assert_eq!(v["approval_policy"], "ask");
    assert_eq!(v["catalog"]["options"].as_array().unwrap().len(), 3);
    let danger = v["catalog"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] == "danger-full-access")
        .unwrap();
    assert_eq!(danger["available"], false, "untrusted project must not offer danger-full-access");
    #[cfg(target_os = "macos")]
    {
        assert_eq!(v["capability"], "kernel");
        assert_eq!(v["runner"], concat!("seat", "belt"));
        assert_eq!(v["enforcement"], "full");
        assert!(v["detail"].as_str().unwrap().contains("Kernel sandbox active"));
    }
    let text_out = env.run(&["sandbox", "show"]);
    assert!(text_out.status.success(), "stderr: {}", stderr(&text_out));
    let text = stdout(&text_out);
    assert!(text.contains("capability:"), "{text}");
    assert!(text.contains("runner:"), "{text}");
    assert!(text.contains("enforcement:"), "{text}");
    assert!(text.contains("trust:"), "{text}");
    #[cfg(target_os = "macos")]
    assert!(text.contains("capability: kernel") && text.contains(concat!("runner:    seat", "belt")), "{text}");
}

// `close sandbox check` runs its command through `sh -c`; on Windows that
// resolves to Git's MSYS bash, which cannot start under the restricted token.
#[cfg(unix)]

#[test]
fn sandbox_check_reports_policy_refusal_allow_and_kernel_denial() {
    let env = Env::new("check");
    // allowed
    let ok = env.run(&["sandbox", "check", "--cmd", "echo sandbox_cli_ok", "--json"]);
    assert!(ok.status.success(), "stderr: {}", stderr(&ok));
    let v = json_stdout(&ok);
    assert_eq!(v["verdict"], "ALLOWED");
    assert_eq!(v["attribution"]["kind"], "success");
    #[cfg(target_os = "macos")]
    {
        assert_eq!(v["report"]["runner"], concat!("seat", "belt"));
        assert_eq!(v["report"]["enforcement"], "full");
    }
    // refused by the in-process screen before any child starts
    let denied = env.run(&["sandbox", "check", "--cmd", "touch /etc/close_v32_probe", "--json"]);
    assert_eq!(denied.status.code(), Some(2), "stderr: {}", stderr(&denied));
    let v = json_stdout(&denied);
    assert_eq!(v["allowed"], false);
    assert_eq!(v["verdict"], "DENIED (policy)");
    assert!(v["error"].as_str().unwrap().contains("outside the workspace"));
    // kernel denial after the command actually started (python writes $HOME)
    #[cfg(target_os = "macos")]
    {
        let canary = std::env::var("HOME").unwrap_or_default() + "/.close_v32_cli_probe";
        let _ = std::fs::remove_file(&canary);
        let script = "python3 -c \"open('$HOME/.close_v32_cli_probe','w').write('x')\"";
        let out = env.run(&["sandbox", "check", "--cmd", script, "--json"]);
        assert!(!out.status.success(), "kernel denial must not be ALLOWED");
        let v = json_stdout(&out);
        assert_eq!(v["allowed"], false);
        assert_eq!(v["attribution"]["kind"], "denied", "{v}");
        assert_eq!(v["attribution"]["detail"]["signature"], "operation not permitted");
        assert!(!Path::new(&canary).exists(), "kernel must not have written the canary");
        let _ = std::fs::remove_file(&canary);
    }
}

#[test]
fn permission_and_trust_matrix_work_end_to_end() {
    let env = Env::new("perm");
    // untrusted by default: catalog marks danger unavailable
    let cat = env.run(&["permission", "catalog", "--json"]);
    assert!(cat.status.success(), "stderr: {}", stderr(&cat));
    let v = json_stdout(&cat);
    assert_eq!(v["trust"], "untrusted");
    assert_eq!(v["default_preset"], "read-only");
    let danger = v["options"].as_array().unwrap().iter().find(|o| o["value"] == "danger-full-access").unwrap();
    assert_eq!(danger["available"], false);
    // switching to danger in an untrusted project is downgraded with a notice
    let use_untrusted = env.run(&["permission", "use", "danger-full-access"]);
    assert!(use_untrusted.status.success(), "stderr: {}", stderr(&use_untrusted));
    let out = stdout(&use_untrusted);
    assert!(out.contains("downgrade:"), "{out}");
    assert!(out.contains("untrusted"), "{out}");
    assert!(out.contains("sandbox=workspace") && out.contains("approval=ask"), "{out}");
    let show = json_stdout(&env.run(&["permission", "show", "--json"]));
    assert_eq!(show["catalog"]["options"].as_array().unwrap().len(), 3);
    assert_eq!(show["mode"], "workspace");
    assert_eq!(show["approval_policy"], "ask");
    assert_eq!(show["current_preset"], "workspace-write");
    assert_eq!(show["default_resolution"]["preset"], "workspace-write");
    assert_eq!(show["trust"], "untrusted");
    // trust the project, then the same preset is allowed
    let ws = env.workspace.to_string_lossy().to_string();
    let set = env.run(&["trust", "set", &ws, "trusted"]);
    assert!(set.status.success(), "stderr: {}", stderr(&set));
    let show_trust = json_stdout(&env.run(&["trust", "show", &ws, "--json"]));
    assert_eq!(show_trust["trust"], "trusted");
    assert_eq!(show_trust["recorded"], true);
    let use_trusted = env.run(&["permission", "use", "danger-full-access"]);
    assert!(use_trusted.status.success(), "stderr: {}", stderr(&use_trusted));
    assert!(!stdout(&use_trusted).contains("downgrade:"), "{}", stdout(&use_trusted));
    let show2 = json_stdout(&env.run(&["permission", "show", "--json"]));
    assert_eq!(show2["trust"], "trusted");
    assert_eq!(show2["mode"], "danger");
    assert_eq!(show2["canonical_mode"], "danger-full-access");
    assert_eq!(show2["approval_policy"], "never");
    assert_eq!(show2["current_preset"], "danger-full-access");
    // clear the trust record → back to untrusted
    let cleared = env.run(&["trust", "clear", &ws]);
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    let show_trust2 = json_stdout(&env.run(&["trust", "show", &ws, "--json"]));
    assert_eq!(show_trust2["trust"], "untrusted");
    // invalid inputs fail loudly
    let bad = env.run(&["trust", "set", &ws, "maybe"]);
    assert!(!bad.status.success());
    assert!(stderr(&bad).contains("unknown trust level"), "{}", stderr(&bad));
    let bad_preset = env.run(&["permission", "use", "custom"]);
    assert!(!bad_preset.status.success());
    assert!(stderr(&bad_preset).contains("reserved"), "{}", stderr(&bad_preset));
}

#[test]
fn remote_sandbox_helper_returns_strict_facts_or_fails_closed() {
    let env = Env::new("remote");
    let ws = env.workspace.to_string_lossy().to_string();
    let request = serde_json::json!({
        "argv": ["echo", "remote_helper_ok"],
        "policy": {"mode": "workspace-write", "workspace_root": ws}
    });
    let out = env.run_stdin(&["sandbox", "__remote-sandbox"], &request.to_string());
    assert!(out.status.success(), "stderr: {}", stderr(&out));
    let facts: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    if let Some(err) = facts.get("error") {
        panic!("local helper failed on a supported host: {err}");
    }
    assert!(!facts["argv"].as_array().unwrap().is_empty());
    assert!(matches!(facts["enforcement"].as_str(), Some("full") | Some("partial")));
    assert!(facts["runner_failure_rules"].is_array());
    #[cfg(target_os = "macos")]
    {
        assert_eq!(facts["enforcement"], "full");
        assert_eq!(facts["backend"]["runner"], concat!("seat", "belt"));
        assert_eq!(facts["backend"]["enforcement"], "full");
    }
    // danger request is refused, never passed through unconfined
    let danger = serde_json::json!({
        "argv": ["true"],
        "policy": {"mode": "danger-full-access", "workspace_root": ws}
    });
    let out = env.run_stdin(&["sandbox", "__remote-sandbox"], &danger.to_string());
    let err: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(err["error"]["code"], "SANDBOX_UNAVAILABLE", "{err}");
    // malformed request is refused
    let out = env.run_stdin(&["sandbox", "__remote-sandbox"], "{not json");
    let err: serde_json::Value = serde_json::from_str(stdout(&out).trim()).unwrap();
    assert_eq!(err["error"]["code"], "SANDBOX_UNAVAILABLE", "{err}");
}

#[cfg(unix)]
#[test]
fn sandbox_ssh_confines_through_the_ssh_transport_end_to_end() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new("ssh");
    let real = env!("CARGO_BIN_EXE_close");
    let fake = env.base.join("fake-ssh.sh");
    let script = format!(
        "#!/bin/sh\n# fake ssh: helper request -> local close helper; otherwise run the remote command\nlast=\"\"\nfor a in \"$@\"; do last=\"$a\"; done\ncase \"$last\" in\n  *__remote-sandbox*) exec \"{real}\" sandbox __remote-sandbox ;;\n  *) exec /bin/sh -c \"$last\" ;;\nesac\n"
    );
    std::fs::write(&fake, script).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ws = env.workspace.to_string_lossy().to_string();
    let mut cmd = env.cmd(&[
        "sandbox",
        "ssh",
        "--host",
        "fake-box",
        "--dir",
        &ws,
        "--cmd",
        "echo ssh_sandbox_ok",
    ]);
    cmd.env("CLOSE_SSH_BIN", &fake);
    let out = cmd.output().expect("ssh sandbox run");
    let out_text = stdout(&out);
    let err_text = stderr(&out);
    assert!(
        out.status.success(),
        "ssh sandbox failed\nstdout: {out_text}\nstderr: {err_text}"
    );
    assert!(out_text.contains("ssh_sandbox_ok"), "stdout: {out_text}\nstderr: {err_text}");
    assert!(out_text.contains("attribution: success"), "{out_text}");
    #[cfg(target_os = "macos")]
    {
        assert!(out_text.contains(concat!("runner=seat", "belt")), "{out_text}");
        assert!(out_text.contains("enforcement=full"), "{out_text}");
        assert!(out_text.contains("host=fake-box"), "{out_text}");
        assert!(out_text.contains(concat!("backend: seat", "belt (full)")), "{out_text}");
    }
    // A broken transport fails closed before running anything.
    let mut broken = env.cmd(&[
        "sandbox",
        "ssh",
        "--host",
        "fake-box",
        "--dir",
        &ws,
        "--cmd",
        "echo must_not_run",
    ]);
    broken.env("CLOSE_SSH_BIN", env.base.join("missing-ssh"));
    let out = broken.output().unwrap();
    assert!(!out.status.success(), "missing ssh must fail closed");
    let combined = format!("{}{}", stdout(&out), stderr(&out));
    assert!(combined.contains("SANDBOX_UNAVAILABLE") || combined.contains("no sandbox backend is usable"), "{combined}");
    // Relative remote dir is refused (must be absolute on the remote host).
    let rel = env.run(&["sandbox", "ssh", "--host", "fake-box", "--dir", "relative/dir", "--cmd", "true"]);
    assert!(!rel.status.success());
    assert!(stderr(&rel).contains("absolute"), "{}", stderr(&rel));
}
