//! v5.3.1 - the LOCAL archive of oversized tool outputs.
//!
//! A tool that prints a lot must not push the whole text into the model's
//! context window. Close writes the full text to a file under the data
//! directory, keeps a summary plus the path in the conversation, and lets the
//! agent read the file back - without an approval prompt, because a read of
//! Close's own data directory is otherwise refused by the safety classifier.
//!
//! This suite exercises that whole path end to end with an isolated data
//! directory: archive, summary, read-back through the real `read_file`
//! tool, and the classifier that must NOT block the read.

use std::sync::{Mutex, OnceLock};

use close_core::compaction_engine::{CompactionEngine, CompactionSession, PRUNE_MARKER};
use close_core::provider::{ChatMessage, ModelToolCall};
use close_core::safety::{classify, RiskLevel};
use close_core::token_meter::RequestEnvelope;
use close_core::tool::ToolRegistry;
use close_core::tool_output_archive as archive;

/// Tests that change the process-wide sensitive-tool list run one at a time,
/// so one test clearing the list cannot race another test that set it.
static SENSITIVE_LOCK: Mutex<()> = Mutex::new(());

/// Point the data root at a throwaway directory.
///
/// The env vars are process-global, so they are set exactly once for the
/// whole test binary and every test in it sees the same data root.
fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("close-v531-tool-output-{pid}"));
        let data = base.join("data");
        let home = base.join("home");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("CLOSE_CODE_HOME", &home);
    });
}

/// A tool output big enough to be worth archiving.
fn large_output() -> String {
    let mut text = String::new();
    for index in 0..2_000 {
        text.push_str(&format!("output line {index}\n"));
    }
    text
}

#[test]
fn an_oversized_output_is_archived_and_can_be_read_back() {
    init_env();
    let registry = ToolRegistry::new();
    close_core::tools::register_builtins(&registry);
    assert!(
        registry.has("read_file"),
        "the registry must expose read_file"
    );

    let body = large_output();
    let reference = archive::archive("run_shell", "call-v531", &body).expect("archived");
    assert!(reference.path.exists(), "the archive file must be on disk");
    assert!(reference.path.starts_with(archive::archive_dir()));
    assert!(archive::is_archive_path(&reference.path));
    assert_eq!(reference.bytes, body.len());
    assert_eq!(reference.lines, body.lines().count());
    assert_eq!(reference.tool, "run_shell");
    assert_eq!(reference.call_id, "call-v531");

    // The conversation keeps a short summary that names the file and says
    // how to read it back.
    let summary = archive::summary(&reference);
    assert!(summary.contains(&reference.path.display().to_string()));
    assert!(summary.contains("read_file"));
    assert!(summary.contains("grep_files"));
    assert_eq!(summary.lines().count(), 1, "the summary is one line");

    // The classifier must not block the read-back.
    let path = reference.path.to_string_lossy().to_string();
    let read_args = serde_json::json!({ "path": path });
    assert_ne!(
        classify("read_file", &read_args, "."),
        RiskLevel::Blocked,
        "reading an archived tool output must not be blocked"
    );

    // And the read really works through the tool itself. A long file is
    // served as an outline unless a line range is asked for, so the read-back
    // asks for the first lines.
    let tool = registry.tool("read_file").expect("read_file tool");
    let output = tool
        .run(serde_json::json!({
            "path": path,
            "start_line": 1,
            "end_line": 5,
        }))
        .expect("read_file ran");
    assert!(
        output.contains("output line 0"),
        "the read-back must return the archived text: {}",
        &output[..output.len().min(300)]
    );
    assert!(output.contains("output line 4"));

    // The archive helper can slice the file line-wise.
    let slice = archive::read_lines(&reference.path, 10, 5).unwrap();
    assert_eq!(slice.lines().count(), 5);
    assert!(slice.contains("output line 10"));
}

#[test]
fn writing_to_the_archive_stays_blocked() {
    init_env();
    let body = large_output();
    let reference = archive::archive("run_shell", "call-v531-write", &body).expect("archived");
    let path = reference.path.to_string_lossy().to_string();
    let write_args = serde_json::json!({ "path": path, "content": "x" });
    assert_eq!(
        classify("write_file", &write_args, "."),
        RiskLevel::Blocked,
        "the archive is Close's own bookkeeping and must stay unwritable"
    );
}

