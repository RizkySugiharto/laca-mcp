# Zero-Rust-install Windows PowerShell installer for LACA MCP
# Usage: irm https://raw.githubusercontent.com/<owner>/<repo>/main/install/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = if ($env:LACA_REPO) { $env:LACA_REPO } else { "local-agentic-coding-assistant-mcp" }
$Version = if ($env:LACA_VERSION) { $env:LACA_VERSION } else { "latest" }
$Arch = if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -eq "Arm64") { "aarch64" } else { "x86_64" }
$Asset = "laca-$Arch-pc-windows-msvc.zip"

$InstallDir = Join-Path $env:LOCALAPPDATA "laca\bin"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$DownloadUrl = if ($Version -eq "latest") {
    "https://github.com/$Repo/releases/latest/download/$Asset"
} else {
    "https://github.com/$Repo/releases/download/$Version/$Asset"
}

$TmpZip = Join-Path $env:TEMP "laca-$PID.zip"
Write-Host "Downloading $DownloadUrl ..."
Invoke-WebRequest -Uri $DownloadUrl -OutFile $TmpZip -UseBasicParsing

Expand-Archive -Path $TmpZip -DestinationPath $InstallDir -Force
Remove-Item -Force $TmpZip -ErrorAction SilentlyContinue

# Add to user PATH if missing
$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not ($UserPath -split ';' | Where-Object { $_ -eq $InstallDir })) {
    [Environment]::SetEnvironmentVariable("Path", "$UserPath;$InstallDir", "User")
    $env:Path = "$env:Path;$InstallDir"
}

Write-Host "`nInstalled laca to $InstallDir\laca.exe"
Write-Host "Run `laca setup` to link Tailscale Funnel and connect Gemini Web!"
