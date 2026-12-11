# Contributing to ViperCapture

This guide covers how to set up a local development checkout and submit focused fixes, documentation updates, and small features to the open-source rendering engine.

## Scope

This repository holds the public rendering engine, JSON API, CLI, desktop capture studio, and local web UI. Accounts, authentication, billing, credits, and hosted infrastructure live in a separate product and are not accepted here.

Open an issue to discuss large features or architectural changes before writing code. Report security vulnerabilities privately per [SECURITY.md](SECURITY.md).

## Set up the repository

Install Rust 1.95 or newer from [rustup.rs](https://rustup.rs):

```bash
git clone https://github.com/YOUR_USERNAME/ViperCapture.git
cd ViperCapture
cargo run -- serve
```

`cargo run -- serve` is the development startup path; end users install the `vipercapture` CLI as described in [README.md](README.md). The first run downloads the Chromium, Firefox, and WebKit browser builds; `vipercapture install-browsers` performs that step explicitly.

A full checkout builds the API and CLI together:

```bash
cargo build
./target/debug/vipercapture install-browsers
```

On Windows, run `target\debug\vipercapture.exe install-browsers`. The desktop capture studio is a separate workspace member built with `cargo build --release -p vipercapture-gui`.

## Prepare a change

Keep each pull request limited to one change and include:

- What changed and why
- How to reproduce the original problem
- How you tested the change

Keep the engine's security boundaries intact: public HTTP and HTTPS targets in hosted mode, redirect and DNS checks, same-origin routing for custom headers, strict request validation, and bounded browser work. Never commit secrets, cookies, private URLs, generated captures, virtual environments, or browser binaries.

### Repository map

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | Binary entry point and CLI dispatch |
| `src/server.rs` | HTTP API routes, middleware, and the local web UI |
| `src/cli.rs` | `vipercapture` companion subcommands (`capture`, `jobs`, `schedules`, `admin`, and others) |
| `src/contract.rs` | Request schema and validation |
| `src/engine.rs` | Browser rendering pipeline and network controls |
| `src/net_policy.rs` | Hosted-mode network policy: address classification, origin validation, DNS resolution |
| `src/error.rs` | Stable API error envelopes |
| `src/async_jobs.rs` | Durable queue, worker lifecycle, webhook delivery, and encryption |
| `src/control_plane.rs` | Projects, API keys, quotas, leases, and encrypted profiles |
| `src/schedules.rs` | Cron schedules |
| `gui/` | `vipercapture-gui` desktop capture studio |
| `frontend/` | Web UI source, built with npm and embedded in the binary |
| `templates/` and `static/` | Server-rendered pages and assets |
| `tests/` | Rust integration and parity tests |

## Check a change

Format, lint, test, build the frontend, and run the cross-browser smoke check before opening a pull request:

```bash
cargo fmt --check
cargo clippy -p vipercapture --all-targets -- -D clippy::correctness
cargo test
npm ci --prefix frontend
npm run lint --prefix frontend
npm run build --prefix frontend
./target/debug/vipercapture install-browsers
python3 scripts/smoke.py
```

The smoke check spawns a throwaway server from `target/debug` on a random port; pass `--base-url` to run it against a server you already have up. On Windows, run the same commands from a shell with Cargo and Python on `PATH`. Keep checks deterministic and avoid depending on live third-party sites.

By submitting a contribution, you agree to license it under the repository's [MIT License](LICENSE).
