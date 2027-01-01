//! v3.1.2 — CLI commands for automation (schedule / goal / team / workflow / webhook).
//!
//! Every command reads and writes the SAME durable JSON stores and SQLite rows
//! the GUI server and the model tools use, so a task created in the terminal is
//! visible in the app and vice versa.

use anyhow::{bail, Context, Result};
use close_core::automation::goal;
use close_core::automation::ralph::{self, RalphSettings};
use close_core::automation::schedule::{self, ScheduleCreateRequest, ScheduleListFilter, SchedulePatch, ScheduleTarget};
use close_core::automation::schedule_time::Timing;
use close_core::automation::team::{self, TeamListFilter, TeamUpdateRequest};
use close_core::automation::webhook::{self, WebhookAction, WebhookExecutor};
use close_core::automation::workflow::{self, AgentCall, RunOptions, RunStatus};
use close_core::automation::{iso_utc, now_ms};
use close_cli::shared;
use close_gui::db::BgJobInsert;
use close_gui::state::ServerState;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn st() -> crate::style::Style {
    crate::style::Style::detect()
}

fn print_json(v: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn now() -> String {
    close_gui::now_iso()
}

fn active_or(explicit: Option<&str>) -> String {
    match explicit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => {
            let state = shared::open_headless_state().ok();
            state
                .and_then(|s| {
                    let a = s.active_session_id();
                    if a.is_empty() { None } else { Some(a) }
                })
                .unwrap_or_else(|| "default".to_string())
        }
    }
}

fn style_idle() -> &'static str {
    crate::style::SYM_IDLE
}

fn timing_from_flags(
    rrule: &Option<String>,
    after: &Option<u64>,
    every: &Option<u64>,
    at: &Option<String>,
    daily: &Option<String>,
    weekly: &Option<String>,
    weekdays: &Option<String>,
    cron: &Option<String>,
    timezone: &Option<String>,
) -> Result<Option<Timing>> {
    let tz = timezone.clone().unwrap_or_else(|| "UTC".to_string());
    let mut picked: Vec<Timing> = Vec::new();
    if let Some(r) = rrule {
        picked.push(Timing::Rrule { rrule: r.clone() });
    }
    if let Some(s) = after {
        picked.push(Timing::After { after_seconds: *s });
    }
    if let Some(s) = every {
        picked.push(Timing::Every { every_seconds: *s });
    }
    if let Some(a) = at {
        picked.push(Timing::At { at: a.clone() });
    }
    if let Some(t) = daily {
        picked.push(Timing::Daily { time: t.clone(), time_zone: tz.clone() });
    }
    if let Some(t) = weekly {
        let days: Vec<u8> = weekdays
            .clone()
            .unwrap_or_default()
            .split(',')
            .filter_map(|d| d.trim().parse::<u8>().ok())
            .collect();
        picked.push(Timing::Weekly { time: t.clone(), time_zone: tz.clone(), weekdays: days });
    }
    if let Some(expr) = cron {
        picked.push(Timing::Cron { expression: expr.clone(), time_zone: tz });
    }
    if picked.len() > 1 {
        bail!("specify exactly one timing rule (rrule / after / every / at / daily / weekly / cron)");
    }
    Ok(picked.into_iter().next())
}

fn target_from_string(choice: &str, session: &str) -> Result<ScheduleTarget> {
    let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());
    match choice {
        "this_session" | "session" => Ok(ScheduleTarget::Session { session_id: session.to_string() }),
        "new_once" => Ok(ScheduleTarget::NewOnce { session_id: String::new(), cwd }),
        "new" => Ok(ScheduleTarget::New { cwd }),
        other => bail!("target must be this_session, new_once or new ({other:?})"),
    }
}

fn insert_bg_job(
    state: &Arc<ServerState>,
    session: &str,
    kind: &str,
    tool: &str,
    task_id: &str,
    prompt: &str,
    summary: &str,
) {
    let id = format!("cli-{}", uuid::Uuid::new_v4().simple());
    let ts = now();
    let insert = BgJobInsert {
        id: id.clone(),
        session_id: session.to_string(),
        task_id: Some(task_id.to_string()),
        parent_job_id: None,
        depth: 0,
        kind: kind.to_string(),
        tool: Some(tool.to_string()),
        args_json: Some(serde_json::json!({"taskId": task_id, "source": "cli"}).to_string()),
        prompt: Some(prompt.to_string()),
        started_at: ts.clone(),
        deadline_at: None,
        on_finish: "silent".into(),
        on_deadline: "report".into(),
        wake_prompt: None,
        output_path: None,
        read_only: false,
        cwd: Some(
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".into()),
        ),
    };
    let _ = state.db.bg_insert_job(&insert, None);
    let _ = state.db.bg_mark_running(&id, &ts);
    let short: String = summary.chars().take(400).collect();
    let _ = state
        .db
        .bg_set_terminal_if_active(&id, "succeeded", Some(0), &ts, Some(&short), None);
}

/// Persist a user message into a session row (CLI delivery path; no runtime
/// worker is running in this process). Creates the session when missing.
fn persist_user_message(state: &Arc<ServerState>, session: &str, title: &str, prompt: &str) -> Result<()> {
    let ts = now();
    if !state.db.session_exists(session).unwrap_or(false) {
        state.db.create_session(session, title, &ts)?;
    }
    state.db.add_message(session, "user", prompt, None, &ts)?;
    state.db.touch_session(session, &ts)?;
    Ok(())
}

