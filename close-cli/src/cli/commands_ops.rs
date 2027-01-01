use super::*;

pub(super) fn parse_sandbox_flag(raw: &str) -> anyhow::Result<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read-only" | "readonly" | "ro" => Ok("read-only".to_string()),
        "workspace" | "workspace-write" => Ok("workspace".to_string()),
        "danger" | "off" | "none" | "unsafe" | "danger-full-access" => Ok("danger".to_string()),
        other => {
            anyhow::bail!("unknown --sandbox '{other}': expected read-only, workspace or danger")
        }
    }
}

pub(super) fn ask(task: &str, args: &AskArgs<'_>) -> anyhow::Result<()> {
    // v3.1.1 (F-G3-04): an empty or all-whitespace message must not create an
    // empty user turn or reach the model, matching the TUI composer's guard.
    if task.trim().is_empty() {
        anyhow::bail!("empty message: refusing to start a turn with no text");
    }
    let automation_requested = args.json
        || args.output_schema.is_some()
        || args.cd.is_some()
        || args.sandbox.is_some()
        || args.profile.is_some()
        || args.session.is_some()
        || args.permission_mode.is_some()
        || args.approval_policy.is_some()
        || args.worktree.is_some()
        || !args.add_dirs.is_empty();

    // v2.2: when a kernel process launched this CLI as a front end
    // (CLOSE_APP_SERVER=stdio), a plain turn travels over close-app-server.
    // Automation flags need the local engine, so only the plain form attaches.
    if !automation_requested && app_client::run_attached_turn(task)? {
        return Ok(());
    }

    // --profile and --provider select the same thing; refusing both avoids a
    // silent winner.
    if let Some(profile) = args.profile {
        if args.provider != "auto" && args.provider != profile {
            anyhow::bail!(
                "--profile {profile} conflicts with --provider {}; pass only one",
                args.provider
            );
        }
    }
    let chosen_provider = args.profile.unwrap_or(args.provider).to_string();

    // Sandbox / permission / approval overrides (validated before any work).
    let mut sandbox_override = match args.sandbox {
        Some(s) => Some(parse_sandbox_flag(s)?),
        None => None,
    };
    let mut intercept_override: Option<String> = None;
    if let Some(preset) = args.permission_mode {
        match preset.trim().to_ascii_lowercase().as_str() {
            "read-only" | "plan" => {
                sandbox_override = Some("read-only".to_string());
                intercept_override = Some("block".to_string());
            }
            "workspace-write" | "workspace" | "default" => {
                sandbox_override = Some("workspace".to_string());
                intercept_override = Some("smart".to_string());
            }
            "danger-full-access" | "danger" | "full-access" => {
                sandbox_override = Some("danger".to_string());
                intercept_override = Some("off".to_string());
            }
            other => anyhow::bail!(
                "unknown --permission-mode '{other}': expected read-only, workspace-write or danger-full-access"
            ),
        }
    }
    if let Some(policy) = args.approval_policy {
        match policy.trim().to_ascii_lowercase().as_str() {
            "ask" => intercept_override = Some("smart".to_string()),
            "never" => intercept_override = Some("off".to_string()),
            other => anyhow::bail!("unknown --approval-policy '{other}': expected ask or never"),
        }
    }

    // -C/--cd: the turn's working directory and sandbox workspace.
    let cwd = match args.cd {
        Some(dir) => {
            let p = std::path::PathBuf::from(dir);
            let p = std::fs::canonicalize(&p).map_err(|e| anyhow::anyhow!("--cd {dir}: {e}"))?;
            if !p.is_dir() {
                anyhow::bail!("--cd {dir}: not a directory");
            }
            p
        }
        None => std::env::current_dir()?,
    };
    let mut add_dirs = Vec::new();
    for d in args.add_dirs {
        let p = std::fs::canonicalize(d).map_err(|e| anyhow::anyhow!("--add-dir {d}: {e}"))?;
        if !p.is_dir() {
            anyhow::bail!("--add-dir {d}: not a directory");
        }
        add_dirs.push(p);
    }

    let output_schema = match args.output_schema {
        Some(raw) => Some(close_cli::schema::load_schema_arg(raw)?),
        None => None,
    };

    if let Some(0) = args.max_tokens {
        anyhow::bail!(
            "--max-tokens must be a positive integer (omit it to use [model].max_tokens)"
        );
    }

    // Startup check: friendly hint when no provider is available (unless --provider mock is explicit)
    let cfg = load_config();
    if chosen_provider != "mock" {
        ensure_configured(&cfg)?;
    }

    let session = match args.session {
        Some(id) => {
            let db = close_gui::db::Db::open()?;
            let full = crate::parity::resolve_session(&db, id)?;
            close_cli::headless::SessionTarget::Resume(full)
        }
        None => close_cli::headless::SessionTarget::Ephemeral,
    };

    let opts = close_cli::headless::TurnOptions {
        cwd,
        task: task.to_string(),
        session: session.clone(),
        provider: chosen_provider,
        overrides: close_cli::headless::ProviderOverrides {
            wire: args.overrides.wire.clone(),
            base_url: args.overrides.base_url.clone(),
            model: args.overrides.model.clone(),
        },
        steps: args.steps.max(30),
        reasoning: args.reasoning,
        // v4.0.4: --reasoning turns thinking ON explicitly; leaving the flag
        // off uses the user's profile/[model] reasoning setting like the GUI.
        reasoning_explicit: args.reasoning,
        max_tokens: args.max_tokens,
        trace: args.trace,
        sandbox: sandbox_override,
        intercept: intercept_override,
        add_dirs,
        output_schema: output_schema.clone(),
        worktree: args.worktree.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        ..Default::default()
    };

    // v4.3.0: the CLI prints the model's chain of thought too (distinct from
    // the answer), matching the TUI/GUI which already stream it.
    // v4.3.1: each reasoning segment is flushed at the tool-call boundary, so
    // the text output keeps the chronological Thinking -> tool -> Thinking ->
    // tool order instead of collecting every segment at the end.
    let reasoning_buf: Arc<std::sync::Mutex<String>> = Arc::new(std::sync::Mutex::new(String::new()));
    let emit: Arc<dyn Fn(close_cli::headless::RunEvent) + Send + Sync> = if args.json {
        Arc::new(|ev| {
            if let Ok(line) = serde_json::to_string(&ev) {
                use std::io::Write;
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{line}");
                let _ = out.flush();
            }
        })
    } else {
        let buf = reasoning_buf.clone();
        let trace = args.trace;
        Arc::new(move |ev| {
            use std::io::Write;
            let lines = {
                let Ok(mut b) = buf.lock() else { return };
                ask_event_lines(&ev, &mut *b, trace)
            };
            for line in lines {
                match line {
                    AskLine::Stdout(s) => {
                        let mut out = std::io::stdout().lock();
                        let _ = writeln!(out, "{s}");
                        let _ = out.flush();
                    }
                    AskLine::ToolTrace { name, args, status, duration_ms, result } => {
                        let _ = std::io::stdout().flush();
                        print_tool_trace(&name, &args, &status, duration_ms, &result);
                    }
                }
            }
        })
    };

    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _interrupts = install_interrupt_cancel(cancel.clone());
    let result = close_cli::headless::run_turn(&opts, emit, cancel)?;
    let outcome = &result.outcome;

    if args.json {
        // The run_finished event already carries answer / structured / usage.
        return Ok(());
    }
    if let Some(schema) = &output_schema {
        let value = result.structured.clone().ok_or_else(|| {
            anyhow::anyhow!("structured output was not produced (turn cancelled or schema missing)")
        })?;
        let _ = schema;
        println!("{}", serde_json::to_string_pretty(&value)?);
        if args.trace {
            eprintln!("{}", turn_metrics_line(outcome));
        }
        return Ok(());
    }

    // Flush whatever reasoning is still open (the final step before the
    // answer). Earlier segments already printed at their tool boundaries.
    let tail_lines = reasoning_buf
        .lock()
        .map(|mut b| take_thinking_lines(&mut *b))
        .unwrap_or_default();
    for line in tail_lines {
        println!("{line}");
    }
    println!("--------------------------------------");
    let display = format_tool_result(&outcome.answer);
    println!("Answer: {}", display);
    // v5.3.1: the turn ran inside a session worktree. The report tells the
    // user where the work is and what it changed; the worktree stays on disk
    // and nothing was merged.
    if let Some(report) = &result.worktree {
        let st = style::Style::detect();
        println!(
            "{}",
            st.note(&format!(
                "worktree: {} on branch '{}' ({} files changed, +{}-{}) - the worktree stays on disk, nothing was merged",
                report.path, report.branch, report.files, report.insertions, report.deletions
            ))
        );
    }
    let st = style::Style::detect();
    print!("{}", st.note(&turn_metrics_line(outcome)));
    if args.trace {
        println!(
            "[trace] steps={} model_calls={} tool_calls={} duration_ms={} ended_by={}",
            outcome.steps,
            outcome.model_calls,
            outcome.tool_calls,
            outcome.duration_ms,
            outcome.ended_by
        );
        if let Some(u) = outcome.usage {
            println!(
                "[trace] usage prompt={} completion={} cache_read={} cache_creation={}",
                u.prompt_tokens, u.completion_tokens, u.cache_read_tokens, u.cache_creation_tokens
            );
        }
        println!(
            "[trace] total_prompt={} total_completion={}",
            outcome.total_prompt_tokens, outcome.total_completion_tokens
        );
    }
    println!("--------------------------------------");
    Ok(())
}

/// v4.3.1: one ordered output item from a non-JSON `close ask` turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AskLine {
    Stdout(String),
    ToolTrace {
        name: String,
        args: String,
        status: String,
        duration_ms: u64,
        result: String,
    },
}

/// Pull the pending reasoning segment out as a Thinking block (empty when the
/// segment is blank or whitespace).
pub(crate) fn take_thinking_lines(pending: &mut String) -> Vec<String> {
    let text = pending.trim().to_string();
    pending.clear();
    if text.is_empty() {
        return Vec::new();
    }
    vec![
        "--------------------------------------".to_string(),
        "Thinking:".to_string(),
        text,
    ]
}

