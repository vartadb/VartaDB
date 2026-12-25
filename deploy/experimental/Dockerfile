# Experimental multi-stage Dockerfile for VartaDB prototypes (NON-PUBLISHED).
# Do NOT publish or treat as production-ready.

FROM rust:1.85-bookworm AS builder
WORKDIR /build
COPY . .
RUN cargo build --release -p varta-server -p varta-cli

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system varta \
    && useradd --system --gid varta --home-dir /var/lib/vartadb --create-home varta

ENV VARTA_DATA_DIR=/var/lib/vartadb \
    VARTA_CONFIG=/etc/vartadb/varta-config.toml

COPY --from=builder /build/target/release/varta-server /usr/local/bin/varta-server
COPY --from=builder /build/target/release/varta /usr/local/bin/varta
COPY deploy/experimental/varta-config.example.toml /etc/vartadb/varta-config.toml
COPY deploy/experimental/healthcheck.sh /usr/local/bin/healthcheck.sh
RUN chmod +x /usr/local/bin/healthcheck.sh && chown -R varta:varta /var/lib/vartadb /etc/vartadb

USER varta
VOLUME ["/var/lib/vartadb"]
EXPOSE 7474

HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/healthcheck.sh"]

ENTRYPOINT ["/usr/local/bin/varta-server"]
