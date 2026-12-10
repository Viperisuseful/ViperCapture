#!/usr/bin/env bash
# Install the vipercapture command for the current user.
#
# Linux and macOS:
#   curl -fsSL https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.sh | bash
#
# ViperCapture is a Rust application. The installer prefers a prebuilt
# release binary and falls back to building from source with Cargo.
# VIPERCAPTURE_REF selects a git ref. VIPERCAPTURE_SOURCE installs a local
# checkout instead.
set -euo pipefail

ref="${VIPERCAPTURE_REF:-master}"
prefix="${VIPERCAPTURE_HOME:-$HOME/.vipercapture}"
bin_dir="${VIPERCAPTURE_BIN_DIR:-$HOME/.local/bin}"
source_dir="${VIPERCAPTURE_SOURCE:-}"

info() { printf 'vipercapture: %s\n' "$*"; }
fail() { printf 'vipercapture: %s\n' "$*" >&2; exit 1; }

mkdir -p "$bin_dir" "$prefix"

install_from_cargo() {
    command -v cargo >/dev/null 2>&1 || fail "Cargo is required to build ViperCapture from source. Install Rust from https://rustup.rs or use the Docker image ghcr.io/viperisuseful/vipercapture."
    if [ -n "$source_dir" ]; then
        info "building from local checkout $source_dir"
        cargo install --locked --path "$source_dir" --root "$prefix"
    else
        info "building from git ref $ref"
        cargo install --locked --git "https://github.com/Viperisuseful/ViperCapture" --branch "$ref" --root "$prefix" 2>/dev/null \
            || cargo install --locked --git "https://github.com/Viperisuseful/ViperCapture" --rev "$ref" --root "$prefix"
    fi
    ln -sf "$prefix/bin/vipercapture" "$bin_dir/vipercapture"
}

install_from_cargo

info "installing browser binaries"
"$bin_dir/vipercapture" install-browsers || info "browser installation deferred; run 'vipercapture install-browsers' before first use"

info "installed: $bin_dir/vipercapture"
info "try: vipercapture capture --url https://example.com --output png > capture.png"