/// v4.3.1: translate one streamed event into ordered output lines. Reasoning
/// deltas accumulate; a tool trace flushes the segment that preceded the call
/// BEFORE the tool line, so multi-round thought stays next to its step.
pub(crate) fn ask_event_lines(
    ev: &close_cli::headless::RunEvent,
    pending: &mut String,
    trace: bool,
) -> Vec<AskLine> {
    if let close_cli::headless::RunEvent::ReasoningDelta { delta, .. } = ev {
        pending.push_str(delta);
        return Vec::new();
    }
    if !trace {
        return Vec::new();
    }
    if let close_cli::headless::RunEvent::ToolFinished {
        name,
        args,
        status,
        duration_ms,
        result,
        ..
    } = ev
    {
        let mut lines: Vec<AskLine> = take_thinking_lines(pending)
            .into_iter()
            .map(AskLine::Stdout)
            .collect();
        lines.push(AskLine::ToolTrace {
            name: name.clone(),
            args: args.clone(),
            status: status.clone(),
            duration_ms: *duration_ms,
            result: result.clone(),
        });
        return lines;
    }
    Vec::new()
}

/// Format a tool call result so it is easier to read
pub(super) fn format_tool_result(text: &str) -> String {
    // If it looks like a raw tool call, format it
    if text.starts_with("tool_call:") {
        // Parse tool_call:name -> result
        let parts: Vec<&str> = text.splitn(2, " -> ").collect();
        if parts.len() == 2 {
            let tool_part = parts[0].trim_start_matches("tool_call:");
            let result = parts[1];
            if result.is_empty() || result == "Error: empty command" {
                return format!("[{}] (no output)", tool_part);
            }
            return format!("[{}] {}", tool_part, result);
        }
    }
    text.to_string()
}

/// v3.2: list files declared with the present tool for one conversation.
pub(super) fn cmd_deliverables(session: Option<String>, json: bool) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let sid = match session {
        Some(s) if !s.trim().is_empty() => s,
        _ => db
            .list_sessions()?
            .into_iter()
            .next()
            .map(|s| s.id)
            .unwrap_or_default(),
    };
    if sid.is_empty() {
        anyhow::bail!("no conversations found; pass --session <id>");
    }
    let rows = db.list_presented_deliverables(&sid)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "session_id": sid,
                "count": rows.len(),
                "presented": rows,
            }))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!("(no presented deliverables for session {sid})");
        return Ok(());
    }
    for row in &rows {
        let path = row["path"].as_str().unwrap_or("");
        let desc = row["description"].as_str().unwrap_or("");
        let bytes = row["bytes"].as_u64().unwrap_or(0);
        if desc.is_empty() {
            println!("{path}\t{bytes} B");
        } else {
            println!("{path}\t{bytes} B\t{desc}");
        }
    }
    Ok(())
}

/// v3.2: read a secret from stdin or a private file; never from argv.
pub(super) fn read_secret(
    stdin_flag: bool,
    file: Option<&std::path::Path>,
    what: &str,
) -> anyhow::Result<String> {
    if let Some(path) = file {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let line = raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{} is empty", path.display()))?;
        return Ok(line.to_string());
    }
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() && !stdin_flag {
        anyhow::bail!(
            "pass --{what}-stdin and pipe the secret, or --{what}-file <path> (a secret is never accepted as a command-line argument)"
        );
    }
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| anyhow::anyhow!("read {what} from stdin: {e}"))?;
    let trimmed = line.trim().to_string();
    if trimmed.is_empty() {
        anyhow::bail!("no {what} was provided on stdin");
    }
    Ok(trimmed)
}

pub(super) fn cmd_auth(action: AuthAction) -> anyhow::Result<()> {
    match action {
        AuthAction::Status { json } => {
            let store = close_core::secrets::store();
            let env_names = [
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GEMINI_API_KEY",
                "CLOSE_GATEWAY_KEY",
            ];
            let mut env_present = serde_json::Map::new();
            for name in env_names {
                let set = std::env::var(name)
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false);
                env_present.insert(name.to_string(), serde_json::Value::Bool(set));
            }
            let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
            let state = close_core::config::key_state().as_str();
            let note = close_core::config::key_state_note().unwrap_or_default();
            if json {
                let doc = serde_json::json!({
                    "store_kind": store.kind(),
                    "environment": env_present,
                    "state": state,
                    "note": note,
                    "persistent": close_core::secrets::store_is_persistent(),
                    "key_errors": cfg.key_errors,
                    "key_slots": cfg.key_slots,
                });
                println!("{}", serde_json::to_string_pretty(&doc)?);
            } else {
                println!("credential store: {}", store.kind());
                println!("key state: {state}");
                if !note.is_empty() {
                    println!("note: {note}");
                }
                for slot in &cfg.key_slots {
                    println!(
                        "slot {}: {} ({})",
                        slot.id,
                        slot.state,
                        if slot.storage.is_empty() { "-" } else { &slot.storage }
                    );
                }
                for (name, present) in &env_present {
                    println!(
                        "env {name}: {}",
                        if present.as_bool() == Some(true) {
                            "set"
                        } else {
                            "unset"
                        }
                    );
                }
                for e in &cfg.key_errors {
                    println!("key error: {e}");
                }
            }
        }
        AuthAction::Migrate { json } => crate::gui_parity::cmd_auth_migrate(json)?,
        AuthAction::Retry { json } => crate::gui_parity::cmd_auth_retry(json)?,
        AuthAction::Set {
            name,
            value_stdin,
            value_file,
        } => {
            let value = read_secret(value_stdin, value_file.as_deref(), "value")?;
            let reference =
                close_core::secrets::put_bounded(&name, &value, close_core::secrets::WRITE_TIMEOUT)
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
            println!("stored {name} as {reference}");
            println!("hint: set api_key_ref = \"{reference}\" on the profile or provider");
        }
    }
    Ok(())
}

/// v3.2: print the effective guard configuration of the shared registry.
pub(super) fn cmd_guard(json: bool) -> anyhow::Result<()> {
    let reg = close_cli::shared::listing_registry()?;
    let guards = reg.read().guards();
    let allow_cmds: Vec<String> = guards.command_rules.allow_rules().to_vec();
    let deny_cmds: Vec<String> = guards.command_rules.deny_rules().to_vec();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "allow_tools": guards.allow_tools,
                "deny_tools": guards.deny_tools,
                "ask_tools": guards.ask_tools,
                "allow_commands": allow_cmds,
                "deny_commands": deny_cmds,
            }))?
        );
        return Ok(());
    }
    let show = |label: &str, items: &[String]| {
        if items.is_empty() {
            println!("{label}: (none)");
        } else {
            println!("{label}: {}", items.join(", "));
        }
    };
    show("allow_tools", &guards.allow_tools);
    show("deny_tools", &guards.deny_tools);
    show("ask_tools", &guards.ask_tools);
    show("allow_commands", &allow_cmds);
    show("deny_commands", &deny_cmds);
    Ok(())
}

pub(super) fn cmd_web(
    host: String,
    port: u16,
    no_open: bool,
    public_url: Option<String>,
    trusted_hosts: Vec<String>,
    tls_cert: Option<std::path::PathBuf>,
    tls_key: Option<std::path::PathBuf>,
) -> anyhow::Result<()> {
    close_cli::web_cmd::run(close_cli::web_cmd::WebConfig {
        host,
        port,
        no_open,
        public_url,
        trusted_hosts,
        tls_cert,
        tls_key,
    })
}

pub(super) fn list_tools(all: bool) -> anyhow::Result<()> {
    // v4.3.0: apply [tools] first so the run-surface gate's config override
    // (cli_gui_tools = show|hide|auto) is in force before the registry renders.
    let cfg = load_config();
    cfg.tools.apply_process_runtime();
    // v3.1.1 (G07): the CLI lists the SAME surface the GUI/TUI register —
    // built-ins plus recall, close_*, bridge tools, configured MCP/WASM
    // plugins and the five bg_* background-job tools.
    let tools = close_cli::shared::listing_registry()?;
    let st = style::Style::detect();
    let specs = tools.read().specs();
    println!(
        "{}",
        st.head("tools", &format!("{} registered", specs.len()))
    );
    for spec in specs {
        print!("{}", st.bullet(&spec.name));
        let text = if all {
            spec.description.clone()
        } else {
            // v5.3.0: the first *sentence*, not the text up to the first
            // ". ". The old split cut "e.g. {\"path\":…}" in half and left a
            // fragment that read like a damaged sentence (B-12).
            crate::tui::theme::first_sentence(&spec.description)
        };
        // v5.3.0: wrapped, not cut. A description that does not fit is
        // continued on the next line, so the reader always gets a whole
        // sentence instead of a row that stops in the middle of a word.
        let budget = st.width().saturating_sub(4);
        for (i, line) in style::wrap_cols(&text, budget.max(8)).into_iter().enumerate() {
            if i == 0 {
                print!("{}", st.elbow(&line));
            } else {
                // Continuation rows keep the elbow's text column and drop the
                // glyph: a stack of elbows reads as separate items, not as one
                // sentence that wrapped.
                println!("    {}", st.dim(&line));
            }
        }
    }
    println!();
    print!(
        "{}",
        st.note("hint: close tools --all for the full description of each")
    );
    Ok(())
}

/// v1.0.117 (M6): `close eval run`.
pub(super) fn cmd_eval(action: EvalAction) -> anyhow::Result<()> {
    match action {
        EvalAction::Run {
            only,
            json,
            provider,
            steps,
        } => {
            let root = std::env::current_dir()?;
            let preferred = if provider == "auto" {
                None
            } else {
                Some(provider.as_str())
            };
            // One line of progress per task goes to stderr (the runner's own
            // eprintln), so stdout stays a clean JSON blob.
            let report = eval::run(&root, only.as_deref(), preferred, steps)?;

            println!(
                "eval: {}/{} passed ({} skipped) | steps={} tokens={}+{}",
                report["summary"]["passed"],
                report["summary"]["counted"],
                report["summary"]["skipped"],
                report["summary"]["steps"],
                report["summary"]["tokens"]["prompt"],
                report["summary"]["tokens"]["completion"]
            );
            let st = style::Style::detect();
            let rows: Vec<Vec<String>> = report["tasks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|t| {
                    let (sym, colour) = if t["skipped"].as_bool().unwrap_or(false) {
                        (style::SYM_IDLE, style::Color::Dim)
                    } else if t["passed"].as_bool().unwrap_or(false) {
                        (style::SYM_OK, style::Color::Ok)
                    } else {
                        (style::SYM_ERR, style::Color::Err)
                    };
                    vec![
                        st.paint(colour, sym),
                        t["id"].as_str().unwrap_or("").to_string(),
                        t["steps"].to_string(),
                        style::thousands(
                            t["tokens"]["prompt"].as_u64().unwrap_or(0)
                                + t["tokens"]["completion"].as_u64().unwrap_or(0),
                        ),
                        t["detail"].as_str().unwrap_or("").to_string(),
                    ]
                })
                .collect();
            print!(
                "{}",
                st.table(&["", "TASK", "STEPS", "TOKENS", "DETAIL"], &rows, &[2, 3])
            );
            let text = serde_json::to_string_pretty(&report)?;
            if let Some(path) = json {
                if let Some(parent) = std::path::Path::new(&path).parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&path, &text)?;
                println!("wrote {path}");
            }
            // The table is not the result: a failing task and a `--only` that
            // matched nothing both used to exit 0, so CI read a red run as green
            // (CLI-003). The report is written first, then the exit status tells.
            let counted = report["summary"]["counted"].as_u64().unwrap_or(0);
            let failed = report["summary"]["failed"].as_u64().unwrap_or(0);
            if let Some(only) = &only {
                let ran = report["tasks"]
                    .as_array()
                    .map(|tasks| {
                        tasks
                            .iter()
                            .any(|t| t["id"].as_str() == Some(only.as_str()))
                    })
                    .unwrap_or(false);
                if !ran {
                    anyhow::bail!("no eval task with id '{only}' — nothing ran, so nothing passed");
                }
            }
            if counted == 0 {
                anyhow::bail!(
                    "the run counted no tasks (everything was skipped) — that is not a pass"
                );
            }
            if failed > 0 {
                anyhow::bail!("{failed} of {counted} eval task(s) failed");
            }
        }
    }
    Ok(())
}

