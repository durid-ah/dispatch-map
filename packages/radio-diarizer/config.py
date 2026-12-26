from __future__ import annotations

import os
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping

DEFAULT_AUDIO_FILE_PATH = "samples/sample_dispatch.mp3"
DEFAULT_MODELS_DIR = "models"
DEFAULT_WHISPERX_MODEL = "base.en"
DEFAULT_WHISPERX_DEVICE = "cpu"
DEFAULT_WHISPERX_COMPUTE_TYPE = "int8"
DEFAULT_WHISPERX_BATCH_SIZE = 8
DEFAULT_WHISPERX_LANGUAGE = "en"
DEFAULT_WHISPERX_DIARIZE_MODEL = "pyannote/speaker-diarization-3.1"
DEFAULT_OUTPUT_FORMAT = "text"
DEFAULT_LOG_LEVEL = "INFO"

ALLOWED_DEVICES = frozenset({"cpu", "cuda", "auto"})
ALLOWED_OUTPUT_FORMATS = frozenset({"text", "json"})
ALLOWED_LOG_LEVELS = frozenset({"DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"})


class ConfigError(ValueError):
    """Raised when radio-diarizer environment configuration is invalid."""


def _env_str(env: Mapping[str, str], key: str, default: str | None = None) -> str | None:
    raw = env.get(key)
    if raw is None:
        return default
    stripped = raw.strip()
    return stripped if stripped else default


def _env_int(env: Mapping[str, str], key: str, default: int | None = None) -> int | None:
    raw = _env_str(env, key)
    if raw is None:
        return default
    try:
        return int(raw)
    except ValueError as exc:
        raise ConfigError(f"{key} must be an integer, got {raw!r}") from exc


@dataclass(frozen=True)
class Config:
    audio_file_path: Path
    hf_token: str
    models_dir: Path = Path(DEFAULT_MODELS_DIR)
    model_name: str = DEFAULT_WHISPERX_MODEL
    device: str = DEFAULT_WHISPERX_DEVICE
    compute_type: str = DEFAULT_WHISPERX_COMPUTE_TYPE
    batch_size: int = DEFAULT_WHISPERX_BATCH_SIZE
    language: str = DEFAULT_WHISPERX_LANGUAGE
    diarize_model: str = DEFAULT_WHISPERX_DIARIZE_MODEL
    min_speakers: int | None = None
    max_speakers: int | None = None
    output_format: str = DEFAULT_OUTPUT_FORMAT
    log_level: str = DEFAULT_LOG_LEVEL

    @classmethod
    def from_env(cls, env: Mapping[str, str] | None = None) -> Config:
        source = os.environ if env is None else env

        hf_token = _env_str(source, "HF_TOKEN")
        if not hf_token:
            raise ConfigError(
                "HF_TOKEN is required for gated pyannote diarization models. "
                "Create a read-only token on Hugging Face, accept the terms for "
                f"{_env_str(source, 'WHISPERX_DIARIZE_MODEL', DEFAULT_WHISPERX_DIARIZE_MODEL)} "
                "and pyannote/segmentation-3.0, and set HF_TOKEN in your local .env file."
            )

        audio_raw = _env_str(source, "AUDIO_FILE_PATH", DEFAULT_AUDIO_FILE_PATH)
        models_raw = _env_str(source, "MODELS_DIR", DEFAULT_MODELS_DIR)
        model_name = _env_str(source, "WHISPERX_MODEL", DEFAULT_WHISPERX_MODEL)
        compute_type = _env_str(source, "WHISPERX_COMPUTE_TYPE", DEFAULT_WHISPERX_COMPUTE_TYPE)
        language = _env_str(source, "WHISPERX_LANGUAGE", DEFAULT_WHISPERX_LANGUAGE)
        diarize_model = _env_str(
            source, "WHISPERX_DIARIZE_MODEL", DEFAULT_WHISPERX_DIARIZE_MODEL
        )

        device = (_env_str(source, "WHISPERX_DEVICE", DEFAULT_WHISPERX_DEVICE) or "").lower()
        if device not in ALLOWED_DEVICES:
            allowed = ", ".join(sorted(ALLOWED_DEVICES))
            raise ConfigError(f"WHISPERX_DEVICE must be one of ({allowed}), got {device!r}")

        output_format = (
            _env_str(source, "OUTPUT_FORMAT", DEFAULT_OUTPUT_FORMAT) or ""
        ).lower()
        if output_format not in ALLOWED_OUTPUT_FORMATS:
            allowed = ", ".join(sorted(ALLOWED_OUTPUT_FORMATS))
            raise ConfigError(
                f"OUTPUT_FORMAT must be one of ({allowed}), got {output_format!r}"
            )

        log_level = (_env_str(source, "LOG_LEVEL", DEFAULT_LOG_LEVEL) or "").upper()
        if log_level not in ALLOWED_LOG_LEVELS:
            allowed = ", ".join(sorted(ALLOWED_LOG_LEVELS))
            raise ConfigError(f"LOG_LEVEL must be one of ({allowed}), got {log_level!r}")

        batch_size = _env_int(source, "WHISPERX_BATCH_SIZE", DEFAULT_WHISPERX_BATCH_SIZE)
        assert batch_size is not None
        if batch_size <= 0:
            raise ConfigError(f"WHISPERX_BATCH_SIZE must be > 0, got {batch_size}")

        min_speakers = _env_int(source, "WHISPERX_MIN_SPEAKERS")
        if min_speakers is not None and min_speakers <= 0:
            raise ConfigError(f"WHISPERX_MIN_SPEAKERS must be > 0, got {min_speakers}")

        max_speakers = _env_int(source, "WHISPERX_MAX_SPEAKERS")
        if max_speakers is not None and max_speakers <= 0:
            raise ConfigError(f"WHISPERX_MAX_SPEAKERS must be > 0, got {max_speakers}")

        if (
            min_speakers is not None
            and max_speakers is not None
            and min_speakers > max_speakers
        ):
            raise ConfigError(
                f"WHISPERX_MIN_SPEAKERS ({min_speakers}) cannot be greater than "
                f"WHISPERX_MAX_SPEAKERS ({max_speakers})"
            )

        assert audio_raw is not None
        assert models_raw is not None
        assert model_name is not None
        assert compute_type is not None
        assert language is not None
        assert diarize_model is not None

        return cls(
            audio_file_path=Path(audio_raw),
            hf_token=hf_token,
            models_dir=Path(models_raw),
            model_name=model_name,
            device=device,
            compute_type=compute_type,
            batch_size=batch_size,
            language=language,
            diarize_model=diarize_model,
            min_speakers=min_speakers,
            max_speakers=max_speakers,
            output_format=output_format,
            log_level=log_level,
        )
