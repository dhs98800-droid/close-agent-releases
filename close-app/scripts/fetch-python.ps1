# P12 task 5: fetch the Python embeddable distribution and get-pip.py into
# close-app/resources so tauri can bundle them next to the executable.
#
# Usage (PowerShell 5.1+):
#   powershell -ExecutionPolicy Bypass -File scripts/fetch-python.ps1 [-Version 3.12.7] [-Arch amd64]
#
# The embeddable zip is extracted to close-app/resources/python/ and get-pip.py
# is placed at close-app/resources/get-pip.py. Tauri's `resources` map copies
# them to <app>/python/ at bundle time (see tauri.conf.json).

param(
  [string]$Version = "3.12.7",
  [ValidateSet("amd64", "win32", "arm64")]
  [string]$Arch = "amd64"
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$res = Join-Path $root "resources"
$pyDir = Join-Path $res "python"
New-Item -ItemType Directory -Force -Path $res, $pyDir | Out-Null

$tag = $Version
$url = "https://www.python.org/ftp/python/$tag/python-$tag-embed-$Arch.zip"
$zip = Join-Path $res "python-embed.zip"

Write-Host "Downloading $url"
Invoke-WebRequest -Uri $url -OutFile $zip

Write-Host "Extracting to $pyDir"
Expand-Archive -Path $zip -DestinationPath $pyDir -Force
Remove-Item $zip

# Enable site-packages for pip by editing python*._pth (append import site).
$pth = Get-ChildItem -Path $pyDir -Filter "python*._pth" | Select-Object -First 1
if ($pth) {
  $content = Get-Content $pth.FullName
  if (-not ($content -contains "import site")) {
    Add-Content -Path $pth.FullName -Value "import site"
    Write-Host "Enabled import site in $($pth.Name)"
  }
}

# Fetch get-pip.py for the offline pip bootstrap.
$getpip = Join-Path $res "get-pip.py"
Write-Host "Downloading get-pip.py"
Invoke-WebRequest -Uri "https://bootstrap.pypa.io/get-pip.py" -OutFile $getpip

Write-Host "Done. Python at $pyDir"
