# Skills, hooks and self-evolution

Close extends itself at runtime through skill packs, user hooks and compiled
dynamic tools. None of these bypass the journal, the tool surface or the
approval policy.

## Skill packs

- `close-core/src/skill_pack.rs` loads third-party `SKILL.md` packs from
  installed plugin roots, `~/.close-code/skills/` and `<workspace>/.close/skills/`
  (the workspace layer overrides earlier ones). `docs/SKILLS.md` is the
  contract; `close skill` lists and installs packs.

## Hooks

- `close-core/src/hooks.rs` runs user scripts that can observe or veto an agent
  step; `hooks_runtime.rs` decides when a hook fires and in what order.
- Hook findings are surfaced through the same failure channel as tools, so a
  veto is visible to the model and the transcript.

## Self-evolution

- `compiler.rs` manages rustc compilation and parses diagnostics;
  `dynamic_tool.rs` loads the produced cdylib as a live tool; `skill.rs`
  caches versioned artifacts by a blake3 key.
- The native cdylib loading path from `~/.close-code/tools/` must not regress
  (invariant I3); `CLOSE_CODE_HOME` moves the config root for tests.
- `verify.rs` is the post-edit syntax gate and `repair.rs` is the bounded
  repair loop used by `fix`.

## Tests

`close-core/tests/tools_integration.rs`, the `self_evolve` integration
fixtures and `close-cli/tests/` evolve tests cover the compile → cache → load
path. `close skill` and `close evolve` exercise the CLI wiring.
