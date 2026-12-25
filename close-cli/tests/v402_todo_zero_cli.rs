//! v4.0.2 todo-zero: `close doctor` and `close completions` (the P1/P2 items
//! left open in docs/CLI-LAUNCH-PLAN.md) exercised through the real binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_close"))
}

fn isolated(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-v402-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp root");
    dir
}

fn run_with_home(root: &Path, args: &[&str]) -> Output {
    let home = root.join("home");
    let data = root.join("data");
    std::fs::create_dir_all(&home).ok();
    std::fs::create_dir_all(&data).ok();
    bin()
        .args(args)
        .env("HOME", &home)
        .env("CLOSE_CODE_HOME", &data)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("NO_COLOR", "1")
        .env_remove("CLOSE_APP_PATH")
        .env_remove("XDG_CONFIG_HOME")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run close")
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[cfg(unix)]
#[test]
fn doctor_json_reports_a_healthy_install() {
    let root = isolated("doctor-ok");
    let home = root.join("home");
    let config = root.join("config");
    let bin_dir = home.join(".local").join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let shim = bin_dir.join("close");
    std::fs::write(&shim, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        home.join(".zprofile"),
        "# >>> close >>>\n# test block\n# <<< close <<<\nexport PATH=\"$HOME/.local/bin:$PATH\"\n",
    )
    .unwrap();
    let app = root.join("Close Agent.app");
    let res = app.join("Contents").join("Resources").join("close-cli");
    std::fs::create_dir_all(&res).unwrap();
    std::fs::write(
        res.join("install.json"),
        format!("{{\"app\":\"{}\",\"version\":\"{}\"}}\n", app.display(), close_core::CORE_VERSION),
    )
    .unwrap();
    std::fs::create_dir_all(config.join("close")).unwrap();
    std::fs::write(
        config.join("close").join("launcher.json"),
        format!("{{\"app\":\"{}\"}}\n", app.display()),
    )
    .unwrap();
    let data = root.join("data");
    std::fs::create_dir_all(&data).ok();
    let o = bin()
        .args(["doctor", "--json"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("CLOSE_CODE_HOME", &data)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("PATH", format!("{}:/usr/bin:/bin", bin_dir.display()))
        .env("NO_COLOR", "1")
        .env_remove("CLOSE_APP_PATH")
        .output()
        .expect("run doctor");
    assert!(o.status.success(), "doctor failed: {}", stderr(&o));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("doctor --json output");
    assert_eq!(v["cli"]["version"], close_core::CORE_VERSION);
    assert_eq!(v["app"]["version"], close_core::CORE_VERSION);
    assert_eq!(v["app"]["version_matches"], true);
    assert_eq!(v["app"]["resolved_through_pointer"], true, "launcher.json must be honoured: {v}");
    assert_eq!(v["launcher"]["installed"], true);
    assert_eq!(v["launcher"]["bin_dir_on_path"], true);
    assert_eq!(v["launcher"]["profile_block"], true);
    assert_eq!(v["ok"], true);
    assert_eq!(v["hints"][0], "close --help");
}

#[test]
fn doctor_text_names_findings_and_gives_a_hint() {
    let root = isolated("doctor-text");
    let o = run_with_home(&root, &["doctor"]);
    assert!(o.status.success(), "doctor failed: {}", stderr(&o));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("cli"), "{out}");
    assert!(out.contains("launcher"), "{out}");
    assert!(out.contains("hint:"), "doctor must always name a next step: {out}");
    assert!(!out.contains("\u{1b}["), "NO_COLOR must keep doctor plain: {out}");
}

#[test]
fn completions_render_for_every_supported_shell() {
    for shell in ["bash", "zsh", "fish"] {
        let root = isolated(&format!("comp-{shell}"));
        let o = run_with_home(&root, &["completions", shell]);
        assert!(o.status.success(), "completions {shell}: {}", stderr(&o));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.contains("close"), "completions {shell} must name close: {out}");
        for cmd in ["session", "models", "doctor", "completions", "webhook", "schedule"] {
            assert!(out.contains(cmd), "completions {shell} missing {cmd}: {out}");
        }
    }
}

#[test]
fn completions_refuse_an_unknown_shell_with_the_choices() {
    let root = isolated("comp-bad");
    let o = run_with_home(&root, &["completions", "pwsh"]);
    assert!(!o.status.success(), "an unknown shell must fail");
    let err = stderr(&o);
    assert_eq!(o.status.code(), Some(1), "unknown shell is a runtime error, not a clap error");
    assert!(err.starts_with("close: "), "three-line error format expected: {err}");
    assert!(err.contains("bash") && err.contains("zsh") && err.contains("fish"), "{err}");
    assert!(err.contains("hint:"), "the next step is missing: {err}");
}
