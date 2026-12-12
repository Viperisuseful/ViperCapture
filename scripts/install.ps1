# Install the vipercapture command for the current Windows user.
#
# PowerShell:
#   irm https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.ps1 | iex
#
# ViperCapture is a Rust application. The installer builds from source with
# Cargo, installing Rust through rustup (https://rustup.rs) and the Visual
# Studio C++ Build Tools first when they are missing.
# $env:VIPERCAPTURE_REF selects a git ref. $env:VIPERCAPTURE_SOURCE installs
# a local checkout instead. $env:VIPERCAPTURE_TOOLCHAIN_ONLY = "1" sets up
# Rust and stops (used by launch.py when a 1.1.x install upgrades).
& {
    $ErrorActionPreference = "Stop"
    $ProgressPreference = "SilentlyContinue"

    $Ref = if ($env:VIPERCAPTURE_REF) { $env:VIPERCAPTURE_REF } else { "master" }
    $Prefix = if ($env:VIPERCAPTURE_HOME) { $env:VIPERCAPTURE_HOME } else { Join-Path $env:USERPROFILE ".vipercapture" }
    $BinDir = if ($env:VIPERCAPTURE_BIN_DIR) { $env:VIPERCAPTURE_BIN_DIR } else { Join-Path $env:USERPROFILE ".vipercapture\bin" }
    $CargoBin = if ($env:CARGO_HOME) { Join-Path $env:CARGO_HOME "bin" } else { Join-Path $env:USERPROFILE ".cargo\bin" }
    # Keep in step with rust-version in Cargo.toml.
    $MinRustMinor = 95

    function Info($Message) { Write-Host "vipercapture: $Message" }
    # throw, not exit: under `irm | iex` exit would close the user's terminal.
    function Fail($Message) { throw "vipercapture: $Message" }

    function Get-RustMinor {
        try { $version = & rustc --version 2>$null } catch { return $null }
        if ($version -match '^rustc 1\.(\d+)\.') { return [int]$Matches[1] }
        return $null
    }

    function Test-MsvcBuildTools {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
        if (-not (Test-Path $vswhere)) { return $false }
        $component = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "Microsoft.VisualStudio.Component.VC.Tools.ARM64" } else { "Microsoft.VisualStudio.Component.VC.Tools.x86.x64" }
        $found = & $vswhere -latest -products * -requires $component -property installationPath 2>$null
        return [bool]$found
    }

    function Install-MsvcBuildTools {
        if (Test-MsvcBuildTools) { return }
        if (-not (Get-Command winget -ErrorAction SilentlyContinue)) {
            Fail "Rust needs the Visual Studio C++ Build Tools. Install them from https://visualstudio.microsoft.com/visual-cpp-build-tools/ (select 'Desktop development with C++'), then run the installer again."
        }
        Info "installing the Visual Studio C++ Build Tools (Windows may ask for permission; this takes several minutes)"
        $workload = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "Microsoft.VisualStudio.Component.VC.Tools.ARM64" } else { "Microsoft.VisualStudio.Component.VC.Tools.x86.x64" }
        winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --source winget --silent `
            --accept-package-agreements --accept-source-agreements `
            --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --add $workload --includeRecommended"
        if (-not (Test-MsvcBuildTools)) {
            Fail "the Visual Studio C++ Build Tools did not install. Install them from https://visualstudio.microsoft.com/visual-cpp-build-tools/ (select 'Desktop development with C++'), then run the installer again."
        }
    }

    function Install-Rustup {
        $triple = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
        $init = Join-Path $env:TEMP "rustup-init-$PID.exe"
        Info "installing Rust with rustup (https://rustup.rs)"
        Invoke-WebRequest -Uri "https://static.rust-lang.org/rustup/dist/$triple/rustup-init.exe" -OutFile $init
        try {
            & $init -y --profile minimal --default-toolchain stable
            if ($LASTEXITCODE -ne 0) { Fail "Rust installation failed; the output above has the details." }
        } finally {
            Remove-Item $init -Force -ErrorAction SilentlyContinue
        }
    }

    # A rustup install from an earlier run may not be on this session's PATH yet.
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue) -and (Test-Path (Join-Path $CargoBin "cargo.exe"))) {
        $env:Path = "$CargoBin;$env:Path"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Install-MsvcBuildTools
        Install-Rustup
        $env:Path = "$CargoBin;$env:Path"
    }
    $minor = Get-RustMinor
    if ($null -eq $minor -or $minor -lt $MinRustMinor) {
        if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
            Fail "ViperCapture needs Rust 1.$MinRustMinor or newer, and this Rust was not installed with rustup. Upgrade it, or uninstall it and run the installer again to get rustup."
        }
        Info "updating the Rust stable toolchain (ViperCapture needs 1.$MinRustMinor or newer)"
        rustup toolchain install stable --profile minimal
        # Build with stable without changing the user's default toolchain.
        $env:RUSTUP_TOOLCHAIN = "stable"
    }
    Info "using $(& rustc --version)"
    if ($env:VIPERCAPTURE_TOOLCHAIN_ONLY) { return }

    function Install-Package($Package) {
        if ($env:VIPERCAPTURE_SOURCE) {
            $path = if ($Package -eq "vipercapture-gui") { Join-Path $env:VIPERCAPTURE_SOURCE "gui" } else { $env:VIPERCAPTURE_SOURCE }
            cargo install --locked --force --path $path --root $Prefix | Out-Host
        } else {
            cargo install --locked --force --git "https://github.com/Viperisuseful/ViperCapture" --branch $Ref --root $Prefix $Package | Out-Host
        }
        return ($LASTEXITCODE -eq 0)
    }

    function Copy-Command($Name) {
        $source = Join-Path $Prefix "bin\$Name"
        $target = Join-Path $BinDir $Name
        # BinDir may be the cargo root's own bin directory.
        if ((Resolve-Path $source).Path -ne [IO.Path]::GetFullPath($target)) {
            Copy-Item $source $target -Force
        }
    }

    if ($env:VIPERCAPTURE_SOURCE) {
        Info "building from local checkout $env:VIPERCAPTURE_SOURCE (this takes a few minutes)"
    } else {
        Info "building from git ref $Ref (this takes a few minutes)"
    }
    if (-not (Install-Package "vipercapture")) { Fail "cargo install failed" }

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    Copy-Command "vipercapture.exe"

    Info "building the desktop capture studio"
    if (Install-Package "vipercapture-gui") {
        Copy-Command "vipercapture-gui.exe"
    } else {
        Info "the desktop capture studio did not build; 'vipercapture gui' will open the web studio instead."
    }

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath -notlike "*$BinDir*") {
        [Environment]::SetEnvironmentVariable("Path", "$userPath;$BinDir", "User")
        Info "added $BinDir to your PATH (open a new terminal)"
    }

    Info "installing browser binaries"
    & (Join-Path $BinDir "vipercapture.exe") install-browsers

    Info "installed: $BinDir\vipercapture.exe"
    Info "run 'vipercapture' to start it and open the console, or 'vipercapture gui' for the desktop studio"
}
