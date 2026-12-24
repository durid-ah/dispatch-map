# syntax=docker/dockerfile:1.9
# Build from the repository root:
#   docker build -f performance/radio-transcriber/Dockerfile .

# ------------------------------------------------------------------------------
# Stage 1: Rust builder (release binary)
# ------------------------------------------------------------------------------
FROM rust:1-slim-bookworm AS builder

# Native toolchain for whisper-rs (whisper.cpp via cmake + bindgen/libclang)
# and TLS roots for the `ort` ONNX Runtime binary download at build time.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        cmake \
        make \
        g++ \
        clang \
        libclang-dev \
        pkg-config \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Compile whisper.cpp/ggml with clang: Debian's GCC 12 rejects ggml's arm64
# NEON fp16 intrinsics ("inlining failed ... target specific option mismatch").
ENV CC=clang CXX=clang++

WORKDIR /app/performance

COPY performance/Cargo.toml performance/Cargo.lock ./
COPY performance/radio-transcriber/Cargo.toml ./radio-transcriber/Cargo.toml
COPY performance/radio-transcriber/src ./radio-transcriber/src
COPY performance/dispatch-consumer/Cargo.toml ./dispatch-consumer/Cargo.toml
COPY performance/dispatch-consumer/src ./dispatch-consumer/src

# Build, then stage the binary plus any ONNX Runtime shared libraries copied
# next to it by `ort`'s `copy-dylibs` feature (target dir is a cache mount, so
# artifacts must be copied out within the same RUN step).
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=radio-transcriber-target,target=/app/performance/target \
    cargo build --release --locked -p radio-transcriber \
    && mkdir -p /out/lib \
    && cp target/release/radio-transcriber /out/radio-transcriber \
    && find target/release -maxdepth 2 -name 'libonnxruntime*' -exec cp -P {} /out/lib/ \; \
    && ls -la /out /out/lib

# ------------------------------------------------------------------------------
# Stage 2: Runtime image with FFmpeg
# ------------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ffmpeg \
        ca-certificates \
        libstdc++6 \
        libgomp1 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

COPY --from=builder /out/radio-transcriber /usr/local/bin/radio-transcriber
COPY --from=builder /out/lib/ /usr/local/lib/radio-transcriber/
ENV LD_LIBRARY_PATH=/usr/local/lib/radio-transcriber

RUN mkdir -p /app/models

CMD ["radio-transcriber"]
