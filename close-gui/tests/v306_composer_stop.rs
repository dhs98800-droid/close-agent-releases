//! v3.0.6 — the Send/Stop button and the stop path, at the two layers this
//! repo already uses for the GUI:
//!
//!   1. SOURCE contracts on the shipped JS: the button may only be bound
//!      through `web/composer_state.js`, a Stop may not be gated on the local
//!      `busy` flag, and `agent_busy` may not force the composer to "idle"
//!      (that last one is how the user LOST the Stop button);
//!   2. a BEHAVIOURAL harness (`web/tests/composer_stop.harness.js`) run by a
//!      real engine (Node, or JavaScriptCore on macOS) that clicks the button
//!      in the exact state the user was trapped in — local flag says idle, the
//!      server says a turn is running — and asserts the click reaches the
//!      cancel path instead of sending another message.
//!
//! The reported symptom is the reason both layers exist: "it kept working
//! after DONE, and the button said Send, so I could not stop it — quit".

use std::path::{Path, PathBuf};
use std::process::Command;

fn web(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The body of a top-level `function name(...) { ... }`, brace-balanced.
fn function_body<'a>(src: &'a str, name: &str) -> &'a str {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("source lost `{needle}`"));
    let open = start + src[start..].find('{').expect("function body");
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            _ => {}
        }
        i += 1;
    }
    panic!("unbalanced body for {name}");
}

#[test]
fn the_one_button_is_bound_through_the_shared_decision_module() {
    let shell = web("app-shell.js");
    let bind = shell
        .find("CloseComposer.bindClick(")
        .expect("the composer button must be bound through CloseComposer.bindClick");
    assert!(
        shell[bind..].contains("probeLive: probeLiveTurn"),
        "the click path must ask the server whether a turn is live"
    );
    assert!(
        shell[bind..].contains("onCancel: cancelTask"),
        "the cancel action must be the real cancel path"
    );
    assert!(
        shell.contains("if (window.CloseComposer && window.CloseComposer.bindClick) {"),
        "the binding must be guarded: a missing module must not take the file's other bindings down"
    );
    // The local-flag-only decision may survive ONLY as the fallback for a
    // missing module — never as the primary click path.
    let fallback = shell
        .find("} else {\n  on(sendBtn, \"click\", guardRepeat(function () {")
        .expect("the guard must keep the old decision as its else arm");
    assert!(
        fallback > bind,
        "the fallback must sit after the guarded binding, not replace it"
    );
    let html = web("index.html");
    let module_at = html
        .find("composer_state.js")
        .expect("index.html must load composer_state.js");
    let core_at = html.find("app-core.js").expect("index.html must load app-core.js");
    assert!(
        module_at < core_at,
        "composer_state.js must load before app-core.js uses it"
    );
}

#[test]
fn the_button_label_and_the_click_share_one_decision() {
    let core = web("app-core.js");
    let btn = function_body(&core, "updateSendBtn");
    assert!(
        btn.contains("CloseComposer.modeFor"),
        "the label must come from the same function the click path uses"
    );
    // The probe must ask the PER-SESSION endpoint. /api/state's `status` is
    // process-wide and `active_session_id` is the session being VIEWED, so a
    // probe built on them cancels some other conversation's turn (A running,
    // B on screen) — the regression this test exists to keep out.
    let probe = function_body(&core, "probeLiveTurn");
    assert!(
        probe.contains("CloseComposer.probeLiveTurn"),
        "the probe must delegate its decision to the shared module"
    );
    assert!(
        !probe.contains("/api/state"),
        "the probe must NOT read the process-wide status from /api/state"
    );
    assert!(
        !probe.contains("active_session_id"),
        "active_session_id is the VIEWED session, not the running one"
    );
    let module = web("composer_state.js");
    let liveness = function_body(&module, "probeLiveTurn");
    assert!(
        liveness.contains("/api/sessions/running"),
        "the probe must ask the per-session running list"
    );
    let owns = function_body(&module, "liveTurnFor");
    assert!(
        owns.contains("runningList") || owns.contains("running"),
        "the per-session answer must be what decides ownership"
    );
    assert!(
        !owns.contains("status"),
        "ownership must never be decided by a process-wide status"
    );
}

