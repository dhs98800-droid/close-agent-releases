# Terminal <-> icon: Close's dual-entry plan (CLI-first)

> One-sentence goal: **typing `close` in a terminal can only be the CLI; double-clicking the icon can only be the GUI; there is no "guessing" between the two.**
> This document is the design and implementation plan; P0 landed in 1.1.10, and 4.0.2 completed the P1 `close doctor` and the P2 shell completion (status table in section 12). The "current state" in section 1 keeps the measured record of the 1.1.9 baseline as design background.

---

## 1. Current state (measured, not inferred)

| # | Fact | Evidence |
|---|---|---|
| 1 | GUI and CLI are already **two independent binaries** | `Contents/MacOS/close-app` (27M, Tauri) and `Contents/Resources/close-cli/close` (18.6M); `CFBundleExecutable = close-app` |
| 2 | The GUI binary **parses no arguments at all** | `close-app/src/main.rs:43-48` only has `close_app_lib::run()` (:48); the file has no argv handling anywhere -- whatever you pass, it opens a window |
| 3 | `close` **is not on PATH** | Zero `ln -s` / `/usr/local/bin` in the repo's `build.sh` / `scripts/*`; users can only type the full path |
| 4 | **Any parse failure falls into the TUI** | `close-cli/src/main.rs:307`: `Err(_) => return tui::run_tui()` |
| 5 | So on a non-TTY you get an unrelated error | `close modles </dev/null` -> `Error: Device not configured (os error 6)`, exit **1**; clap's already-written "unrecognized subcommand" is discarded |
| 6 | A bare `close` enters the full-screen TUI on a real TTY | pty measurement outputs `ESC[?1049h` (alternate screen), no exit before being killed |
| 7 | The packaged CLI version number lags | `Resources/close-cli/close --version` -> **close 1.1.7**, while the app is 1.1.9 (`build.sh:410` built the CLI, but 1.1.9 only re-bundled) |
| 8 | No single-instance constraint | `grep single_instance close-app/` zero hits; two launches give two windows |
| 9 | No CLI integration tests | No `tests/` under `close-cli/`; no `assert_cmd` anywhere in the repo |

**Conclusion**: architecturally they are already separate (fact 1); what is missing is the **entry convention** (fact 3) and **one fallback for an error** (fact 4).
The question now is not "should we split", but "connect the two already-split pieces with one explicit rule".

---

## 2. Invariants (each one can be proven by a test)

- **I1** Running any `close ...` in a terminal **never** creates a GUI process.
- **I2** Double-clicking the icon / launching the `.app` via LaunchServices **never** creates a CLI process and never prints to stdout.
- **I3** Misspelled command or unknown flag: stderr shows clap's original message + `exit 2`, and **no full-screen interface is entered**.
- **I4** Bare `close`: TTY -> interactive interface (reuse the existing TUI); non-TTY -> three-line explanation + `exit 2`.
- **I5** After installation `close` is on PATH; no absolute path, no `cd` needed.
- **I6** Launching again while the GUI is already running focuses the existing window and does not open a second one (does not hold today, see fact 8).
- **I7** `close --version` matches the app version (does not hold today, see fact 7).

I1/I2 are guaranteed by **entry separation**, not by runtime sniffing -- for the reason see section 3.

---

## 3. Option selection

| Option | Approach | Reliability | Cross-platform | Upgrade safety | Cost |
|---|---|---|---|---|---|
| **A. Single binary + sniffing** | The `close` symlink points at `close-app` and decides by `argv[0]` / `isatty` / arguments | Low. On Windows a same-named `.exe`, `cmd` shims and IDE built-in terminals all mislead | Poor | Poor | Medium |
| **B. Two binaries + PATH launcher** (recommended) | GUI stays `close-app`; add a `close` launcher -> the CLI inside the bundle | High, unambiguous | Good | Good (path unchanged, replacing it takes effect immediately) | Low |
| **C. Forward everything to the GUI** | `close ask ...` handed to the GUI over IPC | Low: the CLI becomes a client of the GUI, all headless scenarios die | Poor | -- | High |

**Choose B.** The reason is not "simplicity" but that it **does not guess**:

- A's core flaw is the same class as the bug we have now -- treating "parse failure" as "launch intent". Changing the sniffing dimension (`isatty`) only changes what gets guessed; in SSH, CI, `| tee` and IDE terminals `isatty` lies.
- In B the GUI and the CLI are **two files**; which one is invoked is decided by the path, and the operating system does the deciding for us. Double-click goes through LaunchServices (`close-app`), the terminal goes through PATH (`close`); the two paths are physically isolated.
- The command is an independent program on PATH, the desktop app is another thing; a terminal command never opens the app.

