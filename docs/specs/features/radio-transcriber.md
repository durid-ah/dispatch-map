---
feature: radio-transcriber
title: Radio Transcriber Local Audio Ingestion
status: experimental
packages:
  - performance/radio-transcriber
source_files:
  - performance/Cargo.toml
  - performance/Cargo.lock
  - performance/radio-transcriber/Cargo.toml
  - performance/radio-transcriber/Dockerfile
  - performance/radio-transcriber/src/lib.rs
  - performance/radio-transcriber/src/main.rs
  - performance/radio-transcriber/src/config.rs
  - performance/radio-transcriber/src/file_ingest.rs
  - performance/radio-transcriber/src/types.rs
  - performance/radio-transcriber/src/models.rs
  - performance/radio-transcriber/src/vad.rs
  - performance/radio-transcriber/src/transcriber.rs
tests:
  - performance/radio-transcriber/src/config.rs
  - performance/radio-transcriber/src/file_ingest.rs
  - performance/radio-transcriber/src/main.rs
  - performance/radio-transcriber/src/types.rs
---

# Radio Transcriber Local Audio Ingestion

## 1. Overview

`radio-transcriber` is a Rust service and a member of the `performance/` Cargo workspace. It ingests pre-recorded dispatch radio audio (`.mp3`, `.wav`, `.m4a`, or any format supported by FFmpeg) from a local samples directory, spawns an asynchronous `ffmpeg` child process to decode and resample the stream into standardized 16-bit signed little-endian mono linear PCM (`s16le`, strictly `16,000 Hz`), and streams fixed-duration `AudioChunk` payloads (`100ms` / `3,200 bytes` by default) over a bounded `tokio::sync::mpsc` channel to an asynchronous consumer worker with optional real-time pacing.

The crate is split into a library (`src/lib.rs`) and a binary entry point (`src/main.rs`), defining shared pipeline contracts (`src/types.rs`), extended VAD/Whisper/model configuration (`src/config.rs`), and placeholder modules (`models`, `vad`, `transcriber`) for upcoming Silero VAD and embedded Whisper STT stages.

## 2. Requirements & Behavior

- Library + binary layout: `src/lib.rs` exposes `pub mod config; pub mod file_ingest; pub mod models; pub mod transcriber; pub mod types; pub mod vad;` and `src/main.rs` imports from `radio_transcriber::*` so public pipeline APIs can be developed and checked independently before final wiring.
- Startup and pipeline sequence in `src/main.rs`:
  1. Initializes `tracing_subscriber` with `RUST_LOG` (default `info`).
  2. Builds `Config` from environment variables and logs both the ingestion values (`INGEST_MODE`, `AUDIO_FILE_PATH`, `SAMPLE_RATE`, `CHUNK_DURATION_MS`, `SIMULATE_REALTIME`, `SAMPLES_DIR`) and the resolved speech pipeline configuration (`MODELS_DIR`, `AUTO_DOWNLOAD_MODELS`, `VAD_MODEL_PATH`, `WHISPER_MODEL_PATH`, `WHISPER_THREADS`, whether `WHISPER_INITIAL_PROMPT` is set, `VAD_THRESHOLD`, `VAD_PRE_ROLL_MS`, `VAD_MIN_SPEECH_MS`, `VAD_SILENCE_MS`, `VAD_MAX_SPEECH_MS`).
  3. Runs `verify_samples_dir()`. It requires `SAMPLES_DIR` to exist, be a directory, and be readable, and logs sorted entry names. Any failure aborts startup with a non-zero exit.
  4. Runs `verify_ffmpeg()`, which executes `ffmpeg -version` and logs the first output line. A missing binary or non-zero exit aborts startup.
  5. Instantiates `FileAudioIngester` from `FileIngestConfig`, opens a bounded `mpsc::channel::<AudioChunk>(32)`, and spawns an asynchronous consumer worker task along with a `Ctrl+C` / `SIGTERM` signal watcher.
  6. Executes `FileAudioIngester::run(tx)` to stream PCM chunks to the consumer. On clean EOF, the consumer drains remaining buffered chunks, logs final totals, and the process exits `0`. On `Ctrl+C` / `SIGTERM`, the consumer drops `rx`, triggering immediate termination and reaping of `ffmpeg`, and the process exits `0`.
