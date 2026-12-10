# ViperCapture — Rust implementation.
# Stage one compiles the self-contained service binary; stage two assembles
# a slim runtime with Chromium, Firefox, WebKit, and FFmpeg.

FROM rust:1.100-bookworm AS build

WORKDIR /build
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY assets ./assets
COPY templates ./templates
COPY static ./static
COPY gui ./gui
RUN cargo build --release --bin vipercapture \
    && strip target/release/vipercapture

FROM debian:bookworm-slim

ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ffmpeg \
        curl \
        ca-certificates \
        libnss3 libnspr4 libatk1.0-0 libatk-bridge2.0-0 libcups2 \
        libdrm2 libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 \
        libxrandr2 libgbm1 libasound2 libpango-1.0-0 libcairo2 \
        libatspi2.0-0 libx11-6 libxcb1 libxext6 libxi6 libxtst6 \
        libglib2.0-0 libdbus-1-3 libexpat1 libx11-xcb1 libxcursor1 \
        libxss1 libgtk-3-0 libwoff1 libopus0 libwebp7 libwebpdemux2 \
        libwebpmux3 libenchant-2-2 libsecret-1-0 libhyphen0 libxerces-c3.2 \
        libgl1 libegl1 libgles2 fonts-liberation \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 vipercapture \
    && mkdir -p /data /ms-playwright \
    && chown -R vipercapture:vipercapture /data /ms-playwright

COPY --from=build --chown=vipercapture:vipercapture /build/target/release/vipercapture /usr/local/bin/vipercapture

USER vipercapture
# Browser installation also seeds the embedded playwright driver cache in the
# service user's home directory, so first render needs no downloads.
RUN vipercapture install-browsers

ENV VIPERCAPTURE_DATA_DIR=/data
EXPOSE 8000
VOLUME ["/data"]
HEALTHCHECK --interval=30s --timeout=3s --start-period=30s --retries=3 \
  CMD curl -fsS -o /dev/null http://127.0.0.1:8000/ready || exit 1
CMD ["vipercapture", "serve", "--host", "0.0.0.0", "--port", "8000"]
