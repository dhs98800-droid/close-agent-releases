<#
.SYNOPSIS
  Close Agent 1.0.79 - unified build entry point (Windows).

.DESCRIPTION
  One source ZIP builds every supported target. This script detects the host,
  reads build\targets.toml and build\runtime-manifest.toml, stages the right
  runtime resources, builds the CLI + MCP, and bundles the installer.

  .\build.ps1                        # build for this machine
  .\build.ps1 -Target windows-x86_64
  .\build.ps1 -Check                 # validate prerequisites only
  .\build.ps1 -SkipBundle            # compile only, no installer

  On macOS / Linux use build.sh instead.

  ============================================================================
  DEPENDENCIES YOU MUST FILL IN
  ============================================================================
  Rust crates are fetched by Cargo (Cargo.toml / Cargo.lock).
  The BUILD TOOLCHAIN must already be installed:
    * Rust stable (rustup)   https://rustup.rs      (MSVC toolchain required)
    * Visual Studio Build Tools with the "Desktop development with C++"
      workload, or the MSVC linker
    * cargo-tauri 2.x        cargo install tauri-cli --version '^2'

  The APP RUNTIME resources (python, webview2) are NOT in this ZIP, and there is
  no inference engine to bundle either (removed in 1.0.120).
  Fill them in build\runtime-manifest.toml: every entry with
  source = "FILL-ME" must be replaced. This script names each missing entry and
  stops BEFORE compiling anything.
#>
[CmdletBinding()]
param(
    [string]$Target = "",
    [switch]$Check,
    [switch]$SkipBundle,
    # v1.0.98 (audit P1-2): parity with `CLOSE_REQUIRE_PINNED=1` in build.sh.
    # A production release must not ship an unpinned third-party binary.
    [switch]$Strict,
    # v1.0.98 (audit P0-1): same gate as `--allow-unverified` in build.sh.
    [switch]$AllowUnverified
)

$ErrorActionPreference = "Stop"
Set-Location -LiteralPath $PSScriptRoot

function Say  ($m) { Write-Host $m }
function Step ($m) { Write-Host "`n==> $m" -ForegroundColor Green }
function Warn ($m) { Write-Host "warn: $m" -ForegroundColor Yellow }
function Die  ($m) { Write-Host "`nERROR: $m" -ForegroundColor Red; exit 1 }

$Root      = $PSScriptRoot
$AppName   = "Close Agent"
$Targets   = Join-Path $Root "build\targets.toml"
$Manifest  = Join-Path $Root "build\runtime-manifest.toml"
$Res       = Join-Path $Root "close-app\resources"

$cargoToml = Get-Content (Join-Path $Root "Cargo.toml") -Raw
if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') { $Version = $Matches[1] } else { Die "cannot read version from Cargo.toml" }

# ---------------------------------------------------------------- host detect
$HostOs = if ($IsWindows -or $env:OS -eq "Windows_NT") { "windows" }
          elseif ($IsMacOS) { "macos" } else { "linux" }
$HostArch = switch ($env:PROCESSOR_ARCHITECTURE) {
    "AMD64" { "x86_64" }
    "ARM64" { "aarch64" }
    default { "x86_64" }
}

if ([string]::IsNullOrWhiteSpace($Target)) { $Target = "$HostOs-$HostArch" }

