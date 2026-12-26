from __future__ import annotations

import inspect
import json
import os
from dataclasses import asdict, dataclass
from typing import Any

from config import Config


class PipelineError(RuntimeError):
    """Raised when pre-flight checks or WhisperX diarization stages fail."""


@dataclass(frozen=True)
class DiarizedSegment:
    speaker: str
    start: float
    end: float
    text: str


def run_preflight(config: Config) -> None:
    """Fail fast if required local paths or credentials are missing/invalid."""
    if not config.audio_file_path.exists():
        raise PipelineError(
            f"Audio file not found: '{config.audio_file_path}'. "
            "Set AUDIO_FILE_PATH to a readable audio file."
        )
    if not config.audio_file_path.is_file():
        raise PipelineError(
            f"AUDIO_FILE_PATH must point to a regular file, got '{config.audio_file_path}'."
        )
    if not os.access(config.audio_file_path, os.R_OK):
        raise PipelineError(f"Audio file is not readable: '{config.audio_file_path}'.")

    try:
        config.models_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise PipelineError(
            f"Cannot create or access MODELS_DIR '{config.models_dir}': {exc}"
        ) from exc

    if not os.access(config.models_dir, os.W_OK):
        raise PipelineError(f"MODELS_DIR is not writable: '{config.models_dir}'.")


def configure_model_cache(config: Config) -> None:
    """Direct Hugging Face and PyTorch caches into the configured MODELS_DIR volume."""
    models_root = config.models_dir.resolve()
    os.environ.setdefault("HF_HOME", str(models_root / "huggingface"))
    os.environ.setdefault("TORCH_HOME", str(models_root / "torch"))


def classify_hf_error(exc: Exception, diarize_model: str) -> PipelineError:
    """Convert Hugging Face / pyannote auth errors into actionable diagnostics."""
    message = str(exc)
    lower = message.lower()
    auth_markers = ("401", "403", "gated", "unauthorized", "forbidden", "access token")
    if any(marker in lower for marker in auth_markers):
        return PipelineError(
            f"Failed to access gated Hugging Face model '{diarize_model}'. "
            "Verify that HF_TOKEN is valid and that your Hugging Face account has accepted "
            f"the terms for '{diarize_model}' and 'pyannote/segmentation-3.0'. "
            f"Original error: {message}"
        )
    return PipelineError(f"Failed to load diarization model '{diarize_model}': {message}")


def _build_diarization_pipeline(whisperx_mod: Any, config: Config) -> Any:
    pipeline_cls = whisperx_mod.DiarizationPipeline
    kwargs: dict[str, Any] = {
        "model_name": config.diarize_model,
        "device": config.device,
    }
    try:
        params = inspect.signature(pipeline_cls).parameters
    except (TypeError, ValueError):
        params = {}

    if "token" in params:
        kwargs["token"] = config.hf_token
    else:
        kwargs["use_auth_token"] = config.hf_token

    try:
        return pipeline_cls(**kwargs)
    except Exception as exc:
        raise classify_hf_error(exc, config.diarize_model) from exc


def normalize_segments(result: dict[str, Any]) -> list[DiarizedSegment]:
    """Extract non-empty speaker-labeled segments from WhisperX output."""
    raw_segments = result.get("segments") or []
    normalized: list[DiarizedSegment] = []

    for item in raw_segments:
        text = str(item.get("text", "")).strip()
        if not text:
            continue
        speaker = str(item.get("speaker") or "UNKNOWN").strip() or "UNKNOWN"
        start = float(item.get("start", 0.0))
        end = float(item.get("end", start))
        normalized.append(
            DiarizedSegment(
                speaker=speaker,
                start=round(start, 3),
                end=round(end, 3),
                text=text,
            )
        )

    return normalized


def _format_timestamp(seconds: float) -> str:
    total_ms = max(int(round(seconds * 1000)), 0)
    minutes, rem_ms = divmod(total_ms, 60_000)
    secs, ms = divmod(rem_ms, 1000)
    return f"{minutes:02d}:{secs:02d}.{ms // 10:02d}"


def format_segments(segments: list[DiarizedSegment], output_format: str) -> list[str]:
    """Render diarized transcript segments as human-readable text or JSON lines."""
    if output_format == "json":
        return [json.dumps(asdict(segment), ensure_ascii=False) for segment in segments]
    return [
        f"[{_format_timestamp(seg.start)} -> {_format_timestamp(seg.end)}] "
        f"{seg.speaker}: {seg.text}"
        for seg in segments
    ]


def _import_whisperx() -> Any:
    try:
        import whisperx  # type: ignore[import-not-found]
    except ImportError as exc:
        raise PipelineError(
            "whisperx is not installed. Install dependencies with "
            "'uv sync --project packages/radio-diarizer' (Python 3.10–3.12) "
            "or run via Docker Compose (--profile diarization)."
        ) from exc
    return whisperx


def run_diarization_pipeline(
    config: Config,
    whisperx_mod: Any | None = None,
) -> list[DiarizedSegment]:
    """Run WhisperX: faster-whisper STT -> wav2vec2 alignment -> pyannote diarization."""
    wx = _import_whisperx() if whisperx_mod is None else whisperx_mod
    configure_model_cache(config)

    audio = wx.load_audio(str(config.audio_file_path))

    # 1. Speech-to-text via faster-whisper
    stt_model = wx.load_model(
        config.model_name,
        config.device,
        compute_type=config.compute_type,
        language=config.language,
    )
    transcript = stt_model.transcribe(audio, batch_size=config.batch_size)
    detected_language = transcript.get("language") or config.language

    # 2. Forced word-level alignment via wav2vec2
    align_model, metadata = wx.load_align_model(
        language_code=detected_language,
        device=config.device,
    )
    aligned = wx.align(
        transcript["segments"],
        align_model,
        metadata,
        audio,
        config.device,
        return_char_alignments=False,
    )

    # 3. Speaker diarization via pyannote.audio
    diarizer = _build_diarization_pipeline(wx, config)
    diarize_kwargs: dict[str, Any] = {}
    if config.min_speakers is not None:
        diarize_kwargs["min_speakers"] = config.min_speakers
    if config.max_speakers is not None:
        diarize_kwargs["max_speakers"] = config.max_speakers

    diarize_segments = diarizer(audio, **diarize_kwargs)
    labeled = wx.assign_word_speakers(diarize_segments, aligned)

    return normalize_segments(labeled)
