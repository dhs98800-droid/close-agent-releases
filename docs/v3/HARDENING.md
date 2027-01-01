# Hardening record (v3.0 H1-H6)

This document answers only three things: what was done, what was not done, when to stop. Every item points at an executable test name;
it does not say things like "hardened" or "comprehensive protection" that cannot be verified.

## 1 What was done

### H1 Crash isolation

A tool panic is no longer treated as an ordinary tool result: it is recorded as crashed, its terminal state is `failed / tool`,
and it takes priority over the model's own `[DONE]` (a user Stop still has the highest priority). One panic no longer takes down the process,
nor leaves the next message unsendable.

- `close-gui/tests/v300_r8_panic.rs::a_panicking_tool_fails_the_turn_with_stage_tool_and_the_next_turn_runs`
- `close-gui/tests/v300_r8_panic.rs::production_source_has_no_panicking_lock_acquisition` (scans production code only, **not** `cfg(test)`)

### H2 Data integrity

Foreign keys go from "never enabled" to enabled on every connection; old databases (written while foreign keys were off) still open; `integrity_check` runs at startup,
and a damaged database is renamed aside instead of running against a bad database; after deleting everything, VACUUM shrinks the file back down.

- `close-gui/tests/v300_r8_integrity.rs::deleting_a_conversation_leaves_no_orphaned_rows`
- `close-gui/tests/v300_r8_integrity.rs::a_damaged_page_is_reported_with_the_copy_that_was_kept`

### H3 Resource limits

Each of the four exits has its own number, not "there should be a limit":

1. **Tool output truncated at three points**: 200,000 characters into the context, 2,000 characters into the SSE event stream, and the same 2,000-character preview into the database.
   One single 200 MB output goes through all three paths.
   - `close-gui/tests/v300_r9_truncation.rs::one_200mb_output_is_truncated_at_all_three_exits`
2. **Data directory total quota and cleanup**: journal / attachments / logs / subagents.jsonl / canvas / backups count as one total;
   when over it, cleanup goes in the order "oldest journal -> attachments -> backups", and afterwards both the log and the interface say once "how much was cleaned, what was deleted".
   - `close-gui/tests/v300_r9_quota.rs::the_sweep_gets_under_the_ceiling_and_says_what_it_deleted`
   - `close-gui/tests/v300_r9_quota.rs::a_directory_filled_to_one_point_two_times_the_ceiling_comes_back_under`
   - `close-gui/tests/v300_r9_quota.rs::a_journal_older_than_its_keep_window_goes_even_under_the_ceiling`
   - `close-gui/tests/v300_r9_quota.rs::the_cleanup_is_reportable_as_an_event`
3. **Per-turn wall-clock ceiling**: `[tools] max_turn_secs` (default 1800 seconds; since v5.3.1 there is no upper bound, any whole number of seconds is accepted, `0` = no limit); on timeout the turn wraps up as `failed / timeout`, completed steps are kept.
   The checkpoint is only "before opening a new step", so a running tool is not killed -- it finishes, and then the turn wraps up immediately.
   - `close-core/src/agent.rs::agent::tests::a_turn_that_outlives_its_wall_clock_ends_failed_timeout`
4. **Global tool concurrency cap**: `[tools] tool_concurrency` (default 8) + a queue cap + a queue timeout.
   Calls beyond the cap queue instead of failing; if the queue is also full they are explicitly refused, with the reason written into that tool result.
   - `close-core/src/agent.rs::agent::tests::twenty_tool_calls_never_exceed_the_concurrency_ceiling`
   - `close-core/src/agent.rs::agent::tests::a_call_that_waits_too_long_says_so_in_its_result`
   - the 6 unit tests in `close-core/src/tool_gate.rs` (cap, queue full, queue timeout, 0 = off, configured once only, peak recorded)

### H4 Security surface

Child processes no longer inherit this process's credentials (`run_shell`, shell hooks and MCP stdio clear key/token-like variables before spawning a child process;
unrelated variables are untouched); `write_file` can no longer escape the workspace along a symlink; `fetch_page` goes over http(s) only,
blocks cloud metadata addresses, and still allows localhost (accepting local pages is a product feature).

