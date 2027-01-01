//! v5.3.1 - the four local core features, end to end on the public seams.
//!
//! * T03: the MCP tool pool is disclosed by BUDGET (small pool inlined, big
//!   pool withheld and reachable through mcp_invoke).
//! * T10: a session can enter and leave a git worktree it can see, and
//!   nothing is ever merged for it.
//! * T11: a sub-agent tree can be listed, steered, waited for and stopped.
//!
//! These are integration tests on purpose: they drive the tools the model
//! calls, not the internals behind them.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use close_core::tool::{Tool, ToolRegistry};
use close_core::tools::mcp_disclosure::{
    self, DisclosureMode, McpDisclosurePolicy, DEFAULT_DEFER_BUDGET_TOKENS,
};
use close_core::tools::mcp_registry::McpToolMeta;
use close_core::tools::mcp_invoke::McpInvokeTool;
use close_core::tools::register_builtins;
use close_core::tools::subagent_control::{
    InterruptAgentTool, ListAgentsTool, SendMessageTool, WaitAgentTool,
};
use close_core::tools::worktree_tools::{EnterWorktreeTool, ExitWorktreeTool};
use serde_json::json;

/// The docs cache is process-wide, so every test that registers tools holds
/// this lock.
static CACHE_LOCK: Mutex<()> = Mutex::new(());

/// The data directory is process-wide (the task-session mapping persists
/// under it), so the tests that touch it are serialised and use their own
/// temp root.
static DATA_LOCK: Mutex<()> = Mutex::new(());

fn cache_guard() -> MutexGuard<'static, ()> {
    CACHE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Point the data root at a fresh temp directory for the duration of a test.
struct DataDir {
    _guard: MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
}

impl DataDir {
    fn new() -> Self {
        let guard = DATA_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().expect("tempdir");
        std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
        Self { _guard: guard, dir }
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        std::env::remove_var("CLOSE_CODE_DATA_DIR");
    }
}

/// One hermetic worktree-test scope: an isolated data root, a UNIQUE task id
/// and a UNIQUE session id.
///
/// The worktree tools read the calling conversation from the journal's
/// task -> session mapping. Without a unique mapping every test would share
/// the empty session bucket, and one test entering a worktree would leak
/// that state into the next (or into a test running in parallel). The guard
/// drops both the journal mapping and the session's worktree pointer when
/// the test ends, even on panic.
struct WorktreeScope {
    _data: DataDir,
    _task: close_core::journal::TaskIdGuard,
    task: String,
    session: String,
}

impl WorktreeScope {
    fn new(tag: &str) -> Self {
        let data = DataDir::new();
        let task = format!("v531-wt-task-{tag}");
        let session = format!("v531-wt-session-{tag}");
        close_core::journal::set_task_session(&task, &session);
        let task_guard = close_core::journal::enter_task(&task);
        Self {
            _data: data,
            _task: task_guard,
            task,
            session,
        }
    }

    fn session(&self) -> &str {
        &self.session
    }
}

impl Drop for WorktreeScope {
    fn drop(&mut self) {
        close_core::session_worktree::leave(&self.session);
        close_core::journal::forget_task_session(&self.task);
    }
}

/// A registry with the built-ins registered.
fn registry() -> ToolRegistry {
    let registry = ToolRegistry::new();
    register_builtins(&registry);
    registry
}

/// Install a disclosure policy for one test and restore the old one after.
struct Policy {
    old: McpDisclosurePolicy,
}

impl Policy {
    fn install(policy: McpDisclosurePolicy) -> Self {
        let old = mcp_disclosure::policy();
        mcp_disclosure::set_policy(policy);
        Self { old }
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        mcp_disclosure::set_policy(self.old.clone());
    }
}

/// Register one MCP server with `count` tools.
fn register_server(registry: &ToolRegistry, server: &str, count: usize) {
    let tools: Vec<McpToolMeta> = (0..count)
        .map(|i| {
            McpToolMeta::new(
                format!("tool_{i}"),
                format!(
                    "A long description that costs a lot of tokens to send on every \
                     single request, which is exactly the cost the disclosure budget \
                     is meant to measure. Tool number {i}. \
                     {}",
                    "padding ".repeat(40)
                ),
                json!({ "type": "object", "properties": {} }),
            )
        })
        .collect();
    close_core::tools::register_mcp_from_config(
        registry,
        &[close_core::tools::McpServerTools::new(server, tools)],
    );
}

// ===== T03: budget-driven MCP disclosure =====

