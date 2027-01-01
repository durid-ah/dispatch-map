from fastapi import FastAPI
from fastapi.staticfiles import StaticFiles

import config
from routers import events_router, spa_router


def create_app(env: str | None = None) -> FastAPI:
    """Construct the FastAPI application, disabling OpenAPI docs in production."""
    resolved_env = config.ENV if env is None else env
    prod = config.is_prod(resolved_env)

    if (
        prod
        and config.INGEST_API_KEY is not None
        and len(config.INGEST_API_KEY) < config.MIN_INGEST_API_KEY_LENGTH
    ):
        raise RuntimeError(
            f"INGEST_API_KEY must be at least {config.MIN_INGEST_API_KEY_LENGTH} characters"
        )

    application = FastAPI(
        title="Dispatch Map API",
        openapi_url=None if prod else "/openapi.json",
        docs_url=None if prod else "/docs",
        redoc_url=None if prod else "/redoc",
    )

    # Mount static asset directory
    application.mount("/static", StaticFiles(directory=config.STATIC_DIR), name="static")

    # Register API routers (API routes first, SPA catch-all last)
    application.include_router(events_router)
    application.include_router(spa_router)

    return application


app = create_app()