if (-not (Test-Path -LiteralPath $Targets)) { Die "missing $Targets" }
$targetsText = Get-Content -LiteralPath $Targets -Raw
if ($targetsText -notmatch "id\s*=\s*`"$([regex]::Escape($Target))`"") {
    Die "target '$Target' is not declared in build\targets.toml"
}

# ------------------------------------------------------------- verified gate
# Parity with build.sh. An unverified target declares no platform-specific
# resources, so it would bundle an app with no runtime and only fail after
# install - indistinguishable from a good build at build time.
$TargetVerified = $false
$blocksV = [regex]::Matches($targetsText, '(?s)\[\[target\]\](.*?)(?=\[\[target\]\]|\z)')
foreach ($b in $blocksV) {
    $body = $b.Groups[1].Value
    if ($body -match 'id\s*=\s*"([^"]+)"' -and $Matches[1] -eq $Target) {
        if ($body -match 'verified\s*=\s*true') { $TargetVerified = $true }
    }
}
if (-not $TargetVerified) {
    if ($AllowUnverified) {
        Warn "target $Target is marked verified = false in build\targets.toml; building anyway (-AllowUnverified)"
    } elseif ($Check) {
        # v3.0.6 (BLD-009): parity with build.sh. -Check answers "what do I still
        # need for this target?" and compiles nothing, so refusing it made the one
        # safe mode useless for exactly the targets that need it.
        Warn "target $Target is verified = false; checking prerequisites only (nothing will be built)"
    } else {
        Die "target $Target is marked verified = false in build\targets.toml.`n       Nothing in build\runtime-manifest.toml is pinned for it, so the bundle`n       would ship WITHOUT its runtime and only fail after install.`n       Complete a real build + install test first, then set verified = true.`n       To build it anyway: -AllowUnverified"
    }
}

# v1.1.3 (task D): triple / kind / runtime_dir come from build/targets.toml, the
# same fields build.sh reads through its `target_field` helper. Before this each
# script carried its own id -> triple map, so adding a target in one place built
# the wrong triple from the other.
$Triple = ""
$TargetKind = "tauri"
$RuntimeRel = $Target
$blocks = [regex]::Matches($targetsText, '(?s)\[\[target\]\](.*?)(?=\[\[target\]\]|\z)')
foreach ($b in $blocks) {
    $body = $b.Groups[1].Value
    $idMatch = [regex]::Match($body, 'id\s*=\s*"([^"]+)"')
    if (-not $idMatch.Success -or $idMatch.Groups[1].Value -ne $Target) { continue }
    $t = [regex]::Match($body, 'triple\s*=\s*"([^"]+)"')
    if ($t.Success) { $Triple = $t.Groups[1].Value }
    $k = [regex]::Match($body, 'kind\s*=\s*"([^"]+)"')
    if ($k.Success) { $TargetKind = $k.Groups[1].Value }
    $rd = [regex]::Match($body, 'runtime_dir\s*=\s*"([^"]+)"')
    if ($rd.Success) { $RuntimeRel = $rd.Groups[1].Value }
}
if ([string]::IsNullOrEmpty($Triple)) {
    Warn "target $Target has no 'triple' field in build\targets.toml; using the legacy map"
    $Triple = switch ($Target) {
        "macos-aarch64"   { "aarch64-apple-darwin" }
        "macos-x86_64"    { "x86_64-apple-darwin" }
        "windows-x86_64"  { "x86_64-pc-windows-msvc" }
        "windows-aarch64" { "aarch64-pc-windows-msvc" }
        "linux-x86_64"    { "x86_64-unknown-linux-gnu" }
        "linux-aarch64"   { "aarch64-unknown-linux-gnu" }
        default { Die "no toolchain mapping for '$Target' in build.ps1 or build\targets.toml" }
    }
}
if ($TargetKind -eq "sidecar") {
    Die ("target $Target is kind = 'sidecar': it has no Tauri bundle and no build " +
         "implementation (P0 only). HarmonyOS NEXT packages are .hap files built by " +
         "DevEco/Hvigor, and the Rust side is loaded in-process — see build\harmonyos.md. " +
         "There is nothing this script can build for it.")
}
$PlatformDir = Join-Path $Res "platforms\$RuntimeRel"

# ------------------------------------------------------- reproducible paths
# Parity with build.sh: rustc records the source location of every panic site,
# so a plain build bakes the build machine's absolute paths (user profile,
# cargo registry) into the shipped Windows binaries. Remap them at build time;
# nothing here is hardcoded.
$RemapCargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME ".cargo" }
$RemapSrc = (Get-Location).Path
$RemapFlags = "--remap-path-prefix=`"$RemapCargo`"=/cargo --remap-path-prefix=`"$RemapSrc`"=/close-agent-src"
if ([string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
    $env:RUSTFLAGS = $RemapFlags
} else {
    $env:RUSTFLAGS = "$($env:RUSTFLAGS) $RemapFlags"
}
Say "  remap  $RemapCargo -> /cargo"
Say "         $RemapSrc -> /close-agent-src"

Step "Close Agent $Version - target $Target ($Triple)"

# ------------------------------------------------------------- toolchain check
Step "[1/6] Toolchain"
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Die "cargo not found. Install Rust stable from https://rustup.rs and re-open the terminal."
}
if (-not (Get-Command rustc -ErrorAction SilentlyContinue)) {
    Die "rustc not found. Install Rust stable from https://rustup.rs."
}
Say "  cargo  $((cargo --version) -split ' ')[1]"
Say "  rustc  $((rustc --version) -split ' ')[1]"

if (-not $SkipBundle) {
    # v3.0.6 (BLD-008): a native command that exits non-zero does NOT throw, so
    # try/catch around it caught nothing and a missing cargo-tauri fell through to
    # a build that failed much later with an unrelated message.
    $tauriVersion = & cargo tauri --version 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $tauriVersion) {
        Die "cargo-tauri not found. Install it with: cargo install tauri-cli --version '^2'"
    }
    Say "  tauri  $((($tauriVersion -split ' ')[1]))"
}