#[test]
fn a_small_mcp_pool_is_inlined_into_the_model_surface() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy::default());
    let registry = registry();
    register_server(&registry, "small", 2);

    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert!(
        names.iter().any(|n| n.starts_with("mcp__small__")),
        "a small pool must be inlined: {names:?}"
    );
}

#[test]
fn a_pool_over_the_budget_is_withheld_but_stays_reachable() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy::default());
    let registry = registry();
    // 400 padded tools are far over the 10_000 token default budget.
    register_server(&registry, "big", 400);

    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert!(
        !names.iter().any(|n| n.starts_with("mcp__big__")),
        "an over-budget pool must be withheld: {names:?}"
    );
    assert!(
        registry.has("mcp__big__tool_0"),
        "the tool stays registered and callable"
    );
    assert!(
        registry
            .specs_all()
            .iter()
            .any(|s| s.name == "mcp__big__tool_0"),
        "the tool stays auditable"
    );
}

#[test]
fn the_budget_is_the_smaller_of_the_absolute_and_the_window_share() {
    let mut policy = McpDisclosurePolicy::default();
    assert_eq!(policy.budget_tokens, DEFAULT_DEFER_BUDGET_TOKENS);
    assert_eq!(policy.threshold_pct, 0.15);
    policy.context_window = 10_000;
    assert_eq!(policy.threshold_tokens(), 1_500);
    policy.context_window = 1_000_000;
    assert_eq!(policy.threshold_tokens(), DEFAULT_DEFER_BUDGET_TOKENS);
}

#[test]
fn an_explicit_budget_withholds_a_pool_that_fits_the_default() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy {
        mode: DisclosureMode::Auto,
        budget_tokens: 1,
        ..McpDisclosurePolicy::default()
    });
    let registry = registry();
    register_server(&registry, "tight", 2);

    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert!(
        !names.iter().any(|n| n.starts_with("mcp__tight__")),
        "the configured budget must win: {names:?}"
    );
}

#[test]
fn a_pinned_tool_stays_inline_over_the_budget() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy {
        mode: DisclosureMode::Auto,
        budget_tokens: 1,
        inline_names: vec!["tool_0".to_string()],
        ..McpDisclosurePolicy::default()
    });
    let registry = registry();
    register_server(&registry, "pinned", 3);

    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert!(
        names.iter().any(|n| n == "mcp__pinned__tool_0"),
        "a pinned tool stays inline: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "mcp__pinned__tool_1"),
        "the rest of the pool stays withheld: {names:?}"
    );
}

#[test]
fn the_config_mode_overrides_the_budget() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy {
        mode: DisclosureMode::Inline,
        ..McpDisclosurePolicy::default()
    });
    let registry = registry();
    register_server(&registry, "forced", 200);
    let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    assert!(
        names.iter().filter(|n| n.starts_with("mcp__forced__")).count() == 200,
        "inline mode inlines the whole pool"
    );
}

#[test]
fn mcp_invoke_reaches_a_withheld_tool() {
    let _guard = cache_guard();
    let _policy = Policy::install(McpDisclosurePolicy {
        mode: DisclosureMode::Defer,
        ..McpDisclosurePolicy::default()
    });
    let registry = registry();
    register_server(&registry, "demo", 1);
    assert!(
        !registry
            .specs()
            .iter()
            .any(|s| s.name == "mcp__demo__tool_0"),
        "defer mode withholds the pool"
    );

    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink = calls.clone();
    close_core::tools::mcp_registry::bind_mcp_executor(
        "demo",
        std::sync::Arc::new(move |tool: &str, _args: serde_json::Value| {
            sink.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(tool.to_string());
            Ok("executor said hello".to_string())
        }),
    );

    let out = McpInvokeTool
        .run(json!({ "tool": "mcp__demo__tool_0" }))
        .expect("the call must succeed");
    assert!(out.contains("executor said hello"), "{out}");
    assert_eq!(
        calls.lock().unwrap_or_else(|e| e.into_inner()).clone(),
        vec!["tool_0".to_string()],
        "the server-side name must be sent back"
    );
}

#[test]
fn mcp_invoke_refuses_an_unknown_tool_and_an_ambiguous_one() {
    let _guard = cache_guard();
    let registry = registry();
    register_server(&registry, "one", 1);
    register_server(&registry, "two", 1);

    let err = McpInvokeTool
        .run(json!({ "tool": "mcp__nope__missing" }))
        .expect_err("must refuse");
    assert!(err.to_string().contains("unknown MCP tool"), "{err}");

    // A bare name that two servers use is ambiguous and must not be guessed.
    let err = McpInvokeTool
        .run(json!({ "tool": "tool_0" }))
        .expect_err("must refuse");
    assert!(err.to_string().contains("ambiguous"), "{err}");
}

