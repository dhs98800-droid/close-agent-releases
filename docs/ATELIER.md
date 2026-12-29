# Atelier — the local contract workshop paradigm

> Status in 5.1.1: **P0–P5 implemented** (`close super` + `close mission`), see "Stages P1–P5 in 5.1.0" below and the honest caveats at the end.
> Scope: local single user, offline by default, provider-neutral, zero cloud dependencies.
> 5.1.1: Atelier is the formal local autonomy/orchestration mode and entry in the GUI (sidebar **Atelier** entry + mission workspace); the legacy Close conversation mode is disabled in the GUI and remains only as CLI compatibility shims.

Atelier (the contract workshop) is Close's original local Super Agent design. Its motto: *one workshop, every job under a contract, nothing delivered without proof.* It does not copy any external agent mechanism. The control plane is a deterministic Rust kernel with no model in it; models only propose. Every state transition, every acceptance decision and every recovery step is taken by the kernel from an append-only ledger.

## Axioms

1. **Deterministic control plane** — a model output is a proposal, never a fact. State changes are kernel transitions recorded as ledger events.
2. **Delivery is a contract** — a node cannot exist without a deliverable and an executable acceptance predicate; nothing is marked done without evidence.
3. **State lives in the ledger, not in a session** — the chat transcript is a disposable cache. Restarting a process replays the ledger and reconstructs the mission.
4. **Stateless roles, leased work** — each Planner / Artisan / Inspector / Clerk call is a bounded run; no resident worker pool is required.
5. **Falsify before believing** — deterministic checks run first; an independent Inspector judges only the semantic residue; a failure produces a structured counterexample (Witness) that drives a bounded repair.
6. **Budgets are hard edges** — wall clock, tokens and check counts are budgets; when one is spent the mission stops with a partial result and a concrete reason.
7. **Local and reversible** — no cloud accounts, no network side effects, one SQLite store, one JSONL ledger per mission.
8. **Knowledge is proposed, never silently promoted** — Distill writes a local proposal file beside the ledger; global memory is never written automatically.

## Core loop

```
Frame  →  Forge  →  Prove  →  Land  →  Distill
```

