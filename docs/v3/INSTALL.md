# Close Agent installation notes

> Applies to the 4.3.x delivery; the version number is whatever `close --version` reports.

## Install

1. Open `Close-Agent-<ver>-macOS-arm64.dmg` and drag **Close Agent** into `/Applications`.
2. If the system blocks the first launch ("cannot verify the developer"), go to **System Settings -> Privacy & Security** and click "Open Anyway".
3. On first launch a dialog appears once: "wants to use confidential information stored in your keychain"; click **Allow** (or "Always Allow").

## About "not authorized" (important)

A keychain entry records "which program may read it", and the credential is the **program signature**. This version is ad-hoc signed,
so:

- **First install**: the system asks once; allow it;
- **Every reinstall**: the signature changed, so the system **asks again**; this is inherent to ad-hoc signing, not a fault;
- If the settings page shows "N models' keys cannot be read from the keychain - not authorized", click "Retry keychain" on that row and allow;
- If the entry no longer exists, refill it with "Re-enter"; or temporarily switch to plaintext (written to `config.toml`; can be switched back to the keychain at any time).

**The only permanent fix**: sign properly with a Developer ID and notarize. Then reinstalls no longer need re-authorization.

## Where data and config live

- Config: `~/.close-code/config.toml` (keys reference the keychain as `api_key_ref`; if you chose plaintext, they are in this file)
- Data: `~/.local/share/close/` (session database `close.db`, undo snapshots `close_journal/`, attachments, logs)
- Logs: `~/.local/share/close/logs/close-app.log` (rotates at 8MB, keeps one previous generation)

## Uninstall and rollback

Uninstall:
```
osascript -e 'quit app "Close Agent"'
rm -rf "/Applications/Close Agent.app"
```
Data and config are not deleted; to remove them completely, delete `~/.close-code` and `~/.local/share/close` as well.

Roll back to the previous version: quit the app -> drag the previous version's DMG into `/Applications` again.
**After a rollback the keychain asks again** (signature change).

## Known limitations

> This section is the statement of record. The sentence "only macOS has a real sandbox" in the "known limitations" of `CHANGELOG-3.0.0.md` does not match the code:
> the published record is not rewritten; the correct version is below (all three code citations are written in the bullet).

- **The default build has the kernel-level sandbox (all three platforms are in the default build).** macOS uses **Seatbelt**
  (`sandbox-exec` + self-validating SBPL profile); Linux probes capabilities in the order **bwrap -> Landlock**
  (Landlock applies the ruleset in the child process's `pre_exec`; ABI 1-2 is honestly labeled `partial`, ABI >= 3 is `full`);
  Windows uses an **ACL restricted token** (`WRITE_RESTRICTED` token + capability SID, executed by `close-sandbox-runner`,
  honestly labeled `partial`). Platform differences live only in `cfg(target_os)` branches and runtime probing; there is no longer a default-off
  `platform-native` platform backend feature (the name is now used only for optional PTY). `close sandbox show`,
  `GET /api/sandbox/status` and the settings page show `capability: kernel` and `runner` / `enforcement`;
  when this machine probes no backend at all, it reports `policy-only` and **fails closed** (`SANDBOX_UNAVAILABLE`),
  and never quietly runs without a sandbox. The `partial` boundary on Windows / older Landlock and SSH remote sandboxing are in
  `docs/v3/SANDBOX-APPROVAL.md`. (2026-12-15 v3.2 correction: the earlier statement "no kernel-level sandbox on any platform" is out of date.)
- Approval waiting has a server-side cap (`approval_timeout_secs`, default 600 seconds); when it is reached an explicit timeout result is returned and it never hangs forever.
- The protocol layer (`close-app-server`) is connected to the GUI: `/api/events` and commands negotiate through it, and `close attach` can connect to a running app.
- Reconnect/event replay is kept only in the turn ring of the current process; connecting to it again after restarting the app gives `unknown_turn`, and a new conversation must be started.
- The session search entry (GUI search box / `close session search`) does FTS5 full-text search (trigram) over session titles and message bodies; results carry grouped snippets, highlighting and `message_id` jumps, and `close session show <id> --at <message_id>` opens the matched context; short queries or FTS syntax characters fall back to literal LIKE, and a missing/old index is rebuilt automatically or explicitly reports degradation.
- **Close** mode is still Beta: `close item dispatch` needs the desktop app running; the CLI process itself does not host the agent.
- The full roadmap and good first issue list are in the root `README.md`'s "Known limitations and roadmap" and `docs/CAPABILITY-MATRIX.md`; governance and trademark rules are in `GOVERNANCE.md`, `TRADEMARK.md`.