- `close-core/tests/v300_r8_env_scrub.rs::a_spawned_process_does_not_see_the_api_key`
- `close-core/tests/v300_r8_security.rs::a_symlink_that_escapes_the_workspace_is_refused`
- `close-core/tests/v300_r8_security.rs::a_page_fetch_may_not_leave_http_and_may_not_touch_cloud_metadata`

### H5 Retry

Authentication refusal (401/403) is sent exactly once; 5xx / timeout are retried with backoff a limited number of times per `max_retries`, with growing intervals.
Both directions are asserted; it does not only test "it will retry".

- `close-core/tests/v300_r8_retry.rs::an_auth_refusal_is_sent_exactly_once`
- `close-core/tests/v300_r8_retry.rs::a_server_error_is_retried_max_retries_plus_one_with_growing_waits`

### H6 Observability

The log checks its size on every write and rotates when it exceeds 8 MB, keeping only one previous generation (16 MB total cap; `CLOSE_LOG_DIR` changes the location);
the log of a failed turn is one error-level line carrying the stage, no longer just "the turn ended".

- `close-gui/tests/v300_r8_log_rotation.rs::the_log_rotates_at_the_limit_and_keeps_one_previous_file`

### H7 Outbound network policy and key vault (v3.0 R13)

**Three egress modes** (`[net] mode`): one decision point in `net.rs`; every client in the process is built from there, and every redirect hop is re-evaluated.

- `strict` refuses hosts that are not on the allowlist; the error string carries the host and the config line to add: `close-core/tests/v300_r13_net_policy.rs::strict_refuses_a_host_that_is_not_allowed_and_says_how_to_allow_it`
- A whitelisted host passes through a real HTTP stub: `...::strict_allows_a_whitelisted_host_through_a_real_http_stub`
- A 302 to a host outside the allowlist is refused (the second hop opens no connection; the stub receives only one request): `...::a_redirect_to_a_host_outside_the_allow_list_is_refused_at_the_hop`
- `log` mode lets the request through and leaves one log line (the query never enters the log): `...::log_mode_lets_the_request_through_and_writes_one_egress_line`
- `off` mode still refuses cloud metadata: `...::off_mode_still_refuses_the_cloud_metadata_address`

**The boundary of this policy (must be read exactly as written)**: it governs only requests issued by **this process** -- the model, `fetch_page`, `web_search`,
URLs handed to it by the browser tools, image generation, auto-update, MCP's HTTP/SSE transport, and page fetching of the embedded workspace.
Child processes started by `run_shell`, hook scripts, the HTTP clients of MCP child processes and plugin sockets **do not go through here**
and are not bound by these three modes. The settings page renders the same sentence from `net::EGRESS_LIMITS`, so the interface never claims more than the code does.

**Key vault**: provider keys move into the system keychain (`keyring` crate: Keychain / Credential Manager /
Secret Service), and `config.toml` keeps only `api_key_ref = "keyring:<id>"`.

- Before migration, a backup `config.toml.bak-<ts>` is made; only that one line is changed, comments are kept: `close-core/src/secrets.rs::tests::a_plaintext_key_is_moved_and_the_value_disappears_from_the_file`
- The save path is uniformly wrapped (`Config::save`), so keys written from the settings page/config/CLI also never land on disk: `close-core/tests/v300_r13_keyring.rs::saving_a_config_with_a_plaintext_key_puts_it_in_the_keychain_and_leaves_a_reference`
- A missing keychain entry is an explicit error (names the ref, points at the settings page), not "no key": `...::a_deleted_keyring_entry_is_a_loud_error_not_a_silent_no_key`
- Migration and reports only ever show the ref, never the value: `...::the_whole_migration_path_never_prints_the_key`
- On a machine without Secret Service (headless Linux), when a keychain that refuses the write is hit: the save still succeeds, but the key stays in the file and an **error is logged**: `...::a_keychain_that_refuses_the_write_leaves_the_plaintext_and_says_so`

**This one also has a one-sentence boundary**: the keychain protects "there is no plaintext key in the file", not "anyone who obtains this user account cannot get the key" --
processes in the same user session can request the keychain. macOS prompts once for authorization; that is the system speaking.

