//! Everything the app can do to a conversation, from the terminal.
//!
//! The desktop UI is a client of `close-gui`'s database and config; so is this
//! module. That is the whole trick: the terminal commands read and write the
//! same rows the sidebar renders, so a session started here appears there and
//! vice versa. Nothing here re-implements storage.
//!
//! Verified against the app's own routes (`close-gui/src/server.rs`):
//! `/api/sessions`, `/api/history`, `/api/session/truncate`, `/api/settings`,
//! `/api/plan`, `/api/jobs`, `/api/undo`, `/api/changes`, `/api/files`,
//! `/api/allowlist`.

use anyhow::{bail, Result};
use close_core::config::Config;
use close_gui::db::{Db, SearchHighlight, SearchOpts, SearchScope};

use crate::style::{self, Color, Style};

fn st() -> Style {
    Style::detect()
}

/// `2026-12-03T09:49:29Z` -- the format the sidebar rows already carry.
pub fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days: no date dependency for one timestamp.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn db() -> Result<Db> {
    Db::open()
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// Accept the 8-character id `session list` prints.
///
/// The list shows a prefix because a UUID does not fit a terminal table; typing
/// that prefix back must work, or the printed id is decoration. A prefix that
/// matches more than one conversation is refused rather than guessed.
pub(crate) fn resolve_session(db: &Db, arg: &str) -> Result<String> {
    let arg = arg.trim();
    // Include archived conversations: search --archived / the GUI can open an
    // archived conversation, so its printed short id must resolve in show/fork/...
    let rows = db.list_sessions_including_archived()?;
    if rows.iter().any(|r| r.id == arg) {
        return Ok(arg.to_string());
    }
    let hits: Vec<&str> = rows
        .iter()
        .filter(|r| r.id.starts_with(arg))
        .map(|r| r.id.as_str())
        .collect();
    match hits.len() {
        1 => Ok(hits[0].to_string()),
        0 => bail!("no conversation matches `{arg}` (try `close session list`)"),
        _ => bail!("`{arg}` matches {} conversations; use more characters", hits.len()),
    }
}

// ---------------------------------------------------------------- sessions

/// v1.3.0: `--archived` lists the soft-deleted conversations instead.
pub fn session_list_with(json: bool, archived: bool) -> Result<()> {
    let db = db()?;
    let rows = if archived {
        db.list_archived_sessions()?
    } else {
        db.list_sessions()?
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("session list", &format!("{} conversations", rows.len())));
    if rows.is_empty() {
        println!("{}", s.status(style::SYM_IDLE, Color::Dim, "no conversations yet"));
        println!("{}", s.note("hint: close session new --title \"first question\""));
        return Ok(());
    }
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let pin = if r.pinned {
                s.paint(Color::Accent, style::SYM_OK)
            } else {
                " ".into()
            };
            vec![
                pin,
                r.title.clone(),
                r.updated_at.chars().take(19).collect(),
                short(&r.id),
            ]
        })
        .collect();
    println!();
    print!("{}", s.table(&["", "title", "updated", "id"], &table, &[]));
    Ok(())
}

/// Back-compat wrapper: the original entry point is "list the live ones".
pub fn session_list(json: bool) -> Result<()> {
    session_list_with(json, false)
}

/// v1.3.0: fork a conversation at a message boundary.
pub fn session_fork(id: &str, from: Option<i64>) -> Result<()> {
    let db = db()?;
    // Accept the 8-character id `session list` prints, like show/rename/pin/
    // delete/truncate already do. A printed id must be typeable.
    let id = &resolve_session(&db, id)?;
    let ts = now_iso();
    let new_id = uuid::Uuid::new_v4().to_string();
    let n = db.fork_session(id, from, &new_id, &ts)?;
    let s = st();
    println!("{}", s.status(style::SYM_OK, Color::Ok, &format!("forked {n} message(s)")));
    println!("{}", s.note(&format!("new conversation: {new_id}")));
    Ok(())
}

/// v1.3.0: revert to just BEFORE a message.
///
/// Non-destructive: it first forks the conversation at that boundary (the
/// backup), then truncates the source from there. The old path only truncated,
/// so "undo a bad turn" could not be undone itself.
pub fn session_revert(id: &str, from: i64) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let ts = now_iso();
    let backup = uuid::Uuid::new_v4().to_string();
    let n = db.fork_session(id, Some(from), &backup, &ts)?;
    let removed = db.truncate_messages_from(id, from)?;
    let s = st();
    println!(
        "{}",
        s.status(
            style::SYM_OK,
            Color::Ok,
            &format!("reverted: {removed} message(s) removed, {n} kept")
        )
    );
    println!("{}", s.note(&format!("backup conversation: {backup}")));
    Ok(())
}

/// v1.3.0: archive / unarchive.
pub fn session_archive(id: &str, archived: bool) -> Result<()> {
    let db = db()?;
    // Refuse an unknown id instead of silently doing nothing: a typo should not
    // look like a successful archive. Ask whether the row EXISTS rather than
    // whether its title is non-empty: a conversation with an empty title is
    // still a conversation and must stay archivable.
    if !db.session_exists(id)? {
        bail!("no conversation with id {id}");
    }
    db.set_session_archived(id, archived)?;
    let s = st();
    println!(
        "{}",
        s.status(
            style::SYM_OK,
            Color::Ok,
            if archived { "archived" } else { "restored" }
        )
    );
    Ok(())
}

/// Input for `close session search`; same options as GET /api/sessions/search.
pub struct SessionSearchArgs {
    pub query: String,
    pub scope: SearchScope,
    pub include_archived: bool,
    pub only_archived: bool,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: usize,
    pub offset: usize,
    pub json: bool,
}

fn slice_utf16(text: &str, start: usize, end: usize) -> String {
    let mut out = String::new();
    let mut u = 0usize;
    for ch in text.chars() {
        let next = u + ch.len_utf16();
        if u >= start && u < end {
            out.push(ch);
        }
        u = next;
        if u >= end {
            break;
        }
    }
    out
}

fn render_highlighted(s: &Style, snippet: &str, highlights: &[SearchHighlight]) -> String {
    if highlights.is_empty() {
        return snippet.to_string();
    }
    let total_u16 = snippet.chars().map(|c| c.len_utf16()).sum::<usize>();
    let mut out = String::new();
    let mut cursor = 0usize;
    for h in highlights {
        let start = h.start.clamp(cursor, total_u16);
        let end = h.end.clamp(start, total_u16);
        if start > cursor {
            out.push_str(&slice_utf16(snippet, cursor, start));
        }
        if end > start {
            out.push_str(&s.paint(Color::Accent, &slice_utf16(snippet, start, end)));
        }
        cursor = end;
    }
    if cursor < total_u16 {
        out.push_str(&slice_utf16(snippet, cursor, total_u16));
    }
    out
}

/// v3.1.2 (G08): full-text search over titles and messages. Prints the same
/// envelope as GET /api/sessions/search with --json, and a grouped human view
/// (Titles / Messages with snippets, short session ids and message ids).
pub fn session_search(args: &SessionSearchArgs) -> Result<()> {
    let (since, until) = close_gui::db::normalize_search_time_range(
        args.since.as_deref(),
        args.until.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    let db = db()?;
    let opts = SearchOpts {
        query: args.query.clone(),
        scope: args.scope,
        include_archived: args.include_archived,
        only_archived: args.only_archived,
        since,
        until,
        limit: args.limit,
        offset: args.offset,
    };
    let resp = db.search_all(&opts)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&resp.to_envelope())?);
        return Ok(());
    }
    let s = st();
    if resp.query.is_empty() {
        println!(
            "\n{}",
            s.head("session search", &format!("{} match(es)", resp.sessions.len()))
        );
        for r in &resp.sessions {
            println!(
                "  {}  {}  {}",
                short(&r.id),
                r.title,
                r.updated_at.chars().take(19).collect::<String>()
            );
        }
        return Ok(());
    }
    let meta = if resp.total_hits > 0 {
        format!(
            "{} message(s) · {} conversation(s)",
            resp.total_hits, resp.total_sessions
        )
    } else {
        format!("{} title match(es)", resp.title_matches.len())
    };
    println!("\n{}", s.head("session search", &meta));
    if resp.index_status == "rebuilt" {
        println!(
            "{}",
            s.note("the search index was missing and has been rebuilt from saved messages")
        );
    } else if resp.index_status == "degraded" {
        println!(
            "{}",
            s.note("full-text index unavailable; results come from plain-text matching")
        );
    }
    if !resp.title_matches.is_empty() {
        println!("\n  {}", s.paint(Color::Dim, "Titles"));
        for r in &resp.title_matches {
            println!(
                "  {}  {}  {}",
                short(&r.id),
                r.title,
                r.updated_at.chars().take(19).collect::<String>()
            );
        }
    }
    if resp.scope != "title" {
        if !resp.content_groups.is_empty() {
            println!("\n  {}", s.paint(Color::Dim, "Messages"));
        }
        for g in &resp.content_groups {
            let archived = if g.session.archived { " [archived]" } else { "" };
            println!(
                "  {}  {}{}  {}",
                short(&g.session.id),
                g.session.title,
                archived,
                g.session.updated_at.chars().take(19).collect::<String>()
            );
            for h in &g.hits {
                let role = match h.role.as_str() {
                    "compaction" => "summary",
                    other => other,
                };
                let ts: String = h.ts.chars().take(19).collect();
                let text = render_highlighted(&s, &h.snippet, &h.highlights);
                println!("      #{} {} {}  {}", h.message_id, role, ts, text);
            }
        }
    }
    if resp.total_hits == 0 && resp.title_matches.is_empty() {
        println!("{}", s.note("no matches"));
    } else if resp.content_groups.is_empty() && resp.title_matches.is_empty() {
        println!("{}", s.note("no message hits at this offset"));
    }
    if resp.has_more {
        let returned: usize = resp.content_groups.iter().map(|g| g.hits.len()).sum();
        let next = resp.offset + returned;
        println!(
            "{}",
            s.note(&format!(
                "showing {}..{} of {} message hits; add --offset {} for more",
                resp.offset + 1,
                next,
                resp.total_hits,
                next
            ))
        );
    }
    Ok(())
}