/// v1.0.117 (M5): bounded repair loop.
///
/// `--rounds` is capped at 3 on purpose: the milestone says a fourth round must
/// not happen, and a caller asking for ten should not be able to spend the user
/// ten full test runs.
pub(super) fn cmd_fix(
    dir: &str,
    test_cmd: &str,
    task: &str,
    rounds: usize,
    provider_id: &str,
) -> anyhow::Result<()> {
    use close_core::provider::{ChatMessage, ChatRequest, ProviderRegistry};

    let cfg = load_config();
    // v4.0.4: same sandbox/approval/tool runtime limits as every other entry.
    cfg.tools.apply_process_runtime();
    let providers = Arc::new(ProviderRegistry::new());
    let preferred = if provider_id == "auto" {
        None
    } else {
        Some(provider_id)
    };
    let provider_id = select_provider(&cfg, &providers, preferred, &ProviderOverrides::default())?;
    let provider = providers
        .get(&provider_id)
        .ok_or_else(|| anyhow::anyhow!("provider '{provider_id}' is not registered"))?;

    let mut rcfg = close_core::repair::RepairConfig::new(dir, test_cmd, task);
    rcfg.max_rounds = rounds.clamp(1, 3);

    // v4.0.4: honor [model].max_tokens for the repair request too; 8192 is
    // only the fallback when no model section / cap is configured.
    let repair_max_tokens = cfg
        .model
        .as_ref()
        .and_then(|m| m.request_max_tokens())
        .or(Some(8_192));
    let outcome = close_core::repair::run(&rcfg, |prompt| {
        let req = ChatRequest {
            model: provider.model().to_string(),
            messages: vec![
                ChatMessage::system(
                    "You repair failing tests. Reply only with complete fenced files.",
                ),
                ChatMessage::user(prompt),
            ],
            tools: Vec::new(),
            max_tokens: repair_max_tokens,
            temperature: Some(0.0),
            reasoning: false,
            reasoning_effort: None,
            vision: Vec::new(),
        };
        Ok(provider.chat(req)?.content)
    })?;

    println!("fix: {}", outcome.summary());
    if let close_core::repair::RepairOutcome::GaveUp { log, .. } = &outcome {
        for r in log {
            println!(
                "  round {} | {} | files={} | syntax={}",
                r.round,
                r.signature.chars().take(120).collect::<String>(),
                r.files.len(),
                r.syntax_error.clone().unwrap_or_else(|| "none".into())
            );
        }
    }
    if !outcome.is_fixed() {
        std::process::exit(1);
    }
    Ok(())
}

/// v1.0.117 (M4): `close sandbox show|check`.
///
/// `check` exists so the "20 out-of-bounds commands are blocked" claim can be
/// verified by hand, one command at a time, without trusting a test log.
/// What `close sandbox check` reports, and the exit status that verdict implies.
///
/// Split out so the mapping is testable without spawning anything: ALLOWED is 0,
/// a policy refusal is 2, and any other failure is 1. Printing a verdict and
/// exiting 0 made the check unusable from a script (CLI-015).
pub(super) fn sandbox_verdict(
    allowed: bool,
    policy_note: bool,
    network_like: bool,
) -> (&'static str, i32) {
    if allowed {
        ("ALLOWED", 0)
    } else if policy_note {
        ("DENIED (policy)", 2)
    } else if network_like {
        ("FAILED (network client refused by itself — see stderr)", 1)
    } else {
        ("FAILED (the child ran; see stderr)", 1)
    }
}

/// `close services` — boot the real runtime (kernel + services + plugins) and
/// print the live service registry, service-plugin states, the composed
/// profile and HMR status. `--json` emits the exact payload `GET /api/services`
/// returns.
pub(super) fn cmd_services(json: bool) -> anyhow::Result<()> {
    let runtime = close_runtime::bootstrap_default()?;
    let rt = runtime.services();
    let value = rt.snapshot_json();
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let st = style::Style::detect();
    let services = value["services"].as_array().cloned().unwrap_or_default();
    println!(
        "{}",
        st.head("services", &format!("{} registered", services.len()))
    );
    for svc in &services {
        let name = svc["name"].as_str().unwrap_or("");
        let provider = svc["provider"].as_str().unwrap_or("");
        let generation = svc["generation"].as_u64().unwrap_or(0);
        let replaced = svc["replace_count"].as_u64().unwrap_or(0);
        let detail = close_core::services::service_details(&rt.host(), name).unwrap_or_default();
        println!(
            "  {:<10} gen={:<3} replaced={:<2} provider={:<22} {}",
            name, generation, replaced, provider, detail
        );
    }
    println!();
    let plugins = value["plugins"].as_array().cloned().unwrap_or_default();
    println!(
        "{}",
        st.head("service plugins", &format!("{} mounted", plugins.len()))
    );
    for p in &plugins {
        let id = p["id"].as_str().unwrap_or("");
        let name = p["name"].as_str().unwrap_or("");
        let state = p["state"].as_str().unwrap_or("");
        let requires: Vec<&str> = p["requires"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        let err = p["error"]
            .as_str()
            .map(|e| format!(" error={e}"))
            .unwrap_or_default();
        println!(
            "  {:<16} {:<10} {:<20} requires=[{}]{}",
            id,
            state,
            name,
            requires.join(", "),
            err
        );
    }
    println!();
    let profile = &value["profile"];
    let pname = profile["profile"].as_str().unwrap_or("-");
    let bundles: Vec<&str> = profile["bundles"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    println!("{}", st.head("profile", pname));
    println!("  bundles: {}", bundles.join(", "));
    if let Some(layers) = profile["layers"].as_array() {
        let names: Vec<String> = layers
            .iter()
            .map(|l| {
                format!(
                    "{}:{}",
                    l["kind"].as_str().unwrap_or("?"),
                    l["label"].as_str().unwrap_or("")
                )
            })
            .collect();
        println!("  layers:  {}", names.join(" -> "));
    }
    if let Some(rows) = profile["rows"].as_array() {
        let disabled: Vec<&str> = rows
            .iter()
            .filter(|r| r["kind"] == "plugin" && r["disabled"] == true)
            .filter_map(|r| r["id"].as_str())
            .collect();
        println!(
            "  plugin rows: {}, disabled: [{}]",
            rows.len(),
            disabled.join(", ")
        );
    }
    if let Some(skipped) = profile["skipped_bundles"].as_array() {
        for s in skipped {
            println!(
                "  skipped bundle: {} ({})",
                s["bundle"].as_str().unwrap_or(""),
                s["reason"].as_str().unwrap_or("")
            );
        }
    }
    let hmr = &value["hmr"];
    println!();
    println!("{}", st.head("config hmr", "hot reload"));
    println!(
        "  running={} generation={} reloads={} failures={} interval_ms={}",
        hmr["running"], hmr["generation"], hmr["reloads"], hmr["failures"], hmr["interval_ms"]
    );
    if let Some(err) = hmr["last_error"].as_str() {
        println!("  last_error: {err}");
    }
    print!(
        "{}",
        st.note(&format!(
            "{} watched path(s)",
            hmr["watched_paths"]
                .as_array()
                .map(|a| a.len())
                .unwrap_or(0)
        ))
    );
    Ok(())
}

/// `close profile show|reload|templates` — inspect and exercise the layered
/// profile / bundle / patch configuration without starting the GUI.
pub(super) fn cmd_profile(action: ProfileAction) -> anyhow::Result<()> {
    let st = style::Style::detect();
    match action {
        ProfileAction::Show { json } => {
            let comp = close_core::profile::compose_global()?;
            if json {
                let mut v = serde_json::to_value(&comp.report)?;
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("ok".into(), serde_json::json!(true));
                }
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("{}", st.head("profile", &comp.report.profile));
            println!("  bundles: {}", comp.report.bundles.join(", "));
            for s in &comp.report.skipped_bundles {
                println!("  skipped: {} ({})", s.bundle, s.reason);
            }
            println!();
            println!(
                "{}",
                st.head("layers", &format!("{}", comp.report.layers.len()))
            );
            for (i, l) in comp.report.layers.iter().enumerate() {
                println!(
                    "  {}. {:<16} {:<28} patches={} {}",
                    i + 1,
                    l.kind,
                    l.label,
                    l.patches,
                    l.path.clone().unwrap_or_default()
                );
            }
            println!();
            println!(
                "{}",
                st.head("rows", &format!("{}", comp.report.rows.len()))
            );
            for r in &comp.report.rows {
                let dis = if r.disabled { " disabled" } else { "" };
                let name = r.name.as_deref().unwrap_or("-");
                println!(
                    "  {:<22} {:<7} {:<22}{} origin={}",
                    r.id, r.kind, name, dis, r.origin
                );
            }
            for w in &comp.report.warnings {
                println!("  warning: {w}");
            }
            print!(
                "{}",
                st.note(&format!(
                    "fingerprint {}",
                    &comp.report.fingerprint[..12.min(comp.report.fingerprint.len())]
                ))
            );
            Ok(())
        }
        ProfileAction::Reload { json } => {
            let ev = close_core::profile::global_hmr()
                .reload_now()
                .map_err(|e| anyhow::anyhow!("profile reload failed: {e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&ev)?);
            } else {
                println!(
                    "{}",
                    st.status(
                        style::SYM_OK,
                        style::Color::Ok,
                        &format!(
                            "profile {} reloaded: generation {} ({} bundles, {} layers, {} plugin rows)",
                            ev.profile, ev.generation, ev.bundles.len(), ev.layer_count, ev.plugin_rows
                        )
                    )
                );
            }
            Ok(())
        }
        ProfileAction::Toggle {
            id,
            name,
            enable,
            disable: _,
            json,
        } => {
            let outcome = close_core::profile::toggle_plugin_row(&id, name.as_deref(), enable)
                .map_err(|e| anyhow::anyhow!("toggle failed: {e}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!(
                    "{}",
                    st.status(
                        style::SYM_OK,
                        style::Color::Ok,
                        &format!(
                            "plugin row {} {} (changed={}, generation={})",
                            id,
                            if outcome.enabled {
                                "enabled"
                            } else {
                                "disabled"
                            },
                            outcome.changed,
                            outcome.reload.as_ref().map(|r| r.generation).unwrap_or(0)
                        )
                    )
                );
            }
            Ok(())
        }
        ProfileAction::Templates { json } => {
            let templates: Vec<serde_json::Value> = close_core::profile::PROFILE_TEMPLATES
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "name": t.name,
                        "description": t.description,
                        "bundles": t.bundles,
                    })
                })
                .collect();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "templates": templates,
                        "default_bundles": close_core::profile::DEFAULT_PROFILE_BUNDLES,
                        "optional_bundles": close_core::profile::OPTIONAL_BUNDLES,
                        "retired_bundles": close_core::profile::RETIRED_BUNDLES,
                        "hidden_bundles": close_core::profile::HIDDEN_BUNDLES,
                        "protected_plugins": close_core::profile::PROTECTED_PLUGINS,
                    }))?
                );
                return Ok(());
            }
            println!(
                "{}",
                st.head("profile templates", &format!("{}", templates.len()))
            );
            for t in close_core::profile::PROFILE_TEMPLATES {
                println!(
                    "  {:<10} bundles=[{}] {}",
                    t.name,
                    t.bundles.join(", "),
                    t.description
                );
            }
            println!(
                "  default bundles: {}",
                close_core::profile::DEFAULT_PROFILE_BUNDLES.join(", ")
            );
            println!(
                "  optional bundles: {}",
                close_core::profile::OPTIONAL_BUNDLES.join(", ")
            );
            Ok(())
        }
    }
}