/// `close automation` — one entry point over the five durable automation
/// stores (schedules, goals, team tasks, workflows, webhooks). This is the CLI
/// twin of the TUI `/automation` panel and the GUI Automation drawer: the
/// overview prints the same five section names in the same order, and every
/// section subcommand forwards to the existing list command so the output can
/// never drift from `close schedule list` / `close team list` / etc.
pub fn automation_overview(json: bool) -> Result<()> {
    let lang = crate::i18n::detect();
    let sid = active_or(None);
    let root = active_or(None);
    let sched_total = schedule::list(&ScheduleListFilter {
        active: None,
        limit: Some(1),
        offset: None,
    })?
    .total;
    let goal_rec = goal::get(&sid)?;
    let team_v = team::list(
        &root,
        &TeamListFilter {
            status: None,
            owner: None,
            unowned: None,
            ready: None,
            cursor: None,
            limit: None,
        },
    )?;
    let team_total = team_v["tasks"].as_array().map(|a| a.len()).unwrap_or(0);
    let defs = workflow::list_definitions()?;
    let runs = workflow::list_runs(10)?;
    let rules = webhook::list_rules()?;
    let notices = webhook::list_notifications(false, 100)?;
    let unread = notices.iter().filter(|n| !n.read).count();

    if json {
        return print_json(&serde_json::json!({
            "ok": true,
            "session": sid,
            "team_root": root,
            "schedules": { "total": sched_total },
            "goal": {
                "session": sid,
                "present": goal_rec.is_some(),
                "phase": goal_rec.as_ref().map(|g| g.phase.as_str()),
                "objective": goal_rec.as_ref().map(|g| g.objective.clone()),
            },
            "team": { "root": root, "total": team_total },
            "workflows": { "definitions": defs.len(), "runs": runs.len() },
            "webhooks": { "rules": rules.len(), "unread": unread },
        }));
    }

    let tr = |key: &'static str| crate::i18n::t(lang, key);
    let s = st();
    println!("{}", s.head(&tr("automation.title"), &tr("automation.subtitle")));
    let goal_cell = match &goal_rec {
        Some(g) => g.phase.as_str().to_string(),
        None => "-".to_string(),
    };
    let webhook_cell = format!("{}{}", rules.len(), if unread > 0 { format!(" ({} {})", unread, tr("automation.unread")) } else { String::new() });
    let rows: Vec<(String, String, &str)> = vec![
        (tr("automation.schedules"), sched_total.to_string(), "close automation schedules"),
        (tr("automation.goals"), goal_cell, "close automation goals"),
        (tr("automation.team"), team_total.to_string(), "close automation team"),
        (tr("automation.workflows"), format!("{} / {}", defs.len(), runs.len()), "close automation workflows"),
        (tr("automation.webhooks"), webhook_cell, "close automation webhooks"),
    ];
    println!();
    for (label, count, cmd) in &rows {
        println!("  {:<14} {:<12} {}", label, count, s.dim(cmd));
    }
    println!();
    println!("{}", s.note(&tr("automation.hint")));
    Ok(())
}

// ---------------------------------------------------------------------------
// Schedule CLI
// ---------------------------------------------------------------------------

pub fn schedule_list(active: bool, inactive: bool, limit: usize, offset: usize, json: bool) -> Result<()> {
    let filter = ScheduleListFilter {
        active: if active { Some(true) } else if inactive { Some(false) } else { None },
        limit: Some(limit),
        offset: Some(offset),
    };
    let page = schedule::list(&filter)?;
    if json {
        return print_json(&serde_json::json!({
            "items": page.items.iter().map(schedule::model_task).collect::<Vec<_>>(),
            "shown": page.shown, "total": page.total, "limit": page.limit, "offset": page.offset,
        }));
    }
    let s = st();
    println!("{}", s.head("schedule list", &format!("{} task(s)", page.total)));
    if page.items.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no scheduled tasks"));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = page
        .items
        .iter()
        .map(|t| {
            vec![
                t.id.clone(),
                t.status.as_str().to_string(),
                t.timing.kind_str().to_string(),
                t.scheduled_at_iso(),
                t.title.clone(),
            ]
        })
        .collect();
    println!();
    print!("{}", s.table(&["id", "status", "kind", "next (UTC)", "title"], &rows, &[]));
    Ok(())
}

pub fn schedule_view(id: &str, json: bool) -> Result<()> {
    let Some(rec) = schedule::view(id)? else {
        bail!("schedule_not_found: no scheduled task with id {id}");
    };
    if json {
        return print_json(&schedule::model_task(&rec));
    }
    let s = st();
    println!("{}", s.head("schedule view", id));
    println!("  title        {}", rec.title);
    println!("  status       {}", rec.status.as_str());
    println!("  timing       {} ({})", rec.timing.kind_str(), rec.timing.zone_label());
    println!("  next (UTC)   {}", rec.scheduled_at_iso());
    println!("  next (local) {}", rec.scheduled_at_local());
    println!("  target       {}", rec.target.kind_str());
    println!("  prompt       {}", rec.prompt);
    if let Some(err) = &rec.last_error {
        println!("  last error   {err}");
    }
    Ok(())
}

pub fn schedule_create(
    title: &str,
    prompt: &str,
    timing: Timing,
    target: &str,
    session: Option<&str>,
    json: bool,
) -> Result<()> {
    let sid = active_or(session);
    let rec = schedule::create(ScheduleCreateRequest {
        title: title.to_string(),
        prompt: prompt.to_string(),
        timing,
        target: target_from_string(target, &sid)?,
    })?;
    if json {
        return print_json(&schedule::model_task(&rec));
    }
    let s = st();
    println!(
        "{}",
        s.status(
            crate::style::SYM_OK,
            crate::style::Color::Ok,
            &format!("scheduled {} ({})", rec.id, rec.title)
        )
    );
    println!("{}", s.note(&format!("next: {} (UTC)", rec.scheduled_at_iso())));
    Ok(())
}

