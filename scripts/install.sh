#!/usr/bin/env bash
# Install the vipercapture command for the current user.
#
# Linux and macOS:
#   curl -fsSL https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.sh | bash
#
# ViperCapture is a Rust application. The installer builds the binary from
# source with Cargo, installing Rust through rustup (https://rustup.rs) first
# when it is missing or older than ViperCapture needs. VIPERCAPTURE_REF
# selects a git ref. VIPERCAPTURE_SOURCE installs a local checkout instead.
# VIPERCAPTURE_TOOLCHAIN_ONLY=1 sets up Rust and stops (used by launch.py when
# a 1.1.x install upgrades).
set -euo pipefail

ref="${VIPERCAPTURE_REF:-master}"
prefix="${VIPERCAPTURE_HOME:-$HOME/.vipercapture}"
bin_dir="${VIPERCAPTURE_BIN_DIR:-$HOME/.local/bin}"
source_dir="${VIPERCAPTURE_SOURCE:-}"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
# Keep in step with rust-version in Cargo.toml.
min_rust_minor=95

info() { printf 'vipercapture: %s\n' "$*"; }
fail() { printf 'vipercapture: %s\n' "$*" >&2; exit 1; }

rust_minor() {
    rustc --version 2>/dev/null | sed -n 's/^rustc 1\.\([0-9][0-9]*\)\..*/\1/p'
}

install_rustup() {
    command -v curl >/dev/null 2>&1 || fail "curl is required to install Rust. Install curl and run the installer again."
    info "installing Rust with rustup (https://rustup.rs)"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | sh -s -- -y --profile minimal --default-toolchain stable \
        || fail "Rust installation failed; the output above has the details."
}

cargo_works() {
    command -v cargo >/dev/null 2>&1 && cargo --version >/dev/null 2>&1
}

ensure_rust() {
    # Prefer rustup's toolchain: a version-manager shim (mise, asdf) earlier
    # on PATH can exist without a configured Rust and fail on every call.
    if [ -x "$cargo_home/bin/cargo" ]; then
        export PATH="$cargo_home/bin:$PATH"
    fi
    if ! cargo_works && [ -f "$cargo_home/env" ]; then
        . "$cargo_home/env"
    fi
    if ! cargo_works; then
        install_rustup
        . "$cargo_home/env"
        export PATH="$cargo_home/bin:$PATH"
    fi
    cargo_works || fail "cargo does not run after installing Rust. Open a new terminal and run the installer again."
    local minor
    minor="$(rust_minor)"
    if [ -z "$minor" ] || [ "$minor" -lt "$min_rust_minor" ]; then
        command -v rustup >/dev/null 2>&1 \
            || fail "ViperCapture needs Rust 1.$min_rust_minor or newer, but $(rustc --version 2>/dev/null || echo 'an unknown version') is installed without rustup. Upgrade it with your package manager, or remove it and run the installer again to get rustup."
        info "updating the Rust stable toolchain (ViperCapture needs 1.$min_rust_minor or newer)"
        rustup toolchain install stable --profile minimal
        # Build with stable without changing the user's default toolchain.
        export RUSTUP_TOOLCHAIN=stable
    fi
    info "using $(rustc --version)"
}

ensure_linker() {
    if [ "$(uname -s)" = "Darwin" ]; then
        if ! xcode-select -p >/dev/null 2>&1; then
            xcode-select --install >/dev/null 2>&1 || true
            fail "Rust needs the Xcode Command Line Tools. Finish the installation dialog that just opened, then run the installer again."
        fi
    elif ! command -v cc >/dev/null 2>&1; then
        fail "Rust needs a C compiler to build ViperCapture. Install one and run the installer again:
  Debian/Ubuntu: sudo apt install build-essential
  Fedora:        sudo dnf install gcc
  Arch:          sudo pacman -S base-devel"
    fi
}

# cargo install <package> from the local checkout or the git ref.
cargo_install() {
    local package="$1"
    if [ -n "$source_dir" ]; then
        local path="$source_dir"
        [ "$package" = "vipercapture-gui" ] && path="$source_dir/gui"
        cargo install --locked --force --path "$path" --root "$prefix"
    else
        cargo install --locked --force --git "https://github.com/Viperisuseful/ViperCapture" --branch "$ref" --root "$prefix" "$package" 2>/dev/null \
            || cargo install --locked --force --git "https://github.com/Viperisuseful/ViperCapture" --rev "$ref" --root "$prefix" "$package"
    fi
}

link_command() {
    local name="$1"
    local target="$prefix/bin/$name"
    local link="$bin_dir/$name"
    # Never link a binary onto itself (bin_dir may be the cargo root's bin).
    if [ "$(cd "$(dirname "$target")" && pwd -P)" = "$(cd "$bin_dir" && pwd -P)" ]; then
        return
    fi
    ln -sfn "$target" "$link"
}

install_from_cargo() {
    mkdir -p "$bin_dir" "$prefix"
    # cargo install builds under the system temp directory by default, which
    # is a small tmpfs on many Linux systems; build next to the install.
    local own_target=""
    if [ -z "${CARGO_TARGET_DIR:-}" ]; then
        export CARGO_TARGET_DIR="$prefix/build"
        own_target=1
    fi
    if [ -n "$source_dir" ]; then
        info "building from local checkout $source_dir (this takes a few minutes)"
    else
        info "building from git ref $ref (this takes a few minutes)"
    fi
    cargo_install vipercapture || fail "building ViperCapture failed; the output above has the details."
    link_command vipercapture

    info "building the desktop capture studio"
    if cargo_install vipercapture-gui; then
        link_command vipercapture-gui
    else
        info "the desktop capture studio did not build; 'vipercapture gui' will open the web studio instead."
        if [ "$(uname -s)" = "Linux" ]; then
            info "it needs the Wayland/X11 development libraries, e.g. on Debian/Ubuntu:"
            info "  sudo apt install libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libssl-dev"
        fi
    fi
    if [ -n "$own_target" ]; then
        rm -rf "$CARGO_TARGET_DIR"
    fi
}

ensure_linker
ensure_rust
if [ -n "${VIPERCAPTURE_TOOLCHAIN_ONLY:-}" ]; then
    exit 0
fi
install_from_cargo

info "installing browser binaries"
"$prefix/bin/vipercapture" install-browsers || info "browser installation deferred; run 'vipercapture install-browsers' before first use"

info "installed: $bin_dir/vipercapture"
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) info "add $bin_dir to your PATH to run vipercapture from any terminal" ;;
esac
info "run 'vipercapture' to start it and open the console, or 'vipercapture gui' for the desktop studio"