- Local file ingestion and PCM transcoding in `src/file_ingest.rs`:
  - Computes chunk size as `sample_rate * channels * 2 * chunk_duration_ms / 1_000` bytes (`3,200` bytes at `16,000 Hz`, 1 channel, `100ms`).
  - Checks that `file_path` exists and is a regular file before spawning `ffmpeg`.
  - Spawns `ffmpeg -nostdin -i <file_path> -ac <channels> -ar <sample_rate> -f s16le -loglevel error pipe:1` with `stdin` set to null, `stdout`/`stderr` piped, and `kill_on_drop(true)`.
  - Drains `stderr` concurrently in a background task so pipe buffers never stall `ffmpeg` while preserving diagnostic messages on failure.
  - Reads exact `chunk_byte_size()` slices from `stdout`; emits any trailing partial chunk (`0 < len < chunk_byte_size`) at EOF so tail audio is preserved.
  - When `simulate_realtime` is `true`, sleeps for the remaining chunk interval between emissions using `tokio::time::sleep` while listening for `tx.closed()` for immediate shutdown. When `false`, emits chunks at full batch speed.
  - Cleanly kills and reaps (`child.kill().await` + `child.wait().await`) the `ffmpeg` child process whenever the receiver channel closes early.
- Relative paths resolve against the process working directory:
  - `/app` in the container, so `samples/...` resolves to the mounted `/app/samples`.
  - `performance/radio-transcriber` with `./run-dev.sh transcriber`.

## 3. Interfaces & Contracts

- **Environment variables** (`src/config.rs`; empty values count as unset):

  | Variable | Default | Accepted values |
  |---|---|---|
  | `INGEST_MODE` | `file` | `file` (case-insensitive) |
  | `AUDIO_FILE_PATH` | `samples/sample_dispatch.mp3` | Any regular file path |
  | `SIMULATE_REALTIME` | `true` | `true/false/1/0/yes/no/on/off` |
  | `SAMPLE_RATE` | `16000` | Must be `16000` (FFmpeg resamples inputs to `16,000 Hz` for Silero VAD and Whisper) |
  | `CHUNK_DURATION_MS` | `100` | Positive integer (`u32 > 0`) |
  | `SAMPLES_DIR` | `samples` | Any directory path |
  | `MODELS_DIR` | `models` | Any directory path |
  | `AUTO_DOWNLOAD_MODELS` | `true` | `true/false/1/0/yes/no/on/off` |
  | `VAD_MODEL_PATH` | `<MODELS_DIR>/silero_vad.onnx` | Any file path |
  | `WHISPER_MODEL_PATH` | `<MODELS_DIR>/ggml-base.en-q5_1.bin` | Any file path |
  | `WHISPER_THREADS` | `min(available_parallelism, 4)` | Positive integer (`u32 > 0`) |
  | `WHISPER_INITIAL_PROMPT` | `None` | Any non-empty string |
  | `VAD_THRESHOLD` | `0.5` | Float in `(0.0, 1.0]` |
  | `VAD_PRE_ROLL_MS` | `300` | Integer in `0..=2000` |
  | `VAD_MIN_SPEECH_MS` | `250` | Positive integer (`u32 > 0`) |
  | `VAD_SILENCE_MS` | `500` | Positive integer (`u32 > 0`) |
  | `VAD_MAX_SPEECH_MS` | `28000` | Integer in `(VAD_MIN_SPEECH_MS..=29500]` |
  | `RUST_LOG` | `info` | `tracing-subscriber` `EnvFilter` syntax |

- **Shared Pipeline Contracts** (`src/types.rs`):
  - `SpeechSegment { feed_id: String, source_path: PathBuf, segment_index: u64, start_ms: u64, end_ms: u64, samples_f32: Vec<f32> }` with `duration_ms(&self) -> u64` (saturating subtraction).
  - `TranscriptOutput { text: String, avg_prob: f32, inference_ms: u64 }`.
  - `FrameSpeechScorer` trait: `score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32>` and `reset(&mut self)`.
  - `Transcriber: Send + Sync` trait: `fn transcribe(&self, segment: &SpeechSegment) -> impl Future<Output = Result<TranscriptOutput>> + Send`.