pub fn schedule_edit(
    id: &str,
    title: Option<String>,
    prompt: Option<String>,
    timing: Option<Timing>,
    target: Option<String>,
    pause: bool,
    resume: bool,
    expected_updated_at: Option<&str>,
    session: Option<&str>,
    json: bool,
) -> Result<()> {
    if pause && resume {
        bail!("--pause and --resume cannot be combined");
    }
    let mut patch = SchedulePatch { title, prompt, timing, active: None, target: None };
    if let Some(t) = target {
        let sid = active_or(session);
        patch.target = Some(target_from_string(&t, &sid)?);
    }
    if pause {
        patch.active = Some(false);
    }
    if resume {
        patch.active = Some(true);
    }
    let out = schedule::edit_at(id, Some(&patch), false, expected_updated_at, None, now_ms())?;
    match out {
        schedule::ScheduleEditOutcome::Updated(rec) => {
            if json {
                return print_json(&schedule::model_task(&rec));
            }
            let s = st();
            println!(
                "{}",
                s.status(
                    crate::style::SYM_OK,
                    crate::style::Color::Ok,
                    &format!("updated {} -> {} (next {})", rec.id, rec.status.as_str(), rec.scheduled_at_iso())
                )
            );
            Ok(())
        }
        _ => bail!("unexpected edit outcome"),
    }
}

pub fn schedule_delete(id: &str, expected_updated_at: Option<&str>, json: bool) -> Result<()> {
    let out = schedule::delete(id, expected_updated_at, now_ms())?;
    match out {
        schedule::ScheduleEditOutcome::Deleted { id } => {
            if json {
                return print_json(&serde_json::json!({"id": id, "deleted": true}));
            }
            let s = st();
            println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("deleted {id}")));
            Ok(())
        }
        _ => bail!("unexpected delete outcome"),
    }
}

fn cli_deliver(
    state: &Arc<ServerState>,
    task: &schedule::ScheduleRecord,
    target: &str,
    new_session: bool,
    _occ: i64,
) -> std::result::Result<(), String> {
    let ts = now();
    if new_session || !state.db.session_exists(target).unwrap_or(false) {
        let title: String = format!("⏰ {}", task.title.chars().take(60).collect::<String>());
        state
            .db
            .create_session(target, &title, &ts)
            .map_err(|e| format!("cannot create target session: {e}"))?;
    }
    state
        .db
        .add_message(target, "user", &task.prompt, None, &ts)
        .map_err(|e| format!("cannot persist scheduled prompt: {e}"))?;
    let _ = state.db.touch_session(target, &ts);
    insert_bg_job(
        state,
        target,
        "schedule",
        "schedule",
        &task.id,
        &task.prompt,
        &format!("scheduled occurrence persisted for {target} (CLI delivery)"),
    );
    Ok(())
}

pub fn schedule_run(id: &str, json: bool) -> Result<()> {
    let state = shared::open_headless_state()?;
    let mut deliver = |task: &schedule::ScheduleRecord, target: &str, new: bool, occ: i64| {
        cli_deliver(&state, task, target, new, occ)
    };
    let rec = schedule::run_now_at(id, now_ms(), &mut deliver)?;
    if json {
        return print_json(&schedule::model_task(&rec));
    }
    let s = st();
    println!(
        "{}",
        s.status(
            crate::style::SYM_OK,
            crate::style::Color::Ok,
            &format!("delivered {} -> {}", rec.id, rec.target.kind_str())
        )
    );
    Ok(())
}

pub fn schedule_tick(json: bool) -> Result<()> {
    let state = shared::open_headless_state()?;
    let mut deliver = |task: &schedule::ScheduleRecord, target: &str, new: bool, occ: i64| {
        cli_deliver(&state, task, target, new, occ)
    };
    let receipts = schedule::tick_at(now_ms(), &mut deliver)?;
    if json {
        return print_json(&serde_json::json!({"delivered": receipts.len(), "receipts": receipts}));
    }
    let s = st();
    println!(
        "{}",
        s.status(
            crate::style::SYM_OK,
            crate::style::Color::Ok,
            &format!("tick: {} due task(s) delivered", receipts.len())
        )
    );
    Ok(())
}

pub fn schedule_history(id: &str, json: bool) -> Result<()> {
    let Some(list) = schedule::history_for(id)? else {
        bail!("schedule_not_found: no scheduled task with id {id}");
    };
    if json {
        return print_json(&serde_json::json!({
            "id": id,
            "deliveries": list.iter().map(|r| serde_json::json!({
                "scheduledAt": iso_utc(r.scheduled_at_ms),
                "deliveredAt": iso_utc(r.delivered_at_ms),
                "targetSessionId": r.target_session_id,
                "newSession": r.new_session,
                "deliveryTaskId": r.delivery_task_id,
                "note": r.note,
            })).collect::<Vec<_>>(),
        }));
    }
    let s = st();
    println!("{}", s.head("schedule history", id));
    if list.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no deliveries yet"));
        return Ok(());
    }
    for r in list {
        println!(
            "  {}  due {}  -> session {}{}",
            iso_utc(r.delivered_at_ms),
            iso_utc(r.scheduled_at_ms),
            r.target_session_id,
            if r.new_session { " (new)" } else { "" }
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Goal CLI
// ---------------------------------------------------------------------------

pub fn goal_show(session: Option<&str>, json: bool) -> Result<()> {
    let sid = active_or(session);
    let g = goal::get(&sid)?;
    if json {
        return print_json(&serde_json::json!({
            "session": sid,
            "goal": g.as_ref().map(|x| x.view_value()),
        }));
    }
    let s = st();
    println!("{}", s.head("goal", &sid.chars().take(8).collect::<String>()));
    match g {
        None => println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no goal is currently set")),
        Some(g) => print_goal(&g),
    }
    Ok(())
}

fn print_goal(g: &goal::GoalRecord) {
    println!("  id          {}", g.id);
    println!("  phase       {} ({})", g.phase.as_str(), g.activation());
    println!("  objective   {}", g.objective);
    println!("  rounds      {}/{}", g.rounds_started, g.max_goal_rounds);
    if let Some(r) = &g.blocked_reason {
        println!("  blocker     {}: {}", r.code, r.message);
    }
}

pub fn goal_create(session: Option<&str>, objective: &str, max_rounds: Option<u32>, json: bool) -> Result<()> {
    let sid = active_or(session);
    let g = goal::create(&sid, objective, max_rounds)?;
    if json {
        return print_json(&g.view_value());
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("created goal {}", g.id)));
    print_goal(&g);
    Ok(())
}

pub fn goal_edit(session: Option<&str>, objective: Option<&str>, max_rounds: Option<u32>, json: bool) -> Result<()> {
    let sid = active_or(session);
    let current = goal::get(&sid)?.context("GOAL_NOT_FOUND: no goal is currently set")?;
    let g = goal::edit(&sid, &current.id, current.revision, objective, max_rounds)?;
    if json {
        return print_json(&g.view_value());
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("edited goal {}", g.id)));
    print_goal(&g);
    Ok(())
}

