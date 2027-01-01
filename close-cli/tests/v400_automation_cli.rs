//! v4.0.0 QA (F1) — the top-level `close automation` command group.
//!
//! Drives the real binary in an isolated data/home directory: the overview and
//! every section subcommand must forward to the existing durable list commands,
//! the help must list all five sections, and the copy must be consistent in en
//! and zh (Automation / "automation orchestration" + the five GUI/TUI section names).

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_close")
}

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    home: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    Env { _dir: dir, data, home }
}

fn run_env(e: &Env, args: &[&str], extra: &[(&str, &str)]) -> (bool, String, String) {
    let mut cmd = Command::new(bin());
    cmd.args(args)
        .env("CLOSE_CODE_DATA_DIR", &e.data)
        .env("CLOSE_CODE_HOME", &e.home)
        .env("NO_COLOR", "1")
        .env("CLOSE_LANG", "en");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("spawn close");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run(e: &Env, args: &[&str]) -> (bool, String, String) {
    run_env(e, args, &[])
}

fn run_json(e: &Env, args: &[&str]) -> Value {
    let (ok, stdout, stderr) = run(e, args);
    assert!(ok, "command failed: {args:?}\nstdout: {stdout}\nstderr: {stderr}");
    serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("not JSON ({err}): {stdout}\nstderr: {stderr}"))
}

#[test]
fn automation_overview_help_and_sections_exist() {
    let e = env();

    // Root help lists the new group and stays inside the 62-line budget (the
    // style contract test also pins the count; this is the QA-level check).
    let (ok, help, stderr) = run(&e, &["--help"]);
    assert!(ok, "close --help failed: {stderr}");
    assert!(help.contains("automation"), "root help lacks automation: {help}");
    // v5.0.0: the `super` command adds help lines; v5.3.1 adds `lang`.
    // Budget follows style_contract (68).
    assert!(help.lines().count() <= 68, "root help grew past 68 lines: {}", help.lines().count());

    // `close automation` prints the overview with all five section names.
    let (ok, out, stderr) = run(&e, &["automation"]);
    assert!(ok, "close automation failed: {stderr}");
    for needle in ["Automation", "Schedules", "Goal", "Team", "Workflows", "Webhooks", "close automation schedules"] {
        assert!(out.contains(needle), "overview missing {needle:?}: {out}");
    }

    // `close automation --help` is the clap subcommand help, not the root help.
    let (ok, sub_help, stderr) = run(&e, &["automation", "--help"]);
    assert!(ok, "close automation --help failed: {stderr}");
    for needle in ["schedules", "goals", "team", "workflows", "webhooks", "help"] {
        assert!(sub_help.contains(needle), "automation --help lacks {needle:?}: {sub_help}");
    }
    assert!(!sub_help.contains("Usage: close [OPTIONS]"), "automation --help fell back to root help: {sub_help}");

    // `close automation help` is handled by clap and lists every section too.
    let (ok, out, stderr) = run(&e, &["automation", "help"]);
    assert!(ok, "close automation help failed: {stderr}");
    for needle in ["schedules", "goals", "team", "workflows", "webhooks", "List scheduled tasks"] {
        assert!(out.contains(needle), "automation help missing {needle:?}: {out}");
    }
    assert!(out.contains("Usage: close automation"), "automation help must be scoped: {out}");

    // v5.0.0: the CLI is English only. CLOSE_LANG=zh must keep the English
    // overview and must not leak CJK characters (the GUI keeps its languages).
    let (ok, zh, stderr) = run_env(&e, &["automation"], &[("CLOSE_LANG", "zh")]);
    assert!(ok, "zh-env automation failed: {stderr}");
    for needle in ["Automation", "Schedules", "Goal", "Team", "Workflows", "Webhooks"] {
        assert!(zh.contains(needle), "CLOSE_LANG=zh overview missing English {needle:?}: {zh}");
    }
    assert!(
        !zh.chars().any(|c| { let u = c as u32; (0x4e00..=0x9fff).contains(&u) }),
        "CLOSE_LANG=zh must not produce a Chinese CLI frame: {zh}"
    );
}

