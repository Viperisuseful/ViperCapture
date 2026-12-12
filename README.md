<p align="center"><img src="static/vipercapture-mark.svg" width="80" height="80" alt="ViperCapture logo"></p>

<h1 align="center">ViperCapture</h1>

<p align="center">The self-hosted browser rendering API.</p>

<p align="center"><a href="#install"><strong>Install</strong></a> · <a href="#documentation">Docs</a> · <a href="docs/api.md">API</a> · <a href="#docker">Docker</a> · <a href="https://github.com/Viperisuseful/ViperCapture/releases">Releases</a></p>

<p align="center"><img src="./.github/readme/hero.webp" width="100%" alt="ViperCapture web UI in dark mode with https://www.wikipedia.org, PNG output at 1280x720, full page off, GPU rendering off, and cookie consent set to reject non-essential on the left, and a finished capture of the Wikipedia portal in the Result panel on the right"></p>

ViperCapture renders web pages on your own machine. The JSON API and the `vipercapture capture` command take a URL, raw HTML, or Markdown and return screenshots, PDFs, video, rendered HTML, Markdown, or page metadata. The web UI and desktop capture studio capture a URL in a few clicks.

If you are moving from ScreenshotOne or Urlbox, compatibility adapters at `GET /take` and `POST /compat/urlbox/v1/render/{sync,async}` accept their common request options. The [compatibility matrix](docs/compatibility.md) lists what matches, and the [migration guide](docs/migration-screenshotone-urlbox.md) covers the rest.

## What you get

- **Three browser engines.** Render with Chromium, Firefox, or WebKit in a fresh isolated context per request.
- **Images, PDFs, video, and page data.** Output PNG, JPEG, WebP, AVIF, PDF, rendered HTML, Markdown, JSON metadata with CSS-selector extraction, or WebM, MP4, and GIF video. One page load can return a ZIP with side artifacts and up to five named thumbnails.
- **Actions, waits, and cleanup.** Click, hover, fill, select, scroll, wait on selectors or images, and assert page content before capture. Built-in rules block ads, trackers, and chat widgets, and the vendored AutoConsent rules answer cookie consent dialogs.
- **Async jobs, schedules, and webhooks.** Queue durable work at `POST /v1/jobs`, batch up to 100 items at `POST /v1/jobs/bulk`, or run five-field cron schedules in any IANA timezone. Set a webhook secret to get HMAC-SHA256 signed callbacks. The bundled SQLite job and schedule stores run by default on Linux, macOS, and Docker. Native Windows turns both off by default because POSIX file modes do not set private Windows ACLs; to use them there, run Docker, or set `VIPERCAPTURE_ASYNC_JOBS=1` and `VIPERCAPTURE_SCHEDULES=1` with `VIPERCAPTURE_JOB_SECRET` (and optionally S3-compatible storage), as described in [async jobs](docs/async-jobs.md).
- **Local or S3-compatible storage.** Save job results locally or write them to AWS S3, Cloudflare R2, MinIO, or Backblaze B2.
- **Visual diffs and baselines.** Compare two images at `POST /v1/diff` for a ZIP report with pixel counts and a highlighted diff image, or store project baselines.
- **Projects and API keys.** Enable the optional control plane for hashed API keys, quotas, and encrypted browser profiles.
- **Metrics and logging.** `GET /metrics` serves Prometheus metrics, and `RUST_LOG` controls structured `tracing` logs.
- **MIT licensed.** The JSON API follows semantic versioning, and the self-hosted engine runs with no hosted account.

## Install

