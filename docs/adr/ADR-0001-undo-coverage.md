# ADR-0001 — What "every write is undoable" can and cannot promise

* Status: accepted for 1.0.72
* Supersedes: the implicit contract in 1.0.69
* Audit items: B-04, B-05, O-02
* Invariant under discussion: **I2**

---

## Context

Invariant I2 says a write must be undoable: a pre-image of the original bytes
exists before the write, and one click restores it. 1.0.69 satisfied that for
`write_file`, `edit_file` and `delete_file`, but the invariant was stated as an
absolute ("every write") while three classes of write could not honour it:

1. **Tools that write their own files** — `smart_apply`, `smart_test generate`.
   Not in `is_side_effecting()`, and their targets are computed internally so a
   `path`/`paths`-only resolver could not find them (B-01, B-02).
2. **A different call entry point** — the standalone `close-mcp` server ran tools
   with an empty task scope, so the same `write_file` had no undo record (B-03).
3. **Arbitrary writes inside a command** — `run_shell` and `python_exec` can
   write any path. Their arguments do not enumerate those paths (B-04), and even
   a full directory scan is capped by a 2 MiB per-file limit and a 1000-entry
   per-snapshot limit (B-05).

Class 3 is not a bug that a patch removes; it is a property of running arbitrary
programs. I2 as written ("every write") cannot be both true and useful.

---

## Decision

### D1 — Classes 1 and 2 are closed, not mitigated

`journal::pre_image_for_task()` is the single write-ahead entry point. It is
called by any tool that does its own `std::fs::write`, *before* the write:

```rust
let pre = crate::journal::pre_image(std::slice::from_ref(&path));
// ... std::fs::write(&path, bytes)
if let Some(w) = pre.warning() { /* surface it in the tool output */ }
```

It copies the pre-image into the task's undo directory, upserts the undo manifest
(keeping the FIRST pre-image, so a later backup can never overwrite the
original), and records new files as `created`. `smart_apply`, `smart_test` and
every MCP `tools/call` now use it. `smart_apply` and `smart_test` are also in
`is_side_effecting()` so the agent's directory-level snapshot covers them too —
defence in depth, not a substitute.

### D2 — Class 3 is bounded and *reported*, never hidden

For writes performed inside `run_shell` / `python_exec`:

* The journal records a metadata snapshot of the working directory, plus
  pre-images of every explicitly named target.
* Every detected change carries `backup_status` ∈ {`backed_up`, `new_file`,
  `too_large`, `excluded`, `not_a_file`, `copy_failed`, `no_task_scope`}.
* Unprotected paths go into `UndoManifest::unprotected`, and the tool output
  carries an `undo_warning` line naming them.
* The undo command reports `skipped N unprotected` instead of claiming success.

**An unprotected write is never presented as recoverable.** That is the part of
I2 that must never be traded away.

### D3 — The caps are configurable, not silent

| Cap | Default | Override |
|---|---|---|
| per-file pre-image size | 2 MiB | `CLOSE_UNDO_MAX_FILE_BYTES` |
| files per directory snapshot | 1000 | `CLOSE_UNDO_MAX_SNAPSHOT_FILES` |

They stay *defaults* because copying a multi-gigabyte file into the undo store on
every edit is how a previous release produced ~70 GB of journal data from one
conversation. Making them configurable means the user decides, and the status
field means nobody is misled when a file exceeds them.

---

## Consequences

**Good**

* I2 holds literally for every mutation a Close *tool* performs.
* For arbitrary commands the guarantee is explicit: what could be protected was
  protected, and what could not is listed by path and reason.
* No confirmation prompt was added (I1). No tool signature changed (I8).

**Costs**

* A tool that writes outside its declared targets and forgets `pre_image()` is
  still able to bypass the journal. Nothing mechanically enforces the call. The
  mitigation is the `is_side_effecting()` snapshot plus review: adding a writing
  tool without a `pre_image()` call is a defect.
* Large-file undo requires opting in and costs disk.

---

## Rejected alternatives

| Option | Why rejected |
|---|---|
| **Content-addressed, chunked backup for every write** | Solves B-05's limit honestly, but adds a store, a GC policy and a migration for existing manifests inside a release that must not touch undo semantics. The cap + status reporting gets 95% of the value at ~5% of the risk. Revisit as ADR-0002 if large-file undo becomes a real workflow. |
| **Filesystem-level change capture** (FSEvents / ReadDirectoryChangesW / inotify) | Would cover arbitrary command writes. Rejected: three implementations, each with platform-specific coalescing bugs; captures changes made by *everything* on the machine, not just the agent; and no pre-image, only post-hoc discovery, so it does not satisfy the "before the write" half of I2. |
| **Sandbox / overlay filesystem for all writes** | The only fully correct answer, and the largest possible change. It would require the agent's whole execution model to change, and would break `self_evolve` native tool loading (I3). Out of scope by design. |
| **Refuse to run `run_shell` / `python_exec` when the journal cannot cover them** | Would remove the tools' reason to exist, and the report explicitly forbids disabling existing tools as a shortcut. |
| **Report everything as recoverable and retry on undo** | Dishonest. Violates the "never pretend" clause of I2 and O-02. |
| **Add a confirmation prompt before risky writes** | Forbidden by I1. |

---

## Verification

* `journal::pre_image_for_task` — backs up existing files, records new ones,
  reports `too_large` / `excluded` / `copy_failed` / `no_task_scope` instead of
  staying silent, and keeps the first pre-image across repeated calls.
* `smart_apply` — an existing file is restored byte-for-byte by undo; a new file
  is removed by undo; the write happens after the backup.
* `smart_test generate` — a colliding target name is never truncated; the chosen
  path is pre-imaged first.
* MCP — two concurrent `tools/call` requests get distinct task ids and therefore
  distinct undo manifests.
