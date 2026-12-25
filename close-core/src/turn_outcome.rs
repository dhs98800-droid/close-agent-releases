//! v1.1 (P0-4a) — the terminal state of a turn, and the evidence behind it.
//!
//! The 1.0.x loop has no *value* that says how a turn ended. Termination is a
//! side effect of `break`s inside `agent.rs`, so the two symptoms in the field
//! are unavoidable:
//!
//! * `no [DONE] from the model; continuing` — the model is nudged for a marker
//!   it has no reason to think it owes;
//! * `no-progress convergence` — the harness gives up on a turn nobody ever
//!   declared finished.
//!
//! Both are the same missing concept: **a turn ends in a terminal state, and
//! "Done" is a claim that must be backed by evidence.** This module is that
//! concept as pure data plus one decision function. It does not touch the loop
//! (wiring is a separate change) and it does not parse model output.
//!
//! # Relationship to the existing enums (nothing here replaces them)
//!
//! * `crate::verdict::CompletionVerdict` is the marker **grammar** — which
//!   token on the last line settles a reply. It stays the single source of
//!   truth for that question; this module never re-implements it. A reply's
//!   marker becomes a *claim* only when the caller hands it to [`classify`].
//! * `crate::agent::TurnOutcome` is per-round **loop control**
//!   (`Continue`/`Nudged`/`Steered`/…): most of its variants mean "keep
//!   going", which is the opposite of a terminal state.
//! * `crate::agent::AgentPhase` is the loop's **phase machine**: a phase, not a
//!   claim, and it carries no evidence.
//!
//! [`Terminal`] is deliberately smaller than `CompletionVerdict`: `Failed`
//! collapses into [`Terminal::Blocked`] (both are "not done, and there is a
//! reason to state"), and `NeedsInput` is what an unbacked `Done` claim
//! degrades to.
//!
//! # The rules (pinned by `tests/v110_turn_outcome.rs`)
//!
//! | claim | evidence | result |
//! |---|---|---|
//! | anything but `Cancelled` | ≥1 tool failure and **no** file change and **no** command | `Failed{stage:"tool"}` (v3.0 R14-A) |
//! | `Done` | ≥1 file change **and** (a non-skipped command with exit code 0 **or** a read-back of the written file) | `Done` |
//! | `Done` | anything less, no `no_verify_reason` | `NeedsInput` + `downgrade_reason` |
//! | `Done` | anything less, `no_verify_reason` non-empty | `Done`, reason recorded in `notes` |
//! | `Blocked` | at least one non-blank note | `Blocked` |
//! | `Blocked` | no note | `NeedsInput` + `downgrade_reason` |
//! | `Cancelled` | anything, including nothing | `Cancelled` |
//! | `NeedsInput` | anything | `NeedsInput` |
//!
//! Evidence is **never cleared**: a downgrade changes the terminal, not the
//! record. Duplicate file paths are merged (counts summed, first-seen order
//! kept) so one file edited twice cannot look like two files.
//!
//! # Wire format
//!
//! Field names and their order are the contract — `terminal`, then
//! `evidence` (`files` → `path`/`added`/`removed`, `commands` →
//! `command`/`exit_code`/`skipped`, `notes`), then `downgrade_reason`
//! (always present; `null` when the claim stood). [`Terminal`] is
//! `snake_case` on the wire (`done`, `needs_input`, `blocked`,
//! `cancelled`), matching the crate's other serde enums.

use serde::{Deserialize, Serialize};

/// Why a `Done` claim was not accepted.
const NO_EVIDENCE_REASON: &str = "claimed done without verification evidence";

/// Why a `Blocked` claim was not accepted.
const BLOCKED_WITHOUT_REASON: &str = "claimed blocked without stating the blocker";

/// Prefix for the note a `no_verify_reason` leaves behind, so the audit trail
/// can tell "the model said why it could not verify" from ordinary notes.
const NO_VERIFY_NOTE_PREFIX: &str = "no-verify: ";