if (Get-Command rustup -ErrorAction SilentlyContinue) {
    $installed = rustup target list --installed
    if ($installed -notcontains $Triple) {
        if ($Check) {
            # Parity with build.sh: a check must not mutate the machine (nor sit
            # on a target download to answer "what do I still need?").
            Warn "rust target $Triple is not installed; a real build would add it"
        } else {
            Warn "rust target $Triple is not installed; adding it now"
            rustup target add $Triple | Out-Null
        }
    }
}
Say "  target $Triple"

# ---------------------------------------------------------- runtime resources
Step "[2/6] Runtime resources (build\runtime-manifest.toml)"
if (-not (Test-Path -LiteralPath $Manifest)) { Die "missing $Manifest" }

# v1.0.98 (audit P0): the manifest is the single source of truth for every
# runtime resource, exactly as in build.sh. Three defects this replaces:
#   1. `dest` was never parsed, so a resource declaring
#      `dest = "tokenizers/deepseek"` was staged to `resources/<name>` instead;
#   2. `target = "*"` was not honoured, so the shared tokenizer vocabulary was
#      silently dropped from every Windows build;
#   3. staging below only knew the literal names "python" and "ollama", which
#      made "add a resource" a two-script edit instead of a manifest edit.
$manifestText = Get-Content -LiteralPath $Manifest -Raw
$entries = @()
foreach ($m in [regex]::Matches($manifestText, '(?s)\[\[runtime\]\](.*?)(?=\[\[runtime\]\]|\z)')) {
    $body = $m.Groups[1].Value
    $e = [ordered]@{ name=""; target=""; source=""; required=$false; dest="" }
    if ($body -match 'name\s*=\s*"([^"]*)"')     { $e.name     = $Matches[1] }
    if ($body -match 'target\s*=\s*"([^"]*)"')   { $e.target   = $Matches[1] }
    if ($body -match 'source\s*=\s*"([^"]*)"')   { $e.source   = $Matches[1] }
    if ($body -match 'dest\s*=\s*"([^"]*)"')     { $e.dest     = $Matches[1] }
    if ($body -match 'required\s*=\s*(true|false)') { $e.required = ($Matches[1] -eq "true") }
    if ($e.dest -eq "") { $e.dest = $e.name }
    # `*` means "every target" - the shared tokenizer vocabulary uses it.
    if (($e.target -eq $Target -or $e.target -eq "*") -and $e.name) {
        $entries += [pscustomobject]$e
    }
}
if ($entries.Count -eq 0) {
    Die "no [[runtime]] entries match target '$Target' in build\runtime-manifest.toml"
}

$missingRequired = @()
$missingOptional = @()

