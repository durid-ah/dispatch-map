---
feature: radio-diarization
title: Radio Diarization (WhisperX Pipeline)
status: experimental
packages:
  - packages/radio-diarizer
source_files:
  - packages/radio-diarizer/pyproject.toml
  - packages/radio-diarizer/Dockerfile
  - packages/radio-diarizer/README.md
  - packages/radio-diarizer/config.py
  - packages/radio-diarizer/pipeline.py
  - packages/radio-diarizer/main.py
  - run-dev.sh
tests:
  - packages/radio-diarizer/tests/test_diarizer.py
---

# Radio Diarization (WhisperX Pipeline)

## 1. Overview

`radio-diarizer` is a standalone Python service that transcribes and speaker-diarizes dispatch radio audio using **WhisperX** (`faster-whisper` STT → `wav2vec2` forced word-level alignment → `pyannote.audio` speaker diarization). It sits alongside `performance/radio-transcriber` (Rust) and stays outside the root `uv` workspace because WhisperX/PyTorch/`pyannote.audio` require Python `>=3.10,<3.13` rather than the workspace's Python `>=3.14`.

## 2. Requirements & Behavior

- **Startup pre-flight** (fails fast, non-zero exit): validate env config (including `HF_TOKEN`), verify `AUDIO_FILE_PATH` exists and is a readable regular file, and ensure `MODELS_DIR` exists and is writable before loading ML models.
- **3-stage WhisperX pipeline**:
  1. Transcription via `faster-whisper` (`whisperx.load_model` / `transcribe`).
  2. Forced word-level alignment via `wav2vec2` (`whisperx.load_align_model` / `align`).
  3. Speaker diarization via `pyannote.audio` (`whisperx.DiarizationPipeline` / `assign_word_speakers`), passing `min_speakers`/`max_speakers` when configured.
- **Model cache & credentials**: `HF_HOME` and `TORCH_HOME` default to `<MODELS_DIR>/huggingface` and `<MODELS_DIR>/torch`, keeping downloaded weights inside the git-ignored mounted volume. Gated `pyannote` models require `HF_TOKEN` from a local `.env` or runtime environment.
- **Output**: Empty segments are filtered out, missing speaker labels default to `UNKNOWN`, and segments are printed as timestamped text lines (`[MM:SS.cc -> MM:SS.cc] SPEAKER_XX: text`) or JSON lines (`OUTPUT_FORMAT=json`).

## 3. Interfaces & Contracts

- **Environment variables** (`packages/radio-diarizer/config.py`; empty values count as unset):

  | Variable | Default | Constraint |
  |---|---|---|
  | `HF_TOKEN` | required | non-empty Hugging Face token |
  | `AUDIO_FILE_PATH` | `samples/sample_dispatch.mp3` | readable regular file |
  | `MODELS_DIR` | `models` | writable directory |
  | `WHISPERX_MODEL` | `base.en` | non-empty |
  | `WHISPERX_DEVICE` | `cpu` | `cpu`, `cuda`, `auto` |
  | `WHISPERX_COMPUTE_TYPE` | `int8` | non-empty |
  | `WHISPERX_BATCH_SIZE` | `8` | integer > 0 |
  | `WHISPERX_LANGUAGE` | `en` | non-empty |
  | `WHISPERX_DIARIZE_MODEL` | `pyannote/speaker-diarization-3.1` | non-empty |
  | `WHISPERX_MIN_SPEAKERS` | unset | integer > 0 |
  | `WHISPERX_MAX_SPEAKERS` | unset | integer > 0, `>= WHISPERX_MIN_SPEAKERS` |
  | `OUTPUT_FORMAT` | `text` | `text`, `json` |
  | `LOG_LEVEL` | `INFO` | `DEBUG`, `INFO`, `WARNING`, `ERROR`, `CRITICAL` |

- **Container**: `docker-compose.yml` and `docker-compose.no-nominatim.yml` define `radio-diarizer` under the optional `diarization` profile (`restart: "no"`), mounting `performance/radio-transcriber/samples` read-only and `performance/radio-transcriber/models` read-write.
- **CLI**: `./run-dev.sh diarizer` (local) or `docker compose --profile diarization up --build radio-diarizer`.
- **Database / API**: none (see [architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected Outcome / UX |
|---|---|---|
| Missing/blank `HF_TOKEN` | `Config.from_env` raises `ConfigError` | Non-zero exit with token & terms instructions |
| Invalid device, format, batch size, or speaker bounds | `Config.from_env` raises `ConfigError` | Non-zero exit before loading models |
| Audio file missing, directory, or unreadable | `run_preflight` raises `PipelineError` | Non-zero exit with path diagnostic |
| `pyannote` 401/403/gated model error | `classify_hf_error` wraps as `PipelineError` | Clear message pointing to `HF_TOKEN` and model terms acceptance |
| `whisperx` not installed locally | `_import_whisperx` raises `PipelineError` | Guidance to install Python 3.10–3.12 env or use Docker profile |
| Segment with blank text or missing speaker | Filtered / defaulted to `UNKNOWN` | Clean speaker-labeled output |

## 5. Verification

- **Offline unit tests**: `uv run python -m unittest discover packages/radio-diarizer/tests` (also included in `./run-dev.sh spec:verify`).
- **Real audio + gated models**: set `HF_TOKEN` in `.env`, accept Hugging Face terms for `pyannote/speaker-diarization-3.1` and `pyannote/segmentation-3.0`, then run `docker compose --profile diarization up --build radio-diarizer`.
