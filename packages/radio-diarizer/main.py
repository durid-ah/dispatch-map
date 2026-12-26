from __future__ import annotations

import logging
import sys

from config import Config, ConfigError
from pipeline import (
    PipelineError,
    format_segments,
    run_diarization_pipeline,
    run_preflight,
)


def main() -> int:
    try:
        from dotenv import load_dotenv

        load_dotenv()
    except ImportError:
        pass

    try:
        config = Config.from_env()
    except ConfigError as exc:
        print(f"Configuration error: {exc}", file=sys.stderr)
        return 1

    logging.basicConfig(
        level=getattr(logging, config.log_level, logging.INFO),
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    logger = logging.getLogger("radio-diarizer")

    try:
        run_preflight(config)
        logger.info(
            "Starting WhisperX diarization (model=%s, device=%s, compute_type=%s, audio=%s)",
            config.model_name,
            config.device,
            config.compute_type,
            config.audio_file_path,
        )
        segments = run_diarization_pipeline(config)
    except PipelineError as exc:
        logger.error("%s", exc)
        return 1
    except Exception as exc:  # pragma: no cover - defensive runtime boundary
        logger.exception("Unexpected diarization failure: %s", exc)
        return 1

    lines = format_segments(segments, config.output_format)
    for line in lines:
        print(line)

    logger.info("Completed diarization: emitted %d segments", len(segments))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
