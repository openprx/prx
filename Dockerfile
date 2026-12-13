# syntax=docker/dockerfile:1
# Multi-stage OpenPRX v0.9.6 container build (`dev` Debian runtime and `release` distroless image).

FROM rust:1.100.1-slim@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS builder

WORKDIR /build/openprx

RUN --mount=type=cache,sharing=locked,target=/var/cache/apt \
    --mount=type=cache,sharing=locked,target=/var/lib/apt \
    apt-get update -qq && \
    apt-get install -y --no-install-recommends pkg-config ca-certificates && \
    rm -rf /var/lib/apt/lists/*

# Copy manifests and embedded asset trees required by proc-macros and include_str!().
COPY Cargo.toml Cargo.lock rust-toolchain.toml build.rs ./
COPY catalog ./catalog
COPY locales ./locales
COPY wit ./wit
COPY benches ./benches
COPY src ./src

ARG PRX_BUILD_COMMIT=unknown
RUN mkdir -p console/dist && \
    --mount=type=cache,id=openprx-cargo-reg,sharing=locked,target=/usr/local/cargo/registry \
    --mount=type=cache,id=openprx-cargo-git,sharing=locked,target=/usr/local/cargo/git \
    --mount=type=cache,id=openprx-cargo-tgt,sharing=locked,target=/build/openprx/target \
    PRX_BUILD_COMMIT="${PRX_BUILD_COMMIT}" cargo build --locked --release --bin prx --bin prx-node && \
    install -Dm0755 target/release/prx /out/bin/prx && \
    install -Dm0755 target/release/prx-node /out/bin/prx-node && \
    strip /out/bin/prx /out/bin/prx-node

# Initialize non-root UID 65534 state directory under /prx-data/.openprx.
RUN install -d -m 0750 -o 65534 -g 65534 /prx-data /prx-data/.openprx /prx-data/workspace && \
    printf '%s\n' \
        'workspace_dir = "/prx-data/workspace"' \
        'config_path = "/prx-data/.openprx/config.toml"' \
        'default_provider = "openrouter"' \
        'default_model = "anthropic/claude-sonnet-4-6"' \
        'default_temperature = 0.7' \
        '' \
        '[gateway]' \
        'host = "[::]"' \
        'port = 16830' \
        'allow_public_bind = true' \
        >/prx-data/.openprx/config.toml && \
    chown -R 65534:65534 /prx-data

# Interactive Debian development stage with curl and TLS root certificates.
FROM --platform=$TARGETPLATFORM debian:trixie-slim@sha256:f6e2cfac5cf956ea044b4bd75e6397b4372ad88fe00908045e9a0d21712ae3ba AS dev

RUN apt-get update -qq && \
    apt-get install -y --no-install-recommends ca-certificates curl && \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /out/bin/prx /usr/local/bin/prx
COPY --from=builder /out/bin/prx-node /usr/local/bin/prx-node
COPY --from=builder /prx-data /prx-data

ENV HOME=/prx-data \
    PRX_WORKSPACE=/prx-data/workspace \
    PRX_PROVIDER=ollama \
    PRX_GATEWAY_PORT=16830

WORKDIR /prx-data
USER 65534
EXPOSE 16830/tcp
ENTRYPOINT ["/usr/local/bin/prx"]
CMD ["gateway", "--port", "16830"]

# Hardened distroless production runtime stage (UID 65534 nonroot, zero shell).
FROM --platform=$TARGETPLATFORM gcr.io/distroless/cc-debian13:nonroot@sha256:84fcd3c223b144b0cb6edc5ecc75641819842a9679a3a58fd6294bec47532bf7 AS release

COPY --from=builder /out/bin/prx /usr/local/bin/prx
COPY --from=builder /out/bin/prx-node /usr/local/bin/prx-node
COPY --from=builder /prx-data /prx-data

ENV HOME=/prx-data \
    PRX_WORKSPACE=/prx-data/workspace \
    PRX_PROVIDER=openrouter \
    PRX_GATEWAY_PORT=16830

WORKDIR /prx-data
USER nonroot:nonroot
EXPOSE 16830/tcp
ENTRYPOINT ["/usr/local/bin/prx"]
CMD ["gateway", "--port", "16830"]
