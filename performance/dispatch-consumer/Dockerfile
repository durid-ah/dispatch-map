# syntax=docker/dockerfile:1.9
# Build from the repository root:
#   docker build -f performance/dispatch-consumer/Dockerfile .

# ------------------------------------------------------------------------------
# Stage 1: Rust builder (release binary)
# ------------------------------------------------------------------------------
FROM rust:1-slim-bookworm AS builder

WORKDIR /app/performance

# Copy workspace manifests and member sources needed by Cargo workspace resolution.
COPY performance/Cargo.toml performance/Cargo.lock ./
COPY performance/radio-transcriber/Cargo.toml ./radio-transcriber/Cargo.toml
COPY performance/radio-transcriber/src ./radio-transcriber/src
COPY performance/dispatch-consumer/Cargo.toml ./dispatch-consumer/Cargo.toml
COPY performance/dispatch-consumer/migrations ./dispatch-consumer/migrations
COPY performance/dispatch-consumer/src ./dispatch-consumer/src

# Build the release binary (target dir is a cache mount, so copy it out in the same RUN step).
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=dispatch-consumer-target,target=/app/performance/target \
    cargo build --release --locked -p dispatch-consumer \
    && mkdir -p /out \
    && cp target/release/dispatch-consumer /out/dispatch-consumer

# ------------------------------------------------------------------------------
# Stage 2: Minimal runtime image
# ------------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /out/dispatch-consumer /usr/local/bin/dispatch-consumer

CMD ["dispatch-consumer"]
