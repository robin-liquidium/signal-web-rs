# syntax=docker/dockerfile:1.7

# --- Stage 1: Build Svelte 5 SPA ---
FROM node:22-bookworm-slim AS web-builder
WORKDIR /src/web
COPY web/package.json web/package-lock.json* ./
RUN npm install --no-audit --no-fund
COPY web/ ./
RUN npm run check && npm run build

# --- Stage 2: Build static-linked Rust binary with embedded web/dist ---
FROM rust:1-bookworm AS rust-builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    libssl-dev \
    protobuf-compiler \
    cmake \
    clang \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock* ./
COPY migrations ./migrations
COPY src ./src
COPY --from=web-builder /src/web/dist ./web/dist

RUN cargo build --release --locked 2>/dev/null || cargo build --release

# --- Stage 3: Minimal non-root runtime image ---
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 signalweb \
    && useradd --uid 10001 --gid 10001 --create-home --shell /usr/sbin/nologin signalweb \
    && mkdir -p /data \
    && chown -R signalweb:signalweb /data

COPY --from=rust-builder /src/target/release/signal-web-rs /usr/local/bin/signal-web-rs

USER 10001:10001
WORKDIR /data
ENV DATA_DIR=/data \
    BIND_ADDR=0.0.0.0:8080 \
    RUST_LOG=signal_web_rs=info,tower_http=warn

EXPOSE 8080
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/signal-web-rs"]
