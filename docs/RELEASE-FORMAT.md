# RELEASE FORMAT — Frozen Contract

This file is the single format authority for every release. If an implementation, script or document disagrees with it, this file wins.

## Repository and URL

- Repository: `dhs98800-droid/close-agent-releases`. The repository carries both halves of the project: the source tree on `main` (every release tag points at the source commit its delivery was built from, and `Close-Agent-<version>-Source-<version>.zip` is that tree) and the public release channel (GitHub Releases with the manual installers, the auto-update units, the source ZIP, `latest.json`, `SHA256SUMS.txt` and `FILE-SIZES.txt`).
- Single manifest URL: `https://github.com/dhs98800-droid/close-agent-releases/releases/latest/download/latest.json`
- The same repository is written in `docs/release-format.toml` (`[repo]`), `close-core/src/update/` defaults and `.github/workflows/release.yml` (`--repo`); `scripts/check-release-config.py` verifies all four agree.

## Tags

- Format: `v<MAJOR>.<MINOR>.<PATCH>` (for example `v5.0.0`), no build metadata.
- `latest` is ordered by publish time, not version number. Re-publishing an older release must mark it Pre-release.

## Asset names (fixed, no aliases)

Manual installers (`bundle_output` in `build/targets.toml`):

| Platform key | File name |
|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.dmg` |
| `macos-x86_64` | `Close-Agent-<version>-macos-x86_64.dmg` |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64-setup.exe` |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64.AppImage` |

Auto-update units (the updater accepts the kinds in `close-core/src/update/manifest.rs KINDS`; `scripts/release-manifest.py` deliberately skips `.dmg`, installer `.exe` and `.deb`):

| Platform key | File name | Kind | Produced by |
|---|---|---|---|
| `macos-aarch64` | `Close-Agent-<version>-macos-aarch64.zip` (contains `Close Agent.app/`) | `app-bundle-zip` | `scripts/build-macos-dmg.sh` calls `scripts/package-macos-app-zip.sh` next to the DMG |
| `linux-x86_64` | `Close-Agent-<version>-linux-x86_64-cli` | `executable` | `scripts/build-cross-cli.sh linux-x86_64` (cargo-zigbuild + zig cc) |
| `windows-x86_64` | `Close-Agent-<version>-windows-x64-cli.exe` | `executable` | `scripts/build-cross-cli.sh windows-x86_64` (cargo-zigbuild + zig cc) |
| `linux` / `windows` / `macos` (family) | `Close-Agent-<version>-<os>.zip` | `portable-zip` | optional archive for any architecture of that OS |
| `generic` / `portable` / `any` / `all` | e.g. `Close-Agent-<version>-generic.zip` | `portable-zip` (or `executable`) | optional archive for any platform without an exact or family entry |

v5.0.0 opens auto-update to every platform. Lookup order in `close-core/src/update/state.rs` (`resolve_platform_key`): the exact `platform_key()` first, then the running OS family (`macos`, `windows`, `linux` — used by an unknown architecture of a known OS), then a generic key (`generic`, `portable`, `any`, `all`). An unknown OS never borrows another OS's family entry; it can only resolve to a generic key. Any platform key is accepted by manifest validation: there is no hard-coded platform list.

`latest.json` must be uploaded in the same release as the packages.

## latest.json shape

```json
{
  "version": "5.0.0",
  "published_at": "2026-12-26T14:00:00Z",
  "notes_url": "https://github.com/dhs98800-droid/close-agent-releases/releases/tag/v5.0.0",
  "platforms": {
    "macos-aarch64": {
      "url": "https://github.com/dhs98800-droid/close-agent-releases/releases/download/v5.0.0/Close-Agent-5.0.0-macos-aarch64.zip",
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
5. `kind` is one of `app-bundle-zip`, `portable-zip`, `appimage`, `executable` (`dmg`, installer `exe` and `deb` are not kinds).
6. Clients resolve their serving entry from `platforms` by exact key, then OS family, then generic key; only when none matches is auto-update unsupported there.

## Release order

1. Build artifacts (for macOS: `bash build.sh --target macos-aarch64 --with-dmg`, which produces both the DMG and the app-bundle ZIP), then run `python3 scripts/release-manifest.py --dist dist --version X.Y.Z --repo dhs98800-droid/close-agent-releases` to generate `latest.json`.
2. Create the release and tag.
3. Upload platform packages.
4. Upload `latest.json` last.
5. Verify the URL, version and sha256 values.
6. Mark old releases Pre-release or remove them.

## Prohibited

- Renaming an uploaded asset (clients match the fixed table).
- Publishing a release asset outside the agreed set (manual installers, auto-update units, the source ZIP, `latest.json`, `SHA256SUMS.txt`, `FILE-SIZES.txt`); `source-verify.json` and raw build/QA logs stay in the delivery directory, not in the release.
- Hard-coding tokens in files.
- Editing a published asset without updating `latest.json`.
