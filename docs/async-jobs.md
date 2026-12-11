# Async jobs

Use an async job when the caller cannot keep an HTTP connection open while a render runs. Use `POST /v1/render` for synchronous captures.

| Endpoint | Purpose |
| --- | --- |
| `POST /v1/jobs` | Submit a `RenderRequest` JSON payload |
| `GET /v1/jobs` | List recent async jobs with `limit`, `after`, and optional `status` filters |
| `GET /v1/jobs/{id}` | Read queue, running, or terminal status |
| `GET /v1/jobs/{id}/logs` | Read lifecycle and render log entries for one job (`after` and `limit` pagination) |
| `GET /v1/jobs/{id}/result` | Download the artifact for a succeeded job |
| `DELETE /v1/jobs/{id}` | Cancel a job that is still `queued` |

`POST /v1/jobs` returns HTTP 202 with `Location` and `Retry-After` headers. `X-Request-Id` is only for correlation. Sending the same valid `Idempotency-Key` and normalized request body returns the original job; changing the body returns HTTP 409. Omitting `Idempotency-Key` creates a new job on every submission.

Job statuses are `queued`, `running`, `succeeded`, `failed`, `cancelled`, and `expired`.

## Use the local providers

The bundled providers need no external database or object store (paths are relative to `VIPERCAPTURE_DATA_DIR`, which defaults to `.vipercapture`, or `/data` in Docker):

- **Queue state.** SQLite in WAL mode at `<VIPERCAPTURE_DATA_DIR>/jobs.sqlite3`.
- **Result artifacts.** Private files under `<VIPERCAPTURE_DATA_DIR>/artifacts`.
- **Encryption key.** `<VIPERCAPTURE_DATA_DIR>/async-jobs.key`, created with owner-only permissions on Unix for AES-GCM encryption of queued request payloads.

### Encryption, permissions, and Windows behavior

The job database stores only ciphertext for request bodies, so URLs and custom headers never sit in plaintext on disk. Terminal transitions erase that ciphertext. A keyed request fingerprint enforces idempotency without keeping the raw request.

When a job requests a webhook, ViperCapture encrypts the callback URL separately with AES-GCM and writes an outbox event atomically during the terminal transition. A dedicated notification worker drains that outbox so slow callbacks cannot block render workers, API requests, or startup maintenance. Only that encrypted URL stays stored until delivery succeeds, and pending callbacks are exempt from metadata expiry. Failed callback rows back off exponentially so one unreachable destination cannot starve newer jobs.

On Unix, the bundled providers create the SQLite database, key file, and artifact files with owner-only permissions (`0700` / `0600`), and SQLite enables `synchronous=FULL` and `secure_delete=ON` so cleared payloads do not linger on disk.

Because POSIX file modes do not create private Windows ACLs, `VIPERCAPTURE_ASYNC_JOBS` defaults to `0` on Windows. To run async jobs on Windows, use the Docker image, or opt in by setting `VIPERCAPTURE_ASYNC_JOBS=1` with an explicit `VIPERCAPTURE_JOB_SECRET` (and optionally S3-compatible storage via `VIPERCAPTURE_S3_BUCKET`) while restricting `VIPERCAPTURE_DATA_DIR` with Windows ACLs.

### Backups, recovery, and retention

To take a consistent local backup, stop ViperCapture and copy the entire `VIPERCAPTURE_DATA_DIR` directory (`.vipercapture` by default, or `/data` in Docker) before restarting it. Include `jobs.sqlite3`, any `-wal` and `-shm` files, `async-jobs.key`, `schedules.sqlite3` (if schedules are enabled), and `artifacts/`. Copying only the database file while the server runs can miss committed queue rows and downloadable files.

During shutdown, ViperCapture leaves claimed work in `running`. On restart, it requeues interrupted jobs that have not reached the attempt limit while preserving any success committed right before shutdown. Default lifecycle limits are:

- **Attempts.** Up to 3 attempts for retryable render failures.
- **Queue TTL.** 15 minutes for a queued job to be claimed.
- **Result TTL.** 1 hour for local artifacts (PNG, JPEG, WebP, AVIF, PDF, HTML, Markdown, JSON metadata, ZIP bundles, and video).
- **Metadata TTL.** 24 hours for terminal job metadata.

