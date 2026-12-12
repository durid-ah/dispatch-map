---
feature: radio-transcriber
title: Radio Transcriber VAD & Whisper Pipeline
status: experimental
packages:
  - performance/radio-transcriber
source_files:
  - performance/Cargo.toml
  - performance/Cargo.lock
  - performance/radio-transcriber/Cargo.toml
  - performance/radio-transcriber/Dockerfile
  - performance/radio-transcriber/models/README.md
  - performance/radio-transcriber/src/lib.rs
  - performance/radio-transcriber/src/main.rs
  - performance/radio-transcriber/src/config.rs
  - performance/radio-transcriber/src/file_ingest.rs
  - performance/radio-transcriber/src/types.rs
  - performance/radio-transcriber/src/models.rs
  - performance/radio-transcriber/src/vad.rs
  - performance/radio-transcriber/src/transcriber.rs
  - scripts/fetch_transcriber_models.sh
  - run-dev.sh
tests:
  - performance/radio-transcriber/src/config.rs
  - performance/radio-transcriber/src/file_ingest.rs
  - performance/radio-transcriber/src/main.rs
  - performance/radio-transcriber/src/models.rs
  - performance/radio-transcriber/src/transcriber.rs
  - performance/radio-transcriber/src/types.rs
  - performance/radio-transcriber/src/vad.rs
---

# Radio Transcriber VAD & Whisper Pipeline

## 1. Overview

`radio-transcriber` is a standalone Rust service in the `performance/` Cargo workspace implementing a 3-stage asynchronous speech pipeline for narrowband push-to-talk (PTT) emergency dispatch radio:

1. **Audio Ingestion (`src/file_ingest.rs`)**: Decodes local audio files (`.mp3`, `.wav`, `.m4a`, or any format supported by FFmpeg) into `16,000 Hz` mono `s16le` linear PCM chunks (`100ms` / `3,200 bytes` by default) with optional real-time pacing.
2. **Neural VAD & PTT Segmentation (`src/vad.rs`)**: Re-frames PCM chunks into `512`-sample (`32ms`) windows, scores each frame with in-process Silero VAD v5 (`ort` ONNX Runtime), and emits bounded `SpeechSegment` utterances using radio-tuned pre-roll, hysteresis, silence hangover, minimum speech filtering, and forced max-duration splitting.
3. **Embedded STT & Artifact Filtering (`src/transcriber.rs`)**: Runs local `whisper-rs` (`whisper.cpp` GGML) inference sequentially inside `tokio::task::spawn_blocking`, filters Whisper non-speech artifacts (`[BLANK_AUDIO]`, `(static)`, bracketed tags), and emits structured `tracing::info!` transcript events.

The service stays decoupled from PostgreSQL and `packages/api` while placing STT behind the async `Transcriber` trait (`src/types.rs`) and providing hybrid SHA-256 model provisioning (`src/models.rs`, `scripts/fetch_transcriber_models.sh`).

## 2. Requirements & Behavior

- **Library + binary layout**: `src/lib.rs` exposes `config`, `file_ingest`, `models`, `transcriber`, `types`, and `vad`; `src/main.rs` wires the 3-stage pipeline.
- **Startup pre-flight sequence (`src/main.rs`)**:
  1. Initializes `tracing_subscriber` with `RUST_LOG` (default `info`).
  2. Resolves `Config::from_env` and logs both ingestion and speech pipeline configuration.
  3. Runs `verify_samples_dir(&cfg.samples_dir)` (requires an accessible, readable directory; logs sorted entry names).
  4. Runs `verify_ffmpeg()` (`ffmpeg -version`).
  5. Calls `ensure_model_file` on both `VAD_MODEL_PATH` and `WHISPER_MODEL_PATH` (verifying SHA-256 checksums for built-in manifest models or non-empty regular file checks for custom models, and atomically downloading missing manifest models via `<target>.part.<pid>` when `AUTO_DOWNLOAD_MODELS=true`).
  6. Initializes `SileroVadScorer` (`intra_threads = 1`), `VadSegmenter`, and `Arc<WhisperLocalTranscriber>` before spawning `ffmpeg`.
- **3-stage asynchronous pipeline, backpressure & shutdown**:
  - `FileAudioIngester` → `mpsc::channel::<AudioChunk>(32)` → `run_vad_worker` (per-chunk receipt logged at `debug!`) → `mpsc::channel::<SpeechSegment>(16)` → `run_transcription_worker`.
  - Clean EOF: `run_vad_worker` calls `segmenter.flush_eof()` (zero-padding any `<512`-sample remainder frame and finalizing any open utterance), forwards any final segment, and closes `segment_tx`; `run_transcription_worker` drains all queued segments before `"radio-transcriber finished"` logs final counters (`chunks_sent`, `bytes_sent`, `chunks_consumed`, `bytes_consumed`, `speech_segments`, `speech_duration_ms`, `transcripts_emitted`, `segments_filtered`, `segments_failed`, `stopped_early`) and exits `0`.
  - `Ctrl+C` / `SIGTERM`: `shutdown_rx` cancels active awaits in both `run_vad_worker` and `run_transcription_worker`, dropping channel receivers immediately so `FileAudioIngester` kills and reaps `ffmpeg` (`child.kill()` + `child.wait()`) without waiting on pending STT jobs, exiting `0`.