/// `close plugin status` — service-tree plugins plus installed WASM/manifest
/// plugins in one view.
pub(super) fn cmd_plugin_status(json: bool) -> anyhow::Result<()> {
    let rt = close_plugins::services::ensure_global_services();
    let snap = rt.snapshot_json();
    let installed = close_plugins::services::NativePluginInventory::entries_now();
    let value = serde_json::json!({
        "service_plugins": snap["plugins"],
        "installed_plugins": installed,
        "services": snap["services"],
    });
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    let st = style::Style::detect();
    let plugins = snap["plugins"].as_array().cloned().unwrap_or_default();
    println!(
        "{}",
        st.head("service plugins", &format!("{} mounted", plugins.len()))
    );
    for p in &plugins {
        println!(
            "  {:<16} {:<10} {:<20} provides=[{}]",
            p["id"].as_str().unwrap_or(""),
            p["state"].as_str().unwrap_or(""),
            p["name"].as_str().unwrap_or(""),
            p["active_services"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        );
        if let Some(err) = p["error"].as_str() {
            println!("    error: {err}");
        }
    }
    println!();
    println!(
        "{}",
        st.head(
            "installed plugins",
            &format!("{} installed", installed.len())
        )
    );
    for e in &installed {
        println!("  {:<10} {:<18} {:<10} {}", e.kind, e.id, e.version, e.name);
    }
    Ok(())
}

pub(super) fn cmd_sandbox(action: SandboxAction) -> anyhow::Result<()> {
    use close_core::sandbox::{self, Policy};
    let cfg = load_config();
    cfg.tools.apply_sandbox_runtime();
    match action {
        SandboxAction::Show { json } => {
            let dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
            let status = close_core::sandbox_status::status_for(&cfg.tools, &dir);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            let policy = Policy::current();
            println!("mode:      {}", policy.mode().as_str());
            println!("workspace: {}", policy.workspace().display());
            println!("capability: {}", status.capability);
            println!("runner:    {}", status.runner.as_deref().unwrap_or("none"));
            println!(
                "enforcement: {}",
                status.enforcement.as_deref().unwrap_or("off")
            );
            println!("policy:     {}", sandbox::policy_enforced());
            println!("trust:     {}", status.trust);
            println!(
                "preset:    {} (default {} => {})",
                status.current_preset,
                status.catalog.default_preset,
                status.default_resolution.sandbox.as_str()
            );
            println!("approval:  {}", status.approval_policy);
            println!("{}", policy.describe());
            println!("detail:    {}", status.detail);
            if let Some(d) = &status.downgrade {
                println!("downgrade: {} ({})", d.message, d.reason);
            }
            println!("--- allowlist ---");
            println!("{}", sandbox::ALLOWED_PROGRAMS.join(" "));
        }
        SandboxAction::Check { cmd, json } => {
            let policy = Policy::current();
            let built =
                sandbox::command_with_report(&policy, "sh", &["-c".to_string(), cmd.clone()]);
            let mut c = match built {
                Ok((c, _report)) => c,
                Err(e) => {
                    let mut msg = format!("{e}");
                    if let Some(note) = sandbox::hint(&msg) {
                        msg.push_str(&format!("\n{note}"));
                    }
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "command": cmd,
                                "allowed": false,
                                "verdict": "DENIED (policy)",
                                "error": msg,
                            }))?
                        );
                    } else {
                        println!("command: {cmd}");
                        println!("RESULT:  {}", "DENIED (policy)");
                        println!("reason:  {msg}");
                    }
                    std::process::exit(2);
                }
            };
            c.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let out = c.output()?;
            let code = out.status.code().unwrap_or(-1);
            let err = String::from_utf8_lossy(&out.stderr).to_string();
            let report = sandbox::last_execution_report();
            let attribution = sandbox::attribute_last(Some(code), &err);
            let policy_note = err.contains("outside the workspace") && err.contains("sandbox");
            let network_like = err.trim().is_empty() && matches!(code, 6 | 7);
            let (verdict, status) =
                sandbox_verdict(out.status.success(), policy_note, network_like);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "command": cmd,
                        "exit": code,
                        "allowed": out.status.success(),
                        "verdict": verdict,
                        "stderr_head": err.lines().take(4).collect::<Vec<_>>(),
                        "stdout_head": String::from_utf8_lossy(&out.stdout).lines().take(4).collect::<Vec<_>>(),
                        "report": report,
                        "attribution": attribution.map(|a| serde_json::json!({
                            "kind": match &a {
                                close_core::sandbox_provider::RunAttribution::Success => "success",
                                close_core::sandbox_provider::RunAttribution::Denied { .. } => "denied",
                                close_core::sandbox_provider::RunAttribution::RunnerFailure { .. } => "runner-failure",
                                close_core::sandbox_provider::RunAttribution::CommandFailed { .. } => "command-failed",
                            },
                            "detail": match &a {
                                close_core::sandbox_provider::RunAttribution::Denied { signature, detail } => serde_json::json!({"signature": signature, "detail": detail}),
                                close_core::sandbox_provider::RunAttribution::RunnerFailure { detail } => serde_json::json!({"detail": detail}),
                                close_core::sandbox_provider::RunAttribution::CommandFailed { exit_code } => serde_json::json!({"exit_code": exit_code}),
                                close_core::sandbox_provider::RunAttribution::Success => serde_json::json!(null),
                            }
                        })),
                    }))?
                );
            } else {
                println!("command: {cmd}");
                println!("exit:    {code}");
                if let Some(r) = &report {
                    println!("{}", r.line());
                }
                if let Some(a) = &attribution {
                    println!("attribution: {}", a.as_str());
                    match a {
                        close_core::sandbox_provider::RunAttribution::Denied {
                            signature,
                            detail,
                        } => {
                            println!("denied:  {detail} (signature: {signature})");
                        }
                        close_core::sandbox_provider::RunAttribution::RunnerFailure { detail } => {
                            println!("runner-failure: {detail}");
                        }
                        _ => {}
                    }
                }
                if !err.trim().is_empty() {
                    let head: Vec<&str> = err.lines().take(4).collect();
                    println!("stderr:  {}", head.join(" | "));
                }
                println!("RESULT:  {verdict}");
            }
            if status != 0 {
                std::process::exit(status);
            }
        }
        SandboxAction::Ssh { host, dir, cmd } => {
            use close_core::sandbox_ssh::{self, OpenSshTransport, SshSandboxProvider};
            if !close_core::sandbox_policy::is_execution_world_path(&dir) {
                anyhow::bail!("--dir must be an absolute path on the remote host, got '{dir}'");
            }
            if policy_mode_danger(&cfg) {
                anyhow::bail!(
                    "ssh sandbox refuses danger-full-access: a confined mode (workspace-write or read-only) is required for remote runs"
                );
            }
            let effective_mode = close_core::sandbox::SandboxMode::parse(&cfg.tools.sandbox);
            let remote_policy = Policy::new(effective_mode, &dir);
            let provider = SshSandboxProvider::new(OpenSshTransport::default(), host.clone());
            let argv = vec!["sh".to_string(), "-c".to_string(), cmd.clone()];
            let confined = provider
                .confine(&argv, &remote_policy)
                .map_err(|e| anyhow::anyhow!("ssh sandbox: {e}"))?;
            let remote_cmd = sandbox_ssh::remote_shell_command(&confined.argv);
            let local_argv = sandbox_ssh::ssh_command_argv(&host, &remote_cmd);
            let out = std::process::Command::new(&local_argv[0])
                .args(&local_argv[1..])
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| anyhow::anyhow!("ssh sandbox: cannot start ssh: {e}"))?;
            let code = out.status.code().unwrap_or(-1);
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            let report = format!(
                "[sandbox] runner={} enforcement={} host={} dir={}",
                confined.runner.as_str(),
                confined.enforcement.as_str(),
                host,
                dir
            );
            let attribution = sandbox_ssh::attribute_remote_run(Some(code), &stderr, &confined);
            println!("{report}");
            println!("attribution: {}", attribution.as_str());
            let stdout = String::from_utf8_lossy(&out.stdout);
            if !stdout.is_empty() {
                print!("{stdout}");
            }
            if !stderr.is_empty() {
                eprint!("{stderr}");
            }
            if let Some(backend) = provider.describe() {
                println!(
                    "backend: {} ({})",
                    backend.runner.as_str(),
                    backend.enforcement.as_str()
                );
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        SandboxAction::RemoteSandbox => {
            use std::io::Read;
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            println!(
                "{}",
                close_core::sandbox_ssh::remote_handler_response(&input)
            );
        }
    }
    Ok(())
}

