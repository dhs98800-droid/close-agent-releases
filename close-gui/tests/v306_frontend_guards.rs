//! v3.0.6 — the frontend regressions the audit found, pinned.
//!
//! Two kinds of check live here:
//!   * BEHAVIOURAL (boa_engine) for the two escaping primitives, because the
//!     defect was "this function returns a string containing a raw quote";
//!   * LITERAL for the rest. Those sites are wiring inside IIFEs or inside a
//!     switch statement that needs the whole app to run; the defect in each
//!     case is the presence or absence of one specific expression, and asserting
//!     the expression is the only honest way to keep it from disappearing again.
//!
//! Every test names the audit id it guards.

mod common;

use std::path::PathBuf;

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

/// Copy one `function name(...) { ... }` out of a JS file.
///
/// Line based, and it stops at the first line that is exactly the closing brace
/// at the SAME indentation as the declaration. A character scanner would have to
/// understand regex literals (the escaping helpers are full of `/"/g`), and
/// getting that subtly wrong is worse than a check that is easy to read.
fn js_function(src: &str, name: &str) -> String {
    let needle = format!("function {name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("{name} not found"));
    let line_start = src[..start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let indent: String = src[line_start..start]
        .chars()
        .take_while(|c| *c == ' ')
        .collect();
    let closer = format!("{indent}}}");
    let mut out = String::new();
    let mut after_start = false;
    for line in src[line_start..].lines() {
        if !after_start {
            after_start = true;
        }
        out.push_str(line);
        out.push('\n');
        if line == closer {
            return out.trim_end().to_string();
        }
    }
    panic!("unterminated function {name}");
}

/// I-24: THIS is the site-wide escaping primitive, and it is used in attribute
/// position. A raw double quote in its output closes the attribute early, so the
/// rest of the value is parsed as new attributes.
#[test]
fn escape_html_escapes_both_quote_characters() {
    let f = js_function(&web("app-core.js"), "escapeHtml");
    let script = format!(
        "{f}\nprint(escapeHtml('a\"b'));\nprint(escapeHtml(\"x'y\"));\nprint(escapeHtml('<b>&</b>'));"
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0], "a&quot;b",
        "a double quote must not survive escapeHtml (attribute injection)"
    );
    assert_eq!(lines[1], "x&#39;y", "and neither must a single quote");
    assert_eq!(lines[2], "&lt;b&gt;&amp;&lt;/b&gt;", "the old behaviour must stay");
}

/// I-23: review.js builds `data-path="…"` from its esc(). Same quote problem,
/// and the symptom was a row that silently did nothing when clicked.
#[test]
fn review_esc_escapes_quotes_before_building_an_attribute() {
    let f = js_function(&web("review.js"), "esc");
    let script = format!("{f}\nprint(esc('a\"b'));");
    assert_eq!(common::eval(&script), "a&quot;b");
}

/// I-21: the workspace markdown preview must go through the project sanitizer.
/// Every other markdown render does; this one put marked's raw HTML straight
/// into innerHTML in the origin that holds the API token.
#[test]
fn the_workspace_markdown_preview_is_sanitized() {
    let js = web("workspace.js");
    let md_branch = js
        .split("ws-preview-md")
        .nth(1)
        .expect("the markdown preview branch");
    let head: String = md_branch.chars().take(1200).collect();
    assert!(
        head.contains("sanitizeHtml"),
        "the .md preview must pass marked output through sanitizeHtml: {head}"
    );
}

/// I-22: the workspace bridge must authenticate its parent by origin.
#[test]
fn the_workspace_bridge_checks_the_parent_origin() {
    let js = web("workspace_bridge.js");
    assert!(
        js.contains("trustedParent("),
        "the bridge must decide whether the sender is the app before handling it"
    );
    let handler = js
        .split("window.addEventListener(\"message\"")
        .nth(1)
        .expect("the bridge message handler");
    let head: String = handler.chars().take(600).collect();
    assert!(
        head.contains("trustedParent(e.origin)"),
        "and it must be checked in the listener, before handle(): {head}"
    );
    assert!(
        !js.contains("postMessage(msg, \"*\")") || js.contains("parentOrigin"),
        "the reply must go to a named target origin once the parent is known"
    );
}

/// I-15: a lag frame must trigger a resync, and a live sequence hole must be
/// repaired (the repair used to be gated on a flag that is false exactly when
/// the stream is live).
#[test]
fn the_protocol_stream_repairs_a_hole_and_honours_lag() {
    let js = web("app-shell.js");
    assert!(js.contains("case \"lag\":"), "a lag frame must not fall through");
    assert!(
        !js.contains("if (appServer.resumed && seen > 0 && msg.seq > seen + 1)"),
        "the hole repair must not require appServer.resumed"
    );
    // v4.0.0 QA (B1): the repair is no longer gated on seen > 0 either, so a
    // first frame arriving out of order (seen === 0) also triggers the reload.
    assert!(
        js.contains("if (msg.seq > seen + 1) {"),
        "a gap in a live stream must trigger the history reload"
    );
}

/// I-16: the synthesised legacy events must carry the turn id, so the existing
/// ownership guard can refuse a frame that belongs to another conversation.
#[test]
fn synthesised_frames_carry_their_turn_id() {
    let js = web("app-shell.js");
    for needle in [
        "type: \"assistant_delta\", text: String(msg.text || \"\"), task_id: turnId",
        "handleAgentEvent({ type: \"assistant_done\", task_id: turnId || undefined });",
    ] {
        assert!(js.contains(needle), "missing turn attribution: {needle}");
    }
}

/// I-17: the two plan events were suppressed while the protocol had no
/// replacement for them, so the plan card froze on the previous turn.
#[test]
fn plan_events_are_not_suppressed_for_the_protocol_stream() {
    let js = web("app-shell.js");
    let list = js
        .split("const APP_SERVER_OWNED_LEGACY = [")
        .nth(1)
        .expect("the suppression list");
    // Up to the closing bracket: the comment under it explains the removal and
    // therefore names the very events that must not be in the list.
    let list: String = list
        .split("];")
        .next()
        .expect("the list ends with ];")
        .to_string();
    assert!(
        !list.contains("plan_generated"),
        "the protocol has no replacement for plan_generated: {list}"
    );
    assert!(
        !list.contains("plan_step_done"),
        "nor for plan_step_done: {list}"
    );
}

/// I-18: the skipped-advisor chip must render the REASON the backend sent.
#[test]
fn advisor_skipped_renders_the_reason_it_was_given() {
    let js = web("app-shell.js");
    let f = js_function(&js, "renderAdvisorSkipped");
    assert!(
        f.contains("evt.reason"),
        "the renderer must read the reason code: {f}"
    );
    for code in ["profile_missing", "provider_failed", "not_configured", "same_model_as_worker"] {
        assert!(f.contains(code), "the {code} case must have its own words");
    }
}

/// I-20: a config file that exists but does not parse must be visible.
#[test]
fn settings_report_a_config_parse_error() {
    let js = web("app-shell.js");
    assert!(
        js.contains("s.config_error"),
        "the settings payload carries config_error and nothing read it"
    );
    let html = web("index.html");
    assert!(
        html.contains("id=\"config-error\""),
        "the banner needs a place in the settings drawer"
    );
}


/// I-56: the arguments-completeness flag is read from the ONE place that knows.
///
/// The legacy SSE event carries no `args_complete` key because its payload is
/// complete; only the protocol path can deliver a clipped preview. The old
/// `evt.args_complete !== false` guard was therefore always true on the legacy
/// stream, and the "arguments were truncated" protection could never fire. This
/// executes the shipped helper.
#[test]
fn args_complete_defaults_to_true_and_only_an_explicit_false_clips() {
    let f = js_function(&web("app-tools.js"), "argsCompleteOf");
    let script = format!(
        "{f}\n
print(argsCompleteOf({{}}));\n
print(argsCompleteOf({{ args_complete: undefined }}));\n
print(argsCompleteOf({{ args_complete: true }}));\n
print(argsCompleteOf({{ args_complete: false }}));"
    );
    let out = common::eval(&script);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "true", "an absent key means the arguments are whole");
    assert_eq!(lines[1], "true", "undefined is absent");
    assert_eq!(lines[2], "true");
    assert_eq!(lines[3], "false", "only an explicit false marks them clipped");
}
/// I-19: a CommittedUnverified profile switch must say so.
#[test]
fn an_unverified_profile_switch_reports_the_warning() {
    let js = web("app-chat.js");
    assert!(
        js.contains("if (data.warning)"),
        "the switch response carries a warning the pane must show"
    );
}
