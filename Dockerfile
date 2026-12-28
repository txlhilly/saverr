# syntax=docker/dockerfile:1

# ---- build -------------------------------------------------------------------------------------
FROM rust:1-bookworm AS build
WORKDIR /src

# Compile dependencies first so source-only changes rebuild in seconds.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src static \
 && echo 'fn main() {}' > src/main.rs \
 && echo '' > static/index.html \
 && cargo build --release --locked \
 && rm -rf src static

COPY src ./src
COPY static ./static
# Make sure cargo sees the real sources as newer than the placeholder build.
RUN touch src/main.rs && cargo build --release --locked

# ---- runtime -----------------------------------------------------------------------------------
FROM debian:bookworm-slim

# Unprivileged user. Override with `user:` in compose to match your host's file ownership.
RUN useradd --system --uid 10001 --user-group --no-create-home --shell /usr/sbin/nologin saverr \
 && mkdir -p /config /downloads \
 && chown saverr:saverr /config /downloads

COPY --from=build /src/target/release/saverr /usr/local/bin/saverr

ENV SAVERR_PORT=8080 \
    SAVERR_CONFIG_DIR=/config \
    SAVERR_DOWNLOAD_DIR=/downloads

USER saverr
VOLUME ["/config", "/downloads"]
EXPOSE 8080

# The binary checks itself, so the image needs no curl/wget.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/saverr", "--healthcheck"]

ENTRYPOINT ["/usr/local/bin/saverr"]
