# Platform configuration

This guide covers the optional project control plane, deterministic and certified artifacts, split API and worker roles, observability, and operator CAPTCHA handlers. Single-operator installs can leave the control plane and distributed roles disabled.

## Configure projects, keys, quotas, and profiles

Set two separate random secrets of at least 32 bytes each:

- **`VIPERCAPTURE_ADMIN_TOKEN`.** Authenticates administrator calls.
- **`VIPERCAPTURE_CONTROL_SECRET`.** Encrypts stored browser profiles and keys API-token digests so rotating the admin token does not invalidate stored state.

Once both are set, every `/v1`, `/take`, and `/compat` request requires either the admin token or a project API key. Set `VIPERCAPTURE_CONTROL_DATABASE` to override the default SQLite path (`.vipercapture/control.sqlite3`). Create a project and its first key (use port `8000` if running via Docker):

```bash
curl -H "Authorization: Bearer $VIPERCAPTURE_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name":"ci","requests_per_minute":120,"concurrency":4}' \
  http://127.0.0.1:8787/v1/admin/projects

curl -H "Authorization: Bearer $VIPERCAPTURE_ADMIN_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name":"github-actions"}' \
  http://127.0.0.1:8787/v1/admin/projects/PROJECT_ID/keys
```

ViperCapture returns raw API keys once and stores only server-keyed digests. You can scope each key to any subset of `render`, `jobs`, `schedules`, `profiles`, and `baselines`. Jobs, schedules, profiles, and baselines belong to the project that created them. ViperCapture encrypts profile storage state with AES-GCM at rest and issues unguessable IDs that callers pass as `profile_id` on render requests.

Use `POST /v1/profiles/import` to normalize Playwright storage state, Chrome, Edge, Brave, or Firefox cookie JSON exports, Netscape `cookies.txt` files, or a pasted `Cookie` header. ViperCapture does not read live browser profile databases on disk because that depends on OS credential decryption and would grant the server broader access than an explicit export.

Native routes authenticate with `Authorization: Bearer vcp_...` and return `WWW-Authenticate` on auth failure. Only the ScreenshotOne-compatible `/take` route accepts query-string keys, and you can turn that off with `VIPERCAPTURE_ALLOW_QUERY_AUTH=0`.

The control database records RPM events and active-render leases transactionally, so processes sharing that database share project quotas. Abandoned concurrency leases expire after 15 minutes. Each project can store up to 100 schedules and 512 MiB of encrypted schedule payloads. ViperCapture reserves quota before writing a schedule row, resizes the reservation on updates, and releases it on deletion.

## Configure artifact options

- **Deterministic captures.** `deterministic.enabled` fixes `Date`, `Math.random`, Web Crypto random values and UUIDs, and the browser performance clock. It also waits for fonts and combines with animation stabilization.
- **Full-page slices.** `slices` returns a ZIP of bounded-height sections covering a full page.
- **Diagnostic bundles.** Bundles can include a redacted HAR 1.2 log, a redacted Playwright trace, and WARC files. The HAR log records HTTP versions from Chromium CDP or Resource Timing, allowlisted headers, MIME types, and timings, while omitting query strings, matrix and path parameters, cookies, credentials, and bodies. Firefox and WebKit HTTPS entries stay `unknown` without Resource Timing.
- **Signed certification.** `certification.enabled` adds an Ed25519-signed manifest to the returned ZIP bundle when `VIPERCAPTURE_CERTIFICATION_SECRET` is at least 32 bytes. Fetch the corresponding public key from `GET /v1/certification/public-key` to verify the manifest signature and SHA-256 file digests independently. Certification proves bundle integrity and does not make a legal-admissibility claim on its own.

## Configure process roles and observability

| `VIPERCAPTURE_ROLE` | Behavior |
| --- | --- |
| `all` (default) | Runs the API, SQLite stores, and render workers in one process |
| `api` | Serves API routes without starting background job render workers (`async_workers=0`) |
| `worker` | Consumes queued jobs and rejects public render traffic (keeping `/v1/admin/*`, `/health`, `/ready`, and `/metrics`) |