pub(super) fn policy_mode_danger(cfg: &close_core::config::Config) -> bool {
    close_core::sandbox::SandboxMode::parse(&cfg.tools.sandbox)
        == close_core::sandbox::SandboxMode::Danger
}

pub(super) fn cmd_permission(action: PermissionAction) -> anyhow::Result<()> {
    use close_core::permissions;
    use close_core::project_trust;
    let cfg = load_config();
    let dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let workspace = std::fs::canonicalize(&dir).unwrap_or(dir);
    let trust = project_trust::trust_for(&workspace);
    let table = cfg
        .tools
        .preset_table()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    match action {
        PermissionAction::Rules { action } => crate::gui_parity::cmd_permission_rules(action)?,
        PermissionAction::Show { json } => {
            let status = close_core::sandbox_status::status_for(&cfg.tools, &workspace);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            println!("workspace:    {}", status.workspace);
            println!("trust:        {}", status.trust);
            println!("sandbox:      {} ({})", status.mode, status.canonical_mode);
            println!("approval:     {}", status.approval_policy);
            println!("current:      {}", status.current_preset);
            println!(
                "default:      {} (available: {})",
                status.catalog.default_preset,
                status
                    .catalog
                    .options
                    .iter()
                    .filter(|o| o.available)
                    .map(|o| o.value.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            println!(
                "effective:    {} + {}",
                status.default_resolution.sandbox.as_str(),
                status.default_resolution.approval.as_str()
            );
            for opt in &status.catalog.options {
                println!(
                    "  {} {} — {}",
                    if opt.available { "[x]" } else { "[ ]" },
                    opt.value,
                    opt.description.clone().unwrap_or_default()
                );
            }
            if let Some(d) = &status.downgrade {
                println!("downgrade: {}", d.message);
            }
        }
        PermissionAction::Catalog { json } => {
            let catalog = permissions::catalog(&table, cfg.tools.default_preset.as_deref(), trust);
            if json {
                println!("{}", serde_json::to_string_pretty(&catalog)?);
            } else {
                println!("trust: {}", catalog.trust);
                println!("default: {}", catalog.default_preset);
                for opt in &catalog.options {
                    println!(
                        "{} {}: {}",
                        if opt.available {
                            "available"
                        } else {
                            "unavailable"
                        },
                        opt.value,
                        opt.description.clone().unwrap_or_default()
                    );
                }
            }
        }
        PermissionAction::Use { preset } => {
            let resolution = permissions::resolve_effective(&table, trust, &preset)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            let mut cfg = close_core::config::Config::load_for_write()?;
            cfg.tools.default_preset = Some(resolution.preset.clone());
            cfg.tools.sandbox = resolution.sandbox.as_str().to_string();
            cfg.tools.approval_policy = resolution.approval.as_str().to_string();
            cfg.tools.apply_sandbox_runtime();
            let path = close_core::config::Config::user_data_dir().join("config.toml");
            cfg.save(&path)?;
            println!(
                "preset: {} (sandbox={}, approval={})",
                resolution.preset,
                resolution.sandbox.as_str(),
                resolution.approval.as_str()
            );
            if let Some(d) = &resolution.downgrade {
                println!("downgrade: {} ({})", d.message, d.reason);
            }
            println!("saved: {}", path.display());
        }
    }
    Ok(())
}

pub(super) fn cmd_trust(action: TrustAction) -> anyhow::Result<()> {
    use close_core::project_trust::{self, ProjectTrust};
    match action {
        TrustAction::List { json } => {
            let list = project_trust::list_trust();
            if json {
                let rows: Vec<serde_json::Value> = list
                    .iter()
                    .map(|(path, rec)| {
                        serde_json::json!({
                            "path": path,
                            "trust": rec.trust.as_str(),
                            "updated_at": rec.updated_at,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if list.is_empty() {
                println!("no project trust records (unrecorded projects are untrusted)");
            } else {
                for (path, rec) in list {
                    println!("{}  {}  {}", rec.trust.as_str(), rec.updated_at, path);
                }
            }
        }
        TrustAction::Show { path, json } => {
            let p = std::path::Path::new(&path);
            let trust = project_trust::trust_for(p);
            let record = project_trust::record_for(p);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "path": std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()),
                        "trust": trust.as_str(),
                        "recorded": record.is_some(),
                        "updated_at": record.as_ref().map(|r| r.updated_at.clone()),
                    }))?
                );
            } else {
                println!("trust: {}", trust.as_str());
                println!("recorded: {}", record.is_some());
            }
        }
        TrustAction::Set { path, level } => {
            let trust = ProjectTrust::parse(&level).ok_or_else(|| {
                anyhow::anyhow!("unknown trust level '{level}' (expected trusted or untrusted)")
            })?;
            let p = std::path::Path::new(&path);
            if !p.is_dir() {
                anyhow::bail!("not a directory: {path}");
            }
            let rec = project_trust::set_trust(p, trust).map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "trust: {} -> {} ({}), saved to {}",
                p.display(),
                rec.trust.as_str(),
                rec.updated_at,
                project_trust::store_path().display()
            );
        }
        TrustAction::Clear { path } => {
            let p = std::path::Path::new(&path);
            let removed = project_trust::clear_trust(p).map_err(|e| anyhow::anyhow!("{e}"))?;
            println!(
                "{}",
                if removed {
                    "trust record cleared (project is untrusted)"
                } else {
                    "no trust record for that project"
                }
            );
        }
    }
    Ok(())
}