pub fn session_new(title: Option<String>, worktree: Option<&str>) -> Result<()> {
    let db = db()?;
    let ts = now_iso();
    let id = uuid::Uuid::new_v4().to_string();
    let title = title.unwrap_or_else(|| "untitled".to_string());
    // v5.3.1: a named worktree is created (or reused) BEFORE the session row,
    // so a worktree failure leaves no session record behind. The session
    // being new, its worktree pointer starts empty; the cwd recorded below
    // makes the worktree durable across processes.
    let worktree_session = match worktree.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            let base = std::env::current_dir()?;
            Some(
                close_core::session_worktree::enter(&id, &base, name, "", "")
                    .map_err(|e| anyhow::anyhow!("--worktree {name}: {e}"))?,
            )
        }
        None => None,
    };
    db.create_session(&id, &title, &ts)?;
    if let Some(ws) = &worktree_session {
        // The conversation's workspace IS the worktree. The cwd is recorded
        // with the session (session_meta), so every later run of this
        // conversation - a resumed `close ask --session`, the app, an
        // automation job - resolves inside the worktree.
        db.set_session_cwd(&id, &ws.path.to_string_lossy())?;
    }
    let s = st();
    println!("{}", s.status(style::SYM_OK, Color::Ok, &format!("created {title}")));
    println!("{}", s.note(&format!("id: {id}")));
    println!("{}", s.note(&format!("hint: close ask --session {id} \"...\"")));
    if let Some(ws) = &worktree_session {
        println!(
            "{}",
            s.note(&format!(
                "worktree: {} on branch '{}' (nothing was merged)",
                ws.path.display(),
                ws.branch
            ))
        );
    }
    Ok(())
}

pub fn session_show(id: &str, json: bool, at: Option<i64>) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let rows = db.list_messages(id)?;
    let window: Vec<close_gui::db::MessageRow> = match at {
        Some(mid) => {
            let Some(pos) = rows.iter().position(|m| m.id == mid) else {
                bail!("no message #{mid} in conversation {}", short(id));
            };
            let start = pos.saturating_sub(3);
            let end = (pos + 4).min(rows.len());
            rows[start..end].to_vec()
        }
        None => rows.clone(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&window)?);
        return Ok(());
    }
    let s = st();
    let title = db.session_title(id).unwrap_or_else(|_| id.to_string());
    let meta = match at {
        Some(mid) => format!("{} messages · around #{}", rows.len(), mid),
        None => format!("{} messages", rows.len()),
    };
    println!("{}", s.head(&title, &meta));
    println!();
    for m in &window {
        let is_target = at == Some(m.id);
        let glyph = if is_target {
            format!("{} ", s.paint(Color::Accent, ">"))
        } else {
            match m.role.as_str() {
                "user" => format!("{} ", s.paint(Color::Accent, ">")),
                "assistant" => format!("{} ", s.paint(Color::Ink, "*")),
                "tool" => format!("  {} ", s.paint(Color::Dim, "|")),
                _ => format!("{} ", s.paint(Color::Dim, ".")),
            }
        };
        let body: String = m.content.lines().next().unwrap_or("").to_string();
        if at.is_some() {
            let mark = if is_target { " <-" } else { "" };
            println!(
                "{glyph}{} {}{}",
                s.paint(Color::Dim, &format!("#{}", m.id)),
                style::fit(&body, 90),
                mark
            );
            if is_target {
                // The match may live on a later line of a multi-line message;
                // show the next few lines so the target is readable in place.
                for line in m.content.lines().skip(1).take(3) {
                    println!("      {}", style::fit(line, 92));
                }
            }
        } else {
            println!("{glyph}{}", style::fit(&body, 96));
        }
    }
    Ok(())
}

pub fn session_rename(id: &str, title: &str) -> Result<()> {
    // Same rule as PATCH /api/sessions/:id (400 empty_title): the title is
    // trimmed and may not be empty. Letting "" through produced a conversation
    // the old archive check could no longer find.
    let title = title.trim();
    if title.is_empty() {
        bail!("title must not be empty");
    }
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let ts = now_iso();
    db.rename_session(id, title, &ts)?;
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("renamed {title}")));
    Ok(())
}

pub fn session_pin(id: &str, pinned: bool) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    db.set_session_pinned(id, pinned)?;
    let word = if pinned { "pinned" } else { "unpinned" };
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("{word} {id}")));
    Ok(())
}

pub fn session_delete(id: &str) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let title = db.session_title(id).unwrap_or_else(|_| id.to_string());
    db.delete_session(id)?;
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("deleted {title}")));
    Ok(())
}

pub fn session_truncate(id: &str, from: i64) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let n = db.truncate_messages_from(id, from)?;
    db.refresh_gist_after_truncate(id)?;
    println!(
        "{}",
        st().status(style::SYM_OK, Color::Ok, &format!("dropped {n} message(s) from #{from}"))
    );
    Ok(())
}

/// v3.2: print the append-only session event log (or its JSON envelope).
pub fn session_log(id: &str, type_filter: Option<&str>, limit: Option<usize>, json: bool) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let all = db.session_events(id, None, None, None)?;
    let events = db.session_events(id, type_filter, None, limit)?;
    let format_version = db.session_format_version(id)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "session_id": id,
                "format_version": format_version,
                "header": db.session_header(id)?,
                "total": all.len(),
                "returned": events.len(),
                "events": events,
            }))?
        );
        return Ok(());
    }
    let s = st();
    let title = db.session_title(id).unwrap_or_else(|_| id.to_string());
    println!(
        "{}",
        s.head(&title, &format!("{} events · format v{}", all.len(), format_version))
    );
    for ev in events {
        println!("#{:<4} {:<18} {}  {}", ev.seq, ev.event_type, ev.ts, event_summary(&ev));
    }
    Ok(())
}

fn event_summary(ev: &close_gui::session_log::SessionEvent) -> String {
    let d = &ev.data;
    let t = ev.event_type.as_str();
    let clip = |s: &str, n: usize| -> String {
        let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.chars().count() > n {
            let mut out: String = flat.chars().take(n).collect();
            out.push('…');
            out
        } else {
            flat
        }
    };
    match t {
        "user/message" | "assistant/message" | "system/message" => {
            clip(d["message"]["content"].as_str().unwrap_or(""), 100)
        }
        "tool/call" => format!("{} {}", d["name"].as_str().unwrap_or("tool"), clip(d["arguments"].as_str().unwrap_or(""), 80)),
        "tool/result" => format!(
            "{} -> {}{}",
            d["name"].as_str().unwrap_or("tool"),
            d["status"].as_str().unwrap_or("ok"),
            d["error_code"].as_str().map(|c| format!(" ({c})")).unwrap_or_default()
        ),
        "checkpoint" => format!(
            "kind={}{}{}",
            d["kind"].as_str().unwrap_or("?"),
            d["call_id"].as_str().map(|c| format!(" call={c}")).unwrap_or_default(),
            d["step"].as_u64().map(|s| format!(" step={s}")).unwrap_or_default()
        ),
        "approval/request" => format!("{} awaiting approval", d["tool"].as_str().unwrap_or("tool")),
        "approval/decision" => format!("{} call={}", d["decision"].as_str().unwrap_or(""), d["callId"].as_str().unwrap_or("")),
        "turn/start" | "turn/end" => format!(
            "turn {}{}",
            d["turn"].as_u64().unwrap_or(0),
            d["reason"]["kind"].as_str().map(|k| format!(" reason={k}")).unwrap_or_default()
        ),
        "step/start" | "step/end" => format!(
            "turn {} step {}",
            d["turn"].as_u64().unwrap_or(0),
            d["step"].as_u64().unwrap_or(0)
        ),
        "request/header" => format!(
            "{} {} / {} via {}",
            d["reason"].as_str().unwrap_or("header"),
            d["header"]["provider"].as_str().unwrap_or("?"),
            d["header"]["model"].as_str().unwrap_or("?"),
            d["header"]["wire_api"].as_str().unwrap_or("?")
        ),
        "compaction/summary" => clip(d["content"].as_str().unwrap_or(""), 100),
        "compaction/start" | "compaction/end" => format!(
            "kind={}{}",
            d["kind"].as_str().unwrap_or(""),
            if d["clear_non_system"].as_bool().unwrap_or(false) { " clear_non_system" } else { "" }
        ),
        "session/truncated" => format!(
            "rewind at event seq {} (removed {})",
            d["cut_event_seq"].as_i64().unwrap_or(0),
            d["removed"].as_u64().unwrap_or(0)
        ),
        "session/end-seed" => format!(
            "inherited={} parent={}",
            d["inherited"].as_bool().unwrap_or(false),
            d["parent_session"].as_str().unwrap_or("")
        ),
        "assistant/attempt" => format!("attempt {}/{}", d["attempt"].as_u64().unwrap_or(0), d["max"].as_u64().unwrap_or(0)),
        "message/reasoning" => format!("reasoning for event seq {}", d["event_seq"].as_i64().unwrap_or(0)),
        _ => t.to_string(),
    }
}

