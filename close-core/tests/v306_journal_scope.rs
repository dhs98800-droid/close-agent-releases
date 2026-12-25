//! v3.0.6 (D-01 / D-02) - the change ledger, proved through a REAL turn.
//!
//! The 3.0.5 ledger derived its scope from tool argument names, so a call that
//! has no "path" argument recorded nothing:
//!
//!   * D-01: apply_patch changed a file, the turn recorded no file change, and
//!     the settle step downgraded the outcome to NeedsInput with "没有文件改动"
//!     - while the tool card showed no +N/-M and the review view showed nothing.
//!     write_file was fine only because its argument happens to be named path.
//!   * D-02: run_shell changed a file in a subdirectory and the journal never
//!     heard about it (undo answered "no undoable change found"), while a file
//!     that merely APPEARED in the root during the call window - produced by
//!     something else entirely - was recorded as created and then DELETED by
//!     undo.
//!
//! These tests drive the real Agent loop against a loopback OpenAI-compatible
//! endpoint that emits a scripted SSE stream (the same shape the product sees
//! from any real provider), in an isolated data dir, on a temp workspace. The
//! assertions are on what the product actually did: the settled terminal, the
//! journal manifest (the review view reads it), the per-call file-change
//! callback (the tool card reads it), and the files on disk after undo.
//!
//! No real provider, no network, no key.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::journal;
use close_core::openai_provider::{OpenAIConfig, OpenAIProvider};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;
use close_core::turn_outcome::Terminal;
use serde_json::{json, Value};

/// The data dir, the sandbox workspace and the journal task session are
/// process-global, so these tests must not overlap.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// One scripted model reply.
#[derive(Clone)]
enum Script {
    Call { name: String, args: Value },
    Say { text: String },
}

fn call(name: &str, args: Value) -> Script {
    Script::Call { name: name.to_string(), args }
}

fn say(text: &str) -> Script {
    Script::Say { text: text.to_string() }
}

/// A loopback OpenAI-compatible endpoint that answers with SSE, the wire a real
/// provider uses. Reply n is script[n]; past the end it says [DONE].
struct Stub {
    base: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

impl Stub {
    fn start(script: Vec<Script>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else { break };
                let mut raw = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let split = raw
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(0);
                let body: Value = serde_json::from_slice(&raw[split..]).unwrap_or(Value::Null);
                let n = {
                    let mut guard = seen.lock().unwrap();
                    guard.push(body);
                    guard.len() - 1
                };
                let step = script.get(n).cloned().unwrap_or_else(|| say("[DONE]"));
                let sse = sse_for(&step, n);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(sse.as_bytes());
                let _ = stream.flush();
            }
        });
        Stub { base: format!("http://127.0.0.1:{port}"), bodies }
    }

    fn provider(&self) -> OpenAIProvider {
        OpenAIProvider::new(OpenAIConfig {
            id: "stub".into(),
            base_url: self.base.clone(),
            api_key: Some("test-key".to_string()),
            model: "stub-model".into(),
            timeout_secs: 30,
            max_retries: 0, extra_headers: Vec::new() })
        .expect("provider")
    }
}

fn sse_for(step: &Script, n: usize) -> String {
    match step {
        Script::Call { name, args } => {
            let arg_text = serde_json::to_string(args).expect("args json");
            let delta = json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": format!("call_{n}"),
                            "type": "function",
                            "function": { "name": name, "arguments": arg_text }
                        }]
                    }
                }]
            });
            let finish = json!({
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }]
            });
            format!("data: {delta}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
        }
        Script::Say { text } => {
            let delta = json!({ "choices": [{ "index": 0, "delta": { "content": text } }] });
            let finish = json!({
                "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
            });
            format!("data: {delta}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
        }
    }
}

struct Ran {
    terminal: Terminal,
    downgrade: Option<String>,
    /// What the TOOL CARD was told, per call: (tool, changes).
    cards: Vec<(String, Vec<journal::FileChange>)>,
}

fn run_turn(ws: &std::path::Path, task: &str, script: Vec<Script>) -> Ran {
    let stub = Stub::start(script);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register_boxed(Box::new(stub.provider()));
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    register_builtins(&tools.read());

    let cards: Arc<Mutex<Vec<(String, Vec<journal::FileChange>)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&cards);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            max_steps: 8,
            max_idle_rounds: 2,
            provider_id: "stub".into(),
            wire_api: "openai".into(),
            cwd: ws.to_string_lossy().to_string(),
            task_id: task.to_string(),
            session_id: "v306-journal".into(),
            journal_enabled: true,
            intercept: close_core::intercept::InterceptMode::Off,
            ..Default::default()
        },
    )
    .with_tool_file_changes(move |_call_id, name, _args, changes| {
        sink.lock().unwrap().push((name.to_string(), changes.to_vec()));
    });

    let outcome = agent.run("change the file, then report").expect("the turn runs");
    let cards = cards.lock().unwrap().clone();
    Ran { terminal: outcome.terminal, downgrade: outcome.downgrade_reason, cards }
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close-v306-journal-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).expect("workspace");
    dir
}

