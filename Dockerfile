# Market Bot runtime image: builds the trader-bot binary from the workspace
# and ships it in a slim runtime layer. Config, the FinBERT model and mutable
# data stay out of the image — mount them at runtime (secrets never bake in).

# ─── Build stage ──────────────────────────────────────────────────────
# Pin the Debian release: the runtime stage must have a glibc at least as new
# as the builder's, otherwise the binary fails to start on the slim image.
# Trixie (glibc 2.41) is required — the prebuilt ONNX Runtime that `ort-sys`
# links references glibc 2.38+ symbols (__isoc23_*) that bookworm lacks.
FROM rust:1-slim-trixie AS builder
WORKDIR /build
# pkg-config/libssl-dev: reqwest's default TLS backend links OpenSSL.
# g++: some transitive build scripts compile C++ (cc-rs looks for `c++`).
RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev g++ \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY trader-bot ./trader-bot
RUN cargo build --release -p trader-bot

# ─── Runtime stage ────────────────────────────────────────────────────
FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3t64 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /build/target/release/trader-bot /usr/local/bin/trader-bot

WORKDIR /app
# - /app/config  : account.json (+ any referenced files), read-only
# - /app/models  : models/finbert/*.onnx + tokenizer, read-only
# - /app/data    : decision memory, exported datasets, logs
VOLUME ["/app/config", "/app/models", "/app/data"]

# LOG_FILE / LOG_WEBHOOK / DASHBOARD_TOKEN come from the environment.
ENV RUST_LOG=info

# SIGTERM (docker stop) triggers the graceful-shutdown path: grid bots cancel
# their resting orders before exit. Pair with `stop_grace_period` in compose.
ENTRYPOINT ["trader-bot"]
CMD ["--config", "/app/config/account.json"]