pub fn goal_transition(session: Option<&str>, action: &str, code: Option<&str>, message: Option<&str>, json: bool) -> Result<()> {
    let sid = active_or(session);
    let current = goal::get(&sid)?.context("GOAL_NOT_FOUND: no goal is currently set")?;
    let out = match action {
        "pause" => goal::pause(&sid, &current.id, current.revision)?,
        "resume" => goal::resume(&sid, &current.id, current.revision)?,
        "complete" => goal::complete(&sid, &current.id, current.revision)?,
        "block" => goal::block(
            &sid,
            &current.id,
            current.revision,
            code.unwrap_or("cli-reported"),
            message.unwrap_or("blocked from CLI"),
        )?,
        "clear" => {
            let rev = goal::clear(&sid, &current.id, current.revision)?;
            if json {
                return print_json(&serde_json::json!({"id": current.id, "revision": rev, "cleared": true}));
            }
            let s = st();
            println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("cleared goal {} (tombstone rev {rev})", current.id)));
            return Ok(());
        }
        other => bail!("unknown goal action {other:?} (pause|resume|complete|block|clear)"),
    };
    if json {
        return print_json(&out.view_value());
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("goal {} -> {}", out.id, out.phase.as_str())));
    print_goal(&out);
    Ok(())
}

/// Build a fresh provider registry + shared tool registry for a CLI session turn.
fn build_cli_runtime(
    state: &Arc<ServerState>,
    provider: &str,
) -> Result<(Arc<close_core::provider::ProviderRegistry>, String, Arc<parking_lot::RwLock<close_core::tool::ToolRegistry>>)> {
    let cfg = crate::load_config();
    // v4.0.4: automation turns honor the same sandbox/approval/tool limits
    // and timeouts as the GUI and headless engines.
    cfg.tools.apply_process_runtime();
    let providers = Arc::new(close_core::provider::ProviderRegistry::new());
    let ov = crate::ProviderOverrides { wire: None, base_url: None, model: None };
    let pref = if provider == "auto" || provider.trim().is_empty() { None } else { Some(provider) };
    let provider_id = crate::select_provider(&cfg, &providers, pref, &ov)?;
    let tools = shared::build_registry(state.clone(), providers.clone());
    Ok((providers, provider_id, tools))
}

/// Run one turn inside a real SQLite session (history loaded, user + assistant
/// rows persisted) using the shared tool surface.
fn run_session_turn(
    state: &Arc<ServerState>,
    providers: &Arc<close_core::provider::ProviderRegistry>,
    tools: &Arc<parking_lot::RwLock<close_core::tool::ToolRegistry>>,
    provider_id: &str,
    session: &str,
    task_id: &str,
    prompt: &str,
) -> Result<()> {
    use close_core::agent::{Agent, AgentConfig};
    let db = state.db.clone();
    let ts = now();
    if !db.session_exists(session).unwrap_or(false) {
        db.create_session(session, &format!("Goal · {}", prompt.chars().take(40).collect::<String>()), &ts)?;
    }
    let stored = db.list_messages(session)?;
    let sys = AgentConfig::default().system_prompt.clone();
    let mut history = vec![close_core::provider::ChatMessage::system(&sys)];
    history.extend(crate::parity::history_from(&stored));
    close_gui::close_ops::set_turn_session(session);
    close_core::automation::set_current_session(session);
    db.add_message(session, "user", prompt, None, &ts)?;
    db.touch_session(session, &ts)?;
    let cfg = crate::load_config();
    cfg.tools.apply_process_runtime();
    // v4.0.4: same Config→AgentConfig mapper as the GUI/TUI/headless engines
    // (max_tokens, temperature, wire/window, reasoning, media caps, autonomy /
    // trust / paranoid, intercept/judge policy, context thresholds,
    // max_turn_secs, max_parallel_tool_calls, retry policy).
    let mut ac = AgentConfig::default();
    ac.apply_config(&cfg);
    ac.max_steps = match cfg.model.as_ref().and_then(|m| m.max_steps) {
        Some(n) => n as usize,
        None => 30,
    };
    ac.provider_id = provider_id.to_string();
    ac.task_id = task_id.to_string();
    ac.session_id = session.to_string();
    ac.cwd = std::env::current_dir()?.to_string_lossy().to_string();
    ac.journal_enabled = true;
    let agent = Agent::new(providers.clone(), tools.clone(), ac)
        .with_compaction_engine(std::sync::Arc::new(cfg.compaction_engine()));
    let advisor = close_core::advisor::from_config(
        &cfg,
        cfg.model
            .as_ref()
            .and_then(|m| m.active_profile.clone())
            .unwrap_or_default()
            .as_str(),
    );
    let agent = agent.with_advisor_opt(advisor);
    let outcome = agent.run_continued(history, prompt)?;
    let answer = if outcome.answer.trim().is_empty() {
        "(no answer)".to_string()
    } else {
        outcome.answer.clone()
    };
    let ts2 = now();
    db.add_message(session, "assistant", &answer, None, &ts2)?;
    db.touch_session(session, &ts2)?;
    Ok(())
}