- **Silero VAD v5 & PTT segmentation (`src/vad.rs`)**:
  - Converts `s16le` bytes to normalized `f32` (`sample as f32 / 32768.0`) and accumulates across chunks into exact `512`-sample frames (`1,600`-sample `100ms` chunks emit 3 frames and carry `64` samples forward).
  - Maintains Silero v5's `(2, 1, 128)` recurrent state tensor and `64`-sample context prefix (`[1, 576]` input tensor, scalar `i64` `sr = 16000`).
  - Applies `300ms` pre-roll retention, hysteresis (`VAD_THRESHOLD` enter / `(VAD_THRESHOLD - 0.15).max(0.1)` exit), `500ms` trailing silence hangover, `<250ms` squelch click rejection, and `28,000ms` forced utterance splitting without dropped samples.
  - Derives `start_ms` and `end_ms` deterministically from cumulative 16 kHz sample counts (`sample * 1_000 / 16_000`).
- **Embedded Whisper STT & artifact filtering (`src/transcriber.rs`)**:
  - Loads `WhisperContext` once at startup (enabling GPU context parameters only under `metal` or `cuda` Cargo features) and runs Greedy decoding (`best_of: 1`, `language = "en"`, `translate = false`, `no_context = true`, `temperature = 0.0`, `suppress_blank = true`, `no_speech_thold = 0.6`, internal prints disabled, optional `WHISPER_INITIAL_PROMPT`) sequentially inside `tokio::task::spawn_blocking`.
  - Sanitizes whitespace and filters non-speech artifacts (`[BLANK_AUDIO]`, `[MUSIC]`, `(static)`, `(inaudible)`, pure `[...]`/`(...)` tags, and bare punctuation) to `""`; computes mean token probability over non-EOT tokens.
  - Emits one `tracing::info!` per non-empty transcript (`feed_id`, `segment_index`, `start_ms`, `end_ms`, `duration_ms`, `inference_ms`, `rtf`, `avg_prob`, `text`), logs filtered segments at `debug!`, and logs single-utterance STT errors at `error!` (incrementing `segments_failed` without halting subsequent segments).
- **Hybrid model provisioning & CLI (`src/models.rs`, `scripts/fetch_transcriber_models.sh`)**:
  - Built-in manifest pins `silero_vad.onnx` (`snakers4/silero-vad@v5.1.2`), `ggml-base.en-q5_1.bin`, and `ggml-small.en-q5_1.bin` (`ggerganov/whisper.cpp` Hugging Face resolve URLs) with SHA-256 digests.
  - `./run-dev.sh transcriber:models [model...|all]` fetches and SHA-256-verifies weights idempotently via `curl -fL` + `.part.$$` atomic rename into `performance/radio-transcriber/models/` (weights and `.part*` files are git-ignored while `.gitkeep` and `README.md` stay tracked).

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
  - `SpeechSegment { feed_id: String, source_path: PathBuf, segment_index: u64, start_ms: u64, end_ms: u64, samples_f32: Vec<f32> }` (`duration_ms(&self) -> u64`).
  - `TranscriptOutput { text: String, avg_prob: f32, inference_ms: u64 }`.
  - `FrameSpeechScorer` trait: `score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32>` and `reset(&mut self)`.
  - `Transcriber: Send + Sync` trait: `fn transcribe(&self, segment: &SpeechSegment) -> impl Future<Output = Result<TranscriptOutput>> + Send`.
- **Module APIs**:
  - `src/file_ingest.rs`: `FileIngestConfig`, `AudioChunk`, `IngestStats`, `FileAudioIngester`.
  - `src/models.rs`: `KnownModel`, `KNOWN_MODELS`, `ModelSource`, `lookup_known_model`, `ensure_model_file`, `ensure_model_file_with`.
  - `src/vad.rs`: `pcm_s16le_to_f32`, `VadConfig`, `VadSegmenter`, `SileroVadScorer`.
  - `src/transcriber.rs`: `sanitize_transcript`, `average_token_probability`, `MockResponse`, `MockTranscriber`, `WhisperConfig`, `WhisperLocalTranscriber`.
- **Container & Docker Compose** (`performance/radio-transcriber/Dockerfile`, `docker-compose.yml`):
  - Multi-stage build (`rust:1-slim-bookworm` builder → `debian:bookworm-slim` runtime with `ffmpeg` and staged `libonnxruntime*` libraries under `/usr/local/lib/radio-transcriber`).
  - `docker-compose.yml` mounts `./performance/radio-transcriber/samples:/app/samples:ro` and `./performance/radio-transcriber/models:/app/models` (read-write), passes all ingestion/model/VAD/Whisper env vars, and sets `restart: "no"`.
- **Developer CLI** (`run-dev.sh`):
  - `./run-dev.sh transcriber` (`cargo run` in `performance/radio-transcriber`).
  - `./run-dev.sh transcriber:models [model...|all]` (invokes `scripts/fetch_transcriber_models.sh`).