/// v3.2: telemetry folded from the session event log.
pub fn session_telemetry(id: &str, json: bool) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let t = db.session_telemetry(id)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "session_id": id,
                "header": db.session_header(id)?,
                "telemetry": t,
            }))?
        );
        return Ok(());
    }
    let s = st();
    let title = db.session_title(id).unwrap_or_else(|_| id.to_string());
    println!(
        "{}",
        s.head(&title, &format!("format v{} · {} events", t.format_version, t.event_count))
    );
    let rows = [
        ("turns", format!("{} started / {} ended (completed {} · cancelled {} · failed {} · interrupted {} · forked {})",
            t.turns_started, t.turns_ended, t.turns_completed, t.turns_cancelled, t.turns_failed, t.turns_interrupted, t.turns_forked)),
        ("steps", format!("{} started / {} ended", t.steps_started, t.steps_ended)),
        ("model requests", format!("{} checkpoints · {} retry attempts", t.llm_requests, t.assistant_attempts)),
        ("tokens", format!("in {} · out {} · cache read {} · cache write {} · reasoning {}",
            t.input_tokens, t.output_tokens, t.cache_read_tokens, t.cache_write_tokens, t.reasoning_tokens)),
        ("tools", format!("{} calls / {} results · {} errors · {} cancelled · {} invalidated · {} unknown (not replayed)",
            t.tool_calls, t.tool_results, t.tool_errors, t.tool_cancelled, t.tool_invalidated, t.tool_unknown_outcomes)),
        ("approvals", format!("{} requested · {} decided · {} invalidated", t.approvals_requested, t.approvals_decided, t.approvals_invalidated)),
        ("compactions", format!("{} summaries · {} cleared", t.compactions, t.compactions_cleared)),
        ("rewinds", format!("{}", t.rewind_count)),
        ("checkpoints", format!("{} total{}", t.checkpoints, {
            let kinds: Vec<String> = t.checkpoints_by_kind.iter().map(|(k, v)| format!("{k}={v}")).collect();
            if kinds.is_empty() { String::new() } else { format!(" ({})", kinds.join(", ")) }
        })),
        ("visible messages", format!("{} (user {} · assistant {} · system {} · tool {})",
            t.messages_visible, t.user_messages, t.assistant_messages, t.system_messages, t.tool_messages)),
    ];
    for (k, v) in rows {
        println!("  {:<16} {}", k, v);
    }
    println!("  {:<16} {} → {}", "lineage", if t.origin.is_empty() { "new" } else { &t.origin }, if t.parent_session.is_empty() { "-" } else { &t.parent_session });
    println!("  {:<16} {} → {}", "time", if t.first_ts.is_empty() { "-" } else { &t.first_ts }, if t.last_ts.is_empty() { "-" } else { &t.last_ts });
    Ok(())
}

/// v3.2: replay — re-derive the projection from the event log and repair the
/// materialized messages/FTS rows.
pub fn session_replay(id: &str, json: bool) -> Result<()> {
    let db = db()?;
    let id = &resolve_session(&db, id)?;
    let report = db.replay_session(id)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    let s = st();
    println!(
        "{}",
        s.status(
            style::SYM_OK,
            Color::Ok,
            &format!(
                "replayed {} event(s) -> {} message(s){}",
                report.event_count,
                report.message_count,
                if report.repaired { " (projection repaired)" } else { "" }
            )
        )
    );
    println!("{}", s.note(&format!("format v{}", report.format_version)));
    Ok(())
}

/// v3.2: recover interrupted session tails (idempotent; unknown tool outcomes
/// are recorded and never replayed).
pub fn session_recover(id: Option<&str>, json: bool) -> Result<()> {
    let db = db()?;
    let ids: Vec<String> = match id {
        Some(raw) => vec![resolve_session(&db, raw)?],
        None => db
            .list_sessions_including_archived()?
            .into_iter()
            .map(|s| s.id)
            .collect(),
    };
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut recovered_sessions = 0usize;
    let mut synthetic_events = 0usize;
    for sid in ids {
        let appended = db.recover_session(&sid)?;
        if !appended.is_empty() {
            recovered_sessions += 1;
            synthetic_events += appended.len();
        }
        out.push(serde_json::json!({
            "session_id": sid,
            "recovered": !appended.is_empty(),
            "synthetic_events": appended.len(),
            "events": appended,
        }));
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "recovered_sessions": recovered_sessions,
                "synthetic_events": synthetic_events,
                "sessions": out,
            }))?
        );
        return Ok(());
    }
    let s = st();
    println!(
        "{}",
        s.status(
            style::SYM_OK,
            Color::Ok,
            &format!(
                "recovered {recovered_sessions} session(s), appended {synthetic_events} synthetic event(s)"
            )
        )
    );
    if synthetic_events > 0 {
        println!(
            "{}",
            s.note("unknown tool outcomes are recorded as unknown and are NOT replayed automatically")
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- settings

/// The settings the app's panel exposes, in the same order.
/// `(thinking, effort)` as the terminal would actually run them.
///
/// `close settings show` used to echo only what `[model]` held, which is why
/// "thinking" was invisible: the values live on the active PROFILE
/// (`ModelConfig` has no reasoning fields at all). Read through the same
/// helper the worker uses, so the sheet cannot print a value the agent
/// disagrees with.
pub fn thinking_pair(cfg: &Config) -> (String, String) {
    let (on, effort) = crate::tui::effective_reasoning(cfg);
    let mode = match crate::tui::active_profile(cfg).map(|p| p.reasoning) {
        Some(close_core::config::ReasoningMode::Off) => "off",
        Some(close_core::config::ReasoningMode::On) => "on",
        Some(close_core::config::ReasoningMode::Auto) => "auto",
        // No profile: the effective answer is a capability probe, so name the
        // result rather than pretending a stored setting exists.
        None => {
            if on {
                "on (detected)"
            } else {
                "off (no native thinking)"
            }
        }
    };
    let depth = effort
        .map(|e| e.as_str().to_string())
        .unwrap_or_else(|| "-".to_string());
    (format!("{mode} -> {}", if on { "thinking" } else { "no thinking" }), depth)
}

/// Persist the thinking switch and/or depth into the ACTIVE profile.
///
/// Returns `Ok(false)` when there is no active profile to write to. That is not
/// an error: `[model]` carries no reasoning fields, so the honest options are
/// "remember it in the profile the app also reads" or "keep it for this process
/// only". Inventing a new config key nothing reads would be the third option,
/// and the wrong one.
pub fn apply_thinking(
    cfg: &mut Config,
    mode: Option<close_core::config::ReasoningMode>,
    effort: Option<close_core::config::ReasoningEffort>,
) -> bool {
    let Some(name) = cfg.model.as_ref().and_then(|m| m.active_profile.clone()) else {
        return false;
    };
    let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == name) else {
        return false;
    };
    if let Some(m) = mode {
        p.reasoning = m;
    }
    if let Some(e) = effort {
        p.effort = e;
    }
    true
}

/// `apply_thinking` for callers that hold no config yet: load, change, save.
///
/// The terminal uses this from the settings sheet. `settings_set` must NOT —
/// it already holds a `Config` and saves once at the end, so a second save on
/// the way through would be overwritten by the first copy. (That is not
/// hypothetical: the first version of this pair did exactly that, and
/// `close settings set effort max` reported success while the file kept the old
/// value.)
/// Remember the model profile the terminal switched to.
///
/// v5.3.1: the desktop app persists the active profile through
/// `POST /api/profile/active`, so the choice survives a restart. The
/// terminal's `/model` switch was process-local: the next start of the
/// terminal went back to whatever `config.toml` happened to say. This writes
/// the same field the app writes, so the two front ends agree.
///
/// Returns `false` when there was nothing to persist (no `[model]` table, or
/// the same profile was already active) — the caller then says so instead of
/// claiming a write happened.
pub fn persist_active_profile(name: &str) -> Result<bool> {
    persist_active_profile_in(&Config::user_data_dir(), name)
}

/// [`persist_active_profile`], into an explicit config directory.
///
/// The directory is a parameter so a test can write into a throwaway one
/// instead of the user's real `config.toml`.
pub fn persist_active_profile_in(dir: &std::path::Path, name: &str) -> Result<bool> {
    let mut cfg = config_for_write_in(dir)?;
    // v5.3.1: a config that only has [[profiles]] (no [model] table yet) still
    // has to remember the selection; without the table a fresh start would
    // fall back to the default model. Create it instead of dropping the write.
    if cfg.model.is_none() {
        cfg.model = Some(close_core::config::ModelConfig::default());
    }
    let Some(model) = cfg.model.as_mut() else {
        return Ok(false);
    };
    if model.active_profile.as_deref() == Some(name) {
        return Ok(false);
    }
    model.active_profile = Some(name.to_string());
    save_config_in(dir, &cfg)?;
    Ok(true)
}

/// The profiles the user has configured, one readable line each.
///
/// The terminal's model sheet and the app's model panel read the same list;
/// this is the shared rendering of it.
pub fn profile_lines(cfg: &Config) -> Vec<String> {
    let mut lines = Vec::new();
    let active = cfg
        .model
        .as_ref()
        .and_then(|m| m.active_profile.as_deref())
        .unwrap_or("");
    for p in &cfg.profiles {
        let mark = if p.name == active { "*" } else { " " };
        lines.push(format!(
            "{mark} {} · model={} · base_url={} · window={} · effort={}",
            p.name,
            if p.model.is_empty() { "(unset)" } else { p.model.as_str() },
            if p.base_url.is_empty() { "(unset)" } else { p.base_url.as_str() },
            p.context_window,
            p.effort.as_str()
        ));
    }
    lines
}

/// Set one field of one configured profile and write the file.
///
/// v5.3.1: the terminal could SWITCH a model but never EDIT one, so a model
/// whose endpoint or window was wrong had to be fixed in the app or by hand in
/// `config.toml`. This is the keyboard path to the same edit the app's model
/// sheet makes.
pub fn set_profile_field(name: &str, field: &str, value: &str) -> Result<String> {
    set_profile_field_in(&Config::user_data_dir(), name, field, value)
}

/// [`set_profile_field`], into an explicit config directory.
pub fn set_profile_field_in(
    dir: &std::path::Path,
    name: &str,
    field: &str,
    value: &str,
) -> Result<String> {
    let mut cfg = config_for_write_in(dir)?;
    let Some(profile) = cfg.profiles.iter_mut().find(|p| p.name == name) else {
        bail!(
            "no profile named '{name}'. Configured: {}",
            if cfg.profiles.is_empty() {
                "(none)".to_string()
            } else {
                cfg.profiles
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
    };
    let shown = match field.trim().to_ascii_lowercase().as_str() {
        "model" => {
            profile.model = value.to_string();
            format!("model = {}", profile.model)
        }
        "base_url" | "url" | "endpoint" => {
            profile.base_url = value.to_string();
            format!("base_url = {}", profile.base_url)
        }
        "api_key" | "key" => {
            profile.api_key = value.to_string();
            // v5.3.1: the key never goes back to the transcript; the line says
            // only that a key was stored.
            "api_key = (stored)".to_string()
        }
        "vendor" => {
            profile.vendor = value.to_string();
            format!("vendor = {}", profile.vendor)
        }
        "context_window" | "window" => {
            let n: u64 = value
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("context_window must be a whole number of tokens, got '{value}'"))?;
            profile.context_window = n;
            format!("context_window = {n}")
        }
        "effort" => {
            let e = close_core::config::ReasoningEffort::parse(value)
                .ok_or_else(|| anyhow::anyhow!("effort must be one of low | medium | high | max, got '{value}'"))?;
            profile.effort = e;
            format!("effort = {}", profile.effort.as_str())
        }
        "reasoning" => {
            let m = close_core::config::ReasoningMode::parse(value)
                .ok_or_else(|| anyhow::anyhow!("reasoning must be one of auto | on | off, got '{value}'"))?;
            profile.reasoning = m;
            format!("reasoning = {}", profile.reasoning.as_str())
        }
        "thinking_wire" => {
            profile.thinking_wire = value.to_string();
            format!("thinking_wire = {}", profile.thinking_wire)
        }
        "wire_api" => {
            profile.wire_api = value.to_string();
            format!("wire_api = {}", profile.wire_api)
        }
        other => bail!(
            "unknown profile field '{other}'. Known fields: model, base_url, api_key, vendor, context_window, effort, reasoning, thinking_wire, wire_api"
        ),
    };
    save_config_in(dir, &cfg)?;
    Ok(shown)
}

/// Add a profile to `config.toml` and write the file.
///
/// The keyboard equivalent of the app's "add model" sheet: name, endpoint,
/// key and model id, then the optional fields.
pub fn add_profile(
    name: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    context_window: Option<u64>,
) -> Result<String> {
    add_profile_in(
        &Config::user_data_dir(),
        name,
        base_url,
        api_key,
        model,
        context_window,
    )
}

/// [`add_profile`], into an explicit config directory.
pub fn add_profile_in(
    dir: &std::path::Path,
    name: &str,
    base_url: &str,
    api_key: &str,
    model: &str,
    context_window: Option<u64>,
) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a profile needs a name: /model add <name> <base_url> <api_key> <model>");
    }
    let mut cfg = config_for_write_in(dir)?;
    if cfg.profiles.iter().any(|p| p.name == name) {
        bail!("a profile named '{name}' already exists — use /model set {name} <field> <value> to change it");
    }
    let mut profile = close_core::config::ModelProfile {
        name: name.to_string(),
        vendor: "custom".to_string(),
        base_url: base_url.trim().to_string(),
        api_key: api_key.trim().to_string(),
        api_key_ref: None,
        model: model.trim().to_string(),
        vision: false,
        video: false,
        audio: false,
        reasoning: close_core::config::ReasoningMode::Auto,
        effort: close_core::config::ReasoningEffort::default(),
        context_window: context_window
            .unwrap_or_else(|| close_core::config::known_context_window(model.trim()).unwrap_or(32_768)),
        thinking_wire: String::new(),
        wire_api: "openai".to_string(),
        api_key_env: None,
        headers: Default::default(),
    };
    if profile.base_url.is_empty() {
        bail!("a profile needs an endpoint: /model add <name> <base_url> <api_key> <model>");
    }
    if profile.model.is_empty() {
        bail!("a profile needs a model id: /model add <name> <base_url> <api_key> <model>");
    }
    // v5.3.1: no OS keychain on a headless machine -> keep the key in the
    // file (mode 0600) instead of failing the whole add.
    if !close_core::secrets::store_available() {
        profile.api_key_ref = None;
    }
    cfg.profiles.push(profile);
    save_config_in(dir, &cfg)?;
    Ok(format!(
        "added profile '{name}' (model={}, base_url={}, window={})",
        model.trim(),
        base_url.trim(),
        cfg.profiles
            .last()
            .map(|p| p.context_window)
            .unwrap_or_default()
    ))
}

