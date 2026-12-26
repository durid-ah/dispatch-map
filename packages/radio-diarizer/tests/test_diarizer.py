from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

SERVICE_DIR = Path(__file__).resolve().parent.parent
if str(SERVICE_DIR) not in sys.path:
    sys.path.insert(0, str(SERVICE_DIR))

from config import Config, ConfigError
from pipeline import (
    DiarizedSegment,
    PipelineError,
    classify_hf_error,
    format_segments,
    normalize_segments,
    run_diarization_pipeline,
    run_preflight,
)


class TestConfig(unittest.TestCase):
    def test_requires_hf_token(self) -> None:
        with self.assertRaises(ConfigError) as ctx:
            Config.from_env({})
        self.assertIn("HF_TOKEN", str(ctx.exception))
        self.assertIn("pyannote/speaker-diarization-3.1", str(ctx.exception))

    def test_defaults_and_whitespace_handling(self) -> None:
        cfg = Config.from_env({"HF_TOKEN": "  hf_test_token  ", "WHISPERX_MODEL": "   "})
        self.assertEqual(cfg.hf_token, "hf_test_token")
        self.assertEqual(cfg.model_name, "base.en")
        self.assertEqual(cfg.device, "cpu")
        self.assertEqual(cfg.compute_type, "int8")
        self.assertEqual(cfg.batch_size, 8)
        self.assertEqual(cfg.language, "en")
        self.assertEqual(cfg.output_format, "text")
        self.assertIsNone(cfg.min_speakers)
        self.assertIsNone(cfg.max_speakers)

    def test_invalid_device(self) -> None:
        with self.assertRaises(ConfigError):
            Config.from_env({"HF_TOKEN": "hf_x", "WHISPERX_DEVICE": "tpu"})

    def test_invalid_output_format(self) -> None:
        with self.assertRaises(ConfigError):
            Config.from_env({"HF_TOKEN": "hf_x", "OUTPUT_FORMAT": "xml"})

    def test_invalid_batch_size(self) -> None:
        with self.assertRaises(ConfigError):
            Config.from_env({"HF_TOKEN": "hf_x", "WHISPERX_BATCH_SIZE": "0"})
        with self.assertRaises(ConfigError):
            Config.from_env({"HF_TOKEN": "hf_x", "WHISPERX_BATCH_SIZE": "abc"})

    def test_invalid_speaker_bounds(self) -> None:
        with self.assertRaises(ConfigError):
            Config.from_env(
                {
                    "HF_TOKEN": "hf_x",
                    "WHISPERX_MIN_SPEAKERS": "4",
                    "WHISPERX_MAX_SPEAKERS": "2",
                }
            )
        with self.assertRaises(ConfigError):
            Config.from_env({"HF_TOKEN": "hf_x", "WHISPERX_MIN_SPEAKERS": "0"})


