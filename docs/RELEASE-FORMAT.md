# RELEASE FORMAT — Frozen Contract

This file is the single format authority for every release. If an implementation, script or document disagrees with it, this file wins.

## Repository and URL

- Repository: `dhs98800-droid/close-agent-releases` (public releases only, no source code).
- Single manifest URL: `https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json`
- The same repository is written in `docs/release-format.toml` (`[repo]`), `close-core/src/update/` defaults and `.github/workflows/release.yml` (`--repo`); `scripts/check-release-config.py` verifies all four agree.

## Tags

- Format: `v<MAJOR>.<MINOR>.<PATCH>` (for example `v4.5.0`), no build metadata.
- `latest` is ordered by publish time, not version number. Re-publishing an older release must mark it Pre-release.

## Asset names (fixed, no aliases)

Manual installers (`bundle_output` in `build/targets.toml`):

| Platform key | File name |
|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.dmg` |
| `macos-x86_64` | `Close-Agent-<version>-macos-x86_64.dmg` |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64-setup.exe` |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64.AppImage` |

Auto-update units (the updater only accepts the three kinds in `close-core/src/update/manifest.rs KINDS`; `scripts/release-manifest.py` deliberately skips `.dmg`, `.exe` and `.deb`):

| Platform key | File name | Kind | Produced by |
|---|---|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.zip` (contains `Close Agent.app/`) | `app-bundle-zip` | `scripts/build-macos-dmg.sh` calls `scripts/package-macos-app-zip.sh` next to the DMG |
| `macos-x86_64` | `Close-Agent-<version>-macos-x86_64.zip` | `app-bundle-zip` | same script for x86_64 builds |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64.zip` | `portable-zip` | none yet: `build.ps1` produces only the manual NSIS `.exe` |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64.AppImage` | `appimage` | `scripts/build-linux-packages.sh` verifies it; Linux target is `verified = false` and not published |

`latest.json` must be uploaded in the same release as the packages.

## latest.json shape

```json
{
  "version": "4.5.0",
  "published_at": "2026-12-26T14:00:00Z",
  "notes_url": "https://github.com/dhs98800-droid/close-agent-releases/releases/tag/v4.5.0",
  "platforms": {
    "macos-aarch64": {
      "url": "https://github.com/dhs98800-droid/close-agent-releases/releases/download/v4.5.0/Close-Agent-4.5.0-macos-aarch64.zip",
      "sha256": "64 lowercase hex characters",
      "size": 90000000,
      "kind": "app-bundle-zip"
    }
  }
}
```

Hard rules:
1. `version` equals the tag without `v`.
2. `sha256` matches the uploaded file byte for byte and is computed at publish time.
3. `url` is an absolute https URL of that release, never a `latest` redirect.
4. `size` is in bytes.
5. `kind` is one of the auto-update unit values above (`dmg`, `exe` and `deb` are not kinds).
6. Clients only accept platform keys present in `platforms`; a missing platform means auto-update is unsupported there.

## Release order

1. Build artifacts (for macOS: `bash build.sh --target macos-aarch64 --with-dmg`, which produces both the DMG and the app-bundle ZIP), then run `python3 scripts/release-manifest.py --dist dist --version X.Y.Z --repo dhs98800-droid/close-agent-releases` to generate `latest.json`.
2. Create the release and tag.
3. Upload platform packages.
4. Upload `latest.json` last.
5. Verify the URL, version and sha256 values.
6. Mark old releases Pre-release or remove them.

## Prohibited

- Renaming an uploaded asset (clients match the fixed table).
- Putting source code in the releases repository.
- Hard-coding tokens in files.
- Editing a published asset without updating `latest.json`.