# ── runtime lock, identical semantics to build.sh (v1.0.98, audit P1-2) ─────
# `$Strict` is build.ps1's spelling of `CLOSE_REQUIRE_PINNED=1`. Before this,
# build.sh checked the lock and build.ps1 did not, so the same source tree could
# produce a "verified" macOS bundle and an unverified Windows one.
$Lock = Join-Path $Root "build\runtime-lock\$Target.json"
$RequirePinned = ($Strict -or $env:CLOSE_REQUIRE_PINNED -eq "1")
if (Test-Path -LiteralPath $Lock) { Say "  lock: $Lock" } else { Warn "no $Lock - falling back to the manifest" }

# v3.0.6 (BLD-003, CI-001): one implementation of the pin rule for every caller.
# The rule used to be re-implemented here as a regex over the lock file, and it
# counted close-cli / close-mcp, which are "bundled": compiled by this build,
# with no upstream artifact to pin. The count could therefore never reach zero
# and -Strict could never pass, so the Windows release workflow skipped its build
# on every tag and still went green. scripts/check-pin.py now decides - for this
# script, for build.sh, and for both release workflows.
$py = Get-Command python -ErrorAction SilentlyContinue
if (-not $py) { $py = Get-Command python3 -ErrorAction SilentlyContinue }
if ($py) {
    $pinArgs = @((Join-Path $Root "scripts\check-pin.py"), $Target)
    if ($RequirePinned) { $pinArgs += "--require" }
    $pinOut = & $py.Source @pinArgs 2>&1
    $pinRc = $LASTEXITCODE
    foreach ($line in $pinOut) { Say "  $line" }
    if ($pinRc -eq 1) {
        Write-Host "  FAIL the lock and the manifest disagree - fix the data, not the gate" -ForegroundColor Red
        $missingRequired += "<pin-gate>"
    } elseif ($pinRc -eq 2) {
        Write-Host "  FAIL required resources are unpinned and strict mode is on" -ForegroundColor Red
        $missingRequired += "<unpinned-resources>"
    }
} elseif ($RequirePinned) {
    Die "strict mode needs python to evaluate scripts/check-pin.py"
} else {
    Warn "python not found - pin state not evaluated"
}

foreach ($e in $entries) {
    $stagedDir = Join-Path $PlatformDir $e.name
    switch -Regex ($e.source) {
        '^bundled$' {
            Say "  $($e.name): compiled by this build"
        }
        '^(FILL-ME)?$' {
            # Two ways to satisfy an entry: edit the manifest, or drop the files
            # straight into the target's payload directory.
            $hasFiles = (Test-Path -LiteralPath $stagedDir) -and
                        (Get-ChildItem -LiteralPath $stagedDir -Force -ErrorAction SilentlyContinue |
                         Where-Object { $_.Name -ne 'README.md' })
            if ($hasFiles) {
                Say "  $($e.name): present at $stagedDir"
            } elseif ($e.required) {
                Write-Host "  MISSING $($e.name) (required) - set source in build\runtime-manifest.toml, or put files in $stagedDir\" -ForegroundColor Red
                $missingRequired += $e.name
            } else {
                Write-Host "  missing $($e.name) (optional)" -ForegroundColor Yellow
                $missingOptional += $e.name
            }
        }
        '^dir:' {
            $p = $e.source.Substring(4)
            if (Test-Path -LiteralPath $p) { Say "  $($e.name): from $p" }
            else {
                Write-Host "  MISSING $($e.name): source dir $p does not exist" -ForegroundColor Red
                if ($e.required) { $missingRequired += $e.name }
            }
        }
        '^url:|^oss:' {
            if ((Test-Path -LiteralPath $stagedDir) -and (Get-ChildItem -LiteralPath $stagedDir -Force -ErrorAction SilentlyContinue)) {
                Say "  $($e.name): present at $stagedDir"
            } else {
                Write-Host "  MISSING $($e.name): run  .\scripts\fetch-runtime-resources.ps1 -Target $Target" -ForegroundColor Red
                if ($e.required) { $missingRequired += $e.name }
            }
        }
        default { Die "unknown source form for $($e.name): $($e.source)" }
    }
}

