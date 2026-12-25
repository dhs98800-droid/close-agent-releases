<#
.SYNOPSIS
  Close Agent 1.0.95 — prepare runtime resources from build/runtime-manifest.toml

.DESCRIPTION
  Windows counterpart of scripts/fetch-runtime-resources.sh. It reads the SAME
  manifest — there is deliberately only one dependency definition — and fills
  close-app/resources/platforms/<runtime_dir>/<name>/ for ONE target.

  The manifest is the single source of truth for the non-Rust binaries a release
  needs: the Python runtime, the CLI/MCP executables and (on
  Windows) the WebView2 bootstrapper.

  Nothing is downloaded implicitly: a `url:` / `oss:` entry is fetched only when
  you run this script. build.ps1 refuses to build while a required entry is still
  unresolved and tells you to run this.

.PARAMETER Target
  Target id from build/targets.toml (macos-aarch64, macos-x86_64,
  windows-x86_64, linux-x86_64). Omit to auto-detect from the host.

.PARAMETER List
  Print the resolved table and exit without touching the network.

.PARAMETER FromDir
  "name=C:\path\to\dir" — import a directory you already have (an installed app,
  a manual download). May be repeated.

.PARAMETER Strict
  Treat an entry with no pinned sha256 as a hard error. A production release must
  build with -Strict (or CLOSE_REQUIRE_PINNED=1); the source ZIP alone may be
  unpinned.

.EXAMPLE
  pwsh scripts/fetch-runtime-resources.ps1 -List
  pwsh scripts/fetch-runtime-resources.ps1 -Target windows-x86_64
  pwsh scripts/fetch-runtime-resources.ps1 -Target windows-x86_64 -FromDir python=C:\py\embed
  pwsh scripts/fetch-runtime-resources.ps1 -Target windows-x86_64 -Strict

.NOTES
  Exit codes: 0 ok, 1 a required resource is unresolved (or a check failed),
  2 bad usage.
#>
[CmdletBinding()]
param(
    [string]$Target = "",
    [switch]$List,
    [string[]]$FromDir = @(),
    [switch]$Strict
)

$ErrorActionPreference = 'Stop'

# ── repo root + paths ────────────────────────────────────────────────────────
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root
$Manifest = 'build/runtime-manifest.toml'
$Targets = 'build/targets.toml'
$Cache = 'build/.cache'

function Fail([string]$Message) {
    Write-Host ""
    Write-Host "ERROR: $Message" -ForegroundColor Red
    exit 1
}

function Section([string]$Message) {
    Write-Host ""
    Write-Host "==> $Message" -ForegroundColor Green
}

# ── target auto-detection (v1.0.95, audit BUG-03: "support target detection") ─
function Get-HostTarget {
    $os = if ($IsWindows) { 'windows' } elseif ($IsMacOS) { 'macos' } elseif ($IsLinux) { 'linux' } else { '' }
    if (-not $os) { return '' }
    $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    $a = switch ($arch) {
        'Arm64' { 'aarch64' }
        'X64' { 'x86_64' }
        'X86' { 'x86_64' }
        default { $arch.ToLowerInvariant() }
    }
    return "$os-$a"
}

# ── minimal TOML readers (same shape the bash script reads) ──────────────────
function Get-ManifestEntries([string]$Path) {
    $entries = New-Object System.Collections.ArrayList
    $cur = $null
    foreach ($line in Get-Content -LiteralPath $Path) {
        $s = $line.Trim()
        if ($s.StartsWith('[[runtime]]')) {
            if ($null -ne $cur) { [void]$entries.Add($cur) }
            $cur = [ordered]@{ name = ''; target = ''; version = ''; source = ''; sha256 = ''; required = $false; dest = '' }
            continue
        }
        if ($null -eq $cur) { continue }
        if ($s -match '^([A-Za-z_0-9]+)\s*=\s*"([^"]*)"') {
            $k = $Matches[1]; $v = $Matches[2]
            if ($cur.Contains($k)) { $cur[$k] = $v }
            continue
        }
        if ($s -match '^([A-Za-z_0-9]+)\s*=\s*(true|false)') {
            $k = $Matches[1]
            if ($cur.Contains($k)) { $cur[$k] = ($Matches[2] -eq 'true') }
        }
    }
    if ($null -ne $cur) { [void]$entries.Add($cur) }
    return $entries
}

function Get-RuntimeDir([string]$TargetId) {
    $curId = $null
    foreach ($line in Get-Content -LiteralPath $Targets) {
        $s = $line.Trim()
        if ($s -match '^id\s*=\s*"([^"]*)"') { $curId = $Matches[1]; continue }
        if ($s -match '^runtime_dir\s*=\s*"([^"]*)"' -and $curId -eq $TargetId) { return $Matches[1] }
    }
    return $TargetId
}

