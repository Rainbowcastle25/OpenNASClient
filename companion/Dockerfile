FROM docker.io/library/rust:1.100-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2 AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
COPY apps/desktop/src-tauri/ apps/desktop/src-tauri/
COPY apps/desktop/plugins/opennas-android/ apps/desktop/plugins/opennas-android/
COPY tests/integration/ tests/integration/

FROM source AS test-ttl-builder
RUN cargo build --locked --release -p opennas-companion --features test-ttl

FROM source AS builder
RUN cargo build --locked --release -p opennas-companion

FROM docker.io/library/httpd:2.4@sha256:eef26a140e2817b6d9fa9b9eba883eb79b5a40032ca988503c8f7e40f90d0959 AS runtime
RUN groupadd --gid 1000 opennas \
    && useradd --uid 1000 --gid 1000 --no-create-home --shell /usr/sbin/nologin opennas \
    && install -d -o 1000 -g 1000 -m 0750 /data /state /etc/opennas
COPY companion/httpd.conf /etc/opennas/httpd.conf
USER 1000:1000
EXPOSE 8443
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=15s --timeout=3s --start-period=5s \
    CMD ["/usr/local/bin/opennas-companion", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/opennas-companion"]

FROM runtime AS test-ttl
COPY --from=test-ttl-builder /src/target/release/opennas-companion /usr/local/bin/opennas-companion

FROM runtime AS release
COPY --from=builder /src/target/release/opennas-companion /usr/local/bin/opennas-companion
