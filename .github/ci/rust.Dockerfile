# The image the Rust job in ci.yml runs in on the maintainer's Linux server.
# It's the Dockerfile's build image with the server's system libraries and
# Rust's lint tools already installed, so a run starts in about a second
# instead of spending a minute and a half unpacking 321 packages. Docker
# keeps it between runs; WEEK rebuilds it weekly to pick up Debian fixes.
FROM rust:1.97-slim-trixie
ARG WEEK
RUN apt-get update \
    && apt-get install -y --no-install-recommends libvips-dev libarchive-dev pkg-config \
    && rm -rf /var/lib/apt/lists/* \
    && rustup component add rustfmt clippy
