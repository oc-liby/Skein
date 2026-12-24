# syntax=docker/dockerfile:1.7
#
# Vela self-hosted coordination / relay server image.
#
# Build from the repository root:
#   docker build -f deploy/docker/Dockerfile -t vela-server:local .
#
# The image contains only the `vela-server` binary and CA certificates. It
# runs as an unprivileged user; mount configuration at /etc/vela and a
# persistent data directory at /var/lib/vela-server.

ARG RUST_VERSION=1.100-bookworm
FROM rust:${RUST_VERSION} AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p vela-server --bin vela-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 vela \
    && useradd --system --uid 10001 --gid vela \
        --home-dir /var/lib/vela-server --shell /usr/sbin/nologin vela \
    && install -d -o vela -g vela -m 0750 /var/lib/vela-server /etc/vela

COPY --from=builder /src/target/release/vela-server /usr/local/bin/vela-server

USER 10001:10001
ENV VELA_CONFIG=/etc/vela/server.json
VOLUME ["/var/lib/vela-server"]
EXPOSE 7443/udp 7443/tcp 7444/udp 7444/tcp 7445/tcp 9100/tcp 8080/tcp

HEALTHCHECK --interval=10s --timeout=3s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/readyz || exit 1

ENTRYPOINT ["/usr/local/bin/vela-server"]
CMD ["run", "--config", "/etc/vela/server.json"]