pub fn goal_drive(session: Option<&str>, rounds: Option<u32>, provider: &str, json: bool) -> Result<()> {
    let sid = active_or(session);
    let state = shared::open_headless_state()?;
    state.set_active_session(sid.clone());
    // A human invoking `goal drive` is asking to continue: re-arm an active
    // goal that arrived disarmed from an earlier process (the reference
    // contract keeps activation process-local and disarms on restart).
    if let Some(cur) = goal::get(&sid)? {
        if cur.phase == goal::GoalPhase::Active && !goal::is_armed(&cur.id) {
            goal::resume(&sid, &cur.id, cur.revision)?;
        }
    }
    let (providers, provider_id, tools) = build_cli_runtime(&state, provider)?;
    let mut runner = |round: &goal::AdmittedRound| -> std::result::Result<(), String> {
        let st2 = state.clone();
        let pv = providers.clone();
        let tl = tools.clone();
        let pid = provider_id.clone();
        let s = sid.clone();
        let task_id = round.task_id.clone();
        let prompt = round.prompt.clone();
        std::thread::spawn(move || run_session_turn(&st2, &pv, &tl, &pid, &s, &task_id, &prompt))
            .join()
            .map_err(|_| "goal round thread panicked".to_string())?
            .map_err(|e| e.to_string())
    };
    let report = goal::drive(&sid, rounds, &mut runner, &|| false)?;
    if json {
        return print_json(&report);
    }
    let s = st();
    println!(
        "{}",
        s.status(
            crate::style::SYM_OK,
            crate::style::Color::Ok,
            &format!("goal drive stopped: {:?} after {} round(s)", report.stop, report.rounds_admitted)
        )
    );
    if let Some(g) = &report.goal {
        print_goal(g);
    }
    if let Some(err) = &report.error {
        println!("{}", s.note(&format!("error: {err}")));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Team CLI
// ---------------------------------------------------------------------------

pub fn team_enable(root: Option<&str>, enabled: bool, json: bool) -> Result<()> {
    let root = active_or(root);
    team::set_enabled(&root, enabled)?;
    if json {
        return print_json(&serde_json::json!({"root": root, "enabled": enabled}));
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("team mode {} for {root}", if enabled { "enabled" } else { "disabled" })));
    Ok(())
}

pub fn team_list(
    root: Option<&str>,
    status: Option<&str>,
    owner: Option<&str>,
    ready: Option<bool>,
    json: bool,
) -> Result<()> {
    let root = active_or(root);
    let filter = TeamListFilter {
        status: status.map(str::to_string),
        owner: owner.map(str::to_string),
        unowned: None,
        ready,
        cursor: None,
        limit: None,
    };
    let v = team::list(&root, &filter)?;
    if json {
        return print_json(&v);
    }
    let s = st();
    let tasks = v["tasks"].as_array().cloned().unwrap_or_default();
    println!("{}", s.head("team tasks", &format!("{} task(s) · root {}", tasks.len(), root.chars().take(8).collect::<String>())));
    if tasks.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no shared tasks"));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = tasks
        .iter()
        .map(|t| {
            vec![
                t["id"].as_str().unwrap_or("").to_string(),
                t["status"].as_str().unwrap_or("").to_string(),
                t["owner"].as_str().unwrap_or("-").to_string(),
                if t["ready"].as_bool().unwrap_or(false) { "yes".into() } else { "no".into() },
                t["subject"].as_str().unwrap_or("").to_string(),
            ]
        })
        .collect();
    print!("{}", s.table(&["id", "status", "owner", "ready", "subject"], &rows, &[]));
    Ok(())
}

pub fn team_create(
    root: Option<&str>,
    subject: &str,
    description: &str,
    blocked_by: &[String],
    scopes: &[String],
    json: bool,
) -> Result<()> {
    let root = active_or(root);
    let v = team::create(&root, subject, description, blocked_by, scopes)?;
    if json {
        return print_json(&v);
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("created {} ({})", v["id"].as_str().unwrap_or(""), subject)));
    Ok(())
}

pub fn team_show(root: Option<&str>, id: &str, json: bool) -> Result<()> {
    let root = active_or(root);
    let v = team::get(&root, id)?;
    if json {
        return print_json(&v);
    }
    let s = st();
    println!("{}", s.head("team task", id));
    for key in ["subject", "status", "owner", "ready", "revision"] {
        println!("  {key:10} {}", v.get(key).map(|x| x.to_string()).unwrap_or_else(|| "-".into()));
    }
    println!("  blockedBy   {}", v["blockedBy"]);
    println!("  writeScopes {}", v["writeScopes"]);
    println!("  warnings    {}", v["writeScopeWarnings"]);
    Ok(())
}

pub struct TeamUpdateArgs {
    pub root: Option<String>,
    pub id: String,
    pub expected_revision: u64,
    pub action: String,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub blocked_by: Option<Vec<String>>,
    pub write_scopes: Option<Vec<String>>,
    pub owner: Option<String>,
    pub caller: String,
}