/// v1.0.117 (M3): print the repository map with the exact numbers that shipped.
///
/// The measurements and the text come from the SAME render, so "it fits in 2k
/// tokens" cannot be a claim about a different string than the one injected
/// into the system prompt.
pub(super) fn cmd_map(dir: &str, budget: usize, print: bool, as_json: bool) -> anyhow::Result<()> {
    let report = close_core::repo_map::render_report(std::path::Path::new(dir), budget);
    if as_json {
        let mut v = close_core::repo_map::report_json(&report);
        v["map"] = serde_json::Value::String(report.text.clone());
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!(
        "map: files={} symbols={} shown={} tokens={} chars={} elapsed_ms={} budget_tokens={}",
        report.files,
        report.symbols,
        report.shown,
        report.tokens,
        report.chars,
        report.elapsed_ms,
        report.budget_tokens
    );
    if print {
        println!("\n{}", report.text);
    }
    Ok(())
}

pub(super) fn evolve() -> anyhow::Result<()> {
    use close_core::compiler::CompilerSupervisor;
    use close_core::dynamic_tool::{abi_template, DynamicTool};
    use close_core::skill::{skill_key, Skill, SkillStore};
    use close_core::tool::{ToolRegistry, ToolSpec};

    let name = "add";
    let description = "Add two integers and return the sum";
    let schema = r#"{"type":"object","required":["a","b"],"properties":{"a":{"type":"integer"},"b":{"type":"integer"}}}"#;
    println!("Agent needs a tool: {} ({})", name, description);

    let key = skill_key(name, description, schema);
    let skill_root = std::env::temp_dir().join("close_evolve_demo");
    let store = SkillStore::new(skill_root.clone())?;

    let skill = match store.get(&key)? {
        Some(s) => {
            println!("Cache hit - reusing compiled skill v{}", s.version);
            s
        }
        None => {
            println!("Cache miss - generating + compiling...");
            let source = abi_template(name, description, r#"format!("sum={}", parse_sum(input))"#);
            let source = source.replace(
                "fn run_body(input: &str) -> String {\n    format!(\"sum={}\", parse_sum(input))\n}",
                "fn parse_sum(input: &str) -> i64 { let mut nums = Vec::new(); for tok in input.split(|c:char| !c.is_ascii_digit() && c!='-') { if let Ok(n)=tok.trim().parse::<i64>(){nums.push(n);} } if nums.len()>=2{nums[0]+nums[1]}else{0} }\n\nfn run_body(input: &str) -> String { format!(\"sum={}\", parse_sum(input)) }",
            );
            let sup = CompilerSupervisor::default();
            let out = skill_root.join(format!("{}.dll", key));
            let result = sup.compile_to_cdylib(&source, &out)?;
            if !result.success {
                println!("Compilation failed:");
                for e in &result.errors {
                    println!("   {}", e.format_for_llm());
                }
                anyhow::bail!("Skill could not be compiled");
            }
            println!("Compiled to {}", out.display());
            let skill = Skill {
                id: key.clone(),
                name: name.to_string(),
                description: description.to_string(),
                source,
                version: 1,
                created_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                artifact: Some(out),
                status: "trial".to_string(),
            };
            store.put(skill)?;
            store
                .get(&key)?
                .ok_or_else(|| anyhow::anyhow!("skill {key} vanished right after it was stored"))?
        }
    };

    let artifact = skill
        .artifact
        .ok_or_else(|| anyhow::anyhow!("no artifact"))?;
    println!("Loading compiled artifact: {}", artifact.display());
    let dynamic_tool = DynamicTool::load(
        &artifact,
        ToolSpec {
            name: name.to_string(),
            description: description.to_string(),
            parameters: serde_json::from_str(schema)?,
        },
    )?;
    let registry = ToolRegistry::new();
    registry.register(dynamic_tool);
    let res = registry.execute(name, serde_json::json!({"a": 20, "b": 22}), "evolve-1")?;
    println!("\nExecuted compiled skill: add(20, 22) -> {}", res.output);
    println!("Self-evolution loop complete");
    Ok(())
}

pub(super) fn providers() -> anyhow::Result<()> {
    // v1.0.122: no local-server scan. A provider is a base URL + wire + model,
    // whether it runs here or in a datacentre; listing configured ones is the
    // whole answer.
    let cfg = load_config();
    let st = style::Style::detect();
    let total = cfg.providers.len() + cfg.profiles.len();
    println!("{}", st.head("providers", &format!("{total} configured")));
    if total == 0 {
        println!(
            "{}",
            st.status(
                style::SYM_IDLE,
                style::Color::Dim,
                "none configured - using defaults"
            )
        );
        return Ok(());
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for p in &cfg.providers {
        let mark = if p.api_key.is_some() {
            st.paint(style::Color::Ok, style::SYM_OK)
        } else {
            st.paint(style::Color::Warn, style::SYM_WARN)
        };
        rows.push(vec![
            mark,
            p.id.clone(),
            format!("{:?}", p.kind),
            st.dim(&close_core::secret_mask::mask(&p.base_url)),
        ]);
    }
    for p in &cfg.profiles {
        let mark = if p.api_key.is_empty() {
            st.paint(style::Color::Warn, style::SYM_WARN)
        } else {
            st.paint(style::Color::Ok, style::SYM_OK)
        };
        rows.push(vec![
            mark,
            p.name.clone(),
            close_core::providers::ApiWire::from_profile(p)
                .as_str()
                .to_string(),
            st.dim(&close_core::secret_mask::mask(&p.base_url)),
        ]);
    }
    print!(
        "{}",
        st.table(&["", "NAME", "WIRE", "BASE URL"], &rows, &[])
    );
    print!("{}", st.note("✓ = key present, ! = no key"));
    Ok(())
}

// ===== v1.0.113 model + usage commands ==================================

pub(super) fn models_list() -> anyhow::Result<()> {
    let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
    let active = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .unwrap_or_default();
    let st = style::Style::detect();
    if cfg.profiles.is_empty() {
        println!("{}", st.head("models list", "0 profiles"));
        println!(
            "{}",
            st.status(style::SYM_IDLE, style::Color::Dim, "no model profiles yet")
        );
        println!();
        print!(
            "{}",
            // The URL is spelled out: a hint cut to `https://…` is a command
            // that cannot be run, which is what `style::fit` exists to avoid.
            st.note(
                "hint: close models add --name work --model gpt-4o \
                 --base-url https://api.openai.com/v1"
            )
        );
        return Ok(());
    }
    println!(
        "{}",
        st.head("models list", &format!("{} profiles", cfg.profiles.len()))
    );
    let mut rows: Vec<Vec<String>> = Vec::new();
    for p in &cfg.profiles {
        let wire = close_core::providers::ApiWire::from_profile(p);
        let model = if p.model.is_empty() {
            "-"
        } else {
            p.model.as_str()
        };
        let name = if p.name == active {
            format!(
                "{} {}",
                st.paint(style::Color::Accent, style::SYM_OK),
                p.name
            )
        } else {
            format!("  {}", p.name)
        };
        let yes_no = |v: bool| {
            if v {
                "yes".to_string()
            } else {
                "no".to_string()
            }
        };
        rows.push(vec![
            name,
            wire.as_str().to_string(),
            model.to_string(),
            yes_no(p.vision),
            yes_no(p.video),
            yes_no(p.audio),
            st.dim(&close_core::secret_mask::mask(&p.base_url)),
        ]);
    }
    print!(
        "{}",
        st.table(
            &["NAME", "WIRE", "MODEL", "VISION", "VIDEO", "AUDIO", "BASE URL"],
            &rows,
            &[]
        )
    );
    print!("{}", st.note("✓ = active profile"));
    Ok(())
}

pub(super) fn models_discover(
    wire: &str,
    base_url: &str,
    api_key: &str,
    json: bool,
) -> anyhow::Result<()> {
    let wire = close_core::providers::ApiWire::from_parts(wire, base_url);
    // Blank/masked key: reuse the stored key for the same endpoint.
    let mut key = api_key.trim().to_string();
    if key.is_empty() || key.contains('*') {
        let cfg = close_core::config::Config::load_user_config().unwrap_or_default();
        if let Some(p) = cfg.profiles.iter().find(|p| {
            p.base_url.trim().eq_ignore_ascii_case(base_url.trim()) && !p.api_key.is_empty()
        }) {
            key = p.api_key.clone();
        }
    }
    let d = close_core::providers::discovery::discover(wire, base_url, &key)?;
    // v1.3.0: what the endpoint said about a model's window is persisted, so
    // the runtime stops guessing from the model name. Only profiles on this
    // endpoint are touched, and only for `window_source == "endpoint"`.
    let mut saved_windows = 0usize;
    if !d.fallback {
        if let Ok(mut cfg) = close_core::config::Config::load_user_config() {
            saved_windows = cfg.apply_discovered_windows(base_url, &d.models);
            if saved_windows > 0 {
                let path = close_core::config::Config::user_data_dir().join("config.toml");
                if let Err(e) = cfg.save(&path) {
                    tracing::warn!(error = %e, "could not persist discovered windows");
                    saved_windows = 0;
                }
            }
        }
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&d)?);
        return Ok(());
    }
    if d.fallback {
        println!("{}", d.message);
    }
    let st = style::Style::detect();
    let rows: Vec<Vec<String>> = d
        .models
        .iter()
        .map(|m| {
            vec![
                m.id.clone(),
                style::thousands(m.context_window as u64),
                if m.vision {
                    "yes".to_string()
                } else {
                    "no".to_string()
                },
            ]
        })
        .collect();
    println!(
        "{}",
        st.head("models discover", &format!("{} models", rows.len()))
    );
    print!("{}", st.table(&["MODEL", "CONTEXT", "VISION"], &rows, &[1]));
    if saved_windows > 0 {
        print!(
            "{}",
            st.note(&format!(
                "endpoint windows saved for {saved_windows} profile(s) — the runtime now uses them"
            ))
        );
    }
    Ok(())
}

/// v4.2.0: edit a saved model profile — the same fields the GUI model page
/// edits (endpoint, model id, wire, context window, vision/video/audio).
/// Only the flags passed are changed; every omitted field keeps its value.
#[allow(clippy::too_many_arguments)]
pub(super) fn models_edit(
    name: &str,
    vendor: Option<&str>,
    base_url: Option<&str>,
    api_key: Option<&str>,
    model: Option<&str>,
    wire: Option<&str>,
    context: Option<u64>,
    vision: Option<&str>,
    video: Option<&str>,
    audio: Option<&str>,
    activate: bool,
) -> anyhow::Result<()> {
    let toggle = |field: &str, raw: &str| -> anyhow::Result<bool> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "yes" => Ok(true),
            "off" | "false" | "0" | "no" => Ok(false),
            _ => anyhow::bail!("{field} must be on | off (got `{}`)", raw.trim()),
        }
    };
    let mut cfg = parity::config_for_write()?;
    let idx = cfg
        .profiles
        .iter()
        .position(|p| p.name == name)
        .ok_or_else(|| anyhow::anyhow!("no profile named '{name}'"))?;
    let mut p = cfg.profiles[idx].clone();
    let mut changed: Vec<String> = Vec::new();
    if let Some(v) = vendor.map(str::trim).filter(|s| !s.is_empty()) {
        if p.vendor != v {
            p.vendor = v.to_string();
            changed.push(format!("vendor={v}"));
        }
    }
    if let Some(v) = base_url.map(str::trim).filter(|s| !s.is_empty()) {
        if p.base_url != v {
            p.base_url = v.to_string();
            changed.push(format!("base_url={v}"));
        }
    }
    if let Some(v) = model.map(str::trim).filter(|s| !s.is_empty()) {
        if p.model != v {
            p.model = v.to_string();
            changed.push(format!("model={v}"));
        }
    }
    if let Some(v) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
        if v.contains('*') {
            anyhow::bail!("api-key looks masked (contains *); pass the full key");
        }
        p.api_key = v.to_string();
        p.api_key_ref = None;
        changed.push("api_key=****".to_string());
    }
    if let Some(v) = wire.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = close_core::providers::ApiWire::from_parts(v, &p.base_url);
        let stored = if normalized == close_core::providers::ApiWire::OpenAi && v.eq_ignore_ascii_case("auto") {
            String::new()
        } else {
            normalized.as_str().to_string()
        };
        if p.wire_api != stored {
            p.wire_api = stored;
            changed.push(format!("wire={v}"));
        }
    }
    if let Some(v) = vision {
        let on = toggle("vision", v)?;
        p.vision = on;
        changed.push(format!("vision={}", if on { "on" } else { "off" }));
    }
    if let Some(v) = video {
        let on = toggle("video", v)?;
        p.video = on;
        changed.push(format!("video={}", if on { "on" } else { "off" }));
    }
    if let Some(v) = audio {
        let on = toggle("audio", v)?;
        p.audio = on;
        changed.push(format!("audio={}", if on { "on" } else { "off" }));
    }
    if let Some(v) = context {
        let ctx = if v == 0 {
            close_core::config::known_context_window(&p.model).unwrap_or(128_000)
        } else {
            v
        };
        if p.context_window != ctx {
            p.context_window = ctx;
            changed.push(format!("context={ctx}"));
        }
    }
    if changed.is_empty() && !activate {
        anyhow::bail!("nothing to change for '{name}' — pass at least one field flag");
    }
    let is_active = activate
        || cfg
            .model
            .as_ref()
            .and_then(|m| m.active_profile.as_deref())
            == Some(name);
    cfg.profiles[idx] = p.clone();
    if is_active {
        let mut m = cfg.model.clone().unwrap_or_default();
        // v4.2.1: mirror the profile's credential fields together, so a
        // keyring-backed profile replaces the old [model] slot and a fresh
        // key can never be overwritten by the previous keyring reference.
        m.mirror_profile(&p);
        if p.context_window > 0 {
            m.context_window = Some(p.context_window);
        }
        cfg.model = Some(m);
    }
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let warnings = cfg.save_reporting(&path)?;
    println!(
        "updated model '{}' · {} · {}{}",
        p.name,
        p.model,
        if changed.is_empty() { "(activated)".to_string() } else { changed.join(" ") },
        if is_active { " · active" } else { "" }
    );
    for w in warnings {
        println!("warning: {w}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]

pub(super) fn models_add(
    name: &str,
    vendor: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    wire: &str,
    context: u64,
    vision: bool,
    video: bool,
    audio: bool,
    activate: bool,
) -> anyhow::Result<()> {
    if name.trim().is_empty() {
        anyhow::bail!("--name is required");
    }
    if model.trim().is_empty() {
        anyhow::bail!("--model is required (the wire model id)");
    }
    let mut cfg = parity::config_for_write()?;
    let existing = cfg.profiles.iter().find(|p| p.name == name).cloned();
    let wire_api = close_core::providers::ApiWire::from_parts(wire, base_url);
    // v1.0.113 P1: only inherit a stored key from the SAME endpoint. A blank
    // key on a new base URL must stay blank, never copy another provider's key.
    let target_base = base_url.trim().trim_end_matches('/');
    let same_endpoint = |candidate: &str| {
        !target_base.is_empty()
            && candidate
                .trim()
                .trim_end_matches('/')
                .eq_ignore_ascii_case(target_base)
    };
    let shared_endpoint_key = cfg
        .profiles
        .iter()
        .find(|p| p.name != name && !p.api_key.is_empty() && same_endpoint(&p.base_url))
        .map(|p| p.api_key.clone());
    let keep_stored = api_key.trim().is_empty() || api_key.contains('*');
    // v4.2.1: editing an existing profile keeps its own credential slot (never
    // another profile's or the stale legacy [model] key). A brand-new profile
    // may reuse a same-endpoint profile key, never [model].
    let (key, key_ref) = if keep_stored {
        match existing.as_ref() {
            Some(p) if same_endpoint(&p.base_url) => match p.api_key_ref.clone() {
                Some(reference) => (String::new(), Some(reference)),
                None => (p.api_key.clone(), None),
            },
            Some(_) => (String::new(), None),
            None => (shared_endpoint_key.unwrap_or_default(), None),
        }
    } else {
        (api_key.trim().to_string(), None)
    };
    let vendor_id = if vendor.trim().is_empty() {
        existing
            .as_ref()
            .map(|p| p.vendor.clone())
            .unwrap_or_else(|| "custom".to_string())
    } else {
        vendor.trim().to_string()
    };
    let ctx = if context > 0 {
        context
    } else {
        existing
            .as_ref()
            .map(|p| p.context_window)
            .filter(|n| *n > 0)
            .or_else(|| close_core::config::known_context_window(model))
            .unwrap_or(128_000)
    };
    let profile = close_core::config::ModelProfile {
        name: name.trim().to_string(),
        vendor: vendor_id,
        base_url: base_url.trim().to_string(),
        api_key_ref: key_ref,
        api_key: key,
        model: model.trim().to_string(),
        vision,
        video,
        audio,
        reasoning: close_core::config::ReasoningMode::Auto,
        effort: existing
            .as_ref()
            .map(|p| p.effort)
            .unwrap_or(close_core::config::ReasoningEffort::High),
        context_window: ctx,
        thinking_wire: existing
            .as_ref()
            .map(|p| p.thinking_wire.clone())
            .unwrap_or_default(),
        wire_api: wire_api.as_str().to_string(),
        ..Default::default()
    };
    cfg.profiles.retain(|p| p.name != profile.name);
    cfg.profiles.push(profile.clone());
    if activate {
        let mut m = cfg.model.clone().unwrap_or_default();
        // v4.2.1: mirror key AND api_key_ref; a stale keyring:model reference
        // used to be left behind after activating a keyring-backed profile.
        m.mirror_profile(&profile);
        cfg.model = Some(m);
    }
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    cfg.save(&path)?;
    println!(
        "saved model '{}' · {} · {} · wire={}{}",
        profile.name,
        profile.model,
        profile.base_url,
        profile.wire_api,
        if activate { " · active" } else { "" }
    );
    Ok(())
}

pub(super) fn models_use(name: &str) -> anyhow::Result<()> {
    let mut cfg = parity::config_for_write()?;
    let p = cfg
        .profiles
        .iter()
        .find(|p| p.name == name)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no profile named '{name}'"))?;
    let mut m = cfg.model.clone().unwrap_or_default();
    // v4.2.1: mirror the profile's key and reference together. Keeping the old
    // [model] key/reference when the profile was keyring-backed (or empty) was
    // the CLI half of the slot-crosstalk bug.
    m.mirror_profile(&p);
    cfg.model = Some(m);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    cfg.save(&path)?;
    println!("active model: {} ({})", p.name, p.model);
    Ok(())
}

/// v1.0.113 P1 (review N1): removing the active profile must clear the legacy
/// [model] endpoint + credential too, exactly like the GUI delete path.
pub(super) fn clear_legacy_model_for(cfg: &mut close_core::config::Config, name: &str) {
    if let Some(m) = cfg.model.as_mut() {
        if m.active_profile.as_deref() == Some(name) {
            m.active_profile = None;
            m.base_url.clear();
            m.model_name.clear();
            m.api_key.clear();
            // v4.2.1: clear the reference too, or the next load resolves the
            // removed profile's key straight back into [model].
            m.api_key_ref = None;
            m.wire_api.clear();
        }
    }
}

pub(super) fn models_remove(name: &str) -> anyhow::Result<()> {
    let mut cfg = parity::config_for_write()?;
    let before = cfg.profiles.len();
    cfg.profiles.retain(|p| p.name != name);
    if cfg.profiles.len() == before {
        anyhow::bail!("no profile named '{name}'");
    }
    clear_legacy_model_for(&mut cfg, name);
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    cfg.save(&path)?;
    println!("removed model '{name}'");
    Ok(())
}

pub(super) fn cmd_usage(days: u32, json: bool) -> anyhow::Result<()> {
    let db = close_gui::db::Db::open()?;
    let v = db.usage_summary(days)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    let st = style::Style::detect();
    let num = |b: &serde_json::Value, k: &str| b.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
    println!("{}", st.head("usage", &format!("last {days} days")));
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (label, key) in [
        ("Today", "today"),
        ("Last 7 days", "week"),
        ("Last 30 days", "month"),
        ("All time", "all"),
    ] {
        if let Some(b) = v.get(key) {
            rows.push(vec![
                label.to_string(),
                style::thousands(num(b, "total_tokens")),
                st.dim(&format!(
                    "{} in / {} out",
                    style::thousands(num(b, "prompt_tokens")),
                    style::thousands(num(b, "completion_tokens"))
                )),
                format!("{} turns", num(b, "turns")),
            ]);
        }
    }
    print!(
        "{}",
        st.table(&["WINDOW", "TOKENS", "SPLIT", "TURNS"], &rows, &[1])
    );
    if let Some(models) = v.get("models").and_then(|m| m.as_array()) {
        if !models.is_empty() {
            println!();
            println!(
                "{}",
                st.head("by model", &format!("{} models", models.len()))
            );
            let rows: Vec<Vec<String>> = models
                .iter()
                .map(|m| {
                    vec![
                        style::fit(
                            m.get("model").and_then(|x| x.as_str()).unwrap_or("-"),
                            st.width().saturating_sub(24),
                        ),
                        style::thousands(num(m, "total_tokens")),
                        format!("{} turns", num(m, "turns")),
                    ]
                })
                .collect();
            print!("{}", st.table(&["MODEL", "TOKENS", "TURNS"], &rows, &[1]));
        }
    }
    Ok(())
}

pub(super) fn save_advisor(cfg: &close_core::config::Config) -> anyhow::Result<()> {
    let path = close_core::config::Config::user_data_dir().join("config.toml");
    cfg.save(&path)
        .map_err(|e| anyhow::anyhow!("could not write {}: {e}", path.display()))
}

pub(super) fn cmd_advisor_use(profile: Option<&str>) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let mut cfg = parity::config_for_write()?;
    let st = style::Style::detect();
    if cfg.profiles.is_empty() {
        anyhow::bail!("no [[profiles]] in config.toml — add a model first (close models add …)");
    }
    let worker = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.clone())
        .filter(|n| cfg.profiles.iter().any(|p| &p.name == n))
        .or_else(|| cfg.profiles.first().map(|p| p.name.clone()))
        .unwrap_or_default();

    let chosen = match profile {
        Some(p) => p.trim().to_string(),
        None => {
            println!("{}", st.head("advisor use", "pick a model"));
            for (i, p) in cfg.profiles.iter().enumerate() {
                let mark = if p.name == worker {
                    "  (the worker itself)"
                } else {
                    ""
                };
                let cur = if cfg.advisor.profile == p.name {
                    "  ← current"
                } else {
                    ""
                };
                println!("  {}) {} · {}{}{}", i + 1, p.name, p.model, mark, cur);
            }
            println!("  q) cancel");
            if !std::io::stdin().is_terminal() {
                anyhow::bail!("no profile given and stdin is not a terminal; pass one: close advisor use <name>");
            }
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let pick = line.trim();
            if pick.eq_ignore_ascii_case("q") || pick.is_empty() {
                println!("{}", st.note("cancelled"));
                return Ok(());
            }
            let idx: usize = pick
                .parse()
                .map_err(|_| anyhow::anyhow!("not a number: {pick}"))?;
            cfg.profiles
                .get(idx.saturating_sub(1))
                .map(|p| p.name.clone())
                .ok_or_else(|| anyhow::anyhow!("no profile #{}", idx))?
        }
    };

    if !cfg.profiles.iter().any(|p| p.name == chosen) {
        anyhow::bail!("no profile named {chosen:?}; run `close models list`");
    }
    if chosen == worker {
        anyhow::bail!(
            "{chosen} is the model doing the work — pick a different one (a self-review is refused at load time)"
        );
    }
    cfg.advisor.profile = chosen.clone();
    cfg.advisor.enabled = true;
    save_advisor(&cfg)?;
    println!(
        "{}",
        st.status(
            style::SYM_OK,
            style::Color::Ok,
            &format!("advisor is now {chosen} (next turn)")
        )
    );
    Ok(())
}

