Close Agent @VERSION@ - Windows x86_64 command line
============================================================

Contents
--------
  close.exe       the close CLI and terminal UI (TUI)
  close-mcp.exe   Model Context Protocol companion executable
  install.ps1     copies both binaries to a per-user folder and adds it to PATH
  LICENSE         license text
  build-info.json version, target triple and source revision

Requirements
------------
  Windows 10 or later, x86_64. This build targets x86_64-pc-windows-gnu
  (MinGW-w64), so it needs no Visual C++ redistributable: it links against
  the C runtime that ships with Windows itself. The desktop GUI is an
  optional front end and is not bundled here; the CLI/TUI work without it.
  close app launches close-app.exe when it is on PATH or CLOSE_APP_BIN
  points at it.

Install
-------
  PowerShell:
    powershell -ExecutionPolicy Bypass -File .\install.ps1
  or copy close.exe to any directory on PATH.

Verify (in a new terminal):
    close.exe --version
    close.exe doctor

Uninstall
---------
  Remove the directory (default %LOCALAPPDATA%\Programs\close-agent) from
  PATH and delete it. Configuration under %USERPROFILE%\.close-code and data
  under %LOCALAPPDATA%\Close are kept.

Package metadata
----------------
  version: @VERSION@
  target: @TRIPLE@
  source revision: @GIT_HASH@
