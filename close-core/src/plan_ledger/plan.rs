use super::*;

impl Plan {
    /// An empty plan for one task. Public so the GUI's contract tests can drive
    /// the REAL renderer instead of a hand-written sample of its output.
    pub fn new(task_id: &str) -> Self {
        Self {
            task_id: task_id.to_string(),
            revision: 0,
            seq: 0,
            pruned_through: 0,
            items: Vec::new(),
            changes: Vec::new(),
            actions: Vec::new(),
            version: LEDGER_VERSION,
        }
    }

    /// The computed progress rate: denominator = the live plan, numerator =
    /// completed steps that carry evidence.
    pub fn progress(&self) -> Progress {
        let live: Vec<&PlanItem> = self
            .items
            .iter()
            .filter(|i| i.status != TodoStatus::Cancelled)
            .collect();
        let total = live.len();
        let done = live
            .iter()
            .filter(|i| i.status == TodoStatus::Completed && !i.evidence.is_empty())
            .count();
        let in_progress = live
            .iter()
            .filter(|i| i.status == TodoStatus::InProgress)
            .count();
        let cancelled = self
            .items
            .iter()
            .filter(|i| i.status == TodoStatus::Cancelled)
            .count();
        let percent = if total == 0 {
            0
        } else {
            (done * 100 / total) as u32
        };
        Progress {
            done,
            total,
            cancelled,
            in_progress,
            percent,
        }
    }

    /// Append one observed action. Called by the loop after a tool ran.
    pub fn push_action(
        &mut self,
        kind: ActionKind,
        tool: &str,
        target: &str,
        ok: bool,
        detail: &str,
    ) {
        self.seq += 1;
        self.actions.push(Action {
            seq: self.seq,
            tool: tool.to_string(),
            kind,
            target: clip(target, 200),
            ok,
            detail: detail.to_string(),
        });
        if self.actions.len() > MAX_ACTIONS {
            let drop = self.actions.len() - MAX_ACTIONS;
            let highest = self
                .actions
                .get(drop.saturating_sub(1))
                .map(|a| a.seq)
                .unwrap_or(0);
            self.actions.drain(0..drop);
            // Remember what left, so a later completion claim can say "the
            // evidence window was pruned" instead of "nothing happened".
            self.pruned_through = self.pruned_through.max(highest);
        }
    }