pub(super) fn turn_metrics_line(o: &close_core::agent::AgentOutcome) -> String {
    let ttft = if o.ttft_ms > 0 {
        format!("TTFT {:.1}s", o.ttft_ms as f64 / 1000.0)
    } else {
        "TTFT -".to_string()
    };
    let rate = if o.generation_ms > 0 && o.total_completion_tokens > 0 {
        format!(
            "{} token/s",
            ((o.total_completion_tokens as f64) / (o.generation_ms as f64 / 1000.0)).round() as u64
        )
    } else {
        "- token/s".to_string()
    };
    let total = o.total_prompt_tokens + o.total_completion_tokens;
    let total_s = if total >= 1_000_000 {
        format!("{:.1}M", total as f64 / 1e6)
    } else if total >= 1_000 {
        format!("{:.1}k", total as f64 / 1e3)
    } else {
        total.to_string()
    };
    let cache = if o.total_prompt_tokens > 0 {
        if o.total_cache_read_tokens > 0 {
            format!(
                "cache hit {}%",
                (100 * o.total_cache_read_tokens / o.total_prompt_tokens).min(100)
            )
        } else {
            "no cache hit".to_string()
        }
    } else {
        "cache -".to_string()
    };
    format!("{ttft} · {rate} | {total_s} tok · {cache}")
}