/// v3.0 R11-A: the one line a length-truncated turn shows in the UI AND in the
/// persisted history.
///
/// It is a constant, not a literal at the call site, because the criterion is
/// that the SAME sentence appears in both places: a reply cut by `max_tokens`
/// must never be presented as a finished answer.
pub const TRUNCATED_ANSWER_NOTE: &str = "The answer was cut off by the length limit. Continue?";

/// v3.0 R11-A: a reply cut by the output-token limit is never `Done`.
///
/// `classify` answers "does the evidence back the claim?"; this answers a
/// different question that runs BEFORE it: "was the claim even complete?" A
/// truncated `Done` degrades to `NeedsInput`, because the honest next move is
/// the user's decision — continue, or raise the limit — not a silent "finished".
///
/// Everything else passes through untouched: a truncated turn that already
/// claims `Blocked`/`Cancelled`/`Failed` keeps its claim, and `Done` from a
/// complete reply is not affected.
pub fn truncation_downgrades(claim: Terminal, reply_was_truncated: bool) -> Terminal {
    match (claim, reply_was_truncated) {
        (Terminal::Done, true) => Terminal::NeedsInput,
        (claim, _) => claim,
    }
}

/// How a turn ended.
///
/// Four states and no more: the work finished ([`Terminal::Done`]), the turn
/// cannot continue without the user ([`Terminal::NeedsInput`]), it is stuck on
/// something outside the agent's control ([`Terminal::Blocked`]), or the user
/// stopped it ([`Terminal::Cancelled`]).

/// Serialized as its wire string, NOT as a struct.
///
/// The frontend switches on a bare string ("done", "failed", ...). A tagged
/// struct here would silently change that shape and every consumer would read
/// null - which is the same class of bug as defaulting an unknown ending to
/// done. The failure's stage and cause travel as sibling fields on the event.
impl Serialize for Terminal {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_wire())
    }
}

impl<'de> Deserialize<'de> for Terminal {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "done" => Terminal::Done,
            "needs_input" | "needs-input" => Terminal::NeedsInput,
            "blocked" => Terminal::Blocked,
            "cancelled" | "canceled" => Terminal::Cancelled,
            // An older payload that says "failed" has no stage or cause; it is
            // still a failure, and guessing "done" here would be the bug again.
            _ => Terminal::Failed { stage: "unknown".into(), cause: raw },
        })
    }
}

/// v3.0.6: the cause used when the strategy ledger stops a turn.
///
/// Kept here (next to the terminal states) so the wire text and the test that
/// asserts it cannot drift apart: a turn closed by the dead-end ledger must say
/// it was closed that way, not look like an ordinary tool failure.
pub const EXHAUSTED_CAUSE: &str =
    "Stopped after repeated failures across several approaches; excluded directions are listed in this turn's conclusion";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Terminal {
    /// The work is finished, and the evidence proves it.
    Done,
    /// Cannot continue without an answer or a decision from the user.
    NeedsInput,
    /// Stuck on something outside the agent's control; the notes say what.
    Blocked,
    /// The user stopped the turn.
    Cancelled,
    /// v3.0 R3-B: the turn STOPPED because something broke.
    ///
    /// Before this variant existed the enum had no failure state at all, so a
    /// turn that died on a 401, a tool panic, an over-window request or an
    /// unwritable path had nowhere to land - and the GUI wire translator wrote
    /// it down as done. A failure needs a place to live, the name of the stage
    /// it died in, and the reason in words.
    Failed {
        /// Where it broke: provider / tool / window / write / loop / internal.
        stage: String,
        /// What broke, in the caller's words (already user-facing).
        cause: String,
    },
}

