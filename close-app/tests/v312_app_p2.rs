//! v3.12 P2 regression tests for the close-app shell (src/lib.rs).
//!
//! These are source/config assertions on the shell crate: the decisions live in
//! private functions that require a Tauri AppHandle or a native dialog to drive,
//! so the contracts that regressed (stale window title, duplicated close
//! request, wrong fallback port, silent fatal error, tilix flag) are asserted
//! against the actual source text and config files. On the 8867bb9 baseline each
//! assertion below is red; after the P2 fixes they are green.

use std::fs;
use std::path::Path;

const LIB_RS: &str = include_str!("../src/lib.rs");
const APP_CARGO: &str = include_str!("../Cargo.toml");
const WORKSPACE_CARGO: &str = include_str!("../../Cargo.toml");
const TAURI_CONF: &str = include_str!("../tauri.conf.json");

fn function_block<'a>(src: &'a str, signature: &str) -> &'a str {
    let start = src
        .find(signature)
        .unwrap_or_else(|| panic!("missing function/signature: {signature}"));
    let rest = &src[start..];
    match rest.find("\n}\n") {
        Some(end) => &rest[..end + 2],
        None => rest,
    }
}

fn cargo_version(text: &str) -> String {
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("version") {
            let rest = rest.trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    panic!("no version in Cargo.toml text");
}

fn conf_version(text: &str) -> String {
    let key = "\"version\"";
    let i = text.find(key).expect("no \"version\" in tauri.conf.json");
    let rest = &text[i + key.len()..];
    let colon = rest.find(':').expect("malformed tauri.conf.json version");
    let rest = &rest[colon + 1..];
    let q1 = rest.find('"').expect("unquoted version in tauri.conf.json");
    let rest = &rest[q1 + 1..];
    let q2 = rest.find('"').expect("unterminated version in tauri.conf.json");
    rest[..q2].to_string()
}

#[test]
fn window_title_reads_the_compiled_version_not_a_stale_label() {
    assert!(!LIB_RS.contains("3.0 \u{9884}\u{89c8}"), "stale preview label is still in lib.rs");
    assert!(!LIB_RS.contains("2.2.1"), "stale VERSION face comment is still in lib.rs");

    let title_fn = function_block(LIB_RS, "fn window_title()");
    assert!(
        title_fn.contains("env!(\"CARGO_PKG_VERSION\")"),
        "window_title must derive the version from CARGO_PKG_VERSION: {title_fn}"
    );
    assert!(
        LIB_RS.contains(".title(window_title())"),
        "the window builder must use window_title()"
    );

    let ws = cargo_version(WORKSPACE_CARGO);
    let app = cargo_version(APP_CARGO);
    let conf = conf_version(TAURI_CONF);
    assert_eq!(app, ws, "close-app/Cargo.toml version must match the workspace");
    assert_eq!(conf, app, "tauri.conf.json version must match close-app/Cargo.toml");
}

#[test]
fn api_port_fallback_reports_the_actual_bound_port() {
    assert!(
        LIB_RS.contains("static ACTUAL_API_PORT: AtomicU16"),
        "no storage for the real port bound by boot::start_server"
    );
    let api_port = function_block(LIB_RS, "fn api_port() -> u16 {");
    assert!(
        api_port.contains("ACTUAL_API_PORT.load"),
        "api_port() must read the actual bound port, not just env/8787: {api_port}"
    );
    assert!(api_port.contains("CLOSE_GUI_PORT"));

    let store = LIB_RS
        .find("ACTUAL_API_PORT.store(port")
        .expect("run() must publish the port returned by start_server");
    let window = LIB_RS
        .find("WebviewWindowBuilder::new")
        .expect("window builder missing");
    assert!(store < window, "the port must be stored before the window is built");
}

#[test]
fn last_window_closed_asks_the_server_only_once() {
    let body = function_block(LIB_RS, "fn on_last_window_closed(");
    let calls = body.matches("turn_running(").count();
    assert_eq!(
        calls, 1,
        "one close action must send exactly one /api/sessions/running request; found {calls}"
    );
    assert!(body.contains("turn_running={}"), "log line missing");
}

#[test]
fn fatal_startup_error_shows_a_native_dialog_and_keeps_crash_log() {
    let body = function_block(LIB_RS, "fn show_fatal(");
    assert!(body.contains("crash.log"), "crash.log marker must stay");
    assert!(
        body.contains("rfd::MessageDialog"),
        "a backend startup failure must show a user-visible dialog: {body}"
    );
    assert!(body.contains(".show()"), "the dialog must be shown");
    let run_body = function_block(LIB_RS, "pub fn run()");
    assert!(
        run_body.matches("show_fatal(").count() >= 2,
        "both boot failure branches must call show_fatal"
    );
}

#[test]
fn linux_terminal_table_and_comment_agree_on_tilix() {
    assert!(
        LIB_RS.contains("(\"tilix\", \"-e\")"),
        "tilix accepts -e/--command per tilix(1); the table entry must stay -e"
    );
    assert!(LIB_RS.contains("(\"gnome-terminal\", \"--\")"));
    assert!(
        !LIB_RS.contains("gnome-terminal and tilix want --") && !LIB_RS.contains("tilix wants --"),
        "the comment still claims tilix wants -- while the table (correctly) uses -e"
    );
    assert!(
        LIB_RS.contains("tilix(1)"),
        "the comment should document why tilix uses -e"
    );
}

#[test]
fn real_window_test_stays_documented_and_has_a_manual_entry_point() {
    let test_src = include_str!("v3_close_window.rs");
    assert_eq!(
        test_src.lines().filter(|line| line.starts_with("#[ignore")).count(),
        1,
        "the real-window test must keep exactly one documented #[ignore]"
    );
    assert!(
        test_src.contains("scripts/verify-close-window.sh"),
        "v3_close_window.rs must name the manual/script entry point"
    );
    let wrapper = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("scripts")
        .join("verify-close-window.sh");
    let body = fs::read_to_string(&wrapper)
        .unwrap_or_else(|e| panic!("missing {}: {e}", wrapper.display()));
    assert!(body.contains("--ignored"), "wrapper must run the ignored test explicitly");
    assert!(body.contains("-p close-app --test v3_close_window"));
}
