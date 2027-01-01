import hmac

from fastapi import APIRouter, Depends, HTTPException, Security
from fastapi.security import HTTPAuthorizationCredentials, HTTPBearer

import config
from database import SessionDep
from schemas import IngestBatch, IngestSummary
from services.ingest_service import ingest_batch

router = APIRouter(tags=["ingest"])

_bearer_scheme = HTTPBearer(auto_error=False)


def require_ingest_token(
    credentials: HTTPAuthorizationCredentials | None = Security(_bearer_scheme),
) -> None:
    """Verify the pre-shared Bearer token against INGEST_API_KEY in constant time."""
    configured_key = config.INGEST_API_KEY
    if configured_key is None:
        raise HTTPException(status_code=503, detail="Ingest is not configured")

    if (
        credentials is None
        or credentials.scheme.lower() != "bearer"
        or not hmac.compare_digest(
            credentials.credentials.encode("utf-8"),
            configured_key.encode("utf-8"),
        )
    ):
        raise HTTPException(
            status_code=401,
            detail="Invalid or missing ingest token",
            headers={"WWW-Authenticate": "Bearer"},
        )


@router.post(
    "/ingest/events",
    response_model=IngestSummary,
    dependencies=[Depends(require_ingest_token)],
    responses={
        401: {"description": "Invalid or missing Bearer token"},
        503: {"description": "Ingest API key is not configured"},
    },
)
def ingest_events(
    batch: IngestBatch,
    session: SessionDep,
) -> IngestSummary:
    """Idempotently ingest a self-contained poll-cycle delta batch."""
    return ingest_batch(session=session, batch=batch)
