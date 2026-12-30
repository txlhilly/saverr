# syntax=docker/dockerfile:1

# ---- build -------------------------------------------------------------------------------------
# Static musl build so the binary runs on `scratch` (no libc, no shell, no OS). TLS is rustls with
# bundled webpki roots, so no system CA certificates are needed either.
FROM rust:1-bookworm AS build
WORKDIR /src

# musl-tools provides musl-gcc, which `ring` (rustls) needs to compile its C/asm code.
RUN apt-get update \
 && apt-get install -y --no-install-recommends musl-tools \
 && rm -rf /var/lib/apt/lists/*

# Pick the musl target matching the build machine (x86_64 or aarch64) so multi-arch builds work.
RUN T="$(uname -m)-unknown-linux-musl" \
 && echo "$T" > /target \
 && rustup target add "$T"

# Compile dependencies first so source-only changes rebuild in seconds.
COPY Cargo.toml Cargo.lock ./
RUN T="$(cat /target)" \
 && export "CC_$(echo "$T" | tr - _)=musl-gcc" \
 && mkdir -p src static \
 && echo 'fn main() {}' > src/main.rs \
 && echo '' > static/index.html \
 && cargo build --release --locked --target "$T" \
 && rm -rf src static

COPY src ./src
COPY static ./static
ARG SAVERR_VERSION
# Make sure cargo sees the real sources as newer than the placeholder build.
RUN T="$(cat /target)" \
 && export "CC_$(echo "$T" | tr - _)=musl-gcc" \
 && touch src/main.rs \
 && cargo build --release --locked --target "$T" \
 && install -D "target/$T/release/saverr" /rootfs/saverr \
 && { [ -z "$SAVERR_VERSION" ] || [ "$(/rootfs/saverr --version)" = "saverr $SAVERR_VERSION" ]; }

# scratch has no mkdir/chown, so prepare the directory skeleton here and copy it in.
# 10001 is the default unprivileged uid; override with `user:` in compose to match host ownership.
RUN mkdir -p /rootfs-dirs/config /rootfs-dirs/downloads /rootfs-dirs/tmp \
 && chown -R 10001:10001 /rootfs-dirs/config /rootfs-dirs/downloads \
 && chmod 1777 /rootfs-dirs/tmp

# ---- runtime -----------------------------------------------------------------------------------
FROM scratch
LABEL org.opencontainers.image.source="https://github.com/txlhilly/saverr" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.description="Download movies, TV shows and audio from Plex through a self-hosted web interface."

COPY LICENSE /LICENSE
COPY --from=build /rootfs-dirs/ /
COPY --from=build /rootfs/saverr /saverr

# scratch has no /etc/passwd, so the user must be numeric.
USER 10001:10001
VOLUME ["/config", "/downloads"]
EXPOSE 9393

# The binary checks itself, so the image needs no curl/wget/shell.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
  CMD ["/saverr", "--healthcheck"]

ENTRYPOINT ["/saverr"]