#[test]
fn a_stop_is_never_gated_on_the_flag_that_can_be_wrong() {
    let tools = web("app-tools.js");
    let body = function_body(&tools, "cancelTask");
    assert!(
        !body.contains("if (!busy"),
        "cancelTask must not refuse to cancel because of the local busy flag"
    );
    assert!(
        body.contains("fetch(apiUrl(\"/api/cancel\")"),
        "a Stop must reach the real cancel endpoint"
    );
    assert!(
        body.contains("stopping = true"),
        "the click must enter the stopping state"
    );
    // A cancel the server has not confirmed may not flip the button to Send.
    assert!(
        !body.contains("setStatus(terminal ? st : \"idle\")"),
        "an unconfirmed cancel must not be reported as idle"
    );
    assert!(
        body.contains("t(\"cancel.unconfirmed\")"),
        "an unconfirmed cancel must say so in words"
    );
    // The accepted send marks the turn running, so the button says Stop at once.
    let chat = function_body(&tools, "performChat");
    assert!(
        chat.contains("setStatus(\"running\")"),
        "an accepted send must put the composer into the running state immediately"
    );
}

#[test]
fn agent_busy_never_turns_the_stop_button_back_into_send() {
    let shell = web("app-shell.js");
    assert!(
        !shell.contains("if (event.message === \"agent_busy\") setStatus(\"idle\");"),
        "agent_busy means a turn IS running; forcing idle is the bug that removed the Stop button"
    );
    assert!(
        shell.contains("probeLiveTurn().then("),
        "agent_busy must resync from the server instead of asserting idle"
    );
}

/// True when a usable JS engine answered.
fn js_engine() -> Option<(&'static str, PathBuf)> {
    // The harness uses the JavaScriptCore `load()` builtin; Node >= 22 removed
    // its global `load`, so prefer JavaScriptCore on macOS (always present)
    // and keep Node as the fallback for other platforms.
    #[cfg(target_os = "macos")]
    {
        let jsc = PathBuf::from(
            "/System/Library/Frameworks/JavaScriptCore.framework/Versions/A/Helpers/jsc",
        );
        if jsc.is_file() {
            return Some(("jsc", jsc));
        }
    }
    if Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return Some(("node", PathBuf::from("node")));
    }
    None
}

#[test]
fn clicking_the_button_in_the_reported_state_cancels() {
    // No silent pass: this is the only layer that CLICKS the button, so a
    // machine without an engine is a missing check, not a passing one. macOS
    // always has JavaScriptCore; elsewhere install node.
    let Some((kind, program)) = js_engine() else {
        panic!(
            "no JS engine found (node on PATH, or JavaScriptCore on macOS): the              behavioural layer must not silently pass"
        );
    };
    let dir: PathBuf = std::env::temp_dir().join(format!("close-composer-stop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("dom.js"), web("tests/dom.js")).expect("write dom shim");
    std::fs::write(dir.join("composer_state.js"), web("composer_state.js")).expect("write module");
    std::fs::write(
        dir.join("composer_stop.harness.js"),
        web("tests/composer_stop.harness.js"),
    )
    .expect("write harness");

    // Node has neither `load` nor `print` (both are JavaScriptCore builtins the
    // harness is written against), so it runs behind a two-line shim instead.
    let entry = if kind == "node" {
        let shim = "const fs=require('fs'),vm=require('vm');\n\
global.load=(p)=>vm.runInThisContext(fs.readFileSync(p,'utf8'),{filename:p});\n\
global.print=(...a)=>console.log(...a);\n\
require('./composer_stop.harness.js');\n";
        std::fs::write(dir.join("run_harness.js"), shim).expect("write node shim");
        "run_harness.js"
    } else {
        "composer_stop.harness.js"
    };

    let out = Command::new(&program)
        .arg(entry)
        .current_dir(&dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run {kind}: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success() && stdout.contains("ALL PASS"),
        "{kind} harness failed\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
    );
}