Video output needs a full FFmpeg build on `PATH` (or pointed to by `VIPERCAPTURE_FFMPEG`) with the `libvpx`, `libvpx-vp9`, and `libx264` encoders. Get it from your package manager or the [FFmpeg download page](https://ffmpeg.org/download.html). The Docker image includes FFmpeg. See [self-hosting](docs/self-hosting.md) for desktop studio setup, local limits, GPU rendering, and production settings.

### Command line

On Linux or macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.sh | bash
```

On Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.ps1 | iex
```

Both installers build the Rust binary from source with Cargo. If Rust 1.95 or newer is missing, they install it through [rustup](https://rustup.rs) first, along with the Visual Studio C++ Build Tools on Windows (Linux needs a C compiler such as `build-essential`; macOS needs the Xcode Command Line Tools). They also build the desktop capture studio (`vipercapture-gui`) when the platform's windowing libraries are present. They then place `vipercapture` in `~/.local/bin` on Linux/macOS or `%USERPROFILE%\.vipercapture\bin` on Windows (updating your user `PATH`), and run `vipercapture install-browsers` to download Chromium, Firefox, and WebKit. For a zero-build setup, use the Docker image instead.

Run `vipercapture`. The first run downloads the browsers; every run starts the API at `http://127.0.0.1:8787/v1`, opens the web UI at `http://127.0.0.1:8787` in your browser, and stays attached until `Ctrl+C` (or `vipercapture kill` from another terminal). Running it again while a server is up just opens that server. `vipercapture gui` opens the GPU-accelerated desktop capture studio on Linux, macOS, and Windows, building it once if the installer could not, and falls back to the web studio when it cannot be built.

| Command | Action |
| --- | --- |
| `vipercapture serve [--host HOST] [--port PORT]` | Start the HTTP API and web UI in the foreground without opening a browser (default `http://127.0.0.1:8787`). Set `VIPERCAPTURE_ADMIN_TOKEN` and `VIPERCAPTURE_CONTROL_SECRET` before binding a non-loopback `--host`. |
| `vipercapture install-browsers` | Download the Chromium, Firefox, and WebKit browser builds used by the service. |
| `vipercapture capture URL [--output FILE]` | Capture a URL, `--html`/`--html-file`, or `--markdown`/`--markdown-file` through the API and write it to `FILE` (also supports `--from-json`, `--preset`, `--format`, `--engine`, `--viewport`, `--cookie`, `--header`, `--proxy`, `--diagnostics`, `--click`, and `--js`). |
| `vipercapture jobs list\|status\|logs\|cancel\|download` | List, inspect, read or follow logs for, cancel, or download async jobs under `/v1/jobs`. |
| `vipercapture schedules create\|list\|get\|update\|delete` | Manage five-field cron schedules under `/v1/schedules`. |
| `vipercapture profiles create\|import\|delete` | Manage encrypted persistent browser profiles under `/v1/profiles`. |
| `vipercapture baselines save\|list\|delete\|compare` | Manage project visual baselines under `/v1/baselines`. |
| `vipercapture preset list\|show\|save\|delete` | Manage saved local capture presets. |
| `vipercapture admin projects\|keys\|audit\|status` | Administer control-plane projects, API keys, audit logs, and operator status. |
| `vipercapture gui` | Open the GPU-accelerated desktop capture studio, starting a background server if none is running. |
| `vipercapture kill` | Stop every running local ViperCapture server, whatever its port (including 1.1.x servers). |
| `vipercapture update` | Rebuild the CLI and the desktop studio from the latest release source. |
| `vipercapture --version` (`-V`) | Print the installed ViperCapture version. |

Upgrading from 1.1.x: run `vipercapture update` as before. The next `vipercapture` command sets up Rust if needed, builds the Rust binary once, and then runs it; from then on the `vipercapture` command runs the binary directly and `vipercapture update` rebuilds from the latest source. Data stays in `~/.vipercapture`.

### Docker

Run the published image (the container listens on port `8000` and stores data in `/data`):

```bash
docker run --rm --init -p 127.0.0.1:8000:8000 -v vipercapture-data:/data ghcr.io/viperisuseful/vipercapture:1.2.2
```

Or build and run with Compose from a clone of this repository:

```bash
docker compose up --build
```

Compose binds to loopback (`http://127.0.0.1:8000`) by default and keeps durable queue state, encryption keys, schedules, cache entries, and local artifacts in a named volume.

### From source

This path needs a Rust toolchain (1.95 or newer) and FFmpeg.

```bash
git clone https://github.com/Viperisuseful/ViperCapture.git
cd ViperCapture
cargo build --release
./target/release/vipercapture install-browsers
./target/release/vipercapture serve
```

The binary is self-contained: the service, the CLI, the job workers, and the scheduler all ship in one executable.

## Your first capture

Send a JSON request to `POST /v1/render` (use port `8000` if running via Docker):

```bash
curl --fail-with-body http://127.0.0.1:8787/v1/render \
  -H 'Content-Type: application/json' \
  -d '{
    "url": "https://example.com",
    "output": "png",
    "full_page": false,
    "viewport": {"width": 1280, "height": 720},
    "actions": [{"type": "hide", "selector": ".newsletter"}],
    "cleanup": {"block_ads": true, "consent_mode": "reject"},
    "assertions": {"content_includes": ["Example Domain"]}
  }' --output example.png
```

Or capture a page from the CLI:

```bash
vipercapture capture https://example.com --output example.png --viewport 1440 900 --full-page false
```

Stdout is the saved file path, and `vipercapture capture --help` lists every flag. Pass `--server http://127.0.0.1:8000` when targeting the Docker container.

## "Is this a hosted service?"

No. This repository holds the MIT-licensed rendering engine, JSON API, CLI, and browser UI that you run on your own hardware.

Accounts, billing, credits, and hosted infrastructure belong to a separate product. Async jobs, cron schedules, S3 storage, visual diffs, and project API keys all live in this repository.

## Documentation

- [Full feature list](docs/features.md)
- [API and workflows](docs/api.md)
- [Async jobs and storage](docs/async-jobs.md)
- [Projects, API keys, and observability](docs/platform.md)
- [Self-hosting and production setup](docs/self-hosting.md)
- [ScreenshotOne and Urlbox compatibility matrix](docs/compatibility.md)
- [Migrating from ScreenshotOne or Urlbox](docs/migration-screenshotone-urlbox.md)
- [Authorizing ViperCapture through Cloudflare or a WAF](docs/site-access.md)
- [Public API deployment example](deploy/public-api)

[All docs](docs/README.md) has the full list.

For harder bot challenges, see [ViperCapture Stealth](https://github.com/Viperisuseful/ViperCapture-Stealth), a separate fork. It is not a universal Cloudflare bypass.

## Contributing

- Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request or proposing a large feature.
- Keep pull requests small and focused on one change.
- Run `cargo test -p vipercapture`, build the frontend, and run `scripts/smoke.py --base-url ...` before submitting.
- Report security issues privately per [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). AutoConsent assets under `vendor/autoconsent` keep their upstream license and attribution.
