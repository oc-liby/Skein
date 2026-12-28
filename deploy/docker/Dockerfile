# syntax=docker/dockerfile:1.7
#
# Skein self-hosted coordination / relay server image.
#
# Build from the repository root:
#   docker build -f deploy/docker/Dockerfile -t skein-server:local .
#
# The image contains only the `skein-server` binary and CA certificates. It
# runs as an unprivileged user; mount configuration at /etc/skein and a
# persistent data directory at /var/lib/skein-server.

ARG RUST_VERSION=1.100-bookworm
FROM rust:${RUST_VERSION} AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p skein-server --bin skein-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 skein \
    && useradd --system --uid 10001 --gid skein \
        --home-dir /var/lib/skein-server --shell /usr/sbin/nologin skein \
    && install -d -o skein -g skein -m 0750 /var/lib/skein-server /etc/skein

COPY --from=builder /src/target/release/skein-server /usr/local/bin/skein-server

USER 10001:10001
ENV SKEIN_CONFIG=/etc/skein/server.json
VOLUME ["/var/lib/skein-server"]
EXPOSE 7443/udp 7443/tcp 7444/udp 7444/tcp 7445/tcp 9100/tcp 8080/tcp

HEALTHCHECK --interval=10s --timeout=3s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/readyz || exit 1

ENTRYPOINT ["/usr/local/bin/skein-server"]
CMD ["run", "--config", "/etc/skein/server.json"]