/// Remove one profile from `config.toml` and write the file.
pub fn remove_profile(name: &str) -> Result<String> {
    remove_profile_in(&Config::user_data_dir(), name)
}

/// [`remove_profile`], into an explicit config directory.
pub fn remove_profile_in(dir: &std::path::Path, name: &str) -> Result<String> {
    let mut cfg = config_for_write_in(dir)?;
    let before = cfg.profiles.len();
    cfg.profiles.retain(|p| p.name != name);
    if cfg.profiles.len() == before {
        bail!("no profile named '{name}'");
    }
    if let Some(m) = cfg.model.as_mut() {
        if m.active_profile.as_deref() == Some(name) {
            m.active_profile = None;
        }
    }
    save_config_in(dir, &cfg)?;
    Ok(format!("removed profile '{name}'"))
}

pub fn persist_thinking(
    mode: Option<close_core::config::ReasoningMode>,
    effort: Option<close_core::config::ReasoningEffort>,
) -> Result<bool> {
    let mut cfg = config_for_write()?;
    if !apply_thinking(&mut cfg, mode, effort) {
        return Ok(false);
    }
    save_config(&cfg)?;
    Ok(true)
}

/// Persist a sandbox tier into `[tools]` and apply it to this process.
///
/// The TUI settings sheet used to keep the tier in memory only, so quitting
/// the terminal reset it to whatever config.toml held. Every front end now
/// writes the same key the GUI and `close settings set sandbox` write, and
/// the next start reads it back through `[tools] sandbox`.
pub fn persist_sandbox(level: &str) -> Result<()> {
    let normalized = close_core::sandbox::SandboxMode::parse(level)
        .as_str()
        .to_string();
    let mut cfg = config_for_write()?;
    cfg.tools.sandbox = normalized;
    cfg.tools.apply_sandbox_runtime();
    save_config(&cfg)?;
    Ok(())
}

pub fn settings_pairs(cfg: &Config) -> Vec<(&'static str, String)> {
    settings_pairs_with(cfg, false)
}

/// The same list, with the credential fields optionally revealed.
///
/// T08: the sheet is masked by default. The TUI `/reveal` toggle and the CLI
/// `settings show --reveal` flag are the only ways to ask for the raw value.
pub fn settings_pairs_with(cfg: &Config, reveal: bool) -> Vec<(&'static str, String)> {
    let m = cfg.model.clone().unwrap_or_default();
    let profile = m.active_profile.clone().unwrap_or_else(|| "-".to_string());
    let caps = cfg.effective_media_capabilities();
    let on_off = |b: bool| if b { "on" } else { "off" }.to_string();
    let cap = |v: Option<u32>| match v {
        None => "auto".to_string(),
        Some(0) => "unlimited".to_string(),
        Some(n) => n.to_string(),
    };
    let or_none = |s: &str| {
        if s.trim().is_empty() {
            "none".to_string()
        } else {
            s.trim().to_string()
        }
    };
    let masked = |k: &str| {
        if k.trim().is_empty() {
            return "none".to_string();
        }
        if reveal {
            return k.to_string();
        }
        let r = close_gui::dto::mask_api_key(k);
        r
    };
    let url_shown = |u: &str| {
        if reveal {
            u.to_string()
        } else {
            close_core::secret_mask::mask(u)
        }
    };
    vec![
        ("model", m.model_name.clone()),
        ("profile", profile),
        // T08: a URL with user:password in it is a credential too.
        ("base-url", or_none(&url_shown(&m.base_url))),
        ("api-key", masked(&m.api_key)),
        (
            "wire",
            if m.wire_api.is_empty() {
                "openai".into()
            } else {
                m.wire_api.clone()
            },
        ),
        // Same value the GUI Settings view echoes: the effective window
        // (explicit [model] value, active profile, or the model's default).
        ("context", cfg.context_window().to_string()),
        // v4.0.4: the global output budget, same field the GUI General pane edits.
        ("max-tokens", m.max_tokens.to_string()),
        // v4.0.2: effective multimodal input declarations (active profile OR
        // [model] toggles), same names the GUI model page shows.
        ("vision", on_off(caps.vision)),
        ("video", on_off(caps.video)),
        ("audio", on_off(caps.audio)),
        ("thinking", thinking_pair(cfg).0),
        ("effort", thinking_pair(cfg).1),
        ("autonomy", m.autonomy_level.as_str().to_string()),
        ("trust-mode", on_off(m.trust_mode)),
        ("sandbox", cfg.tools.sandbox.clone()),
        (
            "intercept",
            if cfg.tools.intercept.trim().is_empty() {
                "auto".into()
            } else {
                cfg.tools.intercept.trim().to_ascii_lowercase()
            },
        ),
        ("approval-policy", cfg.tools.approval_policy.clone()),
        ("approval-timeout", format!("{}s", cfg.tools.approval_timeout_secs)),
        ("judge-enabled", on_off(cfg.tools.judge_enabled)),
        ("judge-timeout-ms", format!("{}ms", cfg.tools.judge_timeout_ms)),
        // v3.0.3 F1: the per-turn wall clock, in the unit the settings page
        // uses. 0 is spelled out — "0s" next to a switch reads like a bug.
        ("max-turn-secs", format!("{}s", cfg.tools.max_turn_secs)),
        ("confirm-timeout", format!("{}s", m.confirm_timeout_secs)),
        (
            "max-steps",
            m.max_steps
                .map(|v| v.to_string())
                .unwrap_or_else(|| "default".into()),
        ),
        ("theme", m.theme.clone()),
        ("sounds", on_off(cfg.tools.sounds_enabled)),
        // v3.0.5 (B-14): the task-list FAB, same spelling as `set` accepts.
        ("todo-fab", on_off(cfg.tools.todo_fab_enabled)),
        (
            "workspace",
            cfg.tools
                .allowed_dirs
                .first()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "none".into()),
        ),
        ("allowed-dirs", format!("{}", cfg.tools.allowed_dirs.len())),
        ("allowlist", format!("{} rules", m.allowlist.len())),
        (
            "python-path",
            m.python_path
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "auto".into()),
        ),
        ("cap-cloud", cap(m.cap_cloud)),
        ("cap-local", cap(m.cap_local)),
        (
            "search-endpoint",
            or_none(cfg.tools.search_endpoint.as_deref().unwrap_or("")),
        ),
        (
            "search-provider",
            if cfg.tools.search_provider.trim().is_empty() {
                "rotation".to_string()
            } else {
                cfg.tools.search_provider.trim().to_string()
            },
        ),
        ("search-key", masked(&cfg.tools.search_key)),
        ("search-url", or_none(&url_shown(&cfg.tools.search_url))),
        (
            "search-endpoints",
            if cfg.tools.search_endpoints.is_empty() {
                "none".to_string()
            } else {
                cfg.tools.search_endpoints.join(", ")
            },
        ),
        ("net-mode", cfg.net.mode().as_str().to_string()),
        (
            "net-allow",
            if cfg.net.allow.is_empty() {
                "none".to_string()
            } else {
                cfg.net.allow.join(", ")
            },
        ),
        // v3.0.6: the auto-update switch and its two required inputs. Same
        // spellings `set` accepts, and the values `set` can write back.
        ("auto-update", on_off(cfg.update.enabled)),
        ("update-check-hours", format!("{} h", cfg.update.interval_hours())),
        (
            "update-source",
            match cfg.update.source_label() {
                s if s.is_empty() => "none".to_string(),
                s => s,
            },
        ),
        (
            "update-pubkey",
            match close_core::update::trusted_key_summary() {
                (0, _) => "none".to_string(),
                (1, prefix) => format!("{prefix}… (1 key)"),
                (n, prefix) => format!("{prefix}… ({n} keys)"),
            },
        ),
    ]
}