/// v5.3.1: the compaction pruner drops the middle of an oversized tool
/// result; the dropped text is archived on disk and the transcript gets the
/// archive reference next to the prune marker, so the agent can read it back.
#[test]
fn a_pruned_tool_result_is_archived_and_referenced() {
    init_env();
    let _sensitive = SENSITIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    archive::set_archive_enabled(true);
    archive::set_min_bytes(16_384);
    archive::set_sensitive_tools(&[]);

    let dir = archive::archive_dir();

    let hdr = RequestEnvelope::new("deepseek", "deepseek-chat");
    let mut s = CompactionSession::new();
    s.append_system(ChatMessage::system("SYS"));
    s.append_request_header(hdr);
    s.append_user(ChatMessage::user("inspect the log"), vec![]);
    let call = ChatMessage::assistant_with_tools(
        "calling tool",
        vec![ModelToolCall {
            id: "c1".into(),
            name: "run_shell".into(),
            arguments: serde_json::json!({ "command": "cat big.log" }),
            signature: None,
        }],
    );
    s.append_assistant(1, 1, call, None);
    let body = "z".repeat(20_000);
    s.append_tool(ChatMessage::tool("c1", "run_shell", body), vec![]);

    let engine = CompactionEngine::default_engine();
    let result = engine.prune_tool_results(&mut s).expect("prune");
    assert_eq!(result.pruned.len(), 1, "the large result must be pruned");
    let content = &s.surface()[3].message.content;
    assert!(content.contains(PRUNE_MARKER), "the prune marker stays");
    assert!(
        content.contains("[tool output archived"),
        "the transcript must carry the archive reference: {content}"
    );

    // Other tests in this binary archive under their own call ids, so the
    // file of THIS call is selected by its stable name prefix.
    let added: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("run_shell-c1-"))
        .collect();
    assert_eq!(added.len(), 1, "exactly one archive file for this call: {added:?}");
    let path = dir.join(&added[0]);
    assert!(
        content.contains(&path.display().to_string()),
        "the transcript must name the archived file: {content}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().len(),
        20_000,
        "the archive keeps the full text"
    );
    // Reading the archived file back through the safety classifier is
    // allowed; mutating it stays blocked.
    let read_args = serde_json::json!({ "path": path.to_string_lossy() });
    assert_ne!(classify("read_file", &read_args, "."), RiskLevel::Blocked);
    let grep_args = serde_json::json!({
        "path": path.to_string_lossy(),
        "pattern": "zzz"
    });
    assert_ne!(classify("grep_files", &grep_args, "."), RiskLevel::Blocked);
    assert_eq!(
        classify("write_file", &read_args, "."),
        RiskLevel::Blocked
    );
    assert_eq!(
        classify("delete_file", &read_args, "."),
        RiskLevel::Blocked
    );
    // Other parts of the data directory stay blocked even for reads.
    let journal = serde_json::json!({
        "path": close_core::journal::journal_dir("t").to_string_lossy()
    });
    assert_eq!(classify("read_file", &journal, "."), RiskLevel::Blocked);
}

/// v5.3.1: an oversized LIVE tool output is truncated to a head/tail preview
/// and its full text lands in the readable local archive, so the reference in
/// the preview points at a file the agent can actually read back.
#[test]
fn a_truncated_live_output_is_archived_readably() {
    init_env();
    let _sensitive = SENSITIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    archive::set_archive_enabled(true);
    archive::set_sensitive_tools(&[]);
    let mut big = String::new();
    for index in 0..2_500 {
        big.push_str(&format!("live line {index}\n"));
    }
    let call_id = "call-v531-live";
    let out = close_core::journal::maybe_truncate_output_for("run_shell", &big, call_id);
    assert!(out.contains("[Truncated:"), "must be marked truncated: {out}");
    let archive_file = std::fs::read_dir(archive::archive_dir())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("run_shell-call-v531-live-"))
                .unwrap_or(false)
        })
        .expect("the live output must be archived");
    assert!(
        out.contains(&archive_file.display().to_string()),
        "the preview must name the readable archive: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&archive_file).unwrap(),
        big,
        "the archive holds the full text"
    );
    // The archived file reads back through the real tool and is not blocked.
    let registry = ToolRegistry::new();
    close_core::tools::register_builtins(&registry);
    let read = registry
        .tool("read_file")
        .expect("read_file")
        .run(serde_json::json!({
            "path": archive_file.to_string_lossy(),
            "start_line": 1,
            "end_line": 3
        }))
        .expect("read_file must reach the archive");
    assert!(read.contains("live line 0"), "{read}");
}

/// v5.3.1: a tool marked sensitive is never written to disk by the live
/// truncation path either: not to the archive and not to truncations.
#[test]
fn a_sensitive_tool_is_truncated_without_writing_anything() {
    init_env();
    let _sensitive = SENSITIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    archive::set_archive_enabled(true);
    archive::set_sensitive_tools(&["unit_test_sensitive_live".to_string()]);
    let mut big = String::new();
    for index in 0..2_500 {
        big.push_str(&format!("secret line {index}\n"));
    }
    let call_id = "call-v531-sensitive";
    let out = close_core::journal::maybe_truncate_output_for("unit_test_sensitive_live", &big, call_id);
    assert!(
        out.contains("marked sensitive"),
        "the preview must say nothing was written: {out}"
    );
    assert!(out.contains("secret line 0"), "the preview still shows the head");
    let truncations = close_core::journal::truncations_dir().join(format!("{call_id}.txt"));
    assert!(!truncations.exists(), "a sensitive output must not be saved");
    let archived = archive::archive_dir().exists()
        && std::fs::read_dir(archive::archive_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("unit_test_sensitive_live-")
            });
    assert!(!archived, "a sensitive output must not be archived");
    archive::set_sensitive_tools(&[]);
}

#[test]
fn the_same_output_is_archived_once() {
    init_env();
    let body = large_output();
    let first = archive::archive("run_shell", "call-v531-dedup", &body).expect("archived");
    let second = archive::archive("run_shell", "call-v531-dedup", &body).expect("archived");
    assert_eq!(first.path, second.path);
    assert_eq!(first.sha256, second.sha256);
}
