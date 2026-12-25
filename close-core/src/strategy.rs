//! Failure-driven strategy switching — the turn's dead-end ledger.
//!
//! The loop used to answer a third consecutive tool failure with a reminder and
//! then do nothing else: the counter reset to zero and the model was free to
//! send the exact same call again. That is the "hit the same wall, keep walking
//! into it" shape this module removes. The state machine here is deliberately
//! tiny and deterministic — no model call, no clock — so a test can drive it and
//! the turn can render it into the transcript.
//!
//! ## What the literature pins, and where
//!
//! * Failure must change the next attempt, not just be observed.
//!   Reflexion (Shinn et al., arXiv:2303.11366v4) §3, subsection
//!   "Self-reflection": after a failed trajectory the agent produces verbal
//!   feedback that is "stored in the agent's memory (mem)" to condition later
//!   trials. §4.1 states the operational trigger used there: when the agent
//!   repeats cycles "more than 3 cycles" or takes more than 30 actions, "we
//!   self-reflect" and then "start a new trial" with the memory kept. This
//!   module's FAILURE_THRESHOLD = 3 is that "more than 3 cycles" boundary and
//!   its memory is DeadEnd — the record the next attempt reads.
//! * Failed trajectories are the negative half of the signal, so they must be
//!   KEPT and not re-run. ETO (Song et al., ACL 2024, arXiv:2403.02502) §3.2
//!   "Learning From Exploration Failures": "it is important for the model to
//!   also explore failure trajectories"; the method gathers "failed
//!   trajectories" and pairs them with successes as contrastive material. The
//!   operational reading is ours: an approach that already failed stays on the
//!   excluded list, and retrying it unchanged is refused instead of being
//!   silently repeated.
//! * Repetition is a measured failure mode, not a hunch.
//!   MAST (Cemri et al., arXiv:2503.13657) §5.1 counts "step repetitions
//!   (FM-1.3, 15.7%)" among the dominant failure modes, alongside "context loss
//!   (FM-1.4, 2.80%)" — the second number is why the ledger is rendered into the
//!   compaction checkpoint instead of living only in a local variable.
//! * Give up after a bounded number of trials. Reflexion §4.1 also records
//!   the opposite guard: "after only four trials, we terminate the runs as the
//!   agent does not show signs of improvement". MAX_STRATEGY_SWITCHES = 4 is
//!   that bound: switching is not allowed to become the new infinite loop.
//!
//! ## The two axes
//!
//! 1. Per operation (OpKey = tool + canonical arguments): three failures
//!    with no successful workspace change in between mark the operation dead for
//!    the current epoch. Dead means the call is REFUSED before it runs.
//! 2. Per turn (StrategyLedger::switches): every abandoned operation is one
//!    strategy switch. At MAX_STRATEGY_SWITCHES the ledger concludes: the loop
//!    stops executing tools, asks for a closing failure report, and settles the
//!    turn as blocked with the excluded directions named.
//!
//! A successful MUTATING call bumps the epoch, which retires the dead flags:
//! after the workspace actually changed, re-running the same command is a new
//! attempt, not a repeat (this is the ordinary fix → re-run loop). The dead ends
//! stay in the excluded list as history, so the instruction can say what was
//! already tried.

use serde_json::Value;

/// Consecutive failures of one operation, with no successful workspace change
/// between them, that mark it dead.
///
/// Reflexion §4.1 self-reflects past "more than 3 cycles"; this is the same
/// boundary expressed as a count of failed attempts.
pub const FAILURE_THRESHOLD: usize = 3;

/// Strategy switches one turn may spend before it must conclude.
///
/// Reflexion §4.1 terminates a run "after only four trials" with no improvement.
pub const MAX_STRATEGY_SWITCHES: usize = 4;

/// Refused calls allowed after the conclusion before the loop closes the turn.
///
/// Two, not one: the model gets one round to write its failure report and one
/// more if it tries a tool instead. Anything larger turns the refusal into a new
/// spin.
pub const MAX_REFUSALS_AFTER_CONCLUSION: usize = 2;

/// How many excluded approaches the ledger keeps. Bounded because the list is
/// rendered into the checkpoint, which replaces history it stands for.
pub const MAX_EXCLUDED: usize = 8;

/// How many partially-failed operations the checkpoint carries.
///
/// Bounded like [MAX_EXCLUDED]: these lines ride in the same Blockers section,
/// which has to fit the slot the folded history used to occupy.
pub const MAX_OPS: usize = 12;

/// How long one display string may be. The checkpoint slot is shared with the
/// narrative sections, so an argument dump must not eat it.
const DISPLAY_CHARS: usize = 120;
const ERROR_CHARS: usize = 180;

/// One concrete operation: the tool plus its arguments in canonical form.
///
/// Exact equality on the canonical form is what makes "the same call" mean the
/// same thing to the gate and to a reader. A changed argument is a different
/// operation — which is exactly how "switch the search term" stays allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpKey {
    pub tool: String,
    /// Canonical arguments, clipped for reading and logging.
    pub canonical: String,
    pub display: String,
    /// Identity of this operation: a digest over the FULL canonical arguments.
    ///
    /// v3.0.6 (P1): identity used to be this canonical string CLIPPED to 600
    /// characters, so two write_file calls whose arguments differed only after
    /// the 600th character were the same operation — the second target inherited
    /// the first one's failures and the gate refused it as a recorded dead end.
    pub digest: String,
}

impl OpKey {
    pub fn of(tool: &str, args: &Value) -> Self {
        let canonical = canonical_json(args);
        let display = format!("{}({})", tool, primary_detail(tool, args));
        Self {
            tool: tool.to_string(),
            canonical,
            display: clip(&display, DISPLAY_CHARS),
            digest: op_digest(tool, args),
        }
    }
}