if ($missingRequired.Count -gt 0) {
    Write-Host @"

Build stopped: runtime resources are not configured.

Everything this target needs is listed in
  build\runtime-manifest.toml      (look for target = "$Target")

For each entry showing FILL-ME set either
  source = "dir:C:/absolute/path/to/the/binary"
or
  source = "url:https://example.com/archive.zip"
then re-run:  .\build.ps1 -Target $Target

You can also drop the files straight into
  $PlatformDir\<name>\
See the README.md in that folder for the exact layout.
"@ -ForegroundColor Red
    exit 2
}

if ($missingOptional.Count -gt 0) {
    Warn "optional resources absent: $($missingOptional -join ', ') - the build works but that feature degrades"
}

if ($Check) {
    Step "Check complete - all required prerequisites are present."
    exit 0
}

# --------------------------------------------------------------- resource stage
Step "[3/6] Staging resources for $Target"
# v1.0.98 (audit P0): staging is driven by the MANIFEST, exactly as in
# build.sh. The old loop was `foreach ($name in @("python","ollama"))`, which
#   * ignored `dest`, so `dest = "tokenizers/deepseek"` landed in the wrong
#     place (or nowhere) instead of its documented path;
#   * ignored every resource that was not python or ollama - the shared
#     tokenizer vocabulary has `target = "*"` and never reached a Windows
#     build at all;
#   * made "add a runtime resource" a two-script edit; it is now a one-line
#     manifest edit, which is the whole point of the unified source ZIP.
# ------------------------------------------------------- the dest guard (BLD-001)
# Parity with scripts/validate-runtime-dest.sh. Stage-One deletes \`resources/<dest>\`
# with Remove-Item -Recurse before staging, and \`dest\` is data from
# build/runtime-manifest.toml: dest = "." emptied close-app/resources/ (taking the
# tracked READMEs with it) and dest = "../.." deleted files outside the repository.
# The resolved path is returned, so the deletion target is never a string built
# from the manifest.
function Resolve-SafeDest {
    param([string]$Dest, [string]$Root)
    if ([string]::IsNullOrWhiteSpace($Dest)) { Die "runtime-manifest.toml: empty dest" }
    if ($Dest -match '^[\\/]') { Die "runtime-manifest.toml: dest '$Dest' is an absolute path" }
    if ($Dest -match '^[A-Za-z]:') { Die "runtime-manifest.toml: dest '$Dest' is an absolute path (drive letter)" }
    if ($Dest.Contains('\')) { Die "runtime-manifest.toml: dest '$Dest' contains a backslash" }

    $parts = $Dest -split '/'
    foreach ($p in $parts) {
        if ($p -eq '') { Die "runtime-manifest.toml: dest '$Dest' has an empty path component" }
        if ($p -eq '.') { Die "runtime-manifest.toml: dest '$Dest' is the resources root itself - staging it would delete every tracked file there" }
        if ($p -eq '..') { Die "runtime-manifest.toml: dest '$Dest' escapes the resources root" }
    }

    $rootFull = [System.IO.Path]::GetFullPath($Root).TrimEnd('\', '/')
    $joined   = [System.IO.Path]::GetFullPath((Join-Path $rootFull ($Dest -replace '/', '\')))
    if ($joined -eq $rootFull) {
        Die "runtime-manifest.toml: dest '$Dest' resolves to the resources root itself"
    }
    if (-not $joined.StartsWith($rootFull + '\')) {
        Die "runtime-manifest.toml: dest '$Dest' resolves outside the resources root ($joined)"
    }

    # A symlinked component is the same escape spelled differently.
    $cur = $rootFull
    foreach ($p in $parts) {
        $cur = Join-Path $cur $p
        $item = Get-Item -LiteralPath $cur -Force -ErrorAction SilentlyContinue
        if ($item -and ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
            $target = $item.Target
            if ($target -is [array]) { $target = $target[0] }
            if ($target) {
                $realFull = [System.IO.Path]::GetFullPath([string]$target)
                if (-not ($realFull -eq $rootFull -or $realFull.StartsWith($rootFull + '\'))) {
                    Die "runtime-manifest.toml: dest '$Dest' has a symlink component '$p' that resolves outside the resources root ($realFull)"
                }
            }
        }
    }
    return $joined
}

function Stage-One {
    param([string]$Name, [string]$Dest, [string]$Source)

    # Multi-level dest ("tokenizers/deepseek") must become nested directories.
    # v3.0.6 (BLD-001): the deletion target comes from the resolver, never from
    # string concatenation of an untrusted `dest`.
    $out = Resolve-SafeDest -Dest $Dest -Root $Res
    if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Recurse -Force }

    switch -Regex ($Source) {
        '^(-|)$' { return $false }   # unresolved / optional-and-absent
        '^bundled$' {                # produced by this very build (close-cli)
            return $false
        }
        '^dir:' {
            $srcDir = $Source.Substring(4)
            if (-not (Test-Path -LiteralPath $srcDir)) { return $false }
            New-Item -ItemType Directory -Path $out -Force | Out-Null
            Copy-Item -Path (Join-Path $srcDir "*") -Destination $out -Recurse -Force
        }
        '^url:|^oss:|^(FILL-ME)?$' {
            # The fetch script stages per resource NAME under the platform dir;
            # accept the dest spelling too (it is what the tokenizer uses).
            $byName = Join-Path $PlatformDir $Name
            $byDest = Join-Path $PlatformDir ($Dest -replace '/', '\')
            $srcDir = $null
            foreach ($cand in @($byName, $byDest)) {
                if ((Test-Path -LiteralPath $cand) -and
                    (Get-ChildItem -LiteralPath $cand -Force -ErrorAction SilentlyContinue |
                     Where-Object { $_.Name -ne 'README.md' })) { $srcDir = $cand; break }
            }
            if (-not $srcDir) { return $false }
            New-Item -ItemType Directory -Path $out -Force | Out-Null
            Copy-Item -Path (Join-Path $srcDir "*") -Destination $out -Recurse -Force
        }
        default { Die "unknown source form for $($Name): $($Source)" }
    }
    return $true
}

foreach ($e in $entries) {
    if (Stage-One -Name $e.name -Dest $e.dest -Source $e.source) {
        Say "  staged $($e.name) -> resources/$($e.dest)"
    }
}

# Every resource dir the bundle maps must EXIST even when empty, otherwise the
# Tauri resource glob fails the build. Create the mapped dirs unconditionally.
foreach ($keep in @("python", "cli", "tokenizers", "webview2")) {
    $d = Join-Path $Res $keep
    if (-not (Test-Path -LiteralPath $d)) { New-Item -ItemType Directory -Path $d -Force | Out-Null }
}

# ------------------------------------------------------------------- compile
Step "[4/6] Compiling CLI and MCP service"
$cliDir = Join-Path $Res "cli"
New-Item -ItemType Directory -Path $cliDir -Force | Out-Null
cargo build --release --locked -p close-cli -p close-mcp --target $Triple
if ($LASTEXITCODE -ne 0) { Die "cargo build failed (close-cli / close-mcp)" }

$binDir = Join-Path $Root "target\$Triple\release"
# v3.0.6 (BLD-006): parity with build.sh. Falling back to target\release copied a
# HOST binary into a bundle for $Triple; the app then died with "Exec format
# error" only after install.
if (-not (Test-Path -LiteralPath $binDir)) {
    Die "no $binDir after 'cargo build --target $Triple'. A cross build writes there; target\release holds the HOST build and must never be copied into a bundle."
}
$ext = if ($Target -like "windows-*") { ".exe" } else { "" }
Copy-Item -LiteralPath (Join-Path $binDir "close$ext")     -Destination (Join-Path $cliDir "close$ext")     -Force
Copy-Item -LiteralPath (Join-Path $binDir "close-mcp$ext") -Destination (Join-Path $cliDir "close-mcp$ext") -Force
Say "  $cliDir\close$ext"
Say "  $cliDir\close-mcp$ext"

# v3.0.6 (BLD-007): build.sh has had a version gate since 1.1.10; this script had
# none, so a Windows bundle could ship a CLI from an older build and nothing
# compared the two. Same three numbers, same order.
$libRs = Get-Content -LiteralPath (Join-Path $Root "close-core\src\lib.rs") -Raw
if ($libRs -match 'pub const CORE_VERSION: &str = "([^"]+)"') { $CoreVersion = $Matches[1] }
else { Die "cannot read CORE_VERSION from close-core/src/lib.rs" }
$cliToml = Get-Content -LiteralPath (Join-Path $Root "close-cli\Cargo.toml") -Raw
if ($cliToml -match '(?m)^version\s*=\s*"([^"]+)"') { $PkgVersion = $Matches[1] }
else { Die "cannot read version from close-cli/Cargo.toml" }
if ($PkgVersion -ne $CoreVersion) {
    Die "close-cli is $PkgVersion but CORE_VERSION is $CoreVersion"
}
$hostTriple = (& rustc -vV | Select-String -Pattern '^host: ') -replace '^host: ', ''
if ($hostTriple -eq $Triple) {
    $binVersion = (& (Join-Path $cliDir "close$ext") --version 2>$null | ForEach-Object { ($_ -split ' ')[-1] })
    if ($binVersion -ne $CoreVersion) {
        Die "the built CLI reports '$binVersion' but this bundle is $CoreVersion"
    }
    Say "  version gate: CLI + bundle both $CoreVersion (host-runnable, checked by --version)"
} else {
    Say "  version gate: manifest $CoreVersion (cross build, --version not runnable here)"
}
# Parity with build.sh: install.json is a macOS sidecar (close-cli/src/main.rs
# resolve_app_bundle). This script never had one, and inventing a macOS path here
# is what the finding is about, so say so instead.
Say "  install.json: not written for $Target (macOS-only sidecar; see close-cli/src/main.rs)"

# v3.0 R13-D: parity with build.sh. `tauri.conf.json` maps
# `resources/build-info.json` into the bundle; without this file the bundler
# fails at copy_resources (ResourcePathNotFound) after compiling everything.
# Same six keys and same meaning as build.sh; git is optional so a source tree
# exported without .git still builds (git_hash = unknown).
$GitHash = "unknown"
$GitDirty = "clean"
try {
    $gitHashOut = & git -C $Root rev-parse HEAD 2>$null
    if ($LASTEXITCODE -eq 0 -and $gitHashOut) {
        $GitHash = ("$($gitHashOut | Select-Object -First 1)").Trim()
    }
    $gitStatusOut = & git -C $Root status --porcelain 2>$null
    if ($gitStatusOut) { $GitDirty = "tree-was-dirty-when-built" }
} catch { }
$BuiltAt = [DateTime]::UtcNow.ToString("yyyy-MM-ddTHH:mm:ssZ")
$BuildInfo = [ordered]@{
    version   = $Version
    git_hash  = $GitHash
    git_dirty = $GitDirty
    built_at  = $BuiltAt
    built_by  = "build.ps1"
    target    = $Triple
}
$BuildInfoPath = Join-Path $Res "build-info.json"
$BuildInfoJson = $BuildInfo | ConvertTo-Json
[System.IO.File]::WriteAllText($BuildInfoPath, $BuildInfoJson + "`n", (New-Object System.Text.UTF8Encoding($false)))
Say "  $BuildInfoPath  ($GitHash)"

Step "[5/6] Building the desktop app"
if ($SkipBundle) {
    cargo build --release --locked --workspace --target $Triple
    if ($LASTEXITCODE -ne 0) { Die "cargo build failed" }
    Say "  (bundle skipped)"
} else {
    cargo tauri build --target $Triple
    if ($LASTEXITCODE -ne 0) { Die "cargo tauri build failed" }
}

Step "[6/6] Result"
$bundleDir = Join-Path $Root "target\$Triple\release\bundle"
if (Test-Path -LiteralPath $bundleDir) {
    Get-ChildItem -Path $bundleDir -Recurse -Include *.exe, *.msi | ForEach-Object { Say "  artifact: $($_.FullName)" }
}
Say ""
Say "Done: $AppName $Version ($Target)"