#[test]
fn automation_json_overview_and_subcommands_forward_to_the_real_stores() {
    let e = env();

    // Empty stores first: the JSON overview is well-formed and all zero.
    let before = run_json(&e, &["automation", "--json"]);
    assert_eq!(before["ok"], true);
    assert_eq!(before["schedules"]["total"], 0);
    assert_eq!(before["goal"]["present"], false);
    assert_eq!(before["team"]["total"], 0);
    assert!(before["workflows"]["definitions"].as_u64().unwrap() >= 1, "{before}");
    assert_eq!(before["webhooks"]["rules"], 0);
    // The overview reports the goal for the active/default session and the team
    // board for the active/default root; seed into exactly those so the counts
    // are those of the overview's own scope.
    let active_session = before["session"].as_str().unwrap().to_string();
    let team_root = before["team_root"].as_str().unwrap().to_string();

    // Seed one record in each store through the EXISTING commands.
    let created = run_json(
        &e,
        &[
            "schedule", "create", "--title", "Auto Ping", "--prompt", "ping",
            "--every", "60", "--target", "this_session", "--session", "auto-s", "--json",
        ],
    );
    let sched_id = created["id"].as_str().unwrap().to_string();
    run_json(&e, &["goal", "create", "ship automation", "--session", &active_session, "--json"]);
    run_json(
        &e,
        &["team", "create", "--subject", "Auto task", "--description", "d", "--root", &team_root, "--json"],
    );
    run_json(
        &e,
        &["webhook", "create", "--name", "Auto hook", "--secret", "qa-test-secret", "--action", "notify", "--title", "T", "--message", "M", "--json"],
    );

    // Overview now counts every store.
    let after = run_json(&e, &["automation", "--json"]);
    assert_eq!(after["schedules"]["total"], 1);
    assert_eq!(after["goal"]["present"], true);
    assert_eq!(after["goal"]["phase"], "active");
    assert_eq!(after["goal"]["objective"], "ship automation");
    assert_eq!(after["team"]["total"], 1);
    assert_eq!(after["webhooks"]["rules"], 1);

    // Each subcommand forwards to the same payload as the standalone command.
    let auto_schedules = run_json(&e, &["automation", "schedules", "--json"]);
    let direct_schedules = run_json(&e, &["schedule", "list", "--json"]);
    assert_eq!(auto_schedules, direct_schedules, "automation schedules must equal schedule list");
    assert!(auto_schedules["items"].as_array().unwrap().iter().any(|t| t["id"] == sched_id.as_str()));

    let auto_goal = run_json(&e, &["automation", "goals", "--session", &active_session, "--json"]);
    let direct_goal = run_json(&e, &["goal", "show", "--session", &active_session, "--json"]);
    assert_eq!(auto_goal, direct_goal, "automation goals must equal goal show");

    let auto_team = run_json(&e, &["automation", "team", "--root", &team_root, "--json"]);
    let direct_team = run_json(&e, &["team", "list", "--root", &team_root, "--json"]);
    assert_eq!(auto_team, direct_team, "automation team must equal team list");

    let auto_workflows = run_json(&e, &["automation", "workflows", "--json"]);
    let direct_workflows = run_json(&e, &["workflow", "list", "--json"]);
    assert_eq!(auto_workflows, direct_workflows, "automation workflows must equal workflow list");

    // webhook list prints outbound endpoints as a second table in human mode;
    // with --json the automation subcommand must match the rules payload.
    let auto_webhooks = run_json(&e, &["automation", "webhooks", "--json"]);
    let direct_webhooks = run_json(&e, &["webhook", "list", "--json"]);
    assert_eq!(auto_webhooks["rules"], direct_webhooks["rules"]);
    assert_eq!(auto_webhooks["unread"], direct_webhooks["unread"]);
    assert_eq!(auto_webhooks["rules"][0]["name"], "Auto hook");

    // Human-mode section commands also work without --json.
    for args in [
        vec!["automation", "schedules"],
        vec!["automation", "goals", "--session", &active_session],
        vec!["automation", "team", "--root", &team_root],
        vec!["automation", "workflows"],
        vec!["automation", "webhooks"],
    ] {
        let (ok, out, stderr) = run(&e, &args);
        assert!(ok, "{args:?} failed: {stderr}");
        assert!(!out.trim().is_empty(), "{args:?} printed nothing");
    }
}