impl Terminal {
    /// The wire spelling the frontend switches on.
    pub fn as_wire(&self) -> &'static str {
        match self {
            Terminal::Done => "done",
            Terminal::NeedsInput => "needs_input",
            Terminal::Blocked => "blocked",
            Terminal::Cancelled => "cancelled",
            Terminal::Failed { .. } => "failed",
        }
    }

    pub fn is_failure(&self) -> bool {
        matches!(self, Terminal::Failed { .. })
    }

    /// Build a failure with the stage inferred from the message.
    pub fn failed_from(cause: impl Into<String>) -> Self {
        let cause = cause.into();
        let stage = failure_stage(&cause).to_string();
        Terminal::Failed { stage, cause }
    }
}

/// Which layer a failure came from, inferred from the message.
///
/// Deliberately keyword-based: the alternative is threading a typed error
/// through every fallible call in the loop, which is a larger change than this
/// defect needs. The keywords are the ones our own error strings actually use,
/// and the fallback is "internal" - never "done".
pub fn failure_stage(cause: &str) -> &'static str {
    let c = cause.to_ascii_lowercase();
    if c.contains("上下文窗口") || c.contains("context window") {
        "window"
    } else if c.contains("panicked") || c.contains("panic") {
        "tool"
    } else if c.contains("墙钟") || c.contains("wall clock") || c.contains("max_turn_secs") {
        // v3.0 R9-H3-3: the turn own time ceiling. Matched on our own wording
        // on purpose: a provider that times out is a `provider` failure, and
        // mapping every "timeout" here would hide that.
        "timeout"
    } else if c.contains("http ")
        || c.contains("api key")
        || c.contains("provider")
        || c.contains("401")
        || c.contains("403")
        || c.contains("429")
        || c.contains("502")
        || c.contains("503")
    {
        "provider"
    } else if c.contains("no such file")
        || c.contains("permission denied")
        || c.contains("read-only")
        || c.contains("只读")
        || c.contains("写入")
        || c.contains("eacces")
        || c.contains("erofs")
    {
        "write"
    } else {
        "internal"
    }
}

/// One file touched by the turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

/// One command run by the turn.
///
/// `skipped` exists because "I would have run the tests but I did not" must not be
/// indistinguishable from "the tests passed": a skipped command is never
/// verification evidence, whatever its `exit_code` says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    pub command: String,
    pub exit_code: i32,
    pub skipped: bool,
}

/// v3.0 R14-A: one tool call that FAILED, as evidence.
///
/// Before this existed the record had holes with no shape: a failed write
/// produced no `files` entry (nothing changed on disk) and no `commands` entry
/// (it is not an exec call), so a turn whose only act was a refused write looked
/// exactly like a turn that did nothing at all - and settled `Done`. The tool
/// name, the stage the failure belongs to and the cause are what the user needs
/// to see; `stage` is the same classifier `failure_stage` applies to errors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolFailure {
    pub tool: String,
    pub stage: String,
    pub cause: String,
}

/// What the turn can show for itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub files: Vec<FileChange>,
    pub commands: Vec<CommandRun>,
    pub notes: Vec<String>,
    /// v3.0 R14-A: tool calls that failed this turn, in call order.
    ///
    /// Skipped on the wire when empty so every payload written before this
    /// field existed keeps its exact shape (and older rows still parse).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<ToolFailure>,
    /// v3.0 R14-D: paths that were WRITTEN and then READ BACK this turn.
    ///
    /// A write that was read back is verified: the bytes on disk are what the
    /// turn claims they are. It is the file-change half of proof, not the
    /// command half, so it stands in for "ran something" without pretending a
    /// command ran.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_reads: Vec<String>,
}

impl Evidence {
    /// Collapse file changes that name the same path into one entry.
    ///
    /// Counts are summed with saturation (a `u32` sum cannot wrap into a small
    /// number that looks like a tiny edit) and first-seen order is kept, so the
    /// record stays deterministic. Paths are compared **verbatim**: normalising
    /// `./a` against `a` would guess at platform rules and is the caller's
    /// business.
    pub fn merge_duplicate_files(&mut self) {
        let mut merged: Vec<FileChange> = Vec::with_capacity(self.files.len());
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for change in self.files.drain(..) {
            match seen.get(&change.path).copied() {
                Some(at) => {
                    merged[at].added = merged[at].added.saturating_add(change.added);
                    merged[at].removed = merged[at].removed.saturating_add(change.removed);
                }
                None => {
                    seen.insert(change.path.clone(), merged.len());
                    merged.push(change);
                }
            }
        }
        self.files = merged;
    }