- **Database / API**: none. The service doesn't touch PostgreSQL or the FastAPI contracts (see [architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected Outcome / UX |
|---|---|---|
| Invalid `Config` env var (`INGEST_MODE`, booleans, `SAMPLE_RATE != 16000`, `CHUNK_DURATION_MS`, `WHISPER_THREADS`, `VAD_*`) | `Config::from_env` returns a descriptive diagnostic | Process exits non-zero before touching files or models |
| Samples directory missing, unreadable, or a file; or `ffmpeg` missing | `verify_samples_dir` / `verify_ffmpeg` fails | Process exits non-zero |
| Cached manifest model has mismatched SHA-256 | `ensure_model_file` fails with corruption diagnostic suggesting deletion or `./run-dev.sh transcriber:models` | Corrupt weights are never loaded into ORT/Whisper |
| Model missing and `AUTO_DOWNLOAD_MODELS=false`, or missing custom filename | `ensure_model_file` fails fast referencing `./run-dev.sh transcriber:models`, `AUTO_DOWNLOAD_MODELS=true`, or `VAD_MODEL_PATH`/`WHISPER_MODEL_PATH` | Process exits non-zero cleanly |
| Auto-download interrupted or checksum mismatches | Streamed `.part.<pid>` file is deleted and never renamed to target | No truncated/corrupt model files left on disk |
| `AUDIO_FILE_PATH` missing, directory, or corrupted | `FileAudioIngester::run` fails pre-flight check or collects `ffmpeg` stderr | Process exits non-zero with diagnostics |
| Short squelch click (`< 250ms`) or brief mid-utterance pause (`< 500ms`) | Squelch click is discarded; mid-utterance pause bridges into a single utterance | Fewer bogus hallucinations and fragmented addresses |
| Continuous transmission exceeds `VAD_MAX_SPEECH_MS` (`28,000ms`) | `VadSegmenter` force-splits at `max_speech_samples` with zero dropped samples | Long BOLO/open-mic audio stays under Whisper's 30s ceiling |
| Non-aligned trailing audio at EOF without trailing silence | `VadSegmenter::flush_eof()` zero-pads remainder frame to 512 samples and finalizes any open utterance; STT drains remaining segments | Tail speech is transcribed before clean exit `0` |
| Whisper emits non-speech artifact (`[BLANK_AUDIO]`, `(static)`, etc.) | `sanitize_transcript` returns `""`; logged at `debug!` and counted in `segments_filtered` | No spurious transcripts logged |
| Single utterance STT call errors | Logged at `error!`, counted in `segments_failed`, worker continues | One bad segment never aborts the stream |
| `Ctrl+C` / `SIGTERM` received | Shutdown watch cancels VAD and STT workers and drops receivers; `ffmpeg` is killed and reaped | Prompt exit `0` with zero orphaned `ffmpeg` processes |

## 5. Verification

- **Automated Tests**:
  - `src/config.rs`: defaults, empty-value fallback, overrides, `SAMPLE_RATE != 16000` rejection, `MODELS_DIR`/`VAD_*`/`WHISPER_*` validation.
  - `src/types.rs`: `SpeechSegment::duration_ms` and saturating underflow.
  - `src/file_ingest.rs`: chunk byte sizes, error cases, resampling, partial EOF chunk, real-time pacing, and early receiver close.
  - `src/models.rs`: manifest lookup, cached valid/corrupt SHA-256, custom file checks, fail-fast on missing known/custom files, and local `TcpListener` atomic `.part.<pid>` download pass/mismatch/HTTP-error cleanup.
  - `src/vad.rs`: `pcm_s16le_to_f32`, `1,600 -> 512` remainder carry, `300ms` pre-roll, `<250ms` squelch filter, hysteresis + `500ms` pause bridging, `28s` forced split, `flush_eof` zero-padding, sample-derived timestamps, missing ONNX file error, and `#[ignore]` real `silero_vad.onnx` smoke test.
  - `src/transcriber.rs`: artifact filter vs. callsigns/addresses, probability averaging edge cases, `MockTranscriber` delay/error injection, `WhisperConfig` mapping, `threads == 0` / missing-model error handling, and `#[ignore]` real `ggml-base.en-q5_1.bin` smoke test.
  - `src/main.rs`: samples dir checks, offline end-to-end pipeline tests (EOF trailing-speech flush, lossless bounded backpressure in `SIMULATE_REALTIME=false`, per-utterance error isolation + filtering, prompt shutdown teardown), and `#[ignore]` real-model end-to-end pipeline smoke test.
- **Commands**:
  - Offline: `cargo test --manifest-path performance/radio-transcriber/Cargo.toml`, `cargo clippy --manifest-path performance/radio-transcriber/Cargo.toml --all-targets -- -D warnings`, `cargo fmt --manifest-path performance/radio-transcriber/Cargo.toml -- --check`, and `./run-dev.sh spec:verify`.
  - Real-model integration: `./run-dev.sh transcriber:models` followed by `cargo test --manifest-path performance/radio-transcriber/Cargo.toml -- --ignored`.