pub fn settings_show(json: bool) -> Result<()> {
    settings_show_with(json, false)
}

/// T08: the settings sheet with an explicit reveal flag.
pub fn settings_show_with(json: bool, reveal: bool) -> Result<()> {
    let cfg = Config::load_user_config().unwrap_or_default();
    let pairs = settings_pairs_with(&cfg, reveal);
    if json {
        let map: serde_json::Map<String, serde_json::Value> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.clone())))
            .collect();
        println!("{}", serde_json::to_string_pretty(&map)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("settings", "config.toml"));
    println!();
    print!("{}", s.kv_block(&pairs));
    println!();
    println!("{}", s.note("hint: close settings set sandbox danger"));
    Ok(())
}

/// v3.0.3 F1: the turn ceiling, in seconds. Shared by the CLI parser and the
/// HTTP handler so the two cannot disagree about what "valid" means.
///
/// 0 is a real value (no limit). Nothing is clamped: a silently shortened
/// ceiling is a switch that lies about what it does. v5.3.1: there is no
/// upper bound - the old 24-hour cap is gone, so any whole number of seconds
/// (within u64) is accepted and stored as written.
pub fn parse_max_turn_secs(raw: &str) -> Result<u64> {
    let v = raw.trim();
    if v.is_empty() {
        bail!("max_turn_secs needs a whole number of seconds (0 = no limit)");
    }
    if v.starts_with('-') {
        bail!("max_turn_secs cannot be negative (got `{v}`); 0 means no limit");
    }
    let secs: u64 = v.parse().map_err(|_| {
        anyhow::anyhow!("max_turn_secs needs a whole number of seconds (got `{v}`); 0 means no limit")
    })?;
    Ok(secs)
}

fn parse_on_off(key: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => bail!("{key} must be on | off (got `{}`)", raw.trim()),
    }
}

fn parse_seconds_u32(key: &str, raw: &str) -> Result<u32> {
    let t = raw.trim();
    let trimmed = t.strip_suffix('s').unwrap_or(t).trim();
    if trimmed.starts_with('-') {
        bail!("{key} cannot be negative (got `{t}`)");
    }
    trimmed
        .parse::<u32>()
        .map_err(|_| anyhow::anyhow!("{key} needs a whole number of seconds (got `{t}`)"))
}

/// Split a CLI list value on commas, semicolons or newlines.
fn split_cli_list(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_clear_word(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "" | "none" | "clear" | "-")
}