    /// `true` when this evidence actually proves the work was done: at least one
    /// file changed **and** the change was checked by something that can fail —
    /// either a command that ran to exit code 0 without being skipped, or a
    /// read-back of the file this turn wrote (v3.0 R14-D).
    ///
    /// The read-back half is deliberate: "wrote the file, then read it back and
    /// it is what I meant to write" is verification of the artifact itself. It
    /// is NOT the same claim as "I ran the program", which is why the two are
    /// recorded separately and reported separately.
    pub fn has_verification(&self) -> bool {
        !self.files.is_empty()
            && (self
                .commands
                .iter()
                .any(|run| !run.skipped && run.exit_code == 0)
                || !self.verified_reads.is_empty())
    }

    /// v3.0 R14-A: the turn's ONLY outcome was at least one failed tool call.
    ///
    /// This is the shape that used to be indistinguishable from a pure answer:
    /// nothing changed on disk, nothing ran, so there was nothing to verify and
    /// `no_side_effects` waved the turn through as `Done`. A turn that tried
    /// and FAILED is not a turn that did nothing.
    ///
    /// Deliberately narrow: one successful file change or one recorded command
    /// is already evidence of work, and a failure alongside it is the ordinary
    /// "tried, fixed, carried on" shape that must keep working.
    pub fn has_unrecovered_failure(&self) -> bool {
        !self.failures.is_empty() && self.files.is_empty() && self.commands.is_empty()
    }

    /// The failure to report for a turn whose only outcome was a failure.
    pub fn first_failure(&self) -> Option<&ToolFailure> {
        self.failures.first()
    }

    /// `true` when at least one note is more than whitespace.
    fn has_blocker_note(&self) -> bool {
        self.notes.iter().any(|note| !note.trim().is_empty())
    }

    /// Which half of [`Evidence::has_verification`] is missing, as a short phrase
    /// for the downgrade reason.
    ///
    /// v3.0 R14-D: "wrote a file but ran nothing" is no longer reported as
    /// "未运行任何命令" — that sentence made a successful write sound like an
    /// empty turn. It now says what is true and offers the two ways forward.
    fn missing_verification(&self) -> &'static str {
        if self.commands.is_empty() && self.verified_reads.is_empty() {
            "Wrote files but did not verify them; should I run a check, or will you look?"
        } else if self.files.is_empty() {
            "No file changes"
        } else {
            "No successful command (failed or skipped)"
        }
    }
}

/// The settled result of a turn: a terminal state, the evidence behind it, and
/// — when the claim was not accepted — why it was downgraded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub terminal: Terminal,
    pub evidence: Evidence,
    pub downgrade_reason: Option<String>,
}

/// v3.0 R14-A: the terminal a turn whose only outcome was a failed tool reports.
///
/// The stage is always `tool`: the turn died in the tool layer, whatever the
/// individual failure was about (a refused write, a dead endpoint, a missing
/// symbol). The per-failure stage travels in the evidence, where the GUI shows
/// it next to the tool name.
pub fn tool_failure_terminal(evidence: &Evidence) -> Terminal {
    let cause = match evidence.first_failure() {
        Some(f) if f.tool.is_empty() => f.cause.clone(),
        Some(f) => format!("tool {} failed: {}", f.tool, f.cause),
        None => "tool call failed".to_string(),
    };
    Terminal::Failed {
        stage: "tool".to_string(),
        cause,
    }
}