---

## 4. Layout

```
/Applications/Close Agent.app/
|-- Contents/MacOS/close-app                      <- the only GUI entry point (icon / open -a)
`-- Contents/Resources/close-cli/
    |-- close                                     <- the real CLI (18.6M)
    `-- install.json                              <- new: {"app":"/Applications/Close Agent.app","version":"1.1.9"}

~/.local/bin/close                                <- new: 10-line launcher (on PATH)
        | exec
        `--> Contents/Resources/close-cli/close "$@"
```

Launcher (prototype already proven, see section 9):

```sh
#!/bin/sh
set -eu
APP="${CLOSE_APP_PATH:-}"
if [ -z "$APP" ]; then
  for c in "/Applications/Close Agent.app" "$HOME/Applications/Close Agent.app"; do
    if [ -x "$c/Contents/Resources/close-cli/close" ]; then APP="$c"; break; fi
  done
fi
if [ -z "$APP" ]; then
  printf 'close: Close Agent.app not found.\n  install to /Applications, or set CLOSE_APP_PATH=<path to .app>\n' >&2
  exit 127
fi
exec "$APP/Contents/Resources/close-cli/close" "$@"
```

**Why a script instead of a bare symlink**: once the app is moved/renamed the symlink breaks immediately; the script can resolve in the order `install.json` -> `/Applications` -> `$HOME/Applications`, and be repaired with one command in `close doctor`. **Why not `/usr/local/bin`**: that needs sudo, and we require "works right after install, no admin prompt".

Per-platform landing:

| Platform | How the CLI is exposed | GUI entry | PATH injection |
|---|---|---|---|
| macOS | `~/.local/bin/close` script | `close-app` (LaunchServices) | On first launch writes a marker block to `~/.zprofile` (`# >>> close >>>`) |
| Linux | `/usr/lib/close-agent/close-cli/close` in the deb + `/usr/bin/close` symlink | `.desktop` -> `/usr/bin/close-agent` | Not needed (`/usr/bin` is already on PATH) |
| Windows | `%LOCALAPPDATA%\Close\bin\close.exe` (copied on install) | `Close Agent.exe` | Append to `HKCU\Environment\Path` (user level, no admin) |

---

## 5. Decision table (implement exactly per this table; no third behavior is allowed)

| Entry | Args | stdin | Behavior | Exit code |
|---|---|---|---|---|
| `close-app` (icon / `open -a`) | any | -- | GUI | -- |
| `close` | none | TTY | interactive interface (TUI) | 0 |
| `close` | none | not a TTY | three lines: missing subcommand / use `close --help` / for the interactive interface run directly | 2 |
| `close` | valid subcommand | any | execute | 0 (for failures see CLI-STYLE exit codes) |
| `close` | `--help` / `--version` | any | standard output | 0 |
| `close` | unknown subcommand / unknown flag / invalid value | any | clap's original text to stderr | 2 |
| `close app` (alias `gui`) | -- | any | the **only** path allowed to start the GUI from a terminal; focuses if already running | 0 |

`close app` is an explicit intent and does not violate I1 -- I1 is about "typing a command opens a window as a side effect".

---

## 6. Code changes

### 6.1 `close-cli/src/main.rs:13-16` -- make the subcommand optional

```rust
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,   // a bare invocation is no longer a "parse error"
}
```

### 6.2 `close-cli/src/main.rs:299-308` -- classified fallback (the core fix)

```rust
let cli = match Cli::try_parse() {
    Ok(cli) => cli,
    Err(e) => {
        use clap::error::ErrorKind::*;
        match e.kind() {
            DisplayHelp | DisplayVersion => { e.print().ok(); return Ok(()); }
            _ => { e.print().ok(); std::process::exit(2); }   // I3
        }
    }
};
let Some(cmd) = cli.command else {
    use std::io::IsTerminal;   // Rust >= 1.70; for older toolchains use the already-depended crossterm::tty::IsTty, also zero new dependencies
    if std::io::stdin().is_terminal() { return tui::run_tui(); }
    eprintln!("close: no subcommand\n  close --help\n  for the interactive interface run close directly in a terminal");
    std::process::exit(2);                                    // I4
};
match cmd { /* as before */ }
```

### 6.3 Add `Command::App` (`close app` / `close gui`)

```rust
/// Open or focus the desktop app
#[command(name = "app", alias = "gui")]
App,
```