// ===========================================================================
// D-01: apply_patch changes a file -> the turn records it and settles Done.
// ===========================================================================

#[test]
fn apply_patch_on_a_file_in_a_subdirectory_is_recorded_and_settles_done() {
    let _g = serial();
    let ws = scratch("d01");
    std::env::set_var("CLOSE_CODE_DATA_DIR", ws.join("data"));
    std::fs::write(ws.join("sub").join("lib.rs"), "fn one() {}\nfn keep() {}\n").unwrap();

    let patch = concat!(
        "*** Begin Patch\n",
        "*** Update File: sub/lib.rs\n",
        "@@ fn one() {}\n",
        "-fn one() {}\n",
        "+fn one() { changed(); }\n",
        " fn keep() {}\n",
        "*** End Patch"
    );
    let ran = run_turn(
        &ws,
        "task-d01",
        vec![
            call("read_file", json!({ "path": "sub/lib.rs" })),
            call("apply_patch", json!({ "patch": patch })),
            // The read-back is the verification half of the evidence.
            call("read_file", json!({ "path": "sub/lib.rs" })),
            say("[DONE]"),
        ],
    );

    assert_eq!(
        ran.terminal,
        Terminal::Done,
        "D-01: a patch that landed must settle Done, not NeedsInput (downgrade: {:?})",
        ran.downgrade
    );
    assert!(ran.downgrade.is_none(), "no downgrade reason: {:?}", ran.downgrade);

    // The ledger: the file is there, with a REAL line count and a provenance.
    let m = journal::load_manifest("task-d01").expect("manifest");
    let change = m
        .changes
        .iter()
        .find(|c| c.path.ends_with("sub/lib.rs"))
        .unwrap_or_else(|| panic!("D-01: sub/lib.rs missing from the ledger: {:?}", m.changes));
    assert_eq!(change.kind, "modified");
    assert_eq!(change.provenance(), "declared");
    assert_eq!(change.added, Some(1), "one added line: {change:?}");
    assert_eq!(change.removed, Some(1), "one removed line: {change:?}");

    // The tool card: the same numbers must reach it, or the row shows "?".
    let card = ran
        .cards
        .iter()
        .find(|(name, _)| name == "apply_patch")
        .map(|(_, changes)| changes.clone())
        .expect("the card callback fired for apply_patch");
    let on_card = card
        .iter()
        .find(|c| c.path.ends_with("sub/lib.rs"))
        .unwrap_or_else(|| panic!("D-01: the card saw no change: {card:?}"));
    assert_eq!((on_card.added, on_card.removed), (Some(1), Some(1)));

    // The review view reads recent manifests, not the in-memory state.
    let recent = journal::list_recent_manifests(8);
    let reviewed = recent
        .iter()
        .flat_map(|m| m.changes.iter())
        .find(|c| c.path.ends_with("sub/lib.rs"))
        .expect("the review view must list the change");
    assert!(reviewed.added.unwrap_or(0) > 0, "with a line count: {reviewed:?}");

    assert_eq!(
        std::fs::read_to_string(ws.join("sub/lib.rs")).unwrap(),
        "fn one() { changed(); }\nfn keep() {}\n"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

// ===========================================================================
// D-02a: run_shell writes in a subdirectory -> undo restores exactly that.
// ===========================================================================

#[cfg(unix)]

#[test]
fn run_shell_creating_a_file_in_a_subdirectory_is_undone_exactly() {
    let _g = serial();
    let ws = scratch("d02a");
    std::env::set_var("CLOSE_CODE_DATA_DIR", ws.join("data"));

    let ran = run_turn(
        &ws,
        "task-d02a",
        vec![
            call(
                "run_shell",
                json!({ "command": "printf hello > new.txt", "dir": "sub" }),
            ),
            say("[DONE]"),
        ],
    );
    assert!(
        ws.join("sub").join("new.txt").is_file(),
        "the command must really have written the file"
    );

    // The ledger has it: this is the half that used to be missing entirely
    // ("undo said there was no such record").
    let m = journal::load_manifest("task-d02a").expect("manifest");
    let change = m
        .changes
        .iter()
        .find(|c| c.path.ends_with("sub/new.txt"))
        .unwrap_or_else(|| panic!("D-02a: sub/new.txt missing from the ledger: {:?}", m.changes));
    assert_eq!(change.kind, "created");
    // v3.0.6 (D-02): a command cannot DECLARE a path (it is an arbitrary
    // program), so this entry comes from the OBSERVED channel: a complete
    // baseline of the directory the command runs in, a delta inside the window,
    // and a recorded content hash that undo re-checks before deleting. Calling it
    // "declared" would mean the journal guessed from the command line - which is
    // exactly what this design refuses to do.
    assert_eq!(
        change.provenance(),
        "observed",
        "a watched creation inside the command working dir: {change:?}"
    );
    assert!(change.content_hash.is_some(), "the guard hash is recorded: {change:?}");

    // And undo restores exactly that one place.
    let summary = journal::apply_undo("task-d02a").expect("undo runs");
    assert!(
        !ws.join("sub").join("new.txt").exists(),
        "D-02a: undo must remove the file the command created ({summary})"
    );
    assert!(ws.join("sub").is_dir(), "undo must not remove the directory itself");
    println!("[D-02a] terminal={:?} summary={summary}", ran.terminal);
    let _ = std::fs::remove_dir_all(&ws);
}

// ===========================================================================
// D-02 residual: the command runs in the ROOT, and something else writes there.
// ===========================================================================

/// The boundary this design RELIES on, pinned from the other side.
///
/// When the command runs in the workspace root, the root IS its attribution
/// scope, and a file produced there during the window by something else is
/// indistinguishable from the command own output: same directory, same window,
/// complete baseline. ADR-0002 accepts that residual risk. This test exists so
/// the behaviour cannot change silently: it records the file, undo removes it,
/// and the summary NAMES what was removed on observed provenance so the user can
/// see it and restore it from trash if it was not the command doing.
#[cfg(unix)]
#[test]
fn a_foreign_file_created_in_the_command_directory_is_reported() {
    let _g = serial();
    let ws = scratch("d02-residual");
    std::env::set_var("CLOSE_CODE_DATA_DIR", ws.join("data"));

    let root = ws.clone();
    let foreign = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::write(root.join("Cargo.lock"), "# produced elsewhere\n").expect("foreign write");
        root.join("Cargo.lock")
    });

    let _ran = run_turn(
        &ws,
        "task-d02-residual",
        vec![
            call(
                "run_shell",
                json!({ "command": "printf hi > own.txt; sleep 0.6" }),
            ),
            say("[DONE]"),
        ],
    );
    let foreign_path = foreign.join().expect("the foreign thread finished");
    assert!(foreign_path.exists(), "the foreign file exists before undo");

    let m = journal::load_manifest("task-d02-residual").expect("manifest");
    let lock = m
        .changes
        .iter()
        .find(|c| c.path.ends_with("Cargo.lock"))
        .expect("ACCEPTED RESIDUAL: a file in the command directory is indistinguishable");
    assert_eq!(lock.kind, "created");
    assert_eq!(lock.provenance(), "observed");
    assert!(lock.content_hash.is_some(), "with the hash undo will re-check: {lock:?}");

    let summary = journal::apply_undo("task-d02-residual").expect("undo runs");
    assert!(
        !foreign_path.exists(),
        "documented behaviour at root scope: the observed creation is removed ({summary})"
    );
    assert!(
        summary.contains("按指纹删除"),
        "and the user is TOLD which file went and why: {summary}"
    );
    assert!(summary.contains("Cargo.lock"), "named in the summary: {summary}");
    let _ = std::fs::remove_dir_all(&ws);
}
// ===========================================================================
// D-02b: a file produced ELSEWHERE in the root must survive undo.
// ===========================================================================

