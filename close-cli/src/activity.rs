//! v5.0.0 — activity blocks for the terminal transcript (GUI-parity folds).
//!
//! One block accumulates a turn from real AgentEvents: counts, file/module sets
//! and the English summary shown as the folded block head. Thresholds and rules
//! mirror close-gui/web/activity.js (§2/§3 of the design). Strings read the en
//! column of close-core/data/tool-text.json when present, else a local fallback
//! with identical English wording.

use std::collections::{BTreeMap, BTreeSet};

#[path = "tui/activity_util.rs"]
mod util;
pub use util::{base_name, describe_live, file_edit_line, module_line, module_of};

pub const LONG_CALLS: usize = 8;
pub const LONG_THOUGHTS: usize = 10;
pub const LONG_EDITS: usize = 6;
pub const LONG_MS: u64 = 90_000;
pub const MAX_FAILURES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class { Think, Edit, Read, Run, Search, Agent, Other, Unknown }

impl Class {
    pub fn key(self) -> &'static str {
        match self {
            Class::Think => "think", Class::Edit => "edit", Class::Read => "read",
            Class::Run => "run", Class::Search => "search", Class::Agent => "agent",
            Class::Other => "other", Class::Unknown => "unknown",
        }
    }
    pub fn section_key(self) -> &'static str {
        match self {
            Class::Think => "act.section.think", Class::Edit => "act.section.edit",
            Class::Read => "act.section.read", Class::Run => "act.section.run",
            Class::Search => "act.section.search", Class::Agent => "act.section.agent",
            Class::Other => "act.section.other", Class::Unknown => "act.section.unknown",
        }
    }
    /// Fixed summary order (edit, read, think, run, search, agent, other, unknown).
    pub const ORDER: [Class; 8] = [
        Class::Edit, Class::Read, Class::Think, Class::Run,
        Class::Search, Class::Agent, Class::Other, Class::Unknown,
    ];
}

/// Classify a tool name into one of the eight activity classes.
pub fn classify(tool: &str) -> Class {
    let t = tool.to_lowercase();
    match t.as_str() {
        "think" | "thinking" | "reason" | "reasoning" => Class::Think,
        "write_file" | "create_file" | "edit_file" | "multi_edit" | "apply_patch"
        | "smart_patch" | "smart_apply" | "delete_file" | "git_restore" | "document_create"
        | "document_convert" | "document_recalculate" | "generate_image" => Class::Edit,
        "read_file" | "read_multiple_files" | "read" | "smart_read" | "view_image"
        | "show_image" | "read_image" | "read_media" | "view_task" | "document_read"
        | "document_render" | "job_output" | "session_event_read" | "git_status" | "git_diff" => Class::Read,
        "run_shell" | "python_exec" | "cargo_exec" | "bash" | "shell" | "run_command"
        | "exec_command" => Class::Run,
        "grep" | "grep_files" | "smart_grep" | "search" | "glob" | "glob_files" | "find_files"
        | "list_dir" | "directory_tree" | "ls" | "find_symbol" | "find_references"
        | "web_search" | "fetch_page" | "web_fetch" | "session_search" | "session_event_search"
        | "session_trace" | "session_event_trace" | "list_session" | "list_workspace"
        | "job_list" | "memory_search" | "memory_list" => Class::Search,
        "spawn_agent" | "fork_agent" | "close_dispatch" | "delegate_external_agent" => Class::Agent,
        _ => if close_core::tools::BUILTIN_TOOL_NAMES.iter().any(|n| n.eq_ignore_ascii_case(&t)) {
            Class::Other
        } else {
            Class::Unknown
        },
    }
}

