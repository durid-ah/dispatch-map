# syntax=docker/dockerfile:1.9

FROM python:3.11-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ffmpeg \
    git \
    && rm -rf /var/lib/apt/lists/*

COPY --from=ghcr.io/astral-sh/uv:latest /uv /uvx /bin/

ENV PYTHONUNBUFFERED=1 \
    UV_LINK_MODE=copy \
    UV_COMPILE_BYTECODE=1 \
    HF_HOME=/app/models/huggingface \
    TORCH_HOME=/app/models/torch \
    PATH="/app/.venv/bin:$PATH"

WORKDIR /app

COPY packages/radio-diarizer/pyproject.toml /app/pyproject.toml
RUN --mount=type=cache,target=/root/.cache/uv \
    uv venv /app/.venv && uv pip install --python /app/.venv/bin/python -r pyproject.toml

COPY packages/radio-diarizer/ /app/

CMD ["python", "main.py"]