Single-process `all` is the standard deployment mode. If you run separate `api` and `worker` processes on the same host, point both at the same `VIPERCAPTURE_DATA_DIR`, set the same `VIPERCAPTURE_JOB_SECRET`, and configure S3-compatible artifact storage (`VIPERCAPTURE_S3_BUCKET`) if artifacts must be served across processes.

`GET /metrics` exports Prometheus metrics. When the control plane is on, `/metrics` requires the administrator Bearer token unless you set `VIPERCAPTURE_METRICS_PUBLIC=1`. The public deployment example blocks `/metrics` at the gateway while letting Prometheus scrape the internal listener. `GET /health` and `GET /ready` stay public, and `/v1/admin/status` returns authenticated operator state. Structured logs use Rust's `tracing` subscriber and can be filtered with `RUST_LOG` (for example, `RUST_LOG=info` or `RUST_LOG=vipercapture=debug`).

## Use integrations

This repository ships an importable n8n workflow and a small Terraform Docker module. Compatibility adapters reject unknown vendor options instead of silently changing render behavior.

## Configure proxies, stealth, and CAPTCHA callbacks

Per-request proxies under `network.proxy` (HTTP, HTTPS, SOCKS4, or SOCKS5) are on by default in self-host mode and off by default in hosted mode. Set `VIPERCAPTURE_ALLOW_CUSTOM_PROXIES=0` to disable them or `1` to opt in. Enabling custom proxies does not weaken URL validation or replace a network egress firewall.

ViperCapture applies request-aware stealth scripts to each isolated context by default on standard Playwright to align language, platform, and user-agent signals with the request. These are balanced defaults, not a guarantee against bot detection. Callers can pass `stealth: false` for debugging or compatibility checks. For Patchright and harder Turnstile handling, use [ViperCapture Stealth](https://github.com/Viperisuseful/ViperCapture-Stealth) (`0.1.0-beta`), which is not a universal Cloudflare bypass; see its README for setup.

ViperCapture detects CAPTCHA and bot challenges without solving or bypassing them. To connect an operator-approved internal or third-party handler, set `VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND` to an executable command (split on whitespace into program and arguments):

```bash
VIPERCAPTURE_CAPTCHA_HANDLER_COMMAND="/usr/local/bin/my-captcha-handler --mode internal"
```

Callers opt in per request with `"captcha":{"action":"external","solver":"operator-alias","timeout_ms":120000}`. `solver` is a non-secret routing label, never a provider credential. Keep handler credentials inside the operator integration and out of render requests, cookies, headers, and profiles. When a blocking challenge is detected, ViperCapture spawns the configured command, writes the detected challenge JSON object to its `stdin`, enforces `timeout_ms` (killing the child on timeout and returning HTTP 504 `captcha_handler_timeout`), and expects exit code `0` once the challenge is cleared. ViperCapture then re-runs challenge detection and fails the render with HTTP 409 `captcha_handler_failed` if the challenge persists (or HTTP 503 `captcha_handler_unavailable` if no command is configured). No provider integration, credentials, solver, or challenge-bypass code ships with this repository.

Callers can instead finish an authorized access flow independently and submit a fresh render with short-lived, target-scoped session state as described in [site access](site-access.md). That flow does not invoke the operator handler. Neither path relaxes same-origin header routing, hosted target-domain checks for `network.cookies`, public-address and redirect validation in hosted mode, or egress policy. Because imported profiles are not target-filtered and self-host mode permits internal targets, use dedicated target-scoped profiles and block private and metadata networks at the egress layer.

## Related

- [API and workflows](api.md)
- [Async jobs and storage](async-jobs.md)
- [Self-hosting and local setup](self-hosting.md)
- [Authorizing ViperCapture through Cloudflare or a WAF](site-access.md)
- [Public API deployment example](../deploy/public-api/README.md)
- [All docs](README.md)
