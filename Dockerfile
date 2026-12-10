# ViperCapture — Rust implementation.
# Stage one compiles the self-contained service binary; stage two assembles
# a slim runtime with Chromium, Firefox, WebKit, and FFmpeg.

FROM rust:1.100-bookworm AS build

WORKDIR /build
COPY Cargo.toml Cargo.lock build.rs VERSION ./
COPY src ./src
COPY assets ./assets
COPY templates ./templates
COPY static ./static
COPY gui ./gui
RUN cargo build --release --bin vipercapture \
    && strip target/release/vipercapture

FROM debian:bookworm-slim

ENV PLAYWRIGHT_BROWSERS_PATH=/ms-playwright

# Runtime libraries mirror the exact dependency set that Playwright 1.65
# installs for Chromium, Firefox, and WebKit on Debian 12 (bookworm), plus
# FFmpeg for the video pipeline and curl for the healthcheck.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ffmpeg \
        curl \
        ca-certificates \
        xvfb \
        fonts-noto-color-emoji fonts-unifont fonts-liberation \
        fonts-ipafont-gothic fonts-wqy-zenhei fonts-tlwg-loma-otf \
        fonts-freefont-ttf xfonts-scalable \
        libasound2 libatk-bridge2.0-0 libatk1.0-0 libatspi2.0-0 \
        libcairo2 libcairo-gobject2 libcups2 libdbus-1-3 libdbus-glib-1-2 \
        libdrm2 libgbm1 libglib2.0-0 libnspr4 libnss3 libpango-1.0-0 \
        libpangocairo-1.0-0 libx11-6 libx11-xcb1 libxcb1 libxcb-shm0 \
        libxcomposite1 libxcursor1 libxdamage1 libxext6 libxfixes3 libxi6 \
        libxkbcommon0 libxrandr2 libxrender1 libxtst6 \
        libavcodec59 libgdk-pixbuf-2.0-0 libgtk-3-0 libharfbuzz0b \
        libfontconfig1 libfreetype6 \
        libsoup-3.0-0 gstreamer1.0-libav gstreamer1.0-plugins-bad \
        gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
        libegl1 libenchant-2-2 libepoxy0 libevdev2 libgles2 libglx0 \
        libgstreamer-gl1.0-0 libgstreamer-plugins-base1.0-0 libgstreamer1.0-0 \
        libgtk-4-1 libgudev-1.0-0 libharfbuzz-icu0 libhyphen0 libicu72 \
        libjpeg62-turbo liblcms2-2 libmanette-0.2-0 libnotify4 libopengl0 \
        libopenjp2-7 libopus0 libpng16-16 libproxy1v5 libsecret-1-0 \
        libwayland-client0 libwayland-egl1 libwayland-server0 \
        libwebp7 libwebpdemux2 libwoff1 libxml2 libxslt1.1 \
        libatomic1 libevent-2.1-7 libavif15 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 vipercapture \
    && mkdir -p /data /ms-playwright \
    && chown -R vipercapture:vipercapture /data /ms-playwright

COPY --from=build --chown=vipercapture:vipercapture /build/target/release/vipercapture /usr/local/bin/vipercapture

# playwright-rs assembles its driver (node runtime plus the playwright
# package) into the building user's cache at compile time. Carry it into the
# service user's cache so the runtime image can launch and install browsers.
COPY --from=build --chown=vipercapture:vipercapture /root/.cache/playwright-rust /home/vipercapture/.cache/playwright-rust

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