/// English act.* template lookup: shared table first, local fallback second.
pub fn act_text(key: &str, vars: &[(&str, &str)]) -> String {
    let table = close_core::tool_text::table();
    if table.template("en", key).is_some() {
        return table.text("en", key, vars);
    }
    let tmpl = match key {
        "act.sep" => ", ", "act.more" => "+{n} more", "act.partial" => " (partial args)",
        "act.sum.edit" => "Edited {n} files", "act.sum.edit.one" => "Edited 1 file",
        "act.sum.read" => "Read {n} files", "act.sum.read.one" => "Read 1 file",
        "act.sum.think" => "Thought {n} times", "act.sum.think.one" => "Thought once",
        "act.sum.run" => "Ran {n} commands", "act.sum.run.one" => "Ran 1 command",
        "act.sum.search" => "Searched {n} times", "act.sum.search.one" => "Searched once",
        "act.sum.agent" => "Delegated {n} sub-tasks", "act.sum.agent.one" => "Delegated 1 sub-task",
        "act.sum.plan" => "Planned {n} steps", "act.sum.plan.one" => "Planned 1 step",
        "act.sum.other" => "{n} other actions", "act.sum.other.one" => "1 other action",
        "act.sum.unknown" => "Called {n} external tools", "act.sum.unknown.one" => "Called 1 external tool",
        "act.badge.failed" => "{n} failed", "act.badge.failed.one" => "1 failed",
        "act.term.failed" => "Failed", "act.term.blocked" => "Blocked", "act.term.cancelled" => "Cancelled",
        "act.live.think" => "Thinking", "act.live.read" => "Reading {name}", "act.live.edit" => "Editing {name}",
        "act.live.run" => "Running {cmd}", "act.live.search" => "Searching {pattern}",
        "act.live.agent" => "Waiting for sub-task {task}", "act.live.tool" => "Calling {name}",
        "act.live.answer" => "Writing the reply", "act.live.approval" => "Waiting for your approval: {name}",
        "act.live.retry" => "Retrying the model request (#{n})", "act.live.stalled" => "Waiting for the model or tool",
        "act.section.edit" => "Edits", "act.section.read" => "Reads", "act.section.think" => "Thinking",
        "act.section.plan" => "Plan",
        "act.section.run" => "Commands", "act.section.search" => "Searches", "act.section.agent" => "Sub-tasks",
        "act.section.other" => "Other", "act.section.unknown" => "External tools",
        "act.section.modules" => "{n} modules touched", "act.item.file" => "{name} {add} {del}",
        "act.item.module" => "{name} · {n} files", "act.item.think" => "Thought #{n} · {s}s",
        "act.item.unknown" => "{name} · external tool",
        _ => key,
    };
    fill_local(tmpl, vars)
}