pub fn team_update(args: TeamUpdateArgs, json: bool) -> Result<()> {
    let root = active_or(args.root.as_deref());
    let owner = if args.action == "reassign" {
        Some(args.owner.clone())
    } else {
        None
    };
    let req = TeamUpdateRequest {
        task_id: args.id.clone(),
        expected_revision: args.expected_revision,
        action: args.action.clone(),
        subject: args.subject,
        description: args.description,
        blocked_by: args.blocked_by,
        write_scopes: args.write_scopes,
        owner,
    };
    let v = team::update(&root, &args.caller, &req)?;
    if json {
        return print_json(&v);
    }
    let s = st();
    println!(
        "{}",
        s.status(
            crate::style::SYM_OK,
            crate::style::Color::Ok,
            &format!("{} {} -> {} (rev {})", args.action, args.id, v["status"].as_str().unwrap_or(""), v["revision"])
        )
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Workflow CLI
// ---------------------------------------------------------------------------

pub fn workflow_list(json: bool) -> Result<()> {
    let defs = workflow::list_definitions()?;
    let runs = workflow::list_runs(10)?;
    if json {
        return print_json(&serde_json::json!({"definitions": defs, "runs": runs}));
    }
    let s = st();
    println!("{}", s.head("workflow list", &format!("{} definition(s)", defs.len())));
    if defs.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no workflow definitions"));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = defs
        .iter()
        .map(|d| {
            vec![
                d.name.clone(),
                if d.builtin { "builtin".into() } else { "user".into() },
                d.steps.len().to_string(),
                d.description.clone(),
            ]
        })
        .collect();
    print!("{}", s.table(&["name", "kind", "steps", "description"], &rows, &[]));
    if !runs.is_empty() {
        println!("{}", s.note(&format!("{} recent run(s); run 'close workflow runs' for detail", runs.len())));
    }
    Ok(())
}

pub fn workflow_show(name: &str, json: bool) -> Result<()> {
    let Some(def) = workflow::get_definition(name)? else {
        bail!("WORKFLOW_NOT_FOUND: no workflow definition named {name}");
    };
    if json {
        return print_json(&def);
    }
    let s = st();
    println!("{}", s.head("workflow", name));
    println!("  {}", def.description);
    for step in &def.steps {
        let detail = if step.kind == "agent" || step.kind == "map" {
            step.prompt.chars().take(60).collect::<String>()
        } else if step.kind == "shell" {
            step.command.clone()
        } else {
            step.tool.clone()
        };
        println!("  - {} [{}] depends_on={:?} {}", step.id, step.kind, step.depends_on, detail);
    }
    Ok(())
}

pub fn workflow_save(file: &str, json: bool) -> Result<()> {
    let text = std::fs::read_to_string(file).with_context(|| format!("cannot read {file}"))?;
    let def: workflow::WorkflowDefinition = serde_json::from_str(&text).with_context(|| format!("{file} is not a workflow definition JSON"))?;
    let saved = workflow::save_definition(def)?;
    if json {
        return print_json(&saved);
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("saved workflow {} ({} step(s))", saved.name, saved.steps.len())));
    Ok(())
}

pub fn workflow_delete(name: &str, json: bool) -> Result<()> {
    if !workflow::delete_definition(name)? {
        bail!("WORKFLOW_NOT_FOUND: no workflow definition named {name}");
    }
    if json {
        return print_json(&serde_json::json!({"deleted": name}));
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("deleted workflow {name}")));
    Ok(())
}

pub fn workflow_runs(id: Option<&str>, json: bool) -> Result<()> {
    if let Some(id) = id {
        let Some(run) = workflow::get_run(id)? else {
            bail!("WORKFLOW_NOT_FOUND: no workflow run {id}");
        };
        if json {
            return print_json(&run);
        }
        let s = st();
        println!("{}", s.head("workflow run", id));
        println!("  workflow  {}", run.workflow);
        println!("  status    {:?}", run.status);
        println!("  agents    {}", run.agents_started);
        println!("  started   {}", iso_utc(run.started_at_ms));
        if let Some(e) = &run.error {
            println!("  error     {e}");
        }
        if let Some(r) = &run.result {
            println!("  result    {}", serde_json::to_string_pretty(r).unwrap_or_default());
        }
        return Ok(());
    }
    let runs = workflow::list_runs(50)?;
    if json {
        return print_json(&runs);
    }
    let s = st();
    println!("{}", s.head("workflow runs", &format!("{} run(s)", runs.len())));
    if runs.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no workflow runs yet"));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|r| {
            vec![
                r.id.clone(),
                r.workflow.clone(),
                format!("{:?}", r.status).to_lowercase(),
                r.agents_started.to_string(),
                iso_utc(r.started_at_ms),
            ]
        })
        .collect();
    print!("{}", s.table(&["id", "workflow", "status", "agents", "started"], &rows, &[]));
    Ok(())
}

pub fn workflow_run(name: &str, args_json: &str, session: Option<&str>, json: bool) -> Result<()> {
    let def = workflow::get_definition(name)?.with_context(|| format!("WORKFLOW_NOT_FOUND: no workflow definition named {name}"))?;
    let args: serde_json::Value = if args_json.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(args_json).with_context(|| format!("args is not valid JSON: {args_json}"))?
    };
    let state = shared::open_headless_state()?;
    let sid = active_or(session);
    state.set_active_session(sid.clone());
    // A shell/tool-only workflow needs no model endpoint. With the neutral
    // vendor-free default config there may be no model configured yet; do not
    // fail such a workflow just because no provider could be built. Agent/map
    // steps still require a working model endpoint.
    let has_agent_step = def.steps.iter().any(|s| s.kind == "agent" || s.kind == "map");
    let (_providers, _pid, _tools) = match build_cli_runtime(&state, "auto") {
        Ok(v) => v,
        Err(e) if !has_agent_step => {
            let providers = Arc::new(close_core::provider::ProviderRegistry::new());
            let tools = shared::build_registry(state.clone(), providers.clone());
            (providers, String::new(), tools)
        }
        Err(e) => return Err(e),
    };
    let host = workflow::global_host().context("workflow host is not installed")?;
    close_core::automation::set_current_session(&sid);
    let opts = RunOptions {
        session_id: sid,
        cwd: std::env::current_dir()?.to_string_lossy().to_string(),
        max_agents: None,
        background: false,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let rec = workflow::execute_definition(&def, &args, &opts, host.as_ref())?;
    if json {
        return print_json(&rec);
    }
    let s = st();
    match rec.status {
        RunStatus::Completed => {
            println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("workflow {} completed ({} agent(s))", rec.workflow, rec.agents_started)));
            if let Some(r) = &rec.result {
                println!("{}", serde_json::to_string_pretty(r).unwrap_or_default());
            }
            Ok(())
        }
        RunStatus::Cancelled => bail!("CANCELLED: workflow run {} was cancelled", rec.id),
        _ => bail!("{}: workflow run failed: {}", rec.error_code.as_deref().unwrap_or("RUN_FAILED"), rec.error.unwrap_or_default()),
    }
}

