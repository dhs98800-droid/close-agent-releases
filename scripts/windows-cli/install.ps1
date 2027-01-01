# Close Agent @VERSION@ - Windows x86_64 command-line installer.
# Copies close.exe and close-mcp.exe to a per-user folder and adds that
# folder to the user PATH. Run:
#   powershell -ExecutionPolicy Bypass -File .\install.ps1
param(
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA "Programs\close-agent")
)
$ErrorActionPreference = "Stop"
$src = Split-Path -Parent $MyInvocation.MyCommand.Path
New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
Copy-Item -Force (Join-Path $src "close.exe") $Prefix
$mcp = Join-Path $src "close-mcp.exe"
if (Test-Path $mcp) { Copy-Item -Force $mcp $Prefix }
foreach ($doc in @("README.txt", "LICENSE", "build-info.json")) {
    $p = Join-Path $src $doc
    if (Test-Path $p) { Copy-Item -Force $p $Prefix }
}
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($null -eq $userPath) { $userPath = "" }
$parts = $userPath -split ";" | Where-Object { $_ -ne "" }
if (-not ($parts | Where-Object { $_ -ieq $Prefix })) {
    $newPath = (($parts + $Prefix) -join ";")
    [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
}
Write-Host "Installed Close Agent to $Prefix. Open a new terminal and run: close --version"