# ── safe extraction: refuse any entry that would land outside the destination ─
function Assert-SafeRelativePath([string]$EntryName) {
    $normalized = $EntryName -replace '\\', '/'
    if ($normalized.StartsWith('/') -or $normalized -match '^[A-Za-z]:') {
        throw "unsafe archive entry (absolute path): $EntryName"
    }
    $parts = $normalized.Split('/')
    $depth = 0
    foreach ($p in $parts) {
        if ($p -eq '..') { $depth--; if ($depth -lt 0) { throw "unsafe archive entry (path traversal): $EntryName" } }
        elseif ($p -ne '' -and $p -ne '.') { $depth++ }
    }
}

function Expand-ZipSafe([string]$Archive, [string]$Destination) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem | Out-Null
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Archive)
    try {
        foreach ($e in $zip.Entries) { Assert-SafeRelativePath $e.FullName }
        foreach ($e in $zip.Entries) {
            if ([string]::IsNullOrEmpty($e.Name)) { continue }
            $out = Join-Path $Destination $e.FullName
            $dir = Split-Path -Parent $out
            if ($dir -and -not (Test-Path -LiteralPath $dir)) {
                New-Item -ItemType Directory -Force -Path $dir | Out-Null
            }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($e, $out, $true)
        }
    }
    finally { $zip.Dispose() }
}

function Expand-TarSafe([string]$Archive, [string]$Destination, [string[]]$TarArgs) {
    $listing = & tar @($TarArgs) -tf $Archive 2>$null
    if ($LASTEXITCODE -ne 0) { throw "tar could not list $Archive" }
    foreach ($name in $listing) { Assert-SafeRelativePath $name }
    & tar @($TarArgs) -xf $Archive -C $Destination
    if ($LASTEXITCODE -ne 0) { throw "tar could not extract $Archive" }
}

# ── arguments ────────────────────────────────────────────────────────────────
if (-not (Test-Path -LiteralPath $Manifest)) { Fail "missing $Manifest" }
if (-not (Test-Path -LiteralPath $Targets)) { Fail "missing $Targets" }

$targetId = $Target
if (-not $targetId) {
    $targetId = Get-HostTarget
    if (-not $targetId) { Fail "could not detect the host OS/arch; pass -Target explicitly" }
    Write-Host "auto-detected target: $targetId"
}

$declared = @()
foreach ($line in Get-Content -LiteralPath $Targets) {
    if ($line.Trim() -match '^id\s*=\s*"([^"]*)"') { $declared += $Matches[1] }
}
if ($declared -notcontains $targetId) {
    Fail "target '$targetId' is not declared in $Targets. Declared: $($declared -join ' ')"
}

$runtimeRel = Get-RuntimeDir $targetId
$destRoot = Join-Path 'close-app/resources/platforms' $runtimeRel

# v1.0.98 (audit P0-4): `*` means every target. Without this the shared
# tokenizer vocabulary (`target = "*"`) was never fetched for Windows.
$entries = @(Get-ManifestEntries $Manifest |
             Where-Object { $_.target -eq $targetId -or $_.target -eq '*' })

# ── optional runtime lock (v1.0.95, audit BUG-04) ───────────────────────────
$lockPath = "build/runtime-lock/$targetId.json"
$lock = $null
if (Test-Path -LiteralPath $lockPath) {
    try { $lock = Get-Content -LiteralPath $lockPath -Raw | ConvertFrom-Json } catch { $lock = $null }
} else {
    Write-Host "note: no $lockPath — falling back to the manifest" -ForegroundColor Yellow
}
function Get-LockSha([string]$Name) {
    if ($null -eq $lock) { return '' }
    foreach ($r in $lock.resources) { if ($r.name -eq $Name) { return [string]$r.sha256 } }
    return ''
}
function Get-LockUrl([string]$Name) {
    if ($null -eq $lock) { return '' }
    foreach ($r in $lock.resources) { if ($r.name -eq $Name) { return [string]$r.url } }
    return ''
}

$strictMode = $Strict -or ($env:CLOSE_REQUIRE_PINNED -eq '1')

Section "Runtime resources for $targetId"
"{0,-12} {1,-10} {2,-9} {3,-9} {4}" -f 'RESOURCE', 'VERSION', 'REQUIRED', 'SHA256', 'SOURCE' | Write-Host
foreach ($e in $entries) {
    $sha = if ($e.sha256) { 'pinned' } else { (Get-LockSha $e.name) }
    $shaLabel = if ($sha) { 'pinned' } else { 'UNPINNED' }
    $req = if ($e.required) { 'true' } else { 'false' }
    $ver = if ($e.version) { $e.version } else { '-' }
    $src = if ($e.source) { $e.source } else { '-' }
    "{0,-12} {1,-10} {2,-9} {3,-9} {4}" -f $e.name, $ver, $req, $shaLabel, $src | Write-Host
}