- **Internal Rust Payload Contract** (`src/file_ingest.rs`):
  - `FileIngestConfig { file_path: PathBuf, sample_rate: u32, channels: u16, chunk_duration_ms: u32, simulate_realtime: bool }` (implements `Default` and `From<&Config>`).
  - `AudioChunk { feed_id: String, source_path: PathBuf, pcm_bytes: Vec<u8>, sample_rate: u32, channels: u16, sequence: u64 }`.
  - `IngestStats { chunks_sent: u64, bytes_sent: u64, stopped_early: bool }`.
  - `FileAudioIngester::new(config)`, `FileAudioIngester::chunk_byte_size(&self) -> usize`, and `FileAudioIngester::run(&self, tx: mpsc::Sender<AudioChunk>) -> Result<IngestStats>`.
- **Cargo Dependencies & Features** (`performance/radio-transcriber/Cargo.toml`):
  - Dependencies: `whisper-rs`, `ort` (`download-binaries`, `copy-dylibs`, `tls-rustls`), `reqwest` (`rustls-tls`, `stream`), `sha2`, and `futures-util` alongside `anyhow`, `tokio`, `tracing`, and `tracing-subscriber`.
  - Optional features (off by default): `metal = ["whisper-rs/metal"]` and `cuda = ["whisper-rs/cuda"]`.
- **Container** (`performance/radio-transcriber/Dockerfile`): built from the repository root.
  - Builder stage: `rust:1-slim-bookworm` with `cmake`, `make`, `g++`, `clang`, `libclang-dev`, `pkg-config`, `ca-certificates`, and `CC=clang CXX=clang++`, running `cargo build --release --locked -p radio-transcriber` and staging the release binary plus any `libonnxruntime*` shared libraries. (Note: native macOS `cargo build` requires `brew install cmake`.)
  - Runtime stage: `debian:bookworm-slim` with `ffmpeg`, `ca-certificates`, `libstdc++6`, and `libgomp1`, setting `LD_LIBRARY_PATH=/usr/local/lib/radio-transcriber`, creating `/app/models`, `WORKDIR /app`, `CMD ["radio-transcriber"]`.