/// Decide what a turn's terminal state really is.
///
/// `claimed` is what the model (or the loop) says; `evidence` is what the turn
/// can show; `no_verify_reason` is the model's explanation for a `Done` claim that
/// could not be verified (`None`/blank means "no explanation offered").
///
/// The rules are listed in the module docs and pinned one by one in
/// `tests/v110_turn_outcome.rs`. Two properties matter more than any single
/// rule:
///
/// * the evidence is **never cleared** — a downgrade reduces what the turn
///   claims, never what it recorded;
/// * `Done` is the only claim that can be upgraded by evidence and the only
///   one that is downgraded for lacking it — `Cancelled` needs no proof because
///   the user, not the agent, ended that turn.
pub fn classify(
    claimed: Terminal,
    mut evidence: Evidence,
    no_verify_reason: Option<&str>,
) -> Verdict {
    // One file edited twice is one file. Normalise before judging so the
    // returned record and the decision agree.
    evidence.merge_duplicate_files();
    let no_verify = no_verify_reason.map(str::trim).filter(|r| !r.is_empty());

    match claimed {
        Terminal::Done => {
            // v3.0 R14-A (D-01): a turn that TRIED and failed did not do the
            // work, so "Done" is not a claim to audit but a false statement.
            // Checked before every rule below — in particular before
            // `no_side_effects` , which is exactly the short-circuit that made a
            // single refused write report a green "完成" with an empty evidence
            // panel.
            if evidence.has_unrecovered_failure() {
                let terminal = tool_failure_terminal(&evidence);
                return Verdict {
                    terminal,
                    evidence,
                    downgrade_reason: None,
                };
            }
            // Rule 3: a stated reason is part of the audit trail whether or not
            // the evidence happens to be complete.
            if let Some(reason) = no_verify {
                evidence.notes.push(format!("{NO_VERIFY_NOTE_PREFIX}{reason}"));
            }
            // v1.1.0 merge (P0-4): a turn that touched NOTHING — no file
            // change, no command — has nothing to verify. A pure answer ("what
            // does this function do?") used to be reported as needs_input,
            // which would have turned every ordinary question into a prompt
            // for the user. Downgrade only when the turn actually did
            // something and the proof is missing.
            let no_side_effects = evidence.files.is_empty() && evidence.commands.is_empty();
            // Rule 1: files changed AND a command really ran and passed.
            if no_side_effects || evidence.has_verification() || no_verify.is_some() {
                Verdict {
                    terminal: Terminal::Done,
                    evidence,
                    downgrade_reason: None,
                }
            } else {
                // Rule 2: an unbacked "done" is a request for the user, not a
                // completion. Say exactly which half of the proof is missing.
                let detail = evidence.missing_verification();
                Verdict {
                    terminal: Terminal::NeedsInput,
                    evidence,
                    downgrade_reason: Some(format!("{NO_EVIDENCE_REASON} ({detail})")),
                }
            }
        }
        // Rule 4: "blocked" without a stated blocker is not actionable, so it is
        // a question for the user instead of a terminal state.
        Terminal::Blocked => {
            if evidence.has_blocker_note() {
                Verdict {
                    terminal: Terminal::Blocked,
                    evidence,
                    downgrade_reason: None,
                }
            } else {
                Verdict {
                    terminal: Terminal::NeedsInput,
                    evidence,
                    downgrade_reason: Some(BLOCKED_WITHOUT_REASON.to_string()),
                }
            }
        }
        // Rule 5: the user ended the turn; no proof is owed. Rule 6: NeedsInput
        // is already the request state, so it passes through untouched.
        Terminal::Cancelled | Terminal::NeedsInput => Verdict {
            terminal: claimed,
            evidence,
            downgrade_reason: None,
        },
        // v3.0 R3-B: a failure is a fact, not a claim to be audited. It passes
        // through untouched: downgrading it to NeedsInput would ask the user a
        // question when the honest answer is "this broke, here is where".
        Terminal::Failed { .. } => Verdict {
            terminal: claimed,
            evidence,
            downgrade_reason: None,
        },
    }
}