#[cfg(unix)]

#[test]
fn undo_never_deletes_a_root_file_the_command_did_not_create() {
    let _g = serial();
    let ws = scratch("d02b");
    std::env::set_var("CLOSE_CODE_DATA_DIR", ws.join("data"));

    // The foreign file appears INSIDE the call window, in the workspace root,
    // produced by something that is not the agent (an editor, a background
    // build, another session). This is exactly the shape that used to end with
    // undo deleting a file the agent never made.
    let root = ws.clone();
    let foreign = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        std::fs::write(root.join("Cargo.lock"), "# produced elsewhere\n").expect("foreign write");
        root.join("Cargo.lock")
    });

    let ran = run_turn(
        &ws,
        "task-d02b",
        vec![
            call(
                "run_shell",
                json!({ "command": "printf hi > new2.txt; sleep 0.6", "dir": "sub" }),
            ),
            say("[DONE]"),
        ],
    );
    let foreign_path = foreign.join().expect("the foreign thread finished");
    assert!(foreign_path.exists(), "the foreign file exists before undo");
    assert!(
        ws.join("sub").join("new2.txt").is_file(),
        "the command wrote inside its own directory"
    );

    // The ledger watched the command directory and recorded ITS file.
    let m = journal::load_manifest("task-d02b").expect("manifest");
    assert!(
        m.changes.iter().any(|c| c.path.ends_with("sub/new2.txt")),
        "D-02b: the change inside the command dir must be recorded: {:?}",
        m.changes
    );
    // It never claimed the root file: that file is outside the command scope.
    assert!(
        !m.changes.iter().any(|c| c.path.ends_with("Cargo.lock")),
        "D-02b: a file produced elsewhere must never enter the ledger: {:?}",
        m.changes
    );

    let summary = journal::apply_undo("task-d02b").expect("undo runs");
    assert!(
        foreign_path.exists(),
        "D-02b: undo DELETED a file the agent did not create ({summary})"
    );
    assert_eq!(
        std::fs::read_to_string(&foreign_path).unwrap(),
        "# produced elsewhere\n"
    );
    assert!(!ws.join("sub").join("new2.txt").exists(), "the real change is undone");
    println!("[D-02b] terminal={:?} summary={summary}", ran.terminal);
    let _ = std::fs::remove_dir_all(&ws);
}
