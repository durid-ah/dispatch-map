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
  - performance/radio-transcriber/src/pipeline.rs
  - performance/radio-transcriber/src/speaker.rs
  - performance/radio-transcriber/src/test_support.rs
  - performance/radio-transcriber/src/vad.rs
  - performance/radio-transcriber/src/transcriber.rs
  - scripts/fetch_transcriber_models.sh
  - run-dev.sh
tests:
  - performance/radio-transcriber/src/config.rs
  - performance/radio-transcriber/src/file_ingest.rs
  - performance/radio-transcriber/src/main.rs
  - performance/radio-transcriber/src/models.rs
  - performance/radio-transcriber/src/pipeline.rs
  - performance/radio-transcriber/src/speaker.rs
  - performance/radio-transcriber/src/transcriber.rs
  - performance/radio-transcriber/src/vad.rs
---

# Radio Transcriber VAD & Whisper Pipeline

## 1. Overview

`radio-transcriber` is a standalone Rust service that transcribes push-to-talk dispatch radio audio in three async stages: FFmpeg ingestion → Silero VAD segmentation → local Whisper STT. It emits transcripts as `tracing` logs and has no database or API dependency.

## 2. Requirements & Behavior

- **Startup pre-flight** (fails fast, non-zero exit): validate config → verify samples dir is readable → verify `ffmpeg` → `ensure_model_file` for VAD and Whisper models → load models, all before spawning `ffmpeg`.
- **Pipeline**: ingester → bounded channel → VAD worker → bounded channel → STT worker. Bounded channels provide backpressure; no audio is dropped.
- **Ingestion**: FFmpeg decodes any supported file to 16 kHz mono `s16le` PCM in `CHUNK_DURATION_MS` chunks, optionally paced in real time.
- **VAD segmentation** (Silero v5, 512-sample / 32ms frames):
  - 300ms pre-roll, hysteresis (enter at `VAD_THRESHOLD`, exit at `max(VAD_THRESHOLD - 0.15, 0.1)`), 500ms silence hangover.
  - Utterances <250ms are discarded as squelch clicks.
  - Utterances are force-split at 28s with no dropped samples, keeping them under Whisper's 30s window.
  - Timestamps derive from cumulative sample counts, so they are deterministic.
- **STT**: Whisper runs sequentially in `spawn_blocking` with greedy, English-only, context-free decoding (temperature 0, optional `WHISPER_INITIAL_PROMPT`). GPU is used only under the `metal`/`cuda` Cargo features.
  - Non-speech artifacts (`[BLANK_AUDIO]`, `(static)`, pure bracketed tags, bare punctuation) are filtered out.
  - Each non-empty transcript is logged at `info!` with timing, real-time factor, mean token probability, and text.
- **Speaker diarization**: every non-empty utterance is passed through an ONNX voice embedding model (`OnnxSpeakerEmbedder`) and matched by cosine similarity against an in-memory `SpeakerRegistry` of persistent `SPEAKER_XX` centroids.
  - Clips shorter than `SPEAKER_MIN_EMBED_MS` can match an existing speaker but never seed a new profile or mutate a stored centroid, preventing noisy short calls (e.g., "Copy") from drifting speaker IDs.
  - `SPEAKER_MAX_SPEAKERS` bounds memory on long streams. Single-utterance embedding failures log a warning and still emit the transcript without a speaker label.
- **Shutdown**:
  - Clean EOF: the VAD worker flushes any partial frame and open utterance, STT drains queued segments, final counters are logged, exit `0`.
  - `Ctrl+C`/`SIGTERM`: workers cancel immediately without waiting on pending STT; `ffmpeg` is killed and reaped; exit `0`.
- **Model provisioning**: a built-in manifest pins `silero_vad.onnx` (v5.1.2), `ggml-base.en-q5_1.bin`, `ggml-small.en-q5_1.bin`, and `wespeaker.onnx` (WeSpeaker ResNet34-LM) with SHA-256 digests. Missing manifest models auto-download (when enabled) via an atomic `.part.<pid>` rename. Custom models only need to be non-empty files. Weights are git-ignored.

## 3. Interfaces & Contracts