// ===== T10: the user-visible git worktree =====

/// A tiny git repository with one commit.
fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "Close Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Close Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q", "-b", "main"]);
    std::fs::write(dir.path().join("README.md"), "hello\n").expect("write");
    run(&["add", "README.md"]);
    run(&["commit", "-q", "-m", "initial"]);
    dir
}

#[test]
fn a_session_can_enter_and_leave_a_worktree_it_can_see() {
    let scope = WorktreeScope::new("enter-leave");
    let repo = git_repo();
    let _cwd = close_core::tools::use_skill::ToolCwdGuard::install(repo.path().to_path_buf());

    let out = EnterWorktreeTool
        .run(json!({ "name": "feature-x" }))
        .expect("entering must work");
    assert!(out.contains("Entered the worktree"), "{out}");

    let session = close_core::session_worktree::current(scope.session())
        .expect("the session must be in a worktree");
    assert!(session.path.ends_with("feature-x"), "{:?}", session.path);
    assert!(session.branch.contains("feature-x"), "{}", session.branch);

    // The session's tools now resolve inside the worktree.
    let cwd = close_core::session_worktree::effective_cwd(scope.session(), repo.path());
    assert_eq!(cwd, session.path);

    // The worktree is a WORKABLE workspace: it must not sit under the Close
    // data directory, whose contents the safety classifier and the sandbox
    // refuse to every tool. A file inside it classifies Low and the sandbox
    // allows writes to it.
    assert!(
        !session.path.starts_with(close_core::journal::data_root()),
        "the worktree must not live under the data directory"
    );
    let note = session.path.join("note.txt");
    let write_args = json!({
        "path": note.to_string_lossy(),
        "content": "hello from the worktree"
    });
    assert_ne!(
        close_core::safety::classify(
            "write_file",
            &write_args,
            &session.path.to_string_lossy()
        ),
        close_core::safety::RiskLevel::Blocked,
        "writing inside the session worktree must not be blocked"
    );
    let policy = close_core::sandbox::Policy::new(
        close_core::sandbox::SandboxMode::Workspace,
        &session.path,
    );
    assert!(
        policy.check_write(&note).is_ok(),
        "the workspace sandbox must allow writing inside the worktree"
    );
    assert!(
        policy.check_read(&note).is_ok(),
        "the workspace sandbox must allow reading inside the worktree"
    );

    // git knows about the worktree.
    let listed = close_core::worktree::list(repo.path()).expect("list");
    assert_eq!(listed.len(), 2, "the main checkout plus the worktree");

    let out = ExitWorktreeTool.run(json!({})).expect("leaving must work");
    assert!(out.contains("Left the worktree"), "{out}");
    assert!(close_core::session_worktree::current(scope.session()).is_none());
    assert_eq!(
        close_core::session_worktree::effective_cwd(scope.session(), repo.path()),
        repo.path(),
        "the session is back in its own checkout"
    );

    // Nothing was merged: the main checkout still has exactly one commit and
    // the file is unchanged.
    let head = std::process::Command::new("git")
        .args(["rev-list", "--count", "HEAD"])
        .current_dir(repo.path())
        .output()
        .expect("git must run");
    let count = String::from_utf8_lossy(&head.stdout).trim().to_string();
    assert_eq!(count, "1", "leaving must never merge");
    let readme = std::fs::read_to_string(repo.path().join("README.md")).expect("read");
    assert_eq!(readme, "hello\n");
}

#[test]
fn entering_the_same_worktree_twice_reuses_it() {
    let scope = WorktreeScope::new("reuse");
    let repo = git_repo();
    let _cwd = close_core::tools::use_skill::ToolCwdGuard::install(repo.path().to_path_buf());

    EnterWorktreeTool
        .run(json!({ "name": "reuse-me" }))
        .expect("first enter");
    let first = close_core::session_worktree::current(scope.session()).expect("session");
    ExitWorktreeTool.run(json!({})).expect("leave");

    EnterWorktreeTool
        .run(json!({ "name": "reuse-me" }))
        .expect("second enter");
    let second = close_core::session_worktree::current(scope.session()).expect("session");
    assert_eq!(first.path, second.path);
    assert_eq!(
        close_core::worktree::list(repo.path()).expect("list").len(),
        2,
        "the worktree is reused, not recreated"
    );
    ExitWorktreeTool.run(json!({})).expect("leave again");
    assert!(close_core::session_worktree::current(scope.session()).is_none());
}