pub fn ralph_run(objective: &str, max_rounds: Option<u32>, session: Option<&str>, provider: &str, json: bool) -> Result<()> {
    let state = shared::open_headless_state()?;
    let sid = active_or(session);
    state.set_active_session(sid.clone());
    let (_providers, _pid, _tools) = build_cli_runtime(&state, provider)?;
    let host = workflow::global_host().context("ralph runner is not installed")?;
    close_core::automation::set_current_session(&sid);
    let settings = RalphSettings::default();
    let mut runner = |round: &ralph::RalphRound| -> std::result::Result<String, String> {
        let call = AgentCall {
            prompt: round.prompt.clone(),
            step_id: format!("ralph-round-{}", round.round),
            phase: Some("Fresh-agent rounds".into()),
            item: None,
            cwd: std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| ".".into()),
            session_id: sid.clone(),
        };
        host.run_agent(&call)
    };
    let result = ralph::run_ralph(objective, max_rounds, &settings, &sid, &mut runner, &|| false)?;
    if json {
        return print_json(&result);
    }
    let s = st();
    println!(
        "{}",
        s.status(
            if result.status == ralph::RalphRunStatus::RoundFailed { crate::style::SYM_ERR } else { crate::style::SYM_OK },
            if result.status == ralph::RalphRunStatus::RoundFailed { crate::style::Color::Err } else { crate::style::Color::Ok },
            &format!("ralph {:?} after {} round(s)", result.status, result.rounds_started)
        )
    );
    println!("{}", ralph::render_result_text(&result, settings.max_result_chars));
    if result.status == ralph::RalphRunStatus::RoundFailed {
        bail!("{}: {}", result.error_code.unwrap_or_else(|| "RALPH_ROUND_FAILED".into()), result.error.unwrap_or_default());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Webhook CLI
// ---------------------------------------------------------------------------

struct CliWebhookExec {
    state: Arc<ServerState>,
}

impl WebhookExecutor for CliWebhookExec {
    fn create_session(&self, title: &str, prompt: &str) -> std::result::Result<String, String> {
        let sid = uuid::Uuid::new_v4().to_string();
        persist_user_message(&self.state, &sid, title, prompt).map_err(|e| e.to_string())?;
        insert_bg_job(&self.state, &sid, "webhook", "webhook", "webhook", prompt, "webhook create_session persisted (CLI)");
        Ok(sid)
    }
    fn chat(&self, session_id: &str, prompt: &str) -> std::result::Result<String, String> {
        if !self.state.db.session_exists(session_id).unwrap_or(false) {
            return Err(format!("session {session_id} does not exist"));
        }
        persist_user_message(&self.state, session_id, "Webhook", prompt).map_err(|e| e.to_string())?;
        insert_bg_job(&self.state, session_id, "webhook", "webhook", "webhook", prompt, "webhook chat persisted (CLI)");
        Ok(uuid::Uuid::new_v4().to_string())
    }
    fn run_workflow(&self, name: &str, args: &serde_json::Value) -> std::result::Result<serde_json::Value, String> {
        let def = workflow::get_definition(name).map_err(|e| e.message)?.ok_or_else(|| format!("workflow {name:?} not found"))?;
        let _ = build_cli_runtime(&self.state, "auto").map_err(|e| e.to_string())?;
        let host = workflow::global_host().ok_or_else(|| "workflow host is not installed".to_string())?;
        let opts = RunOptions {
            session_id: String::new(),
            cwd: std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| ".".into()),
            max_agents: None,
            background: false,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let rec = workflow::execute_definition(&def, args, &opts, host.as_ref()).map_err(|e| e.message)?;
        if rec.status == RunStatus::Completed {
            Ok(serde_json::json!({"status":"completed","runId":rec.id,"result":rec.result}))
        } else {
            Err(rec.error.unwrap_or_else(|| "workflow failed".into()))
        }
    }
    fn set_goal(&self, session_id: &str, objective: &str, max_rounds: Option<u32>) -> std::result::Result<serde_json::Value, String> {
        let g = goal::create(session_id, objective, max_rounds).map_err(|e| e.message)?;
        Ok(g.view_value())
    }
}

pub struct WebhookCreateArgs {
    pub name: String,
    pub secret: Option<String>,
    pub event_filter: Option<String>,
    pub action: String,
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub session: Option<String>,
    pub workflow: Option<String>,
    pub objective: Option<String>,
    pub max_rounds: Option<u32>,
    pub message: Option<String>,
}

fn action_from_flags(a: &WebhookCreateArgs) -> Result<WebhookAction> {
    match a.action.as_str() {
        "notify" => Ok(WebhookAction::Notify {
            title: a.title.clone().unwrap_or_default(),
            message: a.message.clone().or_else(|| a.prompt.clone()).context("notify needs --message")?,
        }),
        "create_session" => Ok(WebhookAction::CreateSession {
            title: a.title.clone().unwrap_or_default(),
            prompt: a.prompt.clone().context("create_session needs --prompt")?,
        }),
        "chat" => Ok(WebhookAction::Chat {
            session_id: a.session.clone().context("chat needs --session")?,
            prompt: a.prompt.clone().context("chat needs --prompt")?,
        }),
        "workflow" => Ok(WebhookAction::Workflow {
            name: a.workflow.clone().context("workflow action needs --workflow")?,
            args: serde_json::json!({}),
        }),
        "goal" => Ok(WebhookAction::Goal {
            session_id: a.session.clone().unwrap_or_default(),
            objective: a.objective.clone().or_else(|| a.prompt.clone()).context("goal action needs --objective")?,
            max_rounds: a.max_rounds,
        }),
        other => bail!("unknown action {other:?} (notify|create_session|chat|workflow|goal)"),
    }
}

pub fn webhook_list(json: bool) -> Result<()> {
    let rules = webhook::list_rules()?;
    let notices = webhook::list_notifications(false, 20)?;
    if json {
        return print_json(&serde_json::json!({
            "rules": rules.iter().map(|r| r.public_value()).collect::<Vec<_>>(),
            "notifications": notices,
            "unread": notices.iter().filter(|n| !n.read).count(),
        }));
    }
    let s = st();
    println!("{}", s.head("webhook list", &format!("{} rule(s)", rules.len())));
    if rules.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no webhook rules"));
    } else {
        let rows: Vec<Vec<String>> = rules
            .iter()
            .map(|r| {
                vec![
                    r.id.clone(),
                    r.name.clone(),
                    if r.enabled { "on".into() } else { "off".into() },
                    if r.secret.is_some() { "signed".into() } else { "open".into() },
                    r.event_filter.clone().unwrap_or_else(|| "*".into()),
                    r.trigger_count.to_string(),
                ]
            })
            .collect();
        print!("{}", s.table(&["id", "name", "state", "auth", "event", "hits"], &rows, &[]));
    }
    let unread = notices.iter().filter(|n| !n.read).count();
    if unread > 0 {
        println!("{}", s.note(&format!("{unread} unread notification(s); run 'close webhook notifications'")));
    }
    Ok(())
}

