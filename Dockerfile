# syntax=docker/dockerfile:1
# Builds the server for the platform Docker builds on; CI builds linux/amd64
# and linux/arm64 with buildx.

FROM rust:1.97-slim-trixie AS chef
# Before the libraries, so a change to those doesn't compile it again.
RUN cargo install cargo-chef --locked --version 0.1.79
RUN apt-get update \
    && apt-get install -y --no-install-recommends libvips-dev libpoppler-glib-dev \
        libarchive-dev liblzma-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*
# The release profile keeps line tables for local debugging, but the image
# strips debug info from the binary anyway. Leaving it out of the build too
# makes the dependency layer CI caches a fifth smaller (2.3 GB to 1.8 GB)
# and the build a fifth faster.
ENV CARGO_PROFILE_RELEASE_DEBUG=false
WORKDIR /src

# The source whose dependencies build first. It's this one, unless CI names
# the code a pull request starts from with `--build-context base=<path>`.
FROM scratch AS base
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# A recipe lists a workspace's manifests and lockfile but none of its code, so
# it only changes when dependencies, crate versions or targets do.
FROM chef AS planner
COPY --from=base Cargo.toml Cargo.lock base/
COPY --from=base crates base/crates
COPY Cargo.toml Cargo.lock head/
COPY crates head/crates
RUN for from in base head; do \
        (cd $from && cargo chef prepare --recipe-path ../$from.json) || exit 1; \
    done

# Dependencies build in a layer of their own, keyed by the recipe, so CI's
# layer cache keeps them and a code change only rebuilds Chek's own crates.
# Cache mounts can't do this in CI: each build starts on a fresh runner, and
# the GitHub Actions cache stores layers but not mounts.
#
# One changed dependency would still compile all of them again. So main's
# build first, from the cache, and then only what differs from them.
FROM chef AS build
COPY --from=planner /src/base.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json --bin chek-server \
    && rm -rf Cargo.toml Cargo.lock crates
COPY --from=planner /src/head.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json --bin chek-server
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The MCP endpoint builds its tools from the API contract.
COPY openapi.yaml ./
RUN cargo build --release --locked --bin chek-server \
    && cp target/release/chek-server /chek

# The web app at / and its admin panel at /admin are the build of
# readchek/app's web/ at CHEK_WEB_REF, pinned so a release always bundles the
# same app; raise it to ship a newer one. It's plain files, so it builds once
# on the build machine's platform for every image.
FROM --platform=$BUILDPLATFORM oven/bun:1.4.3-slim AS web
ARG CHEK_WEB_REF=35f9697fd725c2a99d9a691025bd805f20fbe8c8
ADD https://github.com/readchek/app.git#${CHEK_WEB_REF}:web /web
WORKDIR /web
RUN bun install --frozen-lockfile && bun run build:server
# A brotli and a gzip copy beside each file the browser can take compressed,
# which the server picks by Accept-Encoding. Nothing in front of a home server
# compresses for it, and the app's script is about 480 KB before compression.
RUN bun -e 'import { Glob } from "bun"; \
    import { brotliCompressSync, gzipSync } from "node:zlib"; \
    for (const path of new Glob("**/*.{html,js,mjs,css,svg,ico,webmanifest,bcmap,pfb,ttf}").scanSync("dist-server")) { \
        const file = `dist-server/${path}`; \
        const data = await Bun.file(file).bytes(); \
        const br = brotliCompressSync(data); \
        const gz = gzipSync(data, { level: 9 }); \
        if (br.length < data.length) await Bun.write(`${file}.br`, br); \
        if (gz.length < data.length) await Bun.write(`${file}.gz`, gz); \
    }'

# What both images share, except Chek itself: it goes on last, so Chromium can
# install while Chek compiles, and an update of the browser image downloads
# Chek without downloading Chromium again.
FROM debian:trixie-slim AS runtime
# libvips makes cover thumbnails, and poppler and cairo draw PDF covers.
# libarchive and liblzma read RAR and 7-Zip comics. CA certificates let Chek reach
# Komga servers and extension repositories over HTTPS.
RUN apt-get update \
    && apt-get install -y --no-install-recommends libvips42t64 libpoppler-glib8t64 libcairo2 \
        libarchive13t64 liblzma5 ca-certificates \
    && rm -rf /var/lib/apt/lists/*
RUN useradd --system --uid 10001 --home-dir /data chek \
    && mkdir -p /data && chown chek /data
USER chek
# libarchive reads entry names through the locale; without a UTF-8 one it
# can't name entries with letters outside ASCII.
#
# glibc gives threads memory pools of their own, up to eight a core, and
# each keeps the pages and covers it once held. Two pools cut the server's
# memory after heavy reading to a third and serve pages as fast.
ENV LC_ALL=C.UTF-8 \
    MALLOC_ARENA_MAX=2 \
    CHEK_BIND=0.0.0.0:8080 \
    CHEK_DATA_DIR=/data \
    CHEK_WEB_DIR=/usr/share/chek/web
VOLUME ["/data"]
EXPOSE 8080
# The start period covers a database upgrade, which runs before the server
# listens.
HEALTHCHECK --interval=30s --timeout=10s --start-period=120s \
    CMD ["/usr/local/bin/chek", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/chek"]

# Opt-in browser runtime. The default image below stays lightweight.
FROM runtime AS browser
USER root
RUN apt-get update \
    && apt-get install -y --no-install-recommends chromium xvfb xauth tini fonts-liberation curl \
    && rm -rf /var/lib/apt/lists/*
COPY --chmod=755 deploy/server/entrypoint.sh /usr/local/bin/chek-browser
COPY --from=build /chek /usr/local/bin/chek
COPY --from=web /web/dist-server /usr/share/chek/web
USER chek
# CloakBrowser's stealth Chromium is downloaded into the data volume on first
# start, because its license doesn't allow redistributing the binary in an
# image. Stock Chromium stays as the fallback when the download fails.
ENV HOME=/data \
    CHEK_BROWSER_EXECUTABLE=/usr/bin/chromium \
    CHEK_BROWSER_NATIVE=true \
    CHEK_BROWSER_ARGS='["--no-sandbox","--disable-blink-features=AutomationControlled","--fingerprint-platform=windows"]'
ENTRYPOINT ["/usr/bin/tini", "-g", "--", "/usr/local/bin/chek-browser"]

FROM runtime AS default
COPY --from=build /chek /usr/local/bin/chek
COPY --from=web /web/dist-server /usr/share/chek/web