/// One writer for the whole settings surface: the value is validated before the
/// file is touched, so a typo can never leave a half-written config behind.
///
/// Every key the GUI Settings panel writes is accepted here with the same
/// name (kebab-case or snake_case) and the same validation; Show echoes every
/// one of them back, so `set` accepts every value `show` prints.
pub fn settings_set(key: &str, value: &str) -> Result<()> {
    let mut cfg = config_for_write()?;
    let v = value.trim();
    let norm = key.trim().replace('_', "-");
    let k = norm.as_str();
    // `cfg.model` is optional; create it so the first `set` on a fresh install
    // writes into the same table the app reads.
    if cfg.model.is_none() {
        cfg.model = Some(Default::default());
    }
    match k {
        "model" => {
            if v.is_empty() {
                bail!("model needs a value, e.g. `close settings set model gpt-4o`");
            }
            if let Some(m) = cfg.model.as_mut() {
                m.model_name = v.to_string();
            }
            // Same as the GUI Settings save: keep the active profile in sync so
            // the runtime dials the model the user just named.
            if let Some(active) = cfg.model.as_ref().and_then(|m| m.active_profile.clone()) {
                if let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    p.model = v.to_string();
                }
            }
        }
        "base-url" => {
            if v.is_empty() {
                bail!("base-url needs a value, e.g. `close settings set base-url https://api.example.com/v1`");
            }
            if let Some(m) = cfg.model.as_mut() {
                m.base_url = v.to_string();
            }
            if let Some(active) = cfg.model.as_ref().and_then(|m| m.active_profile.clone()) {
                if let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    p.base_url = v.to_string();
                }
            }
        }
        "api-key" => {
            if v.contains('*') {
                bail!("api-key looks masked (contains *); pass the full key");
            }
            if v.is_empty() {
                bail!("api-key needs a value");
            }
            // v4.2.1: the active profile is the credential owner. Update it and
            // mirror [model] from the profile (single source), instead of
            // writing two independent slots that can drift apart.
            let active = cfg.model.as_ref().and_then(|m| m.active_profile.clone());
            if let Some(active) = active {
                if let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    p.api_key = v.to_string();
                    p.api_key_ref = None;
                }
                if let Some(p) = cfg.profiles.iter().find(|p| p.name == active).cloned() {
                    if let Some(m) = cfg.model.as_mut() {
                        m.mirror_profile(&p);
                    }
                }
            } else if let Some(m) = cfg.model.as_mut() {
                m.api_key = v.to_string();
                m.api_key_ref = None;
            }
        }
        "sandbox" => {
            if !matches!(v, "read-only" | "workspace" | "danger") {
                bail!("sandbox must be read-only | workspace | danger (got `{v}`)");
            }
            cfg.tools.sandbox = v.to_string();
            cfg.tools.apply_sandbox_runtime();
        }
        "intercept" => {
            // The GUI accepts `auto` (follow the sandbox); a typo must never
            // disable the gate, so only the four documented values are taken.
            let stored = match v.to_ascii_lowercase().as_str() {
                "auto" | "" => "auto".to_string(),
                "block" | "smart" | "off" => v.to_ascii_lowercase(),
                _ => bail!("intercept must be block | smart | off | auto (got `{v}`)"),
            };
            cfg.tools.intercept = stored;
        }
        "approval-policy" => {
            let parsed = match v.to_ascii_lowercase().as_str() {
                "ask" => "ask",
                "never" => "never",
                _ => bail!("approval-policy must be ask | never (got `{v}`)"),
            };
            cfg.tools.approval_policy = parsed.to_string();
            cfg.tools.apply_sandbox_runtime();
        }
        "judge-enabled" => {
            cfg.tools.judge_enabled = parse_on_off("judge-enabled", v)?;
        }
        "judge-timeout-ms" => {
            let raw = v.strip_suffix("ms").unwrap_or(v).trim();
            if raw.starts_with('-') {
                bail!("judge-timeout-ms cannot be negative (got `{v}`); 0 means the default 2000 ms");
            }
            let ms: u64 = raw.parse().map_err(|_| {
                anyhow::anyhow!("judge-timeout-ms needs whole milliseconds (got `{v}`)")
            })?;
            if ms > 60_000 {
                bail!("judge-timeout-ms is at most 60000 ms (1 minute); got {ms}");
            }
            cfg.tools.judge_timeout_ms = ms;
        }
        "autonomy" => {
            let parsed = match v.to_ascii_lowercase().as_str() {
                "cautious" => close_core::config::AutonomyLevel::Cautious,
                "balanced" => close_core::config::AutonomyLevel::Balanced,
                "full" => close_core::config::AutonomyLevel::Full,
                _ => bail!("autonomy must be cautious | balanced | full (got `{v}`)"),
            };
            if let Some(m) = cfg.model.as_mut() {
                m.autonomy_level = parsed;
            }
        }
        "trust-mode" => {
            let on = parse_on_off("trust-mode", v)?;
            if let Some(m) = cfg.model.as_mut() {
                m.trust_mode = on;
            }
        }
        "thinking" | "reasoning" => {
            let mode = close_core::config::ReasoningMode::parse(v).ok_or_else(|| {
                anyhow::anyhow!("thinking must be on | off | auto (got `{v}`)")
            })?;
            if !apply_thinking(&mut cfg, Some(mode), None) {
                bail!("no active model profile to write to - create one in the app first");
            }
        }
        "effort" => {
            let e = close_core::config::ReasoningEffort::parse(v).ok_or_else(|| {
                anyhow::anyhow!("effort must be low | medium | high | max (got `{v}`)")
            })?;
            if !apply_thinking(&mut cfg, None, Some(e)) {
                bail!("no active model profile to write to - create one in the app first");
            }
        }
        "wire" => {
            // `show` echoes whatever the file holds, so `set` must accept every
            // value it can print back — `chat` is the legacy name for the
            // OpenAI wire and `auto` is what `vendor_presets.rs:111` reads.
            let stored = match v {
                "openai" | "anthropic" | "gemini" => v.to_string(),
                "chat" => "openai".to_string(),
                "auto" => String::new(),
                _ => bail!("wire must be openai | anthropic | gemini | chat | auto (got `{v}`)"),
            };
            if let Some(m) = cfg.model.as_mut() {
                m.wire_api = stored.clone();
            }
            if let Some(active) = cfg.model.as_ref().and_then(|m| m.active_profile.clone()) {
                if let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    p.wire_api = stored;
                }
            }
        }
        "context" => {
            let n: u64 = v
                .parse()
                .map_err(|_| anyhow::anyhow!("context needs a number of tokens"))?;
            if let Some(m) = cfg.model.as_mut() {
                m.context_window = Some(n);
            }
            if let Some(active) = cfg.model.as_ref().and_then(|m| m.active_profile.clone()) {
                if let Some(p) = cfg.profiles.iter_mut().find(|p| p.name == active) {
                    p.context_window = n;
                }
            }
        }
        "max-tokens" => {
            let n: u32 = v
                .parse()
                .map_err(|_| anyhow::anyhow!("max-tokens needs a whole number of tokens"))?;
            if !(1_024..=131_072).contains(&n) {
                bail!("max-tokens must be between 1024 and 131072 (got {n})");
            }
            if let Some(m) = cfg.model.as_mut() {
                m.max_tokens = n;
            }
        }
        "approval-timeout" => {
            cfg.tools.approval_timeout_secs = parse_seconds_u32("approval-timeout", v)?;
        }
        "confirm-timeout" => {
            if let Some(m) = cfg.model.as_mut() {
                m.confirm_timeout_secs = parse_seconds_u32("confirm-timeout", v)?;
            }
        }
        "max-steps" => {
            let n: u32 = v.parse().map_err(|_| anyhow::anyhow!("max-steps needs a number"))?;
            if let Some(m) = cfg.model.as_mut() {
                // 0 = unlimited, the same value the GUI's blank field stores.
                m.max_steps = if n == 0 { None } else { Some(n) };
            }
        }
        // v3.0.3 F1: the per-turn wall clock. The user's own words are
        // `close settings set max_turn_secs 0`, so both spellings are accepted.
        // Validation is EXPLICIT and nothing is clamped: a negative or a word
        // is an error the caller can read. v5.3.1: no upper bound.
        "max-turn-secs" => {
            cfg.tools.max_turn_secs = parse_max_turn_secs(v)?;
        }
        "theme" => {
            // v1.0.113: the GUI ships dark + follow-system; the CLI accepts
            // every value the panel and show can produce.
            if !matches!(v, "light" | "cli" | "dark" | "auto") {
                bail!("theme must be light | dark | auto | cli (got `{v}`)");
            }
            if let Some(m) = cfg.model.as_mut() {
                m.theme = v.to_string();
            }
        }
        "sounds" => {
            cfg.tools.sounds_enabled = parse_on_off("sounds", v)?;
        }
        // v3.0.5 (B-14): the task-list floating button. The same switch the
        // settings pane shows; the CLI and the GUI write one file.
        "todo-fab" => {
            cfg.tools.todo_fab_enabled = parse_on_off("todo-fab", v)?;
        }
        "workspace" => {
            if is_clear_word(v) {
                cfg.tools.allowed_dirs = Vec::new();
            } else {
                let dir = std::path::PathBuf::from(v);
                let abs = if dir.is_relative() {
                    std::env::current_dir().unwrap_or_default().join(dir)
                } else {
                    dir
                };
                let resolved = close_core::path_policy::resolve_real(&abs);
                if !resolved.is_dir() {
                    bail!("the workspace must be an existing directory");
                }
                if resolved.parent().is_none() {
                    bail!("the filesystem root cannot be the workspace");
                }
                if close_core::path_policy::is_refused(&resolved) {
                    bail!("that path is not allowed as a workspace");
                }
                cfg.tools.allowed_dirs = vec![resolved];
            }
        }
        "python-path" => {
            let val = if matches!(v.to_ascii_lowercase().as_str(), "" | "auto" | "none") {
                None
            } else {
                Some(v.to_string())
            };
            if let Some(m) = cfg.model.as_mut() {
                m.python_path = val;
            }
        }
        "cap-cloud" | "cap-local" => {
            let parsed = match v.to_ascii_lowercase().as_str() {
                "" | "auto" | "default" | "none" => None,
                "0" | "unlimited" | "inf" | "∞" => Some(0),
                _ => {
                    let n: u32 = v.parse().map_err(|_| {
                        anyhow::anyhow!("{k} needs a number, auto or unlimited (got `{v}`)")
                    })?;
                    Some(n)
                }
            };
            if let Some(m) = cfg.model.as_mut() {
                if k == "cap-cloud" {
                    m.cap_cloud = parsed;
                } else {
                    m.cap_local = parsed;
                }
            }
        }
        "search-endpoint" => {
            cfg.tools.search_endpoint = if is_clear_word(v) {
                None
            } else {
                Some(v.to_string())
            };
        }
        "search-provider" => {
            let stored = match v.to_ascii_lowercase().as_str() {
                "" | "rotation" | "none" | "clear" => String::new(),
                "brave" | "tavily" | "searxng" => v.to_ascii_lowercase(),
                _ => bail!("search-provider must be rotation | brave | tavily | searxng (got `{v}`)"),
            };
            cfg.tools.search_provider = stored;
        }
        "search-key" => {
            if v.contains('*') {
                bail!("search-key looks masked (contains *); pass the full key");
            }
            if v.to_ascii_lowercase() == "none" || v.to_ascii_lowercase() == "clear" {
                cfg.tools.search_key.clear();
            } else if v.is_empty() {
                bail!("search-key needs a value (use `none` to clear it)");
            } else {
                cfg.tools.search_key = v.to_string();
            }
        }
        "search-url" => {
            cfg.tools.search_url = if is_clear_word(v) {
                String::new()
            } else {
                v.to_string()
            };
        }
        "search-endpoints" => {
            cfg.tools.search_endpoints = if is_clear_word(v) {
                Vec::new()
            } else {
                split_cli_list(v)
            };
        }
        "net-mode" => {
            let parsed = match v.to_ascii_lowercase().as_str() {
                "off" | "log" | "strict" => v.to_ascii_lowercase(),
                _ => bail!("net-mode must be off | log | strict (got `{v}`)"),
            };
            cfg.net.mode = parsed;
            cfg.install_net_policy();
        }
        "net-allow" => {
            cfg.net.allow = if is_clear_word(v) {
                Vec::new()
            } else {
                split_cli_list(v)
            };
            cfg.install_net_policy();
        }
        // v4.0.2: multimodal input declarations. Same behavior as the GUI model
        // page: writing a toggle updates [model].<flag>_enabled AND the active
        // profile's <flag> when one is active (both sides stay in sync).
        "vision" | "video" | "audio" | "vision-enabled" | "video-enabled" | "audio-enabled" => {
            let field = k.strip_suffix("-enabled").unwrap_or(k);
            let on = parse_on_off(field, v)?;
            let active_name = cfg.model.as_ref().and_then(|m| m.active_profile.clone());
            let mut active_prof =
                active_name.and_then(|n| cfg.profiles.iter_mut().find(|p| p.name == n));
            match field {
                "vision" => {
                    if let Some(m) = cfg.model.as_mut() {
                        m.vision_enabled = on;
                    }
                    if let Some(p) = active_prof.as_deref_mut() {
                        p.vision = on;
                    }
                }
                "video" => {
                    if let Some(m) = cfg.model.as_mut() {
                        m.video_enabled = on;
                    }
                    if let Some(p) = active_prof.as_deref_mut() {
                        p.video = on;
                    }
                }
                "audio" => {
                    if let Some(m) = cfg.model.as_mut() {
                        m.audio_enabled = on;
                    }
                    if let Some(p) = active_prof.as_deref_mut() {
                        p.audio = on;
                    }
                }
                _ => unreachable!(),
            }
        }
        // v3.0.6: the update settings. One implementation (`update::apply_setting`)
        // is shared with `POST /api/settings`, so the CLI, the pane and the HTTP
        // API cannot disagree about a value or a refusal.
        other if close_core::update::is_setting_key(other) => {
            close_core::update::apply_setting(&mut cfg.update, other, v)
                .map_err(|m| anyhow::anyhow!(m))?;
        }
        other => bail!(
            "unknown setting `{other}` · known: model profile base-url api-key wire context \
             max-tokens vision video audio thinking effort autonomy trust-mode sandbox intercept \
             approval-policy approval-timeout judge-enabled judge-timeout-ms max-turn-secs \
             confirm-timeout max-steps theme sounds todo-fab workspace python-path \
             cap-cloud cap-local search-endpoint search-provider search-key search-url \
             search-endpoints net-mode net-allow auto-update update-check-hours update-source \
             update-pubkey"
        ),
    }
    let path = Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let warnings = cfg.save_reporting(&path)?;
    let s = st();
    let shown = if matches!(k, "api-key" | "search-key") {
        "****".to_string()
    } else {
        v.to_string()
    };
    println!("{}", s.status(style::SYM_OK, Color::Ok, &format!("{key} = {shown}")));
    for w in warnings {
        println!("{}", s.note(&format!("warning: {w}")));
    }
    println!("{}", s.note(&format!("saved to {}", path.display())));
    Ok(())
}

// -------------------------------------------------------------- plan / jobs

pub fn plan_show(session: Option<&str>, json: bool) -> Result<()> {
    let db = db()?;
    let id = match session {
        Some(s) => resolve_session(&db, s)?,
        None => db
            .list_sessions()?
            .first()
            .map(|r| r.id.clone())
            .ok_or_else(|| anyhow::anyhow!("no conversations yet - `close session new`"))?,
    };
    let plan = db.active_plan(&id)?;
    if json {
        println!("{}", serde_json::json!({ "session": id, "plan": plan }));
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("plan", &short(&id)));
    match plan {
        Some(text) => {
            println!();
            for line in text.lines() {
                println!("  {line}");
            }
        }
        None => println!("{}", s.status(style::SYM_IDLE, Color::Dim, "no active plan")),
    }
    Ok(())
}

pub fn jobs_list(session: Option<&str>, json: bool) -> Result<()> {
    let db = db()?;
    let session = match session {
        Some(s) => Some(resolve_session(&db, s)?),
        None => None,
    };
    let rows = db.bg_list(session.as_deref().unwrap_or(""), None)?;
    let rows: Vec<_> = match session.as_deref() {
        Some(s) => rows.into_iter().filter(|r| r.session_id == s).collect(),
        None => rows,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("jobs", &format!("{} job(s)", rows.len())));
    if rows.is_empty() {
        println!("{}", s.status(style::SYM_IDLE, Color::Dim, "no background jobs"));
        return Ok(());
    }
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            vec![
                r.status.clone(),
                r.kind.clone(),
                r.tool.clone().unwrap_or_else(|| "-".into()),
                r.summary.clone().unwrap_or_else(|| short(&r.id)),
                r.started_at.chars().take(19).collect(),
            ]
        })
        .collect();
    println!();
    print!("{}", s.table(&["status", "kind", "tool", "summary", "started"], &table, &[]));
    Ok(())
}

