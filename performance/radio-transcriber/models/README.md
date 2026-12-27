# Radio Transcriber Models

Cached Silero VAD and Whisper GGML weights live here.

- Default weights fetched by `./run-dev.sh transcriber:models`: `silero_vad.onnx`, `ggml-base.en-q5_1.bin`, and `wespeaker.onnx`.
- Optional higher-accuracy Whisper model: `./run-dev.sh transcriber:models ggml-small.en-q5_1.bin` (or `all`).
- When `AUTO_DOWNLOAD_MODELS=true` (the default), `radio-transcriber` verifies SHA-256 checksums on startup and atomically downloads missing built-in weights into `MODELS_DIR`.
- To use custom weights outside the built-in manifest, set `VAD_MODEL_PATH`, `WHISPER_MODEL_PATH`, or `SPEAKER_MODEL_PATH` to a non-empty regular file on disk.
- Downloaded weights and `.part` files are git-ignored; only this README and `.gitkeep` are tracked.
