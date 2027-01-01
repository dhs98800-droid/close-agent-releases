use super::*;

impl TodoStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
            TodoStatus::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "completed" => TodoStatus::Completed,
            "in_progress" => TodoStatus::InProgress,
            "cancelled" => TodoStatus::Cancelled,
            _ => TodoStatus::Pending,
        }
    }

    /// The mark the tool renders (unchanged since 1.x: the GUI, the transcript
    /// and the tests all read these four glyphs).
    pub fn mark(self) -> &'static str {
        match self {
            TodoStatus::Completed => "[x]",
            TodoStatus::InProgress => "[>]",
            TodoStatus::Cancelled => "[-]",
            TodoStatus::Pending => "[ ]",
        }
    }
}

impl TodoList {
    pub fn summary(&self) -> String {
        let total = self.items.len();
        let done = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Completed)
            .count();
        let active = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::InProgress)
            .count();
        let cancelled = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Cancelled)
            .count();
        format!("{done}/{total} done · {active} in progress · {cancelled} cancelled")
    }

    pub fn render(&self) -> String {
        if self.items.is_empty() {
            return "(empty list)".to_string();
        }
        let mut out = String::new();
        for (i, item) in self.items.iter().enumerate() {
            out.push_str(&format!(
                "{}. {} {}\n",
                i + 1,
                item.status.mark(),
                item.content
            ));
        }
        out.push_str(&self.summary());
        out
    }
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::FileChanged => "file_changed",
            ActionKind::CommandOk => "command_ok",
            ActionKind::CommandFailed => "command_failed",
            ActionKind::ReadBack => "read_back",
        }
    }
}

impl Action {
    pub fn describes(&self) -> String {
        match self.kind {
            ActionKind::FileChanged => format!("{} {} ({})", self.tool, self.detail, self.target),
            ActionKind::CommandOk => format!("ran [{}] exit 0", clip(&self.target, 60)),
            ActionKind::CommandFailed => format!("ran [{}] failed", clip(&self.target, 60)),
            ActionKind::ReadBack => format!("read back {}", clip(&self.target, 60)),
        }
    }
}

impl EvidenceRef {
    pub(super) fn of(action: &Action) -> Self {
        Self {
            seq: action.seq,
            kind: action.kind,
            tool: action.tool.clone(),
            target: action.target.clone(),
        }
    }

    pub fn describes(&self) -> String {
        match self.kind {
            ActionKind::FileChanged => format!("{} changed {}", self.tool, clip(&self.target, 60)),
            ActionKind::CommandOk => format!("ran [{}] exit 0", clip(&self.target, 60)),
            ActionKind::ReadBack => format!("read back {}", clip(&self.target, 60)),
            ActionKind::CommandFailed => format!("{} FAILED {}", self.tool, clip(&self.target, 40)),
        }
    }
}

impl Progress {
    pub fn line(&self) -> String {
        format!(
            "{}/{} done · {} in progress · {} cancelled · progress {}%",
            self.done, self.total, self.in_progress, self.cancelled, self.percent
        )
    }
}

pub(super) fn reason_or(req: &PlanRequest, fallback: &str) -> String {
    let r = req.reason.trim();
    if r.is_empty() {
        fallback.to_string()
    } else {
        r.to_string()
    }
}

impl Want {
    pub(super) fn of(content: &str) -> Self {
        let c = content.to_lowercase();
        // Chinese keywords carry the same weight: this repo's users write plans
        // in Chinese, and a step written in Chinese must not fall through to the
        // weakest tier by accident.
        const VERIFY: &[&str] = &[
            "test", "run", "build", "compile", "verify", "check", "lint", "clippy", "pytest",
            "cargo", "npm", "tsc", "make", "exec", "\u{7f16}\u{8bd1}", "\u{9a8c}\u{8bc1}", "\u{8fd0}\u{884c}", "\u{6784}\u{5efa}", "\u{8dd1}",
        ];
        const READ: &[&str] = &[
            "read", "inspect", "look", "search", "grep", "find", "review", "audit", "analyse",
            "analyze", "\u{8bfb}\u{53d6}", "\u{67e5}\u{770b}", "\u{641c}\u{7d22}", "\u{5ba1}\u{67e5}", "\u{5206}\u{6790}",
        ];
        if VERIFY.iter().any(|k| c.contains(k)) {
            return Want::Command;
        }
        if READ.iter().any(|k| c.contains(k)) {
            return Want::Read;
        }
        Want::Change
    }
}

/// Does the step's text name the thing this action touched?
pub(super) fn target_named_in(content: &str, target: &str) -> bool {
    let content = content.to_lowercase();
    let target = target.replace('\\', "/").to_lowercase();
    if target.is_empty() {
        return false;
    }
    let base = target.rsplit('/').next().unwrap_or(&target);
    if base.chars().count() >= 3 && content.contains(base) {
        return true;
    }
    if target.chars().count() >= 6 && content.contains(&target) {
        return true;
    }
    false
}

/// Normalise away the whitespace a model changes between two calls.
pub(super) fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn dedupe(items: Vec<TodoItem>) -> Vec<TodoItem> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for item in items {
        let key = norm(&item.content);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(item);
    }
    out
}

pub(super) fn item_id(content: &str, idx: usize) -> String {
    let mut slug: String = content
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(24)
        .collect::<String>()
        .to_lowercase();
    if slug.is_empty() {
        slug = "step".to_string();
    }
    format!("{slug}-{idx}")
}

pub(super) fn clip(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

impl Delta {
    pub(super) fn between(old: &[PlanItem], requested: &[TodoItem]) -> Self {
        let old_norm: Vec<String> = old.iter().map(|i| norm(&i.content)).collect();
        let new_norm: Vec<String> = requested.iter().map(|i| norm(&i.content)).collect();
        let added = requested
            .iter()
            .filter(|i| !old_norm.contains(&norm(&i.content)))
            .map(|i| i.content.clone())
            .collect::<Vec<_>>();
        let removed = old
            .iter()
            .filter(|i| !new_norm.contains(&norm(&i.content)))
            .map(|i| i.content.clone())
            .collect::<Vec<_>>();
        let common_old: Vec<&String> = old_norm.iter().filter(|c| new_norm.contains(c)).collect();
        let common_new: Vec<&String> = new_norm.iter().filter(|c| old_norm.contains(c)).collect();
        Delta {
            added,
            removed,
            reordered: common_old != common_new,
        }
    }

    pub(super) fn is_structural(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty() || self.reordered
    }

    pub(super) fn describe(&self) -> Option<String> {
        if !self.is_structural() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        if !self.added.is_empty() {
            parts.push(format!(
                "added {}: {}",
                self.added.len(),
                self.added
                    .iter()
                    .map(|s| format!("\"{}\"", clip(s, 36)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !self.removed.is_empty() {
            parts.push(format!(
                "removed {}: {}",
                self.removed.len(),
                self.removed
                    .iter()
                    .map(|s| format!("\"{}\"", clip(s, 36)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if self.reordered {
            parts.push("reordered".to_string());
        }
        Some(parts.join("; "))
    }
}
