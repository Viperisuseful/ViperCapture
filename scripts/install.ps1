# Install the vipercapture command for the current Windows user.
#
# PowerShell:
#   irm https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.ps1 | iex
#
# ViperCapture is a Rust application. The installer builds from source with
# Cargo; install Rust from https://rustup.rs first if needed.
# $env:VIPERCAPTURE_REF selects a git ref. $env:VIPERCAPTURE_SOURCE installs
# a local checkout instead.
& {
    $ErrorActionPreference = "Stop"
    $ProgressPreference = "SilentlyContinue"

    $Ref = if ($env:VIPERCAPTURE_REF) { $env:VIPERCAPTURE_REF } else { "master" }
    $Prefix = if ($env:VIPERCAPTURE_HOME) { $env:VIPERCAPTURE_HOME } else { Join-Path $env:USERPROFILE ".vipercapture" }
    $BinDir = if ($env:VIPERCAPTURE_BIN_DIR) { $env:VIPERCAPTURE_BIN_DIR } else { Join-Path $env:USERPROFILE ".vipercapture\bin" }

    function Info($Message) { Write-Host "vipercapture: $Message" }
    function Fail($Message) { Write-Host "vipercapture: $Message" -ForegroundColor Red; exit 1 }

    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Fail "Cargo is required to build ViperCapture. Install Rust from https://rustup.rs or use the Docker image ghcr.io/viperisuseful/vipercapture."
    }

    if ($env:VIPERCAPTURE_SOURCE) {
        Info "building from local checkout $env:VIPERCAPTURE_SOURCE"
        cargo install --locked --path $env:VIPERCAPTURE_SOURCE --root $Prefix
    } else {
        Info "building from git ref $Ref"
        cargo install --locked --git "https://github.com/Viperisuseful/ViperCapture" --branch $Ref --root $Prefix
    }
    if ($LASTEXITCODE -ne 0) { Fail "cargo install failed" }

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    Copy-Item (Join-Path $Prefix "bin\vipercapture.exe") (Join-Path $BinDir "vipercapture.exe") -Force

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath -notlike "*$BinDir*") {
        [Environment]::SetEnvironmentVariable("Path", "$userPath;$BinDir", "User")
        Info "added $BinDir to your PATH (open a new terminal)"
    }

    Info "installing browser binaries"
    & (Join-Path $BinDir "vipercapture.exe") install-browsers

    Info "installed: $BinDir\vipercapture.exe"
    Info "try: vipercapture capture --url https://example.com --output png > capture.png"
}