class TestPipelineHelpers(unittest.TestCase):
    def test_preflight_missing_audio(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = Config.from_env(
                {
                    "HF_TOKEN": "hf_x",
                    "AUDIO_FILE_PATH": str(Path(tmp) / "missing.mp3"),
                    "MODELS_DIR": str(Path(tmp) / "models"),
                }
            )
            with self.assertRaises(PipelineError):
                run_preflight(cfg)

    def test_preflight_success_creates_models_dir(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            audio = Path(tmp) / "sample.mp3"
            audio.write_bytes(b"fake")
            models_dir = Path(tmp) / "models"
            cfg = Config.from_env(
                {
                    "HF_TOKEN": "hf_x",
                    "AUDIO_FILE_PATH": str(audio),
                    "MODELS_DIR": str(models_dir),
                }
            )
            run_preflight(cfg)
            self.assertTrue(models_dir.is_dir())

    def test_normalize_segments_filters_empty_and_defaults_speaker(self) -> None:
        raw = {
            "segments": [
                {"start": 0.1234, "end": 1.5678, "text": " Engine 5 responding ", "speaker": "SPEAKER_00"},
                {"start": 1.6, "end": 2.0, "text": "   ", "speaker": "SPEAKER_01"},
                {"start": 2.1, "end": 3.0, "text": "Copy that"},
            ]
        }
        segments = normalize_segments(raw)
        self.assertEqual(
            segments,
            [
                DiarizedSegment("SPEAKER_00", 0.123, 1.568, "Engine 5 responding"),
                DiarizedSegment("UNKNOWN", 2.1, 3.0, "Copy that"),
            ],
        )

    def test_format_segments_text_and_json(self) -> None:
        segments = [DiarizedSegment("SPEAKER_00", 62.5, 65.25, "Medic 12 on scene")]
        text_lines = format_segments(segments, "text")
        self.assertEqual(text_lines, ["[01:02.50 -> 01:05.25] SPEAKER_00: Medic 12 on scene"])

        json_lines = format_segments(segments, "json")
        self.assertEqual(
            json.loads(json_lines[0]),
            {
                "speaker": "SPEAKER_00",
                "start": 62.5,
                "end": 65.25,
                "text": "Medic 12 on scene",
            },
        )

    def test_classify_hf_auth_error(self) -> None:
        err = classify_hf_error(
            RuntimeError("403 Client Error: gated repo"),
            "pyannote/speaker-diarization-3.1",
        )
        self.assertIsInstance(err, PipelineError)
        self.assertIn("HF_TOKEN", str(err))
        self.assertIn("accepted", str(err))

    def test_run_diarization_pipeline_orchestrates_three_stages(self) -> None:
        calls: list[tuple[str, object]] = []

        class FakeSTTModel:
            def transcribe(self, audio: object, batch_size: int) -> dict[str, object]:
                calls.append(("transcribe", batch_size))
                return {"language": "en", "segments": [{"start": 0.0, "end": 1.0, "text": "Hello"}]}

        class FakeDiarizer:
            def __init__(self, model_name: str, token: str, device: str) -> None:
                calls.append(("diarizer_init", (model_name, token, device)))

            def __call__(self, audio: object, **kwargs: object) -> list[dict[str, object]]:
                calls.append(("diarize", kwargs))
                return [{"speaker": "SPEAKER_01"}]

        fake_wx = SimpleNamespace(
            load_audio=lambda path: ("audio", path),
            load_model=lambda name, device, compute_type, language: FakeSTTModel(),
            load_align_model=lambda language_code, device: ("align_model", {"lang": language_code}),
            align=lambda segments, model, meta, audio, device, return_char_alignments: {
                "segments": segments
            },
            DiarizationPipeline=FakeDiarizer,
            assign_word_speakers=lambda diarize_segments, aligned: {
                "segments": [
                    {"start": 0.0, "end": 1.0, "text": "Hello", "speaker": "SPEAKER_01"}
                ]
            },
        )

        with tempfile.TemporaryDirectory() as tmp:
            cfg = Config.from_env(
                {
                    "HF_TOKEN": "hf_secret",
                    "AUDIO_FILE_PATH": str(Path(tmp) / "call.mp3"),
                    "MODELS_DIR": str(Path(tmp) / "models"),
                    "WHISPERX_MIN_SPEAKERS": "1",
                    "WHISPERX_MAX_SPEAKERS": "3",
                }
            )
            result = run_diarization_pipeline(cfg, whisperx_mod=fake_wx)

        self.assertEqual(
            result,
            [DiarizedSegment("SPEAKER_01", 0.0, 1.0, "Hello")],
        )
        self.assertEqual(
            calls,
            [
                ("transcribe", 8),
                ("diarizer_init", ("pyannote/speaker-diarization-3.1", "hf_secret", "cpu")),
                ("diarize", {"min_speakers": 1, "max_speakers": 3}),
            ],
        )


if __name__ == "__main__":
    unittest.main()