| Phase | Who | What happens | Gate |
|---|---|---|---|
| **Frame** | Planner role + kernel | Goal → 1–8 contract cards (`id`, `title`, `deliverable`, `prompt`, `acceptance`, `deps`, `attempt_limit`). Kernel validates fields, unique ids, acyclic dependency graph, executable checks (or a short rubric), attempt limits. For `before = fail` contracts the kernel runs the checks on the untouched workspace first: a check that already passes is refused as `vacuous_acceptance`. | Invalid or vacuous plans are refused before anything is written to disk; the planner gets one revision round with the kernel's reason. |
| **Forge** | Artisan role (one child session per contract) | A ready contract gets a lease; the Artisan works in the workspace with the contract deliverable, acceptance checks and write scope in its prompt. | Only one ready contract per step in P0; deps must have landed. |
| **Prove** | Kernel + Inspector role | The kernel snapshots the workspace before and after the attempt and runs a fixed-order gate: forbidden paths → write scope → required artifacts → executable checks (exit code, optional stdout substring, hard timeout). When verification is enabled an independent Inspector session (fresh context, never sees the Artisan's reasoning) returns `pass`/`fail` with a reason and evidence. | Any failure becomes a structured `Witness` (`obligation`, `expected`, `actual`, `repro`, `signature`). |
| **Land** | Kernel | A passing contract is written as `VerdictPassed` + `ContractLanded` with a receipt: changed files (content hashes), check results, artifact hashes, attempt count. Landed work is mirrored into the Close item brief and task table. | A Witness creates at most `--rework` repair contracts (`<id>.rN`) carrying the counterexample; repeated witness signatures, exhausted repair rounds or model errors block the contract with a concrete reason. A mission lands only when every root is landed or resolved by a landed repair. |
| **Distill** | Kernel | A verified mission writes a memory *proposal* to `<data>/atelier/missions/<id>/memory-proposals.json` and records `MemoryProposed`. | Never writes global memory, never publishes skills. |

## The ledger

- Path: `<data root>/atelier/missions/<mission-id>/events.jsonl` (`CLOSE_CODE_DATA_DIR` overrides the data root).
- One JSON object per line: `{seq, prev, at, event, hash}`. `prev` is the previous record's hash (64 zeros for genesis); `hash` is SHA-256 over the canonical `{seq, prev, at, event}` JSON.
- Append writes one line and fsyncs. Loading verifies the whole chain: a torn final line (crash mid-append) is truncated and reported; corruption before the tail is an error, never silently dropped.
- `project()` rebuilds the mission state from the ledger alone (contract statuses, leases, attempts, witnesses, receipts, blocks, memory proposals). There is no second source of truth.
- `run.json` beside the ledger only links the mission to its Close item and session ids for the human-facing view.

## Persistence and recovery

Running `close super "<goal>"` again:

1. looks for the newest **active** mission with the same goal and resumes it instead of replanning;
2. calls `recover_after_restart`: any contract still marked leased belongs to a dead process and is ready to be reclaimed;
3. never re-runs landed contracts and never re-creates an item that already exists;
4. continues until the mission is landed or blocked.

This is what makes Atelier *persistent autonomy*: a task handed over today keeps moving across invocations and restarts until the acceptance evidence exists, without a human prompting each step.

## GUI entry (5.1.1)

The sidebar **Atelier** entry (and the new-task menu **Atelier** option) opens the
Atelier mission workspace: mission list, mission detail, budget bars, contract and
witness cards, receipts and memory proposals, all read from the same ledger the
CLI reads. The legacy Close conversation mode is switched off in the product page
(`CloseAtelierMode.legacyCloseEnabled = false`): its list tab, entry and task rail
are not exposed. `close-gui/web/close-missions.js`, `close-gui/web/sidebar-ia.js`,
`close-gui/src/server/atelier.rs`.

## Entry points (5.0.0 P0)

```bash
close super "<goal>"                 # Frame → Forge → Prove → Land → Distill, no GUI needed
close super "<goal>" --json          # machine-readable mission record (tasks, witnesses, receipts)
close super "<goal>" --no-verify     # deterministic gates only, no Inspector session
close super "<goal>" --rework 2      # up to two repair contracts per failed contract
close super "<goal>" --resume        # alias: same as re-running the same goal (resumes an active mission)
close item show <item-id> --json     # the same mission as a Close item (tasks, brief, results)
```

Behaviour notes:

- Every role runs through the shared headless engine against the user's configured provider; no separate provider setup is needed.
- The ledger stays under the isolated data root in tests; the real `~/.close-code` is never touched by tests.
- The mission is mirrored into the Close item store: a task row per contract session, brief entries for commission, witnesses, lands and the final report, and item status `done` after a landing.
- Exit status is 0 once the mission reaches a terminal ledger state (`landed` or `blocked`); the JSON record's `status` is authoritative.

## Modules

| File | Responsibility |
|---|---|
| `close-core/src/atelier.rs` | Contracts, acceptance predicates, ledger + hash chain, projection, deterministic checks, workspace snapshots, scope matching, witnesses, repair creation, landing, propose-only memory, unit tests. No model or network dependency. |
| `close-cli/src/super_agent.rs` | Role prompts and the `close super` driver: Frame (Planner + one revision round), Forge (Artisan child sessions), Prove (Inspector), Witness/repair loop, Land/Clerk fold, Close item bridge, JSON/human report. |
| `close-gui/src/close_ops.rs` | Close orchestration tools (`close_plan`, `close_dispatch`, `close_status`, `close_stop`) with a pluggable local dispatcher so the same tools work without a GUI. |
| `close-cli/src/close_local.rs` | Headless local runtime for the Close tools: child sessions, cancellation, stop-all polling, summary turn. |


## Stages P1–P5 in 5.1.0

All ledger additions are backward compatible: new fields are `serde(default)` and
skipped when empty/zero/false, so old 5.0.0 ledgers re-serialize to the same bytes
and keep verifying. `ATELIER_SCHEMA` stays at `1`; the new event kinds are additive
(`lease_heartbeat`, `lease_released`, `lease_expired`, `mission_paused`,
`mission_resumed`, `mission_stopped`, `contract_rolled_back`, `approval_granted`,
`legacy_bridged`).

### P1 — Contracts and views
- **`close mission` CLI** (ledger only; no GUI, no `runtime.json`, no SQLite):
  `close mission list [--json]`, `show <id> [--json]`, `read <id> [--limit N] [--json]`
  (bounded view, default 4000 chars, hard cap 20000, explicit truncation marker
  `[... truncated: showing N of M chars ...]`), `events <id> [--limit N] [--json]`,
  `promotions [id] [--json]`, `pause <id>`, `resume <id>`, `stop <id>`.
  Kernel helpers: `mission_read`, `mission_read_json`, `mission_show_json`,
  `mission_events`, `mission_cards`, `MISSION_READ_DEFAULT`, `MISSION_READ_MAX`.
- **Contract context bundles**: optional `context: [paths]` on `ContractSpec`/`Contract`.
  `validate_contracts` requires relative paths without `..`; the Artisan prompt gets
  bounded excerpts (<= 4000 chars total across files, explicit truncation markers) and
  `describe_acceptance` lists the context files.
- **Legacy bridge**: `atelier::bridge_legacy_goal(item_id, title, goal, workspace, tasks)`
  deterministically maps a legacy Close item to mission `m-legacy-<sha10(item_id)>`
  (idempotent). `close_ops.rs` calls it after `close_plan` plans tasks. The bridged
  mission is marked `legacy` (status `legacy`, contracts `planned`), is never resumed
  by `close super`, and is visible in `close mission list` / `show`.

### P2 — Kernel leases and parallel artisans
- **Write-set locks**: a lease's write set is `acceptance.write_scope` or the
  `deliverable` path when the scope is empty. `can_lease` / `issue_lease_with` allow
  concurrent leases on disjoint write sets and refuse overlapping ones with
  `lease_conflict: ...`. `issue_lease` keeps its 5.0.0 signature.
- **Heartbeats + TTL**: `heartbeat_lease`, `release_lease`, `expire_stale_leases`
  (appends `lease_expired` and returns contracts to `ready`). `close super` heartbeats
  the lease after each Artisan turn; the parallel path expires stale leases each round.
  The ledger is guarded by a process-wide mutex plus a per-mission `ledger.lock` file
  (best effort, stale after 30s), so parallel Artisan threads append safely.
- **`close super --max-parallel N`** (default 1 = the deterministic sequential path).
  With N > 1, independent ready contracts whose write sets do not conflict are leased
  and their Artisan turns run concurrently in scoped threads; verification, inspection,
  repair and landing are then applied in deterministic order on the main thread. Changes
  made by a concurrent sibling inside its own write set are masked from this contract's
  gate, so disjoint work is not blamed across contracts.
- **Pause / stop**: `close super --pause`, `close super --stop`, `close mission pause`,
  `close mission stop <id>`, `close mission resume <id>` record `mission_paused` /
  `mission_stopped` / `mission_resumed`; paused/stopped missions issue no leases
  (`issue_lease` refuses) and stop releases live leases. Running `close super <goal>`
  on a paused mission resumes it from the ledger.
- **Per-contract budget slice**: `Budget.contract_max_tokens` (0 = no slice), set by
  `close super --slice-tokens N` when the mission is first commissioned. Token spend is
  projected per contract; when a contract's slice is spent the driver blocks it with
  `contract_budget_exhausted: ...`.

### P3 — Prove depth
- **Diff line limit**: `acceptance.max_diff_lines` (0 = unlimited). `snapshot_full`
  captures hashes plus bounded UTF-8 contents; `verify_contract_full` computes
  added + removed lines (LCS for bounded inputs, block fallback above 1200 lines;
  changed files without text content count as 2 lines) and emits a `diff_limit` witness.
  `verify_contract` keeps its signature (hash-only snapshot: added-line upper bound).
- **Test-adding contracts**: `acceptance.requires_new_test` requires at least one
  changed path matching `tests/` or the `*test*` glob heuristic, else a `new_test`
  witness. The baseline anti-vacuous probe is unchanged.
- **Artifact schema**: `acceptance.artifact_schema: [{ path, min_bytes, must_contain,
  must_not_contain }]` validated against every workspace file matching `path`; a
  violation is an `artifact_schema` witness.
- **Witness dedup across ancestors**: `MissionState::signature_in_ancestors(state,
  contract_id, sig)` walks the parent chain. In the driver, a repeated signature on the
  same contract or any ancestor blocks as `repeated_witness`; when the repair round cap
  is also reached, `repair_budget_exhausted` is reported first.
- **Transactional land + rollback**: `transactional_land` copies every changed file to
  `<mission>/backups/<contract_id>/files/...` with a manifest before landing;
  `rollback_land` restores those files (and removes files that did not exist at land
  time), appends `contract_rolled_back`, and projects the contract to `blocked`
  (`rolled_back: <reason>`) with its receipt removed. The driver uses
  `transactional_land` and rolls back when the post-land evidence bundle cannot be
  written.
- **Evidence bundle**: `write_evidence_bundle(mission_id)` writes
  `<mission>/evidence-bundle.json` with receipts, checks, artifacts, witnesses and
  current file hashes; the driver calls it on landing.

### P4 — Distill, safety and offline
- **Archivist queue**: `MemoryProposal` gains optional `provenance` and `supersedes`;
  `propose_memory_with(...)` returns the stored proposal and `queue_promotion(...)`
  appends a `pending` entry to `<mission>/promotion-queue.json` (idempotent per
  mission+text); `list_promotion_queue(dir)` reads it. Global memory is never written
  automatically.
- **Risk tiers L0–L4**: `RiskTier` + deterministic `classify_risk_parts(deliverable,
  acceptance)`: L0 docs-only scoped edits, L1 scoped ordinary edits, L2 scoped edits
  with shell composition/scripts/write primitives, L3 unscoped writes with no forbid
  boundary or package/remote tooling, L4 credentials/dotfiles/system paths or
  destructive/network commands. The tier is frozen into `ContractSpec`/`Contract`
  (`risk_tier`) and written on the `LandReceipt`, and appears in `close super --json`
  tasks and `close mission show`.
  Approval gate: `close super --approve-risk <L0..L4>` sets the highest tier allowed
  without explicit approval (default L4 = no gate, preserving 5.0.0 behaviour);
  a higher tier is blocked with `approval_required: contract <id> is risk tier <T>
  above the approved tier <A> (re-run with --approve-risk <T> or --yes)` before any
  Artisan work. `--yes` approves L4. `record_approval` records `approval_granted`.
- **Offline + role providers**: `--offline` restricts every role to local/offline
  profiles (localhost base URL, or local/ollama/llama/lmstudio/vllm vendor/name, or
  `mock`), picks the first local profile when `--provider` is omitted, and fails with
  a clear `offline: ...` error when none is configured. `--provider <id>` selects the
  Planner/Artisan/Clerk profile and `--inspector-provider <id>` the Inspector profile;
  both are passed into the headless turn engine. The inspector verdict records the
  resolved provider id as `model` and `independent = true` only when the inspector's
  resolved profile differs from the artisan's (same profile => `false`).

### P5 — Parity, bridge and QA
- Legacy `close_plan` / `close_dispatch` bridge into the kernel (see P1) without a GUI.
- End-to-end matrix in `close-cli/tests/v510_atelier_e2e.rs`: real bug fix, fake
  completion rejection, vacuous acceptance rejection, crash recovery + stop controls,
  per-contract token slice, risk approval gate, offline profiles + independent
  inspector, replay/views/ledger consistency, and parallel disjoint contracts.
- Kernel unit tests in `close-core/src/atelier.rs` cover lease write sets, heartbeats,
  TTL expiry, pause/stop, token slices, diff/new-test/artifact-schema gates, ancestor
  signature dedup, transactional land/rollback, evidence bundle, risk tiers, promotion
  queue, legacy bridge and mission views.

### CLI entry points (5.1.0)

```bash
close super "<goal>" [--json] [--no-verify] [--rework N] [--resume]
                   [--max-parallel N] [--slice-tokens N]
                   [--approve-risk L0..L4] [--yes]
                   [--offline] [--provider <id>] [--inspector-provider <id>]
                   [--pause] [--stop]
close mission list [--json]
close mission show <id> [--json]
close mission read <id> [--limit N] [--json]      # default 4000, hard cap 20000
close mission events <id> [--limit N] [--json]
close mission pause <id> [--reason ...] | resume <id> | stop <id> [--reason ...]
close mission promotions [id] [--json]
```

### Honest caveats (5.1.0)
- **Parallelism** covers concurrent Artisan turns only; verification, Inspector calls,
  repair and landing run sequentially on the driver thread after the turns join. The
  ledger lock file is best effort (atomic create + 30s stale window), not a distributed
  lock; two processes driving the same mission concurrently is not a supported mode.
- **"Real bug fix" e2e** uses a scripted loopback provider whose mock handler performs
  the source edit in response to the Artisan prompt (the test model cannot call tools);
  the kernel gate itself is exercised for real.
- **Transactional land** backs up post-attempt file contents (the pre-land state) and
  restores them; it does not reconstruct content of files the Artisan deleted, and
  rollbacks mark the contract blocked rather than retrying automatically.
- **Inspector independence** is determined by the resolved provider profile id, not by
  a model fingerprint; the same profile yields `independent = false`.
- **Legacy bridge** is invoked from `close_plan` (not `close_dispatch`) and creates a
  read-only `legacy` mission; tasks are listed but not driven by `close super`.
- **GUI mission view** is delivered by the parallel GUI workstream; `close mission` is
  the CLI parity surface in this change.
- **Offline** only checks profile locality (base URL/vendor/name); it does not probe
  the local endpoint or sandbox its network beyond the existing tool policy.

## Roadmap — what P0 does not include yet

The P0 slice shipped in 5.0.0; the five further stages below are now implemented in 5.1.0 (see "Stages P1–P5 in 5.1.0" above for precise behaviour and caveats):

- **P1 — Contracts and views**: richer contract context bundles, `mission_read` bounded reads, Close GUI mission cards (DAG, evidence badges, budget bars), `close mission` CLI parity, automatic legacy-item bridging.
- **P2 — Kernel leases and parallel artisans**: concurrent leases with write-set locks, lease heartbeats and TTL enforcement across processes, isolated worktrees per writable contract, pause/stop of live leases, budget slices per contract.
- **P3 — Prove depth**: diff line limits, baseline negative probes for test-adding contracts, artifact schema checks, Witness signature deduplication across ancestors, transactional land with rollback, evidence bundles.
- **P4 — Distill, safety and offline**: Archivist proposals with provenance/confidence/superseding, promotion queue, risk tiers L0–L4 mapped to approvals and sandbox policy, explicit offline local-model profile for every role, a second provider profile for a truly model-independent inspector.
- **P5 — Parity, bridge and QA**: legacy `close_plan`/`close_dispatch` bridge into the kernel, GUI mission view, full end-to-end matrix (real bug fix, fake-completion rejection, vacuous-acceptance rejection, crash recovery, budget exhaustion, approvals, offline, replay), localization of new UI chrome.

Until those stages land, the ledger schema is versioned (`ATELIER_SCHEMA = 1`) and recovery refuses unknown futures rather than guessing.
