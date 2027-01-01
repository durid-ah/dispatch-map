import os
from pathlib import Path

from dotenv import load_dotenv

BASE_DIR = Path(__file__).resolve().parent
STATIC_DIR = BASE_DIR / "static"
APP_DIR = STATIC_DIR / "app"

# Load .env from packages/api directory, falling back to CWD
load_dotenv(BASE_DIR / ".env")
load_dotenv()

DB_URL = os.getenv("DB_URL")
ENV = os.getenv("ENV", "DEV")
MIN_INGEST_API_KEY_LENGTH = 32


def parse_ingest_api_key(raw: str | None) -> str | None:
    """Normalize an ingest API key, returning None for unset or whitespace-only values."""
    if raw is None:
        return None
    stripped = raw.strip()
    return stripped or None


def is_prod(env: str) -> bool:
    """Return True when the configured environment is production."""
    return env.strip().upper() == "PROD"


INGEST_API_KEY = parse_ingest_api_key(os.getenv("INGEST_API_KEY"))