- **Docker Compose** (`docker-compose.yml`): the `radio-transcriber` service passes the variables above, mounts `./performance/radio-transcriber/samples:/app/samples:ro`, and uses `restart: "no"` so finite sample runs do not loop continuously after EOF.
- **Developer CLI**: `./run-dev.sh transcriber` (alias `radio-transcriber`) runs `cargo run` inside `performance/radio-transcriber`.
- **Database / API**: none. The service doesn't touch PostgreSQL or the FastAPI contracts (see [architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected Outcome / UX |
|---|---|---|
| `INGEST_MODE` is not `file` | `Config::from_env` returns `unsupported INGEST_MODE` | Process exits non-zero with the error logged |
| `SIMULATE_REALTIME` is not a recognized boolean | `Config::from_env` returns `invalid SIMULATE_REALTIME` | Process exits non-zero |
| `SAMPLE_RATE` is not `16000` (including `0`, negative, non-numeric, or other rates like `8000`) | `Config::from_env` returns an `invalid SAMPLE_RATE` diagnostic explaining FFmpeg resamples inputs to `16,000 Hz` for Silero VAD and Whisper | Process exits non-zero |
| `CHUNK_DURATION_MS` is `0` or non-numeric | `Config::from_env` returns an invalid value error | Process exits non-zero |
| `AUTO_DOWNLOAD_MODELS` is not a recognized boolean | `Config::from_env` returns `invalid AUTO_DOWNLOAD_MODELS` | Process exits non-zero |
| `WHISPER_THREADS` is `0` or non-numeric | `Config::from_env` returns `invalid WHISPER_THREADS` | Process exits non-zero |
| `VAD_THRESHOLD` is outside `(0.0, 1.0]` or `NaN` | `Config::from_env` returns `invalid VAD_THRESHOLD` | Process exits non-zero |
| `VAD_PRE_ROLL_MS` is `> 2000` or non-numeric | `Config::from_env` returns `invalid VAD_PRE_ROLL_MS` | Process exits non-zero |
| `VAD_MIN_SPEECH_MS` or `VAD_SILENCE_MS` is `0` or non-numeric | `Config::from_env` returns an invalid value error | Process exits non-zero |
| `VAD_MAX_SPEECH_MS` is `<= VAD_MIN_SPEECH_MS`, `> 29500`, or non-numeric | `Config::from_env` returns an `invalid VAD_MAX_SPEECH_MS` error | Process exits non-zero |
| Samples directory is missing, unreadable, or a file | `verify_samples_dir` fails | Process exits non-zero; fix the volume mount or `SAMPLES_DIR` |
| `ffmpeg` is not installed or not on `PATH` | `verify_ffmpeg` fails | Process exits non-zero; use the runtime image or install ffmpeg locally |
| `AUDIO_FILE_PATH` does not exist or is a directory | `FileAudioIngester::run` fails pre-flight metadata check before spawning `ffmpeg` | Process exits non-zero with a clear path error |
| Audio file is corrupted or unsupported by FFmpeg | `ffmpeg` exits non-zero; stderr is collected and returned in the error | Process exits non-zero with FFmpeg status and stderr diagnostics |
| Audio duration is not an exact multiple of `CHUNK_DURATION_MS` | Final trailing bytes (`0 < len < chunk_byte_size`) are emitted as the last `AudioChunk` before clean EOF | No tail audio is dropped; process exits `0` |
| Consumer channel closes early or `Ctrl+C`/`SIGTERM` is received | `tx.closed()` / `SendError` breaks the read/sleep loop; `ffmpeg` is killed and reaped via `child.kill()` + `child.wait()` | Clean shutdown with exit `0` and zero orphaned `ffmpeg` processes |

## 5. Verification

- **Automated Tests**:
  - `src/config.rs`: defaults, empty-value fallback, overrides, boolean parsing, `SAMPLE_RATE != 16000` rejection, invalid mode/boolean/`CHUNK_DURATION_MS`/`WHISPER_THREADS`/`VAD_*` rejection, and `MODELS_DIR`/`VAD_MODEL_PATH`/`WHISPER_MODEL_PATH` resolution.
  - `src/types.rs`: `SpeechSegment::duration_ms` calculation and saturating underflow when `end_ms < start_ms`.
  - `src/file_ingest.rs`: default config, chunk byte size calculations (8kHz, 16kHz, 48kHz, mono/stereo, varying chunk durations), zero-value config rejection, missing-file and directory errors, 44.1kHz-stereo-to-16kHz-mono resampling & clean EOF detection, trailing partial chunk emission at EOF, `simulate_realtime` pacing timing, early receiver-close termination without hanging, and corrupted-file error reporting.
  - `src/main.rs`: samples directory listing, missing directory, and file-instead-of-directory errors.
  - Run `cargo test --manifest-path performance/radio-transcriber/Cargo.toml`, `cargo clippy --manifest-path performance/radio-transcriber/Cargo.toml --all-targets -- -D warnings`, `cargo fmt --manifest-path performance/radio-transcriber/Cargo.toml -- --check`, and `docker build -f performance/radio-transcriber/Dockerfile .`.
- **Manual Checks**:
  - Generate a local sample (e.g., `ffmpeg -f lavfi -i sine=frequency=440:duration=2 -q:a 2 performance/radio-transcriber/samples/sample_dispatch.mp3`) and run `SIMULATE_REALTIME=false ./run-dev.sh transcriber` and `SIMULATE_REALTIME=true ./run-dev.sh transcriber` to verify 3,200-byte chunk streaming, ~100ms real-time pacing, and clean EOF exit.
  - Interrupt a longer run with `Ctrl+C` and confirm no `ffmpeg` child process remains (`pgrep -fl ffmpeg`).