### H8 Three silent failures (v3.0 R13-C)

1. **The example config was missing required tables**: `config.example.toml` gains `kernel/runtime/plugins/providers`;
   `config::tests::every_shipped_example_config_parses_as_a_full_config` walks every `*.example.toml` in the repository
   and really loads them as `Config`; `config::tests::a_config_missing_a_required_table_is_still_an_error` asserts that a missing table is still an error,
   and `load_auto` records the reason in `Config::last_load_error()` (shown as a red bar on the settings page), instead of merely `warn`-ing and silently falling back to defaults.
2. **The approval bar covered the card button**: `#dialogue.approval-open` reserves the height of the bar and scrolls the card above the bar,
   so the card's own "Allow once" button is clickable again. Real-machine geometry assertion: `scripts/smoke.py` scenario 9 `approval-geometry`,
   under both the 1440x900 and 1180x720 windows, the card button center's `elementFromPoint` must hit the button itself, the bottom edge of the card must not press onto the top edge of the bar,
   and **clicking that card button** must really finish the approval.
3. **Closing the window did not quit the process**: `close-app` goes through `on_last_window_closed()` when the last window closes; if a turn is running it first raises "tasks are still running",
   cancelling `show()`s the window back (leaving no windowless process), and confirming or having no task does `app.exit(0)`.
   The QA hook `CLOSE_QA_CLOSE_AFTER_MS` calls the **same function**, so the `ps` evidence corresponds to the X button path.

## 2 What was not done (and why)

### Kernel-level sandbox -- enabled in the default build since v3.2

(2026-12-15 v3.2 update: the earlier statement "the default build only has the in-process allowlist" is out of date.)
The default build now wraps child processes on all three desktop platforms: macOS **Seatbelt** (`sandbox-exec` + self-validating SBPL),
Linux **bwrap -> Landlock** (capability probing falls back in order; Landlock applies the ruleset in `pre_exec`),
Windows **ACL restricted token** (`close-sandbox-runner`). Capability is decided by runtime probing:
`capability()` reports `kernel` only when probing succeeded; `close sandbox show` / `/api/sandbox/status`
report both `runner` and `enforcement` (`full` / `partial`; Windows ACL and Landlock ABI 1-2 are partial).
When probing fails, restricted calls fail closed (`SANDBOX_UNAVAILABLE`) and never quietly run without a sandbox;
the network is not in the sandbox's vocabulary and is still constrained by the egress policy (see the next section). For the per-module comparison see `docs/v3/SANDBOX-APPROVAL.md`.

### Egress control of child processes and plugins -- not done

The H7 policy above belongs to this process. To govern the child processes of `run_shell`, hook scripts, MCP child processes and plugin sockets as well
would require a proxy mode or kernel-level means on each platform (macOS has seatbelt network rules, Linux needs netns/nftables,
Windows needs WFP/AppContainer), each of which must be independently verified to "really block on that platform".
That was not done this round, so it is stated plainly here: **the egress of child processes and plugins is not bound by the three [net] modes**.
Do not read it as "outbound control is already in place".

### Running several steps of code in one call -- not done

Tools are still one call, one execution; there is no REPL / kernel session. "Rewrite -> run -> rewrite" is still multiple turns.
Reason: that needs a persistent execution context and its lifecycle (who cleans up, who times out, what happens to the previous session's variables);
that is a capability extension, not hardening, and stuffing it into this round would leave both jobs half done.

### Multiple instances of the same panel -- not done

Canvas and side chat each have only one instance (one `canvas.json`, one `sidechat.json`).
Multiple instances would require changing the state model: an id per instance, sharded persistence, closing semantics, and "which one gets restored after restart".
That is unrelated to closing out the resource limits and is not done this round.

## 3 Stop line

Hardening stops here.

After this, only point fixes when a **concrete defect** appears: one defect, one test that reproduces it, one commit;
no boundary-less engineering such as "harden everything", "a full checkup" or "tidy this area up while we are at it".
If another hardening round is opened in the future, the starting point is first writing down the concrete failures this round left behind, not listing the checklist all over again.