Implementation: read the `app` field of `install.json` -> on macOS `open -a <app>`; on Windows/Linux spawn `close-app` directly. If it cannot be read, resolve in the order of section 4 (from 4.0.2 `~/.config/close/launcher.json` is also read); if that still fails, three-line hint + `exit 1` (4.0.2 unified this with `CLI-STYLE` section 6, returning `5` to upstream failures).

### 6.4 `close-app` -- single instance (I6)

Introduce `tauri-plugin-single-instance`, with the callback focusing the existing window. This is the only change that needs a new dependency; `Cargo.lock` will change.

### 6.5 Version consistency (I7)

After `build.sh:410`, write the `close-cli` version into `install.json`, and make `--version` read the same source (or reuse `CORE_VERSION` directly). **Also fixes fact 7**: in the 1.1.9 bundle the CLI was still 1.1.7.

---

## 7. Install / upgrade / uninstall

**Install**: on first GUI launch check whether `~/.local/bin/close` exists -> if not, create it silently (script + `chmod 755`), and append the marker block to `~/.zprofile`; then show one dismissible notice in the interface: "you can now type `close` in a terminal". No admin prompt.

**Upgrade**: the `.app` path is unchanged -> the launcher needs no change and automatically points at the new CLI; the `version` in `install.json` updates with the bundle, for `close doctor` to compare.

**Uninstall**: delete `~/.local/bin/close` and the marker block in `~/.zprofile` (the GUI uninstall flow calls the same function to avoid leftovers).

**`close doctor`** (new, P1): reports three things at once -- whether the launcher is on PATH, the resolved app path and version, and whether the CLI version matches the app; each with a "next command".

---

## 8. Test matrix