/// A failed operation, kept so no later attempt re-uses it blindly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadEnd {
    pub display: String,
    /// Failures counted against this operation in the epoch it died in.
    pub tries: usize,
    /// First meaningful line of the last error.
    pub reason: String,
    /// Ledger epoch at which it was abandoned. A later epoch means the
    /// workspace changed afterwards; the entry is history, not a live block.
    pub epoch: usize,
    /// Digest of the operation's full arguments (see [OpKey::digest]). Empty for
    /// an entry restored from a checkpoint written before 3.0.6, where the gate
    /// has nothing but the display to go on.
    pub op: String,
}

impl DeadEnd {
    /// One line for the model and for the checkpoint: X1: ...
    ///
    /// The operation digest rides at the END as [k:<hex>] — see split_op_key for
    /// why it is a suffix and not a field in the middle of the line.
    pub fn render(&self, index: usize) -> String {
        let base = format!(
            "X{}: {} — failed {}x (epoch {}): {}",
            index + 1,
            self.display,
            self.tries,
            self.epoch,
            self.reason
        );
        if self.op.is_empty() {
            base
        } else {
            format!("{base} [k:{}]", self.op)
        }
    }
}

/// What the gate says about a call before it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// Nothing known against this call.
    Run,
    /// Refused: the ledger has this operation as a live dead end (or the turn is
    /// already concluded). The string is the tool-result text.
    Refuse { message: String, concluded: bool },
}

/// What one finished call did to the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Counted, nothing else to say.
    Quiet,
    /// This call pushed its operation over the threshold. The string is the
    /// concrete "change approach" order to hand the model.
    Switch { instruction: String },
    /// The switch budget is spent. The string is final and names what was
    /// excluded; the loop must stop executing tools.
    Exhausted { conclusion: String },
}

/// The turn's strategy state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StrategyLedger {
    ops: Vec<OpState>,
    /// Permanent record of abandoned approaches, oldest first.
    excluded: Vec<DeadEnd>,
    /// Bumped by every successful mutating call. Dead flags only block inside
    /// the epoch they were set.
    epoch: usize,
    /// How many times the ledger demanded a different approach.
    switches: usize,
    /// Set at both switch-budget exhaustion and refusal-budget exhaustion.
    concluded: bool,
    /// Which budget closed the ledger: "switches" | "refusals".
    concluded_by: Option<&'static str>,
    /// Consecutive refusals of the SAME dead end since the last progress or
    /// other call. A model that keeps re-sending one refused call is spinning
    /// just as surely as one that keeps failing, so this is a second,
    /// independent bound; two DIFFERENT dead ends refused once each are a
    /// strategy change in progress, not a spin (v3.0.6 P1 / v306-strategy).
    refusals_since_progress: usize,
    /// Identity (OpKey digest) of the operation refused last, so only a
    /// re-send of the same road counts toward the refusal budget.
    last_refused: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpState {
    tool: String,
    /// Digest of the full arguments — see [OpKey::digest].
    digest: String,
    display: String,
    /// Failures since the last successful workspace change.
    consecutive: usize,
    /// Total failures across epochs.
    total: usize,
    last_error: String,
    /// Epoch this operation was declared dead in, if still live-blocked.
    dead_epoch: Option<usize>,
}