if ($List) {
    Write-Host ""
    Write-Host "Manifest: $Manifest"
    if ($lock) { Write-Host "Lock:     $lockPath" }
    Write-Host "Payload target: $destRoot"
    exit 0
}

# ── --from-dir copies ────────────────────────────────────────────────────────
foreach ($spec in $FromDir) {
    if (-not $spec) { continue }
    $idx = $spec.IndexOf('=')
    if ($idx -lt 1) { Fail "-FromDir expects name=path, got '$spec'" }
    $name = $spec.Substring(0, $idx)
    $dir = $spec.Substring($idx + 1)
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
        Fail "-FromDir ${name}: '$dir' is not a directory"
    }
    $out = Join-Path $destRoot $name
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    Copy-Item -Path (Join-Path $dir '*') -Destination $out -Recurse -Force
    Write-Host "  copied $name <- $dir"
}

if (-not (Test-Path -LiteralPath $Cache)) { New-Item -ItemType Directory -Force -Path $Cache | Out-Null }

$unresolved = @()

# ── url: / oss: fetch ────────────────────────────────────────────────────────
foreach ($e in $entries) {
    # The lock is authoritative: when it has a URL, the manifest is not consulted
    # at all. That is what lets a source ZIP ship `source = "FILL-ME"` while a
    # release build resolves everything from build/runtime-lock/<target>.json.
    $lockUrl = Get-LockUrl $e.name
    if ($lockUrl) {
        $src = "url:$lockUrl"
    } else {
        $src = [string]$e.source
        if (-not $src) { $src = '' }
    }

    $url = ''
    if ($src.StartsWith('url:')) {
        $url = $src.Substring(4)
    }
    elseif ($src.StartsWith('oss:')) {
        $base = $env:CLOSE_OSS_BASE_URL
        if (-not $base) {
            Write-Host "  UNRESOLVED $($e.name): oss: needs CLOSE_OSS_BASE_URL" -ForegroundColor Yellow
            $unresolved += $e.name
            continue
        }
        $url = $base.TrimEnd('/') + '/' + $src.Substring(4).TrimStart('/')
    }
    elseif ($src -eq 'bundled') {
        continue
    }
    elseif ($src -eq 'FILL-ME' -or $src -eq '') {
        if ($e.required) {
            Write-Host "  UNRESOLVED $($e.name) — set ``source`` in $Manifest" -ForegroundColor Red
            $unresolved += $e.name
        } else {
            Write-Host "  optional $($e.name) — set ``source`` if you want it bundled" -ForegroundColor Yellow
        }
        continue
    }
    else {
        # dir:<path> — a local directory the caller already has.
        $dir = if ($src.StartsWith('dir:')) { $src.Substring(4) } else { $src }
        if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
            Fail "dir: source for $($e.name) does not exist: $dir"
        }
        $out = Join-Path $destRoot $e.name
        New-Item -ItemType Directory -Force -Path $out | Out-Null
        Copy-Item -Path (Join-Path $dir '*') -Destination $out -Recurse -Force
        Write-Host "  copied $($e.name) <- $dir"
        continue
    }

    # pinned digest: the lock wins when it has one, else the manifest
    $sha = Get-LockSha $e.name
    if (-not $sha) { $sha = [string]$e.sha256 }

    if (-not $sha) {
        if ($strictMode) {
            Fail ("$($e.name) has no pinned sha256 and strict mode is on. Pin it in " +
                  "$lockPath (see scripts/generate-runtime-lock.py) before a production build.")
        }
        Write-Host "  warn: $($e.name) has no pinned sha256 — integrity NOT verified" -ForegroundColor Yellow
    }

    $leaf = [System.IO.Path]::GetFileName(($url -split '\?')[0])
    if (-not $leaf) { $leaf = 'download.bin' }
    $archive = Join-Path $Cache "$($e.name)-$targetId-$leaf"

    if (Test-Path -LiteralPath $archive) {
        Write-Host "  cached $($e.name): $archive"
    }
    else {
        Write-Host "  downloading $($e.name) ($($e.version)) ..."
        try {
            Invoke-WebRequest -Uri $url -OutFile $archive -MaximumRetryCount 3 -RetryIntervalSec 2 -UseBasicParsing
        }
        catch {
            Fail "download failed for $($e.name): $url`n$($_.Exception.Message)"
        }
    }

    if ($sha) {
        $actual = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actual -ne $sha.ToLowerInvariant()) {
            Fail ("sha256 mismatch for $($e.name)`n  expected: $sha`n  actual:   $actual`n" +
                  "The file was left at $archive. Update $lockPath or delete the cached " +
                  "file to download it again.")
        }
        Write-Host "  sha256 OK for $($e.name)"
    }

    $out = Join-Path $destRoot $e.name
    New-Item -ItemType Directory -Force -Path $out | Out-Null
    switch -Regex ($archive) {
        '\.tar\.gz$|\.tgz$' {
            try { Expand-TarSafe $archive $out @('--strip-components=1') }
            catch { Expand-TarSafe $archive $out @() }
        }
        '\.tar\.xz$' {
            try { Expand-TarSafe $archive $out @('-J', '--strip-components=1') }
            catch { Expand-TarSafe $archive $out @('-J') }
        }
        '\.zip$' { Expand-ZipSafe $archive $out }
        '\.exe$' { Copy-Item -LiteralPath $archive -Destination $out -Force }
        default { Fail "do not know how to unpack $archive (expected .tar.gz/.tar.xz/.zip/.exe)" }
    }
    Write-Host "  unpacked $($e.name) -> $out"
}