Automated (`close-cli/tests/launch_contract.rs`, zero new dependencies, using cargo's built-in `env!("CARGO_BIN_EXE_close")`):

| Case | Assertion |
|---|---|
| `close modles` | exit 2; stderr contains `unrecognized subcommand`; **does not** contain `os error 6` |
| `close --badflag` | exit 2; stderr contains `unexpected argument` |
| `close` + stdin `/dev/null` | exit 2; stderr contains `no subcommand` |
| `close --help` | exit 0; stdout contains `Usage` |
| `close --version` | exit 0; version == `CORE_VERSION` |

The TTY branch is covered by one script test written with Python `pty` (`scripts/tests/test-launch-pty.py`): a bare `close` must produce `ESC[?1049h`; `close --help` in a pty must **not** produce that sequence (to prevent help from being stuffed into the TUI again later).

Manual (one-time):

1. Double-click the icon -> only a window, no output in the terminal.
2. `close ask "hi"` in a terminal -> only text, no window appears (`pgrep -f close-app` unchanged before and after).
3. `close app` in a terminal -> focuses the existing window.
4. `close modles` -> a readable clap message, exit code `echo $?` = 2.
5. Open a new terminal (not sourced) -> `which close` hits, `close --version` == app version.

---

## 9. Prototype verification already done

Launcher placed at `/tmp/close-launch/close`, pointing at the installed 1.1.9:

```
$ which close                 -> /tmp/close-launch/close
$ close --version             -> close 1.1.7        (fact 7 reproduced)
$ close modles </dev/null     -> exit 1, "Device not configured (os error 6)"   (facts 4/5 reproduced)
$ script -q /dev/null close   -> ESC[?1049h (enters the TUI)                     (fact 6 reproduced)
```

That is: **the entry plan itself works**; all three defects are CLI-internal logic, unrelated to the launcher -- fixing section 6.2 is enough.

---

## 10. Phases

| Phase | Content | Acceptance |
|---|---|---|
| **P0** (must be finished in this version) | sections 6.1/6.2/6.3/6.5 + macOS launcher + 5 `launch_contract` tests + pty script | I1-I5, I7 all green; `close modles` no longer produces `os error 6` |
| **P1** | Windows/Linux PATH landing, `close doctor`, single instance (I6) | manual checklists on all three platforms pass |
| **P2** | `close upgrade` (self-update), shell completion (zsh/bash/fish) | `close <TAB>` in completion lists all subcommands |

No release until P0 is done: with today's "a terminal command falls into the TUI", any user who mistypes one character hits it.

---

## 11. Risks and open questions

- **An upgrade may not rebuild the CLI** (fact 7 is the instance). P0 must make the packaging flow assert the CLI version, otherwise the next release will again ship a CLI with a mismatched version number.
- **After the Windows PATH change a new terminal is needed** -- state this in the docs and hint it in `doctor`.
- **Deferred (cannot be verified on this machine)**: the focus behavior of `open -a` when the app is already running, the resource-path relationship between a copied `close.exe` and the GUI on Windows, the possibility that `/usr/bin/close` conflicts with an existing `close` command in some Linux distributions (check with `dpkg -S /usr/bin/close` in the deb). These need real machines/installers on the respective platforms and do not block "zero todos in the source tree".
- **Decided (see section 12)**: launcher installation uses "silent + reversible"; `CLOSE_NO_PATH_INSTALL=1` turns it off entirely.

## 12. Implementation status (P0 landed, 1.1.10)

The "silent or ask once" question in section 11 was implemented as **silent + reversible**: `CLOSE_NO_PATH_INSTALL=1` turns it off entirely,
and `launcher::uninstall_from` restores the profile byte for byte.

The "byte for byte" mechanism: at install time the number of newlines added for the insertion is recorded on a line inside the block
(`# close-install: separator-newlines=N`), and on uninstall that many are removed again. The first version guessed
(`while ends_with("\n\n") { pop() }`), and for two profile shapes -- "the file does not end with a newline" and "the file ends with blank lines" --
it gave back one newline too few -- the second review found it with 6 shapes, and now all 6 round-trip identically (`v119_launcher_contract.rs`).
Old blocks without that record line (they exist only during this round's development and were never released) are treated as having added 1 newline.

Two disk writes were also changed: `write_text` now does **temp file + rename** (a crash midway never leaves a truncated
`.zprofile`), and it **writes through symlinks** (dotfiles are often symlinks into a dotfiles repo; a direct rename
would replace the link with a regular file).

| Item | Location | Status |
|---|---|---|
| Subcommand optional | `close-cli/src/main.rs:19` | Done |
| Classified fallback (core fix) | `close-cli/src/main.rs:306-336` | Done: `DisplayHelp/Version` -> 0, everything else -> 2; bare invocation branches on stdin |
| `close app` / `alias gui` | `close-cli/src/main.rs:26`, `:421`, `:465` | Done: `CLOSE_APP_PATH` -> install.json -> the bundle containing the binary itself -> `/Applications` -> `~/Applications`; macOS goes through `open -a` |
| Version consistency | `build.sh:419-443` | Done: writes `install.json`; manifest compared against `CORE_VERSION`; when the host can run the binary it is compared via `--version` too |
| macOS launcher | `scripts/close-launcher.sh` (embedded by `close-core/src/launcher.rs:18` via `include_str!`) | Done |
| First install + PATH | `close-core/src/launcher.rs:75`, `:151`; call site `close-app/src/lib.rs:23` | Done: idempotent; only writes `~/.local/bin/close` and the marker block of `~/.zprofile` |
| Uninstall | `close-core/src/launcher.rs:101` | `uninstall_from` done and tested; deferred: no GUI uninstall button (on macOS dragging the .app to the Trash does not run in-program code; the uninstaller needs separate installer logic, outside the source tree). |
| Contract tests | `close-cli/tests/launch_contract.rs` (5 tests) | Done |
| Launcher contract tests | `close-core/tests/v119_launcher_contract.rs` (8 tests) + 3 unit tests in `launcher.rs` | Done: includes round-trip restoration of 6 profile shapes and write-through of symlinks |
| TTY branch | `scripts/tests/test-launch-pty.py` | Done (enters the TUI / help does not enter the TUI) |
| Single-instance plugin (I6) | -- | **Deferred** (on macOS the LaunchServices semantics of `open -a` already give single-instance behavior, measured 1->1; the cross-platform plugin needs the new `tauri-plugin-single-instance` dependency and real packaging tests on three platforms, outside what can be verified in the source tree on this machine). |
| Windows / Linux PATH | `close-core/src/launcher.rs` + each platform's installer | **Deferred** (Linux deb `/usr/bin/close` and Windows `%LOCALAPPDATA%\Close\bin` belong to the installer/packaging step; this machine is macOS only and cannot measure them, and the source tree does not add unverified platform branches). |
| `close doctor` | `close-cli/src/doctor.rs`, `main.rs` | **Done (4.0.2)**: `close doctor [--json]` reports the CLI/app version, bundle resolution, `~/.local/bin/close`, PATH, `.zprofile` and launcher.json, each with a next command; covered by `close-cli/tests/v402_todo_zero_cli.rs`. |
| shell completion | `close-cli/src/completions.rs`, `main.rs` | **Done (4.0.2)**: `close completions bash|zsh|fish` generates scripts from the clap command tree; tests in `v402_todo_zero_cli.rs`. |