impl StrategyLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuild the ledger from a transcript that may already carry checkpoints.
    ///
    /// This is the cross-compaction read path (MAST §5.1 "context loss",
    /// FM-1.4): the checkpoint is a message like any other, so a turn resumed
    /// after a fold parses its X lines back instead of starting from zero.
    pub fn restore(messages: &[crate::provider::ChatMessage]) -> Self {
        let mut out = Self::default();
        for message in messages {
            // v3.0.6 M3: the MARKER decides, not the role — the checkpoint is
            // surfaced to the provider as a User note, so a role filter here
            // would silently skip exactly the messages it exists to read.
            if !message.content.starts_with(crate::agent::COMPACT_MARKER) {
                continue;
            }
            out.absorb_checkpoint(&message.content);
        }
        out
    }

    /// Read X1: lines out of the Blockers section of a checkpoint.
    ///
    /// The line format is the one DeadEnd::render writes:
    ///   X1: <display> — failed <n>x (epoch <e>): <reason>
    /// Display is recovered on its own so the gate can match a live call against
    /// it; the epoch is recovered so a dead end that a later workspace change
    /// already superseded does not block again after a fold.
    fn absorb_checkpoint(&mut self, checkpoint: &str) {
        let mut in_blockers = false;
        let mut excluded: Vec<DeadEnd> = Vec::new();
        let mut ops: Vec<OpState> = Vec::new();
        let mut marker_epoch: Option<usize> = None;
        let mut marker_switches: Option<usize> = None;
        let mut marker_concluded = false;
        let mut marker_refusals = 0usize;
        for line in checkpoint.lines() {
            let trimmed = line.trim();
            if let Some(label) = trimmed.strip_prefix("## ") {
                in_blockers = label.trim() == crate::agent::CHECKPOINT_SECTIONS[4];
                continue;
            }
            if !in_blockers {
                continue;
            }
            // The marker: the ledger's own epoch, its budgets, and the counters
            // that used to be forgotten by every fold.
            if let Some(rest) = trimmed.strip_prefix("E: strategy epoch ") {
                let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                marker_epoch = digits.parse::<usize>().ok();
                let tail = &rest[digits.len().min(rest.len())..];
                marker_switches = number_after(tail, "switches ");
                marker_concluded = tail.contains("concluded 1");
                marker_refusals = number_after(tail, "refusals ").unwrap_or(0);
                continue;
            }
            // A live operation and its consecutive-failure count.
            if let Some(body) = trimmed.strip_prefix('N') {
                let Some(rest) = body.split_once(':').map(|(_, r)| r.trim()) else {
                    continue;
                };
                let (rest, op) = split_op_key(rest);
                // P2-40: split at the separator that introduces the fixed
                // "N consecutive (epoch E):" tail, not at the first " — " in
                // the line. The display text is a command/code and can itself
                // contain " — " (an em dash in a shell argument, a title...);
                // splitting on the first one truncated the display and made the
                // consecutive count unparseable, so it silently came back as 1.
                let (display, tail) = split_op_display_tail(rest);
                if display.is_empty() || ops.iter().any(|o| o.display == display) {
                    continue;
                }
                let consecutive = tail
                    .map(|t| {
                        t.chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect::<String>()
                    })
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(1);
                let epoch = tail
                    .and_then(|t| t.split("(epoch ").nth(1))
                    .map(|t| t.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0);
                let last_error = tail
                    .and_then(|t| t.split("): ").nth(1))
                    .map(|r| clip(r, ERROR_CHARS))
                    .unwrap_or_default();
                ops.push(OpState {
                    tool: String::new(),
                    digest: op,
                    display: clip(display, DISPLAY_CHARS),
                    consecutive,
                    total: consecutive,
                    last_error,
                    dead_epoch: None,
                });
                if ops.len() >= MAX_OPS {
                    break;
                }
                continue;
            }
            let Some(body) = trimmed.strip_prefix('X') else {
                continue;
            };
            let Some(rest) = body.split_once(':').map(|(_, r)| r.trim()) else {
                continue;
            };
            let (rest, op) = split_op_key(rest);
            if rest.is_empty() {
                continue;
            }
            let (display, tail) = match rest.split_once(" — failed ") {
                Some((d, t)) => (d.trim(), Some(t)),
                None => (rest, None),
            };
            if display.is_empty()
                || excluded
                    .iter()
                    .any(|d| if op.is_empty() { d.display == display } else { d.op == op })
            {
                continue;
            }
            let tries = tail
                .map(|t| {
                    t.chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                })
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(FAILURE_THRESHOLD);
            let epoch = tail
                .and_then(|t| t.split("(epoch ").nth(1))
                .map(|t| {
                    t.chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect::<String>()
                })
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            let reason = tail
                .and_then(|t| t.split("): ").nth(1))
                .map(|r| clip(r, ERROR_CHARS))
                .unwrap_or_default();
            excluded.push(DeadEnd {
                display: clip(display, DISPLAY_CHARS),
                tries,
                reason,
                epoch,
                op,
            });
            if excluded.len() >= MAX_EXCLUDED {
                break;
            }
        }
        // The marker is authoritative. A checkpoint written before the marker
        // existed falls back to the highest entry epoch, which is the best
        // available guess and keeps old transcripts readable.
        self.epoch = marker_epoch.unwrap_or_else(|| {
            excluded.iter().map(|d| d.epoch).max().unwrap_or(0)
        });
        // The budgets come back with the state. Without this a fold handed the
        // turn a fresh four-switch allowance and un-concluded a concluded one;
        // for a pre-3.0.6 checkpoint the excluded list is the best reconstruction
        // there is (one switch per abandoned road).
        self.switches = marker_switches.unwrap_or(excluded.len());
        self.concluded = marker_concluded || self.switches >= MAX_STRATEGY_SWITCHES;
        self.concluded_by = if self.concluded {
            Some(if marker_concluded && marker_switches.is_none() {
                "refusals"
            } else if self.switches >= MAX_STRATEGY_SWITCHES {
                "switches"
            } else {
                "refusals"
            })
        } else {
            None
        };
        self.refusals_since_progress = marker_refusals;
        self.last_refused = None;
        self.excluded = excluded;
        self.ops = ops;
    }

    /// True when this excluded entry belongs to the current epoch, i.e. the
    /// workspace has not changed since it was abandoned.
    fn is_live(&self, dead: &DeadEnd) -> bool {
        dead.epoch == self.epoch
    }

    /// Decide whether this call may run.
    ///
    /// Takes &mut self because a refusal is itself state: after the conclusion a
    /// model that keeps asking for tools must hit a bound, not a wall of
    /// identical refusals until max_steps.
    pub fn gate(&mut self, tool: &str, args: &Value) -> Gate {
        if self.concluded {
            self.refusals_since_progress += 1;
            let message = format!(
                "[strategy] the turn already concluded that these approaches do not work; \
                 no further tool call will run. Write the failure report now: what remains \
                 undone, and which directions are excluded. Excluded: {}",
                self.excluded_summary()
            );
            let exhausted = self.refusals_since_progress >= MAX_REFUSALS_AFTER_CONCLUSION;
            return Gate::Refuse {
                message: clip(&message, 900),
                concluded: exhausted,
            };
        }
        let key = OpKey::of(tool, args);
        // Two sources of truth, on purpose: an operation dead in THIS turn is
        // matched by its canonical key, while one read back from a checkpoint
        // only has its rendered line. Display is deterministic from
        // (tool, primary argument), so it is a stable identity for the second
        // case — and conflating two calls a reader cannot tell apart is the
        // behaviour we want anyway.
        let live = self
            .ops
            .iter()
            .find(|o| o.digest == key.digest)
            .filter(|o| o.dead_epoch == Some(self.epoch))
            .map(|o| (o.display.clone(), o.consecutive))
            .or_else(|| {
                self.excluded
                    .iter()
                    .filter(|d| self.is_live(d))
                    // v3.0.6 (P1): the digest decides when the entry carries one.
                    //
                    // The display fallback stays for entries restored from a
                    // checkpoint written before 3.0.6, where it is the only
                    // identity there is — and it is also why a second page of
                    // the same file, never run, was refused as a dead end the
                    // first page had earned.
                    .find(|d| {
                        if d.op.is_empty() {
                            d.display == key.display
                        } else {
                            d.op == key.digest
                        }
                    })
                    .map(|d| (d.display.clone(), d.tries))
            });
        if let Some((display, tries)) = live {
            // v3.0.6 (P1) + v306-strategy: the refusal budget is the "model
            // keeps re-sending a refused call" bound, not a count of unrelated
            // dead ends. P1 removed the increment entirely to stop two
            // different dead ends closing the turn — but then a model that
            // repeated the SAME refused call span to max_steps (v306_strategy:
            // "Agent exhausted 12 steps"). Count consecutive refusals of the
            // SAME operation: a, a closes the turn; a, b, a, b does not.
            let key_id = key.digest.clone();
            if self.last_refused.as_deref() == Some(key_id.as_str()) {
                self.refusals_since_progress += 1;
            } else {
                self.refusals_since_progress = 1;
                self.last_refused = Some(key_id);
            }
            let concluded =
                self.refusals_since_progress >= MAX_REFUSALS_AFTER_CONCLUSION && !self.concluded;
            if concluded {
                self.concluded = true;
                self.concluded_by = Some("refusals");
            }
            let message = format!(
                "[strategy] refused: {display} already failed {tries} times and the \
                 workspace has not changed successfully since. Do not send this call \
                 again — it is a recorded dead end. Change approach: {advice} \
                 Excluded so far: {excluded}",
                display = display,
                tries = tries,
                advice = advice_for(tool),
                excluded = self.excluded_summary()
            );
            return Gate::Refuse {
                message: clip(&message, 900),
                concluded,
            };
        }
        Gate::Run
    }

    /// Record one finished call.
    ///
    /// progressed is true when the call succeeded AND changed the workspace.
    /// That is the only event that retires dead flags: a fix is a new attempt, a
    /// read is not.
    pub fn observe(
        &mut self,
        tool: &str,
        args: &Value,
        ok: bool,
        output: &str,
        progressed: bool,
    ) -> Verdict {
        let key = OpKey::of(tool, args);
        // A call that actually ran breaks a streak of refused re-sends: the
        // model is trying something, not spinning on the closed road.
        self.last_refused = None;
        // v3.0.6 (P1): a concluded ledger must not keep metering. Without this a
        // call that failed AFTER the conclusion still spent the switch budget and
        // could return Switch, i.e. tell a closed turn to "change approach" — the
        // loop's only signal to stop is Exhausted.
        if self.concluded {
            return Verdict::Exhausted {
                conclusion: self.render_conclusion(),
            };
        }
        if ok {
            if let Some(op) = self.ops.iter_mut().find(|o| o.digest == key.digest) {
                op.consecutive = 0;
                op.dead_epoch = None;
            }
            if progressed {
                self.epoch += 1;
                self.refusals_since_progress = 0;
                for op in &mut self.ops {
                    // The dead FLAG retires with the epoch; the record stays.
                    op.dead_epoch = None;
                    op.consecutive = 0;
                }
            }
            return Verdict::Quiet;
        }

        let error = failure_line(output);
        let entry = match self.ops.iter_mut().find(|o| o.digest == key.digest) {
            Some(op) => op,
            None => {
                self.ops.push(OpState {
                    tool: tool.to_string(),
                    digest: key.digest.clone(),
                    display: key.display.clone(),
                    consecutive: 0,
                    total: 0,
                    last_error: String::new(),
                    dead_epoch: None,
                });
                self.ops.last_mut().expect("just pushed")
            }
        };
        entry.consecutive += 1;
        entry.total += 1;
        entry.last_error = error.clone();
        if entry.consecutive < FAILURE_THRESHOLD || entry.dead_epoch == Some(self.epoch) {
            return Verdict::Quiet;
        }

        // The operation is dead for this epoch. Record it once, then either ask
        // for a different approach or conclude.
        entry.dead_epoch = Some(self.epoch);
        self.switches += 1;
        let dead = DeadEnd {
            display: entry.display.clone(),
            tries: entry.consecutive,
            reason: clip(&error, ERROR_CHARS),
            epoch: self.epoch,
            op: key.digest.clone(),
        };
        let op_display = dead.display.clone();
        let dead_op = dead.op.clone();
        let failures = dead.tries;
        let dead_for_switch = dead.clone();
        let epoch_now = self.epoch;
        match self
            .excluded
            .iter_mut()
            .find(|d| if dead_op.is_empty() { d.display == op_display } else { d.op == dead_op })
        {
            Some(existing) => *existing = dead,
            None => {
                self.excluded.push(dead);
                // v3.0.6 (P1): evict a RETIRED entry first. Draining from the
                // front threw the oldest entry away whatever its epoch, so a dead
                // end that still blocks THIS epoch could be forgotten and then
                // simply retried, while retired ones stayed for ever.
                while self.excluded.len() > MAX_EXCLUDED {
                    let victim = self
                        .excluded
                        .iter()
                        .position(|d| d.epoch != epoch_now)
                        .unwrap_or(0);
                    self.excluded.remove(victim);
                }
            }
        }
        tracing::warn!(
            tool = %tool,
            operation = %op_display,
            failures = failures,
            switches = self.switches,
            epoch = self.epoch,
            "strategy switch: operation marked dead for this epoch"
        );
        if self.switches >= MAX_STRATEGY_SWITCHES {
            self.concluded = true;
            self.concluded_by = Some("switches");
            return Verdict::Exhausted {
                conclusion: self.render_conclusion(),
            };
        }
        Verdict::Switch {
            instruction: self.render_switch(tool, &dead_for_switch),
        }
    }

    /// True once the ledger has decided the turn cannot make progress by more
    /// attempts. The loop stops executing tools and settles the turn.
    pub fn is_concluded(&self) -> bool {
        self.concluded
    }

    /// Number of strategy switches so far (one per abandoned operation).
    pub fn switches(&self) -> usize {
        self.switches
    }

    /// The excluded approaches, oldest first.
    pub fn excluded(&self) -> &[DeadEnd] {
        &self.excluded
    }

    /// op — failed 3x: error; op2 — ..., for one-line use in logs and prompts.
    pub fn excluded_summary(&self) -> String {
        if self.excluded.is_empty() {
            return "(none yet)".to_string();
        }
        self.excluded
            .iter()
            .map(|d| {
                if d.reason.is_empty() {
                    d.display.clone()
                } else {
                    format!("{} [{}]", d.display, d.reason)
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// The checkpoint lines that must survive a compaction round.
    ///
    /// Rendered into the Blockers section (index 4 of crate::agent::CHECKPOINT_SECTIONS):
    /// first a marker with the ledger's CURRENT epoch, then one X line per
    /// abandoned approach. The marker is what stops a later restore from
    /// resurrecting a dead end that a successful workspace change already
    /// retired: without it, the highest epoch seen in the X lines would be the
    /// epoch the dead end died in, not the one the ledger is in.
    pub fn checkpoint_lines(&self) -> Vec<String> {
        // v3.0.6 (P1): the marker carries the BUDGETS, and every live
        // operation's consecutive-failure count rides along.
        //
        // A fold used to reset all of it: the four-switch allowance, the
        // conclusion, and every partial failure count. So "three failures in a
        // row" was unreachable on any transcript that folded — exactly the long
        // turn it exists for — and a concluded turn could start over.
        let mut out = vec![format!(
            "E: strategy epoch {} switches {} concluded {} refusals {}",
            self.epoch,
            self.switches,
            if self.concluded { 1 } else { 0 },
            self.refusals_since_progress
        )];
        let mut n = 0usize;
        for op in &self.ops {
            if n >= MAX_OPS {
                break;
            }
            if op.consecutive == 0 || op.dead_epoch == Some(self.epoch) {
                continue;
            }
            n += 1;
            let base = format!(
                "N{}: {} — {} consecutive (epoch {}): {}",
                n,
                op.display,
                op.consecutive,
                self.epoch,
                if op.last_error.is_empty() {
                    "(no error text)"
                } else {
                    op.last_error.as_str()
                }
            );
            out.push(if op.digest.is_empty() {
                base
            } else {
                format!("{base} [k:{}]", op.digest)
            });
        }
        out.extend(self.excluded.iter().enumerate().map(|(i, d)| d.render(i)));
        out
    }

    /// The concrete order handed to the model after a switch.
    ///
    /// P1-26: it must describe the dead end that was JUST marked dead. The old
    /// code read `excluded.last()`, but observe() updates a previously seen
    /// operation in place (at its old index), so after A -> B -> A the last
    /// entry was still B and the model was told the wrong road had closed.
    fn render_switch(&self, tool: &str, just_closed: &DeadEnd) -> String {
        format!(
            "[strategy] {display} failed {n} times with no successful workspace change in \
             between. That road is now closed: this exact call will be refused if you send it \
             again. Change approach — do not rephrase the same call. Concrete options: {advice} \
             Excluded so far: {excluded}",
            display = just_closed.display,
            n = just_closed.tries,
            advice = advice_for(tool),
            excluded = self.excluded_summary()
        )
    }

    /// The final, user-visible failure report.
    fn render_conclusion(&self) -> String {
        let mut out = String::new();
        if self.concluded_by == Some("refusals") {
            out.push_str("[Close] Stopped: the model kept sending the same call after the approach was judged failed; continuing would only spin.\nExcluded directions:\n");
        } else {
            out.push_str("[Close] Strategy exhausted: this turn switched approaches ");
            out.push_str(&self.switches.to_string());
            out.push_str(
                " time(s) after repeated failures without success. To avoid an endless retry loop, tool execution has stopped.\nExcluded directions:\n",
            );
        }
        for (i, d) in self.excluded.iter().enumerate() {
            out.push_str(&format!("  {}. {}\n", i + 1, d.display));
        }
        out.push_str(
            "Conclusion: every direction above was tried and failed; this needs new information, different tool permissions, or your decision to take another path.",
        );
        out
    }

    /// The public form of render_conclusion, used when the loop stops.
    pub fn conclusion(&self) -> String {
        self.render_conclusion()
    }
}

/// Why the operation cannot be retried unchanged, and what to do instead.
///
/// Deliberately names tools: "change strategy" alone is the sentence that made
/// the old reminder useless.
pub fn advice_for(tool: &str) -> &'static str {
    match tool {
        "run_shell" | "cargo_exec" | "python_exec" => {
            "read the failing assertion or compiler error (read_file/grep_files), fix the \
             code, and narrow the run (single test / single module) instead of re-running the \
             same command."
        }
        "read_file" => {
            "the path is probably wrong: use glob_files to find the real one, or list the \
             parent directory, then read that."
        }
        "grep_files" | "glob_files" => {
            "broaden or shorten the pattern, drop filters, or search the parent directory; \
             if the symbol is unknown, list files first."
        }
        "web_search" => {
            "use different terms (not a reworded same query), or fetch_page a known URL \
             directly; if the page is unreachable, say so instead of searching again."
        }
        "fetch_page" | "browser" => {
            "the source may be unreachable: try another URL from the search results, or \
             proceed from local files and state the missing source."
        }
        "write_file" | "edit_file" | "apply_patch" | "delete_file" => {
            "re-read the file to see its current content, then write a smaller diff; or \
             split the change into separate edits."
        }
        _ => {
            "substitute a different tool, split the sub-goal into smaller steps, or gather \
             the missing information first (read/search) instead of repeating this call."
        }
    }
}

/// First meaningful line of a tool failure, clipped.
fn failure_line(output: &str) -> String {
    let line = output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("(no error text)");
    clip(line, ERROR_CHARS)
}

/// The argument a human would name when describing the call.
fn primary_detail(tool: &str, args: &Value) -> String {
    let s = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(collapse)
            .unwrap_or_default()
    };
    let detail = match tool {
        "run_shell" | "cargo_exec" => s("command"),
        "python_exec" => s("code"),
        "read_file" | "write_file" | "edit_file" | "delete_file" | "apply_patch" => {
            let path = s("path");
            if tool == "edit_file" {
                let old = s("old_string");
                if old.is_empty() {
                    path
                } else {
                    format!("{} :: {}", path, clip(&old, 40))
                }
            } else {
                path
            }
        }
        "grep_files" | "glob_files" => {
            let p = s("pattern");
            let path = s("path");
            if path.is_empty() {
                p
            } else {
                format!("{} in {}", p, path)
            }
        }
        "web_search" => s("query"),
        "fetch_page" | "browser" => s("url"),
        _ => generic_detail(args),
    };
    if detail.trim().is_empty() {
        clip(&canonical_json(args), DISPLAY_CHARS)
    } else {
        clip(&detail, DISPLAY_CHARS)
    }
}

/// For a tool this module does not know: the arguments as key=value pairs, sorted
/// by key. Readable in a checkpoint line, and stable for the same call.
fn generic_detail(args: &Value) -> String {
    let Value::Object(map) = args else {
        return String::new();
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    keys.iter()
        .map(|k| match &map[*k] {
            Value::String(s) => format!("{}={}", k, collapse(s)),
            other => format!("{}={}", k, other),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Key-sorted, whitespace-collapsed JSON: two spellings of the same arguments
/// must produce the same operation.
fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    clip(&out, 600)
}

/// FNV-1a over the tool name and the FULL canonical arguments.
///
/// Identity must not depend on how much of the arguments a line can DISPLAY: two
/// calls that differ only in their tail (a write_file body, a long command) are
/// different operations, and treating them as one is what let a never-run page be
/// refused as a dead end the other page had earned.
fn op_digest(tool: &str, args: &Value) -> String {
    let mut full = String::new();
    write_canonical(args, &mut full);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tool.bytes().chain([0x1f]).chain(full.bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Split a rendered N/X line into its body and the [k:hex] digest suffix.
///
/// The digest is a SUFFIX so that everything that reads these lines keeps
/// working: the epoch is still the digits after "(epoch ", the failure count is
/// still the digits after "failed ", and the reason is still what follows "): ".
fn split_op_key(line: &str) -> (&str, String) {
    let trimmed = line.trim_end();
    if let Some(open) = trimmed.rfind("[k:") {
        let tail = &trimmed[open + 3..];
        if let Some(close) = tail.find(']') {
            let hex = &tail[..close];
            if !hex.is_empty() && hex.len() <= 32 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return (trimmed[..open].trim_end(), hex.to_string());
            }
        }
    }
    (trimmed, String::new())
}

/// Split an N line body into (display, tail) at the " — " that starts the
/// fixed "<n> consecutive (epoch <e>): <error>" suffix. Display may itself
/// contain " — "; a candidate separator only counts when the text after it
/// begins with digits and reaches " consecutive (epoch " shortly after.
fn split_op_display_tail(rest: &str) -> (&str, Option<&str>) {
    let sep = " — ";
    let mut from = 0usize;
    while let Some(rel) = rest[from..].find(sep) {
        let pos = from + rel;
        let after = &rest[pos + sep.len()..];
        let digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 {
            let tail_after_digits = &after[digits..];
            if tail_after_digits.starts_with(" consecutive (epoch ") {
                return (rest[..pos].trim(), Some(after));
            }
        }
        from = pos + sep.len();
    }
    (rest, None)
}

/// The number that follows a key in the marker line ("switches 3" -> 3).
fn number_after(hay: &str, key: &str) -> Option<usize> {
    let rest = hay.split(key).nth(1)?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<usize>().ok()
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_canonical(&map[*key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::String(s) => out.push_str(&serde_json::to_string(&collapse(s)).unwrap_or_default()),
        other => out.push_str(&other.to_string()),
    }
}

/// Collapse runs of whitespace so a re-indented command is still the same one.
fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        return t.to_string();
    }
    let mut out: String = t.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fail(ledger: &mut StrategyLedger, args: &Value) -> Verdict {
        ledger.observe(
            "run_shell",
            args,
            false,
            "error: cannot find crate foo",
            false,
        )
    }

    #[test]
    fn third_identical_failure_closes_the_road() {
        let mut ledger = StrategyLedger::new();
        let args = json!({"command": "cargo test --test foo"});
        assert_eq!(fail(&mut ledger, &args), Verdict::Quiet);
        assert_eq!(fail(&mut ledger, &args), Verdict::Quiet);
        match fail(&mut ledger, &args) {
            Verdict::Switch { instruction } => {
                assert!(instruction.contains("closed"), "{}", instruction);
                assert!(
                    instruction.contains("read the failing assertion"),
                    "{}",
                    instruction
                );
            }
            other => panic!("expected a switch, got {:?}", other),
        }
        match ledger.gate("run_shell", &args) {
            Gate::Refuse { message, concluded } => {
                assert!(!concluded);
                assert!(message.contains("dead end"), "{}", message);
                assert!(message.contains("cargo test --test foo"), "{}", message);
            }
            Gate::Run => panic!("a dead operation must not run again"),
        }
    }

    #[test]
    fn a_real_change_makes_retrying_legitimate_again() {
        let mut ledger = StrategyLedger::new();
        let args = json!({"command": "cargo test --test foo"});
        for _ in 0..3 {
            fail(&mut ledger, &args);
        }
        assert!(matches!(
            ledger.gate("run_shell", &args),
            Gate::Refuse { .. }
        ));

        // A successful mutating call is progress: the world changed.
        ledger.observe(
            "edit_file",
            &json!({"path": "src/lib.rs"}),
            true,
            "ok",
            true,
        );
        assert_eq!(ledger.gate("run_shell", &args), Gate::Run);
        // The abandoned direction is still on the record for the next prompt.
        assert!(ledger.excluded_summary().contains("cargo test --test foo"));
    }

    #[test]
    fn a_different_argument_is_a_different_road() {
        let mut ledger = StrategyLedger::new();
        let a = json!({"command": "cargo test --test foo"});
        let b = json!({"command": "cargo test --test bar"});
        for _ in 0..3 {
            fail(&mut ledger, &a);
        }
        assert_eq!(ledger.gate("run_shell", &b), Gate::Run);
        assert_eq!(ledger.switches(), 1);
    }

    #[test]
    fn switching_is_bounded_and_ends_with_a_named_conclusion() {
        let mut ledger = StrategyLedger::new();
        let mut last = Verdict::Quiet;
        for i in 0..MAX_STRATEGY_SWITCHES {
            let args = json!({"command": format!("cargo test --test t{}", i)});
            for _ in 0..FAILURE_THRESHOLD {
                last = fail(&mut ledger, &args);
            }
        }
        match last {
            Verdict::Exhausted { conclusion } => {
                assert!(conclusion.contains("Strategy exhausted"), "{}", conclusion);
                assert!(conclusion.contains("Excluded directions"), "{}", conclusion);
                assert!(
                    conclusion.contains("cargo test --test t0"),
                    "{}",
                    conclusion
                );
            }
            other => panic!("expected exhaustion, got {:?}", other),
        }
        assert!(ledger.is_concluded());
        let args = json!({"command": "echo done"});
        match ledger.gate("run_shell", &args) {
            Gate::Refuse { concluded, .. } => assert!(!concluded),
            Gate::Run => panic!("post-conclusion calls must not run"),
        }
        match ledger.gate("run_shell", &args) {
            Gate::Refuse { concluded, .. } => assert!(concluded),
            Gate::Run => panic!("post-conclusion calls must not run"),
        }
    }

    #[test]
    fn the_ledger_survives_a_checkpoint_round_trip() {
        let mut ledger = StrategyLedger::new();
        for i in 0..2 {
            let args = json!({"command": format!("pytest tests/test_{}.py", i)});
            for _ in 0..FAILURE_THRESHOLD {
                fail(&mut ledger, &args);
            }
        }
        let lines = ledger.checkpoint_lines();
        assert_eq!(
            lines.len(),
            3,
            "one epoch marker plus one line per dead end"
        );
        assert!(lines[0].starts_with("E: strategy epoch"));
        assert!(lines[1].starts_with("X1:"));

        let checkpoint = format!(
            "[compacted] 2 earlier message(s) folded into a loss-aware checkpoint\n\n\
             ## Blockers\n{}\n\n## Key Decisions\n(none)\n",
            lines.join("\n")
        );
        let restored = StrategyLedger::restore(&[crate::provider::ChatMessage::system(checkpoint)]);
        assert_eq!(restored.excluded().len(), 2);
        assert!(
            restored
                .excluded_summary()
                .contains("pytest tests/test_0.py"),
            "{}",
            restored.excluded_summary()
        );
    }

    #[test]
    fn a_dead_end_retired_by_progress_is_not_resurrected_by_a_checkpoint() {
        let mut ledger = StrategyLedger::new();
        let args = json!({"command": "cargo test --test foo"});
        for _ in 0..FAILURE_THRESHOLD {
            fail(&mut ledger, &args);
        }
        // The fix landed: the workspace changed, so trying the command again is
        // legitimate. The dead end stays in history, at epoch 0.
        ledger.observe(
            "edit_file",
            &json!({"path": "src/lib.rs"}),
            true,
            "ok",
            true,
        );
        assert_eq!(ledger.gate("run_shell", &args), Gate::Run);

        let checkpoint = format!(
            "[compacted] 9 earlier message(s) folded into a loss-aware checkpoint\n\n             ## Blockers\n{}\n\n## Key Decisions\n(none)\n",
            ledger.checkpoint_lines().join("\n")
        );
        assert!(checkpoint.contains("E: strategy epoch 1"), "{checkpoint}");
        assert!(checkpoint.contains("(epoch 0)"), "{checkpoint}");

        let mut restored =
            StrategyLedger::restore(&[crate::provider::ChatMessage::system(checkpoint)]);
        assert_eq!(
            restored.epoch, 1,
            "the marker must win over the entry epoch"
        );
        assert_eq!(
            restored.gate("run_shell", &args),
            Gate::Run,
            "a dead end retired by a later change must not block after a fold"
        );
        // Its history is still readable.
        assert!(restored
            .excluded_summary()
            .contains("cargo test --test foo"));
    }

    /// A checkpoint is the ONLY thing that survives a fold, so every counter the
    /// ledger needs has to be written into it.
    fn round_trip(ledger: &StrategyLedger) -> StrategyLedger {
        let checkpoint = format!(
            "[compacted] 9 earlier message(s) folded into a loss-aware checkpoint\n\n\
             ## Blockers\n{}\n\n## Key Decisions\n(none)\n",
            ledger.checkpoint_lines().join("\n")
        );
        StrategyLedger::restore(&[crate::provider::ChatMessage::system(checkpoint)])
    }

    /// v3.0.6 (P1): a fold used to hand the turn a fresh four-switch allowance
    /// and un-conclude a concluded turn.
    #[test]
    fn a_fold_does_not_hand_the_turn_a_fresh_switch_budget() {
        let mut ledger = StrategyLedger::new();
        for i in 0..MAX_STRATEGY_SWITCHES {
            let args = json!({ "command": format!("cargo test --test t{i}") });
            for _ in 0..FAILURE_THRESHOLD {
                fail(&mut ledger, &args);
            }
        }
        assert!(ledger.is_concluded());
        let restored = round_trip(&ledger);
        assert_eq!(
            restored.switches(),
            MAX_STRATEGY_SWITCHES,
            "the switch budget came back reset: {restored:?}"
        );
        assert!(
            restored.is_concluded(),
            "a concluded turn must stay concluded across a fold"
        );
    }

    /// v3.0.6 (P1): only DEAD operations were written to the checkpoint, so a
    /// partial failure count (two of the three) went back to zero and the
    /// three-in-a-row threshold was unreachable on any folded transcript.
    #[test]
    fn a_fold_does_not_forget_a_partial_failure_count() {
        let mut ledger = StrategyLedger::new();
        let args = json!({ "command": "cargo test --test foo" });
        for _ in 0..(FAILURE_THRESHOLD - 1) {
            assert_eq!(fail(&mut ledger, &args), Verdict::Quiet);
        }
        let mut restored = round_trip(&ledger);
        match fail(&mut restored, &args) {
            Verdict::Switch { instruction } => {
                assert!(instruction.contains("closed"), "{instruction}")
            }
            other => panic!("the third failure in a row must still be the threshold after a fold: {other:?}"),
        }
    }

    /// v3.0.6 (P1): identity used to be the canonical arguments CLIPPED to 600
    /// characters, and the gate fell back to the 120-character display for a
    /// restored entry. Two different write targets with a long body therefore
    /// collapsed into one operation, and the second — never run — was refused as
    /// a dead end the first one had earned.
    #[test]
    fn a_never_run_target_does_not_inherit_another_targets_dead_end() {
        let body = "x".repeat(800);
        let a = json!({ "path": format!("/repo/{}/one.rs", "a".repeat(140)), "content": body });
        let b = json!({ "path": format!("/repo/{}/two.rs", "a".repeat(140)), "content": body });
        let key_a = OpKey::of("write_file", &a);
        let key_b = OpKey::of("write_file", &b);
        assert_eq!(key_a.display, key_b.display, "the fixture must collide on display");
        assert_eq!(
            key_a.canonical, key_b.canonical,
            "and on the clipped canonical form"
        );

        let mut ledger = StrategyLedger::new();
        for _ in 0..FAILURE_THRESHOLD {
            ledger.observe("write_file", &a, false, "error: permission denied", false);
        }
        assert_eq!(
            ledger.gate("write_file", &b),
            Gate::Run,
            "a never-run target must not inherit the other one's dead end"
        );
        assert!(matches!(
            ledger.gate("write_file", &a),
            Gate::Refuse { .. }
        ));
    }

    /// v3.0.6 (P1): MAX_REFUSALS_AFTER_CONCLUSION was counted BEFORE the
    /// conclusion, so two different dead ends refused once each closed the turn
    /// with the four-switch budget untouched.
    #[test]
    fn refusing_two_different_dead_ends_once_each_does_not_close_the_turn() {
        let mut ledger = StrategyLedger::new();
        let a = json!({ "command": "cargo test --test dead_a" });
        let b = json!({ "command": "cargo test --test dead_b" });
        for _ in 0..FAILURE_THRESHOLD {
            fail(&mut ledger, &a);
        }
        for _ in 0..FAILURE_THRESHOLD {
            fail(&mut ledger, &b);
        }
        assert!(!ledger.is_concluded());
        for round in 0..2 {
            for args in [&a, &b] {
                match ledger.gate("run_shell", args) {
                    Gate::Refuse { concluded, .. } => assert!(
                        !concluded,
                        "refusal {round} closed the turn before any conclusion"
                    ),
                    Gate::Run => panic!("a live dead end must be refused"),
                }
            }
        }
        assert!(
            !ledger.is_concluded(),
            "two refused calls before a conclusion must not conclude the turn"
        );
    }

    /// v306-strategy regression: the P1 fix stopped counting two DIFFERENT
    /// dead ends together, but dropped the increment for the SAME refused call
    /// too — so a model re-sending one closed road ran to max_steps. Two
    /// consecutive refusals of the same operation must still conclude.
    #[test]
    fn re_sending_one_refused_dead_end_concludes_after_two_refusals() {
        let mut ledger = StrategyLedger::new();
        let args = json!({ "command": "cargo test --test dead" });
        for _ in 0..FAILURE_THRESHOLD {
            fail(&mut ledger, &args);
        }
        assert!(!ledger.is_concluded());
        match ledger.gate("run_shell", &args) {
            Gate::Refuse { concluded, .. } => assert!(!concluded, "first refusal is a warning"),
            Gate::Run => panic!("a live dead end must be refused"),
        }
        match ledger.gate("run_shell", &args) {
            Gate::Refuse { concluded, .. } => assert!(concluded, "second refusal closes the turn"),
            Gate::Run => panic!("a live dead end must be refused"),
        }
        assert!(ledger.is_concluded());
        assert_eq!(ledger.concluded_by, Some("refusals"));
    }

    #[test]
    fn canonical_arguments_ignore_key_order_and_indentation() {
        let a = OpKey::of("run_shell", &json!({"command": "cargo   test", "env": "x"}));
        let b = OpKey::of("run_shell", &json!({"env": "x", "command": "cargo test"}));
        assert_eq!(a, b);
    }
}

#[cfg(test)]
mod p2b_p2_tests {
    use super::*;

    /// P2-40: checkpoint parsing split an N line at the FIRST em-dash
    /// separator; a display (command/code) containing that separator was cut
    /// short and the consecutive count fell back to 1.
    #[test]
    fn p2_40_checkpoint_display_may_contain_the_separator() {
        let checkpoint = "[compacted] 1 earlier message(s) folded into a loss-aware checkpoint\n\n\
             ## Blockers\n\
             E: strategy epoch 0 switches 0 concluded 0 refusals 0\n\
             N1: run \u{2014} echo a \u{2014} b \u{2014} 2 consecutive (epoch 0): boom\n\n\
             ## Key Decisions\n(none)\n";
        let restored =
            StrategyLedger::restore(&[crate::provider::ChatMessage::system(checkpoint)]);
        let lines = restored.checkpoint_lines().join("\n");
        assert!(
            lines.contains("N1: run \u{2014} echo a \u{2014} b \u{2014} 2 consecutive (epoch 0): boom"),
            "the display and its consecutive count must survive a fold: {lines}"
        );
    }
}
