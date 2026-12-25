//! v3.0 R8-H4 (3 and 4): a child process does not inherit credentials, and the
//! key never reaches a log line.

use std::process::Command;

/// The scrub is applied to the command before it starts, so the child sees the
/// environment the scrub left behind — measured from the child, not from us.
// v3.0 R9: the fixture runs `sh -c env`, so the test itself is Unix-only. The
// GUARD is on the function (platform-audit.py counts `#[cfg(test)]` as no guard
// at all: a test build still has to compile everywhere).
#[cfg(unix)]
#[test]
fn a_spawned_process_does_not_see_the_api_key() {
    std::env::set_var("R8_FIXTURE_API_KEY", "sk-r8-fixture-secret");
    std::env::set_var("R8_FIXTURE_SECRET", "shh");
    std::env::set_var("CLOSE_CODE_API_TOKEN", "tok-r8");
    std::env::set_var("R8_BENIGN_VAR", "still-here");

    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg("env");
    close_core::util::scrub_secret_env(&mut cmd);
    let out = cmd.output().expect("spawn env");
    let env = String::from_utf8_lossy(&out.stdout).to_string();

    assert!(
        !env.contains("sk-r8-fixture-secret"),
        "the child must not inherit the provider key"
    );
    assert!(!env.contains("R8_FIXTURE_SECRET"), "nor any SECRET variable");
    assert!(!env.contains("CLOSE_CODE_API_TOKEN"), "nor the app token");
    assert!(
        env.contains("R8_BENIGN_VAR=still-here"),
        "ordinary variables are untouched: the child still needs a usable env"
    );
}