// ------------------------------------------------------- undo / changes

pub fn undo_list(json: bool) -> Result<()> {
    // Every turn, not the last ten. The 10 was a display shortcut that made
    // `close undo` silently unable to reach anything older than the tenth
    // manifest — the window was the bug, not the size of the list.
    let manifests = close_core::journal::list_recent_manifests(usize::MAX);
    if json {
        let items: Vec<serde_json::Value> = manifests
            .iter()
            .map(|m| serde_json::json!({ "task_id": m.task_id, "changes": m.changes.len() }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("undo", &format!("{} turn(s)", manifests.len())));
    if manifests.is_empty() {
        println!("{}", s.status(style::SYM_IDLE, Color::Dim, "nothing to undo"));
        return Ok(());
    }
    let table: Vec<Vec<String>> = manifests
        .iter()
        .map(|m| vec![short(&m.task_id), format!("{} file(s)", m.changes.len())])
        .collect();
    println!();
    print!("{}", s.table(&["task", "changed"], &table, &[]));
    println!();
    println!("{}", s.note("hint: close undo <task> · close undo <task> --path src/main.rs"));
    Ok(())
}

/// Resolve a full or unique-prefix task id against the undo journal.
///
/// `close undo` used to hand the typed string straight to the journal path,
/// so the short id printed by `close undo` / `close changes` failed with an OS
/// "no such file" error while the full id worked. A prefix that matches
/// exactly one manifest is expanded to that manifest's full id; anything else
/// is returned unchanged so the caller still reports the original task name.
fn resolve_undo_task_id(task_id: &str) -> Result<String> {
    let trimmed = task_id.trim();
    if trimmed.is_empty() {
        return Ok(task_id.to_string());
    }
    if close_core::paths::journal_dir(trimmed).join("manifest.json").is_file() {
        return Ok(trimmed.to_string());
    }
    let matches: Vec<String> = close_core::journal::list_recent_manifests(usize::MAX)
        .into_iter()
        .map(|m| m.task_id)
        .filter(|id| id.starts_with(trimmed))
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().unwrap_or_else(|| trimmed.to_string())),
        n if n > 1 => {
            let mut shown = matches.clone();
            shown.sort();
            bail!("ambiguous task id prefix {trimmed}: matches {}", shown.join(", "));
        }
        _ => Ok(trimmed.to_string()),
    }
}

pub fn undo_apply(task_id: &str, path: Option<&str>, json: bool) -> Result<()> {
    let resolved_id = resolve_undo_task_id(task_id)?;
    let result = match path {
        Some(p) => close_core::journal::apply_undo_file(&resolved_id, p),
        None => close_core::journal::apply_undo(&resolved_id),
    };
    let s = st();
    match result {
        Ok(summary) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "task_id": task_id,
                        "path": path,
                        "summary": summary,
                    }))?
                );
            } else {
                println!("{}", s.status(style::SYM_OK, Color::Ok, &summary));
            }
            Ok(())
        }
        Err(e) => {
            // Name the task in the failure: the old message was an opaque
            // "undo failed", so neither a user nor a test could tell which
            // task (or which layer) refused.
            let message = format!("undo failed for task {task_id}: {e}");
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": false,
                        "task_id": task_id,
                        "path": path,
                        "error": message,
                    }))?
                );
            } else {
                println!("{}", s.status(style::SYM_ERR, Color::Err, &message));
            }
            bail!(message)
        }
    }
}

/// The rows `close changes --json` prints.
///
/// Pure, so the field set is testable without capturing stdout — and the field
/// set is the point. A caller who wants the "before" bytes cannot do anything
/// with `{kind, path, task_id}`: it needs the file those bytes live in
/// (`backup_path`), whether one was taken (`backup_status`) and whether undo
/// will therefore act (`undoable`). All three are already in the manifest; they
/// were simply not passed on, which is why the terminal had no way to reach the
/// pre-image the window fetches over `/api/preimage`.
pub fn changes_json_rows(manifests: &[close_core::journal::UndoManifest]) -> Vec<serde_json::Value> {
    let mut items = Vec::new();
    for m in manifests {
        for c in &m.changes {
            items.push(serde_json::json!({
                "task_id": m.task_id,
                "path": c.path.to_string_lossy(),
                "kind": c.kind,
                "backup_path": c
                    .backup_path
                    .as_ref()
                    .map(|b| b.to_string_lossy().to_string()),
                "backup_status": c.backup_status,
                // The same predicate undo itself applies, so this field can
                // never claim a restore that would then be skipped.
                // After a successful undo the manifest is marked applied and
                // the change can no longer be undone; never report true again.
                "undoable": !m.applied && close_core::journal::change_is_undoable(c),
            }));
        }
    }
    items
}

pub fn changes_list(recent: usize, json: bool) -> Result<()> {
    let limit = if recent == 0 { usize::MAX } else { recent };
    let manifests = close_core::journal::list_recent_manifests(limit);
    let items = changes_json_rows(&manifests);
    if json {
        println!("{}", serde_json::to_string_pretty(&items)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("changes", &format!("{} file(s)", items.len())));
    if items.is_empty() {
        println!("{}", s.status(style::SYM_IDLE, Color::Dim, "no file changes recorded"));
        return Ok(());
    }
    println!();
    for item in &items {
        let kind = item["kind"].as_str().unwrap_or("?");
        let glyph = match kind {
            "created" => s.paint(Color::Ok, "+"),
            "deleted" => s.paint(Color::Err, "-"),
            _ => s.paint(Color::Warn, "~"),
        };
        println!(
            "{glyph} {}  {}",
            item["path"].as_str().unwrap_or(""),
            s.paint(Color::Dim, &short(item["task_id"].as_str().unwrap_or("")))
        );
    }
    Ok(())
}

// ------------------------------------------------------------------ files

pub fn files_ls(path: Option<&str>) -> Result<()> {
    let cfg = Config::load_auto();
    let root = path
        .map(std::path::PathBuf::from)
        .or_else(|| cfg.tools.allowed_dirs.first().cloned())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));
    let root = within_workspace(&root)?;
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<(String, u64)> = Vec::new();
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git" {
            continue;
        }
        let meta = entry.metadata()?;
        if meta.is_dir() {
            dirs.push(format!("{name}/"));
        } else {
            files.push((name, meta.len()));
        }
    }
    dirs.sort();
    files.sort();
    let s = st();
    println!(
        "{}",
        s.head("files", &format!("{} entries · {}", dirs.len() + files.len(), root.display()))
    );
    println!();
    for d in &dirs {
        println!("  {} {d}", s.paint(Color::Accent, "/"));
    }
    for (f, size) in &files {
        println!("    {f}  {}", s.paint(Color::Dim, &format!("{size}B")));
    }
    Ok(())
}

/// Resolve `p` and refuse it unless it sits inside the workspace.
///
/// `files` is the terminal's stand-in for the app's file browser, and the
/// browser is confined to the session workspace. `close files cat /etc/hosts`
/// used to read anything the process could — read-only, but not what the panel
/// it mirrors would ever show.
fn within_workspace(p: &std::path::Path) -> Result<std::path::PathBuf> {
    let real = std::fs::canonicalize(p)
        .map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
    let cfg = Config::load_auto();
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for d in &cfg.tools.allowed_dirs {
        if let Ok(r) = std::fs::canonicalize(d) {
            roots.push(r);
        }
    }
    if let Ok(cwd) = std::env::current_dir().and_then(std::fs::canonicalize) {
        roots.push(cwd);
    }
    if roots.iter().any(|r| real.starts_with(r)) {
        return Ok(real);
    }
    bail!(
        "{} is outside the workspace (allowed: {})",
        real.display(),
        roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

pub fn files_cat(path: &str) -> Result<()> {
    let p = within_workspace(std::path::Path::new(path))?;
    let bytes = std::fs::read(p)?;
    let text = String::from_utf8_lossy(&bytes);
    let s = st();
    println!("{}", s.head(path, &format!("{} bytes", bytes.len())));
    println!();
    let total = text.lines().count();
    for (i, line) in text.lines().take(400).enumerate() {
        println!("{:>4} {}", s.paint(Color::Dim, &format!("{}", i + 1)), line);
    }
    if total > 400 {
        println!("{}", s.note("(first 400 lines; use `sed -n` for the rest)"));
    }
    Ok(())
}

// -------------------------------------------------------------- allowlist

/// The user config, for a command that is going to SAVE it.
///
/// A `config.toml` that exists but cannot be parsed must stop the write. The
/// old path fell back to `Config::default()` and then saved, so one bad line
/// (or a key this build does not know) silently replaced every setting the user
/// had written with defaults (CLI-002). A missing file is a genuine first run
/// and still starts from defaults.
///
/// It lives here rather than in `main.rs` because the TUI scenario test compiles
/// `main.rs` as a module: a helper only `main` can see is invisible to it.
pub fn config_for_write() -> Result<Config> {
    let path = Config::user_data_dir().join("config.toml");
    match Config::load_user_config() {
        Ok(cfg) => Ok(cfg),
        Err(e) => {
            if path.exists() {
                bail!(
                    "refusing to overwrite {}: it exists but could not be used ({e:#}). Fix or move it, then retry — saving now would replace all your settings with defaults.",
                    path.display()
                );
            }
            Ok(Config::default())
        }
    }
}

/// The config to write, from an explicit directory.
fn config_for_write_in(dir: &std::path::Path) -> Result<Config> {
    let path = dir.join("config.toml");
    match Config::load(&path) {
        Ok(cfg) => Ok(cfg),
        Err(e) => {
            if path.exists() {
                bail!(
                    "refusing to overwrite {}: it exists but could not be used ({e:#}). Fix or move it, then retry — saving now would replace all your settings with defaults.",
                    path.display()
                );
            }
            Ok(Config::default())
        }
    }
}

/// Write the config into an explicit directory.
fn save_config_in(dir: &std::path::Path, cfg: &Config) -> Result<()> {
    let path = dir.join("config.toml");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    cfg.save(&path)?;
    Ok(())
}
fn save_config(cfg: &Config) -> Result<()> {
    let path = Config::user_data_dir().join("config.toml");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    cfg.save(&path)?;
    Ok(())
}

pub fn allowlist_list(json: bool) -> Result<()> {
    let cfg = Config::load_user_config().unwrap_or_default();
    let rules = cfg.model.as_ref().map(|m| m.allowlist.clone()).unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&rules)?);
        return Ok(());
    }
    let s = st();
    println!("{}", s.head("allowlist", &format!("{} rule(s)", rules.len())));
    if rules.is_empty() {
        println!("{}", s.status(style::SYM_IDLE, Color::Dim, "nothing permanently allowed"));
        println!("{}", s.note("hint: close allowlist add blacklist:path"));
        return Ok(());
    }
    println!();
    for r in &rules {
        println!("  {} {r}", s.paint(Color::Ok, style::SYM_OK));
    }
    Ok(())
}

