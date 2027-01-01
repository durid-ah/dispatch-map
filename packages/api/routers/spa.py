from fastapi import APIRouter, HTTPException
from fastapi.responses import FileResponse

import config

router = APIRouter(tags=["spa"])

RESERVED_API_DOC_PATHS = frozenset(
    {"openapi.json", "docs", "docs/oauth2-redirect", "redoc"}
)


@router.get("/{full_path:path}")
async def serve_spa(full_path: str = ""):
    """Serve the React production build, with SPA fallback for client routes."""
    normalized = full_path.strip("/")
    if normalized in RESERVED_API_DOC_PATHS:
        raise HTTPException(status_code=404, detail="Not found")

    app_dir = config.APP_DIR
    if full_path:
        candidate = (app_dir / full_path).resolve()
        try:
            candidate.relative_to(app_dir.resolve())
        except ValueError as exc:
            raise HTTPException(status_code=404, detail="Not found") from exc
        if candidate.is_file():
            return FileResponse(candidate)

    index = app_dir / "index.html"
    if index.is_file():
        return FileResponse(index)

    raise HTTPException(
        status_code=404,
        detail="Frontend not built. Run: npm run build --prefix packages/web",
    )
