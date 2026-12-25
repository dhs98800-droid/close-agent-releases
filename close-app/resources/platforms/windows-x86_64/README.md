# Windows x86_64 runtime resources

Put the **Windows 64-bit** runtime dependencies for this target here:

```text
close-app/resources/platforms/windows-x86_64/
├── python/          # relocatable CPython, must contain python.exe
└── webview2/        # OPTIONAL: MicrosoftEdgeWebView2RuntimeInstallerX64.exe
```

There is no `ollama/` directory: 1.0.120 removed the bundled engine
(`close-gui/src/boot.rs:363-365`) and `build/runtime-manifest.toml` has no entry
with `dest = "ollama"`.

`build.ps1` copies this directory into `close-app/resources/` right before
bundling, so these files end up next to `Close Agent.exe` in the installer.

## How to fill this in

1. Open `build/runtime-manifest.toml`, find the entries with
   `target = "windows-x86_64"`, and replace every `source = "FILL-ME"` with:

   ```toml
   source = "dir:C:/path/to/python"
   # or
   source = "url:https://…/python-windows-x86_64.tar.gz"
   ```

2. Then run:

   ```powershell
   .\build.ps1
   ```

   `build.ps1` prints exactly which entry is still `FILL-ME` and stops.

## Accepted shapes

| resource | required layout |
|---|---|
| `python/` | `python/python.exe` |
| `webview2/` | `webview2/MicrosoftEdgeWebView2RuntimeInstallerX64.exe` |

## Notes

* **WebView2 is optional.** Without it the installer requires the target machine
  to download WebView2 on first run. With it, installs work fully offline.
* Do **not** copy macOS binaries into this directory. The build stages only the
  resources for the selected target, so a stale file here would be silently
  shipped to Windows users.
* Licensing: CPython (PSF-2.0), WebView2 bootstrapper (Microsoft
  redistributable). Record them in `build/runtime-manifest.toml`.
