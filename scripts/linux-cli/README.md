# Close Agent @VERSION@ - Linux command line (@ARCH@)

Standalone build of the Close Agent CLI/TUI for glibc Linux on @ARCH@.

## Contents

- `close` - the `close` CLI and terminal UI (TUI)
- `close-mcp` - the Model Context Protocol companion executable
- `install.sh` / `uninstall.sh` - installer and uninstaller
- `LICENSE` - license text
- `build-info.json` - version, target triple and source revision

## Requirements

- Linux with glibc (x86_64 or aarch64, matching this package)
- A terminal for the TUI; `close --help` lists every non-interactive command
- Optional: `python3` on PATH for the Python execution tool
- The desktop GUI is an optional front end and is not bundled here. The
  CLI/TUI work without it; `close app` launches `close-app` when it is
  installed on PATH or `CLOSE_APP_BIN` points at it.

## Install

```sh
sh install.sh
```

This copies the binaries to `/opt/close-agent` and links
`/usr/local/bin/close` and `/usr/local/bin/close-mcp`. Without root:

```sh
PREFIX="$HOME/.local/share/close-agent" BINDIR="$HOME/.local/bin" sh install.sh
```

Verify:

```sh
close --version
close doctor
```

## Uninstall

```sh
sh install.sh --uninstall
```

or `sh uninstall.sh`. Configuration under `~/.close-code` and data under
`~/.local/share/close` are kept.

## Package metadata

- version: @VERSION@
- target: @TRIPLE@
- source revision: @GIT_HASH@
