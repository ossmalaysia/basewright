# Basewright installer for Windows.
#   irm https://raw.githubusercontent.com/ossmalaysia/basewright/main/install.ps1 | iex
# Options (environment): BASEWRIGHT_VERSION=v0.0.1  BASEWRIGHT_INSTALL_DIR=C:\path
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

function Get-BasewrightEnv($suffix) {
  $current = [Environment]::GetEnvironmentVariable("BASEWRIGHT_$suffix")
  if ($null -ne $current) { return $current }
  return [Environment]::GetEnvironmentVariable("KEELSON_$suffix")
}

$repo = "ossmalaysia/basewright"
$asset = "basewright-x86_64-pc-windows-msvc.exe"
$base = Get-BasewrightEnv "DOWNLOAD_BASE"
$version = Get-BasewrightEnv "VERSION"
if (-not $base) {
  if ($version) { $base = "https://github.com/$repo/releases/download/$version" }
  else { $base = "https://github.com/$repo/releases/latest/download" }
}

$dir = Get-BasewrightEnv "INSTALL_DIR"
if (-not $dir) { $dir = Join-Path $env:LOCALAPPDATA "Programs\basewright" }

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("basewright-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  Write-Host "basewright: downloading $asset"
  Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile (Join-Path $tmp "basewright.exe")
  Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile (Join-Path $tmp "basewright.sha256")
  $expected = ((Get-Content (Join-Path $tmp "basewright.sha256") -Raw).Trim() -split "\s+")[0].ToLower()
  $actual = (Get-FileHash (Join-Path $tmp "basewright.exe") -Algorithm SHA256).Hash.ToLower()
  if (-not $expected -or $expected -ne $actual) { throw "basewright: checksum mismatch, not installing" }
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  Move-Item -Force (Join-Path $tmp "basewright.exe") (Join-Path $dir "basewright.exe")
}
finally { Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue }

$version = & (Join-Path $dir "basewright.exe") --version
Write-Host "basewright: installed $version to $dir\basewright.exe"
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not $userPath) { $userPath = "" }
if (-not (($userPath -split ";") -contains $dir)) {
  [Environment]::SetEnvironmentVariable("Path", (($userPath.TrimEnd(";") + ";" + $dir).TrimStart(";")), "User")
  Write-Host "basewright: added $dir to your PATH. Windows that were already open need closing and reopening."
}
# The saved PATH only reaches terminals opened from now on. Add it to this
# window too, so `basewright serve` works straight after `irm ... | iex`.
if (-not (($env:Path -split ";") -contains $dir)) { $env:Path = $env:Path.TrimEnd(";") + ";" + $dir }
Write-Host "basewright: next, in an empty folder:  basewright serve"
