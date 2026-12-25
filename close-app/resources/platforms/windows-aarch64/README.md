# Windows arm64 runtime resources

Put the **Windows ARM64** runtime dependencies for this target here:

```
platforms/windows-aarch64/
├── python/            relocatable CPython (aarch64), `python.exe` at the top level
├── webview2/          OPTIONAL, offline installers only:
│                      MicrosoftEdgeWebView2RuntimeInstallerARM64.exe
└── cli/               `close.exe`, `close-mcp.exe` (filled by build.ps1)
```

Notes:

* This slot is about native speed, not reachability: an x86_64 build runs on
  ARM64 Windows through emulation. Do not mark it `verified = true` until a
  native build has actually been installed and launched on ARM64 hardware.
* The WebView2 bootstrapper is **per-architecture**. The X64 installer does not
  install on ARM64. The default (online) installer
  (`webviewInstallMode = downloadBootstrapper`) picks the right one by itself,
  so `webview2/` is only needed for an offline package.
* MSVC arm64 build tools are required; a plain x64 Visual Studio install is not
  enough.
