# Radio Diarizer (WhisperX)

Standalone Python service that transcribes and speaker-diarizes dispatch radio audio using **WhisperX** (`faster-whisper` + `wav2vec2` forced alignment + `pyannote.audio`).

This service is intentionally separate from the root `uv` workspace (which requires Python `>=3.14`) because WhisperX / PyTorch / `pyannote.audio` require Python 3.10–3.12. It lives alongside the existing Rust `performance/radio-transcriber` service.

## Hugging Face Token Setup

`pyannote.audio` diarization models are **gated** on Hugging Face. Before running this service:

1. Create a free Hugging Face account.
2. Accept the model terms on both pages:
   - `https://huggingface.co/pyannote/speaker-diarization-3.1`
   - `https://huggingface.co/pyannote/segmentation-3.0`
3. Create a read-only access token at `https://huggingface.co/settings/tokens`.
4. Add it to your git-ignored root `.env` file (never commit it):

```bash
HF_TOKEN="hf_your_token_here"
```

Downloaded weights are cached under `MODELS_DIR` (`models/huggingface` and `models/torch`), which is mounted to a git-ignored directory in Docker Compose.

## Running

### Docker Compose (optional `diarization` profile)

```bash
docker compose --profile diarization up --build radio-diarizer
```

### Local (Python 3.10–3.12 + `ffmpeg`)

```bash
./run-dev.sh diarizer
```

## Offline Unit Tests

```bash
uv run python -m unittest discover packages/radio-diarizer/tests
```
