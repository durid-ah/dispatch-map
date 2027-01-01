---
feature: cloud-ingest-api
title: Authenticated Cloud Batch Ingest API
status: active
packages:
  - packages/api
  - packages/db
source_files:
  - packages/api/config.py
  - packages/api/main.py
  - packages/api/schemas.py
  - packages/api/routers/ingest.py
  - packages/api/services/ingest_service.py
tests:
  - packages/api/tests/test_app_config.py
  - packages/api/tests/test_ingest.py
---

# Authenticated Cloud Batch Ingest API

## 1. Overview

Exposes `POST /ingest/events` on `packages/api` so remote `performance/dispatch-consumer` instances can push self-contained poll-cycle deltas over HTTPS without direct cloud database credentials.

## 2. Requirements & Behavior

- **Fail-closed authentication**: Requests must carry `Authorization: Bearer <token>` matching `INGEST_API_KEY` via constant-time `hmac.compare_digest`. Unconfigured `INGEST_API_KEY` returns `503`; missing, malformed, or wrong tokens return `401` with `WWW-Authenticate: Bearer`.
- **Self-contained batches**: Every `IngestBatch` must include the `locations` referenced by `events`, the `events` referenced by `responders`/`status_events`, and the `responders` referenced by `status_events` so dead-lettered or partial-history syncs never leave dangling references.
- **Transactional idempotency**: `ingest_batch` executes inside a single SQLModel transaction:
  - Upserts `locations` by `raw_text`, updating `latitude`/`longitude` only when both are non-null and changed (null coordinates never overwrite existing coordinates).
  - Upserts `events` by `external_id`, linking `location_id` when newly created or previously null.
  - Upserts `responders` by `(event_id, unit, agency, dispatch_area)`, preserving consumer `created_at` when provided.
  - Derives `status_order` server-side from `db.models.STATUS_ORDER` and appends `responder_status_events` only when `status_order` exceeds the responder's stored maximum.
- **Production hardening**: When `ENV=PROD`, `create_app` disables `/openapi.json`, `/docs`, and `/redoc` (rejected with `404` by `spa.py`) and rejects configured `INGEST_API_KEY` values shorter than `32` characters.

## 3. Interfaces & Contracts

- **Endpoint**: `POST /ingest/events` -> `200 OK` returning `IngestSummary` (`locations_created`, `locations_updated`, `events_created`, `responders_created`, `status_events_created`).
- **Payload schemas**: `IngestBatch`, `IngestLocation`, `IngestEvent`, `IngestResponder`, `IngestStatusEvent` in `packages/api/schemas.py` (`extra="forbid"`, bounded batch sizes and field lengths, 64-char lowercase hex `external_id`, finite `latitude`/`longitude` in `[-90, 90]`/`[-180, 180]`, paired coordinates, timezone-aware timestamps).
- **Database models**: `Location`, `Event`, `Responder`, `ResponderStatusEvent` ([architecture.md](../architecture.md)).

## 4. Edge Cases & Failure Modes

| Scenario | System Behavior | Expected Outcome |
|---|---|---|
| `INGEST_API_KEY` unset | Auth dependency aborts | `503` without DB writes |
| Missing/invalid Bearer token | Constant-time check fails | `401` with `WWW-Authenticate: Bearer` |
| Duplicate batch replay | Upserts match existing rows | `200` with zero created/updated counts |
| Out-of-order/lower `status_order` | Skipped against stored max | `200`, monotonic timeline preserved |
| Invalid schema, `NaN`, or dangling ref | Pydantic validation fails | `422` without partial writes |
| Database error during commit | Rolls back session, logs server-side | `500` generic detail (no DB/secret leak) |

## 5. Verification

- `./run-dev.sh spec:verify`
- `uv run python -m unittest discover packages/api/tests`