/// v1.3.0: the handshake file the GUI publishes at boot.
pub(super) fn runtime_handle() -> Option<serde_json::Value> {
    let path = close_core::paths::data_root().join("runtime.json");
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(super) fn running_app() -> anyhow::Result<AppHandle> {
    let h = runtime_handle().ok_or_else(|| {
        anyhow::anyhow!("the app is not running (no runtime.json); start it first")
    })?;
    let port = h.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
    let token = h
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if port == 0 || token.is_empty() {
        anyhow::bail!("runtime.json is incomplete; restart the app");
    }
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let alive = client
        .get(format!("{base}/api/state"))
        .bearer_auth(&token)
        .timeout(std::time::Duration::from_secs(3))
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    if !alive {
        anyhow::bail!("runtime.json points at port {port}, but no app is answering (stale file)");
    }
    Ok(AppHandle {
        base,
        token,
        client,
    })
}

// ---- v5.3.1: user-visible git worktrees -----------------------------------

/// One worktree entry, as `close worktree list --json` prints it.
fn worktree_entry_json(
    repo: &std::path::Path,
    info: &close_core::worktree::WorktreeInfo,
    in_pool: bool,
) -> serde_json::Value {
    serde_json::json!({
        "path": info.path.to_string_lossy(),
        "head": info.head,
        "branch": info.branch,
        "detached": info.detached,
        "bare": info.bare,
        "locked": info.locked,
        "prunable": info.prunable,
        "pool": in_pool,
        "repo": repo.to_string_lossy(),
    })
}

/// Whether a worktree path belongs to the repository's Close pool
/// (`.agents/worktrees/`).
fn worktree_in_pool(repo: &std::path::Path, path: &std::path::Path) -> bool {
    let root = close_core::session_worktree::pool_root(repo);
    // git reports the RESOLVED path, and on macOS /var is a symlink to
    // /private/var - canonicalize the pool root (and the candidate) or every
    // pool entry would look foreign.
    let root = root.canonicalize().unwrap_or(root);
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let norm = canonical.to_string_lossy().replace('\\', "/");
    let root_norm = root.to_string_lossy().replace('\\', "/");
    norm == root_norm || norm.starts_with(&format!("{root_norm}/"))
}

/// Resolve the repository for a `--dir` argument.
fn worktree_repo(dir: &str) -> anyhow::Result<std::path::PathBuf> {
    close_core::worktree::repo_root(std::path::Path::new(dir)).ok_or_else(|| {
        anyhow::anyhow!("--dir {dir}: no git repository found")
    })
}

/// The pool path of a named worktree.
fn worktree_pool_path(
    repo: &std::path::Path,
    name: &str,
) -> anyhow::Result<std::path::PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') || trimmed == "." || trimmed == ".." {
        anyhow::bail!("--worktree-name '{trimmed}': a plain name is required (it becomes a directory in the pool)");
    }
    Ok(close_core::session_worktree::pool_root(repo).join(trimmed))
}

/// v5.3.1: `close worktree` - list, create, inspect and remove the
/// user-visible git worktrees. Creating one never touches the main checkout;
/// removing one is refused while git still sees unmerged work, unless
/// --force says otherwise. Nothing here ever merges.
pub(super) fn cmd_worktree(action: WorktreeAction) -> anyhow::Result<()> {
    match action {
        WorktreeAction::List { dir, json } => {
            let repo = worktree_repo(&dir)?;
            let list = close_core::worktree::list(&repo)?;
            if json {
                let entries: Vec<serde_json::Value> = list
                    .iter()
                    .map(|info| worktree_entry_json(&repo, info, worktree_in_pool(&repo, &info.path)))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&entries)?);
                return Ok(());
            }
            let s = style::Style::detect();
            if list.is_empty() {
                println!("(no worktrees; the repository has only its main checkout)");
                return Ok(());
            }
            for info in &list {
                let tag = if worktree_in_pool(&repo, &info.path) { " [close pool]" } else { "" };
                let branch = info.branch.clone().unwrap_or_else(|| "(detached)".to_string());
                println!("{}  {}{}", info.path.display(), branch, tag);
            }
            Ok(())
        }
        WorktreeAction::New {
            name,
            branch,
            base_ref,
            dir,
            json,
        } => {
            let repo = worktree_repo(&dir)?;
            let name = name.trim().to_string();
            if name.is_empty() {
                anyhow::bail!("--name is required (it becomes the directory name and the branch suffix)");
            }
            let path = worktree_pool_path(&repo, &name)?;
            let branch = branch
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| close_core::worktree::branch_name(&name));
            let base_ref = base_ref
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| "HEAD".to_string());
            let reused = path.exists();
            // One implementation for every front end: the core enter path
            // enforces the pool containment, reuses an existing worktree of
            // THIS repository, refuses a foreign directory and keeps the pool
            // out of `git status` via .git/info/exclude.
            let entered = close_core::session_worktree::enter(
                &format!("cli-worktree-{}", std::process::id()),
                &repo,
                &name,
                &branch,
                &base_ref,
            )
            .map_err(|e| anyhow::anyhow!("could not create the worktree: {e}"))?;
            let path = entered.path;
            let branch = entered.branch;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "name": name,
                        "path": path.to_string_lossy(),
                        "branch": branch,
                        "base_ref": base_ref,
                        "reused": reused,
                        "repo": repo.to_string_lossy(),
                    }))?
                );
                return Ok(());
            }
            let s = style::Style::detect();
            let verb = if reused { "reused worktree" } else { "created worktree" };
            println!("{}", s.status(style::SYM_OK, style::Color::Ok, &verb));
            println!("{}", s.note(&format!("path: {}", path.display())));
            println!("{}", s.note(&format!("branch: {branch}")));
            println!("{}", s.note("hint: close ask --worktree <name> \"...\" runs a turn inside it"));
            Ok(())
        }
        WorktreeAction::Status { name, dir, json } => {
            let repo = worktree_repo(&dir)?;
            let path = worktree_pool_path(&repo, &name)?;
            if !path.exists() {
                anyhow::bail!("no worktree named '{}' in the pool; create one with `close worktree new --name {}`", name.trim(), name.trim());
            }
            let diff = close_core::worktree::diff_summary(&repo, &path)
                .map_err(|e| anyhow::anyhow!("could not compare the worktree: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "name": name.trim(),
                        "path": path.to_string_lossy(),
                        "files": diff.files,
                        "insertions": diff.insertions,
                        "deletions": diff.deletions,
                        "binary_files": diff.binary_files,
                    }))?
                );
                return Ok(());
            }
            let s = style::Style::detect();
            println!("{}", s.note(&format!("path: {}", path.display())));
            println!(
                "{}",
                s.note(&format!(
                    "changed: {} files, +{}-{} ({} binary)",
                    diff.files, diff.insertions, diff.deletions, diff.binary_files
                ))
            );
            Ok(())
        }
        WorktreeAction::Remove {
            name,
            force,
            dir,
            json,
        } => {
            let repo = worktree_repo(&dir)?;
            let path = worktree_pool_path(&repo, &name)?;
            if !path.exists() {
                anyhow::bail!("no worktree named '{}' in the pool", name.trim());
            }
            close_core::worktree::remove(&repo, &path, force)
                .map_err(|e| anyhow::anyhow!("could not remove the worktree: {e}"))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "removed": path.to_string_lossy(),
                        "forced": force,
                    }))?
                );
                return Ok(());
            }
            let s = style::Style::detect();
            println!("{}", s.status(style::SYM_OK, style::Color::Ok, &format!("removed worktree {}", path.display())));
            Ok(())
        }
    }
}

#[cfg(test)]
mod v431_ask_order_tests {
    use super::*;
    use close_cli::headless::RunEvent;

    fn reasoning(delta: &str) -> RunEvent {
        RunEvent::ReasoningDelta {
            session_id: "s".into(),
            turn_id: "t".into(),
            delta: delta.into(),
        }
    }

    fn tool(name: &str) -> RunEvent {
        RunEvent::ToolFinished {
            session_id: "s".into(),
            turn_id: "t".into(),
            call_id: format!("c-{name}"),
            name: name.into(),
            args: "{}".into(),
            status: "ok".into(),
            ok: true,
            duration_ms: 1,
            result: "ok".into(),
        }
    }

    #[test]
    fn thinking_flushes_before_each_tool_call_in_order() {
        let mut pending = String::new();
        let mut lines = Vec::new();
        lines.extend(ask_event_lines(&reasoning("step one thought"), &mut pending, true));
        lines.extend(ask_event_lines(&tool("run_shell"), &mut pending, true));
        lines.extend(ask_event_lines(&reasoning("step two thought"), &mut pending, true));
        lines.extend(ask_event_lines(&tool("read_file"), &mut pending, true));
        lines.extend(take_thinking_lines(&mut pending).into_iter().map(AskLine::Stdout));
        let kinds: Vec<String> = lines
            .iter()
            .map(|l| match l {
                AskLine::Stdout(s) => format!("out:{s}"),
                AskLine::ToolTrace { name, .. } => format!("tool:{name}"),
            })
            .collect();
        let pos = |needle: &str| {
            kinds
                .iter()
                .position(|k| k.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}: {kinds:?}"))
        };
        let t1 = pos("step one thought");
        let tool1 = pos("tool:run_shell");
        let t2 = pos("step two thought");
        let tool2 = pos("tool:read_file");
        assert!(t1 < tool1, "first thought must precede its tool: {kinds:?}");
        assert!(tool1 < t2, "second thought must come after first tool: {kinds:?}");
        assert!(t2 < tool2, "second thought must precede its tool: {kinds:?}");
        assert_eq!(kinds.iter().filter(|k| k.contains("step one thought")).count(), 1);
        assert_eq!(kinds.iter().filter(|k| k.contains("step two thought")).count(), 1);
    }

    #[test]
    fn tail_thought_is_flushed_once_before_the_answer() {
        let mut pending = String::new();
        assert!(ask_event_lines(&reasoning("final thought"), &mut pending, true).is_empty());
        let tail = take_thinking_lines(&mut pending);
        assert_eq!(tail, vec!["--------------------------------------", "Thinking:", "final thought"]);
        assert!(take_thinking_lines(&mut pending).is_empty(), "must not print twice");
    }
}
