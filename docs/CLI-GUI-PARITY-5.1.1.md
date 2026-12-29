# Atelier CLI / GUI parity (5.1.1)

Atelier is the formal local autonomy and orchestration mode. The GUI exposes a
read-only mission workspace plus the CLI launcher entry; the dedicated CLI can
perform the same Atelier work without any GUI process and stays English-only
while the GUI remains localized (English / Chinese).

| Capability | GUI surface | CLI (close) | Notes |
|---|---|---|---|
| Enter the mode | Sidebar **Atelier** entry + new-task **Atelier** option opens the mission workspace | `close super "<goal>"`, `close mission ...` | Legacy Close mode entry/tab/rail are disabled in the GUI |
| Create a mission + contracts | Mission workspace reads missions created by `close super` | `close super "<goal>"` (Planner frames contracts) or `close mission new "<goal>" --contracts spec.json [--workspace DIR]` | `mission new` freezes explicit contract cards through the kernel with no model call; optional pre-approval and `close super "<goal>"` resume it |
| List missions | Mission list (goal, status pill, landed/total, witnesses, tokens, events) | `close mission list [--json]` | Same ledger, newest first |
| Mission detail / evidence / budget | Mission detail: goal, workspace, created, budget bars, contract cards, witnesses, receipts, memory proposals | `close mission show <id> [--json]`, `close mission read <id> [--limit N] [--json]` | Human `show` prints Budget, Contract DAG, Witnesses, Receipts (checks, changed files, artifacts), Approvals, Blocks, memory proposals |
| Contract DAG | Contract cards show dependencies, parent/revision, attempts, status | `close mission dag <id> [--json]` | Human output indents by dependency depth and prints `deps: ...` |
| Results and deliverables | Receipt card: changed files, checks (exit codes, output), artifacts | `close mission deliverables <id> [--json]` | Aggregates changed files, artifacts, checks, witnesses, block/rollback reasons per contract |
| Pause / resume / stop | Ledger state shown by status pill | `close mission pause <id> [--reason ...]`, `resume <id>`, `stop <id> [--reason ...]`, `close super "<goal>" --pause / --stop` | Ledger-recorded transitions; paused/stopped missions issue no new leases |
| Risk approval | Approval state shown on contract detail | `close super "<goal>" --approve-risk L0..L4` / `--yes`, or pre-approve with `close mission approve <id> <contract> --tier L0..L4 [--by NAME]` | Ledger event `approval_granted`; driver honours it on the next run |
| Ledger events | Mission detail event count | `close mission events <id> [--limit N] [--json]` | Bounded tail of the hash-chained ledger |
| Memory proposals | Memory proposals section | `close mission promotions [id] [--json]` | Proposal / promotion queue only; global memory is never auto-written |
| Settings | Settings tabs (Models, General, Safety, Usage, ...) | `close settings show\|set`, `close models list\|discover\|add\|edit\|use\|remove` | Same local config file; no cloud account |
| Import / legacy bridge | Legacy Close items are bridged as read-only legacy missions | `close item ...` / `close close ...` compatibility shims | Labelled legacy in CLI help; not a GUI mode anymore |

## Verification

- `close-cli/tests/v511_cli_parity.rs` drives the real binary with an isolated
  data root: `mission new --json` (2 frozen contracts + DAG deps + budget),
  `mission list`, `mission dag` (JSON + human), `mission approve` (ledger
  approval + unknown-contract refusal), kernel-landed evidence read back via
  `mission deliverables` (JSON + human) and `mission show` (rich human +
  JSON), plus `settings show`. All outputs are asserted English-only under a
  Chinese locale environment.
- Existing end-to-end parity suites continue to pass:
  `v510_atelier_e2e.rs` (9 tests), `v500_super.rs` (4), `v500_cli_close.rs`
  (legacy compatibility shim), `v300_cli_parity.rs`, and
  `v420_cli_gui_parity.rs`.
- Packaged CLI QA (`logs/qa-cli-pkg.log`) runs the same flow against the
  packaged binary with a loopback provider and no GUI process, including
  `mission deliverables <id>` on a landed mission.