Routine maintenance removes expired and orphaned local artifacts. For succeeded jobs, queue timing measures creation through first claim, and render timing measures first claim through final settlement, including failed attempts, retry backoff, and result persistence.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `VIPERCAPTURE_ASYNC_JOBS` | `1` (`0` on Windows) | Set to `0` to disable async jobs |
| `VIPERCAPTURE_DATA_DIR` | `.vipercapture` (`/data` in Docker) | Root directory for local database, key, and artifacts |
| `VIPERCAPTURE_JOB_SECRET` | generated local key | Shared encryption secret for portable state |
| `VIPERCAPTURE_JOB_QUEUE_LIMIT` | `30` | Maximum combined `queued` and `running` jobs |
| `VIPERCAPTURE_JOB_WORKERS` | render concurrency | Background job workers |
| `VIPERCAPTURE_JOB_QUEUE_TTL_SECONDS` | `900` | Time allowed for a queued job to be claimed |
| `VIPERCAPTURE_JOB_RESULT_TTL_SECONDS` | `3600` | Successful result lifetime |
| `VIPERCAPTURE_JOB_METADATA_TTL_SECONDS` | `86400` | Terminal metadata lifetime |
| `VIPERCAPTURE_JOB_MAX_ATTEMPTS` | `3` | Maximum attempts for retryable render failures |
| `VIPERCAPTURE_ASYNC_RESULT_CONCURRENCY` | `2` | Maximum simultaneous async result streams |
| `VIPERCAPTURE_S3_BUCKET` | unset | Enable the built-in S3-compatible artifact store |
| `VIPERCAPTURE_S3_ENDPOINT_URL` | AWS default | Endpoint URL for Cloudflare R2, MinIO, Backblaze B2, or compatible stores |
| `VIPERCAPTURE_S3_REGION` | `AWS_REGION` / `us-east-1` | S3 signing region |
| `VIPERCAPTURE_S3_ADDRESSING_STYLE` | `auto` | `auto`, `virtual`, or `path` bucket addressing |
| `VIPERCAPTURE_S3_PREFIX` | `vipercapture` | Result object key prefix |
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | unset | Required credentials when `VIPERCAPTURE_S3_BUCKET` is set (plus optional `AWS_SESSION_TOKEN`) |

Workers share `VIPERCAPTURE_MAX_CONCURRENCY` with synchronous renders, so raising `VIPERCAPTURE_JOB_WORKERS` does not bypass the browser semaphore. Chromium runs as a small pool (`VIPERCAPTURE_BROWSER_POOL_SIZE`), and the result endpoint holds one bounded download slot (`VIPERCAPTURE_ASYNC_RESULT_CONCURRENCY`) until streaming finishes.

## Use S3-compatible artifact storage

Set `VIPERCAPTURE_S3_BUCKET`, `AWS_ACCESS_KEY_ID`, and `AWS_SECRET_ACCESS_KEY` to store async job artifacts in AWS S3, Cloudflare R2, MinIO, Backblaze B2, or another S3-compatible bucket while keeping queue state in SQLite.

The built-in SigV4 adapter writes exclusive, unguessable UUID object keys under `VIPERCAPTURE_S3_PREFIX` with ViperCapture owner (`vipercapture-v1`) and expiry metadata. Maintenance scans delete only objects that match the expected prefix, UUID key shape, and owner marker, leaving unrelated objects in a shared bucket untouched. Configure a bucket lifecycle rule as well so objects expire even if application maintenance does not run.

For local testing against MinIO, start the Compose override:

```bash
export MINIO_ROOT_PASSWORD='replace-with-a-long-random-secret'
docker compose -f docker-compose.yml -f docker-compose.s3.yml up --build
```

## Secure an async deployment

The open-source server includes no user accounts or per-job authorization unless you enable the project control plane. Keep it on loopback or put every render and job route behind the same reverse-proxy authentication, because job UUIDs are locators, not access control.

By default, `VIPERCAPTURE_ROLE=all` runs the API, bundled SQLite queue, and render workers in one process. Setting `VIPERCAPTURE_ROLE=api` disables background render consumers (`async_workers=0`), while `VIPERCAPTURE_ROLE=worker` rejects public API traffic and consumes queued jobs; if you run separate `api` and `worker` processes against the same local SQLite database on one host, share `VIPERCAPTURE_DATA_DIR`, `VIPERCAPTURE_JOB_SECRET`, and (for remote artifact reads) `VIPERCAPTURE_S3_BUCKET`. Keep provider credentials out of browser JavaScript and out of the repository.

## Related

- [API and workflows](api.md)
- [Self-hosting and local setup](self-hosting.md)
- [Projects, API keys, and observability](platform.md)
- [Public API deployment example](../deploy/public-api/README.md)
- [All docs](README.md)
