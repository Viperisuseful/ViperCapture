"""Bridge from the Python releases (1.1.x and earlier) to the Rust build.

`vipercapture update` on a 1.1.x install downloads this repository, requires
a `launch.py` at its root, swaps the tree into `<prefix>/app`, and rewrites the
`vipercapture` command to run `python <prefix>/app/launch.py`. This file is
what that command now runs.

The first time it runs it builds the Rust binary from the source tree the
updater just installed, into `<prefix>/rust`, then forwards every command to
it. `vipercapture update` rebuilds from the latest master. Standard library
only: the interpreter is whatever Python ran the old updater.

Fresh installs do not use this file; they use scripts/install.sh or
scripts/install.ps1.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO_URL = "https://github.com/Viperisuseful/ViperCapture"
ROOT = Path(__file__).resolve().parent
WINDOWS = sys.platform == "win32"
EXE = "vipercapture.exe" if WINDOWS else "vipercapture"


def say(message: str) -> None:
    print(f"vipercapture: {message}", file=sys.stderr, flush=True)


CARGO_BIN = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo") / "bin"
# Keep in step with rust-version in Cargo.toml.
MIN_RUST_MINOR = 95


def find_tool(name: str) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    candidate = CARGO_BIN / (f"{name}.exe" if WINDOWS else name)
    return str(candidate) if candidate.is_file() else None


def rust_minor(rustc: str | None) -> int | None:
    if rustc is None:
        return None
    try:
        output = subprocess.run([rustc, "--version"], capture_output=True, text=True, check=False).stdout
    except OSError:
        return None
    parts = output.split()
    if len(parts) < 2 or not parts[1].startswith("1."):
        return None
    try:
        return int(parts[1].split(".")[1])
    except (IndexError, ValueError):
        return None


def bootstrap_toolchain() -> None:
    """Install Rust with the same steps the one-command installers use."""
    say("ViperCapture 1.2 and later are a native Rust application; setting up Rust.")
    env = {**os.environ, "VIPERCAPTURE_TOOLCHAIN_ONLY": "1"}
    if WINDOWS:
        script = ROOT / "scripts" / "install.ps1"
        command = ["powershell", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script)]
    else:
        script = ROOT / "scripts" / "install.sh"
        command = ["bash", str(script)]
    if subprocess.call(command, env=env) != 0:
        say("Rust setup did not finish; fix the problem above and run vipercapture again.")
        say("Or use the Docker image: ghcr.io/viperisuseful/vipercapture")
        sys.exit(1)


def require_cargo() -> str:
    # rustup's bin directory may not be on this process's PATH yet (a fresh
    # rustup install only updates PATH for new terminals).
    if CARGO_BIN.is_dir():
        os.environ["PATH"] = f"{CARGO_BIN}{os.pathsep}{os.environ.get('PATH', '')}"
    cargo = find_tool("cargo")
    if cargo is None or (rust_minor(find_tool("rustc")) or 0) < MIN_RUST_MINOR:
        bootstrap_toolchain()
        cargo = find_tool("cargo")
        if cargo is None:
            say("Cargo was not found after setting up Rust. Open a new terminal and run vipercapture again.")
            sys.exit(1)
        if (rust_minor(find_tool("rustc")) or 0) < MIN_RUST_MINOR:
            # The installer added a current stable toolchain without changing
            # the user's default; build with it.
            os.environ["RUSTUP_TOOLCHAIN"] = "stable"
    return cargo


def cargo_install(cargo: str, rust_root: Path, source: list[str]) -> bool:
    # Build outside the app tree: cargo would otherwise leave >1 GB of
    # intermediate artifacts in <prefix>/app/target. Kept after a failure so a
    # retry is incremental, removed after a successful build.
    build_dir = rust_root.parent / "build"
    command = [
        cargo, "install", "--locked", "--force",
        "--root", str(rust_root), "--target-dir", str(build_dir), *source,
    ]
    return subprocess.call(command) == 0


def install_all(cargo: str, rust_root: Path, source: list[str], gui_source: list[str]) -> None:
    """Build the CLI (required) and the desktop studio (best effort)."""
    if not cargo_install(cargo, rust_root, source):
        say("building ViperCapture failed; the output above has the details.")
        sys.exit(1)
    say("building the desktop capture studio...")
    if not cargo_install(cargo, rust_root, gui_source):
        say("the desktop capture studio did not build; 'vipercapture gui' will open the web studio instead.")
    shutil.rmtree(rust_root.parent / "build", ignore_errors=True)


def install_browsers(binary: Path) -> None:
    if subprocess.call([str(binary), "install-browsers"]) != 0:
        say("browser installation deferred; run 'vipercapture install-browsers' before first use.")


def run_checkout(args: list[str]) -> int:
    """A source checkout runs the binary straight from Cargo."""
    cargo = require_cargo()
    manifest = str(ROOT / "Cargo.toml")
    return subprocess.call([cargo, "run", "--quiet", "--release", "--manifest-path", manifest, "--bin", "vipercapture", "--", *args])


def forward(binary: Path, args: list[str]) -> int:
    if not WINDOWS:
        os.execv(str(binary), [str(binary), *args])
    process = subprocess.Popen([str(binary), *args])
    while True:
        try:
            return process.wait()
        except KeyboardInterrupt:
            # The console delivers Ctrl+C to the child too; let it shut down.
            continue


def main(args: list[str]) -> int:
    if (ROOT / ".git").exists():
        return run_checkout(args)

    rust_root = ROOT.parent / "rust"
    binary = rust_root / "bin" / EXE

    if args[:1] == ["update"]:
        if "--check" in args[1:]:
            say("run 'vipercapture update' to rebuild from the latest release source.")
            return 0
        ref = os.environ.get("VIPERCAPTURE_REF", "master")
        say(f"updating ViperCapture from {REPO_URL} ({ref})...")
        git = ["--git", REPO_URL, "--branch", ref]
        install_all(require_cargo(), rust_root, [*git, "vipercapture"], [*git, "vipercapture-gui"])
        say("update complete.")
        return 0

    if not binary.is_file():
        say("finishing the upgrade to the Rust build of ViperCapture.")
        say("this one-time build takes a few minutes.")
        install_all(require_cargo(), rust_root, ["--path", str(ROOT)], ["--path", str(ROOT / "gui")])
        install_browsers(binary)
        say("upgrade complete.")

    return forward(binary, args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