/// The app's own data directory is never allowlistable: `safety.rs` refuses it,
/// and a CLI that could re-admit it would be a way around the one hard rule.
/// Matched against `paths::data_root()` rather than a literal, so the rule
/// follows the directory if it ever moves.
fn reject_protected(rule: &str) -> Result<()> {
    if rule.trim().is_empty() {
        bail!("a rule id is required");
    }
    let data = close_core::paths::data_root().to_string_lossy().to_string();
    if !data.is_empty() && rule.contains(&data) {
        bail!("the app's own data directory can never be allowlisted");
    }
    Ok(())
}

pub fn allowlist_add(rule: &str) -> Result<()> {
    reject_protected(rule)?;
    let mut cfg = config_for_write()?;
    if cfg.model.is_none() {
        cfg.model = Some(Default::default());
    }
    if let Some(m) = cfg.model.as_mut() {
        if !m.allowlist.iter().any(|r| r == rule) {
            m.allowlist.push(rule.to_string());
        }
    }
    save_config(&cfg)?;
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("allowed {rule}")));
    Ok(())
}

pub fn allowlist_remove(rule: &str) -> Result<()> {
    let mut cfg = config_for_write()?;
    let before = cfg.model.as_ref().map(|m| m.allowlist.len()).unwrap_or(0);
    if let Some(m) = cfg.model.as_mut() {
        m.allowlist.retain(|r| r != rule);
    }
    let after = cfg.model.as_ref().map(|m| m.allowlist.len()).unwrap_or(0);
    if before == after {
        bail!("rule `{rule}` is not in the allowlist");
    }
    save_config(&cfg)?;
    println!("{}", st().status(style::SYM_OK, Color::Ok, &format!("removed {rule}")));
    Ok(())
}

// ---------------------------------------------------------------- resume

/// Turn stored messages into model context.
///
/// Only user and assistant rows are replayed. A tool row describes a call this
/// run did not make, and the wire insists every `tool` message answers a
/// `tool_call_id` on the preceding assistant message — replaying the rows
/// without their calls is exactly the 400 this release already fixed once.
/// Pure, so the mapping is testable without a provider.
pub fn history_from(rows: &[close_gui::db::MessageRow]) -> Vec<close_core::provider::ChatMessage> {
    use close_core::provider::ChatMessage;
    let mut out = Vec::new();
    for m in rows {
        match m.role.as_str() {
            "user" => out.push(ChatMessage::user(&m.content)),
            "assistant" => out.push(ChatMessage::assistant(&m.content)),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use close_core::config::{ModelConfig, ReasoningEffort, ReasoningMode};
    use close_core::journal::{FileChange, UndoManifest};
    use close_gui::db::MessageRow;

    /// `close changes --json` is the terminal's way to the "before" bytes that
    /// the window fetches over `/api/preimage`. It used to print only
    /// {task_id, path, kind}, so the caller could see THAT a file changed and had
    /// no way to reach the pre-image at all — the reason the parity table's
    /// entry for that route had to be a lie when it claimed otherwise.
    #[test]
    fn changes_json_names_the_pre_image_and_whether_undo_will_act() {
        let dir = std::env::temp_dir().join(format!("close-changes-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let backup = dir.join("f_1_lib.rs");
        std::fs::write(&backup, "sum -= *v;\n").unwrap();
        let gone = dir.join("f_2_missing.rs");

        let mut m = UndoManifest::create("task-json");
        m.changes.push(FileChange {
            path: dir.join("src/lib.rs"),
            kind: "modified".into(),
            backup_path: Some(backup.clone()),
            backup_status: "backed_up".into(),
            origin: "observed".into(),
            ..Default::default()
        });
        // A modification whose pre-image is gone: reported, but NOT undoable.
        m.changes.push(FileChange {
            path: dir.join("src/other.rs"),
            kind: "modified".into(),
            backup_path: Some(gone),
            backup_status: "backup_missing".into(),
            origin: "observed".into(),
            ..Default::default()
        });
        // A creation undo deletes, so it needs attribution rather than a backup.
        m.changes.push(FileChange {
            path: dir.join("src/new.rs"),
            kind: "created".into(),
            backup_path: None,
            backup_status: "new_file".into(),
            origin: "declared".into(),
            ..Default::default()
        });

        let rows = changes_json_rows(std::slice::from_ref(&m));
        assert_eq!(rows.len(), 3, "one row per change: {rows:?}");
        assert_eq!(
            rows[0]["backup_path"], backup.to_string_lossy().as_ref(),
            "the pre-image FILE must be named, or nobody can read the before bytes: {:?}",
            rows[0]
        );
        assert_eq!(rows[0]["backup_status"], "backed_up");
        assert_eq!(rows[0]["undoable"], true);
        assert_eq!(rows[1]["undoable"], false, "a vanished pre-image is not undoable");
        assert!(rows[1]["backup_path"].is_string(), "the row still names the path it wanted");
        assert_eq!(rows[2]["undoable"], true, "a declared creation is removed by undo");
        assert!(rows[2]["backup_path"].is_null(), "a creation has no pre-image");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The depth and the switch live on the ACTIVE profile — `[model]` has no
    /// reasoning fields at all (`config.rs` ModelConfig), which is why the
    /// first version of this feature wrote a value nothing read back.
    #[test]
    fn thinking_is_written_to_the_active_profile_only() {
        // Each profile is built through serde so this test does not restate every
        // field: a new field with a default must not break it.
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig {
            active_profile: Some("active".into()),
            ..Default::default()
        });
        // `other` FIRST on purpose: an implementation that writes
        // `profiles[0]` instead of matching the name must fail this test.
        cfg.profiles = ["other", "active"]
            .iter()
            .map(|n| {
                serde_json::from_str(&format!(r#"{{"name":"{n}","effort":"high"}}"#))
                    .expect("ModelProfile must stay deserialisable from its name + effort")
            })
            .collect::<Vec<close_core::config::ModelProfile>>();
        assert!(apply_thinking(&mut cfg, Some(ReasoningMode::On), Some(ReasoningEffort::Max)));
        let by = |n: &str| cfg.profiles.iter().find(|p| p.name == n).unwrap().clone();
        assert_eq!(by("active").reasoning, ReasoningMode::On);
        assert_eq!(by("active").effort, ReasoningEffort::Max);
        // The neighbour must be untouched: "set everything" or "write [0]"
        // implementations fail here.
        assert_eq!(by("other").effort, ReasoningEffort::High);
        assert_eq!(by("other").reasoning, ReasoningMode::Auto);
    }

    /// No profile means no durable home. Reporting `false` lets the caller say
    /// "this session only" instead of silently dropping the user's choice.
    #[test]
    fn without_an_active_profile_nothing_is_claimed() {
        let mut cfg = Config::default();
        cfg.model = Some(ModelConfig::default());
        assert!(!apply_thinking(&mut cfg, Some(ReasoningMode::On), None));
        cfg.model = None;
        assert!(!apply_thinking(&mut cfg, None, Some(ReasoningEffort::Max)));
    }


    fn row(role: &str, content: &str, seq: i64) -> MessageRow {
        MessageRow {
            id: seq,
            session_id: "s".into(),
            role: role.into(),
            content: content.into(),
            tool_calls: None,
            created_at: "2026-12-03T00:00:00Z".into(),
            seq,
            attachments: Vec::new(),
            reasoning: None,
        }
    }

    #[test]
    fn history_keeps_user_and_assistant_in_order() {
        let rows = vec![
            row("user", "first", 1),
            row("assistant", "answer", 2),
            row("user", "second", 3),
        ];
        let h = history_from(&rows);
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].content, "first");
        assert_eq!(h[2].content, "second");
    }

    #[test]
    fn history_drops_tool_rows_that_would_break_the_pairing() {
        let rows = vec![
            row("user", "run it", 1),
            row("assistant", "", 2),
            row("tool", "[tool] ok", 3),
            row("assistant", "done", 4),
        ];
        let h = history_from(&rows);
        // The tool row is gone, and nothing claims a tool_call_id it cannot fill.
        assert_eq!(h.len(), 3);
        assert!(h.iter().all(|m| m.tool_call_id.is_none()));
        assert_eq!(h[2].content, "done");
    }

    #[test]
    fn t08_settings_pairs_mask_credentials_and_reveal_restores_them() {
        let mut cfg = Config::default();
        let mut m = ModelConfig::default();
        let key = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
        m.api_key = key.to_string();
        m.base_url = "https://user:hunter2pass@example.com/v1".to_string();
        cfg.model = Some(m);
        cfg.tools.search_key = key.to_string();
        cfg.tools.search_url = "https://user:hunter2pass@search.example.com".to_string();

        let find = |pairs: &Vec<(&'static str, String)>, k: &str| {
            pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone()).unwrap_or_default()
        };
        let masked = settings_pairs_with(&cfg, false);
        assert!(!find(&masked, "base-url").contains("hunter2pass"), "url password hidden");
        assert!(!find(&masked, "search-url").contains("hunter2pass"));
        assert!(!find(&masked, "api-key").contains("abcdefghijklmnop"));
        assert!(!find(&masked, "search-key").contains("abcdefghijklmnop"));

        let revealed = settings_pairs_with(&cfg, true);
        assert_eq!(find(&revealed, "base-url"), "https://user:hunter2pass@example.com/v1");
        assert_eq!(find(&revealed, "api-key"), key);
    }
}
