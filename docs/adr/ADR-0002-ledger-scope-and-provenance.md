# ADR-0002 — What the change ledger may delete

* Status: accepted for 3.0.6
* Refines: ADR-0001 (class 3 — arbitrary writes inside a command)
* Defect: D-01 / D-02 in the 3.0.6 benchmark
* Invariant: **I2** (a write is undoable), and the rule behind it: **undo removes
  only what it can attribute to this call, and re-checks before it removes.**

---

## Context

The 3.0.5 ledger inferred its scope from the tool argument NAMES: the parent
directory of a `path` / `paths` argument, snapshot **one level deep**
(`recursive = false`). Two real calls carry neither argument:

* `apply_patch` — its only argument is the patch text;
* `run_shell` — its arguments are a command line (plus an optional `dir`).

So the ledger watched the workspace root and nothing under it. Two failures
followed, both measured end to end:

* **D-01** — a patch that changed `src/foo.rs` recorded no file change at all.
  The tool card drew no `+N/-M`, the review view showed nothing, and the turn
  was downgraded to `NeedsInput` with no file changes (`write_file` escaped only
  because its argument happens to be called `path`).
* **D-02** — a shell command that changed a file in a subdirectory was invisible
  (undo: no undoable change found), while a file that merely *appeared* at the
  root during the call window — produced by a build system, an editor, or
  another session — was recorded as `created` and then **deleted by undo**.

## Decision

### D1 — Scope comes from what happened, in two channels

1. **DECLARED** — the writer names the paths it is about to write *while* it
   writes them (`journal::note_write`, called from `pre_image`,
   `record_created`, `record_trash`). This is a fact reported by the code that
   performs the write; **no argument name and no command line is ever parsed to
   infer a path**.
2. **OBSERVED** — for a tool that starts a program (`run_shell`,
   `python_exec`, `cargo_exec`, `git_restore`, `self_evolve`), a recursive
   **metadata** index of the directory it runs in, before and after
   (`journal::index_tree`), and the delta between them (`journal::diff_index`).

The index is metadata only: it reads directory entries and `metadata()`, and
copies nothing. That is what separates it from the bulk copy that once produced
~70 GB of journal data from one conversation. It is pruned (the build/VCS skip
set) and capped (`CLOSE_JOURNAL_MAX_INDEX_ENTRIES` = 20 000 entries,
`CLOSE_JOURNAL_MAX_INDEX_DIRS` = 4 000 directories). A walk that hits a cap is
marked **incomplete**, and an incomplete baseline attests nothing — a bounded
walk must never become a bounded lie.

### D2 — undo deletes a creation on one of exactly two proofs

`FileChange::provenance()` decides, and both paths are narrow:

* **`declared`** — a writer named the path while it did not exist and then
  wrote it. Proof: the writer said so before the bytes landed.
* **`observed`** — ALL of the following, not any one of them:
  1. the baseline was **complete** and it enumerated the file's parent
     directory (so absence means "we looked there and it was not there");
  2. the file was absent from that baseline and present after the call;
  3. its content is **younger than the baseline start**, so it was produced
     after we looked (a file moved in with old bytes is not a creation);
  4. it lies inside the **directory the call runs in** (`exec_scope_dirs`),
     which is the attribution boundary — a file outside it is never recorded;
  5. a **content hash** was recorded, and undo re-hashes the file before
     deleting. Bytes changed since → the file is the user's now, not ours.

Anything else (`observed_unattested`, no hash, hash mismatch, file gone,
truncated or unreadable baseline) is **reported and left on disk**:
`[not deleted: <path> (reason)]`.

**Why the observed path is allowed to delete.** Undo is asked to put the
workspace back the way it was before the call. Inside the directory the command
ran in, a file that did not exist before it ran and appeared while it ran is the
command's output — build byproducts included, and a build byproduct is exactly
what a rollback must remove. What D-02 reported was the other case: the command
ran in `sub/`, and a `Cargo.lock` appeared in the **root**. That file is outside
the boundary, so it is never in the ledger, so undo never sees it. Left-behind
files are a gap the user can see; deleted foreign files are data loss, and the
boundary plus the hash check is what keeps the second from happening in the
reported shape.

**Known residual risk (accepted).** If a command runs in the workspace ROOT and
something else writes a file in that same root during the same window, the two
are indistinguishable: same directory, same window, complete baseline. No
portable proof of authorship exists for an arbitrary program's writes (the
alternatives were parsing the command line — rejected, see below — or a
filesystem watcher). The behaviour is therefore pinned by a test
(`a_foreign_file_created_in_the_command_directory_is_reported`) and made
visible: the undo summary names every file it removed on observed provenance
(`[deleted by fingerprint: ...]`), so the user is told which deletion was inferred rather than
declared.

### D3 — An observed MODIFICATION gets its bytes from the existing pre-image

The delta proves *which* file changed, not what it held. Original bytes come
from the pre-spawn snapshot the sandbox already takes **once per task**
(`sandbox::pre_spawn_snapshot`, idempotent per path via `backup_file_once`,
capped per file and per task). The journal looks the copy up deterministically
(`journal::existing_pre_image`); when it does not exist — for example past the
snapshot's file cap — the change is recorded as `backup_missing` and undo says
so instead of pretending.

The pre-image itself is only usable when it is **complete**: `backup_file_once`
copies to a private `.part` name and renames it into place only after the length
matches the source, so an interrupted copy can never be restored as the original
(P0-A).

## Consequences

**Good**

* D-01: a patch in a subdirectory is recorded with its pre-image and measured
  `+N/-M`, so the tool card, the review view and the terminal state agree.
* D-02: a command's changes inside its own directory are recorded and undone,
  and a file produced elsewhere (the reported shape) is never in the ledger.
* A call that declares its writes pays **no walk**: one stat per declared path
  plus one pre-image the first time that path is touched.

**Costs** (measured by `close-core/tests/v306_journal_cost.rs`, 18-core machine)

| Measurement | 20 000-file tree | this repository |
|---|---|---|
| old 3.0.5 path (non-recursive, 1 dir) | 0 files seen, 0.19–0.27 ms | — |
| one metadata index (new) | 115–611 ms | 10.9–18.3 ms |
| exec call = two indexes | 240 ms (load 17.7) – 1.19 s (load 67.5) | — |
| declared path | 0 walks, 0.8–7.7 ms | — |
| rejected: recursion + copy everything | 20 000 copies, 3.6–13.6 s | — |
| once-per-task pre-image (existing) | — | 820 files, 565 ms |

## Rejected alternatives

| Option | Why rejected |
|---|---|
| **Widen the old snapshot to recursive, with content copies** | Unaffordable: 20 000 files cost 3.6–13.6 s per pass and grow linearly; this is how the ~70 GB journal happened. |
| **Never delete an observed creation (declared-only rule)** | Safe, and it fails D-02's other half: a file a `run_shell` created in its own subdirectory could never be undone, so "undo restores exactly that place" would be false. |
| **Parse the command line to declare `> out`, `tee`, `touch` …** | Still a guess, and the wrong one the moment a program writes what it did not name. It also re-introduces exactly the argument-name inference D-01/D-02 were opened about; the shipped design refuses it. |
| **Filesystem notifications (FSEvents / inotify / ReadDirectoryChangesW)** | Three implementations, three sets of coalescing bugs, and still no pre-image (ADR-0001 rejected this first). |
| **A confirmation prompt before a risky delete** | Forbidden by I1 (zero dialogs). |