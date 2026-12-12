# Self-host ViperCapture

This repository holds the MIT-licensed rendering engine, web UI, CLI, desktop capture studio, JSON API, local and S3-compatible storage, schedules, signed delivery, diagnostics, and video pipeline. Managed cloud accounts, billing, credits, referrals, deployment configs, and production secrets live outside this repository.

## Install locally

The installers set up Rust 1.95 or newer through [rustup](https://rustup.rs) when it is missing (with the Visual Studio C++ Build Tools on Windows; Linux needs a C compiler and macOS the Xcode Command Line Tools). Install a full FFmpeg build from your operating system package manager or the [FFmpeg download page](https://ffmpeg.org/download.html). Verify that `ffmpeg -encoders` lists `libvpx`, `libvpx-vp9`, and `libx264` (or set `VIPERCAPTURE_FFMPEG` to point to a full FFmpeg binary). Hardware GPU video encoding also requires the matching vendor encoder and driver. The Docker image includes FFmpeg and all browser runtime libraries.

On Linux or macOS:

```bash
curl -fsSL https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.sh | bash
```

On Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/Viperisuseful/ViperCapture/master/scripts/install.ps1 | iex
```

Both installers build the `vipercapture` binary (and, best effort, the `vipercapture-gui` desktop studio) from source with `cargo install --locked` and run `vipercapture install-browsers` to download Chromium, Firefox, and WebKit. Set `VIPERCAPTURE_REF` to install a specific git ref or `VIPERCAPTURE_SOURCE` to build from a local checkout.

- On Linux and macOS, the installer symlinks `vipercapture` into `~/.local/bin` (override with `VIPERCAPTURE_BIN_DIR`). Ensure `~/.local/bin` is on your `PATH`.
- On Windows PowerShell, the installer copies `vipercapture.exe` to `%USERPROFILE%\.vipercapture\bin` and adds it to your user `Path` (open a new terminal to pick it up).

Start the local server:

```bash
vipercapture serve
```

Running `vipercapture` with no arguments installs the browsers on first use, starts the service on `http://127.0.0.1:8787` (API at `/v1`, web UI at `/`), opens the web UI in your browser, and logs requests until you press `Ctrl+C` (or run `vipercapture kill` from another terminal). If a ViperCapture server is already listening there, it opens that one instead. Set `VIPERCAPTURE_NO_BROWSER=1` to skip opening the browser. Local data (jobs, schedules, cache, presets) lives in `~/.vipercapture` unless `VIPERCAPTURE_DATA_DIR` is set.

### Local commands

| Command | Action |
| --- | --- |
| `vipercapture serve [--host HOST] [--port PORT]` | Start the HTTP API and web UI (default `http://127.0.0.1:8787`). |
| `vipercapture install-browsers` | Download the Playwright Chromium, Firefox, and WebKit browser builds used by the service. |
| `vipercapture capture URL [--output FILE]` | Capture a URL, `--html`/`--html-file`, or `--markdown`/`--markdown-file` through the API and print the saved path. |
| `vipercapture jobs list\|status\|logs\|cancel\|download` | List, inspect, read or follow logs for, cancel, or download async jobs under `/v1/jobs`. |
| `vipercapture schedules create\|list\|get\|update\|delete` | Manage five-field cron schedules under `/v1/schedules`. |
| `vipercapture profiles create\|import\|delete` | Manage encrypted persistent browser profiles under `/v1/profiles`. |
| `vipercapture baselines save\|list\|delete\|compare` | Manage project visual baselines under `/v1/baselines`. |
| `vipercapture preset list\|show\|save\|delete` | Manage saved local capture presets (`~/.vipercapture/presets.json`). |
| `vipercapture admin projects\|keys\|audit\|status` | Manage control-plane projects, API keys, audit logs, and operator status. |
| `vipercapture gui` | Open the GPU-accelerated desktop capture studio (built on first use if missing; falls back to the web studio). |
| `vipercapture kill` | Stop every running local ViperCapture server gracefully. |
| `vipercapture update [--check]` | Rebuild the CLI and desktop studio from the latest release source. |
| `vipercapture --version` (`-V`) | Print the installed ViperCapture version. |

Global options `--server <URL>` (default `http://127.0.0.1:8787`) and `--api-key <TOKEN>` apply to all subcommands. When `--api-key` is omitted, the CLI reads `VIPERCAPTURE_API_KEY` and falls back to `VIPERCAPTURE_ADMIN_TOKEN`.

Before binding `vipercapture serve --host` to a non-loopback address, enable the control plane (`VIPERCAPTURE_ADMIN_TOKEN` and `VIPERCAPTURE_CONTROL_SECRET`, at least 32 bytes each) or put the service behind an authenticated reverse proxy.

### Desktop capture studio (`gui`)

`vipercapture gui` launches the optional GPU-accelerated desktop capture studio (`vipercapture-gui`), built with `gpui-kit`. It is a separate binary in the Cargo workspace. The one-line installers and `vipercapture update` build it next to `vipercapture`, and `vipercapture gui` builds it on first use when it is missing (set `VIPERCAPTURE_NO_GUI_BUILD=1` to skip that and open the web studio). To build it from a clone of the repository:

```bash
cargo build --release -p vipercapture-gui
```

On Linux, building `vipercapture-gui` requires system development headers for XKB, Vulkan, and Wayland (for example on Debian/Ubuntu: `libxkbcommon-dev libxkbcommon-x11-dev libvulkan-dev libwayland-dev`). Place `target/release/vipercapture-gui` next to `vipercapture` or on your `PATH`, then run `vipercapture gui`.

The studio checks `http://127.0.0.1:8787/health`, starts a local `vipercapture serve` process on demand if none is running, and provides controls for format (`png`, `jpeg`, `webp`, `avif`, `pdf`, `html`, `markdown`, `metadata`), viewport presets (HD, Full HD, Phone, Tablet, 2K, 4K), full-page capture, settle delay, and local capture history with previews.

### Stop running instances

`vipercapture kill` stops every local ViperCapture server. Each `vipercapture serve` writes a random shutdown token (unless `VIPERCAPTURE_SHUTDOWN_TOKEN` is set) to `<VIPERCAPTURE_DATA_DIR>/shutdown-token` and a runtime record with its address to `<VIPERCAPTURE_DATA_DIR>/runtime/`, so `kill` finds servers on any port. It posts the token to `/__vipercapture__/shutdown`, falls back to signalling the server process, and also stops 1.1.x Python servers. When nothing is running it says so and exits 0.

### Linux system libraries

On headless Linux systems, Playwright browser binaries require system shared libraries (fonts, GTK/NSS/Mesa/GStreamer libraries, and `xvfb`). If a browser fails to launch after `vipercapture install-browsers`, install the Playwright browser dependencies for your distribution (see the `Dockerfile` for the exact Debian 12 package list) or run the published Docker image, which bundles every browser dependency and FFmpeg.

### Run from a clone

Clone the repository and build the release binary with Cargo (Rust 1.95 or newer):

```bash
git clone https://github.com/Viperisuseful/ViperCapture.git
cd ViperCapture
cargo build --release
./target/release/vipercapture install-browsers
./target/release/vipercapture serve
```

The release binary is self-contained: the service, CLI, job workers, and scheduler ship in one executable. `vipercapture install-browsers` downloads the browser builds once; after that the service starts in well under a second.

### Run with Docker

Build and start the local Compose stack:

```bash
docker compose up --build
```

You can also pull the published container image from GitHub Container Registry:

```bash
docker pull ghcr.io/viperisuseful/vipercapture:1.2.2
```

The container listens on port `8000` (`http://127.0.0.1:8000`) and stores data in `/data` (`VIPERCAPTURE_DATA_DIR=/data`). By default, Compose binds only to loopback and keeps queue state, encryption keys, schedules, cache entries, and local artifacts in a named volume. Review the production security section below before exposing the container to a network, and set separate `VIPERCAPTURE_ADMIN_TOKEN` and `VIPERCAPTURE_CONTROL_SECRET` values before serving multiple tenants.

## Send render requests

Start the service (`vipercapture serve`, listening on `http://127.0.0.1:8787`, or Docker on `http://127.0.0.1:8000`) before calling `vipercapture capture`. `vipercapture capture` prints the saved file path to stdout on success and one JSON object to stderr on failure. Exit code `0` means the command succeeded, `2` means it failed CLI validation, and `1` means the capture or network call failed.

Useful capture flags include `--from-json` (base request JSON file or `-` for stdin; CLI flags override fields from the file), `--preset`, `--html`/`--html-file`, `--markdown`/`--markdown-file`, `--output` (`-o`), `--format`, `--engine`, `--viewport WIDTH HEIGHT`, `--scale`, `--device`, `--full-page true|false`, `--selector`, `--clip X Y W H`, `--wait`, `--wait-text`, `--css`/`--css-file`, `--header`, `--cookie`, `--proxy`, `--consent`, `--diagnostics true|false`, `--click`, `--js`, `--server`, and `--api-key`. Run `vipercapture capture --help` for the complete list. Pass `--server http://127.0.0.1:8000` when targeting the Docker container.

Synchronous `POST /v1/render` calls return the artifact directly along with `X-Request-Id` and `X-ViperCapture-*` headers for queue time, render time, dimensions, navigation status, and cache outcome. See [Read diagnostic response headers](#read-diagnostic-response-headers).

For captures that must survive a dropped connection, submit the same render payload to `POST /v1/jobs`, poll `GET /v1/jobs/{id}`, download `GET /v1/jobs/{id}/result`, or configure a signed callback with `delivery.webhook_url`.

| Endpoint | Purpose |
| --- | --- |
| `POST /v1/jobs/bulk` | Best-effort submission of up to 100 independently idempotent jobs |
| `POST/GET/PATCH/DELETE /v1/schedules` | Encrypted five-field cron schedules in any IANA timezone |
| `POST /v1/signed-url` | Mint an expiring HMAC render link |
| `GET /v1/render/signed` | Render through a verified signed link |
| `POST /v1/diff` | Compare two images and download a deterministic report ZIP |
| `PUT/GET/POST /v1/baselines` | Store project baselines and compare review bundles |
| `POST/DELETE /v1/profiles` | Manage encrypted Playwright storage-state profiles |
| `POST /v1/profiles/import` | Import pasted `Cookie` headers or browser-exported session files |
| `GET /take` | ScreenshotOne-compatible common-options adapter |
| `POST /compat/urlbox/v1/render/{sync,async}` | Urlbox-compatible sync and async adapters |

## Use proxies, sessions, and CAPTCHA hooks

Self-hosted renders can route an isolated browser context through an HTTP, HTTPS, SOCKS4, or SOCKS5 proxy. Pass credentials in separate fields instead of embedding them in the proxy URL:

```json
{
  "url": "https://example.com",
  "network": {
    "proxy": {
      "server": "socks5://proxy.example:1080",
      "username": "account-zone-residential",
      "password": "secret"
    }
  }
}
```

With the project control plane enabled, `POST /v1/profiles/import` normalizes Playwright storage state, Cookie-Editor JSON, Netscape `cookies.txt`, or a pasted `Cookie` header into an encrypted profile. Pass the returned `id` as `profile_id` on later renders. Imports keep `localStorage` and partitioned cookies when the source format provides them.

ViperCapture detects blocking CAPTCHA and bot interstitials, but it never solves or bypasses them. This repository runs standard Playwright and does not claim a Cloudflare bypass. For Patchright and harder Turnstile challenge handling, see the separate [ViperCapture Stealth](https://github.com/Viperisuseful/ViperCapture-Stealth) fork (`0.1.0-beta`) and its [Stealth mode README section](https://github.com/Viperisuseful/ViperCapture-Stealth#stealth-mode--patchright). Stealth is not a universal Cloudflare bypass.

The default `captcha.action` is `error`. Set `captcha.action` to `capture` to render the challenge page as displayed. Operators can also register an approved external command with `VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND` and opt in per request with `captcha.action: "external"`. See the [platform guide](platform.md) for the stdin/exit-code contract and timeout behavior. An authorized caller can also complete an access flow outside ViperCapture with an independent tool and start a fresh render using short-lived, target-scoped session state. ViperCapture ships no provider integration, credentials, solver, or bypass service. If a site you control blocks the renderer, follow the least-privilege [Cloudflare and WAF authorization guide](site-access.md).

## Configure storage and webhooks

Set `VIPERCAPTURE_S3_BUCKET`, `AWS_ACCESS_KEY_ID`, and `AWS_SECRET_ACCESS_KEY` (plus optional `AWS_SESSION_TOKEN`) to write job results through the built-in S3-compatible adapter instead of local files. Cloudflare R2, MinIO, and Backblaze B2 also take `VIPERCAPTURE_S3_ENDPOINT_URL` and, when required by the provider, path-style addressing (`VIPERCAPTURE_S3_ADDRESSING_STYLE=path`). Use `docker-compose.s3.yml` for a local MinIO setup:

```bash
export MINIO_ROOT_PASSWORD='replace-with-at-least-a-long-random-secret'
docker compose -f docker-compose.yml -f docker-compose.s3.yml up --build
```

Set `VIPERCAPTURE_WEBHOOK_SECRET` to turn on webhook callbacks. ViperCapture signs canonical JSON bodies with HMAC-SHA256 in `X-ViperCapture-Webhook-Signature` and sends timestamp and event-ID headers for verification and deduplication. It rejects private callback targets unless the operator explicitly opts in, pins resolved public DNS addresses for the life of each callback connection to block DNS rebinding, and keeps pending callbacks in an encrypted outbox across restarts.

## Secure the service

Keep the server on loopback, set both `VIPERCAPTURE_ADMIN_TOKEN` and `VIPERCAPTURE_CONTROL_SECRET` (at least 32 bytes each), or put every route behind one authenticated, rate-limited reverse proxy. When the control plane is off, job and schedule UUIDs locate resources but do not authorize access.

Hosted mode rejects targets and redirects that resolve to private addresses during validation, along with unsafe subresources, cross-origin credential headers, custom proxies, and cross-site cookies. Because browser DNS can change after validation, pair hosted mode with host or container egress rules that block private ranges and cloud metadata endpoints. Self-host mode permits internal targets and proxies, so isolate Chromium accordingly.

JavaScript actions stay off unless you set `VIPERCAPTURE_ALLOW_SCRIPTS=1`. Render inputs can carry credentials and private page data. ViperCapture encrypts async and scheduled inputs with AES-GCM and erases them at terminal states, but diagnostic console logs and recorded browser video can still capture sensitive content. Protect those outputs with the same controls as the source page.

## Configure a production deployment

- Put hosted mode behind a rate-limited reverse proxy.
- Run one application process. All three engines warm in the background at boot: Chromium scales to a small pool controlled by `VIPERCAPTURE_BROWSER_POOL_SIZE` (about half of concurrency by default), and Firefox and WebKit warm one instance each (relaunching on demand if disconnected).
- `VIPERCAPTURE_MAX_CONCURRENCY` defaults to a CPU-sized value from 2 to 8. Set it to `1` until you measure memory and swap use on large or full-page captures.
- `VIPERCAPTURE_BROWSER_RECYCLE_RENDERS` defaults to `1000` (set to `0` for controlled diagnostics).
- Image cache entries expire after 24 hours by default (`VIPERCAPTURE_CACHE_TTL_SECONDS`).
- Apply container or systemd memory, PID, and CPU limits.
- Enforce host or container egress rules that block private IP ranges and cloud metadata endpoints.
- Keep credentials out of the repository and out of browser-facing JavaScript.
- Protect all `/v1/jobs` routes with the same reverse-proxy authentication as `/v1/render`, because job UUIDs are not access control.

## Local render limits

Local installs default to 500,000,000 output pixels, 16,384 CSS pixels for viewport width and height, 100,000 CSS pixels of full-page height, and 1 GiB of encoded output. These are upper safety bounds. Individual machines, pages, browser builds, or codecs can fail below them. A decoded RGBA image needs about four bytes per output pixel, and Chromium plus the encoder need extra working memory. Keep concurrency at `1` for very large captures.

Remote self-hosters should size these limits to their container or VM rather than exposing local defaults unchanged. These values set conservative hosted limits:

```bash
VIPERCAPTURE_MAX_PIXELS=50000000
VIPERCAPTURE_MAX_WIDTH=7680
VIPERCAPTURE_MAX_HEIGHT=4320
VIPERCAPTURE_MAX_FULL_PAGE_HEIGHT=20000
VIPERCAPTURE_MAX_OUTPUT_BYTES=52428800
VIPERCAPTURE_MAX_CONCURRENCY=1
VIPERCAPTURE_BROWSER_POOL_SIZE=1
VIPERCAPTURE_BROWSER_RECYCLE_RENDERS=1000
VIPERCAPTURE_CACHE_TTL_SECONDS=86400
```

Put them in the `.env` file beside `docker-compose.yml` or export them before running `cargo build --release && ./target/release/vipercapture serve`. `GET /app-config` reports the active limits, and ViperCapture enforces them across direct renders, async jobs, schedules, bulk jobs, and viewport packs. Output pixels are roughly `width * height * device_scale_factor^2`, and full-page height is measured after load.

Never remove the pixel limit on an Internet-facing server. Combine it with an application memory cap, a request timeout, and low Chromium concurrency so one extreme page cannot exhaust the host.

## Configure page cleanup and rendering

The local web UI includes the cleanup controls: reject, accept, hide, or ignore cookie consent banners; block known ad, tracker, chat, and newsletter resources or overlays; and inject custom CSS. Cleanup is opt-in on the API and enabled by default only in the interactive UIs.

Advanced UI controls cover device presets, color scheme, reduced motion, locale and timezone, selector capture, rectangular crop, lazy-content loading, readiness waits, exact failure statuses, same-origin headers, image encoding, PDF layout, extraction mode, diagnostics, and video settings. The API also supports explicit screen or print CSS media, PDF structure tags, typed actions, cookies, proxies, resource blocks, geolocation, assertions, deterministic time and randomness, full-page slices, profiles, signed delivery, and certification. See [API and workflows](api.md).

## Configure GPU rendering

GPU acceleration is off by default. On hosts with a supported GPU and driver, enable it with:

```bash
VIPERCAPTURE_GPU_MODE=auto
```

When GPU mode is enabled (`VIPERCAPTURE_GPU_MODE=auto`), Chromium launches with `--enable-gpu` and probes hardware compositing through the Chrome DevTools Protocol. On headless Linux hosts where graphics autodetection fails, try:

```bash
VIPERCAPTURE_GPU_BACKEND=vulkan
```

The host or container must expose the GPU device and drivers to both Chromium and FFmpeg. When GPU mode is on, ViperCapture also probes hardware video encoders for NVENC (NVIDIA), AMF (AMD), Quick Sync (Intel), VideoToolbox (Apple), Media Foundation (Windows), and VA-API (Linux). Any encoder that fails the probe or the encode falls back to software encoding. GIF, transparent WebM, and screenshot compression always run on CPU, though GPU compositing can still speed up page rasterization before encoding.

Benchmark `vulkan` against the default backend before adopting it permanently because results depend on the workload and driver. GPU acceleration helps rasterization, compositing, canvas, and WebGL-heavy pages, while navigation, JavaScript, scroll waits, and image compression stay CPU-bound or network-bound. The older `VIPERCAPTURE_ENABLE_GPU=1` flag still works as an alias for `VIPERCAPTURE_GPU_MODE=auto`.

The local web UI also provides a **GPU rendering** toggle. It drains active captures, restarts Chromium in `auto` or `off` mode, and reports whether Chromium verified hardware compositing. For safety, this runtime switch accepts only same-origin requests from loopback. Remote instances should configure GPU mode with environment variables and a normal restart.

## Feature limits

The open-source engine blocks detected page-level challenges by default. Set `proceed_on_captcha: true` to capture the visible challenge page as displayed. ViperCapture never solves or bypasses CAPTCHAs. For Patchright and harder Turnstile handling, use [ViperCapture Stealth](https://github.com/Viperisuseful/ViperCapture-Stealth) (`0.1.0-beta`), which is also not a universal Cloudflare bypass.

Polling-based async jobs are on by default on Unix hosts and enforce the same rendering contract, SSRF checks, concurrency semaphore, and pixel ceilings as `/v1/render`. By default, ViperCapture stores encrypted job state and expiring artifacts under `.vipercapture` (or your configured `VIPERCAPTURE_DATA_DIR`, `/data` in Docker). Set `VIPERCAPTURE_ASYNC_JOBS=0` to disable them, or read [Async jobs](async-jobs.md) to configure retention, capacity, and S3-compatible storage.

Schedules are on by default on Unix hosts. Because POSIX file modes do not create private Windows ACLs, `VIPERCAPTURE_SCHEDULES` defaults to `0` on Windows. On Windows, run Docker, keep schedules disabled, or opt in with `VIPERCAPTURE_ASYNC_JOBS=1` and `VIPERCAPTURE_SCHEDULES=1` while protecting `VIPERCAPTURE_DATA_DIR` with Windows ACLs.

## Selectors and waits

`selector` captures the first visible matching element and requires `full_page: false`. `wait_for.selector` accepts `selector_state` values `visible` (default), `attached`, `hidden`, and `detached`. Both fields accept standard CSS selectors up to 2,048 characters and reject pseudo-elements like `::before`.

Use `wait_for.event` for `load`, `domcontentloaded`, or `networkidle`. `wait_for.text` waits for text in the document body, `delay_ms` adds a final settle wait, and `timeout_ms` bounds page and selector waits. Set `wait_for.images: true` to trigger current lazy images and wait until they finish loading; full-page renders repeat that bounded wait after lazy scrolling. The local web UI shows the active wait plan and elapsed time while a render runs, and cancelling a request in the UI cancels the queued or active server work.

For unusually wide pages, set `preserve_viewport_width: true` to clip horizontal overflow to the requested viewport width while keeping the full document height.

## Target-page JavaScript

Set `network.java_script_enabled` to `false` to stop scripts delivered by the target page from executing. It defaults to `true`. This setting is independent of `VIPERCAPTURE_ALLOW_SCRIPTS`, which gates caller-supplied JavaScript actions. Disabling one never enables the other.

## Custom headers

`headers` must be a JSON object mapping string names to string values. ViperCapture accepts up to 32 headers and 16 KiB of serialized header data, with limits of 128 bytes per name and 4 KiB per value. ViperCapture manages hop-by-hop, proxy, `Host`, `Content-Length`, `Sec-*`, and `X-Forwarded-*` headers and rejects attempts to override them.

ViperCapture sends custom headers only to requests matching the target URL's exact scheme, hostname, and port, and strips them from cross-origin subresources and redirects.

If a Cloudflare, CDN, WAF, or origin rule blocks captures of a site you administer, follow [site access](site-access.md) to allow the renderer by fixed source IP, exact host and path, and an origin-only secret header. That workflow authorizes your own site; it does not evade challenges on third-party sites.

## Read diagnostic response headers

Successful `POST /v1/render` responses include these headers:

- `X-Request-Id`
- `X-ViperCapture-Queue-Ms`
- `X-ViperCapture-Render-Ms`
- `X-ViperCapture-Encode-Ms`
- `X-ViperCapture-Profile`
- `X-ViperCapture-Cache` (`hit`, `miss`, or `disabled`)
- `X-ViperCapture-Width`
- `X-ViperCapture-Height`
- `X-ViperCapture-Navigation-Status`, present when navigation returned an HTTP response

Width and height report output pixels after applying the device scale factor.

## Verify an installation

Run the unit tests, frontend build, and cross-browser smoke check:

```bash
cargo test -p vipercapture
cargo build --release --bin vipercapture
./target/release/vipercapture install-browsers
npm ci --prefix frontend && npm run lint --prefix frontend && npm run build --prefix frontend
./target/release/vipercapture serve --host 127.0.0.1 --port 8787 &
python3 scripts/smoke.py --base-url http://127.0.0.1:8787
```

On Windows, use `target\release\vipercapture.exe` for the `install-browsers` and `serve` commands.

`scripts/smoke.py` uses only the Python standard library and checks Chromium, Firefox, WebKit, OpenAPI, health, metadata extraction, and multi-artifact bundles against a running server passed via `--base-url http://host:port`. For an authenticated deployment, set `VIPERCAPTURE_SMOKE_TOKEN` to an API key or administrator token.

## Related

- [Full feature list](features.md)
- [API and workflows](api.md)
- [Async jobs and storage](async-jobs.md)
- [Projects, API keys, and observability](platform.md)
- [Public API deployment example](../deploy/public-api/README.md)
- [All docs](README.md)