    /// The evidence slots already earned (for the render).
    pub(super) fn evidence_for(&self, item: &PlanItem) -> String {
        item.evidence
            .iter()
            .map(|e| format!("{} (seq {})", e.describes(), e.seq))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// The tool's answer: the list, the computed progress, the refusals, and the
    /// last plan edit with its reason. Purely a projection of state.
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
            // v3.1.2 (P2-24): a note (e.g. "completion claim rejected") must
            // not be hidden behind leftover evidence.
            if !item.evidence.is_empty() {
                out.push_str(&format!("   evidence: {}\n", self.evidence_for(item)));
            }
            if !item.note.is_empty() {
                out.push_str(&format!("   note: {}\n", item.note));
            }
        }
        out.push_str(&self.progress().line());
        out.push_str(&format!(" · revision {}", self.revision));
        if let Some(last) = self.changes.iter().rev().find(|c| c.kind == "plan_edited") {
            let reason = if last.reason.is_empty() {
                "(none given)".to_string()
            } else {
                last.reason.clone()
            };
            out.push_str(&format!(
                "\nlast plan edit: rev {} {} — reason: {}",
                last.revision, last.detail, reason
            ));
        }
        out
    }

    /// The block re-injected into EVERY request. Bounded on purpose: it rides on
    /// the context budget of every step, so it may never grow with the plan.
    pub fn render_block(&self) -> String {
        if self.items.is_empty() {
            return String::new();
        }
        let progress = self.progress();
        let mut out = format!(
            "<plan-ledger task=\"{}\" revision=\"{}\" progress=\"{}%\">\n",
            clip(&self.task_id, 48),
            self.revision,
            progress.percent
        );
        out.push_str(&format!(
            "{}/{} steps evidenced · {} in progress ({} of {} rows cancelled)\n",
            progress.done,
            progress.total,
            progress.in_progress,
            progress.cancelled,
            self.items.len()
        ));
        // v3.0.6 (P1): the block used to render the FIRST 12 rows, so on a long
        // plan the row currently being worked on was not in the text the model
        // re-reads every step — the reminder pointed at the top of the plan
        // instead of at the work. Every in-progress row is always included; the
        // rest is filled in plan order, and the gaps say how many rows they hide.
        let mut show: Vec<usize> = (0..self.items.len())
            .filter(|i| self.items[*i].status == TodoStatus::InProgress)
            .take(PROMPT_BLOCK_MAX_ITEMS)
            .collect();
        for i in 0..self.items.len() {
            if show.len() >= PROMPT_BLOCK_MAX_ITEMS {
                break;
            }
            if !show.contains(&i) {
                show.push(i);
            }
        }
        show.sort_unstable();
        let mut last: Option<usize> = None;
        for i in show {
            if let Some(prev) = last {
                if i > prev + 1 {
                    out.push_str(&format!("… {} more\n", i - prev - 1));
                }
            }
            let item = &self.items[i];
            out.push_str(&format!(
                "{}. {} {}\n",
                i + 1,
                item.status.mark(),
                clip(&item.content, 90)
            ));
            last = Some(i);
        }
        let tail_hidden = self
            .items
            .len()
            .saturating_sub(last.map(|l| l + 1).unwrap_or(0));
        if tail_hidden > 0 {
            out.push_str(&format!("… {tail_hidden} more steps\n"));
        }
        if let Some(last) = self.changes.iter().rev().find(|c| c.kind == "plan_edited") {
            let reason = if last.reason.is_empty() {
                "(none given)".to_string()
            } else {
                clip(&last.reason, 100)
            };
            out.push_str(&format!(
                "last edit: rev {} {} — reason: {}\n",
                last.revision,
                clip(&last.detail, 80),
                reason
            ));
        }
        // P2-26: the count is over the WHOLE change log, not its last six
        // entries. Every other log type (accepted, edited, created) could push a
        // refusal out of a trailing window, so "N completion claim(s) were
        // refused" under-reported — or dropped to zero — exactly when the model
        // kept claiming completion without evidence.
        let refused = self
            .changes
            .iter()
            .filter(|c| c.kind == "completion_rejected")
            .count();
        if refused > 0 {
            out.push_str(&format!(
                "{refused} completion claim(s) were refused for lack of evidence\n"
            ));
        }
        out.push_str(
            "a tick needs evidence (a file changed / a command exited 0 / a read-back after the write); \
             editing the plan needs a reason\n</plan-ledger>",
        );
        if out.chars().count() > PROMPT_BLOCK_MAX_CHARS {
            out = out.chars().take(PROMPT_BLOCK_MAX_CHARS).collect();
            out.push_str("\n</plan-ledger>");
        }
        out
    }

    /// Apply one todo_write call.
    ///
    /// Order of operations matters and is the contract:
    /// 1. classify the delta against the CURRENT plan (add / remove / reorder);
    /// 2. refuse, unchanged, when that delta is structural and no reason was
    ///    given — a silent rewrite is exactly the bug this replaces;
    /// 3. otherwise apply, gating every "completed" on evidence;
    /// 4. bump the revision and append the change log.
    pub fn apply(&mut self, req: &PlanRequest) -> Result<ApplyReport, Refused> {
        let requested: Vec<TodoItem> = req
            .items
            .iter()
            .filter(|i| !i.content.trim().is_empty())
            .map(|i| TodoItem {
                content: i.content.trim().to_string(),
                status: i.status,
            })
            .collect();
        let requested = dedupe(requested);

        // A brand-new plan is a CREATION, not an edit: there is nothing to
        // explain yet. Every later structural change must carry a reason.
        // v3.1.2 (P2-25): "items is empty" is not "brand-new". Clearing the list
        // and rebuilding it was treated as a creation and bypassed the reason
        // requirement; a plan that ever had a created/edited entry is not first.
        let first = self.items.is_empty()
            && !self
                .changes
                .iter()
                .any(|c| c.kind == "created" || c.kind == "plan_edited");
        let delta = Delta::between(&self.items, &requested);
        let structural = if first { None } else { delta.describe() };
        if let Some(detail) = structural.as_deref() {
            if req.reason.trim().is_empty() {
                return Err(Refused {
                    message: format!(
                        "todo_write refused: the plan's STRUCTURE changed ({detail}) and no reason was given.\n\
                         Nothing was applied — the stored plan is unchanged.\n\
                         Re-send the same items with the reason field set to one sentence saying why the plan \
                         changed (for example: the patch step had to be split, because the move needs its own \
                         step). Status-only updates (pending -> in_progress -> completed) never need a reason."
                    ),
                });
            }
        }

        let now_seq = self.seq;
        let mut rejected: Vec<String> = Vec::new();
        let mut accepted: Vec<String> = Vec::new();
        let mut next: Vec<PlanItem> = Vec::with_capacity(requested.len());
        // v3.0.6 (P1): keyed by the SAME normalisation the structural delta
        // uses. Keying on the exact string meant "Edit src/lib.rs" and "edit
        // src/lib.rs" were two different steps: the second lost the evidence the
        // first had earned and fell back to pending — while Delta::between (which
        // normalises) saw no structural change and asked for no reason.
        let mut carry: HashMap<String, PlanItem> = HashMap::new();
        for item in self.items.iter() {
            carry.insert(norm(&item.content), item.clone());
        }

        for (idx, want) in requested.iter().enumerate() {
            let mut item = match carry.remove(&norm(&want.content)) {
                Some(old) => old,
                None => PlanItem {
                    id: item_id(&want.content, idx),
                    content: want.content.clone(),
                    status: TodoStatus::Pending,
                    evidence: Vec::new(),
                    watermark: now_seq,
                    note: String::new(),
                },
            };
            if item.id.is_empty() {
                item.id = item_id(&item.content, idx);
            }
            // The model's latest wording wins; the identity and the evidence do
            // not move because of a spelling change.
            item.content = want.content.clone();
            match want.status {
                TodoStatus::Completed => {
                    if item.status == TodoStatus::Completed && !item.evidence.is_empty() {
                        // Already earned. Re-sending it is a no-op, not a claim.
                        item.note.clear();
                    } else {
                        match self.find_evidence(&item) {
                            Some(action) => {
                                item.evidence = vec![EvidenceRef::of(&action)];
                                item.status = TodoStatus::Completed;
                                item.note.clear();
                                accepted.push(format!(
                                    "step {} \"{}\" backed by {}",
                                    idx + 1,
                                    clip(&item.content, 40),
                                    action.describes()
                                ));
                            }
                            None => {
                                // THE GATE. The model said done; nothing happened.
                                let seen = self.window_summary(&item);
                                // v3.1.1: a refused completion must NOT invent a
                                // running step. A new or pending item stays
                                // pending; an item that was already in progress
                                // stays in progress ONLY when this same call did
                                // not move another step to in_progress. The old
                                // unconditional `InProgress` here turned
                                // [completed(claimed), in_progress, ...] into two
                                // [>] rows — the first two items always looked
                                // "in progress" in every front end.
                                let another_in_progress = requested
                                    .iter()
                                    .enumerate()
                                    .any(|(j, w)| j != idx && w.status == TodoStatus::InProgress);
                                if item.status == TodoStatus::InProgress && another_in_progress {
                                    item.status = TodoStatus::Pending;
                                    item.watermark = now_seq;
                                }
                                // v3.1.2 (P2-24): drop any stale evidence so the
                                // rejection note is what the render shows.
                                item.evidence.clear();
                                item.note = format!(
                                    "completion claim rejected: no action since this step started backs it up{seen}"
                                );
                                rejected.push(format!(
                                    "step {} \"{}\": {}",
                                    idx + 1,
                                    clip(&item.content, 50),
                                    item.note
                                ));
                            }
                        }
                    }
                }
                TodoStatus::Cancelled => {
                    item.status = TodoStatus::Cancelled;
                    item.note.clear();
                }
                TodoStatus::InProgress => {
                    if item.status != TodoStatus::InProgress {
                        // A new attempt starts a new evidence window.
                        item.watermark = now_seq;
                    }
                    item.status = TodoStatus::InProgress;
                    item.note.clear();
                }
                TodoStatus::Pending => {
                    let was_pending = item.status == TodoStatus::Pending;
                    if item.status == TodoStatus::Completed && !item.evidence.is_empty() {
                        // Re-opening an evidenced step is a real regression: it
                        // survives (the model may know better) but is recorded.
                        self.changes.push(PlanChange {
                            revision: self.revision + 1,
                            seq: now_seq,
                            kind: "regressed".into(),
                            detail: format!("step \"{}\" re-opened", clip(&item.content, 50)),
                            reason: reason_or(req, "(no reason given)"),
                        });
                    }
                    item.status = TodoStatus::Pending;
                    item.note.clear();
                    // v3.1.2 (P2-24): re-opening a step drops the evidence of
                    // the completion that was just regressed; it no longer
                    // backs the new attempt (and must not hide a later note).
                    item.evidence.clear();
                    // v3.0.6 (P1): only a real TRANSITION starts a new evidence
                    // window. Bumping it on every apply meant that re-sending the
                    // list (to add one step) invalidated the actions that had
                    // already happened for the steps it did not touch, so their
                    // completion claims were refused afterwards — "補一步就作废
                    // 已发生的动作".
                    if !was_pending {
                        item.watermark = now_seq;
                    }
                }
            }
            next.push(item);
        }

        self.items = next;
        self.revision += 1;
        let revision = self.revision;
        if first {
            self.changes.push(PlanChange {
                revision,
                seq: now_seq,
                kind: "created".into(),
                detail: format!("{} steps", self.items.len()),
                reason: reason_or(req, ""),
            });
        }
        if let Some(detail) = structural {
            self.changes.push(PlanChange {
                revision,
                seq: now_seq,
                kind: "plan_edited".into(),
                detail,
                reason: req.reason.trim().to_string(),
            });
        }
        for line in &accepted {
            self.changes.push(PlanChange {
                revision,
                seq: now_seq,
                kind: "completion_accepted".into(),
                detail: line.clone(),
                reason: String::new(),
            });
        }
        for line in &rejected {
            self.changes.push(PlanChange {
                revision,
                seq: now_seq,
                kind: "completion_rejected".into(),
                detail: line.clone(),
                reason: String::new(),
            });
        }
        if self.changes.len() > MAX_CHANGES {
            let drop = self.changes.len() - MAX_CHANGES;
            self.changes.drain(0..drop);
        }

        Ok(ApplyReport {
            revision,
            progress: self.progress(),
            rejected,
            structural: delta.describe(),
            render: self.render(),
        })
    }

    /// Which observed action, if any, justifies completing this step.
    ///
    /// Three tiers, in order:
    /// 1. an action whose target the step NAMES (a path or a command word
    ///    appears in the step's text) — the strongest match;
    /// 2. a step that talks about verifying/running needs an exit-0 command;
    /// 3. any other step needs something real to have happened: a file changed
    ///    or a command exited 0. A read is not a change.
    pub(super) fn find_evidence(&self, item: &PlanItem) -> Option<Action> {
        let floor = item.watermark;
        let window: Vec<&Action> = self
            .actions
            .iter()
            .filter(|a| a.seq > floor && a.ok && a.kind != ActionKind::CommandFailed)
            .collect();
        if window.is_empty() {
            return None;
        }
        let want = Want::of(&item.content);
        let accept = |a: &Action| -> bool {
            match want {
                Want::Command => a.kind == ActionKind::CommandOk,
                Want::Read => matches!(a.kind, ActionKind::ReadBack | ActionKind::CommandOk),
                Want::Change => matches!(a.kind, ActionKind::FileChanged | ActionKind::CommandOk),
            }
        };
        // v3.0.6 (P1): naming the target is not enough — the action must also be
        // the KIND of action the step promises.
        //
        // Tier 1 used to accept any action that named the file, so ONE read_file
        // of src/lib.rs backed "Edit src/lib.rs": the step was ticked, the
        // progress rate went up, and nothing had been changed. Reading a file is
        // the one thing that proves no edit happened.
        if let Some(hit) = window
            .iter()
            .find(|a| target_named_in(&item.content, &a.target) && accept(a))
        {
            return Some((*hit).clone());
        }
        window.iter().find(|a| accept(a)).map(|a| (*a).clone())
    }

    /// What DID happen in the step's window, for the rejection message.
    ///
    /// v3.0.6 (P1): a PRUNED window is not an empty one. The action log is a
    /// bounded ring, so the one success that would have backed a step can be
    /// gone while the text still said "nothing ran or changed after it started"
    /// — a claim the model then acts on by re-doing work it already did.
    ///
    /// v3.0.6 (P2): the list is capped. It rides in a tool result the model
    /// reads, and listing every action is how one refusal reached 2 088
    /// characters; the LAST few name the work just as well.
    pub(super) fn window_summary(&self, item: &PlanItem) -> String {
        const SHOWN: usize = 6;
        let seen: Vec<String> = self
            .actions
            .iter()
            .filter(|a| a.seq > item.watermark)
            .map(|a| a.describes())
            .collect();
        let total = seen.len();
        let mut out = if seen.is_empty() {
            "; nothing ran or changed after it started".to_string()
        } else {
            let lead = total.saturating_sub(SHOWN);
            let tail = seen[lead..].join(", ");
            if lead > 0 {
                format!("; since it started the turn produced {total} action(s), the last {SHOWN}: {tail}")
            } else {
                format!("; since it started the turn only produced: {tail}")
            }
        };
        if item.watermark < self.pruned_through {
            out.push_str(&format!(
                "; the action log has already been pruned through seq {} (this step started at {}), \
                 so any earlier action that would have backed it is gone — do the step's action \
                 again, then claim it",
                self.pruned_through, item.watermark
            ));
        }
        out
    }
}