- **Environment variables** (`src/config.rs`; empty values count as unset):

  | Variable | Default | Constraint |
  |---|---|---|
  | `INGEST_MODE` | `file` | `file` only |
  | `AUDIO_FILE_PATH` | `samples/sample_dispatch.mp3` | |
  | `SIMULATE_REALTIME` | `true` | boolean |
  | `SAMPLE_RATE` | `16000` | must be `16000` |
  | `CHUNK_DURATION_MS` | `100` | > 0 |
  | `SAMPLES_DIR` | `samples` | |
  | `MODELS_DIR` | `models` | |
  | `AUTO_DOWNLOAD_MODELS` | `true` | boolean |
  | `VAD_MODEL_PATH` | `<MODELS_DIR>/silero_vad.onnx` | |
  | `WHISPER_MODEL_PATH` | `<MODELS_DIR>/ggml-base.en-q5_1.bin` | |
  | `WHISPER_THREADS` | `min(cores, 4)` | > 0 |
  | `WHISPER_INITIAL_PROMPT` | unset | |
  | `VAD_THRESHOLD` | `0.5` | `(0.0, 1.0]` |
  | `VAD_PRE_ROLL_MS` | `300` | `0..=2000` |
  | `VAD_MIN_SPEECH_MS` | `250` | > 0 |
  | `VAD_SILENCE_MS` | `500` | > 0 |
  | `VAD_MAX_SPEECH_MS` | `28000` | `(VAD_MIN_SPEECH_MS, 29500]` |
  | `SPEAKER_MODEL_PATH` | `<MODELS_DIR>/wespeaker.onnx` | |
  | `SPEAKER_SIMILARITY_THRESHOLD` | `0.70` | `(0.0, 1.0]` |
  | `SPEAKER_MIN_EMBED_MS` | `1000` | > 0 |
  | `SPEAKER_MAX_SPEAKERS` | `64` | > 0 |
  | `RUST_LOG` | `info` | `EnvFilter` syntax |

  Booleans accept `true/false/1/0/yes/no/on/off`.
- **Extension seams** (`src/types.rs`): `FrameSpeechScorer` (VAD), `Transcriber` (STT), and `SpeakerEmbedder` (diarization) traits let alternative backends and mocks plug in.
- **Container**: Compose mounts `samples` read-only and `models` read-write, with `restart: "no"`.
- **CLI**: `./run-dev.sh transcriber` (run) and `./run-dev.sh transcriber:models [model...|all]` (fetch + verify weights).
- **Database / API**: none (see [architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected Outcome / UX |
|---|---|---|
| Invalid env var | `Config::from_env` returns a descriptive error | Non-zero exit before touching files/models |
| Samples dir or `ffmpeg` missing/unreadable | Pre-flight fails | Non-zero exit |
| Cached manifest model checksum mismatch | Fails with a corruption diagnostic | Corrupt weights are never loaded |
| Model missing and auto-download off (or custom path missing) | Fails, pointing to `transcriber:models` / env vars | Clean non-zero exit |
| Download interrupted or checksum mismatch | `.part` file deleted, never renamed | No corrupt models on disk |
| Audio file missing/invalid | Ingester fails with `ffmpeg` stderr | Non-zero exit with diagnostics |
| Squelch click <250ms / pause <500ms | Click discarded; pause bridged | Fewer hallucinations and fragmented addresses |
| Transmission >28s | Force-split, no dropped samples | Stays under Whisper's 30s limit |
| EOF mid-utterance | Remainder zero-padded and finalized; STT drains | Tail speech is transcribed |
| Whisper emits non-speech artifact | Filtered, counted in `segments_filtered` | No spurious transcripts |
| Single STT call fails | Logged at `error!`, counted, worker continues | One bad segment never aborts the stream |
| `Ctrl+C`/`SIGTERM` | Workers cancel; `ffmpeg` killed and reaped | Prompt exit `0`, no orphan processes |

## 5. Verification

- **Offline**: `cargo test --manifest-path performance/radio-transcriber/Cargo.toml`, `cargo clippy --manifest-path performance/radio-transcriber/Cargo.toml --all-targets -- -D warnings`, `cargo fmt --manifest-path performance/radio-transcriber/Cargo.toml -- --check`, `./run-dev.sh spec:verify`.
- **Real models**: `./run-dev.sh transcriber:models`, then `cargo test --manifest-path performance/radio-transcriber/Cargo.toml -- --ignored`.