pub fn webhook_create(args: WebhookCreateArgs, json: bool) -> Result<()> {
    let action = action_from_flags(&args)?;
    let rule = webhook::create_rule(&args.name, args.secret, args.event_filter, action)?;
    if json {
        return print_json(&rule.public_value());
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("created webhook {} ({})", rule.id, rule.name)));
    println!("{}", s.note(&format!("trigger: POST /hooks/{}", rule.id)));
    Ok(())
}

pub fn webhook_edit(
    id: &str,
    name: Option<String>,
    secret: Option<Option<String>>,
    event_filter: Option<Option<String>>,
    enabled: Option<bool>,
    json: bool,
) -> Result<()> {
    let patch = webhook::RulePatch { name, secret, event_filter, action: None, enabled };
    let rule = webhook::update_rule(id, &patch)?;
    if json {
        return print_json(&rule.public_value());
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("updated webhook {} ({})", rule.id, if rule.enabled { "on" } else { "off" })));
    Ok(())
}

pub fn webhook_delete(id: &str, json: bool) -> Result<()> {
    if !webhook::delete_rule(id)? {
        bail!("not_found: no webhook rule with id {id}");
    }
    if json {
        return print_json(&serde_json::json!({"id": id, "deleted": true}));
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("deleted webhook {id}")));
    Ok(())
}

pub fn webhook_test(id: &str, json: bool) -> Result<()> {
    let state = shared::open_headless_state()?;
    let exec = CliWebhookExec { state };
    let out = webhook::test_rule(id, &exec)?;
    if json {
        return print_json(&out);
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("tested {} -> {}", id, out.action)));
    println!("  {}", out.notification.title);
    Ok(())
}

pub fn webhook_trigger(id: &str, event: Option<&str>, body: &str, signature: Option<&str>, json: bool) -> Result<()> {
    let rule = webhook::get_rule(id)?.with_context(|| format!("not_found: no webhook rule with id {id}"))?;
    let raw = body.as_bytes();
    let sig = match signature {
        Some(s) => s.to_string(),
        None => match &rule.secret {
            Some(secret) => webhook::sign_body(secret, raw),
            None => String::new(),
        },
    };
    let state = shared::open_headless_state()?;
    let exec = CliWebhookExec { state };
    let out = webhook::dispatch_with_executor(id, None, event.unwrap_or(""), raw, &sig, now_ms(), &exec)?;
    if json {
        return print_json(&out);
    }
    let s = st();
    println!("{}", s.status(crate::style::SYM_OK, crate::style::Color::Ok, &format!("triggered {} -> {} ({})", id, out.action, out.notification.title)));
    Ok(())
}

pub fn webhook_notifications(unread: bool, json: bool) -> Result<()> {
    let list = webhook::list_notifications(unread, 100)?;
    if json {
        return print_json(&serde_json::json!({"notifications": list, "unread": webhook::unread_count()?}));
    }
    let s = st();
    println!("{}", s.head("webhook notifications", &format!("{} notification(s)", list.len())));
    if list.is_empty() {
        println!("{}", s.status(style_idle(), crate::style::Color::Dim, "no notifications"));
        return Ok(());
    }
    for n in list {
        println!(
            "  [{}] {}  {} — {}",
            if n.read { " " } else { "*" },
            iso_utc(n.created_at_ms),
            n.title,
            n.message
        );
    }
    Ok(())
}

pub fn webhook_read(id: Option<&str>, all: bool, json: bool) -> Result<()> {
    if all || id.is_none() {
        let n = webhook::mark_all_notifications_read()?;
        if json {
            return print_json(&serde_json::json!({"read": n}));
        }
        println!("marked {n} notification(s) read");
        return Ok(());
    }
    let id = id.unwrap();
    let changed = webhook::mark_notification_read(id)?;
    if json {
        return print_json(&serde_json::json!({"changed": changed}));
    }
    println!("{}", if changed { "marked read" } else { "already read or unknown" });
    Ok(())
}

pub fn build_timing(
    rrule: Option<String>,
    after: Option<u64>,
    every: Option<u64>,
    at: Option<String>,
    daily: Option<String>,
    weekly: Option<String>,
    weekdays: Option<String>,
    cron: Option<String>,
    timezone: Option<String>,
) -> Result<Timing> {
    timing_from_flags(&rrule, &after, &every, &at, &daily, &weekly, &weekdays, &cron, &timezone)?
        .context("a timing rule is required (--rrule / --after / --every / --at / --daily / --weekly / --cron)")
}