# ── integrity checks: size, container, structure (v1.0.98, audit P1-5) ─────
# Same three checks as fetch-runtime-resources.sh, implemented natively so a
# Windows user needs no Python. A digest says "these are the published bytes";
# these say "and they are for this platform, complete, and unpacked".
function Get-LockSize([string]$n) {
    if (-not (Test-Path -LiteralPath $lockPath)) { return 0 }
    try {
        $d = Get-Content -LiteralPath $lockPath -Raw | ConvertFrom-Json
        foreach ($r in $d.resources) { if ($r.name -eq $n) { return [int64]($r.size) } }
    } catch { }
    return 0
}

function Get-DirBytes([string]$dir) {
    $sum = [int64]0
    Get-ChildItem -LiteralPath $dir -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -ne 'README.md' } |
        ForEach-Object { $sum += $_.Length }
    return $sum
}

function Test-Container([string]$file, [string]$osFamily) {
    try {
        $fs = [System.IO.File]::OpenRead($file)
        $b = New-Object byte[] 4
        $n = $fs.Read($b, 0, 4)
        $fs.Dispose()
    } catch { return $true }   # unreadable: not our call to judge here
    if ($n -lt 4) { return $true }
    switch ($osFamily) {
        'macos' {
            # Mach-O 32/64, either endianness, plus the universal fat header.
            $sig = ($b[0..3] | ForEach-Object { $_.ToString('x2') }) -join ''
            return @('cffaedfe','feedfacf','cefaedfe','feedface','cafebabe','bebafeca') -contains $sig
        }
        'windows' { return ($b[0] -eq 0x4D -and $b[1] -eq 0x5A) }        # "MZ"
        'linux'   { return ($b[0] -eq 0x7F -and $b[1] -eq 0x45 -and $b[2] -eq 0x4C -and $b[3] -eq 0x46) }
        default   { return $true }
    }
}

$osFamily = switch -Regex ($targetId) {
    '^macos-'   { 'macos' }
    '^windows-' { 'windows' }
    '^linux-'   { 'linux' }
    default     { 'unknown' }
}

$integrityBad = 0
foreach ($e in $entries) {
    if ($e.source -eq 'bundled') { continue }
    $dir = Join-Path $destRoot $e.name
    if (-not (Test-Path -LiteralPath $dir)) { continue }

    $want = Get-LockSize $e.name
    if ($want -gt 0) {
        $got = Get-DirBytes $dir
        if ($got -ne $want) {
            Write-Host "  FAIL $($e.name): staged size $got != pinned $want" -ForegroundColor Red
            $integrityBad++
        } else {
            Write-Host "  size OK for $($e.name) ($got bytes)"
        }
    }
    # Executables only; a vocabulary JSON has no architecture to match.
    Get-ChildItem -LiteralPath $dir -Recurse -File -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -gt 1kb -and @('.exe', '.dll', '.pyd', '.com') -contains $_.Extension.ToLower() } |
        Select-Object -First 40 |
        ForEach-Object {
            if (-not (Test-Container $_.FullName $osFamily)) {
                Write-Host "  FAIL $($e.name): $($_.Name) is not a $osFamily executable" -ForegroundColor Red
                $script:integrityBad++
            }
        }
}
if ($integrityBad -gt 0) {
    Fail "integrity check failed for $targetId - see the FAIL lines above"
}

Section "Done"
if ($unresolved.Count -gt 0) {
    Write-Host ""
    Write-Host "Unresolved required resources: $($unresolved -join ', ')" -ForegroundColor Red
    Write-Host "Edit $Manifest (or fill $lockPath) and run this again." -ForegroundColor Red
    exit 1
}
Write-Host "Resources for $targetId live in: $destRoot"
Write-Host "Next:  .\build.ps1 -Target $targetId"
exit 0