#[test]
fn entering_without_a_name_is_refused() {
    let err = EnterWorktreeTool.run(json!({})).expect_err("must refuse");
    assert!(err.to_string().contains("name"), "{err}");
}

#[test]
fn leaving_a_session_that_is_not_in_a_worktree_is_a_no_op() {
    // A UNIQUE session that is not in a worktree: other tests can never leave
    // one behind under this id.
    let scope = WorktreeScope::new("noop");
    close_core::session_worktree::leave(scope.session());
    let out = ExitWorktreeTool.run(json!({})).expect("must not fail");
    assert!(out.contains("not in a worktree"), "{out}");
}

// ===== T11: the sub-agent control tools =====

/// Register a child the way the spawn machinery does.
fn register_child(task_id: &str) -> close_core::subagent_registry::SubagentEntry {
    close_core::subagent_registry::register(
        task_id,
        "parent-task",
        "explore the repository",
        "session-1",
        close_core::subagent_registry::new_inbox(),
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::sync::Arc::new(|message: &str| Ok(format!("restarted: {message}"))),
    )
}

#[test]
fn a_child_is_listed_with_its_id_and_status() {
    let child = register_child("childA-0001");
    let out = ListAgentsTool.run(json!({})).expect("must render");
    assert!(out.contains(&child.id), "{out}");
    assert!(out.contains("explore the repository"), "{out}");
    assert!(out.contains("running"), "{out}");
}

#[test]
fn a_message_reaches_a_running_child() {
    let child = register_child("childB-0002");
    let out = SendMessageTool
        .run(json!({ "agent": child.id, "message": "look at the parser" }))
        .expect("must deliver");
    assert!(out.contains("next step"), "{out}");
    assert_eq!(child.inbox.next_step().len(), 1);
}

#[test]
fn a_message_to_a_finished_child_starts_a_new_round() {
    let child = register_child("childC-0003");
    close_core::subagent_registry::finish(&child.id, &Ok("done".to_string()));
    let out = SendMessageTool
        .run(json!({ "agent": child.id, "message": "and now this" }))
        .expect("must deliver");
    assert!(out.contains("new round"), "{out}");
}

#[test]
fn waiting_returns_what_the_child_reported() {
    let child = register_child("childD-0004");
    child.replies.push("the answer is 42".to_string());
    let out = WaitAgentTool
        .run(json!({ "agent": child.id, "timeout_secs": 1 }))
        .expect("must wait");
    assert!(out.contains("the answer is 42"), "{out}");
}

#[test]
fn waiting_on_a_finished_child_returns_its_result() {
    let child = register_child("childE-0005");
    close_core::subagent_registry::finish(&child.id, &Ok("the summary".to_string()));
    let out = WaitAgentTool
        .run(json!({ "agent": child.id, "timeout_secs": 1 }))
        .expect("must wait");
    assert!(out.contains("the summary"), "{out}");
}

#[test]
fn interrupting_a_child_asks_it_to_stop() {
    let child = register_child("childF-0006");
    let out = InterruptAgentTool
        .run(json!({ "agent": child.id }))
        .expect("must interrupt");
    assert!(out.contains("interrupted"), "{out}");
    assert!(child.cancel.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        close_core::subagent_registry::status_of(&child.id),
        close_core::subagent_registry::AgentStatus::Interrupted
    );
}

#[test]
fn an_unknown_child_is_refused_with_the_known_ids() {
    // Register a child FIRST: the registry is process-wide and may be empty
    // when this test runs alone, and the empty-registry message names no ids.
    let child = register_child("childUnknown-0008");
    let err = SendMessageTool
        .run(json!({ "agent": "no-such-child", "message": "hi" }))
        .expect_err("must refuse");
    let message = err.to_string();
    assert!(message.contains("unknown sub-agent"), "{message}");
    assert!(
        message.contains(&child.id) || message.contains(&child.task_id),
        "the refusal must list the known child: {message}"
    );
}

#[test]
fn the_registry_survives_a_send_and_a_wait_on_the_same_child() {
    let child = register_child("childG-0007");
    close_core::subagent_registry::send(&child.id, "one more").expect("send");
    let outcome = close_core::subagent_registry::wait(&child.id, Duration::from_millis(50))
        .expect("wait");
    assert_eq!(outcome, close_core::subagent_registry::WaitOutcome::Timeout);
}