/// The actions one finished call contributes, in the order they happened.
pub(super) fn derive_actions(
    tool: &str,
    args: &serde_json::Value,
    ok: bool,
    result: &str,
    changes: &[crate::journal::FileChange],
) -> Vec<(ActionKind, String, String)> {
    let mut out = Vec::new();
    for change in changes {
        out.push((
            ActionKind::FileChanged,
            change.path.to_string_lossy().to_string(),
            change.kind.clone(),
        ));
    }
    if is_command_tool(tool) {
        if let Some(cmd) = command_of(tool, args) {
            let exit = exit_code_of(result).unwrap_or(if ok { 0 } else { -1 });
            let good = ok && exit == 0;
            out.push((
                if good {
                    ActionKind::CommandOk
                } else {
                    ActionKind::CommandFailed
                },
                cmd,
                format!("exit_code={exit}"),
            ));
        }
    }
    if ok && tool == "read_file" {
        if let Some(path) = args.get("path").and_then(|v| v.as_str()) {
            out.push((ActionKind::ReadBack, path.to_string(), "read".to_string()));
        }
    }
    out
}

pub(super) fn is_command_tool(tool: &str) -> bool {
    matches!(
        tool,
        "run_shell" | "exec" | "python_exec" | "cargo_exec" | "smart_test"
    )
}

pub(super) fn command_of(tool: &str, args: &serde_json::Value) -> Option<String> {
    let raw = match tool {
        "python_exec" => args.get("code").and_then(|v| v.as_str())?.to_string(),
        "cargo_exec" => {
            let c = args.get("command").and_then(|v| v.as_str())?;
            if c.trim_start().starts_with("cargo") {
                c.to_string()
            } else {
                format!("cargo {}", c.trim())
            }
        }
        "smart_test" => args
            .get("command")
            .or_else(|| args.get("cmd"))
            .or_else(|| args.get("target"))
            .and_then(|v| v.as_str())?
            .to_string(),
        _ => args.get("command").and_then(|v| v.as_str())?.to_string(),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(clip(trimmed, 200))
    }
}

pub(super) fn exit_code_of(result: &str) -> Option<i32> {
    let marker = "exit_code=";
    let start = result.find(marker)? + marker.len();
    let digits: String = result[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if digits.is_empty() || digits == "-" {
        return None;
    }
    digits.parse::<i32>().ok()
}