fn fill_local(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { out.push_str(&rest[open..]); return out; };
        let name = &after[..close];
        match vars.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => { out.push('{'); out.push_str(name); out.push('}'); }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileStat { pub add: usize, pub del: usize, pub ok: bool }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivityStats {
    pub edit: usize, pub read: usize, pub think: usize, pub run: usize, pub search: usize,
    pub agent: usize, pub other: usize, pub unknown: usize, pub failed: usize, pub partial: bool,
    /// v5.2.1: steps of the latest todo_write (the model's plan). Folded turns
    /// show this count in the summary; expanding lists the steps themselves.
    pub plan_steps: usize,
    pub files_edited: BTreeMap<String, FileStat>,
    pub files_read: BTreeSet<String>,
    /// Module -> number of touched files.
    pub modules: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveActivity { pub kind: String, pub target: String }

impl LiveActivity {
    pub fn new(kind: &str, target: &str) -> Self {
        Self { kind: kind.to_string(), target: target.to_string() }
    }
    pub fn text(&self) -> String {
        match self.kind.as_str() {
            "think" => act_text("act.live.think", &[]),
            "read" => act_text("act.live.read", &[("name", &self.target)]),
            "edit" => act_text("act.live.edit", &[("name", &self.target)]),
            "run" => act_text("act.live.run", &[("cmd", &self.target)]),
            "search" => act_text("act.live.search", &[("pattern", &self.target)]),
            "agent" => act_text("act.live.agent", &[("task", &self.target)]),
            "tool" => act_text("act.live.tool", &[("name", &self.target)]),
            "answer" => act_text("act.live.answer", &[]),
            "approval" => act_text("act.live.approval", &[("name", &self.target)]),
            "retry" => act_text("act.live.retry", &[("n", &self.target)]),
            "stalled" => act_text("act.live.stalled", &[]),
            _ => act_text("act.live.tool", &[("name", &self.target)]),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatus { Running, Completed, Failed, Blocked, Cancelled }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldSource { Default, Auto, User }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldReason { Failed, Blocked, Cancelled, Error, Stuck, LongCalls, LongThink, LongEdits, LongTime, Failures }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldState { pub folded: bool, pub source: FoldSource, pub reason: Option<FoldReason>, pub latched: bool }

impl Default for FoldState {
    fn default() -> Self {
        Self { folded: false, source: FoldSource::Default, reason: None, latched: false }
    }
}

#[derive(Debug, Clone)]
pub struct ActivityBlock {
    /// Stable key "<session_id>:<turn_start_seq>".
    pub key: String,
    pub session_id: String,
    pub started_seq: u64,
    pub stats: ActivityStats,
    pub tool_calls: usize,
    pub calls_started: usize,
    pub live: Option<LiveActivity>,
    pub status: TurnStatus,
    pub fold: FoldState,
}

impl ActivityBlock {
    pub fn new(session_id: &str, started_seq: u64) -> Self {
        Self {
            key: format!("{session_id}:{started_seq}"), session_id: session_id.to_string(),
            started_seq, stats: ActivityStats::default(), tool_calls: 0, calls_started: 0,
            live: None, status: TurnStatus::Running, fold: FoldState::default(),
        }
    }
    pub fn record_think_seg(&mut self) {
        self.stats.think += 1;
        self.live = Some(LiveActivity::new("think", ""));
    }
    pub fn tool_started(&mut self, tool: &str, args: &str) {
        self.calls_started += 1;
        self.status = TurnStatus::Running;
        self.live = Some(describe_live(tool, args));
    }
    pub fn tool_finished(&mut self, tool: &str, args: &str, ok: bool, _result: Option<&str>) {
        self.tool_calls += 1;
        self.live = None;
        let trimmed = args.trim();
        if !trimmed.is_empty() && serde_json::from_str::<serde_json::Value>(trimmed).is_err() {
            self.stats.partial = true;
        }
        if !ok {
            self.stats.failed += 1;
            return;
        }
        // v5.2.1: the plan is its own summary fragment and its own expanded
        // section; it is no longer an anonymous "other action" whose payload
        // stayed spread out in the transcript.
        if tool.eq_ignore_ascii_case("todo_write") {
            if let Some(items) = plan_items(args) {
                self.stats.plan_steps = items.len();
                return;
            }
        }
        match classify(tool) {
            Class::Think => self.stats.think += 1,
            Class::Edit => {
                let (add, del) = util::edit_counts(args);
                let mut paths = util::paths_from_args(tool, args);
                if paths.is_empty() { paths.push(util::fallback_target(tool, args)); }
                for p in paths {
                    let st = self.stats.files_edited.entry(p.clone()).or_default();
                    st.add = st.add.max(add); st.del = st.del.max(del); st.ok = true;
                    self.bump_module(&p);
                }
                self.stats.edit = self.stats.files_edited.len();
            }
            Class::Read => {
                let mut paths = util::paths_from_args(tool, args);
                if paths.is_empty() { paths.push(util::fallback_target(tool, args)); }
                for p in paths { self.stats.files_read.insert(p.clone()); self.bump_module(&p); }
                self.stats.read = self.stats.files_read.len();
            }
            Class::Run => self.stats.run += 1,
            Class::Search => self.stats.search += 1,
            Class::Agent => self.stats.agent += 1,
            Class::Other => self.stats.other += 1,
            Class::Unknown => self.stats.unknown += 1,
        }
    }
    fn bump_module(&mut self, path: &str) {
        *self.stats.modules.entry(module_of(path)).or_insert(0) += 1;
    }
    /// An anomalous event (retry / stuck) forces this turn to fold once.
    pub fn note_anomaly(&mut self) {
        if self.fold.source != FoldSource::User && !self.fold.latched {
            self.fold = FoldState { folded: true, source: FoldSource::Auto, reason: Some(FoldReason::Stuck), latched: true };
        }
    }
    pub fn auto_reason(&self, elapsed_ms: u64) -> Option<FoldReason> {
        match self.status {
            TurnStatus::Failed => return Some(FoldReason::Failed),
            TurnStatus::Blocked => return Some(FoldReason::Blocked),
            TurnStatus::Cancelled => return Some(FoldReason::Cancelled),
            _ => {}
        }
        if self.stats.failed >= MAX_FAILURES { return Some(FoldReason::Failures); }
        if self.calls_started >= LONG_CALLS { return Some(FoldReason::LongCalls); }
        if self.stats.think >= LONG_THOUGHTS { return Some(FoldReason::LongThink); }
        if self.stats.files_edited.len() >= LONG_EDITS { return Some(FoldReason::LongEdits); }
        if elapsed_ms >= LONG_MS && self.status == TurnStatus::Running { return Some(FoldReason::LongTime); }
        None
    }
    /// Apply user override first (never overridden by rules), then the one-shot
    /// automatic fold, then the default >=2-calls fold.
    pub fn apply_rules(&mut self, user_open: Option<bool>, elapsed_ms: u64) {
        if let Some(open) = user_open {
            self.fold = FoldState { folded: !open, source: FoldSource::User, reason: None, latched: true };
            return;
        }
        if self.fold.source == FoldSource::User { return; }
        if !self.fold.latched {
            if let Some(reason) = self.auto_reason(elapsed_ms) {
                self.fold = FoldState { folded: true, source: FoldSource::Auto, reason: Some(reason), latched: true };
                return;
            }
        }
        if self.fold.source != FoldSource::Auto {
            self.fold.folded = self.tool_calls >= 2 || self.calls_started >= 2;
            self.fold.source = FoldSource::Default;
        }
    }
    pub fn finish(&mut self, status: TurnStatus) {
        self.status = status;
        self.live = None;
    }
    /// True when this turn is presented as a foldable activity block.
    pub fn is_block_mode(&self) -> bool {
        if self.fold.folded || self.fold.source == FoldSource::User || self.fold.reason.is_some()
            || self.fold.latched || self.tool_calls >= 2 || self.calls_started >= 2
            || self.stats.failed >= MAX_FAILURES || self.stats.think >= LONG_THOUGHTS
            || self.stats.plan_steps > 0
        {
            return true;
        }
        matches!(
            self.live.as_ref().map(|l| l.kind.as_str()),
            Some("read" | "edit" | "run" | "search" | "agent" | "tool" | "approval" | "retry" | "stalled")
        )
    }
    /// The one-line English summary (act.* templates, fixed class order).
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        match self.status {
            TurnStatus::Failed => parts.push(act_text("act.term.failed", &[])),
            TurnStatus::Blocked => parts.push(act_text("act.term.blocked", &[])),
            TurnStatus::Cancelled => parts.push(act_text("act.term.cancelled", &[])),
            _ => {}
        }
        if self.stats.failed > 0 {
            let key = if self.stats.failed == 1 { "act.badge.failed.one" } else { "act.badge.failed" };
            parts.push(act_text(key, &[("n", &self.stats.failed.to_string())]));
        }
        let mut sums: Vec<String> = Vec::new();
        if self.stats.plan_steps > 0 {
            let key = if self.stats.plan_steps == 1 { "act.sum.plan.one" } else { "act.sum.plan" };
            sums.push(act_text(key, &[("n", &self.stats.plan_steps.to_string())]));
        }
        for cls in Class::ORDER {
            let n = match cls {
                Class::Edit => self.stats.edit, Class::Read => self.stats.read, Class::Think => self.stats.think,
                Class::Run => self.stats.run, Class::Search => self.stats.search, Class::Agent => self.stats.agent,
                Class::Other => self.stats.other, Class::Unknown => self.stats.unknown,
            };
            if n == 0 { continue; }
            let many = format!("act.sum.{}", cls.key());
            let one = format!("{many}.one");
            sums.push(act_text(if n == 1 { &one } else { &many }, &[("n", &n.to_string())]));
        }
        if sums.len() > 4 {
            let extra = sums.len() - 4;
            sums.truncate(4);
            sums.push(act_text("act.more", &[("n", &extra.to_string())]));
        }
        parts.extend(sums);
        if let Some(live) = &self.live {
            let text = live.text();
            if !text.is_empty() { parts.push(text); }
        }
        let mut out = if parts.is_empty() { "Working".to_string() } else { parts.join(&act_text("act.sep", &[])) };
        if self.stats.partial { out.push_str(&act_text("act.partial", &[])); }
        out
    }
}



/// v5.2.1: parse a todo_write payload into (status, content) rows. Both the
/// current items key and the legacy todos key are accepted; a payload that is
/// not a list returns None so the raw tool row still renders as a fallback.
pub fn plan_items(args: &str) -> Option<Vec<(String, String)>> {
    let v: serde_json::Value = serde_json::from_str(args.trim()).ok()?;
    let arr = v.get("items").or_else(|| v.get("todos"))?.as_array()?;
    let mut out = Vec::new();
    for it in arr {
        let content = it
            .get("content")
            .or_else(|| it.get("title"))
            .or_else(|| it.get("text"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let status = it
            .get("status")
            .and_then(|x| x.as_str())
            .unwrap_or("pending")
            .trim()
            .to_string();
        if !content.is_empty() {
            out.push((status, content));
        }
    }
    Some(out)
}
